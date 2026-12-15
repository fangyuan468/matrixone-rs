package main

import (
	"bytes"
	"context"
	"log"
	"os"
	"os/exec"
	"path/filepath"
	"regexp"
	"strings"
	"syscall"
	"testing"
	"time"

	"github.com/fangyuan468/matrixone-rs/internal/kernel"
	"github.com/go-mysql-org/go-mysql/client"
)

func TestNonLoopbackServeRequiresExplicitOptIn(t *testing.T) {
	oldArgs := os.Args
	t.Cleanup(func() { os.Args = oldArgs })
	os.Args = []string{"mors", "serve", "--data", t.TempDir(), "--listen", "0.0.0.0:0", "--user", "root"}
	t.Setenv("MORS_PASSWORD", "synthetic")
	if err := run(); err == nil || !strings.Contains(err.Error(), "--allow-non-loopback") {
		t.Fatalf("non-loopback listen without opt-in: %v", err)
	}
}

// make check builds the same binary that users run before executing Go tests.
func TestStandardServiceColumnRestart(t *testing.T) {
	binary, err := filepath.Abs("../../bin/mors")
	if err != nil {
		t.Fatal(err)
	}
	if _, err := os.Stat(binary); os.IsNotExist(err) {
		t.Skip("standard binary not built; run make build")
	} else if err != nil {
		t.Fatal(err)
	}
	data := filepath.Join(t.TempDir(), "data")
	if err := os.Mkdir(data, 0700); err != nil {
		t.Fatal(err)
	}
	ready := regexp.MustCompile(`listening on (127\.0\.0\.1:[0-9]+)`)
	start := func() (*client.Conn, func()) {
		log, err := os.CreateTemp(t.TempDir(), "server-*.log")
		if err != nil {
			t.Fatal(err)
		}
		cmd := exec.Command(binary, "serve", "--data", data, "--listen", "127.0.0.1:0", "--user", "fixture")
		cmd.Env = []string{"MORS_PASSWORD=synthetic-wire-test"}
		cmd.Stdout, cmd.Stderr = log, log
		if err := cmd.Start(); err != nil {
			t.Fatal(err)
		}
		_ = log.Close()
		done := make(chan error, 1)
		go func() { done <- cmd.Wait() }()
		stopped := false
		stop := func() {
			if stopped {
				return
			}
			stopped = true
			_ = cmd.Process.Signal(syscall.SIGTERM)
			select {
			case err := <-done:
				if err != nil {
					t.Errorf("server exit: %v", err)
				}
			case <-time.After(20 * time.Second):
				_ = cmd.Process.Kill()
				<-done
				t.Error("server did not stop")
			}
		}
		t.Cleanup(stop)
		deadline := time.Now().Add(20 * time.Second)
		for time.Now().Before(deadline) {
			contents, _ := os.ReadFile(log.Name())
			if match := ready.FindSubmatch(contents); match != nil {
				conn, err := client.Connect(string(match[1]), "fixture", "synthetic-wire-test", "default")
				if err != nil {
					t.Fatal(err)
				}
				return conn, stop
			}
			time.Sleep(20 * time.Millisecond)
		}
		t.Fatal("server did not become ready")
		return nil, nil
	}
	conn, stop := start()
	_ = conn.Close()
	stop() // No table exists yet: the persisted service marker must survive.
	conn, stop = start()
	for _, q := range []string{"CREATE TABLE wire_t(id INT PRIMARY KEY, v INT)", "INSERT INTO wire_t VALUES(1,10),(2,20)"} {
		if _, err := conn.Execute(q); err != nil {
			t.Fatalf("%s: %v", q, err)
		}
	}
	if _, err := conn.Execute("INSERT INTO wire_t VALUES(2,99)"); err == nil {
		t.Fatal("duplicate key accepted")
	}
	for _, q := range []string{
		"BEGIN",
		"INSERT INTO wire_t VALUES(3,30)",
		"SAVEPOINT keep_row",
		"DELETE FROM wire_t WHERE id=1",
		"ROLLBACK TO SAVEPOINT keep_row",
		"UPDATE wire_t SET v=31 WHERE id=3",
		"COMMIT",
		"BEGIN",
		"INSERT INTO wire_t VALUES(4,40)",
	} {
		if _, err := conn.Execute(q); err != nil {
			t.Fatalf("%s: %v", q, err)
		}
	}
	_ = conn.Close() // Disconnect with the transaction open.
	stop()
	conn, stop = start()
	for q, want := range map[string]struct {
		count int
		last  int64
	}{
		"SELECT v FROM wire_t WHERE id=1":  {1, 10},
		"SELECT v FROM wire_t WHERE id=2":  {1, 20},
		"SELECT v FROM wire_t ORDER BY id": {3, 31},
	} {
		result, err := conn.Execute(q)
		if err != nil {
			t.Fatalf("%s: %v", q, err)
		}
		if result.RowNumber() != want.count {
			t.Fatalf("%s: got %d rows, want %d", q, result.RowNumber(), want.count)
		}
		last, err := result.GetInt(want.count-1, 0)
		if err != nil || last != want.last {
			t.Fatalf("%s: last value %d, want %d: %v", q, last, want.last, err)
		}
	}
	_ = conn.Close()
	stop()
}

func TestServiceInitializationAndLegacyRouting(t *testing.T) {
	dir := t.TempDir()
	actual := filepath.Join(dir, "actual")
	if err := os.Mkdir(actual, 0700); err != nil {
		t.Fatal(err)
	}
	link := filepath.Join(dir, "link")
	if err := os.Symlink(actual, link); err != nil {
		t.Fatal(err)
	}
	linked, err := openService(link, "REPEATABLE-READ", "fixture", "synthetic")
	if err != nil {
		t.Fatal(err)
	}
	linkedSession, err := linked.NewSession()
	if err != nil {
		t.Fatal(err)
	}
	if _, err := linkedSession.Execute(context.Background(), "CREATE TABLE supported(id INT PRIMARY KEY, v TEXT)"); err != nil {
		t.Fatalf("column table with text: %v", err)
	}
	if _, err := linkedSession.Execute(context.Background(), "CREATE TABLE indexed(id INT PRIMARY KEY, v INT, INDEX idx_v(v))"); err != nil {
		t.Fatalf("column table with index: %v", err)
	}
	if _, err := linkedSession.Execute(context.Background(), "CREATE TABLE fk_child(id INT PRIMARY KEY, v INT, FOREIGN KEY(v) REFERENCES supported(id))"); err != nil {
		t.Fatalf("column table with foreign key: %v", err)
	}
	_ = linkedSession.Close()
	_ = linked.Close()
	if report, err := kernel.Verify(actual); err != nil || report.FormatVersion != 91 {
		t.Fatalf("empty symlink target layout: %+v, %v", report, err)
	}
	reopened, err := kernel.Open(link)
	if err != nil {
		t.Fatal(err)
	}
	reopenedSession, err := reopened.NewSession()
	if err != nil {
		t.Fatal(err)
	}
	if _, err := reopenedSession.Execute(context.Background(), "SELECT id FROM supported"); err != nil {
		t.Fatalf("column engine rejected a service store: %v", err)
	}
	_ = reopenedSession.Close()
	_ = reopened.Close()

	path := filepath.Join(t.TempDir(), "data")
	if _, err := openService(path, "REPEATABLE-READ", strings.Repeat("a", 16385), "synthetic"); err == nil {
		t.Fatal("invalid bootstrap identity accepted")
	}
	if info, err := os.Stat(path); err != nil || info.Mode().Perm() != 0700 {
		t.Fatalf("new data directory permissions: %v %v", info, err)
	}
	engine, err := openService(path, "READ-COMMITTED", "fixture", "synthetic")
	if err != nil {
		t.Fatal(err)
	}
	session, err := engine.NewSession()
	if err != nil {
		t.Fatal(err)
	}
	for _, statement := range []string{"CREATE TABLE t(id INT PRIMARY KEY)", "INSERT INTO t VALUES (42)"} {
		if _, err := session.Execute(context.Background(), statement); err != nil {
			t.Fatalf("%s: %v", statement, err)
		}
	}
	if err := session.Close(); err != nil {
		t.Fatal(err)
	}
	if err := engine.Close(); err != nil {
		t.Fatal(err)
	}
	engine, err = openService(path, "READ-COMMITTED", "fixture", "synthetic")
	if err != nil {
		t.Fatal(err)
	}
	session, err = engine.NewSession()
	if err != nil {
		t.Fatal(err)
	}
	for statement, expected := range map[string]string{"SELECT id FROM t": "42", "SELECT @@transaction_isolation": `"READ-COMMITTED"`} {
		result, err := session.Execute(context.Background(), statement)
		if err != nil || len(result.Rows) != 1 || string(result.Rows[0][0].Value) != expected {
			t.Fatalf("%s: %+v %v", statement, result, err)
		}
	}
	_ = session.Close()
	_ = engine.Close()

	legacyParent := t.TempDir()
	legacy := filepath.Join(legacyParent, "legacy")
	engine, err = kernel.Open(legacy)
	if err != nil {
		t.Fatal(err)
	}
	session, err = engine.NewSession()
	if err != nil {
		t.Fatal(err)
	}
	for _, statement := range []string{"CREATE TABLE old(id INT PRIMARY KEY, v TEXT)", "INSERT INTO old VALUES(1, 'legacy')", "CREATE TABLE legacy_probe(id INT PRIMARY KEY, v INT, INDEX idx_v(v))"} {
		if _, err := session.Execute(context.Background(), statement); err != nil {
			t.Fatalf("%s: %v", statement, err)
		}
	}
	_ = session.Close()
	_ = engine.Close()
	if err := os.Chmod(legacyParent, 0500); err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { _ = os.Chmod(legacyParent, 0700) })
	engine, err = openService(legacy, "REPEATABLE-READ", "fixture", "synthetic")
	if err != nil {
		t.Fatalf("service reopen of a column store: %v", err)
	}
	session, err = engine.NewSession()
	if err != nil {
		t.Fatal(err)
	}
	result, err := session.Execute(context.Background(), "SELECT v FROM old WHERE id=1")
	if err != nil || len(result.Rows) != 1 || string(result.Rows[0][0].Value) != `"legacy"` {
		t.Fatalf("service read of column store: %+v %v", result, err)
	}
	_ = session.Close()
	_ = engine.Close()
	engine, err = kernel.Open(legacy)
	if err != nil {
		t.Fatal(err)
	}
	defer engine.Close()
	session, err = engine.NewSession()
	if err != nil {
		t.Fatal(err)
	}
	defer session.Close()
	result, err = session.Execute(context.Background(), "SELECT v FROM old WHERE id=1")
	if err != nil || len(result.Rows) != 1 || string(result.Rows[0][0].Value) != `"legacy"` {
		t.Fatalf("legacy row: %+v %v", result, err)
	}
}

func TestServiceRetryWithReadOnlyParent(t *testing.T) {
	parent := t.TempDir()
	data := filepath.Join(parent, "volume")
	if err := os.Mkdir(data, 0700); err != nil {
		t.Fatal(err)
	}
	if err := os.Chmod(parent, 0500); err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { _ = os.Chmod(parent, 0700) })
	oldArgs, oldOutput := os.Args, log.Writer()
	t.Cleanup(func() { os.Args = oldArgs; log.SetOutput(oldOutput) })
	os.Args = []string{"mors", "serve", "--data", data, "--listen", "127.0.0.1:0", "--user", strings.Repeat("a", 16385)}
	t.Setenv("MORS_PASSWORD", "synthetic")
	var output bytes.Buffer
	log.SetOutput(&output)
	if err := run(); err == nil {
		t.Fatal("invalid bootstrap identity accepted")
	}
	if strings.Contains(output.String(), "listening on") {
		t.Fatal("service announced readiness after failed bootstrap")
	}
	for i := 0; i < 2; i++ {
		engine, err := openService(data, "READ-COMMITTED", "fixture", "synthetic")
		if err != nil {
			t.Fatalf("attempt %d: %v", i, err)
		}
		session, err := engine.NewSession()
		if err != nil {
			t.Fatal(err)
		}
		if i == 0 {
			if _, err := session.Execute(context.Background(), "CREATE TABLE t(id INT PRIMARY KEY, v TEXT)"); err != nil {
				t.Fatalf("column table with text: %v", err)
			}
			if _, err := session.Execute(context.Background(), "CREATE TABLE indexed(id INT PRIMARY KEY, v INT, INDEX idx_v(v))"); err != nil {
				t.Fatalf("column table with index: %v", err)
			}
			if _, err := session.Execute(context.Background(), "CREATE TABLE fk_child(id INT PRIMARY KEY, v INT, FOREIGN KEY(v) REFERENCES t(id))"); err != nil {
				t.Fatalf("column table with foreign key: %v", err)
			}
		}
		if err := session.Close(); err != nil {
			t.Fatal(err)
		}
		if err := engine.Close(); err != nil {
			t.Fatal(err)
		}
		if report, err := kernel.Verify(data); err != nil || report.FormatVersion != 91 {
			t.Fatalf("retry %d database layout: %+v, %v", i, report, err)
		}
	}
}

func TestBootstrapMismatchDoesNotAnnounceReadiness(t *testing.T) {
	path := t.TempDir()
	engine, err := kernel.Open(path)
	if err != nil {
		t.Fatal(err)
	}
	if err := engine.InitializeBootstrap("root", [20]byte{1}); err != nil {
		t.Fatal(err)
	}
	if err := engine.Close(); err != nil {
		t.Fatal(err)
	}
	oldArgs, oldOutput := os.Args, log.Writer()
	t.Cleanup(func() { os.Args = oldArgs; log.SetOutput(oldOutput) })
	os.Args = []string{"mors", "serve", "--data", path, "--listen", "127.0.0.1:0", "--user", "other"}
	t.Setenv("MORS_PASSWORD", "synthetic")
	var output bytes.Buffer
	log.SetOutput(&output)
	if err := run(); err == nil {
		t.Fatal("mismatched bootstrap name accepted")
	}
	if strings.Contains(output.String(), "listening on") {
		t.Fatal("server announced readiness before bootstrap initialization")
	}
}

func TestVerifySubcommandAcceptsHealthyAndRejectsMissingStore(t *testing.T) {
	path := t.TempDir()
	engine, err := openService(path, "READ-COMMITTED", "fixture", "synthetic")
	if err != nil {
		t.Fatal(err)
	}
	session, err := engine.NewSession()
	if err != nil {
		t.Fatal(err)
	}
	if _, err := session.Execute(context.Background(), "CREATE TABLE t(id INT PRIMARY KEY, v TEXT)"); err != nil {
		t.Fatal(err)
	}
	if _, err := session.Execute(context.Background(), "INSERT INTO t VALUES (1, 'ok')"); err != nil {
		t.Fatal(err)
	}
	_ = session.Close()
	if err := engine.Close(); err != nil {
		t.Fatal(err)
	}

	oldArgs := os.Args
	t.Cleanup(func() { os.Args = oldArgs })
	os.Args = []string{"mors", "verify", "--data", path}
	if err := run(); err != nil {
		t.Fatalf("mors verify failed on healthy store: %v", err)
	}

	os.Args = []string{"mors", "verify", "--data", filepath.Join(t.TempDir(), "missing")}
	if err := run(); err == nil {
		t.Fatal("mors verify accepted missing store")
	}
}
