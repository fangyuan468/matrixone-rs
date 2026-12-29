use crate::common::{Fixture, sql};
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
        "SELECT CEIL('2.5'), FLOOR('12'), ROUND('0x10'), CEILING(CAST('18446744073709551615' AS UNSIGNED)), FLOOR(CAST('-9223372036854775808' AS SIGNED)), ROUND(CAST(2.5 AS DOUBLE)), ROUND(CAST(3.5 AS DOUBLE)), FLOOR(CAST(-1.25 AS DOUBLE)), SIN(NULL), POWER(NULL,2)",
    );
    assert_eq!(
        result.rows,
        vec![vec![
            Cell::Float(3.),
            Cell::Float(12.),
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
            "float", "float", "int", "uint64", "int", "float", "float", "float", "float", "float"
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
fn round_unifies_decimal_float_and_integer_overloads() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    let result = sql(
        &mut session,
        "SELECT ROUND(5.5),ROUND(-5.5),ROUND(5.64,1),ROUND(5.64,2),ROUND(5.64,-1),ROUND(5.64,-2),ROUND(1.000,2),ROUND(SIN(0.45),COS(0.8))",
    );
    assert_eq!(
        result.rows,
        vec![vec![
            Cell::Decimal("6".into()),
            Cell::Decimal("-6".into()),
            Cell::Decimal("5.6".into()),
            Cell::Decimal("5.64".into()),
            Cell::Decimal("10".into()),
            Cell::Decimal("0".into()),
            Cell::Decimal("1.00".into()),
            Cell::Float(0.4),
        ]]
    );
    assert_eq!(
        result
            .columns
            .iter()
            .map(|column| column.scale)
            .collect::<Vec<_>>(),
        vec![
            Some(0),
            Some(0),
            Some(1),
            Some(2),
            Some(0),
            Some(0),
            Some(2),
            None,
        ]
    );
    assert_eq!(
        sql(
            &mut session,
            "SELECT ROUND(111,-10),ROUND(-1004,-2),ROUND(-1000,-1),ROUND(-5000111000111000155,-1),ROUND(15000111000111000155,-1),ROUND(18446744073709551614,-1),ROUND(4,-4294967200),ROUND(1e0,-309),ROUND(1e1,308),ROUND(CAST(1.25 AS DOUBLE),1)"
        )
        .rows,
        vec![vec![
            Cell::Int(0),
            Cell::Int(-1100),
            Cell::Int(-1010),
            Cell::Int(-5000111000111000160),
            Cell::UInt(15000111000111000160),
            Cell::UInt(18446744073709551610),
            Cell::Int(0),
            Cell::Float(0.0),
            Cell::Float(10.0),
            Cell::Float(1.2),
        ]]
    );

    sql(
        &mut session,
        "CREATE TABLE round_values(id INT PRIMARY KEY,qty DECIMAL(16,6),dps TINYINT UNSIGNED)",
    );
    sql(&mut session, "INSERT INTO round_values VALUES(1,1.1325,3)");
    let result = sql(
        &mut session,
        "SELECT ROUND(qty,3),ROUND(qty,100),ROUND(qty,COS(0.8)) FROM round_values",
    );
    assert_eq!(
        result.rows,
        vec![vec![
            Cell::Decimal("1.133".into()),
            Cell::Decimal("1.132500".into()),
            Cell::Decimal("1.100000".into()),
        ]]
    );
    assert_eq!(
        result
            .columns
            .iter()
            .map(|column| column.scale)
            .collect::<Vec<_>>(),
        vec![Some(3), Some(6), Some(6)]
    );
    assert_eq!(
        session
            .execute("SELECT ROUND(?,?)", &[Cell::Int(15), Cell::Int(-1)], false)
            .unwrap()
            .rows,
        vec![vec![Cell::Int(20)]]
    );
    assert_eq!(
        session
            .execute("SELECT ROUND(?,?)", &[], true)
            .unwrap()
            .parameters,
        2
    );
}

#[test]
fn round_decimal_results_assign_to_float_columns_and_join() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    for statement in [
        "CREATE TABLE round_left(a INT,b FLOAT,c DOUBLE)",
        "CREATE TABLE round_right(a INT,b FLOAT,c DOUBLE)",
        "INSERT INTO round_left SELECT ROUND(12124.413),ROUND(-4213.413),ROUND(-4213.413)",
        "INSERT INTO round_left SELECT ROUND(12124.123),ROUND(-42413.409),ROUND(-42413.409)",
        "INSERT INTO round_right SELECT ROUND(14124.413),ROUND(-4213.413),ROUND(-4213.413)",
        "INSERT INTO round_right SELECT ROUND(984798.123),ROUND(-980.409),ROUND(-980.409)",
    ] {
        sql(&mut session, statement);
    }
    assert_eq!(
        sql(&mut session, "SELECT a,b,c FROM round_left").rows,
        vec![
            vec![Cell::Int(12124), Cell::Float(-4213.), Cell::Float(-4213.)],
            vec![Cell::Int(12124), Cell::Float(-42413.), Cell::Float(-42413.)],
        ]
    );
    assert_eq!(
        sql(
            &mut session,
            "SELECT round_left.a,round_right.a FROM round_left JOIN round_right ON ROUND(round_left.b)=ROUND(round_right.b)"
        )
        .rows,
        vec![vec![Cell::Int(12124), Cell::Int(14124)]]
    );
}

#[test]
fn round_rejects_dynamic_scales_and_checked_integer_overflow() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    sql(
        &mut session,
        "CREATE TABLE round_scales(value DECIMAL(16,6),digits INT)",
    );
    sql(&mut session, "INSERT INTO round_scales VALUES(1.1325,3)");
    sql(
        &mut session,
        "CREATE TABLE empty_round_scales(value DECIMAL(16,6),digits INT)",
    );
    sql(&mut session, "SET @digits='3'");
    for query in [
        "SELECT ROUND(value,digits) FROM round_scales",
        "SELECT ROUND(value,digits) FROM empty_round_scales",
        "SELECT ROUND(1,NULL)",
        "SELECT ROUND(1,CAST(NULL AS SIGNED))",
        "SELECT ROUND(value,NULL) FROM empty_round_scales",
        "SELECT ROUND(value,CAST(NULL AS SIGNED)) FROM empty_round_scales",
        "SELECT ROUND(1,@digits)",
    ] {
        let error = session.execute(query, &[], false).unwrap_err();
        assert_eq!((error.code, error.state), (20203, "HY000"), "{query}");
        assert_eq!(
            error.message,
            "invalid argument the second argument of the round, bad value not const"
        );
    }
    let error = session
        .execute(
            "SELECT ROUND(value,?) FROM empty_round_scales",
            &[Cell::Null],
            false,
        )
        .unwrap_err();
    assert_eq!((error.code, error.state), (20203, "HY000"));
    assert_eq!(
        error.message,
        "invalid argument the second argument of the round, bad value not const"
    );
    for (query, kind) in [
        (
            "SELECT ROUND(CAST(9223372036854775807 AS SIGNED),-1)",
            "int64",
        ),
        (
            "SELECT ROUND(CAST(-9223372036854775808 AS SIGNED),-1)",
            "int64",
        ),
        (
            "SELECT ROUND(CAST(18446744073709551615 AS UNSIGNED),-1)",
            "uint64",
        ),
    ] {
        let error = session.execute(query, &[], false).unwrap_err();
        assert_eq!((error.code, error.state), (1690, "22001"), "{query}");
        assert_eq!(
            error.message,
            format!("data out of range: data type {kind}, ROUND")
        );
    }
}

#[test]
fn scalar_math_family_matches_mo_domains_and_overloads() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    let result = sql(
        &mut session,
        "SELECT ACOS(1),ASIN(0.5),ATAN(1),ATAN(1,-1),ATAN2(1,-1),LN(EXP(1)),LOG(10,1000),LOG2(1024),LOG10(1000),SQRT(2),DEGREES(PI()),RADIANS(180)",
    );
    let expected = [
        0.0,
        std::f64::consts::FRAC_PI_6,
        std::f64::consts::FRAC_PI_4,
        3.0 * std::f64::consts::FRAC_PI_4,
        3.0 * std::f64::consts::FRAC_PI_4,
        1.0,
        3.0,
        10.0,
        3.0,
        std::f64::consts::SQRT_2,
        180.0,
        std::f64::consts::PI,
    ];
    assert!(result.columns.iter().all(|column| column.kind == "float"));
    for (cell, expected) in result.rows[0].iter().zip(expected) {
        let Cell::Float(value) = cell else {
            panic!("{cell:?}");
        };
        assert!((value - expected).abs() <= 1e-14, "{cell:?} {expected}");
    }
    assert_eq!(
        sql(
            &mut session,
            "SELECT ACOS(2),ASIN(-2),COT(0),LN(0),LOG(0),LOG(1,10),LOG(10,0),LOG2(0),LOG10(-1),SQRT(-1)"
        )
        .rows,
        vec![vec![Cell::Null; 10]]
    );
    let signs = sql(
        &mut session,
        "SELECT SIGN(-12.340),SIGN(CAST(0 AS UNSIGNED)),SIGN(1e0),SIGN('-2.5'),SIGN(NULL)",
    );
    assert!(signs.columns.iter().all(|column| column.kind == "int"));
    assert_eq!(
        signs.rows,
        vec![vec![
            Cell::Int(-1),
            Cell::Int(0),
            Cell::Int(1),
            Cell::Int(-1),
            Cell::Null,
        ]]
    );
}

#[test]
fn scaled_math_preserves_exact_decimal_widths_scales_and_errors() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    let result = sql(
        &mut session,
        "SELECT CEIL(4.567,2),FLOOR(4.567,2),TRUNCATE(4.567,2),CEIL(-4.567,2),FLOOR(-4.567,2),TRUNCATE(-4.567,2),CEIL(123,-1),FLOOR(-123,-1),TRUNCATE(-123,-1)",
    );
    assert_eq!(
        result.rows,
        vec![vec![
            Cell::Decimal("4.57".into()),
            Cell::Decimal("4.56".into()),
            Cell::Decimal("4.560".into()),
            Cell::Decimal("-4.56".into()),
            Cell::Decimal("-4.57".into()),
            Cell::Decimal("-4.560".into()),
            Cell::Int(130),
            Cell::Int(-130),
            Cell::Int(-120),
        ]]
    );
    assert_eq!(
        result
            .columns
            .iter()
            .map(|column| column.scale)
            .collect::<Vec<_>>(),
        vec![
            Some(2),
            Some(2),
            Some(3),
            Some(2),
            Some(2),
            Some(3),
            None,
            None,
            None,
        ]
    );
    let floats = sql(
        &mut session,
        "SELECT CEIL(CAST(4.567 AS DOUBLE),2),FLOOR(CAST(4.567 AS DOUBLE),2),TRUNCATE(CAST(-4.567 AS DOUBLE),2)",
    );
    for (cell, expected) in floats.rows[0].iter().zip([4.57, 4.56, -4.56]) {
        let Cell::Float(value) = cell else {
            panic!("{cell:?}");
        };
        assert!((value - expected).abs() < 1e-14, "{cell:?} {expected}");
    }

    for statement in [
        "CREATE TABLE scaled_decimals(id INT PRIMARY KEY,d64 DECIMAL(18,6),d128 DECIMAL(38,12),d256 DECIMAL(65,20))",
        "INSERT INTO scaled_decimals VALUES(1,1.234567,1.234567890123,1.23456789012345678901)",
    ] {
        sql(&mut session, statement);
    }
    let decimals = sql(
        &mut session,
        "SELECT CEIL(d64,3),FLOOR(d64,3),TRUNCATE(d64,3),CEIL(d128,4),FLOOR(d128,4),TRUNCATE(d128,4),CEIL(d256,5),FLOOR(d256,5),TRUNCATE(d256,5) FROM scaled_decimals",
    );
    assert_eq!(
        decimals.rows,
        vec![vec![
            Cell::Decimal("1.235".into()),
            Cell::Decimal("1.234".into()),
            Cell::Decimal("1.234000".into()),
            Cell::Decimal("1.2346".into()),
            Cell::Decimal("1.2345".into()),
            Cell::Decimal("1.234500000000".into()),
            Cell::Decimal("1.23457".into()),
            Cell::Decimal("1.23456".into()),
            Cell::Decimal("1.23456000000000000000".into()),
        ]]
    );
    assert_eq!(
        decimals
            .columns
            .iter()
            .map(|column| column.scale)
            .collect::<Vec<_>>(),
        vec![
            Some(3),
            Some(3),
            Some(6),
            Some(4),
            Some(4),
            Some(12),
            Some(5),
            Some(5),
            Some(20),
        ]
    );

    for (function, bits, precision) in [("CEIL", 64, 18), ("FLOOR", 128, 38), ("CEIL", 256, 65)] {
        let query =
            format!("SELECT {function}(CAST(1.234567890123 AS DECIMAL({precision},12)),-100)");
        let error = session.execute(&query, &[], false).unwrap_err();
        assert_eq!((error.code, error.state), (1690, "22001"), "{query}");
        assert_eq!(
            error.message,
            format!(
                "data out of range: data type decimal{bits}, {}(decimal{bits}({precision},12),-100)",
                function.to_ascii_lowercase()
            )
        );
    }

    sql(
        &mut session,
        "CREATE TABLE math_scales(value DOUBLE,digits INT)",
    );
    sql(&mut session, "INSERT INTO math_scales VALUES(4.567,2)");
    for name in ["ceil", "ceiling", "floor", "truncate"] {
        for query in [
            format!("SELECT {name}(value,digits) FROM math_scales"),
            format!("SELECT {name}(1,NULL)"),
        ] {
            let error = session.execute(&query, &[], false).unwrap_err();
            assert_eq!((error.code, error.state), (20203, "HY000"), "{query}");
            let diagnostic_name = if name == "ceiling" { "ceil" } else { name };
            assert_eq!(
                error.message,
                format!(
                    "invalid argument the second argument of the {diagnostic_name}, bad value not const"
                ),
                "{query}"
            );
        }
    }
}

#[test]
fn scalar_math_diagnostics_and_uint_float_assignment_match_mo() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    sql(
        &mut session,
        "CREATE TABLE math_types(d DATE,dt DATETIME,ts TIMESTAMP,n DECIMAL(38,2))",
    );
    for (query, message) in [
        (
            "SELECT LOG(d) FROM math_types",
            "invalid argument function log, bad value [DATE]",
        ),
        (
            "SELECT LOG(n,d) FROM math_types",
            "invalid argument function log, bad value [DECIMAL128 DATE]",
        ),
        (
            "SELECT SIN(dt) FROM math_types",
            "invalid argument function sin, bad value [DATETIME]",
        ),
        (
            "SELECT SINH(ts) FROM math_types",
            "invalid argument function sinh, bad value [TIMESTAMP]",
        ),
        (
            "SELECT SIN(TRUE)",
            "invalid argument function sin, bad value [BOOL]",
        ),
        (
            "SELECT EXP(3728193)",
            "data out of range: data type float64, DOUBLE value is out of range in 'exp(3.728193e+06)'",
        ),
        (
            "SELECT EXP(1000000)",
            "data out of range: data type float64, DOUBLE value is out of range in 'exp(1e+06)'",
        ),
        (
            "SELECT SINH(13413)",
            "data out of range: data type float64, DOUBLE value is out of range in 'sinh(13413)'",
        ),
        (
            "SELECT SINH(-3114)",
            "data out of range: data type float64, DOUBLE value is out of range in 'sinh(-3114)'",
        ),
        (
            "SELECT SINH(0.745e5)",
            "data out of range: data type float64, DOUBLE value is out of range in 'sinh(74500)'",
        ),
    ] {
        let error = session.execute(query, &[], false).unwrap_err();
        let expected = if message.starts_with("data out of range") {
            (1690, "22001")
        } else {
            (20203, "HY000")
        };
        assert_eq!((error.code, error.state), expected, "{query}");
        assert_eq!(error.message, message, "{query}");
    }
    sql(&mut session, "CREATE TABLE uint_floats(a DOUBLE)");
    sql(
        &mut session,
        "INSERT INTO uint_floats SELECT CEILING(18446744073709551615)",
    );
    sql(
        &mut session,
        "INSERT INTO uint_floats SELECT FLOOR(18446744073709551615)",
    );
    assert_eq!(
        sql(&mut session, "SELECT a FROM uint_floats").rows,
        vec![vec![Cell::Float(u64::MAX as f64)]; 2]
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
            "SELECT FLOOR(' 12 ')",
            "strconv.ParseFloat: parsing \" 12 \": invalid syntax",
        ),
    ] {
        assert_eq!(
            session.execute(query, &[], false).unwrap_err().message,
            message
        );
    }
    assert_eq!(
        sql(
            &mut session,
            "SELECT FLOOR('2.5'),COT(0),CEIL(1,2),CEIL(1.2),CEIL('0x1p2'),FLOOR('1_2.5'),CEIL('0x1p-1075')"
        )
        .rows,
        vec![vec![
            Cell::Float(2.),
            Cell::Null,
            Cell::Int(1),
            Cell::Decimal("2".into()),
            Cell::Float(4.),
            Cell::Float(12.),
            Cell::Float(0.),
        ]]
    );
    for (query, message) in [
        (
            "SELECT CEIL('1__2')",
            "strconv.ParseFloat: parsing \"1__2\": invalid syntax",
        ),
        (
            "SELECT CEIL('0x1')",
            "strconv.ParseFloat: parsing \"0x1\": invalid syntax",
        ),
        (
            "SELECT CEIL('0x1p1024')",
            "strconv.ParseFloat: parsing \"0x1p1024\": value out of range",
        ),
    ] {
        assert_eq!(
            session.execute(query, &[], false).unwrap_err().message,
            message
        );
    }
    for query in [
        "SELECT POWER(-1,CAST(0.5 AS DOUBLE))",
        "SELECT FLOOR(1 TO DAY)",
        "SELECT SIN(TRUE)",
        "SELECT SIN(1,2)",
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
    for ddl in [
        "CREATE VIEW mv AS SELECT SIN(d) FROM numbers",
        "CREATE VIEW mv AS SELECT CEIL(d) FROM numbers",
        "CREATE VIEW mv AS SELECT ROUND(id) FROM numbers",
    ] {
        crate::common::check_view(&mut session, ddl);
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
    assert_eq!(result.columns[1].name, "ABS(-100) != ABS(100)");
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
            "boolean"
        );
        let error = session
            .execute("SELECT ABS(predicate) FROM number_comparison", &[], false)
            .unwrap_err();
        assert_eq!((error.code, error.state), (20203, "HY000"));
        assert_eq!(
            error.message,
            "invalid argument function abs, bad value [BOOL]"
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
    let decimal_text = sql(
        &mut session,
        "SELECT CAST(7 AS DECIMAL(5,2))%'2',CAST(7.5 AS DECIMAL(65,1))%'2',CAST(7.5 AS DECIMAL(65,1))/'2'",
    );
    assert_eq!(
        decimal_text.rows,
        vec![vec![
            Cell::Float(1.0),
            Cell::Decimal("1.5".into()),
            Cell::Decimal("3.7500000".into()),
        ]]
    );
    assert_eq!(decimal_text.columns[0].kind, "float");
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
    for query in ["SELECT '7'%'2'", "SELECT TRUE%'2'"] {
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
