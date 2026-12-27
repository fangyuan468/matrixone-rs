package gateway

import (
	"bytes"
	"testing"

	"github.com/go-mysql-org/go-mysql/client"
	"github.com/go-mysql-org/go-mysql/mysql"
)

func expectRoleIDs(t *testing.T, execute func(string, ...any) (*mysql.Result, error), query string, want ...int) []byte {
	t.Helper()
	result, err := execute(query)
	if err != nil {
		t.Fatalf("%s: %v", query, err)
	}
	defer result.Close()
	if result.ColumnNumber() != 1 || result.RowNumber() != len(want) {
		t.Fatalf("%s: columns=%d rows=%d, want 1 column and %d rows", query, result.ColumnNumber(), result.RowNumber(), len(want))
	}
	field := result.Fields[0]
	if string(field.Name) != "id" || field.Type != mysql.MYSQL_TYPE_LONG || field.Flag&mysql.UNSIGNED_FLAG != 0 {
		t.Fatalf("%s: unexpected id metadata %q type=%d flags=%#x", query, field.Name, field.Type, field.Flag)
	}
	for i, wantID := range want {
		if got, err := result.GetInt(i, 0); err != nil || got != int64(wantID) {
			t.Fatalf("%s row %d: id=%d, want %d (%v)", query, i, got, wantID, err)
		}
	}
	return bytes.Clone(field.Dump())
}

func expectRoleHint(t *testing.T, conn *client.Conn, want int64) {
	t.Helper()
	result, err := conn.Execute("SELECT @@enable_remap_hint")
	if err != nil {
		t.Fatal(err)
	}
	defer result.Close()
	if got, err := result.GetInt(0, 0); err != nil || got != want {
		t.Fatalf("enable_remap_hint=%d, want %d (%v)", got, want, err)
	}
}

func TestRoleReselectionAndRulesMySQL(t *testing.T) {
	addr := longDataServer(t)
	admin := joinClient(t, addr, "fixture", "fixture-only", "default")
	for _, query := range []string{
		"CREATE TABLE metrics(id INT PRIMARY KEY,label VARCHAR(12))",
		"INSERT INTO metrics VALUES(1,'alpha'),(2,'beta')",
		"CREATE TABLE auxiliary(id INT PRIMARY KEY)",
		"INSERT INTO auxiliary VALUES(7)",
		"CREATE ROLE local_reader, extra_reader, ungranted",
		"CREATE USER accountadmin IDENTIFIED BY 'synthetic-reader' DEFAULT ROLE local_reader",
		"GRANT extra_reader TO accountadmin",
		"GRANT SELECT ON TABLE default.metrics TO local_reader",
		"GRANT SELECT ON TABLE default.auxiliary TO extra_reader",
		`ALTER ROLE local_reader ADD RULE "SELECT id FROM default.metrics WHERE id=1" ON TABLE default.metrics`,
	} {
		joinExec(t, admin, query)
	}
	rule, err := admin.Execute("SELECT role_id,rule_name,rule FROM mo_catalog.mo_role_rule")
	if err != nil {
		t.Fatal(err)
	}
	defer rule.Close()
	if rule.ColumnNumber() != 3 || rule.RowNumber() != 1 {
		t.Fatalf("role rule catalog: %d columns, %d rows", rule.ColumnNumber(), rule.RowNumber())
	}
	for column, want := range []string{"default.metrics", "SELECT id FROM default.metrics WHERE id=1"} {
		got, err := rule.GetString(0, column+1)
		if err != nil || got != want {
			t.Fatalf("role rule catalog value = %q, want %q (%v)", got, want, err)
		}
	}
	member := joinClient(t, addr, "sys:accountadmin", "synthetic-reader", "")
	other := joinClient(t, addr, "sys:accountadmin", "synthetic-reader", "")
	expectRolePrepareRejected(t, member, "SET ROLE local_reader")
	expectRoleHint(t, member, 0)
	const metricIDs = "SELECT id FROM default.metrics ORDER BY id"
	const auxIDs = "SELECT id FROM default.auxiliary"
	const label = "SELECT label FROM default.metrics"
	expectRoleIDs(t, member.Execute, metricIDs, 1, 2)
	joinExec(t, member, "SET enable_remap_hint=1")
	expectRoleHint(t, member, 1)
	expectRoleHint(t, other, 0)

	joinExec(t, member, "SET SECONDARY ROLE ALL")
	for _, name := range []string{"moadmin", "accountadmin", "ungranted", "missing_role"} {
		_, err := member.Execute("SET ROLE " + name)
		expectRoleError(t, name, err, 20101, "HY000")
		expectRole(t, member, "local_reader")
		expectRoleIDs(t, member.Execute, auxIDs, 7)
	}
	joinExec(t, member, "SET ROLE local_reader")
	_, err = member.Execute(auxIDs)
	expectRoleError(t, "secondary grant after reselect", err, 20101, "HY000")
	expectRoleIDs(t, other.Execute, metricIDs, 1, 2)

	textMetadata := expectRoleIDs(t, member.Execute, metricIDs, 1)
	_, err = member.Execute(label)
	expectRoleError(t, "COM_QUERY hidden column", err, 20301, "HY000")
	joinExec(t, member, "PREPARE role_read FROM '"+metricIDs+"'")
	sqlMetadata := expectRoleIDs(t, member.Execute, "EXECUTE role_read", 1)
	_, err = member.Execute("PREPARE hidden_column FROM '" + label + "'")
	if err == nil {
		joinExec(t, member, "EXECUTE hidden_column")
		t.Fatal("SQL PREPARE accepted hidden column")
	}
	expectRoleError(t, "SQL PREPARE hidden column", err, 20301, "HY000")
	binary, err := member.Prepare(metricIDs)
	if err != nil {
		t.Fatal(err)
	}
	defer binary.Close()
	if binary.ParamNum() != 0 || binary.ColumnNum() != 1 {
		t.Fatalf("COM_STMT_PREPARE metadata: params=%d columns=%d", binary.ParamNum(), binary.ColumnNum())
	}
	runBinary := func(string, ...any) (*mysql.Result, error) { return binary.Execute() }
	binaryMetadata := expectRoleIDs(t, runBinary, metricIDs, 1)
	if !bytes.Equal(textMetadata, sqlMetadata) || !bytes.Equal(textMetadata, binaryMetadata) {
		t.Fatalf("id metadata differs: query=%x SQL PREPARE=%x COM_STMT_EXECUTE=%x", textMetadata, sqlMetadata, binaryMetadata)
	}
	binaryLabel, err := member.Prepare(label)
	if err == nil {
		defer binaryLabel.Close()
		result, execErr := binaryLabel.Execute()
		if result != nil {
			result.Close()
		}
		t.Fatalf("COM_STMT_PREPARE accepted hidden column, execution returned %v", execErr)
	}
	expectRoleError(t, "COM_STMT_PREPARE hidden column", err, 20301, "HY000")

	joinExec(t, member, "SET enable_remap_hint=0")
	expectRoleHint(t, member, 0)
	expectRoleIDs(t, member.Execute, metricIDs, 1, 2)
	expectRoleIDs(t, member.Execute, "EXECUTE role_read", 1, 2)
	expectRoleIDs(t, runBinary, metricIDs, 1, 2)
	joinExec(t, member, "DEALLOCATE PREPARE role_read")
	joinExec(t, admin, "REVOKE local_reader FROM accountadmin")
	_, err = member.Execute("SET ROLE local_reader")
	expectRoleError(t, "reselecting revoked current role", err, 20101, "HY000")
	joinExec(t, member, "SET ROLE extra_reader")
	expectRole(t, member, "extra_reader")
	expectRoleIDs(t, member.Execute, auxIDs, 7)
	_, err = member.Execute(metricIDs)
	expectRoleError(t, "read with revoked role", err, 20101, "HY000")
	_, err = runBinary(metricIDs)
	expectRoleError(t, "COM_STMT_EXECUTE with revoked role", err, 20101, "HY000")
}
