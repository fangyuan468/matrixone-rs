package gateway

import (
	"context"
	"errors"
	"testing"
	"time"

	driver "github.com/go-sql-driver/mysql"
)

func TestBinaryPreparedKeepsPrepareDatabaseAfterUse(t *testing.T) {
	db, stop := startTestServer(t, t.TempDir())
	defer stop()
	ctx, cancel := context.WithTimeout(context.Background(), 45*time.Second)
	defer cancel()
	conn, err := db.Conn(ctx)
	if err != nil {
		t.Fatal(err)
	}
	defer conn.Close()
	exec := func(query string) {
		t.Helper()
		if _, err := conn.ExecContext(ctx, query); err != nil {
			t.Fatal(query, err)
		}
	}
	for _, database := range []string{"prepared_a", "prepared_b"} {
		exec("CREATE DATABASE " + database)
		exec("USE " + database)
		exec("CREATE TABLE anchor(id INT PRIMARY KEY, v INT)")
	}
	exec("INSERT INTO prepared_a.anchor VALUES (1, 101)")
	exec("INSERT INTO prepared_b.anchor VALUES (1, 202)")
	exec("USE prepared_a")
	statement, err := conn.PrepareContext(ctx, "SELECT v FROM anchor WHERE id=?")
	if err != nil {
		t.Fatal(err)
	}
	defer statement.Close()
	exec("USE prepared_b")
	var value int
	if err := statement.QueryRowContext(ctx, 1).Scan(&value); err != nil {
		t.Fatal(err)
	}
	if value != 101 {
		t.Fatalf("prepared statement used database value %d, want 101", value)
	}
	var current string
	if err := conn.QueryRowContext(ctx, "SELECT DATABASE()").Scan(&current); err != nil {
		t.Fatal(err)
	}
	if current != "prepared_b" {
		t.Fatalf("current database changed to %q", current)
	}
	exec("USE prepared_a")
	update, err := conn.PrepareContext(ctx, "UPDATE anchor SET v=? WHERE id=?")
	if err != nil {
		t.Fatal(err)
	}
	if _, err := update.ExecContext(ctx, 303, 1); err != nil {
		t.Fatal(err)
	}
	update.Close()
	var a, b int
	if err := conn.QueryRowContext(ctx, "SELECT v FROM prepared_a.anchor WHERE id=1").Scan(&a); err != nil {
		t.Fatal(err)
	}
	if err := conn.QueryRowContext(ctx, "SELECT v FROM prepared_b.anchor WHERE id=1").Scan(&b); err != nil {
		t.Fatal(err)
	}
	if a != 303 || b != 202 {
		t.Fatalf("prepared update used the wrong database: a=%d b=%d", a, b)
	}

	exec("USE prepared_a")
	rollback, err := conn.PrepareContext(ctx, "UPDATE anchor SET v=? WHERE id=?")
	if err != nil {
		t.Fatal(err)
	}
	if _, err := conn.ExecContext(ctx, "BEGIN"); err != nil {
		t.Fatal(err)
	}
	if _, err := rollback.ExecContext(ctx, 404, 1); err != nil {
		t.Fatal(err)
	}
	if _, err := conn.ExecContext(ctx, "ROLLBACK"); err != nil {
		t.Fatal(err)
	}
	rollback.Close()
	if err := conn.QueryRowContext(ctx, "SELECT v FROM prepared_a.anchor WHERE id=1").Scan(&a); err != nil {
		t.Fatal(err)
	}
	if a != 303 {
		t.Fatalf("prepared update was not rolled back: %d", a)
	}
}

func TestPreparedDatabaseScopeRejectsSessionAndCatalogCommands(t *testing.T) {
	db, stop := startTestServer(t, t.TempDir())
	defer stop()
	ctx, cancel := context.WithTimeout(context.Background(), 45*time.Second)
	defer cancel()
	conn, err := db.Conn(ctx)
	if err != nil {
		t.Fatal(err)
	}
	defer conn.Close()
	exec := func(query string) {
		t.Helper()
		if _, err := conn.ExecContext(ctx, query); err != nil {
			t.Fatal(query, err)
		}
	}
	expectUnsupportedPrepare := func(query string) {
		t.Helper()
		_, err := conn.PrepareContext(ctx, query)
		var mysqlErr *driver.MySQLError
		if !errors.As(err, &mysqlErr) || mysqlErr.Number != 1235 || string(mysqlErr.SQLState[:]) != "0A000" {
			t.Fatalf("prepare %q error=%v, want 1235/0A000", query, err)
		}
	}
	expectUnsupportedSQLPrepare := func(name, source string) {
		t.Helper()
		_, err := conn.ExecContext(ctx, "PREPARE "+name+" FROM '"+source+"'")
		var mysqlErr *driver.MySQLError
		if !errors.As(err, &mysqlErr) || mysqlErr.Number != 1235 || string(mysqlErr.SQLState[:]) != "0A000" {
			t.Fatalf("SQL PREPARE %q error=%v, want 1235/0A000", source, err)
		}
	}
	currentDatabase := func(want string) {
		t.Helper()
		var current string
		if err := conn.QueryRowContext(ctx, "SELECT DATABASE()").Scan(&current); err != nil {
			t.Fatal(err)
		}
		if current != want {
			t.Fatalf("DATABASE()=%q, want %q", current, want)
		}
	}

	for _, database := range []string{"prepared_scope_a", "prepared_scope_b", "prepared_scope_drop"} {
		exec("CREATE DATABASE " + database)
		exec("USE " + database)
		exec("CREATE TABLE anchor(id INT PRIMARY KEY, v INT)")
		exec("INSERT INTO anchor VALUES (1, 7)")
	}
	exec("USE prepared_scope_a")
	expectUnsupportedSQLPrepare("sql_use", "USE prepared_scope_b")
	expectUnsupportedSQLPrepare("sql_drop", "DROP DATABASE prepared_scope_drop")
	expectUnsupportedPrepare("USE prepared_scope_b")
	expectUnsupportedPrepare("DROP DATABASE prepared_scope_drop")
	currentDatabase("prepared_scope_a")

	statement, err := conn.PrepareContext(ctx, "SELECT v FROM anchor WHERE id=?")
	if err != nil {
		t.Fatal(err)
	}
	defer statement.Close()
	exec("USE prepared_scope_b")
	var value int
	if err := statement.QueryRowContext(ctx, 1).Scan(&value); err != nil {
		t.Fatal(err)
	}
	if value != 7 {
		t.Fatalf("prepared read returned %d, want 7", value)
	}
	currentDatabase("prepared_scope_b")

	exec("DROP DATABASE prepared_scope_drop")
	if _, err := conn.ExecContext(ctx, "USE prepared_scope_drop"); err == nil {
		t.Fatal("dropped database remained selectable")
	}
	currentDatabase("prepared_scope_b")
	if err := statement.QueryRowContext(ctx, 1).Scan(&value); err != nil {
		t.Fatal(err)
	}
	if value != 7 {
		t.Fatalf("connection reuse after failed prepare returned %d, want 7", value)
	}
}
