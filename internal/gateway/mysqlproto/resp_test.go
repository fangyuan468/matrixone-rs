package server

import (
	"io"
	"net"
	"testing"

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
}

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
