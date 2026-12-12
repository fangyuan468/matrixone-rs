package gateway

import (
	"testing"
	"time"

	"github.com/go-mysql-org/go-mysql/client"
	"github.com/go-mysql-org/go-mysql/mysql"
)

func TestDataBranchDiffDirectResultMetadata(t *testing.T) {
	c, err := client.Connect(longDataServer(t), "fixture", "fixture-only", "default")
	if err != nil {
		t.Fatal(err)
	}
	defer c.Close()
	if err := c.SetDeadline(time.Now().Add(6 * time.Second)); err != nil {
		t.Fatal(err)
	}
	for _, query := range []string{
		"CREATE TABLE a(id INT PRIMARY KEY, v VARCHAR(10), c CHAR(4), n SMALLINT UNSIGNED)",
		"CREATE TABLE b(id INT PRIMARY KEY, v VARCHAR(10), c CHAR(4), n SMALLINT UNSIGNED)",
		"INSERT INTO a VALUES(1,'seen','x',4)",
	} {
		if _, err := c.Execute(query); err != nil {
			t.Fatal(err)
		}
	}
	type shape struct {
		name string
		kind byte
		flag uint16
	}
	for _, test := range []struct {
		sql    string
		fields []shape
		rows   int
	}{
		{"DATA BRANCH DIFF a AGAINST b", []shape{
			{"diff a against b", mysql.MYSQL_TYPE_VARCHAR, 0}, {"flag", mysql.MYSQL_TYPE_VARCHAR, 0},
			{"id", mysql.MYSQL_TYPE_LONG, 0}, {"v", mysql.MYSQL_TYPE_VAR_STRING, 0},
			{"c", mysql.MYSQL_TYPE_STRING, 0}, {"n", mysql.MYSQL_TYPE_SHORT, mysql.UNSIGNED_FLAG},
		}, 1},
		{"DATA BRANCH DIFF b AGAINST b COLUMNS (v) OUTPUT LIMIT 1", []shape{
			{"diff b against b", mysql.MYSQL_TYPE_VARCHAR, 0}, {"flag", mysql.MYSQL_TYPE_VARCHAR, 0},
			{"v", mysql.MYSQL_TYPE_VAR_STRING, 0},
		}, 0},
		{"DATA BRANCH DIFF default.a AGAINST default.b OUTPUT SUMMARY", []shape{
			{"metric", mysql.MYSQL_TYPE_VARCHAR, 0}, {"default.a", mysql.MYSQL_TYPE_LONGLONG, 0},
			{"default.b", mysql.MYSQL_TYPE_LONGLONG, 0},
		}, 3},
		{"DATA BRANCH DIFF a AGAINST b OUTPUT COUNT", []shape{{"COUNT(*)", mysql.MYSQL_TYPE_LONGLONG, 0}}, 1},
	} {
		t.Run(test.sql, func(t *testing.T) {
			r, err := c.Execute(test.sql)
			if err != nil {
				t.Fatal(err)
			}
			defer r.Close()
			if len(r.Fields) != len(test.fields) || len(r.Values) != test.rows {
				t.Fatalf("fields: %d; rows: %d", len(r.Fields), len(r.Values))
			}
			for i, field := range r.Fields {
				want := test.fields[i]
				if string(field.Name) != want.name || field.Type != want.kind || field.Flag != want.flag ||
					field.Charset != 0 || field.ColumnLength != 0 || field.Decimal != 0 {
					t.Fatalf("column %d: %+v; want %+v with zero charset, width and decimals", i, field, want)
				}
			}
		})
	}
	r, err := c.Execute("SELECT v FROM a")
	if err != nil {
		t.Fatal(err)
	}
	defer r.Close()
	if f := r.Fields[0]; f.Type != mysql.MYSQL_TYPE_VAR_STRING || f.Charset != 33 || f.ColumnLength == 0 {
		t.Fatalf("ordinary projection metadata: %+v", f)
	}
}
