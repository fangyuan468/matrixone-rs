package gateway

import (
	"database/sql"
	"math"
	"testing"

	"github.com/fangyuan468/matrixone-rs/internal/kernel"
	"github.com/go-mysql-org/go-mysql/client"
	"github.com/go-mysql-org/go-mysql/mysql"
)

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
