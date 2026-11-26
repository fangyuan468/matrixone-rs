mod common;
#[cfg(feature = "rocks-sql")]
#[path = "common/physical.rs"]
#[allow(dead_code)]
mod physical;

use common::{Fixture, sql};
use mors_kernel::engine::Engine;
#[cfg(not(feature = "rocks-sql"))]
use redb::TableDefinition;

#[cfg(not(feature = "rocks-sql"))]
const FORMAT: TableDefinition<&str, u64> = TableDefinition::new("format");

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
    #[cfg(feature = "rocks-sql")]
    physical::open(&fixture.path)
        .put(physical::key("format", b"version"), 31u64.to_le_bytes())
        .unwrap();
    #[cfg(not(feature = "rocks-sql"))]
    {
        let db = redb::Database::open(fixture.path.join("mors.redb")).unwrap();
        let tx = db.begin_write().unwrap();
        tx.open_table(FORMAT)
            .unwrap()
            .insert("version", 31)
            .unwrap();
        tx.commit().unwrap();
        drop(db);
    }
    assert!(Engine::open(&fixture.path).is_err());
}

#[test]
#[ignore = "requires MORS_OLD_BINARY pointing at a v31 reader"]
fn previous_reader_refuses_v32_after_preserving_v31_data() {
    let mut fixture = Fixture::new();
    let mut sys = fixture.session();
    sql(&mut sys, "CREATE USER legacy IDENTIFIED BY 'synthetic'");
    sql(&mut sys, "ALTER USER legacy LOCK");
    sql(&mut sys, "CREATE TABLE keep_me (id INT)");
    sql(&mut sys, "INSERT INTO keep_me VALUES (7)");
    drop(sys);
    fixture.engine.take();
    let old = std::env::var("MORS_OLD_BINARY").unwrap();
    let log = fixture.path.join("v31-reader.log");
    let mut child = std::process::Command::new(&old)
        .args(["serve", "--data"])
        .arg(&fixture.path)
        .args(["--listen", "127.0.0.1:0", "--user", "root"])
        .env("MORS_PASSWORD", "synthetic")
        .stderr(std::process::Stdio::from(
            std::fs::File::create(&log).unwrap(),
        ))
        .spawn()
        .unwrap();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(15);
    while !std::fs::read_to_string(&log)
        .unwrap()
        .contains("listening on")
    {
        assert!(
            child.try_wait().unwrap().is_none(),
            "{}",
            std::fs::read_to_string(&log).unwrap()
        );
        assert!(std::time::Instant::now() < deadline, "old reader timed out");
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    child.kill().unwrap();
    child.wait().unwrap();
    fixture.engine = Some(Engine::open(&fixture.path).unwrap());
    let engine = fixture.engine.as_ref().unwrap();
    assert!(engine.internal_account_user("sys", "legacy", None).is_err());
    let mut sys = engine.session();
    sql(&mut sys, "CREATE USER 'MiX$Name' IDENTIFIED BY 'synthetic'");
    sql(&mut sys, "SELECT * FROM keep_me");
    drop(sys);
    fixture.engine.take();
    let output = std::process::Command::new(old)
        .args(["serve", "--data"])
        .arg(&fixture.path)
        .args(["--listen", "127.0.0.1:0", "--user", "root"])
        .env("MORS_PASSWORD", "synthetic")
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("unsupported storage format"));
    fixture.engine = Some(Engine::open(&fixture.path).unwrap());
    let engine = fixture.engine.as_ref().unwrap();
    assert!(engine.internal_account_user("sys", "legacy", None).is_err());
    assert!(
        engine
            .internal_account_user("sys", "MiX$Name", None)
            .unwrap()
            .is_some()
    );
    sql(&mut engine.session(), "SELECT * FROM keep_me");
}
