package gateway

import (
	"errors"
	"testing"

	"github.com/go-mysql-org/go-mysql/client"
	"github.com/go-mysql-org/go-mysql/mysql"
)

func joinClient(t *testing.T, addr, user, password, database string) *client.Conn {
	t.Helper()
	c, err := client.Connect(addr, user, password, database)
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { _ = c.Close() })
	return c
}

func joinExec(t *testing.T, c *client.Conn, q string) uint64 {
	t.Helper()
	r, err := c.Execute(q)
	if err != nil {
		t.Fatalf("%s: %v", q, err)
	}
	defer r.Close()
	return r.AffectedRows
}

func checkJoinRow(t *testing.T, c *client.Conn, q string, want int64) {
	t.Helper()
	r, err := c.Execute(q)
	if err != nil {
		t.Fatal(err)
	}
	defer r.Close()
	if r.RowNumber() != 1 || r.ColumnNumber() != 2 {
		t.Fatalf("%s: %v", q, r.Values)
	}
	for i, v := range []int64{1, want} {
		if got, err := r.GetInt(0, i); err != nil || got != v {
			t.Fatalf("%s column %d got %d, want %d (%v)", q, i, got, v, err)
		}
	}
}

func TestJoinedViewWriteScope(t *testing.T) {
	addr := longDataServer(t)
	c := joinClient(t, addr, "fixture", "fixture-only", "default")
	for _, q := range []string{
		"CREATE DATABASE origin_db", "CREATE TABLE origin_db.src(id INT PRIMARY KEY,v INT)",
		"INSERT INTO origin_db.src VALUES(1,10)", "USE origin_db",
		"CREATE VIEW vsrc AS SELECT id,v FROM src", "CREATE DATABASE caller_db", "USE caller_db",
		"CREATE TABLE src(id INT PRIMARY KEY,v INT)", "INSERT INTO src VALUES(1,99)",
		"CREATE TABLE dst(id INT PRIMARY KEY,v INT)", "INSERT INTO dst VALUES(1,0)",
	} {
		joinExec(t, c, q)
	}
	check := func(dst, source, shadow string, want int64) {
		t.Helper()
		checkJoinRow(t, c, "SELECT * FROM "+source, want)
		join := dst + " JOIN " + source + " s ON " + dst + ".id=s.id"
		if n := joinExec(t, c, "UPDATE "+join+" SET "+dst+".v=s.v"); n != 1 {
			t.Fatalf("%s updated %d", dst, n)
		}
		checkJoinRow(t, c, "SELECT * FROM "+dst, want)
		if n := joinExec(t, c, "DELETE "+dst+" FROM "+join+" WHERE s.v="+shadow); n != 0 {
			t.Fatalf("%s deleted %d", dst, n)
		}
		checkJoinRow(t, c, "SELECT * FROM "+dst, want)
	}
	check("dst", "origin_db.vsrc", "99", 10)
	for _, q := range []string{
		"CREATE TABLE dst2(id INT PRIMARY KEY,v INT)", "INSERT INTO dst2 VALUES(1,0)",
		"CREATE VIEW local_v AS SELECT id,v FROM src", "CREATE TEMPORARY TABLE src(id INT PRIMARY KEY,v INT)",
		"INSERT INTO src VALUES(1,777)",
	} {
		joinExec(t, c, q)
	}
	check("dst2", "local_v", "777", 99)

	for _, q := range []string{
		"SET view_security_type='INVOKER'", "CREATE VIEW caller_db.vi AS SELECT id,v FROM origin_db.src",
		"CREATE ROLE reader", "CREATE USER reader1 IDENTIFIED BY 'synthetic' DEFAULT ROLE reader",
		"GRANT SELECT ON VIEW caller_db.vi TO reader", "GRANT SELECT ON TABLE caller_db.dst TO reader",
		"GRANT UPDATE ON TABLE caller_db.dst TO reader", "GRANT DELETE ON TABLE caller_db.dst TO reader",
	} {
		joinExec(t, c, q)
	}
	reader := joinClient(t, addr, "sys:reader1", "synthetic", "")
	for _, q := range []string{
		"UPDATE caller_db.dst a JOIN caller_db.vi b ON a.id=b.id SET a.v=b.v+1",
		"DELETE a FROM caller_db.dst a JOIN caller_db.vi b ON a.id=b.id WHERE b.v=10",
		"SELECT a.id FROM caller_db.dst a JOIN (SELECT id FROM caller_db.vi) b ON a.id=b.id",
	} {
		_, prep := reader.Prepare(q)
		_, text := reader.Execute(q)
		for _, err := range []error{prep, text} {
			var e *mysql.MyError
			if !errors.As(err, &e) || e.Code != 20101 || e.State != "HY000" {
				t.Fatalf("%s denial: %v", q, err)
			}
		}
		checkJoinRow(t, c, "SELECT * FROM dst", 10)
	}
	joinExec(t, c, "GRANT SELECT ON TABLE origin_db.src TO reader")
	joinExec(t, reader, "BEGIN")
	if n := joinExec(t, reader, "DELETE a FROM caller_db.dst a JOIN caller_db.vi b ON a.id=b.id WHERE b.v=10"); n != 1 {
		t.Fatalf("deleted %d", n)
	}
	joinExec(t, reader, "ROLLBACK")
	checkJoinRow(t, c, "SELECT * FROM dst", 10)
}

func TestJoinPrepareBindsWithoutExecuting(t *testing.T) {
	c := joinClient(t, longDataServer(t), "fixture", "fixture-only", "default")
	for _, q := range []string{"CREATE TABLE t(k INT)", "INSERT INTO t VALUES(1),(2)", "CREATE VIEW vt AS SELECT k FROM t"} {
		joinExec(t, c, q)
	}
	checkFields := func(fields []*mysql.Field) {
		t.Helper()
		if len(fields) != 1 {
			t.Fatalf("fields %d", len(fields))
		}
		f := fields[0]
		if string(f.Name) != "k" || f.Type != mysql.MYSQL_TYPE_LONG || f.Flag != mysql.NUM_FLAG|mysql.BINARY_FLAG || f.Charset != 63 || f.ColumnLength != 32 || f.Decimal != 0 {
			t.Fatalf("field %+v", f)
		}
	}
	for _, tc := range []struct {
		from  string
		code  uint16
		state string
	}{
		{"(SELECT k+9223372036854775807 AS x FROM t UNION ALL SELECT k FROM t) b ON b.x=t.k", 1264, "22003"},
		{"(SELECT k+9223372036854775807 AS x FROM vt) b ON b.x=t.k", 1264, "22003"},
		{"generate_series(1,2,0) g ON g.result=t.k", 20101, "HY000"},
		{"generate_series(1,2,1) g ON g.result=t.k", 0, ""},
	} {
		q := "SELECT t.k FROM t JOIN " + tc.from
		stmt, err := c.Prepare(q)
		if err != nil {
			t.Fatalf("prepare %s: %v", q, err)
		}
		if stmt.ParamNum() != 0 || stmt.ColumnNum() != 1 {
			t.Fatalf("prepare %s: %d params %d columns", q, stmt.ParamNum(), stmt.ColumnNum())
		}
		fields, err := stmt.GetColumnFields()
		if err != nil {
			t.Fatal(err)
		}
		checkFields(fields)
		for _, binary := range []bool{true, false} {
			var r *mysql.Result
			if binary {
				r, err = stmt.Execute()
			} else {
				r, err = c.Execute(q)
			}
			if tc.code != 0 {
				var e *mysql.MyError
				if !errors.As(err, &e) || e.Code != tc.code || e.State != tc.state {
					t.Fatalf("%s binary=%v: %v", q, binary, err)
				}
				continue
			}
			if err != nil {
				t.Fatal(err)
			}
			checkFields(r.Fields)
			if r.RowNumber() != 2 {
				t.Fatal(r.Values)
			}
			for i := 0; i < 2; i++ {
				if k, err := r.GetInt(i, 0); err != nil || k != int64(i+1) {
					t.Fatal(r.Values, err)
				}
			}
			r.Close()
		}
		stmt.Close()
	}
	stmt, err := c.Prepare("SELECT t.k FROM t JOIN (SELECT k FROM vt WHERE k=?) b ON b.k=t.k")
	if err != nil {
		t.Fatal(err)
	}
	defer stmt.Close()
	if stmt.ParamNum() != 1 || stmt.ColumnNum() != 1 {
		t.Fatal(stmt.ParamNum(), stmt.ColumnNum())
	}
	for _, v := range []int64{2, 1} {
		r, err := stmt.Execute(v)
		if err != nil {
			t.Fatal(err)
		}
		checkFields(r.Fields)
		if k, err := r.GetInt(0, 0); err != nil || k != v || r.RowNumber() != 1 {
			t.Fatal(r.Values, err)
		}
		r.Close()
	}
	for _, q := range []string{"SELECT t.k FROM t JOIN (SELECT absent FROM vt) b ON b.absent=t.k", "SELECT t.k FROM t JOIN generate_series(1,2,'bad') g ON g.result=t.k"} {
		_, prep := c.Prepare(q)
		_, text := c.Execute(q)
		var a, b *mysql.MyError
		if !errors.As(prep, &a) || !errors.As(text, &b) || a.Code != b.Code || a.State != b.State || a.Message != b.Message {
			t.Fatalf("%s prepare %v text %v", q, prep, text)
		}
	}
}
