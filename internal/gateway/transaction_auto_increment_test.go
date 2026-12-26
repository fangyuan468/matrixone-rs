package gateway

import (
	"errors"
	"fmt"
	"strconv"
	"testing"
	"time"

	"github.com/fangyuan468/matrixone-rs/internal/kernel"
	"github.com/go-mysql-org/go-mysql/client"
	"github.com/go-mysql-org/go-mysql/mysql"
)

func TestTransactionalAutoIncrementWire(t *testing.T) {
	for _, isolation := range []string{"READ-COMMITTED", "REPEATABLE-READ"} {
		t.Run(isolation, func(t *testing.T) {
			engine, err := kernel.OpenService(t.TempDir(), isolation, false)
			if err != nil {
				t.Fatal(err)
			}
			address := startFixtureGateway(t, engine)
			connect := func(t *testing.T, user, password string) *client.Conn {
				t.Helper()
				conn, err := client.Connect(address, user, password, "")
				if err != nil {
					t.Fatal(err)
				}
				t.Cleanup(func() { _ = conn.Close() })
				if err := conn.SetDeadline(time.Now().Add(15 * time.Second)); err != nil {
					t.Fatal(err)
				}
				return conn
			}
			execute := func(t *testing.T, conn *client.Conn, query string) *mysql.Result {
				t.Helper()
				result, err := conn.Execute(query)
				if err != nil {
					t.Fatalf("%s: %v", query, err)
				}
				t.Cleanup(result.Close)
				return result
			}
			checkError := func(t *testing.T, err error, code uint16, state string) {
				t.Helper()
				var wire *mysql.MyError
				if !errors.As(err, &wire) || wire.Code != code || wire.State != state {
					t.Fatalf("want %d/%s, got %v", code, state, err)
				}
			}
			admin := connect(t, "fixture", "fixture-only")
			execute(t, admin, "CREATE DATABASE sequence_test")
			execute(t, admin, "CREATE TABLE sequence_test.parent(id INT PRIMARY KEY)")
			execute(t, admin, "CREATE ROLE sequence_reader")
			execute(t, admin, "CREATE USER sequence_guest IDENTIFIED BY 'synthetic-reader' DEFAULT ROLE sequence_reader")
			for _, mode := range []string{"text", "sql", "binary"} {
				t.Run(mode, func(t *testing.T) {
					conn := connect(t, "fixture", "fixture-only")
					guest := connect(t, "sys:sequence_guest:sequence_reader", "synthetic-reader")
					table := "sequence_test.start_" + mode
					ddl := "CREATE TABLE " + table + "(id BIGINT UNSIGNED AUTO_INCREMENT PRIMARY KEY, v INT, KEY ix(v)) AUTO_INCREMENT=1099511627776"
					run := func(query string, columns int, args ...int) (*mysql.Result, error) {
						t.Helper()
						switch mode {
						case "sql":
							execute(t, conn, "PREPARE start_stmt FROM '"+query+"'")
							defer execute(t, conn, "DEALLOCATE PREPARE start_stmt")
							if len(args) == 0 {
								return conn.Execute("EXECUTE start_stmt")
							}
							execute(t, conn, fmt.Sprintf("SET @start_arg=%d", args[0]))
							return conn.Execute("EXECUTE start_stmt USING @start_arg")
						case "binary":
							stmt, err := conn.Prepare(query)
							if err != nil {
								t.Fatalf("prepare %s: %v", query, err)
							}
							defer stmt.Close()
							if stmt.ParamNum() != len(args) || stmt.ColumnNum() != columns {
								t.Fatalf("prepare %s: %d parameters, %d columns", query, stmt.ParamNum(), stmt.ColumnNum())
							}
							if len(args) == 0 {
								return stmt.Execute()
							}
							return stmt.Execute(args[0])
						default:
							return conn.Execute(query)
						}
					}

					execute(t, conn, "SET auto_increment_offset=23")
					execute(t, conn, "BEGIN")
					if _, err := run(ddl, 0); err != nil {
						t.Fatalf("execute CREATE: %v", err)
					}
					_, err := admin.Execute("SELECT id FROM " + table)
					checkError(t, err, 1146, "42S02")
					_, err = run(ddl, 0)
					checkError(t, err, 1050, "42S01")
					insert, read := "INSERT INTO "+table+"(v) VALUES(?)", "SELECT id,LAST_INSERT_ID() AS generated FROM "+table+" WHERE v=?"
					var args []int
					const payload = 7
					if mode == "text" {
						insert = "INSERT INTO " + table + "(v) VALUES(" + strconv.Itoa(payload) + ")"
						read = "SELECT id,LAST_INSERT_ID() AS generated FROM " + table + " WHERE v=" + strconv.Itoa(payload)
					} else {
						args = []int{payload}
					}
					const first = uint64(1 << 40)
					res, err := run(insert, 0, args...)
					if err != nil || res.AffectedRows != 1 || res.InsertId != first {
						t.Fatalf("insert ID or affected rows: %v, %v", res, err)
					}
					res, err = run(read, 2, args...)
					if err != nil {
						t.Fatal(err)
					}
					defer res.Close()
					if len(res.Fields) != 2 || res.RowNumber() != 1 {
						t.Fatalf("read shape: %v", res)
					}
					for i, name := range []string{"id", "generated"} {
						field := res.Fields[i]
						got, err := res.GetUint(0, i)
						if err != nil || got != first || string(field.Name) != name ||
							field.Type != mysql.MYSQL_TYPE_LONGLONG || field.Flag&mysql.UNSIGNED_FLAG == 0 {
							t.Fatalf("%s: value=%d, field=%+v, error=%v", name, got, field, err)
						}
					}
					for _, start := range []struct {
						suffix, option string
						want           uint64
					}{
						{"session", "", 23},
						{"zero", " AUTO_INCREMENT=0", 23},
						{"small", " AUTO_INCREMENT=3", 3},
					} {
						name := table + "_" + start.suffix
						if _, err := run("CREATE TABLE "+name+
							"(id INT AUTO_INCREMENT PRIMARY KEY)"+start.option, 0); err != nil {
							t.Fatalf("create %s: %v", name, err)
						}
						res, err := run("INSERT INTO "+name+" VALUES()", 0)
						if err != nil || res.InsertId != start.want {
							t.Fatalf("%s: want insert ID %d, got %v, %v", name, start.want, res, err)
						}
					}
					bad := "CREATE TABLE sequence_test.unsupported(id INT AUTO_INCREMENT PRIMARY KEY, p INT, FOREIGN KEY(p) REFERENCES sequence_test.parent(id) ON DELETE CASCADE) AUTO_INCREMENT=3"
					_, err = run(bad, 0)
					checkError(t, err, 1235, "0A000")
					_, err = conn.Execute("SELECT id FROM sequence_test.unsupported")
					checkError(t, err, 1146, "42S02")
					execute(t, conn, "COMMIT")
					visible := execute(t, admin, "SELECT id,v FROM "+table)
					id, idErr := visible.GetUint(0, 0)
					v, vErr := visible.GetInt(0, 1)
					if visible.RowNumber() != 1 || idErr != nil || vErr != nil || id != first || v != payload {
						t.Fatalf("committed row: id=%d (%v), v=%d (%v)", id, idErr, v, vErr)
					}

					execute(t, guest, "BEGIN")
					repeat := "CREATE TABLE IF NOT EXISTS " + table + "(id BIGINT UNSIGNED AUTO_INCREMENT PRIMARY KEY) AUTO_INCREMENT=3"
					switch mode {
					case "sql":
						_, err = guest.Execute("PREPARE forbidden FROM '" + repeat + "'")
					case "binary":
						_, err = guest.Prepare(repeat)
					default:
						_, err = guest.Execute(repeat)
					}
					checkError(t, err, 20101, "HY000")
					execute(t, guest, "ROLLBACK")

					if mode != "text" {
						execute(t, admin, "GRANT CREATE TABLE ON DATABASE sequence_test TO sequence_reader")
						var stmt *client.Stmt
						if mode == "sql" {
							execute(t, guest, "PREPARE previously_allowed FROM '"+repeat+"'")
							defer execute(t, guest, "DEALLOCATE PREPARE previously_allowed")
						} else {
							stmt, err = guest.Prepare(repeat)
							if err != nil {
								t.Fatalf("prepare with grant: %v", err)
							}
							defer stmt.Close()
						}
						execute(t, admin, "REVOKE CREATE TABLE ON DATABASE sequence_test FROM sequence_reader")
						execute(t, guest, "BEGIN")
						if mode == "sql" {
							_, err = guest.Execute("EXECUTE previously_allowed")
						} else {
							_, err = stmt.Execute()
						}
						checkError(t, err, 20101, "HY000")
						execute(t, guest, "ROLLBACK")
					}
					res = execute(t, admin, "INSERT INTO "+table+"(v) VALUES(8)")
					if res.InsertId != first+1 {
						t.Fatalf("sequence changed after denied DDL: %d", res.InsertId)
					}
				})
			}
		})
	}
}
