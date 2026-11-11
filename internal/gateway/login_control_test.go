package gateway

import (
	"context"
	"database/sql"
	"errors"
	"net"
	"sync"
	"testing"
	"time"

	"github.com/fangyuan468/matrixone-rs/internal/kernel"
	driver "github.com/go-sql-driver/mysql"
)

// These connections and passwords are isolated synthetic fixtures.
func TestLoginRetryIsolationRecoveryAndContention(t *testing.T) {
	path := t.TempDir()
	start := func() (string, func()) {
		t.Helper()
		engine, err := kernel.Open(path)
		if err != nil {
			t.Fatal(err)
		}
		listener, err := net.Listen("tcp", "127.0.0.1:0")
		if err != nil {
			_ = engine.Close()
			t.Fatal(err)
		}
		ctx, cancel := context.WithCancel(context.Background())
		done := make(chan error, 1)
		go func() { done <- Serve(ctx, listener, engine, "fixture", "fixture-only", DefaultMaxConnections) }()
		return listener.Addr().String(), func() {
			cancel()
			select {
			case err := <-done:
				if err != nil {
					t.Error(err)
				}
			case <-time.After(6 * time.Second):
				t.Error("server did not stop")
			}
			if err := engine.Close(); err != nil {
				t.Error(err)
			}
		}
	}
	connect := func(addr, user, password string) *sql.DB {
		t.Helper()
		config := driver.NewConfig()
		config.Net, config.Addr, config.User, config.Passwd = "tcp", addr, user, password
		config.Timeout, config.ReadTimeout, config.WriteTimeout = 2*time.Second, 5*time.Second, 5*time.Second
		connector, err := driver.NewConnector(config)
		if err != nil {
			t.Fatal(err)
		}
		db := sql.OpenDB(connector)
		db.SetMaxOpenConns(1)
		return db
	}
	login := func(addr, user, password string) error {
		db := connect(addr, user, password)
		defer db.Close()
		return db.Ping()
	}
	checkCode := func(err error, code uint16) {
		t.Helper()
		var mysqlErr *driver.MySQLError
		if code == 0 && err == nil {
			return
		}
		if !errors.As(err, &mysqlErr) || mysqlErr.Number != code {
			t.Fatalf("login: expected code %d, got %v", code, err)
		}
	}
	state := func(db *sql.DB, user string, wantCount int, wantStatus string) {
		t.Helper()
		var count int
		var status string
		err := db.QueryRow("SELECT login_attempts, status FROM mo_catalog.mo_user WHERE user_name=?", user).Scan(&count, &status)
		if err != nil || count != wantCount || status != wantStatus {
			t.Fatalf("state for %s: got %d %q %v, want %d %q", user, count, status, err, wantCount, wantStatus)
		}
	}

	addr, stop := start()
	sys := connect(addr, "fixture", "fixture-only")
	execSQL(t, sys, "CREATE ACCOUNT a ADMIN_NAME admin IDENTIFIED BY 'synthetic-admin'")
	execSQL(t, sys, "CREATE ACCOUNT b ADMIN_NAME admin IDENTIFIED BY 'synthetic-admin'")
	admin := connect(addr, "a:admin", "synthetic-admin")
	other := connect(addr, "b:admin", "synthetic-admin")
	execSQL(t, admin, "CREATE USER person IDENTIFIED BY 'synthetic-password'")
	execSQL(t, other, "CREATE USER person IDENTIFIED BY 'synthetic-password'")
	execSQL(t, admin, "SET GLOBAL connection_control_failed_connections_threshold=3")
	execSQL(t, admin, "SET GLOBAL connection_control_max_connection_delay=300000")
	checkCode(login(addr, "a:person", "wrong"), 1045)
	checkCode(login(addr, "a:person", "synthetic-password"), 0)
	checkCode(login(addr, "a:person", "wrong"), 1045)
	if err := login(addr, "a:person:missing_role", "synthetic-password"); err == nil {
		t.Fatal("unknown role was accepted")
	}
	state(admin, "person", 2, "unlock")
	checkCode(login(addr, "a:person", "wrong"), 1045)
	state(admin, "person", 3, "lock")
	checkCode(login(addr, "a:person", "synthetic-password"), 20101)
	checkCode(login(addr, "b:person", "synthetic-password"), 0)
	state(other, "person", 0, "unlock")
	sys.Close()
	admin.Close()
	other.Close()
	stop()

	addr, stop = start()
	defer stop()
	admin = connect(addr, "a:admin", "synthetic-admin")
	defer admin.Close()
	state(admin, "person", 3, "lock")
	checkCode(login(addr, "a:person", "synthetic-password"), 20101)
	execSQL(t, admin, "ALTER USER person UNLOCK")
	state(admin, "person", 0, "unlock")
	checkCode(login(addr, "a:person", "synthetic-password"), 0)

	// A long write transaction must block both valid and invalid passwords;
	// otherwise failed attempts could be skipped while a correct guess succeeds.
	execSQL(t, admin, "USE default")
	execSQL(t, admin, "CREATE TABLE contention (id INT)")
	tx, err := admin.Begin()
	if err != nil {
		t.Fatal(err)
	}
	execSQL(t, tx, "INSERT INTO contention VALUES (1)")
	checkCode(login(addr, "a:person", "wrong"), 1205)
	checkCode(login(addr, "a:person", "synthetic-password"), 1205)
	if err := tx.Rollback(); err != nil {
		t.Fatal(err)
	}
	state(admin, "person", 0, "unlock")

	// Concurrent failures may receive contention, but cannot lose a committed
	// failure or allow a correct login after the threshold has been recorded.
	var wg sync.WaitGroup
	errs := make(chan error, 8)
	for range 8 {
		wg.Go(func() { errs <- login(addr, "a:person", "wrong") })
	}
	wg.Wait()
	close(errs)
	for err := range errs {
		var mysqlErr *driver.MySQLError
		if !errors.As(err, &mysqlErr) || (mysqlErr.Number != 1045 && mysqlErr.Number != 1205 && mysqlErr.Number != 20101) {
			t.Fatalf("unexpected concurrent authentication result: %v", err)
		}
	}
	for {
		var count int
		var status string
		if err := admin.QueryRow("SELECT login_attempts, status FROM mo_catalog.mo_user WHERE user_name='person'").Scan(&count, &status); err != nil {
			t.Fatal(err)
		}
		if status == "lock" {
			if count != 3 {
				t.Fatalf("unexpected locked count %d", count)
			}
			break
		}
		checkCode(login(addr, "a:person", "wrong"), 1045)
	}
	checkCode(login(addr, "a:person", "synthetic-password"), 20101)
	execSQL(t, admin, "DROP USER person")
	execSQL(t, admin, "CREATE USER person IDENTIFIED BY 'synthetic-recreated'")
	state(admin, "person", 0, "unlock")
	checkCode(login(addr, "a:person", "synthetic-recreated"), 0)
}
