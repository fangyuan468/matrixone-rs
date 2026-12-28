package server

import (
	"bufio"
	"errors"
	"fmt"
	"net"
	"time"

	"github.com/go-mysql-org/go-mysql/mysql"
)

// StreamedResult is a sentinel returned by Handler methods when the response
// packets have already been streamed directly to the client connection.
var StreamedResult = &mysql.Result{}

func (c *Conn) writeOK(r *mysql.Result) error {
	if r == nil {
		r = mysql.NewResultReserveResultset(0)
	}

	r.Status |= c.status

	data := make([]byte, 4, 32)

	data = append(data, mysql.OK_HEADER)

	data = append(data, mysql.PutLengthEncodedInt(r.AffectedRows)...)
	data = append(data, mysql.PutLengthEncodedInt(r.InsertId)...)

	if c.capability&mysql.CLIENT_PROTOCOL_41 > 0 {
		data = append(data, byte(r.Status), byte(r.Status>>8))
		data = append(data, byte(r.Warnings), byte(r.Warnings>>8))
	}

	if c.capability&mysql.CLIENT_SESSION_TRACK > 0 {
		data = mysql.AppendOKSessionTrackSuffix(data, r)
	}

	return c.WritePacket(data)
}

func (c *Conn) writeError(e error) error {
	var m *mysql.MyError
	if !errors.As(e, &m) {
		m = mysql.NewError(mysql.ER_UNKNOWN_ERROR, e.Error())
	}

	data := make([]byte, 4, 16+len(m.Message))

	data = append(data, mysql.ERR_HEADER)
	data = append(data, byte(m.Code), byte(m.Code>>8))

	if c.capability&mysql.CLIENT_PROTOCOL_41 > 0 {
		data = append(data, '#')
		data = append(data, m.State...)
	}

	data = append(data, m.Message...)

	return c.WritePacket(data)
}

func (c *Conn) writeEOF() error {
	data := make([]byte, 4, 9)

	data = append(data, mysql.EOF_HEADER)
	if c.capability&mysql.CLIENT_PROTOCOL_41 > 0 {
		data = append(data, 0, 0)
		data = append(data, byte(c.status), byte(c.status>>8))
	}

	return c.WritePacket(data)
}

// see: https://dev.mysql.com/doc/dev/mysql-server/latest/page_protocol_connection_phase_packets_protocol_auth_switch_request.html
func (c *Conn) writeAuthSwitchRequest(newAuthPluginName string) error {
	c.authPluginName = newAuthPluginName
	data := make([]byte, 4)
	data = append(data, mysql.EOF_HEADER)
	data = append(data, []byte(newAuthPluginName)...)
	data = append(data, 0x00)
	// new auth data
	challenge, err := secureChallenge()
	if err != nil {
		return err
	}
	c.salt = challenge
	data = append(data, c.salt...)
	// the online doc states it's a string.EOF, however, the actual MySQL server add a \NUL to the end, without it, the
	// official MySQL client will fail.
	data = append(data, 0x00)
	return c.WritePacket(data)
}

// see: https://dev.mysql.com/doc/dev/mysql-server/latest/page_protocol_connection_phase_packets_protocol_auth_switch_response.html
func (c *Conn) readAuthSwitchRequestResponse() ([]byte, error) {
	data, err := c.ReadPacket()
	if err != nil {
		return nil, err
	}
	if len(data) == 1 && data[0] == 0x00 {
		// \NUL
		return make([]byte, 0), nil
	}
	return data, nil
}

type bufferedResultConn struct {
	net.Conn
	writer *bufio.Writer
}

func (c *bufferedResultConn) Write(p []byte) (int, error) {
	return c.writer.Write(p)
}

// ResultsetStream writes a MySQL resultset incrementally without buffering all
// rows in memory. Callers must invoke Finish or Abort once BeginResultsetStream
// succeeds.
type ResultsetStream struct {
	conn         *Conn
	socket       net.Conn
	writer       *bufio.Writer
	data         []byte
	writeTimeout time.Duration
	finished     bool
}

func (c *Conn) BeginResultsetStream(fields []*mysql.Field, writeTimeout time.Duration) (*ResultsetStream, error) {
	if c.Conn == nil || c.Closed() {
		return nil, fmt.Errorf("connection closed")
	}
	socket := c.Conn.Conn
	if writeTimeout > 0 {
		if err := socket.SetWriteDeadline(time.Now().Add(writeTimeout)); err != nil {
			return nil, err
		}
	}
	writer := bufio.NewWriterSize(socket, 16*1024)
	c.Conn.Conn = &bufferedResultConn{Conn: socket, writer: writer}
	s := &ResultsetStream{
		conn:         c,
		socket:       socket,
		writer:       writer,
		data:         make([]byte, 4, 1024),
		writeTimeout: writeTimeout,
	}
	columnLen := mysql.PutLengthEncodedInt(uint64(len(fields)))
	s.data = append(s.data[:4], columnLen...)
	if err := c.WritePacket(s.data); err != nil {
		s.Abort()
		return nil, err
	}
	if err := c.writeFieldList(fields, s.data); err != nil {
		s.Abort()
		return nil, err
	}
	return s, nil
}

func (s *ResultsetStream) RefreshWriteDeadline() error {
	if s.finished || s.writeTimeout <= 0 {
		return nil
	}
	return s.socket.SetWriteDeadline(time.Now().Add(s.writeTimeout))
}

func (s *ResultsetStream) WriteRow(row []byte) error {
	if s.finished {
		return fmt.Errorf("resultset stream already finished")
	}
	s.data = append(s.data[:4], row...)
	return s.conn.WritePacket(s.data)
}

func (s *ResultsetStream) Finish() error {
	if s.finished {
		return nil
	}
	if err := s.RefreshWriteDeadline(); err != nil {
		s.Abort()
		return err
	}
	s.finished = true
	if err := s.conn.writeEOF(); err != nil {
		if s.conn.Conn != nil {
			s.conn.Conn.Conn = s.socket
			s.conn.Close()
			s.conn.Conn = nil
		}
		return err
	}
	err := s.writer.Flush()
	if s.conn.Conn != nil {
		s.conn.Conn.Conn = s.socket
		if err != nil {
			s.conn.Close()
			s.conn.Conn = nil
		}
	}
	return err
}

func (s *ResultsetStream) Abort() {
	if s.finished {
		return
	}
	s.finished = true
	if s.conn.Conn != nil {
		s.conn.Conn.Conn = s.socket
		s.conn.Close()
		s.conn.Conn = nil
	}
}

func (c *Conn) writeResultset(r *mysql.Resultset) (err error) {
	// Match MO response batching so legacy borrowed-row readers can consume
	// a small final row and its EOF before the next socket read.
	socket := c.Conn.Conn
	writer := bufio.NewWriterSize(socket, 16*1024)
	c.Conn.Conn = &bufferedResultConn{Conn: socket, writer: writer}
	defer func() {
		c.Conn.Conn = socket
		if flushErr := writer.Flush(); err == nil {
			err = flushErr
		}
	}()
	return c.writeResultsetPackets(r)
}

func (c *Conn) writeResultsetPackets(r *mysql.Resultset) error {
	columnLen := mysql.PutLengthEncodedInt(uint64(len(r.Fields)))

	data := make([]byte, 4, 1024)

	data = append(data, columnLen...)
	if err := c.WritePacket(data); err != nil {
		return err
	}

	if err := c.writeFieldList(r.Fields, data); err != nil {
		return err
	}

	for _, v := range r.RowDatas {
		data = data[0:4]
		data = append(data, v...)
		if err := c.WritePacket(data); err != nil {
			return err
		}
	}

	return c.writeEOF()
}

func (c *Conn) writeFieldList(fs []*mysql.Field, data []byte) error {
	if data == nil {
		data = make([]byte, 4, 1024)
	}

	for _, v := range fs {
		data = data[0:4]
		data = append(data, v.Dump()...)
		if err := c.WritePacket(data); err != nil {
			return err
		}
	}

	if err := c.writeEOF(); err != nil {
		return err
	}
	return nil
}

type noResponse struct{}

func (c *Conn) WriteValue(value any) error {
	switch v := value.(type) {
	case noResponse:
		return nil
	case error:
		return c.writeError(v)
	case nil:
		return c.writeOK(nil)
	case *mysql.Result:
		if v == StreamedResult {
			return nil
		}
		if v != nil && v.HasResultset() {
			return c.writeResultset(v.Resultset)
		}
		return c.writeOK(v)
	case []*mysql.Field:
		return c.writeFieldList(v, nil)
	case *Stmt:
		return c.writePrepare(v)
	default:
		return fmt.Errorf("invalid response type %T", value)
	}
}
