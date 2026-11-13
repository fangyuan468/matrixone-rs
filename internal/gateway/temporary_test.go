package gateway

import (
	"context"
	"database/sql"
	"errors"
	"strings"
	"testing"

	driver "github.com/go-sql-driver/mysql"
)

func TestTemporaryTablesSessionPreparedRollbackAndDisconnect(t *testing.T) {
	db, stop := startTestServer(t, t.TempDir())
	defer stop()
	db.SetMaxIdleConns(0)
	ctx := context.Background()
	a, err := db.Conn(ctx)
	if err != nil {
		t.Fatal(err)
	}
	defer a.Close()
	b, err := db.Conn(ctx)
	if err != nil {
		t.Fatal(err)
	}
	defer b.Close()
	exec := func(conn *sql.Conn, query string) {
		t.Helper()
		if _, err := conn.ExecContext(ctx, query); err != nil {
			t.Fatalf("%s: %v", query, err)
		}
	}
	exec(a, "CREATE TABLE words(id INT PRIMARY KEY,s VARCHAR(20))")
	exec(a, "INSERT INTO words VALUES(1,'durable')")
	exec(a, "CREATE TEMPORARY TABLE words(id INT PRIMARY KEY,s VARCHAR(20))")
	exec(a, "INSERT INTO words VALUES(2,'临时session')")
	var got string
	if err := b.QueryRowContext(ctx, "SELECT s FROM words").Scan(&got); err != nil || got != "durable" {
		t.Fatalf("session isolation: %q %v", got, err)
	}
	stmt, err := a.PrepareContext(ctx, "SELECT LOCATE(?,s),ISNULL(s) FROM words")
	if err != nil {
		t.Fatal(err)
	}
	defer stmt.Close()
	var position int64
	var null bool
	if err := stmt.QueryRowContext(ctx, "session").Scan(&position, &null); err != nil || position != 3 || null {
		t.Fatalf("prepared temporary result: %d %v %v", position, null, err)
	}
	exec(a, "BEGIN")
	exec(a, "UPDATE words SET s='changed'")
	exec(a, "ROLLBACK")
	if err := a.QueryRowContext(ctx, "SELECT s FROM words").Scan(&got); err != nil || got != "临时session" {
		t.Fatalf("rollback: %q %v", got, err)
	}
	var name, ddl string
	if err := a.QueryRowContext(ctx, "SHOW CREATE TABLE words").Scan(&name, &ddl); err != nil || !strings.HasPrefix(ddl, "CREATE TEMPORARY TABLE") {
		t.Fatalf("temporary metadata: %q %v", ddl, err)
	}
	exec(a, "DROP TABLE words")
	if err := stmt.QueryRowContext(ctx, "durable").Scan(&position, &null); err != nil || position != 1 || null {
		t.Fatalf("prepared rebind to durable: %d %v %v", position, null, err)
	}
	exec(a, "CREATE TEMPORARY TABLE disconnected(id INT)")
	exec(a, "INSERT INTO disconnected VALUES(1)")
	stmt.Close()
	a.Close()
	if _, err := b.QueryContext(ctx, "SELECT * FROM disconnected"); err == nil {
		t.Fatal("temporary table visible after disconnect")
	}
	_, err = b.ExecContext(ctx, "select locate(col1, col2, -10) form locate02;")
	var sqlError *driver.MySQLError
	if !errors.As(err, &sqlError) || sqlError.Number != 1064 || string(sqlError.SQLState[:]) != "HY000" || !strings.Contains(sqlError.Message, `column 44 near " locate02;";`) {
		t.Fatalf("syntax diagnostic: %v", err)
	}
}
