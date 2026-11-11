package gateway

import (
	"context"
	"database/sql"
	"testing"

	"github.com/fangyuan468/matrixone-rs/internal/kernel"
	"github.com/go-mysql-org/go-mysql/mysql"
	"github.com/go-mysql-org/go-mysql/stmt"
)

func TestBooleanPreparedMetadataAndNarrowParameters(t *testing.T) {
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
	ctx := context.Background()
	if _, err = session.Execute(ctx, "CREATE TABLE flags(id INT PRIMARY KEY, b BOOL)"); err != nil {
		t.Fatal(err)
	}
	h := &handler{ctx: ctx, session: session}
	_, columns, prepared, err := h.HandleStmtPrepare("SELECT b FROM flags WHERE id=?")
	if err != nil || columns != 1 {
		t.Fatalf("prepare: %d %v", columns, err)
	}
	fields, err := prepared.(*stmt.PreparedStmt).GetColumnFields()
	if err != nil || len(fields) != 1 || fields[0].Type != mysql.MYSQL_TYPE_TINY || fields[0].ColumnLength != 1 {
		t.Fatalf("metadata: %+v %v", fields, err)
	}
	for id, parameter := range []any{int8(1), uint8(0), int16(1), uint16(0), float32(0.5)} {
		if _, err := session.Execute(ctx, "INSERT INTO flags VALUES(?,?)", id+1, parameter); err != nil {
			t.Fatalf("%T: %v", parameter, err)
		}
	}
	if _, err := session.Execute(ctx, "INSERT INTO flags VALUES(6,?)", int8(2)); err == nil {
		t.Fatal("ambiguous BOOL parameter accepted")
	}
}

func TestBooleanMySQLTextPreparedAndRestart(t *testing.T) {
	path := t.TempDir()
	db, stop := startTestServer(t, path)
	execSQL(t, db, "CREATE TABLE flags(id INT PRIMARY KEY,b BOOL)")
	execSQL(t, db, "INSERT INTO flags VALUES(1,false),(2,true),(3,NULL)")
	insert, err := db.Prepare("INSERT INTO flags VALUES(?,?)")
	if err != nil {
		t.Fatal(err)
	}
	if _, err = insert.Exec(4, true); err != nil {
		t.Fatal(err)
	}
	insert.Close()
	check := func() {
		t.Helper()
		for _, query := range []string{"SELECT b FROM flags WHERE id=4", "SELECT b FROM flags WHERE id=?"} {
			var v bool
			var err error
			if query[len(query)-1] == '?' {
				err = db.QueryRow(query, 4).Scan(&v)
			} else {
				err = db.QueryRow(query).Scan(&v)
			}
			if err != nil || !v {
				t.Fatalf("%s: %v %v", query, v, err)
			}
		}
		var null sql.NullBool
		if err := db.QueryRow("SELECT b FROM flags WHERE id=?", 3).Scan(&null); err != nil || null.Valid {
			t.Fatalf("NULL: %+v %v", null, err)
		}
	}
	check()
	stop()
	db, stop = startTestServer(t, path)
	defer stop()
	check()
}
