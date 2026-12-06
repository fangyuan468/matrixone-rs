package kernel

import (
	"context"
	"encoding/json"
	"errors"
	"strings"
	"sync"
	"testing"
)

func TestSessionLifetimeConcurrencyAndRollback(t *testing.T) {
	engine, err := Open(t.TempDir())
	if err != nil {
		t.Fatal(err)
	}
	defer engine.Close()
	session, err := engine.NewSession()
	if err != nil {
		t.Fatal(err)
	}
	ctx := context.Background()
	for _, query := range []string{"CREATE TABLE t (id BIGINT PRIMARY KEY)", "BEGIN", "INSERT INTO t VALUES (1)"} {
		if _, err := session.Execute(ctx, query); err != nil {
			t.Fatal(err)
		}
	}
	var wg sync.WaitGroup
	for range 8 {
		wg.Go(func() {
			for range 10 {
				_, _ = session.Execute(ctx, "SELECT id FROM t")
				_ = session.Cancel()
			}
		})
	}
	wg.Go(func() {
		if err := session.Close(); err != nil {
			t.Error(err)
		}
	})
	wg.Wait()
	if err := session.Close(); err != nil {
		t.Fatal(err)
	}
	if _, err := session.Execute(ctx, "SELECT 1"); err == nil {
		t.Fatal("closed session accepted request")
	}
	reader, err := engine.NewSession()
	if err != nil {
		t.Fatal(err)
	}
	defer reader.Close()
	if err := reader.Cancel(); err != nil {
		t.Fatal(err)
	}
	if _, err := reader.UseDatabase("default"); err != nil {
		t.Fatalf("database switch inherited stale cancellation: %v", err)
	}
	reply, err := reader.Execute(ctx, "SELECT id FROM t")
	if err != nil || len(reply.Rows) != 0 {
		t.Fatalf("disconnect rollback: %+v %v", reply, err)
	}
	if _, err := reader.Execute(ctx, "INSERT INTO t VALUES (2)"); err != nil {
		t.Fatalf("writer permit leaked: %v", err)
	}
	// Removing the public engine handle must not invalidate a live child session.
	if err := engine.Close(); err != nil {
		t.Fatal(err)
	}
	if _, err := reader.Execute(ctx, "SELECT id FROM t"); err != nil {
		t.Fatal(err)
	}
	if _, err := engine.NewSession(); err == nil {
		t.Fatal("closed engine accepted a session")
	}
}

func TestServiceMarkerRejectsLegacyOpenBeforeFirstTable(t *testing.T) {
	path := t.TempDir()
	engine, err := OpenService(path, "READ-COMMITTED", false)
	if err != nil {
		t.Fatal(err)
	}
	if err := engine.Close(); err != nil {
		t.Fatal(err)
	}
	if legacy, err := Open(path); err == nil {
		legacy.Close()
		t.Fatal("legacy open accepted a column service store")
	}
	engine, err = OpenService(path, "READ-COMMITTED", false)
	if err != nil {
		t.Fatal(err)
	}
	if err := engine.Close(); err != nil {
		t.Fatal(err)
	}
}

func TestServiceEngineCloseWithConcurrentSessions(t *testing.T) {
	engine, err := OpenService(t.TempDir(), "READ-COMMITTED", true)
	if err != nil {
		t.Fatal(err)
	}
	survivor, err := engine.NewSession()
	if err != nil {
		t.Fatal(err)
	}
	defer survivor.Close()
	start := make(chan struct{})
	var wg sync.WaitGroup
	for range 8 {
		wg.Go(func() {
			<-start
			session, err := engine.NewSession()
			if err != nil {
				if err.Error() != "engine is closed" {
					t.Error(err)
				}
				return
			}
			defer session.Close()
			if _, err := session.Execute(context.Background(), "SELECT 1"); err != nil {
				t.Error(err)
			}
		})
	}
	close(start)
	if err := engine.Close(); err != nil {
		t.Fatal(err)
	}
	wg.Wait()
	if _, err := survivor.Execute(context.Background(), "SELECT 1"); err != nil {
		t.Fatalf("live session after engine close: %v", err)
	}
	if _, err := engine.NewSession(); err == nil {
		t.Fatal("closed service engine accepted a session")
	}
}

func TestNativeInvalidInputAndCancellation(t *testing.T) {
	var reply Reply
	for _, request := range []any{
		map[string]any{"op": "execute", "handle": uint64(0), "sql": "SELECT 1"},
		map[string]any{"op": "session_close", "handle": uint64(0)},
		map[string]any{"op": "unknown"},
		map[string]any{"op": "engine_open", "path": t.TempDir(), "unexpected": true},
	} {
		if err := call(request, &reply); err == nil {
			t.Fatalf("invalid request accepted: %v", request)
		}
	}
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
	ctx, cancel := context.WithCancel(context.Background())
	cancel()
	if _, err := session.Execute(ctx, "CREATE TABLE should_not_exist (id BIGINT PRIMARY KEY)"); !errors.Is(err, context.Canceled) {
		t.Fatalf("pre-cancel: %v", err)
	}
	if _, err := session.Execute(context.Background(), "SELECT id FROM should_not_exist"); err == nil {
		t.Fatal("cancelled request executed")
	}
}

func TestOpenWithTransactionIsolation(t *testing.T) {
	engine, err := OpenWithTransactionIsolation(t.TempDir(), "READ-COMMITTED")
	if err != nil {
		t.Fatal(err)
	}
	defer engine.Close()
	session, err := engine.NewSession()
	if err != nil {
		t.Fatal(err)
	}
	defer session.Close()
	reply, err := session.Execute(context.Background(), "SELECT @@transaction_isolation")
	if err != nil || len(reply.Rows) != 1 || string(reply.Rows[0][0].Value) != `"READ-COMMITTED"` {
		t.Fatalf("configured isolation: %+v %v", reply, err)
	}
	if _, err := OpenWithTransactionIsolation(t.TempDir(), "READ-UNCOMMITTED"); err == nil {
		t.Fatal("unsupported isolation accepted")
	}
}

func TestNativeVector64ParameterContract(t *testing.T) {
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
	// Exercise the public JSON cell contract through C, beyond Rust's enum API.
	var reply Reply
	err = call(map[string]any{
		"op": "execute", "handle": session.handle,
		"sql": "SELECT l2_distance(?,?),vector_dims(?),?", "prepare": false,
		"params": []any{
			map[string]any{"type": "vector64", "value": []float64{16777217, 0}},
			map[string]any{"type": "vector64", "value": []float64{16777216, 0}},
			map[string]any{"type": "vector64", "value": []float64{1, 2}},
			map[string]any{"type": "vector64", "value": []float64{1.0000000000000002, 6.988256209534627e-115}},
		},
	}, &reply)
	if err != nil || len(reply.Rows) != 1 || len(reply.Rows[0]) != 3 {
		t.Fatalf("vector64 ABI: %+v %v", reply, err)
	}
	row := reply.Rows[0]
	var values []float64
	if err := json.Unmarshal(row[2].Value, &values); err != nil {
		t.Fatal(err)
	}
	if string(row[0].Value) != "1.0" || string(row[1].Value) != "2" || row[2].Type != "vector64" || len(values) != 2 || values[0] != 1.0000000000000002 || values[1] != 6.988256209534627e-115 {
		t.Fatalf("vector64 precision/type lost: %+v %v", row, values)
	}
}

func TestBinaryParameterContract(t *testing.T) {
	for _, item := range []struct {
		input       any
		kind, value string
	}{
		{Binary{0, 255, 128}, "binary", "[0,255,128]"},
		{Binary{}, "binary", "[]"},
		{Binary(nil), "null", ""},
		{[]byte("text"), "text", `"text"`},
		{[]byte(nil), "null", ""},
	} {
		got, err := parameter(item.input)
		if err != nil || got.Type != item.kind || string(got.Value) != item.value {
			t.Fatalf("%T: %+v %v", item.input, got, err)
		}
	}
	if _, err := parameter([]byte{255}); err == nil {
		t.Fatal("ordinary byte parameter accepted non-UTF-8 text")
	}
	engine, err := Open(t.TempDir())
	if err != nil {
		t.Fatal(err)
	}
	defer engine.Close()
	s, err := engine.NewSession()
	if err != nil {
		t.Fatal(err)
	}
	defer s.Close()
	got, err := s.Execute(context.Background(), "SELECT ?,?,?", Binary{0, 255, 128}, Binary{}, Binary(nil))
	if err != nil || len(got.Rows) != 1 || len(got.Rows[0]) != 3 {
		t.Fatalf("%+v %v", got, err)
	}
	if string(got.Rows[0][0].Value) != "[0,255,128]" || string(got.Rows[0][1].Value) != "[]" || got.Rows[0][2].Type != "null" {
		t.Fatalf("binary ABI: %+v", got)
	}
}

func TestNativeRequestBudgetIsIndependentFromSQLText(t *testing.T) {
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
	ctx := context.Background()
	largeParameter := strings.Repeat("x", 64*1024)
	reply, err := session.Execute(ctx, "SELECT ?", largeParameter)
	if err != nil || len(reply.Rows) != 1 {
		t.Fatalf("parameter above the former 64 KiB request limit: %v", err)
	}
	var got string
	if err := json.Unmarshal(reply.Rows[0][0].Value, &got); err != nil || got != largeParameter {
		t.Fatalf("large parameter round trip length=%d err=%v", len(got), err)
	}
	largeText := strings.Repeat("x", 64*1024)
	reply, err = session.Execute(ctx, "SELECT '"+largeText+"'")
	if err != nil || len(reply.Rows) != 1 {
		t.Fatalf("SQL text above the former 64 KiB limit: %v", err)
	}
	if err := json.Unmarshal(reply.Rows[0][0].Value, &got); err != nil || got != largeText {
		t.Fatalf("large SQL literal round trip length=%d err=%v", len(got), err)
	}
	_, err = session.Execute(ctx, "SELECT '"+strings.Repeat("x", 4*1024*1024)+"'")
	var native *Error
	if !errors.As(err, &native) || native.Code != 1037 || !strings.Contains(native.Message, "SQL exceeds 4 MiB") {
		t.Fatalf("SQL text limit changed with native transport budget: %v", err)
	}
	_, err = session.Execute(ctx, "SELECT ?", strings.Repeat("x", 8*1024*1024))
	if !errors.As(err, &native) || native.Code != 1037 || !strings.Contains(native.Message, "native request exceeds 8 MiB") {
		t.Fatalf("native request above 8 MiB was not rejected: %v", err)
	}
}

func TestDrainStopsWhenContextCancelled(t *testing.T) {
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

	ctx := context.Background()
	if _, err := session.Execute(ctx, "CREATE TABLE t(id INT PRIMARY KEY, b VARCHAR)"); err != nil {
		t.Fatal(err)
	}
	if _, err := session.Execute(ctx, "INSERT INTO t SELECT result, repeat('z', 60000) FROM generate_series(1, 200) g"); err != nil {
		t.Fatal(err)
	}

	var first Reply
	if err := call(map[string]any{
		"op":     "execute",
		"handle": session.handle,
		"sql":    "SELECT id, b FROM t ORDER BY id",
	}, &first); err != nil {
		t.Fatal(err)
	}
	if first.Cursor == 0 {
		t.Fatalf("expected multi-frame cursor=1, got 0")
	}

	cancelled, cancel := context.WithCancel(context.Background())
	cancel()
	if err := session.drain(cancelled, &first); !errors.Is(err, context.Canceled) {
		t.Fatalf("expected context.Canceled from drain, got %v", err)
	}

	// Resetting for a new request must clear the aborted continuation and remain usable.
	got, err := session.Execute(ctx, "SELECT 1")
	if err != nil || len(got.Rows) != 1 || string(got.Rows[0][0].Value) != "1" {
		t.Fatalf("session broken after cancelled drain: %+v %v", got, err)
	}
}
