mod common;
#[cfg(feature = "rocks-sql")]
#[path = "common/physical.rs"]
#[allow(dead_code)]
mod physical;

use common::{Fixture, sql};
use mors_kernel::engine::Engine;
#[cfg(not(feature = "rocks-sql"))]
use redb::{Database, TableDefinition};

#[test]
fn scoped_grants_inherit_revoke_and_follow_database_lifecycle() {
    let mut fixture = Fixture::new();
    let engine = fixture.engine.as_ref().unwrap();
    let mut admin = engine.session();
    for statement in [
        "CREATE ROLE owner,worker,base,other",
        "CREATE USER own IDENTIFIED BY 'synthetic', work IDENTIFIED BY 'synthetic'",
        "GRANT owner TO own",
        "GRANT worker TO work",
        "GRANT CREATE DATABASE ON ACCOUNT * TO owner",
    ] {
        sql(&mut admin, statement);
    }
    let identity = |user, role| {
        engine
            .internal_account_user("sys", user, Some(role))
            .unwrap()
            .unwrap()
            .session
    };
    let mut owner = engine.session_for_user(identity("own", "owner")).unwrap();
    let mut worker = engine.session_for_user(identity("work", "worker")).unwrap();
    sql(&mut owner, "CREATE DATABASE d");
    sql(&mut owner, "CREATE DATABASE other_db");
    assert_eq!(
        admin
            .execute(
                "GRANT CREATE TABLE ON DATABASE missing TO worker",
                &[],
                false
            )
            .unwrap_err()
            .code,
        20101
    );
    assert!(
        admin
            .execute(
                "GRANT CREATE TABLE ON DATABASE d TO worker,missing",
                &[],
                false
            )
            .is_err()
    );
    assert!(
        worker
            .execute("CREATE TABLE d.denied (a INT)", &[], false)
            .is_err()
    );
    sql(&mut admin, "GRANT CREATE TABLE ON DATABASE d TO worker");
    assert!(worker.execute("USE d", &[], false).is_err());
    sql(&mut worker, "CREATE TABLE d.owned (a INT)");
    sql(&mut worker, "INSERT INTO d.owned VALUES (1)");
    assert!(
        worker
            .execute("CREATE TABLE other_db.denied (a INT)", &[], false)
            .is_err()
    );
    sql(&mut admin, "REVOKE CREATE TABLE ON DATABASE d FROM worker");
    assert!(
        worker
            .execute("CREATE TABLE d.denied (a INT)", &[], false)
            .is_err()
    );
    assert_eq!(sql(&mut worker, "SELECT * FROM d.owned").rows.len(), 1);
    sql(&mut worker, "DROP TABLE d.owned");
    sql(&mut admin, "GRANT CREATE TABLE ON DATABASE d TO worker");
    sql(&mut worker, "CREATE TABLE d.owned (a INT)");
    sql(&mut owner, "DROP TABLE d.owned");
    // A rolled-back DROP DATABASE must retain both the database and its grants.
    sql(&mut owner, "SET autocommit=0");
    sql(&mut owner, "DROP DATABASE d");
    sql(&mut owner, "ROLLBACK");
    sql(&mut owner, "SET autocommit=1");
    sql(&mut worker, "CREATE TABLE d.after_rollback (a INT)");
    sql(&mut owner, "DROP DATABASE d");
    sql(&mut owner, "CREATE DATABASE d");
    assert!(
        worker
            .execute("CREATE TABLE d.denied (a INT)", &[], false)
            .is_err()
    );
    for scope in ["*", "*.*"] {
        sql(
            &mut admin,
            &format!("GRANT CREATE TABLE ON DATABASE {scope} TO worker"),
        );
        sql(
            &mut worker,
            &format!(
                "CREATE TABLE d.{} (a INT)",
                if scope == "*" { "star" } else { "starstar" }
            ),
        );
        sql(
            &mut admin,
            &format!("REVOKE CREATE TABLE ON DATABASE {scope} FROM worker"),
        );
        assert!(
            worker
                .execute("CREATE TABLE d.denied (a INT)", &[], false)
                .is_err()
        );
    }
    for (first, second) in [("*", "*.*"), ("*.*", "*")] {
        sql(
            &mut admin,
            &format!("GRANT CREATE TABLE ON DATABASE {first} TO worker"),
        );
        sql(
            &mut admin,
            &format!("GRANT CREATE TABLE ON DATABASE {second} TO worker"),
        );
        sql(
            &mut admin,
            &format!("REVOKE CREATE TABLE ON DATABASE {second} FROM worker"),
        );
        sql(
            &mut worker,
            &format!(
                "CREATE TABLE d.{} (a INT)",
                if first == "*" {
                    "first_star"
                } else {
                    "first_starstar"
                }
            ),
        );
        sql(
            &mut admin,
            &format!("REVOKE CREATE TABLE ON DATABASE {first} FROM worker"),
        );
        assert!(
            worker
                .execute("CREATE TABLE d.denied (a INT)", &[], false)
                .is_err()
        );
    }
    sql(&mut admin, "GRANT CREATE TABLE ON DATABASE d TO base");
    sql(&mut admin, "GRANT base TO worker");
    sql(&mut worker, "CREATE TABLE d.inherited (a INT)");
    drop((admin, owner, worker));
    fixture.engine.take();
    fixture.engine = Some(Engine::open(&fixture.path).unwrap());
    let engine = fixture.engine.as_ref().unwrap();
    let identity = engine
        .internal_account_user("sys", "work", Some("worker"))
        .unwrap()
        .unwrap()
        .session;
    let mut worker = engine.session_for_user(identity).unwrap();
    sql(&mut worker, "CREATE TABLE d.after_restart (a INT)");
    let mut admin = engine.session();
    sql(&mut admin, "DROP ROLE base");
    sql(&mut admin, "CREATE ROLE base");
    sql(&mut admin, "GRANT base TO worker");
    assert!(
        worker
            .execute("CREATE TABLE d.denied (a INT)", &[], false)
            .is_err()
    );
    drop((admin, worker));
    fixture.engine.take();
    fixture.engine = Some(Engine::open(&fixture.path).unwrap());
}

#[test]
fn account_deletion_keeps_other_tenant_grants() {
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
            "GRANT CREATE TABLE ON DATABASE d TO r",
        ] {
            sql(&mut admin, statement);
        }
    }
    sql(&mut sys, "DROP ACCOUNT a");
    drop(sys);
    fixture.engine.take();
    fixture.engine = Some(Engine::open(&fixture.path).unwrap());
    let engine = fixture.engine.as_ref().unwrap();
    assert!(
        engine
            .internal_account_user("a", "u", None)
            .unwrap()
            .is_none()
    );
    let identity = engine
        .internal_account_user("b", "u", None)
        .unwrap()
        .unwrap()
        .session;
    let mut user = engine.session_for_user(identity).unwrap();
    sql(&mut user, "CREATE TABLE d.kept (a INT)");
}

#[test]
fn orphan_or_corrupt_database_grants_fail_closed() {
    #[cfg(not(feature = "rocks-sql"))]
    const GRANTS: TableDefinition<&str, u8> =
        TableDefinition::new("database_create_table_grants_v1");
    for (key, marker) in [
        ("d/000000000000ffff", 1),
        ("missing/0000000000000001", 1),
        ("d/0000000000000001", 2),
        ("malformed", 1),
    ] {
        let mut fixture = Fixture::new();
        let mut admin = fixture.session();
        sql(&mut admin, "CREATE ROLE r");
        sql(&mut admin, "CREATE DATABASE d");
        sql(&mut admin, "GRANT CREATE TABLE ON DATABASE d TO r");
        drop(admin);
        fixture.engine.take();
        #[cfg(feature = "rocks-sql")]
        {
            let db = physical::open(&fixture.path);
            assert!(
                db.get(b"\0database_create_table_grants_v1")
                    .unwrap()
                    .is_some()
            );
            db.put(
                physical::key("database_create_table_grants_v1", key.as_bytes()),
                [marker],
            )
            .unwrap();
        }
        #[cfg(not(feature = "rocks-sql"))]
        {
            let db = Database::open(fixture.path.join("mors.redb")).unwrap();
            let tx = db.begin_write().unwrap();
            tx.open_table(GRANTS).unwrap().insert(key, marker).unwrap();
            tx.commit().unwrap();
            drop(db);
        }
        assert!(Engine::open(&fixture.path).is_err(), "{key} {marker}");
    }
}

#[test]
fn duplicate_wildcard_catalog_is_rejected_on_reopen() {
    #[cfg(not(feature = "rocks-sql"))]
    const GRANTS: TableDefinition<&str, u8> =
        TableDefinition::new("database_create_table_grants_v1");
    let mut fixture = Fixture::new();
    let mut admin = fixture.session();
    sql(&mut admin, "CREATE ROLE r");
    sql(&mut admin, "GRANT CREATE TABLE ON DATABASE * TO r");
    drop(admin);
    fixture.engine.take();
    #[cfg(feature = "rocks-sql")]
    {
        let db = physical::open(&fixture.path);
        assert!(
            db.get(b"\0database_create_table_grants_v1")
                .unwrap()
                .is_some()
        );
        db.put(
            physical::key("database_create_table_grants_v1", b"*.*/0000000000000001"),
            [1],
        )
        .unwrap();
    }
    #[cfg(not(feature = "rocks-sql"))]
    {
        let db = Database::open(fixture.path.join("mors.redb")).unwrap();
        let tx = db.begin_write().unwrap();
        tx.open_table(GRANTS)
            .unwrap()
            .insert("*.*/0000000000000001", 1)
            .unwrap();
        tx.commit().unwrap();
        drop(db);
    }
    assert!(Engine::open(&fixture.path).is_err());
}

#[test]
#[ignore = "requires MORS_OLD_BINARY pointing at a v14 reader"]
fn previous_reader_refuses_v15() {
    let mut fixture = Fixture::new();
    let mut admin = fixture.session();
    sql(&mut admin, "CREATE ROLE r");
    sql(&mut admin, "CREATE DATABASE d");
    sql(&mut admin, "GRANT CREATE TABLE ON DATABASE d TO r");
    drop(admin);
    fixture.engine.take();
    let output = std::process::Command::new(std::env::var("MORS_OLD_BINARY").unwrap())
        .args(["serve", "--data"])
        .arg(&fixture.path)
        .args(["--listen", "127.0.0.1:0"])
        .env("MORS_PASSWORD", "synthetic")
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("unsupported storage format"));
    fixture.engine = Some(Engine::open(&fixture.path).unwrap());
}
