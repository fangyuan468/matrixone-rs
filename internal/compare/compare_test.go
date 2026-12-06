package compare

import (
	"context"
	"database/sql"
	"database/sql/driver"
	"encoding/json"
	"fmt"
	"io"
	"os"
	"path/filepath"
	"testing"
	"time"
)

func TestSplitSQLPreservesQuotesAndComments(t *testing.T) {
	statements, err := SplitSQL("SELECT ';', 'it''s', \"a;b\"; -- tail;\nSELECT `x;y` /* ; */;")
	if err != nil {
		t.Fatal(err)
	}
	if len(statements) != 2 || statements[0] != "SELECT ';', 'it''s', \"a;b\"" || statements[1] != "-- tail;\nSELECT `x;y` /* ; */" {
		t.Fatalf("unexpected statements: %#v", statements)
	}
	for _, invalid := range []string{"SELECT 'open", "SELECT 1 /* open"} {
		if _, err := SplitSQL(invalid); err == nil {
			t.Fatalf("accepted incomplete SQL %q", invalid)
		}
	}
	if !ReturnsRows("/* owner */ SELECT 1") || ReturnsRows("UPDATE t SET v = 1") {
		t.Fatal("row-returning classification ignored comments or update")
	}
}

func TestLoadPlanIsRepeatableAndDetectsInputChanges(t *testing.T) {
	root := t.TempDir()
	workloadPath := writeWorkloadFixture(t, root)
	first, err := LoadPlan(workloadPath, root)
	if err != nil {
		t.Fatal(err)
	}
	second, err := LoadPlan(workloadPath, root)
	if err != nil {
		t.Fatal(err)
	}
	if first.Digest != second.Digest || len(first.Inputs) != 14 || len(first.Capabilities) != 20 {
		t.Fatalf("non-repeatable or incomplete plan: %s %d %d", first.Digest, len(first.Inputs), len(first.Capabilities))
	}
	if len(first.TPCHSetup) != 9 || len(first.TPCHCorrectness) != 5 || len(first.Performance) != 1 || first.Performance[0].Database != "tpch" {
		t.Fatalf("official inputs were not resolved into the expected plan: %#v", first)
	}
	q6 := filepath.Join(root, "test/distributed/cases", officialTPCHFiles[11])
	if err := os.WriteFile(q6, []byte("USE tpch; SELECT 99;"), 0o600); err != nil {
		t.Fatal(err)
	}
	changed, err := LoadPlan(workloadPath, root)
	if err != nil {
		t.Fatal(err)
	}
	if changed.Digest == first.Digest || changed.Inputs[len(changed.Inputs)-1].SHA256 == first.Inputs[len(first.Inputs)-1].SHA256 {
		t.Fatal("official input change did not change the input and workload digests")
	}
}

func TestWorkloadRejectsMultiStatementInlineQuery(t *testing.T) {
	root := t.TempDir()
	workload := minimalWorkload()
	workload.Performance[0].Source = ""
	workload.Performance[0].SQL = "SELECT 1; SELECT 2"
	encoded, _ := json.Marshal(workload)
	path := filepath.Join(root, "workload.json")
	if err := os.WriteFile(path, encoded, 0o600); err != nil {
		t.Fatal(err)
	}
	if _, err := LoadPlan(path, root); err == nil {
		t.Fatal("accepted a multi-statement inline query")
	}
}

func TestCompareResultsDistinguishesNullEmptyAndMetadata(t *testing.T) {
	base := StatementResult{Phase: "performance", Scope: "q", SQL: "SELECT v", StatementSHA256: TextSHA256("SELECT v"), Columns: []Column{{Name: "v", DatabaseType: "VARCHAR"}}}
	mo := base
	empty := ""
	mo.Rows = [][]*string{{nil, &empty}}
	mo.RowsSHA256 = RowsSHA256(mo.Rows)
	rust := base
	rust.Columns = append([]Column(nil), base.Columns...)
	null, emptyText := "null", ""
	rust.Rows = [][]*string{{&null, &emptyText}}
	rust.RowsSHA256 = RowsSHA256(rust.Rows)
	comparison, err := CompareResults(mo, rust)
	if err != nil {
		t.Fatal(err)
	}
	if comparison.Status != "row_mismatch" || comparison.PerformanceEligible || mo.RowsSHA256 == rust.RowsSHA256 {
		t.Fatalf("NULL/empty comparison was weakened: %#v", comparison)
	}
	rust.Rows = mo.Rows
	rust.Columns[0].Name = "other"
	comparison, err = CompareResults(mo, rust)
	if err != nil {
		t.Fatal(err)
	}
	if comparison.Status != "metadata_mismatch" || comparison.PerformanceEligible || !comparison.RowsMatch {
		t.Fatalf("column name mismatch was not preserved: %#v", comparison)
	}
	rust.Columns[0].Name = "v"
	rust.Columns[0].DatabaseType = "TEXT"
	comparison, err = CompareResults(mo, rust)
	if err != nil {
		t.Fatal(err)
	}
	if comparison.Status != "metadata_mismatch" || comparison.ColumnTypesMatch || !comparison.PerformanceEligible {
		t.Fatalf("column type difference was hidden or changed the documented performance gate: %#v", comparison)
	}
}

func TestCompareResultsAnnotatesS95ApproximateTableRowsWithoutHidingMismatch(t *testing.T) {
	sqlText := "SELECT current_account_id() AS account_id, mo_table_rows('s95_catalog', 'items') AS item_rows"
	zero := "0"
	two := "2"
	acct := "0"
	mo := StatementResult{
		Phase:           "capability",
		Scope:           "s95_identity_relation_stats",
		StatementIndex:  5,
		SQL:             sqlText,
		StatementSHA256: TextSHA256(sqlText),
		Columns:         []Column{{Name: "account_id", DatabaseType: "UINT"}, {Name: "item_rows", DatabaseType: "BIGINT"}},
		Rows:            [][]*string{{&acct, &zero}},
	}
	rust := mo
	rust.Rows = [][]*string{{&acct, &two}}
	comparison, err := CompareResults(mo, rust)
	if err != nil {
		t.Fatal(err)
	}
	if comparison.Status != "row_mismatch" || comparison.RowsMatch || comparison.KnownApproximation != "mo_async_approximate_table_rows" {
		t.Fatalf("unexpected s95 comparison annotation: %#v", comparison)
	}
}

func TestExecuteStatementReturnsElapsedDuration(t *testing.T) {
	db := sql.OpenDB(delayConnector{})
	defer db.Close()
	connection, err := db.Conn(context.Background())
	if err != nil {
		t.Fatal(err)
	}
	defer connection.Close()
	statement := Statement{Phase: "performance", Scope: "q", SQL: "SELECT 1", SHA256: TextSHA256("SELECT 1"), Queries: true}
	result := executeStatement(context.Background(), connection, "mo", statement)
	if result.Error != nil || result.DurationNS <= 0 {
		t.Fatalf("successful execution lost its elapsed duration: %#v", result)
	}
}

type delayConnector struct{}

func (delayConnector) Connect(context.Context) (driver.Conn, error) { return delayConnection{}, nil }
func (delayConnector) Driver() driver.Driver                        { return delayDriver{} }

type delayDriver struct{}

func (delayDriver) Open(string) (driver.Conn, error) { return delayConnection{}, nil }

type delayConnection struct{}

func (delayConnection) Prepare(string) (driver.Stmt, error) { return nil, fmt.Errorf("unsupported") }
func (delayConnection) Close() error                        { return nil }
func (delayConnection) Begin() (driver.Tx, error)           { return nil, fmt.Errorf("unsupported") }
func (delayConnection) QueryContext(context.Context, string, []driver.NamedValue) (driver.Rows, error) {
	time.Sleep(time.Millisecond)
	return &delayRows{}, nil
}

type delayRows struct{ returned bool }

func (*delayRows) Columns() []string { return []string{"v"} }
func (*delayRows) Close() error      { return nil }
func (rows *delayRows) Next(destination []driver.Value) error {
	if rows.returned {
		return io.EOF
	}
	rows.returned = true
	destination[0] = []byte("1")
	return nil
}

func TestParseResourceSnapshot(t *testing.T) {
	snapshot, err := parseResourceSnapshot("mo", []byte(`cpu_stat
usage_usec 1234
user_usec 1000
system_usec 234
memory_current
4096
memory_peak
8192
pids_current
7
io_stat
8:0 rbytes=100 wbytes=40 rios=1
259:0 rbytes=20 wbytes=5
`))
	if err != nil {
		t.Fatal(err)
	}
	if snapshot.CPUUsageUsec != 1234 || snapshot.CPUUserUsec != 1000 || snapshot.CPUSystemUsec != 234 ||
		snapshot.MemoryCurrent != 4096 || snapshot.MemoryPeak != 8192 || snapshot.PIDsCurrent != 7 ||
		snapshot.IOReadBytes != 120 || snapshot.IOWriteBytes != 45 || !snapshot.MemoryPeakSinceStart {
		t.Fatalf("incorrect resource snapshot: %#v", snapshot)
	}
}

func TestValidateReportRawSchemaAndParentage(t *testing.T) {
	plan, report := validReport()
	if err := ValidateReport(report, plan); err != nil {
		t.Fatal(err)
	}
	encoded, err := json.Marshal(report.PerformanceMeasurements[0])
	if err != nil {
		t.Fatal(err)
	}
	var schema map[string]any
	if err := json.Unmarshal(encoded, &schema); err != nil {
		t.Fatal(err)
	}
	for _, field := range []string{"batch_id", "worker", "operation", "duration_ns", "row_count", "rows_sha256", "error"} {
		if _, ok := schema[field]; !ok {
			t.Errorf("raw measurement schema lacks %s: %s", field, encoded)
		}
	}
	duplicate := report
	duplicate.PerformanceMeasurements = append([]Measurement(nil), report.PerformanceMeasurements...)
	duplicate.PerformanceMeasurements[1] = duplicate.PerformanceMeasurements[0]
	if err := ValidateReport(duplicate, plan); err == nil {
		t.Fatal("duplicate worker/operation measurement passed validation")
	}
	orphan := report
	orphan.PerformanceMeasurements = append(append([]Measurement(nil), report.PerformanceMeasurements...), report.PerformanceMeasurements[0])
	if err := ValidateReport(orphan, plan); err == nil {
		t.Fatal("orphan measurement passed validation")
	}
	inconsistent := report
	inconsistent.Inputs = append([]Input(nil), report.Inputs...)
	inconsistent.Inputs[0].SHA256 = "changed"
	if err := ValidateReport(inconsistent, plan); err == nil {
		t.Fatal("changed input identity passed validation")
	}
	inconsistent = report
	inconsistent.FullMatrixflowProductPassed = true
	if err := ValidateReport(inconsistent, plan); err == nil {
		t.Fatal("full-product acceptance assertion passed stage-103 validation")
	}
	inconsistent = report
	inconsistent.PerformanceMeasurements = append([]Measurement(nil), report.PerformanceMeasurements...)
	inconsistent.PerformanceMeasurements[0].DurationNS = 0
	if err := ValidateReport(inconsistent, plan); err == nil {
		t.Fatal("zero-duration raw measurement passed validation")
	}
	inconsistent = report
	inconsistent.PerformanceSummaries = append([]Summary(nil), report.PerformanceSummaries...)
	inconsistent.PerformanceSummaries[0].MeanContainerCPUs++
	if err := ValidateReport(inconsistent, plan); err == nil {
		t.Fatal("stale performance summary passed validation")
	}
}

func TestNativePasswordAuthenticationIsExplicit(t *testing.T) {
	t.Setenv("COMPARE_TEST_PASSWORD", "synthetic")
	target := TargetConfig{Target: Target{Name: "mo", Address: "127.0.0.1:16021", User: "root", Container: "test"}, PasswordEnv: "COMPARE_TEST_PASSWORD"}
	client := ClientConfiguration{Driver: "github.com/go-sql-driver/mysql", Location: "UTC", Isolation: "READ-COMMITTED", Timezone: "+00:00"}
	if _, err := openTarget(target, client, []int{1}); err == nil {
		t.Fatal("accepted a client with native-password authentication implicitly disabled")
	}
	client.AllowNativePasswords = true
	runner, err := openTarget(target, client, []int{1})
	if err != nil {
		t.Fatal(err)
	}
	if err := runner.db.Close(); err != nil {
		t.Fatal(err)
	}
	plan, report := validReport()
	report.Client.AllowNativePasswords = false
	if err := ValidateReport(report, plan); err == nil {
		t.Fatal("report hid disabled native-password authentication")
	}
}

func TestValidateReportRecordsSkippedQuery(t *testing.T) {
	plan, report := validReport()
	report.PerformanceBatches = nil
	report.WarmupMeasurements = nil
	report.PerformanceMeasurements = nil
	report.PerformanceSummaries = nil
	report.PerformanceSkips = []PerformanceSkip{{QueryID: "perf", Status: "row_mismatch", Reason: "different values"}}
	for index := range report.Comparisons {
		if report.Comparisons[index].Phase == "performance" {
			report.Comparisons[index].PerformanceEligible = false
			report.Comparisons[index].Status = "row_mismatch"
			report.Comparisons[index].RowsMatch = false
		}
	}
	if err := ValidateReport(report, plan); err != nil {
		t.Fatalf("an explicit skip was not preserved as a valid outcome: %v", err)
	}
}

func TestValidateReportRejectsInconsistentThroughput(t *testing.T) {
	plan, report := validReport()
	report.PerformanceBatches[0].ThroughputPerSecond = 0
	if err := ValidateReport(report, plan); err == nil {
		t.Fatal("accepted throughput that differs from successful operations divided by wall time")
	}
}

func TestSummarizeUsesSuccessfulRawLatenciesAndResourceDeltas(t *testing.T) {
	observed := time.Now().UTC()
	batch := PerformanceBatch{ID: "b", QueryID: "q", Target: "mo", Concurrency: 1,
		WallDurationNS: 2_000_000_000, ThroughputPerSecond: 2, Successes: 4, CorrectnessEligible: true,
		ResourcesBefore: ResourceSnapshot{ObservedAt: observed, CPUUsageUsec: 100},
		ResourcesAfter:  ResourceSnapshot{ObservedAt: observed.Add(4 * time.Second), CPUUsageUsec: 1_000_100}}
	measurements := []Measurement{
		{BatchID: "b", QueryID: "q", Target: "mo", Concurrency: 1, DurationNS: 40},
		{BatchID: "b", QueryID: "q", Target: "mo", Concurrency: 1, DurationNS: 10},
		{BatchID: "b", QueryID: "q", Target: "mo", Concurrency: 1, DurationNS: 30},
		{BatchID: "b", QueryID: "q", Target: "mo", Concurrency: 1, DurationNS: 20},
		{BatchID: "b", QueryID: "q", Target: "mo", Concurrency: 1, DurationNS: 99, Error: &SQLError{Message: "excluded"}},
	}
	summaries := Summarize([]PerformanceBatch{batch}, measurements)
	if len(summaries) != 1 || summaries[0].Operations != 5 || summaries[0].MinLatencyNS != 10 ||
		summaries[0].MedianLatencyNS != 30 || summaries[0].P95LatencyNS != 40 || summaries[0].MeanContainerCPUs != 0.25 {
		t.Fatalf("unexpected summary: %#v", summaries)
	}
}

func minimalWorkload() Workload {
	workload := Workload{SchemaVersion: 1, Name: "test", ExtraInputs: []string{"fixture.bin"}}
	for stage := 82; stage <= 101; stage++ {
		workload.Capabilities = append(workload.Capabilities, Scenario{Stage: stage, ID: fmt.Sprintf("stage_%d", stage), Database: fmt.Sprintf("d%d", stage), Statements: []string{"SELECT 1"}})
	}
	workload.PerformanceSetup = Scenario{ID: "setup", Database: "perf", Statements: []string{"SELECT 1"}}
	workload.DatasetQueries = []Query{{ID: "dataset", Database: "perf", SQL: "SELECT 1"}}
	workload.Performance = []Query{{ID: "perf", Database: "tpch", Source: officialTPCHFiles[10]}}
	return workload
}

func writeWorkloadFixture(t *testing.T, root string) string {
	t.Helper()
	for _, relative := range officialTPCHFiles {
		path := filepath.Join(root, "test/distributed/cases", relative)
		if err := os.MkdirAll(filepath.Dir(path), 0o755); err != nil {
			t.Fatal(err)
		}
		content := "SELECT 1;"
		if relative == officialTPCHFiles[10] || relative == officialTPCHFiles[11] {
			content = "USE tpch; SELECT 1;"
		}
		if err := os.WriteFile(path, []byte(content), 0o600); err != nil {
			t.Fatal(err)
		}
	}
	if err := os.WriteFile(filepath.Join(root, "fixture.bin"), []byte{0, 1, 2}, 0o600); err != nil {
		t.Fatal(err)
	}
	encoded, _ := json.Marshal(minimalWorkload())
	path := filepath.Join(root, "workload.json")
	if err := os.WriteFile(path, encoded, 0o600); err != nil {
		t.Fatal(err)
	}
	return path
}

func validReport() (Plan, Report) {
	dataset := Statement{Phase: "dataset", Scope: "dataset", Database: "perf", SQL: "SELECT 1", SHA256: TextSHA256("SELECT 1"), Queries: true}
	performance := Statement{Phase: "performance", Scope: "perf", Database: "perf", SQL: "SELECT 2", SHA256: TextSHA256("SELECT 2"), Queries: true}
	plan := Plan{Digest: "digest", Inputs: []Input{{Path: "workload", SHA256: "input", Bytes: 3}}, Dataset: []Statement{dataset}, Performance: []Statement{performance}}
	report := Report{SchemaVersion: 1, Framework: "mo-rust-stage103", RunID: "run", CreatedAt: time.Now().UTC(),
		WorkloadSHA256: plan.Digest, Inputs: plan.Inputs,
		Client:     ClientConfiguration{Driver: "github.com/go-sql-driver/mysql", AllowNativePasswords: true, Isolation: "READ-COMMITTED", Timezone: "+00:00"},
		Parameters: RunParameters{Warmup: 1, Repeat: 1, OperationsPerWorker: 2, Concurrency: []int{1, 2}},
		DataScale:  map[string]uint64{"rows": 1}, IndexDefinitions: []string{"PRIMARY KEY(id)"}, Limitations: []string{"synthetic unit test"}}
	for _, target := range []string{"mo", "rust"} {
		report.Targets = append(report.Targets, Target{Name: target, ImageID: "image", Version: "v", CPULimit: "2", MemoryLimit: 1, Persistence: "test"})
		for _, statement := range []Statement{dataset, performance} {
			text := "1"
			if statement.Scope == "perf" {
				text = "2"
			}
			rows := [][]*string{{&text}}
			result := StatementResult{Target: target, Phase: statement.Phase, Scope: statement.Scope,
				SQL: statement.SQL, StatementSHA256: statement.SHA256, StartedAt: time.Now().UTC(), DurationNS: 10,
				Columns: []Column{{Name: "v", DatabaseType: "INT"}}, Rows: rows, RowsSHA256: RowsSHA256(rows)}
			if statement.Scope == "dataset" {
				report.Correctness = append(report.Correctness, result)
			} else {
				report.PerformancePreflight = append(report.PerformancePreflight, result)
			}
		}
		for _, concurrency := range []int{1, 2} {
			warmID := "warmup/perf/" + target + "/-1/" + string(rune('0'+concurrency))
			for operation := 0; operation < concurrency; operation++ {
				report.WarmupMeasurements = append(report.WarmupMeasurements, Measurement{BatchID: warmID, QueryID: "perf", Target: target,
					Repetition: -1, Concurrency: concurrency, Worker: operation, Operation: 0, StartedAt: time.Now().UTC(), DurationNS: 10, RowsSHA256: "warm"})
			}
			batchID := "performance/perf/" + target + "/0/" + string(rune('0'+concurrency))
			observed := time.Now().UTC()
			batch := PerformanceBatch{ID: batchID, QueryID: "perf", Target: target, Concurrency: concurrency,
				OperationsPerWorker: 2, WallDurationNS: 1_000_000_000, ThroughputPerSecond: float64(2 * concurrency),
				Successes: 2 * concurrency, RowsSHA256: "batch", CorrectnessEligible: true,
				ResourcesBefore: ResourceSnapshot{ObservedAt: observed, CPUUsageUsec: 1, MemoryPeak: 1},
				ResourcesAfter:  ResourceSnapshot{ObservedAt: observed.Add(time.Second), CPUUsageUsec: 2, MemoryPeak: 1}}
			report.PerformanceBatches = append(report.PerformanceBatches, batch)
			for worker := 0; worker < concurrency; worker++ {
				for operation := 0; operation < 2; operation++ {
					report.PerformanceMeasurements = append(report.PerformanceMeasurements, Measurement{BatchID: batchID, QueryID: "perf", Target: target,
						Concurrency: concurrency, Worker: worker, Operation: operation, StartedAt: time.Now().UTC(), DurationNS: 10, RowsSHA256: "value"})
				}
			}
		}
		for _, phase := range []string{"before", "after"} {
			report.Storage = append(report.Storage, StorageSnapshot{Target: target, Phase: phase})
		}
	}
	datasetComparison, _ := CompareResults(report.Correctness[0], report.Correctness[1])
	performanceComparison, _ := CompareResults(report.PerformancePreflight[0], report.PerformancePreflight[1])
	report.Comparisons = []Comparison{datasetComparison, performanceComparison}
	report.PerformanceSummaries = Summarize(report.PerformanceBatches, report.PerformanceMeasurements)
	return plan, report
}
