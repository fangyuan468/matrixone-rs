mod common;

use common::{Fixture, sql};
use mors_kernel::engine::Cell;

#[test]
fn components_use_calendar_and_duration_types() {
    let fixture = Fixture::new();
    let mut s = fixture.session();
    sql(
        &mut s,
        "CREATE TABLE t(id INT PRIMARY KEY, d DATE, dt DATETIME(6), ts TIMESTAMP(6), tm TIME(6))",
    );
    sql(
        &mut s,
        "INSERT INTO t VALUES(1,'2024-02-29','2024-02-29 23:59:58.123456','2024-02-29 23:59:58.123456','-26:05:06.123456'),(2,NULL,NULL,NULL,NULL)",
    );
    let r = sql(
        &mut s,
        "SELECT YEAR(d),MONTH(d),DAY(d),DAYOFMONTH(d),DAYOFWEEK(d),DAYOFYEAR(d),WEEKDAY(d),QUARTER(d),HOUR(dt),MINUTE(dt),SECOND(dt),MICROSECOND(dt),HOUR(tm),MINUTE(tm),SECOND(tm),MICROSECOND(tm) FROM t WHERE id=1",
    );
    assert_eq!(
        r.rows,
        vec![vec![
            Cell::Int(2024),
            Cell::Int(2),
            Cell::Int(29),
            Cell::Int(29),
            Cell::Int(5),
            Cell::Int(60),
            Cell::Int(3),
            Cell::Int(1),
            Cell::Int(23),
            Cell::Int(59),
            Cell::Int(58),
            Cell::Int(123456),
            Cell::Int(2),
            Cell::Int(5),
            Cell::Int(6),
            Cell::Int(-123456),
        ]]
    );
    assert_eq!(
        r.columns
            .iter()
            .map(|c| c.kind.as_str())
            .collect::<Vec<_>>(),
        vec![
            "int", "uint8", "uint8", "uint8", "int", "uint16", "int", "uint8", "uint8", "uint8",
            "uint8", "int", "uint8", "uint8", "uint8", "int",
        ]
    );
    assert_eq!(
        sql(
            &mut s,
            "SELECT YEAR(d),MONTH(dt),MICROSECOND(tm) FROM t WHERE id=2"
        )
        .rows,
        vec![vec![Cell::Null, Cell::Null, Cell::Null]]
    );
    assert_eq!(
        sql(&mut s, "SELECT id FROM t WHERE MONTH(d)=2").rows,
        vec![vec![Cell::Int(1)]]
    );
}

#[test]
fn text_null_errors_and_parameters_follow_the_supported_boundary() {
    let fixture = Fixture::new();
    let mut s = fixture.session();
    assert_eq!(sql(&mut s, "SELECT YEAR('2024-02-29 23:59:58.123456'),MONTH(20240229),DAYOFYEAR('2024-02-29'),MICROSECOND('-12:34:56.123456')").rows,
               vec![vec![Cell::Int(2024),Cell::Int(2),Cell::Int(60),Cell::Int(-123456)]]);
    assert_eq!(
        sql(
            &mut s,
            "SELECT MONTH('bad'),DAYOFYEAR('bad'),MICROSECOND('bad'),MICROSECOND(''),YEAR(NULL)"
        )
        .rows,
        vec![vec![
            Cell::Null,
            Cell::Null,
            Cell::Null,
            Cell::Null,
            Cell::Null
        ]]
    );
    for (query, code) in [
        ("SELECT YEAR('bad')", 20203),
        ("SELECT HOUR('15:30:45')", 20203),
    ] {
        assert_eq!(
            s.execute(query, &[], false).unwrap_err().code,
            code,
            "{query}"
        );
    }
    for query in [
        "SELECT DAYOFYEAR(20240229)",
        "SELECT YEAR(CAST('12:00:00' AS TIME))",
        "SELECT HOUR('2024-02-29 00:00:00.1234567')",
        "SELECT YEAR()",
        "SELECT YEAR('2024-01-01','2024-01-02')",
    ] {
        assert!(s.execute(query, &[], false).is_err(), "{query}");
    }
    for query in [
        "SET @x=YEAR()",
        "SET @x=YEAR('2024-01-01','2024-01-02')",
        "SET @x=DAYOFYEAR(20240229)",
        "SET @x=MONTH(CAST(NULL AS TIME))",
        "SELECT 1 LIMIT YEAR()",
    ] {
        assert!(s.execute(query, &[], false).is_err(), "{query}");
    }
    assert_eq!(sql(&mut s, "SELECT 1").rows, vec![vec![Cell::Int(1)]]);
    let query = "SELECT YEAR(?) AS y, HOUR(?) AS h";
    assert_eq!(s.execute(query, &[], true).unwrap().parameters, 2);
    assert_eq!(
        s.execute(
            query,
            &[
                Cell::Text("2024-02-29".into()),
                Cell::Text("2024-02-29 12:34:56".into())
            ],
            false
        )
        .unwrap()
        .rows,
        vec![vec![Cell::Int(2024), Cell::Int(12)]]
    );
}

#[test]
fn timestamps_use_the_session_zone_and_new_functions_do_not_persist_in_views() {
    let fixture = Fixture::new();
    let mut s = fixture.session();
    sql(&mut s, "CREATE TABLE t(ts TIMESTAMP(6), dt DATETIME(6))");
    sql(
        &mut s,
        "INSERT INTO t VALUES('2024-02-29 23:59:58.123456','2024-02-29 23:59:58.123456')",
    );
    sql(&mut s, "SET time_zone='+08:00'");
    assert_eq!(sql(&mut s, "SELECT YEAR(ts),MONTH(ts),DAYOFMONTH(ts),HOUR(ts),MICROSECOND(ts),MONTH(dt),HOUR(dt) FROM t").rows,
               vec![vec![Cell::Int(2024),Cell::Int(3),Cell::Int(1),Cell::Int(7),Cell::Int(123456),Cell::Int(2),Cell::Int(23)]]);
    sql(&mut s, "SET time_zone='-05:00'");
    assert_eq!(
        sql(&mut s, "SELECT MONTH(ts),DAYOFMONTH(ts),HOUR(ts) FROM t").rows,
        vec![vec![Cell::Int(2), Cell::Int(29), Cell::Int(18)]]
    );
    for query in [
        "CREATE VIEW v AS SELECT YEAR(ts) AS y FROM t",
        "CREATE VIEW v AS SELECT ts FROM t WHERE MONTH(ts)=2",
    ] {
        assert!(s.execute(query, &[], false).is_err(), "{query}");
    }
}
