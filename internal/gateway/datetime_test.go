package gateway

import (
	"bytes"
	"encoding/json"
	"errors"
	"testing"

	"github.com/fangyuan468/matrixone-rs/internal/kernel"
	"github.com/go-mysql-org/go-mysql/mysql"
	driver "github.com/go-sql-driver/mysql"
)

func TestDateTimeMetadataAndEncoding(t *testing.T) {
	scale := uint32(3)
	reply := kernel.Reply{Columns: []kernel.Column{{Name: "d", Kind: "datetime", Scale: &scale}}, Rows: [][]kernel.Cell{
		{{Type: "date_time", Value: json.RawMessage(`"2024-02-29 12:34:56.123000"`)}}, {{Type: "null"}},
	}}
	for _, binaryRows := range []bool{false, true} {
		got, err := result(reply, binaryRows)
		if err != nil {
			t.Fatal(err)
		}
		field := got.Fields[0]
		if field.Type != mysql.MYSQL_TYPE_DATETIME || field.ColumnLength != 64 || field.Decimal != 3 {
			t.Fatalf("DATETIME metadata: %+v", field)
		}
		want := append([]byte{23}, []byte("2024-02-29 12:34:56.123")...)
		if binaryRows {
			want = []byte{0, 0, 11, 0xe8, 0x07, 2, 29, 12, 34, 56, 0x78, 0xe0, 1, 0}
		}
		if !bytes.Equal(got.RowDatas[0], want) {
			t.Fatalf("binary=%v: %v", binaryRows, got.RowDatas[0])
		}
	}
	for _, invalid := range []string{`"2023-02-29 00:00:00.000000"`, `"2024-02-29 12:34:56.123001"`, `"2024-02-29 12:34:56"`} {
		reply.Rows[0][0].Value = json.RawMessage(invalid)
		if _, err := result(reply, true); err == nil {
			t.Fatalf("accepted invalid datetime %s", invalid)
		}
	}
}

func TestDateTimeTextPreparedComparisonAndRestart(t *testing.T) {
	path := t.TempDir()
	db, stop := startTestServer(t, path)
	defer func() { stop() }()
	execSQL(t, db, "CREATE TABLE times(id DATETIME(3) PRIMARY KEY, finer DATETIME(6))")
	execSQL(t, db, "INSERT INTO times VALUES('2024-02-29 23:59:59.9995','2024-03-01 00:00:00.000001')")
	execSQL(t, db, "INSERT INTO times VALUES(?,?)", "1969-12-31 23:59:59.1234", "1969-12-31 23:59:59.123456")
	check := func() {
		t.Helper()
		for _, query := range []string{"SELECT id FROM times WHERE id='2024-03-01 00:00:00.0001'", "SELECT id FROM times WHERE id=?"} {
			var value string
			var err error
			if query[len(query)-1] == '?' {
				err = db.QueryRow(query, "2024-03-01 00:00:00.0001").Scan(&value)
			} else {
				err = db.QueryRow(query).Scan(&value)
			}
			if err != nil || value != "2024-03-01 00:00:00.000" {
				t.Fatalf("%s: %q %v", query, value, err)
			}
		}
		var count int
		if err := db.QueryRow("SELECT COUNT(*) FROM times WHERE id=finer").Scan(&count); err != nil || count != 0 {
			t.Fatalf("cross-scale values were rounded for comparison: %d %v", count, err)
		}
		var minimum string
		if err := db.QueryRow("SELECT MIN(id) FROM times").Scan(&minimum); err != nil || minimum != "1969-12-31 23:59:59.123" {
			t.Fatalf("MIN: %q %v", minimum, err)
		}
	}
	check()
	for _, query := range []string{"INSERT INTO times VALUES('2024-03-01 00:00:00.0004',NULL)", "INSERT INTO times VALUES('2023-02-29 00:00:00',NULL)", "INSERT INTO times VALUES(20240101000000,NULL)"} {
		if _, err := db.Exec(query); err == nil {
			t.Fatalf("accepted %s", query)
		}
	}
	tx, err := db.Begin()
	if err != nil {
		t.Fatal(err)
	}
	execSQL(t, tx, "UPDATE times SET finer='2020-01-01' WHERE id='2024-03-01'")
	if err := tx.Rollback(); err != nil {
		t.Fatal(err)
	}
	check()
	stop()
	db, stop = startTestServer(t, path)
	check()
}

func TestDateTimePreparedScaleChangeRequiresReprepare(t *testing.T) {
	db, stop := startTestServer(t, t.TempDir())
	defer stop()
	execSQL(t, db, "CREATE TABLE times(d DATETIME(3))")
	prepared, err := db.Prepare("SELECT d FROM times")
	if err != nil {
		t.Fatal(err)
	}
	defer prepared.Close()
	execSQL(t, db, "DROP TABLE times")
	execSQL(t, db, "CREATE TABLE times(d DATETIME(6))")
	rows, err := prepared.Query()
	if rows != nil {
		rows.Close()
	}
	var sqlError *driver.MySQLError
	if !errors.As(err, &sqlError) || sqlError.Number != mysql.ER_NEED_REPREPARE {
		t.Fatalf("changed scale should require reprepare: %v", err)
	}
}
