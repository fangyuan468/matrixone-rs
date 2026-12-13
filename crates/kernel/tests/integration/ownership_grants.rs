use crate::common::{Fixture, sql};
use mors_kernel::engine::Engine;

#[test]
fn public_ownership_is_tenant_scoped_and_dropped_with_database() {
    let mut fixture = Fixture::new();
    let mut system = fixture.session();
    for account in ["a", "b"] {
        sql(
            &mut system,
            &format!("CREATE ACCOUNT {account} ADMIN_NAME admin IDENTIFIED BY 'synthetic'"),
        );
        let engine = fixture.engine.as_ref().unwrap();
        let tenant = engine
            .internal_account_admin(account, "admin")
            .unwrap()
            .unwrap()
            .tenant;
        let mut admin = engine.session_for_tenant(tenant).unwrap();
        for statement in [
            "CREATE DATABASE d",
            "CREATE TABLE d.t (id INT)",
            "CREATE USER u IDENTIFIED BY 'synthetic'",
        ] {
            sql(&mut admin, statement);
        }
        if account == "a" {
            sql(&mut admin, "GRANT OWNERSHIP ON TABLE d.* TO public");
        }
    }
    drop(system);
    fixture.engine.take();
    fixture.engine = Some(Engine::open(&fixture.path).unwrap());
    let engine = fixture.engine.as_ref().unwrap();
    for account in ["a", "b"] {
        let identity = engine
            .internal_account_user(account, "u", None)
            .unwrap()
            .unwrap()
            .session;
        let mut user = engine.session_for_user(identity).unwrap();
        assert_eq!(
            user.execute("SELECT * FROM d.t", &[], false).is_ok(),
            account == "a"
        );
    }
    let tenant = engine
        .internal_account_admin("a", "admin")
        .unwrap()
        .unwrap()
        .tenant;
    let mut admin = engine.session_for_tenant(tenant).unwrap();
    sql(&mut admin, "DROP DATABASE d");
    sql(&mut admin, "CREATE DATABASE d");
    sql(&mut admin, "CREATE TABLE d.t (id INT)");
    let identity = engine
        .internal_account_user("a", "u", None)
        .unwrap()
        .unwrap()
        .session;
    let mut user = engine.session_for_user(identity).unwrap();
    assert!(user.execute("SELECT * FROM d.t", &[], false).is_err());
    drop((admin, user));
    fixture.engine.take();
    fixture.engine = Some(Engine::open(&fixture.path).unwrap());
}

#[test]
fn corrupted_or_misversioned_ownership_grants_fail_closed() {
    for corruption in [
        "version",
        "unknown-bit",
        "no-grant",
        "missing-role",
        "missing-tenant",
        "missing-database",
    ] {
        let mut fixture = Fixture::new();
        let mut admin = fixture.session();
        sql(&mut admin, "CREATE ROLE r");
        sql(&mut admin, "CREATE DATABASE d");
        sql(
            &mut admin,
            "GRANT OWNERSHIP ON TABLE d.* TO r WITH GRANT OPTION",
        );
        drop(admin);
        fixture.engine.take();
        {
            let db = crate::common::physical::open(&fixture.path);
            if corruption == "version" {
                db.put(
                    crate::common::physical::key("format", b"version"),
                    29u64.to_le_bytes(),
                )
                .unwrap();
            } else {
                let keys = crate::common::physical::keys_in(&db, "object_owners_v1");
                let (key, value) = match corruption {
                    "unknown-bit" => (keys.first().unwrap().as_str(), 17u8),
                    "no-grant" => (keys.first().unwrap().as_str(), 4),
                    "missing-role" => ("@d:*/000000000000ffff", 1),
                    "missing-tenant" => ("\u{1}000000000000ffff/@d:*/ffffffffffffffff", 1),
                    "missing-database" => ("@t:missing.*/ffffffffffffffff", 1),
                    _ => unreachable!(),
                };
                db.put(
                    crate::common::physical::key("object_owners_v1", key.as_bytes()),
                    [value],
                )
                .unwrap();
            }
        }
        assert!(Engine::open(&fixture.path).is_err(), "{corruption}");
    }
}
