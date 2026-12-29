use crate::common::{Fixture, sql};
use mors_kernel::engine::Cell;

#[test]
fn distinct_runs_after_projection_before_order_and_limit() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    for statement in [
        "CREATE TABLE t(a INT, b INT, s VARCHAR(16), f DOUBLE, d DECIMAL(8,2))",
        "INSERT INTO t VALUES (1,5,'a',0.0,1.00),(1,2,'a',-0.0,1.0),(2,4,'A',2.0,2.00),(NULL,3,NULL,NULL,NULL),(NULL,3,NULL,NULL,NULL)",
    ] {
        sql(&mut session, statement);
    }
    assert_eq!(
        sql(&mut session, "SELECT DISTINCT a FROM t ORDER BY a").rows,
        vec![vec![Cell::Null], vec![Cell::Int(1)], vec![Cell::Int(2)]]
    );
    assert_eq!(
        sql(&mut session, "SELECT DISTINCT a,b FROM t ORDER BY a,b").rows,
        vec![
            vec![Cell::Null, Cell::Int(3)],
            vec![Cell::Int(1), Cell::Int(2)],
            vec![Cell::Int(1), Cell::Int(5)],
            vec![Cell::Int(2), Cell::Int(4)]
        ]
    );
    assert_eq!(
        sql(
            &mut session,
            "SELECT DISTINCT a AS x FROM t ORDER BY x LIMIT 2"
        )
        .rows,
        vec![vec![Cell::Null], vec![Cell::Int(1)]]
    );
    assert_eq!(
        sql(&mut session, "SELECT DISTINCT a FROM t ORDER BY 1").rows,
        vec![vec![Cell::Null], vec![Cell::Int(1)], vec![Cell::Int(2)]]
    );
    assert_eq!(
        sql(
            &mut session,
            "SELECT DISTINCT a FROM t ORDER BY (NULL), a DESC LIMIT 2"
        )
        .rows,
        vec![vec![Cell::Int(2)], vec![Cell::Int(1)]]
    );
    assert_eq!(
        sql(&mut session, "SELECT DISTINCT a+1 AS x FROM t ORDER BY x").rows,
        vec![vec![Cell::Null], vec![Cell::Int(2)], vec![Cell::Int(3)]]
    );
    assert_eq!(
        sql(&mut session, "SELECT DISTINCT f FROM t ORDER BY f").rows,
        vec![
            vec![Cell::Null],
            vec![Cell::Float(0.0)],
            vec![Cell::Float(2.0)]
        ]
    );
    assert_eq!(
        sql(&mut session, "SELECT DISTINCT d FROM t ORDER BY d").rows,
        vec![
            vec![Cell::Null],
            vec![Cell::Decimal("1.00".into())],
            vec![Cell::Decimal("2.00".into())]
        ]
    );
    assert_eq!(
        sql(
            &mut session,
            "SELECT DISTINCT COUNT(*) AS n FROM t GROUP BY b ORDER BY n"
        )
        .rows,
        vec![vec![Cell::Int(1)], vec![Cell::Int(2)]]
    );
    assert_eq!(
        sql(
            &mut session,
            "SELECT DISTINCT COUNT(*) AS n FROM t GROUP BY b ORDER BY NULL, n"
        )
        .rows,
        vec![vec![Cell::Int(1)], vec![Cell::Int(2)]]
    );
    assert_eq!(
        sql(
            &mut session,
            "SELECT * FROM (SELECT DISTINCT a FROM t) x ORDER BY a"
        )
        .rows,
        vec![vec![Cell::Null], vec![Cell::Int(1)], vec![Cell::Int(2)]]
    );
    assert_eq!(
        sql(
            &mut session,
            "SELECT DISTINCT l.a FROM t l JOIN t r ON l.a=r.a ORDER BY l.a"
        )
        .rows,
        vec![vec![Cell::Int(1)], vec![Cell::Int(2)]]
    );
    assert_eq!(
        sql(&mut session, "SELECT DISTINCT NULL AS x FROM t").rows,
        vec![vec![Cell::Null]]
    );
    assert!(
        sql(&mut session, "SELECT DISTINCT a FROM t WHERE 1=0")
            .rows
            .is_empty()
    );
    let statement = "SELECT DISTINCT a FROM t WHERE b>? ORDER BY a";
    assert_eq!(session.execute(statement, &[], true).unwrap().parameters, 1);
    assert_eq!(
        session
            .execute(statement, &[Cell::Int(3)], false)
            .unwrap()
            .rows,
        vec![vec![Cell::Int(1)], vec![Cell::Int(2)]]
    );
    assert_eq!(
        sql(
            &mut session,
            "SELECT DISTINCT ABS(a) AS z FROM t ORDER BY (z)"
        )
        .rows,
        vec![vec![Cell::Null], vec![Cell::Int(1)], vec![Cell::Int(2)]]
    );
    let error = session
        .execute("SELECT DISTINCT a AS z FROM t ORDER BY ABS(z)", &[], false)
        .unwrap_err();
    assert_eq!((error.code, error.state), (1149, "42000"));
    assert_eq!(
        error.message,
        "SQL syntax error: for SELECT DISTINCT, ORDER BY expressions must appear in select list"
    );
    crate::common::check_view(&mut session, "CREATE VIEW v AS SELECT DISTINCT a FROM t");
    for statement in [
        "SELECT DISTINCT a FROM t ORDER BY b",
        "SELECT DISTINCT a FROM t ORDER BY missing LIMIT 0",
        "SELECT DISTINCT a FROM t ORDER BY 0",
        "SELECT DISTINCT a FROM t ORDER BY ?",
        "SELECT DISTINCT a AS x, b AS x FROM t ORDER BY x",
        "SELECT DISTINCT a AS b, b FROM t ORDER BY b",
        "SELECT DISTINCT COUNT(*) AS x, MAX(a) AS x FROM t GROUP BY b ORDER BY x",
        "SELECT DISTINCT 'x' FROM t ORDER BY 'x'",
        "SELECT DISTINCT -1 FROM t ORDER BY -1",
    ] {
        assert!(
            session.execute(statement, &[], true).is_err(),
            "{statement}"
        );
        assert!(
            session.execute(statement, &[], false).is_err(),
            "{statement}"
        );
    }
}

#[test]
fn distinct_preserves_privileges_and_limits_state() {
    let fixture = Fixture::new();
    let mut admin = fixture.session();
    for statement in [
        "CREATE DATABASE d",
        "CREATE TABLE d.t(v VARCHAR(64000))",
        "CREATE ROLE reader",
        "CREATE USER u IDENTIFIED BY 'synthetic' DEFAULT ROLE reader",
        "GRANT SELECT ON TABLE d.t TO reader",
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
    assert!(
        user.execute("SELECT DISTINCT v FROM d.t", &[], true)
            .is_ok()
    );
    sql(&mut admin, "REVOKE SELECT ON TABLE d.t FROM reader");
    assert!(
        user.execute("SELECT DISTINCT v FROM d.t", &[], false)
            .is_err()
    );
    assert!(
        user.execute("SELECT DISTINCT v FROM d.t", &[], true)
            .is_err()
    );

    sql(&mut admin, "BEGIN");
    for i in 0..75 {
        let value = Cell::Text(format!("{i:03}{}", "x".repeat(59997)));
        admin
            .execute("INSERT INTO d.t VALUES(?)", &[value], false)
            .unwrap();
    }
    sql(&mut admin, "COMMIT");
    // Spills transparently past 4 MiB via ExternalRowDistinct + SpillBudget instead of failing.
    assert_eq!(sql(&mut admin, "SELECT DISTINCT v FROM d.t").rows.len(), 75);
    let ordered = sql(
        &mut admin,
        "SELECT DISTINCT v FROM d.t ORDER BY v DESC LIMIT 2 OFFSET 1",
    );
    assert_eq!(ordered.rows.len(), 2);
    assert!(
        matches!(&ordered.rows[0][0], Cell::Text(s) if s.starts_with("073")),
        "{:?}",
        ordered.rows[0]
    );
    assert_eq!(
        sql(&mut admin, "SELECT DISTINCT v FROM d.t LIMIT 1")
            .rows
            .len(),
        1
    );
}
