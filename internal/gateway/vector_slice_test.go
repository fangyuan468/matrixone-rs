package gateway

import (
	"database/sql"
	"encoding/json"
	"testing"

	"github.com/fangyuan468/matrixone-rs/internal/kernel"
	"github.com/go-mysql-org/go-mysql/mysql"
)

func TestVectorSliceThroughMySQLDriver(t *testing.T) {
	db, stop := startTestServer(t, t.TempDir())
	defer stop()
	execSQL(t, db, "CREATE TABLE v(id INT PRIMARY KEY, f VECF32(3))")
	execSQL(t, db, "INSERT INTO v VALUES(1,'[1,2,3]'),(2,NULL)")
	for _, test := range []struct {
		id, start int
		want      sql.NullString
	}{
		{1, 2, sql.NullString{String: "[2, 3]", Valid: true}},
		{1, 4, sql.NullString{String: "[]", Valid: true}},
		{2, 1, sql.NullString{}},
	} {
		var got sql.NullString
		if err := db.QueryRow("SELECT subvector(f,?) FROM v WHERE id=?", test.start, test.id).Scan(&got); err != nil || got != test.want {
			t.Fatalf("slice: %+v %v", got, err)
		}
	}
	execSQL(t, db, "UPDATE v SET f=subvector(f,4) WHERE id=1")
	var stored string
	if err := db.QueryRow("SELECT f FROM v WHERE id=1").Scan(&stored); err != nil || stored != "[]" {
		t.Fatalf("stored empty vector: %q %v", stored, err)
	}
}

func TestEmptyVectorWireMetadataAndInvalidNativeNull(t *testing.T) {
	for _, binary := range []bool{false, true} {
		reply := kernel.Reply{Columns: []kernel.Column{{Name: "v", Kind: "vector", Dimension: 65535}}, Rows: [][]kernel.Cell{{{Type: "vector", Value: json.RawMessage(`[]`)}}}}
		got, err := result(reply, binary)
		if err != nil {
			t.Fatal(err)
		}
		field := got.Resultset.Fields[0]
		if field.Type != mysql.MYSQL_TYPE_VARCHAR || field.Charset != 33 || field.ColumnLength != 196605 {
			t.Fatalf("metadata: %+v", field)
		}
		reply.Rows[0][0].Value = json.RawMessage(`null`)
		if _, err := result(reply, binary); err == nil {
			t.Fatal("accepted null as a vector array")
		}
	}
}
