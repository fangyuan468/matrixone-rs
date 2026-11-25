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
const OPTIONS: TableDefinition<&str, u8> = TableDefinition::new("account_management_options_v1");
#[cfg(not(feature = "rocks-sql"))]
const FORMAT: TableDefinition<&str, u64> = TableDefinition::new("format");

#[test]
fn grant_options_follow_role_edges_and_repeated_grants() {
    let mut fixture = Fixture::new();
    let engine = fixture.engine.as_ref().unwrap();
    let mut admin = engine.session();
    for statement in [
        "CREATE ROLE worker,base,recipient,leaf,secondary",
        "CREATE USER actor IDENTIFIED BY 'synthetic' DEFAULT ROLE worker",
        "CREATE USER receiver IDENTIFIED BY 'synthetic' DEFAULT ROLE recipient",
        "GRANT secondary TO actor",
        "GRANT CREATE USER ON ACCOUNT * TO base WITH GRANT OPTION",
        "GRANT base TO worker",
    ] {
        sql(&mut admin, statement);
    }
    let actor_id = engine
        .internal_account_user("sys", "actor", None)
        .unwrap()
        .unwrap()
        .session;
    let receiver_id = engine
        .internal_account_user("sys", "receiver", None)
        .unwrap()
        .unwrap()
        .session;
    let mut actor = engine.session_for_user(actor_id).unwrap();
    let mut receiver = engine.session_for_user(receiver_id).unwrap();
    let delegate = "GRANT CREATE USER ON ACCOUNT * TO recipient";
    assert!(actor.execute(delegate, &[], false).is_err());
    sql(
        &mut actor,
        "CREATE USER inherited_user IDENTIFIED BY 'synthetic'",
    );
    sql(&mut admin, "GRANT base TO worker WITH GRANT OPTION");
    sql(
        &mut actor,
        "GRANT CREATE USER ON ACCOUNT * TO recipient WITH GRANT OPTION",
    );
    sql(&mut receiver, "GRANT CREATE USER ON ACCOUNT * TO leaf");
    sql(&mut admin, "REVOKE CREATE USER ON ACCOUNT * FROM base");
    assert!(actor.execute(delegate, &[], false).is_err());
    sql(
        &mut receiver,
        "CREATE USER independent_user IDENTIFIED BY 'synthetic'",
    );
    sql(
        &mut admin,
        "GRANT CREATE USER,DROP USER ON ACCOUNT * TO worker WITH GRANT OPTION",
    );
    sql(
        &mut actor,
        "GRANT CREATE USER,DROP USER ON ACCOUNT * TO recipient",
    );
    sql(&mut admin, "GRANT CREATE USER ON ACCOUNT * TO worker");
    assert!(actor.execute(delegate, &[], false).is_err());
    sql(&mut actor, "GRANT DROP USER ON ACCOUNT * TO leaf");
    assert!(
        actor
            .execute(
                "GRANT CREATE USER,DROP USER ON ACCOUNT * TO leaf",
                &[],
                false
            )
            .is_err()
    );
    sql(
        &mut admin,
        "GRANT ALTER USER ON ACCOUNT * TO secondary WITH GRANT OPTION",
    );
    let secondary_grant = "GRANT ALTER USER ON ACCOUNT * TO leaf";
    assert!(actor.execute(secondary_grant, &[], false).is_err());
    sql(&mut actor, "SET SECONDARY ROLE ALL");
    sql(&mut actor, secondary_grant);
    sql(&mut actor, "SET SECONDARY ROLE NONE");
    assert!(actor.execute(secondary_grant, &[], false).is_err());
    drop((admin, actor, receiver));
    fixture.engine.take();
    fixture.engine = Some(Engine::open(&fixture.path).unwrap());
    let engine = fixture.engine.as_ref().unwrap();
    let actor_id = engine
        .internal_account_user("sys", "actor", None)
        .unwrap()
        .unwrap()
        .session;
    let mut actor = engine.session_for_user(actor_id).unwrap();
    assert!(actor.execute(delegate, &[], false).is_err());
    sql(&mut actor, "GRANT DROP USER ON ACCOUNT * TO leaf");
    let mut admin = engine.session();
    sql(&mut admin, "DROP ROLE worker");
    assert!(
        actor
            .execute("GRANT DROP USER ON ACCOUNT * TO leaf", &[], false)
            .is_err()
    );
    sql(&mut admin, "CREATE ROLE worker");
    sql(&mut admin, "GRANT worker TO actor");
    let actor_id = engine
        .internal_account_user("sys", "actor", Some("worker"))
        .unwrap()
        .unwrap()
        .session;
    let mut actor = engine.session_for_user(actor_id).unwrap();
    assert!(
        actor
            .execute("GRANT DROP USER ON ACCOUNT * TO leaf", &[], false)
            .is_err()
    );
}

#[test]
fn upgrade_from_v28_preserves_existing_grants_and_isolates_tenants() {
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
            "CREATE ROLE worker,recipient",
            "CREATE USER actor IDENTIFIED BY 'synthetic' DEFAULT ROLE worker",
            "CREATE DATABASE d",
            "CREATE TABLE d.t (id INT)",
            "GRANT ALL ON TABLE d.t TO worker",
        ] {
            sql(&mut admin, statement);
        }
        if account == "a" {
            sql(
                &mut admin,
                "GRANT CREATE USER ON ACCOUNT * TO worker WITH GRANT OPTION",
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
        sql(&mut actor, "SELECT * FROM d.t");
        assert_eq!(
            actor
                .execute("GRANT CREATE USER ON ACCOUNT * TO recipient", &[], false)
                .is_ok(),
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
    sql(&mut actor, "SELECT * FROM d.t");
    assert!(
        actor
            .execute("GRANT CREATE USER ON ACCOUNT * TO recipient", &[], false)
            .is_err()
    );
}

#[test]
fn corrupt_or_misversioned_option_records_fail_closed() {
    for corruption in [
        "missing-table",
        "early-version",
        "unknown-bit",
        "zero",
        "no-grant",
        "orphan",
        "wrong-tenant",
    ] {
        let mut fixture = Fixture::new();
        let mut admin = fixture.session();
        sql(&mut admin, "CREATE ROLE r");
        sql(
            &mut admin,
            "GRANT CREATE USER ON ACCOUNT * TO r WITH GRANT OPTION",
        );
        drop(admin);
        fixture.engine.take();
        #[cfg(feature = "rocks-sql")]
        {
            let db = physical::open(&fixture.path);
            let table = "account_management_options_v1";
            if corruption == "missing-table" {
                for key in physical::keys_in(&db, table) {
                    db.delete(physical::key(table, key.as_bytes())).unwrap();
                }
                db.delete(b"\0account_management_options_v1").unwrap();
            } else if corruption == "early-version" {
                db.put(physical::key("format", b"version"), 28u64.to_le_bytes())
                    .unwrap();
            } else {
                let key = physical::keys_in(&db, table).into_iter().next().unwrap();
                let (key, bits) = match corruption {
                    "unknown-bit" => (key.as_str(), 64),
                    "zero" => (key.as_str(), 0),
                    "no-grant" => (key.as_str(), 2),
                    "orphan" => ("000000000000fabc", 1),
                    "wrong-tenant" => ("\x010000000000000001/0000000000000001", 1),
                    _ => unreachable!(),
                };
                db.put(physical::key(table, key.as_bytes()), [bits])
                    .unwrap();
            }
        }
        #[cfg(not(feature = "rocks-sql"))]
        {
            let db = Database::open(fixture.path.join("mors.redb")).unwrap();
            let tx = db.begin_write().unwrap();
            if corruption == "missing-table" {
                tx.delete_table(OPTIONS).unwrap();
            } else if corruption == "early-version" {
                tx.open_table(FORMAT)
                    .unwrap()
                    .insert("version", 28)
                    .unwrap();
            } else {
                let key = {
                    let options = tx.open_table(OPTIONS).unwrap();
                    let (key, _) = options.iter().unwrap().next().unwrap().unwrap();
                    key.value().to_owned()
                };
                let mut options = tx.open_table(OPTIONS).unwrap();
                match corruption {
                    "unknown-bit" => {
                        options.insert(key.as_str(), 64).unwrap();
                    }
                    "zero" => {
                        options.insert(key.as_str(), 0).unwrap();
                    }
                    "no-grant" => {
                        options.insert(key.as_str(), 2).unwrap();
                    }
                    "orphan" => {
                        options.insert("000000000000fabc", 1).unwrap();
                    }
                    "wrong-tenant" => {
                        options
                            .insert("\x010000000000000001/0000000000000001", 1)
                            .unwrap();
                    }
                    _ => unreachable!(),
                }
            }
            tx.commit().unwrap();
            drop(db);
        }
        assert!(Engine::open(&fixture.path).is_err(), "{corruption}");
    }
}

#[test]
#[ignore = "requires MORS_OLD_BINARY pointing at a v28 reader"]
fn previous_reader_refuses_v29() {
    let mut fixture = Fixture::new();
    let mut admin = fixture.session();
    sql(&mut admin, "CREATE ROLE r");
    sql(
        &mut admin,
        "GRANT CREATE USER ON ACCOUNT * TO r WITH GRANT OPTION",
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
