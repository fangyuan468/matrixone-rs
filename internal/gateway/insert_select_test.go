package gateway

import (
	"strings"
	"testing"

	"github.com/fangyuan468/matrixone-rs/internal/kernel"
	"github.com/go-mysql-org/go-mysql/client"
	"github.com/go-mysql-org/go-mysql/mysql"
)

func TestRRInsertSelectWireModes(t *testing.T) {
	engine, err := kernel.OpenService(t.TempDir(), "READ-COMMITTED", false)
	if err != nil {
		t.Fatal(err)
	}
	addr := startFixtureGateway(t, engine)
	connect := func() *client.Conn {
		t.Helper()
		c, err := client.Connect(addr, "fixture", "fixture-only", "default")
		if err != nil {
			t.Fatal(err)
		}
		t.Cleanup(func() { _ = c.Close() })
		return c
	}
	a, b, c := connect(), connect(), connect()
	query := func(conn *client.Conn, sql string) *mysql.Result {
		t.Helper()
		r, err := conn.Execute(sql)
		if err != nil {
			t.Fatalf("%s: %v", sql, err)
		}
		return r
	}
	exec := func(conn *client.Conn, sql string) { t.Helper(); query(conn, sql).Close() }
	one := func(conn *client.Conn, sql string, want int64) {
		t.Helper()
		r := query(conn, sql)
		defer r.Close()
		got, err := r.GetInt(0, 0)
		if err != nil || got != want {
			t.Fatalf("%s: got %d, err %v, want %d", sql, got, err, want)
		}
	}
	exec(b, "CREATE TABLE src(id INT PRIMARY KEY,v INT)")
	exec(b, "CREATE TABLE dst(id INT PRIMARY KEY,v INT)")
	exec(b, "INSERT INTO src VALUES(1,10)")
	exec(a, "SET SESSION TRANSACTION ISOLATION LEVEL REPEATABLE READ")
	for _, mode := range []string{"text", "sql prepare", "binary prepare"} {
		t.Run(mode, func(t *testing.T) {
			exec(b, "DELETE FROM dst")
			exec(b, "UPDATE src SET v=10 WHERE id=1")
			var stmt *client.Stmt
			if mode == "sql prepare" {
				exec(a, "PREPARE p FROM 'INSERT INTO dst(id,v) SELECT id,v FROM src WHERE id=?'")
				exec(a, "SET @p=1")
			} else if mode == "binary prepare" {
				var err error
				stmt, err = a.Prepare("INSERT INTO dst(id,v) SELECT id,v FROM src WHERE id=?")
				if err != nil {
					t.Fatal(err)
				}
				defer stmt.Close()
			}
			one(c, "SELECT COUNT(*) FROM dst", 0)
			exec(a, "BEGIN")
			one(a, "SELECT v FROM src WHERE id=1", 10)
			exec(b, "UPDATE src SET v=20 WHERE id=1")
			var r *mysql.Result
			var err error
			switch mode {
			case "text":
				r, err = a.Execute("INSERT INTO dst(id,v) SELECT id,v FROM src WHERE id=1")
			case "sql prepare":
				r, err = a.Execute("EXECUTE p USING @p")
			default:
				r, err = stmt.Execute(int64(1))
			}
			if err != nil {
				t.Fatal(err)
			}
			if r.AffectedRows != 1 || r.Status&mysql.SERVER_STATUS_IN_TRANS == 0 {
				t.Fatalf("affected=%d status=%d", r.AffectedRows, r.Status)
			}
			r.Close()
			one(a, "SELECT v FROM dst WHERE id=1", 10)
			one(c, "SELECT COUNT(*) FROM dst", 0)
			exec(a, "COMMIT")
			one(c, "SELECT v FROM dst WHERE id=1", 10)
			one(c, "SELECT v FROM src WHERE id=1", 20)
			if mode == "sql prepare" {
				exec(a, "DEALLOCATE PREPARE p")
			}
		})
	}
	for _, mode := range []string{"sql", "binary"} {
		exec(b, "DELETE FROM dst")
		exec(b, "UPDATE src SET v=20 WHERE id=1")
		exec(a, "SET autocommit=0")
		var stmt *client.Stmt
		if mode == "sql" {
			exec(a, "SET @p=1")
			exec(a, "PREPARE q FROM 'INSERT INTO dst SELECT id,v FROM src WHERE id=?'")
		} else {
			stmt, err = a.Prepare("INSERT INTO dst SELECT id,v FROM src WHERE id=?")
			if err != nil {
				t.Fatal(err)
			}
		}
		if strings.Contains(a.StatusString(), "SERVER_STATUS_IN_TRANS") {
			t.Fatalf("%s prepare started transaction: %s", mode, a.StatusString())
		}
		one(c, "SELECT COUNT(*) FROM dst", 0)
		exec(b, "UPDATE src SET v=30 WHERE id=1")
		var result *mysql.Result
		if mode == "sql" {
			result, err = a.Execute("EXECUTE q USING @p")
		} else {
			result, err = stmt.Execute(int64(1))
		}
		if err != nil {
			t.Fatal(err)
		}
		if result.AffectedRows != 1 || result.Status&mysql.SERVER_STATUS_IN_TRANS == 0 {
			t.Fatalf("%s implicit transaction affected=%d status=%d", mode, result.AffectedRows, result.Status)
		}
		result.Close()
		one(a, "SELECT v FROM dst", 30)
		one(c, "SELECT COUNT(*) FROM dst", 0)
		exec(a, "COMMIT")
		one(c, "SELECT v FROM dst", 30)
		if stmt != nil {
			_ = stmt.Close()
		} else {
			exec(a, "DEALLOCATE PREPARE q")
		}
		exec(a, "SET autocommit=1")
	}
}

func TestInsertSelectPreparedAndTransaction(t *testing.T) {
	db, stop := startTestServer(t, t.TempDir())
	defer stop()
	execSQL(t, db, "CREATE TABLE src(id INT PRIMARY KEY, v INT)")
	execSQL(t, db, "CREATE TABLE dst(id INT PRIMARY KEY, v INT)")
	execSQL(t, db, "INSERT INTO src VALUES(1,10),(2,20)")
	stmt, err := db.Prepare("INSERT INTO dst SELECT id,v FROM src WHERE id>?")
	if err != nil {
		t.Fatal(err)
	}
	defer stmt.Close()
	result, err := stmt.Exec(0)
	if err != nil {
		t.Fatal(err)
	}
	if affected, err := result.RowsAffected(); err != nil || affected != 2 {
		t.Fatalf("affected rows: %d %v", affected, err)
	}
	tx, err := db.Begin()
	if err != nil {
		t.Fatal(err)
	}
	if _, err := tx.Exec("INSERT INTO dst SELECT id+10,v FROM dst"); err != nil {
		t.Fatal(err)
	}
	if err := tx.Rollback(); err != nil {
		t.Fatal(err)
	}
	var count int
	if err := db.QueryRow("SELECT COUNT(*) FROM dst").Scan(&count); err != nil || count != 2 {
		t.Fatalf("row count after rollback: %d %v", count, err)
	}
}
