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
const GRANTS: TableDefinition<&str, u8> = TableDefinition::new("account_management_grants_v1");

#[test]
fn grants_control_real_user_and_role_operations_across_restart() {
    let mut fixture = Fixture::new();
    let engine = fixture.engine.as_ref().unwrap();
    let mut admin = engine.session();
    for statement in [
        "CREATE ROLE worker,base,secondary",
        "CREATE USER actor IDENTIFIED BY 'synthetic' DEFAULT ROLE worker",
        "GRANT secondary TO actor",
    ] {
        sql(&mut admin, statement);
    }
    let identity = engine
        .internal_account_user("sys", "actor", None)
        .unwrap()
        .unwrap()
        .session;
    let mut actor = engine.session_for_user(identity).unwrap();
    let create = "CREATE USER first IDENTIFIED BY 'synthetic'";
    assert!(actor.execute(create, &[], false).is_err());
    assert!(
        admin
            .execute(
                "GRANT CREATE USER ON ACCOUNT * TO worker,missing",
                &[],
                false
            )
            .is_err()
    );
    assert!(actor.execute(create, &[], false).is_err());
    sql(&mut admin, "GRANT CREATE USER ON ACCOUNT * TO worker");
    sql(&mut actor, create);
    assert!(
        actor
            .execute("ALTER USER first IDENTIFIED BY 'synthetic-new'", &[], false)
            .is_err()
    );
    assert!(actor.execute("DROP USER first", &[], false).is_err());
    assert!(
        actor
            .execute(
                "CREATE USER privileged IDENTIFIED BY 'synthetic' DEFAULT ROLE worker",
                &[],
                false
            )
            .is_err()
    );
    assert!(actor.execute("GRANT worker TO first", &[], false).is_err());
    sql(&mut admin, "GRANT ALTER USER ON ACCOUNT * TO worker");
    sql(&mut actor, "ALTER USER first IDENTIFIED BY 'synthetic-new'");
    sql(
        &mut admin,
        "REVOKE IF EXISTS ALTER USER ON ACCOUNT * FROM worker,missing",
    );
    assert!(
        actor
            .execute("ALTER USER first IDENTIFIED BY 'synthetic'", &[], false)
            .is_err()
    );
    sql(&mut admin, "GRANT DROP USER ON ACCOUNT * TO worker");
    sql(&mut actor, "DROP USER first");
    sql(&mut admin, "REVOKE CREATE USER ON ACCOUNT * FROM worker");
    assert!(actor.execute(create, &[], false).is_err());
    sql(&mut admin, "GRANT CREATE USER ON ACCOUNT * TO base");
    sql(&mut admin, "GRANT base TO worker");
    sql(&mut actor, create);
    sql(&mut admin, "REVOKE base FROM worker");
    assert!(
        actor
            .execute("CREATE USER second IDENTIFIED BY 'synthetic'", &[], false)
            .is_err()
    );
    sql(&mut admin, "GRANT CREATE USER ON ACCOUNT * TO secondary");
    assert!(
        actor
            .execute("CREATE USER second IDENTIFIED BY 'synthetic'", &[], false)
            .is_err()
    );
    sql(&mut actor, "SET SECONDARY ROLE ALL");
    sql(&mut actor, "CREATE USER second IDENTIFIED BY 'synthetic'");
    sql(&mut admin, "REVOKE CREATE USER ON ACCOUNT * FROM secondary");
    assert!(
        actor
            .execute("CREATE USER third IDENTIFIED BY 'synthetic'", &[], false)
            .is_err()
    );
    sql(&mut admin, "GRANT CREATE ROLE ON ACCOUNT * TO worker");
    sql(&mut actor, "CREATE ROLE created");
    assert!(actor.execute("DROP ROLE created", &[], false).is_err());
    sql(&mut admin, "GRANT DROP ROLE ON ACCOUNT * TO worker");
    sql(&mut actor, "DROP ROLE created");
    sql(&mut admin, "REVOKE DROP ROLE ON ACCOUNT * FROM worker");
    assert!(actor.execute("DROP ROLE base", &[], false).is_err());
    // A subsequent v18 feature must never downgrade the v19 directory.
    sql(&mut admin, "CREATE DATABASE d");
    sql(&mut admin, "CREATE TABLE d.t (a INT)");
    sql(&mut admin, "GRANT SELECT ON TABLE d.t TO worker");
    drop((admin, actor));
    fixture.engine.take();
    fixture.engine = Some(Engine::open(&fixture.path).unwrap());
    let engine = fixture.engine.as_ref().unwrap();
    let identity = engine
        .internal_account_user("sys", "actor", None)
        .unwrap()
        .unwrap()
        .session;
    let mut actor = engine.session_for_user(identity).unwrap();
    sql(&mut actor, "CREATE ROLE after_restart");
    assert!(
        actor
            .execute("DROP ROLE after_restart", &[], false)
            .is_err()
    );
    let mut admin = engine.session();
    sql(&mut admin, "DROP ROLE worker");
    sql(&mut admin, "CREATE ROLE worker");
    sql(&mut admin, "GRANT worker TO actor");
    let identity = engine
        .internal_account_user("sys", "actor", Some("worker"))
        .unwrap()
        .unwrap()
        .session;
    let mut actor = engine.session_for_user(identity).unwrap();
    assert!(
        actor
            .execute("CREATE ROLE not_inherited", &[], false)
            .is_err()
    );
}

#[test]
fn invalid_directory_records_fail_closed() {
    for corruption in ["missing", "unknown-bit", "zero", "orphan", "wrong-tenant"] {
        let mut fixture = Fixture::new();
        let mut admin = fixture.session();
        sql(&mut admin, "CREATE ROLE r");
        sql(&mut admin, "GRANT CREATE USER ON ACCOUNT * TO r");
        drop(admin);
        fixture.engine.take();
        #[cfg(feature = "rocks-sql")]
        {
            let db = physical::open(&fixture.path);
            let table = "account_management_grants_v1";
            if corruption == "missing" {
                for key in physical::keys_in(&db, table) {
                    db.delete(physical::key(table, key.as_bytes())).unwrap();
                }
                db.delete(b"\0account_management_grants_v1").unwrap();
            } else {
                let (key, bits) = match corruption {
                    "unknown-bit" => ("0000000000000001", 128),
                    "zero" => ("0000000000000001", 0),
                    "orphan" => ("000000000000fabc", 1),
                    "wrong-tenant" => ("\x010000000000000001/0000000000000001", 1),
                    _ => unreachable!(),
                };
                db.put(physical::key(table, key.as_bytes()), [bits])
                    .unwrap();
            }
        }
        #[cfg(not(feature = "rocks-sql"))]
        {
            let db = Database::open(fixture.path.join("mors.redb")).unwrap();
            let tx = db.begin_write().unwrap();
            if corruption == "missing" {
                tx.delete_table(GRANTS).unwrap();
            } else {
                let mut grants = tx.open_table(GRANTS).unwrap();
                match corruption {
                    "unknown-bit" => {
                        grants.insert("0000000000000001", 128).unwrap();
                    }
                    "zero" => {
                        grants.insert("0000000000000001", 0).unwrap();
                    }
                    "orphan" => {
                        grants.insert("000000000000fabc", 1).unwrap();
                    }
                    "wrong-tenant" => {
                        grants
                            .insert("\x010000000000000001/0000000000000001", 1)
                            .unwrap();
                    }
                    _ => unreachable!(),
                }
            }
            tx.commit().unwrap();
            drop(db);
        }
        assert!(Engine::open(&fixture.path).is_err(), "{corruption}");
    }
}

#[test]
fn management_is_isolated_between_tenants_and_cannot_modify_admins() {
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
            "CREATE ROLE r",
            "CREATE USER u IDENTIFIED BY 'synthetic' DEFAULT ROLE r",
        ] {
            sql(&mut admin, statement);
        }
        if account == "a" {
            sql(&mut admin, "GRANT CREATE USER ON ACCOUNT * TO r");
            sql(&mut admin, "GRANT ALTER USER ON ACCOUNT * TO r");
        }
    }
    for account in ["a", "b"] {
        let identity = engine
            .internal_account_user(account, "u", None)
            .unwrap()
            .unwrap()
            .session;
        let mut user = engine.session_for_user(identity).unwrap();
        assert_eq!(
            user.execute("CREATE USER person IDENTIFIED BY 'synthetic'", &[], false)
                .is_ok(),
            account == "a"
        );
        assert!(
            user.execute("ALTER USER admin IDENTIFIED BY 'synthetic-new'", &[], false)
                .is_err()
        );
    }
    sql(&mut system, "DROP ACCOUNT a");
    drop(system);
    fixture.engine.take();
    fixture.engine = Some(Engine::open(&fixture.path).unwrap());
    let engine = fixture.engine.as_ref().unwrap();
    let identity = engine
        .internal_account_user("b", "u", None)
        .unwrap()
        .unwrap()
        .session;
    let mut user = engine.session_for_user(identity).unwrap();
    assert!(
        user.execute("CREATE USER person IDENTIFIED BY 'synthetic'", &[], false)
            .is_err()
    );
}

#[test]
#[ignore = "requires MORS_OLD_BINARY pointing at a v18 reader"]
fn previous_reader_refuses_v19_after_table_grant() {
    let mut fixture = Fixture::new();
    let mut admin = fixture.session();
    for statement in [
        "CREATE ROLE r",
        "GRANT CREATE USER ON ACCOUNT * TO r",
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
