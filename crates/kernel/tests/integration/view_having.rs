use crate::common::{Fixture, sql};
use mors_kernel::engine::{Cell, Engine};

#[test]
fn having_subqueries_match_select_and_survive_reopen() {
    let mut fixture = Fixture::new();
    let mut session = fixture.session();
    for statement in [
        "CREATE DATABASE d",
        "CREATE TABLE d.a (id INT, v INT)",
        "CREATE TABLE d.b (id INT, v INT)",
        "CREATE TABLE d.c (id INT)",
        "INSERT INTO d.a VALUES (1, 4), (1, 6), (2, 3), (3, NULL)",
        "INSERT INTO d.b VALUES (1, 4), (2, 5), (NULL, NULL)",
        "INSERT INTO d.c VALUES (1), (2)",
    ] {
        sql(&mut session, statement);
    }
    let queries = [
        "SELECT a.id, SUM(a.v) AS total FROM d.a a GROUP BY a.id HAVING SUM(a.v) > (SELECT SUM(b.v) FROM d.b b JOIN d.c c ON b.id=c.id)",
        "SELECT a.id, SUM(a.v) AS total FROM d.a a GROUP BY a.id HAVING total > (SELECT MIN(v) FROM d.b)",
        "SELECT a.id, COUNT(*) AS n FROM d.a a GROUP BY a.id HAVING EXISTS (SELECT id FROM d.b WHERE id=1)",
        "SELECT a.id, COUNT(*) AS n FROM d.a a GROUP BY a.id HAVING a.id IN (SELECT id FROM d.b)",
        "SELECT a.id, COUNT(*) AS n FROM d.a a GROUP BY a.id HAVING a.id NOT IN (SELECT id FROM d.b)",
        "SELECT a.id, SUM(a.v) AS total FROM d.a a JOIN d.c c ON a.id=c.id GROUP BY a.id HAVING SUM(a.v) > (SELECT MIN(v) FROM d.b)",
        "SELECT a.id, COUNT(*) AS n FROM d.a a WHERE EXISTS (SELECT id FROM d.c) GROUP BY a.id HAVING a.id IN (SELECT id FROM d.b)",
        "SELECT a.id, SUM(a.v*c.id) AS total FROM d.a a, d.c c WHERE a.id=c.id GROUP BY a.id HAVING SUM(a.v*c.id) > (SELECT SUM(b.v*c.id)*0.5 FROM d.b b, d.c c WHERE b.id=c.id) ORDER BY total DESC",
        "SELECT a.id, COUNT(*) AS n FROM d.a a GROUP BY a.id HAVING NOT EXISTS (SELECT id FROM d.b WHERE id=99)",
        "SELECT a.id, SUM(a.v) AS total FROM d.a a GROUP BY a.id HAVING SUM(a.v) > (SELECT MIN(v) FROM d.b WHERE id=99)",
        "SELECT a.id, SUM(a.v*b.v) AS total FROM d.a a, d.b b, d.c c WHERE a.id=b.id AND b.id=c.id GROUP BY a.id HAVING SUM(a.v*b.v) > (SELECT SUM(a.v*b.v)*0.0001000000 FROM d.a a, d.b b, d.c c WHERE a.id=b.id AND b.id=c.id) ORDER BY total DESC",
    ];
    let mut expected = Vec::new();
    for (i, query) in queries.iter().enumerate() {
        let rows = sql(&mut session, query).rows;
        let create = format!("CREATE VIEW d.v{i} AS {query}");
        session
            .execute(&create, &[], true)
            .unwrap_or_else(|error| panic!("{create}: {error:?}"));
        sql(&mut session, &create);
        let read = format!("SELECT * FROM d.v{i}");
        session.execute(&read, &[], true).unwrap();
        assert_eq!(sql(&mut session, &read).rows, rows, "{query}");
        expected.push(rows);
    }
    assert_eq!(expected[0], vec![vec![Cell::Int(1), Cell::Int(10)]]);
    assert!(expected[4].is_empty());
    assert!(expected[9].is_empty());
    assert!(
        session
            .execute(
                "CREATE VIEW d.bad AS SELECT (SELECT MIN(v) FROM d.b) AS x FROM d.a",
                &[],
                false
            )
            .is_err()
    );
    drop(session);
    fixture.engine.take();
    fixture.engine = Some(Engine::open(&fixture.path).unwrap());
    let mut session = fixture.session();
    for (i, rows) in expected.iter().enumerate() {
        assert_eq!(
            &sql(&mut session, &format!("SELECT * FROM d.v{i}")).rows,
            rows
        );
    }
}

#[test]
fn having_subquery_checks_each_leaf_for_definer_and_invoker() {
    let fixture = Fixture::new();
    let engine = fixture.engine.as_ref().unwrap();
    let mut admin = engine.session();
    for statement in [
        "CREATE DATABASE d",
        "CREATE TABLE d.a (id INT, v INT)",
        "CREATE TABLE d.b (id INT, v INT)",
        "CREATE TABLE d.c (id INT)",
        "INSERT INTO d.a VALUES (1, 10)",
        "INSERT INTO d.b VALUES (1, 5)",
        "INSERT INTO d.c VALUES (1)",
        "CREATE ROLE maker, reader",
        "CREATE USER m IDENTIFIED BY 'synthetic' DEFAULT ROLE maker",
        "CREATE USER r IDENTIFIED BY 'synthetic' DEFAULT ROLE reader",
        "GRANT CREATE VIEW ON DATABASE d TO maker",
        "GRANT SELECT ON TABLE d.a TO maker",
        "GRANT SELECT ON TABLE d.b TO maker",
        "GRANT SELECT ON TABLE d.c TO maker",
    ] {
        sql(&mut admin, statement);
    }
    let identity = |name| {
        engine
            .internal_account_user("sys", name, None)
            .unwrap()
            .unwrap()
            .session
    };
    let mut maker = engine.session_for_user(identity("m")).unwrap();
    let mut reader = engine.session_for_user(identity("r")).unwrap();
    let query = "SELECT a.id, SUM(a.v) AS total FROM d.a a GROUP BY a.id HAVING SUM(a.v) > (SELECT SUM(b.v) FROM d.b b JOIN d.c c ON b.id=c.id)";
    sql(&mut maker, &format!("CREATE VIEW d.v AS {query}"));
    sql(&mut maker, "SET view_security_type = 'INVOKER'");
    sql(&mut maker, &format!("CREATE VIEW d.vi AS {query}"));
    for statement in [
        "GRANT SELECT ON VIEW d.v TO reader",
        "GRANT SELECT ON VIEW d.vi TO reader",
        "GRANT SELECT ON TABLE d.a TO reader",
        "GRANT SELECT ON TABLE d.b TO reader",
    ] {
        sql(&mut admin, statement);
    }
    let definer = "SELECT * FROM d.v";
    let invoker = "SELECT * FROM d.vi";
    assert_eq!(
        sql(&mut reader, definer).rows,
        vec![vec![Cell::Int(1), Cell::Int(10)]]
    );
    for prepare in [true, false] {
        assert!(reader.execute(invoker, &[], prepare).is_err());
    }
    sql(&mut admin, "GRANT SELECT ON TABLE d.c TO reader");
    assert_eq!(
        sql(&mut reader, invoker).rows,
        sql(&mut reader, definer).rows
    );
    sql(&mut admin, "REVOKE SELECT ON TABLE d.c FROM maker");
    for prepare in [true, false] {
        assert!(reader.execute(definer, &[], prepare).is_err());
        assert!(
            maker
                .execute(&format!("CREATE VIEW d.denied AS {query}"), &[], prepare)
                .is_err()
        );
    }
    assert_eq!(sql(&mut reader, invoker).rows.len(), 1);
    sql(&mut admin, "REVOKE SELECT ON TABLE d.b FROM reader");
    assert!(reader.execute(invoker, &[], false).is_err());
}
