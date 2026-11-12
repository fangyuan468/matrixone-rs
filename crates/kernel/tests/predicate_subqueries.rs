mod common;

use common::{Fixture, sql};
use mors_kernel::engine::Cell;

#[test]
fn independent_predicates_preserve_nulls_scopes_and_nested_queries() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    for statement in [
        "CREATE TABLE a(id INT, v VARCHAR(20))",
        "CREATE TABLE b(id INT, v VARCHAR(20))",
        "CREATE TABLE typed(j JSON, v VECF32(2))",
        "INSERT INTO a VALUES (1,'one'),(2,'two'),(NULL,'null')",
        "INSERT INTO b VALUES (1,'one'),(NULL,'null')",
    ] {
        sql(&mut session, statement);
    }
    assert_eq!(
        sql(
            &mut session,
            "SELECT EXISTS(SELECT id FROM b), NOT EXISTS(SELECT id FROM b WHERE id=9)"
        )
        .rows,
        vec![vec![Cell::Int(1), Cell::Int(1)]]
    );
    assert_eq!(
        sql(&mut session, "SELECT NULL IN (SELECT id FROM b WHERE id=9), NULL NOT IN (SELECT id FROM b WHERE id=9)").rows,
        vec![vec![Cell::Int(0), Cell::Int(1)]]
    );
    assert_eq!(
        sql(
            &mut session,
            "SELECT id, id IN (SELECT id FROM b), id NOT IN (SELECT id FROM b) FROM a ORDER BY v"
        )
        .rows,
        vec![
            vec![Cell::Null, Cell::Null, Cell::Null],
            vec![Cell::Int(1), Cell::Int(1), Cell::Int(0)],
            vec![Cell::Int(2), Cell::Null, Cell::Null],
        ]
    );
    assert_eq!(
        sql(&mut session, "SELECT 1 IN (SELECT NULL)").rows,
        vec![vec![Cell::Null]]
    );
    for statement in [
        "SELECT id FROM a WHERE id IN (SELECT id FROM b WHERE EXISTS(SELECT 1))",
        "SELECT x.id FROM (SELECT id FROM a) x WHERE x.id IN (SELECT id FROM b)",
        "SELECT a.id FROM a JOIN b ON a.id=b.id WHERE EXISTS(SELECT 1)",
    ] {
        assert_eq!(
            sql(&mut session, statement).rows,
            vec![vec![Cell::Int(1)]],
            "{statement}"
        );
    }
    assert_eq!(
        sql(
            &mut session,
            "SELECT COUNT(*) FROM a WHERE EXISTS(SELECT id FROM b WHERE id=1)"
        )
        .rows,
        vec![vec![Cell::Int(3)]]
    );
    for statement in [
        "SELECT COUNT(*) FROM a WHERE id IN (SELECT MAX(id) FROM b)",
        "SELECT COUNT(*) FROM a WHERE EXISTS(SELECT b.id FROM b JOIN a ON b.id=a.id)",
        "SELECT COUNT(*) FROM a WHERE EXISTS(SELECT 1 WHERE 'O''Brien'='O''Brien')",
    ] {
        let expected = if statement.contains("MAX(id)") { 1 } else { 3 };
        assert_eq!(
            sql(&mut session, statement).rows,
            vec![vec![Cell::Int(expected)]],
            "{statement}"
        );
    }
    assert_eq!(
        sql(
            &mut session,
            "SELECT id, COUNT(*) FROM a GROUP BY id HAVING id IN (SELECT id FROM b)"
        )
        .rows,
        vec![vec![Cell::Int(1), Cell::Int(1)]]
    );
    let statement = "SELECT id FROM a WHERE id IN (SELECT id FROM b WHERE id>?)";
    assert_eq!(session.execute(statement, &[], true).unwrap().parameters, 1);
    assert_eq!(
        session
            .execute(statement, &[Cell::Int(0)], false)
            .unwrap()
            .rows,
        vec![vec![Cell::Int(1)]]
    );
    for statement in [
        "SELECT id FROM a WHERE EXISTS(SELECT id FROM b WHERE b.id=a.id)",
        "SELECT (1,2) IN (SELECT id,id FROM b)",
        "SELECT 1 IN (SELECT id,v FROM b)",
        "SELECT (SELECT id FROM b)",
        "SELECT id FROM a WHERE id IN (SELECT v FROM b)",
        "SELECT id FROM a WHERE 1=0 AND EXISTS(SELECT id FROM missing)",
        "SELECT EXISTS(SELECT missing FROM b)",
        "SELECT 1 LIMIT (SELECT id FROM b)",
        "SELECT 1 LIMIT (EXISTS(SELECT id FROM b))",
        "SELECT EXISTS(SELECT id FROM b LIMIT 1 OFFSET 1)",
        "SELECT EXISTS(SELECT id FROM b UNION SELECT id FROM a)",
        "SELECT NULL IN (SELECT j FROM typed)",
        "SELECT NULL IN (SELECT v FROM typed)",
        "SELECT v IN (SELECT NULL) FROM typed",
        "CREATE VIEW v AS SELECT id FROM a WHERE EXISTS(SELECT id FROM b)",
        "DELETE FROM a WHERE EXISTS(SELECT id FROM b)",
    ] {
        assert!(
            session.execute(statement, &[], false).is_err(),
            "execute: {statement}"
        );
        assert!(
            session.execute(statement, &[], true).is_err(),
            "prepare: {statement}"
        );
    }
}

#[test]
fn exists_skips_only_unused_projection_values() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    sql(&mut session, "CREATE TABLE b(id INT)");
    sql(&mut session, "INSERT INTO b VALUES (1), (NULL)");
    sql(&mut session, "CREATE VIEW v AS SELECT id + 1 AS n FROM b");

    for statement in [
        "SELECT EXISTS(SELECT id + 9223372036854775807 FROM b)",
        "SELECT EXISTS(SELECT id + 9223372036854775807 FROM b ORDER BY id LIMIT 1)",
        "SELECT EXISTS(SELECT id + 9223372036854775807 FROM b GROUP BY id)",
        "SELECT EXISTS(SELECT MAX(id) + 9223372036854775807 FROM b)",
        "SELECT EXISTS(SELECT 1 FROM (SELECT id + 1 AS n FROM b) x WHERE x.n=2)",
        "SELECT EXISTS(SELECT 1 FROM v WHERE n=2)",
    ] {
        assert_eq!(
            sql(&mut session, statement).rows,
            vec![vec![Cell::Int(1)]],
            "{statement}"
        );
    }
    assert_eq!(
        sql(
            &mut session,
            "SELECT EXISTS(SELECT id + 9223372036854775807 FROM b LIMIT 0)"
        )
        .rows,
        vec![vec![Cell::Int(0)]]
    );
    for statement in [
        "SELECT EXISTS(SELECT DISTINCT id + 9223372036854775807 FROM b)",
        "SELECT EXISTS(SELECT id + 9223372036854775807 AS x FROM b ORDER BY x LIMIT 1)",
        "SELECT EXISTS(SELECT id + 9223372036854775807 FROM b ORDER BY 1 LIMIT 1)",
        "SELECT EXISTS(SELECT 1 FROM b GROUP BY id + 9223372036854775807)",
        "SELECT EXISTS(SELECT MAX(id + 9223372036854775807) FROM b)",
        "SELECT EXISTS(SELECT MAX(id) FROM b HAVING MAX(id) + 9223372036854775807 > 0)",
        "SELECT EXISTS(SELECT 1 FROM (SELECT id + 9223372036854775807 AS n FROM b) x WHERE x.n=2)",
        "SELECT EXISTS(SELECT id + 9223372036854775807 FROM b), 1 IN (SELECT id + 9223372036854775807 FROM b)",
    ] {
        assert!(
            session.execute(statement, &[], false).is_err(),
            "{statement}"
        );
    }
    for statement in [
        "SELECT EXISTS(SELECT id FROM b), 1 IN (SELECT id FROM b)",
        "SELECT 1 IN (SELECT id FROM b), EXISTS(SELECT id FROM b)",
    ] {
        assert_eq!(
            sql(&mut session, statement).rows,
            vec![vec![Cell::Int(1), Cell::Int(1)]],
            "{statement}"
        );
    }
}

#[test]
fn independent_subquery_count_is_bounded() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    let terms = (0..33)
        .map(|n| format!("EXISTS(SELECT {n})"))
        .collect::<Vec<_>>()
        .join(",");
    let error = session
        .execute(&format!("SELECT {terms}"), &[], true)
        .unwrap_err();
    assert_eq!(error.code, 1037);
}

#[test]
fn independent_subqueries_use_the_transaction_and_recheck_privileges() {
    let fixture = Fixture::new();
    let engine = fixture.engine.as_ref().unwrap();
    let mut admin = engine.session();
    for statement in [
        "CREATE DATABASE d",
        "CREATE TABLE d.a(id INT)",
        "CREATE TABLE d.b(id INT)",
        "INSERT INTO d.a VALUES(1)",
        "CREATE ROLE reader",
        "CREATE USER u IDENTIFIED BY 'synthetic' DEFAULT ROLE reader",
        "GRANT SELECT ON TABLE d.a TO reader",
    ] {
        sql(&mut admin, statement);
    }
    let identity = engine
        .internal_account_user("sys", "u", None)
        .unwrap()
        .unwrap()
        .session;
    let mut user = engine.session_for_user(identity).unwrap();
    let statement = "SELECT id FROM d.a WHERE EXISTS(SELECT id FROM d.b)";
    assert!(user.execute(statement, &[], true).is_err());
    assert!(user.execute(statement, &[], false).is_err());
    sql(&mut admin, "GRANT SELECT ON TABLE d.b TO reader");
    assert!(user.execute(statement, &[], true).is_ok());
    assert!(sql(&mut user, statement).rows.is_empty());
    sql(&mut admin, "REVOKE SELECT ON TABLE d.b FROM reader");
    assert!(user.execute(statement, &[], true).is_err());
    assert!(user.execute(statement, &[], false).is_err());

    sql(&mut admin, "BEGIN");
    sql(&mut admin, "INSERT INTO d.b VALUES(1)");
    assert_eq!(sql(&mut admin, statement).rows, vec![vec![Cell::Int(1)]]);
    sql(&mut admin, "ROLLBACK");
    assert!(sql(&mut admin, statement).rows.is_empty());

    engine.create_tenant_namespace(1).unwrap();
    let mut tenant = engine.session_for_tenant(1).unwrap();
    for statement in [
        "CREATE DATABASE d",
        "CREATE TABLE d.a(id INT)",
        "CREATE TABLE d.b(id INT)",
        "INSERT INTO d.a VALUES(2)",
        "INSERT INTO d.b VALUES(2)",
    ] {
        sql(&mut tenant, statement);
    }
    assert_eq!(sql(&mut tenant, statement).rows, vec![vec![Cell::Int(2)]]);
    assert!(sql(&mut admin, statement).rows.is_empty());
}

#[test]
fn independent_subquery_comparisons_are_bounded() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    sql(&mut session, "CREATE TABLE a(id INT)");
    sql(&mut session, "CREATE TABLE b(id INT)");
    let a = (0..1001).map(|_| "(0)").collect::<Vec<_>>().join(",");
    let b = (0..1001).map(|_| "(1)").collect::<Vec<_>>().join(",");
    sql(&mut session, &format!("INSERT INTO a VALUES {a}"));
    sql(&mut session, &format!("INSERT INTO b VALUES {b}"));
    let error = session
        .execute(
            "SELECT id FROM a WHERE id IN (SELECT id FROM b)",
            &[],
            false,
        )
        .unwrap_err();
    assert_eq!(error.code, 1037);
}
