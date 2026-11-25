use super::*;
use crate::engine::Engine;

#[test]
fn bounded_statistics_choose_runtime_filter_or_pass() {
    let path = std::env::temp_dir().join(format!(
        "mors-rf-cost-{}-{}",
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
    for sql in [
        "CREATE TABLE rf_cost_probe(k INT)",
        "CREATE TABLE rf_cost_build(k INT)",
        "INSERT INTO rf_cost_probe SELECT result FROM generate_series(1,100) g",
        "INSERT INTO rf_cost_build VALUES(7)",
    ] {
        run(&mut session, sql);
    }
    let sql = "SELECT p.k FROM rf_cost_probe p JOIN rf_cost_build b ON p.k=b.k";
    let explain = run(&mut session, &format!("EXPLAIN {sql}"));
    let text = explain
        .rows
        .iter()
        .filter_map(|row| match &row[0] {
            Cell::Text(s) => Some(s.as_str()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        text.contains("p.k=b.k")
            && text.contains("build-right: candidate (build=1.00, probe=100.00"),
        "{text}"
    );
    RUNTIME_FILTER_TRACE.with(|t| *t.borrow_mut() = (0, 0, 0, 0));
    assert_eq!(run(&mut session, sql).rows, vec![vec![Cell::Int(7)]]);
    assert_eq!(RUNTIME_FILTER_TRACE.with(|t| t.borrow().1), 1);
    run(
        &mut session,
        "INSERT INTO rf_cost_build SELECT result FROM generate_series(1,20) g",
    );
    let explain = run(&mut session, &format!("EXPLAIN {sql}"));
    let text = explain
        .rows
        .iter()
        .filter_map(|row| match &row[0] {
            Cell::Text(s) => Some(s.as_str()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        text.contains("build-right: pass (build=21.00, probe=100.00"),
        "{text}"
    );
    RUNTIME_FILTER_TRACE.with(|t| *t.borrow_mut() = (0, 0, 0, 0));
    assert_eq!(run(&mut session, sql).rows.len(), 21);
    assert_eq!(RUNTIME_FILTER_TRACE.with(|t| t.borrow().2), 1);
    println!("non-primary integer plan: 1/100 IN; 21/100 PASS; actual rows 1 and 21");
    drop(session);
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
#[cfg(feature = "rocks-sql")]
fn date_runtime_filter_prunes_blocks_and_preserves_join_semantics() {
    let path = std::env::temp_dir().join(format!(
        "mors-rf-date-{}-{}",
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
    for sql in [
        "CREATE TABLE rf_date_probe(k DATE, v INT)",
        "CREATE TABLE rf_date_build(k DATE, v INT)",
        "CREATE TABLE rf_date_dim(v INT)",
        "INSERT INTO rf_date_probe SELECT CAST('2020-01-01' AS DATE),result FROM generate_series(1,3000) g",
        "INSERT INTO rf_date_probe SELECT CAST('2030-01-01' AS DATE),result FROM generate_series(1,3000) g",
        "INSERT INTO rf_date_probe VALUES(NULL,7)",
        "INSERT INTO rf_date_build VALUES('2030-01-01',2998),('2030-01-01',2999),(NULL,0)",
        "INSERT INTO rf_date_dim VALUES(2998),(2999)",
    ] {
        run(&mut session, sql);
    }
    let sql = "SELECT p.v,b.v FROM rf_date_probe p JOIN rf_date_build b ON p.k=b.k AND p.v>b.v JOIN rf_date_dim d ON b.v=d.v";
    let explain = run(&mut session, &format!("EXPLAIN {sql}"));
    assert!(
        explain
            .rows
            .iter()
            .any(|row| matches!(&row[0], Cell::Text(line) if line.contains("Runtime Filter")))
    );
    RUNTIME_BLOCK_TRACE.with(|n| n.set(0));
    let rows = run(&mut session, sql).rows;
    assert_eq!(rows.len(), 3);
    assert!(rows.contains(&vec![Cell::Int(2999), Cell::Int(2998)]));
    assert!(rows.contains(&vec![Cell::Int(3000), Cell::Int(2998)]));
    assert!(rows.contains(&vec![Cell::Int(3000), Cell::Int(2999)]));
    let pruned = RUNTIME_BLOCK_TRACE.with(|n| n.get());
    assert!(pruned > 0, "no physical DATE blocks pruned");
    println!("date runtime filter blocks pruned={pruned}, rows={rows:?}");
    RUNTIME_BLOCK_TRACE.with(|n| n.set(0));
    let outer = run(
        &mut session,
        "SELECT COUNT(*) FROM rf_date_probe p LEFT JOIN rf_date_build b ON p.k=b.k",
    );
    assert_eq!(outer.rows, vec![vec![Cell::Int(9001)]]);
    assert_eq!(RUNTIME_BLOCK_TRACE.with(|n| n.get()), 0);
    run(&mut session, "BEGIN");
    run(
        &mut session,
        "INSERT INTO rf_date_build VALUES('2020-01-01',2999)",
    );
    assert_eq!(run(&mut session, sql).rows.len(), 4);
    run(&mut session, "ROLLBACK");
    assert_eq!(run(&mut session, sql).rows.len(), 3);
    run(&mut session, "BEGIN");
    run(&mut session, "DELETE FROM rf_date_build");
    run(
        &mut session,
        "INSERT INTO rf_date_build VALUES('2019-01-01',1),('2040-01-01',2),(NULL,3)",
    );
    let gap = "SELECT p.v FROM rf_date_probe p JOIN rf_date_build b ON p.k=b.k";
    assert!(run(&mut session, gap).rows.is_empty());
    run(&mut session, "DELETE FROM rf_date_build");
    run(&mut session, "INSERT INTO rf_date_build VALUES(NULL,3)");
    RUNTIME_FILTER_TRACE.with(|t| *t.borrow_mut() = (0, 0, 0, 0));
    assert!(run(&mut session, gap).rows.is_empty());
    assert_eq!(RUNTIME_FILTER_TRACE.with(|t| t.borrow().0), 1);
    run(&mut session, "ROLLBACK");
    drop(session);
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn signed_batch_probe_materializes_only_hits_and_falls_back() {
    let path = std::env::temp_dir().join(format!(
        "mors-batch-probe-{}-{}",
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
    for sql in [
        "CREATE TABLE bp_probe(k INT, payload INT)",
        "INSERT INTO bp_probe SELECT result,result FROM generate_series(0,2499,1) g",
        "INSERT INTO bp_probe VALUES(NULL,9)",
        "CREATE TABLE bp_build(k INT, flag INT)",
        "INSERT INTO bp_build VALUES(1,1),(1,1),(2,1),(NULL,1)",
        "CREATE TABLE bp_text(k INT, payload TEXT)",
        "INSERT INTO bp_text SELECT result,'abc' FROM generate_series(0,2499,1) g",
    ] {
        run(&mut session, sql);
    }
    let sql = "SELECT p.k FROM bp_probe p JOIN bp_build b ON p.k=b.k AND p.payload>b.flag WHERE b.flag=1 ORDER BY p.k";
    BATCH_PROBE_DISABLED.with(|disabled| disabled.set(true));
    crate::storage::ROW_DECODE_TRACE.with(|count| count.set(0));
    let baseline = run(&mut session, sql).rows;
    let baseline_decodes = crate::storage::ROW_DECODE_TRACE.with(|count| count.get());
    BATCH_PROBE_DISABLED.with(|disabled| disabled.set(false));
    crate::storage::ROW_DECODE_TRACE.with(|count| count.set(0));
    BATCH_PROBE_TRACE.with(|trace| *trace.borrow_mut() = (0, 0, 0));
    let actual = run(&mut session, sql).rows;
    let batch_decodes = crate::storage::ROW_DECODE_TRACE.with(|count| count.get());
    assert_eq!(actual, baseline);
    assert_eq!(actual, vec![vec![Cell::Int(2)]]);
    println!("row decode calls: baseline={baseline_decodes} batch={batch_decodes}");
    #[cfg(not(feature = "rocks-sql"))]
    assert!(baseline_decodes > batch_decodes + 2000);
    let trace = BATCH_PROBE_TRACE.with(|trace| *trace.borrow());
    println!(
        "signed batch: batches={} scanned={} materialized={}",
        trace.0, trace.1, trace.2
    );
    assert!(trace.0 >= 3);
    assert_eq!(trace.1, 2501);
    assert_eq!(trace.2, 2);

    BATCH_PROBE_TRACE.with(|trace| *trace.borrow_mut() = (0, 0, 0));
    assert_eq!(
        run(
            &mut session,
            "SELECT p.payload FROM bp_text p JOIN bp_build b ON p.k=b.k WHERE b.flag=1"
        )
        .rows,
        vec![vec![Cell::Text("abc".into())]; 3]
    );
    assert_eq!(BATCH_PROBE_TRACE.with(|trace| *trace.borrow()), (0, 0, 0));

    // Individual writes leave the Rocks row layout unsealed, as in an older
    // database without derived column blocks.
    run(&mut session, "CREATE TABLE bp_legacy(k INT, payload INT)");
    for value in 0..100 {
        run(
            &mut session,
            &format!("INSERT INTO bp_legacy VALUES({value},{value})"),
        );
    }
    BATCH_PROBE_TRACE.with(|trace| *trace.borrow_mut() = (0, 0, 0));
    assert_eq!(
        run(&mut session, "SELECT p.k FROM bp_legacy p JOIN bp_build b ON p.k=b.k AND p.payload>b.flag WHERE b.flag=1").rows,
        vec![vec![Cell::Int(2)]]
    );
    let legacy = BATCH_PROBE_TRACE.with(|trace| *trace.borrow());
    println!(
        "unsealed rows: batches={} scanned={} materialized={}",
        legacy.0, legacy.1, legacy.2
    );
    assert_eq!(legacy, (1, 100, 2));

    #[cfg(feature = "rocks-sql")]
    {
        let fields = (0..20)
            .map(|i| format!("v{i} INT"))
            .collect::<Vec<_>>()
            .join(",");
        let values = std::iter::repeat_n("result", 21)
            .collect::<Vec<_>>()
            .join(",");
        run(
            &mut session,
            &format!("CREATE TABLE bp_wide(k INT,{fields})"),
        );
        run(
            &mut session,
            &format!("INSERT INTO bp_wide SELECT {values} FROM generate_series(0,99,1) g"),
        );
        BATCH_PROBE_TRACE.with(|trace| *trace.borrow_mut() = (0, 0, 0));
        let rows = run(
            &mut session,
            "SELECT p.* FROM bp_wide p JOIN bp_build b ON p.k=b.k AND p.v0>b.flag WHERE b.flag=1",
        )
        .rows;
        assert_eq!(rows, vec![vec![Cell::Int(2); 21]]);
        assert_eq!(BATCH_PROBE_TRACE.with(|trace| *trace.borrow()), (0, 0, 0));
        println!("wide projection: scan allowance exceeds budget; used existing path");
    }

    // Write transactions retain the row path and see their own changes.
    run(&mut session, "BEGIN");
    run(&mut session, "INSERT INTO bp_build VALUES(3,1)");
    BATCH_PROBE_TRACE.with(|trace| *trace.borrow_mut() = (0, 0, 0));
    assert_eq!(
        run(&mut session, sql).rows,
        vec![vec![Cell::Int(2)], vec![Cell::Int(3)]]
    );
    assert_eq!(BATCH_PROBE_TRACE.with(|trace| *trace.borrow()), (0, 0, 0));
    run(&mut session, "ROLLBACK");
    assert_eq!(run(&mut session, sql).rows, vec![vec![Cell::Int(2)]]);

    BATCH_PROBE_TRACE.with(|trace| *trace.borrow_mut() = (0, 0, 0));
    assert_eq!(
        run(
            &mut session,
            "SELECT COUNT(*) FROM bp_probe p LEFT JOIN bp_build b ON p.k=b.k"
        )
        .rows,
        vec![vec![Cell::Int(2502)]]
    );
    assert_eq!(BATCH_PROBE_TRACE.with(|trace| *trace.borrow()), (0, 0, 0));
    drop(session);
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn sql_runtime_filter_drop_in_pass_and_outer() {
    let path = std::env::temp_dir().join(format!(
        "mors-runtime-filter-{}-{}",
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
    for sql in [
        "CREATE TABLE rf_probe(k INT, payload INT)",
        "INSERT INTO rf_probe SELECT result,result FROM generate_series(0,19999,1) g",
        "INSERT INTO rf_probe VALUES(NULL,42)",
        "CREATE TABLE rf_build(k INT, flag INT)",
        "INSERT INTO rf_build VALUES(1,1),(1,1),(2,1),(NULL,1)",
    ] {
        run(&mut session, sql);
    }
    let check = |session: &mut crate::engine::Session, sql: &str| {
        RUNTIME_FILTER_TRACE.with(|t| *t.borrow_mut() = (0, 0, 0, 0));
        let rows = run(session, sql).rows;
        let trace = RUNTIME_FILTER_TRACE.with(|t| *t.borrow());
        (rows, trace)
    };
    let (rows, trace) = check(
        &mut session,
        "SELECT p.k FROM rf_probe p JOIN rf_build b ON p.k=b.k WHERE b.flag=0",
    );
    assert!(rows.is_empty());
    assert_eq!(trace, (1, 0, 0, 0));
    println!("empty build: probe rows={}", trace.3);
    let (rows, trace) = check(
        &mut session,
        "SELECT p.k FROM rf_probe p JOIN rf_build b ON p.k=b.k AND p.payload>b.flag WHERE b.flag=1",
    );
    assert_eq!(rows, vec![vec![Cell::Int(2)]]);
    assert_eq!(trace, (0, 1, 0, 2));
    let (rows, trace) = check(
        &mut session,
        "SELECT p.k FROM rf_probe p JOIN rf_build b ON p.k=b.k WHERE b.flag=1",
    );
    assert_eq!(rows.len(), 3);
    assert_eq!(trace, (0, 1, 0, 2));
    println!(
        "duplicate/null build, key-only projection: probe rows={}",
        trace.3
    );
    let (rows, trace) = check(
        &mut session,
        "SELECT COUNT(*) FROM rf_probe p JOIN rf_build b ON p.k<b.k WHERE b.flag=1",
    );
    assert_eq!(rows, vec![vec![Cell::Int(4)]]);
    assert_eq!(trace, (0, 0, 0, 0));
    for sql in [
        "CREATE TABLE rf_decimal_probe(k DECIMAL(10,2))",
        "INSERT INTO rf_decimal_probe VALUES(1.00),(NULL)",
        "CREATE TABLE rf_decimal_build(k DECIMAL(10,2))",
        "INSERT INTO rf_decimal_build VALUES(1.00),(NULL)",
    ] {
        run(&mut session, sql);
    }
    let (rows, trace) = check(
        &mut session,
        "SELECT COUNT(*) FROM rf_decimal_probe p JOIN rf_decimal_build b ON p.k=b.k",
    );
    assert_eq!(rows, vec![vec![Cell::Int(1)]]);
    assert_eq!(trace, (0, 0, 0, 0));
    let (rows, trace) = check(
        &mut session,
        "SELECT COUNT(*) FROM rf_probe p LEFT JOIN rf_build b ON p.k=b.k AND b.flag=0",
    );
    assert_eq!(rows, vec![vec![Cell::Int(20001)]]);
    assert_eq!(trace.0 + trace.1, 0);
    run(&mut session, "DELETE FROM rf_build");
    run(&mut session, "INSERT INTO rf_build VALUES(NULL,1)");
    let (rows, trace) = check(
        &mut session,
        "SELECT p.k FROM rf_probe p JOIN rf_build b ON p.k=b.k WHERE b.flag=1",
    );
    assert!(rows.is_empty());
    assert_eq!(trace, (1, 0, 0, 0));
    run(&mut session, "DELETE FROM rf_build");
    run(
        &mut session,
        "INSERT INTO rf_build SELECT result,1 FROM generate_series(0,9999,1) g",
    );
    let (rows, trace) = check(
        &mut session,
        "SELECT COUNT(*) FROM rf_probe p JOIN rf_build b ON p.k=b.k WHERE b.flag=1",
    );
    assert_eq!(rows, vec![vec![Cell::Int(10000)]]);
    assert_eq!(trace, (0, 1, 0, 10000));
    println!("10000 unique keys: probe rows={}", trace.3);
    run(&mut session, "INSERT INTO rf_build VALUES(10000,1)");
    let (rows, trace) = check(
        &mut session,
        "SELECT COUNT(*) FROM rf_probe p JOIN rf_build b ON p.k=b.k WHERE b.flag=1",
    );
    assert_eq!(rows, vec![vec![Cell::Int(10001)]]);
    assert_eq!(trace, (0, 0, 1, 20001));
    println!("10001 unique keys: probe rows={}", trace.3);
    drop(session);
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}
