package kernel

import (
	"context"
	"errors"
	"fmt"
	"strings"
	"testing"
	"time"
)

// Exercise the public context-to-native cancellation path with a live write
// transaction. The separate Rust fault test covers cancellation after row writes.
func TestRocksStatementContextCancellationPreservesTransaction(t *testing.T) {
	path := t.TempDir()
	engine, err := OpenWithTransactionIsolation(path, "READ-COMMITTED")
	if err != nil {
		t.Fatal(err)
	}
	session, err := engine.NewSession()
	if err != nil {
		t.Fatal(err)
	}
	exec := func(query string) Reply {
		t.Helper()
		reply, err := session.Execute(context.Background(), query)
		if err != nil {
			t.Fatalf("%s: %v", query, err)
		}
		return reply
	}
	exec("CREATE TABLE t(id INT PRIMARY KEY, v INT)")
	exec("CREATE TABLE prior(id INT PRIMARY KEY)")
	for start := 0; start < 10000; start += 500 {
		values := make([]string, 0, 500)
		for id := start; id < start+500; id++ {
			values = append(values, fmt.Sprintf("(%d,1)", id))
		}
		exec("INSERT INTO t VALUES " + strings.Join(values, ","))
	}
	exec("CREATE PITR p FOR TABLE default t RANGE 1 'h'")
	exec("BEGIN")
	exec("INSERT INTO prior VALUES(7)")
	reader, err := engine.NewSession()
	if err != nil {
		t.Fatal(err)
	}
	if _, err := reader.Execute(context.Background(), "SET lock_wait_timeout=1"); err != nil {
		t.Fatal(err)
	}
	// A fast UPDATE may finish before the context timer fires. Keep a
	// conflicting lock on the final key so completion cannot win that race.
	// The Rust dense-update fault test also cancels after mutation begins.
	for _, query := range []string{"BEGIN", "SELECT id FROM t WHERE id=9999 FOR UPDATE"} {
		if _, err := reader.Execute(context.Background(), query); err != nil {
			t.Fatal(err)
		}
	}
	ctx, cancel := context.WithTimeout(context.Background(), 10*time.Millisecond)
	defer cancel()
	_, err = session.Execute(ctx, "UPDATE t SET v=v+1")
	var native *Error
	if !errors.As(err, &native) || native.Code != 1317 {
		t.Fatalf("expected in-flight native cancellation 1317, got %v", err)
	}
	if _, err := reader.Execute(context.Background(), "ROLLBACK"); err != nil {
		t.Fatal(err)
	}
	if got := exec("SELECT SUM(v) FROM t").Rows; len(got) != 1 || string(got[0][0].Value) != "10000" {
		t.Fatalf("cancelled write visible in transaction: %+v", got)
	}
	// The cancelled UPDATE on `t` rolled back its statement lock, while the
	// prior uncommitted INSERT into `prior(7)` must keep its row lock until COMMIT.
	if _, err := reader.Execute(context.Background(), "UPDATE t SET v=1 WHERE id=0"); err != nil {
		t.Fatalf("cancelled statement retained its lock: %v", err)
	}
	_, err = reader.Execute(context.Background(), "INSERT INTO prior VALUES(7)")
	if !errors.As(err, &native) || native.Code != 1205 {
		t.Fatalf("cancelled statement released transaction lock early: %v", err)
	}
	exec("COMMIT")
	if err := reader.Close(); err != nil {
		t.Fatal(err)
	}
	if err := session.Close(); err != nil {
		t.Fatal(err)
	}
	if err := engine.Close(); err != nil {
		t.Fatal(err)
	}
	engine, err = OpenWithTransactionIsolation(path, "READ-COMMITTED")
	if err != nil {
		t.Fatal(err)
	}
	defer engine.Close()
	session, err = engine.NewSession()
	if err != nil {
		t.Fatal(err)
	}
	defer session.Close()
	if got := exec("SELECT SUM(v) FROM t").Rows; len(got) != 1 || string(got[0][0].Value) != "10000" {
		t.Fatalf("cancelled write survived reopen: %+v", got)
	}
	if got := exec("SELECT id FROM prior").Rows; len(got) != 1 || string(got[0][0].Value) != "7" {
		t.Fatalf("prior write lost: %+v", got)
	}
}
