mod common;
#[cfg(feature = "rocks-sql")]
#[path = "common/physical.rs"]
#[allow(dead_code)]
mod physical;

use common::{Fixture, sql};
use mors_kernel::engine::Engine;
#[cfg(not(feature = "rocks-sql"))]
use redb::Database;
use redb::TableDefinition;
#[cfg(feature = "rocks-sql")]
use redb::TableHandle;

const USER_OPTIONS: TableDefinition<&str, bool> =
    TableDefinition::new("role_membership_grant_options_v1");
const ROLE_OPTIONS: TableDefinition<&str, bool> =
    TableDefinition::new("role_inheritance_grant_options_v1");

#[test]
fn role_delegation_checks_every_edge_and_enabled_memberships() {
    let mut fixture = Fixture::new();
    let engine = fixture.engine.as_ref().unwrap();
    let mut admin = engine.session();
    for statement in [
        "CREATE ROLE ractive,rmid,rsrc,rdest,rleaf,rother,rdirect",
        "CREATE USER actor IDENTIFIED BY 'synthetic' DEFAULT ROLE ractive",
        "CREATE USER receiver IDENTIFIED BY 'synthetic' DEFAULT ROLE rdest",
        "GRANT rmid TO ractive WITH GRANT OPTION",
        "GRANT rsrc TO rmid",
    ] {
        sql(&mut admin, statement);
    }
    let mut actor = engine
        .session_for_user(
            engine
                .internal_account_user("sys", "actor", None)
                .unwrap()
                .unwrap()
                .session,
        )
        .unwrap();
    let mut receiver = engine
        .session_for_user(
            engine
                .internal_account_user("sys", "receiver", None)
                .unwrap()
                .unwrap()
                .session,
        )
        .unwrap();
    assert!(actor.execute("GRANT rsrc TO rdest", &[], false).is_err());
    sql(&mut admin, "GRANT rsrc TO rmid WITH GRANT OPTION");
    assert!(
        actor
            .execute("GRANT rsrc,rother TO rdest", &[], false)
            .is_err()
    );
    assert!(receiver.execute("GRANT rsrc TO rleaf", &[], false).is_err());
    sql(&mut actor, "GRANT rsrc TO rdest WITH GRANT OPTION");
    sql(&mut receiver, "GRANT rsrc TO rleaf WITH GRANT OPTION");
    assert!(
        receiver
            .execute("REVOKE rsrc FROM rleaf", &[], false)
            .is_err()
    );
    sql(&mut admin, "REVOKE rsrc FROM rmid");
    assert!(actor.execute("GRANT rsrc TO rother", &[], false).is_err());
    sql(&mut receiver, "GRANT rsrc TO rother");
    sql(&mut admin, "GRANT rsrc TO rdest");
    assert!(
        receiver
            .execute("GRANT rsrc TO rother", &[], false)
            .is_err()
    );

    sql(&mut admin, "GRANT rdirect TO actor WITH GRANT OPTION");
    assert!(actor.execute("GRANT rdirect TO rleaf", &[], false).is_err());
    sql(&mut actor, "SET SECONDARY ROLE ALL");
    sql(&mut actor, "GRANT rdirect TO rleaf WITH GRANT OPTION");
    sql(&mut admin, "GRANT rdirect TO actor");
    assert!(actor.execute("GRANT rdirect TO rleaf", &[], false).is_err());
    sql(&mut admin, "GRANT ractive TO actor WITH GRANT OPTION");
    sql(&mut actor, "GRANT ractive TO rother");
    sql(&mut admin, "GRANT ractive TO actor");
    assert!(actor.execute("GRANT ractive TO rleaf", &[], false).is_err());

    // Both grant-option kinds and ordinary grants survive restart.
    sql(&mut admin, "GRANT rsrc TO rdest WITH GRANT OPTION");
    sql(&mut admin, "GRANT rdirect TO actor WITH GRANT OPTION");
    drop((admin, actor, receiver));
    fixture.engine.take();
    fixture.engine = Some(Engine::open(&fixture.path).unwrap());
    let engine = fixture.engine.as_ref().unwrap();
    let mut receiver = engine
        .session_for_user(
            engine
                .internal_account_user("sys", "receiver", None)
                .unwrap()
                .unwrap()
                .session,
        )
        .unwrap();
    sql(&mut receiver, "GRANT rsrc TO rleaf");
    let mut admin = engine.session();
    sql(&mut admin, "DROP USER actor");
    sql(&mut admin, "DROP ROLE rsrc");
    sql(&mut admin, "CREATE ROLE rsrc");
    assert!(
        receiver
            .execute("GRANT rsrc TO rother", &[], false)
            .is_err()
    );
    drop((admin, receiver));
    fixture.engine.take();
    fixture.engine = Some(Engine::open(&fixture.path).unwrap());
}

#[test]
fn orphan_or_false_grant_option_fails_closed_on_restart() {
    for (table, key, value) in [
        (USER_OPTIONS, "0000000000000002/0000000000000001", false),
        (ROLE_OPTIONS, "0000000000000001/0000000000000001", true),
    ] {
        let mut fixture = Fixture::new();
        let mut admin = fixture.session();
        for statement in [
            "CREATE ROLE r",
            "CREATE USER u IDENTIFIED BY 'synthetic' DEFAULT ROLE r",
            "GRANT r TO u WITH GRANT OPTION",
        ] {
            sql(&mut admin, statement);
        }
        drop(admin);
        fixture.engine.take();
        #[cfg(feature = "rocks-sql")]
        physical::open(&fixture.path)
            .put(
                physical::key(table.name(), key.as_bytes()),
                [u8::from(value)],
            )
            .unwrap();
        #[cfg(not(feature = "rocks-sql"))]
        {
            let db = Database::open(fixture.path.join("mors.redb")).unwrap();
            let tx = db.begin_write().unwrap();
            tx.open_table(table).unwrap().insert(key, value).unwrap();
            tx.commit().unwrap();
            drop(db);
        }
        assert!(Engine::open(&fixture.path).is_err());
    }
}

#[test]
fn option_table_in_an_older_format_is_rejected() {
    let mut fixture = Fixture::new();
    let mut admin = fixture.session();
    sql(&mut admin, "CREATE ROLE r,s");
    sql(&mut admin, "GRANT r TO s");
    drop(admin);
    fixture.engine.take();
    #[cfg(feature = "rocks-sql")]
    {
        let db = physical::open(&fixture.path);
        let marker = [b"\0".as_slice(), ROLE_OPTIONS.name().as_bytes()].concat();
        assert!(db.get(&marker).unwrap().is_none());
        let mut batch = rocksdb::WriteBatch::default();
        batch.put(marker, b"&str:bool");
        batch.put(
            physical::key(ROLE_OPTIONS.name(), b"0000000000000002/0000000000000001"),
            [1u8],
        );
        db.write(batch).unwrap();
    }
    #[cfg(not(feature = "rocks-sql"))]
    {
        let db = Database::open(fixture.path.join("mors.redb")).unwrap();
        let tx = db.begin_write().unwrap();
        tx.open_table(ROLE_OPTIONS)
            .unwrap()
            .insert("0000000000000002/0000000000000001", true)
            .unwrap();
        tx.commit().unwrap();
        drop(db);
    }
    assert!(Engine::open(&fixture.path).is_err());
}

#[test]
fn deleting_tenant_does_not_leak_or_remove_other_tenant_options() {
    let mut fixture = Fixture::new();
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
        for statement in [
            "CREATE ROLE r,s,d",
            "CREATE USER u IDENTIFIED BY 'synthetic' DEFAULT ROLE s",
            "GRANT r TO s WITH GRANT OPTION",
        ] {
            sql(&mut admin, statement);
        }
    }
    sql(&mut system, "DROP ACCOUNT a");
    sql(
        &mut system,
        "CREATE ACCOUNT a ADMIN_NAME admin IDENTIFIED BY 'synthetic'",
    );
    let tenant = engine
        .internal_account_admin("a", "admin")
        .unwrap()
        .unwrap()
        .tenant;
    let mut admin = engine.session_for_tenant(tenant).unwrap();
    sql(&mut admin, "CREATE ROLE r,s,d");
    sql(
        &mut admin,
        "CREATE USER u IDENTIFIED BY 'synthetic' DEFAULT ROLE s",
    );
    drop((system, admin));
    fixture.engine.take();
    fixture.engine = Some(Engine::open(&fixture.path).unwrap());
    let engine = fixture.engine.as_ref().unwrap();
    for (account, expected) in [("a", false), ("b", true)] {
        let identity = engine
            .internal_account_user(account, "u", None)
            .unwrap()
            .unwrap()
            .session;
        let mut actor = engine.session_for_user(identity).unwrap();
        assert_eq!(
            actor.execute("GRANT r TO d", &[], false).is_ok(),
            expected,
            "{account}"
        );
    }
}

#[test]
#[ignore = "requires MORS_OLD_BINARY pointing at a v20 reader"]
fn previous_reader_refuses_v21_after_other_grant_operations() {
    let mut fixture = Fixture::new();
    let mut admin = fixture.session();
    for statement in [
        "CREATE ROLE r,s",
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
