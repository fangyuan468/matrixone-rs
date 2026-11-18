mod common;

use common::{Fixture, sql};
use mors_kernel::engine::{Cell, Engine};

fn ids(rows: Vec<Vec<Cell>>) -> Vec<i64> {
    rows.into_iter()
        .map(|row| match row.first() {
            Some(Cell::Int(value)) => *value,
            other => panic!("expected integer id, got {other:?}"),
        })
        .collect()
}

fn fixture_with_rows() -> (Fixture, mors_kernel::engine::Session) {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    sql(
        &mut session,
        "CREATE TABLE t(id INT PRIMARY KEY,a INT,b INT)",
    );
    sql(
        &mut session,
        "INSERT INTO t VALUES(1,NULL,2),(2,20,NULL),(3,10,1),(4,NULL,1),(5,20,0)",
    );
    (fixture, session)
}

#[test]
fn explicit_null_positions_cover_full_sort_topn_and_prepare() {
    let (_fixture, mut s) = fixture_with_rows();

    assert_eq!(
        ids(sql(
            &mut s,
            "SELECT id FROM t ORDER BY a DESC NULLS FIRST,b ASC NULLS LAST,id ASC"
        )
        .rows),
        vec![4, 1, 5, 2, 3]
    );
    assert_eq!(
        ids(sql(
            &mut s,
            "SELECT id FROM t ORDER BY a ASC NULLS LAST,b DESC NULLS FIRST,id DESC"
        )
        .rows),
        vec![3, 2, 5, 1, 4]
    );
    assert_eq!(
        ids(sql(&mut s, "SELECT id FROM t ORDER BY a ASC,id ASC").rows),
        vec![1, 4, 3, 2, 5]
    );
    assert_eq!(
        ids(sql(&mut s, "SELECT id FROM t ORDER BY a DESC,id ASC").rows),
        vec![2, 5, 3, 1, 4]
    );

    assert_eq!(
        ids(sql(
            &mut s,
            "SELECT id FROM t ORDER BY a DESC NULLS FIRST,id ASC LIMIT 3 OFFSET 1"
        )
        .rows),
        vec![4, 2, 5]
    );
    assert_eq!(
        ids(sql(
            &mut s,
            "SELECT id FROM t ORDER BY id DESC NULLS FIRST LIMIT 2"
        )
        .rows),
        vec![5, 4]
    );

    sql(
        &mut s,
        "PREPARE null_order FROM 'SELECT id FROM t ORDER BY a ASC NULLS LAST,id ASC LIMIT 2'",
    );
    assert_eq!(ids(sql(&mut s, "EXECUTE null_order").rows), vec![3, 2]);

    for statement in [
        "SELECT id FROM t ORDER BY a ASC WITH FILL",
        "SELECT id FROM t ORDER BY a ASC NULLS FIRST LAST",
    ] {
        assert!(s.execute(statement, &[], false).is_err(), "{statement}");
    }
}

#[test]
fn null_positions_apply_to_derived_union_join_and_aggregate() {
    let (_fixture, mut s) = fixture_with_rows();

    assert_eq!(
        ids(sql(
            &mut s,
            "SELECT id FROM (SELECT id,a FROM t) d ORDER BY a ASC NULLS LAST,id DESC LIMIT 2"
        )
        .rows),
        vec![3, 5]
    );
    assert_eq!(
        ids(sql(&mut s, "SELECT id,a FROM t WHERE id<=2 UNION ALL SELECT id,a FROM t WHERE id>=3 ORDER BY a DESC NULLS FIRST,id ASC").rows),
        vec![1, 4, 2, 5, 3]
    );

    sql(&mut s, "CREATE TABLE r(id INT PRIMARY KEY,note INT)");
    sql(&mut s, "INSERT INTO r VALUES(1,10),(2,NULL),(5,20)");
    assert_eq!(
        ids(sql(
            &mut s,
            "SELECT t.id FROM t LEFT JOIN r ON r.id=t.id ORDER BY r.note DESC NULLS FIRST,t.id ASC"
        )
        .rows),
        vec![2, 3, 4, 5, 1]
    );
    assert_eq!(
        sql(
            &mut s,
            "SELECT a,count(*) FROM t GROUP BY a ORDER BY a ASC NULLS LAST",
        )
        .rows,
        vec![
            vec![Cell::Int(10), Cell::Int(1)],
            vec![Cell::Int(20), Cell::Int(2)],
            vec![Cell::Null, Cell::Int(2)],
        ]
    );
}

#[test]
fn ctas_uses_explicit_null_order_without_changing_storage() {
    let mut fixture = Fixture::new();
    let mut s = fixture.session();
    sql(&mut s, "CREATE TABLE source(id INT PRIMARY KEY,a INT)");
    sql(
        &mut s,
        "INSERT INTO source VALUES(1,NULL),(2,20),(3,10),(4,NULL),(5,20)",
    );
    sql(
        &mut s,
        "CREATE TABLE copied AS SELECT id,a FROM source ORDER BY a DESC NULLS FIRST,id ASC",
    );
    assert_eq!(
        ids(sql(&mut s, "SELECT id FROM copied").rows),
        vec![1, 4, 2, 5, 3]
    );

    drop(s);
    fixture.engine.take();
    fixture.engine = Some(Engine::open(&fixture.path).unwrap());
    let mut s = fixture.session();
    assert_eq!(
        ids(sql(
            &mut s,
            "SELECT id FROM copied ORDER BY a ASC NULLS LAST,id ASC"
        )
        .rows),
        vec![3, 2, 5, 1, 4]
    );
}
