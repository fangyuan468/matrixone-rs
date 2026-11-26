mod common;
#[cfg(feature = "rocks-sql")]
#[path = "common/physical.rs"]
#[allow(dead_code)]
mod physical;

use common::{Fixture, sql};
use mors_kernel::engine::Engine;
#[cfg(not(feature = "rocks-sql"))]
use redb::{Database, ReadableTable, TableDefinition};

#[cfg(not(feature = "rocks-sql"))]
const ALL: TableDefinition<&str, u8> = TableDefinition::new("table_all_grants_v1");

#[test]
fn upgrade_from_database_all_preserves_existing_privileges() {
    let mut fixture = Fixture::new();
    let mut admin = fixture.session();
    for statement in [
        "CREATE ROLE r",
        "CREATE USER u IDENTIFIED BY 'synthetic' DEFAULT ROLE r",
        "CREATE DATABASE d",
        "CREATE TABLE d.t (id INT)",
        "GRANT ALL ON DATABASE d TO r",
    ] {
        sql(&mut admin, statement);
    }
    drop(admin);
    fixture.engine.take();
    fixture.engine = Some(Engine::open(&fixture.path).unwrap());
    let mut admin = fixture.session();
    sql(&mut admin, "GRANT ALL ON TABLE d.t TO r");
    drop(admin);
    fixture.engine.take();
    fixture.engine = Some(Engine::open(&fixture.path).unwrap());
    let engine = fixture.engine.as_ref().unwrap();
    let identity = engine
        .internal_account_user("sys", "u", None)
        .unwrap()
        .unwrap()
        .session;
    let mut user = engine.session_for_user(identity).unwrap();
    sql(&mut user, "CREATE TABLE d.new_t (id INT)");
    sql(&mut user, "SELECT * FROM d.t");
}

#[test]
fn scoped_delegation_and_ownership_survive_restart_without_escalation() {
    let mut fixture = Fixture::new();
    let engine = fixture.engine.as_ref().unwrap();
    let mut admin = engine.session();
    for statement in [
        "CREATE ROLE worker,recipient,base",
        "CREATE USER actor IDENTIFIED BY 'synthetic' DEFAULT ROLE worker",
        "CREATE USER nextuser IDENTIFIED BY 'synthetic' DEFAULT ROLE recipient",
        "CREATE DATABASE d",
        "CREATE DATABASE otherdb",
        "CREATE TABLE d.t (id INT)",
        "CREATE TABLE d.other (id INT)",
        "CREATE TABLE otherdb.t (id INT)",
        "GRANT CREATE TABLE ON DATABASE d TO worker",
    ] {
        sql(&mut admin, statement);
    }
    let identity = engine
        .internal_account_user("sys", "actor", None)
        .unwrap()
        .unwrap()
        .session;
    let mut actor = engine.session_for_user(identity).unwrap();
    let identity = engine
        .internal_account_user("sys", "nextuser", None)
        .unwrap()
        .unwrap()
        .session;
    let mut next = engine.session_for_user(identity).unwrap();
    sql(&mut actor, "CREATE TABLE d.owned (id INT)");
    sql(&mut actor, "GRANT ALL ON TABLE d.owned TO recipient");
    sql(&mut next, "INSERT INTO d.owned VALUES (7)");
    sql(&mut admin, "GRANT ALL ON TABLE d.t TO worker");
    for statement in [
        "SELECT * FROM d.t",
        "INSERT INTO d.t VALUES (1)",
        "UPDATE d.t SET id=2 WHERE id=1",
        "DELETE FROM d.t WHERE id=2",
    ] {
        sql(&mut actor, statement);
    }
    sql(&mut admin, "REVOKE SELECT ON TABLE d.t FROM worker");
    sql(&mut actor, "SELECT * FROM d.t");
    for statement in [
        "SELECT * FROM d.other",
        "SELECT * FROM otherdb.t",
        "GRANT ALL ON TABLE d.t TO recipient",
    ] {
        assert!(actor.execute(statement, &[], false).is_err(), "{statement}");
    }
    sql(
        &mut admin,
        "GRANT ALL ON TABLE d.t TO worker WITH GRANT OPTION",
    );
    sql(
        &mut actor,
        "GRANT ALL ON TABLE d.t TO recipient WITH GRANT OPTION",
    );
    sql(&mut actor, "GRANT SELECT ON TABLE d.t TO base");
    sql(
        &mut actor,
        "GRANT SELECT ON TABLE d.t TO base WITH GRANT OPTION",
    );
    for statement in [
        "GRANT ALL ON TABLE d.* TO recipient",
        "GRANT ALL ON TABLE d.other TO recipient",
        "REVOKE ALL ON TABLE d.t FROM recipient",
    ] {
        assert!(actor.execute(statement, &[], false).is_err(), "{statement}");
    }
    sql(&mut admin, "GRANT ALL ON TABLE d.t TO worker");
    assert!(
        actor
            .execute("GRANT ALL ON TABLE d.t TO base", &[], false)
            .is_err()
    );
    sql(&mut admin, "REVOKE ALL ON TABLE d.t FROM worker");
    assert!(actor.execute("SELECT * FROM d.t", &[], false).is_err());
    sql(&mut next, "SELECT * FROM d.t");
    drop((actor, next, admin));
    fixture.engine.take();
    fixture.engine = Some(Engine::open(&fixture.path).unwrap());
    let engine = fixture.engine.as_ref().unwrap();
    let identity = engine
        .internal_account_user("sys", "nextuser", None)
        .unwrap()
        .unwrap()
        .session;
    let mut next = engine.session_for_user(identity).unwrap();
    sql(&mut next, "SELECT * FROM d.t");
    let mut admin = engine.session();
    sql(&mut admin, "DROP TABLE d.t");
    sql(&mut admin, "CREATE TABLE d.t (id INT)");
    assert!(next.execute("SELECT * FROM d.t", &[], false).is_err());
}

#[test]
fn inheritance_secondary_tenant_and_lifecycle_are_isolated() {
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
            "CREATE ROLE worker,base,recipient",
            "CREATE USER actor IDENTIFIED BY 'synthetic' DEFAULT ROLE worker",
            "CREATE DATABASE d",
            "CREATE TABLE d.t (id INT)",
            "GRANT base TO actor",
        ] {
            sql(&mut admin, statement);
        }
        let identity = engine
            .internal_account_user(account, "actor", None)
            .unwrap()
            .unwrap()
            .session;
        let mut actor = engine.session_for_user(identity).unwrap();
        if account == "a" {
            sql(
                &mut admin,
                "GRANT ALL ON TABLE d.* TO base WITH GRANT OPTION",
            );
            sql(&mut admin, "GRANT base TO worker");
            sql(&mut actor, "SELECT * FROM d.t");
            sql(&mut actor, "GRANT ALL ON TABLE d.t TO recipient");
            sql(&mut admin, "REVOKE base FROM worker");
            assert!(actor.execute("SELECT * FROM d.t", &[], false).is_err());
            sql(&mut actor, "SET SECONDARY ROLE ALL");
            sql(&mut actor, "SELECT * FROM d.t");
            sql(&mut actor, "GRANT ALL ON TABLE d.t TO recipient");
            sql(&mut actor, "SET SECONDARY ROLE NONE");
            sql(&mut admin, "DROP ROLE base");
            assert!(actor.execute("SELECT * FROM d.t", &[], false).is_err());
            sql(&mut admin, "DROP DATABASE d");
        } else {
            assert!(actor.execute("SELECT * FROM d.t", &[], false).is_err());
        }
    }
    sql(&mut system, "DROP ACCOUNT a");
    drop(system);
    fixture.engine.take();
    fixture.engine = Some(Engine::open(&fixture.path).unwrap());
}

#[test]
fn corrupt_or_misversioned_table_all_metadata_fails_closed() {
    for (version, marker, remove_table) in [
        (27_u64, 1_u8, false),
        (28, 2, false),
        (28, 4, false),
        (28, 8, false),
        (28, 1, true),
    ] {
        let mut fixture = Fixture::new();
        let mut admin = fixture.session();
        for statement in [
            "CREATE ROLE r",
            "CREATE DATABASE d",
            "CREATE TABLE d.t (id INT)",
            "GRANT ALL ON TABLE d.t TO r",
        ] {
            sql(&mut admin, statement);
        }
        drop(admin);
        fixture.engine.take();
        #[cfg(feature = "rocks-sql")]
        {
            {
                let db = physical::open(&fixture.path);
                if remove_table {
                    physical::delete_table(&db, "table_all_grants_v1");
                } else {
                    let keys = physical::keys_in(&db, "table_all_grants_v1");
                    db.put(
                        physical::key("table_all_grants_v1", keys.first().unwrap().as_bytes()),
                        [marker],
                    )
                    .unwrap();
                }
            }
            physical::downgrade_v67_metadata(&fixture.path, version);
        }
        #[cfg(not(feature = "rocks-sql"))]
        {
            let db = Database::open(fixture.path.join("mors.redb")).unwrap();
            let tx = db.begin_write().unwrap();
            if remove_table {
                tx.delete_table(ALL).unwrap();
            } else {
                let key = {
                    let grants = tx.open_table(ALL).unwrap();
                    let (key, _) = grants.iter().unwrap().next().unwrap().unwrap();
                    key.value().to_owned()
                };
                tx.open_table(ALL)
                    .unwrap()
                    .insert(key.as_str(), marker)
                    .unwrap();
            }
            common::downgrade_v67_metadata(&tx, version);
            tx.commit().unwrap();
            drop(db);
        }
        assert!(
            Engine::open(&fixture.path).is_err(),
            "{version} {marker} {remove_table}"
        );
    }
}

#[test]
#[ignore = "requires MORS_OLD_BINARY pointing at a v27 reader"]
fn previous_reader_refuses_v28() {
    let mut fixture = Fixture::new();
    let mut admin = fixture.session();
    for statement in [
        "CREATE ROLE r",
        "CREATE DATABASE d",
        "CREATE TABLE d.t (id INT)",
        "GRANT ALL ON TABLE d.t TO r WITH GRANT OPTION",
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
