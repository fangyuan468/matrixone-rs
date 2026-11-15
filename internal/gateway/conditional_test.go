package gateway

import (
	"database/sql"
	"testing"
)

func TestConditionalExpressionsTextAndPrepared(t *testing.T) {
	db, stop := startTestServer(t, t.TempDir())
	defer stop()
	execSQL(t, db, "CREATE TABLE conditional_values(id INT PRIMARY KEY,i INT,s VARCHAR(10))")
	execSQL(t, db, "INSERT INTO conditional_values VALUES(1,1,NULL),(2,NULL,'two')")
	for _, prepared := range []bool{false, true} {
		query := "SELECT CASE WHEN i=1 THEN 'one' ELSE s END AS x,COALESCE(i,0) AS n,NULLIF(i,1) AS z FROM conditional_values WHERE id="
		var rows *sql.Rows
		var err error
		if prepared {
			rows, err = db.Query(query+"?", 1)
		} else {
			rows, err = db.Query(query + "1")
		}
		if err != nil {
			t.Fatal(err)
		}
		columns, err := rows.ColumnTypes()
		if err != nil || len(columns) != 3 || columns[0].DatabaseTypeName() != "VARCHAR" ||
			columns[1].DatabaseTypeName() != "BIGINT" || columns[2].DatabaseTypeName() != "INT" {
			t.Fatalf("prepared %v metadata: %+v %v", prepared, columns, err)
		}
		var value string
		var number int64
		var null sql.NullInt64
		if !rows.Next() || rows.Scan(&value, &number, &null) != nil || value != "one" || number != 1 || null.Valid || rows.Next() || rows.Err() != nil {
			t.Fatalf("prepared %v: %q %d %+v %v", prepared, value, number, null, rows.Err())
		}
		rows.Close()
	}
	statement, err := db.Prepare("SELECT IF(?, 'yes', 'no') AS x")
	if err != nil {
		t.Fatal(err)
	}
	defer statement.Close()
	for _, tc := range []struct {
		parameter any
		want      string
	}{{1, "yes"}, {nil, "no"}} {
		var value string
		if err := statement.QueryRow(tc.parameter).Scan(&value); err != nil || value != tc.want {
			t.Fatalf("IF(%v): %q, %v", tc.parameter, value, err)
		}
	}
}

func TestConditionalDecimal256ResultsCrossNativeWire(t *testing.T) {
	db, stop := startTestServer(t, t.TempDir())
	defer stop()
	query := "SELECT COALESCE(CAST(1 AS DECIMAL(38,0)),CAST(0.5 AS DECIMAL(30,30)))," +
		"COALESCE(CAST(1 AS DECIMAL(38,0)),CAST(0.5 AS DECIMAL(38,38)))"
	for _, prepared := range []bool{false, true} {
		var rows *sql.Rows
		var err error
		if prepared {
			var statement *sql.Stmt
			statement, err = db.Prepare(query)
			if err == nil {
				rows, err = statement.Query()
			}
			if statement != nil {
				defer statement.Close()
			}
		} else {
			rows, err = db.Query(query)
		}
		if err != nil {
			t.Fatalf("prepared=%v: %v", prepared, err)
		}
		columns, err := rows.ColumnTypes()
		if err != nil || len(columns) != 2 {
			t.Fatalf("prepared=%v metadata: %v", prepared, err)
		}
		for i, wantPrecision := range []int64{68, 76} {
			precision, scale, ok := columns[i].DecimalSize()
			if !ok || precision != wantPrecision || scale != 30+int64(i)*8 {
				t.Fatalf("prepared=%v column=%d precision=%d scale=%d ok=%v", prepared, i, precision, scale, ok)
			}
		}
		var decimal256, maximum string
		if !rows.Next() || rows.Scan(&decimal256, &maximum) != nil ||
			decimal256 != "1.000000000000000000000000000000" ||
			maximum != "1.00000000000000000000000000000000000000" || rows.Next() || rows.Err() != nil {
			t.Fatalf("prepared=%v values=%q %q: %v", prepared, decimal256, maximum, rows.Err())
		}
		rows.Close()
	}
}
