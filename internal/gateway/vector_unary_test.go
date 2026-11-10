package gateway

import (
	"database/sql"
	"testing"
)

func TestUnaryVectorsThroughMySQLDriver(t *testing.T) {
	db, stop := startTestServer(t, t.TempDir())
	defer stop()
	execSQL(t, db, "CREATE TABLE v(id INT PRIMARY KEY, a VECF32(3))")
	execSQL(t, db, "INSERT INTO v VALUES(1,'[1,2,3]'),(2,'[-1,-2,3]'),(3,NULL),(4,'[-0.0,0,-0.0]')")
	for _, id := range []int{1, 2, 3, 4, 99} {
		rows, err := db.Query("SELECT abs(a),sqrt(a),a+sqrt(a) FROM v WHERE id=?", id)
		if err != nil {
			t.Fatal(err)
		}
		columns, err := rows.ColumnTypes()
		if err != nil || len(columns) != 3 {
			t.Fatalf("column types: %+v %v", columns, err)
		}
		for _, col := range columns {
			if col.DatabaseTypeName() != "VARCHAR" {
				t.Fatalf("column type: %s", col.DatabaseTypeName())
			}
		}
		if id != 99 {
			var a, b, c sql.NullString
			if !rows.Next() {
				t.Fatal("missing row")
			}
			if err := rows.Scan(&a, &b, &c); err != nil {
				t.Fatal(err)
			}
			switch id {
			case 1:
				if a.String != "[1, 2, 3]" || b.String != "[1, 1.4142135623730951, 1.7320508075688772]" || c.String != "[2, 3.414213562373095, 4.732050807568877]" || !a.Valid || !b.Valid || !c.Valid {
					t.Fatalf("positive: %+v %+v %+v", a, b, c)
				}
			case 2:
				if !a.Valid || a.String != "[1, 2, 3]" || b.Valid || c.Valid {
					t.Fatalf("negative: %+v %+v %+v", a, b, c)
				}
			case 3:
				if a.Valid || b.Valid || c.Valid {
					t.Fatalf("NULL: %+v %+v %+v", a, b, c)
				}
			case 4:
				if a.String != "[-0, 0, -0]" || b.String != "[-0, 0, -0]" || !a.Valid || !b.Valid {
					t.Fatalf("signed zero: %+v %+v", a, b)
				}
			}
		}
		if rows.Next() || rows.Err() != nil {
			t.Fatalf("unexpected extra row: %v", rows.Err())
		}
		_ = rows.Close()
	}
}
