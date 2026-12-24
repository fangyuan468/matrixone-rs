//go:build ignore

// D-11 black-box checks. Run via d11_evidence.py against disposable databases.
package main

import (
	"errors"
	"fmt"
	"net"
	"os"
	"strings"
	"time"

	"github.com/go-mysql-org/go-mysql/client"
	"github.com/go-mysql-org/go-mysql/mysql"
)

func must(err error) {
	if err != nil {
		panic(err)
	}
}

func open() *client.Conn {
	c, err := client.Connect(os.Getenv("ADDR"), "fixture", os.Getenv("MORS_PASSWORD"), "")
	must(err)
	return c
}

func run(c *client.Conn, sql string) {
	r, err := c.Execute(sql)
	must(err)
	if strings.HasPrefix(sql, "UPDATE t ") && r.AffectedRows != 1 {
		panic("expected one updated row")
	}
	r.Close()
	fmt.Println("ok", sql)
}

func expectError(c *client.Conn, sql string, code uint16, state, message string) {
	r, err := c.Execute(sql)
	if r != nil {
		r.Close()
	}
	var m *mysql.MyError
	if !errors.As(err, &m) || m.Code != code || m.State != state || m.Message != message {
		panic(fmt.Sprintf("%s: expected %d/%s %s, got %v", sql, code, state, message, err))
	}
	fmt.Printf("expected %d/%s %s\n", code, state, message)
}

const (
	direct  = "l2_distance(v,'[0]')"
	rounded = "round(" + direct + ",1)"
)

func checkRows(c *client.Conn, ids string) {
	for _, key := range []string{rounded, direct} {
		q := "SELECT id FROM t ORDER BY " + key + " LIMIT 4"
		want := ids
		if key == direct {
			want = strings.TrimPrefix(ids, "3 ")
		} else if os.Getenv("SIDE") == "before" {
			q += " BY RANK WITH OPTION 'mode=force'"
		}
		r, err := c.Execute(q)
		must(err)
		var got []int64
		for i := range r.Values {
			id, e := r.GetInt(i, 0)
			must(e)
			got = append(got, id)
		}
		r.Close()
		if fmt.Sprint(got) != "["+want+"]" {
			panic(fmt.Sprintf("%s: want %s, got %v", q, want, got))
		}
		fmt.Println("rows", key, got)
	}
}

func writers(observer *client.Conn, rollback bool) {
	a, b := open(), open()
	defer a.Close()
	defer b.Close()
	for _, c := range []*client.Conn{a, b} {
		run(c, "USE race")
		run(c, "SET lock_wait_timeout=2")
		run(c, "BEGIN")
	}
	run(a, "UPDATE t SET v='[30]' WHERE id=1")
	const insert = "INSERT INTO t VALUES(4,'[5]')"
	expectError(b, insert, 1205, "HY000", "Lock wait timeout exceeded; try restarting transaction")
	run(b, "ROLLBACK")
	checkRows(a, "3 2 1")
	checkRows(observer, "3 1 2")
	if rollback {
		run(a, "ROLLBACK")
		checkRows(observer, "3 1 2")
	} else {
		run(a, "COMMIT")
		checkRows(observer, "3 2 1")
	}
	run(b, "BEGIN")
	run(b, insert)
	run(b, "COMMIT")
}

func interrupt(c *client.Conn, key string, reset bool) {
	a := open()
	defer a.Close()
	run(a, "USE race")
	run(a, "BEGIN")
	run(a, "UPDATE t SET v='[30]' WHERE id=1")
	checkRows(a, "3 2 1")
	// Pin a competing RR snapshot before disconnect, so cleanup must invalidate it.
	run(c, "BEGIN")
	checkRows(c, "3 1 2")
	finished := make(chan error, 1)
	go func() {
		r, err := a.Execute("SELECT id,sleep(5) FROM t ORDER BY " + key + " LIMIT 1")
		if r != nil {
			r.Close()
		}
		finished <- err
	}()
	select {
	case err := <-finished:
		panic(fmt.Sprintf("query returned before disconnect: %v", err))
	case <-time.After(300 * time.Millisecond):
	}
	socket := a.Conn.Conn.(*net.TCPConn)
	if reset {
		must(socket.SetLinger(0))
	}
	start := time.Now()
	must(socket.Close())
	select {
	case err := <-finished:
		if !errors.Is(err, mysql.ErrBadConn) && !errors.Is(err, net.ErrClosed) {
			panic(fmt.Sprintf("expected closed socket, got %v", err))
		}
	case <-time.After(2 * time.Second):
		panic("client did not stop")
	}
	fmt.Println("interrupted", key)
	const update = "UPDATE t SET v='[40]' WHERE id=1"
	expectError(c, update, 1235, "0A000", "native write requires a current REPEATABLE READ snapshot")
	run(c, "ROLLBACK")
	run(c, "BEGIN")
	run(c, update)
	elapsed := time.Since(start)
	if elapsed > 2*time.Second {
		panic("late lock release")
	}
	fmt.Println("reacquired_ns", elapsed.Nanoseconds())
	checkRows(c, "3 2 1")
	run(c, "ROLLBACK")
	checkRows(c, "3 1 2")
}

func transactionProbe(c *client.Conn, mode, stage string) {
	if stage == "init" {
		run(c, "CREATE DATABASE race")
		run(c, "USE race")
		run(c, "CREATE TABLE t(id INT PRIMARY KEY,v VECF32(1), KEY vi USING ivfflat(v) LISTS=2)")
		run(c, "INSERT INTO t VALUES (1,'[1]'),(2,'[10]'),(3,NULL)")
		checkRows(c, "3 1 2")
		if mode == "retry" || mode == "concurrent" {
			writers(c, mode == "concurrent")
		} else {
			run(c, "SET lock_wait_timeout=2")
			for _, key := range []string{rounded, direct} {
				interrupt(c, key, mode == "cancel")
			}
		}
	} else {
		run(c, "USE race")
	}
	checkRows(c, map[string]string{"retry": "3 4 2 1", "concurrent": "3 1 4 2", "disconnect": "3 1 2", "cancel": "3 1 2"}[mode])
}

func result(r *mysql.Result, e error) string {
	if e != nil {
		var m *mysql.MyError
		if errors.As(e, &m) {
			return fmt.Sprintf("error %d/%s", m.Code, m.State)
		}
		panic(e)
	}
	defer r.Close()
	var vals, meta []string
	for _, f := range r.Fields {
		meta = append(meta, fmt.Sprintf("%s/%d/%d/%d/%d/%d", f.Name, f.Type, f.Flag, f.Charset, f.ColumnLength, f.Decimal))
	}
	for i := range r.Values {
		var row []string
		for j := range r.Fields {
			null, e := r.IsNull(i, j)
			must(e)
			v := "NULL"
			if !null {
				v, e = r.GetString(i, j)
				must(e)
			}
			row = append(row, v)
		}
		vals = append(vals, strings.Join(row, ","))
	}
	return strings.Join(vals, "|") + " " + strings.Join(meta, " ")
}

func wire(c *client.Conn, stage string, bind bool) {
	failed := 0
	test := func(c *client.Conn, q, expected string) {
		fmt.Println("query", q)
		a := result(c.Execute(q))
		var args []any
		exec := "EXECUTE p"
		if bind {
			arg := "[0]"
			if strings.Contains(q, "[0,0]") {
				arg = "[0,0]"
			}
			q = strings.Replace(q, "'"+arg+"'", "?", 1)
			run(c, "SET @v='"+arg+"'")
			exec += " USING @v"
			args = []any{arg}
		}
		run(c, "PREPARE p FROM '"+strings.ReplaceAll(q, "'", "''")+"'")
		b := result(c.Execute(exec))
		run(c, "DEALLOCATE PREPARE p")
		st, e := c.Prepare(q)
		must(e)
		if st.ParamNum() != len(args) {
			panic("parameter count")
		}
		d := result(st.Execute(args...))
		must(st.Close())
		if a != b || b != d {
			panic(fmt.Sprintf("text=%s sql=%s binary=%s", a, b, d))
		}
		fmt.Println("text=sql=binary", a)
		if a != expected && !strings.HasPrefix(a, expected+" ") {
			failed++
			fmt.Println("MISMATCH expected", expected)
		}
	}
	q := "SELECT id,round(l2_distance(v,'[0]'),1) AS d FROM vt ORDER BY d LIMIT 3"
	raw := "SELECT id FROM vt ORDER BY l2_distance(v,'[0]') LIMIT 3"
	exact := "3,NULL|1,1|2,10"
	if stage == "init" {
		run(c, "CREATE DATABASE d11")
		run(c, "USE d11")
		run(c, "CREATE TABLE vt(id INT PRIMARY KEY,v VECF32(1))")
		run(c, "INSERT INTO vt VALUES(1,'[1]'),(2,'[10]'),(3,NULL)")
		test(c, q, exact)
		run(c, "CREATE INDEX vi USING ivfflat ON vt(v) LISTS=2")
		for _, n := range []string{"1", "2"} {
			run(c, "SET probe_limit="+n)
			test(c, q+" BY RANK WITH OPTION 'mode=force'", exact)
			test(c, q, exact)
			test(c, raw, map[string]string{"1": "1", "2": "1|2"}[n])
		}
		test(c, "SELECT id FROM vt ORDER BY round(l2_distance(v,'[0,0]')) LIMIT 1", "error 20101/HY000")
		r := open()
		defer r.Close()
		run(r, "USE d11")
		run(r, "BEGIN")
		test(r, q, exact)
		for _, finish := range []string{"ROLLBACK", "COMMIT"} {
			run(c, "BEGIN")
			run(c, "UPDATE vt SET v='[14]' WHERE id=1")
			run(c, "DELETE FROM vt WHERE id=2")
			run(c, "INSERT INTO vt VALUES(4,'[2]')")
			test(c, q, "3,NULL|4,2|1,14")
			test(r, q, exact)
			run(c, finish)
			if finish == "ROLLBACK" {
				test(c, q, exact)
			}
		}
		test(r, q, exact)
		run(r, "ROLLBACK")
	} else {
		run(c, "USE d11")
	}
	test(c, q, "3,NULL|4,2|1,14")
	test(c, raw, "4|1")
	fmt.Println("mismatches", failed)
	if failed != 0 {
		os.Exit(1)
	}
}

func main() {
	mode, stage := os.Args[1], os.Args[2]
	fmt.Println("probe", mode, os.Getenv("SIDE"), stage)
	if stage != "init" && stage != "restart" {
		panic(stage)
	}
	c := open()
	defer c.Close()
	switch mode {
	case "wire", "bind":
		wire(c, stage, mode == "bind")
	case "retry", "concurrent", "cancel", "disconnect":
		transactionProbe(c, mode, stage)
	default:
		panic(mode)
	}
}
