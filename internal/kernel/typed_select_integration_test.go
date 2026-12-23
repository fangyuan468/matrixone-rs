package kernel

import (
	"context"
	"crypto/sha256"
	"encoding/binary"
	"encoding/hex"
	"encoding/json"
	"errors"
	"fmt"
	"reflect"
	"strings"
	"testing"
)

func replyContentHash(reply Reply) string {
	data, _ := json.Marshal(reply)
	sum := sha256.Sum256(data)
	return hex.EncodeToString(sum[:])
}

func errorContentHash(err error) string {
	var native *Error
	if !errors.As(err, &native) {
		return ""
	}
	data, _ := json.Marshal(native)
	sum := sha256.Sum256(data)
	return hex.EncodeToString(sum[:])
}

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
	for _, sql := range []string{"SELECT NULL, 7", "SELECT 1, NULL, 3"} {
		jsonReply, err := session.Execute(ctx, sql)
		if err != nil {
			t.Fatal(err)
		}
		typedReply, err := session.ExecuteTyped(ctx, sql)
		if err != nil {
			t.Fatal(err)
		}
		j, _ := json.Marshal(jsonReply)
		tj, _ := json.Marshal(typedReply)
		if string(j) != string(tj) {
			t.Fatalf("NULL parity %s\njson=%s\ntyped=%s", sql, j, tj)
		}
	}
	if _, err := session.Execute(ctx, "CREATE TEMPORARY TABLE typed_nulls(id INT, v INT)"); err != nil {
		t.Fatal(err)
	}
	if _, err := session.Execute(ctx, "INSERT INTO typed_nulls VALUES (1, NULL), (2, 7), (3, NULL), (4, 9), (5, NULL)"); err != nil {
		t.Fatal(err)
	}
	jsonReply, err := session.Execute(ctx, "SELECT v FROM typed_nulls ORDER BY id")
	if err != nil {
		t.Fatal(err)
	}
	typedReply, err := session.ExecuteTyped(ctx, "SELECT v FROM typed_nulls ORDER BY id")
	if err != nil {
		t.Fatal(err)
	}
	j, _ := json.Marshal(jsonReply)
	tj, _ := json.Marshal(typedReply)
	if string(j) != string(tj) {
		t.Fatalf("multi-row NULL parity\njson=%s\ntyped=%s", j, tj)
	}
	jsonReply, err = session.Execute(ctx, "SELECT ?", int64(7))
	if err != nil {
		t.Fatal(err)
	}
	typedReply, err = session.ExecuteTyped(ctx, "SELECT ?", int64(7))
	if err != nil {
		t.Fatal(err)
	}
	j, _ = json.Marshal(jsonReply)
	tj, _ = json.Marshal(typedReply)
	if string(j) != string(tj) {
		t.Fatalf("parameter parity\njson=%s\ntyped=%s", j, tj)
	}
	if _, err := session.Execute(ctx, "BEGIN"); err != nil {
		t.Fatal(err)
	}
	jsonReply, err = session.Execute(ctx, "SELECT 1")
	if err != nil {
		t.Fatal(err)
	}
	typedReply, err = session.ExecuteTyped(ctx, "SELECT 1")
	if err != nil {
		t.Fatal(err)
	}
	if jsonReply.InTransaction != typedReply.InTransaction || jsonReply.Autocommit != typedReply.Autocommit {
		t.Fatalf("transaction status mismatch JSON=%+v typed=%+v", jsonReply, typedReply)
	}
	if _, err := session.Execute(ctx, "SET autocommit = 0"); err != nil {
		t.Fatal(err)
	}
	jsonReply, err = session.Execute(ctx, "SELECT 1")
	if err != nil {
		t.Fatal(err)
	}
	typedReply, err = session.ExecuteTyped(ctx, "SELECT 1")
	if err != nil {
		t.Fatal(err)
	}
	if jsonReply.Autocommit != typedReply.Autocommit {
		t.Fatalf("autocommit mismatch JSON=%v typed=%v", jsonReply.Autocommit, typedReply.Autocommit)
	}
	if _, err := session.Execute(ctx, "CREATE TEMPORARY TABLE typed_guard(id INT)"); err != nil {
		t.Fatal(err)
	}
	bad, err := nativeBytes(map[string]any{"op": "execute", "handle": session.handle, "sql": "INSERT INTO typed_guard VALUES (1)", "params": []Cell{}, "prepare": false, "prepared_execution": false, "result_format": "typed_batch"})
	if err != nil || nativeError(bad) == nil {
		t.Fatalf("typed INSERT should be rejected before execution err=%v", err)
	}
	countReply, err := session.Execute(ctx, "SELECT COUNT(*) FROM typed_guard")
	if err != nil {
		t.Fatal(err)
	}
	if len(countReply.Rows) != 1 || string(countReply.Rows[0][0].Value) != "0" {
		t.Fatalf("typed guard wrote a row: %+v", countReply.Rows)
	}
	if _, err := session.ExecuteTyped(ctx, "SELECT TRUE"); err == nil {
		t.Fatal("unsupported boolean should fail")
	}
	if _, err := session.Execute(ctx, "SELECT 1"); err != nil {
		t.Fatalf("reuse after unsupported kind: %v", err)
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
	if err != nil || typ != 3 {
		t.Fatalf("status frame type=%d err=%v", typ, err)
	}
	if got := binary.LittleEndian.Uint64(frame[41:49]); got != 2 {
		t.Fatalf("status sequence=%d", got)
	}
	frame, err = nativeBytes(map[string]any{"op": "fetch", "handle": session.handle})
	if err != nil {
		t.Fatal(err)
	}
	typ, _, err = typedHeaderMinimal(frame)
	if err != nil || typ != 5 {
		t.Fatalf("end frame type=%d err=%v", typ, err)
	}
	if got := binary.LittleEndian.Uint64(frame[41:49]); got != 3 {
		t.Fatalf("end sequence=%d", got)
	}

	if _, err := session.Execute(ctx, "CREATE TEMPORARY TABLE typed_many(id INT, v1 VARCHAR(50000), v2 VARCHAR(50000))"); err != nil {
		t.Fatal(err)
	}
	values := make([]string, 140)
	for i := range values {
		values[i] = fmt.Sprintf("(%d, repeat('x', 50000), repeat('y', 50000))", i+1)
	}
	if _, err := session.Execute(ctx, "INSERT INTO typed_many VALUES "+strings.Join(values, ",")); err != nil {
		t.Fatal(err)
	}
	largeSelect := "SELECT id, v1, v2 FROM typed_many ORDER BY id"
	jsonLarge, err := session.Execute(ctx, largeSelect)
	if err != nil {
		t.Fatal(err)
	}
	typedLarge, err := session.ExecuteTyped(ctx, largeSelect)
	if err != nil {
		t.Fatal(err)
	}
	if !reflect.DeepEqual(jsonLarge.Columns, typedLarge.Columns) {
		t.Fatalf("large columns mismatch JSON=%v typed=%v", jsonLarge.Columns, typedLarge.Columns)
	}
	if len(jsonLarge.Rows) != 140 || len(typedLarge.Rows) != len(jsonLarge.Rows) {
		t.Fatalf("large row count JSON=%d typed=%d", len(jsonLarge.Rows), len(typedLarge.Rows))
	}
	if !reflect.DeepEqual(jsonLarge.Rows, typedLarge.Rows) {
		t.Fatal("large rows differ in order, NULL positions, or values")
	}
	if jsonLarge.Affected != typedLarge.Affected || jsonLarge.InsertID != typedLarge.InsertID ||
		jsonLarge.InTransaction != typedLarge.InTransaction || jsonLarge.Autocommit != typedLarge.Autocommit ||
		jsonLarge.Parameters != typedLarge.Parameters || jsonLarge.WaitTimeout != typedLarge.WaitTimeout {
		t.Fatalf("large reply status mismatch JSON=%+v typed=%+v", jsonLarge, typedLarge)
	}
	jsonHash := replyContentHash(jsonLarge)
	typedHash := replyContentHash(typedLarge)
	if jsonHash != typedHash {
		t.Fatalf("large content hash mismatch JSON=%s typed=%s", jsonHash, typedHash)
	}
	t.Logf("large result rows=%d json_sha256=%s typed_sha256=%s", len(jsonLarge.Rows), jsonHash, typedHash)

	frame, err = nativeBytes(map[string]any{"op": "execute", "handle": session.handle, "sql": largeSelect, "params": []Cell{}, "prepare": false, "prepared_execution": false, "result_format": "typed_batch"})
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
	batchSequences := []uint64{binary.LittleEndian.Uint64(frame[41:49])}
	for {
		frame, err = nativeBytes(map[string]any{"op": "fetch", "handle": session.handle})
		if err != nil {
			t.Fatal(err)
		}
		typ, _, err = typedHeaderMinimal(frame)
		if err != nil {
			t.Fatal(err)
		}
		if typ == 2 {
			batchSequences = append(batchSequences, binary.LittleEndian.Uint64(frame[41:49]))
			continue
		}
		if typ != 3 {
			t.Fatalf("large continuation type=%d", typ)
		}
		statusSeq := binary.LittleEndian.Uint64(frame[41:49])
		if len(batchSequences) < 2 {
			t.Fatalf("large result had only %d BATCH frames", len(batchSequences))
		}
		for i, sequence := range batchSequences {
			if sequence != uint64(i+1) {
				t.Fatalf("large batch sequence[%d]=%d", i, sequence)
			}
		}
		if statusSeq != uint64(len(batchSequences)+1) {
			t.Fatalf("large status sequence=%d batches=%d", statusSeq, len(batchSequences))
		}
		frame, err = nativeBytes(map[string]any{"op": "fetch", "handle": session.handle})
		if err != nil {
			t.Fatal(err)
		}
		typ, _, err = typedHeaderMinimal(frame)
		if err != nil || typ != 5 {
			t.Fatalf("large end type=%d err=%v", typ, err)
		}
		endSeq := binary.LittleEndian.Uint64(frame[41:49])
		if endSeq != statusSeq+1 {
			t.Fatalf("large end sequence=%d status=%d", endSeq, statusSeq)
		}
		t.Logf("large raw frames batches=%d sequences=%v status=%d end=%d", len(batchSequences), batchSequences, statusSeq, endSeq)
		break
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

func TestTypedPreparedSelectLifecycle(t *testing.T) {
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

	preparedJSON, err := nativeBytes(map[string]any{"op": "execute", "handle": session.handle, "sql": "SELECT ?, ?", "params": []Cell{}, "prepare": true, "prepared_execution": false})
	if err != nil || nativeError(preparedJSON) != nil || strings.HasPrefix(string(preparedJSON), "MORSBCH1") {
		t.Fatalf("prepare must stay JSON: err=%v response=%q", err, preparedJSON)
	}
	typedPrepare, err := nativeBytes(map[string]any{"op": "execute", "handle": session.handle, "sql": "SELECT ?, ?", "params": []Cell{}, "prepare": true, "prepared_execution": false, "result_format": "typed_batch"})
	if err != nil || nativeError(typedPrepare) == nil {
		t.Fatalf("typed prepare should be rejected: err=%v response=%q", err, typedPrepare)
	}
	jsonWithoutPrepare, jsonErr := session.ExecutePrepared(ctx, "SELECT 1")
	typedWithoutPrepare, typedErr := session.ExecutePreparedTyped(ctx, "SELECT 1")
	if (jsonErr == nil) != (typedErr == nil) {
		t.Fatalf("unprepared typed execution changed prepared semantics: json=%v typed=%v", jsonErr, typedErr)
	}
	if jsonErr == nil && !reflect.DeepEqual(jsonWithoutPrepare, typedWithoutPrepare) {
		t.Fatalf("unprepared prepared reply mismatch\njson=%+v\ntyped=%+v", jsonWithoutPrepare, typedWithoutPrepare)
	}

	if _, err := session.Prepare(ctx, "SELECT ?, ?"); err != nil {
		t.Fatalf("prepare: %v", err)
	}
	jsonReply, err := session.ExecutePrepared(ctx, "SELECT ?, ?", int64(7), "prepared")
	if err != nil {
		t.Fatalf("json prepared: %v", err)
	}
	typedReply, err := session.ExecutePreparedTyped(ctx, "SELECT ?, ?", int64(7), "prepared")
	if err != nil {
		t.Fatalf("typed prepared: %v", err)
	}
	if !reflect.DeepEqual(jsonReply, typedReply) {
		t.Fatalf("prepared JSON/typed mismatch\njson=%+v\ntyped=%+v", jsonReply, typedReply)
	}
	if got := replyContentHash(typedReply); got != replyContentHash(jsonReply) {
		t.Fatalf("prepared reply hash mismatch json=%s typed=%s", replyContentHash(jsonReply), got)
	}
	t.Logf("prepared scalar reply_sha256=%s", replyContentHash(typedReply))

	if _, err := session.Prepare(ctx, "SELECT ?, ?"); err != nil {
		t.Fatal(err)
	}
	withNull, err := session.ExecutePreparedTyped(ctx, "SELECT ?, ?", nil, "text")
	if err != nil {
		t.Fatalf("typed prepared NULL: %v", err)
	}
	if len(withNull.Rows) != 1 || len(withNull.Rows[0]) != 2 || withNull.Rows[0][0].Value != nil {
		t.Fatalf("typed prepared NULL was not preserved: %+v", withNull.Rows)
	}
	t.Logf("prepared NULL reply_sha256=%s", replyContentHash(withNull))

	if _, err := session.Execute(ctx, "CREATE TEMPORARY TABLE typed_prepared(id INT, v VARCHAR(20), j JSON, n INT)"); err != nil {
		t.Fatal(err)
	}
	if _, err := session.Execute(ctx, "INSERT INTO typed_prepared VALUES (1, 'a', JSON_OBJECT('k', 1), NULL), (2, 'b', JSON_OBJECT('k', 2), 9), (3, 'c', JSON_OBJECT('k', 3), NULL)"); err != nil {
		t.Fatal(err)
	}
	selectSQL := "SELECT id, v, j, n FROM typed_prepared ORDER BY id"
	if _, err := session.Prepare(ctx, selectSQL); err != nil {
		t.Fatal(err)
	}
	jsonReply, err = session.ExecutePrepared(ctx, selectSQL)
	if err != nil {
		t.Fatal(err)
	}
	typedReply, err = session.ExecutePreparedTyped(ctx, selectSQL)
	if err != nil {
		t.Fatal(err)
	}
	if !reflect.DeepEqual(jsonReply, typedReply) || replyContentHash(jsonReply) != replyContentHash(typedReply) {
		t.Fatalf("prepared table JSON/typed mismatch\njson=%+v\ntyped=%+v", jsonReply, typedReply)
	}
	if len(typedReply.Rows) != 3 || len(typedReply.Columns) != 4 {
		t.Fatalf("prepared table shape rows=%d columns=%d", len(typedReply.Rows), len(typedReply.Columns))
	}
	t.Logf("prepared table reply_sha256=%s", replyContentHash(typedReply))

	if _, err := session.Execute(ctx, "CREATE TEMPORARY TABLE typed_prepared_guard(id INT)"); err != nil {
		t.Fatal(err)
	}
	if _, err := session.Prepare(ctx, "INSERT INTO typed_prepared_guard VALUES (?)"); err != nil {
		t.Fatal(err)
	}
	if _, err := session.ExecutePreparedTyped(ctx, "INSERT INTO typed_prepared_guard VALUES (?)", int64(1)); err == nil {
		t.Fatal("typed prepared DML should be rejected")
	} else {
		var native *Error
		if !errors.As(err, &native) || native.Code != 1235 || native.State != "0A000" || !strings.Contains(native.Message, "SELECT") {
			t.Fatalf("unexpected typed prepared DML error: %v", err)
		}
		t.Logf("prepared DML error_sha256=%s code=%d state=%s", errorContentHash(err), native.Code, native.State)
	}
	count, err := session.Execute(ctx, "SELECT COUNT(*) FROM typed_prepared_guard")
	if err != nil || len(count.Rows) != 1 || string(count.Rows[0][0].Value) != "0" {
		t.Fatalf("typed prepared DML had side effects: reply=%+v err=%v", count, err)
	}

	if _, err := session.ExecutePreparedTyped(ctx, "SELECT typed_prepared_missing"); err == nil {
		t.Fatal("missing table should fail")
	} else {
		var native *Error
		if !errors.As(err, &native) || native.Code == 0 || native.State == "" || native.Message == "" {
			t.Fatalf("missing table error lost fields: %v", err)
		}
		t.Logf("prepared missing-table error_sha256=%s code=%d state=%s", errorContentHash(err), native.Code, native.State)
	}
	if _, err := session.Execute(ctx, "SELECT 1"); err != nil {
		t.Fatalf("session unusable after typed prepared error: %v", err)
	}
	canceled, cancel := context.WithCancel(ctx)
	cancel()
	if _, err := session.ExecutePreparedTyped(canceled, "SELECT 1"); !errors.Is(err, context.Canceled) {
		t.Fatalf("cancel error=%v", err)
	}
	t.Log("prepared canceled execution returned context.Canceled")
	if _, err := session.ExecuteTyped(ctx, "SELECT 1"); err != nil {
		t.Fatalf("session unusable after typed prepared cancel: %v", err)
	}

	if _, err := session.Execute(ctx, "CREATE TEMPORARY TABLE typed_prepared_many(id INT, v1 VARCHAR(50000), v2 VARCHAR(50000))"); err != nil {
		t.Fatal(err)
	}
	values := make([]string, 140)
	for i := range values {
		values[i] = fmt.Sprintf("(%d, repeat('x', 50000), repeat('y', 50000))", i+1)
	}
	if _, err := session.Execute(ctx, "INSERT INTO typed_prepared_many VALUES "+strings.Join(values, ",")); err != nil {
		t.Fatal(err)
	}
	largeSQL := "SELECT id, v1, v2 FROM typed_prepared_many ORDER BY id"
	preparedJSON, err = nativeBytes(map[string]any{"op": "execute", "handle": session.handle, "sql": largeSQL, "params": []Cell{}, "prepare": true, "prepared_execution": false})
	if err != nil || nativeError(preparedJSON) != nil {
		t.Fatalf("large JSON prepare: err=%v response=%q", err, preparedJSON)
	}
	frame, err := nativeBytes(map[string]any{"op": "execute", "handle": session.handle, "sql": largeSQL, "params": []Cell{}, "prepare": false, "prepared_execution": true, "result_format": "typed_batch"})
	if err != nil {
		t.Fatal(err)
	}
	typ, _, err := typedHeaderMinimal(frame)
	if err != nil || typ != 1 || typedSequence(frame) != 0 {
		t.Fatalf("prepared schema frame type=%d sequence=%d err=%v", typ, typedSequence(frame), err)
	}
	batchCount := 0
	expectedSequence := uint64(1)
	for {
		frame, err = nativeBytes(map[string]any{"op": "fetch", "handle": session.handle})
		if err != nil {
			t.Fatal(err)
		}
		typ, _, err = typedHeaderMinimal(frame)
		if err != nil || typedSequence(frame) != expectedSequence {
			t.Fatalf("prepared frame type=%d sequence=%d expected=%d err=%v", typ, typedSequence(frame), expectedSequence, err)
		}
		switch typ {
		case 2:
			batchCount++
		case 3:
			if batchCount < 2 {
				t.Fatalf("prepared result had only %d BATCH frames", batchCount)
			}
		case 5:
			t.Logf("prepared raw frames batches=%d status_sequence=%d end_sequence=%d", batchCount, expectedSequence-1, typedSequence(frame))
			return
		default:
			t.Fatalf("unexpected prepared frame type=%d", typ)
		}
		expectedSequence++
	}
}
