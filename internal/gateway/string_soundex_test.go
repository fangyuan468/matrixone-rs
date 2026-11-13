package gateway

import (
	"database/sql"
	"testing"
)

func TestStringSoundexOrdinaryPreparedValuesAndTypes(t *testing.T) {
	db, stop := startTestServer(t, t.TempDir())
	defer stop()
	execSQL(t, db, "CREATE TABLE phonetic(id INT,b BLOB)")
	execSQL(t, db, "INSERT INTO phonetic VALUES(1,X'ff536d697468'),(2,NULL)")
	query := "SELECT SOUNDEX(b),SOUNDEX('ß'),SOUNDEX('ı') FROM phonetic ORDER BY id"
	for _, prepared := range []bool{false, true} {
		var rows *sql.Rows
		var err error
		if prepared {
			stmt, prepareErr := db.Prepare(query)
			if prepareErr != nil {
				t.Fatal(prepareErr)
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
		for i := range types {
			if got := types[i].DatabaseTypeName(); got != "VARCHAR" {
				t.Fatalf("prepared=%v column %d: %s", prepared, i, got)
			}
		}
		for _, valid := range []bool{true, false} {
			if !rows.Next() {
				t.Fatal(rows.Err())
			}
			var got sql.NullString
			var sharpS, dotlessI string
			if err := rows.Scan(&got, &sharpS, &dotlessI); err != nil {
				t.Fatal(err)
			}
			if got.Valid != valid || (valid && got.String != "S530") || sharpS != "0000" || dotlessI != "I000" {
				t.Fatalf("prepared=%v: %+v %s %s", prepared, got, sharpS, dotlessI)
			}
		}
		if rows.Next() || rows.Err() != nil {
			t.Fatal(rows.Err())
		}
		rows.Close()
	}
	var got string
	if err := db.QueryRow("SELECT SOUNDEX(?)", []byte{255, 'P', 'f', 'i', 's', 't', 'e', 'r'}).Scan(&got); err != nil || got != "P123" {
		t.Fatalf("bound bytes: %s %v", got, err)
	}
}
