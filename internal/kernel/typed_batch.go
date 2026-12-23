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
	count, e := r.u32()
	if e != nil || count == 0 || count > 4096 {
		return out, errors.New("invalid typed schema count")
	}
	out.Columns = make([]Column, int(count))
	for i := 0; i < int(count); i++ {
		ord, e := r.u16()
		if e != nil {
			return out, e
		}
		kind, e := r.u8()
		if e != nil {
			return out, e
		}
		width, e := r.u32()
		if e != nil {
			return out, e
		}
		_, e = r.u8()
		if e != nil {
			return out, e
		}
		dim, e := r.u32()
		if e != nil {
			return out, e
		}
		ln, e := r.u16()
		if e != nil || ln > 1024 {
			return out, errors.New("invalid typed column name length")
		}
		nameBytes, e := r.take(int(ln))
		if e != nil {
			return out, e
		}
		if int(ord) != i {
			return out, errors.New("typed schema ordinal mismatch")
		}
		c := Column{Name: string(nameBytes), Dimension: dim}
		switch kind {
		case 0:
			c.Kind = "boolean"
		case 1:
			switch width {
			case 8:
				c.Kind = "int8"
			case 16:
				c.Kind = "int16"
			case 24:
				c.Kind = "int24"
			case 32:
				c.Kind = "int32"
			case 64:
				c.Kind = "int64"
			default:
				c.Kind = "int"
			}
		case 9:
			c.Kind = "varchar"
			if width != 0 {
				c.Length = &width
			}
		case 10:
			c.Kind = "json"
		default:
			return out, fmt.Errorf("unsupported typed kind %d", kind)
		}
		out.Columns[i] = c
	}
	if len(r.b) != 0 {
		return out, errors.New("typed schema trailing bytes")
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
		if e = decodeTypedBatch(&out, &r); e != nil {
			return out, e
		}
		expectedSequence++
	}
	if params, ok := request["params"].([]Cell); ok {
		out.Parameters = len(params)
	}
	return out, nil
}
func decodeTypedBatch(out *Reply, r *typedWireReader) error {
	rawRows, e := r.u32()
	if e != nil {
		return e
	}
	rawCols, e := r.u32()
	if e != nil {
		return e
	}
	if rawRows > 1048576 || rawCols > 4096 || uint64(rawRows)*uint64(rawCols) > 1048576 || int(rawCols) != len(out.Columns) {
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
		expectedKind := byte(255)
		switch out.Columns[c].Kind {
		case "boolean":
			expectedKind = 0
		case "int", "int8", "int16", "int24", "int32", "int64":
			expectedKind = 1
		case "varchar", "text":
			expectedKind = 9
		case "json":
			expectedKind = 10
		}
		if kind != expectedKind {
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
		if kind == 9 || kind == 10 {
			offsets = make([]uint32, rows+1)
			for i := range offsets {
				offsets[i], e = r.u32()
				if e != nil {
					return e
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
		if kind == 1 {
			nonnull := 0
			for i := 0; i < rows; i++ {
				if bitmap[i/8]&(1<<uint(i%8)) == 0 {
					nonnull++
				}
			}
			if uint64(nonnull*8) != payloadN {
				return errors.New("typed integer payload mismatch")
			}
		}
		if kind == 0 && payloadN != 0 {
			return errors.New("typed boolean payload mismatch")
		}
		valueIndex := 0
		for i := 0; i < rows; i++ {
			if bitmap[i/8]&(1<<uint(i%8)) != 0 {
				vals[i][c] = Cell{Type: "null"}
				continue
			}
			switch kind {
			case 0:
				return errors.New("non-null boolean is unsupported")
			case 1:
				start := valueIndex * 8
				if start < 0 || start+8 > len(payload) {
					return errors.New("typed integer payload truncated")
				}
				v := int64(binary.LittleEndian.Uint64(payload[start : start+8]))
				valueIndex++
				raw, _ := json.Marshal(v)
				vals[i][c] = Cell{Type: "int", Value: raw}
			case 9, 10:
				s := payload[offsets[i]:offsets[i+1]]
				raw, _ := json.Marshal(string(s))
				ct := "text"
				if kind == 10 {
					ct = "json"
				}
				vals[i][c] = Cell{Type: ct, Value: raw}
			default:
				return fmt.Errorf("unsupported typed batch kind %d", kind)
			}
		}
	}
	if len(r.b) != 0 {
		return errors.New("typed batch trailing bytes")
	}
	out.Rows = append(out.Rows, vals...)
	return nil
}
