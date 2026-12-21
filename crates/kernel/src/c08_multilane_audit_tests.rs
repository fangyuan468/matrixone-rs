//! C-08.2 measurement fixtures. They intentionally report the existing test-only
//! counters instead of changing production scheduling or operator algorithms.

use crate::batch::lease::Budget;
use crate::engine::{Engine, Session};
use crate::exec_guard::{reset_stats, snapshot_stats};
use crate::execute::route::{LAST_STATS, LAST_WORKERS_USED, TEST_PARENT_BUDGET};
use crate::execute::scheduler::CpuPool;
use crate::rocks::ReadableDatabase;
use crate::storage::{View, column_catalog, column_layout, column_mvcc::CommitOutcome};
use crate::types::{Cell, Reply};
use sha2::{Digest, Sha256};
use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Barrier, Mutex, mpsc};
use std::time::{Duration, Instant};

fn temp_path(prefix: &str) -> PathBuf {
    std::env::temp_dir().join(format!(
        "mors-c08-{prefix}-{}-{}",
        std::process::id(),
        Instant::now().elapsed().as_nanos()
    ))
}

fn sql(session: &mut Session, statement: &str) -> Reply {
    session
        .execute(statement, &[], false)
        .unwrap_or_else(|error| panic!("{statement}: {error:?}"))
}

fn result_hash(reply: &Reply) -> String {
    let mut digest = Sha256::new();
    digest.update(serde_json::to_vec(reply).unwrap());
    format!("{:x}", digest.finalize())
}

fn seal_blocks(engine: &Engine, table: &str, count: usize, max_rows: usize) -> usize {
    let db = engine.test_db();
    let snapshot = db.begin_read().unwrap();
    let view = View::Read(&snapshot, 0, None);
    let access = view.column_access();
    let schema = view.schema(table).unwrap();
    drop(access);
    drop(snapshot);
    for _ in 0..count {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            match column_layout::try_auto_seal_table(
                db,
                0,
                schema.id.unwrap(),
                &schema.primary,
                1,
                1,
                column_layout::SealBudget {
                    max_rows,
                    max_bytes: 16 * 1024 * 1024,
                    max_blocks: 1024,
                },
            )
            .unwrap()
            {
                Some(CommitOutcome::Committed(_)) => break,
                None => {
                    assert!(Instant::now() < deadline, "sealing {table} stayed busy")
                }
                Some(CommitOutcome::Rejected(error) | CommitOutcome::Unknown(error)) => {
                    panic!("sealing {table} failed: {error}")
                }
            }
        }
    }
    let snapshot = db.begin_read().unwrap();
    let view = View::Read(&snapshot, 0, None);
    let schema = view.schema(table).unwrap();
    column_catalog::catalog_snapshot(&snapshot, 0, schema.id.unwrap())
        .unwrap()
        .block_count
        .try_into()
        .unwrap()
}

fn seal_table(engine: &Engine, table: &str) {
    let db = engine.test_db();
    let snapshot = db.begin_read().unwrap();
    let view = View::Read(&snapshot, 0, None);
    let access = view.column_access();
    let schema = view.schema(table).unwrap();
    drop(access);
    drop(snapshot);
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        match column_layout::try_auto_seal_table(
            db,
            0,
            schema.id.unwrap(),
            &schema.primary,
            4,
            65_536,
            column_layout::SealBudget {
                max_rows: 1000,
                max_bytes: 1024 * 1024,
                max_blocks: 32,
            },
        )
        .unwrap()
        {
            Some(CommitOutcome::Committed(_)) => return,
            None => assert!(Instant::now() < deadline, "sealing {table} stayed busy"),
            Some(CommitOutcome::Rejected(error) | CommitOutcome::Unknown(error)) => {
                panic!("sealing {table} failed: {error}")
            }
        }
    }
}

fn measure(
    session: &mut Session,
    label: &str,
    statement: &str,
    force_join_spill: Option<usize>,
    force_sort_memory: Option<usize>,
) -> Reply {
    crate::execute::spill::TEST_FORCE_JOIN_SPILL_BYTES.set(force_join_spill);
    crate::sort::TEST_SORT_MEMORY.with(|cell| cell.set(force_sort_memory.unwrap_or(0)));
    crate::sort::TEST_SORT_SPILLED.with(|cell| cell.set(false));
    LAST_STATS.set((0, 0, 0, 0));
    LAST_WORKERS_USED.set(0);
    CpuPool::shared().reset_max_active_for_test();
    reset_stats();
    let parent = Budget::new(512 * 1024 * 1024);
    TEST_PARENT_BUDGET.with(|slot| *slot.borrow_mut() = Some(parent.clone()));
    let cache_before = crate::storage::column_objects::cache_metrics_for_test();
    let wait_before = CpuPool::shared().wait_stats_for_test();
    let started = Instant::now();
    let reply = session
        .execute(statement, &[], false)
        .unwrap_or_else(|error| panic!("{label}: {error:?}"));
    let elapsed = started.elapsed();
    let stats = snapshot_stats();
    let (spill_partitions, spill_bytes, runtime_filters, rf_pruned_rows) = LAST_STATS.get();
    let workers = LAST_WORKERS_USED.get();
    let cache_after = crate::storage::column_objects::cache_metrics_for_test();
    let wait_after = CpuPool::shared().wait_stats_for_test();
    let cache_delta = (
        cache_after.0.saturating_sub(cache_before.0),
        cache_after.1.saturating_sub(cache_before.1),
        cache_after.2.saturating_sub(cache_before.2),
        cache_after.3.saturating_sub(cache_before.3),
        cache_after.4.saturating_sub(cache_before.4),
    );
    let wait_delta = (
        wait_after.0.saturating_sub(wait_before.0),
        wait_after.1.saturating_sub(wait_before.1),
    );
    TEST_PARENT_BUDGET.with(|slot| *slot.borrow_mut() = None);
    crate::execute::route::TEST_QUERY_BUDGET.with(|slot| *slot.borrow_mut() = None);
    crate::execute::spill::TEST_FORCE_JOIN_SPILL_BYTES.set(None);
    crate::sort::TEST_SORT_MEMORY.with(|cell| cell.set(0));
    println!(
        "C08_METRIC label={label} requested_workers={} effective_workers={} wall_ns={} rows={} result_sha256={} workers_used={workers} max_active_permits={} active_permits={} budget_peak={} budget_used={} spill_partitions={spill_partitions} spill_bytes={spill_bytes} runtime_filters={runtime_filters} rf_pruned_rows={rf_pruned_rows} sort_spilled={} object_cache_delta={:?} cpu_wait_delta={:?} subquery_builds={} dependent_plans={} subquery_probes={} batch_exists_rows={} batch_mark_rows={}",
        std::env::var("MORS_PARALLEL_WORKERS").unwrap_or_else(|_| "unset".into()),
        CpuPool::shared().limit(),
        elapsed.as_nanos(),
        reply.rows.len(),
        result_hash(&reply),
        CpuPool::shared().max_active_for_test(),
        CpuPool::shared().active_for_test(),
        parent.peak(),
        parent.used(),
        crate::sort::TEST_SORT_SPILLED.with(std::cell::Cell::get),
        cache_delta,
        wait_delta,
        stats.vector_subquery_builds,
        stats.dependent_subquery_plans,
        stats.subquery_probes,
        stats.batch_exists_rows,
        stats.batch_mark_rows,
    );
    assert_eq!(parent.used(), 0, "{label}: query budget was not returned");
    reply
}

#[test]
fn c08_multilane_audit_scenarios() {
    if std::thread::available_parallelism().unwrap().get() < 2 {
        eprintln!("C08 audit requires at least two host CPUs");
        return;
    }
    let path = temp_path("scenarios");
    let engine = Engine::open(&path).unwrap();
    engine.stop_column_maintenance_for_test();
    let mut session = engine.session();
    for statement in [
        "CREATE TABLE audit_cold(id INT PRIMARY KEY, k INT, v INT)",
        "CREATE TABLE audit_build(k INT, v INT)",
        "CREATE TABLE audit_probe(k INT, v INT)",
        "CREATE TABLE audit_sort(id INT, k INT)",
        "CREATE TABLE audit_outer(id INT, k INT, x INT)",
        "CREATE TABLE audit_inner(k INT, v INT)",
        "INSERT INTO audit_cold SELECT result, CASE WHEN result % 19 = 0 THEN NULL ELSE result % 251 END, result FROM generate_series(1,12000) g",
        "INSERT INTO audit_build SELECT CASE WHEN result % 37 = 0 THEN NULL ELSE result % 200 END, result FROM generate_series(1,2500) g",
        "INSERT INTO audit_probe SELECT CASE WHEN result % 41 = 0 THEN NULL ELSE result % 200 END, result FROM generate_series(1,2500) g",
        "INSERT INTO audit_sort SELECT result, CASE WHEN result % 17 = 0 THEN NULL ELSE result % 13 END FROM generate_series(1,12000) g",
        "INSERT INTO audit_outer SELECT result, CASE WHEN result % 23 = 0 THEN NULL ELSE result % 300 END, result % 11 FROM generate_series(1,3000) g",
        "INSERT INTO audit_inner SELECT CASE WHEN result % 29 = 0 THEN NULL ELSE result % 300 END, result % 7 FROM generate_series(1,900) g",
    ] {
        sql(&mut session, statement);
    }
    let cold_blocks = seal_blocks(&engine, "default.audit_cold", 8, 1000);
    println!(
        "C08_FIXTURE requested_workers={} effective_workers={} cold_blocks={cold_blocks} cold_rows=12000 build_rows=2500 probe_rows=2500 sort_rows=12000 outer_rows=3000 inner_rows=900",
        std::env::var("MORS_PARALLEL_WORKERS").unwrap_or_else(|_| "unset".into()),
        CpuPool::shared().limit(),
    );

    let cold = measure(
        &mut session,
        "cold_scan_aggregate",
        "SELECT COUNT(*), SUM(v) FROM audit_cold WHERE k >= 0",
        None,
        None,
    );
    assert_eq!(cold.rows, vec![vec![Cell::Int(11369), Cell::Int(68217476)]]);

    let join_sql =
        "SELECT p.k, b.v FROM audit_probe p JOIN audit_build b ON p.k=b.k ORDER BY p.k, b.v";
    let join_normal = measure(&mut session, "hash_join_memory", join_sql, None, None);
    let join_spilled = measure(
        &mut session,
        "hash_join_forced_spill",
        join_sql,
        Some(4096),
        None,
    );
    assert_eq!(join_normal.rows, join_spilled.rows);
    assert!(!join_normal.rows.is_empty());

    let sort_sql = "SELECT id, k FROM audit_sort ORDER BY k, id";
    let sort_normal = measure(&mut session, "order_by_memory", sort_sql, None, None);
    let sort_spilled = measure(
        &mut session,
        "order_by_forced_spill",
        sort_sql,
        None,
        Some(64 * 1024),
    );
    assert_eq!(sort_normal.rows, sort_spilled.rows);
    let page = measure(
        &mut session,
        "order_by_limit_offset",
        "SELECT id, k FROM audit_sort ORDER BY k, id LIMIT 20 OFFSET 30",
        None,
        Some(64 * 1024),
    );
    assert_eq!(page.rows, sort_normal.rows[30..50]);

    let exists = measure(
        &mut session,
        "correlated_exists",
        "SELECT o.id FROM audit_outer o WHERE EXISTS (SELECT 1 FROM audit_inner i WHERE i.k=o.k AND i.v>o.x) ORDER BY o.id",
        None,
        None,
    );
    let in_rows = measure(
        &mut session,
        "correlated_in",
        "SELECT o.id FROM audit_outer o WHERE o.k IN (SELECT i.k FROM audit_inner i WHERE i.v>o.x) ORDER BY o.id",
        None,
        None,
    );
    let scalar = measure(
        &mut session,
        "correlated_scalar",
        "SELECT o.id, (SELECT MAX(i.v) FROM audit_inner i WHERE i.k=o.k) FROM audit_outer o ORDER BY o.id",
        None,
        None,
    );
    assert!(!exists.rows.is_empty());
    assert_eq!(exists.rows.len(), in_rows.rows.len());
    assert_eq!(scalar.rows.len(), 3000);

    let insufficient = Budget::new(0);
    TEST_PARENT_BUDGET.with(|slot| *slot.borrow_mut() = Some(insufficient.clone()));
    let error = session
        .execute("SELECT SUM(v) FROM audit_cold", &[], false)
        .unwrap_err();
    TEST_PARENT_BUDGET.with(|slot| *slot.borrow_mut() = None);
    assert_eq!(error.code, 1037);
    println!(
        "C08_FAULT budget_insufficient code={} parent_used={}",
        error.code,
        insufficient.used()
    );

    session.cancel.store(true, Ordering::Release);
    let error = session
        .execute("SELECT SUM(v) FROM audit_cold", &[], false)
        .unwrap_err();
    session.cancel.store(false, Ordering::Release);
    assert_eq!(error.code, 1317);
    println!("C08_FAULT cancelled code={} reexecute=begin", error.code);
    let recovered = measure(
        &mut session,
        "cancel_reexecute",
        "SELECT COUNT(*) FROM audit_cold",
        None,
        None,
    );
    assert_eq!(recovered.rows, vec![vec![Cell::Int(12000)]]);

    drop(session);
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn c08_multilane_concurrent_fairness() {
    if std::thread::available_parallelism().unwrap().get() < 2 {
        eprintln!("C08 fairness requires at least two host CPUs");
        return;
    }
    let path = temp_path("fairness");
    let engine = Engine::open(&path).unwrap();
    engine.stop_column_maintenance_for_test();
    let mut setup = engine.session();
    sql(
        &mut setup,
        "CREATE TABLE fairness(id INT PRIMARY KEY, v INT)",
    );
    for start in (1..=20000).step_by(1000) {
        sql(
            &mut setup,
            &format!(
                "INSERT INTO fairness SELECT result, result FROM generate_series({start},{}) g",
                start + 999
            ),
        );
    }
    drop(setup);
    seal_table(&engine, "default.fairness");
    let cold_blocks = seal_blocks(&engine, "default.fairness", 0, 1000);

    for concurrency in [2usize, 4] {
        let before = CpuPool::shared().wait_stats_for_test();
        let barrier = Arc::new(Barrier::new(concurrency + 1));
        let cancel_slot = Arc::new(Mutex::new(None));
        let (started_tx, started_rx) = mpsc::channel();
        let mut handles = Vec::new();
        for index in 0..concurrency {
            let engine = Arc::clone(&engine);
            let barrier = Arc::clone(&barrier);
            let cancel_slot = Arc::clone(&cancel_slot);
            let started_tx = started_tx.clone();
            handles.push(std::thread::spawn(move || {
                let mut session = engine.session();
                if index == 0 {
                    *cancel_slot.lock().unwrap() = Some(session.cancel.clone());
                }
                barrier.wait();
                let start = Instant::now();
                let _ = started_tx.send(index);
                let result = session.execute(
                    "SELECT id, SUM(v) FROM fairness GROUP BY id ORDER BY id",
                    &[],
                    false,
                );
                let elapsed = start.elapsed();
                let (rows, code) = match result {
                    Ok(reply) => (Some(reply.rows.len()), None),
                    Err(error) => (None, Some(error.code)),
                };
                (index, elapsed, rows, code)
            }));
        }
        barrier.wait();
        started_rx.recv_timeout(Duration::from_secs(5)).unwrap();
        if let Some(cancel) = cancel_slot.lock().unwrap().clone() {
            cancel.store(true, Ordering::Release);
            engine.cancel(&cancel);
        }
        let mut results = Vec::new();
        for handle in handles {
            results.push(handle.join().unwrap());
        }
        let after = CpuPool::shared().wait_stats_for_test();
        println!(
            "C08_FAIRNESS concurrency={concurrency} effective_workers={} cold_blocks={cold_blocks} results={results:?} cpu_wait_delta=({}, {}) active_permits={}",
            CpuPool::shared().limit(),
            after.0.saturating_sub(before.0),
            after.1.saturating_sub(before.1),
            CpuPool::shared().active_for_test(),
        );
        assert!(
            results
                .iter()
                .any(|(index, _, _, code)| *index == 0 && *code == Some(1317))
        );
        assert!(
            results
                .iter()
                .filter(|(index, _, _, _)| *index != 0)
                .all(|(_, _, rows, code)| code.is_none() && rows == &Some(20000))
        );
    }
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}
