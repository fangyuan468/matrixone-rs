package gateway

import (
	"bytes"
	"context"
	"io"
	"net"
	"testing"
	"time"

	"github.com/fangyuan468/matrixone-rs/internal/kernel"
	driver "github.com/go-sql-driver/mysql"
)

func TestOversizedPacketHeaderClosesConnection(t *testing.T) {
	engine, err := kernel.Open(t.TempDir())
	if err != nil {
		t.Fatal(err)
	}
	defer engine.Close()
	listener, err := net.Listen("tcp", "127.0.0.1:0")
	if err != nil {
		t.Fatal(err)
	}
	ctx, cancel := context.WithCancel(context.Background())
	done := make(chan error, 1)
	go func() { done <- Serve(ctx, listener, engine, "fixture", "fixture-only", DefaultMaxConnections) }()
	defer func() {
		cancel()
		if err := <-done; err != nil {
			t.Error(err)
		}
	}()

	for _, authenticated := range []bool{false, true} {
		name := "handshake"
		if authenticated {
			name = "command"
		}
		t.Run(name, func(t *testing.T) {
			var raw net.Conn
			if authenticated {
				cfg := driver.NewConfig()
				cfg.User, cfg.Passwd, cfg.Net, cfg.Addr = "fixture", "fixture-only", "tcp", listener.Addr().String()
				cfg.DialFunc = func(ctx context.Context, network, address string) (net.Conn, error) {
					var err error
					raw, err = (&net.Dialer{}).DialContext(ctx, network, address)
					return raw, err
				}
				connector, err := driver.NewConnector(cfg)
				if err != nil {
					t.Fatal(err)
				}
				conn, err := connector.Connect(ctx)
				if err != nil {
					t.Fatal(err)
				}
				defer conn.Close()
			} else {
				raw, err = net.Dial("tcp", listener.Addr().String())
				if err != nil {
					t.Fatal(err)
				}
				var greeting [4]byte
				if _, err := io.ReadFull(raw, greeting[:]); err != nil {
					t.Fatal(err)
				}
				length := int(greeting[0]) | int(greeting[1])<<8 | int(greeting[2])<<16
				if _, err := io.CopyN(io.Discard, raw, int64(length)); err != nil {
					t.Fatal(err)
				}
			}
			defer raw.Close()
			sequence := byte(1)
			if authenticated {
				sequence = 0
			}
			// Advertise an 8 MiB body without sending it. The server must reject
			// the header before asking its protocol library to allocate the body.
			if _, err := raw.Write([]byte{0, 0, 128, sequence}); err != nil {
				t.Fatal(err)
			}
			if err := raw.SetReadDeadline(time.Now().Add(time.Second)); err != nil {
				t.Fatal(err)
			}
			// A handshake may send an error packet before closing.
			if _, err := io.CopyN(io.Discard, raw, 4096); err == nil {
				t.Fatal("oversized incomplete packet was not rejected")
			} else if timeout, ok := err.(net.Error); ok && timeout.Timeout() {
				t.Fatal("server waited for an oversized body instead of rejecting its header")
			}
		})
	}
}

func TestPacketBudgetFragmentedAndPipelinedFrames(t *testing.T) {
	first := []byte{3, 0, 0, 0, 'o', 'n', 'e'}
	second := []byte{0, 0, 0, 0}
	third := []byte{2, 0, 0, 0, 'o', 'k'}
	stream := append(append(append([]byte{}, first...), second...), third...)
	for _, fragmented := range []bool{false, true} {
		name := "pipelined"
		if fragmented {
			name = "fragmented"
		}
		t.Run(name, func(t *testing.T) {
			server, peer := net.Pipe()
			defer server.Close()
			defer peer.Close()
			go func() {
				if !fragmented {
					_, _ = peer.Write(stream)
					return
				}
				for _, b := range stream {
					if _, err := peer.Write([]byte{b}); err != nil {
						return
					}
				}
			}()
			bounded := &boundedConn{Conn: server}
			for _, frame := range [][]byte{first, second, third} {
				bounded.beginCommand()
				bounded.remaining = len(frame)
				got := make([]byte, len(frame))
				if _, err := io.ReadFull(bounded, got); err != nil {
					t.Fatal(err)
				}
				if !bytes.Equal(got, frame) || bounded.remaining != 0 {
					t.Fatalf("frame=%v, remaining=%d", got, bounded.remaining)
				}
			}
		})
	}
}

func TestLocalPacketBudgetIsIndependentOfCommandBudget(t *testing.T) {
	server, peer := net.Pipe()
	defer server.Close()
	defer peer.Close()
	// A LOCAL packet can exceed the normal command budget. Only the header is
	// needed to prove the budget check does not reject it prematurely.
	go func() { _, _ = peer.Write([]byte{0, 0, 80, 2}) }() // 5 MiB
	bounded := &boundedConn{Conn: server}
	bounded.beginLocal()
	var header [4]byte
	if _, err := io.ReadFull(bounded, header[:]); err != nil {
		t.Fatalf("LOCAL packet rejected by command budget: %v", err)
	}

	other, sender := net.Pipe()
	defer other.Close()
	defer sender.Close()
	go func() { _, _ = sender.Write([]byte{10, 0, 0, 2}) }()
	limited := &boundedConn{Conn: other}
	limited.beginLocal()
	limited.remaining = 13 // packet plus header requires 14 bytes
	if _, err := io.ReadFull(limited, header[:]); err == nil {
		t.Fatal("packet exceeding LOCAL budget accepted")
	}
}
