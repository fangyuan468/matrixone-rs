package gateway

import (
	"bytes"
	"encoding/json"
	"errors"
	"fmt"
	"math"
	"regexp"
	"strconv"
	"strings"
	"testing"

	"github.com/go-mysql-org/go-mysql/client"
	"github.com/go-mysql-org/go-mysql/mysql"
)

const (
	readPointCall = "mo_ctl('CN','GetSnapshot','')"
	readPointTake = "SELECT ts FROM (SELECT JSON_UNQUOTE(JSON_EXTRACT(" + readPointCall + ",'$.result')) AS ts) AS snapshot"
)

func TestWorkflowReadPointWire(t *testing.T) {
	address := longDataServer(t)
	connect := func(t *testing.T, user, password string) *client.Conn {
		t.Helper()
		c, err := client.Connect(address, user, password, "")
		if err != nil {
			t.Fatal(err)
		}
		t.Cleanup(func() { _ = c.Close() })
		return c
	}
	execute := func(t *testing.T, c *client.Conn, query string) *mysql.Result {
		t.Helper()
		result, err := c.Execute(query)
		if err != nil {
			t.Fatalf("%s: %v", query, err)
		}
		t.Cleanup(result.Close)
		return result
	}
	checkError := func(t *testing.T, err error, code uint16, state string) {
		t.Helper()
		var wire *mysql.MyError
		if !errors.As(err, &wire) || wire.Code != code || wire.State != state {
			t.Fatalf("expected %d/%s, got %v", code, state, err)
		}
	}
	prepareSQL := func(name, query string) string {
		return "PREPARE " + name + " FROM '" + strings.ReplaceAll(query, "'", "''") + "'"
	}
	checkValue := func(t *testing.T, result *mysql.Result, want int64) {
		t.Helper()
		if result.RowNumber() != 1 || len(result.Fields) != 1 ||
			result.Fields[0].Type != mysql.MYSQL_TYPE_LONG || string(result.Fields[0].Name) != "v" {
			t.Fatalf("unexpected historical result metadata or cardinality: %v", result)
		}
		v, err := result.GetInt(0, 0)
		if err != nil || v != want {
			t.Fatalf("expected %d, got %d (%v)", want, v, err)
		}
	}
	cutPattern := regexp.MustCompile(`^[0-9]+-[0-9]+$`)
	validatePoint := func(t *testing.T, point string) {
		t.Helper()
		physical, logical, _ := strings.Cut(point, "-")
		ns, physicalErr := strconv.ParseInt(physical, 10, 64)
		seq, logicalErr := strconv.ParseUint(logical, 10, 32)
		if !cutPattern.MatchString(point) || physicalErr != nil || ns <= 0 || logicalErr != nil ||
			point != fmt.Sprintf("%d-%d", ns, seq) {
			t.Fatalf("invalid snapshot point %q", point)
		}
	}
	sample := func(t *testing.T, result *mysql.Result, name string, direct bool) string {
		t.Helper()
		if result.RowNumber() != 1 || len(result.Fields) != 1 ||
			string(result.Fields[0].Name) != name {
			t.Fatalf("unexpected snapshot metadata or cardinality: %v", result)
		}
		field := result.Fields[0]
		if field.Type != mysql.MYSQL_TYPE_VAR_STRING || field.ColumnLength != math.MaxUint32 ||
			field.Charset != 33 || field.Flag != 0 {
			t.Fatalf("unexpected snapshot VARCHAR metadata: %#v", field)
		}
		text, err := result.GetString(0, 0)
		if err != nil {
			t.Fatal(err)
		}
		if direct {
			var document struct {
				Method string `json:"method"`
				Result string `json:"result"`
			}
			if err := json.Unmarshal([]byte(text), &document); err != nil || document.Method != "GETSNAPSHOT" {
				t.Fatalf("unexpected snapshot document %q: %v", text, err)
			}
			text = document.Result
		}
		validatePoint(t, text)
		return text
	}

	system := connect(t, "fixture", "fixture-only")
	execute(t, system, "CREATE DATABASE recovery")
	execute(t, system, "CREATE TABLE recovery.items(id INT PRIMARY KEY, v INT, INDEX by_v(v))")
	execute(t, system, "INSERT INTO recovery.items VALUES(1,10),(2,20)")
	execute(t, system, "CREATE TABLE recovery.related(id INT PRIMARY KEY, v INT)")
	execute(t, system, "INSERT INTO recovery.related VALUES(1,7)")
	execute(t, system, "CREATE ACCOUNT other ADMIN_NAME owner IDENTIFIED BY 'synthetic-owner'")
	tenant := connect(t, "other:owner", "synthetic-owner")
	execute(t, tenant, "CREATE DATABASE recovery")
	execute(t, tenant, "CREATE TABLE recovery.items(id INT PRIMARY KEY, v INT)")
	execute(t, tenant, "INSERT INTO recovery.items VALUES(1,80)")
	_, err := tenant.Execute(readPointTake)
	checkError(t, err, 20101, "HY000")
	_, err = tenant.Prepare(readPointTake)
	checkError(t, err, 20101, "HY000")
	_, err = tenant.Execute(prepareSQL("denied", readPointTake))
	checkError(t, err, 20101, "HY000")

	const constant = "SELECT JSON_UNQUOTE(JSON_EXTRACT('{\"result\":\"7-2\"}','$.result')) AS ts"
	if got := sample(t, execute(t, system, constant), "ts", false); got != "7-2" {
		t.Fatalf("constant JSON result: %q", got)
	}
	sample(t, execute(t, system, "SELECT (JSON_UNQUOTE(JSON_EXTRACT(Mo_CtL(('cn'),('getSnapshot'),('')),'$.result'))) AS ts"), "ts", false)
	extracted := execute(t, system, "SELECT JSON_EXTRACT("+readPointCall+",'$.result') AS j")
	if len(extracted.Fields) != 1 || extracted.Fields[0].Type != mysql.MYSQL_TYPE_JSON {
		t.Fatalf("JSON_EXTRACT metadata: %v", extracted.Fields)
	}
	encoded, err := extracted.GetString(0, 0)
	if err != nil {
		t.Fatal(err)
	}
	var extractedPoint string
	if err := json.Unmarshal([]byte(encoded), &extractedPoint); err != nil {
		t.Fatalf("JSON_EXTRACT result: %q (%v)", encoded, err)
	}
	validatePoint(t, extractedPoint)
	point := sample(t, execute(t, system, "SELECT "+readPointCall+" AS cut"), "cut", true)
	execute(t, system, "UPDATE recovery.items SET v=11 WHERE id=1")
	execute(t, tenant, "UPDATE recovery.items SET v=81 WHERE id=1")
	historical := "SELECT v FROM recovery.items {MO_TS='" + point + "'} WHERE id="
	checkValue(t, execute(t, tenant, historical+"1"), 80)
	checkValue(t, execute(t, system, "SELECT v FROM recovery.items WHERE id=1"), 11)

	var readField, sampleField []byte
	for _, mode := range []string{"text", "sql", "binary"} {
		t.Run(mode, func(t *testing.T) {
			c := connect(t, "fixture", "fixture-only")
			var read, sampled *mysql.Result
			switch mode {
			case "text":
				read = execute(t, c, historical+"1")
				sampled = execute(t, c, readPointTake)
			case "sql":
				execute(t, c, prepareSQL("hist", historical+"?"))
				execute(t, c, "SET @bound=1")
				read = execute(t, c, "EXECUTE hist USING @bound")
				execute(t, c, prepareSQL("capture", readPointTake))
				sampled = execute(t, c, "EXECUTE capture")
			case "binary":
				stmt, err := c.Prepare(historical + "?")
				if err != nil {
					t.Fatal(err)
				}
				defer stmt.Close()
				if stmt.ParamNum() != 1 || stmt.ColumnNum() != 1 {
					t.Fatalf("unexpected prepare shape %d/%d", stmt.ParamNum(), stmt.ColumnNum())
				}
				fields, err := stmt.GetColumnFields()
				if err != nil || len(fields) != 1 || !bytes.Equal(readField, fields[0].Data) {
					t.Fatalf("history prepare field differs from ordinary query: %v (%v)", fields, err)
				}
				read, err = stmt.Execute(1)
				if err != nil {
					t.Fatal(err)
				}
				defer read.Close()
				capture, err := c.Prepare(readPointTake)
				if err != nil {
					t.Fatal(err)
				}
				defer capture.Close()
				if capture.ParamNum() != 0 || capture.ColumnNum() != 1 {
					t.Fatalf("unexpected capture prepare shape %d/%d", capture.ParamNum(), capture.ColumnNum())
				}
				fields, err = capture.GetColumnFields()
				if err != nil || len(fields) != 1 || !bytes.Equal(sampleField, fields[0].Data) {
					t.Fatalf("capture prepare field differs from ordinary query: %v (%v)", fields, err)
				}
				sampled, err = capture.Execute()
				if err != nil {
					t.Fatal(err)
				}
				defer sampled.Close()
				first := sample(t, sampled, "ts", false)
				execute(t, system, "UPDATE recovery.items SET v=12 WHERE id=1")
				next, err := capture.Execute()
				if err != nil {
					t.Fatal(err)
				}
				defer next.Close()
				second := sample(t, next, "ts", false)
				if second == first {
					t.Fatal("prepared capture reused its prior point")
				}
				checkValue(t, execute(t, c, fmt.Sprintf("SELECT v FROM recovery.items {MO_TS='%s'} WHERE id=1", first)), 11)
				checkValue(t, execute(t, c, fmt.Sprintf("SELECT v FROM recovery.items {MO_TS='%s'} WHERE id=1", second)), 12)
			}
			checkValue(t, read, 10)
			newPoint := sample(t, sampled, "ts", false)
			if newPoint == point {
				t.Fatal("current capture returned the old point")
			}
			if mode == "text" {
				readField = bytes.Clone(read.Fields[0].Data)
				sampleField = bytes.Clone(sampled.Fields[0].Data)
			}
			if !bytes.Equal(readField, read.Fields[0].Data) || !bytes.Equal(sampleField, sampled.Fields[0].Data) {
				t.Fatal("execution field metadata differs from ordinary query")
			}
			for _, failure := range []struct {
				query string
				code  uint16
				state string
			}{
				{strings.Replace(historical+"1", point, "1-0", 1), 20301, "HY000"},
				{strings.Replace(historical+"1", point, "broken", 1), 20301, "HY000"},
				{"SELECT mo_ctl('dn','GetSnapshot','')", 20105, "HY000"},
				{"SELECT mo_ctl('cn','GetSnapshot','bad')", 20105, "HY000"},
			} {
				var err error
				switch mode {
				case "text":
					_, err = c.Execute(failure.query)
				case "sql":
					_, err = c.Execute(prepareSQL("invalid", failure.query))
				case "binary":
					_, err = c.Prepare(failure.query)
				}
				checkError(t, err, failure.code, failure.state)
			}
		})
	}

	execute(t, system, "CREATE ROLE reader")
	execute(t, system, "CREATE USER observer IDENTIFIED BY 'synthetic-reader' DEFAULT ROLE reader")
	execute(t, system, "GRANT SELECT ON TABLE recovery.items TO reader")
	execute(t, system, "GRANT SELECT ON TABLE recovery.related TO reader")
	reader := connect(t, "sys:observer:reader", "synthetic-reader")
	execute(t, reader, "SET enable_remap_hint=1")
	execute(t, reader, "SET SESSION TRANSACTION ISOLATION LEVEL REPEATABLE READ")
	execute(t, reader, "START TRANSACTION")
	execute(t, reader, prepareSQL("hist", historical+"1"))
	stmt, err := reader.Prepare(historical + "1")
	if err != nil {
		t.Fatal(err)
	}
	defer stmt.Close()
	checkValue(t, execute(t, reader, "EXECUTE hist"), 10)
	joined := fmt.Sprintf("SELECT a.v FROM recovery.items {MO_TS='%s'} a LEFT JOIN recovery.related {MO_TS='%s'} b ON a.id=b.id WHERE a.id=1", point, point)
	execute(t, reader, prepareSQL("joined", joined))
	joinStmt, err := reader.Prepare(joined)
	if err != nil {
		t.Fatal(err)
	}
	defer joinStmt.Close()
	checkValue(t, execute(t, reader, "EXECUTE joined"), 10)

	refusesRule := func(query string) {
		t.Helper()
		_, err := reader.Execute(query)
		checkError(t, err, 1235, "0A000")
		_, err = reader.Execute(prepareSQL("rule_check", query))
		checkError(t, err, 1235, "0A000")
		_, err = reader.Prepare(query)
		checkError(t, err, 1235, "0A000")
	}
	execute(t, system, `ALTER ROLE reader ADD RULE "SELECT id,v+1 AS v FROM recovery.related" ON TABLE recovery.related`)
	refusesRule(joined)
	_, err = reader.Execute("EXECUTE joined")
	checkError(t, err, 1235, "0A000")
	_, err = joinStmt.Execute()
	checkError(t, err, 1235, "0A000")
	checkValue(t, execute(t, reader, "EXECUTE hist"), 10)
	execute(t, reader, "COMMIT")
	rewritten := execute(t, reader, "SELECT v FROM recovery.related WHERE id=1")
	if got, err := rewritten.GetInt(0, 0); err != nil || got != 8 || rewritten.RowNumber() != 1 {
		t.Fatalf("ordinary SELECT did not apply the relation rule: %d (%v)", got, err)
	}
	execute(t, system, "ALTER ROLE reader DROP RULE ON TABLE recovery.related")
	checkValue(t, execute(t, reader, "EXECUTE joined"), 10)
	restored, err := joinStmt.Execute()
	if err != nil {
		t.Fatal(err)
	}
	defer restored.Close()
	checkValue(t, restored, 10)

	execute(t, system, `ALTER ROLE reader ADD RULE "SELECT id,v+1 AS v FROM recovery.items" ON TABLE recovery.items`)
	refusesRule(historical + "1")
	_, err = reader.Execute("EXECUTE hist")
	checkError(t, err, 1235, "0A000")
	_, err = stmt.Execute()
	checkError(t, err, 1235, "0A000")
	execute(t, system, "ALTER ROLE reader DROP RULE ON TABLE recovery.items")
	checkValue(t, execute(t, reader, "EXECUTE hist"), 10)
	execute(t, system, "REVOKE SELECT ON TABLE recovery.items FROM reader")
	_, err = reader.Execute("EXECUTE hist")
	checkError(t, err, 20101, "HY000")
	_, err = stmt.Execute()
	checkError(t, err, 20101, "HY000")

	execute(t, system, "DROP TABLE recovery.items")
	execute(t, system, "CREATE TABLE recovery.items(id INT PRIMARY KEY, v INT)")
	execute(t, system, "INSERT INTO recovery.items VALUES(1,999)")
	execute(t, system, "GRANT SELECT ON TABLE recovery.items TO reader")
	checkValue(t, execute(t, reader, "SELECT v FROM recovery.items WHERE id=1"), 999)
	_, err = reader.Execute(historical + "1")
	checkError(t, err, 20101, "HY000")
}
