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
const BOOTSTRAP: TableDefinition<&str, &[u8]> = TableDefinition::new("system_bootstrap_v1");

#[test]
fn initialization_preserves_identity_and_refuses_legacy_collisions() {
    for statement in [
        "CREATE USER root IDENTIFIED BY 'synthetic'",
        "CREATE ROLE root",
    ] {
        let mut fixture = Fixture::new();
        let mut session = fixture.session();
        sql(&mut session, statement);
        drop(session);
        assert!(
            fixture
                .engine
                .as_ref()
                .unwrap()
                .initialize_bootstrap("root", [1; 20])
                .is_err()
        );
        fixture.engine.take();
        fixture.engine = Some(Engine::open(&fixture.path).unwrap());
        assert!(
            fixture
                .engine
                .as_ref()
                .unwrap()
                .initialize_bootstrap("other", [2; 20])
                .is_ok()
        );
    }

    let mut fixture = Fixture::new();
    let engine = fixture.engine.as_ref().unwrap();
    engine.initialize_bootstrap("root", [1; 20]).unwrap();
    engine.initialize_bootstrap("root", [2; 20]).unwrap();
    assert_eq!(engine.bootstrap_verifier().unwrap(), [1; 20]);
    assert!(engine.initialize_bootstrap("other", [3; 20]).is_err());
    let mut admin = engine.session();
    for statement in [
        "CREATE USER root IDENTIFIED BY 'synthetic'",
        "CREATE ROLE root",
        "DROP USER IF EXISTS root",
    ] {
        assert!(admin.execute(statement, &[], false).is_err(), "{statement}");
    }
    sql(
        &mut admin,
        "CREATE ACCOUNT other ADMIN_NAME root IDENTIFIED BY 'synthetic'",
    );
    drop(admin);
    fixture.engine.take();
    fixture.engine = Some(Engine::open(&fixture.path).unwrap());
    assert_eq!(
        fixture
            .engine
            .as_ref()
            .unwrap()
            .bootstrap_verifier()
            .unwrap(),
        [1; 20]
    );
}

#[test]
fn existing_v16_users_grants_and_rows_survive_bootstrap_upgrade() {
    let mut fixture = Fixture::new();
    let engine = fixture.engine.as_ref().unwrap();
    let mut admin = engine.session();
    for statement in [
        "CREATE ROLE r",
        "CREATE USER u IDENTIFIED BY 'synthetic' DEFAULT ROLE r",
        "CREATE DATABASE d",
        "CREATE TABLE d.t (id INT)",
        "INSERT INTO d.t VALUES (42)",
        "GRANT CONNECT ON ACCOUNT * TO r",
        "GRANT SHOW TABLES ON DATABASE d TO r",
    ] {
        sql(&mut admin, statement);
    }
    drop(admin);
    engine.initialize_bootstrap("root", [1; 20]).unwrap();
    fixture.engine.take();
    fixture.engine = Some(Engine::open(&fixture.path).unwrap());
    let engine = fixture.engine.as_ref().unwrap();
    let identity = engine
        .internal_account_user("sys", "u", None)
        .unwrap()
        .unwrap()
        .session;
    let mut user = engine.session_for_user(identity).unwrap();
    sql(&mut user, "USE d");
    assert_eq!(sql(&mut user, "SHOW TABLES").rows.len(), 1);
    assert_eq!(
        sql(&mut engine.session(), "SELECT id FROM d.t").rows.len(),
        1
    );
    assert_eq!(engine.bootstrap_verifier().unwrap(), [1; 20]);
}

#[test]
fn corrupt_bootstrap_metadata_is_rejected_on_restart() {
    for corrupt in ["missing", "name", "short", "extra", "collision"] {
        let mut fixture = Fixture::new();
        let engine = fixture.engine.as_ref().unwrap();
        sql(
            &mut engine.session(),
            "CREATE USER existing IDENTIFIED BY 'synthetic'",
        );
        engine.initialize_bootstrap("root", [1; 20]).unwrap();
        fixture.engine.take();
        #[cfg(feature = "rocks-sql")]
        {
            let db = physical::open(&fixture.path);
            let table = "system_bootstrap_v1";
            if corrupt == "missing" {
                for key in physical::keys_in(&db, table) {
                    db.delete(physical::key(table, key.as_bytes())).unwrap();
                }
                db.delete(b"\0system_bootstrap_v1").unwrap();
            } else {
                let (key, value): (&[u8], &[u8]) = match corrupt {
                    "name" => (b"name", b"sys:root"),
                    "short" => (b"verifier", &[1, 2]),
                    "extra" => (b"extra", &[0]),
                    "collision" => (b"name", b"existing"),
                    _ => unreachable!(),
                };
                db.put(physical::key(table, key), value).unwrap();
            }
        }
        #[cfg(not(feature = "rocks-sql"))]
        {
            let db = Database::open(fixture.path.join("mors.redb")).unwrap();
            let tx = db.begin_write().unwrap();
            if corrupt == "missing" {
                tx.delete_table(BOOTSTRAP).unwrap();
            } else {
                let mut table = tx.open_table(BOOTSTRAP).unwrap();
                match corrupt {
                    "name" => {
                        table.insert("name", "sys:root".as_bytes()).unwrap();
                    }
                    "short" => {
                        table.insert("verifier", &[1, 2][..]).unwrap();
                    }
                    "extra" => {
                        table.insert("extra", &[0][..]).unwrap();
                    }
                    "collision" => {
                        table.insert("name", "existing".as_bytes()).unwrap();
                    }
                    _ => unreachable!(),
                }
            }
            tx.commit().unwrap();
            drop(db);
        }
        assert!(Engine::open(&fixture.path).is_err(), "{corrupt}");
    }
}

#[test]
#[ignore = "requires MORS_OLD_BINARY pointing at a v16 reader"]
fn previous_reader_refuses_v17() {
    let mut fixture = Fixture::new();
    fixture
        .engine
        .as_ref()
        .unwrap()
        .initialize_bootstrap("root", [1; 20])
        .unwrap();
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
    assert_eq!(
        fixture
            .engine
            .as_ref()
            .unwrap()
            .bootstrap_verifier()
            .unwrap(),
        [1; 20]
    );
}
