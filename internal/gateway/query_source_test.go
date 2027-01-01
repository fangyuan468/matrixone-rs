package gateway

import (
	"errors"
	"reflect"
	"strconv"
	"strings"
	"testing"

	"github.com/go-mysql-org/go-mysql/mysql"
)

func TestQuerySourcesOverMySQL(t *testing.T) {
	c := joinClient(t, longDataServer(t), "fixture", "fixture-only", "default")
	setup := func(t *testing.T, queries ...string) {
		t.Helper()
		for _, q := range queries {
			joinExec(t, c, q)
		}
	}
	checkFields := func(t *testing.T, got []*mysql.Field, want []string) {
		t.Helper()
		if len(got) != len(want) {
			t.Fatalf("column count = %d, want %d", len(got), len(want))
		}
		for i, f := range got {
			if string(f.Name) != want[i] || f.Type != mysql.MYSQL_TYPE_LONG ||
				f.Flag != mysql.NUM_FLAG|mysql.BINARY_FLAG || f.Charset != 63 || f.ColumnLength != 32 || f.Decimal != 0 {
				t.Fatalf("column %d = %+v, want %+v", i, f, want[i])
			}
		}
	}
	check := func(t *testing.T, q string, r *mysql.Result, err error, cols []string, want [][]any, unordered ...bool) {
		t.Helper()
		if err != nil {
			t.Fatalf("%s: %v", q, err)
		}
		defer r.Close()
		if cols != nil {
			checkFields(t, r.Fields, cols)
		}
		if r.RowNumber() != len(want) || r.ColumnNumber() != len(want[0]) {
			t.Fatalf("%s: got %v, want %v", q, r.Values, want)
		}
		if len(unordered) > 0 && unordered[0] {
			counts := make(map[any]int)
			for _, row := range want {
				value := row[0]
				if n, ok := value.(int); ok {
					value = int64(n)
				}
				counts[value]++
			}
			got := make(map[any]int)
			for i := range want {
				value, err := r.GetValue(i, 0)
				if err != nil {
					t.Fatal(err)
				}
				if value != nil {
					value, err = r.GetInt(i, 0)
					if err != nil {
						t.Fatal(err)
					}
				}
				got[value]++
			}
			if !reflect.DeepEqual(got, counts) {
				t.Fatalf("%s: got multiset %v, want %v", q, got, counts)
			}
			return
		}
		for i, row := range want {
			for j, value := range row {
				got, err := r.GetValue(i, j)
				if err != nil || (got == nil) != (value == nil) {
					t.Fatalf("%s row %d column %d: got %v, want %v (%v)", q, i, j, got, value, err)
				}
				if value != nil {
					number, err := r.GetInt(i, j)
					if err != nil || number != int64(value.(int)) {
						t.Fatalf("%s row %d column %d: got %v, want %v (%v)", q, i, j, got, value, err)
					}
				}
			}
		}
	}
	execute := func(t *testing.T, q string, cols []string, want [][]any, unordered ...bool) {
		t.Helper()
		r, err := c.Execute(q)
		check(t, q, r, err, cols, want, unordered...)
	}
	prepared := func(t *testing.T, q, name string, cols []string, want [][]any, unordered ...bool) {
		t.Helper()
		stmt, err := c.Prepare(q)
		if err != nil {
			t.Fatalf("binary prepare %s: %v", q, err)
		}
		defer stmt.Close()
		if stmt.ParamNum() != 0 || stmt.ColumnNum() != len(cols) {
			t.Fatalf("binary prepare %s: %d parameters, %d columns", q, stmt.ParamNum(), stmt.ColumnNum())
		}
		fields, err := stmt.GetColumnFields()
		if err != nil {
			t.Fatal(err)
		}
		checkFields(t, fields, cols)
		r, err := stmt.Execute()
		check(t, q, r, err, cols, want, unordered...)
		joinExec(t, c, "PREPARE "+name+" FROM '"+strings.ReplaceAll(q, "'", "''")+"'")
		execute(t, "EXECUTE "+name, cols, want, unordered...)
		joinExec(t, c, "DEALLOCATE PREPARE "+name)
	}
	rejected := func(t *testing.T, q string, code uint16, state string, details ...string) {
		t.Helper()
		checkError := func(mode string, err error) {
			t.Helper()
			var e *mysql.MyError
			if !errors.As(err, &e) || e.Code != code || e.State != state {
				t.Errorf("%s %s: got %v, want %d/%s", mode, q, err, code, state)
				return
			}
			for _, detail := range details {
				if !strings.Contains(e.Message, detail) {
					t.Errorf("%s %s: %q omits %q", mode, q, e.Message, detail)
				}
			}
			if strings.Contains(e.Message, "__mors_") {
				t.Errorf("%s %s: internal name leaked in %q", mode, q, e.Message)
			}
		}
		if r, err := c.Execute(q); err != nil {
			checkError("text", err)
		} else {
			r.Close()
			checkError("text", nil)
		}
		if stmt, err := c.Prepare(q); err != nil {
			checkError("binary prepare", err)
		} else {
			stmt.Close()
			checkError("binary prepare", nil)
		}
		if r, err := c.Execute("PREPARE bad_stmt FROM '" + strings.ReplaceAll(q, "'", "''") + "'"); err != nil {
			checkError("SQL prepare", err)
		} else {
			r.Close()
			joinExec(t, c, "DEALLOCATE PREPARE bad_stmt")
			checkError("SQL prepare", nil)
		}
	}

	t.Run("IVFFlat", func(t *testing.T) {
		setup(t,
			"CREATE TABLE vec(id INT PRIMARY KEY, embedding VECF32(2), KEY ke USING ivfflat(embedding) LISTS=1 OP_TYPE 'vector_l2_ops')",
			"INSERT INTO vec VALUES (1,'[0,0]'),(2,'[3,4]')",
			"CREATE VIEW vf AS SELECT id FROM vec WHERE id=2",
			"CREATE TABLE result_target (id INT)",
		)
		derived := "SELECT id FROM (SELECT id FROM vec WHERE id=2) d"
		for _, q := range []string{
			"SELECT id FROM vec WHERE id=2", derived, "WITH x AS (SELECT id FROM vec WHERE id=2) SELECT * FROM x", "SELECT * FROM vf",
		} {
			execute(t, q, nil, [][]any{{2}})
		}
		execute(t, "SELECT id FROM vec WHERE id=2 UNION ALL SELECT 7", nil, [][]any{{2}, {7}})
		execute(t, "SELECT * FROM (SELECT id FROM vec ORDER BY id LIMIT 1) x", nil, [][]any{{1}})
		execute(t, "SELECT * FROM (SELECT id FROM vec ORDER BY l2_distance(embedding,'[0,0]') LIMIT 1) x", nil, [][]any{{1}})
		if n := joinExec(t, c, "INSERT INTO result_target "+derived); n != 1 {
			t.Fatalf("INSERT SELECT affected %d rows", n)
		}
		execute(t, "SELECT * FROM result_target", []string{"id"}, [][]any{{2}})
		prepared(t, derived, "p", []string{"id"}, [][]any{{2}})
	})
	t.Run("hash join duplicate keys", func(t *testing.T) {
		setup(t,
			"CREATE TABLE hj_probe(k INT, v INT)",
			"CREATE TABLE hj_build(k INT, v INT)",
			"INSERT INTO hj_probe SELECT result%10000,result FROM generate_series(1,22000) g",
			"INSERT INTO hj_build SELECT result%10000,result FROM generate_series(1,20000) g",
		)
		q := "SELECT p.v AS pv,b.v AS bv FROM hj_probe p JOIN hj_build b ON p.k=b.k ORDER BY p.v,b.v LIMIT 4"
		cols := []string{"pv", "bv"}
		want := [][]any{{1, 1}, {1, 10001}, {2, 2}, {2, 10002}}
		execute(t, q, cols, want)
		prepared(t, q, "join_fifo", cols, want)
	})
	t.Run("view correlation", func(t *testing.T) {
		setup(t,
			"CREATE TABLE t(k INT PRIMARY KEY,v INT)", "INSERT INTO t VALUES (1,5),(2,6),(3,NULL),(4,6)",
			"CREATE TABLE u(k INT PRIMARY KEY,v INT)", "INSERT INTO u VALUES (2,62),(5,65),(3,63)",
			"CREATE VIEW vt AS SELECT k,v FROM t", "CREATE VIEW vv AS SELECT k,v FROM vt",
		)
		scalar := "SELECT d.k,(SELECT MAX(u.v) FROM u WHERE u.k=d.k) AS m FROM vt d ORDER BY 1"
		cols := []string{"k", "m"}
		want := [][]any{{1, nil}, {2, 62}, {3, 63}, {4, nil}}
		execute(t, scalar, cols, want)
		execute(t, strings.Replace(scalar, "FROM vt", "FROM vv", 1), cols, want)
		execute(t, strings.Replace(scalar, "FROM vt", "FROM (SELECT * FROM vt)", 1), cols, want)
		execute(t, scalar+" LIMIT 2", cols, want[:2])
		member := "SELECT k FROM vt WHERE k IN (SELECT u.k FROM u WHERE u.v > vt.v) ORDER BY k"
		execute(t, member, nil, [][]any{{2}})
		execute(t, "SELECT k FROM vt WHERE (k,v) IN (SELECT k,v FROM t) ORDER BY k", nil, [][]any{{1}, {2}, {4}})
		joinExec(t, c, "BEGIN")
		execute(t, member+" FOR UPDATE", nil, [][]any{{2}})
		joinExec(t, c, "ROLLBACK")
		joinExec(t, c, "CREATE TABLE temp_dest AS "+strings.TrimSuffix(scalar, " ORDER BY 1"))
		execute(t, "SELECT * FROM temp_dest ORDER BY k", cols, want)
		prepared(t, scalar, "s", cols, want)
	})

	t.Run("compiler diagnostics", func(t *testing.T) {
		for _, tc := range []struct {
			name, query string
			code        uint16
			state       string
			details     []string
		}{
			{"Q1", "SELECT d.k, (SELECT max(u.v) FROM u WHERE u.k=d.bad) m FROM vt d", 20301, "HY000", []string{"column", "bad"}},
			{"Q2", "SELECT d.k FROM vt d WHERE d.k IN (SELECT u.k FROM u WHERE u.v>d.bad)", 20301, "HY000", []string{"column", "bad"}},
			{"Q3", "SELECT (SELECT bad FROM u) FROM vt", 20301, "HY000", []string{"column", "bad"}},
			{"Q4", "SELECT (SELECT d.bad) FROM vt d", 20301, "HY000", []string{"column", "bad"}},
			{"Q5", "SELECT (SELECT MAX(u.v)+d.k FROM u WHERE u.k=d.k) FROM vt d", 20302, "HY000", []string{"d.k", "GROUP BY", "aggregate"}},
			{"Q6", "SELECT (SELECT u.v, u.k FROM u) FROM vt d", 1241, "21000", []string{"Operand should contain 1 column(s)"}},
			{"Q7", "SELECT * FROM vt WHERE k in (SELECT u.k, u.v FROM u)", 20301, "HY000", []string{"subquery returns more than 1 column"}},
			{"Q9", "SELECT bad UNION ALL SELECT 1", 20301, "HY000", []string{"column", "bad"}},
			{"Q10", "SELECT * FROM (SELECT bad) d", 20301, "HY000", []string{"column", "bad"}},
			{"Q11", "SELECT * FROM vt ORDER BY 99", 1149, "42000", []string{"ORDER BY position 99 is not in select list"}},
			{"Q12", "SELECT * FROM vt WHERE k=(SELECT u.k FROM u WHERE bad=1)", 20301, "HY000", []string{"column", "bad"}},
			{"Q13", "SELECT d.k, (SELECT max(u.v) FROM u WHERE u.k=x.k) m FROM vt d", 20301, "HY000", []string{"missing FROM-clause entry for table 'x'"}},
			{"Q14", "SELECT d.k, (SELECT max(u.v) FROM u WHERE u.k=d.bad) m FROM (SELECT * FROM vt) d", 20301, "HY000", []string{"column", "bad"}},
			{"Q16", "SELECT * FROM (SELECT k FROM vt ORDER BY 99) d", 1149, "42000", []string{"ORDER BY position 99 is not in select list"}},
			{"Q17", "(SELECT k FROM vt ORDER BY 99) UNION ALL SELECT 7", 1149, "42000", []string{"ORDER BY position 99 is not in select list"}},
			{"Q18", "SELECT k FROM vt UNION ALL SELECT 7 ORDER BY 99", 1149, "42000", []string{"ORDER BY position 99 is not in select list"}},
		} {
			t.Run(tc.name, func(t *testing.T) {
				rejected(t, tc.query, tc.code, tc.state, tc.details...)
			})
		}
		t.Run("Q8", func(t *testing.T) {
			q := "SELECT (SELECT MAX(u.v) FROM u WHERE u.k=d.k) FROM vt d"
			cols := []string{"(select max(u.v) from u where u.k = d.k)"}
			rows := [][]any{{nil}, {62}, {63}, {nil}}
			execute(t, q, cols, rows, true)
			prepared(t, q, "diag_scalar", cols, rows, true)
		})
		t.Run("valid position and outer reference", func(t *testing.T) {
			q := "SELECT d.k,(SELECT d.k) FROM vt d ORDER BY 1"
			cols := []string{"k", "(select d.k)"}
			rows := [][]any{{1, 1}, {2, 2}, {3, 3}, {4, 4}}
			execute(t, q, cols, rows)
			prepared(t, q, "diag_outer", cols, rows)
		})
	})
	t.Run("aggregate expressions", func(t *testing.T) {
		for _, source := range []string{"vt", "(SELECT k,v FROM t) d"} {
			t.Run(source, func(t *testing.T) {
				rejected(t, "SELECT v,COUNT(*) FROM "+source, 20302, "HY000", "v", "GROUP BY")
				rejected(t, "SELECT k FROM "+source+" WHERE SUM(bad)>0", 1149, "HY000", "aggregate function sum")
				rejected(t, "SELECT COUNT(*) FROM "+source+" WHERE k IN (SELECT k FROM t) AND LENGTH(k,v)>1", 20203, "HY000", "length")
				rejected(t, "SELECT COUNT(*),(SELECT bad) FROM "+source, 20301, "HY000", "bad")
				rejected(t, "SELECT LOWER(k,k) FROM "+source, 20203, "HY000", "lower")
				rejected(t, "SELECT x.* FROM "+source, 20301, "HY000", "table 'x'")
				q := "SELECT SUBSTRING('abcdef',MAX(k)) AS a FROM " + source
				checkText := func(t *testing.T, r *mysql.Result, err error) {
					t.Helper()
					if err != nil {
						t.Fatal(err)
					}
					defer r.Close()
					if r.RowNumber() != 1 || len(r.Fields) != 1 {
						t.Fatalf("%s: got %v with %d columns", q, r.Values, len(r.Fields))
					}
					field := r.Fields[0]
					if string(field.Name) != "a" || field.Type != mysql.MYSQL_TYPE_VAR_STRING ||
						field.Flag != 0 || field.Charset != 33 || field.Decimal != 0 {
						t.Fatalf("%s: got field %+v", q, field)
					}
					value, err := r.GetString(0, 0)
					if err != nil || value != "def" {
						t.Fatalf("%s: got %q (%v), want def", q, value, err)
					}
				}
				t.Run("text", func(t *testing.T) {
					r, err := c.Execute(q)
					checkText(t, r, err)
				})
				t.Run("SQL PREPARE", func(t *testing.T) {
					joinExec(t, c, "PREPARE agg_text FROM '"+strings.ReplaceAll(q, "'", "''")+"'")
					defer joinExec(t, c, "DEALLOCATE PREPARE agg_text")
					r, err := c.Execute("EXECUTE agg_text")
					checkText(t, r, err)
				})
				t.Run("binary PREPARE", func(t *testing.T) {
					stmt, err := c.Prepare(q)
					if err != nil {
						t.Fatal(err)
					}
					defer stmt.Close()
					fields, err := stmt.GetColumnFields()
					if err != nil || len(fields) != 1 || fields[0].Type != mysql.MYSQL_TYPE_VAR_STRING || string(fields[0].Name) != "a" || fields[0].Charset != 33 {
						t.Fatalf("prepared metadata = %+v (%v)", fields, err)
					}
					r, err := stmt.Execute()
					checkText(t, r, err)
				})
			})
		}
	})
	t.Run("missing objects", func(t *testing.T) {
		for _, tc := range []struct {
			query  string
			code   uint16
			state  string
			object string
		}{
			{"SELECT * FROM (SELECT * FROM missing) d", 1146, "42S02", "missing"},
			{"SELECT 1 UNION ALL SELECT x FROM missing", 1146, "42S02", "missing"},
			{"WITH x AS (SELECT * FROM missing) SELECT 1", 1146, "42S02", "missing"},
			{"SELECT * FROM (SELECT * FROM missingdb.nosuch) d", 1049, "42000", "missingdb"},
			{"SELECT * FROM vt WHERE no_col=1", 20301, "HY000", "no_col"},
			{"SELECT x.bad FROM vt x", 20301, "HY000", "bad"},
			{"SELECT no_col FROM t UNION ALL SELECT k FROM t", 20301, "HY000", "no_col"},
			{"SELECT * FROM (SELECT * FROM vt) b ORDER BY missing", 20301, "HY000", "missing"},
		} {
			rejected(t, tc.query, tc.code, tc.state, tc.object)
		}
	})
	t.Run("set quantifiers", func(t *testing.T) {
		for _, op := range []string{"EXCEPT", "MINUS"} {
			q := "SELECT 1 " + op + " ALL SELECT 2"
			for _, shape := range []string{q, "SELECT * FROM (" + q + ") d", "WITH x AS (" + q + ") SELECT 1"} {
				rejected(t, shape, 1235, "0A000", "EXCEPT/MINUS ALL clause")
			}
			execute(t, "SELECT 1 "+op+" SELECT 2", nil, [][]any{{1}})
		}
		execute(t, "SELECT 1 INTERSECT ALL SELECT 1", nil, [][]any{{1}})
	})
	t.Run("parenthesized IN sets", func(t *testing.T) {
		setup(t, "CREATE TABLE t1(a INT)", "INSERT INTO t1 VALUES (1),(2)")
		cols := []string{"a"}
		want := [][]any{{1}}
		for _, tc := range []struct {
			name  string
			query string
		}{
			{"MO right parenthesis", "SELECT * FROM t1 WHERE a IN    ( SELECT 1 UNION ( SELECT 1 UNION SELECT 1 ) );"},
			{"MO left parenthesis", "SELECT * FROM t1 WHERE a IN    ( ( SELECT 1 UNION SELECT 1 )  UNION SELECT 1 );"},
			{"MO unparenthesized arms", "SELECT * FROM t1 WHERE a IN    ( SELECT 1 UNION SELECT 1 UNION SELECT 1 );"},
			{"unparenthesized INTERSECT", "SELECT * FROM t1 WHERE a IN (SELECT 1 INTERSECT SELECT 1)"},
			{"INTERSECT", "SELECT * FROM t1 WHERE a IN    ( ( SELECT 1 UNION SELECT 1 )  INTERSECT SELECT 1 );"},
			{"EXCEPT", "SELECT * FROM t1 WHERE a IN ((SELECT 1) EXCEPT SELECT 2)"},
			{"MINUS", "SELECT * FROM t1 WHERE a IN ((SELECT 1) MINUS SELECT 2)"},
			{"IN list", "SELECT * FROM t1 WHERE a IN ((SELECT 1 AS `EXCEPT`), (3))"},
		} {
			t.Run(tc.name, func(t *testing.T) {
				t.Run("ordinary", func(t *testing.T) { execute(t, tc.query, cols, want) })
				t.Run("SQL PREPARE", func(t *testing.T) {
					joinExec(t, c, "PREPARE in_set FROM '"+tc.query+"'")
					defer joinExec(t, c, "DEALLOCATE PREPARE in_set")
					execute(t, "EXECUTE in_set", cols, want)
				})
				t.Run("binary", func(t *testing.T) {
					stmt, err := c.Prepare(tc.query)
					if err != nil {
						t.Fatalf("binary prepare: %v", err)
					}
					defer stmt.Close()
					fields, err := stmt.GetColumnFields()
					if err != nil {
						t.Fatal(err)
					}
					checkFields(t, fields, cols)
					r, err := stmt.Execute()
					check(t, tc.query, r, err, cols, want)
				})
			})
		}
		t.Run("parameter and escaped text", func(t *testing.T) {
			q := "SELECT * FROM t1 WHERE a IN ((SELECT a FROM t1 WHERE a=?) /* UNION */ INTERSECT SELECT 1) " +
				`AND 'a\'b' = 'a''b'`
			execute(t, strings.Replace(q, "?", "1", 1), cols, want)
			stmt, err := c.Prepare(q)
			if err != nil {
				t.Fatal(err)
			}
			defer stmt.Close()
			fields, err := stmt.GetColumnFields()
			if err != nil || stmt.ParamNum() != 1 {
				t.Fatalf("binary prepare: %d parameters, fields %v, error %v", stmt.ParamNum(), fields, err)
			}
			checkFields(t, fields, cols)
			r, err := stmt.Execute(1)
			check(t, q, r, err, cols, want)
			source := strings.NewReplacer("\\", "\\\\", "'", "''").Replace(q)
			joinExec(t, c, "PREPARE in_set FROM '"+source+"'")
			defer joinExec(t, c, "DEALLOCATE PREPARE in_set")
			joinExec(t, c, "SET @in_set_arg=1")
			execute(t, "EXECUTE in_set USING @in_set_arg", cols, want)
		})
		rejected(t, "SELECT * FROM t1 WHERE a IN ((SELECT 1) INTERSECT)", 1064, "HY000")
		rejected(t, "SELECT * FROM t1 WHERE a IN ((SELECT 1) EXCEPT (SELECT 2),3)", 1064, "HY000")
		rejected(t, "SELECT * FROM t1 WHERE a IN (SELECT 1 EXCEPT ALL SELECT 2)", 1235, "0A000")
		t.Run("parenthesized EXCEPT ALL", func(t *testing.T) {
			rejected(t, "SELECT * FROM t1 WHERE a IN ((SELECT 1) EXCEPT ALL SELECT 2)", 1235, "0A000")
		})
	})
}

func TestSingleAndMarkOverPreparedMySQL(t *testing.T) {
	addr := longDataServer(t)
	c := joinClient(t, addr, "fixture", "fixture-only", "default")
	for _, q := range []string{
		"CREATE TABLE sm_outer(id INT PRIMARY KEY,g INT)",
		"INSERT INTO sm_outer VALUES(1,1),(2,2),(3,NULL)",
		"CREATE TABLE sm_inner(id INT PRIMARY KEY,g INT,v INT)",
		"INSERT INTO sm_inner VALUES(1,1,4),(2,1,NULL),(3,2,7)",
		"CREATE VIEW sm_view AS SELECT * FROM sm_outer",
	} {
		joinExec(t, c, q)
	}
	check := func(r *mysql.Result, err error, want any) {
		t.Helper()
		if err != nil {
			t.Fatal(err)
		}
		defer r.Close()
		if r.RowNumber() != 1 || len(r.Fields) != 2 {
			t.Fatalf("got fields %v and rows %v", r.Fields, r.Values)
		}
		value := r.Fields[0]
		mark := r.Fields[1]
		if string(value.Name) != "s" || value.Type != mysql.MYSQL_TYPE_LONG ||
			value.Flag != mysql.NUM_FLAG|mysql.BINARY_FLAG || value.Charset != 63 || value.ColumnLength != 32 || value.Decimal != 0 ||
			string(mark.Name) != "m" || mark.Type != mysql.MYSQL_TYPE_TINY ||
			mark.Flag != 0 || mark.Charset != 63 || mark.ColumnLength != 1 || mark.Decimal != 0 {
			t.Fatalf("unexpected scalar or mark metadata: %+v %+v", value, mark)
		}
		got, err := r.GetInt(0, 0)
		if err != nil || got != 4 {
			t.Fatalf("scalar = %d, %v", got, err)
		}
		actual, err := r.GetValue(0, 1)
		if err != nil || (actual == nil) != (want == nil) {
			t.Fatalf("mark = %v, want %v (%v)", actual, want, err)
		}
		if want != nil {
			number, err := r.GetInt(0, 1)
			if err != nil || number != want.(int64) {
				t.Fatalf("mark = %d, want %v (%v)", number, want, err)
			}
		}
	}
	query := "SELECT (SELECT v FROM sm_inner i WHERE i.g=o.g AND i.id<>2) AS s, " +
		"CAST(? AS SIGNED)>=ALL(SELECT v FROM sm_inner i WHERE i.g=o.g) AS m FROM sm_view o WHERE o.id=1"
	r, err := c.Execute(strings.Replace(query, "?", "3", 1))
	check(r, err, int64(0))
	stmt, err := c.Prepare(query)
	if err != nil {
		t.Fatal(err)
	}
	defer stmt.Close()
	r, err = stmt.Execute(3)
	check(r, err, int64(0))
	r, err = stmt.Execute(9)
	check(r, err, nil)

	joinExec(t, c, "PREPARE sm_text FROM '"+query+"'")
	defer joinExec(t, c, "DEALLOCATE PREPARE sm_text")
	joinExec(t, c, "SET @sm_arg=3")
	r, err = c.Execute("EXECUTE sm_text USING @sm_arg")
	check(r, err, int64(0))
	joinExec(t, c, "SET @sm_arg=9")
	r, err = c.Execute("EXECUTE sm_text USING @sm_arg")
	check(r, err, nil)

	joinExec(t, c, "BEGIN")
	joinExec(t, c, "DELETE FROM sm_inner WHERE id=2")
	r, err = stmt.Execute(9)
	check(r, err, int64(1))
	joinExec(t, c, "ROLLBACK")
	r, err = stmt.Execute(9)
	check(r, err, nil)

	multi := "SELECT (SELECT v FROM sm_inner i WHERE i.g=o.g) AS s FROM sm_view o WHERE id=1"
	assertMultiple := func(r *mysql.Result, err error) {
		t.Helper()
		if r != nil {
			r.Close()
		}
		var e *mysql.MyError
		if !errors.As(err, &e) || e.Code != 20101 || e.State != "HY000" ||
			!strings.Contains(e.Message, "scalar subquery returns more than 1 row") {
			t.Fatalf("expected execute-time cardinality error, got %v", err)
		}
	}
	r, err = c.Execute(multi)
	assertMultiple(r, err)
	multiStmt, err := c.Prepare(multi)
	if err != nil {
		t.Fatal(err)
	}
	defer multiStmt.Close()
	r, err = multiStmt.Execute()
	assertMultiple(r, err)
	joinExec(t, c, "PREPARE sm_multi FROM '"+multi+"'")
	defer joinExec(t, c, "DEALLOCATE PREPARE sm_multi")
	r, err = c.Execute("EXECUTE sm_multi")
	assertMultiple(r, err)

	for _, q := range []string{
		"CREATE ROLE sm_reader",
		"CREATE USER sm_user IDENTIFIED BY 'synthetic-user' DEFAULT ROLE sm_reader",
		"GRANT SELECT ON VIEW default.sm_view TO sm_reader",
		"GRANT SELECT ON TABLE default.sm_inner TO sm_reader",
	} {
		joinExec(t, c, q)
	}
	reader := joinClient(t, addr, "sys:sm_user", "synthetic-user", "")
	qualified := strings.NewReplacer("FROM sm_inner", "FROM default.sm_inner", "FROM sm_view", "FROM default.sm_view").Replace(query)
	rechecked, err := reader.Prepare(qualified)
	if err != nil {
		t.Fatal(err)
	}
	defer rechecked.Close()
	r, err = rechecked.Execute(3)
	check(r, err, int64(0))
	joinExec(t, c, "REVOKE SELECT ON TABLE default.sm_inner FROM sm_reader")
	r, err = rechecked.Execute(3)
	if r != nil {
		r.Close()
	}
	var revoked *mysql.MyError
	if !errors.As(err, &revoked) || revoked.Code != 20101 || revoked.State != "HY000" ||
		!strings.Contains(revoked.Message, "do not have privilege") {
		t.Fatalf("execute after source privilege revoked: %v", err)
	}

}

func TestGroupedSubqueriesOverPreparedMySQL(t *testing.T) {
	addr := longDataServer(t)
	c := joinClient(t, addr, "fixture", "fixture-only", "default")
	for _, q := range []string{
		"CREATE TABLE gh_outer(g INT NOT NULL,k INT NOT NULL,v INT NOT NULL)",
		"INSERT INTO gh_outer VALUES(1,1,1),(1,1,2),(1,2,1),(1,2,2),(1,2,3),(1,3,1)",
		"CREATE TABLE gh_inner(g2 INT NOT NULL,v INT)",
		"INSERT INTO gh_inner VALUES(1,1),(1,2),(1,3),(1,NULL)",
		"CREATE TABLE keys(id INT PRIMARY KEY,v INT NOT NULL)",
		"INSERT INTO keys VALUES (1,2),(2,3),(3,3)",
	} {
		joinExec(t, c, q)
	}
	const having = "SELECT g,k FROM gh_outer GROUP BY g,k HAVING COUNT(*) < ANY(SELECT v FROM gh_inner WHERE g2=gh_outer.g) ORDER BY k"
	const grouped = "SELECT o.k IN (SELECT v FROM gh_inner i WHERE i.g2=o.g) AS x,COUNT(*) AS n FROM gh_outer o GROUP BY x HAVING x=1 ORDER BY 1"
	read := func(t *testing.T, r *mysql.Result, err error) ([][]any, []mysql.Field) {
		t.Helper()
		if err != nil {
			t.Fatal(err)
		}
		defer r.Close()
		rows := make([][]any, r.RowNumber())
		fields := make([]mysql.Field, len(r.Fields))
		for j, f := range r.Fields {
			fields[j] = mysql.Field{Name: append([]byte(nil), f.Name...), Type: f.Type,
				Flag: f.Flag, Charset: f.Charset, ColumnLength: f.ColumnLength, Decimal: f.Decimal}
		}
		for i := range rows {
			rows[i] = make([]any, len(fields))
			for j := range fields {
				value, valueErr := r.GetValue(i, j)
				if valueErr != nil {
					t.Fatal(valueErr)
				}
				rows[i][j] = value
			}
		}
		return rows, fields
	}
	for _, tc := range []struct {
		name, query string
		want        [][]any
	}{
		{"having", having, [][]any{{int64(1), int64(1)}, {int64(1), int64(3)}}},
		{"group-key", grouped, [][]any{{int64(1), int64(6)}}},
		{"equivalent-group-key", strings.Replace(grouped, "GROUP BY x",
			"GROUP BY ((k)) IN (SELECT (i.v) FROM gh_inner i WHERE i.g2=(o.g))", 1),
			[][]any{{int64(1), int64(6)}}},
		{"qualified-ordinary-group", "SELECT `default`.gh_outer.v+1 AS x,COUNT(*) AS n FROM gh_outer GROUP BY v+1 ORDER BY 1",
			[][]any{{int64(2), int64(3)}, {int64(3), int64(2)}, {int64(4), int64(1)}}},
		{"constant-ordinary-group", "SELECT v+1 AS x,COUNT(*) AS n FROM gh_outer GROUP BY v+(2-1) HAVING v+(1+0)>1 ORDER BY v+(1+0)",
			[][]any{{int64(2), int64(3)}, {int64(3), int64(2)}, {int64(4), int64(1)}}},
		{"volatile-ordinary-group", "SELECT SLEEP(0)+v AS x,COUNT(*) AS n FROM gh_outer GROUP BY SLEEP(0)+v HAVING x>0 ORDER BY SLEEP(0)+v",
			[][]any{{int64(1), int64(3)}, {int64(2), int64(2)}, {int64(3), int64(1)}}},
		{"signed-cast-group", "SELECT v+1,COUNT(*) FROM keys GROUP BY v+CAST(1 AS SIGNED)",
			[][]any{{int64(3), int64(1)}, {int64(4), int64(2)}}},
		{"typed-folded-refs", "SELECT v+ABS(-2) AS x,COUNT(*) AS n FROM keys GROUP BY v+COALESCE(NULL,2) HAVING v+MOD(8,3)>0 ORDER BY v+(3&2)",
			[][]any{{int64(4), int64(1)}, {int64(5), int64(2)}}},
	} {
		t.Run(tc.name, func(t *testing.T) {
			normalize := func(rows [][]any) {
				// This exact input has no ORDER BY. Compare its multiset.
				if tc.name == "signed-cast-group" && len(rows) == 2 && reflect.DeepEqual(rows[0], tc.want[1]) {
					rows[0], rows[1] = rows[1], rows[0]
				}
			}
			r, err := c.Execute(tc.query)
			direct, fields := read(t, r, err)
			normalize(direct)
			if !reflect.DeepEqual(direct, tc.want) {
				t.Fatalf("text rows %v, want %v", direct, tc.want)
			}
			check := func(r *mysql.Result, err error) {
				t.Helper()
				rows, columns := read(t, r, err)
				normalize(rows)
				if !reflect.DeepEqual(rows, direct) || !reflect.DeepEqual(columns, fields) {
					t.Fatalf("rows %v fields %v, want %v and %v", rows, columns, direct, fields)
				}
			}
			joinExec(t, c, "PREPARE gh_statement FROM '"+tc.query+"'")
			defer joinExec(t, c, "DEALLOCATE PREPARE gh_statement")
			check(c.Execute("EXECUTE gh_statement"))
			stmt, err := c.Prepare(tc.query)
			if err != nil {
				t.Fatal(err)
			}
			defer stmt.Close()
			check(stmt.Execute())
		})
	}

	invalid := strings.Replace(having, "g2=gh_outer.g", "g2=gh_outer.v", 1)
	checkUngrouped := func(err error) {
		t.Helper()
		var e *mysql.MyError
		if !errors.As(err, &e) || e.Code != 20302 || e.State != "HY000" ||
			!strings.Contains(e.Message, "gh_outer.v") {
			t.Fatalf("expected ungrouped gh_outer.v, got %v", err)
		}
	}
	_, err := c.Execute(invalid)
	checkUngrouped(err)
	_, err = c.Execute("PREPARE gh_invalid FROM '" + invalid + "'")
	checkUngrouped(err)
	_, err = c.Prepare(invalid)
	checkUngrouped(err)

	for _, tc := range []struct {
		name, query, column string
	}{
		{"ordinary", "SELECT v+? AS x, COUNT(*) FROM gh_outer GROUP BY v+?", "v"},
		{"typed", "SELECT v+CAST(? AS SIGNED) AS x, COUNT(*) FROM gh_outer GROUP BY v+CAST(? AS SIGNED)", "v"},
		{"constant", "SELECT v+1 AS x, COUNT(*) FROM gh_outer GROUP BY v+?", "v"},
		{"mixed", "SELECT o.v+? AS y, o.k IN (SELECT v FROM gh_inner i WHERE i.g2=o.g) AS x, COUNT(*) FROM gh_outer o GROUP BY o.v+?,x", "o.v"},
		{"bare-set", "SELECT o.k IN (SELECT v FROM gh_inner i WHERE i.g2=o.g AND v>=?) AS x, COUNT(*) FROM gh_outer o GROUP BY o.k IN (SELECT v FROM gh_inner i WHERE i.g2=o.g AND v>=?) UNION ALL SELECT 0,0", "o.g"},
	} {
		t.Run("independent-parameters/"+tc.name, func(t *testing.T) {
			check := func(err error) {
				t.Helper()
				var e *mysql.MyError
				if !errors.As(err, &e) || e.Code != 20302 || e.State != "HY000" ||
					!strings.Contains(e.Message, tc.column) || !strings.Contains(e.Message, "GROUP BY") {
					t.Fatalf("expected ungrouped %s at prepare, got %v", tc.column, err)
				}
			}
			_, err := c.Execute("PREPARE gh_invalid FROM '" + tc.query + "'")
			check(err)
			_, err = c.Prepare(tc.query)
			check(err)
		})
	}
	for _, group := range []string{"1", "x", "v"} {
		t.Run("rebind-group-"+group, func(t *testing.T) {
			q := "SELECT v+? AS x, COUNT(*) AS n FROM gh_outer GROUP BY " + group + " ORDER BY 1"
			stmt, err := c.Prepare(q)
			if err != nil {
				t.Fatal(err)
			}
			defer stmt.Close()
			if stmt.ParamNum() != 1 {
				t.Fatalf("want one parameter, got %d", stmt.ParamNum())
			}
			joinExec(t, c, "PREPARE gh_rebind FROM '"+q+"'")
			defer joinExec(t, c, "DEALLOCATE PREPARE gh_rebind")
			for _, value := range []int64{1, 9, 1} {
				argument := strconv.FormatInt(value, 10)
				joinExec(t, c, "SET @gh_argument="+argument)
				r, err := c.Execute(strings.Replace(q, "?", argument, 1))
				direct, fields := read(t, r, err)
				want := [][]any{{value + 1, int64(3)}, {value + 2, int64(2)}, {value + 3, int64(1)}}
				if !reflect.DeepEqual(direct, want) {
					t.Fatalf("argument %d text rows %v, want %v", value, direct, want)
				}
				check := func(r *mysql.Result, err error) {
					t.Helper()
					rows, columns := read(t, r, err)
					if !reflect.DeepEqual(rows, want) || !reflect.DeepEqual(columns, fields) {
						t.Fatalf("argument %d got rows %v fields %v, want %v and %v",
							value, rows, columns, want, fields)
					}
				}
				check(c.Execute("EXECUTE gh_rebind USING @gh_argument"))
				check(stmt.Execute(value))
			}
		})
	}

	parameterized := strings.Replace(having, "g2=gh_outer.g", "g2=gh_outer.g AND v>=?", 1)
	stmt, err := c.Prepare(parameterized)
	if err != nil {
		t.Fatal(err)
	}
	defer stmt.Close()
	joinExec(t, c, "PREPARE gh_parameter FROM '"+parameterized+"'")
	defer joinExec(t, c, "DEALLOCATE PREPARE gh_parameter")
	checkEach := func(argument string, want [][]any) {
		t.Helper()
		joinExec(t, c, "SET @gh_argument="+argument)
		directResult, err := c.Execute(strings.Replace(parameterized, "?", argument, 1))
		direct, fields := read(t, directResult, err)
		if !reflect.DeepEqual(direct, want) {
			t.Fatalf("argument %s rows %v, want %v", argument, direct, want)
		}
		sqlResult, err := c.Execute("EXECUTE gh_parameter USING @gh_argument")
		rows, columns := read(t, sqlResult, err)
		if !reflect.DeepEqual(rows, direct) || !reflect.DeepEqual(columns, fields) {
			t.Fatalf("SQL EXECUTE argument %s returned %v, %v", argument, rows, columns)
		}
		binaryResult, err := stmt.Execute(argument)
		rows, columns = read(t, binaryResult, err)
		if !reflect.DeepEqual(rows, direct) || !reflect.DeepEqual(columns, fields) {
			t.Fatalf("binary EXECUTE argument %s returned %v, %v", argument, rows, columns)
		}
	}
	two := [][]any{{int64(1), int64(1)}, {int64(1), int64(3)}}
	empty := [][]any{}
	checkEach("2", two)
	checkEach("9", empty)
	joinExec(t, c, "BEGIN")
	joinExec(t, c, "INSERT INTO gh_inner VALUES(1,9)")
	checkEach("9", [][]any{{int64(1), int64(1)}, {int64(1), int64(2)}, {int64(1), int64(3)}})
	joinExec(t, c, "ROLLBACK")
	checkEach("9", empty)
	joinExec(t, c, "CREATE TEMPORARY TABLE gh_inner(g2 INT NOT NULL,v INT)")
	checkEach("2", empty)
	joinExec(t, c, "DROP TABLE gh_inner")
	checkEach("2", two)

	for _, q := range []string{
		"CREATE ROLE gh_reader",
		"CREATE USER gh_user IDENTIFIED BY 'synthetic-user' DEFAULT ROLE gh_reader",
		"GRANT SELECT ON TABLE default.gh_outer TO gh_reader",
		"GRANT SELECT ON TABLE default.gh_inner TO gh_reader",
	} {
		joinExec(t, c, q)
	}
	reader := joinClient(t, addr, "sys:gh_user", "synthetic-user", "")
	qualified := strings.NewReplacer("FROM gh_outer", "FROM default.gh_outer",
		"FROM gh_inner", "FROM default.gh_inner").Replace(having)
	authorized, err := reader.Prepare(qualified)
	if err != nil {
		t.Fatal(err)
	}
	defer authorized.Close()
	joinExec(t, reader, "PREPARE gh_authorized FROM '"+qualified+"'")
	defer joinExec(t, reader, "DEALLOCATE PREPARE gh_authorized")
	r, err := authorized.Execute()
	rows, _ := read(t, r, err)
	if !reflect.DeepEqual(rows, two) {
		t.Fatalf("authorized query returned %v, want %v", rows, two)
	}
	joinExec(t, c, "REVOKE SELECT ON TABLE default.gh_inner FROM gh_reader")
	checkRevoked := func(r *mysql.Result, err error) {
		t.Helper()
		if r != nil {
			r.Close()
		}
		var e *mysql.MyError
		if !errors.As(err, &e) || e.Code != 20101 || e.State != "HY000" ||
			!strings.Contains(e.Message, "do not have privilege") {
			t.Fatalf("execute after source privilege revoked: %v", err)
		}
	}
	checkRevoked(reader.Execute("EXECUTE gh_authorized"))
	checkRevoked(authorized.Execute())
}

func TestDependentSubqueriesOverMySQL(t *testing.T) {
	addr := longDataServer(t)
	c := joinClient(t, addr, "fixture", "fixture-only", "default")
	for _, q := range []string{
		"CREATE TABLE dep_o(id INT PRIMARY KEY,k INT,t INT)",
		"INSERT INTO dep_o VALUES(1,1,5),(2,1,5),(3,1,9),(4,2,4),(5,3,7),(6,NULL,5),(7,4,5)",
		"CREATE TABLE dep_i(id INT PRIMARY KEY,k INT,v INT)",
		"INSERT INTO dep_i VALUES(11,1,3),(12,1,5),(13,1,5),(14,1,NULL),(15,2,8),(16,NULL,2),(17,4,NULL)",
		"CREATE VIEW dep_o_view AS SELECT * FROM dep_o",
		"CREATE TABLE dep_j(id INT PRIMARY KEY)",
		"INSERT INTO dep_j VALUES(11),(12),(15)",
	} {
		joinExec(t, c, q)
	}
	checkFields := func(t *testing.T, got, want []*mysql.Field) {
		t.Helper()
		if len(got) != len(want) {
			t.Fatalf("field count got %d, want %d", len(got), len(want))
		}
		for i := range got {
			g, w := got[i], want[i]
			if string(g.Name) != string(w.Name) || g.Type != w.Type || g.Flag != w.Flag ||
				g.Decimal != w.Decimal || g.Charset != w.Charset || g.ColumnLength != w.ColumnLength {
				t.Fatalf("field %d got %+v, want %+v", i, g, w)
			}
		}
	}
	check := func(t *testing.T, r *mysql.Result, err error, want []any) {
		t.Helper()
		if err != nil {
			t.Fatal(err)
		}
		defer r.Close()
		if len(r.Fields) != 2 || r.RowNumber() != len(want) {
			t.Fatalf("got fields %v and rows %v, want id plus %v", r.Fields, r.Values, want)
		}
		for i, w := range want {
			id, err := r.GetInt(i, 0)
			if err != nil || id != int64(i+1) {
				t.Fatalf("row %d id got %d (%v)", i, id, err)
			}
			value, err := r.GetValue(i, 1)
			if err != nil {
				t.Fatal(err)
			}
			if w != nil {
				value, err = r.GetInt(i, 1)
				if err != nil {
					t.Fatal(err)
				}
			}
			if err != nil {
				t.Fatal(err)
			}
			if value != w {
				t.Fatalf("row %d got %v, want %v", i, value, w)
			}
		}
	}
	for _, tc := range []struct {
		name, query string
		want        []any
	}{
		{"mixed", "SELECT o.id,(SELECT COUNT(*) FROM dep_i i WHERE i.k=o.k AND i.v<o.t) AS v FROM dep_o_view o ORDER BY o.id",
			[]any{int64(1), int64(1), int64(3), int64(0), int64(0), int64(0), int64(0)}},
		{"range", "SELECT o.id,(SELECT COUNT(*) FROM dep_i i WHERE i.v<o.t) AS v FROM (SELECT * FROM dep_o) o ORDER BY o.id",
			[]any{int64(2), int64(2), int64(5), int64(2), int64(4), int64(2), int64(2)}},
		{"group", "WITH src AS (SELECT * FROM dep_o) SELECT o.id,(SELECT COUNT(*) FROM dep_i i WHERE i.k=o.k GROUP BY i.k HAVING COUNT(*)>1) AS v FROM src o ORDER BY o.id",
			[]any{int64(4), int64(4), int64(4), nil, nil, nil, nil}},
		{"outer-grouped-having", "SELECT o.k AS id,COUNT(*) AS v FROM dep_o o GROUP BY o.k HAVING o.k < (SELECT MAX(i.v) FROM dep_i i WHERE i.k=o.k) ORDER BY o.k",
			[]any{int64(3), int64(1)}},
		{"join-slice", "SELECT o.id,(SELECT i.id FROM dep_i i JOIN dep_j j ON j.id=i.id WHERE i.k=o.k AND i.v<o.t ORDER BY j.id DESC LIMIT 1) AS v FROM dep_o o ORDER BY o.id",
			[]any{int64(11), int64(11), int64(12), nil, nil, nil, nil}},
		{"mark", "SELECT o.id,o.t>ALL(SELECT i.v FROM dep_i i WHERE i.k=o.k AND i.id<>o.id) AS v FROM dep_o o ORDER BY o.id",
			[]any{int64(0), int64(0), nil, int64(0), int64(1), int64(1), nil}},
		{"mark-any", "SELECT o.id,o.t>ANY(SELECT i.v FROM dep_i i WHERE i.k=o.k) AS v FROM dep_o o ORDER BY o.id",
			[]any{int64(1), int64(1), int64(1), int64(0), int64(0), int64(0), nil}},
	} {
		t.Run(tc.name, func(t *testing.T) {
			direct, err := c.Execute(tc.query)
			if err != nil {
				t.Fatal(err)
			}
			fields := make([]*mysql.Field, len(direct.Fields))
			for i, field := range direct.Fields {
				fieldCopy := *field
				fieldCopy.Name = append([]byte(nil), field.Name...)
				fields[i] = &fieldCopy
			}
			check(t, direct, nil, tc.want)
			stmt, err := c.Prepare(tc.query)
			if err != nil {
				t.Fatal(err)
			}
			defer stmt.Close()
			if stmt.ParamNum() != 0 || stmt.ColumnNum() != 2 {
				t.Fatalf("prepared with %d parameters and %d columns", stmt.ParamNum(), stmt.ColumnNum())
			}
			preparedFields, err := stmt.GetColumnFields()
			if err != nil {
				t.Fatal(err)
			}
			checkFields(t, preparedFields, fields)
			joinExec(t, c, "PREPARE dep_stmt FROM '"+tc.query+"'")
			defer joinExec(t, c, "DEALLOCATE PREPARE dep_stmt")
			for _, execute := range []func() (*mysql.Result, error){
				func() (*mysql.Result, error) { return c.Execute("EXECUTE dep_stmt") },
				func() (*mysql.Result, error) { return stmt.Execute() },
			} {
				r, err := execute()
				if err != nil {
					t.Fatal(err)
				}
				checkFields(t, r.Fields, fields)
				check(t, r, nil, tc.want)
			}
		})
	}
	multi := "SELECT (SELECT i.v FROM dep_i i WHERE i.k=o.k AND i.v<o.t) FROM dep_o o WHERE o.id=3"
	assertCardinality := func(r *mysql.Result, err error) {
		t.Helper()
		if r != nil {
			r.Close()
		}
		var e *mysql.MyError
		if !errors.As(err, &e) || e.Code != 20101 || e.State != "HY000" ||
			!strings.Contains(e.Message, "scalar subquery returns more than 1 row") {
			t.Fatalf("expected execute-time cardinality error, got %v", err)
		}
	}
	t.Run("single-runtime-cardinality", func(t *testing.T) {
		for _, sql := range []string{
			"CREATE TABLE a(id INT PRIMARY KEY, k INT)",
			"CREATE TABLE b(id INT PRIMARY KEY, k INT)",
			"CREATE TABLE d(k INT, v INT)",
			"INSERT INTO a VALUES (1,10),(2,20),(3,10),(4,NULL)",
			"INSERT INTO b VALUES (1,20),(2,10),(3,20),(4,10)",
			"INSERT INTO d VALUES (10,7),(20,9)",
		} {
			joinExec(t, c, sql)
		}
		const single = "SELECT (SELECT v FROM d WHERE d.k=a.k) FROM a WHERE a.id=1"
		for _, tc := range []struct {
			sql  string
			rows [][]any
		}{
			{"SELECT a.id,(SELECT v FROM d WHERE d.k=a.k) AS x,(SELECT v FROM d WHERE d.k=b.k) AS y FROM a JOIN b ON a.id=b.id ORDER BY a.id", [][]any{{1, 7, 9}, {2, 9, 7}, {3, 7, 9}, {4, nil, 7}}},
			{single, [][]any{{7}}},
		} {
			stmt, err := c.Prepare(tc.sql)
			if err != nil {
				t.Fatal(err)
			}
			defer stmt.Close()
			fields, err := stmt.GetColumnFields()
			if err != nil {
				t.Fatal(err)
			}
			joinExec(t, c, "PREPARE runtime_single FROM '"+tc.sql+"'")
			run := []func() (*mysql.Result, error){
				func() (*mysql.Result, error) { return c.Execute(tc.sql) },
				func() (*mysql.Result, error) { return c.Execute("EXECUTE runtime_single") },
				func() (*mysql.Result, error) { return stmt.Execute() },
			}
			verify := func(rows [][]any) {
				t.Helper()
				for route, exec := range run {
					r, err := exec()
					if err != nil {
						t.Fatalf("route %d: %v", route, err)
					}
					defer r.Close()
					checkFields(t, r.Fields, fields)
					if r.RowNumber() != len(rows) || len(r.Fields) != len(rows[0]) {
						t.Fatalf("route %d: %v", route, r.Values)
					}
					for i, row := range rows {
						for j, want := range row {
							got, err := r.GetValue(i, j)
							if err != nil || (want == nil) != (got == nil) {
								t.Fatalf("route %d [%d,%d]: %v, %v", route, i, j, got, err)
							}
							if want != nil {
								v, err := r.GetInt(i, j)
								if err != nil || v != int64(want.(int)) {
									t.Fatalf("route %d [%d,%d]: %v, want %v (%v)", route, i, j, v, want, err)
								}
							}
						}
					}
				}
			}
			verify(tc.rows)
			if tc.sql == single {
				joinExec(t, c, "INSERT INTO d VALUES(10,8)")
				for _, exec := range run {
					assertCardinality(exec())
				}
				joinExec(t, c, "DELETE FROM d WHERE k=10")
				verify([][]any{{nil}})
				joinExec(t, c, "INSERT INTO d VALUES(10,NULL)")
				verify([][]any{{nil}})
				joinExec(t, c, "UPDATE d SET v=7 WHERE k=10")
				verify(tc.rows)
			}
			joinExec(t, c, "DEALLOCATE PREPARE runtime_single")
		}
	})
	assertCardinality(c.Execute(multi))
	binaryMulti, err := c.Prepare(multi)
	if err != nil {
		t.Fatal(err)
	}
	defer binaryMulti.Close()
	assertCardinality(binaryMulti.Execute())
	joinExec(t, c, "PREPARE dep_multi FROM '"+multi+"'")
	defer joinExec(t, c, "DEALLOCATE PREPARE dep_multi")
	assertCardinality(c.Execute("EXECUTE dep_multi"))

	query := "SELECT o.id,(SELECT i.id FROM dep_i i WHERE i.k=o.k AND i.v IS NOT NULL " +
		"ORDER BY i.v DESC,i.id DESC LIMIT ? OFFSET ?) AS v FROM dep_o o ORDER BY o.id"
	stmt, err := c.Prepare(query)
	if err != nil {
		t.Fatal(err)
	}
	defer stmt.Close()
	if stmt.ParamNum() != 2 {
		t.Fatalf("want two parameters, got %d", stmt.ParamNum())
	}
	joinExec(t, c, "PREPARE dep_slice FROM '"+query+"'")
	defer joinExec(t, c, "DEALLOCATE PREPARE dep_slice")
	for _, offset := range []int64{1, 0, 1, 9223372036854775807} {
		want := make([]any, 7)
		switch offset {
		case 0:
			copy(want, []any{int64(13), int64(13), int64(13), int64(15)})
		case 1:
			copy(want, []any{int64(12), int64(12), int64(12)})
		}
		joinExec(t, c, "SET @dep_n=1")
		joinExec(t, c, "SET @dep_off="+strconv.FormatInt(offset, 10))
		r, err := stmt.Execute(int64(1), offset)
		check(t, r, err, want)
		r, err = c.Execute("EXECUTE dep_slice USING @dep_n,@dep_off")
		check(t, r, err, want)
	}
}

var dependentBindingFixture = []string{
	"CREATE TABLE po(oid INT PRIMARY KEY,k INT,t INT);",
	"CREATE TABLE pi(iid INT PRIMARY KEY,k INT,v INT);",
	"INSERT INTO po VALUES (1,1,5),(2,1,5),(3,1,9),(4,2,4),(5,3,7),(6,NULL,5),(7,4,5);",
	"INSERT INTO pi VALUES (11,1,3),(12,1,5),(13,1,5),(14,1,NULL),(15,2,8),(16,NULL,2),(17,4,NULL);",
}

func TestDependentBindingOverMySQL(t *testing.T) {
	check := func(t *testing.T, r *mysql.Result, err error, firstID int64, want []any, checkFields func([]*mysql.Field)) {
		t.Helper()
		if err != nil {
			t.Fatal(err)
		}
		defer r.Close()
		checkFields(r.Fields)
		if r.RowNumber() != len(want) {
			t.Fatalf("rows = %v, want %v", r.Values, want)
		}
		for i, wantValue := range want {
			id, err := r.GetInt(i, 0)
			if err != nil || id != firstID+int64(i) {
				t.Fatalf("row %d oid = %d (%v)", i, id, err)
			}
			value, err := r.GetValue(i, 1)
			if err == nil && value != nil {
				value, err = r.GetInt(i, 1)
			}
			if err != nil || value != wantValue {
				t.Errorf("row %d x = %v (%v), want %v", i, value, err, wantValue)
			}
		}
	}
	type bindingCase struct {
		name, query string
		values      []any
	}
	for _, group := range []struct {
		name    string
		inserts []string
		firstID int64
		typ     uint8
		width   uint32
		cases   []bindingCase
	}{
		{"a", []string{"INSERT INTO po VALUES (8,9,2000000000);", "INSERT INTO pi VALUES (18,9,2000000000);"}, 8, mysql.MYSQL_TYPE_LONGLONG, 64, []bindingCase{
			{"a1", "SELECT o.oid,(SELECT i.v+o.t FROM pi i WHERE i.k=o.k LIMIT 1) AS x FROM po o WHERE o.oid=8;", []any{int64(4000000000)}},
			{"a2", "SELECT o.oid,(SELECT i.v+i.v FROM pi i WHERE i.k=o.k LIMIT 1) AS x FROM po o WHERE o.oid=8;", []any{int64(4000000000)}},
			{"a3", "SELECT o.oid,(SELECT i.v*o.t FROM pi i WHERE i.k=o.k LIMIT 1) AS x FROM po o WHERE o.oid=8;", []any{int64(4000000000000000000)}},
			{"a4", "SELECT o.oid,(SELECT i.v-o.t FROM pi i WHERE i.k=o.k LIMIT 1) AS x FROM po o WHERE o.oid=8;", []any{int64(0)}},
		}},
		{"a5", []string{"INSERT INTO po VALUES (8,9,-2000000000);", "INSERT INTO pi VALUES (18,9,2000000000);"}, 8, mysql.MYSQL_TYPE_LONGLONG, 64, []bindingCase{
			{"a5", "SELECT o.oid,(SELECT i.v-o.t FROM pi i WHERE i.k=o.k LIMIT 1) AS x FROM po o WHERE o.oid=8;", []any{int64(4000000000)}},
		}},
		{"b", []string{
			"CREATE TABLE pdec(k DECIMAL(20,2),v INT)",
			"INSERT INTO pdec VALUES(1.00,8),(1.01,0),(2.00,5),(NULL,1)",
		}, 1, mysql.MYSQL_TYPE_LONG, 32, []bindingCase{
			{"b1", "SELECT o.oid,(SELECT DISTINCT i.v FROM pi i WHERE i.k=o.k ORDER BY i.v DESC LIMIT 1 OFFSET 1) AS x FROM po o ORDER BY o.oid;", []any{int64(3), int64(3), int64(3), nil, nil, nil, nil}},
			{"b2", "SELECT o.oid,(SELECT DISTINCT i.v FROM pi i WHERE i.k=o.k ORDER BY i.v LIMIT 1) AS x FROM po o ORDER BY o.oid;", []any{nil, nil, nil, int64(8), nil, nil, nil}},
			{"b3", "SELECT o.oid,(SELECT DISTINCT i.v FROM pi i WHERE i.v<o.t ORDER BY i.v LIMIT 1) AS x FROM po o ORDER BY o.oid;", []any{int64(2), int64(2), int64(2), int64(2), int64(2), int64(2), int64(2)}},
			{"b4", "SELECT o.oid,(SELECT DISTINCT i.v FROM pi i WHERE i.k=o.k AND i.v<=o.t ORDER BY i.v LIMIT 1) AS x FROM po o ORDER BY o.oid;", []any{int64(3), int64(3), int64(3), nil, nil, nil, nil}},
			{"expression-both-sides", "SELECT o.oid,(SELECT DISTINCT i.v AS chosen FROM pi i WHERE i.k+1=o.k+1 ORDER BY chosen LIMIT 1) AS x FROM po o ORDER BY o.oid;", []any{nil, nil, nil, int64(8), nil, nil, nil}},
			{"expression-reversed-offset", "SELECT o.oid,(SELECT DISTINCT i.v FROM pi i WHERE o.k=i.k+0 ORDER BY 1 LIMIT 1 OFFSET 1) AS x FROM po o ORDER BY o.oid;", []any{int64(3), int64(3), int64(3), nil, nil, nil, nil}},
			{"expression-range", "SELECT o.oid,(SELECT DISTINCT i.v FROM pi i WHERE i.k+1<o.k AND i.v IS NOT NULL ORDER BY i.v LIMIT 1) AS x FROM po o ORDER BY o.oid;", []any{nil, nil, nil, nil, int64(3), nil, int64(3)}},
			{"cross-level", "SELECT o.oid,(SELECT (SELECT MIN(j.v) FROM pi j WHERE j.k=o.k AND j.v=i.v) FROM pi i WHERE i.k=o.k ORDER BY i.v DESC LIMIT 1) AS x FROM po o ORDER BY o.oid", []any{int64(5), int64(5), int64(5), int64(8), nil, nil, nil}},
			{"cross-level-group", "SELECT o.oid,(SELECT (SELECT MIN(j.v) FROM pi j WHERE j.k=o.k GROUP BY j.k HAVING COUNT(*)>1) FROM pi i WHERE i.k=o.k LIMIT 1) AS x FROM po o ORDER BY o.oid", []any{int64(3), int64(3), int64(3), nil, nil, nil, nil}},
			{"cross-level-local-join", "SELECT o.oid,(SELECT (SELECT MAX(j.v) FROM pi j JOIN pi h ON j.k=h.k WHERE j.k=o.k AND h.v=i.v) FROM pi i WHERE i.k=o.k AND i.v IS NOT NULL ORDER BY i.v LIMIT 1) AS x FROM po o ORDER BY o.oid", []any{int64(5), int64(5), int64(5), int64(8), nil, nil, nil}},
			{"mixed-exact-equality", "SELECT o.oid,(SELECT MIN(i.v) FROM pdec i WHERE i.k=o.k) AS x FROM po o ORDER BY o.oid", []any{int64(8), int64(8), int64(8), int64(5), nil, nil, nil}},
			{"correlated-union", "SELECT o.oid,(SELECT i.v FROM pi i WHERE i.k=o.k AND i.v IS NOT NULL UNION SELECT j.v FROM pi j WHERE j.k=o.k AND j.v IS NOT NULL ORDER BY v LIMIT 1) AS x FROM po o ORDER BY o.oid", []any{int64(3), int64(3), int64(3), int64(8), nil, nil, nil}},
			{"filtered-derived-source", "SELECT o.oid,(SELECT MIN(d.v) FROM (SELECT k,v FROM pi WHERE v>=5) d WHERE d.k=o.k) AS x FROM po o ORDER BY o.oid", []any{int64(5), int64(5), int64(5), int64(8), nil, nil, nil}},
			{"correlated-union-derived", "SELECT o.oid,(SELECT i.v FROM (SELECT k,v FROM pi) i WHERE i.k=o.k AND i.v IS NOT NULL UNION SELECT j.v FROM pi j WHERE j.k=o.k AND j.v IS NOT NULL ORDER BY v LIMIT 1) AS x FROM po o ORDER BY o.oid", []any{int64(3), int64(3), int64(3), int64(8), nil, nil, nil}},
			{"union-all-source", "SELECT o.oid,(SELECT MIN(d.v) FROM (SELECT k,v FROM pi UNION ALL SELECT k,v FROM pi) d WHERE d.k+0=o.k) AS x FROM po o ORDER BY o.oid", []any{int64(3), int64(3), int64(3), int64(8), nil, nil, nil}},
			{"disjunctive-filter", "SELECT o.oid,(SELECT MIN(i.v) FROM pi i WHERE i.k=o.k OR i.v=o.k) AS x FROM po o ORDER BY o.oid", []any{int64(3), int64(3), int64(3), int64(2), int64(3), nil, nil}},
			{"cross-join-primary-key", "SELECT o.oid,(SELECT MIN(a.k) FROM po a CROSS JOIN pi i WHERE a.oid=o.oid) AS x FROM po o ORDER BY o.oid", []any{int64(1), int64(1), int64(1), int64(2), int64(3), nil, int64(4)}},
			{"connected-comma-sources", "SELECT o.oid,(SELECT MIN(i.v) FROM pi i,pi j,pi h WHERE i.iid=j.iid AND j.iid=h.iid AND h.v>=0 AND i.k=o.k) AS x FROM po o ORDER BY o.oid", []any{int64(3), int64(3), int64(3), int64(8), nil, nil, nil}},
			{"projection-only", "SELECT o.oid,(SELECT o.k) AS x FROM po o ORDER BY o.oid", []any{int64(1), int64(1), int64(1), int64(2), int64(3), nil, int64(4)}},
			{"projection-through-intermediate", "SELECT o.oid,(SELECT (SELECT o.k) FROM pi LIMIT 1) AS x FROM po o ORDER BY o.oid", []any{int64(1), int64(1), int64(1), int64(2), int64(3), nil, int64(4)}},
			{"root-qualified", "SELECT DISTINCT i.k AS oid,i.v AS x FROM pi i WHERE i.k=1 AND i.v IS NOT NULL ORDER BY i.v LIMIT 1", []any{int64(3)}},
			{"root-short", "SELECT DISTINCT i.k AS oid,v AS x FROM pi i WHERE i.k=1 AND i.v IS NOT NULL ORDER BY i.v LIMIT 1", []any{int64(3)}},
		}},
	} {
		t.Run(group.name, func(t *testing.T) {
			c := joinClient(t, longDataServer(t), "fixture", "fixture-only", "default")
			for _, sql := range dependentBindingFixture {
				joinExec(t, c, sql)
			}
			for _, sql := range group.inserts {
				joinExec(t, c, sql)
			}
			for _, tc := range group.cases {
				t.Run(tc.name, func(t *testing.T) {
					for _, entry := range []string{"text", "sql-prepare", "binary-prepare"} {
						t.Run(entry, func(t *testing.T) {
							checkFields := func(fields []*mysql.Field) {
								t.Helper()
								if len(fields) != 2 {
									t.Errorf("column count = %d, want 2", len(fields))
									return
								}
								for i, wantName := range []string{"oid", "x"} {
									wantType, wantWidth := uint8(mysql.MYSQL_TYPE_LONG), uint32(32)
									if i == 1 {
										wantType, wantWidth = group.typ, group.width
									}
									f := fields[i]
									if string(f.Name) != wantName || f.Type != wantType ||
										f.Flag != mysql.NUM_FLAG|mysql.BINARY_FLAG || f.Charset != 63 ||
										f.ColumnLength != wantWidth || f.Decimal != 0 {
										t.Errorf("column %d = %+v, want %s signed type %d width %d scale 0",
											i, f, wantName, wantType, wantWidth)
									}
								}
							}
							var r *mysql.Result
							var err error
							switch entry {
							case "text":
								r, err = c.Execute(tc.query)
							case "sql-prepare":
								joinExec(t, c, "PREPARE bind_fixture FROM '"+tc.query+"'")
								defer joinExec(t, c, "DEALLOCATE PREPARE bind_fixture")
								r, err = c.Execute("EXECUTE bind_fixture")
							case "binary-prepare":
								stmt, prepErr := c.Prepare(tc.query)
								if prepErr != nil {
									t.Fatalf("prepare: %v", prepErr)
								}
								defer stmt.Close()
								if stmt.ParamNum() != 0 || stmt.ColumnNum() != 2 {
									t.Errorf("prepare has %d parameters and %d columns", stmt.ParamNum(), stmt.ColumnNum())
								}
								meta, metaErr := stmt.GetColumnFields()
								if metaErr != nil {
									t.Error(metaErr)
								} else {
									checkFields(meta)
								}
								r, err = stmt.Execute()
							}
							check(t, r, err, group.firstID, tc.values, checkFields)
						})
					}
				})
			}
		})
	}
}

func TestDependentBindingRebindAndErrorsOverMySQL(t *testing.T) {
	c := joinClient(t, longDataServer(t), "fixture", "fixture-only", "default")
	for _, sql := range dependentBindingFixture {
		joinExec(t, c, sql)
	}
	joinExec(t, c, "INSERT INTO po VALUES (8,9,2000000000),(9,10,-2000000000)")
	joinExec(t, c, "INSERT INTO pi VALUES (18,9,2000000000),(19,10,-2147483648)")

	t.Run("rebind-expression", func(t *testing.T) {
		const head = "SELECT (SELECT DISTINCT i.v FROM pi i WHERE i.k+"
		const tail = "=o.k AND i.v IS NOT NULL ORDER BY i.v LIMIT 1) AS x FROM po o WHERE o.oid=4"
		query := head + "?" + tail
		stmt, err := c.Prepare(query)
		if err != nil {
			t.Fatal(err)
		}
		defer stmt.Close()
		if stmt.ParamNum() != 1 || stmt.ColumnNum() != 1 {
			t.Fatalf("prepare has %d parameters and %d columns", stmt.ParamNum(), stmt.ColumnNum())
		}
		metadata, err := stmt.GetColumnFields()
		if err != nil {
			t.Fatal(err)
		}
		field := metadata[0]
		if string(field.Name) != "x" || field.Type != mysql.MYSQL_TYPE_LONG ||
			field.Flag != mysql.NUM_FLAG|mysql.BINARY_FLAG ||
			field.Charset != 63 || field.ColumnLength != 32 || field.Decimal != 0 {
			t.Fatalf("prepare column = %+v, want signed nullable INT x", field)
		}
		joinExec(t, c, "PREPARE bind_expr FROM '"+query+"'")
		defer joinExec(t, c, "DEALLOCATE PREPARE bind_expr")

		for _, tc := range []struct {
			sql         string
			value, want any
		}{
			{"0", int64(0), int64(8)},
			{"1", int64(1), int64(3)},
			{"NULL", nil, nil},
			{"0", int64(0), int64(8)},
		} {
			check := func(entry string, res *mysql.Result, err error) {
				t.Helper()
				if err != nil {
					t.Fatalf("%s %s: %v", entry, tc.sql, err)
				}
				defer res.Close()
				if res.RowNumber() != 1 || len(res.Fields) != 1 {
					t.Fatalf("%s %s: rows %v, columns %v", entry, tc.sql, res.Values, res.Fields)
				}
				if actual := res.Fields[0]; string(actual.Name) != string(field.Name) ||
					actual.Type != field.Type || actual.Flag != field.Flag ||
					actual.ColumnLength != field.ColumnLength ||
					actual.Charset != field.Charset || actual.Decimal != field.Decimal {
					t.Errorf("%s %s: result field %+v, want %+v", entry, tc.sql, actual, field)
				}
				got, err := res.GetValue(0, 0)
				if err == nil && got != nil {
					got, err = res.GetInt(0, 0)
				}
				if err != nil || got != tc.want {
					t.Errorf("%s %s: got %v (%v), want %v", entry, tc.sql, got, err, tc.want)
				}
			}
			joinExec(t, c, "SET @bind_delta="+tc.sql)
			result, err := c.Execute(head + tc.sql + tail)
			check("text", result, err)
			result, err = c.Execute("EXECUTE bind_expr USING @bind_delta")
			check("SQL execute", result, err)
			result, err = stmt.Execute(tc.value)
			check("binary execute", result, err)
		}
	})

	t.Run("rebind", func(t *testing.T) {
		const projection = "SELECT (SELECT DISTINCT i.v+o.t AS s FROM pi i WHERE i.k=o.k ORDER BY s DESC"
		const tail = ") AS x FROM po o WHERE o.oid="
		const prepared = projection + " LIMIT ? OFFSET ?" + tail + "?"
		stmt, err := c.Prepare(prepared)
		if err != nil {
			t.Fatal(err)
		}
		defer stmt.Close()
		if stmt.ParamNum() != 3 || stmt.ColumnNum() != 1 {
			t.Fatalf("prepare has %d parameters and %d columns", stmt.ParamNum(), stmt.ColumnNum())
		}
		meta, err := stmt.GetColumnFields()
		if err != nil {
			t.Fatal(err)
		}
		checkField := func(fields []*mysql.Field) {
			t.Helper()
			if len(fields) != 1 {
				t.Fatalf("fields = %v", fields)
			}
			f := fields[0]
			if string(f.Name) != "x" || f.Type != mysql.MYSQL_TYPE_LONGLONG ||
				f.Flag != mysql.NUM_FLAG|mysql.BINARY_FLAG || f.ColumnLength != 64 ||
				f.Decimal != 0 || f.Charset != 63 {
				t.Errorf("field = %+v, want signed nullable BIGINT x", f)
			}
		}
		checkField(meta)
		joinExec(t, c, "PREPARE bind_slice FROM '"+prepared+"'")
		defer joinExec(t, c, "DEALLOCATE PREPARE bind_slice")
		for _, tc := range []struct {
			limit, offset, id int64
			want              any
		}{
			{1, 0, 1, int64(10)},
			{1, 0, 8, int64(4000000000)},
			{1, 0, 9, int64(-4147483648)},
			{1, 1, 1, int64(8)},
			{1, 2, 1, nil},
			{0, 0, 8, nil},
			{1, 9223372036854775807, 8, nil},
			{1, 0, 5, nil},
			{1, 0, 1, int64(10)},
		} {
			limit := strconv.FormatInt(tc.limit, 10)
			offset := strconv.FormatInt(tc.offset, 10)
			id := strconv.FormatInt(tc.id, 10)
			joinExec(t, c, "SET @bind_l="+limit+",@bind_o="+offset+",@bind_k="+id)
			check := func(entry string, r *mysql.Result, err error) {
				t.Helper()
				if err != nil {
					t.Fatalf("%s %+v: %v", entry, tc, err)
				}
				defer r.Close()
				checkField(r.Fields)
				if r.RowNumber() != 1 {
					t.Fatalf("%s %+v: rows = %v", entry, tc, r.Values)
				}
				got, err := r.GetValue(0, 0)
				if err == nil && got != nil {
					got, err = r.GetInt(0, 0)
				}
				if err != nil || got != tc.want {
					t.Errorf("%s %+v: got %v (%v)", entry, tc, got, err)
				}
			}
			r, err := c.Execute(projection + " LIMIT " + limit + " OFFSET " + offset + tail + id)
			check("text", r, err)
			r, err = c.Execute("EXECUTE bind_slice USING @bind_l,@bind_o,@bind_k")
			check("sql-execute", r, err)
			r, err = stmt.Execute(tc.limit, tc.offset, tc.id)
			check("binary-execute", r, err)
		}
	})

	for _, tc := range []struct {
		name, query    string
		code           uint16
		state, message string
		atPrepare      bool
	}{
		{"unprojected", "SELECT (SELECT DISTINCT i.v FROM pi i WHERE i.k=o.k ORDER BY i.iid LIMIT 1) FROM po o", 1149, "42000", "must appear in select list", true},
		{"missing", "SELECT (SELECT DISTINCT i.v FROM pi i WHERE i.k=o.k ORDER BY i.missing LIMIT 1) FROM po o", 20301, "HY000", "column 'missing'", true},
		{"ordinal", "SELECT (SELECT DISTINCT i.v FROM pi i WHERE i.k=o.k ORDER BY 2 LIMIT 1) FROM po o", 1149, "42000", "ORDER BY position 2", true},
		{"ungrouped", "SELECT o.k,(SELECT DISTINCT i.v FROM pi i WHERE i.v<o.t ORDER BY i.v LIMIT 1) FROM po o GROUP BY o.k", 20302, "HY000", "o.t", true},
		{"overflow", "SELECT (SELECT i.v+9223372036854775807 FROM pi i WHERE i.k=o.k LIMIT 1) FROM po o WHERE o.oid=1", 1264, "22003", "integer overflow", false},
		{"cardinality", "SELECT (SELECT i.v FROM pi i WHERE i.k=o.k) FROM po o WHERE o.oid=1", 20101, "HY000", "scalar subquery returns more than 1 row", false},
		{"expression-ordinal", "SELECT (SELECT DISTINCT i.v FROM pi i WHERE i.k+0=o.k ORDER BY 2 LIMIT 1) FROM po o", 1149, "42000", "ORDER BY position 2", true},
		{"expression-overflow", "SELECT (SELECT i.v FROM pi i WHERE i.k+9223372036854775807=o.k LIMIT 1) FROM po o WHERE o.oid=1", 1264, "22003", "integer overflow", false},
		{"correlated-union-cardinality", "SELECT (SELECT i.v FROM pi i WHERE i.k=o.k UNION ALL SELECT j.v FROM pi j WHERE j.k=o.k) FROM po o WHERE o.oid=4", 20101, "HY000", "scalar subquery returns more than 1 row", false},
		{"expression-cardinality", "SELECT (SELECT i.v FROM pi i WHERE i.k+0=o.k) FROM po o WHERE o.oid=1", 20101, "HY000", "scalar subquery returns more than 1 row", false},
		{"case-direct-key-cardinality", "SELECT CASE WHEN o.oid=99 THEN (SELECT i.v FROM pi i WHERE i.k=o.k) ELSE 42 END FROM po o WHERE o.oid=1", 20101, "HY000", "scalar subquery returns more than 1 row", false},
		{"case-expression-key-cardinality", "SELECT CASE WHEN o.oid=99 THEN (SELECT i.v FROM pi i WHERE i.k+1=o.k+1) ELSE 42 END FROM po o WHERE o.oid=1", 20101, "HY000", "scalar subquery returns more than 1 row", false},
		{"case-residual-cardinality", "SELECT CASE WHEN o.oid=99 THEN (SELECT i.v FROM pi i WHERE i.k=o.k AND i.k*2-1=o.k) ELSE 42 END FROM po o WHERE o.oid=1", 20101, "HY000", "scalar subquery returns more than 1 row", false},
		{"case-selected-residual-overflow", "SELECT CASE WHEN o.oid=1 THEN (SELECT i.v FROM pi i WHERE i.k=o.k AND i.k+9223372036854775807=o.k) ELSE 42 END FROM po o WHERE o.oid=1", 1264, "22003", "integer overflow", false},
	} {
		t.Run(tc.name, func(t *testing.T) {
			check := func(stage string, r *mysql.Result, err error) {
				t.Helper()
				if r != nil {
					r.Close()
				}
				var native *mysql.MyError
				if !errors.As(err, &native) || native.Code != tc.code || native.State != tc.state ||
					!strings.Contains(native.Message, tc.message) {
					t.Errorf("%s returned %v, want %d/%s %q", stage, err, tc.code, tc.state, tc.message)
				}
			}
			r, err := c.Execute(tc.query)
			check("text execute", r, err)
			r, err = c.Execute("PREPARE bind_error FROM '" + tc.query + "'")
			if tc.atPrepare {
				check("SQL prepare", r, err)
				if err == nil {
					joinExec(t, c, "DEALLOCATE PREPARE bind_error")
				}
			} else if err != nil {
				t.Errorf("SQL prepare failed before execution: %v", err)
			} else {
				r.Close()
				r, err = c.Execute("EXECUTE bind_error")
				check("SQL execute", r, err)
				joinExec(t, c, "DEALLOCATE PREPARE bind_error")
			}
			stmt, err := c.Prepare(tc.query)
			if stmt != nil {
				defer stmt.Close()
			}
			if tc.atPrepare {
				check("binary prepare", nil, err)
			} else if err != nil {
				t.Errorf("binary prepare failed before execution: %v", err)
			} else {
				r, err = stmt.Execute()
				check("binary execute", r, err)
			}
			joinExec(t, c, "SELECT 1")
		})
	}
}

func TestDecimalSubqueryBindingOverMySQL(t *testing.T) {
	c := joinClient(t, longDataServer(t), "fixture", "fixture-only", "default")
	checkValue := func(q string, want any) {
		t.Helper()
		r, err := c.Execute(q)
		if err != nil {
			t.Fatal(q, err)
		}
		defer r.Close()
		value, err := r.GetValue(0, 0)
		if err != nil || r.RowNumber() != 1 || !reflect.DeepEqual(value, want) {
			t.Fatalf("%s got %#v, %v, want %#v", q, value, err, want)
		}
	}
	joinExec(t, c, "SET @x=7")
	joinExec(t, c, "SET @x=(SELECT 1.2 WHERE 1=0)")
	checkValue("SELECT @x", nil)
	checkValue("SELECT 42", int64(42))
	joinExec(t, c, "SET @x=(SELECT 1.2)")
	checkValue("SELECT @x", []byte("1.2"))
	joinExec(t, c, "SET @x=(SELECT CAST(1.2 AS DECIMAL(5,2)))")
	checkValue("SELECT @x", []byte("1.20"))
	joinExec(t, c, "CREATE TABLE decimal_input(id INT PRIMARY KEY)")
	joinExec(t, c, "INSERT INTO decimal_input VALUES(1),(2)")
	const q = "SELECT (SELECT 1.20 FROM decimal_input WHERE id<=?) AS d"
	joinExec(t, c, "PREPARE dp FROM '"+q+"'")
	defer joinExec(t, c, "DEALLOCATE PREPARE dp")
	stmt, err := c.Prepare(q)
	if err != nil {
		t.Fatal(err)
	}
	defer stmt.Close()
	fields, err := stmt.GetColumnFields()
	if err != nil || len(fields) != 1 || stmt.ParamNum() != 1 {
		t.Fatal(fields, err)
	}
	f := fields[0]
	if string(f.Name) != "d" || f.Type != mysql.MYSQL_TYPE_DECIMAL || f.Decimal != 2 || f.ColumnLength != 20 || f.Charset != 63 || f.Flag != 0 {
		t.Fatalf("prepare field %+v", f)
	}
	for _, n := range []int{0, 1, 2, 0, 1} {
		check := func(r *mysql.Result, err error) {
			t.Helper()
			if r != nil {
				defer r.Close()
			}
			if n == 2 {
				var me *mysql.MyError
				if !errors.As(err, &me) || me.Code != 20101 || me.State != "HY000" {
					t.Fatalf("second row: %v", err)
				}
				return
			}
			if err != nil {
				t.Fatal(err)
			}
			if r.RowNumber() != 1 || len(r.Fields) != 1 {
				t.Fatal("unexpected scalar result shape")
			}
			col := r.Fields[0]
			if string(col.Name) != string(f.Name) || col.Type != f.Type || col.Decimal != f.Decimal || col.Charset != f.Charset || col.ColumnLength != f.ColumnLength || col.Flag != f.Flag {
				t.Fatalf("execute field %+v", col)
			}
			value, err := r.GetValue(0, 0)
			if err != nil || n == 0 && value != nil || n == 1 && !reflect.DeepEqual(value, []byte("1.20")) {
				t.Fatalf("parameter %d got %#v, %v", n, value, err)
			}
		}
		check(c.Execute(strings.Replace(q, "?", strconv.Itoa(n), 1)))
		joinExec(t, c, "SET @n="+strconv.Itoa(n))
		check(c.Execute("EXECUTE dp USING @n"))
		check(stmt.Execute(int64(n)))
	}
}

func TestMixedNumericSubqueriesOverMySQL(t *testing.T) {
	c := joinClient(t, longDataServer(t), "fixture", "fixture-only", "default")
	joinExec(t, c, "CREATE TABLE mix(id INT PRIMARY KEY, x DOUBLE, d DECIMAL(5,2))")
	joinExec(t, c, "INSERT INTO mix VALUES(1,1.2,1.20),(2,0,NULL),(3,NULL,-1.20)")
	for _, q := range []string{"SELECT 1e0 IN (SELECT 1.00 FROM mix WHERE id<=?) AS hit", "SELECT x IN (SELECT d FROM mix WHERE id<=?) AS hit FROM mix ORDER BY id"} {
		joinExec(t, c, "PREPARE mp FROM '"+q+"'")
		stmt, err := c.Prepare(q)
		if err != nil {
			t.Fatal(err)
		}
		fields, err := stmt.GetColumnFields()
		if err != nil || len(fields) != 1 {
			t.Fatal(fields, err)
		}
		f := fields[0]
		for _, n := range []int{0, 1, 2, 0, 1} {
			want := []int64{0}
			if n > 0 {
				want[0] = 1
			}
			if strings.Contains(q, "ORDER BY") {
				want = append(want, 0, 0)
				if n > 0 {
					want[2] = -1
				}
				if n == 2 {
					want[1] = -1
				}
			}
			check := func(r *mysql.Result, err error) {
				t.Helper()
				if err != nil {
					t.Fatal(err)
				}
				defer r.Close()
				if len(r.Fields) != 1 || r.RowNumber() != len(want) {
					t.Fatal(q, n, r.RowNumber())
				}
				col := r.Fields[0]
				if string(col.Name) != "hit" || col.Type != f.Type || col.Flag != f.Flag || col.Decimal != f.Decimal || col.ColumnLength != f.ColumnLength || col.Charset != f.Charset {
					t.Fatalf("%+v != %+v", col, f)
				}
				for i, x := range want {
					v, e := r.GetValue(i, 0)
					if e != nil || (v == nil) != (x < 0) {
						t.Fatal(q, n, i, v, e)
					}
					if x >= 0 {
						got, e := r.GetInt(i, 0)
						if e != nil || got != x {
							t.Fatal(q, n, i, got, e)
						}
					}
				}
			}
			check(c.Execute(strings.Replace(q, "?", strconv.Itoa(n), 1)))
			joinExec(t, c, "SET @n="+strconv.Itoa(n))
			check(c.Execute("EXECUTE mp USING @n"))
			check(stmt.Execute(int64(n)))
		}
		stmt.Close()
		joinExec(t, c, "DEALLOCATE PREPARE mp")
	}
}

func TestRowQuantifiersOverMySQL(t *testing.T) {
	c := joinClient(t, longDataServer(t), "fixture", "fixture-only", "default")
	joinExec(t, c, "CREATE TABLE rq (id INT PRIMARY KEY, a INT, b INT, d DATE)")
	joinExec(t, c, "INSERT INTO rq VALUES (1,2,9,'2000-01-01'),(2,2,9,NULL),(3,3,NULL,NULL),(4,NULL,8,NULL)")
	joinExec(t, c, "CREATE TABLE rq_key (k INT)")
	joinExec(t, c, "INSERT INTO rq_key VALUES (1)")
	joinExec(t, c, "SET @rq_value=9")
	for _, tc := range []struct {
		name, expr string
		want       any
	}{
		{"eq-any", "((2,9)) = ANY (SELECT a,b FROM rq)", int64(1)},
		{"eq-all", "(2,9) = ALL (SELECT a,b FROM rq WHERE id<=2)", int64(1)},
		{"ne-any", "(2,8) <> ANY (SELECT a,b FROM rq WHERE id=1)", int64(1)},
		{"ne-all-known", "(NULL,7) <> ALL (SELECT a,b FROM rq WHERE id=1)", int64(1)},
		{"ne-all-null", "(2,8) <> ALL (SELECT a,b FROM rq)", nil},
		{"lt-any", "(2,99) < ANY (SELECT a,b FROM rq WHERE id=3)", int64(1)},
		{"le-all", "(2,9) <= ALL (SELECT a,b FROM rq WHERE id<=3)", int64(1)},
		{"gt-some", "(3,-9) > SOME (SELECT a,b FROM rq WHERE id<=2)", int64(1)},
		{"ge-all", "(2,9) >= ALL (SELECT a,b FROM rq WHERE id<=2)", int64(1)},
		{"equal-prefix-null", "(3,9) >= ANY (SELECT a,b FROM rq WHERE id=3)", nil},
		{"null-prefix", "(5,9) > ANY (SELECT a,b FROM rq WHERE id=4)", nil},
		{"false-order", "(1,99) >= ANY (SELECT a,b FROM rq WHERE id<=3)", int64(0)},
		{"not-unknown", "NOT ((NULL,9) = ANY (SELECT a,b FROM rq WHERE id<=2))", nil},
		{"empty-any", "(NULL,9) = ANY (SELECT a,b FROM rq WHERE id=0)", int64(0)},
		{"empty-all", "(NULL,9) < ALL (SELECT a,b FROM rq WHERE id=0)", int64(1)},
		{"aggregate", "(2,9) = ANY (SELECT MIN(a),MAX(b) FROM rq)", int64(1)},
		{"union", "(3,0) > ALL (SELECT a,b FROM rq WHERE id=1 UNION SELECT a,b FROM rq WHERE id=2)", int64(1)},
		{"union-null", "(2,2.5) = ANY (SELECT 2,NULL UNION ALL SELECT 2,NULL)", nil},
		{"signed-unsigned", "(CAST(-1 AS SIGNED),7) < ANY (SELECT CAST(1 AS UNSIGNED),NULL)", int64(1)},
		{"parameter", "(2,?) = ANY (SELECT a,b FROM rq)", int64(1)},
		{"where-correlated", "(SELECT COUNT(*) FROM rq o WHERE (o.a,o.b) <= ANY (SELECT i.a,i.b FROM rq i WHERE i.id=o.id))", int64(2)},
		{"row-in", "(2,9) IN (SELECT a,b FROM rq)", int64(1)},
		{"row-in-null-before-qualified-star", "(2.5,2,2,9,NULL) IN (SELECT NULL,i.* FROM rq i WHERE id=2)", nil},
		{"row-in-null-after-qualified-star", "(2,2,9,NULL,2.5) IN (SELECT i.*,NULL FROM rq i WHERE id=2)", nil},
		{"any-null-after-star", "(2,2,9,NULL,2.5) = ANY (SELECT *,NULL AS n FROM rq WHERE id=2)", nil},
		{"all-null-between-stars", "(2,2,9,NULL,2.5,1) <> ALL (SELECT i.*,NULL AS n,k.* FROM rq i CROSS JOIN rq_key k WHERE id=2)", nil},
		{"any-before-null-between-stars", "(1,2,9,NULL,2.5,1) < ANY (SELECT i.*,NULL,k.* FROM rq i CROSS JOIN rq_key k WHERE id=2)", int64(1)},
		{"row-in-union-null-between-stars", "(2,2,9,NULL,2.5,1) IN (SELECT i.*,NULL,k.* FROM rq i CROSS JOIN rq_key k WHERE id=2 UNION ALL SELECT id,a,b,d,NULL,1 FROM rq WHERE id=2)", nil},
		{"correlated-null-before-qualified-star", "(SELECT COUNT(*) FROM rq o WHERE ((2.5,o.id,o.a,o.b,o.d) = ANY (SELECT NULL,i.* FROM rq i WHERE i.id=o.id)) IS NULL)", int64(4)},
		{"scalar-any", "9 = ANY (SELECT b FROM rq)", int64(1)},
	} {
		t.Run(tc.name, func(t *testing.T) {
			query := "SELECT " + tc.expr + " AS v"
			prepared := strings.Contains(query, "?")
			var field []byte
			check := func(result *mysql.Result, err error) {
				t.Helper()
				if err != nil {
					t.Fatal(err)
				}
				defer result.Close()
				if result.RowNumber() != 1 || result.ColumnNumber() != 1 {
					t.Fatalf("result shape = %v, fields %v", result.Values, result.Fields)
				}
				got, err := result.GetValue(0, 0)
				if err == nil && got != nil {
					got, err = result.GetInt(0, 0)
				}
				if err != nil || !reflect.DeepEqual(got, tc.want) {
					t.Fatalf("value = %#v (%v), want %#v", got, err, tc.want)
				}
				if wire := result.Fields[0].Dump(); field == nil {
					field = append([]byte(nil), wire...)
				} else if !reflect.DeepEqual(wire, field) {
					t.Fatalf("column metadata = %x, want %x", wire, field)
				}
			}
			check(c.Execute(strings.ReplaceAll(query, "?", "9")))
			joinExec(t, c, "PREPARE rq_stmt FROM '"+query+"'")
			defer joinExec(t, c, "DEALLOCATE PREPARE rq_stmt")
			stmt, err := c.Prepare(query)
			if err != nil {
				t.Fatal(err)
			}
			defer stmt.Close()
			if fields, err := stmt.GetColumnFields(); err != nil || len(fields) != 1 ||
				!reflect.DeepEqual(fields[0].Dump(), field) {
				t.Fatalf("binary prepare fields = %v (%v), want %x", fields, err, field)
			}
			if prepared {
				check(c.Execute("EXECUTE rq_stmt USING @rq_value"))
				check(stmt.Execute(int64(9)))
			} else {
				check(c.Execute("EXECUTE rq_stmt"))
				check(stmt.Execute())
			}
		})
	}
	for _, tc := range []struct {
		query, message, state string
		code                  uint16
	}{
		{"SELECT (1,2) > ANY (SELECT a FROM rq)", "subquery should return 2 columns", "HY000", 20301},
		{"SELECT (1,2) <= ALL (SELECT id,a,b FROM rq)", "subquery should return 2 columns", "HY000", 20301},
		{"SELECT 1 = ANY (SELECT a,b FROM rq)", "subquery should return 1 column", "HY000", 20301},
		{"SELECT (a,d) = ANY (SELECT 0,2.5 FROM rq WHERE id=0) FROM rq", "mixed DECIMAL comparison", "0A000", 1235},
		{"SELECT (2,2,9,2.5,NULL,1) IN (SELECT i.*,NULL,k.* FROM rq i CROSS JOIN rq_key k WHERE id=0)", "IN subquery comparison between these types", "0A000", 1235},
		{"SELECT (2,2,9,2.5,NULL,1) = ANY (SELECT i.*,NULL,k.* FROM rq i CROSS JOIN rq_key k WHERE id=0)", "ANY subquery comparison between these types", "0A000", 1235},
		{"SELECT (2,2,9,NULL,2.5) <> ALL (SELECT i.*,NULL FROM rq i WHERE id=0 UNION ALL SELECT id,a,b,d,d FROM rq WHERE id=0)", "ANY subquery comparison between these types", "0A000", 1235},
	} {
		t.Run(tc.query, func(t *testing.T) {
			check := func(entry string, err error) {
				t.Helper()
				var native *mysql.MyError
				if !errors.As(err, &native) || native.Code != tc.code || native.State != tc.state ||
					!strings.Contains(native.Message, tc.message) {
					t.Errorf("%s: got %v, want %d/%s (%s)", entry, err, tc.code, tc.state, tc.message)
				}
			}
			result, err := c.Execute(tc.query)
			if result != nil {
				result.Close()
			}
			check("text execute", err)
			result, err = c.Execute("PREPARE rq_error FROM '" + tc.query + "'")
			if result != nil {
				result.Close()
			}
			check("SQL prepare", err)
			stmt, err := c.Prepare(tc.query)
			if stmt != nil {
				stmt.Close()
			}
			check("binary prepare", err)
		})
	}
}
