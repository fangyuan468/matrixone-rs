package gateway

import (
	"database/sql"
	"testing"
)

func TestStringPositionAndScalarExplainOrdinaryPrepared(t *testing.T) {
	db, stop := startTestServer(t, t.TempDir())
	defer stop()
	for _, prepared := range []bool{false, true} {
		query := "SELECT PoSiTiOn('好' IN '你好') AS p,POSITION(NULL IN 'x') AS n"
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
		if err != nil || len(types) != 2 || types[0].Name() != "p" || types[0].DatabaseTypeName() != "BIGINT" {
			t.Fatalf("metadata: %v %v", types, err)
		}
		var p int64
		var n sql.NullInt64
		if !rows.Next() {
			t.Fatal(rows.Err())
		}
		if err := rows.Scan(&p, &n); err != nil || p != 2 || n.Valid {
			t.Fatalf("value: %d %v %v", p, n, err)
		}
		if rows.Next() || rows.Err() != nil {
			t.Fatal(rows.Err())
		}
		rows.Close()
	}
	stmt, err := db.Prepare("SELECT POSITION(? IN ?)")
	if err != nil {
		t.Fatal(err)
	}
	defer stmt.Close()
	var p int64
	if err := stmt.QueryRow("好", "你好").Scan(&p); err != nil || p != 2 {
		t.Fatalf("bound position: %d %v", p, err)
	}
	for _, prepared := range []bool{false, true} {
		query := "EXPLAIN SELECT BIN('bad'),POSITION('好' IN '你好')"
		var rows *sql.Rows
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
		columns, err := rows.Columns()
		if err != nil || len(columns) != 1 || columns[0] != "TP QUERY PLAN" {
			t.Fatalf("plan metadata: %v %v", columns, err)
		}
		for _, want := range []string{"Project", "  ->  Values Scan \"*VALUES*\" "} {
			var line string
			if !rows.Next() {
				t.Fatalf("missing plan: %v", rows.Err())
			}
			if err := rows.Scan(&line); err != nil || line != want {
				t.Fatalf("plan: %q %v", line, err)
			}
		}
		if rows.Next() || rows.Err() != nil {
			t.Fatal(rows.Err())
		}
		rows.Close()
	}
	for _, query := range []string{"SELECT POSITION('a','a')", "EXPLAIN SELECT 1 FROM dual", "EXPLAIN SELECT missing"} {
		rows, err := db.Query(query)
		if err == nil {
			rows.Close()
			t.Fatalf("accepted: %s", query)
		}
	}
}
