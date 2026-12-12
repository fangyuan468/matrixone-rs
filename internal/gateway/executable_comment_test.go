package gateway

import (
	"errors"
	"testing"
	"time"

	"github.com/go-mysql-org/go-mysql/client"
	"github.com/go-mysql-org/go-mysql/mysql"
)

func TestExecutableCommentThroughOrdinaryService(t *testing.T) {
	c, err := client.Connect(longDataServer(t), "fixture", "fixture-only", "default", func(c *client.Conn) error {
		c.ReadTimeout = 6 * time.Second
		return nil
	})
	if err != nil {
		t.Fatal(err)
	}
	defer c.Close()
	check := func(sql string, want int64) {
		t.Helper()
		r, err := c.Execute(sql)
		if err != nil {
			t.Fatalf("%s: %v", sql, err)
		}
		defer r.Close()
		got, err := r.GetInt(0, 0)
		if err != nil || got != want {
			t.Fatalf("%s: got %d, want %d: %v", sql, got, want, err)
		}
	}
	check("SELECT 1 /*!40000 + 1 */ AS n", 2)
	check("/*!99999 SELECT 8 AS n */;", 8)
	check("; /*!40000 SELECT 1 */", 1)
	check("/*!40000 SELECT LENGTH('é;') */;;", 3)
	check("/*! SELECT 9 AS n */;", 9)
	check("SELECT /*!400002 */ AS n", 2)
	check("/*!50001 SELECT 1 */ /*!50001 + 2 */ AS n;", 3)
	check("SELECT 5 /*!40101 -- ignored */ + 1 AS n;", 5)
	check("SELECT 5 /*!40000 --1 */ AS n", 6)
	check("SELECT 5 /*!40000 --*/ + 1 AS n", 6)
	check("SELECT 5 /*!40000 // ignored */ + 1 AS n", 5)
	check("SELECT /*!40000 1 /* ordinary */ + 2 */ AS n", 3)
	check("SELECT LENGTH(/*!40000 'x*/y' */) AS n", 4)
	check("SELECT LENGTH('/*!40000 + 1 */') AS n", int64(len("/*!40000 + 1 */")))
	check("SELECT `/*!40000 + 1 */` FROM (SELECT 6 AS `/*!40000 + 1 */`) d", 6)
	check("SELECT 1 /* ordinary /*!40000 + 1 */ nested */ AS n", 1)
	check("SELECT 5 /*!40101 + 1", 6)
	for _, sql := range []string{"/*!40101 -- only a comment */;", "/*!40101 SET @comment_guard = 5 */;"} {
		r, err := c.Execute(sql)
		if err != nil {
			t.Fatalf("%s: %v", sql, err)
		}
		r.Close()
	}
	r, err := c.Execute("SELECT @comment_guard AS n")
	if err != nil {
		t.Fatal(err)
	}
	got, err := r.GetString(0, 0)
	r.Close()
	if err != nil || got != "5" {
		t.Fatalf("comment_guard: got %q, want 5: %v", got, err)
	}
	for _, sql := range []string{"/*!4000 SELECT 10 AS n */;", "/*!40000 SELECT FROM */;", "SELECT /*!40000 1 /*!40000 + 2 */ */ AS n"} {
		var dbErr *mysql.MyError
		if _, err := c.Execute(sql); !errors.As(err, &dbErr) || dbErr.Code != 1064 {
			t.Fatalf("%s: got %v, want 1064", sql, err)
		}
	}
	var multiErr *mysql.MyError
	if result, err := c.Execute("/*!40101 SET @comment_guard = 8; SELECT 1 */"); err == nil {
		result.Close()
		t.Fatal("version comment let a multiple-statement command through")
	} else if !errors.As(err, &multiErr) || multiErr.Code != 1235 {
		t.Fatalf("multiple statements: %v, want 1235", err)
	}
	r, err = c.Execute("SELECT @comment_guard AS n")
	if err != nil {
		t.Fatal(err)
	}
	got, err = r.GetString(0, 0)
	r.Close()
	if err != nil || got != "5" {
		t.Fatalf("multiple statements changed comment_guard to %q: %v", got, err)
	}
	for _, tc := range []struct {
		sql  string
		code uint16
	}{
		{"/*!40101 -- only a comment */;", 1064},
		{"/*!40101 SELECT ?; SELECT 2 */", 20105},
	} {
		var dbErr *mysql.MyError
		if stmt, err := c.Prepare(tc.sql); err == nil {
			stmt.Close()
			t.Fatalf("unexpected prepare success: %s", tc.sql)
		} else if !errors.As(err, &dbErr) || dbErr.Code != tc.code {
			t.Fatalf("prepare %s: %v, want %d", tc.sql, err, tc.code)
		}
	}
	for _, sql := range []string{
		"/*!40000 CREATE ACCOUNT hidden ADMIN_NAME 'admin' IDENTIFIED BY 'synthetic' */",
		"CREATE VIEW hidden AS SELECT /*!40000 1 */ AS n",
		"/*!40000 SET ROLE public */",
	} {
		var dbErr *mysql.MyError
		if r, err := c.Execute(sql); err == nil {
			r.Close()
			t.Fatalf("unsupported statement succeeded: %s", sql)
		} else if !errors.As(err, &dbErr) || dbErr.Code != 1235 {
			t.Fatalf("%s: got %v, want 1235", sql, err)
		}
	}
	for _, sql := range []string{
		"PREPARE comment_stmt FROM 'SELECT /*!40101 ? */ AS n'",
		"SET @comment_arg = 17",
	} {
		r, err := c.Execute(sql)
		if err != nil {
			t.Fatalf("%s: %v", sql, err)
		}
		r.Close()
	}
	check("EXECUTE comment_stmt USING @comment_arg", 17)
	check("SELECT 4 AS n", 4)
	for _, sql := range []string{
		"SET save_query_result=ON",
		"/*!40101 SET @comment_guard=6 */",
	} {
		r, err := c.Execute(sql)
		if err != nil {
			t.Fatalf("%s: %v", sql, err)
		}
		r.Close()
	}
	check("SELECT /*!40101 @comment_guard */ AS n", 6)
	var saveErr *mysql.MyError
	r, err = c.Execute("/* save_result */ SELECT /*!40101 1 */ AS n")
	if err == nil {
		r.Close()
		t.Fatal("unexpected executable statement persisted as a query result")
	}
	if !errors.As(err, &saveErr) || saveErr.Code != 1235 {
		t.Fatalf("executable statement save: %v, want 1235", err)
	}
	check("SELECT 4 AS n", 4)
	for _, sql := range []string{"SELECT /*!40101 ? */ AS n", "/*!40101 SELECT ? AS n */"} {
		stmt, err := c.Prepare(sql)
		if err != nil {
			t.Fatalf("prepare %s: %v", sql, err)
		}
		r, err := stmt.Execute(31)
		stmt.Close()
		if err != nil {
			t.Fatalf("execute %s: %v", sql, err)
		}
		got, err := r.GetInt(0, 0)
		r.Close()
		if err != nil || got != 31 {
			t.Fatalf("execute %s: got %d, want 31: %v", sql, got, err)
		}
	}
}

func TestExecutableCommentSelectNoCache(t *testing.T) {
	c, err := client.Connect(longDataServer(t), "fixture", "fixture-only", "default", func(c *client.Conn) error {
		c.ReadTimeout = 6 * time.Second
		return nil
	})
	if err != nil {
		t.Fatal(err)
	}
	defer c.Close()
	for _, sql := range []string{
		"CREATE TABLE cache_hint(id INT PRIMARY KEY)",
		"INSERT INTO cache_hint VALUES (7)",
	} {
		r, err := c.Execute(sql)
		if err != nil {
			t.Fatalf("%s: %v", sql, err)
		}
		r.Close()
	}
	check := func(r *mysql.Result, err error) {
		t.Helper()
		if err != nil {
			t.Fatal(err)
		}
		defer r.Close()
		if len(r.Fields) != 1 || string(r.Fields[0].Name) != "id" || len(r.Values) != 1 {
			t.Fatalf("fields=%v rows=%v", r.Fields, r.Values)
		}
		if got, err := r.GetInt(0, 0); err != nil || got != 7 {
			t.Fatalf("value=%d, err=%v; want 7", got, err)
		}
	}
	for _, sql := range []string{
		"SELECT /*!40001 SQL_NO_CACHE */ * FROM `cache_hint`",
		"SELECT SQL_NO_CACHE DISTINCT /*!40001 SQL_NO_CACHE */ id FROM cache_hint",
		"SELECT * FROM (SELECT /*!40001 SQL_NO_CACHE */ id FROM cache_hint) cached",
		"SELECT `sql_no_cache` AS id FROM (SELECT 7 AS `sql_no_cache`) cached",
	} {
		check(c.Execute(sql))
	}
	stmt, err := c.Prepare("SELECT /*!40001 SQL_NO_CACHE */ id FROM cache_hint WHERE id=?")
	if err != nil {
		t.Fatal(err)
	}
	defer stmt.Close()
	check(stmt.Execute(int64(7)))
	var dbErr *mysql.MyError
	if r, err := c.Execute("SELECT 7 /*!40001 SQL_NO_CACHE */"); err == nil {
		r.Close()
		t.Fatal("accepted SQL_NO_CACHE as an alias")
	} else if !errors.As(err, &dbErr) || dbErr.Code != 1064 {
		t.Fatalf("SQL_NO_CACHE outside SELECT options: %v, want 1064", err)
	}
	check(c.Execute("SELECT id FROM cache_hint"))
}

func TestExecutableCommentEmptyPreservesStatus(t *testing.T) {
	c, err := client.Connect(longDataServer(t), "fixture", "fixture-only", "default", func(c *client.Conn) error {
		c.ReadTimeout = 6 * time.Second
		return nil
	})
	if err != nil {
		t.Fatal(err)
	}
	defer c.Close()
	const statusMask = mysql.SERVER_STATUS_AUTOCOMMIT | mysql.SERVER_STATUS_IN_TRANS
	const empty = "/*!40101 -- only a comment */;"
	for _, tc := range []struct {
		sql  string
		want uint16
	}{
		{empty, mysql.SERVER_STATUS_AUTOCOMMIT},
		{"BEGIN", statusMask},
		{empty, statusMask},
		{"ROLLBACK", mysql.SERVER_STATUS_AUTOCOMMIT},
		{"SET autocommit=0", 0},
		{empty, 0},
	} {
		r, err := c.Execute(tc.sql)
		if err != nil {
			t.Fatalf("%s: %v", tc.sql, err)
		}
		got := r.Status & statusMask
		r.Close()
		if got != tc.want {
			t.Fatalf("%s: status=%#x, want %#x", tc.sql, got, tc.want)
		}
	}
}

func TestExecutableCommentLocalInfileNegotiation(t *testing.T) {
	addr := longDataServer(t)
	connect := func(local bool) *client.Conn {
		c, err := client.Connect(addr, "fixture", "fixture-only", "default", func(c *client.Conn) error {
			if local {
				c.SetCapability(mysql.CLIENT_LOCAL_FILES)
			}
			c.ReadTimeout = 6 * time.Second
			return nil
		})
		if err != nil {
			t.Fatal(err)
		}
		t.Cleanup(func() { c.Close() })
		return c
	}
	upload, reader := connect(true), connect(false)
	if r, err := reader.Execute("CREATE TABLE comment_local(id INT PRIMARY KEY)"); err != nil {
		t.Fatal(err)
	} else {
		r.Close()
	}
	const load = "/*!40101 LOAD DATA LOCAL INFILE 'synthetic.csv' INTO TABLE default.comment_local */"
	for _, sql := range []string{
		"CREATE ROLE comment_local_reader",
		"CREATE USER comment_local_user IDENTIFIED BY 'synthetic-user' DEFAULT ROLE comment_local_reader",
	} {
		r, err := reader.Execute(sql)
		if err != nil {
			t.Fatal(err)
		}
		r.Close()
	}
	denied, err := client.Connect(addr, "sys:comment_local_user:comment_local_reader", "synthetic-user", "", func(c *client.Conn) error {
		c.SetCapability(mysql.CLIENT_LOCAL_FILES)
		c.ReadTimeout = 6 * time.Second
		return nil
	})
	if err != nil {
		t.Fatal(err)
	}
	defer denied.Close()
	denied.ResetSequence()
	if err := denied.WritePacket(append(append(make([]byte, 4), mysql.COM_QUERY), load...)); err != nil {
		t.Fatal(err)
	}
	if response, err := denied.ReadPacket(); err != nil || len(response) < 3 || response[0] != mysql.ERR_HEADER || response[1] != (20101&255) || response[2] != (20101>>8) {
		t.Fatalf("unauthorized LOCAL must fail without file request: %x, %v", response, err)
	}
	if r, err := reader.Execute(load); err == nil {
		r.Close()
		t.Fatal("client without LOCAL capability accepted upload")
	} else {
		var dbErr *mysql.MyError
		if !errors.As(err, &dbErr) || dbErr.Code != 1148 {
			t.Fatalf("LOCAL error: %v", err)
		}
	}
	upload.ResetSequence()
	packet := append(make([]byte, 4), mysql.COM_QUERY)
	if err := upload.WritePacket(append(packet, load...)); err != nil {
		t.Fatal(err)
	}
	want := string([]byte{0xfb}) + "synthetic.csv"
	if request, err := upload.ReadPacket(); err != nil || string(request) != want {
		t.Fatalf("LOCAL file request = %x, %v", request, err)
	}
	if err := upload.WritePacket(append(make([]byte, 4), "17\n"...)); err != nil {
		t.Fatal(err)
	}
	if err := upload.WritePacket(make([]byte, 4)); err != nil {
		t.Fatal(err)
	}
	if reply, err := upload.ReadPacket(); err != nil || len(reply) == 0 || reply[0] != mysql.OK_HEADER {
		t.Fatalf("LOCAL completion = %x, %v", reply, err)
	}
	r, err := reader.Execute("SELECT id FROM comment_local")
	if err != nil {
		t.Fatal(err)
	}
	defer r.Close()
	if got, err := r.GetInt(0, 0); err != nil || got != 17 || r.RowNumber() != 1 {
		t.Fatalf("LOCAL committed rows = %d (%d rows), %v", got, r.RowNumber(), err)
	}
}
