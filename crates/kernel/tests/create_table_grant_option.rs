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
const GRANTS: TableDefinition<&str, u8> = TableDefinition::new("database_create_table_grants_v1");

#[test]
fn delegation_obeys_scope_inheritance_secondary_revocation_and_restart() {
    let mut fixture = Fixture::new();
    let engine = fixture.engine.as_ref().unwrap();
    let mut admin = engine.session();
    for statement in [
        "CREATE ROLE worker,base,receiver,leaf,secondary",
        "CREATE USER actor IDENTIFIED BY 'synthetic' DEFAULT ROLE worker",
        "CREATE USER recipient IDENTIFIED BY 'synthetic' DEFAULT ROLE receiver",
        "GRANT secondary TO actor",
        "CREATE DATABASE d",
        "CREATE DATABASE e",
        "GRANT base TO worker",
        "GRANT CREATE TABLE ON DATABASE * TO base",
    ] {
        sql(&mut admin, statement);
    }
    let identity = engine
        .internal_account_user("sys", "actor", None)
        .unwrap()
        .unwrap()
        .session;
    let mut actor = engine.session_for_user(identity).unwrap();
    let identity = engine
        .internal_account_user("sys", "recipient", None)
        .unwrap()
        .unwrap()
        .session;
    let mut recipient = engine.session_for_user(identity).unwrap();
    assert!(
        actor
            .execute("GRANT CREATE TABLE ON DATABASE * TO receiver", &[], false)
            .is_err()
    );
    sql(
        &mut admin,
        "GRANT CREATE TABLE ON DATABASE d TO worker WITH GRANT OPTION",
    );
    assert!(
        actor
            .execute("GRANT CREATE TABLE ON DATABASE * TO receiver", &[], false)
            .is_err()
    );
    assert!(
        actor
            .execute("GRANT CREATE TABLE ON DATABASE e TO receiver", &[], false)
            .is_err()
    );
    sql(
        &mut actor,
        "GRANT CREATE TABLE ON DATABASE d TO receiver WITH GRANT OPTION",
    );
    sql(&mut recipient, "CREATE TABLE d.first (a INT)");
    assert!(
        recipient
            .execute("CREATE TABLE e.first (a INT)", &[], false)
            .is_err()
    );
    sql(&mut recipient, "GRANT CREATE TABLE ON DATABASE d TO leaf");
    sql(&mut admin, "REVOKE CREATE TABLE ON DATABASE d FROM worker");
    assert!(
        actor
            .execute("GRANT CREATE TABLE ON DATABASE d TO receiver", &[], false)
            .is_err()
    );
    sql(&mut recipient, "CREATE TABLE d.after_revoke (a INT)");
    sql(
        &mut recipient,
        "GRANT CREATE TABLE ON DATABASE d TO leaf WITH GRANT OPTION",
    );
    sql(&mut admin, "GRANT CREATE TABLE ON DATABASE d TO receiver");
    assert!(
        recipient
            .execute("GRANT CREATE TABLE ON DATABASE d TO leaf", &[], false)
            .is_err()
    );
    sql(
        &mut admin,
        "GRANT CREATE TABLE ON DATABASE * TO base WITH GRANT OPTION",
    );
    sql(&mut actor, "GRANT CREATE TABLE ON DATABASE e TO receiver");
    sql(&mut recipient, "CREATE TABLE e.after_global (a INT)");
    sql(&mut admin, "REVOKE CREATE TABLE ON DATABASE * FROM base");
    sql(
        &mut admin,
        "GRANT CREATE TABLE ON DATABASE * TO secondary WITH GRANT OPTION",
    );
    assert!(
        actor
            .execute("GRANT CREATE TABLE ON DATABASE * TO receiver", &[], false)
            .is_err()
    );
    sql(&mut actor, "SET SECONDARY ROLE ALL");
    sql(
        &mut actor,
        "GRANT CREATE TABLE ON DATABASE * TO receiver WITH GRANT OPTION",
    );
    sql(
        &mut admin,
        "REVOKE CREATE TABLE ON DATABASE * FROM secondary",
    );
    assert!(
        actor
            .execute("GRANT CREATE TABLE ON DATABASE * TO leaf", &[], false)
            .is_err()
    );
    // v19/v18 features after v20 must not lower its format.
    sql(&mut admin, "GRANT CREATE USER ON ACCOUNT * TO worker");
    sql(&mut admin, "GRANT SELECT ON TABLE d.first TO worker");
    drop((admin, actor, recipient));
    fixture.engine.take();
    fixture.engine = Some(Engine::open(&fixture.path).unwrap());
    let engine = fixture.engine.as_ref().unwrap();
    let identity = engine
        .internal_account_user("sys", "recipient", None)
        .unwrap()
        .unwrap()
        .session;
    let mut recipient = engine.session_for_user(identity).unwrap();
    sql(&mut recipient, "GRANT CREATE TABLE ON DATABASE * TO leaf");
    let mut admin = engine.session();
    sql(&mut admin, "GRANT CREATE TABLE ON DATABASE *.* TO receiver");
    assert!(
        recipient
            .execute("GRANT CREATE TABLE ON DATABASE * TO leaf", &[], false)
            .is_err()
    );
    sql(&mut admin, "DROP DATABASE d");
    sql(&mut admin, "CREATE DATABASE d");
    // The independent global grant remains, but the old d-specific grant is gone.
    sql(&mut recipient, "CREATE TABLE d.new_table (a INT)");
    sql(
        &mut admin,
        "REVOKE CREATE TABLE ON DATABASE * FROM receiver",
    );
    assert!(
        recipient
            .execute("CREATE TABLE d.no_old_scope (a INT)", &[], false)
            .is_err()
    );
}

#[test]
fn corrupt_option_without_privilege_is_rejected() {
    let mut fixture = Fixture::new();
    let mut admin = fixture.session();
    sql(&mut admin, "CREATE ROLE r");
    sql(
        &mut admin,
        "GRANT CREATE TABLE ON DATABASE * TO r WITH GRANT OPTION",
    );
    drop(admin);
    fixture.engine.take();
    #[cfg(feature = "rocks-sql")]
    {
        let db = physical::open(&fixture.path);
        let key = physical::key("database_create_table_grants_v1", b"*/0000000000000001");
        assert!(db.get(&key).unwrap().is_some());
        db.put(key, [16]).unwrap();
    }
    #[cfg(not(feature = "rocks-sql"))]
    {
        let db = Database::open(fixture.path.join("mors.redb")).unwrap();
        let tx = db.begin_write().unwrap();
        tx.open_table(GRANTS)
            .unwrap()
            .insert("*/0000000000000001", 16)
            .unwrap();
        tx.commit().unwrap();
        drop(db);
    }
    assert!(Engine::open(&fixture.path).is_err());
}

#[test]
#[ignore = "requires MORS_OLD_BINARY pointing at a v19 reader"]
fn previous_reader_refuses_v20_after_later_v19_and_v18_operations() {
    let mut fixture = Fixture::new();
    let mut admin = fixture.session();
    for statement in [
        "CREATE ROLE r",
        "GRANT CREATE TABLE ON DATABASE * TO r WITH GRANT OPTION",
        "GRANT CREATE USER ON ACCOUNT * TO r",
        "CREATE DATABASE d",
        "CREATE TABLE d.t (a INT)",
        "GRANT SELECT ON TABLE d.t TO r",
    ] {
        sql(&mut admin, statement);
    }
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
