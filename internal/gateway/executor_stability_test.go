package gateway

import (
	"bytes"
	"errors"
	"fmt"
	"reflect"
	"strings"
	"testing"

	"github.com/go-mysql-org/go-mysql/client"
	"github.com/go-mysql-org/go-mysql/mysql"
)

func TestWindowSortAndRegexpAcrossMySQLEntries(t *testing.T) {
	conn, err := client.Connect(longDataServer(t), "fixture", "fixture-only", "default")
	if err != nil {
		t.Fatal(err)
	}
	defer conn.Close()
	exec := func(sql string) {
		t.Helper()
		result, err := conn.Execute(sql)
		if err != nil {
			t.Fatalf("%s: %v", sql, err)
		}
		result.Close()
	}
	exec("SET time_zone='+00:00'")
	exec("CREATE TABLE wr(id INT PRIMARY KEY, k INT, ts TIMESTAMP NULL)")
	exec("INSERT INTO wr VALUES(1,7,'2024-01-01 23:00:00'),(2,7,NULL),(3,3,'2024-01-02 05:00:00')")
	const query = "SELECT id,ROW_NUMBER() OVER (ORDER BY k,id DESC) AS rn,REGEXP_LIKE(ts,?) AS matched FROM wr ORDER BY k DESC,id"
	exec("PREPARE win FROM '" + query + "'")
	stmt, err := conn.Prepare(query)
	if err != nil {
		t.Fatal(err)
	}
	defer stmt.Close()
	fields, err := stmt.GetColumnFields()
	if err != nil {
		t.Fatal(err)
	}
	if len(fields) != 3 || fields[0].Type != mysql.MYSQL_TYPE_LONG || fields[1].Type != mysql.MYSQL_TYPE_LONGLONG || fields[2].Type != mysql.MYSQL_TYPE_TINY {
		t.Fatalf("unexpected prepare metadata %v", fields)
	}
	check := func(pattern string, want [][]any) {
		t.Helper()
		exec("SET @pattern='" + pattern + "'")
		for _, mode := range []string{"text", "SQL execute", "binary execute"} {
			var result *mysql.Result
			var err error
			switch mode {
			case "text":
				result, err = conn.Execute(strings.Replace(query, "?", "'"+pattern+"'", 1))
			case "SQL execute":
				result, err = conn.Execute("EXECUTE win USING @pattern")
			case "binary execute":
				result, err = stmt.Execute(pattern)
			}
			if result != nil {
				defer result.Close()
			}
			if want == nil {
				var sqlErr *mysql.MyError
				if !errors.As(err, &sqlErr) || sqlErr.Code != 1105 || sqlErr.State != "HY000" {
					t.Fatalf("%s invalid pattern: %v", mode, err)
				}
				continue
			}
			if err != nil {
				t.Fatalf("%s: %v", mode, err)
			}
			if len(result.Fields) != len(fields) || result.RowNumber() != len(want) {
				t.Fatalf("%s: got %d fields and %d rows", mode, len(result.Fields), result.RowNumber())
			}
			for j, field := range fields {
				if !bytes.Equal(result.Fields[j].Dump(), field.Dump()) {
					t.Fatalf("%s field %d: got %+v, want %+v", mode, j, result.Fields[j], field)
				}
				for i := range want {
					value, err := result.GetValue(i, j)
					if err == nil && value != nil {
						value, err = result.GetString(i, j)
					}
					if err != nil || !reflect.DeepEqual(value, want[i][j]) {
						t.Fatalf("%s row %d col %d: got %v, want %v, err %v", mode, i, j, value, want[i][j], err)
					}
				}
			}
		}
	}
	utc := [][]any{{"1", "3", "0"}, {"2", "2", nil}, {"3", "1", "1"}}
	check("^2024-01-02", utc)
	check("*", nil)
	exec("SET time_zone='+02:00'")
	check("^2024-01-02", [][]any{{"1", "3", "1"}, {"2", "2", nil}, {"3", "1", "1"}})
	exec("SET time_zone='+00:00'")
	check("^2024-01-02", utc)
	exec("DEALLOCATE PREPARE win")
}

func TestNamedSnapshotAcrossMySQLEntries(t *testing.T) {
	addr := longDataServer(t)
	writer := joinClient(t, addr, "fixture", "fixture-only", "default")
	reader := joinClient(t, addr, "fixture", "fixture-only", "default")
	for _, q := range []string{
		"CREATE TABLE src(id INT PRIMARY KEY, v INT)",
		"CREATE TABLE sibling(id INT PRIMARY KEY, v INT)",
		"INSERT INTO src VALUES(1,10),(2,NULL)",
		"INSERT INTO sibling VALUES(1,11)",
		"CREATE SNAPSHOT frozen FOR TABLE default src",
		"UPDATE src SET v=20 WHERE id=1",
		"UPDATE sibling SET v=21 WHERE id=1",
		"DATA BRANCH CREATE TABLE forked FROM src{snapshot=frozen}",
	} {
		joinExec(t, writer, q)
	}
	checkJoinRow(t, reader, "SELECT id,v FROM forked WHERE id=1", 10)
	checkJoinRow(t, reader, "SELECT id,v FROM sibling{snapshot=frozen}", 11)
	_, err := writer.Execute("RESTORE TABLE default.sibling{snapshot=frozen}")
	requireExistsWriteError(t, err, 20101, "HY000")
	checkJoinRow(t, reader, "SELECT id,v FROM sibling", 21)

	const query = "SELECT a.id,a.v AS saved,b.v AS live FROM src{snapshot=frozen} a JOIN src b ON a.id=b.id WHERE a.id>=? ORDER BY a.id"
	joinExec(t, reader, "SET @floor_id=1")
	joinExec(t, reader, "PREPARE frozen_read FROM '"+query+"'")
	defer joinExec(t, reader, "DEALLOCATE PREPARE frozen_read")
	stmt, err := reader.Prepare(query)
	if err != nil {
		t.Fatal(err)
	}
	defer stmt.Close()
	fields, err := stmt.GetColumnFields()
	if err != nil || len(fields) != 3 {
		t.Fatalf("prepare fields %v, %v", fields, err)
	}
	for i, name := range []string{"id", "saved", "live"} {
		if string(fields[i].Name) != name || fields[i].Type != mysql.MYSQL_TYPE_LONG {
			t.Fatalf("field %d: %+v", i, fields[i])
		}
	}
	check := func(live string) {
		t.Helper()
		for _, mode := range []string{"text", "SQL execute", "binary execute"} {
			var result *mysql.Result
			var err error
			switch mode {
			case "text":
				result, err = reader.Execute(strings.Replace(query, "?", "1", 1))
			case "SQL execute":
				result, err = reader.Execute("EXECUTE frozen_read USING @floor_id")
			case "binary execute":
				result, err = stmt.Execute(int64(1))
			}
			if result != nil {
				defer result.Close()
			}
			if live == "" {
				requireExistsWriteError(t, err, 20101, "HY000")
				continue
			}
			if err != nil {
				t.Fatalf("%s: %v", mode, err)
			}
			if len(result.Fields) != 3 || result.RowNumber() != 2 {
				t.Fatalf("%s: unexpected shape %d x %d", mode, len(result.Fields), result.RowNumber())
			}
			for i, want := range []string{"1", "10", live} {
				if !bytes.Equal(fields[i].Dump(), result.Fields[i].Dump()) {
					t.Fatalf("%s field %d: %+v, want %+v", mode, i, result.Fields[i], fields[i])
				}
				if got, err := result.GetString(0, i); err != nil || got != want {
					t.Fatalf("%s column %d got %q, want %q (%v)", mode, i, got, want, err)
				}
			}
			if id, err := result.GetInt(1, 0); err != nil || id != 2 {
				t.Fatalf("%s second id %d (%v)", mode, id, err)
			}
			for _, col := range []int{1, 2} {
				if got, err := result.GetValue(1, col); err != nil || got != nil {
					t.Fatalf("%s expected NULL in column %d, got %v (%v)", mode, col, got, err)
				}
			}
		}
	}
	check("20")
	joinExec(t, writer, "BEGIN")
	joinExec(t, writer, "DROP SNAPSHOT frozen")
	check("20")
	joinExec(t, writer, "ROLLBACK")
	check("20")
	joinExec(t, writer, "RESTORE TABLE default.src{snapshot=frozen}")
	check("10")
	joinExec(t, writer, "DROP SNAPSHOT frozen")
	check("")
	checkJoinRow(t, reader, "SELECT id,v FROM src WHERE id=1", 10)
	checkJoinRow(t, reader, "SELECT id,v FROM forked WHERE id=1", 10)
}

// The transport can deliver differently typed values. Compare decoded values
// while requiring the complete wire field metadata to agree byte for byte.
func checkStabilityEntries(t *testing.T, c *client.Conn, query string, arg any, expected [][]any, code uint16) {
	t.Helper()
	joinExec(t, c, "PREPARE stability FROM '"+strings.ReplaceAll(query, "'", "''")+"'")
	defer joinExec(t, c, "DEALLOCATE PREPARE stability")
	stmt, err := c.Prepare(query)
	if err != nil {
		t.Fatal(err)
	}
	defer stmt.Close()
	fields, err := stmt.GetColumnFields()
	if err != nil {
		t.Fatal(err)
	}
	literal := fmt.Sprint(arg)
	if text, ok := arg.(string); ok {
		literal = "'" + strings.ReplaceAll(text, "'", "''") + "'"
	}
	joinExec(t, c, "SET @stability_arg="+literal)
	for _, mode := range []string{"text", "SQL execute", "binary execute"} {
		var r *mysql.Result
		switch mode {
		case "text":
			r, err = c.Execute(strings.Replace(query, "?", literal, 1))
		case "SQL execute":
			r, err = c.Execute("EXECUTE stability USING @stability_arg")
		case "binary execute":
			r, err = stmt.Execute(arg)
		}
		if r != nil {
			defer r.Close()
		}
		if code != 0 {
			state := "HY000"
			if code == 1365 {
				state = "22001"
			}
			requireExistsWriteError(t, err, code, state)
			continue
		}
		if err != nil {
			t.Fatalf("%s %s: %v", mode, query, err)
		}
		if len(fields) == 0 || len(fields) != len(r.Fields) || r.RowNumber() != len(expected) {
			t.Fatalf("%s %s: fields=%d/%d rows=%d want=%d", mode, query, len(r.Fields), len(fields), r.RowNumber(), len(expected))
		}
		for j, f := range fields {
			if !bytes.Equal(r.Fields[j].Dump(), f.Dump()) {
				t.Fatalf("%s %s: changed field %d, got %+v, want %+v", mode, query, j, r.Fields[j], f)
			}
			for i, row := range expected {
				if len(row) != len(fields) {
					t.Fatalf("wrong width: got %d, want %d", len(fields), len(row))
				}
				v, e := r.GetValue(i, j)
				if e == nil && v != nil {
					v, e = r.GetString(i, j)
				}
				if e != nil || !reflect.DeepEqual(v, row[j]) {
					t.Fatalf("%s %s row %d col %d: got %v, want %v, err %v", mode, query, i, j, v, row[j], e)
				}
			}
		}
	}
}

func TestViewDefinitionAcrossMySQLEntries(t *testing.T) {
	c := joinClient(t, longDataServer(t), "fixture", "fixture-only", "default")
	joinExec(t, c, "CREATE TABLE origin_rows(id INT PRIMARY KEY,s VARCHAR(20))")
	joinExec(t, c, "INSERT INTO origin_rows VALUES (1,'abc'),(2,NULL),(3,'xyz'),(4,'abc')")
	const ddl = "CREATE VIEW projected AS SELECT id,SUBSTRING(s,1,2) AS part,s LIKE 'a%' AS matched,id DIV 2 AS q,MOD(id,2) AS r FROM origin_rows WHERE id BETWEEN 1 AND 3"
	const read = "SELECT id,part,matched,q,r FROM projected WHERE id>=? ORDER BY id"
	for _, mode := range []string{"text", "SQL", "binary"} {
		switch mode {
		case "text":
			joinExec(t, c, ddl)
		case "SQL":
			joinExec(t, c, "PREPARE view_ddl FROM '"+strings.ReplaceAll(ddl, "'", "''")+"'")
			joinExec(t, c, "EXECUTE view_ddl")
			joinExec(t, c, "DEALLOCATE PREPARE view_ddl")
		case "binary":
			stmt, err := c.Prepare(ddl)
			if err != nil {
				t.Fatal(err)
			}
			r, err := stmt.Execute()
			stmt.Close()
			if r != nil {
				r.Close()
			}
			if err != nil {
				t.Fatal(err)
			}
		}
		checkStabilityEntries(t, c, read, "1", [][]any{
			{"1", "ab", "1", "0", "1"}, {"2", nil, nil, "1", "0"}, {"3", "xy", "0", "1", "1"},
		}, 0)
		joinExec(t, c, "DROP VIEW projected")
	}
	joinExec(t, c, "CREATE VIEW quoted_text AS SELECT 1 AS id,'a\\\\\\\\_b' AS s,'a''b' AS t FROM DUAL")
	checkStabilityEntries(t, c, "SELECT s,t FROM quoted_text WHERE id=?", "1", [][]any{{"a\\\\_b", "a'b"}}, 0)
	for _, tc := range []struct {
		body string
		code uint16
	}{
		{"SELECT __mors_sf_0 FROM origin_rows", 20301},
		{"SELECT bad FROM origin_rows", 20301},
		{"SELECT * FROM absent", 1064},
		{"SELECT * FROM no_db.absent", 1049},
	} {
		t.Run(tc.body, func(t *testing.T) {
			bad := "CREATE VIEW projected AS " + tc.body
			_, err := c.Execute(bad)
			requireExistsWriteError(t, err, tc.code, "HY000")
			_, err = c.Execute("PREPARE bad_definition FROM '" + bad + "'")
			requireExistsWriteError(t, err, tc.code, "HY000")
			stmt, err := c.Prepare(bad)
			if stmt != nil {
				stmt.Close()
			}
			requireExistsWriteError(t, err, tc.code, "HY000")
		})
	}
	// Duplicate result names are a DDL constraint, checked at execution.
	const duplicate = "CREATE VIEW projected AS SELECT id AS x,id AS X FROM origin_rows"
	_, err := c.Execute(duplicate)
	requireExistsWriteError(t, err, 3819, "HY000")
	joinExec(t, c, "PREPARE duplicate_view FROM '"+duplicate+"'")
	_, err = c.Execute("EXECUTE duplicate_view")
	requireExistsWriteError(t, err, 3819, "HY000")
	joinExec(t, c, "DEALLOCATE PREPARE duplicate_view")
	stmt, err := c.Prepare(duplicate)
	if err != nil {
		t.Fatal(err)
	}
	_, err = stmt.Execute()
	stmt.Close()
	requireExistsWriteError(t, err, 3819, "HY000")
	joinExec(t, c, ddl)
	checkStabilityEntries(t, c, read, "3", [][]any{{"3", "xy", "0", "1", "1"}}, 0)
}

func TestCompactColumnsAndRanksAcrossMySQLEntries(t *testing.T) {
	c := joinClient(t, longDataServer(t), "fixture", "fixture-only", "default")
	joinExec(t, c, "SET time_zone='+00:00'")
	joinExec(t, c, "CREATE TABLE v(id INT PRIMARY KEY,a VECF32(2),b VECF64(2),d DATETIME(6),ts TIMESTAMP(6) NULL, j JSON, x VARBINARY(3))")
	joinExec(t, c, "INSERT INTO v VALUES (1,'[3,4]','[3,4]','1969-12-31 23:59:59.999999','2024-02-29 23:00:00.000123','[1]','xy'), (2,NULL,NULL,NULL,NULL,NULL,NULL)")
	const query = "SELECT id,a,b,d,ts,j,x,l2_distance(a,?) AS dist,vector_dims(b) AS dims,inner_product(a,b) AS dot FROM v ORDER BY id"
	for _, tz := range []struct{ zone, stamp string }{{"+00:00", "2024-02-29 23:00:00.000123"}, {"+02:00", "2024-03-01 01:00:00.000123"}} {
		joinExec(t, c, "SET time_zone='"+tz.zone+"'")
		checkStabilityEntries(t, c, query, "[0,0]", [][]any{
			{"1", "[3, 4]", "[3, 4]", "1969-12-31 23:59:59.999999", tz.stamp, "[1]", "xy", "5", "2", "-25"},
			{"2", nil, nil, nil, nil, nil, nil, nil, nil, nil},
		}, 0)
	}
	checkStabilityEntries(t, c, query, "[1]", nil, 20101)
	joinExec(t, c, "CREATE TABLE ranked(id INT PRIMARY KEY,embedding VECF32(1))")
	var rows []string
	for i := 1; i <= 240; i++ {
		rows = append(rows, fmt.Sprintf("(%d,'[%d]')", i, i))
	}
	joinExec(t, c, "INSERT INTO ranked VALUES "+strings.Join(rows, ","))
	joinExec(t, c, "CREATE INDEX v_idx USING ivfflat ON ranked(embedding) LISTS=8")
	joinExec(t, c, "SET probe_limit=8")
	const base = "SELECT id AS __mors_rank_mode_force FROM ranked WHERE id>100 AND embedding IS NOT NULL ORDER BY l2_distance(embedding,?) LIMIT 5 BY RANK WITH OPTION "
	checkStabilityEntries(t, c, base+"'mode=post'", "[0]", nil, 0)
	checkStabilityEntries(t, c, base+"'mode=force'", "[0]", [][]any{{"101"}, {"102"}, {"103"}, {"104"}, {"105"}}, 0)
	post := base + "'mode=post'"
	force := strings.Replace(base, "?", "'[0]'", 1) + "'mode=force'"
	expected := [][]any{{"101"}, {"102"}, {"103"}, {"104"}, {"105"}}
	for _, statement := range []string{
		"(" + post + ") UNION ALL (" + force + ") ORDER BY 1",
		"(" + force + ") UNION ALL (" + post + ") ORDER BY 1",
		"WITH a AS (" + post + "), b AS (" + force + ") SELECT * FROM a UNION ALL SELECT * FROM b ORDER BY 1",
		"SELECT * FROM (" + post + ") a UNION ALL SELECT * FROM (" + force + ") b ORDER BY 1",
		"WITH q AS (SELECT id,l2_distance(embedding,?) AS d FROM ranked WHERE id>100) SELECT id FROM q ORDER BY d LIMIT 5 BY RANK WITH OPTION 'mode=pre'",
	} {
		checkStabilityEntries(t, c, statement, "[0]", expected, 0)
	}
	// Apply OFFSET to the ordered candidates before counting the requested rows.
	// A limit of 3 on the IVFFlat reader alone would leave only one row here.
	for _, mode := range []string{"pre", "post"} {
		const page = "WITH q AS (SELECT id,l2_distance(embedding,?) AS d FROM ranked WHERE id>100) SELECT id FROM q ORDER BY d LIMIT %d OFFSET %d BY RANK WITH OPTION 'mode=%s'"
		for _, tc := range []struct {
			limit, offset int
			want          [][]any
		}{
			{3, 2, expected[2:]},
			{3, 0, expected[:3]},
			{3, 139, [][]any{{"240"}}},
			{3, 140, nil},
			{0, 1, nil},
		} {
			checkStabilityEntries(t, c, fmt.Sprintf(page, tc.limit, tc.offset, mode), "[0]", tc.want, 0)
		}
	}
	sample, err := c.Execute(readPointTake)
	if err != nil {
		t.Fatal(err)
	}
	defer sample.Close()
	point, err := sample.GetString(0, 0)
	if err != nil || point == "" {
		t.Fatalf("read point: %q %v", point, err)
	}
	joinExec(t, c, "UPDATE ranked SET embedding='[0.01]' WHERE id=210")
	previous := strings.Replace(base, "FROM ranked ", "FROM ranked {MO_TS='"+point+"'} ", 1)
	checkStabilityEntries(t, c, post, "[0]", [][]any{{"210"}}, 0)
	checkStabilityEntries(t, c, previous+"'mode=post'", "[0]", nil, 0)
	checkStabilityEntries(t, c, previous+"'mode=force'", "[0]", expected, 0)
}

func TestVectorArgumentsAcrossMySQLEntries(t *testing.T) {
	c := joinClient(t, longDataServer(t), "fixture", "fixture-only", "default")
	joinExec(t, c, "CREATE TABLE vectors(id INT PRIMARY KEY, v VECF32(3))")
	joinExec(t, c, "INSERT INTO vectors VALUES(1,'[1,2,3]'),(2,NULL)")
	const bad = "SELECT vector_dims(1)"
	check := func(err error) {
		t.Helper()
		requireExistsWriteError(t, err, 20203, "HY000")
		var actual *mysql.MyError
		if !errors.As(err, &actual) || actual.Message != "invalid argument function vector_dims, bad value [BIGINT]" {
			t.Fatalf("unexpected vector_dims error: %v", err)
		}
	}
	_, err := c.Execute(bad)
	check(err)
	_, err = c.Execute("PREPARE bad_dim FROM '" + bad + "'")
	check(err)
	stmt, err := c.Prepare(bad)
	if stmt != nil {
		stmt.Close()
	}
	check(err)
	const query = "SELECT subvector(v,2,?) AS part FROM vectors ORDER BY id"
	checkStabilityEntries(t, c, query, "a", nil, 20203)
	checkStabilityEntries(t, c, query, " 0x1 ", [][]any{{"[2]"}, {nil}}, 0)
	checkStabilityEntries(t, c, "SELECT vector_dims(?) AS n", "[1,2,3]", [][]any{{"3"}}, 0)
	checkStabilityEntries(t, c, "SELECT vector_dims(?) AS n", "invalid", nil, 20101)
}

func TestInternalLookingColumnsAcrossMySQLEntries(t *testing.T) {
	c := joinClient(t, longDataServer(t), "fixture", "fixture-only", "default")
	joinExec(t, c, "CREATE TABLE named(id INT PRIMARY KEY, __mors_join_0 INT, __mors_window_0 INT, __mors_outer_0 INT)")
	joinExec(t, c, "INSERT INTO named VALUES(1,22,33,44),(2,23,34,45)")
	const q = "SELECT l.\x60__mors_join_0\x60 AS j,r.__mors_window_0 AS w,l.__mors_outer_0 AS o,ROW_NUMBER() OVER (ORDER BY l.id) AS rn FROM named l JOIN named r ON l.id=r.id WHERE l.id>=? ORDER BY l.id"
	checkStabilityEntries(t, c, q, "1", [][]any{{"22", "33", "44", "1"}, {"23", "34", "45", "2"}}, 0)
	joinExec(t, c, "CREATE TABLE real_names(id INT PRIMARY KEY,__mors_sf_0 INT)")
	joinExec(t, c, "INSERT INTO real_names VALUES(1,22),(2,13)")
	want := [][]any{{"1", "22x1"}, {"2", "13x1"}}
	// MO derives an unaliased heading from the original SQL, before parameter
	// substitution. Exercise both a fixed expression and a parameter under an alias.
	checkStabilityEntries(t, c, "SELECT n.id,(SELECT CONCAT_WS('x',__mors_sf_0,r.id) FROM named r WHERE r.id=1) FROM real_names n WHERE n.id>=? ORDER BY n.id", "1", want, 0)
	checkStabilityEntries(t, c, "SELECT n.id,(SELECT CONCAT_WS('x',__mors_sf_0,r.id) FROM named r WHERE r.id=?) AS combined FROM real_names n ORDER BY n.id", "1", want, 0)
	checkStabilityEntries(t, c, "SELECT id AS __mors_join_0 FROM real_names WHERE id>=? ORDER BY __mors_join_0 DESC", "1", [][]any{{"2"}, {"1"}}, 0)
	for _, missing := range []string{
		"SELECT __mors_join_1 FROM named",
		"SELECT id FROM real_names ORDER BY __mors_join_0",
		"SELECT CONCAT_WS('x',__mors_sf_0,id) FROM named",
		"SELECT id,ROW_NUMBER() OVER (ORDER BY __mors_join_0) FROM real_names",
		"SELECT l.id FROM named l WHERE EXISTS(SELECT 1 FROM named r WHERE __mors_sf_0=r.id)",
	} {
		t.Run(missing, func(t *testing.T) {
			_, err := c.Execute(missing)
			requireExistsWriteError(t, err, 20301, "HY000")
			_, err = c.Execute("PREPARE missing FROM '" + strings.ReplaceAll(missing, "'", "''") + "'")
			requireExistsWriteError(t, err, 20301, "HY000")
			stmt, err := c.Prepare(missing)
			if stmt != nil {
				stmt.Close()
			}
			requireExistsWriteError(t, err, 20301, "HY000")
		})
	}
}

func TestUnsignedVectorDivisionAcrossMySQLEntries(t *testing.T) {
	c := joinClient(t, longDataServer(t), "fixture", "fixture-only", "default")
	joinExec(t, c, "CREATE TABLE quotients(id INT PRIMARY KEY,v VECF32(2),n TINYINT UNSIGNED)")
	joinExec(t, c, "INSERT INTO quotients VALUES (1,'[3,6]',3),(2,NULL,3),(3,'[9,6]',NULL),(4,'[1,2]',0),(5,'[1,255]',255),(6,NULL,0)")
	for _, divisor := range []string{"n", "CAST(n AS BIGINT)"} {
		query := "SELECT id,v/" + divisor + " AS q FROM quotients WHERE id"
		checkStabilityEntries(t, c, query+"<>? ORDER BY id", "4", [][]any{
			{"1", "[1, 2]"}, {"2", nil}, {"3", nil}, {"5", "[0.003921569, 1]"}, {"6", nil},
		}, 0)
		checkStabilityEntries(t, c, query+"=?", "4", nil, 1365)
	}
}

func TestVectorKeysAndDecimalsAcrossMySQLEntries(t *testing.T) {
	c := joinClient(t, longDataServer(t), "fixture", "fixture-only", "default")
	joinExec(t, c, "CREATE TABLE vv(id INT PRIMARY KEY, a VECF32(2), b VECF64(2), d DECIMAL(4,2))")
	joinExec(t, c, "INSERT INTO vv VALUES (1,'[0,1]','[0,1]',0.5),(2,'[-0,1]','[0,1]',1),(3,NULL,NULL,0),(4,'[2,3]','[2,4]',0)")
	checkStabilityEntries(t, c, "SELECT a,COUNT(*) AS n FROM vv WHERE id>=? GROUP BY a ORDER BY a", "1", [][]any{{nil, "1"}, {"[0, 1]", "2"}, {"[2, 3]", "1"}}, 0)
	checkStabilityEntries(t, c, "SELECT COUNT(DISTINCT a) AS n,COUNT(DISTINCT b) AS m FROM vv WHERE id>=?", "1", [][]any{{"2", "2"}}, 0)
	checkStabilityEntries(t, c, "SELECT DISTINCT a,a AS a2 FROM vv WHERE id>=? ORDER BY 1", "1", [][]any{{nil, nil}, {"[0, 1]", "[0, 1]"}, {"[2, 3]", "[2, 3]"}}, 0)
	checkStabilityEntries(t, c, "SELECT a FROM vv WHERE id>=? EXCEPT SELECT b FROM vv", "1", [][]any{{"[2, 3]"}}, 0)
	checkStabilityEntries(t, c, "SELECT a+d AS p,a-d AS m,b*d AS t,b/d AS q FROM vv WHERE id=?", "1", [][]any{{"[0.5, 1.5]", "[-0.5, 0.5]", "[0, 0.5]", "[0, 2]"}}, 0)
	checkStabilityEntries(t, c, "SELECT b/d AS q FROM vv WHERE id=?", "3", [][]any{{nil}}, 0)

	const update = "UPDATE vv SET b=b/d WHERE id<=?"
	joinExec(t, c, "PREPARE vec_update FROM '"+update+"'")
	defer joinExec(t, c, "DEALLOCATE PREPARE vec_update")
	stmt, err := c.Prepare(update)
	if err != nil {
		t.Fatal(err)
	}
	defer stmt.Close()
	for _, mode := range []string{"text", "SQL", "binary"} {
		run := func(id int64) error {
			var r *mysql.Result
			var err error
			switch mode {
			case "text":
				r, err = c.Execute(strings.Replace(update, "?", fmt.Sprint(id), 1))
			case "SQL":
				joinExec(t, c, fmt.Sprintf("SET @upper_id=%d", id))
				r, err = c.Execute("EXECUTE vec_update USING @upper_id")
			case "binary":
				r, err = stmt.Execute(id)
			}
			if r != nil {
				r.Close()
			}
			return err
		}
		requireExistsWriteError(t, run(4), 1365, "22001")
		const read = "SELECT b FROM vv WHERE id=?"
		checkStabilityEntries(t, c, read, "1", [][]any{{"[0, 1]"}}, 0)
		joinExec(t, c, "BEGIN")
		if err := run(1); err != nil {
			t.Fatalf("%s update: %v", mode, err)
		}
		checkStabilityEntries(t, c, read, "1", [][]any{{"[0, 2]"}}, 0)
		joinExec(t, c, "ROLLBACK")
		checkStabilityEntries(t, c, read, "1", [][]any{{"[0, 1]"}}, 0)
	}
}

func TestScanProjectionAcrossMySQLEntries(t *testing.T) {
	c := joinClient(t, longDataServer(t), "fixture", "fixture-only", "default")
	joinExec(t, c, "CREATE TABLE projected(id INT PRIMARY KEY, s VARCHAR(64), tag VARCHAR(12))")
	joinExec(t, c, "INSERT INTO projected VALUES (1,'abc',NULL),(2,NULL,'B'),(3,'','C')")
	checkStabilityEntries(t, c, "SELECT s, id, s AS again, MD5(s) AS d, SHA1(s) AS h FROM projected WHERE id>=? ORDER BY id", "1", [][]any{
		{"abc", "1", "abc", "900150983cd24fb0d6963f7d28e17f72", "a9993e364706816aba3e25717850c26c9cd0d89d"},
		{nil, "2", nil, nil, nil},
		{"", "3", "", "d41d8cd98f00b204e9800998ecf8427e", "da39a3ee5e6b4b0d3255bfef95601890afd80709"},
	}, 0)
	checkStabilityEntries(t, c, "SELECT tag,id,tag AS again FROM projected WHERE s IS NULL AND id>=? ORDER BY id", "1", [][]any{{"B", "2", "B"}}, 0)
	checkStabilityEntries(t, c, "/* prepared */ SELECT id,MD5(s) AS d FROM projected WHERE tag IS NULL AND id>=?", "4", nil, 0)
}

func TestBoundExecutionAcrossMySQLEntries(t *testing.T) {
	addr := longDataServer(t)
	c := joinClient(t, addr, "fixture", "fixture-only", "default")
	other := joinClient(t, addr, "fixture", "fixture-only", "default")
	joinExec(t, c, "CREATE TABLE inputs(id INT PRIMARY KEY, unused INT, s VARCHAR(20), b BLOB, n DECIMAL(12,2), lim INT, step_n INT)")
	joinExec(t, c, "INSERT INTO inputs VALUES(1,9,'Aa',X'ffe282',1.20,2,1),(2,8,'b',X'616263',2.10,1,1),(3,7,NULL,NULL,NULL,1,0)")
	const branch = "SELECT s,id,unused FROM inputs"
	const derived = "(" + branch + " UNION ALL " + branch + ") d"
	checkStabilityEntries(t, c, "SELECT d.s,d.id,d.s AS again FROM "+derived+" WHERE d.id>=? ORDER BY d.id", "2",
		[][]any{{"b", "2", "b"}, {"b", "2", "b"}, {nil, "3", nil}, {nil, "3", nil}}, 0)
	checkStabilityEntries(t, c, "SELECT d.id FROM "+derived+" WHERE (d.id = 1 OR d.s IS NULL) AND d.id BETWEEN ? AND 3 ORDER BY d.id", int64(2),
		[][]any{{"3"}, {"3"}}, 0)
	// A 32-node scan can hold 16 comparisons and 15 conjunctions. At 17
	// comparisons the bound parameter crosses the limit at execution. At 18
	// the constants alone cross it during preparation.
	for _, count := range []int{16, 17, 18} {
		query := "SELECT id FROM inputs WHERE " + strings.Repeat("unused < 10 AND ", count-1) + "id > ? ORDER BY id"
		checkStabilityEntries(t, c, query, int64(1), [][]any{{"2"}, {"3"}}, 0)
	}
	checkStabilityEntries(t, c, "SELECT COUNT(d.s) AS n FROM "+derived+" WHERE d.id>?", "1", [][]any{{"2"}}, 0)
	checkStabilityEntries(t, c, "SELECT d.s FROM ("+branch+" UNION "+branch+") d WHERE d.id>=? ORDER BY d.id", "2", [][]any{{"b"}, {nil}}, 0)
	checkStabilityEntries(t, c, "SELECT i.id,d.s,d.s AS again FROM inputs i LEFT JOIN "+derived+" ON i.id=d.id AND d.id<>1 WHERE i.id<=? ORDER BY i.id", "2",
		[][]any{{"1", nil, nil}, {"2", "b", "b"}, {"2", "b", "b"}}, 0)
	checkStabilityEntries(t, c, "SELECT id,ROW_NUMBER() OVER (PARTITION BY LENGTH(s) ORDER BY ORD(s)) AS rn,FIRST_VALUE(s) OVER(ORDER BY id) AS first_s FROM inputs WHERE id>=? ORDER BY id", "1",
		[][]any{{"1", "1", "Aa"}, {"2", "1", "Aa"}, {"3", "1", "Aa"}}, 0)
	checkStabilityEntries(t, c, "SELECT i.id,g.result FROM inputs i CROSS APPLY generate_series(1,i.lim) g WHERE i.id<=? ORDER BY i.id,g.result", "2",
		[][]any{{"1", "1"}, {"1", "2"}, {"2", "1"}}, 0)
	checkStabilityEntries(t, c, "SELECT i.id,g.result FROM inputs i CROSS APPLY generate_series(1,i.lim,i.step_n) g WHERE i.id>=?", "3", nil, 20101)
	checkStabilityEntries(t, c, "SELECT id,HEX(b) AS h,CRC32(b) AS c,CHAR_LENGTH(b) AS l,ORD(b) AS o,MD5(b) AS m,RTRIM(n) AS r,REVERSE(n) AS v FROM inputs WHERE id>=? ORDER BY id", "1",
		[][]any{{"1", "FFE282", "774348445", "3", "255", "c28ebb9c116c26b66fc87e61f9a0a2cd", "1.20", "02.1"},
			{"2", "616263", "891568578", "3", "97", "900150983cd24fb0d6963f7d28e17f72", "2.10", "01.2"},
			{"3", nil, nil, nil, nil, nil, nil, nil}}, 0)
	joinExec(t, c, "CREATE VIEW named_inputs AS SELECT s,id,unused FROM inputs")
	checkStabilityEntries(t, c, "SELECT d.id,(SELECT MAX(i.unused) FROM inputs i WHERE i.id=d.id) AS k FROM named_inputs d WHERE d.id>=? ORDER BY d.id", "2",
		[][]any{{"2", "8"}, {"3", "7"}}, 0)

	joinExec(t, c, "CREATE TABLE outputs(id INT PRIMARY KEY,h VARCHAR(40),c INT UNSIGNED)")
	joinExec(t, c, "INSERT INTO outputs VALUES(2,'blocked',0)")
	const read = "SELECT id,h,c FROM outputs WHERE id>=? ORDER BY id"
	initial := [][]any{{"2", "blocked", "0"}}
	for _, mode := range []writeExistsMode{existsOrdinary, existsSQL, existsBinary} {
		t.Run(string(mode), func(t *testing.T) {
			upper := 2
			write, err := prepareExistsWrite(t, c, mode, "INSERT INTO outputs SELECT id, HEX(s), CRC32(b) FROM (SELECT * FROM inputs) d WHERE id<=?", &upper)
			if err != nil {
				t.Fatal(err)
			}
			r, err := write()
			if r != nil {
				r.Close()
			}
			requireExistsWriteError(t, err, 1062, "HY000")
			checkStabilityEntries(t, c, read, "1", initial, 0)
		})
		t.Run(string(mode)+"-rollback", func(t *testing.T) {
			id := 2
			write, err := prepareExistsWrite(t, c, mode, "UPDATE outputs SET h=HEX(h), c=CRC32(h) WHERE id=?", &id)
			if err != nil {
				t.Fatal(err)
			}
			joinExec(t, c, "BEGIN")
			requireExistsWrite(t, write, 1)
			checkStabilityEntries(t, c, read, "1", [][]any{{"2", "626C6F636B6564", "3663063936"}}, 0)
			checkStabilityEntries(t, other, read, "1", initial, 0)
			joinExec(t, c, "ROLLBACK")
			checkStabilityEntries(t, c, read, "1", initial, 0)
		})
	}
}

func TestBoundComparisonAndBinaryTrimAcrossMySQLEntries(t *testing.T) {
	c := joinClient(t, longDataServer(t), "fixture", "fixture-only", "default")
	joinExec(t, c, "CREATE TABLE cmp(id INT PRIMARY KEY, n INT, b BLOB)")
	joinExec(t, c, "INSERT INTO cmp VALUES(1,1,X'20ffe28220'),(2,3,X'2061626320'),(3,NULL,NULL)")
	checkStabilityEntries(t, c, "SELECT o.id, o.n=ANY(SELECT n FROM cmp) AS found, o.n<ALL(SELECT n FROM cmp WHERE id>=2) AS smaller, o.n<>ALL(SELECT n FROM cmp WHERE id>=2) AS absent, EXISTS(SELECT 1 FROM cmp i WHERE o.n<i.n) AS larger_exists FROM cmp o WHERE o.id>=? ORDER BY o.id", int64(1),
		[][]any{{"1", "1", nil, nil, "1"}, {"2", "1", "0", "0", "0"}, {"3", nil, nil, nil, "0"}}, 0)

	// A byte sequence need not be valid UTF-8. The gateway can still return
	// its original bytes even when it cannot encode a typed VARCHAR frame.
	const raw = "\xff\xe2\x82"
	checkStabilityEntries(t, c, "SELECT id,LTRIM(b) AS l,RTRIM(b) AS r,TRIM(b) AS t FROM cmp WHERE id>=? ORDER BY id", int64(1),
		[][]any{{"1", raw + " ", " " + raw, raw}, {"2", "abc ", " abc", "abc"}, {"3", nil, nil, nil}}, 0)
}
