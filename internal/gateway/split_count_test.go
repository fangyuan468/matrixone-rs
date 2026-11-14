package gateway

import (
	"testing"

	"github.com/go-sql-driver/mysql"
)

func TestSplitCountColumnOrdinaryPrepared(t *testing.T) {
	db, stop := startTestServer(t, t.TempDir())
	defer stop()
	for _, q := range []string{
		"CREATE TABLE counts(v VARCHAR(10),n INT)",
		"INSERT INTO counts VALUES('a::b',0),('a::b',-1)",
	} {
		if _, err := db.Exec(q); err != nil {
			t.Fatal(err)
		}
	}
	q := "SELECT SPLIT_PART(v,'::',n) AS part FROM counts"
	for _, prepared := range []bool{false, true} {
		var err error
		if prepared {
			stmt, e := db.Prepare(q)
			if e != nil {
				t.Fatal(e)
			}
			_, err = stmt.Query()
			stmt.Close()
		} else {
			_, err = db.Query(q)
		}
		e, ok := err.(*mysql.MySQLError)
		if !ok || e.Number != 1690 || e.Message != "data out of range: data type uint, value '-1'" {
			t.Fatalf("prepared=%v: %v", prepared, err)
		}
	}
	if _, err := db.Exec("DELETE FROM counts"); err != nil {
		t.Fatal(err)
	}
	if _, err := db.Exec("INSERT INTO counts VALUES('a::b',2),(NULL,0),('a::b',NULL)"); err != nil {
		t.Fatal(err)
	}
	rows, err := db.Query(q)
	if err != nil {
		t.Fatal(err)
	}
	defer rows.Close()
	types, err := rows.ColumnTypes()
	if err != nil || len(types) != 1 || types[0].Name() != "part" || types[0].DatabaseTypeName() != "VARCHAR" {
		t.Fatalf("metadata: %v %v", types, err)
	}
	var part string
	if !rows.Next() || rows.Scan(&part) != nil || part != "b" {
		t.Fatalf("part: %q %v", part, rows.Err())
	}
}
