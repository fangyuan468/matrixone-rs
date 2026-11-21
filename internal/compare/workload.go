package compare

import (
	"crypto/sha256"
	"encoding/hex"
	"encoding/json"
	"errors"
	"fmt"
	"os"
	"path/filepath"
	"regexp"
	"sort"
	"strings"
)

const ReportSchemaVersion = 1

var identifier = regexp.MustCompile(`^[a-z][a-z0-9_]{0,62}$`)

var officialTPCHFiles = []string{
	"benchmark/tpch/01_DDL/01_create_table.sql",
	"benchmark/tpch/02_LOAD/02_insert_customer.sql",
	"benchmark/tpch/02_LOAD/03_insert_lineitem.sql",
	"benchmark/tpch/02_LOAD/04_insert_nation.sql",
	"benchmark/tpch/02_LOAD/05_insert_orders.sql",
	"benchmark/tpch/02_LOAD/06_insert_part.sql",
	"benchmark/tpch/02_LOAD/07_insert_partsupp.sql",
	"benchmark/tpch/02_LOAD/08_insert_region.sql",
	"benchmark/tpch/02_LOAD/09_insert_supplier.sql",
	"benchmark/tpch/02_LOAD/10_select_count.sql",
	"benchmark/tpch/03_QUERIES/q1.sql",
	"benchmark/tpch/03_QUERIES/q6.sql",
}

type Workload struct {
	SchemaVersion    int        `json:"schema_version"`
	Name             string     `json:"name"`
	Capabilities     []Scenario `json:"capabilities"`
	PerformanceSetup Scenario   `json:"performance_setup"`
	DatasetQueries   []Query    `json:"dataset_queries"`
	Performance      []Query    `json:"performance_queries"`
	ExtraInputs      []string   `json:"extra_inputs"`
}

type Scenario struct {
	Stage      int      `json:"stage"`
	ID         string   `json:"id"`
	Database   string   `json:"database"`
	Statements []string `json:"statements"`
}

type Query struct {
	ID       string `json:"id"`
	Database string `json:"database"`
	SQL      string `json:"sql"`
	Source   string `json:"source"`
}

type Statement struct {
	Phase    string
	Scope    string
	Index    int
	SQL      string
	SHA256   string
	Source   string
	Database string
	Queries  bool
}

type Plan struct {
	Workload         Workload
	Digest           string
	Inputs           []Input
	TPCHSetup        []Statement
	TPCHCorrectness  []Statement
	Capabilities     [][]Statement
	PerformanceSetup []Statement
	Dataset          []Statement
	Performance      []Statement
}

type Input struct {
	Path   string `json:"path"`
	SHA256 string `json:"sha256"`
	Bytes  int    `json:"bytes"`
}

func LoadPlan(workloadPath, moSource string) (Plan, error) {
	manifest, err := os.ReadFile(workloadPath)
	if err != nil {
		return Plan{}, err
	}
	var workload Workload
	if err := json.Unmarshal(manifest, &workload); err != nil {
		return Plan{}, fmt.Errorf("decode workload: %w", err)
	}
	if err := validateWorkload(workload); err != nil {
		return Plan{}, err
	}
	plan := Plan{Workload: workload}
	digest := sha256.New()
	writeDigest := func(path string, content []byte) {
		_, _ = digest.Write([]byte(path))
		_, _ = digest.Write([]byte{0})
		_, _ = digest.Write(content)
		_, _ = digest.Write([]byte{0})
	}
	writeDigest("workload", manifest)
	plan.Inputs = append(plan.Inputs, input("workload", manifest))
	for _, relative := range workload.ExtraInputs {
		if filepath.IsAbs(relative) || filepath.Clean(relative) != relative || strings.HasPrefix(relative, "../") {
			return Plan{}, fmt.Errorf("extra input %q must be a clean path relative to the workload", relative)
		}
		content, err := os.ReadFile(filepath.Join(filepath.Dir(workloadPath), relative))
		if err != nil {
			return Plan{}, fmt.Errorf("read extra input %s: %w", relative, err)
		}
		writeDigest(relative, content)
		plan.Inputs = append(plan.Inputs, input(relative, content))
	}
	official := map[string][]Statement{}
	for _, relative := range officialTPCHFiles {
		content, err := os.ReadFile(filepath.Join(moSource, "test/distributed/cases", relative))
		if err != nil {
			return Plan{}, fmt.Errorf("read official input %s: %w", relative, err)
		}
		writeDigest(relative, content)
		plan.Inputs = append(plan.Inputs, input(relative, content))
		statements, err := SplitSQL(string(content))
		if err != nil {
			return Plan{}, fmt.Errorf("split official input %s: %w", relative, err)
		}
		for _, sql := range statements {
			official[relative] = append(official[relative], Statement{
				SQL: sql, SHA256: TextSHA256(sql), Source: relative, Queries: ReturnsRows(sql),
			})
		}
	}
	for _, relative := range officialTPCHFiles[:9] {
		plan.TPCHSetup = append(plan.TPCHSetup, withIdentity("tpch_setup", relative, official[relative])...)
	}
	for _, relative := range officialTPCHFiles[9:] {
		plan.TPCHCorrectness = append(plan.TPCHCorrectness, withIdentity("tpch_correctness", relative, official[relative])...)
	}
	for _, scenario := range workload.Capabilities {
		statements := scenarioStatements(scenario)
		plan.Capabilities = append(plan.Capabilities, withIdentity("capability", scenario.ID, statements))
	}
	plan.PerformanceSetup = withIdentity("performance_setup", workload.PerformanceSetup.ID,
		scenarioStatements(workload.PerformanceSetup))
	for _, query := range workload.DatasetQueries {
		statement, err := resolveQuery(query, "dataset", official)
		if err != nil {
			return Plan{}, err
		}
		plan.Dataset = append(plan.Dataset, statement)
	}
	for _, query := range workload.Performance {
		statement, err := resolveQuery(query, "performance", official)
		if err != nil {
			return Plan{}, err
		}
		plan.Performance = append(plan.Performance, statement)
	}
	plan.Digest = hex.EncodeToString(digest.Sum(nil))
	return plan, nil
}

func validateWorkload(workload Workload) error {
	if workload.SchemaVersion != ReportSchemaVersion || !identifier.MatchString(workload.Name) {
		return errors.New("workload requires schema_version=1 and a stable lowercase name")
	}
	seenStages := map[int]bool{}
	seenIDs := map[string]bool{}
	for _, scenario := range append(append([]Scenario{}, workload.Capabilities...), workload.PerformanceSetup) {
		if !identifier.MatchString(scenario.ID) || !identifier.MatchString(scenario.Database) || len(scenario.Statements) == 0 {
			return fmt.Errorf("scenario %q requires stable id, database and statements", scenario.ID)
		}
		if seenIDs[scenario.ID] {
			return fmt.Errorf("duplicate scenario id %q", scenario.ID)
		}
		seenIDs[scenario.ID] = true
		if scenario.Stage != 0 {
			if scenario.Stage < 82 || scenario.Stage > 101 || seenStages[scenario.Stage] {
				return fmt.Errorf("invalid or duplicate capability stage %d", scenario.Stage)
			}
			seenStages[scenario.Stage] = true
		}
		for _, sql := range scenario.Statements {
			statements, err := SplitSQL(sql)
			if err != nil || len(statements) != 1 {
				return fmt.Errorf("scenario %s statement must contain exactly one complete SQL statement", scenario.ID)
			}
		}
	}
	for stage := 82; stage <= 101; stage++ {
		if !seenStages[stage] {
			return fmt.Errorf("capability stage %d is missing", stage)
		}
	}
	for _, query := range append(append([]Query{}, workload.DatasetQueries...), workload.Performance...) {
		if !identifier.MatchString(query.ID) || !identifier.MatchString(query.Database) || seenIDs[query.ID] {
			return fmt.Errorf("invalid or duplicate query id %q", query.ID)
		}
		seenIDs[query.ID] = true
		if (query.SQL == "") == (query.Source == "") {
			return fmt.Errorf("query %s requires exactly one of sql or source", query.ID)
		}
		if query.Source != "" {
			allowed := query.Source == officialTPCHFiles[9] || query.Source == officialTPCHFiles[10] || query.Source == officialTPCHFiles[11]
			if !allowed {
				return fmt.Errorf("query %s source is not an approved TPCH correctness input", query.ID)
			}
		} else {
			statements, err := SplitSQL(query.SQL)
			if err != nil || len(statements) != 1 || !ReturnsRows(statements[0]) {
				return fmt.Errorf("query %s requires one complete row-returning SQL statement", query.ID)
			}
		}
	}
	if len(workload.DatasetQueries) == 0 || len(workload.Performance) == 0 {
		return errors.New("dataset and performance queries are required")
	}
	return nil
}

func resolveQuery(query Query, phase string, official map[string][]Statement) (Statement, error) {
	if query.Source != "" {
		statements := official[query.Source]
		if len(statements) != 2 || !strings.HasPrefix(strings.ToUpper(strings.TrimSpace(statements[0].SQL)), "USE ") {
			return Statement{}, fmt.Errorf("official query %s must contain USE and one query", query.Source)
		}
		statement := statements[1]
		statement.Phase, statement.Scope, statement.Index = phase, query.ID, 0
		statement.Database = query.Database
		return statement, nil
	}
	statements, err := SplitSQL(query.SQL)
	if err != nil || len(statements) != 1 {
		return Statement{}, fmt.Errorf("query %s must contain exactly one complete SQL statement", query.ID)
	}
	sql := statements[0]
	return Statement{Phase: phase, Scope: query.ID, Database: query.Database, SQL: sql, SHA256: TextSHA256(sql), Queries: true}, nil
}

func scenarioStatements(scenario Scenario) []Statement {
	statements := []string{
		"DROP DATABASE IF EXISTS " + scenario.Database,
		"CREATE DATABASE " + scenario.Database,
		"USE " + scenario.Database,
	}
	statements = append(statements, scenario.Statements...)
	result := make([]Statement, 0, len(statements))
	for _, sql := range statements {
		result = append(result, Statement{SQL: sql, SHA256: TextSHA256(sql), Queries: ReturnsRows(sql)})
	}
	return result
}

func withIdentity(phase, scope string, statements []Statement) []Statement {
	result := make([]Statement, len(statements))
	for index, statement := range statements {
		statement.Phase, statement.Scope, statement.Index = phase, scope, index
		result[index] = statement
	}
	return result
}

func input(path string, content []byte) Input {
	digest := sha256.Sum256(content)
	return Input{Path: path, SHA256: hex.EncodeToString(digest[:]), Bytes: len(content)}
}

func TextSHA256(text string) string {
	digest := sha256.Sum256([]byte(text))
	return hex.EncodeToString(digest[:])
}

// SplitSQL splits ordinary MO SQL files while preserving quotes and comments.
// It intentionally rejects open quotes/comments instead of executing a prefix.
func SplitSQL(script string) ([]string, error) {
	var statements []string
	start := 0
	var quote rune
	lineComment, blockComment, escaped := false, false, false
	runes := []rune(script)
	flush := func(end int) {
		if text := strings.TrimSpace(string(runes[start:end])); text != "" {
			statements = append(statements, text)
		}
	}
	for index := 0; index < len(runes); index++ {
		current := runes[index]
		var next rune
		if index+1 < len(runes) {
			next = runes[index+1]
		}
		if lineComment {
			if current == '\n' {
				lineComment = false
			}
			continue
		}
		if blockComment {
			if current == '*' && next == '/' {
				blockComment = false
				index++
			}
			continue
		}
		if quote != 0 {
			if escaped {
				escaped = false
				continue
			}
			if current == '\\' && quote != '`' {
				escaped = true
				continue
			}
			if current == quote {
				if next == quote {
					index++
					continue
				}
				quote = 0
			}
			continue
		}
		switch {
		case current == '-' && next == '-':
			lineComment = true
			index++
		case current == '#':
			lineComment = true
		case current == '/' && next == '*':
			blockComment = true
			index++
		case current == '\'' || current == '"' || current == '`':
			quote = current
		case current == ';':
			flush(index)
			start = index + 1
		}
	}
	if quote != 0 || blockComment {
		return nil, errors.New("unterminated SQL quote or comment")
	}
	flush(len(runes))
	return statements, nil
}

func ReturnsRows(sql string) bool {
	text := strings.TrimSpace(sql)
	for {
		switch {
		case strings.HasPrefix(text, "--"):
			if end := strings.IndexByte(text, '\n'); end >= 0 {
				text = strings.TrimSpace(text[end+1:])
				continue
			}
			return false
		case strings.HasPrefix(text, "#"):
			if end := strings.IndexByte(text, '\n'); end >= 0 {
				text = strings.TrimSpace(text[end+1:])
				continue
			}
			return false
		case strings.HasPrefix(text, "/*"):
			if end := strings.Index(text, "*/"); end >= 0 {
				text = strings.TrimSpace(text[end+2:])
				continue
			}
			return false
		}
		break
	}
	word := strings.ToUpper(text)
	for _, prefix := range []string{"SELECT", "SHOW", "EXPLAIN", "DESC", "DESCRIBE", "WITH", "EXECUTE"} {
		if word == prefix || strings.HasPrefix(word, prefix+" ") || strings.HasPrefix(word, prefix+"\n") || strings.HasPrefix(word, prefix+"\t") {
			return true
		}
	}
	return false
}

func SortedStages(scenarios []Scenario) []int {
	stages := make([]int, 0, len(scenarios))
	for _, scenario := range scenarios {
		stages = append(stages, scenario.Stage)
	}
	sort.Ints(stages)
	return stages
}
