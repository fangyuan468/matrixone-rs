mod common;

use common::{Fixture, sql};
use mors_kernel::engine::Cell;

#[test]
fn derived_sources_preserve_binding_types_grouping_and_parameters() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    for statement in [
        "CREATE TABLE t(id INT, v INT)",
        "INSERT INTO t VALUES (1,10),(2,20),(3,NULL)",
    ] {
        sql(&mut session, statement);
    }
    let nested =
        "SELECT z.a FROM (SELECT y.id AS a FROM (SELECT id FROM t) y WHERE y.id>1) z ORDER BY z.a";
    let result = sql(&mut session, nested);
    assert_eq!(result.rows, vec![vec![Cell::Int(2)], vec![Cell::Int(3)]]);
    assert_eq!(result.columns[0].name, "a");
    assert_eq!(result.columns[0].kind, "int32");
    assert_eq!(
        sql(
            &mut session,
            "SELECT x.v,x.n FROM (SELECT v,COUNT(*) AS n FROM t GROUP BY v) x ORDER BY x.v"
        )
        .rows,
        vec![
            vec![Cell::Null, Cell::Int(1)],
            vec![Cell::Int(10), Cell::Int(1)],
            vec![Cell::Int(20), Cell::Int(1)]
        ]
    );
    assert_eq!(
        sql(
            &mut session,
            "SELECT COUNT(*) AS n FROM (SELECT id FROM t WHERE v IS NOT NULL) x"
        )
        .rows,
        vec![vec![Cell::Int(2)]]
    );
    assert_eq!(
        sql(
            &mut session,
            "SELECT x.a,x.b FROM (SELECT id,v FROM t) x(a,b) ORDER BY x.a"
        )
        .rows,
        vec![
            vec![Cell::Int(1), Cell::Int(10)],
            vec![Cell::Int(2), Cell::Int(20)],
            vec![Cell::Int(3), Cell::Null]
        ]
    );
    assert_eq!(
        sql(&mut session, "SELECT * FROM (SELECT a.id AS a,b.id AS b FROM t a JOIN t b ON a.id=b.id) x ORDER BY x.a").rows,
        vec![vec![Cell::Int(1),Cell::Int(1)], vec![Cell::Int(2),Cell::Int(2)], vec![Cell::Int(3),Cell::Int(3)]]
    );
    let statement = "SELECT x.id FROM (SELECT id FROM t WHERE id>?) x ORDER BY x.id";
    assert_eq!(session.execute(statement, &[], true).unwrap().parameters, 1);
    assert_eq!(
        session
            .execute(statement, &[Cell::Int(1)], false)
            .unwrap()
            .rows,
        vec![vec![Cell::Int(2)], vec![Cell::Int(3)]]
    );
    assert_eq!(
        sql(&mut session, "SELECT * FROM (SELECT NULL AS n) x").rows,
        vec![vec![Cell::Null]]
    );
    assert_eq!(
        sql(&mut session, "SELECT * FROM (SELECT id FROM t) ORDER BY id").rows,
        vec![vec![Cell::Int(1)], vec![Cell::Int(2)], vec![Cell::Int(3)]]
    );
    assert_eq!(
        session
            .execute("SELECT id FROM (SELECT id FROM t WHERE id>?)", &[], true)
            .unwrap()
            .parameters,
        1
    );
    assert_eq!(
        sql(
            &mut session,
            "SELECT * FROM (SELECT id FROM t LIMIT 1 OFFSET 1) x"
        )
        .rows,
        vec![vec![Cell::Int(2)]]
    );
    for invalid in [
        "SELECT * FROM (SELECT id,id FROM t) x",
        "SELECT * FROM (SELECT id FROM t) x(a,b)",
        "SELECT t.id FROM (SELECT id FROM t) x",
        "SELECT * FROM LATERAL (SELECT id FROM t) x",
        "CREATE VIEW v AS SELECT x.id FROM (SELECT id FROM t) x",
        "SELECT * FROM (SELECT COUNT(*) FROM t GROUP BY ?) x",
    ] {
        assert!(session.execute(invalid, &[], false).is_err(), "{invalid}");
        assert!(session.execute(invalid, &[], true).is_err(), "{invalid}");
    }
}

#[test]
fn derived_sources_isolate_tenants_and_stream_nested_rows() {
    let fixture = Fixture::new();
    let engine = fixture.engine.as_ref().unwrap();
    engine.create_tenant_namespace(1).unwrap();
    engine.create_tenant_namespace(2).unwrap();
    let mut a = engine.session_for_tenant(1).unwrap();
    let mut b = engine.session_for_tenant(2).unwrap();
    for (session, value) in [(&mut a, 11), (&mut b, 22)] {
        sql(session, "CREATE DATABASE d");
        sql(session, "CREATE TABLE d.t(v INT)");
        sql(session, &format!("INSERT INTO d.t VALUES({value})"));
        assert_eq!(
            sql(session, "SELECT * FROM (SELECT v FROM d.t) x").rows,
            vec![vec![Cell::Int(value)]]
        );
    }
    sql(&mut a, "CREATE TABLE d.large(v VARCHAR(30000))");
    sql(&mut a, "BEGIN");
    let value = Cell::Text("x".repeat(30000));
    for _ in 0..80 {
        a.execute(
            "INSERT INTO d.large VALUES(?)",
            std::slice::from_ref(&value),
            false,
        )
        .unwrap();
    }
    sql(&mut a, "COMMIT");
    let one = "SELECT * FROM (SELECT v FROM d.large) x";
    assert_eq!(sql(&mut a, one).rows.len(), 80);
    let two = "SELECT * FROM (SELECT * FROM (SELECT v FROM d.large) x) y";
    assert_eq!(sql(&mut a, two).rows.len(), 80);
    assert_eq!(
        sql(&mut b, "SELECT * FROM (SELECT v FROM d.t) x").rows,
        vec![vec![Cell::Int(22)]]
    );
}

#[test]
fn derived_sources_reauthorize_and_read_the_same_transaction_snapshot() {
    let fixture = Fixture::new();
    let mut admin = fixture.session();
    for statement in [
        "CREATE DATABASE d",
        "CREATE TABLE d.l(id INT)",
        "CREATE TABLE d.r(id INT)",
        "INSERT INTO d.l VALUES(1)",
        "INSERT INTO d.r VALUES(1)",
        "CREATE VIEW d.v AS SELECT id FROM d.r",
        "CREATE ROLE reader",
        "CREATE USER u IDENTIFIED BY 'synthetic' DEFAULT ROLE reader",
        "GRANT SELECT ON TABLE d.l TO reader",
    ] {
        sql(&mut admin, statement);
    }
    let identity = fixture
        .engine
        .as_ref()
        .unwrap()
        .internal_account_user("sys", "u", None)
        .unwrap()
        .unwrap()
        .session;
    let mut user = fixture
        .engine
        .as_ref()
        .unwrap()
        .session_for_user(identity)
        .unwrap();
    let join = "SELECT * FROM (SELECT l.id FROM d.l l JOIN d.r r ON l.id=r.id) x";
    for statement in [join, "SELECT * FROM (SELECT id FROM d.r) x LIMIT 0"] {
        assert!(user.execute(statement, &[], false).is_err(), "{statement}");
        assert!(user.execute(statement, &[], true).is_err(), "{statement}");
    }
    sql(&mut admin, "GRANT SELECT ON TABLE d.r TO reader");
    assert_eq!(user.execute(join, &[], true).unwrap().columns.len(), 1);
    assert_eq!(sql(&mut user, join).rows, vec![vec![Cell::Int(1)]]);
    sql(&mut admin, "REVOKE SELECT ON TABLE d.r FROM reader");
    assert!(user.execute(join, &[], false).is_err());
    assert!(user.execute(join, &[], true).is_err());
    sql(&mut admin, "GRANT SELECT ON VIEW d.v TO reader");
    assert_eq!(
        sql(&mut user, "SELECT * FROM (SELECT id FROM d.v) x").rows,
        vec![vec![Cell::Int(1)]]
    );
    sql(&mut admin, "REVOKE SELECT ON VIEW d.v FROM reader");
    assert!(
        user.execute("SELECT * FROM (SELECT id FROM d.v) x", &[], false)
            .is_err()
    );
    sql(&mut admin, "BEGIN");
    sql(&mut admin, "INSERT INTO d.r VALUES(2)");
    assert_eq!(
        sql(&mut admin, "SELECT COUNT(*) FROM (SELECT id FROM d.r) x").rows,
        vec![vec![Cell::Int(2)]]
    );
    sql(&mut admin, "ROLLBACK");
    assert_eq!(
        sql(&mut admin, "SELECT COUNT(*) FROM (SELECT id FROM d.r) x").rows,
        vec![vec![Cell::Int(1)]]
    );
}
