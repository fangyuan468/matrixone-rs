package gateway

import (
	"bytes"
	"database/sql"
	"testing"

	"github.com/go-sql-driver/mysql"
)

func TestStringCodecsOrdinaryPrepared(t *testing.T) {
	db, stop := startTestServer(t, t.TempDir())
	defer stop()
	q := "SELECT TO_BASE64('blue') AS enc,FROM_BASE64('Ymx1ZQ==') AS decv,SERIAL_EXTRACT(SERIAL(CAST(7 AS BIGINT)),0 AS BIGINT) AS n,HEX(SERIAL(UNHEX('FF0001'))) AS rawv"
	for _, prepared := range []bool{false, true} {
		var rows *sql.Rows
		var err error
		if prepared {
			stmt, e := db.Prepare(q)
			if e != nil {
				t.Fatal(e)
			}
			defer stmt.Close()
			rows, err = stmt.Query()
		} else {
			rows, err = db.Query(q)
		}
		if err != nil {
			t.Fatal(err)
		}
		types, err := rows.ColumnTypes()
		if err != nil || len(types) != 4 {
			t.Fatalf("metadata: %v %v", types, err)
		}
		for i, want := range []string{"VARCHAR", "BLOB", "BIGINT", "VARCHAR"} {
			if types[i].DatabaseTypeName() != want {
				t.Fatalf("prepared=%v column=%d: %s", prepared, i, types[i].DatabaseTypeName())
			}
		}
		var enc, raw string
		var dec []byte
		var n int64
		if !rows.Next() || rows.Scan(&enc, &dec, &n, &raw) != nil || enc != "Ymx1ZQ==" || !bytes.Equal(dec, []byte("blue\x00\x00")) || n != 7 || raw != "4601FF00FF0100" {
			t.Fatalf("prepared=%v values: %q %x %d %s %v", prepared, enc, dec, n, raw, rows.Err())
		}
		rows.Close()
	}
	stmt, err := db.Prepare("SELECT SERIAL_EXTRACT(SERIAL(CAST(? AS BIGINT),?),0 AS BIGINT),FROM_BASE64(?)")
	if err != nil {
		t.Fatal(err)
	}
	defer stmt.Close()
	var n int64
	var b []byte
	if err := stmt.QueryRow(int64(42), "a", "YQ==").Scan(&n, &b); err != nil || n != 42 || !bytes.Equal(b, []byte("a\x00\x00")) {
		t.Fatalf("parameters: %d %x %v", n, b, err)
	}
	_, err = db.Query("SELECT SERIAL_EXTRACT(SERIAL(1),0 AS INT)")
	e, ok := err.(*mysql.MySQLError)
	if !ok || e.Number != 20101 || e.Message != "internal error: provided type did not match the expected type" {
		t.Fatalf("type mismatch: %v", err)
	}
	if err := db.QueryRow("SELECT SERIAL_EXTRACT(v,0 AS BIGINT) FROM (SELECT SERIAL(7) AS v)").Scan(&n); err != nil || n != 7 {
		t.Fatalf("unaliased derived: %d %v", n, err)
	}
}
