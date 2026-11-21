package gateway

import (
	"context"
	"database/sql"
	"encoding/json"
	"errors"
	"testing"

	"github.com/fangyuan468/matrixone-rs/internal/kernel"
	"github.com/go-mysql-org/go-mysql/mysql"
	"github.com/go-mysql-org/go-mysql/stmt"
	driver "github.com/go-sql-driver/mysql"
)

func TestCharPreparedColumnDefinitionsAndNativeLength(t *testing.T) {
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
	if _, err = session.Execute(context.Background(), "CREATE TABLE c(a CHAR(0),b CHAR,c CHAR(255))"); err != nil {
		t.Fatal(err)
	}
	h := &handler{ctx: context.Background(), session: session}
	_, columns, prepared, err := h.HandleStmtPrepare("SELECT a,b,c FROM c")
	if err != nil || columns != 3 {
		t.Fatalf("prepare: columns=%d err=%v", columns, err)
	}
	fields, err := prepared.(*stmt.PreparedStmt).GetColumnFields()
	if err != nil || len(fields) != 3 {
		t.Fatalf("column definitions: %v %v", fields, err)
	}
	for i, length := range []uint32{0, 3, 765} {
		f := fields[i]
		if f.Type != mysql.MYSQL_TYPE_STRING || f.Charset != 33 || f.ColumnLength != length || f.Flag != 0 {
			t.Fatalf("column %d: %+v", i, f)
		}
	}
	tooLong := uint32(256)
	for _, length := range []*uint32{nil, &tooLong} {
		reply := kernel.Reply{Columns: []kernel.Column{{Name: "v", Kind: "char", Length: length}},
			Rows: [][]kernel.Cell{{{Type: "text", Value: json.RawMessage(`"x"`)}}}}
		if _, err := result(reply, false); err == nil {
			t.Fatalf("invalid native CHAR length accepted: %v", length)
		}
	}
}

func TestCharMySQLTextPreparedAndRestart(t *testing.T) {
	path := t.TempDir()
	db, stop := startTestServer(t, path)
	defer func() { stop() }()
	execSQL(t, db, "CREATE TABLE c(id INT PRIMARY KEY,a CHAR(3),z CHAR(0))")
	execSQL(t, db, "INSERT INTO c VALUES(1,'a  ',''),(2,'中🙂文',' '),(3,NULL,NULL),(4,'abc','')")
	check := func(prepared bool) {
		t.Helper()
		query := "SELECT a,z FROM c WHERE id=1"
		var rows *sql.Rows
		var err error
		if prepared {
			query = "SELECT a,z FROM c WHERE id=?"
			rows, err = db.Query(query, 1)
		} else {
			rows, err = db.Query(query)
		}
		if err != nil {
			t.Fatal(err)
		}
		defer rows.Close()
		columns, err := rows.ColumnTypes()
		if err != nil || len(columns) != 2 || columns[0].DatabaseTypeName() != "CHAR" || columns[1].DatabaseTypeName() != "CHAR" {
			t.Fatalf("prepared=%v metadata: %+v %v", prepared, columns, err)
		}
		var a, z string
		if !rows.Next() || rows.Scan(&a, &z) != nil || a != "a  " || z != "" || rows.Next() || rows.Err() != nil {
			t.Fatalf("prepared=%v values: %q %q %v", prepared, a, z, rows.Err())
		}
	}
	check(false)
	check(true)
	var unicode string
	if err := db.QueryRow("SELECT a FROM c WHERE id=?", 2).Scan(&unicode); err != nil || unicode != "中🙂文" {
		t.Fatalf("prepared unicode: %q %v", unicode, err)
	}
	var null sql.NullString
	if err := db.QueryRow("SELECT a FROM c WHERE id=?", 3).Scan(&null); err != nil || null.Valid {
		t.Fatalf("prepared NULL: %+v %v", null, err)
	}
	var trimmed string
	if err := db.QueryRow("SELECT a FROM c WHERE id=4").Scan(&trimmed); err != nil || trimmed != "abc" {
		t.Fatalf("exact-width value: %q %v", trimmed, err)
	}
	var sqlError *driver.MySQLError
	_, err := db.Exec("INSERT INTO c VALUES(5,'abc  ','')")
	if !errors.As(err, &sqlError) || sqlError.Number != 20101 {
		t.Fatalf("padded overflow error: %v", err)
	}
	_, err = db.Exec("UPDATE c SET a=? WHERE id=1", "abcd")
	if !errors.As(err, &sqlError) || sqlError.Number != 1406 || string(sqlError.SQLState[:]) != "22001" {
		t.Fatalf("overflow error: %v", err)
	}
	stop()
	db, stop = startTestServer(t, path)
	check(false)
	check(true)
}
