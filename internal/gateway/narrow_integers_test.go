package gateway

import (
	"context"
	"database/sql"
	"encoding/binary"
	"encoding/json"
	"errors"
	"testing"

	"github.com/fangyuan468/matrixone-rs/internal/kernel"
	"github.com/go-mysql-org/go-mysql/mysql"
	"github.com/go-mysql-org/go-mysql/stmt"
	driver "github.com/go-sql-driver/mysql"
)

func TestNarrowIntegerPreparedColumnDefinitions(t *testing.T) {
	engine, err := kernel.Open(t.TempDir())
	if err != nil {
		t.Fatal(err)
	}
	defer engine.Close()
	session, err := engine.NewSession()
	if err != nil {
		t.Fatal(err)
	}
	defer session.Close()
	if _, err = session.Execute(context.Background(), "CREATE TABLE n(a TINYINT, b TINYINT UNSIGNED, c SMALLINT, d SMALLINT UNSIGNED)"); err != nil {
		t.Fatal(err)
	}
	h := &handler{ctx: context.Background(), session: session}
	_, columns, prepared, err := h.HandleStmtPrepare("SELECT a,b,c,d FROM n WHERE b=?")
	if err != nil || columns != 4 {
		t.Fatalf("prepare: columns=%d err=%v", columns, err)
	}
	fields, err := prepared.(*stmt.PreparedStmt).GetColumnFields()
	if err != nil || len(fields) != 4 {
		t.Fatalf("column definitions: %v %v", fields, err)
	}
	for i, field := range fields {
		wantType := uint8(mysql.MYSQL_TYPE_TINY)
		if i >= 2 {
			wantType = mysql.MYSQL_TYPE_SHORT
		}
		if field.Type != wantType || (field.Flag&mysql.UNSIGNED_FLAG != 0) != (i%2 == 1) {
			t.Errorf("column %d: %+v", i, field)
		}
	}
}

func TestNarrowIntegerMetadataAndEncoding(t *testing.T) {
	tests := []struct {
		kind     string
		value    string
		want     uint16
		typ      uint8
		length   uint32
		unsigned bool
	}{
		{"int8", "-128", 0x80, mysql.MYSQL_TYPE_TINY, 8, false},
		{"uint8", "255", 0xff, mysql.MYSQL_TYPE_TINY, 8, true},
		{"int16", "-32768", 0x8000, mysql.MYSQL_TYPE_SHORT, 16, false},
		{"uint16", "65535", 0xffff, mysql.MYSQL_TYPE_SHORT, 16, true},
	}
	for _, tc := range tests {
		reply := kernel.Reply{Columns: []kernel.Column{{Name: "v", Kind: tc.kind}},
			Rows: [][]kernel.Cell{{{Type: "int", Value: json.RawMessage(tc.value)}}, {{Type: "null"}}}}
		for _, binaryRows := range []bool{false, true} {
			got, err := result(reply, binaryRows)
			if err != nil {
				t.Fatal(err)
			}
			field := got.Resultset.Fields[0]
			if field.Type != tc.typ || field.ColumnLength != tc.length || (field.Flag&mysql.UNSIGNED_FLAG != 0) != tc.unsigned {
				t.Fatalf("%s metadata: %+v", tc.kind, field)
			}
			row := got.Resultset.RowDatas[0]
			if binaryRows {
				if tc.typ == mysql.MYSQL_TYPE_TINY && (len(row) != 3 || row[2] != byte(tc.want)) {
					t.Fatalf("%s binary row %v", tc.kind, row)
				}
				if tc.typ == mysql.MYSQL_TYPE_SHORT && (len(row) != 4 || binary.LittleEndian.Uint16(row[2:]) != tc.want) {
					t.Fatalf("%s binary row %v", tc.kind, row)
				}
			} else if string(row[1:]) != tc.value {
				t.Fatalf("%s text row %v", tc.kind, row)
			}
		}
		reply.Rows[0][0].Value = json.RawMessage("65536")
		if _, err := result(reply, true); err == nil {
			t.Fatalf("%s accepted out of range native result", tc.kind)
		}
	}
}

func TestNarrowIntegerMySQLTextPreparedAndRestart(t *testing.T) {
	path := t.TempDir()
	db, stop := startTestServer(t, path)
	execSQL(t, db, "CREATE TABLE n(id INT PRIMARY KEY,a TINYINT,b TINYINT UNSIGNED,c SMALLINT,d SMALLINT UNSIGNED)")
	execSQL(t, db, "INSERT INTO n VALUES(1,-128,255,-32768,65535),(2,NULL,NULL,NULL,NULL)")
	check := func(prepared bool) {
		t.Helper()
		var rows *sql.Rows
		var err error
		if prepared {
			rows, err = db.Query("SELECT a,b,c,d FROM n WHERE id=?", 1)
		} else {
			rows, err = db.Query("SELECT a,b,c,d FROM n WHERE id=1")
		}
		if err != nil {
			t.Fatal(err)
		}
		defer rows.Close()
		var a, b, c, d int64
		if !rows.Next() || rows.Scan(&a, &b, &c, &d) != nil || a != -128 || b != 255 || c != -32768 || d != 65535 {
			t.Fatalf("prepared %v: %d %d %d %d: %v", prepared, a, b, c, d, rows.Err())
		}
	}
	check(false)
	check(true)
	for _, prepared := range []bool{false, true} {
		var err error
		if prepared {
			_, err = db.Exec("INSERT INTO n VALUES(4,0,?,0,0)", 256)
		} else {
			_, err = db.Exec("INSERT INTO n VALUES(4,0,256,0,0)")
		}
		var sqlError *driver.MySQLError
		if !errors.As(err, &sqlError) || sqlError.Number != 1690 || string(sqlError.SQLState[:]) != "22001" {
			t.Fatalf("prepared=%v: wrong overflow error: %v", prepared, err)
		}
	}
	var v sql.NullInt64
	if err := db.QueryRow("SELECT b FROM n WHERE id=?", 2).Scan(&v); err != nil || v.Valid {
		t.Fatalf("NULL prepared value: %+v %v", v, err)
	}
	stop()
	db, stop = startTestServer(t, path)
	defer stop()
	check(true)
}

func TestNarrowIntegerPreparedSchemaChangeRequiresReprepare(t *testing.T) {
	db, stop := startTestServer(t, t.TempDir())
	defer stop()
	execSQL(t, db, "CREATE TABLE n(id INT PRIMARY KEY,a TINYINT UNSIGNED)")
	execSQL(t, db, "INSERT INTO n VALUES(1,255)")
	prepared, err := db.Prepare("SELECT a FROM n WHERE id=?")
	if err != nil {
		t.Fatal(err)
	}
	defer prepared.Close()
	var value int64
	if err := prepared.QueryRow(1).Scan(&value); err != nil || value != 255 {
		t.Fatalf("before schema change: %d %v", value, err)
	}
	execSQL(t, db, "DROP TABLE n")
	execSQL(t, db, "CREATE TABLE n(id INT PRIMARY KEY,a TINYINT)")
	execSQL(t, db, "INSERT INTO n VALUES(1,-1)")
	err = prepared.QueryRow(1).Scan(&value)
	var sqlError *driver.MySQLError
	if !errors.As(err, &sqlError) || sqlError.Number != mysql.ER_NEED_REPREPARE {
		t.Fatalf("changed signedness should require reprepare, got %d %v", value, err)
	}
	if err := db.QueryRow("SELECT a FROM n WHERE id=?", 1).Scan(&value); err != nil || value != -1 {
		t.Fatalf("fresh prepare: %d %v", value, err)
	}
	star, err := db.Prepare("SELECT * FROM n WHERE id=?")
	if err != nil {
		t.Fatal(err)
	}
	defer star.Close()
	execSQL(t, db, "ALTER TABLE n ADD COLUMN b SMALLINT")
	var id int64
	err = star.QueryRow(1).Scan(&id, &value)
	if !errors.As(err, &sqlError) || sqlError.Number != mysql.ER_NEED_REPREPARE {
		t.Fatalf("changed column count should require reprepare: %v", err)
	}
}
