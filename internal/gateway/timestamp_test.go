package gateway

import (
	"bytes"
	"context"
	"encoding/json"
	"testing"

	"github.com/fangyuan468/matrixone-rs/internal/kernel"
	"github.com/go-mysql-org/go-mysql/mysql"
)

func TestTimestampMetadataAndEncoding(t *testing.T) {
	scale := uint32(3)
	reply := kernel.Reply{Columns: []kernel.Column{{Name: "t", Kind: "timestamp", Scale: &scale}}, Rows: [][]kernel.Cell{
		{{Type: "timestamp", Value: json.RawMessage(`"2024-02-29 12:34:56.123000"`)}}, {{Type: "null"}},
	}}
	for _, binaryRows := range []bool{false, true} {
		got, err := result(reply, binaryRows)
		if err != nil {
			t.Fatal(err)
		}
		if got.Fields[0].Type != mysql.MYSQL_TYPE_TIMESTAMP || got.Fields[0].Decimal != 3 {
			t.Fatalf("TIMESTAMP metadata: %+v", got.Fields[0])
		}
		want := append([]byte{23}, []byte("2024-02-29 12:34:56.123")...)
		if binaryRows {
			want = []byte{0, 0, 11, 0xe8, 0x07, 2, 29, 12, 34, 56, 0x78, 0xe0, 1, 0}
		}
		if !bytes.Equal(got.RowDatas[0], want) {
			t.Fatalf("binary=%v: %v", binaryRows, got.RowDatas[0])
		}
	}
}

func TestTimestampSessionsPreparedAndRestart(t *testing.T) {
	path := t.TempDir()
	db, stop := startTestServer(t, path)
	defer func() { stop() }()
	ctx := context.Background()
	a, err := db.Conn(ctx)
	if err != nil {
		t.Fatal(err)
	}
	defer a.Close()
	b, err := db.Conn(ctx)
	if err != nil {
		t.Fatal(err)
	}
	defer b.Close()
	run := func(q string, args ...any) {
		t.Helper()
		if _, err := a.ExecContext(ctx, q, args...); err != nil {
			t.Fatalf("%s: %v", q, err)
		}
	}
	run("SET time_zone='+08:00'")
	run("CREATE TABLE times(id INT PRIMARY KEY, ts TIMESTAMP(3) DEFAULT '2024-01-01 12:00:00.1234')")
	run("INSERT INTO times(id) VALUES(1)")
	run("INSERT INTO times VALUES(?,?)", 2, "2024-01-01 20:00:00.1234")
	var first, second string
	if err := a.QueryRowContext(ctx, "SELECT ts FROM times WHERE id=?", 1).Scan(&first); err != nil || first != "2024-01-01 12:00:00.123" {
		t.Fatalf("session local prepared result: %q %v", first, err)
	}
	if err := b.QueryRowContext(ctx, "SELECT ts FROM times WHERE id=?", 1).Scan(&second); err != nil || second != "2024-01-01 04:00:00.123" {
		t.Fatalf("peer UTC prepared result: %q %v", second, err)
	}
	var id int
	if err := a.QueryRowContext(ctx, "SELECT id FROM times WHERE ts=?", "2024-01-01 20:00:00.123").Scan(&id); err != nil || id != 2 {
		t.Fatalf("prepared predicate: %d %v", id, err)
	}
	if _, err := a.ExecContext(ctx, "SET time_zone='-14:00'"); err == nil {
		t.Fatal("accepted invalid offset")
	}
	var zone string
	if err := a.QueryRowContext(ctx, "SELECT @@time_zone").Scan(&zone); err != nil || zone != "+08:00" {
		t.Fatalf("zone after error: %q %v", zone, err)
	}
	a.Close()
	b.Close()
	stop()
	db, stop = startTestServer(t, path)
	if err := db.QueryRow("SELECT ts FROM times WHERE id=1").Scan(&second); err != nil || second != "2024-01-01 04:00:00.123" {
		t.Fatalf("restart UTC result: %q %v", second, err)
	}
}
