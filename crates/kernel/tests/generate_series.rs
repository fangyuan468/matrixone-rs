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

#[test]
fn datetime_series_preserves_calendar_direction_and_scale() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    let yearly = sql(
        &mut session,
        "SELECT * FROM generate_series('2020-02-29 00:00:00','2021-03-01 00:01:00','1 year') g",
    );
    assert_eq!(yearly.columns[0].kind, "text");
    assert_eq!(yearly.columns[0].scale, None);
    assert_eq!(
        yearly.rows,
        vec![
            vec![Cell::Text("2020-02-29 00:00:00".into())],
            vec![Cell::Text("2021-02-28 00:00:00".into())],
        ]
    );
    let micros = sql(
        &mut session,
        "SELECT * FROM generate_series('2020-02-29 23:59:59.124356','2020-02-29 23:59:59.124360','1 microsecond') g",
    );
    assert_eq!(micros.columns[0].kind, "text");
    assert_eq!(micros.columns[0].scale, None);
    assert_eq!(
        micros.rows,
        (124356..=124360)
            .map(|micros| { vec![Cell::Text(format!("2020-02-29 23:59:59.{micros:06}"))] })
            .collect::<Vec<_>>()
    );
    let typed = sql(
        &mut session,
        "SELECT * FROM generate_series(CAST('2020-02-29 23:59:59.124356' AS DATETIME(6)),CAST('2020-02-29 23:59:59.124357' AS DATETIME(6)),'1 microsecond') g",
    );
    assert_eq!(typed.columns[0].kind, "datetime");
    assert_eq!(typed.columns[0].scale, Some(6));
    assert_eq!(
        typed.rows,
        vec![
            vec![Cell::DateTime("2020-02-29 23:59:59.124356".into())],
            vec![Cell::DateTime("2020-02-29 23:59:59.124357".into())],
        ]
    );
    assert_eq!(
        sql(
            &mut session,
            "SELECT * FROM generate_series('2020-01-02 00:00:00','2020-01-01 00:00:00','-1 day') g"
        )
        .rows,
        vec![
            vec![Cell::Text("2020-01-02 00:00:00".into())],
            vec![Cell::Text("2020-01-01 00:00:00".into())],
        ]
    );
    assert_eq!(
        sql(
            &mut session,
            "SELECT * FROM generate_series('2020-02-29 23:59:59','2020-03-01 00:01:00','1 minute') g"
        )
        .rows,
        vec![
            vec![Cell::Text("2020-02-29 23:59:59".into())],
            vec![Cell::Text("2020-03-01 00:00:59".into())],
        ]
    );
}

#[test]
fn random_table_functions_match_seeded_go_streams_and_errors() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    let integers = sql(&mut session, "SELECT * FROM generate_random_int64(10,42) t");
    assert_eq!(
        integers
            .columns
            .iter()
            .map(|column| column.name.as_str())
            .collect::<Vec<_>>(),
        vec!["nth", "i64"]
    );
    assert_eq!(integers.rows.len(), 10);
    assert_eq!(
        integers.rows[0],
        vec![Cell::Int(1), Cell::Int(3440579354231278675)]
    );
    assert_eq!(
        sql(
            &mut session,
            "SELECT * FROM generate_random_int64(10,42,'int64n',100) t"
        )
        .rows[0],
        vec![Cell::Int(1), Cell::Int(75)]
    );
    let floats = sql(
        &mut session,
        "SELECT * FROM generate_random_float64(10,42) t",
    );
    assert_eq!(floats.columns[1].name, "f64");
    assert_eq!(floats.columns[1].kind, "float");
    assert_eq!(
        floats.rows[0],
        vec![Cell::Int(1), Cell::Float(0.3730283610466326)]
    );
    assert_eq!(
        floats.rows,
        sql(
            &mut session,
            "SELECT * FROM generate_random_float64(10,42,'') t"
        )
        .rows
    );
    assert_eq!(
        sql(
            &mut session,
            "SELECT * FROM generate_random_float64(10,42,'exp') t"
        )
        .rows[0],
        vec![Cell::Int(1), Cell::Float(0.49573841490239784)]
    );
    assert_eq!(
        sql(
            &mut session,
            "SELECT * FROM generate_random_float64(10,42,'normal') t"
        )
        .rows[0],
        vec![Cell::Int(1), Cell::Float(1.5536305584564762)]
    );
    sql(&mut session, "CREATE TABLE dst(id INT)");
    for (query, message) in [
        (
            "SELECT * FROM generate_random_int64() t",
            "invalid input: random tvf: at least one argument is required",
        ),
        (
            "SELECT * FROM generate_random_int64(10,42,'foo') t",
            "invalid input: gen_random method must be one of int64, int64n, float64, exp, normal",
        ),
        (
            "SELECT * FROM generate_random_int64(10,42,'exp') t",
            "invalid input: gen_random method exp can't be used to generate int64 random numbers",
        ),
        (
            "SELECT * FROM generate_random_float64(10,42,'int64n') t",
            "invalid input: gen_random method int64n can't be used to generate float64 random numbers",
        ),
        (
            "SELECT * FROM generate_random_float64(10,42,'exp',10) t",
            "invalid input: only int64n can have a max value",
        ),
        (
            "INSERT INTO dst SELECT result FROM generate_series(1,1e2) g",
            "invalid input: generate_series end must be int32 or int64",
        ),
        (
            "INSERT INTO dst SELECT result FROM generate_series(1,100.0) g",
            "invalid input: the type of generate_series end must be int32 or int64",
        ),
        (
            "INSERT INTO dst SELECT result FROM generate_series(1,100,'step') g",
            "invalid input: generate_series step must be int32 or int64",
        ),
    ] {
        let error = session.execute(query, &[], false).unwrap_err();
        assert_eq!(error.message, message, "{query}");
    }
}

#[test]
fn correlated_series_apply_executes_and_explains_the_validated_plan() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    sql(&mut session, "CREATE TABLE t(a INT,b INT)");
    sql(&mut session, "INSERT INTO t VALUES(1,2),(3,1)");
    assert_eq!(
        sql(
            &mut session,
            "SELECT t.a,tf.result FROM t CROSS APPLY generate_series(t.a,t.b) tf ORDER BY t.a,tf.result"
        )
        .rows,
        vec![
            vec![Cell::Int(1), Cell::Int(1)],
            vec![Cell::Int(1), Cell::Int(2)],
            vec![Cell::Int(3), Cell::Int(1)],
            vec![Cell::Int(3), Cell::Int(2)],
            vec![Cell::Int(3), Cell::Int(3)],
        ]
    );
    assert_eq!(
        sql(
            &mut session,
            "SELECT t.a,tf.result FROM t CROSS APPLY generate_series(t.a,t.b) tf WHERE t.a>1"
        )
        .rows,
        vec![
            vec![Cell::Int(3), Cell::Int(3)],
            vec![Cell::Int(3), Cell::Int(2)],
            vec![Cell::Int(3), Cell::Int(1)],
        ]
    );
    assert_eq!(
        sql(
            &mut session,
            "EXPLAIN SELECT t.*,tf.* FROM t CROSS APPLY generate_series(t.a,t.b) tf"
        )
        .rows,
        vec![
            vec![Cell::Text("Project".into())],
            vec![Cell::Text("  ->  CROSS APPLY".into())],
            vec![Cell::Text("        ->  Table Scan on default.t".into())],
            vec![Cell::Text(
                "        ->  Table Function on generate_series".into()
            )],
        ]
    );
    assert_eq!(
        sql(
            &mut session,
            "EXPLAIN SELECT t.*,tf.* FROM t CROSS APPLY generate_series(t.a,t.b) tf WHERE t.a>1"
        )
        .rows,
        vec![
            vec![Cell::Text("Project".into())],
            vec![Cell::Text("  ->  CROSS APPLY".into())],
            vec![Cell::Text("        ->  Table Scan on default.t".into())],
            vec![Cell::Text("              Filter Cond: (t.a > 1)".into())],
            vec![Cell::Text(
                "        ->  Table Function on generate_series".into()
            )],
        ]
    );
}
