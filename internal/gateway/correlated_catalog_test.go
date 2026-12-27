package gateway

import (
	"errors"
	"reflect"
	"strings"
	"testing"

	"github.com/go-mysql-org/go-mysql/client"
	"github.com/go-mysql-org/go-mysql/mysql"
)

func TestCorrelatedCatalogOverMySQL(t *testing.T) {
	address := longDataServer(t)
	system := joinClient(t, address, "fixture", "fixture-only", "default")
	for _, name := range []string{"catalog_a", "catalog_b"} {
		joinExec(t, system, "CREATE ACCOUNT "+name+" ADMIN_NAME 'admin' IDENTIFIED BY 'synthetic'")
	}
	admin := joinClient(t, address, "catalog_a:admin", "synthetic", "default")
	other := joinClient(t, address, "catalog_b:admin", "synthetic", "default")
	for _, q := range []string{
		"CREATE DATABASE objects",
		"CREATE DATABASE alternate",
		"CREATE TABLE objects.shared(id INT)",
		"CREATE VIEW alternate.shared AS SELECT id FROM objects.shared",
		"CREATE TABLE routes(id INT, name VARCHAR(24), enabled INT)",
		"INSERT INTO routes VALUES(1,'objects',1),(2,'alternate',1),(3,'objects',NULL)",
		"CREATE TABLE requests(id INT PRIMARY KEY, db INT, name VARCHAR(24), meta JSON, v BIGINT)",
		"INSERT INTO requests VALUES(1,1,'shared','{\"type\":\"VIEW\"}',9223372036854775807),(2,2,'shared','{\"type\":\"BASE TABLE\"}',0),(3,1,'foreign_only','{\"type\":\"VIEW\"}',0),(4,1,NULL,NULL,0),(5,3,'shared',NULL,0),(6,1,'later',NULL,0)",
		"CREATE ROLE catalog_reader",
		"CREATE USER reader IDENTIFIED BY 'synthetic' DEFAULT ROLE catalog_reader",
		"SET view_security_type='INVOKER'",
		"CREATE VIEW request_view AS SELECT id,db,name,meta,v FROM requests",
		"GRANT SELECT ON VIEW default.request_view TO catalog_reader",
		"GRANT SELECT ON TABLE default.routes TO catalog_reader",
	} {
		joinExec(t, admin, q)
	}
	for _, q := range []string{"CREATE DATABASE objects", "CREATE TABLE objects.foreign_only(id INT)"} {
		joinExec(t, other, q)
	}
	reader := joinClient(t, address, "catalog_a:reader:catalog_reader", "synthetic", "")

	rhs := "FROM default.routes d JOIN information_schema.tables x ON x.table_schema=d.name AND d.enabled=1 AND d.name NOT IN ('hidden','unused') WHERE x.table_name=r.name AND r.db=d.id"
	query := "SELECT r.id,coalesce((SELECT x.table_type " + rhs +
		"),json_unquote(json_extract(r.meta,'$.type')),'UNKNOWN') AS kind FROM default.request_view r ORDER BY r.id"
	type wireField struct {
		name           string
		typ, decimal   uint8
		flags, charset uint16
		width          uint32
	}
	fields := func(got []*mysql.Field) []wireField {
		result := make([]wireField, 0, len(got))
		for _, field := range got {
			result = append(result, wireField{string(field.Name), field.Type, field.Decimal, field.Flag, field.Charset, field.ColumnLength})
		}
		return result
	}
	check := func(r *mysql.Result, err error, want []string) []wireField {
		t.Helper()
		if err != nil {
			t.Fatal(err)
		}
		defer r.Close()
		if r.RowNumber() != len(want) || r.ColumnNumber() != 2 {
			t.Fatalf("rows %v, fields %v, want %v", r.Values, fields(r.Fields), want)
		}
		for i, kind := range want {
			id, err := r.GetInt(i, 0)
			if err != nil || id != int64(i+1) {
				t.Fatalf("row %d id %d: %v", i, id, err)
			}
			got, err := r.GetString(i, 1)
			if err != nil || got != kind {
				t.Fatalf("row %d kind %q, want %q: %v", i, got, kind, err)
			}
		}
		return fields(r.Fields)
	}
	prepareSQL := func(c *client.Conn, q string) {
		t.Helper()
		joinExec(t, c, "PREPARE probe FROM '"+strings.ReplaceAll(q, "'", "''")+"'")
	}
	requireMetadata := func(got, want []wireField) {
		t.Helper()
		if !reflect.DeepEqual(got, want) {
			t.Fatalf("metadata got %+v, want %+v", got, want)
		}
	}
	threeEntries := func(c *client.Conn, q string, want []string) {
		t.Helper()
		r, err := c.Execute(q)
		wantFields := check(r, err, want)
		if wantFields[0].name != "id" || wantFields[0].typ != mysql.MYSQL_TYPE_LONG ||
			wantFields[1].name != "kind" || wantFields[1].typ != mysql.MYSQL_TYPE_BLOB ||
			wantFields[1].charset != 33 || wantFields[1].width != ^uint32(0) {
			t.Fatalf("unexpected field definitions %+v", wantFields)
		}
		prepareSQL(c, q)
		r, err = c.Execute("EXECUTE probe")
		requireMetadata(check(r, err, want), wantFields)
		joinExec(t, c, "DEALLOCATE PREPARE probe")
		stmt, err := c.Prepare(q)
		if err != nil {
			t.Fatal(err)
		}
		defer stmt.Close()
		described, err := stmt.GetColumnFields()
		if err != nil {
			t.Fatal(err)
		}
		requireMetadata(fields(described), wantFields)
		r, err = stmt.Execute()
		requireMetadata(check(r, err, want), wantFields)
	}

	expected := []string{"BASE TABLE", "VIEW", "VIEW", "UNKNOWN", "UNKNOWN", "UNKNOWN"}
	checkError := func(err error, code uint16, state string, detail ...string) {
		t.Helper()
		var wire *mysql.MyError
		if !errors.As(err, &wire) || wire.Code != code || wire.State != state {
			t.Fatalf("got %v, want %d/%s", err, code, state)
		}
		for _, expected := range detail {
			if !strings.Contains(wire.Message, expected) {
				t.Fatalf("error %q omits %q", wire.Message, expected)
			}
		}
	}
	_, err := reader.Execute(query)
	checkError(err, 20101, "HY000")
	joinExec(t, admin, "GRANT SELECT ON TABLE default.requests TO catalog_reader")
	threeEntries(reader, query, expected)
	restricted := strings.Replace(query,
		"JOIN information_schema.tables x ON x.table_schema=d.name",
		"JOIN mo_catalog.mo_database m ON m.datname=d.name AND m.account_id=current_account_id() "+
			"JOIN information_schema.tables x ON x.table_schema=m.datname", 1)
	_, err = reader.Execute(restricted)
	checkError(err, 20101, "HY000")
	joinExec(t, admin, "GRANT SELECT ON TABLE mo_catalog.* TO catalog_reader")
	threeEntries(reader, restricted, expected)
	catalogStmt, err := reader.Prepare(restricted)
	if err != nil {
		t.Fatal(err)
	}
	defer catalogStmt.Close()
	prepareSQL(reader, restricted)
	joinExec(t, admin, "REVOKE SELECT ON TABLE mo_catalog.* FROM catalog_reader")
	_, err = reader.Execute(restricted)
	checkError(err, 20101, "HY000")
	_, err = reader.Execute("EXECUTE probe")
	checkError(err, 20101, "HY000")
	_, err = catalogStmt.Execute()
	checkError(err, 20101, "HY000")
	joinExec(t, reader, "DEALLOCATE PREPARE probe")

	revoked, err := reader.Prepare(query)
	if err != nil {
		t.Fatal(err)
	}
	defer revoked.Close()
	prepareSQL(reader, query)
	joinExec(t, admin, "REVOKE SELECT ON TABLE default.routes FROM catalog_reader")
	_, err = reader.Execute(query)
	checkError(err, 20101, "HY000")
	_, err = reader.Execute("EXECUTE probe")
	checkError(err, 20101, "HY000")
	_, err = revoked.Execute()
	checkError(err, 20101, "HY000")
	joinExec(t, reader, "DEALLOCATE PREPARE probe")
	joinExec(t, admin, "GRANT SELECT ON TABLE default.routes TO catalog_reader")
	joinExec(t, admin, "REVOKE SELECT ON VIEW default.request_view FROM catalog_reader")
	_, err = reader.Execute(query)
	checkError(err, 20101, "HY000")

	withTable := append([]string(nil), expected...)
	withTable[5] = "BASE TABLE"
	joinExec(t, admin, "BEGIN")
	joinExec(t, admin, "CREATE TABLE objects.later(id INT)")
	threeEntries(admin, query, withTable)
	joinExec(t, admin, "ROLLBACK")
	threeEntries(admin, query, expected)

	overflow := "SELECT (SELECT r.v+r.id " + rhs + ") AS value FROM default.request_view r WHERE r.id=1"
	skipped := "SELECT CASE WHEN r.id=1 THEN 7 ELSE (SELECT r.v+r.id " + rhs +
		") END AS value FROM default.request_view r WHERE r.id=1"
	r, err := admin.Execute(skipped)
	if err != nil {
		t.Fatal(err)
	}
	got, err := r.GetInt(0, 0)
	r.Close()
	if err != nil || got != 7 {
		t.Fatalf("guarded projection got %d: %v", got, err)
	}
	_, err = admin.Execute(overflow)
	checkError(err, 1264, "22003")
	prepareSQL(admin, overflow)
	_, err = admin.Execute("EXECUTE probe")
	checkError(err, 1264, "22003")
	joinExec(t, admin, "DEALLOCATE PREPARE probe")
	overflowStmt, err := admin.Prepare(overflow)
	if err != nil {
		t.Fatal(err)
	}
	defer overflowStmt.Close()
	_, err = overflowStmt.Execute()
	checkError(err, 1264, "22003")

	joinExec(t, admin, "INSERT INTO routes VALUES(1,'objects',1)")
	_, err = admin.Execute(query)
	checkError(err, 20101, "HY000", "scalar subquery returns more than 1 row")
	prepareSQL(admin, query)
	_, err = admin.Execute("EXECUTE probe")
	checkError(err, 20101, "HY000", "scalar subquery returns more than 1 row")
	joinExec(t, admin, "DEALLOCATE PREPARE probe")
	stmt, err := admin.Prepare(query)
	if err != nil {
		t.Fatal(err)
	}
	defer stmt.Close()
	_, err = stmt.Execute()
	checkError(err, 20101, "HY000", "scalar subquery returns more than 1 row")
}
