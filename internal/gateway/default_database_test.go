package gateway

import (
	"context"
	"database/sql"
	"errors"
	"net"
	"testing"
	"time"

	"github.com/fangyuan468/matrixone-rs/internal/kernel"
	driver "github.com/go-sql-driver/mysql"
)

func TestAuthenticatedSessionDatabaseSelection(t *testing.T) {
	engine, err := kernel.Open(t.TempDir())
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
	t.Cleanup(func() {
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
	})
	connect := func(user, password, database string) *sql.DB {
		t.Helper()
		config := driver.NewConfig()
		config.Net, config.Addr = "tcp", listener.Addr().String()
		config.User, config.Passwd, config.DBName = user, password, database
		config.Timeout, config.ReadTimeout, config.WriteTimeout = 2*time.Second, 5*time.Second, 5*time.Second
		connector, err := driver.NewConnector(config)
		if err != nil {
			t.Fatal(err)
		}
		db := sql.OpenDB(connector)
		db.SetMaxOpenConns(1)
		t.Cleanup(func() { _ = db.Close() })
		return db
	}
	assertDatabase := func(db *sql.DB, want string) {
		t.Helper()
		var got string
		if err := db.QueryRow("SELECT DATABASE()").Scan(&got); err != nil || got != want {
			t.Fatalf("database: got %q, want %q, error %v", got, want, err)
		}
	}
	assertError := func(db *sql.DB, query string, code uint16) {
		t.Helper()
		_, err := db.Exec(query)
		var sqlError *driver.MySQLError
		if !errors.As(err, &sqlError) || sqlError.Number != code {
			t.Fatalf("%s: wanted error %d, got %v", query, code, err)
		}
	}

	system := connect("fixture", "fixture-only", "")
	assertDatabase(system, "")
	assertError(system, "SHOW TABLES", 1046)
	execSQL(t, system, "CREATE DATABASE session_test")
	assertDatabase(system, "")
	assertError(system, "USE absent_db", 1049)
	assertDatabase(system, "")
	execSQL(t, system, "USE session_test")
	execSQL(t, system, "CREATE TABLE t(id INT)")
	assertError(system, "USE absent_db", 1049)
	assertDatabase(system, "session_test")
	assertDatabase(connect("fixture", "fixture-only", "session_test"), "session_test")
	assertDatabase(connect("fixture", "fixture-only", ""), "")
	assertError(connect("fixture", "fixture-only", "absent_db"), "SELECT 1", 1049)

	execSQL(t, system, "CREATE ACCOUNT a ADMIN_NAME admin IDENTIFIED BY 'synthetic-admin'")
	admin := connect("a:admin", "synthetic-admin", "")
	assertDatabase(admin, "")
	assertError(admin, "SHOW TABLES", 1046)
	execSQL(t, admin, "CREATE ROLE r")
	execSQL(t, admin, "CREATE USER u IDENTIFIED BY 'synthetic-user' DEFAULT ROLE r")
	member := connect("a:u:r", "synthetic-user", "")
	assertDatabase(member, "")
	assertError(member, "SHOW TABLES", 20101)
	execSQL(t, admin, "GRANT SHOW TABLES ON DATABASE * TO r")
	assertError(member, "USE default", 20101)
	assertDatabase(member, "")
	assertError(member, "SHOW TABLES", 1046)
	execSQL(t, admin, "GRANT CONNECT ON ACCOUNT * TO r")
	execSQL(t, member, "USE default")
	assertDatabase(member, "default")

	execSQL(t, system, "DROP DATABASE session_test")
	assertDatabase(system, "")
	assertError(system, "SHOW TABLES", 1046)
	assertError(system, "SELECT * FROM t", 1046)
}
