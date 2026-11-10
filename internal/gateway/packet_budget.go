package gateway

import (
	"bufio"
	"errors"
	"io"
	"net"
)

const commandWireBudget = 128 * 1024

// boundedConn guards uncompressed MySQL frames before go-mysql allocates their
// declared body. The listener currently negotiates neither TLS nor compression.
type boundedConn struct {
	net.Conn
	remaining int
	reader    *bufio.Reader
	header    [4]byte
	headerPos int
	bodyLeft  int
	active    bool
}

func (c *boundedConn) Read(p []byte) (int, error) {
	if len(p) == 0 {
		return 0, nil
	}
	if c.reader == nil {
		c.reader = bufio.NewReader(c.Conn)
	}
	if !c.active {
		if c.remaining < len(c.header) {
			return 0, errors.New("command exceeds 128 KiB wire budget")
		}
		if _, err := io.ReadFull(c.reader, c.header[:]); err != nil {
			return 0, err
		}
		length := int(c.header[0]) | int(c.header[1])<<8 | int(c.header[2])<<16
		if length > c.remaining-len(c.header) {
			return 0, errors.New("packet exceeds 128 KiB wire budget")
		}
		c.headerPos, c.bodyLeft, c.active = 0, length, true
	}
	if c.headerPos < len(c.header) {
		n := copy(p, c.header[c.headerPos:])
		c.headerPos += n
		c.remaining -= n
		if c.headerPos == len(c.header) && c.bodyLeft == 0 {
			c.active = false
		}
		return n, nil
	}
	if len(p) > c.bodyLeft {
		p = p[:c.bodyLeft]
	}
	n, err := c.reader.Read(p)
	c.bodyLeft -= n
	c.remaining -= n
	if c.bodyLeft == 0 {
		c.active = false
	}
	return n, err
}
