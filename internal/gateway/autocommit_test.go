package gateway

import (
	"context"
	"net"
	"strings"
	"testing"
	"time"

	"github.com/fangyuan468/matrixone-rs/internal/kernel"
	"github.com/go-mysql-org/go-mysql/client"
	"github.com/go-mysql-org/go-mysql/mysql"
)

func TestAutocommitWireStatusAndDisconnect(t *testing.T) {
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
	connect := func() *client.Conn {
		t.Helper()
		c, err := client.Connect(listener.Addr().String(), "fixture", "fixture-only", "")
		if err != nil {
			t.Fatal(err)
		}
		return c
	}
	a, b := connect(), connect()
	defer b.Close()
	query := func(c *client.Conn, sql string, wantStatus uint16) *mysql.Result {
		t.Helper()
		result, err := c.Execute(sql)
		if err != nil {
			t.Fatalf("%s: %v", sql, err)
		}
		const mask = mysql.SERVER_STATUS_AUTOCOMMIT | mysql.SERVER_STATUS_IN_TRANS
		if got := result.Status & mask; got != wantStatus {
			t.Fatalf("%s status: got %d, want %d", sql, got, wantStatus)
		}
		return result
	}
	query(b, "CREATE DATABASE app", mysql.SERVER_STATUS_AUTOCOMMIT)
	if err := b.UseDB("app"); err != nil {
		t.Fatal(err)
	}
	query(b, "CREATE TABLE t(id INT PRIMARY KEY)", mysql.SERVER_STATUS_AUTOCOMMIT)
	query(a, "SET autocommit=0", 0)
	variableSQL := "SELECT @@session.autocommit AS setting, @@autocommit+1"
	checkVariables := func(result *mysql.Result) {
		t.Helper()
		if string(result.Fields[0].Name) != "setting" || result.Fields[0].Type != mysql.MYSQL_TYPE_BLOB || result.Fields[0].Charset != 33 || result.Fields[0].ColumnLength != 0 || result.Fields[0].Flag != 0 {
			t.Fatalf("system variable metadata: %+v", result.Fields[0])
		}
		if value, err := result.GetString(0, 0); err != nil || value != "0" {
			t.Fatalf("system variable value: %q %v", value, err)
		}
		if value, err := result.GetInt(0, 1); err != nil || value != 1 {
			t.Fatalf("system variable expression: %d %v", value, err)
		}
	}
	// Prepared and text queries must both expose the reference metadata and value.
	prepared, err := a.Prepare(variableSQL)
	if err != nil {
		t.Fatal(err)
	}
	preparedResult, err := prepared.Execute()
	if err != nil {
		t.Fatal(err)
	}
	checkVariables(preparedResult)
	if err := prepared.Close(); err != nil {
		t.Fatal(err)
	}
	checkVariables(query(a, variableSQL, mysql.SERVER_STATUS_IN_TRANS))
	query(a, "ROLLBACK", 0)
	if err := a.UseDB("app"); err != nil {
		t.Fatal(err)
	}
	if status := a.StatusString(); !strings.Contains(status, "SERVER_STATUS_IN_TRANS") || strings.Contains(status, "SERVER_STATUS_AUTOCOMMIT") {
		t.Fatalf("COM_INIT_DB status: %s", status)
	}
	query(a, "INSERT INTO t VALUES(1)", mysql.SERVER_STATUS_IN_TRANS)
	if rows := query(b, "SELECT * FROM t", mysql.SERVER_STATUS_AUTOCOMMIT).RowNumber(); rows != 0 {
		t.Fatalf("read uncommitted row: %d", rows)
	}
	query(a, "SET autocommit=1", mysql.SERVER_STATUS_AUTOCOMMIT)
	if rows := query(b, "SELECT * FROM t", mysql.SERVER_STATUS_AUTOCOMMIT).RowNumber(); rows != 1 {
		t.Fatalf("committed rows: %d", rows)
	}
	const explicit = mysql.SERVER_STATUS_AUTOCOMMIT | mysql.SERVER_STATUS_IN_TRANS
	query(a, "BEGIN", explicit)
	ddl, err := a.Prepare("CREATE TABLE pending(id INT PRIMARY KEY)")
	if err != nil {
		t.Fatal(err)
	}
	ddlResult, err := ddl.Execute()
	if err != nil {
		t.Fatal(err)
	}
	if got := ddlResult.Status & explicit; got != explicit {
		t.Fatalf("prepared DDL status: got %d, want %d", got, explicit)
	}
	if err := ddl.Close(); err != nil {
		t.Fatal(err)
	}
	query(a, "INSERT INTO pending VALUES(7)", explicit)
	if _, err := b.Execute("SELECT id FROM pending"); err == nil {
		t.Fatal("uncommitted table was visible to another connection")
	}
	query(a, "ROLLBACK", mysql.SERVER_STATUS_AUTOCOMMIT)
	if _, err := b.Execute("SELECT id FROM pending"); err == nil {
		t.Fatal("rolled back table remained visible")
	}
	query(a, "BEGIN", explicit)
	query(a, "CREATE TABLE pending(id INT PRIMARY KEY)", explicit)
	query(a, "INSERT INTO pending VALUES(7)", explicit)
	query(a, "COMMIT", mysql.SERVER_STATUS_AUTOCOMMIT)
	if rows := query(b, "SELECT id FROM pending", mysql.SERVER_STATUS_AUTOCOMMIT).RowNumber(); rows != 1 {
		t.Fatalf("committed DDL rows: %d", rows)
	}
	query(a, "SET autocommit=0", 0)
	query(a, "INSERT INTO t VALUES(2)", mysql.SERVER_STATUS_IN_TRANS)
	if err := a.Close(); err != nil {
		t.Fatal(err)
	}
	// Shutdown of the connection releases the transaction before the next write.
	deadline := time.Now().Add(3 * time.Second)
	for {
		_, err = b.Execute("INSERT INTO t VALUES(3)")
		if err == nil {
			break
		}
		if time.Now().After(deadline) || !strings.Contains(err.Error(), "1205") {
			t.Fatal(err)
		}
		time.Sleep(10 * time.Millisecond)
	}
	if rows := query(b, "SELECT * FROM t", mysql.SERVER_STATUS_AUTOCOMMIT).RowNumber(); rows != 2 {
		t.Fatalf("rows after disconnect: %d", rows)
	}
}
