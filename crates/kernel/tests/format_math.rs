mod common;
use common::{Fixture, sql};
use mors_kernel::engine::Cell;

#[test]
fn format_composes_with_scalar_math_and_preserves_integer_rounding() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    let result = sql(
        &mut session,
        "SELECT SIN(FORMAT(-3,2)), TAN(FORMAT(2,0)), COS(FORMAT(1,0)), COT(FORMAT(45,0)), ATAN(FORMAT(75,0)), SINH(FORMAT(90,1)), EXP(FORMAT(4,2)), POWER(FORMAT(2,1),2)",
    );
    let expected = [
        -0.1411200080598672,
        -2.185039863261519,
        0.5403023058681398,
        0.6173696237835573,
        1.557463783500751,
        6.102016471589204e38,
        54.598150033144236,
        4.0,
    ];
    for (cell, expected) in result.rows[0].iter().zip(expected) {
        let Cell::Float(value) = cell else {
            panic!("{cell:?}");
        };
        assert!(
            (value - expected).abs() <= expected.abs() * 1e-15,
            "{cell:?} {expected}"
        );
    }
    assert!(result.columns.iter().all(|c| c.kind == "float"));
    let result = sql(
        &mut session,
        "SELECT CEIL('2.5'), FLOOR(' 12 '), ROUND('0x10'), CEILING(CAST('18446744073709551615' AS UNSIGNED)), FLOOR(CAST('-9223372036854775808' AS SIGNED)), ROUND(CAST(2.5 AS DOUBLE)), ROUND(CAST(3.5 AS DOUBLE)), FLOOR(CAST(-1.25 AS DOUBLE)), SIN(NULL), POWER(NULL,2)",
    );
    assert_eq!(
        result.rows,
        vec![vec![
            Cell::Float(3.),
            Cell::Int(12),
            Cell::Int(16),
            Cell::UInt(u64::MAX),
            Cell::Int(i64::MIN),
            Cell::Float(2.),
            Cell::Float(4.),
            Cell::Float(-2.),
            Cell::Null,
            Cell::Null
        ]]
    );
    assert_eq!(
        result
            .columns
            .iter()
            .map(|c| c.kind.as_str())
            .collect::<Vec<_>>(),
        vec![
            "float", "int", "int", "uint64", "int", "float", "float", "float", "float", "float"
        ]
    );
    sql(
        &mut session,
        "CREATE TABLE numbers(id INT PRIMARY KEY, d DOUBLE)",
    );
    sql(
        &mut session,
        "INSERT INTO numbers VALUES (1,47832.43),(2,-38902093.7),(3,NULL)",
    );
    assert_eq!(
        sql(
            &mut session,
            "SELECT FORMAT(FLOOR(d),4), FORMAT(CEIL(d),6) FROM numbers ORDER BY id"
        )
        .rows,
        vec![
            vec![
                Cell::Text("47,832.0000".into()),
                Cell::Text("47,833.000000".into())
            ],
            vec![
                Cell::Text("-38,902,094.0000".into()),
                Cell::Text("-38,902,093.000000".into())
            ],
            vec![Cell::Null, Cell::Null]
        ]
    );
    assert_eq!(
        session
            .execute(
                "SELECT SIN(?), POWER(?,2), CEIL(?)",
                &[
                    Cell::Text("0".into()),
                    Cell::Text("2".into()),
                    Cell::Text("2.1".into())
                ],
                false
            )
            .unwrap()
            .rows,
        vec![vec![Cell::Float(0.), Cell::Float(4.), Cell::Float(3.)]]
    );
}

#[test]
fn math_conversion_errors_and_failed_writes_remain_atomic() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    for (query, message) in [
        (
            "SELECT CEIL(FORMAT(46787698,4))",
            "strconv.ParseFloat: parsing \"46,787,698.0000\": invalid syntax",
        ),
        (
            "SELECT ROUND(FORMAT(454987456415,0))",
            "invalid argument cast to int, bad value 454,987,456,415",
        ),
        (
            "SELECT FLOOR('2.5')",
            "invalid argument cast to int, bad value 2.5",
        ),
        ("SELECT COT(0)", "invalid argument cot, bad value 0"),
    ] {
        assert_eq!(
            session.execute(query, &[], false).unwrap_err().message,
            message
        );
    }
    for query in [
        "SELECT EXP(1000)",
        "SELECT SINH(1000)",
        "SELECT POWER(-1,CAST(0.5 AS DOUBLE))",
        "SELECT CEIL(1.2)",
        "SELECT CEIL(1,2)",
        "SELECT FLOOR(1 TO DAY)",
        "SELECT ROUND(1,2)",
        "SELECT SIN(TRUE)",
        "SELECT SIN(1,2)",
        "SELECT CEIL('0x1p2')",
    ] {
        assert!(session.execute(query, &[], false).is_err(), "{query}");
    }
    sql(
        &mut session,
        "CREATE TABLE numbers(id INT PRIMARY KEY, d DOUBLE NOT NULL)",
    );
    sql(&mut session, "INSERT INTO numbers VALUES (1,0),(2,1000)");
    assert!(
        session
            .execute("UPDATE numbers SET d=EXP(d)", &[], false)
            .is_err()
    );
    assert_eq!(
        sql(&mut session, "SELECT d FROM numbers ORDER BY id").rows,
        vec![vec![Cell::Float(0.)], vec![Cell::Float(1000.)]]
    );
    for query in [
        "CREATE VIEW mv AS SELECT SIN(d) FROM numbers",
        "CREATE VIEW mv AS SELECT CEIL(d) FROM numbers",
        "CREATE VIEW mv AS SELECT ROUND(id) FROM numbers",
    ] {
        assert!(session.execute(query, &[], false).is_err(), "{query}");
    }
}

#[test]
fn abs_preserves_exact_decimals_in_scalars_writes_and_extrema() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    let result = sql(
        &mut session,
        "SELECT ABS(9999999999999999999999),ABS(-9999999999999999999999),ABS(-0.4141),ABS(1241)*ABS(-0.4141),ABS(NULL),ABS(1e10),ABS(10/0)",
    );
    assert_eq!(
        result.rows,
        vec![vec![
            Cell::Decimal("9999999999999999999999".into()),
            Cell::Decimal("9999999999999999999999".into()),
            Cell::Decimal("0.4141".into()),
            Cell::Decimal("513.8981".into()),
            Cell::Null,
            Cell::Float(1e10),
            Cell::Null,
        ]]
    );
    assert_eq!(
        result
            .columns
            .iter()
            .map(|column| (column.kind.as_str(), column.length, column.scale))
            .collect::<Vec<_>>(),
        vec![
            ("decimal", Some(38), Some(0)),
            ("decimal", Some(38), Some(0)),
            ("decimal", Some(18), Some(4)),
            ("decimal", Some(38), Some(4)),
            ("int", None, None),
            ("float", None, None),
            ("float", None, None),
        ]
    );
    for statement in [
        "CREATE TABLE decimals(id INT PRIMARY KEY, value DECIMAL(12,4))",
        "INSERT INTO decimals VALUES(1,-1.2345),(2,0),(3,NULL)",
        "CREATE TABLE integers(a INT,b INT,c INT)",
        "INSERT INTO integers SELECT ABS(-341.741),ABS(-234141113),ABS(-141241)",
    ] {
        sql(&mut session, statement);
    }
    assert_eq!(
        sql(&mut session, "SELECT ABS(value) FROM decimals ORDER BY id").rows,
        vec![
            vec![Cell::Decimal("1.2345".into())],
            vec![Cell::Decimal("0.0000".into())],
            vec![Cell::Null],
        ]
    );
    assert_eq!(
        sql(
            &mut session,
            "SELECT MIN(ABS(value)),MAX(ABS(value)) FROM decimals"
        )
        .rows,
        vec![vec![
            Cell::Decimal("0.0000".into()),
            Cell::Decimal("1.2345".into()),
        ]]
    );
    assert_eq!(
        sql(&mut session, "SELECT * FROM integers").rows,
        vec![vec![
            Cell::Int(342),
            Cell::Int(234141113),
            Cell::Int(141241)
        ]]
    );
}

#[test]
fn abs_rejects_boolean_inputs_and_comparison_projection_preserves_view_types() {
    let mut fixture = Fixture::new();
    let mut session = fixture.session();
    sql(
        &mut session,
        "CREATE TABLE numbers(id INT PRIMARY KEY,u TINYINT UNSIGNED)",
    );
    sql(&mut session, "INSERT INTO numbers VALUES(1,255)");
    for query in [
        "SELECT ABS(TRUE)",
        "SELECT ABS(1=1)",
        "SELECT ABS(u=256) FROM numbers",
    ] {
        let error = session.execute(query, &[], false).unwrap_err();
        assert_eq!((error.code, error.state), (20203, "HY000"));
        assert_eq!(
            error.message,
            "invalid argument function abs, bad value [BOOL]"
        );
    }
    let result = sql(
        &mut session,
        "SELECT ABS(-100)>ABS(-102),ABS(-100)<>ABS(100),'a'<>'b',id=id FROM numbers",
    );
    assert!(result.columns.iter().all(|column| column.kind == "boolean"));
    assert_eq!(result.columns[1].name, "abs(-100) != abs(100)");
    assert_eq!(result.columns[2].name, "a != b");
    assert_eq!(
        result.rows,
        vec![vec![Cell::Int(0), Cell::Int(0), Cell::Int(1), Cell::Int(1)]]
    );
    sql(
        &mut session,
        "CREATE VIEW number_comparison AS SELECT id=id AS predicate FROM numbers",
    );
    for _ in 0..2 {
        assert_eq!(
            sql(&mut session, "SELECT predicate FROM number_comparison").columns[0].kind,
            "int"
        );
        drop(session);
        fixture.engine.take();
        fixture.engine = Some(mors_kernel::engine::Engine::open(&fixture.path).unwrap());
        session = fixture.session();
    }
}

#[test]
fn text_modulo_casts_to_the_other_operand_type_and_keeps_zero_policy() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    let result = sql(
        &mut session,
        "SELECT '7'%2, MOD(-7,'2'), '7'%CAST(2 AS TINYINT), CAST(7 AS UNSIGNED)%'2', '7.5'%CAST(2 AS DOUBLE), '7.5'%CAST(2 AS FLOAT), '7'%0, NULL%2",
    );
    assert_eq!(
        result.rows,
        vec![vec![
            Cell::Int(1),
            Cell::Int(-1),
            Cell::Int(1),
            Cell::UInt(1),
            Cell::Float(1.5),
            Cell::Float(1.5),
            Cell::Null,
            Cell::Null
        ]]
    );
    assert_eq!(result.columns[2].kind, "int8");
    assert_eq!(result.columns[3].kind, "uint64");
    assert_eq!(result.columns[5].kind, "float32");
    for (query, expected) in [
        (
            "SELECT FORMAT(47832.43,2) MOD 2",
            "invalid argument cast to int, bad value 47,832.43",
        ),
        (
            "SELECT '256'%CAST(2 AS TINYINT)",
            "data out of range: data type int8, value '256'",
        ),
        (
            "SELECT '2.5'%2",
            "invalid argument cast to int, bad value 2.5",
        ),
    ] {
        assert_eq!(
            session.execute(query, &[], false).unwrap_err().message,
            expected
        );
    }
    for query in [
        "SELECT '7'%'2'",
        "SELECT TRUE%'2'",
        "SELECT CAST(7 AS DECIMAL(5,2))%'2'",
    ] {
        assert!(session.execute(query, &[], false).is_err(), "{query}");
    }
    sql(&mut session, "CREATE TABLE t(id INT PRIMARY KEY, v INT)");
    assert!(
        session
            .execute("INSERT INTO t VALUES(1,'7'%2),(2,'7'%0)", &[], false)
            .is_err()
    );
    assert!(sql(&mut session, "SELECT * FROM t").rows.is_empty());
}

#[test]
fn source_verified_diagnostics_reject_invalid_writes_before_changes() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    sql(
        &mut session,
        "CREATE TABLE t(id INT PRIMARY KEY, d DOUBLE NOT NULL)",
    );
    assert_eq!(
        session
            .execute("CREATE TABLE t(a INT)", &[], false)
            .unwrap_err()
            .message,
        "table t already exists"
    );
    let error = session
        .execute("INSERT INTO t VALUES(1,NULL)", &[], false)
        .unwrap_err();
    assert_eq!(
        (error.code, error.state, error.message.as_str()),
        (
            3819,
            "HY000",
            "constraint violation: Column 'd' cannot be null"
        )
    );
    for query in [
        "SELECT 1e309",
        "INSERT INTO t VALUES(1,-1.8976931348623157E+308)",
    ] {
        let error = session.execute(query, &[], false).unwrap_err();
        assert_eq!(error.code, 1064);
        assert!(error.message.starts_with("SQL parser error:"), "{error:?}");
    }
    assert!(sql(&mut session, "SELECT * FROM t").rows.is_empty());
    assert_eq!(
        sql(&mut session, "SELECT 1e308, 1e-999").rows,
        vec![vec![Cell::Float(1e308), Cell::Float(0.)]]
    );
}
