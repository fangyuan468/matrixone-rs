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
fn deletion_privileges_scope_delegation_and_revocation_survive_restart() {
    let mut fixture = Fixture::new();
    let engine = fixture.engine.as_ref().unwrap();
    let mut admin = engine.session();
    for statement in [
        "CREATE ROLE upstream,active,recipient,leaf",
        "CREATE USER actor IDENTIFIED BY 'synthetic' DEFAULT ROLE active",
        "CREATE USER receiver IDENTIFIED BY 'synthetic' DEFAULT ROLE recipient",
        "GRANT upstream TO active",
        "CREATE DATABASE d",
        "CREATE DATABASE d2",
        "CREATE DATABASE d3",
        "CREATE TABLE d.t1 (a INT)",
        "CREATE TABLE d.t2 (a INT)",
        "CREATE TABLE d2.t (a INT)",
        "GRANT DROP DATABASE ON ACCOUNT * TO upstream WITH GRANT OPTION",
        "GRANT DROP TABLE ON DATABASE d TO upstream WITH GRANT OPTION",
        "GRANT CREATE TABLE ON DATABASE d TO upstream WITH GRANT OPTION",
    ] {
        sql(&mut admin, statement);
    }
    let user = |name| {
        engine
            .session_for_user(
                engine
                    .internal_account_user("sys", name, None)
                    .unwrap()
                    .unwrap()
                    .session,
            )
            .unwrap()
    };
    let mut actor = user("actor");
    let mut receiver = user("receiver");
    assert!(receiver.execute("DROP TABLE d.t2", &[], false).is_err());
    sql(&mut actor, "DROP DATABASE d3");
    sql(&mut actor, "DROP TABLE d.t1");
    assert!(actor.execute("DROP TABLE d2.t", &[], false).is_err());
    assert!(
        actor
            .execute("GRANT DROP DATABASE ON ACCOUNT * TO recipient", &[], false)
            .is_err()
    );
    sql(&mut admin, "GRANT upstream TO active WITH GRANT OPTION");
    sql(
        &mut actor,
        "GRANT DROP DATABASE ON ACCOUNT * TO recipient WITH GRANT OPTION",
    );
    sql(
        &mut admin,
        "REVOKE DROP DATABASE ON ACCOUNT * FROM recipient",
    );
    sql(&mut admin, "GRANT upstream TO active");
    assert!(
        actor
            .execute("GRANT DROP DATABASE ON ACCOUNT * TO recipient", &[], false)
            .is_err()
    );
    assert!(
        actor
            .execute("GRANT DROP TABLE ON DATABASE * TO recipient", &[], false)
            .is_err()
    );
    sql(
        &mut actor,
        "GRANT DROP TABLE ON DATABASE d TO recipient WITH GRANT OPTION",
    );
    sql(
        &mut admin,
        "GRANT DROP DATABASE ON ACCOUNT * TO active WITH GRANT OPTION",
    );
    sql(
        &mut actor,
        "GRANT DROP DATABASE ON ACCOUNT * TO recipient WITH GRANT OPTION",
    );
    sql(&mut actor, "CREATE TABLE d.multi1 (a INT)");
    sql(&mut actor, "CREATE TABLE d.multi2 (a INT)");
    assert!(
        actor
            .execute("DROP TABLE d.multi1,d2.t", &[], false)
            .is_err()
    );
    assert_eq!(
        sql(&mut admin, "SELECT * FROM d.multi1").rows,
        Vec::<Vec<mors_kernel::engine::Cell>>::new()
    );
    sql(&mut actor, "DROP TABLE d.multi1,d.multi2");
    sql(
        &mut admin,
        "REVOKE DROP DATABASE ON ACCOUNT * FROM active,upstream",
    );
    sql(&mut admin, "REVOKE DROP TABLE ON DATABASE d FROM upstream");
    assert!(actor.execute("DROP DATABASE d2", &[], false).is_err());
    assert!(actor.execute("DROP TABLE d.t2", &[], false).is_err());
    sql(&mut actor, "CREATE TABLE d.still_allowed (a INT)");
    sql(&mut actor, "GRANT CREATE TABLE ON DATABASE d TO leaf");
    drop((admin, actor, receiver));
    fixture.engine.take();
    fixture.engine = Some(Engine::open(&fixture.path).unwrap());
    let engine = fixture.engine.as_ref().unwrap();
    let identity = engine
        .internal_account_user("sys", "receiver", None)
        .unwrap()
        .unwrap()
        .session;
    let mut receiver = engine.session_for_user(identity).unwrap();
    sql(&mut receiver, "GRANT DROP DATABASE ON ACCOUNT * TO leaf");
    sql(&mut receiver, "GRANT DROP TABLE ON DATABASE d TO leaf");
    sql(&mut receiver, "DROP TABLE d.t2");
    sql(&mut receiver, "DROP DATABASE d2");
    let mut admin = engine.session();
    sql(
        &mut admin,
        "REVOKE IF EXISTS DROP DATABASE ON ACCOUNT * FROM recipient,missing",
    );
    sql(
        &mut admin,
        "REVOKE IF EXISTS DROP TABLE ON DATABASE d FROM recipient,missing",
    );
    assert!(
        receiver
            .execute("DROP DATABASE IF EXISTS absent", &[], false)
            .is_err()
    );
    assert!(
        receiver
            .execute("DROP TABLE IF EXISTS d.absent", &[], false)
            .is_err()
    );
}

#[test]
fn database_recreation_and_tenant_deletion_clean_only_their_own_grants() {
    let mut fixture = Fixture::new();
    let engine = fixture.engine.as_ref().unwrap();
    let mut sys = engine.session();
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
        for statement in [
            "CREATE ROLE r,receiver",
            "CREATE USER u IDENTIFIED BY 'synthetic' DEFAULT ROLE r",
            "CREATE DATABASE d",
            "CREATE TABLE d.t (a INT)",
            "GRANT DROP DATABASE ON ACCOUNT * TO r WITH GRANT OPTION",
            "GRANT DROP TABLE ON DATABASE d TO r WITH GRANT OPTION",
        ] {
            sql(&mut admin, statement);
        }
        if account == "a" {
            sql(&mut admin, "DROP DATABASE d");
            sql(&mut admin, "CREATE DATABASE d");
            sql(&mut admin, "CREATE TABLE d.t (a INT)");
            let identity = engine
                .internal_account_user("a", "u", None)
                .unwrap()
                .unwrap()
                .session;
            let mut user = engine.session_for_user(identity).unwrap();
            assert!(user.execute("DROP TABLE d.t", &[], false).is_err());
            sql(&mut user, "DROP DATABASE d");
        }
    }
    sql(&mut sys, "DROP ACCOUNT a");
    drop(sys);
    fixture.engine.take();
    fixture.engine = Some(Engine::open(&fixture.path).unwrap());
    let engine = fixture.engine.as_ref().unwrap();
    let identity = engine
        .internal_account_user("b", "u", None)
        .unwrap()
        .unwrap()
        .session;
    let mut user = engine.session_for_user(identity).unwrap();
    sql(&mut user, "GRANT DROP DATABASE ON ACCOUNT * TO receiver");
    sql(&mut user, "GRANT DROP TABLE ON DATABASE d TO receiver");
    sql(&mut user, "DROP TABLE d.t");
    sql(&mut user, "DROP DATABASE d");
}

#[test]
fn malformed_drop_privilege_markers_fail_closed() {
    #[cfg(not(feature = "rocks-sql"))]
    const GRANTS: TableDefinition<&str, u8> =
        TableDefinition::new("database_create_table_grants_v1");
    #[cfg(not(feature = "rocks-sql"))]
    const FORMAT: TableDefinition<&str, u64> = TableDefinition::new("format");
    for (marker, downgrade) in [(64, false), (32, true)] {
        let mut fixture = Fixture::new();
        let mut admin = fixture.session();
        sql(&mut admin, "CREATE ROLE r");
        sql(&mut admin, "CREATE DATABASE d");
        sql(&mut admin, "GRANT DROP TABLE ON DATABASE d TO r");
        drop(admin);
        fixture.engine.take();
        #[cfg(feature = "rocks-sql")]
        {
            let db = physical::open(&fixture.path);
            let key = physical::key("database_create_table_grants_v1", b"d/0000000000000001");
            assert!(db.get(&key).unwrap().is_some());
            db.put(key, [marker]).unwrap();
            if downgrade {
                db.put(physical::key("format", b"version"), 21u64.to_le_bytes())
                    .unwrap();
            }
        }
        #[cfg(not(feature = "rocks-sql"))]
        {
            let db = Database::open(fixture.path.join("mors.redb")).unwrap();
            let tx = db.begin_write().unwrap();
            tx.open_table(GRANTS)
                .unwrap()
                .insert("d/0000000000000001", marker)
                .unwrap();
            if downgrade {
                tx.open_table(FORMAT)
                    .unwrap()
                    .insert("version", 21)
                    .unwrap();
            }
            tx.commit().unwrap();
            drop(db);
        }
        assert!(Engine::open(&fixture.path).is_err(), "{marker} {downgrade}");
    }
}

#[test]
#[ignore = "requires MORS_OLD_BINARY pointing at a v21 reader"]
fn previous_reader_refuses_v22_after_other_grant_operations() {
    let mut fixture = Fixture::new();
    let mut admin = fixture.session();
    for statement in [
        "CREATE ROLE r,s",
        "GRANT DROP DATABASE ON ACCOUNT * TO r WITH GRANT OPTION",
        "GRANT DROP TABLE ON DATABASE * TO r WITH GRANT OPTION",
        "GRANT r TO s WITH GRANT OPTION",
        "GRANT CREATE TABLE ON DATABASE * TO r WITH GRANT OPTION",
        "GRANT CREATE USER ON ACCOUNT * TO r",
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
