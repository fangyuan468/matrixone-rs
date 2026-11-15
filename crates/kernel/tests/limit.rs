mod common;
use common::{Fixture, sql};
use mors_kernel::engine::Cell;

#[test]
fn limit_offset_uint64_and_ordering() {
    let f = Fixture::new();
    let mut s = f.session();
    sql(&mut s, "CREATE TABLE t(a INT PRIMARY KEY, b INT)");
    sql(
        &mut s,
        "INSERT INTO t VALUES(1,40),(2,30),(3,20),(4,10),(5,0)",
    );
    assert_eq!(
        sql(&mut s, "SELECT a FROM t ORDER BY a LIMIT 1,2").rows,
        vec![vec![Cell::Int(2)], vec![Cell::Int(3)]]
    );
    assert_eq!(
        sql(&mut s, "SELECT a FROM t ORDER BY a LIMIT 2 OFFSET 1").rows,
        vec![vec![Cell::Int(2)], vec![Cell::Int(3)]]
    );
    assert_eq!(
        sql(&mut s, "SELECT a FROM t LIMIT 0,18446744073709551615")
            .rows
            .len(),
        5
    );
    assert!(
        sql(
            &mut s,
            "SELECT a FROM t LIMIT 18446744073709551615,18446744073709551615"
        )
        .rows
        .is_empty()
    );
    assert!(
        sql(
            &mut s,
            "SELECT a FROM t ORDER BY a LIMIT 18446744073709551615,0"
        )
        .rows
        .is_empty()
    );
    assert_eq!(
        sql(&mut s, "SELECT a FROM t ORDER BY b DESC LIMIT 1,2").rows,
        vec![vec![Cell::Int(2)], vec![Cell::Int(3)]]
    );
    for (statement, message) in [
        (
            "SELECT a FROM t LIMIT -1,18446744073709551615",
            "SQL syntax error: OFFSET must be a non-negative integer",
        ),
        (
            "SELECT a FROM t LIMIT 0,-1",
            "SQL syntax error: LIMIT must be a non-negative integer",
        ),
    ] {
        let error = s.execute(statement, &[], false).unwrap_err();
        assert_eq!(error.message, message);
    }
}

#[test]
fn bounded_top_n_equal_keys_follow_mo_heap_semantics() {
    let f = Fixture::new();
    let mut s = f.session();
    sql(&mut s, "CREATE TABLE ties(k INT, v INT)");
    sql(
        &mut s,
        "INSERT INTO ties VALUES(0,0),(1,1),(1,2),(1,3),(1,4),(1,5),(2,6)",
    );
    let rows = |values: &[(i64, i64)]| {
        values
            .iter()
            .map(|&(k, v)| vec![Cell::Int(k), Cell::Int(v)])
            .collect::<Vec<_>>()
    };
    assert_eq!(
        sql(&mut s, "SELECT k,v FROM ties ORDER BY k LIMIT 5").rows,
        rows(&[(0, 0), (1, 2), (1, 3), (1, 4), (1, 1)])
    );
    assert_eq!(
        sql(&mut s, "SELECT k,v FROM ties ORDER BY k LIMIT 3 OFFSET 1").rows,
        rows(&[(1, 2), (1, 3), (1, 1)])
    );
    assert_eq!(
        sql(&mut s, "SELECT k,v FROM ties ORDER BY k LIMIT 1 OFFSET 2").rows,
        rows(&[(1, 1)])
    );
    assert_eq!(
        sql(&mut s, "SELECT k,v FROM ties ORDER BY k DESC LIMIT 4").rows,
        rows(&[(2, 6), (1, 2), (1, 3), (1, 1)])
    );
    assert_eq!(
        sql(
            &mut s,
            "SELECT k,v FROM ties ORDER BY k DESC,v DESC LIMIT 4"
        )
        .rows,
        rows(&[(2, 6), (1, 5), (1, 4), (1, 3)])
    );
    assert_eq!(
        sql(&mut s, "SELECT k,v FROM ties ORDER BY k").rows,
        rows(&[(0, 0), (1, 1), (1, 2), (1, 3), (1, 4), (1, 5), (2, 6)])
    );
}

#[test]
fn large_series_derived_count_and_ordered_offsets() {
    let f = Fixture::new();
    let mut s = f.session();
    sql(&mut s, "CREATE TABLE t(a INT PRIMARY KEY, b INT)");
    sql(
        &mut s,
        "INSERT INTO t SELECT result,1 FROM generate_series(1,100005)g",
    );
    assert_eq!(
        sql(
            &mut s,
            "SELECT count(*) FROM (SELECT a FROM t LIMIT 200,900000)a"
        )
        .rows,
        vec![vec![Cell::Int(99_805)]]
    );
    assert_eq!(
        sql(&mut s, "SELECT a FROM t ORDER BY a LIMIT 100000,2").rows,
        vec![vec![Cell::Int(100_001)], vec![Cell::Int(100_002)]]
    );
    assert_eq!(
        sql(&mut s, "SELECT a FROM t ORDER BY a DESC LIMIT 2,2").rows,
        vec![vec![Cell::Int(100_003)], vec![Cell::Int(100_002)]]
    );
}

#[test]
fn insert_select_write_set_is_not_a_client_result() {
    let f = Fixture::new();
    let mut s = f.session();
    sql(&mut s, "CREATE TABLE t(a INT PRIMARY KEY, b VARCHAR)");
    sql(
        &mut s,
        "INSERT INTO t SELECT result,repeat('abcdefg',2000) FROM generate_series(1,1500)g",
    );
    assert_eq!(
        sql(
            &mut s,
            "SELECT a,left(b,3) FROM t ORDER BY a DESC LIMIT 1498,2"
        )
        .rows,
        vec![
            vec![Cell::Int(2), Cell::Text("abc".into())],
            vec![Cell::Int(1), Cell::Text("abc".into())],
        ]
    );
    let duplicate = s
        .execute(
            "INSERT INTO t SELECT 1,'duplicate' FROM generate_series(1,10)g",
            &[],
            false,
        )
        .unwrap_err();
    assert_eq!(duplicate.code, 1062);
    assert_eq!(
        sql(&mut s, "SELECT count(*) FROM t").rows,
        vec![vec![Cell::Int(1500)]]
    );
    let result = s.execute("SELECT b FROM t", &[], false).unwrap_err();
    assert_eq!(result.code, 1037);
    assert_eq!(
        result.message,
        "result/sort exceeds 4 MiB; reduce projection or data"
    );
}
