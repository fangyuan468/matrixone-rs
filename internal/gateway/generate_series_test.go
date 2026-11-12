package gateway

import "testing"

func TestGenerateSeriesClientPreparedAndInsert(t *testing.T) {
	db, stop := startTestServer(t, t.TempDir())
	defer stop()
	query := "SELECT g.result FROM generate_series(?,?) g ORDER BY g.result"
	stmt, err := db.Prepare(query)
	if err != nil {
		t.Fatal(err)
	}
	defer stmt.Close()
	rows, err := stmt.Query(3, 1)
	if err != nil {
		t.Fatal(err)
	}
	columns, err := rows.ColumnTypes()
	if err != nil || len(columns) != 1 || columns[0].Name() != "result" || columns[0].DatabaseTypeName() != "BIGINT" {
		t.Fatalf("series metadata: %v %v", columns, err)
	}
	for _, expected := range []int64{1, 2, 3} {
		var value int64
		if !rows.Next() {
			t.Fatalf("missing row %d: %v", expected, rows.Err())
		}
		if err := rows.Scan(&value); err != nil || value != expected {
			t.Fatalf("series row: %d %v", value, err)
		}
	}
	if rows.Next() || rows.Err() != nil {
		t.Fatalf("unexpected remaining series rows: %v", rows.Err())
	}
	rows.Close()
	if _, err := stmt.Query(nil, 1); err == nil {
		t.Fatal("NULL series bound accepted")
	}
	execSQL(t, db, "CREATE TABLE dst(id BIGINT PRIMARY KEY)")
	insert, err := db.Prepare("INSERT INTO dst SELECT result FROM generate_series(?,?)")
	if err != nil {
		t.Fatal(err)
	}
	defer insert.Close()
	result, err := insert.Exec(1, 3)
	if err != nil {
		t.Fatal(err)
	}
	if affected, err := result.RowsAffected(); err != nil || affected != 3 {
		t.Fatalf("affected rows: %d %v", affected, err)
	}
	var count int
	if err := db.QueryRow("SELECT COUNT(*) FROM dst").Scan(&count); err != nil || count != 3 {
		t.Fatalf("inserted count: %d %v", count, err)
	}
}
