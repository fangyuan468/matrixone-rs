mod common;

use common::{Fixture, sql};
use mors_kernel::engine::{Cell, Engine};
use std::sync::atomic::Ordering;

#[test]
fn truncate_rolls_back_rows_and_sequence_and_survives_restart() {
    let mut fixture = Fixture::new();
    let mut session = fixture.session();
    sql(
        &mut session,
        "CREATE TABLE t(id INT PRIMARY KEY AUTO_INCREMENT) AUTO_INCREMENT=7",
    );
    assert_eq!(sql(&mut session, "INSERT INTO t VALUES(NULL)").insert_id, 7);
    sql(&mut session, "BEGIN");
    sql(&mut session, "TRUNCATE TABLE t");
    assert_eq!(sql(&mut session, "INSERT INTO t VALUES(NULL)").insert_id, 1);
    sql(&mut session, "ROLLBACK");
    assert_eq!(
        sql(&mut session, "SELECT id FROM t").rows,
        vec![vec![Cell::Int(7)]]
    );
    assert_eq!(sql(&mut session, "INSERT INTO t VALUES(NULL)").insert_id, 8);
    sql(&mut session, "TRUNCATE t");
    assert!(sql(&mut session, "SELECT id FROM t").rows.is_empty());
    drop(session);
    fixture.engine.take();
    fixture.engine = Some(Engine::open(&fixture.path).unwrap());
    let mut session = fixture.session();
    assert_eq!(sql(&mut session, "INSERT INTO t VALUES(NULL)").insert_id, 1);
    session.cancel.store(true, Ordering::Release);
    assert_eq!(
        session.execute("TRUNCATE t", &[], false).unwrap_err().code,
        1317
    );
    session.cancel.store(false, Ordering::Release);
    assert_eq!(
        sql(&mut session, "SELECT id FROM t").rows,
        vec![vec![Cell::Int(1)]]
    );
    assert!(
        session
            .execute("TRUNCATE t RESTART IDENTITY", &[], false)
            .is_err()
    );
}

#[test]
fn truncate_checks_table_scope_and_preserves_other_grants() {
    let fixture = Fixture::new();
    let engine = fixture.engine.as_ref().unwrap();
    let mut admin = engine.session();
    for statement in [
        "CREATE ROLE worker,reader,base",
        "CREATE USER actor IDENTIFIED BY 'synthetic' DEFAULT ROLE worker",
        "CREATE USER observer IDENTIFIED BY 'synthetic' DEFAULT ROLE reader",
        "CREATE DATABASE d",
        "CREATE TABLE d.t (id INT)",
        "INSERT INTO d.t VALUES (42)",
        "GRANT SELECT ON TABLE d.t TO reader",
        "GRANT DELETE ON TABLE d.t TO worker",
    ] {
        sql(&mut admin, statement);
    }
    let actor = engine
        .internal_account_user("sys", "actor", None)
        .unwrap()
        .unwrap()
        .session;
    let reader = engine
        .internal_account_user("sys", "observer", None)
        .unwrap()
        .unwrap()
        .session;
    let mut actor = engine.session_for_user(actor).unwrap();
    let mut reader = engine.session_for_user(reader).unwrap();
    assert_eq!(
        actor.execute("TRUNCATE d.t", &[], false).unwrap_err().code,
        20101
    );
    sql(&mut admin, "GRANT ALL ON TABLE d.t TO worker");
    sql(&mut actor, "TRUNCATE d.t");
    assert!(sql(&mut reader, "SELECT id FROM d.t").rows.is_empty());
    sql(&mut admin, "INSERT INTO d.t VALUES (43)");
    assert_eq!(
        sql(&mut reader, "SELECT id FROM d.t").rows,
        vec![vec![Cell::Int(43)]]
    );
    sql(&mut admin, "REVOKE ALL ON TABLE d.t FROM worker");
    assert_eq!(
        actor.execute("TRUNCATE d.t", &[], false).unwrap_err().code,
        20101
    );
    sql(&mut admin, "GRANT ALL ON TABLE d.* TO base");
    sql(&mut admin, "GRANT base TO worker");
    sql(&mut actor, "TRUNCATE d.t");
    sql(&mut admin, "REVOKE base FROM worker");
    assert_eq!(
        actor.execute("TRUNCATE d.t", &[], false).unwrap_err().code,
        20101
    );
}
