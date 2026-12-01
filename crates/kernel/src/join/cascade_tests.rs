use super::*;
use crate::engine::Engine;
use crate::exec_guard::{ExecutionKnobs, with_knobs};

#[test]
fn derived_join_does_not_consume_expression_subquery_cache() {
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
        [(0, 3, true), (0, 3, false)]
    );
    assert_eq!(EXTERNAL_JOIN_TRACE.with(|trace| trace.get()), 0);
    drop(session);
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn independent_in_subtree_build_after_leaf_overflow_and_spill() {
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
    // Other IN predicates and correlated grouped subqueries retain their
    // previous partition path when the subtree cannot be replayed safely.
    for sql in [
        "SELECT a.k,b.v,c.v FROM p1_a a JOIN p1_b b ON a.k=b.k JOIN p1_c c ON a.k=c.k WHERE a.k IN (SELECT k FROM p1_filter) ORDER BY a.k,b.v,c.v",
        "SELECT a.k,b.v,c.v FROM p1_a a JOIN p1_b b ON a.k=b.k JOIN p1_c c ON a.k=c.k WHERE a.k IN (SELECT f.k FROM p1_filter f WHERE f.k=a.k GROUP BY f.k HAVING SUM(f.v)>2) ORDER BY a.k,b.v,c.v",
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
            [(0, 3, true)],
            "{attempts:?}"
        );
        assert!(EXTERNAL_JOIN_TRACE.with(|trace| trace.get()) > 0);
    }
    TEST_JOIN_BUILD_LIMIT.with(|limit| limit.set(usize::MAX));
    drop(session);
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn complete_leaf_is_attempted_without_comparing_truncated_bytes() {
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
    for (sql, side) in [
        (
            "SELECT m.k FROM measured m JOIN sampled s ON m.k=s.k ORDER BY m.k",
            false,
        ),
        (
            "SELECT m.k FROM sampled s JOIN measured m ON m.k=s.k ORDER BY m.k",
            true,
        ),
    ] {
        BUILD_ATTEMPT_TRACE.with(|trace| trace.borrow_mut().clear());
        EXTERNAL_JOIN_TRACE.with(|trace| trace.set(0));
        let rows = session.execute(sql, &[], false).unwrap().rows;
        assert_eq!(rows.len(), 1000);
        assert_eq!(rows.first(), Some(&vec![Cell::Int(1)]));
        assert_eq!(rows.last(), Some(&vec![Cell::Int(1000)]));
        assert_eq!(
            BUILD_ATTEMPT_TRACE.with(|trace| trace.borrow().clone()),
            [(0, 2, side)]
        );
        assert_eq!(EXTERNAL_JOIN_TRACE.with(|trace| trace.get()), 0);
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
    let charge = hash_row_charge(&vec![Cell::Int(1)], &[0]);
    TEST_JOIN_BUILD_LIMIT.with(|limit| limit.set(charge * 1600));
    BUILD_ATTEMPT_TRACE.with(|trace| trace.borrow_mut().clear());
    EXTERNAL_JOIN_TRACE.with(|trace| trace.set(0));
    let actual = session.execute(sql, &[], false).unwrap().rows;
    assert_eq!(actual, expected);
    assert_eq!(
        BUILD_ATTEMPT_TRACE.with(|trace| trace.borrow().clone()),
        [(0, 2, true), (0, 2, false)]
    );
    assert_eq!(EXTERNAL_JOIN_TRACE.with(|trace| trace.get()), 0);
    let nested_sql = "SELECT l.k,r.k FROM retry_small l JOIN retry_dates d ON l.k=d.k JOIN retry_large r ON l.k=r.k WHERE d.day>=DATE '2019-01-01' ORDER BY l.k,r.k";
    TEST_JOIN_BUILD_LIMIT.with(|limit| limit.set(usize::MAX));
    let nested_expected = session.execute(nested_sql, &[], false).unwrap().rows;
    TEST_JOIN_BUILD_LIMIT.with(|limit| limit.set(charge * 1600));
    BUILD_ATTEMPT_TRACE.with(|trace| trace.borrow_mut().clear());
    let nested_actual = session.execute(nested_sql, &[], false).unwrap().rows;
    assert_eq!(nested_actual, nested_expected);
    let top_attempts = BUILD_ATTEMPT_TRACE.with(|trace| {
        trace
            .borrow()
            .iter()
            .copied()
            .filter(|(start, end, _)| (*start, *end) == (0, 3))
            .collect::<Vec<_>>()
    });
    assert_eq!(top_attempts, [(0, 3, true)]);
    let reverse_sql = "SELECT l.k,r.k FROM retry_large l JOIN retry_small r ON l.k=r.k WHERE l.k>0 ORDER BY l.k,r.k";
    TEST_JOIN_BUILD_LIMIT.with(|limit| limit.set(usize::MAX));
    let reverse_expected = session.execute(reverse_sql, &[], false).unwrap().rows;
    TEST_JOIN_BUILD_LIMIT.with(|limit| limit.set(charge * 1600));
    BUILD_ATTEMPT_TRACE.with(|trace| trace.borrow_mut().clear());
    EXTERNAL_JOIN_TRACE.with(|trace| trace.set(0));
    let reverse_actual = session.execute(reverse_sql, &[], false).unwrap().rows;
    assert_eq!(reverse_actual, reverse_expected);
    assert_eq!(
        BUILD_ATTEMPT_TRACE.with(|trace| trace.borrow().clone()),
        [(0, 2, false), (0, 2, true)]
    );
    assert_eq!(EXTERNAL_JOIN_TRACE.with(|trace| trace.get()), 0);
    TEST_JOIN_BUILD_LIMIT.with(|limit| limit.set(1));
    BUILD_ATTEMPT_TRACE.with(|trace| trace.borrow_mut().clear());
    EXTERNAL_JOIN_TRACE.with(|trace| trace.set(0));
    let spilled = session.execute(sql, &[], false).unwrap().rows;
    TEST_JOIN_BUILD_LIMIT.with(|limit| limit.set(usize::MAX));
    assert_eq!(spilled, expected);
    assert_eq!(
        BUILD_ATTEMPT_TRACE.with(|trace| trace.borrow().clone()),
        [(0, 2, true), (0, 2, false)]
    );
    assert_eq!(EXTERNAL_JOIN_TRACE.with(|trace| trace.get()), 1);

    // The legacy fixed-left retry is also used by write views, which do not
    // qualify for the new read-only replay path.
    session.execute("BEGIN", &[], false).unwrap();
    session
        .execute("INSERT INTO retry_large VALUES(3000)", &[], false)
        .unwrap();
    let write_sql = "SELECT l.k,r.k FROM retry_small l JOIN retry_large r ON l.k=r.k WHERE r.k>0 ORDER BY l.k,r.k";
    let write_expected = session.execute(write_sql, &[], false).unwrap().rows;
    TEST_JOIN_BUILD_LIMIT.with(|limit| limit.set(charge * 1600));
    BUILD_ATTEMPT_TRACE.with(|trace| trace.borrow_mut().clear());
    EXTERNAL_JOIN_TRACE.with(|trace| trace.set(0));
    let write_actual = session.execute(write_sql, &[], false).unwrap().rows;
    TEST_JOIN_BUILD_LIMIT.with(|limit| limit.set(usize::MAX));
    assert_eq!(write_actual, write_expected);
    assert_eq!(
        BUILD_ATTEMPT_TRACE.with(|trace| trace.borrow().clone()),
        [(0, 2, true), (0, 2, false)]
    );
    assert_eq!(EXTERNAL_JOIN_TRACE.with(|trace| trace.get()), 0);
    session.execute("ROLLBACK", &[], false).unwrap();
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
    // The existing estimated-small INNER subtree stays the build side, as in
    // the previously unpartitioned selective chain.
    TEST_JOIN_BUILD_LIMIT.with(|limit| limit.set(65536));
    BUILD_ATTEMPT_TRACE.with(|trace| trace.borrow_mut().clear());
    EXTERNAL_JOIN_TRACE.with(|trace| trace.set(0));
    assert_eq!(session.execute(sql, &[], false).unwrap().rows, expected);
    let resident = BUILD_ATTEMPT_TRACE.with(|trace| trace.borrow().clone());
    assert_eq!(
        resident
            .iter()
            .filter(|&&(start, end, _)| (start, end) == (0, 3))
            .copied()
            .collect::<Vec<_>>(),
        [(0, 3, false)],
        "{resident:?}"
    );
    assert_eq!(EXTERNAL_JOIN_TRACE.with(|trace| trace.get()), 0);
    TEST_JOIN_BUILD_LIMIT.with(|limit| limit.set(1));
    BUILD_ATTEMPT_TRACE.with(|trace| trace.borrow_mut().clear());
    EXTERNAL_JOIN_TRACE.with(|trace| trace.set(0));
    let actual = session.execute(sql, &[], false).unwrap().rows;
    TEST_JOIN_BUILD_LIMIT.with(|limit| limit.set(usize::MAX));
    assert_eq!(actual, expected);
    let attempts = BUILD_ATTEMPT_TRACE.with(|trace| trace.borrow().clone());
    assert_eq!(
        attempts
            .iter()
            .filter(|&&(start, end, _)| (start, end) == (0, 3))
            .count(),
        1,
        "{attempts:?}"
    );
    assert_eq!(
        attempts
            .iter()
            .filter(|&&(start, end, _)| (start, end) == (0, 2))
            .count(),
        2,
        "the child may retry its leaves but must execute only once: {attempts:?}"
    );
    assert_eq!(EXTERNAL_JOIN_TRACE.with(|trace| trace.get()), 2);
    // If the initial leaf overflows, the opposite subtree is not tried and
    // abandoned before partitioning: it is executed only once by the owner.
    let leaf_sql = "SELECT a.k FROM tree_a a JOIN tree_b b ON a.k=b.k JOIN tree_small c ON a.k=c.k ORDER BY a.k";
    let leaf_expected = session.execute(leaf_sql, &[], false).unwrap().rows;
    TEST_JOIN_BUILD_LIMIT.with(|limit| limit.set(1));
    BUILD_ATTEMPT_TRACE.with(|trace| trace.borrow_mut().clear());
    EXTERNAL_JOIN_TRACE.with(|trace| trace.set(0));
    let leaf_actual = session.execute(leaf_sql, &[], false).unwrap().rows;
    TEST_JOIN_BUILD_LIMIT.with(|limit| limit.set(usize::MAX));
    assert_eq!(leaf_actual, leaf_expected);
    let attempts = BUILD_ATTEMPT_TRACE.with(|trace| trace.borrow().clone());
    assert_eq!(
        attempts
            .iter()
            .filter(|&&(start, end, _)| (start, end) == (0, 3))
            .count(),
        1,
        "{attempts:?}"
    );
    assert_eq!(
        attempts
            .iter()
            .filter(|&&(start, end, _)| (start, end) == (0, 2))
            .count(),
        2,
        "{attempts:?}"
    );
    assert_eq!(EXTERNAL_JOIN_TRACE.with(|trace| trace.get()), 2);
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
    TEST_JOIN_BUILD_LIMIT.with(|limit| limit.set(1));
    BUILD_ATTEMPT_TRACE.with(|trace| trace.borrow_mut().clear());
    EXTERNAL_JOIN_TRACE.with(|trace| trace.set(0));
    let rows = session.execute("SELECT p.k FROM lookup_probe p JOIN lookup_target t ON p.k=t.k WHERE t.enabled=1 ORDER BY p.k", &[], false).unwrap().rows;
    TEST_JOIN_BUILD_LIMIT.with(|limit| limit.set(usize::MAX));
    assert_eq!(rows, vec![vec![Cell::Int(1)], vec![Cell::Int(1)]]);
    assert_eq!(
        BUILD_ATTEMPT_TRACE.with(|trace| trace.borrow().clone()),
        [(0, 2, true), (0, 2, false)]
    );
    assert_eq!(EXTERNAL_JOIN_TRACE.with(|trace| trace.get()), 0);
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
        TEST_JOIN_BUILD_LIMIT.with(|limit| limit.set(build_limit));
        CASCADE_CREATED_TRACE.with(|trace| trace.set(0));
        EXTERNAL_JOIN_TRACE.with(|trace| trace.set(0));
        EXTERNAL_PARTITION_TRACE.with(|trace| trace.borrow_mut().clear());
        RUNTIME_FILTER_TRACE.with(|trace| *trace.borrow_mut() = (0, 0, 0, 0));
        let rows = run(session, sql).rows;
        let trace = RUNTIME_FILTER_TRACE.with(|trace| *trace.borrow());
        let spills = EXTERNAL_JOIN_TRACE.with(|trace| trace.get());
        let cascades = CASCADE_CREATED_TRACE.with(|trace| trace.get());
        let partitions = EXTERNAL_PARTITION_TRACE.with(|trace| trace.borrow().clone());
        TEST_JOIN_BUILD_LIMIT.with(|limit| limit.set(usize::MAX));
        (rows, trace, spills, partitions, cascades)
    };
    let (expected, baseline, baseline_spills, baseline_partitions, _) =
        execute(&mut session, sql, true, 4096);
    let (actual, filtered, filtered_spills, filtered_partitions, created) =
        execute(&mut session, sql, false, 4096);
    let mut expected_rows = vec![vec![Cell::Int(7)]; 802];
    expected_rows.push(vec![Cell::Int(42)]);
    assert_eq!(expected, expected_rows);
    assert_eq!(actual, expected);
    assert_eq!(created, 1);
    assert_eq!(baseline_spills, 1);
    assert_eq!(filtered_spills, 1);
    assert_eq!(baseline_partitions.len(), 1);
    assert_eq!(filtered_partitions.len(), 1);
    let total = |p: (usize, usize, usize, usize)| (p.0 + p.1, p.2 + p.3);
    let baseline_input = total(baseline_partitions[0]);
    let filtered_input = total(filtered_partitions[0]);
    assert!(
        filtered_input.0 < baseline_input.0 && filtered_input.1 < baseline_input.1,
        "external input baseline={baseline_input:?}, filtered={filtered_input:?}"
    );
    assert!(
        filtered.1 > 0 && filtered.3 < baseline.3,
        "enabled={filtered:?}, disabled={baseline:?}"
    );
    println!(
        "external partition rows/bytes baseline={baseline_input:?} filtered={filtered_input:?}"
    );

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
    let (date_expected, _, _, date_baseline, _) = execute(&mut session, date_sql, true, 4096);
    let (date_actual, _, _, date_filtered, date_created) =
        execute(&mut session, date_sql, false, 4096);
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
    assert_eq!(date_created, 1);
    println!("DATE partitions baseline={date_baseline:?} filtered={date_filtered:?}");
    // The selective cascade may make the child build fit in memory. Add
    // duplicate matching target rows so the same shape also exercises spill.
    run(
        &mut session,
        "INSERT INTO cascade_fact SELECT 7,99 FROM generate_series(1,400) g",
    );
    let (spill_expected, _, _, spill_baseline, _) = execute(&mut session, date_sql, true, 4096);
    let (spill_actual, _, _, spill_filtered, spill_created) =
        execute(&mut session, date_sql, false, 4096);
    assert_eq!(spill_actual, spill_expected);
    assert_eq!(spill_created, 1);
    let total = |p: (usize, usize, usize, usize)| (p.0 + p.1, p.2 + p.3);
    assert_eq!(spill_baseline.len(), 1, "{spill_baseline:?}");
    assert_eq!(spill_filtered.len(), 1, "{spill_filtered:?}");
    assert!(total(spill_filtered[0]).0 < total(spill_baseline[0]).0);
    assert!(total(spill_filtered[0]).1 < total(spill_baseline[0]).1);
    println!("DATE spill partitions baseline={spill_baseline:?} filtered={spill_filtered:?}");
    let partition_files = || {
        let prefix = format!("mors-join-{}-", std::process::id());
        let mut names = std::fs::read_dir(std::env::temp_dir())
            .unwrap()
            .filter_map(|entry| entry.ok())
            .map(|entry| entry.file_name())
            .filter(|name| name.to_string_lossy().starts_with(&prefix))
            .collect::<Vec<_>>();
        names.sort();
        names
    };
    let before = partition_files();
    {
        let _guard = with_knobs(ExecutionKnobs {
            disable_batch_probe: true,
            ..Default::default()
        });
        TEST_JOIN_BUILD_LIMIT.with(|limit| limit.set(4096));
        external::FAILED_CASCADE_BYTES.with(|bytes| bytes.set(0));
        external::FAIL_CASCADE_PARTITION.with(|fail| fail.set(true));
        let error = session.execute(date_sql, &[], false).unwrap_err();
        assert!(error.message.contains("injected cascade partition failure"));
        assert!(external::FAILED_CASCADE_BYTES.with(|bytes| bytes.get()) > 0);
        TEST_JOIN_BUILD_LIMIT.with(|limit| limit.set(usize::MAX));
    }
    assert_eq!(partition_files(), before);
    assert_eq!(
        execute(&mut session, date_sql, false, 4096).0,
        spill_expected
    );
    run(&mut session, "DELETE FROM cascade_fact WHERE k=7 AND n=99");
    run(&mut session, "DELETE FROM cascade_keys WHERE k IN (8,9,10)");
    // Route the parent filter to the child's build side as well as its probe.
    let flipped = "SELECT f.k FROM cascade_fact f JOIN cascade_join j ON f.n=j.n JOIN cascade_keys d ON j.n=d.k ORDER BY f.k";
    let (expected, _, baseline_spills, _, _) = execute(&mut session, flipped, true, 4096);
    let (actual, _, _, _, created) = execute(&mut session, flipped, false, 4096);
    assert_eq!(actual, expected);
    assert!(baseline_spills > 0);
    assert_eq!(created, 1);
    for boundary in [
        "SELECT f.k FROM cascade_fact f JOIN cascade_join j ON f.n=j.n JOIN cascade_keys d ON f.k=d.k WHERE j.n>0 ORDER BY f.k",
        "SELECT f.k FROM cascade_fact f JOIN cascade_join j ON f.n=j.n JOIN cascade_keys d ON f.k=d.k WHERE f.k>0 AND j.d BETWEEN DATE '1995-01-01' AND DATE '1996-12-31' ORDER BY f.k",
        "SELECT f.k FROM cascade_fact f JOIN cascade_join j ON f.n=j.n JOIN cascade_keys d ON f.k=d.k WHERE j.d BETWEEN DATE '1995-01-01' AND DATE '1996-12-31' AND j.n>0 ORDER BY f.k",
        "SELECT f.k FROM cascade_fact f JOIN cascade_join j ON f.n=j.n AND f.n>0 JOIN cascade_keys d ON f.k=d.k ORDER BY f.k",
        "SELECT f.k FROM cascade_fact f JOIN cascade_join j ON f.n=j.n JOIN cascade_keys d ON f.k+0=d.k ORDER BY f.k",
        "SELECT f.k FROM cascade_fact f JOIN cascade_join j ON f.n=j.n LEFT JOIN cascade_keys d ON f.k=d.k ORDER BY f.k",
        "SELECT f.k FROM cascade_fact f JOIN cascade_join j ON f.n=j.n JOIN cascade_keys d ON f.k=d.k ORDER BY f.k LIMIT 1",
    ] {
        let (baseline, _, _, _, _) = execute(&mut session, boundary, true, 4096);
        let (actual, _, _, _, count) = execute(&mut session, boundary, false, 4096);
        assert_eq!(actual, baseline, "{boundary}");
        assert_eq!(count, 0, "{boundary}");
    }
    // Complete bounded statistics choose the small left key table before the
    // right subtree executes, allowing its filter to reach the subtree.
    let reverse = "SELECT f.k FROM cascade_keys d JOIN (cascade_fact f JOIN cascade_join j ON f.n=j.n) ON d.k=f.k ORDER BY f.k";
    BUILD_ATTEMPT_TRACE.with(|trace| trace.borrow_mut().clear());
    let (reverse_expected, _, _, _, _) = execute(&mut session, reverse, true, 4096);
    let root_attempts = || {
        BUILD_ATTEMPT_TRACE.with(|trace| {
            trace
                .borrow()
                .iter()
                .copied()
                .filter(|(start, end, _)| (*start, *end) == (0, 3))
                .collect::<Vec<_>>()
        })
    };
    assert_eq!(root_attempts(), [(0, 3, false)]);
    BUILD_ATTEMPT_TRACE.with(|trace| trace.borrow_mut().clear());
    let (reverse_actual, _, _, _, count) = execute(&mut session, reverse, false, 4096);
    assert_eq!(reverse_actual, reverse_expected);
    assert_eq!(root_attempts(), [(0, 3, false)]);
    assert_eq!(count, 1);
    let fallible = "SELECT f.k FROM cascade_fact f JOIN cascade_join j ON f.n=j.n JOIN cascade_keys d ON f.k=d.k WHERE j.d BETWEEN DATE '1995-01-01' AND DATE '1996-12-31' AND j.n+9223372036854775807>0";
    let error = |session: &mut crate::engine::Session, disabled| {
        let _guard = with_knobs(ExecutionKnobs {
            disable_runtime_filter: disabled,
            disable_batch_probe: true,
            ..Default::default()
        });
        CASCADE_CREATED_TRACE.with(|trace| trace.set(0));
        let result = session.execute(fallible, &[], false).unwrap_err();
        (result.code, CASCADE_CREATED_TRACE.with(|trace| trace.get()))
    };
    let baseline_error = error(&mut session, true);
    let actual_error = error(&mut session, false);
    assert_eq!(actual_error, baseline_error);
    assert_eq!(actual_error.1, 0);
    run(&mut session, "DELETE FROM cascade_keys");
    let (empty_baseline, _, _, _, _) = execute(&mut session, sql, true, 4096);
    let (empty_actual, _, _, _, count) = execute(&mut session, sql, false, 4096);
    assert!(empty_actual.is_empty());
    assert_eq!(empty_actual, empty_baseline);
    assert_eq!(count, 1);
    let (empty_date_baseline, _, _, _, _) = execute(&mut session, date_sql, true, 4096);
    let (empty_date_actual, _, _, _, _) = execute(&mut session, date_sql, false, 4096);
    assert_eq!(empty_date_actual, empty_date_baseline);
    assert!(empty_date_actual.is_empty());
    run(
        &mut session,
        "INSERT INTO cascade_keys SELECT result FROM generate_series(1,10001) g",
    );
    let (large_baseline, _, _, _, _) = execute(&mut session, sql, true, 8 * 1024 * 1024);
    HASH_BUILD_TRACE.with(|trace| trace.borrow_mut().clear());
    let (large_actual, _, _, _, count) = execute(&mut session, sql, false, 8 * 1024 * 1024);
    assert_eq!(large_actual, large_baseline);
    assert_eq!(large_actual.len(), 2000);
    assert!(HASH_BUILD_TRACE.with(|trace| {
        trace
            .borrow()
            .iter()
            .any(|(build, _)| build.len() == 1 && build[0] == "d")
    }));
    assert_eq!(count, 0, "a build above the distinct-key budget must PASS");
    session
        .cancel
        .store(true, std::sync::atomic::Ordering::Release);
    assert_eq!(session.execute(sql, &[], false).unwrap_err().code, 1317);
    session
        .cancel
        .store(false, std::sync::atomic::Ordering::Release);
    assert_eq!(run(&mut session, sql).rows, large_baseline);
    run(&mut session, "DELETE FROM cascade_join");
    let (empty_child_baseline, _, _, _, _) = execute(&mut session, date_sql, true, 4096);
    let (empty_child_actual, _, _, _, _) = execute(&mut session, date_sql, false, 4096);
    assert!(empty_child_actual.is_empty());
    assert_eq!(empty_child_actual, empty_child_baseline);
    drop(session);
    drop(engine);
    std::fs::remove_dir_all(&path).unwrap();
    std::fs::remove_dir_all(path.with_extension("date")).unwrap();
}

#[test]
fn cascade_keeps_row_primary_lookup_and_allows_column_scan() {
    for column in [false, true] {
        let path = std::env::temp_dir().join(format!(
            "mors-cascade-primary-{}-{column}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let engine = if column {
            Engine::open_column_candidate(&path).unwrap()
        } else {
            Engine::open(&path).unwrap()
        };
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
            TEST_JOIN_BUILD_LIMIT.with(|limit| limit.set(4096));
            CASCADE_CREATED_TRACE.with(|trace| trace.set(0));
            let rows = session.execute(sql, &[], false).unwrap().rows;
            let count = CASCADE_CREATED_TRACE.with(|trace| trace.get());
            TEST_JOIN_BUILD_LIMIT.with(|limit| limit.set(usize::MAX));
            (rows, count)
        };
        let (expected, _) = execute(&mut session, true);
        let (actual, count) = execute(&mut session, false);
        assert_eq!(actual, expected);
        assert_eq!(
            actual,
            vec![vec![Cell::Int(7)], vec![Cell::Int(7)], vec![Cell::Int(42)]]
        );
        assert_eq!(count, usize::from(column));
        drop(session);
        drop(engine);
        std::fs::remove_dir_all(path).unwrap();
    }
}
