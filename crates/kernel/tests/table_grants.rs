mod common;
#[cfg(feature = "rocks-sql")]
#[path = "common/physical.rs"]
#[allow(dead_code)]
mod physical;

use common::{Fixture, sql};
use mors_kernel::engine::Engine;
#[cfg(not(feature = "rocks-sql"))]
use redb::{Database, TableDefinition};

#[cfg(not(feature = "rocks-sql"))]
const GRANTS: TableDefinition<&str, u8> = TableDefinition::new("table_data_grants_v1");
#[cfg(not(feature = "rocks-sql"))]
const EXTENDED_GRANTS: TableDefinition<&str, u8> = TableDefinition::new("table_extended_grants_v1");
#[cfg(not(feature = "rocks-sql"))]
const BOOTSTRAP: TableDefinition<&str, &[u8]> = TableDefinition::new("system_bootstrap_v1");

#[test]
fn scoped_grants_follow_roles_objects_transactions_and_restart() {
    let mut fixture = Fixture::new();
    let engine = fixture.engine.as_ref().unwrap();
    let mut admin = engine.session();
    for statement in [
        "CREATE ROLE r,base",
        "CREATE USER u IDENTIFIED BY 'synthetic'",
        "GRANT r TO u",
        "CREATE DATABASE d",
        "CREATE DATABASE e",
        "CREATE TABLE d.t (a INT)",
        "CREATE TABLE d.other (a INT)",
        "CREATE TABLE e.t (a INT)",
        "INSERT INTO d.t VALUES (1)",
    ] {
        sql(&mut admin, statement);
    }
    let identity = engine
        .internal_account_user("sys", "u", Some("r"))
        .unwrap()
        .unwrap()
        .session;
    let mut user = engine.session_for_user(identity).unwrap();
    assert!(user.execute("SELECT * FROM d.t", &[], false).is_err());
    assert!(
        admin
            .execute("GRANT SELECT ON TABLE d.t TO r,missing", &[], false)
            .is_err()
    );
    assert!(user.execute("SELECT * FROM d.t", &[], false).is_err());
    sql(
        &mut admin,
        "GRANT SELECT,INSERT,UPDATE,DELETE ON TABLE d.t TO r",
    );
    assert_eq!(sql(&mut user, "SELECT * FROM d.t").rows.len(), 1);
    sql(&mut user, "INSERT INTO d.t VALUES (2)");
    sql(&mut user, "UPDATE d.t SET a=3 WHERE a=2");
    sql(&mut user, "DELETE FROM d.t WHERE a=3");
    assert!(user.execute("SELECT * FROM d.other", &[], false).is_err());
    sql(
        &mut admin,
        "REVOKE INSERT,UPDATE,DELETE ON TABLE d.t FROM r",
    );
    assert!(
        user.execute("INSERT INTO d.t VALUES (2)", &[], false)
            .is_err()
    );
    assert_eq!(sql(&mut user, "SELECT * FROM d.t").rows.len(), 1);
    sql(&mut admin, "SET autocommit=0");
    sql(&mut admin, "DROP TABLE d.t");
    sql(&mut admin, "ROLLBACK");
    sql(&mut admin, "SET autocommit=1");
    assert_eq!(sql(&mut user, "SELECT * FROM d.t").rows.len(), 1);
    drop((admin, user));
    fixture.engine.take();
    fixture.engine = Some(Engine::open(&fixture.path).unwrap());
    let engine = fixture.engine.as_ref().unwrap();
    let identity = engine
        .internal_account_user("sys", "u", Some("r"))
        .unwrap()
        .unwrap()
        .session;
    let mut user = engine.session_for_user(identity).unwrap();
    assert_eq!(sql(&mut user, "SELECT * FROM d.t").rows.len(), 1);
    // A standalone v18 directory can register its initial identity later.
    engine.initialize_bootstrap("root", [7; 20]).unwrap();
    let mut admin = engine.session();
    sql(&mut admin, "DROP TABLE d.t");
    sql(&mut admin, "CREATE TABLE d.t (a INT)");
    assert!(user.execute("SELECT * FROM d.t", &[], false).is_err());
    sql(&mut admin, "GRANT SELECT ON TABLE d.* TO base");
    sql(&mut admin, "GRANT base TO r");
    sql(&mut user, "SELECT * FROM d.t");
    assert!(user.execute("SELECT * FROM e.t", &[], false).is_err());
    sql(&mut admin, "DROP DATABASE d");
    sql(&mut admin, "CREATE DATABASE d");
    sql(&mut admin, "CREATE TABLE d.t (a INT)");
    assert!(user.execute("SELECT * FROM d.t", &[], false).is_err());
    sql(&mut admin, "GRANT SELECT ON TABLE *.* TO base");
    sql(&mut user, "SELECT * FROM e.t");
    sql(&mut admin, "DROP ROLE base");
    sql(&mut admin, "CREATE ROLE base");
    sql(&mut admin, "GRANT base TO r");
    assert!(user.execute("SELECT * FROM e.t", &[], false).is_err());
    drop((admin, user));
    fixture.engine.take();
    fixture.engine = Some(Engine::open(&fixture.path).unwrap());
    assert_eq!(
        fixture
            .engine
            .as_ref()
            .unwrap()
            .bootstrap_verifier()
            .unwrap(),
        [7; 20]
    );
}

#[test]
fn grants_are_isolated_by_tenant_and_account_deletion() {
    let mut fixture = Fixture::new();
    let engine = fixture.engine.as_ref().unwrap();
    let mut sys = engine.session();
    for account in ["a", "b"] {
        sql(
            &mut sys,
            &format!("CREATE ACCOUNT {account} ADMIN_NAME admin IDENTIFIED BY 'synthetic'"),
        );
        let tenant = engine
            .internal_account_admin(account, "admin")
            .unwrap()
            .unwrap()
            .tenant;
        let mut admin = engine.session_for_tenant(tenant).unwrap();
        for statement in [
            "CREATE ROLE r",
            "CREATE USER u IDENTIFIED BY 'synthetic' DEFAULT ROLE r",
            "CREATE DATABASE d",
            "CREATE TABLE d.t (a INT)",
        ] {
            sql(&mut admin, statement);
        }
        if account == "a" {
            sql(&mut admin, "GRANT SELECT,TRUNCATE ON TABLE *.* TO r");
        }
    }
    let session = |account| {
        let identity = engine
            .internal_account_user(account, "u", None)
            .unwrap()
            .unwrap()
            .session;
        engine.session_for_user(identity).unwrap()
    };
    let mut a = session("a");
    let mut b = session("b");
    sql(&mut a, "SELECT * FROM d.t");
    sql(&mut a, "TRUNCATE TABLE d.t");
    assert!(b.execute("SELECT * FROM d.t", &[], false).is_err());
    assert!(b.execute("TRUNCATE TABLE d.t", &[], false).is_err());
    let tenant_b = engine
        .internal_account_admin("b", "admin")
        .unwrap()
        .unwrap()
        .tenant;
    sql(
        &mut engine.session_for_tenant(tenant_b).unwrap(),
        "GRANT SELECT ON TABLE d.t TO r",
    );
    sql(&mut sys, "DROP ACCOUNT a");
    drop((sys, a, b));
    fixture.engine.take();
    fixture.engine = Some(Engine::open(&fixture.path).unwrap());
    let engine = fixture.engine.as_ref().unwrap();
    let identity = engine
        .internal_account_user("b", "u", None)
        .unwrap()
        .unwrap()
        .session;
    sql(
        &mut engine.session_for_user(identity).unwrap(),
        "SELECT * FROM d.t",
    );
}

#[test]
fn truncate_grant_is_revoked_and_cleaned_with_its_objects_across_restart() {
    let mut fixture = Fixture::new();
    let engine = fixture.engine.as_ref().unwrap();
    let mut admin = engine.session();
    for statement in [
        "CREATE ROLE r,base",
        "CREATE USER u IDENTIFIED BY 'synthetic' DEFAULT ROLE r",
        "GRANT base TO r",
        "CREATE DATABASE d",
        "CREATE TABLE d.t(a INT)",
        "CREATE TABLE d.other(a INT)",
        "GRANT SELECT,TRUNCATE ON TABLE d.t TO base",
    ] {
        sql(&mut admin, statement);
    }
    let identity = engine
        .internal_account_user("sys", "u", None)
        .unwrap()
        .unwrap()
        .session;
    let mut user = engine.session_for_user(identity).unwrap();
    sql(&mut user, "TRUNCATE d.t");
    assert!(user.execute("TRUNCATE d.other", &[], false).is_err());
    drop((admin, user));
    fixture.engine.take();
    fixture.engine = Some(Engine::open(&fixture.path).unwrap());
    let engine = fixture.engine.as_ref().unwrap();
    let identity = engine
        .internal_account_user("sys", "u", None)
        .unwrap()
        .unwrap()
        .session;
    let mut user = engine.session_for_user(identity).unwrap();
    let mut admin = engine.session();
    sql(&mut user, "TRUNCATE d.t");
    sql(&mut admin, "REVOKE TRUNCATE ON TABLE d.t FROM base");
    assert!(user.execute("TRUNCATE d.t", &[], false).is_err());
    sql(&mut user, "SELECT * FROM d.t");
    sql(&mut admin, "GRANT TRUNCATE ON TABLE d.t TO base");
    sql(&mut admin, "DROP TABLE d.t");
    sql(&mut admin, "CREATE TABLE d.t(a INT)");
    assert!(user.execute("TRUNCATE d.t", &[], false).is_err());
    sql(&mut admin, "GRANT TRUNCATE ON TABLE d.* TO base");
    sql(&mut user, "TRUNCATE d.t");
    sql(&mut admin, "DROP DATABASE d");
    sql(&mut admin, "CREATE DATABASE d");
    sql(&mut admin, "CREATE TABLE d.t(a INT)");
    assert!(user.execute("TRUNCATE d.t", &[], false).is_err());
    sql(&mut admin, "GRANT TRUNCATE ON TABLE *.* TO base");
    sql(&mut user, "TRUNCATE d.t");
    sql(&mut admin, "DROP ROLE base");
    sql(&mut admin, "CREATE ROLE base");
    sql(&mut admin, "GRANT base TO r");
    assert!(user.execute("TRUNCATE d.t", &[], false).is_err());
    drop((admin, user));
    fixture.engine.take();
    fixture.engine = Some(Engine::open(&fixture.path).unwrap());
}

#[test]
fn corrupt_extended_privileges_fail_closed() {
    for corruption in ["missing", "invalid-marker", "old-version", "orphan-role"] {
        let mut fixture = Fixture::new();
        let mut admin = fixture.session();
        for statement in [
            "CREATE ROLE r",
            "CREATE DATABASE d",
            "CREATE TABLE d.t(a INT)",
            "GRANT TRUNCATE ON TABLE d.t TO r",
        ] {
            sql(&mut admin, statement);
        }
        drop(admin);
        fixture.engine.take();
        #[cfg(feature = "rocks-sql")]
        {
            if corruption == "old-version" {
                physical::downgrade_v67_metadata(&fixture.path, 41);
            } else {
                let db = physical::open(&fixture.path);
                let table = "table_extended_grants_v1";
                match corruption {
                    "missing" => physical::delete_table(&db, table),
                    "invalid-marker" => db
                        .put(physical::key(table, b"d.t/0000000000000001"), [2u8])
                        .unwrap(),
                    "orphan-role" => db
                        .put(physical::key(table, b"d.t/000000000000fabc"), [1u8])
                        .unwrap(),
                    _ => unreachable!(),
                }
            }
        }
        #[cfg(not(feature = "rocks-sql"))]
        {
            let db = Database::open(fixture.path.join("mors.redb")).unwrap();
            let tx = db.begin_write().unwrap();
            match corruption {
                "missing" => {
                    tx.delete_table(EXTENDED_GRANTS).unwrap();
                }
                "old-version" => {
                    common::downgrade_v67_metadata(&tx, 41);
                }
                "invalid-marker" => {
                    tx.open_table(EXTENDED_GRANTS)
                        .unwrap()
                        .insert("d.t/0000000000000001", 2)
                        .unwrap();
                }
                "orphan-role" => {
                    tx.open_table(EXTENDED_GRANTS)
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

#[test]
fn delayed_bootstrap_refuses_existing_system_user_collision() {
    let mut fixture = Fixture::new();
    let engine = fixture.engine.as_ref().unwrap();
    let mut admin = engine.session();
    for statement in [
        "CREATE USER root IDENTIFIED BY 'synthetic'",
        "CREATE ROLE r",
        "CREATE DATABASE d",
        "CREATE TABLE d.t (a INT)",
        "GRANT SELECT ON TABLE d.t TO r",
    ] {
        sql(&mut admin, statement);
    }
    drop(admin);
    assert!(engine.initialize_bootstrap("root", [1; 20]).is_err());
    fixture.engine.take();
    fixture.engine = Some(Engine::open(&fixture.path).unwrap());
    let engine = fixture.engine.as_ref().unwrap();
    assert!(engine.initialize_bootstrap("root", [1; 20]).is_err());
    engine.initialize_bootstrap("other", [2; 20]).unwrap();
    assert_eq!(engine.bootstrap_verifier().unwrap(), [2; 20]);
}

#[test]
fn corrupt_privilege_and_uninitialized_identity_metadata_fail_closed() {
    for corruption in [
        "missing-grants",
        "invalid-marker",
        "orphan-table",
        "orphan-role",
        "missing-bootstrap",
        "invalid-uninitialized",
    ] {
        let mut fixture = Fixture::new();
        let mut admin = fixture.session();
        for statement in [
            "CREATE ROLE r",
            "CREATE DATABASE d",
            "CREATE TABLE d.t (a INT)",
            "GRANT SELECT ON TABLE d.t TO r",
        ] {
            sql(&mut admin, statement);
        }
        drop(admin);
        fixture.engine.take();
        #[cfg(feature = "rocks-sql")]
        {
            let db = physical::open(&fixture.path);
            match corruption {
                "missing-grants" => physical::delete_table(&db, "table_data_grants_v1"),
                "missing-bootstrap" => physical::delete_table(&db, "system_bootstrap_v1"),
                "invalid-uninitialized" => db
                    .put(
                        physical::key("system_bootstrap_v1", b"uninitialized"),
                        [2u8],
                    )
                    .unwrap(),
                "invalid-marker" => db
                    .put(
                        physical::key("table_data_grants_v1", b"d.t/0000000000000001"),
                        [0xf0u8],
                    )
                    .unwrap(),
                "orphan-table" => db
                    .put(
                        physical::key("table_data_grants_v1", b"d.missing/0000000000000001"),
                        [1u8],
                    )
                    .unwrap(),
                "orphan-role" => db
                    .put(
                        physical::key("table_data_grants_v1", b"d.t/000000000000fabc"),
                        [1u8],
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
                "missing-grants" => {
                    tx.delete_table(GRANTS).unwrap();
                }
                "missing-bootstrap" => {
                    tx.delete_table(BOOTSTRAP).unwrap();
                }
                "invalid-uninitialized" => {
                    tx.open_table(BOOTSTRAP)
                        .unwrap()
                        .insert("uninitialized", &[2][..])
                        .unwrap();
                }
                other => {
                    let mut grants = tx.open_table(GRANTS).unwrap();
                    let role = 1u64;
                    let key = format!("d.t/{role:016x}");
                    match other {
                        "invalid-marker" => {
                            grants.insert(key.as_str(), 0xf0).unwrap();
                        }
                        "orphan-table" => {
                            grants
                                .insert(format!("d.missing/{role:016x}").as_str(), 1)
                                .unwrap();
                        }
                        "orphan-role" => {
                            grants.insert("d.t/000000000000fabc", 1).unwrap();
                        }
                        _ => unreachable!(),
                    }
                }
            }
            tx.commit().unwrap();
            drop(db);
        }
        assert!(Engine::open(&fixture.path).is_err(), "{corruption}");
    }
}

#[test]
#[ignore = "requires MORS_OLD_BINARY pointing at a v17 reader"]
fn previous_reader_refuses_v18() {
    let mut fixture = Fixture::new();
    let engine = fixture.engine.as_ref().unwrap();
    engine.initialize_bootstrap("root", [1; 20]).unwrap();
    let mut admin = engine.session();
    for statement in [
        "CREATE ROLE r",
        "CREATE DATABASE d",
        "CREATE TABLE d.t (a INT)",
        "GRANT SELECT ON TABLE d.t TO r",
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
