package gateway

import (
	"context"
	"database/sql"
	"net"
	"sync"
	"testing"
	"time"

	"github.com/fangyuan468/matrixone-rs/internal/kernel"
	driver "github.com/go-sql-driver/mysql"
)

func TestPasswordChangeReconnectAndRecovery(t *testing.T) {
	path := t.TempDir()
	start := func() (string, func()) {
		t.Helper()
		engine, err := kernel.Open(path)
		if err != nil {
			t.Fatal(err)
		}
		listener, err := net.Listen("tcp", "127.0.0.1:0")
		if err != nil {
			t.Fatal(err)
		}
		ctx, cancel := context.WithCancel(context.Background())
		done := make(chan error, 1)
		go func() { done <- Serve(ctx, listener, engine, "fixture", "fixture-only", DefaultMaxConnections) }()
		var once sync.Once
		stop := func() {
			once.Do(func() {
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
		}
		t.Cleanup(stop)
		return listener.Addr().String(), stop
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
		t.Cleanup(func() { db.Close() })
		return db
	}
	check := func(addr, user, password string, want bool) {
		t.Helper()
		db := connect(addr, user, password)
		err := db.Ping()
		db.Close()
		if (err == nil) != want {
			t.Fatalf("login %s: want success=%t, error=%v", user, want, err)
		}
	}
	addr, stop := start()
	system := connect(addr, "fixture", "fixture-only")
	if _, err := system.Exec("ALTER USER IF EXISTS fixture IDENTIFIED BY 'synthetic-new'"); err == nil {
		t.Fatal("unknown system bootstrap credential was reported as changed")
	}
	execSQL(t, system, "CREATE ACCOUNT a ADMIN_NAME 'admin' IDENTIFIED BY 'synthetic-admin-old'")
	execSQL(t, system, "CREATE ACCOUNT b ADMIN_NAME 'admin' IDENTIFIED BY 'synthetic-admin-old'")
	admin := connect(addr, "a:admin", "synthetic-admin-old")
	execSQL(t, admin, "CREATE USER member IDENTIFIED BY 'synthetic-user-old'")
	member := connect(addr, "a:member", "synthetic-user-old")
	if err := member.Ping(); err != nil {
		t.Fatal(err)
	}
	for _, statement := range []string{
		"ALTER USER member IDENTIFIED BY 'synthetic-denied'",
		"ALTER USER admin IDENTIFIED BY 'synthetic-denied'",
	} {
		if _, err := member.Exec(statement); err == nil {
			t.Fatal("ordinary user altered a password")
		}
	}
	for _, statement := range []string{
		"ALTER USER member IDENTIFIED BY ''",
		"ALTER USER member IDENTIFIED BY 'synthetic-denied' LOCK",
		"ALTER USER member IDENTIFIED BY 'synthetic-denied', admin IDENTIFIED BY 'synthetic-denied'",
		"ALTER USER missing IDENTIFIED BY 'synthetic-denied'",
	} {
		if _, err := admin.Exec(statement); err == nil {
			t.Fatal("unsupported ALTER USER succeeded")
		}
	}
	execSQL(t, admin, "ALTER USER IF EXISTS missing IDENTIFIED BY 'synthetic-new'")
	execSQL(t, admin, "ALTER USER 'admin' IDENTIFIED BY 'synthetic-admin-new'")
	execSQL(t, admin, "ALTER USER member IDENTIFIED BY 'synthetic-user-new'")
	// Both original TCP sessions remain usable even though reconnect must use the new secret.
	execSQL(t, member, "SELECT 1")
	execSQL(t, admin, "SELECT 1")
	check(addr, "a:admin", "synthetic-admin-old", false)
	check(addr, "a:admin:accountadmin", "synthetic-admin-new", true)
	check(addr, "a:member", "synthetic-user-old", false)
	check(addr, "a:member", "synthetic-user-new", true)
	check(addr, "b:admin", "synthetic-admin-old", true)
	execSQL(t, system, "CREATE USER sysuser IDENTIFIED BY 'synthetic-sys-old'")
	execSQL(t, system, "ALTER USER sysuser IDENTIFIED BY 'synthetic-sys-new'")
	check(addr, "sys:sysuser", "synthetic-sys-old", false)
	check(addr, "sys:sysuser", "synthetic-sys-new", true)
	stop()
	addr, _ = start()
	check(addr, "a:admin", "synthetic-admin-old", false)
	check(addr, "a:admin", "synthetic-admin-new", true)
	check(addr, "a:member", "synthetic-user-new", true)
	check(addr, "sys:sysuser", "synthetic-sys-new", true)
	check(addr, "b:admin", "synthetic-admin-old", true)
}
