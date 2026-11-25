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
fn account_scope_delegation_and_individual_revocation() {
    let mut fixture = Fixture::new();
    let engine = fixture.engine.as_ref().unwrap();
    let mut admin = engine.session();
    for statement in [
        "CREATE ROLE worker,recipient,target",
        "CREATE USER actor IDENTIFIED BY 'synthetic' DEFAULT ROLE worker",
        "CREATE DATABASE securedb",
        "CREATE TABLE securedb.t (id INT)",
        "GRANT ALL ON ACCOUNT * TO worker",
    ] {
        sql(&mut admin, statement);
    }
    let identity = engine
        .internal_account_user("sys", "actor", None)
        .unwrap()
        .unwrap()
        .session;
    let mut actor = engine.session_for_user(identity).unwrap();
    for statement in [
        "CREATE ROLE created",
        "CREATE USER created_user IDENTIFIED BY 'synthetic' DEFAULT ROLE target",
        "CREATE DATABASE own_db",
        "USE securedb",
    ] {
        sql(&mut actor, statement);
    }
    for statement in [
        "SHOW TABLES",
        "SELECT * FROM securedb.t",
        "CREATE TABLE securedb.denied (id INT)",
        "GRANT ALL ON ACCOUNT * TO recipient",
        "GRANT CREATE USER ON ACCOUNT * TO recipient",
    ] {
        assert!(actor.execute(statement, &[], false).is_err(), "{statement}");
    }
    sql(
        &mut admin,
        "GRANT ALL ON ACCOUNT * TO worker WITH GRANT OPTION",
    );
    sql(&mut admin, "GRANT ALL ON ACCOUNT * TO worker");
    assert!(
        actor
            .execute("GRANT ALL ON ACCOUNT * TO recipient", &[], false)
            .is_err()
    );
    sql(
        &mut admin,
        "GRANT ALL ON ACCOUNT * TO worker WITH GRANT OPTION",
    );
    for statement in [
        "GRANT ALL ON ACCOUNT * TO recipient WITH GRANT OPTION",
        "GRANT CREATE USER ON ACCOUNT * TO recipient",
        "GRANT CREATE DATABASE ON ACCOUNT * TO recipient",
        "GRANT MANAGE GRANTS ON ACCOUNT * TO recipient",
        "GRANT DROP DATABASE ON ACCOUNT * TO recipient",
    ] {
        sql(&mut actor, statement);
    }
    assert!(
        actor
            .execute("GRANT CREATE TABLE ON DATABASE * TO recipient", &[], false)
            .is_err()
    );
    assert!(
        actor
            .execute("REVOKE CREATE USER ON ACCOUNT * FROM recipient", &[], false)
            .is_err()
    );
    sql(&mut admin, "GRANT CREATE USER ON ACCOUNT * TO worker");
    sql(&mut admin, "REVOKE ALL ON ACCOUNT * FROM worker");
    assert!(actor.execute("CREATE ROLE denied", &[], false).is_err());
    sql(&mut actor, "CREATE USER retained IDENTIFIED BY 'synthetic'");
    sql(&mut admin, "REVOKE CREATE USER ON ACCOUNT * FROM worker");
    assert!(
        actor
            .execute(
                "CREATE USER denied_user IDENTIFIED BY 'synthetic'",
                &[],
                false
            )
            .is_err()
    );
    drop((actor, admin));
    fixture.engine.take();
    fixture.engine = Some(Engine::open(&fixture.path).unwrap());
    let engine = fixture.engine.as_ref().unwrap();
    let mut admin = engine.session();
    sql(
        &mut admin,
        "CREATE USER recipient_user IDENTIFIED BY 'synthetic' DEFAULT ROLE recipient",
    );
    let identity = engine
        .internal_account_user("sys", "recipient_user", None)
        .unwrap()
        .unwrap()
        .session;
    let mut recipient = engine.session_for_user(identity).unwrap();
    sql(&mut recipient, "CREATE ROLE after_restart");
    sql(&mut recipient, "GRANT ALL ON ACCOUNT * TO target");
}

#[test]
fn inheritance_secondary_roles_and_tenant_isolation() {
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
            "CREATE ROLE worker,base,target",
            "CREATE USER actor IDENTIFIED BY 'synthetic' DEFAULT ROLE worker",
            "GRANT base TO actor",
        ] {
            sql(&mut admin, statement);
        }
        if account == "a" {
            sql(
                &mut admin,
                "GRANT ALL ON ACCOUNT * TO base WITH GRANT OPTION",
            );
            sql(&mut admin, "GRANT base TO worker");
            let identity = engine
                .internal_account_user(account, "actor", None)
                .unwrap()
                .unwrap()
                .session;
            let mut actor = engine.session_for_user(identity).unwrap();
            sql(&mut actor, "CREATE ROLE inherited_role");
            assert!(
                actor
                    .execute("GRANT ALL ON ACCOUNT * TO target", &[], false)
                    .is_err()
            );
            sql(&mut admin, "GRANT base TO worker WITH GRANT OPTION");
            sql(&mut actor, "GRANT ALL ON ACCOUNT * TO target");
            sql(&mut admin, "REVOKE base FROM worker");
            assert!(
                actor
                    .execute("CREATE ROLE denied_role", &[], false)
                    .is_err()
            );
            sql(&mut actor, "SET SECONDARY ROLE ALL");
            sql(&mut actor, "CREATE ROLE secondary_role");
            sql(&mut actor, "GRANT ALL ON ACCOUNT * TO target");
        }
    }
    let identity = engine
        .internal_account_user("b", "actor", None)
        .unwrap()
        .unwrap()
        .session;
    let mut other = engine.session_for_user(identity).unwrap();
    assert!(
        other
            .execute("CREATE ROLE denied_other", &[], false)
            .is_err()
    );
    sql(&mut system, "DROP ACCOUNT a");
    drop((other, system));
    fixture.engine.take();
    fixture.engine = Some(Engine::open(&fixture.path).unwrap());
}

#[test]
fn old_and_corrupt_account_all_markers_fail_closed() {
    for (version, bits) in [(25_u64, 1_u8), (26, 2)] {
        let mut fixture = Fixture::new();
        let mut admin = fixture.session();
        sql(&mut admin, "CREATE ROLE r");
        sql(&mut admin, "GRANT ALL ON ACCOUNT * TO r");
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
fn corrupt_account_all_marker_at_current_version_fails_closed() {
    let mut fixture = Fixture::new();
    let mut admin = fixture.session();
    sql(&mut admin, "CREATE ROLE r");
    sql(&mut admin, "GRANT ALL ON ACCOUNT * TO r");
    drop(admin);
    fixture.engine.take();
    {
        let db = physical::open(&fixture.path);
        let table = "database_create_table_grants_v1";
        let key = physical::keys_in(&db, table).into_iter().next().unwrap();
        db.put(physical::key(table, key.as_bytes()), [2]).unwrap();
    }
    let error = match Engine::open(&fixture.path) {
        Ok(_) => panic!("corrupt account grant was accepted"),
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
#[ignore = "requires MORS_OLD_BINARY pointing at a v25 reader"]
fn previous_reader_refuses_v26() {
    let mut fixture = Fixture::new();
    let mut admin = fixture.session();
    sql(&mut admin, "CREATE ROLE r");
    sql(&mut admin, "GRANT ALL ON ACCOUNT * TO r WITH GRANT OPTION");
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
