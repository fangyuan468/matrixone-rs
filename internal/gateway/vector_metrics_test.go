package gateway

import (
	"database/sql"
	"encoding/json"
	"testing"

	"github.com/fangyuan468/matrixone-rs/internal/kernel"
	"github.com/go-mysql-org/go-mysql/mysql"
)

func TestVectorMetricMetadataAndClientRows(t *testing.T) {
	for _, binary := range []bool{false, true} {
		reply := kernel.Reply{Columns: []kernel.Column{{Name: "score", Kind: "vector_metric"}},
			Rows: [][]kernel.Cell{{{Type: "float", Value: json.RawMessage("-11.0")}}, {{Type: "null"}}}}
		got, err := result(reply, binary)
		if err != nil {
			t.Fatal(err)
		}
		field := got.Resultset.Fields[0]
		if field.Type != mysql.MYSQL_TYPE_DOUBLE || field.Charset != 63 || field.ColumnLength != 53 || field.Flag != 0 || field.Decimal != 0 {
			t.Fatalf("binary %v: unexpected field %+v", binary, field)
		}
		if len(got.Resultset.RowDatas) != 2 {
			t.Fatalf("binary %v: rows lost", binary)
		}
	}
	db, stop := startTestServer(t, t.TempDir())
	defer stop()
	execSQL(t, db, "CREATE TABLE v(id INT PRIMARY KEY, embedding VECF32(3))")
	execSQL(t, db, "INSERT INTO v VALUES(1,'[1,2,3]'),(2,NULL)")
	for _, query := range []string{
		"SELECT inner_product(embedding,'[3,1,2]') AS score FROM v ORDER BY id",
		"SELECT inner_product(embedding,?) AS score FROM v ORDER BY id",
	} {
		var rows *sql.Rows
		var err error
		if query == "SELECT inner_product(embedding,?) AS score FROM v ORDER BY id" {
			rows, err = db.Query(query, "[3,1,2]")
		} else {
			rows, err = db.Query(query)
		}
		if err != nil {
			t.Fatal(err)
		}
		columns, err := rows.ColumnTypes()
		if err != nil || len(columns) != 1 || columns[0].Name() != "score" || columns[0].DatabaseTypeName() != "DOUBLE" {
			t.Fatalf("metadata: %+v %v", columns, err)
		}
		var values []sql.NullFloat64
		for rows.Next() {
			var value sql.NullFloat64
			if err := rows.Scan(&value); err != nil {
				t.Fatal(err)
			}
			values = append(values, value)
		}
		err = rows.Err()
		_ = rows.Close()
		if err != nil || len(values) != 2 || !values[0].Valid || values[0].Float64 != -11 || values[1].Valid {
			t.Fatalf("values: %+v %v", values, err)
		}
	}
}

func TestNormalizeVectorMetadataAndPreparedClient(t *testing.T) {
	for _, binary := range []bool{false, true} {
		reply := kernel.Reply{Columns: []kernel.Column{{Name: "v", Kind: "vector_normalized", Dimension: 3}},
			Rows: [][]kernel.Cell{{{Type: "vector", Value: json.RawMessage(`[0.26726124,0.5345225,0.80178374]`)}}}}
		got, err := result(reply, binary)
		if err != nil {
			t.Fatal(err)
		}
		field := got.Resultset.Fields[0]
		if field.Type != mysql.MYSQL_TYPE_VARCHAR || field.Charset != 33 || field.ColumnLength != 9 || field.Flag != 0 {
			t.Fatalf("binary %v: unexpected vector field %+v", binary, field)
		}
		reply.Columns[0].Dimension = 0
		if _, err := result(reply, binary); err == nil {
			t.Fatal("accepted missing vector dimension")
		}
	}
	db, stop := startTestServer(t, t.TempDir())
	defer stop()
	execSQL(t, db, "CREATE TABLE v(id INT PRIMARY KEY, a VECF32(3), b VECF64(3))")
	execSQL(t, db, "INSERT INTO v VALUES(1,'[1,2,3]','[1,2,3]'),(2,NULL,NULL)")
	for _, id := range []int{1, 2} {
		rows, err := db.Query("SELECT normalize_l2(a),normalize_l2(b) FROM v WHERE id=?", id)
		if err != nil {
			t.Fatal(err)
		}
		columns, err := rows.ColumnTypes()
		if err != nil || len(columns) != 2 || columns[0].DatabaseTypeName() != "VARCHAR" {
			t.Fatalf("metadata: %+v %v", columns, err)
		}
		var a, b sql.NullString
		if !rows.Next() {
			t.Fatal("missing normalized row")
		}
		if err := rows.Scan(&a, &b); err != nil {
			t.Fatal(err)
		}
		_ = rows.Close()
		if id == 1 && (a.String != "[0.26726124, 0.5345225, 0.80178374]" || b.String != "[0.2672612419124244, 0.5345224838248488, 0.8017837257372732]") {
			t.Fatalf("normalized values: %+v %+v", a, b)
		}
		if id == 2 && (a.Valid || b.Valid) {
			t.Fatalf("NULL vectors: %+v %+v", a, b)
		}
	}
}
