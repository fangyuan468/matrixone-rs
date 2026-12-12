package gateway

import (
	"errors"
	"testing"
	"time"

	"github.com/fangyuan468/matrixone-rs/internal/kernel"
	"github.com/go-mysql-org/go-mysql/client"
	"github.com/go-mysql-org/go-mysql/mysql"
)

func TestStatisticalAggregatesThroughOrdinaryService(t *testing.T) {
	engine, err := kernel.OpenService(t.TempDir(), "REPEATABLE-READ", false)
	if err != nil {
		t.Fatal(err)
	}
	c, err := client.Connect(startFixtureGateway(t, engine), "fixture", "fixture-only", "default")
	if err != nil {
		t.Fatal(err)
	}
	defer c.Close()
	if err := c.SetDeadline(time.Now().Add(6 * time.Second)); err != nil {
		t.Fatal(err)
	}
	exec := func(sql string) *mysql.Result {
		t.Helper()
		r, err := c.Execute(sql)
		if err != nil {
			t.Fatalf("%s: %v", sql, err)
		}
		return r
	}
	exec("CREATE TABLE moments(id INT PRIMARY KEY,g INT,n BIGINT,d DECIMAL(12,2))").Close()
	exec("INSERT INTO moments VALUES (1,1,2,2.00),(2,1,4,4.00),(3,1,4,4.00),(4,1,NULL,NULL),(5,2,-3,-3.00),(6,3,NULL,NULL)").Close()
	check := func(r *mysql.Result) {
		t.Helper()
		defer r.Close()
		if len(r.Values) != 1 || len(r.Fields) != 5 {
			t.Fatalf("fields=%v values=%v", r.Fields, r.Values)
		}
		for i, v := range []float64{0.888888888888888, 1.3333333333333321, 0.9428090415820629, 1.4142135623730951} {
			got, err := r.GetFloat(0, i)
			if r.Fields[i].Type != mysql.MYSQL_TYPE_DOUBLE || got != v || err != nil {
				t.Fatalf("field %d: type %v, got %.17g, want %.17g, %v", i, r.Fields[i].Type, got, v, err)
			}
		}
		got, err := r.GetString(0, 4)
		if r.Fields[4].Type != mysql.MYSQL_TYPE_DECIMAL || r.Fields[4].Decimal != 8 || got != "0.88888889" || err != nil {
			t.Fatalf("decimal field: %+v %q %v", r.Fields[4], got, err)
		}
	}
	const sql = "SELECT VAR_POP(n), VAR_SAMP(n), STD(n), STDDEV_SAMP(DISTINCT n), VARIANCE(d) FROM moments WHERE g="
	check(exec(sql + "1"))
	stmt, err := c.Prepare(sql + "?")
	if err != nil {
		t.Fatal(err)
	}
	defer stmt.Close()
	result, err := stmt.Execute(1)
	if err != nil {
		t.Fatal(err)
	}
	check(result)
	for _, probe := range []struct {
		filter string
		null   bool
	}{{"2", false}, {"3", true}, {"0", true}} {
		result := exec("SELECT STDDEV_POP(n), VAR_SAMP(n) FROM moments WHERE g=" + probe.filter)
		if len(result.Values) != 1 {
			t.Fatalf("filter %s: %v", probe.filter, result.Values)
		}
		popNull, popErr := result.IsNull(0, 0)
		samNull, samErr := result.IsNull(0, 1)
		pop, popValErr := result.GetFloat(0, 0)
		if popNull != probe.null || !samNull || popErr != nil || samErr != nil || (!probe.null && (pop != 0 || popValErr != nil)) {
			t.Fatalf("filter %s: %v %v %v", probe.filter, result.Values, popErr, samErr)
		}
		result.Close()
	}
	result = exec("SELECT a.g,VAR_POP(a.n) AS v FROM moments a JOIN moments b ON a.id=b.id GROUP BY a.g HAVING VAR_POP(a.n)>0 ORDER BY v")
	if g, e := result.GetInt(0, 0); len(result.Values) != 1 || g != 1 || e != nil {
		t.Fatalf("group, join and having: %v %v", result.Values, e)
	}
	result.Close()
	result = exec("SELECT VAR_POP(x),VAR_SAMP(x) FROM (SELECT 1000000000e0 AS x UNION ALL SELECT 1000000001e0) t")
	for i := 0; i < 2; i++ {
		v, err := result.GetFloat(0, i)
		if len(result.Values) != 1 || v != 0 || err != nil {
			t.Fatalf("near cancellation column %d: %v %v", i, result.Values, err)
		}
	}
	result.Close()
	for _, probe := range []struct {
		sql  string
		code uint16
	}{
		{"SELECT VAR_POP('3')", 20203},
		{"SELECT VAR_POP(TRUE)", 20203},
		{"SELECT VAR_POP()", 1064},
		{"SELECT VAR_SAMP(1,3)", 1064},
		{"SELECT VAR_POP(STDDEV(1))", 1149},
		{"SELECT 1 WHERE VAR_POP(1)>0", 1149},
		{"CREATE VIEW moments_view AS SELECT VAR_POP(n) FROM moments", 1235},
	} {
		var e *mysql.MyError
		if _, err := c.Execute(probe.sql); !errors.As(err, &e) || e.Code != probe.code {
			t.Fatalf("%s: got %v, want error %d", probe.sql, err, probe.code)
		}
	}
}
