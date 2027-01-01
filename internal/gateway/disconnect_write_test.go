package gateway

import (
	"bufio"
	"bytes"
	"context"
	"errors"
	"fmt"
	"io"
	"net"
	"strings"
	"testing"
	"time"

	"github.com/fangyuan468/matrixone-rs/internal/kernel"
	"github.com/go-mysql-org/go-mysql/client"
	"github.com/go-mysql-org/go-mysql/mysql"
)

func TestDisconnectedWriterReleasesTransaction(t *testing.T) {
	for _, mode := range []string{"idle-fin", "idle-rst", "active-fin", "active-rst", "active-pipelined-fin", "active-pipelined-rst", "active-delayed-fin"} {
		t.Run(mode, func(t *testing.T) {
			engine, err := kernel.Open(t.TempDir())
			if err != nil {
				t.Fatal(err)
			}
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
				if err := engine.Close(); err != nil {
					t.Error(err)
				}
			}()
			connect := func() *client.Conn {
				c, err := client.Connect(listener.Addr().String(), "fixture", "fixture-only", "default")
				if err != nil {
					t.Fatal(err)
				}
				return c
			}
			a, b := connect(), connect()
			defer b.Close()
			exec := func(c *client.Conn, q string) {
				t.Helper()
				if _, err := c.Execute(q); err != nil {
					t.Fatalf("%s: %v", q, err)
				}
			}
			exec(b, "CREATE TABLE t(id INT PRIMARY KEY, v INT, payload VARCHAR(32))")
			exec(a, "BEGIN")
			exec(a, "INSERT INTO t VALUES (1, 1, 'prior')")
			if _, err := b.Execute("CREATE DATABASE while_locked"); err == nil {
				t.Fatal("writer did not hold the write lock")
			}
			var active chan error
			if !strings.HasPrefix(mode, "idle") {
				active = make(chan error, 1)
				go func() {
					_, err := a.Execute("INSERT INTO t SELECT result, result, 'abcdefghijklmnopqrst' FROM generate_series(2,8192000) g")
					active <- err
				}()
				delay := 200 * time.Millisecond
				if strings.Contains(mode, "delayed") {
					// Leave time to stage private fragments while the source
					// is still producing rows on the bounded insert path.
					delay = 3 * time.Second
				}
				time.Sleep(delay)
				select {
				case err := <-active:
					t.Fatalf("write finished before disconnect: %v", err)
				default:
				}
				if strings.Contains(mode, "pipelined") {
					// A queued command must not disable FIN/RST observation.
					if _, err := a.Conn.Conn.Write([]byte{9, 0, 0, 0, 3, 83, 69, 76, 69, 67, 84, 32, 49}); err != nil {
						t.Fatal(err)
					}
					time.Sleep(100 * time.Millisecond)
				}
			}
			raw := a.Conn.Conn.(*net.TCPConn)
			if strings.HasSuffix(mode, "rst") {
				if err := raw.SetLinger(0); err != nil {
					t.Fatal(err)
				}
			}
			start := time.Now()
			if err := raw.Close(); err != nil {
				t.Fatal(err)
			}
			deadline := start.Add(time.Second)
			retries := 0
			for {
				_, err := b.Execute("CREATE DATABASE released")
				if err == nil {
					break
				}
				if time.Now().After(deadline) {
					t.Fatalf("writer not released within 1s: %v", err)
				}
				retries++
				time.Sleep(10 * time.Millisecond)
			}
			exec(b, "DROP DATABASE released")
			exec(b, "INSERT INTO t VALUES (2, 2, 'after')")
			if time.Now().After(deadline) {
				t.Fatal("DDL and INSERT did not all complete within 1s of disconnect")
			}
			t.Logf("post-disconnect DDL and INSERT completed in %s after %d retries", time.Since(start), retries)
			result, err := b.Execute("SELECT COUNT(*),MIN(id),MAX(id) FROM t")
			if err != nil {
				t.Fatal(err)
			}
			defer result.Close()
			for column, want := range []int64{1, 2, 2} {
				value, err := result.GetInt(0, column)
				if err != nil || value != want {
					t.Fatalf("disconnected transaction left unexpected rows, column %d is %d (%v), want %d", column, value, err, want)
				}
			}
			if active != nil {
				select {
				case err := <-active:
					if err == nil {
						t.Fatal("disconnected write succeeded")
					}
				case <-time.After(time.Second):
					t.Fatal("disconnected write did not return")
				}
			}
		})
	}
}

func TestWatchQueryConnectionReplaysPipelinedCommands(t *testing.T) {
	listener, err := net.Listen("tcp", "127.0.0.1:0")
	if err != nil {
		t.Fatal(err)
	}
	defer listener.Close()
	clientConn, err := net.Dial("tcp", listener.Addr().String())
	if err != nil {
		t.Fatal(err)
	}
	defer clientConn.Close()
	serverConn, err := listener.Accept()
	if err != nil {
		t.Fatal(err)
	}
	defer serverConn.Close()
	bounded := &boundedConn{Conn: serverConn, remaining: commandWireBudget}
	bounded.reader = bufio.NewReader(boundedInput{bounded})
	first := []byte{1, 0, 0, 0, mysql.COM_PING}
	second := []byte{9, 0, 0, 0, mysql.COM_QUERY, 'S', 'E', 'L', 'E', 'C', 'T', ' ', '1'}
	if _, err := clientConn.Write(first); err != nil {
		t.Fatal(err)
	}
	if _, err := bounded.reader.Peek(len(first)); err != nil {
		t.Fatal(err)
	}
	cancelled := make(chan struct{}, 1)
	stop := watchQueryConnection(bounded, func() { cancelled <- struct{}{} })
	if _, err := clientConn.Write(second); err != nil {
		t.Fatal(err)
	}
	time.Sleep(50 * time.Millisecond)
	select {
	case <-cancelled:
		t.Fatal("COM_PING packet length was mistaken for COM_QUIT")
	default:
	}
	stop()
	for _, want := range [][]byte{first, second} {
		bounded.beginCommand()
		got := make([]byte, len(want))
		if _, err := io.ReadFull(bounded, got); err != nil {
			t.Fatal(err)
		}
		if !bytes.Equal(got, want) {
			t.Fatalf("replayed %v, want %v", got, want)
		}
		bounded.finishCommand()
	}
}

func TestWatchQueryConnectionCancelsOnQuitPacket(t *testing.T) {
	listener, err := net.Listen("tcp", "127.0.0.1:0")
	if err != nil {
		t.Fatal(err)
	}
	defer listener.Close()
	clientConn, err := net.Dial("tcp", listener.Addr().String())
	if err != nil {
		t.Fatal(err)
	}
	defer clientConn.Close()
	serverConn, err := listener.Accept()
	if err != nil {
		t.Fatal(err)
	}
	defer serverConn.Close()
	cancelled := make(chan struct{}, 1)
	stop := watchQueryConnection(&boundedConn{Conn: serverConn}, func() { cancelled <- struct{}{} })
	defer stop()
	if _, err := clientConn.Write([]byte{1, 0, 0, 0, mysql.COM_QUIT}); err != nil {
		t.Fatal(err)
	}
	select {
	case <-cancelled:
	case <-time.After(time.Second):
		t.Fatal("COM_QUIT did not cancel query")
	}
}

func TestWatchQueryConnectionBoundsPipelinedBytes(t *testing.T) {
	listener, err := net.Listen("tcp", "127.0.0.1:0")
	if err != nil {
		t.Fatal(err)
	}
	defer listener.Close()
	clientConn, err := net.Dial("tcp", listener.Addr().String())
	if err != nil {
		t.Fatal(err)
	}
	defer clientConn.Close()
	serverConn, err := listener.Accept()
	if err != nil {
		t.Fatal(err)
	}
	defer serverConn.Close()
	cancelled := make(chan struct{}, 1)
	stop := watchQueryConnection(&boundedConn{Conn: serverConn}, func() { cancelled <- struct{}{} })
	defer stop()
	if err := clientConn.SetWriteDeadline(time.Now().Add(3 * time.Second)); err != nil {
		t.Fatal(err)
	}
	_, _ = clientConn.Write(bytes.Repeat([]byte{42}, commandWireBudget+1))
	select {
	case <-cancelled:
	case <-time.After(time.Second):
		t.Fatal("unbounded pipelined input")
	}
}

func TestDisconnectedNativeWriterPreservesRepeatableRead(t *testing.T) {
	for _, end := range []string{"disconnect", "ROLLBACK", "COMMIT"} {
		for _, mode := range []string{"text", "named", "binary"} {
			t.Run(end+"/"+mode, func(t *testing.T) {
				engine, err := kernel.OpenService(t.TempDir(), "REPEATABLE-READ", false)
				if err != nil {
					t.Fatal(err)
				}
				address := startFixtureGateway(t, engine)
				connect := func() *client.Conn {
					t.Helper()
					conn, err := client.Connect(address, "fixture", "fixture-only", "default")
					if err != nil {
						t.Fatal(err)
					}
					t.Cleanup(func() { _ = conn.Close() })
					if err := conn.SetDeadline(time.Now().Add(15 * time.Second)); err != nil {
						t.Fatal(err)
					}
					return conn
				}
				writer, reader, observer := connect(), connect(), connect()
				exec := func(conn *client.Conn, query string) {
					t.Helper()
					result, err := conn.Execute(query)
					if err != nil {
						t.Fatalf("%s: %v", query, err)
					}
					result.Close()
				}
				run := func(conn *client.Conn, query string) (*mysql.Result, error) {
					t.Helper()
					switch mode {
					case "named":
						exec(conn, "PREPARE p FROM '"+query+"'")
						defer exec(conn, "DEALLOCATE PREPARE p")
						return conn.Execute("EXECUTE p")
					case "binary":
						stmt, err := conn.Prepare(query)
						if err != nil {
							t.Fatalf("prepare %s: %v", query, err)
						}
						defer stmt.Close()
						fields, err := stmt.GetColumnFields()
						if err != nil || stmt.ParamNum() != 0 || len(fields) != stmt.ColumnNum() {
							t.Fatalf("prepare %s: fields=%v err=%v", query, fields, err)
						}
						if strings.HasPrefix(query, "SELECT") {
							if len(fields) != 1 || string(fields[0].Name) != "v" || fields[0].Type != mysql.MYSQL_TYPE_LONG {
								t.Fatalf("prepare %s: unexpected fields %v", query, fields)
							}
						} else if len(fields) != 0 {
							t.Fatalf("prepare %s: expected no result columns", query)
						}
						return stmt.Execute()
					default:
						return conn.Execute(query)
					}
				}
				check := func(conn *client.Conn, id, want int64) {
					t.Helper()
					query := fmt.Sprintf("SELECT v FROM epoch_probe WHERE id=%d", id)
					result, err := run(conn, query)
					if err != nil {
						t.Fatal(err)
					}
					defer result.Close()
					got, err := result.GetInt(0, 0)
					if err != nil || got != want || result.RowNumber() != 1 ||
						len(result.Fields) != 1 || string(result.Fields[0].Name) != "v" ||
						result.Fields[0].Type != mysql.MYSQL_TYPE_LONG {
						t.Fatalf("%s: got %d (%v), want %d and one INT column", query, got, err, want)
					}
				}
				// Updates without a primary key use a native transaction
				// once an explicit RR transaction needs to write.
				exec(observer, "CREATE TABLE epoch_probe(id INT, v INT)")
				exec(observer, "INSERT INTO epoch_probe VALUES (1,10),(2,20)")
				exec(reader, "BEGIN")
				check(reader, 2, 20)
				exec(writer, "BEGIN")
				exec(writer, "UPDATE epoch_probe SET v=11 WHERE id=1")
				check(writer, 1, 11)
				check(observer, 1, 10)
				if end == "disconnect" {
					if err := writer.Conn.Conn.Close(); err != nil {
						t.Fatal(err)
					}
				} else {
					exec(writer, end)
				}

				const update = "UPDATE epoch_probe SET v=21 WHERE id=2"
				result, err := run(reader, update)
				if end == "COMMIT" {
					var wire *mysql.MyError
					if !errors.As(err, &wire) || wire.Code != 1235 || wire.State != "0A000" ||
						!strings.Contains(wire.Message, "current REPEATABLE READ snapshot") {
						t.Fatalf("execute after real commit: %v", err)
					}
					check(reader, 2, 20)
				} else {
					if err != nil {
						t.Fatalf("execute after %s: %v", end, err)
					}
					if result.AffectedRows != 1 || result.HasResultset() ||
						result.Status&mysql.SERVER_STATUS_IN_TRANS == 0 {
						t.Errorf("update: affected=%d status=%d", result.AffectedRows, result.Status)
					}
					result.Close()
					check(reader, 2, 21)
				}
				check(observer, 2, 20)
				exec(reader, "ROLLBACK")
				check(reader, 2, 20)
				wantWriter := int64(10)
				if end == "COMMIT" {
					wantWriter = 11
				}
				check(observer, 1, wantWriter)
			})
		}
	}
}
