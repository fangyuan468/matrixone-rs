mod common;

use common::{Fixture, sql};
use mors_kernel::engine::{Cell, Engine};

fn assert_exhausted(
    session: &mut mors_kernel::engine::Session,
    statement: &str,
    type_name: &str,
    value: &str,
) {
    let error = session.execute(statement, &[], false).unwrap_err();
    assert_eq!((error.code, error.state), (1690, "22001"), "{statement}");
    assert_eq!(
        error.message,
        format!("data out of range: data type {type_name}, value {value}"),
        "{statement}"
    );
}

#[test]
fn exhaustion_reports_each_integer_type_and_allocated_value() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    for (index, (declaration, maximum, type_name, overflow)) in [
        ("TINYINT", "127", "tinyint", "128"),
        ("SMALLINT", "32767", "smallint", "32768"),
        ("INT", "2147483647", "int", "2147483648"),
        (
            "BIGINT",
            "9223372036854775807",
            "bigint",
            "9223372036854775808",
        ),
        ("TINYINT UNSIGNED", "255", "tinyint unsigned", "256"),
        ("SMALLINT UNSIGNED", "65535", "smallint unsigned", "65536"),
        ("INT UNSIGNED", "4294967295", "int unsigned", "4294967296"),
    ]
    .into_iter()
    .enumerate()
    {
        let table = format!("t{index}");
        sql(
            &mut session,
            &format!("CREATE TABLE {table}(id {declaration} AUTO_INCREMENT)"),
        );
        sql(
            &mut session,
            &format!("INSERT INTO {table} VALUES({maximum})"),
        );
        assert_exhausted(
            &mut session,
            &format!("INSERT INTO {table} VALUES(NULL)"),
            type_name,
            overflow,
        );
    }
}

#[test]
fn failed_allocation_advances_autonomous_high_water_across_rollback_and_restart() {
    let mut fixture = Fixture::new();
    let mut session = fixture.session();
    sql(
        &mut session,
        "CREATE TABLE t(id SMALLINT UNSIGNED AUTO_INCREMENT PRIMARY KEY) AUTO_INCREMENT=65534",
    );
    sql(&mut session, "INSERT INTO t VALUES(NULL),(NULL)");
    sql(&mut session, "BEGIN");
    assert_exhausted(
        &mut session,
        "INSERT INTO t VALUES(NULL),(NULL)",
        "smallint unsigned",
        "65536",
    );
    sql(&mut session, "ROLLBACK");
    assert_exhausted(
        &mut session,
        "INSERT INTO t VALUES(NULL)",
        "smallint unsigned",
        "65537",
    );
    assert_eq!(
        sql(&mut session, "SELECT id FROM t ORDER BY id").rows,
        vec![vec![Cell::Int(65534)], vec![Cell::Int(65535)]]
    );
    assert_eq!(
        sql(&mut session, "SELECT LAST_INSERT_ID()").rows,
        vec![vec![Cell::UInt(65535)]]
    );

    drop(session);
    fixture.engine.take();
    fixture.engine = Some(Engine::open(&fixture.path).unwrap());
    let mut session = fixture.session();
    assert_exhausted(
        &mut session,
        "INSERT INTO t VALUES(NULL)",
        "smallint unsigned",
        "65538",
    );
}

#[test]
fn unsigned_failed_batch_preserves_the_exhausted_sentinel() {
    let mut fixture = Fixture::new();
    let mut session = fixture.session();
    sql(
        &mut session,
        "CREATE TABLE t(id BIGINT UNSIGNED AUTO_INCREMENT PRIMARY KEY)",
    );
    sql(&mut session, "INSERT INTO t VALUES(18446744073709551614)");
    for statement in [
        "INSERT INTO t VALUES(NULL),(NULL)",
        "INSERT INTO t VALUES(NULL)",
    ] {
        let error = session.execute(statement, &[], false).unwrap_err();
        assert_eq!((error.code, error.state), (1690, "22001"));
        assert_eq!(
            error.message,
            "data out of range: data type bigint unsigned, auto_incrment column constant value overflows bigint unsigned"
        );
    }
    assert_eq!(
        sql(&mut session, "SELECT id FROM t").rows,
        vec![vec![Cell::UInt(u64::MAX - 1)]]
    );

    drop(session);
    fixture.engine.take();
    fixture.engine = Some(Engine::open(&fixture.path).unwrap());
    let mut session = fixture.session();
    let error = session
        .execute("INSERT INTO t VALUES(NULL)", &[], false)
        .unwrap_err();
    assert_eq!(error.code, 1690);
    assert_eq!(
        sql(&mut session, "SELECT id FROM t").rows,
        vec![vec![Cell::UInt(u64::MAX - 1)]]
    );
}

#[test]
fn temporary_sequences_consume_values_when_assignment_fails() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    sql(
        &mut session,
        "CREATE TEMPORARY TABLE t(id TINYINT AUTO_INCREMENT) AUTO_INCREMENT=127",
    );
    sql(&mut session, "INSERT INTO t VALUES(NULL)");
    assert_exhausted(&mut session, "INSERT INTO t VALUES(NULL)", "tinyint", "128");
    assert_exhausted(&mut session, "INSERT INTO t VALUES(NULL)", "tinyint", "129");
    assert_eq!(
        sql(&mut session, "SELECT id FROM t").rows,
        vec![vec![Cell::Int(127)]]
    );
}
