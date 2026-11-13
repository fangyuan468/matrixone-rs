mod common;
use common::{Fixture, sql};
use mors_kernel::engine::Cell;

#[test]
fn exact_decimal_casts_compose_with_strings_and_numeric_targets() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    let reply = sql(
        &mut session,
        "SELECT CAST(RTRIM('  20.06 ') AS DECIMAL(19,2)),CAST(RTRIM(LTRIM('  20.06 ')) AS DECIMAL(19,2)),CAST(9007199254740993.125 AS DECIMAL(20,3)),CAST(-1.235 AS NUMERIC(8,2)),CAST(NULL AS DEC),CAST(18446744073709551615 AS DECIMAL(20)),CAST('2 0.06' AS DECIMAL(19,2))",
    );
    assert_eq!(
        reply.rows,
        vec![vec![
            Cell::Decimal("20.06".into()),
            Cell::Decimal("20.06".into()),
            Cell::Decimal("9007199254740993.125".into()),
            Cell::Decimal("-1.24".into()),
            Cell::Null,
            Cell::Decimal("18446744073709551615".into()),
            Cell::Decimal("20.06".into())
        ]]
    );
    assert_eq!(reply.columns[0].kind, "decimal");
    assert_eq!(reply.columns[0].length, Some(19));
    assert_eq!(reply.columns[0].scale, Some(2));
    assert_eq!(
        reply.columns[0].name,
        "cast(RTRIM(  20.06 ) as decimal(19, 2))"
    );
    assert_eq!(
        reply.columns[1].name,
        "cast(RTRIM(LTRIM(  20.06 )) as decimal(19, 2))"
    );
    assert_eq!(sql(&mut session,"SELECT CAST(CAST('9007199254740993.5' AS DECIMAL(20,1)) AS SIGNED),CAST(CAST('18446744073709551615.9' AS DECIMAL(21,1)) AS UNSIGNED),CAST(CAST('-1.5' AS DECIMAL(8,2)) AS TINYINT),CAST(CAST('1.25' AS DECIMAL(8,2)) AS DOUBLE),CONCAT(CAST('1.235' AS DECIMAL(8,2)),'!'),REPEAT('a',CAST('1.5' AS DECIMAL(8,2)))").rows, vec![vec![Cell::Int(9007199254740994),Cell::UInt(u64::MAX),Cell::Int(-2),Cell::Float(1.25),Cell::Text("1.24!".into()),Cell::Text("aa".into())]]);
    let precise = "12345678901234567890123456789012345.123456789012345678901234567890";
    assert_eq!(
        sql(
            &mut session,
            &format!("SELECT CAST({precise} AS DECIMAL(65,30))")
        )
        .rows,
        vec![vec![Cell::Decimal(precise.into())]]
    );
    for statement in [
        "SELECT CAST('1' AS DECIMAL(0))",
        "SELECT CAST('1' AS DECIMAL(66))",
        "SELECT CAST('1' AS DECIMAL(2,3))",
        "SELECT CAST(CAST('128' AS DECIMAL(8)) AS TINYINT)",
        "SELECT CAST(CAST('-0.1' AS DECIMAL(8,2)) AS UNSIGNED)",
        "SELECT CAST('999.995' AS DECIMAL(5,2))",
        "SELECT CAST('bad' AS DECIMAL(8,2))",
        "SELECT CAST('1e1025' AS DECIMAL(8,2))",
    ] {
        assert!(
            session.execute(statement, &[], false).is_err(),
            "{statement}"
        );
    }
    for statement in [
        "SELECT CAST(CAST(1.25 AS DOUBLE) AS DECIMAL(8,2))",
        "SELECT CAST(BINARY('1') AS DECIMAL(8,2))",
        "CREATE VIEW decimal_cast_view AS SELECT CAST('1' AS DECIMAL(8,2))",
    ] {
        assert_eq!(
            session.execute(statement, &[], false).unwrap_err().code,
            1235,
            "{statement}"
        );
    }
    assert_eq!(sql(&mut session,"SELECT CAST(0.1+0.2 AS DECIMAL(8,2)),CAST(CAST('1.2' AS DECIMAL(8,2))+1 AS DECIMAL(8,2))").rows,vec![vec![Cell::Decimal("0.30".into()),Cell::Decimal("2.20".into())]]);
}

#[test]
fn decimal_casts_validate_empty_inputs_and_keep_failed_writes_atomic() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    sql(
        &mut session,
        "CREATE TABLE cast_source(id INT PRIMARY KEY,s VARCHAR(40),d DECIMAL(20,3),f DOUBLE)",
    );
    assert_eq!(
        session
            .execute(
                "SELECT CAST(f AS DECIMAL(8,2)) FROM cast_source",
                &[],
                false
            )
            .unwrap_err()
            .code,
        1235
    );
    sql(
        &mut session,
        "INSERT INTO cast_source VALUES(1,'1.235',1.235,1.25),(2,'bad',-1.235,2.25),(3,NULL,NULL,NULL)",
    );
    assert_eq!(sql(&mut session,"SELECT CAST(d AS DECIMAL(12,2)),CAST(d AS SIGNED),RTRIM(CAST(d AS DECIMAL(12,2))) FROM cast_source ORDER BY id").rows,vec![vec![Cell::Decimal("1.24".into()),Cell::Int(1),Cell::Text("1.24".into())],vec![Cell::Decimal("-1.24".into()),Cell::Int(-1),Cell::Text("-1.24".into())],vec![Cell::Null,Cell::Null,Cell::Null]]);
    sql(
        &mut session,
        "CREATE TABLE cast_target(id INT PRIMARY KEY,d DECIMAL(12,2))",
    );
    for statement in [
        "INSERT INTO cast_target VALUES(1,CAST('1.235' AS DECIMAL(12,2))),(2,CAST('bad' AS DECIMAL(12,2)))",
        "INSERT INTO cast_target SELECT id,CAST(s AS DECIMAL(12,2)) FROM cast_source",
    ] {
        assert_eq!(
            session.execute(statement, &[], false).unwrap_err().code,
            20301
        );
        assert_eq!(
            sql(&mut session, "SELECT COUNT(*) FROM cast_target").rows,
            vec![vec![Cell::Int(0)]]
        );
    }
    sql(
        &mut session,
        "INSERT INTO cast_target VALUES(1,1.23),(2,4.56)",
    );
    let before = sql(&mut session, "SELECT * FROM cast_target ORDER BY id").rows;
    assert!(session.execute("UPDATE cast_target SET d=CAST(CASE WHEN id=1 THEN '1.235' ELSE 'bad' END AS DECIMAL(12,2))",&[],false).is_err());
    assert_eq!(
        sql(&mut session, "SELECT * FROM cast_target ORDER BY id").rows,
        before
    );
    assert_eq!(
        session
            .execute(
                "SELECT CAST(RTRIM(?) AS DECIMAL(19,2))",
                &[Cell::Text("  20.06 ".into())],
                false
            )
            .unwrap()
            .rows,
        vec![vec![Cell::Decimal("20.06".into())]]
    );
    // Parameters retain the existing text substitution contract. Explicit CAST
    // restores a declared decimal result; it does not add typed parameters.
    assert_eq!(
        session
            .execute(
                "SELECT CAST(? AS DECIMAL(20,3))",
                &[Cell::Decimal("9007199254740993.125".into())],
                false
            )
            .unwrap()
            .rows,
        vec![vec![Cell::Decimal("9007199254740993.125".into())]]
    );
}

#[test]
fn bitwise_integer_and_binary_overloads_and_date_diagnostics() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    let result = sql(&mut session, "SELECT BINARY('x') & BINARY('x')");
    assert_eq!(result.columns[0].length, Some(255));
    assert_eq!(result.rows, vec![vec![Cell::Binary(vec![b'x'])]]);
    assert_eq!(
        sql(
            &mut session,
            "SELECT 6 & 3,6 | 3,6 ^ 3,-1 & 255,0b101 & 3,CAST('2.5' AS DECIMAL(8,2)) | 4,1 & NULL"
        )
        .rows,
        vec![vec![
            Cell::Int(2),
            Cell::Int(7),
            Cell::Int(5),
            Cell::Int(255),
            Cell::Int(1),
            Cell::Int(7),
            Cell::Null
        ]]
    );
    assert_eq!(sql(&mut session,"SELECT HEX(BINARY(X'00ff80') & BINARY(X'0f0ff0')),HEX(BINARY(X'00ff80') | BINARY(X'0f0ff0')),HEX(BINARY(X'00ff80') ^ BINARY(X'0f0ff0')),BINARY('') & BINARY(''),BINARY('x') & NULL").rows,vec![vec![Cell::Text("000F80".into()),Cell::Text("0FFFF0".into()),Cell::Text("0FF070".into()),Cell::Binary(vec![]),Cell::Null]]);
    sql(
        &mut session,
        "CREATE TABLE bit_source(id INT PRIMARY KEY,a BINARY(2),b VARBINARY(2))",
    );
    sql(
        &mut session,
        "INSERT INTO bit_source VALUES(1,X'00ff',X'0f0f'),(2,NULL,NULL)",
    );
    assert_eq!(
        sql(
            &mut session,
            "SELECT HEX(a & b),HEX(a | b),HEX(a ^ b),HEX(a & X'0f0f') FROM bit_source ORDER BY id"
        )
        .rows,
        vec![
            vec![
                Cell::Text("000F".into()),
                Cell::Text("0FFF".into()),
                Cell::Text("0FF0".into()),
                Cell::Text("000F".into())
            ],
            vec![Cell::Null; 4]
        ]
    );
    let before = sql(&mut session, "SELECT * FROM bit_source ORDER BY id").rows;
    for statement in [
        "SELECT BINARY('x') & BINARY('xx')",
        "UPDATE bit_source SET b=a & BINARY('x') WHERE id=1",
    ] {
        let error = session.execute(statement, &[], false).unwrap_err();
        assert_eq!(error.code, 20101);
        assert!(error.message.contains("must be of equal length"));
    }
    assert_eq!(
        sql(&mut session, "SELECT * FROM bit_source ORDER BY id").rows,
        before
    );
    assert_eq!(
        session
            .execute(
                "CREATE VIEW bit_view AS SELECT a & a FROM bit_source",
                &[],
                false
            )
            .unwrap_err()
            .code,
        1235
    );
    sql(&mut session, "CREATE TABLE date_trim(d DATE)");
    let error = session
        .execute("INSERT INTO date_trim VALUES(' 2024-02-30  ')", &[], false)
        .unwrap_err();
    assert_eq!(error.code, 20203);
    assert_eq!(
        error.message,
        "invalid argument parsedate, bad value 2024-02-30"
    );
    assert_eq!(
        sql(&mut session, "SELECT COUNT(*) FROM date_trim").rows,
        vec![vec![Cell::Int(0)]]
    );
}
