//go:build mo_reference

// Run against a disposable loopback service. Expectations come from MatrixOne
// f964de9b. A rejected statement is a difference even if rollback works.
package workloads

import (
	"context"
	"database/sql"
	"errors"
	"fmt"
	"net"
	"os"
	"testing"
	"time"

	"github.com/go-sql-driver/mysql"
)

func TestTransactionDDL(t *testing.T) {
	cfg := mysql.NewConfig()
	cfg.Net, cfg.Addr = "tcp", net.JoinHostPort("127.0.0.1", os.Getenv("PROBE_PORT"))
	cfg.User, cfg.Passwd = "root", os.Getenv("PROBE_PASSWORD")
	cfg.Timeout, cfg.ReadTimeout, cfg.WriteTimeout = 5*time.Second, 10*time.Second, 10*time.Second
	driver, err := mysql.NewConnector(cfg)
	check(t, err)
	db := sql.OpenDB(driver)
	defer db.Close()
	ctx := t.Context()
	writer, err := db.Conn(ctx)
	check(t, err)
	defer writer.Close()
	reader, err := db.Conn(ctx)
	check(t, err)
	defer reader.Close()
	name := fmt.Sprintf("txn_probe_%d", time.Now().UnixNano())
	exec(t, writer, "CREATE DATABASE "+name)
	defer exec(t, reader, "DROP DATABASE "+name)
	for _, c := range []*sql.Conn{writer, reader} {
		exec(t, c, "USE "+name)
		exec(t, c, "SET SESSION TRANSACTION ISOLATION LEVEL READ COMMITTED")
	}
	t.Run("wildcard", func(t *testing.T) {
		rows, err := writer.QueryContext(t.Context(), "SHOW VARIABLES LIKE '%'")
		check(t, err)
		defer rows.Close()
		found := false
		for rows.Next() {
			var key string
			var value sql.NullString
			check(t, rows.Scan(&key, &value))
			if key == "validate_password.length" && value.Valid {
				found = true
			}
		}
		check(t, rows.Err())
		if !found {
			t.Fatal("missing validate_password.length")
		}
	})
	t.Run("duplicate_column", func(t *testing.T) {
		exec(t, writer, "CREATE TABLE existing(id INT PRIMARY KEY,v INT)")
		tx, err := writer.BeginTx(t.Context(), nil)
		check(t, err)
		defer tx.Rollback()
		exec(t, tx, "INSERT INTO existing VALUES(1,2)")
		wantError(t, tx, "ALTER TABLE existing ADD COLUMN V INT", 1060, "HY000")
		exec(t, tx, "INSERT INTO existing VALUES(2,3)")
		var total int
		check(t, tx.QueryRowContext(t.Context(), "SELECT SUM(v) FROM existing").Scan(&total))
		if total != 5 {
			t.Fatalf("sum after failed DDL = %d", total)
		}
		check(t, tx.Rollback())
		check(t, reader.QueryRowContext(t.Context(), "SELECT COUNT(*) FROM existing").Scan(&total))
		if total != 0 {
			t.Fatalf("rows after rollback = %d", total)
		}
	})
	t.Run("existing_add_column", func(t *testing.T) {
		exec(t, writer, "CREATE TABLE prior(id INT PRIMARY KEY,v INT)")
		tx, err := writer.BeginTx(t.Context(), nil)
		check(t, err)
		defer tx.Rollback()
		exec(t, tx, "INSERT INTO prior VALUES(1,2)")
		wantError(t, tx, "ALTER TABLE prior ADD COLUMN V INT", 1060, "HY000")
		exec(t, tx, "ALTER TABLE prior ADD COLUMN new_col INT")
		exec(t, tx, "INSERT INTO prior(id,v,new_col) VALUES(2,3,4)")
		var value int
		check(t, tx.QueryRowContext(t.Context(), "SELECT new_col FROM prior WHERE id=2").Scan(&value))
		if value != 4 {
			t.Fatalf("new_col = %d", value)
		}
		check(t, tx.Rollback())
		check(t, reader.QueryRowContext(t.Context(), "SELECT COUNT(*) FROM prior").Scan(&value))
		if value != 0 {
			t.Fatalf("rows after rollback = %d", value)
		}
	})
	t.Run("duplicate_keys", func(t *testing.T) {
		exec(t, writer, "CREATE TABLE items(k BIGINT PRIMARY KEY,v INT,UNIQUE INDEX uv(v))")
		exec(t, writer, "INSERT INTO items VALUES(-7,1)")
		for _, q := range []string{
			"INSERT INTO items VALUES(-7,2)",
			"INSERT INTO items VALUES(2,2),(2,3)",
			"INSERT INTO items VALUES(3,1)",
			"INSERT INTO items VALUES(3,2),(4,2)",
		} {
			wantError(t, writer, q, 1062, "HY000")
			tx, err := writer.BeginTx(t.Context(), nil)
			check(t, err)
			wantError(t, tx, q, 1062, "HY000")
			check(t, tx.Rollback())
		}
	})
	t.Run("index_backfill", func(t *testing.T) {
		tx, err := writer.BeginTx(t.Context(), nil)
		check(t, err)
		defer tx.Rollback()
		exec(t, tx, "CREATE TABLE backfill(id INT PRIMARY KEY,v INT)")
		exec(t, tx, "INSERT INTO backfill VALUES(1,10)")
		exec(t, tx, "CREATE UNIQUE INDEX ix ON backfill(v)")
		wantError(t, tx, "INSERT INTO backfill VALUES(2,10)", 1062, "HY000")
		exec(t, tx, "DROP INDEX ix ON backfill")
		exec(t, tx, "INSERT INTO backfill VALUES(2,10)")
		wantError(t, tx, "CREATE UNIQUE INDEX ix ON backfill(v)", 1062, "HY000")
		exec(t, tx, "CREATE INDEX ix ON backfill(v)")
		count := "SELECT COUNT(*) FROM information_schema.statistics WHERE table_schema='" + name + "' AND table_name='backfill' AND index_name='ix' AND column_name='v'"
		var n int
		check(t, reader.QueryRowContext(t.Context(), count).Scan(&n))
		if n != 0 {
			t.Fatalf("uncommitted index visible to reader (%d rows)", n)
		}
		check(t, tx.Commit())
		check(t, reader.QueryRowContext(t.Context(), count).Scan(&n))
		if n != 1 {
			t.Fatalf("index parts after commit = %d", n)
		}
		check(t, reader.QueryRowContext(t.Context(), "SELECT COUNT(*) FROM backfill WHERE v=10").Scan(&n))
		if n != 2 {
			t.Fatalf("rows after commit = %d", n)
		}
	})
	for _, tc := range []struct {
		name, extra, ddl string
		indexes          int
	}{
		{"unique", "", "CREATE UNIQUE INDEX ix ON t(v)", 1},
		{"secondary", "", "CREATE INDEX ix ON t(v)", 1},
		{"add_column", "", "ALTER TABLE t ADD COLUMN extra INT", 0},
		{"drop", ", INDEX ix(v)", "DROP INDEX ix ON t", 0},
	} {
		t.Run(tc.name, func(t *testing.T) {
			tx, err := writer.BeginTx(t.Context(), nil)
			check(t, err)
			defer tx.Rollback()
			exec(t, tx, "CREATE TABLE t(id INT PRIMARY KEY,v INT"+tc.extra+")")
			_, err = tx.ExecContext(t.Context(), tc.ddl)
			if err != nil {
				t.Errorf("%s: %v", tc.ddl, err)
			}
			exec(t, tx, "INSERT INTO t(id,v) VALUES(1,10)")
			var v int
			check(t, tx.QueryRowContext(t.Context(), "SELECT v FROM t WHERE id=1").Scan(&v))
			if v != 10 {
				t.Fatalf("read after DDL = %d", v)
			}
			if err != nil {
				// A rejected DDL must not poison earlier statements or block commit.
				check(t, tx.Commit())
				defer exec(t, reader, "DROP TABLE t")
				check(t, reader.QueryRowContext(t.Context(), "SELECT v FROM t WHERE id=1").Scan(&v))
				if v != 10 {
					t.Fatalf("committed value = %d", v)
				}
				return
			}
			if tc.name == "add_column" {
				exec(t, tx, "INSERT INTO t(id,v,extra) VALUES(2,20,30)")
				check(t, tx.QueryRowContext(t.Context(), "SELECT extra FROM t WHERE id=2").Scan(&v))
				if v != 30 {
					t.Fatalf("extra = %d", v)
				}
			} else {
				check(t, tx.QueryRowContext(t.Context(), "SELECT COUNT(*) FROM information_schema.statistics WHERE table_schema='"+name+"' AND table_name='t' AND index_name='ix' AND column_name='v'").Scan(&v))
				if tc.name == "unique" {
					wantError(t, tx, "INSERT INTO t(id,v) VALUES(2,10)", 1062, "HY000")
				} else {
					exec(t, tx, "INSERT INTO t(id,v) VALUES(2,10)")
				}
				if v != tc.indexes {
					t.Fatalf("ix parts = %d, want %d", v, tc.indexes)
				}
			}
			check(t, tx.Rollback())
			check(t, reader.QueryRowContext(t.Context(), "SELECT COUNT(*) FROM information_schema.tables WHERE table_schema='"+name+"' AND table_name='t'").Scan(&v))
			if v != 0 {
				t.Fatalf("tables after rollback = %d", v)
			}
		})
	}
}

func check(t *testing.T, err error) {
	t.Helper()
	if err != nil {
		t.Fatal(err)
	}
}

type executor interface {
	ExecContext(context.Context, string, ...any) (sql.Result, error)
}

func exec(t *testing.T, c executor, q string) {
	t.Helper()
	if _, err := c.ExecContext(t.Context(), q); err != nil {
		t.Fatalf("%s: %v", q, err)
	}
}

func wantError(t *testing.T, tx executor, query string, code uint16, state string) {
	t.Helper()
	_, err := tx.ExecContext(t.Context(), query)
	var me *mysql.MySQLError
	if !errors.As(err, &me) || me.Number != code || string(me.SQLState[:]) != state {
		t.Fatalf("%s: expected %d %s, got %v", query, code, state, err)
	}
}
