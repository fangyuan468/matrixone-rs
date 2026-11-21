package gateway

import (
	"bytes"
	"database/sql"
	"encoding/binary"
	"encoding/json"
	"testing"

	"github.com/fangyuan468/matrixone-rs/internal/kernel"
	"github.com/go-mysql-org/go-mysql/client"
	"github.com/go-mysql-org/go-mysql/mysql"
	driver "github.com/go-sql-driver/mysql"
)

func TestBinaryMetadataAndRawTextResults(t *testing.T) {
	width := uint32(3)
	reply := kernel.Reply{Columns: []kernel.Column{{Name: "b", Kind: "binary", Length: &width}, {Name: "z", Kind: "blob"}, {Name: "s", Kind: "varchar"}}, Rows: [][]kernel.Cell{{{Type: "binary", Value: json.RawMessage(`[255,0]`)}, {Type: "binary", Value: json.RawMessage(`[]`)}, {Type: "binary", Value: json.RawMessage(`[128]`)}}}}
	for _, prepared := range []bool{false, true} {
		got, err := result(reply, prepared)
		if err != nil {
			t.Fatal(err)
		}
		if got.Fields[0].Type != mysql.MYSQL_TYPE_VARCHAR || got.Fields[0].ColumnLength != 9 || got.Fields[0].Charset != 33 || got.Fields[0].Flag != 0 {
			t.Fatalf("binary metadata: %+v", got.Fields[0])
		}
		if got.Fields[1].Type != mysql.MYSQL_TYPE_BLOB || got.Fields[1].ColumnLength != 64*1024*1024*3 || got.Fields[1].Charset != 63 || got.Fields[1].Flag != 0 {
			t.Fatalf("blob metadata: %+v", got.Fields[1])
		}
		want := []byte{2, 255, 0, 0, 1, 128}
		if prepared {
			want = append([]byte{0, 0}, want...)
		}
		if !bytes.Equal(got.RowDatas[0], want) {
			t.Fatalf("prepared=%v: %x", prepared, got.RowDatas[0])
		}
	}
}

func TestBinaryColumnsTextPreparedAndRestart(t *testing.T) {
	path := t.TempDir()
	db, stop := startTestServer(t, path)
	defer func() { stop() }()
	execSQL(t, db, "CREATE TABLE binary_values(id INT PRIMARY KEY,b BINARY(3) UNIQUE,v VARBINARY(4),z BLOB)")
	stmt, err := db.Prepare("INSERT INTO binary_values VALUES(?,?,?,?)")
	if err != nil {
		t.Fatal(err)
	}
	if _, err = stmt.Exec(1, []byte{255}, []byte{0, 128}, []byte{}); err != nil {
		t.Fatal(err)
	}
	if _, err = stmt.Exec(2, "b", []byte{}, nil); err != nil {
		t.Fatal(err)
	}
	stmt.Close()
	execSQL(t, db, "INSERT INTO binary_values SELECT CHAR_LENGTH('abc'),'a',X'00','ab_def'")
	check := func() {
		t.Helper()
		for _, prepared := range []bool{false, true} {
			query := "SELECT b,v,z,CONCAT(v,X'ff'),CAST(v AS TEXT) FROM binary_values WHERE id=1"
			var rows *sql.Rows
			if prepared {
				s, err := db.Prepare(query)
				if err != nil {
					t.Fatal(err)
				}
				defer s.Close()
				rows, err = s.Query()
				if err != nil {
					t.Fatal(err)
				}
			} else {
				rows, err = db.Query(query)
				if err != nil {
					t.Fatal(err)
				}
			}
			if !rows.Next() {
				t.Fatal(rows.Err())
			}
			var b, v, z, concat, cast []byte
			if err := rows.Scan(&b, &v, &z, &concat, &cast); err != nil {
				t.Fatal(err)
			}
			if !bytes.Equal(b, []byte{255, 0, 0}) || !bytes.Equal(v, []byte{0, 128}) || z == nil || len(z) != 0 || !bytes.Equal(concat, []byte{0, 128, 255}) || !bytes.Equal(cast, v) {
				t.Fatalf("prepared=%v: %x %x %v %x %x", prepared, b, v, z, concat, cast)
			}
			if rows.Next() || rows.Err() != nil {
				t.Fatal(rows.Err())
			}
			rows.Close()
		}
		var z []byte
		if err := db.QueryRow("SELECT z FROM binary_values WHERE id=?", 2).Scan(&z); err != nil || z != nil {
			t.Fatalf("NULL blob: %v %v", z, err)
		}
		var id int
		var hex string
		if err := db.QueryRow("SELECT id,HEX(z) FROM binary_values WHERE z LIKE ?", []byte("ab%")).Scan(&id, &hex); err != nil || id != 3 || hex != "61625F646566" {
			t.Fatalf("binary expression and prepared predicate: %d %s %v", id, hex, err)
		}
		for _, prepared := range []bool{false, true} {
			query := "SELECT HEX(b'1101100'),REPEAT(0b1111111100000000,0b10),CAST(TIMESTAMP '2024-02-29 12:34:56' AS BINARY(6)),CHAR_LENGTH('你好')+CHAR_LENGTH('再见'),LEFT('abcd',b'10'),0b10+3"
			var row *sql.Row
			if prepared {
				stmt, err := db.Prepare(query)
				if err != nil {
					t.Fatal(err)
				}
				defer stmt.Close()
				row = stmt.QueryRow()
			} else {
				row = db.QueryRow(query)
			}
			var hex string
			var repeated, temporal []byte
			var length uint64
			var prefix string
			var sum int64
			if err := row.Scan(&hex, &repeated, &temporal, &length, &prefix, &sum); err != nil || hex != "6C" || !bytes.Equal(repeated, []byte{255, 0, 255, 0}) || !bytes.Equal(temporal, []byte("2024-0")) || length != 4 || prefix != "ab" || sum != 5 {
				t.Fatalf("literal and length result prepared=%v: %s %x %s %d %s %d %v", prepared, hex, repeated, temporal, length, prefix, sum, err)
			}
		}
	}
	check()
	stop()
	db, stop = startTestServer(t, path)
	check()
}

func TestGoDriverInterpolatedBinaryRoundTrip(t *testing.T) {
	interpolate := func(config *driver.Config) error {
		config.InterpolateParams = true
		return nil
	}
	db, stop := startTestServer(t, t.TempDir(), interpolate)
	defer stop()
	execSQL(t, db, "CREATE TABLE interpolated_binary(id INT PRIMARY KEY,content BLOB)")
	initial := []byte{1, 2}
	execSQL(t, db, "INSERT INTO interpolated_binary VALUES(?,?)", 1, initial)
	want := append([]byte{0, 1, 2, 0xff, 0x80, '\'', '\\', '\n', '\r', 0x1a, '"'}, "客户🚀"...)
	execSQL(t, db, "UPDATE interpolated_binary SET content=? WHERE id=?", want, 1)
	var got []byte
	if err := db.QueryRow("SELECT content FROM interpolated_binary WHERE id=?", 1).Scan(&got); err != nil || !bytes.Equal(got, want) {
		t.Fatalf("interpolated binary roundtrip: got %x, want %x, error %v", got, want, err)
	}
}

func TestBlobWireParametersPreserveEmptyAndNonUTF8(t *testing.T) {
	c, err := client.Connect(longDataServer(t), "fixture", "fixture-only", "default")
	if err != nil {
		t.Fatal(err)
	}
	defer c.Close()
	if _, err := c.Execute("CREATE TABLE blobs(z BLOB)"); err != nil {
		t.Fatal(err)
	}
	stmt, err := c.Prepare("INSERT INTO blobs VALUES(?)")
	if err != nil {
		t.Fatal(err)
	}
	defer stmt.Close()
	for _, typ := range []byte{mysql.MYSQL_TYPE_BLOB, mysql.MYSQL_TYPE_TINY_BLOB, mysql.MYSQL_TYPE_MEDIUM_BLOB, mysql.MYSQL_TYPE_LONG_BLOB, mysql.MYSQL_TYPE_VAR_STRING} {
		for _, value := range [][]byte{{}, {0, 255, 128}} {
			payload := mysql.PutLengthEncodedString(value)
			packet := make([]byte, 18+len(payload))
			packet[4] = mysql.COM_STMT_EXECUTE
			binary.LittleEndian.PutUint32(packet[5:9], stmt.ID)
			packet[10] = 1
			packet[15] = 1
			packet[16] = typ
			copy(packet[18:], payload)
			c.ResetSequence()
			if err := c.WritePacket(packet); err != nil {
				t.Fatal(err)
			}
			got, err := c.ReadPacket()
			if err != nil || len(got) == 0 || got[0] != mysql.OK_HEADER {
				t.Fatalf("type=%x value=%x: %x %v", typ, value, got, err)
			}
		}
	}
	rows, err := c.Execute("SELECT z FROM blobs")
	if err != nil {
		t.Fatal(err)
	}
	if len(rows.Values) != 10 {
		t.Fatalf("rows=%d", len(rows.Values))
	}
	for i := 0; i < 10; i++ {
		got, err := rows.GetString(i, 0)
		want := ""
		if i%2 == 1 {
			want = string([]byte{0, 255, 128})
		}
		isNull, nullErr := rows.IsNull(i, 0)
		if err != nil || nullErr != nil || got != want || isNull {
			t.Fatalf("row %d: %x %v %v", i, got, err, nullErr)
		}
	}
}

func TestGoDriverBatchLongDataPersistsSkillPackages(t *testing.T) {
	clientPacket := func(config *driver.Config) error {
		config.MaxAllowedPacket = 64 * 1024
		return nil
	}
	db, stop := startTestServer(t, t.TempDir(), clientPacket)
	defer stop()
	execSQL(t, db, "CREATE TABLE batch_skill_files(workspace_id VARCHAR(64),skill_id VARCHAR(64),skill_version INT,file_path_hash VARCHAR(64),file_path TEXT,file_kind VARCHAR(32),media_type VARCHAR(64),sha256 VARCHAR(64),size_bytes BIGINT,content MEDIUMBLOB,created_at TIMESTAMP(6))")
	sizes := []int{8847, 10729, 3211, 4819, 3293, 6528, 10909, 5543, 12752, 35290, 1419}
	var query bytes.Buffer
	query.WriteString("INSERT INTO batch_skill_files VALUES ")
	args := make([]any, 0, len(sizes)*11)
	total := 0
	for row, size := range sizes {
		if row > 0 {
			query.WriteByte(',')
		}
		query.WriteString("(?,?,?,?,?,?,?,?,?,?,?)")
		content := bytes.Repeat([]byte{'x'}, size)
		args = append(args, "system", "skill", 1, "hash", "path", "script", "text/plain", "digest", size, content, "2026-11-20 12:00:00")
		total += size
	}
	stmt, err := db.Prepare(query.String())
	if err != nil {
		t.Fatal(err)
	}
	defer stmt.Close()
	if _, err := stmt.Exec(args...); err != nil {
		t.Fatal(err)
	}
	var rows, stored, bytesStored int
	if err := db.QueryRow("SELECT COUNT(*),SUM(size_bytes),SUM(LENGTH(content)) FROM batch_skill_files").Scan(&rows, &stored, &bytesStored); err != nil {
		t.Fatal(err)
	}
	if rows != len(sizes) || stored != total || bytesStored != total {
		t.Fatalf("rows=%d stored=%d bytes=%d, want %d/%d", rows, stored, bytesStored, len(sizes), total)
	}
}
