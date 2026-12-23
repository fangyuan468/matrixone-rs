//go:build c09baseline

package kernel

import (
	"context"
	"encoding/binary"
	"encoding/json"
	"fmt"
	"os"
	"reflect"
	"runtime"
	"sort"
	"testing"
	"time"
)

const (
	c09TypedJSONWarmup  = 2
	c09TypedJSONRepeats = 10
)

type c09TypedJSONMetric struct {
	DurationNS  int64  `json:"duration_ns"`
	AllocBytes  uint64 `json:"alloc_bytes"`
	Allocations uint64 `json:"allocations"`
	GCCycles    uint32 `json:"gc_cycles"`
	GCPauseNS   uint64 `json:"gc_pause_ns"`
}

type c09TypedJSONPathReport struct {
	Samples     []c09TypedJSONMetric `json:"samples"`
	Percentiles map[string]int64     `json:"percentiles_ns"`
	ResultHash  string               `json:"result_hash"`
	Rows        int                  `json:"rows"`
	Columns     int                  `json:"columns"`
	CellBytes   int64                `json:"cell_value_bytes"`
	Status      string               `json:"status"`
	Failure     string               `json:"failure,omitempty"`
}

type c09TypedJSONWireReport struct {
	FrameCount   int    `json:"frame_count"`
	BatchCount   int    `json:"batch_count"`
	StatusSeq    uint64 `json:"status_sequence"`
	EndSeq       uint64 `json:"end_sequence"`
	TotalBytes   int    `json:"total_bytes"`
	FrameLengths []int  `json:"frame_lengths"`
}

type c09TypedJSONScenarioReport struct {
	Name            string                  `json:"name"`
	SQL             string                  `json:"sql"`
	RowsExpected    int                     `json:"rows_expected"`
	ColumnsExpected int                     `json:"columns_expected"`
	Warmup          int                     `json:"warmup"`
	Repeats         int                     `json:"repeats"`
	Order           []string                `json:"execution_order"`
	JSON            c09TypedJSONPathReport  `json:"json"`
	Typed           c09TypedJSONPathReport  `json:"typed"`
	HashEqual       bool                    `json:"hash_equal"`
	WireJSON        *c09TypedJSONWireReport `json:"wire_json,omitempty"`
	WireTyped       *c09TypedJSONWireReport `json:"wire_typed,omitempty"`
}

type c09TypedJSONReport struct {
	Protocol            string                       `json:"protocol"`
	GoVersion           string                       `json:"go_version"`
	Warmup              int                          `json:"warmup"`
	Repeats             int                          `json:"repeats"`
	ExecutionOrder      string                       `json:"execution_order_policy"`
	NativeBoundary      string                       `json:"native_boundary"`
	KernelBoundary      string                       `json:"kernel_timing_boundary"`
	PercentileNote      string                       `json:"percentile_note"`
	EnvironmentWarnings []string                     `json:"environment_warnings"`
	Scenarios           []c09TypedJSONScenarioReport `json:"scenarios"`
}

type c09TypedJSONScenario struct {
	Name            string
	SQL             string
	RowsExpected    int
	ColumnsExpected int
}

func c09TypedJSONPercentile(values []int64, percentile int) int64 {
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

func c09TypedJSONCellBytes(reply Reply) int64 {
	var total int64
	for _, row := range reply.Rows {
		for _, cell := range row {
			total += int64(len(cell.Value))
		}
	}
	return total
}

func c09TypedJSONMeasure(run func() (Reply, error)) (c09TypedJSONMetric, Reply, error) {
	var before, after runtime.MemStats
	runtime.ReadMemStats(&before)
	started := time.Now()
	reply, err := run()
	duration := time.Since(started).Nanoseconds()
	runtime.ReadMemStats(&after)
	return c09TypedJSONMetric{
		DurationNS: duration, AllocBytes: after.TotalAlloc - before.TotalAlloc,
		Allocations: after.Mallocs - before.Mallocs, GCCycles: after.NumGC - before.NumGC,
		GCPauseNS: after.PauseTotalNs - before.PauseTotalNs,
	}, reply, err
}

func c09TypedJSONPath(values []c09TypedJSONMetric, reply Reply) c09TypedJSONPathReport {
	durations := make([]int64, 0, len(values))
	for _, value := range values {
		durations = append(durations, value.DurationNS)
	}
	return c09TypedJSONPathReport{
		Samples: values,
		Percentiles: map[string]int64{
			"p50": c09TypedJSONPercentile(durations, 50),
			"p95": c09TypedJSONPercentile(durations, 95),
			"p99": c09TypedJSONPercentile(durations, 99),
		},
		ResultHash: c09HashReply(reply), Rows: len(reply.Rows),
		Columns: len(reply.Columns), CellBytes: c09TypedJSONCellBytes(reply), Status: "passed",
	}
}

func c09TypedJSONReplyEqual(jsonReply, typedReply Reply) error {
	if !reflect.DeepEqual(jsonReply.Columns, typedReply.Columns) {
		return fmt.Errorf("column definitions differ JSON=%v typed=%v", jsonReply.Columns, typedReply.Columns)
	}
	if !reflect.DeepEqual(jsonReply.Rows, typedReply.Rows) {
		return fmt.Errorf("rows differ in order, NULL positions, cell types, or values")
	}
	if !reflect.DeepEqual(jsonReply, typedReply) {
		return fmt.Errorf("reply metadata differs JSON=%+v typed=%+v", jsonReply, typedReply)
	}
	if c09HashReply(jsonReply) != c09HashReply(typedReply) {
		return fmt.Errorf("full Reply hash differs JSON=%s typed=%s", c09HashReply(jsonReply), c09HashReply(typedReply))
	}
	return nil
}

func c09TypedJSONFrame(data []byte) (byte, uint64, error) {
	typ, _, err := typedHeaderMinimal(data)
	if err != nil {
		return 0, 0, err
	}
	return typ, binary.LittleEndian.Uint64(data[41:49]), nil
}

func c09TypedJSONProbe(ctx context.Context, session *Session, sql string, typed bool) (c09TypedJSONWireReport, error) {
	request := map[string]any{"op": "execute", "handle": session.handle, "sql": sql,
		"params": []Cell{}, "prepare": false, "prepared_execution": false}
	if typed {
		request["result_format"] = "typed_batch"
	}
	var report c09TypedJSONWireReport
	for {
		data, err := nativeBytes(request)
		if err != nil {
			return report, err
		}
		report.FrameCount++
		report.TotalBytes += len(data)
		report.FrameLengths = append(report.FrameLengths, len(data))
		if typed {
			typ, seq, err := c09TypedJSONFrame(data)
			if err != nil {
				return report, err
			}
			switch typ {
			case 2:
				report.BatchCount++
			case 3:
				report.StatusSeq = seq
			case 5:
				report.EndSeq = seq
				return report, nil
			}
			request = map[string]any{"op": "fetch", "handle": session.handle}
			continue
		}
		var envelope struct {
			Value json.RawMessage `json:"value"`
			Error *Error          `json:"error"`
		}
		if err := json.Unmarshal(data, &envelope); err != nil {
			return report, err
		}
		if envelope.Error != nil {
			return report, envelope.Error
		}
		var reply Reply
		if err := json.Unmarshal(envelope.Value, &reply); err != nil {
			return report, err
		}
		if reply.Cursor == 0 {
			return report, nil
		}
		request = map[string]any{"op": "fetch", "handle": session.handle}

		select {
		case <-ctx.Done():
			return report, ctx.Err()
		default:
		}
	}
}

func c09TypedJSONSetup(t *testing.T, session *Session) {
	t.Helper()
	setup := []string{
		"CREATE TABLE c09_narrow (id INT PRIMARY KEY, payload VARCHAR(32))",
		"INSERT INTO c09_narrow SELECT result, repeat('n',32) FROM generate_series(1,1000) g",
		"CREATE TABLE c09_wide (id INT PRIMARY KEY, payload VARCHAR(60000))",
		"INSERT INTO c09_wide SELECT result, repeat('w',60000) FROM generate_series(1,60) g",
		"CREATE TABLE c09_multiframe (id INT PRIMARY KEY, payload_a VARCHAR(50000), payload_b VARCHAR(50000))",
		"INSERT INTO c09_multiframe SELECT result, repeat('a',50000), repeat('b',50000) FROM generate_series(1,140) g",
		"CREATE TABLE c09_near_text (id INT PRIMARY KEY, payload VARCHAR(60000))",
		"INSERT INTO c09_near_text SELECT result, repeat('t',60000) FROM generate_series(1,65) g",
		"CREATE TABLE c09_near_json (id INT PRIMARY KEY, payload JSON)",
		"INSERT INTO c09_near_json SELECT result, json_object('payload',repeat('j',60000)) FROM generate_series(1,65) g",
		"CREATE TABLE c09_typed_nulls (id INT PRIMARY KEY, v INT)",
		"INSERT INTO c09_typed_nulls VALUES (1,NULL),(2,7),(3,NULL),(4,9),(5,NULL)",
	}
	for _, sql := range setup {
		if _, err := session.Execute(context.Background(), sql); err != nil {
			t.Fatalf("setup %q: %v", sql, err)
		}
	}
}

func TestC09TypedJSONPerformanceGate(t *testing.T) {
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
	c09TypedJSONSetup(t, session)
	ctx := context.Background()
	scenarios := []c09TypedJSONScenario{
		{Name: "select_1", SQL: "SELECT 1", RowsExpected: 1, ColumnsExpected: 1},
		{Name: "integer_null_narrow", SQL: "SELECT v FROM c09_typed_nulls ORDER BY id", RowsExpected: 5, ColumnsExpected: 1},
		{Name: "narrow_1000_rows", SQL: "SELECT id,payload FROM c09_narrow ORDER BY id", RowsExpected: 1000, ColumnsExpected: 2},
		{Name: "wide_single_column_limit", SQL: "SELECT id,payload FROM c09_wide ORDER BY id", RowsExpected: 60, ColumnsExpected: 2},
		{Name: "multiframe_two_text_columns", SQL: "SELECT id,payload_a,payload_b FROM c09_multiframe ORDER BY id", RowsExpected: 140, ColumnsExpected: 3},
		{Name: "near_4m_text", SQL: "SELECT id,payload FROM c09_near_text ORDER BY id", RowsExpected: 65, ColumnsExpected: 2},
		{Name: "near_4m_json", SQL: "SELECT id,payload FROM c09_near_json ORDER BY id", RowsExpected: 65, ColumnsExpected: 2},
	}
	report := c09TypedJSONReport{
		Protocol:  "C-09.1b-2 public Session.Execute versus Session.ExecuteTyped",
		GoVersion: runtime.Version(), Warmup: c09TypedJSONWarmup, Repeats: c09TypedJSONRepeats,
		ExecutionOrder:      "warmup twice, then alternate JSON first and typed first on each formal repetition",
		NativeBoundary:      "End-to-end Go public API, including Rust execution, C bridge, response transfer and Go decode",
		KernelBoundary:      "No independent Rust stage timer is present. Rust execution cost is not isolated",
		PercentileNote:      "p95 and p99 use 10 formal samples and are therefore close to the maximum sample. They are directional only",
		EnvironmentWarnings: []string{"column maintenance stopped: column exceeds budget"},
	}
	for index, scenario := range scenarios {
		var jsonSamples, typedSamples []c09TypedJSONMetric
		var jsonReply, typedReply Reply
		for i := 0; i < c09TypedJSONWarmup; i++ {
			if _, err := session.Execute(ctx, scenario.SQL); err != nil {
				t.Fatalf("%s JSON warmup %d: %v", scenario.Name, i, err)
			}
			if _, err := session.ExecuteTyped(ctx, scenario.SQL); err != nil {
				t.Fatalf("%s typed warmup %d: %v", scenario.Name, i, err)
			}
		}
		result := c09TypedJSONScenarioReport{Name: scenario.Name, SQL: scenario.SQL,
			RowsExpected: scenario.RowsExpected, ColumnsExpected: scenario.ColumnsExpected,
			Warmup: c09TypedJSONWarmup, Repeats: c09TypedJSONRepeats}
		for i := 0; i < c09TypedJSONRepeats; i++ {
			jsonFirst := (i+index)%2 == 0
			if jsonFirst {
				result.Order = append(result.Order, "JSON", "typed")
				metric, reply, runErr := c09TypedJSONMeasure(func() (Reply, error) { return session.Execute(ctx, scenario.SQL) })
				if runErr != nil {
					t.Fatalf("%s JSON repeat %d: %v", scenario.Name, i, runErr)
				}
				jsonSamples, jsonReply = append(jsonSamples, metric), reply
				metric, reply, runErr = c09TypedJSONMeasure(func() (Reply, error) { return session.ExecuteTyped(ctx, scenario.SQL) })
				if runErr != nil {
					t.Fatalf("%s typed repeat %d: %v", scenario.Name, i, runErr)
				}
				typedSamples, typedReply = append(typedSamples, metric), reply
			} else {
				result.Order = append(result.Order, "typed", "JSON")
				metric, reply, runErr := c09TypedJSONMeasure(func() (Reply, error) { return session.ExecuteTyped(ctx, scenario.SQL) })
				if runErr != nil {
					t.Fatalf("%s typed repeat %d: %v", scenario.Name, i, runErr)
				}
				typedSamples, typedReply = append(typedSamples, metric), reply
				metric, reply, runErr = c09TypedJSONMeasure(func() (Reply, error) { return session.Execute(ctx, scenario.SQL) })
				if runErr != nil {
					t.Fatalf("%s JSON repeat %d: %v", scenario.Name, i, runErr)
				}
				jsonSamples, jsonReply = append(jsonSamples, metric), reply
			}
			if jsonReply.Rows == nil || typedReply.Rows == nil || len(jsonReply.Rows) != scenario.RowsExpected || len(typedReply.Rows) != scenario.RowsExpected || len(jsonReply.Columns) != scenario.ColumnsExpected || len(typedReply.Columns) != scenario.ColumnsExpected {
				t.Fatalf("%s shape mismatch JSON=%dx%d typed=%dx%d", scenario.Name, len(jsonReply.Rows), len(jsonReply.Columns), len(typedReply.Rows), len(typedReply.Columns))
			}
			if err := c09TypedJSONReplyEqual(jsonReply, typedReply); err != nil {
				t.Fatalf("%s repeat %d parity failure: %v", scenario.Name, i, err)
			}
		}
		result.JSON = c09TypedJSONPath(jsonSamples, jsonReply)
		result.Typed = c09TypedJSONPath(typedSamples, typedReply)
		result.HashEqual = result.JSON.ResultHash == result.Typed.ResultHash
		if !result.HashEqual {
			t.Fatalf("%s final hash mismatch", scenario.Name)
		}
		probeJSON, err := engine.NewSession()
		if err != nil {
			t.Fatal(err)
		}
		result.WireJSON, err = func() (*c09TypedJSONWireReport, error) {
			defer probeJSON.Close()
			value, e := c09TypedJSONProbe(ctx, probeJSON, scenario.SQL, false)
			return &value, e
		}()
		if err != nil {
			t.Fatalf("%s JSON wire probe: %v", scenario.Name, err)
		}
		probeTyped, err := engine.NewSession()
		if err != nil {
			t.Fatal(err)
		}
		result.WireTyped, err = func() (*c09TypedJSONWireReport, error) {
			defer probeTyped.Close()
			value, e := c09TypedJSONProbe(ctx, probeTyped, scenario.SQL, true)
			return &value, e
		}()
		if err != nil {
			t.Fatalf("%s typed wire probe: %v", scenario.Name, err)
		}
		report.Scenarios = append(report.Scenarios, result)
		t.Logf("%s JSON p50=%dns p95=%dns p99=%dns alloc=%dB/%d typed p50=%dns p95=%dns p99=%dns alloc=%dB/%d hash=%s", scenario.Name, result.JSON.Percentiles["p50"], result.JSON.Percentiles["p95"], result.JSON.Percentiles["p99"], result.JSON.Samples[0].AllocBytes, result.JSON.Samples[0].Allocations, result.Typed.Percentiles["p50"], result.Typed.Percentiles["p95"], result.Typed.Percentiles["p99"], result.Typed.Samples[0].AllocBytes, result.Typed.Samples[0].Allocations, result.JSON.ResultHash)
	}
	out := os.Getenv("MORS_C09_TYPED_JSON_OUT")
	if out == "" {
		out = "target/c09-1b-2-typed-json-evidence-reconcile/typed-json-report.json"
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
