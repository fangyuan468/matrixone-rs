//go:build unix

package gateway

import (
	"bufio"
	"context"
	"database/sql"
	"fmt"
	"net"
	"os"
	"os/exec"
	"path/filepath"
	"strings"
	"testing"
	"time"

	"github.com/fangyuan468/matrixone-rs/internal/kernel"
	driver "github.com/go-sql-driver/mysql"
)

func TestRocksLoadCrashServer(t *testing.T) {
	path := os.Getenv("MORS_LOAD_CRASH_PATH")
	if path == "" {
		return
	}
	engine, err := kernel.Open(path)
	if err != nil {
		t.Fatal(err)
	}
	listener, err := net.Listen("tcp", "127.0.0.1:0")
	if err != nil {
		t.Fatal(err)
	}
	fmt.Printf("MORS_LOAD_ADDRESS=%s\n", listener.Addr())
	if err := Serve(context.Background(), listener, engine, "fixture", "fixture-only", DefaultMaxConnections); err != nil {
		t.Fatal(err)
	}
}

func TestRocksLoadServerCrashBeforeAndAfterPublish(t *testing.T) {
	root := t.TempDir()
	binary, err := os.Executable()
	if err != nil {
		t.Fatal(err)
	}
	start := func() (*exec.Cmd, *sql.DB) {
		t.Helper()
		cmd := exec.Command(binary, "-test.run=^TestRocksLoadCrashServer$")
		cmd.Env = append(os.Environ(), "MORS_LOAD_CRASH_PATH="+filepath.Join(root, "db"))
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
		go func() {
			scanner := bufio.NewScanner(stderr)
			for scanner.Scan() {
			}
		}()
		line := make(chan string, 1)
		go func() {
			scanner := bufio.NewScanner(stdout)
			for scanner.Scan() {
				if strings.HasPrefix(scanner.Text(), "MORS_LOAD_ADDRESS=") {
					line <- strings.TrimPrefix(scanner.Text(), "MORS_LOAD_ADDRESS=")
					return
				}
			}
		}()
		var address string
		select {
		case address = <-line:
			t.Logf("SQL server %s", address)
		case <-time.After(15 * time.Second):
			_ = cmd.Process.Kill()
			t.Fatal("server startup timed out")
		}
		config := driver.NewConfig()
		config.Net = "tcp"
		config.Addr = address
		config.User = "fixture"
		config.Passwd = "fixture-only"
		config.DBName = "default"
		config.Timeout = 3 * time.Second
		db, err := sql.Open("mysql", config.FormatDSN())
		if err != nil {
			t.Fatal(err)
		}
		return cmd, db
	}
	stop := func(cmd *exec.Cmd, db *sql.DB) { _ = cmd.Process.Kill(); _ = cmd.Wait(); _ = db.Close() }
	cmd, db := start()
	execSQL(t, db, "CREATE TABLE items(id INT PRIMARY KEY, day DATE, amount DECIMAL(10,2), payload VARCHAR(800))")
	fifo := filepath.Join(root, "input.fifo")
	if err := exec.Command("mkfifo", fifo).Run(); err != nil {
		t.Fatal(err)
	}
	statement := func(path string) string {
		return fmt.Sprintf("LOAD DATA INFILE '%s' INTO TABLE items FIELDS TERMINATED BY '|' LINES TERMINATED BY '\\n'", path)
	}
	loading := make(chan error, 1)
	go func() { _, err := db.Exec(statement(fifo)); loading <- err }()
	writerDone := make(chan struct{})
	go func() {
		defer close(writerDone)
		file, err := os.OpenFile(fifo, os.O_WRONLY, 0)
		if err != nil {
			return
		}
		defer file.Close()
		payload := strings.Repeat("x", 700)
		for i := 0; i < 20000; i++ {
			if _, err := fmt.Fprintf(file, "%d|2020-01-01|1.25|%s|\n", i, payload); err != nil {
				return
			}
		}
		<-loading // Hold EOF until the server is killed.
	}()
	dbDir := filepath.Join(root, "db")
	storeBytes := func() int64 {
		return dirBytes(dbDir) + dirBytes(dbDir+".objects")
	}
	baseline := storeBytes()
	deadline := time.Now().Add(20 * time.Second)
	for storeBytes() < baseline+(256<<10) {
		if time.Now().After(deadline) {
			t.Fatalf("database did not grow before timeout (baseline=%d now=%d)", baseline, storeBytes())
		}
		time.Sleep(50 * time.Millisecond)
	}
	stop(cmd, db)
	select {
	case <-writerDone:
	case <-time.After(5 * time.Second):
		t.Fatal("FIFO writer did not stop")
	}
	cmd, db = start()
	var count int
	if err := db.QueryRow("SELECT count(*) FROM items").Scan(&count); err != nil || count != 0 {
		t.Fatalf("before publish count=%d err=%v", count, err)
	}
	t.Logf("after kill before publish: count=%d", count)
	input := filepath.Join(root, "input.tbl")
	var content strings.Builder
	for i := 11999; i >= 0; i-- {
		day := "2021-01-01"
		if i < 6000 {
			day = "2020-01-01"
		}
		fmt.Fprintf(&content, "%d|%s|1.25|%s|\n", i, day, strings.Repeat("x", 40))
	}
	if err := os.WriteFile(input, []byte(content.String()), 0600); err != nil {
		t.Fatal(err)
	}
	execSQL(t, db, statement(input))
	var filtered int
	if err := db.QueryRow("SELECT count(*) FROM items WHERE day < date '2021-01-01' AND day >= date '2020-01-01'").Scan(&filtered); err != nil || filtered != 6000 {
		t.Fatalf("filtered count=%d err=%v", filtered, err)
	}
	var total string
	if err := db.QueryRow("SELECT sum(amount) FROM items WHERE day < date '2021-01-01' AND day >= date '2020-01-01'").Scan(&total); err != nil || total != "7500.00" {
		t.Fatalf("decimal sum=%q err=%v", total, err)
	}
	var idSum int64
	if err := db.QueryRow("SELECT sum(id) FROM items WHERE day < date '2021-01-01' AND day >= date '2020-01-01'").Scan(&idSum); err != nil || idSum != 17997000 {
		t.Fatalf("id/date alignment sum=%d err=%v", idSum, err)
	}
	execSQL(t, db, "UPDATE items SET amount = 2.50 WHERE id = 1")
	execSQL(t, db, "DELETE FROM items WHERE id = 2")
	if err := db.QueryRow("SELECT sum(amount) FROM items WHERE day < date '2021-01-01' AND day >= date '2020-01-01'").Scan(&total); err != nil || total != "7500.00" {
		t.Fatalf("sum after update/delete=%q err=%v", total, err)
	}
	if err := db.QueryRow("SELECT amount FROM items WHERE id = 1").Scan(&total); err != nil || total != "2.50" {
		t.Fatalf("updated decimal=%q err=%v", total, err)
	}
	if err := db.QueryRow("SELECT count(*) FROM items WHERE id = 2").Scan(&filtered); err != nil || filtered != 0 {
		t.Fatalf("deleted count=%d err=%v", filtered, err)
	}
	stop(cmd, db)
	cmd, db = start()
	defer stop(cmd, db)
	if err := db.QueryRow("SELECT count(*) FROM items").Scan(&count); err != nil || count != 11999 {
		t.Fatalf("after publish count=%d err=%v", count, err)
	}
	t.Logf("after kill after publish: count=%d", count)
	if err := db.QueryRow("SELECT sum(amount) FROM items WHERE day < date '2021-01-01' AND day >= date '2020-01-01'").Scan(&total); err != nil || total != "7500.00" {
		t.Fatalf("reopened sum=%q err=%v", total, err)
	}
	for _, table := range []struct{ name, primary string }{
		{"composite_items", ", PRIMARY KEY(id, day)"},
		{"hidden_items", ""},
	} {
		execSQL(t, db, fmt.Sprintf("CREATE TABLE %s(id INT, day DATE, amount DECIMAL(10,2), payload VARCHAR(800)%s)", table.name, table.primary))
		execSQL(t, db, strings.Replace(statement(input), "INTO TABLE items", "INTO TABLE "+table.name, 1))
		if err := db.QueryRow("SELECT count(*) FROM " + table.name + " WHERE day < date '2021-01-01' AND day >= date '2020-01-01'").Scan(&filtered); err != nil || filtered != 6000 {
			t.Fatalf("%s filtered count=%d err=%v", table.name, filtered, err)
		}
		if err := db.QueryRow("SELECT sum(amount) FROM " + table.name + " WHERE day < date '2021-01-01' AND day >= date '2020-01-01'").Scan(&total); err != nil || total != "7500.00" {
			t.Fatalf("%s decimal sum=%q err=%v", table.name, total, err)
		}
		if err := db.QueryRow("SELECT sum(id) FROM " + table.name + " WHERE day < date '2021-01-01' AND day >= date '2020-01-01'").Scan(&idSum); err != nil || idSum != 17997000 {
			t.Fatalf("%s id/date alignment sum=%d err=%v", table.name, idSum, err)
		}
	}
}

func dirBytes(path string) int64 {
	var total int64
	_ = filepath.Walk(path, func(_ string, info os.FileInfo, err error) error {
		if err == nil && info != nil && info.Mode().IsRegular() {
			total += info.Size()
		}
		return nil
	})
	return total
}
