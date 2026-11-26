mod common;
#[path = "common/physical.rs"]
#[allow(dead_code)]
mod physical;

use common::{Fixture, sql};
use mors_kernel::engine::{Cell, Engine, Session};
#[cfg(not(feature = "rocks-sql"))]
use redb::{Database, TableDefinition};

fn value(session: &mut Session, scope: &str) -> i64 {
    let result = sql(session, &format!("SELECT @@{scope}.enable_privilege_cache"));
    match result.rows.as_slice() {
        [row] => match row.as_slice() {
            [Cell::Int(v)] => *v,
            _ => panic!("unexpected value"),
        },
        _ => panic!("unexpected rows"),
    }
}

#[test]
fn settings_are_isolated_durable_and_deleted_with_the_tenant() {
    let mut fixture = Fixture::new();
    let engine = fixture.engine.as_ref().unwrap().clone();
    let mut system = engine.session();
    for name in ["a", "b"] {
        sql(
            &mut system,
            &format!("CREATE ACCOUNT {name} ADMIN_NAME admin IDENTIFIED BY 'synthetic'"),
        );
    }
    let tenant = |name| {
        engine
            .internal_account_admin(name, "admin")
            .unwrap()
            .unwrap()
            .tenant
    };
    let a = tenant("a");
    let b = tenant("b");
    let mut first = engine.session_for_tenant(a).unwrap();
    let mut second = engine.session_for_tenant(b).unwrap();
    sql(&mut system, "SET GLOBAL enable_privilege_cache = off");
    sql(&mut first, "SET GLOBAL enable_privilege_cache = off");
    assert_eq!(value(&mut system, "session"), 1);
    assert_eq!(value(&mut first, "global"), 0);
    assert_eq!(value(&mut second, "global"), 1);
    assert_eq!(
        value(&mut engine.session_for_tenant(a).unwrap(), "session"),
        0
    );
    sql(&mut second, "SET GLOBAL enable_privilege_cache = off");
    sql(&mut system, "DROP ACCOUNT a");
    assert!(first.execute("SELECT 1", &[], false).is_err());
    sql(
        &mut system,
        "CREATE ACCOUNT a ADMIN_NAME admin IDENTIFIED BY 'synthetic'",
    );
    let replacement = tenant("a");
    assert_ne!(replacement, a);
    assert_eq!(
        value(
            &mut engine.session_for_tenant(replacement).unwrap(),
            "session"
        ),
        1
    );
    drop((system, first, second, engine));
    fixture.engine.take();
    assert!(
        !physical::table_keys::<u64>(&fixture.path, "format")
            .contains(&format!("privilege_cache/{a:016x}"))
    );
    fixture.engine = Some(Engine::open(&fixture.path).unwrap());
    let engine = fixture.engine.as_ref().unwrap();
    assert_eq!(value(&mut engine.session(), "global"), 0);
    assert_eq!(
        value(&mut engine.session_for_tenant(b).unwrap(), "session"),
        0
    );
    assert_eq!(
        value(
            &mut engine.session_for_tenant(replacement).unwrap(),
            "global"
        ),
        1
    );
}

#[test]
fn corrupt_global_setting_is_rejected_on_reopen() {
    let mut fixture = Fixture::new();
    let mut session = fixture.session();
    sql(&mut session, "SET GLOBAL enable_privilege_cache = off");
    drop(session);
    fixture.engine.take();
    #[cfg(feature = "rocks-sql")]
    {
        let db = physical::open(&fixture.path);
        let key = physical::key("format", b"privilege_cache/0000000000000000");
        assert!(db.get(&key).unwrap().is_some());
        db.put(key, 2u64.to_le_bytes()).unwrap();
    }
    #[cfg(not(feature = "rocks-sql"))]
    {
        let db = Database::open(fixture.path.join("mors.redb")).unwrap();
        let tx = db.begin_write().unwrap();
        tx.open_table(TableDefinition::<&str, u64>::new("format"))
            .unwrap()
            .insert("privilege_cache/0000000000000000", 2)
            .unwrap();
        tx.commit().unwrap();
        drop(db);
    }
    assert!(Engine::open(&fixture.path).is_err());
}

#[test]
#[ignore = "requires MORS_OLD_BINARY pointing at a v22 reader"]
fn previous_reader_rejects_v23() {
    let mut fixture = Fixture::new();
    let mut session = fixture.session();
    sql(&mut session, "SET GLOBAL enable_privilege_cache = off");
    drop(session);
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
    assert_eq!(value(&mut fixture.session(), "global"), 0);
}
