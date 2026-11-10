package main

import (
	"context"
	"errors"
	"fmt"
	"net"
	"runtime"
	"sync/atomic"
	"time"

	driver "github.com/go-sql-driver/mysql"
	"vitess.io/vitess/go/mysql"
)

type budgetListener struct{ net.Listener }

func (l budgetListener) Accept() (net.Conn, error) {
	conn, err := l.Listener.Accept()
	if err != nil {
		return nil, err
	}
	bounded := &budgetConn{Conn: conn}
	bounded.remaining.Store(128 * 1024)
	return bounded, nil
}

// This mirrors a byte-counting socket wrapper, not a MySQL packet-header guard.
type budgetConn struct {
	net.Conn
	remaining atomic.Int64
}

func (c *budgetConn) Read(p []byte) (int, error) {
	remaining := c.remaining.Load()
	if remaining <= 0 {
		return 0, errors.New("wire budget exceeded")
	}
	if int64(len(p)) > remaining {
		p = p[:remaining]
	}
	n, err := c.Conn.Read(p)
	c.remaining.Add(-int64(n))
	return n, err
}

// A valid four-byte header can make the protocol library allocate its stated
// body size before the socket's aggregate byte limit receives any body bytes.
func probePacketAllocation(auth mysql.AuthServer) error {
	listener, err := net.Listen("tcp", "127.0.0.1:0")
	if err != nil {
		return err
	}
	h := handler{preparedID: make(chan uint32, 1), longData: make(chan int, 1)}
	server, err := mysql.NewFromListener(budgetListener{listener}, auth, h, 5*time.Second, 5*time.Second, false, 0, 0, false)
	if err != nil {
		_ = listener.Close()
		return err
	}
	go server.Accept()
	defer server.Close()

	var raw net.Conn
	cfg := driver.NewConfig()
	cfg.User, cfg.Passwd, cfg.Net, cfg.Addr = "alpha:admin", "synthetic-a", "tcp", listener.Addr().String()
	cfg.DialFunc = func(ctx context.Context, network, addr string) (net.Conn, error) {
		var err error
		raw, err = (&net.Dialer{}).DialContext(ctx, network, addr)
		return raw, err
	}
	connector, err := driver.NewConnector(cfg)
	if err != nil {
		return err
	}
	conn, err := connector.Connect(context.Background())
	if err != nil {
		return err
	}
	defer conn.Close()
	runtime.GC()
	var before, current runtime.MemStats
	runtime.ReadMemStats(&before)
	// Eight MiB advertised body; intentionally send no body.
	if _, err := raw.Write([]byte{0, 0, 128, 0}); err != nil {
		return err
	}
	deadline := time.Now().Add(2 * time.Second)
	for time.Now().Before(deadline) {
		runtime.ReadMemStats(&current)
		if current.HeapAlloc > before.HeapAlloc+4*1024*1024 {
			fmt.Printf("packet header: 8 MiB advertised with no body; heap grew by at least 4 MiB despite 128 KiB read budget\n")
			return raw.Close()
		}
		time.Sleep(10 * time.Millisecond)
	}
	return fmt.Errorf("packet-header allocation was not observed")
}
