use crate::common::{Fixture, sql};
use mors_kernel::engine::{Cell, Engine, Session};
use std::sync::Arc;

fn user(engine: &Arc<Engine>, name: &str) -> Session {
    let identity = engine
        .internal_account_user("sys", name, None)
        .unwrap()
        .unwrap();
    engine.session_for_user(identity.session).unwrap()
}

#[test]
fn cte_view_binds_repeated_sources_and_rechecks_access_after_reopen() {
    let mut fixture = Fixture::new();
    let engine = fixture.engine.as_ref().unwrap();
    let mut admin = engine.session();
    for statement in [
        "CREATE DATABASE d",
        "CREATE TABLE d.a (id INT, v INT)",
        "CREATE TABLE d.b (id INT)",
        "INSERT INTO d.a VALUES (1,10),(2,20),(3,30)",
        "INSERT INTO d.b VALUES (1),(2),(3)",
        "CREATE ROLE maker, reader",
        "CREATE USER m IDENTIFIED BY 'synthetic' DEFAULT ROLE maker",
        "CREATE USER r IDENTIFIED BY 'synthetic' DEFAULT ROLE reader",
        "GRANT CONNECT ON ACCOUNT * TO maker",
        "GRANT CREATE VIEW ON DATABASE d TO maker",
        "GRANT SHOW TABLES ON DATABASE d TO maker",
        "GRANT SELECT ON TABLE d.a TO maker",
        "GRANT SELECT ON TABLE d.b TO maker",
    ] {
        sql(&mut admin, statement);
    }
    let mut maker = user(engine, "m");
    let mut reader = user(engine, "r");
    sql(&mut maker, "USE d");
    let query = "WITH c AS (SELECT id,v FROM a), next_c AS (SELECT id,v FROM c) SELECT b.id,c.v FROM b JOIN next_c c ON b.id=c.id WHERE c.v=(SELECT MAX(v) FROM next_c)";
    let create = format!("CREATE VIEW d.v AS {query}");
    maker.execute(&create, &[], true).unwrap();
    let expected = vec![vec![Cell::Int(3), Cell::Int(30)]];
    assert_eq!(sql(&mut maker, query).rows, expected);
    sql(&mut maker, &create);
    assert_eq!(
        sql(&mut admin, "SELECT view_definition FROM information_schema.views WHERE table_schema='d' AND table_name='v'").rows,
        vec![vec![Cell::Text(format!("{create};"))]]
    );
    sql(&mut admin, "GRANT SELECT ON VIEW d.v TO reader");
    assert_eq!(sql(&mut reader, "SELECT * FROM d.v").rows, expected);
    reader.execute("SELECT * FROM d.v", &[], true).unwrap();
    for prepare in [true, false] {
        let error = reader
            .execute("EXPLAIN ANALYZE SELECT COUNT(*) FROM d.v", &[], prepare)
            .unwrap_err();
        assert_eq!((error.code, error.state), (1235, "0A000"));
        assert_eq!(
            error.message,
            "EXPLAIN table scan is only supported for column tables"
        );
    }
    for table in ["a", "b"] {
        sql(
            &mut admin,
            &format!("REVOKE SELECT ON TABLE d.{table} FROM maker"),
        );
        for prepare in [true, false] {
            assert_eq!(
                reader
                    .execute("SELECT * FROM d.v", &[], prepare)
                    .unwrap_err()
                    .code,
                20101
            );
            assert!(
                maker
                    .execute(&format!("CREATE VIEW d.denied AS {query}"), &[], prepare)
                    .is_err()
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
    assert!(reader.execute("SELECT * FROM d.vi", &[], false).is_err());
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
                20101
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
    let mut reader = user(engine, "r");
    assert_eq!(sql(&mut reader, "SELECT * FROM d.v").rows, expected);
    assert_eq!(sql(&mut reader, "SELECT * FROM d.vi").rows, expected);
    reader.execute("SELECT * FROM d.v", &[], true).unwrap();
    let mut admin = engine.session();
    assert_eq!(
        sql(&mut admin, "SELECT view_definition FROM information_schema.views WHERE table_schema='d' AND table_name='v'").rows,
        vec![vec![Cell::Text(format!("{create};"))]]
    );
    sql(&mut admin, "REVOKE SELECT ON TABLE d.a FROM maker");
    assert_eq!(
        reader
            .execute("SELECT * FROM d.v", &[], false)
            .unwrap_err()
            .code,
        20101
    );
}

#[test]
fn cte_declaration_scope_is_the_same_for_views_and_queries() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    sql(&mut session, "CREATE TABLE t (id INT)");
    sql(&mut session, "INSERT INTO t VALUES (1),(2)");
    sql(&mut session, "CREATE TABLE later (id INT)");
    sql(&mut session, "INSERT INTO later VALUES (42)");
    let query = "WITH first_cte AS (SELECT id FROM t), second_cte AS (SELECT id FROM first_cte) SELECT id FROM second_cte WHERE id=(SELECT MAX(id) FROM first_cte)";
    let expected = vec![vec![Cell::Int(2)]];
    assert_eq!(sql(&mut session, query).rows, expected);
    sql(&mut session, &format!("CREATE VIEW v AS {query}"));
    assert_eq!(sql(&mut session, "SELECT * FROM v").rows, expected);
    let declaration_scope = "WITH earlier AS (SELECT id FROM later), later AS (SELECT id FROM t) SELECT id FROM earlier";
    assert_eq!(
        sql(&mut session, declaration_scope).rows,
        vec![vec![Cell::Int(42)]]
    );
    sql(
        &mut session,
        &format!("CREATE VIEW scoped AS {declaration_scope}"),
    );
    assert_eq!(
        sql(&mut session, "SELECT * FROM scoped").rows,
        vec![vec![Cell::Int(42)]]
    );
    for query in [
        "WITH c AS (SELECT id FROM t), c AS (SELECT id FROM t) SELECT id FROM c",
        "WITH RECURSIVE c AS (SELECT id FROM t) SELECT id FROM c",
    ] {
        assert!(session.execute(query, &[], false).is_err());
        assert!(
            session
                .execute(&format!("CREATE VIEW bad AS {query}"), &[], false)
                .is_err()
        );
    }
}

#[test]
fn aggregate_cte_view_matches_select_with_join_and_scalar_reference() {
    let mut fixture = Fixture::new();
    let mut session = fixture.session();
    for statement in [
        "CREATE TABLE supplier (id INT, name VARCHAR(20))",
        "CREATE TABLE sales (supplier_id INT, amount INT)",
        "INSERT INTO supplier VALUES (1,'one'),(2,'two')",
        "INSERT INTO sales VALUES (1,10),(1,5),(2,12)",
    ] {
        sql(&mut session, statement);
    }
    let query = "WITH totals AS (SELECT supplier_id, SUM(amount) AS total FROM sales GROUP BY supplier_id) SELECT supplier.id,supplier.name,totals.total FROM supplier JOIN totals ON supplier.id=totals.supplier_id WHERE totals.total=(SELECT MAX(total) FROM totals)";
    let expected = sql(&mut session, query).rows;
    assert!(!expected.is_empty());
    sql(&mut session, &format!("CREATE VIEW v AS {query}"));
    assert_eq!(sql(&mut session, "SELECT * FROM v").rows, expected);
    drop(session);
    fixture.engine.take();
    fixture.engine = Some(Engine::open(&fixture.path).unwrap());
    let mut session = fixture.session();
    assert_eq!(sql(&mut session, "SELECT * FROM v").rows, expected);
}

#[test]
fn view_sources_preserve_outer_correlations_and_row_membership() {
    let fixture = Fixture::new();
    let mut s = fixture.session();
    for q in [
        "CREATE TABLE t(k INT PRIMARY KEY,v INT)",
        "INSERT INTO t VALUES (1,5),(2,6),(3,NULL),(4,6)",
        "CREATE TABLE u(k INT PRIMARY KEY,v INT)",
        "INSERT INTO u VALUES (2,62),(5,65),(3,63)",
        "CREATE VIEW vt AS SELECT k,v FROM t",
        "CREATE VIEW vv AS SELECT k,v FROM vt",
    ] {
        sql(&mut s, q);
    }
    let expected = vec![
        vec![Cell::Int(1), Cell::Null],
        vec![Cell::Int(2), Cell::Int(62)],
        vec![Cell::Int(3), Cell::Int(63)],
        vec![Cell::Int(4), Cell::Null],
    ];
    let scalar = "SELECT d.k,(SELECT MAX(u.v) FROM u WHERE u.k=d.k) AS m FROM vt d ORDER BY 1";
    for q in [
        scalar,
        "SELECT d.k,(SELECT MAX(u.v) FROM u WHERE u.k=d.k) AS m FROM vv d ORDER BY 1",
        "SELECT d.k,(SELECT MAX(u.v) FROM u WHERE u.k=d.k) AS m FROM (SELECT * FROM vt) d ORDER BY 1",
    ] {
        let prepared = s.execute(q, &[], true).unwrap();
        assert_eq!(
            prepared
                .columns
                .iter()
                .map(|c| c.name.as_str())
                .collect::<Vec<_>>(),
            ["k", "m"]
        );
        assert_eq!(sql(&mut s, q).rows, expected);
    }
    assert_eq!(
        sql(&mut s, &format!("{scalar} LIMIT 2")).rows,
        expected[..2]
    );
    let member = "SELECT k FROM vt WHERE k IN (SELECT u.k FROM u WHERE u.v > vt.v) ORDER BY k";
    assert_eq!(sql(&mut s, member).rows, vec![vec![Cell::Int(2)]]);
    assert_eq!(
        sql(
            &mut s,
            "SELECT k FROM vt WHERE (k,v) IN (SELECT k,v FROM t) ORDER BY k"
        )
        .rows,
        vec![vec![Cell::Int(1)], vec![Cell::Int(2)], vec![Cell::Int(4)]]
    );
    sql(&mut s, "BEGIN");
    assert_eq!(
        sql(&mut s, &format!("{member} FOR UPDATE")).rows,
        vec![vec![Cell::Int(2)]]
    );
    sql(&mut s, "ROLLBACK");
    sql(
        &mut s,
        "CREATE TABLE temp_dest AS SELECT d.k,(SELECT MAX(u.v) FROM u WHERE u.k=d.k) AS m FROM vt d",
    );
    let stored = sql(&mut s, "SELECT * FROM temp_dest ORDER BY k");
    assert_eq!(stored.rows, expected);
    assert_eq!(
        stored
            .columns
            .iter()
            .map(|c| (c.name.as_str(), c.kind.as_str()))
            .collect::<Vec<_>>(),
        [("k", "int32"), ("m", "int32")]
    );
    sql(&mut s, &format!("PREPARE s FROM '{scalar}'"));
    assert_eq!(sql(&mut s, "EXECUTE s").rows, expected);
}

#[test]
fn view_outer_subquery_uses_callers_grants() {
    let fixture = Fixture::new();
    let engine = fixture.engine.as_ref().unwrap();
    let mut admin = fixture.session();
    for statement in [
        "CREATE TABLE t(k INT PRIMARY KEY, v INT)",
        "INSERT INTO t VALUES (1,5),(2,6)",
        "CREATE VIEW vt AS SELECT k,v FROM t",
        "CREATE ROLE reader",
        "CREATE USER r IDENTIFIED BY 'synthetic' DEFAULT ROLE reader",
        "GRANT SELECT ON VIEW default.vt TO reader",
    ] {
        sql(&mut admin, statement);
    }
    let mut reader = user(engine, "r");
    assert_eq!(
        sql(&mut reader, "SELECT v FROM vt ORDER BY k").rows.len(),
        2
    );
    let query = "SELECT d.k,(SELECT MAX(t.v) FROM t WHERE t.k=d.k) AS m FROM vt d ORDER BY 1";
    let assert_denied = |reader: &mut Session, query: &str| {
        for prepare in [false, true] {
            let error = reader.execute(query, &[], prepare).unwrap_err();
            assert_eq!(
                (error.code, error.state),
                (20101, "HY000"),
                "{query}: {error:?}"
            );
        }
    };
    assert_denied(&mut reader, query);
    assert_denied(&mut reader, "SELECT * FROM (SELECT * FROM missing) d");
    sql(&mut admin, "GRANT SELECT ON TABLE default.t TO reader");
    assert_eq!(
        sql(&mut reader, query).rows,
        vec![
            vec![Cell::Int(1), Cell::Int(5)],
            vec![Cell::Int(2), Cell::Int(6)]
        ]
    );
    sql(&mut admin, "REVOKE SELECT ON TABLE default.t FROM reader");
    assert_denied(&mut reader, query);
}

#[test]
fn view_subqueries_preserve_scoped_binding_diagnostics() {
    let fixture = Fixture::new();
    let mut s = fixture.session();
    for q in [
        "CREATE TABLE t(k INT PRIMARY KEY,v INT)",
        "CREATE TABLE u(k INT PRIMARY KEY,v INT)",
        "CREATE VIEW vt AS SELECT k,v FROM t",
    ] {
        sql(&mut s, q);
    }
    for (q, code, state, details) in [
        (
            "SELECT d.k, (SELECT max(u.v) FROM u WHERE u.k=d.bad) m FROM vt d",
            20301,
            "HY000",
            &["column", "bad"][..],
        ),
        (
            "SELECT d.k FROM vt d WHERE d.k IN (SELECT u.k FROM u WHERE u.v>d.bad)",
            20301,
            "HY000",
            &["column", "bad"],
        ),
        (
            "SELECT (SELECT bad FROM u) FROM vt",
            20301,
            "HY000",
            &["column", "bad"],
        ),
        (
            "SELECT (SELECT d.bad) FROM vt d",
            20301,
            "HY000",
            &["column", "bad"],
        ),
        (
            "SELECT (SELECT MAX(u.v)+d.k FROM u WHERE u.k=d.k) FROM vt d",
            20302,
            "HY000",
            &["d.k", "GROUP BY", "aggregate"],
        ),
        (
            "SELECT (SELECT u.v, u.k FROM u) FROM vt d",
            1241,
            "21000",
            &["Operand should contain 1 column(s)"],
        ),
        (
            "SELECT * FROM vt WHERE k in (SELECT u.k, u.v FROM u)",
            20301,
            "HY000",
            &["subquery returns more than 1 column"],
        ),
        (
            "SELECT * FROM vt WHERE k=(SELECT u.k FROM u WHERE bad=1)",
            20301,
            "HY000",
            &["column", "bad"],
        ),
        (
            "SELECT d.k, (SELECT max(u.v) FROM u WHERE u.k=x.k) m FROM vt d",
            20301,
            "HY000",
            &["missing FROM-clause entry for table 'x'"],
        ),
    ] {
        for prepare in [false, true] {
            let error = s.execute(q, &[], prepare).unwrap_err();
            assert_eq!((error.code, error.state), (code, state), "{q}: {error:?}");
            for detail in details {
                assert!(error.message.contains(detail), "{q}: {error:?}");
            }
            assert!(!error.message.contains("__mors_"), "{q}: {error:?}");
        }
    }
}

#[test]
fn computed_aggregate_sources_write_atomically_and_reopen() {
    let mut fixture = Fixture::new();
    let mut session = fixture.session();
    for statement in [
        "CREATE TABLE marks(bucket INT, tag INT, pts INT)",
        "INSERT INTO marks VALUES (1,3,2),(1,3,4),(1,3,4),(2,4,5)",
        "CREATE VIEW stored_marks AS SELECT bucket,tag,pts FROM marks",
        "CREATE TABLE sink(a VARCHAR(12))",
    ] {
        sql(&mut session, statement);
    }
    let insert = "INSERT INTO sink SELECT SUBSTRING('abcdef',MAX(pts)) AS a FROM stored_marks";
    session.execute(insert, &[], true).unwrap();
    assert!(sql(&mut session, "SELECT a FROM sink").rows.is_empty());
    assert_eq!(sql(&mut session, insert).affected, 1);
    sql(
        &mut session,
        "CREATE TABLE copy AS SELECT TRIM(CAST(MAX(pts) AS CHAR)) AS a FROM stored_marks",
    );
    sql(
        &mut session,
        "CREATE VIEW computed AS SELECT SUBSTRING('abcdef',MAX(pts)) AS a FROM stored_marks",
    );
    let bad = "INSERT INTO sink SELECT CAST(pts AS DECIMAL(2,3)) FROM stored_marks";
    for prepare in [true, false] {
        let error = session.execute(bad, &[], prepare).unwrap_err();
        assert_eq!((error.code, error.state), (1064, "42000"));
        assert!(error.message.contains("DECIMAL precision"));
    }
    let grouped = "WITH c AS (SELECT * FROM stored_marks) \
        SELECT (bucket+tag) AS b, SUBSTRING('abcdef',COUNT(DISTINCT pts)+1) AS a FROM c \
        GROUP BY 1,tag HAVING COUNT(DISTINCT pts)>? ORDER BY COUNT(DISTINCT pts),1";
    assert_eq!(
        session.execute(grouped, &[], true).unwrap().columns[1].name,
        "a"
    );
    assert_eq!(
        session
            .execute(grouped, &[Cell::Int(1)], false)
            .unwrap()
            .rows,
        vec![vec![Cell::Int(4), Cell::Text("cdef".into())]]
    );
    let branches = "SELECT * FROM (SELECT TRIM(CAST(MAX(pts) AS CHAR)) AS a FROM marks) d \
        UNION ALL SELECT 'q'";
    assert_eq!(
        sql(&mut session, branches).rows,
        vec![vec![Cell::Text("5".into())], vec![Cell::Text("q".into())]]
    );

    drop(session);
    fixture.engine.take();
    fixture.engine = Some(Engine::open(&fixture.path).unwrap());
    let mut session = fixture.session();
    for (table, want) in [("computed", "ef"), ("sink", "ef"), ("copy", "5")] {
        let read = sql(&mut session, &format!("SELECT a FROM {table}"));
        assert_eq!(read.columns[0].name, "a");
        assert_eq!(read.rows, vec![vec![Cell::Text(want.into())]]);
    }
}
