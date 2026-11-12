package gateway

import (
	"database/sql"
	"errors"
	"testing"

	driver "github.com/go-sql-driver/mysql"
)

func TestScalarDivisionPreparedClient(t *testing.T) {
	db, stop := startTestServer(t, t.TempDir())
	defer stop()
	if _, err := db.Exec("CREATE TABLE division_values(a INT, b INT, f FLOAT, g FLOAT)"); err != nil {
		t.Fatal(err)
	}
	if _, err := db.Exec("INSERT INTO division_values VALUES(7,2,7,2)"); err != nil {
		t.Fatal(err)
	}
	stmt, err := db.Prepare("SELECT a%b, a DIV b, a/b, f%g, f/g FROM division_values WHERE a=?")
	if err != nil {
		t.Fatal(err)
	}
	defer stmt.Close()
	rows, err := stmt.Query(7)
	if err != nil {
		t.Fatal(err)
	}
	defer rows.Close()
	columns, err := rows.ColumnTypes()
	if err != nil || len(columns) != 5 || columns[0].DatabaseTypeName() != "INT" || columns[1].DatabaseTypeName() != "BIGINT" || columns[2].DatabaseTypeName() != "DOUBLE" || columns[3].DatabaseTypeName() != "FLOAT" || columns[4].DatabaseTypeName() != "FLOAT" {
		t.Fatalf("division metadata: %v %v", columns, err)
	}
	var remainder, quotient int64
	var ratio, floatRemainder, floatRatio float64
	if !rows.Next() || rows.Scan(&remainder, &quotient, &ratio, &floatRemainder, &floatRatio) != nil || remainder != 1 || quotient != 3 || ratio != 3.5 || floatRemainder != 1 || floatRatio != 3.5 {
		t.Fatalf("division values: %d %d %g %g %g %v", remainder, quotient, ratio, floatRemainder, floatRatio, rows.Err())
	}
	var zero sql.NullInt64
	if err := db.QueryRow("SELECT ? DIV ?", 7, 0).Scan(&zero); err != nil || zero.Valid {
		t.Fatalf("division by zero: %+v %v", zero, err)
	}
	_, err = db.Exec("INSERT INTO division_values(a) VALUES(? DIV ?)", 7, 0)
	var sqlError *driver.MySQLError
	if !errors.As(err, &sqlError) || sqlError.Number != 1365 || string(sqlError.SQLState[:]) != "22001" {
		t.Fatalf("division in prepared write: %v", err)
	}
	var count int
	if err := db.QueryRow("SELECT COUNT(*) FROM division_values").Scan(&count); err != nil || count != 1 {
		t.Fatalf("failed write changed rows: %d %v", count, err)
	}
}
