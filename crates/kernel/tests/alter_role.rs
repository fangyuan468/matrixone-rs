mod common;
#[cfg(feature = "rocks-sql")]
#[path = "common/physical.rs"]
#[allow(dead_code)]
mod physical;

use common::{Fixture, sql};
use mors_kernel::engine::Engine;
#[cfg(not(feature = "rocks-sql"))]
use redb::{Database, TableDefinition};

#[test]
fn rename_retains_identity_and_grants_but_revocation_is_immediate() {
    let mut fixture = Fixture::new();
    let engine = fixture.engine.as_ref().unwrap();
    let mut admin = engine.session();
    for statement in [
        "CREATE ROLE worker,base,target,other",
        "CREATE USER actor IDENTIFIED BY 'synthetic' DEFAULT ROLE worker",
        "CREATE USER victim IDENTIFIED BY 'synthetic' DEFAULT ROLE target",
        "GRANT target TO other",
        "GRANT CREATE DATABASE ON ACCOUNT * TO target",
    ] {
        sql(&mut admin, statement);
    }
    let actor_id = engine
        .internal_account_user("sys", "actor", None)
        .unwrap()
        .unwrap()
        .session;
    let victim_id = engine
        .internal_account_user("sys", "victim", None)
        .unwrap()
        .unwrap()
        .session;
    let mut actor = engine.session_for_user(actor_id).unwrap();
    let mut victim = engine.session_for_user(victim_id).unwrap();
    assert!(
        actor
            .execute("ALTER ROLE target RENAME TO renamed", &[], false)
            .is_err()
    );
    sql(&mut admin, "GRANT ALTER ROLE ON ACCOUNT * TO base");
    sql(&mut admin, "GRANT base TO worker");
    sql(&mut actor, "ALTER ROLE target RENAME TO renamed");
    assert!(
        engine
            .internal_account_user("sys", "victim", Some("target"))
            .unwrap()
            .is_none()
    );
    assert!(
        engine
            .internal_account_user("sys", "victim", Some("renamed"))
            .unwrap()
            .is_some()
    );
    sql(&mut victim, "CREATE DATABASE after_rename");
    sql(&mut admin, "CREATE ROLE target");
    sql(&mut admin, "GRANT CREATE USER ON ACCOUNT * TO target");
    assert!(
        victim
            .execute(
                "CREATE USER unauthorized IDENTIFIED BY 'synthetic'",
                &[],
                false
            )
            .is_err()
    );
    sql(
        &mut admin,
        "REVOKE CREATE DATABASE ON ACCOUNT * FROM renamed",
    );
    assert!(
        victim
            .execute("CREATE DATABASE after_revoke", &[], false)
            .is_err()
    );
    sql(&mut admin, "GRANT CREATE DATABASE ON ACCOUNT * TO renamed");
    sql(&mut victim, "CREATE DATABASE after_regrant");
    sql(&mut admin, "REVOKE base FROM worker");
    assert!(
        actor
            .execute("ALTER ROLE renamed RENAME TO again", &[], false)
            .is_err()
    );
    sql(&mut admin, "DROP ROLE target");
    sql(&mut admin, "GRANT base TO worker");
    sql(&mut actor, "ALTER ROLE renamed RENAME TO again");
    assert!(
        engine
            .internal_account_user("sys", "victim", Some("again"))
            .unwrap()
            .is_some()
    );
    sql(&mut victim, "CREATE DATABASE after_second_rename");
    drop((admin, actor, victim));
    fixture.engine.take();
    fixture.engine = Some(Engine::open(&fixture.path).unwrap());
    let engine = fixture.engine.as_ref().unwrap();
    let identity = engine
        .internal_account_user("sys", "victim", None)
        .unwrap()
        .unwrap()
        .session;
    assert_eq!(identity.role, "again");
    sql(
        &mut engine.session_for_user(identity).unwrap(),
        "CREATE DATABASE after_restart",
    );
}

#[test]
fn rename_updates_default_roles_in_bounded_batches() {
    let fixture = Fixture::new();
    let engine = fixture.engine.as_ref().unwrap();
    let mut admin = engine.session();
    sql(&mut admin, "CREATE ROLE target");
    let users = (0..260)
        .map(|i| format!("u{i} IDENTIFIED BY 'synthetic'"))
        .collect::<Vec<_>>()
        .join(",");
    sql(
        &mut admin,
        &format!("CREATE USER {users} DEFAULT ROLE target"),
    );
    sql(&mut admin, "ALTER ROLE target RENAME TO renamed");
    for i in 0..260 {
        let name = format!("u{i}");
        let identity = engine
            .internal_account_user("sys", &name, None)
            .unwrap()
            .unwrap()
            .session;
        assert_eq!(identity.role, "renamed", "{name}");
    }
}

#[test]
fn concurrent_renames_preserve_the_session_snapshot() {
    let fixture = Fixture::new();
    let engine = fixture.engine.as_ref().unwrap();
    let mut admin = engine.session();
    for statement in [
        "CREATE ROLE target",
        "CREATE USER victim IDENTIFIED BY 'synthetic' DEFAULT ROLE target",
        "CREATE DATABASE d",
        "CREATE TABLE d.t (a INT)",
        "INSERT INTO d.t VALUES (7)",
        "GRANT SELECT ON TABLE d.t TO target",
    ] {
        sql(&mut admin, statement);
    }
    let identity = engine
        .internal_account_user("sys", "victim", None)
        .unwrap()
        .unwrap()
        .session;
    let read_engine = engine.clone();
    let reader = std::thread::spawn(move || {
        let mut session = read_engine.session_for_user(identity).unwrap();
        for _ in 0..300 {
            sql(&mut session, "SELECT a FROM d.t");
        }
    });
    for _ in 0..30 {
        sql(&mut admin, "ALTER ROLE target RENAME TO renamed");
        sql(&mut admin, "ALTER ROLE renamed RENAME TO target");
    }
    reader.join().unwrap();
}

#[test]
fn role_renames_stay_within_their_tenant() {
    let fixture = Fixture::new();
    let engine = fixture.engine.as_ref().unwrap();
    let mut system = engine.session();
    for account in ["a", "b"] {
        sql(
            &mut system,
            &format!("CREATE ACCOUNT {account} ADMIN_NAME admin IDENTIFIED BY 'synthetic'"),
        );
        let tenant = engine
            .internal_account_admin(account, "admin")
            .unwrap()
            .unwrap()
            .tenant;
        let mut admin = engine.session_for_tenant(tenant).unwrap();
        sql(&mut admin, "CREATE ROLE r");
        sql(
            &mut admin,
            "CREATE USER u IDENTIFIED BY 'synthetic' DEFAULT ROLE r",
        );
        if account == "a" {
            sql(&mut admin, "ALTER ROLE r RENAME TO renamed");
        }
    }
    assert_eq!(
        engine
            .internal_account_user("a", "u", None)
            .unwrap()
            .unwrap()
            .session
            .role,
        "renamed"
    );
    assert_eq!(
        engine
            .internal_account_user("b", "u", None)
            .unwrap()
            .unwrap()
            .session
            .role,
        "r"
    );
}

#[test]
fn new_bit_is_rejected_in_an_old_format() {
    let mut fixture = Fixture::new();
    let mut admin = fixture.session();
    sql(&mut admin, "CREATE ROLE r");
    sql(&mut admin, "GRANT CREATE USER ON ACCOUNT * TO r");
    drop(admin);
    fixture.engine.take();
    #[cfg(feature = "rocks-sql")]
    {
        let db = physical::open(&fixture.path);
        let key = physical::key("account_management_grants_v1", b"0000000000000001");
        assert!(db.get(&key).unwrap().is_some());
        db.put(key, [32]).unwrap();
    }
    #[cfg(not(feature = "rocks-sql"))]
    {
        let db = Database::open(fixture.path.join("mors.redb")).unwrap();
        let tx = db.begin_write().unwrap();
        tx.open_table(TableDefinition::<&str, u8>::new(
            "account_management_grants_v1",
        ))
        .unwrap()
        .insert("0000000000000001", 32)
        .unwrap();
        tx.commit().unwrap();
        drop(db);
    }
    assert!(Engine::open(&fixture.path).is_err());
}

#[test]
#[ignore = "requires MORS_OLD_BINARY pointing at a v23 reader"]
fn previous_reader_rejects_v24() {
    let mut fixture = Fixture::new();
    let mut admin = fixture.session();
    sql(&mut admin, "CREATE ROLE r");
    sql(&mut admin, "GRANT ALTER ROLE ON ACCOUNT * TO r");
    drop(admin);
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
}
