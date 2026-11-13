package gateway

import (
	"context"
	"database/sql"
	"testing"

	"errors"
	driver "github.com/go-sql-driver/mysql"
)

func TestVarcharTextBinaryUnicodeConstraintsAndRestart(t *testing.T) {
	path := t.TempDir()
	db, stop := startTestServer(t, path)
	defer func() {
		if stop != nil {
			stop()
		}
	}()
	execSQL(t, db, "CREATE TABLE names(id BIGINT PRIMARY KEY AUTO_INCREMENT,name VARCHAR(3),v VECF64(2))")
	statement, err := db.Prepare("INSERT INTO names(name,v) VALUES(?,?)")
	if err != nil {
		t.Fatal(err)
	}
	for _, name := range []any{"中🙂文", "a  ", "", nil} {
		if _, err := statement.Exec(name, "[16777217,0]"); err != nil {
			t.Fatal(err)
		}
	}
	_ = statement.Close()
	assertRows := func(db *sql.DB) {
		t.Helper()
		rows, err := db.Query("SELECT name FROM names ORDER BY id")
		if err != nil {
			t.Fatal(err)
		}
		columns, err := rows.ColumnTypes()
		if err != nil || len(columns) != 1 || columns[0].DatabaseTypeName() != "VARCHAR" {
			t.Fatalf("varchar metadata: %+v %v", columns, err)
		}
		var got []sql.NullString
		for rows.Next() {
			var name sql.NullString
			if err := rows.Scan(&name); err != nil {
				t.Fatal(err)
			}
			got = append(got, name)
		}
		err = rows.Err()
		_ = rows.Close()
		if err != nil || len(got) != 4 || got[0].String != "中🙂文" || got[1].String != "a  " || !got[2].Valid || got[2].String != "" || got[3].Valid {
			t.Fatalf("varchar values: %+v %v", got, err)
		}
		var name string
		var distance float64
		err = db.QueryRow("SELECT name,l2_distance(v,?) FROM names WHERE id=?", "[16777220,4]", 1).Scan(&name, &distance)
		if err != nil || name != "中🙂文" || distance != 5 {
			t.Fatalf("binary varchar/vector: %q %g %v", name, distance, err)
		}
		rows, err = db.Query("SELECT name FROM names WHERE id=99")
		if err != nil {
			t.Fatal(err)
		}
		columns, err = rows.ColumnTypes()
		if err != nil || columns[0].DatabaseTypeName() != "VARCHAR" || rows.Next() {
			t.Fatalf("empty varchar metadata: %+v %v", columns, err)
		}
		_ = rows.Close()
	}
	assertRows(db)
	_, err = db.Exec("INSERT INTO names(name) VALUES('ok'),('四个字符')")
	var mysqlError *driver.MySQLError
	if !errors.As(err, &mysqlError) || mysqlError.Number != 20101 || string(mysqlError.SQLState[:]) != "HY000" {
		t.Fatalf("overlong error: %v", err)
	}
	assertRows(db)
	tx, err := db.BeginTx(context.Background(), nil)
	if err != nil {
		t.Fatal(err)
	}
	execSQL(t, tx, "UPDATE names SET name=? WHERE id=?", "新🙂字", 1)
	if err := tx.Rollback(); err != nil {
		t.Fatal(err)
	}
	assertRows(db)
	stop()
	stop = nil
	db, stop = startTestServer(t, path)
	assertRows(db)
	if _, err := db.Exec("UPDATE names SET name='四个字符' WHERE id=1"); err == nil {
		t.Fatal("length constraint lost on restart")
	}
}
