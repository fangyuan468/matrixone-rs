use crate::common::{Fixture, sql};
use mors_kernel::engine::{Engine, Session};
use std::sync::Arc;

fn user(engine: &Arc<Engine>, tenant: &str, name: &str) -> Session {
    let identity = engine
        .internal_account_user(tenant, name, None)
        .unwrap()
        .unwrap();
    engine.session_for_user(identity.session).unwrap()
}

fn rejected(session: &mut Session, statement: &str) {
    assert!(
        session.execute(statement, &[], false).is_err(),
        "{statement}"
    );
}

#[test]
fn create_view_rechecks_ddl_grant_and_reads_recheck_source_grant() {
    let fixture = Fixture::new();
    let engine = fixture.engine.as_ref().unwrap();
    let mut admin = engine.session();
    for statement in [
        "CREATE DATABASE d",
        "CREATE TABLE d.t (id INT)",
        "INSERT INTO d.t VALUES (11)",
        "CREATE ROLE maker, reader",
        "CREATE USER actor IDENTIFIED BY 'synthetic' DEFAULT ROLE maker",
        "CREATE USER viewer IDENTIFIED BY 'synthetic' DEFAULT ROLE reader",
        "GRANT CREATE VIEW ON DATABASE d TO maker",
    ] {
        sql(&mut admin, statement);
    }
    let mut maker = user(engine, "sys", "actor");
    let ddl = "CREATE VIEW d.v AS SELECT id FROM d.t";
    maker.execute(ddl, &[], true).unwrap();
    sql(&mut admin, "REVOKE CREATE VIEW ON DATABASE d FROM maker");
    for prepare in [false, true] {
        let error = maker.execute(ddl, &[], prepare).unwrap_err();
        assert_eq!((error.code, error.state), (20101, "HY000"));
    }
    sql(&mut admin, "GRANT CREATE VIEW ON DATABASE d TO maker");
    maker.execute(ddl, &[], true).unwrap();
    sql(&mut maker, ddl);
    sql(&mut admin, "GRANT SELECT ON VIEW d.v TO reader");
    let mut reader = user(engine, "sys", "viewer");
    let read = "SELECT id FROM d.v";
    for prepare in [true, false] {
        let error = reader.execute(read, &[], prepare).unwrap_err();
        assert_eq!((error.code, error.state), (20101, "HY000"));
    }
    sql(&mut admin, "GRANT SELECT ON TABLE d.t TO maker");
    reader.execute(read, &[], true).unwrap();
    assert_eq!(
        sql(&mut reader, read).rows,
        sql(&mut admin, "SELECT id FROM d.t").rows
    );
    sql(&mut admin, "REVOKE SELECT ON TABLE d.t FROM maker");
    assert_eq!(reader.execute(read, &[], false).unwrap_err().code, 20101);
}

#[test]
fn view_owner_scope_delegation_and_lifecycle() {
    let mut fixture = Fixture::new();
    let engine = fixture.engine.as_ref().unwrap();
    let mut admin = engine.session();
    for statement in [
        "CREATE DATABASE d",
        "CREATE DATABASE e",
        "CREATE TABLE d.t (id INT)",
        "INSERT INTO d.t VALUES (7)",
        "CREATE VIEW d.v AS SELECT id FROM d.t",
        "CREATE VIEW d.w AS SELECT id FROM d.t",
        "CREATE VIEW e.v AS SELECT id FROM d.t",
        "CREATE ROLE base,worker,recipient,leaf",
        "CREATE USER actor IDENTIFIED BY 'synthetic' DEFAULT ROLE worker",
        "CREATE USER receiver IDENTIFIED BY 'synthetic' DEFAULT ROLE recipient",
        "GRANT base TO worker",
    ] {
        sql(&mut admin, statement);
    }
    let mut actor = user(engine, "sys", "actor");
    let mut receiver = user(engine, "sys", "receiver");
    rejected(&mut actor, "SELECT id FROM d.v");
    sql(&mut admin, "GRANT OWNERSHIP ON VIEW d.v TO base");
    sql(&mut actor, "SELECT id FROM d.v");
    rejected(&mut actor, "SELECT id FROM d.w");
    sql(&mut actor, "GRANT SELECT ON VIEW d.v TO recipient");
    sql(&mut receiver, "SELECT id FROM d.v");
    rejected(&mut actor, "GRANT OWNERSHIP ON VIEW d.v TO leaf");
    sql(
        &mut admin,
        "GRANT OWNERSHIP ON VIEW d.v TO base WITH GRANT OPTION",
    );
    sql(&mut actor, "GRANT OWNERSHIP ON VIEW d.v TO leaf");
    rejected(&mut actor, "GRANT OWNERSHIP ON VIEW d.* TO leaf");
    sql(&mut admin, "REVOKE OWNERSHIP ON VIEW d.v FROM base");
    rejected(&mut actor, "SELECT id FROM d.v");
    sql(&mut receiver, "SELECT id FROM d.v");
    sql(
        &mut admin,
        "GRANT OWNERSHIP ON VIEW d.* TO base WITH GRANT OPTION",
    );
    sql(&mut actor, "SELECT id FROM d.w");
    rejected(&mut actor, "SELECT id FROM e.v");
    rejected(&mut actor, "SELECT id FROM d.t");
    sql(&mut actor, "GRANT OWNERSHIP ON VIEW d.w TO leaf");
    rejected(&mut actor, "GRANT OWNERSHIP ON VIEW *.* TO leaf");
    sql(&mut admin, "GRANT base TO actor");
    sql(&mut admin, "REVOKE base FROM worker");
    rejected(&mut actor, "SELECT id FROM d.w");
    sql(&mut actor, "SET SECONDARY ROLE ALL");
    sql(&mut actor, "SELECT id FROM d.w");
    sql(&mut actor, "SET SECONDARY ROLE NONE");
    sql(&mut actor, "SET ROLE worker");
    sql(&mut admin, "REVOKE OWNERSHIP ON VIEW d.* FROM base");
    sql(&mut admin, "GRANT OWNERSHIP ON VIEW *.* TO worker");
    sql(&mut actor, "SELECT id FROM d.v");
    sql(&mut actor, "SELECT id FROM e.v");
    sql(&mut admin, "REVOKE OWNERSHIP ON VIEW *.* FROM worker");
    rejected(&mut actor, "SELECT id FROM e.v");
    sql(&mut admin, "GRANT OWNERSHIP ON VIEW d.v TO worker");
    sql(&mut admin, "DROP VIEW d.v");
    sql(&mut admin, "CREATE VIEW d.v AS SELECT id FROM d.t");
    rejected(&mut actor, "SELECT id FROM d.v");
    rejected(&mut receiver, "SELECT id FROM d.v");
    sql(&mut admin, "GRANT OWNERSHIP ON VIEW d.* TO worker");
    sql(&mut admin, "DROP DATABASE d");
    sql(&mut admin, "CREATE DATABASE d");
    sql(&mut admin, "CREATE TABLE d.t (id INT)");
    sql(&mut admin, "CREATE VIEW d.v AS SELECT id FROM d.t");
    rejected(&mut actor, "SELECT id FROM d.v");
    sql(&mut admin, "GRANT OWNERSHIP ON VIEW d.v TO worker");
    drop((actor, receiver, admin));
    fixture.engine.take();
    fixture.engine = Some(Engine::open(&fixture.path).unwrap());
    let engine = fixture.engine.as_ref().unwrap();
    let mut actor = user(engine, "sys", "actor");
    sql(&mut actor, "SELECT id FROM d.v");
    let mut admin = engine.session();
    sql(&mut admin, "DROP ROLE worker");
    drop((admin, actor));
    fixture.engine.take();
    fixture.engine = Some(Engine::open(&fixture.path).unwrap());
}

#[test]
fn creator_and_table_alias_do_not_implicitly_authorize_view_reads() {
    let fixture = Fixture::new();
    let engine = fixture.engine.as_ref().unwrap();
    let mut admin = engine.session();
    for statement in [
        "CREATE DATABASE d",
        "CREATE TABLE d.t (id INT)",
        "CREATE ROLE creator,recipient",
        "CREATE USER actor IDENTIFIED BY 'synthetic' DEFAULT ROLE creator",
        "GRANT CREATE VIEW ON DATABASE d TO creator",
        "GRANT SELECT ON TABLE d.t TO creator",
    ] {
        sql(&mut admin, statement);
    }
    let mut actor = user(engine, "sys", "actor");
    sql(&mut actor, "CREATE VIEW d.v AS SELECT id FROM d.t");
    rejected(&mut actor, "SELECT id FROM d.v");
    rejected(&mut actor, "GRANT SELECT ON VIEW d.v TO recipient");
    sql(&mut admin, "GRANT OWNERSHIP ON VIEW d.v TO creator");
    sql(&mut actor, "SELECT id FROM d.v");
    sql(&mut actor, "GRANT SELECT ON VIEW d.v TO recipient");
    rejected(&mut actor, "GRANT SELECT ON TABLE d.v TO recipient");
    sql(
        &mut admin,
        "GRANT OWNERSHIP ON VIEW d.v TO creator WITH GRANT OPTION",
    );
    sql(&mut actor, "GRANT OWNERSHIP ON VIEW d.v TO recipient");
    rejected(&mut actor, "GRANT OWNERSHIP ON TABLE d.v TO recipient");
    sql(&mut admin, "REVOKE OWNERSHIP ON VIEW d.v FROM creator");
    rejected(&mut actor, "SELECT id FROM d.v");
    sql(&mut admin, "GRANT OWNERSHIP ON TABLE d.v TO creator");
    rejected(&mut actor, "SELECT id FROM d.v");
    sql(&mut actor, "GRANT SELECT ON VIEW d.v TO recipient");
    sql(&mut actor, "GRANT SELECT ON TABLE d.v TO recipient");
    rejected(&mut actor, "GRANT OWNERSHIP ON VIEW d.v TO recipient");
    sql(
        &mut admin,
        "GRANT OWNERSHIP ON TABLE d.v TO creator WITH GRANT OPTION",
    );
    sql(&mut actor, "GRANT OWNERSHIP ON VIEW d.v TO recipient");
    sql(&mut actor, "GRANT OWNERSHIP ON TABLE d.v TO recipient");
    sql(&mut admin, "REVOKE OWNERSHIP ON TABLE d.v FROM creator");
    rejected(&mut actor, "GRANT SELECT ON VIEW d.v TO recipient");
}

#[test]
fn table_ownership_or_all_covers_base_table_not_view_location() {
    let fixture = Fixture::new();
    let engine = fixture.engine.as_ref().unwrap();
    let mut admin = engine.session();
    for statement in [
        "CREATE DATABASE d",
        "CREATE DATABASE e",
        "CREATE TABLE d.t (id INT)",
        "CREATE TABLE e.t (id INT)",
        "INSERT INTO d.t VALUES (7)",
        "INSERT INTO e.t VALUES (8)",
        "CREATE VIEW d.same AS SELECT id FROM d.t",
        "CREATE VIEW d.other AS SELECT id FROM e.t",
        "CREATE VIEW e.cross AS SELECT id FROM d.t",
        "CREATE VIEW e.nested AS SELECT id FROM e.cross",
        "SET view_security_type = 'INVOKER'",
        "CREATE VIEW e.invoker AS SELECT id FROM d.t",
        "CREATE ROLE own,allrole,selectrole,leaf",
        "CREATE USER ou IDENTIFIED BY 'synthetic' DEFAULT ROLE own",
        "CREATE USER au IDENTIFIED BY 'synthetic' DEFAULT ROLE allrole",
        "CREATE USER su IDENTIFIED BY 'synthetic' DEFAULT ROLE selectrole",
        "GRANT OWNERSHIP ON TABLE d.t TO own",
        "GRANT ALL ON TABLE d.* TO allrole",
        "GRANT SELECT ON TABLE d.* TO selectrole",
    ] {
        sql(&mut admin, statement);
    }
    for (name, permitted) in [("ou", true), ("au", true), ("su", false)] {
        let mut session = user(engine, "sys", name);
        for view in ["d.same", "e.cross", "e.nested", "e.invoker"] {
            let statement = format!("SELECT id FROM {view}");
            assert_eq!(
                session.execute(&statement, &[], false).is_ok(),
                permitted,
                "{name}: {view}"
            );
        }
        rejected(&mut session, "SELECT id FROM d.other");
        rejected(&mut session, "GRANT SELECT ON VIEW e.cross TO leaf");
    }
    sql(&mut admin, "REVOKE OWNERSHIP ON TABLE d.t FROM own");
    let mut owner = user(engine, "sys", "ou");
    rejected(&mut owner, "SELECT id FROM e.cross");
}

#[test]
fn view_ownership_is_tenant_scoped_and_rejects_invalid_targets() {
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
        for statement in [
            "CREATE ROLE r",
            "CREATE USER actor IDENTIFIED BY 'synthetic' DEFAULT ROLE r",
            "CREATE DATABASE d",
            "CREATE TABLE d.t (id INT)",
            "CREATE VIEW d.v AS SELECT id FROM d.t",
        ] {
            sql(&mut admin, statement);
        }
        if account == "a" {
            sql(&mut admin, "GRANT OWNERSHIP ON VIEW d.v TO r");
        }
        rejected(&mut admin, "GRANT OWNERSHIP ON VIEW d.t TO r");
        rejected(&mut admin, "GRANT OWNERSHIP ON VIEW d.missing TO r");
        rejected(&mut admin, "GRANT OWNERSHIP ON VIEW d.v TO missing");
        sql(
            &mut admin,
            "REVOKE IF EXISTS OWNERSHIP ON VIEW d.v FROM missing",
        );
    }
    for account in ["a", "b"] {
        let mut actor = user(engine, account, "actor");
        assert_eq!(
            actor.execute("SELECT id FROM d.v", &[], false).is_ok(),
            account == "a"
        );
    }
    sql(&mut system, "DROP ACCOUNT a");
}

#[test]
fn corrupted_or_misversioned_view_ownership_fails_closed() {
    for corruption in ["old-version", "orphan-role", "unknown-bit", "table-target"] {
        let mut fixture = Fixture::new();
        let mut admin = fixture.session();
        for statement in [
            "CREATE ROLE r",
            "CREATE DATABASE d",
            "CREATE TABLE d.t (id INT)",
            "CREATE VIEW d.v AS SELECT id FROM d.t",
            "GRANT OWNERSHIP ON VIEW d.v TO r",
        ] {
            sql(&mut admin, statement);
        }
        drop(admin);
        fixture.engine.take();
        if corruption == "old-version" {
            crate::common::physical::downgrade_v67_metadata(&fixture.path, 44);
        } else {
            let db = crate::common::physical::open(&fixture.path);
            let table = "object_owners_v1";
            let keys = crate::common::physical::keys_in(&db, table);
            let key = keys.iter().find(|key| key.starts_with("@v:d.v/")).unwrap();
            match corruption {
                "orphan-role" => db
                    .put(
                        crate::common::physical::key(table, b"@v:d.v/000000000000fabc"),
                        [1u8],
                    )
                    .unwrap(),
                "unknown-bit" => db
                    .put(crate::common::physical::key(table, key.as_bytes()), [8u8])
                    .unwrap(),
                "table-target" => {
                    let role = key.rsplit('/').next().unwrap();
                    db.put(
                        crate::common::physical::key(table, format!("@v:d.t/{role}").as_bytes()),
                        [1u8],
                    )
                    .unwrap();
                }
                _ => unreachable!(),
            }
        }
        assert!(Engine::open(&fixture.path).is_err(), "{corruption}");
    }
}
