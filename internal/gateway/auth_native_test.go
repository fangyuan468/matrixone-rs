package gateway

import (
	"bytes"
	"context"
	"encoding/binary"
	"fmt"
	"io"
	"net"
	"testing"
	"time"

	"github.com/fangyuan468/matrixone-rs/internal/kernel"
	"github.com/go-mysql-org/go-mysql/mysql"
)

// These protocol fixtures use only synthetic passwords and a temporary server.
func TestNativeHashAuthenticationWire(t *testing.T) {
	engine, err := kernel.Open(t.TempDir())
	if err != nil {
		t.Fatal(err)
	}
	listener, err := net.Listen("tcp", "127.0.0.1:0")
	if err != nil {
		_ = engine.Close()
		t.Fatal(err)
	}
	ctx, cancel := context.WithCancel(context.Background())
	done := make(chan error, 1)
	go func() { done <- Serve(ctx, listener, engine, "fixture", "fixture-only", DefaultMaxConnections) }()
	defer func() {
		cancel()
		select {
		case err := <-done:
			if err != nil {
				t.Error(err)
			}
		case <-time.After(6 * time.Second):
			t.Error("server did not stop")
		}
		if err := engine.Close(); err != nil {
			t.Error(err)
		}
	}()

	challenges := make(map[string]bool)
	for _, size := range []int{0, 1, 19, 20, 21, 255} {
		code, challenge, err := nativeAuthProbe(listener.Addr().String(), size, false)
		if err != nil {
			t.Fatalf("response length %d: %v", size, err)
		}
		want := byte(0xff)
		if size == 20 {
			want = 0x00
		}
		if code != want {
			t.Fatalf("response length %d: packet 0x%x, want 0x%x", size, code, want)
		}
		if len(challenge) != 20 || challenges[string(challenge)] {
			t.Fatal("challenge has incorrect length or was reused")
		}
		for _, b := range challenge {
			if b < 30 || b >= 127 {
				t.Fatal("challenge byte outside the existing protocol range")
			}
		}
		challenges[string(challenge)] = true
	}
	// A client requesting another plugin is switched to native authentication;
	// the reply must be checked against the newly generated challenge.
	code, _, err := nativeAuthProbe(listener.Addr().String(), 20, true)
	if err != nil || code != 0x00 {
		t.Fatalf("authentication switch: packet 0x%x, error %v", code, err)
	}
}

func nativeAuthProbe(address string, size int, switchPlugin bool) (byte, []byte, error) {
	conn, err := net.DialTimeout("tcp", address, 2*time.Second)
	if err != nil {
		return 0, nil, err
	}
	defer conn.Close()
	if err := conn.SetDeadline(time.Now().Add(3 * time.Second)); err != nil {
		return 0, nil, err
	}
	hello, err := readAuthPacket(conn)
	if err != nil || len(hello) < 2 {
		return 0, nil, fmt.Errorf("greeting: %v", err)
	}
	versionEnd := bytes.IndexByte(hello[1:], 0)
	pos := versionEnd + 2 + 4
	if versionEnd < 0 || len(hello) < pos+8+1+2+1+2+2+1+10+12 {
		return 0, nil, fmt.Errorf("invalid greeting")
	}
	challenge := append([]byte(nil), hello[pos:pos+8]...)
	pos += 8 + 1 + 2 + 1 + 2 + 2 + 1 + 10
	challenge = append(challenge, hello[pos:pos+12]...)
	response := mysql.CalcNativePassword(challenge, []byte("fixture-only"))
	if size < len(response) {
		response = response[:size]
	} else {
		response = append(response, make([]byte, size-len(response))...)
	}
	plugin := mysql.AUTH_NATIVE_PASSWORD
	if switchPlugin {
		plugin = mysql.AUTH_CACHING_SHA2_PASSWORD
	}
	payload := make([]byte, 32)
	binary.LittleEndian.PutUint32(payload, 0x00088201) // protocol 4.1, secure connection, plugin auth
	payload[8] = 33
	payload = append(payload, []byte("fixture")...)
	payload = append(payload, 0, byte(len(response)))
	payload = append(payload, response...)
	payload = append(payload, []byte(plugin)...)
	payload = append(payload, 0)
	if err := writeAuthPacket(conn, 1, payload); err != nil {
		return 0, nil, err
	}
	packet, err := readAuthPacket(conn)
	if err != nil || len(packet) == 0 {
		return 0, nil, fmt.Errorf("authentication response: %v", err)
	}
	if switchPlugin {
		nameEnd := bytes.IndexByte(packet[1:], 0)
		if packet[0] != 0xfe || nameEnd < 0 || string(packet[1:nameEnd+1]) != mysql.AUTH_NATIVE_PASSWORD || len(packet) < nameEnd+2+20 {
			return 0, nil, fmt.Errorf("invalid authentication switch")
		}
		newChallenge := packet[nameEnd+2 : nameEnd+2+20]
		if bytes.Equal(newChallenge, challenge) {
			return 0, nil, fmt.Errorf("authentication switch reused challenge")
		}
		if err := writeAuthPacket(conn, 3, mysql.CalcNativePassword(newChallenge, []byte("fixture-only"))); err != nil {
			return 0, nil, err
		}
		packet, err = readAuthPacket(conn)
		if err != nil || len(packet) == 0 {
			return 0, nil, fmt.Errorf("authentication switch response: %v", err)
		}
	}
	return packet[0], challenge, nil
}

func readAuthPacket(r io.Reader) ([]byte, error) {
	header := make([]byte, 4)
	if _, err := io.ReadFull(r, header); err != nil {
		return nil, err
	}
	size := int(header[0]) | int(header[1])<<8 | int(header[2])<<16
	if size > 128*1024 {
		return nil, fmt.Errorf("unexpected packet size")
	}
	packet := make([]byte, size)
	_, err := io.ReadFull(r, packet)
	return packet, err
}

func writeAuthPacket(w io.Writer, sequence byte, payload []byte) error {
	header := []byte{byte(len(payload)), byte(len(payload) >> 8), byte(len(payload) >> 16), sequence}
	_, err := w.Write(append(header, payload...))
	return err
}
