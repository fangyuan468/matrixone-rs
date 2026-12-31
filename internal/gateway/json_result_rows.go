package gateway

import (
	"bufio"
	"context"
	"encoding/binary"
	"io"
	"os"
	"sync/atomic"

	server "github.com/fangyuan468/matrixone-rs/internal/gateway/mysqlproto"
	"github.com/fangyuan468/matrixone-rs/internal/kernel"
	"github.com/go-mysql-org/go-mysql/mysql"
)

const jsonResultSpillLimit = 256 * 1024 * 1024

var jsonResultSpillBytes atomic.Int64

// Stage multi-frame JSON results in wire format. A late encoding error must
// reach the client before the schema. The file lives only for this command.
type jsonResultRows struct {
	file    *os.File
	writer  *bufio.Writer
	columns []kernel.Column
	fields  []*mysql.Field
	count   int
	bytes   int64
}

func (s *jsonResultRows) open(columns []kernel.Column, fields []*mysql.Field) error {
	file, err := os.CreateTemp("", "mors-json-result-*")
	if err != nil {
		return err
	}
	// On supported Unix hosts, unlink the open file so even process exit
	// releases the temporary storage.
	if err := os.Remove(file.Name()); err != nil {
		file.Close()
		return err
	}
	s.file = file
	s.writer = bufio.NewWriter(file)
	s.columns = columns
	s.fields = fields
	return nil
}

func (s *jsonResultRows) close() {
	if s.file != nil {
		_ = s.file.Close()
		s.file = nil
		jsonResultSpillBytes.Add(-s.bytes)
		s.bytes = 0
	}
}

func (s *jsonResultRows) append(ctx context.Context, rows [][]kernel.Cell, binaryRows bool) error {
	var size [4]byte
	for _, cells := range rows {
		if err := ctx.Err(); err != nil {
			return err
		}
		row, err := encodeResultRow(s.columns, cells, binaryRows)
		if err != nil {
			return err
		}
		workBytes := int64(len(row))
		if err := reserveJSONResultBytes(workBytes); err != nil {
			return err
		}
		fileBytes := int64(len(size) + len(row))
		if err := reserveJSONResultBytes(fileBytes); err != nil {
			releaseJSONResultBytes(workBytes)
			return err
		}
		binary.LittleEndian.PutUint32(size[:], uint32(len(row)))
		if _, err := s.writer.Write(size[:]); err != nil {
			releaseJSONResultBytes(fileBytes + workBytes)
			return err
		}
		if _, err := s.writer.Write(row); err != nil {
			releaseJSONResultBytes(fileBytes + workBytes)
			return err
		}
		s.bytes += fileBytes
		releaseJSONResultBytes(workBytes)
		s.count++
	}
	return nil
}

func reserveJSONResultBytes(bytes int64) error {
	for used := jsonResultSpillBytes.Load(); ; used = jsonResultSpillBytes.Load() {
		if bytes < 0 || bytes > jsonResultSpillLimit-used {
			return &kernel.Error{Code: 1037, State: "HY001", Message: "JSON result spill budget exceeded"}
		}
		if jsonResultSpillBytes.CompareAndSwap(used, used+bytes) {
			return nil
		}
	}
}

func releaseJSONResultBytes(bytes int64) {
	if bytes != 0 {
		jsonResultSpillBytes.Add(-bytes)
	}
}

func (s *jsonResultRows) send(ctx context.Context, wire *server.Conn) error {
	if err := ctx.Err(); err != nil {
		return err
	}
	if err := s.writer.Flush(); err != nil {
		return err
	}
	if _, err := s.file.Seek(0, io.SeekStart); err != nil {
		return err
	}
	stream, err := wire.BeginResultsetStream(s.fields, commandWriteTimeout)
	if err != nil {
		return err
	}
	defer stream.Abort()
	read := bufio.NewReader(s.file)
	var row []byte
	var size [4]byte
	for i := 0; i < s.count; i++ {
		if err := ctx.Err(); err != nil {
			return err
		}
		if _, err := io.ReadFull(read, size[:]); err != nil {
			return err
		}
		length := int(binary.LittleEndian.Uint32(size[:]))
		if cap(row) < length {
			row = make([]byte, length)
		}
		row = row[:length]
		if _, err := io.ReadFull(read, row); err != nil {
			return err
		}
		if err := stream.RefreshWriteDeadline(); err != nil {
			return err
		}
		if err := stream.WriteRow(row); err != nil {
			return err
		}
	}
	return stream.Finish()
}
