mod common;

use common::{Fixture, sql};
use mors_kernel::engine::{Cell, Engine};

#[test]
fn single_source_qualifiers_bind_queries_aggregates_and_writes() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    for statement in [
        "CREATE TABLE t(id INT PRIMARY KEY, a INT, b INT)",
        "INSERT INTO t VALUES(1,10,5),(2,20,5),(3,NULL,7)",
    ] {
        sql(&mut session, statement);
    }
    let reply = sql(
        &mut session,
        "SELECT x.id, x.a + x.b FROM t AS x WHERE x.id=1 ORDER BY x.id",
    );
    assert_eq!(reply.rows, vec![vec![Cell::Int(1), Cell::Int(15)]]);
    assert_eq!(reply.columns[0].name, "id");
    assert_eq!(reply.columns[1].name, "x.a + x.b");
    for order in ["x.a", "x.a + 0"] {
        assert_eq!(
            sql(
                &mut session,
                &format!("SELECT -x.a AS a FROM t x WHERE x.id<3 ORDER BY {order}")
            )
            .rows,
            vec![vec![Cell::Int(-10)], vec![Cell::Int(-20)]]
        );
    }
    assert_eq!(
        sql(
            &mut session,
            "SELECT x.b, COUNT(x.a) AS n FROM t x GROUP BY x.b HAVING COUNT(x.a)>0 ORDER BY x.b"
        )
        .rows,
        vec![vec![Cell::Int(5), Cell::Int(2)]]
    );
    let text = "SELECT x.* FROM t x WHERE x.id=?";
    assert_eq!(session.execute(text, &[], true).unwrap().parameters, 1);
    assert_eq!(
        session.execute(text, &[Cell::Int(1)], false).unwrap().rows,
        vec![vec![Cell::Int(1), Cell::Int(10), Cell::Int(5)]]
    );
    assert_eq!(
        sql(&mut session, "SELECT wrong.t.id FROM t WHERE t.id=1").rows,
        vec![vec![Cell::Int(1)]]
    );
    for invalid in [
        "SELECT t.id FROM t x LIMIT 0",
        "SELECT wrong.* FROM t x",
        "SELECT COUNT(wrong.id) FROM t x",
        "UPDATE t x SET t.a=40 WHERE x.id=2",
        "UPDATE t x SET x.a=40 WHERE t.id=2",
        "DELETE FROM t x WHERE t.id=2",
        "SELECT x.id FROM t x JOIN t y ON wrong.id=y.id",
    ] {
        assert!(session.execute(invalid, &[], false).is_err(), "{invalid}");
        assert!(session.execute(invalid, &[], true).is_err(), "{invalid}");
    }
    assert_eq!(
        sql(&mut session, "SELECT a FROM t WHERE id=2").rows,
        vec![vec![Cell::Int(20)]]
    );
    sql(&mut session, "BEGIN");
    sql(&mut session, "UPDATE t x SET x.a=x.a+1 WHERE x.id=1");
    sql(&mut session, "DELETE FROM t AS x WHERE x.id=3");
    assert_eq!(
        sql(&mut session, "SELECT t.a FROM t WHERE t.id=1").rows,
        vec![vec![Cell::Int(11)]]
    );
    sql(&mut session, "ROLLBACK");
    assert_eq!(
        sql(&mut session, "SELECT COUNT(*) FROM t").rows[0][0],
        Cell::Int(3)
    );
    assert_eq!(
        sql(&mut session, "SELECT a FROM t WHERE id=1").rows[0][0],
        Cell::Int(10)
    );
}

#[test]
fn qualified_order_columns_do_not_capture_projection_aliases_in_views() {
    let mut fixture = Fixture::new();
    let mut session = fixture.session();
    for statement in [
        "CREATE TABLE t(id INT PRIMARY KEY, a INT)",
        "INSERT INTO t VALUES(1,10),(2,20)",
        "CREATE VIEW ordered AS SELECT -x.a AS a FROM t x ORDER BY x.a",
    ] {
        sql(&mut session, statement);
    }
    let expected = vec![vec![Cell::Int(-10)], vec![Cell::Int(-20)]];
    assert_eq!(sql(&mut session, "SELECT * FROM ordered").rows, expected);
    drop(session);
    fixture.engine.take();
    fixture.engine = Some(Engine::open(&fixture.path).unwrap());
    assert_eq!(
        sql(&mut fixture.session(), "SELECT * FROM ordered").rows,
        expected
    );
}

#[test]
fn aliased_views_survive_source_changes_restart_and_permission_revocation() {
    let mut fixture = Fixture::new();
    let engine = fixture.engine.as_ref().unwrap();
    let mut admin = fixture.session();
    for statement in [
        "CREATE DATABASE d",
        "CREATE TABLE d.t(id INT PRIMARY KEY, a INT)",
        "INSERT INTO d.t VALUES(1,10)",
        "CREATE VIEW d.v AS SELECT x.* FROM d.t x",
        "CREATE ROLE r",
        "CREATE USER u IDENTIFIED BY 'synthetic' DEFAULT ROLE r",
    ] {
        sql(&mut admin, statement);
    }
    let identity = engine
        .internal_account_user("sys", "u", None)
        .unwrap()
        .unwrap()
        .session;
    let mut user = engine.session_for_user(identity).unwrap();
    assert!(user.execute("SELECT x.id FROM d.t x", &[], false).is_err());
    sql(&mut admin, "GRANT SELECT ON TABLE d.t TO r");
    assert_eq!(
        sql(&mut user, "SELECT x.id FROM d.t x").rows,
        vec![vec![Cell::Int(1)]]
    );
    assert!(user.execute("UPDATE d.t x SET x.a=9", &[], false).is_err());
    sql(&mut admin, "REVOKE SELECT ON TABLE d.t FROM r");
    assert!(user.execute("SELECT x.id FROM d.t x", &[], false).is_err());
    sql(&mut admin, "ALTER TABLE d.t ADD b INT");
    assert_eq!(sql(&mut admin, "SELECT v.* FROM d.v v").columns.len(), 3);
    drop((admin, user));
    fixture.engine.take();
    fixture.engine = Some(Engine::open(&fixture.path).unwrap());
    assert_eq!(
        sql(&mut fixture.session(), "SELECT x.* FROM d.v x").rows,
        vec![vec![Cell::Int(1), Cell::Int(10), Cell::Null]]
    );
}
