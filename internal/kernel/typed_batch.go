package kernel

/*
#include "mors.h"
*/
import "C"

import (
	"bytes"
	"context"
	"encoding/binary"
	"encoding/json"
	"errors"
	"fmt"
	"math"
	"runtime"
	"strconv"
	"strings"
	"unicode/utf8"
	"unsafe"
)

type typedWireReader struct{ b []byte }

// Materialized results are an owned Go representation. Streaming callbacks do
// not use this budget because their frame slices die after the callback.
const (
	maxMaterializedResultBytes = 256 * 1024 * 1024
)

type materializedBudget struct {
	bytes         int64
	rows          int64
	cells         int64
	outerCapacity int64
}

func estimateMaterializedRows(rows [][]Cell) (int64, int64) {
	var bytes, cells int64
	bytes += int64(cap(rows)) * int64(unsafe.Sizeof([]Cell{}))
	for _, row := range rows {
		bytes += int64(cap(row)) * int64(unsafe.Sizeof(Cell{}))
		cells += int64(len(row))
		for _, cell := range row {
			bytes += int64(cap(cell.Value))
		}
	}
	return bytes, cells
}

func (b *materializedBudget) admitReply(reply *Reply) error {
	bytes, cells := estimateMaterializedRows(reply.Rows)
	if bytes > maxMaterializedResultBytes {
		return &Error{1037, "HY001", "materialized result exceeds 256 MiB budget"}
	}
	b.bytes, b.rows, b.cells = bytes, int64(len(reply.Rows)), cells
	b.outerCapacity = int64(cap(reply.Rows))
	return nil
}

func (b *materializedBudget) appendReply(reply *Reply, next Reply) error {
	incoming, incomingCells := estimateMaterializedRows(next.Rows)
	incomingOuter := int64(cap(next.Rows)) * int64(unsafe.Sizeof([]Cell{}))
	rows := int64(len(reply.Rows) + len(next.Rows))
	oldOuter := b.outerCapacity * int64(unsafe.Sizeof([]Cell{}))
	newCapacity := cap(reply.Rows)
	if rows > int64(newCapacity) {
		newCapacity = max(int(rows), max(1, newCapacity*2))
	}
	newOuter := int64(newCapacity) * int64(unsafe.Sizeof([]Cell{}))
	// The decoded frame and a replacement outer slice coexist before the old
	// slice becomes unreachable. The incoming outer slice is discarded after
	// its rows are appended, while each row and Cell backing array is retained.
	peak := b.bytes + incoming
	if rows > int64(cap(reply.Rows)) {
		peak += newOuter
	}
	if peak > maxMaterializedResultBytes {
		return &Error{1037, "HY001", "materialized result exceeds 256 MiB budget"}
	}
	if rows > int64(cap(reply.Rows)) {
		grown := make([][]Cell, len(reply.Rows), newCapacity)
		copy(grown, reply.Rows)
		reply.Rows = grown
	}
	reply.Rows = append(reply.Rows, next.Rows...)
	actualOuter := int64(cap(reply.Rows)) * int64(unsafe.Sizeof([]Cell{}))
	b.bytes = b.bytes - oldOuter + actualOuter + incoming - incomingOuter
	b.rows = rows
	b.cells += incomingCells
	b.outerCapacity = int64(cap(reply.Rows))
	return nil
}

func (b *materializedBudget) admitTypedBatch(batch *TypedBatch) error {
	rows := int64(batch.RowCount)
	cells := rows * int64(len(batch.Columns))
	var payload, expanded int64
	for _, column := range batch.Columns {
		payload += int64(len(column.Payload))
		nonNull := rows - int64(countNulls(column.Nulls, batch.RowCount))
		switch {
		case column.Kind == 11:
			// Binary values become a JSON byte array. Three decimal digits and
			// one separator cover every input byte.
			expanded += int64(len(column.Payload))*4 + nonNull*2
		case column.Kind >= 12:
			// Charge the actual formatter output and delimiters. A generic
			// decimal worst case rejects ordinary zero vectors even though
			// their wire and JSON work sets are small.
			elements := int(column.Dimension)
			elementBytes := 4
			if column.Kind == 13 {
				elementBytes = 8
			}
			for row := 0; row < batch.RowCount; row++ {
				if column.IsNull(row) {
					continue
				}
				raw := column.At(row)
				expanded += 2 + int64(max(0, elements-1)*2)
				for offset := 0; offset < len(raw); offset += elementBytes {
					if column.Kind == 12 {
						expanded += int64(len(formatTypedFloat32JSON(math.Float32frombits(binary.LittleEndian.Uint32(raw[offset:])))))
					} else {
						expanded += int64(len(formatTypedFloatJSON(math.Float64frombits(binary.LittleEndian.Uint64(raw[offset:])))))
					}
				}
			}
		case column.Kind >= 4 && column.Kind != 8:
			// encoding/json escapes valid UTF-8 control data by at most six
			// bytes per source byte.
			expanded += int64(len(column.Payload))*6 + nonNull*2
		default:
			expanded += nonNull * 24
		}
	}
	// The raw frame, Cell arrays and JSON value bytes coexist while decoding.
	upper := b.bytes + payload + rows*int64(unsafe.Sizeof([]Cell{})) +
		cells*int64(unsafe.Sizeof(Cell{})) + expanded
	if upper > maxMaterializedResultBytes {
		return &Error{1037, "HY001", "materialized result exceeds 256 MiB budget"}
	}
	return nil
}

func countNulls(bitmap []byte, rows int) int {
	count := 0
	for i := 0; i < rows; i++ {
		if bitmap[i/8]&(1<<uint(i%8)) != 0 {
			count++
		}
	}
	return count
}

func (r *typedWireReader) take(n int) ([]byte, error) {
	if n < 0 || n > len(r.b) {
		return nil, errors.New("truncated typed frame")
	}
	v := r.b[:n]
	r.b = r.b[n:]
	return v, nil
}
func (r *typedWireReader) u8() (byte, error) {
	v, e := r.take(1)
	if e != nil {
		return 0, e
	}
	return v[0], nil
}
func (r *typedWireReader) u16() (uint16, error) {
	v, e := r.take(2)
	if e != nil {
		return 0, e
	}
	return binary.LittleEndian.Uint16(v), nil
}
func (r *typedWireReader) u32() (uint32, error) {
	v, e := r.take(4)
	if e != nil {
		return 0, e
	}
	return binary.LittleEndian.Uint32(v), nil
}
func (r *typedWireReader) u64() (uint64, error) {
	v, e := r.take(8)
	if e != nil {
		return 0, e
	}
	return binary.LittleEndian.Uint64(v), nil
}

func nativeBytes(request any) ([]byte, error) {
	in, err := json.Marshal(request)
	if err != nil {
		return nil, err
	}
	return nativeRequest(in)
}

func nativeRequest(in []byte) ([]byte, error) {
	if len(in) == 0 {
		return nil, errors.New("empty native request")
	}
	if len(in) > MaxNativeRequestBytes {
		return nil, &Error{1037, "HY001", "native request exceeds 8 MiB"}
	}
	b := C.mors_call((*C.uint8_t)(unsafe.Pointer(&in[0])), C.uint64_t(len(in)))
	runtime.KeepAlive(in)
	if b.status != 0 {
		return nil, errors.New("native response allocation failed")
	}
	defer C.mors_buffer_free(b.token)
	if b.data == nil || b.struct_size != C.sizeof_MorsBuffer || b.len > MaxResultBytes {
		return nil, errors.New("invalid native response layout or size")
	}
	return C.GoBytes(unsafe.Pointer(b.data), C.int(b.len)), nil
}
func nativeError(data []byte) error {
	if bytes.HasPrefix(data, []byte("MORSBCH1")) {
		return nil
	}
	var envelope struct {
		Error *Error `json:"error"`
	}
	if json.Unmarshal(data, &envelope) == nil && envelope.Error != nil {
		return envelope.Error
	}
	return nil
}
func typedHeaderMinimal(b []byte) (byte, typedWireReader, error) {
	if len(b) < 49 || string(b[:8]) != "MORSBCH1" || binary.LittleEndian.Uint16(b[8:10]) != 1 {
		return 0, typedWireReader{}, errors.New("invalid typed frame")
	}
	if b[10] < 1 || b[10] > 6 || binary.LittleEndian.Uint32(b[11:15]) != []uint32{0, 21, 16, 11, 3, 3, 3}[b[10]] || binary.LittleEndian.Uint16(b[15:17]) != 49 || binary.LittleEndian.Uint64(b[17:25]) != uint64(len(b)) || len(b) > 8*1024*1024 {
		return 0, typedWireReader{}, errors.New("invalid typed frame length")
	}
	if binary.LittleEndian.Uint64(b[25:33]) != 7 || binary.LittleEndian.Uint64(b[33:41]) != 9 {
		return 0, typedWireReader{}, errors.New("invalid typed frame identity")
	}
	return b[10], typedWireReader{b: b[49:]}, nil
}
func typedSequence(b []byte) uint64 { return binary.LittleEndian.Uint64(b[41:49]) }
func typedCall(ctx context.Context, handle uint64, request map[string]any) (out Reply, err error) {
	request["handle"] = handle
	out.Autocommit = true
	started := false
	defer func() {
		if err != nil && started {
			_, _ = nativeBytes(map[string]any{"op": "reset_cancel", "handle": handle})
		}
	}()
	if err = ctx.Err(); err != nil {
		return out, err
	}
	data, e := nativeBytes(request)
	if e != nil {
		return out, e
	}
	started = true
	if ne := nativeError(data); ne != nil {
		return out, ne
	}
	return consumeTyped(ctx, handle, request, data, nil)
}

type streamCallbacks struct {
	used   bool
	schema func([]Column) error
	batch  func(*TypedBatch) error
	json   func(Reply) error
}

func consumeTyped(ctx context.Context, handle uint64, request map[string]any, data []byte, stream *streamCallbacks) (out Reply, err error) {
	typ, r, e := typedHeaderMinimal(data)
	if e != nil {
		return out, e
	}
	if typ != 1 {
		return out, errors.New("typed schema frame required")
	}
	if typedSequence(data) != 0 {
		return out, errors.New("typed schema sequence mismatch")
	}
	wireKinds, e := decodeTypedSchema(&out, &r)
	if e != nil {
		return out, e
	}
	if stream != nil {
		if e = stream.schema(out.Columns); e != nil {
			return out, e
		}
	}
	fetch := fetchRequest(handle)
	expectedSequence := uint64(1)
	statusSeen := false
	var materialized materializedBudget
	for {
		if err = ctx.Err(); err != nil {
			return out, err
		}
		data, e = nativeRequest(fetch)
		if e != nil {
			return out, e
		}
		if ne := nativeError(data); ne != nil {
			return out, ne
		}
		typ, r, e = typedHeaderMinimal(data)
		if e != nil {
			return out, e
		}
		if typedSequence(data) != expectedSequence {
			return out, errors.New("typed frame sequence mismatch")
		}
		if typ == 4 {
			code, err := r.u16()
			if err != nil {
				return out, err
			}
			stateBytes, err := r.take(5)
			if err != nil {
				return out, err
			}
			msgLen, err := r.u32()
			if err != nil {
				return out, err
			}
			msgBytes, err := r.take(int(msgLen))
			if err != nil || len(r.b) != 0 {
				return out, errors.New("invalid typed ERROR frame")
			}
			return out, &Error{Code: code, State: string(stateBytes), Message: string(msgBytes)}
		}
		if typ == 5 {
			if !statusSeen {
				return out, errors.New("typed END before STATUS")
			}
			if len(r.b) != 0 {
				return out, errors.New("typed END trailing bytes")
			}
			break
		}
		if typ == 3 {
			if statusSeen {
				return out, errors.New("duplicate typed STATUS")
			}
			if len(r.b) != 26 {
				return out, errors.New("invalid typed STATUS length")
			}
			out.Affected, e = r.u64()
			if e != nil {
				return out, e
			}
			out.InsertID, e = r.u64()
			if e != nil {
				return out, e
			}
			inTx, e := r.u8()
			if e != nil || inTx > 1 {
				return out, errors.New("invalid typed in_transaction")
			}
			auto, e := r.u8()
			if e != nil || auto > 1 {
				return out, errors.New("invalid typed autocommit")
			}
			out.InTransaction = inTx == 1
			out.Autocommit = auto == 1
			out.WaitTimeout, e = r.u64()
			if e != nil {
				return out, e
			}
			if len(r.b) != 0 {
				return out, errors.New("typed STATUS trailing bytes")
			}
			statusSeen = true
			expectedSequence++
			continue
		}
		if statusSeen {
			return out, errors.New("typed BATCH after STATUS")
		}
		if typ != 2 {
			return out, fmt.Errorf("unexpected typed frame type %d", typ)
		}
		if stream == nil {
			e = decodeTypedBatchWithBudget(&out, wireKinds, &r, &materialized)
		} else {
			var batch TypedBatch
			if e = decodeTypedBatchView(&out, wireKinds, &r, &batch); e == nil {
				e = stream.batch(&batch)
			}
		}
		if e != nil {
			return out, e
		}
		expectedSequence++
	}
	if params, ok := request["params"].([]Cell); ok {
		out.Parameters = len(params)
	}
	if stream == nil && out.Rows == nil {
		// The JSON result represents zero rows as an empty array.
		out.Rows = [][]Cell{}
	}
	return out, nil
}
func decodeTypedSchema(out *Reply, r *typedWireReader) ([]byte, error) {
	count, e := r.u32()
	if e != nil || count == 0 || count > 4096 {
		return nil, errors.New("invalid typed schema count")
	}
	out.Columns = make([]Column, int(count))
	wireKinds := make([]byte, int(count))
	for i := 0; i < int(count); i++ {
		ord, e := r.u16()
		if e != nil {
			return nil, e
		}
		kind, e := r.u8()
		if e != nil {
			return nil, e
		}
		width, e := r.u32()
		if e != nil {
			return nil, e
		}
		scale, e := r.u8()
		if e != nil {
			return nil, e
		}
		dim, e := r.u32()
		if e != nil {
			return nil, e
		}
		ln, e := r.u16()
		if e != nil || ln > 1024 {
			return nil, errors.New("invalid typed column name length")
		}
		nameBytes, e := r.take(int(ln))
		if e != nil {
			return nil, e
		}
		if int(ord) != i {
			return nil, errors.New("typed schema ordinal mismatch")
		}
		c := Column{Name: string(nameBytes), Dimension: dim}
		switch kind {
		case 1, 2, 3:
			if scale != 0 || dim != 0 {
				return nil, errors.New("typed fixed metadata")
			}
			c.Kind, e = typedFixedKind(kind, width)
			if e != nil {
				return nil, e
			}
		case 4, 5, 6, 7, 8, 11:
			if dim != 0 {
				return nil, errors.New("unexpected typed dimension")
			}
			precision := uint32(scale)
			switch kind {
			case 4:
				if width < 1 || width > 76 || precision > width {
					return nil, errors.New("invalid typed decimal metadata")
				}
				c.Kind, c.Length, c.Scale = "decimal", &width, &precision
			case 5:
				if width != 0 || scale != 0 {
					return nil, errors.New("invalid typed date metadata")
				}
				c.Kind = "date"
			case 6, 7, 8:
				if width != 0 || scale > 6 {
					return nil, errors.New("invalid typed temporal metadata")
				}
				c.Kind, c.Scale = [...]string{"datetime", "timestamp", "time"}[kind-6], &precision
			case 11:
				if scale > 3 || (scale&1 == 0 && width != 0) {
					return nil, errors.New("invalid typed binary metadata")
				}
				if scale >= 2 {
					if width > math.MaxUint32/3 {
						return nil, errors.New("invalid typed blob metadata")
					}
					c.Kind = "blob"
				} else {
					if width > 65535 {
						return nil, errors.New("invalid typed binary metadata")
					}
					c.Kind = "binary"
				}
				if scale&1 != 0 {
					c.Length = &width
				}
			}
		case 9:
			if dim != 0 || scale > 5 || (scale&1 == 0 && width != 0) {
				return nil, errors.New("invalid typed string metadata")
			}
			c.Kind = "varchar"
			if scale >= 4 {
				if width > 255 {
					return nil, errors.New("invalid typed char metadata")
				}
				c.Kind = "char"
			} else if scale >= 2 {
				c.Kind = "text"
			}
			if scale&1 != 0 {
				c.Length = &width
			}
		case 10:
			if width != 0 || scale != 0 || dim != 0 {
				return nil, errors.New("invalid typed JSON metadata")
			}
			c.Kind = "json"
		case 12, 13:
			if width != 0 || scale != 0 || dim < 1 || dim > 4096 {
				return nil, errors.New("invalid typed vector metadata")
			}
			c.Kind = "vector"
		default:
			return nil, fmt.Errorf("unsupported typed kind %d", kind)
		}
		out.Columns[i] = c
		wireKinds[i] = kind
	}
	if len(r.b) != 0 {
		return nil, errors.New("typed schema trailing bytes")
	}
	return wireKinds, nil
}

func decodeTypedBatch(out *Reply, wireKinds []byte, r *typedWireReader) error {
	var materialized materializedBudget
	return decodeTypedBatchWithBudget(out, wireKinds, r, &materialized)
}

func decodeTypedBatchWithBudget(out *Reply, wireKinds []byte, r *typedWireReader, materialized *materializedBudget) error {
	var batch TypedBatch
	if err := decodeTypedBatchView(out, wireKinds, r, &batch); err != nil {
		return err
	}
	if err := materialized.admitTypedBatch(&batch); err != nil {
		return err
	}
	batchRows := make([][]Cell, 0, batch.RowCount)
	for i := 0; i < batch.RowCount; i++ {
		vals := make([]Cell, len(batch.Columns))
		for j := range batch.Columns {
			c := &batch.Columns[j]
			if c.IsNull(i) {
				vals[j] = Cell{Type: "null"}
				continue
			}
			raw := c.Next(i)
			switch {
			case c.Kind >= 12:
				vals[j] = typedVectorCell(c.Kind, raw)
			case c.OffsetBytes != nil:
				vals[j] = typedVariableCell(out.Columns[j], raw)
			default:
				vals[j] = typedFixedCell(out.Columns[j], binary.LittleEndian.Uint64(raw))
			}
		}
		batchRows = append(batchRows, vals)
	}
	return materialized.appendReply(out, Reply{Rows: batchRows})
}

// TypedBatch borrows a validated frame for the duration of the callback.
type TypedBatch struct {
	RowCount int
	Columns  []TypedColumn
}
type TypedColumn struct {
	Kind                        byte
	Dimension                   uint32
	Nulls, OffsetBytes, Payload []byte
	width, cursor               int
	fixedOffsets                []int
}

func (c *TypedColumn) IsNull(i int) bool   { return c.Nulls[i/8]&(1<<uint(i%8)) != 0 }
func (c *TypedColumn) offset(i int) uint32 { return binary.LittleEndian.Uint32(c.OffsetBytes[i*4:]) }

// Next is called once per non-NULL value in ascending row order.
func (c *TypedColumn) Next(i int) []byte {
	if c.OffsetBytes != nil {
		return c.At(i)
	}
	start := c.cursor
	c.cursor += c.width
	return c.Payload[start:c.cursor]
}

// At returns a validated value without changing the streaming cursor.
func (c *TypedColumn) At(i int) []byte {
	if c.OffsetBytes != nil {
		return c.Payload[c.offset(i):c.offset(i+1)]
	}
	start := c.fixedOffsets[i]
	return c.Payload[start : start+c.width]
}
func decodeTypedBatchView(out *Reply, wireKinds []byte, r *typedWireReader, batch *TypedBatch) error {
	rawRows, e := r.u32()
	if e != nil {
		return e
	}
	rawCols, e := r.u32()
	if e != nil {
		return e
	}
	if rawRows > 1048576 || rawCols > 4096 || uint64(rawRows)*uint64(rawCols) > 1048576 || int(rawCols) != len(out.Columns) || len(wireKinds) != len(out.Columns) {
		return errors.New("invalid typed batch shape")
	}
	rows := int(rawRows)
	cols := int(rawCols)
	batch.RowCount = rows
	batch.Columns = make([]TypedColumn, cols)
	for c := 0; c < cols; c++ {
		kind, e := r.u8()
		if e != nil {
			return e
		}
		dim, e := r.u32()
		if e != nil {
			return e
		}
		if dim != uint32(out.Columns[c].Dimension) {
			return errors.New("typed batch schema mismatch")
		}
		if kind != wireKinds[c] {
			return errors.New("typed batch kind mismatch")
		}
		bitmapN, e := r.u32()
		if e != nil {
			return e
		}
		if bitmapN != uint32((rows+7)/8) {
			return errors.New("invalid typed bitmap length")
		}
		bitmap, e := r.take(int(bitmapN))
		if e != nil {
			return e
		}
		if rows%8 != 0 && bitmap[len(bitmap)-1]>>(rows%8) != 0 {
			return errors.New("invalid typed bitmap")
		}
		payloadN, e := r.u64()
		if e != nil || payloadN > 4*1024*1024 {
			return errors.New("invalid typed payload length")
		}
		v := &batch.Columns[c]
		*v = TypedColumn{Kind: kind, Dimension: dim, Nulls: bitmap}
		vector := kind == 12 || kind == 13
		fixed := kind <= 3 || kind == 8 || vector
		rowBytes := uint64(8)
		switch kind {
		case 12:
			rowBytes = uint64(dim) * 4
		case 13:
			rowBytes = uint64(dim) * 8
		}
		if !fixed {
			v.OffsetBytes, e = r.take((rows + 1) * 4)
			if e != nil {
				return e
			}
			if v.offset(0) != 0 || uint64(v.offset(rows)) != payloadN {
				return errors.New("invalid typed offset bounds")
			}
			for i := 0; i < rows; i++ {
				a, b := v.offset(i), v.offset(i+1)
				if a > b || v.IsNull(i) && a != b {
					return errors.New("invalid typed offset")
				}
			}
		}
		payload, e := r.take(int(payloadN))
		if e != nil {
			return e
		}
		if fixed {
			nonnull := 0
			for i := 0; i < rows; i++ {
				if bitmap[i/8]&(1<<uint(i%8)) == 0 {
					nonnull++
				}
			}
			// The bounded row count and u32 dimension keep this product in uint64.
			if uint64(nonnull)*rowBytes != payloadN {
				return errors.New("typed fixed payload mismatch")
			}
		}
		v.Payload = payload
		v.width = int(rowBytes)
		if fixed {
			v.fixedOffsets = make([]int, rows)
			nonNull := 0
			for i := 0; i < rows; i++ {
				v.fixedOffsets[i] = nonNull * v.width
				if !v.IsNull(i) {
					nonNull++
				}
			}
		}
		for i := 0; i < rows; i++ {
			if v.IsNull(i) {
				continue
			}
			raw := v.Next(i)
			if e = validateTypedValue(out.Columns[c], kind, raw); e != nil {
				return e
			}
		}
		v.cursor = 0
	}
	if len(r.b) != 0 {
		return errors.New("typed batch trailing bytes")
	}

	return nil
}

func typedVectorCell(kind byte, data []byte) Cell {
	cellType, elemSize := "vector", 4
	if kind == 13 {
		cellType, elemSize = "vector64", 8
	}
	raw := []byte{'['}
	for i := 0; i < len(data); i += elemSize {
		if i != 0 {
			raw = append(raw, ',')
		}
		if kind == 12 {
			v := math.Float32frombits(binary.LittleEndian.Uint32(data[i:]))

			raw = append(raw, formatTypedFloat32JSON(v)...)
		} else {
			v := math.Float64frombits(binary.LittleEndian.Uint64(data[i:]))

			raw = append(raw, formatTypedFloatJSON(v)...)
		}
	}
	return Cell{Type: cellType, Value: append(raw, ']')}
}

func typedVariableCell(c Column, b []byte) Cell {
	if c.Kind == "binary" || c.Kind == "blob" {
		raw := make([]byte, 1, 2+4*len(b))
		raw[0] = '['
		for i, v := range b {
			if i > 0 {
				raw = append(raw, ',')
			}
			raw = strconv.AppendUint(raw, uint64(v), 10)
		}
		return Cell{Type: "binary", Value: append(raw, ']')}
	}
	ct := c.Kind
	if ct == "varchar" || ct == "char" {
		ct = "text"
	} else if ct == "datetime" {
		ct = "date_time"
	}
	return Cell{Type: ct, Value: typedJSONString(b)}
}

// Retained replies own their JSON bytes. Delegate escaping and non-ASCII
// handling (including U+2028/U+2029) to encoding/json as before.
func typedJSONString(b []byte) json.RawMessage {
	for _, c := range b {
		if c < ' ' || c >= utf8.RuneSelf || c == '"' || c == '\\' || c == '<' || c == '>' || c == '&' {
			raw, _ := json.Marshal(string(b))
			return raw
		}
	}
	raw := make([]byte, len(b)+2)
	raw[0], raw[len(raw)-1] = '"', '"'
	copy(raw[1:], b)
	return raw
}
func typedFixedKind(kind byte, width uint32) (string, error) {
	switch kind {
	case 1:
		switch width {
		case 0:
			return "int", nil
		case 1:
			return "boolean", nil
		case 8, 16, 24, 32, 64:
			return "int" + strconv.Itoa(int(width)), nil
		}
	case 2:
		switch width {
		case 8, 16, 32, 64:
			return "uint" + strconv.Itoa(int(width)), nil
		}
	case 3:
		switch width {
		case 32:
			return "float32", nil
		case 64:
			return "float", nil
		}
	}
	return "", fmt.Errorf("invalid typed kind %d width %d", kind, width)
}

func typedFixedCell(col Column, bits uint64) Cell {
	switch col.Kind {
	case "time":
		return Cell{Type: "time", Value: strconv.AppendInt(nil, int64(bits), 10)}
	case "uint64":
		return Cell{Type: "uint", Value: strconv.AppendUint(nil, bits, 10)}
	case "float", "float32":
		return Cell{Type: "float", Value: formatTypedFloatJSON(math.Float64frombits(bits))}
	}
	return Cell{Type: "int", Value: strconv.AppendInt(nil, int64(bits), 10)}
}
func validateTypedValue(col Column, k byte, b []byte) error {
	if k >= 12 {
		for len(b) > 0 {
			var f float64
			if k == 12 {
				f = float64(math.Float32frombits(binary.LittleEndian.Uint32(b)))
				b = b[4:]
			} else {
				f = math.Float64frombits(binary.LittleEndian.Uint64(b))
				b = b[8:]
			}
			if math.IsInf(f, 0) || math.IsNaN(f) {
				return errors.New("non-finite typed vector element")
			}
		}
		return nil
	}
	if k >= 4 && k != 8 {
		if k == 11 {
			return nil
		}
		if !utf8.Valid(b) {
			return errors.New("invalid typed UTF-8")
		}
		switch k {
		case 4:
			whole, frac, dot := bytes.Cut(bytes.TrimPrefix(b, []byte("-")), []byte("."))
			if col.Scale == nil || col.Length == nil || *col.Scale > *col.Length || len(whole) == 0 || dot && len(frac) == 0 || len(frac) > int(*col.Scale) {
				return errors.New("invalid typed decimal precision")
			}
			for _, part := range [][]byte{whole, frac} {
				for _, d := range part {
					if d < '0' || d > '9' {
						return errors.New("invalid typed decimal digit")
					}
				}
			}
		case 5, 6, 7:
			if !ValidCalendar(b, col.Scale) {
				return errors.New("invalid typed calendar")
			}
		case 10:
			if !json.Valid(b) {
				return errors.New("invalid typed JSON")
			}
		}
		return nil
	}
	bits := binary.LittleEndian.Uint64(b)
	kind := col.Kind
	switch kind {
	case "time":
		const maxTime int64 = (2562047787*3600+59*60+59)*1000000 + 999999
		v := int64(bits)
		if col.Scale == nil || *col.Scale > 6 || v < -maxTime || v > maxTime || v%int64(math.Pow10(6-int(*col.Scale))) != 0 {
			return errors.New("invalid typed time")
		}
		return nil
	case "uint64":
		return nil
	case "float", "float32":
		v := math.Float64frombits(bits)
		if math.IsNaN(v) || math.IsInf(v, 0) || kind == "float32" && float64(float32(v)) != v {
			return errors.New("invalid typed float")
		}
		return nil
	}
	n := int64(bits)
	if kind == "int8" && int64(int8(n)) != n || kind == "int16" && int64(int16(n)) != n || kind == "int32" && int64(int32(n)) != n {
		return fmt.Errorf("invalid typed %s", kind)
	}
	if kind == "boolean" && bits > 1 || kind == "uint8" && bits > math.MaxUint8 || kind == "uint16" && bits > math.MaxUint16 || kind == "uint32" && bits > math.MaxUint32 {
		return fmt.Errorf("invalid typed %s", kind)
	}
	return nil
}

// ValidCalendar checks a native DATE (nil scale) or DATETIME/TIMESTAMP value.
// The native temporal payload always has six fractional digits.
func ValidCalendar(b []byte, scale *uint32) bool {
	layout := "0000-00-00"
	if scale != nil {
		if *scale > 6 {
			return false
		}
		layout = "0000-00-00 00:00:00.000000"
	}
	if len(b) != len(layout) {
		return false
	}
	for i, d := range b {
		if layout[i] == '0' {
			if d < '0' || d > '9' {
				return false
			}
		} else if d != layout[i] {
			return false
		}
	}
	pair := func(i int) int { return int(b[i]-'0')*10 + int(b[i+1]-'0') }
	y, m, d := pair(0)*100+pair(2), pair(5), pair(8)
	if y == 0 || m < 1 || m > 12 || d < 1 {
		return false
	}
	days := [...]int{0, 31, 28, 31, 30, 31, 30, 31, 31, 30, 31, 30, 31}
	if y%4 == 0 && (y%100 != 0 || y%400 == 0) {
		days[2]++
	}
	if d > days[m] {
		return false
	}
	if scale == nil {
		return true
	}
	for _, v := range b[20+*scale:] {
		if v != '0' {
			return false
		}
	}
	return pair(11) < 24 && pair(14) < 60 && pair(17) < 60
}

// serde_json 1.0.154 uses zmij 1.0.23's f64 fixed exponents -5..15.
// Keep signed zero and integral .0, and strip exponent padding but keep its sign.
func formatTypedFloatJSON(v float64) json.RawMessage {
	a := math.Abs(v)
	return formatTypedFloat(v, 64, a == 0 || a >= 1e-5 && a < 1e16)
}

// Use f32 thresholds and shortest f32 digits. zmij 1.0.23 uses
// fixed exponents -6..12 for f32.
func formatTypedFloat32JSON(v float32) json.RawMessage {
	a := float32(math.Abs(float64(v)))
	return formatTypedFloat(float64(v), 32, a == 0 || a >= 1e-6 && a < 1e13)
}

func formatTypedFloat(v float64, bits int, fixed bool) json.RawMessage {
	if fixed {
		s := strconv.FormatFloat(v, 'f', -1, bits)
		if !strings.Contains(s, ".") {
			s += ".0"
		}
		return json.RawMessage(s)
	}
	s := strconv.FormatFloat(v, 'e', -1, bits)
	if i := strings.IndexByte(s, 'e') + 2; s[i] == '0' {
		s = s[:i] + s[i+1:]
	}
	return json.RawMessage(s)
}
