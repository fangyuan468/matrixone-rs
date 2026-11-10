package main

import (
	"context"
	"encoding/binary"
	"fmt"
	"io"
	"net"
	"time"

	driver "github.com/go-sql-driver/mysql"
)

// Three individually bounded packets demonstrate that the Vitess handler sees
// their accumulated long parameter only at EXECUTE, not on each chunk.
func probeLongData(address string, h handler) error {
	var raw net.Conn
	cfg := driver.NewConfig()
	cfg.User, cfg.Passwd, cfg.Net, cfg.Addr = "alpha:admin", "synthetic-a", "tcp", address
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
	if err := raw.SetDeadline(time.Now().Add(5 * time.Second)); err != nil {
		return err
	}
	stmt, err := conn.Prepare("select ?")
	if err != nil {
		return err
	}
	defer stmt.Close()
	id := <-h.preparedID
	const chunkSize = 64 * 1024
	for range 3 {
		packet := make([]byte, 7+chunkSize)
		packet[0] = 0x18 // COM_STMT_SEND_LONG_DATA
		binary.LittleEndian.PutUint32(packet[1:5], id)
		if err := writeCommand(raw, packet); err != nil {
			return err
		}
	}
	execute := make([]byte, 12)
	execute[0] = 0x17 // COM_STMT_EXECUTE
	binary.LittleEndian.PutUint32(execute[1:5], id)
	execute[6] = 1 // iteration count
	if err := writeCommand(raw, execute); err != nil {
		return err
	}
	result, err := readPacket(raw)
	if err != nil {
		return err
	}
	if len(result) == 0 || result[0] != 0 {
		return fmt.Errorf("long-data execution returned a non-OK packet")
	}
	if got := <-h.longData; got != 3*chunkSize {
		return fmt.Errorf("long-data bytes: got %d, want %d", got, 3*chunkSize)
	}
	fmt.Printf("long data: three %d-byte chunks accumulated %d bytes before execute callback\n", chunkSize, 3*chunkSize)
	return nil
}

func writeCommand(w io.Writer, packet []byte) error {
	n := len(packet)
	header := []byte{byte(n), byte(n >> 8), byte(n >> 16), 0}
	if _, err := w.Write(header); err != nil {
		return err
	}
	_, err := w.Write(packet)
	return err
}
