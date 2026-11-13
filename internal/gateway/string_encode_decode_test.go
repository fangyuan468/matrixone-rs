package gateway

import (
	"bytes"
	"database/sql"
	"testing"
)

func TestStringEncodeDecodeOrdinaryPreparedValuesAndTypes(t *testing.T) {
	db, stop := startTestServer(t, t.TempDir())
	defer stop()
	execSQL(t, db, "CREATE TABLE codec(id INT,b BLOB)")
	execSQL(t, db, "INSERT INTO codec VALUES(1,X'00ffc0800d0a'),(2,NULL)")
	query := "SELECT ENCODE('mytext','mykeystring'),DECODE(X'562c778a6367','mykeystring'),DECODE(ENCODE(b,'k'),'k') FROM codec ORDER BY id"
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
		for i, expected := range []string{"BLOB", "VARCHAR", "VARCHAR"} {
			if got := types[i].DatabaseTypeName(); got != expected {
				t.Fatalf("prepared=%v column %d: %s", prepared, i, got)
			}
		}
		for _, valid := range []bool{true, false} {
			if !rows.Next() {
				t.Fatal(rows.Err())
			}
			var encoded, decoded string
			var raw sql.NullString
			if err := rows.Scan(&encoded, &decoded, &raw); err != nil {
				t.Fatal(err)
			}
			if !bytes.Equal([]byte(encoded), []byte{0x56, 0x2c, 0x77, 0x8a, 0x63, 0x67}) || decoded != "mytext" || raw.Valid != valid || (valid && !bytes.Equal([]byte(raw.String), []byte{0, 255, 192, 128, 13, 10})) {
				t.Fatalf("prepared=%v encoded=%x decoded=%q raw=%+v", prepared, encoded, decoded, raw)
			}
		}
		if rows.Next() || rows.Err() != nil {
			t.Fatal(rows.Err())
		}
		rows.Close()
	}
	var got []byte
	key := []byte{0, 255, 128}
	if err := db.QueryRow("SELECT DECODE(ENCODE(?,?),?)", []byte{0, 255, 192, 128, 13, 10}, key, key).Scan(&got); err != nil || !bytes.Equal(got, []byte{0, 255, 192, 128, 13, 10}) {
		t.Fatalf("bound bytes: %x %v", got, err)
	}
}
