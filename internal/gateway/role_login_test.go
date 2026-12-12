package gateway

import (
	"context"
	"database/sql"
	"errors"
	"net"
	"testing"
	"time"

	"github.com/fangyuan468/matrixone-rs/internal/kernel"
	driver "github.com/go-sql-driver/mysql"
)

func TestRoleLoginAndLiveRevocation(t *testing.T) {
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
	t.Cleanup(func() {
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
	connect := func(user, password, database string) *sql.DB {
		t.Helper()
		config := driver.NewConfig()
		config.Net, config.Addr = "tcp", listener.Addr().String()
		config.User, config.Passwd, config.DBName = user, password, database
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
	system := connect("fixture", "fixture-only", "default")
	execSQL(t, system, "CREATE ACCOUNT a ADMIN_NAME admin IDENTIFIED BY 'synthetic-admin'")
	admin := connect("a:admin", "synthetic-admin", "default")
	execSQL(t, admin, "CREATE ROLE r1")
	execSQL(t, admin, "CREATE ROLE r2")
	execSQL(t, admin, "CREATE USER member IDENTIFIED BY 'synthetic-user' DEFAULT ROLE r1")
	for _, tc := range []struct{ login, missing string }{
		{"a#missing_member#r1", "user missing_member"},
		{"a:member:absent_role", "role absent_role"},
		{"absent_tenant:member", "tenant absent_tenant"},
	} {
		err := connect(tc.login, "synthetic-user", "").Ping()
		var serverErr *driver.MySQLError
		if !errors.As(err, &serverErr) || serverErr.Number != 20101 ||
			string(serverErr.SQLState[:]) != "HY000" || serverErr.Message != "internal error: there is no "+tc.missing {
			t.Fatalf("login %s: unexpected diagnostic %v", tc.login, err)
		}
	}
	execSQL(t, admin, "CREATE TABLE private_t(id INT)")
	execSQL(t, admin, "INSERT INTO private_t VALUES (42)")
	// The tenant administrator may open a restricted session for a granted
	// role. Both the handshake and subsequent statements use that role.
	execSQL(t, admin, "GRANT r2 TO admin")
	restricted := connect("a%3Aadmin%3Ar2", "synthetic-admin", "")
	execSQL(t, restricted, "/* cloud_nonuser */ SET ROLE `r2`")
	execSQL(t, restricted, "/* cloud_nonuser */ SET enable_remap_hint = 1")
	if _, err := restricted.Exec("/* cloud_user */ SET ROLE r1"); err == nil {
		t.Fatal("source tag allowed selecting an ungranted role")
	}
	var currentRole string
	if err := restricted.QueryRow("SELECT CURRENT_ROLE()").Scan(&currentRole); err != nil || currentRole != "r2" {
		t.Fatalf("explicit administrator role: %q %v", currentRole, err)
	}
	if _, err := restricted.Exec("SELECT id FROM default.private_t"); err == nil {
		t.Fatal("restricted role could read a table without its grant")
	}
	execSQL(t, admin, "GRANT SELECT ON TABLE default.private_t TO r2")
	var restrictedValue int
	if err := restricted.QueryRow("SELECT id FROM default.private_t").Scan(&restrictedValue); err != nil || restrictedValue != 42 {
		t.Fatalf("read using granted role: %d %v", restrictedValue, err)
	}
	execSQL(t, admin, "REVOKE r2 FROM admin")
	if err := restricted.QueryRow("SELECT id FROM default.private_t").Scan(&restrictedValue); err == nil {
		t.Fatal("revoked role could still read the table")
	}
	if err := connect("a:admin:r2", "synthetic-admin", "").Ping(); err == nil {
		t.Fatal("revoked administrator role could reconnect")
	}
	if err := connect("a:admin:public", "synthetic-admin", "").QueryRow("SELECT CURRENT_ROLE()").Scan(&currentRole); err != nil || currentRole != "public" {
		t.Fatalf("explicit public role: %q %v", currentRole, err)
	}
	for _, username := range []string{"a:member", "a:member:r1", "a#member#r1"} {
		db := connect(username, "synthetic-user", "")
		var value int
		if err := db.QueryRow("SELECT 1").Scan(&value); err != nil || value != 1 {
			t.Fatalf("login %s: value=%d error=%v", username, value, err)
		}
	}
	for _, tc := range []struct{ user, password string }{
		{"a:member:r2", "synthetic-user"}, {"a:member:r1", "wrong"},
		{"a:missing:r1", "synthetic-user"}, {"missing:member:r1", "synthetic-user"},
		{"a:member:accountadmin", "synthetic-user"},
	} {
		if err := connect(tc.user, tc.password, "").Ping(); err == nil {
			t.Fatalf("unexpected login: %s", tc.user)
		}
	}
	err = connect("a:member:r2", "synthetic-user", "").Ping()
	var mysqlErr *driver.MySQLError
	if !errors.As(err, &mysqlErr) || mysqlErr.Number != 20101 {
		t.Fatalf("ungranted role login returned %v", err)
	}
	member := connect("a:member:r1", "synthetic-user", "")
	cteQuery := "WITH hidden AS (SELECT id FROM default.private_t) SELECT 1"
	var cteValue int
	if err := member.QueryRow(cteQuery).Scan(&cteValue); err == nil {
		t.Fatal("unreferenced CTE bypassed SELECT permission")
	}
	if statement, err := member.Prepare(cteQuery); err == nil {
		statement.Close()
		t.Fatal("unreferenced CTE bypassed prepare permission")
	}
	execSQL(t, admin, "GRANT SELECT ON TABLE default.private_t TO r1")
	preparedCTE, err := member.Prepare(cteQuery)
	if err != nil {
		t.Fatal(err)
	}
	if err := preparedCTE.QueryRow().Scan(&cteValue); err != nil || cteValue != 1 {
		t.Fatalf("authorized CTE: value=%d error=%v", cteValue, err)
	}
	execSQL(t, admin, "REVOKE SELECT ON TABLE default.private_t FROM r1")
	if err := preparedCTE.QueryRow().Scan(&cteValue); err == nil {
		t.Fatal("prepared CTE bypassed permission revocation")
	}
	preparedCTE.Close()
	// The virtual user catalog reads the same tenant-scoped identity and lock
	// records as authentication, and checks grants on every execution.
	execSQL(t, system, "CREATE ACCOUNT b ADMIN_NAME admin IDENTIFIED BY 'synthetic-admin'")
	otherAdmin := connect("b:admin", "synthetic-admin", "")
	for _, db := range []*sql.DB{admin, otherAdmin} {
		execSQL(t, db, "CREATE USER overlap IDENTIFIED BY 'synthetic-user'")
	}
	execSQL(t, admin, "ALTER USER overlap LOCK")
	for _, tc := range []struct {
		db     *sql.DB
		status string
	}{{admin, "forbid"}, {otherAdmin, "unlock"}} {
		var name, status string
		err := tc.db.QueryRow("SELECT user_name,status FROM mo_catalog.mo_user WHERE user_name='overlap'").Scan(&name, &status)
		if err != nil || name != "overlap" || status != tc.status {
			t.Fatalf("tenant catalog: %s %s %v", name, status, err)
		}
	}
	var name, status string
	if err := system.QueryRow("SELECT user_name,status FROM mo_catalog.mo_user WHERE user_name='overlap'").Scan(&name, &status); !errors.Is(err, sql.ErrNoRows) {
		t.Fatalf("system tenant saw another tenant's user: %v", err)
	}
	userQuery := "SELECT user_name,status FROM mo_catalog.mo_user WHERE user_name=?"
	if err := member.QueryRow(userQuery, "member").Scan(&name, &status); err == nil {
		t.Fatal("catalog read without SELECT succeeded")
	}
	execSQL(t, admin, "GRANT CONNECT ON ACCOUNT * TO r1")
	execSQL(t, admin, "GRANT SELECT ON TABLE mo_catalog.mo_user TO r1")
	preparedCatalog, err := member.Prepare(userQuery)
	if err != nil {
		t.Fatal(err)
	}
	if err := preparedCatalog.QueryRow("member").Scan(&name, &status); err != nil || name != "member" || status != "unlock" {
		t.Fatalf("granted catalog read: %s %s %v", name, status, err)
	}
	execSQL(t, admin, "REVOKE SELECT ON TABLE mo_catalog.mo_user FROM r1")
	if err := preparedCatalog.QueryRow("member").Scan(&name, &status); err == nil {
		t.Fatal("prepared catalog query bypassed revocation")
	}
	preparedCatalog.Close()
	execSQL(t, admin, "CREATE ROLE catalog_private")
	roleQuery := "SELECT role_name FROM mo_catalog.mo_role WHERE role_name='catalog_private'"
	if err := admin.QueryRow(roleQuery).Scan(&name); err != nil || name != "catalog_private" {
		t.Fatalf("tenant role projection: %s %v", name, err)
	}
	if err := otherAdmin.QueryRow(roleQuery).Scan(&name); !errors.Is(err, sql.ErrNoRows) {
		t.Fatalf("other tenant saw private role: %v", err)
	}
	if err := member.QueryRow(roleQuery).Scan(&name); err == nil {
		t.Fatal("role catalog read without SELECT succeeded")
	}
	execSQL(t, admin, "GRANT SELECT ON TABLE mo_catalog.mo_role TO r1")
	preparedRole, err := member.Prepare(roleQuery)
	if err != nil {
		t.Fatal(err)
	}
	if err := preparedRole.QueryRow().Scan(&name); err != nil || name != "catalog_private" {
		t.Fatalf("granted role catalog read: %s %v", name, err)
	}
	execSQL(t, admin, "REVOKE SELECT ON TABLE mo_catalog.mo_role FROM r1")
	if err := preparedRole.QueryRow().Scan(&name); err == nil {
		t.Fatal("prepared role catalog query bypassed revocation")
	}
	preparedRole.Close()
	if err := system.QueryRow("SELECT account_name FROM mo_catalog.mo_account WHERE account_name='a'").Scan(&name); err != nil || name != "a" {
		t.Fatalf("system account projection: %s %v", name, err)
	}
	for _, db := range []*sql.DB{admin, member} {
		var mysqlErr *driver.MySQLError
		err := db.QueryRow("SELECT account_name FROM mo_catalog.mo_account WHERE account_name='b'").Scan(&name)
		if !errors.As(err, &mysqlErr) || mysqlErr.Number != 1064 {
			t.Fatalf("tenant accessed system account catalog: %v", err)
		}
	}
	if _, err := admin.Exec("GRANT SELECT ON TABLE mo_catalog.mo_account TO r1"); err == nil {
		t.Fatal("tenant granted access to system account catalog")
	}
	execSQL(t, admin, "REVOKE CONNECT ON ACCOUNT * FROM r1")
	for _, query := range []string{
		"SELECT * FROM mo_catalog.mo_user",
		"SELECT * FROM mo_catalog.mo_role",
		"SELECT * FROM mo_catalog.mo_account",
		"SELECT authentication_string FROM mo_catalog.mo_user",
		"DESCRIBE mo_catalog.mo_user",
	} {
		if _, err := admin.Exec(query); err == nil {
			t.Fatalf("incomplete system catalog query succeeded: %s", query)
		}
	}
	for _, query := range []string{
		"CREATE TABLE mo_catalog.denied(id INT)",
		"UPDATE mo_catalog.mo_user SET status='unlock' WHERE user_name='overlap'",
		"DELETE FROM mo_catalog.mo_user WHERE user_name='overlap'",
		"TRUNCATE TABLE mo_catalog.mo_user",
		"DROP TABLE mo_catalog.mo_user",
		"DROP DATABASE mo_catalog",
	} {
		_, err := admin.Exec(query)
		var mysqlErr *driver.MySQLError
		if !errors.As(err, &mysqlErr) || mysqlErr.Number != 20101 {
			t.Fatalf("system catalog write %s: %v", query, err)
		}
	}
	execSQL(t, system, "DROP ACCOUNT b")
	for _, db := range []*sql.DB{admin, member} {
		_, err := db.Exec("SELECT mo_ctl('cn','synccommit','')")
		var mysqlErr *driver.MySQLError
		if !errors.As(err, &mysqlErr) || mysqlErr.Number != 20101 {
			t.Fatalf("unauthorized control call: %v", err)
		}
	}
	for _, query := range []string{
		"SELECT id FROM default.private_t", "SELECT (SELECT id FROM default.private_t)",
		"CREATE DATABASE before_grant", "CREATE ROLE unauthorized", "USE default",
	} {
		if _, err := member.Exec(query); err == nil {
			t.Fatalf("unauthorized success: %s", query)
		}
	}
	execSQL(t, admin, "GRANT CREATE DATABASE ON ACCOUNT * TO r1")
	stmt, err := member.Prepare("CREATE DATABASE prepared_db")
	if err != nil {
		t.Fatal(err)
	}
	defer stmt.Close()
	execSQL(t, member, "PREPARE sql_p FROM 'CREATE DATABASE sql_prepared_db'")
	execSQL(t, member, "CREATE DATABASE granted_db")
	execSQL(t, admin, "REVOKE CREATE DATABASE ON ACCOUNT * FROM r1")
	if _, err := member.Exec("CREATE DATABASE revoked_db"); err == nil {
		t.Fatal("revoked privilege retained")
	}
	if _, err := stmt.Exec(); err == nil {
		t.Fatal("binary prepared statement bypassed revocation")
	}
	if _, err := member.Exec("EXECUTE sql_p"); err == nil {
		t.Fatal("SQL prepared statement bypassed revocation")
	}
	execSQL(t, system, "DROP ACCOUNT a")
	if _, err := member.Exec("SELECT 1"); err == nil {
		t.Fatal("deleted account retained access")
	}
	execSQL(t, system, "CREATE ACCOUNT a ADMIN_NAME admin IDENTIFIED BY 'synthetic-new'")
	if _, err := member.Exec("SELECT 1"); err == nil {
		t.Fatal("old user revived after account recreation")
	}
}
