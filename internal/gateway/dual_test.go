package gateway

import (
	"database/sql"
	"testing"
)

func TestDualOrdinaryPreparedValuesTypesAndQualifiedTable(t *testing.T) {
	db, stop := startTestServer(t, t.TempDir())
	defer stop()
	execSQL(t, db, "CREATE DATABASE d")
	execSQL(t, db, "CREATE TABLE d.dual(n INT)")
	execSQL(t, db, "INSERT INTO d.dual VALUES(7),(8)")
	query := "SELECT STARTSWITH('你好','你') AS prefix,ENDSWITH(X'ff00',X'00') AS suffix,RIGHT('你好',1) AS last FROM `DuAl` AS x"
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
		types, err := rows.ColumnTypes()
		if err != nil || len(types) != 3 {
			t.Fatalf("metadata: %v", err)
		}
		for i, want := range []string{"TINYINT", "TINYINT", "VARCHAR"} {
			if types[i].DatabaseTypeName() != want {
				t.Fatal(types[i].DatabaseTypeName())
			}
		}
		if types[0].Name() != "prefix" || types[1].Name() != "suffix" || types[2].Name() != "last" || !rows.Next() {
			t.Fatalf("labels or row: %v %v", types, rows.Err())
		}
		var prefix, suffix int
		var last string
		if err = rows.Scan(&prefix, &suffix, &last); err != nil || prefix != 1 || suffix != 1 || last != "好" {
			t.Fatalf("prepared=%v: %d %d %q %v", prepared, prefix, suffix, last, err)
		}
		if rows.Next() || rows.Err() != nil {
			t.Fatalf("extra row: %v", rows.Err())
		}
		rows.Close()
	}
	var value int
	if err := db.QueryRow("SELECT ENDSWITH(?,?) FROM dual", "你好", "好").Scan(&value); err != nil || value != 1 {
		t.Fatalf("parameter: %d %v", value, err)
	}
	if err := db.QueryRow("SELECT COUNT(*) FROM d.dual").Scan(&value); err != nil || value != 2 {
		t.Fatalf("qualified: %d %v", value, err)
	}
	if err := db.QueryRow("SELECT 1 FROM dual WHERE FALSE").Scan(&value); err != sql.ErrNoRows {
		t.Fatalf("filtered: %v", err)
	}
	if _, err := db.Query("SELECT n FROM dual"); err == nil {
		t.Fatal("DUAL exposed real table columns")
	}
}
