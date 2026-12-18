package gateway

import (
	"bytes"
	"database/sql"
	"errors"
	"strings"
	"testing"

	"github.com/go-mysql-org/go-mysql/client"
	"github.com/go-mysql-org/go-mysql/mysql"
)

func TestConditionalExpressionsTextAndPrepared(t *testing.T) {
	db, stop := startTestServer(t, t.TempDir())
	defer stop()
	execSQL(t, db, "CREATE TABLE conditional_values(id INT PRIMARY KEY,i INT,s VARCHAR(10))")
	execSQL(t, db, "INSERT INTO conditional_values VALUES(1,1,NULL),(2,NULL,'two')")
	for _, prepared := range []bool{false, true} {
		query := "SELECT CASE WHEN i=1 THEN 'one' ELSE s END AS x,COALESCE(i,0) AS n,NULLIF(i,1) AS z FROM conditional_values WHERE id="
		var rows *sql.Rows
		var err error
		if prepared {
			rows, err = db.Query(query+"?", 1)
		} else {
			rows, err = db.Query(query + "1")
		}
		if err != nil {
			t.Fatal(err)
		}
		columns, err := rows.ColumnTypes()
		if err != nil || len(columns) != 3 || columns[0].DatabaseTypeName() != "VARCHAR" ||
			columns[1].DatabaseTypeName() != "BIGINT" || columns[2].DatabaseTypeName() != "INT" {
			t.Fatalf("prepared %v metadata: %+v %v", prepared, columns, err)
		}
		var value string
		var number int64
		var null sql.NullInt64
		if !rows.Next() || rows.Scan(&value, &number, &null) != nil || value != "one" || number != 1 || null.Valid || rows.Next() || rows.Err() != nil {
			t.Fatalf("prepared %v: %q %d %+v %v", prepared, value, number, null, rows.Err())
		}
		rows.Close()
	}
	statement, err := db.Prepare("SELECT IF(?, 'yes', 'no') AS x")
	if err != nil {
		t.Fatal(err)
	}
	defer statement.Close()
	for _, tc := range []struct {
		parameter any
		want      string
	}{{1, "yes"}, {nil, "no"}} {
		var value string
		if err := statement.QueryRow(tc.parameter).Scan(&value); err != nil || value != tc.want {
			t.Fatalf("IF(%v): %q, %v", tc.parameter, value, err)
		}
	}
}

func TestConditionalDecimal256ResultsCrossNativeWire(t *testing.T) {
	db, stop := startTestServer(t, t.TempDir())
	defer stop()
	query := "SELECT COALESCE(CAST(1 AS DECIMAL(38,0)),CAST(0.5 AS DECIMAL(30,30)))," +
		"COALESCE(CAST(1 AS DECIMAL(38,0)),CAST(0.5 AS DECIMAL(38,38)))"
	for _, prepared := range []bool{false, true} {
		var rows *sql.Rows
		var err error
		if prepared {
			var statement *sql.Stmt
			statement, err = db.Prepare(query)
			if err == nil {
				rows, err = statement.Query()
			}
			if statement != nil {
				defer statement.Close()
			}
		} else {
			rows, err = db.Query(query)
		}
		if err != nil {
			t.Fatalf("prepared=%v: %v", prepared, err)
		}
		columns, err := rows.ColumnTypes()
		if err != nil || len(columns) != 2 {
			t.Fatalf("prepared=%v metadata: %v", prepared, err)
		}
		for i, wantPrecision := range []int64{68, 76} {
			precision, scale, ok := columns[i].DecimalSize()
			if !ok || precision != wantPrecision || scale != 30+int64(i)*8 {
				t.Fatalf("prepared=%v column=%d precision=%d scale=%d ok=%v", prepared, i, precision, scale, ok)
			}
		}
		var decimal256, maximum string
		if !rows.Next() || rows.Scan(&decimal256, &maximum) != nil ||
			decimal256 != "1.000000000000000000000000000000" ||
			maximum != "1.00000000000000000000000000000000000000" || rows.Next() || rows.Err() != nil {
			t.Fatalf("prepared=%v values=%q %q: %v", prepared, decimal256, maximum, rows.Err())
		}
		rows.Close()
	}
}

func TestFulltextScoresOverMySQL(t *testing.T) {
	c, err := client.Connect(longDataServer(t), "fixture", "fixture-only", "default")
	if err != nil {
		t.Fatal(err)
	}
	defer c.Close()

	execute := func(query string) *mysql.Result {
		t.Helper()
		result, err := c.Execute(query)
		if err != nil {
			t.Fatalf("%s: %v", query, err)
		}
		t.Cleanup(result.Close)
		return result
	}
	checkEntries := func(query string, checkFields func([]*mysql.Field), checkRows func(*mysql.Result)) {
		t.Helper()
		direct := execute(query)
		checkFields(direct.Fields)
		checkRows(direct)

		execute("PREPARE fulltext_stmt FROM '" + strings.ReplaceAll(query, "'", "''") + "'")
		sqlPrepared := execute("EXECUTE fulltext_stmt")
		checkFields(sqlPrepared.Fields)
		checkRows(sqlPrepared)
		execute("DEALLOCATE PREPARE fulltext_stmt")

		stmt, err := c.Prepare(query)
		if err != nil {
			t.Fatalf("binary prepare %s: %v", query, err)
		}
		defer stmt.Close()
		fields, err := stmt.GetColumnFields()
		if err != nil {
			t.Fatal(err)
		}
		checkFields(fields)
		binary, err := stmt.Execute()
		if err != nil {
			t.Fatalf("binary execute %s: %v", query, err)
		}
		defer binary.Close()
		checkFields(binary.Fields)
		if len(fields) != len(binary.Fields) {
			t.Fatalf("%s: binary prepare returned %d fields, execute returned %d", query, len(fields), len(binary.Fields))
		}
		for i, field := range fields {
			if !bytes.Equal(field.Dump(), binary.Fields[i].Dump()) {
				t.Fatalf("%s: binary field %d changed from %+v to %+v", query, i, field, binary.Fields[i])
			}
		}
		checkRows(binary)
	}
	checkFloatField := func(field *mysql.Field, name string, kind byte) {
		t.Helper()
		width := uint32(23)
		if kind == mysql.MYSQL_TYPE_DOUBLE {
			width = 53
		}
		if string(field.Name) != name || field.Type != kind ||
			field.ColumnLength != width || field.Flag != 0 || field.Charset != 63 {
			t.Fatalf("%s definition: %+v, want type=%d width=%d", name, field, kind, width)
		}
	}
	type scoredRow struct {
		id    int64
		score float64
		null  bool
	}
	checkScores := func(query string, kind byte, want []scoredRow) {
		t.Helper()
		checkEntries(query, func(fields []*mysql.Field) {
			if len(fields) != 2 {
				t.Fatalf("%s: expected id and score columns, got %d fields", query, len(fields))
			}
			checkFloatField(fields[1], "score", kind)
		}, func(result *mysql.Result) {
			if result.RowNumber() != len(want) {
				t.Fatalf("%s: got %d rows, want %d", query, result.RowNumber(), len(want))
			}
			for i, row := range want {
				id, idErr := result.GetInt(i, 0)
				score, scoreErr := result.GetValue(i, 1)
				if idErr != nil || id != row.id || scoreErr != nil {
					t.Fatalf("%s row %d: id=%d score=%v errors=%v/%v", query, i, id, score, idErr, scoreErr)
				}
				if row.null {
					if score != nil {
						t.Fatalf("%s id=%d: score=%v, want NULL", query, id, score)
					}
					continue
				}
				number, ok := score.(float64)
				if kind == mysql.MYSQL_TYPE_FLOAT {
					number = float64(float32(number))
				}
				if !ok || number != row.score {
					t.Fatalf("%s id=%d: score=%v (%T), want %v", query, id, score, score, row.score)
				}
			}
		})
	}
	checkIDs := func(query string, want ...int64) {
		t.Helper()
		checkEntries(query, func(fields []*mysql.Field) {
			if len(fields) != 1 {
				t.Fatalf("%s: got %d output columns, want 1", query, len(fields))
			}
		}, func(result *mysql.Result) {
			if result.RowNumber() != len(want) {
				t.Fatalf("%s: got %d rows, want %d", query, result.RowNumber(), len(want))
			}
			for i, expected := range want {
				if actual, err := result.GetInt(i, 0); err != nil || actual != expected {
					t.Fatalf("%s row %d: got %d, %v, want %d", query, i, actual, err, expected)
				}
			}
		})
	}

	execute("CREATE TABLE ft(id INT PRIMARY KEY, body TEXT, FULLTEXT idx(body))")
	execute("INSERT INTO ft VALUES (1,'one two two two'),(2,'one one one one two'),(3,'two'),(4,'three'),(5,NULL),(6,'one one two two')")
	projection := "SELECT id,MATCH(body) AGAINST('one') AS score FROM ft"
	matches := []scoredRow{{id: 1, score: float64(float32(0.049216866))}, {id: 2, score: float64(float32(0.19686747))}, {id: 6, score: float64(float32(0.09843373))}}
	checkScores(projection+" ORDER BY id", mysql.MYSQL_TYPE_FLOAT, matches)
	checkIDs("SELECT DISTINCT id FROM ft WHERE MATCH(body) AGAINST('one') LIMIT 1", 2)
	checkIDs("SELECT DISTINCT id FROM ft WHERE MATCH(body) AGAINST('one') LIMIT 1 OFFSET 1", 6)

	execute("CREATE VIEW scored AS " + projection)
	checkIDs("SELECT COUNT(*) FROM scored", 6)
	checkIDs("SELECT id FROM scored WHERE score IS NULL ORDER BY id", 3, 4, 5)
	all := []scoredRow{
		matches[0], matches[1], {id: 3, null: true}, {id: 4, null: true}, {id: 5, null: true}, matches[2],
	}
	checkScores("SELECT id,score FROM scored ORDER BY id", mysql.MYSQL_TYPE_FLOAT, all)
	checkScores("SELECT id,score FROM ("+projection+") d ORDER BY id", mysql.MYSQL_TYPE_FLOAT, all)
	checkScores("WITH d AS ("+projection+") SELECT id,score FROM d ORDER BY id", mysql.MYSQL_TYPE_FLOAT, all)

	union := " UNION ALL SELECT 10,0"
	order := " ORDER BY id"
	constant := scoredRow{id: 10}
	withConstant := append(append([]scoredRow(nil), all...), constant)
	for _, query := range []string{
		projection + union + order,
		projection + " UNION SELECT 10,0" + order,
		"SELECT 10 AS id,0 AS score UNION ALL " + projection + order,
		"SELECT id,score FROM (" + projection + union + ") d" + order,
	} {
		checkScores(query, mysql.MYSQL_TYPE_DOUBLE, withConstant)
	}
	checkScores(projection+" INTERSECT SELECT 3,NULL", mysql.MYSQL_TYPE_FLOAT, all[2:3])
	checkScores(projection+" EXCEPT SELECT 3,NULL"+order, mysql.MYSQL_TYPE_FLOAT, []scoredRow{all[0], all[1], all[3], all[4], all[5]})
	checkScores(projection+" WHERE id=3"+union+order, mysql.MYSQL_TYPE_DOUBLE, []scoredRow{all[2], constant})
	checkScores(projection+" WHERE MATCH(body) AGAINST('one')"+union+order, mysql.MYSQL_TYPE_DOUBLE,
		[]scoredRow{matches[0], matches[1], matches[2], constant})
	checkScores("("+projection+" ORDER BY id DESC LIMIT 1)"+union+" ORDER BY id DESC", mysql.MYSQL_TYPE_DOUBLE,
		[]scoredRow{constant, matches[2]})
	checkScores("("+projection+" LIMIT 1)"+union+order, mysql.MYSQL_TYPE_DOUBLE, []scoredRow{matches[0], constant})
	checkScores("("+projection+" ORDER BY score DESC LIMIT 1)"+union+order, mysql.MYSQL_TYPE_DOUBLE, []scoredRow{matches[1], constant})

	adjacent := []scoredRow{matches[0], {id: 10, score: 16_777_216}, {id: 10, score: 16_777_217}}
	orderByScore := " UNION SELECT 10,16777216 ORDER BY id,score"
	checkScores(projection+" WHERE id=1 UNION SELECT 10,16777217"+orderByScore, mysql.MYSQL_TYPE_DOUBLE, adjacent)
	checkScores("SELECT 10 AS id,16777217 AS score UNION "+projection+" WHERE id=1"+orderByScore, mysql.MYSQL_TYPE_DOUBLE, adjacent)

	execute("CREATE TABLE scoring_result AS " + projection)
	schema := execute("SELECT DATA_TYPE FROM information_schema.columns WHERE table_schema='default' AND table_name='scoring_result' AND column_name='score'")
	if kind, err := schema.GetString(0, 0); schema.RowNumber() != 1 || err != nil || kind != "FLOAT" {
		t.Fatalf("CTAS score column: got %q, %v", kind, err)
	}
	checkScores("SELECT id,score FROM scoring_result ORDER BY id", mysql.MYSQL_TYPE_FLOAT, matches)

	execute("CREATE TABLE zero_ft(id INT PRIMARY KEY, body TEXT, FULLTEXT idx(body))")
	execute("INSERT INTO zero_ft VALUES (1,'all all'),(2,'all'),(3,NULL)")
	checkScores("SELECT id,MATCH(body) AGAINST('all') AS score FROM zero_ft ORDER BY id", mysql.MYSQL_TYPE_FLOAT, []scoredRow{{id: 1}, {id: 2}})
	checkIDs("SELECT id FROM zero_ft WHERE MATCH(body) AGAINST('all') ORDER BY id", 1, 2)
	checkEntries("SELECT id,CASE WHEN MATCH(body) AGAINST('all') >= 0 THEN 'y' ELSE 'n' END AS matched FROM zero_ft ORDER BY id",
		func(fields []*mysql.Field) {
			if len(fields) != 2 || fields[1].Type != mysql.MYSQL_TYPE_VAR_STRING {
				t.Fatalf("CASE result fields: %+v", fields)
			}
		},
		func(result *mysql.Result) {
			if result.RowNumber() != 3 {
				t.Fatalf("CASE returned %d rows, want 3", result.RowNumber())
			}
			for i, want := range []string{"y", "y", "n"} {
				id, idErr := result.GetInt(i, 0)
				got, err := result.GetString(i, 1)
				if idErr != nil || id != int64(i+1) || err != nil || got != want {
					t.Fatalf("CASE row %d: id=%d value=%q errors=%v/%v, want %q", i, id, got, idErr, err, want)
				}
			}
		})

	execute("CREATE TABLE numeric_set(f FLOAT, g DOUBLE, d DECIMAL(12,2), t TINYINT, tu TINYINT UNSIGNED, s SMALLINT, su SMALLINT UNSIGNED, m MEDIUMINT, mu MEDIUMINT UNSIGNED, i INT, iu INT UNSIGNED, b BIGINT, bu BIGINT UNSIGNED)")
	execute("INSERT INTO numeric_set VALUES (16777216,16777217,16777217.25,127,255,32767,65535,8388607,16777215,16777217,16777217,16777217,16777217)")
	checkNumeric := func(query string, kind byte, want ...any) {
		t.Helper()
		checkEntries(query, func(fields []*mysql.Field) {
			if len(fields) != 1 {
				t.Fatalf("%s: expected one output column, got %d", query, len(fields))
			}
			checkFloatField(fields[0], "v", kind)
		}, func(result *mysql.Result) {
			if result.RowNumber() != len(want) {
				t.Fatalf("%s: got %d rows, want %d", query, result.RowNumber(), len(want))
			}
			for i, expected := range want {
				if actual, err := result.GetValue(i, 0); err != nil || actual != expected {
					t.Fatalf("%s row %d: got %v (%T), %v, want %v", query, i, actual, actual, err, expected)
				}
			}
		})
	}
	for _, tc := range []struct {
		column string
		kind   byte
		first  float64
		last   float64
	}{
		{"t", mysql.MYSQL_TYPE_FLOAT, 127, 16_777_216},
		{"tu", mysql.MYSQL_TYPE_FLOAT, 255, 16_777_216},
		{"s", mysql.MYSQL_TYPE_FLOAT, 32_767, 16_777_216},
		{"su", mysql.MYSQL_TYPE_FLOAT, 65_535, 16_777_216},
		{"m", mysql.MYSQL_TYPE_DOUBLE, 8_388_607, 16_777_216},
		{"mu", mysql.MYSQL_TYPE_DOUBLE, 16_777_215, 16_777_216},
		{"i", mysql.MYSQL_TYPE_DOUBLE, 16_777_216, 16_777_217},
		{"iu", mysql.MYSQL_TYPE_DOUBLE, 16_777_216, 16_777_217},
		{"b", mysql.MYSQL_TYPE_DOUBLE, 16_777_216, 16_777_217},
		{"bu", mysql.MYSQL_TYPE_DOUBLE, 16_777_216, 16_777_217},
		{"g", mysql.MYSQL_TYPE_DOUBLE, 16_777_216, 16_777_217},
		{"d", mysql.MYSQL_TYPE_DOUBLE, 16_777_216, 16_777_217.25},
	} {
		checkNumeric("SELECT f AS v FROM numeric_set UNION ALL SELECT "+tc.column+" FROM numeric_set ORDER BY v",
			tc.kind, tc.first, tc.last)
	}
	checkNumeric("SELECT CAST(1 AS FLOAT) AS v UNION ALL SELECT 16777217 ORDER BY v",
		mysql.MYSQL_TYPE_DOUBLE, 1.0, 16_777_217.0)
	checkNumeric("SELECT f AS v FROM numeric_set INTERSECT SELECT i FROM numeric_set", mysql.MYSQL_TYPE_DOUBLE)
	checkNumeric("SELECT f AS v FROM numeric_set EXCEPT SELECT i FROM numeric_set", mysql.MYSQL_TYPE_DOUBLE, 16_777_216.0)
	checkNumeric("SELECT f AS v FROM numeric_set UNION ALL SELECT NULL ORDER BY v", mysql.MYSQL_TYPE_FLOAT, nil, 16_777_216.0)

	bareCase := "SELECT CASE WHEN MATCH(body) AGAINST('all') THEN 'y' ELSE 'n' END FROM zero_ft"
	assertCaseError := func(stage string, err error) {
		t.Helper()
		var sqlError *mysql.MyError
		if !errors.As(err, &sqlError) || sqlError.Code != 20203 || sqlError.State != "HY000" {
			t.Fatalf("%s: got %v, want 20203/HY000", stage, err)
		}
		value, recoveryErr := execute("SELECT 42").GetInt(0, 0)
		if recoveryErr != nil || value != 42 {
			t.Fatalf("%s recovery: got %d, %v", stage, value, recoveryErr)
		}
	}
	_, err = c.Execute(bareCase)
	assertCaseError("text", err)
	_, err = c.Execute("PREPARE fulltext_stmt FROM '" + strings.ReplaceAll(bareCase, "'", "''") + "'")
	assertCaseError("SQL PREPARE", err)
	_, err = c.Prepare(bareCase)
	assertCaseError("binary prepare", err)
}
