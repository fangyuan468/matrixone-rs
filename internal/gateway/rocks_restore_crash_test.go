//go:build unix

package gateway

import (
	"bufio"
	"context"
	"database/sql"
	"errors"
	"fmt"
	"net"
	"os"
	"os/exec"
	"path/filepath"
	"strings"
	"syscall"
	"testing"
	"time"

	"github.com/fangyuan468/matrixone-rs/internal/kernel"
	driver "github.com/go-sql-driver/mysql"
)

func TestRocksRestoreCrashServer(t *testing.T) {
	path := os.Getenv("MORS_RESTORE_CRASH_PATH")
	if path == "" {
		return
	}
	engine, err := kernel.OpenService(path, "READ-COMMITTED", false)
	if err != nil {
		t.Fatal(err)
	}
	listener, err := net.Listen("tcp", "127.0.0.1:0")
	if err != nil {
		t.Fatal(err)
	}
	fmt.Printf("MORS_RESTORE_ADDRESS=%s\n", listener.Addr())
	if err := Serve(context.Background(), listener, engine, "fixture", "fixture-only", DefaultMaxConnections); err != nil {
		t.Fatal(err)
	}
}

// Set only for a bridge built with restore-crash-test; ordinary make check
// compiles this harness without enabling native injection.
func TestRocksRestoreWireCrash(t *testing.T) {
	if os.Getenv("MORS_RUN_RESTORE_CRASH") != "1" {
		t.Skip("requires instrumented native bridge")
	}
	for _, scope := range []string{"table", "database", "account", "cluster"} {
		for _, stage := range []string{"after_object_sync", "after_stage_replace", "before_commit", "after_commit"} {
			t.Run(scope+"/"+stage, func(t *testing.T) { restoreWireCrash(t, scope, stage) })
		}
	}
}

func restoreWireCrash(t *testing.T, scope, stage string) {
	t.Helper()
	root := t.TempDir()
	binary, err := os.Executable()
	if err != nil {
		t.Fatal(err)
	}
	start := func(crashStage string) (*exec.Cmd, string, <-chan string) {
		t.Helper()
		cmd := exec.Command(binary, "-test.run=^TestRocksRestoreCrashServer$")
		// Remove inherited controls so only this child can arm the checkpoint.
		for _, e := range os.Environ() {
			if !strings.HasPrefix(e, "MORS_RESTORE_CRASH_PATH=") && !strings.HasPrefix(e, "MORS_RESTORE_CRASH_STAGE=") {
				cmd.Env = append(cmd.Env, e)
			}
		}
		cmd.Env = append(cmd.Env, "MORS_RESTORE_CRASH_PATH="+filepath.Join(root, "db"), "MORS_RESTORE_CRASH_STAGE="+crashStage)
		stdout, err := cmd.StdoutPipe()
		if err != nil {
			t.Fatal(err)
		}
		stderr, err := cmd.StderrPipe()
		if err != nil {
			t.Fatal(err)
		}
		if err := cmd.Start(); err != nil {
			t.Fatal(err)
		}
		t.Cleanup(func() { _ = cmd.Process.Kill(); _ = cmd.Wait() })
		address := make(chan string, 1)
		startupFailure := make(chan string, 1)
		events := make(chan string, 1)
		go func() {
			s := bufio.NewScanner(stdout)
			var startup strings.Builder
			ready := false
			for s.Scan() {
				if strings.HasPrefix(s.Text(), "MORS_RESTORE_ADDRESS=") {
					address <- strings.TrimPrefix(s.Text(), "MORS_RESTORE_ADDRESS=")
					ready = true
				} else if !ready {
					fmt.Fprintln(&startup, s.Text())
				}
			}
			if !ready {
				startupFailure <- startup.String()
			}
		}()
		go func() {
			defer close(events)
			s := bufio.NewScanner(stderr)
			for s.Scan() {
				if strings.HasPrefix(s.Text(), "MORS_RESTORE_CRASH ") {
					events <- s.Text()
				}
			}
		}()
		select {
		case addr := <-address:
			if host, _, err := net.SplitHostPort(addr); err != nil || host != "127.0.0.1" {
				t.Fatalf("invalid address %q: %v", addr, err)
			}
			return cmd, addr, events
		case diagnostic := <-startupFailure:
			t.Fatalf("server exited during startup:\n%s", diagnostic)
			return nil, "", nil
		case <-time.After(30 * time.Second):
			t.Fatal("server startup timeout")
			return nil, "", nil
		}
	}
	connect := func(addr, user, pass string) *sql.DB {
		t.Helper()
		cfg := driver.NewConfig()
		cfg.Net = "tcp"
		cfg.Addr = addr
		cfg.User = user
		cfg.Passwd = pass
		cfg.DBName = "default"
		cfg.Timeout = 5 * time.Second
		cfg.ReadTimeout = 30 * time.Second
		cfg.WriteTimeout = 5 * time.Second
		connector, err := driver.NewConnector(cfg)
		if err != nil {
			t.Fatal(err)
		}
		db := sql.OpenDB(connector)
		db.SetMaxOpenConns(1)
		t.Cleanup(func() { _ = db.Close() })
		if err := db.Ping(); err != nil {
			t.Fatal(err)
		}
		return db
	}
	kill := func(cmd *exec.Cmd) {
		t.Helper()
		if err := cmd.Process.Kill(); err != nil {
			t.Fatalf("kill: %v", err)
		}
		err := cmd.Wait()
		exit, ok := err.(*exec.ExitError)
		if !ok {
			t.Fatalf("expected killed process: %v", err)
		}
		status, ok := exit.Sys().(syscall.WaitStatus)
		if !ok || !status.Signaled() || status.Signal() != syscall.SIGKILL {
			t.Fatalf("expected SIGKILL: %v", err)
		}
	}
	cmd, addr, _ := start("")
	sys := connect(addr, "fixture", "fixture-only")
	clients := []*sql.DB{sys}
	if scope == "cluster" {
		for _, name := range []string{"tenant_a", "tenant_b"} {
			execSQL(t, sys, "CREATE ACCOUNT "+name+" ADMIN_NAME admin IDENTIFIED BY 'synthetic'")
			clients = append(clients, connect(addr, name+":admin", "synthetic"))
		}
		clients = clients[1:]
	}
	for _, db := range clients {
		for _, q := range []string{
			"CREATE DATABASE app", "CREATE TABLE app.a(id INT PRIMARY KEY, v INT, KEY k(v))", "CREATE TABLE app.b(id INT PRIMARY KEY, v INT)",
			"INSERT INTO app.a VALUES(1,10)", "INSERT INTO app.b VALUES(1,10)",
		} {
			execSQL(t, db, q)
		}
	}
	create, restore := "", ""
	switch scope {
	case "table":
		create = "CREATE SNAPSHOT saved FOR TABLE app a"
		restore = "RESTORE TABLE app.a{snapshot='saved'}"
	case "database":
		create = "CREATE SNAPSHOT saved FOR DATABASE app"
		restore = "RESTORE DATABASE app{snapshot='saved'}"
	case "account":
		create = "CREATE SNAPSHOT saved FOR ACCOUNT sys"
		restore = "RESTORE ACCOUNT sys{snapshot='saved'}"
	case "cluster":
		create = "CREATE SNAPSHOT saved FOR CLUSTER"
		restore = "RESTORE CLUSTER{snapshot='saved'}"
	}
	execSQL(t, sys, create)
	for _, db := range clients {
		execSQL(t, db, "INSERT INTO app.a VALUES(2,20)")
		execSQL(t, db, "INSERT INTO app.b VALUES(2,20)")
	}
	kill(cmd)
	cmd, addr, events := start(stage)
	sys = connect(addr, "fixture", "fixture-only")
	objects := func() map[string]bool {
		t.Helper()
		found := make(map[string]bool)
		err := filepath.WalkDir(filepath.Join(root, "db"), func(path string, entry os.DirEntry, err error) error {
			if err != nil {
				return err
			}
			if !entry.IsDir() && strings.HasSuffix(entry.Name(), ".mobj") {
				found[path] = true
			}
			return nil
		})
		if err != nil {
			t.Fatal(err)
		}
		return found
	}
	beforeObjects := objects()
	// Pin one connection so database/sql cannot transparently retry RESTORE.
	conn, err := sys.Conn(context.Background())
	if err != nil {
		t.Fatal(err)
	}
	defer conn.Close()
	result := make(chan error, 1)
	go func() { _, err := conn.ExecContext(context.Background(), restore); result <- err }()
	marker := "MORS_RESTORE_CRASH operation=RESTORE stage=" + stage
	timer := time.NewTimer(30 * time.Second)
	defer timer.Stop()
	for {
		select {
		case line, ok := <-events:
			if !ok {
				t.Fatal("server exited before RESTORE checkpoint")
			}
			if strings.HasPrefix(line, "MORS_RESTORE_CRASH ") {
				if line != marker {
					t.Fatalf("unexpected marker %q", line)
				}
				t.Log(line)
				goto reached
			}
		case err := <-result:
			t.Fatalf("RESTORE returned before checkpoint: %v", err)
		case <-timer.C:
			t.Fatal("RESTORE checkpoint timeout; verify feature is linked")
		}
	}
reached:
	atCheckpoint := objects()
	newObjects := make(map[string]bool)
	for path := range atCheckpoint {
		if !beforeObjects[path] {
			newObjects[path] = true
		}
	}
	if len(newObjects) == 0 {
		t.Fatal("RESTORE checkpoint did not produce an object")
	}
	t.Logf("new object files at checkpoint: %d", len(newObjects))
	kill(cmd)
	select {
	case err := <-result:
		if err == nil {
			t.Fatal("RESTORE acknowledged despite SIGKILL")
		}
		var sqlError *driver.MySQLError
		if errors.As(err, &sqlError) {
			t.Fatalf("expected connection interruption, got SQL error: %v", err)
		}
		t.Logf("client interrupted: %v", err)
	case <-time.After(10 * time.Second):
		t.Fatal("client did not observe disconnect")
	}
	cmd, addr, _ = start("")
	defer kill(cmd)
	sys = connect(addr, "fixture", "fixture-only")
	clients = []*sql.DB{sys}
	if scope == "cluster" {
		clients = []*sql.DB{connect(addr, "tenant_a:admin", "synthetic"), connect(addr, "tenant_b:admin", "synthetic")}
	}
	check := func(db *sql.DB, table string, want int) {
		t.Helper()
		var got int
		if err := db.QueryRow("SELECT count(*) FROM app." + table).Scan(&got); err != nil || got != want {
			t.Fatalf("%s count=%d want=%d: %v", table, got, want, err)
		}
		if err := db.QueryRow("SELECT count(*) FROM app." + table + " WHERE v=20").Scan(&got); err != nil || got != want-1 {
			t.Fatalf("%s index/value probe=%d want=%d: %v", table, got, want-1, err)
		}
		if err := db.QueryRow("SELECT count(*) FROM app." + table + " {snapshot='saved'}").Scan(&got); err != nil || got != 1 {
			t.Fatalf("%s history=%d: %v", table, got, err)
		}
	}
	for _, db := range clients {
		want := 2
		if stage == "after_commit" {
			want = 1
		}
		check(db, "a", want)
		brother := want
		if scope == "table" {
			brother = 2
		}
		check(db, "b", brother)
	}
	if stage == "after_commit" {
		afterObjects := objects()
		retained := 0
		for path := range newObjects {
			if afterObjects[path] {
				retained++
			}
		}
		if retained == 0 {
			t.Fatal("no committed RESTORE object survived reopen")
		}
		t.Logf("new object files retained after reopen: %d", retained)
	}
	execSQL(t, sys, restore)
	for _, db := range clients {
		check(db, "a", 1)
		brother := 1
		if scope == "table" {
			brother = 2
		}
		check(db, "b", brother)
	}
	t.Logf("scope=%s stage=%s recovered and restored again", scope, stage)
}
