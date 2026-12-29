use crate::common::{Fixture, sql};
use mors_kernel::engine::Cell;

#[test]
fn between_uses_inclusive_bounds_and_three_valued_logic() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    for (query, expected) in [
        ("SELECT 2 BETWEEN 1 AND 3", Cell::Int(1)),
        ("SELECT 2 BETWEEN 2 AND 3", Cell::Int(1)),
        ("SELECT 2 BETWEEN 3 AND 1", Cell::Int(0)),
        ("SELECT 'b' BETWEEN 'a' AND 'c'", Cell::Int(1)),
        ("SELECT 1 BETWEEN 0.5 AND 1.2", Cell::Int(1)),
        ("SELECT NULL BETWEEN 1 AND 3", Cell::Null),
        ("SELECT 1 BETWEEN NULL AND 3", Cell::Null),
        ("SELECT 1 BETWEEN 2 AND NULL", Cell::Int(0)),
        ("SELECT 4 BETWEEN NULL AND 3", Cell::Int(0)),
        ("SELECT 1 NOT BETWEEN 2 AND NULL", Cell::Int(1)),
        ("SELECT 4 NOT BETWEEN NULL AND 3", Cell::Int(1)),
        ("SELECT 1 NOT BETWEEN NULL AND 3", Cell::Null),
    ] {
        let reply = sql(&mut session, query);
        assert_eq!(reply.rows, vec![vec![expected]], "{query}");
        assert_eq!(reply.columns[0].kind, "boolean", "{query}");
    }
    assert_eq!(
        sql(&mut session, "SELECT 2 BETWEEN 1 AND 3").columns[0].name,
        "2 between 1 and 3"
    );
}

#[test]
fn between_filters_joins_and_writes_with_bound_parameters() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    sql(
        &mut session,
        "CREATE TABLE t(id INT PRIMARY KEY,x INT,lo INT,hi INT,s VARCHAR(10),d DATE)",
    );
    // Validation must happen even when no rows would be read or changed.
    assert!(
        session
            .execute("DELETE FROM t WHERE x BETWEEN 1 AND 'bad'", &[], false)
            .is_err()
    );
    assert!(
        session
            .execute("SELECT (1,2) BETWEEN (1,1) AND (1,3)", &[], false)
            .is_err()
    );
    sql(
        &mut session,
        "INSERT INTO t VALUES(1,1,2,NULL,'b','2022-06-01'),(2,4,NULL,3,'a','2022-07-01'),(3,4,2,5,'c','2022-06-30'),(4,NULL,2,5,NULL,NULL)",
    );
    assert_eq!(
        sql(
            &mut session,
            "SELECT id,x BETWEEN lo AND hi AS p FROM t ORDER BY id"
        )
        .rows,
        vec![
            vec![Cell::Int(1), Cell::Int(0)],
            vec![Cell::Int(2), Cell::Int(0)],
            vec![Cell::Int(3), Cell::Int(1)],
            vec![Cell::Int(4), Cell::Null]
        ]
    );
    assert_eq!(
        sql(
            &mut session,
            "SELECT id FROM t WHERE d BETWEEN '2022-06-01' AND '2022-06-30' ORDER BY id"
        )
        .rows,
        vec![vec![Cell::Int(1)], vec![Cell::Int(3)]]
    );
    assert_eq!(
        sql(
            &mut session,
            "SELECT a.id FROM t a JOIN t b ON a.id=b.id WHERE a.s BETWEEN 'a' AND 'b' ORDER BY a.id"
        )
        .rows,
        vec![vec![Cell::Int(1)], vec![Cell::Int(2)]]
    );
    let query = "SELECT id FROM t WHERE x BETWEEN ? AND 5 ORDER BY id";
    assert_eq!(session.execute(query, &[], true).unwrap().parameters, 1);
    assert_eq!(
        session.execute(query, &[Cell::Int(2)], false).unwrap().rows,
        vec![vec![Cell::Int(2)], vec![Cell::Int(3)]]
    );
    assert_eq!(
        sql(&mut session, "UPDATE t SET x=9 WHERE id BETWEEN 2 AND 3").affected,
        2
    );
    assert_eq!(
        sql(&mut session, "DELETE FROM t WHERE id NOT BETWEEN 1 AND 3").affected,
        1
    );
}

#[test]
fn view_filters_and_projections_support_between() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    sql(&mut session, "CREATE TABLE t(id INT)");
    sql(&mut session, "INSERT INTO t VALUES(NULL),(1),(3),(5)");
    for ddl in [
        "CREATE VIEW range_filter AS SELECT id FROM t WHERE id BETWEEN 1 AND 3",
        "CREATE VIEW range_projection AS SELECT id BETWEEN 1 AND 3 AS p FROM t",
    ] {
        crate::common::check_view(&mut session, ddl);
    }
    sql(
        &mut session,
        "CREATE VIEW ok AS SELECT id FROM t WHERE id > 1",
    );
    assert!(session.execute("SELECT * FROM ok", &[], false).is_ok());
}
