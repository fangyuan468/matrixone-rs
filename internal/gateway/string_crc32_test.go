package gateway

import (
	"context"
	"database/sql"
	"testing"
)

func TestStringCRC32OrdinaryPreparedJSONAndSessionReads(t *testing.T) {
	db, stop := startTestServer(t, t.TempDir())
	defer stop()
	execSQL(t, db, "CREATE TABLE crc_client(id INT,j JSON,b BLOB)")
	execSQL(t, db, `INSERT INTO crc_client VALUES(1,'{"t1":"a"}',X'ff000180'),(2,NULL,NULL)`)
	query := "SELECT CRC32(j) AS checksum,CRC32(b) FROM crc_client ORDER BY id"
	for _, prepared := range []bool{false, true} {
		var rows *sql.Rows
		var err error
		if prepared {
			stmt, e := db.Prepare(query)
			if e != nil {
				t.Fatal(e)
			}
			defer stmt.Close()
			rows, err = stmt.Query()
		} else {
			rows, err = db.Query(query)
		}
		if err != nil {
			t.Fatal(err)
		}
		columns, err := rows.ColumnTypes()
		if err != nil || len(columns) != 2 {
			t.Fatalf("metadata: %v", err)
		}
		for _, c := range columns {
			if c.DatabaseTypeName() != "UNSIGNED INT" {
				t.Fatal(c.DatabaseTypeName())
			}
		}
		if columns[0].Name() != "checksum" {
			t.Fatal(columns[0].Name())
		}
		var a, b uint64
		if !rows.Next() {
			t.Fatal(rows.Err())
		}
		if err = rows.Scan(&a, &b); err != nil || a != 3719146973 || b != 199388044 {
			t.Fatalf("%d %d %v", a, b, err)
		}
		if !rows.Next() {
			t.Fatal(rows.Err())
		}
		var x, y sql.NullInt64
		if err = rows.Scan(&x, &y); err != nil || x.Valid || y.Valid {
			t.Fatalf("%v %v %v", x, y, err)
		}
		if rows.Next() || rows.Err() != nil {
			t.Fatal(rows.Err())
		}
		rows.Close()
	}
	ctx := context.Background()
	conn, err := db.Conn(ctx)
	if err != nil {
		t.Fatal(err)
	}
	defer conn.Close()
	if _, err = conn.ExecContext(ctx, "SET @a='123456789'"); err != nil {
		t.Fatal(err)
	}
	stmt, err := conn.PrepareContext(ctx, "SELECT CRC32(@a),CRC32(?)")
	if err != nil {
		t.Fatal(err)
	}
	defer stmt.Close()
	var a, b uint64
	if err = stmt.QueryRowContext(ctx, []byte{255, 0, 1, 128}).Scan(&a, &b); err != nil || a != 3421780262 || b != 199388044 {
		t.Fatalf("%d %d %v", a, b, err)
	}
	if _, err = conn.ExecContext(ctx, "SET @a=''"); err != nil {
		t.Fatal(err)
	}
	if err = stmt.QueryRowContext(ctx, "123456789").Scan(&a, &b); err != nil || a != 0 || b != 3421780262 {
		t.Fatalf("%d %d %v", a, b, err)
	}
	other, err := db.Conn(ctx)
	if err != nil {
		t.Fatal(err)
	}
	defer other.Close()
	var missing sql.NullString
	if err = other.QueryRowContext(ctx, "SELECT @a").Scan(&missing); err != nil || missing.Valid {
		t.Fatalf("session isolation: %v %v", missing, err)
	}
}
