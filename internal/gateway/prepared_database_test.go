package gateway

import (
	"context"
	"testing"
	"time"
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
