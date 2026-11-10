package gateway

import (
	"database/sql"
	"encoding/binary"
	"encoding/json"
	"math"
	"testing"

	"github.com/fangyuan468/matrixone-rs/internal/kernel"
	"github.com/go-mysql-org/go-mysql/mysql"
)

func TestFloat32MetadataAndWireEncoding(t *testing.T) {
	reply := kernel.Reply{Columns: []kernel.Column{{Name: "x", Kind: "float32"}},
		Rows: [][]kernel.Cell{{{Type: "float", Value: json.RawMessage("0.10000000149011612")}}, {{Type: "null"}}}}
	for _, binaryRows := range []bool{false, true} {
		got, err := result(reply, binaryRows)
		if err != nil {
			t.Fatal(err)
		}
		field := got.Resultset.Fields[0]
		if field.Type != mysql.MYSQL_TYPE_FLOAT || field.Charset != 63 || field.ColumnLength != 23 || field.Flag != 0 || field.Decimal != 0 {
			t.Fatalf("binary %v: unexpected FLOAT metadata %+v", binaryRows, field)
		}
		row := got.Resultset.RowDatas[0]
		if binaryRows {
			if len(row) != 6 || binary.LittleEndian.Uint32(row[2:]) != math.Float32bits(0.1) {
				t.Fatalf("invalid binary FLOAT row: %v", row)
			}
		} else if string(row) != "\x030.1" {
			t.Fatalf("invalid text FLOAT row: %v", row)
		}
	}
	reply.Rows[0][0].Value = json.RawMessage("0.1") // not an exactly widened float32
	if _, err := result(reply, true); err == nil {
		t.Fatal("accepted an invalid native float32 value")
	}
}

func TestFloat32MySQLTextAndPreparedResults(t *testing.T) {
	db, stop := startTestServer(t, t.TempDir())
	defer stop()
	execSQL(t, db, "CREATE TABLE floats(id INT PRIMARY KEY,x FLOAT)")
	execSQL(t, db, "INSERT INTO floats VALUES(1,0.1),(2,NULL)")
	for _, prepared := range []bool{false, true} {
		var rows *sql.Rows
		var err error
		if prepared {
			rows, err = db.Query("SELECT x FROM floats WHERE id=?", 1)
		} else {
			rows, err = db.Query("SELECT x FROM floats WHERE id=1")
		}
		if err != nil {
			t.Fatal(err)
		}
		columns, err := rows.ColumnTypes()
		if err != nil || len(columns) != 1 || columns[0].DatabaseTypeName() != "FLOAT" {
			t.Fatalf("prepared %v metadata: %+v %v", prepared, columns, err)
		}
		var value sql.NullFloat64
		if !rows.Next() || rows.Scan(&value) != nil || !value.Valid {
			t.Fatalf("prepared %v value: %+v %v", prepared, value, rows.Err())
		}
		// database/sql converts the driver's float32 to float64 via its shortest
		// decimal representation; the binary payload itself is checked above.
		want := 0.1
		if value.Float64 != want {
			t.Fatalf("prepared %v: got %.17g want %.17g", prepared, value.Float64, want)
		}
		_ = rows.Close()
	}
	var null sql.NullFloat64
	if err := db.QueryRow("SELECT x FROM floats WHERE id=?", 2).Scan(&null); err != nil || null.Valid {
		t.Fatalf("prepared NULL: %+v %v", null, err)
	}
}
