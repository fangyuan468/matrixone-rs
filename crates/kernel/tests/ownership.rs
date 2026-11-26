mod common;
#[path = "common/physical.rs"]
#[allow(dead_code)]
mod physical;

use common::{Fixture, sql};
use mors_kernel::engine::{Cell, Engine, UserSessionIdentity};
#[cfg(not(feature = "rocks-sql"))]
use redb::TableDefinition;

fn identity(engine: &Engine, user: &str) -> UserSessionIdentity {
    engine
        .internal_account_user("a", user, None)
        .unwrap()
        .unwrap()
        .session
}

fn setup(fixture: &Fixture) -> (u64, UserSessionIdentity, UserSessionIdentity) {
    let mut sys = fixture.session();
    sql(
        &mut sys,
        "CREATE ACCOUNT a ADMIN_NAME admin IDENTIFIED BY 'synthetic'",
    );
    let engine = fixture.engine.as_ref().unwrap();
    let tenant = engine
        .internal_account_admin("a", "admin")
        .unwrap()
        .unwrap()
        .tenant;
    let mut admin = engine.session_for_tenant(tenant).unwrap();
    for statement in [
        "CREATE ROLE r",
        "CREATE ROLE other",
        "GRANT CREATE DATABASE ON ACCOUNT * TO r",
        "CREATE USER u IDENTIFIED BY 'synthetic' DEFAULT ROLE r",
        "CREATE USER peer IDENTIFIED BY 'synthetic' DEFAULT ROLE r",
        "CREATE USER outsider IDENTIFIED BY 'synthetic' DEFAULT ROLE other",
    ] {
        sql(&mut admin, statement);
    }
    (tenant, identity(engine, "u"), identity(engine, "outsider"))
}

#[test]
fn ownership_is_role_scoped_transactional_and_removed_with_objects() {
    let mut fixture = Fixture::new();
    let (tenant, owner, outsider) = setup(&fixture);
    let engine = fixture.engine.as_ref().unwrap();
    let mut admin = engine.session_for_tenant(tenant).unwrap();
    let mut user = engine.session_for_user(owner.clone()).unwrap();
    let mut peer = engine.session_for_user(identity(engine, "peer")).unwrap();
    let mut other = engine.session_for_user(outsider).unwrap();
    sql(&mut user, "CREATE DATABASE mine");
    assert_eq!(
        user.execute("USE mine", &[], false).unwrap_err().code,
        20101
    );
    sql(&mut user, "CREATE TABLE mine.t(id INT)");
    sql(&mut user, "INSERT INTO mine.t VALUES (42)");
    assert_eq!(
        sql(&mut peer, "SELECT id FROM mine.t").rows,
        vec![vec![Cell::Int(42)]]
    );
    for statement in [
        "USE mine",
        "CREATE TABLE mine.bad(id INT)",
        "SELECT id FROM mine.t",
        "INSERT INTO mine.t VALUES (0)",
        "DROP DATABASE mine",
    ] {
        assert_eq!(
            other.execute(statement, &[], false).unwrap_err().code,
            20101,
            "{statement}"
        );
    }
    sql(&mut admin, "CREATE TABLE mine.admin_t(id INT)");
    sql(&mut admin, "INSERT INTO mine.admin_t VALUES (7)");
    assert_eq!(
        user.execute("SELECT id FROM mine.admin_t", &[], false)
            .unwrap_err()
            .code,
        20101
    );
    sql(&mut user, "CREATE TABLE IF NOT EXISTS mine.admin_t(id INT)");
    assert_eq!(
        user.execute("SELECT id FROM mine.admin_t", &[], false)
            .unwrap_err()
            .code,
        20101
    );
    sql(&mut user, "PREPARE p FROM 'SELECT id FROM mine.t'");
    sql(&mut admin, "DROP TABLE mine.t");
    sql(&mut admin, "CREATE TABLE mine.t(id INT)");
    assert_eq!(
        user.execute("EXECUTE p", &[], false).unwrap_err().code,
        20101
    );
    sql(&mut admin, "REVOKE CREATE DATABASE ON ACCOUNT * FROM r");
    sql(&mut user, "CREATE TABLE mine.after_revoke(id INT)");
    assert_eq!(
        user.execute("CREATE DATABASE denied", &[], false)
            .unwrap_err()
            .code,
        20101
    );
    sql(&mut user, "SET autocommit=0");
    sql(&mut user, "CREATE TABLE mine.rolled_back(id INT)");
    sql(&mut user, "ROLLBACK");
    assert!(
        user.execute("SELECT id FROM mine.rolled_back", &[], false)
            .is_err()
    );
    sql(&mut user, "SET autocommit=1");
    drop((admin, user, peer, other));
    fixture.engine.take();
    fixture.engine = Some(Engine::open(&fixture.path).unwrap());
    let engine = fixture.engine.as_ref().unwrap();
    let mut user = engine.session_for_user(owner).unwrap();
    sql(&mut user, "INSERT INTO mine.after_revoke VALUES (12)");
    assert_eq!(
        sql(&mut user, "SELECT id FROM mine.after_revoke").rows,
        vec![vec![Cell::Int(12)]]
    );
    sql(&mut user, "DROP TABLE mine.admin_t");
    sql(&mut user, "DROP DATABASE mine");
    let mut admin = engine.session_for_tenant(tenant).unwrap();
    sql(&mut admin, "CREATE DATABASE mine");
    assert_eq!(
        user.execute("CREATE TABLE mine.denied(id INT)", &[], false)
            .unwrap_err()
            .code,
        20101
    );
    let mut sys = engine.session();
    sql(&mut sys, "DROP ACCOUNT a");
    drop((user, admin, sys));
    fixture.engine.take();
    assert!(physical::table_keys::<u8>(&fixture.path, "object_owners_v1").is_empty());
    fixture.engine = Some(Engine::open(&fixture.path).unwrap());
}

#[test]
fn invalid_owner_role_is_rejected_on_reopen() {
    let mut fixture = Fixture::new();
    let (_, owner, _) = setup(&fixture);
    let mut user = fixture
        .engine
        .as_ref()
        .unwrap()
        .session_for_user(owner)
        .unwrap();
    sql(&mut user, "CREATE DATABASE mine");
    drop(user);
    fixture.engine.take();
    #[cfg(feature = "rocks-sql")]
    physical::open(&fixture.path)
        .put(
            physical::key(
                "object_owners_v1",
                "\u{1}0000000000000001/mine/000000000000ffff".as_bytes(),
            ),
            [1u8],
        )
        .unwrap();
    #[cfg(not(feature = "rocks-sql"))]
    {
        let db = redb::Database::open(fixture.path.join("mors.redb")).unwrap();
        let tx = db.begin_write().unwrap();
        tx.open_table(TableDefinition::<&str, u8>::new("object_owners_v1"))
            .unwrap()
            .insert("\u{1}0000000000000001/mine/000000000000ffff", 1)
            .unwrap();
        tx.commit().unwrap();
        drop(db);
    }
    assert!(Engine::open(&fixture.path).is_err());
}

#[test]
#[ignore = "requires MORS_OLD_BINARY pointing at a v10 reader"]
fn previous_reader_refuses_v11() {
    let old_binary = std::env::var("MORS_OLD_BINARY").unwrap();
    let mut fixture = Fixture::new();
    let (_, owner, _) = setup(&fixture);
    let mut user = fixture
        .engine
        .as_ref()
        .unwrap()
        .session_for_user(owner)
        .unwrap();
    sql(&mut user, "CREATE DATABASE mine");
    drop(user);
    fixture.engine.take();
    let output = std::process::Command::new(old_binary)
        .args(["serve", "--data"])
        .arg(&fixture.path)
        .args(["--listen", "127.0.0.1:0"])
        .env("MORS_PASSWORD", "synthetic")
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("unsupported storage format"));
    fixture.engine = Some(Engine::open(&fixture.path).unwrap());
}
