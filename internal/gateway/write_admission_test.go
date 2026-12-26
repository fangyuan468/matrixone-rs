package gateway

import (
	"errors"
	"fmt"
	"strings"
	"testing"
	"time"

	"github.com/fangyuan468/matrixone-rs/internal/kernel"
	"github.com/go-mysql-org/go-mysql/client"
	"github.com/go-mysql-org/go-mysql/mysql"
)

func TestReadCommittedWriteAdmissionWire(t *testing.T) {
	engine, err := kernel.OpenService(t.TempDir(), "READ-COMMITTED", false)
	if err != nil {
		t.Fatal(err)
	}
	address := startFixtureGateway(t, engine)
	connect := func(t *testing.T, user, password, database string) *client.Conn {
		t.Helper()
		c, err := client.Connect(address, user, password, database)
		if err != nil {
			t.Fatal(err)
		}
		t.Cleanup(func() { _ = c.Close() })
		return c
	}
	a, b := connect(t, "fixture", "fixture-only", "default"), connect(t, "fixture", "fixture-only", "default")
	exec := func(t *testing.T, c *client.Conn, query string) {
		t.Helper()
		r, err := c.Execute(query)
		if err != nil {
			t.Fatalf("%s: %v", query, err)
		}
		r.Close()
	}
	for _, query := range []string{
		"CREATE TABLE version_row(id INT, rev INT, ready INT, PRIMARY KEY(id,rev))",
		"INSERT INTO version_row VALUES(1,1,2)",
		"CREATE TABLE status_row(id INT PRIMARY KEY, u INT UNIQUE, v INT NOT NULL)",
		"CREATE VIEW status_view AS SELECT v FROM status_row",
		"SET lock_wait_timeout=1",
	} {
		exec(t, a, query)
	}
	exec(t, b, "SET lock_wait_timeout=1")
	for _, mode := range []string{"text", "sql", "binary"} {
		t.Run(mode, func(t *testing.T) {
			// Keep the two wire clients alive even when a subtest fails.
			for _, connection := range []*client.Conn{a, b} {
				defer exec(t, connection, "ROLLBACK")
				if err := connection.SetDeadline(time.Now().Add(15 * time.Second)); err != nil {
					t.Fatal(err)
				}
			}
			run := func(c *client.Conn, text, template string, wantCode uint16, wantState string, args ...any) *mysql.Result {
				t.Helper()
				var result *mysql.Result
				var err error
				switch mode {
				case "text":
					result, err = c.Execute(text)
				case "sql":
					exec(t, c, "PREPARE p FROM '"+strings.ReplaceAll(template, "'", "''")+"'")
					defer exec(t, c, "DEALLOCATE PREPARE p")
					if len(args) == 0 {
						result, err = c.Execute("EXECUTE p")
					} else {
						exec(t, c, fmt.Sprintf("SET @id=%d, @u=%d, @v=%d", args...))
						result, err = c.Execute("EXECUTE p USING @id,@u,@v")
					}
				case "binary":
					stmt, prepareErr := c.Prepare(template)
					if prepareErr != nil {
						t.Fatalf("prepare %s: %v", template, prepareErr)
					}
					defer stmt.Close()
					columns := 0
					if strings.HasPrefix(text, "SELECT ") {
						columns = 1
					}
					if stmt.ParamNum() != len(args) || stmt.ColumnNum() != columns {
						t.Fatalf("prepare %s: parameters=%d columns=%d", template, stmt.ParamNum(), stmt.ColumnNum())
					}
					result, err = stmt.Execute(args...)
				}
				if wantCode != 0 {
					var wire *mysql.MyError
					if !errors.As(err, &wire) || wire.Code != wantCode || wire.State != wantState {
						t.Fatalf("execute %s: got %v, want %d/%s", text, err, wantCode, wantState)
					}
					return nil
				}
				if err != nil {
					t.Fatalf("execute %s: %v", text, err)
				}
				return result
			}
			queryValue := func(c *client.Conn, query string, want int64) {
				t.Helper()
				result := run(c, query, query, 0, "")
				defer result.Close()
				got, err := result.GetInt(0, 0)
				if err != nil || got != want || len(result.Fields) != 1 ||
					string(result.Fields[0].Name) != "value" || result.Fields[0].Type != mysql.MYSQL_TYPE_LONG {
					t.Fatalf("%s: value=%d err=%v fields=%v", query, got, err, result.Fields)
				}
			}
			ddl := func(query string, inTransaction bool) {
				t.Helper()
				result := run(b, query, query, 0, "")
				defer result.Close()
				if result.AffectedRows != 0 || result.HasResultset() ||
					(result.Status&mysql.SERVER_STATUS_IN_TRANS != 0) != inTransaction {
					t.Fatalf("%s: affected=%d status=%d", query, result.AffectedRows, result.Status)
				}
			}
			upsert := func(id, u, v int, code uint16, inTransaction bool) {
				t.Helper()
				const statement = "INSERT INTO status_row VALUES(%s) ON DUPLICATE KEY UPDATE v=VALUES(v)"
				text := fmt.Sprintf(statement, fmt.Sprintf("%d,%d,%d", id, u, v))
				result := run(b, text, fmt.Sprintf(statement, "?,?,?"), code, "HY000", id, u, v)
				if code == 0 {
					defer result.Close()
					if result.AffectedRows != 1 || result.HasResultset() ||
						(result.Status&mysql.SERVER_STATUS_IN_TRANS != 0) != inTransaction {
						t.Fatalf("%s: affected=%d status=%d", text, result.AffectedRows, result.Status)
					}
				}
			}

			exec(t, a, "DELETE FROM status_row")
			exec(t, a, "INSERT INTO status_row VALUES(1,10,7)")
			exec(t, a, "BEGIN")
			exec(t, a, "SELECT ready FROM version_row WHERE id=1 AND rev=1 FOR UPDATE")
			upsert(1, 10, 8, 0, false)
			upsert(2, 20, 9, 0, false)
			queryValue(a, "SELECT v AS value FROM status_row WHERE id=1", 8)
			queryValue(a, "SELECT v AS value FROM status_row WHERE id=2", 9)
			ddl("DROP TABLE IF EXISTS retired", false)
			const existing = "CREATE TABLE IF NOT EXISTS status_row(other INT PRIMARY KEY)"
			const missing = "CREATE TABLE IF NOT EXISTS absent_row(id INT PRIMARY KEY)"
			ddl(existing, false)
			run(b, missing, missing, 1205, "HY000")
			exec(t, b, "BEGIN")
			ddl("DROP TABLE IF EXISTS retired", true)
			ddl(existing, true)
			upsert(1, 10, 10, 0, true)
			queryValue(b, "SELECT v AS value FROM status_row WHERE id=1", 10)
			exec(t, b, "ROLLBACK")
			queryValue(b, "SELECT v AS value FROM status_row WHERE id=1", 8)
			exec(t, a, "ROLLBACK")
			const strict = "CREATE TABLE status_row(other INT PRIMARY KEY)"
			run(b, strict, strict, 1050, "42S01")
			exec(t, b, "BEGIN")
			ddl(missing, true)
			exec(t, b, "INSERT INTO absent_row VALUES(17)")
			ddl(missing, true)
			queryValue(b, "SELECT id AS value FROM absent_row", 17)
			exec(t, b, "ROLLBACK")
			const readMissing = "SELECT id AS value FROM absent_row"
			_, err := a.Execute(readMissing)
			var missingError *mysql.MyError
			if !errors.As(err, &missingError) || missingError.Code != 1146 || missingError.State != "42S02" {
				t.Fatalf("read after CREATE rollback: %v", err)
			}

			exec(t, a, "BEGIN")
			exec(t, a, "SELECT v FROM status_row WHERE id=1 FOR UPDATE")
			upsert(1, 10, 11, 1205, false)
			upsert(3, 10, 11, 1205, false)
			run(b, "DROP TABLE IF EXISTS status_row", "DROP TABLE IF EXISTS status_row", 1205, "HY000")
			exec(t, a, "ROLLBACK")
			upsert(3, 10, 12, 0, false)
			queryValue(a, "SELECT v AS value FROM status_row WHERE id=1", 12)
			const invalid = "INSERT INTO status_row VALUES(1,10,13),(4,40,NULL) ON DUPLICATE KEY UPDATE v=VALUES(v)"
			run(b, invalid, invalid, 3819, "HY000")
			queryValue(a, "SELECT v AS value FROM status_row WHERE id=1", 12)
			queryValue(a, "SELECT id AS value FROM status_row WHERE u=10", 1)
			queryValue(a, "SELECT MAX(id) AS value FROM status_row", 2)

			run(b, "DROP TABLE retired", "DROP TABLE retired", 1146, "42S02")
			run(b, "DROP TABLE IF EXISTS mo_catalog.mo_user", "DROP TABLE IF EXISTS mo_catalog.mo_user", 20101, "HY000")
			ddl("DROP TABLE IF EXISTS status_view", false)
			queryValue(b, "SELECT v AS value FROM status_view WHERE v=12", 12)
			exec(t, b, "CREATE TEMPORARY TABLE status_row(id INT PRIMARY KEY, v INT)")
			exec(t, b, "INSERT INTO status_row VALUES(1,100)")
			queryValue(b, "SELECT v AS value FROM status_row WHERE id=1", 100)
			ddl("DROP TABLE IF EXISTS status_row", false)
			queryValue(b, "SELECT v AS value FROM status_row WHERE id=1", 12)

			exec(t, b, "BEGIN")
			ddl("DROP TABLE IF EXISTS status_row", true)
			ddl("DROP TABLE IF EXISTS status_row", true)
			exec(t, b, "ROLLBACK")
			queryValue(a, "SELECT v AS value FROM status_row WHERE id=1", 12)
		})
	}

	t.Run("revocation_after_prepare", func(t *testing.T) {
		exec(t, a, "CREATE ROLE lock_writer")
		exec(t, a, "CREATE USER lock_user IDENTIFIED BY 'synthetic-lock-user' DEFAULT ROLE lock_writer")
		for _, tc := range []struct {
			sql, grant, revoke string
		}{
			{
				"CREATE TABLE IF NOT EXISTS default.status_row(other INT PRIMARY KEY)",
				"GRANT CREATE TABLE ON DATABASE * TO lock_writer",
				"REVOKE CREATE TABLE ON DATABASE * FROM lock_writer",
			},
			{
				"CREATE TABLE IF NOT EXISTS default.version_row(k VARCHAR(600) CHARACTER SET ascii COLLATE ascii_bin PRIMARY KEY)",
				"GRANT CREATE TABLE ON DATABASE * TO lock_writer",
				"REVOKE CREATE TABLE ON DATABASE * FROM lock_writer",
			},
			{
				"CREATE TABLE IF NOT EXISTS default.absent_row(id INT PRIMARY KEY)",
				"GRANT CREATE TABLE ON DATABASE * TO lock_writer",
				"REVOKE CREATE TABLE ON DATABASE * FROM lock_writer",
			},
			{
				"DROP TABLE IF EXISTS default.retired",
				"GRANT DROP TABLE ON DATABASE * TO lock_writer",
				"REVOKE DROP TABLE ON DATABASE * FROM lock_writer",
			},
			{
				"INSERT INTO default.status_row VALUES(1,10,99) ON DUPLICATE KEY UPDATE v=VALUES(v)",
				"GRANT INSERT ON TABLE default.status_row TO lock_writer",
				"REVOKE INSERT ON TABLE default.status_row FROM lock_writer",
			},
		} {
			exec(t, a, tc.grant)
			exec(t, a, "GRANT UPDATE ON TABLE default.status_row TO lock_writer")
			c := connect(t, "sys:lock_user:lock_writer", "synthetic-lock-user", "")
			exec(t, c, "PREPARE p FROM '"+tc.sql+"'")
			stmt, err := c.Prepare(tc.sql)
			if err != nil {
				t.Fatalf("prepare %s: %v", tc.sql, err)
			}
			defer stmt.Close()
			exec(t, a, tc.revoke)
			for _, attempt := range []struct {
				mode string
				run  func() (*mysql.Result, error)
			}{
				{"text", func() (*mysql.Result, error) { return c.Execute(tc.sql) }},
				{"sql", func() (*mysql.Result, error) { return c.Execute("EXECUTE p") }},
				{"binary", func() (*mysql.Result, error) { return stmt.Execute() }},
			} {
				_, err := attempt.run()
				var wire *mysql.MyError
				if !errors.As(err, &wire) || wire.Code != 20101 || wire.State != "HY000" {
					t.Fatalf("%s execute after revoke %s: %v", attempt.mode, tc.sql, err)
				}
			}
		}
	})
}
