mod common;
#[cfg(feature = "rocks-sql")]
#[path = "common/physical.rs"]
#[allow(dead_code)]
mod physical;

use common::{Fixture, sql};
use mors_kernel::engine::{Cell, Engine, Session};
#[cfg(not(feature = "rocks-sql"))]
use redb::{Database, ReadableDatabase, TableDefinition, TableHandle};
use std::sync::Arc;

#[cfg(not(feature = "rocks-sql"))]
const FORMAT: TableDefinition<&str, u64> = TableDefinition::new("format");
#[cfg(not(feature = "rocks-sql"))]
const SETTINGS: TableDefinition<u64, &str> = TableDefinition::new("protected_databases_v1");

fn text(reply: &mors_kernel::engine::Reply, row: usize, column: usize) -> &str {
    match &reply.rows[row][column] {
        Cell::Text(value) => value,
        other => panic!("expected text, got {other:?}"),
    }
}

fn variable(session: &mut Session, scope: &str) -> String {
    let reply = sql(session, &format!("SELECT @@{scope}.protected_databases"));
    text(&reply, 0, 0).to_owned()
}

fn show(session: &mut Session, scope: &str) -> String {
    let reply = sql(
        session,
        &format!("SHOW {scope} VARIABLES LIKE 'protected_databases'"),
    );
    assert_eq!(reply.columns.len(), 2);
    assert_eq!(reply.columns[0].name, "Variable_name");
    assert_eq!(reply.columns[1].name, "Value");
    assert_eq!(reply.rows.len(), 1);
    assert_eq!(text(&reply, 0, 0), "protected_databases");
    text(&reply, 0, 1).to_owned()
}

fn protect_like_matrixflow(session: &mut Session, database: &str, global: bool) {
    let current = show(session, if global { "GLOBAL" } else { "" });
    if current.split(',').any(|item| item.trim() == database) {
        return;
    }
    let value = if current.is_empty() {
        database.to_owned()
    } else {
        format!("{current},{database}")
    };
    sql(
        session,
        &format!("SET GLOBAL protected_databases = '{value}'"),
    );
}

#[test]
fn leading_comments_preserve_protected_database_dispatch() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    let reply = sql(
        &mut session,
        "/* cloud_nonuser */ SHOW VARIABLES LIKE 'protected_databases'",
    );
    assert_eq!(text(&reply, 0, 0), "protected_databases");
    assert_eq!(text(&reply, 0, 1), "");
    let variables = sql(
        &mut session,
        "SELECT @@global.protected_databases, @@session.protected_databases",
    );
    assert!(variables.columns.iter().all(|column| column.kind == "text"));
    sql(
        &mut session,
        "/* cloud_nonuser */ SET GLOBAL protected_databases = 'tenant_db'",
    );
    assert_eq!(show(&mut session, "GLOBAL"), "tenant_db");
    let error = session
        .execute(
            "SET /* hidden */ GLOBAL protected_databases = 'other'",
            &[],
            false,
        )
        .unwrap_err();
    assert_eq!(error.code, 1235);
    assert_eq!(show(&mut session, "GLOBAL"), "tenant_db");
    sql(
        &mut session,
        "/* cloud_nonuser */ SET GLOBAL protected_databases = 'tenant_db,upgrade_db'",
    );
    assert_eq!(show(&mut session, "GLOBAL"), "tenant_db,upgrade_db");
}

fn account_user(engine: &Arc<Engine>, account: &str, user: &str) -> Session {
    let identity = engine
        .internal_account_user(account, user, None)
        .unwrap()
        .unwrap()
        .session;
    engine.session_for_user(identity).unwrap()
}

fn assert_protected(session: &mut Session, statement: &str) {
    let error = session.execute(statement, &[], false).unwrap_err();
    assert_eq!(error.code, 20101, "{statement}: {error:?}");
    assert!(
        error.message.contains("do not have privilege"),
        "{statement}: {error:?}"
    );
}

#[test]
fn matrixflow_read_modify_write_is_scoped_durable_and_deleted_with_account() {
    let mut fixture = Fixture::new();
    let engine = fixture.engine.as_ref().unwrap().clone();
    let mut system = engine.session();
    let mut existing = engine.session();
    assert_eq!(show(&mut system, ""), "");
    assert_eq!(show(&mut system, "GLOBAL"), "");
    assert_eq!(variable(&mut system, "global"), "");
    assert_eq!(variable(&mut system, "session"), "");
    sql(&mut system, "SET GLOBAL protected_databases = ''");
    sql(
        &mut system,
        "SET GLOBAL protected_databases = 'First, Second'",
    );
    assert_eq!(show(&mut system, ""), "");
    assert_eq!(show(&mut system, "GLOBAL"), "First, Second");
    assert_eq!(show(&mut existing, "SESSION"), "");
    assert_eq!(variable(&mut existing, "global"), "First, Second");
    let mut fresh = engine.session();
    assert_eq!(show(&mut fresh, ""), "First, Second");
    assert_eq!(variable(&mut fresh, "session"), "First, Second");
    let headings = sql(
        &mut fresh,
        "SELECT @@global.protected_databases, @@session.protected_databases, @@protected_databases",
    );
    assert_eq!(headings.columns[0].name, "@@global.protected_databases");
    assert_eq!(headings.columns[1].name, "@@protected_databases");
    assert_eq!(headings.columns[2].name, "@@protected_databases");

    let prepared = fresh
        .execute(
            "SHOW GLOBAL VARIABLES LIKE 'protected_databases'",
            &[],
            true,
        )
        .unwrap();
    assert_eq!(prepared.columns.len(), 2);
    assert!(prepared.rows.is_empty());
    for (statement, params, prepare) in [
        ("SET GLOBAL protected_databases = 'bad'", &[][..], true),
        (
            "SET GLOBAL protected_databases = 'bad'",
            &[Cell::Text("bad".into())][..],
            false,
        ),
        (
            "SET GLOBAL protected_databases = 'bad' /* comment */",
            &[][..],
            false,
        ),
    ] {
        assert!(fresh.execute(statement, params, prepare).is_err());
    }
    sql(&mut fresh, "BEGIN");
    assert!(
        fresh
            .execute("SET GLOBAL protected_databases = 'bad'", &[], false)
            .is_err()
    );
    sql(&mut fresh, "ROLLBACK");
    assert_eq!(show(&mut fresh, "GLOBAL"), "First, Second");

    for account in ["a", "b"] {
        sql(
            &mut system,
            &format!("CREATE ACCOUNT {account} ADMIN_NAME admin IDENTIFIED BY 'synthetic'"),
        );
    }
    let tenant = |account: &str| {
        engine
            .internal_account_admin(account, "admin")
            .unwrap()
            .unwrap()
            .tenant
    };
    let a = tenant("a");
    let b = tenant("b");
    let mut admin = engine.session_for_tenant(a).unwrap();
    let mut other = engine.session_for_tenant(b).unwrap();
    protect_like_matrixflow(&mut admin, "tenant_db", false);
    protect_like_matrixflow(&mut admin, "tenant_db", false);
    protect_like_matrixflow(&mut admin, "upgrade_db", true);
    assert_eq!(show(&mut admin, "GLOBAL"), "tenant_db,upgrade_db");
    assert_eq!(variable(&mut admin, "global"), "tenant_db,upgrade_db");
    assert_eq!(show(&mut other, "GLOBAL"), "");
    assert_eq!(show(&mut system, "GLOBAL"), "First, Second");
    for statement in [
        "SET GLOBAL protected_databases = ''",
        "SET GLOBAL protected_databases = DEFAULT",
    ] {
        let error = admin.execute(statement, &[], false).unwrap_err();
        assert!(error.message.contains("cannot be cleared directly"));
    }
    for statement in [
        "SET SESSION protected_databases = 'other'",
        "SET protected_databases = 'other'",
    ] {
        let error = admin.execute(statement, &[], false).unwrap_err();
        assert!(error.message.contains("the system variable is global"));
    }
    sql(&mut admin, "CREATE ROLE app");
    sql(
        &mut admin,
        "CREATE USER appuser IDENTIFIED BY 'synthetic' DEFAULT ROLE app",
    );
    let mut user = account_user(&engine, "a", "appuser");
    assert_protected(&mut user, "SET GLOBAL protected_databases = 'ordinary'");
    sql(&mut other, "SET GLOBAL protected_databases = 'b_db'");

    sql(&mut system, "DROP ACCOUNT a");
    assert!(admin.execute("SELECT 1", &[], false).is_err());
    sql(
        &mut system,
        "CREATE ACCOUNT a ADMIN_NAME admin IDENTIFIED BY 'synthetic'",
    );
    let replacement = tenant("a");
    assert_ne!(replacement, a);
    assert_eq!(
        show(
            &mut engine.session_for_tenant(replacement).unwrap(),
            "GLOBAL"
        ),
        ""
    );
    drop((system, existing, fresh, admin, other, user, engine));
    fixture.engine.take();

    #[cfg(feature = "rocks-sql")]
    {
        let db = physical::open(&fixture.path);
        let v = db
            .get(physical::key("format", b"version"))
            .unwrap()
            .unwrap();
        assert_eq!(v, 76u64.to_le_bytes());
        assert!(
            db.get(physical::key("protected_databases_v1", &a.to_be_bytes()))
                .unwrap()
                .is_none()
        );
    }
    #[cfg(not(feature = "rocks-sql"))]
    {
        let db = Database::open(fixture.path.join("mors.redb")).unwrap();
        let tx = db.begin_read().unwrap();
        assert_eq!(
            tx.open_table(FORMAT)
                .unwrap()
                .get("version")
                .unwrap()
                .unwrap()
                .value(),
            76
        );
        assert!(tx.open_table(SETTINGS).unwrap().get(a).unwrap().is_none());
        drop((tx, db));
    }
    fixture.engine = Some(Engine::open(&fixture.path).unwrap());
    let engine = fixture.engine.as_ref().unwrap();
    assert_eq!(variable(&mut engine.session(), "global"), "First, Second");
    assert_eq!(
        variable(&mut engine.session_for_tenant(b).unwrap(), "session"),
        "b_db"
    );
    assert_eq!(
        variable(
            &mut engine.session_for_tenant(replacement).unwrap(),
            "global"
        ),
        ""
    );
}

#[test]
fn non_admin_writes_are_protected_but_reads_and_admin_probes_continue() {
    let fixture = Fixture::new();
    let engine = fixture.engine.as_ref().unwrap();
    let mut admin = fixture.session();
    for statement in [
        "CREATE DATABASE protected",
        "CREATE TABLE protected.t (a INT)",
        "INSERT INTO protected.t VALUES (1)",
        "CREATE DATABASE ordinary",
        "CREATE TABLE ordinary.t (a INT)",
        "CREATE ROLE app",
        "CREATE USER appuser IDENTIFIED BY 'synthetic' DEFAULT ROLE app",
        "GRANT ALL ON DATABASE protected TO app",
        "GRANT ALL ON TABLE protected.t TO app",
        "GRANT ALL ON DATABASE ordinary TO app",
        "GRANT ALL ON TABLE ordinary.t TO app",
        "GRANT DROP DATABASE ON ACCOUNT * TO app",
        "SET GLOBAL protected_databases = ' PROTECTED '",
    ] {
        sql(&mut admin, statement);
    }
    let mut user = account_user(engine, "sys", "appuser");
    assert_eq!(show(&mut user, "SESSION"), " PROTECTED ");
    assert_eq!(
        sql(&mut user, "SELECT a FROM protected.t").rows,
        vec![vec![Cell::Int(1)]]
    );
    for statement in [
        "CREATE TABLE protected.created (a INT)",
        "ALTER TABLE protected.t ADD COLUMN b INT",
        "CREATE INDEX i ON protected.t (a)",
        "DROP INDEX i ON protected.t",
        "INSERT INTO protected.t VALUES (2)",
        "UPDATE protected.t SET a = 2 WHERE a = 1",
        "UPDATE protected.t SET a = a WHERE 1 = 0",
        "DELETE FROM protected.t WHERE a = 1",
        "DELETE FROM protected.t WHERE 1 = 0",
        "CREATE VIEW protected.v AS SELECT a FROM protected.t",
        "DROP VIEW protected.v",
        "TRUNCATE TABLE protected.t",
        "DROP TABLE protected.t",
        "DROP DATABASE protected",
    ] {
        assert_protected(&mut user, statement);
    }
    assert_eq!(
        sql(&mut user, "SELECT a FROM protected.t").rows,
        vec![vec![Cell::Int(1)]]
    );

    for statement in [
        "CREATE TABLE ordinary.created (a INT)",
        "ALTER TABLE ordinary.created ADD COLUMN b INT",
        "CREATE INDEX i ON ordinary.created (a)",
        "DROP INDEX i ON ordinary.created",
        "INSERT INTO ordinary.created (a, b) VALUES (1, 2)",
        "UPDATE ordinary.created SET b = 3 WHERE a = 1",
        "DELETE FROM ordinary.created WHERE a = 1",
        "INSERT INTO ordinary.created (a, b) VALUES (2, 4)",
        "CREATE VIEW ordinary.v AS SELECT a FROM ordinary.created",
        "DROP VIEW ordinary.v",
        "TRUNCATE TABLE ordinary.created",
        "DROP TABLE ordinary.created",
        "DROP DATABASE ordinary",
    ] {
        sql(&mut user, statement);
    }
    sql(&mut admin, "CREATE DATABASE ordinary");
    sql(&mut admin, "CREATE TABLE ordinary.t2 (a INT)");
    sql(&mut admin, "GRANT ALL ON DATABASE ordinary TO app");
    sql(&mut admin, "GRANT ALL ON TABLE ordinary.t2 TO app");
    sql(
        &mut admin,
        "SET GLOBAL protected_databases = 'protected,ordinary'",
    );
    assert_eq!(show(&mut user, "SESSION"), " PROTECTED ");
    assert_eq!(variable(&mut user, "global"), "protected,ordinary");
    assert_protected(&mut user, "INSERT INTO ordinary.t2 VALUES (1)");
    sql(&mut admin, "SET GLOBAL protected_databases = 'protected'");
    sql(&mut user, "INSERT INTO ordinary.t2 VALUES (1)");

    sql(
        &mut admin,
        "CREATE TABLE protected.management_probe (a INT)",
    );
    sql(&mut admin, "DROP TABLE protected.management_probe");
    sql(&mut admin, "DROP DATABASE protected");
    assert_eq!(
        sql(&mut user, "SELECT a FROM ordinary.t2").rows,
        vec![vec![Cell::Int(1)]]
    );
}

#[test]
fn empty_assignment_does_not_create_v71_metadata() {
    let mut fixture = Fixture::new();
    let mut session = fixture.session();
    sql(&mut session, "SET GLOBAL protected_databases = ''");
    drop(session);
    fixture.engine.take();
    #[cfg(feature = "rocks-sql")]
    {
        let db = physical::open(&fixture.path);
        assert_eq!(
            db.get(physical::key("format", b"version"))
                .unwrap()
                .unwrap(),
            1u64.to_le_bytes()
        );
        assert!(db.get(b"\0protected_databases_v1").unwrap().is_none());
    }
    #[cfg(not(feature = "rocks-sql"))]
    {
        let db = Database::open(fixture.path.join("mors.redb")).unwrap();
        let tx = db.begin_read().unwrap();
        assert_eq!(
            tx.open_table(FORMAT)
                .unwrap()
                .get("version")
                .unwrap()
                .unwrap()
                .value(),
            1
        );
        assert!(
            !tx.list_tables()
                .unwrap()
                .any(|table| table.name() == SETTINGS.name())
        );
        drop((tx, db));
    }
    fixture.engine = Some(Engine::open(&fixture.path).unwrap());
    assert_eq!(variable(&mut fixture.session(), "global"), "");
}

#[test]
fn unexpected_or_orphaned_settings_are_rejected_on_reopen() {
    for orphan in [false, true] {
        let mut fixture = Fixture::new();
        let mut session = fixture.session();
        sql(&mut session, "SET GLOBAL protected_databases = 'd'");
        drop(session);
        fixture.engine.take();
        #[cfg(feature = "rocks-sql")]
        {
            let db = physical::open(&fixture.path);
            if orphan {
                db.put(
                    physical::key("protected_databases_v1", &u64::MAX.to_be_bytes()),
                    b"orphan",
                )
                .unwrap();
            } else {
                db.put(physical::key("format", b"version"), 70u64.to_le_bytes())
                    .unwrap();
            }
        }
        #[cfg(not(feature = "rocks-sql"))]
        {
            let db = Database::open(fixture.path.join("mors.redb")).unwrap();
            let tx = db.begin_write().unwrap();
            if orphan {
                tx.open_table(SETTINGS)
                    .unwrap()
                    .insert(u64::MAX, "orphan")
                    .unwrap();
            } else {
                tx.open_table(FORMAT)
                    .unwrap()
                    .insert("version", 70)
                    .unwrap();
            }
            tx.commit().unwrap();
            drop(db);
        }
        assert!(Engine::open(&fixture.path).is_err(), "orphan={orphan}");
    }
}
