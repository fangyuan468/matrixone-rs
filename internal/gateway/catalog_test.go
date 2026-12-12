package gateway

import (
	"database/sql"
	"errors"
	"math"
	"reflect"
	"testing"

	"github.com/fangyuan468/matrixone-rs/internal/kernel"
	"github.com/go-mysql-org/go-mysql/mysql"
	driver "github.com/go-sql-driver/mysql"
)

func TestCatalogQueriesThroughMySQL(t *testing.T) {
	db, stop := startTestServer(t, t.TempDir())
	defer stop()
	execSQL(t, db, "CREATE TABLE items(id BIGINT PRIMARY KEY AUTO_INCREMENT,name VARCHAR(10),v VECF32(3))")

	check := func(query string) {
		t.Helper()
		rows, err := db.Query(query)
		if err != nil {
			t.Fatal(err)
		}
		defer rows.Close()
		columns, err := rows.Columns()
		if err != nil || !reflect.DeepEqual(columns, []string{"Field", "Type", "Null", "Key", "Default", "Extra", "Comment"}) {
			t.Fatalf("columns: %v %v", columns, err)
		}
		types, err := rows.ColumnTypes()
		if err != nil {
			t.Fatal(err)
		}
		for _, column := range types {
			if column.DatabaseTypeName() != "CHAR" {
				t.Fatalf("text catalog type: %s", column.DatabaseTypeName())
			}
		}
		want := [][]string{
			{"id", "BIGINT(64)", "NO", "PRI", "auto_increment"},
			{"name", "VARCHAR(10)", "YES", "", ""},
			{"v", "VECF32(3)", "YES", "", ""},
		}
		var got [][]string
		for rows.Next() {
			var field, typ, nullable, key, extra, comment string
			var def sql.NullString
			if err := rows.Scan(&field, &typ, &nullable, &key, &def, &extra, &comment); err != nil {
				t.Fatal(err)
			}
			if def.Valid || comment != "" {
				t.Fatalf("default/comment: %+v %q", def, comment)
			}
			got = append(got, []string{field, typ, nullable, key, extra})
		}
		if err := rows.Err(); err != nil || !reflect.DeepEqual(got, want) {
			t.Fatalf("%s: %v %v", query, got, err)
		}
	}
	check("DESC items")
	check("SHOW COLUMNS FROM items")
	var table, ddl string
	err := db.QueryRow("SHOW CREATE TABLE items").Scan(&table, &ddl)
	want := "CREATE TABLE `items` (\n  `id` bigint NOT NULL AUTO_INCREMENT,\n  `name` varchar(10) DEFAULT NULL,\n  `v` vecf32(3) DEFAULT NULL,\n  PRIMARY KEY (`id`)\n)"
	if err != nil || table != "items" || ddl != want {
		t.Fatalf("show create: %q %q %v", table, ddl, err)
	}
	stmt, err := db.Prepare("SHOW CREATE TABLE items")
	if err != nil {
		t.Fatal(err)
	}
	defer stmt.Close()
	if err := stmt.QueryRow().Scan(&table, &ddl); err != nil || table != "items" || ddl != want {
		t.Fatalf("prepared show create: %q %q %v", table, ddl, err)
	}
}

func TestCatalogMetadataThroughPreparedMySQL(t *testing.T) {
	db, stop := startTestServer(t, t.TempDir())
	defer stop()
	execSQL(t, db, "CREATE TABLE items(id BIGINT PRIMARY KEY,name VARCHAR(10))")
	for _, query := range []string{"DESC items", "DESCRIBE items", "EXPLAIN items"} {
		stmt, err := db.Prepare(query)
		if stmt != nil {
			_ = stmt.Close()
		}
		var sqlError *driver.MySQLError
		if !errors.As(err, &sqlError) || sqlError.Number != 1064 || string(sqlError.SQLState[:]) != "42000" {
			t.Fatalf("%s: expected reference prepare rejection, got %v", query, err)
		}
	}
	for _, tc := range []struct {
		query string
		want  []string
	}{
		{"SHOW COLUMNS FROM items", []string{"VARCHAR", "VARCHAR", "VARCHAR", "VARCHAR", "VARCHAR", "VARCHAR", "VARCHAR"}},
		{"SHOW FULL COLUMNS FROM items", []string{"VARCHAR", "VARCHAR", "TEXT", "VARCHAR", "VARCHAR", "VARCHAR", "VARCHAR", "VARCHAR", "VARCHAR"}},
		{"SHOW CREATE TABLE items", []string{"VARCHAR", "VARCHAR"}},
	} {
		stmt, err := db.Prepare(tc.query)
		if err != nil {
			t.Fatal(err)
		}
		rows, err := stmt.Query()
		if err != nil {
			t.Fatal(err)
		}
		columns, err := rows.ColumnTypes()
		if err != nil {
			t.Fatal(err)
		}
		var got []string
		for _, column := range columns {
			got = append(got, column.DatabaseTypeName())
		}
		if !reflect.DeepEqual(got, tc.want) {
			t.Fatalf("%s types: got %v, want %v", tc.query, got, tc.want)
		}
		if !rows.Next() {
			t.Fatalf("%s returned no rows: %v", tc.query, rows.Err())
		}
		values := make([]sql.NullString, len(columns))
		dest := make([]any, len(values))
		for i := range values {
			dest[i] = &values[i]
		}
		if err := rows.Scan(dest...); err != nil {
			t.Fatal(err)
		}
		if tc.query == "SHOW FULL COLUMNS FROM items" && (values[2].Valid || values[5].Valid) {
			t.Fatalf("binary catalog NULLs: %+v", values)
		}
		if err := rows.Close(); err != nil {
			t.Fatal(err)
		}
		if err := stmt.Close(); err != nil {
			t.Fatal(err)
		}
	}
}

func TestCatalogWireFieldDefinitions(t *testing.T) {
	reply := kernel.Reply{Columns: []kernel.Column{
		{Name: "Field", Kind: "catalog"},
		{Name: "Collation", Kind: "catalog_collation"},
		{Name: "Table", Kind: "varchar"},
	}}
	for _, binary := range []bool{false, true} {
		got, err := result(reply, binary)
		if err != nil {
			t.Fatal(err)
		}
		types := []uint8{mysql.MYSQL_TYPE_STRING, mysql.MYSQL_TYPE_STRING, mysql.MYSQL_TYPE_VAR_STRING}
		lengths := []uint32{0, 0, math.MaxUint32}
		if binary {
			types[0], types[1] = mysql.MYSQL_TYPE_VAR_STRING, mysql.MYSQL_TYPE_BLOB
			lengths[0], lengths[1] = math.MaxUint32, 12
		}
		for i, field := range got.Fields {
			if field.Type != types[i] || field.Charset != 33 || field.ColumnLength != lengths[i] || field.Flag != 0 || field.Decimal != 0 {
				t.Fatalf("binary=%v field=%d: %+v", binary, i, field)
			}
		}
	}
}

func TestDuplicateKeyErrorThroughMySQL(t *testing.T) {
	db, stop := startTestServer(t, t.TempDir())
	defer stop()
	execSQL(t, db, "CREATE TABLE items(k BIGINT PRIMARY KEY,v INT)")
	execSQL(t, db, "INSERT INTO items VALUES(-7,1)")
	for _, tc := range []struct{ query, message string }{
		{"INSERT INTO items VALUES(-7,2)", "Duplicate entry '-7' for key 'k'"},
		{"INSERT INTO items VALUES(2,1),(2,2)", "Duplicate entry '2' for key 'k'"},
	} {
		_, err := db.Exec(tc.query)
		var sqlError *driver.MySQLError
		if !errors.As(err, &sqlError) || sqlError.Number != 1062 || string(sqlError.SQLState[:]) != "HY000" || sqlError.Message != tc.message {
			t.Fatalf("%s: %v", tc.query, err)
		}
	}
	var count int
	rows, err := db.Query("SELECT k FROM items")
	if err != nil {
		t.Fatal(err)
	}
	for rows.Next() {
		var key int
		if err := rows.Scan(&key); err != nil || key != -7 {
			t.Fatalf("unexpected key after failed writes: %d %v", key, err)
		}
		count++
	}
	if err := rows.Err(); err != nil || count != 1 {
		t.Fatalf("rows after failed writes: %d %v", count, err)
	}
	_ = rows.Close()
}

func TestDatabaseCreateSQLThroughPreparedMySQL(t *testing.T) {
	db, stop := startTestServer(t, t.TempDir())
	defer stop()
	stmt, err := db.Prepare("CREATE DATABASE /*moi-create:prepared*/ db_source")
	if err != nil {
		t.Fatal(err)
	}
	defer stmt.Close()
	if _, err := stmt.Exec(); err != nil {
		t.Fatal(err)
	}
	var got string
	if err := db.QueryRow("SELECT dat_createsql FROM mo_catalog.mo_database WHERE datname='db_source'").Scan(&got); err != nil || got != "" {
		t.Fatalf("prepared database source %q, error %v", got, err)
	}
}
