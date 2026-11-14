package gateway

import (
	"database/sql"
	"testing"
)

func TestDateLikeOrdinaryPrepared(t *testing.T) {
	db, stop := startTestServer(t, t.TempDir())
	defer stop()
	for _, query := range []string{
		"CREATE TABLE date_like_values(id INT PRIMARY KEY,d DATE)",
		"INSERT INTO date_like_values VALUES(1,'0001-01-01'),(2,'2024-02-29'),(3,NULL)",
	} {
		if _, err := db.Exec(query); err != nil {
			t.Fatal(err)
		}
	}
	for _, prepared := range []bool{false, true} {
		query := "SELECT d LIKE '2024%' AS hit,d NOT LIKE '2024%' AS miss FROM date_like_values ORDER BY id"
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
		if err != nil || len(types) != 2 || types[0].Name() != "hit" || types[0].DatabaseTypeName() != "TINYINT" {
			t.Fatalf("metadata: %v %v", types, err)
		}
		for i, want := range []int64{0, 1, 0} {
			var hit, miss sql.NullInt64
			if !rows.Next() {
				t.Fatalf("missing row %d: %v", i, rows.Err())
			}
			if err := rows.Scan(&hit, &miss); err != nil || hit.Valid != (i != 2) || miss.Valid != (i != 2) || hit.Int64 != want || (i != 2 && miss.Int64 != 1-want) {
				t.Fatalf("row %d: %v %v %v", i, hit, miss, err)
			}
		}
		if rows.Next() || rows.Err() != nil {
			t.Fatal(rows.Err())
		}
		rows.Close()
	}
	stmt, err := db.Prepare("SELECT CAST(? AS DATE) LIKE ?,? LIKE CAST(? AS DATE)")
	if err != nil {
		t.Fatal(err)
	}
	defer stmt.Close()
	var hit, reverse int64
	if err := stmt.QueryRow("2024-02-29", "2024%", "0001-01-01", "0001-01-01").Scan(&hit, &reverse); err != nil || hit != 1 || reverse != 1 {
		t.Fatalf("bound DATE operands: %d %d %v", hit, reverse, err)
	}
	var prefix string
	if err := db.QueryRow("SELECT LEFT(d,4) FROM date_like_values WHERE d LIKE '0001-01-01'").Scan(&prefix); err != nil || prefix != "0001" {
		t.Fatalf("date filter: %q %v", prefix, err)
	}
	for _, query := range []string{
		"SELECT d ILIKE '2024%' FROM date_like_values",
		"SELECT CAST('2024-02-29 00:00:00' AS DATETIME) LIKE '%'",
	} {
		rows, err := db.Query(query)
		if err == nil {
			rows.Close()
			t.Fatalf("accepted: %s", query)
		}
	}
}
