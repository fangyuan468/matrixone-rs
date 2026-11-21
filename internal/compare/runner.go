package compare

import (
	"context"
	"crypto/sha256"
	"database/sql"
	"encoding/hex"
	"encoding/json"
	"errors"
	"fmt"
	"os"
	"os/exec"
	"sort"
	"strconv"
	"strings"
	"sync"
	"time"

	mysql "github.com/go-sql-driver/mysql"
)

type TargetConfig struct {
	Target
	PasswordEnv string `json:"password_env"`
}

type Config struct {
	RunID            string              `json:"run_id"`
	Client           ClientConfiguration `json:"client"`
	Targets          []TargetConfig      `json:"targets"`
	Parameters       RunParameters       `json:"parameters"`
	DataScale        map[string]uint64   `json:"data_scale_rows"`
	IndexDefinitions []string            `json:"index_definitions"`
	Limitations      []string            `json:"limitations"`
}

type targetRunner struct {
	config TargetConfig
	db     *sql.DB
	client ClientConfiguration
}

func WaitReady(ctx context.Context, config Config) error {
	if len(config.Targets) != 2 {
		return errors.New("exactly two targets are required")
	}
	for _, target := range config.Targets {
		runner, err := openTarget(target, config.Client, config.Parameters.Concurrency)
		if err != nil {
			return err
		}
		if err := runner.waitReady(ctx); err != nil {
			_ = runner.db.Close()
			return err
		}
		if err := runner.db.Close(); err != nil {
			return fmt.Errorf("close ready target %s: %w", target.Name, err)
		}
	}
	return nil
}

func Run(ctx context.Context, plan Plan, config Config) (Report, error) {
	report := Report{
		SchemaVersion: ReportSchemaVersion, Framework: "mo-rust-stage103",
		RunID: config.RunID, CreatedAt: time.Now().UTC(), WorkloadSHA256: plan.Digest,
		Inputs: plan.Inputs, Client: config.Client, Parameters: config.Parameters,
		DataScale: config.DataScale, IndexDefinitions: config.IndexDefinitions,
		Limitations: config.Limitations,
	}
	if len(config.Targets) != 2 {
		return Report{}, errors.New("exactly two targets are required")
	}
	runners := make([]*targetRunner, 0, len(config.Targets))
	for _, target := range config.Targets {
		runner, err := openTarget(target, config.Client, config.Parameters.Concurrency)
		if err != nil {
			return Report{}, err
		}
		runners = append(runners, runner)
		defer runner.db.Close()
		report.Targets = append(report.Targets, target.Target)
		if err := runner.waitReady(ctx); err != nil {
			return Report{}, err
		}
		storage, err := sampleStorage(target.Target, "before")
		if err != nil {
			return Report{}, err
		}
		report.Storage = append(report.Storage, storage)
	}

	correctness := make(map[string][]StatementResult)
	for _, runner := range runners {
		results, err := runner.runCorrectness(ctx, plan)
		if err != nil {
			return Report{}, err
		}
		correctness[runner.config.Name] = results
		report.Correctness = append(report.Correctness, results...)
	}
	moResults, rustResults := correctness["mo"], correctness["rust"]
	if len(moResults) == 0 || len(moResults) != len(rustResults) {
		return Report{}, errors.New("correctness results do not contain identical mo/rust sequences")
	}
	for index := range moResults {
		comparison, err := CompareResults(moResults[index], rustResults[index])
		if err != nil {
			return Report{}, fmt.Errorf("pair correctness result %d: %w", index, err)
		}
		report.Comparisons = append(report.Comparisons, comparison)
	}

	preflight := make(map[string]StatementResult)
	eligible := make(map[string]bool)
	for index, statement := range plan.Performance {
		order := runners
		if index%2 == 1 {
			order = []*targetRunner{runners[1], runners[0]}
		}
		pair := make(map[string]StatementResult, 2)
		for _, runner := range order {
			result, err := runner.executeOne(ctx, statement)
			if err != nil {
				return Report{}, err
			}
			preflight[preflightKey(statement.Scope, runner.config.Name)] = result
			pair[runner.config.Name] = result
			report.PerformancePreflight = append(report.PerformancePreflight, result)
		}
		comparison, err := CompareResults(pair["mo"], pair["rust"])
		if err != nil {
			return Report{}, err
		}
		report.Comparisons = append(report.Comparisons, comparison)
		eligible[statement.Scope] = comparison.PerformanceEligible
		if !comparison.PerformanceEligible {
			report.PerformanceSkips = append(report.PerformanceSkips, PerformanceSkip{
				QueryID: statement.Scope, Status: comparison.Status,
				Reason: "both targets must succeed with identical row values and column names",
			})
		}
	}

	warmupEligible := map[string]bool{}
	for _, statement := range plan.Performance {
		if !eligible[statement.Scope] {
			continue
		}
		for _, concurrency := range config.Parameters.Concurrency {
			for _, runner := range runners {
				warmupKey := fmt.Sprintf("%s/%s/%d", statement.Scope, runner.config.Name, concurrency)
				warmupEligible[warmupKey] = true
				if config.Parameters.Warmup == 0 {
					continue
				}
				_, measurements, err := runner.runBatch(ctx, statement, concurrency,
					config.Parameters.Warmup, -1, true, ResourceSnapshot{}, ResourceSnapshot{})
				if err != nil {
					return Report{}, err
				}
				expected := preflight[preflightKey(statement.Scope, runner.config.Name)].RowsSHA256
				for _, measurement := range measurements {
					if measurement.Error != nil || measurement.RowsSHA256 != expected {
						warmupEligible[warmupKey] = false
					}
				}
				report.WarmupMeasurements = append(report.WarmupMeasurements, measurements...)
			}
		}
	}
	for repetition := 0; repetition < config.Parameters.Repeat; repetition++ {
		for concurrencyIndex, concurrency := range config.Parameters.Concurrency {
			for queryIndex, statement := range plan.Performance {
				if !eligible[statement.Scope] {
					continue
				}
				order := runners
				if (repetition+concurrencyIndex+queryIndex)%2 == 1 {
					order = []*targetRunner{runners[1], runners[0]}
				}
				for _, runner := range order {
					before, err := sampleResources(runner.config.Target)
					if err != nil {
						return Report{}, err
					}
					// Sampling is outside the measured wall interval on both targets.
					batch, measurements, err := runner.runBatch(ctx, statement, concurrency,
						config.Parameters.OperationsPerWorker, repetition, false, before, ResourceSnapshot{})
					if err != nil {
						return Report{}, err
					}
					after, err := sampleResources(runner.config.Target)
					if err != nil {
						return Report{}, err
					}
					batch.ResourcesAfter = after
					warmupKey := fmt.Sprintf("%s/%s/%d", statement.Scope, runner.config.Name, concurrency)
					batch.CorrectnessEligible = batch.CorrectnessEligible && warmupEligible[warmupKey]
					expected := preflight[preflightKey(statement.Scope, runner.config.Name)].RowsSHA256
					for _, measurement := range measurements {
						if measurement.Error != nil || measurement.RowsSHA256 != expected {
							batch.CorrectnessEligible = false
						}
					}
					report.PerformanceBatches = append(report.PerformanceBatches, batch)
					report.PerformanceMeasurements = append(report.PerformanceMeasurements, measurements...)
				}
			}
		}
	}
	for _, runner := range runners {
		storage, err := sampleStorage(runner.config.Target, "after")
		if err != nil {
			return Report{}, err
		}
		report.Storage = append(report.Storage, storage)
	}
	report.PerformanceSummaries = Summarize(report.PerformanceBatches, report.PerformanceMeasurements)
	if err := ValidateReport(report, plan); err != nil {
		return Report{}, err
	}
	return report, nil
}

func openTarget(config TargetConfig, client ClientConfiguration, concurrency []int) (*targetRunner, error) {
	if config.Name != "mo" && config.Name != "rust" {
		return nil, fmt.Errorf("target name must be mo or rust: %q", config.Name)
	}
	if config.PasswordEnv == "" || config.Address == "" || config.User == "" || config.Container == "" {
		return nil, fmt.Errorf("target %s requires address, user, container and password_env", config.Name)
	}
	password, ok := os.LookupEnv(config.PasswordEnv)
	if !ok || password == "" {
		return nil, fmt.Errorf("target %s password environment variable is missing", config.Name)
	}
	if client.Driver != "github.com/go-sql-driver/mysql" || !client.AllowNativePasswords || client.Location != "UTC" ||
		client.Isolation != "READ-COMMITTED" || client.Timezone != "+00:00" {
		return nil, errors.New("client must use go-sql-driver/mysql with native passwords, UTC, READ-COMMITTED and +00:00")
	}
	driver := mysql.Config{
		User: config.User, Passwd: password, Net: "tcp", Addr: config.Address,
		AllowNativePasswords: client.AllowNativePasswords,
		ParseTime:            client.ParseTime, Loc: time.UTC, Timeout: time.Duration(client.TimeoutMS) * time.Millisecond,
		ReadTimeout:      time.Duration(client.ReadTimeoutMS) * time.Millisecond,
		WriteTimeout:     time.Duration(client.WriteTimeoutMS) * time.Millisecond,
		MaxAllowedPacket: client.MaxAllowedPacket,
		Params:           map[string]string{"charset": client.Charset, "time_zone": "'+00:00'"},
	}
	db, err := sql.Open("mysql", driver.FormatDSN())
	if err != nil {
		return nil, fmt.Errorf("open target %s: %w", config.Name, err)
	}
	maximum := 1
	for _, value := range concurrency {
		maximum = max(maximum, value)
	}
	db.SetMaxOpenConns(maximum)
	db.SetMaxIdleConns(maximum)
	return &targetRunner{config: config, db: db, client: client}, nil
}

func (runner *targetRunner) waitReady(ctx context.Context) error {
	deadline := time.Now().Add(120 * time.Second)
	var last error
	for {
		attempt, cancel := context.WithTimeout(ctx, 5*time.Second)
		connection, err := runner.db.Conn(attempt)
		if err == nil {
			err = runner.initialize(attempt, connection, "")
			_ = connection.Close()
		}
		cancel()
		if err == nil {
			return nil
		}
		last = err
		if time.Now().After(deadline) {
			return fmt.Errorf("target %s did not become ready: %w", runner.config.Name, last)
		}
		select {
		case <-ctx.Done():
			return ctx.Err()
		case <-time.After(500 * time.Millisecond):
		}
	}
}

func (runner *targetRunner) initialize(ctx context.Context, connection *sql.Conn, database string) error {
	for _, statement := range []string{
		"SET SESSION transaction_isolation='READ-COMMITTED'",
		"SET time_zone='+00:00'",
	} {
		if _, err := connection.ExecContext(ctx, statement); err != nil {
			return fmt.Errorf("initialize %s: %w", runner.config.Name, err)
		}
	}
	if database != "" {
		if !identifier.MatchString(database) {
			return fmt.Errorf("invalid database identifier %q", database)
		}
		if _, err := connection.ExecContext(ctx, "USE "+database); err != nil {
			return fmt.Errorf("select database on %s: %w", runner.config.Name, err)
		}
	}
	return nil
}

func (runner *targetRunner) runCorrectness(ctx context.Context, plan Plan) ([]StatementResult, error) {
	var result []StatementResult
	sequence := append(append([]Statement{}, plan.TPCHSetup...), plan.TPCHCorrectness...)
	results, err := runner.runSequence(ctx, sequence, "")
	if err != nil {
		return nil, err
	}
	result = append(result, results...)
	for _, scenario := range plan.Capabilities {
		results, err := runner.runSequence(ctx, scenario, "")
		if err != nil {
			return nil, err
		}
		result = append(result, results...)
	}
	results, err = runner.runSequence(ctx, plan.PerformanceSetup, "")
	if err != nil {
		return nil, err
	}
	result = append(result, results...)
	for _, statement := range plan.Dataset {
		item, err := runner.executeOne(ctx, statement)
		if err != nil {
			return nil, err
		}
		result = append(result, item)
	}
	return result, nil
}

func (runner *targetRunner) runSequence(ctx context.Context, statements []Statement, database string) ([]StatementResult, error) {
	connection, err := runner.db.Conn(ctx)
	if err != nil {
		return nil, fmt.Errorf("connect to %s: %w", runner.config.Name, err)
	}
	defer connection.Close()
	if err := runner.initialize(ctx, connection, database); err != nil {
		return nil, err
	}
	results := make([]StatementResult, 0, len(statements))
	for _, statement := range statements {
		results = append(results, executeStatement(ctx, connection, runner.config.Name, statement))
	}
	return results, nil
}

func (runner *targetRunner) executeOne(ctx context.Context, statement Statement) (StatementResult, error) {
	results, err := runner.runSequence(ctx, []Statement{statement}, statement.Database)
	if err != nil {
		return StatementResult{}, err
	}
	return results[0], nil
}

func executeStatement(ctx context.Context, connection *sql.Conn, target string, statement Statement) (result StatementResult) {
	result = StatementResult{
		Target: target, Phase: statement.Phase, Scope: statement.Scope,
		StatementIndex: statement.Index, StatementSHA256: statement.SHA256,
		SQL: statement.SQL, StartedAt: time.Now().UTC(),
	}
	started := time.Now()
	defer func() { result.DurationNS = time.Since(started).Nanoseconds() }()
	if statement.Queries {
		rows, err := connection.QueryContext(ctx, statement.SQL)
		if err != nil {
			result.Error = classifyError(err)
			return result
		}
		defer rows.Close()
		types, err := rows.ColumnTypes()
		if err != nil {
			result.Error = classifyError(err)
			return result
		}
		result.Columns = make([]Column, len(types))
		for index, item := range types {
			result.Columns[index] = Column{Name: item.Name(), DatabaseType: item.DatabaseTypeName()}
		}
		result.Rows = make([][]*string, 0)
		for rows.Next() {
			raw := make([]sql.RawBytes, len(types))
			destinations := make([]any, len(types))
			for index := range raw {
				destinations[index] = &raw[index]
			}
			if err := rows.Scan(destinations...); err != nil {
				result.Error = classifyError(err)
				return result
			}
			row := make([]*string, len(raw))
			for index, value := range raw {
				if value != nil {
					text := string(append([]byte(nil), value...))
					row[index] = &text
				}
			}
			result.Rows = append(result.Rows, row)
		}
		if err := rows.Err(); err != nil {
			result.Error = classifyError(err)
			return result
		}
		result.RowsSHA256 = RowsSHA256(result.Rows)
		return result
	}
	execution, err := connection.ExecContext(ctx, statement.SQL)
	if err != nil {
		result.Error = classifyError(err)
		return result
	}
	affected, err := execution.RowsAffected()
	if err == nil {
		result.AffectedRows = &affected
	}
	insertID, err := execution.LastInsertId()
	if err == nil {
		result.LastInsertID = &insertID
	}
	return result
}

func RowsSHA256(rows [][]*string) string {
	encoded, _ := json.Marshal(rows)
	digest := sha256.Sum256(encoded)
	return hex.EncodeToString(digest[:])
}

func classifyError(err error) *SQLError {
	var server *mysql.MySQLError
	if errors.As(err, &server) {
		return &SQLError{Kind: "mysql", Number: server.Number, State: string(server.SQLState[:]), Message: server.Message}
	}
	return &SQLError{Kind: "driver", Message: err.Error()}
}

func (runner *targetRunner) runBatch(ctx context.Context, statement Statement, concurrency, operations, repetition int, warmup bool, before, after ResourceSnapshot) (PerformanceBatch, []Measurement, error) {
	workers := make([]*sql.Conn, concurrency)
	for index := range workers {
		connection, err := runner.db.Conn(ctx)
		if err != nil {
			return PerformanceBatch{}, nil, err
		}
		workers[index] = connection
		if err := runner.initialize(ctx, connection, statement.Database); err != nil {
			for _, opened := range workers {
				if opened != nil {
					_ = opened.Close()
				}
			}
			return PerformanceBatch{}, nil, err
		}
	}
	defer func() {
		for _, connection := range workers {
			_ = connection.Close()
		}
	}()
	prefix := "performance"
	if warmup {
		prefix = "warmup"
	}
	batchID := fmt.Sprintf("%s/%s/%s/%d/%d", prefix, statement.Scope, runner.config.Name, repetition, concurrency)
	batch := PerformanceBatch{
		ID: batchID, QueryID: statement.Scope, Target: runner.config.Name,
		Repetition: repetition, Concurrency: concurrency, OperationsPerWorker: operations,
		ResourcesBefore: before, ResourcesAfter: after, CorrectnessEligible: true,
	}
	measurements := make([]Measurement, concurrency*operations)
	var wait sync.WaitGroup
	batch.StartedAt = time.Now().UTC()
	started := time.Now()
	for worker := 0; worker < concurrency; worker++ {
		wait.Add(1)
		go func() {
			defer wait.Done()
			for operation := 0; operation < operations; operation++ {
				result := executeStatement(ctx, workers[worker], runner.config.Name, statement)
				measurement := Measurement{
					BatchID: batchID, QueryID: statement.Scope, Target: runner.config.Name,
					Repetition: repetition, Concurrency: concurrency, Worker: worker, Operation: operation,
					StartedAt: result.StartedAt, DurationNS: result.DurationNS,
					RowCount: len(result.Rows), RowsSHA256: result.RowsSHA256, Error: result.Error,
				}
				measurements[worker*operations+operation] = measurement
			}
		}()
	}
	wait.Wait()
	batch.WallDurationNS = time.Since(started).Nanoseconds()
	combined := sha256.New()
	for _, measurement := range measurements {
		if measurement.Error != nil {
			batch.Errors++
		} else {
			batch.Successes++
		}
		_, _ = combined.Write([]byte(measurement.RowsSHA256))
		if measurement.Error != nil {
			_, _ = combined.Write([]byte(measurement.Error.Message))
		}
	}
	batch.RowsSHA256 = hex.EncodeToString(combined.Sum(nil))
	batch.ThroughputPerSecond = float64(batch.Successes) * float64(time.Second) / float64(batch.WallDurationNS)
	return batch, measurements, nil
}

func preflightKey(query, target string) string { return query + "/" + target }

const cgroupSampler = `
echo cpu_stat
cat /sys/fs/cgroup/cpu.stat
echo memory_current
cat /sys/fs/cgroup/memory.current
echo memory_peak
cat /sys/fs/cgroup/memory.peak
echo pids_current
cat /sys/fs/cgroup/pids.current
echo io_stat
cat /sys/fs/cgroup/io.stat
`

func sampleResources(target Target) (ResourceSnapshot, error) {
	output, err := exec.Command("docker", "exec", target.Container, "sh", "-c", cgroupSampler).CombinedOutput()
	if err != nil {
		return ResourceSnapshot{}, fmt.Errorf("sample %s cgroup: %w: %s", target.Name, err, output)
	}
	return parseResourceSnapshot(target.Name, output)
}

func parseResourceSnapshot(name string, output []byte) (ResourceSnapshot, error) {
	snapshot := ResourceSnapshot{ObservedAt: time.Now().UTC(), MemoryPeakSinceStart: true}
	section := ""
	for _, line := range strings.Split(string(output), "\n") {
		fields := strings.Fields(line)
		if len(fields) == 0 {
			continue
		}
		if len(fields) == 1 {
			switch fields[0] {
			case "cpu_stat", "memory_current", "memory_peak", "pids_current", "io_stat":
				section = fields[0]
				continue
			}
		}
		switch section {
		case "cpu_stat":
			if len(fields) == 2 {
				value, err := strconv.ParseUint(fields[1], 10, 64)
				if err != nil {
					return ResourceSnapshot{}, fmt.Errorf("parse %s cpu.stat: %w", name, err)
				}
				switch fields[0] {
				case "usage_usec":
					snapshot.CPUUsageUsec = value
				case "user_usec":
					snapshot.CPUUserUsec = value
				case "system_usec":
					snapshot.CPUSystemUsec = value
				}
			}
		case "memory_current", "memory_peak", "pids_current":
			value, err := strconv.ParseUint(fields[0], 10, 64)
			if err != nil {
				return ResourceSnapshot{}, fmt.Errorf("parse %s %s: %w", name, section, err)
			}
			switch section {
			case "memory_current":
				snapshot.MemoryCurrent = value
			case "memory_peak":
				snapshot.MemoryPeak = value
			case "pids_current":
				snapshot.PIDsCurrent = value
			}
		case "io_stat":
			for _, field := range fields[1:] {
				key, raw, found := strings.Cut(field, "=")
				if !found {
					continue
				}
				value, err := strconv.ParseUint(raw, 10, 64)
				if err != nil {
					return ResourceSnapshot{}, fmt.Errorf("parse %s io.stat: %w", name, err)
				}
				if key == "rbytes" {
					snapshot.IOReadBytes += value
				} else if key == "wbytes" {
					snapshot.IOWriteBytes += value
				}
			}
		}
	}
	if snapshot.CPUUsageUsec == 0 || snapshot.MemoryCurrent == 0 || snapshot.MemoryPeak == 0 || snapshot.PIDsCurrent == 0 {
		return ResourceSnapshot{}, fmt.Errorf("incomplete cgroup v2 snapshot for %s: %s", name, output)
	}
	return snapshot, nil
}

func sampleStorage(config Target, phase string) (StorageSnapshot, error) {
	if !strings.HasPrefix(config.DataPath, "/") || strings.ContainsAny(config.DataPath, "\x00\n") {
		return StorageSnapshot{}, fmt.Errorf("target %s has invalid data path", config.Name)
	}
	allocated, err := diskUsage(config.Container, config.DataPath, false)
	if err != nil {
		return StorageSnapshot{}, err
	}
	apparent, err := diskUsage(config.Container, config.DataPath, true)
	if err != nil {
		return StorageSnapshot{}, err
	}
	return StorageSnapshot{Target: config.Name, Phase: phase, ObservedAt: time.Now().UTC(),
		ApparentBytes: apparent, AllocatedKiB: allocated}, nil
}

func diskUsage(container, path string, apparent bool) (uint64, error) {
	arguments := []string{"exec", container, "du", "-sk"}
	if apparent {
		arguments = append(arguments, "--apparent-size")
	}
	arguments = append(arguments, "--", path)
	output, err := exec.Command("docker", arguments...).CombinedOutput()
	if err != nil {
		return 0, fmt.Errorf("measure %s storage: %w: %s", container, err, output)
	}
	fields := strings.Fields(string(output))
	if len(fields) < 2 {
		return 0, fmt.Errorf("unexpected du output for %s: %s", container, output)
	}
	kib, err := strconv.ParseUint(fields[0], 10, 64)
	if err != nil {
		return 0, err
	}
	if apparent {
		return kib * 1024, nil
	}
	return kib, nil
}

func SortedMeasurements(measurements []Measurement) []Measurement {
	result := append([]Measurement(nil), measurements...)
	sort.Slice(result, func(i, j int) bool {
		if result[i].BatchID != result[j].BatchID {
			return result[i].BatchID < result[j].BatchID
		}
		if result[i].Worker != result[j].Worker {
			return result[i].Worker < result[j].Worker
		}
		return result[i].Operation < result[j].Operation
	})
	return result
}
