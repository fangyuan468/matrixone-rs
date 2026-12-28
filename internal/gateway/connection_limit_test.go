package gateway

import (
	"context"
	"database/sql"
	"testing"
	"time"
)

func TestNineLiveMySQLSessions(t *testing.T) {
	db, stop := startTestServer(t, t.TempDir())
	defer stop()
	db.SetMaxOpenConns(10)
	var connections []*sql.Conn
	defer func() {
		for _, conn := range connections {
			_ = conn.Close()
		}
	}()
	for i := 0; i < 9; i++ {
		ctx, cancel := context.WithTimeout(context.Background(), 3*time.Second)
		conn, err := db.Conn(ctx)
		cancel()
		if err != nil {
			t.Fatalf("open session %d: %v", i+1, err)
		}
		connections = append(connections, conn)
		var value int
		if err := conn.QueryRowContext(context.Background(), "SELECT 1").Scan(&value); err != nil || value != 1 {
			t.Fatalf("session %d: value=%d error=%v", i+1, value, err)
		}
	}
}

func TestConfiguredConnectionLimitReleasesSlots(t *testing.T) {
	db, stop := startTestServerWithLimit(t, t.TempDir(), 2)
	defer stop()
	db.SetMaxOpenConns(3)
	db.SetMaxIdleConns(0)
	first, err := db.Conn(context.Background())
	if err != nil {
		t.Fatal(err)
	}
	second, err := db.Conn(context.Background())
	if err != nil {
		t.Fatal(err)
	}
	defer second.Close()
	if unexpected, err := db.Conn(context.Background()); err == nil {
		unexpected.Close()
		t.Fatal("third connection exceeded configured limit")
	}
	if err := first.Close(); err != nil {
		t.Fatal(err)
	}
	deadline := time.Now().Add(2 * time.Second)
	for {
		replacement, err := db.Conn(context.Background())
		if err == nil {
			defer replacement.Close()
			break
		}
		if time.Now().After(deadline) {
			t.Fatalf("closed connection did not release its slot: %v", err)
		}
		time.Sleep(10 * time.Millisecond)
	}
}

func TestMoreThan64ConnectionsAllowedUpToMax(t *testing.T) {
	db, stop := startTestServerWithLimit(t, t.TempDir(), 80)
	defer stop()
	db.SetMaxOpenConns(80)
	var connections []*sql.Conn
	defer func() {
		for _, conn := range connections {
			_ = conn.Close()
		}
	}()
	for i := 0; i < 70; i++ {
		ctx, cancel := context.WithTimeout(context.Background(), 5*time.Second)
		conn, err := db.Conn(ctx)
		cancel()
		if err != nil {
			t.Fatalf("open session %d: %v", i+1, err)
		}
		connections = append(connections, conn)
	}
	var value int
	if err := connections[69].QueryRowContext(context.Background(), "SELECT 1").Scan(&value); err != nil || value != 1 {
		t.Fatalf("session 70 query: value=%d err=%v", value, err)
	}
}
