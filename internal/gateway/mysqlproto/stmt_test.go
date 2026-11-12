package server

import (
	"encoding/binary"
	"errors"
	"math"
	"reflect"
	"testing"

	"github.com/go-mysql-org/go-mysql/mysql"
)

type recordingStmtHandler struct {
	EmptyHandler
	args []any
	fail bool
}

func (h *recordingStmtHandler) HandleStmtExecute(_ any, _ string, args []any) (*mysql.Result, error) {
	h.args = append([]any(nil), args...)
	if h.fail {
		return nil, errors.New("synthetic execution failure")
	}
	return &mysql.Result{}, nil
}

func executePacket(id uint32, nulls byte, types, values []byte) []byte {
	packet := make([]byte, 11)
	binary.LittleEndian.PutUint32(packet, id)
	packet[5] = 1 // iteration count
	packet[9] = nulls
	if types != nil {
		packet[10] = 1
		packet = append(packet, types...)
	}
	return append(packet, values...)
}

func doubleIntValues(f float64, i uint32) []byte {
	values := make([]byte, 12)
	binary.LittleEndian.PutUint64(values, math.Float64bits(f))
	binary.LittleEndian.PutUint32(values[8:], i)
	return values
}

func newTestStmt(params int) *Stmt {
	s := &Stmt{}
	s.Params = params
	s.ResetParams()
	return s
}

func TestStmtExecuteReusesAndChangesParameterTypes(t *testing.T) {
	h := &recordingStmtHandler{}
	c := &Conn{h: h, stmts: map[uint32]*Stmt{1: newTestStmt(2), 2: newTestStmt(2)}}
	if _, err := c.handleStmtExecute(executePacket(1, 0, nil, doubleIntValues(1, 1))); err == nil {
		t.Fatal("execution without known parameter types succeeded")
	}
	types := []byte{mysql.MYSQL_TYPE_DOUBLE, 0, mysql.MYSQL_TYPE_LONG, 0}
	first := executePacket(1, 0, types, doubleIntValues(0.1, 0xfffffffb))
	if _, err := c.handleStmtExecute(first); err != nil {
		t.Fatal(err)
	}
	if !reflect.DeepEqual(h.args, []any{0.1, int32(-5)}) {
		t.Fatalf("first execution: %#v", h.args)
	}
	// The server must retain its own copy after the packet buffer is reused.
	first[11] = mysql.MYSQL_TYPE_NULL
	if _, err := c.handleStmtExecute(executePacket(1, 0, nil, doubleIntValues(0.3, 42))); err != nil {
		t.Fatal(err)
	}
	if !reflect.DeepEqual(h.args, []any{0.3, int32(42)}) {
		t.Fatalf("reused types: %#v", h.args)
	}
	if _, err := c.handleStmtExecute(executePacket(1, 1, nil, []byte{7, 0, 0, 0})); err != nil {
		t.Fatal(err)
	}
	if !reflect.DeepEqual(h.args, []any{nil, int32(7)}) {
		t.Fatalf("NULL bitmap: %#v", h.args)
	}
	newTypes := []byte{mysql.MYSQL_TYPE_VAR_STRING, 0, mysql.MYSQL_TYPE_LONG, mysql.PARAM_UNSIGNED}
	if _, err := c.handleStmtExecute(executePacket(1, 0, newTypes, []byte{3, 'a', 'b', 'c', 255, 255, 255, 255})); err != nil {
		t.Fatal(err)
	}
	if !reflect.DeepEqual(h.args, []any{mysql.TypedBytes{Type: mysql.MYSQL_TYPE_VAR_STRING, Bytes: []byte("abc")}, uint32(math.MaxUint32)}) {
		t.Fatalf("changed types: %#v", h.args)
	}
	if _, err := c.handleStmtExecute(executePacket(1, 0, nil, []byte{1, 'z', 2, 0, 0, 0})); err != nil {
		t.Fatal(err)
	}
	if !reflect.DeepEqual(h.args, []any{mysql.TypedBytes{Type: mysql.MYSQL_TYPE_VAR_STRING, Bytes: []byte("z")}, uint32(2)}) {
		t.Fatalf("reused changed types: %#v", h.args)
	}
	if _, err := c.handleStmtExecute(executePacket(2, 0, nil, doubleIntValues(1, 1))); err == nil {
		t.Fatal("parameter types leaked between statements")
	}
	if _, err := c.handleStmtExecute(executePacket(1, 0, nil, []byte{3, 'a'})); err == nil {
		t.Fatal("truncated reused parameter accepted")
	}
}

func TestStmtExecuteDateParametersAndMalformedLengths(t *testing.T) {
	h := &recordingStmtHandler{}
	c := &Conn{h: h, stmts: map[uint32]*Stmt{1: newTestStmt(2)}}
	for _, typ := range []byte{mysql.MYSQL_TYPE_DATE, mysql.MYSQL_TYPE_DATETIME, mysql.MYSQL_TYPE_TIMESTAMP} {
		types := []byte{typ, 0, mysql.MYSQL_TYPE_LONG, 0}
		for _, date := range [][]byte{{}, {0xe8, 7, 2, 29}, {0xe8, 7, 2, 29, 0, 0, 0}, {0xe8, 7, 2, 29, 1, 2, 3, 4, 0, 0, 0}} {
			values := append([]byte{byte(len(date))}, date...)
			values = append(values, 7, 0, 0, 0)
			if _, err := c.handleStmtExecute(executePacket(1, 0, types, values)); err != nil {
				t.Fatalf("type %d date %v: %v", typ, date, err)
			}
			if !reflect.DeepEqual(h.args, []any{mysql.TypedBytes{Type: typ, Bytes: date}, int32(7)}) {
				t.Fatalf("type %d date %v: %#v", typ, date, h.args)
			}
		}
		for _, values := range [][]byte{{1, 0, 7, 0, 0, 0}, {4, 0xe8, 7}} {
			if _, err := c.handleStmtExecute(executePacket(1, 0, types, values)); err == nil {
				t.Fatalf("accepted malformed type %d %v", typ, values)
			}
		}
	}
}

func TestStmtExecuteTimeParametersAndMalformedLengths(t *testing.T) {
	h := &recordingStmtHandler{}
	c := &Conn{h: h, stmts: map[uint32]*Stmt{1: newTestStmt(2)}}
	types := []byte{mysql.MYSQL_TYPE_TIME, 0, mysql.MYSQL_TYPE_LONG, 0}
	for _, value := range [][]byte{{}, {1, 1, 0, 0, 0, 2, 3, 4}, {0, 1, 0, 0, 0, 2, 3, 4, 0x78, 0xe0, 1, 0}} {
		packet := append([]byte{byte(len(value))}, value...)
		packet = append(packet, 7, 0, 0, 0)
		if _, err := c.handleStmtExecute(executePacket(1, 0, types, packet)); err != nil {
			t.Fatalf("TIME %v: %v", value, err)
		}
		if !reflect.DeepEqual(h.args, []any{mysql.TypedBytes{Type: mysql.MYSQL_TYPE_TIME, Bytes: value}, int32(7)}) {
			t.Fatalf("TIME %v: %#v", value, h.args)
		}
	}
	for _, value := range [][]byte{{4, 0, 0, 0, 0, 7, 0, 0, 0}, {12, 1, 0, 0}} {
		if _, err := c.handleStmtExecute(executePacket(1, 0, types, value)); err == nil {
			t.Fatalf("accepted malformed TIME %v", value)
		}
	}
}

func TestStmtExecuteLongDataAndReset(t *testing.T) {
	h := &recordingStmtHandler{}
	c := &Conn{h: h, stmts: map[uint32]*Stmt{1: newTestStmt(2)}}
	send := func(fragment string) {
		t.Helper()
		data := make([]byte, 6)
		binary.LittleEndian.PutUint32(data, 1)
		if err := c.handleStmtSendLongData(append(data, fragment...)); err != nil {
			t.Fatal(err)
		}
	}
	send("ab")
	send("cd")
	// As in MO, long data and NULL need no cached type and long data wins
	// over the corresponding NULL bit.
	if _, err := c.handleStmtExecute(executePacket(1, 3, nil, nil)); err != nil {
		t.Fatal(err)
	}
	if !reflect.DeepEqual(h.args, []any{[]byte("abcd"), nil}) {
		t.Fatalf("fragmented long data: %#v", h.args)
	}
	send("first")
	h.fail = true
	types := []byte{mysql.MYSQL_TYPE_VAR_STRING, 0, mysql.MYSQL_TYPE_LONG, 0}
	if _, err := c.handleStmtExecute(executePacket(1, 0, types, []byte{7, 0, 0, 0})); err == nil {
		t.Fatal("synthetic failure not returned")
	}
	h.fail = false
	if _, err := c.handleStmtExecute(executePacket(1, 0, nil, []byte{8, 0, 0, 0})); err != nil {
		t.Fatal(err)
	}
	if !reflect.DeepEqual(h.args, []any{[]byte("first"), int32(8)}) {
		t.Fatalf("failed execution lost long data or cached types: %#v", h.args)
	}
	send("discarded")
	if _, err := c.handleStmtReset([]byte{1, 0, 0, 0}); err != nil {
		t.Fatal(err)
	}
	if _, err := c.handleStmtExecute(executePacket(1, 0, nil, []byte{2, 'o', 'k', 9, 0, 0, 0})); err != nil {
		t.Fatal(err)
	}
	if !reflect.DeepEqual(h.args, []any{mysql.TypedBytes{Type: mysql.MYSQL_TYPE_VAR_STRING, Bytes: []byte("ok")}, int32(9)}) {
		t.Fatalf("reset did not discard long data or retain types: %#v", h.args)
	}
}
