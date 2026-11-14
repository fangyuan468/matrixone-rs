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

func TestFixedFloatMetadataAndWireEncoding(t *testing.T) {
	precision, scale := uint32(6), uint32(2)
	reply := kernel.Reply{
		Columns: []kernel.Column{
			{Name: "f", Kind: "float32", Length: &precision, Scale: &scale},
			{Name: "d", Kind: "float", Length: &precision, Scale: &scale},
		},
		Rows: [][]kernel.Cell{{
			{Type: "float", Value: json.RawMessage("3.140000104904175")},
			{Type: "float", Value: json.RawMessage("3.14")},
		}},
	}
	for _, binaryRows := range []bool{false, true} {
		got, err := result(reply, binaryRows)
		if err != nil {
			t.Fatal(err)
		}
		for i, typ := range []byte{mysql.MYSQL_TYPE_FLOAT, mysql.MYSQL_TYPE_DOUBLE} {
			field := got.Resultset.Fields[i]
			if field.Type != typ || field.ColumnLength != 6 || field.Decimal != 2 {
				t.Fatalf("binary %v column %d: unexpected metadata %+v", binaryRows, i, field)
			}
		}
		row := got.Resultset.RowDatas[0]
		if binaryRows {
			if len(row) != 14 || binary.LittleEndian.Uint32(row[2:6]) != math.Float32bits(3.14) || binary.LittleEndian.Uint64(row[6:]) != math.Float64bits(3.14) {
				t.Fatalf("invalid fixed-float binary row: %v", row)
			}
		} else if string(row) != "\x043.14\x043.14" {
			t.Fatalf("invalid fixed-float text row: %q", row)
		}
	}
}

func TestFixedFloatMySQLTextAndPreparedResults(t *testing.T) {
	db, stop := startTestServer(t, t.TempDir())
	defer stop()
	execSQL(t, db, "CREATE TABLE fixed_floats(id INT PRIMARY KEY,f FLOAT(6,2),d DOUBLE(6,2))")
	execSQL(t, db, "INSERT INTO fixed_floats VALUES(1,3.1415,3.1415)")
	query := "SELECT f,d FROM fixed_floats WHERE id=1"
	for _, prepared := range []bool{false, true} {
		var rows *sql.Rows
		var err error
		if prepared {
			statement, prepareErr := db.Prepare(query)
			if prepareErr != nil {
				t.Fatal(prepareErr)
			}
			defer statement.Close()
			rows, err = statement.Query()
		} else {
			rows, err = db.Query(query)
		}
		if err != nil {
			t.Fatal(err)
		}
		columns, err := rows.ColumnTypes()
		if err != nil || len(columns) != 2 {
			t.Fatalf("metadata: %v", err)
		}
		for i := range columns {
			precision, scale, ok := columns[i].DecimalSize()
			// database/sql does not expose the protocol display width for floats.
			if !ok || precision != math.MaxInt64 || scale != 2 {
				t.Fatalf("prepared %v column %d metadata: %d %d %v", prepared, i, precision, scale, ok)
			}
		}
		var f, d float64
		if !rows.Next() || rows.Scan(&f, &d) != nil || f != 3.14 || d != 3.14 {
			t.Fatalf("prepared %v values: %v %v %v", prepared, f, d, rows.Err())
		}
		if err := rows.Close(); err != nil {
			t.Fatal(err)
		}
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
