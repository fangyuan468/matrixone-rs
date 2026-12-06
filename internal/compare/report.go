package compare

import (
	"encoding/json"
	"errors"
	"fmt"
	"math"
	"reflect"
	"sort"
	"strings"
	"time"
)

type Report struct {
	SchemaVersion               int                 `json:"schema_version"`
	Framework                   string              `json:"framework"`
	RunID                       string              `json:"run_id"`
	CreatedAt                   time.Time           `json:"created_at"`
	WorkloadSHA256              string              `json:"workload_sha256"`
	Inputs                      []Input             `json:"inputs"`
	Client                      ClientConfiguration `json:"client"`
	Targets                     []Target            `json:"targets"`
	Parameters                  RunParameters       `json:"parameters"`
	DataScale                   map[string]uint64   `json:"data_scale_rows"`
	IndexDefinitions            []string            `json:"index_definitions"`
	Limitations                 []string            `json:"limitations"`
	Correctness                 []StatementResult   `json:"correctness"`
	Comparisons                 []Comparison        `json:"comparisons"`
	PerformancePreflight        []StatementResult   `json:"performance_preflight"`
	PerformanceSkips            []PerformanceSkip   `json:"performance_skips"`
	PerformanceBatches          []PerformanceBatch  `json:"performance_batches"`
	WarmupMeasurements          []Measurement       `json:"warmup_measurements"`
	PerformanceMeasurements     []Measurement       `json:"performance_measurements"`
	PerformanceSummaries        []Summary           `json:"performance_summaries"`
	Storage                     []StorageSnapshot   `json:"storage"`
	DevelopmentReplacementDone  bool                `json:"user_development_replacement_line_complete"`
	FullMatrixflowProductPassed bool                `json:"full_matrixflow_product_accepted"`
}

type ClientConfiguration struct {
	Driver               string `json:"driver"`
	AllowNativePasswords bool   `json:"allow_native_passwords"`
	ParseTime            bool   `json:"parse_time"`
	Location             string `json:"location"`
	Charset              string `json:"charset"`
	TimeoutMS            int64  `json:"timeout_ms"`
	ReadTimeoutMS        int64  `json:"read_timeout_ms"`
	WriteTimeoutMS       int64  `json:"write_timeout_ms"`
	MaxAllowedPacket     int    `json:"max_allowed_packet"`
	Isolation            string `json:"transaction_isolation"`
	Timezone             string `json:"timezone"`
}

type Target struct {
	Name            string `json:"name"`
	Container       string `json:"container"`
	DataPath        string `json:"data_path"`
	Address         string `json:"address"`
	User            string `json:"user"`
	Image           string `json:"image"`
	ImageID         string `json:"image_id"`
	Version         string `json:"version"`
	CPULimit        string `json:"cpu_limit"`
	MemoryLimit     int64  `json:"memory_limit_bytes"`
	MemorySwapLimit int64  `json:"memory_swap_limit_bytes"`
	Persistence     string `json:"persistence"`
}

type RunParameters struct {
	Warmup              int   `json:"warmup"`
	Repeat              int   `json:"repeat"`
	OperationsPerWorker int   `json:"operations_per_worker"`
	Concurrency         []int `json:"concurrency"`
}

type Column struct {
	Name         string `json:"name"`
	DatabaseType string `json:"database_type"`
}

type SQLError struct {
	Kind    string `json:"kind"`
	Number  uint16 `json:"number,omitempty"`
	State   string `json:"sql_state,omitempty"`
	Message string `json:"message"`
}

type StatementResult struct {
	Target          string      `json:"target"`
	Phase           string      `json:"phase"`
	Scope           string      `json:"scope"`
	StatementIndex  int         `json:"statement_index"`
	StatementSHA256 string      `json:"statement_sha256"`
	SQL             string      `json:"sql"`
	StartedAt       time.Time   `json:"started_at"`
	DurationNS      int64       `json:"duration_ns"`
	Columns         []Column    `json:"columns"`
	Rows            [][]*string `json:"rows"`
	AffectedRows    *int64      `json:"affected_rows"`
	LastInsertID    *int64      `json:"last_insert_id"`
	Error           *SQLError   `json:"error"`
	RowsSHA256      string      `json:"rows_sha256"`
}

type Comparison struct {
	Phase               string `json:"phase"`
	Scope               string `json:"scope"`
	StatementIndex      int    `json:"statement_index"`
	StatementSHA256     string `json:"statement_sha256"`
	Status              string `json:"status"`
	RowsMatch           bool   `json:"rows_match"`
	ColumnNamesMatch    bool   `json:"column_names_match"`
	ColumnTypesMatch    bool   `json:"column_types_match"`
	AffectedRowsMatch   bool   `json:"affected_rows_match"`
	PerformanceEligible bool   `json:"performance_eligible"`
	KnownApproximation  string `json:"known_approximation,omitempty"`
}

type PerformanceSkip struct {
	QueryID string `json:"query_id"`
	Status  string `json:"status"`
	Reason  string `json:"reason"`
}

type PerformanceBatch struct {
	ID                  string           `json:"id"`
	QueryID             string           `json:"query_id"`
	Target              string           `json:"target"`
	Repetition          int              `json:"repetition"`
	Concurrency         int              `json:"concurrency"`
	OperationsPerWorker int              `json:"operations_per_worker"`
	StartedAt           time.Time        `json:"started_at"`
	WallDurationNS      int64            `json:"wall_duration_ns"`
	ThroughputPerSecond float64          `json:"throughput_operations_per_second"`
	Successes           int              `json:"successes"`
	Errors              int              `json:"errors"`
	RowsSHA256          string           `json:"rows_sha256"`
	CorrectnessEligible bool             `json:"correctness_eligible"`
	ResourcesBefore     ResourceSnapshot `json:"resources_before"`
	ResourcesAfter      ResourceSnapshot `json:"resources_after"`
}

type Measurement struct {
	BatchID     string    `json:"batch_id"`
	QueryID     string    `json:"query_id"`
	Target      string    `json:"target"`
	Repetition  int       `json:"repetition"`
	Concurrency int       `json:"concurrency"`
	Worker      int       `json:"worker"`
	Operation   int       `json:"operation"`
	StartedAt   time.Time `json:"started_at"`
	DurationNS  int64     `json:"duration_ns"`
	RowCount    int       `json:"row_count"`
	RowsSHA256  string    `json:"rows_sha256"`
	Error       *SQLError `json:"error"`
}

type Summary struct {
	QueryID                   string  `json:"query_id"`
	Target                    string  `json:"target"`
	Concurrency               int     `json:"concurrency"`
	Batches                   int     `json:"batches"`
	Operations                int     `json:"operations"`
	Errors                    int     `json:"errors"`
	MinLatencyNS              int64   `json:"min_latency_ns"`
	MedianLatencyNS           int64   `json:"median_latency_ns"`
	P95LatencyNS              int64   `json:"p95_latency_ns"`
	MaxLatencyNS              int64   `json:"max_latency_ns"`
	MedianThroughputPerSecond float64 `json:"median_throughput_operations_per_second"`
	MeanContainerCPUs         float64 `json:"mean_container_cpus"`
	MaxMemoryCurrentBytes     uint64  `json:"max_memory_current_bytes"`
	MaxMemoryPeakBytes        uint64  `json:"max_memory_peak_bytes"`
	CorrectnessEligible       bool    `json:"correctness_eligible"`
}

type ResourceSnapshot struct {
	ObservedAt           time.Time `json:"observed_at"`
	CPUUsageUsec         uint64    `json:"cpu_usage_usec"`
	CPUUserUsec          uint64    `json:"cpu_user_usec"`
	CPUSystemUsec        uint64    `json:"cpu_system_usec"`
	MemoryCurrent        uint64    `json:"memory_current_bytes"`
	MemoryPeak           uint64    `json:"memory_peak_bytes"`
	PIDsCurrent          uint64    `json:"pids_current"`
	IOReadBytes          uint64    `json:"io_read_bytes"`
	IOWriteBytes         uint64    `json:"io_write_bytes"`
	MemoryPeakSinceStart bool      `json:"memory_peak_since_container_start"`
}

type StorageSnapshot struct {
	Target        string    `json:"target"`
	Phase         string    `json:"phase"`
	ObservedAt    time.Time `json:"observed_at"`
	ApparentBytes uint64    `json:"apparent_bytes"`
	AllocatedKiB  uint64    `json:"allocated_kib"`
}

func CompareResults(mo, rust StatementResult) (Comparison, error) {
	comparison := Comparison{
		Phase: mo.Phase, Scope: mo.Scope, StatementIndex: mo.StatementIndex,
		StatementSHA256: mo.StatementSHA256,
	}
	if mo.Phase != rust.Phase || mo.Scope != rust.Scope || mo.StatementIndex != rust.StatementIndex || mo.StatementSHA256 != rust.StatementSHA256 || mo.SQL != rust.SQL {
		return Comparison{}, errors.New("cannot compare different statements")
	}
	comparison.RowsMatch = reflect.DeepEqual(mo.Rows, rust.Rows)
	comparison.ColumnNamesMatch = reflect.DeepEqual(columnNames(mo.Columns), columnNames(rust.Columns))
	comparison.ColumnTypesMatch = reflect.DeepEqual(mo.Columns, rust.Columns)
	comparison.AffectedRowsMatch = reflect.DeepEqual(mo.AffectedRows, rust.AffectedRows)
	switch {
	case mo.Error == nil && rust.Error == nil && comparison.RowsMatch && comparison.ColumnNamesMatch && comparison.ColumnTypesMatch && comparison.AffectedRowsMatch:
		comparison.Status = "match"
	case mo.Error == nil && rust.Error == nil && !comparison.RowsMatch:
		comparison.Status = "row_mismatch"
	case mo.Error == nil && rust.Error == nil:
		comparison.Status = "metadata_mismatch"
	case mo.Error != nil && rust.Error == nil:
		comparison.Status = "mo_error"
	case mo.Error == nil && rust.Error != nil:
		comparison.Status = "rust_error"
	case mo.Error.Number == rust.Error.Number && mo.Error.Message == rust.Error.Message:
		comparison.Status = "same_error"
	default:
		comparison.Status = "different_errors"
	}
	comparison.PerformanceEligible = mo.Error == nil && rust.Error == nil && comparison.RowsMatch && comparison.ColumnNamesMatch
	comparison.KnownApproximation = classifyKnownApproximation(mo, rust, comparison)
	return comparison, nil
}

// classifyKnownApproximation annotates documented semantic differences where Rust
// returns exact state while upstream MO returns an asynchronous approximation,
// without hiding the raw mismatch status.
func classifyKnownApproximation(mo, rust StatementResult, comparison Comparison) string {
	if mo.Phase != "capability" || mo.Scope != "s95_identity_relation_stats" || comparison.Status != "row_mismatch" {
		return ""
	}
	if !strings.Contains(mo.SQL, "mo_table_rows('s95_catalog', 'items')") || len(mo.Rows) != 1 || len(rust.Rows) != 1 {
		return ""
	}
	if len(mo.Rows[0]) != 2 || len(rust.Rows[0]) != 2 || mo.Rows[0][0] == nil || rust.Rows[0][0] == nil || mo.Rows[0][1] == nil || rust.Rows[0][1] == nil {
		return ""
	}
	if *mo.Rows[0][0] == *rust.Rows[0][0] && *mo.Rows[0][1] == "0" && *rust.Rows[0][1] == "2" {
		return "mo_async_approximate_table_rows"
	}
	return ""
}

func columnNames(columns []Column) []string {
	result := make([]string, len(columns))
	for index, column := range columns {
		result[index] = column.Name
	}
	return result
}

func Summarize(batches []PerformanceBatch, measurements []Measurement) []Summary {
	type key struct {
		query, target string
		concurrency   int
	}
	keys := map[key]bool{}
	for _, batch := range batches {
		keys[key{batch.QueryID, batch.Target, batch.Concurrency}] = true
	}
	ordered := make([]key, 0, len(keys))
	for item := range keys {
		ordered = append(ordered, item)
	}
	sort.Slice(ordered, func(i, j int) bool {
		if ordered[i].query != ordered[j].query {
			return ordered[i].query < ordered[j].query
		}
		if ordered[i].target != ordered[j].target {
			return ordered[i].target < ordered[j].target
		}
		return ordered[i].concurrency < ordered[j].concurrency
	})
	var summaries []Summary
	for _, item := range ordered {
		summary := Summary{QueryID: item.query, Target: item.target, Concurrency: item.concurrency, CorrectnessEligible: true}
		var latencies []int64
		var throughputs []float64
		var totalCPU, totalSampleWindow float64
		for _, batch := range batches {
			if batch.QueryID != item.query || batch.Target != item.target || batch.Concurrency != item.concurrency {
				continue
			}
			summary.Batches++
			summary.Errors += batch.Errors
			summary.CorrectnessEligible = summary.CorrectnessEligible && batch.CorrectnessEligible
			if batch.WallDurationNS > 0 {
				throughputs = append(throughputs, batch.ThroughputPerSecond)
			}
			// The CPU delta covers the observation window, including sampler overhead.
			sampleWindow := batch.ResourcesAfter.ObservedAt.Sub(batch.ResourcesBefore.ObservedAt)
			if sampleWindow > 0 {
				cpuDelta := batch.ResourcesAfter.CPUUsageUsec - batch.ResourcesBefore.CPUUsageUsec
				totalCPU += float64(cpuDelta) / 1_000_000
				totalSampleWindow += sampleWindow.Seconds()
			}
			summary.MaxMemoryCurrentBytes = max(summary.MaxMemoryCurrentBytes, batch.ResourcesBefore.MemoryCurrent, batch.ResourcesAfter.MemoryCurrent)
			summary.MaxMemoryPeakBytes = max(summary.MaxMemoryPeakBytes, batch.ResourcesBefore.MemoryPeak, batch.ResourcesAfter.MemoryPeak)
		}
		for _, measurement := range measurements {
			if measurement.QueryID == item.query && measurement.Target == item.target && measurement.Concurrency == item.concurrency {
				summary.Operations++
				if measurement.Error == nil {
					latencies = append(latencies, measurement.DurationNS)
				}
			}
		}
		if totalSampleWindow > 0 {
			summary.MeanContainerCPUs = totalCPU / totalSampleWindow
		}
		sort.Slice(latencies, func(i, j int) bool { return latencies[i] < latencies[j] })
		sort.Float64s(throughputs)
		if len(latencies) > 0 {
			summary.MinLatencyNS = latencies[0]
			summary.MedianLatencyNS = percentile(latencies, 0.50)
			summary.P95LatencyNS = percentile(latencies, 0.95)
			summary.MaxLatencyNS = latencies[len(latencies)-1]
		}
		if len(throughputs) > 0 {
			summary.MedianThroughputPerSecond = percentileFloat(throughputs, 0.50)
		}
		summaries = append(summaries, summary)
	}
	return summaries
}

func percentile(sorted []int64, fraction float64) int64 {
	index := int(float64(len(sorted)-1)*fraction + 0.5)
	return sorted[index]
}

func percentileFloat(sorted []float64, fraction float64) float64 {
	index := int(float64(len(sorted)-1)*fraction + 0.5)
	return sorted[index]
}

func ValidateReport(report Report, plan Plan) error {
	if report.SchemaVersion != ReportSchemaVersion || report.Framework != "mo-rust-stage103" || report.RunID == "" {
		return errors.New("invalid report identity or schema version")
	}
	if report.WorkloadSHA256 != plan.Digest || !reflect.DeepEqual(report.Inputs, plan.Inputs) || len(report.Targets) != 2 {
		return errors.New("report does not match the input workload or two targets")
	}
	if report.Parameters.Warmup < 0 || report.Parameters.Repeat < 1 || report.Parameters.OperationsPerWorker < 1 || len(report.Parameters.Concurrency) == 0 {
		return errors.New("invalid run parameters")
	}
	if len(report.DataScale) == 0 || len(report.IndexDefinitions) == 0 || len(report.Limitations) == 0 {
		return errors.New("data scale, indexes and measurement limitations are required")
	}
	concurrencies := map[int]bool{}
	for _, concurrency := range report.Parameters.Concurrency {
		if concurrency < 1 || concurrencies[concurrency] {
			return errors.New("concurrency must be positive and unique")
		}
		concurrencies[concurrency] = true
	}
	targets := map[string]bool{}
	for _, target := range report.Targets {
		if (target.Name != "mo" && target.Name != "rust") || targets[target.Name] || target.ImageID == "" ||
			target.Version == "" || target.CPULimit == "" || target.MemoryLimit <= 0 || target.Persistence == "" {
			return errors.New("target identities, versions, resources and persistence must be complete and unique")
		}
		targets[target.Name] = true
	}
	if len(targets) != 2 || report.Client.Driver != "github.com/go-sql-driver/mysql" || !report.Client.AllowNativePasswords ||
		report.Client.Isolation != "READ-COMMITTED" || report.Client.Timezone != "+00:00" {
		return errors.New("report requires mo/rust and identical explicit client semantics including native-password authentication")
	}
	expected := append(append([]Statement{}, plan.TPCHSetup...), plan.TPCHCorrectness...)
	for _, scenario := range plan.Capabilities {
		expected = append(expected, scenario...)
	}
	expected = append(expected, plan.PerformanceSetup...)
	expected = append(expected, plan.Dataset...)
	if err := validateStatementResults(report.Correctness, expected, "correctness"); err != nil {
		return err
	}
	if err := validateStatementResults(report.PerformancePreflight, plan.Performance, "performance"); err != nil {
		return err
	}
	eligible := map[string]bool{}
	comparisons := map[string]bool{}
	for _, comparison := range report.Comparisons {
		key := resultKey(comparison.Phase, comparison.Scope, comparison.StatementIndex)
		if comparisons[key] {
			return fmt.Errorf("duplicate comparison %s", key)
		}
		comparisons[key] = true
		if comparison.Phase == "performance" && comparison.StatementIndex == 0 {
			eligible[comparison.Scope] = comparison.PerformanceEligible
		}
	}
	if len(comparisons) != len(expected)+len(plan.Performance) || len(eligible) != len(plan.Performance) {
		return errors.New("comparison count or performance eligibility is incomplete")
	}
	skips := map[string]bool{}
	for _, skip := range report.PerformanceSkips {
		if skips[skip.QueryID] || eligible[skip.QueryID] || skip.Reason == "" {
			return fmt.Errorf("invalid performance skip %s", skip.QueryID)
		}
		skips[skip.QueryID] = true
	}
	for _, statement := range plan.Performance {
		if eligible[statement.Scope] == skips[statement.Scope] {
			return fmt.Errorf("performance query %s must be measured or explicitly skipped", statement.Scope)
		}
	}
	batches := map[string]PerformanceBatch{}
	expectedBatches := 0
	for _, statement := range plan.Performance {
		if eligible[statement.Scope] {
			expectedBatches += 2 * report.Parameters.Repeat * len(concurrencies)
		}
	}
	if len(report.PerformanceBatches) != expectedBatches {
		return fmt.Errorf("performance batch count %d differs from eligible workload %d", len(report.PerformanceBatches), expectedBatches)
	}
	for _, batch := range report.PerformanceBatches {
		expectedThroughput := float64(batch.Successes) * float64(time.Second) / float64(batch.WallDurationNS)
		if batch.ID == "" || batches[batch.ID].ID != "" || !eligible[batch.QueryID] || !targets[batch.Target] ||
			!concurrencies[batch.Concurrency] || batch.Repetition < 0 || batch.Repetition >= report.Parameters.Repeat ||
			batch.WallDurationNS <= 0 || batch.OperationsPerWorker != report.Parameters.OperationsPerWorker ||
			batch.Successes+batch.Errors != batch.Concurrency*batch.OperationsPerWorker || batch.RowsSHA256 == "" ||
			batch.ResourcesAfter.CPUUsageUsec < batch.ResourcesBefore.CPUUsageUsec ||
			!batch.ResourcesAfter.ObservedAt.After(batch.ResourcesBefore.ObservedAt) ||
			batch.ResourcesAfter.MemoryPeak < batch.ResourcesBefore.MemoryPeak || math.IsNaN(batch.ThroughputPerSecond) || math.IsInf(batch.ThroughputPerSecond, 0) ||
			math.Abs(batch.ThroughputPerSecond-expectedThroughput) > 1e-9*math.Max(1, math.Abs(expectedThroughput)) {
			return fmt.Errorf("invalid or duplicate performance batch %s", batch.ID)
		}
		batches[batch.ID] = batch
	}
	if err := validateMeasurements(report.PerformanceMeasurements, batches, report.Parameters.OperationsPerWorker, false); err != nil {
		return err
	}
	warmup := map[string]PerformanceBatch{}
	for _, statement := range plan.Performance {
		if !eligible[statement.Scope] {
			continue
		}
		for target := range targets {
			for concurrency := range concurrencies {
				id := fmt.Sprintf("warmup/%s/%s/-1/%d", statement.Scope, target, concurrency)
				warmup[id] = PerformanceBatch{ID: id, QueryID: statement.Scope, Target: target, Repetition: -1, Concurrency: concurrency}
			}
		}
	}
	if report.Parameters.Warmup == 0 {
		warmup = map[string]PerformanceBatch{}
	}
	if err := validateMeasurements(report.WarmupMeasurements, warmup, report.Parameters.Warmup, true); err != nil {
		return err
	}
	if len(report.PerformanceSummaries) != expectedBatches/report.Parameters.Repeat || len(report.Storage) != 4 {
		return errors.New("performance summary or before/after storage snapshots are incomplete")
	}
	if !reflect.DeepEqual(report.PerformanceSummaries, Summarize(report.PerformanceBatches, report.PerformanceMeasurements)) {
		return errors.New("performance summaries do not match the raw batches and measurements")
	}
	if report.DevelopmentReplacementDone || report.FullMatrixflowProductPassed {
		return errors.New("stage-103 report cannot assert full replacement acceptance")
	}
	encoded, err := json.Marshal(report)
	if err != nil || len(encoded) == 0 {
		return errors.New("report is not JSON serializable")
	}
	return nil
}

func validateStatementResults(results []StatementResult, statements []Statement, phase string) error {
	if len(results) != 2*len(statements) {
		return fmt.Errorf("%s result count %d does not match two targets and %d statements", phase, len(results), len(statements))
	}
	expected := map[string]Statement{}
	for _, statement := range statements {
		expected[resultKey(statement.Phase, statement.Scope, statement.Index)] = statement
	}
	seen := map[string]bool{}
	for _, result := range results {
		key := resultKey(result.Phase, result.Scope, result.StatementIndex)
		statement, ok := expected[key]
		identity := result.Target + "/" + key
		if !ok || seen[identity] || (result.Target != "mo" && result.Target != "rust") || result.DurationNS <= 0 ||
			result.StatementSHA256 != statement.SHA256 || result.SQL != statement.SQL || result.StatementSHA256 != TextSHA256(result.SQL) ||
			result.StartedAt.IsZero() || (result.Error == nil && statement.Queries && result.RowsSHA256 == "") {
			return fmt.Errorf("invalid or duplicate %s raw result %s", phase, identity)
		}
		seen[identity] = true
	}
	return nil
}

func validateMeasurements(measurements []Measurement, batches map[string]PerformanceBatch, operations int, warmup bool) error {
	expected := 0
	for _, batch := range batches {
		expected += batch.Concurrency * operations
	}
	if len(measurements) != expected {
		return fmt.Errorf("measurement count %d differs from batch capacity %d (warmup=%t)", len(measurements), expected, warmup)
	}
	seen := map[string]bool{}
	counts := map[string]int{}
	for _, measurement := range measurements {
		batch, ok := batches[measurement.BatchID]
		key := fmt.Sprintf("%s/%d/%d", measurement.BatchID, measurement.Worker, measurement.Operation)
		if !ok || seen[key] || measurement.DurationNS <= 0 || measurement.StartedAt.IsZero() ||
			(measurement.RowsSHA256 == "" && measurement.Error == nil) || measurement.QueryID != batch.QueryID ||
			measurement.Target != batch.Target || measurement.Concurrency != batch.Concurrency || measurement.Repetition != batch.Repetition ||
			measurement.Worker < 0 || measurement.Worker >= batch.Concurrency || measurement.Operation < 0 || measurement.Operation >= operations {
			return fmt.Errorf("invalid, orphan or duplicate measurement %s", key)
		}
		seen[key] = true
		counts[measurement.BatchID]++
	}
	for id, batch := range batches {
		if counts[id] != batch.Concurrency*operations {
			return fmt.Errorf("batch %s does not have one measurement per worker operation", id)
		}
	}
	return nil
}

func resultKey(phase, scope string, index int) string {
	return fmt.Sprintf("%s/%s/%d", phase, scope, index)
}
