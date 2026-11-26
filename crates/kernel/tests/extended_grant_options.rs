mod common;
#[path = "common/physical.rs"]
#[allow(dead_code)]
mod physical;

use common::{Fixture, sql};
use mors_kernel::engine::{Cell, Engine, Session};
#[cfg(not(feature = "rocks-sql"))]
use redb::{Database, ReadableTable, TableDefinition};
use std::sync::Arc;

#[cfg(not(feature = "rocks-sql"))]
const FORMAT: TableDefinition<&str, u64> = TableDefinition::new("format");
#[cfg(not(feature = "rocks-sql"))]
const DATABASE_GRANTS: TableDefinition<&str, u8> =
    TableDefinition::new("database_create_table_grants_v1");
#[cfg(not(feature = "rocks-sql"))]
const EXTENDED_GRANTS: TableDefinition<&str, u8> = TableDefinition::new("table_extended_grants_v1");
#[cfg(not(feature = "rocks-sql"))]
const TABLE_OPTIONS: TableDefinition<&str, u8> =
    TableDefinition::new("table_data_grant_options_v1");

fn text(value: &str) -> Cell {
    Cell::Text(value.to_owned())
}

fn user(engine: &Arc<Engine>, account: &str, name: &str) -> Session {
    let identity = engine
        .internal_account_user(account, name, None)
        .unwrap()
        .unwrap();
    engine.session_for_user(identity.session).unwrap()
}

fn reopen(fixture: &mut Fixture) {
    fixture.engine.take();
    fixture.engine = Some(Engine::open(&fixture.path).unwrap());
}

fn format_version(fixture: &mut Fixture) -> u64 {
    fixture.engine.take();
    physical::format_version(&fixture.path)
}

#[test]
fn matrixflow_table_grants_delegate_inherit_and_authorize_index_ddl() {
    let mut fixture = Fixture::new();
    let engine = fixture.engine.as_ref().unwrap();
    let mut admin = engine.session();
    for statement in [
        "CREATE ROLE moi_role_7,base,inherited_only,recipient,third",
        "CREATE USER app IDENTIFIED BY 'synthetic' DEFAULT ROLE moi_role_7",
        "CREATE USER inherited_user IDENTIFIED BY 'synthetic' DEFAULT ROLE inherited_only",
        "CREATE USER actor IDENTIFIED BY 'synthetic' DEFAULT ROLE base",
        "CREATE USER receiver IDENTIFIED BY 'synthetic' DEFAULT ROLE recipient",
        "CREATE DATABASE d",
        "CREATE TABLE d.t(a INT)",
        "CREATE TABLE d.inherited(a INT)",
        "GRANT SELECT, INSERT, UPDATE, DELETE, TRUNCATE, REFERENCE, INDEX ON TABLE *.* TO moi_role_7",
        "GRANT base TO inherited_only",
        "GRANT INDEX ON TABLE d.inherited TO base",
        "GRANT REFERENCE,INDEX ON TABLE d.t TO base WITH GRANT OPTION",
    ] {
        sql(&mut admin, statement);
    }
    let mut app = user(engine, "sys", "app");
    let mut inherited = user(engine, "sys", "inherited_user");
    let mut actor = user(engine, "sys", "actor");
    let mut receiver = user(engine, "sys", "receiver");

    sql(&mut app, "CREATE INDEX direct_ix ON d.t(a)");
    sql(&mut app, "DROP INDEX direct_ix ON d.t");
    sql(
        &mut inherited,
        "CREATE INDEX inherited_ix ON d.inherited(a)",
    );
    sql(&mut inherited, "DROP INDEX inherited_ix ON d.inherited");
    sql(
        &mut actor,
        "GRANT REFERENCE,INDEX ON TABLE d.t TO recipient",
    );
    sql(&mut receiver, "CREATE INDEX delegated_ix ON d.t(a)");
    sql(&mut receiver, "DROP INDEX delegated_ix ON d.t");

    let object_id = sql(
        &mut admin,
        "SELECT rel_logical_id FROM mo_catalog.mo_tables WHERE reldatabase='d' AND relname='t'",
    )
    .rows[0][0]
        .clone();
    let delegated = "SELECT r.role_name,rp.privilege_id,rp.obj_id,rp.privilege_level,rp.with_grant_option FROM mo_catalog.mo_role_privs rp JOIN mo_catalog.mo_role r ON rp.role_id=r.role_id JOIN mo_catalog.mo_tables t ON rp.obj_id=t.rel_logical_id WHERE r.role_name IN ('base','recipient') AND t.reldatabase='d' AND t.relname='t' AND rp.privilege_id IN (35,36) ORDER BY r.role_name,rp.privilege_id";
    assert_eq!(
        sql(&mut admin, delegated).rows,
        vec![
            vec![
                text("base"),
                Cell::Int(35),
                object_id.clone(),
                text("d.t"),
                Cell::Int(1)
            ],
            vec![
                text("base"),
                Cell::Int(36),
                object_id.clone(),
                text("d.t"),
                Cell::Int(1)
            ],
            vec![
                text("recipient"),
                Cell::Int(35),
                object_id.clone(),
                text("d.t"),
                Cell::Int(0)
            ],
            vec![
                text("recipient"),
                Cell::Int(36),
                object_id,
                text("d.t"),
                Cell::Int(0)
            ],
        ]
    );
    assert_eq!(
        sql(&mut admin, "SELECT privilege_id,obj_id,privilege_level,with_grant_option FROM mo_catalog.mo_role_privs WHERE role_name='moi_role_7' AND privilege_id IN (35,36) ORDER BY privilege_id").rows,
        vec![
            vec![Cell::Int(35), Cell::UInt(0), text("*.*"), Cell::Int(0)],
            vec![Cell::Int(36), Cell::UInt(0), text("*.*"), Cell::Int(0)],
        ]
    );

    sql(&mut admin, "GRANT REFERENCE,INDEX ON TABLE d.t TO base");
    assert!(
        actor
            .execute("GRANT INDEX ON TABLE d.t TO third", &[], false)
            .is_err()
    );
    sql(&mut receiver, "CREATE INDEX retained_ix ON d.t(a)");
    sql(&mut receiver, "DROP INDEX retained_ix ON d.t");
    sql(&mut admin, "REVOKE REFERENCE,INDEX ON TABLE d.t FROM base");
    sql(&mut receiver, "CREATE INDEX after_revoke_ix ON d.t(a)");
    sql(&mut receiver, "DROP INDEX after_revoke_ix ON d.t");
    sql(&mut admin, "REVOKE INDEX ON TABLE d.inherited FROM base");
    assert_eq!(
        inherited
            .execute("CREATE INDEX denied_ix ON d.inherited(a)", &[], false)
            .unwrap_err()
            .code,
        20101
    );
    sql(&mut app, "CREATE INDEX still_direct_ix ON d.t(a)");
    sql(&mut app, "DROP INDEX still_direct_ix ON d.t");

    drop((admin, app, inherited, actor, receiver));
    assert_eq!(format_version(&mut fixture), 73);
    reopen(&mut fixture);
    let engine = fixture.engine.as_ref().unwrap();
    let mut admin = engine.session();
    let mut receiver = user(engine, "sys", "receiver");
    sql(&mut receiver, "CREATE INDEX restarted_ix ON d.t(a)");
    sql(&mut receiver, "DROP INDEX restarted_ix ON d.t");
    sql(&mut admin, "DROP TABLE d.t");
    assert_eq!(sql(&mut admin, delegated).rows.len(), 0);
    sql(&mut admin, "DROP ROLE recipient");
    assert_eq!(
        sql(
            &mut admin,
            "SELECT privilege_id FROM mo_catalog.mo_role_privs WHERE role_name='recipient'"
        )
        .rows
        .len(),
        0
    );
}

#[test]
fn matrixflow_database_grant_list_is_atomic_persistent_and_reversible() {
    let mut fixture = Fixture::new();
    let engine = fixture.engine.as_ref().unwrap();
    let mut admin = engine.session();
    sql(&mut admin, "CREATE ROLE moi_role_1,atomic");
    let grant = "GRANT CREATE TABLE, SHOW TABLES, CREATE VIEW, ALTER TABLE, DROP TABLE, ALTER VIEW, DROP VIEW ON DATABASE *.* TO `moi_role_1`";
    sql(&mut admin, grant);
    let facts = "SELECT privilege_id,with_grant_option FROM mo_catalog.mo_role_privs WHERE role_name='moi_role_1' AND privilege_id IN (18,20,21,23,24,26,27) ORDER BY privilege_id";
    assert_eq!(
        sql(&mut admin, facts).rows,
        [18, 20, 21, 23, 24, 26, 27]
            .into_iter()
            .map(|id| vec![Cell::Int(id), Cell::Int(0)])
            .collect::<Vec<_>>()
    );
    assert!(
        admin
            .execute(
                "GRANT CREATE TABLE, SELECT ON DATABASE *.* TO atomic",
                &[],
                false,
            )
            .is_err()
    );
    assert!(
        sql(
            &mut admin,
            "SELECT privilege_id FROM mo_catalog.mo_role_privs WHERE role_name='atomic'"
        )
        .rows
        .is_empty()
    );
    drop(admin);
    reopen(&mut fixture);
    let mut admin = fixture.engine.as_ref().unwrap().session();
    assert_eq!(sql(&mut admin, facts).rows.len(), 7);
    sql(
        &mut admin,
        "REVOKE CREATE TABLE, SHOW TABLES, CREATE VIEW, ALTER TABLE, DROP TABLE, ALTER VIEW, DROP VIEW ON DATABASE *.* FROM `moi_role_1`",
    );
    assert!(sql(&mut admin, facts).rows.is_empty());
}

#[test]
fn show_tables_option_delegates_real_visibility_without_upgrading_plain_grants() {
    let mut fixture = Fixture::new();
    let engine = fixture.engine.as_ref().unwrap();
    let mut admin = engine.session();
    for statement in [
        "CREATE ROLE base,recipient,third,fourth",
        "CREATE USER actor IDENTIFIED BY 'synthetic' DEFAULT ROLE base",
        "CREATE USER receiver IDENTIFIED BY 'synthetic' DEFAULT ROLE recipient",
        "CREATE USER observer IDENTIFIED BY 'synthetic' DEFAULT ROLE third",
        "CREATE DATABASE d",
        "CREATE TABLE d.t(a INT)",
        "CREATE DATABASE e",
        "CREATE TABLE e.plain(a INT)",
        "GRANT CONNECT ON ACCOUNT * TO base,recipient,third,fourth",
        "GRANT SHOW TABLES ON DATABASE e TO base",
    ] {
        sql(&mut admin, statement);
    }
    drop(admin);
    assert!(format_version(&mut fixture) < 73);
    reopen(&mut fixture);
    let engine = fixture.engine.as_ref().unwrap();
    let mut admin = engine.session();
    sql(
        &mut admin,
        "GRANT SHOW TABLES ON DATABASE d TO base WITH GRANT OPTION",
    );
    let mut actor = user(engine, "sys", "actor");
    let mut receiver = user(engine, "sys", "receiver");
    let mut observer = user(engine, "sys", "observer");
    sql(
        &mut actor,
        "GRANT SHOW TABLES ON DATABASE d TO recipient WITH GRANT OPTION",
    );
    sql(&mut receiver, "GRANT SHOW TABLES ON DATABASE d TO third");
    for session in [&mut receiver, &mut observer] {
        sql(session, "USE d");
        assert_eq!(sql(session, "SHOW TABLES").rows, vec![vec![text("t")]]);
    }
    let catalog = "SELECT r.role_name,rp.privilege_id,rp.with_grant_option FROM mo_catalog.mo_role_privs rp JOIN mo_catalog.mo_role r ON rp.role_id=r.role_id JOIN mo_catalog.mo_database d ON rp.obj_id=d.dat_id WHERE d.datname='d' AND rp.privilege_id=18 AND r.role_name IN ('base','recipient','third') ORDER BY r.role_name";
    assert_eq!(
        sql(&mut admin, catalog).rows,
        vec![
            vec![text("base"), Cell::Int(18), Cell::Int(1)],
            vec![text("recipient"), Cell::Int(18), Cell::Int(1)],
            vec![text("third"), Cell::Int(18), Cell::Int(0)],
        ]
    );

    sql(&mut admin, "GRANT SHOW TABLES ON DATABASE d TO base");
    assert!(
        actor
            .execute("GRANT SHOW TABLES ON DATABASE d TO fourth", &[], false)
            .is_err()
    );
    sql(&mut admin, "REVOKE SHOW TABLES ON DATABASE d FROM base");
    assert!(actor.execute("SHOW TABLES", &[], false).is_err());
    assert_eq!(
        sql(&mut receiver, "SHOW TABLES").rows,
        vec![vec![text("t")]]
    );
    assert_eq!(
        sql(&mut observer, "SHOW TABLES").rows,
        vec![vec![text("t")]]
    );
    sql(
        &mut admin,
        "REVOKE SHOW TABLES ON DATABASE d FROM recipient",
    );
    assert!(receiver.execute("SHOW TABLES", &[], false).is_err());
    assert_eq!(
        sql(&mut observer, "SHOW TABLES").rows,
        vec![vec![text("t")]]
    );

    drop((admin, actor, receiver, observer));
    assert_eq!(format_version(&mut fixture), 73);
    reopen(&mut fixture);
    let engine = fixture.engine.as_ref().unwrap();
    let mut admin = engine.session();
    let mut observer = user(engine, "sys", "observer");
    sql(&mut observer, "USE d");
    assert_eq!(
        sql(&mut observer, "SHOW TABLES").rows,
        vec![vec![text("t")]]
    );
    sql(&mut admin, "DROP DATABASE d");
    assert_eq!(sql(&mut admin, catalog).rows.len(), 0);
    sql(&mut admin, "DROP ROLE third");
    drop((admin, observer));
    reopen(&mut fixture);
}

#[test]
fn extended_options_are_tenant_scoped_and_survive_account_cleanup() {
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
            "CREATE ROLE r",
            "CREATE USER u IDENTIFIED BY 'synthetic' DEFAULT ROLE r",
            "CREATE DATABASE d",
            "CREATE TABLE d.t(a INT)",
        ] {
            sql(&mut admin, statement);
        }
        if account == "a" {
            sql(
                &mut admin,
                "GRANT REFERENCE,INDEX ON TABLE d.t TO r WITH GRANT OPTION",
            );
            sql(
                &mut admin,
                "GRANT SHOW TABLES ON DATABASE d TO r WITH GRANT OPTION",
            );
        }
    }
    let mut a = user(engine, "a", "u");
    let mut b = user(engine, "b", "u");
    sql(&mut a, "CREATE INDEX tenant_ix ON d.t(a)");
    sql(&mut a, "DROP INDEX tenant_ix ON d.t");
    assert_eq!(
        b.execute("CREATE INDEX denied_ix ON d.t(a)", &[], false)
            .unwrap_err()
            .code,
        20101
    );
    let facts = "SELECT privilege_id,with_grant_option FROM mo_catalog.mo_role_privs WHERE role_name='r' AND privilege_id IN (18,35,36) ORDER BY privilege_id";
    let tenant_a = engine
        .internal_account_admin("a", "admin")
        .unwrap()
        .unwrap()
        .tenant;
    let tenant_b = engine
        .internal_account_admin("b", "admin")
        .unwrap()
        .unwrap()
        .tenant;
    let mut admin_a = engine.session_for_tenant(tenant_a).unwrap();
    let mut admin_b = engine.session_for_tenant(tenant_b).unwrap();
    assert_eq!(
        sql(&mut admin_a, facts).rows,
        vec![
            vec![Cell::Int(18), Cell::Int(1)],
            vec![Cell::Int(35), Cell::Int(1)],
            vec![Cell::Int(36), Cell::Int(1)],
        ]
    );
    assert_eq!(sql(&mut admin_b, facts).rows.len(), 0);
    sql(&mut system, "DROP ACCOUNT a");
    drop((system, a, b, admin_a, admin_b));
    reopen(&mut fixture);
    let engine = fixture.engine.as_ref().unwrap();
    assert!(
        engine
            .internal_account_user("a", "u", None)
            .unwrap()
            .is_none()
    );
    let tenant_b = engine
        .internal_account_admin("b", "admin")
        .unwrap()
        .unwrap()
        .tenant;
    let mut admin_b = engine.session_for_tenant(tenant_b).unwrap();
    assert_eq!(sql(&mut admin_b, facts).rows.len(), 0);
}

#[test]
fn v73_rejects_legacy_new_bits_unknown_bits_and_orphan_options() {
    for corruption in [
        "reference-in-v72",
        "show-option-in-v72",
        "unknown-extended-bit",
        "orphan-reference-option",
        "show-option-without-grant",
        "show-option-on-account",
    ] {
        let mut fixture = Fixture::new();
        let mut admin = fixture.session();
        for statement in [
            "CREATE ROLE r",
            "CREATE DATABASE d",
            "CREATE TABLE d.t(a INT)",
            "GRANT REFERENCE ON TABLE d.t TO r WITH GRANT OPTION",
            "GRANT SHOW TABLES ON DATABASE d TO r WITH GRANT OPTION",
        ] {
            sql(&mut admin, statement);
        }
        drop(admin);
        fixture.engine.take();
        #[cfg(feature = "rocks-sql")]
        {
            let db = physical::open(&fixture.path);
            let options = "table_data_grant_options_v1";
            let database = "database_create_table_grants_v1";
            let extended = "table_extended_grants_v1";
            let table_key = physical::keys_in(&db, options).into_iter().next().unwrap();
            let database_key = physical::keys_in(&db, database).into_iter().next().unwrap();
            let key = physical::key(extended, table_key.as_bytes());
            match corruption {
                "reference-in-v72" | "show-option-in-v72" => {
                    db.put(physical::key("format", b"version"), 72u64.to_le_bytes())
                        .unwrap();
                }
                "unknown-extended-bit" => {
                    let old = db.get(&key).unwrap().unwrap();
                    assert_eq!(old.len(), 1);
                    db.put(key, [old[0] | 8]).unwrap();
                }
                "orphan-reference-option" => {
                    assert!(db.get(&key).unwrap().is_some());
                    db.delete(key).unwrap();
                }
                "show-option-without-grant" => {
                    db.put(physical::key(database, database_key.as_bytes()), [128])
                        .unwrap();
                }
                "show-option-on-account" => {
                    let role = database_key.rsplit_once('/').unwrap().1;
                    db.put(
                        physical::key(database, format!("@/{role}").as_bytes()),
                        [132],
                    )
                    .unwrap();
                }
                _ => unreachable!(),
            }
        }
        #[cfg(not(feature = "rocks-sql"))]
        {
            let db = Database::open(fixture.path.join("mors.redb")).unwrap();
            let tx = db.begin_write().unwrap();
            let table_key = {
                let options = tx.open_table(TABLE_OPTIONS).unwrap();
                let (key, _) = options.iter().unwrap().next().unwrap().unwrap();
                key.value().to_owned()
            };
            let database_key = {
                let grants = tx.open_table(DATABASE_GRANTS).unwrap();
                let (key, _) = grants.iter().unwrap().next().unwrap().unwrap();
                key.value().to_owned()
            };
            match corruption {
                "reference-in-v72" | "show-option-in-v72" => {
                    tx.open_table(FORMAT)
                        .unwrap()
                        .insert("version", 72)
                        .unwrap();
                }
                "unknown-extended-bit" => {
                    let mut grants = tx.open_table(EXTENDED_GRANTS).unwrap();
                    let old = grants.get(table_key.as_str()).unwrap().unwrap().value();
                    grants.insert(table_key.as_str(), old | 8).unwrap();
                }
                "orphan-reference-option" => {
                    tx.open_table(EXTENDED_GRANTS)
                        .unwrap()
                        .remove(table_key.as_str())
                        .unwrap();
                }
                "show-option-without-grant" => {
                    tx.open_table(DATABASE_GRANTS)
                        .unwrap()
                        .insert(database_key.as_str(), 128)
                        .unwrap();
                }
                "show-option-on-account" => {
                    let role = database_key.rsplit_once('/').unwrap().1;
                    tx.open_table(DATABASE_GRANTS)
                        .unwrap()
                        .insert(format!("@/{role}").as_str(), 132)
                        .unwrap();
                }
                _ => unreachable!(),
            }
            tx.commit().unwrap();
            drop(db);
        }
        assert!(Engine::open(&fixture.path).is_err(), "{corruption}");
    }
}

#[test]
#[ignore = "requires MORS_OLD_BINARY pointing at a v72 reader"]
fn previous_reader_refuses_v73() {
    let mut fixture = Fixture::new();
    let mut admin = fixture.session();
    for statement in [
        "CREATE ROLE r",
        "CREATE DATABASE d",
        "CREATE TABLE d.t(a INT)",
        "GRANT INDEX ON TABLE d.t TO r",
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
