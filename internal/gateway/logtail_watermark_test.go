package gateway

import (
	"context"
	"database/sql"
	"errors"
	"math"
	"strconv"
	"strings"
	"testing"

	"github.com/go-mysql-org/go-mysql/mysql"
	driver "github.com/go-sql-driver/mysql"
)

func TestLogtailWatermarkOverMySQL(t *testing.T) {
	const query = "SELECT mo_logtail_applied_time()"
	ctx := context.Background()
	path := t.TempDir()
	db, stop := startTestServer(t, path)
	check := func(t *testing.T, rows *sql.Rows, err error) uint64 {
		t.Helper()
		if err != nil {
			t.Fatal(err)
		}
		defer rows.Close()
		meta, err := rows.ColumnTypes()
		if err != nil || len(meta) != 1 || meta[0].Name() != "mo_logtail_applied_time()" ||
			meta[0].DatabaseTypeName() != "VARCHAR" {
			t.Fatalf("水位字段定义 %v，错误 %v", meta, err)
		}
		var value string
		if !rows.Next() {
			t.Fatalf("缺少水位结果 %v", rows.Err())
		}
		if err = rows.Scan(&value); err != nil {
			t.Fatal(err)
		}
		if rows.Next() || rows.Err() != nil {
			t.Fatalf("水位结果行数异常 %v", rows.Err())
		}
		physical, logical, found := strings.Cut(value, "-")
		position, err := strconv.ParseUint(physical, 10, 63)
		if !found || logical != "0" || err != nil || position == 0 {
			t.Fatalf("非法水位 %q，错误 %v", value, err)
		}
		return position
	}
	checkErr := func(t *testing.T, err error) {
		t.Helper()
		var wire *driver.MySQLError
		if !errors.As(err, &wire) || wire.Number != 1064 || string(wire.SQLState[:]) != "42000" {
			t.Fatalf("非法参数的错误 %v", err)
		}
	}
	var last uint64
	t.Run("三入口及提交前后", func(t *testing.T) {
		reader, err := db.Conn(ctx)
		if err != nil {
			t.Fatal(err)
		}
		defer reader.Close()
		text := func() uint64 {
			rows, err := reader.QueryContext(ctx, query)
			return check(t, rows, err)
		}
		empty := text()
		_, err = reader.ExecContext(ctx, "PREPARE watermark FROM '"+query+"'")
		if err != nil {
			t.Fatal(err)
		}
		stmt, err := reader.PrepareContext(ctx, query)
		if err != nil {
			t.Fatal(err)
		}
		defer stmt.Close()
		prepared := func(want uint64) {
			t.Helper()
			rows, err := reader.QueryContext(ctx, "EXECUTE watermark")
			if got := check(t, rows, err); got != want {
				t.Fatalf("SQL EXECUTE 水位 %d，预期 %d", got, want)
			}
			rows, err = stmt.QueryContext(ctx)
			if got := check(t, rows, err); got != want {
				t.Fatalf("二进制执行水位 %d，预期 %d", got, want)
			}
		}
		prepared(empty)
		execSQL(t, db, "CREATE TABLE watermark_rows(id INT PRIMARY KEY)")
		execSQL(t, db, "INSERT INTO watermark_rows VALUES (1)")
		last = text()
		if last <= empty {
			t.Fatalf("建表写入后水位 %d，空库 %d", last, empty)
		}
		writer, err := db.BeginTx(ctx, nil)
		if err != nil {
			t.Fatal(err)
		}
		defer writer.Rollback()
		execSQL(t, writer, "INSERT INTO watermark_rows VALUES (2)")
		prepared(last)
		var n int
		if err := reader.QueryRowContext(ctx, "SELECT COUNT(*) FROM watermark_rows").Scan(&n); err != nil || n != 1 {
			t.Fatalf("提交前行数 %d，错误 %v", n, err)
		}
		if err := writer.Commit(); err != nil {
			t.Fatal(err)
		}
		after := text()
		if after <= last {
			t.Fatalf("提交后水位 %d，提交前 %d", after, last)
		}
		prepared(after)
		if err := reader.QueryRowContext(ctx, "SELECT COUNT(*) FROM watermark_rows").Scan(&n); err != nil || n != 2 {
			t.Fatalf("提交后行数 %d，错误 %v", n, err)
		}
		readOnly, err := reader.BeginTx(ctx, &sql.TxOptions{ReadOnly: true, Isolation: sql.LevelRepeatableRead})
		if err != nil {
			t.Fatal(err)
		}
		defer readOnly.Rollback()
		if err := readOnly.QueryRow(query).Scan(new(string)); err != nil {
			t.Fatal(err)
		}
		if err := readOnly.QueryRow("SELECT COUNT(*) FROM watermark_rows").Scan(&n); err != nil || n != 2 {
			t.Fatalf("RR 初始行数 %d，错误 %v", n, err)
		}
		execSQL(t, db, "INSERT INTO watermark_rows VALUES (3)")
		rows, err := readOnly.Query(query)
		last = check(t, rows, err)
		if last <= after {
			t.Fatalf("RR 中采样的发布水位 %d，预期超过 %d", last, after)
		}
		if err := readOnly.QueryRow("SELECT COUNT(*) FROM watermark_rows").Scan(&n); err != nil || n != 2 {
			t.Fatalf("RR 旧快照行数 %d，错误 %v", n, err)
		}
		if err := readOnly.Rollback(); err != nil {
			t.Fatal(err)
		}
		writer, err = db.BeginTx(ctx, nil)
		if err != nil {
			t.Fatal(err)
		}
		defer writer.Rollback()
		execSQL(t, writer, "INSERT INTO watermark_rows VALUES (4)")
		if err := writer.Rollback(); err != nil {
			t.Fatal(err)
		}
		prepared(last)
		if err := reader.QueryRowContext(ctx, "SELECT COUNT(*) FROM watermark_rows").Scan(&n); err != nil || n != 3 {
			t.Fatalf("回滚后行数 %d，错误 %v", n, err)
		}
		execSQL(t, db, "CREATE DATABASE watermark_catalog")
		if catalog := text(); catalog <= last {
			t.Fatalf("目录提交后水位 %d，预期超过 %d", catalog, last)
		} else {
			last = catalog
		}
		_, err = reader.ExecContext(ctx, "DEALLOCATE PREPARE watermark")
		if err != nil {
			t.Fatal(err)
		}
	})
	t.Run("参数在绑定期拒绝", func(t *testing.T) {
		_, err := db.Exec("SELECT mo_logtail_applied_time(NULL)")
		checkErr(t, err)
		_, err = db.Exec("PREPARE bad_watermark FROM 'SELECT mo_logtail_applied_time(?)'")
		checkErr(t, err)
		stmt, err := db.Prepare("SELECT mo_logtail_applied_time(?)")
		if stmt != nil {
			stmt.Close()
		}
		checkErr(t, err)
	})
	stop()
	if t.Failed() {
		return
	}
	db, stop = startTestServer(t, path)
	defer stop()
	rows, err := db.Query(query)
	if reopened := check(t, rows, err); reopened < last {
		t.Fatalf("重开水位 %d 回退，关闭前 %d", reopened, last)
	}
}

func TestLogtailWatermarkTenantProtocolMetadata(t *testing.T) {
	addr := longDataServer(t)
	sys := joinClient(t, addr, "fixture", "fixture-only", "default")
	joinExec(t, sys, "CREATE ACCOUNT watermark_tenant ADMIN_NAME 'admin' IDENTIFIED BY 'synthetic-watermark'")
	tenant := joinClient(t, addr, "watermark_tenant:admin", "synthetic-watermark", "default")
	const query = "SELECT mo_logtail_applied_time() AS progress"
	checkFields := func(fields []*mysql.Field) {
		t.Helper()
		if len(fields) != 1 {
			t.Fatalf("字段数量 %d", len(fields))
		}
		f := fields[0]
		// 表达式 VARCHAR 沿用网关的无声明宽度字段。
		if string(f.Name) != "progress" || f.Type != mysql.MYSQL_TYPE_VAR_STRING ||
			f.ColumnLength != math.MaxUint32 || f.Charset != 33 || f.Flag != 0 || f.Decimal != 0 {
			t.Fatalf("水位字段 %+v", f)
		}
	}
	check := func(r *mysql.Result, err error) string {
		t.Helper()
		if err != nil {
			t.Fatal(err)
		}
		defer r.Close()
		checkFields(r.Fields)
		if r.RowNumber() != 1 {
			t.Fatalf("结果行数 %d", r.RowNumber())
		}
		value, err := r.GetString(0, 0)
		if err != nil || value == "" {
			t.Fatalf("水位值 %q，错误 %v", value, err)
		}
		return value
	}
	systemPosition := check(sys.Execute(query))
	joinExec(t, tenant, "START TRANSACTION READ ONLY")
	defer joinExec(t, tenant, "ROLLBACK")
	tenantPosition := check(tenant.Execute(query))
	joinExec(t, tenant, "PREPARE wm FROM '"+query+"'")
	defer joinExec(t, tenant, "DEALLOCATE PREPARE wm")
	sqlPosition := check(tenant.Execute("EXECUTE wm"))
	stmt, err := tenant.Prepare(query)
	if err != nil {
		t.Fatal(err)
	}
	defer stmt.Close()
	fields, err := stmt.GetColumnFields()
	if err != nil {
		t.Fatal(err)
	}
	checkFields(fields)
	binaryPosition := check(stmt.Execute())
	if systemPosition != tenantPosition || tenantPosition != sqlPosition || sqlPosition != binaryPosition {
		t.Fatalf("系统、租户直查、SQL 执行、二进制执行水位分别为 %q %q %q %q",
			systemPosition, tenantPosition, sqlPosition, binaryPosition)
	}
}

func TestLogtailWatermarkSessionAssignment(t *testing.T) {
	addr := longDataServer(t)
	reader := joinClient(t, addr, "fixture", "fixture-only", "default")
	writer := joinClient(t, addr, "fixture", "fixture-only", "default")
	read := func(result *mysql.Result, err error) string {
		t.Helper()
		if err != nil {
			t.Fatal(err)
		}
		defer result.Close()
		value, err := result.GetString(0, 0)
		if err != nil || result.RowNumber() != 1 || result.ColumnNumber() != 1 {
			t.Fatalf("会话变量回读异常 %q，错误 %v", value, err)
		}
		return strings.Clone(value)
	}
	const query = "SELECT @sample AS position"
	const assign = "SET @sample=mo_logtail_applied_time()"
	joinExec(t, writer, "CREATE TABLE sample_commit(id INT PRIMARY KEY)")
	old := read(reader.Execute("SELECT mo_logtail_applied_time()"))
	joinExec(t, reader, assign)
	joinExec(t, reader, "PREPARE saved_sample FROM '"+query+"'")
	defer joinExec(t, reader, "DEALLOCATE PREPARE saved_sample")
	prepared, err := reader.Prepare(query)
	if err != nil {
		t.Fatal(err)
	}
	defer prepared.Close()
	check := func(want string) {
		t.Helper()
		got := []string{read(reader.Execute(query)), read(reader.Execute("EXECUTE saved_sample")), read(prepared.Execute())}
		for _, value := range got {
			if value != want {
				t.Fatalf("三入口回读 %v，预期 %q", got, want)
			}
		}
	}
	check(old)
	joinExec(t, writer, "INSERT INTO sample_commit VALUES (1)")
	latest := read(reader.Execute("SELECT mo_logtail_applied_time()"))
	oldSeq, oldErr := strconv.ParseUint(strings.TrimSuffix(old, "-0"), 10, 63)
	newSeq, newErr := strconv.ParseUint(strings.TrimSuffix(latest, "-0"), 10, 63)
	if oldErr != nil || newErr != nil || oldSeq == 0 || newSeq <= oldSeq {
		t.Fatalf("提交前后水位 %q → %q", old, latest)
	}
	check(old)
	joinExec(t, reader, "SET @sample=(SELECT mo_logtail_applied_time())")
	check(latest)
	requireError := func(err error, code uint16, state string) {
		t.Helper()
		var wire *mysql.MyError
		if !errors.As(err, &wire) || wire.Code != code || wire.State != state {
			t.Fatalf("预期 %d/%s，实际 %v", code, state, err)
		}
	}
	_, err = reader.Execute("SET @sample='staged', @bad=mo_logtail_applied_time(2)")
	requireError(err, 1064, "42000")
	_, err = reader.Execute("PREPARE unsupported_set FROM '" + assign + "'")
	requireError(err, 1235, "0A000")
	_, err = reader.Prepare(assign)
	requireError(err, 1235, "0A000")
	check(latest)
}
