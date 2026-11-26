mod common;
#[path = "common/physical.rs"]
#[allow(dead_code)]
mod physical;

use common::{Fixture, sql};
use mors_kernel::engine::{Cell, Engine, Session};
#[cfg(not(feature = "rocks-sql"))]
use redb::{Database, ReadableDatabase, ReadableTable, TableDefinition};
use std::sync::Arc;

#[cfg(not(feature = "rocks-sql"))]
const FORMAT: TableDefinition<&str, u64> = TableDefinition::new("format");
#[cfg(not(feature = "rocks-sql"))]
const RULES: TableDefinition<&str, &str> = TableDefinition::new("role_rewrite_rules_v1");
#[cfg(not(feature = "rocks-sql"))]
const GRANT_TIMES: TableDefinition<&str, u64> = TableDefinition::new("role_rewrite_grant_times_v1");

fn text(value: &str) -> Cell {
    Cell::Text(value.to_owned())
}

fn int(value: i64) -> Cell {
    Cell::Int(value)
}

fn user(engine: &Arc<Engine>, name: &str) -> Session {
    let identity = engine
        .internal_account_user("sys", name, None)
        .unwrap()
        .unwrap();
    engine.session_for_user(identity.session).unwrap()
}

fn reopen(fixture: &mut Fixture) {
    fixture.engine.take();
    fixture.engine = Some(Engine::open(&fixture.path).unwrap());
}

fn format_version(fixture: &mut Fixture) -> u64 {
    fixture.engine.take();
    physical::format_version(&fixture.path)
}

#[test]
fn ddl_readback_variable_and_role_lifecycle_use_real_rule_storage() {
    let mut fixture = Fixture::new();
    let engine = fixture.engine.as_ref().unwrap();
    let mut admin = engine.session();
    assert_eq!(
        sql(
            &mut admin,
            "SELECT role_id,rule_name,rule FROM mo_catalog.mo_role_rule"
        )
        .rows,
        Vec::<Vec<Cell>>::new()
    );
    assert_eq!(
        sql(&mut admin, "SELECT @@enable_remap_hint").rows,
        vec![vec![int(0)]]
    );
    for statement in [
        "CREATE DATABASE d",
        "CREATE TABLE d.t(id INT,n INT)",
        "CREATE ROLE r",
        "ALTER ROLE `r` ADD RULE \"SELECT id,n FROM d.t WHERE n>1\" ON TABLE `d`.`t`",
        "ALTER ROLE r ADD RULE \"SELECT id FROM d.other\" ON TABLE d.projected",
    ] {
        sql(&mut admin, statement);
    }
    let probe = sql(
        &mut admin,
        "SELECT role_id, rule_name, `rule` FROM mo_catalog.mo_role_rule LIMIT 0",
    );
    assert!(probe.rows.is_empty());
    assert_eq!(
        probe
            .columns
            .iter()
            .map(|column| column.name.as_str())
            .collect::<Vec<_>>(),
        ["role_id", "rule_name", "rule"]
    );
    assert_eq!(probe.columns[2].kind, "text");
    let shown = sql(&mut admin, "SHOW RULES ON ROLE r");
    assert_eq!(
        shown
            .columns
            .iter()
            .map(|column| column.kind.as_str())
            .collect::<Vec<_>>(),
        ["varchar", "varchar"]
    );
    assert_eq!(
        shown.rows,
        vec![
            vec![text("d.projected"), text("SELECT id FROM d.other")],
            vec![text("d.t"), text("SELECT id,n FROM d.t WHERE n>1")],
        ]
    );
    let prepared = admin.execute("SHOW RULES ON ROLE r", &[], true).unwrap();
    assert_eq!(prepared.columns.len(), 2);
    assert!(prepared.rows.is_empty());

    sql(
        &mut admin,
        "ALTER ROLE r ADD RULE \"SELECT id,n FROM d.t WHERE n>2\" ON TABLE d.t",
    );
    let error = admin
        .execute(
            "ALTER ROLE r ADD RULE \"DELETE FROM d.t\" ON TABLE d.t",
            &[],
            false,
        )
        .unwrap_err();
    assert_eq!(error.code, 20301);
    assert!(error.message.contains("only accept SELECT-like statements"));
    assert_eq!(
        sql(
            &mut admin,
            "SELECT r.role_name,rr.rule_name,rr.rule FROM mo_catalog.mo_role_rule rr JOIN mo_catalog.mo_role r ON rr.role_id=r.role_id ORDER BY rr.rule_name"
        )
        .rows,
        vec![
            vec![text("r"), text("d.projected"), text("SELECT id FROM d.other")],
            vec![text("r"), text("d.t"), text("SELECT id,n FROM d.t WHERE n>2")],
        ]
    );
    assert_eq!(
        admin
            .execute("ALTER ROLE r DROP RULE ON TABLE d.missing", &[], false)
            .unwrap_err()
            .code,
        20101
    );
    sql(&mut admin, "ALTER ROLE r DROP RULE ON TABLE d.projected");
    assert_eq!(
        sql(&mut admin, "SHOW RULES ON ROLE r").rows,
        vec![vec![text("d.t"), text("SELECT id,n FROM d.t WHERE n>2")]]
    );

    sql(&mut admin, "SET enable_remap_hint=1");
    assert_eq!(
        sql(&mut admin, "SELECT @@session.enable_remap_hint").rows,
        vec![vec![int(1)]]
    );
    assert!(
        admin
            .execute("SET GLOBAL enable_remap_hint=1", &[], false)
            .is_err()
    );
    assert!(
        admin
            .execute("SELECT @@global.enable_remap_hint", &[], false)
            .is_err()
    );
    sql(&mut admin, "SET enable_remap_hint=DEFAULT");
    assert_eq!(
        sql(&mut admin, "SELECT @@enable_remap_hint").rows,
        vec![vec![int(0)]]
    );

    drop(admin);
    assert_eq!(format_version(&mut fixture), 74);
    reopen(&mut fixture);
    let mut admin = fixture.session();
    assert_eq!(
        sql(&mut admin, "SHOW RULES ON ROLE r").rows,
        vec![vec![text("d.t"), text("SELECT id,n FROM d.t WHERE n>2")]]
    );
    sql(&mut admin, "DROP ROLE r");
    assert!(
        sql(&mut admin, "SELECT * FROM mo_catalog.mo_role_rule")
            .rows
            .is_empty()
    );
    assert_eq!(
        admin
            .execute("SHOW RULES ON ROLE r", &[], false)
            .unwrap_err()
            .code,
        20101
    );
}

#[test]
fn remap_filters_rows_and_merges_primary_secondary_and_inherited_roles() {
    let fixture = Fixture::new();
    let engine = fixture.engine.as_ref().unwrap();
    let mut admin = engine.session();
    for statement in [
        "CREATE DATABASE d1",
        "CREATE TABLE d1.t1(a INT,age INT)",
        "CREATE INDEX idx_age ON d1.t1(age)",
        "INSERT INTO d1.t1 VALUES(1,1),(2,2),(100,30)",
        "CREATE DATABASE d2",
        "CREATE TABLE d2.t2(a INT,age INT)",
        "INSERT INTO d2.t2 VALUES(10,10),(20,35),(200,60)",
        "CREATE ROLE primary_role,secondary_role,inherited_role",
        "ALTER ROLE primary_role ADD RULE \"SELECT a,age FROM d1.t1 WHERE age>28\" ON TABLE d1.t1",
        "ALTER ROLE secondary_role ADD RULE \"SELECT a,age FROM d1.t1 WHERE age<3\" ON TABLE d1.t1",
        "ALTER ROLE inherited_role ADD RULE \"SELECT a,age FROM d2.t2 WHERE age>30\" ON TABLE d2.t2",
        "CREATE USER app IDENTIFIED BY 'synthetic' DEFAULT ROLE primary_role",
        "GRANT CONNECT ON ACCOUNT * TO primary_role",
        "GRANT SELECT ON TABLE d1.t1 TO primary_role,secondary_role",
        "GRANT SELECT ON TABLE d2.t2 TO primary_role,inherited_role",
        "GRANT secondary_role TO app",
        "GRANT inherited_role TO primary_role",
    ] {
        sql(&mut admin, statement);
    }
    let mut app = user(engine, "app");
    assert_eq!(
        sql(&mut app, "SELECT current_role()").rows,
        vec![vec![text("primary_role")]]
    );
    assert_eq!(
        sql(
            &mut app,
            "WITH c AS (SELECT current_role() AS r) SELECT r FROM c"
        )
        .rows,
        vec![vec![text("primary_role")]]
    );
    assert_eq!(
        sql(&mut app, "SELECT * FROM d1.t1 ORDER BY a").rows.len(),
        3
    );
    sql(&mut app, "SET enable_remap_hint=1");
    assert!(
        app.execute("SELECT a FROM d1.t1 USE INDEX(idx_age)", &[], false,)
            .is_err()
    );
    assert_eq!(
        sql(&mut app, "SELECT x.a,x.age FROM d1.t1 AS x ORDER BY x.a").rows,
        vec![vec![int(100), int(30)]]
    );
    assert_eq!(
        sql(&mut app, "WITH c AS (SELECT a FROM d1.t1) SELECT a FROM c").rows,
        vec![vec![int(100)]]
    );
    assert_eq!(
        sql(&mut app, "WITH c AS (SELECT a FROM d1.t1) SELECT 1").rows,
        vec![vec![int(1)]]
    );
    sql(&mut app, "SET SECONDARY ROLE ALL");
    assert_eq!(
        sql(&mut app, "SELECT * FROM d1.t1 ORDER BY a").rows,
        vec![
            vec![int(1), int(1)],
            vec![int(2), int(2)],
            vec![int(100), int(30)]
        ]
    );
    assert_eq!(
        sql(&mut app, "SELECT * FROM d2.t2 ORDER BY a").rows,
        vec![vec![int(20), int(35)], vec![int(200), int(60)]]
    );
    sql(&mut admin, "REVOKE inherited_role FROM primary_role");
    assert_eq!(
        sql(&mut app, "SELECT * FROM d2.t2 ORDER BY a").rows.len(),
        3
    );
    sql(&mut admin, "REVOKE secondary_role FROM app");
    assert_eq!(
        sql(&mut app, "SELECT * FROM d1.t1 ORDER BY a").rows,
        vec![vec![int(100), int(30)]]
    );
    sql(&mut admin, "GRANT secondary_role TO app");
    assert_eq!(
        sql(&mut app, "SELECT * FROM d1.t1 ORDER BY a").rows.len(),
        3
    );

    sql(&mut app, "SET ROLE secondary_role");
    assert_eq!(
        sql(&mut app, "SELECT * FROM d1.t1 ORDER BY a").rows,
        vec![vec![int(1), int(1)], vec![int(2), int(2)]]
    );
    sql(&mut app, "SET ROLE `primary_role`");
    sql(&mut app, "SET SECONDARY ROLE ALL");
    sql(
        &mut admin,
        "ALTER ROLE secondary_role DROP RULE ON TABLE d1.t1",
    );
    assert_eq!(
        sql(&mut app, "SELECT * FROM d1.t1 ORDER BY a").rows,
        vec![vec![int(100), int(30)]]
    );
    sql(&mut app, "SET enable_remap_hint=0");
    assert_eq!(
        sql(&mut app, "SELECT * FROM d1.t1 ORDER BY a").rows.len(),
        3
    );
}

#[test]
fn incompatible_rules_use_the_later_role_and_compatible_rules_are_distinct() {
    let fixture = Fixture::new();
    let engine = fixture.engine.as_ref().unwrap();
    let mut admin = engine.session();
    for statement in [
        "CREATE DATABASE d",
        "CREATE TABLE d.t(a INT,age INT)",
        "INSERT INTO d.t VALUES(1,1),(2,2),(100,30)",
        "CREATE ROLE a,b",
        "ALTER ROLE a ADD RULE \"SELECT a,age FROM d.t WHERE age>=1\" ON TABLE d.t",
        "ALTER ROLE b ADD RULE \"SELECT a,age FROM d.t WHERE a=2\" ON TABLE d.t",
        "CREATE USER app IDENTIFIED BY 'synthetic' DEFAULT ROLE a",
        "GRANT CONNECT ON ACCOUNT * TO a",
        "GRANT SELECT ON TABLE d.t TO a,b",
        "GRANT b TO app",
    ] {
        sql(&mut admin, statement);
    }
    let mut app = user(engine, "app");
    for statement in ["SET enable_remap_hint=1", "SET SECONDARY ROLE ALL"] {
        sql(&mut app, statement);
    }
    assert_eq!(
        sql(&mut app, "SELECT * FROM d.t ORDER BY a").rows,
        vec![
            vec![int(1), int(1)],
            vec![int(2), int(2)],
            vec![int(100), int(30)]
        ]
    );

    sql(
        &mut admin,
        "ALTER ROLE a ADD RULE \"SELECT a,age FROM d.t WHERE age>28 ORDER BY a LIMIT 1\" ON TABLE d.t",
    );
    assert_eq!(
        sql(&mut app, "SELECT * FROM d.t ORDER BY a").rows,
        vec![vec![int(2), int(2)]]
    );
    sql(
        &mut admin,
        "ALTER ROLE b ADD RULE \"SELECT age AS a,a AS age FROM d.t WHERE a=100\" ON TABLE d.t",
    );
    assert_eq!(
        sql(&mut app, "SELECT * FROM d.t ORDER BY a").rows,
        vec![vec![int(30), int(100)]]
    );
    sql(
        &mut admin,
        "ALTER ROLE b ADD RULE \"SELECT a FROM d.t WHERE a=2\" ON TABLE d.t",
    );
    assert_eq!(
        sql(&mut app, "SELECT * FROM d.t ORDER BY a").rows,
        vec![vec![int(2)]]
    );
}

#[test]
fn rewrite_order_uses_grant_time_for_direct_and_inherited_roles() {
    let mut fixture = Fixture::new();
    let engine = fixture.engine.as_ref().unwrap();
    let mut admin = engine.session();
    for statement in [
        "CREATE DATABASE d",
        "CREATE TABLE d.t(a INT)",
        "INSERT INTO d.t VALUES(1),(2),(3),(4)",
        "CREATE ROLE p,early,late,inherited_early,inherited_late",
        "CREATE USER app IDENTIFIED BY 'synthetic' DEFAULT ROLE p",
        "GRANT CONNECT ON ACCOUNT * TO p",
        "GRANT SELECT ON TABLE d.t TO p,early,late,inherited_early,inherited_late",
        "ALTER ROLE early ADD RULE \"SELECT a FROM d.t WHERE a=1 ORDER BY a LIMIT 1\" ON TABLE d.t",
        "ALTER ROLE late ADD RULE \"SELECT a FROM d.t WHERE a=2 ORDER BY a LIMIT 1\" ON TABLE d.t",
        "ALTER ROLE inherited_early ADD RULE \"SELECT a FROM d.t WHERE a=3 ORDER BY a LIMIT 1\" ON TABLE d.t",
        "ALTER ROLE inherited_late ADD RULE \"SELECT a FROM d.t WHERE a=4 ORDER BY a LIMIT 1\" ON TABLE d.t",
        "GRANT late TO app",
    ] {
        sql(&mut admin, statement);
    }
    std::thread::sleep(std::time::Duration::from_millis(1100));
    sql(&mut admin, "GRANT early TO app");
    let mut app = user(engine, "app");
    for statement in ["SET enable_remap_hint=1", "SET SECONDARY ROLE ALL"] {
        sql(&mut app, statement);
    }
    assert_eq!(sql(&mut app, "SELECT a FROM d.t").rows, vec![vec![int(1)]]);

    std::thread::sleep(std::time::Duration::from_millis(1100));
    sql(&mut admin, "GRANT late TO app WITH GRANT OPTION");
    assert_eq!(sql(&mut app, "SELECT a FROM d.t").rows, vec![vec![int(2)]]);
    std::thread::sleep(std::time::Duration::from_millis(1100));
    sql(&mut admin, "GRANT late TO app WITH GRANT OPTION");
    std::thread::sleep(std::time::Duration::from_millis(1100));
    sql(&mut admin, "GRANT early TO app");
    assert_eq!(
        sql(&mut app, "SELECT a FROM d.t").rows,
        vec![vec![int(2)]],
        "unchanged grants retain their original order"
    );

    std::thread::sleep(std::time::Duration::from_millis(1100));
    sql(&mut admin, "REVOKE early FROM app");
    sql(&mut admin, "GRANT early TO app");
    assert_eq!(sql(&mut app, "SELECT a FROM d.t").rows, vec![vec![int(1)]]);

    sql(&mut admin, "REVOKE early,late FROM app");
    sql(&mut admin, "GRANT inherited_late TO p");
    std::thread::sleep(std::time::Duration::from_millis(1100));
    sql(&mut admin, "GRANT inherited_early TO p");
    assert_eq!(sql(&mut app, "SELECT a FROM d.t").rows, vec![vec![int(3)]]);
    sql(&mut admin, "DROP ROLE p");
    drop((app, admin));
    reopen(&mut fixture);
}

#[test]
fn tenant_rules_are_isolated_and_removed_with_the_account() {
    let mut fixture = Fixture::new();
    let engine = fixture.engine.as_ref().unwrap();
    let mut sys = engine.session();
    for statement in [
        "CREATE ROLE r",
        "ALTER ROLE r ADD RULE \"SELECT 1\" ON TABLE d.t",
        "CREATE ACCOUNT rule_tenant ADMIN_NAME admin IDENTIFIED BY 'synthetic'",
    ] {
        sql(&mut sys, statement);
    }
    let tenant = engine
        .internal_account_admin("rule_tenant", "admin")
        .unwrap()
        .unwrap()
        .tenant;
    let mut admin = engine.session_for_tenant(tenant).unwrap();
    for statement in [
        "CREATE ROLE r",
        "ALTER ROLE r ADD RULE \"SELECT 2\" ON TABLE d.t",
    ] {
        sql(&mut admin, statement);
    }
    assert_eq!(
        sql(&mut admin, "SHOW RULES ON ROLE r").rows,
        vec![vec![text("d.t"), text("SELECT 2")]]
    );
    assert_eq!(
        sql(&mut sys, "SHOW RULES ON ROLE r").rows,
        vec![vec![text("d.t"), text("SELECT 1")]]
    );
    drop((admin, sys));
    sql(&mut engine.session(), "DROP ACCOUNT rule_tenant");
    fixture.engine.take();
    #[cfg(feature = "rocks-sql")]
    {
        let db = physical::open(&fixture.path);
        let keys = physical::keys_in(&db, "role_rewrite_rules_v1");
        assert_eq!(keys.len(), 1);
        assert!(!keys[0].starts_with('\x01'));
        assert_eq!(
            db.get(physical::key("role_rewrite_rules_v1", keys[0].as_bytes()))
                .unwrap()
                .unwrap(),
            b"SELECT 1"
        );
    }
    #[cfg(not(feature = "rocks-sql"))]
    {
        let db = Database::open(fixture.path.join("mors.redb")).unwrap();
        let tx = db.begin_read().unwrap();
        let rows = tx
            .open_table(RULES)
            .unwrap()
            .iter()
            .unwrap()
            .map(|entry| {
                let (key, value) = entry.unwrap();
                (key.value().to_owned(), value.value().to_owned())
            })
            .collect::<Vec<_>>();
        assert_eq!(rows.len(), 1);
        assert!(!rows[0].0.starts_with('\x01'));
        assert_eq!(rows[0].1, "SELECT 1");
    }
}

#[test]
fn v74_rejects_missing_legacy_and_corrupt_rule_metadata() {
    for corruption in [
        "missing-table",
        "missing-grant-times",
        "missing-grant-time",
        "table-in-v73",
        "bad-sql",
        "orphan-role",
        "orphan-grant-time",
    ] {
        let mut fixture = Fixture::new();
        let mut admin = fixture.session();
        for statement in [
            "CREATE DATABASE d",
            "CREATE TABLE d.t(a INT)",
            "CREATE ROLE r",
            "CREATE USER u IDENTIFIED BY 'synthetic' DEFAULT ROLE r",
            "GRANT r TO u",
            "ALTER ROLE r ADD RULE \"SELECT a FROM d.t\" ON TABLE d.t",
        ] {
            sql(&mut admin, statement);
        }
        drop(admin);
        fixture.engine.take();
        #[cfg(feature = "rocks-sql")]
        {
            let db = physical::open(&fixture.path);
            let rules = "role_rewrite_rules_v1";
            let times = "role_rewrite_grant_times_v1";
            match corruption {
                "missing-table" => physical::delete_table(&db, rules),
                "missing-grant-times" => physical::delete_table(&db, times),
                "missing-grant-time" => {
                    let keys = physical::keys_in(&db, times);
                    db.delete(physical::key(times, keys.first().unwrap().as_bytes()))
                        .unwrap();
                }
                "table-in-v73" => db
                    .put(physical::key("format", b"version"), 73u64.to_le_bytes())
                    .unwrap(),
                "bad-sql" => {
                    let keys = physical::keys_in(&db, rules);
                    db.put(
                        physical::key(rules, keys.first().unwrap().as_bytes()),
                        b"DELETE FROM d.t",
                    )
                    .unwrap();
                }
                "orphan-role" => db
                    .put(
                        physical::key(rules, b"ffffffffffffffff/d.t"),
                        b"SELECT a FROM d.t",
                    )
                    .unwrap(),
                "orphan-grant-time" => db
                    .put(
                        physical::key(times, b"ffffffffffffffff/ffffffffffffffff"),
                        1u64.to_le_bytes(),
                    )
                    .unwrap(),
                _ => unreachable!(),
            }
        }
        #[cfg(not(feature = "rocks-sql"))]
        {
            let db = Database::open(fixture.path.join("mors.redb")).unwrap();
            let tx = db.begin_write().unwrap();
            match corruption {
                "missing-table" => tx.delete_table(RULES).unwrap(),
                "missing-grant-times" => tx.delete_table(GRANT_TIMES).unwrap(),
                "missing-grant-time" => {
                    let mut times = tx.open_table(GRANT_TIMES).unwrap();
                    let key = times
                        .iter()
                        .unwrap()
                        .next()
                        .unwrap()
                        .unwrap()
                        .0
                        .value()
                        .to_owned();
                    times.remove(key.as_str()).unwrap();
                    false
                }
                "table-in-v73" => {
                    tx.open_table(FORMAT)
                        .unwrap()
                        .insert("version", 73)
                        .unwrap();
                    false
                }
                "bad-sql" => {
                    let mut rules = tx.open_table(RULES).unwrap();
                    let key = rules
                        .iter()
                        .unwrap()
                        .next()
                        .unwrap()
                        .unwrap()
                        .0
                        .value()
                        .to_owned();
                    rules.insert(key.as_str(), "DELETE FROM d.t").unwrap();
                    false
                }
                "orphan-role" => {
                    tx.open_table(RULES)
                        .unwrap()
                        .insert("ffffffffffffffff/d.t", "SELECT a FROM d.t")
                        .unwrap();
                    false
                }
                "orphan-grant-time" => {
                    tx.open_table(GRANT_TIMES)
                        .unwrap()
                        .insert("ffffffffffffffff/ffffffffffffffff", 1)
                        .unwrap();
                    false
                }
                _ => unreachable!(),
            };
            tx.commit().unwrap();
            drop(db);
        }
        assert!(Engine::open(&fixture.path).is_err(), "{corruption}");
    }
}

#[test]
#[ignore = "requires MORS_OLD_BINARY pointing at a v73 reader"]
fn previous_reader_refuses_v74() {
    let mut fixture = Fixture::new();
    let mut admin = fixture.session();
    for statement in [
        "CREATE ROLE r",
        "CREATE DATABASE d",
        "CREATE TABLE d.t(a INT)",
        "ALTER ROLE r ADD RULE \"SELECT a FROM d.t\" ON TABLE d.t",
    ] {
        sql(&mut admin, statement);
    }
    drop(admin);
    fixture.engine.take();
    let output = std::process::Command::new(std::env::var("MORS_OLD_BINARY").unwrap())
        .args(["serve", "--data"])
        .arg(&fixture.path)
        .args(["--listen", "127.0.0.1:0", "--user", "root"])
        .env("MORS_PASSWORD", "synthetic")
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("unsupported storage format"));
    fixture.engine = Some(Engine::open(&fixture.path).unwrap());
}
