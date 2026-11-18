mod common;

use common::{Fixture, sql};
use mors_kernel::engine::{Cell, Engine};

fn generated(session: &mut mors_kernel::engine::Session, table: &str) -> i64 {
    sql(session, &format!("INSERT INTO {table} VALUES()"));
    let rows = sql(
        session,
        &format!("SELECT id FROM {table} ORDER BY id DESC LIMIT 1"),
    )
    .rows;
    match rows.as_slice() {
        [row] => match row.as_slice() {
            [Cell::Int(value)] => *value,
            _ => panic!("unexpected generated key for {table}: {rows:?}"),
        },
        _ => panic!("unexpected generated keys for {table}: {rows:?}"),
    }
}

#[test]
fn session_offset_is_fixed_at_create_and_table_option_wins() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    let mut other = fixture.session();
    assert_eq!(
        sql(
            &mut session,
            "SELECT @@auto_increment_offset,@@session.auto_increment_offset,@@global.auto_increment_offset"
        )
        .rows,
        vec![vec![Cell::Int(1), Cell::Int(1), Cell::Int(1)]]
    );
    sql(&mut session, "CREATE TABLE existing(id INT AUTO_INCREMENT)");
    sql(&mut session, "SET auto_increment_offset=10");
    assert_eq!(
        sql(
            &mut session,
            "SELECT @@auto_increment_offset,@@session.auto_increment_offset,@@global.auto_increment_offset"
        )
        .rows,
        vec![vec![Cell::Int(10), Cell::Int(10), Cell::Int(1)]]
    );
    assert_eq!(
        sql(&mut other, "SELECT @@session.auto_increment_offset").rows,
        vec![vec![Cell::Int(1)]]
    );

    sql(&mut session, "CREATE TABLE ordinary(id INT AUTO_INCREMENT)");
    sql(
        &mut session,
        "CREATE TABLE explicit_start(id INT AUTO_INCREMENT) AUTO_INCREMENT=7",
    );
    sql(
        &mut session,
        "CREATE TABLE zero_option(id INT AUTO_INCREMENT) AUTO_INCREMENT=0",
    );
    sql(
        &mut session,
        "CREATE TEMPORARY TABLE temporary_start(id INT AUTO_INCREMENT)",
    );
    assert_eq!(generated(&mut session, "existing"), 1);
    assert_eq!(generated(&mut session, "ordinary"), 10);
    assert_eq!(generated(&mut session, "explicit_start"), 7);
    assert_eq!(generated(&mut session, "zero_option"), 10);
    assert_eq!(generated(&mut session, "temporary_start"), 10);

    sql(&mut session, "SET @@session.auto_increment_offset=100");
    assert_eq!(generated(&mut session, "ordinary"), 11);
    sql(&mut session, "CREATE TABLE hundred(id INT AUTO_INCREMENT)");
    sql(
        &mut session,
        "PREPARE add_hundred FROM 'INSERT INTO hundred VALUES()'",
    );
    sql(&mut session, "EXECUTE add_hundred");
    assert_eq!(
        sql(&mut session, "SELECT id,LAST_INSERT_ID() FROM hundred").rows,
        vec![vec![Cell::Int(100), Cell::UInt(100)]]
    );
}

#[test]
fn offset_assignment_validates_range_and_default() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    for statement in [
        "SET auto_increment_offset=0",
        "SET auto_increment_offset=-1",
        "SET auto_increment_offset=65536",
        "SET auto_increment_offset=1.5",
        "SET auto_increment_offset='invalid'",
    ] {
        let error = session.execute(statement, &[], false).unwrap_err();
        assert_eq!((error.code, error.state), (20101, "HY000"), "{statement}");
    }
    assert_eq!(
        sql(&mut session, "SELECT @@auto_increment_offset").rows,
        vec![vec![Cell::Int(1)]]
    );
    for statement in [
        "SET GLOBAL auto_increment_offset=10",
        "SET @@global.auto_increment_offset=10",
        "SET auto_increment_increment=2",
    ] {
        assert!(
            session.execute(statement, &[], false).is_err(),
            "{statement}"
        );
    }

    sql(&mut session, "SET LOCAL auto_increment_offset='10'");
    assert_eq!(
        sql(&mut session, "SELECT @@auto_increment_offset").rows,
        vec![vec![Cell::Int(10)]]
    );
    sql(&mut session, "SET auto_increment_offset=10.0");
    assert_eq!(
        sql(&mut session, "SELECT @@auto_increment_offset").rows,
        vec![vec![Cell::Int(10)]]
    );
    sql(&mut session, "SET SESSION auto_increment_offset=65535");
    assert_eq!(
        sql(&mut session, "SELECT @@auto_increment_offset").rows,
        vec![vec![Cell::Int(65535)]]
    );
    sql(&mut session, "SET auto_increment_offset=DEFAULT");
    assert_eq!(
        sql(&mut session, "SELECT @@auto_increment_offset").rows,
        vec![vec![Cell::Int(1)]]
    );
}

#[test]
fn create_time_offset_uses_autonomous_sequence_and_resets_with_session() {
    let mut fixture = Fixture::new();
    let mut session = fixture.session();
    sql(&mut session, "SET auto_increment_offset=10");
    sql(&mut session, "CREATE TABLE t(id INT AUTO_INCREMENT)");
    sql(&mut session, "BEGIN");
    assert_eq!(generated(&mut session, "t"), 10);
    sql(&mut session, "ROLLBACK");
    assert_eq!(generated(&mut session, "t"), 11);

    drop(session);
    fixture.engine.take();
    fixture.engine = Some(Engine::open(&fixture.path).unwrap());
    let mut session = fixture.session();
    assert_eq!(
        sql(&mut session, "SELECT @@auto_increment_offset").rows,
        vec![vec![Cell::Int(1)]]
    );
    assert_eq!(generated(&mut session, "t"), 12);
    sql(
        &mut session,
        "CREATE TABLE new_defaults(id INT AUTO_INCREMENT)",
    );
    assert_eq!(generated(&mut session, "new_defaults"), 1);
}
