package gateway

import (
	"errors"
	"testing"
	"time"

	"github.com/go-mysql-org/go-mysql/client"
	"github.com/go-mysql-org/go-mysql/mysql"
)

func TestStringCompositionExactValuesAndPreparedFields(t *testing.T) {
	c, err := client.Connect(longDataServer(t), "fixture", "fixture-only", "default")
	if err != nil {
		t.Fatal(err)
	}
	defer c.Close()
	for _, query := range []string{
		"CREATE TABLE composition(id INT PRIMARY KEY,c CHAR(8),d DECIMAL(20,2),b VARBINARY(8))",
		"INSERT INTO composition VALUES(1,NULL,NULL,NULL),(2,'你好',9007199254740993.25,X'ff00'),(3,'later',2.50,X'01')",
	} {
		if _, err := c.Execute(query); err != nil {
			t.Fatal(err)
		}
	}
	projection := "SELECT ANY_VALUE(c),ANY_VALUE(d+0.25),ANY_VALUE(b),CONCAT_WS(':',ANY_VALUE(c),ANY_VALUE(d+0.25)) FROM composition "
	wantTypes := []byte{mysql.MYSQL_TYPE_STRING, mysql.MYSQL_TYPE_DECIMAL, mysql.MYSQL_TYPE_VARCHAR, mysql.MYSQL_TYPE_VAR_STRING}
	wantWidths := []uint32{24, 40, 24, ^uint32(0)}
	wantCharsets := []uint16{33, 63, 33, 33}
	wantValues := []string{"你好", "9007199254740993.50", "\xff\x00", "你好:9007199254740993.50"}
	checkFields := func(fields []*mysql.Field) {
		t.Helper()
		if len(fields) != len(wantTypes) {
			t.Fatalf("fields: %+v", fields)
		}
		for i, field := range fields {
			decimals := uint8(0)
			if i == 1 {
				decimals = 2
			}
			if field.Type != wantTypes[i] || field.ColumnLength != wantWidths[i] || field.Charset != wantCharsets[i] || field.Decimal != decimals || field.Flag != 0 {
				t.Fatalf("column=%d: %+v", i, field)
			}
		}
	}
	for _, prepared := range []bool{false, true} {
		for _, filter := range []string{"", "WHERE 1=0"} {
			var rows *mysql.Result
			if prepared {
				stmt, prepareErr := c.Prepare(projection + filter)
				if prepareErr != nil {
					t.Fatal(prepareErr)
				}
				fields, fieldsErr := stmt.GetColumnFields()
				if fieldsErr != nil {
					t.Fatal(fieldsErr)
				}
				checkFields(fields)
				rows, err = stmt.Execute()
				stmt.Close()
			} else {
				rows, err = c.Execute(projection + filter)
			}
			if err != nil {
				t.Fatalf("prepared=%v filter=%s: %v", prepared, filter, err)
			}
			checkFields(rows.Fields)
			if len(rows.Values) != 1 {
				t.Fatalf("aggregate rows: %d", len(rows.Values))
			}
			for col, want := range wantValues {
				null, nullErr := rows.IsNull(0, col)
				if nullErr != nil || null != (filter != "") {
					t.Fatalf("column=%d null=%v: %v", col, null, nullErr)
				}
				if !null {
					got, valueErr := rows.GetString(0, col)
					if valueErr != nil || got != want {
						t.Fatalf("prepared=%v column=%d got=%x want=%x: %v", prepared, col, got, want, valueErr)
					}
				}
			}
			rows.Close()
		}
	}
	stmt, err := c.Prepare("SELECT CAST(? AS DECIMAL(20,2))+0.25,CONCAT_WS(1471290948102948112341241204312904-23412412-4141,'a','b')")
	if err != nil {
		t.Fatal(err)
	}
	defer stmt.Close()
	rows, err := stmt.Execute("9007199254740993.25")
	if err != nil {
		t.Fatal(err)
	}
	defer rows.Close()
	for i, want := range []string{"9007199254740993.50", "a1471290948102948112341241180896351b"} {
		got, valueErr := rows.GetString(0, i)
		if valueErr != nil || got != want {
			t.Fatalf("column=%d got=%q want=%q: %v", i, got, want, valueErr)
		}
	}
	for _, prepared := range []bool{false, true} {
		query := "SELECT ANY_VALUE(c) AS k FROM composition GROUP BY k"
		if prepared {
			_, err = c.Prepare(query)
		} else {
			_, err = c.Execute(query)
		}
		var sqlErr *mysql.MyError
		if !errors.As(err, &sqlErr) || sqlErr.Code != 20301 || sqlErr.Message != "invalid input: GROUP BY clause cannot contain aggregate functions" {
			t.Fatalf("prepared=%v: %v", prepared, err)
		}
	}
}

func TestStringCompositionUTCStatementTime(t *testing.T) {
	c, err := client.Connect(longDataServer(t), "fixture", "fixture-only", "default")
	if err != nil {
		t.Fatal(err)
	}
	defer c.Close()
	if _, err := c.Execute("SET time_zone='+08:00'"); err != nil {
		t.Fatal(err)
	}
	for _, prepared := range []bool{false, true} {
		query := "SELECT UTC_TIMESTAMP(6),(SELECT UTC_TIMESTAMP(6)),CONCAT_WS('|',UTC_TIMESTAMP(6),'z')"
		start := time.Now().UTC().Truncate(time.Microsecond)
		var rows *mysql.Result
		if prepared {
			stmt, prepareErr := c.Prepare(query)
			if prepareErr != nil {
				t.Fatal(prepareErr)
			}
			rows, err = stmt.Execute()
			stmt.Close()
		} else {
			rows, err = c.Execute(query)
		}
		end := time.Now().UTC()
		if err != nil {
			t.Fatal(err)
		}
		first, firstErr := rows.GetString(0, 0)
		second, secondErr := rows.GetString(0, 1)
		joined, joinedErr := rows.GetString(0, 2)
		if firstErr != nil || secondErr != nil || joinedErr != nil || first != second || joined != first+"|z" {
			t.Fatalf("prepared=%v values=%q %q %q errors=%v %v %v", prepared, first, second, joined, firstErr, secondErr, joinedErr)
		}
		stamp, parseErr := time.Parse("2006-01-02 15:04:05.000000", first)
		if parseErr != nil || stamp.Before(start) || stamp.After(end) {
			t.Fatalf("UTC value=%q range=%v..%v: %v", first, start, end, parseErr)
		}
		for _, field := range rows.Fields[:2] {
			if field.Type != mysql.MYSQL_TYPE_DATETIME || field.Decimal != 6 || field.ColumnLength != 64 || field.Charset != 63 || field.Flag != 0 {
				t.Fatalf("datetime field: %+v", field)
			}
		}
		rows.Close()
	}
}
