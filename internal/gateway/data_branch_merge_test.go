package gateway

import "testing"

func TestDataBranchMergeMySQLProtocolRestartAndConflict(t *testing.T) {
	path := t.TempDir()
	db, stop := startTestServer(t, path)
	for _, statement := range []string{
		"CREATE TABLE parent(id INT PRIMARY KEY, value INT, UNIQUE KEY u(value))",
		"INSERT INTO parent VALUES(1,10),(2,20)",
		"DATA BRANCH CREATE TABLE child FROM parent",
		"UPDATE child SET value=11 WHERE id=1",
		"INSERT INTO parent VALUES(3,30)",
	} {
		execSQL(t, db, statement)
	}
	stop()

	db, stop = startTestServer(t, path)
	defer stop()
	execSQL(t, db, "DATA BRANCH MERGE child INTO parent")
	var value, count int
	if err := db.QueryRow("SELECT value FROM parent WHERE id=1").Scan(&value); err != nil || value != 11 {
		t.Fatalf("merged value=%d err=%v", value, err)
	}
	if err := db.QueryRow("SELECT COUNT(*) FROM parent").Scan(&count); err != nil || count != 3 {
		t.Fatalf("merged count=%d err=%v", count, err)
	}
	execSQL(t, db, "UPDATE child SET value=12 WHERE id=2")
	execSQL(t, db, "UPDATE parent SET value=13 WHERE id=2")
	if _, err := db.Exec("DATA BRANCH MERGE child INTO parent"); err == nil {
		t.Fatal("expected conflict")
	}
	if err := db.QueryRow("SELECT value FROM parent WHERE id=2").Scan(&value); err != nil || value != 13 {
		t.Fatalf("conflict changed target value=%d err=%v", value, err)
	}
}
