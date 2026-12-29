use crate::common::{Fixture, sql};
use mors_kernel::engine::Cell;

#[test]
fn numeric_casts_use_explicit_conversion_rules() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    let reply = sql(
        &mut session,
        "SELECT CAST('  +12 ' AS SIGNED),CAST('0xff' AS UNSIGNED),CAST(127 AS TINYINT),CAST(4294967295 AS INT UNSIGNED),CAST(2.5 AS SIGNED),CAST(-2.5 AS SIGNED),CAST(16777217 AS FLOAT),CAST('bad' AS DOUBLE),CAST(NULL AS BIGINT)",
    );
    assert_eq!(
        reply.rows,
        vec![vec![
            Cell::Int(12),
            Cell::UInt(255),
            Cell::Int(127),
            Cell::Int(4294967295),
            Cell::Int(3),
            Cell::Int(-3),
            Cell::Float(16777216.0),
            Cell::Float(0.0),
            Cell::Null
        ]]
    );
    assert_eq!(
        reply
            .columns
            .iter()
            .map(|c| c.kind.as_str())
            .collect::<Vec<_>>(),
        vec![
            "int", "uint64", "int8", "uint32", "int", "int", "float32", "float", "int"
        ]
    );
    assert_eq!(reply.columns[0].name, "cast(  +12  as signed)");
    let aliases = sql(
        &mut session,
        "SELECT CAST('10 ' AS SIGNED INTEGER), CAST('10 ' AS UNSIGNED INT)",
    );
    assert_eq!(aliases.rows, vec![vec![Cell::Int(10), Cell::UInt(10)]]);
    assert_eq!(aliases.columns[0].name, "cast(10  as integer)");
    assert_eq!(aliases.columns[1].name, "cast(10  as int unsigned)");
    assert_eq!(
        sql(
            &mut session,
            "SELECT CAST(CAST('11' AS UNSIGNED INT) AS SIGNED INTEGER)"
        )
        .rows,
        vec![vec![Cell::Int(11)]]
    );
    assert_eq!(
        sql(&mut session, "SELECT 'CAST(1 AS SIGNED INTEGER)'").rows,
        vec![vec![Cell::Text("CAST(1 AS SIGNED INTEGER)".into())]]
    );
    for statement in [
        "SELECT CAST(1 AS `signed`)",
        "SELECT CAST(1 AS SIGNED INTEGER extra)",
        "SELECT CAST('NaN' AS FLOAT)",
    ] {
        assert!(
            session.execute(statement, &[], false).is_err(),
            "{statement}"
        );
    }
    for statement in [
        "SELECT CAST('0x1p2' AS FLOAT)",
        "SELECT CAST('-0X1.8p+2' AS DOUBLE)",
        "SELECT CAST('1_2.0' AS DOUBLE)",
        "SELECT CAST('1e1_0' AS FLOAT)",
    ] {
        let error = session.execute(statement, &[], false).unwrap_err();
        assert_eq!(error.code, 1235, "{statement}");
        assert_eq!(
            error.message, "hexadecimal or separated floating CAST text is not implemented",
            "{statement}"
        );
    }
    for (statement, code, message) in [
        (
            "SELECT CAST('1x' AS SIGNED)",
            20203,
            "invalid argument cast to int, bad value 1x",
        ),
        (
            "SELECT CAST('-1' AS UNSIGNED)",
            20203,
            "invalid argument cast to uint64, bad value -1",
        ),
        (
            "SELECT CAST('+12' AS UNSIGNED)",
            20203,
            "invalid argument cast to uint64, bad value +12",
        ),
        (
            "SELECT CAST('0x+ff' AS UNSIGNED)",
            20203,
            "invalid argument cast to uint64, bad value 0x+ff",
        ),
        (
            "SELECT CAST(-1 AS UNSIGNED)",
            1690,
            "data out of range: data type uint64, value '-1'",
        ),
        (
            "SELECT CAST('9223372036854775808' AS SIGNED)",
            1690,
            "data out of range: data type int64, value '9223372036854775808'",
        ),
        (
            "SELECT CAST('18446744073709551616' AS UNSIGNED)",
            1690,
            "data out of range: data type uint64, value '18446744073709551616'",
        ),
        (
            "SELECT CAST(128 AS TINYINT)",
            1690,
            "data out of range: data type int8, value '128'",
        ),
    ] {
        let error = session.execute(statement, &[], false).unwrap_err();
        assert_eq!(
            (error.code, error.message.as_str()),
            (code, message),
            "{statement}"
        );
    }
    assert_eq!(
        sql(
            &mut session,
            "SELECT CAST('18446744073709551615' AS UNSIGNED)"
        )
        .rows,
        vec![vec![Cell::UInt(u64::MAX)]]
    );
    assert!(
        session
            .execute("SELECT CAST(-1.5 AS UNSIGNED)", &[], false)
            .is_err()
    );
    assert!(
        session
            .execute(
                "SELECT CAST(CAST('2020-01-01' AS DATE) AS SIGNED)",
                &[],
                false
            )
            .is_err()
    );
}

#[test]
fn numeric_casts_work_with_rows_parameters_and_atomic_writes() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    sql(&mut session, "CREATE TABLE source(id INT, s VARCHAR(32))");
    sql(&mut session, "CREATE TABLE dest(id BIGINT)");
    sql(
        &mut session,
        "INSERT INTO source VALUES(1,'12'),(2,NULL),(3,'bad')",
    );
    assert_eq!(
        sql(
            &mut session,
            "SELECT CAST(s AS SIGNED) AS n FROM source WHERE id<3 ORDER BY id"
        )
        .rows,
        vec![vec![Cell::Int(12)], vec![Cell::Null]]
    );
    let result = session
        .execute(
            "SELECT CAST(? AS SIGNED)",
            &[Cell::Text("-42".into())],
            false,
        )
        .unwrap();
    assert_eq!(result.rows, vec![vec![Cell::Int(-42)]]);
    assert!(
        session
            .execute(
                "INSERT INTO dest SELECT CAST(s AS SIGNED) FROM source",
                &[],
                false
            )
            .is_err()
    );
    assert!(sql(&mut session, "SELECT id FROM dest").rows.is_empty());
    sql(
        &mut session,
        "INSERT INTO dest SELECT CAST(s AS SIGNED) FROM source WHERE id=1",
    );
    assert_eq!(
        sql(&mut session, "SELECT id FROM dest").rows,
        vec![vec![Cell::Int(12)]]
    );
    crate::common::check_view(
        &mut session,
        "CREATE VIEW v AS SELECT CAST(id AS SIGNED) AS n FROM source",
    );
    crate::common::check_view_row_error(
        &mut session,
        "CREATE VIEW v AS SELECT id FROM source WHERE CAST(s AS SIGNED)>0",
        20203,
        "HY000",
        "invalid argument cast to int, bad value bad",
    );
}

#[test]
fn mixed_bigint_and_length_use_exact_decimal_arithmetic() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    sql(&mut session, "CREATE TABLE t(n BIGINT, u BIGINT UNSIGNED)");
    sql(
        &mut session,
        "INSERT INTO t VALUES (-2,18446744073709551615)",
    );
    let row = sql(
        &mut session,
        "SELECT u+n,n-u,u*n,u%n,255-CHAR_LENGTH('abc') FROM t",
    );
    assert_eq!(
        row.rows[0],
        [
            "18446744073709551613",
            "-18446744073709551617",
            "-36893488147419103230",
            "1",
            "252"
        ]
        .map(|v| Cell::Decimal(v.into()))
    );
}
