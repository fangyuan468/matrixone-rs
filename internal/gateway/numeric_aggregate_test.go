package gateway

import (
	"database/sql"
	"testing"
)

func TestNumericAggregatesTextAndPrepared(t *testing.T) {
	db, stop := startTestServer(t, t.TempDir())
	defer stop()
	execSQL(t, db, "CREATE TABLE n(g INT,i INT,u INT UNSIGNED,d DECIMAL(10,2))")
	execSQL(t, db, "INSERT INTO n VALUES(1,1,1,0.01),(1,2,2,0.02),(1,2,2,0.02),(2,NULL,NULL,NULL)")
	for _, prepared := range []bool{false, true} {
		var rows *sql.Rows
		var err error
		query := "SELECT SUM(i),AVG(i),SUM(DISTINCT u),SUM(d),AVG(d) FROM n WHERE g="
		if prepared {
			rows, err = db.Query(query+"?", 1)
		} else {
			rows, err = db.Query(query + "1")
		}
		if err != nil {
			t.Fatal(err)
		}
		columns, err := rows.ColumnTypes()
		if err != nil || len(columns) != 5 {
			t.Fatalf("prepared %v metadata: %v", prepared, err)
		}
		for i, want := range []string{"BIGINT", "DOUBLE", "UNSIGNED BIGINT", "DECIMAL", "DECIMAL"} {
			if got := columns[i].DatabaseTypeName(); got != want {
				t.Fatalf("prepared %v column %d: got %q, want %q", prepared, i, got, want)
			}
		}
		var sum int64
		var avg float64
		var unsigned uint64
		var sumDecimal, avgDecimal string
		if !rows.Next() || rows.Scan(&sum, &avg, &unsigned, &sumDecimal, &avgDecimal) != nil ||
			sum != 5 || avg != 5.0/3.0 || unsigned != 3 || sumDecimal != "0.05" || avgDecimal != "0.01666667" || rows.Next() || rows.Err() != nil {
			t.Fatalf("prepared %v results: %d %v %d %q %q %v", prepared, sum, avg, unsigned, sumDecimal, avgDecimal, rows.Err())
		}
		rows.Close()
	}
	var sum sql.NullInt64
	var avg sql.NullFloat64
	if err := db.QueryRow("SELECT SUM(i),AVG(i) FROM n WHERE g=?", 2).Scan(&sum, &avg); err != nil || sum.Valid || avg.Valid {
		t.Fatalf("all NULL: %+v %+v %v", sum, avg, err)
	}
}
