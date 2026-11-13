package gateway

import (
	"bytes"
	"database/sql"
	"testing"
)

func TestStringByteCodecsOrdinaryPreparedValuesAndTypes(t *testing.T) {
	db, stop := startTestServer(t, t.TempDir())
	defer stop()
	execSQL(t, db, "CREATE TABLE codecs(id INT,s VARCHAR(20),a INT,b INT,c INT,h VARCHAR(20))")
	execSQL(t, db, "INSERT INTO codecs VALUES(1,'你',228,184,173,'00ff'),(2,NULL,NULL,NULL,NULL,NULL)")
	query := "SELECT ASCII(s),ORD(s),CHAR(a,b,c),UNHEX(h) FROM codecs ORDER BY id"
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
		for i, want := range []string{"UNSIGNED TINYINT", "BIGINT", "VARCHAR", "BLOB"} {
			if got := types[i].DatabaseTypeName(); got != want {
				t.Fatalf("prepared=%v column %d: %s", prepared, i, got)
			}
		}
		var ascii uint8
		var ord int64
		var char string
		var decoded []byte
		if !rows.Next() {
			t.Fatal(rows.Err())
		}
		if err := rows.Scan(&ascii, &ord, &char, &decoded); err != nil || ascii != 228 || ord != 10534372 || char != "中" || !bytes.Equal(decoded, []byte{0, 255}) {
			t.Fatalf("prepared=%v: %d %d %q %x: %v", prepared, ascii, ord, char, decoded, err)
		}
		var nulls [4]sql.NullString
		if !rows.Next() {
			t.Fatal(rows.Err())
		}
		if err := rows.Scan(&nulls[0], &nulls[1], &nulls[2], &nulls[3]); err != nil {
			t.Fatal(err)
		}
		for _, value := range nulls {
			if value.Valid {
				t.Fatalf("NULL result: %+v", nulls)
			}
		}
		if rows.Next() || rows.Err() != nil {
			t.Fatal(rows.Err())
		}
		rows.Close()
	}
	var ascii uint8
	var ord int64
	var char string
	var decoded []byte
	if err := db.QueryRow("SELECT ASCII(?),ORD(?),CHAR(?),UNHEX(?)", "🙂", "🙂", uint64(18446744073709551615), "abc").Scan(&ascii, &ord, &char, &decoded); err != nil || ascii != 240 || ord != 2191106032 || char != "\x00" || !bytes.Equal(decoded, []byte{10, 188}) {
		t.Fatalf("parameters: %d %d %q %x: %v", ascii, ord, char, decoded, err)
	}
}
