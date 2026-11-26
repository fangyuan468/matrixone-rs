mod common;
#[cfg(feature = "rocks-sql")]
#[path = "common/physical.rs"]
#[allow(dead_code)]
mod physical;

use common::{Fixture, sql};
use mors_kernel::engine::Engine;
#[cfg(not(feature = "rocks-sql"))]
use redb::{Database, ReadableTable, TableDefinition};

#[cfg(not(feature = "rocks-sql"))]
const GRANTS: TableDefinition<&str, u8> = TableDefinition::new("account_management_grants_v1");
#[cfg(not(feature = "rocks-sql"))]
const FORMAT: TableDefinition<&str, u64> = TableDefinition::new("format");

#[test]
fn role_management_and_delegation_are_distinct_and_survive_restart() {
    let mut fixture = Fixture::new();
    let engine = fixture.engine.as_ref().unwrap();
    let mut admin = engine.session();
    for statement in [
        "CREATE ROLE worker,base,target,recipient",
        "CREATE USER actor IDENTIFIED BY 'synthetic' DEFAULT ROLE worker",
        "CREATE USER victim IDENTIFIED BY 'synthetic' DEFAULT ROLE recipient",
        "GRANT base TO actor",
    ] {
        sql(&mut admin, statement);
    }
    let identity = engine
        .internal_account_user("sys", "actor", None)
        .unwrap()
        .unwrap()
        .session;
    let mut actor = engine.session_for_user(identity).unwrap();
    let membership = "GRANT target TO victim";
    let privilege = "GRANT MANAGE GRANTS ON ACCOUNT * TO recipient";
    assert!(actor.execute(membership, &[], false).is_err());
    assert!(
        admin
            .execute(
                "GRANT MANAGE GRANTS ON ACCOUNT * TO worker,missing",
                &[],
                false
            )
            .is_err()
    );
    assert!(actor.execute(membership, &[], false).is_err());
    sql(&mut admin, "GRANT MANAGE GRANTS ON ACCOUNT * TO worker");
    sql(&mut actor, membership);
    sql(&mut actor, "REVOKE target FROM victim");
    assert!(actor.execute(privilege, &[], false).is_err());
    assert!(
        actor
            .execute("GRANT CREATE USER ON ACCOUNT * TO recipient", &[], false)
            .is_err()
    );
    assert!(
        actor
            .execute("REVOKE CREATE USER ON ACCOUNT * FROM recipient", &[], false)
            .is_err()
    );
    sql(
        &mut admin,
        "GRANT MANAGE GRANTS ON ACCOUNT * TO worker WITH GRANT OPTION",
    );
    sql(&mut actor, privilege);
    sql(&mut admin, "GRANT MANAGE GRANTS ON ACCOUNT * TO worker");
    assert!(actor.execute(privilege, &[], false).is_err());
    sql(&mut admin, "REVOKE MANAGE GRANTS ON ACCOUNT * FROM worker");
    assert!(actor.execute(membership, &[], false).is_err());
    sql(
        &mut admin,
        "GRANT MANAGE GRANTS ON ACCOUNT * TO base WITH GRANT OPTION",
    );
    sql(&mut admin, "GRANT base TO worker");
    sql(&mut actor, membership);
    assert!(actor.execute(privilege, &[], false).is_err());
    sql(&mut admin, "GRANT base TO worker WITH GRANT OPTION");
    sql(&mut actor, privilege);
    sql(&mut admin, "REVOKE base FROM worker");
    assert!(
        actor
            .execute("REVOKE target FROM victim", &[], false)
            .is_err()
    );
    sql(&mut actor, "SET SECONDARY ROLE ALL");
    sql(&mut actor, "REVOKE target FROM victim");
    sql(&mut actor, "SET SECONDARY ROLE NONE");
    assert!(actor.execute(membership, &[], false).is_err());
    drop((actor, admin));
    fixture.engine.take();
    fixture.engine = Some(Engine::open(&fixture.path).unwrap());
    let engine = fixture.engine.as_ref().unwrap();
    let identity = engine
        .internal_account_user("sys", "actor", None)
        .unwrap()
        .unwrap()
        .session;
    let mut actor = engine.session_for_user(identity).unwrap();
    assert!(actor.execute(membership, &[], false).is_err());
    sql(&mut actor, "SET SECONDARY ROLE ALL");
    sql(&mut actor, membership);
    let mut admin = engine.session();
    sql(&mut admin, "REVOKE MANAGE GRANTS ON ACCOUNT * FROM base");
    assert!(
        actor
            .execute("REVOKE target FROM victim", &[], false)
            .is_err()
    );
}

#[test]
fn role_management_stays_in_its_tenant_after_account_deletion() {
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
            "CREATE ROLE r,target,recipient",
            "CREATE USER actor IDENTIFIED BY 'synthetic' DEFAULT ROLE r",
            "CREATE USER victim IDENTIFIED BY 'synthetic' DEFAULT ROLE recipient",
        ] {
            sql(&mut admin, statement);
        }
        if account == "a" {
            sql(
                &mut admin,
                "GRANT MANAGE GRANTS ON ACCOUNT * TO r WITH GRANT OPTION",
            );
        }
    }
    for account in ["a", "b"] {
        let identity = engine
            .internal_account_user(account, "actor", None)
            .unwrap()
            .unwrap()
            .session;
        let mut actor = engine.session_for_user(identity).unwrap();
        assert_eq!(
            actor.execute("GRANT target TO victim", &[], false).is_ok(),
            account == "a"
        );
    }
    sql(&mut system, "DROP ACCOUNT a");
    drop(system);
    fixture.engine.take();
    fixture.engine = Some(Engine::open(&fixture.path).unwrap());
    let engine = fixture.engine.as_ref().unwrap();
    let identity = engine
        .internal_account_user("b", "actor", None)
        .unwrap()
        .unwrap()
        .session;
    let mut actor = engine.session_for_user(identity).unwrap();
    assert!(actor.execute("GRANT target TO victim", &[], false).is_err());
}

#[test]
fn new_privilege_bits_fail_closed_for_old_or_corrupt_formats() {
    for (version, bits) in [(24_u64, 64_u8), (25, 128)] {
        let mut fixture = Fixture::new();
        let mut admin = fixture.session();
        sql(&mut admin, "CREATE ROLE r");
        sql(&mut admin, "GRANT MANAGE GRANTS ON ACCOUNT * TO r");
        drop(admin);
        fixture.engine.take();
        #[cfg(feature = "rocks-sql")]
        {
            let db = physical::open(&fixture.path);
            let keys = physical::keys_in(&db, "account_management_grants_v1");
            let key = keys.first().unwrap();
            db.put(
                physical::key("account_management_grants_v1", key.as_bytes()),
                [bits],
            )
            .unwrap();
            db.put(physical::key("format", b"version"), version.to_le_bytes())
                .unwrap();
        }
        #[cfg(not(feature = "rocks-sql"))]
        {
            let db = Database::open(fixture.path.join("mors.redb")).unwrap();
            let tx = db.begin_write().unwrap();
            let key = {
                let grants = tx.open_table(GRANTS).unwrap();
                let (key, _) = grants.iter().unwrap().next().unwrap().unwrap();
                key.value().to_owned()
            };
            tx.open_table(GRANTS)
                .unwrap()
                .insert(key.as_str(), bits)
                .unwrap();
            tx.open_table(FORMAT)
                .unwrap()
                .insert("version", version)
                .unwrap();
            tx.commit().unwrap();
            drop(db);
        }
        assert!(Engine::open(&fixture.path).is_err(), "{version} {bits}");
    }
}

#[test]
#[ignore = "requires MORS_OLD_BINARY pointing at a v24 reader"]
fn previous_reader_refuses_v25() {
    let mut fixture = Fixture::new();
    let mut admin = fixture.session();
    sql(&mut admin, "CREATE ROLE r");
    sql(
        &mut admin,
        "GRANT MANAGE GRANTS ON ACCOUNT * TO r WITH GRANT OPTION",
    );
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
