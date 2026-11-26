mod common;
#[cfg(feature = "rocks-sql")]
#[path = "common/physical.rs"]
#[allow(dead_code)]
mod physical;

use common::{Fixture, sql};
use mors_kernel::engine::{Cell, Engine};
#[cfg(not(feature = "rocks-sql"))]
use redb::TableDefinition;

#[test]
fn system_role_login_deletion_recreation_and_tenant_isolation() {
    let mut fixture = Fixture::new();
    let mut sys = fixture.session();
    sql(&mut sys, "DROP ROLE IF EXISTS r");
    sql(&mut sys, "DROP USER IF EXISTS u");
    sql(&mut sys, "CREATE ROLE r");
    sql(
        &mut sys,
        "CREATE USER u IDENTIFIED BY 'synthetic' DEFAULT ROLE r",
    );
    sql(&mut sys, "GRANT CREATE DATABASE ON ACCOUNT * TO r");
    let engine = fixture.engine.as_ref().unwrap();
    let original = engine
        .internal_account_user("sys", "u", Some("r"))
        .unwrap()
        .unwrap()
        .session;
    let mut user = engine.session_for_user(original.clone()).unwrap();
    for stmt in [
        "CREATE ACCOUNT x ADMIN_NAME a IDENTIFIED BY 'synthetic'",
        "CREATE ROLE forbidden",
        "DROP ROLE r",
    ] {
        assert_eq!(
            user.execute(stmt, &[], false).unwrap_err().code,
            20101,
            "{stmt}"
        );
    }
    sql(&mut user, "CREATE DATABASE mine");
    sql(&mut user, "CREATE TABLE mine.t(id INT)");
    sql(&mut user, "INSERT INTO mine.t VALUES (42)");
    sql(
        &mut sys,
        "CREATE ACCOUNT a ADMIN_NAME admin IDENTIFIED BY 'synthetic'",
    );
    let tenant = engine
        .internal_account_admin("a", "admin")
        .unwrap()
        .unwrap()
        .tenant;
    let mut admin = engine.session_for_tenant(tenant).unwrap();
    sql(&mut admin, "CREATE ROLE r");
    sql(
        &mut admin,
        "CREATE USER u IDENTIFIED BY 'synthetic' DEFAULT ROLE r",
    );
    sql(&mut admin, "GRANT CREATE DATABASE ON ACCOUNT * TO r");
    let other = engine
        .internal_account_user("a", "u", None)
        .unwrap()
        .unwrap()
        .session;
    let mut other_user = engine.session_for_user(other).unwrap();
    sql(&mut other_user, "CREATE DATABASE mine");
    sql(&mut other_user, "CREATE TABLE mine.t(id INT)");
    sql(&mut other_user, "INSERT INTO mine.t VALUES (7)");
    sql(&mut sys, "DROP ROLE r");
    assert_eq!(
        user.execute("SELECT 1", &[], false).unwrap_err().code,
        20101
    );
    assert!(engine.internal_account_user("sys", "u", Some("r")).is_err());
    assert_eq!(
        sql(&mut other_user, "SELECT id FROM mine.t").rows,
        vec![vec![Cell::Int(7)]]
    );
    drop((sys, user, admin, other_user));
    fixture.engine.take();
    fixture.engine = Some(Engine::open(&fixture.path).unwrap());
    let engine = fixture.engine.as_ref().unwrap();
    assert!(engine.internal_account_user("sys", "u", Some("r")).is_err());
    let mut sys = engine.session();
    sql(&mut sys, "CREATE ROLE r");
    assert!(engine.internal_account_user("sys", "u", Some("r")).is_err());
    sql(&mut sys, "DROP USER u");
    sql(
        &mut sys,
        "CREATE USER u IDENTIFIED BY 'synthetic' DEFAULT ROLE r",
    );
    let replacement = engine
        .internal_account_user("sys", "u", Some("r"))
        .unwrap()
        .unwrap()
        .session;
    assert_ne!(original.user_id, replacement.user_id);
    assert_ne!(original.role_id, replacement.role_id);
    assert!(engine.session_for_user(original).is_err());
    let mut replacement = engine.session_for_user(replacement).unwrap();
    assert_eq!(
        replacement
            .execute("SELECT id FROM mine.t", &[], false)
            .unwrap_err()
            .code,
        20101
    );
    sql(&mut sys, "DROP USER u");
    assert_eq!(
        replacement
            .execute("SELECT 1", &[], false)
            .unwrap_err()
            .code,
        20101
    );
    drop((sys, replacement));
    fixture.engine.take();
    fixture.engine = Some(Engine::open(&fixture.path).unwrap());
}

#[test]
fn missing_retired_role_tombstone_is_detected() {
    let mut fixture = Fixture::new();
    let mut sys = fixture.session();
    sql(&mut sys, "CREATE ROLE r");
    sql(
        &mut sys,
        "CREATE USER u IDENTIFIED BY 'synthetic' DEFAULT ROLE r",
    );
    let engine = fixture.engine.as_ref().unwrap();
    let role_id = engine
        .internal_account_user("sys", "u", None)
        .unwrap()
        .unwrap()
        .session
        .role_id;
    sql(&mut sys, "DROP ROLE r");
    drop(sys);
    fixture.engine.take();
    #[cfg(feature = "rocks-sql")]
    physical::open(&fixture.path)
        .delete(physical::key("retired_role_ids_v1", &role_id.to_be_bytes()))
        .unwrap();
    #[cfg(not(feature = "rocks-sql"))]
    {
        let db = redb::Database::open(fixture.path.join("mors.redb")).unwrap();
        let tx = db.begin_write().unwrap();
        tx.open_table(TableDefinition::<u64, u64>::new("retired_role_ids_v1"))
            .unwrap()
            .remove(role_id)
            .unwrap();
        tx.commit().unwrap();
        drop(db);
    }
    assert!(Engine::open(&fixture.path).is_err());
}

#[test]
#[ignore = "requires MORS_OLD_BINARY pointing at a v11 reader"]
fn previous_reader_refuses_v12() {
    let mut fixture = Fixture::new();
    let mut sys = fixture.session();
    sql(&mut sys, "CREATE ROLE r");
    drop(sys);
    fixture.engine.take();
    let mut child = std::process::Command::new(std::env::var("MORS_OLD_BINARY").unwrap())
        .args(["serve", "--data"])
        .arg(&fixture.path)
        .args(["--listen", "127.0.0.1:0"])
        .env("MORS_PASSWORD", "synthetic")
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while child.try_wait().unwrap().is_none() {
        if std::time::Instant::now() >= deadline {
            child.kill().unwrap();
            child.wait().unwrap();
            panic!("old reader did not reject v12");
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    let output = child.wait_with_output().unwrap();
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("unsupported storage format"));
    fixture.engine = Some(Engine::open(&fixture.path).unwrap());
}
