package kernel

/*
#include "mors.h"
*/
import "C"

import (
	"context"
	"encoding/binary"
	"encoding/json"
	"errors"
	"fmt"
	"math"
	"strconv"
	"strings"
	"time"
	"unicode/utf8"
	"unsafe"
)

type typedWireReader struct{ b []byte }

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
	if len(in) == 0 {
		return nil, errors.New("empty native request")
	}
	b := C.mors_call((*C.uint8_t)(unsafe.Pointer(&in[0])), C.uint64_t(len(in)))
	defer C.mors_buffer_free(b.token)
	if b.status != 0 || b.data == nil {
		return nil, errors.New("native response allocation failed")
	}
	return C.GoBytes(unsafe.Pointer(b.data), C.int(b.len)), nil
}
func nativeError(data []byte) error {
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
func typedCall(ctx context.Context, request map[string]any) (out Reply, err error) {
	out.Autocommit = true
	started := false
	defer func() {
		if err != nil && started {
			_, _ = nativeBytes(map[string]any{"op": "reset_cancel", "handle": request["handle"]})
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
	expectedSequence := uint64(1)
	statusSeen := false
	for {
		if err = ctx.Err(); err != nil {
			return out, err
		}
		data, e = nativeBytes(map[string]any{"op": "fetch", "handle": request["handle"]})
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
		if e = decodeTypedBatch(&out, wireKinds, &r); e != nil {
			return out, e
		}
		expectedSequence++
	}
	if params, ok := request["params"].([]Cell); ok {
		out.Parameters = len(params)
	}
	if out.Rows == nil {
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
				if width > 65535 || scale > 1 || (scale == 0 && width != 0) {
					return nil, errors.New("invalid typed binary metadata")
				}
				c.Kind = "binary"
				if scale == 1 {
					c.Length = &width
				}
			}
		case 9:
			c.Kind = "varchar"
			if width != 0 {
				c.Length = &width
			}
		case 10:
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
	vals := make([][]Cell, rows)
	for i := range vals {
		vals[i] = make([]Cell, cols)
	}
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
		var offsets []uint32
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
			offsets = make([]uint32, rows+1)
			for i := range offsets {
				offsets[i], e = r.u32()
				if e != nil {
					return e
				}
				if i == 0 && offsets[i] != 0 {
					return errors.New("invalid typed first offset")
				}
				if i > 0 && bitmap[(i-1)/8]&(1<<uint((i-1)%8)) != 0 && offsets[i] != offsets[i-1] {
					return errors.New("typed NULL has payload")
				}
				if i > 0 && offsets[i] < offsets[i-1] {
					return errors.New("non-monotonic typed offsets")
				}
			}
			if uint64(offsets[len(offsets)-1]) != payloadN {
				return errors.New("typed offset payload mismatch")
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
		valueIndex := 0
		for i := 0; i < rows; i++ {
			if bitmap[i/8]&(1<<uint(i%8)) != 0 {
				vals[i][c] = Cell{Type: "null"}
				continue
			}
			switch {
			case vector:
				end := valueIndex + int(rowBytes)
				vals[i][c], e = typedVectorCell(kind, payload[valueIndex:end])
				valueIndex = end
			case fixed:
				bits := binary.LittleEndian.Uint64(payload[valueIndex:])
				valueIndex += 8
				vals[i][c], e = typedFixedCell(out.Columns[c], bits)
			default:
				vals[i][c], e = typedVariableCell(out.Columns[c], payload[offsets[i]:offsets[i+1]])
			}
			if e != nil {
				return e
			}
		}
	}
	if len(r.b) != 0 {
		return errors.New("typed batch trailing bytes")
	}
	out.Rows = append(out.Rows, vals...)
	return nil
}

func typedVectorCell(kind byte, data []byte) (Cell, error) {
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
			if math.IsNaN(float64(v)) || math.IsInf(float64(v), 0) {
				return Cell{}, errors.New("non-finite typed vector element")
			}
			raw = append(raw, formatTypedFloat32JSON(v)...)
		} else {
			v := math.Float64frombits(binary.LittleEndian.Uint64(data[i:]))
			if math.IsNaN(v) || math.IsInf(v, 0) {
				return Cell{}, errors.New("non-finite typed vector element")
			}
			raw = append(raw, formatTypedFloatJSON(v)...)
		}
	}
	return Cell{Type: cellType, Value: append(raw, ']')}, nil
}

func typedVariableCell(c Column, b []byte) (Cell, error) {
	if c.Kind == "binary" {
		raw := make([]byte, 1, 2+4*len(b))
		raw[0] = '['
		for i, v := range b {
			if i > 0 {
				raw = append(raw, ',')
			}
			raw = strconv.AppendUint(raw, uint64(v), 10)
		}
		return Cell{Type: "binary", Value: append(raw, ']')}, nil
	}
	if !utf8.Valid(b) {
		return Cell{}, errors.New("invalid typed UTF-8")
	}
	s := string(b)
	ct := c.Kind
	switch ct {
	case "decimal":
		whole, frac, dot := strings.Cut(strings.TrimPrefix(s, "-"), ".")
		if c.Scale == nil || c.Length == nil || *c.Scale > *c.Length || whole == "" || (dot && frac == "") || len(frac) > int(*c.Scale) {
			return Cell{}, errors.New("invalid typed decimal precision")
		}
		for _, part := range []string{whole, frac} {
			for i := 0; i < len(part); i++ {
				if part[i] < '0' || part[i] > '9' {
					return Cell{}, errors.New("invalid typed decimal digit")
				}
			}
		}
	case "date", "datetime", "timestamp":
		layout := time.DateOnly
		if ct != "date" {
			layout = "2006-01-02 15:04:05.000000"
			if c.Scale == nil || *c.Scale > 6 || len(s) != len(layout) || strings.Trim(s[20+*c.Scale:], "0") != "" {
				return Cell{}, errors.New("invalid typed fractional seconds")
			}
			if ct == "datetime" {
				ct = "date_time"
			}
		}
		v, err := time.Parse(layout, s)
		if err != nil || v.Year() < 1 || v.Format(layout) != s {
			return Cell{}, errors.New("invalid typed calendar value")
		}
	case "varchar":
		ct = "text"
	case "text", "json":
	default:
		return Cell{}, errors.New("unsupported typed variable column")
	}
	raw, _ := json.Marshal(s)
	return Cell{Type: ct, Value: raw}, nil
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

func typedFixedCell(col Column, bits uint64) (Cell, error) {
	kind := col.Kind
	switch kind {
	case "time":
		const maxTime int64 = (2562047787*3600+59*60+59)*1000000 + 999999
		v := int64(bits)
		if col.Scale == nil || *col.Scale > 6 || v < -maxTime || v > maxTime || v%int64(math.Pow10(6-int(*col.Scale))) != 0 {
			return Cell{}, errors.New("invalid typed time")
		}
		return Cell{Type: "time", Value: strconv.AppendInt(nil, v, 10)}, nil
	case "uint64":
		return Cell{Type: "uint", Value: strconv.AppendUint(nil, bits, 10)}, nil
	case "float", "float32":
		v := math.Float64frombits(bits)
		if math.IsNaN(v) || math.IsInf(v, 0) || kind == "float32" && float64(float32(v)) != v {
			return Cell{}, errors.New("invalid typed float")
		}
		return Cell{Type: "float", Value: formatTypedFloatJSON(v)}, nil
	}
	if kind == "boolean" && bits > 1 || kind == "uint8" && bits > math.MaxUint8 || kind == "uint16" && bits > math.MaxUint16 || kind == "uint32" && bits > math.MaxUint32 {
		return Cell{}, fmt.Errorf("invalid typed %s", kind)
	}
	return Cell{Type: "int", Value: strconv.AppendInt(nil, int64(bits), 10)}, nil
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
