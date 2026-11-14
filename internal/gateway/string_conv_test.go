package gateway

import (
	"database/sql"
	"testing"
)

func TestStringConvOrdinaryPreparedValuesAndTypes(t *testing.T) {
	db, stop := startTestServer(t, t.TempDir())
	defer stop()
	execSQL(t, db, "CREATE TABLE conv_client(id INT,s VARCHAR(64),n BIGINT UNSIGNED,f DOUBLE)")
	execSQL(t, db, "INSERT INTO conv_client VALUES(1,'ff',18446744073709551615,-1.9),(2,NULL,NULL,NULL)")
	query := "SELECT CONV(s,16,10) AS converted,CONV(n,2,16),CONV(f,2,16) FROM conv_client ORDER BY id"
	for _, prepared := range []bool{false, true} {
		var rows *sql.Rows
		var err error
		if prepared {
			stmt, e := db.Prepare(query)
			if e != nil {
				t.Fatal(e)
			}
			defer stmt.Close()
			rows, err = stmt.Query()
		} else {
			rows, err = db.Query(query)
		}
		if err != nil {
			t.Fatal(err)
		}
		columns, err := rows.ColumnTypes()
		if err != nil || len(columns) != 3 {
			t.Fatalf("metadata: %v", err)
		}
		for _, c := range columns {
			if c.DatabaseTypeName() != "VARCHAR" {
				t.Fatal(c.DatabaseTypeName())
			}
		}
		if columns[0].Name() != "converted" {
			t.Fatal(columns[0].Name())
		}
		if !rows.Next() {
			t.Fatal(rows.Err())
		}
		var a, b, c string
		if err = rows.Scan(&a, &b, &c); err != nil || a != "255" || b != "ffffffffffffffff" || c != "ffffffffffffffff" {
			t.Fatalf("%v: %q %q %q %v", prepared, a, b, c, err)
		}
		if !rows.Next() {
			t.Fatal(rows.Err())
		}
		var nulls [3]sql.NullString
		if err = rows.Scan(&nulls[0], &nulls[1], &nulls[2]); err != nil {
			t.Fatal(err)
		}
		for _, v := range nulls {
			if v.Valid {
				t.Fatal(nulls)
			}
		}
		if rows.Next() || rows.Err() != nil {
			t.Fatal(rows.Err())
		}
		rows.Close()
	}
	var result string
	if err := db.QueryRow("SELECT CONV(?,16,10)", "ff").Scan(&result); err != nil || result != "255" {
		t.Fatalf("parameter: %q %v", result, err)
	}
	var invalid sql.NullString
	if err := db.QueryRow("SELECT CONV(?,10,16)", "+18446744073709551615").Scan(&invalid); err != nil || invalid.Valid {
		t.Fatalf("signed overflow: %+v %v", invalid, err)
	}
	if _, err := db.Query("SELECT CONV('10',?,?)", 10, 16); err == nil {
		t.Fatal("untyped base placeholders accepted")
	}
}
