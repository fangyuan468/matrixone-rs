package gateway

import (
	"bytes"
	"database/sql"
	"testing"
)

func TestStringSetsOrdinaryPreparedValuesAndTypes(t *testing.T) {
	db, stop := startTestServer(t, t.TempDir())
	defer stop()
	execSQL(t, db, "CREATE TABLE sets(id INT,n INT,s VARCHAR(10),b BLOB)")
	execSQL(t, db, "INSERT INTO sets VALUES(1,1,'Σ',UNHEX('ff')),(2,NULL,NULL,NULL)")
	query := "SELECT ELT(n,b,s),MAKE_SET(n,b,s),EXPORT_SET(n,'Y','N','',2),FIELD(s,'ς') FROM sets ORDER BY id"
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
		if err != nil || len(types) != 4 {
			t.Fatalf("metadata: %v", err)
		}
		for i, want := range []string{"BLOB", "BLOB", "VARCHAR", "UNSIGNED BIGINT"} {
			if got := types[i].DatabaseTypeName(); got != want {
				t.Fatalf("prepared=%v column %d: %s", prepared, i, got)
			}
		}
		var elt, set []byte
		var exported string
		var field uint64
		if !rows.Next() {
			t.Fatal(rows.Err())
		}
		if err := rows.Scan(&elt, &set, &exported, &field); err != nil || !bytes.Equal(elt, []byte{255}) || !bytes.Equal(set, []byte{255}) || exported != "YN" || field != 1 {
			t.Fatalf("prepared=%v: %x %x %s %d: %v", prepared, elt, set, exported, field, err)
		}
		var nulls [3]sql.NullString
		if !rows.Next() {
			t.Fatal(rows.Err())
		}
		if err := rows.Scan(&nulls[0], &nulls[1], &nulls[2], &field); err != nil || nulls[0].Valid || nulls[1].Valid || nulls[2].Valid || field != 0 {
			t.Fatalf("NULL results: %+v %d: %v", nulls, field, err)
		}
		if rows.Next() || rows.Err() != nil {
			t.Fatal(rows.Err())
		}
		rows.Close()
	}
	var elt sql.NullString
	var set, exported string
	var field uint64
	if err := db.QueryRow("SELECT ELT(?,'a'),MAKE_SET(?,'a','b'),EXPORT_SET(?,'Y','N',NULL,2),FIELD(?,'Σ')", uint64(18446744073709551615), -1, 1, "ς").Scan(&elt, &set, &exported, &field); err != nil || elt.Valid || set != "a,b" || exported != "Y,N" || field != 1 {
		t.Fatalf("parameters: %+v %s %s %d: %v", elt, set, exported, field, err)
	}
}
