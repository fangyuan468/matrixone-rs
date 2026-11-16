package gateway

import (
	"testing"
	"time"
)

func TestOnUpdateTimestampBinaryPrepareAndConflictUpdate(t *testing.T) {
	db, stop := startTestServer(t, t.TempDir())
	defer stop()
	execSQL(t, db, "CREATE TABLE users(id INT PRIMARY KEY, counter INT, created_at DATETIME DEFAULT CURRENT_TIMESTAMP, updated_at DATETIME DEFAULT CURRENT_TIMESTAMP ON UPDATE CURRENT_TIMESTAMP)")
	statement, err := db.Prepare("INSERT INTO users(id,counter) VALUES(?,?) ON DUPLICATE KEY UPDATE counter=counter+VALUES(counter),created_at=CURRENT_TIMESTAMP()")
	if err != nil {
		t.Fatal(err)
	}
	defer statement.Close()
	if _, err = statement.Exec(112, 1); err != nil {
		t.Fatal(err)
	}
	var counter int
	var created, updated string
	if err = db.QueryRow("SELECT counter,created_at,updated_at FROM users").Scan(&counter, &created, &updated); err != nil {
		t.Fatal(err)
	}
	if counter != 1 || created != updated {
		t.Fatalf("initial timestamps: counter=%d created=%q updated=%q", counter, created, updated)
	}
	initial := updated

	time.Sleep(1100 * time.Millisecond)
	result, err := statement.Exec(112, 2)
	if err != nil {
		t.Fatal(err)
	}
	if affected, err := result.RowsAffected(); err != nil || affected != 1 {
		t.Fatalf("conflict affected=%d err=%v", affected, err)
	}
	if err = db.QueryRow("SELECT counter,created_at,updated_at FROM users").Scan(&counter, &created, &updated); err != nil {
		t.Fatal(err)
	}
	if counter != 3 || created != updated || updated == initial {
		t.Fatalf("conflict timestamps: counter=%d created=%q updated=%q initial=%q", counter, created, updated, initial)
	}

	execSQL(t, db, "UPDATE users SET updated_at='20000101'")
	update, err := db.Prepare("UPDATE users SET counter=? WHERE id=112")
	if err != nil {
		t.Fatal(err)
	}
	defer update.Close()
	if _, err = update.Exec(5); err != nil {
		t.Fatal(err)
	}
	var next string
	if err = db.QueryRow("SELECT updated_at FROM users").Scan(&next); err != nil {
		t.Fatal(err)
	}
	if next == "2000-01-01 00:00:00" {
		t.Fatalf("binary prepared UPDATE did not refresh timestamp: %q", next)
	}

	if _, err = db.Exec("INSERT INTO users VALUES(112,6,DEFAULT,DEFAULT) ON DUPLICATE KEY UPDATE counter=VALUES(counter),updated_at='20010101'"); err != nil {
		t.Fatal(err)
	}
	if err = db.QueryRow("SELECT updated_at FROM users").Scan(&next); err != nil {
		t.Fatal(err)
	}
	if next != "2001-01-01 00:00:00" {
		t.Fatalf("explicit assignment was overwritten: %q", next)
	}
}
