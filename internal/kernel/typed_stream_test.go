package kernel

import (
	"context"
	"encoding/binary"
	"errors"
	"testing"
)

func (s *Session) resetStreamHits() { s.typedHits.Store(0); s.jsonHits.Store(0) }

func TestTypedStreamLifecycle(t *testing.T) {
	e, err := Open(t.TempDir())
	if err != nil {
		t.Fatal(err)
	}
	defer e.Close()
	s, err := e.NewSession()
	if err != nil {
		t.Fatal(err)
	}
	defer s.Close()
	schema := func([]Column) error { return nil }
	batch := func(*TypedBatch) error { return nil }
	ctx := context.Background()
	sentinel := errors.New("stop")
	for _, stage := range []string{"schema", "batch", "cancel", "complete"} {
		c, cancel := context.WithCancel(ctx)
		var sizes []int
		_, typed, err := s.ExecuteStream(c, "SELECT repeat('x',60000) AS v FROM generate_series(1,100) g", false, nil, func(cols []Column) error {
			if stage == "schema" {
				return sentinel
			}
			return nil
		}, func(b *TypedBatch) error {
			sizes = append(sizes, b.RowCount)
			if stage == "batch" {
				return sentinel
			}
			if stage == "cancel" {
				cancel()
			}
			return nil
		})
		cancel()
		if !typed {
			t.Fatal(stage, err)
		}
		switch stage {
		case "complete":
			if err != nil || len(sizes) != 2 || sizes[0] != 69 || sizes[1] != 31 {
				t.Fatal(err, sizes)
			}
		case "cancel":
			if !errors.Is(err, context.Canceled) || len(sizes) != 1 {
				t.Fatal(err, sizes)
			}
		default:
			if !errors.Is(err, sentinel) {
				t.Fatal(err)
			}
		}
		var reply Reply
		if err = call(map[string]any{"op": "fetch", "handle": s.handle}, &reply); err == nil {
			t.Fatal("pending leaked")
		}
		t.Log(stage, sizes, err)
	}
	next, err := e.NewSession()
	if err != nil {
		t.Fatal(err)
	}
	defer next.Close()
	for _, session := range []*Session{s, next} {
		session.resetStreamHits()
		if _, typed, err := session.ExecuteStream(ctx, "SELECT 1", true, nil, schema, batch); !typed || err != nil {
			t.Fatal(err)
		}
		if _, typed, err := session.ExecuteStream(ctx, "SET wait_timeout=300", false, nil, schema, batch); typed || err != nil {
			t.Fatal(err)
		}
		if a, b := session.StreamHits(); a != 1 || b != 1 {
			t.Fatal(a, b)
		}
	}
	if _, err = s.Execute(ctx, "CREATE TABLE committed(id INT)"); err != nil {
		t.Fatal(err)
	}
	c, cancel := context.WithCancel(ctx)
	r, typed, err := s.ExecuteStream(c, "INSERT INTO committed VALUES (1)", false, nil, schema, batch)
	cancel()
	if err != nil || typed || r.Affected != 1 {
		t.Fatal(err, r)
	}
	r, err = next.Execute(ctx, "SELECT * FROM committed")
	if err != nil || len(r.Rows) != 1 {
		t.Fatal(err, r)
	}
}

func TestTypedStringMetadata(t *testing.T) {
	for _, flag := range []byte{0, 1, 2, 3, 4, 5, 6} {
		for _, w := range []uint32{0, 64, 255, 256, 1024, ^uint32(0)} {
			b := make([]byte, 18)
			b[0], b[6], b[11] = 1, 9, flag
			binary.LittleEndian.PutUint32(b[7:], w)
			var r Reply
			_, err := decodeTypedSchema(&r, &typedWireReader{b: b})
			if flag > 5 || flag%2 == 0 && w != 0 || flag >= 4 && w > 255 {
				if err == nil {
					t.Fatal(flag, w)
				}
				continue
			}
			if err != nil {
				t.Fatal(err)
			}
			c := r.Columns[0]
			wantKind := "varchar"
			if flag >= 4 {
				wantKind = "char"
			} else if flag >= 2 {
				wantKind = "text"
			}
			if c.Kind != wantKind || (c.Length != nil) != (flag%2 == 1) || c.Length != nil && *c.Length != w {
				t.Fatal(c)
			}
		}
	}
	if validateTypedValue(Column{Kind: "json"}, 10, []byte("{")) == nil {
		t.Fatal("invalid JSON")
	}
}

func TestTypedStreamFrameRejection(t *testing.T) {
	for _, kind := range []string{"int8", "int16", "int32"} {
		if validateTypedValue(Column{Kind: kind}, 1, binary.LittleEndian.AppendUint64(nil, 1<<32)) == nil {
			t.Fatal(kind)
		}
	}
	// One JSON column with a single two-byte payload.
	frame := make([]byte, 36)
	frame[0], frame[4], frame[8], frame[13], frame[18], frame[30] = 1, 1, 10, 1, 2, 2
	copy(frame[34:], "{}")
	decode := func(data []byte) error {
		return decodeTypedBatchView(&Reply{Columns: []Column{{Kind: "json"}}}, []byte{10}, &typedWireReader{b: data}, &TypedBatch{})
	}
	if err := decode(frame); err != nil {
		t.Fatal(err)
	}
	for n := range frame {
		if decode(frame[:n]) == nil {
			t.Fatal(n)
		}
	}
	for _, i := range []int{8, 9, 13, 17, 18, 26, 30, 34} {
		bad := append([]byte(nil), frame...)
		bad[i] ^= 1
		if decode(bad) == nil {
			t.Fatal(i)
		}
	}
}
