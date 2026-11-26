package kernel

import (
	"bufio"
	"context"
	"fmt"
	"os"
	"os/exec"
	"path/filepath"
	"testing"
	"time"
)

func TestSQLCrashWorker(t *testing.T) {
	stage := os.Getenv("MORS_TEST_CRASH_STAGE")
	if stage == "" {
		return
	}
	engine, err := Open(os.Getenv("MORS_TEST_CRASH_PATH"))
	if err != nil {
		t.Fatal(err)
	}
	session, err := engine.NewSession()
	if err != nil {
		t.Fatal(err)
	}
	execute := func(query string) {
		if _, err := session.Execute(context.Background(), query); err != nil {
			t.Fatal(err)
		}
	}
	execute("CREATE TABLE accounts (id BIGINT PRIMARY KEY, balance BIGINT, embedding VECF32(2), precise VECF64(2))")
	execute("INSERT INTO accounts VALUES (1,100,'[0,0]','[16777217,0]'),(2,100,'[3,4]','[16777217,0]')")
	execute("CREATE TABLE events(v INT)")
	execute("INSERT INTO events VALUES(1),(1)")
	execute("CREATE DATABASE disposable")
	execute("CREATE TABLE disposable.t(v INT)")
	execute("INSERT INTO disposable.t VALUES(3),(3)")
	execute("CREATE TABLE generated(id INT PRIMARY KEY AUTO_INCREMENT)")
	execute("INSERT INTO generated VALUES()")
	execute("CREATE TABLE labels(id INT PRIMARY KEY, name VARCHAR(3))")
	execute("INSERT INTO labels VALUES(1,'中🙂文'),(2,NULL)")
	execute("CREATE TABLE slices(id INT PRIMARY KEY, v VECF32(2))")
	execute("INSERT INTO slices VALUES(1,'[1,2]')")
	execute("CREATE TABLE floats(id INT PRIMARY KEY, x FLOAT)")
	execute("INSERT INTO floats VALUES(1,0.1)")
	execute("CREATE TABLE dates(id DATE PRIMARY KEY, d DATE)")
	execute("INSERT INTO dates VALUES('2024-02-29','2020-01-01')")
	execute("CREATE TABLE durations(id TIME(3) PRIMARY KEY, t TIME(3) UNIQUE)")
	execute("INSERT INTO durations VALUES('-12:00:00.125','26:00:00.500')")
	execute("CREATE TABLE flags(id INT PRIMARY KEY, b BOOL)")
	execute("INSERT INTO flags VALUES(1,false)")
	execute("CREATE TABLE indexed(id INT PRIMARY KEY, v INT UNIQUE, KEY(v))")
	execute("INSERT INTO indexed VALUES(1,10)")
	execute("CREATE TEMPORARY TABLE ephemeral(id BIGINT PRIMARY KEY AUTO_INCREMENT,s VARBINARY(8))")
	execute("INSERT INTO ephemeral(s) VALUES(X'00ff')")
	execute("BEGIN")
	execute("UPDATE ephemeral SET s=X'0100'")
	execute("UPDATE indexed SET v=20 WHERE id=1")
	execute("UPDATE flags SET b=true WHERE id=1")
	execute("UPDATE dates SET d='2021-12-31' WHERE id='2024-02-29'")
	execute("UPDATE durations SET t='-01:00:00.250' WHERE id='-12:00:00.125'")
	execute("UPDATE floats SET x=1.5 WHERE id=1")
	execute("UPDATE slices SET v=subvector(v,3) WHERE id=1")
	execute("UPDATE labels SET name='已更新' WHERE id=1")
	execute("INSERT INTO generated VALUES()")
	execute("INSERT INTO events VALUES(2),(2)")
	execute("UPDATE accounts SET balance = 90, embedding = '[6,8]', precise = '[16777220,4]' WHERE id = 1")
	if stage != "partial" {
		execute("UPDATE accounts SET balance = 110 WHERE id = 2")
	}
	if stage == "committed" {
		execute("COMMIT")
		execute("DROP DATABASE disposable")
	}
	fmt.Println("MORS_CRASH_READY")
	select {} // parent kills the actual SQL/native process, not a component-only fixture
}

func TestSQLProcessCrashRecovery(t *testing.T) {
	executable, err := os.Executable()
	if err != nil {
		t.Fatal(err)
	}
	for _, stage := range []string{"partial", "precommit", "committed"} {
		t.Run(stage, func(t *testing.T) {
			path := t.TempDir()
			ctx, cancel := context.WithTimeout(context.Background(), 10*time.Second)
			defer cancel()
			command := exec.CommandContext(ctx, executable, "-test.run=^TestSQLCrashWorker$")
			command.Env = append(os.Environ(), "MORS_TEST_CRASH_STAGE="+stage, "MORS_TEST_CRASH_PATH="+path)
			pipe, err := command.StdoutPipe()
			if err != nil {
				t.Fatal(err)
			}
			if err := command.Start(); err != nil {
				t.Fatal(err)
			}
			defer func() { _ = command.Process.Kill(); _ = command.Wait() }()
			scanner := bufio.NewScanner(pipe)
			ready := false
			for scanner.Scan() {
				if scanner.Text() == "MORS_CRASH_READY" {
					ready = true
					break
				}
			}
			if !ready {
				t.Fatalf("worker did not reach %s: %v", stage, scanner.Err())
			}
			if err := command.Process.Kill(); err != nil {
				t.Fatal(err)
			}
			_ = command.Wait()
			engine, err := Open(path)
			if err != nil {
				t.Fatal(err)
			}
			defer engine.Close()
			session, err := engine.NewSession()
			if err != nil {
				t.Fatal(err)
			}
			defer session.Close()
			if _, err := session.Execute(context.Background(), "SELECT * FROM ephemeral"); err == nil {
				t.Fatalf("temporary table survived process death at %s", stage)
			}
			indexed, err := session.Execute(context.Background(), "SELECT v FROM indexed WHERE id=1")
			wantIndex := "10"
			if stage == "committed" {
				wantIndex = "20"
			}
			if err != nil || len(indexed.Rows) != 1 || string(indexed.Rows[0][0].Value) != wantIndex {
				t.Fatalf("indexed row after %s: %+v %v", stage, indexed, err)
			}
			if _, err := session.Execute(context.Background(), "INSERT INTO indexed VALUES(2,"+wantIndex+")"); err == nil {
				t.Fatalf("unique index lost after %s", stage)
			}
			flags, err := session.Execute(context.Background(), "SELECT b FROM flags WHERE id=1")
			wantFlag := "0"
			if stage == "committed" {
				wantFlag = "1"
			}
			if err != nil || len(flags.Rows) != 1 || flags.Columns[0].Kind != "boolean" || string(flags.Rows[0][0].Value) != wantFlag {
				t.Fatalf("BOOL after %s: %+v %v", stage, flags, err)
			}
			dates, err := session.Execute(context.Background(), "SELECT id,d FROM dates")
			wantDate := `"2020-01-01"`
			if stage == "committed" {
				wantDate = `"2021-12-31"`
			}
			if err != nil || len(dates.Rows) != 1 || dates.Columns[0].Kind != "date" || dates.Rows[0][0].Type != "date" || string(dates.Rows[0][0].Value) != `"2024-02-29"` || string(dates.Rows[0][1].Value) != wantDate {
				t.Fatalf("DATE after %s: %+v %v", stage, dates, err)
			}
			durations, err := session.Execute(context.Background(), "SELECT t FROM durations")
			wantTime := "93600500000"
			if stage == "committed" {
				wantTime = "-3600250000"
			}
			if err != nil || len(durations.Rows) != 1 || durations.Rows[0][0].Type != "time" || string(durations.Rows[0][0].Value) != wantTime {
				t.Fatalf("TIME after %s: %+v %v", stage, durations, err)
			}
			floats, err := session.Execute(context.Background(), "SELECT x FROM floats WHERE id=1")
			wantFloat := "0.10000000149011612"
			if stage == "committed" {
				wantFloat = "1.5"
			}
			if err != nil || len(floats.Rows) != 1 || floats.Columns[0].Kind != "float32" || string(floats.Rows[0][0].Value) != wantFloat {
				t.Fatalf("FLOAT after %s: %+v %v", stage, floats, err)
			}
			slices, err := session.Execute(context.Background(), "SELECT v FROM slices WHERE id=1")
			wantSlice := `[1.0,2.0]`
			if stage == "committed" {
				wantSlice = `[]`
			}
			if err != nil || len(slices.Rows) != 1 || string(slices.Rows[0][0].Value) != wantSlice {
				t.Fatalf("slice after %s: %+v %v", stage, slices, err)
			}
			labels, err := session.Execute(context.Background(), "SELECT name FROM labels ORDER BY id")
			wantName := `"中🙂文"`
			if stage == "committed" {
				wantName = `"已更新"`
			}
			if err != nil || len(labels.Rows) != 2 || labels.Columns[0].Kind != "varchar" || string(labels.Rows[0][0].Value) != wantName || labels.Rows[1][0].Type != "null" {
				t.Fatalf("VARCHAR after %s: %+v %v", stage, labels, err)
			}
			if _, err := session.Execute(context.Background(), "UPDATE labels SET name='四个字符' WHERE id=1"); err == nil {
				t.Fatal("VARCHAR constraint lost after crash")
			}
			generated, err := session.Execute(context.Background(), "SELECT id FROM generated ORDER BY id")
			wantGenerated := 1
			if stage == "committed" {
				wantGenerated = 2
			}
			if err != nil || len(generated.Rows) != wantGenerated {
				t.Fatalf("generated rows after %s: %+v %v", stage, generated, err)
			}
			next, err := session.Execute(context.Background(), "INSERT INTO generated VALUES()")
			if err != nil || next.InsertID != 3 {
				t.Fatalf("sequence reused after %s: %+v %v", stage, next, err)
			}
			reply, err := session.Execute(context.Background(), "SELECT balance, l2_distance(embedding,'[0,0]'), l2_distance(precise,'[16777217,0]') FROM accounts ORDER BY id")
			if err != nil || len(reply.Rows) != 2 {
				t.Fatalf("recovery: %+v %v", reply, err)
			}
			want := [][]string{{"100", "0.0", "0.0"}, {"100", "5.0", "0.0"}}
			if stage == "committed" {
				want = [][]string{{"90", "10.0", "5.0"}, {"110", "5.0", "0.0"}}
			}
			for i, row := range reply.Rows {
				for j, value := range row {
					if string(value.Value) != want[i][j] {
						t.Fatalf("%s row %d col %d: %s, want %s", stage, i, j, value.Value, want[i][j])
					}
				}
			}
			events, err := session.Execute(context.Background(), "SELECT v FROM events ORDER BY v")
			wantCount := 2
			if stage == "committed" {
				wantCount = 4
			}
			if err != nil || len(events.Rows) != wantCount {
				t.Fatalf("hidden identities after %s: %+v %v", stage, events, err)
			}
			if _, err := session.Execute(context.Background(), "INSERT INTO events VALUES(4),(4)"); err != nil {
				t.Fatal(err)
			}
			disposable, err := session.Execute(context.Background(), "SELECT v FROM disposable.t")
			if stage == "committed" {
				if err == nil {
					t.Fatal("committed database drop lost after crash")
				}
			} else if err != nil || len(disposable.Rows) != 2 {
				t.Fatalf("unrelated database lost: %+v %v", disposable, err)
			}
		})
	}
}

func TestSQLRejectsDamagedStorageHeader(t *testing.T) {
	path := t.TempDir()
	engine, err := Open(path)
	if err != nil {
		t.Fatal(err)
	}
	if err := engine.Close(); err != nil {
		t.Fatal(err)
	}
	header := filepath.Join(path, "mors.rocks", "CURRENT")
	file, err := os.OpenFile(header, os.O_WRONLY, 0600)
	if err != nil {
		t.Fatal(err)
	}
	_, err = file.WriteAt([]byte("damaged!"), 0)
	_ = file.Close()
	if err != nil {
		t.Fatal(err)
	}
	if engine, err := Open(path); err == nil {
		_ = engine.Close()
		t.Fatal("damaged header accepted")
	}
	if err := os.Remove(header); err != nil {
		t.Fatal(err)
	}
	if engine, err := Open(path); err == nil {
		_ = engine.Close()
		t.Fatal("existing RocksDB store reopened without CURRENT")
	}
	if _, err := os.Stat(header); !os.IsNotExist(err) {
		t.Fatalf("expected missing CURRENT to be preserved, stat: %v", err)
	}
}

func TestLegacyStorageDirectoryIsPreserved(t *testing.T) {
	path := t.TempDir()
	legacy := filepath.Join(path, "mors.redb")
	data := "legacy store fixture"
	if err := os.WriteFile(legacy, []byte(data), 0600); err != nil {
		t.Fatal(err)
	}
	if engine, err := Open(path); err == nil {
		_ = engine.Close()
		t.Fatal("legacy directory accepted")
	}
	if contents, err := os.ReadFile(legacy); err != nil || string(contents) != data {
		t.Fatalf("legacy file changed: %v", err)
	}
	if _, err := os.Stat(filepath.Join(path, "mors.rocks")); !os.IsNotExist(err) {
		t.Fatalf("expected no RocksDB store to be created, stat: %v", err)
	}
}
