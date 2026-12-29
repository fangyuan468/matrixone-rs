use crate::common::{Fixture, sql};
use mors_kernel::engine::Cell;

#[test]
fn exact_intermediates_compose_with_strings_casts_and_grouping() {
    let fixture = Fixture::new();
    let mut s = fixture.session();
    let reply = sql(
        &mut s,
        "SELECT 0.1+0.2,CONCAT_WS(9007199254740993123456789-10-3,'a','b'),CONCAT(0.1+0.2,'!'),REPEAT('x',1.5+0.5),CAST(0.1+0.2 AS DECIMAL(8,2)),CAST('1.25' AS DECIMAL(8,2))*2",
    );
    assert_eq!(
        reply.rows,
        vec![vec![
            Cell::Decimal("0.3".into()),
            Cell::Text("a9007199254740993123456776b".into()),
            Cell::Text("0.3!".into()),
            Cell::Text("xx".into()),
            Cell::Decimal("0.30".into()),
            Cell::Decimal("2.50".into())
        ]]
    );
    assert_eq!(reply.columns[0].length, Some(18));
    assert_eq!(reply.columns[0].scale, Some(1));
    assert_eq!(reply.columns[5].length, Some(38));
    assert_eq!(reply.columns[5].scale, Some(2));
    sql(
        &mut s,
        "CREATE TABLE compose(id INT PRIMARY KEY,d DECIMAL(20,2),v VARCHAR(8))",
    );
    sql(
        &mut s,
        "INSERT INTO compose VALUES(1,9007199254740993.25,'a'),(2,-2.50,'b'),(3,NULL,NULL)",
    );
    assert_eq!(
        sql(
            &mut s,
            "SELECT CONCAT_WS(d+0.25,v,'z'),CONCAT(d*2,':',d-1) FROM compose ORDER BY id"
        )
        .rows,
        vec![
            vec![
                Cell::Text("a9007199254740993.50z".into()),
                Cell::Text("18014398509481986.50:9007199254740992.25".into())
            ],
            vec![
                Cell::Text("b-2.25z".into()),
                Cell::Text("-5.00:-3.50".into())
            ],
            vec![Cell::Null, Cell::Null]
        ]
    );
    assert_eq!(
        sql(&mut s, "SELECT CONCAT(SUM(d+0.25),'!') FROM compose").rows,
        vec![vec![Cell::Text("9007199254740991.25!".into())]]
    );
    let empty = s
        .execute("SELECT d+0.25 FROM compose WHERE 1=0", &[], true)
        .unwrap();
    assert_eq!(empty.columns[0].kind, "decimal");
    assert_eq!(empty.columns[0].length, Some(38));
    assert_eq!(empty.columns[0].scale, Some(2));
    assert_eq!(
        s.execute(
            "SELECT CONCAT(CAST(? AS DECIMAL(20,2))+0.25,'')",
            &[Cell::Text("9007199254740993.25".into())],
            false
        )
        .unwrap()
        .rows,
        vec![vec![Cell::Text("9007199254740993.50".into())]]
    );
    let identity = sql(
        &mut s,
        "SELECT CAST('50.00' AS DECIMAL(15,2))*CAST('1.00' AS DECIMAL(15,2)),CAST('1.00' AS DECIMAL(15,2))*CAST('50.00' AS DECIMAL(15,2))",
    );
    assert_eq!(
        identity.rows,
        vec![vec![
            Cell::Decimal("50.0000".into()),
            Cell::Decimal("50.0000".into()),
        ]]
    );
    assert_eq!(identity.columns[0].scale, Some(4));
    assert_eq!(identity.columns[1].scale, Some(4));
    // MO Decimal128 multiplication rounds its reduced result scale half-up.
    assert_eq!(sql(&mut s,"SELECT CAST('0.9999999' AS DECIMAL(18,7))*CAST('0.9999999' AS DECIMAL(18,7)),CAST('-0.9999999' AS DECIMAL(18,7))*CAST('0.9999999' AS DECIMAL(18,7))").rows,vec![vec![Cell::Decimal("0.999999800000".into()),Cell::Decimal("-0.999999800000".into())]]);
}

#[test]
fn decimal_arithmetic_preserves_mo_scales_rounding_and_wide_text() {
    let fixture = Fixture::new();
    let mut s = fixture.session();
    sql(
        &mut s,
        "CREATE TABLE scales(id INT PRIMARY KEY,a DECIMAL(12,2))",
    );
    sql(&mut s, "INSERT INTO scales VALUES(1,301934.27)");
    let reply = sql(
        &mut s,
        "SELECT a*4589.6,a*4589.60,a/4589.6,4589.6/a,4589.60/a,CAST('0.12345678' AS DECIMAL(18,8))*CAST('0.12345678' AS DECIMAL(18,8)),CAST('0.00000000000000000015' AS DECIMAL(38,20))*CAST('0.03000000000000000000' AS DECIMAL(38,20)) FROM scales",
    );
    assert_eq!(
        reply.rows,
        vec![vec![
            Cell::Decimal("1385757525.592".into()),
            Cell::Decimal("1385757525.5920".into()),
            Cell::Decimal("65.78661975".into()),
            Cell::Decimal("0.0152007".into()),
            Cell::Decimal("0.01520066".into()),
            Cell::Decimal("0.015241576528".into()),
            Cell::Decimal("0.00000000000000000001".into()),
        ]]
    );
    assert_eq!(
        reply
            .columns
            .iter()
            .map(|column| (column.length, column.scale))
            .collect::<Vec<_>>(),
        vec![
            (Some(38), Some(3)),
            (Some(38), Some(4)),
            (Some(38), Some(8)),
            (Some(38), Some(7)),
            (Some(38), Some(8)),
            (Some(38), Some(12)),
            (Some(38), Some(20)),
        ]
    );
    let empty = s
        .execute(
            "SELECT a*4589.60,a/4589.6,4589.60/a,a%4589.6,a DIV 4589.6 FROM scales WHERE 1=0",
            &[],
            true,
        )
        .unwrap();
    assert!(empty.rows.is_empty());
    assert_eq!(
        empty
            .columns
            .iter()
            .map(|column| (column.kind.as_str(), column.scale))
            .collect::<Vec<_>>(),
        vec![
            ("decimal", Some(4)),
            ("decimal", Some(8)),
            ("decimal", Some(8)),
            ("decimal", Some(2)),
            ("int", None),
        ]
    );

    let prepared = "SELECT CAST(? AS DECIMAL(20,2))/CAST(? AS DECIMAL(20,1)),CAST(? AS DECIMAL(20,2))%CAST(? AS DECIMAL(20,1)),CAST(? AS DECIMAL(20,2)) DIV CAST(? AS DECIMAL(20,1))";
    let metadata = s.execute(prepared, &[], true).unwrap();
    assert_eq!(metadata.parameters, 6);
    assert_eq!(metadata.columns[0].scale, Some(8));
    assert_eq!(metadata.columns[1].scale, Some(2));
    assert_eq!(metadata.columns[2].kind, "int");
    assert_eq!(
        s.execute(
            prepared,
            &[
                Cell::Text("7.50".into()),
                Cell::Text("2.50".into()),
                Cell::Text("7.50".into()),
                Cell::Text("2.50".into()),
                Cell::Text("7.50".into()),
                Cell::Text("2.50".into()),
            ],
            false,
        )
        .unwrap()
        .rows,
        vec![vec![
            Cell::Decimal("3.00000000".into()),
            Cell::Decimal("0.00".into()),
            Cell::Int(3),
        ]]
    );

    sql(
        &mut s,
        "CREATE TABLE decimal_write(id INT PRIMARY KEY,q DECIMAL(38,8),r DECIMAL(38,2),d BIGINT)",
    );
    assert_eq!(
        sql(
            &mut s,
            "INSERT INTO decimal_write SELECT id,a/4589.6,a%4589.6,a DIV 4589.6 FROM scales",
        )
        .affected,
        1
    );
    assert_eq!(
        sql(&mut s, "SELECT q,r,d FROM decimal_write").rows,
        vec![vec![
            Cell::Decimal("65.78661975".into()),
            Cell::Decimal("3610.27".into()),
            Cell::Int(65),
        ]]
    );

    let wide = sql(
        &mut s,
        "SELECT CAST('1.25' AS DECIMAL(65,30))+'2.50',CAST('7.5' AS DECIMAL(65,1))/2,CAST('7.5' AS DECIMAL(65,1))%2,CAST('7.5' AS DECIMAL(65,1)) DIV 2,CONCAT(MOD(1.5,1),'!'),CONCAT((0.1+0.2)/(0.1+0.1),'!'),REPEAT('x',7.5 DIV 2.5)",
    );
    assert_eq!(
        wide.rows,
        vec![vec![
            Cell::Decimal("3.750000000000000000000000000000".into()),
            Cell::Decimal("3.7500000".into()),
            Cell::Decimal("1.5".into()),
            Cell::Int(3),
            Cell::Text("0.5!".into()),
            Cell::Text("1.5000000!".into()),
            Cell::Text("xxx".into()),
        ]]
    );
    assert_eq!(wide.columns[0].length, Some(65));
    assert_eq!(wide.columns[0].scale, Some(30));
    assert_eq!(wide.columns[1].length, Some(65));
    assert_eq!(wide.columns[1].scale, Some(7));
}

#[test]
fn decimal_literals_share_mo_parsing_and_overflow_classification() {
    let fixture = Fixture::new();
    let mut s = fixture.session();

    let reply = sql(
        &mut s,
        "SELECT 0.32846287164921643232142372817438921749321*CAST('0.1221212134567890987654321333546543213' AS DECIMAL(38,37))",
    );
    assert_eq!(
        reply.rows,
        vec![vec![Cell::Decimal(
            "0.0401122844613038803331760546727756160".into()
        )]]
    );
    assert_eq!(reply.columns[0].length, Some(38));
    assert_eq!(reply.columns[0].scale, Some(37));

    for (query, expected) in [
        (
            "SELECT 12345678909876543212345678909876543243 DIV 4",
            "invalid input: Decimal128 Div overflow: 12345678909876543212345678909876543243/4",
        ),
        (
            "SELECT 12345678909876543212345678909876543243/4",
            "invalid input: Decimal128 Div overflow: 12345678909876543212345678909876543243/4",
        ),
        (
            "SELECT 99999999999999999999999999999999999999*2",
            "invalid input: Decimal128 Mul overflow: 99999999999999999999999999999999999999*2",
        ),
        (
            "SELECT 21737187383787273829839184932843922131/3",
            "invalid input: Decimal128 Div overflow: 21737187383787273829839184932843922131/3",
        ),
        (
            "SELECT 12345678965412365478965444565896532145/CAST('0.1221212134567890987654321333546543213' AS DECIMAL(38,37))",
            "invalid input: Decimal128 Div overflow: 12345678965412365478965444565896532145/0.1221212134567890987654321333546543213",
        ),
        (
            "SELECT CAST('12345645678978945612312345678885229999' AS DECIMAL(38,0))*0.2871438217498217489217843728134214212143",
            "invalid input: Decimal128 Mul overflow: 12345645678978945612312345678885229999*0.2871438217498217489217843728134214212",
        ),
    ] {
        let error = s.execute(query, &[], false).unwrap_err();
        assert_eq!(error.code, 20301, "{query}");
        assert_eq!(error.message, expected, "{query}");
    }

    for query in [
        "SELECT 9223372036854775808.0 DIV 1",
        "SELECT CAST(99999999999999999999 AS DECIMAL(38,0)) DIV CAST(1 AS DECIMAL(38,0))",
        "SELECT CAST(-99999999999999999999 AS DECIMAL(38,0)) DIV CAST(1 AS DECIMAL(38,0))",
    ] {
        let error = s.execute(query, &[], false).unwrap_err();
        assert_eq!(error.code, 1690, "{query}");
        assert_eq!(
            error.message, "data out of range: data type BIGINT, ",
            "{query}"
        );
    }

    let small = format!("0.{}", "1".repeat(64));
    let error = s
        .execute(
            &format!("SELECT CAST('{small}' AS DECIMAL(65,65))*CAST('{small}' AS DECIMAL(65,65))"),
            &[],
            false,
        )
        .unwrap_err();
    assert_eq!(error.code, 20301);
    assert!(error.message.contains("Decimal256 Mul overflow"));
}

#[test]
fn any_value_keeps_types_nulls_and_nested_string_projections() {
    let fixture = Fixture::new();
    let mut s = fixture.session();
    sql(
        &mut s,
        "CREATE TABLE choices(id INT PRIMARY KEY,g INT,c CHAR(8),d DECIMAL(20,2),b VARBINARY(8),j JSON)",
    );
    sql(
        &mut s,
        "INSERT INTO choices VALUES(1,1,NULL,NULL,NULL,NULL),(2,1,'你好',9007199254740993.25,X'ff00','{\"a\":1}'),(3,1,'later',2.50,X'01','{\"a\":2}'),(4,2,NULL,NULL,NULL,NULL)",
    );
    let reply = sql(
        &mut s,
        "SELECT g,ANY_VALUE(c),ANY_VALUE(d),ANY_VALUE(b),ANY_VALUE(j),CONCAT_WS(':',ANY_VALUE(c),ANY_VALUE(d)) FROM choices GROUP BY g ORDER BY g",
    );
    assert_eq!(
        reply.rows,
        vec![
            vec![
                Cell::Int(1),
                Cell::Text("你好".into()),
                Cell::Decimal("9007199254740993.25".into()),
                Cell::Binary(vec![255, 0]),
                Cell::Json("{\"a\": 1}".into()),
                Cell::Text("你好:9007199254740993.25".into())
            ],
            vec![
                Cell::Int(2),
                Cell::Null,
                Cell::Null,
                Cell::Null,
                Cell::Null,
                Cell::Null
            ]
        ]
    );
    assert_eq!(
        reply
            .columns
            .iter()
            .map(|c| c.kind.as_str())
            .collect::<Vec<_>>(),
        ["int32", "char", "decimal", "binary", "json", "varchar"]
    );
    assert_eq!(reply.columns[1].length, Some(8));
    assert_eq!(reply.columns[2].scale, Some(2));
    assert_eq!(
        sql(
            &mut s,
            "SELECT ANY_VALUE(c),ANY_VALUE(d),ANY_VALUE(b) FROM choices WHERE 1=0"
        )
        .rows,
        vec![vec![Cell::Null; 3]]
    );
    assert_eq!(sql(&mut s,"SELECT ANY_VALUE(c),CONCAT(ANY_VALUE(d+0.25),'') FROM choices GROUP BY g HAVING ANY_VALUE(c) IS NOT NULL ORDER BY ANY_VALUE(c)").rows,vec![vec![Cell::Text("你好".into()),Cell::Text("9007199254740993.50".into())]]);
    assert_eq!(sql(&mut s,"SELECT ANY_VALUE(DISTINCT c),ANY_VALUE(NULL),ANY_VALUE(TRUE),ANY_VALUE(1.25) FROM choices").rows,vec![vec![Cell::Text("你好".into()),Cell::Null,Cell::Int(1),Cell::Decimal("1.25".into())]]);
    for query in [
        "SELECT CONCAT_WS(':',ANY_VALUE(c),ANY_VALUE(d)) AS k FROM choices GROUP BY k",
        "SELECT ANY_VALUE(c) FROM choices GROUP BY 1",
        "SELECT c FROM choices GROUP BY CONCAT(ANY_VALUE(c))",
    ] {
        for prepare in [false, true] {
            let error = s.execute(query, &[], prepare).unwrap_err();
            assert_eq!(error.code, 20301, "{query}");
            assert_eq!(
                error.message,
                "invalid input: GROUP BY clause cannot contain aggregate functions"
            );
        }
    }
    let error = s
        .execute(
            "SELECT a.id FROM choices a JOIN choices b ON a.id=b.id HAVING a.id>0",
            &[],
            true,
        )
        .unwrap_err();
    assert_eq!(error.code, 20302);
    assert_eq!(
        error.message,
        "SQL syntax error: column \"a.id\" must appear in the GROUP BY clause or be used in an aggregate function"
    );
    sql(
        &mut s,
        "CREATE VIEW choices_v AS SELECT ANY_VALUE(c) FROM choices",
    );
    assert_eq!(
        sql(&mut s, "SELECT * FROM choices_v").rows,
        vec![vec![Cell::Text("你好".into())]]
    );
    sql(
        &mut s,
        "CREATE VIEW choices_decimal AS SELECT d+0.25 AS v FROM choices",
    );
    assert_eq!(
        sql(
            &mut s,
            "SELECT v FROM choices_decimal WHERE v IS NOT NULL ORDER BY v"
        )
        .rows,
        vec![
            vec![Cell::Decimal("2.75".into())],
            vec![Cell::Decimal("9007199254740993.50".into())],
        ]
    );
    assert!(
        s.execute("SELECT ANY_VALUE(SUM(d)) FROM choices", &[], false)
            .is_err()
    );
    assert_eq!(
        sql(
            &mut s,
            "SELECT COUNT(*) FROM choices GROUP BY (SELECT MAX(id) FROM choices)"
        )
        .rows,
        vec![vec![Cell::Int(4)]]
    );
    // REPEAT itself caps output at 65535 bytes. Compose a legal 4 MiB
    // scalar so the aggregate must account for its retained payload.
    let chunks = vec!["REPEAT('x',65535)"; 64].join(",");
    let error = s
        .execute(
            &format!("SELECT ANY_VALUE(CONCAT({chunks},SPACE(64))) FROM choices"),
            &[],
            false,
        )
        .unwrap_err();
    assert!(error.message.contains("group/DISTINCT state exceeds 4 MiB"));
    assert_eq!(
        sql(&mut s, "SELECT COUNT(*) FROM choices").rows,
        vec![vec![Cell::Int(4)]]
    );
}

#[test]
fn utc_timestamp_is_stable_across_rows_subqueries_and_session_time_zones() {
    let fixture = Fixture::new();
    let mut s = fixture.session();
    sql(&mut s, "CREATE TABLE clock_rows(id INT PRIMARY KEY)");
    sql(&mut s, "INSERT INTO clock_rows VALUES(1),(2)");
    sql(&mut s, "SET time_zone='+08:00'");
    let start = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64;
    let reply = sql(
        &mut s,
        "SELECT UTC_TIMESTAMP(),UTC_TIMESTAMP(6),(SELECT UTC_TIMESTAMP(6)),CONCAT_WS(':',UTC_TIMESTAMP(3),'z') FROM clock_rows ORDER BY id",
    );
    let end = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64;
    assert_eq!(reply.rows[0], reply.rows[1]);
    assert_eq!(reply.rows[0][1], reply.rows[0][2]);
    for (i, scale) in [0, 6, 6].into_iter().enumerate() {
        assert_eq!(reply.columns[i].kind, "datetime");
        assert_eq!(reply.columns[i].scale, Some(scale));
        let Cell::DateTime(value) = &reply.rows[0][i] else {
            panic!("unexpected UTC value")
        };
        let time = chrono::NaiveDateTime::parse_from_str(value, "%Y-%m-%d %H:%M:%S%.6f")
            .unwrap()
            .and_utc();
        assert!((start..=end).contains(&time.timestamp()));
        if scale == 0 {
            assert!(value.ends_with(".000000"));
        }
    }
    let prepared = s.execute("SELECT UTC_TIMESTAMP(3)", &[], true).unwrap();
    assert_eq!(prepared.columns[0].scale, Some(3));
    assert!(prepared.rows.is_empty());
    sql(&mut s, "CREATE VIEW clock_v AS SELECT UTC_TIMESTAMP()");
    assert!(matches!(
        &sql(&mut s, "SELECT * FROM clock_v").rows[0][0],
        Cell::DateTime(_)
    ));
    for (query, code) in [
        ("SELECT UTC_TIMESTAMP(-1)", 20203),
        ("SELECT UTC_TIMESTAMP(7)", 20205),
        ("SELECT UTC_TIMESTAMP(1+1)", 1235),
    ] {
        assert_eq!(
            s.execute(query, &[], false).unwrap_err().code,
            code,
            "{query}"
        );
    }
    // Both operands are bound, including the UTC function; invalid text still
    // fails DATETIME conversion instead of being hidden by the OR branch.
    let error=s.execute("SELECT id FROM clock_rows WHERE CAST('2024-01-01' AS DATETIME)<>CONCAT_WS(':','%H','%i')+CONCAT_WS('-','%s','%f') OR YEAR(UTC_TIMESTAMP())>0",&[],false).unwrap_err();
    assert!(
        error.message.contains("invalid datetime value %H:%i%s-%f"),
        "{error:?}"
    );
}

#[test]
fn precise_arithmetic_rejects_overflow_and_preserves_failed_batches() {
    let fixture = Fixture::new();
    let mut s = fixture.session();
    sql(
        &mut s,
        "CREATE TABLE calculation(id INT PRIMARY KEY,d DECIMAL(38,0))",
    );
    sql(
        &mut s,
        "INSERT INTO calculation VALUES(1,1),(2,99999999999999999999999999999999999999)",
    );
    let before = sql(&mut s, "SELECT * FROM calculation ORDER BY id").rows;
    assert!(
        s.execute("UPDATE calculation SET d=d*10", &[], false)
            .is_err()
    );
    assert_eq!(
        sql(&mut s, "SELECT * FROM calculation ORDER BY id").rows,
        before
    );
    assert!(s.execute("INSERT INTO calculation VALUES(3,0.1+0.2),(4,CAST('99999999999999999999999999999999999999' AS DECIMAL(38,0))*10)",&[],false).is_err());
    assert_eq!(
        sql(&mut s, "SELECT * FROM calculation ORDER BY id").rows,
        before
    );
    sql(&mut s, "BEGIN");
    sql(&mut s, "UPDATE calculation SET d=d+1 WHERE id=1");
    sql(&mut s, "ROLLBACK");
    assert_eq!(
        sql(&mut s, "SELECT * FROM calculation ORDER BY id").rows,
        before
    );
    let promoted = sql(
        &mut s,
        "SELECT CAST('1' AS DECIMAL(65,0))+1,CAST('1' AS DECIMAL(8,2))+CAST(1 AS DOUBLE),CAST('1' AS DECIMAL(8,2))/2,CAST('1' AS DECIMAL(8,2))%2,CAST(1 AS DOUBLE) DIV CAST('2.5' AS DECIMAL(8,1)),CAST('7.5' AS DECIMAL(8,1)) DIV CAST(2 AS DOUBLE),CAST('1.25' AS DECIMAL(20,2))+'2.50'",
    );
    assert_eq!(
        promoted.rows,
        vec![vec![
            Cell::Decimal("2".into()),
            Cell::Float(2.0),
            Cell::Decimal("0.50000000".into()),
            Cell::Decimal("1.00".into()),
            Cell::Int(0),
            Cell::Int(3),
            Cell::Float(3.75),
        ]]
    );
    assert_eq!(promoted.columns[4].kind, "int");
    assert_eq!(promoted.columns[5].kind, "int");
    assert_eq!(
        s.execute("SELECT 1+CAST('1' AS DECIMAL(65,0))", &[], false)
            .unwrap_err()
            .code,
        1235
    );
    assert_eq!(s.execute("SELECT CAST('922337203685477580' AS DECIMAL(18,0))+CAST('922337203685477580' AS DECIMAL(18,0))*0",&[],false).unwrap().rows,vec![vec![Cell::Decimal("922337203685477580".into())]]);
    let exact = "170141183460469231731687303715884105727";
    let wide = sql(&mut s, &format!("SELECT {exact}+0,{exact}+1"));
    assert_eq!(
        wide.rows,
        vec![vec![
            Cell::Decimal(exact.into()),
            Cell::Decimal("170141183460469231731687303715884105728".into())
        ]]
    );
    assert_eq!(wide.columns[0].length, Some(65));
    assert_eq!(wide.columns[1].length, Some(65));
    let decimal128_max_literal = "99999999999999999999999999999999999999";
    let error = s
        .execute(
            &format!("SELECT {decimal128_max_literal}+{decimal128_max_literal}"),
            &[],
            false,
        )
        .unwrap_err();
    assert_eq!(error.code, 20301);
    assert_eq!(
        error.message,
        format!(
            "invalid input: Decimal128 Add overflow: {decimal128_max_literal}+{decimal128_max_literal}"
        )
    );
}
