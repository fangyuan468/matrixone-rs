mod common;

use common::{Fixture, sql};
use mors_kernel::engine::Cell;

#[test]
fn in_range_sql_boundaries_and_nulls() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    for (query, expected) in [
        ("SELECT IN_RANGE(TRUE,FALSE,TRUE,0)", Cell::Int(1)),
        ("SELECT IN_RANGE(TRUE,FALSE,TRUE,1)", Cell::Int(1)),
        ("SELECT IN_RANGE(TRUE,FALSE,TRUE,2)", Cell::Int(0)),
        ("SELECT IN_RANGE(TRUE,FALSE,TRUE,3)", Cell::Int(0)),
        ("SELECT IN_RANGE(1,1,10,0)", Cell::Int(1)),
        ("SELECT IN_RANGE(1,1,10,1)", Cell::Int(0)),
        ("SELECT IN_RANGE(1,1,10,2)", Cell::Int(1)),
        ("SELECT IN_RANGE(10,1,10,1)", Cell::Int(1)),
        ("SELECT IN_RANGE(10,1,10,2)", Cell::Int(0)),
        ("SELECT IN_RANGE(5,1,10,3)", Cell::Int(1)),
        ("SELECT IN_RANGE(5,1+0,9+1,1+1)", Cell::Int(1)),
        ("SELECT IN_RANGE(5,1,10,4)", Cell::Int(0)),
        ("SELECT IN_RANGE(1,1,10,1.9)", Cell::Int(0)),
        (
            "SELECT IN_RANGE(1.0000000000000000001,1.0000000000000000000,1.0000000000000000002,3)",
            Cell::Int(1),
        ),
        (
            "SELECT IN_RANGE(1.0000000000000000001,1,1.0000000000000000002,3)",
            Cell::Int(1),
        ),
        ("SELECT IN_RANGE(5,1e0,10e0,0)", Cell::Int(1)),
        ("SELECT IN_RANGE(NULL,1,10,0)", Cell::Null),
        ("SELECT IN_RANGE(NULL,10,1,0)", Cell::Int(0)),
        ("SELECT IN_RANGE(NULL,1,1,1)", Cell::Int(0)),
        ("SELECT IN_RANGE('b','a','c',0)", Cell::Int(1)),
    ] {
        let result = sql(&mut session, query);
        assert_eq!(result.rows, vec![vec![expected]], "{query}");
        assert_eq!(result.columns[0].kind, "boolean", "{query}");
    }
}

#[test]
fn in_range_sql_columns_and_invalid_arguments() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    sql(
        &mut session,
        "CREATE TABLE t(id INT, x INT, d DATE, n DECIMAL(10,2))",
    );
    sql(
        &mut session,
        "INSERT INTO t VALUES (1,1,'2022-01-01',1.10),(2,5,'2022-06-01',5.20),(3,10,'2022-12-31',10.30),(4,NULL,NULL,NULL)",
    );
    assert_eq!(
        sql(
            &mut session,
            "SELECT id FROM t WHERE IN_RANGE(x,1,10,3) ORDER BY id"
        )
        .rows,
        vec![vec![Cell::Int(2)]]
    );
    assert_eq!(
        sql(
            &mut session,
            "SELECT id FROM t WHERE IN_RANGE(d,'2022-01-01','2022-12-31',0) ORDER BY id"
        )
        .rows
        .len(),
        3
    );
    assert_eq!(
        sql(
            &mut session,
            "SELECT id FROM t WHERE IN_RANGE(n,1.10,10.30,0) ORDER BY id"
        )
        .rows
        .len(),
        3
    );
    for (query, code) in [
        ("SELECT IN_RANGE(1,2,3)", 20203),
        ("SELECT IN_RANGE(x,id,10,0) FROM t", 20203),
        ("SELECT IN_RANGE(x,1,id,0) FROM t", 20203),
        ("SELECT IN_RANGE(x,1,10,id) FROM t", 20301),
        ("SELECT IN_RANGE(x,NULL,10,0) FROM t", 20203),
    ] {
        assert_eq!(
            session.execute(query, &[], false).unwrap_err().code,
            code,
            "{query}"
        );
    }
    sql(&mut session, "CREATE TABLE u(x BIGINT, id BIGINT)");
    for query in [
        "SELECT IN_RANGE(x,id,10,0) FROM u",
        "SELECT IN_RANGE(x,1,id,0) FROM u",
        "SELECT IN_RANGE(x,NULL,10,0) FROM u",
    ] {
        assert_eq!(
            session.execute(query, &[], false).unwrap_err().code,
            20301,
            "{query}"
        );
    }
}

#[test]
fn in_range_rejects_invalid_flag_on_empty_table() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    sql(&mut session, "CREATE TABLE t(x INT)");
    assert!(
        session
            .execute("SELECT x FROM t WHERE IN_RANGE(x,1,10,256)", &[], false)
            .is_err()
    );
}

#[test]
fn in_range_rejects_invalid_constant_expression_on_empty_table() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    sql(&mut session, "CREATE TABLE t(x INT)");
    let error = session
        .execute("SELECT x FROM t WHERE IN_RANGE(x,1,10,255+1)", &[], false)
        .unwrap_err();
    assert_eq!((error.code, error.state), (1690, "HY000"));
    assert!(
        sql(
            &mut session,
            "SELECT x FROM t WHERE IN_RANGE(x,1+0,9+1,1+1)"
        )
        .rows
        .is_empty()
    );
}

#[test]
fn in_range_accepts_compatible_integer_bounds() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    sql(
        &mut session,
        "CREATE TABLE t(id TINYINT PRIMARY KEY, n TINYINT)",
    );
    sql(&mut session, "INSERT INTO t VALUES (5,5),(15,15),(1,NULL)");
    assert_eq!(
        sql(
            &mut session,
            "SELECT id,n FROM t WHERE IN_RANGE(id,1,10,0) ORDER BY id"
        )
        .rows,
        vec![
            vec![Cell::Int(1), Cell::Null],
            vec![Cell::Int(5), Cell::Int(5)]
        ]
    );
}

#[test]
fn in_range_rejects_inconsistent_character_targets() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    sql(&mut session, "CREATE TABLE t(c CHAR(8))");
    let error = session
        .execute("SELECT IN_RANGE(c, '', 'z', 0) FROM t", &[], false)
        .unwrap_err();
    assert_eq!((error.code, error.state), (20203, "HY000"));
    sql(&mut session, "INSERT INTO t VALUES ('b')");
    let error = session
        .execute("SELECT IN_RANGE(c, '', 'z', 0) FROM t", &[], false)
        .unwrap_err();
    assert_eq!((error.code, error.state), (20203, "HY000"));
}

#[test]
fn in_range_text_character_targets() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    sql(&mut session, "CREATE TABLE t(c TEXT)");
    let query = "SELECT IN_RANGE(c, '', 'z', 0) FROM t";
    let error = session.execute(query, &[], false).unwrap_err();
    assert_eq!((error.code, error.state), (20203, "HY000"));
    sql(&mut session, "INSERT INTO t VALUES ('b'), ('')");
    let error = session.execute(query, &[], false).unwrap_err();
    assert_eq!((error.code, error.state), (20203, "HY000"));
    assert_eq!(
        sql(
            &mut session,
            "SELECT IN_RANGE(c, 'a', 'z', 0) FROM t ORDER BY c"
        )
        .rows,
        vec![vec![Cell::Int(0)], vec![Cell::Int(1)]]
    );
    assert_eq!(
        sql(
            &mut session,
            "SELECT IN_RANGE(c, '', '', 0) FROM t ORDER BY c"
        )
        .rows,
        vec![vec![Cell::Int(1)], vec![Cell::Int(0)]]
    );
}

#[test]
fn in_range_promotes_with_two_float_bounds() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    assert_eq!(
        sql(
            &mut session,
            "SELECT IN_RANGE(9007199254740993, 9007199254740992e0, 9007199254740994e0, 1)"
        )
        .rows,
        vec![vec![Cell::Int(0)]]
    );
}
