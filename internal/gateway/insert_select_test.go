package gateway

import "testing"

func TestInsertSelectPreparedAndTransaction(t *testing.T) {
	db, stop := startTestServer(t, t.TempDir())
	defer stop()
	execSQL(t, db, "CREATE TABLE src(id INT PRIMARY KEY, v INT)")
	execSQL(t, db, "CREATE TABLE dst(id INT PRIMARY KEY, v INT)")
	execSQL(t, db, "INSERT INTO src VALUES(1,10),(2,20)")
	stmt, err := db.Prepare("INSERT INTO dst SELECT id,v FROM src WHERE id>?")
	if err != nil {
		t.Fatal(err)
	}
	defer stmt.Close()
	result, err := stmt.Exec(0)
	if err != nil {
		t.Fatal(err)
	}
	if affected, err := result.RowsAffected(); err != nil || affected != 2 {
		t.Fatalf("affected rows: %d %v", affected, err)
	}
	tx, err := db.Begin()
	if err != nil {
		t.Fatal(err)
	}
	if _, err := tx.Exec("INSERT INTO dst SELECT id+10,v FROM dst"); err != nil {
		t.Fatal(err)
	}
	if err := tx.Rollback(); err != nil {
		t.Fatal(err)
	}
	var count int
	if err := db.QueryRow("SELECT COUNT(*) FROM dst").Scan(&count); err != nil || count != 2 {
		t.Fatalf("row count after rollback: %d %v", count, err)
	}
}
