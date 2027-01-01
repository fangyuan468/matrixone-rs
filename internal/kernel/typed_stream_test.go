package kernel

import (
	"context"
	"encoding/binary"
	"encoding/json"
	"errors"
	"math"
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

func TestResultContinuationAfterConsumerPanic(t *testing.T) {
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
	ctx := context.Background()
	for _, setup := range []string{
		"CREATE TEMPORARY TABLE json_fixture(f FLOAT(6,2))",
		"INSERT INTO json_fixture VALUES(1.25)",
	} {
		if _, err := s.Execute(ctx, setup); err != nil {
			t.Fatal(err)
		}
	}
	const typedSQL = "SELECT repeat('x',60000) AS body FROM generate_series(1,150) g"
	const jsonSQL = "SELECT repeat('x',60000) AS body,f FROM generate_series(1,300) g CROSS JOIN json_fixture"
	sentinel := errors.New("consumer panic")
	for _, tc := range []struct {
		stage string
		sql   string
		at    int
	}{
		{"schema", typedSQL, 1},
		{"batch", typedSQL, 2},
		{"JSON first", jsonSQL, 1},
		{"JSON continuation", jsonSQL, 2},
	} {
		t.Run(tc.stage, func(t *testing.T) {
			s.resetStreamHits()
			typed := tc.sql == typedSQL
			callbacks := 0
			consume := func() {
				callbacks++
				if callbacks == tc.at {
					panic(sentinel)
				}
			}
			func() {
				defer func() {
					if got := recover(); got != sentinel {
						t.Errorf("panic = %v, want %v", got, sentinel)
					}
				}()
				_, _, err := s.ExecuteStreamWithJSON(ctx, tc.sql, false, nil, func([]Column) error {
					consume()
					return nil
				}, func(b *TypedBatch) error {
					if b.RowCount == 0 {
						t.Error("empty typed batch")
					}
					consume()
					return nil
				}, func(frame Reply) error {
					if frame.Cursor == 0 || len(frame.Rows) == 0 {
						t.Error("expected nonterminal JSON frame")
					}
					consume()
					return nil
				})
				t.Errorf("consumer returned without panic: %v", err)
			}()
			typedHits, jsonHits := s.StreamHits()
			if callbacks != tc.at || typedHits+jsonHits != 1 || (typedHits == 1) != typed {
				t.Fatalf("callbacks=%d typed hits=%d JSON hits=%d", callbacks, typedHits, jsonHits)
			}
			// Inspect the continuation before a new Execute can discard it.
			data, err := nativeRequest(fetchRequest(s.handle))
			if err != nil {
				t.Fatal(err)
			}
			var native *Error
			if err := nativeError(data); !errors.As(err, &native) || native.Code != 1105 ||
				native.State != "HY000" || native.Message != "no result continuation" {
				t.Errorf("Fetch returned %d bytes after consumer panic, error = %v", len(data), err)
			}
			if reply, err := s.Execute(ctx, "SELECT 9"); err != nil ||
				len(reply.Rows) != 1 || string(reply.Rows[0][0].Value) != "9" {
				t.Fatalf("reuse: rows=%v err=%v", reply.Rows, err)
			}
		})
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

func TestTypedFloatBatchValidation(t *testing.T) {
	// One non-NULL value with the kind 3 eight-byte floating payload.
	frame := make([]byte, 34)
	frame[0], frame[4], frame[8], frame[13], frame[18] = 1, 1, 3, 1, 8
	for _, tc := range []struct {
		kind  string
		value float64
		valid bool
	}{
		{"float32", float64(float32(0.1)), true},
		{"float32", 0.1, false},
		{"float32", 3.5e38, false},
		{"float", 0.1, true},
		{"float", math.NaN(), false},
		{"float", math.Inf(-1), false},
	} {
		binary.LittleEndian.PutUint64(frame[26:], math.Float64bits(tc.value))
		reply := Reply{Columns: []Column{{Kind: tc.kind}}}
		err := decodeTypedBatchView(&reply, []byte{3}, &typedWireReader{b: frame}, &TypedBatch{})
		if tc.valid && err != nil || !tc.valid && (err == nil || err.Error() != "invalid typed float") {
			t.Fatalf("%s value %g valid=%t: %v", tc.kind, tc.value, tc.valid, err)
		}
	}
}

func TestFetchRequestHandle(t *testing.T) {
	for _, h := range []uint64{0, 1, 1<<53 + 1, math.MaxUint64} {
		var req struct {
			Op     string
			Handle uint64
		}
		if err := json.Unmarshal(fetchRequest(h), &req); err != nil || req.Op != "fetch" || req.Handle != h {
			t.Fatalf("fetch %d decoded as %+v, %v", h, req, err)
		}
	}
}

func BenchmarkFetchFrames(b *testing.B) {
	for _, mode := range []string{"marshal", "reuse"} {
		b.Run(mode, func(b *testing.B) {
			b.ReportAllocs()
			for b.Loop() {
				var data []byte
				if mode == "reuse" {
					data = fetchRequest(math.MaxUint64)
				}
				for range 32 {
					if mode == "marshal" {
						data, _ = json.Marshal(map[string]any{"op": "fetch", "handle": uint64(math.MaxUint64)})
					}
					if len(data) == 0 {
						b.Fatal("empty fetch")
					}
				}
			}
		})
	}
}

func TestTypedJSONStringMatchesMarshalAndOwnsBytes(t *testing.T) {
	check := func(input []byte) {
		want, err := json.Marshal(string(input))
		if err != nil {
			t.Fatal(err)
		}
		got := typedJSONString(input)
		clear(input)
		if string(got) != string(want) {
			t.Fatalf("got %q, want %q", got, want)
		}
	}
	for i := 0; i <= 255; i++ {
		check([]byte{'x', byte(i), 'y'})
	}
	for _, s := range []string{"", "hello", "中文", "\u2028\u2029", "<>&", "a\n\t"} {
		check([]byte(s))
	}
}
