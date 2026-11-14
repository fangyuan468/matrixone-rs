package gateway

import (
	"database/sql"
	"testing"
)

func TestOctAndUnknownOrdinaryPrepared(t *testing.T) {
	db, stop := startTestServer(t, t.TempDir())
	defer stop()
	query := "SELECT OCT('56') AS octal,OCT(NULL) IS UNKNOWN AS unknown_value,'abc' IS NOT UNKNOWN AS known_value"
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
		if err != nil || len(types) != 3 || types[0].Name() != "octal" || types[0].DatabaseTypeName() != "DECIMAL" || types[1].DatabaseTypeName() != "TINYINT" {
			t.Fatalf("metadata: %v %v", types, err)
		}
		var octal string
		var unknown, known int64
		if !rows.Next() {
			t.Fatal(rows.Err())
		}
		if err := rows.Scan(&octal, &unknown, &known); err != nil || octal != "70" || unknown != 1 || known != 1 {
			t.Fatalf("values: %q %d %d %v", octal, unknown, known, err)
		}
		if rows.Next() || rows.Err() != nil {
			t.Fatal(rows.Err())
		}
		rows.Close()
	}
	stmt, err := db.Prepare("SELECT OCT(?),? IS UNKNOWN,? IS NOT UNKNOWN")
	if err != nil {
		t.Fatal(err)
	}
	defer stmt.Close()
	var octal string
	var unknown, known int64
	if err := stmt.QueryRow("20240101", nil, "abc").Scan(&octal, &unknown, &known); err != nil || octal != "3750" || unknown != 1 || known != 1 {
		t.Fatalf("bound: %q %d %d %v", octal, unknown, known, err)
	}
	for _, query := range []string{"SELECT OCT('你好')", "SELECT OCT(1e50)", "SELECT OCT('abc') IS UNKNOWN"} {
		rows, err := db.Query(query)
		if err == nil {
			rows.Close()
			t.Fatalf("accepted: %s", query)
		}
	}
}
