mod common;
#[cfg(feature = "rocks-sql")]
#[path = "common/physical.rs"]
#[allow(dead_code)]
mod physical;

use common::{Fixture, sql};
use mors_kernel::engine::{Cell, Engine};
#[cfg(not(feature = "rocks-sql"))]
use redb::{Database, TableDefinition};

#[test]
fn scoped_display_and_connect_follow_roles_and_revocation() {
    let mut fixture = Fixture::new();
    let engine = fixture.engine.as_ref().unwrap();
    let mut admin = engine.session();
    for statement in [
        "CREATE ROLE r,base,secondary",
        "CREATE USER u IDENTIFIED BY 'synthetic' DEFAULT ROLE r",
        "CREATE USER p IDENTIFIED BY 'synthetic'",
        "CREATE DATABASE d",
        "CREATE DATABASE e",
        "CREATE TABLE d.t (a INT)",
        "CREATE TABLE e.u (a INT)",
    ] {
        sql(&mut admin, statement);
    }
    let identity = |name| {
        engine
            .internal_account_user("sys", name, None)
            .unwrap()
            .unwrap()
            .session
    };
    let mut user = engine.session_for_user(identity("u")).unwrap();
    let mut public = engine.session_for_user(identity("p")).unwrap();
    assert!(user.execute("USE d", &[], false).is_err());
    assert!(user.execute("SHOW DATABASES", &[], false).is_err());
    sql(&mut user, "SET SECONDARY ROLE ALL");
    sql(&mut user, "USE d");
    sql(&mut user, "SET SECONDARY ROLE NONE");
    assert!(user.execute("USE e", &[], false).is_err());
    sql(&mut public, "USE d");
    assert!(public.execute("SHOW DATABASES", &[], false).is_err());
    assert!(
        admin
            .execute("REVOKE CONNECT ON ACCOUNT * FROM public", &[], false)
            .is_err()
    );
    assert!(
        admin
            .execute("GRANT CONNECT ON ACCOUNT * TO r,missing", &[], false)
            .is_err()
    );
    assert!(user.execute("USE d", &[], false).is_err());
    sql(&mut admin, "GRANT CONNECT ON ACCOUNT * TO r");
    sql(&mut admin, "GRANT SHOW DATABASES ON ACCOUNT * TO r");
    sql(&mut admin, "GRANT SHOW TABLES ON DATABASE d TO r");
    sql(&mut user, "USE d");
    let databases = sql(&mut user, "SHOW DATABASES");
    assert!(databases.rows.contains(&vec![Cell::Text("d".into())]));
    let tables = sql(&mut user, "SHOW TABLES");
    assert_eq!(tables.rows, vec![vec![Cell::Text("t".into())]]);
    assert_eq!(tables.columns[0].name, "Tables_in_d");
    sql(&mut user, "USE e");
    assert!(user.execute("SHOW TABLES", &[], false).is_err());
    sql(&mut admin, "GRANT CREATE TABLE ON DATABASE * TO r");
    sql(&mut admin, "GRANT SHOW TABLES ON DATABASE *.* TO r");
    sql(&mut admin, "GRANT SHOW TABLES ON DATABASE * TO r");
    sql(&mut admin, "REVOKE SHOW TABLES ON DATABASE * FROM r");
    assert_eq!(
        sql(&mut user, "SHOW TABLES").rows,
        vec![vec![Cell::Text("u".into())]]
    );
    sql(&mut admin, "REVOKE CREATE TABLE ON DATABASE * FROM r");
    assert_eq!(sql(&mut user, "SHOW TABLES").rows.len(), 1);
    sql(&mut admin, "REVOKE SHOW TABLES ON DATABASE *.* FROM r");
    assert!(user.execute("SHOW TABLES", &[], false).is_err());
    sql(&mut admin, "REVOKE CONNECT ON ACCOUNT * FROM r");
    sql(&mut admin, "REVOKE SHOW DATABASES ON ACCOUNT * FROM r");
    assert!(user.execute("USE d", &[], false).is_err());
    assert!(user.execute("SHOW DATABASES", &[], false).is_err());
    sql(&mut admin, "GRANT CONNECT ON ACCOUNT * TO base");
    sql(&mut admin, "GRANT SHOW DATABASES ON ACCOUNT * TO base");
    sql(&mut admin, "GRANT SHOW TABLES ON DATABASE d TO base");
    sql(&mut admin, "GRANT base TO r");
    sql(&mut user, "USE d");
    assert!(!sql(&mut user, "SHOW DATABASES").rows.is_empty());
    assert_eq!(sql(&mut user, "SHOW TABLES").rows.len(), 1);
    sql(&mut admin, "REVOKE base FROM r");
    assert!(user.execute("USE e", &[], false).is_err());
    sql(&mut admin, "GRANT CONNECT ON ACCOUNT * TO secondary");
    sql(&mut admin, "GRANT secondary TO u");
    sql(&mut user, "SET SECONDARY ROLE ALL");
    sql(&mut user, "USE e");
    sql(&mut user, "SET SECONDARY ROLE NONE");
    assert!(user.execute("USE d", &[], false).is_err());
    drop((admin, user, public));
    fixture.engine.take();
    fixture.engine = Some(Engine::open(&fixture.path).unwrap());
    let engine = fixture.engine.as_ref().unwrap();
    let mut admin = engine.session();
    sql(&mut admin, "GRANT base TO r");
    let identity = engine
        .internal_account_user("sys", "u", Some("r"))
        .unwrap()
        .unwrap()
        .session;
    let mut user = engine.session_for_user(identity).unwrap();
    sql(&mut user, "USE d");
    assert_eq!(sql(&mut user, "SHOW TABLES").rows.len(), 1);
    sql(&mut admin, "DROP DATABASE d");
    sql(&mut admin, "CREATE DATABASE d");
    sql(&mut user, "USE d");
    assert!(user.execute("SHOW TABLES", &[], false).is_err());
    sql(&mut admin, "DROP ROLE base");
    sql(&mut admin, "CREATE ROLE base");
    sql(&mut admin, "GRANT base TO r");
    assert!(user.execute("USE e", &[], false).is_err());
}

#[test]
fn tenant_deletion_preserves_other_tenant_display_grants() {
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
            "GRANT CONNECT ON ACCOUNT * TO r",
            "GRANT SHOW TABLES ON DATABASE d TO r",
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
    sql(&mut user, "USE d");
    assert_eq!(
        sql(&mut user, "SHOW TABLES").rows,
        vec![vec![Cell::Text("t".into())]]
    );
}

#[test]
fn invalid_v16_privilege_metadata_is_rejected_on_restart() {
    #[cfg(not(feature = "rocks-sql"))]
    const GRANTS: TableDefinition<&str, u8> =
        TableDefinition::new("database_create_table_grants_v1");
    for (key, marker) in [
        ("@/0000000000000001", 2),
        ("d/0000000000000001", 4),
        ("@/0000000000000001", 16),
        ("d/0000000000000001", 0),
    ] {
        let mut fixture = Fixture::new();
        let mut admin = fixture.session();
        sql(&mut admin, "CREATE ROLE r");
        sql(&mut admin, "CREATE DATABASE d");
        sql(&mut admin, "GRANT CONNECT ON ACCOUNT * TO r");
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
#[ignore = "requires MORS_OLD_BINARY pointing at a v15 reader"]
fn previous_reader_refuses_v16() {
    let mut fixture = Fixture::new();
    let mut admin = fixture.session();
    sql(&mut admin, "CREATE ROLE r");
    sql(&mut admin, "GRANT CONNECT ON ACCOUNT * TO r");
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
