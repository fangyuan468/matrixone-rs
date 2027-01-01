package gateway

import (
	"bytes"
	"encoding/binary"
	"encoding/json"
	"fmt"
	"math"
	"slices"
	"strconv"
	"time"
	"unsafe"

	"github.com/fangyuan468/matrixone-rs/internal/kernel"
	"github.com/go-mysql-org/go-mysql/mysql"
)

const gatewayMaterializationLimit = 256 * 1024 * 1024

func admitGatewayMaterialization(retained *int64, additional int64) error {
	if additional < 0 || *retained > gatewayMaterializationLimit-additional {
		return &kernel.Error{Code: 1037, State: "HY001", Message: "gateway result materialization budget exceeded"}
	}
	*retained += additional
	return nil
}

// The native schema is authoritative even for empty/all-NULL results.
func buildResultHeader(reply kernel.Reply) *mysql.Result {
	status := uint16(0)
	if reply.Autocommit {
		status |= mysql.SERVER_STATUS_AUTOCOMMIT
	}
	if reply.InTransaction {
		status |= mysql.SERVER_STATUS_IN_TRANS
	}
	return &mysql.Result{Status: status, AffectedRows: reply.Affected, InsertId: reply.InsertID}

}
func buildResultsetFields(columns []kernel.Column, binaryRows bool) (*mysql.Resultset, error) {
	rs := mysql.NewResultset(len(columns))
	for i, col := range columns {
		field := &mysql.Field{Name: []byte(col.Name), Charset: 63, ColumnLength: 20, Flag: mysql.NUM_FLAG | mysql.BINARY_FLAG}
		setFloatDisplay := func() error {
			if col.Length != nil {
				if *col.Length > 255 {
					return fmt.Errorf("invalid native floating display width")
				}
				field.ColumnLength = *col.Length
			}
			if col.Scale != nil {
				if *col.Scale > 30 || (col.Length != nil && *col.Scale > *col.Length) {
					return fmt.Errorf("invalid native floating display scale")
				}
				field.Decimal = uint8(*col.Scale)
			}
			return nil
		}
		switch col.Kind {
		case "int", "uint64":
			field.Type = mysql.MYSQL_TYPE_LONGLONG
			field.ColumnLength = 64
			if col.Length != nil {
				field.ColumnLength = *col.Length
			}
			if col.Kind == "uint64" {
				field.Flag |= mysql.UNSIGNED_FLAG
			}
		case "int32", "uint32":
			field.Type = mysql.MYSQL_TYPE_LONG
			field.ColumnLength = 32
			if col.Length != nil {
				field.ColumnLength = *col.Length
			}
			if col.Kind == "uint32" {
				field.Flag |= mysql.UNSIGNED_FLAG
			}
		case "int8", "uint8":
			field.Type = mysql.MYSQL_TYPE_TINY
			field.ColumnLength = 8
			if col.Kind == "uint8" {
				field.Flag |= mysql.UNSIGNED_FLAG
			}
		case "int16", "uint16":
			field.Type = mysql.MYSQL_TYPE_SHORT
			field.ColumnLength = 16
			if col.Kind == "uint16" {
				field.Flag |= mysql.UNSIGNED_FLAG
			}
		case "float", "vector_metric":
			field.Type = mysql.MYSQL_TYPE_DOUBLE
			field.ColumnLength = 53
			field.Flag = 0
			if col.Kind == "float" {
				if err := setFloatDisplay(); err != nil {
					return nil, err
				}
			}
		case "float32":
			field.Type = mysql.MYSQL_TYPE_FLOAT
			field.ColumnLength = 23
			field.Flag = 0
			if err := setFloatDisplay(); err != nil {
				return nil, err
			}
		case "decimal":
			// MO DECIMAL256 has 76 digits; text and binary rows carry the exact string.
			if col.Length == nil || col.Scale == nil || *col.Length < 1 || *col.Length > 76 || *col.Scale > *col.Length {
				return nil, fmt.Errorf("invalid native DECIMAL precision or scale")
			}
			field.Type = mysql.MYSQL_TYPE_DECIMAL
			// MO reserves sign and decimal-point positions even at scale zero.
			field.ColumnLength = *col.Length + 2
			field.Decimal = uint8(*col.Scale)
			field.Flag = 0
		case "date":
			field.Type = mysql.MYSQL_TYPE_DATE
			field.ColumnLength = 64
			field.Flag = 0
		case "datetime", "timestamp":
			if col.Scale == nil || *col.Scale > 6 {
				return nil, fmt.Errorf("invalid native DATETIME scale")
			}
			field.Type = mysql.MYSQL_TYPE_DATETIME
			if col.Kind == "timestamp" {
				field.Type = mysql.MYSQL_TYPE_TIMESTAMP
			}
			field.ColumnLength = 64
			field.Decimal = uint8(*col.Scale)
			field.Flag = 0
		case "time":
			if col.Scale == nil || *col.Scale > 6 {
				return nil, fmt.Errorf("invalid native TIME scale")
			}
			field.Type = mysql.MYSQL_TYPE_TIME
			field.ColumnLength = 64
			// The reference server reports zero decimals for TIME, even when
			// the text value contains fractional seconds.
			field.Decimal = 0
			field.Flag = 0
		case "vector_normalized", "vector":
			if col.Dimension == 0 || col.Dimension > 65535 {
				return nil, fmt.Errorf("invalid native vector dimension")
			}
			field.Type = mysql.MYSQL_TYPE_VARCHAR
			field.Charset = 33
			field.ColumnLength = col.Dimension * 3
			field.Flag = 0
		case "boolean":
			field.Type = mysql.MYSQL_TYPE_TINY
			field.ColumnLength = 1
			field.Flag = 0
		case "json":
			field.Type = mysql.MYSQL_TYPE_JSON
			field.Charset = 63
			field.ColumnLength = math.MaxUint32
			if col.Length != nil {
				field.Charset = 33
				field.ColumnLength = *col.Length
			}
			field.Flag = 0
		case "char":
			if col.Length == nil || *col.Length > 255 {
				return nil, fmt.Errorf("invalid native CHAR length")
			}
			field.Type = mysql.MYSQL_TYPE_STRING
			field.Charset = 33
			field.ColumnLength = *col.Length * 3
			field.Flag = 0
		case "binary":
			field.Type = mysql.MYSQL_TYPE_VARCHAR
			// MO maps BINARY to VARCHAR and applies its varchar charset.
			field.Charset = 33
			field.ColumnLength = math.MaxUint32
			if col.Length != nil {
				if *col.Length > 65535 {
					return nil, fmt.Errorf("invalid native binary length")
				}
				field.ColumnLength = *col.Length * 3
			}
			field.Flag = 0
		case "text", "blob":
			field.Type = mysql.MYSQL_TYPE_BLOB
			field.Flag = 0
			// Preserve legacy defaults only for replies without a plan width.
			field.Charset, field.ColumnLength = 46, 4*1024*1024
			if col.Kind == "blob" {
				field.Charset, field.ColumnLength = 63, 64*1024*1024*3
			}
			if col.Length != nil {
				if *col.Length > math.MaxUint32/3 {
					return nil, fmt.Errorf("invalid native %s length", col.Kind)
				}
				if col.Kind == "text" {
					field.Charset = 33
				}
				field.ColumnLength = *col.Length * 3
			}
		case "system_bool", "system_variable":
			field.Type = mysql.MYSQL_TYPE_BLOB
			field.Charset = 33
			field.ColumnLength = 0
			field.Flag = 0
		case "show_variable":
			field.Type = mysql.MYSQL_TYPE_VARCHAR
			field.Charset, field.ColumnLength, field.Flag = 0, 0, 0
		case "manual_text":
			// MO's hand-built publication SHOW columns retain its private TEXT wire id.
			field.Type = 241
			field.Charset = 33
			field.ColumnLength = 0
			field.Flag = 0
		case "varchar", "catalog", "catalog_collation":
			field.Type = mysql.MYSQL_TYPE_VAR_STRING
			field.Charset = 33
			field.Flag = 0
			field.ColumnLength = math.MaxUint32
			if col.Kind == "varchar" && col.Length != nil {
				if *col.Length == math.MaxUint32 {
					field.Type = mysql.MYSQL_TYPE_BLOB
				} else {
					if *col.Length > math.MaxUint32/3 {
						return nil, fmt.Errorf("invalid native VARCHAR length")
					}
					field.ColumnLength = *col.Length * 3
				}
			}
			if col.Kind == "catalog" || col.Kind == "catalog_collation" {
				if !binaryRows {
					field.Type = mysql.MYSQL_TYPE_STRING
					field.ColumnLength = 0
				} else if col.Kind == "catalog_collation" {
					field.Type = mysql.MYSQL_TYPE_BLOB
					field.ColumnLength = 12
				}
			}
		default:
			return nil, fmt.Errorf("unknown native column kind %q", col.Kind)
		}
		if col.Metadata != "" {
			switch col.Metadata {
			case "direct_text":
				field.Type = mysql.MYSQL_TYPE_VARCHAR
			case "direct":
				if col.Kind == "text" {
					field.Type = 241 // MO's TEXT wire type for direct result columns.
				}
			default:
				return nil, fmt.Errorf("unknown native column metadata %q", col.Metadata)
			}
			// Direct columns carry no plan display metadata. The wire format
			// preserves unsigned and the protocol's special BOOL width/charset.
			if col.Kind != "boolean" {
				field.Charset, field.ColumnLength, field.Decimal = 0, 0, 0
			}
			field.Flag &= mysql.UNSIGNED_FLAG
		}
		rs.Fields[i] = field
		rs.FieldNames[col.Name] = i
	}
	return rs, nil
}
func result(reply kernel.Reply, binaryRows bool) (*mysql.Result, error) {
	out := buildResultHeader(reply)
	if len(reply.Columns) == 0 {
		return out, nil
	}
	rs, err := buildResultsetFields(reply.Columns, binaryRows)
	if err != nil {
		return nil, err
	}
	rs.RowDatas = slices.Grow(rs.RowDatas, len(reply.Rows))
	var retained = int64(cap(rs.RowDatas)) * int64(unsafe.Sizeof([]byte{}))
	for _, values := range reply.Rows {
		row, err := encodeResultRow(reply.Columns, values, binaryRows)
		if err != nil {
			return nil, err
		}
		if err := admitGatewayMaterialization(&retained, int64(cap(row))); err != nil {
			return nil, err
		}
		rs.RowDatas = append(rs.RowDatas, row)
	}
	out.Resultset = rs
	return out, nil
}

func encodeResultRow(columns []kernel.Column, values []kernel.Cell, binaryRows bool) ([]byte, error) {
	if len(values) != len(columns) {
		return nil, fmt.Errorf("native row width mismatch")
	}
	var row []byte
	if binaryRows {
		row = make([]byte, 1+(len(values)+9)/8)
	}
	for i, value := range values {
		column := columns[i]
		switch value.Type {
		case "null":
			if binaryRows {
				row[1+(i+2)/8] |= 1 << ((i + 2) % 8)
			} else {
				row = append(row, 0xfb)
			}
		case "text":
			switch column.Kind {
			case "text", "manual_text", "show_variable", "char", "varchar", "catalog", "catalog_collation":
			default:
				return nil, fmt.Errorf("text/schema mismatch")
			}
			var text string
			if err := json.Unmarshal(value.Value, &text); err != nil {
				return nil, err
			}
			row = appendLengthEncodedBytes(row, []byte(text))
		default:
			data, err := encodeCell(value, column, binaryRows)
			if err != nil {
				return nil, err
			}
			row = append(row, data...)
		}
	}
	return row, nil
}

func encodeCell(cell kernel.Cell, column kernel.Column, binaryRow bool) ([]byte, error) {
	kind := column.Kind
	var text []byte
	switch cell.Type {
	case "binary":
		if kind != "binary" && kind != "blob" && kind != "text" && kind != "manual_text" && kind != "char" && kind != "varchar" {
			return nil, fmt.Errorf("binary/schema mismatch")
		}
		if err := json.Unmarshal(cell.Value, &text); err != nil {
			return nil, err
		}
		return mysql.PutLengthEncodedString(text), nil
	case "uint":
		if kind != "uint64" {
			return nil, fmt.Errorf("unsigned integer/schema mismatch")
		}
		var n uint64
		if err := json.Unmarshal(cell.Value, &n); err != nil {
			return nil, err
		}
		if binaryRow {
			return binary.LittleEndian.AppendUint64(nil, n), nil
		}
		text = strconv.AppendUint(nil, n, 10)
	case "int":
		var n int64
		if err := json.Unmarshal(cell.Value, &n); err != nil {
			return nil, err
		}
		if kind == "system_variable" || (kind == "system_bool" && (n == 0 || n == 1)) {
			return mysql.PutLengthEncodedString(strconv.AppendInt(nil, n, 10)), nil
		}
		if kind == "boolean" && (n == 0 || n == 1) {
			if binaryRow {
				return []byte{byte(n)}, nil
			}
			return mysql.PutLengthEncodedString(strconv.AppendInt(nil, n, 10)), nil
		}
		switch kind {
		case "int8":
			if n < math.MinInt8 || n > math.MaxInt8 {
				return nil, fmt.Errorf("int8 overflow in native result")
			}
		case "uint8":
			if n < 0 || n > math.MaxUint8 {
				return nil, fmt.Errorf("uint8 overflow in native result")
			}
		case "int16":
			if n < math.MinInt16 || n > math.MaxInt16 {
				return nil, fmt.Errorf("int16 overflow in native result")
			}
		case "uint16":
			if n < 0 || n > math.MaxUint16 {
				return nil, fmt.Errorf("uint16 overflow in native result")
			}
		case "uint32":
			if n < 0 || n > math.MaxUint32 {
				return nil, fmt.Errorf("uint32 overflow in native result")
			}
		case "int", "int32":
		default:
			return nil, fmt.Errorf("integer/schema mismatch")
		}
		if binaryRow {
			if kind == "int8" || kind == "uint8" {
				return []byte{byte(n)}, nil
			}
			if kind == "int16" || kind == "uint16" {
				return binary.LittleEndian.AppendUint16(nil, uint16(n)), nil
			}
			if kind == "int32" || kind == "uint32" {
				if kind == "int32" && (n < math.MinInt32 || n > math.MaxInt32) {
					return nil, fmt.Errorf("int32 overflow in native result")
				}
				return binary.LittleEndian.AppendUint32(nil, uint32(n)), nil
			}
			return binary.LittleEndian.AppendUint64(nil, uint64(n)), nil
		}
		text = strconv.AppendInt(nil, n, 10)
	case "float":
		var n float64
		if err := json.Unmarshal(cell.Value, &n); err != nil {
			return nil, err
		}
		if (kind != "float" && kind != "float32" && kind != "vector_metric") || math.IsNaN(n) || math.IsInf(n, 0) {
			return nil, fmt.Errorf("invalid native floating result")
		}
		if kind == "float32" {
			narrow := float32(n)
			if math.IsInf(float64(narrow), 0) || float64(narrow) != n {
				return nil, fmt.Errorf("invalid native float32 result")
			}
			if binaryRow {
				return binary.LittleEndian.AppendUint32(nil, math.Float32bits(narrow)), nil
			}
			text = strconv.AppendFloat(nil, n, 'f', -1, 32)
			break
		}
		if binaryRow {
			return binary.LittleEndian.AppendUint64(nil, math.Float64bits(n)), nil
		}
		text = strconv.AppendFloat(nil, n, 'f', -1, 64)
	case "json":
		if kind != "json" {
			return nil, fmt.Errorf("JSON/schema mismatch")
		}
		var value string
		if err := json.Unmarshal(cell.Value, &value); err != nil {
			return nil, err
		}
		if !json.Valid([]byte(value)) {
			return nil, fmt.Errorf("invalid native JSON result")
		}
		text = []byte(value)
	case "time":
		if kind != "time" || column.Scale == nil || *column.Scale > 6 {
			return nil, fmt.Errorf("time/schema mismatch")
		}
		var value int64
		if err := json.Unmarshal(cell.Value, &value); err != nil {
			return nil, err
		}
		const maxTime = int64((2562047787*3600+59*60+59)*1000000 + 999999)
		if value < -maxTime || value > maxTime {
			return nil, fmt.Errorf("invalid native time result")
		}
		absolute := value
		if absolute < 0 {
			absolute = -absolute
		}
		divisor := int64(1)
		for i := *column.Scale; i < 6; i++ {
			divisor *= 10
		}
		if absolute%divisor != 0 {
			return nil, fmt.Errorf("native time exceeds declared scale")
		}
		seconds, micros := absolute/1000000, absolute%1000000
		if binaryRow {
			if absolute == 0 {
				return []byte{0}, nil
			}
			length := byte(8)
			if micros != 0 {
				length = 12
			}
			negative := byte(0)
			if value < 0 {
				negative = 1
			}
			row := []byte{length, negative}
			row = binary.LittleEndian.AppendUint32(row, uint32(seconds/86400))
			row = append(row, byte(seconds/3600%24), byte(seconds/60%60), byte(seconds%60))
			if micros != 0 {
				row = binary.LittleEndian.AppendUint32(row, uint32(micros))
			}
			return row, nil
		}
		sign := ""
		if value < 0 {
			sign = "-"
		}
		formatted := fmt.Sprintf("%s%02d:%02d:%02d", sign, seconds/3600, seconds/60%60, seconds%60)
		if *column.Scale > 0 {
			fraction := fmt.Sprintf("%06d", micros)
			formatted += "." + fraction[:*column.Scale]
		}
		text = []byte(formatted)
	case "date_time", "timestamp":
		if (cell.Type == "date_time" && kind != "datetime") || (cell.Type == "timestamp" && kind != "timestamp") || column.Scale == nil || *column.Scale > 6 {
			return nil, fmt.Errorf("datetime/schema mismatch")
		}
		var value string
		if err := json.Unmarshal(cell.Value, &value); err != nil {
			return nil, err
		}
		const layout = "2006-01-02 15:04:05.000000"
		datetime, err := time.Parse(layout, value)
		if err != nil || datetime.Year() < 1 || datetime.Format(layout) != value {
			return nil, fmt.Errorf("invalid native datetime result")
		}
		end := 19
		if *column.Scale > 0 {
			end += 1 + int(*column.Scale)
		}
		for _, digit := range value[end:] {
			if digit != '0' && digit != '.' {
				return nil, fmt.Errorf("native datetime exceeds declared scale")
			}
		}
		if binaryRow {
			row := []byte{7, byte(datetime.Year()), byte(datetime.Year() >> 8), byte(datetime.Month()), byte(datetime.Day()), byte(datetime.Hour()), byte(datetime.Minute()), byte(datetime.Second())}
			if datetime.Nanosecond() != 0 {
				row[0] = 11
				row = binary.LittleEndian.AppendUint32(row, uint32(datetime.Nanosecond()/1000))
			}
			return row, nil
		}
		text = []byte(value[:end])
	case "decimal":
		if kind != "decimal" {
			return nil, fmt.Errorf("decimal/schema mismatch")
		}
		var value string
		if err := json.Unmarshal(cell.Value, &value); err != nil {
			return nil, err
		}
		text = []byte(value)
	case "date":
		if kind != "date" {
			return nil, fmt.Errorf("date/schema mismatch")
		}
		var value string
		if err := json.Unmarshal(cell.Value, &value); err != nil {
			return nil, err
		}
		date, err := time.Parse("2006-01-02", value)
		if err != nil || date.Year() < 1 || date.Format("2006-01-02") != value {
			return nil, fmt.Errorf("invalid native date result")
		}
		if binaryRow {
			return []byte{4, byte(date.Year()), byte(date.Year() >> 8), byte(date.Month()), byte(date.Day())}, nil
		}
		text = []byte(value)
	case "vector", "vector64":
		if kind != "text" && kind != "vector_normalized" && kind != "vector" {
			return nil, fmt.Errorf("invalid native vector result")
		}
		var err error
		text, err = formatVector(cell)
		if err != nil {
			return nil, err
		}
	default:
		return nil, fmt.Errorf("unknown native value kind %q", cell.Type)
	}
	return mysql.PutLengthEncodedString(text), nil
}

// MO's ArrayToString uses fixed notation, shortest precision per element type,
// and comma-space separators. JSON remains the internal storage/ABI encoding.
func formatVector(cell kernel.Cell) ([]byte, error) {
	value := bytes.TrimSpace(cell.Value)
	if len(value) == 0 || value[0] != '[' {
		return nil, fmt.Errorf("invalid native vector result")
	}
	var values []float64
	bits := 64
	if cell.Type == "vector" {
		var narrow []float32
		if err := json.Unmarshal(cell.Value, &narrow); err != nil {
			return nil, err
		}
		bits = 32
		for _, value := range narrow {
			values = append(values, float64(value))
		}
	} else if err := json.Unmarshal(cell.Value, &values); err != nil {
		return nil, err
	}
	if len(values) > 4096 {
		return nil, fmt.Errorf("invalid native vector dimension")
	}
	text := []byte{'['}
	for i, value := range values {
		if math.IsNaN(value) || math.IsInf(value, 0) {
			return nil, fmt.Errorf("non-finite native vector element")
		}
		if i != 0 {
			text = append(text, ',', ' ')
		}
		text = strconv.AppendFloat(text, value, 'f', -1, bits)
	}
	return append(text, ']'), nil
}

type typedResult struct {
	binary   bool
	columns  []kernel.Column
	rs       *mysql.Resultset
	scratch  []byte
	rowBuf   []byte
	emit     func([]byte) error
	retained int64
}

func (t *typedResult) schema(columns []kernel.Column) error {
	t.columns = columns
	var err error
	t.rs, err = buildResultsetFields(columns, t.binary)
	return err
}

func (t *typedResult) encodeRow(dst []byte, b *kernel.TypedBatch, row int) []byte {
	start := len(dst)
	if t.binary {
		nullBitmapLen := 1 + (len(b.Columns)+9)/8
		for k := 0; k < nullBitmapLen; k++ {
			dst = append(dst, 0)
		}
	}
	for j := range b.Columns {
		c := &b.Columns[j]
		if c.IsNull(row) {
			if t.binary {
				dst[start+1+(j+2)/8] |= 1 << ((j + 2) % 8)
			} else {
				dst = append(dst, 0xfb)
			}
			continue
		}
		dst = t.appendValue(dst, t.columns[j], c.Kind, c.Next(row))
	}
	return dst
}

func (t *typedResult) batch(b *kernel.TypedBatch) error {
	if b.RowCount == 0 {
		return nil
	}
	if t.emit != nil {
		for i := 0; i < b.RowCount; i++ {
			t.rowBuf = t.encodeRow(t.rowBuf[:0], b, i)
			t.scratch = nil
			if err := t.emit(t.rowBuf); err != nil {
				return err
			}
		}
		return nil
	}

	var frameBytes int64
	for i := range b.Columns {
		frameBytes += int64(len(b.Columns[i].Payload))
	}
	required := len(t.rs.RowDatas) + b.RowCount
	oldDescriptors := int64(cap(t.rs.RowDatas)) * int64(unsafe.Sizeof(mysql.RowData{}))
	newCapacity := cap(t.rs.RowDatas)
	if required > cap(t.rs.RowDatas) {
		newCapacity = max(required, max(1, newCapacity*2))
	}
	slab := make([]byte, 0)
	starts := make([]int, 0, b.RowCount)
	ends := make([]int, 0, b.RowCount)
	for i := 0; i < b.RowCount; i++ {
		start := len(slab)
		slab = t.encodeRow(slab, b, i)
		t.scratch = nil
		starts = append(starts, start)
		ends = append(ends, len(slab))
	}
	newDescriptors := int64(newCapacity) * int64(unsafe.Sizeof(mysql.RowData{}))
	work := t.retained + frameBytes + int64(cap(slab)) +
		int64(cap(starts)+cap(ends))*int64(unsafe.Sizeof(int(0)))
	if required > cap(t.rs.RowDatas) {
		work += newDescriptors
	}
	if work > gatewayMaterializationLimit {
		return &kernel.Error{Code: 1037, State: "HY001", Message: "gateway result materialization budget exceeded"}
	}
	if required > cap(t.rs.RowDatas) {
		grown := make([]mysql.RowData, len(t.rs.RowDatas), newCapacity)
		copy(grown, t.rs.RowDatas)
		t.rs.RowDatas = grown
	}
	t.retained += int64(cap(slab)) + newDescriptors - oldDescriptors
	for i, start := range starts {
		t.rs.RowDatas = append(t.rs.RowDatas, slab[start:ends[i]:ends[i]])
	}
	return nil
}

func appendLengthEncodedBytes(dst, src []byte) []byte {
	if len(src) < 251 {
		dst = append(dst, byte(len(src)))
	} else {
		dst = append(dst, mysql.PutLengthEncodedInt(uint64(len(src)))...)
	}
	return append(dst, src...)
}

// Values and offsets have already been checked by the shared frame decoder.
func (t *typedResult) appendValue(dst []byte, col kernel.Column, k byte, raw []byte) []byte {
	var buf [32]byte
	text := buf[:0]
	switch k {
	case 1, 2:
		if t.binary {
			switch col.Kind {
			case "boolean", "int8", "uint8":
				return append(dst, raw[0])
			case "int16", "uint16":
				return append(dst, raw[:2]...)
			case "int32", "uint32":
				return append(dst, raw[:4]...)
			default:
				return append(dst, raw...)
			}
		}
		n := binary.LittleEndian.Uint64(raw)
		if k == 1 {
			text = strconv.AppendInt(text, int64(n), 10)
		} else {
			text = strconv.AppendUint(text, n, 10)
		}
	case 3:
		f := math.Float64frombits(binary.LittleEndian.Uint64(raw))
		bits := 64
		if col.Kind == "float32" {
			bits = 32
		}
		if t.binary {
			if bits == 32 {
				return binary.LittleEndian.AppendUint32(dst, math.Float32bits(float32(f)))
			}
			return append(dst, raw...)
		}
		text = strconv.AppendFloat(text, f, 'f', -1, bits)
	case 5, 6, 7:
		if t.binary {
			return appendCalendar(dst, raw)
		}
		text = raw
		if k != 5 {
			end := 19
			if *col.Scale > 0 {
				end += 1 + int(*col.Scale)
			}
			text = text[:end]
		}
	case 8:
		return appendTimeValue(dst, int64(binary.LittleEndian.Uint64(raw)), int(*col.Scale), t.binary)
	case 12, 13:
		text = append(t.scratch[:0], '[')
		for len(raw) > 0 {
			if len(text) > 1 {
				text = append(text, ',', ' ')
			}
			if k == 12 {
				text = strconv.AppendFloat(text, float64(math.Float32frombits(binary.LittleEndian.Uint32(raw))), 'f', -1, 32)
				raw = raw[4:]
			} else {
				text = strconv.AppendFloat(text, math.Float64frombits(binary.LittleEndian.Uint64(raw)), 'f', -1, 64)
				raw = raw[8:]
			}
		}
		text = append(text, ']')
		t.scratch = text
	default:
		text = raw
	}
	return appendLengthEncodedBytes(dst, text)
}

func appendCalendar(dst, raw []byte) []byte {
	pair := func(i int) byte { return (raw[i]-'0')*10 + raw[i+1] - '0' }
	year := uint16(pair(0))*100 + uint16(pair(2))
	pos := len(dst)
	dst = append(dst, 4, byte(year), byte(year>>8), pair(5), pair(8))
	if len(raw) == 10 {
		return dst
	}
	dst[pos] = 7
	dst = append(dst, pair(11), pair(14), pair(17))
	us := uint32(pair(20))*10000 + uint32(pair(22))*100 + uint32(pair(24))
	if us != 0 {
		dst[pos] = 11
		dst = binary.LittleEndian.AppendUint32(dst, us)
	}
	return dst
}

func appendTimeValue(dst []byte, v int64, scale int, bin bool) []byte {
	neg := byte(0)
	if v < 0 {
		neg = 1
		v = -v
	}
	sec, us := v/1000000, uint32(v%1000000)
	if bin {
		if v == 0 {
			return append(dst, 0)
		}
		size := byte(8)
		if us != 0 {
			size = 12
		}
		dst = binary.LittleEndian.AppendUint32(append(dst, size, neg), uint32(sec/86400))
		dst = append(dst, byte(sec/3600%24), byte(sec/60%60), byte(sec%60))
		if us != 0 {
			dst = binary.LittleEndian.AppendUint32(dst, us)
		}
		return dst
	}
	pos := len(dst)
	dst = append(dst, 0)
	if neg != 0 {
		dst = append(dst, '-')
	}
	if sec < 36000 {
		dst = append(dst, '0')
	}
	dst = strconv.AppendInt(dst, sec/3600, 10)
	for _, n := range []int64{sec / 60 % 60, sec % 60} {
		dst = append(dst, ':', '0'+byte(n/10), '0'+byte(n%10))
	}
	if scale > 0 {
		dst = append(dst, '.')
		for div := uint32(100000); scale > 0; scale-- {
			dst = append(dst, '0'+byte(us/div%10))
			div /= 10
		}
	}
	dst[pos] = byte(len(dst) - pos - 1)
	return dst
}
