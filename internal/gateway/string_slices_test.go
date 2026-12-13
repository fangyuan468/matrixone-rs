package gateway

import (
	"errors"
	"testing"

	"github.com/go-mysql-org/go-mysql/client"
	"github.com/go-mysql-org/go-mysql/mysql"
)

func TestStringSlicesTextAndPreparedFields(t *testing.T) {
	c, err := client.Connect(longDataServer(t), "fixture", "fixture-only", "default")
	if err != nil {
		t.Fatal(err)
	}
	defer c.Close()
	for _, query := range []string{
		"CREATE TABLE slices(id INT PRIMARY KEY,c CHAR(8),v VARCHAR(8),b VARBINARY(8),z BLOB)",
		"INSERT INTO slices VALUES(1,'你好é😀','你好é😀',X'e4b8adff0080',X'e4b8adff0080'),(2,NULL,NULL,NULL,NULL)",
	} {
		if _, err := c.Execute(query); err != nil {
			t.Fatal(err)
		}
	}
	projection := "SELECT substring(c,2,2),substr(v,2),mid(b,1,3),substring(z,-2),mid(substring(c,1),2,2) FROM slices "
	wantTypes := []byte{mysql.MYSQL_TYPE_STRING, mysql.MYSQL_TYPE_VAR_STRING, mysql.MYSQL_TYPE_BLOB, mysql.MYSQL_TYPE_BLOB, mysql.MYSQL_TYPE_STRING}
	wantWidths := []uint32{765, ^uint32(0), 0, 0, 765}
	wantValues := []string{"好é", "好é😀", "中\ufffd\x00", "\x00\ufffd", "好é"}
	checkFields := func(fields []*mysql.Field) {
		t.Helper()
		if len(fields) != len(wantTypes) {
			t.Fatalf("fields: %+v", fields)
		}
		for i, field := range fields {
			charset := uint16(33)
			if wantTypes[i] == mysql.MYSQL_TYPE_BLOB {
				charset = 63
			}
			if field.Type != wantTypes[i] || field.Charset != charset || field.ColumnLength != wantWidths[i] || field.Flag != 0 {
				t.Fatalf("field=%d: %+v", i, field)
			}
		}
	}
	for _, prepared := range []bool{false, true} {
		for _, filter := range []string{"ORDER BY id", "WHERE id=2", "WHERE 1=0"} {
			query := projection + filter
			var rows *mysql.Result
			if prepared {
				stmt, prepareErr := c.Prepare(query)
				if prepareErr != nil {
					t.Fatal(prepareErr)
				}
				if stmt.ColumnNum() != len(wantTypes) {
					t.Fatalf("prepared columns: %d", stmt.ColumnNum())
				}
				fields, fieldErr := stmt.GetColumnFields()
				if fieldErr != nil {
					t.Fatal(fieldErr)
				}
				checkFields(fields)
				rows, err = stmt.Execute()
				stmt.Close()
			} else {
				rows, err = c.Execute(query)
			}
			if err != nil {
				t.Fatalf("prepared=%v query=%s: %v", prepared, query, err)
			}
			checkFields(rows.Fields)
			wantRows := 2
			if filter == "WHERE id=2" {
				wantRows = 1
			} else if filter == "WHERE 1=0" {
				wantRows = 0
			}
			if len(rows.Values) != wantRows {
				t.Fatalf("prepared=%v filter=%s rows=%d", prepared, filter, len(rows.Values))
			}
			for row := range rows.Values {
				for col, want := range wantValues {
					isNull, err := rows.IsNull(row, col)
					wantNull := filter == "WHERE id=2" || row == 1
					if err != nil || isNull != wantNull {
						t.Fatalf("prepared=%v row=%d col=%d null=%v: %v", prepared, row, col, isNull, err)
					}
					if !wantNull {
						got, err := rows.GetString(row, col)
						if err != nil || got != want {
							t.Fatalf("prepared=%v row=%d col=%d: %x want %x: %v", prepared, row, col, got, want, err)
						}
					}
				}
			}
			rows.Close()
		}
	}
	stmt, err := c.Prepare("SELECT mid(v,CAST(? AS DECIMAL(8,1)),2) FROM slices WHERE id=1")
	if err != nil {
		t.Fatal(err)
	}
	defer stmt.Close()
	rows, err := stmt.Execute("2.5")
	if err != nil {
		t.Fatal(err)
	}
	defer rows.Close()
	got, err := rows.GetString(0, 0)
	if err != nil || got != "é😀" {
		t.Fatalf("decimal position: %q %v", got, err)
	}
}

func TestStringSliceBindingAndProjectionHeaders(t *testing.T) {
	c, err := client.Connect(longDataServer(t), "fixture", "fixture-only", "default")
	if err != nil {
		t.Fatal(err)
	}
	defer c.Close()
	if _, err := c.Execute("CREATE TABLE headings(id INT PRIMARY KEY,c CHAR(8))"); err != nil {
		t.Fatal(err)
	}
	for _, prepared := range []bool{false, true} {
		query := "SELECT substring(c,missing,1) FROM headings"
		if prepared {
			_, err = c.Prepare(query)
		} else {
			_, err = c.Execute(query)
		}
		var sqlError *mysql.MyError
		if !errors.As(err, &sqlError) || sqlError.Code != 20301 || sqlError.State != "HY000" || sqlError.Message != "invalid input: column missing does not exist" {
			t.Fatalf("prepared=%v: %v", prepared, err)
		}
	}
	if _, err := c.Execute("INSERT INTO headings VALUES(1,'abcdef'),(2,'abcdef'),(3,NULL)"); err != nil {
		t.Fatal(err)
	}
	for _, prepared := range []bool{false, true} {
		query := "SELECT DISTINCT (((substring(c,2,2)))) FROM headings ORDER BY 1"
		var rows *mysql.Result
		if prepared {
			stmt, prepareErr := c.Prepare(query)
			if prepareErr != nil {
				t.Fatal(prepareErr)
			}
			fields, fieldErr := stmt.GetColumnFields()
			if fieldErr != nil || len(fields) != 1 || string(fields[0].Name) != "substring(c, 2, 2)" {
				t.Fatalf("prepared headings: %+v %v", fields, fieldErr)
			}
			rows, err = stmt.Execute()
			stmt.Close()
		} else {
			rows, err = c.Execute(query)
		}
		if err != nil {
			t.Fatal(err)
		}
		if len(rows.Fields) != 1 || string(rows.Fields[0].Name) != "substring(c, 2, 2)" || rows.Fields[0].Type != mysql.MYSQL_TYPE_STRING || rows.Fields[0].ColumnLength != 765 || len(rows.Values) != 2 {
			t.Fatalf("prepared=%v: %+v %+v", prepared, rows.Fields, rows.Values)
		}
		null, nullErr := rows.IsNull(0, 0)
		value, valueErr := rows.GetString(1, 0)
		if nullErr != nil || !null || valueErr != nil || value != "bc" {
			t.Fatalf("prepared=%v: null=%v value=%q %v %v", prepared, null, value, nullErr, valueErr)
		}
		rows.Close()
	}
}

func TestSliceLiteralAndLargeObjectFields(t *testing.T) {
	c, err := client.Connect(longDataServer(t), "fixture", "fixture-only", "default")
	if err != nil {
		t.Fatal(err)
	}
	defer c.Close()
	if _, err := c.Execute("CREATE TABLE large_values(t TEXT,z BLOB)"); err != nil {
		t.Fatal(err)
	}
	const query = "SELECT substring(('abc'),1,2),mid('',1),substr(NULL,1,1),mid(t,1,1),mid(t,1),z,unhex('41') FROM large_values"
	want := []struct {
		typ     byte
		width   uint32
		charset uint16
	}{
		{mysql.MYSQL_TYPE_VAR_STRING, ^uint32(0), 33},
		{mysql.MYSQL_TYPE_STRING, 765, 33},
		{mysql.MYSQL_TYPE_VAR_STRING, ^uint32(0), 33},
		{mysql.MYSQL_TYPE_BLOB, 0, 33},
		{mysql.MYSQL_TYPE_VAR_STRING, ^uint32(0), 33},
		{mysql.MYSQL_TYPE_BLOB, 0, 63},
		{mysql.MYSQL_TYPE_BLOB, 0, 63},
	}
	check := func(fields []*mysql.Field) {
		t.Helper()
		if len(fields) != len(want) {
			t.Fatalf("fields=%d", len(fields))
		}
		for i, f := range fields {
			if f.Type != want[i].typ || f.ColumnLength != want[i].width || f.Charset != want[i].charset || f.Flag != 0 {
				t.Fatalf("field %d: %+v, want %+v", i, f, want[i])
			}
		}
	}
	rows, err := c.Execute(query)
	if err != nil {
		t.Fatal(err)
	}
	check(rows.Fields)
	rows.Close()
	stmt, err := c.Prepare(query)
	if err != nil {
		t.Fatal(err)
	}
	defer stmt.Close()
	fields, err := stmt.GetColumnFields()
	if err != nil {
		t.Fatal(err)
	}
	check(fields)
	rows, err = stmt.Execute()
	if err != nil {
		t.Fatal(err)
	}
	defer rows.Close()
	check(rows.Fields)
}
