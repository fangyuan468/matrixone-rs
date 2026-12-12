package gateway

import (
	"context"
	"database/sql"
	"net"
	"net/url"
	"sync"
	"testing"
	"time"

	"github.com/fangyuan468/matrixone-rs/internal/kernel"
	driver "github.com/go-sql-driver/mysql"
)

func TestAccountAdminLoginAndIsolation(t *testing.T) {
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
	connect := func(address, user, password, database string) *sql.DB {
		t.Helper()
		config := driver.NewConfig()
		config.Net, config.Addr = "tcp", address
		config.User, config.Passwd, config.DBName = user, password, database
		config.Timeout, config.ReadTimeout, config.WriteTimeout = 2*time.Second, 5*time.Second, 5*time.Second
		connector, err := driver.NewConnector(config)
		if err != nil {
			t.Fatal(err)
		}
		db := sql.OpenDB(connector)
		db.SetMaxOpenConns(1)
		return db
	}
	addr, stop := start()
	system := connect(addr, "fixture", "fixture-only", "default")
	execSQL(t, system, "CREATE ACCOUNT Alpha ADMIN_NAME 'admin' IDENTIFIED BY 'synthetic-a' COMMENT '团队''s data'")
	execSQL(t, system, "CREATE ACCOUNT `Mixed` ADMIN_NAME '管理员' IDENTIFIED BY 'synthetic-b' OPEN")
	execSQL(t, system, "CREATE ACCOUNT escape ADMIN_NAME 'admin' IDENTIFIED BY 'pass\\'word'")
	execSQL(t, system, "CREATE ACCOUNT IF NOT EXISTS alpha ADMIN_NAME 'different' IDENTIFIED BY 'synthetic-c'")
	execSQL(t, system, `PREPARE account_stmt FROM "CREATE ACCOUNT ? ADMIN_NAME ? IDENTIFIED BY ?"`)
	execSQL(t, system, "SET @account='sql_prepared', @admin='admin', @password='synthetic-sql'")
	execSQL(t, system, "EXECUTE account_stmt USING @account, @admin, @password")
	execSQL(t, system, "DEALLOCATE PREPARE account_stmt")
	prepared, err := system.Prepare("CREATE ACCOUNT ? ADMIN_NAME ? IDENTIFIED BY ?")
	if err != nil {
		t.Fatal(err)
	}
	if _, err := prepared.Exec("binary_prepared", "admin", "synthetic-binary"); err != nil {
		t.Fatal(err)
	}
	if _, err := prepared.Exec("bad'); DROP ACCOUNT binary_prepared; --", "admin", "synthetic"); err == nil {
		t.Fatal("account name parameter was accepted as SQL")
	}
	if _, err := prepared.Exec("null_prepared", "admin", nil); err == nil {
		t.Fatal("NULL account password accepted")
	}
	prepared.Close()
	for _, tc := range []struct{ user, password string }{
		{"sql_prepared:admin", "synthetic-sql"}, {"binary_prepared:admin", "synthetic-binary"},
	} {
		db := connect(addr, tc.user, tc.password, "default")
		if err := db.Ping(); err != nil {
			t.Fatalf("prepared account login %s: %v", tc.user, err)
		}
		db.Close()
	}
	change, err := system.Prepare("ALTER ACCOUNT ? ADMIN_NAME = ? IDENTIFIED BY ?")
	if err != nil {
		t.Fatal(err)
	}
	if _, err := change.Exec("binary_prepared", "admin", "synthetic-next"); err != nil {
		t.Fatal(err)
	}
	change.Close()
	stale := connect(addr, "binary_prepared:admin", "synthetic-binary", "default")
	if stale.Ping() == nil {
		t.Fatal("old credential accepted after account alteration")
	}
	stale.Close()
	updated := connect(addr, "binary_prepared:admin", "synthetic-next", "default")
	if err := updated.Ping(); err != nil {
		t.Fatal(err)
	}
	if _, err := updated.Exec("ALTER ACCOUNT alpha COMMENT 'forbidden'"); err == nil {
		t.Fatal("tenant altered another account")
	}
	updated.Close()
	for _, identity := range []string{"alpha:admin", "alpha:admin:accountadmin"} {
		db := connect(addr, url.QueryEscape(identity), "synthetic-a", "default")
		if err := db.Ping(); err != nil {
			t.Fatalf("URL-escaped account login %s: %v", identity, err)
		}
		db.Close()
	}
	for _, statement := range []string{
		"CREATE ACCOUNT alpha ADMIN_NAME 'admin' IDENTIFIED BY 'synthetic-a'",
		"CREATE ACCOUNT suspended ADMIN_NAME 'admin' IDENTIFIED BY 'synthetic' SUSPEND",
		"CREATE ACCOUNT commented ADMIN_NAME 'admin' IDENTIFIED BY 'synthetic' COMMENT 'one' COMMENT 'two'",
		"CREATE ACCOUNT hidden ADMIN_NAME 'admin' IDENTIFIED BY 'synthetic' /*! SUSPEND */",
		"CREATE ACCOUNT multiple ADMIN_NAME 'admin' IDENTIFIED BY 'synthetic'; SELECT 1",
		"CREATE ACCOUNT empty ADMIN_NAME 'admin' IDENTIFIED BY ''",
	} {
		if _, err := system.Exec(statement); err == nil {
			t.Fatalf("unexpected success: %s", statement)
		}
	}
	// A tenant administrator can explicitly choose public. Its session
	// must then have only public privileges, even with the admin password.
	restricted := connect(addr, "alpha:admin:public", "synthetic-a", "")
	var selectedRole string
	if err := restricted.QueryRow("SELECT CURRENT_ROLE()").Scan(&selectedRole); err != nil || selectedRole != "public" {
		t.Fatalf("explicit public role: %q %v", selectedRole, err)
	}
	if _, err := restricted.Exec("CREATE DATABASE forbidden_as_public"); err == nil {
		t.Fatal("explicit public login retained administrator privileges")
	}
	restricted.Close()
	for _, tc := range []struct{ user, password string }{
		{"alpha:admin", "wrong"}, {"alpha:different", "synthetic-c"},
		{"missing:admin", "synthetic-a"}, {"alpha:admin:accountadmin", "wrong"},
		{"alpha:different:accountadmin", "synthetic-a"},
		{"alpha:admin:ACCOUNTADMIN", "synthetic-a"},
		{"alpha:admin:no_such_role", "synthetic-a"}, {"alpha:admin:", "synthetic-a"},
		{"alpha%3aadmin", "synthetic-a"}, {"alpha:admin%3Aaccountadmin", "synthetic-a"},
		{"alpha:admin:accountadmin:extra", "synthetic-a"},
		{"suspended:admin", "synthetic"},
		{"hidden:admin", "synthetic"}, {"multiple:admin", "synthetic"},
	} {
		db := connect(addr, tc.user, tc.password, "default")
		if err := db.Ping(); err == nil {
			t.Fatalf("unexpected login for %s", tc.user)
		}
		db.Close()
	}
	for _, user := range []string{"alpha:admin:accountadmin", "alpha#admin#accountadmin"} {
		db := connect(addr, user, "synthetic-a", "default")
		var one int
		if err := db.QueryRow("SELECT 1").Scan(&one); err != nil || one != 1 {
			t.Fatalf("explicit account administrator login %s: %d %v", user, one, err)
		}
		if _, err := db.Exec("CREATE ACCOUNT illicit_role ADMIN_NAME 'admin' IDENTIFIED BY 'synthetic'"); err == nil {
			t.Fatal("explicit account administrator created a system account")
		}
		db.Close()
	}
	escaped := connect(addr, "escape:admin", "pass'word", "default")
	if err := escaped.Ping(); err != nil {
		t.Fatalf("escaped password login: %v", err)
	}
	escaped.Close()
	execSQL(t, system, "BEGIN")
	if _, err := system.Exec("CREATE ACCOUNT transactional ADMIN_NAME 'admin' IDENTIFIED BY 'synthetic'"); err == nil {
		t.Fatal("account creation inside a transaction was silently accepted")
	}
	execSQL(t, system, "ROLLBACK")
	a := connect(addr, "ALPHA:admin", "synthetic-a", "default")
	b := connect(addr, "mixed#管理员", "synthetic-b", "default")
	for _, item := range []struct {
		db       *sql.DB
		value    string
		expected int
	}{{system, "10", 10}, {a, "20", 20}, {b, "30", 30}} {
		execSQL(t, item.db, "CREATE TABLE sample(id INT PRIMARY KEY, n INT)")
		execSQL(t, item.db, "INSERT INTO sample VALUES (1, "+item.value+")")
		var value int
		if err := item.db.QueryRow("SELECT n FROM sample WHERE id=1").Scan(&value); err != nil || value != item.expected {
			t.Fatalf("isolated row: %d %v", value, err)
		}
	}
	if _, err := a.Exec("CREATE ACCOUNT illicit ADMIN_NAME 'admin' IDENTIFIED BY 'synthetic'"); err == nil {
		t.Fatal("tenant admin created a system account")
	}
	if _, err := a.Prepare("CREATE ACCOUNT ? ADMIN_NAME ? IDENTIFIED BY ?"); err == nil {
		t.Fatal("tenant admin prepared a system account creation")
	}
	execSQL(t, a, "CREATE DATABASE private_a")
	if _, err := b.Exec("USE private_a"); err == nil {
		t.Fatal("other account used private database")
	}
	a.Close()
	b.Close()
	system.Close()
	stop()

	addr, stop = start()
	defer stop()
	a = connect(addr, "alpha:admin", "synthetic-a", "private_a")
	defer a.Close()
	roleAdmin := connect(addr, "alpha:admin:accountadmin", "synthetic-a", "default")
	defer roleAdmin.Close()
	var one int
	if err := roleAdmin.QueryRow("SELECT 1").Scan(&one); err != nil || one != 1 {
		t.Fatalf("explicit administrator before deletion: %d %v", one, err)
	}
	var current string
	if err := a.QueryRow("SELECT DATABASE()").Scan(&current); err != nil || current != "private_a" {
		t.Fatalf("authenticated initial database after restart: %q %v", current, err)
	}
	execSQL(t, a, "USE default")
	var value int
	if err := a.QueryRow("SELECT n FROM sample WHERE id=1").Scan(&value); err != nil || value != 20 {
		t.Fatalf("account data after restart: %d %v", value, err)
	}

	system = connect(addr, "fixture", "fixture-only", "default")
	defer system.Close()
	var comment string
	if err := system.QueryRow("SELECT comments FROM mo_catalog.mo_account WHERE account_name='alpha'").Scan(&comment); err != nil || comment != "团队's data" {
		t.Fatalf("account comment after restart: %q %v", comment, err)
	}
	execSQL(t, system, "DROP ACCOUNT alpha")
	if err := a.QueryRow("SELECT 1").Scan(&value); err == nil {
		t.Fatal("deleted account retained access on an existing connection")
	}
	if err := roleAdmin.QueryRow("SELECT 1").Scan(&value); err == nil {
		t.Fatal("deleted account retained access on an explicit administrator connection")
	}
	oldLogin := connect(addr, "alpha:admin", "synthetic-a", "default")
	if err := oldLogin.Ping(); err == nil {
		t.Fatal("deleted account could reconnect")
	}
	oldLogin.Close()
	execSQL(t, system, "CREATE ACCOUNT alpha ADMIN_NAME 'admin' IDENTIFIED BY 'synthetic-new'")
	replacement := connect(addr, "alpha:admin", "synthetic-new", "default")
	defer replacement.Close()
	if err := replacement.QueryRow("SELECT n FROM sample").Scan(&value); err == nil {
		t.Fatal("recreated account saw the deleted account's table")
	}
	if err := a.QueryRow("SELECT 1").Scan(&value); err == nil {
		t.Fatal("old session revived after account recreation")
	}
	if err := roleAdmin.QueryRow("SELECT 1").Scan(&value); err == nil {
		t.Fatal("old explicit administrator session revived after account recreation")
	}
}

func TestBootstrapIdentityCannotCollideWithTenant(t *testing.T) {
	engine, err := kernel.Open(t.TempDir())
	if err != nil {
		t.Fatal(err)
	}
	defer engine.Close()
	listener, err := net.Listen("tcp", "127.0.0.1:0")
	if err != nil {
		t.Fatal(err)
	}
	defer listener.Close()
	if err := Serve(context.Background(), listener, engine, "tenant:admin", "synthetic", DefaultMaxConnections); err == nil {
		t.Fatal("ambiguous bootstrap identity accepted")
	}
}
