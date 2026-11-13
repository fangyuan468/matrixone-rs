package gateway

import (
	"database/sql"
	"testing"
)

func TestStringRegexpOrdinaryPreparedValuesAndTypes(t *testing.T) {
	db, stop := startTestServer(t, t.TempDir())
	defer stop()
	execSQL(t, db, "CREATE TABLE regex_values(id INT,v VARCHAR(40))")
	execSQL(t, db, "INSERT INTO regex_values VALUES(1,'Cat Cut Cot'),(2,NULL)")
	query := "SELECT REGEXP_LIKE(v,'c.t','i'),REGEXP_SUBSTR(v,'C.t',1,2) FROM regex_values ORDER BY id"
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
		if err != nil || len(types) != 2 {
			t.Fatalf("metadata: %v", err)
		}
		for i, expected := range []string{"TINYINT", "VARCHAR"} {
			if got := types[i].DatabaseTypeName(); got != expected {
				t.Fatalf("prepared=%v column=%d type=%s", prepared, i, got)
			}
		}
		for _, valid := range []bool{true, false} {
			if !rows.Next() {
				t.Fatal(rows.Err())
			}
			var ok sql.NullBool
			var sub sql.NullString
			if err := rows.Scan(&ok, &sub); err != nil {
				t.Fatal(err)
			}
			if ok.Valid != valid || sub.Valid != valid || (valid && (!ok.Bool || sub.String != "Cut")) {
				t.Fatalf("prepared=%v ok=%+v substring=%+v", prepared, ok, sub)
			}
		}
		if rows.Next() || rows.Err() != nil {
			t.Fatal(rows.Err())
		}
		rows.Close()
	}
	stmt, err := db.Prepare("SELECT REGEXP_LIKE(?,?,?),REGEXP_SUBSTR(?,?,?,?)")
	if err != nil {
		t.Fatal(err)
	}
	defer stmt.Close()
	var ok bool
	var sub string
	if err := stmt.QueryRow("CAT", "cat", "i", "é中a", ".", 3, 1).Scan(&ok, &sub); err != nil || !ok || sub != "中" {
		t.Fatalf("bound: %v %q %v", ok, sub, err)
	}
	if err := db.QueryRow("SELECT REGEXP_LIKE('a',?)", "*").Scan(&ok); err == nil {
		t.Fatal("accepted invalid regexp")
	}
	if err := stmt.QueryRow("CAT", "cat", "c", "Cat Cut", "C.t", 1, 2).Scan(&ok, &sub); err != nil || ok || sub != "Cut" {
		t.Fatalf("rebound: %v %q %v", ok, sub, err)
	}
}

func TestStringRegexpInstrReplaceOrdinaryPreparedValuesAndTypes(t *testing.T) {
	db, stop := startTestServer(t, t.TempDir())
	defer stop()
	execSQL(t, db, "CREATE TABLE regex_edit_values(id INT,v VARCHAR(40))")
	execSQL(t, db, "INSERT INTO regex_edit_values VALUES(1,'éa a'),(2,NULL)")
	query := "SELECT REGEXP_INSTR(v,'a',1,2,1),REGEXP_REPLACE(v,'a','$1',4,0) FROM regex_edit_values ORDER BY id"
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
		if err != nil || len(types) != 2 {
			t.Fatalf("metadata: %v", err)
		}
		for i, expected := range []string{"BIGINT", "VARCHAR"} {
			if got := types[i].DatabaseTypeName(); got != expected {
				t.Fatalf("prepared=%v column=%d type=%s", prepared, i, got)
			}
		}
		for _, valid := range []bool{true, false} {
			if !rows.Next() {
				t.Fatal(rows.Err())
			}
			var pos sql.NullInt64
			var replaced sql.NullString
			if err := rows.Scan(&pos, &replaced); err != nil {
				t.Fatal(err)
			}
			if pos.Valid != valid || replaced.Valid != valid || (valid && (pos.Int64 != 6 || replaced.String != "é$1 $1")) {
				t.Fatalf("prepared=%v pos=%+v replaced=%+v", prepared, pos, replaced)
			}
		}
		if rows.Next() || rows.Err() != nil {
			t.Fatal(rows.Err())
		}
		rows.Close()
	}
	stmt, err := db.Prepare("SELECT REGEXP_INSTR(?,?,?,?,?),REGEXP_REPLACE(?,?,?,?,?)")
	if err != nil {
		t.Fatal(err)
	}
	defer stmt.Close()
	var pos int64
	var replaced string
	if err := stmt.QueryRow("é中a", ".", 3, 1, 1, "a a", "a", "$1", 3, 0).Scan(&pos, &replaced); err != nil || pos != 6 || replaced != "$1 $1" {
		t.Fatalf("bound: %d %q %v", pos, replaced, err)
	}
	if err := stmt.QueryRow("abc", "z", 1, 1, 0, "aaa", "a", "R", 1, 2).Scan(&pos, &replaced); err != nil || pos != 0 || replaced != "aRa" {
		t.Fatalf("rebound: %d %q %v", pos, replaced, err)
	}
	if err := db.QueryRow("SELECT REGEXP_REPLACE('a',?,'x')", "*").Scan(&replaced); err == nil {
		t.Fatal("accepted invalid regexp")
	}
	if err := db.QueryRow("SELECT REGEXP_INSTR('a','a',1,1,?)", 128).Scan(&pos); err == nil {
		t.Fatal("accepted out of range INT8 option")
	}
}
