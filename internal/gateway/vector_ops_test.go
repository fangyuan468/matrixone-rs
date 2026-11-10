package gateway

import (
	"database/sql"
	"encoding/json"
	"testing"

	"github.com/fangyuan468/matrixone-rs/internal/kernel"
	"github.com/go-mysql-org/go-mysql/mysql"
)

func TestVectorAndBooleanWireMetadata(t *testing.T) {
	for _, binary := range []bool{false, true} {
		reply := kernel.Reply{
			Columns: []kernel.Column{{Name: "v", Kind: "vector", Dimension: 3}, {Name: "b", Kind: "boolean"}},
			Rows: [][]kernel.Cell{
				{{Type: "vector", Value: json.RawMessage(`[1,2,3]`)}, {Type: "int", Value: json.RawMessage(`1`)}},
				{{Type: "null"}, {Type: "null"}},
			},
		}
		got, err := result(reply, binary)
		if err != nil {
			t.Fatal(err)
		}
		v, b := got.Resultset.Fields[0], got.Resultset.Fields[1]
		if v.Type != mysql.MYSQL_TYPE_VARCHAR || v.Charset != 33 || v.ColumnLength != 9 || v.Flag != 0 {
			t.Fatalf("binary %v: vector metadata %+v", binary, v)
		}
		if b.Type != mysql.MYSQL_TYPE_TINY || b.Charset != 63 || b.ColumnLength != 1 || b.Flag != 0 {
			t.Fatalf("binary %v: boolean metadata %+v", binary, b)
		}
		reply.Columns[0].Dimension = 0
		if _, err := result(reply, binary); err == nil {
			t.Fatal("accepted missing vector dimension")
		}
	}
}

func TestVectorOperatorsThroughMySQLDriver(t *testing.T) {
	db, stop := startTestServer(t, t.TempDir())
	defer stop()
	execSQL(t, db, "CREATE TABLE v(id INT PRIMARY KEY, a VECF32(3))")
	execSQL(t, db, "INSERT INTO v VALUES(1,'[1,2,3]'),(2,NULL)")
	for _, id := range []int{1, 2, 99} {
		rows, err := db.Query("SELECT a+? AS v,a=? AS b FROM v WHERE id=?", "[3,2,1]", "[1,2,3]", id)
		if err != nil {
			t.Fatal(err)
		}
		columns, err := rows.ColumnTypes()
		if err != nil || len(columns) != 2 || columns[0].DatabaseTypeName() != "VARCHAR" || columns[1].DatabaseTypeName() != "TINYINT" {
			t.Fatalf("column types: %+v %v", columns, err)
		}
		if id != 99 {
			var v sql.NullString
			var b sql.NullInt64
			if !rows.Next() {
				t.Fatal("missing row")
			}
			if err := rows.Scan(&v, &b); err != nil {
				t.Fatal(err)
			}
			if id == 1 && (!v.Valid || v.String != "[4, 4, 4]" || !b.Valid || b.Int64 != 1) {
				t.Fatalf("values: %+v %+v", v, b)
			}
			if id == 2 && (v.Valid || b.Valid) {
				t.Fatalf("NULL values: %+v %+v", v, b)
			}
		}
		if rows.Next() || rows.Err() != nil {
			t.Fatalf("unexpected extra row: %v", rows.Err())
		}
		_ = rows.Close()
	}
}
