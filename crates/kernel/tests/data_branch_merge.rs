mod common;

use common::{Fixture, sql};
use mors_kernel::engine::{Cell, Engine, Session};

fn rows(session: &mut Session, table: &str) -> Vec<Vec<Cell>> {
    sql(
        session,
        &format!("SELECT id, value FROM {table} ORDER BY id"),
    )
    .rows
}

#[test]
fn three_way_merge_survives_reopen_and_preserves_independent_writes() {
    let mut fixture = Fixture::new();
    let mut s = fixture.session();
    sql(
        &mut s,
        "CREATE TABLE parent(id INT PRIMARY KEY, value INT, UNIQUE KEY u(value))",
    );
    sql(
        &mut s,
        "INSERT INTO parent VALUES(1,10),(2,20),(3,30),(4,40)",
    );
    sql(&mut s, "DATA BRANCH CREATE TABLE child FROM parent");
    sql(&mut s, "UPDATE child SET value=11 WHERE id=1");
    sql(&mut s, "DELETE FROM child WHERE id=2");
    sql(&mut s, "INSERT INTO child VALUES(5,50)");
    sql(&mut s, "UPDATE parent SET value=33 WHERE id=3");
    sql(&mut s, "DELETE FROM parent WHERE id=4");
    sql(&mut s, "INSERT INTO parent VALUES(6,60)");
    drop(s);
    drop(fixture.engine.take());
    fixture.engine = Some(Engine::open(&fixture.path).unwrap());
    let mut s = fixture.session();
    sql(&mut s, "DATA BRANCH MERGE child INTO parent");
    assert_eq!(
        rows(&mut s, "parent"),
        vec![
            vec![Cell::Int(1), Cell::Int(11)],
            vec![Cell::Int(3), Cell::Int(33)],
            vec![Cell::Int(5), Cell::Int(50)],
            vec![Cell::Int(6), Cell::Int(60)]
        ]
    );
    assert!(
        s.execute("INSERT INTO parent VALUES(7,11)", &[], false)
            .is_err()
    );
    sql(&mut s, "INSERT INTO parent VALUES(7,20)");
    drop(s);
    drop(fixture.engine.take());
    fixture.engine = Some(Engine::open(&fixture.path).unwrap());
    let mut s = fixture.session();
    assert_eq!(rows(&mut s, "parent").len(), 5);
}

#[test]
fn conflicts_and_unique_failure_leave_target_unchanged() {
    let fixture = Fixture::new();
    let mut s = fixture.session();
    sql(
        &mut s,
        "CREATE TABLE parent(id INT PRIMARY KEY, value INT, UNIQUE KEY u(value))",
    );
    sql(&mut s, "INSERT INTO parent VALUES(1,10),(2,20)");
    sql(&mut s, "DATA BRANCH CREATE TABLE child FROM parent");
    sql(&mut s, "INSERT INTO child VALUES(0,40)");
    sql(&mut s, "UPDATE child SET value=11 WHERE id=1");
    sql(&mut s, "UPDATE parent SET value=12 WHERE id=1");
    let before = rows(&mut s, "parent");
    assert!(
        s.execute("DATA BRANCH MERGE child INTO parent", &[], false)
            .is_err()
    );
    assert_eq!(rows(&mut s, "parent"), before);
    sql(&mut s, "UPDATE parent SET value=10 WHERE id=1");
    sql(&mut s, "INSERT INTO parent VALUES(3,40)");
    let before = rows(&mut s, "parent");
    assert!(
        s.execute("DATA BRANCH MERGE child INTO parent", &[], false)
            .is_err()
    );
    assert_eq!(rows(&mut s, "parent"), before);
}

#[test]
fn reverse_merge_and_identity_checks() {
    let fixture = Fixture::new();
    let mut s = fixture.session();
    sql(&mut s, "CREATE TABLE parent(id INT PRIMARY KEY, value INT)");
    sql(&mut s, "INSERT INTO parent VALUES(1,10)");
    sql(&mut s, "DATA BRANCH CREATE TABLE child FROM parent");
    sql(&mut s, "INSERT INTO parent VALUES(2,20)");
    sql(&mut s, "INSERT INTO child VALUES(3,30)");
    sql(&mut s, "DATA BRANCH MERGE parent INTO child");
    assert_eq!(rows(&mut s, "child").len(), 3);
    sql(&mut s, "DROP TABLE parent");
    sql(&mut s, "CREATE TABLE parent(id INT PRIMARY KEY, value INT)");
    assert!(
        s.execute("DATA BRANCH MERGE child INTO parent", &[], false)
            .is_err()
    );
    assert!(rows(&mut s, "parent").is_empty());
    sql(&mut s, "BEGIN");
    assert!(
        s.execute("DATA BRANCH MERGE parent INTO child", &[], false)
            .is_err()
    );
    sql(&mut s, "ROLLBACK");
}

#[test]
fn conflict_shapes_and_unsupported_cases_fail_before_changes() {
    let fixture = Fixture::new();
    let mut s = fixture.session();
    sql(&mut s, "CREATE TABLE parent(id INT PRIMARY KEY, value INT)");
    sql(&mut s, "INSERT INTO parent VALUES(1,10),(2,20),(3,30)");
    sql(&mut s, "DATA BRANCH CREATE TABLE child FROM parent");
    sql(&mut s, "DELETE FROM child WHERE id=1");
    sql(&mut s, "UPDATE parent SET value=11 WHERE id=1");
    let before = rows(&mut s, "parent");
    assert!(
        s.execute("DATA BRANCH MERGE child INTO parent", &[], false)
            .is_err()
    );
    assert_eq!(rows(&mut s, "parent"), before);
    sql(&mut s, "UPDATE parent SET value=10 WHERE id=1");
    sql(&mut s, "UPDATE child SET value=22 WHERE id=2");
    sql(&mut s, "DELETE FROM parent WHERE id=2");
    let before = rows(&mut s, "parent");
    assert!(
        s.execute("DATA BRANCH MERGE child INTO parent", &[], false)
            .is_err()
    );
    assert_eq!(rows(&mut s, "parent"), before);
    assert!(
        s.execute(
            "DATA BRANCH MERGE child INTO parent WHEN CONFLICT ACCEPT",
            &[],
            false
        )
        .is_err()
    );
    assert!(
        s.execute("DATA BRANCH MERGE default.child INTO parent", &[], false)
            .is_err()
    );
    sql(&mut s, "ALTER TABLE child ADD COLUMN extra INT");
    assert!(
        s.execute("DATA BRANCH MERGE child INTO parent", &[], false)
            .is_err()
    );
    assert_eq!(rows(&mut s, "parent"), before);
}

#[test]
fn equal_changes_are_noops_and_text_values_are_supported() {
    let fixture = Fixture::new();
    let mut s = fixture.session();
    sql(
        &mut s,
        "CREATE TABLE parent(id INT PRIMARY KEY, value VARCHAR(20))",
    );
    sql(&mut s, "INSERT INTO parent VALUES(1,'old'),(2,'delete')");
    sql(&mut s, "DATA BRANCH CREATE TABLE child FROM parent");
    for table in ["parent", "child"] {
        sql(
            &mut s,
            &format!("UPDATE {table} SET value='same' WHERE id=1"),
        );
        sql(&mut s, &format!("DELETE FROM {table} WHERE id=2"));
        sql(&mut s, &format!("INSERT INTO {table} VALUES(3,'same')"));
    }
    sql(&mut s, "INSERT INTO child VALUES(4,'added')");
    sql(&mut s, "DATA BRANCH MERGE child INTO parent");
    assert_eq!(
        rows(&mut s, "parent"),
        vec![
            vec![Cell::Int(1), Cell::Text("same".into())],
            vec![Cell::Int(3), Cell::Text("same".into())],
            vec![Cell::Int(4), Cell::Text("added".into())]
        ]
    );
}

#[test]
fn non_admin_is_rejected() {
    let fixture = Fixture::new();
    let mut admin = fixture.session();
    sql(
        &mut admin,
        "CREATE TABLE parent(id INT PRIMARY KEY, value INT)",
    );
    sql(&mut admin, "DATA BRANCH CREATE TABLE child FROM parent");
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
        user.execute("DATA BRANCH MERGE child INTO parent", &[], false)
            .is_err()
    );
}
