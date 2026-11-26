package kernel

import (
	"context"
	"fmt"
	"strings"
	"testing"
)

func TestLocalLoadExplicitCancellationRollsBackStatement(t *testing.T) {
	engine, err := Open(t.TempDir())
	if err != nil {
		t.Fatal(err)
	}
	defer engine.Close()
	session, err := engine.NewSession()
	if err != nil {
		t.Fatal(err)
	}
	defer session.Close()
	for _, query := range []string{"CREATE TABLE t(id INT PRIMARY KEY, v TEXT)", "BEGIN", "INSERT INTO t VALUES (1, 'prior')"} {
		if _, err := session.Execute(context.Background(), query); err != nil {
			t.Fatal(err)
		}
	}
	ctx, cancel := context.WithCancel(context.Background())
	defer cancel()
	_, err = session.ExecuteLocal(ctx, "LOAD DATA LOCAL INFILE 'client' INTO TABLE t FIELDS TERMINATED BY ','", func(push func([]byte) error) error {
		for batch := 0; batch < 30; batch++ {
			var rows strings.Builder
			for row := 0; row < 512; row++ {
				fmt.Fprintf(&rows, "%d,value\n", 2+batch*512+row)
			}
			if err := push([]byte(rows.String())); err != nil {
				return err
			}
		}
		cancel()
		return context.Canceled
	})
	if err == nil {
		t.Fatal("cancelled LOCAL upload succeeded")
	}
	reply, err := session.Execute(context.Background(), "SELECT count(*) FROM t")
	if err != nil || len(reply.Rows) != 1 || string(reply.Rows[0][0].Value) != "1" {
		t.Fatalf("cancelled statement left transaction residue: %+v, %v", reply, err)
	}
	if _, err := session.Execute(context.Background(), "COMMIT"); err != nil {
		t.Fatal(err)
	}
}

func TestLocalLoadPreCancelledContext(t *testing.T) {
	ctx, cancel := context.WithCancel(context.Background())
	cancel()
	var session Session
	if _, err := session.ExecuteLocal(ctx, "", func(func([]byte) error) error {
		t.Fatal("pre-cancelled load requested data")
		return nil
	}); err != context.Canceled {
		t.Fatalf("got %v, want context.Canceled", err)
	}
}

func TestLocalLoadCancellationPreservesRollback(t *testing.T) {
	engine, err := Open(t.TempDir())
	if err != nil {
		t.Fatal(err)
	}
	defer engine.Close()
	session, err := engine.NewSession()
	if err != nil {
		t.Fatal(err)
	}
	defer session.Close()
	for _, query := range []string{"CREATE TABLE target(id INT PRIMARY KEY, v TEXT)", "CREATE TABLE marker(id INT PRIMARY KEY)", "BEGIN", "INSERT INTO marker VALUES (1)"} {
		if _, err := session.Execute(context.Background(), query); err != nil {
			t.Fatal(err)
		}
	}
	ctx, cancel := context.WithCancel(context.Background())
	defer cancel()
	_, err = session.ExecuteLocal(ctx, "LOAD DATA LOCAL INFILE 'client' INTO TABLE target FIELDS TERMINATED BY ','", func(push func([]byte) error) error {
		for batch := 0; batch < 30; batch++ {
			var rows strings.Builder
			for row := 0; row < 512; row++ {
				fmt.Fprintf(&rows, "%d,value\n", batch*512+row)
			}
			if err := push([]byte(rows.String())); err != nil {
				return err
			}
		}
		cancel()
		return context.Canceled
	})
	if err == nil {
		t.Fatal("cancelled LOCAL upload succeeded")
	}
	for query, expected := range map[string]string{"SELECT count(*) FROM target": "0", "SELECT count(*) FROM marker": "1"} {
		reply, err := session.Execute(context.Background(), query)
		if err != nil || len(reply.Rows) != 1 || string(reply.Rows[0][0].Value) != expected {
			t.Fatalf("%s after cancellation: %+v, %v", query, reply, err)
		}
	}
	if _, err := session.Execute(context.Background(), "ROLLBACK"); err != nil {
		t.Fatal(err)
	}
	for _, table := range []string{"target", "marker"} {
		reply, err := session.Execute(context.Background(), "SELECT count(*) FROM "+table)
		if err != nil || len(reply.Rows) != 1 || string(reply.Rows[0][0].Value) != "0" {
			t.Fatalf("%s after rollback: %+v, %v", table, reply, err)
		}
	}
}

func TestLocalLoadConsumerFailureUnblocksProducer(t *testing.T) {
	engine, err := Open(t.TempDir())
	if err != nil {
		t.Fatal(err)
	}
	defer engine.Close()
	session, err := engine.NewSession()
	if err != nil {
		t.Fatal(err)
	}
	defer session.Close()
	if _, err := session.Execute(context.Background(), "CREATE TABLE t(id INT PRIMARY KEY)"); err != nil {
		t.Fatal(err)
	}
	// The duplicate key fails after the reader has accepted several batches.
	// Once the consumer exits, a producer blocked by backpressure must wake up.
	chunk := []byte(strings.Repeat("1\n", 1024))
	var pushErr error
	_, err = session.ExecuteLocal(context.Background(), "LOAD DATA LOCAL INFILE 'client' INTO TABLE t", func(push func([]byte) error) error {
		for range 100 {
			if pushErr == nil {
				pushErr = push(chunk)
			}
			// Simulate draining all remaining packets after the consumer failed.
		}
		return pushErr
	})
	if err == nil || pushErr == nil {
		t.Fatalf("consumer failure did not reach producer: execute=%v push=%v", err, pushErr)
	}
	reply, err := session.Execute(context.Background(), "SELECT count(*) FROM t")
	if err != nil || len(reply.Rows) != 1 || string(reply.Rows[0][0].Value) != "0" {
		t.Fatalf("failed upload left rows: %+v, %v", reply, err)
	}
}
