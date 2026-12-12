package gateway

import (
	"database/sql"
	"encoding/json"
	"errors"
	"testing"

	driver "github.com/go-sql-driver/mysql"
)

func TestSyncCommitSnapshotAndTransactionBoundary(t *testing.T) {
	db, stop := startTestServer(t, t.TempDir())
	defer stop()
	execSQL(t, db, "CREATE TABLE barrier_t(id INT)")
	execSQL(t, db, "INSERT INTO barrier_t VALUES (42)")
	tx, err := db.Begin()
	if err != nil {
		t.Fatal(err)
	}
	defer tx.Rollback()
	execSQL(t, tx, "INSERT INTO barrier_t VALUES (99)")

	assertBarrier := func(rows *sql.Rows, err error) {
		t.Helper()
		if err != nil {
			t.Fatal(err)
		}
		defer rows.Close()
		columns, err := rows.ColumnTypes()
		if err != nil || len(columns) != 1 || columns[0].DatabaseTypeName() != "VARCHAR" {
			t.Fatalf("unexpected barrier metadata %v, error %v", columns, err)
		}
		if !rows.Next() {
			t.Fatalf("missing barrier row, error %v", rows.Err())
		}
		var result string
		if err := rows.Scan(&result); err != nil {
			t.Fatal(err)
		}
		if rows.Next() || rows.Err() != nil {
			t.Fatalf("unexpected barrier result length, error %v", rows.Err())
		}
		var value struct {
			Method string `json:"method"`
			Result string `json:"result"`
		}
		if err := json.Unmarshal([]byte(result), &value); err != nil ||
			value.Method != "SYNCCOMMIT" || value.Result != "single-node committed snapshot barrier" {
			t.Fatalf("unexpected barrier result %q: %v", result, err)
		}
	}
	assertBarrier(tx.Query("SELECT mo_ctl('cn','synccommit','')"))
	assertBarrier(db.Query("SELECT mo_ctl('CN','SYNCCOMMIT','')"))
	var id int
	if err := tx.QueryRow("SELECT id FROM barrier_t WHERE id=99").Scan(&id); err != nil || id != 99 {
		t.Fatalf("transaction lost own write: %d %v", id, err)
	}
	if err := db.QueryRow("SELECT id FROM barrier_t WHERE id=99").Scan(&id); !errors.Is(err, sql.ErrNoRows) {
		t.Fatalf("uncommitted write became visible: %d %v", id, err)
	}
	if err := db.QueryRow("SELECT id FROM barrier_t WHERE id=42").Scan(&id); err != nil || id != 42 {
		t.Fatalf("committed write not visible: %d %v", id, err)
	}
	if err := tx.Rollback(); err != nil {
		t.Fatal(err)
	}
	if err := db.QueryRow("SELECT id FROM barrier_t WHERE id=99").Scan(&id); !errors.Is(err, sql.ErrNoRows) {
		t.Fatalf("barrier committed the transaction: %d %v", id, err)
	}
	stmt, err := db.Prepare("SELECT mo_ctl('cn','synccommit','') AS barrier")
	if err != nil {
		t.Fatal(err)
	}
	defer stmt.Close()
	assertBarrier(stmt.Query())
	for _, query := range []string{
		"SELECT mo_ctl('wrong','synccommit','')", "SELECT mo_ctl('cn','unknown','')",
	} {
		_, err := db.Exec(query)
		var mysqlErr *driver.MySQLError
		if !errors.As(err, &mysqlErr) || mysqlErr.Number != 20105 {
			t.Fatalf("%s: expected unsupported error, got %v", query, err)
		}
	}
}
