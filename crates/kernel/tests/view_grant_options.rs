mod common;

use common::{Fixture, sql};
use mors_kernel::engine::{Engine, Session};
use redb::{Database, ReadableTable, TableDefinition};
use std::sync::Arc;

const GRANTS: TableDefinition<&str, u8> = TableDefinition::new("view_select_grants_v1");
const FORMAT: TableDefinition<&str, u64> = TableDefinition::new("format");

fn user(engine: &Arc<Engine>, name: &str) -> Session {
    let identity = engine
        .internal_account_user("sys", name, None)
        .unwrap()
        .unwrap();
    engine.session_for_user(identity.session).unwrap()
}

#[test]
fn view_delegation_is_scoped_inherited_and_removed_on_drop() {
    let mut fixture = Fixture::new();
    let engine = fixture.engine.as_ref().unwrap();
    let mut admin = engine.session();
    for statement in [
        "CREATE DATABASE d",
        "CREATE TABLE d.t (id INT)",
        "INSERT INTO d.t VALUES (7)",
        "CREATE VIEW d.v AS SELECT id FROM d.t",
        "CREATE VIEW d.w AS SELECT id FROM d.t",
        "CREATE ROLE base,worker,recipient,leaf",
        "CREATE USER actor IDENTIFIED BY 'synthetic' DEFAULT ROLE worker",
        "CREATE USER receiver IDENTIFIED BY 'synthetic' DEFAULT ROLE recipient",
        "GRANT base TO worker",
        "GRANT SELECT ON TABLE d.* TO base WITH GRANT OPTION",
    ] {
        sql(&mut admin, statement);
    }
    let mut actor = user(engine, "actor");
    let mut receiver = user(engine, "receiver");
    assert!(actor.execute("SELECT id FROM d.v", &[], false).is_err());
    assert!(
        actor
            .execute("GRANT SELECT ON VIEW d.v TO recipient", &[], false)
            .is_err()
    );
    sql(
        &mut admin,
        "GRANT SELECT ON VIEW d.v TO base WITH GRANT OPTION",
    );
    sql(
        &mut actor,
        "GRANT SELECT ON TABLE d.v TO recipient WITH GRANT OPTION",
    );
    sql(&mut receiver, "SELECT id FROM d.v");
    sql(&mut receiver, "GRANT SELECT ON VIEW d.v TO leaf");
    assert!(
        actor
            .execute("GRANT SELECT ON VIEW d.w TO recipient", &[], false)
            .is_err()
    );
    assert!(
        actor
            .execute("GRANT SELECT ON VIEW d.* TO recipient", &[], false)
            .is_err()
    );
    sql(&mut admin, "REVOKE SELECT ON VIEW d.v FROM base");
    assert!(
        actor
            .execute("GRANT SELECT ON VIEW d.v TO leaf", &[], false)
            .is_err()
    );
    sql(&mut receiver, "SELECT id FROM d.v");
    sql(
        &mut admin,
        "GRANT SELECT ON VIEW d.* TO base WITH GRANT OPTION",
    );
    sql(&mut actor, "GRANT SELECT ON VIEW d.w TO leaf");
    assert!(
        actor
            .execute("GRANT SELECT ON VIEW *.* TO leaf", &[], false)
            .is_err()
    );
    sql(&mut admin, "GRANT SELECT ON VIEW d.* TO base");
    assert!(
        actor
            .execute("GRANT SELECT ON VIEW d.w TO leaf", &[], false)
            .is_err()
    );
    sql(
        &mut admin,
        "GRANT SELECT ON VIEW d.* TO base WITH GRANT OPTION",
    );
    drop((actor, receiver, admin));
    fixture.engine.take();
    fixture.engine = Some(Engine::open(&fixture.path).unwrap());
    let engine = fixture.engine.as_ref().unwrap();
    let mut admin = engine.session();
    let mut actor = user(engine, "actor");
    let mut receiver = user(engine, "receiver");
    sql(&mut actor, "GRANT SELECT ON VIEW d.w TO leaf");
    sql(&mut receiver, "GRANT SELECT ON VIEW d.v TO leaf");
    sql(&mut admin, "GRANT base TO actor");
    sql(&mut admin, "REVOKE base FROM worker");
    assert!(
        actor
            .execute("GRANT SELECT ON VIEW d.w TO leaf", &[], false)
            .is_err()
    );
    sql(&mut actor, "SET SECONDARY ROLE ALL");
    sql(&mut actor, "GRANT SELECT ON VIEW d.w TO leaf");
    sql(&mut actor, "SET SECONDARY ROLE NONE");
    sql(&mut admin, "REVOKE SELECT ON VIEW d.* FROM base");
    sql(&mut admin, "DROP VIEW d.v");
    sql(&mut admin, "CREATE VIEW d.v AS SELECT id FROM d.t");
    assert!(receiver.execute("SELECT id FROM d.v", &[], false).is_err());
    assert!(
        receiver
            .execute("GRANT SELECT ON VIEW d.v TO leaf", &[], false)
            .is_err()
    );
    sql(&mut admin, "DROP DATABASE d");
    sql(&mut admin, "DROP ROLE base");
    drop((actor, receiver, admin));
    fixture.engine.take();
    fixture.engine = Some(Engine::open(&fixture.path).unwrap());
}

#[test]
fn view_delegation_is_isolated_by_tenant() {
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
            "CREATE ROLE base,recipient",
            "CREATE USER actor IDENTIFIED BY 'synthetic' DEFAULT ROLE base",
            "CREATE DATABASE d",
            "CREATE TABLE d.t (id INT)",
            "CREATE VIEW d.v AS SELECT id FROM d.t",
        ] {
            sql(&mut admin, statement);
        }
        if account == "a" {
            sql(
                &mut admin,
                "GRANT SELECT ON VIEW d.v TO base WITH GRANT OPTION",
            );
        }
    }
    for account in ["a", "b"] {
        let identity = engine
            .internal_account_user(account, "actor", None)
            .unwrap()
            .unwrap();
        let mut actor = engine.session_for_user(identity.session).unwrap();
        assert_eq!(
            actor
                .execute("GRANT SELECT ON VIEW d.v TO recipient", &[], false)
                .is_ok(),
            account == "a"
        );
    }
    sql(&mut system, "DROP ACCOUNT a");
    drop(system);
    fixture.engine.take();
    fixture.engine = Some(Engine::open(&fixture.path).unwrap());
}

#[test]
fn view_creator_without_explicit_grant_cannot_delegate() {
    let fixture = Fixture::new();
    let engine = fixture.engine.as_ref().unwrap();
    let mut admin = engine.session();
    for statement in [
        "CREATE DATABASE d",
        "CREATE TABLE d.t (id INT)",
        "CREATE ROLE creator,recipient",
        "CREATE USER actor IDENTIFIED BY 'synthetic' DEFAULT ROLE creator",
        "GRANT CREATE VIEW ON DATABASE d TO creator",
        "GRANT SELECT ON TABLE d.t TO creator WITH GRANT OPTION",
    ] {
        sql(&mut admin, statement);
    }
    let mut actor = user(engine, "actor");
    sql(&mut actor, "CREATE VIEW d.v AS SELECT id FROM d.t");
    assert!(
        actor
            .execute("GRANT SELECT ON VIEW d.v TO recipient", &[], false)
            .is_err()
    );
}

#[test]
fn invalid_or_misversioned_view_option_fails_closed() {
    for corruption in ["option-only", "unknown-bit", "old-version", "orphan-role"] {
        let mut fixture = Fixture::new();
        let mut admin = fixture.session();
        for statement in [
            "CREATE ROLE r",
            "CREATE DATABASE d",
            "CREATE TABLE d.t (id INT)",
            "CREATE VIEW d.v AS SELECT id FROM d.t",
            "GRANT SELECT ON VIEW d.v TO r WITH GRANT OPTION",
        ] {
            sql(&mut admin, statement);
        }
        drop(admin);
        fixture.engine.take();
        let db = Database::open(fixture.path.join("mors.redb")).unwrap();
        let tx = db.begin_write().unwrap();
        let key = {
            let grants = tx.open_table(GRANTS).unwrap();
            let (key, _) = grants.iter().unwrap().next().unwrap().unwrap();
            key.value().to_owned()
        };
        match corruption {
            "option-only" => {
                tx.open_table(GRANTS)
                    .unwrap()
                    .insert(key.as_str(), 4)
                    .unwrap();
            }
            "unknown-bit" => {
                tx.open_table(GRANTS)
                    .unwrap()
                    .insert(key.as_str(), 8)
                    .unwrap();
            }
            "old-version" => {
                tx.open_table(FORMAT)
                    .unwrap()
                    .insert("version", 43)
                    .unwrap();
            }
            "orphan-role" => {
                tx.open_table(GRANTS)
                    .unwrap()
                    .insert("d.v/000000000000fabc", 5)
                    .unwrap();
            }
            _ => unreachable!(),
        }
        tx.commit().unwrap();
        drop(db);
        assert!(Engine::open(&fixture.path).is_err(), "{corruption}");
    }
}
