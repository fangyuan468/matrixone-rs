package gateway

import (
	"bytes"
	"errors"
	"strings"
	"testing"

	"github.com/fangyuan468/matrixone-rs/internal/kernel"
	"github.com/go-mysql-org/go-mysql/client"
	"github.com/go-mysql-org/go-mysql/mysql"
)

func TestBinaryColumnPairWire(t *testing.T) {
	engine, err := kernel.OpenService(t.TempDir(), "READ-COMMITTED", false)
	if err != nil {
		t.Fatal(err)
	}
	address := startFixtureGateway(t, engine)
	var metadata []byte
	for _, mode := range []string{"text", "sql", "binary"} {
		t.Run(mode, func(t *testing.T) {
			c, err := client.Connect(address, "fixture", "fixture-only", "default")
			if err != nil {
				t.Fatal(err)
			}
			defer c.Close()
			checkError := func(err error, code uint16, state string) {
				t.Helper()
				var wire *mysql.MyError
				if !errors.As(err, &wire) || wire.Code != code || wire.State != state {
					t.Fatalf("want %d/%s, got %v", code, state, err)
				}
			}
			exec := func(q string) *mysql.Result {
				t.Helper()
				r, err := c.Execute(q)
				if err != nil {
					t.Fatalf("%s: %v", q, err)
				}
				t.Cleanup(r.Close)
				return r
			}
			const table = "pair_words"
			const create = "CREATE TABLE IF NOT EXISTS " + table + "(k VARCHAR(600) CHARACTER SET ascii COLLATE ascii_bin PRIMARY KEY, n INT NOT NULL DEFAULT 4)"
			invalid := strings.Replace(create, "COLLATE ascii_bin", "COLLATE ascii_bin COLLATE ascii_bin", 1)
			const query = "SELECT k AS sort_key FROM " + table + " WHERE k > ? ORDER BY k"
			read := strings.Replace(query, "?", "'A'", 1)
			exec("BEGIN")
			createAndRead := func() *mysql.Result {
				t.Helper()
				switch mode {
				case "text":
					exec(create)
					exec(create)
					_, err := c.Execute(invalid)
					checkError(err, 1235, "0A000")
					exec("INSERT INTO " + table + "(k) VALUES ('a'),('A'),('Z'),('鲲😀')")
					return exec(read)
				case "sql":
					exec("PREPARE ddl FROM '" + create + "'")
					defer exec("DEALLOCATE PREPARE ddl")
					exec("EXECUTE ddl")
					exec("EXECUTE ddl")
					_, err := c.Execute("PREPARE invalid FROM '" + invalid + "'")
					checkError(err, 1235, "0A000")
					exec("INSERT INTO " + table + "(k) VALUES ('a'),('A'),('Z'),('鲲😀')")
					exec("PREPARE q FROM '" + query + "'")
					defer exec("DEALLOCATE PREPARE q")
					exec("SET @bound='A'")
					return exec("EXECUTE q USING @bound")
				default:
					run, err := c.Prepare(create)
					if err != nil {
						t.Fatal(err)
					}
					defer run.Close()
					for range 2 {
						r, err := run.Execute()
						if err != nil {
							t.Fatal(err)
						}
						r.Close()
					}
					_, err = c.Prepare(invalid)
					checkError(err, 1235, "0A000")
					exec("INSERT INTO " + table + "(k) VALUES ('a'),('A'),('Z'),('鲲😀')")
					stmt, err := c.Prepare(query)
					if err != nil {
						t.Fatal(err)
					}
					defer stmt.Close()
					if stmt.ParamNum() != 1 || stmt.ColumnNum() != 1 {
						t.Fatalf("prepare counts %d/%d", stmt.ParamNum(), stmt.ColumnNum())
					}
					r, err := stmt.Execute("A")
					if err != nil {
						t.Fatal(err)
					}
					t.Cleanup(r.Close)
					return r
				}
			}
			r := createAndRead()
			if len(r.Fields) != 1 || string(r.Fields[0].Name) != "sort_key" || r.RowNumber() != 3 {
				t.Fatalf("range shape: fields=%v rows=%d", r.Fields, r.RowNumber())
			}
			field := r.Fields[0]
			if field.Type != mysql.MYSQL_TYPE_VAR_STRING || len(field.Data) == 0 {
				t.Fatalf("range field: %#v", field)
			}
			if metadata == nil {
				metadata = bytes.Clone(field.Data)
			} else if !bytes.Equal(metadata, field.Data) {
				t.Fatalf("wire metadata got %x, want %x", field.Data, metadata)
			}
			for i, want := range []string{"Z", "a", "鲲😀"} {
				if got, err := r.GetString(i, 0); err != nil || got != want {
					t.Fatalf("range row %d: %q, %v, want %q", i, got, err, want)
				}
			}

			_, err = c.Execute("INSERT INTO " + table + "(k) VALUES ('B'),('a')")
			checkError(err, 1062, "HY000")
			if n, err := exec("SELECT COUNT(*) FROM "+table).GetInt(0, 0); err != nil || n != 4 {
				t.Fatalf("batch failure row count %d, %v", n, err)
			}
			exec("ROLLBACK")
			_, err = c.Execute("SELECT k FROM " + table)
			checkError(err, 1146, "42S02")
		})
	}
}
