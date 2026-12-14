//go:build unix

package gateway

import (
	"bufio"
	"context"
	"database/sql"
	"errors"
	"fmt"
	"net"
	"os"
	"os/exec"
	"path/filepath"
	"strings"
	"sync"
	"syscall"
	"testing"
	"time"

	"github.com/fangyuan468/matrixone-rs/internal/kernel"
	driver "github.com/go-sql-driver/mysql"
)

func TestRocksRestoreCrashServer(t *testing.T) {
	path := os.Getenv("MORS_RESTORE_CRASH_PATH")
	if path == "" {
		return
	}
	engine, err := kernel.OpenService(path, "READ-COMMITTED", false)
	if err != nil {
		t.Fatal(err)
	}
	listener, err := net.Listen("tcp", "127.0.0.1:0")
	if err != nil {
		t.Fatal(err)
	}
	fmt.Printf("MORS_RESTORE_ADDRESS=%s\n", listener.Addr())
	if err := Serve(context.Background(), listener, engine, "fixture", "fixture-only", DefaultMaxConnections); err != nil {
		t.Fatal(err)
	}
}

// Set only for a bridge built with restore-crash-test; ordinary make check
// compiles this harness without enabling native injection.
func TestRocksRestoreWireCrash(t *testing.T) {
	if os.Getenv("MORS_RUN_RESTORE_CRASH") != "1" {
		t.Skip("requires instrumented native bridge")
	}
	for _, scope := range []string{"table", "database", "account", "cluster", "dropped_account", "replaced_account", "membership"} {
		for _, stage := range []string{"after_object_sync", "after_stage_replace", "before_commit", "after_commit"} {
			t.Run(scope+"/"+stage, func(t *testing.T) { restoreWireCrash(t, scope, stage) })
		}
	}
}

// The gateway and MySQL driver still exchange their real wire packets; the
// in-memory transport also works where the test sandbox forbids socket bind.
type restorePipeListener struct {
	connections chan net.Conn
	done        chan struct{}
	once        sync.Once
}

func (l *restorePipeListener) Accept() (net.Conn, error) {
	select {
	case conn := <-l.connections:
		return conn, nil
	case <-l.done:
		return nil, net.ErrClosed
	}
}
func (l *restorePipeListener) Close() error {
	l.once.Do(func() { close(l.done) })
	return nil
}
func (*restorePipeListener) Addr() net.Addr { return &net.TCPAddr{IP: net.IPv4(127, 0, 0, 1)} }

func TestRestoreClusterTenantGateWire(t *testing.T) {
	for _, column := range []bool{false, true} {
		t.Run(fmt.Sprintf("column_snapshot_%t", column), func(t *testing.T) {
			path := filepath.Join(t.TempDir(), "db")
			start := func(service bool) (string, func()) {
				t.Helper()
				var engine *kernel.Engine
				var err error
				if service {
					engine, err = kernel.OpenService(path, "READ-COMMITTED", false)
				} else {
					engine, err = kernel.Open(path)
				}
				if err != nil {
					t.Fatal(err)
				}
				listener := &restorePipeListener{connections: make(chan net.Conn), done: make(chan struct{})}
				network := fmt.Sprintf("restore-pipe-%p", listener)
				driver.RegisterDialContext(network, func(ctx context.Context, _ string) (net.Conn, error) {
					client, server := net.Pipe()
					select {
					case listener.connections <- server:
						return client, nil
					case <-listener.done:
						client.Close()
						server.Close()
						return nil, net.ErrClosed
					case <-ctx.Done():
						client.Close()
						server.Close()
						return nil, ctx.Err()
					}
				})
				ctx, cancel := context.WithCancel(context.Background())
				done := make(chan error, 1)
				go func() { done <- Serve(ctx, listener, engine, "fixture", "fixture-only", DefaultMaxConnections) }()
				var once sync.Once
				stop := func() {
					once.Do(func() {
						cancel()
						if err := <-done; err != nil {
							t.Error(err)
						}
						if err := engine.Close(); err != nil {
							t.Error(err)
						}
						driver.DeregisterDialContext(network)
					})
				}
				t.Cleanup(stop)
				return network, stop
			}
			connect := func(addr, user, pass string) *sql.DB {
				t.Helper()
				cfg := driver.NewConfig()
				cfg.Net, cfg.Addr, cfg.User, cfg.Passwd, cfg.DBName = addr, "fixture", user, pass, "default"
				cfg.Timeout, cfg.ReadTimeout, cfg.WriteTimeout = 5*time.Second, 30*time.Second, 5*time.Second
				connector, err := driver.NewConnector(cfg)
				if err != nil {
					t.Fatal(err)
				}
				db := sql.OpenDB(connector)
				db.SetMaxOpenConns(1)
				t.Cleanup(func() { _ = db.Close() })
				if err := db.Ping(); err != nil {
					t.Fatal(err)
				}
				return db
			}
			addr, stop := start(column)
			sys := connect(addr, "fixture", "fixture-only")
			for _, name := range []string{"tenant_a", "tenant_b"} {
				execSQL(t, sys, "CREATE ACCOUNT "+name+" ADMIN_NAME admin IDENTIFIED BY 'synthetic'")
			}
			execSQL(t, sys, "CREATE SNAPSHOT saved FOR CLUSTER")
			sys.Close()
			stop()
			addr, stop = start(column)
			defer stop()
			sys = connect(addr, "fixture", "fixture-only")
			defer sys.Close()
			a := connect(addr, "tenant_a:admin", "synthetic")
			defer a.Close()
			b := connect(addr, "tenant_b:admin", "synthetic")
			defer b.Close()
			for _, db := range []*sql.DB{a, b} {
				execSQL(t, db, "CREATE DATABASE app")
				execSQL(t, db, "CREATE TABLE app.t(id INT PRIMARY KEY)")
				execSQL(t, db, "INSERT INTO app.t VALUES(1)")
			}
			if _, err := a.Exec("RESTORE CLUSTER{snapshot=saved}"); err == nil {
				t.Fatal("tenant admin restored cluster")
			}
			for _, db := range []*sql.DB{a, b} {
				var got int
				if err := db.QueryRow("SELECT count(*) FROM app.t").Scan(&got); err != nil || got != 1 {
					t.Fatalf("tenant state=%d: %v", got, err)
				}
			}
			execSQL(t, sys, "RESTORE CLUSTER{snapshot=saved}")
			for _, db := range []*sql.DB{a, b} {
				if _, err := db.Exec("SELECT * FROM app.t"); err == nil {
					t.Fatal("sys restore did not remove later table")
				}
			}
		})
	}
}

func restoreWireCrash(t *testing.T, scope, stage string) {
	t.Helper()
	removed := scope == "dropped_account" || scope == "replaced_account"
	root := t.TempDir()
	binary, err := os.Executable()
	if err != nil {
		t.Fatal(err)
	}
	start := func(crashStage string, traceIndex bool) (*exec.Cmd, string, <-chan string) {
		t.Helper()
		cmd := exec.Command(binary, "-test.run=^TestRocksRestoreCrashServer$")
		// Remove inherited controls so only this child can arm the checkpoint.
		for _, e := range os.Environ() {
			if !strings.HasPrefix(e, "MORS_RESTORE_CRASH_PATH=") &&
				!strings.HasPrefix(e, "MORS_RESTORE_CRASH_STAGE=") && !strings.HasPrefix(e, "MORS_RESTORE_INDEX_TRACE=") {
				cmd.Env = append(cmd.Env, e)
			}
		}
		cmd.Env = append(cmd.Env, "MORS_RESTORE_CRASH_PATH="+filepath.Join(root, "db"), "MORS_RESTORE_CRASH_STAGE="+crashStage)
		if traceIndex {
			cmd.Env = append(cmd.Env, "MORS_RESTORE_INDEX_TRACE=1")
		}
		stdout, err := cmd.StdoutPipe()
		if err != nil {
			t.Fatal(err)
		}
		stderr, err := cmd.StderrPipe()
		if err != nil {
			t.Fatal(err)
		}
		if err := cmd.Start(); err != nil {
			t.Fatal(err)
		}
		t.Cleanup(func() { _ = cmd.Process.Kill(); _ = cmd.Wait() })
		address := make(chan string, 1)
		startupFailure := make(chan string, 1)
		events := make(chan string, 1)
		go func() {
			s := bufio.NewScanner(stdout)
			var startup strings.Builder
			ready := false
			for s.Scan() {
				if strings.HasPrefix(s.Text(), "MORS_RESTORE_ADDRESS=") {
					address <- strings.TrimPrefix(s.Text(), "MORS_RESTORE_ADDRESS=")
					ready = true
				} else if !ready {
					fmt.Fprintln(&startup, s.Text())
				}
			}
			if !ready {
				startupFailure <- startup.String()
			}
		}()
		go func() {
			defer close(events)
			s := bufio.NewScanner(stderr)
			for s.Scan() {
				if strings.HasPrefix(s.Text(), "MORS_RESTORE_CRASH ") {
					events <- s.Text()
				} else if s.Text() == "MORS_RESTORE_INDEX_HIT" {
					select {
					case events <- s.Text():
					default:
					}
				}
			}
		}()
		select {
		case addr := <-address:
			if host, _, err := net.SplitHostPort(addr); err != nil || host != "127.0.0.1" {
				t.Fatalf("invalid address %q: %v", addr, err)
			}
			return cmd, addr, events
		case diagnostic := <-startupFailure:
			t.Fatalf("server exited during startup:\n%s", diagnostic)
			return nil, "", nil
		case <-time.After(30 * time.Second):
			t.Fatal("server startup timeout")
			return nil, "", nil
		}
	}
	connect := func(addr, user, pass string) *sql.DB {
		t.Helper()
		cfg := driver.NewConfig()
		cfg.Net = "tcp"
		cfg.Addr = addr
		cfg.User = user
		cfg.Passwd = pass
		cfg.DBName = "default"
		cfg.Timeout = 5 * time.Second
		cfg.ReadTimeout = 30 * time.Second
		cfg.WriteTimeout = 5 * time.Second
		connector, err := driver.NewConnector(cfg)
		if err != nil {
			t.Fatal(err)
		}
		db := sql.OpenDB(connector)
		db.SetMaxOpenConns(1)
		t.Cleanup(func() { _ = db.Close() })
		if err := db.Ping(); err != nil {
			t.Fatal(err)
		}
		return db
	}
	kill := func(cmd *exec.Cmd) {
		t.Helper()
		if err := cmd.Process.Kill(); err != nil {
			t.Fatalf("kill: %v", err)
		}
		err := cmd.Wait()
		exit, ok := err.(*exec.ExitError)
		if !ok {
			t.Fatalf("expected killed process: %v", err)
		}
		status, ok := exit.Sys().(syscall.WaitStatus)
		if !ok || !status.Signaled() || status.Signal() != syscall.SIGKILL {
			t.Fatalf("expected SIGKILL: %v", err)
		}
	}
	cmd, addr, _ := start("", false)
	sys := connect(addr, "fixture", "fixture-only")
	clients := []*sql.DB{sys}
	if removed {
		execSQL(t, sys, "CREATE ACCOUNT restored_tenant ADMIN_NAME owner IDENTIFIED BY 'synthetic'")
		clients = []*sql.DB{connect(addr, "restored_tenant:owner", "synthetic")}
	}
	if scope == "cluster" || scope == "membership" {
		for _, name := range []string{"tenant_a", "tenant_b"} {
			execSQL(t, sys, "CREATE ACCOUNT "+name+" ADMIN_NAME admin IDENTIFIED BY 'synthetic'")
			clients = append(clients, connect(addr, name+":admin", "synthetic"))
		}
		clients = clients[1:]
	}
	for _, db := range clients {
		for _, q := range []string{
			"CREATE DATABASE app", "CREATE TABLE app.a(id INT PRIMARY KEY AUTO_INCREMENT, v INT, KEY k(v))", "CREATE TABLE app.b(id INT PRIMARY KEY, v INT)",
			"INSERT INTO app.a VALUES(1,10)", "INSERT INTO app.b VALUES(1,10)",
		} {
			execSQL(t, db, q)
		}
	}
	if removed {
		for _, db := range clients {
			execSQL(t, db, "USE app")
			execSQL(t, db, "CREATE VIEW visible AS SELECT id,v FROM b")
			execSQL(t, db, "USE default")
		}
	}
	if scope == "membership" {
		execSQL(t, sys, "CREATE ACCOUNT previous_tenant ADMIN_NAME 'owner' IDENTIFIED BY 'synthetic'")
		for _, db := range clients {
			execSQL(t, db, "CREATE TABLE app.dependent(id INT PRIMARY KEY, aid INT, FOREIGN KEY(aid) REFERENCES app.a(id))")
			execSQL(t, db, "INSERT INTO app.dependent VALUES(3,1)")
		}
	}
	if scope == "cluster" {
		execSQL(t, clients[0], "CREATE PUBLICATION saved_pub DATABASE app ACCOUNT tenant_b")
	}
	create, restore := "", ""
	switch scope {
	case "table":
		create = "CREATE SNAPSHOT saved FOR TABLE app a"
		restore = "RESTORE TABLE app.a{snapshot='saved'}"
	case "database":
		create = "CREATE SNAPSHOT saved FOR DATABASE app"
		restore = "RESTORE DATABASE app{snapshot='saved'}"
	case "dropped_account", "replaced_account":
		create = "CREATE SNAPSHOT saved FOR ACCOUNT restored_tenant"
		restore = "RESTORE ACCOUNT restored_tenant{snapshot='saved'}"
	case "account":
		create = "CREATE SNAPSHOT saved FOR ACCOUNT sys"
		restore = "RESTORE ACCOUNT sys{snapshot='saved'}"
	case "cluster", "membership":
		create = "CREATE SNAPSHOT saved FOR CLUSTER"
		restore = "RESTORE CLUSTER{snapshot='saved'}"
	}
	execSQL(t, sys, create)
	// Seed real cold objects, then freeze those exact objects in the tested snapshot.
	execSQL(t, sys, restore)
	execSQL(t, sys, "DROP SNAPSHOT saved")
	execSQL(t, sys, create)
	for _, db := range clients {
		execSQL(t, db, "INSERT INTO app.a VALUES(2,20)")
		execSQL(t, db, "INSERT INTO app.b VALUES(2,20)")
	}
	if scope == "cluster" {
		execSQL(t, clients[0], "DROP PUBLICATION saved_pub")
		execSQL(t, clients[0], "CREATE PUBLICATION later_pub DATABASE app ACCOUNT tenant_b")
	}
	if scope == "membership" {
		execSQL(t, sys, "DROP ACCOUNT previous_tenant")
		execSQL(t, sys, "CREATE ACCOUNT later_tenant ADMIN_NAME 'owner' IDENTIFIED BY 'synthetic'")
	}
	if removed {
		execSQL(t, sys, "DROP ACCOUNT restored_tenant")
		if scope == "replaced_account" {
			execSQL(t, sys, "CREATE ACCOUNT restored_tenant ADMIN_NAME 'owner' IDENTIFIED BY 'changed'")
		}
	}
	kill(cmd)
	cmd, addr, events := start(stage, false)
	sys = connect(addr, "fixture", "fixture-only")
	objects := func() map[string]bool {
		t.Helper()
		found := make(map[string]bool)
		err := filepath.WalkDir(filepath.Join(root, "db"), func(path string, entry os.DirEntry, err error) error {
			if err != nil {
				return err
			}
			if !entry.IsDir() && strings.HasSuffix(entry.Name(), ".mobj") {
				found[path] = true
			}
			return nil
		})
		if err != nil {
			t.Fatal(err)
		}
		return found
	}
	beforeObjects := objects()
	// Pin one connection so database/sql cannot transparently retry RESTORE.
	conn, err := sys.Conn(context.Background())
	if err != nil {
		t.Fatal(err)
	}
	defer conn.Close()
	result := make(chan error, 1)
	go func() { _, err := conn.ExecContext(context.Background(), restore); result <- err }()
	marker := "MORS_RESTORE_CRASH operation=RESTORE stage=" + stage
	timer := time.NewTimer(30 * time.Second)
	defer timer.Stop()
	for {
		select {
		case line, ok := <-events:
			if !ok {
				t.Fatal("server exited before RESTORE checkpoint")
			}
			if strings.HasPrefix(line, "MORS_RESTORE_CRASH ") {
				if line != marker {
					t.Fatalf("unexpected marker %q", line)
				}
				t.Log(line)
				goto reached
			}
		case err := <-result:
			t.Fatalf("RESTORE returned before checkpoint: %v", err)
		case <-timer.C:
			t.Fatal("RESTORE checkpoint timeout; verify feature is linked")
		}
	}
reached:
	atCheckpoint := objects()
	newObjects := make(map[string]bool)
	for path := range atCheckpoint {
		if !beforeObjects[path] {
			newObjects[path] = true
		}
	}
	if len(newObjects) == 0 {
		t.Fatal("RESTORE checkpoint did not produce an object")
	}
	t.Logf("new object files at checkpoint: %d", len(newObjects))
	kill(cmd)
	select {
	case err := <-result:
		if err == nil {
			t.Fatal("RESTORE acknowledged despite SIGKILL")
		}
		var sqlError *driver.MySQLError
		if errors.As(err, &sqlError) {
			t.Fatalf("expected connection interruption, got SQL error: %v", err)
		}
		t.Logf("client interrupted: %v", err)
	case <-time.After(10 * time.Second):
		t.Fatal("client did not observe disconnect")
	}
	var gcSentinel string
	for path := range beforeObjects {
		gcSentinel = filepath.Join(filepath.Dir(path), "fffffffffffffffe.mobj")
		break
	}
	if gcSentinel == "" {
		t.Fatal("snapshot fixture has no frozen object")
	}
	if err := os.WriteFile(gcSentinel, []byte("synthetic orphan"), 0600); err != nil {
		t.Fatal(err)
	}
	cmd, addr, events = start("", true)
	defer kill(cmd)
	sys = connect(addr, "fixture", "fixture-only")
	clients = []*sql.DB{sys}
	if scope == "cluster" || scope == "membership" {
		clients = []*sql.DB{connect(addr, "tenant_a:admin", "synthetic"), connect(addr, "tenant_b:admin", "synthetic")}
	}
	if removed {
		var accounts int
		want := 0
		if stage == "after_commit" || scope == "replaced_account" {
			want = 1
		}
		if err := sys.QueryRow("SELECT COUNT(*) FROM mo_catalog.mo_account WHERE account_name='restored_tenant'").Scan(&accounts); err != nil || accounts != want {
			t.Fatalf("reopened account count=%d want=%d: %v", accounts, want, err)
		}
		clients = nil
		if scope == "replaced_account" && stage != "after_commit" {
			current := connect(addr, "restored_tenant:owner", "changed")
			if _, err := current.Exec("SELECT id FROM app.a"); err == nil {
				t.Fatal("uncommitted restored data visible")
			}
			if err := current.Close(); err != nil {
				t.Fatal(err)
			}
		}
		if stage == "after_commit" {
			clients = []*sql.DB{connect(addr, "restored_tenant:owner", "synthetic")}
		}
	}
	checkMembership := func(committed bool) {
		t.Helper()
		if scope != "membership" {
			return
		}
		expected := "later_tenant"
		if committed {
			expected = "previous_tenant"
		}
		var actual string
		if err := sys.QueryRow("SELECT account_name FROM mo_catalog.mo_account WHERE account_name IN ('later_tenant','previous_tenant')").Scan(&actual); err != nil || actual != expected {
			t.Fatalf("reopened membership=%s want=%s: %v", actual, expected, err)
		}
		var count int
		if err := sys.QueryRow("SELECT COUNT(*) FROM mo_catalog.mo_account WHERE account_name IN ('later_tenant','previous_tenant')").Scan(&count); err != nil || count != 1 {
			t.Fatalf("membership count=%d: %v", count, err)
		}
		db := connect(addr, expected+":owner", "synthetic")
		if err := db.Close(); err != nil {
			t.Fatal(err)
		}
	}
	checkView := func(db *sql.DB) {
		t.Helper()
		if !removed {
			return
		}
		var value int
		if err := db.QueryRow("SELECT v FROM app.visible WHERE id=1").Scan(&value); err != nil || value != 10 {
			t.Fatalf("restored view returned %d: %v", value, err)
		}
	}
	checkPublication := func(committed bool) {
		t.Helper()
		if scope != "cluster" {
			return
		}
		expected := "later_pub"
		if committed {
			expected = "saved_pub"
		}
		var name string
		if err := clients[0].QueryRow("SELECT pub_name FROM mo_catalog.mo_pubs").Scan(&name); err != nil || name != expected {
			t.Fatalf("reopened publication=%s want=%s: %v", name, expected, err)
		}
		var count int
		if err := clients[0].QueryRow("SELECT COUNT(*) FROM mo_catalog.mo_pubs").Scan(&count); err != nil || count != 1 {
			t.Fatalf("publication count=%d: %v", count, err)
		}
	}
	checkPublication(stage == "after_commit")
	checkMembership(stage == "after_commit")
	// Probe each reopened tenant before the broader checks can use its index.
	for _, db := range clients {
		var got int
		if err := db.QueryRow("SELECT id FROM app.a WHERE v=10").Scan(&got); err != nil || got != 1 {
			t.Fatalf("ordinary-index predicate returned id=%d: %v", got, err)
		}
		select {
		case event := <-events:
			if event != "MORS_RESTORE_INDEX_HIT" {
				t.Fatalf("expected an ordinary-index hit, got %q", event)
			}
		case <-time.After(5 * time.Second):
			t.Fatal("reopened service did not report an ordinary-index hit")
		}
	}
	check := func(db *sql.DB, table string, want int) {
		t.Helper()
		rows, err := db.Query("SELECT id,v FROM app." + table + " ORDER BY id")
		if err != nil {
			t.Fatal(err)
		}
		var values []string
		for rows.Next() {
			var id, value int
			if err := rows.Scan(&id, &value); err != nil {
				t.Fatal(err)
			}
			values = append(values, fmt.Sprintf("%d:%d", id, value))
		}
		if err := rows.Err(); err != nil {
			t.Fatal(err)
		}
		if err := rows.Close(); err != nil {
			t.Fatal(err)
		}
		expected := "1:10"
		if want == 2 {
			expected = "1:10,2:20"
		}
		if got := strings.Join(values, ","); got != expected {
			t.Fatalf("%s rows=%s want=%s", table, got, expected)
		}
		var got int
		if err := db.QueryRow("SELECT count(*) FROM app." + table).Scan(&got); err != nil || got != want {
			t.Fatalf("%s count=%d want=%d: %v", table, got, want, err)
		}
		if err := db.QueryRow("SELECT count(*) FROM app." + table + " WHERE v=20").Scan(&got); err != nil || got != want-1 {
			t.Fatalf("%s index/value probe=%d want=%d: %v", table, got, want-1, err)
		}
		if err := db.QueryRow("SELECT count(*) FROM app." + table + " WHERE v=10").Scan(&got); err != nil || got != 1 {
			t.Fatalf("%s restored value probe=%d: %v", table, got, err)
		}
		history := db
		if removed {
			history = sys
		}
		if err := history.QueryRow("SELECT count(*) FROM app." + table + " {snapshot='saved'}").Scan(&got); err != nil || got != 1 {
			t.Fatalf("%s history=%d: %v", table, got, err)
		}
	}
	for _, db := range clients {
		want := 2
		if stage == "after_commit" {
			want = 1
		}
		checkView(db)
		check(db, "a", want)
		brother := want
		if scope == "table" {
			brother = 2
		}
		check(db, "b", brother)
	}
	// The service maintenance worker runs the existing bounded GC. Wait for it
	// to reclaim every pre-commit orphan; no test-only production endpoint is used.
	deadline := time.Now().Add(30 * time.Second)
	for {
		afterObjects := objects()
		for path := range beforeObjects {
			if !afterObjects[path] {
				t.Fatalf("frozen object lost after reopen: %s", path)
			}
		}
		remaining := 0
		for path := range newObjects {
			if afterObjects[path] {
				remaining++
			}
		}
		if stage == "after_commit" {
			if remaining != len(newObjects) {
				t.Fatalf("committed objects retained=%d want=%d", remaining, len(newObjects))
			}
		}
		_, sentinelErr := os.Stat(gcSentinel)
		if os.IsNotExist(sentinelErr) && (stage == "after_commit" || remaining == 0) {
			break
		}
		if time.Now().After(deadline) {
			t.Fatalf("GC not observed or retained %d of %d new objects; sentinel: %v", remaining, len(newObjects), sentinelErr)
		}
		time.Sleep(100 * time.Millisecond)
	}
	for _, db := range clients {
		result, err := db.Exec("INSERT INTO app.a(v) VALUES(30)")
		if err != nil {
			t.Fatal(err)
		}
		id, err := result.LastInsertId()
		want := int64(3)
		if stage == "after_commit" {
			want = 2
		}
		if err != nil || id != want {
			t.Fatalf("next auto increment=%d want=%d: %v", id, want, err)
		}
	}
	execSQL(t, sys, restore)
	checkMembership(true)
	checkPublication(true)
	if scope == "membership" {
		for _, db := range clients {
			var key int
			if err := db.QueryRow("SELECT aid FROM app.dependent WHERE id=3").Scan(&key); err != nil || key != 1 {
				t.Fatalf("child row %d: %v", key, err)
			}
			if _, err := db.Exec("INSERT INTO app.dependent VALUES(4,999)"); err == nil {
				t.Fatal("orphan accepted after restore")
			}
		}
	}
	if removed && stage != "after_commit" {
		clients = []*sql.DB{connect(addr, "restored_tenant:owner", "synthetic")}
	}
	for _, db := range clients {
		checkView(db)
		check(db, "a", 1)
		brother := 1
		if scope == "table" {
			brother = 2
		}
		check(db, "b", brother)
	}
	t.Logf("scope=%s stage=%s recovered and restored again", scope, stage)
}
