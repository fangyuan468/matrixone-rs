use crate::common::{Fixture, sql};
use mors_kernel::engine::{Cell, Engine};

#[test]
fn adding_a_unique_column_is_rejected_without_changing_the_table_or_transaction() {
    let fixture = Fixture::new();
    let mut s = fixture.session();
    sql(&mut s, "CREATE TABLE t(id INT PRIMARY KEY)");
    sql(&mut s, "INSERT INTO t VALUES(1)");
    assert_eq!(
        s.execute("ALTER TABLE t ADD COLUMN u INT UNIQUE", &[], false)
            .unwrap_err()
            .code,
        1235
    );
    sql(&mut s, "SET autocommit=0");
    sql(&mut s, "INSERT INTO t VALUES(2)");
    assert_eq!(
        s.execute(
            "ALTER TABLE t ADD COLUMN v INT UNIQUE DEFAULT 1",
            &[],
            false
        )
        .unwrap_err()
        .code,
        1235
    );
    assert_eq!(sql(&mut s, "DESCRIBE t").rows.len(), 1);
    assert_eq!(
        sql(&mut s, "SELECT id FROM t ORDER BY id").rows,
        vec![vec![Cell::Int(1)], vec![Cell::Int(2)]]
    );
    sql(&mut s, "ROLLBACK");
    assert_eq!(
        sql(&mut s, "SELECT id FROM t ORDER BY id").rows,
        vec![vec![Cell::Int(1)]]
    );
}

#[test]
fn unique_indexes_enforce_complete_statements_and_follow_row_lifecycle() {
    let fixture = Fixture::new();
    let mut s = fixture.session();
    sql(
        &mut s,
        "CREATE TABLE t(id INT PRIMARY KEY, a INT, b VARCHAR(20), UNIQUE KEY ua(a), UNIQUE KEY ub(b), KEY kb(b))",
    );
    sql(
        &mut s,
        "INSERT INTO t VALUES(1,1,'abc'),(2,NULL,NULL),(3,NULL,NULL)",
    );
    let duplicate = s
        .execute(
            "INSERT INTO t VALUES(4,4,'free'),(5,1,'duplicate')",
            &[],
            false,
        )
        .unwrap_err();
    assert_eq!((duplicate.code, duplicate.state), (1062, "HY000"));
    assert_eq!(duplicate.message, "Duplicate entry '1' for key 'a'");
    assert_eq!(
        sql(&mut s, "SELECT id FROM t ORDER BY id").rows,
        vec![vec![Cell::Int(1)], vec![Cell::Int(2)], vec![Cell::Int(3)]]
    );
    sql(&mut s, "INSERT INTO t VALUES(4,4,'Abc'),(5,5,'abc ')");
    assert_eq!(
        s.execute("UPDATE t SET a=1 WHERE id=2", &[], false)
            .unwrap_err()
            .code,
        1062
    );
    sql(&mut s, "UPDATE t SET a=8 WHERE id=1");
    sql(&mut s, "INSERT INTO t VALUES(6,1,'reuse')");
    sql(&mut s, "DELETE FROM t WHERE id=6");
    sql(&mut s, "INSERT INTO t VALUES(7,1,'reuse')");
    sql(&mut s, "ALTER TABLE t ADD COLUMN added INT DEFAULT 9 FIRST");
    assert_eq!(
        s.execute("INSERT INTO t(id,a,b) VALUES(8,1,'no')", &[], false)
            .unwrap_err()
            .code,
        1062
    );
    sql(&mut s, "TRUNCATE t");
    sql(&mut s, "INSERT INTO t(id,a,b) VALUES(1,1,'abc')");
    sql(&mut s, "DROP TABLE t");
    sql(&mut s, "CREATE TABLE t(id INT, a INT UNIQUE)");
    sql(&mut s, "INSERT INTO t VALUES(1,1)");
    assert_eq!(
        s.execute("INSERT INTO t VALUES(2,1)", &[], false)
            .unwrap_err()
            .code,
        1062
    );
}

#[test]
fn composite_nulls_transactions_and_generated_metadata_are_preserved() {
    let mut fixture = Fixture::new();
    let mut s = fixture.session();
    sql(
        &mut s,
        "CREATE TABLE pair(id INT PRIMARY KEY,a INT,b INT,UNIQUE KEY ux(a,b),KEY(a),KEY(a))",
    );
    sql(
        &mut s,
        "INSERT INTO pair VALUES(1,NULL,1),(2,NULL,1),(3,1,NULL),(4,1,NULL),(5,1,2)",
    );
    let error = s
        .execute("INSERT INTO pair VALUES(6,1,2)", &[], false)
        .unwrap_err();
    assert_eq!(error.message, "Duplicate entry '(1,2)' for key '(a,b)'");
    let create = sql(&mut s, "SHOW CREATE TABLE pair");
    let Cell::Text(ddl) = &create.rows[0][1] else {
        panic!("missing DDL")
    };
    assert!(ddl.contains("UNIQUE KEY `ux` (`a`,`b`)"));
    assert!(ddl.contains("KEY `a` (`a`)"));
    assert!(ddl.contains("KEY `a_2` (`a`)"));
    sql(&mut s, "BEGIN");
    sql(&mut s, "UPDATE pair SET b=3 WHERE id=5");
    sql(&mut s, "INSERT INTO pair VALUES(6,1,2)");
    sql(&mut s, "ROLLBACK");
    assert_eq!(
        s.execute("INSERT INTO pair VALUES(6,1,2)", &[], false)
            .unwrap_err()
            .code,
        1062
    );
    sql(&mut s, "INSERT INTO pair VALUES(6,1,3)");
    drop(s);
    drop(fixture.engine.take());
    fixture.engine = Some(Engine::open(&fixture.path).unwrap());
    let mut s = fixture.session();
    assert_eq!(
        s.execute("INSERT INTO pair VALUES(7,1,3)", &[], false)
            .unwrap_err()
            .code,
        1062
    );
}

#[test]
fn explicit_names_are_reserved_and_updates_validate_the_complete_statement() {
    let fixture = Fixture::new();
    let mut s = fixture.session();
    sql(&mut s, "CREATE TABLE names(a INT, UNIQUE KEY(a), KEY a(a))");
    let create = sql(&mut s, "SHOW CREATE TABLE names");
    let Cell::Text(ddl) = &create.rows[0][1] else {
        panic!("missing DDL")
    };
    assert!(ddl.contains("UNIQUE KEY `a_2` (`a`)"));
    assert!(ddl.contains("KEY `a` (`a`)"));
    sql(
        &mut s,
        "CREATE TABLE named(a INT, CONSTRAINT c UNIQUE KEY k(a))",
    );
    let create = sql(&mut s, "SHOW CREATE TABLE named");
    let Cell::Text(ddl) = &create.rows[0][1] else {
        panic!("missing DDL")
    };
    assert!(ddl.contains("UNIQUE KEY `k` (`a`)"));
    sql(&mut s, "CREATE TABLE swap(id INT PRIMARY KEY,a INT UNIQUE)");
    sql(&mut s, "INSERT INTO swap VALUES(1,1),(2,2)");
    sql(&mut s, "UPDATE swap SET a=3-a");
    assert_eq!(
        sql(&mut s, "SELECT id,a FROM swap ORDER BY id").rows,
        vec![
            vec![Cell::Int(1), Cell::Int(2)],
            vec![Cell::Int(2), Cell::Int(1)]
        ]
    );
    assert_eq!(
        s.execute("UPDATE swap SET a=1", &[], false)
            .unwrap_err()
            .code,
        1062
    );
    assert_eq!(
        sql(&mut s, "SELECT id,a FROM swap ORDER BY id").rows,
        vec![
            vec![Cell::Int(1), Cell::Int(2)],
            vec![Cell::Int(2), Cell::Int(1)]
        ]
    );
}

#[test]
fn duplicate_errors_use_the_declared_type_and_timestamp_precision() {
    let fixture = Fixture::new();
    let mut s = fixture.session();
    sql(
        &mut s,
        "CREATE TABLE t(id INT PRIMARY KEY, b BOOL UNIQUE, d DATETIME(3) UNIQUE, ts TIMESTAMP(3) UNIQUE)",
    );
    sql(
        &mut s,
        "INSERT INTO t VALUES(1,true,'2024-01-01 12:00:00.100','2024-01-01 12:00:00.100')",
    );
    for (statement, expected) in [
        (
            "INSERT INTO t(id,b) VALUES(2,true)",
            "Duplicate entry 'true' for key 'b'",
        ),
        (
            "INSERT INTO t(id,d) VALUES(2,'2024-01-01 12:00:00.100')",
            "Duplicate entry '2024-01-01 12:00:00.100' for key 'd'",
        ),
    ] {
        assert_eq!(
            s.execute(statement, &[], false).unwrap_err().message,
            expected
        );
    }
    sql(&mut s, "SET time_zone='+08:00'");
    assert_eq!(
        s.execute(
            "INSERT INTO t(id,ts) VALUES(2,'2024-01-01 20:00:00.100')",
            &[],
            false
        )
        .unwrap_err()
        .message,
        "Duplicate entry '2024-01-01 12:00:00.100' for key 'ts'"
    );
}

#[test]
fn drop_database_removes_secondary_entries_and_unknown_types_are_rejected() {
    let mut fixture = Fixture::new();
    let mut s = fixture.session();
    sql(&mut s, "CREATE DATABASE idxdb");
    sql(&mut s, "USE idxdb");
    sql(&mut s, "CREATE TABLE t(a INT UNIQUE, b INT, KEY ib(b))");
    sql(&mut s, "INSERT INTO t VALUES(1,1),(2,1)");
    assert_eq!(
        s.execute("CREATE TABLE bad(a JSON, KEY ix(a))", &[], false)
            .unwrap_err()
            .code,
        20105
    );
    assert_eq!(
        s.execute("CREATE TABLE bad(a INT, KEY ix(a), KEY ix(a))", &[], false)
            .unwrap_err()
            .code,
        1061
    );
    assert_eq!(
        s.execute("CREATE TABLE bad(a INT, KEY ix(missing))", &[], false)
            .unwrap_err()
            .code,
        20301
    );
    sql(&mut s, "USE default");
    sql(&mut s, "DROP DATABASE idxdb");
    drop(s);
    fixture.engine.take();
    let keys = crate::common::physical::table_keys::<u8>(&fixture.path, "secondary_indexes_v1");
    assert_eq!(keys.len(), 0);
}

#[test]
fn indexed_writes_obey_permissions_and_account_deletion_is_isolated() {
    let mut fixture = Fixture::new();
    let engine = fixture.engine.as_ref().unwrap();
    let mut system = engine.session();
    sql(
        &mut system,
        "CREATE TABLE t(id INT PRIMARY KEY, a INT UNIQUE)",
    );
    sql(&mut system, "INSERT INTO t VALUES(1,10)");
    for statement in [
        "CREATE ROLE r",
        "CREATE USER u IDENTIFIED BY 'synthetic' DEFAULT ROLE r",
    ] {
        sql(&mut system, statement);
    }
    let identity = engine
        .internal_account_user("sys", "u", None)
        .unwrap()
        .unwrap()
        .session;
    let mut user = engine.session_for_user(identity).unwrap();
    let denied = user
        .execute("INSERT INTO t VALUES(2,10)", &[], false)
        .unwrap_err();
    assert_ne!(denied.code, 1062);
    sql(&mut system, "GRANT INSERT ON TABLE t TO r");
    assert_eq!(
        user.execute("INSERT INTO t VALUES(2,10)", &[], false)
            .unwrap_err()
            .code,
        1062
    );
    sql(&mut user, "INSERT INTO t VALUES(2,20)");
    sql(&mut system, "REVOKE INSERT ON TABLE t FROM r");
    assert!(
        user.execute("INSERT INTO t VALUES(3,30)", &[], false)
            .is_err()
    );
    drop(user);

    let mut tenants = Vec::new();
    for name in ["alpha", "beta"] {
        sql(
            &mut system,
            &format!("CREATE ACCOUNT {name} ADMIN_NAME admin IDENTIFIED BY 'synthetic'"),
        );
        let tenant = engine
            .internal_account_admin(name, "admin")
            .unwrap()
            .unwrap()
            .tenant;
        let mut session = engine.session_for_tenant(tenant).unwrap();
        sql(
            &mut session,
            "CREATE TABLE t(id INT PRIMARY KEY, a INT UNIQUE, KEY ka(a))",
        );
        sql(&mut session, "INSERT INTO t VALUES(1,10)");
        tenants.push(tenant);
    }
    sql(&mut system, "DROP ACCOUNT alpha");
    assert!(engine.session_for_tenant(tenants[0]).is_err());
    let mut beta = engine.session_for_tenant(tenants[1]).unwrap();
    assert_eq!(
        beta.execute("INSERT INTO t VALUES(2,10)", &[], false)
            .unwrap_err()
            .code,
        1062
    );
    sql(&mut beta, "INSERT INTO t VALUES(2,20)");
    drop((system, beta));
    fixture.engine.take();
    let keys = crate::common::physical::table_keys::<u8>(&fixture.path, "secondary_indexes_v1");
    assert!(
        !keys
            .iter()
            .any(|key| key.starts_with(&format!("\x01{:016x}/", tenants[0])))
    );
    assert!(
        keys.iter()
            .any(|key| key.starts_with(&format!("\x01{:016x}/", tenants[1])))
    );
    assert!(keys.iter().any(|key| key.starts_with("default.t/")));
}

#[test]
fn nonunique_indexes_batch_large_updates_and_preserve_rollback() {
    let mut fixture = Fixture::new();
    let mut s = fixture.session();
    sql(&mut s, "CREATE TABLE task(id BIGINT PRIMARY KEY)");
    sql(
        &mut s,
        "CREATE TABLE task_detail(\
         id BIGINT PRIMARY KEY, task_id BIGINT NOT NULL, KEY order_id(task_id))",
    );
    sql(
        &mut s,
        "INSERT INTO task SELECT * FROM generate_series(1,10000) g",
    );
    sql(
        &mut s,
        "INSERT INTO task_detail SELECT *,* FROM generate_series(1,100000) g",
    );
    let follow_on = "SELECT 100000-count(*) FROM task_detail \
                     WHERE task_id IN (SELECT id FROM task WHERE id>1)";

    sql(&mut s, "BEGIN");
    let updated = sql(&mut s, "UPDATE task_detail SET task_id=task_id%10000");
    assert_eq!(updated.affected, 100000);
    let zeros = "SELECT count(*) FROM task_detail WHERE task_id=0";
    assert_eq!(sql(&mut s, zeros).rows, vec![vec![Cell::Int(10)]]);
    sql(&mut s, "ROLLBACK");
    assert_eq!(sql(&mut s, zeros).rows, vec![vec![Cell::Int(0)]]);
    assert_eq!(sql(&mut s, follow_on).rows, vec![vec![Cell::Int(90001)]]);

    sql(&mut s, "UPDATE task_detail SET task_id=task_id%10000");
    assert_eq!(sql(&mut s, follow_on).rows, vec![vec![Cell::Int(20)]]);
    drop(s);
    fixture.engine.take();
    let keys = crate::common::physical::table_keys::<u8>(&fixture.path, "secondary_indexes_v1");
    assert_eq!(keys.len(), 100000);
}

#[test]
fn nonunique_indexes_batch_when_encoded_deltas_exceed_inline_bytes() {
    let mut fixture = Fixture::new();
    let mut s = fixture.session();
    sql(
        &mut s,
        "CREATE TABLE t(id INT PRIMARY KEY, v VARCHAR(1600), KEY kv(v))",
    );
    sql(
        &mut s,
        "INSERT INTO t SELECT result,REPEAT('x',1500) FROM generate_series(1,3000,1) g",
    );
    sql(&mut s, "UPDATE t SET v=REPEAT('y',1500)");
    assert_eq!(
        sql(&mut s, "SELECT count(*) FROM t WHERE v LIKE 'y%'").rows,
        vec![vec![Cell::Int(3000)]]
    );
    drop(s);
    fixture.engine.take();
    let keys = crate::common::physical::table_keys::<u8>(&fixture.path, "secondary_indexes_v1");
    assert_eq!(keys.len(), 3000);
}

#[test]
fn large_secondary_index_writes_are_visible_and_atomic() {
    use mors_kernel::engine::TransactionIsolation;

    let fixture = Fixture::new_with_isolation(TransactionIsolation::Snapshot);
    let mut writer = fixture.session();
    let mut reader = fixture.session();
    sql(
        &mut writer,
        "CREATE TABLE plain (id INT PRIMARY KEY, lookup_id INT, KEY ik(lookup_id))",
    );
    sql(
        &mut writer,
        "CREATE TABLE mixed (id INT PRIMARY KEY, lookup_id INT, u INT, KEY ik(lookup_id), UNIQUE KEY uk(u))",
    );
    sql(
        &mut writer,
        "INSERT INTO mixed VALUES(-1,1,-1),(-2,1,NULL),(-3,1,NULL)",
    );
    assert_eq!(
        sql(
            &mut writer,
            "INSERT INTO plain SELECT *,* FROM generate_series(1,100000) g",
        )
        .affected,
        100_000
    );
    assert_eq!(
        sql(&mut reader, "SELECT id FROM plain WHERE lookup_id=99000").rows,
        vec![vec![Cell::Int(99000)]]
    );

    let populate = "INSERT INTO mixed SELECT *,*,* FROM generate_series(1,60000) g";
    let by_index = "SELECT id FROM mixed WHERE lookup_id=1 ORDER BY id";
    let old = vec![
        vec![Cell::Int(-3)],
        vec![Cell::Int(-2)],
        vec![Cell::Int(-1)],
    ];
    let after = [old.clone(), vec![vec![Cell::Int(1)]]].concat();
    sql(&mut writer, "BEGIN");
    assert_eq!(sql(&mut writer, populate).affected, 60_000);
    assert_eq!(sql(&mut writer, by_index).rows, after);
    assert_eq!(sql(&mut reader, by_index).rows, old);
    sql(&mut writer, "ROLLBACK");
    assert_eq!(sql(&mut writer, by_index).rows, old);

    let duplicate = "INSERT INTO mixed SELECT n,n,IF(n=60000,-1,n) FROM (SELECT * FROM generate_series(1,60000) g) AS src(n)";
    sql(&mut writer, "BEGIN");
    sql(&mut writer, "INSERT INTO mixed VALUES(-4,1,-4)");
    let error = writer.execute(duplicate, &[], false).unwrap_err();
    assert_eq!((error.code, error.state), (1062, "HY000"));
    assert_eq!(
        sql(&mut writer, "SELECT id FROM mixed WHERE u=59999").rows,
        Vec::<Vec<Cell>>::new()
    );
    assert_eq!(sql(&mut reader, by_index).rows, old);
    assert_eq!(sql(&mut writer, populate).affected, 60_000);
    sql(&mut writer, "COMMIT");
    let committed = [vec![vec![Cell::Int(-4)]], after].concat();
    assert_eq!(sql(&mut reader, by_index).rows, committed);
    assert_eq!(
        sql(&mut reader, "SELECT id FROM mixed WHERE u=59999").rows,
        vec![vec![Cell::Int(59999)]]
    );
    drop(reader);
    drop(writer);
    let mut fixture = fixture;
    fixture.engine.take();
    let reopened =
        Engine::open_service(&fixture.path, TransactionIsolation::Snapshot, false).unwrap();
    assert_eq!(sql(&mut reopened.session(), by_index).rows, committed);
}
