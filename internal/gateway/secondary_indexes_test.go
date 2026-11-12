package gateway

import (
	"testing"

	driver "github.com/go-sql-driver/mysql"
)

func TestSecondaryIndexesPreparedTransactionsAndRestart(t *testing.T) {
	path := t.TempDir()
	db, stop := startTestServer(t, path)
	execSQL(t, db, "CREATE TABLE t(id INT PRIMARY KEY, v VARCHAR(20), UNIQUE KEY uv(v), KEY kv(v))")
	insert, err := db.Prepare("INSERT INTO t VALUES(?,?)")
	if err != nil {
		t.Fatal(err)
	}
	defer insert.Close()
	if _, err := insert.Exec(1, "value"); err != nil {
		t.Fatal(err)
	}
	if _, err := insert.Exec(2, "value"); err == nil {
		t.Fatal("prepared duplicate was accepted")
	} else if duplicate, ok := err.(*driver.MySQLError); !ok || duplicate.Number != 1062 {
		t.Fatalf("wrong duplicate error: %v", err)
	}
	tx, err := db.Begin()
	if err != nil {
		t.Fatal(err)
	}
	execSQL(t, tx, "UPDATE t SET v='changed' WHERE id=1")
	execSQL(t, tx, "INSERT INTO t VALUES(2,'value')")
	if err := tx.Rollback(); err != nil {
		t.Fatal(err)
	}
	stop()
	db, stop = startTestServer(t, path)
	defer stop()
	if _, err := db.Exec("INSERT INTO t VALUES(2,?)", "value"); err == nil {
		t.Fatal("unique index lost after rollback and restart")
	}
	execSQL(t, db, "INSERT INTO t VALUES(2,?)", "changed")
}
