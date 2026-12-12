package gateway

import (
	"context"
	"encoding/binary"
	"fmt"
	"net"
	"strings"
	"testing"
	"time"

	"github.com/fangyuan468/matrixone-rs/internal/kernel"
	"github.com/go-mysql-org/go-mysql/client"
	"github.com/go-mysql-org/go-mysql/mysql"
)

func longDataServer(t *testing.T) string {
	t.Helper()
	engine, err := kernel.Open(t.TempDir())
	if err != nil {
		t.Fatal(err)
	}
	return startFixtureGateway(t, engine)
}

func startFixtureGateway(t *testing.T, engine *kernel.Engine) string {
	t.Helper()
	listener, err := net.Listen("tcp", "127.0.0.1:0")
	if err != nil {
		_ = engine.Close()
		t.Fatal(err)
	}
	ctx, cancel := context.WithCancel(context.Background())
	done := make(chan error, 1)
	go func() { done <- Serve(ctx, listener, engine, "fixture", "fixture-only", DefaultMaxConnections) }()
	t.Cleanup(func() {
		cancel()
		if err := <-done; err != nil {
			t.Error(err)
		}
		if err := engine.Close(); err != nil {
			t.Error(err)
		}
	})
	return listener.Addr().String()
}

func longDataClient(t *testing.T, address string) *client.Conn {
	t.Helper()
	c, err := client.Connect(address, "fixture", "fixture-only", "default")
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { _ = c.Close() })
	if err := c.SetDeadline(time.Now().Add(10 * time.Second)); err != nil {
		t.Fatal(err)
	}
	if _, err := c.Execute("CREATE TABLE long_values (v TEXT)"); err != nil {
		t.Fatal(err)
	}
	return c
}

func prepareLongData(t *testing.T, c *client.Conn) *client.Stmt {
	t.Helper()
	stmt, err := c.Prepare("INSERT INTO long_values VALUES (?)")
	if err != nil {
		t.Fatal(err)
	}
	return stmt
}

func TestLongDataBudgetRejectsAccumulation(t *testing.T) {
	c := longDataClient(t, longDataServer(t))
	stmt := prepareLongData(t, c)
	if err := sendLongDataTotal(c, stmt.ID, kernel.MaxPreparedLongDataBytes); err != nil {
		t.Fatal(err)
	}
	if err := c.Ping(); err != nil {
		t.Fatalf("within-budget long data: %v", err)
	}
	err := sendLongData(c, stmt.ID, 1)
	if err == nil {
		err = c.Ping()
	}
	if err == nil {
		t.Fatal("connection accepted accumulated long data beyond its budget")
	}
}

func TestLongDataBudgetReleasesAfterSuccess(t *testing.T) {
	c := longDataClient(t, longDataServer(t))
	first := prepareLongData(t, c)
	for range 2 {
		if err := sendLongData(c, first.ID, 16*1024); err != nil {
			t.Fatal(err)
		}
	}
	if packet, err := executeLongData(c, first.ID); err != nil || len(packet) == 0 || packet[0] != mysql.OK_HEADER {
		t.Fatalf("execute buffered parameter: packet=%x err=%v", packet, err)
	}
	result, err := c.Execute("SELECT v FROM long_values")
	if err != nil {
		t.Fatal(err)
	}
	got, err := result.GetString(0, 0)
	if err != nil || got != strings.Repeat("x", 32*1024) {
		t.Fatalf("fragmented value length=%d err=%v", len(got), err)
	}
	if err := sendLongDataTotal(c, first.ID, kernel.MaxPreparedLongDataBytes); err != nil {
		t.Fatal(err)
	}
	if err := c.Ping(); err != nil {
		t.Fatalf("successful execution did not release its budget: %v", err)
	}
}

func TestLongDataBudgetRetainsFailedExecution(t *testing.T) {
	c := longDataClient(t, longDataServer(t))
	if _, err := c.Execute("CREATE TABLE long_data_overflow (v VARCHAR(1))"); err != nil {
		t.Fatal(err)
	}
	first, err := c.Prepare("INSERT INTO long_data_overflow VALUES (?)")
	if err != nil {
		t.Fatal(err)
	}
	if err := sendLongDataTotal(c, first.ID, kernel.MaxPreparedLongDataBytes); err != nil {
		t.Fatal(err)
	}
	if packet, err := executeLongData(c, first.ID); err != nil || len(packet) == 0 || packet[0] != mysql.ERR_HEADER {
		t.Fatalf("column assignment should fail: packet=%x err=%v", packet, err)
	}
	if err := sendLongData(c, first.ID, 1); err == nil {
		if err = c.Ping(); err == nil {
			t.Fatal("failed execution incorrectly released buffered parameter")
		}
	}
}

func TestLongDataBudgetReleasesOnlyResetStatement(t *testing.T) {
	c := longDataClient(t, longDataServer(t))
	first, second := prepareLongData(t, c), prepareLongData(t, c)
	for _, item := range []struct {
		id   uint32
		size int
	}{{first.ID, 32 * 1024}, {second.ID, 32 * 1024}} {
		if err := sendLongData(c, item.id, item.size); err != nil {
			t.Fatal(err)
		}
	}
	if packet, err := statementCommand(c, mysql.COM_STMT_RESET, first.ID); err != nil || len(packet) == 0 || packet[0] != mysql.OK_HEADER {
		t.Fatalf("reset: packet=%x err=%v", packet, err)
	}
	if err := sendLongDataTotal(c, first.ID, kernel.MaxPreparedLongDataBytes); err != nil {
		t.Fatal(err)
	}
	if err := c.Ping(); err != nil {
		t.Fatalf("reset did not release its budget: %v", err)
	}
	if err := sendLongDataTotal(c, second.ID, kernel.MaxPreparedLongDataBytes); err == nil {
		if err = c.Ping(); err == nil {
			t.Fatal("reset released another statement's data")
		}
	}
}

func TestLongDataBudgetReleasesClosedStatement(t *testing.T) {
	c := longDataClient(t, longDataServer(t))
	statements := make([]*client.Stmt, 32)
	for i := range statements {
		statements[i] = prepareLongData(t, c)
		if err := sendLongData(c, statements[i].ID, 1); err != nil {
			t.Fatal(err)
		}
	}
	if err := statements[0].Close(); err != nil {
		t.Fatal(err)
	}
	newStatement := prepareLongData(t, c)
	if err := sendLongData(c, newStatement.ID, 1); err != nil {
		t.Fatal(err)
	}
	if err := c.Ping(); err != nil {
		t.Fatalf("close did not release its budget: %v", err)
	}
}

func executeLongData(c *client.Conn, id uint32) ([]byte, error) {
	data := make([]byte, 4+12)
	data[4] = mysql.COM_STMT_EXECUTE
	binary.LittleEndian.PutUint32(data[5:9], id)
	data[10] = 1 // one iteration; null bitmap and new-parameters flag are zero
	c.ResetSequence()
	if err := c.WritePacket(data); err != nil {
		return nil, err
	}
	return c.ReadPacket()
}

func statementCommand(c *client.Conn, command byte, id uint32) ([]byte, error) {
	c.ResetSequence()
	packet := make([]byte, 4+5)
	packet[4] = command
	binary.LittleEndian.PutUint32(packet[5:9], id)
	if err := c.WritePacket(packet); err != nil {
		return nil, err
	}
	if command != mysql.COM_STMT_RESET {
		return nil, fmt.Errorf("unexpected command %x", command)
	}
	return c.ReadPacket()
}

func sendLongDataTotal(c *client.Conn, statement uint32, total int) error {
	for total > 0 {
		size := min(total, 64*1024)
		if err := sendLongData(c, statement, size); err != nil {
			return err
		}
		total -= size
	}
	return nil
}

func sendLongData(c *client.Conn, statement uint32, size int) error {
	c.ResetSequence()
	packet := make([]byte, 4+7+size)
	packet[4] = mysql.COM_STMT_SEND_LONG_DATA
	binary.LittleEndian.PutUint32(packet[5:9], statement)
	for i := 11; i < len(packet); i++ {
		packet[i] = 'x'
	}
	return c.WritePacket(packet)
}
