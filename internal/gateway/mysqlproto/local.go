package server

import (
	"fmt"
	"io"
)

// LocalInfile requests a client file and forwards individual physical frames.
// The caller owns read deadlines and must close the connection on any error.
func (c *Conn) LocalInfile(path string, consume func([]byte) error) error {
	request := append([]byte{0, 0, 0, 0, 0xfb}, []byte(path)...)
	if err := c.WritePacket(request); err != nil {
		return err
	}
	var header [4]byte
	buffer := make([]byte, 32*1024)
	for {
		if _, err := io.ReadFull(c.Conn.Conn, header[:]); err != nil {
			return err
		}
		if header[3] != c.Conn.Sequence {
			return fmt.Errorf("invalid LOCAL packet sequence")
		}
		c.Conn.Sequence++
		length := int(header[0]) | int(header[1])<<8 | int(header[2])<<16
		if length == 0 {
			return nil
		}
		for length > 0 {
			n := min(length, len(buffer))
			if _, err := io.ReadFull(c.Conn.Conn, buffer[:n]); err != nil {
				return err
			}
			if err := consume(buffer[:n]); err != nil {
				return err
			}
			length -= n
		}
	}
}
