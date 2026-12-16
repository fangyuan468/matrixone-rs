use crate::common::{Fixture, sql};
use mors_kernel::engine::{Cell, Engine};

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
    for (name, query) in [
        ("v", "SELECT x.id FROM (SELECT id FROM t) x"),
        (
            "vj",
            "SELECT x.id FROM (SELECT id FROM t) x JOIN t ON x.id=t.id",
        ),
    ] {
        let create = format!("CREATE VIEW {name} AS {query}");
        session.execute(&create, &[], true).unwrap();
        sql(&mut session, &create);
        let read = format!("SELECT id FROM {name} ORDER BY id");
        let prepared = session.execute(&read, &[], true).unwrap();
        assert_eq!(prepared.columns[0].name, "id");
        assert_eq!(prepared.columns[0].kind, "int32");
        assert_eq!(
            sql(&mut session, &read).rows,
            vec![vec![Cell::Int(1)], vec![Cell::Int(2)], vec![Cell::Int(3)]]
        );
    }
    for invalid in [
        "SELECT * FROM (SELECT id,id FROM t) x",
        "SELECT * FROM (SELECT id FROM t) x(a,b)",
        "SELECT t.id FROM (SELECT id FROM t) x",
        "SELECT * FROM LATERAL (SELECT id FROM t) x",
        "SELECT * FROM (SELECT COUNT(*) FROM t GROUP BY ?) x",
    ] {
        assert!(session.execute(invalid, &[], false).is_err(), "{invalid}");
        assert!(session.execute(invalid, &[], true).is_err(), "{invalid}");
    }
}

#[test]
fn derived_view_count_matches_official_subquery_case() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    sql(&mut session, "CREATE TABLE t1(id INT)");
    sql(
        &mut session,
        "INSERT INTO t1 VALUES(1),(2),(3),(4),(5),(6),(7),(8),(9)",
    );
    // view-from-subquery.sql:99,109 and its result:255,265-267.
    sql(
        &mut session,
        "create view v1 as select count(*) from (select * from t1) sub where id > 4",
    );
    let result = sql(&mut session, "select * from v1");
    assert_eq!(result.columns[0].name, "count(*)");
    assert_eq!(result.rows, vec![vec![Cell::Int(5)]]);
    let error = session
        .execute(
            "create view v5 as select substr from (select * from t1) sub where id < 4 || id > 5",
            &[],
            false,
        )
        .unwrap_err();
    assert!(error.message.contains("substr"), "{error:?}");
}

#[test]
fn derived_view_rechecks_source_permissions_and_survives_reopen() {
    let mut fixture = Fixture::new();
    let engine = fixture.engine.as_ref().unwrap();
    let mut admin = engine.session();
    for statement in [
        "CREATE DATABASE d",
        "CREATE TABLE d.a(id INT, v INT)",
        "CREATE TABLE d.b(id INT)",
        "INSERT INTO d.a VALUES(1,10),(2,20)",
        "INSERT INTO d.b VALUES(2)",
        "CREATE ROLE maker, reader",
        "CREATE USER m IDENTIFIED BY 'synthetic' DEFAULT ROLE maker",
        "CREATE USER r IDENTIFIED BY 'synthetic' DEFAULT ROLE reader",
        "GRANT CREATE VIEW ON DATABASE d TO maker",
        "GRANT SELECT ON TABLE d.a TO maker",
        "GRANT SELECT ON TABLE d.b TO maker",
    ] {
        sql(&mut admin, statement);
    }
    let user = |name| {
        let identity = engine
            .internal_account_user("sys", name, None)
            .unwrap()
            .unwrap()
            .session;
        engine.session_for_user(identity).unwrap()
    };
    let mut maker = user("m");
    let mut reader = user("r");
    let query = "SELECT x.id,x.v FROM (SELECT id,v FROM d.a) x JOIN d.b ON x.id=d.b.id";
    let create = format!("CREATE VIEW d.v AS {query}");
    maker.execute(&create, &[], true).unwrap();
    sql(&mut maker, &create);
    assert_eq!(
        sql(&mut admin, "SELECT view_definition FROM information_schema.views WHERE table_schema='d' AND table_name='v'").rows,
        vec![vec![Cell::Text(format!("{create};"))]]
    );
    sql(&mut admin, "GRANT SELECT ON VIEW d.v TO reader");
    let read = "SELECT * FROM d.v";
    let expected = vec![vec![Cell::Int(2), Cell::Int(20)]];
    assert_eq!(sql(&mut reader, read).rows, expected);
    reader.execute(read, &[], true).unwrap();
    for table in ["a", "b"] {
        sql(
            &mut admin,
            &format!("REVOKE SELECT ON TABLE d.{table} FROM maker"),
        );
        for prepare in [true, false] {
            assert_eq!(
                reader.execute(read, &[], prepare).unwrap_err().code,
                20101,
                "{table}"
            );
            assert!(
                maker
                    .execute(&format!("CREATE VIEW d.denied AS {query}"), &[], prepare)
                    .is_err(),
                "{table}"
            );
        }
        sql(
            &mut admin,
            &format!("GRANT SELECT ON TABLE d.{table} TO maker"),
        );
    }
    sql(&mut maker, "SET view_security_type = 'INVOKER'");
    sql(&mut maker, &format!("CREATE VIEW d.vi AS {query}"));
    sql(&mut admin, "GRANT SELECT ON VIEW d.vi TO reader");
    for table in ["a", "b"] {
        sql(
            &mut admin,
            &format!("GRANT SELECT ON TABLE d.{table} TO reader"),
        );
    }
    assert_eq!(sql(&mut reader, "SELECT * FROM d.vi").rows, expected);
    for table in ["a", "b"] {
        sql(
            &mut admin,
            &format!("REVOKE SELECT ON TABLE d.{table} FROM reader"),
        );
        for prepare in [true, false] {
            assert_eq!(
                reader
                    .execute("SELECT * FROM d.vi", &[], prepare)
                    .unwrap_err()
                    .code,
                20101,
                "{table}"
            );
        }
        sql(
            &mut admin,
            &format!("GRANT SELECT ON TABLE d.{table} TO reader"),
        );
    }
    drop((maker, reader, admin));
    fixture.engine.take();
    fixture.engine = Some(Engine::open(&fixture.path).unwrap());
    let engine = fixture.engine.as_ref().unwrap();
    let identity = engine
        .internal_account_user("sys", "r", None)
        .unwrap()
        .unwrap()
        .session;
    let mut reader = engine.session_for_user(identity).unwrap();
    assert_eq!(sql(&mut reader, read).rows, expected);
    assert_eq!(sql(&mut reader, "SELECT * FROM d.vi").rows, expected);
}

#[test]
fn derived_sources_join_through_the_same_binding_and_outer_row_states() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    for statement in [
        "CREATE TABLE l(id INT, a VARCHAR(10))",
        "CREATE TABLE r(id INT, b VARCHAR(10))",
        "INSERT INTO l VALUES(1,'a'),(1,'b'),(2,'c'),(NULL,'n')",
        "INSERT INTO r VALUES(1,'x'),(3,'y'),(NULL,'z')",
    ] {
        sql(&mut session, statement);
    }
    assert_eq!(
        sql(
            &mut session,
            "SELECT x.k,x.v,y.id FROM (SELECT id,a FROM l) x(k,v) JOIN (SELECT id FROM r) y ON x.k=y.id ORDER BY x.v"
        )
        .rows,
        vec![
            vec![Cell::Int(1), Cell::Text("a".into()), Cell::Int(1)],
            vec![Cell::Int(1), Cell::Text("b".into()), Cell::Int(1)],
        ]
    );
    assert_eq!(
        sql(
            &mut session,
            "SELECT x.id,r.id FROM (SELECT id FROM l WHERE id IS NOT NULL) x LEFT JOIN r ON x.id=r.id ORDER BY x.id,r.id"
        )
        .rows,
        vec![
            vec![Cell::Int(1), Cell::Int(1)],
            vec![Cell::Int(1), Cell::Int(1)],
            vec![Cell::Int(2), Cell::Null],
        ]
    );
    assert_eq!(
        sql(
            &mut session,
            "SELECT l.id,x.id FROM l RIGHT JOIN (SELECT id FROM r WHERE id IS NOT NULL) x ON l.id=x.id ORDER BY x.id,l.id"
        )
        .rows,
        vec![
            vec![Cell::Int(1), Cell::Int(1)],
            vec![Cell::Int(1), Cell::Int(1)],
            vec![Cell::Null, Cell::Int(3)],
        ]
    );
    assert_eq!(
        sql(
            &mut session,
            "SELECT x.id,y.id FROM (SELECT id FROM l WHERE id=2) x FULL JOIN (SELECT id FROM r WHERE id=3) y ON x.id=y.id"
        )
        .rows,
        vec![vec![Cell::Int(2), Cell::Null], vec![Cell::Null, Cell::Int(3)]]
    );
    assert_eq!(
        sql(
            &mut session,
            "SELECT x.id,y.id FROM (SELECT id FROM l WHERE id=2) x,(SELECT id FROM r WHERE id=3) y"
        )
        .rows,
        vec![vec![Cell::Int(2), Cell::Int(3)]]
    );
    assert_eq!(
        sql(
            &mut session,
            "SELECT * FROM (SELECT id FROM l WHERE id=2),(SELECT id FROM r WHERE id=3)"
        )
        .rows,
        vec![vec![Cell::Int(2), Cell::Int(3)]]
    );
    assert_eq!(
        sql(
            &mut session,
            "SELECT x.id,g.result FROM (SELECT id FROM l WHERE id=2) x JOIN generate_series(2,3) g ON x.id=g.result"
        )
        .rows,
        vec![vec![Cell::Int(2), Cell::Int(2)]]
    );
    sql(&mut session, "CREATE TABLE dst(id INT)");
    sql(
        &mut session,
        "INSERT INTO dst SELECT x.id FROM (SELECT id FROM l WHERE id=2) x JOIN (SELECT id FROM r WHERE id=3) y ON true",
    );
    assert_eq!(
        sql(&mut session, "SELECT id FROM dst").rows,
        vec![vec![Cell::Int(2)]]
    );
    let prepared =
        "SELECT x.id FROM (SELECT id FROM l WHERE id>?) x JOIN r ON x.id=r.id WHERE r.b=?";
    assert_eq!(session.execute(prepared, &[], true).unwrap().parameters, 2);
    assert_eq!(
        session
            .execute(prepared, &[Cell::Int(0), Cell::Text("x".into())], false)
            .unwrap()
            .rows,
        vec![vec![Cell::Int(1)], vec![Cell::Int(1)]]
    );
    for invalid in [
        "SELECT id FROM (SELECT id FROM l) x JOIN (SELECT id FROM r) y ON x.id=y.id",
        "SELECT * FROM (SELECT id,id FROM l) x JOIN r ON x.id=r.id",
        "SELECT * FROM (SELECT id FROM l) x(a,b) JOIN r ON x.a=r.id",
        "SELECT * FROM (SELECT id FROM l) JOIN r ON x.id=r.id",
        "SELECT * FROM LATERAL (SELECT id FROM l) x JOIN r ON x.id=r.id",
    ] {
        assert!(session.execute(invalid, &[], false).is_err(), "{invalid}");
        assert!(session.execute(invalid, &[], true).is_err(), "{invalid}");
    }
    let mut nested = "SELECT id FROM l".to_string();
    for index in 0..8 {
        nested = format!("SELECT id FROM ({nested}) d{index}");
    }
    let too_deep = format!("SELECT x.id FROM ({nested}) x JOIN (SELECT id FROM r) y ON x.id=y.id");
    assert!(session.execute(&too_deep, &[], false).is_err());
    assert!(session.execute(&too_deep, &[], true).is_err());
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
    let derived_join =
        "SELECT x.id FROM (SELECT id FROM d.l) x JOIN (SELECT id FROM d.r) y ON x.id=y.id";
    for statement in [
        join,
        derived_join,
        "SELECT * FROM (SELECT id FROM d.r) x LIMIT 0",
    ] {
        assert!(user.execute(statement, &[], false).is_err(), "{statement}");
        assert!(user.execute(statement, &[], true).is_err(), "{statement}");
    }
    sql(&mut admin, "GRANT SELECT ON TABLE d.r TO reader");
    assert_eq!(user.execute(join, &[], true).unwrap().columns.len(), 1);
    assert_eq!(sql(&mut user, join).rows, vec![vec![Cell::Int(1)]]);
    assert_eq!(sql(&mut user, derived_join).rows, vec![vec![Cell::Int(1)]]);
    sql(&mut admin, "REVOKE SELECT ON TABLE d.r FROM reader");
    for statement in [join, derived_join] {
        assert!(user.execute(statement, &[], false).is_err());
        assert!(user.execute(statement, &[], true).is_err());
    }
    sql(&mut admin, "GRANT SELECT ON VIEW d.v TO reader");
    assert_eq!(
        sql(&mut user, "SELECT * FROM (SELECT id FROM d.v) x").rows,
        vec![vec![Cell::Int(1)]]
    );
    let view_join = "SELECT x.id FROM (SELECT id FROM d.v) x JOIN d.l ON x.id=d.l.id";
    assert_eq!(sql(&mut user, view_join).rows, vec![vec![Cell::Int(1)]]);
    sql(&mut admin, "REVOKE SELECT ON VIEW d.v FROM reader");
    for statement in ["SELECT * FROM (SELECT id FROM d.v) x", view_join] {
        assert!(user.execute(statement, &[], false).is_err());
        assert!(user.execute(statement, &[], true).is_err());
    }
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
    sql(&mut admin, "BEGIN");
    sql(&mut admin, "INSERT INTO d.r VALUES(1)");
    assert_eq!(
        sql(&mut admin, derived_join).rows,
        vec![vec![Cell::Int(1)], vec![Cell::Int(1)]]
    );
    sql(&mut admin, "ROLLBACK");
    assert_eq!(sql(&mut admin, derived_join).rows, vec![vec![Cell::Int(1)]]);
}

#[test]
fn nested_source_binding_preserves_missing_object_diagnostics() {
    let fixture = Fixture::new();
    let mut s = fixture.session();
    sql(&mut s, "CREATE TABLE t(k INT PRIMARY KEY,v INT)");
    sql(&mut s, "CREATE VIEW vt AS SELECT k,v FROM t");
    let missing_table = "SQL parser error: table \"missing\" does not exist";
    for (q, code, state, message) in [
        (
            "SELECT * FROM (SELECT * FROM missing) d",
            1146,
            "42S02",
            missing_table,
        ),
        (
            "SELECT 1 UNION ALL SELECT x FROM missing",
            1146,
            "42S02",
            missing_table,
        ),
        (
            "WITH x AS (SELECT * FROM missing) SELECT 1",
            1146,
            "42S02",
            missing_table,
        ),
        (
            "SELECT * FROM (SELECT * FROM missingdb.nosuch) d",
            1049,
            "42000",
            "Unknown database missingdb",
        ),
        (
            "SELECT * FROM vt WHERE no_col=1",
            20301,
            "HY000",
            "invalid input: column no_col does not exist",
        ),
        (
            "SELECT x.bad FROM vt x",
            20301,
            "HY000",
            "invalid input: column bad does not exist",
        ),
        (
            "SELECT no_col FROM t UNION ALL SELECT k FROM t",
            20301,
            "HY000",
            "invalid input: column no_col does not exist",
        ),
        (
            "SELECT * FROM (SELECT * FROM vt) b ORDER BY missing",
            20301,
            "HY000",
            "invalid input: column missing does not exist",
        ),
    ] {
        for prepare in [false, true] {
            let error = s.execute(q, &[], prepare).unwrap_err();
            assert_eq!((error.code, error.state), (code, state), "{q}: {error:?}");
            assert_eq!(error.message, message, "{q}: {error:?}");
        }
    }
    let error = s
        .execute(
            "PREPARE bad_stmt FROM 'SELECT * FROM (SELECT * FROM missing) d'",
            &[],
            false,
        )
        .unwrap_err();
    assert_eq!((error.code, error.state), (1146, "42S02"));
    assert_eq!(error.message, missing_table, "{error:?}");
}

#[test]
fn derived_sources_preserve_closed_and_correlated_binding_diagnostics() {
    let fixture = Fixture::new();
    let mut s = fixture.session();
    sql(&mut s, "CREATE TABLE t(k INT PRIMARY KEY,v INT)");
    sql(&mut s, "CREATE VIEW vt AS SELECT k,v FROM t");
    for (q, code, state, detail) in [
        (
            "SELECT * FROM (SELECT bad) d",
            20301,
            "HY000",
            "column bad does not exist",
        ),
        (
            "SELECT d.k, (SELECT max(u.v) FROM t u WHERE u.k=d.bad) m FROM (SELECT * FROM vt) d",
            20301,
            "HY000",
            "bad",
        ),
        (
            "SELECT * FROM (SELECT k FROM vt ORDER BY 99) d",
            1149,
            "42000",
            "ORDER BY position 99 is not in select list",
        ),
    ] {
        for prepare in [false, true] {
            let error = s.execute(q, &[], prepare).unwrap_err();
            assert_eq!((error.code, error.state), (code, state), "{q}: {error:?}");
            assert!(error.message.contains(detail), "{q}: {error:?}");
            assert!(!error.message.contains("__mors_"), "{q}: {error:?}");
        }
    }
}
