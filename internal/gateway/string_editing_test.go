package gateway

import (
	"database/sql"
	"testing"
)

func TestStringEditingOrdinaryAndPreparedMetadata(t *testing.T) {
	db, stop := startTestServer(t, t.TempDir())
	defer stop()
	execSQL(t, db, "CREATE TABLE edits(s VARCHAR(20))")
	execSQL(t, db, "INSERT INTO edits VALUES('Don''t'),(NULL)")
	query := "SELECT QUOTE(s),STRCMP(s,'a'),INSERT(s,2,2,'你'),STRCMP(BINARY 'a',BINARY 'A') FROM edits"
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
		for i, want := range []string{"VARCHAR", "TINYINT", "VARCHAR", "TINYINT"} {
			if got := types[i].DatabaseTypeName(); got != want {
				t.Fatalf("prepared=%v column %d: %s", prepared, i, got)
			}
		}
		var quoted, inserted string
		var compared, binary int8
		if !rows.Next() {
			t.Fatal(rows.Err())
		}
		if err := rows.Scan(&quoted, &compared, &inserted, &binary); err != nil || quoted != "'Don''t'" || compared != -1 || inserted != "D你't" || binary != 1 {
			t.Fatalf("prepared=%v: %q %d %q %d: %v", prepared, quoted, compared, inserted, binary, err)
		}
		var nulls [3]sql.NullString
		if !rows.Next() {
			t.Fatal(rows.Err())
		}
		if err := rows.Scan(&nulls[0], &nulls[1], &nulls[2], &binary); err != nil || binary != 1 {
			t.Fatalf("NULL scan: %d %v", binary, err)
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
	var quoted, inserted string
	var compared int8
	if err := db.QueryRow("SELECT QUOTE(?),STRCMP(?,?),INSERT(?,2,1,?)", "a\n'", "a", "b", "你好世界", "🙂").Scan(&quoted, &compared, &inserted); err != nil || quoted != "'a\\n'''" || compared != -1 || inserted != "你🙂世界" {
		t.Fatalf("parameters: %q %d %q: %v", quoted, compared, inserted, err)
	}
}
