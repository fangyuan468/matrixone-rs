use crate::common::{Fixture, sql};
use mors_kernel::engine::Cell;

#[test]
fn conditionals_select_a_branch_and_convert_its_value() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    for (query, expected) in [
        ("SELECT CASE WHEN 1 THEN 11 ELSE 22 END AS x", Cell::Int(11)),
        ("SELECT CASE WHEN 0 THEN 11 END AS x", Cell::Null),
        (
            "SELECT CASE NULL WHEN NULL THEN 11 ELSE 22 END AS x",
            Cell::Int(22),
        ),
        (
            "SELECT CASE 'b' WHEN 'a' THEN 11 WHEN 'b' THEN 22 ELSE 33 END AS x",
            Cell::Int(22),
        ),
        ("SELECT IF(NULL,11,22) AS x", Cell::Int(22)),
        ("SELECT IF('1',11,22) AS x", Cell::Int(11)),
        ("SELECT IF(0.5,11,22) AS x", Cell::Int(11)),
        ("SELECT IF(0,'a',22) AS x", Cell::Text("22".into())),
        ("SELECT IFNULL(NULL,22) AS x", Cell::Int(22)),
        (
            "SELECT COALESCE(NULL,11,'second') AS x",
            Cell::Text("11".into()),
        ),
        ("SELECT COALESCE(NULL,NULL) AS x", Cell::Null),
        ("SELECT NULLIF(11,11) AS x", Cell::Null),
        ("SELECT NULLIF(11,NULL) AS x", Cell::Int(11)),
        ("SELECT NULLIF(TRUE,TRUE) AS x", Cell::Null),
        (
            "SELECT CASE TRUE WHEN TRUE THEN 11 ELSE 22 END AS x",
            Cell::Int(11),
        ),
        (
            "SELECT IF(1,COALESCE(NULL,IFNULL(NULL,3)),4) AS x",
            Cell::Int(3),
        ),
        ("SELECT IF(0,9223372036854775807+1,7) AS x", Cell::Int(7)),
        (
            "SELECT CASE WHEN 0 THEN 9223372036854775807+1 ELSE 7 END AS x",
            Cell::Int(7),
        ),
        (
            "SELECT COALESCE(7,9223372036854775807+1) AS x",
            Cell::Int(7),
        ),
    ] {
        assert_eq!(
            sql(&mut session, query).rows,
            vec![vec![expected]],
            "{query}"
        );
    }
    let error = session
        .execute("SELECT CASE WHEN NULL THEN 11 ELSE 22 END", &[], false)
        .unwrap_err();
    assert_eq!((error.code, error.state), (20203, "HY000"));
    assert_eq!(
        error.message,
        "invalid argument operator case, bad value [ANY BIGINT BIGINT]"
    );
    for query in [
        "SELECT CASE WHEN 1.5 THEN 1 ELSE 2 END",
        "SELECT CASE WHEN '1' THEN 1 ELSE 2 END",
        "SELECT COALESCE()",
        "SELECT IFNULL(1)",
    ] {
        assert!(session.execute(query, &[], false).is_err(), "{query}");
    }
}

#[test]
fn conditional_result_types_are_bound_before_rows_are_read() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    for query in [
        "SELECT IF(1,TRUE,FALSE) AS x",
        "SELECT COALESCE(NULL,TRUE,FALSE) AS x",
        "SELECT CASE WHEN 1 THEN TRUE ELSE FALSE END AS x",
        "SELECT IF(1,1=1,1=0) AS x",
        "SELECT CASE WHEN 1 THEN 1=1 ELSE 1=0 END AS x",
        "SELECT COALESCE(NULL,1=1,1=0) AS x",
        "SELECT IF(1,1 AND 1,1 AND 0) AS x",
        "SELECT IF(1,NOT 0,NOT 1) AS x",
        "SELECT IF(1,1 IS NOT NULL,1 IS NULL) AS x",
        "SELECT IF(1,1 IN (1),1 IN (2)) AS x",
        "SELECT IF(1,1 BETWEEN 0 AND 2,1 BETWEEN 2 AND 3) AS x",
        "SELECT IF(1,'a' LIKE 'a','a' LIKE 'b') AS x",
    ] {
        let result = sql(&mut session, query);
        assert_eq!(result.columns[0].kind, "boolean", "{query}");
        assert_eq!(result.rows, vec![vec![Cell::Int(1)]], "{query}");
    }
    sql(
        &mut session,
        "CREATE TABLE types(i INT, u INT UNSIGNED, b BOOL)",
    );
    for query in [
        "SELECT COALESCE(i,u) FROM types",
        "SELECT IF(1,i,u) FROM types",
        "SELECT CASE WHEN 1 THEN i ELSE u END FROM types",
        "SELECT COALESCE(u,0) FROM types",
    ] {
        let result = sql(&mut session, query);
        assert_eq!(result.columns[0].kind, "int", "{query}");
        assert!(result.rows.is_empty(), "{query}");
    }
    let result = sql(&mut session, "SELECT IF(1,TRUE,'a')");
    assert_eq!(result.columns[0].kind, "boolean");
    assert_eq!(result.rows, vec![vec![Cell::Int(1)]]);
    for query in [
        "SELECT CASE TRUE WHEN 2 THEN 1 ELSE 0 END",
        "SELECT CASE 2 WHEN TRUE THEN 1 ELSE 0 END",
        "SELECT NULLIF(2,TRUE)",
        "SELECT NULLIF(TRUE,2)",
        "SELECT CASE b WHEN i THEN 1 ELSE 0 END FROM types",
        "SELECT CASE i WHEN b THEN 1 ELSE 0 END FROM types",
        "SELECT NULLIF(i,b) FROM types",
        "SELECT NULLIF(b,i) FROM types",
    ] {
        assert_eq!(
            session.execute(query, &[], false).unwrap_err().code,
            1235,
            "{query}"
        );
    }
}

#[test]
fn table_conditions_work_in_projection_filter_join_write_and_prepared() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    sql(
        &mut session,
        "CREATE TABLE t(id INT PRIMARY KEY,i INT,s VARCHAR(10))",
    );
    let empty = sql(&mut session, "SELECT IF(id=1,i,2.5) FROM t");
    assert_eq!(empty.columns[0].kind, "decimal");
    assert_eq!(empty.columns[0].length, Some(18));
    assert_eq!(empty.columns[0].scale, Some(1));
    assert!(empty.rows.is_empty());
    sql(
        &mut session,
        "INSERT INTO t VALUES(1,1,NULL),(2,2,'two'),(3,NULL,'three')",
    );
    let result = sql(
        &mut session,
        "SELECT id,CASE WHEN i=1 THEN 'one' ELSE s END AS x,COALESCE(i,0) AS n FROM t ORDER BY id",
    );
    assert_eq!(result.columns[1].kind, "varchar");
    assert_eq!(result.columns[2].kind, "int");
    assert_eq!(
        result.rows,
        vec![
            vec![Cell::Int(1), Cell::Text("one".into()), Cell::Int(1)],
            vec![Cell::Int(2), Cell::Text("two".into()), Cell::Int(2)],
            vec![Cell::Int(3), Cell::Text("three".into()), Cell::Int(0)],
        ]
    );
    assert_eq!(
        sql(
            &mut session,
            "SELECT a.id FROM t a JOIN t b ON a.id=b.id WHERE IFNULL(b.i,0)=0"
        )
        .rows,
        vec![vec![Cell::Int(3)]]
    );
    assert_eq!(
        sql(
            &mut session,
            "SELECT a.id FROM t a JOIN t b ON a.id=b.id AND IFF(b.i IS NULL,1,0)=1"
        )
        .rows,
        vec![vec![Cell::Int(3)]]
    );
    let query = "SELECT id FROM t WHERE IF(?,i,0)=1 ORDER BY id";
    assert_eq!(session.execute(query, &[], true).unwrap().parameters, 1);
    assert_eq!(
        session.execute(query, &[Cell::Int(1)], false).unwrap().rows,
        vec![vec![Cell::Int(1)]]
    );
    assert_eq!(
        session.execute(query, &[Cell::Null], false).unwrap().rows,
        Vec::<Vec<Cell>>::new()
    );
    assert_eq!(
        sql(&mut session, "UPDATE t SET s='hit' WHERE COALESCE(i,0)=0").affected,
        1
    );
    assert_eq!(
        sql(
            &mut session,
            "DELETE FROM t WHERE CASE WHEN i=2 THEN 1 ELSE 0 END=1"
        )
        .affected,
        1
    );
    assert_eq!(
        sql(&mut session, "SELECT id FROM t ORDER BY id").rows,
        vec![vec![Cell::Int(1)], vec![Cell::Int(3)]]
    );
}

#[test]
fn conditional_numeric_types_and_decimal_scales_match_mo() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    let result = sql(&mut session, "SELECT CASE WHEN 1 THEN 1.00 ELSE 2.0 END");
    assert_eq!(result.columns[0].kind, "decimal");
    assert_eq!(result.columns[0].length, Some(19));
    assert_eq!(result.columns[0].scale, Some(2));
    assert_eq!(result.rows, vec![vec![Cell::Decimal("1.00".into())]]);
    assert_eq!(
        sql(
            &mut session,
            "SELECT (CASE \"two\" WHEN \"one\" THEN 1.00 WHEN \"two\" THEN 2.00 END)+0.0"
        )
        .rows,
        vec![vec![Cell::Decimal("2.00".into())]]
    );
    assert_eq!(
        sql(
            &mut session,
            "SELECT CASE 1.0000000000000001 WHEN 1 THEN 'bad' ELSE 'good' END"
        )
        .rows,
        vec![vec![Cell::Text("good".into())]]
    );
    for (query, expected) in [
        ("SELECT IF(1,1,2.5)", Cell::Decimal("1.0".into())),
        ("SELECT IFF(0,9223372036854775807+1,7)", Cell::Int(7)),
        ("SELECT IFF(1,7,9223372036854775807+1)", Cell::Int(7)),
        ("SELECT NULLIF('11',11)", Cell::Null),
        (
            "SELECT CASE 2.0 WHEN 1 THEN 'one' WHEN 2.0 THEN 'two' ELSE 'more' END",
            Cell::Text("two".into()),
        ),
        (
            "SELECT CASE 1/0 WHEN 'a' THEN 'true' ELSE 'false' END",
            Cell::Text("false".into()),
        ),
        (
            "SELECT IF(1,CAST(1111111111111111111 AS UNSIGNED),1)",
            Cell::Int(1111111111111111111),
        ),
    ] {
        assert_eq!(
            sql(&mut session, query).rows,
            vec![vec![expected]],
            "{query}"
        );
    }
    let result = sql(&mut session, "SELECT IF(1,1,2.5)");
    assert_eq!(result.columns[0].kind, "decimal");
    assert_eq!(result.columns[0].length, Some(20));
    assert_eq!(result.columns[0].scale, Some(1));
    assert_eq!(result.rows, vec![vec![Cell::Decimal("1.0".into())]]);
    for (query, expected, precision, scale) in [
        (
            "SELECT CASE WHEN 'USD'='RMB' THEN CAST(-58140.00 AS DECIMAL(23,2)) ELSE 7.01970*CAST(-58140.00 AS DECIMAL(23,2)) END",
            "-408125.3580000",
            38,
            7,
        ),
        (
            "SELECT IFF(1,CAST(-58140.00 AS DECIMAL(23,2)),7.01970*CAST(-58140.00 AS DECIMAL(23,2)))",
            "-58140.0000000",
            38,
            7,
        ),
        (
            "SELECT CASE WHEN 1=1 THEN CAST(1 AS DECIMAL(38,0)) ELSE CAST(0 AS DECIMAL(38,20)) END",
            "1.00000000000000000000",
            58,
            20,
        ),
        (
            "SELECT COALESCE(CAST(1 AS DECIMAL(38,0)),CAST(0.5 AS DECIMAL(30,30)))",
            "1.000000000000000000000000000000",
            68,
            30,
        ),
        (
            "SELECT COALESCE(CAST(12345678901234567890123456789012345678 AS DECIMAL(38,0)),CAST(0.5 AS DECIMAL(30,30)))",
            "12345678901234567890123456789012345678.000000000000000000000000000000",
            68,
            30,
        ),
        (
            "SELECT COALESCE(NULL,1,CAST(0.5 AS DECIMAL(10,5)))",
            "1.00000",
            24,
            5,
        ),
        (
            "SELECT COALESCE(NULL,CAST(1.23 AS DECIMAL(23,2)),CAST(4.56780 AS DECIMAL(38,7)))",
            "1.2300000",
            38,
            7,
        ),
    ] {
        let result = sql(&mut session, query);
        assert_eq!(result.columns[0].kind, "decimal", "{query}");
        assert_eq!(result.columns[0].length, Some(precision), "{query}");
        assert_eq!(result.columns[0].scale, Some(scale), "{query}");
        assert_eq!(
            result.rows,
            vec![vec![Cell::Decimal(expected.into())]],
            "{query}"
        );
    }
    for query in [
        "SELECT IF(1,9223372036854775808,1)",
        "SELECT CASE WHEN 1 THEN 9223372036854775808 ELSE 1 END",
        "SELECT COALESCE(9223372036854775808,1)",
    ] {
        let error = session.execute(query, &[], false).unwrap_err();
        assert_eq!((error.code, error.state), (1690, "22001"), "{query}");
        assert!(error.message.contains("9223372036854775808"), "{query}");
    }
    sql(
        &mut session,
        "CREATE TABLE source(bt INTEGER,i8u BIGINT UNSIGNED,i8s BIGINT)",
    );
    sql(
        &mut session,
        "INSERT INTO source VALUES(1,0,-9223372036854775808),(1,18446744073709551615,9223372036854775807)",
    );
    let error = session
        .execute("SELECT IF(bt,i8u,i8s) FROM source", &[], false)
        .unwrap_err();
    assert_eq!((error.code, error.state), (1690, "22001"));
    assert!(error.message.contains("18446744073709551615"));

    sql(&mut session, "CREATE TABLE agg(v DOUBLE)");
    sql(&mut session, "INSERT INTO agg VALUES(2.0)");
    assert_eq!(
        sql(
            &mut session,
            "SELECT MIN(CASE WHEN 1=1 THEN v ELSE NULL END) FROM agg"
        )
        .rows,
        vec![vec![Cell::Float(2.0)]]
    );
    sql(&mut session, "CREATE TABLE flags(id INT,b BOOL)");
    sql(
        &mut session,
        "INSERT INTO flags VALUES(1,NULL),(2,TRUE),(3,FALSE)",
    );
    let result = sql(
        &mut session,
        "SELECT COALESCE(b,200) FROM flags ORDER BY id",
    );
    assert_eq!(result.columns[0].kind, "boolean");
    assert_eq!(
        result.rows,
        vec![vec![Cell::Int(1)], vec![Cell::Int(1)], vec![Cell::Int(0)]]
    );
}

#[test]
fn conditional_temporal_text_and_json_results_use_mo_candidate_order() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    sql(
        &mut session,
        "CREATE TABLE temporal(id INT,d DATE,dt DATETIME(2),ts TIMESTAMP(6),s VARCHAR(20),j JSON)",
    );
    sql(
        &mut session,
        "INSERT INTO temporal VALUES(1,'2020-01-02','2020-01-02 03:04:05.12','2020-01-02 03:04:05.123456','text','{\"a\":1}'),(2,NULL,NULL,'2021-02-03 04:05:06.654321',NULL,NULL)",
    );
    let result = sql(
        &mut session,
        "SELECT COALESCE(d,dt) FROM temporal ORDER BY id",
    );
    assert_eq!(result.columns[0].kind, "datetime");
    assert_eq!(result.columns[0].scale, Some(2));
    assert_eq!(
        result.rows,
        vec![
            vec![Cell::DateTime("2020-01-02 00:00:00.000000".into())],
            vec![Cell::Null],
        ]
    );
    let result = sql(
        &mut session,
        "SELECT COALESCE(dt,ts) FROM temporal ORDER BY id",
    );
    assert_eq!(result.columns[0].kind, "datetime");
    assert_eq!(result.columns[0].scale, Some(6));
    assert_eq!(
        result.rows,
        vec![
            vec![Cell::DateTime("2020-01-02 03:04:05.120000".into())],
            vec![Cell::DateTime("2021-02-03 04:05:06.654321".into())],
        ]
    );
    let result = sql(
        &mut session,
        "SELECT COALESCE(CAST('2020-01-02 03:04:05.12' AS DATETIME(2)),CAST('2021-02-03 04:05:06.123456' AS DATETIME(6)))",
    );
    assert_eq!(result.columns[0].kind, "datetime");
    assert_eq!(result.columns[0].scale, Some(2));
    let result = sql(
        &mut session,
        "SELECT COALESCE(CAST('2020-01-02 03:04:05.12' AS TIMESTAMP(2)),CAST('2021-02-03 04:05:06.123456' AS TIMESTAMP(6)))",
    );
    assert_eq!(result.columns[0].kind, "timestamp");
    assert_eq!(result.columns[0].scale, Some(6));
    let result = sql(
        &mut session,
        "SELECT CASE WHEN 1 THEN CAST('2020-01-02 03:04:05.12' AS DATETIME(2)) ELSE CAST('2021-02-03 04:05:06.123456' AS DATETIME(6)) END",
    );
    assert_eq!(result.columns[0].kind, "datetime");
    assert_eq!(result.columns[0].scale, Some(2));
    let result = sql(
        &mut session,
        "SELECT IFF(1,CAST('2020-01-02 03:04:05.12' AS TIMESTAMP(2)),CAST('2021-02-03 04:05:06.123456' AS TIMESTAMP(6)))",
    );
    assert_eq!(result.columns[0].kind, "timestamp");
    assert_eq!(result.columns[0].scale, Some(2));
    let result = sql(
        &mut session,
        "SELECT CASE WHEN 1 THEN DATE'2020-01-02' ELSE CAST('2021-02-03 04:05:06.123456' AS DATETIME(6)) END",
    );
    assert_eq!(result.columns[0].kind, "datetime");
    assert_eq!(result.columns[0].scale, Some(0));
    let result = sql(
        &mut session,
        "SELECT COALESCE(CAST('01:02:03.12' AS TIME(2)),CAST('04:05:06.123456' AS TIME(6)))",
    );
    assert_eq!(result.columns[0].kind, "time");
    assert_eq!(result.columns[0].scale, Some(0));
    let result = sql(
        &mut session,
        "SELECT COALESCE(dt,'2022-10-01 10:10:10.999999') FROM temporal ORDER BY id",
    );
    assert_eq!(result.columns[0].kind, "varchar");
    assert_eq!(
        result.rows,
        vec![
            vec![Cell::Text("2020-01-02 03:04:05.12".into())],
            vec![Cell::Text("2022-10-01 10:10:10.999999".into())],
        ]
    );
    let result = sql(
        &mut session,
        "SELECT COALESCE(d,s) FROM temporal ORDER BY id",
    );
    assert_eq!(result.columns[0].kind, "varchar");
    assert_eq!(
        result.rows,
        vec![vec![Cell::Text("2020-01-02".into())], vec![Cell::Null]]
    );
    assert_eq!(
        sql(
            &mut session,
            "SELECT COALESCE(j,j) FROM temporal ORDER BY id"
        )
        .rows,
        vec![vec![Cell::Json("{\"a\": 1}".into())], vec![Cell::Null]]
    );
}

#[test]
fn conditional_views_bind_every_branch_and_reopen_with_their_types() {
    let mut fixture = Fixture::new();
    let mut session = fixture.session();
    sql(&mut session, "CREATE TABLE t(i INT)");
    sql(&mut session, "INSERT INTO t VALUES (NULL),(1),(2),(3)");
    sql(&mut session, "CREATE VIEW good AS SELECT i FROM t");
    sql(&mut session, "BEGIN");
    sql(
        &mut session,
        "CREATE VIEW cancelled AS SELECT IFNULL(i,0) AS n FROM t",
    );
    sql(&mut session, "ROLLBACK");
    let query = "SELECT CASE WHEN i IN (1,3) THEN 'odd' ELSE 'other' END AS label, COALESCE(i,0) AS n FROM t WHERE IFNULL(i,0)<>2";
    sql(&mut session, &format!("CREATE VIEW labels AS {query}"));
    let expected = sql(&mut session, &format!("{query} ORDER BY n"));
    assert_eq!(expected.rows.len(), 3);
    let read = "SELECT label,n FROM labels ORDER BY n";
    assert_eq!(sql(&mut session, read).rows, expected.rows);
    crate::common::check_view(
        &mut session,
        "CREATE VIEW bad AS SELECT IFNULL(i,0) AS x FROM t WHERE i BETWEEN 0 AND 1",
    );
    for invalid in [
        "CREATE VIEW bad AS SELECT CASE WHEN 1 THEN i ELSE missing END AS x FROM t",
        "CREATE VIEW bad AS SELECT i FROM t WHERE COALESCE(missing,0)=1",
    ] {
        assert!(session.execute(invalid, &[], false).is_err(), "{invalid}");
    }
    drop(session);
    drop(fixture.engine.take());
    fixture.engine = Some(mors_kernel::engine::Engine::open(&fixture.path).unwrap());
    let mut session = fixture.session();
    let prepared = session.execute(read, &[], true).unwrap();
    assert!(prepared.rows.is_empty());
    for (actual, wanted) in prepared.columns.iter().zip(&expected.columns) {
        assert_eq!(
            (&actual.name, &actual.kind, actual.length),
            (&wanted.name, &wanted.kind, wanted.length)
        );
    }
    assert_eq!(prepared.columns.len(), 2);
    assert_eq!(sql(&mut session, read).rows, expected.rows);
    assert_eq!(
        sql(&mut session, "SELECT COUNT(label) FROM labels").rows,
        vec![vec![Cell::Int(3)]]
    );
    assert_eq!(
        sql(&mut session, "SELECT COALESCE(i,0) FROM good")
            .rows
            .len(),
        4
    );
    for missing in ["bad", "cancelled"] {
        assert!(
            session
                .execute(&format!("SELECT * FROM {missing}"), &[], false)
                .is_err()
        );
    }
    sql(&mut session, "DROP TABLE t");
    assert!(session.execute(read, &[], false).is_err());
}
