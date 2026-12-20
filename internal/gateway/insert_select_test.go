package gateway

import (
	"crypto/sha256"
	"encoding/binary"
	"errors"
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

func TestRRInsertSelectWireJSONBudget(t *testing.T) {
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
	count := func(conn *client.Conn, table string) int64 {
		t.Helper()
		r := query(conn, "SELECT COUNT(*) FROM "+table)
		defer r.Close()
		value, err := r.GetInt(0, 0)
		if err != nil {
			t.Fatal(err)
		}
		return value
	}
	readRowID := func(conn *client.Conn, table string) int64 {
		t.Helper()
		r := query(conn, "SELECT id FROM "+table)
		defer r.Close()
		if r.RowNumber() != 1 {
			t.Fatalf("%s returned %d rows", table, r.RowNumber())
		}
		id, err := r.GetInt(0, 0)
		if err != nil {
			t.Fatal(err)
		}
		return id
	}
	const prefix = `"`
	input := prefix + strings.Repeat("x", 300000) + prefix
	inputHash := sha256.Sum256([]byte(input))
	exec(b, "CREATE TABLE js_src(id INT PRIMARY KEY, v LONGTEXT)")
	exec(b, "CREATE TABLE js_dst(id INT PRIMARY KEY, v JSON)")
	source, err := b.Prepare("INSERT INTO js_src VALUES(1,?)")
	if err != nil {
		t.Fatal(err)
	}
	if err := sendJSONLongData(b, source.ID, input); err != nil {
		t.Fatal(err)
	}
	if packet, err := executeLongData(b, source.ID); err != nil || len(packet) == 0 || packet[0] != mysql.OK_HEADER {
		t.Fatalf("insert source JSON: packet=%x err=%v", packet, err)
	}
	source.Close()
	if result := query(b, "SELECT LENGTH(v) FROM js_src"); result != nil {
		length, lengthErr := result.GetInt(0, 0)
		result.Close()
		if lengthErr != nil || length != int64(len(input)) {
			t.Fatalf("source insert length=%d err=%v want=%d", length, lengthErr, len(input))
		}
	}
	exec(a, "SET SESSION TRANSACTION ISOLATION LEVEL REPEATABLE READ")

	for _, mode := range []string{"text", "sql_prepare", "binary_prepare"} {
		t.Run(mode, func(t *testing.T) {
			exec(b, "DELETE FROM js_dst")
			exec(b, "UPDATE js_src SET v=CONCAT(CHAR(34), REPEAT('x',300000), CHAR(34)) WHERE id=1")
			var stmt *client.Stmt
			if mode == "sql_prepare" {
				exec(a, "PREPARE js_copy FROM 'INSERT INTO js_dst SELECT id,v FROM js_src WHERE id=?'")
				exec(a, "SET @js_id=1")
			} else if mode == "binary_prepare" {
				stmt, err = a.Prepare("INSERT INTO js_dst SELECT id,v FROM js_src WHERE id=?")
				if err != nil {
					t.Fatal(err)
				}
				defer stmt.Close()
			}
			if count(c, "js_dst") != 0 {
				t.Fatal("prepare changed destination")
			}
			exec(a, "BEGIN")
			if id := readRowID(a, "js_src"); id != 1 {
				t.Fatalf("source snapshot id=%d", id)
			}
			exec(b, "UPDATE js_src SET v=CONCAT(CHAR(34), REPEAT('y',300000), CHAR(34)) WHERE id=1")
			var result *mysql.Result
			var executeErr error
			switch mode {
			case "text":
				result, executeErr = a.Execute("INSERT INTO js_dst SELECT id,v FROM js_src WHERE id=1")
			case "sql_prepare":
				result, executeErr = a.Execute("EXECUTE js_copy USING @js_id")
			default:
				result, executeErr = stmt.Execute(int64(1))
			}
			if executeErr != nil {
				t.Fatal(executeErr)
			}
			if result.AffectedRows != 1 || result.Status&mysql.SERVER_STATUS_IN_TRANS == 0 {
				t.Fatalf("affected=%d status=%d", result.AffectedRows, result.Status)
			}
			result.Close()
			if id := readRowID(a, "js_dst"); id != 1 {
				t.Fatalf("self-read id=%d", id)
			}
			if count(c, "js_dst") != 0 {
				t.Fatal("uncommitted JSON became visible")
			}
			exec(a, "COMMIT")
			if id := readRowID(c, "js_dst"); id != 1 {
				t.Fatalf("committed id=%d", id)
			}
			t.Logf("mode=%s bytes=%d sha256=%x", mode, len(input), inputHash)
			if mode == "sql_prepare" {
				exec(a, "DEALLOCATE PREPARE js_copy")
			}
		})
	}
}

func sendJSONLongData(c *client.Conn, statement uint32, value string) error {
	const chunkSize = 64 * 1024
	for offset := 0; offset < len(value); {
		end := offset + chunkSize
		if end > len(value) {
			end = len(value)
		}
		chunk := []byte(value[offset:end])
		packet := make([]byte, 4+7+len(chunk))
		packet[4] = mysql.COM_STMT_SEND_LONG_DATA
		binary.LittleEndian.PutUint32(packet[5:9], statement)
		copy(packet[11:], chunk)
		c.ResetSequence()
		if err := c.WritePacket(packet); err != nil {
			return err
		}
		offset = end
	}
	return nil
}

func TestRRInsertSelectWireJSONInvalidIsStatementScoped(t *testing.T) {
	engine, err := kernel.OpenService(t.TempDir(), "REPEATABLE-READ", false)
	if err != nil {
		t.Fatal(err)
	}
	addr := startFixtureGateway(t, engine)
	c, err := client.Connect(addr, "fixture", "fixture-only", "default")
	if err != nil {
		t.Fatal(err)
	}
	defer c.Close()
	for _, query := range []string{
		"CREATE TABLE js_bad_src(id INT PRIMARY KEY, v LONGTEXT)",
		"CREATE TABLE js_bad_dst(id INT PRIMARY KEY, v JSON)",
		"CREATE TABLE js_prior(id INT PRIMARY KEY)",
		"INSERT INTO js_bad_src VALUES(1,'not json')",
		"PREPARE js_bad_copy FROM 'INSERT INTO js_bad_dst SELECT id,v FROM js_bad_src'",
		"BEGIN",
		"INSERT INTO js_prior VALUES(1)",
	} {
		if _, err := c.Execute(query); err != nil {
			t.Fatal(err)
		}
	}
	result, err := c.Execute("EXECUTE js_bad_copy")
	if result != nil {
		result.Close()
	}
	var sqlErr *mysql.MyError
	if !errors.As(err, &sqlErr) || sqlErr.Code != 20301 || sqlErr.State != "HY000" {
		t.Fatalf("execute returned %v, want 20301/HY000", err)
	}
	if !strings.Contains(c.StatusString(), "SERVER_STATUS_IN_TRANS") {
		t.Fatalf("transaction ended after invalid JSON: %s", c.StatusString())
	}
	if result, err := c.Execute("SELECT COUNT(*) FROM js_bad_dst"); err != nil {
		t.Fatal(err)
	} else if got, getErr := result.GetInt(0, 0); getErr != nil || got != 0 {
		t.Fatalf("partial JSON write count=%d err=%v", got, getErr)
	} else {
		result.Close()
	}
	if result, err := c.Execute("SELECT COUNT(*) FROM js_prior"); err != nil {
		t.Fatal(err)
	} else if got, getErr := result.GetInt(0, 0); getErr != nil || got != 1 {
		t.Fatalf("private write count=%d err=%v", got, getErr)
	} else {
		result.Close()
	}
	if _, err := c.Execute("INSERT INTO js_prior VALUES(2)"); err != nil {
		t.Fatal(err)
	}
	if _, err := c.Execute("COMMIT"); err != nil {
		t.Fatal(err)
	}
	if _, err := c.Execute("DEALLOCATE PREPARE js_bad_copy"); err != nil {
		t.Fatal(err)
	}
}

func TestRRInsertSelectWireErrors(t *testing.T) {
	engine, err := kernel.OpenService(t.TempDir(), "REPEATABLE-READ", false)
	if err != nil {
		t.Fatal(err)
	}
	addr := startFixtureGateway(t, engine)
	admin := joinClient(t, addr, "fixture", "fixture-only", "default")
	for _, q := range []string{
		"CREATE TABLE src(id INT PRIMARY KEY)",
		"CREATE TABLE dst(id INT PRIMARY KEY)",
		"CREATE TABLE prior(id INT PRIMARY KEY)",
		"INSERT INTO src VALUES(1),(2)",
		"INSERT INTO dst VALUES(2)",
		"CREATE ROLE rr_copy",
		"CREATE USER rr_user IDENTIFIED BY 'synthetic-copy' DEFAULT ROLE rr_copy",
		"GRANT SELECT ON TABLE default.src TO rr_copy",
		"GRANT INSERT ON TABLE default.dst TO rr_copy",
		"GRANT SELECT ON TABLE default.dst TO rr_copy",
		"GRANT INSERT ON TABLE default.prior TO rr_copy",
		"GRANT SELECT ON TABLE default.prior TO rr_copy",
	} {
		joinExec(t, admin, q)
	}
	for _, mode := range []string{"text", "sql_prepare", "binary_prepare"} {
		t.Run(mode, func(t *testing.T) {
			const selectSQL = "INSERT INTO default.dst SELECT id FROM default.src WHERE id>="
			user := joinClient(t, addr, "sys:rr_user", "synthetic-copy", "")
			execute := func() (*mysql.Result, error) { return user.Execute(selectSQL + "1") }
			switch mode {
			case "sql_prepare":
				joinExec(t, user, "PREPARE p FROM '"+selectSQL+"?'")
				joinExec(t, user, "SET @min=1")
				execute = func() (*mysql.Result, error) { return user.Execute("EXECUTE p USING @min") }
			case "binary_prepare":
				stmt, err := user.Prepare(selectSQL + "?")
				if err != nil {
					t.Fatal(err)
				}
				defer stmt.Close()
				execute = func() (*mysql.Result, error) { return stmt.Execute(int64(1)) }
			}
			assertError := func(code uint16) {
				t.Helper()
				r, err := execute()
				if r != nil {
					r.Close()
				}
				var sqlErr *mysql.MyError
				if !errors.As(err, &sqlErr) || sqlErr.Code != code || sqlErr.State != "HY000" {
					t.Fatalf("execute returned %v, want %d/HY000", err, code)
				}
				t.Logf("execute returned %s", sqlErr)
			}
			joinExec(t, user, "BEGIN")
			joinExec(t, user, "INSERT INTO default.prior VALUES(1)")
			assertError(1062)
			if !strings.Contains(user.StatusString(), "SERVER_STATUS_IN_TRANS") {
				t.Fatalf("lost RR transaction: %s", user.StatusString())
			}
			checkJoinRow(t, user, "SELECT 1, COUNT(*) FROM default.dst", 1)
			checkJoinRow(t, user, "SELECT 1, COUNT(*) FROM default.prior", 1)
			joinExec(t, admin, "REVOKE SELECT ON TABLE default.src FROM rr_copy")
			assertError(20101)
			joinExec(t, user, "ROLLBACK")
			checkJoinRow(t, admin, "SELECT 1, COUNT(*) FROM dst", 1)
			checkJoinRow(t, admin, "SELECT 1, COUNT(*) FROM prior", 0)
			joinExec(t, admin, "GRANT SELECT ON TABLE default.src TO rr_copy")
		})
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
