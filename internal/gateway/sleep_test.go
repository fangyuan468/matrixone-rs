package gateway

import (
	"errors"
	"testing"
	"time"

	"github.com/fangyuan468/matrixone-rs/internal/kernel"
	"github.com/go-mysql-org/go-mysql/client"
	"github.com/go-mysql-org/go-mysql/mysql"
)

func TestSleepEvaluatesOnlyReturnedRows(t *testing.T) {
	engine, err := kernel.OpenService(t.TempDir(), "REPEATABLE-READ", false)
	if err != nil {
		t.Fatal(err)
	}
	c, err := client.Connect(startFixtureGateway(t, engine), "fixture", "fixture-only", "default")
	if err != nil {
		t.Fatal(err)
	}
	defer c.Close()
	query := func(sql string) *mysql.Result {
		t.Helper()
		if err := c.SetDeadline(time.Now().Add(6 * time.Second)); err != nil {
			t.Fatal(err)
		}
		result, err := c.Execute(sql)
		if err != nil {
			t.Fatalf("%s: %v", sql, err)
		}
		return result
	}
	verify := func(result *mysql.Result, rows, col int) {
		t.Helper()
		defer result.Close()
		if len(result.Values) != rows || result.Fields[col].Type != mysql.MYSQL_TYPE_TINY || result.Fields[col].Flag&mysql.UNSIGNED_FLAG == 0 {
			t.Fatalf("SLEEP fields %+v, rows %v", result.Fields[col], result.Values)
		}
		for i := 0; i < rows; i++ {
			if v, err := result.GetUint(i, col); err != nil || v != 0 {
				t.Fatalf("SLEEP row %d: %d, %v", i, v, err)
			}
		}
	}
	verify(query("SELECT sleep(0)"), 1, 0)
	for _, tc := range []struct{ sql, message string }{
		{"SELECT sleep()", "invalid argument function sleep, bad value []"},
		{"SELECT sleep(0,0)", "invalid argument function sleep, bad value [BIGINT BIGINT]"},
		{"SELECT sleep(NULL)", "invalid argument sleep, bad value input contains null"},
		{"SELECT sleep(-0.01)", "invalid argument sleep, bad value input contains negative"},
		{"SELECT sleep('0.01')", "invalid argument cast to uint64, bad value 0.01"},
	} {
		var e *mysql.MyError
		if _, err := c.Execute(tc.sql); !errors.As(err, &e) || e.Code != 20203 || e.Message != tc.message {
			t.Fatalf("%s: %v", tc.sql, err)
		}
	}
	query("CREATE TABLE sleep_rows(id INT PRIMARY KEY, seconds DOUBLE)").Close()
	verify(query("SELECT sleep(10) FROM sleep_rows"), 0, 0)
	verify(query("SELECT sleep(10) FROM sleep_rows WHERE id = sleep(10)"), 0, 0)
	nested := query("SELECT CAST(sleep(10) AS UNSIGNED) FROM sleep_rows")
	if len(nested.Values) != 0 {
		t.Fatalf("empty projection returned %v", nested.Values)
	}
	nested.Close()
	delayStart := time.Now()
	verify(query("SELECT sleep(3.1)"), 1, 0)
	if took := time.Since(delayStart); took < 3*time.Second {
		t.Fatalf("SLEEP(3.1) took %v", took)
	}
	query("INSERT INTO sleep_rows VALUES(1,0.05),(2,0.05),(3,0.05)").Close()
	start := time.Now()
	verify(query("SELECT id,sleep(0.05) FROM sleep_rows ORDER BY id"), 3, 1)
	if took := time.Since(start); took < 140*time.Millisecond {
		t.Fatalf("three delays took %v", took)
	}
	verify(query("SELECT id,sleep(seconds) FROM sleep_rows WHERE id=1"), 1, 1)
	verify(query("SELECT sleep(0) FROM sleep_rows a JOIN sleep_rows b ON a.id=b.id WHERE a.id=1"), 1, 0)
	stmt, err := c.Prepare("SELECT sleep(?)")
	if err != nil {
		t.Fatal(err)
	}
	defer stmt.Close()
	result, err := stmt.Execute(uint64(0))
	if err != nil {
		t.Fatal(err)
	}
	verify(result, 1, 0)
	if _, err = c.Execute("CREATE VIEW sleep_legacy AS SELECT id, sleep(seconds) AS delay FROM sleep_rows"); err == nil {
		t.Fatal("accepted a persisted view with newly supported expression")
	}
	query("SELECT id FROM sleep_rows WHERE id=1").Close()
}
