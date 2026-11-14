package gateway

import (
	"database/sql"
	"errors"
	"testing"

	driver "github.com/go-sql-driver/mysql"
)

func TestDecimalTextPreparedAndRestart(t *testing.T) {
	path := t.TempDir()
	db, stop := startTestServer(t, path)
	defer func() { stop() }()
	execSQL(t, db, "CREATE TABLE d(id INT PRIMARY KEY,a DECIMAL(10,2),b DECIMAL(65,30))")
	execSQL(t, db, "INSERT INTO d VALUES(1,1.235,12345678901234567890123456789012345.123456789012345678901234567890),(2,-1.235,-0.000000000000000000000000000005),(3,NULL,NULL)")
	check := func() {
		t.Helper()
		for _, query := range []string{"SELECT a,b FROM d WHERE id=1", "SELECT a,b FROM d WHERE id=?"} {
			var rows *sql.Rows
			var err error
			if query[len(query)-1] == '?' {
				rows, err = db.Query(query, 1)
			} else {
				rows, err = db.Query(query)
			}
			if err != nil {
				t.Fatal(err)
			}
			var a, b string
			if !rows.Next() || rows.Scan(&a, &b) != nil || a != "1.24" || b != "12345678901234567890123456789012345.123456789012345678901234567890" || rows.Next() || rows.Err() != nil {
				t.Fatalf("%s: %q %q %v", query, a, b, rows.Err())
			}
			rows.Close()
		}
		var id int
		if err := db.QueryRow("SELECT id FROM d WHERE b='12345678901234567890123456789012345.123456789012345678901234567890'").Scan(&id); err != nil || id != 1 {
			t.Fatalf("exact comparison: %d %v", id, err)
		}
		var minimum, maximum string
		if err := db.QueryRow("SELECT MIN(a),MAX(a) FROM d").Scan(&minimum, &maximum); err != nil || minimum != "-1.24" || maximum != "1.24" {
			t.Fatalf("extrema: %q %q %v", minimum, maximum, err)
		}
	}
	check()
	if _, err := db.Exec("UPDATE d SET a=? WHERE id=1", "99999999.995"); err == nil {
		t.Fatal("rounded overflow accepted")
	} else {
		var sqlError *driver.MySQLError
		if !errors.As(err, &sqlError) || sqlError.Number != 20301 {
			t.Fatalf("rounded overflow: %v", err)
		}
	}
	tx, err := db.Begin()
	if err != nil {
		t.Fatal(err)
	}
	defer tx.Rollback()
	if _, err := tx.Exec("UPDATE d SET a=a+1 WHERE id=1"); err != nil {
		t.Fatal(err)
	}
	var updated string
	if err := tx.QueryRow("SELECT a FROM d WHERE id=1").Scan(&updated); err != nil || updated != "2.24" {
		t.Fatalf("exact arithmetic assignment: %q %v", updated, err)
	}
	if err := tx.Rollback(); err != nil {
		t.Fatal(err)
	}
	check()
	stop()
	db, stop = startTestServer(t, path)
	check()
}

func TestDecimalScaleZeroAndAbsPrecision(t *testing.T) {
	db, stop := startTestServer(t, t.TempDir())
	defer stop()
	query := "SELECT ABS(9999999999999999999999),CAST(1 AS DECIMAL(10,0)),ABS(1241)*ABS(-0.4141)"
	for _, prepared := range []bool{false, true} {
		var rows *sql.Rows
		var err error
		if prepared {
			var statement *sql.Stmt
			statement, err = db.Prepare(query)
			if err == nil {
				rows, err = statement.Query()
			}
			if statement != nil {
				defer statement.Close()
			}
		} else {
			rows, err = db.Query(query)
		}
		if err != nil {
			t.Fatalf("prepared=%v: %v", prepared, err)
		}
		columns, err := rows.ColumnTypes()
		if err != nil {
			t.Fatal(err)
		}
		wantPrecision := []int64{39, 11, 38}
		wantScale := []int64{0, 0, 4}
		for i, column := range columns {
			precision, scale, ok := column.DecimalSize()
			if !ok || precision != wantPrecision[i] || scale != wantScale[i] {
				t.Fatalf("prepared=%v column=%d precision=%d scale=%d ok=%v", prepared, i, precision, scale, ok)
			}
		}
		var wide, integer, product string
		if !rows.Next() || rows.Scan(&wide, &integer, &product) != nil || wide != "9999999999999999999999" || integer != "1" || product != "513.8981" || rows.Next() || rows.Err() != nil {
			t.Fatalf("prepared=%v values=%q %q %q: %v", prepared, wide, integer, product, rows.Err())
		}
		rows.Close()
	}
}
