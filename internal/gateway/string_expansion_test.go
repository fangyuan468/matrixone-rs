package gateway

import (
	"bytes"
	"context"
	"database/sql"
	"errors"
	"strings"
	"testing"

	driver "github.com/go-sql-driver/mysql"
)

func TestStringDecimalCastAndBitwiseOrdinaryPrepared(t *testing.T) {
	db, stop := startTestServer(t, t.TempDir())
	defer stop()
	execSQL(t, db, "CREATE TABLE cast_wire(id INT PRIMARY KEY,s VARCHAR(40),d DECIMAL(20,3),b VARBINARY(2))")
	execSQL(t, db, "INSERT INTO cast_wire VALUES(1,'  20.06 ',9007199254740993.125,X'00ff'),(2,NULL,NULL,NULL)")
	query := "SELECT CAST(RTRIM(s) AS DECIMAL(19,2)),CAST(d AS DECIMAL(20,2)),CAST(d AS SIGNED),b & BINARY(X'0f0f'),CAST(d AS SIGNED) | 2 FROM cast_wire ORDER BY id"
	for _, prepared := range []bool{false, true} {
		var rows *sql.Rows
		var err error
		if prepared {
			stmt, prepareErr := db.Prepare(query)
			if prepareErr != nil {
				t.Fatal(prepareErr)
			}
			defer stmt.Close()
			rows, err = stmt.Query()
		} else {
			rows, err = db.Query(query)
		}
		if err != nil {
			t.Fatal(err)
		}
		columns, err := rows.ColumnTypes()
		if err != nil || len(columns) != 5 {
			t.Fatalf("metadata: %v", err)
		}
		for i, want := range []string{"DECIMAL", "DECIMAL", "BIGINT", "VARCHAR", "BIGINT"} {
			if columns[i].DatabaseTypeName() != want {
				t.Fatalf("prepared=%v column %d: %s", prepared, i, columns[i].DatabaseTypeName())
			}
		}
		precision, scale, ok := columns[0].DecimalSize()
		if !ok || precision != 19 || scale != 2 {
			t.Fatalf("decimal metadata: %d %d %v", precision, scale, ok)
		}
		var a, b string
		var integer, bits int64
		var binary []byte
		if !rows.Next() {
			t.Fatal(rows.Err())
		}
		if err := rows.Scan(&a, &b, &integer, &binary, &bits); err != nil || a != "20.06" || b != "9007199254740993.13" || integer != 9007199254740993 || !bytes.Equal(binary, []byte{0, 15}) || bits != 9007199254740995 {
			t.Fatalf("prepared=%v: %q %q %d %x %d: %v", prepared, a, b, integer, binary, bits, err)
		}
		var nulls [5]sql.NullString
		if !rows.Next() {
			t.Fatal(rows.Err())
		}
		if err := rows.Scan(&nulls[0], &nulls[1], &nulls[2], &nulls[3], &nulls[4]); err != nil {
			t.Fatal(err)
		}
		for _, v := range nulls {
			if v.Valid {
				t.Fatalf("NULL result: %+v", nulls)
			}
		}
		if rows.Next() || rows.Err() != nil {
			t.Fatal(rows.Err())
		}
		rows.Close()
	}
	var value string
	if err := db.QueryRow("SELECT CAST(RTRIM(?) AS DECIMAL(20,3))", "9007199254740993.125 ").Scan(&value); err != nil || value != "9007199254740993.125" {
		t.Fatalf("parameter: %q %v", value, err)
	}
	execSQL(t, db, "CREATE TABLE cast_atomic(d DECIMAL(8,2))")
	if _, err := db.Exec("INSERT INTO cast_atomic VALUES(CAST(? AS DECIMAL(8,2))),(CAST(? AS DECIMAL(8,2)))", "1.235", "bad"); err == nil {
		t.Fatal("invalid decimal accepted")
	} else {
		var sqlError *driver.MySQLError
		if !errors.As(err, &sqlError) || sqlError.Number != 20301 {
			t.Fatalf("conversion error: %v", err)
		}
	}
	var count int
	if err := db.QueryRow("SELECT COUNT(*) FROM cast_atomic").Scan(&count); err != nil || count != 0 {
		t.Fatalf("partial insert: %d %v", count, err)
	}
}

func TestReplaceDependenciesWireMetadataAndColumnComments(t *testing.T) {
	db, stop := startTestServer(t, t.TempDir())
	defer stop()
	execSQL(t, db, "CREATE TABLE replace_metadata(id INT PRIMARY KEY, s VARCHAR(20) COMMENT '姓名')")
	execSQL(t, db, "INSERT INTO replace_metadata VALUES(1,'8')")
	query := "SELECT EXTRACT(MONTH FROM DATE '2024-02-29'),EXTRACT(MONTH FROM REPLACE('2024-02-29','2024','2124')),REPLACE(s,'8','9')/2,REPLACE(NULL,NULL,'')/2 FROM replace_metadata"
	for _, prepared := range []bool{false, true} {
		var rows *sql.Rows
		var err error
		if prepared {
			stmt, prepareErr := db.Prepare(query)
			if prepareErr != nil {
				t.Fatal(prepareErr)
			}
			defer stmt.Close()
			rows, err = stmt.Query()
		} else {
			rows, err = db.Query(query)
		}
		if err != nil {
			t.Fatal(err)
		}
		columns, err := rows.ColumnTypes()
		if err != nil || len(columns) != 4 {
			t.Fatalf("metadata: %v", err)
		}
		for i, want := range []string{"UNSIGNED INT", "VARCHAR", "DOUBLE", "DOUBLE"} {
			if columns[i].DatabaseTypeName() != want {
				t.Fatalf("prepared=%v column %d: %s", prepared, i, columns[i].DatabaseTypeName())
			}
		}
		var dateMonth uint32
		var textMonth string
		var quotient float64
		var null sql.NullFloat64
		if !rows.Next() {
			t.Fatal(rows.Err())
		}
		if err := rows.Scan(&dateMonth, &textMonth, &quotient, &null); err != nil || dateMonth != 2 || textMonth != "02" || quotient != 4.5 || null.Valid {
			t.Fatalf("prepared=%v values: %d %q %v %+v: %v", prepared, dateMonth, textMonth, quotient, null, err)
		}
		if rows.Next() || rows.Err() != nil {
			t.Fatal(rows.Err())
		}
		rows.Close()
	}
	var month string
	if err := db.QueryRow("SELECT EXTRACT(MONTH FROM ?)", "2024-02-29").Scan(&month); err != nil || month != "02" {
		t.Fatalf("parameter: %q %v", month, err)
	}
	var table, ddl string
	if err := db.QueryRow("SHOW CREATE TABLE replace_metadata").Scan(&table, &ddl); err != nil || !strings.Contains(ddl, "COMMENT '姓名'") {
		t.Fatalf("column comment: %q %v", ddl, err)
	}
}

func TestTypedStringAssignmentsOrdinaryPreparedAndAtomicErrors(t *testing.T) {
	db, stop := startTestServer(t, t.TempDir())
	defer stop()
	execSQL(t, db, "CREATE TABLE string_source(f FLOAT,n DECIMAL(12,3),t DATETIME(3))")
	execSQL(t, db, "INSERT INTO string_source VALUES(0.1,1.230,'2024-02-29 01:02:03.123')")
	execSQL(t, db, "CREATE TABLE string_target(a TEXT,b VARCHAR(40),c TEXT)")
	for _, prepared := range []bool{false, true} {
		query := "INSERT INTO string_target SELECT f,n,t FROM string_source"
		if prepared {
			stmt, err := db.Prepare(query)
			if err != nil {
				t.Fatal(err)
			}
			_, err = stmt.Exec()
			stmt.Close()
			if err != nil {
				t.Fatal(err)
			}
		} else {
			execSQL(t, db, query)
		}
	}
	var count int
	if err := db.QueryRow("SELECT COUNT(*) FROM string_target WHERE a='0.1' AND b='1.230' AND c='2024-02-29 01:02:03.123'").Scan(&count); err != nil || count != 2 {
		t.Fatalf("typed source strings: %d %v", count, err)
	}
	execSQL(t, db, "INSERT INTO string_target VALUES(?,?,?)", 1.25, int64(42), "literal")
	var a, b string
	if err := db.QueryRow("SELECT a,b FROM string_target WHERE c='literal'").Scan(&a, &b); err != nil || a != "1.25" || b != "42" {
		t.Fatalf("typed parameters: %q %q %v", a, b, err)
	}
	execSQL(t, db, "CREATE TABLE string_narrow(s VARCHAR(3))")
	stmt, err := db.Prepare("INSERT INTO string_narrow VALUES('ok'),(?)")
	if err != nil {
		t.Fatal(err)
	}
	defer stmt.Close()
	_, err = stmt.Exec("中文🙂x")
	var sqlError *driver.MySQLError
	if !errors.As(err, &sqlError) || sqlError.Number != 20101 || string(sqlError.SQLState[:]) != "HY000" || !strings.Contains(sqlError.Message, "Src length 11 is larger than Dest length 3") {
		t.Fatalf("insert literal error: %v", err)
	}
	if err := db.QueryRow("SELECT COUNT(*) FROM string_narrow").Scan(&count); err != nil || count != 0 {
		t.Fatalf("failed batch committed: %d %v", count, err)
	}
	execSQL(t, db, "CREATE TABLE column_bounds(id INT PRIMARY KEY,s CHAR(3))")
	execSQL(t, db, "INSERT INTO column_bounds VALUES(1,'one'),(2,'two')")
	query := "UPDATE column_bounds SET s=REPLACE(s,?,?)"
	for _, prepared := range []bool{false, true} {
		if prepared {
			update, prepareErr := db.Prepare(query)
			if prepareErr != nil {
				t.Fatal(prepareErr)
			}
			_, err = update.Exec("two", "中文🙂x")
			update.Close()
		} else {
			_, err = db.Exec(query, "two", "中文🙂x")
		}
		want := "internal error: Can't cast column from VARCHAR type to CHAR type because of one or more values in that column. Src length 11 is larger than Dest length 3"
		if !errors.As(err, &sqlError) || sqlError.Number != 20101 || string(sqlError.SQLState[:]) != "HY000" || sqlError.Message != want {
			t.Fatalf("prepared=%v column error: %v", prepared, err)
		}
		if err := db.QueryRow("SELECT COUNT(*) FROM column_bounds WHERE s='one' OR s='two'").Scan(&count); err != nil || count != 2 {
			t.Fatalf("prepared=%v failed UPDATE changed rows: %d %v", prepared, count, err)
		}
	}
}

func TestStringSearchOrdinaryAndPreparedRows(t *testing.T) {
	db, stop := startTestServer(t, t.TempDir())
	defer stop()
	query := "SELECT REPLACE(X'00ff00',X'00',X'fe'),INSTR('你Ab好','aB'),LOCATE('好','你好好',2),FIND_IN_SET('',''),EMPTY(''),STARTSWITH('Ab','a'),SUBSTRING_INDEX('a.b.c','.',-1.9),BIN(-1),DATE_FORMAT('2024-02-29','%m-%d-%Y'),ENDSWITH(NULL,'')"
	for _, prepared := range []bool{false, true} {
		var rows *sql.Rows
		var err error
		if prepared {
			stmt, prepareErr := db.Prepare(query)
			if prepareErr != nil {
				t.Fatal(prepareErr)
			}
			defer stmt.Close()
			rows, err = stmt.Query()
		} else {
			rows, err = db.Query(query)
		}
		if err != nil {
			t.Fatalf("prepared=%v: %v", prepared, err)
		}
		columns, err := rows.ColumnTypes()
		wantTypes := []string{"VARCHAR", "BIGINT", "BIGINT", "UNSIGNED BIGINT", "TINYINT", "TINYINT", "VARCHAR", "VARCHAR", "VARCHAR", "TINYINT"}
		if err != nil || len(columns) != len(wantTypes) {
			t.Fatalf("prepared=%v metadata: %v", prepared, err)
		}
		for i, column := range columns {
			if column.DatabaseTypeName() != wantTypes[i] {
				t.Fatalf("prepared=%v column %d type %s", prepared, i, column.DatabaseTypeName())
			}
		}
		var replaced []byte
		var instr, locate int64
		var find uint64
		var empty, starts bool
		var part, bits, date string
		var null sql.NullBool
		if !rows.Next() {
			t.Fatalf("prepared=%v missing row: %v", prepared, rows.Err())
		}
		if err := rows.Scan(&replaced, &instr, &locate, &find, &empty, &starts, &part, &bits, &date, &null); err != nil || !bytes.Equal(replaced, []byte{254, 255, 254}) || instr != 2 || locate != 2 || find != 1 || !empty || starts || part != "c" || bits != strings.Repeat("1", 64) || date != "02-29-2024" || null.Valid {
			t.Fatalf("prepared=%v values: %x %d %d %d %v %v %q %q %q %+v: %v", prepared, replaced, instr, locate, find, empty, starts, part, bits, date, null, err)
		}
		if rows.Next() || rows.Err() != nil {
			t.Fatal(rows.Err())
		}
		rows.Close()
	}
	var replaced, part string
	var position int64
	if err := db.QueryRow("SELECT REPLACE(?,?,'!'),LOCATE(?,?),SUBSTRING_INDEX(?,'.',?)", "你好好", "好", "B", "你aB", "a.b.c", 2).Scan(&replaced, &position, &part); err != nil || replaced != "你!!" || position != 3 || part != "a.b" {
		t.Fatalf("parameters: %q %d %q: %v", replaced, position, part, err)
	}
}

func TestStringExpansionDependenciesAndBinaryRows(t *testing.T) {
	db, stop := startTestServer(t, t.TempDir())
	defer stop()
	for _, prepared := range []bool{false, true} {
		query := "SELECT BINARY(X'00ff80'),RPAD(BINARY('a'),4,'b'),REPEAT(GROUP_CONCAT('a','b'),2),TO_DATE('2024-02-29','%Y-%m-%d'),BINARY(''),BINARY(NULL)"
		var rows *sql.Rows
		var err error
		if prepared {
			stmt, prepareErr := db.Prepare(query)
			if prepareErr != nil {
				t.Fatal(prepareErr)
			}
			defer stmt.Close()
			rows, err = stmt.Query()
		} else {
			rows, err = db.Query(query)
		}
		if err != nil {
			t.Fatalf("prepared=%v: %v", prepared, err)
		}
		var raw, empty []byte
		var nullable sql.NullString
		var padded, repeated, date string
		if !rows.Next() {
			t.Fatalf("prepared=%v: %v", prepared, rows.Err())
		}
		if err := rows.Scan(&raw, &padded, &repeated, &date, &empty, &nullable); err != nil || !bytes.Equal(raw, []byte{0, 255, 128}) || padded != "abbb" || repeated != "abab" || date != "2024-02-29" || len(empty) != 0 || nullable.Valid {
			t.Fatalf("prepared=%v: %x %q %q %q: %v", prepared, raw, padded, repeated, date, err)
		}
		if rows.Next() || rows.Err() != nil {
			t.Fatal(rows.Err())
		}
		rows.Close()
	}
}

func TestStringExpansionTextPreparedAndFailures(t *testing.T) {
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
	run("CREATE TABLE expansion_values(id INT PRIMARY KEY,s VARCHAR(32),n INT)")
	run("INSERT INTO expansion_values VALUES(1,'你好',5),(2,NULL,2)")
	for _, prepared := range []bool{false, true} {
		query := "SELECT LPAD(s,n,'再见'),RPAD(s,n,'再见'),REPEAT(s,2),SPACE(n) FROM expansion_values WHERE id="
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
		if err != nil || len(columns) != 4 {
			t.Fatalf("prepared %v metadata: %v", prepared, err)
		}
		for _, column := range columns {
			if got := column.DatabaseTypeName(); got != "VARCHAR" {
				t.Fatalf("prepared %v type: %q", prepared, got)
			}
		}
		var left, right, repeated, spaces string
		if !rows.Next() {
			t.Fatalf("prepared %v missing row: %v", prepared, rows.Err())
		}
		if err := rows.Scan(&left, &right, &repeated, &spaces); err != nil || left != "再见再你好" || right != "你好再见再" || repeated != "你好你好" || spaces != "     " {
			t.Fatalf("prepared %v values: %q %q %q %q: %v", prepared, left, right, repeated, spaces, err)
		}
		if rows.Next() || rows.Err() != nil {
			t.Fatalf("prepared %v extra row: %v", prepared, rows.Err())
		}
		rows.Close()
	}
	var padded, repeated sql.NullString
	if err := conn.QueryRowContext(ctx, "SELECT LPAD(s,n,'x'),REPEAT(s,n) FROM expansion_values WHERE id=?", 2).Scan(&padded, &repeated); err != nil || padded.Valid || repeated.Valid {
		t.Fatalf("prepared NULL: %+v %+v %v", padded, repeated, err)
	}
	var value string
	if err := conn.QueryRowContext(ctx, "SELECT RPAD(?,?,?)", "你", 3, "好").Scan(&value); err != nil || value != "你好好" {
		t.Fatalf("prepared arguments: %q %v", value, err)
	}
	run("CREATE TABLE expansion_sink(id INT PRIMARY KEY,s VARCHAR(32))")
	run("CREATE TABLE expansion_decimal(id INT PRIMARY KEY,n DECIMAL(38,2))")
	run("INSERT INTO expansion_decimal VALUES(1,2.50)")
	if err := conn.QueryRowContext(ctx, "SELECT REPEAT(n,n)+'!' FROM expansion_decimal WHERE id=?", 1).Scan(&value); err != nil || value != "2.502.502.50!" {
		t.Fatalf("prepared decimal column: %q %v", value, err)
	}
	var literalCount, doubleCount int
	if err := conn.QueryRowContext(ctx, "SELECT LENGTH(SPACE(2.5)),LENGTH(SPACE(?))", 2.5).Scan(&literalCount, &doubleCount); err != nil || literalCount != 2 || doubleCount != 3 {
		t.Fatalf("decimal literal/DOUBLE parameter counts: %d %d %v", literalCount, doubleCount, err)
	}
	if _, err := conn.ExecContext(ctx, "INSERT INTO expansion_sink VALUES(1,REPEAT('x',2)),(2,SPACE(8001))"); err == nil {
		t.Fatal("invalid SPACE was accepted")
	}
	var count int
	if err := conn.QueryRowContext(ctx, "SELECT COUNT(*) FROM expansion_sink").Scan(&count); err != nil || count != 0 {
		t.Fatalf("failed statement changed rows: %d %v", count, err)
	}
	for _, query := range []string{
		"SELECT " + strings.Repeat("'x'+", 128) + "'x'",
		"SET @expansion=LPAD()",
		"SET @expansion=RPAD('a',2)",
		"SET @expansion=SPACE(-2.5)",
		"SELECT 1 LIMIT REPEAT()",
		"CREATE VIEW expansion_view AS SELECT RPAD(s,4) FROM expansion_values",
		"CREATE VIEW expansion_view AS SELECT missing_col+'!' AS s FROM expansion_values",
	} {
		if _, err := conn.ExecContext(ctx, query); err == nil {
			t.Fatalf("accepted unsupported expression: %s", query)
		}
	}
	if err := conn.QueryRowContext(ctx, "SELECT 1").Scan(&count); err != nil || count != 1 {
		t.Fatalf("server failed after rejected expressions: %d %v", count, err)
	}
	// Persistent views use the SELECT binder. Check both original
	// definitions individually, including the NULL from the second row.
	for _, tc := range []struct{ query, want string }{
		{"CREATE VIEW expansion_view AS SELECT RPAD(s,4,'x') FROM expansion_values", "你好xx"},
		{"CREATE VIEW expansion_view AS SELECT s+'!' AS s FROM expansion_values", "你好!"},
	} {
		run(tc.query)
		rows, err := conn.QueryContext(ctx, "SELECT * FROM expansion_view")
		if err != nil {
			t.Fatal(err)
		}
		seen, nulls := 0, 0
		for rows.Next() {
			var result sql.NullString
			if err := rows.Scan(&result); err != nil {
				t.Fatal(err)
			}
			switch {
			case !result.Valid:
				nulls++
			case result.String == tc.want:
				seen++
			default:
				t.Fatalf("%s: unexpected result %q", tc.query, result.String)
			}
		}
		if err := rows.Err(); err != nil || seen != 1 || nulls != 1 {
			t.Fatalf("%s: expected one %q and one NULL, got %d and %d (%v)", tc.query, tc.want, seen, nulls, err)
		}
		rows.Close()
		run("DROP VIEW expansion_view")
	}
}

func TestStringScalarSubqueriesOrdinaryPreparedAndCardinality(t *testing.T) {
	db, stop := startTestServer(t, t.TempDir())
	defer stop()
	for _, query := range []string{
		"CREATE TABLE scalar_strings(id INT PRIMARY KEY,s VARCHAR(20),b VARBINARY(4),d DECIMAL(9,3))",
		"INSERT INTO scalar_strings VALUES(1,'你A.b',X'00ff',1.230),(2,NULL,NULL,NULL)",
	} {
		if _, err := db.Exec(query); err != nil {
			t.Fatal(err)
		}
	}
	query := "SELECT REPLACE((SELECT s FROM scalar_strings WHERE id=1),'A','a'),ISNULL((SELECT s FROM scalar_strings WHERE id=2)),(SELECT b FROM scalar_strings WHERE id=1),(SELECT d FROM scalar_strings WHERE id=1),(SELECT id FROM scalar_strings WHERE id=9)"
	for _, prepared := range []bool{false, true} {
		var rows *sql.Rows
		var err error
		if prepared {
			stmt, prepareErr := db.Prepare(query)
			if prepareErr != nil {
				t.Fatal(prepareErr)
			}
			defer stmt.Close()
			rows, err = stmt.Query()
		} else {
			rows, err = db.Query(query)
		}
		if err != nil {
			t.Fatal(err)
		}
		columns, err := rows.ColumnTypes()
		want := []string{"VARCHAR", "TINYINT", "VARCHAR", "DECIMAL", "INT"}
		if err != nil || len(columns) != len(want) {
			t.Fatalf("metadata: %v", err)
		}
		for i, c := range columns {
			if c.DatabaseTypeName() != want[i] {
				t.Fatalf("prepared=%v, column %d: %s", prepared, i, c.DatabaseTypeName())
			}
		}
		var value, decimal string
		var isnull bool
		var binary []byte
		var empty sql.NullInt64
		if !rows.Next() {
			t.Fatal(rows.Err())
		}
		if err := rows.Scan(&value, &isnull, &binary, &decimal, &empty); err != nil || value != "你a.b" || !isnull || !bytes.Equal(binary, []byte{0, 255}) || decimal != "1.230" || empty.Valid {
			t.Fatalf("prepared=%v: %q %v %x %q %+v %v", prepared, value, isnull, binary, decimal, empty, err)
		}
		if rows.Next() || rows.Err() != nil {
			t.Fatal(rows.Err())
		}
		rows.Close()
	}
	var value string
	if err := db.QueryRow("SELECT SUBSTRING_INDEX((SELECT s FROM scalar_strings WHERE id=?),'.',1)", 1).Scan(&value); err != nil || value != "你A" {
		t.Fatalf("parameter: %q %v", value, err)
	}
	stmt, err := db.Prepare("SELECT (SELECT s FROM scalar_strings)")
	if err != nil {
		t.Fatalf("prepare executed scalar subquery: %v", err)
	}
	defer stmt.Close()
	var ambiguous string
	if err := stmt.QueryRow().Scan(&ambiguous); err == nil || !strings.Contains(err.Error(), "scalar subquery returns more than 1 row") {
		t.Fatalf("cardinality: %v", err)
	}
}

func TestStringExactLeavesPrepared(t *testing.T) {
	db, stop := startTestServer(t, t.TempDir())
	defer stop()
	db.SetMaxOpenConns(1)
	execSQL(t, db, "CREATE TEMPORARY TABLE leaves(id INT PRIMARY KEY, s VARCHAR(20), n INT, needle TEXT, u BIGINT UNSIGNED)")
	execSQL(t, db, "INSERT INTO leaves VALUES(1,'猫',2,'er',2),(2,NULL,-1,NULL,18446744073709551615)")

	const projection = "SELECT REPEAT(s,2) AS a, REPEAT('猫',n) AS b, INSTR('qwer',needle) AS p FROM leaves WHERE id=1"
	const guarded = "SELECT REPEAT(NULL,u) AS v FROM leaves WHERE id=?"
	check := func(rows *sql.Rows, err error) {
		t.Helper()
		if err != nil {
			t.Fatal(err)
		}
		defer rows.Close()
		types, err := rows.ColumnTypes()
		if err != nil || len(types) != 3 {
			t.Fatalf("metadata: %v, %v", types, err)
		}
		for i, want := range []string{"VARCHAR", "VARCHAR", "BIGINT"} {
			if got := types[i].DatabaseTypeName(); got != want {
				t.Fatalf("column %d: got %s, want %s", i, got, want)
			}
		}
		var a, b string
		var p int64
		if !rows.Next() {
			t.Fatalf("missing row: %v", rows.Err())
		}
		if err := rows.Scan(&a, &b, &p); err != nil || a != "猫猫" || b != a || p != 3 {
			t.Fatalf("values: %q, %q, %d, %v", a, b, p, err)
		}
		if rows.Next() || rows.Err() != nil {
			t.Fatalf("trailing rows: %v", rows.Err())
		}
	}
	check(db.Query(projection))
	execSQL(t, db, "PREPARE leaf FROM '"+strings.ReplaceAll(projection, "'", "''")+"'")
	check(db.Query("EXECUTE leaf"))
	execSQL(t, db, "DEALLOCATE PREPARE leaf")

	stmt, err := db.Prepare(projection)
	if err != nil {
		t.Fatal(err)
	}
	defer stmt.Close()
	check(stmt.Query())

	guard, err := db.Prepare(guarded)
	if err != nil {
		t.Fatal(err)
	}
	defer guard.Close()
	var value sql.NullString
	var wire *driver.MySQLError
	if err := guard.QueryRow(2).Scan(&value); !errors.As(err, &wire) || wire.Number != 1690 || string(wire.SQLState[:]) != "22001" {
		t.Fatalf("execute overflow: %v", err)
	}
	if err := guard.QueryRow(1).Scan(&value); err != nil || value.Valid {
		t.Fatalf("reuse after overflow: %+v, %v", value, err)
	}
}
