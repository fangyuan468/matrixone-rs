package gateway

import (
	"bytes"
	"context"
	"crypto/sha256"
	"encoding/binary"
	"errors"
	"fmt"
	"math"
	"net"
	"strconv"
	"strings"
	"testing"
	"time"

	"github.com/fangyuan468/matrixone-rs/internal/kernel"
	"github.com/go-mysql-org/go-mysql/client"
	"github.com/go-mysql-org/go-mysql/mysql"
)

func streamSession(t testing.TB, setup ...string) *kernel.Session {
	t.Helper()
	e, err := kernel.Open(t.TempDir())
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() {
		if err := e.Close(); err != nil {
			t.Error(err)
		}
	})
	s, err := e.NewSession()
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() {
		if err := s.Close(); err != nil {
			t.Error(err)
		}
	})
	for _, q := range setup {
		if _, err = s.Execute(context.Background(), q); err != nil {
			t.Fatalf("%.100s: %v", q, err)
		}
	}
	return s
}

func streamQuery(s *kernel.Session, q string, bin, candidate bool, args ...any) (*mysql.Result, error) {
	ctx := context.Background()
	var reply kernel.Reply
	var err error
	if candidate {
		builder := typedResult{binary: bin}
		var typed bool
		reply, typed, err = s.ExecuteStream(ctx, q, bin, args, builder.schema, builder.batch)
		if typed && err == nil {
			r := buildResultHeader(reply)
			r.Resultset = builder.rs
			return r, nil
		}
	} else if bin {
		reply, err = s.ExecutePrepared(ctx, q, args...)
	} else {
		reply, err = s.Execute(ctx, q, args...)
	}
	if err != nil {
		return nil, err
	}
	return result(reply, bin)
}

func streamHash(r *mysql.Result) []byte {
	h := sha256.New()
	for _, n := range []uint64{uint64(r.Status), r.AffectedRows, r.InsertId, uint64(len(r.Fields)), uint64(len(r.RowDatas))} {
		h.Write(binary.LittleEndian.AppendUint64(nil, n))
	}
	add := func(b []byte) { h.Write(binary.LittleEndian.AppendUint64(nil, uint64(len(b)))); h.Write(b) }
	for _, f := range r.Fields {
		add(f.Dump())
	}
	for _, row := range r.RowDatas {
		add(row)
	}
	return h.Sum(nil)
}

func checkStream(t testing.TB, s *kernel.Session, q string, bin, typed bool, args ...any) int {
	t.Helper()
	old, err := streamQuery(s, q, bin, false, args...)
	if err != nil {
		t.Fatalf("baseline %.90s %v", q, err)
	}
	a, b := s.StreamHits()
	got, err := streamQuery(s, q, bin, true, args...)
	if err != nil {
		t.Fatalf("candidate %.90s %v", q, err)
	}
	x, y := s.StreamHits()
	if typed && (x != a+1 || y != b) || !typed && (x != a || y != b+1) {
		t.Fatalf("%.90s binary=%v hits %d/%d fields %+v", q, bin, x-a, y-b, old.Fields[0])
	}
	if len(got.Fields) != len(old.Fields) || len(got.RowDatas) != len(old.RowDatas) || got.Status != old.Status || got.AffectedRows != old.AffectedRows || got.InsertId != old.InsertId {
		t.Fatal("result shape/status mismatch")
	}
	for i, f := range old.Fields {
		if !bytes.Equal(f.Dump(), got.Fields[i].Dump()) {
			t.Fatalf("field %d: %+v vs %+v", i, f, got.Fields[i])
		}
	}
	for i, row := range old.RowDatas {
		if !bytes.Equal(row, got.RowDatas[i]) {
			t.Fatalf("%.90s binary=%v row %d differs", q, bin, i)
		}
	}
	if strings.HasSuffix(q, " AS big") && len(old.RowDatas[0]) < 4500000 {
		t.Fatal("undersized fallback input")
	}
	hash := streamHash(old)
	if !bytes.Equal(hash, streamHash(got)) {
		t.Fatal("hash mismatch")
	}
	t.Logf("%.60s binary=%v hits typed=%d JSON=%d rows=%d SHA256=%x", q, bin, x-a, y-b, len(old.RowDatas), hash)
	return len(old.RowDatas)
}

const largeStreamSQL = "SELECT repeat('z',60000) AS body FROM generate_series(1,100) g"

func TestTypedStreamParity(t *testing.T) {
	s := streamSession(t,
		"CREATE TEMPORARY TABLE mix(a TINYINT,b SMALLINT,c INT,d BIGINT,e BOOL,u TINYINT UNSIGNED,v SMALLINT UNSIGNED,w INT UNSIGNED,z BIGINT UNSIGNED,f FLOAT,g DOUBLE,n DECIMAL(65,0),dt DATE,x BINARY(4),y VARBINARY(8),j JSON,t VARCHAR(10),txt TEXT,vec VECF32(2),wide VECF64(2))",
		"INSERT INTO mix VALUES (-128,-32768,-2147483648,-99,true,255,65535,4294967295,18446744073709551615,-0.0,-0.0,-"+strings.Repeat("9", 65)+",'2000-02-29',unhex('0080feff'),'','{}','中文','abc','[1.25,-0.0]','[16777217,1e-9]')",
		"INSERT INTO mix VALUES ("+strings.Repeat("NULL,", 19)+"NULL)",
		"INSERT INTO mix VALUES (1,2,3,4,false,0,0,0,0,3.4028234e38,1e-20,0,'1900-03-01','a','abc','[]','','','[0,1]','[1,2]')",
		"CREATE TEMPORARY TABLE unsupported(f FLOAT(6,2),d DOUBLE(10,2),x BLOB,v VECF32(2),ch CHAR(4))",
		"INSERT INTO unsupported VALUES(1,1,'ab','[1,2]','a')")
	for _, bin := range []bool{false, true} {
		for _, q := range []string{"SELECT CAST('-1" + strings.Repeat("0", 38) + "' AS DECIMAL(65,0)) * CAST('1" + strings.Repeat("0", 37) + "' AS DECIMAL(65,0))", "SELECT * FROM mix", "SELECT * FROM mix WHERE a IS NULL", "SELECT * FROM mix WHERE a=72", "SELECT 1,CAST('' AS VARCHAR(0)),CAST(UNHEX('0080feff') AS BINARY)", largeStreamSQL} {
			checkStream(t, s, q, bin, true)
		}
		checkStream(t, s, "SELECT 1,'',unhex('0080feff')", bin, true)
		for _, expr := range []string{"ch", "x"} {
			checkStream(t, s, "SELECT "+expr+" FROM unsupported", bin, true)
		}
		for _, expr := range []string{"L2_NORM(v)", "NORMALIZE_L2(v)", "SUBVECTOR(v,1,1)", "f", "d"} {
			checkStream(t, s, "SELECT "+expr+" FROM unsupported", bin, false)
		}
		checkStream(t, s, "SELECT 1 AS `"+strings.Repeat("a", 1025)+"`", bin, false)
		checkStream(t, s, "SELECT ? AS big", bin, false, strings.Repeat("z", 4500000))
	}
}

func TestTypedStreamTime(t *testing.T) {
	s := streamSession(t, "SET time_zone='+00:00'")
	for scale := 0; scale <= 6; scale++ {
		table := fmt.Sprintf("temporal%d", scale)
		frac := ".123456"[:scale+1]
		if scale == 0 {
			frac = ""
		}
		for _, q := range []string{fmt.Sprintf("CREATE TEMPORARY TABLE %s(a DATETIME(%d),b TIMESTAMP(%d),c TIME(%d),f FLOAT(6,2))", table, scale, scale, scale),
			fmt.Sprintf("INSERT INTO %s VALUES ('2000-02-29 12:34:56%s','2024-02-29 01:02:03%s','-838:59:59%s',1.25),(NULL,NULL,'00:00:00',1.25),(NULL,NULL,'01:02:03',1.25),(NULL,NULL,NULL,1.25)", table, frac, frac, frac)} {
			if _, err := s.Execute(context.Background(), q); err != nil {
				t.Fatal(err)
			}
		}
		for _, zone := range []string{"+08:00", "+00:00"} {
			if _, err := s.Execute(context.Background(), "SET time_zone='"+zone+"'"); err != nil {
				t.Fatal(err)
			}
			for _, bin := range []bool{false, true} {
				checkStream(t, s, "SELECT a,b,c FROM "+table, bin, true)
				checkStream(t, s, "SELECT a,b,c,f FROM "+table, bin, false)
			}
		}
	}
}

func TestTypedStreamHandler(t *testing.T) {
	s := streamSession(t)
	h := handler{session: s, ctx: context.Background(), bounded: &boundedConn{}}
	for i, q := range []string{"CREATE TABLE hits(id INT)", "INSERT INTO hits VALUES(1)", "SET wait_timeout=123", "SELECT * FROM missing_stream_table"} {
		r, err := h.query(q, nil, false)
		if (err != nil) != (i == 3) || i == 1 && r.AffectedRows != 1 {
			t.Fatalf("%s %v", q, err)
		}
		if a, b := s.StreamHits(); a != 0 || b != uint64(i+1) {
			t.Fatal(a, b)
		}
	}
	for _, bin := range []bool{false, true} {
		r, err := h.query("SELECT id FROM hits", nil, bin)
		if err != nil || len(r.RowDatas) != 1 || h.idleTimeout != 123*time.Second {
			t.Fatal(err, h.idleTimeout)
		}
	}
	if a, b := s.StreamHits(); a != 2 || b != 4 {
		t.Fatal(a, b)
	} else {
		t.Log("handler hits", a, b)
	}
}

func BenchmarkGatewayTypedVsJSON(b *testing.B) {
	s := streamSession(b,
		"CREATE TEMPORARY TABLE mixed(i INT,f DOUBLE,t TIME(6))",
		"INSERT INTO mixed SELECT result,1.25,'12:34:56.123456' FROM generate_series(1,1000) g",
		"CREATE TEMPORARY TABLE strings_t(t VARCHAR(5000),n DECIMAL(18,4),x VARBINARY(32),ch CHAR(4))",
		"INSERT INTO strings_t SELECT repeat('a',4096),123.4500,unhex('0080feff'),'test' FROM generate_series(1,100) g",
		"CREATE TEMPORARY TABLE vectors(v VECF64(256))",
		"INSERT INTO vectors SELECT '["+strings.Repeat("1.25,", 255)+"0]' FROM generate_series(1,100) g")
	for _, tc := range []struct{ name, q string }{
		{"narrow", "SELECT 1,'abc'"}, {"mixed", "SELECT * FROM mixed"}, {"wide", "SELECT t,n,x FROM strings_t"}, {"multi", largeStreamSQL}, {"vector", "SELECT v FROM vectors"}, {"fallback", "SELECT ch FROM strings_t"}} {
		for _, bin := range []bool{false, true} {
			checkStream(b, s, tc.q, bin, tc.name != "fallback")
			for _, candidate := range []bool{false, true} {
				mode := "text"
				if bin {
					mode = "binary"
				}
				path := "JSON"
				if candidate {
					path = "adaptive"
				}
				b.Run(tc.name+"/"+mode+"/"+path, func(b *testing.B) {
					for b.Loop() {
						if _, err := streamQuery(s, tc.q, bin, candidate); err != nil {
							b.Fatal(err)
						}
					}
				})
			}
		}
	}
}

func TestTypedStreamClient(t *testing.T) {
	c, err := client.Connect(longDataServer(t), "fixture", "fixture-only", "default")
	if err != nil {
		t.Fatal(err)
	}
	defer c.Close()
	query := func(q string) *mysql.Result {
		t.Helper()
		r, err := c.Execute(q)
		if err != nil {
			t.Fatal(q, err)
		}
		return r
	}
	query("CREATE TABLE wire_hits(id INT PRIMARY KEY)")
	query("INSERT INTO wire_hits VALUES (7)")
	query("SET wait_timeout=123")
	query("SET autocommit=0")
	query("BEGIN")
	const q = "SELECT id FROM wire_hits"
	query("PREPARE p FROM '" + q + "'")
	stmt, err := c.Prepare(q)
	if err != nil {
		t.Fatal(err)
	}
	defer stmt.Close()
	a, b := query(q), query("EXECUTE p")
	d, err := stmt.Execute()
	if err != nil {
		t.Fatal(err)
	}
	for _, r := range []*mysql.Result{a, b, d} {
		n, err := r.GetInt(0, 0)
		if err != nil || n != 7 || !bytes.Equal(a.Fields[0].Dump(), r.Fields[0].Dump()) || r.Status&(mysql.SERVER_STATUS_IN_TRANS|mysql.SERVER_STATUS_AUTOCOMMIT) != mysql.SERVER_STATUS_IN_TRANS {
			t.Fatalf("value/status %d %v %d", n, err, r.Status)
		}
	}
	if n, err := query("SELECT @@wait_timeout").GetString(0, 0); err != nil || n != "123" {
		t.Fatal(n, err)
	}
	const bad = "INSERT INTO wire_hits VALUES(7)"
	query("PREPARE duplicate_stmt FROM '" + bad + "'")
	dup, err := c.Prepare(bad)
	if err != nil {
		t.Fatal(err)
	}
	defer dup.Close()
	_, plainErr := c.Execute(bad)
	_, sqlErr := c.Execute("EXECUTE duplicate_stmt")
	_, binaryErr := dup.Execute()
	var first *mysql.MyError
	for _, err := range []error{plainErr, sqlErr, binaryErr} {
		var e *mysql.MyError
		if !errors.As(err, &e) || e.Code == 0 || len(e.State) != 5 {
			t.Fatal(err)
		}
		if first == nil {
			first = e
		} else if first.Code != e.Code || first.State != e.State {
			t.Fatalf("errors %v %v", first, e)
		}
	}
	t.Log(first.Code, first.State)
	query("ROLLBACK")
}

func TestTypedStreamDisconnect(t *testing.T) {
	s := streamSession(t)
	l, err := net.Listen("tcp", "127.0.0.1:0")
	if err != nil {
		t.Fatal(err)
	}
	defer l.Close()
	peer, err := net.Dial("tcp", l.Addr().String())
	if err != nil {
		t.Fatal(err)
	}
	defer peer.Close()
	conn, err := l.Accept()
	if err != nil {
		t.Fatal(err)
	}
	defer conn.Close()
	ctx, cancel := context.WithCancel(context.Background())
	defer cancel()
	stop := watchQueryConnection(&boundedConn{Conn: conn}, cancel)
	defer stop()
	batches := 0
	_, typed, err := s.ExecuteStream(ctx, largeStreamSQL, false, nil, func([]kernel.Column) error { return nil }, func(*kernel.TypedBatch) error {
		batches++
		if err := peer.Close(); err != nil {
			return err
		}
		select {
		case <-ctx.Done():
			return nil
		case <-time.After(5 * time.Second):
			return errors.New("disconnect missed")
		}
	})
	if !typed || !errors.Is(err, context.Canceled) || batches != 1 {
		t.Fatal(typed, err, batches)
	}
	checkStream(t, s, "SELECT 1", false, true)
	if _, err = s.Execute(context.Background(), "SET wait_timeout=300"); err != nil {
		t.Fatal(err)
	}
}

func TestTypedStreamVectorBoundary(t *testing.T) {
	s := streamSession(t,
		"CREATE TEMPORARY TABLE high(v VECF64(4096),a VECF32(4096))",
		"INSERT INTO high VALUES ('["+strings.Repeat("0,", 4095)+"0]',NULL)",
		"CREATE TEMPORARY TABLE all_vectors(id INT,v VECF64(4096),a VECF32(4096))",
		"INSERT INTO all_vectors SELECT result,v,a FROM generate_series(1,129) g CROSS JOIN high",
		"INSERT INTO all_vectors VALUES (130,NULL,'["+strings.Repeat("1,", 4095)+"0]')")
	for _, bin := range []bool{false, true} {
		if checkStream(t, s, "SELECT v,a FROM all_vectors ORDER BY id", bin, true) != 130 {
			t.Fatal("lost rows")
		}
	}
}

func TestTypedStreamRepeatedZeroVectorColumns(t *testing.T) {
	s := streamSession(t,
		"CREATE TEMPORARY TABLE high(v VECF64(4096))",
		"INSERT INTO high VALUES ('["+strings.Repeat("0,", 4095)+"0]')")
	for _, bin := range []bool{false, true} {
		if checkStream(t, s, "SELECT v,v,v,v,v,v,v FROM high", bin, true) != 1 {
			t.Fatal("lost repeated vector row")
		}
	}
}

func TestTypedStreamEdgeValues(t *testing.T) {
	ptr := func(n uint32) *uint32 { return &n }
	for _, bin := range []bool{false, true} {
		for _, kind := range []string{"varchar", "text", "binary"} {
			for _, width := range []*uint32{nil, ptr(0), ptr(64), ptr(math.MaxUint32)} {
				if width != nil && *width == math.MaxUint32 && kind != "varchar" {
					continue
				}
				col := kernel.Column{Kind: kind, Name: "v", Length: width}
				cell := kernel.Cell{Type: "text", Value: []byte(`""`)}
				k := byte(9)
				if kind == "binary" {
					cell = kernel.Cell{Type: "binary", Value: []byte("[]")}
					k = 11
				}
				reply := kernel.Reply{Columns: []kernel.Column{col}, Rows: [][]kernel.Cell{{cell}}}
				old, err := result(reply, bin)
				if err != nil {
					t.Fatal(err)
				}
				b := typedResult{binary: bin}
				if err = b.schema(reply.Columns); err != nil {
					t.Fatal(err)
				}
				if err = b.batch(&kernel.TypedBatch{RowCount: 1, Columns: []kernel.TypedColumn{{Kind: k, Nulls: []byte{0}, OffsetBytes: make([]byte, 8)}}}); err != nil {
					t.Fatal(err)
				}
				if !bytes.Equal(old.Fields[0].Dump(), b.rs.Fields[0].Dump()) || !bytes.Equal(old.RowDatas[0], b.rs.RowDatas[0]) {
					t.Fatal(col)
				}
			}
		}
		builder := typedResult{binary: bin}
		for _, tc := range []struct {
			kind string
			n    float64
		}{
			{"float32", math.MaxFloat32}, {"float32", math.SmallestNonzeroFloat32}, {"float32", math.Copysign(0, -1)}, {"float", math.Copysign(0, -1)}, {"float", math.SmallestNonzeroFloat64}, {"float", math.MaxFloat64}, {"float", 1e-5}, {"float", 1e16}} {
			col := kernel.Column{Kind: tc.kind}
			want, err := encodeCell(kernel.Cell{Type: "float", Value: strconv.AppendFloat(nil, tc.n, 'g', -1, 64)}, col, bin)
			got := builder.appendValue(nil, col, 3, binary.LittleEndian.AppendUint64(nil, math.Float64bits(tc.n)))
			if err != nil || !bytes.Equal(want, got) {
				t.Fatal(tc, err)
			}
		}
		for _, n := range []int64{0, -1, (2562047787*3600+59*60+59)*1000000 + 999999} {
			col := kernel.Column{Kind: "time", Scale: ptr(6)}
			columns := []kernel.Column{col}
			want, err := encodeResultRow(columns, []kernel.Cell{{Type: "time", Value: strconv.AppendInt(nil, n, 10)}}, bin)
			var header []byte
			if bin {
				header = []byte{0, 0}
			}
			got := builder.appendValue(header, col, 8, binary.LittleEndian.AppendUint64(nil, uint64(n)))
			if err != nil || !bytes.Equal(want, got) {
				t.Fatal(n, err)
			}
		}
	}
}

func TestFloatResultEncoding(t *testing.T) {
	for _, tc := range []struct {
		kind, text string
		value      float64
		width      int
	}{
		{"float32", "0.1", float64(float32(0.1)), 4},
		{"float32", "-0", math.Copysign(0, -1), 4},
		{"float", "-0", math.Copysign(0, -1), 8},
		{"float", "0." + strings.Repeat("0", 247) + "1", 1e-248, 8},
		{"float", "0." + strings.Repeat("0", 248) + "1", 1e-249, 8},
		{"float", "0." + strings.Repeat("0", 323) + "5", math.SmallestNonzeroFloat64, 8},
		{"vector_metric", "1.25", 1.25, 8},
	} {
		col := kernel.Column{Kind: tc.kind}
		raw := binary.LittleEndian.AppendUint64(nil, math.Float64bits(tc.value))
		cell := kernel.Cell{Type: "float", Value: strconv.AppendFloat(nil, tc.value, 'g', -1, 64)}
		for _, bin := range []bool{false, true} {
			var header, want []byte
			if bin {
				header = []byte{0, 0}
				if tc.width == 4 {
					want = binary.LittleEndian.AppendUint32(bytes.Clone(header), math.Float32bits(float32(tc.value)))
				} else {
					want = append(bytes.Clone(header), raw...)
				}
			} else {
				want = mysql.PutLengthEncodedString([]byte(tc.text))
			}
			row, err := encodeResultRow([]kernel.Column{col}, []kernel.Cell{cell}, bin)
			if err != nil || !bytes.Equal(row, want) {
				t.Fatalf("%s binary=%t value=%g: got %x want %x, err=%v", tc.kind, bin, tc.value, row, want, err)
			}
			if tc.kind != "vector_metric" {
				builder := typedResult{binary: bin}
				if got := builder.appendValue(header, col, 3, raw); !bytes.Equal(got, want) {
					t.Fatalf("typed %s binary=%t value=%g: got %x want %x", tc.kind, bin, tc.value, got, want)
				}
			}
		}
	}

	for _, tc := range []struct{ kind, raw, message string }{
		{"float", "1e309", "cannot unmarshal number"},
		{"float", "\"NaN\"", "cannot unmarshal string"},
		{"float", "1e", "invalid character"},
		{"float32", "0.1", "invalid native float32 result"},
		{"float32", "3.5e38", "invalid native float32 result"},
		{"decimal", "1", "invalid native floating result"},
	} {
		for _, bin := range []bool{false, true} {
			row, err := encodeResultRow([]kernel.Column{{Kind: tc.kind}},
				[]kernel.Cell{{Type: "float", Value: []byte(tc.raw)}}, bin)
			if row != nil || err == nil || !strings.Contains(err.Error(), tc.message) {
				t.Fatalf("%+v binary=%t: row=%x err=%v", tc, bin, row, err)
			}
		}
	}
}

func TestFloatResultClient(t *testing.T) {
	c, err := client.Connect(longDataServer(t), "fixture", "fixture-only", "default")
	if err != nil {
		t.Fatal(err)
	}
	defer c.Close()
	query := func(sql string) *mysql.Result {
		t.Helper()
		r, err := c.Execute(sql)
		if err != nil {
			t.Fatal(sql, err)
		}
		return r
	}
	query("CREATE TEMPORARY TABLE float_result(id INT, f FLOAT, d DOUBLE, display_f FLOAT(6,2), display_d DOUBLE(10,2))").Close()
	query("INSERT INTO float_result VALUES (1,0.1,1e-20,1.25,-2.5),(2,NULL,NULL,NULL,NULL)").Close()
	for _, tc := range []struct {
		name, sql string
		fields    int
	}{
		{"plain", "SELECT f,d FROM float_result ORDER BY id", 2},
		{"display", "SELECT f,d,display_f,display_d FROM float_result ORDER BY id", 4},
	} {
		t.Run(tc.name, func(t *testing.T) {
			query("PREPARE float_stmt FROM '" + tc.sql + "'").Close()
			stmt, err := c.Prepare(tc.sql)
			if err != nil {
				t.Fatal(err)
			}
			defer stmt.Close()
			prepared, err := stmt.GetColumnFields()
			if err != nil || len(prepared) != tc.fields {
				t.Fatalf("prepare fields: %d, %v", len(prepared), err)
			}
			bin, err := stmt.Execute()
			if err != nil {
				t.Fatal(err)
			}
			direct, named := query(tc.sql), query("EXECUTE float_stmt")
			defer direct.Close()
			defer named.Close()
			defer bin.Close()
			for entry, r := range []*mysql.Result{direct, named, bin} {
				if r.RowNumber() != 2 || len(r.Fields) != tc.fields || len(direct.Fields) != tc.fields {
					t.Fatalf("entry %d: rows=%d fields=%d", entry, r.RowNumber(), len(r.Fields))
				}
				for j, f := range r.Fields {
					typ := []byte{mysql.MYSQL_TYPE_FLOAT, mysql.MYSQL_TYPE_DOUBLE}[j%2]
					if f.Type != typ || !bytes.Equal(f.Dump(), direct.Fields[j].Dump()) || !bytes.Equal(f.Dump(), prepared[j].Dump()) {
						t.Fatalf("entry %d field %d: %+v", entry, j, f)
					}
					if j >= 2 && (f.Decimal != 2 || f.ColumnLength != []uint32{6, 10}[j-2]) {
						t.Fatalf("entry %d display field %d: %+v", entry, j, f)
					}
					want := [4]float64{0.1, 1e-20, 1.25, -2.5}
					if entry == 2 {
						want[0] = float64(float32(want[0]))
					}
					got, err := r.GetFloat(0, j)
					null, nullErr := r.IsNull(1, j)
					if err != nil || got != want[j] || nullErr != nil || !null {
						t.Fatalf("entry %d field %d: value=%g want=%g null=%t %v %v", entry, j, got, want[j], null, err, nullErr)
					}
				}
				t.Logf("float wire entry %d SHA256=%x", entry, streamHash(r))
			}
			if !bytes.Equal(streamHash(direct), streamHash(named)) {
				t.Fatal("text result changed across SQL PREPARE")
			}
			query("DEALLOCATE PREPARE float_stmt").Close()
		})
	}
	query("SELECT 9").Close()
}

func TestTimeResultRejectsInvalidJSON(t *testing.T) {
	scale, invalidScale := uint32(3), uint32(7)
	for _, tt := range []struct {
		kind  string
		scale *uint32
		value string
		want  string
	}{
		{"int", &scale, "1000", "time/schema mismatch"},
		{"time", nil, "1000", "time/schema mismatch"},
		{"time", &invalidScale, "1000", "time/schema mismatch"},
		{"time", &scale, `"1000"`, "cannot unmarshal string"},
		{"time", &scale, "-9223372036854775808", "invalid native time result"},
		{"time", &scale, "-1001", "native time exceeds declared scale"},
	} {
		for _, bin := range []bool{false, true} {
			row, err := encodeResultRow([]kernel.Column{{Kind: tt.kind, Scale: tt.scale}},
				[]kernel.Cell{{Type: "time", Value: []byte(tt.value)}}, bin)
			if row != nil || err == nil || !strings.Contains(err.Error(), tt.want) {
				t.Fatalf("%+v binary=%v: row=%x err=%v", tt, bin, row, err)
			}
		}
	}
}

func TestTimeResultClient(t *testing.T) {
	c, err := client.Connect(longDataServer(t), "fixture", "fixture-only", "default")
	if err != nil {
		t.Fatal(err)
	}
	defer c.Close()
	query := func(t *testing.T, q string) *mysql.Result {
		t.Helper()
		r, err := c.Execute(q)
		if err != nil {
			t.Fatal(q, err)
		}
		return r
	}
	query(t, "CREATE TEMPORARY TABLE wire_time(id INT PRIMARY KEY, t0 TIME, t3 TIME(3), f FLOAT(6,2))")
	query(t, "INSERT INTO wire_time VALUES (1,'838:59:59','-25:02:03.120',1.25),(2,'00:00:00','00:00:00',1.25),(3,NULL,NULL,1.25),(4,'01:02:03','01:02:03',1.25)")
	for _, tc := range []struct {
		name, projection string
		columnCount      int
	}{
		{"typed", "t0,t3", 2},
		{"fallback", "t0,t3,f", 3},
	} {
		t.Run(tc.name, func(t *testing.T) {
			sql := "SELECT " + tc.projection + " FROM wire_time ORDER BY id"
			query(t, "PREPARE wire_t FROM '"+sql+"'")
			stmt, err := c.Prepare(sql)
			if err != nil {
				t.Fatal(err)
			}
			defer stmt.Close()
			direct := query(t, sql)
			preparedFields, err := stmt.GetColumnFields()
			if err != nil || len(preparedFields) != tc.columnCount {
				t.Fatalf("binary prepare fields=%d err=%v", len(preparedFields), err)
			}
			bin, err := stmt.Execute()
			if err != nil {
				t.Fatal(err)
			}
			for entry, r := range []*mysql.Result{direct, query(t, "EXECUTE wire_t"), bin} {
				want := [][2]string{{"838:59:59", "-25:02:03.120"}, {"00:00:00", "00:00:00.000"}, {"", ""}, {"01:02:03", "01:02:03.000"}}
				if entry == 2 {
					want[0][1], want[1][1], want[3][1] = "-25:02:03.120000", "00:00:00", "01:02:03"
				}
				if r.RowNumber() != len(want) || r.ColumnNumber() != tc.columnCount {
					t.Fatalf("entry %d: rows=%d columns=%d", entry, r.RowNumber(), r.ColumnNumber())
				}
				for j, f := range r.Fields {
					if !bytes.Equal(f.Dump(), direct.Fields[j].Dump()) || !bytes.Equal(f.Dump(), preparedFields[j].Dump()) {
						t.Fatalf("entry %d field %d: %+v", entry, j, f)
					}
					if j < 2 && (f.Type != mysql.MYSQL_TYPE_TIME || f.Decimal != 0 || f.ColumnLength != 64) {
						t.Fatalf("entry %d TIME metadata: %+v", entry, f)
					}
				}
				for i, values := range want {
					for j, value := range values {
						null, err := r.IsNull(i, j)
						if err != nil || null != (i == 2) {
							t.Fatalf("entry %d row %d col %d NULL=%v err=%v", entry, i, j, null, err)
						}
						if !null {
							got, err := r.GetString(i, j)
							if err != nil || got != value {
								t.Fatalf("entry %d row %d col %d: got %q want %q err=%v", entry, i, j, got, value, err)
							}
						}
					}
				}
				t.Logf("entry %d SHA256=%x", entry, streamHash(r))
			}
			query(t, "DEALLOCATE PREPARE wire_t")
		})
	}
}

func TestCalendarResultClient(t *testing.T) {
	c, err := client.Connect(longDataServer(t), "fixture", "fixture-only", "default")
	if err != nil {
		t.Fatal(err)
	}
	defer c.Close()
	query := func(sql string) *mysql.Result {
		t.Helper()
		r, err := c.Execute(sql)
		if err != nil {
			t.Fatal(sql, err)
		}
		return r
	}
	query("SET time_zone='+00:00'").Close()
	query("CREATE TEMPORARY TABLE calendar_result(id INT, d DATE, dt DATETIME(3), ts TIMESTAMP(6), f FLOAT(6,2))").Close()
	query("INSERT INTO calendar_result VALUES (1,'2000-02-29','2000-02-29 12:34:56.123','2024-02-29 23:59:59.100001',1.25),(2,NULL,NULL,NULL,1.25),(3,'0001-01-01','9999-12-31 00:00:00','2024-01-01 00:00:00',1.25)").Close()
	query("SET time_zone='+08:00'").Close()
	const columns = "SELECT d,dt,ts"
	for _, tc := range []struct {
		name, sql string
		rows      int
	}{
		{"typed", columns + " FROM calendar_result ORDER BY id", 3},
		{"json_single", columns + ",f FROM calendar_result ORDER BY id", 3},
		{"json_continued", columns + ",f,repeat('x',60000) AS body FROM calendar_result CROSS JOIN generate_series(1,50) g ORDER BY result,id", 150},
	} {
		t.Run(tc.name, func(t *testing.T) {
			query("PREPARE calendar_stmt FROM '" + strings.ReplaceAll(tc.sql, "'", "''") + "'").Close()
			stmt, err := c.Prepare(tc.sql)
			if err != nil {
				t.Fatal(err)
			}
			defer stmt.Close()
			prepared, err := stmt.GetColumnFields()
			if err != nil {
				t.Fatal(err)
			}
			bin, err := stmt.Execute()
			if err != nil {
				t.Fatal(err)
			}
			direct, named := query(tc.sql), query("EXECUTE calendar_stmt")
			defer direct.Close()
			defer named.Close()
			defer bin.Close()
			for entry, r := range []*mysql.Result{direct, named, bin} {
				if r.RowNumber() != tc.rows || len(r.Fields) != len(direct.Fields) || len(prepared) != len(r.Fields) {
					t.Fatalf("entry %d: rows=%d fields=%d prepared=%d", entry, r.RowNumber(), len(r.Fields), len(prepared))
				}
				for j, f := range r.Fields {
					if !bytes.Equal(f.Dump(), direct.Fields[j].Dump()) || !bytes.Equal(f.Dump(), prepared[j].Dump()) {
						t.Fatalf("entry %d field %d: %+v", entry, j, f)
					}
				}
				for j, typ := range []uint8{mysql.MYSQL_TYPE_DATE, mysql.MYSQL_TYPE_DATETIME, mysql.MYSQL_TYPE_TIMESTAMP} {
					if r.Fields[j].Type != typ {
						t.Fatalf("entry %d field %d: %+v", entry, j, r.Fields[j])
					}
				}
				want := [3][3]string{
					{"2000-02-29", "2000-02-29 12:34:56.123", "2024-03-01 07:59:59.100001"},
					{},
					{"0001-01-01", "9999-12-31 00:00:00.000", "2024-01-01 08:00:00.000000"},
				}
				if entry == 2 {
					want[0][1] += "000"
					want[2][1] = "9999-12-31 00:00:00"
					want[2][2] = "2024-01-01 08:00:00"
				}
				for i := range tc.rows {
					for j, value := range want[i%3] {
						got, err := r.GetValue(i, j)
						if err != nil || value == "" && got != nil {
							t.Fatalf("entry %d row %d col %d: %v %v", entry, i, j, got, err)
						}
						if value != "" {
							got, err := r.GetString(i, j)
							if err != nil || got != value {
								t.Fatalf("entry %d row %d col %d: got %q want %q err=%v", entry, i, j, got, value, err)
							}
						}
					}
				}
				t.Logf("entry %d SHA256=%x", entry, streamHash(r))
			}
			if !bytes.Equal(streamHash(direct), streamHash(named)) {
				t.Fatal("text result changed across SQL PREPARE")
			}
			query("DEALLOCATE PREPARE calendar_stmt").Close()
			query("SELECT 9").Close()
		})
	}
}

func TestCalendarResultRejectsInvalidJSON(t *testing.T) {
	scale0, scale3, scale6, scale7 := uint32(0), uint32(3), uint32(6), uint32(7)
	for _, tc := range []struct {
		kind, cell, raw, message string
		scale                    *uint32
	}{
		{"date", "date", `"0000-01-01"`, "invalid native date result", nil},
		{"date", "date", `"1900-02-29"`, "invalid native date result", nil},
		{"datetime", "date_time", `"2000-02-29 1:00:00.000000"`, "invalid native datetime result", &scale6},
		{"datetime", "date_time", `"2000-02-29 01:00:00,000000"`, "invalid native datetime result", &scale6},
		{"datetime", "date_time", `"2000-02-29 01:00:60.000000"`, "invalid native datetime result", &scale0},
		{"timestamp", "timestamp", `"2000-02-29 01:00:00.000001"`, "native datetime exceeds declared scale", &scale0},
		{"timestamp", "timestamp", `"2000-02-29 01:00:00.123001"`, "native datetime exceeds declared scale", &scale3},
		{"timestamp", "date_time", "null", "datetime/schema mismatch", &scale3},
		{"datetime", "date_time", "null", "datetime/schema mismatch", nil},
		{"datetime", "date_time", "null", "datetime/schema mismatch", &scale7},
		{"date", "date", "123", "cannot unmarshal number", nil},
	} {
		for _, bin := range []bool{false, true} {
			row, err := encodeResultRow([]kernel.Column{{Kind: tc.kind, Scale: tc.scale}},
				[]kernel.Cell{{Type: tc.cell, Value: []byte(tc.raw)}}, bin)
			if row != nil || err == nil || !strings.Contains(err.Error(), tc.message) {
				t.Fatalf("%+v binary=%t: row=%x err=%v", tc, bin, row, err)
			}
		}
	}
}

func TestTypedResultStreamingEmitMatchesBufferedAndAvoidsRowDatas(t *testing.T) {
	varcharLen := uint32(32)
	cols := []kernel.Column{
		{Name: "id", Kind: "int"},
		{Name: "name", Kind: "varchar", Length: &varcharLen},
	}
	payload := make([]byte, 16)
	binary.LittleEndian.PutUint64(payload[0:8], 42)
	binary.LittleEndian.PutUint64(payload[8:16], 99)
	offsets := make([]byte, 12)
	binary.LittleEndian.PutUint32(offsets[0:4], 0)
	binary.LittleEndian.PutUint32(offsets[4:8], 5)
	binary.LittleEndian.PutUint32(offsets[8:12], 5)
	batch := &kernel.TypedBatch{
		RowCount: 2,
		Columns: []kernel.TypedColumn{
			{Kind: 1, Nulls: []byte{0b00000011}, Payload: payload},
			{Kind: 9, Nulls: []byte{0b00000001}, OffsetBytes: offsets, Payload: []byte("hello")},
		},
	}
	for _, bin := range []bool{false, true} {
		buffered := typedResult{binary: bin}
		if err := buffered.schema(cols); err != nil {
			t.Fatal(err)
		}
		if err := buffered.batch(batch); err != nil {
			t.Fatal(err)
		}
		var emitted [][]byte
		streamed := typedResult{
			binary: bin,
			emit: func(row []byte) error {
				emitted = append(emitted, append([]byte(nil), row...))
				return nil
			},
		}
		if err := streamed.schema(cols); err != nil {
			t.Fatal(err)
		}
		if err := streamed.batch(batch); err != nil {
			t.Fatal(err)
		}
		if len(streamed.rs.RowDatas) != 0 {
			t.Fatalf("binary=%v: streamed mode buffered %d rows in RowDatas", bin, len(streamed.rs.RowDatas))
		}
		if len(emitted) != len(buffered.rs.RowDatas) {
			t.Fatalf("binary=%v: emitted=%d, want %d", bin, len(emitted), len(buffered.rs.RowDatas))
		}
		for i := range emitted {
			if !bytes.Equal(emitted[i], buffered.rs.RowDatas[i]) {
				t.Fatalf("binary=%v row %d mismatch: got %x want %x", bin, i, emitted[i], buffered.rs.RowDatas[i])
			}
		}
	}
}

const jsonContinuationSQL = "SELECT result AS id,repeat('x',60000) AS body,f FROM generate_series(1,300) g CROSS JOIN json_fixture ORDER BY id"
const jsonFixtureCreate = "CREATE TEMPORARY TABLE json_fixture(f FLOAT(6,2))"
const jsonFixtureInsert = "INSERT INTO json_fixture VALUES(1.25)"

func TestJSONContinuationClient(t *testing.T) {
	address := longDataServer(t)
	c, err := client.Connect(address, "fixture", "fixture-only", "default")
	if err != nil {
		t.Fatal(err)
	}
	defer c.Close()
	query := func(q string) *mysql.Result {
		t.Helper()
		r, err := c.Execute(q)
		if err != nil {
			t.Fatal(q, err)
		}
		return r
	}
	sql := strings.Replace(jsonContinuationSQL, "body,f",
		"body,f,CASE WHEN result=150 THEN NULL WHEN result=151 THEN '' ELSE '你好\"' END AS note", 1)
	query(jsonFixtureCreate)
	query(jsonFixtureInsert)
	query("PREPARE j FROM '" + strings.ReplaceAll(sql, "'", "''") + "'")
	p, err := c.Prepare(sql)
	if err != nil {
		t.Fatal(err)
	}
	defer p.Close()
	binary, err := p.Execute()
	if err != nil {
		t.Fatal(err)
	}
	direct := query(sql)
	preparedFields, err := p.GetColumnFields()
	if err != nil || len(preparedFields) != len(direct.Fields) {
		t.Fatalf("binary prepare metadata: %d fields, %v", len(preparedFields), err)
	}
	wantBody := strings.Repeat("x", 60000)
	for i, r := range []*mysql.Result{direct, query("EXECUTE j"), binary} {
		if r.RowNumber() != 300 || r.ColumnNumber() != 4 {
			t.Fatalf("entry %d: %d rows, %d columns", i, r.RowNumber(), r.ColumnNumber())
		}
		for j, f := range r.Fields {
			if !bytes.Equal(f.Dump(), direct.Fields[j].Dump()) || !bytes.Equal(f.Dump(), preparedFields[j].Dump()) {
				t.Fatalf("entry %d field %d: %+v, direct=%+v prepared=%+v", i, j, f, direct.Fields[j], preparedFields[j])
			}
		}
		if f := r.Fields[2]; string(f.Name) != "f" || f.Type != mysql.MYSQL_TYPE_FLOAT || f.ColumnLength != 6 || f.Decimal != 2 {
			t.Fatalf("entry %d FLOAT(6,2) metadata: %+v", i, f)
		}
		for j := range 300 {
			id, err := r.GetInt(j, 0)
			if err != nil || id != int64(j+1) {
				t.Fatalf("entry %d row %d: %d %v", i, j, id, err)
			}
			payload, err := r.GetString(j, 1)
			if err != nil || payload != wantBody {
				t.Fatalf("entry %d row %d: %d payload bytes, %v", i, j, len(payload), err)
			}
			value, err := r.GetFloat(j, 2)
			if err != nil || value != 1.25 {
				t.Fatalf("entry %d row %d: %v %v", i, j, value, err)
			}
			null, err := r.IsNull(j, 3)
			if err != nil || null != (id == 150) {
				t.Fatalf("entry %d row %d: note NULL=%v, %v", i, j, null, err)
			}
			if !null {
				want := "你好\""
				if id == 151 {
					want = ""
				}
				note, err := r.GetString(j, 3)
				if err != nil || note != want {
					t.Fatalf("entry %d row %d: note=%q, %v", i, j, note, err)
				}
			}
		}
		t.Logf("continuation wire entry %d SHA256=%x", i, streamHash(r))
	}
	const held = jsonResultSpillLimit - 1
	err = func() error {
		jsonResultSpillBytes.Add(held)
		defer jsonResultSpillBytes.Add(-held)
		_, err := c.Execute(sql)
		return err
	}()
	var limit *mysql.MyError
	if !errors.As(err, &limit) || limit.Code != 1037 || limit.State != "HY001" || limit.Message != "JSON result spill budget exceeded" {
		t.Fatalf("expected pre-frame JSON staging limit: %v", err)
	}
	query("SELECT 9")

	oversizedFields := strings.Repeat(",CASE WHEN result=2 THEN repeat('a',60000) ELSE 'ok' END", 140)
	lateSQL := "SELECT f,CAST('01:02:03.120' AS TIME(3)) AS duration" + oversizedFields + " FROM generate_series(1,2) g CROSS JOIN json_fixture"
	query("PREPARE too_wide FROM '" + strings.ReplaceAll(lateSQL, "'", "''") + "'")
	late, err := c.Prepare(lateSQL)
	if err != nil {
		t.Fatalf("binary prepare of late oversized row: %v", err)
	}
	defer late.Close()
	checkLateError := func(r *mysql.Result, err error) {
		t.Helper()
		var native *mysql.MyError
		if r != nil || !errors.As(err, &native) || native.Code != 1037 || native.State != "HY001" ||
			native.Message != "serialized result exceeds 8 MiB" {
			t.Fatalf("expected execution error before result, got result=%v err=%v", r != nil, err)
		}
		if used := jsonResultSpillBytes.Load(); used != 0 {
			t.Fatalf("failed execution retained %d bytes of staging", used)
		}
		t.Logf("late execution error %d/%s: %s", native.Code, native.State, native.Message)
		query("SELECT 9")
	}
	checkLateError(c.Execute(lateSQL))
	checkLateError(c.Execute("EXECUTE too_wide"))
	checkLateError(late.Execute())
}

func TestJSONContinuationCallbackAndReuse(t *testing.T) {
	s := streamSession(t, jsonFixtureCreate, jsonFixtureInsert)
	ctx, cancel := context.WithCancel(context.Background())
	defer cancel()
	rejectTyped := func() error { return errors.New("expected a JSON continuation") }
	run := func(ctx context.Context, consume func(kernel.Reply) error) (kernel.Reply, bool, error) {
		return s.ExecuteStreamWithJSON(ctx, jsonContinuationSQL, false, nil,
			func([]kernel.Column) error { return rejectTyped() },
			func(*kernel.TypedBatch) error { return rejectTyped() }, consume)
	}

	frames, rows := 0, 0
	reply, typed, err := run(context.Background(), func(frame kernel.Reply) error {
		frames++
		for _, row := range frame.Rows {
			rows++
			if string(row[0].Value) != strconv.Itoa(rows) {
				return fmt.Errorf("row %d has id %s", rows, row[0].Value)
			}
		}
		return nil
	})
	if err != nil || typed || frames < 2 || rows != 300 || len(reply.Rows) != 0 || reply.Cursor != 0 {
		t.Fatalf("typed=%t frames=%d rows=%d retained=%d cursor=%d err=%v", typed, frames, rows, len(reply.Rows), reply.Cursor, err)
	}
	t.Logf("JSON callbacks=%d ordered rows=%d retained rows=%d", frames, rows, len(reply.Rows))

	failed := errors.New("synthetic consumer failure")
	calls := 0
	_, _, err = run(context.Background(), func(kernel.Reply) error {
		calls++
		if calls == 2 {
			return failed
		}
		return nil
	})
	if !errors.Is(err, failed) || calls != 2 {
		t.Fatalf("callback failure after %d frames: %v", calls, err)
	}
	calls = 0
	_, _, err = run(ctx, func(kernel.Reply) error {
		calls++
		cancel()
		return nil
	})
	if !errors.Is(err, context.Canceled) || calls != 1 {
		t.Fatalf("cancel after %d frames: %v", calls, err)
	}
	if _, err := s.Execute(context.Background(), "SELECT 9"); err != nil {
		t.Fatal(err)
	}
}

func TestJSONContinuationSlowClientDisconnect(t *testing.T) {
	address := longDataServer(t)
	connect := func() *client.Conn {
		t.Helper()
		c, err := client.Connect(address, "fixture", "fixture-only", "default")
		if err != nil {
			t.Fatal(err)
		}
		return c
	}
	slow, other := connect(), connect()
	defer slow.Conn.Conn.Close()
	defer other.Close()
	for _, setup := range []string{jsonFixtureCreate, jsonFixtureInsert} {
		if _, err := slow.Execute(setup); err != nil {
			t.Fatal(err)
		}
	}
	entered, resume, done := make(chan struct{}), make(chan struct{}), make(chan error, 1)
	defer close(resume)
	go func() {
		defer slow.Close()
		done <- slow.ExecuteSelectStreaming(jsonContinuationSQL, &mysql.Result{}, func([]mysql.FieldValue) error {
			close(entered)
			<-resume
			return errors.New("stop reading")
		}, nil)
	}()
	select {
	case <-entered:
	case err := <-done:
		t.Fatalf("stream ended before first row: %v", err)
	case <-time.After(10 * time.Second):
		t.Fatal("no first row")
	}
	if used := jsonResultSpillBytes.Load(); used <= kernel.MaxResultBytes {
		t.Fatalf("slow client holds %d bytes of JSON staging", used)
	}
	r, err := other.Execute("SELECT 9")
	if err != nil || r.RowNumber() != 1 {
		t.Fatalf("concurrent session: %v", err)
	}
	// Close the underlying socket while the reader is held in its callback.
	slow.Conn.Conn.Close()
	deadline := time.Now().Add(5 * time.Second)
	for jsonResultSpillBytes.Load() != 0 && time.Now().Before(deadline) {
		time.Sleep(10 * time.Millisecond)
	}
	if used := jsonResultSpillBytes.Load(); used != 0 {
		t.Fatalf("disconnect retained %d bytes", used)
	}
	t.Log("other session completed while the client held the staged result; disconnect released it")
}
