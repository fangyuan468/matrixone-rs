package server

import (
	"bytes"
	"io"
	"net"
	"testing"
	"time"

	"github.com/go-mysql-org/go-mysql/mysql"
	"github.com/go-mysql-org/go-mysql/packet"
)

type recordedWrite struct {
	sequences []byte
	payloads  [][]byte
}

type resultWriteRecorder struct {
	net.Conn
	writes []recordedWrite
	closed bool
}

func (c *resultWriteRecorder) SetWriteDeadline(time.Time) error { return nil }
func (c *resultWriteRecorder) Close() error                     { c.closed = true; return nil }

func (c *resultWriteRecorder) Write(p []byte) (int, error) {
	size := len(p)
	write := recordedWrite{}
	for len(p) > 0 {
		if len(p) < 4 {
			return 0, io.ErrUnexpectedEOF
		}
		length := int(p[0]) | int(p[1])<<8 | int(p[2])<<16
		if len(p) < 4+length {
			return 0, io.ErrUnexpectedEOF
		}
		write.sequences = append(write.sequences, p[3])
		write.payloads = append(write.payloads, append([]byte(nil), p[4:4+length]...))
		p = p[4+length:]
	}
	c.writes = append(c.writes, write)
	return size, nil
}

func TestResultsetFlushesLastRowWithEOF(t *testing.T) {
	recorder := &resultWriteRecorder{}
	c := &Conn{Conn: packet.NewConn(recorder), capability: mysql.CLIENT_PROTOCOL_41}
	c.Sequence = 1
	rs := mysql.NewResultset(1)
	rs.Fields[0] = &mysql.Field{Name: []byte("@@max_allowed_packet"), Type: mysql.MYSQL_TYPE_BLOB, Charset: 33}
	rs.FieldNames["@@max_allowed_packet"] = 0
	rs.RowDatas = append(rs.RowDatas, append([]byte{7}, []byte("4194304")...))
	if err := c.writeResultset(rs); err != nil {
		t.Fatal(err)
	}
	if len(recorder.writes) == 0 {
		t.Fatal("resultset produced no socket write")
	}
	sequence := byte(1)
	for _, write := range recorder.writes {
		for _, actual := range write.sequences {
			if actual != sequence {
				t.Fatalf("packet sequence=%d, want %d", actual, sequence)
			}
			sequence++
		}
	}
	if sequence != 6 {
		t.Fatalf("response contains %d packets, want 5", sequence-1)
	}
	last := recorder.writes[len(recorder.writes)-1]
	if len(last.payloads) < 2 || string(last.payloads[len(last.payloads)-2]) != "\x074194304" || string(last.payloads[len(last.payloads)-1]) != "\xfe\x00\x00\x00\x00" {
		t.Fatalf("last row and EOF crossed socket writes: %#v", last.payloads)
	}
}

type streamWriteRecorder struct {
	net.Conn
	writeCalls int
	buf        bytes.Buffer
	closed     bool
}

func (c *streamWriteRecorder) Write(p []byte) (int, error) {
	c.writeCalls++
	return c.buf.Write(p)
}
func (c *streamWriteRecorder) SetWriteDeadline(time.Time) error { return nil }
func (c *streamWriteRecorder) Close() error                     { c.closed = true; return nil }

func TestResultsetStreamWritesIncrementallyAndUpdatesFinalStatus(t *testing.T) {
	recorder := &streamWriteRecorder{}
	c := &Conn{Conn: packet.NewConn(recorder), capability: mysql.CLIENT_PROTOCOL_41}
	c.Sequence = 1
	fields := []*mysql.Field{{Name: []byte("v"), Type: mysql.MYSQL_TYPE_VAR_STRING, Charset: 33}}
	stream, err := c.BeginResultsetStream(fields, time.Second)
	if err != nil {
		t.Fatal(err)
	}
	payload := append([]byte{252, 0x00, 0x04}, bytes.Repeat([]byte("a"), 1024)...)
	for i := 0; i < 40; i++ {
		if err := stream.WriteRow(payload); err != nil {
			t.Fatal(err)
		}
	}
	if recorder.writeCalls == 0 {
		t.Fatal("expected incremental socket flushes before Finish for >16 KiB stream")
	}
	// Update status before Finish (matching STATUS frame arriving after BATCH frames).
	c.SetStatus(mysql.SERVER_STATUS_IN_TRANS)
	if err := stream.Finish(); err != nil {
		t.Fatal(err)
	}
	if c.Conn.Conn != recorder {
		t.Fatal("underlying socket was not restored after Finish")
	}
	raw := recorder.buf.Bytes()
	totalPackets := 0
	seq := byte(1)
	var lastPayload []byte
	for len(raw) > 0 {
		if len(raw) < 4 {
			t.Fatalf("truncated packet header (%d bytes left)", len(raw))
		}
		length := int(raw[0]) | int(raw[1])<<8 | int(raw[2])<<16
		if len(raw) < 4+length {
			t.Fatalf("truncated packet body: have %d want %d", len(raw)-4, length)
		}
		if raw[3] != seq {
			t.Fatalf("packet sequence=%d, want %d", raw[3], seq)
		}
		lastPayload = raw[4 : 4+length]
		raw = raw[4+length:]
		seq++
		totalPackets++
	}
	// 1 col count + 1 field + 1 field EOF + 40 rows + 1 final EOF = 44 packets
	if totalPackets != 44 {
		t.Fatalf("total packets=%d, want 44", totalPackets)
	}
	wantEOF := []byte{0xfe, 0x00, 0x00, byte(mysql.SERVER_STATUS_IN_TRANS), 0x00}
	if !bytes.Equal(lastPayload, wantEOF) {
		t.Fatalf("final EOF=%x, want %x", lastPayload, wantEOF)
	}
}

func TestResultsetStreamAbortClosesConnection(t *testing.T) {
	recorder := &resultWriteRecorder{}
	c := &Conn{Conn: packet.NewConn(recorder), capability: mysql.CLIENT_PROTOCOL_41}
	fields := []*mysql.Field{{Name: []byte("v"), Type: mysql.MYSQL_TYPE_LONG}}
	stream, err := c.BeginResultsetStream(fields, 0)
	if err != nil {
		t.Fatal(err)
	}
	stream.Abort()
	if !recorder.closed || c.Conn != nil {
		t.Fatal("Abort did not close connection")
	}
	if err := stream.WriteRow([]byte{1, '1'}); err == nil {
		t.Fatal("WriteRow after Abort should fail")
	}
}
