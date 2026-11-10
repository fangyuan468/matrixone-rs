package main

import (
	"bytes"
	"crypto/sha1"
	"encoding/binary"
	"errors"
	"fmt"
	"io"
	"net"
	"time"

	"vitess.io/vitess/go/mysql"
	"vitess.io/vitess/go/mysql/sqlerror"
)

// This is an experiment, not the production credential store. Vitess v0.22.4
// indexes the response without checking its size; guard the HashStorage API.
type checkedAuth struct{ static *mysql.AuthServerStatic }

func (a checkedAuth) AuthMethods() []mysql.AuthMethod {
	return []mysql.AuthMethod{mysql.NewMysqlNativeAuthMethod(a, a)}
}

func (checkedAuth) DefaultAuthMethodDescription() mysql.AuthMethodDescription {
	return mysql.MysqlNativePassword
}

func (a checkedAuth) HandleUser(user string) bool { return a.static.HandleUser(user) }

func (a checkedAuth) UserEntryWithHash(c *mysql.Conn, salt []byte, user string, response []byte, addr net.Addr) (mysql.Getter, error) {
	if len(response) != sha1.Size {
		return nil, sqlerror.NewSQLErrorf(sqlerror.ERAccessDeniedError, sqlerror.SSAccessDeniedError, "access denied")
	}
	return a.static.UserEntryWithHash(c, salt, user, response, addr)
}

// Exercise the actual wire server: malformed lengths must return an error, not
// panic or authenticate. Only a correctly sized response may authenticate.
func probeLengths(address string) error {
	for _, length := range []int{0, 1, 19, 20, 21, 255} {
		kind, err := lengthResponse(address, length)
		if err != nil {
			return fmt.Errorf("authentication response length %d: %w", length, err)
		}
		if (length == sha1.Size && kind != 0x00) || (length != sha1.Size && kind != 0xff) {
			return fmt.Errorf("authentication response length %d: unexpected packet 0x%02x", length, kind)
		}
		fmt.Printf("authentication response length %d: expected packet 0x%02x\n", length, kind)
	}
	return nil
}

func characterizeStatic(address string) error {
	_, err := lengthResponse(address, 1)
	if !errors.Is(err, io.EOF) {
		return fmt.Errorf("static provider: expected short-response disconnect, got %v", err)
	}
	kind, err := lengthResponse(address, 21)
	if err != nil || kind != 0x00 {
		return fmt.Errorf("static provider: expected valid response with extra byte to be accepted, packet 0x%02x: %v", kind, err)
	}
	fmt.Println("static provider: short response disconnected; valid response with extra byte accepted")
	return nil
}

func lengthResponse(address string, length int) (byte, error) {
	conn, err := net.DialTimeout("tcp", address, 5*time.Second)
	if err != nil {
		return 0, err
	}
	defer conn.Close()
	if err := conn.SetDeadline(time.Now().Add(5 * time.Second)); err != nil {
		return 0, err
	}
	hello, err := readPacket(conn)
	if err != nil {
		return 0, err
	}
	if len(hello) < 2 {
		return 0, fmt.Errorf("invalid server greeting")
	}
	endVersion := bytes.IndexByte(hello[1:], 0)
	if endVersion < 0 {
		return 0, fmt.Errorf("invalid server greeting")
	}
	pos := endVersion + 2 + 4
	if len(hello) < pos+8+1+2+1+2+2+1+10+12 {
		return 0, fmt.Errorf("short server greeting")
	}
	salt := append([]byte{}, hello[pos:pos+8]...)
	pos += 8 + 1 + 2 + 1 + 2 + 2 + 1 + 10
	salt = append(salt, hello[pos:pos+12]...)
	response := mysql.ScrambleMysqlNativePassword(salt, []byte("synthetic-a"))
	if length < len(response) {
		response = response[:length]
	} else {
		response = append(response, make([]byte, length-len(response))...)
	}
	payload := make([]byte, 32)
	binary.LittleEndian.PutUint32(payload, 0x00088201) // protocol 4.1, secure connection, plugin auth
	payload[8] = 33
	payload = append(payload, []byte("alpha:admin")...)
	payload = append(payload, 0, byte(len(response)))
	payload = append(payload, response...)
	payload = append(payload, []byte("mysql_native_password")...)
	payload = append(payload, 0)
	header := []byte{byte(len(payload)), byte(len(payload) >> 8), byte(len(payload) >> 16), 1}
	if _, err := io.Copy(conn, bytes.NewReader(append(header, payload...))); err != nil {
		return 0, err
	}
	packet, err := readPacket(conn)
	if err != nil {
		return 0, err
	}
	if len(packet) == 0 {
		return 0, fmt.Errorf("empty server response")
	}
	if packet[0] == 0xfe && length == 0 {
		// An empty initial response requests a plugin switch; answer with an
		// empty switch response so the credential provider still sees length 0.
		if _, err := conn.Write([]byte{0, 0, 0, 3}); err != nil {
			return 0, err
		}
		packet, err = readPacket(conn)
		if err != nil {
			return 0, err
		}
		if len(packet) == 0 {
			return 0, fmt.Errorf("empty auth-switch response")
		}
	}
	if packet[0] == 0xff && (len(packet) < 3 || binary.LittleEndian.Uint16(packet[1:3]) != 1045) {
		return 0, fmt.Errorf("unexpected authentication error")
	}
	return packet[0], nil
}

func readPacket(r io.Reader) ([]byte, error) {
	header := make([]byte, 4)
	if _, err := io.ReadFull(r, header); err != nil {
		return nil, err
	}
	length := int(header[0]) | int(header[1])<<8 | int(header[2])<<16
	packet := make([]byte, length)
	_, err := io.ReadFull(r, packet)
	return packet, err
}
