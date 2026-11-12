package gateway

import "testing"

func TestPrimaryKeyUpdatePreparedAndRestart(t *testing.T) {
	path := t.TempDir()
	db, stop := startTestServer(t, path)
	defer func() {
		if stop != nil {
			stop()
		}
	}()
	execSQL(t, db, "CREATE TABLE t(id INT PRIMARY KEY, u INT UNIQUE, v INT)")
	execSQL(t, db, "INSERT INTO t VALUES(1,10,100),(2,20,200)")
	stmt, err := db.Prepare("UPDATE t SET id=?,v=id WHERE id=?")
	if err != nil {
		t.Fatal(err)
	}
	result, err := stmt.Exec(3, 1)
	if err != nil {
		t.Fatal(err)
	}
	if affected, err := result.RowsAffected(); err != nil || affected != 1 {
		t.Fatalf("affected rows: %d %v", affected, err)
	}
	if _, err := stmt.Exec(2, 3); err == nil {
		t.Fatal("expected duplicate primary key error")
	}
	stmt.Close()
	check := func() {
		t.Helper()
		var u, v int
		if err := db.QueryRow("SELECT u,v FROM t WHERE id=?", 3).Scan(&u, &v); err != nil || u != 10 || v != 1 {
			t.Fatalf("updated row: %d %d %v", u, v, err)
		}
	}
	check()
	stop()
	stop = nil
	db, stop = startTestServer(t, path)
	check()
	execSQL(t, db, "UPDATE t SET u=30 WHERE id=3")
	execSQL(t, db, "INSERT INTO t VALUES(1,10,100)")
}
