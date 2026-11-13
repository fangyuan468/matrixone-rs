package gateway

import (
	"errors"
	"testing"

	"github.com/go-mysql-org/go-mysql/client"
	"github.com/go-mysql-org/go-mysql/mysql"
)

func TestStringDMLPrepareBindsWithoutExecuting(t *testing.T) {
	c, err := client.Connect(longDataServer(t), "fixture", "fixture-only", "default")
	if err != nil {
		t.Fatal(err)
	}
	defer c.Close()
	exec := func(query string) {
		t.Helper()
		rows, err := c.Execute(query)
		if err != nil {
			t.Fatalf("%s: %v", query, err)
		}
		rows.Close()
	}
	exec("CREATE TABLE words(id BIGINT PRIMARY KEY AUTO_INCREMENT,s VARCHAR(8),n INT)")
	exec("INSERT INTO words(s,n) VALUES('kept',1)")
	for _, query := range []string{
		"UPDATE words SET s=substring(absent,1)",
		"UPDATE words SET s='x' WHERE absent=1",
		"DELETE FROM words WHERE absent=1",
		"UPDATE words SET s=repeat(s,1,2)",
		"UPDATE absent SET s='x'",
		"INSERT INTO words(s) VALUES(CAST('[1,2]' AS VECF32(2)))",
	} {
		_, executed := c.Execute(query)
		_, prepared := c.Prepare(query)
		var a, b *mysql.MyError
		if !errors.As(executed, &a) || !errors.As(prepared, &b) || a.Code != b.Code || a.State != b.State || a.Message != b.Message {
			t.Fatalf("%s: execute=%v prepare=%v", query, executed, prepared)
		}
	}
	exec("BEGIN")
	for _, query := range []string{
		"INSERT INTO words(s) VALUES(REPEAT('x',99))",
		"INSERT INTO words(n) SELECT X'FFFFFFFFFFFFFFFFFF'",
		"UPDATE words SET s=REPEAT('x',99),n=1/0",
		"DELETE FROM words WHERE 1/0=0",
	} {
		stmt, err := c.Prepare(query)
		if err != nil {
			t.Fatalf("prepare evaluated %s: %v", query, err)
		}
		if err := stmt.Close(); err != nil {
			t.Fatal(err)
		}
	}
	stmt, err := c.Prepare("UPDATE words AS w SET w.s=repeat(?,?) WHERE w.id=?")
	if err != nil {
		t.Fatal(err)
	}
	defer stmt.Close()
	if stmt.ParamNum() != 3 || stmt.ColumnNum() != 0 {
		t.Fatalf("parameters=%d columns=%d", stmt.ParamNum(), stmt.ColumnNum())
	}
	rows, err := stmt.Execute("中", 2, 1)
	if err != nil || rows.AffectedRows != 1 {
		t.Fatalf("prepared string write: %+v %v", rows, err)
	}
	rows.Close()
	if _, err := stmt.Execute("中", 99, 1); err == nil {
		t.Fatal("oversized actual parameter accepted")
	}
	rows, err = c.Execute("SELECT s FROM words")
	if err != nil {
		t.Fatal(err)
	}
	value, err := rows.GetString(0, 0)
	rows.Close()
	if err != nil || value != "中中" {
		t.Fatalf("failed execute changed row: %q %v", value, err)
	}
	exec("ROLLBACK")
	rows, err = c.Execute("SELECT s FROM words")
	if err != nil {
		t.Fatal(err)
	}
	value, err = rows.GetString(0, 0)
	rows.Close()
	if err != nil || value != "kept" {
		t.Fatalf("prepare/rollback changed row: %q %v", value, err)
	}
	exec("ALTER TABLE words DROP COLUMN s")
	if _, err := stmt.Execute("x", 1, 1); err == nil {
		t.Fatal("execute did not rebind schema")
	}
}
