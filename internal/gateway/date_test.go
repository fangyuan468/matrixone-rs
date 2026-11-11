package gateway

import (
	"bytes"
	"database/sql"
	"encoding/json"
	"errors"
	"testing"

	"github.com/fangyuan468/matrixone-rs/internal/kernel"
	"github.com/go-mysql-org/go-mysql/mysql"
	driver "github.com/go-sql-driver/mysql"
)

func TestDateMetadataAndEncoding(t *testing.T) {
	reply := kernel.Reply{Columns: []kernel.Column{{Name: "d", Kind: "date"}}, Rows: [][]kernel.Cell{
		{{Type: "date", Value: json.RawMessage(`"2024-02-29"`)}}, {{Type: "null"}},
	}}
	for _, binaryRows := range []bool{false, true} {
		got, err := result(reply, binaryRows)
		if err != nil {
			t.Fatal(err)
		}
		field := got.Fields[0]
		if field.Type != mysql.MYSQL_TYPE_DATE || field.ColumnLength != 64 {
			t.Fatalf("DATE metadata: %+v", field)
		}
		want := append([]byte{10}, []byte("2024-02-29")...)
		if binaryRows {
			want = []byte{0, 0, 4, 0xe8, 0x07, 2, 29}
		}
		if !bytes.Equal(got.RowDatas[0], want) {
			t.Fatalf("binary=%v: %v", binaryRows, got.RowDatas[0])
		}
	}
	for _, invalid := range []string{`"2023-02-29"`, `"0000-01-01"`, `"2024-2-29"`} {
		reply.Rows[0][0].Value = json.RawMessage(invalid)
		if _, err := result(reply, true); err == nil {
			t.Fatalf("accepted invalid date %s", invalid)
		}
	}
}

func TestDateTextPreparedTransactionsAndRestart(t *testing.T) {
	path := t.TempDir()
	db, stop := startTestServer(t, path)
	defer func() { stop() }()
	execSQL(t, db, "CREATE TABLE dates(id DATE PRIMARY KEY, d DATE)")
	execSQL(t, db, "INSERT INTO dates VALUES('2024-02-29','20220102'),('200-1-1',NULL)")
	execSQL(t, db, "INSERT INTO dates VALUES(?,?)", "2020-01-01", "2021-12-31")
	check := func() {
		t.Helper()
		for _, q := range []string{"SELECT d FROM dates WHERE id='2024-02-29'", "SELECT d FROM dates WHERE id=?"} {
			var value string
			var err error
			if q[len(q)-1] == '?' {
				err = db.QueryRow(q, "2024-02-29").Scan(&value)
			} else {
				err = db.QueryRow(q).Scan(&value)
			}
			if err != nil || value != "2022-01-02" {
				t.Fatalf("%s: %q %v", q, value, err)
			}
		}
		var id string
		if err := db.QueryRow("SELECT id FROM dates WHERE id=20240229").Scan(&id); err != nil || id != "2024-02-29" {
			t.Fatalf("numeric comparison: %q %v", id, err)
		}
		var minimum, maximum string
		if err := db.QueryRow("SELECT MIN(id),MAX(id) FROM dates").Scan(&minimum, &maximum); err != nil || minimum != "0200-01-01" || maximum != "2024-02-29" {
			t.Fatalf("extrema: %q %q %v", minimum, maximum, err)
		}
		var nullDate sql.NullString
		if err := db.QueryRow("SELECT d FROM dates WHERE id='200-1-1'").Scan(&nullDate); err != nil || nullDate.Valid {
			t.Fatalf("NULL date: %+v %v", nullDate, err)
		}
	}
	check()
	for _, q := range []string{"INSERT INTO dates VALUES('2024-2-29',NULL)", "INSERT INTO dates VALUES('2023-02-29',NULL)", "INSERT INTO dates VALUES(20240229,NULL)"} {
		if _, err := db.Exec(q); err == nil {
			t.Fatalf("accepted %s", q)
		}
	}
	tx, err := db.Begin()
	if err != nil {
		t.Fatal(err)
	}
	execSQL(t, tx, "UPDATE dates SET d='2024-01-01' WHERE id='2024-02-29'")
	if err := tx.Rollback(); err != nil {
		t.Fatal(err)
	}
	check()
	stop()
	db, stop = startTestServer(t, path)
	check()
}

func TestDatePreparedTypeChangeRequiresReprepare(t *testing.T) {
	db, stop := startTestServer(t, t.TempDir())
	defer stop()
	execSQL(t, db, "CREATE TABLE dates(d DATE)")
	execSQL(t, db, "INSERT INTO dates VALUES('2024-02-29')")
	prepared, err := db.Prepare("SELECT d FROM dates WHERE d=?")
	if err != nil {
		t.Fatal(err)
	}
	defer prepared.Close()
	var value string
	if err := prepared.QueryRow("2024-02-29").Scan(&value); err != nil || value != "2024-02-29" {
		t.Fatalf("initial query: %q %v", value, err)
	}
	execSQL(t, db, "DROP TABLE dates")
	execSQL(t, db, "CREATE TABLE dates(d VARCHAR(20))")
	execSQL(t, db, "INSERT INTO dates VALUES('2024-02-29')")
	err = prepared.QueryRow("2024-02-29").Scan(&value)
	var sqlError *driver.MySQLError
	if !errors.As(err, &sqlError) || sqlError.Number != mysql.ER_NEED_REPREPARE {
		t.Fatalf("changed type should require reprepare: %q %v", value, err)
	}
}
