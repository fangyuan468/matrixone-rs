package gateway

import (
	"bytes"
	"encoding/binary"
	"testing"
	"time"

	"github.com/go-mysql-org/go-mysql/client"
	"github.com/go-mysql-org/go-mysql/mysql"
)

func TestFieldListUsesSessionDatabase(t *testing.T) {
	address := longDataServer(t)
	connect := func(user, password, db string) *client.Conn {
		t.Helper()
		conn, err := client.Connect(address, user, password, db)
		if err != nil {
			t.Fatal(err)
		}
		t.Cleanup(func() { _ = conn.Close() })
		if err := conn.SetDeadline(time.Now().Add(10 * time.Second)); err != nil {
			t.Fatal(err)
		}
		return conn
	}
	exec := func(c *client.Conn, sql string) {
		t.Helper()
		result, err := c.Execute(sql)
		if err != nil {
			t.Fatalf("%s: %v", sql, err)
		}
		result.Close()
	}
	fieldList := func(c *client.Conn, table, wildcard string, status uint16, wantError bool) {
		t.Helper()
		packet := append(make([]byte, 4), mysql.COM_FIELD_LIST)
		packet = append(packet, table...)
		packet = append(packet, 0)
		packet = append(packet, wildcard...)
		c.ResetSequence()
		if err := c.WritePacket(packet); err != nil {
			t.Fatal(err)
		}
		got, err := c.ReadPacket()
		if err != nil {
			t.Fatal(err)
		}
		if wantError {
			if !bytes.HasPrefix(got, []byte("\xff\x16\x04#HY000No database selected")) {
				t.Fatalf("COM_FIELD_LIST without database: expected 1046/HY000, got %q", got)
			}
		} else if len(got) != 5 || got[0] != mysql.EOF_HEADER || binary.LittleEndian.Uint16(got[1:3]) != 0 || binary.LittleEndian.Uint16(got[3:]) != status {
			t.Fatalf("COM_FIELD_LIST %q,%q: expected empty EOF with status %d, got %x", table, wildcard, status, got)
		}
		result, err := c.Execute("SELECT 7")
		if err != nil {
			t.Fatal(err)
		}
		defer result.Close()
		value, err := result.GetInt(0, 0)
		if err != nil || value != 7 {
			t.Fatalf("query after COM_FIELD_LIST: got %d, %v", value, err)
		}
	}

	c := connect("fixture", "fixture-only", "")
	const auto = mysql.SERVER_STATUS_AUTOCOMMIT
	fieldList(c, "t", "", 0, true)
	if err := c.UseDB("missing_db"); err == nil {
		t.Fatal("selecting nonexistent database succeeded")
	}
	fieldList(c, "t", "", 0, true)
	exec(c, "CREATE DATABASE flist")
	exec(c, "USE flist")
	exec(c, "CREATE TABLE t (id INT PRIMARY KEY)")
	fieldList(c, "t", "i%", auto, false)
	fieldList(c, "does_not_exist", "%", auto, false)
	if err := c.UseDB("missing_db"); err == nil {
		t.Fatal("selecting nonexistent database succeeded")
	}
	fieldList(c, "t", "", auto, false)
	exec(c, "BEGIN")
	fieldList(c, "t", "", auto|mysql.SERVER_STATUS_IN_TRANS, false)
	exec(c, "ROLLBACK")
	fieldList(c, "t", "", auto, false)
	exec(c, "SET autocommit=0")
	fieldList(c, "t", "", 0, false)
	exec(c, "SET autocommit=1")
	fieldList(connect("fixture", "fixture-only", "flist"), "t", "", auto, false)
	other := connect("fixture", "fixture-only", "")
	if err := other.UseDB("flist"); err != nil {
		t.Fatal(err)
	}
	fieldList(other, "t", "", auto, false)
	exec(c, "DROP DATABASE flist")
	fieldList(c, "t", "", 0, true)

	exec(c, "CREATE ACCOUNT fltenant ADMIN_NAME admin IDENTIFIED BY 'synthetic-admin'")
	admin := connect("fltenant:admin", "synthetic-admin", "")
	fieldList(admin, "t", "", 0, true)
	exec(admin, "CREATE TABLE default.t (id INT PRIMARY KEY)")
	exec(admin, "CREATE ROLE r")
	exec(admin, "CREATE USER u IDENTIFIED BY 'synthetic-user' DEFAULT ROLE r")
	exec(admin, "GRANT CONNECT ON ACCOUNT * TO r")
	member := connect("fltenant:u:r", "synthetic-user", "default")
	fieldList(member, "t", "", auto, false)
	if _, err := member.Execute("SELECT * FROM t"); err == nil {
		t.Fatal("role can read table without SELECT grant")
	}
}
