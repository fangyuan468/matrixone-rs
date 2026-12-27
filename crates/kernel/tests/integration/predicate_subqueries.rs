use crate::common::{Fixture, sql};
use mors_kernel::engine::Cell;

#[test]
fn correlated_not_exists_preserves_parenthesized_outer_filter() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    for statement in [
        "CREATE TABLE jobs(id INT PRIMARY KEY, visible TINYINT)",
        "CREATE TABLE claims(job_id INT PRIMARY KEY, expires_at TIMESTAMP(6))",
        "INSERT INTO jobs VALUES (1,1),(2,NULL),(3,0),(4,1),(5,1)",
        "INSERT INTO claims VALUES (4,'2025-01-01 00:00:00'),(5,'2023-01-01 00:00:00')",
    ] {
        sql(&mut session, statement);
    }
    let query = "SELECT id FROM jobs WHERE id >= 1 AND NOT EXISTS (SELECT 1 FROM claims WHERE job_id = jobs.id AND expires_at > '2024-01-01 00:00:00') AND (visible = true OR visible IS NULL) ORDER BY id";
    assert_eq!(
        sql(&mut session, query).rows,
        vec![vec![Cell::Int(1)], vec![Cell::Int(2)], vec![Cell::Int(5)]]
    );
}

#[test]
fn w4_p1e_split_residuals_and_alias_shadowing() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    for statement in [
        "CREATE TABLE p1e_outer(seq INT, k INT, v INT)",
        "CREATE TABLE p1e_inner(k INT, v INT, received DATE, committed DATE)",
        "INSERT INTO p1e_outer VALUES (1,1,10),(2,1,10),(3,2,10),(4,3,10),(5,NULL,10),(6,1,NULL)",
        "INSERT INTO p1e_inner VALUES (1,10,'2020-01-02','2020-01-01'),(1,20,'2020-01-01','2020-01-01'),(2,20,'2020-01-02','2020-01-01'),(3,NULL,'2020-01-02','2020-01-01'),(NULL,20,'2020-01-02','2020-01-01')",
    ] {
        sql(&mut session, statement);
    }
    let truth = "SELECT o.seq, EXISTS(SELECT 1 FROM p1e_inner i WHERE i.k=o.k AND i.v<>o.v), NOT EXISTS(SELECT 1 FROM p1e_inner j WHERE j.k=o.k AND j.v<>o.v AND j.received>j.committed), NOT EXISTS(SELECT 1 FROM p1e_inner j WHERE j.k=o.k AND j.received>j.committed) FROM p1e_outer o ORDER BY o.seq";
    assert_eq!(
        sql(&mut session, truth).rows,
        vec![
            vec![Cell::Int(1), Cell::Int(1), Cell::Int(1), Cell::Int(0)],
            vec![Cell::Int(2), Cell::Int(1), Cell::Int(1), Cell::Int(0)],
            vec![Cell::Int(3), Cell::Int(1), Cell::Int(0), Cell::Int(0)],
            vec![Cell::Int(4), Cell::Int(0), Cell::Int(1), Cell::Int(0)],
            vec![Cell::Int(5), Cell::Int(0), Cell::Int(1), Cell::Int(1)],
            vec![Cell::Int(6), Cell::Int(0), Cell::Int(1), Cell::Int(0)],
        ]
    );
    let query = "SELECT o.k FROM p1e_outer o WHERE EXISTS(SELECT 1 FROM p1e_inner i WHERE i.k=o.k AND i.v<>o.v) AND NOT EXISTS(SELECT 1 FROM p1e_inner j WHERE j.k=o.k AND j.v<>o.v AND j.received>j.committed) ORDER BY o.k";
    assert_eq!(
        sql(&mut session, query).rows,
        vec![vec![Cell::Int(1)], vec![Cell::Int(1)]]
    );
    let shadow = "SELECT o.seq FROM p1e_outer o WHERE EXISTS(SELECT 1 FROM p1e_inner o WHERE o.k=2 AND o.v=20) AND o.seq=1";
    assert_eq!(sql(&mut session, shadow).rows, vec![vec![Cell::Int(1)]]);
    session
        .cancel
        .store(true, std::sync::atomic::Ordering::Release);
    assert_eq!(session.execute(query, &[], false).unwrap_err().code, 1317);
    session
        .cancel
        .store(false, std::sync::atomic::Ordering::Release);
    assert_eq!(
        sql(&mut session, query).rows,
        vec![vec![Cell::Int(1)], vec![Cell::Int(1)]]
    );
}

#[test]
fn grouped_having_subquery_does_not_rebind_outer_aggregate() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    for statement in [
        "CREATE TABLE t1(a INT,b INT)",
        "CREATE TABLE t2(c INT,d INT)",
        "INSERT INTO t1 VALUES(1,10),(2,10),(1,20),(2,20),(3,20),(2,30),(4,40)",
        "INSERT INTO t2 VALUES(2,10),(2,20),(4,10),(5,10),(3,20),(2,40)",
    ] {
        sql(&mut session, statement);
    }
    let query =
        "SELECT a FROM t1 GROUP BY a HAVING EXISTS(SELECT c FROM t2 GROUP BY c HAVING SUM(a) = c)";
    for prepare in [false, true] {
        let error = session.execute(query, &[], prepare).unwrap_err();
        assert_eq!((error.code, error.state), (1235, "0A000"));
        assert_eq!(
            error.message,
            "correlated references at this query stage are not implemented"
        );
    }
}

#[test]
fn nested_same_table_scans_keep_transaction_view_and_release_resources() {
    use std::sync::atomic::Ordering;
    let fixture = Fixture::new();
    let mut session = fixture.session();
    for statement in [
        "CREATE TABLE nested_a(id INT PRIMARY KEY, v INT)",
        "CREATE TABLE nested_b(id INT PRIMARY KEY)",
        "CREATE VIEW nested_v AS SELECT id FROM nested_b",
        "INSERT INTO nested_a VALUES(1,10),(2,20)",
        "INSERT INTO nested_b VALUES(1)",
    ] {
        sql(&mut session, statement);
    }
    let query = "SELECT a.id,x.id FROM nested_a a JOIN nested_a x ON x.id=a.id WHERE EXISTS(SELECT 1 FROM nested_b b WHERE b.id=a.id) ORDER BY a.id";
    let expected = vec![vec![Cell::Int(1), Cell::Int(1)]];
    assert_eq!(sql(&mut session, query).rows, expected);
    sql(&mut session, "START TRANSACTION READ ONLY");
    assert_eq!(sql(&mut session, query).rows, expected);
    sql(&mut session, "ROLLBACK");
    sql(&mut session, "BEGIN");
    sql(&mut session, "INSERT INTO nested_b VALUES(2)");
    let written = vec![
        vec![Cell::Int(1), Cell::Int(1)],
        vec![Cell::Int(2), Cell::Int(2)],
    ];
    assert_eq!(sql(&mut session, query).rows, written);
    assert_eq!(sql(&mut session, "SELECT a.id FROM nested_a a WHERE a.id IN (SELECT v.id FROM nested_v v WHERE v.id=a.id) ORDER BY a.id").rows, vec![vec![Cell::Int(1)], vec![Cell::Int(2)]]);
    session.cancel.store(true, Ordering::Release);
    assert_eq!(session.execute(query, &[], false).unwrap_err().code, 1317);
    session.cancel.store(false, Ordering::Release);
    assert_eq!(sql(&mut session, query).rows, written);
    sql(&mut session, "ROLLBACK");
    assert_eq!(sql(&mut session, query).rows, expected);
    sql(&mut session, "INSERT INTO nested_b VALUES(3)");
    assert_eq!(
        sql(&mut session, "SELECT COUNT(*) FROM nested_b").rows,
        vec![vec![Cell::Int(2)]]
    );
}

#[test]
fn correlated_in_rechecks_permissions_and_reads_transaction_snapshot() {
    let fixture = Fixture::new();
    let engine = fixture.engine.as_ref().unwrap();
    let mut admin = engine.session();
    for statement in [
        "CREATE DATABASE ci_security",
        "CREATE TABLE ci_security.a(k INT, v INT)",
        "CREATE TABLE ci_security.b(k INT, v INT)",
        "INSERT INTO ci_security.a VALUES(1,10),(2,20)",
        "INSERT INTO ci_security.b VALUES(1,10),(2,NULL)",
        "CREATE ROLE ci_reader",
        "CREATE USER ci_user IDENTIFIED BY 'synthetic' DEFAULT ROLE ci_reader",
        "GRANT SELECT ON TABLE ci_security.a TO ci_reader",
    ] {
        sql(&mut admin, statement);
    }
    let identity = engine
        .internal_account_user("sys", "ci_user", None)
        .unwrap()
        .unwrap()
        .session;
    let mut user = engine.session_for_user(identity).unwrap();
    let statement = "SELECT a.v FROM ci_security.a a WHERE a.v IN (SELECT b.v FROM ci_security.b b WHERE b.k=a.k)";
    assert!(user.execute(statement, &[], true).is_err());
    assert!(user.execute(statement, &[], false).is_err());
    sql(
        &mut admin,
        "GRANT SELECT ON TABLE ci_security.b TO ci_reader",
    );
    assert!(user.execute(statement, &[], true).is_ok());
    assert_eq!(sql(&mut user, statement).rows, vec![vec![Cell::Int(10)]]);
    sql(
        &mut admin,
        "REVOKE SELECT ON TABLE ci_security.b FROM ci_reader",
    );
    assert!(user.execute(statement, &[], false).is_err());
    sql(
        &mut admin,
        "GRANT SELECT ON TABLE ci_security.b TO ci_reader",
    );
    sql(
        &mut admin,
        "REVOKE SELECT ON TABLE ci_security.a FROM ci_reader",
    );
    assert!(user.execute(statement, &[], false).is_err());
    sql(&mut admin, "BEGIN");
    sql(&mut admin, "INSERT INTO ci_security.b VALUES(2,20)");
    assert_eq!(
        sql(&mut admin, statement).rows,
        vec![vec![Cell::Int(10)], vec![Cell::Int(20)]]
    );
    sql(&mut admin, "ROLLBACK");
    assert_eq!(sql(&mut admin, statement).rows, vec![vec![Cell::Int(10)]]);
}

#[test]
fn parenthesized_predicate_subqueries_keep_scope_and_clauses() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    for statement in [
        "CREATE TABLE par_outer(id INT)",
        "CREATE TABLE par_inner(id INT)",
        "INSERT INTO par_outer VALUES(1),(2),(NULL)",
        "INSERT INTO par_inner VALUES(1),(NULL)",
    ] {
        sql(&mut session, statement);
    }
    assert_eq!(
        sql(&mut session, "SELECT o.id FROM par_outer o WHERE EXISTS ((SELECT 1 FROM par_inner i WHERE i.id=o.id)) ORDER BY o.id").rows,
        vec![vec![Cell::Int(1)]]
    );
    assert_eq!(
        sql(&mut session, "SELECT o.id FROM par_outer o WHERE NOT EXISTS ((SELECT 1 FROM par_inner i WHERE i.id=o.id)) ORDER BY o.id").rows,
        vec![vec![Cell::Null], vec![Cell::Int(2)]]
    );
    assert_eq!(
        sql(&mut session, "SELECT EXISTS (((SELECT id FROM par_inner WHERE id=9) UNION (SELECT id FROM par_inner WHERE id=9)))").rows,
        vec![vec![Cell::Int(0)]]
    );
    assert_eq!(
        sql(
            &mut session,
            "SELECT EXISTS ((SELECT id FROM par_inner LIMIT 0))"
        )
        .rows,
        vec![vec![Cell::Int(0)]]
    );
}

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
    assert_eq!(
        sql(
            &mut session,
            "SELECT id FROM a WHERE EXISTS(SELECT id FROM b WHERE b.id=a.id)"
        )
        .rows,
        vec![vec![Cell::Int(1)]]
    );
    assert_eq!(
        sql(
            &mut session,
            "SELECT EXISTS(SELECT id FROM b UNION SELECT id FROM a)"
        )
        .rows,
        vec![vec![Cell::Int(1)]]
    );
    let exists_offset = "SELECT EXISTS(SELECT id FROM b LIMIT 1 OFFSET 1)";
    assert!(session.execute(exists_offset, &[], true).is_ok());
    assert_eq!(
        sql(&mut session, exists_offset).rows,
        vec![vec![Cell::Int(1)]]
    );
    for statement in [
        "SELECT (1,2) IN (SELECT id FROM b)",
        "SELECT 1 IN (SELECT id,v FROM b)",
        "SELECT id FROM a WHERE id IN (SELECT v FROM b)",
        "SELECT id FROM a WHERE 1=0 AND EXISTS(SELECT id FROM missing)",
        "SELECT EXISTS(SELECT missing FROM b)",
        "SELECT 1 LIMIT (SELECT id FROM b)",
        "SELECT 1 LIMIT (EXISTS(SELECT id FROM b))",
        "SELECT NULL IN (SELECT j FROM typed)",
        "SELECT NULL IN (SELECT v FROM typed)",
        "SELECT v IN (SELECT NULL) FROM typed",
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

    let delete = "DELETE FROM a WHERE EXISTS(SELECT id FROM b)";
    let prepared = session.execute(delete, &[], true).unwrap();
    assert_eq!(prepared.parameters, 0);
    assert_eq!(prepared.affected, 0);
    assert!(prepared.columns.is_empty());
    assert_eq!(
        sql(&mut session, "SELECT COUNT(*) FROM a").rows,
        vec![vec![Cell::Int(3)]]
    );
    assert_eq!(sql(&mut session, delete).affected, 3);
    assert!(sql(&mut session, "SELECT id FROM a").rows.is_empty());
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
    sql(&mut session, "CREATE TABLE a(id INT)");
    sql(&mut session, "INSERT INTO a VALUES(1)");
    let terms = (0..33)
        .map(|n| format!("EXISTS(SELECT {n})"))
        .collect::<Vec<_>>();
    for source in ["", " FROM a"] {
        let within = format!("SELECT {}{source}", terms[..32].join(","));
        assert_eq!(
            session.execute(&within, &[], true).unwrap().columns.len(),
            32
        );
        let over = format!("SELECT {}{source}", terms.join(","));
        for prepare in [false, true] {
            let error = session.execute(&over, &[], prepare).unwrap_err();
            assert_eq!(error.code, 1037);
            assert_eq!(error.state, "HY001");
        }
        assert_eq!(
            sql(&mut session, &within).rows,
            vec![vec![Cell::Int(1); 32]]
        );
    }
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
fn independent_in_join_rechecks_each_source_permission() {
    let fixture = Fixture::new();
    let engine = fixture.engine.as_ref().unwrap();
    let mut admin = engine.session();
    for statement in [
        "CREATE DATABASE shared_security",
        "CREATE TABLE shared_security.a(k INT)",
        "CREATE TABLE shared_security.b(k INT)",
        "CREATE TABLE shared_security.r(k INT)",
        "INSERT INTO shared_security.a VALUES(1)",
        "INSERT INTO shared_security.b VALUES(1)",
        "INSERT INTO shared_security.r VALUES(1)",
        "CREATE ROLE shared_reader",
        "CREATE USER shared_user IDENTIFIED BY 'synthetic' DEFAULT ROLE shared_reader",
        "GRANT SELECT ON TABLE shared_security.a TO shared_reader",
        "GRANT SELECT ON TABLE shared_security.b TO shared_reader",
    ] {
        sql(&mut admin, statement);
    }
    let identity = engine
        .internal_account_user("sys", "shared_user", None)
        .unwrap()
        .unwrap()
        .session;
    let mut user = engine.session_for_user(identity).unwrap();
    let query = "SELECT a.k FROM shared_security.a a JOIN shared_security.b b ON a.k=b.k WHERE a.k IN (SELECT k FROM shared_security.r)";
    assert_eq!(user.execute(query, &[], false).unwrap_err().code, 20101);
    sql(
        &mut admin,
        "GRANT SELECT ON TABLE shared_security.r TO shared_reader",
    );
    assert_eq!(sql(&mut user, query).rows, vec![vec![Cell::Int(1)]]);
    sql(
        &mut admin,
        "REVOKE SELECT ON TABLE shared_security.r FROM shared_reader",
    );
    assert_eq!(user.execute(query, &[], false).unwrap_err().code, 20101);
}

#[test]
fn correlated_exists_filter_rechecks_both_sources_and_transaction() {
    let fixture = Fixture::new();
    let engine = fixture.engine.as_ref().unwrap();
    let mut admin = engine.session();
    for statement in [
        "CREATE DATABASE semi_security",
        "CREATE TABLE semi_security.a(id INT)",
        "CREATE TABLE semi_security.b(id INT)",
        "CREATE VIEW semi_security.v AS SELECT id FROM semi_security.b",
        "INSERT INTO semi_security.a VALUES(1),(2)",
        "CREATE ROLE semi_reader",
        "CREATE USER semi_user IDENTIFIED BY 'synthetic' DEFAULT ROLE semi_reader",
        "GRANT SELECT ON TABLE semi_security.a TO semi_reader",
    ] {
        sql(&mut admin, statement);
    }
    let identity = engine
        .internal_account_user("sys", "semi_user", None)
        .unwrap()
        .unwrap()
        .session;
    let mut user = engine.session_for_user(identity).unwrap();
    let statement = "SELECT a.id FROM semi_security.a a WHERE EXISTS(SELECT 1 FROM semi_security.b b WHERE b.id=a.id)";
    let joined = "SELECT a.id FROM semi_security.a a JOIN semi_security.a x ON x.id=a.id WHERE EXISTS(SELECT 1 FROM semi_security.b b WHERE b.id=a.id AND b.id<>x.id)";
    let inner_view = "SELECT a.id FROM semi_security.a a WHERE EXISTS(SELECT 1 FROM semi_security.v b WHERE b.id=a.id)";
    let parenthesized = "SELECT a.id FROM semi_security.a a WHERE EXISTS ((SELECT 1 FROM semi_security.b b WHERE b.id=a.id))";
    let union =
        "SELECT EXISTS (((SELECT id FROM semi_security.a) UNION (SELECT id FROM semi_security.b)))";
    for query in [statement, parenthesized, joined, union] {
        assert!(user.execute(query, &[], true).is_err());
        assert!(user.execute(query, &[], false).is_err());
    }
    sql(
        &mut admin,
        "GRANT SELECT ON TABLE semi_security.b TO semi_reader",
    );
    for query in [statement, parenthesized, joined] {
        let prepared = user.execute(query, &[], true);
        assert!(prepared.is_ok(), "{query}: {prepared:?}");
        assert!(sql(&mut user, query).rows.is_empty());
    }
    assert!(user.execute(union, &[], true).is_ok());
    assert_eq!(sql(&mut user, union).rows, vec![vec![Cell::Int(1)]]);
    sql(
        &mut admin,
        "REVOKE SELECT ON TABLE semi_security.a FROM semi_reader",
    );
    for query in [statement, parenthesized, joined, union] {
        assert!(user.execute(query, &[], false).is_err());
    }
    sql(
        &mut admin,
        "GRANT SELECT ON TABLE semi_security.a TO semi_reader",
    );
    sql(
        &mut admin,
        "REVOKE SELECT ON TABLE semi_security.b FROM semi_reader",
    );
    for query in [statement, parenthesized, joined, union] {
        assert!(user.execute(query, &[], false).is_err());
    }
    sql(&mut admin, "BEGIN");
    sql(&mut admin, "INSERT INTO semi_security.b VALUES(1)");
    for query in [statement, parenthesized] {
        assert_eq!(sql(&mut admin, query).rows, vec![vec![Cell::Int(1)]]);
    }
    assert!(sql(&mut admin, joined).rows.is_empty());
    assert_eq!(sql(&mut admin, inner_view).rows, vec![vec![Cell::Int(1)]]);
    sql(&mut admin, "ROLLBACK");
    for query in [statement, parenthesized] {
        assert!(sql(&mut admin, query).rows.is_empty());
    }
    assert!(sql(&mut admin, inner_view).rows.is_empty());
}

#[test]
fn dml_in_subqueries_bind_target_rows_and_share_transaction_views() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    for statement in [
        "CREATE TABLE a(id INT PRIMARY KEY,k INT,v INT)",
        "INSERT INTO a VALUES (1,1,10),(2,1,20),(3,2,30),(4,2,NULL)",
        "CREATE TABLE b(id INT,k INT)",
        "INSERT INTO b VALUES (1,1),(NULL,1),(3,9)",
    ] {
        sql(&mut session, statement);
    }

    let independent_update = "UPDATE a SET v=100 WHERE id IN (SELECT id FROM b WHERE k=1 AND id>?)";
    assert_eq!(
        session
            .execute(independent_update, &[], true)
            .unwrap()
            .parameters,
        1
    );
    assert_eq!(
        session
            .execute(independent_update, &[Cell::Int(0)], false)
            .unwrap()
            .affected,
        1
    );

    let correlated_update =
        "UPDATE a AS target SET v=v+1 WHERE target.k IN (SELECT b.k FROM b WHERE b.id=target.id)";
    assert!(session.execute(correlated_update, &[], true).is_ok());
    assert_eq!(sql(&mut session, correlated_update).affected, 1);
    assert_eq!(
        sql(&mut session, "SELECT id,v FROM a WHERE id<=2 ORDER BY id").rows,
        vec![
            vec![Cell::Int(1), Cell::Int(101)],
            vec![Cell::Int(2), Cell::Int(20)]
        ]
    );

    let correlated_delete =
        "DELETE FROM a AS target WHERE target.id NOT IN (SELECT b.id FROM b WHERE b.k=target.k)";
    assert!(session.execute(correlated_delete, &[], true).is_ok());
    assert_eq!(sql(&mut session, correlated_delete).affected, 2);
    assert_eq!(
        sql(&mut session, "SELECT id FROM a ORDER BY id").rows,
        vec![vec![Cell::Int(1)], vec![Cell::Int(2)]]
    );

    let independent_delete = "DELETE FROM a WHERE id IN (SELECT id FROM b WHERE id=1)";
    assert!(session.execute(independent_delete, &[], true).is_ok());
    assert_eq!(sql(&mut session, independent_delete).affected, 1);
    assert_eq!(
        sql(&mut session, "SELECT id,v FROM a").rows,
        vec![vec![Cell::Int(2), Cell::Int(20)]]
    );

    sql(&mut session, "BEGIN");
    sql(&mut session, "INSERT INTO b VALUES(2,1)");
    assert_eq!(
        sql(
            &mut session,
            "UPDATE a SET v=200 WHERE id IN (SELECT id FROM b WHERE id=2)"
        )
        .affected,
        1
    );
    assert_eq!(
        sql(&mut session, "SELECT v FROM a").rows,
        vec![vec![Cell::Int(200)]]
    );
    sql(&mut session, "ROLLBACK");
    assert_eq!(
        sql(&mut session, "SELECT v FROM a").rows,
        vec![vec![Cell::Int(20)]]
    );

    for statement in [
        "CREATE TEMPORARY TABLE temp_target(id INT PRIMARY KEY,k INT)",
        "INSERT INTO temp_target VALUES(1,1),(2,2)",
        "CREATE TEMPORARY TABLE temp_source(id INT)",
        "INSERT INTO temp_source VALUES(2)",
    ] {
        sql(&mut session, statement);
    }
    assert_eq!(
        sql(
            &mut session,
            "UPDATE temp_target AS target SET k=k+10 WHERE target.id IN (SELECT b.id FROM b WHERE b.k=target.k)"
        )
        .affected,
        1
    );
    assert_eq!(
        sql(
            &mut session,
            "DELETE FROM temp_target WHERE id IN (SELECT id FROM temp_source)"
        )
        .affected,
        1
    );
    assert_eq!(
        sql(&mut session, "SELECT id,k FROM temp_target").rows,
        vec![vec![Cell::Int(1), Cell::Int(11)]]
    );
}

#[test]
fn dml_in_subqueries_recheck_source_privileges() {
    let fixture = Fixture::new();
    let engine = fixture.engine.as_ref().unwrap();
    let mut admin = engine.session();
    for statement in [
        "CREATE TABLE dml_target(id INT PRIMARY KEY,v INT)",
        "INSERT INTO dml_target VALUES(1,1),(2,2)",
        "CREATE TABLE dml_source(id INT)",
        "INSERT INTO dml_source VALUES(1)",
        "CREATE ROLE dml_writer",
        "CREATE USER dml_user IDENTIFIED BY 'synthetic' DEFAULT ROLE dml_writer",
        "GRANT UPDATE ON TABLE default.dml_target TO dml_writer",
        "GRANT DELETE ON TABLE default.dml_target TO dml_writer",
    ] {
        sql(&mut admin, statement);
    }
    let identity = engine
        .internal_account_user("sys", "dml_user", None)
        .unwrap()
        .unwrap()
        .session;
    let mut user = engine.session_for_user(identity).unwrap();
    let update = "UPDATE dml_target SET v=9 WHERE id IN (SELECT id FROM dml_source)";
    let delete = "DELETE FROM dml_target WHERE id IN (SELECT id FROM dml_source)";
    for statement in [update, delete] {
        for prepare in [false, true] {
            assert!(user.execute(statement, &[], prepare).is_err());
        }
    }

    sql(
        &mut admin,
        "GRANT SELECT ON TABLE default.dml_source TO dml_writer",
    );
    assert!(user.execute(update, &[], true).is_ok());
    assert_eq!(sql(&mut user, update).affected, 1);
    sql(
        &mut admin,
        "REVOKE SELECT ON TABLE default.dml_source FROM dml_writer",
    );
    for prepare in [false, true] {
        assert!(user.execute(update, &[], prepare).is_err());
        assert!(user.execute(delete, &[], prepare).is_err());
    }
    assert_eq!(
        sql(&mut admin, "SELECT id,v FROM dml_target ORDER BY id").rows,
        vec![
            vec![Cell::Int(1), Cell::Int(9)],
            vec![Cell::Int(2), Cell::Int(2)]
        ]
    );

    sql(
        &mut admin,
        "GRANT SELECT ON TABLE default.dml_source TO dml_writer",
    );
    assert!(user.execute(delete, &[], true).is_ok());
    assert_eq!(sql(&mut user, delete).affected, 1);
    assert_eq!(
        sql(&mut admin, "SELECT id FROM dml_target").rows,
        vec![vec![Cell::Int(2)]]
    );
}

#[test]
fn independent_in_hash_probe_avoids_quadratic_comparisons() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    sql(&mut session, "CREATE TABLE a(id INT)");
    sql(&mut session, "CREATE TABLE b(id INT)");
    let a = (0..1001).map(|_| "(0)").collect::<Vec<_>>().join(",");
    let b = (0..1001).map(|_| "(1)").collect::<Vec<_>>().join(",");
    sql(&mut session, &format!("INSERT INTO a VALUES {a}"));
    sql(&mut session, &format!("INSERT INTO b VALUES {b}"));
    assert!(
        sql(
            &mut session,
            "SELECT id FROM a WHERE id IN (SELECT id FROM b)"
        )
        .rows
        .is_empty()
    );
    assert_eq!(
        sql(
            &mut session,
            "SELECT id FROM a WHERE id NOT IN (SELECT id FROM b)"
        )
        .rows
        .len(),
        1001
    );

    sql(&mut session, "INSERT INTO b VALUES (NULL)");
    sql(&mut session, "CREATE TABLE n(id INT)");
    let nulls = (0..1001).map(|_| "(NULL)").collect::<Vec<_>>().join(",");
    sql(&mut session, &format!("INSERT INTO n VALUES {nulls}"));
    for statement in [
        "SELECT id IN (SELECT id FROM b) FROM a",
        "SELECT id NOT IN (SELECT id FROM b) FROM a",
        "SELECT id IN (SELECT id FROM n) FROM a",
    ] {
        let result = sql(&mut session, statement);
        assert_eq!(result.rows.len(), 1001);
        assert!(result.rows.iter().all(|row| row == &[Cell::Null]));
    }
}

#[test]
fn independent_row_in_preserves_mark_nulls_and_comparison_types() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    for statement in [
        "CREATE TABLE r(a INT,b INT)",
        "INSERT INTO r VALUES (1,2),(NULL,2),(3,NULL)",
        "CREATE TABLE empty(a INT,b INT)",
        "CREATE TABLE n(r FLOAT,i INT,c VARCHAR(5),d DECIMAL(9,2))",
        "INSERT INTO n VALUES (1,1,'a',1.00)",
    ] {
        sql(&mut session, statement);
    }
    assert_eq!(
        sql(
            &mut session,
            "SELECT (1,2) IN (SELECT a,b FROM r),(1,2) NOT IN (SELECT a,b FROM r),(2,2) IN (SELECT a,b FROM r),(4,3) IN (SELECT a,b FROM r)"
        )
        .rows,
        vec![vec![Cell::Int(1), Cell::Int(0), Cell::Null, Cell::Int(0)]]
    );
    assert_eq!(
        sql(
            &mut session,
            "SELECT (NULL,1) IN (SELECT 2,3),(NULL,1) NOT IN (SELECT 2,3),(NULL,1) IN (SELECT 2,1),(1,NULL) IN (SELECT 2,NULL),(1,2) IN (SELECT NULL,NULL)"
        )
        .rows,
        vec![vec![Cell::Int(0), Cell::Int(1), Cell::Null, Cell::Int(0), Cell::Null]]
    );
    assert_eq!(
        sql(
            &mut session,
            "SELECT (NULL,NULL) IN (SELECT a,b FROM empty),(NULL,NULL) NOT IN (SELECT a,b FROM empty),(1,1,'a') IN (SELECT r,i,c FROM n)"
        )
        .rows,
        vec![vec![Cell::Int(0), Cell::Int(1), Cell::Int(1)]]
    );
    assert_eq!(
        sql(&mut session, "SELECT (d,i) IN (SELECT d,i FROM n) FROM n").rows,
        vec![vec![Cell::Int(1)]]
    );
    let statement = "SELECT (1,2) IN (SELECT a,b FROM r WHERE a>?)";
    assert_eq!(session.execute(statement, &[], true).unwrap().parameters, 1);
    for (parameter, expected) in [(Cell::Int(0), 1), (Cell::Int(1), 0)] {
        assert_eq!(
            session
                .execute(statement, &[parameter], false)
                .unwrap()
                .rows,
            vec![vec![Cell::Int(expected)]]
        );
    }
}

#[test]
fn independent_row_in_hash_probe_avoids_quadratic_comparisons() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    sql(&mut session, "CREATE TABLE a(i INT,j INT)");
    sql(&mut session, "CREATE TABLE b(i INT,j INT)");
    let a = (0..1001).map(|_| "(0,0)").collect::<Vec<_>>().join(",");
    let b = (0..1001).map(|_| "(1,1)").collect::<Vec<_>>().join(",");
    sql(&mut session, &format!("INSERT INTO a VALUES {a}"));
    sql(&mut session, &format!("INSERT INTO b VALUES {b}"));
    assert!(
        sql(
            &mut session,
            "SELECT i FROM a WHERE (i,j) IN (SELECT i,j FROM b)"
        )
        .rows
        .is_empty()
    );
    assert_eq!(
        sql(
            &mut session,
            "SELECT i FROM a WHERE (i,j) NOT IN (SELECT i,j FROM b)"
        )
        .rows
        .len(),
        1001
    );

    sql(&mut session, "INSERT INTO b VALUES (0,NULL)");
    for statement in [
        "SELECT (i,j) IN (SELECT i,j FROM b) FROM a",
        "SELECT (i,j) NOT IN (SELECT i,j FROM b) FROM a",
    ] {
        let result = sql(&mut session, statement);
        assert_eq!(result.rows.len(), 1001);
        assert!(result.rows.iter().all(|row| row == &[Cell::Null]));
    }
}

#[test]
fn union_branches_align_column_types_and_nulls() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    let reply = sql(&mut session, "SELECT 1 UNION SELECT 1");
    assert_eq!(reply.columns[0].kind, "int");
    assert_eq!(reply.rows, vec![vec![Cell::Int(1)]]);

    let statement = "SELECT 5 UNION SELECT NULL";
    let prepared = session.execute(statement, &[], true).unwrap();
    assert!(prepared.rows.is_empty());
    assert_eq!(prepared.columns[0].kind, "int");
    assert_eq!(
        sql(&mut session, statement).rows,
        vec![vec![Cell::Int(5)], vec![Cell::Null]]
    );
    let reply = sql(&mut session, "SELECT NULL UNION SELECT NULL UNION SELECT 5");
    assert_eq!(reply.columns[0].kind, "int");
    assert_eq!(reply.rows, vec![vec![Cell::Null], vec![Cell::Int(5)]]);

    // MO buildUnion preserves exact fixed-point literals. An exponent
    // selects the approximate DOUBLE path even with the same value.
    for (statement, scale, first, second) in [
        ("SELECT 1 UNION SELECT 2.5", 1, "1.0", "2.5"),
        (
            "SELECT 1 UNION SELECT 2.123456789012345678",
            18,
            "1.000000000000000000",
            "2.123456789012345678",
        ),
    ] {
        let prepared = session.execute(statement, &[], true).unwrap();
        let reply = sql(&mut session, statement);
        for column in [&prepared.columns[0], &reply.columns[0]] {
            assert_eq!(column.kind, "decimal");
            assert_eq!(column.scale, Some(scale));
        }
        assert_eq!(
            reply.rows,
            vec![
                vec![Cell::Decimal(first.into())],
                vec![Cell::Decimal(second.into())],
            ]
        );
    }
    let reply = sql(&mut session, "SELECT 1 UNION SELECT 2.5e0");
    assert_eq!(reply.columns[0].kind, "float");
    assert_eq!(
        reply.rows,
        vec![vec![Cell::Float(1.0)], vec![Cell::Float(2.5)]]
    );
    let reply = sql(&mut session, "SELECT 1 UNION SELECT '2'");
    assert_eq!(reply.columns[0].kind, "varchar");
    assert_eq!(
        reply.rows,
        vec![vec![Cell::Text("1".into())], vec![Cell::Text("2".into())]]
    );

    sql(
        &mut session,
        "CREATE TABLE decimals(a DECIMAL(20,2),b DECIMAL(38,4))",
    );
    sql(&mut session, "INSERT INTO decimals VALUES (1.20,2.3400)");
    let reply = sql(
        &mut session,
        "SELECT a FROM decimals UNION SELECT b FROM decimals",
    );
    assert_eq!(reply.columns[0].kind, "decimal");
    assert_eq!(reply.columns[0].length, Some(38));
    assert_eq!(reply.columns[0].scale, Some(4));
    assert_eq!(
        reply.rows,
        vec![
            vec![Cell::Decimal("1.2000".into())],
            vec![Cell::Decimal("2.3400".into())],
        ]
    );

    let different_width = "SELECT 1,2 UNION SELECT 1";
    assert!(session.execute(different_width, &[], true).is_err());
    assert!(session.execute(different_width, &[], false).is_err());
    let parenthesized = "SELECT 1 IN (SELECT 1 UNION (SELECT 1 UNION SELECT 1))";
    assert!(session.execute(parenthesized, &[], true).is_ok());
    assert_eq!(
        sql(&mut session, parenthesized).rows,
        vec![vec![Cell::Int(1)]]
    );
}

#[test]
fn set_mixed_numeric_types_preserve_adjacent_integers() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    sql(
        &mut session,
        "CREATE TABLE n(f FLOAT, s SMALLINT UNSIGNED, m MEDIUMINT, i INT, b BIGINT UNSIGNED)",
    );
    sql(
        &mut session,
        "INSERT INTO n VALUES (16777216,65535,8388607,16777217,16777217)",
    );

    for (query, kind, values) in [
        (
            "SELECT CAST(1 AS FLOAT) AS v UNION ALL SELECT 16777217 ORDER BY v",
            "float",
            vec![Cell::Float(1.0), Cell::Float(16_777_217.0)],
        ),
        (
            "SELECT f AS v FROM n UNION ALL SELECT s FROM n ORDER BY v",
            "float32",
            vec![Cell::Float(65_535.0), Cell::Float(16_777_216.0)],
        ),
        (
            "SELECT f AS v FROM n UNION ALL SELECT m FROM n ORDER BY v",
            "float",
            vec![Cell::Float(8_388_607.0), Cell::Float(16_777_216.0)],
        ),
        (
            "SELECT f AS v FROM n UNION ALL SELECT i FROM n ORDER BY v",
            "float",
            vec![Cell::Float(16_777_216.0), Cell::Float(16_777_217.0)],
        ),
        (
            "SELECT f AS v FROM n UNION ALL SELECT b FROM n ORDER BY v",
            "float",
            vec![Cell::Float(16_777_216.0), Cell::Float(16_777_217.0)],
        ),
        ("SELECT f FROM n INTERSECT SELECT i FROM n", "float", vec![]),
        (
            "SELECT f FROM n EXCEPT SELECT i FROM n",
            "float",
            vec![Cell::Float(16_777_216.0)],
        ),
        (
            "SELECT f AS v FROM n UNION ALL SELECT NULL ORDER BY v",
            "float32",
            vec![Cell::Null, Cell::Float(16_777_216.0)],
        ),
    ] {
        let prepared = session.execute(query, &[], true).unwrap();
        let reply = sql(&mut session, query);
        assert_eq!(prepared.columns[0].kind, kind, "{query}");
        assert_eq!(reply.columns[0].kind, kind, "{query}");
        let expected = values
            .into_iter()
            .map(|value| vec![value])
            .collect::<Vec<_>>();
        assert_eq!(reply.rows, expected, "{query}");
    }
}

#[test]
fn union_in_subqueries_preserves_membership_and_outer_scopes() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    for statement in [
        "CREATE TABLE a(id INT,k INT)",
        "INSERT INTO a VALUES (1,1),(2,1),(NULL,2)",
        "CREATE TABLE b(id INT,k INT)",
        "INSERT INTO b VALUES (1,1),(NULL,1)",
    ] {
        sql(&mut session, statement);
    }
    assert_eq!(
        sql(
            &mut session,
            "SELECT id FROM a WHERE id IN (SELECT 1 UNION SELECT 3) ORDER BY id"
        )
        .rows,
        vec![vec![Cell::Int(1)]]
    );
    assert_eq!(
        sql(
            &mut session,
            "SELECT id FROM a WHERE id NOT IN (SELECT 5 UNION SELECT 2) ORDER BY id"
        )
        .rows,
        vec![vec![Cell::Int(1)]]
    );
    assert_eq!(
        sql(
            &mut session,
            "SELECT id,id IN (SELECT b.id FROM b WHERE b.k=a.k UNION SELECT b.id FROM b WHERE b.k=a.k) FROM a WHERE id IS NOT NULL ORDER BY id"
        )
        .rows,
        vec![vec![Cell::Int(1), Cell::Int(1)], vec![Cell::Int(2), Cell::Null]]
    );
    assert_eq!(
        sql(
            &mut session,
            "SELECT NULL IN (SELECT 5 UNION SELECT 2),(1,2) IN (SELECT 1,2 UNION SELECT 3,4)"
        )
        .rows,
        vec![vec![Cell::Null, Cell::Int(1)]]
    );
    let statement =
        "SELECT d.matched FROM (SELECT (1,2) IN (SELECT 1,2 UNION SELECT 3,4) AS matched) d";
    let prepared = session.execute(statement, &[], true).unwrap();
    let reply = sql(&mut session, statement);
    assert_eq!(
        serde_json::to_value(&reply.columns).unwrap(),
        serde_json::to_value(&prepared.columns).unwrap()
    );
    assert_eq!(reply.columns[0].name, "matched");
    assert_eq!(reply.rows, vec![vec![Cell::Int(1)]]);
}

#[test]
fn parenthesized_union_in_subqueries_use_the_existing_set_execution_path() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    for statement in [
        "CREATE TABLE outer_values(id INT)",
        "INSERT INTO outer_values VALUES(1),(2),(4)",
        "CREATE TABLE inner_values(outer_id INT,value INT)",
        "INSERT INTO inner_values VALUES(1,2),(2,NULL),(4,3)",
    ] {
        sql(&mut session, statement);
    }
    for (statement, expected) in [
        (
            "SELECT id FROM outer_values WHERE id IN ((SELECT 1 UNION SELECT 1) UNION SELECT 3) ORDER BY id",
            vec![vec![Cell::Int(1)]],
        ),
        (
            "SELECT id FROM outer_values WHERE id IN ((SELECT 1 UNION ALL SELECT 2) UNION ALL SELECT 4) ORDER BY id",
            vec![vec![Cell::Int(1)], vec![Cell::Int(2)], vec![Cell::Int(4)]],
        ),
        (
            "SELECT id FROM outer_values WHERE id NOT IN ((SELECT 1 UNION SELECT 2) UNION SELECT 4) ORDER BY id",
            vec![],
        ),
        (
            "SELECT id FROM outer_values WHERE id IN ((SELECT value FROM inner_values WHERE outer_id=id UNION SELECT 1) UNION SELECT 4) ORDER BY id",
            vec![vec![Cell::Int(1)], vec![Cell::Int(4)]],
        ),
    ] {
        session
            .execute(statement, &[], true)
            .unwrap_or_else(|error| panic!("{statement}, prepare: {error:?}"));
        assert_eq!(sql(&mut session, statement).rows, expected, "{statement}");
    }
}

#[test]
fn scalar_in_and_no_table_wildcard_diagnostics_match_mo() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    for statement in [
        "CREATE TABLE t1(a INT)",
        "INSERT INTO t1 VALUES(1)",
        "CREATE TABLE t2(a INT,b INT)",
        "INSERT INTO t2 VALUES(1,7)",
    ] {
        sql(&mut session, statement);
    }
    for statement in [
        "SELECT * FROM (SELECT 1) a WHERE 1 IN (SELECT 1,1)",
        "SELECT * FROM t1 WHERE a NOT IN (SELECT a,b FROM t2)",
        "SELECT * FROM t1 WHERE a IN (SELECT * FROM t2)",
    ] {
        for prepare in [false, true] {
            let error = session.execute(statement, &[], prepare).unwrap_err();
            assert_eq!(error.code, 20301, "{statement}, prepare={prepare}");
            assert_eq!(error.state, "HY000", "{statement}, prepare={prepare}");
            assert_eq!(
                error.message, "invalid input: subquery returns more than 1 column",
                "{statement}, prepare={prepare}"
            );
        }
    }
    for statement in [
        "SELECT *",
        "SELECT * FROM (SELECT 1) b WHERE 1 IN (SELECT *)",
    ] {
        for prepare in [false, true] {
            let error = session.execute(statement, &[], prepare).unwrap_err();
            assert_eq!(error.code, 1064, "{statement}, prepare={prepare}");
            assert_eq!(error.state, "HY000", "{statement}, prepare={prepare}");
            assert_eq!(
                error.message, "SQL parser error: No tables used",
                "{statement}, prepare={prepare}"
            );
        }
    }
    let error = session
        .execute("CREATE VIEW no_table_wildcard AS SELECT *", &[], false)
        .unwrap_err();
    assert_eq!(error.code, 1064);
    assert_eq!(error.state, "HY000");
    assert_eq!(error.message, "SQL parser error: No tables used");
}

#[test]
fn parenthesized_in_subqueries_preserve_membership_and_outer_scopes() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    for statement in [
        "CREATE TABLE outer_values(id INT)",
        "INSERT INTO outer_values VALUES(1),(2),(3),(4)",
        "CREATE TABLE inner_values(outer_id INT,value INT)",
        "INSERT INTO inner_values VALUES(1,12),(1,13),(2,11),(3,NULL)",
    ] {
        sql(&mut session, statement);
    }

    let correlated = "SELECT id,12 IN ((SELECT value FROM inner_values WHERE outer_id=id)),12 NOT IN (((SELECT value FROM inner_values WHERE outer_id=id))) FROM outer_values ORDER BY id";
    assert!(session.execute(correlated, &[], true).is_ok());
    assert_eq!(
        sql(&mut session, correlated).rows,
        vec![
            vec![Cell::Int(1), Cell::Int(1), Cell::Int(0)],
            vec![Cell::Int(2), Cell::Int(0), Cell::Int(1)],
            vec![Cell::Int(3), Cell::Null, Cell::Null],
            vec![Cell::Int(4), Cell::Int(0), Cell::Int(1)],
        ]
    );
    assert_eq!(
        sql(
            &mut session,
            "SELECT 12 IN ((SELECT value FROM inner_values)),12 NOT IN (((SELECT value FROM inner_values WHERE outer_id=2)))",
        )
        .rows,
        vec![vec![Cell::Int(1), Cell::Int(1)]]
    );

    let prepared = "SELECT ? IN ((SELECT value FROM inner_values WHERE outer_id=?))";
    assert_eq!(session.execute(prepared, &[], true).unwrap().parameters, 2);
    for (parameters, expected) in [
        (vec![Cell::Int(12), Cell::Int(1)], Cell::Int(1)),
        (vec![Cell::Int(12), Cell::Int(2)], Cell::Int(0)),
        (vec![Cell::Int(12), Cell::Int(3)], Cell::Null),
    ] {
        assert_eq!(
            session.execute(prepared, &parameters, false).unwrap().rows,
            vec![vec![expected]]
        );
    }

    assert_eq!(
        sql(&mut session, "SELECT 1 IN ((1)),1 IN ((SELECT 1),2)").rows,
        vec![vec![Cell::Int(1), Cell::Int(1)]]
    );
}

#[test]
fn quantified_in_rejects_left_operands_containing_subqueries() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    sql(&mut session, "CREATE TABLE t1(a INT)");
    sql(&mut session, "CREATE TABLE t2(a INT)");

    for statement in [
        "SELECT ((SELECT 1 IN (SELECT 1 FROM t1 AS x1)) IN (SELECT 1 FROM t2 WHERE a IN (SELECT 4 FROM t1 AS x2))) AS result FROM t1 AS x3",
        "SELECT ((36,(SELECT 1 IN (SELECT 1 FROM t1 AS x1))) IN (SELECT 36,1 FROM t2 WHERE a IN (SELECT 4 FROM t1 AS x2))) AS result FROM t1 AS x3",
        "SELECT (EXISTS(SELECT 1)) IN (SELECT 1)",
    ] {
        for prepare in [false, true] {
            let error = session.execute(statement, &[], prepare).unwrap_err();
            assert_eq!(
                error.message,
                "not supported: a quantified subquery's left operand can't contain subquery",
                "{statement}, prepare={prepare}"
            );
        }
    }
}

#[test]
fn in_subqueries_align_epoch_temporal_and_numeric_values() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    for statement in [
        "CREATE TABLE numbers(value INT)",
        "INSERT INTO numbers VALUES(1),(2),(3),(1000001),(1000002)",
        "CREATE TABLE dt_values(value DATETIME(6))",
        "INSERT INTO dt_values VALUES('1970-01-01 00:00:00.000001'),('1970-01-01 00:00:00.000002'),(NULL)",
        "CREATE TABLE ts_values(value TIMESTAMP(6))",
        "INSERT INTO ts_values VALUES('1970-01-01 00:00:01.000001'),('1970-01-01 00:00:01.000002'),(NULL)",
    ] {
        sql(&mut session, statement);
    }

    assert_eq!(
        sql(
            &mut session,
            "SELECT value,value IN (SELECT value FROM dt_values),value NOT IN (SELECT value FROM dt_values),(value,value) IN (SELECT value,value FROM dt_values) FROM numbers WHERE value<=3 ORDER BY value",
        )
        .rows,
        vec![
            vec![Cell::Int(1), Cell::Int(1), Cell::Int(0), Cell::Int(1)],
            vec![Cell::Int(2), Cell::Int(1), Cell::Int(0), Cell::Int(1)],
            vec![Cell::Int(3), Cell::Null, Cell::Null, Cell::Null],
        ]
    );
    assert_eq!(
        sql(
            &mut session,
            "SELECT value,value IN (SELECT value FROM ts_values),(value,value) IN (SELECT value,value FROM ts_values) FROM numbers WHERE value>=1000001 ORDER BY value",
        )
        .rows,
        vec![
            vec![Cell::Int(1000001), Cell::Int(1), Cell::Int(1)],
            vec![Cell::Int(1000002), Cell::Int(1), Cell::Int(1)],
        ]
    );
    assert_eq!(
        sql(
            &mut session,
            "SELECT 3 IN (SELECT value FROM ts_values),3 NOT IN (SELECT value FROM ts_values),CAST(1 AS DECIMAL(1,0)) IN (SELECT value FROM dt_values),CAST(1000001 AS DECIMAL(7,0)) IN (SELECT value FROM ts_values)",
        )
        .rows,
        vec![vec![Cell::Null, Cell::Null, Cell::Int(1), Cell::Int(1)]]
    );
    assert_eq!(
        sql(
            &mut session,
            "SELECT value IN (SELECT value FROM numbers) FROM dt_values WHERE value IS NOT NULL ORDER BY value",
        )
        .rows,
        vec![vec![Cell::Int(1)], vec![Cell::Int(1)]]
    );
}

#[test]
fn correlated_in_uses_outer_scopes_and_per_row_membership() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    for statement in [
        "CREATE TABLE a(id INT,k INT,o INT)",
        "INSERT INTO a VALUES (1,1,1),(2,1,1),(3,2,2),(NULL,2,2)",
        "CREATE TABLE b(id INT,k INT)",
        "INSERT INTO b VALUES (1,1),(NULL,1)",
    ] {
        sql(&mut session, statement);
    }
    assert_eq!(
        sql(
            &mut session,
            "SELECT id,k,id IN (SELECT id FROM b WHERE b.k=a.k),id NOT IN (SELECT id FROM b WHERE b.k=a.k),(id,k) IN (SELECT id,k FROM b WHERE b.k=a.k),(id,k) NOT IN (SELECT id,k FROM b WHERE b.k=a.k) FROM a ORDER BY k,id"
        )
        .rows,
        vec![
            vec![Cell::Int(1), Cell::Int(1), Cell::Int(1), Cell::Int(0), Cell::Int(1), Cell::Int(0)],
            vec![Cell::Int(2), Cell::Int(1), Cell::Null, Cell::Null, Cell::Null, Cell::Null],
            vec![Cell::Null, Cell::Int(2), Cell::Int(0), Cell::Int(1), Cell::Int(0), Cell::Int(1)],
            vec![Cell::Int(3), Cell::Int(2), Cell::Int(0), Cell::Int(1), Cell::Int(0), Cell::Int(1)],
        ]
    );
    assert_eq!(
        sql(
            &mut session,
            "SELECT id FROM a WHERE EXISTS(SELECT 1 FROM b WHERE b.id=o) ORDER BY id"
        )
        .rows,
        vec![vec![Cell::Int(1)], vec![Cell::Int(2)]]
    );
    assert_eq!(
        sql(
            &mut session,
            "SELECT id FROM a WHERE id IN (SELECT MAX(id) FROM b WHERE b.k=a.k GROUP BY b.k HAVING MAX(id)>0)"
        )
        .rows,
        vec![vec![Cell::Int(1)]]
    );
    let correlated_having =
        "SELECT id FROM a WHERE id IN (SELECT COUNT(*) FROM b GROUP BY b.k HAVING b.k=a.k)";
    assert!(session.execute(correlated_having, &[], false).is_err());
    assert!(session.execute(correlated_having, &[], true).is_err());
    assert_eq!(
        sql(
            &mut session,
            "SELECT c1.id FROM a c1 WHERE c1.id IN (SELECT c2.id FROM b c2 WHERE c2.id IN (SELECT c3.id FROM b c3 WHERE c3.id=c2.id AND c2.id=c1.id)) ORDER BY c1.id"
        )
        .rows,
        vec![vec![Cell::Int(1)]]
    );
    assert_eq!(
        sql(
            &mut session,
            "SELECT a.id FROM a WHERE EXISTS(SELECT 1 FROM b x JOIN b y ON x.k=y.k WHERE x.id=a.id AND y.id=a.id) ORDER BY a.id"
        )
        .rows,
        vec![vec![Cell::Int(1)]]
    );
    assert_eq!(
        sql(
            &mut session,
            "SELECT a.id FROM a JOIN b x ON x.id=a.id WHERE EXISTS(SELECT 1 FROM b y WHERE y.k=a.k AND y.id=x.id) ORDER BY a.id"
        )
        .rows,
        vec![vec![Cell::Int(1)]]
    );
    assert_eq!(
        sql(
            &mut session,
            "SELECT a.id FROM a WHERE EXISTS(SELECT 1 FROM (SELECT id FROM b) d WHERE d.id=a.id) ORDER BY a.id"
        )
        .rows,
        vec![vec![Cell::Int(1)]]
    );
    let non_lateral = "SELECT id FROM a WHERE EXISTS(SELECT 1 FROM (SELECT a.k) d)";
    assert!(session.execute(non_lateral, &[], false).is_err());
    assert!(session.execute(non_lateral, &[], true).is_err());
    let statement = "SELECT id FROM a WHERE id IN (SELECT id FROM b WHERE b.k=a.k AND id>?)";
    assert_eq!(session.execute(statement, &[], true).unwrap().parameters, 1);
    assert_eq!(
        session
            .execute(statement, &[Cell::Int(0)], false)
            .unwrap()
            .rows,
        vec![vec![Cell::Int(1)]]
    );
}

#[test]
fn correlated_exists_projection_finishes_outer_write_scan() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    for statement in [
        "CREATE TABLE roles(id VARCHAR(36),lifecycle_version BIGINT,provisioning_version BIGINT,name VARCHAR(64),is_system INT,lifecycle_state VARCHAR(16),provisioning_state VARCHAR(16))",
        "CREATE TABLE user_roles(user_id VARCHAR(64),role_id VARCHAR(36))",
        "CREATE TABLE iam_principal_default_roles(workspace_id VARCHAR(36),principal_type VARCHAR(16),principal_id VARCHAR(64),default_role_id VARCHAR(36),state VARCHAR(16),default_role_version BIGINT)",
        "CREATE TABLE iam_policy_workspace_versions(workspace_id VARCHAR(36),policy_generation BIGINT)",
    ] {
        sql(&mut session, statement);
    }
    sql(&mut session, "BEGIN");
    for statement in [
        "INSERT INTO roles VALUES('role-1',3,4,'superadmin',1,'active','ready')",
        "INSERT INTO user_roles VALUES('uc-integration-user','role-1')",
        "INSERT INTO iam_principal_default_roles VALUES('workspace-1','user','uc-integration-user','role-1','active',1)",
        "INSERT INTO iam_policy_workspace_versions VALUES('workspace-1',1)",
    ] {
        sql(&mut session, statement);
    }
    let query = "SELECT r.id, r.lifecycle_version, r.provisioning_version, EXISTS (SELECT 1 FROM user_roles AS b WHERE b.user_id = 'uc-integration-user' AND b.role_id = r.id) AS owner_binding, EXISTS (SELECT 1 FROM iam_principal_default_roles AS d WHERE d.workspace_id = 'workspace-1' AND d.principal_type = 'user' AND d.principal_id = 'uc-integration-user' AND d.default_role_id = CAST(r.id AS CHAR) AND d.state = 'active' AND d.default_role_version > 0) AS default_role, EXISTS (SELECT 1 FROM iam_policy_workspace_versions AS p WHERE p.workspace_id = 'workspace-1' AND p.policy_generation > 0) AS policy_version FROM roles AS r WHERE r.name = 'superadmin' AND r.is_system = 1 AND r.lifecycle_state = 'active' AND r.provisioning_state = 'ready' LIMIT 2";
    assert_eq!(
        sql(&mut session, query).rows,
        vec![vec![
            Cell::Text("role-1".into()),
            Cell::Int(3),
            Cell::Int(4),
            Cell::Int(1),
            Cell::Int(1),
            Cell::Int(1),
        ]]
    );
    sql(&mut session, "ROLLBACK");
    assert!(sql(&mut session, query).rows.is_empty());
}

#[test]
fn correlated_scalar_subqueries_project_the_current_outer_row() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    for statement in [
        "CREATE TABLE a(id INT,k INT)",
        "INSERT INTO a VALUES (1,1),(2,1),(3,2)",
        "CREATE TABLE b(id INT,k INT)",
        "INSERT INTO b VALUES (1,1),(NULL,1)",
    ] {
        sql(&mut session, statement);
    }
    assert_eq!(
        sql(
            &mut session,
            "SELECT id,(SELECT MAX(id) FROM b WHERE b.k=a.k),(SELECT a.k FROM b WHERE b.id=a.id) FROM a ORDER BY id"
        )
        .rows,
        vec![
            vec![Cell::Int(1), Cell::Int(1), Cell::Int(1)],
            vec![Cell::Int(2), Cell::Int(1), Cell::Null],
            vec![Cell::Int(3), Cell::Null, Cell::Null],
        ]
    );
}

#[test]
fn grouped_correlated_subqueries_preserve_empty_and_null_semantics() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    for statement in [
        "CREATE TABLE outer_rows(id INT,k INT,k2 INT)",
        "INSERT INTO outer_rows VALUES(1,1,10),(2,2,20),(3,3,30),(4,NULL,40)",
        "CREATE TABLE inner_rows(k INT,k2 INT,v INT,allowed INT)",
        "INSERT INTO inner_rows VALUES(1,10,10,1),(1,10,20,1),(1,10,100,0),(2,20,5,0),(NULL,40,7,1),(3,99,8,1)",
        "CREATE TABLE grouped_part(p_partkey INT PRIMARY KEY)",
        "INSERT INTO grouped_part VALUES(1),(2)",
        "CREATE TABLE grouped_line(l_partkey INT,l_quantity INT)",
        "INSERT INTO grouped_line VALUES(1,1),(1,1),(1,100),(2,2),(2,2),(2,100)",
        "CREATE TABLE inequality_rows(k INT,v INT,v2 INT,allowed INT)",
        "INSERT INTO inequality_rows VALUES(1,10,1,1),(1,10,2,0),(1,20,2,1),(1,NULL,2,1),(2,20,2,1),(2,NULL,2,1),(3,10,3,1),(5,10,20,1),(5,20,10,1)",
        "CREATE TABLE inequality_outer(id INT,k INT,k2 INT)",
        "INSERT INTO inequality_outer VALUES(5,5,10)",
    ] {
        sql(&mut session, statement);
    }
    assert_eq!(
        sql(
            &mut session,
            "SELECT id,\
             EXISTS(SELECT 1 FROM inner_rows WHERE inner_rows.k=outer_rows.k AND allowed=1),\
             (SELECT 0.5*SUM(v) FROM inner_rows WHERE inner_rows.k=outer_rows.k AND inner_rows.k2=outer_rows.k2 AND allowed=1),\
             (SELECT COUNT(v) FROM inner_rows WHERE inner_rows.k=outer_rows.k AND inner_rows.k2=outer_rows.k2 AND allowed=1),\
             (SELECT AVG(v) FROM inner_rows WHERE inner_rows.k=outer_rows.k AND inner_rows.k2=outer_rows.k2 AND allowed=1) \
             FROM outer_rows ORDER BY id",
        )
        .rows,
        vec![
            vec![
                Cell::Int(1),
                Cell::Int(1),
                Cell::Decimal("15.0".into()),
                Cell::Int(2),
                Cell::Float(15.0),
            ],
            vec![
                Cell::Int(2),
                Cell::Int(0),
                Cell::Null,
                Cell::Int(0),
                Cell::Null,
            ],
            vec![
                Cell::Int(3),
                Cell::Int(1),
                Cell::Null,
                Cell::Int(0),
                Cell::Null,
            ],
            vec![
                Cell::Int(4),
                Cell::Int(0),
                Cell::Null,
                Cell::Int(0),
                Cell::Null,
            ],
        ]
    );
    assert_eq!(
        sql(
            &mut session,
            "SELECT SUM(l_quantity) FROM grouped_line,grouped_part \
             WHERE p_partkey=l_partkey AND l_quantity < (\
             SELECT 0.2*AVG(l_quantity) FROM grouped_line WHERE l_partkey=p_partkey)",
        )
        .rows,
        vec![vec![Cell::Int(6)]]
    );
    assert_eq!(
        sql(
            &mut session,
            "SELECT id,\
             EXISTS(SELECT 1 FROM inequality_rows i WHERE i.k=outer_rows.k AND i.v<>outer_rows.k2),\
             NOT EXISTS(SELECT 1 FROM inequality_rows i WHERE i.k=outer_rows.k AND i.v<>outer_rows.k2 AND allowed=1) \
             FROM outer_rows ORDER BY id",
        )
        .rows,
        vec![
            vec![Cell::Int(1), Cell::Int(1), Cell::Int(0)],
            vec![Cell::Int(2), Cell::Int(0), Cell::Int(1)],
            vec![Cell::Int(3), Cell::Int(1), Cell::Int(0)],
            vec![Cell::Int(4), Cell::Int(0), Cell::Int(1)],
        ]
    );
    assert_eq!(
        sql(
            &mut session,
            "SELECT EXISTS(SELECT 1 FROM inequality_rows i \
             WHERE i.k=inequality_outer.k AND i.v<>inequality_outer.k2 \
             AND i.v2<>inequality_outer.k2) FROM inequality_outer",
        )
        .rows,
        vec![vec![Cell::Int(0)]]
    );
    assert_eq!(
        sql(
            &mut session,
            "SELECT id,EXISTS(SELECT 1 FROM inner_rows i \
             WHERE i.k=outer_rows.k AND i.k2<>outer_rows.k2) FROM outer_rows ORDER BY id",
        )
        .rows,
        vec![
            vec![Cell::Int(1), Cell::Int(0)],
            vec![Cell::Int(2), Cell::Int(0)],
            vec![Cell::Int(3), Cell::Int(1)],
            vec![Cell::Int(4), Cell::Int(0)],
        ]
    );
}

#[test]
fn correlated_scalar_aggregates_cover_mixed_keys_and_empty_groups() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    for statement in [
        "CREATE TABLE scalar_outer(id INT,k BIGINT,k2 DECIMAL(10,2))",
        "INSERT INTO scalar_outer VALUES(1,1,10),(2,2,20),(3,3,30),(4,NULL,40),(5,1,10)",
        "CREATE TABLE scalar_inner(k INT,k2 INT,v INT)",
        "INSERT INTO scalar_inner VALUES(1,10,10),(1,10,20),(2,20,NULL),(NULL,40,7)",
    ] {
        sql(&mut session, statement);
    }
    let rows = sql(
        &mut session,
        "SELECT o.id,\
         (SELECT MIN(v) FROM scalar_inner i WHERE i.k=o.k AND i.k2=o.k2),\
         (SELECT MAX(v) FROM scalar_inner i WHERE i.k=o.k AND i.k2=o.k2),\
         (SELECT AVG(v) FROM scalar_inner i WHERE i.k=o.k AND i.k2=o.k2),\
         (SELECT SUM(v) FROM scalar_inner i WHERE i.k=o.k AND i.k2=o.k2),\
         (SELECT COUNT(*) FROM scalar_inner i WHERE i.k=o.k AND i.k2=o.k2),\
         (SELECT COUNT(v) FROM scalar_inner i WHERE i.k=o.k AND i.k2=o.k2) \
         FROM scalar_outer o ORDER BY o.id",
    )
    .rows;
    assert_eq!(
        rows,
        vec![
            vec![
                Cell::Int(1),
                Cell::Int(10),
                Cell::Int(20),
                Cell::Float(15.0),
                Cell::Int(30),
                Cell::Int(2),
                Cell::Int(2)
            ],
            vec![
                Cell::Int(2),
                Cell::Null,
                Cell::Null,
                Cell::Null,
                Cell::Null,
                Cell::Int(1),
                Cell::Int(0)
            ],
            vec![
                Cell::Int(3),
                Cell::Null,
                Cell::Null,
                Cell::Null,
                Cell::Null,
                Cell::Int(0),
                Cell::Int(0)
            ],
            vec![
                Cell::Int(4),
                Cell::Null,
                Cell::Null,
                Cell::Null,
                Cell::Null,
                Cell::Int(0),
                Cell::Int(0)
            ],
            vec![
                Cell::Int(5),
                Cell::Int(10),
                Cell::Int(20),
                Cell::Float(15.0),
                Cell::Int(30),
                Cell::Int(2),
                Cell::Int(2)
            ],
        ]
    );
    assert_eq!(
        sql(
            &mut session,
            "SELECT o.id FROM scalar_outer o WHERE 20 > 0.2 * \
             (SELECT AVG(i.v) FROM scalar_inner i WHERE i.k=o.k) ORDER BY o.id",
        )
        .rows,
        vec![vec![Cell::Int(1)], vec![Cell::Int(5)]]
    );
    assert_eq!(
        sql(
            &mut session,
            "SELECT o.id FROM scalar_outer o WHERE o.k IN \
             (SELECT i.k FROM scalar_inner i WHERE i.k=o.k AND i.v > \
             (SELECT 0.5*SUM(j.v) FROM scalar_inner j WHERE j.k=i.k)) ORDER BY o.id",
        )
        .rows,
        vec![vec![Cell::Int(1)], vec![Cell::Int(5)]]
    );
    sql(&mut session, "DELETE FROM scalar_inner");
    assert_eq!(
        sql(&mut session, "SELECT (SELECT COUNT(*) FROM scalar_inner i WHERE i.k=o.k), (SELECT COUNT(v) FROM scalar_inner i WHERE i.k=o.k), (SELECT SUM(v) FROM scalar_inner i WHERE i.k=o.k) FROM scalar_outer o WHERE o.id=1").rows,
        vec![vec![Cell::Int(0), Cell::Int(0), Cell::Null]]
    );
}

#[test]
fn correlated_scalar_aggregate_in_grouped_having() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    for statement in [
        "CREATE TABLE having_outer(k BIGINT)",
        "INSERT INTO having_outer VALUES(1),(1),(2)",
        "CREATE TABLE having_inner(k INT,v INT)",
        "INSERT INTO having_inner VALUES(1,10),(1,20),(2,NULL)",
    ] {
        sql(&mut session, statement);
    }
    assert_eq!(
        sql(
            &mut session,
            "SELECT o.k,COUNT(*) FROM having_outer o GROUP BY o.k \
             HAVING o.k < (SELECT MAX(i.v) FROM having_inner i WHERE i.k=o.k) ORDER BY o.k",
        )
        .rows,
        vec![vec![Cell::Int(1), Cell::Int(2)]]
    );
}

#[test]
fn correlated_multi_source_aggregate_rechecks_each_source_permission() {
    let fixture = Fixture::new();
    let engine = fixture.engine.as_ref().unwrap();
    let mut admin = engine.session();
    for statement in [
        "CREATE TABLE aggregate_outer(k INT)",
        "CREATE TABLE aggregate_left(k INT,v INT)",
        "CREATE TABLE aggregate_right(k INT)",
        "INSERT INTO aggregate_outer VALUES(1),(2)",
        "INSERT INTO aggregate_left VALUES(1,10),(2,20)",
        "INSERT INTO aggregate_right VALUES(1),(2)",
        "CREATE ROLE aggregate_reader",
        "CREATE USER aggregate_user IDENTIFIED BY 'synthetic' DEFAULT ROLE aggregate_reader",
        "GRANT SELECT ON TABLE aggregate_outer TO aggregate_reader",
        "GRANT SELECT ON TABLE aggregate_left TO aggregate_reader",
    ] {
        sql(&mut admin, statement);
    }
    let identity = engine
        .internal_account_user("sys", "aggregate_user", None)
        .unwrap()
        .unwrap()
        .session;
    let mut user = engine.session_for_user(identity).unwrap();
    let query = "SELECT o.k,(SELECT MIN(a.v) FROM aggregate_left a JOIN aggregate_right b ON a.k=b.k WHERE a.k=o.k) FROM aggregate_outer o ORDER BY o.k";
    assert!(user.execute(query, &[], false).is_err());
    sql(
        &mut admin,
        "GRANT SELECT ON TABLE aggregate_right TO aggregate_reader",
    );
    assert_eq!(
        sql(&mut user, query).rows,
        vec![
            vec![Cell::Int(1), Cell::Int(10)],
            vec![Cell::Int(2), Cell::Int(20)]
        ]
    );
    sql(
        &mut admin,
        "REVOKE SELECT ON TABLE aggregate_left FROM aggregate_reader",
    );
    assert!(user.execute(query, &[], false).is_err());
}

#[test]
fn correlated_min_over_four_inner_sources_preserves_outer_rows() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    for statement in [
        "CREATE TABLE scalar_items(id INT,k INT)",
        "INSERT INTO scalar_items SELECT result,1 FROM generate_series(1,200,1) g",
        "CREATE TABLE scalar_offers(k INT,vendor_id INT,price INT)",
        "INSERT INTO scalar_offers VALUES(1,1,20),(1,2,10),(1,3,5)",
        "CREATE TABLE scalar_vendors(id INT,country_id INT)",
        "INSERT INTO scalar_vendors VALUES(1,1),(2,1),(3,2)",
        "CREATE TABLE scalar_countries(id INT,area_id INT)",
        "INSERT INTO scalar_countries VALUES(1,1),(2,2)",
        "CREATE TABLE scalar_areas(id INT,enabled INT)",
        "INSERT INTO scalar_areas VALUES(1,1),(2,0)",
    ] {
        sql(&mut session, statement);
    }
    for limit in [10, 200] {
        for from in [
            "scalar_offers f JOIN scalar_vendors v ON f.vendor_id=v.id JOIN scalar_countries c ON v.country_id=c.id JOIN scalar_areas a ON c.area_id=a.id",
            "scalar_offers f,scalar_vendors v,scalar_countries c,scalar_areas a",
        ] {
            let query = format!(
                "SELECT i.id,(SELECT MIN(f.price) FROM {from} \
                 WHERE f.vendor_id=v.id AND v.country_id=c.id AND c.area_id=a.id \
                 AND a.enabled=1 AND f.k=i.k) FROM scalar_items i \
                 WHERE i.id<={limit} ORDER BY i.id"
            );
            let expected = (1..=limit)
                .map(|id| vec![Cell::Int(id), Cell::Int(10)])
                .collect::<Vec<_>>();
            assert_eq!(sql(&mut session, &query).rows, expected);
        }
    }
}

#[test]
fn multi_grouped_join_on_cannot_see_later_comma_alias() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    for statement in [
        "CREATE TABLE scope_outer(k INT)",
        "INSERT INTO scope_outer VALUES(1)",
        "CREATE TABLE scope_a(k INT,v INT)",
        "INSERT INTO scope_a VALUES(1,7),(2,3)",
        "CREATE TABLE scope_b(k INT)",
        "INSERT INTO scope_b VALUES(1)",
        "CREATE TABLE scope_c(k INT)",
        "INSERT INTO scope_c VALUES(1),(2)",
    ] {
        sql(&mut session, statement);
    }
    let prefix = "FROM scope_outer o JOIN scope_outer p ON o.k=p.k";
    let inner = "FROM scope_a a JOIN scope_b b ON a.k=p.k, scope_c p WHERE a.k=o.k AND a.k=p.k";
    let actual = sql(
        &mut session,
        &format!("SELECT (SELECT MIN(a.v) {inner}) {prefix}"),
    )
    .rows;
    let fallback = sql(
        &mut session,
        &format!("SELECT (SELECT MIN(a.v+0) {inner}) {prefix}"),
    )
    .rows;
    assert_eq!(actual, fallback);
    assert_eq!(actual, vec![vec![Cell::Int(7)]]);
}

#[test]
fn multi_grouped_unvisited_numeric_errors_and_sum_order() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    for statement in [
        "CREATE TABLE numeric_outer(k INT)",
        "INSERT INTO numeric_outer VALUES(1)",
        "CREATE TABLE numeric_a(k INT,j INT,d DECIMAL(38,0),u BIGINT UNSIGNED,v BIGINT)",
        "INSERT INTO numeric_a VALUES(1,1,10,2,10),(2,2,99999999999999999999999999999999999999,18446744073709551615,9223372036854775807),(2,2,1,1,1),(2,2,0,1,-1)",
        "CREATE TABLE numeric_b(j INT)",
        "INSERT INTO numeric_b VALUES(1),(2)",
    ] {
        sql(&mut session, statement);
    }
    let from = "FROM numeric_a a JOIN numeric_b b ON a.j=b.j WHERE a.k=o.k";
    assert_eq!(
        sql(
            &mut session,
            &format!("SELECT (SELECT SUM(a.d) {from}) FROM numeric_outer o")
        )
        .rows,
        vec![vec![Cell::Decimal("10".into())]]
    );
    assert_eq!(
        sql(
            &mut session,
            &format!("SELECT (SELECT MAX(a.u)*MAX(a.u) {from}) FROM numeric_outer o")
        )
        .rows,
        vec![vec![Cell::UInt(4)]]
    );
    sql(&mut session, "DELETE FROM numeric_outer");
    sql(&mut session, "INSERT INTO numeric_outer VALUES(2)");
    let error = session
        .execute(
            &format!("SELECT (SELECT SUM(a.v) {from}) FROM numeric_outer o"),
            &[],
            false,
        )
        .unwrap_err();
    assert_eq!(error.code, 1264);
}

#[test]
fn multi_grouped_cross_product_falls_back_before_join_limit() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    for statement in [
        "CREATE TABLE cross_outer(k INT)",
        "INSERT INTO cross_outer VALUES(1)",
        "CREATE TABLE cross_a(k INT)",
        "INSERT INTO cross_a SELECT result FROM generate_series(1,1001,1) g",
        "CREATE TABLE cross_b(v INT)",
        "INSERT INTO cross_b SELECT result FROM generate_series(1,1001,1) g",
    ] {
        sql(&mut session, statement);
    }
    assert_eq!(sql(&mut session, "SELECT (SELECT COUNT(*) FROM cross_a a CROSS JOIN cross_b b WHERE a.k=o.k) FROM cross_outer o").rows, vec![vec![Cell::Int(1001)]]);
}

#[test]
fn multi_grouped_connected_join_candidate_limit_falls_back() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    for statement in [
        "CREATE TABLE limit_outer(k INT)",
        "INSERT INTO limit_outer VALUES(1)",
        "CREATE TABLE limit_a(k INT)",
        "INSERT INTO limit_a VALUES(1)",
        "INSERT INTO limit_a SELECT 2 FROM generate_series(1,1001,1) g",
        "CREATE TABLE limit_b(k BIGINT UNSIGNED)",
        "INSERT INTO limit_b VALUES(1)",
        "INSERT INTO limit_b SELECT 2 FROM generate_series(1,1001,1) g",
    ] {
        sql(&mut session, statement);
    }
    assert_eq!(
        sql(&mut session, "SELECT (SELECT COUNT(*) FROM limit_a a JOIN limit_b b ON a.k=b.k WHERE a.k=o.k) FROM limit_outer o").rows,
        vec![vec![Cell::Int(1)]]
    );
}

#[test]
fn multi_grouped_comparison_keys_match_row_path_for_wide_and_mixed_numbers() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    for statement in [
        "CREATE TABLE key_decimal(k DECIMAL(65,0),v INT,j INT)",
        "INSERT INTO key_decimal VALUES(9999999999999999999999999999999999999999,9,1),(1,7,1)",
        "CREATE TABLE key_outer(d DECIMAL(65,0),u BIGINT UNSIGNED)",
        "INSERT INTO key_outer VALUES(9999999999999999999999999999999999999999,1),(1,1),(2,2),(3,18446744073709551615),(4,9223372036854775807)",
        "CREATE TABLE key_gate(j INT)",
        "INSERT INTO key_gate VALUES(1)",
        "CREATE TABLE key_signed(k BIGINT,v INT,j INT)",
        "INSERT INTO key_signed VALUES(-1,3,1),(1,8,1),(9223372036854775807,10,1)",
    ] {
        sql(&mut session, statement);
    }
    for (table, key) in [
        ("key_decimal", "d"),
        ("key_decimal", "u"),
        ("key_signed", "u"),
    ] {
        let from = format!("FROM {table} a JOIN key_gate b ON a.j=b.j WHERE a.k=o.{key}");
        let actual = sql(
            &mut session,
            &format!("SELECT (SELECT MIN(a.v) {from}) FROM key_outer o ORDER BY o.d"),
        )
        .rows;
        let fallback = sql(
            &mut session,
            &format!("SELECT (SELECT MIN(a.v+0) {from}) FROM key_outer o ORDER BY o.d"),
        )
        .rows;
        assert_eq!(actual, fallback, "{table}");
    }
}

#[test]
fn grouped_correlated_candidate_reuse_preserves_join_semantics() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    for statement in [
        "CREATE TABLE reuse_part(p_partkey INT PRIMARY KEY,p_brand INT)",
        "INSERT INTO reuse_part VALUES(1,1),(2,1),(3,2)",
        "CREATE TABLE reuse_line(l_partkey INT NOT NULL,l_quantity INT,l_price DECIMAL(10,2),l_note VARCHAR(16))",
        "INSERT INTO reuse_line VALUES(1,10,1.00,'a'),(1,20,2.00,'b'),(1,30,3.00,'c'),(2,1,5.50,'d'),(2,1,6.50,'e'),(2,100,100.00,'f'),(3,1,50.00,'g')",
    ] {
        sql(&mut session, statement);
    }
    assert_eq!(
        sql(
            &mut session,
            "SELECT SUM(l_price) FROM reuse_line,reuse_part \
             WHERE p_partkey=l_partkey AND p_brand=1 AND l_quantity < (\
             SELECT 0.2*AVG(l_quantity) FROM reuse_line WHERE l_partkey=p_partkey)",
        )
        .rows,
        vec![vec![Cell::Decimal("12.00".into())]]
    );
    for statement in [
        "CREATE TABLE reuse_budget_part(k INT PRIMARY KEY)",
        "INSERT INTO reuse_budget_part VALUES(1)",
        "CREATE TABLE reuse_budget_line(k INT NOT NULL,qty INT,payload VARCHAR(512))",
        "INSERT INTO reuse_budget_line SELECT 1,result,LPAD('x',512,'x') FROM generate_series(1,12000,1) g",
    ] {
        sql(&mut session, statement);
    }
    assert_eq!(
        sql(
            &mut session,
            "SELECT COUNT(*) FROM reuse_budget_line,reuse_budget_part \
             WHERE reuse_budget_part.k=reuse_budget_line.k AND qty <= (\
             SELECT MAX(qty) FROM reuse_budget_line WHERE reuse_budget_line.k=reuse_budget_part.k)",
        )
        .rows,
        vec![vec![Cell::Int(12000)]]
    );
}

#[test]
fn grouped_correlated_join_keys_respect_leaf_scope_and_nulls() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    for statement in [
        "CREATE TABLE filtered_outer(id INT,k INT,k2 INT,allowed INT)",
        "INSERT INTO filtered_outer VALUES(1,1,10,1),(2,2,20,1),(3,3,30,0),(4,NULL,40,1),(5,1,10,1)",
        "CREATE TABLE other_outer(id INT,k2 INT,allowed INT)",
        "INSERT INTO other_outer VALUES(1,10,1),(2,20,1),(4,40,1),(5,10,1)",
        "CREATE TABLE join_gate(id INT PRIMARY KEY)",
        "INSERT INTO join_gate VALUES(1),(2),(3),(4),(5)",
        "CREATE TABLE filtered_inner(k INT,k2 INT,v INT,allowed INT)",
        "INSERT INTO filtered_inner VALUES(1,10,10,1),(1,10,20,1),(1,10,100,0),(2,20,5,0),(NULL,40,7,1),(3,99,8,1)",
    ] {
        sql(&mut session, statement);
    }
    let expected = vec![
        vec![Cell::Int(1), Cell::Decimal("15.0".into())],
        vec![Cell::Int(2), Cell::Null],
        vec![Cell::Int(4), Cell::Null],
        vec![Cell::Int(5), Cell::Decimal("15.0".into())],
    ];
    assert_eq!(
        sql(
            &mut session,
            "SELECT o.id,(SELECT 0.5*SUM(v) FROM filtered_inner i \
             WHERE i.k=o.k AND i.k2=o.k2 AND i.allowed=1) \
             FROM filtered_outer o JOIN join_gate g ON g.id=o.id \
             WHERE o.allowed=1 ORDER BY o.id",
        )
        .rows,
        expected,
    );
    assert_eq!(
        sql(
            &mut session,
            "SELECT o.id,(SELECT 0.5*SUM(v) FROM filtered_inner i \
             WHERE i.k=o.k AND i.k2=r.k2 AND i.allowed=1) \
             FROM filtered_outer o JOIN other_outer r ON r.id=o.id \
             WHERE o.allowed=1 AND r.allowed=1 ORDER BY o.id",
        )
        .rows,
        expected,
    );
}

#[test]
fn grouped_correlated_join_key_filter_shares_materialization_budget() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    for statement in [
        "CREATE TABLE budget_outer(k VARCHAR(32),allowed INT)",
        "INSERT INTO budget_outer VALUES(LPAD('1',32,'0'),1),(LPAD('150000',32,'0'),1),(LPAD('2',32,'0'),0)",
        "CREATE TABLE budget_gate(k VARCHAR(32) PRIMARY KEY)",
        "INSERT INTO budget_gate SELECT k FROM budget_outer",
        "CREATE TABLE budget_inner(k VARCHAR(32))",
        "INSERT INTO budget_inner SELECT LPAD(CAST(result AS CHAR),32,'0') FROM generate_series(1,150000,1) g",
    ] {
        sql(&mut session, statement);
    }
    let key = |value| Cell::Text(format!("{value:0>32}"));
    assert_eq!(
        sql(
            &mut session,
            "SELECT o.k,EXISTS(SELECT 1 FROM budget_inner i WHERE i.k=o.k)              FROM budget_outer o ORDER BY o.k",
        )
        .rows,
        vec![vec![key(1), Cell::Int(1)], vec![key(2), Cell::Int(1)], vec![key(150000), Cell::Int(1)]],
    );
    assert_eq!(
        sql(
            &mut session,
            "SELECT o.k,EXISTS(SELECT 1 FROM budget_inner i WHERE i.k=o.k) \
             FROM budget_outer o JOIN budget_gate g ON g.k=o.k \
             WHERE o.allowed=1 ORDER BY o.k",
        )
        .rows,
        vec![vec![key(1), Cell::Int(1)], vec![key(150000), Cell::Int(1)],],
    );
}

#[test]
fn grouped_correlated_single_source_key_filter_shares_materialization_budget() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    for statement in [
        "CREATE TABLE single_filter_outer(k VARCHAR(32),allowed INT)",
        "INSERT INTO single_filter_outer VALUES(LPAD('1',32,'0'),1),(LPAD('150000',32,'0'),1),(LPAD('2',32,'0'),0)",
        "CREATE TABLE single_filter_gate(k VARCHAR(32) PRIMARY KEY)",
        "INSERT INTO single_filter_gate SELECT k FROM single_filter_outer WHERE allowed=1",
        "CREATE TABLE single_filter_inner(k VARCHAR(32),allowed INT)",
        "INSERT INTO single_filter_inner SELECT LPAD(CAST(result AS CHAR),32,'0'),1 FROM generate_series(1,150000,1) g",
    ] {
        sql(&mut session, statement);
    }
    let key = |value| Cell::Text(format!("{value:0>32}"));
    assert_eq!(
        sql(
            &mut session,
            "SELECT o.k,EXISTS(SELECT 1 FROM single_filter_inner i \
             WHERE i.k=o.k AND i.allowed=1) FROM single_filter_outer o \
             WHERE o.allowed=1 AND o.k IN (SELECT k FROM single_filter_gate) ORDER BY o.k",
        )
        .rows,
        vec![vec![key(1), Cell::Int(1)], vec![key(150000), Cell::Int(1)],],
    );
}

#[test]
fn grouped_correlated_integer_keys_use_packed_storage() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    for statement in [
        "CREATE TABLE packed_outer(k BIGINT)",
        "INSERT INTO packed_outer VALUES(1),(1000000000000000000),(1000000000000149999)",
        "CREATE TABLE packed_inner(k BIGINT,v BIGINT)",
        "INSERT INTO packed_inner SELECT 1000000000000000000+result,result%2 FROM generate_series(0,149999,1) g",
    ] {
        sql(&mut session, statement);
    }
    assert_eq!(
        sql(
            &mut session,
            "SELECT k,EXISTS(SELECT 1 FROM packed_inner i WHERE i.k=packed_outer.k) \
             FROM packed_outer ORDER BY k",
        )
        .rows,
        vec![
            vec![Cell::Int(1), Cell::Int(0)],
            vec![Cell::Int(1_000_000_000_000_000_000), Cell::Int(1)],
            vec![Cell::Int(1_000_000_000_000_149_999), Cell::Int(1)],
        ]
    );
    assert_eq!(
        sql(
            &mut session,
            "SELECT k,(SELECT 0.5*SUM(v) FROM packed_inner i WHERE i.k=packed_outer.k) \
             FROM packed_outer ORDER BY k",
        )
        .rows,
        vec![
            vec![Cell::Int(1), Cell::Null],
            vec![
                Cell::Int(1_000_000_000_000_000_000),
                Cell::Decimal("0.0".into()),
            ],
            vec![
                Cell::Int(1_000_000_000_000_149_999),
                Cell::Decimal("0.5".into()),
            ],
        ]
    );
}

#[test]
fn grouped_correlated_decimal_values_preserve_fixed_representation() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    for statement in [
        "CREATE TABLE decimal_outer(k INT)",
        "INSERT INTO decimal_outer VALUES(1),(2),(3)",
        "CREATE TABLE decimal_inner(k INT,v DECIMAL(38,4))",
        "INSERT INTO decimal_inner VALUES(1,12345678901234567890.0000),(2,NULL),(3,1.2000)",
    ] {
        sql(&mut session, statement);
    }
    assert_eq!(
        sql(
            &mut session,
            "SELECT k,(SELECT MAX(v) FROM decimal_inner WHERE k=decimal_outer.k) \
             FROM decimal_outer ORDER BY k",
        )
        .rows,
        vec![
            vec![
                Cell::Int(1),
                Cell::Decimal("12345678901234567890.0000".into()),
            ],
            vec![Cell::Int(2), Cell::Null],
            vec![Cell::Int(3), Cell::Decimal("1.2000".into())],
        ]
    );
}

#[test]
fn grouped_correlated_dense_integer_keys_stay_within_the_same_budget() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    for statement in [
        "CREATE TABLE packed_dense_outer(k INT)",
        "INSERT INTO packed_dense_outer VALUES(-1),(0),(1099999),(1100000)",
        "CREATE TABLE packed_dense_inner(k INT PRIMARY KEY)",
        "INSERT INTO packed_dense_inner SELECT result FROM generate_series(0,1099999,1) g",
    ] {
        sql(&mut session, statement);
    }
    assert_eq!(
        sql(
            &mut session,
            "SELECT k,EXISTS(SELECT 1 FROM packed_dense_inner i WHERE i.k=packed_dense_outer.k) \
             FROM packed_dense_outer ORDER BY k",
        )
        .rows,
        vec![
            vec![Cell::Int(-1), Cell::Int(0)],
            vec![Cell::Int(0), Cell::Int(1)],
            vec![Cell::Int(1_099_999), Cell::Int(1)],
            vec![Cell::Int(1_100_000), Cell::Int(0)],
        ]
    );
}

#[test]
fn grouped_correlated_narrow_integers_share_statement_budget() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    for statement in [
        "CREATE TABLE narrow_outer(k INT,supplier INT)",
        "INSERT INTO narrow_outer VALUES(1,1)",
        "CREATE TABLE narrow_inner(k INT,supplier INT,late INT)",
        "INSERT INTO narrow_inner SELECT result,result%1000,result%2 FROM generate_series(0,149999,1) g",
    ] {
        sql(&mut session, statement);
    }
    assert_eq!(
        sql(
            &mut session,
            "SELECT \
             EXISTS(SELECT 1 FROM narrow_inner i2 \
                    WHERE i2.k=narrow_outer.k AND i2.supplier<>narrow_outer.supplier),\
             NOT EXISTS(SELECT 1 FROM narrow_inner i3 \
                        WHERE i3.k=narrow_outer.k AND i3.supplier<>narrow_outer.supplier \
                        AND i3.late=1) \
             FROM narrow_outer",
        )
        .rows,
        vec![vec![Cell::Int(0), Cell::Int(1)]]
    );
}

#[test]
fn correlated_primary_prefix_avoids_group_materialization() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    for statement in [
        "CREATE TABLE prefix_outer(k BIGINT,supplier BIGINT)",
        "INSERT INTO prefix_outer VALUES(1,1),(300000,2),(300001,1)",
        "CREATE TABLE prefix_inner(\
         k BIGINT,line BIGINT,supplier BIGINT,late BIGINT,PRIMARY KEY(k,line))",
        "INSERT INTO prefix_inner \
         SELECT result,1,result%2+1,0 FROM generate_series(1,300000,1) g",
    ] {
        sql(&mut session, statement);
    }
    assert_eq!(
        sql(
            &mut session,
            "SELECT \
             EXISTS(SELECT 1 FROM prefix_inner i2 \
                    WHERE i2.k=prefix_outer.k AND i2.supplier<>prefix_outer.supplier),\
             NOT EXISTS(SELECT 1 FROM prefix_inner i3 \
                        WHERE i3.k=prefix_outer.k AND i3.supplier<>prefix_outer.supplier \
                        AND i3.late=1) \
             FROM prefix_outer ORDER BY k",
        )
        .rows,
        vec![
            vec![Cell::Int(1), Cell::Int(1)],
            vec![Cell::Int(1), Cell::Int(1)],
            vec![Cell::Int(0), Cell::Int(1)],
        ]
    );
}

#[test]
fn filtered_small_join_with_correlated_exists_keeps_all_matches() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    for statement in [
        "CREATE TABLE small_dim(id INT PRIMARY KEY,flag INT)",
        "INSERT INTO small_dim VALUES(0,0),(1,1),(2,0),(3,0)",
        "CREATE TABLE small_supplier(id INT PRIMARY KEY,dim INT)",
        "INSERT INTO small_supplier SELECT result,result%4 FROM generate_series(0,19,1) g",
        "CREATE TABLE large_order(id INT PRIMARY KEY,active INT)",
        "INSERT INTO large_order SELECT result,result%3 FROM generate_series(0,2999,1) g",
        "CREATE TABLE large_fact(k INT,line INT,s INT,x INT,commit_date DATE,receipt_date DATE,payload VARCHAR(1024),PRIMARY KEY(k,line))",
        "INSERT INTO large_fact SELECT result,1,result%20,result,'2020-01-01','2020-01-02',LPAD('x',1024,'x') FROM generate_series(0,2999,1) g",
        "INSERT INTO large_fact SELECT result,2,(result%20+1)%20,result,'2020-01-01',CASE WHEN result%2=0 THEN '2020-01-02' ELSE '2019-12-31' END,LPAD('x',1024,'x') FROM generate_series(0,2999,1) g",
    ] {
        sql(&mut session, statement);
    }
    let rows = sql(
        &mut session,
        "SELECT COUNT(*) FROM large_fact f,large_order o,small_supplier s,small_dim d \
         WHERE f.k=o.id AND f.s=s.id AND s.dim=d.id AND f.x>0 AND f.line=1 AND LENGTH(f.payload)>0 AND f.receipt_date>f.commit_date \
         AND o.active=0 AND d.flag=1 \
         AND EXISTS(SELECT 1 FROM large_fact i WHERE i.k=f.k AND i.s<>f.s) \
         AND NOT EXISTS(SELECT 1 FROM large_fact j WHERE j.k=f.k AND j.s<>f.s \
         AND j.receipt_date>j.commit_date)",
    )
    .rows;
    assert_eq!(rows, vec![vec![Cell::Int(250)]]);
}

#[test]
fn correlated_prefix_join_candidates_preserve_exists_semantics() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    for statement in [
        "CREATE TABLE candidate_outer(k INT,supplier INT)",
        "INSERT INTO candidate_outer SELECT result,result%3 FROM generate_series(0,199,1) g",
        "INSERT INTO candidate_outer VALUES(0,0),(1,NULL),(201,0)",
        "CREATE TABLE candidate_gate(k INT PRIMARY KEY)",
        "INSERT INTO candidate_gate SELECT result FROM generate_series(0,201,1) g",
        "CREATE TABLE candidate_inner(k INT,line INT,supplier INT,late INT,PRIMARY KEY(k,line))",
        "INSERT INTO candidate_inner SELECT result,1,result%3,0 FROM generate_series(0,199,1) g",
        "INSERT INTO candidate_inner SELECT result*4,2,(result*4+1)%3,1 FROM generate_series(0,49,1) g",
        "INSERT INTO candidate_inner VALUES(201,1,NULL,1)",
    ] {
        sql(&mut session, statement);
    }
    let rows = sql(
        &mut session,
        "SELECT o.k,o.supplier,\
         EXISTS(SELECT 1 FROM candidate_inner i WHERE i.k=o.k AND i.supplier<>o.supplier),\
         NOT EXISTS(SELECT 1 FROM candidate_inner i WHERE i.k=o.k AND i.supplier<>o.supplier AND i.late=1) \
         FROM candidate_outer o,candidate_gate g WHERE o.k=g.k ORDER BY o.k,o.supplier",
    ).rows;
    assert_eq!(rows.len(), 203);
    for row in rows {
        let Cell::Int(k) = row[0] else {
            panic!("unexpected key")
        };
        let matches = k < 200 && k % 4 == 0 && row[1] != Cell::Null;
        assert_eq!(row[2], Cell::Int(i64::from(matches)));
        assert_eq!(row[3], Cell::Int(i64::from(!matches)));
    }
    sql(&mut session, "BEGIN");
    let mut writer = fixture.session();
    sql(&mut writer, "INSERT INTO candidate_inner VALUES(1,2,2,1)");
    assert_eq!(
        sql(
            &mut session,
            "SELECT COUNT(*) FROM candidate_outer o,candidate_gate g \
             WHERE o.k=g.k AND EXISTS(SELECT 1 FROM candidate_inner i \
             WHERE i.k=o.k AND i.supplier<>o.supplier AND i.late=1)",
        )
        .rows,
        vec![vec![Cell::Int(51)]]
    );
    sql(&mut session, "COMMIT");
    assert_eq!(
        sql(
            &mut session,
            "SELECT COUNT(*) FROM candidate_outer o,candidate_gate g \
             WHERE o.k=g.k AND EXISTS(SELECT 1 FROM candidate_inner i \
             WHERE i.k=o.k AND i.supplier<>o.supplier AND i.late=1)",
        )
        .rows,
        vec![vec![Cell::Int(52)]]
    );
}

#[test]
fn correlated_prefix_join_candidate_budget_falls_back() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    for statement in [
        "CREATE TABLE candidate_budget_outer(k VARCHAR(2048),s INT)",
        "INSERT INTO candidate_budget_outer SELECT LPAD(CAST(result AS CHAR),2048,'0'),0 FROM generate_series(1,2300,1) g",
        "CREATE TABLE candidate_budget_gate(k VARCHAR(2048) PRIMARY KEY)",
        "INSERT INTO candidate_budget_gate SELECT k FROM candidate_budget_outer",
        "CREATE TABLE candidate_budget_inner(k VARCHAR(2048),line INT,s INT,PRIMARY KEY(k,line))",
        "INSERT INTO candidate_budget_inner VALUES(LPAD('1',2048,'0'),1,1)",
    ] {
        sql(&mut session, statement);
    }
    assert_eq!(
        sql(
            &mut session,
            "SELECT COUNT(*) FROM candidate_budget_outer o,candidate_budget_gate g \
             WHERE o.k=g.k AND EXISTS(SELECT 1 FROM candidate_budget_inner i \
             WHERE i.k=o.k AND i.s<>o.s)",
        )
        .rows,
        vec![vec![Cell::Int(1)]]
    );
}

#[test]
fn correlated_prefix_join_noninteger_summary_falls_back() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    for statement in [
        "CREATE TABLE candidate_text_outer(k INT,s VARCHAR(8))",
        "INSERT INTO candidate_text_outer SELECT result,'same' FROM generate_series(0,199,1) g",
        "CREATE TABLE candidate_text_gate(k INT PRIMARY KEY)",
        "INSERT INTO candidate_text_gate SELECT k FROM candidate_text_outer",
        "CREATE TABLE candidate_text_inner(k INT,line INT,s VARCHAR(8),PRIMARY KEY(k,line))",
        "INSERT INTO candidate_text_inner SELECT result,1,'same' FROM generate_series(0,199,1) g",
        "INSERT INTO candidate_text_inner SELECT result*4,2,'other' FROM generate_series(0,49,1) g",
    ] {
        sql(&mut session, statement);
    }
    assert_eq!(
        sql(
            &mut session,
            "SELECT COUNT(*) FROM candidate_text_outer o,candidate_text_gate g \
             WHERE o.k=g.k AND EXISTS(SELECT 1 FROM candidate_text_inner i \
             WHERE i.k=o.k AND i.s<>o.s)",
        )
        .rows,
        vec![vec![Cell::Int(50)]]
    );
}

#[test]
fn correlated_prefix_join_candidate_cache_respects_outer_alias_and_key() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    for statement in [
        "CREATE TABLE candidate_alias_outer(k INT,s INT)",
        "INSERT INTO candidate_alias_outer SELECT result,0 FROM generate_series(0,199,1) g",
        "CREATE TABLE candidate_alias_gate(k INT PRIMARY KEY,other INT)",
        "INSERT INTO candidate_alias_gate SELECT result,199-result FROM generate_series(0,199,1) g",
        "CREATE TABLE candidate_alias_inner(k INT,line INT,s INT,PRIMARY KEY(k,line))",
        "INSERT INTO candidate_alias_inner SELECT result,1,1 FROM generate_series(0,99,1) g",
    ] {
        sql(&mut session, statement);
    }
    let rows = sql(
        &mut session,
        "SELECT o.k,EXISTS(SELECT 1 FROM candidate_alias_inner i WHERE i.k=o.k AND i.s<>o.s),\
         EXISTS(SELECT 1 FROM candidate_alias_inner i WHERE i.k=g.other AND i.s<>o.s) \
         FROM candidate_alias_outer o,candidate_alias_gate g WHERE o.k=g.k ORDER BY o.k",
    )
    .rows;
    assert_eq!(rows.len(), 200);
    for (k, row) in rows.iter().enumerate() {
        assert_eq!(row[0], Cell::Int(k as i64));
        assert_eq!(row[1], Cell::Int(i64::from(k < 100)));
        assert_eq!(row[2], Cell::Int(i64::from(k >= 100)));
    }
}

#[test]
fn correlated_prefix_join_wide_integer_summary_falls_back() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    for statement in [
        "CREATE TABLE candidate_wide_outer(k BIGINT,s BIGINT)",
        "INSERT INTO candidate_wide_outer SELECT result+3000000000,0 FROM generate_series(0,199,1) g",
        "CREATE TABLE candidate_wide_gate(k BIGINT PRIMARY KEY)",
        "INSERT INTO candidate_wide_gate SELECT k FROM candidate_wide_outer",
        "CREATE TABLE candidate_wide_inner(k BIGINT,line INT,s BIGINT,PRIMARY KEY(k,line))",
        "INSERT INTO candidate_wide_inner SELECT result+3000000000,1,0 FROM generate_series(0,199,1) g",
        "INSERT INTO candidate_wide_inner SELECT result*4+3000000000,2,1 FROM generate_series(0,49,1) g",
    ] {
        sql(&mut session, statement);
    }
    assert_eq!(
        sql(
            &mut session,
            "SELECT COUNT(*) FROM candidate_wide_outer o,candidate_wide_gate g \
             WHERE o.k=g.k AND EXISTS(SELECT 1 FROM candidate_wide_inner i \
             WHERE i.k=o.k AND i.s<>o.s)",
        )
        .rows,
        vec![vec![Cell::Int(50)]]
    );
}

#[test]
fn independent_in_scan_comparison_budget_remains_bounded() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    sql(&mut session, "CREATE TABLE a(id DECIMAL(9,2))");
    sql(&mut session, "CREATE TABLE b(id DECIMAL(9,2))");
    let a = (0..1001).map(|_| "(0.00)").collect::<Vec<_>>().join(",");
    let b = (0..1001).map(|_| "(1.00)").collect::<Vec<_>>().join(",");
    sql(&mut session, &format!("INSERT INTO a VALUES {a}"));
    sql(&mut session, &format!("INSERT INTO b VALUES {b}"));
    // A single-column hash membership of 1001 decimals stays inside the
    // budget and returns the empty relation: 0.00 is not in the 1.00 set.
    assert!(
        sql(
            &mut session,
            "SELECT id FROM a WHERE id IN (SELECT id FROM b)"
        )
        .rows
        .is_empty()
    );
    // A compatible tuple uses the same hash domain. A mixed-domain tuple
    // still compares pairwise and must stay bounded.
    assert!(
        sql(
            &mut session,
            "SELECT id FROM a WHERE (id,id) IN (SELECT id,id FROM b)"
        )
        .rows
        .is_empty()
    );
    let row_error = session
        .execute(
            "SELECT id FROM a WHERE (id,id) IN (SELECT id,CAST(id AS SIGNED) FROM b)",
            &[],
            false,
        )
        .unwrap_err();
    assert_eq!(row_error.code, 1037);
    assert!(
        row_error
            .message
            .contains("subqueries exceed 1000000 comparison budget"),
        "{row_error:?}"
    );
}

#[test]
fn independent_in_hash_keys_and_scan_fallback_preserve_equality() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    for statement in [
        "CREATE TABLE u(id BIGINT UNSIGNED)",
        "INSERT INTO u VALUES (1),(1),(18446744073709551615)",
        "CREATE TABLE small_u(id BIGINT UNSIGNED)",
        "INSERT INTO small_u VALUES (1),(1),(NULL)",
        "CREATE TABLE dl(id DECIMAL(9,2))",
        "CREATE TABLE dr(id DECIMAL(9,1))",
        "INSERT INTO dl VALUES (1.00)",
        "INSERT INTO dr VALUES (1.0)",
    ] {
        sql(&mut session, statement);
    }
    assert_eq!(
        sql(
            &mut session,
            "SELECT 1 IN (SELECT id FROM small_u),-1 IN (SELECT id FROM small_u),18446744073709551615 IN (SELECT id FROM small_u),NULL IN (SELECT id FROM small_u)"
        )
        .rows,
        vec![vec![Cell::Int(1), Cell::Null, Cell::Null, Cell::Null]]
    );
    assert_eq!(
        sql(
            &mut session,
            "SELECT 1 IN (SELECT id FROM u),-1 IN (SELECT id FROM u),18446744073709551615 IN (SELECT id FROM u)"
        )
        .rows,
        vec![vec![Cell::Int(1), Cell::Int(0), Cell::Int(1)]]
    );
    let statement = "SELECT 1 IN (SELECT id FROM u WHERE id>?)";
    assert_eq!(session.execute(statement, &[], true).unwrap().parameters, 1);
    for (parameter, expected) in [(Cell::Int(0), 1), (Cell::Int(1), 0)] {
        assert_eq!(
            session
                .execute(statement, &[parameter], false)
                .unwrap()
                .rows,
            vec![vec![Cell::Int(expected)]]
        );
    }
    assert_eq!(
        sql(
            &mut session,
            "SELECT 0.0 IN (SELECT -0.0),-0.0 IN (SELECT 0.0)"
        )
        .rows,
        vec![vec![Cell::Int(1), Cell::Int(1)]]
    );
    assert_eq!(
        sql(&mut session, "SELECT id IN (SELECT id FROM dr) FROM dl").rows,
        vec![vec![Cell::Int(1)]]
    );
}

#[test]
fn identical_scalar_ast_in_distinct_scopes_does_not_reuse_wrong_schema() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    sql(&mut session, "CREATE TABLE scope_numbers(v INT)");
    sql(&mut session, "CREATE TABLE scope_text(v VARCHAR(20))");
    sql(&mut session, "INSERT INTO scope_numbers VALUES (7)");
    sql(&mut session, "INSERT INTO scope_text VALUES ('seven')");
    let query = "SELECT (SELECT x.v) AS v FROM scope_numbers x UNION ALL SELECT (SELECT x.v) AS v FROM scope_text x";
    for prepare in [true, false] {
        match session.execute(query, &[], prepare) {
            Ok(result) if !prepare => assert_eq!(
                result.rows,
                vec![
                    vec![Cell::Text("7".into())],
                    vec![Cell::Text("seven".into())]
                ]
            ),
            Ok(_) => (),
            Err(error) => assert_eq!(error.code, 1235, "{error:?}"),
        }
    }
}

#[test]
fn independent_scalar_subqueries_preserve_types_cardinality_and_query_scopes() {
    let fixture = Fixture::new();
    let mut s = fixture.session();
    sql(
        &mut s,
        "CREATE TABLE scalar_values(id INT,s VARCHAR(20),b VARBINARY(4),d DECIMAL(9,3))",
    );
    sql(
        &mut s,
        "INSERT INTO scalar_values VALUES(1,'你A.b',X'00ff',1.230),(2,NULL,NULL,NULL)",
    );
    let result = sql(
        &mut s,
        "SELECT (SELECT s FROM scalar_values WHERE id=1),(SELECT id FROM scalar_values WHERE id=3),(SELECT b FROM scalar_values WHERE id=1),(SELECT d FROM scalar_values WHERE id=1)",
    );
    assert_eq!(
        result.rows,
        vec![vec![
            Cell::Text("你A.b".into()),
            Cell::Null,
            Cell::Binary(vec![0, 255]),
            Cell::Decimal("1.230".into())
        ]]
    );
    assert_eq!(
        result
            .columns
            .iter()
            .map(|c| c.kind.as_str())
            .collect::<Vec<_>>(),
        vec!["varchar", "int32", "binary", "decimal"]
    );
    assert_eq!(
        result.columns[0].name,
        "(select s from scalar_values where id = 1)"
    );
    assert_eq!(
        sql(
            &mut s,
            "SELECT id FROM scalar_values WHERE id=(SELECT MAX(id) FROM scalar_values)"
        )
        .rows,
        vec![vec![Cell::Int(2)]]
    );
    assert_eq!(
        sql(
            &mut s,
            "SELECT (SELECT COUNT(*) FROM scalar_values),COUNT(*) FROM scalar_values"
        )
        .rows,
        vec![vec![Cell::Int(2), Cell::Int(2)]]
    );
    assert_eq!(sql(&mut s,"SELECT MAX(id),REPLACE((SELECT s FROM scalar_values WHERE id=1),'A','a') FROM scalar_values").rows,vec![vec![Cell::Int(2),Cell::Text("你a.b".into())]]);
    assert_eq!(
        sql(
            &mut s,
            "SELECT id FROM scalar_values GROUP BY id HAVING id=(SELECT MIN(id) FROM scalar_values)"
        )
        .rows,
        vec![vec![Cell::Int(1)]]
    );
    assert_eq!(
        sql(
            &mut s,
            "SELECT (SELECT (SELECT REPLACE('MiX','X','Y'))) AS v"
        )
        .rows,
        vec![vec![Cell::Text("MiY".into())]]
    );
    assert_eq!(
        sql(&mut s, "SELECT (SELECT REPLACE('MiX','X','Y'))").columns[0].name,
        "(select replace(MiX, X, Y))"
    );
    let query = "SELECT SUBSTRING_INDEX((SELECT s FROM scalar_values WHERE id=?),'.',1),ISNULL((SELECT s FROM scalar_values WHERE id=2)) FROM scalar_values WHERE id=(SELECT id FROM scalar_values WHERE id=?)";
    assert_eq!(s.execute(query, &[], true).unwrap().parameters, 2);
    assert_eq!(
        s.execute(query, &[Cell::Int(1), Cell::Int(2)], false)
            .unwrap()
            .rows,
        vec![vec![Cell::Text("你A".into()), Cell::Int(1)]]
    );
    let escaped = r"MiX\n'Q";
    let escaped_result = s
        .execute("SELECT (SELECT ?)", &[Cell::Text(escaped.into())], false)
        .unwrap();
    assert_eq!(escaped_result.rows, vec![vec![Cell::Text(escaped.into())]]);
    assert_eq!(
        escaped_result.columns[0].name,
        format!("(select {escaped})")
    );
    let width = s
        .execute(
            "SELECT (SELECT id,s FROM scalar_values WHERE id=99)",
            &[],
            true,
        )
        .unwrap_err();
    assert_eq!(width.code, 1241);
    assert_eq!(sql(&mut s,"SELECT 1=(SELECT NULL),ISNULL((SELECT id FROM scalar_values WHERE id=99)),EXISTS(SELECT id FROM scalar_values WHERE id=1),(SELECT id FROM scalar_values WHERE id=1)").rows,vec![vec![Cell::Null,Cell::Int(1),Cell::Int(1),Cell::Int(1)]]);
    let multi = "SELECT (SELECT id FROM scalar_values)";
    assert!(s.execute(multi, &[], true).is_ok());
    let error = s.execute(multi, &[], false).unwrap_err();
    assert_eq!(error.code, 20101);
    assert_eq!(
        error.message,
        "internal error: scalar subquery returns more than 1 row"
    );
    assert_eq!(
        sql(
            &mut s,
            "SELECT id FROM scalar_values x WHERE id=(SELECT id FROM scalar_values y WHERE y.id=x.id)"
        )
        .rows,
        vec![vec![Cell::Int(1)], vec![Cell::Int(2)]]
    );
    for query in [
        "SELECT (SELECT id,s FROM scalar_values WHERE id=99)",
        "SELECT 1 WHERE 1=0 AND (SELECT missing FROM scalar_values)=1",
        "SELECT (SELECT id FROM missing)",
        "SELECT 1 LIMIT (SELECT 1)",
        "CREATE VIEW scalar_view AS SELECT (SELECT id FROM scalar_values WHERE id=1)",
        "UPDATE scalar_values SET id=(SELECT 3)",
        "INSERT INTO scalar_values(id) VALUES((SELECT 3))",
    ] {
        for prepare in [false, true] {
            assert!(
                s.execute(query, &[], prepare).is_err(),
                "{query}, prepare={prepare}"
            );
        }
    }
    sql(&mut s, "CREATE TABLE scalar_target(s VARCHAR(20))");
    sql(
        &mut s,
        "INSERT INTO scalar_target SELECT (SELECT s FROM scalar_values WHERE id=1) FROM scalar_values",
    );
    assert_eq!(
        sql(&mut s, "SELECT COUNT(*) FROM scalar_target").rows,
        vec![vec![Cell::Int(2)]]
    );
    assert!(
        s.execute(
            "INSERT INTO scalar_target SELECT (SELECT s FROM scalar_values) FROM scalar_values",
            &[],
            false
        )
        .is_err()
    );
    assert_eq!(
        sql(&mut s, "SELECT COUNT(*) FROM scalar_target").rows,
        vec![vec![Cell::Int(2)]]
    );
}

#[test]
fn scalar_subqueries_share_transaction_authorization_tenant_and_budget() {
    let fixture = Fixture::new();
    let engine = fixture.engine.as_ref().unwrap();
    let mut admin = engine.session();
    for query in [
        "CREATE TABLE scalar_private(id INT)",
        "INSERT INTO scalar_private VALUES(1)",
        "CREATE ROLE scalar_reader",
        "CREATE USER scalar_user IDENTIFIED BY 'synthetic' DEFAULT ROLE scalar_reader",
    ] {
        sql(&mut admin, query);
    }
    let query = "SELECT (SELECT id FROM scalar_private)";
    let identity = engine
        .internal_account_user("sys", "scalar_user", None)
        .unwrap()
        .unwrap()
        .session;
    let mut user = engine.session_for_user(identity).unwrap();
    for prepare in [false, true] {
        assert!(user.execute(query, &[], prepare).is_err());
    }
    sql(
        &mut admin,
        "GRANT SELECT ON TABLE scalar_private TO scalar_reader",
    );
    assert!(user.execute(query, &[], true).is_ok());
    assert_eq!(sql(&mut user, query).rows, vec![vec![Cell::Int(1)]]);
    sql(
        &mut admin,
        "REVOKE SELECT ON TABLE scalar_private FROM scalar_reader",
    );
    for prepare in [false, true] {
        assert!(user.execute(query, &[], prepare).is_err());
    }
    sql(&mut admin, "BEGIN");
    sql(&mut admin, "DELETE FROM scalar_private");
    assert_eq!(sql(&mut admin, query).rows, vec![vec![Cell::Null]]);
    sql(&mut admin, "INSERT INTO scalar_private VALUES(7)");
    assert_eq!(sql(&mut admin, query).rows, vec![vec![Cell::Int(7)]]);
    sql(&mut admin, "ROLLBACK");
    assert_eq!(sql(&mut admin, query).rows, vec![vec![Cell::Int(1)]]);
    engine.create_tenant_namespace(1).unwrap();
    let mut tenant = engine.session_for_tenant(1).unwrap();
    sql(&mut tenant, "CREATE TABLE scalar_private(id INT)");
    sql(&mut tenant, "INSERT INTO scalar_private VALUES(9)");
    assert_eq!(sql(&mut tenant, query).rows, vec![vec![Cell::Int(9)]]);
    assert_eq!(sql(&mut admin, query).rows, vec![vec![Cell::Int(1)]]);
    let terms = (0..33)
        .map(|n| format!("(SELECT {n})"))
        .collect::<Vec<_>>()
        .join(",");
    assert_eq!(
        admin
            .execute(&format!("SELECT {terms}"), &[], true)
            .unwrap_err()
            .code,
        1037
    );
}

#[test]
fn any_some_comparisons_preserve_nulls_empty_sets_and_outer_scopes() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    for statement in [
        "CREATE TABLE any_left(value INT)",
        "INSERT INTO any_left VALUES(1),(2),(3),(NULL)",
        "CREATE TABLE any_right(value INT)",
        "INSERT INTO any_right VALUES(1),(2),(NULL)",
    ] {
        sql(&mut session, statement);
    }

    assert_eq!(
        sql(
            &mut session,
            "SELECT value,value=ANY(SELECT value FROM any_right),value>SOME(SELECT value FROM any_right),value<ANY(SELECT value FROM any_right),value>=ANY(SELECT value FROM any_right),value<=ANY(SELECT value FROM any_right),value<>ANY(SELECT value FROM any_right) FROM any_left ORDER BY value IS NULL,value",
        )
        .rows,
        vec![
            vec![
                Cell::Int(1),
                Cell::Int(1),
                Cell::Null,
                Cell::Int(1),
                Cell::Int(1),
                Cell::Int(1),
                Cell::Int(1),
            ],
            vec![
                Cell::Int(2),
                Cell::Int(1),
                Cell::Int(1),
                Cell::Null,
                Cell::Int(1),
                Cell::Int(1),
                Cell::Int(1),
            ],
            vec![
                Cell::Int(3),
                Cell::Null,
                Cell::Int(1),
                Cell::Null,
                Cell::Int(1),
                Cell::Null,
                Cell::Int(1),
            ],
            vec![
                Cell::Null,
                Cell::Null,
                Cell::Null,
                Cell::Null,
                Cell::Null,
                Cell::Null,
                Cell::Null,
            ],
        ]
    );
    assert_eq!(
        sql(
            &mut session,
            "SELECT 2=ANY(SELECT value FROM any_right WHERE value<0),NULL=ANY(SELECT value FROM any_right WHERE value<0),2=SOME(SELECT value FROM any_right),NOT 2=ANY(SELECT value FROM any_right)",
        )
        .rows,
        vec![vec![Cell::Int(0), Cell::Int(0), Cell::Int(1), Cell::Int(0)]]
    );
    assert_eq!(
        sql(
            &mut session,
            "SELECT l.value,l.value=ANY(SELECT r.value FROM any_right r WHERE r.value<=l.value) FROM any_left l ORDER BY l.value IS NULL,l.value",
        )
        .rows,
        vec![
            vec![Cell::Int(1), Cell::Int(1)],
            vec![Cell::Int(2), Cell::Int(1)],
            vec![Cell::Int(3), Cell::Int(0)],
            vec![Cell::Null, Cell::Int(0)],
        ]
    );
    let prepared = "SELECT ?=ANY(SELECT value FROM any_right)";
    assert_eq!(session.execute(prepared, &[], true).unwrap().parameters, 1);
    assert_eq!(
        session
            .execute(prepared, &[Cell::Int(2)], false)
            .unwrap()
            .rows,
        vec![vec![Cell::Int(1)]]
    );
}

#[test]
fn quantified_subqueries_preserve_where_and_having_semantics() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    for statement in [
        "CREATE TABLE t1(a INT,b INT,i INT)",
        "CREATE TABLE t2(b INT,c INT,d INT)",
        "CREATE TABLE t3(e INT)",
        "CREATE TABLE t1s(i INT)",
        "CREATE TABLE t2s(i INT)",
    ] {
        sql(&mut session, statement);
    }

    for statement in [
        "SELECT a FROM t1 WHERE MAX(b)>20",
        "SELECT a FROM t1 GROUP BY a HAVING a IN (SELECT c FROM t2 WHERE MAX(b)>20)",
        "SELECT a FROM t1 GROUP BY a HAVING a IN (SELECT c FROM t2 WHERE MAX(b)<d)",
        "SELECT a FROM t1 GROUP BY a HAVING a IN (SELECT c FROM t2 WHERE MAX(b)>d)",
        "SELECT a FROM t1 GROUP BY a HAVING a IN (SELECT c FROM t2 WHERE d>=SOME(SELECT e FROM t3 WHERE MAX(b)=e))",
        "SELECT a FROM t1 GROUP BY a HAVING a IN (SELECT c FROM t2 WHERE EXISTS(SELECT e FROM t3 WHERE MAX(b)=e AND e<=d))",
        "SELECT a FROM t1 GROUP BY a HAVING a IN (SELECT c FROM t2 WHERE d>SOME(SELECT e FROM t3 WHERE MAX(b)=e))",
        "SELECT a FROM t1 GROUP BY a HAVING a IN (SELECT c FROM t2 WHERE EXISTS(SELECT e FROM t3 WHERE MAX(b)=e AND e<d))",
        "SELECT a FROM t1 GROUP BY a HAVING a IN (SELECT c FROM t2 WHERE MIN(b)<d AND EXISTS(SELECT e FROM t3 WHERE MAX(b)=e AND e<=d))",
    ] {
        let function = if statement.contains("MIN(b)") {
            "min"
        } else {
            "max"
        };
        for prepare in [false, true] {
            let error = session.execute(statement, &[], prepare).unwrap_err();
            assert_eq!(
                error.message,
                format!(
                    "SQL syntax error: aggregate function {function} not allowed in WHERE clause"
                ),
                "{statement}, prepare={prepare}"
            );
        }
    }
    for statement in [
        "SELECT * FROM t1 WHERE NOT t1.i=ANY(SELECT t2s.i FROM t1s LEFT OUTER JOIN t2s ON t2s.i=t1s.i HAVING t2s.i=999)",
        "SELECT * FROM t1 WHERE t1.i=ANY(SELECT t2s.i FROM t1s LEFT OUTER JOIN t2s ON t2s.i=t1s.i HAVING t2s.i=999)",
    ] {
        for prepare in [false, true] {
            let error = session.execute(statement, &[], prepare).unwrap_err();
            assert_eq!(
                error.message,
                "SQL syntax error: column \"t2s.i\" must appear in the GROUP BY clause or be used in an aggregate function",
                "{statement}, prepare={prepare}"
            );
        }
    }
}

#[test]
fn filtered_join_candidates_keep_date_columns_after_pruning() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    for statement in [
        "CREATE TABLE prune_dim(id INT PRIMARY KEY,label VARCHAR(16))",
        "INSERT INTO prune_dim VALUES(0,'other'),(1,'selected'),(2,'other'),(3,'other')",
        "CREATE TABLE prune_supplier(id INT PRIMARY KEY,name VARCHAR(16),dim INT)",
        "INSERT INTO prune_supplier SELECT result,'supplier',result%4 FROM generate_series(0,19,1) g",
        "CREATE TABLE prune_order(id INT PRIMARY KEY,active INT)",
        "INSERT INTO prune_order SELECT result,result%3 FROM generate_series(0,2999,1) g",
        "CREATE TABLE prune_fact(k INT,unused INT,s INT,line INT,unused2 INT,ship DATE,commit_date DATE,receipt_date DATE,payload VARCHAR(1024),PRIMARY KEY(k,line))",
        "INSERT INTO prune_fact SELECT result,900,result%20,1,800,'2020-01-01','2020-01-01','2020-01-02',LPAD('x',1024,'x') FROM generate_series(0,2999,1) g",
        "INSERT INTO prune_fact SELECT result,900,(result%20+1)%20,2,800,'2020-01-01','2020-01-01',CASE WHEN result%2=0 THEN '2020-01-02' ELSE '2019-12-31' END,LPAD('x',1024,'x') FROM generate_series(0,2999,1) g",
    ] {
        sql(&mut session, statement);
    }
    assert_eq!(sql(&mut session, "SELECT s.name,COUNT(*) FROM prune_supplier s,prune_fact f,prune_order o,prune_dim d WHERE s.id=f.s AND o.id=f.k AND o.active=0 AND f.receipt_date>f.commit_date AND f.payload<>'' AND EXISTS(SELECT 1 FROM prune_fact i WHERE i.k=f.k AND i.s<>f.s) AND NOT EXISTS(SELECT 1 FROM prune_fact j WHERE j.k=f.k AND j.s<>f.s AND j.receipt_date>j.commit_date) AND s.dim=d.id AND d.label='selected' GROUP BY s.name").rows, vec![vec![Cell::Text("supplier".into()),Cell::Int(250)]]);
}

#[test]
fn correlated_integer_extrema_upgrade_preserves_large_and_null_values() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    for statement in [
        "CREATE TABLE extrema_outer(k INT,s INT)",
        "INSERT INTO extrema_outer SELECT result,0 FROM generate_series(0,199,1) g",
        "CREATE TABLE extrema_gate(k INT PRIMARY KEY)",
        "INSERT INTO extrema_gate SELECT k FROM extrema_outer",
        "CREATE TABLE extrema_inner(k INT,line INT,s INT,late INT,PRIMARY KEY(k,line))",
        "INSERT INTO extrema_inner SELECT result,1,CASE WHEN result=150 THEN -40000 WHEN result=151 THEN 32768 WHEN result=152 THEN NULL ELSE 1 END,result%2 FROM generate_series(0,199,1) g",
    ] {
        sql(&mut session, statement);
    }
    let rows = sql(&mut session, "SELECT o.k,EXISTS(SELECT 1 FROM extrema_inner i WHERE i.k=o.k AND i.s<>o.s),NOT EXISTS(SELECT 1 FROM extrema_inner i WHERE i.k=o.k AND i.s<>o.s AND i.late=1) FROM extrema_outer o,extrema_gate g WHERE o.k=g.k ORDER BY o.k").rows;
    assert_eq!(rows.len(), 200);
    for (key, row) in rows.iter().enumerate() {
        let matches = key != 152;
        assert_eq!(
            row,
            &vec![
                Cell::Int(key as i64),
                Cell::Int(i64::from(matches)),
                Cell::Int(i64::from(!matches || key % 2 == 0))
            ]
        );
    }
}

#[test]
fn single_and_mark_across_query_sources() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    for statement in [
        "CREATE TABLE q_outer(id INT PRIMARY KEY,g INT,v INT)",
        "INSERT INTO q_outer VALUES(1,1,4),(2,1,4),(3,2,4),(4,3,4),(5,NULL,NULL)",
        "CREATE TABLE q_inner(id INT PRIMARY KEY,g INT,v INT)",
        "INSERT INTO q_inner VALUES(1,1,4),(2,1,NULL),(3,2,NULL),(4,NULL,7)",
        "CREATE VIEW q_view AS SELECT * FROM q_outer",
    ] {
        sql(&mut session, statement);
    }
    for source in ["q_outer", "q_view", "(SELECT * FROM q_outer)"] {
        let projected = format!(
            "SELECT o.id,(SELECT v FROM q_inner i WHERE i.g=o.g AND i.id<>2) AS s,              o.v>=ALL(SELECT v FROM q_inner i WHERE i.g=o.g) AS m,              EXISTS(SELECT 1 FROM q_inner i WHERE i.g=o.g) AS e              FROM {source} o ORDER BY o.id"
        );
        let n = Cell::Null;
        let i = Cell::Int;
        assert_eq!(
            sql(&mut session, &projected).rows,
            vec![
                vec![i(1), i(4), n.clone(), i(1)],
                vec![i(2), i(4), n.clone(), i(1)],
                vec![i(3), n.clone(), n.clone(), i(1)],
                vec![i(4), n.clone(), i(1), i(0)],
                vec![i(5), n, i(1), i(0)],
            ],
            "{source}"
        );
        let multiple = format!(
            "SELECT CASE WHEN o.id<0 THEN (SELECT v FROM q_inner i WHERE i.g=o.g)              ELSE 0 END FROM {source} o"
        );
        assert!(session.execute(&multiple, &[], true).is_ok(), "{source}");
        let err = session.execute(&multiple, &[], false).unwrap_err();
        assert_eq!((err.code, err.state), (20101, "HY000"), "{source}");
    }

    sql(
        &mut session,
        "CREATE TABLE q_many(id BIGINT PRIMARY KEY, g BIGINT, v BIGINT)",
    );
    sql(
        &mut session,
        "INSERT INTO q_many SELECT result, IF(result IN (1,2049),1,8), 7 FROM generate_series(1,2049,1)",
    );
    let across_batches =
        "SELECT (SELECT v FROM q_many i WHERE i.g=o.g) FROM q_outer o WHERE o.id=1";
    let err = session.execute(across_batches, &[], false).unwrap_err();
    assert_eq!((err.code, err.state), (20101, "HY000"));
    sql(&mut session, "UPDATE q_many SET v=8 WHERE id=2049");
    let err = session.execute(across_batches, &[], false).unwrap_err();
    assert_eq!((err.code, err.state), (20101, "HY000"));
}

#[test]
fn detached_subquery_reads_the_same_spool_and_compares_float_literals() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    let same_spool = "SELECT * FROM (SELECT 1 AS id) b WHERE id IN (SELECT * FROM (SELECT 1 AS id) c ORDER BY id)";
    assert_eq!(sql(&mut session, same_spool).rows, vec![vec![Cell::Int(1)]]);
    sql(&mut session, "CREATE TABLE float_rhs(v FLOAT)");
    sql(
        &mut session,
        "INSERT INTO float_rhs VALUES(1.5),(2.5),(NULL)",
    );
    assert_eq!(
        sql(
            &mut session,
            "SELECT 1.5 IN (SELECT v FROM float_rhs), 10.5 IN (SELECT v FROM float_rhs)"
        )
        .rows,
        vec![vec![Cell::Int(1), Cell::Null]]
    );
}

#[test]
fn grouped_subqueries_bind_and_project_the_group_key() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    for statement in [
        "CREATE TABLE oo(id INT PRIMARY KEY,g INT,v INT)",
        "INSERT INTO oo VALUES(1,1,4),(2,1,4),(3,2,4),(4,3,4),(5,NULL,4),(6,1,NULL),(7,1,8)",
        "CREATE TABLE ii(id INT PRIMARY KEY,g INT,v INT)",
        "INSERT INTO ii VALUES(1,1,4),(2,1,NULL),(3,2,7),(4,NULL,4)",
        "CREATE VIEW ov AS SELECT * FROM oo",
    ] {
        sql(&mut session, statement);
    }
    let i = Cell::Int;
    let n = Cell::Null;
    for (expr, expected) in [
        (
            "(SELECT v FROM ii i WHERE i.g=o.g AND i.id<>2)",
            vec![(n.clone(), 2), (i(4), 4), (i(7), 1)],
        ),
        (
            "o.v IN (SELECT v FROM ii i WHERE i.g=o.g)",
            vec![(n.clone(), 2), (i(0), 3), (i(1), 2)],
        ),
        (
            "o.v < ANY(SELECT v FROM ii i WHERE i.g=o.g)",
            vec![(n.clone(), 4), (i(0), 2), (i(1), 1)],
        ),
        (
            "EXISTS(SELECT 1 FROM ii i WHERE i.g=o.g)",
            vec![(i(0), 2), (i(1), 5)],
        ),
        (
            "(o.g,o.v) IN (SELECT g,v FROM ii)",
            vec![(n.clone(), 5), (i(1), 2)],
        ),
        (
            "o.v NOT IN (SELECT v FROM ii)",
            vec![(n.clone(), 2), (i(0), 5)],
        ),
        (
            "o.v >= ALL(SELECT v FROM ii i WHERE i.g=o.g)",
            vec![(n.clone(), 4), (i(0), 1), (i(1), 2)],
        ),
    ] {
        let expected: Vec<_> = expected
            .into_iter()
            .map(|(x, count)| vec![x, i(count)])
            .collect();
        for source in ["oo", "ov", "(SELECT * FROM oo)"] {
            for group in ["x", "1", expr] {
                let query = format!(
                    "SELECT {expr} AS x,COUNT(*) AS n FROM {source} o GROUP BY {group} ORDER BY 1"
                );
                let prepared = session
                    .execute(&query, &[], true)
                    .unwrap_or_else(|err| panic!("{query}: {err:?}"));
                let executed = sql(&mut session, &query);
                assert_eq!(
                    serde_json::to_value(&prepared.columns).unwrap(),
                    serde_json::to_value(&executed.columns).unwrap(),
                    "{query}"
                );
                assert!(prepared.rows.is_empty(), "{query}");
                assert_eq!(executed.rows, expected, "{query}");
            }
        }
    }
    for (projected, grouped, params) in [
        ("o.g", "o.v IN (SELECT v FROM ii i WHERE i.g=o.g)", vec![]),
        (
            "o.v IN (SELECT v FROM ii i WHERE i.g=o.g AND i.id>1)",
            "o.v IN (SELECT v FROM ii i WHERE i.g=o.g AND i.id>2)",
            vec![],
        ),
        (
            "o.v IN (SELECT v FROM ii i WHERE i.g=o.g AND i.id>?)",
            "o.v IN (SELECT v FROM ii i WHERE i.g=o.g AND i.id>?)",
            vec![i(1), i(1)],
        ),
        (
            "o.v NOT IN (SELECT v FROM ii i WHERE i.g=o.g)",
            "o.v IN (SELECT v FROM ii i WHERE i.g=o.g)",
            vec![],
        ),
        (
            "o.v >= ALL(SELECT v FROM ii i WHERE i.g=o.g)",
            "o.v >= ANY(SELECT v FROM ii i WHERE i.g=o.g)",
            vec![],
        ),
        (
            "o.v IN (SELECT v FROM ii i WHERE i.g=o.id)",
            "o.v IN (SELECT v FROM ii i WHERE i.g=o.g)",
            vec![],
        ),
        (
            "o.v IN (SELECT v FROM ii i WHERE i.g=g)",
            "o.v IN (SELECT v FROM ii i WHERE i.g=o.g)",
            vec![],
        ),
    ] {
        let query = format!("SELECT {projected} AS x,COUNT(*) FROM oo o GROUP BY {grouped}");
        for (prepare, params) in [(true, [].as_slice()), (false, params.as_slice())] {
            let err = session.execute(&query, params, prepare).unwrap_err();
            assert_eq!((err.code, err.state), (20302, "HY000"), "{query}: {err:?}");
        }
    }
    let mark = "o.v IN (SELECT v FROM ii i WHERE i.g=o.g)";
    for (prefix, input) in [
        ("WITH source AS (SELECT * FROM oo) ", "source"),
        (
            "",
            "(SELECT * FROM oo WHERE id<=3 UNION ALL SELECT * FROM oo WHERE id>3)",
        ),
    ] {
        let query = format!(
            "{prefix}SELECT {mark} AS x,COUNT(*) FROM {input} o GROUP BY x,o.g \
             HAVING x IS NOT NULL ORDER BY {mark},COUNT(*)"
        );
        assert!(session.execute(&query, &[], true).is_ok(), "{query}");
        assert_eq!(
            sql(&mut session, &query).rows,
            vec![
                vec![i(0), i(1)],
                vec![i(0), i(1)],
                vec![i(0), i(1)],
                vec![i(1), i(2)]
            ],
            "{query}"
        );
    }
    let parameterized = "SELECT o.v IN (SELECT v FROM ii i WHERE i.g=o.g AND i.id>=?) AS x, \
                         COUNT(*) FROM oo o GROUP BY 1 HAVING x IS NOT NULL ORDER BY x";
    assert_eq!(
        session
            .execute(parameterized, &[], true)
            .unwrap()
            .parameters,
        1
    );
    for (parameter, want) in [
        (1, vec![vec![i(0), i(3)], vec![i(1), i(2)]]),
        (9, vec![vec![i(0), i(7)]]),
    ] {
        assert_eq!(
            session
                .execute(parameterized, &[i(parameter)], false)
                .unwrap()
                .rows,
            want
        );
    }
    let multiple = "SELECT (SELECT v FROM ii i WHERE i.g=o.g) AS x,COUNT(*) FROM oo o GROUP BY x";
    assert!(session.execute(multiple, &[], true).is_ok());
    assert_eq!(
        session.execute(multiple, &[], false).unwrap_err().code,
        20101
    );
}

#[test]
fn group_identity_resolves_equivalent_columns_inside_subqueries() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    for stmt in [
        "CREATE TABLE oo(id INT PRIMARY KEY,g INT,v INT)",
        "INSERT INTO oo VALUES(1,1,4),(2,1,4),(3,2,4),(4,3,4),(5,NULL,4),(6,1,NULL),(7,1,8)",
        "CREATE TABLE ii(id INT PRIMARY KEY,g INT,v INT)",
        "INSERT INTO ii VALUES(1,1,4),(2,1,NULL),(3,2,7),(4,NULL,4)",
        "CREATE VIEW ov AS SELECT * FROM oo",
    ] {
        sql(&mut session, stmt);
    }
    let mark = "o.v IN (SELECT i.v FROM ii i WHERE i.g=o.g)";
    for source in ["oo", "ov", "(SELECT * FROM oo)"] {
        for key in [
            "v IN (SELECT v FROM ii i WHERE i.g=(o.g))",
            "(o.v) IN (SELECT (i.v) FROM ii i WHERE (i.g)=(o.g))",
        ] {
            let query = format!(
                "SELECT (({mark})) AS x,COUNT(*) AS n FROM {source} o GROUP BY {key} \
                 HAVING {mark} IS NOT NULL ORDER BY {mark}"
            );
            assert!(session.execute(&query, &[], true).is_ok(), "{query}");
            assert_eq!(
                sql(&mut session, &query).rows,
                vec![
                    vec![Cell::Int(0), Cell::Int(3)],
                    vec![Cell::Int(1), Cell::Int(2)]
                ],
                "{query}"
            );
        }
    }

    let from = "oo o JOIN oo b ON b.id=1";
    let key = "(o.v) IN (SELECT (v) FROM ii i WHERE i.g=(o.g))";
    let query = format!("SELECT {mark} AS x,COUNT(*) AS n FROM {from} GROUP BY {key} ORDER BY x");
    assert_eq!(
        sql(&mut session, &query).rows,
        vec![
            vec![Cell::Null, Cell::Int(2)],
            vec![Cell::Int(0), Cell::Int(3)],
            vec![Cell::Int(1), Cell::Int(2)],
        ]
    );
    for (key, code, message) in [
        (key.replace("o.", "b."), 20302, "o.g"),
        (key.replace("o.v", "v"), 1052, "ambiguous"),
        (
            key.replace("i.g=(o.g)", "i.g=(missing.g)"),
            20301,
            "missing FROM-clause entry",
        ),
        (
            key.replace("i.g=(o.g)", "i.g=(o.missing)"),
            20301,
            "does not exist",
        ),
    ] {
        let query = format!("SELECT {mark},COUNT(*) FROM {from} GROUP BY {key}");
        for prepare in [true, false] {
            let error = session.execute(&query, &[], prepare).expect_err(&query);
            assert_eq!(error.code, code, "{query}: {error:?}");
            assert!(error.message.contains(message), "{query}: {error:?}");
        }
    }
}

#[test]
fn group_identity_keeps_independent_parameters_in_all_query_blocks() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    sql(
        &mut session,
        "CREATE TABLE oo(id INT PRIMARY KEY,g INT,v INT)",
    );
    sql(
        &mut session,
        "INSERT INTO oo VALUES(1,1,4),(2,2,8),(3,1,NULL)",
    );
    sql(&mut session, "CREATE TABLE ii(g INT,v INT)");
    sql(&mut session, "INSERT INTO ii VALUES(1,4),(2,8)");
    let mark = "o.v IN (SELECT v FROM ii i WHERE i.g=o.g AND i.v>=?)";
    for (select, zero) in [
        ("SELECT v+? AS x,COUNT(*) AS n FROM oo GROUP BY v+?".to_owned(), "SELECT 0,0"),
        (format!("SELECT {mark} AS x,COUNT(*) AS n FROM oo o GROUP BY {mark}"), "SELECT 0,0"),
        ("SELECT o.v+? AS y,o.v IN (SELECT v FROM ii i WHERE i.g=o.g) AS x,COUNT(*) AS n FROM oo o GROUP BY o.v+?,x".to_owned(), "SELECT 0,0,0"),
    ] {
        let mut queries = vec![select.clone()];
        for op in ["UNION ALL", "UNION", "INTERSECT", "EXCEPT"] {
            queries.extend([
                format!("{select} {op} {zero}"),
                format!("{zero} {op} ({select})"),
            ]);
        }
        for query in queries {
            for (prepare, params) in [
                (true, &[][..]),
                (false, &[Cell::Int(1), Cell::Int(1)][..]),
                (false, &[Cell::Int(1), Cell::Int(9)][..]),
                (false, &[Cell::Null, Cell::Null][..]),
            ] {
                let err = session.execute(&query, params, prepare).expect_err(&query);
                assert_eq!((err.code, err.state), (20302, "HY000"), "{query}: {err:?}");
            }
        }
    }
}

#[test]
fn grouped_having_subqueries_bind_in_prepare_and_execute() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    for statement in [
        "CREATE TABLE t1(field1 INT NOT NULL,field2 INT NOT NULL,field3 INT NOT NULL)",
        "CREATE TABLE t2(fieldA INT NOT NULL,fieldB INT NOT NULL)",
        "INSERT INTO t1 VALUES(1,1,1),(1,1,2),(1,2,1),(1,2,2),(1,2,3),(1,3,1)",
        "INSERT INTO t2 VALUES(1,1),(1,2),(1,3)",
    ] {
        sql(&mut session, statement);
    }
    for (rhs, quantifier, extra, want) in [
        ("field1", "ANY", "", vec![1, 3]),
        ("t1.field1", "ANY", "", vec![1, 3]),
        ("field2", "ANY", "", vec![1]),
        ("field1", "ALL", "", vec![]),
        ("field1", "ANY", ",field3", vec![1, 1, 2, 2, 2, 3]),
    ] {
        let query = format!(
            "SELECT field1,field2 FROM t1 GROUP BY field1,field2{extra} HAVING COUNT(*) < {quantifier} (SELECT fieldB FROM t2 WHERE fieldA={rhs}) ORDER BY field2"
        );
        let prepared = session
            .execute(&query, &[], true)
            .unwrap_or_else(|err| panic!("{query}: {err:?}"));
        let executed = sql(&mut session, &query);
        assert_eq!(
            serde_json::to_value(&prepared.columns).unwrap(),
            serde_json::to_value(&executed.columns).unwrap()
        );
        assert!(prepared.rows.is_empty());
        assert_eq!(
            executed.rows,
            want.into_iter()
                .map(|v| vec![Cell::Int(1), Cell::Int(v)])
                .collect::<Vec<_>>()
        );
    }
    sql(
        &mut session,
        "CREATE TABLE shadow(field1 INT,fieldA INT,fieldB INT)",
    );
    sql(&mut session, "INSERT INTO shadow VALUES(9,9,NULL),(9,9,2)");
    for (outer_filter, quantifier, want) in [
        ("", "ANY", vec![vec![Cell::Int(3)]]),
        ("", "ALL", vec![]),
        ("WHERE field1=99", "ANY", vec![]),
    ] {
        let query = format!(
            "SELECT field2 FROM t1 {outer_filter} GROUP BY field2 HAVING COUNT(*) < {quantifier} \
             (SELECT fieldB FROM shadow WHERE fieldA=field1) ORDER BY field2"
        );
        assert!(session.execute(&query, &[], true).is_ok(), "{query}");
        assert_eq!(sql(&mut session, &query).rows, want, "{query}");
    }
    for rhs in ["field3", "t1.field3"] {
        let query = format!(
            "SELECT field1,field2 FROM t1 GROUP BY field1,field2 HAVING COUNT(*) < ANY(SELECT fieldB FROM t2 WHERE fieldA={rhs})"
        );
        for prepare in [true, false] {
            let err = session.execute(&query, &[], prepare).unwrap_err();
            assert_eq!((err.code, err.state), (20302, "HY000"), "{err:?}");
            assert!(err.message.contains("t1.field3"), "{err:?}");
        }
    }
}

#[test]
fn group_identity_ordinary_grouping_matches_all_sources() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    for stmt in [
        "USE `default`",
        "create table oo(id int primary key, g int, v int)",
        "insert into oo values (1,1,4),(2,1,4),(3,2,4),(4,3,4),(5,NULL,4),(6,1,NULL),(7,1,8)",
        "create table ii(id int primary key, g int, v int)",
        "insert into ii values (1,1,4),(2,1,NULL),(3,2,7),(4,NULL,4)",
        "create view ov as select * from oo",
    ] {
        sql(&mut session, stmt);
    }
    let cases = [
        (
            "R01",
            "select `default`.oo.v+1 as x,count(*) as n from oo group by v+1 order by 1",
            false,
        ),
        (
            "R02",
            "select `default`.ov.v+1 as x,count(*) as n from ov group by v+1 order by 1",
            false,
        ),
        (
            "R03",
            "select `default`.src.v+1 as x,count(*) as n from (select * from oo) src group by v+1 order by 1",
            false,
        ),
        (
            "R04",
            "select v+1 as x,count(*) as n from oo group by `default`.oo.v+1 order by 1",
            false,
        ),
        (
            "R05",
            "select v+1 as x,count(*) as n from ov group by `default`.ov.v+1 order by 1",
            false,
        ),
        (
            "R06",
            "select v+1 as x,count(*) as n from (select * from oo) src group by `default`.src.v+1 order by 1",
            false,
        ),
        (
            "R07",
            "select v+1 as x,count(*) as n from oo group by v+(1+0) order by 1",
            false,
        ),
        (
            "R08",
            "select v+1 as x,count(*) as n from ov group by v+(1+0) order by 1",
            false,
        ),
        (
            "R09",
            "select v+1 as x,count(*) as n from (select * from oo) src group by v+(1+0) order by 1",
            false,
        ),
        (
            "R10",
            "select v+sleep(0) as x,count(*) as n from oo group by v+sleep(0) order by 1",
            true,
        ),
        (
            "R11",
            "select v+sleep(0) as x,count(*) as n from ov group by v+sleep(0) order by 1",
            true,
        ),
        (
            "R12",
            "select v+sleep(0) as x,count(*) as n from (select * from oo) src group by v+sleep(0) order by 1",
            true,
        ),
        (
            "R13",
            "select sleep(0)+v as x,count(*) as n from oo group by sleep(0)+v order by 1",
            true,
        ),
        (
            "R14",
            "select sleep(0)+v as x,count(*) as n from ov group by sleep(0)+v order by 1",
            true,
        ),
        (
            "R15",
            "select sleep(0)+v as x,count(*) as n from (select * from oo) src group by sleep(0)+v order by 1",
            true,
        ),
        (
            "R16",
            "select v+1 as x,count(*) as n from oo group by v+(2-1) order by 1",
            false,
        ),
        (
            "R17",
            "select v+1 as x,count(*) as n from ov group by v+(2-1) order by 1",
            false,
        ),
        (
            "R18",
            "select v+1 as x,count(*) as n from (select * from oo) src group by v+(2-1) order by 1",
            false,
        ),
    ];
    let mut failures = Vec::new();
    for (name, query, volatile) in cases {
        let offset = i64::from(!volatile);
        let expected = vec![
            vec![Cell::Null, Cell::Int(1)],
            vec![Cell::Int(4 + offset), Cell::Int(5)],
            vec![Cell::Int(8 + offset), Cell::Int(1)],
        ];
        match session.execute(query, &[], true) {
            Ok(reply) => assert_eq!(reply.columns.len(), 2, "{name} prepare"),
            Err(error) => failures.push(format!("{name} prepare: {error:?}")),
        }
        match session.execute(query, &[], false) {
            Ok(reply) => assert_eq!(reply.rows, expected, "{name} execute"),
            Err(error) => failures.push(format!("{name} execute: {error:?}")),
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

#[test]
fn group_identity_preserves_scope_and_typed_constant_errors() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    for stmt in [
        "CREATE TABLE keys(id INT PRIMARY KEY,v INT NOT NULL)",
        "INSERT INTO keys VALUES (1,2),(2,3),(3,3)",
        "CREATE DATABASE side_db",
        "CREATE TABLE side_db.keys(id INT PRIMARY KEY,v INT NOT NULL)",
        "INSERT INTO side_db.keys VALUES (1,20)",
    ] {
        sql(&mut session, stmt);
    }
    let expected = vec![
        vec![Cell::Int(3), Cell::Int(1)],
        vec![Cell::Int(4), Cell::Int(2)],
    ];
    for query in [
        "SELECT (((v)+(1+0))) AS x,COUNT(*) FROM keys GROUP BY v+1 HAVING ((v)+(3-2))>0 ORDER BY ((v)+(2-1))",
        "SELECT `default`.o.`v`+1 AS x,COUNT(*) FROM keys o GROUP BY o.v+1 HAVING ((v+1))>0 ORDER BY `default`.o.v+1",
        "SELECT v+(2*1-1) AS x,COUNT(*) FROM keys GROUP BY ((v)+((2*1)-1)) HAVING x>0 ORDER BY x",
        "SELECT o.v+1 AS x,COUNT(*) FROM keys o JOIN keys b USING(id,v) GROUP BY v+(1+0) ORDER BY 1",
    ] {
        assert!(session.execute(query, &[], true).is_ok(), "{query}");
        assert_eq!(sql(&mut session, query).rows, expected, "{query}");
    }
    let cross = "SELECT side_db.b.v+1 AS x,COUNT(*) FROM keys a JOIN side_db.keys b ON a.id=b.id GROUP BY b.v+1 ORDER BY 1";
    assert!(session.execute(cross, &[], true).is_ok());
    assert_eq!(
        sql(&mut session, cross).rows,
        vec![vec![Cell::Int(21), Cell::Int(1)]]
    );

    for (query, code, object) in [
        (
            "SELECT wrong.keys.v+1,COUNT(*) FROM keys GROUP BY v+1",
            20302,
            "keys.v",
        ),
        (
            "SELECT absent.v+1,COUNT(*) FROM keys GROUP BY v+1",
            20301,
            "absent",
        ),
        (
            "SELECT keys.missing+1,COUNT(*) FROM keys GROUP BY v+1",
            20301,
            "missing",
        ),
        (
            "SELECT a.v+1,COUNT(*) FROM keys a JOIN keys b ON a.id=b.id GROUP BY v+1",
            1052,
            "ambiguous",
        ),
        (
            "SELECT a.v+1,COUNT(*) FROM keys a JOIN keys b ON a.id=b.id GROUP BY b.v+1",
            20302,
            "a.v",
        ),
        (
            "SELECT `default`.b.v+1,COUNT(*) FROM keys a JOIN side_db.keys b ON a.id=b.id GROUP BY b.v+1",
            20302,
            "b.v",
        ),
        ("SELECT v+2,COUNT(*) FROM keys GROUP BY v+1", 20302, "v"),
        ("SELECT v+1,COUNT(*) FROM keys GROUP BY v+1.0", 20302, "v"),
        ("SELECT v+1,COUNT(*) FROM keys GROUP BY v+(1/0)", 20302, "v"),
        (
            "SELECT v+1,COUNT(*) FROM keys GROUP BY v+(NULL+1)",
            20302,
            "v",
        ),
    ] {
        for prepare in [true, false] {
            let error = session.execute(query, &[], prepare).expect_err(query);
            assert_eq!(error.code, code, "{query}: {error:?}");
            assert!(error.message.contains(object), "{query}: {error:?}");
        }
    }
    for expression in [
        "ABS(-2)",
        "CAST(2 AS SIGNED)",
        "CAST(1 AS UNSIGNED)",
        "CHAR_LENGTH('a')",
        "CAST(1 AS DECIMAL(8,2))",
        "CASE WHEN TRUE THEN 2 ELSE 1 END",
        "CAST('bad' AS SIGNED)",
        "LENGTH(DATABASE())",
    ] {
        let query = format!("SELECT v+1,COUNT(*) FROM keys GROUP BY v+({expression})");
        for prepare in [true, false] {
            let error = session.execute(&query, &[], prepare).expect_err(&query);
            assert_eq!((error.code, error.state), (20302, "HY000"), "{query}");
            assert!(error.message.contains("keys.v"), "{query}: {error:?}");
        }
    }

    let long_literal = format!("LENGTH('{}')", "x".repeat(1025));
    let wide_call = format!("LENGTH(CONCAT({}))", ["'x'"; 65].join(","));
    let deep_call = format!("{}1{}", "ABS(".repeat(9), ")".repeat(9));
    for (value, expression) in [
        (1025, long_literal.as_str()),
        (65, wide_call.as_str()),
        (1, deep_call.as_str()),
        (1, "LENGTH(REPEAT('x',1))"),
    ] {
        let query = format!("SELECT v+{value},COUNT(*) FROM keys GROUP BY v+{expression}");
        for binding_only in [true, false] {
            let error = session
                .execute(&query, &[], binding_only)
                .expect_err(&query);
            assert_eq!((error.code, error.state), (20302, "HY000"), "{query}");
        }
    }

    let cast = "SELECT v+1,COUNT(*) FROM keys GROUP BY v+CAST(1 AS SIGNED)";
    let prepared = session.execute(cast, &[], true).unwrap();
    assert!(prepared.rows.is_empty());
    let mut result = sql(&mut session, cast);
    assert_eq!(
        serde_json::to_value(&prepared.columns).unwrap(),
        serde_json::to_value(&result.columns).unwrap()
    );
    result.rows.sort_by_key(|row| match row[0] {
        Cell::Int(value) => value,
        _ => unreachable!(),
    });
    assert_eq!(result.rows, expected);

    let invalid_cast =
        "SELECT v+CAST(999 AS TINYINT),COUNT(*) FROM keys GROUP BY v+CAST(999 AS TINYINT)";
    assert!(
        session
            .execute(invalid_cast, &[], true)
            .unwrap()
            .rows
            .is_empty()
    );
    assert_eq!(
        session.execute(invalid_cast, &[], false).unwrap_err().code,
        1690
    );

    let overflow =
        "SELECT v+(9223372036854775807+1),COUNT(*) FROM keys GROUP BY v+(9223372036854775807+1)";
    session.execute(overflow, &[], true).unwrap();
    assert_eq!(
        session.execute(overflow, &[], false).unwrap_err().code,
        1264
    );
}

#[test]
fn group_identity_normalizes_typed_constant_subtrees() {
    let fixture = Fixture::new();
    let mut session = fixture.session();
    for stmt in [
        "USE `default`",
        "create table oo(id int primary key, g int, v int)",
        "insert into oo values (1,1,4),(2,1,4),(3,2,4),(4,3,4),(5,NULL,4),(6,1,NULL),(7,1,8)",
        "create table ii(id int primary key, g int, v int)",
        "insert into ii values (1,1,4),(2,1,NULL),(3,2,7),(4,NULL,4)",
        "create view ov as select * from oo",
    ] {
        sql(&mut session, stmt);
    }
    let cases = [
        (
            "F01",
            "select v+1 as x,count(*) as n from oo group by v+cast(1 as signed) order by 1",
        ),
        (
            "F02",
            "select v+1 as x,count(*) as n from ov group by v+cast(1 as signed) order by 1",
        ),
        (
            "F03",
            "select v+1 as x,count(*) as n from (select * from oo) s group by v+cast(1 as signed) order by 1",
        ),
        (
            "F04",
            "select v+1 as x,count(*) as n from oo group by v+abs(1) order by 1",
        ),
        (
            "F05",
            "select v+1 as x,count(*) as n from ov group by v+abs(1) order by 1",
        ),
        (
            "F06",
            "select v+1 as x,count(*) as n from (select * from oo) s group by v+abs(1) order by 1",
        ),
        (
            "F07",
            "select v+1 as x,count(*) as n from oo group by v+(+1) order by 1",
        ),
        (
            "F08",
            "select v+1 as x,count(*) as n from ov group by v+(+1) order by 1",
        ),
        (
            "F09",
            "select v+1 as x,count(*) as n from (select * from oo) s group by v+(+1) order by 1",
        ),
        (
            "F10",
            "select v+1 as x,count(*) as n from oo group by v+(-(-1)) order by 1",
        ),
        (
            "F11",
            "select v+1 as x,count(*) as n from ov group by v+(-(-1)) order by 1",
        ),
        (
            "F12",
            "select v+1 as x,count(*) as n from (select * from oo) s group by v+(-(-1)) order by 1",
        ),
        (
            "F13",
            "select v+1 as x,count(*) as n from oo group by v+((1+1) div 2) order by 1",
        ),
        (
            "F14",
            "select v+1 as x,count(*) as n from ov group by v+((1+1) div 2) order by 1",
        ),
        (
            "F15",
            "select v+1 as x,count(*) as n from (select * from oo) s group by v+((1+1) div 2) order by 1",
        ),
        (
            "F16",
            "select v+1 as x,count(*) as n from oo group by v+if(1=1,1,2) order by 1",
        ),
        (
            "F17",
            "select v+1 as x,count(*) as n from ov group by v+if(1=1,1,2) order by 1",
        ),
        (
            "F18",
            "select v+1 as x,count(*) as n from (select * from oo) s group by v+if(1=1,1,2) order by 1",
        ),
        (
            "F19",
            "select v+1 as x,count(*) as n from oo group by v+coalesce(1,0) order by 1",
        ),
        (
            "F20",
            "select v+1 as x,count(*) as n from ov group by v+coalesce(1,0) order by 1",
        ),
        (
            "F21",
            "select v+1 as x,count(*) as n from (select * from oo) s group by v+coalesce(1,0) order by 1",
        ),
        (
            "F22",
            "select v+1 as x,count(*) as n from oo group by v+length('a') order by 1",
        ),
        (
            "F23",
            "select v+1 as x,count(*) as n from ov group by v+length('a') order by 1",
        ),
        (
            "F24",
            "select v+1 as x,count(*) as n from (select * from oo) s group by v+length('a') order by 1",
        ),
        (
            "G01",
            "select v+2 as x,count(*) as n from oo group by v+(abs(-2)) order by 1",
        ),
        (
            "G02",
            "select v+2 as x,count(*) as n from oo group by v+(length('ab')) order by 1",
        ),
        (
            "G03",
            "select v+2 as x,count(*) as n from oo group by v+(coalesce(null,2)) order by 1",
        ),
        (
            "G04",
            "select v+2 as x,count(*) as n from oo group by v+((9 div 4)) order by 1",
        ),
        (
            "G05",
            "select v+2 as x,count(*) as n from oo group by v+(cast(2 as signed)) order by 1",
        ),
        (
            "G06",
            "select v+2 as x,count(*) as n from oo group by v+(if(1=0,8,2)) order by 1",
        ),
        (
            "G07",
            "select v+2 as x,count(*) as n from oo group by v+(-(-2)) order by 1",
        ),
        (
            "G08",
            "select v+2 as x,count(*) as n from oo group by v+(case when 2>1 then 2 else 3 end) order by 1",
        ),
        (
            "G09",
            "select v+2 as x,count(*) as n from oo group by v+((5%3)) order by 1",
        ),
        (
            "G10",
            "select v+2 as x,count(*) as n from oo group by v+((1+abs(-1))) order by 1",
        ),
        (
            "G11",
            "select v+2 as x,count(*) as n from oo group by v+(sign(9)+1) order by 1",
        ),
        (
            "G12",
            "select v+2 as x,count(*) as n from oo group by v+((3&2)) order by 1",
        ),
        (
            "G13",
            "select v+2 as x,count(*) as n from oo group by v+(ifnull(null,2)) order by 1",
        ),
        (
            "G14",
            "select v+2 as x,count(*) as n from oo group by v+((2|0)) order by 1",
        ),
        (
            "G-reversed",
            "SELECT v+LENGTH('é') AS x,COUNT(*) AS n FROM oo GROUP BY v+2 ORDER BY x",
        ),
        (
            "G-both",
            "SELECT v+MOD(8,3) AS x,COUNT(*) AS n FROM oo GROUP BY v+CAST('2' AS SIGNED) HAVING v+(3&2) > 0 OR v+(3&2) IS NULL ORDER BY v+COALESCE(NULL,2)",
        ),
        (
            "G-cte",
            "WITH s AS (SELECT * FROM oo) SELECT v+2 AS x,COUNT(*) AS n FROM s GROUP BY v+CASE WHEN TRUE THEN 2 ELSE 3 END ORDER BY 1",
        ),
        (
            "G-lazy-cast",
            "SELECT v+2 AS x,COUNT(*) AS n FROM oo GROUP BY v+IF(1,2,9223372036854775807+1) ORDER BY 1",
        ),
        (
            "G-lazy-div",
            "SELECT v+2 AS x,COUNT(*) AS n FROM oo GROUP BY v+IF(1,2,1 DIV 0) ORDER BY 1",
        ),
    ];
    let mut failures = Vec::new();
    for (name, query) in cases {
        let base = if name.starts_with('F') { 5 } else { 6 };
        let expected = vec![
            vec![Cell::Null, Cell::Int(1)],
            vec![Cell::Int(base), Cell::Int(5)],
            vec![Cell::Int(base + 4), Cell::Int(1)],
        ];
        let prepared = session.execute(query, &[], true);
        let executed = session.execute(query, &[], false);
        match (prepared, executed) {
            (Ok(prepared), Ok(executed)) => {
                assert!(prepared.rows.is_empty(), "{name}");
                assert_eq!(
                    serde_json::to_value(&prepared.columns).unwrap(),
                    serde_json::to_value(&executed.columns).unwrap(),
                    "{name}"
                );
                assert_eq!(executed.rows, expected, "{name}");
            }
            (prepare, execute) => failures.push(format!(
                "{name}: prepare={:?} execute={:?}",
                prepare.err(),
                execute.err()
            )),
        }
    }
    let mixed = "SELECT o.v+1 AS x,o.v IN (SELECT v FROM ii i WHERE i.g=o.g) AS z,COUNT(*) FROM oo o GROUP BY o.v+ABS(1),z ORDER BY 1,2";
    assert!(session.execute(mixed, &[], true).unwrap().rows.is_empty());
    assert_eq!(
        sql(&mut session, mixed).rows,
        vec![
            vec![Cell::Null, Cell::Null, Cell::Int(1)],
            vec![Cell::Int(5), Cell::Int(0), Cell::Int(3)],
            vec![Cell::Int(5), Cell::Int(1), Cell::Int(2)],
            vec![Cell::Int(9), Cell::Null, Cell::Int(1)],
        ]
    );

    assert!(failures.is_empty(), "{}", failures.join("\n"));
}
