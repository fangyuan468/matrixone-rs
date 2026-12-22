//go:build c09baseline

package kernel

import (
	"context"
	"crypto/sha256"
	"encoding/hex"
	"encoding/json"
	"errors"
	"fmt"
	"os"
	"runtime"
	"sort"
	"strings"
	"testing"
	"time"
)

const c09BaselineRepeats = 5

type c09PhaseTotals struct {
	RequestMarshalNS int64 `json:"request_marshal_ns"`
	NativeCallNS     int64 `json:"native_call_ns"`
	ResponseCopyNS   int64 `json:"response_copy_ns"`
	EnvelopeDecodeNS int64 `json:"envelope_decode_ns"`
	ReplyDecodeNS    int64 `json:"reply_decode_ns"`
	RowsAppendNS     int64 `json:"rows_append_ns"`
	RequestBytes     int64 `json:"request_bytes"`
	ResponseBytes    int64 `json:"response_bytes"`
	ResultBytes      int64 `json:"result_bytes"`
	FrameCount       int64 `json:"frame_count"`
	Rows             int64 `json:"rows"`
	Columns          int64 `json:"columns"`
}

type c09Sample struct {
	DurationNS     int64  `json:"duration_ns"`
	AllocBytes     uint64 `json:"alloc_bytes"`
	Allocations    uint64 `json:"allocations"`
	GCCycles       uint32 `json:"gc_cycles"`
	GCPauseNS      uint64 `json:"gc_pause_ns"`
	RequestBytes   int64  `json:"request_bytes"`
	ResponseBytes  int64  `json:"response_bytes"`
	FrameCount     int64  `json:"frame_count"`
	Rows           int64  `json:"rows"`
	Columns        int64  `json:"columns"`
	CellValueBytes int64  `json:"cell_value_bytes"`
	Affected       uint64 `json:"affected"`
	InsertID       uint64 `json:"insert_id"`
	InTransaction  bool   `json:"in_transaction"`
	Autocommit     bool   `json:"autocommit"`
	WaitTimeout    uint64 `json:"wait_timeout"`
	ResultHash     string `json:"result_hash"`
	Error          string `json:"error,omitempty"`
	ErrorCode      uint16 `json:"error_code,omitempty"`
	ErrorState     string `json:"error_state,omitempty"`
}

type c09Scenario struct {
	Name            string           `json:"name"`
	SQL             string           `json:"sql"`
	RowsExpected    int              `json:"rows_expected"`
	ColumnsExpected int              `json:"columns_expected"`
	Repeats         int              `json:"repeats"`
	Warmup          int              `json:"warmup"`
	Samples         []c09Sample      `json:"samples"`
	PhaseTotals     c09PhaseTotals   `json:"phase_totals"`
	PercentilesNS   map[string]int64 `json:"percentiles_ns"`
	ResultHashes    []string         `json:"result_hashes"`
	Status          string           `json:"status"`
	Failure         string           `json:"failure,omitempty"`
	ExpectedError   bool             `json:"expected_error"`
}

type c09BaselineReport struct {
	Protocol             string           `json:"protocol"`
	Repeats              int              `json:"repeats"`
	Warmup               int              `json:"warmup"`
	GoVersion            string           `json:"go_version"`
	NativeBoundary       string           `json:"native_boundary"`
	KernelTimingBoundary string           `json:"kernel_timing_boundary"`
	Scenarios            []c09Scenario    `json:"scenarios"`
	SpecialScenarios     []map[string]any `json:"special_scenarios"`
}

type c09CallResult struct {
	Reply  Reply
	Phases c09PhaseTotals
	Error  error
}

func c09InstrumentedCall(request any, out any) c09CallResult {
	var result c09CallResult
	start := time.Now()
	input, err := json.Marshal(request)
	result.Phases.RequestMarshalNS = time.Since(start).Nanoseconds()
	if err != nil {
		result.Error = err
		return result
	}
	result.Phases.RequestBytes = int64(len(input))
	start = time.Now()
	buffer := c09NativeCall(input)
	runtime.KeepAlive(input)
	result.Phases.NativeCallNS = time.Since(start).Nanoseconds()
	if buffer.status != 0 {
		result.Error = errors.New("native response allocation failed")
		return result
	}
	defer c09NativeFree(buffer)
	if buffer.structSize != c09NativeBufferSize() || buffer.length > MaxResultBytes || buffer.data == nil {
		result.Error = errors.New("invalid native response layout or size")
		return result
	}
	start = time.Now()
	data := c09NativeCopy(buffer)
	result.Phases.ResponseCopyNS = time.Since(start).Nanoseconds()
	result.Phases.ResponseBytes = int64(len(data))
	var envelope struct {
		Value json.RawMessage `json:"value"`
		Error *Error          `json:"error"`
	}
	start = time.Now()
	err = json.Unmarshal(data, &envelope)
	result.Phases.EnvelopeDecodeNS = time.Since(start).Nanoseconds()
	if err != nil {
		result.Error = err
		return result
	}
	if envelope.Error != nil {
		result.Error = envelope.Error
		return result
	}
	result.Phases.ResultBytes = int64(len(envelope.Value))
	if out == nil {
		return result
	}
	start = time.Now()
	err = json.Unmarshal(envelope.Value, out)
	result.Phases.ReplyDecodeNS = time.Since(start).Nanoseconds()
	if err != nil {
		result.Error = err
	}
	return result
}

func c09InstrumentedExecute(session *Session, ctx context.Context, sql string, args ...any) c09CallResult {
	return c09InstrumentedExecuteMode(session, ctx, sql, false, false, args...)
}

func c09InstrumentedExecuteMode(session *Session, ctx context.Context, sql string, prepare, preparedExecution bool, args ...any) c09CallResult {
	params := make([]Cell, len(args))
	for i, value := range args {
		cell, err := parameter(value)
		if err != nil {
			return c09CallResult{Error: err}
		}
		params[i] = cell
	}
	first := c09InstrumentedCall(map[string]any{"op": "reset_cancel", "handle": session.handle}, nil)
	if first.Error != nil {
		return first
	}
	var executeReply Reply
	callResult := c09CallResult{}
	callResult = c09InstrumentedCall(map[string]any{
		"op": "execute", "handle": session.handle, "sql": sql, "params": params,
		"prepare": prepare, "prepared_execution": preparedExecution,
	}, &executeReply)
	callResult.Reply = executeReply
	callResult.Phases.RequestMarshalNS += first.Phases.RequestMarshalNS
	callResult.Phases.NativeCallNS += first.Phases.NativeCallNS
	callResult.Phases.ResponseCopyNS += first.Phases.ResponseCopyNS
	callResult.Phases.EnvelopeDecodeNS += first.Phases.EnvelopeDecodeNS
	callResult.Phases.ReplyDecodeNS += first.Phases.ReplyDecodeNS
	callResult.Phases.RequestBytes += first.Phases.RequestBytes
	callResult.Phases.ResponseBytes += first.Phases.ResponseBytes
	callResult.Phases.ResultBytes += first.Phases.ResultBytes
	callResult.Phases.FrameCount++
	if callResult.Error != nil {
		return callResult
	}

	for callResult.Reply.Cursor != 0 {
		var next Reply
		fetch := c09InstrumentedCall(map[string]any{"op": "fetch", "handle": session.handle}, &next)
		callResult.Phases.RequestMarshalNS += fetch.Phases.RequestMarshalNS
		callResult.Phases.NativeCallNS += fetch.Phases.NativeCallNS
		callResult.Phases.ResponseCopyNS += fetch.Phases.ResponseCopyNS
		callResult.Phases.EnvelopeDecodeNS += fetch.Phases.EnvelopeDecodeNS
		callResult.Phases.ReplyDecodeNS += fetch.Phases.ReplyDecodeNS
		callResult.Phases.RequestBytes += fetch.Phases.RequestBytes
		callResult.Phases.ResponseBytes += fetch.Phases.ResponseBytes
		callResult.Phases.ResultBytes += fetch.Phases.ResultBytes
		callResult.Phases.FrameCount++
		if fetch.Error != nil {
			callResult.Error = fetch.Error
			return callResult
		}
		start := time.Now()
		callResult.Reply.Rows = append(callResult.Reply.Rows, next.Rows...)
		callResult.Phases.RowsAppendNS += time.Since(start).Nanoseconds()
		callResult.Reply.Cursor = next.Cursor
	}
	callResult.Phases.Rows = int64(len(callResult.Reply.Rows))
	callResult.Phases.Columns = int64(len(callResult.Reply.Columns))
	return callResult
}

func c09HashReply(reply Reply) string {
	data, _ := json.Marshal(reply)
	hash := sha256.Sum256(data)
	return hex.EncodeToString(hash[:])
}

func c09Percentile(values []int64, percentile int) int64 {
	if len(values) == 0 {
		return 0
	}
	sorted := append([]int64(nil), values...)
	sort.Slice(sorted, func(i, j int) bool { return sorted[i] < sorted[j] })
	index := (percentile*len(sorted)+99)/100 - 1
	if index < 0 {
		index = 0
	}
	if index >= len(sorted) {
		index = len(sorted) - 1
	}
	return sorted[index]
}

func c09CellValueBytes(reply Reply) int64 {
	var total int64
	for _, row := range reply.Rows {
		for _, cell := range row {
			total += int64(len(cell.Value))
		}
	}
	return total
}

func c09Measure(run func() (Reply, error)) (c09Sample, c09PhaseTotals) {
	var before, after runtime.MemStats
	runtime.ReadMemStats(&before)
	start := time.Now()
	reply, err := run()
	duration := time.Since(start).Nanoseconds()
	runtime.ReadMemStats(&after)
	sample := c09Sample{DurationNS: duration, AllocBytes: after.TotalAlloc - before.TotalAlloc,
		Allocations: after.Mallocs - before.Mallocs, GCCycles: after.NumGC - before.NumGC,
		GCPauseNS: after.PauseTotalNs - before.PauseTotalNs, Rows: int64(len(reply.Rows)),
		Columns: int64(len(reply.Columns)), CellValueBytes: c09CellValueBytes(reply),
		Affected: reply.Affected, InsertID: reply.InsertID, InTransaction: reply.InTransaction,
		Autocommit: reply.Autocommit, WaitTimeout: reply.WaitTimeout, ResultHash: c09HashReply(reply)}
	if err != nil {
		sample.Error = err.Error()
		var nativeErr *Error
		if errors.As(err, &nativeErr) {
			sample.ErrorCode, sample.ErrorState = nativeErr.Code, nativeErr.State
		}
	}
	return sample, c09PhaseTotals{}
}

func c09ExpectedError(name string, code uint16, state string) bool {
	wantCode, wantState := uint16(0), ""
	switch name {
	case "one_row_over_8m":
		wantCode, wantState = 1037, "HY001"
	case "prepared_error":
		wantCode, wantState = 1064, "HY000"
	case "execution_error":
		wantCode, wantState = 1146, "42S02"
	default:
		return false
	}
	return code == wantCode && state == wantState
}

func c09RunScenario(scenario c09Scenario, run func(int) (Reply, error)) c09Scenario {
	for range scenario.Warmup {
		if _, err := run(-1); err != nil {
			scenario.Status = "failed"
			scenario.Failure = "warmup: " + err.Error()
			return scenario
		}
	}
	var durations []int64
	for i := range scenario.Repeats {
		sample, phases := c09Measure(func() (Reply, error) { return run(i) })
		scenario.Samples = append(scenario.Samples, sample)
		scenario.ResultHashes = append(scenario.ResultHashes, sample.ResultHash)
		scenario.PhaseTotals.RequestMarshalNS += phases.RequestMarshalNS
		scenario.PhaseTotals.NativeCallNS += phases.NativeCallNS
		scenario.PhaseTotals.ResponseCopyNS += phases.ResponseCopyNS
		scenario.PhaseTotals.EnvelopeDecodeNS += phases.EnvelopeDecodeNS
		scenario.PhaseTotals.ReplyDecodeNS += phases.ReplyDecodeNS
		scenario.PhaseTotals.RowsAppendNS += phases.RowsAppendNS
		scenario.PhaseTotals.RequestBytes += phases.RequestBytes
		scenario.PhaseTotals.ResponseBytes += phases.ResponseBytes
		scenario.PhaseTotals.ResultBytes += phases.ResultBytes
		scenario.PhaseTotals.FrameCount += phases.FrameCount
		durations = append(durations, sample.DurationNS)
	}
	scenario.PercentilesNS = map[string]int64{
		"p50": c09Percentile(durations, 50),
		"p95": c09Percentile(durations, 95),
		"p99": c09Percentile(durations, 99),
	}
	allSucceeded := true
	allErrored := true
	shapeOK := true
	hashesOK := true
	var firstHash string
	for _, sample := range scenario.Samples {
		if sample.Error == "" {
			allErrored = false
			if !scenario.ExpectedError && (sample.Rows != int64(scenario.RowsExpected) || sample.Columns != int64(scenario.ColumnsExpected)) {
				shapeOK = false
			}
		} else {
			allSucceeded = false
			if !c09ExpectedError(scenario.Name, sample.ErrorCode, sample.ErrorState) {
				shapeOK = false
			}
		}
		if firstHash == "" {
			firstHash = sample.ResultHash
		} else if sample.Error == "" && scenario.Name != "dml_insert_metadata" && sample.ResultHash != firstHash {
			hashesOK = false
		}
	}
	if !scenario.ExpectedError && !hashesOK {
		shapeOK = false
	}
	if scenario.ExpectedError && allErrored {
		scenario.Status = "expected_error"
	} else if !scenario.ExpectedError && allSucceeded && shapeOK {
		scenario.Status = "passed"
	} else {
		scenario.Status = "failed"
		if !shapeOK {
			scenario.Failure = fmt.Sprintf("result shape/hash/error contract mismatch, expected %d rows x %d columns", scenario.RowsExpected, scenario.ColumnsExpected)
		} else {
			scenario.Failure = "sample success/error state did not match scenario"
		}
	}
	return scenario
}

func c09CheckReply(name string, reply Reply) error {
	switch name {
	case "successful_set_state":
		if reply.WaitTimeout != 3 {
			return fmt.Errorf("wait_timeout=%d, want 3", reply.WaitTimeout)
		}
	case "dml_insert_metadata":
		if reply.Affected != 1 || reply.InsertID == 0 || reply.InTransaction != false || reply.Autocommit != true {
			return fmt.Errorf("invalid DML metadata: affected=%d insert_id=%d in_tx=%v autocommit=%v", reply.Affected, reply.InsertID, reply.InTransaction, reply.Autocommit)
		}
	case "prepared_success":
		if len(reply.Rows) != 1 || len(reply.Columns) != 2 || string(reply.Rows[0][0].Value) != `7` || string(reply.Rows[0][1].Value) != `"prepared"` {
			return fmt.Errorf("prepared reply did not contain bound values")
		}
	}
	return nil
}

func c09DrainFrames(ctx context.Context, session *Session, reply Reply, delay time.Duration) (Reply, int, error) {
	frames := 1
	for reply.Cursor != 0 {
		if err := ctx.Err(); err != nil {
			return reply, frames, err
		}
		if delay > 0 {
			time.Sleep(delay)
		}
		var next Reply
		fetch := c09InstrumentedCall(map[string]any{"op": "fetch", "handle": session.handle}, &next)
		if fetch.Error != nil {
			return reply, frames, fetch.Error
		}
		reply.Rows = append(reply.Rows, next.Rows...)
		reply.Cursor = next.Cursor
		frames++
	}
	return reply, frames, nil
}

func TestC09JSONBridgeBaseline(t *testing.T) {
	path := t.TempDir()
	engine, err := Open(path)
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
	setup := []string{
		"CREATE TABLE c09_mixed (id INT PRIMARY KEY, u BIGINT UNSIGNED, f FLOAT, d DECIMAL(10,2), dte DATE, dt DATETIME(3), ts TIMESTAMP(3), tm TIME(3), j JSON, txt TEXT, bin VARBINARY(8), v VECF32(3), v64 VECF64(3))",
		"INSERT INTO c09_mixed VALUES (1,18446744073709551615,1.25,123.45,'2024-02-29','2024-02-29 12:34:56.789','2024-02-29 12:34:56.789','12:34:56.789','{\"x\":1}','中🙂',X'00ff','[1,2,3]','[16777217,0,1]'),(2,NULL,NULL,NULL,NULL,NULL,NULL,NULL,NULL,'',X'','[0,0,0]','[0,0,0]'),(3,7,1.25,123.45,'2024-02-29','2024-02-29 12:34:56.789','2024-02-29 12:34:56.789','12:34:56.789','{\"x\":1}','中🙂',X'00ff','[1,2,3]','[16777217,0,1]')",
		"CREATE TABLE c09_narrow (id INT PRIMARY KEY, payload VARCHAR(32))",
		"INSERT INTO c09_narrow SELECT result, repeat('n',32) FROM generate_series(1,1000) g",
		"CREATE TABLE c09_wide (id INT PRIMARY KEY, payload TEXT)",
		"INSERT INTO c09_wide SELECT result, repeat('w',60000) FROM generate_series(1,240) g",
		"CREATE TABLE c09_near_text (id INT PRIMARY KEY, payload TEXT)",
		"INSERT INTO c09_near_text SELECT result, repeat('t',60000) FROM generate_series(1,100) g",
		"CREATE TABLE c09_near_json (id INT PRIMARY KEY, payload JSON)",
		"INSERT INTO c09_near_json SELECT result, json_object('payload',repeat('j',60000)) FROM generate_series(1,100) g",
		"CREATE TABLE c09_near_binary (id INT PRIMARY KEY, payload VARBINARY(60000))",
		"INSERT INTO c09_near_binary SELECT result, CAST(repeat('b',60000) AS BINARY) FROM generate_series(1,100) g",
		"CREATE TABLE c09_dml (id BIGINT PRIMARY KEY AUTO_INCREMENT, value INT)",
	}
	for _, sql := range setup {
		if _, err := session.Execute(ctx, sql); err != nil {
			t.Fatalf("setup %q: %v", sql, err)
		}
	}

	over8SQL := "SELECT " + strings.Repeat("repeat('x',60000),", 149) + "repeat('x',60000)"
	scenarios := []c09Scenario{
		{Name: "select_1", SQL: "SELECT 1", RowsExpected: 1, ColumnsExpected: 1, Repeats: c09BaselineRepeats, Warmup: 1},
		{Name: "single_row_multi_column", SQL: "SELECT 42,1.25,'text',NULL", RowsExpected: 1, ColumnsExpected: 4, Repeats: c09BaselineRepeats, Warmup: 1},
		{Name: "mixed_types_and_metadata", SQL: "SELECT * FROM c09_mixed ORDER BY id", RowsExpected: 3, ColumnsExpected: 13, Repeats: c09BaselineRepeats, Warmup: 1},
		{Name: "narrow_1000_rows", SQL: "SELECT id,payload FROM c09_narrow ORDER BY id", RowsExpected: 1000, ColumnsExpected: 2, Repeats: c09BaselineRepeats, Warmup: 1},
		{Name: "wide_240_rows", SQL: "SELECT id,payload FROM c09_wide ORDER BY id", RowsExpected: 240, ColumnsExpected: 2, Repeats: c09BaselineRepeats, Warmup: 1},
		{Name: "near_8m_text", SQL: "SELECT id,payload FROM c09_near_text ORDER BY id", RowsExpected: 100, ColumnsExpected: 2, Repeats: c09BaselineRepeats, Warmup: 1},
		{Name: "near_8m_json", SQL: "SELECT id,payload FROM c09_near_json ORDER BY id", RowsExpected: 100, ColumnsExpected: 2, Repeats: c09BaselineRepeats, Warmup: 1},
		{Name: "near_8m_binary", SQL: "SELECT id,payload FROM c09_near_binary ORDER BY id", RowsExpected: 100, ColumnsExpected: 2, Repeats: c09BaselineRepeats, Warmup: 1},
		{Name: "one_row_over_8m", SQL: over8SQL, RowsExpected: 0, ColumnsExpected: 0, Repeats: c09BaselineRepeats, Warmup: 0, ExpectedError: true},
		{Name: "successful_set_state", SQL: "SET SESSION wait_timeout=3", RowsExpected: 0, ColumnsExpected: 0, Repeats: c09BaselineRepeats, Warmup: 1},
		{Name: "dml_insert_metadata", SQL: "INSERT INTO c09_dml(value) VALUES (9)", RowsExpected: 0, ColumnsExpected: 0, Repeats: c09BaselineRepeats, Warmup: 1},
		{Name: "prepared_success", SQL: "SELECT ?,?", RowsExpected: 1, ColumnsExpected: 2, Repeats: c09BaselineRepeats, Warmup: 1},
		{Name: "prepared_error", SQL: "SELECT FROM", RowsExpected: 0, ColumnsExpected: 0, Repeats: c09BaselineRepeats, Warmup: 0, ExpectedError: true},
		{Name: "execution_error", SQL: "SELECT * FROM c09_missing", RowsExpected: 0, ColumnsExpected: 0, Repeats: c09BaselineRepeats, Warmup: 0, ExpectedError: true},
	}
	for i := range scenarios {
		scenario := &scenarios[i]
		var run func(int) (Reply, error)
		switch scenario.Name {
		case "prepared_success":
			run = func(int) (Reply, error) {
				r, e := session.ExecutePrepared(ctx, scenario.SQL, 7, "prepared")
				if e == nil {
					e = c09CheckReply(scenario.Name, r)
				}
				return r, e
			}
		case "prepared_error":
			run = func(int) (Reply, error) { return session.Prepare(ctx, scenario.SQL) }
		default:
			run = func(int) (Reply, error) {
				r, e := session.Execute(ctx, scenario.SQL)
				if e == nil {
					e = c09CheckReply(scenario.Name, r)
				}
				return r, e
			}
		}
		*scenario = c09RunScenario(*scenario, run)
		if scenario.Status == "failed" {
			t.Fatalf("scenario %s failed: %s", scenario.Name, scenario.Failure)
		}
		if scenario.Name == "dml_insert_metadata" {
			readback, readErr := session.Execute(ctx, "SELECT COUNT(*) FROM c09_dml")
			if readErr != nil || len(readback.Rows) != 1 || len(readback.Columns) != 1 || string(readback.Rows[0][0].Value) != `6` {
				t.Fatalf("DML readback failed: reply=%v err=%v", readback, readErr)
			}
		}
	}

	// These scenarios deliberately keep a real pending cursor and verify its lifecycle.
	special := make([]map[string]any, 0, 3)
	for _, name := range []string{"slow_consumer", "cancel_and_reuse", "disconnect_and_reuse"} {
		record := map[string]any{"name": name, "repeats": c09BaselineRepeats, "query": "SELECT id,payload FROM c09_wide ORDER BY id"}
		var durations []int64
		var samples []map[string]any
		for range c09BaselineRepeats {
			started := time.Now()
			target, openErr := engine.NewSession()
			if openErr != nil {
				t.Fatalf("special %s new session: %v", name, openErr)
			}
			var probe Reply
			reset := c09InstrumentedCall(map[string]any{"op": "reset_cancel", "handle": target.handle}, nil)
			if reset.Error != nil {
				_ = target.Close()
				t.Fatalf("special %s reset: %v", name, reset.Error)
			}
			probeResult := c09InstrumentedCall(map[string]any{"op": "execute", "handle": target.handle, "sql": "SELECT id,payload FROM c09_wide ORDER BY id"}, &probe)
			openErr = probeResult.Error
			if openErr != nil {
				_ = target.Close()
				t.Fatalf("special %s execute: %v", name, openErr)
			}
			if probe.Cursor == 0 {
				_ = target.Close()
				t.Fatalf("special %s did not produce pending cursor", name)
			}
			var final Reply
			frames := 1
			var runErr error
			switch name {
			case "slow_consumer":
				final, frames, runErr = c09DrainFrames(ctx, target, probe, 10*time.Millisecond)
			case "cancel_and_reuse":
				cancelled, cancel := context.WithCancel(ctx)
				cancel()
				_, frames, runErr = c09DrainFrames(cancelled, target, probe, 0)
				if !errors.Is(runErr, context.Canceled) {
					_ = target.Close()
					t.Fatalf("special cancel error: %v", runErr)
				}
				if reset := c09InstrumentedCall(map[string]any{"op": "reset_cancel", "handle": target.handle}, nil); reset.Error != nil {
					_ = target.Close()
					t.Fatalf("special cancel pending cleanup: %v", reset.Error)
				}
				cleared := c09InstrumentedCall(map[string]any{"op": "fetch", "handle": target.handle}, &Reply{})
				if cleared.Error == nil || !strings.Contains(cleared.Error.Error(), "no result continuation") {
					_ = target.Close()
					t.Fatalf("special cancel pending cursor was not cleared: %v", cleared.Error)
				}
				final, runErr = target.Execute(ctx, "SELECT 1")
				if runErr != nil || len(final.Rows) != 1 || len(final.Columns) != 1 || string(final.Rows[0][0].Value) != `1` {
					_ = target.Close()
					t.Fatalf("special cancel reuse: reply=%v err=%v", final, runErr)
				}
			case "disconnect_and_reuse":
				if closeErr := target.Close(); closeErr != nil {
					t.Fatalf("special disconnect close: %v", closeErr)
				}
				target, openErr = engine.NewSession()
				if openErr != nil {
					t.Fatalf("special disconnect new session: %v", openErr)
				}
				final, runErr = target.Execute(ctx, "SELECT 1")
				if runErr != nil || len(final.Rows) != 1 || len(final.Columns) != 1 || string(final.Rows[0][0].Value) != `1` {
					_ = target.Close()
					t.Fatalf("special disconnect reuse: reply=%v err=%v", final, runErr)
				}
			}
			if closeErr := target.Close(); closeErr != nil {
				t.Fatalf("special %s final close: %v", name, closeErr)
			}
			if name == "slow_consumer" && (runErr != nil || len(final.Rows) != 240 || len(final.Columns) != 2 || frames < 2) {
				t.Fatalf("special slow result rows=%d cols=%d frames=%d err=%v", len(final.Rows), len(final.Columns), frames, runErr)
			}
			durations = append(durations, time.Since(started).Nanoseconds())
			samples = append(samples, map[string]any{"duration_ns": durations[len(durations)-1], "frames": frames, "rows": len(final.Rows), "columns": len(final.Columns), "result_hash": c09HashReply(final), "error": nil})
		}
		record["samples"] = samples
		record["p50_ns"] = c09Percentile(durations, 50)
		record["p95_ns"] = c09Percentile(durations, 95)
		record["p99_ns"] = c09Percentile(durations, 99)
		record["errors"] = nil
		special = append(special, record)
	}

	report := c09BaselineReport{
		Protocol:             "JSON native call, ABI 15.3, MAX_RESPONSE 8 MiB",
		Repeats:              c09BaselineRepeats,
		Warmup:               1,
		GoVersion:            runtime.Version(),
		NativeBoundary:       "This runner measures only end-to-end public Go Session APIs. It does not expose independent request, native, copy, decode, or append timings.",
		KernelTimingBoundary: "Independent stage costs, request/response bytes, and frame counters are not measured by the public API runner in this round.",
		Scenarios:            scenarios,
		SpecialScenarios:     special,
	}
	out := os.Getenv("MORS_C09_BASELINE_OUT")
	if out == "" {
		out = "target/c09-binary-batch-baseline-fix/go-baseline.json"
	}
	data, err := json.MarshalIndent(report, "", "  ")
	if err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(out, append(data, '\n'), 0o644); err != nil {
		t.Fatal(err)
	}
	t.Logf("wrote %s", out)
}
