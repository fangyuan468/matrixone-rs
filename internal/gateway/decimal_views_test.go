package gateway

import (
	"database/sql"
	"testing"

	"github.com/go-mysql-org/go-mysql/client"
	"github.com/go-mysql-org/go-mysql/mysql"
)

func TestDecimalViewWireScales(t *testing.T) {
	c, err := client.Connect(longDataServer(t), "fixture", "fixture-only", "default")
	if err != nil {
		t.Fatal(err)
	}
	defer c.Close()
	for _, q := range []string{
		"CREATE TABLE wire_decimals(d DECIMAL(20,2))",
		"INSERT INTO wire_decimals VALUES(9007199254740993.25)",
		"CREATE VIEW wire_view AS SELECT d+0.25 AS a,d*2.00 AS b,d/2 AS c FROM wire_decimals",
	} {
		if _, err := c.Execute(q); err != nil {
			t.Fatal(err)
		}
	}
	for _, prepared := range []bool{false, true} {
		var result *mysql.Result
		if prepared {
			stmt, err := c.Prepare("SELECT a,b,c FROM wire_view")
			if err != nil {
				t.Fatal(err)
			}
			defer stmt.Close()
			result, err = stmt.Execute()
		} else {
			result, err = c.Execute("SELECT a,b,c FROM wire_view")
		}
		if err != nil {
			t.Fatal(err)
		}
		for i, scale := range []uint8{2, 4, 8} {
			field := result.Fields[i]
			if field.Type != mysql.MYSQL_TYPE_DECIMAL || field.Decimal != scale {
				t.Fatalf("prepared=%v field %d: %+v", prepared, i, field)
			}
		}
		result.Close()
	}
}

// All rows are synthetic; the server listens on a temporary loopback port.
func TestDecimalViewsPreparedAndRestart(t *testing.T) {
	path := t.TempDir()
	db, stop := startTestServer(t, path)
	defer func() { stop() }()
	for _, q := range []string{
		"CREATE TABLE decimals(id INT PRIMARY KEY,d DECIMAL(20,2))",
		"INSERT INTO decimals VALUES(1,9007199254740993.25),(2,-2.50),(3,NULL)",
		"CREATE VIEW decimal_v AS SELECT id,d+0.25 AS a,d*2.00 AS b FROM decimals",
		"CREATE VIEW decimal_nested AS SELECT id,a+0.50 AS a FROM decimal_v",
	} {
		execSQL(t, db, q)
	}
	check := func(db *sql.DB) {
		t.Helper()
		stmt, err := db.Prepare("SELECT a,b FROM decimal_v WHERE id=?")
		if err != nil {
			t.Fatal(err)
		}
		defer stmt.Close()
		rows, err := stmt.Query(1)
		if err != nil {
			t.Fatal(err)
		}
		defer rows.Close()
		columns, err := rows.ColumnTypes()
		if err != nil || len(columns) != 2 || columns[0].DatabaseTypeName() != "DECIMAL" || columns[1].DatabaseTypeName() != "DECIMAL" {
			t.Fatalf("decimal metadata: %v %v", columns, err)
		}
		var a, b string
		if !rows.Next() {
			t.Fatalf("missing row: %v", rows.Err())
		}
		if err := rows.Scan(&a, &b); err != nil || a != "9007199254740993.50" || b != "18014398509481986.5000" {
			t.Fatalf("decimal values: %q %q %v", a, b, err)
		}
		if err := db.QueryRow("SELECT a FROM decimal_nested WHERE id=1").Scan(&a); err != nil || a != "9007199254740994.00" {
			t.Fatalf("nested value: %q %v", a, err)
		}
		var null sql.NullString
		if err := db.QueryRow("SELECT a FROM decimal_v WHERE id=3").Scan(&null); err != nil || null.Valid {
			t.Fatalf("NULL: %+v %v", null, err)
		}
	}
	check(db)
	stop()
	db, stop = startTestServer(t, path)
	check(db)
}
