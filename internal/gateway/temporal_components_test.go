package gateway

import (
	"context"
	"database/sql"
	"testing"
)

func TestTemporalComponentsTextAndPrepared(t *testing.T) {
	db, stop := startTestServer(t, t.TempDir())
	defer stop()
	ctx := context.Background()
	conn, err := db.Conn(ctx)
	if err != nil {
		t.Fatal(err)
	}
	defer conn.Close()
	run := func(query string) {
		t.Helper()
		if _, err := conn.ExecContext(ctx, query); err != nil {
			t.Fatalf("%s: %v", query, err)
		}
	}
	run("SET time_zone='+00:00'")
	run("CREATE TABLE temporal_values(id INT PRIMARY KEY, ts TIMESTAMP(6), tm TIME(6))")
	run("INSERT INTO temporal_values VALUES(1,'2024-02-29 23:59:58.123456','-26:05:06.123456'),(2,NULL,NULL)")
	run("SET time_zone='+08:00'")

	query := "SELECT YEAR(ts),MONTH(ts),DAYOFYEAR(ts),HOUR(ts),MICROSECOND(ts),HOUR(tm),MICROSECOND(tm) FROM temporal_values WHERE id="
	for _, prepared := range []bool{false, true} {
		var rows *sql.Rows
		if prepared {
			rows, err = conn.QueryContext(ctx, query+"?", 1)
		} else {
			rows, err = conn.QueryContext(ctx, query+"1")
		}
		if err != nil {
			t.Fatalf("prepared %v: %v", prepared, err)
		}
		columns, err := rows.ColumnTypes()
		if err != nil || len(columns) != 7 {
			t.Fatalf("prepared %v metadata: %v", prepared, err)
		}
		for i, want := range []string{"BIGINT", "UNSIGNED TINYINT", "UNSIGNED SMALLINT", "UNSIGNED TINYINT", "BIGINT", "UNSIGNED TINYINT", "BIGINT"} {
			if got := columns[i].DatabaseTypeName(); got != want {
				t.Fatalf("prepared %v column %d: got %q, want %q", prepared, i, got, want)
			}
		}
		var year, month, day, hour, micros, timeHour, timeMicros int64
		if !rows.Next() {
			t.Fatalf("prepared %v missing row: %v", prepared, rows.Err())
		}
		if err := rows.Scan(&year, &month, &day, &hour, &micros, &timeHour, &timeMicros); err != nil ||
			year != 2024 || month != 3 || day != 61 || hour != 7 || micros != 123456 || timeHour != 2 || timeMicros != -123456 {
			t.Fatalf("prepared %v values: %d %d %d %d %d %d %d: %v", prepared, year, month, day, hour, micros, timeHour, timeMicros, err)
		}
		if rows.Next() || rows.Err() != nil {
			t.Fatalf("prepared %v extra row: %v", prepared, rows.Err())
		}
		rows.Close()
	}

	stmt, err := conn.PrepareContext(ctx, "SELECT MONTH(ts),HOUR(ts),MICROSECOND(tm) FROM temporal_values WHERE id=?")
	if err != nil {
		t.Fatal(err)
	}
	defer stmt.Close()
	run("SET time_zone='-05:00'")
	var month, hour, micros int64
	if err := stmt.QueryRowContext(ctx, 1).Scan(&month, &hour, &micros); err != nil || month != 2 || hour != 18 || micros != -123456 {
		t.Fatalf("prepared session zone: %d %d %d %v", month, hour, micros, err)
	}
	var nullMonth, nullHour, nullMicros sql.NullInt64
	if err := stmt.QueryRowContext(ctx, 2).Scan(&nullMonth, &nullHour, &nullMicros); err != nil || nullMonth.Valid || nullHour.Valid || nullMicros.Valid {
		t.Fatalf("prepared NULL: %+v %+v %+v %v", nullMonth, nullHour, nullMicros, err)
	}
	if err := conn.QueryRowContext(ctx, "SELECT YEAR(?),HOUR(?),MICROSECOND('')", "2024-02-29", "2024-02-29 12:34:56").Scan(&month, &hour, &nullMicros); err != nil || month != 2024 || hour != 12 || nullMicros.Valid {
		t.Fatalf("prepared arguments and empty input: %d %d %+v %v", month, hour, nullMicros, err)
	}

	run("CREATE TABLE temporal_sink(id INT PRIMARY KEY, value INT)")
	if _, err := conn.ExecContext(ctx, "INSERT INTO temporal_sink VALUES(1,YEAR('2024-01-01')),(2,YEAR('bad'))"); err == nil {
		t.Fatal("invalid YEAR was accepted")
	}
	var count int
	if err := conn.QueryRowContext(ctx, "SELECT COUNT(*) FROM temporal_sink").Scan(&count); err != nil || count != 0 {
		t.Fatalf("failed statement changed rows: %d %v", count, err)
	}
	if _, err := conn.ExecContext(ctx, "CREATE VIEW temporal_view AS SELECT YEAR(ts) AS y FROM temporal_values"); err == nil {
		t.Fatal("persisted an unsupported view")
	}
	run("SET @temporal_value=8")
	run("PREPARE temporal_check FROM 'SELECT ?'")
	for _, query := range []string{
		"SET @temporal_value=YEAR()",
		"SET @temporal_value=YEAR('2024-01-01','2024-01-02')",
		"SET @temporal_value=DAYOFYEAR(20240229)",
		"SELECT 1 LIMIT YEAR()",
	} {
		if _, err := conn.ExecContext(ctx, query); err == nil {
			t.Fatalf("accepted invalid expression: %s", query)
		}
	}
	var value int
	if err := conn.QueryRowContext(ctx, "EXECUTE temporal_check USING @temporal_value").Scan(&value); err != nil || value != 8 {
		t.Fatalf("invalid expression changed session or stopped server: %d %v", value, err)
	}
}
