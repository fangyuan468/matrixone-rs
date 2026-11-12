package gateway

import (
	"database/sql"
	"testing"
)

func TestNumericCastPreparedParameters(t *testing.T) {
	db, stop := startTestServer(t, t.TempDir())
	defer stop()
	stmt, err := db.Prepare("SELECT CAST(? AS SIGNED INTEGER) AS s, CAST(? AS UNSIGNED) AS u, CAST(? AS FLOAT) AS f")
	if err != nil {
		t.Fatal(err)
	}
	defer stmt.Close()
	rows, err := stmt.Query("-42", "18446744073709551615", 16777217)
	if err != nil {
		t.Fatal(err)
	}
	columns, err := rows.ColumnTypes()
	if err != nil || len(columns) != 3 || columns[0].DatabaseTypeName() != "BIGINT" || columns[1].DatabaseTypeName() != "UNSIGNED BIGINT" || columns[2].DatabaseTypeName() != "FLOAT" {
		t.Fatalf("numeric cast metadata: %v %v", columns, err)
	}
	var signed int64
	var unsigned uint64
	var f float64
	if !rows.Next() || rows.Scan(&signed, &unsigned, &f) != nil || signed != -42 || unsigned != ^uint64(0) || f != 16777216 {
		t.Fatalf("numeric cast values: %d %d %g %v", signed, unsigned, f, rows.Err())
	}
	rows.Close()
	if err := stmt.QueryRow("bad", "1", 1).Scan(&signed, &unsigned, &f); err == nil {
		t.Fatal("invalid integer string accepted")
	}
	var nullable sql.NullInt64
	if err := db.QueryRow("SELECT CAST(? AS SIGNED)", nil).Scan(&nullable); err != nil || nullable.Valid {
		t.Fatalf("numeric cast NULL: %+v %v", nullable, err)
	}
}
