package gateway

import (
	"errors"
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
	check := func(t *testing.T, q string, r *mysql.Result, err error, cols []string, want [][]any) {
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
	execute := func(t *testing.T, q string, cols []string, want [][]any) {
		t.Helper()
		r, err := c.Execute(q)
		check(t, q, r, err, cols, want)
	}
	prepared := func(t *testing.T, q, name string, cols []string, want [][]any) {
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
		check(t, q, r, err, cols, want)
		joinExec(t, c, "PREPARE "+name+" FROM '"+q+"'")
		execute(t, "EXECUTE "+name, cols, want)
		joinExec(t, c, "DEALLOCATE PREPARE "+name)
	}
	rejected := func(t *testing.T, q string, code uint16, state, object string) {
		t.Helper()
		checkError := func(mode string, err error) {
			t.Helper()
			var e *mysql.MyError
			if !errors.As(err, &e) || e.Code != code || e.State != state || !strings.Contains(e.Message, object) {
				t.Errorf("%s %s: got %v, want %d/%s containing %q", mode, q, err, code, state, object)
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
		if r, err := c.Execute("PREPARE bad_stmt FROM '" + q + "'"); err != nil {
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
}
