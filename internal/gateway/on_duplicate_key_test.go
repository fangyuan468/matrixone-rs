package gateway

import (
	"database/sql"
	"errors"
	"strings"
	"testing"

	driver "github.com/go-sql-driver/mysql"
)

func TestOnDuplicateKeyPreparedProtocolAffectedRowsAndRollback(t *testing.T) {
	db, stop := startTestServer(t, t.TempDir())
	defer stop()
	execSQL(t, db, "CREATE TABLE conflicts(id INT PRIMARY KEY, amount INT, label VARCHAR(20), KEY amount(amount))")
	statement, err := db.Prepare("INSERT INTO conflicts SET id=?,amount=?,label=? ON DUPLICATE KEY UPDATE amount=amount+VALUES(amount),label=VALUES(label)")
	if err != nil {
		t.Fatal(err)
	}
	defer statement.Close()
	result, err := statement.Exec(1, 10, "first")
	if err != nil {
		t.Fatal(err)
	}
	if affected, err := result.RowsAffected(); err != nil || affected != 1 {
		t.Fatalf("insert affected=%d err=%v", affected, err)
	}
	result, err = statement.Exec(1, 5, "updated")
	if err != nil {
		t.Fatal(err)
	}
	if affected, err := result.RowsAffected(); err != nil || affected != 1 {
		t.Fatalf("update affected=%d err=%v", affected, err)
	}
	var amount int
	var label string
	if err := db.QueryRow("SELECT amount,label FROM conflicts WHERE id=1").Scan(&amount, &label); err != nil || amount != 15 || label != "updated" {
		t.Fatalf("prepared conflict update: amount=%d label=%q err=%v", amount, label, err)
	}

	tx, err := db.Begin()
	if err != nil {
		t.Fatal(err)
	}
	execSQL(t, tx, "INSERT INTO conflicts VALUES(2,20,'second') ON DUPLICATE KEY UPDATE amount=VALUES(amount)")
	execSQL(t, tx, "INSERT INTO conflicts VALUES(1,100,'rollback') ON DUPLICATE KEY UPDATE amount=amount+VALUES(amount),label=VALUES(label)")
	if err := tx.Rollback(); err != nil {
		t.Fatal(err)
	}
	if err := db.QueryRow("SELECT amount,label FROM conflicts WHERE id=1").Scan(&amount, &label); err != nil || amount != 15 || label != "updated" {
		t.Fatalf("rollback changed conflict row: amount=%d label=%q err=%v", amount, label, err)
	}
	var count int
	if err := db.QueryRow("SELECT COUNT(*) FROM conflicts").Scan(&count); err != nil || count != 1 {
		t.Fatalf("rollback left inserted row: count=%d err=%v", count, err)
	}

	_, err = db.Prepare("INSERT INTO conflicts VALUES(?,?,?) ON DUPLICATE KEY UPDATE amount=VALUES(amount),id=id+1")
	var sqlError *driver.MySQLError
	if !errors.As(err, &sqlError) || sqlError.Number != 1105 || !strings.Contains(sqlError.Message, "do not support update primary key/unique key") {
		t.Fatalf("primary target prepare error: %v", err)
	}
}

func TestOnDuplicateKeyNoopUsesMOAffectedRows(t *testing.T) {
	db, stop := startTestServer(t, t.TempDir())
	defer stop()
	execSQL(t, db, "CREATE TABLE conflict_noop(id INT PRIMARY KEY, value INT)")
	execSQL(t, db, "INSERT INTO conflict_noop VALUES(1,10)")
	result, err := db.Exec("INSERT INTO conflict_noop VALUES(1,10) ON DUPLICATE KEY UPDATE value=VALUES(value)")
	if err != nil {
		t.Fatal(err)
	}
	if affected, err := result.RowsAffected(); err != nil || affected != 1 {
		t.Fatalf("noop affected=%d err=%v", affected, err)
	}
	var value sql.NullInt64
	if err := db.QueryRow("SELECT value FROM conflict_noop").Scan(&value); err != nil || value.Int64 != 10 {
		t.Fatalf("noop changed row: %+v err=%v", value, err)
	}
}
