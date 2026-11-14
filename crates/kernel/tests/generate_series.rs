mod common;

use common::{Fixture, sql};
use mors_kernel::engine::Cell;

#[test]
fn integer_series_supports_selection_aggregation_and_extremes() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    for (query, expected) in [
        ("SELECT * FROM generate_series(1,5,2) g", vec![1, 3, 5]),
        (
            "SELECT g.result FROM generate_series(5,1) g",
            vec![5, 4, 3, 2, 1],
        ),
        ("SELECT * FROM generate_series(3) g", vec![1, 2, 3]),
        ("SELECT * FROM generate_series(1,5,-1) g", vec![]),
        ("SELECT * FROM generate_series(7,7) g", vec![7]),
        (
            "SELECT * FROM generate_series(9223372036854775806,9223372036854775807) g",
            vec![i64::MAX - 1, i64::MAX],
        ),
        (
            "SELECT * FROM generate_series(-9223372036854775807,-9223372036854775808,-1) g",
            vec![i64::MIN + 1, i64::MIN],
        ),
        (
            "SELECT * FROM generate_series(-9223372036854775808,9223372036854775807,9223372036854775807) g",
            vec![i64::MIN, -1, i64::MAX - 1],
        ),
        (
            "SELECT * FROM generate_series(9223372036854775807,-9223372036854775808,-9223372036854775808) g",
            vec![i64::MAX, -1],
        ),
    ] {
        let reply = sql(&mut session, query);
        assert_eq!(reply.columns[0].name, "result");
        assert_eq!(reply.columns[0].kind, "int");
        assert_eq!(
            reply.rows,
            expected
                .into_iter()
                .map(|v| vec![Cell::Int(v)])
                .collect::<Vec<_>>(),
            "{query}"
        );
    }
    assert_eq!(sql(&mut session, "SELECT COUNT(*),MIN(g.result),MAX(g.result) FROM generate_series(1,9) g WHERE g.result>3").rows,
        vec![vec![Cell::Int(6), Cell::Int(4), Cell::Int(9)]]);
    assert_eq!(
        sql(
            &mut session,
            "SELECT COUNT(*) FROM generate_series(1,100000)"
        )
        .rows,
        vec![vec![Cell::Int(100000)]]
    );
    assert_eq!(sql(&mut session, "SELECT x.result FROM (SELECT result FROM generate_series(1,4) g WHERE result>2) x ORDER BY x.result").rows,
        vec![vec![Cell::Int(3)], vec![Cell::Int(4)]]);
    assert_eq!(sql(&mut session, "SELECT a.result,b.result FROM generate_series(1,2) a JOIN generate_series(2,3) b ON a.result=b.result").rows,
        vec![vec![Cell::Int(2), Cell::Int(2)]]);
    assert_eq!(
        session
            .execute("SELECT * FROM generate_series(1,3,0)", &[], false)
            .unwrap_err()
            .code,
        20101
    );
    assert_eq!(
        session
            .execute("SELECT * FROM generate_series(NULL)", &[], false)
            .unwrap_err()
            .code,
        20101
    );
    assert_eq!(
        sql(
            &mut session,
            "SELECT COUNT(*) FROM generate_series(1,100001)"
        )
        .rows,
        vec![vec![Cell::Int(100001)]]
    );
    for invalid in [
        "SELECT * FROM generate_series(1,2,3,4)",
        "SELECT * FROM generate_series('2020-01-01','2020-01-02','1 day')",
        "SELECT * FROM generate_series(1,2) x(a)",
        "CREATE VIEW v AS SELECT * FROM generate_series(1,2)",
        "SELECT * FROM generate_series(1,(SELECT 2))",
    ] {
        assert!(session.execute(invalid, &[], false).is_err(), "{invalid}");
    }
}

#[test]
fn series_parameters_and_insert_are_bound_and_atomic() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    sql(&mut session, "CREATE TABLE dst(id BIGINT PRIMARY KEY)");
    let query = "INSERT INTO dst SELECT result FROM generate_series(?,?) g WHERE result>?";
    assert_eq!(session.execute(query, &[], true).unwrap().parameters, 3);
    assert_eq!(
        session
            .execute(query, &[Cell::Int(1), Cell::Int(4), Cell::Int(2)], false)
            .unwrap()
            .affected,
        2
    );
    assert_eq!(
        sql(&mut session, "SELECT id FROM dst ORDER BY id").rows,
        vec![vec![Cell::Int(3)], vec![Cell::Int(4)]]
    );
    assert!(
        session
            .execute(query, &[Cell::Int(1), Cell::Null, Cell::Int(0)], false)
            .is_err()
    );
    assert!(
        session
            .execute(
                "INSERT INTO dst SELECT result FROM generate_series(1,100001)",
                &[],
                false
            )
            .is_err()
    );
    assert_eq!(
        sql(&mut session, "SELECT COUNT(*) FROM dst").rows,
        vec![vec![Cell::Int(2)]]
    );
}

#[test]
fn series_joins_and_insert_preserve_table_and_identity_authorization() {
    let fixture = Fixture::new();
    let mut admin = fixture.session();
    for statement in [
        "CREATE DATABASE d",
        "CREATE TABLE d.secret(id BIGINT)",
        "CREATE TABLE d.dst(id BIGINT)",
        "INSERT INTO d.secret VALUES(1)",
        "CREATE ROLE reader",
        "CREATE USER u IDENTIFIED BY 'synthetic' DEFAULT ROLE reader",
        "GRANT INSERT ON TABLE d.dst TO reader",
    ] {
        sql(&mut admin, statement);
    }
    let engine = fixture.engine.as_ref().unwrap();
    let identity = engine
        .internal_account_user("sys", "u", None)
        .unwrap()
        .unwrap()
        .session;
    let mut user = engine.session_for_user(identity).unwrap();
    let join = "SELECT s.id FROM d.secret s JOIN generate_series(1,2) g ON s.id=g.result";
    let reverse = "SELECT s.id FROM generate_series(1,2) g JOIN d.secret s ON s.id=g.result";
    let subquery = "SELECT result FROM generate_series(1,2) WHERE EXISTS(SELECT id FROM d.secret)";
    for statement in [join, reverse, subquery] {
        for prepare in [true, false] {
            assert!(
                user.execute(statement, &[], prepare).is_err(),
                "{statement}"
            );
        }
    }
    sql(&mut admin, "GRANT SELECT ON TABLE d.secret TO reader");
    assert_eq!(user.execute(join, &[], true).unwrap().columns.len(), 1);
    assert_eq!(sql(&mut user, join).rows, vec![vec![Cell::Int(1)]]);
    assert_eq!(sql(&mut user, reverse).rows, vec![vec![Cell::Int(1)]]);
    assert_eq!(
        sql(&mut user, subquery).rows,
        vec![vec![Cell::Int(1)], vec![Cell::Int(2)]]
    );
    assert_eq!(
        sql(
            &mut user,
            "INSERT INTO d.dst SELECT result FROM generate_series(1,2)"
        )
        .affected,
        2
    );
    sql(&mut admin, "REVOKE SELECT ON TABLE d.secret FROM reader");
    for statement in [join, reverse, subquery] {
        assert!(user.execute(statement, &[], false).is_err(), "{statement}");
    }
    sql(&mut admin, "REVOKE INSERT ON TABLE d.dst FROM reader");
    assert!(
        user.execute(
            "INSERT INTO d.dst SELECT result FROM generate_series(1,2)",
            &[],
            false
        )
        .is_err()
    );
    sql(&mut admin, "DROP USER u");
    assert!(
        user.execute("SELECT * FROM generate_series(1,2)", &[], false)
            .is_err()
    );
}
