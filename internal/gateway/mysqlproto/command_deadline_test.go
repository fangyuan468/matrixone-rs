package server

import (
	"bytes"
	"net"
	"testing"
	"time"

	"github.com/go-mysql-org/go-mysql/mysql"
	"github.com/go-mysql-org/go-mysql/packet"
)

type commandDeadlineConn struct {
	net.Conn
	input         *bytes.Reader
	deadline      time.Time
	writeDeadline time.Time
	output        bytes.Buffer
}

func (c *commandDeadlineConn) Read(b []byte) (int, error)  { return c.input.Read(b) }
func (c *commandDeadlineConn) Write(b []byte) (int, error) { return c.output.Write(b) }
func (c *commandDeadlineConn) SetDeadline(d time.Time) error {
	c.deadline = d
	c.writeDeadline = d
	return nil
}
func (c *commandDeadlineConn) SetWriteDeadline(d time.Time) error {
	c.writeDeadline = d
	return nil
}

type commandDeadlineHandler struct {
	EmptyHandler
	check func()
}

func (h commandDeadlineHandler) HandleQuery(string) (*mysql.Result, error) {
	h.check()
	return nil, nil
}

func TestCommandSeparatesExecutionAndResponseDeadline(t *testing.T) {
	conn := &commandDeadlineConn{
		input:    bytes.NewReader([]byte{2, 0, 0, 0, mysql.COM_QUERY, 'x'}),
		deadline: time.Now().Add(time.Second),
	}
	h := commandDeadlineHandler{check: func() {
		if !conn.deadline.IsZero() || !conn.writeDeadline.IsZero() {
			t.Fatal("command packet deadline remained active during execution")
		}
	}}
	wire := &Conn{Conn: packet.NewTLSConn(conn), h: h}
	if err := wire.HandleCommandWithDeadlines(30 * time.Second); err != nil {
		t.Fatal(err)
	}
	if remaining := time.Until(conn.writeDeadline); remaining <= 25*time.Second || remaining > 30*time.Second || conn.output.Len() == 0 {
		t.Fatalf("write remaining=%v, response bytes=%d", remaining, conn.output.Len())
	}
}
