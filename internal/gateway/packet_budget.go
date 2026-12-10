package gateway

import (
	"bufio"
	"encoding/binary"
	"errors"
	"io"
	"net"
	"time"

	"github.com/fangyuan468/matrixone-rs/internal/kernel"
	"github.com/go-mysql-org/go-mysql/mysql"
)

const commandWireBudget = 4 * 1024 * 1024
const localWireBudget = 256 * 1024 * 1024
const maxPreparedStatements = 32

// boundedConn guards uncompressed MySQL frames before go-mysql allocates their
// declared body. The listener currently negotiates neither TLS nor compression.
type boundedConn struct {
	net.Conn
	waitingForCommand bool
	remaining         int
	reader            *bufio.Reader
	ahead             []byte
	header            [4]byte
	headerPos         int
	bodyLeft          int
	active            bool
	command           bool
	local             bool
	prefix            [7]byte
	prefixLen         int
	prefixPos         int
	commandID         uint32
	commandOp         byte
	hasID             bool
	longData          map[uint32]int
}

// boundedInput replays bytes observed while a query was running, after bytes
// already buffered by reader. Only the connection goroutine accesses ahead.
type boundedInput struct{ c *boundedConn }

func (r boundedInput) Read(p []byte) (int, error) {
	if len(r.c.ahead) != 0 {
		n := copy(p, r.c.ahead)
		r.c.ahead = r.c.ahead[n:]
		if len(r.c.ahead) == 0 {
			r.c.ahead = nil
		}
		return n, nil
	}
	return r.c.Conn.Read(p)
}

func (c *boundedConn) beginCommand() {
	c.remaining = commandWireBudget
	c.command = true
	c.local = false
	c.commandOp, c.commandID = 0, 0
	c.hasID = false
}

func (c *boundedConn) beginLocal() {
	c.remaining = localWireBudget
	c.command = false
	c.local = true
}

func (c *boundedConn) budgetError() error {
	if c.local {
		return errors.New("LOCAL stream exceeds 256 MiB wire budget")
	}
	return errors.New("command exceeds 4 MiB wire budget")
}

func (c *boundedConn) finishCommand() {
	if c.hasID && (c.commandOp == mysql.COM_STMT_RESET || c.commandOp == mysql.COM_STMT_CLOSE) {
		c.releaseLongData(c.commandID)
	}
}

func (c *boundedConn) releaseLongData(id uint32) {
	delete(c.longData, id)
}

// Record long parameter bytes before go-mysql appends them across commands.
// Invalid statement and parameter IDs are conservatively charged as well.
func (c *boundedConn) accountCommand(length int) error {
	c.prefixLen = min(length, len(c.prefix))
	c.prefixPos = 0
	if _, err := io.ReadFull(c.reader, c.prefix[:c.prefixLen]); err != nil {
		return err
	}
	if c.prefixLen == 0 {
		return nil
	}
	c.commandOp = c.prefix[0]
	if c.prefixLen < 5 {
		return nil
	}
	c.commandID = binary.LittleEndian.Uint32(c.prefix[1:5])
	c.hasID = true
	if c.commandOp != mysql.COM_STMT_SEND_LONG_DATA || c.prefixLen < 7 || length == 7 {
		return nil
	}
	amount := length - 7
	if c.longData == nil {
		c.longData = make(map[uint32]int)
	}
	if _, ok := c.longData[c.commandID]; !ok && len(c.longData) >= maxPreparedStatements {
		return errors.New("too many prepared statements with long data")
	}
	if amount > kernel.MaxPreparedLongDataBytes-c.longData[c.commandID] {
		return errors.New("prepared long data exceeds 4 MiB statement budget")
	}
	c.longData[c.commandID] += amount
	return nil
}

func (c *boundedConn) Read(p []byte) (int, error) {
	if len(p) == 0 {
		return 0, nil
	}
	if c.reader == nil {
		c.reader = bufio.NewReader(boundedInput{c})
	}
	if !c.active {
		if c.waitingForCommand {
			if _, err := c.reader.Peek(1); err != nil {
				return 0, err
			}
			c.waitingForCommand = false
			// The idle wait ends at the first byte. Bound the rest of the command.
			if err := c.SetReadDeadline(time.Now().Add(30 * time.Second)); err != nil {
				return 0, err
			}
		}
		if c.remaining < len(c.header) {
			return 0, c.budgetError()
		}
		if _, err := io.ReadFull(c.reader, c.header[:]); err != nil {
			return 0, err
		}
		length := int(c.header[0]) | int(c.header[1])<<8 | int(c.header[2])<<16
		if length > c.remaining-len(c.header) {
			return 0, c.budgetError()
		}
		c.prefixLen, c.prefixPos = 0, 0
		if c.command {
			if err := c.accountCommand(length); err != nil {
				return 0, err
			}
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
	if c.prefixPos < c.prefixLen {
		n := copy(p, c.prefix[c.prefixPos:c.prefixLen])
		c.prefixPos += n
		c.bodyLeft -= n
		c.remaining -= n
		if c.bodyLeft == 0 {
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
