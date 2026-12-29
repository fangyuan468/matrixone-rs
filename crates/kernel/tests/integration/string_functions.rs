use crate::common::{Fixture, sql};
use mors_kernel::engine::Cell;

#[test]
fn in_predicates_keep_boolean_type_in_views_after_reopen() {
    let mut fixture = Fixture::new();
    let mut session = fixture.session();
    for (query, heading, expected) in [
        (
            "SELECT '1' IN ('1', SUBSTRING(-9223372036854775809, 1))",
            "1 in (1, substring(-9223372036854775809, 1))",
            Cell::Int(1),
        ),
        (
            "SELECT '1' IN ('1', MID(-9223372036854775809, 1))",
            "1 in (1, MID(-9223372036854775809, 1))",
            Cell::Int(1),
        ),
        (
            "SELECT 'A' NOT IN ('B', SUBSTRING('A',1))",
            "A not in (B, substring(A, 1))",
            Cell::Int(0),
        ),
        (
            "SELECT (1,2) IN ((1,2),(2,3))",
            "(1, 2) in ((1, 2), (2, 3))",
            Cell::Int(1),
        ),
        ("SELECT 'it''s' IN ('A')", "it's in (A)", Cell::Int(0)),
        ("SELECT 1 IN (2,NULL)", "1 in (2, null)", Cell::Null),
    ] {
        let result = sql(&mut session, query);
        assert_eq!(result.rows, vec![vec![expected]]);
        assert_eq!(result.columns[0].kind, "boolean");
        assert_eq!(result.columns[0].name, heading);
    }
    assert_eq!(
        sql(&mut session, "SELECT ((1 IN (1))) AS explicit_name").columns[0].name,
        "explicit_name"
    );
    let result = session
        .execute(
            "SELECT ? IN (?,?)",
            &[Cell::Int(2), Cell::Int(1), Cell::Int(2)],
            false,
        )
        .unwrap();
    assert_eq!(result.rows, vec![vec![Cell::Int(1)]]);
    assert_eq!(result.columns[0].kind, "boolean");
    for query in [
        "CREATE TABLE t(id INT PRIMARY KEY)",
        "CREATE TABLE u(id INT PRIMARY KEY)",
        "INSERT INTO t VALUES(1),(2)",
        "INSERT INTO u VALUES(1)",
        "CREATE VIEW v AS SELECT id IN (1) AS predicate FROM t",
        "CREATE VIEW nested_v AS SELECT (id IN (1))+1 AS value FROM t",
    ] {
        sql(&mut session, query);
    }
    for query in [
        "SELECT id IN (1) FROM t ORDER BY id",
        "SELECT t.id IN (u.id) FROM t JOIN u ON t.id=u.id",
        "SELECT id IN (1) FROM t GROUP BY id ORDER BY id",
    ] {
        assert_eq!(sql(&mut session, query).columns[0].kind, "boolean");
    }
    let stored = sql(&mut session, "SELECT predicate FROM v");
    assert_eq!(stored.columns[0].kind, "boolean");
    assert_eq!(stored.rows, vec![vec![Cell::Int(1)], vec![Cell::Int(0)]]);
    assert_eq!(
        sql(&mut session, "SELECT value FROM nested_v").rows,
        vec![vec![Cell::Int(2)], vec![Cell::Int(1)]]
    );
    drop(session);
    fixture.engine.take();
    fixture.engine = Some(mors_kernel::engine::Engine::open(&fixture.path).unwrap());
    let mut session = fixture.session();
    assert_eq!(
        sql(&mut session, "SELECT predicate FROM v").columns[0].kind,
        "boolean"
    );
    let error = session
        .execute("SELECT ABS(predicate) FROM v", &[], false)
        .unwrap_err();
    assert_eq!((error.code, error.state), (20203, "HY000"));
    assert_eq!(
        error.message,
        "invalid argument function abs, bad value [BOOL]"
    );
    assert_eq!(
        sql(&mut session, "SELECT value FROM nested_v").rows,
        vec![vec![Cell::Int(2)], vec![Cell::Int(1)]]
    );
    assert_eq!(
        sql(&mut session, "SELECT id IN (1) FROM t").columns[0].kind,
        "boolean"
    );
}

#[test]
fn compiled_scalar_in_lists_preserve_null_and_negation_semantics() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    for statement in [
        "CREATE TABLE compiled_in(id INT PRIMARY KEY,shipmode VARCHAR(10),amount DECIMAL(12,2))",
        "INSERT INTO compiled_in VALUES(1,'FOB',12.50),(2,'TRUCK',20.00),(3,'MAIL',NULL),(4,NULL,30.00)",
    ] {
        sql(&mut session, statement);
    }
    for (query, expected) in [
        (
            "SELECT id FROM compiled_in WHERE shipmode IN ('FOB','TRUCK') ORDER BY id",
            vec![vec![Cell::Int(1)], vec![Cell::Int(2)]],
        ),
        (
            "SELECT id FROM compiled_in WHERE shipmode NOT IN ('FOB','TRUCK') ORDER BY id",
            vec![vec![Cell::Int(3)]],
        ),
        (
            "SELECT id FROM compiled_in WHERE shipmode IN ('FOB',NULL) ORDER BY id",
            vec![vec![Cell::Int(1)]],
        ),
        (
            "SELECT id FROM compiled_in WHERE shipmode NOT IN ('FOB',NULL) ORDER BY id",
            vec![],
        ),
        (
            "SELECT id FROM compiled_in WHERE amount IN (12.50,20.00) ORDER BY id",
            vec![vec![Cell::Int(1)], vec![Cell::Int(2)]],
        ),
        (
            "SELECT id FROM compiled_in WHERE (id,amount) IN ((1,12.50)) ORDER BY id",
            vec![vec![Cell::Int(1)]],
        ),
    ] {
        assert_eq!(sql(&mut session, query).rows, expected, "{query}");
    }
}

#[test]
fn length_dependencies_bind_conditionless_joins_and_qualify_group_diagnostics() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    for statement in [
        "CREATE TABLE first_row(a INT, b VARCHAR(8))",
        "CREATE TABLE second_row(b VARCHAR(8))",
        "CREATE TABLE third_row(c INT)",
        "INSERT first_row VALUES(1,'ab')",
        "INSERT second_row VALUES('cd'),('e')",
        "INSERT third_row VALUES(2),(3)",
    ] {
        sql(&mut session, statement);
    }
    assert_eq!(sql(&mut session, "SELECT a,c FROM first_row JOIN second_row JOIN third_row ON LENGTH(first_row.b)=LENGTH(second_row.b) ORDER BY c").rows,
        vec![vec![Cell::Int(1),Cell::Int(2)],vec![Cell::Int(1),Cell::Int(3)]]);
    for qualifier in ["first_row", "f"] {
        let from = if qualifier == "f" {
            "first_row AS f"
        } else {
            "first_row"
        };
        let error = session
            .execute(
                &format!(
                    "SELECT a,CONCAT_WS(',',a,' ',a) AS c FROM {from} HAVING LENGTH(REVERSE(c))>0"
                ),
                &[],
                false,
            )
            .unwrap_err();
        assert_eq!(
            error.message,
            format!(
                "SQL syntax error: column \"{qualifier}.a\" must appear in the GROUP BY clause or be used in an aggregate function"
            )
        );
    }
    assert!(
        session
            .execute("SELECT a FROM first_row LEFT JOIN second_row", &[], false)
            .is_err()
    );
    // INSERT IGNORE shares the optional-INTO executor used by plain INSERT.
    sql(&mut session, "INSERT IGNORE first_row VALUES(2,'x')");
    assert_eq!(
        sql(&mut session, "SELECT a,b FROM first_row ORDER BY a").rows,
        vec![
            vec![Cell::Int(1), Cell::Text("ab".into())],
            vec![Cell::Int(2), Cell::Text("x".into())],
        ]
    );
}

#[test]
fn substring_alias_grammar_preserves_values_and_cast_headings() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    let result = sql(
        &mut session,
        "SELECT MID('你好abc' FROM -4 FOR 2), SUBSTR('abcdef' FROM 2 FOR 3), SUBSTRING('abc',CAST(2 AS UNSIGNED INT)), '1' IN ('1',SUBSTRING(-9223372036854775809,1)), NULL IN (1,NULL)",
    );
    assert_eq!(
        result.rows,
        vec![vec![
            Cell::Text("好a".into()),
            Cell::Text("bcd".into()),
            Cell::Text("bc".into()),
            Cell::Int(1),
            Cell::Null
        ]]
    );
    assert_eq!(
        result.columns[2].name,
        "substring(abc, cast(2 as int unsigned))"
    );
    let prepared = session
        .execute(
            "SELECT MID('abcdef' FROM ? FOR ?)",
            &[Cell::Int(2), Cell::Int(3)],
            false,
        )
        .unwrap();
    assert_eq!(prepared.rows, vec![vec![Cell::Text("bcd".into())]]);
    for malformed in ["SELECT MID('abc' FROM)", "SELECT MID('abc' FOR 2)"] {
        assert!(
            session.execute(malformed, &[], false).is_err(),
            "{malformed}"
        );
    }
}

#[test]
fn string_numeric_assignment_to_bigint_shares_checked_casts_and_atomicity() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    sql(
        &mut session,
        "CREATE TABLE numbers(id INT PRIMARY KEY,n BIGINT)",
    );
    sql(
        &mut session,
        "INSERT numbers VALUES(1,'  +222 '),(2,'0x7fffffffffffffff'),(3,NULL)",
    );
    let expected = vec![
        vec![Cell::Int(1), Cell::Text("222.0".into())],
        vec![
            Cell::Int(2),
            Cell::Text("9,223,372,036,854,775,807.0".into()),
        ],
        vec![Cell::Int(3), Cell::Null],
    ];
    assert_eq!(
        sql(
            &mut session,
            "SELECT id,FORMAT(n,1) FROM numbers ORDER BY id"
        )
        .rows,
        expected
    );
    for query in [
        "INSERT numbers VALUES(4,'9'),(5,'9223372036854775808')",
        "UPDATE numbers SET n='12x' WHERE id=1",
    ] {
        assert!(session.execute(query, &[], false).is_err(), "{query}");
        assert_eq!(
            sql(
                &mut session,
                "SELECT id,FORMAT(n,1) FROM numbers ORDER BY id"
            )
            .rows,
            expected
        );
    }
    session
        .execute(
            "UPDATE numbers SET n=? WHERE id=1",
            &[Cell::Text("-42".into())],
            false,
        )
        .unwrap();
    assert_eq!(
        sql(&mut session, "SELECT FORMAT(n,0) FROM numbers WHERE id=1").rows,
        vec![vec![Cell::Text("-42".into())]]
    );
}

#[test]
fn format_uses_pinned_mo_locale_rounding_null_and_resource_rules() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    let result = sql(
        &mut session,
        "SELECT FORMAT(-12.345,2),FORMAT(1.99,0),FORMAT('1.234.5',2,'be_BY'),FORMAT('x',2,'be_BY'),FORMAT('1.25e3',1,'de_CH'),FORMAT('+12',2),FORMAT(19999999.999999999,4),FORMAT(12345.6,2,NULL),FORMAT(NULL,2),FORMAT(2,NULL)",
    );
    assert_eq!(
        result.rows,
        vec![vec![
            Cell::Text("12.35".into()),
            Cell::Text("1".into()),
            Cell::Text("1,23".into()),
            Cell::Text("0.00".into()),
            Cell::Text("1'250.0".into()),
            Cell::Text("0.00".into()),
            Cell::Text("20,000,000.0000".into()),
            Cell::Text("12,345.60".into()),
            Cell::Null,
            Cell::Null
        ]]
    );
    assert!(result.columns.iter().all(|column| column.kind == "varchar"));
    assert_eq!(
        session
            .execute(
                "SELECT FORMAT(?,2,'bg_BG')",
                &[Cell::Decimal("12345.67".into())],
                false
            )
            .unwrap()
            .rows,
        vec![vec![Cell::Text("12 345,67".into())]]
    );
    crate::common::check_view(
        &mut session,
        "CREATE VIEW formatted AS SELECT FORMAT(1,2) AS f",
    );
    for query in [
        "SELECT FORMAT(1,4194304)",
        "SELECT FORMAT(1,'999999999999999999999999')",
        "SELECT FORMAT(DATE '2024-01-01',2)",
        "SELECT FORMAT(1)",
    ] {
        assert!(session.execute(query, &[], false).is_err(), "{query}");
    }
}

#[test]
fn string_arguments_share_exact_numeric_and_temporal_formatting() {
    let fixture = Fixture::new();
    let mut s = fixture.session();
    assert_eq!(sql(&mut s,"SELECT CAST(SPACE(2.5) AS TEXT),CONCAT(CAST(SPACE(2.5) AS VARCHAR(2)),''),TRIM(SPACE(2.5)),SUBSTRING(SPACE(2.5) FROM 1)").rows,
        vec![vec![Cell::Text("  ".into()),Cell::Text("  ".into()),Cell::Text("".into()),Cell::Text("  ".into())]]);
    sql(&mut s, "SET time_zone='+08:00'");
    sql(
        &mut s,
        "CREATE TABLE typed(f FLOAT,n DECIMAL(20,4),d DATETIME(3),t TIME(2),ts TIMESTAMP(3))",
    );
    sql(
        &mut s,
        "INSERT INTO typed VALUES(1.25,1.23,'2024-02-29 12:34:56.123','01:02:03.12','2024-02-29 12:34:56.123')",
    );
    assert_eq!(sql(&mut s,"SELECT CONCAT(f,'/',n),SUBSTRING(d,1,10),CHAR_LENGTH(t),CONCAT(ts,''),TRIM(1 FROM 11.211) FROM typed").rows,
        vec![vec![Cell::Text("1.25/1.2300".into()),Cell::Text("2024-02-29".into()),Cell::UInt(11),Cell::Text("2024-02-29 12:34:56.123".into()),Cell::Text(".2".into())]]);
    assert_eq!(sql(&mut s,"SELECT CONCAT(999999999999999999.1200,'!'),REVERSE(123.5),UPPER(1.2300),LENGTH(1.5),CAST(X'ff' AS TEXT)+'a',IFNULL(CAST(X'ff' AS TEXT),'')").rows,
        vec![vec![Cell::Text("999999999999999999.1200!".into()),Cell::Text("5.321".into()),Cell::Text("1.2300".into()),Cell::Int(3),Cell::Binary(vec![255,b'a']),Cell::Binary(vec![255])]]);
    for query in [
        "SELECT CONCAT(0.1+0.2,'')",
        "SELECT TRIM(0.1+0.2)",
        "SELECT SUBSTRING(0.1+0.2 FROM 1)",
    ] {
        assert_eq!(
            sql(&mut s, query).rows,
            vec![vec![Cell::Text("0.3".into())]],
            "{query}"
        );
    }
    sql(&mut s, "SET @s=CONCAT(0.1+0.2,'')");
    sql(&mut s, "PREPARE read_s FROM 'SELECT CAST(? AS VARCHAR(8))'");
    assert_eq!(
        sql(&mut s, "EXECUTE read_s USING @s").rows,
        vec![vec![Cell::Text("0.3".into())]]
    );
}

#[test]
fn binary_scalar_and_expansion_predicates_preserve_bytes_and_checked_conversions() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    assert_eq!(
        sql(&mut session, "SELECT repeat(group_concat('a','b'),2)").columns[0].name,
        "repeat(group_concat(a, b, ,), 2)"
    );
    let result = sql(
        &mut session,
        "SELECT BINARY(X'00ff80'), LPAD(BINARY('你'),3,'好'), RPAD(BINARY('a'),4,'b'), NULL IS TRUE, NULL IS NOT FALSE, '1.1' IS NOT FALSE, 0b101 ^ 3, -1 ^ 1, 1 IN ('1','2')",
    );
    assert_eq!(
        result.rows,
        vec![vec![
            Cell::Binary(vec![0, 255, 128]),
            Cell::Text("好好你".into()),
            Cell::Text("abbb".into()),
            Cell::Int(0),
            Cell::Int(1),
            Cell::Int(1),
            Cell::Int(6),
            Cell::Int(-2),
            Cell::Int(1)
        ]]
    );
    assert_eq!(result.columns[0].kind, "binary");
    assert_eq!(
        sql(&mut session, "SELECT X'ff' ^ 1").rows,
        vec![vec![Cell::Int(254)]]
    );
    assert_eq!(
        session
            .execute("SELECT BINARY(?)", &[Cell::Binary(vec![0, 255])], false)
            .unwrap()
            .rows,
        vec![vec![Cell::Binary(vec![0, 255])]]
    );
    assert_eq!(
        sql(&mut session, "SELECT LPAD(BINARY(X'ff'),2,'a')").rows,
        vec![vec![Cell::Text("a�".into())]]
    );
    for ddl in [
        "CREATE VIEW bv AS SELECT BINARY('a') AS a",
        "CREATE VIEW bv AS SELECT 1='1' AS a",
    ] {
        crate::common::check_view(&mut session, ddl);
    }
    {
        let text = "SELECT X'ffffffffffffffff' ^ 1";
        assert!(
            session.execute(text, &[], false).is_err(),
            "accepted {text}"
        );
    }
    for text in [
        "SELECT 0 IN (0b111,RPAD(1.0,20,1),32767.1)",
        "SELECT RPAD(1.0,20,1)=('4(')^0.1",
    ] {
        let error = session.execute(text, &[], false).unwrap_err();
        assert_eq!(error.code, 20203, "{text}: {error:?}");
        assert!(
            error
                .message
                .starts_with("invalid argument cast to int, bad value 1.0"),
            "{error:?}"
        );
    }
}

#[test]
fn date_conversion_dependencies_validate_calendar_and_preserve_unix_precision_and_zone() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    let reply = sql(
        &mut session,
        "SELECT TO_DATE('2024-2-29','%Y-%m-%d'), STR_TO_DATE('2023-02-29','%Y-%m-%d'), TO_DATE(SPACE(2),'1'), STR_TO_DATE('12:34:56.1234567','%h:%i:%s.%f'), STR_TO_DATE('12:34 PM','%h:%i %p'), STR_TO_DATE('12:34 AM','%h:%i %p'), STR_TO_DATE('2024-February-29 23:59:58.1 trailing','%Y-%M-%d %H:%i:%s.%f')",
    );
    assert_eq!(
        reply.rows,
        vec![vec![
            Cell::Date("2024-02-29".into()),
            Cell::Null,
            Cell::Null,
            Cell::Time(2_096_123_456),
            Cell::Time(45_240_000_000),
            Cell::Time(2_040_000_000),
            Cell::DateTime("2024-02-29 23:59:58.100000".into())
        ]]
    );
    assert_eq!(reply.columns[0].kind, "date");
    assert_eq!(reply.columns[3].kind, "time");
    assert_eq!(reply.columns[6].kind, "datetime");
    assert_eq!(
        sql(&mut session, "SELECT STR_TO_DATE('1 12:34:56 PM','%H %T %p'),STR_TO_DATE('12:34:56 PM','%r'),STR_TO_DATE('12:34','%r')").rows,
        vec![vec![Cell::Null,Cell::Time(45_296_000_000),Cell::Time(2_040_000_000)]]
    );
    assert_eq!(sql(&mut session,"SELECT FROM_UNIXTIME(-1), FROM_UNIXTIME(32536771200), FROM_UNIXTIME(0), FROM_UNIXTIME(1.123456789), YEAR(FROM_UNIXTIME(0)), STR_TO_DATE('10 PM','%H %p')").rows,
        vec![vec![Cell::Null,Cell::Null,Cell::DateTime("1970-01-01 00:00:00.000000".into()),Cell::DateTime("1970-01-01 00:00:01.123457".into()),Cell::Int(1970),Cell::Null]]);
    let reply = sql(
        &mut session,
        "SELECT FROM_UNIXTIME(0,'%Y-%m-%d %H:%i:%s.%f'), FROM_UNIXTIME(1.9999995,'%Y-%m-%d %H:%i:%s.%f'), FROM_UNIXTIME(0,NULL), FROM_UNIXTIME(2147483647.9999999), FROM_UNIXTIME(32536771199.9999999), UNIX_TIMESTAMP(FROM_UNIXTIME(2147483647)), FROM_UNIXTIME(99999999999999999999999999999999999999999999999999999999999999999)",
    );
    assert_eq!(reply.columns[0].kind, "varchar");
    assert_eq!(
        reply.rows,
        vec![vec![
            Cell::Text("1970-01-01 00:00:00.000000".into()),
            Cell::Text("1970-01-01 00:00:02.000000".into()),
            Cell::Null,
            Cell::DateTime("2038-01-19 03:14:08.000000".into()),
            Cell::Null,
            Cell::Int(2147483647),
            Cell::Null,
        ]]
    );
    sql(&mut session, "SET time_zone='+08:00'");
    assert_eq!(
        sql(
            &mut session,
            "SELECT REPEAT(FROM_UNIXTIME(0),1), FROM_UNIXTIME(32536771198.999999999999999999)"
        )
        .rows,
        vec![vec![
            Cell::Text("1970-01-01 08:00:00".into()),
            Cell::DateTime("3001-01-19 07:59:59.000000".into())
        ]]
    );
    crate::common::check_view(
        &mut session,
        "CREATE VIEW dv AS SELECT FROM_UNIXTIME(0) AS d",
    );
    for text in ["SELECT FROM_UNIXTIME('1')", "SET @v=FROM_UNIXTIME('1')"] {
        assert!(
            session.execute(text, &[], false).is_err(),
            "accepted {text}"
        );
    }
}

#[test]
fn date_format_week_modes_and_from_unixtime_format_share_mo_rules() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    assert_eq!(
        sql(
            &mut session,
            "SELECT DATE_FORMAT('2012-12-21 23:12:34.123456', '%b %M %m %c %D %d %e %j %k %h %i %p %r %T %s %f %U %u %V %v %a %W %w %X %x %Y %y %%')",
        )
        .rows,
        vec![vec![Cell::Text(
            "Dec December 12 12 21st 21 21 356 23 11 12 PM 11:12:34 PM 23:12:34 34 123456 51 51 51 51 Fri Friday 5 2012 2012 2012 12 %"
                .into(),
        )]],
    );
    assert_eq!(
        sql(
            &mut session,
            "SELECT DATE_FORMAT('0001-01-01 00:00:00.123456','%U %u %V %v %X %x'), DATE_FORMAT('1999-01-01','%U %u %V %v %X %x'), DATE_FORMAT('2000-01-01','%U %u %V %v %X %x')",
        )
        .rows,
        vec![vec![
            Cell::Text("00 01 53 01 0000 0001".into()),
            Cell::Text("00 00 52 53 1998 1998".into()),
            Cell::Text("00 00 52 52 1999 1999".into()),
        ]],
    );
    assert_eq!(
        sql(
            &mut session,
            "SELECT DATE_FORMAT(FROM_UNIXTIME(0),'%U %u %V %v %X %x'), FROM_UNIXTIME(0,'%U %u %V %v %X %x')",
        )
        .rows,
        vec![vec![
            Cell::Text("00 01 52 01 1969 1970".into()),
            Cell::Text("00 01 52 01 1969 1970".into()),
        ]],
    );
    assert_eq!(
        sql(
            &mut session,
            "SELECT DATE_FORMAT('1997-01-02',CONCAT('%M %W %D','%Y %y %m %d %h %i %s %w')), FROM_UNIXTIME(0,CONCAT('%Y','-%m'))",
        )
        .rows,
        vec![vec![
            Cell::Text("January Thursday 2nd1997 97 01 02 12 00 00 4".into()),
            Cell::Text("1970-01".into()),
        ]],
    );
    let error = session
        .execute("SELECT DATE_FORMAT(19980021000000,'%Y')", &[], false)
        .unwrap_err();
    assert_eq!(error.code, 20203);
    assert_eq!(
        error.message,
        "invalid argument function date_format, bad value [BIGINT VARCHAR]"
    );

    sql(
        &mut session,
        "CREATE TABLE temporal_formats(epoch INT, fmt VARCHAR(32))",
    );
    sql(
        &mut session,
        "INSERT INTO temporal_formats VALUES (0,'%Y'),(1,'%d-%m-%Y'),(-1,'%Y')",
    );
    assert_eq!(
        sql(
            &mut session,
            "SELECT epoch, IF(epoch<0,'-',FROM_UNIXTIME(epoch,'%d-%m-%Y')) FROM temporal_formats ORDER BY epoch",
        )
        .rows,
        vec![
            vec![Cell::Int(-1), Cell::Text("-".into())],
            vec![Cell::Int(0), Cell::Text("01-01-1970".into())],
            vec![Cell::Int(1), Cell::Text("01-01-1970".into())],
        ],
    );
    sql(&mut session, "SET @epoch=1, @format='%Y-%m-%d'");
    sql(
        &mut session,
        "PREPARE formatted_epoch FROM 'SELECT FROM_UNIXTIME(?,?)'",
    );
    assert_eq!(
        sql(&mut session, "EXECUTE formatted_epoch USING @epoch,@format").rows,
        vec![vec![Cell::Text("1970-01-01".into())]],
    );
    for statement in [
        "SELECT FROM_UNIXTIME(epoch,fmt) FROM temporal_formats",
        "SELECT DATE_FORMAT(FROM_UNIXTIME(epoch),fmt) FROM temporal_formats",
    ] {
        let error = session.execute(statement, &[], false).unwrap_err();
        assert_eq!(error.code, 20203, "{statement}: {error:?}");
        assert!(
            error.message.ends_with("bad value not constant"),
            "{error:?}"
        );
    }
}

#[test]
fn temporal_interval_functions_share_units_normalization_and_differences() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    let reply = sql(
        &mut session,
        "SELECT TIMESTAMPADD(MICROSECOND,1,'2024-12-20 10:30:45'), TIMESTAMPADD(SECOND,1,'2024-12-20'), DATE_ADD('1997-12-31 23:59:59',INTERVAL '1:1' MINUTE_SECOND), DATE_SUB('1998-01-01 00:00:00.000001',INTERVAL '1.000002' SECOND_MICROSECOND), ADDDATE(TIME'00:00:00',INTERVAL 1 HOUR)",
    );
    assert_eq!(
        reply.rows,
        vec![vec![
            Cell::Text("2024-12-20 10:30:45.000001".into()),
            Cell::Text("2024-12-20 00:00:01".into()),
            Cell::Text("1998-01-01 00:01:00".into()),
            Cell::Text("1997-12-31 23:59:58.999999".into()),
            Cell::Time(3_600_000_000),
        ]]
    );
    assert_eq!(reply.columns[4].scale, Some(0));
    assert_eq!(
        sql(
            &mut session,
            "SELECT DATE_ADD('1997-12-31 23:59:59',INTERVAL '1:1' HOUR_MINUTE), DATE_SUB('1998-01-01 00:00:00',INTERVAL '1 1:1' DAY_MINUTE), DATE_ADD('1997-12-31 23:59:59',INTERVAL '-1:1' HOUR_MINUTE), DATE_SUB('1998-01-01 00:00:00',INTERVAL '-1 1:1' DAY_MINUTE)",
        )
        .rows,
        vec![vec![
            Cell::Text("1998-01-01 01:00:59".into()),
            Cell::Text("1997-12-30 22:59:00".into()),
            Cell::Text("1997-12-31 22:58:59".into()),
            Cell::Text("1998-01-02 01:01:00".into()),
        ]]
    );
    assert_eq!(
        sql(
            &mut session,
            "SELECT DATE_ADD(DATE'2024-01-31',INTERVAL 1 MONTH), DATE_ADD(DATE'2024-01-31',INTERVAL 1 HOUR), DATE'2024-01-01'+INTERVAL 1 DAY, DATE_SUB(CAST('1000-01-01 01:00:00.000000' AS DATETIME(6)),INTERVAL 1.000009 SECOND)",
        )
        .rows,
        vec![vec![
            Cell::Date("2024-02-29".into()),
            Cell::DateTime("2024-01-31 01:00:00.000000".into()),
            Cell::Date("2024-01-02".into()),
            Cell::DateTime("1000-01-01 00:59:58.999991".into()),
        ]]
    );
    assert_eq!(
        sql(
            &mut session,
            "SELECT TIMESTAMPDIFF(DAY,'2024-01-31 23:59:59','2024-02-01 00:00:00'), TIMESTAMPDIFF(MONTH,'2024-01-31','2024-02-01'), TIMESTAMPDIFF(MICROSECOND,'2024-12-20 10:30:45.654321','2024-12-20 10:30:45.123456'), DATEDIFF('2024-02-01','2024-01-31'), TIMEDIFF('2024-01-01 00:00:00','2023-12-31 23:59:59.999999'), TIMEDIFF('01:00:00','00:59:59.999999')",
        )
        .rows,
        vec![vec![
            Cell::Int(0),
            Cell::Int(0),
            Cell::Int(-530_865),
            Cell::Int(1),
            Cell::Time(1),
            Cell::Time(1),
        ]]
    );
    assert_eq!(
        sql(
            &mut session,
            "SELECT DATE_ADD('1970-01-01',INTERVAL 1000000000000 DAY), DATE_ADD('00:00:00',INTERVAL 1 HOUR), DATE_ADD('2024-01-01',INTERVAL NULL SECOND)",
        )
        .rows,
        vec![vec![Cell::Null, Cell::Null, Cell::Null]]
    );
}

#[test]
fn temporal_interval_typed_values_preserve_zone_scale_and_statement_clock() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    sql(&mut session, "SET time_zone='+08:00'");
    sql(
        &mut session,
        "CREATE TABLE temporal_interval_values(d DATE, dt DATETIME(6), ts TIMESTAMP(6))",
    );
    sql(
        &mut session,
        "INSERT INTO temporal_interval_values VALUES('2024-01-31','2024-02-29 23:59:59.999999','2024-02-29 23:59:59.999999')",
    );
    let reply = sql(
        &mut session,
        "SELECT DATE_ADD(d,INTERVAL 1 DAY)-d, DATE_ADD(dt,INTERVAL 1 DAY)-DATE_ADD(dt,INTERVAL 1 HOUR), DATE_ADD(ts,INTERVAL 1 DAY), CAST(ts AS DATETIME(0)), DATE_ADD(CAST(dt AS DATETIME(0)),INTERVAL '0.000001' SECOND_MICROSECOND) FROM temporal_interval_values",
    );
    assert_eq!(
        reply.rows,
        vec![vec![
            Cell::Int(1),
            Cell::Int(82_800),
            Cell::Timestamp("2024-03-01 23:59:59.999999".into()),
            Cell::DateTime("2024-03-01 00:00:00.000000".into()),
            Cell::DateTime("2024-03-01 00:00:00.000001".into()),
        ]]
    );
    assert_eq!(reply.columns[2].scale, Some(6));
    assert_eq!(reply.columns[3].scale, Some(0));
    assert_eq!(reply.columns[4].scale, Some(6));
    let reply = sql(
        &mut session,
        "SELECT NOW(),NOW(),NOW(0),CURRENT_TIMESTAMP(3)",
    );
    assert_eq!(reply.rows[0][0], reply.rows[0][1]);
    assert_eq!(
        reply
            .columns
            .iter()
            .map(|column| column.scale)
            .collect::<Vec<_>>(),
        vec![Some(6), Some(6), Some(0), Some(3)]
    );
    sql(
        &mut session,
        "CREATE TABLE temporal_interval_clock(ts0 TIMESTAMP(0),ts3 TIMESTAMP(3))",
    );
    sql(
        &mut session,
        "INSERT INTO temporal_interval_clock VALUES(CURRENT_TIMESTAMP,CURRENT_TIMESTAMP)",
    );
    assert_eq!(
        sql(&mut session, "SELECT COUNT(*) FROM temporal_interval_clock").rows,
        vec![vec![Cell::Int(1)]]
    );

    sql(
        &mut session,
        "CREATE TABLE temporal_interval_groups(category VARCHAR(1),d DATE)",
    );
    sql(
        &mut session,
        "INSERT INTO temporal_interval_groups VALUES('A','2024-01-30'),('A','2024-01-31')",
    );
    assert_eq!(
        sql(
            &mut session,
            "SELECT category,TIMESTAMPADD(MONTH,1,MIN(d)),TIMESTAMPDIFF(DAY,MIN(TIMESTAMPADD(DAY,1,d)),MAX(TIMESTAMPADD(DAY,2,d))) FROM temporal_interval_groups GROUP BY category",
        )
        .rows,
        vec![vec![
            Cell::Text("A".into()),
            Cell::Date("2024-02-29".into()),
            Cell::Int(2),
        ]]
    );

    sql(
        &mut session,
        "CREATE TABLE temporal_interval_ddl(`DATE_ADD(a, INTERVAL 1 SECOND)` DATETIME(6) DEFAULT NULL,`DATE_SUB(a, INTERVAL 1 SECOND)` DATETIME(6) DEFAULT NULL,`DATE_ADD(CAST(a AS DATETIME), INTERVAL 1 SECOND)` DATETIME DEFAULT NULL,`DATE_SUB(CAST(a AS DATETIME), INTERVAL 1 SECOND)` DATETIME DEFAULT NULL,`DATE_ADD(CAST(a AS DATETIME), INTERVAL 1 MICROSECOND)` DATETIME(6) DEFAULT NULL,`DATE_SUB(CAST(a AS DATETIME), INTERVAL 1 MICROSECOND)` DATETIME(6) DEFAULT NULL)",
    );
    sql(
        &mut session,
        "ALTER TABLE temporal_interval_ddl RENAME COLUMN `DATE_ADD(a, INTERVAL 1 SECOND)` TO `renamed expression, (x)`",
    );
    sql(
        &mut session,
        "ALTER TABLE temporal_interval_ddl DROP COLUMN `renamed expression, (x)`",
    );
}

#[test]
fn expansion_dependencies_use_text_aliases_and_nested_scalar_operations() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    assert_eq!(
        sql(
            &mut session,
            "SELECT OCT(2.5),OCT(3.5),OCT(-2.5),OCT(CAST(2.5 AS DOUBLE))"
        )
        .rows,
        vec![vec![
            Cell::Decimal("2".into()),
            Cell::Decimal("4".into()),
            Cell::Decimal("1777777777777777777776".into()),
            Cell::Decimal("2".into())
        ]]
    );
    assert_eq!(
        sql(&mut session, "SELECT OCT(0.1+0.2)").rows,
        vec![vec![Cell::Decimal("0".into())]]
    );
    sql(&mut session, "SET @oct=OCT(0.1+0.2)");
    sql(
        &mut session,
        "PREPARE read_oct FROM 'SELECT CAST(? AS DECIMAL(38,0))'",
    );
    assert_eq!(
        sql(&mut session, "EXECUTE read_oct USING @oct").rows,
        vec![vec![Cell::Decimal("0".into())]]
    );
    sql(&mut session, "CREATE TABLE oct_values(n DECIMAL(38,1))");
    sql(
        &mut session,
        "INSERT INTO oct_values VALUES(2.5),(-2.5),(NULL)",
    );
    assert_eq!(
        sql(&mut session, "SELECT OCT(n) FROM oct_values").rows,
        vec![
            vec![Cell::Decimal("2".into())],
            vec![Cell::Decimal("1777777777777777777776".into())],
            vec![Cell::Null]
        ]
    );
    assert_eq!(
        sql(&mut session, "SELECT BINARY(''),BINARY(NULL)").rows,
        vec![vec![Cell::Binary(Vec::new()), Cell::Null]]
    );
    sql(
        &mut session,
        "CREATE TABLE texts(t TINYTEXT, m MEDIUMTEXT, l LONGTEXT, n TINYINT)",
    );
    sql(
        &mut session,
        "INSERT INTO texts VALUES (12,-23,18446744073709551615,'2')",
    );
    assert_eq!(
        sql(&mut session, "SELECT t,m,l,REPEAT(t,n) FROM texts").rows,
        vec![vec![
            Cell::Text("12".into()),
            Cell::Text("-23".into()),
            Cell::Text("18446744073709551615".into()),
            Cell::Text("1212".into())
        ]]
    );
    assert!(
        session
            .execute("INSERT INTO texts VALUES ('x','y','z','128')", &[], false)
            .is_err()
    );
    assert_eq!(
        sql(&mut session, "SELECT COUNT(*) FROM texts").rows,
        vec![vec![Cell::Int(1)]]
    );
    assert_eq!(sql(&mut session,"SELECT REPEAT(TRIM('  é  '),2), TRIM(LEADING 'ab' FROM 'ababxabab'), TRIM(TRAILING 'ab' FROM 'ababxabab'), TRIM(BOTH '' FROM ' x '), TRIM(NULL), TRIM(BOTH NULL FROM 'x'), REPEAT(SPLIT_PART('a::猫::z','::',2),2), SPLIT_PART('猫狗','',2), SPLIT_PART('a:b',':',3), REPEAT(OCT(100),2), OCT(-1)").rows,
        vec![vec![Cell::Text("éé".into()),Cell::Text("xabab".into()),Cell::Text("ababx".into()),Cell::Text(" x ".into()),Cell::Null,Cell::Null,Cell::Text("猫猫".into()),Cell::Text("狗".into()),Cell::Null,Cell::Text("144144".into()),Cell::Decimal("1777777777777777777777".into())]]);
    crate::common::check_view(
        &mut session,
        "CREATE VIEW trimmed AS SELECT TRIM(t) AS x FROM texts",
    );
    for text in [
        "SELECT SPLIT_PART('a',':',0)",
        "SELECT SPLIT_PART('a',':',-1)",
    ] {
        assert!(
            session.execute(text, &[], false).is_err(),
            "accepted {text}"
        );
    }
    assert_eq!(
        session
            .execute("SELECT REPEAT('a',missing)", &[], false)
            .unwrap_err()
            .message,
        "invalid input: column missing does not exist"
    );
}

#[test]
fn string_lengths_and_concatenation_work_in_scalar_grouped_and_write_paths() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    let result = sql(
        &mut session,
        "SELECT LENGTH('你好'), OCTET_LENGTH('é'), CHAR_LENGTH('你好'), LENGTHUTF8('é'), LENGTH(NULL), LENGTH(-12)",
    );
    assert_eq!(
        result.rows,
        vec![vec![
            Cell::Int(6),
            Cell::Int(2),
            Cell::UInt(2),
            Cell::UInt(1),
            Cell::Null,
            Cell::Int(3)
        ]]
    );
    assert_eq!(result.columns[0].kind, "int");
    assert_eq!(result.columns[2].kind, "uint64");
    assert_eq!(result.columns[0].name, "LENGTH(你好)");
    assert_eq!(result.columns[4].name, "LENGTH(null)");
    let mut nested = "'abc'".to_string();
    for _ in 0..20 {
        nested = format!("LENGTH({nested})");
    }
    assert_eq!(
        sql(&mut session, &format!("SELECT {nested}")).rows,
        vec![vec![Cell::Int(1)]]
    );
    for _ in 20..25 {
        nested = format!("LENGTH({nested})");
        if let Ok(reply) = session.execute(&format!("SELECT {nested}"), &[], false) {
            assert_eq!(reply.rows, vec![vec![Cell::Int(1)]]);
        }
    }
    for _ in 25..40 {
        nested = format!("LENGTH({nested})");
    }
    assert!(
        session
            .execute(&format!("SELECT {nested}"), &[], false)
            .is_err()
    );
    assert_eq!(
        sql(&mut session, "SELECT CONCAT('a',NULL), CONCAT_WS(':','',NULL,3), CONCAT_WS(',',NULL,NULL), CONCAT_WS(NULL,'a')").rows,
        vec![vec![Cell::Null, Cell::Text(":3".into()), Cell::Null, Cell::Null]]
    );
    assert_eq!(
        sql(&mut session, "SELECT LENGTH(CAST('2020-01-01' AS DATE))").rows,
        vec![vec![Cell::Int(10)]]
    );
    sql(
        &mut session,
        "CREATE TABLE t(id INT PRIMARY KEY, s VARCHAR(20))",
    );
    sql(
        &mut session,
        "INSERT INTO t VALUES(1,'你好'),(2,'é'),(3,NULL)",
    );
    assert_eq!(
        sql(
            &mut session,
            "SELECT CHAR_LENGTH(s),COUNT(*) FROM t GROUP BY CHAR_LENGTH(s) ORDER BY CHAR_LENGTH(s)"
        )
        .rows,
        vec![
            vec![Cell::Null, Cell::Int(1)],
            vec![Cell::UInt(1), Cell::Int(1)],
            vec![Cell::UInt(2), Cell::Int(1)]
        ]
    );
    sql(
        &mut session,
        "UPDATE t SET s=CONCAT(s,'!') WHERE LENGTH(s)>2",
    );
    assert_eq!(
        sql(&mut session, "SELECT s FROM t WHERE id=1").rows,
        vec![vec![Cell::Text("你好!".into())]]
    );
    let prepared = "SELECT LENGTH(?), CONCAT_WS('-', 'id', ?)";
    assert_eq!(session.execute(prepared, &[], true).unwrap().parameters, 2);
    assert_eq!(
        session
            .execute(prepared, &[Cell::Text("é".into()), Cell::Int(42)], false)
            .unwrap()
            .rows,
        vec![vec![Cell::Int(2), Cell::Text("id-42".into())]]
    );
}

#[test]
fn string_functions_bound_results_support_views_and_reject_unimplemented_conversions() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    sql(
        &mut session,
        "CREATE TABLE t(id INT PRIMARY KEY, s VARCHAR(65535))",
    );
    let value = "x".repeat(62_000);
    sql(&mut session, &format!("INSERT INTO t VALUES(1,'{value}')"));
    let expression = vec!["s"; 70].join(",");
    let error = session
        .execute(&format!("SELECT CONCAT({expression}) FROM t"), &[], false)
        .unwrap_err();
    assert_eq!(error.code, 1037);
    let expression = vec!["s"; 140].join("+");
    let error = session
        .execute(&format!("SELECT {expression} FROM t"), &[], false)
        .unwrap_err();
    assert!(error.message.contains("expression depth exceeds 128"));
    let mut parts = vec!["s".to_string(); 70];
    while parts.len() > 1 {
        parts = parts
            .chunks(2)
            .map(|pair| match pair {
                [left, right] => format!("({left}+{right})"),
                [only] => only.clone(),
                _ => unreachable!(),
            })
            .collect();
    }
    let expression = &parts[0];
    assert_eq!(
        session
            .execute(&format!("SELECT {expression} FROM t"), &[], false)
            .unwrap_err()
            .code,
        1037
    );
    for ddl in [
        "CREATE VIEW v1 AS SELECT LENGTH(s) AS n FROM t",
        "CREATE VIEW v2 AS SELECT id FROM t WHERE LENGTH(s)>0",
        "CREATE VIEW v3 AS SELECT id FROM t ORDER BY LENGTH(s)",
    ] {
        crate::common::check_view(&mut session, ddl);
    }
    for invalid in ["SELECT CONCAT('a')", "SELECT 1 LIMIT LENGTH()"] {
        assert!(session.execute(invalid, &[], false).is_err(), "{invalid}");
    }
    assert_eq!(
        sql(&mut session, "SELECT LENGTH(0.1+0.2)").rows,
        vec![vec![Cell::Int(3)]]
    );
    sql(&mut session, "CREATE VIEW v AS SELECT id FROM t");
    assert_eq!(
        sql(&mut session, "SELECT * FROM v").rows,
        vec![vec![Cell::Int(1)]]
    );
}

#[test]
fn string_transformations_follow_simple_unicode_and_work_in_queries_and_writes() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    let result = sql(
        &mut session,
        "SELECT LTRIM('  \t x'), RTRIM('x\t  '), REVERSE('你好é😀'), UPPER('straße ᾀ'), LOWER('İΣẞ'), TO_UPPER('ab'), UCASE('ab'), TO_LOWER('CD'), LCASE('CD')",
    );
    assert_eq!(
        result.rows,
        vec![vec![
            Cell::Text("\t x".into()),
            Cell::Text("x\t".into()),
            Cell::Text("😀é好你".into()),
            Cell::Text("STRAßE ᾈ".into()),
            Cell::Text("iσß".into()),
            Cell::Text("AB".into()),
            Cell::Text("AB".into()),
            Cell::Text("cd".into()),
            Cell::Text("cd".into()),
        ]]
    );
    assert_eq!(
        sql(&mut session, "SELECT LTRIM(NULL), RTRIM(NULL), REVERSE(NULL), UPPER(NULL), LOWER(NULL), REVERSE(-123)").rows,
        vec![vec![Cell::Null, Cell::Null, Cell::Null, Cell::Null, Cell::Null, Cell::Text("321-".into())]]
    );
    sql(
        &mut session,
        "CREATE TABLE t(id INT PRIMARY KEY,s VARCHAR(32))",
    );
    sql(
        &mut session,
        "INSERT INTO t VALUES(1,'  AbC  '),(2,'你好é'),(3,NULL)",
    );
    assert_eq!(
        sql(
            &mut session,
            "SELECT id FROM t WHERE UPPER(LTRIM(s))='ABC  '"
        )
        .rows,
        vec![vec![Cell::Int(1)]]
    );
    assert_eq!(
        sql(
            &mut session,
            "SELECT LOWER(s),COUNT(*) FROM t GROUP BY LOWER(s) ORDER BY LOWER(s)"
        )
        .rows,
        vec![
            vec![Cell::Null, Cell::Int(1)],
            vec![Cell::Text("  abc  ".into()), Cell::Int(1)],
            vec![Cell::Text("你好é".into()), Cell::Int(1)],
        ]
    );
    sql(&mut session, "BEGIN");
    sql(&mut session, "UPDATE t SET s=REVERSE(LTRIM(s)) WHERE id=1");
    assert_eq!(
        sql(&mut session, "SELECT s FROM t WHERE id=1").rows,
        vec![vec![Cell::Text("  CbA".into())]]
    );
    sql(&mut session, "ROLLBACK");
    assert_eq!(
        sql(&mut session, "SELECT s FROM t WHERE id=1").rows,
        vec![vec![Cell::Text("  AbC  ".into())]]
    );
    let statement = "SELECT UPPER(?),REVERSE(?)";
    assert_eq!(session.execute(statement, &[], true).unwrap().parameters, 2);
    assert_eq!(
        session
            .execute(
                statement,
                &[Cell::Text("straße".into()), Cell::Text("你好".into())],
                false
            )
            .unwrap()
            .rows,
        vec![vec![Cell::Text("STRAßE".into()), Cell::Text("好你".into())]]
    );
    for statement in ["SELECT REVERSE()", "SELECT LTRIM('a','b')"] {
        assert_eq!(
            session.execute(statement, &[], false).unwrap_err().code,
            20203
        );
    }
    for ddl in [
        "CREATE VIEW v AS SELECT UPPER(s) FROM t",
        "CREATE VIEW v AS SELECT id FROM t WHERE REVERSE(s)='x'",
    ] {
        crate::common::check_view(&mut session, ddl);
    }
    assert_eq!(
        sql(&mut session, "SELECT REVERSE(0.1+0.2)").rows,
        vec![vec![Cell::Text("3.0".into())]]
    );
}

#[test]
fn uppercase_expansion_respects_the_expression_result_budget() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    sql(&mut session, "CREATE TABLE t(s VARCHAR(65535))");
    let value = "ȿ".repeat(30_000);
    sql(&mut session, &format!("INSERT INTO t VALUES('{value}')"));
    let expression = vec!["s"; 48].join(",");
    let error = session
        .execute(
            &format!("SELECT UPPER(CONCAT({expression})) FROM t"),
            &[],
            false,
        )
        .unwrap_err();
    assert_eq!(error.code, 1037);
    assert_eq!(
        sql(&mut session, "SELECT LENGTH(s) FROM t").rows,
        vec![vec![Cell::Int(60_000)]]
    );
}

#[test]
fn string_slices_follow_unicode_positions_and_checked_index_conversions() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    assert_eq!(
        sql(&mut session, "SELECT substring('你好é😀',2,2),substr('你好é😀',-2),mid('你好é😀',-3,2),left('你好é😀',2),right('你好é😀',2)").rows,
        vec![vec![Cell::Text("好é".into()), Cell::Text("é😀".into()), Cell::Text("好é".into()), Cell::Text("你好".into()), Cell::Text("é😀".into())]]
    );
    let syntax = sql(
        &mut session,
        "SELECT substring('abcdef' FROM 2 FOR 3),substring('abcdef' FROM -2),substring('abcdef',3),substr('abcdef',3,2),mid('abcdef',3,2)",
    );
    assert_eq!(
        syntax.rows,
        vec![vec![
            Cell::Text("bcd".into()),
            Cell::Text("ef".into()),
            Cell::Text("cdef".into()),
            Cell::Text("cd".into()),
            Cell::Text("cd".into())
        ]]
    );
    assert_eq!(syntax.columns[0].name, "substring(abcdef, 2, 3)");
    assert_eq!(
        sql(&mut session, "SELECT substring('abc',0),substring('abc',-4),substring('abc',4),substring('abc',-3),substring('abc',-1),substring('abc',1,-1),left('abc',0),right('abc',-2),right('abc',99)").rows,
        vec![vec![Cell::Text("".into()), Cell::Text("".into()), Cell::Text("".into()), Cell::Text("abc".into()), Cell::Text("c".into()), Cell::Text("".into()), Cell::Text("".into()), Cell::Text("".into()), Cell::Text("abc".into())]]
    );
    assert_eq!(
        sql(&mut session, "SELECT substring('abc',-9223372036854775808),substring('abc',9223372036854775807,9223372036854775807),substring('abc',2,9223372036854775807)").rows,
        vec![vec![Cell::Text("".into()), Cell::Text("".into()), Cell::Text("bc".into())]]
    );
    assert_eq!(
        sql(&mut session, "SELECT substring('abcdef',' 2 ','3'),substring('abcdef',2.5,2.5),substring('abcdef','0x2',2),left(12345,2),right(12345,2)").rows,
        vec![vec![Cell::Text("bcd".into()), Cell::Text("cde".into()), Cell::Text("bc".into()), Cell::Text("12".into()), Cell::Text("45".into())]]
    );
    assert_eq!(
        sql(&mut session, "SELECT substring(NULL,1,1),substring('abc',NULL,1),substring('abc',1,NULL),left(NULL,1),right('abc',NULL)").rows,
        vec![vec![Cell::Null, Cell::Null, Cell::Null, Cell::Null, Cell::Null]]
    );
    for statement in [
        "SELECT substring('abc')",
        "SELECT mid('abc')",
        "SELECT left('abc')",
        "SELECT substring('abc','2.5')",
        "SELECT substring('abc','')",
        "SELECT substring(NULL,'bad')",
        "SELECT substring('abc',NULL,'bad')",
        "SELECT substring(NULL,1,'bad')",
        "SELECT right(NULL,'bad')",
    ] {
        assert_eq!(
            session.execute(statement, &[], false).unwrap_err().code,
            20203,
            "{statement}"
        );
    }
    assert_eq!(
        session
            .execute("SELECT substring('abc',18446744073709551615)", &[], false)
            .unwrap_err()
            .code,
        1690
    );
    assert_eq!(
        session
            .execute("SELECT substring(NULL,18446744073709551615)", &[], false)
            .unwrap_err()
            .code,
        1690
    );
    assert_eq!(
        sql(&mut session, "SELECT substring(123.5,2)").rows,
        vec![vec![Cell::Text("23.5".into())]]
    );
}

#[test]
fn string_slices_work_in_queries_writes_prepared_statements_and_persisted_views() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    sql(
        &mut session,
        "CREATE TABLE t(id INT PRIMARY KEY,s VARCHAR(32),n INT)",
    );
    sql(
        &mut session,
        "INSERT INTO t VALUES(1,'你好é😀',2),(2,'abcd',-2),(3,NULL,1)",
    );
    assert_eq!(
        sql(&mut session, "SELECT id FROM t WHERE substring(s,1,1)='你'").rows,
        vec![vec![Cell::Int(1)]]
    );
    assert_eq!(sql(&mut session, "SELECT substring(s,1,1),COUNT(*) FROM t GROUP BY substring(s,1,1) ORDER BY substring(s,1,1)").rows,
        vec![vec![Cell::Null, Cell::Int(1)], vec![Cell::Text("a".into()), Cell::Int(1)], vec![Cell::Text("你".into()), Cell::Int(1)]]);
    sql(&mut session, "BEGIN");
    sql(&mut session, "UPDATE t SET s=substring(s,2) WHERE id=2");
    assert_eq!(
        sql(&mut session, "SELECT s FROM t WHERE id=2").rows,
        vec![vec![Cell::Text("bcd".into())]]
    );
    sql(&mut session, "ROLLBACK");
    let statement = "SELECT substring(?,?,?),right(?,?)";
    assert_eq!(session.execute(statement, &[], true).unwrap().parameters, 5);
    assert_eq!(
        session
            .execute(
                statement,
                &[
                    Cell::Text("你好é".into()),
                    Cell::Int(2),
                    Cell::Int(1),
                    Cell::Text("abcd".into()),
                    Cell::Int(2)
                ],
                false
            )
            .unwrap()
            .rows,
        vec![vec![Cell::Text("好".into()), Cell::Text("cd".into())]]
    );
    for ddl in [
        "CREATE VIEW v AS SELECT substring(s,1,1) FROM t",
        "CREATE VIEW v AS SELECT id FROM t WHERE mid(s,1)='x'",
        "CREATE VIEW v AS SELECT left(s,1) FROM t",
    ] {
        crate::common::check_view(&mut session, ddl);
    }
}

#[test]
fn string_expansion_respects_character_byte_and_count_limits() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    assert_eq!(
        sql(&mut session, "SELECT LPAD('你好',5,'再见'),RPAD('你好',5,'再见'),LPAD('你好',1,'x'),RPAD('a',2,''),LPAD('a',1,''),LPAD('a',-1,'x')").rows,
        vec![vec![Cell::Text("再见再你好".into()), Cell::Text("你好再见再".into()), Cell::Text("你".into()), Cell::Text("".into()), Cell::Text("a".into()), Cell::Null]]
    );
    assert_eq!(
        sql(&mut session, "SELECT REPEAT('中',3),REPEAT('a',-1),REPEAT('',9223372036854775807),REPEAT('ab',32768),LENGTH(REPEAT('ab',32767)),LENGTH(LPAD('a',65535,'中')),LPAD('a',65536,'x')").rows,
        vec![vec![Cell::Text("中中中".into()), Cell::Text("".into()), Cell::Text("".into()), Cell::Null, Cell::Int(65534), Cell::Int(196603), Cell::Null]]
    );
    assert_eq!(
        sql(
            &mut session,
            "SELECT LPAD(12,2.5,7),REPEAT('a','0x3'),SPACE(-1),LENGTH(SPACE(8000)),SPACE(NULL)"
        )
        .rows,
        vec![vec![
            Cell::Text("712".into()),
            Cell::Text("aaa".into()),
            Cell::Text("".into()),
            Cell::Int(8000),
            Cell::Null
        ]]
    );
    for statement in ["SELECT LPAD(NULL,'bad','x')", "SELECT REPEAT(NULL,'bad')"] {
        assert_eq!(
            session.execute(statement, &[], false).unwrap_err().code,
            20203,
            "{statement}"
        );
    }
    for statement in ["SELECT SPACE(8001)", "SELECT SPACE(18446744073709551615)"] {
        assert_eq!(
            session.execute(statement, &[], false).unwrap_err().code,
            20301,
            "{statement}"
        );
    }
    for statement in ["SELECT 1 LIMIT SPACE()", "SET @x=RPAD('a',1)"] {
        assert!(
            session.execute(statement, &[], false).is_err(),
            "{statement}"
        );
    }
}

#[test]
fn string_expansion_works_in_columns_writes_and_prepared_queries() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    sql(
        &mut session,
        "CREATE TABLE t(id INT PRIMARY KEY,s VARCHAR(32),n INT)",
    );
    sql(&mut session, "INSERT INTO t VALUES(1,'你好',4),(2,NULL,2)");
    assert_eq!(
        sql(
            &mut session,
            "SELECT RPAD(s,n,'x'),REPEAT(s,2),SPACE(n) FROM t WHERE id=1"
        )
        .rows,
        vec![vec![
            Cell::Text("你好xx".into()),
            Cell::Text("你好你好".into()),
            Cell::Text("    ".into())
        ]]
    );
    assert_eq!(
        sql(
            &mut session,
            "SELECT LPAD(s,n,'x'),REPEAT(s,n) FROM t WHERE id=2"
        )
        .rows,
        vec![vec![Cell::Null, Cell::Null]]
    );
    sql(&mut session, "UPDATE t SET s=LPAD(s,n,'x') WHERE id=1");
    assert_eq!(
        sql(&mut session, "SELECT s FROM t WHERE id=1").rows,
        vec![vec![Cell::Text("xx你好".into())]]
    );
    let statement = "SELECT RPAD(?,?,?),REPEAT(?,?),SPACE(?)";
    assert_eq!(session.execute(statement, &[], true).unwrap().parameters, 6);
    assert_eq!(
        session
            .execute(
                statement,
                &[
                    Cell::Text("你".into()),
                    Cell::Int(3),
                    Cell::Text("好".into()),
                    Cell::Text("a".into()),
                    Cell::Int(2),
                    Cell::Int(2)
                ],
                false
            )
            .unwrap()
            .rows,
        vec![vec![
            Cell::Text("你好好".into()),
            Cell::Text("aa".into()),
            Cell::Text("  ".into())
        ]]
    );
    crate::common::check_view(&mut session, "CREATE VIEW v AS SELECT LPAD(s,4,'x') FROM t");
}

#[test]
fn expansion_converts_decimal_literals_and_typed_counts_without_float_loss() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    assert_eq!(
        sql(
            &mut session,
            "SELECT REPEAT('x',0.1+0.2),LPAD(0.1+0.2,4,'x')"
        )
        .rows,
        vec![vec![Cell::Text("".into()), Cell::Text("x0.3".into())]]
    );
    assert_eq!(
        sql(&mut session, "SELECT LENGTH(SPACE(2.5)),LENGTH(SPACE(CAST(2.5 AS DOUBLE))),REPEAT('x',2.5),RPAD(1.0,5,2.50),LPAD(.341,6,123.242),REPEAT(9007199254740993.00,1)").rows,
        vec![vec![Cell::Int(2),Cell::Int(3),Cell::Text("xxx".into()),Cell::Text("1.02.".into()),Cell::Text("10.341".into()),Cell::Text("9007199254740993.00".into())]]
    );
    sql(
        &mut session,
        "CREATE TABLE exact_counts(id INT PRIMARY KEY,n DECIMAL(38,2),f FLOAT)",
    );
    sql(
        &mut session,
        "INSERT INTO exact_counts VALUES(1,2.50,1.234567),(2,NULL,NULL),(3,-0.50,-0.5)",
    );
    assert_eq!(
        sql(
            &mut session,
            "SELECT REPEAT('x',f*0.2),REPEAT('x',0.2*f),REPEAT('x',(f*0.2)+1.0),REPEAT('x',CAST(10 AS DOUBLE)*0.2) FROM exact_counts WHERE id=1"
        ).rows,
        vec![vec![Cell::Text(String::new()),Cell::Text(String::new()),Cell::Text("x".into()),Cell::Text("xx".into())]]
    );
    for statement in [
        "SELECT REPEAT('x',(0.1+0.2)*f) FROM exact_counts",
        "SELECT REPEAT('x',f*(0.1+0.2)) FROM exact_counts",
    ] {
        assert_eq!(
            sql(&mut session, statement).rows,
            vec![
                vec![Cell::Text(String::new())],
                vec![Cell::Null],
                vec![Cell::Text(String::new())],
            ],
            "{statement}"
        );
    }
    assert_eq!(
        sql(
            &mut session,
            "SELECT REPEAT('x',f*CAST(0.1+0.2 AS INT)) FROM exact_counts WHERE id=1"
        )
        .rows,
        vec![vec![Cell::Text("".into())]]
    );
    assert_eq!(
        sql(&mut session, "SELECT REPEAT('x',CAST(0.1+0.2 AS DOUBLE))").rows,
        vec![vec![Cell::Text("".into())]]
    );
    sql(&mut session, "SET @exact_expansion=REPEAT('x',0.1+0.2)");
    sql(
        &mut session,
        "PREPARE read_expansion FROM 'SELECT CAST(? AS VARCHAR(8))'",
    );
    assert_eq!(
        sql(
            &mut session,
            "EXECUTE read_expansion USING @exact_expansion"
        )
        .rows,
        vec![vec![Cell::Text("".into())]]
    );
    assert_eq!(
        sql(
            &mut session,
            "SELECT REPEAT('x',n),LENGTH(SPACE(n)),REPEAT(f,1) FROM exact_counts WHERE id=1"
        )
        .rows,
        vec![vec![
            Cell::Text("xxx".into()),
            Cell::Int(2),
            Cell::Text("1.234567".into())
        ]]
    );
    assert_eq!(
        sql(
            &mut session,
            "SELECT REPEAT('x',n),SPACE(n),REPEAT(f,1) FROM exact_counts WHERE id=2"
        )
        .rows,
        vec![vec![Cell::Null, Cell::Null, Cell::Null]]
    );
    for (statement, expected) in [
        (
            "SELECT SPACE(-0.5)",
            "data out of range: data type uint64, value '-0'",
        ),
        (
            "SELECT SPACE(n) FROM exact_counts WHERE id=3",
            "data out of range: data type uint64, value '-0'",
        ),
        (
            "SELECT SPACE(-18446744073709551615)",
            "data out of range: data type uint64, value '-18446744073709551615'",
        ),
        (
            "SELECT LPAD('x',-18446744073709551616,'a')",
            "data out of range: data type int64, value '-18446744073709551616'",
        ),
        (
            "SELECT REPEAT('x',18446744073709551616)",
            "data out of range: data type int64, value '18446744073709551616'",
        ),
        (
            "SELECT REPEAT('x',9223372036854775807.5)",
            "data out of range: data type int64, value '9223372036854775808'",
        ),
    ] {
        let error = session.execute(statement, &[], false).unwrap_err();
        assert_eq!(
            (error.code, error.state, error.message.as_str()),
            (1690, "22001", expected),
            "{statement}"
        );
    }
    for (statement, expected) in [
        ("SELECT REPEAT(1e15,1)", "1E+15"),
        ("SELECT REPEAT(-1e-14,1)", "-1E-14"),
        ("SELECT REPEAT(CAST(1.234567 AS FLOAT),1)", "1.234567"),
    ] {
        assert_eq!(
            sql(&mut session, statement).rows,
            vec![vec![Cell::Text(expected.into())]]
        );
    }
    let prepared = "SELECT REPEAT(n,n),SPACE(n) FROM exact_counts WHERE id=?";
    let result = session.execute(prepared, &[Cell::Int(1)], false).unwrap();
    assert_eq!(
        result.rows,
        vec![vec![
            Cell::Text("2.502.502.50".into()),
            Cell::Text("  ".into())
        ]]
    );
}

#[test]
fn expansion_composes_with_string_addition_and_temporal_columns() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    assert_eq!(
        sql(
            &mut session,
            "SELECT REVERSE('123'+SPACE(1)+'456'),'a'+NULL,REPEAT('a'+'中',2)"
        )
        .rows,
        vec![vec![
            Cell::Text("654 321".into()),
            Cell::Null,
            Cell::Text("a中a中".into())
        ]]
    );
    sql(
        &mut session,
        "CREATE TABLE times(id INT PRIMARY KEY,d DATETIME(3),t TIME(2),ts TIMESTAMP(3))",
    );
    sql(&mut session, "SET time_zone='+08:00'");
    sql(
        &mut session,
        "INSERT INTO times VALUES(1,'2026-11-13 12:34:56.123','25:01:02.30','2026-11-13 12:34:56.123')",
    );
    assert_eq!(
        sql(
            &mut session,
            "SELECT REPEAT(d,1),REPEAT(t,1),RPAD(ts,23,'x') FROM times"
        )
        .rows,
        vec![vec![
            Cell::Text("2026-11-13 12:34:56.123".into()),
            Cell::Text("25:01:02.30".into()),
            Cell::Text("2026-11-13 12:34:56.123".into())
        ]]
    );
    for ddl in [
        "CREATE VIEW v AS SELECT 'a'+'b' AS s",
        "CREATE VIEW v AS SELECT id FROM times WHERE 'a'+'b'='ab'",
        "CREATE VIEW v AS SELECT id FROM times ORDER BY 'a'+'b'",
    ] {
        crate::common::check_view(&mut session, ddl);
    }
    sql(
        &mut session,
        "CREATE VIEW v AS SELECT id+1 AS id FROM times",
    );
    assert_eq!(
        sql(&mut session, "SELECT * FROM v").rows,
        vec![vec![Cell::Int(2)]]
    );
}

#[test]
fn pipes_lower_to_concat_with_mo_precedence_and_nulls() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    let pipe = sql(
        &mut session,
        "SELECT '字' || 1+2 || 'x', 1+2 || 'y', 'a' || NULL, 'a||b', 4 | 2",
    );
    let call = sql(
        &mut session,
        "SELECT concat(concat('字',1+2),'x'), concat(1+2,'y'), concat('a',NULL), 'a||b', 4 | 2",
    );
    assert_eq!(pipe.rows, call.rows);
    assert_eq!(pipe.columns[0].name, call.columns[0].name);
    assert_eq!(pipe.columns[0].kind, call.columns[0].kind);
    assert_eq!(pipe.rows[0][0], Cell::Text("字3x".into()));
    assert_eq!(pipe.rows[0][2], Cell::Null);
    assert_eq!(pipe.rows[0][4], Cell::Int(6));
    sql(
        &mut session,
        "CREATE TABLE t(id INT PRIMARY KEY, v VARCHAR(20) UNIQUE)",
    );
    sql(
        &mut session,
        "INSERT INTO t SELECT result, 'id-' || result FROM generate_series(1,6) g",
    );
    assert_eq!(
        sql(&mut session, "SELECT id FROM t WHERE v='id-5'").rows,
        vec![vec![Cell::Int(5)]]
    );
    assert!(session.execute("SELECT 'x' ||", &[], false).is_err());
}
