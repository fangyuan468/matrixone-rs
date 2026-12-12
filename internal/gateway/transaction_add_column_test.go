package gateway

import (
	"database/sql"
	"errors"
	"testing"
	"time"

	"github.com/fangyuan468/matrixone-rs/internal/kernel"
	driver "github.com/go-sql-driver/mysql"
)

func transactionDDLClient(t *testing.T) *sql.DB {
	t.Helper()
	engine, err := kernel.OpenService(t.TempDir(), "REPEATABLE-READ", false)
	if err != nil {
		t.Fatal(err)
	}
	cfg := driver.NewConfig()
	cfg.User, cfg.Passwd = "fixture", "fixture-only"
	cfg.Net, cfg.Addr, cfg.DBName = "tcp", startFixtureGateway(t, engine), "default"
	cfg.Timeout, cfg.ReadTimeout, cfg.WriteTimeout = 6*time.Second, 6*time.Second, 6*time.Second
	connector, err := driver.NewConnector(cfg)
	if err != nil {
		t.Fatal(err)
	}
	db := sql.OpenDB(connector)
	db.SetMaxOpenConns(1)
	t.Cleanup(func() { _ = db.Close() })
	return db
}

func TestTransactionDropDatabaseAfterRead(t *testing.T) {
	db := transactionDDLClient(t)
	execSQL(t, db, "CREATE DATABASE tmp_ddl")
	execSQL(t, db, "USE tmp_ddl")
	execSQL(t, db, "SET autocommit=0")
	execSQL(t, db, "CREATE TABLE Notes(ItemID INT PRIMARY KEY)")
	execSQL(t, db, "INSERT INTO Notes VALUES(7)")
	rows, err := db.Query("DESC notes")
	if err != nil {
		t.Fatal(err)
	}
	var name string
	var rest [6]any
	if !rows.Next() {
		t.Fatalf("no column: %v", rows.Err())
	}
	if err := rows.Scan(&name, &rest[0], &rest[1], &rest[2], &rest[3], &rest[4], &rest[5]); err != nil || name != "ItemID" {
		t.Fatalf("name=%s: %v", name, err)
	}
	if err := rows.Close(); err != nil {
		t.Fatal(err)
	}
	execSQL(t, db, "COMMIT")
	for _, end := range []string{"ROLLBACK", "COMMIT"} {
		execSQL(t, db, "USE tmp_ddl")
		if err := db.QueryRow("SHOW TABLES").Scan(&name); err != nil || name != "notes" {
			t.Fatalf("table=%s: %v", name, err)
		}
		execSQL(t, db, "DROP DATABASE tmp_ddl")
		execSQL(t, db, end)
	}
	if _, err := db.Exec("USE tmp_ddl"); err == nil {
		t.Fatal("dropped database still present")
	}
}

func TestTransactionAddColumnBeforeFirstWrite(t *testing.T) {
	db := transactionDDLClient(t)
	db.SetMaxOpenConns(2)
	tx, err := db.Begin()
	if err != nil {
		t.Fatal(err)
	}
	defer tx.Rollback()
	execSQL(t, tx, "CREATE TABLE labels(id INT PRIMARY KEY, code VARCHAR(16) UNIQUE) DEFAULT CHARSET=utf8 COLLATE utf8_bin")
	execSQL(t, tx, "INSERT INTO labels VALUES(?,?),(?,?)", 7, "A", 8, "a")
	execSQL(t, tx, "DROP TABLE labels")
	if _, err := tx.Exec("INSERT INTO labels VALUES(?,?)", 9, "B"); err == nil {
		t.Fatal("insert into dropped table succeeded")
	} else {
		var missing *driver.MySQLError
		if !errors.As(err, &missing) || missing.Number != 1146 {
			t.Fatalf("missing table: %v", err)
		}
	}
	execSQL(t, tx, "CREATE TABLE labels(id INT)")
	execSQL(t, tx, "ALTER TABLE labels ADD COLUMN label VARCHAR(16)")
	_, err = tx.Exec("ALTER TABLE labels ADD COLUMN LABEL INT")
	var duplicate *driver.MySQLError
	if !errors.As(err, &duplicate) || duplicate.Number != 1060 || string(duplicate.SQLState[:]) != "HY000" {
		t.Fatalf("duplicate column: %v", err)
	}
	execSQL(t, tx, "INSERT INTO labels VALUES(?,?)", 7, "visible")
	var count int
	if err := db.QueryRow("SELECT COUNT(*) FROM information_schema.tables WHERE table_schema=DATABASE() AND table_name='labels'").Scan(&count); err != nil || count != 0 {
		t.Fatalf("uncommitted table count = %d, error = %v", count, err)
	}
	if err := tx.Commit(); err != nil {
		t.Fatal(err)
	}
	rows, err := db.Query("SELECT * FROM labels")
	if err != nil {
		t.Fatal(err)
	}
	defer rows.Close()
	columns, err := rows.Columns()
	if err != nil || len(columns) != 2 || columns[0] != "id" || columns[1] != "label" {
		t.Fatalf("columns = %v, error = %v", columns, err)
	}
	var id int
	var label string
	if !rows.Next() {
		t.Fatalf("missing committed row: %v", rows.Err())
	}
	if err := rows.Scan(&id, &label); err != nil || id != 7 || label != "visible" {
		t.Fatalf("row = (%d, %q), error = %v", id, label, err)
	}
	if rows.Next() || rows.Err() != nil {
		t.Fatalf("unexpected end of result: %v", rows.Err())
	}
}
