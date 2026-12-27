package gateway

import (
	"bytes"
	"errors"
	"fmt"
	"reflect"
	"strings"
	"testing"

	"github.com/go-mysql-org/go-mysql/client"
	"github.com/go-mysql-org/go-mysql/mysql"
)

func TestZeroTemporalAcrossMySQLEntries(t *testing.T) {
	const zero = "0000-00-00 00:00:00"
	for _, indexed := range []bool{false, true} {
		t.Run(fmt.Sprintf("indexed=%t", indexed), func(t *testing.T) {
			c, err := client.Connect(longDataServer(t), "fixture", "fixture-only", "default")
			if err != nil {
				t.Fatal(err)
			}
			defer c.Close()
			exec := func(query string) *mysql.Result {
				t.Helper()
				result, err := c.Execute(query)
				if err != nil {
					t.Fatalf("%s: %v", query, err)
				}
				t.Cleanup(result.Close)
				return result
			}
			quote := func(value string) string {
				return "'" + strings.ReplaceAll(value, "'", "''") + "'"
			}
			read := func(result *mysql.Result) [][]any {
				t.Helper()
				rows := make([][]any, result.RowNumber())
				for i := range rows {
					for j := range result.Fields {
						value, err := result.GetValue(i, j)
						if err != nil {
							t.Fatal(err)
						}
						if value != nil {
							value, err = result.GetString(i, j)
							if err != nil {
								t.Fatal(err)
							}
						}
						rows[i] = append(rows[i], value)
					}
				}
				return rows
			}
			checkFields := func(query string, actual, expected []*mysql.Field) {
				t.Helper()
				if len(actual) != len(expected) {
					t.Fatalf("%s: got %d columns, want %d", query, len(actual), len(expected))
				}
				for i := range actual {
					if !bytes.Equal(actual[i].Dump(), expected[i].Dump()) {
						t.Fatalf("%s: field %d got %+v, want %+v", query, i, actual[i], expected[i])
					}
				}
			}
			check := func(query, arg string, want [][]any, affected uint64, code uint16) {
				t.Helper()
				plain := strings.ReplaceAll(query, "?", quote(arg))
				direct, directErr := c.Execute(plain)
				if direct != nil {
					defer direct.Close()
				}
				exec("PREPARE temporal_stmt FROM " + quote(query))
				executeSQL := "EXECUTE temporal_stmt"
				var args []any
				if count := strings.Count(query, "?"); count != 0 {
					var variables []string
					for range count {
						variables = append(variables, "@zero")
						args = append(args, arg)
					}
					executeSQL += " USING " + strings.Join(variables, ",")
				}
				sqlPrepared, sqlErr := c.Execute(executeSQL)
				if sqlPrepared != nil {
					defer sqlPrepared.Close()
				}
				exec("DEALLOCATE PREPARE temporal_stmt")
				stmt, err := c.Prepare(query)
				if err != nil {
					t.Fatalf("binary prepare %s: %v", query, err)
				}
				defer stmt.Close()
				fields, err := stmt.GetColumnFields()
				if err != nil {
					t.Fatal(err)
				}
				binary, binaryErr := stmt.Execute(args...)
				if binary != nil {
					defer binary.Close()
				}
				for _, entry := range []struct {
					name   string
					result *mysql.Result
					err    error
				}{
					{"text", direct, directErr},
					{"SQL execute", sqlPrepared, sqlErr},
					{"binary execute", binary, binaryErr},
				} {
					if code != 0 {
						var sqlError *mysql.MyError
						if !errors.As(entry.err, &sqlError) || sqlError.Code != code || sqlError.State != "HY000" {
							t.Fatalf("%s %s: got %v, want %d/HY000", entry.name, query, entry.err, code)
						}
						continue
					}
					if entry.err != nil {
						t.Fatalf("%s %s: %v", entry.name, query, entry.err)
					}
					if entry.result.AffectedRows != affected {
						t.Fatalf("%s %s: affected %d, want %d", entry.name, query, entry.result.AffectedRows, affected)
					}
					if want != nil {
						checkFields(query, entry.result.Fields, direct.Fields)
						if actual := read(entry.result); !reflect.DeepEqual(actual, want) {
							t.Fatalf("%s %s: rows %#v, want %#v", entry.name, query, actual, want)
						}
					}
				}
				if code == 0 && want != nil {
					checkFields(query, fields, direct.Fields)
				}
			}

			exec("SET @zero=" + quote(zero))
			exec("SET time_zone='+00:00'")
			index := ""
			if indexed {
				index = ", KEY ix_ts(ts)"
			}
			exec("CREATE TABLE times(k INT PRIMARY KEY, ts TIMESTAMP(6), dt DATETIME(6), d DATE, flag INT" + index + ")")
			defer exec("DROP TABLE times")
			check("SELECT k,ts=? AS eq FROM times", zero, [][]any{}, 0, 0)
			exec("INSERT INTO times VALUES(1,NULL,NULL,NULL,0)")
			check("SELECT k,ts=? AS eq FROM times", zero, [][]any{{"1", nil}}, 0, 0)
			exec("INSERT INTO times VALUES(2,'2026-02-03 06:07:08.123456','2026-02-03 06:07:08.123456','2026-02-03',0)")
			for _, zone := range []struct{ offset, local string }{
				{"+08:00", "2026-02-03 14:07:08.123456"},
				{"-08:00", "2026-02-02 22:07:08.123456"},
			} {
				exec("SET time_zone=" + quote(zone.offset))
				check("SELECT k,ts=? AS eq,?<=ts AS le,dt<>? AS ne,d>? AS gt,ts="+quote(zone.local)+" AS exact_match FROM times ORDER BY k",
					zero, [][]any{{"1", nil, nil, nil, nil, nil}, {"2", nil, nil, nil, nil, "1"}}, 0, 0)
				check("SELECT k FROM times WHERE ts=? ORDER BY k", zero, [][]any{}, 0, 0)
				check("SELECT k FROM times WHERE ts IN (?,"+quote(zone.local)+") ORDER BY k", zero, [][]any{{"2"}}, 0, 0)
				check("SELECT k,CASE WHEN ts IS NULL OR ts=? THEN 1 ELSE 0 END AS fallback FROM times WHERE k=1 OR NOT(ts<>?) OR (ts=? AND k=2) OR ts="+quote(zone.local)+" ORDER BY k",
					zero, [][]any{{"1", "1"}, {"2", "0"}}, 0, 0)
			}
			check("SELECT k,ts BETWEEN ? AND '2030-01-01' AS inside,ts NOT BETWEEN ? AND '2000-01-01' AS outside FROM times ORDER BY k",
				zero, [][]any{{"1", nil, nil}, {"2", nil, "1"}}, 0, 0)
			exec("CREATE TEMPORARY TABLE candidates(id INT, stamp VARCHAR(26))")
			exec("INSERT INTO candidates VALUES(10," + quote(zero) + "),(20,'2026-02-02 22:07:08.123456')")
			check("SELECT a.k,b.id FROM times a LEFT JOIN candidates b ON b.stamp=a.ts ORDER BY a.k",
				zero, [][]any{{"1", nil}, {"2", "20"}}, 0, 0)
			check("SELECT CAST(? AS TIMESTAMP(6)) AS ts,CAST(? AS DATETIME(6)) AS dt,CAST(? AS DATE) AS d,?=? AS text_eq",
				zero, [][]any{{nil, nil, nil, "1"}}, 0, 0)

			exec("START TRANSACTION")
			check("UPDATE times SET flag=9 WHERE ts<>?", zero, nil, 0, 0)
			check("DELETE FROM times WHERE NOT(ts=?)", zero, nil, 0, 0)
			check("INSERT INTO times(k,ts) VALUES (3,NULL),(4,?)", zero, nil, 0, 1366)
			check("INSERT INTO times(k,dt) VALUES (3,NULL),(4,?)", zero, nil, 0, 1366)
			check("INSERT INTO times(k,d) VALUES (3,NULL),(4,?)", zero, nil, 0, 1366)
			for _, value := range []string{
				"0000-00-00 00:00:00.0",
				" 0000-00-00 00:00:00.000 ",
				"0000-00-00T00:00:00",
				"00000000",
				"00000000000000",
				"0000-00-00.0",
			} {
				exec("SET @zero=" + quote(value))
				check("SELECT ts=? AS ts_eq,dt=? AS dt_eq,d=? AS d_eq FROM times WHERE k=2",
					value, [][]any{{nil, nil, nil}}, 0, 0)
				check("SELECT CAST(? AS TIMESTAMP(6)) AS ts,CAST(? AS DATETIME(6)) AS dt,CAST(? AS DATE) AS d,?=? AS text_eq",
					value, [][]any{{nil, nil, nil, "1"}}, 0, 0)
				for _, column := range []string{"ts", "dt", "d"} {
					check("INSERT INTO times(k,"+column+") VALUES (3,NULL),(4,?)", value, nil, 0, 1366)
					check("SELECT k,flag FROM times ORDER BY k", value, [][]any{{"1", "0"}, {"2", "0"}}, 0, 0)
				}
			}
			exec("SET @zero=" + quote(zero))
			check("SELECT k,flag FROM times ORDER BY k", zero, [][]any{{"1", "0"}, {"2", "0"}}, 0, 0)
			exec("UPDATE times SET flag=8 WHERE ts IS NULL OR ts=" + quote(zero))
			check("SELECT k,flag FROM times ORDER BY k", zero, [][]any{{"1", "8"}, {"2", "0"}}, 0, 0)
			exec("ROLLBACK")
			check("SELECT k,flag FROM times ORDER BY k", zero, [][]any{{"1", "0"}, {"2", "0"}}, 0, 0)
			for _, bad := range []string{"2025-02-29 07:00:00", "0000-00-00 00:00:00.000001", "not-a-time", "0000-01-01 00:00:00"} {
				exec("SET @zero=" + quote(bad))
				check("SELECT k,ts=? AS eq FROM times ORDER BY k", bad, nil, 0, 20203)
			}
			for _, bad := range []string{
				"0000-00-00 00:00:00.",
				"0000-00-00 00:00:00.0000001",
				"0000/00/00 00:00:00",
				"0000-00-00 00:00",
				"0000-00-00T00:00:00Z",
				"0000-00-00 00:00:00." + strings.Repeat("0", 45),
			} {
				exec("SET @zero=" + quote(bad))
				check("SELECT ts=? AS eq FROM times WHERE k=2", bad, nil, 0, 20203)
				check("SELECT dt=? AS eq FROM times WHERE k=2", bad, nil, 0, 20301)
				check("SELECT d=? AS eq FROM times WHERE k=2", bad, nil, 0, 20203)
				check("SELECT CAST(? AS TIMESTAMP(6)) AS val", bad, nil, 0, 20301)
				check("SELECT CAST(? AS DATETIME(6)) AS val", bad, nil, 0, 20301)
			}
			exec("SET @zero=" + quote(zero))
		})
	}
}
