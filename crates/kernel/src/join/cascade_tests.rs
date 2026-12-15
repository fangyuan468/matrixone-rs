use super::*;

#[test]
fn grouped_integer_join_selects_column_spill_before_second_leaf() {
    let path = std::env::temp_dir().join(format!(
        "mors-build-spill-group-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let engine = Engine::open(&path).unwrap();
    let mut session = engine.session();
    for sql in [
        "CREATE TABLE spill_a(k INT)",
        "CREATE TABLE spill_b(k INT)",
        "INSERT INTO spill_a SELECT result FROM generate_series(1,1100) g",
        "INSERT INTO spill_b SELECT result FROM generate_series(1,1100) g",
    ] {
        session.execute(sql, &[], false).unwrap();
    }
    crate::execute::spill::TEST_FORCE_JOIN_SPILL_BYTES.set(Some(1024));
    crate::execute::route::LAST_ROUTE.set(None);
    crate::execute::route::LAST_STATS.set((0, 0, 0, 0));
    let rows = session
        .execute(
            "SELECT a.k, COUNT(*) FROM spill_a a JOIN spill_b b ON a.k=b.k GROUP BY a.k",
            &[],
            false,
        )
        .unwrap()
        .rows;
    crate::execute::spill::TEST_FORCE_JOIN_SPILL_BYTES.set(None);
    assert_eq!(rows.len(), 1100);
    assert_eq!(
        crate::execute::route::LAST_ROUTE.get(),
        Some(crate::execute::route::Mode::Vector)
    );
    assert!(crate::execute::route::LAST_STATS.get().0 > 0);
    drop(session);
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}
use crate::engine::Engine;
use crate::exec_guard::{ExecutionKnobs, with_knobs};

#[test]
fn truncated_cold_leaves_prefer_smaller_physical_input() {
    use crate::rocks::ReadableDatabase;
    use crate::storage::{column_layout, column_mvcc::CommitOutcome};
    let path = std::env::temp_dir().join(format!(
        "mors-cold-direction-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let engine = Engine::open(&path).unwrap();
    engine.stop_column_maintenance_for_test();
    let mut session = engine.session();
    for sql in [
        "CREATE TABLE cold_l(id INT PRIMARY KEY, d DATE)",
        "CREATE TABLE cold_r(id INT PRIMARY KEY, d DATE)",
        "INSERT INTO cold_l SELECT result,DATE '2020-01-01' FROM generate_series(1,1100) g",
        "INSERT INTO cold_r SELECT result,DATE '2020-01-01' FROM generate_series(1,2200) g",
    ] {
        session.execute(sql, &[], false).unwrap();
    }
    let db = engine.test_db();
    for table in ["default.cold_l", "default.cold_r"] {
        let snapshot = db.begin_read().unwrap();
        let view = View::Read(&snapshot, 0, None);
        let access = view.column_access();
        let schema = view.schema(table).unwrap();
        drop(access);
        drop(snapshot);
        let mut sealed = 0;
        let required = if table.ends_with("cold_l") { 5 } else { 9 };
        for _ in 0..100 {
            match column_layout::try_auto_seal_table(
                db,
                0,
                schema.id.unwrap(),
                &schema.primary,
                1,
                65536,
                column_layout::SealBudget {
                    max_rows: 5000,
                    max_bytes: 4 * 1024 * 1024,
                    max_blocks: 32,
                },
            )
            .unwrap()
            {
                Some(CommitOutcome::Committed(_)) => {
                    sealed += 1;
                    if sealed == required {
                        break;
                    }
                }
                None => std::thread::sleep(std::time::Duration::from_millis(10)),
                Some(CommitOutcome::Rejected(error) | CommitOutcome::Unknown(error)) => {
                    panic!("unexpected seal outcome: {error}")
                }
            }
        }
        assert_eq!(sealed, required);
    }
    let _guard = with_knobs(ExecutionKnobs {
        disable_batch_probe: true,
        disable_runtime_filter: true,
        ..Default::default()
    });
    crate::execute::route::LAST_ROUTE.set(None);
    let rows = session.execute("SELECT l.id FROM cold_l l JOIN cold_r r ON l.id=r.id WHERE l.d BETWEEN DATE '2019-01-01' AND DATE '2021-01-01' AND r.d>=DATE '2019-01-01' ORDER BY l.id", &[], false).unwrap().rows;
    assert_eq!(rows.len(), 1100);
    assert_eq!(
        crate::execute::route::LAST_ROUTE.get(),
        Some(crate::execute::route::Mode::Vector)
    );
    for sql in [
        "SELECT l.id FROM cold_l l JOIN cold_r r ON l.id=r.id LIMIT 1",
        "SELECT SUM(CAST(l.id AS DECIMAL(20,0))) FROM cold_l l JOIN cold_r r ON l.id=r.id",
    ] {
        crate::execute::route::LAST_ROUTE.set(None);
        session.execute(sql, &[], false).unwrap();
        assert_eq!(
            crate::execute::route::LAST_ROUTE.get(),
            Some(crate::execute::route::Mode::Vector),
            "{sql}"
        );
    }
    drop(session);
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn date_predicates_retry_unstarted_subtree_and_continue_spill() {
    let path = std::env::temp_dir().join(format!(
        "mors-date-retry-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let engine = Engine::open(&path).unwrap();
    let mut session = engine.session();
    for sql in [
        "CREATE TABLE date_a(k INT, d DATE)",
        "CREATE TABLE date_b(k INT)",
        "CREATE TABLE date_c(k INT)",
        "INSERT INTO date_a SELECT 1,DATE '2020-06-01' FROM generate_series(1,80) g",
        "INSERT INTO date_b VALUES (1)",
        "INSERT INTO date_c SELECT result FROM generate_series(1,1500) g",
    ] {
        session.execute(sql, &[], false).unwrap();
    }
    let _guard = with_knobs(ExecutionKnobs {
        disable_batch_probe: true,
        disable_runtime_filter: true,
        ..Default::default()
    });
    let sql = "SELECT a.k,b.k,c.k FROM date_a a JOIN date_b b ON a.k=b.k JOIN date_c c ON a.k=c.k WHERE a.d BETWEEN DATE '2019-12-31' + INTERVAL 1 DAY AND DATE '2021-01-01' - INTERVAL 1 DAY ORDER BY a.k,b.k,c.k";
    let expected = session.execute(sql, &[], false).unwrap().rows;
    assert_eq!(expected.len(), 80);
    // Hot-row counts build the 80-row side first. 65536 fits it; 2048
    // overflows and spills directly without retrying the 1500-row side.
    for spill_limit in [None, Some(2048)] {
        crate::execute::spill::TEST_FORCE_JOIN_SPILL_BYTES.set(spill_limit);
        crate::execute::route::LAST_ROUTE.set(None);
        crate::execute::route::LAST_STATS.set((0, 0, 0, 0));
        assert_eq!(session.execute(sql, &[], false).unwrap().rows, expected);
        assert_eq!(
            crate::execute::route::LAST_ROUTE.get(),
            Some(crate::execute::route::Mode::Vector)
        );
        if spill_limit.is_some() {
            assert!(crate::execute::route::LAST_STATS.get().0 > 0);
        }
    }
    crate::execute::spill::TEST_FORCE_JOIN_SPILL_BYTES.set(None);
    let dynamic = sql.replace("INTERVAL 1 DAY AND", "INTERVAL a.k DAY AND");
    assert_eq!(
        session.execute(&dynamic, &[], false).unwrap().rows,
        expected
    );
    let invalid = sql.replace(
        "DATE '2019-12-31' + INTERVAL 1 DAY",
        "DATE '9999-12-31' + INTERVAL 1 DAY",
    );
    assert!(
        session
            .execute(&invalid, &[], false)
            .unwrap()
            .rows
            .is_empty()
    );
    let limited = sql.replace(" ORDER BY a.k,b.k,c.k", " LIMIT 1");
    assert_eq!(session.execute(&limited, &[], false).unwrap().rows.len(), 1);
    drop(session);
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn routed_parent_filter_guides_truncated_leaf_build_in_both_directions() {
    let _legacy = crate::execute::route::with_legacy_mode();

    let path = std::env::temp_dir().join(format!(
        "mors-routed-build-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let engine = Engine::open(&path).unwrap();
    let mut session = engine.session();
    for sql in [
        "CREATE TABLE route_a(k INT, d DATE)",
        "CREATE TABLE route_b(k INT, d DATE)",
        "CREATE TABLE route_keys(k INT)",
        "CREATE TABLE route_small(k INT)",
        "INSERT INTO route_a SELECT result,DATE '2020-01-01' FROM generate_series(1,1100) g",
        "INSERT INTO route_b SELECT result,DATE '2020-01-01' FROM generate_series(1,1100) g",
        "INSERT INTO route_keys VALUES (7),(42)",
        "INSERT INTO route_small VALUES (7),(42)",
    ] {
        session.execute(sql, &[], false).unwrap();
    }
    for (sql, _expected_side) in [
        (
            "SELECT a.k,b.k FROM route_a a JOIN route_b b ON a.k=b.k JOIN route_keys c ON a.k=c.k WHERE b.d BETWEEN DATE '2019-01-01' AND DATE '2021-01-01' ORDER BY a.k,b.k",
            false,
        ),
        (
            "SELECT a.k,b.k FROM route_a a JOIN route_b b ON a.k=b.k JOIN route_keys c ON b.k=c.k WHERE a.d BETWEEN DATE '2019-01-01' AND DATE '2021-01-01' ORDER BY a.k,b.k",
            true,
        ),
    ] {
        let _guard = with_knobs(ExecutionKnobs {
            disable_batch_probe: true,
            ..Default::default()
        });
        let rows = session.execute(sql, &[], false).unwrap().rows;
        assert_eq!(
            rows,
            vec![
                vec![Cell::Int(7), Cell::Int(7)],
                vec![Cell::Int(42), Cell::Int(42)]
            ]
        );
    }
    let sql = "SELECT a.k,b.k FROM route_small a JOIN route_b b ON a.k=b.k JOIN route_keys c ON b.k=c.k ORDER BY a.k,b.k";
    assert_eq!(
        session.execute(sql, &[], false).unwrap().rows,
        vec![
            vec![Cell::Int(7), Cell::Int(7)],
            vec![Cell::Int(42), Cell::Int(42)]
        ]
    );
    for projection in [
        "COUNT(*)",
        "SUM(CAST(a.k AS UNSIGNED))",
        "SUM(CAST(a.k AS DOUBLE))",
    ] {
        let sql = format!(
            "SELECT {projection} FROM route_a a JOIN route_b b ON a.k=b.k JOIN route_keys c ON a.k=c.k WHERE b.d BETWEEN DATE '2019-01-01' AND DATE '2021-01-01' GROUP BY c.k ORDER BY c.k"
        );
        assert_eq!(session.execute(&sql, &[], false).unwrap().rows.len(), 2);
    }
    for sql in [
        "SELECT SUM(CAST(k AS DOUBLE)) FROM (SELECT a.k FROM route_a a JOIN route_b b ON a.k=b.k JOIN route_keys c ON a.k=c.k WHERE b.d BETWEEN DATE '2019-01-01' AND DATE '2021-01-01') d",
        "SELECT k, SUM(CAST(k AS DOUBLE)) FROM (SELECT a.k FROM route_a a JOIN route_b b ON a.k=b.k JOIN route_keys c ON a.k=c.k WHERE b.d BETWEEN DATE '2019-01-01' AND DATE '2021-01-01') d GROUP BY k",
    ] {
        session.execute(sql, &[], false).unwrap();
    }
    for sql in [
        "CREATE TABLE route_mixed(k INT, d DATE, v DECIMAL(38,0))",
        "CREATE TABLE route_three(k INT)",
        "INSERT INTO route_mixed VALUES (7,DATE '2020-01-01',99999999999999999999999999999999999999),(43,DATE '2020-01-01',-1),(42,DATE '2020-01-01',1)",
        "INSERT INTO route_mixed SELECT result+2000,DATE '2020-01-01',0 FROM generate_series(1,1100) g",
        "INSERT INTO route_three VALUES (7),(42),(43)",
    ] {
        session.execute(sql, &[], false).unwrap();
    }
    let inner = "SELECT CASE WHEN a.k=7 THEN CAST('99999999999999999999999999999999999999' AS DECIMAL(38,0)) WHEN a.k=42 THEN CAST(1 AS DECIMAL(38,0)) ELSE CAST(-1 AS DECIMAL(38,0)) END AS v FROM route_a a JOIN route_mixed b ON a.k=b.k JOIN route_three c ON a.k=c.k WHERE b.d BETWEEN DATE '2019-01-01' AND DATE '2021-01-01'";
    BUILD_ATTEMPT_TRACE.with(|trace| trace.borrow_mut().clear());
    let mut rows = session.execute(inner, &[], false).unwrap().rows;
    rows.sort_by(|a, b| format!("{a:?}").cmp(&format!("{b:?}")));
    let mut expected_inner = vec![
        vec![Cell::Decimal(
            "99999999999999999999999999999999999999".into(),
        )],
        vec![Cell::Decimal("-1".into())],
        vec![Cell::Decimal("1".into())],
    ];
    expected_inner.sort_by(|a, b| format!("{a:?}").cmp(&format!("{b:?}")));
    assert_eq!(rows, expected_inner);
    let error = session
        .execute(&format!("SELECT SUM(v) FROM ({inner}) d"), &[], false)
        .unwrap_err();
    assert_eq!(error.code, 20301, "{error:?}");
    assert!(error.message.contains("beyond the range"), "{error:?}");
    // The first UNION branch is free to reorder, but its materialization
    // must not be replayed into the order-sensitive SUM in the second branch.
    // Make route_a slightly larger than route_mixed (1103) so the unfiltered
    // join builds route_mixed and probes route_a in k order (7, 42, 43).
    session
        .execute(
            "INSERT INTO route_a SELECT result+5000,DATE '2020-01-01' FROM generate_series(1,10) g",
            &[],
            false,
        )
        .unwrap();
    BUILD_ATTEMPT_TRACE.with(|trace| trace.borrow_mut().clear());
    let mixed_inner =
        "SELECT b.v FROM route_a a JOIN route_mixed b ON a.k=b.k JOIN route_three c ON a.k=c.k";
    crate::engine::DERIVED_LOOKUPS.with(|trace| *trace.borrow_mut() = Some(Vec::new()));
    let mixed = format!("WITH t AS ({mixed_inner}) SELECT v FROM t UNION ALL SELECT SUM(v) FROM t");
    let error = session.execute(&mixed, &[], false).unwrap_err();
    assert_eq!(error.code, 20301, "{error:?}");
    let lookups = crate::engine::DERIVED_LOOKUPS.with(|trace| trace.borrow_mut().take().unwrap());
    let body_lookups: Vec<_> = lookups
        .iter()
        .filter(|(query, _, _, _)| query.starts_with("SELECT b.v FROM route_a"))
        .collect();
    assert!(
        body_lookups
            .iter()
            .any(|(_, constrained, hit, _)| !constrained && !hit),
        "{lookups:?}"
    );
    assert!(
        body_lookups
            .iter()
            .any(|(_, constrained, hit, unprotected_exists)| *constrained
                && !hit
                && *unprotected_exists),
        "{lookups:?}"
    );
    let attempts = BUILD_ATTEMPT_TRACE.with(|trace| trace.borrow().clone());
    assert!(
        attempts
            .iter()
            .any(|&(a, b, side)| (a, b, side) == (0, 2, false)),
        "{attempts:?}"
    );
    assert!(
        attempts
            .iter()
            .any(|&(a, b, side)| (a, b, side) == (0, 2, true)),
        "{attempts:?}"
    );
    session
        .execute("CREATE TABLE one_row(k INT)", &[], false)
        .unwrap();
    session
        .execute("INSERT INTO one_row VALUES (1)", &[], false)
        .unwrap();
    let error = session
        .execute(
            &format!("SELECT SUM(d.v) FROM ({inner}) d CROSS JOIN one_row"),
            &[],
            false,
        )
        .unwrap_err();
    assert_eq!(error.code, 20301, "{error:?}");
    let union = format!("{inner} UNION ALL SELECT CAST(0 AS DECIMAL(38,0)) LIMIT 2");
    assert_eq!(
        session.execute(&union, &[], false).unwrap().rows,
        vec![
            vec![Cell::Decimal(
                "99999999999999999999999999999999999999".into()
            )],
            vec![Cell::Decimal("1".into())]
        ]
    );
    let sql = "SELECT k, SUM(k) FROM (SELECT a.k FROM route_a a JOIN route_b b ON a.k=b.k JOIN route_keys c ON a.k=c.k) d GROUP BY k";
    assert_eq!(session.execute(sql, &[], false).unwrap().rows.len(), 2);
    let sql = "SELECT GROUP_CONCAT(a.k) FROM route_a a JOIN route_b b ON a.k=b.k JOIN route_keys c ON a.k=c.k WHERE b.d BETWEEN DATE '2019-01-01' AND DATE '2021-01-01'";
    session.execute(sql, &[], false).unwrap();
    drop(session);
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn derived_join_does_not_consume_expression_subquery_cache() {
    let _legacy = crate::execute::route::with_legacy_mode();

    let path = std::env::temp_dir().join(format!(
        "mors-join-subquery-capacity-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let engine = Engine::open(&path).unwrap();
    let mut session = engine.session();
    session
        .execute("CREATE TABLE a(k INT, padding TEXT)", &[], false)
        .unwrap();
    session
        .execute(
            "INSERT INTO a VALUES (1,'unused'),(100,'unused')",
            &[],
            false,
        )
        .unwrap();
    let predicates = (1..=16)
        .map(|n| format!("(SELECT {n}) > 0"))
        .collect::<Vec<_>>()
        .join(" AND ");
    let sql = format!(
        "SELECT a.k FROM a LEFT JOIN (SELECT 100 AS k) d ON a.k=d.k WHERE {predicates} ORDER BY a.k"
    );
    let rows = session.execute(&sql, &[], false).unwrap().rows;
    assert_eq!(rows, vec![vec![Cell::Int(1)], vec![Cell::Int(100)]]);
    drop(session);
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn truncated_leaf_retries_replayable_left_subtree_with_scalar_subquery() {
    let _legacy = crate::execute::route::with_legacy_mode();

    let path = std::env::temp_dir().join(format!(
        "mors-retry-scalar-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let engine = Engine::open(&path).unwrap();
    let mut session = engine.session();
    for sql in [
        "CREATE TABLE retry_a(k INT, v TEXT)",
        "CREATE TABLE retry_b(k INT)",
        "CREATE TABLE retry_c(k INT, v TEXT)",
        "INSERT INTO retry_b VALUES (1)",
    ] {
        session.execute(sql, &[], false).unwrap();
    }
    let value = "x".repeat(8192);
    for (table, count) in [("retry_a", 600), ("retry_c", 1100)] {
        let sql =
            format!("INSERT INTO {table} SELECT 1,'{value}' FROM generate_series(1,{count}) g");
        session.execute(&sql, &[], false).unwrap();
    }
    let _guard = with_knobs(ExecutionKnobs {
        disable_batch_probe: true,
        disable_runtime_filter: true,
        ..Default::default()
    });
    TEST_JOIN_BUILD_LIMIT.with(|limit| limit.set(8 * 1024 * 1024));
    BUILD_ATTEMPT_TRACE.with(|trace| trace.borrow_mut().clear());
    EXTERNAL_JOIN_TRACE.with(|trace| trace.set(0));
    let rows = session.execute("SELECT a.v,c.v,(SELECT 1) FROM retry_a a JOIN retry_b b ON a.k=b.k JOIN retry_c c ON a.k=c.k LIMIT 1", &[], false).unwrap().rows;
    TEST_JOIN_BUILD_LIMIT.with(|limit| limit.set(usize::MAX));
    assert_eq!(rows.len(), 1);
    assert_eq!(
        rows[0],
        vec![Cell::Text(value.clone()), Cell::Text(value), Cell::Int(1)]
    );
    let attempts = BUILD_ATTEMPT_TRACE.with(|trace| trace.borrow().clone());
    assert_eq!(
        attempts
            .iter()
            .copied()
            .filter(|&(start, end, _)| (start, end) == (0, 3))
            .collect::<Vec<_>>(),
        [(0, 3, false)],
        "{attempts:?}"
    );
    assert_eq!(EXTERNAL_JOIN_TRACE.with(|trace| trace.get()), 0);
    drop(session);
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn independent_in_subtree_build_after_leaf_overflow_and_spill() {
    let _legacy = crate::execute::route::with_legacy_mode();

    let path = std::env::temp_dir().join(format!(
        "mors-r21-p1-in-build-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let engine = Engine::open(&path).unwrap();
    let mut session = engine.session();
    for sql in [
        "CREATE TABLE p1_a(k INT)",
        "CREATE TABLE p1_b(k INT, v INT)",
        "CREATE TABLE p1_c(k INT, v INT)",
        "CREATE TABLE p1_filter(k INT, v INT)",
        "INSERT INTO p1_a VALUES (1),(2),(3),(4)",
        "INSERT INTO p1_b VALUES (1,10),(1,11),(2,20),(3,30),(4,40)",
        "INSERT INTO p1_c SELECT result,result*10 FROM generate_series(1,1500) g",
        "INSERT INTO p1_c VALUES (1,777),(NULL,999)",
        "INSERT INTO p1_filter VALUES (1,2),(1,3),(2,4),(3,1)",
    ] {
        session.execute(sql, &[], false).unwrap();
    }
    let _guard = with_knobs(ExecutionKnobs {
        disable_batch_probe: true,
        disable_runtime_filter: true,
        ..Default::default()
    });
    let sql = "SELECT a.k,b.v,c.v FROM p1_a a JOIN p1_b b ON a.k=b.k JOIN p1_c c ON a.k=c.k WHERE a.k IN (SELECT k FROM p1_filter GROUP BY k HAVING SUM(v)>2) ORDER BY a.k,b.v,c.v";
    TEST_JOIN_BUILD_LIMIT.with(|limit| limit.set(usize::MAX));
    let expected = session.execute(sql, &[], false).unwrap().rows;
    assert_eq!(
        expected,
        vec![
            vec![Cell::Int(1), Cell::Int(10), Cell::Int(10)],
            vec![Cell::Int(1), Cell::Int(10), Cell::Int(777)],
            vec![Cell::Int(1), Cell::Int(11), Cell::Int(10)],
            vec![Cell::Int(1), Cell::Int(11), Cell::Int(777)],
            vec![Cell::Int(2), Cell::Int(20), Cell::Int(20)],
        ]
    );
    for budget in [4096, 1] {
        TEST_JOIN_BUILD_LIMIT.with(|limit| limit.set(budget));
        BUILD_ATTEMPT_TRACE.with(|trace| trace.borrow_mut().clear());
        EXTERNAL_JOIN_TRACE.with(|trace| trace.set(0));
        let actual = session.execute(sql, &[], false).unwrap().rows;
        assert_eq!(actual, expected);
        let attempts = BUILD_ATTEMPT_TRACE.with(|trace| trace.borrow().clone());
        assert_eq!(
            attempts
                .iter()
                .filter(|&&(start, end, _)| (start, end) == (0, 3))
                .copied()
                .collect::<Vec<_>>(),
            [(0, 3, true), (0, 3, false)],
            "{attempts:?}"
        );
        assert_eq!(
            attempts
                .iter()
                .filter(|&&(start, end, _)| (start, end) == (0, 2))
                .count(),
            1,
            "child executed more than once: {attempts:?}"
        );
        if budget == 4096 {
            assert_eq!(EXTERNAL_JOIN_TRACE.with(|trace| trace.get()), 0);
        } else {
            assert!(EXTERNAL_JOIN_TRACE.with(|trace| trace.get()) > 0);
        }
    }
    let grouped = "SELECT a.k,b.v,c.v,SUM(c.v) FROM p1_a a JOIN p1_b b ON a.k=b.k JOIN p1_c c ON a.k=c.k WHERE a.k IN (SELECT k FROM p1_filter GROUP BY k HAVING SUM(v)>2) GROUP BY a.k,b.v,c.v ORDER BY a.k,b.v,c.v";
    TEST_JOIN_BUILD_LIMIT.with(|limit| limit.set(usize::MAX));
    let grouped_expected = session.execute(grouped, &[], false).unwrap().rows;
    assert_eq!(grouped_expected.len(), expected.len());
    TEST_JOIN_BUILD_LIMIT.with(|limit| limit.set(4096));
    BUILD_ATTEMPT_TRACE.with(|trace| trace.borrow_mut().clear());
    EXTERNAL_JOIN_TRACE.with(|trace| trace.set(0));
    let grouped_rows = session.execute(grouped, &[], false).unwrap().rows;
    assert_eq!(grouped_rows, grouped_expected);
    let attempts = BUILD_ATTEMPT_TRACE.with(|trace| trace.borrow().clone());
    assert_eq!(
        attempts
            .iter()
            .filter(|&&(start, end, _)| (start, end) == (0, 3))
            .copied()
            .collect::<Vec<_>>(),
        [(0, 3, true), (0, 3, false)],
        "{attempts:?}"
    );
    assert_eq!(EXTERNAL_JOIN_TRACE.with(|trace| trace.get()), 0);
    // Simple independent IN predicates are replayable and pick the 5-row
    // left side from column row hints; correlated grouped subqueries retain
    // their previous partition path when the subtree cannot be replayed safely.
    for (sql, expected_attempts, expected_spills) in [
        (
            "SELECT a.k,b.v,c.v FROM p1_a a JOIN p1_b b ON a.k=b.k JOIN p1_c c ON a.k=c.k WHERE a.k IN (SELECT k FROM p1_filter) ORDER BY a.k,b.v,c.v",
            vec![(0, 3, true)],
            1,
        ),
        (
            "SELECT a.k,b.v,c.v FROM p1_a a JOIN p1_b b ON a.k=b.k JOIN p1_c c ON a.k=c.k WHERE a.k IN (SELECT f.k FROM p1_filter f WHERE f.k=a.k GROUP BY f.k HAVING SUM(f.v)>2) ORDER BY a.k,b.v,c.v",
            vec![(0, 3, false)],
            0,
        ),
    ] {
        TEST_JOIN_BUILD_LIMIT.with(|limit| limit.set(usize::MAX));
        let expected = session.execute(sql, &[], false).unwrap().rows;
        TEST_JOIN_BUILD_LIMIT.with(|limit| limit.set(4096));
        BUILD_ATTEMPT_TRACE.with(|trace| trace.borrow_mut().clear());
        EXTERNAL_JOIN_TRACE.with(|trace| trace.set(0));
        let actual = session.execute(sql, &[], false).unwrap().rows;
        assert_eq!(actual, expected);
        let attempts = BUILD_ATTEMPT_TRACE.with(|trace| trace.borrow().clone());
        assert_eq!(
            attempts
                .iter()
                .filter(|&&(start, end, _)| (start, end) == (0, 3))
                .copied()
                .collect::<Vec<_>>(),
            expected_attempts,
            "{attempts:?}"
        );
        assert_eq!(
            EXTERNAL_JOIN_TRACE.with(|trace| trace.get()),
            expected_spills,
            "{attempts:?}"
        );
    }
    TEST_JOIN_BUILD_LIMIT.with(|limit| limit.set(usize::MAX));
    drop(session);
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn complete_leaf_is_attempted_without_comparing_truncated_bytes() {
    let _legacy = crate::execute::route::with_legacy_mode();

    let path = std::env::temp_dir().join(format!(
        "mors-r21-p1-complete-stats-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let engine = Engine::open(&path).unwrap();
    let mut session = engine.session();
    for sql in [
        "CREATE TABLE measured(k INT, payload TEXT)",
        "CREATE TABLE sampled(k INT)",
        "INSERT INTO sampled SELECT result FROM generate_series(1,1500) g",
    ] {
        session.execute(sql, &[], false).unwrap();
    }
    let insert = format!(
        "INSERT INTO measured SELECT result,'{}' FROM generate_series(1,1000) g",
        "x".repeat(1000)
    );
    session.execute(&insert, &[], false).unwrap();
    let _guard = with_knobs(ExecutionKnobs {
        disable_batch_probe: true,
        ..Default::default()
    });
    for sql in [
        "SELECT m.k FROM measured m JOIN sampled s ON m.k=s.k ORDER BY m.k",
        "SELECT m.k FROM sampled s JOIN measured m ON m.k=s.k ORDER BY m.k",
    ] {
        crate::execute::route::LAST_ROUTE.set(None);
        let rows = session.execute(sql, &[], false).unwrap().rows;
        assert_eq!(rows.len(), 1000);
        assert_eq!(rows.first(), Some(&vec![Cell::Int(1)]));
        assert_eq!(rows.last(), Some(&vec![Cell::Int(1000)]));
        assert_eq!(
            crate::execute::route::LAST_ROUTE.get(),
            Some(crate::execute::route::Mode::Vector)
        );
    }
    drop(session);
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn bounded_inner_build_retries_and_then_spills() {
    let path = std::env::temp_dir().join(format!(
        "mors-build-retry-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let engine = Engine::open(&path).unwrap();
    let mut session = engine.session();
    for sql in [
        "CREATE TABLE retry_small(k INT)",
        "CREATE TABLE retry_large(k INT)",
        "CREATE TABLE retry_dates(k INT, day DATE)",
        "INSERT INTO retry_small SELECT result FROM generate_series(1,1100) g",
        "INSERT INTO retry_large SELECT result FROM generate_series(1,2400) g",
        "INSERT INTO retry_dates SELECT result,DATE '2020-01-01' FROM generate_series(1,1100) g",
        "INSERT INTO retry_small VALUES(1),(NULL)",
        "INSERT INTO retry_large VALUES(1),(NULL)",
    ] {
        session.execute(sql, &[], false).unwrap();
    }
    let _guard = with_knobs(ExecutionKnobs {
        disable_batch_probe: true,
        ..Default::default()
    });
    let sql = "SELECT l.k,r.k FROM retry_small l JOIN retry_large r ON l.k=r.k ORDER BY l.k,r.k";
    let expected = session.execute(sql, &[], false).unwrap().rows;
    let nested_sql = "SELECT l.k,r.k FROM retry_small l JOIN retry_dates d ON l.k=d.k JOIN retry_large r ON l.k=r.k WHERE d.day>=DATE '2019-01-01' ORDER BY l.k,r.k";
    let nested_expected = session.execute(nested_sql, &[], false).unwrap().rows;
    assert_eq!(
        session.execute(nested_sql, &[], false).unwrap().rows,
        nested_expected
    );
    let reverse_sql = "SELECT l.k,r.k FROM retry_large l JOIN retry_small r ON l.k=r.k WHERE l.k>0 ORDER BY l.k,r.k";
    let reverse_expected = session.execute(reverse_sql, &[], false).unwrap().rows;
    crate::execute::spill::TEST_FORCE_JOIN_SPILL_BYTES.set(Some(1024));
    crate::execute::route::LAST_STATS.set((0, 0, 0, 0));
    let spilled = session.execute(sql, &[], false).unwrap().rows;
    crate::execute::spill::TEST_FORCE_JOIN_SPILL_BYTES.set(None);
    assert_eq!(spilled, expected);
    assert!(crate::execute::route::LAST_STATS.get().0 > 0);
    let date_sql = "SELECT d.k,l.k FROM retry_dates d JOIN retry_large l ON d.k=l.k WHERE d.day BETWEEN DATE '2019-01-01' AND DATE '2021-01-01' AND l.k>0 ORDER BY d.k,l.k";
    let date_expected = session.execute(date_sql, &[], false).unwrap().rows;
    crate::execute::spill::TEST_FORCE_JOIN_SPILL_BYTES.set(Some(1024));
    let date_actual = session.execute(date_sql, &[], false).unwrap().rows;
    crate::execute::spill::TEST_FORCE_JOIN_SPILL_BYTES.set(None);
    assert_eq!(date_actual, date_expected);

    session.execute("BEGIN", &[], false).unwrap();
    session
        .execute("INSERT INTO retry_large VALUES(3000)", &[], false)
        .unwrap();
    let write_sql = "SELECT l.k,r.k FROM retry_small l JOIN retry_large r ON l.k=r.k WHERE r.k>0 ORDER BY l.k,r.k";
    let write_expected = session.execute(write_sql, &[], false).unwrap().rows;
    crate::execute::spill::TEST_FORCE_JOIN_SPILL_BYTES.set(Some(1024));
    let write_actual = session.execute(write_sql, &[], false).unwrap().rows;
    crate::execute::spill::TEST_FORCE_JOIN_SPILL_BYTES.set(None);
    assert_eq!(write_actual, write_expected);
    session.execute("ROLLBACK", &[], false).unwrap();
    let _ = reverse_expected;
}

#[test]
fn overflowing_build_subtree_is_partitioned_without_reexecution() {
    let path = std::env::temp_dir().join(format!(
        "mors-build-subtree-spill-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let engine = Engine::open(&path).unwrap();
    let mut session = engine.session();
    for sql in [
        "CREATE TABLE tree_a(k INT)",
        "CREATE TABLE tree_b(k INT)",
        "CREATE TABLE tree_c(k INT)",
        "CREATE TABLE tree_small(k INT)",
        "INSERT INTO tree_a SELECT result FROM generate_series(1,40) g",
        "INSERT INTO tree_b SELECT result FROM generate_series(1,40) g",
        "INSERT INTO tree_c SELECT result FROM generate_series(1,200) g",
        "INSERT INTO tree_small SELECT result FROM generate_series(1,5) g",
        "INSERT INTO tree_a VALUES(1),(NULL)",
    ] {
        session.execute(sql, &[], false).unwrap();
    }
    let _guard = with_knobs(ExecutionKnobs {
        disable_batch_probe: true,
        disable_runtime_filter: true,
        ..Default::default()
    });
    let sql =
        "SELECT a.k FROM tree_a a JOIN tree_b b ON a.k=b.k JOIN tree_c c ON a.k=c.k ORDER BY a.k";
    let expected = session.execute(sql, &[], false).unwrap().rows;
    crate::execute::route::LAST_ROUTE.set(None);
    assert_eq!(session.execute(sql, &[], false).unwrap().rows, expected);
    assert_eq!(
        crate::execute::route::LAST_ROUTE.get(),
        Some(crate::execute::route::Mode::Vector)
    );
    crate::execute::spill::TEST_FORCE_JOIN_SPILL_BYTES.set(Some(64));
    crate::execute::route::LAST_STATS.set((0, 0, 0, 0));
    let actual = session.execute(sql, &[], false).unwrap().rows;
    crate::execute::spill::TEST_FORCE_JOIN_SPILL_BYTES.set(None);
    assert_eq!(actual, expected);
    assert!(crate::execute::route::LAST_STATS.get().0 > 0);
    let leaf_sql = "SELECT a.k FROM tree_a a JOIN tree_b b ON a.k=b.k JOIN tree_small c ON a.k=c.k ORDER BY a.k";
    let leaf_expected = session.execute(leaf_sql, &[], false).unwrap().rows;
    crate::execute::spill::TEST_FORCE_JOIN_SPILL_BYTES.set(Some(64));
    let leaf_actual = session.execute(leaf_sql, &[], false).unwrap().rows;
    crate::execute::spill::TEST_FORCE_JOIN_SPILL_BYTES.set(None);
    assert_eq!(leaf_actual, leaf_expected);
    drop(session);
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn legacy_retry_then_filtered_primary_fallback() {
    let path = std::env::temp_dir().join(format!(
        "mors-primary-retry-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let engine = Engine::open(&path).unwrap();
    let mut session = engine.session();
    for sql in [
        "CREATE TABLE lookup_probe(k INT)",
        "CREATE TABLE lookup_target(k INT PRIMARY KEY, enabled INT)",
        "INSERT INTO lookup_probe VALUES(1),(1),(2),(NULL)",
        "INSERT INTO lookup_target VALUES(1,1),(2,0)",
    ] {
        session.execute(sql, &[], false).unwrap();
    }
    let _guard = with_knobs(ExecutionKnobs {
        disable_batch_probe: true,
        ..Default::default()
    });
    crate::execute::route::LAST_ROUTE.set(None);
    let rows = session.execute("SELECT p.k FROM lookup_probe p JOIN lookup_target t ON p.k=t.k WHERE t.enabled=1 ORDER BY p.k", &[], false).unwrap().rows;
    assert_eq!(rows, vec![vec![Cell::Int(1)], vec![Cell::Int(1)]]);
    assert_eq!(
        crate::execute::route::LAST_ROUTE.get(),
        Some(crate::execute::route::Mode::Vector)
    );
}

#[test]
fn inner_cascade_filters_before_external_partition() {
    let path = std::env::temp_dir().join(format!(
        "mors-cascade-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let engine = Engine::open(&path).unwrap();
    let mut session = engine.session();
    let run = |session: &mut crate::engine::Session, sql: &str| {
        session
            .execute(sql, &[], false)
            .unwrap_or_else(|e| panic!("{sql}: {e:?}"))
    };
    let setup = [
        "CREATE TABLE cascade_fact(k INT, n INT)",
        "CREATE TABLE cascade_join(n INT, d DATE)",
        "CREATE TABLE cascade_keys(k INT)",
        "INSERT INTO cascade_fact SELECT result,result FROM generate_series(1,2000) g",
        "INSERT INTO cascade_join SELECT result, DATE '1995-01-01' FROM generate_series(1,2000) g",
        "INSERT INTO cascade_keys VALUES(7),(7),(42),(NULL)",
        "INSERT INTO cascade_fact VALUES(NULL,7)",
    ];
    for sql in setup {
        run(&mut session, sql);
    }
    // Keep the parent key build small, while both child build candidates
    // exceed the budget even after the cascade filters the fact side.
    run(
        &mut session,
        "INSERT INTO cascade_fact SELECT 7,99 FROM generate_series(1,400) g",
    );
    let sql = "SELECT f.k FROM cascade_fact f JOIN cascade_join j ON f.n=j.n JOIN cascade_keys d ON f.k=d.k ORDER BY f.k";
    let execute = |session: &mut crate::engine::Session, sql: &str, disabled, build_limit| {
        let _guard = with_knobs(ExecutionKnobs {
            disable_runtime_filter: disabled,
            disable_batch_probe: true,
            ..Default::default()
        });
        crate::execute::spill::TEST_FORCE_JOIN_SPILL_BYTES.set(Some(build_limit));
        crate::execute::route::LAST_ROUTE.set(None);
        crate::execute::route::LAST_STATS.set((0, 0, 0, 0));
        let rows = run(session, sql).rows;
        assert_eq!(
            crate::execute::route::LAST_ROUTE.get(),
            Some(crate::execute::route::Mode::Vector)
        );
        let stats = crate::execute::route::LAST_STATS.get();
        crate::execute::spill::TEST_FORCE_JOIN_SPILL_BYTES.set(None);
        (rows, stats)
    };
    let (expected, _) = execute(&mut session, sql, true, 4096);
    let (actual, stats) = execute(&mut session, sql, false, 4096);
    let mut expected_rows = vec![vec![Cell::Int(7)]; 802];
    expected_rows.push(vec![Cell::Int(42)]);
    assert_eq!(expected, expected_rows);
    assert_eq!(actual, expected);
    assert!(stats.0 > 0);

    // Do not let the first fixture's extra rows or tombstones affect the
    // planner decisions in the independent date and boundary fixtures.
    drop(session);
    drop(engine);
    let engine = Engine::open(&path.with_extension("date")).unwrap();
    let mut session = engine.session();
    for sql in setup {
        run(&mut session, sql);
    }
    run(
        &mut session,
        "UPDATE cascade_join SET d=DATE '1996-12-31' WHERE n=42",
    );
    run(
        &mut session,
        "UPDATE cascade_join SET d=DATE '1994-12-31' WHERE n=8",
    );
    run(&mut session, "UPDATE cascade_join SET d=NULL WHERE n=9");
    run(&mut session, "INSERT INTO cascade_keys VALUES(8),(9),(10)");
    let date_sql = "SELECT f.k FROM cascade_fact f JOIN cascade_join j ON f.n=j.n JOIN cascade_keys d ON f.k=d.k WHERE j.d BETWEEN DATE '1995-01-01' AND DATE '1996-12-31' ORDER BY f.k";
    let (date_expected, _) = execute(&mut session, date_sql, true, 4096);
    let (date_actual, _) = execute(&mut session, date_sql, false, 4096);
    assert_eq!(date_actual, date_expected);
    assert_eq!(
        date_actual,
        vec![
            vec![Cell::Int(7)],
            vec![Cell::Int(7)],
            vec![Cell::Int(10)],
            vec![Cell::Int(42)]
        ]
    );
    run(
        &mut session,
        "INSERT INTO cascade_fact SELECT 7,99 FROM generate_series(1,400) g",
    );
    let (spill_expected, _) = execute(&mut session, date_sql, true, 4096);
    let (spill_actual, spill_stats) = execute(&mut session, date_sql, false, 4096);
    assert_eq!(spill_actual, spill_expected);
    assert!(spill_stats.0 > 0);
    assert_eq!(execute(&mut session, date_sql, false, 4096).0, spill_expected);
    run(&mut session, "DELETE FROM cascade_fact WHERE k=7 AND n=99");
    run(&mut session, "DELETE FROM cascade_keys WHERE k IN (8,9,10)");
    let flipped = "SELECT f.k FROM cascade_fact f JOIN cascade_join j ON f.n=j.n JOIN cascade_keys d ON j.n=d.k ORDER BY f.k";
    let (expected, _) = execute(&mut session, flipped, true, 4096);
    let (actual, _) = execute(&mut session, flipped, false, 4096);
    assert_eq!(actual, expected);
    for boundary in [
        "SELECT f.k FROM cascade_fact f JOIN cascade_join j ON f.n=j.n JOIN cascade_keys d ON f.k=d.k WHERE j.n>0 ORDER BY f.k",
        "SELECT f.k FROM cascade_fact f JOIN cascade_join j ON f.n=j.n JOIN cascade_keys d ON f.k=d.k WHERE f.k>0 AND j.d BETWEEN DATE '1995-01-01' AND DATE '1996-12-31' ORDER BY f.k",
        "SELECT f.k FROM cascade_fact f JOIN cascade_join j ON f.n=j.n JOIN cascade_keys d ON f.k=d.k WHERE j.d BETWEEN DATE '1995-01-01' AND DATE '1996-12-31' AND j.n>0 ORDER BY f.k",
        "SELECT f.k FROM cascade_fact f JOIN cascade_join j ON f.n=j.n AND f.n>0 JOIN cascade_keys d ON f.k=d.k ORDER BY f.k",
        "SELECT f.k FROM cascade_fact f JOIN cascade_join j ON f.n=j.n JOIN cascade_keys d ON f.k+0=d.k ORDER BY f.k",
        "SELECT f.k FROM cascade_fact f JOIN cascade_join j ON f.n=j.n LEFT JOIN cascade_keys d ON f.k=d.k ORDER BY f.k",
        "SELECT f.k FROM cascade_fact f JOIN cascade_join j ON f.n=j.n JOIN cascade_keys d ON f.k=d.k ORDER BY f.k LIMIT 1",
    ] {
        let (baseline, _) = execute(&mut session, boundary, true, 4096);
        let (actual, _) = execute(&mut session, boundary, false, 4096);
        assert_eq!(actual, baseline, "{boundary}");
    }
    let reverse = "SELECT f.k FROM cascade_keys d JOIN (cascade_fact f JOIN cascade_join j ON f.n=j.n) ON d.k=f.k ORDER BY f.k";
    let (reverse_expected, _) = execute(&mut session, reverse, true, 4096);
    let (reverse_actual, _) = execute(&mut session, reverse, false, 4096);
    assert_eq!(reverse_actual, reverse_expected);
    let fallible = "SELECT f.k FROM cascade_fact f JOIN cascade_join j ON f.n=j.n JOIN cascade_keys d ON f.k=d.k WHERE j.d BETWEEN DATE '1995-01-01' AND DATE '1996-12-31' AND j.n+9223372036854775807>0";
    let error = |session: &mut crate::engine::Session, disabled| {
        let _guard = with_knobs(ExecutionKnobs {
            disable_runtime_filter: disabled,
            disable_batch_probe: true,
            ..Default::default()
        });
        session.execute(fallible, &[], false).unwrap_err().code
    };
    assert_eq!(error(&mut session, false), error(&mut session, true));
    run(&mut session, "DELETE FROM cascade_keys");
    let (empty_baseline, _) = execute(&mut session, sql, true, 4096);
    let (empty_actual, _) = execute(&mut session, sql, false, 4096);
    assert!(empty_actual.is_empty());
    assert_eq!(empty_actual, empty_baseline);
    let (empty_date_baseline, _) = execute(&mut session, date_sql, true, 4096);
    let (empty_date_actual, _) = execute(&mut session, date_sql, false, 4096);
    assert_eq!(empty_date_actual, empty_date_baseline);
    assert!(empty_date_actual.is_empty());
    run(
        &mut session,
        "INSERT INTO cascade_keys SELECT result FROM generate_series(1,10001) g",
    );
    // Keep the left join subtree larger than cascade_keys (10001) so the
    // planner still selects d as the build side and tests the distinct-key cap.
    run(
        &mut session,
        "INSERT INTO cascade_fact SELECT result+20000,result+20000 FROM generate_series(1,12000) g",
    );
    run(
        &mut session,
        "INSERT INTO cascade_join SELECT result+20000,DATE '1995-01-01' FROM generate_series(1,12000) g",
    );
    let (large_baseline, _) = execute(&mut session, sql, true, 8 * 1024 * 1024);
    let (large_actual, _) = execute(&mut session, sql, false, 8 * 1024 * 1024);
    assert_eq!(large_actual, large_baseline);
    assert_eq!(large_actual.len(), 2000);
    session
        .cancel
        .store(true, std::sync::atomic::Ordering::Release);
    assert_eq!(session.execute(sql, &[], false).unwrap_err().code, 1317);
    session
        .cancel
        .store(false, std::sync::atomic::Ordering::Release);
    assert_eq!(run(&mut session, sql).rows, large_baseline);
    run(&mut session, "DELETE FROM cascade_join");
    let (empty_child_baseline, _) = execute(&mut session, date_sql, true, 4096);
    let (empty_child_actual, _) = execute(&mut session, date_sql, false, 4096);
    assert!(empty_child_actual.is_empty());
    assert_eq!(empty_child_actual, empty_child_baseline);
    drop(session);
    drop(engine);
    std::fs::remove_dir_all(&path).unwrap();
    std::fs::remove_dir_all(path.with_extension("date")).unwrap();
}

#[test]
fn cascade_keeps_row_primary_lookup_and_allows_column_scan() {
    let path = std::env::temp_dir().join(format!(
        "mors-cascade-primary-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let engine = Engine::open(&path).unwrap();
    let mut session = engine.session();
    for sql in [
        "CREATE TABLE pc_fact(k INT, n INT)",
        "CREATE TABLE pc_join(n INT PRIMARY KEY, d DATE)",
        "CREATE TABLE pc_keys(k INT)",
        "INSERT INTO pc_fact SELECT result,result FROM generate_series(1,2000) g",
        "INSERT INTO pc_join SELECT result,DATE '1995-01-01' FROM generate_series(1,2000) g",
        "INSERT INTO pc_keys VALUES(7),(7),(42),(NULL)",
    ] {
        session.execute(sql, &[], false).unwrap();
    }
    let sql = "SELECT f.k FROM pc_fact f JOIN pc_join j ON f.n=j.n JOIN pc_keys d ON f.k=d.k WHERE j.d BETWEEN DATE '1995-01-01' AND DATE '1996-12-31' ORDER BY f.k";
    let execute = |session: &mut crate::engine::Session, disabled| {
        let _guard = with_knobs(ExecutionKnobs {
            disable_runtime_filter: disabled,
            disable_batch_probe: true,
            ..Default::default()
        });
        crate::execute::route::LAST_ROUTE.set(None);
        let rows = session.execute(sql, &[], false).unwrap().rows;
        assert_eq!(
            crate::execute::route::LAST_ROUTE.get(),
            Some(crate::execute::route::Mode::Vector)
        );
        rows
    };
    let expected = execute(&mut session, true);
    let actual = execute(&mut session, false);
    assert_eq!(actual, expected);
    assert_eq!(
        actual,
        vec![vec![Cell::Int(7)], vec![Cell::Int(7)], vec![Cell::Int(42)]]
    );
    drop(session);
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}
