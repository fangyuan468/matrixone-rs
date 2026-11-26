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
const OWNERS: TableDefinition<&str, u8> = TableDefinition::new("object_owners_v1");
#[cfg(not(feature = "rocks-sql"))]
const FORMAT: TableDefinition<&str, u64> = TableDefinition::new("format");

#[test]
fn public_ownership_is_tenant_scoped_and_dropped_with_database() {
    let mut fixture = Fixture::new();
    let mut system = fixture.session();
    for account in ["a", "b"] {
        sql(
            &mut system,
            &format!("CREATE ACCOUNT {account} ADMIN_NAME admin IDENTIFIED BY 'synthetic'"),
        );
        let engine = fixture.engine.as_ref().unwrap();
        let tenant = engine
            .internal_account_admin(account, "admin")
            .unwrap()
            .unwrap()
            .tenant;
        let mut admin = engine.session_for_tenant(tenant).unwrap();
        for statement in [
            "CREATE DATABASE d",
            "CREATE TABLE d.t (id INT)",
            "CREATE USER u IDENTIFIED BY 'synthetic'",
        ] {
            sql(&mut admin, statement);
        }
        if account == "a" {
            sql(&mut admin, "GRANT OWNERSHIP ON TABLE d.* TO public");
        }
    }
    drop(system);
    fixture.engine.take();
    fixture.engine = Some(Engine::open(&fixture.path).unwrap());
    let engine = fixture.engine.as_ref().unwrap();
    for account in ["a", "b"] {
        let identity = engine
            .internal_account_user(account, "u", None)
            .unwrap()
            .unwrap()
            .session;
        let mut user = engine.session_for_user(identity).unwrap();
        assert_eq!(
            user.execute("SELECT * FROM d.t", &[], false).is_ok(),
            account == "a"
        );
    }
    let tenant = engine
        .internal_account_admin("a", "admin")
        .unwrap()
        .unwrap()
        .tenant;
    let mut admin = engine.session_for_tenant(tenant).unwrap();
    sql(&mut admin, "DROP DATABASE d");
    sql(&mut admin, "CREATE DATABASE d");
    sql(&mut admin, "CREATE TABLE d.t (id INT)");
    let identity = engine
        .internal_account_user("a", "u", None)
        .unwrap()
        .unwrap()
        .session;
    let mut user = engine.session_for_user(identity).unwrap();
    assert!(user.execute("SELECT * FROM d.t", &[], false).is_err());
    drop((admin, user));
    fixture.engine.take();
    fixture.engine = Some(Engine::open(&fixture.path).unwrap());
}

#[test]
fn corrupted_or_misversioned_ownership_grants_fail_closed() {
    for corruption in [
        "version",
        "unknown-bit",
        "no-grant",
        "missing-role",
        "missing-tenant",
        "missing-database",
    ] {
        let mut fixture = Fixture::new();
        let mut admin = fixture.session();
        sql(&mut admin, "CREATE ROLE r");
        sql(&mut admin, "CREATE DATABASE d");
        sql(
            &mut admin,
            "GRANT OWNERSHIP ON TABLE d.* TO r WITH GRANT OPTION",
        );
        drop(admin);
        fixture.engine.take();
        #[cfg(feature = "rocks-sql")]
        {
            let db = physical::open(&fixture.path);
            if corruption == "version" {
                db.put(physical::key("format", b"version"), 29u64.to_le_bytes())
                    .unwrap();
            } else {
                let keys = physical::keys_in(&db, "object_owners_v1");
                let (key, value) = match corruption {
                    "unknown-bit" => (keys.first().unwrap().as_str(), 17u8),
                    "no-grant" => (keys.first().unwrap().as_str(), 4),
                    "missing-role" => ("@d:*/000000000000ffff", 1),
                    "missing-tenant" => ("\u{1}000000000000ffff/@d:*/ffffffffffffffff", 1),
                    "missing-database" => ("@t:missing.*/ffffffffffffffff", 1),
                    _ => unreachable!(),
                };
                db.put(physical::key("object_owners_v1", key.as_bytes()), [value])
                    .unwrap();
            }
        }
        #[cfg(not(feature = "rocks-sql"))]
        {
            let db = redb::Database::open(fixture.path.join("mors.redb")).unwrap();
            let tx = db.begin_write().unwrap();
            if corruption == "version" {
                tx.open_table(FORMAT)
                    .unwrap()
                    .insert("version", 29)
                    .unwrap();
            } else {
                let key = {
                    let owners = tx.open_table(OWNERS).unwrap();
                    owners
                        .iter()
                        .unwrap()
                        .next()
                        .unwrap()
                        .unwrap()
                        .0
                        .value()
                        .to_owned()
                };
                let mut owners = tx.open_table(OWNERS).unwrap();
                match corruption {
                    "unknown-bit" => {
                        owners.insert(key.as_str(), 17).unwrap();
                    }
                    "no-grant" => {
                        owners.insert(key.as_str(), 4).unwrap();
                    }
                    "missing-role" => {
                        owners.insert("@d:*/000000000000ffff", 1).unwrap();
                    }
                    "missing-tenant" => {
                        owners
                            .insert("\u{1}000000000000ffff/@d:*/ffffffffffffffff", 1)
                            .unwrap();
                    }
                    "missing-database" => {
                        owners.insert("@t:missing.*/ffffffffffffffff", 1).unwrap();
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
#[ignore = "requires MORS_OLD_BINARY pointing at a v29 reader"]
fn previous_reader_refuses_v30() {
    let mut fixture = Fixture::new();
    let mut admin = fixture.session();
    sql(&mut admin, "CREATE ROLE r,s");
    sql(
        &mut admin,
        "CREATE USER u IDENTIFIED BY 'synthetic' DEFAULT ROLE r",
    );
    sql(&mut admin, "GRANT CREATE DATABASE ON ACCOUNT * TO r");
    sql(
        &mut admin,
        "GRANT CREATE USER ON ACCOUNT * TO r WITH GRANT OPTION",
    );
    let engine = fixture.engine.as_ref().unwrap();
    let identity = engine
        .internal_account_user("sys", "u", None)
        .unwrap()
        .unwrap()
        .session;
    let mut user = engine.session_for_user(identity).unwrap();
    sql(&mut user, "CREATE DATABASE owned");
    sql(&mut user, "CREATE TABLE owned.t(id INT)");
    drop(user);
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
            "old v29 reader exited: {}",
            std::fs::read_to_string(&log).unwrap()
        );
        assert!(std::time::Instant::now() < deadline, "old reader timed out");
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    old_process.kill().unwrap();
    old_process.wait().unwrap();
    fixture.engine = Some(Engine::open(&fixture.path).unwrap());
    let engine = fixture.engine.as_ref().unwrap();
    let identity = engine
        .internal_account_user("sys", "u", None)
        .unwrap()
        .unwrap()
        .session;
    let mut user = engine.session_for_user(identity).unwrap();
    sql(&mut user, "SELECT * FROM owned.t");
    let mut admin = engine.session();
    sql(&mut admin, "GRANT OWNERSHIP ON DATABASE * TO s");
    sql(
        &mut user,
        "CREATE USER after_upgrade IDENTIFIED BY 'synthetic'",
    );
    sql(&mut user, "SELECT * FROM owned.t");
    drop((user, admin));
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
}
