package gateway

import (
	"crypto/md5"
	"crypto/sha1"
	"crypto/sha256"
	"database/sql"
	"fmt"
	"testing"
)

func TestStringDigestsOrdinaryPreparedValuesAndTypes(t *testing.T) {
	db, stop := startTestServer(t, t.TempDir())
	defer stop()
	execSQL(t, db, "CREATE TABLE digests(id INT,b BLOB)")
	execSQL(t, db, "INSERT INTO digests VALUES(1,X'00ff80'),(2,NULL)")
	query := "SELECT MD5(b),SHA(b),SHA1(b),SHA2(b,256) FROM digests ORDER BY id"
	bytes := []byte{0, 255, 128}
	want := []string{fmt.Sprintf("%x", md5.Sum(bytes)), fmt.Sprintf("%x", sha1.Sum(bytes)), fmt.Sprintf("%x", sha1.Sum(bytes)), fmt.Sprintf("%x", sha256.Sum256(bytes))}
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
		for i := range types {
			if got := types[i].DatabaseTypeName(); got != "VARCHAR" {
				t.Fatalf("prepared=%v column %d: %s", prepared, i, got)
			}
		}
		var got [4]sql.NullString
		if !rows.Next() {
			t.Fatal(rows.Err())
		}
		if err := rows.Scan(&got[0], &got[1], &got[2], &got[3]); err != nil {
			t.Fatal(err)
		}
		for i := range got {
			if !got[i].Valid || got[i].String != want[i] {
				t.Fatalf("prepared=%v column %d: %+v", prepared, i, got[i])
			}
		}
		if !rows.Next() {
			t.Fatal(rows.Err())
		}
		if err := rows.Scan(&got[0], &got[1], &got[2], &got[3]); err != nil {
			t.Fatal(err)
		}
		for i := range got {
			if got[i].Valid {
				t.Fatalf("NULL column %d: %+v", i, got[i])
			}
		}
		if rows.Next() || rows.Err() != nil {
			t.Fatal(rows.Err())
		}
		rows.Close()
	}
	var digest string
	if err := db.QueryRow("SELECT SHA2(?,?)", bytes, 256).Scan(&digest); err != nil || digest != want[3] {
		t.Fatalf("parameters: %s %v", digest, err)
	}
}
