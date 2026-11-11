package gateway

import (
	"context"
	"database/sql"
	"net"
	"testing"
	"time"

	"github.com/fangyuan468/matrixone-rs/internal/kernel"
	driver "github.com/go-sql-driver/mysql"
)

func TestSystemRoleSessionCannotEscalateOrRevive(t *testing.T) {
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
	go func() { done <- Serve(ctx, listener, engine, "fixture", "synthetic-admin", DefaultMaxConnections) }()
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
	connect := func(user, password string) *sql.DB {
		t.Helper()
		config := driver.NewConfig()
		config.Net, config.Addr, config.User, config.Passwd = "tcp", listener.Addr().String(), user, password
		config.Timeout, config.ReadTimeout, config.WriteTimeout = 2*time.Second, 5*time.Second, 5*time.Second
		connector, err := driver.NewConnector(config)
		if err != nil {
			t.Fatal(err)
		}
		db := sql.OpenDB(connector)
		db.SetMaxOpenConns(1)
		t.Cleanup(func() { db.Close() })
		return db
	}
	sys := connect("fixture", "synthetic-admin")
	execSQL(t, sys, "CREATE ROLE r")
	execSQL(t, sys, "CREATE USER u IDENTIFIED BY 'synthetic-user' DEFAULT ROLE r")
	execSQL(t, sys, "GRANT CREATE DATABASE ON ACCOUNT * TO r")
	user := connect("sys:u:r", "synthetic-user")
	execSQL(t, user, "CREATE DATABASE mine")
	execSQL(t, user, "CREATE TABLE mine.t(id INT)")
	execSQL(t, user, "INSERT INTO mine.t VALUES (42)")
	var value int
	if err := user.QueryRow("SELECT id FROM mine.t").Scan(&value); err != nil || value != 42 {
		t.Fatalf("system user query: %d %v", value, err)
	}
	for _, statement := range []string{"CREATE ACCOUNT forbidden ADMIN_NAME a IDENTIFIED BY 'synthetic'", "CREATE ROLE forbidden", "DROP USER u"} {
		if _, err := user.Exec(statement); err == nil {
			t.Fatalf("unauthorized success: %s", statement)
		}
	}
	execSQL(t, sys, "DROP ROLE r")
	if _, err := user.Exec("SELECT 1"); err == nil {
		t.Fatal("deleted role retained old connection")
	}
	execSQL(t, sys, "CREATE ROLE r")
	if _, err := user.Exec("SELECT 1"); err == nil {
		t.Fatal("recreated role revived old connection")
	}
	if err := connect("sys:u:r", "synthetic-user").Ping(); err == nil {
		t.Fatal("recreated role revived old login")
	}
}
