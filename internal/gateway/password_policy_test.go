package gateway

import (
	"database/sql"
	"encoding/json"
	"testing"

	"github.com/fangyuan468/matrixone-rs/internal/kernel"
	"github.com/go-mysql-org/go-mysql/mysql"
)

func TestPasswordPolicyVariableWireAndArithmetic(t *testing.T) {
	reply := kernel.Reply{Columns: []kernel.Column{{Name: "@@validate_password.length", Kind: "system_variable"}},
		Rows: [][]kernel.Cell{{{Type: "int", Value: json.RawMessage("12")}}}}
	for _, binaryRows := range []bool{false, true} {
		got, err := result(reply, binaryRows)
		if err != nil {
			t.Fatal(err)
		}
		field := got.Resultset.Fields[0]
		if field.Type != mysql.MYSQL_TYPE_BLOB || field.Charset != 33 || field.ColumnLength != 0 || field.Flag != 0 {
			t.Fatalf("binary %v: unexpected variable metadata %+v", binaryRows, field)
		}
		want := "\x0212"
		if binaryRows {
			want = "\x00\x00" + want
		}
		if row := string(got.Resultset.RowDatas[0]); row != want {
			t.Fatalf("binary %v: unexpected variable row %q", binaryRows, row)
		}
	}
	db, stop := startTestServer(t, t.TempDir())
	defer stop()
	execSQL(t, db, "SET GLOBAL validate_password.length = 12")
	for _, prepared := range []bool{false, true} {
		var rows *sql.Rows
		var err error
		if prepared {
			stmt, prepErr := db.Prepare("SELECT @@global.validate_password.length")
			if prepErr != nil {
				t.Fatal(prepErr)
			}
			defer stmt.Close()
			rows, err = stmt.Query()
		} else {
			rows, err = db.Query("SELECT @@global.validate_password.length")
		}
		if err != nil {
			t.Fatal(err)
		}
		cols, err := rows.Columns()
		if err != nil || len(cols) != 1 || cols[0] != "@@validate_password.length" {
			t.Fatalf("prepared %v columns: %v %v", prepared, cols, err)
		}
		var value int
		if !rows.Next() || rows.Scan(&value) != nil || value != 12 {
			t.Fatalf("prepared %v value: %d %v", prepared, value, rows.Err())
		}
		_ = rows.Close()
	}
	var sum int
	if err := db.QueryRow("SELECT @@global.validate_password.length + 1").Scan(&sum); err != nil || sum != 13 {
		t.Fatalf("variable arithmetic: %d %v", sum, err)
	}
}
