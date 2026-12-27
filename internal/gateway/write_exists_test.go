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

type writeExistsMode string

const (
	existsOrdinary writeExistsMode = "ordinary"
	existsSQL      writeExistsMode = "sql-prepare"
	existsBinary   writeExistsMode = "binary-prepare"
)

func prepareExistsWrite(t *testing.T, c *client.Conn, mode writeExistsMode, query string, arg *int) (func() (*mysql.Result, error), error) {
	t.Helper()
	switch mode {
	case existsOrdinary:
		if arg != nil {
			query = strings.Replace(query, "?", fmt.Sprint(*arg), 1)
		}
		return func() (*mysql.Result, error) { return c.Execute(query) }, nil
	case existsSQL:
		prepare, err := c.Execute("PREPARE exists_write FROM '" + query + "'")
		if err != nil {
			return nil, err
		}
		prepare.Close()
		t.Cleanup(func() { joinExec(t, c, "DEALLOCATE PREPARE exists_write") })
		execute := "EXECUTE exists_write"
		if arg != nil {
			joinExec(t, c, fmt.Sprintf("SET @exists_arg=%d", *arg))
			execute += " USING @exists_arg"
		}
		return func() (*mysql.Result, error) { return c.Execute(execute) }, nil
	default:
		stmt, err := c.Prepare(query)
		if err != nil {
			return nil, err
		}
		t.Cleanup(func() { _ = stmt.Close() })
		var args []any
		if arg != nil {
			args = append(args, *arg)
		}
		if stmt.ParamNum() != len(args) || stmt.ColumnNum() != 0 {
			t.Fatalf("prepared metadata parameters=%d columns=%d", stmt.ParamNum(), stmt.ColumnNum())
		}
		return func() (*mysql.Result, error) { return stmt.Execute(args...) }, nil
	}
}

func requireExistsWrite(t *testing.T, execute func() (*mysql.Result, error), want uint64) {
	t.Helper()
	result, err := execute()
	if err != nil {
		t.Fatal(err)
	}
	defer result.Close()
	if result.AffectedRows != want || result.ColumnNumber() != 0 || result.RowNumber() != 0 {
		t.Fatalf("write affected %d, columns=%d rows=%d, want %d affected rows and no result columns", result.AffectedRows, result.ColumnNumber(), result.RowNumber(), want)
	}
}

func requireExistsWriteError(t *testing.T, err error, code uint16, state string) {
	t.Helper()
	var actual *mysql.MyError
	if !errors.As(err, &actual) || actual.Code != code || actual.State != state {
		t.Fatalf("got %v, want %d/%s", err, code, state)
	}
}

func writeExistsServer(t *testing.T) string {
	t.Helper()
	engine, err := kernel.OpenService(t.TempDir(), "READ-COMMITTED", false)
	if err != nil {
		t.Fatal(err)
	}
	return startFixtureGateway(t, engine)
}

func TestWriteExistsMySQL(t *testing.T) {
	for _, mode := range []writeExistsMode{existsOrdinary, existsSQL, existsBinary} {
		t.Run(string(mode), func(t *testing.T) {
			addr := writeExistsServer(t)
			writer := joinClient(t, addr, "fixture", "fixture-only", "default")
			reader := joinClient(t, addr, "fixture", "fixture-only", "default")
			for _, q := range []string{
				"CREATE TABLE dest(id INT PRIMARY KEY,k INT,tag INT,uniq INT UNIQUE)",
				"CREATE TABLE src(k INT,tag INT)",
				"INSERT INTO dest VALUES(1,1,9,10),(2,2,9,20),(3,NULL,9,30)",
				"INSERT INTO src VALUES(1,9),(1,9),(2,8),(NULL,9)",
			} {
				joinExec(t, writer, q)
			}
			write := func(name, query string, arg *int, tx bool, want uint64, code uint16, state string) {
				t.Helper()
				t.Run(name, func(t *testing.T) {
					execute, err := prepareExistsWrite(t, writer, mode, query, arg)
					if err != nil {
						t.Fatalf("prepare %s: %v", query, err)
					}
					if tx {
						joinExec(t, writer, "BEGIN")
						defer joinExec(t, writer, "ROLLBACK")
						joinExec(t, writer, "INSERT INTO src VALUES(2,9)")
						joinExec(t, writer, "DELETE FROM src WHERE k=1")
					}
					if code != 0 {
						_, err := execute()
						requireExistsWriteError(t, err, code, state)
						return
					}
					requireExistsWrite(t, execute, want)
					if tx {
						checkJoinRow(t, writer, "SELECT id,uniq FROM dest WHERE id=1", 10)
						rows, err := writer.Execute("SELECT id FROM dest WHERE id=2")
						if err != nil {
							t.Fatal(err)
						}
						defer rows.Close()
						if rows.RowNumber() != 0 {
							t.Fatal("transaction did not use its own source changes")
						}
						rows, err = reader.Execute("SELECT id FROM dest WHERE id=2")
						if err != nil {
							t.Fatal(err)
						}
						defer rows.Close()
						if rows.RowNumber() != 1 {
							t.Fatal("uncommitted delete was visible to another connection")
						}
					}
				})
			}
			tag := 9
			write("correlated-duplicate-null", "UPDATE dest d SET uniq=uniq+1 WHERE EXISTS(SELECT NULL FROM src s WHERE s.k=d.k AND s.tag=d.tag AND s.tag=?)", &tag, false, 1, 0, "")
			checkJoinRow(t, reader, "SELECT id,uniq FROM dest WHERE id=1", 11)
			write("same-table-stable-read", "UPDATE dest d SET uniq=uniq+10 WHERE EXISTS(SELECT 1 FROM dest s WHERE s.id+1=d.id AND s.uniq<25)", nil, false, 2, 0, "")
			checkJoinRow(t, reader, "SELECT id,uniq FROM dest WHERE id=1", 11)
			write("conflict", "UPDATE dest SET uniq=0 WHERE EXISTS(SELECT NULL FROM src)", nil, false, 0, 1062, "HY000")
			r, err := reader.Execute("SELECT id,uniq FROM dest ORDER BY id")
			if err != nil {
				t.Fatal(err)
			}
			for i, want := range []int64{11, 30, 40} {
				if got, err := r.GetInt(i, 1); err != nil || got != want {
					t.Fatalf("failed statement changed id %d: got %d, want %d (%v)", i+1, got, want, err)
				}
			}
			r.Close()
			joinExec(t, writer, "UPDATE dest SET uniq=10 WHERE id=1")
			write("transaction-source-changes", "DELETE FROM dest AS d WHERE EXISTS(SELECT 1 FROM src s WHERE s.k=d.k AND s.tag=d.tag)", nil, true, 1, 0, "")
			write("retained-in-null", "DELETE FROM dest WHERE k NOT IN (SELECT k FROM src)", nil, false, 0, 0, "")
			write("nested-shadow", "UPDATE dest d SET tag=10 WHERE EXISTS(SELECT 1 FROM src s WHERE s.k=d.k AND EXISTS(SELECT 1 FROM src d WHERE d.k=s.k AND d.tag=9)) AND d.id=1", nil, false, 1, 0, "")
			write("anti", "DELETE FROM dest AS d WHERE NOT EXISTS(SELECT NULL FROM src s WHERE s.k=d.k AND s.tag=9)", nil, false, 2, 0, "")
			joinExec(t, writer, "DELETE FROM src")
			write("empty", "DELETE FROM dest WHERE NOT EXISTS(SELECT NULL FROM src)", nil, false, 1, 0, "")
			for _, tc := range []struct {
				query string
				code  uint16
				state string
			}{
				{"UPDATE dest SET uniq=1 WHERE id=1 AND EXISTS(SELECT 1 FROM missing_source)", 1146, "42S02"},
				{"DELETE FROM dest WHERE EXISTS(SELECT missing_column FROM src)", 20301, "HY000"},
				{"DELETE FROM dest AS d WHERE EXISTS(SELECT 1 FROM src d WHERE d.uniq=10)", 20301, "HY000"},
				{"UPDATE dest SET uniq=(SELECT 1) WHERE EXISTS(SELECT 1 FROM src)", 1235, "0A000"},
				{"DELETE FROM dest WHERE id=(SELECT 1)", 1235, "0A000"},
				{"DELETE FROM dest WHERE id<ALL(SELECT k FROM src)", 1235, "0A000"},
			} {
				t.Run(tc.query, func(t *testing.T) {
					execute, err := prepareExistsWrite(t, writer, mode, tc.query, nil)
					if mode == existsOrdinary {
						_, err = execute()
					}
					requireExistsWriteError(t, err, tc.code, tc.state)
				})
			}
		})
	}
}

func TestWriteExistsAuthorizationAndLockHandoff(t *testing.T) {
	for _, mode := range []writeExistsMode{existsOrdinary, existsSQL, existsBinary} {
		t.Run(string(mode), func(t *testing.T) {
			addr := writeExistsServer(t)
			system := joinClient(t, addr, "fixture", "fixture-only", "default")
			joinExec(t, system, "CREATE ACCOUNT a ADMIN_NAME admin IDENTIFIED BY 'synthetic-admin'")
			joinExec(t, system, "CREATE ACCOUNT b ADMIN_NAME admin IDENTIFIED BY 'synthetic-admin'")
			admin := joinClient(t, addr, "a:admin", "synthetic-admin", "default")
			other := joinClient(t, addr, "b:admin", "synthetic-admin", "default")
			for _, q := range []string{
				"CREATE TABLE dest(id INT PRIMARY KEY, v INT)",
				"CREATE TABLE src(id INT PRIMARY KEY, visible INT)",
				"CREATE ROLE writer",
				"CREATE USER member IDENTIFIED BY 'synthetic-member' DEFAULT ROLE writer",
				"GRANT UPDATE ON TABLE default.dest TO writer",
			} {
				joinExec(t, admin, q)
			}
			member := joinClient(t, addr, "a:member:writer", "synthetic-member", "")
			joinExec(t, other, "CREATE TABLE src(id INT PRIMARY KEY, visible INT)")
			joinExec(t, other, "INSERT INTO src VALUES(1,1)")
			query := "UPDATE default.dest SET v=99 WHERE id=1 AND EXISTS(SELECT 1 FROM default.src s WHERE s.id=dest.id AND s.visible=1)"
			t.Run("revoke-source", func(t *testing.T) {
				execute, err := prepareExistsWrite(t, member, mode, query, nil)
				if mode == existsOrdinary {
					_, err = execute()
				}
				requireExistsWriteError(t, err, 20101, "HY000")
				joinExec(t, admin, "GRANT SELECT ON TABLE default.src TO writer")
				execute, err = prepareExistsWrite(t, member, mode, query, nil)
				if err != nil {
					t.Fatal(err)
				}
				requireExistsWrite(t, execute, 0)
				joinExec(t, admin, "INSERT INTO dest VALUES(1,13)")
				requireExistsWrite(t, execute, 0) // Tenant b's identically named source is populated.
				joinExec(t, admin, "REVOKE SELECT ON TABLE default.src FROM writer")
				_, err = execute()
				requireExistsWriteError(t, err, 20101, "HY000")
				checkJoinRow(t, admin, "SELECT id,v FROM dest", 13)
			})

			joinExec(t, admin, "GRANT SELECT ON TABLE default.src TO writer")
			joinExec(t, admin, "INSERT INTO src VALUES(1,1)")
			for _, release := range []string{"COMMIT", "ROLLBACK"} {
				t.Run(release, func(t *testing.T) {
					execute, err := prepareExistsWrite(t, member, mode, query, nil)
					if err != nil {
						t.Fatal(err)
					}
					joinExec(t, admin, "UPDATE dest SET v=13 WHERE id=1")
					joinExec(t, admin, "UPDATE src SET visible=1 WHERE id=1")
					joinExec(t, admin, "BEGIN")
					defer joinExec(t, admin, "ROLLBACK")
					joinExec(t, admin, "UPDATE src SET visible=0 WHERE id=1")
					type outcome struct {
						result *mysql.Result
						err    error
					}
					finished := make(chan outcome, 1)
					go func() {
						r, err := execute()
						finished <- outcome{r, err}
					}()
					select {
					case got := <-finished:
						if got.result != nil {
							got.result.Close()
						}
						t.Fatalf("write finished before source lock release: %v", got.err)
					case <-time.After(100 * time.Millisecond):
					}
					joinExec(t, admin, release)
					got := <-finished
					var want uint64
					value := int64(13)
					if release == "ROLLBACK" {
						want, value = 1, 99
					}
					requireExistsWrite(t, func() (*mysql.Result, error) { return got.result, got.err }, want)
					checkJoinRow(t, admin, "SELECT id,v FROM dest", value)
				})
			}
		})
	}
}
