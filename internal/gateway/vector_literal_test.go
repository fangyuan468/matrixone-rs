package gateway

import (
	"errors"
	"testing"

	driver "github.com/go-sql-driver/mysql"
)

func TestVectorLiteralMySQLResultsAndErrors(t *testing.T) {
	db, stop := startTestServer(t, t.TempDir())
	defer stop()
	execSQL(t, db, "CREATE TABLE v(id INT PRIMARY KEY, f VECF32(3))")
	execSQL(t, db, "INSERT INTO v VALUES(1,'[1,2,3]')")
	execSQL(t, db, "UPDATE v SET f=? WHERE id=1", "[+1,0_2,3.]")
	var value string
	if err := db.QueryRow("SELECT f FROM v WHERE id=1").Scan(&value); err != nil || value != "[1, 2, 3]" {
		t.Fatalf("valid parameter: %q %v", value, err)
	}
	for _, tc := range []struct {
		query   string
		code    uint16
		message string
	}{
		{"UPDATE v SET f='[1,bad,3]' WHERE id=1", 20101, "internal error: error while casting bad to FLOAT"},
		{"UPDATE v SET f='[1,2]' WHERE id=1", 20301, "invalid input: expected vector dimension 3 != actual dimension 2."},
	} {
		_, err := db.Exec(tc.query)
		var mysqlErr *driver.MySQLError
		if !errors.As(err, &mysqlErr) || mysqlErr.Number != tc.code || string(mysqlErr.SQLState[:]) != "HY000" || mysqlErr.Message != tc.message {
			t.Fatalf("%s: %v", tc.query, err)
		}
	}
	if _, err := db.Exec("UPDATE v SET f=? WHERE id=1", "[1,2]"); err == nil {
		t.Fatal("invalid prepared parameter unexpectedly succeeded")
	}
	if err := db.QueryRow("SELECT f FROM v WHERE id=1").Scan(&value); err != nil || value != "[1, 2, 3]" {
		t.Fatalf("failed writes changed row: %q %v", value, err)
	}
}
