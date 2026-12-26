package gateway

import (
	"database/sql"
	"errors"
	"fmt"
	"math"
	"reflect"
	"strings"
	"testing"

	"github.com/fangyuan468/matrixone-rs/internal/kernel"
	"github.com/go-mysql-org/go-mysql/client"
	"github.com/go-mysql-org/go-mysql/mysql"
)

func TestJSONDistinctWire(t *testing.T) {
	address := longDataServer(t)
	conn := joinClient(t, address, "fixture", "fixture-only", "default")
	for _, query := range []string{
		"CREATE DATABASE json_keys",
		"USE json_keys",
		"CREATE TABLE docs(id INT PRIMARY KEY, j JSON)",
		"CREATE TABLE copies(id INT PRIMARY KEY, doc INT)",
	} {
		joinExec(t, conn, query)
	}
	const requested = "SELECT DISTINCT j AS payload FROM docs WHERE id<=?"
	checkError := func(err error, code uint16, state string) {
		t.Helper()
		var wire *mysql.MyError
		if !errors.As(err, &wire) || wire.Code != code || wire.State != state {
			t.Fatalf("want %d/%s, got %v", code, state, err)
		}
	}
	type metadata struct {
		name           string
		kind           byte
		charset, flags uint16
		width          uint32
		decimals       byte
	}
	fields := func(t *testing.T, columns []*mysql.Field, charset uint16) []metadata {
		t.Helper()
		out := make([]metadata, len(columns))
		for i, f := range columns {
			out[i] = metadata{string(f.Name), f.Type, f.Charset, f.Flag, f.ColumnLength, f.Decimal}
		}
		if len(out) == 0 || out[len(out)-1].name != "payload" ||
			out[len(out)-1].kind != mysql.MYSQL_TYPE_JSON ||
			out[len(out)-1].charset != charset || out[len(out)-1].width != math.MaxUint32 {
			t.Fatalf("JSON metadata: %+v", out)
		}
		return out
	}
	materialize := func(t *testing.T, result *mysql.Result) map[string]int {
		t.Helper()
		defer result.Close()
		out := make(map[string]int)
		for row := 0; row < result.RowNumber(); row++ {
			value, err := result.GetValue(row, result.ColumnNumber()-1)
			if err != nil {
				t.Fatal(err)
			}
			if value == nil {
				out["<SQL NULL>"]++
			} else {
				text, err := result.GetString(row, result.ColumnNumber()-1)
				if err != nil {
					t.Fatal(err)
				}
				out[text]++
			}
		}
		return out
	}
	empty, err := conn.Execute(strings.Replace(requested, "?", "100", 1))
	if err != nil {
		t.Fatal(err)
	}
	if rows := materialize(t, empty); len(rows) != 0 {
		t.Fatalf("empty input: %v", rows)
	}
	insert, err := conn.Prepare("INSERT INTO docs VALUES (?,?)")
	if err != nil {
		t.Fatal(err)
	}
	for i, value := range []any{
		nil, nil, "null", "null", `"null"`, `{"z":[true,{"1":"\\\"2"}],"a":"\u0061"}`,
		`{"a":"a","z":[true,{"1":"\\\"2"}]}`, `"A"`, `"a"`, `"a "`, `"中文123"`,
		`[true,false]`, `[false,true]`, "1", "1.0", `{"a":[1]}`, `[1.0]`,
	} {
		res, err := insert.Execute(i+1, value)
		if err != nil {
			t.Fatal(err)
		}
		res.Close()
	}
	insert.Close()
	joinExec(t, conn, "INSERT INTO copies VALUES (1,6),(2,6),(3,7)")

	for _, test := range []struct {
		sql     string
		bound   int
		charset uint16
		rows    map[string]int
	}{
		{requested, 13, 63, map[string]int{
			"<SQL NULL>": 1, "null": 1, `"null"`: 1, `{"a": "a", "z": [true, {"1": "\\\"2"}]}`: 1,
			`"A"`: 1, `"a"`: 1, `"a "`: 1, `"中文123"`: 1, "[true, false]": 1, "[false, true]": 1,
		}},
		{"SELECT DISTINCT b.doc%2 AS bucket,a.j AS payload FROM docs a JOIN copies b ON a.id=b.doc WHERE a.id<=? ORDER BY bucket",
			7, 63, map[string]int{`{"a": "a", "z": [true, {"1": "\\\"2"}]}`: 2}},
		{"SELECT DISTINCT JSON_ARRAY(payload) AS payload FROM (SELECT id,j AS payload FROM docs) d WHERE id=6 OR id=?",
			7, 63, map[string]int{`[{"a": "a", "z": [true, {"1": "\\\"2"}]}]`: 1}},
		{"SELECT DISTINCT j AS payload FROM docs WHERE id<=? LIMIT 0", 17, 63, map[string]int{}},
		{"SELECT DISTINCT JSON_EXTRACT(j,'$.a') AS payload FROM docs WHERE id IN (6,7) AND id<=?",
			7, 33, map[string]int{`"a"`: 1}},
		{requested, 0, 63, map[string]int{}},
	} {
		t.Run(test.sql, func(t *testing.T) {
			stmt, err := conn.Prepare(test.sql)
			if err != nil {
				t.Fatal(err)
			}
			defer stmt.Close()
			if stmt.ParamNum() != 1 {
				t.Fatalf("parameter count: %d", stmt.ParamNum())
			}
			columns, err := stmt.GetColumnFields()
			if err != nil {
				t.Fatal(err)
			}
			wantFields := fields(t, columns, test.charset)
			joinExec(t, conn, "PREPARE doc_query FROM '"+strings.ReplaceAll(test.sql, "'", "''")+"'")
			defer joinExec(t, conn, "DEALLOCATE PREPARE doc_query")
			joinExec(t, conn, fmt.Sprintf("SET @doc_bound=%d", test.bound))
			for _, mode := range []string{"text", "sql", "binary"} {
				var rows *mysql.Result
				switch mode {
				case "text":
					rows, err = conn.Execute(strings.Replace(test.sql, "?", fmt.Sprint(test.bound), 1))
				case "sql":
					rows, err = conn.Execute("EXECUTE doc_query USING @doc_bound")
				case "binary":
					rows, err = stmt.Execute(test.bound)
				}
				if err != nil {
					t.Fatalf("%s execute: %v", mode, err)
				}
				if got := fields(t, rows.Fields, test.charset); !reflect.DeepEqual(got, wantFields) {
					t.Fatalf("%s metadata %+v, want %+v", mode, got, wantFields)
				}
				if rows.ColumnNumber() == 2 {
					for row := 0; row < rows.RowNumber(); row++ {
						bucket, err := rows.GetInt(row, 0)
						if err != nil || bucket != int64(row) {
							t.Fatalf("%s sorted bucket at row %d: %d %v", mode, row, bucket, err)
						}
					}
				}
				if got := materialize(t, rows); !reflect.DeepEqual(got, test.rows) {
					t.Fatalf("%s rows %v, want %v", mode, got, test.rows)
				}
			}
		})
	}

	const numeric = "SELECT DISTINCT j AS payload FROM docs WHERE id=?"
	stmt, err := conn.Prepare(numeric)
	if err != nil {
		t.Fatal(err)
	}
	defer stmt.Close()
	joinExec(t, conn, "PREPARE doc_query FROM '"+numeric+"'")
	for id := 14; id <= 17; id++ {
		_, err := stmt.Execute(id)
		checkError(err, 1235, "0A000")
		joinExec(t, conn, fmt.Sprintf("SET @doc_bound=%d", id))
		_, err = conn.Execute("EXECUTE doc_query USING @doc_bound")
		checkError(err, 1235, "0A000")
		_, err = conn.Execute(fmt.Sprintf("SELECT DISTINCT j FROM docs WHERE id=%d LIMIT 1", id))
		checkError(err, 1235, "0A000")
	}
	for _, query := range []string{
		"SELECT DISTINCT missing FROM docs LIMIT 0",
		"SELECT DISTINCT j FROM docs ORDER BY j",
		"SELECT COUNT(DISTINCT j) FROM docs",
		"SELECT COUNT(*) FROM docs GROUP BY j",
		"SELECT MAX(j) FROM docs",
		"SELECT j FROM docs UNION SELECT j FROM docs",
	} {
		if stmt, err := conn.Prepare(query); err == nil {
			stmt.Close()
			t.Fatalf("prepared unsupported query %s", query)
		}
		if res, err := conn.Execute("PREPARE rejected FROM '" + query + "'"); err == nil {
			res.Close()
			t.Fatalf("SQL prepared unsupported query %s", query)
		}
		if res, err := conn.Execute(query); err == nil {
			res.Close()
			t.Fatalf("executed unsupported query %s", query)
		}
	}
	joinExec(t, conn, "DEALLOCATE PREPARE doc_query")
	numbers, err := conn.Execute("SELECT j AS payload FROM docs WHERE id IN (16,17)")
	if err != nil {
		t.Fatal(err)
	}
	if got := materialize(t, numbers); !reflect.DeepEqual(got, map[string]int{`{"a": [1]}`: 1, "[1]": 1}) {
		t.Fatalf("ordinary numeric JSON read: %v", got)
	}

	joinExec(t, conn, "CREATE TABLE selected(j JSON)")
	joinExec(t, conn, "INSERT INTO selected SELECT DISTINCT j FROM docs WHERE id<=5")
	joinExec(t, conn, "BEGIN")
	joinExec(t, conn, "INSERT INTO selected VALUES ('true')")
	res, err := conn.Execute("SELECT DISTINCT j AS payload FROM selected")
	if err != nil {
		t.Fatal(err)
	}
	if got := materialize(t, res); !reflect.DeepEqual(got, map[string]int{
		"<SQL NULL>": 1, "null": 1, `"null"`: 1, "true": 1,
	}) {
		t.Fatalf("transactional rows: %v", got)
	}
	_, err = conn.Execute("INSERT INTO selected SELECT DISTINCT j FROM docs WHERE id>=12")
	checkError(err, 1235, "0A000")
	count := func(want int64) {
		t.Helper()
		rows, err := conn.Execute("SELECT COUNT(*) FROM selected")
		if err != nil {
			t.Fatal(err)
		}
		defer rows.Close()
		got, err := rows.GetInt(0, 0)
		if err != nil || got != want {
			t.Fatalf("selected row count %d, want %d: %v", got, want, err)
		}
	}
	count(4)
	joinExec(t, conn, "ROLLBACK")
	count(3)

	for _, query := range []string{
		"CREATE ROLE json_reader",
		"CREATE USER json_guest IDENTIFIED BY 'synthetic-reader' DEFAULT ROLE json_reader",
		"GRANT SELECT ON TABLE json_keys.docs TO json_reader",
	} {
		joinExec(t, conn, query)
	}
	guest := joinClient(t, address, "sys:json_guest", "synthetic-reader", "")
	const guestQuery = "SELECT DISTINCT j AS payload FROM json_keys.docs WHERE id<=?"
	prepared, err := guest.Prepare(guestQuery)
	if err != nil {
		t.Fatal(err)
	}
	defer prepared.Close()
	joinExec(t, guest, "PREPARE doc_query FROM '"+guestQuery+"'")
	guestRows, err := prepared.Execute(5)
	if err != nil {
		t.Fatal(err)
	}
	if got := materialize(t, guestRows); len(got) != 3 {
		t.Fatalf("authorized rows: %v", got)
	}
	joinExec(t, conn, "REVOKE SELECT ON TABLE json_keys.docs FROM json_reader")
	_, err = prepared.Execute(5)
	checkError(err, 20101, "HY000")
	joinExec(t, guest, "SET @doc_bound=5")
	_, err = guest.Execute("EXECUTE doc_query USING @doc_bound")
	checkError(err, 20101, "HY000")
	_, err = guest.Execute("SELECT DISTINCT j FROM json_keys.docs LIMIT 0")
	checkError(err, 20101, "HY000")
}

func TestJSONResultMetadata(t *testing.T) {
	for _, binary := range []bool{false, true} {
		res, err := result(kernel.Reply{Columns: []kernel.Column{{Name: "j", Kind: "json"}}}, binary)
		if err != nil {
			t.Fatal(err)
		}
		field := res.Resultset.Fields[0]
		if field.Type != mysql.MYSQL_TYPE_JSON || field.Charset != 63 || field.ColumnLength != math.MaxUint32 {
			t.Fatalf("binary=%v metadata: %+v", binary, field)
		}
	}
}

func TestJSONArrowResultMetadataAndPreparedFields(t *testing.T) {
	c, err := client.Connect(longDataServer(t), "fixture", "fixture-only", "default")
	if err != nil {
		t.Fatal(err)
	}
	defer c.Close()
	for _, query := range []string{
		"CREATE TABLE docs(id INT PRIMARY KEY,doc JSON,label VARCHAR(50))",
		"INSERT INTO docs VALUES(1,'{\"name\":\"alice\",\"dept\":\"eng\",\"salary\":100}','first'),(2,'{\"name\":\"bob\",\"dept\":\"eng\",\"salary\":120}','second')",
	} {
		if _, err = c.Execute(query); err != nil {
			t.Fatal(err)
		}
	}
	for _, tc := range []struct {
		query     string
		types     []byte
		widths    []uint32
		charsets  []uint16
		values    []string
		valueCols []int
	}{
		{
			"SELECT id,doc,label FROM docs WHERE id=1",
			[]byte{mysql.MYSQL_TYPE_LONG, mysql.MYSQL_TYPE_JSON, mysql.MYSQL_TYPE_VAR_STRING},
			[]uint32{32, math.MaxUint32, math.MaxUint32},
			[]uint16{63, 63, 33}, nil, nil,
		},
		{
			"SELECT id,doc,doc -> '$.name',doc ->> '$.name',label FROM docs WHERE id=1",
			[]byte{mysql.MYSQL_TYPE_LONG, mysql.MYSQL_TYPE_JSON, mysql.MYSQL_TYPE_JSON, mysql.MYSQL_TYPE_BLOB, mysql.MYSQL_TYPE_VAR_STRING},
			[]uint32{11, math.MaxUint32, math.MaxUint32, math.MaxUint32, 150},
			[]uint16{63, 63, 33, 33, 33},
			[]string{"\"alice\"", "alice", "first"}, []int{2, 3, 4},
		},
		{
			"SELECT doc ->> '$.dept',COUNT(*),SUM(CAST(doc ->> '$.salary' AS DECIMAL)) FROM docs GROUP BY doc ->> '$.dept'",
			[]byte{mysql.MYSQL_TYPE_BLOB, mysql.MYSQL_TYPE_LONGLONG, mysql.MYSQL_TYPE_DECIMAL},
			[]uint32{math.MaxUint32, 21, 33},
			[]uint16{33, 63, 63},
			[]string{"eng", "2", "220"}, []int{0, 1, 2},
		},
	} {
		checkFields := func(fields []*mysql.Field) {
			t.Helper()
			if len(fields) != len(tc.types) {
				t.Fatalf("fields: %+v", fields)
			}
			for i, field := range fields {
				if field.Type != tc.types[i] || field.ColumnLength != tc.widths[i] || field.Charset != tc.charsets[i] {
					t.Fatalf("column=%d: %+v", i, field)
				}
			}
		}
		for _, prepared := range []bool{false, true} {
			var rows *mysql.Result
			if prepared {
				stmt, prepareErr := c.Prepare(tc.query)
				if prepareErr != nil {
					t.Fatal(prepareErr)
				}
				fields, fieldsErr := stmt.GetColumnFields()
				if fieldsErr != nil {
					stmt.Close()
					t.Fatal(fieldsErr)
				}
				checkFields(fields)
				rows, err = stmt.Execute()
				stmt.Close()
			} else {
				rows, err = c.Execute(tc.query)
			}
			if err != nil {
				t.Fatalf("prepared=%v query=%s: %v", prepared, tc.query, err)
			}
			checkFields(rows.Fields)
			if len(rows.Values) != 1 {
				t.Fatalf("prepared=%v rows=%d", prepared, len(rows.Values))
			}
			for i, column := range tc.valueCols {
				value, valueErr := rows.GetString(0, column)
				if valueErr != nil || value != tc.values[i] {
					t.Fatalf("prepared=%v column=%d value=%q want=%q: %v", prepared, column, value, tc.values[i], valueErr)
				}
			}
			rows.Close()
		}
	}
}

func TestJSONMySQLPreparedAtomicityAndRestart(t *testing.T) {
	path := t.TempDir()
	db, stop := startTestServer(t, path)
	execSQL(t, db, "CREATE TABLE docs(id INT PRIMARY KEY, j JSON)")

	// Binding must reject operations that do not yet have JSON semantics even
	// when no rows exist or a client only prepares the statement.
	for _, query := range []string{
		"SELECT j=j FROM docs", "SELECT +j FROM docs", "SELECT j+1 FROM docs",
		"SELECT id FROM docs WHERE j", "SELECT id FROM docs WHERE j IN (NULL)",
		"SELECT j AS x FROM docs ORDER BY x", "SELECT MIN(j) FROM docs",
		"SELECT COUNT(DISTINCT j) FROM docs", "SELECT COUNT(*) FROM docs GROUP BY j",
	} {
		if stmt, err := db.Prepare(query); err == nil {
			stmt.Close()
			t.Fatalf("unsupported JSON operation prepared: %s", query)
		}
		if rows, err := db.Query(query); err == nil {
			rows.Close()
			t.Fatalf("unsupported JSON operation executed on empty table: %s", query)
		}
	}
	insert, err := db.Prepare("INSERT INTO docs VALUES(?,?)")
	if err != nil {
		t.Fatal(err)
	}
	for _, row := range []struct {
		id    int
		value any
	}{
		{1, `{"z":[true,null,2],"a":1,"a":2}`}, {2, "null"}, {3, nil},
		{4, `[1e2,-0.0,0.0000001,1e21]`},
	} {
		if _, err := insert.Exec(row.id, row.value); err != nil {
			t.Fatalf("insert %d: %v", row.id, err)
		}
	}
	insert.Close()
	if _, err := db.Exec("INSERT INTO docs VALUES(5,'{}'),(6,'{bad}')"); err == nil {
		t.Fatal("invalid JSON accepted")
	}
	var count int
	if err := db.QueryRow("SELECT COUNT(*) FROM docs WHERE id=5").Scan(&count); err != nil || count != 0 {
		t.Fatalf("invalid batch was not atomic: %d %v", count, err)
	}
	for _, query := range []string{
		"CREATE TABLE pk(j JSON PRIMARY KEY)", "CREATE TABLE def(j JSON DEFAULT '{}')",
		"SELECT j=j FROM docs", "SELECT j AS x FROM docs ORDER BY x",
	} {
		if _, err := db.Exec(query); err == nil {
			t.Fatalf("unsupported JSON statement accepted: %s", query)
		}
	}
	execSQL(t, db, "CREATE TABLE extra(id INT PRIMARY KEY)")
	execSQL(t, db, "INSERT INTO extra VALUES(1)")
	execSQL(t, db, "ALTER TABLE extra ADD COLUMN j JSON")
	execSQL(t, db, "ALTER TABLE extra ADD COLUMN k JSON")
	execSQL(t, db, "UPDATE extra SET j='[3,2,1]' WHERE id=1")
	execSQL(t, db, "UPDATE extra SET k=j WHERE id=1")
	execSQL(t, db, "CREATE VIEW json_view AS SELECT k FROM extra")
	check := func() {
		t.Helper()
		for _, item := range []struct {
			id    int
			value string
			valid bool
		}{
			{1, `{"a": 2, "z": [true, null, 2]}`, true}, {2, "null", true},
			{3, "", false}, {4, "[100, -0, 1e-07, 1e+21]", true},
		} {
			for _, prepared := range []bool{false, true} {
				var value sql.NullString
				var err error
				if prepared {
					err = db.QueryRow("SELECT j FROM docs WHERE id=?", item.id).Scan(&value)
				} else {
					rows, e := db.Query("SELECT j FROM docs ORDER BY id")
					if e != nil {
						t.Fatal(e)
					}
					for id := 1; id <= item.id && rows.Next(); id++ {
						err = rows.Scan(&value)
					}
					if err == nil {
						err = rows.Err()
					}
					rows.Close()
				}
				if err != nil || value.Valid != item.valid || (item.valid && value.String != item.value) {
					t.Fatalf("id %d prepared=%v: %+v %v", item.id, prepared, value, err)
				}
			}
		}
		var j string
		if err := db.QueryRow("SELECT k FROM json_view").Scan(&j); err != nil || j != "[3, 2, 1]" {
			t.Fatalf("view: %q %v", j, err)
		}
		if err := db.QueryRow("SELECT COUNT(j) FROM docs").Scan(&count); err != nil || count != 3 {
			t.Fatalf("count: %d %v", count, err)
		}
		if err := db.QueryRow("SELECT COUNT(*) FROM docs WHERE j IS NULL").Scan(&count); err != nil || count != 1 {
			t.Fatalf("SQL NULL: %d %v", count, err)
		}
		rows, err := db.Query("SELECT j FROM docs WHERE id=1")
		if err != nil {
			t.Fatal(err)
		}
		columns, err := rows.ColumnTypes()
		if err != nil || len(columns) != 1 || columns[0].DatabaseTypeName() != "JSON" {
			t.Fatalf("JSON metadata: %+v %v", columns, err)
		}
		rows.Close()
	}
	check()
	stop()
	db, stop = startTestServer(t, path)
	defer stop()
	check()
}

func TestJSONConstructorFieldCharset(t *testing.T) {
	c, err := client.Connect(longDataServer(t), "fixture", "fixture-only", "default")
	if err != nil {
		t.Fatal(err)
	}
	defer c.Close()
	for _, sql := range []string{
		"SELECT JSON_ARRAY(), (JSON_OBJECT('k', 2)) AS o",
		"SELECT JSON_ARRAY(t.id), JSON_OBJECT('k', t.id) FROM (SELECT 2 AS id) t",
	} {
		checkFields := func(fields []*mysql.Field) {
			t.Helper()
			if len(fields) != 2 {
				t.Fatalf("%s: fields %v", sql, fields)
			}
			for _, field := range fields {
				if field.Type != mysql.MYSQL_TYPE_JSON || field.Charset != 63 || field.ColumnLength != math.MaxUint32 {
					t.Fatalf("%s: field %+v", sql, field)
				}
			}
		}
		result, err := c.Execute(sql)
		if err != nil {
			t.Fatalf("%s: %v", sql, err)
		}
		checkFields(result.Fields)
		result.Close()
		stmt, err := c.Prepare(sql)
		if err != nil {
			t.Fatalf("prepare %s: %v", sql, err)
		}
		fields, err := stmt.GetColumnFields()
		if err != nil {
			stmt.Close()
			t.Fatal(err)
		}
		checkFields(fields)
		result, err = stmt.Execute()
		stmt.Close()
		if err != nil {
			t.Fatalf("execute %s: %v", sql, err)
		}
		checkFields(result.Fields)
		result.Close()
	}
}
