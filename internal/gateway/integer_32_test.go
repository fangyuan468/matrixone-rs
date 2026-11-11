package gateway

import (
	"encoding/binary"
	"encoding/json"
	"errors"
	"testing"

	"github.com/fangyuan468/matrixone-rs/internal/kernel"
	"github.com/go-mysql-org/go-mysql/mysql"
	driver "github.com/go-sql-driver/mysql"
)

func TestInteger32WireMetadataAndEncoding(t *testing.T) {
	for _, tc := range []struct {
		kind     string
		value    string
		length   uint32
		unsigned bool
	}{
		{"int32", "-2147483648", 32, false},
		{"uint32", "4294967295", 32, true},
		{"int", "-9223372036854775808", 64, false},
	} {
		reply := kernel.Reply{Columns: []kernel.Column{{Name: "v", Kind: tc.kind}}, Rows: [][]kernel.Cell{{{Type: "int", Value: json.RawMessage(tc.value)}}}}
		got, err := result(reply, true)
		if err != nil {
			t.Fatal(err)
		}
		field := got.Resultset.Fields[0]
		if field.ColumnLength != tc.length || (field.Flag&mysql.UNSIGNED_FLAG != 0) != tc.unsigned {
			t.Fatalf("%s metadata: %+v", tc.kind, field)
		}
		if tc.kind == "uint32" && (field.Type != mysql.MYSQL_TYPE_LONG || binary.LittleEndian.Uint32(got.Resultset.RowDatas[0][2:]) != ^uint32(0)) {
			t.Fatalf("uint32 binary result: %+v %v", field, got.Resultset.RowDatas[0])
		}
	}
}

func TestInteger32PreparedMySQLAndRestart(t *testing.T) {
	path := t.TempDir()
	db, stop := startTestServer(t, path)
	execSQL(t, db, "CREATE TABLE n(id INT PRIMARY KEY,a INT UNSIGNED,b MEDIUMINT,c MEDIUMINT UNSIGNED)")
	execSQL(t, db, "INSERT INTO n VALUES(1,4294967295,-2147483648,4294967295),(2,0,8388608,16777216)")
	check := func() {
		t.Helper()
		var a, b, c int64
		if err := db.QueryRow("SELECT a,b,c FROM n WHERE a=?", int64(4294967295)).Scan(&a, &b, &c); err != nil || a != 4294967295 || b != -2147483648 || c != 4294967295 {
			t.Fatalf("prepared query: %d %d %d %v", a, b, c, err)
		}
		_, err := db.Exec("UPDATE n SET a=? WHERE id=1", int64(4294967296))
		var sqlError *driver.MySQLError
		if !errors.As(err, &sqlError) || sqlError.Number != 1690 || string(sqlError.SQLState[:]) != "22001" {
			t.Fatalf("overflow: %v", err)
		}
	}
	check()
	stop()
	db, stop = startTestServer(t, path)
	defer stop()
	check()
}
