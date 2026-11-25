//go:build mors_rocks

package gateway

import (
	"context"
	"fmt"
	"os"
	"path/filepath"
	"strings"
	"testing"
)

func TestRocksTextLoadSnapshotAndRestart(t *testing.T) {
	path := t.TempDir()
	input := filepath.Join(path, "input.tbl")
	var data strings.Builder
	for i := 1; i <= 2048; i++ {
		fmt.Fprintf(&data, "%d|value-%d|\n", i, i)
	}
	if err := os.WriteFile(input, []byte(data.String()), 0600); err != nil {
		t.Fatal(err)
	}
	db, stop := startTestServer(t, filepath.Join(path, "db"))
	defer func() {
		if stop != nil {
			stop()
		}
	}()
	execSQL(t, db, "CREATE TABLE items(id INT PRIMARY KEY, value VARCHAR(30))")
	ctx := context.Background()
	a, err := db.Conn(ctx)
	if err != nil {
		t.Fatal(err)
	}
	b, err := db.Conn(ctx)
	if err != nil {
		t.Fatal(err)
	}
	snapshot, err := a.BeginTx(ctx, nil)
	if err != nil {
		t.Fatal(err)
	}
	var count int
	if err := snapshot.QueryRow("SELECT count(*) FROM items").Scan(&count); err != nil || count != 0 {
		t.Fatalf("initial snapshot count=%d error=%v", count, err)
	}
	stmt := fmt.Sprintf("LOAD DATA INFILE '%s' INTO TABLE items FIELDS TERMINATED BY '|' LINES TERMINATED BY '\\n'", input)
	if _, err := b.ExecContext(ctx, stmt); err != nil {
		t.Fatal(err)
	}
	if err := snapshot.QueryRow("SELECT count(*) FROM items").Scan(&count); err != nil || count != 0 {
		t.Fatalf("old snapshot count=%d error=%v", count, err)
	}
	if err := snapshot.Commit(); err != nil {
		t.Fatal(err)
	}
	if err := b.QueryRowContext(ctx, "SELECT count(*) FROM items").Scan(&count); err != nil || count != 2048 {
		t.Fatalf("new snapshot count=%d error=%v", count, err)
	}
	if _, err := b.ExecContext(ctx, "INSERT INTO items VALUES (2049, 'later')"); err != nil {
		t.Fatal(err)
	}
	if _, err := b.ExecContext(ctx, "INSERT INTO items VALUES (1, 'duplicate')"); err == nil {
		t.Fatal("duplicate primary key accepted")
	}
	_ = a.Close()
	_ = b.Close()
	stop()
	stop = nil
	db, stop = startTestServer(t, filepath.Join(path, "db"))
	var value string
	if err := db.QueryRow("SELECT value FROM items WHERE id=2049").Scan(&value); err != nil || value != "later" {
		t.Fatalf("restart lookup value=%q error=%v", value, err)
	}
	if err := db.QueryRow("SELECT count(*) FROM items").Scan(&count); err != nil || count != 2049 {
		t.Fatalf("restart count=%d error=%v", count, err)
	}
}
