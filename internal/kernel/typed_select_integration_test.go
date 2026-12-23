package kernel

import (
	"context"
	"crypto/sha256"
	"encoding/binary"
	"encoding/hex"
	"encoding/json"
	"errors"
	"fmt"
	"math"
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

func errorFrom(err error) *Error {
	var native *Error
	if errors.As(err, &native) {
		return native
	}
	return nil
}

func minInt(a, b int) int {
	if a < b {
		return a
	}
	return b
}

func requireNativeError(t *testing.T, data []byte) *Error {
	t.Helper()
	err := nativeError(data)
	if err == nil {
		t.Fatalf("expected native error envelope, response=%q", data)
	}
	var native *Error
	if !errors.As(err, &native) {
		t.Fatalf("native error did not preserve Error type: %v", err)
	}
	return native
}

func requireNoContinuation(t *testing.T, session *Session) {
	t.Helper()
	data, err := nativeBytes(map[string]any{"op": "fetch", "handle": session.handle})
	if err != nil {
		t.Fatalf("fetch after pending cleanup: %v", err)
	}
	native := requireNativeError(t, data)
	if !strings.Contains(native.Message, "no result continuation") {
		t.Fatalf("unexpected fetch-after-cleanup error: %v", native)
	}
}

func assertReplyParity(t *testing.T, label string, jsonReply, typedReply Reply) {
	t.Helper()
	if !reflect.DeepEqual(jsonReply.Columns, typedReply.Columns) {
		t.Fatalf("%s columns mismatch JSON=%+v typed=%+v", label, jsonReply.Columns, typedReply.Columns)
	}
	if !reflect.DeepEqual(jsonReply.Rows, typedReply.Rows) {
		t.Fatalf("%s rows mismatch JSON=%+v typed=%+v", label, jsonReply.Rows, typedReply.Rows)
	}
	if jsonReply.Affected != typedReply.Affected || jsonReply.InsertID != typedReply.InsertID ||
		jsonReply.InTransaction != typedReply.InTransaction || jsonReply.Autocommit != typedReply.Autocommit ||
		jsonReply.Parameters != typedReply.Parameters || jsonReply.WaitTimeout != typedReply.WaitTimeout {
		t.Fatalf("%s status mismatch JSON=%+v typed=%+v", label, jsonReply, typedReply)
	}
	if replyContentHash(jsonReply) != replyContentHash(typedReply) {
		t.Fatalf("%s hash mismatch JSON=%s typed=%s", label, replyContentHash(jsonReply), replyContentHash(typedReply))
	}
}

type cancelOnErrCallContext struct {
	context.Context
	cancel    context.CancelFunc
	cancelAt  int
	errCalls  int
	triggered bool
}

func (c *cancelOnErrCallContext) Err() error {
	c.errCalls++
	if c.errCalls == c.cancelAt {
		c.triggered = true
		c.cancel()
	}
	return c.Context.Err()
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
	if _, err := session.ExecuteTyped(ctx, "SELECT CAST(1.25 AS DECIMAL(10,2))"); errorFrom(err) == nil || errorFrom(err).Code != 1235 || errorFrom(err).State != "0A000" {
		t.Fatalf("decimal: %v", err)
	}
	requireNoContinuation(t, session)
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
	largeSelect := "SELECT id, v1, v2, id > 1 FROM typed_many ORDER BY id"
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
	if err != nil || typ != 1 || typedSequence(frame) != 0 {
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
	if err != nil {
		t.Fatalf("typed prepare native call: %v", err)
	}
	typedPrepareError := requireNativeError(t, typedPrepare)
	if typedPrepareError.Code != 1235 || typedPrepareError.State != "0A000" || !strings.Contains(typedPrepareError.Message, "prepare") {
		t.Fatalf("unexpected typed prepare error: %v", typedPrepareError)
	}
	t.Logf("typed prepare error_sha256=%s code=%d state=%s", errorContentHash(nativeError(typedPrepare)), typedPrepareError.Code, typedPrepareError.State)
	requireNoContinuation(t, session)
	if _, err := session.Execute(ctx, "SELECT 1"); err != nil {
		t.Fatalf("session unusable after typed prepare rejection: %v", err)
	}

	prepareSyntaxErr, err := session.Prepare(ctx, "SELECT FROM")
	if err == nil {
		t.Fatalf("invalid prepare unexpectedly succeeded: %+v", prepareSyntaxErr)
	}
	var native *Error
	if !errors.As(err, &native) || native.Code == 0 || native.State == "" || native.Message == "" {
		t.Fatalf("prepare syntax error lost fields: %v", err)
	}
	t.Logf("prepare syntax error_sha256=%s code=%d state=%s", errorContentHash(err), native.Code, native.State)
	rawPrepareSyntax, err := nativeBytes(map[string]any{"op": "execute", "handle": session.handle, "sql": "SELECT FROM", "params": []Cell{}, "prepare": true, "prepared_execution": false})
	if err != nil {
		t.Fatalf("raw prepare syntax call: %v", err)
	}
	rawPrepareSyntaxError := requireNativeError(t, rawPrepareSyntax)
	if strings.HasPrefix(string(rawPrepareSyntax), "MORSBCH1") || rawPrepareSyntaxError.Code != native.Code || rawPrepareSyntaxError.State != native.State || rawPrepareSyntaxError.Message != native.Message {
		t.Fatalf("raw prepare syntax error mismatch: typed=%v raw=%v", native, rawPrepareSyntaxError)
	}
	requireNoContinuation(t, session)
	jsonWithoutPrepare, jsonErr := session.ExecutePrepared(ctx, "SELECT 1")
	typedWithoutPrepare, typedErr := session.ExecutePreparedTyped(ctx, "SELECT 1")
	if (jsonErr == nil) != (typedErr == nil) {
		t.Fatalf("unprepared typed execution changed prepared semantics: json=%v typed=%v", jsonErr, typedErr)
	}
	if jsonErr == nil && !reflect.DeepEqual(jsonWithoutPrepare, typedWithoutPrepare) {
		t.Fatalf("unprepared prepared reply mismatch\njson=%+v\ntyped=%+v", jsonWithoutPrepare, typedWithoutPrepare)
	}
	if jsonErr == nil && replyContentHash(jsonWithoutPrepare) != replyContentHash(typedWithoutPrepare) {
		t.Fatalf("unprepared prepared hash mismatch JSON=%s typed=%s", replyContentHash(jsonWithoutPrepare), replyContentHash(typedWithoutPrepare))
	}
	if jsonErr != nil && typedErr != nil {
		var jsonNative, typedNative *Error
		if !errors.As(jsonErr, &jsonNative) || !errors.As(typedErr, &typedNative) ||
			jsonNative.Code != typedNative.Code || jsonNative.State != typedNative.State || jsonNative.Message != typedNative.Message ||
			errorContentHash(jsonErr) != errorContentHash(typedErr) {
			t.Fatalf("unprepared prepared error mismatch JSON=%v typed=%v", jsonErr, typedErr)
		}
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
	jsonNull, err := session.ExecutePrepared(ctx, "SELECT ?, ?", nil, "text")
	if err != nil {
		t.Fatalf("json prepared NULL: %v", err)
	}
	withNull, err := session.ExecutePreparedTyped(ctx, "SELECT ?, ?", nil, "text")
	if err != nil {
		t.Fatalf("typed prepared NULL: %v", err)
	}
	assertReplyParity(t, "prepared NULL", jsonNull, withNull)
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

	missingSQL := "SELECT * FROM typed_prepared_missing"
	jsonMissingErr := errorFrom(func() error {
		_, err := session.ExecutePrepared(ctx, missingSQL)
		return err
	}())
	typedMissingErr := errorFrom(func() error {
		_, err := session.ExecutePreparedTyped(ctx, missingSQL)
		return err
	}())
	if jsonMissingErr == nil || typedMissingErr == nil {
		t.Fatalf("missing table should fail in JSON and typed paths: JSON=%v typed=%v", jsonMissingErr, typedMissingErr)
	}
	if jsonMissingErr.Code != 1146 || jsonMissingErr.State != "42S02" || jsonMissingErr.Message == "" ||
		typedMissingErr.Code != jsonMissingErr.Code || typedMissingErr.State != jsonMissingErr.State || typedMissingErr.Message != jsonMissingErr.Message ||
		errorContentHash(jsonMissingErr) != errorContentHash(typedMissingErr) {
		t.Fatalf("missing table error mismatch JSON=%v typed=%v", jsonMissingErr, typedMissingErr)
	}
	t.Logf("prepared missing-table error_sha256=%s code=%d state=%s", errorContentHash(jsonMissingErr), jsonMissingErr.Code, jsonMissingErr.State)
	if _, err := session.Execute(ctx, "SELECT 1"); err != nil {
		t.Fatalf("session unusable after typed prepared error: %v", err)
	}
	if _, err := session.Prepare(ctx, "SELECT CAST(1.25 AS DECIMAL(10,2))"); err != nil {
		t.Fatal(err)
	}
	if _, err := session.ExecutePreparedTyped(ctx, "SELECT CAST(1.25 AS DECIMAL(10,2))"); err == nil {
		t.Fatal("prepared decimal should be rejected")
	} else {
		var decimalNative *Error
		if !errors.As(err, &decimalNative) || decimalNative.Code != 1235 || decimalNative.State != "0A000" || !strings.Contains(strings.ToLower(decimalNative.Message), "decimal") {
			t.Fatalf("unexpected prepared decimal error: %v", err)
		}
		t.Logf("prepared decimal error_sha256=%s code=%d state=%s", errorContentHash(err), decimalNative.Code, decimalNative.State)
	}
	requireNoContinuation(t, session)
	if _, err := session.Execute(ctx, "SELECT 1"); err != nil {
		t.Fatalf("session unusable after prepared boolean rejection: %v", err)
	}
	if _, err := session.ExecuteTyped(ctx, "SELECT 1"); err != nil {
		t.Fatalf("typed session unusable after prepared boolean rejection: %v", err)
	}
	if _, err := session.ExecutePreparedTyped(ctx, "SELECT 1"); err != nil {
		t.Fatalf("prepared typed session unusable after prepared boolean rejection: %v", err)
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
	largeSQL := "SELECT id, v1, v2, id > 1 FROM typed_prepared_many ORDER BY id"
	preparedJSON, err = nativeBytes(map[string]any{"op": "execute", "handle": session.handle, "sql": largeSQL, "params": []Cell{}, "prepare": true, "prepared_execution": false})
	if err != nil || nativeError(preparedJSON) != nil {
		t.Fatalf("large JSON prepare: err=%v response=%q", err, preparedJSON)
	}
	jsonPreparedLarge, err := session.ExecutePrepared(ctx, largeSQL)
	if err != nil {
		t.Fatalf("large JSON prepared: %v", err)
	}
	typedPreparedLarge, err := session.ExecutePreparedTyped(ctx, largeSQL)
	if err != nil {
		t.Fatalf("large typed prepared: %v", err)
	}
	assertReplyParity(t, "prepared large", jsonPreparedLarge, typedPreparedLarge)
	if len(jsonPreparedLarge.Rows) != 140 || len(typedPreparedLarge.Rows) != 140 {
		t.Fatalf("prepared large row count JSON=%d typed=%d", len(jsonPreparedLarge.Rows), len(typedPreparedLarge.Rows))
	}
	t.Logf("prepared large json_sha256=%s typed_sha256=%s", replyContentHash(jsonPreparedLarge), replyContentHash(typedPreparedLarge))

	jsonRaw, err := nativeBytes(map[string]any{"op": "execute", "handle": session.handle, "sql": largeSQL, "params": []Cell{}, "prepare": false, "prepared_execution": true})
	if err != nil {
		t.Fatal(err)
	}
	var jsonEnvelope struct {
		Value Reply  `json:"value"`
		Error *Error `json:"error"`
	}
	if strings.HasPrefix(string(jsonRaw), "MORSBCH1") || json.Unmarshal(jsonRaw, &jsonEnvelope) != nil || jsonEnvelope.Error != nil || jsonEnvelope.Value.Cursor != 1 {
		t.Fatalf("raw JSON prepared execute was not a pending JSON reply: %q", jsonRaw[:minInt(len(jsonRaw), 160)])
	}
	jsonFetches := 0
	for jsonEnvelope.Value.Cursor != 0 {
		jsonFetch, fetchErr := nativeBytes(map[string]any{"op": "fetch", "handle": session.handle})
		if fetchErr != nil || strings.HasPrefix(string(jsonFetch), "MORSBCH1") {
			t.Fatalf("raw JSON pending fetch changed format: err=%v response=%q", fetchErr, jsonFetch)
		}
		var nextJSON struct {
			Value Reply  `json:"value"`
			Error *Error `json:"error"`
		}
		if json.Unmarshal(jsonFetch, &nextJSON) != nil || nextJSON.Error != nil {
			t.Fatalf("raw JSON pending fetch error: %q", jsonFetch)
		}
		jsonEnvelope.Value.Cursor = nextJSON.Value.Cursor
		jsonFetches++
	}
	t.Logf("prepared JSON pending fetches=%d remained JSON envelope", jsonFetches)

	frame, err := nativeBytes(map[string]any{"op": "execute", "handle": session.handle, "sql": largeSQL, "params": []Cell{}, "prepare": false, "prepared_execution": true, "result_format": "typed_batch"})
	if err != nil {
		t.Fatal(err)
	}
	typ, _, err := typedHeaderMinimal(frame)
	if err != nil || typ != 1 || typedSequence(frame) != 0 {
		t.Fatalf("prepared schema frame type=%d sequence=%d err=%v", typ, typedSequence(frame), err)
	}
	statusSeen := false
	batchCount := 0
	expectedSequence := uint64(1)
frameLoop:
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
			if statusSeen {
				t.Fatal("batch after status")
			}
			batchCount++
		case 3:
			if statusSeen {
				t.Fatal("duplicate status")
			}
			statusSeen = true
			if batchCount < 2 {
				t.Fatalf("prepared result had only %d BATCH frames", batchCount)
			}
		case 5:
			if !statusSeen {
				t.Fatal("missing status")
			}
			t.Logf("prepared raw frames batches=%d status_sequence=%d end_sequence=%d", batchCount, expectedSequence-1, typedSequence(frame))
			requireNoContinuation(t, session)
			pendingFrame, pendingErr := nativeBytes(map[string]any{"op": "execute", "handle": session.handle, "sql": largeSQL, "params": []Cell{}, "prepare": false, "prepared_execution": true, "result_format": "typed_batch"})
			if pendingErr != nil {
				t.Fatal(pendingErr)
			}
			pendingType, _, pendingParseErr := typedHeaderMinimal(pendingFrame)
			if pendingParseErr != nil || pendingType != 1 {
				t.Fatalf("pending setup did not return SCHEMA: type=%d err=%v", pendingType, pendingParseErr)
			}
			if _, err := session.ExecutePreparedTyped(ctx, "INSERT INTO typed_prepared_guard VALUES (?)", int64(2)); err == nil {
				t.Fatal("typed prepared DML should clear an existing pending result and fail")
			}
			requireNoContinuation(t, session)
			count, err := session.Execute(ctx, "SELECT COUNT(*) FROM typed_prepared_guard")
			if err != nil || len(count.Rows) != 1 || string(count.Rows[0][0].Value) != "0" {
				t.Fatalf("failed typed prepared DML had side effects: reply=%+v err=%v", count, err)
			}
			if _, err := session.ExecutePrepared(ctx, "SELECT 1"); err != nil {
				t.Fatalf("JSON prepared after typed prepared: %v", err)
			}
			if _, err := session.ExecutePreparedTyped(ctx, "SELECT 1"); err != nil {
				t.Fatalf("typed prepared after JSON prepared: %v", err)
			}
			break frameLoop
		default:
			t.Fatalf("unexpected prepared frame type=%d", typ)
		}
		expectedSequence++
	}

	cancelBase, cancelFetch := context.WithCancel(ctx)
	cancelCtx := &cancelOnErrCallContext{Context: cancelBase, cancel: cancelFetch, cancelAt: 4}
	if _, err := session.ExecutePreparedTyped(cancelCtx, largeSQL); !errors.Is(err, context.Canceled) {
		t.Fatalf("fetch-time cancel error=%v", err)
	}
	if !cancelCtx.triggered {
		t.Fatal("fetch-time cancellation context was not triggered")
	}
	t.Logf("fetch-time cancellation triggered after Err calls=%d", cancelCtx.errCalls)
	requireNoContinuation(t, session)
	if _, err := session.Execute(ctx, "SELECT 1"); err != nil {
		t.Fatalf("session unusable after fetch-time cancel JSON: %v", err)
	}
	if _, err := session.ExecutePreparedTyped(ctx, "SELECT 1"); err != nil {
		t.Fatalf("session unusable after fetch-time cancel typed prepared: %v", err)
	}

	session2, err := engine.NewSession()
	if err != nil {
		t.Fatal(err)
	}
	if _, err := session2.Execute(ctx, "CREATE TEMPORARY TABLE typed_prepared_close(id INT, v1 VARCHAR(50000), v2 VARCHAR(50000))"); err != nil {
		t.Fatal(err)
	}
	if _, err := session2.Execute(ctx, "INSERT INTO typed_prepared_close VALUES "+strings.Join(values, ",")); err != nil {
		t.Fatal(err)
	}
	closeSQL := "SELECT id, v1, v2, id > 1 FROM typed_prepared_close ORDER BY id"
	if _, err := session2.Prepare(ctx, closeSQL); err != nil {
		t.Fatal(err)
	}
	closeSchema, err := nativeBytes(map[string]any{"op": "execute", "handle": session2.handle, "sql": closeSQL, "params": []Cell{}, "prepare": false, "prepared_execution": true, "result_format": "typed_batch"})
	if err != nil {
		t.Fatal(err)
	}
	closeType, _, err := typedHeaderMinimal(closeSchema)
	if err != nil || closeType != 1 {
		t.Fatalf("close test schema type=%d err=%v", closeType, err)
	}
	closeBatch, err := nativeBytes(map[string]any{"op": "fetch", "handle": session2.handle})
	if err != nil {
		t.Fatal(err)
	}
	closeBatchType, _, err := typedHeaderMinimal(closeBatch)
	if err != nil || closeBatchType != 2 {
		t.Fatalf("close test first batch type=%d err=%v", closeBatchType, err)
	}
	if err := session2.Close(); err != nil {
		t.Fatalf("close pending session: %v", err)
	}
	closedFetch, err := nativeBytes(map[string]any{"op": "fetch", "handle": session2.handle})
	if err != nil {
		t.Fatal(err)
	}
	closedNative := requireNativeError(t, closedFetch)
	if !strings.Contains(closedNative.Message, "invalid or closed native handle") {
		t.Fatalf("unexpected closed session fetch error: %v", closedNative)
	}
	t.Logf("close pending cleanup error_sha256=%s code=%d state=%s", errorContentHash(closedNative), closedNative.Code, closedNative.State)
	if _, err := session.Execute(ctx, "SELECT 1"); err != nil {
		t.Fatalf("original session unusable after session close: %v", err)
	}
	session3, err := engine.NewSession()
	if err != nil {
		t.Fatal(err)
	}
	defer session3.Close()
	if _, err := session3.Prepare(ctx, "SELECT ?"); err != nil {
		t.Fatal(err)
	}
	json3, err := session3.ExecutePrepared(ctx, "SELECT ?", int64(3))
	if err != nil {
		t.Fatal(err)
	}
	typed3, err := session3.ExecutePreparedTyped(ctx, "SELECT ?", int64(3))
	if err != nil {
		t.Fatal(err)
	}
	assertReplyParity(t, "session3 prepared", json3, typed3)
	t.Logf("session3 prepared reply_sha256=%s", replyContentHash(typed3))
}

func TestTypedFixedWidth(t *testing.T) {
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
	for _, q := range []string{
		"CREATE TEMPORARY TABLE fw(id INT,b BOOL,u TINYINT UNSIGNED,s SMALLINT UNSIGNED,i INT UNSIGNED,n BIGINT UNSIGNED,f FLOAT,d DOUBLE,v VARCHAR(10),j JSON)",
		`INSERT INTO fw VALUES
(1,true,0,0,0,0,0.0,0.0,'a','{}'),
(2,false,1,256,65536,9223372036854775807,-0.0,-0.0,'b','[]'),
(3,NULL,255,65535,4294967295,9223372036854775808,1.0,1.0,NULL,NULL),
(4,true,NULL,NULL,NULL,18446744073709551615,-42.0,-42.0,'c','{}'),
(5,NULL,NULL,NULL,NULL,NULL,NULL,NULL,NULL,NULL),
(6,false,0,0,0,0,0.1,0.1,'a','{}'),
(7,true,0,0,0,0,3.14,1.25,'a','{}'),
(8,true,0,0,0,0,1e-38,1e-5,'a','{}'),
(9,true,0,0,0,0,3.4e38,1e20,'a','{}'),
(10,true,0,0,0,0,1,1e-20,'a','{}'),
(11,true,0,0,0,0,1,1.79e308,'a','{}'),
(12,true,0,0,0,0,1,2.23e-308,'a','{}'),
(13,true,0,0,0,0,1,1e15,'a','{}'),
(14,true,0,0,0,0,1,1e16,'a','{}'),
(15,true,0,0,0,0,1,1e-6,'a','{}')`,
		"CREATE TEMPORARY TABLE unsupported(f FLOAT(6,2),d DOUBLE(10,2),x BINARY(2),v VECF32(2))",
		"INSERT INTO unsupported VALUES(1,1,'ab','[1,2]')",
	} {
		if _, err := session.Execute(ctx, q); err != nil {
			t.Fatal(q, err)
		}
	}
	for _, mode := range []string{"plain", "prepared"} {
		execute, typed := session.Execute, session.ExecuteTyped
		if mode == "prepared" {
			execute, typed = session.ExecutePrepared, session.ExecutePreparedTyped
		}
		for _, tc := range []struct {
			name, q string
			args    []any
			reject  bool
		}{
			{"bool", "SELECT TRUE, FALSE, NULL, 1 = 1, 1 = 2", nil, false},
			{"params", "SELECT ? = ?, ? > ?", []any{int64(1), int64(1), int64(2), int64(3)}, false},
			{"uint", "SELECT u,s,i,n FROM fw ORDER BY id", nil, false},
			{"float", "SELECT f,d FROM fw ORDER BY id", nil, false},
			{"mixed", "SELECT b,u,s,i,n,f,d,id,v,j FROM fw ORDER BY id", nil, false},
			{"floatDisplay", "SELECT f FROM unsupported", nil, true},
			{"doubleDisplay", "SELECT d FROM unsupported", nil, true},
			{"vector_metric", "SELECT L2_NORM(v) FROM unsupported", nil, true},
			{"decimal", "SELECT CAST(1.25 AS DECIMAL(10,2))", nil, true},
			{"date", "SELECT DATE '2026-12-23'", nil, true},
			{"binary", "SELECT x FROM unsupported", nil, true},
		} {
			t.Run(mode+"/"+tc.name, func(t *testing.T) {
				if mode == "prepared" {
					if _, err := session.Prepare(ctx, tc.q); err != nil {
						t.Fatal(err)
					}
				}
				j, err := execute(ctx, tc.q, tc.args...)
				if err != nil {
					t.Fatal(err)
				}
				r, err := typed(ctx, tc.q, tc.args...)
				if tc.reject {
					if tc.name == "vector_metric" && j.Columns[0].Kind != "vector_metric" {
						t.Fatal(j.Columns)
					}
					e := errorFrom(err)
					if e == nil || e.Code != 1235 || e.State != "0A000" {
						t.Fatalf("columns=%v err=%v", j.Columns, err)
					}
					t.Logf("%s %s code=%d state=%s hash=%s", mode, tc.name, e.Code, e.State, errorContentHash(err))
					requireNoContinuation(t, session)
					if _, err = session.Execute(ctx, "SELECT 1"); err != nil {
						t.Fatal(err)
					}
					if _, err = session.ExecuteTyped(ctx, "SELECT 1"); err != nil {
						t.Fatal(err)
					}
					return
				}
				if err != nil {
					t.Fatal(err)
				}
				assertReplyParity(t, tc.name, j, r)
				if tc.name == "mixed" {
					if len(r.Rows) != 15 {
						t.Fatal(len(r.Rows))
					}
					for i, k := range []string{"boolean", "uint8", "uint16", "uint32", "uint64", "float32", "float", "int32", "varchar", "json"} {
						if r.Columns[i].Kind != k {
							t.Fatal(r.Columns)
						}
					}
					for i, k := range []string{"int", "int", "int", "int", "uint", "float", "float"} {
						if r.Rows[0][i].Type != k || r.Rows[4][i].Type != "null" {
							t.Fatal(r.Rows[0], r.Rows[4])
						}
					}
				}
				if tc.name == "uint" {
					for i, want := range []string{"0", "9223372036854775807", "9223372036854775808", "18446744073709551615"} {
						if got := string(r.Rows[i][3].Value); got != want {
							t.Fatalf("uint64 got %s want %s", got, want)
						}
					}
				}
				if tc.name == "float" {
					raw, _ := json.Marshal(r.Rows)
					t.Logf("float rows=%s", raw)
				}
				t.Logf("%s %s json_sha256=%s typed_sha256=%s", mode, tc.name, replyContentHash(j), replyContentHash(r))
			})
		}
	}
}

func TestTypedFixedWidthInvalid(t *testing.T) {
	for _, k := range []byte{2, 3} {
		for _, w := range []uint32{0, 128} {
			schema := make([]byte, 18)
			schema[0], schema[6] = 1, k
			binary.LittleEndian.PutUint32(schema[7:], w)
			if err := decodeTypedSchema(&Reply{}, &typedWireReader{b: schema}); err == nil {
				t.Fatal(k, w)
			}
		}
	}
	for _, tc := range []struct {
		k    byte
		name string
		bits uint64
	}{
		{1, "boolean", 2}, {1, "boolean", math.MaxUint64}, {2, "uint8", 256}, {2, "uint16", 65536}, {2, "uint32", 1 << 32},
		{3, "float", math.Float64bits(math.NaN())}, {3, "float", math.Float64bits(math.Inf(1))}, {3, "float32", math.Float64bits(math.Inf(-1))}, {3, "float32", math.Float64bits(0.1)},
	} {
		b := make([]byte, 34)
		b[0], b[4], b[8], b[13], b[18] = 1, 1, tc.k, 1, 8
		out := Reply{Columns: []Column{{Kind: tc.name}}}
		if err := decodeTypedBatch(&out, &typedWireReader{b: b}); err != nil {
			t.Fatal(err)
		}
		binary.LittleEndian.PutUint64(b[26:], tc.bits)
		if err := decodeTypedBatch(&out, &typedWireReader{b: b}); err == nil {
			t.Fatal(tc)
		}
	}
}
