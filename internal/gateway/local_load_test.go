package gateway

import (
	"bytes"
	"context"
	"database/sql"
	"fmt"
	"io"
	"net"
	"os"
	"os/exec"
	"path/filepath"
	"strings"
	"sync"
	"testing"
	"time"

	"github.com/fangyuan468/matrixone-rs/internal/kernel"
	"github.com/go-mysql-org/go-mysql/client"
	"github.com/go-mysql-org/go-mysql/mysql"
	driver "github.com/go-sql-driver/mysql"
)

// This opt-in wire test sends nearly 256 MiB but deliberately makes the
// consumer fail early, keeping fixture storage small while the gateway drains.
func TestLocalLoadTotalWireBudget(t *testing.T) {
	if os.Getenv("MORS_TEST_LOCAL_BUDGET") != "1" {
		t.Skip("set MORS_TEST_LOCAL_BUDGET=1 to exercise the 256 MiB wire limit")
	}
	engine, err := kernel.Open(t.TempDir())
	if err != nil {
		t.Fatal(err)
	}
	defer engine.Close()
	listener, err := net.Listen("tcp", "127.0.0.1:0")
	if err != nil {
		t.Fatal(err)
	}
	ctx, cancel := context.WithCancel(context.Background())
	done := make(chan error, 1)
	go func() { done <- Serve(ctx, listener, engine, "fixture", "fixture-only", DefaultMaxConnections) }()
	defer func() {
		cancel()
		if err := <-done; err != nil {
			t.Error(err)
		}
	}()
	config := driver.NewConfig()
	config.User, config.Passwd, config.Net, config.Addr, config.DBName = "fixture", "fixture-only", "tcp", listener.Addr().String(), "default"
	db, err := sql.Open("mysql", config.FormatDSN())
	if err != nil {
		t.Fatal(err)
	}
	defer db.Close()
	execSQL(t, db, "CREATE TABLE budget_t(id INT PRIMARY KEY)")
	conn, err := client.Connect(listener.Addr().String(), "fixture", "fixture-only", "default", func(c *client.Conn) error { c.SetCapability(mysql.CLIENT_LOCAL_FILES); return nil })
	if err != nil {
		t.Fatal(err)
	}
	defer conn.Close()
	_ = conn.SetDeadline(time.Now().Add(120 * time.Second))
	conn.ResetSequence()
	packet := append(make([]byte, 4), mysql.COM_QUERY)
	packet = append(packet, "LOAD DATA LOCAL INFILE 'client' INTO TABLE budget_t"...)
	if err := conn.WritePacket(packet); err != nil {
		t.Fatal(err)
	}
	request, err := conn.ReadPacket()
	if err != nil || len(request) == 0 || request[0] != 0xfb {
		t.Fatalf("request=%x err=%v", request, err)
	}
	const payloadSize = 8 * 1024 * 1024
	payload := append(make([]byte, 4), bytes.Repeat([]byte("x\n"), payloadSize/2)...)
	copy(payload[4:], "1\n") // some valid input precedes the failing rows
	for i := 0; i < 31; i++ {
		if err := conn.WritePacket(payload); err != nil {
			t.Fatalf("frame %d was rejected before the wire limit: %v", i, err)
		}
	}
	// The next body would fit only if packet headers were omitted from the
	// 256 MiB accounting. Send its header alone: the server must close without
	// waiting for the advertised 8 MiB body.
	if _, err := conn.Conn.Conn.Write([]byte{0, 0, 128, conn.Sequence}); err != nil {
		t.Fatal(err)
	}
	_ = conn.SetReadDeadline(time.Now().Add(20 * time.Second))
	if _, err := conn.ReadPacket(); err == nil {
		t.Fatal("over-budget upload received a success response")
	} else if timeout, ok := err.(net.Error); ok && timeout.Timeout() {
		t.Fatal("server waited for an over-budget frame body")
	}
	var count int
	if err := db.QueryRow("SELECT count(*) FROM budget_t").Scan(&count); err != nil || count != 0 {
		t.Fatalf("over-budget upload left rows: %d, %v", count, err)
	}
}

// cancelDuringUpload observes actual socket reads, so cancellation cannot fire
// before the mysql client has started transferring its local file.
type cancelDuringUpload struct {
	net.Listener
	cancel context.CancelFunc
	once   sync.Once
}

func (l *cancelDuringUpload) Accept() (net.Conn, error) {
	c, err := l.Listener.Accept()
	if err != nil {
		return nil, err
	}
	return &cancelUploadConn{Conn: c, listener: l}, nil
}

type cancelUploadConn struct {
	net.Conn
	listener *cancelDuringUpload
	read     int
}

func (c *cancelUploadConn) Read(p []byte) (int, error) {
	n, err := c.Conn.Read(p)
	c.read += n
	if c.read >= 128*1024 {
		c.listener.once.Do(c.listener.cancel)
	}
	return n, err
}

func TestLocalLoadRealMysqlCancelledDuringUpload(t *testing.T) {
	mysqlBin, err := exec.LookPath("mysql")
	if err != nil {
		t.Skip("mysql client unavailable")
	}
	engine, err := kernel.Open(t.TempDir())
	if err != nil {
		t.Fatal(err)
	}
	defer engine.Close()
	session, err := engine.NewSession()
	if err != nil {
		t.Fatal(err)
	}
	defer session.Close()
	if _, err := session.Execute(context.Background(), "CREATE TABLE cancel_t(id INT PRIMARY KEY, value TEXT)"); err != nil {
		t.Fatal(err)
	}
	listener, err := net.Listen("tcp", "127.0.0.1:0")
	if err != nil {
		t.Fatal(err)
	}
	ctx, cancel := context.WithCancel(context.Background())
	defer cancel()
	observed := &cancelDuringUpload{Listener: listener, cancel: cancel}
	done := make(chan error, 1)
	go func() { done <- Serve(ctx, observed, engine, "fixture", "fixture-only", DefaultMaxConnections) }()
	var stopOnce sync.Once
	var serveErr error
	stop := func() { stopOnce.Do(func() { cancel(); serveErr = <-done }) }
	defer stop()
	path := filepath.Join(t.TempDir(), "cancel.csv")
	var rows strings.Builder
	for i := 0; i < 20000; i++ {
		fmt.Fprintf(&rows, "%d,%s\n", i, strings.Repeat("x", 32))
	}
	if err := os.WriteFile(path, []byte(rows.String()), 0600); err != nil {
		t.Fatal(err)
	}
	port := listener.Addr().(*net.TCPAddr).Port
	clientCtx, clientCancel := context.WithTimeout(context.Background(), 20*time.Second)
	defer clientCancel()
	cmd := exec.CommandContext(clientCtx, mysqlBin, "--no-defaults", "--protocol=tcp", "--ssl-mode=DISABLED", "--local-infile=1", "-h", "127.0.0.1", "-P", fmt.Sprint(port), "-u", "fixture", "default", "-e", fmt.Sprintf("LOAD DATA LOCAL INFILE '%s' INTO TABLE cancel_t FIELDS TERMINATED BY ','", path))
	cmd.Env = append(os.Environ(), "MYSQL_PWD=fixture-only")
	out, err := cmd.CombinedOutput()
	if ctx.Err() == nil || clientCtx.Err() != nil || err == nil {
		t.Fatalf("upload was not cancelled: context=%v client context=%v client=%v output=%s", ctx.Err(), clientCtx.Err(), err, out)
	}
	stop()
	if serveErr != nil {
		t.Fatal(serveErr)
	}
	reply, err := session.Execute(context.Background(), "SELECT count(*) FROM cancel_t")
	if err != nil || len(reply.Rows) != 1 || string(reply.Rows[0][0].Value) != "0" {
		t.Fatalf("cancelled upload left rows: %+v, %v", reply, err)
	}
}

func TestLocalLoadRealMysqlAndDisconnect(t *testing.T) {
	mysqlBin, err := exec.LookPath("mysql")
	if err != nil {
		t.Skip("mysql client unavailable")
	}
	engine, err := kernel.Open(filepath.Join(t.TempDir(), "db"))
	if err != nil {
		t.Fatal(err)
	}
	defer engine.Close()
	listener, err := net.Listen("tcp", "127.0.0.1:0")
	if err != nil {
		t.Fatal(err)
	}
	ctx, cancel := context.WithCancel(context.Background())
	done := make(chan error, 1)
	go func() { done <- Serve(ctx, listener, engine, "fixture", "fixture-only", DefaultMaxConnections) }()
	defer func() {
		cancel()
		if err := <-done; err != nil {
			t.Error(err)
		}
	}()
	address := listener.Addr().(*net.TCPAddr)
	config := driver.NewConfig()
	config.User, config.Passwd, config.Net, config.Addr, config.DBName = "fixture", "fixture-only", "tcp", listener.Addr().String(), "default"
	config.ReadTimeout = 20 * time.Second
	db, err := sql.Open("mysql", config.FormatDSN())
	if err != nil {
		t.Fatal(err)
	}
	defer db.Close()
	execSQL(t, db, "CREATE TABLE local_t(id INT PRIMARY KEY, value TEXT)")
	path := filepath.Join(t.TempDir(), "client.csv")
	if err := os.WriteFile(path, []byte("1,one\n2,two\n"), 0600); err != nil {
		t.Fatal(err)
	}
	run := func(local string, query string) (string, error) {
		cmd := exec.Command(mysqlBin, "--no-defaults", "--protocol=tcp", "--ssl-mode=DISABLED", "--local-infile="+local,
			"-h", "127.0.0.1", "-P", fmt.Sprint(address.Port), "-u", "fixture", "default", "-N", "-e", query)
		cmd.Env = append(os.Environ(), "MYSQL_PWD=fixture-only")
		out, err := cmd.CombinedOutput()
		return string(out), err
	}
	statement := fmt.Sprintf("LOAD DATA LOCAL INFILE '%s' INTO TABLE local_t FIELDS TERMINATED BY ','", path)
	if out, err := run("1", statement); err != nil {
		t.Fatalf("mysql local: %v: %s", err, out)
	}
	if out, err := run("1", "SELECT id,value FROM local_t ORDER BY id"); err != nil || strings.TrimSpace(out) != "1\tone\n2\ttwo" {
		t.Fatalf("committed rows: %v: %s", err, out)
	}
	if out, err := run("1", "BEGIN; DELETE FROM local_t; "+statement+"; ROLLBACK;"); err != nil {
		t.Fatalf("rollback: %v: %s", err, out)
	}
	if out, err := run("1", "SELECT id,value FROM local_t ORDER BY id"); err != nil || strings.TrimSpace(out) != "1\tone\n2\ttwo" {
		t.Fatalf("rollback rows: %v: %s", err, out)
	}
	execSQL(t, db, "CREATE TABLE local_vars(id INT PRIMARY KEY, value TEXT)")
	varsPath := filepath.Join(t.TempDir(), "variables.csv")
	if err := os.WriteFile(varsPath, []byte("first,7,seven\nlast,8,eight\n"), 0600); err != nil {
		t.Fatal(err)
	}
	for _, local := range []string{"LOCAL ", ""} {
		query := fmt.Sprintf("BEGIN; LOAD DATA %sINFILE '%s' INTO TABLE local_vars FIELDS TERMINATED BY ',' (@skip,id,value); SELECT @skip; SELECT id,value FROM local_vars ORDER BY id; ROLLBACK; SELECT count(*) FROM local_vars", local, varsPath)
		out, err := run("1", query)
		if err != nil || strings.TrimSpace(out) != "last\n7\tseven\n8\teight\n0" {
			t.Fatalf("%svariable mapping and rollback: %v: %s", local, err, out)
		}
	}
	if out, err := run("0", statement); err == nil {
		t.Fatalf("disabled client accepted local file: %s", out)
	}
	parquet := "LOAD DATA LOCAL INFILE {'filepath'='client-only.parquet', 'format'='parquet'} INTO TABLE local_t"
	if out, err := run("1", parquet); err == nil || !strings.Contains(out, "load parquet local is not yet implemented") {
		t.Fatalf("LOCAL Parquet should fail before transfer: %v: %s", err, out)
	}
	if err := os.WriteFile(path, []byte("3000,"+strings.Repeat("v", 5*1024*1024)+"\n"), 0600); err != nil {
		t.Fatal(err)
	}
	if out, err := run("1", statement); err == nil || !strings.Contains(out, "1037") {
		t.Fatalf("oversized field should hit existing conversion limit: %v: %s", err, out)
	}
	var oversizedRows int
	if err := db.QueryRow("SELECT count(*) FROM local_t WHERE id=3000").Scan(&oversizedRows); err != nil || oversizedRows != 0 {
		t.Fatalf("oversized field left rows: count=%d error=%v", oversizedRows, err)
	}
	// The client stream has its own budget, independent of the 4 MiB command
	// limit. Multiple small fields also respect the string conversion limit.
	var large strings.Builder
	for id := 3000; id < 3006; id++ {
		fmt.Fprintf(&large, "%d,%s\n", id, strings.Repeat("v", 1024*1024))
	}
	if err := os.WriteFile(path, []byte(large.String()), 0600); err != nil {
		t.Fatal(err)
	}
	if out, err := run("1", statement); err != nil {
		t.Fatalf("LOCAL stream over command budget: %v: %s", err, out)
	}
	var largeRows int
	if err := db.QueryRow("SELECT count(*) FROM local_t WHERE id>=3000").Scan(&largeRows); err != nil || largeRows != 6 {
		t.Fatalf("large client row: count=%d error=%v", largeRows, err)
	}
	execSQL(t, db, "DELETE FROM local_t WHERE id>=3000")
	// Planning and authorization must fail before asking the client for bytes.
	execSQL(t, db, "CREATE ROLE local_reader")
	execSQL(t, db, "CREATE USER local_user IDENTIFIED BY 'synthetic-user' DEFAULT ROLE local_reader")
	unauthorized, err := client.Connect(listener.Addr().String(), "sys:local_user:local_reader", "synthetic-user", "", func(c *client.Conn) error { c.SetCapability(mysql.CLIENT_LOCAL_FILES); return nil })
	if err != nil {
		t.Fatal(err)
	}
	unauthorized.ResetSequence()
	denied := append(make([]byte, 4), mysql.COM_QUERY)
	denied = append(denied, "LOAD DATA LOCAL INFILE 'private-client' INTO TABLE default.local_t"...)
	if err := unauthorized.WritePacket(denied); err != nil {
		t.Fatal(err)
	}
	response, err := unauthorized.ReadPacket()
	_ = unauthorized.Close()
	if err != nil || len(response) == 0 || response[0] != 0xff {
		t.Fatalf("unauthorized load must fail before a file request: %x, %v", response, err)
	}
	if err := os.WriteFile(path, []byte("3,\"unfinished"), 0600); err != nil {
		t.Fatal(err)
	}
	if out, err := run("1", statement); err == nil {
		t.Fatalf("malformed file accepted: %s", out)
	}
	// Start an upload and disconnect without the required empty terminator.
	conn, err := client.Connect(listener.Addr().String(), "fixture", "fixture-only", "default", func(c *client.Conn) error { c.SetCapability(mysql.CLIENT_LOCAL_FILES); return nil })
	if err != nil {
		t.Fatal(err)
	}
	query := "LOAD DATA LOCAL INFILE 'client-only' INTO TABLE local_t FIELDS TERMINATED BY ','"
	conn.ResetSequence()
	packet := append(make([]byte, 4), mysql.COM_QUERY)
	packet = append(packet, query...)
	if err := conn.WritePacket(packet); err != nil {
		t.Fatal(err)
	}
	request, err := conn.ReadPacket()
	if err != nil || len(request) == 0 || request[0] != 0xfb {
		t.Fatalf("request=%x err=%v", request, err)
	}
	var rows strings.Builder
	for i := 3; i < 1200; i++ {
		fmt.Fprintf(&rows, "%d,value\n", i)
	}
	if err := conn.WritePacket(append(make([]byte, 4), rows.String()...)); err != nil {
		t.Fatal(err)
	}
	// Half-close the upload and wait for the server to finish the failed native
	// execution before checking for residue; a concurrent write is not a barrier.
	tcp, ok := conn.Conn.Conn.(*net.TCPConn)
	if !ok {
		t.Fatal("expected a TCP client connection")
	}
	if err := tcp.CloseWrite(); err != nil {
		t.Fatal(err)
	}
	_ = tcp.SetReadDeadline(time.Now().Add(20 * time.Second))
	if _, err := io.Copy(io.Discard, tcp); err != nil {
		t.Fatalf("waiting for interrupted upload to close: %v", err)
	}
	_ = conn.Close()
	execSQL(t, db, "INSERT INTO local_t VALUES (2000, 'barrier')")
	var count int
	if err := db.QueryRow("SELECT count(*) FROM local_t").Scan(&count); err != nil || count != 3 {
		t.Fatalf("count=%d err=%v", count, err)
	}
	serverPath := filepath.Join(t.TempDir(), "server.csv")
	if err := os.WriteFile(serverPath, []byte("3,server\n"), 0600); err != nil {
		t.Fatal(err)
	}
	execSQL(t, db, fmt.Sprintf("LOAD DATA INFILE '%s' INTO TABLE local_t FIELDS TERMINATED BY ','", serverPath))
}

func TestLocalLoadServerCapabilityDisabled(t *testing.T) {
	mysqlBin, err := exec.LookPath("mysql")
	if err != nil {
		t.Skip("mysql client unavailable")
	}
	engine, err := kernel.Open(t.TempDir())
	if err != nil {
		t.Fatal(err)
	}
	defer engine.Close()
	listener, err := net.Listen("tcp", "127.0.0.1:0")
	if err != nil {
		t.Fatal(err)
	}
	ctx, cancel := context.WithCancel(context.Background())
	done := make(chan error, 1)
	go func() {
		done <- ServeWithOptions(ctx, listener, engine, "fixture", "fixture-only", ServeOptions{MaxConnections: DefaultMaxConnections, DisableLocalInfile: true})
	}()
	defer func() {
		cancel()
		if err := <-done; err != nil {
			t.Error(err)
		}
	}()
	conn, err := client.Connect(listener.Addr().String(), "fixture", "fixture-only", "default", func(c *client.Conn) error { c.SetCapability(mysql.CLIENT_LOCAL_FILES); return nil })
	if err != nil {
		t.Fatal(err)
	}
	defer conn.Close()
	if _, err := conn.Execute("CREATE TABLE local_t(id INT)"); err != nil {
		t.Fatal(err)
	}
	conn.ResetSequence()
	packet := append(make([]byte, 4), mysql.COM_QUERY)
	packet = append(packet, "LOAD DATA LOCAL INFILE 'client' INTO TABLE local_t"...)
	if err := conn.WritePacket(packet); err != nil {
		t.Fatal(err)
	}
	response, err := conn.ReadPacket()
	if err != nil || len(response) == 0 || response[0] != 0xff {
		t.Fatalf("disabled server must send an error instead of a file request: %x, %v", response, err)
	}
	path := filepath.Join(t.TempDir(), "client.csv")
	if err := os.WriteFile(path, []byte("1\n"), 0600); err != nil {
		t.Fatal(err)
	}
	port := listener.Addr().(*net.TCPAddr).Port
	cmd := exec.Command(mysqlBin, "--no-defaults", "--protocol=tcp", "--ssl-mode=DISABLED", "--local-infile=1", "-h", "127.0.0.1", "-P", fmt.Sprint(port), "-u", "fixture", "default", "-e", fmt.Sprintf("LOAD DATA LOCAL INFILE '%s' INTO TABLE local_t", path))
	cmd.Env = append(os.Environ(), "MYSQL_PWD=fixture-only")
	if out, err := cmd.CombinedOutput(); err == nil {
		t.Fatalf("mysql accepted LOCAL with server capability disabled: %s", out)
	}
}
