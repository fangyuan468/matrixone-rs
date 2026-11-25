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
const GRANTS: TableDefinition<&str, u8> = TableDefinition::new("database_create_table_grants_v1");
#[cfg(not(feature = "rocks-sql"))]
const FORMAT: TableDefinition<&str, u64> = TableDefinition::new("format");

#[test]
fn database_scope_does_not_grant_data_or_connect_and_delegates_only_in_scope() {
    let mut fixture = Fixture::new();
    let engine = fixture.engine.as_ref().unwrap();
    let mut admin = engine.session();
    for statement in [
        "CREATE ROLE worker,recipient",
        "CREATE USER actor IDENTIFIED BY 'synthetic' DEFAULT ROLE worker",
        "CREATE USER nextuser IDENTIFIED BY 'synthetic' DEFAULT ROLE recipient",
        "CREATE DATABASE d",
        "CREATE DATABASE otherdb",
        "CREATE TABLE d.admin_t (id INT)",
        "CREATE TABLE d.drop_t (id INT)",
        "GRANT ALL ON DATABASE d TO worker",
    ] {
        sql(&mut admin, statement);
    }
    let identity = engine
        .internal_account_user("sys", "actor", None)
        .unwrap()
        .unwrap()
        .session;
    let mut actor = engine.session_for_user(identity).unwrap();
    assert!(actor.execute("USE d", &[], false).is_err());
    sql(&mut admin, "GRANT CONNECT ON ACCOUNT * TO worker");
    sql(&mut actor, "USE d");
    for statement in [
        "SHOW TABLES",
        "CREATE TABLE d.actor_t (id INT)",
        "DROP TABLE d.drop_t",
    ] {
        sql(&mut actor, statement);
    }
    for statement in [
        "SELECT * FROM d.admin_t",
        "INSERT INTO d.admin_t VALUES (1)",
        "CREATE TABLE otherdb.denied (id INT)",
        "DROP DATABASE d",
        "GRANT ALL ON DATABASE d TO recipient",
    ] {
        assert!(actor.execute(statement, &[], false).is_err(), "{statement}");
    }
    sql(
        &mut admin,
        "GRANT ALL ON DATABASE d TO worker WITH GRANT OPTION",
    );
    for statement in [
        "GRANT ALL ON DATABASE d TO recipient WITH GRANT OPTION",
        "GRANT CREATE TABLE ON DATABASE d TO recipient",
        "GRANT DROP TABLE ON DATABASE d TO recipient",
        "GRANT SHOW TABLES ON DATABASE d TO recipient",
    ] {
        sql(&mut actor, statement);
    }
    for statement in [
        "GRANT ALL ON DATABASE * TO recipient",
        "GRANT ALL ON DATABASE otherdb TO recipient",
        "GRANT SELECT ON TABLE d.admin_t TO recipient",
        "REVOKE ALL ON DATABASE d FROM recipient",
    ] {
        assert!(actor.execute(statement, &[], false).is_err(), "{statement}");
    }
    sql(&mut admin, "GRANT ALL ON DATABASE d TO worker");
    assert!(
        actor
            .execute("GRANT ALL ON DATABASE d TO recipient", &[], false)
            .is_err()
    );
    sql(&mut admin, "REVOKE ALL ON DATABASE d FROM worker");
    assert!(
        actor
            .execute("CREATE TABLE d.denied (id INT)", &[], false)
            .is_err()
    );
    let identity = engine
        .internal_account_user("sys", "nextuser", None)
        .unwrap()
        .unwrap()
        .session;
    let mut recipient = engine.session_for_user(identity).unwrap();
    sql(&mut recipient, "CREATE TABLE d.after_revoke (id INT)");
    drop((actor, recipient, admin));
    fixture.engine.take();
    fixture.engine = Some(Engine::open(&fixture.path).unwrap());
    let engine = fixture.engine.as_ref().unwrap();
    let identity = engine
        .internal_account_user("sys", "nextuser", None)
        .unwrap()
        .unwrap()
        .session;
    let mut recipient = engine.session_for_user(identity).unwrap();
    sql(&mut recipient, "CREATE TABLE d.after_restart (id INT)");
    let mut admin = engine.session();
    sql(&mut admin, "DROP DATABASE d");
    sql(&mut admin, "CREATE DATABASE d");
    assert!(
        recipient
            .execute("CREATE TABLE d.after_recreate (id INT)", &[], false)
            .is_err()
    );
}

#[test]
fn wildcard_inheritance_secondary_and_tenant_isolation() {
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
            "CREATE DATABASE d",
            "CREATE USER actor IDENTIFIED BY 'synthetic' DEFAULT ROLE worker",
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
            sql(&mut admin, "GRANT ALL ON DATABASE * TO worker");
            sql(&mut admin, "REVOKE ALL ON DATABASE *.* FROM worker");
            sql(&mut actor, "CREATE TABLE d.wild_t (id INT)");
            sql(&mut admin, "REVOKE ALL ON DATABASE * FROM worker");
            assert!(
                actor
                    .execute("CREATE TABLE d.denied_t (id INT)", &[], false)
                    .is_err()
            );
            sql(
                &mut admin,
                "GRANT ALL ON DATABASE d TO base WITH GRANT OPTION",
            );
            sql(&mut admin, "GRANT base TO worker");
            sql(&mut actor, "GRANT ALL ON DATABASE d TO recipient");
            sql(&mut admin, "REVOKE base FROM worker");
            assert!(
                actor
                    .execute("CREATE TABLE d.denied_again (id INT)", &[], false)
                    .is_err()
            );
            sql(&mut actor, "SET SECONDARY ROLE ALL");
            sql(&mut actor, "CREATE TABLE d.secondary_t (id INT)");
            sql(&mut actor, "GRANT ALL ON DATABASE d TO recipient");
        } else {
            assert!(
                actor
                    .execute("CREATE TABLE d.denied_other (id INT)", &[], false)
                    .is_err()
            );
        }
    }
    sql(&mut system, "DROP ACCOUNT a");
    drop(system);
    fixture.engine.take();
    fixture.engine = Some(Engine::open(&fixture.path).unwrap());
}

#[test]
fn old_and_corrupt_database_all_markers_fail_closed() {
    for (version, bits) in [(26_u64, 4_u8), (27, 8)] {
        let mut fixture = Fixture::new();
        let mut admin = fixture.session();
        sql(&mut admin, "CREATE ROLE r");
        sql(&mut admin, "CREATE DATABASE d");
        sql(&mut admin, "GRANT ALL ON DATABASE d TO r");
        drop(admin);
        fixture.engine.take();
        #[cfg(feature = "rocks-sql")]
        {
            let db = physical::open(&fixture.path);
            let table = "database_create_table_grants_v1";
            let key = physical::keys_in(&db, table).into_iter().next().unwrap();
            db.put(physical::key(table, key.as_bytes()), [bits])
                .unwrap();
            db.put(physical::key("format", b"version"), version.to_le_bytes())
                .unwrap();
        }
        #[cfg(not(feature = "rocks-sql"))]
        {
            let db = Database::open(fixture.path.join("mors.redb")).unwrap();
            let tx = db.begin_write().unwrap();
            let key = {
                let grants = tx.open_table(GRANTS).unwrap();
                let (key, _) = grants.iter().unwrap().next().unwrap().unwrap();
                key.value().to_owned()
            };
            tx.open_table(GRANTS)
                .unwrap()
                .insert(key.as_str(), bits)
                .unwrap();
            tx.open_table(FORMAT)
                .unwrap()
                .insert("version", version)
                .unwrap();
            tx.commit().unwrap();
            drop(db);
        }
        assert!(Engine::open(&fixture.path).is_err(), "{version} {bits}");
    }
}

#[cfg(feature = "rocks-sql")]
#[test]
fn corrupt_database_all_marker_at_current_version_fails_closed() {
    let mut fixture = Fixture::new();
    let mut admin = fixture.session();
    sql(&mut admin, "CREATE ROLE r");
    sql(&mut admin, "CREATE DATABASE d");
    sql(&mut admin, "GRANT ALL ON DATABASE d TO r");
    drop(admin);
    fixture.engine.take();
    {
        let db = physical::open(&fixture.path);
        let table = "database_create_table_grants_v1";
        let key = physical::keys_in(&db, table).into_iter().next().unwrap();
        db.put(physical::key(table, key.as_bytes()), [8]).unwrap();
    }
    let error = match Engine::open(&fixture.path) {
        Ok(_) => panic!("corrupt database grant was accepted"),
        Err(error) => error,
    };
    assert!(
        error
            .message
            .contains("invalid database privilege metadata"),
        "{error:?}"
    );
}

#[test]
#[ignore = "requires MORS_OLD_BINARY pointing at a v26 reader"]
fn previous_reader_refuses_v27() {
    let mut fixture = Fixture::new();
    let mut admin = fixture.session();
    sql(&mut admin, "CREATE ROLE r");
    sql(&mut admin, "CREATE DATABASE d");
    sql(&mut admin, "GRANT ALL ON DATABASE d TO r WITH GRANT OPTION");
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
