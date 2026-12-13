mod common;
#[path = "common/physical.rs"]
#[allow(dead_code)]
mod physical;

use common::{Fixture, sql};
use mors_kernel::engine::{Cell, Engine};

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
    physical::open(&fixture.path)
        .delete(physical::key("retired_role_ids_v1", &role_id.to_be_bytes()))
        .unwrap();
    assert!(Engine::open(&fixture.path).is_err());
}
