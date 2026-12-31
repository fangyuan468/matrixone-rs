package kernel

import (
	"encoding/binary"
	"errors"
	"strings"
	"testing"
)

func typedTextBatchFrame(value string) []byte {
	payload := []byte(value)
	frame := make([]byte, 8+1+4+4+1+8+4+4+len(payload))
	offset := 0
	binary.LittleEndian.PutUint32(frame[offset:], 1)
	offset += 4
	binary.LittleEndian.PutUint32(frame[offset:], 1)
	offset += 4
	frame[offset] = 9
	offset++
	binary.LittleEndian.PutUint32(frame[offset:], 0)
	offset += 4
	binary.LittleEndian.PutUint32(frame[offset:], 1)
	offset += 4
	frame[offset] = 0
	offset++
	binary.LittleEndian.PutUint64(frame[offset:], uint64(len(payload)))
	offset += 8
	binary.LittleEndian.PutUint32(frame[offset:], 0)
	offset += 4
	binary.LittleEndian.PutUint32(frame[offset:], uint32(len(payload)))
	offset += 4
	copy(frame[offset:], payload)
	return frame
}

func decodeMaterializedTextBatch(t *testing.T, out *Reply, budget *materializedBudget, value string) error {
	t.Helper()
	reader := typedWireReader{b: typedTextBatchFrame(value)}
	return decodeTypedBatchWithBudget(out, []byte{9}, &reader, budget)
}

func TestMaterializedBudgetIncrementalTypedDecode(t *testing.T) {
	out := Reply{Columns: []Column{{Name: "v", Kind: "text"}}}
	var budget materializedBudget
	for i := 0; i < 3; i++ {
		if err := decodeMaterializedTextBatch(t, &out, &budget, strings.Repeat("x", 1024)); err != nil {
			t.Fatal(err)
		}
	}
	if len(out.Rows) != 3 || budget.rows != 3 || budget.cells != 3 || budget.bytes <= 3*1024 {
		t.Fatalf("incremental materialization accounting is wrong: rows=%d cells=%d bytes=%d", budget.rows, budget.cells, budget.bytes)
	}
	if budget.bytes >= maxMaterializedResultBytes {
		t.Fatalf("small incremental batches exhausted budget: %d", budget.bytes)
	}
}

func TestMaterializedBudgetRejectsBeforeTypedAppend(t *testing.T) {
	out := Reply{Columns: []Column{{Name: "v", Kind: "text"}}}
	var budget materializedBudget
	if err := decodeMaterializedTextBatch(t, &out, &budget, "ok"); err != nil {
		t.Fatal(err)
	}
	beforeRows := len(out.Rows)
	budget.bytes = maxMaterializedResultBytes - 1
	err := decodeMaterializedTextBatch(t, &out, &budget, strings.Repeat("y", 1024))
	var native *Error
	if !errors.As(err, &native) || native.Code != 1037 || native.State != "HY001" {
		t.Fatalf("expected materialization budget error, got %v", err)
	}
	if len(out.Rows) != beforeRows || budget.bytes != maxMaterializedResultBytes-1 {
		t.Fatalf("failed batch changed retained result: rows=%d bytes=%d", len(out.Rows), budget.bytes)
	}
}
