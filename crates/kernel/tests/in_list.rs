mod common;

use common::{Fixture, sql};
use mors_kernel::engine::Cell;

#[test]
fn scalar_and_row_membership_use_three_valued_logic() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    for (query, expected) in [
        ("SELECT 1 IN (1,2)", Cell::Int(1)),
        ("SELECT 3 IN (1,2)", Cell::Int(0)),
        ("SELECT 1 IN (1,NULL)", Cell::Int(1)),
        ("SELECT 2 IN (1,NULL)", Cell::Null),
        ("SELECT NULL IN (1,2)", Cell::Null),
        ("SELECT 1 NOT IN (1,NULL)", Cell::Int(0)),
        ("SELECT 2 NOT IN (1,NULL)", Cell::Null),
        ("SELECT 3 NOT IN (1,2)", Cell::Int(1)),
        ("SELECT (1,2) IN ((1,NULL),(1,2))", Cell::Int(1)),
        ("SELECT (1,2) IN ((1,NULL))", Cell::Null),
        ("SELECT (1,2) NOT IN ((1,NULL),(2,2))", Cell::Null),
        ("SELECT (1,NULL) IN ((2,2))", Cell::Int(0)),
        ("SELECT 1 IN (1.0,2)", Cell::Int(1)),
        ("SELECT 'a' IN ('a','b')", Cell::Int(1)),
        ("SELECT 'a' IN ('A','b')", Cell::Int(0)),
    ] {
        assert_eq!(
            sql(&mut session, query).rows,
            vec![vec![expected]],
            "{query}"
        );
    }
    for invalid in ["SELECT 1 IN (1,'bad')", "SELECT (1,2) IN ((1,2,3))"] {
        assert!(session.execute(invalid, &[], false).is_err(), "{invalid}");
    }
}

#[test]
fn membership_filters_writes_and_binds_prepared_values() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    sql(&mut session, "CREATE TABLE t(id INT PRIMARY KEY, v FLOAT)");
    // Type and row-shape errors must fail even on an empty table and before any write.
    for invalid in [
        "DELETE FROM t WHERE id IN (1,'bad')",
        "UPDATE t SET v=0 WHERE (id,v) IN ((1,2,3))",
    ] {
        assert!(session.execute(invalid, &[], false).is_err(), "{invalid}");
    }
    sql(&mut session, "INSERT INTO t VALUES(1,0.1),(2,0.2),(3,NULL)");
    assert_eq!(
        sql(
            &mut session,
            "SELECT id FROM t WHERE v IN (0.1,0.3) ORDER BY id"
        )
        .rows,
        vec![vec![Cell::Int(1)]]
    );
    assert_eq!(
        session
            .execute("SELECT id FROM t WHERE id IN (?,?) ORDER BY id", &[], true)
            .unwrap()
            .parameters,
        2
    );
    assert_eq!(
        session
            .execute(
                "SELECT id FROM t WHERE id IN (?,?) ORDER BY id",
                &[Cell::Int(1), Cell::Null],
                false
            )
            .unwrap()
            .rows,
        vec![vec![Cell::Int(1)]]
    );
    sql(
        &mut session,
        "PREPARE s FROM SELECT id FROM t WHERE id IN (?,?) ORDER BY id",
    );
    sql(&mut session, "SET @a=2, @b=3");
    assert_eq!(
        sql(&mut session, "EXECUTE s USING @a,@b").rows,
        vec![vec![Cell::Int(2)], vec![Cell::Int(3)]]
    );
    assert_eq!(
        sql(&mut session, "UPDATE t SET v=1 WHERE id IN (1,NULL)").affected,
        1
    );
    assert_eq!(
        sql(&mut session, "DELETE FROM t WHERE id NOT IN (1,NULL)").affected,
        0
    );
    assert_eq!(
        sql(&mut session, "DELETE FROM t WHERE id IN (2,3)").affected,
        2
    );
    assert_eq!(
        sql(&mut session, "SELECT id FROM t").rows,
        vec![vec![Cell::Int(1)]]
    );
}
