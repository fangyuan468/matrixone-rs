mod common;
#[cfg(feature = "rocks-sql")]
#[path = "common/physical.rs"]
#[allow(dead_code)]
mod physical;

use common::{Fixture, sql};
use mors_kernel::engine::{Cell, Engine};
#[cfg(not(feature = "rocks-sql"))]
use redb::{ReadableTable, TableDefinition};
use sha1::{Digest, Sha1};

#[cfg(not(feature = "rocks-sql"))]
const HISTORY: TableDefinition<&str, &[u8]> = TableDefinition::new("password_history_v1");
#[cfg(not(feature = "rocks-sql"))]
const FORMAT: TableDefinition<&str, u64> = TableDefinition::new("format");

fn verifier(password: &str) -> [u8; 20] {
    Sha1::digest(Sha1::digest(password.as_bytes())).into()
}

#[test]
fn user_host_syntax_resolves_the_same_identity() {
    let mut fixture = Fixture::new();
    let mut session = fixture.session();
    sql(
        &mut session,
        "CREATE USER 'hosted'@'elsewhere' IDENTIFIED BY 'synthetic-1'",
    );
    let host = |session: &mut mors_kernel::engine::Session| {
        sql(
            session,
            "SELECT user_host FROM mo_catalog.mo_user WHERE user_name='hosted'",
        )
        .rows
    };
    assert_eq!(
        host(&mut session),
        vec![vec![Cell::Text("elsewhere".into())]]
    );
    assert!(
        session
            .execute(
                "CREATE USER 'hosted'@'other' IDENTIFIED BY 'synthetic-2'",
                &[],
                false
            )
            .is_err()
    );
    sql(
        &mut session,
        "CREATE USER IF NOT EXISTS 'hosted'@'other' IDENTIFIED BY 'synthetic-2'",
    );
    sql(
        &mut session,
        "ALTER USER 'hosted'@'other' IDENTIFIED BY 'synthetic-2'",
    );
    assert_eq!(
        host(&mut session),
        vec![vec![Cell::Text("elsewhere".into())]]
    );
    let actual = fixture
        .engine
        .as_ref()
        .unwrap()
        .internal_account_user("sys", "hosted", None)
        .unwrap()
        .unwrap();
    assert_eq!(actual.verifier, verifier("synthetic-2"));
    drop(session);
    fixture.engine.take();
    fixture.engine = Some(Engine::open(&fixture.path).unwrap());
    let mut session = fixture.session();
    assert_eq!(
        host(&mut session),
        vec![vec![Cell::Text("elsewhere".into())]]
    );
    sql(&mut session, "DROP USER 'hosted'@'other'");
    sql(
        &mut session,
        "CREATE USER 'hosted'@'' IDENTIFIED BY 'synthetic-1'",
    );
    assert_eq!(
        host(&mut session),
        vec![vec![Cell::Text("localhost".into())]]
    );
    sql(&mut session, "DROP USER 'hosted'@''");
}

#[test]
fn history_enforces_reuse_across_restart_and_cleans_up_identities() {
    let mut fixture = Fixture::new();
    let engine = fixture.engine.as_ref().unwrap();
    let mut sys = engine.session();
    for name in ["a", "b"] {
        sql(
            &mut sys,
            &format!("CREATE ACCOUNT {name} ADMIN_NAME admin IDENTIFIED BY 'synthetic-admin'"),
        );
    }
    let a = engine
        .internal_account_admin("a", "admin")
        .unwrap()
        .unwrap()
        .tenant;
    let b = engine
        .internal_account_admin("b", "admin")
        .unwrap()
        .unwrap()
        .tenant;
    let mut admin = engine.session_for_tenant(a).unwrap();
    let mut peer = engine.session_for_tenant(b).unwrap();
    sql(&mut admin, "SET GLOBAL password_history=3");
    assert_eq!(
        sql(&mut peer, "SELECT @@global.password_history").rows,
        vec![vec![Cell::Int(0)]]
    );
    sql(&mut admin, "CREATE USER u IDENTIFIED BY 'synthetic-1'");
    sql(&mut peer, "CREATE USER u IDENTIFIED BY 'synthetic-1'");
    assert_eq!(
        admin
            .execute("ALTER USER u IDENTIFIED BY 'synthetic-1'", &[], false)
            .unwrap_err()
            .code,
        20301
    );
    sql(&mut admin, "ALTER USER u IDENTIFIED BY 'synthetic-2'");
    assert_eq!(
        admin
            .execute("ALTER USER u IDENTIFIED BY 'synthetic-1'", &[], false)
            .unwrap_err()
            .code,
        20301
    );
    assert_eq!(
        engine
            .internal_account_user("a", "u", None)
            .unwrap()
            .unwrap()
            .verifier,
        verifier("synthetic-2")
    );
    sql(&mut admin, "ALTER USER u IDENTIFIED BY 'synthetic-3'");
    sql(&mut admin, "ALTER USER u IDENTIFIED BY 'synthetic-4'");
    sql(&mut admin, "ALTER USER u IDENTIFIED BY 'synthetic-1'");
    sql(&mut admin, "SET GLOBAL password_reuse_interval = 1");
    sql(&mut admin, "SET GLOBAL password_history = 0");
    assert_eq!(
        admin
            .execute("ALTER USER u IDENTIFIED BY 'synthetic-4'", &[], false)
            .unwrap_err()
            .code,
        20301
    );
    sql(&mut peer, "ALTER USER u IDENTIFIED BY 'synthetic-1'");
    drop((sys, admin, peer));
    fixture.engine.take();
    fixture.engine = Some(Engine::open(&fixture.path).unwrap());
    let engine = fixture.engine.as_ref().unwrap();
    let mut admin = engine.session_for_tenant(a).unwrap();
    assert_eq!(
        admin
            .execute("ALTER USER u IDENTIFIED BY 'synthetic-4'", &[], false)
            .unwrap_err()
            .code,
        20301
    );
    sql(&mut admin, "SET GLOBAL password_reuse_interval = 0");
    sql(&mut admin, "ALTER USER u IDENTIFIED BY 'synthetic-4'");
    sql(&mut admin, "SET GLOBAL password_history = 3");
    assert_eq!(
        admin
            .execute("ALTER USER u IDENTIFIED BY 'synthetic-1'", &[], false)
            .unwrap_err()
            .code,
        20301
    );
    sql(&mut admin, "DROP USER u");
    sql(&mut admin, "CREATE USER u IDENTIFIED BY 'synthetic-1'");
    assert_eq!(
        admin
            .execute("ALTER USER u IDENTIFIED BY 'synthetic-1'", &[], false)
            .unwrap_err()
            .code,
        20301
    );
    let mut sys = engine.session();
    sql(&mut sys, "DROP ACCOUNT a");
    drop((sys, admin));
    fixture.engine.take();
    fixture.engine = Some(Engine::open(&fixture.path).unwrap());
}

#[test]
fn corrupt_history_is_rejected_when_opening() {
    for damage in ["missing", "version", "invalid", "orphan"] {
        let mut fixture = Fixture::new();
        let mut session = fixture.session();
        sql(&mut session, "SET GLOBAL password_history = 3");
        sql(&mut session, "CREATE USER u IDENTIFIED BY 'synthetic'");
        drop(session);
        fixture.engine.take();
        #[cfg(feature = "rocks-sql")]
        {
            let db = physical::open(&fixture.path);
            let key = physical::key("password_history_v1", b"u0000000000000000/u");
            match damage {
                "missing" => physical::delete_table(&db, "password_history_v1"),
                "version" => db
                    .put(physical::key("format", b"version"), 38u64.to_le_bytes())
                    .unwrap(),
                "invalid" => db.put(key, b"[]").unwrap(),
                "orphan" => {
                    let bytes = db.get(key).unwrap().unwrap();
                    db.put(
                        physical::key("password_history_v1", b"u0000000000000000/missing"),
                        bytes,
                    )
                    .unwrap();
                }
                _ => unreachable!(),
            }
        }
        #[cfg(not(feature = "rocks-sql"))]
        {
            let db = redb::Database::open(fixture.path.join("mors.redb")).unwrap();
            let tx = db.begin_write().unwrap();
            match damage {
                "missing" => {
                    tx.delete_table(HISTORY).unwrap();
                }
                "version" => {
                    tx.open_table(FORMAT)
                        .unwrap()
                        .insert("version", 38)
                        .unwrap();
                }
                "invalid" => {
                    tx.open_table(HISTORY)
                        .unwrap()
                        .insert("u0000000000000000/u", b"[]".as_slice())
                        .unwrap();
                }
                "orphan" => {
                    let mut table = tx.open_table(HISTORY).unwrap();
                    let bytes = table
                        .get("u0000000000000000/u")
                        .unwrap()
                        .unwrap()
                        .value()
                        .to_vec();
                    table
                        .insert("u0000000000000000/missing", bytes.as_slice())
                        .unwrap();
                }
                _ => unreachable!(),
            }
            tx.commit().unwrap();
            drop(db);
        }
        assert!(Engine::open(&fixture.path).is_err(), "{damage}");
    }
}

#[test]
fn interval_expiry_and_backward_clock_do_not_bypass_history() {
    let mut fixture = Fixture::new();
    let mut session = fixture.session();
    sql(&mut session, "SET GLOBAL password_reuse_interval=1");
    sql(&mut session, "CREATE USER u IDENTIFIED BY 'synthetic'");
    drop(session);
    for (offset, allow) in [(-86_402_i64, true), (86_402, false)] {
        fixture.engine.take();
        #[cfg(feature = "rocks-sql")]
        {
            let db = physical::open(&fixture.path);
            let key = physical::key("password_history_v1", b"u0000000000000000/u");
            let mut records: serde_json::Value =
                serde_json::from_slice(&db.get(&key).unwrap().unwrap()).unwrap();
            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_secs();
            records[0]["at"] = serde_json::json!(now.checked_add_signed(offset).unwrap());
            db.put(key, serde_json::to_vec(&records).unwrap()).unwrap();
        }
        #[cfg(not(feature = "rocks-sql"))]
        {
            let db = redb::Database::open(fixture.path.join("mors.redb")).unwrap();
            let tx = db.begin_write().unwrap();
            {
                let mut table = tx.open_table(HISTORY).unwrap();
                let bytes = table
                    .get("u0000000000000000/u")
                    .unwrap()
                    .unwrap()
                    .value()
                    .to_vec();
                let mut records: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
                let now = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_secs();
                records[0]["at"] = serde_json::json!(now.checked_add_signed(offset).unwrap());
                table
                    .insert(
                        "u0000000000000000/u",
                        serde_json::to_vec(&records).unwrap().as_slice(),
                    )
                    .unwrap();
            }
            tx.commit().unwrap();
            drop(db);
        }
        fixture.engine = Some(Engine::open(&fixture.path).unwrap());
        let mut session = fixture.session();
        assert_eq!(
            session
                .execute("ALTER USER u IDENTIFIED BY 'synthetic'", &[], false)
                .is_ok(),
            allow
        );
    }
}
