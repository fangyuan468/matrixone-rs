mod common;

use common::{Fixture, sql};
use mors_kernel::engine::{Cell, Engine, Session};
use std::sync::atomic::Ordering;

fn names(session: &mut Session, table: &str) -> Vec<String> {
    sql(session, &format!("SHOW INDEX FROM {table}"))
        .rows
        .into_iter()
        .map(|row| match &row[2] {
            Cell::Text(name) => name.clone(),
            value => panic!("unexpected index name: {value:?}"),
        })
        .collect()
}

#[test]
fn drop_index_is_transactional_rebuildable_and_tenant_scoped() {
    let mut fixture = Fixture::new();
    let engine = fixture.engine.as_ref().unwrap();
    engine.create_tenant_namespace(1).unwrap();
    let mut admin = fixture.session();
    let mut tenant = engine.session_for_tenant(1).unwrap();
    for s in [&mut admin, &mut tenant] {
        sql(s, "CREATE DATABASE d");
        sql(
            s,
            "CREATE TABLE d.t(id INT PRIMARY KEY, a INT, b INT, UNIQUE KEY ua(a), KEY k(b), KEY k2(b))",
        );
        sql(s, "INSERT INTO d.t VALUES(1,10,1),(2,20,2),(3,NULL,3)");
    }

    sql(&mut admin, "SET autocommit=0");
    sql(&mut admin, "DROP INDEX ua ON d.t");
    sql(&mut admin, "DROP INDEX k ON d.t");
    assert_eq!(names(&mut admin, "d.t"), ["k2", "PRIMARY"]);
    sql(&mut admin, "INSERT INTO d.t VALUES(4,10,4)");
    sql(&mut admin, "ROLLBACK");
    assert_eq!(names(&mut admin, "d.t"), ["ua", "k", "k2", "PRIMARY"]);
    assert_eq!(
        admin
            .execute("INSERT INTO d.t VALUES(4,10,4)", &[], false)
            .unwrap_err()
            .code,
        1062
    );
    sql(&mut admin, "SET autocommit=1");

    admin.cancel.store(true, Ordering::Release);
    assert!(admin.execute("DROP INDEX ua ON d.t", &[], false).is_err());
    admin.cancel.store(false, Ordering::Release);
    assert_eq!(names(&mut admin, "d.t"), ["ua", "k", "k2", "PRIMARY"]);
    sql(&mut admin, "DROP INDEX UA ON d.t");
    sql(&mut admin, "DROP INDEX k ON d.t");
    sql(&mut admin, "INSERT INTO d.t VALUES(4,10,4)");
    assert_eq!(names(&mut admin, "d.t"), ["k2", "PRIMARY"]);
    assert_eq!(names(&mut tenant, "d.t"), ["ua", "k", "k2", "PRIMARY"]);
    assert_eq!(
        tenant
            .execute("INSERT INTO d.t VALUES(4,10,4)", &[], false)
            .unwrap_err()
            .code,
        1062
    );
    assert!(
        admin
            .execute("CREATE UNIQUE INDEX ua ON d.t(a)", &[], false)
            .is_err()
    );
    sql(&mut admin, "DELETE FROM d.t WHERE id=4");
    sql(&mut admin, "CREATE UNIQUE INDEX ua ON d.t(a)");
    sql(&mut admin, "CREATE INDEX k ON d.t(b)");
    drop((admin, tenant));
    fixture.engine.take();
    fixture.engine = Some(Engine::open(&fixture.path).unwrap());
    let mut admin = fixture.session();
    assert_eq!(names(&mut admin, "d.t"), ["ua", "k2", "k", "PRIMARY"]);
    assert_eq!(
        admin
            .execute("INSERT INTO d.t VALUES(4,10,4)", &[], false)
            .unwrap_err()
            .code,
        1062
    );
}

#[test]
fn drop_index_checks_shape_privileges_and_missing_objects() {
    let fixture = Fixture::new();
    let engine = fixture.engine.as_ref().unwrap();
    let mut admin = fixture.session();
    for statement in [
        "CREATE DATABASE d",
        "CREATE TABLE d.t(a INT, KEY ix(a))",
        "CREATE VIEW d.v AS SELECT a FROM d.t",
        "CREATE ROLE r",
        "CREATE USER u IDENTIFIED BY 'synthetic' DEFAULT ROLE r",
        "GRANT SELECT ON TABLE d.t TO r",
    ] {
        sql(&mut admin, statement);
    }
    let identity = engine
        .internal_account_user("sys", "u", None)
        .unwrap()
        .unwrap()
        .session;
    let mut user = engine.session_for_user(identity).unwrap();
    assert_eq!(
        user.execute("DROP INDEX ix ON d.t", &[], false)
            .unwrap_err()
            .code,
        20101
    );
    sql(&mut admin, "GRANT ALL ON TABLE d.t TO r");
    assert_eq!(
        user.execute("DROP INDEX ix ON d.t", &[], true)
            .unwrap()
            .parameters,
        0
    );
    sql(&mut user, "DROP INDEX ix ON d.t");
    sql(&mut user, "DROP INDEX IF EXISTS ix ON d.t");
    assert_eq!(
        admin
            .execute("DROP INDEX ix ON d.t", &[], false)
            .unwrap_err()
            .message,
        "internal error: not found index: ix"
    );
    assert_eq!(
        admin
            .execute("DROP INDEX `PRIMARY` ON d.t", &[], false)
            .unwrap_err()
            .code,
        20101
    );
    assert_eq!(
        admin
            .execute("DROP INDEX ix ON d.v", &[], false)
            .unwrap_err()
            .code,
        20101
    );
    assert!(
        admin
            .execute("DROP INDEX IF EXISTS ix ON d.absent", &[], false)
            .is_err()
    );
    sql(&mut admin, "CREATE INDEX ix ON d.t(a)");
    sql(&mut admin, "BEGIN");
    sql(&mut admin, "DROP INDEX ix ON d.t");
    assert!(names(&mut admin, "d.t").is_empty());
    sql(&mut admin, "ROLLBACK");
    for statement in [
        "DROP INDEX ix ON d.t CASCADE",
        "DROP INDEX ix ON d.t; SELECT 1",
        "DROP INDEX ix ON d.t /*! CASCADE */",
        "DROP INDEX ix ON d.t, other",
        "DROP INDEX ix ON d.t.extra",
        "DROP INDEX ix ON 'd.t'",
        "DROP INDEX ? ON d.t",
        "DROP INDEX ix ON SELECT",
    ] {
        assert!(admin.execute(statement, &[], false).is_err(), "{statement}");
    }
    assert!(
        admin
            .execute("DROP INDEX ix ON d.t", &[Cell::Int(1)], false)
            .is_err()
    );
    assert_eq!(names(&mut admin, "d.t"), ["ix"]);
    sql(&mut admin, "GRANT CREATE TABLE ON DATABASE d TO r");
    sql(&mut user, "CREATE TABLE d.owned(a INT, KEY ix(a))");
    sql(&mut user, "DROP INDEX ix ON d.owned");
}
