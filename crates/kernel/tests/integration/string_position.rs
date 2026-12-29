use crate::common::{Fixture, sql};
use mors_kernel::engine::Cell;

fn text(value: &str) -> Cell {
    Cell::Text(value.into())
}

#[test]
fn position_uses_locate_conversion_unicode_nulls_and_labels() {
    let fixture = Fixture::new();
    let mut s = fixture.session();
    let reply = sql(
        &mut s,
        "SELECT POSITION('World' IN 'Hello World'),position('好' IN '你好'),PoSiTiOn('ſ' IN 'S'),POSITION('ß' IN 'SS'),POSITION('' IN ''),POSITION(NULL IN 'a'),POSITION('a' IN NULL),POSITION(X'00' IN X'ff00'),POSITION(12 IN 3124),POSITION('ᾀ' IN 'xᾈ')",
    );
    assert_eq!(
        reply.rows,
        vec![vec![
            Cell::Int(7),
            Cell::Int(2),
            Cell::Int(1),
            Cell::Int(0),
            Cell::Int(1),
            Cell::Null,
            Cell::Null,
            Cell::Int(2),
            Cell::Int(2),
            Cell::Int(2)
        ]]
    );
    assert_eq!(reply.columns[0].name, "POSITION(World, Hello World)");
    assert_eq!(reply.columns[1].name, "position(好, 你好)");
    assert_eq!(reply.columns[2].name, "PoSiTiOn(ſ, S)");
    assert!(reply.columns.iter().all(|c| c.kind == "int"));
    assert_eq!(
        sql(
            &mut s,
            "SELECT POSITION(CONCAT('a','b') IN LOWER('XAB')),POSITION('a' IN 'a') IN (1,2)"
        )
        .rows,
        vec![vec![Cell::Int(2), Cell::Int(1)]]
    );
    crate::common::check_view(&mut s, "CREATE VIEW pv AS SELECT POSITION('a' IN 'a') AS p");
    for query in [
        "SELECT POSITION('a','a')",
        "SELECT POSITION('a' IN 'a',1)",
        "SELECT POSITION('a')",
        "SELECT POSITION()",
        "SELECT POSITION('a' IN 'a' FROM 1)",
        "SELECT POSITION(missing IN 'a')",
    ] {
        assert!(s.execute(query, &[], false).is_err(), "{query}");
    }
}

#[test]
fn position_binds_parameters_and_composes_with_writes_and_aggregates() {
    let fixture = Fixture::new();
    let mut s = fixture.session();
    sql(
        &mut s,
        "CREATE TABLE ps(id INT PRIMARY KEY,s VARCHAR(32),n INT)",
    );
    sql(
        &mut s,
        "INSERT INTO ps VALUES(1,'你好',POSITION('好' IN '你好')),(2,NULL,0)",
    );
    let query = "SELECT POSITION(? IN s) FROM ps WHERE id=?";
    assert_eq!(s.execute(query, &[], true).unwrap().parameters, 2);
    assert_eq!(
        s.execute(query, &[text("好"), Cell::Int(1)], false)
            .unwrap()
            .rows,
        vec![vec![Cell::Int(2)]]
    );
    assert_eq!(
        s.execute(
            query,
            &[text("x'); DROP TABLE ps; --"), Cell::Int(1)],
            false
        )
        .unwrap()
        .rows,
        vec![vec![Cell::Int(0)]]
    );
    sql(
        &mut s,
        "UPDATE ps SET n=POSITION('你' IN s) WHERE POSITION('好' IN s)=2",
    );
    assert_eq!(
        sql(&mut s, "SELECT SUM(POSITION('好' IN s)),MAX(n) FROM ps").rows,
        vec![vec![Cell::Int(2), Cell::Int(1)]]
    );
    sql(&mut s, "BEGIN");
    sql(&mut s, "UPDATE ps SET n=POSITION('好' IN s)");
    sql(&mut s, "ROLLBACK");
    assert_eq!(
        sql(&mut s, "SELECT n FROM ps ORDER BY id").rows,
        vec![vec![Cell::Int(1)], vec![Cell::Int(0)]]
    );
}

#[test]
fn explain_scalar_binds_without_evaluation_and_prepares_parameters() {
    let fixture = Fixture::new();
    let mut s = fixture.session();
    let expected = vec![
        vec![text("Project")],
        vec![text("  ->  Values Scan \"*VALUES*\" ")],
    ];
    for query in [
        "EXPLAIN SELECT POSITION('World' IN 'Hello World')",
        "EXPLAIN SELECT BIN('bad'),1+2,REPEAT('a',65535)",
    ] {
        let reply = sql(&mut s, query);
        assert_eq!(reply.rows, expected);
        assert_eq!(reply.columns[0].name, "TP QUERY PLAN");
        assert_eq!(reply.columns[0].kind, "text");
    }
    assert!(s.execute("SELECT BIN('bad')", &[], false).is_err());
    let query = "EXPLAIN SELECT POSITION(? IN ?)";
    let prepared = s.execute(query, &[], true).unwrap();
    assert_eq!(prepared.parameters, 2);
    assert!(prepared.rows.is_empty());
    assert_eq!(
        s.execute(query, &[text("好"), text("你好")], false)
            .unwrap()
            .rows,
        expected
    );
    assert!(s.execute(query, &[text("好")], false).is_err());
    for query in [
        "EXPLAIN SELECT missing",
        "EXPLAIN SELECT unknown_function(1)",
        "EXPLAIN SELECT 1 FROM dual",
        "EXPLAIN SELECT 1 WHERE TRUE",
        "EXPLAIN SELECT DISTINCT 1",
        "EXPLAIN SELECT 1 LIMIT 1",
        "EXPLAIN SELECT 1 ORDER BY 1",
        "EXPLAIN SELECT 1 UNION SELECT 2",
        "EXPLAIN SELECT COUNT(*)",
        "EXPLAIN SELECT (SELECT 1)",
        "EXPLAIN SELECT EXISTS(SELECT 1)",
        "EXPLAIN SELECT 1 IN (SELECT 1)",
        "EXPLAIN ANALYZE SELECT 1",
        "EXPLAIN VERBOSE SELECT 1",
        "EXPLAIN FORMAT=JSON SELECT 1",
        "EXPLAIN EXPLAIN SELECT 1",
        "EXPLAIN DELETE FROM ps",
    ] {
        for prepare in [false, true] {
            assert!(
                s.execute(query, &[], prepare).is_err(),
                "{query}, prepare={prepare}"
            );
        }
    }
}
