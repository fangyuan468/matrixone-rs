mod common;

use common::{Fixture, sql};
use mors_kernel::engine::{Cell, Engine};

fn count(session: &mut mors_kernel::engine::Session, table: &str) -> i64 {
    match sql(session, &format!("SELECT count(*) FROM {table}")).rows[0][0] {
        Cell::Int(value) => value,
        ref value => panic!("unexpected count: {value:?}"),
    }
}

#[test]
fn branch_create_is_independent_and_survives_reopen() {
    let mut fixture = Fixture::new();
    let mut session = fixture.session();
    sql(&mut session, "CREATE DATABASE branch_test");
    sql(&mut session, "USE branch_test");
    sql(
        &mut session,
        "CREATE TABLE src(id INT PRIMARY KEY AUTO_INCREMENT, value VARCHAR(20), UNIQUE KEY u(value))",
    );
    sql(&mut session, "INSERT INTO src VALUES(1,'one'),(NULL,'two')");
    sql(&mut session, "DATA BRANCH CREATE TABLE dst FROM src");
    sql(&mut session, "INSERT INTO src VALUES(NULL,'source')");
    sql(&mut session, "INSERT INTO dst VALUES(NULL,'branch')");
    assert_eq!(count(&mut session, "src"), 3);
    assert_eq!(count(&mut session, "dst"), 3);
    assert!(
        session
            .execute("INSERT INTO dst VALUES(99,'one')", &[], false)
            .is_err()
    );
    sql(&mut session, "DATA BRANCH CREATE TABLE child FROM dst");
    sql(&mut session, "DROP TABLE src");
    sql(&mut session, "CREATE TABLE src(id INT PRIMARY KEY)");
    sql(&mut session, "DROP TABLE dst");
    sql(&mut session, "CREATE TABLE dst(id INT PRIMARY KEY)");
    drop(session);
    drop(fixture.engine.take());
    fixture.engine = Some(Engine::open(&fixture.path).unwrap());
    let mut session = fixture.session();
    sql(&mut session, "USE branch_test");
    assert_eq!(count(&mut session, "dst"), 0);
    assert_eq!(count(&mut session, "child"), 3);
    assert_eq!(count(&mut session, "src"), 0);
}

#[test]
fn branch_and_fulltext_upgrade_in_either_order() {
    for branch_first in [true, false] {
        let mut fixture = Fixture::new();
        let mut session = fixture.session();
        sql(
            &mut session,
            "CREATE TABLE src(id INT PRIMARY KEY, body TEXT)",
        );
        sql(&mut session, "INSERT INTO src VALUES(1,'red'),(2,'blue')");
        let branch = "DATA BRANCH CREATE TABLE dst FROM src";
        let fulltext = "CREATE FULLTEXT INDEX ft ON src(body)";
        let (first, second) = if branch_first {
            (branch, fulltext)
        } else {
            (fulltext, branch)
        };
        sql(&mut session, first);
        drop(session);
        drop(fixture.engine.take());
        fixture.engine = Some(Engine::open(&fixture.path).unwrap());
        let mut session = fixture.session();
        sql(&mut session, second);
        drop(session);
        drop(fixture.engine.take());
        fixture.engine = Some(Engine::open(&fixture.path).unwrap());
        let mut session = fixture.session();
        assert_eq!(count(&mut session, "dst"), 2);
        assert_eq!(
            sql(
                &mut session,
                "SELECT id FROM src WHERE MATCH(body) AGAINST('red')",
            )
            .rows,
            vec![vec![Cell::Int(1)]]
        );
    }
}

#[test]
fn branch_rejects_unsupported_shapes_before_writing() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    sql(&mut session, "CREATE TABLE src(id INT PRIMARY KEY)");
    sql(&mut session, "CREATE TABLE no_pk(id INT)");
    for statement in [
        "DATA BRANCH CREATE TABLE no_pk FROM src",
        "DATA BRANCH CREATE TABLE missing FROM no_pk",
        "DATA BRANCH CREATE TABLE missing FROM src {snapshot='x'}",
        "DATA BRANCH CREATE TABLE missing FROM default.src",
    ] {
        assert!(
            session.execute(statement, &[], false).is_err(),
            "{statement}"
        );
    }
    sql(&mut session, "BEGIN");
    sql(&mut session, "INSERT INTO src VALUES(1)");
    assert!(
        session
            .execute("DATA BRANCH CREATE TABLE missing FROM src", &[], false)
            .is_err()
    );
    sql(&mut session, "COMMIT");
    assert_eq!(count(&mut session, "src"), 1);
    assert!(
        session
            .execute("SELECT * FROM missing", &[], false)
            .is_err()
    );
    sql(&mut session, "SET autocommit=0");
    assert!(
        session
            .execute("DATA BRANCH CREATE TABLE missing FROM src", &[], false)
            .is_err()
    );
    sql(&mut session, "SET autocommit=1");
    sql(&mut session, "DATA BRANCH CREATE TABLE missing FROM src");
    assert_eq!(count(&mut session, "missing"), 1);
}

#[test]
fn branch_rejects_unauthorized_user() {
    let fixture = Fixture::new();
    let mut admin = fixture.session();
    sql(&mut admin, "CREATE TABLE src(id INT PRIMARY KEY)");
    sql(&mut admin, "CREATE ROLE branch_reader");
    sql(
        &mut admin,
        "CREATE USER branch_user IDENTIFIED BY 'synthetic' DEFAULT ROLE branch_reader",
    );
    let engine = fixture.engine.as_ref().unwrap();
    let identity = engine
        .internal_account_user("sys", "branch_user", Some("branch_reader"))
        .unwrap()
        .unwrap()
        .session;
    let mut user = engine.session_for_user(identity).unwrap();
    assert!(
        user.execute("DATA BRANCH CREATE TABLE dst FROM src", &[], false)
            .is_err()
    );
    assert!(admin.execute("SELECT * FROM dst", &[], false).is_err());
}

#[test]
fn branch_preserves_column_defaults_and_composite_constraints() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    sql(
        &mut session,
        "CREATE TABLE src(a INT NOT NULL, b INT NOT NULL DEFAULT 7, value VARCHAR(20) NOT NULL, PRIMARY KEY(a,b), UNIQUE KEY u(value))",
    );
    sql(&mut session, "INSERT INTO src VALUES(1,7,'one')");
    sql(&mut session, "DATA BRANCH CREATE TABLE dst FROM src");
    sql(&mut session, "INSERT INTO dst(a,value) VALUES(2,'two')");
    assert_eq!(count(&mut session, "dst WHERE b=7"), 2);
    assert!(
        session
            .execute("INSERT INTO dst VALUES(1,7,'other')", &[], false)
            .is_err()
    );
    assert!(
        session
            .execute("INSERT INTO dst VALUES(3,7,'one')", &[], false)
            .is_err()
    );
    assert!(
        session
            .execute("INSERT INTO dst VALUES(4,7,NULL)", &[], false)
            .is_err()
    );
    assert_eq!(count(&mut session, "src"), 1);
}

#[test]
fn branch_is_scoped_to_the_account() {
    let fixture = Fixture::new();
    let mut sys = fixture.session();
    sql(&mut sys, "CREATE TABLE src(id INT PRIMARY KEY)");
    sql(&mut sys, "INSERT INTO src VALUES(9)");
    sql(
        &mut sys,
        "CREATE ACCOUNT branch_account ADMIN_NAME admin IDENTIFIED BY 'synthetic'",
    );
    let engine = fixture.engine.as_ref().unwrap();
    let tenant = engine
        .internal_account_admin("branch_account", "admin")
        .unwrap()
        .unwrap()
        .tenant;
    let mut account = engine.session_for_tenant(tenant).unwrap();
    sql(&mut account, "CREATE TABLE src(id INT PRIMARY KEY)");
    sql(&mut account, "INSERT INTO src VALUES(1),(2)");
    sql(&mut account, "DATA BRANCH CREATE TABLE dst FROM src");
    assert_eq!(count(&mut account, "dst"), 2);
    assert_eq!(count(&mut sys, "src"), 1);
    assert!(sys.execute("SELECT * FROM dst", &[], false).is_err());
}
