package server

import (
	"encoding/binary"
	"fmt"
	"math"
	"strconv"

	"github.com/go-mysql-org/go-mysql/mysql"
	"github.com/go-mysql-org/go-mysql/stmt"
	"github.com/pingcap/errors"
)

var (
	paramFieldData  = (&mysql.Field{Name: []byte("?")}).Dump()
	columnFieldData = (&mysql.Field{}).Dump()
)

type Stmt struct {
	Query      string
	Args       []any
	paramTypes []byte
	longData   []bool

	Context any

	// PreparedStmt contains common fields shared with client.Stmt for proxy passthrough
	stmt.PreparedStmt
}

func (s *Stmt) Rest(params int, columns int, context any) {
	s.Params = params
	s.Columns = columns
	s.Context = context
	s.paramTypes = nil
	s.ResetParams()
}

func (s *Stmt) ResetParams() {
	s.Args = make([]any, s.Params)
	s.longData = make([]bool, s.Params)
}

func (c *Conn) writePrepare(s *Stmt) error {
	data := make([]byte, 4, 128)

	// status ok
	data = append(data, 0)
	// stmt id
	data = append(data, mysql.Uint32ToBytes(s.ID)...)
	// number columns
	data = append(data, mysql.Uint16ToBytes(uint16(s.Columns))...)
	// number params
	data = append(data, mysql.Uint16ToBytes(uint16(s.Params))...)
	// filter [00]
	data = append(data, 0)
	// warning count
	data = append(data, 0, 0)

	if err := c.WritePacket(data); err != nil {
		return err
	}

	if s.Params > 0 {
		for i := 0; i < s.Params; i++ {
			data = data[0:4]
			if s.RawParamFields != nil && i < len(s.RawParamFields) {
				data = append(data, s.RawParamFields[i]...)
			} else {
				data = append(data, paramFieldData...)
			}

			if err := c.WritePacket(data); err != nil {
				return errors.Trace(err)
			}
		}

		if err := c.writeEOF(); err != nil {
			return err
		}
	}

	if s.Columns > 0 {
		for i := 0; i < s.Columns; i++ {
			data = data[0:4]
			if s.RawColumnFields != nil && i < len(s.RawColumnFields) {
				data = append(data, s.RawColumnFields[i]...)
			} else {
				data = append(data, columnFieldData...)
			}

			if err := c.WritePacket(data); err != nil {
				return errors.Trace(err)
			}
		}

		if err := c.writeEOF(); err != nil {
			return err
		}
	}
	return nil
}

func (c *Conn) handleStmtExecute(data []byte) (*mysql.Result, error) {
	if len(data) < 9 {
		return nil, mysql.ErrMalformPacket
	}

	pos := 0
	id := binary.LittleEndian.Uint32(data[0:4])
	pos += 4

	s, ok := c.stmts[id]
	if !ok {
		return nil, mysql.NewDefaultError(mysql.ER_UNKNOWN_STMT_HANDLER, 5,
			strconv.FormatUint(uint64(id), 10), "stmt_execute")
	}

	flag := data[pos]
	pos++
	// Supported types:
	// - CURSOR_TYPE_NO_CURSOR
	// - PARAMETER_COUNT_AVAILABLE

	// Make sure the first 4 bits are 0.
	if flag>>4 != 0 {
		return nil, mysql.NewError(mysql.ER_UNKNOWN_ERROR, fmt.Sprintf("unsupported flags 0x%x", flag))
	}

	// Test for unsupported flags in the remaining 4 bits.
	if flag&mysql.CURSOR_TYPE_READ_ONLY > 0 {
		return nil, mysql.NewError(mysql.ER_UNKNOWN_ERROR, "unsupported flag CURSOR_TYPE_READ_ONLY")
	}
	if flag&mysql.CURSOR_TYPE_FOR_UPDATE > 0 {
		return nil, mysql.NewError(mysql.ER_UNKNOWN_ERROR, "unsupported flag CURSOR_TYPE_FOR_UPDATE")
	}
	if flag&mysql.CURSOR_TYPE_SCROLLABLE > 0 {
		return nil, mysql.NewError(mysql.ER_UNKNOWN_ERROR, "unsupported flag CURSOR_TYPE_SCROLLABLE")
	}

	// skip iteration-count, always 1
	pos += 4

	var nullBitmaps []byte
	paramNum := s.Params

	if paramNum > 0 {
		nullBitmapLen := (s.Params + 7) >> 3
		if len(data) < (pos + nullBitmapLen + 1) {
			return nil, mysql.ErrMalformPacket
		}
		nullBitmaps = data[pos : pos+nullBitmapLen]
		pos += nullBitmapLen

		// new param bound flag
		newTypes := data[pos]
		pos++
		if newTypes == 1 {
			if len(data) < (pos + (paramNum << 1)) {
				return nil, mysql.ErrMalformPacket
			}
			// The packet buffer is temporary; types belong to this statement
			// and can be reused by subsequent execute packets.
			s.paramTypes = append(s.paramTypes[:0], data[pos:pos+(paramNum<<1)]...)
			pos += paramNum << 1
		} else if newTypes != 0 {
			return nil, mysql.ErrMalformPacket
		}
		if err := c.bindStmtArgs(s, nullBitmaps, s.paramTypes, data[pos:]); err != nil {
			return nil, errors.Trace(err)
		}
	}

	var r *mysql.Result
	var err error
	if r, err = c.h.HandleStmtExecute(s.Context, s.Query, s.Args); err != nil {
		return nil, errors.Trace(err)
	}

	s.ResetParams()

	return r, nil
}

func (c *Conn) bindStmtArgs(s *Stmt, nullBitmap, paramTypes, paramValues []byte) error {
	args := s.Args

	pos := 0

	var v []byte
	var n int
	var isNull bool
	var err error

	for i := 0; i < s.Params; i++ {
		// COM_STMT_SEND_LONG_DATA supplies the parameter outside this packet;
		// its bytes take precedence over the null bitmap as in MO.
		if s.longData[i] {
			continue
		}
		if nullBitmap[i>>3]&(1<<(uint(i)%8)) > 0 {
			args[i] = nil
			continue
		}

		if len(paramTypes) < (i+1)*2 {
			return mysql.ErrMalformPacket
		}
		tp := paramTypes[i<<1]
		isUnsigned := (paramTypes[(i<<1)+1] & mysql.PARAM_UNSIGNED) > 0

		switch tp {
		case mysql.MYSQL_TYPE_NULL:
			args[i] = nil
			continue

		case mysql.MYSQL_TYPE_TINY:
			if len(paramValues) < (pos + 1) {
				return mysql.ErrMalformPacket
			}

			if isUnsigned {
				args[i] = paramValues[pos]
			} else {
				args[i] = int8(paramValues[pos])
			}

			pos++
			continue

		case mysql.MYSQL_TYPE_SHORT, mysql.MYSQL_TYPE_YEAR:
			if len(paramValues) < (pos + 2) {
				return mysql.ErrMalformPacket
			}

			if isUnsigned {
				args[i] = binary.LittleEndian.Uint16(paramValues[pos : pos+2])
			} else {
				args[i] = int16(binary.LittleEndian.Uint16(paramValues[pos : pos+2]))
			}
			pos += 2
			continue

		case mysql.MYSQL_TYPE_INT24, mysql.MYSQL_TYPE_LONG:
			if len(paramValues) < (pos + 4) {
				return mysql.ErrMalformPacket
			}

			if isUnsigned {
				args[i] = binary.LittleEndian.Uint32(paramValues[pos : pos+4])
			} else {
				args[i] = int32(binary.LittleEndian.Uint32(paramValues[pos : pos+4]))
			}
			pos += 4
			continue

		case mysql.MYSQL_TYPE_LONGLONG:
			if len(paramValues) < (pos + 8) {
				return mysql.ErrMalformPacket
			}

			if isUnsigned {
				args[i] = binary.LittleEndian.Uint64(paramValues[pos : pos+8])
			} else {
				args[i] = int64(binary.LittleEndian.Uint64(paramValues[pos : pos+8]))
			}
			pos += 8
			continue

		case mysql.MYSQL_TYPE_FLOAT:
			if len(paramValues) < (pos + 4) {
				return mysql.ErrMalformPacket
			}

			args[i] = math.Float32frombits(binary.LittleEndian.Uint32(paramValues[pos : pos+4]))
			pos += 4
			continue

		case mysql.MYSQL_TYPE_DOUBLE:
			if len(paramValues) < (pos + 8) {
				return mysql.ErrMalformPacket
			}

			args[i] = math.Float64frombits(binary.LittleEndian.Uint64(paramValues[pos : pos+8]))
			pos += 8
			continue

		case mysql.MYSQL_TYPE_DATE, mysql.MYSQL_TYPE_NEWDATE, mysql.MYSQL_TYPE_DATETIME, mysql.MYSQL_TYPE_TIMESTAMP, mysql.MYSQL_TYPE_TIME:
			if len(paramValues) <= pos {
				return mysql.ErrMalformPacket
			}
			n := int(paramValues[pos])
			pos++
			valid := n == 0 || n == 4 || n == 7 || n == 11
			if tp == mysql.MYSQL_TYPE_TIME {
				valid = n == 0 || n == 8 || n == 12
			}
			if !valid || len(paramValues)-pos < n {
				return mysql.ErrMalformPacket
			}
			args[i] = mysql.TypedBytes{Type: tp, Bytes: paramValues[pos : pos+n]}
			pos += n
			continue

		case mysql.MYSQL_TYPE_DECIMAL, mysql.MYSQL_TYPE_NEWDECIMAL, mysql.MYSQL_TYPE_VARCHAR, mysql.MYSQL_TYPE_BIT,
			mysql.MYSQL_TYPE_ENUM, mysql.MYSQL_TYPE_SET, mysql.MYSQL_TYPE_TINY_BLOB, mysql.MYSQL_TYPE_MEDIUM_BLOB,
			mysql.MYSQL_TYPE_LONG_BLOB, mysql.MYSQL_TYPE_BLOB, mysql.MYSQL_TYPE_VAR_STRING, mysql.MYSQL_TYPE_STRING,
			mysql.MYSQL_TYPE_GEOMETRY, mysql.MYSQL_TYPE_VECTOR:
			if len(paramValues) < (pos + 1) {
				return mysql.ErrMalformPacket
			}

			v, isNull, n, err = mysql.LengthEncodedString(paramValues[pos:])
			pos += n
			if err != nil {
				return errors.Trace(err)
			}

			if !isNull {
				args[i] = mysql.TypedBytes{Type: tp, Bytes: v}
				continue
			}
			args[i] = nil
			continue
		default:
			return errors.Errorf("Stmt Unknown FieldType %d", tp)
		}
	}
	return nil
}

// stmt send long data command has no response
func (c *Conn) handleStmtSendLongData(data []byte) error {
	if len(data) < 6 {
		return nil
	}

	id := binary.LittleEndian.Uint32(data[0:4])

	s, ok := c.stmts[id]
	if !ok {
		return nil
	}

	paramID := binary.LittleEndian.Uint16(data[4:6])
	if paramID >= uint16(s.Params) {
		return nil
	}

	if !s.longData[paramID] {
		s.Args[paramID] = append([]byte{}, data[6:]...)
		s.longData[paramID] = true
	} else {
		if b, ok := s.Args[paramID].([]byte); ok {
			b = append(b, data[6:]...)
			s.Args[paramID] = b
		} else {
			return nil
		}
	}

	return nil
}

func (c *Conn) handleStmtReset(data []byte) (*mysql.Result, error) {
	if len(data) < 4 {
		return nil, mysql.ErrMalformPacket
	}

	id := binary.LittleEndian.Uint32(data[0:4])

	s, ok := c.stmts[id]
	if !ok {
		return nil, mysql.NewDefaultError(mysql.ER_UNKNOWN_STMT_HANDLER, 5,
			strconv.FormatUint(uint64(id), 10), "stmt_reset")
	}

	s.ResetParams()

	return mysql.NewResultReserveResultset(0), nil
}

// stmt close command has no response
func (c *Conn) handleStmtClose(data []byte) error {
	if len(data) < 4 {
		return nil
	}

	id := binary.LittleEndian.Uint32(data[0:4])

	stmt, ok := c.stmts[id]
	if !ok {
		return nil
	}

	if err := c.h.HandleStmtClose(stmt.Context); err != nil {
		return err
	}

	delete(c.stmts, id)

	return nil
}
