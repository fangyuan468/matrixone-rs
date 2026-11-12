package gateway

import (
	"testing"

	"github.com/go-mysql-org/go-mysql/client"
	"github.com/go-mysql-org/go-mysql/mysql"
)

func TestShowIndexWireMetadata(t *testing.T) {
	c, err := client.Connect(longDataServer(t), "fixture", "fixture-only", "default")
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { _ = c.Close() })
	if _, err := c.Execute("CREATE TABLE index_wire(a INT, b INT, KEY ix(a,b))"); err != nil {
		t.Fatal(err)
	}
	checkFields := func(fields []*mysql.Field) {
		t.Helper()
		if len(fields) != 16 {
			t.Fatalf("SHOW INDEX column count: %d", len(fields))
		}
		for _, tc := range []struct {
			position int
			name     string
			kind     uint8
			unsigned bool
		}{
			{1, "Non_unique", mysql.MYSQL_TYPE_LONGLONG, false},
			{3, "Seq_in_index", mysql.MYSQL_TYPE_LONG, true},
			{6, "Cardinality", mysql.MYSQL_TYPE_LONGLONG, false},
		} {
			field := fields[tc.position]
			if string(field.Name) != tc.name || field.Type != tc.kind || (field.Flag&mysql.UNSIGNED_FLAG != 0) != tc.unsigned {
				t.Fatalf("SHOW INDEX field %d: %+v", tc.position, field)
			}
		}
	}
	checkResult := func(result *mysql.Result) {
		t.Helper()
		checkFields(result.Fields)
		if result.RowNumber() != 2 {
			t.Fatalf("SHOW INDEX row count: %d", result.RowNumber())
		}
		for row := range 2 {
			for column, want := range map[int]int64{1: 1, 3: int64(row + 1), 6: 0} {
				got, err := result.GetInt(row, column)
				if err != nil || got != want {
					t.Fatalf("SHOW INDEX row %d column %d: got %d, want %d: %v", row, column, got, want, err)
				}
			}
		}
	}
	result, err := c.Execute("SHOW INDEX FROM index_wire")
	if err != nil {
		t.Fatal(err)
	}
	checkResult(result)
	stmt, err := c.Prepare("SHOW INDEX FROM index_wire")
	if err != nil {
		t.Fatal(err)
	}
	defer stmt.Close()
	fields, err := stmt.GetColumnFields()
	if err != nil {
		t.Fatal(err)
	}
	checkFields(fields)
	result, err = stmt.Execute()
	if err != nil {
		t.Fatal(err)
	}
	checkResult(result)
	drop, err := c.Prepare("DROP INDEX ix ON index_wire")
	if err != nil {
		t.Fatal(err)
	}
	defer drop.Close()
	if _, err := drop.Execute(); err != nil {
		t.Fatal(err)
	}
	result, err = c.Execute("SHOW INDEX FROM index_wire")
	if err != nil {
		t.Fatal(err)
	}
	if result.RowNumber() != 0 {
		t.Fatalf("index still visible after prepared DROP INDEX: %d", result.RowNumber())
	}
}
