mod common;
#[cfg(feature = "rocks-sql")]
#[path = "common/physical.rs"]
#[allow(dead_code)]
mod physical;

use common::{Fixture, sql};
use mors_kernel::engine::{Cell, Engine};
#[cfg(not(feature = "rocks-sql"))]
use redb::{Database, ReadableDatabase, TableDefinition, TableHandle};

#[cfg(not(feature = "rocks-sql"))]
const ACCOUNTS: TableDefinition<&str, &[u8]> = TableDefinition::new("accounts_v1");
#[cfg(not(feature = "rocks-sql"))]
const ADMINS: TableDefinition<&str, &[u8]> = TableDefinition::new("account_admins_v1");
#[cfg(not(feature = "rocks-sql"))]
const FORMAT: TableDefinition<&str, u64> = TableDefinition::new("format");
#[cfg(not(feature = "rocks-sql"))]
const VALIDATION_IDS: TableDefinition<u64, ()> = TableDefinition::new("account_validation_ids_tmp");

#[test]
fn account_directory_persists_isolated_namespaces_and_skips_existing_ids() {
    let mut fixture = Fixture::new();
    let engine = fixture.engine.as_ref().unwrap();
    assert!(
        engine
            .internal_account_admin("first", "admin")
            .unwrap()
            .is_none()
    );
    engine.create_tenant_namespace(1).unwrap();
    engine.create_tenant_namespace(u64::MAX).unwrap();
    let first = engine
        .create_internal_account("first", "管理员", [7; 20])
        .unwrap();
    let second = engine
        .create_internal_account("second", "admin", [8; 20])
        .unwrap();
    assert_eq!((first, second), (2, 3));
    assert_eq!(
        engine
            .create_internal_account("first", "other", [9; 20])
            .unwrap_err()
            .code,
        1007
    );
    assert!(
        engine
            .internal_account_admin("first", "other")
            .unwrap()
            .is_none()
    );
    let identity = engine
        .internal_account_admin("first", "管理员")
        .unwrap()
        .unwrap();
    assert_eq!(identity.tenant, first);
    assert_eq!(identity.verifier, [7; 20]);

    let mut a = engine.session_for_tenant(first).unwrap();
    let mut b = engine.session_for_tenant(second).unwrap();
    for (session, value) in [(&mut a, 11), (&mut b, 22)] {
        sql(session, "CREATE TABLE item(id INT PRIMARY KEY, n INT)");
        sql(session, &format!("INSERT INTO item VALUES(1,{value})"));
    }
    sql(&mut a, "BEGIN");
    sql(&mut a, "UPDATE item SET n=12 WHERE id=1");
    assert_eq!(
        engine
            .create_internal_account("third", "admin", [9; 20])
            .unwrap_err()
            .code,
        1205
    );
    assert!(
        engine
            .internal_account_admin("third", "admin")
            .unwrap()
            .is_none()
    );
    sql(&mut a, "ROLLBACK");
    drop(a);
    drop(b);
    fixture.engine.take();

    fixture.engine = Some(Engine::open(&fixture.path).unwrap());
    let engine = fixture.engine.as_ref().unwrap();
    for (name, admin, tenant, digest, value) in [
        ("first", "管理员", first, [7; 20], 11),
        ("second", "admin", second, [8; 20], 22),
    ] {
        let identity = engine.internal_account_admin(name, admin).unwrap().unwrap();
        assert_eq!(identity.tenant, tenant);
        assert_eq!(identity.verifier, digest);
        assert_eq!(
            sql(
                &mut engine.session_for_tenant(tenant).unwrap(),
                "SELECT n FROM item"
            )
            .rows,
            vec![vec![Cell::Int(value)]]
        );
    }
    assert_eq!(
        engine
            .create_internal_account("third", "admin", [9; 20])
            .unwrap(),
        4
    );
    fixture.engine.take();
    #[cfg(feature = "rocks-sql")]
    assert!(
        physical::open(&fixture.path)
            .get(b"\0account_validation_ids_tmp")
            .unwrap()
            .is_none()
    );
    #[cfg(not(feature = "rocks-sql"))]
    {
        let db = Database::open(fixture.path.join("mors.redb")).unwrap();
        let tx = db.begin_read().unwrap();
        assert!(
            !tx.list_tables()
                .unwrap()
                .any(|table| table.name() == VALIDATION_IDS.name())
        );
    }
}

#[test]
fn account_catalog_exposes_persistent_creation_time_and_open_status() {
    let mut fixture = Fixture::new();
    fixture
        .engine
        .as_ref()
        .unwrap()
        .create_internal_account("first", "admin", [7; 20])
        .unwrap();
    let query = "SELECT account_name, status, created_time, comments \
                 FROM mo_catalog.mo_account WHERE account_name = 'first'";
    let rows = sql(&mut fixture.session(), query).rows;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0][0], Cell::Text("first".into()));
    assert_eq!(rows[0][1], Cell::Text("open".into()));
    assert!(matches!(rows[0][2], Cell::Timestamp(_)));
    assert_eq!(rows[0][3], Cell::Null);

    fixture.engine.take();
    fixture.engine = Some(Engine::open(&fixture.path).unwrap());
    assert_eq!(sql(&mut fixture.session(), query).rows, rows);
    assert_eq!(
        sql(
            &mut fixture.session(),
            "SELECT created_time,comments FROM mo_catalog.mo_account WHERE account_name='sys'"
        )
        .rows,
        vec![vec![Cell::Null, Cell::Null]]
    );
}

#[test]
fn historical_account_without_creation_time_remains_readable_as_null() {
    let mut fixture = Fixture::new();
    fixture
        .engine
        .as_ref()
        .unwrap()
        .create_internal_account("first", "admin", [7; 20])
        .unwrap();
    fixture.engine.take();
    #[cfg(feature = "rocks-sql")]
    {
        let db = physical::open(&fixture.path);
        db.put(
            physical::key("accounts_v1", b"first"),
            b"{\"tenant\":1,\"admin\":\"admin\"}",
        )
        .unwrap();
        db.put(physical::key("format", b"version"), 75u64.to_le_bytes())
            .unwrap();
    }
    #[cfg(not(feature = "rocks-sql"))]
    {
        let db = Database::open(fixture.path.join("mors.redb")).unwrap();
        let tx = db.begin_write().unwrap();
        tx.open_table(ACCOUNTS)
            .unwrap()
            .insert("first", &b"{\"tenant\":1,\"admin\":\"admin\"}"[..])
            .unwrap();
        tx.open_table(FORMAT)
            .unwrap()
            .insert("version", 75)
            .unwrap();
        tx.commit().unwrap();
    }
    fixture.engine = Some(Engine::open(&fixture.path).unwrap());
    assert_eq!(
        sql(
            &mut fixture.session(),
            "SELECT status,created_time,comments FROM mo_catalog.mo_account WHERE account_name='first'"
        )
        .rows,
        vec![vec![Cell::Text("open".into()), Cell::Null, Cell::Null]]
    );
}

#[test]
fn invalid_names_are_rejected_without_format_upgrade() {
    let mut fixture = Fixture::new();
    sql(
        &mut fixture.session(),
        "CREATE TABLE existing(id INT PRIMARY KEY)",
    );
    fixture.engine.take();
    #[cfg(feature = "rocks-sql")]
    let version_before = physical::open(&fixture.path)
        .get(physical::key("format", b"version"))
        .unwrap()
        .unwrap();
    #[cfg(not(feature = "rocks-sql"))]
    let version_before = {
        let db = Database::open(fixture.path.join("mors.redb")).unwrap();
        let tx = db.begin_read().unwrap();
        tx.open_table(FORMAT)
            .unwrap()
            .get("version")
            .unwrap()
            .unwrap()
            .value()
    };
    fixture.engine = Some(Engine::open(&fixture.path).unwrap());
    let engine = fixture.engine.as_ref().unwrap();
    for (name, admin) in [
        ("", "admin"),
        ("sys", "admin"),
        ("bad:name", "admin"),
        ("ok", ""),
        ("ok", "a:b"),
        ("ok", " a"),
    ] {
        assert!(
            engine
                .create_internal_account(name, admin, [7; 20])
                .is_err()
        );
    }
    fixture.engine.take();
    #[cfg(feature = "rocks-sql")]
    assert_eq!(
        physical::open(&fixture.path)
            .get(physical::key("format", b"version"))
            .unwrap()
            .unwrap(),
        version_before
    );
    #[cfg(not(feature = "rocks-sql"))]
    {
        let db = Database::open(fixture.path.join("mors.redb")).unwrap();
        let tx = db.begin_read().unwrap();
        assert_eq!(
            tx.open_table(FORMAT)
                .unwrap()
                .get("version")
                .unwrap()
                .unwrap()
                .value(),
            version_before
        );
    }
}

#[test]
fn concurrent_creation_never_creates_duplicate_accounts() {
    let fixture = Fixture::new();
    let engine = fixture.engine.as_ref().unwrap();
    let barrier = std::sync::Arc::new(std::sync::Barrier::new(3));
    let mut workers = Vec::new();
    for _ in 0..2 {
        let engine = engine.clone();
        let barrier = barrier.clone();
        workers.push(std::thread::spawn(move || {
            barrier.wait();
            loop {
                match engine.create_internal_account("same", "admin", [7; 20]) {
                    Err(error) if error.code == 1205 => std::thread::yield_now(),
                    result => return result,
                }
            }
        }));
    }
    barrier.wait();
    let results: Vec<_> = workers
        .into_iter()
        .map(|thread| thread.join().unwrap())
        .collect();
    assert_eq!(results.iter().filter(|result| result.is_ok()).count(), 1);
    assert_eq!(
        results
            .iter()
            .filter_map(|result| result.as_ref().err())
            .next()
            .unwrap()
            .code,
        1007
    );
    assert_eq!(
        engine
            .internal_account_admin("same", "admin")
            .unwrap()
            .unwrap()
            .tenant,
        1
    );
    assert!(engine.session_for_tenant(2).is_err());
}

#[test]
fn exhausted_account_ids_do_not_stop_existing_accounts() {
    let mut fixture = Fixture::new();
    fixture
        .engine
        .as_ref()
        .unwrap()
        .create_internal_account("test", "admin", [7; 20])
        .unwrap();
    fixture.engine.take();
    #[cfg(feature = "rocks-sql")]
    physical::open(&fixture.path)
        .put(
            physical::key("format", b"last_account_id"),
            u64::MAX.to_le_bytes(),
        )
        .unwrap();
    #[cfg(not(feature = "rocks-sql"))]
    {
        let db = Database::open(fixture.path.join("mors.redb")).unwrap();
        let tx = db.begin_write().unwrap();
        tx.open_table(FORMAT)
            .unwrap()
            .insert("last_account_id", u64::MAX)
            .unwrap();
        tx.commit().unwrap();
    }
    fixture.engine = Some(Engine::open(&fixture.path).unwrap());
    let engine = fixture.engine.as_ref().unwrap();
    assert_eq!(
        engine
            .create_internal_account("full", "admin", [8; 20])
            .unwrap_err()
            .code,
        1037
    );
    let mut session = engine.session_for_tenant(1).unwrap();
    sql(
        &mut session,
        "CREATE TABLE still_usable(id INT PRIMARY KEY)",
    );
}

#[test]
fn corrupt_directory_is_rejected_without_silent_repair() {
    for fault in [
        "missing_accounts",
        "missing_admins",
        "missing_account",
        "bad_record",
        "bad_created_time",
        "oversized_record",
        "bad_tenant",
        "duplicate_tenant",
        "duplicate_tenant_distinct_admins",
        "duplicate_tenant_and_orphan_admin",
        "persisted_scratch_table",
        "missing_admin",
        "bad_verifier",
        "orphan_admin",
        "missing_high_water",
        "low_high_water",
    ] {
        let mut fixture = Fixture::new();
        fixture
            .engine
            .as_ref()
            .unwrap()
            .create_internal_account("test", "admin", [7; 20])
            .unwrap();
        fixture.engine.take();
        #[cfg(feature = "rocks-sql")]
        corrupt_rocks_directory(&fixture.path, fault);
        #[cfg(not(feature = "rocks-sql"))]
        {
            let db = Database::open(fixture.path.join("mors.redb")).unwrap();
            let tx = db.begin_write().unwrap();
            match fault {
                "missing_accounts" => {
                    tx.delete_table(ACCOUNTS).unwrap();
                }
                "missing_admins" => {
                    tx.delete_table(ADMINS).unwrap();
                }
                "missing_account" => {
                    tx.open_table(ACCOUNTS).unwrap().remove("test").unwrap();
                }
                "bad_record" => {
                    tx.open_table(ACCOUNTS)
                        .unwrap()
                        .insert("test", &b"not json"[..])
                        .unwrap();
                }
                "bad_created_time" => {
                    tx.open_table(ACCOUNTS)
                        .unwrap()
                        .insert(
                            "test",
                            &b"{\"tenant\":1,\"admin\":\"admin\",\"created_time\":\"invalid\"}"[..],
                        )
                        .unwrap();
                }
                "oversized_record" => {
                    let value = format!("{{\"tenant\":1,\"admin\":\"{}\"}}", "x".repeat(4096));
                    tx.open_table(ACCOUNTS)
                        .unwrap()
                        .insert("test", value.as_bytes())
                        .unwrap();
                }
                "bad_tenant" => {
                    tx.open_table(ACCOUNTS)
                        .unwrap()
                        .insert("test", &b"{\"tenant\":2,\"admin\":\"admin\"}"[..])
                        .unwrap();
                }
                "duplicate_tenant" => {
                    tx.open_table(ACCOUNTS)
                        .unwrap()
                        .insert("other", &b"{\"tenant\":1,\"admin\":\"admin\"}"[..])
                        .unwrap();
                }
                "duplicate_tenant_distinct_admins" => {
                    tx.open_table(ACCOUNTS)
                        .unwrap()
                        .insert("other", &b"{\"tenant\":1,\"admin\":\"other\"}"[..])
                        .unwrap();
                    tx.open_table(ADMINS)
                        .unwrap()
                        .insert("\x010000000000000001/other", &[8; 20][..])
                        .unwrap();
                }
                "duplicate_tenant_and_orphan_admin" => {
                    tx.open_table(ACCOUNTS)
                        .unwrap()
                        .insert("other", &b"{\"tenant\":1,\"admin\":\"admin\"}"[..])
                        .unwrap();
                    tx.open_table(ADMINS)
                        .unwrap()
                        .insert("\x010000000000000002/orphan", &[8; 20][..])
                        .unwrap();
                }
                "persisted_scratch_table" => {
                    tx.open_table(VALIDATION_IDS)
                        .unwrap()
                        .insert(1, ())
                        .unwrap();
                }
                "missing_admin" => {
                    tx.open_table(ADMINS)
                        .unwrap()
                        .remove("\x010000000000000001/admin")
                        .unwrap();
                }
                "bad_verifier" => {
                    tx.open_table(ADMINS)
                        .unwrap()
                        .insert("\x010000000000000001/admin", &b"short"[..])
                        .unwrap();
                }
                "orphan_admin" => {
                    tx.open_table(ADMINS)
                        .unwrap()
                        .insert("\x010000000000000001/orphan", &[0; 20][..])
                        .unwrap();
                }
                "missing_high_water" => {
                    tx.open_table(FORMAT)
                        .unwrap()
                        .remove("last_account_id")
                        .unwrap();
                }
                "low_high_water" => {
                    tx.open_table(FORMAT)
                        .unwrap()
                        .insert("last_account_id", 0)
                        .unwrap();
                }
                _ => unreachable!(),
            }
            tx.commit().unwrap();
        }
        assert!(Engine::open(&fixture.path).is_err(), "accepted {fault}");
        assert!(
            Engine::open(&fixture.path).is_err(),
            "silently repaired {fault}"
        );
    }
}

#[cfg(feature = "rocks-sql")]
fn corrupt_rocks_directory(path: &std::path::Path, fault: &str) {
    let db = physical::open(path);
    let key = |table: &str, suffix: &str| physical::key(table, suffix.as_bytes());
    match fault {
        "missing_accounts" | "missing_admins" => {
            let table = if fault == "missing_accounts" {
                "accounts_v1"
            } else {
                "account_admins_v1"
            };
            for suffix in physical::keys_in(&db, table) {
                db.delete(key(table, &suffix)).unwrap();
            }
            db.delete([b"\0".as_slice(), table.as_bytes()].concat())
                .unwrap();
        }
        "missing_account" => db.delete(key("accounts_v1", "test")).unwrap(),
        "bad_record" => db.put(key("accounts_v1", "test"), b"not json").unwrap(),
        "bad_created_time" => db
            .put(
                key("accounts_v1", "test"),
                b"{\"tenant\":1,\"admin\":\"admin\",\"created_time\":\"invalid\"}",
            )
            .unwrap(),
        "oversized_record" => db
            .put(
                key("accounts_v1", "test"),
                format!("{{\"tenant\":1,\"admin\":\"{}\"}}", "x".repeat(4096)),
            )
            .unwrap(),
        "bad_tenant" => db
            .put(
                key("accounts_v1", "test"),
                b"{\"tenant\":2,\"admin\":\"admin\"}",
            )
            .unwrap(),
        "duplicate_tenant"
        | "duplicate_tenant_distinct_admins"
        | "duplicate_tenant_and_orphan_admin" => {
            let admin = if fault == "duplicate_tenant_distinct_admins" {
                "other"
            } else {
                "admin"
            };
            db.put(
                key("accounts_v1", "other"),
                format!("{{\"tenant\":1,\"admin\":\"{admin}\"}}"),
            )
            .unwrap();
            if fault == "duplicate_tenant_distinct_admins" {
                db.put(
                    key("account_admins_v1", "\x010000000000000001/other"),
                    [8; 20],
                )
                .unwrap();
            } else if fault == "duplicate_tenant_and_orphan_admin" {
                db.put(
                    key("account_admins_v1", "\x010000000000000002/orphan"),
                    [8; 20],
                )
                .unwrap();
            }
        }
        "persisted_scratch_table" => {
            db.put(b"\0account_validation_ids_tmp", b"u64:()").unwrap();
            db.put(
                physical::key("account_validation_ids_tmp", &1u64.to_be_bytes()),
                [],
            )
            .unwrap();
        }
        "missing_admin" => db
            .delete(key("account_admins_v1", "\x010000000000000001/admin"))
            .unwrap(),
        "bad_verifier" => db
            .put(
                key("account_admins_v1", "\x010000000000000001/admin"),
                b"short",
            )
            .unwrap(),
        "orphan_admin" => db
            .put(
                key("account_admins_v1", "\x010000000000000001/orphan"),
                [0; 20],
            )
            .unwrap(),
        "missing_high_water" => db.delete(key("format", "last_account_id")).unwrap(),
        "low_high_water" => db
            .put(key("format", "last_account_id"), 0u64.to_le_bytes())
            .unwrap(),
        _ => unreachable!(),
    }
}

#[test]
#[ignore = "requires MORS_OLD_BINARY pointing at a v7 reader"]
fn previous_reader_refuses_v8() {
    let old_binary = std::env::var("MORS_OLD_BINARY").unwrap();
    let mut fixture = Fixture::new();
    fixture
        .engine
        .as_ref()
        .unwrap()
        .create_internal_account("test", "admin", [7; 20])
        .unwrap();
    fixture.engine.take();
    let mut child = std::process::Command::new(old_binary)
        .args(["serve", "--data"])
        .arg(&fixture.path)
        .args(["--listen", "127.0.0.1:0"])
        .env("MORS_PASSWORD", "synthetic-only")
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while child.try_wait().unwrap().is_none() {
        if std::time::Instant::now() >= deadline {
            child.kill().unwrap();
            child.wait().unwrap();
            panic!("old reader did not reject v8");
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    let output = child.wait_with_output().unwrap();
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("unsupported storage format"));
    assert!(
        Engine::open(&fixture.path)
            .unwrap()
            .internal_account_admin("test", "admin")
            .unwrap()
            .is_some()
    );
}
