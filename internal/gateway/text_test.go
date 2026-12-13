package gateway

import (
	"encoding/json"
	"math"
	"testing"

	"github.com/fangyuan468/matrixone-rs/internal/kernel"
	"github.com/go-mysql-org/go-mysql/mysql"
)

func TestTextNativeWidth(t *testing.T) {
	zero := uint32(0)
	for _, tc := range []struct {
		name    string
		length  *uint32
		width   uint32
		charset uint16
	}{
		{name: "legacy default", width: 4 * 1024 * 1024, charset: 46},
		{name: "plan width", length: &zero, charset: 33},
	} {
		t.Run(tc.name, func(t *testing.T) {
			reply := kernel.Reply{Columns: []kernel.Column{{Name: "t", Kind: "text", Length: tc.length}}}
			for _, binary := range []bool{false, true} {
				got, err := result(reply, binary)
				if err != nil {
					t.Fatal(err)
				}
				field := got.Fields[0]
				if field.Type != mysql.MYSQL_TYPE_BLOB || field.Charset != tc.charset || field.ColumnLength != tc.width {
					t.Fatalf("binary=%v field: %+v", binary, field)
				}
			}
		})
	}
	tooLong := uint32(math.MaxUint32/3 + 1)
	reply := kernel.Reply{Columns: []kernel.Column{{Name: "t", Kind: "text", Length: &tooLong}}}
	if _, err := result(reply, false); err == nil {
		t.Fatal("invalid native TEXT length accepted")
	}
}

func TestManualShowTextNativeType(t *testing.T) {
	reply := kernel.Reply{
		Columns: []kernel.Column{{Name: "pub_tables", Kind: "manual_text"}},
		Rows:    [][]kernel.Cell{{{Type: "text", Value: json.RawMessage(`"items"`)}}},
	}
	for _, binary := range []bool{false, true} {
		got, err := result(reply, binary)
		if err != nil {
			t.Fatal(err)
		}
		field := got.Fields[0]
		if field.Type != 241 || field.Charset != 33 || field.ColumnLength != 0 {
			t.Fatalf("binary=%v field: %+v", binary, field)
		}
	}
}
