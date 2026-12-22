package kernel

import (
	"encoding/binary"
	"errors"
	"os"
	"path/filepath"
	"testing"
	"unicode/utf8"
)

const typedMagic = "MORSBCH1"
const typedHeader = 49
const typedMax = 8 * 1024 * 1024

type typedErr string

func (e typedErr) Error() string { return string(e) }
func typedDecode(b []byte, seq, stmt, cursor uint64) error {
	if len(b) < typedHeader {
		return typedErr("truncated")
	}
	if string(b[:8]) != typedMagic {
		return typedErr("magic")
	}
	if binary.LittleEndian.Uint16(b[8:10]) != 1 {
		return typedErr("version")
	}
	if binary.LittleEndian.Uint32(b[11:15]) & ^uint32(0x1f) != 0 {
		return typedErr("flags")
	}
	if b[10] < 1 || b[10] > 6 {
		return typedErr("frame type")
	}
	hl := int(binary.LittleEndian.Uint16(b[15:17]))
	fl := binary.LittleEndian.Uint64(b[17:25])
	if hl < typedHeader || hl > 256 || fl != uint64(len(b)) || fl > typedMax {
		return typedErr("length")
	}
	if binary.LittleEndian.Uint64(b[25:33]) != stmt || binary.LittleEndian.Uint64(b[33:41]) != cursor || binary.LittleEndian.Uint64(b[41:49]) != seq {
		return typedErr("sequence")
	}
	p := b[hl:]
	if (b[10] == 5 || b[10] == 6) && len(p) != 0 {
		return typedErr("length")
	}
	if b[10] == 3 && len(p) != 26 {
		return typedErr("length")
	}
	if len(p) > 4*1024*1024 {
		return typedErr("limit")
	}
	if b[10] == 4 {
		if len(p) < 9 {
			return typedErr("truncated")
		}
		if !utf8.Valid(p[7:]) {
			return typedErr("utf8")
		}
		n := int(binary.LittleEndian.Uint16(p[7:9]))
		if 9+n != len(p) {
			return typedErr("length")
		}
	}
	return nil
}
func typedFrame(typ byte, p []byte, seq uint64) []byte {
	b := make([]byte, typedHeader+len(p))
	copy(b, typedMagic)
	binary.LittleEndian.PutUint16(b[8:10], 1)
	b[10] = typ
	binary.LittleEndian.PutUint16(b[15:17], typedHeader)
	binary.LittleEndian.PutUint64(b[17:25], uint64(len(b)))
	binary.LittleEndian.PutUint64(b[25:33], 7)
	binary.LittleEndian.PutUint64(b[33:41], 9)
	binary.LittleEndian.PutUint64(b[41:49], seq)
	copy(b[typedHeader:], p)
	return b
}
func fixture(t *testing.T, name string) []byte {
	t.Helper()
	b, err := os.ReadFile(filepath.Join("..", "..", "testdata", "c09-1a-typed-batch", name+".bin"))
	if err != nil {
		t.Fatal(err)
	}
	return b
}
func TestTypedBatchSharedFixtures(t *testing.T) {
	for _, name := range []string{"end", "batch-int", "batch-mixed", "status", "error"} {
		seq := uint64(0)
		if name == "batch-int" || name == "batch-mixed" {
			seq = 1
		}
		if err := typedDecode(fixture(t, name), seq, 7, 9); err != nil {
			t.Fatalf("%s: %v", name, err)
		}
	}
	for _, name := range []string{"bad-magic", "bad-version", "bad-type", "bad-flags", "bad-length", "bad-sequence", "truncated", "bad-utf8", "trailing"} {
		if err := typedDecode(fixture(t, name), 0, 7, 9); err == nil {
			t.Fatalf("accepted %s", name)
		}
	}
}
func TestTypedBatchErrorUTF8AndReleaseBoundary(t *testing.T) {
	p := []byte{1, 0, 'H', 'Y', '0', '0', '0', 3, 0, 'x', 'y', 'z'}
	if err := typedDecode(typedFrame(4, p, 0), 0, 7, 9); err != nil {
		t.Fatal(err)
	}
	p[9] = 0xff
	if err := typedDecode(typedFrame(4, p, 0), 0, 7, 9); err == nil || errors.Is(err, nil) {
		t.Fatal("accepted invalid utf8")
	}
}
