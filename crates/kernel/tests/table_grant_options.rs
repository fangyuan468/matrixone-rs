mod common;
#[cfg(feature = "rocks-sql")]
#[path = "common/physical.rs"]
#[allow(dead_code)]
mod physical;

use common::{Fixture, sql};
use mors_kernel::engine::{Engine, Session};
#[cfg(not(feature = "rocks-sql"))]
use redb::{Database, ReadableTable, TableDefinition};
use std::sync::Arc;

#[cfg(not(feature = "rocks-sql"))]
const OPTIONS: TableDefinition<&str, u8> = TableDefinition::new("table_data_grant_options_v1");
#[cfg(not(feature = "rocks-sql"))]
const GRANTS: TableDefinition<&str, u8> = TableDefinition::new("table_data_grants_v1");

fn user(engine: &Arc<Engine>, name: &str) -> Session {
    let identity = engine
        .internal_account_user("sys", name, None)
        .unwrap()
        .unwrap();
    engine.session_for_user(identity.session).unwrap()
}

#[test]
fn inherited_delegation_revoke_and_object_cleanup_survive_restart() {
    let mut fixture = Fixture::new();
    let engine = fixture.engine.as_ref().unwrap();
    let mut admin = engine.session();
    for statement in [
        "CREATE ROLE base,worker,recipient,third",
        "CREATE USER actor IDENTIFIED BY 'synthetic' DEFAULT ROLE worker",
        "CREATE USER receiver IDENTIFIED BY 'synthetic' DEFAULT ROLE recipient",
        "CREATE DATABASE d",
        "CREATE TABLE d.t (id INT)",
        "CREATE TABLE d.other (id INT)",
        "GRANT base TO worker",
    ] {
        sql(&mut admin, statement);
    }
    let mut actor = user(engine, "actor");
    let mut receiver = user(engine, "receiver");
    assert!(
        actor
            .execute("GRANT SELECT ON TABLE d.t TO recipient", &[], false)
            .is_err()
    );
    sql(
        &mut admin,
        "GRANT SELECT ON TABLE d.t TO base WITH GRANT OPTION",
    );
    sql(&mut admin, "GRANT INSERT ON TABLE d.t TO base");
    assert!(
        actor
            .execute("GRANT SELECT,INSERT ON TABLE d.t TO recipient", &[], false)
            .is_err()
    );
    assert!(receiver.execute("SELECT * FROM d.t", &[], false).is_err());
    assert!(
        actor
            .execute("GRANT SELECT ON TABLE d.other TO recipient", &[], false)
            .is_err()
    );
    assert!(
        actor
            .execute("GRANT SELECT ON TABLE d.* TO recipient", &[], false)
            .is_err()
    );
    sql(
        &mut actor,
        "GRANT SELECT ON TABLE d.t TO recipient WITH GRANT OPTION",
    );
    sql(&mut receiver, "GRANT SELECT ON TABLE d.t TO third");
    sql(
        &mut admin,
        "GRANT INSERT,TRUNCATE ON TABLE d.* TO base WITH GRANT OPTION",
    );
    sql(
        &mut actor,
        "GRANT INSERT,TRUNCATE ON TABLE d.t TO recipient",
    );
    sql(&mut receiver, "INSERT INTO d.t VALUES (1)");
    sql(&mut receiver, "TRUNCATE d.t");
    sql(&mut admin, "REVOKE SELECT ON TABLE d.t FROM base");
    assert!(
        actor
            .execute("GRANT SELECT ON TABLE d.t TO third", &[], false)
            .is_err()
    );
    sql(&mut receiver, "SELECT * FROM d.t");
    drop((actor, receiver, admin));
    fixture.engine.take();
    fixture.engine = Some(Engine::open(&fixture.path).unwrap());
    let engine = fixture.engine.as_ref().unwrap();
    let mut admin = engine.session();
    let mut actor = user(engine, "actor");
    let mut receiver = user(engine, "receiver");
    sql(&mut actor, "GRANT TRUNCATE ON TABLE d.other TO third");
    sql(&mut receiver, "GRANT SELECT ON TABLE d.t TO third");
    sql(&mut admin, "GRANT INSERT ON TABLE d.* TO base");
    assert!(
        actor
            .execute("GRANT INSERT ON TABLE d.t TO third", &[], false)
            .is_err()
    );
    sql(&mut admin, "GRANT base TO actor");
    sql(&mut admin, "REVOKE base FROM worker");
    assert!(
        actor
            .execute("GRANT TRUNCATE ON TABLE d.other TO third", &[], false)
            .is_err()
    );
    sql(&mut actor, "SET SECONDARY ROLE ALL");
    sql(&mut actor, "GRANT TRUNCATE ON TABLE d.other TO third");
    sql(&mut actor, "SET SECONDARY ROLE NONE");
    sql(&mut admin, "DROP TABLE d.t");
    sql(&mut admin, "CREATE TABLE d.t (id INT)");
    assert!(
        receiver
            .execute("GRANT SELECT ON TABLE d.t TO third", &[], false)
            .is_err()
    );
    sql(&mut admin, "DROP DATABASE d");
    sql(&mut admin, "DROP ROLE base");
    drop((actor, receiver, admin));
    fixture.engine.take();
    fixture.engine = Some(Engine::open(&fixture.path).unwrap());
}

#[test]
fn multiple_roles_and_scope_spelling_preserve_option_boundaries() {
    let fixture = Fixture::new();
    let engine = fixture.engine.as_ref().unwrap();
    let mut admin = engine.session();
    for statement in [
        "CREATE ROLE base,extra,recipient",
        "CREATE USER actor IDENTIFIED BY 'synthetic' DEFAULT ROLE base",
        "CREATE DATABASE d",
        "CREATE TABLE d.t (id INT)",
        "GRANT extra TO base",
        "USE d",
        "GRANT SELECT ON TABLE t TO base WITH GRANT OPTION",
        "GRANT INSERT ON TABLE d.t TO extra WITH GRANT OPTION",
    ] {
        sql(&mut admin, statement);
    }
    let mut actor = user(engine, "actor");
    sql(&mut actor, "GRANT SELECT,INSERT ON TABLE d.t TO recipient");
    sql(&mut admin, "GRANT SELECT ON TABLE d.t TO base");
    assert!(
        actor
            .execute("GRANT SELECT ON TABLE d.t TO recipient", &[], false)
            .is_err()
    );
    sql(
        &mut admin,
        "GRANT SELECT ON TABLE t TO base WITH GRANT OPTION",
    );
    sql(&mut admin, "REVOKE SELECT ON TABLE d.t FROM base");
    sql(&mut actor, "GRANT SELECT ON TABLE d.t TO recipient");
    sql(&mut admin, "REVOKE SELECT ON TABLE t FROM base");
    assert!(
        actor
            .execute("GRANT SELECT ON TABLE d.t TO recipient", &[], false)
            .is_err()
    );
}

#[test]
fn delegation_is_tenant_scoped_and_removed_on_account_drop() {
    let mut fixture = Fixture::new();
    let engine = fixture.engine.as_ref().unwrap();
    let mut system = engine.session();
    for account in ["a", "b"] {
        sql(
            &mut system,
            &format!("CREATE ACCOUNT {account} ADMIN_NAME admin IDENTIFIED BY 'synthetic'"),
        );
        let tenant = engine
            .internal_account_admin(account, "admin")
            .unwrap()
            .unwrap()
            .tenant;
        let mut admin = engine.session_for_tenant(tenant).unwrap();
        for statement in [
            "CREATE ROLE base,recipient",
            "CREATE USER actor IDENTIFIED BY 'synthetic' DEFAULT ROLE base",
            "CREATE DATABASE d",
            "CREATE TABLE d.t (id INT)",
        ] {
            sql(&mut admin, statement);
        }
        if account == "a" {
            sql(
                &mut admin,
                "GRANT SELECT ON TABLE d.t TO base WITH GRANT OPTION",
            );
        }
    }
    for account in ["a", "b"] {
        let identity = engine
            .internal_account_user(account, "actor", None)
            .unwrap()
            .unwrap();
        let mut actor = engine.session_for_user(identity.session).unwrap();
        assert_eq!(
            actor
                .execute("GRANT SELECT ON TABLE d.t TO recipient", &[], false)
                .is_ok(),
            account == "a"
        );
    }
    sql(&mut system, "DROP ACCOUNT a");
    drop(system);
    fixture.engine.take();
    fixture.engine = Some(Engine::open(&fixture.path).unwrap());
}

#[test]
fn corrupt_or_dangling_option_metadata_fails_closed() {
    for corruption in ["missing", "old-version", "invalid", "dangling", "orphan"] {
        let mut fixture = Fixture::new();
        let mut admin = fixture.session();
        for statement in [
            "CREATE ROLE r",
            "CREATE DATABASE d",
            "CREATE TABLE d.t (id INT)",
            "GRANT SELECT ON TABLE d.t TO r WITH GRANT OPTION",
        ] {
            sql(&mut admin, statement);
        }
        drop(admin);
        fixture.engine.take();
        #[cfg(feature = "rocks-sql")]
        {
            if corruption == "old-version" {
                physical::downgrade_v67_metadata(&fixture.path, 42);
            } else {
                let db = physical::open(&fixture.path);
                let keys = physical::keys_in(&db, "table_data_grant_options_v1");
                let key = keys.first().unwrap();
                match corruption {
                    "missing" => physical::delete_table(&db, "table_data_grant_options_v1"),
                    "invalid" => db
                        .put(
                            physical::key("table_data_grant_options_v1", key.as_bytes()),
                            [64u8],
                        )
                        .unwrap(),
                    "dangling" => db
                        .delete(physical::key("table_data_grants_v1", key.as_bytes()))
                        .unwrap(),
                    "orphan" => db
                        .put(
                            physical::key("table_data_grant_options_v1", b"d.t/000000000000fabc"),
                            [1u8],
                        )
                        .unwrap(),
                    _ => unreachable!(),
                }
            }
        }
        #[cfg(not(feature = "rocks-sql"))]
        {
            let db = Database::open(fixture.path.join("mors.redb")).unwrap();
            let tx = db.begin_write().unwrap();
            let key = {
                let options = tx.open_table(OPTIONS).unwrap();
                let (key, _) = options.iter().unwrap().next().unwrap().unwrap();
                key.value().to_owned()
            };
            match corruption {
                "missing" => {
                    tx.delete_table(OPTIONS).unwrap();
                }
                "old-version" => {
                    common::downgrade_v67_metadata(&tx, 42);
                }
                "invalid" => {
                    tx.open_table(OPTIONS)
                        .unwrap()
                        .insert(key.as_str(), 64)
                        .unwrap();
                }
                "dangling" => {
                    tx.open_table(GRANTS).unwrap().remove(key.as_str()).unwrap();
                }
                "orphan" => {
                    tx.open_table(OPTIONS)
                        .unwrap()
                        .insert("d.t/000000000000fabc", 1)
                        .unwrap();
                }
                _ => unreachable!(),
            }
            tx.commit().unwrap();
            drop(db);
        }
        assert!(Engine::open(&fixture.path).is_err(), "{corruption}");
    }
}
