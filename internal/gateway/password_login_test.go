package gateway

import (
	"context"
	"database/sql"
	"net"
	"sync"
	"testing"
	"time"

	"github.com/fangyuan468/matrixone-rs/internal/kernel"
	driver "github.com/go-sql-driver/mysql"
)

func TestPasswordChangeReconnectAndRecovery(t *testing.T) {
	path := t.TempDir()
	start := func() (string, func()) {
		t.Helper()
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
		go func() { done <- Serve(ctx, listener, engine, "fixture", "fixture-only", DefaultMaxConnections) }()
		var once sync.Once
		stop := func() {
			once.Do(func() {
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
			})
		}
		t.Cleanup(stop)
		return listener.Addr().String(), stop
	}
	connect := func(addr, user, password string) *sql.DB {
		t.Helper()
		config := driver.NewConfig()
		config.Net, config.Addr, config.User, config.Passwd = "tcp", addr, user, password
		config.Timeout, config.ReadTimeout, config.WriteTimeout = 2*time.Second, 5*time.Second, 5*time.Second
		connector, err := driver.NewConnector(config)
		if err != nil {
			t.Fatal(err)
		}
		db := sql.OpenDB(connector)
		db.SetMaxOpenConns(1)
		t.Cleanup(func() { db.Close() })
		return db
	}
	check := func(addr, user, password string, want bool) {
		t.Helper()
		db := connect(addr, user, password)
		err := db.Ping()
		db.Close()
		if (err == nil) != want {
			t.Fatalf("login %s: want success=%t, error=%v", user, want, err)
		}
	}
	addr, stop := start()
	system := connect(addr, "fixture", "fixture-only")
	execSQL(t, system, "ALTER USER IF EXISTS missing IDENTIFIED BY 'synthetic-new'")
	for _, statement := range []string{
		"CREATE USER fixture IDENTIFIED BY 'synthetic-collision'",
		"CREATE ROLE fixture",
		"DROP USER IF EXISTS fixture",
	} {
		if _, err := system.Exec(statement); err == nil {
			t.Fatalf("bootstrap identity collision accepted: %s", statement)
		}
	}
	execSQL(t, system, "CREATE ACCOUNT a ADMIN_NAME 'admin' IDENTIFIED BY 'synthetic-admin-old'")
	execSQL(t, system, "CREATE ACCOUNT b ADMIN_NAME 'admin' IDENTIFIED BY 'synthetic-admin-old'")
	admin := connect(addr, "a:admin", "synthetic-admin-old")
	execSQL(t, admin, "CREATE USER member IDENTIFIED BY 'synthetic-user-old'")
	member := connect(addr, "a:member", "synthetic-user-old")
	if err := member.Ping(); err != nil {
		t.Fatal(err)
	}
	check(addr, "member", "synthetic-user-old", false) // bare names never search another account
	execSQL(t, system, "CREATE USER member IDENTIFIED BY 'synthetic-system-member'")
	check(addr, "member", "synthetic-system-member", true)
	check(addr, "member", "synthetic-user-old", false)
	check(addr, "a:member", "synthetic-system-member", false)
	check(addr, "a:member", "synthetic-user-old", true)
	execSQL(t, system, "DROP USER member")
	for _, statement := range []string{
		"ALTER USER member IDENTIFIED BY 'synthetic-denied'",
		"ALTER USER admin IDENTIFIED BY 'synthetic-denied'",
	} {
		if _, err := member.Exec(statement); err == nil {
			t.Fatal("ordinary user altered a password")
		}
	}
	for _, statement := range []string{
		"ALTER USER member IDENTIFIED BY ''",
		"ALTER USER member IDENTIFIED BY 'synthetic-denied' LOCK",
		"ALTER USER member IDENTIFIED BY 'synthetic-denied', admin IDENTIFIED BY 'synthetic-denied'",
		"ALTER USER missing IDENTIFIED BY 'synthetic-denied'",
	} {
		if _, err := admin.Exec(statement); err == nil {
			t.Fatal("unsupported ALTER USER succeeded")
		}
	}
	execSQL(t, admin, "ALTER USER IF EXISTS missing IDENTIFIED BY 'synthetic-new'")
	execSQL(t, admin, "ALTER USER 'admin' IDENTIFIED BY 'synthetic-admin-new'")
	execSQL(t, admin, "ALTER USER member IDENTIFIED BY 'synthetic-user-new'")
	// Both original TCP sessions remain usable even though reconnect must use the new secret.
	execSQL(t, member, "SELECT 1")
	execSQL(t, admin, "SELECT 1")
	check(addr, "a:admin", "synthetic-admin-old", false)
	check(addr, "a:admin:accountadmin", "synthetic-admin-new", true)
	check(addr, "a:member", "synthetic-user-old", false)
	check(addr, "a:member", "synthetic-user-new", true)
	check(addr, "b:admin", "synthetic-admin-old", true)
	execSQL(t, admin, "CREATE USER policy_user IDENTIFIED BY 'synthetic-policy-old'")
	execSQL(t, admin, "SET GLOBAL validate_password=ON")
	execSQL(t, admin, "SET GLOBAL validate_password.length=12")
	if _, err := admin.Exec("ALTER USER policy_user IDENTIFIED BY 'short'"); err == nil {
		t.Fatal("weak password changed an existing credential")
	}
	check(addr, "a:policy_user", "synthetic-policy-old", true)
	execSQL(t, admin, "ALTER USER policy_user IDENTIFIED BY 'synthetic-policy-new'")
	check(addr, "a:policy_user", "synthetic-policy-old", false)
	check(addr, "a:policy_user", "synthetic-policy-new", true)
	if _, err := admin.Exec("CREATE USER batch_good IDENTIFIED BY 'synthetic-batch-good', batch_bad IDENTIFIED BY 'short'"); err == nil {
		t.Fatal("batch accepted a weak password")
	}
	check(addr, "a:batch_good", "synthetic-batch-good", false)
	check(addr, "a:batch_bad", "short", false)
	execSQL(t, admin, "SET GLOBAL password_history=2")
	execSQL(t, admin, "CREATE USER 'reuse'@'localhost' IDENTIFIED BY 'synthetic-reuse-old'")
	execSQL(t, admin, "ALTER USER 'reuse'@'other' IDENTIFIED BY 'synthetic-reuse-new'")
	if _, err := admin.Exec("ALTER USER reuse IDENTIFIED BY 'synthetic-reuse-old'"); err == nil {
		t.Fatal("password history did not reject reuse")
	}
	check(addr, "a:reuse", "synthetic-reuse-old", false)
	check(addr, "a:reuse", "synthetic-reuse-new", true)
	execSQL(t, system, "CREATE USER sysuser IDENTIFIED BY 'synthetic-sys-old'")
	execSQL(t, system, "ALTER USER sysuser IDENTIFIED BY 'synthetic-sys-new'")
	check(addr, "sys:sysuser", "synthetic-sys-old", false)
	check(addr, "sys:sysuser", "synthetic-sys-new", true)
	check(addr, "sysuser", "synthetic-sys-old", false)
	check(addr, "sysuser", "synthetic-sys-new", true)
	sysuser := connect(addr, "sys:sysuser", "synthetic-sys-new")
	if _, err := sysuser.Exec("ALTER USER fixture IDENTIFIED BY 'synthetic-denied'"); err == nil {
		t.Fatal("ordinary system user changed the bootstrap credential")
	}
	sysuser.Close()
	bareSysuser := connect(addr, "sysuser", "synthetic-sys-new")
	if _, err := bareSysuser.Exec("ALTER USER fixture IDENTIFIED BY 'synthetic-denied'"); err == nil {
		t.Fatal("bare system user gained bootstrap privileges")
	}
	bareSysuser.Close()
	execSQL(t, system, "ALTER USER IF EXISTS fixture IDENTIFIED BY 'synthetic-bootstrap-new'")
	execSQL(t, system, "SELECT 1") // Existing authenticated connection remains usable.
	check(addr, "fixture", "fixture-only", false)
	check(addr, "fixture", "synthetic-bootstrap-new", true)
	check(addr, "sys:fixture", "synthetic-bootstrap-new", true)
	check(addr, "sys:fixture:moadmin", "synthetic-bootstrap-new", true)
	check(addr, "sys:fixture:public", "synthetic-bootstrap-new", false)
	var workers sync.WaitGroup
	failures := make(chan string, 16)
	for range 8 {
		workers.Go(func() {
			for _, tc := range []struct {
				password string
				want     bool
			}{{"fixture-only", false}, {"synthetic-bootstrap-new", true}} {
				db := connect(addr, "sys:fixture", tc.password)
				err := db.Ping()
				db.Close()
				if (err == nil) != tc.want {
					failures <- "post-commit concurrent login accepted the wrong credential"
				}
			}
		})
	}
	workers.Wait()
	close(failures)
	for failure := range failures {
		t.Error(failure)
	}
	stop()
	addr, stop = start()
	check(addr, "fixture", "fixture-only", false)
	check(addr, "fixture", "synthetic-bootstrap-new", true)
	check(addr, "sys:fixture", "synthetic-bootstrap-new", true)
	check(addr, "a:admin", "synthetic-admin-old", false)
	check(addr, "a:admin", "synthetic-admin-new", true)
	check(addr, "a:member", "synthetic-user-new", true)
	check(addr, "a:policy_user", "synthetic-policy-new", true)
	check(addr, "a:reuse", "synthetic-reuse-new", true)
	check(addr, "a:batch_good", "synthetic-batch-good", false)
	check(addr, "sys:sysuser", "synthetic-sys-new", true)
	check(addr, "sysuser", "synthetic-sys-new", true)
	check(addr, "b:admin", "synthetic-admin-old", true)

	// Locking is checked by each authentication path, not by existing sessions.
	system = connect(addr, "fixture", "synthetic-bootstrap-new")
	admin = connect(addr, "a:admin", "synthetic-admin-new")
	if _, err := admin.Exec("ALTER USER reuse IDENTIFIED BY 'synthetic-reuse-old'"); err == nil {
		t.Fatal("password history did not survive restart")
	}
	check(addr, "a:reuse", "synthetic-reuse-new", true)
	member = connect(addr, "a:member", "synthetic-user-new")
	if err := member.Ping(); err != nil {
		t.Fatal(err)
	}
	execSQL(t, admin, "ALTER USER member LOCK")
	execSQL(t, admin, "ALTER USER admin LOCK")
	execSQL(t, system, "ALTER USER sysuser LOCK")
	execSQL(t, system, "ALTER USER fixture LOCK")
	check(addr, "a:member", "synthetic-user-new", false)
	check(addr, "a:admin:accountadmin", "synthetic-admin-new", false)
	check(addr, "sys:fixture", "synthetic-bootstrap-new", false)
	check(addr, "sysuser", "synthetic-sys-new", false)
	check(addr, "b:admin", "synthetic-admin-old", true)
	execSQL(t, member, "SELECT 1")
	execSQL(t, admin, "SELECT 1")
	execSQL(t, system, "ALTER USER fixture UNLOCK")
	stop()
	addr, _ = start()
	check(addr, "a:member", "synthetic-user-new", false)
	check(addr, "a:admin", "synthetic-admin-new", false)
	check(addr, "fixture", "synthetic-bootstrap-new", true)
	check(addr, "sysuser", "synthetic-sys-new", false)
	check(addr, "b:admin", "synthetic-admin-old", true)
	system = connect(addr, "fixture", "synthetic-bootstrap-new")
	execSQL(t, system, "ALTER USER sysuser UNLOCK")
	check(addr, "sysuser", "synthetic-sys-new", true)
	execSQL(t, system, "DROP USER sysuser")
	check(addr, "sysuser", "synthetic-sys-new", false)
	execSQL(t, system, "DROP ACCOUNT a")
	execSQL(t, system, "CREATE ACCOUNT a ADMIN_NAME 'admin' IDENTIFIED BY 'synthetic-recreated'")
	check(addr, "a:admin", "synthetic-recreated", true)
}
