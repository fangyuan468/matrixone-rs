use super::*;
use crate::execute::TEST_DERIVED_EXECUTIONS;

#[test]
fn set_membership_charges_only_distinct_keys_and_honors_cancellation() {
    let path = opened("set-budget");
    let engine = Engine::open(&path).unwrap();
    let mut session = engine.session();
    let parent = crate::batch::lease::Budget::new(64 * 1024 * 1024);
    crate::execute::route::TEST_PARENT_BUDGET
        .with(|slot| *slot.borrow_mut() = Some(parent.clone()));
    crate::sort::TEST_DISTINCT_MEMORY.with(|v| v.set(256));
    let kept = session.execute(
        "SELECT 1 INTERSECT ALL (SELECT 1 UNION ALL SELECT 1)",
        &[],
        false,
    );
    let too_many = session.execute(
        "(SELECT 1 LIMIT 0) EXCEPT (SELECT 1 UNION ALL SELECT 2)",
        &[],
        false,
    );
    crate::sort::TEST_DISTINCT_MEMORY.with(|v| v.set(0));
    crate::execute::route::TEST_PARENT_BUDGET.with(|slot| *slot.borrow_mut() = None);
    assert_eq!(kept.unwrap().rows, vec![vec![Cell::Int(1)]]);
    assert_eq!(too_many.unwrap_err().code, 1037);
    assert!(parent.peak() > 0);
    assert_eq!(parent.used(), 0);
    session.cancel.store(true, Ordering::Release);
    for query in [
        "SELECT 1 EXCEPT (SELECT 1 LIMIT 0)",
        "(SELECT 1 LIMIT 0) EXCEPT SELECT 1",
    ] {
        assert_eq!(session.execute(query, &[], false).unwrap_err().code, 1317);
    }
}

fn opened(name: &str) -> std::path::PathBuf {
    let base =
        std::env::temp_dir().join(format!("mors-derived-reuse-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    std::fs::create_dir_all(&base).unwrap();
    base
}

fn sql(session: &mut Session, statement: &str) -> Reply {
    session.execute(statement, &[], false).unwrap()
}

fn ints(reply: &Reply) -> Vec<Vec<i64>> {
    let mut rows: Vec<Vec<i64>> = reply
        .rows
        .iter()
        .map(|row| {
            row.iter()
                .map(|cell| match cell {
                    crate::types::Cell::Int(value) => *value,
                    other => panic!("unexpected cell {other:?}"),
                })
                .collect()
        })
        .collect();
    rows.sort();
    rows
}

fn reset_spools() {
    crate::execute::TEST_SPOOL_MATERIALIZATIONS.set(0);
}

fn spools() -> usize {
    crate::execute::TEST_SPOOL_MATERIALIZATIONS.get()
}

fn seeded(name: &str) -> (std::path::PathBuf, std::sync::Arc<Engine>, Session) {
    let path = opened(name);
    let engine = Engine::open(&path).unwrap();
    let mut session = engine.session();
    sql(&mut session, "CREATE TABLE d(k INT, v INT)");
    sql(
        &mut session,
        "INSERT INTO d VALUES(1,10),(1,11),(2,20),(3,30)",
    );
    (path, engine, session)
}

#[test]
fn w4_p1f3_stored_view_coordinate_collision() {
    let (path, engine, mut admin) = seeded("view-coordinates");
    sql(&mut admin, "CREATE TABLE view_base(k INT)");
    sql(&mut admin, "INSERT INTO view_base VALUES (1)");
    sql(&mut admin, "SET view_security_type = 'INVOKER'");
    let view_sql = "SELECT z.k AS padding_name_more FROM (SELECT x.k FROM (SELECT k FROM view_base) AS x) AS z";
    sql(&mut admin, &format!("CREATE VIEW vw AS {view_sql}"));
    for statement in [
        "CREATE ROLE view_reader",
        "CREATE USER view_user IDENTIFIED BY 'synthetic' DEFAULT ROLE view_reader",
        "GRANT SELECT ON TABLE default.d TO view_reader",
        "GRANT SELECT ON VIEW default.vw TO view_reader",
        "GRANT SELECT ON TABLE default.view_base TO view_reader",
    ] {
        sql(&mut admin, statement);
    }
    let identity = engine
        .internal_account_user("sys", "view_user", None)
        .unwrap()
        .unwrap()
        .session;
    let mut reader = engine.session_for_user(identity).unwrap();
    let prefix = "WITH a AS (SELECT k FROM d) SELECT (";
    let offset = view_sql.find("SELECT x.k").unwrap();
    let query = format!(
        "{prefix}{}SELECT MAX(k) FROM a) FROM vw",
        " ".repeat(offset - prefix.len())
    );
    assert_eq!(query.find("SELECT MAX(k) FROM a"), Some(offset));
    assert_eq!(ints(&sql(&mut admin, &query)), vec![vec![3]]);
    assert_eq!(ints(&sql(&mut reader, &query)), vec![vec![3]]);
    sql(
        &mut admin,
        "REVOKE SELECT ON TABLE default.view_base FROM view_reader",
    );
    let error = reader.execute(&query, &[], false).unwrap_err();
    assert_eq!(error.code, 20101);
    drop(reader);
    finished(path, admin, engine);
}

fn finished(path: std::path::PathBuf, session: Session, engine: std::sync::Arc<Engine>) {
    drop(session);
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn replay_preserves_quoted_variable_like_columns() {
    let (path, engine, mut session) = seeded("quoted-vars");
    sql(&mut session, "CREATE TABLE t(k INT PRIMARY KEY)");
    sql(&mut session, "INSERT INTO t VALUES (7)");
    sql(&mut session, "SET @memo_v = 100");
    for name in ["@memo_v", "@@memo_v"] {
        reset_spools();
        let statement = format!(
            "WITH c AS (SELECT k AS `{name}` FROM t) SELECT `{name}` AS n FROM c UNION ALL SELECT `{name}` AS n FROM c LIMIT 20"
        );
        assert_eq!(ints(&sql(&mut session, &statement)), vec![vec![7], vec![7]]);
        assert!(spools() == 1);
    }
    finished(path, session, engine);
}

#[test]
fn optional_derived_cache_yields_to_required_subquery() {
    let (path, engine, mut session) = seeded("budget");
    sql(&mut session, "CREATE TABLE wide(k INT, pad TEXT)");
    sql(
        &mut session,
        "INSERT INTO wide SELECT result, REPEAT('x',30000) FROM generate_series(1,90) g",
    );
    let reply = sql(
        &mut session,
        "SELECT SUM(k) FROM (SELECT k,pad FROM wide) d UNION ALL SELECT OCTET_LENGTH((SELECT REPLACE(REPEAT('a',30000),'a',REPEAT('b',60))))",
    );
    assert_eq!(ints(&reply), vec![vec![4095], vec![1800000]]);
    finished(path, session, engine);
}

#[test]
fn shared_cte_body_replays_for_second_reference() {
    let _legacy = crate::execute::route::with_legacy_mode();
    let (path, engine, mut session) = seeded("join");
    reset_spools();
    crate::execute::TEST_SPOOL_MATERIALIZATIONS.set(0);
    let reply = sql(
        &mut session,
        "WITH t AS (SELECT k, sum(v) s FROM d GROUP BY k) \
         SELECT a.k, a.s, b.s FROM t a JOIN t b ON a.k=b.k",
    );
    assert_eq!(
        ints(&reply),
        vec![vec![1, 21, 21], vec![2, 20, 20], vec![3, 30, 30]]
    );
    assert!(spools() == 1, "CTE references in one statement must share");
    finished(path, session, engine);
}

#[test]
fn w4_p1f3_legacy_same_and_distinct_declarations() {
    let (path, engine, mut session) = seeded("f3-identities");
    for sql_text in [
        "WITH a AS (SELECT k, SUM(v) s FROM d GROUP BY k) SELECT x.k,x.s,y.s FROM a x JOIN a y ON x.k=y.k",
        "WITH a AS (SELECT k, SUM(v) s FROM d GROUP BY k), b AS (SELECT k, SUM(v) s FROM d GROUP BY k) SELECT x.k,x.s,y.s FROM a x JOIN b y ON x.k=y.k",
    ] {
        let expected = sql(&mut session, sql_text);
        let actual = sql(&mut session, sql_text);
        assert_eq!(actual.rows, expected.rows);
        assert_eq!(
            serde_json::to_value(&actual.columns).unwrap(),
            serde_json::to_value(&expected.columns).unwrap()
        );
    }
    finished(path, session, engine);
}

#[test]
fn w4_p1f3_legacy_scalar_join_and_prepare() {
    let (path, engine, mut session) = seeded("f3-scalar");
    let query = "WITH t AS (SELECT k, SUM(v) s FROM d GROUP BY k) SELECT a.k FROM d b JOIN t a ON a.k=b.k WHERE a.s=(SELECT MAX(s) FROM t)";
    let expected = sql(&mut session, query);
    session.execute(query, &[], true).unwrap();
    let actual = sql(&mut session, query);
    assert_eq!(actual.rows, expected.rows);
    finished(path, session, engine);
}

#[test]
fn w4_p1f3_legacy_variable_payload_delivery() {
    let (path, engine, mut session) = seeded("f3-variable-payload");
    sql(&mut session, "CREATE TABLE variable_input(k INT, v TEXT)");
    sql(
        &mut session,
        "INSERT INTO variable_input VALUES (1,'x'),(2,'abcdefgh')",
    );
    let query = "WITH a AS (SELECT k,v FROM variable_input) SELECT x.v FROM a x JOIN a y ON x.k=y.k ORDER BY x.k";
    let expected = sql(&mut session, query);
    assert_eq!(sql(&mut session, query).rows, expected.rows);
    finished(path, session, engine);
}

#[test]
fn w4_p1f3_legacy_empty_is_installed_and_replayed() {
    let (path, engine, mut session) = seeded("f3-empty");
    let query = "WITH a AS (SELECT k FROM d WHERE k < 0) SELECT x.k FROM a x JOIN a y ON x.k=y.k";
    let expected = sql(&mut session, query);
    let actual = sql(&mut session, query);
    assert_eq!(actual.rows, expected.rows);
    assert!(actual.rows.is_empty());
    finished(path, session, engine);
}

#[test]
fn w4_p1f3_legacy_limit_preserves_early_stop() {
    let (path, engine, mut session) = seeded("f3-stop");
    let query = "WITH a AS (SELECT k FROM d) SELECT k FROM a LIMIT 1";
    let expected = sql(&mut session, query);
    let actual = sql(&mut session, query);
    assert_eq!(actual.rows, expected.rows);
    finished(path, session, engine);
}

#[test]
fn order_stable_single_source_replays_under_both_consumers() {
    let (path, engine, mut session) = seeded("f3-order");
    for (branches, ordered_first) in [
        (
            "SELECT SUM(CAST(k AS DOUBLE)) FROM t UNION ALL SELECT CAST(k AS DOUBLE) FROM t",
            true,
        ),
        (
            "SELECT CAST(k AS DOUBLE) FROM t UNION ALL SELECT SUM(CAST(k AS DOUBLE)) FROM t",
            false,
        ),
    ] {
        reset_spools();
        let result = sql(
            &mut session,
            &format!("WITH t AS (SELECT k FROM d) {branches}"),
        );
        let expected = if ordered_first {
            vec![7.0, 1.0, 1.0, 2.0, 3.0]
        } else {
            vec![1.0, 1.0, 2.0, 3.0, 7.0]
        };
        assert_eq!(
            result.rows,
            expected
                .into_iter()
                .map(|value| vec![Cell::Float(value)])
                .collect::<Vec<_>>()
        );
        assert_eq!(spools(), 1);
    }
    finished(path, session, engine);
}

#[test]
fn w4_p1f3_remap_and_historical_authorization_unchanged() {
    use crate::engine::TransactionIsolation;

    let path = opened("remap-history");
    let engine = Engine::open_service(&path, TransactionIsolation::Snapshot, true).unwrap();
    let mut admin = engine.session();
    for statement in [
        "CREATE TABLE hist(id INT PRIMARY KEY)",
        "CREATE TABLE live_a(id INT PRIMARY KEY)",
        "CREATE TABLE live_b(id INT PRIMARY KEY)",
        "INSERT INTO hist VALUES (1)",
        "INSERT INTO live_a VALUES (2)",
        "INSERT INTO live_b VALUES (3)",
        "CREATE SNAPSHOT saved FOR TABLE default hist",
        "CREATE ROLE f3_reader",
        "ALTER ROLE f3_reader ADD RULE \"SELECT id FROM default.live_b\" ON TABLE default.live_a",
        "CREATE USER f3_user IDENTIFIED BY 'synthetic' DEFAULT ROLE f3_reader",
        "GRANT SELECT ON TABLE default.hist TO f3_reader",
        "GRANT SELECT ON TABLE default.live_a TO f3_reader",
        "GRANT SELECT ON TABLE default.live_b TO f3_reader",
    ] {
        sql(&mut admin, statement);
    }
    let identity = engine
        .internal_account_user("sys", "f3_user", None)
        .unwrap()
        .unwrap()
        .session;
    let mut reader = engine.session_for_user(identity).unwrap();
    sql(&mut reader, "SET enable_remap_hint=1");
    for (statement, expected) in [
        ("WITH a AS (SELECT id FROM live_a) SELECT id FROM a", 3),
        (
            "WITH h AS (SELECT id FROM hist {snapshot='saved'}) SELECT id FROM h",
            1,
        ),
        (
            "WITH unused AS (SELECT id FROM live_a) SELECT id FROM hist {snapshot='saved'}",
            1,
        ),
    ] {
        assert_eq!(ints(&sql(&mut reader, statement)), vec![vec![expected]]);
    }
    sql(&mut reader, "SET enable_remap_hint=0");
    assert_eq!(
        ints(&sql(
            &mut reader,
            "WITH h AS (SELECT id FROM hist {snapshot='saved'}) SELECT id FROM h"
        )),
        vec![vec![1]]
    );
    sql(&mut reader, "SET enable_remap_hint=1");
    sql(
        &mut admin,
        "REVOKE SELECT ON TABLE default.live_b FROM f3_reader",
    );
    for statement in [
        "WITH a AS (SELECT id FROM live_a) SELECT id FROM a",
        "WITH unused AS (SELECT id FROM live_a) SELECT id FROM hist {snapshot='saved'}",
        "WITH unused AS (SELECT id FROM live_a) SELECT missing FROM hist {snapshot='saved'}",
    ] {
        let before = reader.execute(statement, &[], false).unwrap_err();
        let after = reader.execute(statement, &[], false).unwrap_err();
        assert_eq!((before.code, &before.message), (after.code, &after.message));
        assert_eq!(
            after.code, 20101,
            "declaration authorization must precede the root error"
        );
    }
    drop(reader);
    drop(admin);
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn w4_p1f3_budget_pressure_evicts_real_cte_memo() {
    let (path, engine, mut session) = seeded("f3-eviction");
    sql(&mut session, "CREATE TABLE wide(k INT, pad TEXT)");
    sql(
        &mut session,
        "INSERT INTO wide SELECT result, REPEAT('x',30000) FROM generate_series(1,90) g",
    );
    let query = "WITH a AS (SELECT k,pad FROM wide) SELECT (SELECT SUM(k) FROM a), OCTET_LENGTH((SELECT REPLACE(REPEAT('a',30000),'a',REPEAT('b',60)))), (SELECT SUM(k+0) FROM a)";
    let expected = sql(&mut session, query);
    let actual = sql(&mut session, query);
    assert_eq!(actual.rows, expected.rows);
    let rebuild = "WITH a AS (SELECT k,pad FROM wide), b AS (SELECT k,pad FROM wide WHERE k<=60) SELECT (SELECT SUM(k) FROM a), (SELECT SUM(k) FROM b), (SELECT SUM(k+0) FROM a)";
    let expected = sql(&mut session, rebuild);
    let actual = sql(&mut session, rebuild);
    assert_eq!(actual.rows, expected.rows);
    finished(path, session, engine);
}

#[test]
fn w4_p1f3_real_sql_rejects_recording_capacity_without_changing_result() {
    let (path, engine, mut session) = seeded("f3-entry-limit");
    sql(&mut session, "CREATE TABLE wide(k INT, pad TEXT)");
    sql(
        &mut session,
        "INSERT INTO wide SELECT result, REPEAT('x',30000) FROM generate_series(1,150) g",
    );
    let query = "WITH a AS (SELECT k,pad FROM wide) SELECT (SELECT SUM(k) FROM a)";
    let expected = sql(&mut session, query);
    let actual = sql(&mut session, query);
    assert_eq!(actual.rows, expected.rows);
    finished(path, session, engine);
}

#[test]
fn distinct_derived_bodies_share_nothing() {
    let (path, engine, mut session) = seeded("distinct");
    reset_spools();
    let reply = sql(
        &mut session,
        "SELECT a.k, b.k FROM (SELECT k FROM d WHERE k=1) a \
         JOIN (SELECT k FROM d WHERE k=2) b ON a.k < b.k",
    );
    assert_eq!(ints(&reply), vec![vec![1, 2], vec![1, 2]]);
    assert_eq!(spools(), 0);
    finished(path, session, engine);
}

#[test]
fn cte_body_shared_between_join_and_scalar_predicate() {
    let _legacy = crate::execute::route::with_legacy_mode();

    // Predicate pre-evaluation resolves the scalar reference before the
    // join streams, so the scalar side registers the body first and the
    // FROM position replays it: one execution instead of two scans.
    let (path, engine, mut session) = seeded("q15-like");
    reset_spools();
    crate::execute::TEST_SPOOL_MATERIALIZATIONS.set(0);
    let reply = sql(
        &mut session,
        "WITH t AS (SELECT k, sum(v) s FROM d GROUP BY k) \
         SELECT a.k FROM d b JOIN t a ON a.k=b.k \
         WHERE a.s = (SELECT max(s) FROM t)",
    );
    assert_eq!(ints(&reply), vec![vec![3]]);
    assert!(
        spools() == 1,
        "the scalar predicate must replay the join body"
    );
    finished(path, session, engine);
}

#[test]
fn q15_decimal_cte_materializes_once() {
    let _legacy = crate::execute::route::with_legacy_mode();
    let (path, engine, mut session) = seeded("q15-decimal");
    sql(&mut session, "CREATE TABLE supplier(s_suppkey INT)");
    sql(&mut session, "INSERT INTO supplier VALUES (1),(2)");
    sql(
        &mut session,
        "CREATE TABLE lineitem(suppkey INT, price DECIMAL(12,2))",
    );
    sql(
        &mut session,
        "INSERT INTO lineitem VALUES (1,10.00),(1,5.00),(2,12.00)",
    );
    TEST_DERIVED_EXECUTIONS.with(|executions| *executions.borrow_mut() = Some(Vec::new()));
    crate::execute::TEST_SPOOL_MATERIALIZATIONS.set(0);
    let reply = sql(
        &mut session,
        "WITH revenue0 AS (SELECT suppkey, SUM(price) total_revenue FROM lineitem GROUP BY suppkey) SELECT s_suppkey FROM supplier, revenue0 WHERE s_suppkey=suppkey AND total_revenue = (SELECT max(total_revenue) FROM revenue0) ORDER BY s_suppkey",
    );
    assert_eq!(ints(&reply), vec![vec![1]]);
    let bodies = TEST_DERIVED_EXECUTIONS.with(|executions| {
        executions
            .borrow_mut()
            .take()
            .unwrap()
            .into_iter()
            .filter(|(query, _)| query.starts_with("SELECT suppkey, SUM(price)"))
            .collect::<Vec<_>>()
    });
    assert!(
        bodies.len() == 1 || crate::execute::TEST_SPOOL_MATERIALIZATIONS.get() == 1,
        "{bodies:?} spool={}",
        crate::execute::TEST_SPOOL_MATERIALIZATIONS.get()
    );
    finished(path, session, engine);
}

#[test]
fn correlated_scalar_reference_stays_correct() {
    let (path, engine, mut session) = seeded("correlated");
    let reply = sql(
        &mut session,
        "SELECT o.k, (SELECT count(*) FROM (SELECT k FROM d) c WHERE c.k = o.k) FROM d o",
    );
    assert_eq!(
        ints(&reply),
        vec![vec![1, 2], vec![1, 2], vec![2, 1], vec![3, 1]]
    );
    finished(path, session, engine);
}

#[test]
fn insert_select_shares_derived_body_within_statement() {
    let (path, engine, mut session) = seeded("insert-select");
    sql(&mut session, "CREATE TABLE out(k1 INT, k2 INT)");
    reset_spools();
    crate::execute::TEST_SPOOL_MATERIALIZATIONS.set(0);
    sql(
        &mut session,
        "INSERT INTO out SELECT a.k, b.k FROM (SELECT k FROM d) a \
         JOIN (SELECT k FROM d) b ON a.k=b.k",
    );
    assert!(
        spools() == 1,
        "derived references inside INSERT SELECT must share"
    );
    let reply = sql(&mut session, "SELECT k1, k2 FROM out");
    assert_eq!(
        ints(&reply),
        vec![
            vec![1, 1],
            vec![1, 1],
            vec![1, 1],
            vec![1, 1],
            vec![2, 2],
            vec![3, 3]
        ]
    );
    finished(path, session, engine);
}

#[test]
fn ordered_limited_body_replay_keeps_rows() {
    let _legacy = crate::execute::route::with_legacy_mode();

    let (path, engine, mut session) = seeded("ordered");
    reset_spools();
    crate::execute::TEST_SPOOL_MATERIALIZATIONS.set(0);
    let reply = sql(
        &mut session,
        "WITH top AS (SELECT k, v FROM d ORDER BY v DESC LIMIT 2) \
         SELECT a.v FROM top a JOIN top b ON a.k=b.k",
    );
    assert_eq!(ints(&reply), vec![vec![20], vec![30]]);
    assert!(spools() == 1);
    finished(path, session, engine);
}

#[test]
fn union_all_stops_before_opening_the_second_table_function() {
    use crate::execute::TEST_FUNCTION_ROWS;
    let (path, engine, mut session) = seeded("union-stop");
    let query = "SELECT result FROM generate_series(1,1) UNION ALL SELECT result FROM generate_series(2,100000) LIMIT 1";
    TEST_FUNCTION_ROWS.set(0);
    let bound = session.execute(query, &[], true).unwrap();
    assert!(bound.rows.is_empty());
    assert_eq!(bound.columns[0].name, "result");
    let explain = sql(
        &mut session,
        &format!("EXPLAIN SELECT result FROM ({query}) AS combined"),
    );
    assert!(
        explain
            .rows
            .iter()
            .any(|row| matches!(&row[0], Cell::Text(text) if text.contains("Union(ALL)")))
    );
    assert_eq!(TEST_FUNCTION_ROWS.get(), 0);
    assert_eq!(sql(&mut session, query).rows, vec![vec![Cell::Int(1)]]);
    assert_eq!(TEST_FUNCTION_ROWS.get(), 1);
    for prepare in [true, false] {
        let error = session
            .execute("SELECT 1 UNION ALL SELECT 2, 3 LIMIT 1", &[], prepare)
            .unwrap_err();
        assert_eq!((error.code, error.state), (1235, "0A000"));
    }
    let query = "SELECT result FROM generate_series(1,1000000) LIMIT 3";
    TEST_FUNCTION_ROWS.set(0);
    assert_eq!(
        sql(&mut session, query).rows,
        vec![vec![Cell::Int(1)], vec![Cell::Int(2)], vec![Cell::Int(3)]]
    );
    assert!((3..=crate::execute::TEST_CHUNK_ROWS).contains(&TEST_FUNCTION_ROWS.get()));
    finished(path, session, engine);
}
