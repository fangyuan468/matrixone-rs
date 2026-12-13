mod common;
#[path = "common/physical.rs"]
#[allow(dead_code)]
mod physical;

use common::{Fixture, sql};
use mors_kernel::engine::Engine;

#[test]
fn names_survive_restart_and_remain_tenant_and_case_sensitive() {
    let mut fixture = Fixture::new();
    let engine = fixture.engine.as_ref().unwrap();
    engine.initialize_bootstrap("root", [7; 20]).unwrap();
    let mut sys = engine.session();
    sql(&mut sys, "CREATE USER 'ROOT' IDENTIFIED BY 'synthetic'");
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
        sql(&mut admin, "CREATE ROLE r");
        sql(&mut admin, "CREATE USER `Ü$X/甲` IDENTIFIED BY 'synthetic'");
        sql(
            &mut admin,
            "CREATE USER 'MiX$Name' IDENTIFIED BY 'synthetic'",
        );
        sql(&mut admin, "GRANT r TO `Ü$X/甲`");
        if account == "a" {
            sql(&mut admin, "ALTER USER `Ü$X/甲` LOCK");
        }
    }
    drop(sys);
    fixture.engine.take();
    fixture.engine = Some(Engine::open(&fixture.path).unwrap());
    let engine = fixture.engine.as_ref().unwrap();
    assert_eq!(engine.bootstrap_verifier().unwrap(), [7; 20]);
    assert!(
        engine
            .internal_account_user("sys", "ROOT", None)
            .unwrap()
            .is_some()
    );
    assert!(
        engine
            .internal_account_user("sys", "root", None)
            .unwrap()
            .is_none()
    );
    assert!(engine.internal_account_user("a", "ü$x/甲", None).is_err());
    assert!(
        engine
            .internal_account_user("b", "ü$x/甲", Some("r"))
            .unwrap()
            .is_some()
    );
    assert!(
        engine
            .internal_account_user("b", "Ü$X/甲", None)
            .unwrap()
            .is_none()
    );
    assert!(
        engine
            .internal_account_user("a", "MiX$Name", None)
            .unwrap()
            .is_some()
    );
    assert!(
        engine
            .internal_account_user("a", "mix$name", None)
            .unwrap()
            .is_none()
    );
    let mut admin = engine.session_for_tenant(1).unwrap();
    sql(&mut admin, "DROP USER `Ü$X/甲`, 'MiX$Name'");
    sql(&mut admin, "CREATE USER `Ü$X/甲` IDENTIFIED BY 'synthetic'");
    assert!(
        engine
            .internal_account_user("a", "ü$x/甲", None)
            .unwrap()
            .is_some()
    );
    assert!(
        engine
            .internal_account_user("b", "ü$x/甲", Some("r"))
            .unwrap()
            .is_some()
    );
    let mut sys = engine.session();
    sql(&mut sys, "DROP USER 'ROOT'");
    assert_eq!(engine.bootstrap_verifier().unwrap(), [7; 20]);
    drop((admin, sys));
    fixture.engine.take();
    fixture.engine = Some(Engine::open(&fixture.path).unwrap());
}

#[test]
fn old_format_rejects_an_extended_user_key() {
    let mut fixture = Fixture::new();
    let mut sys = fixture.session();
    sql(&mut sys, "CREATE USER `ü$x` IDENTIFIED BY 'synthetic'");
    drop(sys);
    fixture.engine.take();
    physical::open(&fixture.path)
        .put(physical::key("format", b"version"), 31u64.to_le_bytes())
        .unwrap();
    assert!(Engine::open(&fixture.path).is_err());
}
