package gateway

import (
	"strings"
	"testing"

	"github.com/fangyuan468/matrixone-rs/internal/kernel"
)

func TestEncodedResultIsNotCappedAtEightMiB(t *testing.T) {
	text := strings.Repeat("z", 3*1024*1024)
	reply := kernel.Reply{
		Columns: []kernel.Column{{Name: "b", Kind: "text"}},
		Rows: [][]kernel.Cell{
			{{Type: "text", Value: []byte(`"` + text + `"`)}},
			{{Type: "text", Value: []byte(`"` + text + `"`)}},
			{{Type: "text", Value: []byte(`"` + text + `"`)}},
		},
	}
	got, err := result(reply, false)
	if err != nil {
		t.Fatal(err)
	}
	if len(got.RowDatas) != 3 {
		t.Fatalf("rows: %d", len(got.RowDatas))
	}
	var encoded int
	for _, row := range got.RowDatas {
		encoded += len(row)
	}
	if encoded <= kernel.MaxResultBytes {
		t.Fatalf("encoded %d did not pass the old 8 MiB total", encoded)
	}
}
