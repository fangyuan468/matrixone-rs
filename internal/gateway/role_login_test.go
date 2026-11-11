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

func TestRoleLoginAndLiveRevocation(t *testing.T) {
	engine, err := kernel.Open(t.TempDir())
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
		t.Cleanup(func() { db.Close() })
		return db
	}
	system := connect("fixture", "fixture-only", "default")
	execSQL(t, system, "CREATE ACCOUNT a ADMIN_NAME admin IDENTIFIED BY 'synthetic-admin'")
	admin := connect("a:admin", "synthetic-admin", "default")
	execSQL(t, admin, "CREATE ROLE r1")
	execSQL(t, admin, "CREATE ROLE r2")
	execSQL(t, admin, "CREATE USER member IDENTIFIED BY 'synthetic-user' DEFAULT ROLE r1")
	execSQL(t, admin, "CREATE TABLE private_t(id INT)")
	execSQL(t, admin, "INSERT INTO private_t VALUES (42)")
	for _, username := range []string{"a:member", "a:member:r1", "a#member#r1"} {
		db := connect(username, "synthetic-user", "")
		var value int
		if err := db.QueryRow("SELECT 1").Scan(&value); err != nil || value != 1 {
			t.Fatalf("login %s: value=%d error=%v", username, value, err)
		}
	}
	for _, tc := range []struct{ user, password string }{
		{"a:member:r2", "synthetic-user"}, {"a:member:r1", "wrong"},
		{"a:missing:r1", "synthetic-user"}, {"missing:member:r1", "synthetic-user"},
		{"a:member:accountadmin", "synthetic-user"},
	} {
		if err := connect(tc.user, tc.password, "").Ping(); err == nil {
			t.Fatalf("unexpected login: %s", tc.user)
		}
	}
	err = connect("a:member:r2", "synthetic-user", "").Ping()
	var mysqlErr *driver.MySQLError
	if !errors.As(err, &mysqlErr) || mysqlErr.Number != 20101 {
		t.Fatalf("ungranted role login returned %v", err)
	}
	member := connect("a:member:r1", "synthetic-user", "")
	for _, db := range []*sql.DB{admin, member} {
		_, err := db.Exec("SELECT mo_ctl('cn','synccommit','')")
		var mysqlErr *driver.MySQLError
		if !errors.As(err, &mysqlErr) || mysqlErr.Number != 20101 {
			t.Fatalf("unauthorized control call: %v", err)
		}
	}
	for _, query := range []string{
		"SELECT id FROM default.private_t", "SELECT (SELECT id FROM default.private_t)",
		"CREATE DATABASE before_grant", "CREATE ROLE unauthorized", "USE default",
	} {
		if _, err := member.Exec(query); err == nil {
			t.Fatalf("unauthorized success: %s", query)
		}
	}
	execSQL(t, admin, "GRANT CREATE DATABASE ON ACCOUNT * TO r1")
	stmt, err := member.Prepare("CREATE DATABASE prepared_db")
	if err != nil {
		t.Fatal(err)
	}
	defer stmt.Close()
	execSQL(t, member, "PREPARE sql_p FROM 'CREATE DATABASE sql_prepared_db'")
	execSQL(t, member, "CREATE DATABASE granted_db")
	execSQL(t, admin, "REVOKE CREATE DATABASE ON ACCOUNT * FROM r1")
	if _, err := member.Exec("CREATE DATABASE revoked_db"); err == nil {
		t.Fatal("revoked privilege retained")
	}
	if _, err := stmt.Exec(); err == nil {
		t.Fatal("binary prepared statement bypassed revocation")
	}
	if _, err := member.Exec("EXECUTE sql_p"); err == nil {
		t.Fatal("SQL prepared statement bypassed revocation")
	}
	execSQL(t, system, "DROP ACCOUNT a")
	if _, err := member.Exec("SELECT 1"); err == nil {
		t.Fatal("deleted account retained access")
	}
	execSQL(t, system, "CREATE ACCOUNT a ADMIN_NAME admin IDENTIFIED BY 'synthetic-new'")
	if _, err := member.Exec("SELECT 1"); err == nil {
		t.Fatal("old user revived after account recreation")
	}
}
