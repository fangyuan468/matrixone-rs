package gateway

import (
	"context"
	"database/sql"
	"encoding/binary"
	"errors"
	"fmt"
	"io"
	"math"
	"net"
	"strings"
	"testing"
	"time"

	"github.com/fangyuan468/matrixone-rs/internal/kernel"
	"github.com/go-mysql-org/go-mysql/client"
	"github.com/go-mysql-org/go-mysql/mysql"
	driver "github.com/go-sql-driver/mysql"
)

// All credentials and rows in this file are synthetic fixtures.
func startTestServer(t *testing.T, path string, options ...driver.Option) (*sql.DB, func()) {
	return startTestServerWithLimit(t, path, DefaultMaxConnections, options...)
}

func startTestServerWithLimit(t *testing.T, path string, limit int, options ...driver.Option) (*sql.DB, func()) {
	t.Helper()
	config := driver.NewConfig()
	if err := config.Apply(options...); err != nil {
		t.Fatal(err)
	}
	engine, err := kernel.Open(path)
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
	go func() { done <- Serve(ctx, listener, engine, "fixture", "fixture-only", limit) }()
	config.User, config.Passwd = "fixture", "fixture-only"
	config.Net, config.Addr, config.DBName = "tcp", listener.Addr().String(), "default"
	config.Timeout = 2 * time.Second
	config.ReadTimeout, config.WriteTimeout = 5*time.Second, 5*time.Second
	connector, err := driver.NewConnector(config)
	if err != nil {
		t.Fatal(err)
	}
	db := sql.OpenDB(connector)
	db.SetMaxOpenConns(4)
	stop := func() {
		_ = db.Close()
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
	}
	return db, stop
}

func execSQL(t *testing.T, db interface {
	Exec(string, ...any) (sql.Result, error)
}, query string, args ...any) {
	t.Helper()
	if _, err := db.Exec(query, args...); err != nil {
		t.Fatalf("%s: %v", query, err)
	}
}

func TestNonLoopbackListenerRequiresOptInAndAuthentication(t *testing.T) {
	engine, err := kernel.Open(t.TempDir())
	if err != nil {
		t.Fatal(err)
	}
	listener, err := net.Listen("tcp4", "0.0.0.0:0")
	if err != nil {
		_ = engine.Close()
		t.Fatal(err)
	}
	ctx, cancel := context.WithCancel(context.Background())
	var done chan error
	defer func() {
		cancel()
		_ = listener.Close()
		if done != nil {
			select {
			case err := <-done:
				if err != nil {
					t.Error(err)
				}
			case <-time.After(6 * time.Second):
				t.Error("server did not stop")
			}
		}
		if err := engine.Close(); err != nil {
			t.Error(err)
		}
	}()
	if err := Serve(ctx, listener, engine, "fixture", "fixture-only", DefaultMaxConnections); err == nil {
		t.Fatal("wildcard listener accepted without explicit opt-in")
	}
	if err := ServeWithOptions(ctx, listener, engine, "fixture", "", ServeOptions{
		MaxConnections: DefaultMaxConnections, AllowNonLoopback: true,
	}); err == nil {
		t.Fatal("wildcard listener accepted without a password")
	}
	done = make(chan error, 1)
	go func() {
		done <- ServeWithOptions(ctx, listener, engine, "fixture", "fixture-only", ServeOptions{
			MaxConnections: DefaultMaxConnections, AllowNonLoopback: true,
		})
	}()
	address := fmt.Sprintf("127.0.0.1:%d", listener.Addr().(*net.TCPAddr).Port)
	if conn, err := client.Connect(address, "fixture", "wrong-password", ""); err == nil {
		_ = conn.Close()
		t.Fatal("wildcard listener accepted invalid credentials")
	}
	conn, err := client.Connect(address, "fixture", "fixture-only", "")
	if err != nil {
		t.Fatal(err)
	}
	if err := conn.Ping(); err != nil {
		t.Fatal(err)
	}
	_ = conn.Close()
}

func TestUnsupportedBinlogCommandsKeepConnectionUsable(t *testing.T) {
	var raw net.Conn
	db, stop := startTestServer(t, t.TempDir(), func(cfg *driver.Config) error {
		cfg.DialFunc = func(ctx context.Context, network, address string) (net.Conn, error) {
			conn, err := (&net.Dialer{}).DialContext(ctx, network, address)
			raw = conn
			return conn, err
		}
		return nil
	})
	defer stop()
	ctx := context.Background()
	conn, err := db.Conn(ctx)
	if err != nil {
		t.Fatal(err)
	}
	defer conn.Close()
	if err := raw.SetDeadline(time.Now().Add(5 * time.Second)); err != nil {
		t.Fatal(err)
	}
	for _, cmd := range []byte{mysql.COM_REGISTER_SLAVE, mysql.COM_BINLOG_DUMP, mysql.COM_BINLOG_DUMP_GTID} {
		if err := writeAuthPacket(raw, 0, []byte{cmd}); err != nil {
			t.Fatal(err)
		}
		reply, err := readAuthPacket(raw)
		if err != nil {
			t.Fatal(err)
		}
		if len(reply) < 9 || reply[0] != mysql.ERR_HEADER || binary.LittleEndian.Uint16(reply[1:3]) != 1235 || string(reply[3:9]) != "#0A000" || string(reply[9:]) != "protocol operation is not implemented" {
			t.Fatalf("command %#x: unexpected response %q", cmd, reply)
		}
	}
	var result int
	if err := conn.QueryRowContext(ctx, "SELECT 1").Scan(&result); err != nil || result != 1 {
		t.Fatalf("query after unsupported commands: result=%d err=%v", result, err)
	}
}

func TestMySQLClientTransactionsVectorsAndRestart(t *testing.T) {
	path := t.TempDir()
	db, stop := startTestServer(t, path)
	if err := db.Ping(); err != nil {
		t.Fatal(err)
	}
	execSQL(t, db, "CREATE TABLE items (id BIGINT PRIMARY KEY, tenant INT NOT NULL, note TEXT, embedding VECF32(2))")
	statement, err := db.Prepare("INSERT INTO items VALUES (?, ?, ?, ?)")
	if err != nil {
		t.Fatal(err)
	}
	for _, row := range [][]any{{int64(math.MinInt64), 1, nil, "[0,0]"}, {int64(math.MaxInt64), 1, "far", "[3,4]"}, {int64(3), 2, "other", "[0,0]"}} {
		if _, err := statement.Exec(row...); err != nil {
			t.Fatal(err)
		}
	}
	_ = statement.Close()
	var id int64
	var distance float64
	var note sql.NullString
	// Prepared SELECT exercises binary integer, float and NULL encoding.
	err = db.QueryRow("SELECT id, l2_distance(embedding, ?) AS distance, note FROM items WHERE tenant = ? ORDER BY distance LIMIT 1", "[0,0]", 1).Scan(&id, &distance, &note)
	if err != nil || id != math.MinInt64 || distance != 0 || note.Valid {
		t.Fatalf("binary result: %d %g %+v %v", id, distance, note, err)
	}
	rows, err := db.Query("SELECT tenant, embedding FROM items WHERE id = 0")
	if err != nil {
		t.Fatal(err)
	}
	columns, err := rows.ColumnTypes()
	if err != nil || len(columns) != 2 || columns[0].DatabaseTypeName() != "INT" {
		t.Fatalf("empty schema: %+v %v", columns, err)
	}
	if rows.Next() || rows.Err() != nil {
		t.Fatal("expected empty result")
	}
	_ = rows.Close()

	tx, err := db.Begin()
	if err != nil {
		t.Fatal(err)
	}
	execSQL(t, tx, "UPDATE items SET note = 'temporary', embedding = '[6,8]' WHERE id = 9223372036854775807")
	if err := db.QueryRow("SELECT note FROM items WHERE id = 9223372036854775807").Scan(&note); err != nil || note.String != "far" {
		t.Fatalf("dirty read: %+v %v", note, err)
	}
	_, err = db.Exec("INSERT INTO items VALUES (4,1,NULL,'[0,0]')")
	var sqlError *driver.MySQLError
	if !errors.As(err, &sqlError) || sqlError.Number != 1205 {
		t.Fatalf("writer contention: %v", err)
	}
	if err := tx.Rollback(); err != nil {
		t.Fatal(err)
	}
	tx, err = db.Begin()
	if err != nil {
		t.Fatal(err)
	}
	execSQL(t, tx, "DELETE FROM items WHERE id = 3")
	if err := tx.Commit(); err != nil {
		t.Fatal(err)
	}
	rows, err = db.Query("SELECT DISTINCT tenant FROM items ORDER BY tenant")
	if err != nil {
		t.Fatal(err)
	}
	var tenant int
	if !rows.Next() {
		t.Fatalf("missing DISTINCT result: %v", rows.Err())
	}
	if err := rows.Scan(&tenant); err != nil || tenant != 1 {
		t.Fatalf("DISTINCT result: %d %v", tenant, err)
	}
	if rows.Next() || rows.Err() != nil {
		t.Fatalf("duplicate DISTINCT result: %v", rows.Err())
	}
	_ = rows.Close()
	_, err = db.Exec("SELECT DISTINCT embedding FROM items")
	if !errors.As(err, &sqlError) || string(sqlError.SQLState[:]) != "0A000" {
		t.Fatalf("unsupported SQL: %v", err)
	}
	stop()
	db, stop = startTestServer(t, path)
	defer stop()
	if err := db.QueryRow("SELECT id, l2_distance(embedding, '[0,0]') FROM items ORDER BY id DESC LIMIT 1").Scan(&id, &distance); err != nil || id != math.MaxInt64 || distance != 5 {
		t.Fatalf("restart result: %d %g %v", id, distance, err)
	}
}

func TestGoDriverUTF8MB4CharsetInitialization(t *testing.T) {
	db, stop := startTestServer(t, t.TempDir(), driver.Charset("utf8mb4", ""))
	defer stop()
	if err := db.Ping(); err != nil {
		t.Fatal(err)
	}
	var client, connection, results, collation string
	if err := db.QueryRow("SELECT @@character_set_client, @@character_set_connection, @@character_set_results, @@collation_connection").Scan(&client, &connection, &results, &collation); err != nil {
		t.Fatal(err)
	}
	if client != "utf8mb4" || connection != "utf8mb4" || results != "utf8mb4" || collation != "utf8mb4_bin" {
		t.Fatalf("charset variables: %q %q %q %q", client, connection, results, collation)
	}
	execSQL(t, db, "SET character_set_results = NULL")
	var resultCharset sql.NullString
	if err := db.QueryRow("SELECT @@character_set_results").Scan(&resultCharset); err != nil || !resultCharset.Valid || resultCharset.String != "" {
		t.Fatalf("NULL result charset: %+v %v", resultCharset, err)
	}
	execSQL(t, db, "SET character_set_results = DEFAULT")
	if err := db.QueryRow("SELECT @@character_set_results").Scan(&results); err != nil || results != "utf8mb4" {
		t.Fatalf("restored result charset: %q %v", results, err)
	}
	execSQL(t, db, "CREATE TABLE unicode_roundtrip(id INT PRIMARY KEY, value TEXT)")
	want := "客户🚀"
	execSQL(t, db, "INSERT INTO unicode_roundtrip VALUES (?,?)", 1, want)
	var got string
	if err := db.QueryRow("SELECT value FROM unicode_roundtrip WHERE id=?", 1).Scan(&got); err != nil || got != want {
		t.Fatalf("Unicode roundtrip: got %q, want %q, error %v", got, want, err)
	}
}

func TestAuthenticationAndIdleShutdown(t *testing.T) {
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
	defer cancel()
	for _, tc := range []struct {
		name, user, password, database string
		code                           uint16
	}{
		{"wrong password, existing database", "fixture", "incorrect-fixture", "default", 1045},
		{"wrong password, missing database", "fixture", "incorrect-fixture", "missing", 1045},
		{"unknown user", "missing-fixture", "fixture-only", "default", 20101},
		{"correct password, missing database", "fixture", "fixture-only", "missing", 1049},
		{"correct password, existing database", "fixture", "fixture-only", "default", 0},
	} {
		t.Run(tc.name, func(t *testing.T) {
			config := driver.NewConfig()
			config.User, config.Passwd = tc.user, tc.password
			config.Net, config.Addr, config.DBName = "tcp", listener.Addr().String(), tc.database
			config.Timeout, config.ReadTimeout, config.WriteTimeout = time.Second, 2*time.Second, 2*time.Second
			db, err := sql.Open("mysql", config.FormatDSN())
			if err != nil {
				t.Fatal(err)
			}
			defer db.Close()
			err = db.Ping()
			if tc.code != 0 {
				var sqlError *driver.MySQLError
				if !errors.As(err, &sqlError) || sqlError.Number != tc.code {
					t.Fatalf("authentication: got %v, want MySQL error %d", err, tc.code)
				}
				return
			}
			if err != nil {
				t.Fatal(err)
			}
			var selected string
			if err := db.QueryRow("SELECT DATABASE()").Scan(&selected); err != nil || selected != tc.database {
				t.Fatalf("selected database: got %q, error %v", selected, err)
			}
		})
	}
	// Exercise COM_INIT_DB after authentication as well as the initial database.
	wire, err := client.Connect(listener.Addr().String(), "fixture", "fixture-only", "default")
	if err != nil {
		t.Fatal(err)
	}
	if err := wire.UseDB("missing"); err == nil {
		t.Error("COM_INIT_DB accepted an unknown database")
	} else {
		var sqlError *mysql.MyError
		if !errors.As(err, &sqlError) || sqlError.Code != 1049 {
			t.Errorf("COM_INIT_DB: got %v, want MySQL error 1049", err)
		}
	}
	if err := wire.UseDB("default"); err != nil {
		t.Errorf("COM_INIT_DB after error: %v", err)
	}
	_ = wire.Close()
	idle, err := net.DialTimeout("tcp", listener.Addr().String(), time.Second)
	if err != nil {
		t.Fatal(err)
	}
	defer idle.Close()
	cancel()
	select {
	case err := <-done:
		if err != nil {
			t.Fatal(err)
		}
	case <-time.After(2 * time.Second):
		t.Fatal("shutdown waited for idle handshake timeout")
	}
}

func TestPreparedStringsRemainData(t *testing.T) {
	db, stop := startTestServer(t, t.TempDir())
	defer stop()
	execSQL(t, db, "CREATE TABLE t (id BIGINT PRIMARY KEY, note TEXT)")
	want := "quote' slash\\ ; DROP TABLE t; --"
	execSQL(t, db, "INSERT INTO t VALUES (?,?)", 1, want)
	var got string
	if err := db.QueryRow("SELECT note FROM t WHERE id=?", 1).Scan(&got); err != nil || got != want {
		t.Fatalf("parameter roundtrip: %q %v", got, err)
	}
}

func TestGoDriverLargeMetadataBatchAndSavepoints(t *testing.T) {
	db, stop := startTestServer(t, t.TempDir(), func(config *driver.Config) error {
		config.InterpolateParams = true
		return nil
	})
	defer stop()
	execSQL(t, db, "CREATE TABLE metadata(id INT PRIMARY KEY, payload TEXT)")

	single := strings.Repeat(`{"name":"value"}`, 12000)
	if len(single) <= 128*1024 {
		t.Fatal("single metadata row does not exercise the former wire budget")
	}
	execSQL(t, db, "INSERT INTO metadata VALUES(1,'"+single+"')")

	const batchRows = 80
	payload := strings.Repeat(`{"name":"value"}`, 2500)
	var batch strings.Builder
	batch.WriteString("INSERT INTO metadata VALUES")
	for index := 0; index < batchRows; index++ {
		if index > 0 {
			batch.WriteByte(',')
		}
		fmt.Fprintf(&batch, "(%d,'%s')", index+2, payload)
	}
	if batch.Len() <= 3*1024*1024 || batch.Len() >= 4*1024*1024 {
		t.Fatalf("unexpected metadata batch size: %d", batch.Len())
	}
	execSQL(t, db, batch.String())

	tx, err := db.Begin()
	if err != nil {
		t.Fatal(err)
	}
	execSQL(t, tx, "SAVEPOINT sp_batch")
	execSQL(t, tx, "INSERT INTO metadata VALUES(82,'committed')")
	execSQL(t, tx, "RELEASE SAVEPOINT sp_batch")
	if err := tx.Commit(); err != nil {
		t.Fatal(err)
	}
	for id := batchRows + 3; id <= batchRows+23; id++ {
		execSQL(t, db, "INSERT INTO metadata VALUES(?,?)", id, payload)
	}
	var count, length int
	if err := db.QueryRow("SELECT COUNT(*),LENGTH(payload) FROM metadata WHERE id=1 GROUP BY LENGTH(payload)").Scan(&count, &length); err != nil || count != 1 || length != len(single) {
		t.Fatalf("large metadata readback count=%d length=%d err=%v", count, length, err)
	}
	if err := db.QueryRow("SELECT COUNT(*) FROM metadata").Scan(&count); err != nil || count != batchRows+23 {
		t.Fatalf("metadata batch count=%d err=%v", count, err)
	}
	rows, err := db.Query("SELECT payload FROM metadata ORDER BY id")
	if err != nil {
		t.Fatal(err)
	}
	defer rows.Close()
	resultRows, resultBytes := 0, 0
	for rows.Next() {
		var value string
		if err := rows.Scan(&value); err != nil {
			t.Fatal(err)
		}
		resultRows++
		resultBytes += len(value)
	}
	if err := rows.Err(); err != nil {
		t.Fatal(err)
	}
	if resultRows != batchRows+23 || resultBytes <= 4*1024*1024 {
		t.Fatalf("production-sized result rows=%d bytes=%d", resultRows, resultBytes)
	}
}

func TestVector64TextBinaryPrecisionAndOutputBudget(t *testing.T) {
	db, stop := startTestServer(t, t.TempDir())
	defer stop()
	execSQL(t, db, "CREATE TABLE t(id INT PRIMARY KEY, small VECF32(2), wide VECF64(2))")
	execSQL(t, db, "INSERT INTO t VALUES(?,?,?)", 1, "[16777217,0]", "[16777217,0]")
	execSQL(t, db, "INSERT INTO t VALUES(2,NULL,NULL)")
	for _, binaryRows := range []bool{false, true} {
		query := "SELECT small,wide,l2_distance(wide,'[16777216,0]'),l2_distance_sq(small,wide),vector_dims(wide) FROM t WHERE id=1"
		var args []any
		if binaryRows {
			query = "SELECT small,wide,l2_distance(wide,?),l2_distance_sq(small,wide),vector_dims(wide) FROM t WHERE id=?"
			args = []any{"[16777216,0]", 1}
		}
		var small, wide string
		var distance, squared float64
		var dims int64
		err := db.QueryRow(query, args...).Scan(&small, &wide, &distance, &squared, &dims)
		if err != nil || small != "[16777216, 0]" || wide != "[16777217, 0]" || distance != 1 || squared != 1 || dims != 2 {
			t.Fatalf("binary=%v: %q %q %g %g %d %v", binaryRows, small, wide, distance, squared, dims, err)
		}
	}
	var vector string
	if err := db.QueryRow("SELECT CAST(? AS VECF64(2))", "[1.0000000000000002,1e-9]").Scan(&vector); err != nil || vector != "[1.0000000000000002, 0.000000001]" {
		t.Fatalf("f64 CAST display: %q %v", vector, err)
	}
	if err := db.QueryRow("SELECT CAST(? AS VECF32(2))", "[0.8166459,1e-9]").Scan(&vector); err != nil || vector != "[0.8166459, 0.000000001]" {
		t.Fatalf("f32 CAST display: %q %v", vector, err)
	}
	var nullVector sql.NullString
	var nullDims sql.NullInt64
	var nullDistance sql.NullFloat64
	if err := db.QueryRow("SELECT wide,vector_dims(wide),l2_distance(wide,?) FROM t WHERE id=?", "[0,0]", 2).Scan(&nullVector, &nullDims, &nullDistance); err != nil || nullVector.Valid || nullDims.Valid || nullDistance.Valid {
		t.Fatalf("binary NULL: %+v %+v %+v %v", nullVector, nullDims, nullDistance, err)
	}
	// Fixed notation expands exponent-form JSON beyond 8 MiB across rows;
	// per ADR 0183 multi-row wire results are no longer capped at 8 MiB total.
	execSQL(t, db, "CREATE TABLE large(v VECF64(4096))")
	long := "[" + strings.Repeat("1e-300,", 4095) + "1e-300]"
	for i := 0; i < 8; i++ {
		execSQL(t, db, "INSERT INTO large VALUES(?)", long)
	}
	rows, err := db.Query("SELECT v FROM large")
	if err != nil {
		t.Fatalf("expanded multi-row wire result: %v", err)
	}
	defer rows.Close()
	var count int
	var totalBytes int
	for rows.Next() {
		if err := rows.Scan(&vector); err != nil {
			t.Fatalf("scan expanded row %d: %v", count, err)
		}
		if len(vector) < 1_000_000 {
			t.Fatalf("expected fixed-notation expanded row, got %d bytes", len(vector))
		}
		totalBytes += len(vector)
		count++
	}
	if err := rows.Err(); err != nil {
		t.Fatalf("rows err: %v", err)
	}
	if count != 8 || totalBytes <= 8*1024*1024 {
		t.Fatalf("expected 8 rows > 8 MiB total, got count=%d bytes=%d", count, totalBytes)
	}
}

func TestGeneratedKeysPreparedVectorsAndSessionIsolation(t *testing.T) {
	db, stop := startTestServer(t, t.TempDir())
	defer stop()
	execSQL(t, db, "CREATE TABLE generated(id BIGINT PRIMARY KEY AUTO_INCREMENT,v VECF64(2)) AUTO_INCREMENT=10")
	ctx := context.Background()
	a, err := db.Conn(ctx)
	if err != nil {
		t.Fatal(err)
	}
	defer a.Close()
	b, err := db.Conn(ctx)
	if err != nil {
		t.Fatal(err)
	}
	defer b.Close()
	assertID := func(res sql.Result, err error, want int64) {
		t.Helper()
		if err != nil {
			t.Fatal(err)
		}
		got, err := res.LastInsertId()
		if err != nil || got != want {
			t.Fatalf("generated key %d, want %d: %v", got, want, err)
		}
	}
	res, err := a.ExecContext(ctx, "INSERT INTO generated(v) VALUES(?)", "[16777217,0]")
	assertID(res, err, 10)
	res, err = a.ExecContext(ctx, "INSERT INTO generated(v) VALUES('[16777217,0]'),('[16777220,4]')")
	assertID(res, err, 12) // MO returns the last generated ID, unlike MySQL's first.
	var id int64
	if err := b.QueryRowContext(ctx, "SELECT last_insert_id()").Scan(&id); err != nil || id != 0 {
		t.Fatalf("session isolation %d %v", id, err)
	}
	var distance float64
	if err := a.QueryRowContext(ctx, "SELECT id,l2_distance(v,?) FROM generated WHERE id=last_insert_id()", "[16777217,0]").Scan(&id, &distance); err != nil || id != 12 || distance != 5 {
		t.Fatalf("prepared generated vector: %d %g %v", id, distance, err)
	}
	tx, err := a.BeginTx(ctx, nil)
	if err != nil {
		t.Fatal(err)
	}
	res, err = tx.ExecContext(ctx, "INSERT INTO generated VALUES()")
	assertID(res, err, 13)
	if err := tx.Rollback(); err != nil {
		t.Fatal(err)
	}
	if err := a.QueryRowContext(ctx, "SELECT last_insert_id()").Scan(&id); err != nil || id != 13 {
		t.Fatalf("rollback session state %d %v", id, err)
	}
	res, err = a.ExecContext(ctx, "INSERT INTO generated VALUES()")
	assertID(res, err, 14)
	res, err = a.ExecContext(ctx, "INSERT INTO generated(id) VALUES(100)")
	assertID(res, err, 0)
	if _, err := a.ExecContext(ctx, "INSERT INTO generated(id) VALUES(NULL),(10)"); err == nil {
		t.Fatal("duplicate batch accepted")
	}
	res, err = a.ExecContext(ctx, "INSERT INTO generated VALUES()")
	assertID(res, err, 102)
}

func TestQueryCancellationObservesClientDisconnect(t *testing.T) {
	engine, err := kernel.Open(t.TempDir())
	if err != nil {
		t.Fatal(err)
	}
	defer engine.Close()
	session, err := engine.NewSession()
	if err != nil {
		t.Fatal(err)
	}
	defer session.Close()
	listener, err := net.Listen("tcp", "127.0.0.1:0")
	if err != nil {
		t.Fatal(err)
	}
	defer listener.Close()
	accepted := make(chan net.Conn, 1)
	go func() {
		conn, acceptErr := listener.Accept()
		if acceptErr == nil {
			accepted <- conn
		}
	}()
	client, err := net.Dial("tcp", listener.Addr().String())
	if err != nil {
		t.Fatal(err)
	}
	server := <-accepted
	defer server.Close()
	h := handler{
		ctx:     context.Background(),
		session: session,
		bounded: &boundedConn{Conn: server},
	}
	done := make(chan error, 1)
	go func() {
		_, executeErr := h.query("SELECT COUNT(*) FROM generate_series(1,1000000000) g", nil, false)
		done <- executeErr
	}()
	time.Sleep(250 * time.Millisecond)
	select {
	case executeErr := <-done:
		t.Fatalf("long query exited before client disconnect: %v", executeErr)
	default:
	}
	if err := client.Close(); err != nil {
		t.Fatal(err)
	}
	select {
	case executeErr := <-done:
		if executeErr == nil {
			t.Fatal("disconnected long query completed successfully")
		}
	case <-time.After(3 * time.Second):
		_ = session.Cancel()
		<-done
		t.Fatal("client disconnect did not cancel native execution")
	}
}

func TestSessionIdleTimeoutClosesOnlyIdleConnection(t *testing.T) {
	var raw net.Conn
	db, stop := startTestServer(t, t.TempDir(), func(cfg *driver.Config) error {
		cfg.DialFunc = func(ctx context.Context, network, address string) (net.Conn, error) {
			conn, err := (&net.Dialer{}).DialContext(ctx, network, address)
			if raw == nil {
				raw = conn
			}
			return conn, err
		}
		return nil
	})
	defer stop()
	ctx := context.Background()
	idle, err := db.Conn(ctx)
	if err != nil {
		t.Fatal(err)
	}
	defer idle.Close()
	peer, err := db.Conn(ctx)
	if err != nil {
		t.Fatal(err)
	}
	defer peer.Close()
	for _, sql := range []string{"CREATE TABLE idle_txn (id INT)", "BEGIN", "INSERT INTO idle_txn VALUES (1)", "SET SESSION wait_timeout = 1"} {
		if _, err := idle.ExecContext(ctx, sql); err != nil {
			t.Fatalf("%s: %v", sql, err)
		}
	}
	if raw == nil {
		t.Fatal("expected the idle connection to use the test dialer")
	}
	if err := raw.SetReadDeadline(time.Now().Add(4 * time.Second)); err != nil {
		t.Fatal(err)
	}
	if _, err := raw.Read(make([]byte, 1)); !errors.Is(err, io.EOF) {
		t.Fatalf("idle socket: want EOF, got %v", err)
	}
	var total, timeout int
	if err := peer.QueryRowContext(ctx, "SELECT COUNT(*) FROM idle_txn").Scan(&total); err != nil || total != 0 {
		t.Fatalf("peer: rows=%d err=%v", total, err)
	}
	if err := peer.QueryRowContext(ctx, "SELECT @@wait_timeout").Scan(&timeout); err != nil || timeout != 86400 {
		t.Fatalf("peer: timeout=%d err=%v", timeout, err)
	}
	if _, err := peer.ExecContext(ctx, "INSERT INTO idle_txn VALUES (2)"); err != nil {
		t.Fatalf("expired transaction retained its writer: %v", err)
	}
}

func TestCommandSeparatesIdleWaitFromPacketTransfer(t *testing.T) {
	server, peer := net.Pipe()
	defer server.Close()
	defer peer.Close()
	bounded := &boundedConn{Conn: server}
	bounded.beginCommand()
	bounded.waitingForCommand = true
	if err := server.SetReadDeadline(time.Now().Add(100 * time.Millisecond)); err != nil {
		t.Fatal(err)
	}
	written := make(chan error, 1)
	go func() {
		if _, err := peer.Write([]byte{1}); err != nil {
			written <- err
			return
		}
		time.Sleep(150 * time.Millisecond)
		_, err := peer.Write([]byte{0, 0, 0, mysql.COM_PING})
		written <- err
	}()
	var packet [5]byte
	if _, err := io.ReadFull(bounded, packet[:]); err != nil {
		t.Fatal(err)
	}
	if err := <-written; err != nil || packet != [5]byte{1, 0, 0, 0, mysql.COM_PING} {
		t.Fatalf("packet=%v err=%v", packet, err)
	}
}

func TestSlowWriteDisconnectCancelsWithoutResidual1205(t *testing.T) {
	engine, err := kernel.Open(t.TempDir())
	if err != nil {
		t.Fatal(err)
	}
	defer engine.Close()
	sessionA, err := engine.NewSession()
	if err != nil {
		t.Fatal(err)
	}
	defer sessionA.Close()
	if _, err := sessionA.Execute(context.Background(), "CREATE TABLE dst(id INT PRIMARY KEY, v INT)"); err != nil {
		t.Fatal(err)
	}
	if _, err := sessionA.Execute(context.Background(), "CREATE TABLE src(id INT PRIMARY KEY)"); err != nil {
		t.Fatal(err)
	}
	if _, err := sessionA.Execute(context.Background(), "INSERT INTO src SELECT * FROM generate_series(1, 3000)"); err != nil {
		t.Fatal(err)
	}

	listener, err := net.Listen("tcp", "127.0.0.1:0")
	if err != nil {
		t.Fatal(err)
	}
	defer listener.Close()
	accepted := make(chan net.Conn, 1)
	go func() {
		conn, acceptErr := listener.Accept()
		if acceptErr == nil {
			accepted <- conn
		}
	}()
	client, err := net.Dial("tcp", listener.Addr().String())
	if err != nil {
		t.Fatal(err)
	}
	server := <-accepted
	defer server.Close()
	h := handler{
		ctx:     context.Background(),
		session: sessionA,
		bounded: &boundedConn{Conn: server},
	}
	done := make(chan error, 1)
	go func() {
		_, executeErr := h.query("INSERT INTO dst SELECT a.id * 10000 + b.id, a.id FROM src a CROSS JOIN src b", nil, false)
		done <- executeErr
	}()
	time.Sleep(150 * time.Millisecond)
	_ = client.Close()
	select {
	case executeErr := <-done:
		if executeErr == nil {
			t.Fatal("disconnected slow write completed unexpectedly")
		}
	case <-time.After(3 * time.Second):
		_ = sessionA.Cancel()
		<-done
		t.Fatal("client disconnect did not cancel slow write")
	}

	sessionB, err := engine.NewSession()
	if err != nil {
		t.Fatal(err)
	}
	defer sessionB.Close()
	if _, err := sessionB.Execute(context.Background(), "SET lock_wait_timeout = 1"); err != nil {
		t.Fatal(err)
	}
	if _, err := sessionB.Execute(context.Background(), "INSERT INTO dst VALUES (1, 42)"); err != nil {
		t.Fatalf("concurrent write hit error after disconnected slow write: %v", err)
	}
}
