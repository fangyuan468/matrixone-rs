package gateway

import (
	"bytes"
	"context"
	"database/sql"
	"testing"
)

func TestStringAESOrdinaryPreparedValuesTypesAndSessionMode(t *testing.T) {
	db, stop := startTestServer(t, t.TempDir())
	defer stop()
	ctx := context.Background()
	conn, err := db.Conn(ctx)
	if err != nil {
		t.Fatal(err)
	}
	defer conn.Close()
	query := "SELECT AES_ENCRYPT('',''),AES_DECRYPT(X'0143db63ee66b0cdff9f69917680151e',''),AES_DECRYPT(AES_ENCRYPT(X'00ffc0800d0a','k'),'k'),AES_ENCRYPT(NULL,'k')"
	for _, prepared := range []bool{false, true} {
		var rows *sql.Rows
		if prepared {
			stmt, e := conn.PrepareContext(ctx, query)
			if e != nil {
				t.Fatal(e)
			}
			defer stmt.Close()
			rows, err = stmt.QueryContext(ctx)
		} else {
			rows, err = conn.QueryContext(ctx, query)
		}
		if err != nil {
			t.Fatal(err)
		}
		types, e := rows.ColumnTypes()
		if e != nil || len(types) != 4 {
			t.Fatalf("metadata: %v", e)
		}
		for i, typ := range types {
			if typ.DatabaseTypeName() != "BLOB" {
				t.Fatalf("prepared=%v column=%d type=%s", prepared, i, typ.DatabaseTypeName())
			}
		}
		if !rows.Next() {
			t.Fatal(rows.Err())
		}
		var encoded, empty, raw []byte
		var null sql.NullString
		if err := rows.Scan(&encoded, &empty, &raw, &null); err != nil {
			t.Fatal(err)
		}
		if !bytes.Equal(encoded, []byte{1, 0x43, 0xdb, 0x63, 0xee, 0x66, 0xb0, 0xcd, 0xff, 0x9f, 0x69, 0x91, 0x76, 0x80, 0x15, 0x1e}) || empty == nil || len(empty) != 0 || !bytes.Equal(raw, []byte{0, 255, 192, 128, 13, 10}) || null.Valid {
			t.Fatalf("prepared=%v encoded=%x empty=%v raw=%x null=%+v", prepared, encoded, empty, raw, null)
		}
		if rows.Next() || rows.Err() != nil {
			t.Fatal(rows.Err())
		}
		rows.Close()
	}
	stmt, err := conn.PrepareContext(ctx, "SELECT HEX(AES_ENCRYPT(?,?,?)),AES_DECRYPT(AES_ENCRYPT(?,?,?),?,?)")
	if err != nil {
		t.Fatal(err)
	}
	defer stmt.Close()
	var ecb string
	var raw []byte
	args := []any{"Hello World", []byte{0, 1, 2}, "0123456789abcdef", []byte{0, 255, 128}, "key", "0123456789abcdef", "key", "0123456789abcdef"}
	if err := stmt.QueryRowContext(ctx, args...).Scan(&ecb, &raw); err != nil || !bytes.Equal(raw, []byte{0, 255, 128}) {
		t.Fatalf("ECB: %x %v", raw, err)
	}
	if _, err := conn.ExecContext(ctx, "SET block_encryption_mode='aes-256-cbc'"); err != nil {
		t.Fatal(err)
	}
	var cbc string
	if err := stmt.QueryRowContext(ctx, args...).Scan(&cbc, &raw); err != nil || cbc == ecb || !bytes.Equal(raw, []byte{0, 255, 128}) {
		t.Fatalf("CBC: %s %s %x %v", ecb, cbc, raw, err)
	}
	var mode string
	if err := db.QueryRow("SELECT @@block_encryption_mode").Scan(&mode); err != nil || mode != "aes-128-ecb" {
		t.Fatalf("session isolation: %q %v", mode, err)
	}
}
