package kernel

import (
	"context"
	"encoding/binary"
	"encoding/json"
	"errors"
	"strings"
	"testing"
)

func TestTypedSelectJSONParity(t *testing.T) {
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
	for _, sql := range []string{"SELECT 1", "SELECT 'text'", "SELECT NULL", "SELECT JSON_OBJECT('a', 1)"} {
		jsonReply, err := session.Execute(ctx, sql)
		if err != nil {
			t.Fatalf("JSON %s: %v", sql, err)
		}
		typedReply, err := session.ExecuteTyped(ctx, sql)
		if err != nil {
			t.Fatalf("typed %s: %v", sql, err)
		}
		j, _ := json.Marshal(jsonReply)
		typedJSON, _ := json.Marshal(typedReply)
		if string(j) != string(typedJSON) {
			t.Fatalf("parity %s\njson=%s\ntyped=%s", sql, j, typedJSON)
		}
	}
	if _, err := session.ExecuteTyped(ctx, "SELECT does_not_exist"); err == nil {
		t.Fatal("expected SQL error")
	} else {
		var native *Error
		if !errors.As(err, &native) || native.Code == 0 || native.State == "" || native.Message == "" {
			t.Fatalf("typed SQL error lost fields: %v", err)
		}
	}

	// One SELECT result is exposed as exactly schema, batch and END. Each raw
	// call owns and releases its token through nativeBytes.
	request := map[string]any{"op": "execute", "handle": session.handle, "sql": "SELECT 1", "params": []Cell{}, "prepare": false, "prepared_execution": false, "result_format": "typed_batch"}
	frame, err := nativeBytes(request)
	if err != nil {
		t.Fatal(err)
	}
	typ, _, err := typedHeaderMinimal(frame)
	if err != nil || typ != 1 {
		t.Fatalf("schema frame type=%d err=%v", typ, err)
	}
	if got := binary.LittleEndian.Uint64(frame[41:49]); got != 0 {
		t.Fatalf("schema sequence=%d", got)
	}
	frame, err = nativeBytes(map[string]any{"op": "fetch", "handle": session.handle})
	if err != nil {
		t.Fatal(err)
	}
	typ, _, err = typedHeaderMinimal(frame)
	if err != nil || typ != 2 {
		t.Fatalf("batch frame type=%d err=%v", typ, err)
	}
	if got := binary.LittleEndian.Uint64(frame[41:49]); got != 1 {
		t.Fatalf("batch sequence=%d", got)
	}
	frame, err = nativeBytes(map[string]any{"op": "fetch", "handle": session.handle})
	if err != nil {
		t.Fatal(err)
	}
	typ, _, err = typedHeaderMinimal(frame)
	if err != nil || typ != 5 {
		t.Fatalf("end frame type=%d err=%v", typ, err)
	}
	if got := binary.LittleEndian.Uint64(frame[41:49]); got != 2 {
		t.Fatalf("end sequence=%d", got)
	}

	if _, err := session.Execute(ctx, "CREATE TEMPORARY TABLE typed_many(v VARCHAR(65535))"); err != nil {
		t.Fatal(err)
	}
	values := make([]string, 140)
	for i := range values {
		values[i] = "(repeat('x', 65535))"
	}
	if _, err := session.Execute(ctx, "INSERT INTO typed_many VALUES "+strings.Join(values, ",")); err != nil {
		t.Fatal(err)
	}
	frame, err = nativeBytes(map[string]any{"op": "execute", "handle": session.handle, "sql": "SELECT v FROM typed_many", "params": []Cell{}, "prepare": false, "prepared_execution": false, "result_format": "typed_batch"})
	if err != nil {
		t.Fatal(err)
	}
	typ, _, err = typedHeaderMinimal(frame)
	if err != nil || typ != 1 {
		t.Fatalf("large schema type=%d err=%v", typ, err)
	}
	frame, err = nativeBytes(map[string]any{"op": "fetch", "handle": session.handle})
	if err != nil {
		t.Fatal(err)
	}
	typ, _, err = typedHeaderMinimal(frame)
	if err != nil || typ != 2 {
		t.Fatalf("large batch 1 type=%d err=%v", typ, err)
	}
	seq1 := binary.LittleEndian.Uint64(frame[41:49])
	frame, err = nativeBytes(map[string]any{"op": "fetch", "handle": session.handle})
	if err != nil {
		t.Fatal(err)
	}
	typ, _, err = typedHeaderMinimal(frame)
	if err != nil || typ != 2 {
		t.Fatalf("large batch 2 type=%d err=%v", typ, err)
	}
	seq2 := binary.LittleEndian.Uint64(frame[41:49])
	if seq2 != seq1+1 {
		t.Fatalf("continuation sequence %d after %d", seq2, seq1)
	}
	frame, err = nativeBytes(map[string]any{"op": "fetch", "handle": session.handle})
	if err != nil {
		t.Fatal(err)
	}
	typ, _, err = typedHeaderMinimal(frame)
	if err != nil || typ != 5 {
		t.Fatalf("large end type=%d err=%v", typ, err)
	}

	canceled, cancel := context.WithCancel(ctx)
	cancel()
	if _, err := session.ExecuteTyped(canceled, "SELECT 1"); !errors.Is(err, context.Canceled) {
		t.Fatalf("cancel error=%v", err)
	}
	if _, err := session.Execute(ctx, "SELECT 1"); err != nil {
		t.Fatalf("reuse after cancel: %v", err)
	}
	if _, err := session.Execute(ctx, "SELECT 1"); err != nil {
		t.Fatalf("reuse after typed error/cancel: %v", err)
	}
}
