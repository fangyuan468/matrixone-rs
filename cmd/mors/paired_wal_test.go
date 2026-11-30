package main

import (
	"fmt"
	"os"
	"os/exec"
	"path/filepath"
	"regexp"
	"strings"
	"sync"
	"testing"
	"time"

	"github.com/go-mysql-org/go-mysql/client"
)

// Run with MORS_WIRE_PAIRED_GATE=1 after building bin/mors. This exercises the
// actual service executable; ordinary make check does not require a pair to
// form under the host scheduler.
func TestPairedWALServiceWireRecovery(t *testing.T) {
	if os.Getenv("MORS_WIRE_PAIRED_GATE") != "1" {
		t.Skip("set MORS_WIRE_PAIRED_GATE=1 to run the service pairing gate")
	}
	binary, err := filepath.Abs("../../bin/mors")
	if err != nil {
		t.Fatal(err)
	}
	for _, enabled := range []bool{false, true} {
		t.Run(fmt.Sprintf("enabled=%t", enabled), func(t *testing.T) {
			root := t.TempDir()
			data := filepath.Join(root, "data")
			ready := regexp.MustCompile(`listening on (127\.0\.0\.1:[0-9]+)`)
			start := func() (*exec.Cmd, string, string) {
				t.Helper()
				logDir := root
				if evidence := os.Getenv("MORS_WIRE_EVIDENCE"); evidence != "" {
					logDir = evidence
				}
				log, err := os.CreateTemp(logDir, "paired-wire-*.log")
				if err != nil {
					t.Fatal(err)
				}
				cmd := exec.Command(binary, "serve", "--data", data, "--listen", "127.0.0.1:0", "--user", "fixture", "--transaction-isolation", "READ-COMMITTED")
				cmd.Env = []string{"MORS_PASSWORD=synthetic-wire-test", "MORS_BATCH_TELEMETRY=1"}
				if enabled {
					cmd.Env = append(cmd.Env, "MORS_PAIRED_WAL=1")
				}
				cmd.Stdout, cmd.Stderr = log, log
				if err := cmd.Start(); err != nil {
					t.Fatal(err)
				}
				_ = log.Close()
				t.Cleanup(func() { _ = cmd.Process.Kill(); _ = cmd.Wait() })
				deadline := time.Now().Add(30 * time.Second)
				for time.Now().Before(deadline) {
					contents, _ := os.ReadFile(log.Name())
					if match := ready.FindSubmatch(contents); match != nil {
						return cmd, string(match[1]), log.Name()
					}
					time.Sleep(20 * time.Millisecond)
				}
				contents, _ := os.ReadFile(log.Name())
				t.Fatalf("server readiness timeout: %s", contents)
				return nil, "", ""
			}
			connect := func(address string) *client.Conn {
				t.Helper()
				conn, err := client.Connect(address, "fixture", "synthetic-wire-test", "default")
				if err != nil {
					t.Fatal(err)
				}
				return conn
			}
			cmd, address, logPath := start()
			connections := []*client.Conn{connect(address), connect(address), connect(address), connect(address)}
			for _, sql := range []string{"CREATE TABLE wire_pair(id INT PRIMARY KEY, v INT)", "INSERT INTO wire_pair VALUES(1,0),(2,0),(3,0),(4,0)"} {
				if _, err := connections[0].Execute(sql); err != nil {
					t.Fatalf("%s: %v", sql, err)
				}
			}
			paired := false
			rounds := 0
			for rounds < 500 {
				var wg sync.WaitGroup
				gate := make(chan struct{})
				errs := make(chan error, len(connections))
				for i, conn := range connections {
					wg.Add(1)
					go func(id int, conn *client.Conn) {
						defer wg.Done()
						<-gate
						_, err := conn.Execute(fmt.Sprintf("UPDATE wire_pair SET v=v+1 WHERE id=%d", id))
						errs <- err
					}(i+1, conn)
				}
				close(gate)
				wg.Wait()
				close(errs)
				for err := range errs {
					if err != nil {
						t.Fatal(err)
					}
				}
				rounds++
				contents, err := os.ReadFile(logPath)
				if err != nil {
					t.Fatal(err)
				}
				paired = strings.Contains(string(contents), "paired_wal durable_native_commits=2 successful_flushes=1 group_size=2")
				if paired || (!enabled && rounds == 20) {
					break
				}
			}
			if paired != enabled {
				t.Fatalf("paired=%t, enabled=%t after %d rounds; log=%s", paired, enabled, rounds, logPath)
			}
			for _, conn := range connections {
				_ = conn.Close()
			}
			if err := cmd.Process.Kill(); err != nil {
				t.Fatal(err)
			}
			_ = cmd.Wait()
			t.Logf("successful rounds=%d paired=%t log=%s", rounds, paired, logPath)
			_, address, _ = start()
			check := connect(address)
			defer check.Close()
			for id := 1; id <= 4; id++ {
				result, err := check.Execute(fmt.Sprintf("SELECT v FROM wire_pair WHERE id=%d", id))
				if err != nil || result.RowNumber() != 1 {
					t.Fatalf("row %d: %v", id, err)
				}
				got, err := result.GetInt(0, 0)
				if err != nil || got != int64(rounds) {
					t.Fatalf("row %d: got %d, want %d: %v", id, got, rounds, err)
				}
			}
		})
	}
}
