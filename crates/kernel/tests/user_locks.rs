mod common;
#[cfg(feature = "rocks-sql")]
#[path = "common/physical.rs"]
#[allow(dead_code)]
mod physical;

use common::{Fixture, sql};
use mors_kernel::engine::Engine;
#[cfg(not(feature = "rocks-sql"))]
use redb::{ReadableTable, TableDefinition};

#[cfg(not(feature = "rocks-sql"))]
const LOCKS: TableDefinition<&str, u8> = TableDefinition::new("user_locks_v1");
#[cfg(not(feature = "rocks-sql"))]
const FORMAT: TableDefinition<&str, u64> = TableDefinition::new("format");

#[test]
fn locks_survive_restart_and_are_removed_with_user_and_tenant() {
    let mut fixture = Fixture::new();
    let engine = fixture.engine.as_ref().unwrap();
    engine.initialize_bootstrap("root", [7; 20]).unwrap();
    let mut sys = engine.session();
    for name in ["a", "b"] {
        sql(
            &mut sys,
            &format!("CREATE ACCOUNT {name} ADMIN_NAME admin IDENTIFIED BY 'synthetic'"),
        );
        let tenant = engine
            .internal_account_admin(name, "admin")
            .unwrap()
            .unwrap()
            .tenant;
        let mut admin = engine.session_for_tenant(tenant).unwrap();
        sql(&mut admin, "CREATE USER u IDENTIFIED BY 'synthetic'");
        if name == "a" {
            sql(&mut admin, "ALTER USER u LOCK");
            sql(&mut admin, "ALTER USER admin LOCK");
        }
    }
    sql(&mut sys, "ALTER USER root LOCK");
    drop(sys);
    fixture.engine.take();
    fixture.engine = Some(Engine::open(&fixture.path).unwrap());
    let engine = fixture.engine.as_ref().unwrap();
    assert!(engine.bootstrap_verifier().is_err());
    assert!(engine.internal_account_admin("a", "admin").is_err());
    assert!(engine.internal_account_user("a", "u", None).is_err());
    assert!(
        engine
            .internal_account_admin("b", "admin")
            .unwrap()
            .is_some()
    );
    assert!(
        engine
            .internal_account_user("b", "u", None)
            .unwrap()
            .is_some()
    );
    let mut admin = engine.session_for_tenant(1).unwrap();
    sql(&mut admin, "DROP USER u");
    sql(&mut admin, "CREATE USER u IDENTIFIED BY 'synthetic'");
    assert!(
        engine
            .internal_account_user("a", "u", None)
            .unwrap()
            .is_some()
    );
    let mut sys = engine.session();
    sql(&mut sys, "DROP ACCOUNT a");
    sql(
        &mut sys,
        "CREATE ACCOUNT a ADMIN_NAME admin IDENTIFIED BY 'synthetic'",
    );
    assert!(
        engine
            .internal_account_admin("a", "admin")
            .unwrap()
            .is_some()
    );
    sql(&mut sys, "ALTER USER root UNLOCK");
    assert!(engine.bootstrap_verifier().is_ok());
    drop((admin, sys));
    fixture.engine.take();
    fixture.engine = Some(Engine::open(&fixture.path).unwrap());
}

#[test]
fn invalid_lock_metadata_is_rejected_on_open() {
    for corruption in [
        "version",
        "missing-table",
        "bad-marker",
        "orphan",
        "bad-key",
        "orphan-bootstrap",
    ] {
        let mut fixture = Fixture::new();
        let mut sys = fixture.session();
        sql(&mut sys, "CREATE USER u IDENTIFIED BY 'synthetic'");
        sql(&mut sys, "ALTER USER u LOCK");
        drop(sys);
        fixture.engine.take();
        #[cfg(feature = "rocks-sql")]
        {
            let db = physical::open(&fixture.path);
            match corruption {
                "version" => db
                    .put(physical::key("format", b"version"), 30u64.to_le_bytes())
                    .unwrap(),
                "missing-table" => physical::delete_table(&db, "user_locks_v1"),
                _ => {
                    let keys = physical::keys_in(&db, "user_locks_v1");
                    let (key, value) = match corruption {
                        "bad-marker" => (keys.first().unwrap().as_str(), 2u8),
                        "orphan" => ("u0000000000000000/missing", 1),
                        "bad-key" => ("u0/nope", 1),
                        "orphan-bootstrap" => ("b", 1),
                        _ => unreachable!(),
                    };
                    db.put(physical::key("user_locks_v1", key.as_bytes()), [value])
                        .unwrap();
                }
            }
        }
        #[cfg(not(feature = "rocks-sql"))]
        {
            let db = redb::Database::open(fixture.path.join("mors.redb")).unwrap();
            let tx = db.begin_write().unwrap();
            match corruption {
                "version" => {
                    tx.open_table(FORMAT)
                        .unwrap()
                        .insert("version", 30)
                        .unwrap();
                }
                "missing-table" => {
                    tx.delete_table(LOCKS).unwrap();
                }
                _ => {
                    let mut table = tx.open_table(LOCKS).unwrap();
                    let old = table
                        .iter()
                        .unwrap()
                        .next()
                        .unwrap()
                        .unwrap()
                        .0
                        .value()
                        .to_owned();
                    match corruption {
                        "bad-marker" => {
                            table.insert(old.as_str(), 2).unwrap();
                        }
                        "orphan" => {
                            table.insert("u0000000000000000/missing", 1).unwrap();
                        }
                        "bad-key" => {
                            table.insert("u0/nope", 1).unwrap();
                        }
                        "orphan-bootstrap" => {
                            table.insert("b", 1).unwrap();
                        }
                        _ => unreachable!(),
                    }
                }
            }
            tx.commit().unwrap();
            drop(db);
        }
        assert!(Engine::open(&fixture.path).is_err(), "{corruption}");
    }
}

#[test]
#[ignore = "requires MORS_OLD_BINARY pointing at a v30 reader"]
fn previous_reader_refuses_v31() {
    let mut fixture = Fixture::new();
    let mut admin = fixture.session();
    sql(&mut admin, "CREATE ROLE r");
    sql(&mut admin, "CREATE USER u IDENTIFIED BY 'synthetic'");
    sql(&mut admin, "CREATE DATABASE d");
    sql(&mut admin, "CREATE TABLE d.t (id INT)");
    sql(&mut admin, "INSERT INTO d.t VALUES (7)");
    sql(&mut admin, "GRANT OWNERSHIP ON TABLE d.t TO r");
    drop(admin);
    fixture.engine.take();
    let old = std::env::var("MORS_OLD_BINARY").unwrap();
    let log = fixture.path.join("old-reader.log");
    let mut old_process = std::process::Command::new(&old)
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
            old_process.try_wait().unwrap().is_none(),
            "old reader exited: {}",
            std::fs::read_to_string(&log).unwrap()
        );
        assert!(std::time::Instant::now() < deadline, "old reader timed out");
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    old_process.kill().unwrap();
    old_process.wait().unwrap();
    fixture.engine = Some(Engine::open(&fixture.path).unwrap());
    let engine = fixture.engine.as_ref().unwrap();
    let mut admin = engine.session();
    sql(&mut admin, "ALTER USER u LOCK");
    assert!(engine.internal_account_user("sys", "u", None).is_err());
    sql(&mut admin, "SELECT * FROM d.t");
    drop(admin);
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
    assert!(engine.internal_account_user("sys", "u", None).is_err());
    let mut admin = engine.session();
    sql(&mut admin, "ALTER USER u UNLOCK");
    assert!(
        engine
            .internal_account_user("sys", "u", None)
            .unwrap()
            .is_some()
    );
    sql(&mut admin, "SELECT * FROM d.t");
}
