package gateway

import (
	"errors"
	"strings"
	"testing"

	"github.com/go-mysql-org/go-mysql/client"
	"github.com/go-mysql-org/go-mysql/mysql"
)

func expectRoleError(t *testing.T, stage string, err error, code uint16, state string) {
	t.Helper()
	var actual *mysql.MyError
	if !errors.As(err, &actual) || actual.Code != code || actual.State != state {
		t.Fatalf("%s: got %v, want %d/%s", stage, err, code, state)
	}
}

func expectRole(t *testing.T, conn *client.Conn, want string) {
	t.Helper()
	result, err := conn.Execute("SELECT current_role()")
	if err != nil {
		t.Fatal(err)
	}
	defer result.Close()
	got, err := result.GetString(0, 0)
	if err != nil || got != want {
		t.Fatalf("current role = %q, want %q (%v)", got, want, err)
	}
}

func expectRolePrepareRejected(t *testing.T, conn *client.Conn, command string) {
	t.Helper()
	result, err := conn.Execute("PREPARE switch_role FROM '" + command + "'")
	if err == nil {
		result.Close()
		joinExec(t, conn, "EXECUTE switch_role")
		t.Fatal("SQL PREPARE accepted SET ROLE")
	}
	expectRoleError(t, "SQL PREPARE", err, 1235, "0A000")
	stmt, err := conn.Prepare(command)
	if err == nil {
		defer stmt.Close()
		result, execErr := stmt.Execute()
		if result != nil {
			result.Close()
		}
		t.Fatalf("COM_STMT_PREPARE accepted SET ROLE, execution returned %v", execErr)
	}
	expectRoleError(t, "COM_STMT_PREPARE", err, 1235, "0A000")
}

func TestInitialAdministratorRoleReselection(t *testing.T) {
	addr := longDataServer(t)
	system := joinClient(t, addr, "sys:fixture:moadmin", "fixture-only", "default")
	joinExec(t, system, "CREATE ACCOUNT west ADMIN_NAME owner IDENTIFIED BY 'synthetic-owner'")
	tenant := joinClient(t, addr, "west:owner:accountadmin", "synthetic-owner", "default")
	joinExec(t, system, "CREATE ROLE system_only")
	joinExec(t, tenant, "CREATE ROLE tenant_only")
	for _, tc := range []struct {
		conn                                    *client.Conn
		role, other, foreignRole, ungrantedRole string
	}{
		{system, "moadmin", "accountadmin", "tenant_only", "system_only"},
		{tenant, "accountadmin", "moadmin", "system_only", "tenant_only"},
	} {
		t.Run(tc.role, func(t *testing.T) {
			expectRole(t, tc.conn, tc.role)
			joinExec(t, tc.conn, "CREATE TABLE scoped(id INT PRIMARY KEY)")
			for _, name := range []string{
				tc.role, strings.ToUpper(tc.role), "`" + strings.ToUpper(tc.role) + "`",
				"'" + strings.ToUpper(tc.role) + "'", "\"" + strings.ToUpper(tc.role) + "\"",
			} {
				joinExec(t, tc.conn, "SET ROLE "+name)
				expectRole(t, tc.conn, tc.role)
			}
			for _, name := range []string{tc.other, tc.foreignRole, tc.ungrantedRole, "missing_role"} {
				_, err := tc.conn.Execute("SET ROLE " + name)
				expectRoleError(t, name, err, 20101, "HY000")
				expectRole(t, tc.conn, tc.role)
			}
			for _, query := range []string{
				"SET ROLE public", "SET ROLE " + tc.role + ",public",
				"SET ROLE " + tc.role + " /* option */", "SET SECONDARY ROLE ALL", "SET SECONDARY ROLE NONE",
			} {
				_, err := tc.conn.Execute(query)
				expectRoleError(t, query, err, 1235, "0A000")
				expectRole(t, tc.conn, tc.role)
			}
			expectRolePrepareRejected(t, tc.conn, "SET ROLE "+tc.role)
			joinExec(t, tc.conn, "BEGIN")
			joinExec(t, tc.conn, "INSERT INTO scoped VALUES(1)")
			_, err := tc.conn.Execute("SET ROLE " + tc.role)
			expectRoleError(t, "SET ROLE in transaction", err, 1235, "0A000")
			expectRole(t, tc.conn, tc.role)
			expectRoleIDs(t, tc.conn.Execute, "SELECT id FROM scoped", 1)
			joinExec(t, tc.conn, "ROLLBACK")
			expectRoleIDs(t, tc.conn.Execute, "SELECT id FROM scoped")
			joinExec(t, tc.conn, "INSERT INTO scoped VALUES(2)")
			expectRoleIDs(t, tc.conn.Execute, "SELECT id FROM scoped", 2)
		})
	}

	joinExec(t, tenant, "GRANT tenant_only TO owner")
	_, err := tenant.Execute("SET ROLE tenant_only")
	expectRoleError(t, "administrator selecting granted custom role", err, 1235, "0A000")
	expectRole(t, tenant, "accountadmin")
	restricted := joinClient(t, addr, "west:owner:tenant_only", "synthetic-owner", "")
	joinExec(t, restricted, "SET ROLE tenant_only")
	_, err = restricted.Execute("SET ROLE accountadmin")
	expectRoleError(t, "restricted administrator selecting accountadmin", err, 20101, "HY000")
	_, err = restricted.Execute("SELECT id FROM default.scoped")
	expectRoleError(t, "restricted administrator reading scoped table", err, 20101, "HY000")
	expectRole(t, restricted, "tenant_only")
	joinExec(t, tenant, "REVOKE tenant_only FROM owner")
	_, err = tenant.Execute("SET ROLE tenant_only")
	expectRoleError(t, "administrator selecting revoked role", err, 20101, "HY000")
	joinExec(t, system, "DROP ACCOUNT west")
	_, err = tenant.Execute("SET ROLE accountadmin")
	expectRoleError(t, "stale tenant administrator", err, 1045, "28000")
	expectRole(t, system, "moadmin")
	expectRoleIDs(t, system.Execute, "SELECT id FROM scoped", 2)
}
