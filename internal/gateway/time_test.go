package gateway

import (
	"bytes"
	"encoding/binary"
	"encoding/json"
	"testing"
	"time"

	"github.com/fangyuan468/matrixone-rs/internal/kernel"
	"github.com/go-mysql-org/go-mysql/client"
	"github.com/go-mysql-org/go-mysql/mysql"
)

func TestTimeMetadataAndEncoding(t *testing.T) {
	scale := uint32(3)
	reply := kernel.Reply{Columns: []kernel.Column{{Name: "t", Kind: "time", Scale: &scale}}, Rows: [][]kernel.Cell{
		{{Type: "time", Value: json.RawMessage(`-93784123000`)}}, {{Type: "null"}},
	}}
	for _, binaryRows := range []bool{false, true} {
		got, err := result(reply, binaryRows)
		if err != nil {
			t.Fatal(err)
		}
		if got.Fields[0].Type != mysql.MYSQL_TYPE_TIME || got.Fields[0].Decimal != 0 || got.Fields[0].ColumnLength != 64 {
			t.Fatalf("TIME metadata: %+v", got.Fields[0])
		}
		want := append([]byte{13}, []byte("-26:03:04.123")...)
		if binaryRows {
			want = []byte{0, 0, 12, 1, 1, 0, 0, 0, 2, 3, 4, 0x78, 0xe0, 1, 0}
		}
		if !bytes.Equal(got.RowDatas[0], want) {
			t.Fatalf("binary=%v: %v", binaryRows, got.RowDatas[0])
		}
	}
	for _, invalid := range []string{`-93784123001`, `9223372036854775807`} {
		reply.Rows[0][0].Value = json.RawMessage(invalid)
		if _, err := result(reply, true); err == nil {
			t.Fatalf("accepted invalid TIME %s", invalid)
		}
	}
}

func TestTimeTextPreparedAndRestart(t *testing.T) {
	path := t.TempDir()
	db, stop := startTestServer(t, path)
	defer func() { stop() }()
	execSQL(t, db, "CREATE TABLE times(id TIME(3) PRIMARY KEY, value TIME(6) UNIQUE)")
	execSQL(t, db, "INSERT INTO times VALUES(?,?)", "-12:34:56.9995", "26:03:04.12")
	check := func() {
		t.Helper()
		var got string
		if err := db.QueryRow("SELECT id FROM times WHERE id=?", "-12:34:57").Scan(&got); err != nil || got != "-12:34:57" {
			t.Fatalf("prepared TIME: %q %v", got, err)
		}
	}
	check()
	stop()
	db, stop = startTestServer(t, path)
	check()
}

func TestTimePreparedRejectsMalformedFields(t *testing.T) {
	h := &handler{}
	for _, value := range [][]byte{
		{2, 0, 0, 0, 0, 0, 0, 0},
		{0, 0, 0, 0, 0, 24, 0, 0},
		{0, 0, 0, 0, 0, 0, 60, 0},
		{0, 0, 0, 0, 0, 0, 0, 60},
		{0, 0, 0, 0, 0, 0, 0, 0, 0x40, 0x42, 0x0f, 0},
		{0},
	} {
		_, err := h.HandleStmtExecute(nil, "SELECT ?", []any{mysql.TypedBytes{Type: mysql.MYSQL_TYPE_TIME, Bytes: value}})
		if err == nil {
			t.Fatalf("accepted malformed TIME parameter %v", value)
		}
	}
}

func TestTimePreparedBinaryParameters(t *testing.T) {
	c, err := client.Connect(longDataServer(t), "fixture", "fixture-only", "default")
	if err != nil {
		t.Fatal(err)
	}
	defer c.Close()
	if err := c.SetDeadline(time.Now().Add(10 * time.Second)); err != nil {
		t.Fatal(err)
	}
	if _, err := c.Execute("CREATE TABLE times(t TIME(6))"); err != nil {
		t.Fatal(err)
	}
	stmt, err := c.Prepare("INSERT INTO times VALUES (?)")
	if err != nil {
		t.Fatal(err)
	}
	defer stmt.Close()
	for _, item := range []struct {
		value []byte
		want  byte
	}{
		{nil, mysql.OK_HEADER},
		{[]byte{1, 1, 0, 0, 0, 2, 3, 4}, mysql.OK_HEADER},
		{[]byte{0, 1, 0, 0, 0, 2, 3, 4, 0x78, 0xe0, 1, 0}, mysql.OK_HEADER},
		{[]byte{0, 0, 0, 0, 0, 24, 0, 0}, mysql.ERR_HEADER},
	} {
		packet := make([]byte, 19+len(item.value))
		packet[4] = mysql.COM_STMT_EXECUTE
		binary.LittleEndian.PutUint32(packet[5:9], stmt.ID)
		packet[10] = 1 // iteration count
		packet[15] = 1 // new parameter type
		packet[16] = mysql.MYSQL_TYPE_TIME
		packet[18] = byte(len(item.value))
		copy(packet[19:], item.value)
		c.ResetSequence()
		if err := c.WritePacket(packet); err != nil {
			t.Fatal(err)
		}
		got, err := c.ReadPacket()
		if err != nil || len(got) == 0 || got[0] != item.want {
			t.Fatalf("TIME parameter %v: packet=%x err=%v", item.value, got, err)
		}
	}
	rows, err := c.Execute("SELECT t FROM times ORDER BY t")
	if err != nil {
		t.Fatal(err)
	}
	for i, want := range []string{"-26:03:04.000000", "00:00:00.000000", "26:03:04.123000"} {
		got, err := rows.GetString(i, 0)
		if err != nil || got != want {
			t.Fatalf("row %d: %q %v", i, got, err)
		}
	}
}
