mod common;

use common::{Fixture, sql};
use mors_kernel::engine::{Cell, Engine};
use redb::{ReadableDatabase, TableDefinition};

fn version(fixture: &mut Fixture) -> u64 {
    fixture.engine.take();
    let db = redb::Database::open(fixture.path.join("mors.redb")).unwrap();
    let tx = db.begin_read().unwrap();
    let table = tx
        .open_table(TableDefinition::<&str, u64>::new("format"))
        .unwrap();
    table.get("version").unwrap().unwrap().value()
}

#[test]
fn persistent_names_upgrade_and_reopen() {
    for (setup, query) in [
        (
            vec![
                "CREATE DATABASE `d-x`",
                "CREATE TABLE `d-x`.t(id INT)",
                "INSERT INTO `d-x`.t VALUES(1)",
            ],
            "SELECT id FROM `d-x`.t",
        ),
        (
            vec!["CREATE TABLE `t-x`(id INT)", "INSERT INTO `t-x` VALUES(1)"],
            "SELECT id FROM `t-x`",
        ),
        (
            vec!["CREATE TABLE t(`i-d` INT)", "INSERT INTO t VALUES(1)"],
            "SELECT `i-d` FROM t",
        ),
        (
            vec!["CREATE TABLE t(`i/x` INT)", "INSERT INTO t VALUES(1)"],
            "SELECT `i/x` FROM t",
        ),
        (
            vec![
                "CREATE TABLE t(id INT)",
                "INSERT INTO t VALUES(1)",
                "ALTER TABLE t ADD COLUMN `n-x` INT",
                "UPDATE t SET `n-x`=1",
            ],
            "SELECT `n-x` FROM t",
        ),
        (
            vec![
                "CREATE TABLE t(id INT)",
                "INSERT INTO t VALUES(1)",
                "CREATE VIEW `v-x` AS SELECT id FROM t",
            ],
            "SELECT id FROM `v-x`",
        ),
        (
            vec![
                "CREATE TABLE t(id INT)",
                "INSERT INTO t VALUES(1)",
                "CREATE VIEW v AS SELECT id AS `i-d` FROM t",
            ],
            "SELECT `i-d` FROM v",
        ),
    ] {
        let mut fixture = Fixture::new();
        let mut session = fixture.session();
        for statement in setup {
            sql(&mut session, statement);
        }
        assert_eq!(sql(&mut session, query).rows, vec![vec![Cell::Int(1)]]);
        drop(session);
        assert_eq!(version(&mut fixture), 67);
        fixture.engine = Some(Engine::open(&fixture.path).unwrap());
        assert_eq!(
            sql(&mut fixture.session(), query).rows,
            vec![vec![Cell::Int(1)]]
        );
    }
}

#[test]
fn rejected_and_noop_ddl_does_not_upgrade() {
    let mut fixture = Fixture::new();
    let mut session = fixture.session();
    sql(&mut session, "CREATE TABLE existing(id INT)");
    sql(
        &mut session,
        "CREATE TABLE IF NOT EXISTS existing(`i-d` INT)",
    );
    for statement in [
        "CREATE DATABASE `d.x`",
        "CREATE DATABASE `d/x`",
        "CREATE DATABASE `@d`",
        "CREATE TABLE `t.x`(id INT)",
        "CREATE TABLE invalid(`i-d` INT PRIMARY KEY, j INT PRIMARY KEY)",
    ] {
        assert!(
            session.execute(statement, &[], false).is_err(),
            "{statement}"
        );
    }
    drop(session);
    assert_eq!(version(&mut fixture), 67);
}

#[test]
fn quoted_column_labels_do_not_include_delimiters() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    sql(&mut session, "CREATE TABLE t(`a-b` INT)");
    sql(&mut session, "INSERT INTO t VALUES(1)");
    for statement in [
        "SELECT `a-b` FROM t",
        "SELECT `a-b`,COUNT(*) FROM t GROUP BY `a-b`",
    ] {
        for prepare in [false, true] {
            let reply = session.execute(statement, &[], prepare).unwrap();
            assert_eq!(reply.columns[0].name, "a-b", "{statement}");
        }
    }
}

#[test]
fn identifiers_preserve_grants_prefix_isolation_and_tenants_after_restart() {
    let mut fixture = Fixture::new();
    let engine = fixture.engine.as_ref().unwrap();
    engine.create_tenant_namespace(1).unwrap();
    let mut system = engine.session();
    let mut other_tenant = engine.session_for_tenant(1).unwrap();
    for (session, value) in [(&mut system, 11), (&mut other_tenant, 22)] {
        for db in ["d", "d-x"] {
            sql(session, &format!("CREATE DATABASE `{db}`"));
            for table in ["t", "t-x"] {
                sql(session, &format!("CREATE TABLE `{db}`.`{table}`(id INT)"));
                sql(
                    session,
                    &format!("INSERT INTO `{db}`.`{table}` VALUES({value})"),
                );
            }
        }
    }
    for statement in [
        "CREATE ROLE reader",
        "CREATE USER r IDENTIFIED BY 'synthetic' DEFAULT ROLE reader",
        "GRANT SELECT ON TABLE `d-x`.`t-x` TO reader",
    ] {
        sql(&mut system, statement);
    }
    let identity = engine
        .internal_account_user("sys", "r", None)
        .unwrap()
        .unwrap()
        .session;
    let mut reader = engine.session_for_user(identity).unwrap();
    assert_eq!(
        sql(&mut reader, "SELECT id FROM `d-x`.`t-x`").rows,
        vec![vec![Cell::Int(11)]]
    );
    for statement in [
        "SELECT id FROM d.t",
        "SELECT id FROM `d-x`.t",
        "SELECT id FROM d.`t-x`",
    ] {
        assert!(
            reader.execute(statement, &[], false).is_err(),
            "{statement}"
        );
    }
    sql(&mut system, "DROP DATABASE d");
    sql(&mut system, "DROP TABLE `d-x`.t");
    assert_eq!(
        sql(&mut reader, "SELECT id FROM `d-x`.`t-x`").rows,
        vec![vec![Cell::Int(11)]]
    );
    assert_eq!(
        sql(&mut other_tenant, "SELECT id FROM d.t").rows,
        vec![vec![Cell::Int(22)]]
    );
    drop((system, other_tenant, reader));
    fixture.engine.take();
    fixture.engine = Some(Engine::open(&fixture.path).unwrap());
    let engine = fixture.engine.as_ref().unwrap();
    let identity = engine
        .internal_account_user("sys", "r", None)
        .unwrap()
        .unwrap()
        .session;
    let mut reader = engine.session_for_user(identity).unwrap();
    assert_eq!(
        sql(&mut reader, "SELECT id FROM `d-x`.`t-x`").rows,
        vec![vec![Cell::Int(11)]]
    );
    let mut system = engine.session();
    sql(&mut system, "DROP TABLE `d-x`.`t-x`");
    sql(&mut system, "CREATE TABLE `d-x`.`t-x`(id INT)");
    assert!(
        reader
            .execute("SELECT id FROM `d-x`.`t-x`", &[], false)
            .is_err()
    );
    let mut other_tenant = engine.session_for_tenant(1).unwrap();
    assert_eq!(
        sql(&mut other_tenant, "SELECT id FROM `d-x`.`t-x`").rows,
        vec![vec![Cell::Int(22)]]
    );
}

#[test]
#[ignore = "requires MORS_OLD_BINARY pointing at the v49 reader"]
fn v49_reader_refuses_new_identifier_format() {
    let mut fixture = Fixture::new();
    let mut session = fixture.session();
    sql(&mut session, "CREATE DATABASE `d-x`");
    drop(session);
    fixture.engine.take();
    let output = std::process::Command::new(std::env::var("MORS_OLD_BINARY").unwrap())
        .args([
            "serve",
            "--data",
            fixture.path.to_str().unwrap(),
            "--listen",
            "127.0.0.1:0",
            "--user",
            "fixture",
        ])
        .env("MORS_PASSWORD", "synthetic-test-only")
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("unsupported storage format"));
}
