package gateway

import (
	"bytes"
	"database/sql"
	"testing"
)

func TestStringUUIDCodecsOrdinaryPreparedValuesAndTypes(t *testing.T) {
	db, stop := startTestServer(t, t.TempDir())
	defer stop()
	uuid := "6ccd780c-baba-1026-9564-5b8c656024db"
	raw := []byte{0x10, 0x26, 0xba, 0xba, 0x6c, 0xcd, 0x78, 0x0c, 0x95, 0x64, 0x5b, 0x8c, 0x65, 0x60, 0x24, 0xdb}
	execSQL(t, db, "CREATE TABLE uuid_values(u VARCHAR(50),flag DECIMAL(4,2))")
	execSQL(t, db, "INSERT INTO uuid_values VALUES('"+uuid+"',0.4),(NULL,NULL)")
	query := "SELECT IS_UUID(u),UUID_TO_BIN(u,flag),BIN_TO_UUID(UUID_TO_BIN(u,flag),flag) FROM uuid_values ORDER BY u DESC"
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
		// The existing MO wire mapping exposes VARBINARY as VARCHAR.
		for i, expected := range []string{"TINYINT", "VARCHAR", "VARCHAR"} {
			if got := types[i].DatabaseTypeName(); got != expected {
				t.Fatalf("prepared=%v column %d: %s", prepared, i, got)
			}
		}
		for _, valid := range []bool{true, false} {
			if !rows.Next() {
				t.Fatal(rows.Err())
			}
			var ok sql.NullBool
			var encoded []byte
			var decoded sql.NullString
			if err := rows.Scan(&ok, &encoded, &decoded); err != nil {
				t.Fatal(err)
			}
			if ok.Valid != valid || decoded.Valid != valid || (valid && (!ok.Bool || decoded.String != uuid || !bytes.Equal(encoded, raw))) || (!valid && encoded != nil) {
				t.Fatalf("prepared=%v valid=%v ok=%+v bytes=%x uuid=%+v", prepared, valid, ok, encoded, decoded)
			}
		}
		if rows.Next() || rows.Err() != nil {
			t.Fatal(rows.Err())
		}
		rows.Close()
	}
	var got string
	if err := db.QueryRow("SELECT BIN_TO_UUID(UUID_TO_BIN(?,?),?)", uuid, -0.4, "0.4").Scan(&got); err != nil || got != uuid {
		t.Fatalf("bound values: %q %v", got, err)
	}
	if err := db.QueryRow("SELECT BIN_TO_UUID(?,?)", raw, true).Scan(&got); err != nil || got != uuid {
		t.Fatalf("bound raw bytes: %q %v", got, err)
	}
}
