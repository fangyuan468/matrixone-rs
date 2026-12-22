package kernel

import (
	"bytes"
	"encoding/binary"
	"encoding/hex"
	"encoding/json"
	"fmt"
	"math"
	"os"
	"path/filepath"
	"reflect"
	"testing"
	"unicode/utf8"
)

const typedMagic = "MORSBCH1"
const typedHeader = 49
const typedMax = 8 * 1024 * 1024
const typedFieldMax = 4 * 1024 * 1024

type typedErr string

func (e typedErr) Error() string { return string(e) }

type typedReader struct{ b []byte }

func (r *typedReader) take(n int) ([]byte, error) {
	if n < 0 || n > len(r.b) {
		return nil, typedErr("truncated")
	}
	v := r.b[:n]
	r.b = r.b[n:]
	return v, nil
}
func (r *typedReader) u8() (byte, error) {
	v, e := r.take(1)
	if e != nil {
		return 0, e
	}
	return v[0], nil
}
func (r *typedReader) u16() (uint16, error) {
	v, e := r.take(2)
	if e != nil {
		return 0, e
	}
	return binary.LittleEndian.Uint16(v), nil
}
func (r *typedReader) u32() (uint32, error) {
	v, e := r.take(4)
	if e != nil {
		return 0, e
	}
	return binary.LittleEndian.Uint32(v), nil
}
func (r *typedReader) u64() (uint64, error) {
	v, e := r.take(8)
	if e != nil {
		return 0, e
	}
	return binary.LittleEndian.Uint64(v), nil
}
func (r *typedReader) text(n int) (string, error) {
	v, e := r.take(n)
	if e != nil {
		return "", e
	}
	if !utf8.Valid(v) {
		return "", typedErr("utf8")
	}
	return string(v), nil
}
func typedKind(k byte, dim uint32) error {
	if k > 13 {
		return typedErr("kind")
	}
	if k >= 12 && (dim == 0 || dim > 4096) {
		return typedErr("limit")
	}
	if k < 12 && dim != 0 {
		return typedErr("schema")
	}
	return nil
}
func typedHeaderDecode(b []byte, seq uint64) (typedReader, map[string]any, error) {
	if len(b) < typedHeader {
		return typedReader{}, nil, typedErr("truncated")
	}
	if string(b[:8]) != typedMagic {
		return typedReader{}, nil, typedErr("magic")
	}
	if binary.LittleEndian.Uint16(b[8:10]) != 1 {
		return typedReader{}, nil, typedErr("version")
	}
	t := b[10]
	if t < 1 || t > 6 {
		return typedReader{}, nil, typedErr("type")
	}
	flags := binary.LittleEndian.Uint32(b[11:15])
	expected := []uint32{0, 21, 16, 11, 3, 3, 3}
	if flags != expected[t] {
		return typedReader{}, nil, typedErr("flags")
	}
	if binary.LittleEndian.Uint16(b[15:17]) != typedHeader {
		return typedReader{}, nil, typedErr("length")
	}
	fl := binary.LittleEndian.Uint64(b[17:25])
	if fl > typedMax {
		return typedReader{}, nil, typedErr("limit")
	}
	if fl != uint64(len(b)) {
		return typedReader{}, nil, typedErr("length")
	}
	if binary.LittleEndian.Uint64(b[25:33]) != 7 || binary.LittleEndian.Uint64(b[33:41]) != 9 {
		return typedReader{}, nil, typedErr("identity")
	}
	if binary.LittleEndian.Uint64(b[41:49]) != seq {
		return typedReader{}, nil, typedErr("sequence")
	}
	return typedReader{b[49:]}, map[string]any{"type": int(t), "flags": flags, "statement": uint64(7), "cursor": uint64(9), "sequence": seq}, nil
}
func typedDecodeSemantic(b []byte, seq uint64, schema []map[string]any) (map[string]any, error) {
	r, out, e := typedHeaderDecode(b, seq)
	if e != nil {
		return nil, e
	}
	t := out["type"].(int)
	if len(r.b) > typedFieldMax {
		return nil, typedErr("limit")
	}
	if (t == 5 || t == 6) && len(r.b) != 0 {
		return nil, typedErr("trailing")
	}
	switch t {
	case 1:
		n, e := r.u32()
		if e != nil || n == 0 || n > 4096 {
			return nil, typedErr("limit")
		}
		cols := make([]map[string]any, 0, n)
		for i := uint32(0); i < n; i++ {
			o, e := r.u16()
			if e != nil {
				return nil, e
			}
			k, e := r.u8()
			if e != nil {
				return nil, e
			}
			w, e := r.u32()
			if e != nil {
				return nil, e
			}
			sc, e := r.u8()
			if e != nil {
				return nil, e
			}
			d, e := r.u32()
			if e != nil {
				return nil, e
			}
			if e = typedKind(k, d); e != nil {
				return nil, e
			}
			nl, e := r.u16()
			if e != nil {
				return nil, e
			}
			name, e := r.text(int(nl))
			if e != nil {
				return nil, e
			}
			if uint32(o) != i {
				return nil, typedErr("schema")
			}
			cols = append(cols, map[string]any{"ordinal": int(o), "name": name, "kind": int(k), "width": uint64(w), "scale": int(sc), "dimension": uint64(d)})
		}
		out["schema"] = cols
	case 2:
		rows, e := r.u32()
		if e != nil {
			return nil, e
		}
		count, e := r.u32()
		if e != nil || rows > 1048576 || count > 4096 || uint64(rows)*uint64(count) > 1048576 {
			return nil, typedErr("limit")
		}
		if int(count) != len(schema) {
			return nil, typedErr("schema")
		}
		cols := make([]map[string]any, 0, count)
		for c := uint32(0); c < count; c++ {
			k, e := r.u8()
			if e != nil {
				return nil, e
			}
			d, e := r.u32()
			if e != nil {
				return nil, e
			}
			if e = typedKind(k, d); e != nil {
				return nil, e
			}
			if int(c) >= len(schema) || schema[c]["kind"] != int(k) || schema[c]["dimension"] != uint64(d) {
				return nil, typedErr("schema")
			}
			n, e := r.u32()
			if e != nil || n != (rows+7)/8 {
				return nil, typedErr("bitmap")
			}
			mask, e := r.take(int(n))
			if e != nil {
				return nil, e
			}
			if rows%8 != 0 && mask[len(mask)-1]>>(rows%8) != 0 {
				return nil, typedErr("bitmap")
			}
			dl, e := r.u64()
			if e != nil {
				return nil, e
			}
			if dl > ^uint64(0)-49 {
				return nil, typedErr("overflow")
			}
			if dl > typedFieldMax {
				return nil, typedErr("limit")
			}
			var offsets []uint32
			if k == 4 || k == 5 || k == 6 || k == 7 || k == 9 || k == 10 || k == 11 {
				on, e := r.u32()
				if e != nil || on != rows+1 {
					return nil, typedErr("offset")
				}
				offsets = make([]uint32, on)
				for i := range offsets {
					offsets[i], e = r.u32()
					if e != nil || i > 0 && offsets[i] < offsets[i-1] {
						return nil, typedErr("offset")
					}
				}
				if uint64(offsets[len(offsets)-1]) != dl {
					return nil, typedErr("offset")
				}
			}
			data, e := r.take(int(dl))
			if e != nil {
				return nil, e
			}
			values := []any{}
			nulls := []int{}
			nullCount := 0
			for i := uint32(0); i < rows; i++ {
				if mask[i/8]&(1<<uint(i%8)) != 0 {
					nullCount++
				}
			}
			nonNullTotal := int(rows) - nullCount
			pos := 0
			for i := uint32(0); i < rows; i++ {
				isnull := mask[i/8]&(1<<uint(i%8)) != 0
				if isnull {
					nulls = append(nulls, int(i))
					continue
				}
				width := int(dl)
				if offsets == nil {
					width = typedFixedWidth(k, d)
					nonnull := nonNullTotal
					if width < 0 || uint64(width)*uint64(nonnull) != dl {
						return nil, typedErr("length")
					}
				}
				if offsets != nil {
					width = int(offsets[i+1] - offsets[i])
					pos = int(offsets[i])
				}
				if pos+width > len(data) {
					return nil, typedErr("offset")
				}
				v := data[pos : pos+width]
				pos += width
				switch k {
				case 0:
					return nil, typedErr("kind")
				case 1:
					if len(v) != 8 {
						return nil, typedErr(fmt.Sprintf("length-%d", k))
					}
					values = append(values, int64(binary.LittleEndian.Uint64(v)))
				case 2:
					if len(v) != 8 {
						return nil, typedErr(fmt.Sprintf("length-%d", k))
					}
					values = append(values, binary.LittleEndian.Uint64(v))
				case 3:
					if len(v) != 8 {
						return nil, typedErr(fmt.Sprintf("length-%d", k))
					}
					values = append(values, math.Float64frombits(binary.LittleEndian.Uint64(v)))
				case 8:
					if len(v) != 8 {
						return nil, typedErr(fmt.Sprintf("length-%d", k))
					}
					values = append(values, int64(binary.LittleEndian.Uint64(v)))
				case 12, 13:
					if len(v) != int(d)*map[bool]int{k == 13: 8, k == 12: 4}[true] {
						return nil, typedErr(fmt.Sprintf("length-%d", k))
					}
					a := make([]float64, d)
					for j := range a {
						if k == 12 {
							a[j] = float64(math.Float32frombits(binary.LittleEndian.Uint32(v[j*4:])))
						} else {
							a[j] = math.Float64frombits(binary.LittleEndian.Uint64(v[j*8:]))
						}
					}
					values = append(values, a)
				case 11:
					values = append(values, hex.EncodeToString(v))
				default:
					s, e := typedText(v)
					if e != nil {
						return nil, e
					}
					values = append(values, s)
				}
			}
			cols = append(cols, map[string]any{"kind": int(k), "dimension": uint64(d), "nulls": nulls, "values": values})
		}
		out["rows"] = uint64(rows)
		out["count"] = uint64(count)
		out["columns"] = cols
	case 3:
		a, e := r.u64()
		if e != nil {
			return nil, e
		}
		i, e := r.u64()
		if e != nil {
			return nil, e
		}
		it, e := r.u8()
		if e != nil {
			return nil, e
		}
		ac, e := r.u8()
		if e != nil {
			return nil, e
		}
		if it > 1 || ac > 1 {
			return nil, typedErr("bool")
		}
		w, e := r.u64()
		if e != nil {
			return nil, e
		}
		out["status"] = map[string]any{"affected": a, "insert_id": i, "in_transaction": it == 1, "autocommit": ac == 1, "wait_timeout": w}
	case 4:
		code, e := r.u16()
		if e != nil {
			return nil, e
		}
		st, e := r.take(5)
		if e != nil {
			return nil, e
		}
		if len(st) != 5 {
			return nil, typedErr("SQLSTATE")
		}
		if !validSQLState(st) {
			return nil, typedErr("state")
		}
		n, e := r.u16()
		if e != nil {
			return nil, e
		}
		if n > 4096 {
			return nil, typedErr("limit")
		}
		msg, e := r.text(int(n))
		if e != nil {
			return nil, e
		}
		out["error"] = map[string]any{"code": int(code), "state": string(st), "message": msg}
	}
	if len(r.b) != 0 {
		return nil, typedErr("trailing")
	}
	return out, nil
}
func typedFixedWidth(k byte, dim uint32) int {
	switch k {
	case 0:
		return 0
	case 1, 2, 3, 8:
		return 8
	case 12:
		return int(dim) * 4
	case 13:
		return int(dim) * 8
	default:
		return -1
	}
}
func validSQLState(s []byte) bool {
	if len(s) != 5 {
		return false
	}
	for _, c := range s {
		if !((c >= 'A' && c <= 'Z') || (c >= '0' && c <= '9')) {
			return false
		}
	}
	return true
}
func typedText(v []byte) (string, error) {
	if !utf8.Valid(v) {
		return "", typedErr("utf8")
	}
	return string(v), nil
}
func fixture(t *testing.T, name string) []byte {
	t.Helper()
	b, e := os.ReadFile(filepath.Join("..", "..", "testdata", "c09-1a-typed-batch", name+".bin"))
	if e != nil {
		t.Fatal(e)
	}
	return b
}
func canonical(v any) []byte { b, _ := json.Marshal(v); return b }
func manifest(t *testing.T) []map[string]any {
	t.Helper()
	b, e := os.ReadFile(filepath.Join("..", "..", "testdata", "c09-1a-typed-batch", "manifest.json"))
	if e != nil {
		t.Fatal(e)
	}
	d := json.NewDecoder(bytes.NewReader(b))
	d.UseNumber()
	var x struct {
		Cases []map[string]any `json:"cases"`
	}
	if e = d.Decode(&x); e != nil {
		t.Fatal(e)
	}
	return x.Cases
}
func TestTypedBatchManifestSemanticDecode(t *testing.T) {
	cases := manifest(t)
	if len(cases) != 51 {
		t.Fatalf("manifest cases=%d", len(cases))
	}
	for _, c := range cases {
		name := c["name"].(string)
		raw := fixture(t, name)
		seq := uint64(0)
		if len(raw) > 10 && raw[10] == 2 {
			seq = 1
		}
		var schema []map[string]any
		if sn, _ := c["schema"].(string); sn != "" {
			x, e := typedDecodeSemantic(fixture(t, sn), 0, nil)
			if e != nil {
				t.Fatalf("%s schema: %v", name, e)
			}
			for _, v := range x["schema"].([]map[string]any) {
				schema = append(schema, v)
			}
		}
		got, e := typedDecodeSemantic(raw, seq, schema)
		if want, ok := c["error"].(string); ok {
			if e == nil || string(e.(typedErr)) != want {
				t.Fatalf("%s error got=%v want=%s", name, e, want)
			}
			continue
		}
		if e != nil {
			t.Fatalf("%s: %v", name, e)
		}
		var exp map[string]any
		dexp := json.NewDecoder(bytes.NewReader(canonical(c["expected"])))
		dexp.UseNumber()
		if err := dexp.Decode(&exp); err != nil {
			t.Fatal(err)
		}
		if !reflect.DeepEqual(canonical(got), canonical(exp)) {
			t.Fatalf("%s semantic mismatch\n got %s\nwant %s", name, canonical(got), canonical(exp))
		}
	}
}
func TestTypedBatchDecoderNoPanic(t *testing.T) {
	for _, n := range []string{"truncated", "bad-length", "bad-limit", "short-vector", "overflow"} {
		func() {
			defer func() {
				if r := recover(); r != nil {
					t.Fatalf("%s panic %v", n, r)
				}
			}()
			typedDecodeSemantic(fixture(t, n), 0, nil)
		}()
	}
}
func TestTypedBatchErrorFormatting(t *testing.T) {
	if _, e := typedDecodeSemantic(typedFrame(4, []byte{1, 0, 'H', 'Y', '0', '0', '0', 3, 0, 'x', 'y', 'z'}, 0), 0, nil); e != nil {
		t.Fatal(fmt.Sprint(e))
	}
}
func typedFrame(typ byte, p []byte, seq uint64) []byte {
	b := make([]byte, typedHeader+len(p))
	copy(b, typedMagic)
	binary.LittleEndian.PutUint16(b[8:10], 1)
	b[10] = typ
	flags := []uint32{0, 21, 16, 11, 3, 3, 3}[typ]
	binary.LittleEndian.PutUint32(b[11:15], flags)
	binary.LittleEndian.PutUint16(b[15:17], typedHeader)
	binary.LittleEndian.PutUint64(b[17:25], uint64(len(b)))
	binary.LittleEndian.PutUint64(b[25:33], 7)
	binary.LittleEndian.PutUint64(b[33:41], 9)
	binary.LittleEndian.PutUint64(b[41:49], seq)
	copy(b[49:], p)
	return b
}
