package server

import (
	"bytes"
	"io"
	"net"
	"testing"

	"github.com/go-mysql-org/go-mysql/packet"
)

func TestLocalInfilePhysicalPackets(t *testing.T) {
	server, client := net.Pipe()
	defer server.Close()
	defer client.Close()
	c := &Conn{Conn: packet.NewTLSConn(server)}
	c.Sequence = 1
	done := make(chan error, 1)
	go func() {
		var header [4]byte
		if _, err := io.ReadFull(client, header[:]); err != nil {
			done <- err
			return
		}
		request := make([]byte, int(header[0]))
		if _, err := io.ReadFull(client, request); err != nil {
			done <- err
			return
		}
		if header[3] != 1 || !bytes.Equal(request, []byte("\xfbclient.csv")) {
			t.Errorf("unexpected request %v %v", header, request)
		}
		// A maximum-size physical packet must not swallow the following empty terminator.
		body := bytes.Repeat([]byte{'x'}, 0xffffff)
		if _, err := client.Write([]byte{0xff, 0xff, 0xff, 2}); err != nil {
			done <- err
			return
		}
		if _, err := client.Write(body); err != nil {
			done <- err
			return
		}
		_, err := client.Write([]byte{0, 0, 0, 3})
		done <- err
	}()
	var count int
	if err := c.LocalInfile("client.csv", func(b []byte) error { count += len(b); return nil }); err != nil {
		t.Fatal(err)
	}
	if err := <-done; err != nil {
		t.Fatal(err)
	}
	if count != 0xffffff || c.Sequence != 4 {
		t.Fatalf("count=%d sequence=%d", count, c.Sequence)
	}
}

func TestLocalInfileTruncatedFrame(t *testing.T) {
	server, client := net.Pipe()
	defer server.Close()
	c := &Conn{Conn: packet.NewTLSConn(server)}
	c.Sequence = 1
	go func() {
		var request [6]byte
		_, _ = io.ReadFull(client, request[:])
		_, _ = client.Write([]byte{4, 0, 0, 2, 'a'})
		_ = client.Close()
	}()
	if err := c.LocalInfile("x", func([]byte) error { return nil }); err == nil {
		t.Fatal("truncated frame accepted")
	}
}

func TestLocalInfilePreservesErrorLikeBytes(t *testing.T) {
	server, client := net.Pipe()
	defer server.Close()
	defer client.Close()
	c := &Conn{Conn: packet.NewTLSConn(server)}
	c.Sequence = 1
	payload := []byte{0xff, 1, 2, '#', 'H', 'Y', '0', '0', '0', '\n'}
	done := make(chan error, 1)
	go func() {
		var request [6]byte
		if _, err := io.ReadFull(client, request[:]); err != nil {
			done <- err
			return
		}
		frame := append([]byte{byte(len(payload)), 0, 0, 2}, payload...)
		frame = append(frame, 0, 0, 0, 3)
		_, err := client.Write(frame)
		done <- err
	}()
	var got []byte
	if err := c.LocalInfile("x", func(b []byte) error { got = append(got, b...); return nil }); err != nil {
		t.Fatal(err)
	}
	if err := <-done; err != nil {
		t.Fatal(err)
	}
	if !bytes.Equal(got, payload) {
		t.Fatalf("got %x, want %x", got, payload)
	}
}
