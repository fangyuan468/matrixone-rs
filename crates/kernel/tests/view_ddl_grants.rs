mod common;
#[cfg(feature = "rocks-sql")]
#[path = "common/physical.rs"]
#[allow(dead_code)]
mod physical;

use common::{Fixture, sql};
use mors_kernel::engine::Engine;
#[cfg(not(feature = "rocks-sql"))]
use redb::{ReadableTable, TableDefinition};

#[cfg(not(feature = "rocks-sql"))]
const GRANTS: TableDefinition<&str, u8> = TableDefinition::new("database_view_grants_v1");
#[cfg(not(feature = "rocks-sql"))]
const FORMAT: TableDefinition<&str, u64> = TableDefinition::new("format");

#[test]
fn view_ddl_delegation_is_scoped_inherited_revocable_and_persistent() {
    let mut fixture = Fixture::new();
    let engine = fixture.engine.as_ref().unwrap();
    let mut admin = engine.session();
    for statement in [
        "CREATE DATABASE d",
        "CREATE DATABASE e",
        "CREATE ROLE base,worker,receiver,leaf",
        "GRANT base TO worker",
        "CREATE USER actor IDENTIFIED BY 'synthetic' DEFAULT ROLE worker",
        "CREATE USER recipient IDENTIFIED BY 'synthetic' DEFAULT ROLE receiver",
    ] {
        sql(&mut admin, statement);
    }
    let user = |name| {
        engine
            .internal_account_user("sys", name, None)
            .unwrap()
            .unwrap()
            .session
    };
    let mut actor = engine.session_for_user(user("actor")).unwrap();
    let mut recipient = engine.session_for_user(user("recipient")).unwrap();
    for verb in ["CREATE", "DROP", "ALTER"] {
        let grant = |scope: &str, target: &str, option: &str| {
            format!("GRANT {verb} VIEW ON DATABASE {scope} TO {target}{option}")
        };
        assert!(
            actor
                .execute(&grant("d", "receiver", ""), &[], false)
                .is_err()
        );
        sql(&mut admin, &grant("d", "base", " WITH GRANT OPTION"));
        assert!(
            actor
                .execute(&grant("e", "receiver", ""), &[], false)
                .is_err()
        );
        sql(&mut actor, &grant("d", "receiver", " WITH GRANT OPTION"));
        sql(&mut recipient, &grant("d", "leaf", ""));
        sql(
            &mut admin,
            &format!("REVOKE {verb} VIEW ON DATABASE d FROM base"),
        );
        assert!(
            actor
                .execute(&grant("d", "receiver", ""), &[], false)
                .is_err()
        );
    }
    drop((actor, recipient, admin));
    fixture.engine.take();
    fixture.engine = Some(Engine::open(&fixture.path).unwrap());
    let engine = fixture.engine.as_ref().unwrap();
    let identity = engine
        .internal_account_user("sys", "recipient", None)
        .unwrap()
        .unwrap()
        .session;
    let mut recipient = engine.session_for_user(identity).unwrap();
    for verb in ["CREATE", "DROP", "ALTER"] {
        sql(
            &mut recipient,
            &format!("GRANT {verb} VIEW ON DATABASE d TO leaf"),
        );
    }
    let mut admin = engine.session();
    sql(&mut admin, "DROP DATABASE d");
    sql(&mut admin, "CREATE DATABASE d");
    for verb in ["CREATE", "DROP", "ALTER"] {
        assert!(
            recipient
                .execute(
                    &format!("GRANT {verb} VIEW ON DATABASE d TO leaf"),
                    &[],
                    false
                )
                .is_err()
        );
    }
    drop((admin, recipient));
    fixture.engine.take();
    fixture.engine = Some(Engine::open(&fixture.path).unwrap());
}

#[test]
fn corrupt_or_misversioned_view_grants_fail_closed() {
    for corruption in [
        "option-only",
        "unknown-bit",
        "unknown-role",
        "unknown-database",
        "version",
        "version-old",
        "missing-table",
    ] {
        let mut fixture = Fixture::new();
        let mut admin = fixture.session();
        sql(&mut admin, "CREATE ROLE r");
        sql(&mut admin, "CREATE DATABASE d");
        sql(
            &mut admin,
            "GRANT CREATE VIEW ON DATABASE d TO r WITH GRANT OPTION",
        );
        drop(admin);
        fixture.engine.take();
        #[cfg(feature = "rocks-sql")]
        {
            let db = physical::open(&fixture.path);
            let table = "database_view_grants_v1";
            match corruption {
                "version" | "version-old" => db
                    .put(
                        physical::key("format", b"version"),
                        (if corruption == "version" { 32u64 } else { 1u64 }).to_le_bytes(),
                    )
                    .unwrap(),
                "missing-table" => physical::delete_table(&db, table),
                _ => {
                    let keys = physical::keys_in(&db, table);
                    let (key, value) = match corruption {
                        "option-only" => (keys.first().unwrap().as_str(), 8u8),
                        "unknown-bit" => (keys.first().unwrap().as_str(), 128),
                        "unknown-role" => ("d/000000000000ffff", 1),
                        "unknown-database" => ("absent/0000000000000001", 1),
                        _ => unreachable!(),
                    };
                    db.put(physical::key(table, key.as_bytes()), [value])
                        .unwrap();
                }
            }
        }
        #[cfg(not(feature = "rocks-sql"))]
        {
            let db = redb::Database::open(fixture.path.join("mors.redb")).unwrap();
            let tx = db.begin_write().unwrap();
            if corruption == "version" || corruption == "version-old" {
                tx.open_table(FORMAT)
                    .unwrap()
                    .insert("version", if corruption == "version" { 32 } else { 1 })
                    .unwrap();
            } else if corruption == "missing-table" {
                tx.delete_table(GRANTS).unwrap();
            } else {
                let mut grants = tx.open_table(GRANTS).unwrap();
                let key = grants
                    .iter()
                    .unwrap()
                    .next()
                    .unwrap()
                    .unwrap()
                    .0
                    .value()
                    .to_owned();
                match corruption {
                    "option-only" => {
                        grants.insert(key.as_str(), 8).unwrap();
                    }
                    "unknown-bit" => {
                        grants.insert(key.as_str(), 128).unwrap();
                    }
                    "unknown-role" => {
                        grants.insert("d/000000000000ffff", 1).unwrap();
                    }
                    "unknown-database" => {
                        grants.insert("absent/0000000000000001", 1).unwrap();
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
fn alter_table_grant_bits_require_the_new_format_and_a_grant() {
    for corruption in ["old-version", "option-only"] {
        let mut fixture = Fixture::new();
        let mut admin = fixture.session();
        sql(&mut admin, "CREATE ROLE r");
        sql(&mut admin, "SET GLOBAL password_history=2");
        sql(&mut admin, "GRANT CREATE VIEW ON DATABASE * TO r");
        if corruption == "option-only" {
            sql(&mut admin, "GRANT ALTER TABLE ON DATABASE * TO r");
        }
        drop(admin);
        fixture.engine.take();
        #[cfg(feature = "rocks-sql")]
        {
            let db = physical::open(&fixture.path);
            assert_eq!(
                db.get(physical::key("format", b"version"))
                    .unwrap()
                    .unwrap(),
                (if corruption == "old-version" {
                    39u64
                } else {
                    40u64
                })
                .to_le_bytes()
            );
            let table = "database_view_grants_v1";
            let keys = physical::keys_in(&db, table);
            db.put(
                physical::key(table, keys.first().unwrap().as_bytes()),
                [if corruption == "old-version" {
                    65u8
                } else {
                    129u8
                }],
            )
            .unwrap();
        }
        #[cfg(not(feature = "rocks-sql"))]
        {
            let db = redb::Database::open(fixture.path.join("mors.redb")).unwrap();
            let tx = db.begin_write().unwrap();
            {
                let format = tx.open_table(FORMAT).unwrap();
                assert_eq!(
                    format.get("version").unwrap().unwrap().value(),
                    if corruption == "old-version" { 39 } else { 40 }
                );
            }
            {
                let mut grants = tx.open_table(GRANTS).unwrap();
                let key = grants
                    .iter()
                    .unwrap()
                    .next()
                    .unwrap()
                    .unwrap()
                    .0
                    .value()
                    .to_owned();
                grants
                    .insert(
                        key.as_str(),
                        if corruption == "old-version" { 65 } else { 129 },
                    )
                    .unwrap();
            }
            tx.commit().unwrap();
            drop(db);
        }
        assert!(Engine::open(&fixture.path).is_err(), "{corruption}");
    }
}

#[test]
fn view_ddl_grants_are_tenant_scoped_and_removed_with_roles_and_tenants() {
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
            "CREATE DATABASE d",
            "CREATE TABLE d.t(id INT)",
            "CREATE ROLE r,receiver",
            "CREATE USER u IDENTIFIED BY 'synthetic' DEFAULT ROLE r",
        ] {
            sql(&mut admin, statement);
        }
        if account == "a" {
            sql(
                &mut admin,
                "GRANT CREATE VIEW ON DATABASE * TO r WITH GRANT OPTION",
            );
            sql(
                &mut admin,
                "GRANT ALTER TABLE ON DATABASE * TO r WITH GRANT OPTION",
            );
        }
    }
    for account in ["a", "b"] {
        let identity = engine
            .internal_account_user(account, "u", None)
            .unwrap()
            .unwrap()
            .session;
        let mut user = engine.session_for_user(identity).unwrap();
        assert_eq!(
            user.execute("GRANT CREATE VIEW ON DATABASE d TO receiver", &[], false)
                .is_ok(),
            account == "a"
        );
        assert_eq!(
            user.execute("ALTER TABLE d.t ADD COLUMN n INT", &[], false)
                .is_ok(),
            account == "a"
        );
        for statement in [
            "ALTER TABLE d.t DROP COLUMN n",
            "ALTER TABLE d.t RENAME COLUMN id TO renamed",
        ] {
            assert_eq!(
                user.execute(statement, &[], false).is_ok(),
                account == "a",
                "{statement}"
            );
        }
        assert_eq!(
            user.execute("GRANT ALTER TABLE ON DATABASE d TO receiver", &[], false)
                .is_ok(),
            account == "a"
        );
    }
    let tenant = engine
        .internal_account_admin("a", "admin")
        .unwrap()
        .unwrap()
        .tenant;
    let mut admin = engine.session_for_tenant(tenant).unwrap();
    sql(&mut admin, "DROP ROLE r");
    sql(&mut admin, "CREATE ROLE r");
    sql(
        &mut admin,
        "CREATE USER replacement IDENTIFIED BY 'synthetic' DEFAULT ROLE r",
    );
    let identity = engine
        .internal_account_user("a", "replacement", None)
        .unwrap()
        .unwrap()
        .session;
    let mut user = engine.session_for_user(identity).unwrap();
    assert!(
        user.execute("GRANT CREATE VIEW ON DATABASE d TO receiver", &[], false)
            .is_err()
    );
    assert!(
        user.execute("GRANT ALTER TABLE ON DATABASE d TO receiver", &[], false)
            .is_err()
    );
    drop((user, admin));
    sql(&mut system, "DROP ACCOUNT a");
    drop(system);
    fixture.engine.take();
    fixture.engine = Some(Engine::open(&fixture.path).unwrap());
}

#[test]
#[ignore = "requires MORS_OLD_BINARY pointing at a v32 reader"]
fn previous_reader_rejects_v33() {
    let mut fixture = Fixture::new();
    let mut admin = fixture.session();
    sql(&mut admin, "CREATE ROLE r");
    sql(&mut admin, "GRANT CREATE VIEW ON DATABASE * TO r");
    drop(admin);
    fixture.engine.take();
    let output = std::process::Command::new(std::env::var("MORS_OLD_BINARY").unwrap())
        .args(["serve", "--data"])
        .arg(&fixture.path)
        .args(["--listen", "127.0.0.1:0", "--user", "fixture"])
        .env("MORS_PASSWORD", "synthetic")
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("unsupported storage format"));
    fixture.engine = Some(Engine::open(&fixture.path).unwrap());
}
