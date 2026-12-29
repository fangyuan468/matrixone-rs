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
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::any::Any;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Barrier, Mutex, mpsc};
use std::time::{Duration, Instant};

#[derive(Clone, Copy)]
enum GateKind {
    HashJoinBuild,
    SortRun,
    CandidateRead,
}

#[derive(Clone, Copy)]
struct GateSignal {
    index: usize,
    entered_seq: usize,
    started: Instant,
    entered: Instant,
}

#[derive(Clone, Copy)]
struct LaunchSignal {
    index: usize,
    launch_seq: usize,
    started: Instant,
    launched: Instant,
}

struct GateRecorder {
    entered: mpsc::Sender<GateSignal>,
    sequence: Arc<AtomicUsize>,
}

fn panic_payload(payload: Box<dyn Any + Send>) -> String {
    if let Some(message) = payload.downcast_ref::<String>() {
        return message.clone();
    }
    if let Some(message) = payload.downcast_ref::<&str>() {
        return (*message).to_owned();
    }
    "non-string panic payload".to_owned()
}

fn join_fairness_threads<T>(handles: Vec<std::thread::JoinHandle<T>>) -> Vec<(usize, String)> {
    handles
        .into_iter()
        .enumerate()
        .filter_map(|(index, handle)| {
            handle
                .join()
                .err()
                .map(|payload| (index, panic_payload(payload)))
        })
        .collect()
}

type ReleaseReceiver = Arc<Mutex<mpsc::Receiver<()>>>;
type BlockedReservation = Arc<Mutex<Option<crate::batch::lease::Reservation>>>;

fn gated_hook(
    recorder: GateRecorder,
    release: ReleaseReceiver,
    fired: Arc<AtomicBool>,
    parent: Option<Budget>,
    blocked: Option<BlockedReservation>,
    started: Instant,
    index: usize,
) -> Box<dyn Fn()> {
    Box::new(move || {
        if fired.swap(true, Ordering::AcqRel) {
            return;
        }
        let entered_seq = recorder.sequence.fetch_add(1, Ordering::AcqRel);
        let entered = Instant::now();
        if let (Some(parent), Some(blocked)) = (&parent, &blocked) {
            let reservation = parent.reserve(parent.remaining()).unwrap();
            *blocked.lock().unwrap() = Some(reservation);
        }
        recorder
            .entered
            .send(GateSignal {
                index,
                entered_seq,
                started,
                entered,
            })
            .unwrap();
        release.lock().unwrap().recv().unwrap();
    })
}

fn install_gate(kind: GateKind, hook: Box<dyn Fn()>) {
    match kind {
        GateKind::HashJoinBuild => {
            crate::execute::TEST_HASH_JOIN_BUILD_HOOK.with(|slot| {
                *slot.borrow_mut() = Some(hook);
            });
        }
        GateKind::SortRun => {
            crate::execute::TEST_SORT_RUN_HOOK.with(|slot| {
                *slot.borrow_mut() = Some(hook);
            });
        }
        GateKind::CandidateRead => {
            crate::execute::route::TEST_CANDIDATE_READ_HOOK.with(|slot| {
                *slot.borrow_mut() = Some(hook);
            });
        }
    }
}

fn clear_gates() {
    crate::engine::TEST_SESSION_EXECUTE_HOOK.with(|slot| *slot.borrow_mut() = None);
    crate::execute::TEST_HASH_JOIN_BUILD_HOOK.with(|slot| *slot.borrow_mut() = None);
    crate::execute::TEST_SORT_RUN_HOOK.with(|slot| *slot.borrow_mut() = None);
    crate::execute::route::TEST_CANDIDATE_READ_HOOK.with(|slot| *slot.borrow_mut() = None);
}

struct FairnessThreadCleanup {
    root: PathBuf,
}

impl Drop for FairnessThreadCleanup {
    fn drop(&mut self) {
        clear_gates();
        TEST_PARENT_BUDGET.with(|slot| *slot.borrow_mut() = None);
        crate::execute::route::TEST_QUERY_BUDGET.with(|slot| *slot.borrow_mut() = None);
        crate::execute::TEST_SPILL_ROOT.with(|slot| *slot.borrow_mut() = None);
        crate::sort::TEST_SORT_MEMORY.with(|slot| slot.set(0));
        crate::sort::TEST_SORT_SPILL_LIMIT.with(|slot| slot.set(usize::MAX));
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

fn result_value_hash<T: Serialize>(value: &T) -> String {
    let mut digest = Sha256::new();
    digest.update(serde_json::to_vec(value).unwrap());
    format!("{:x}", digest.finalize())
}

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
    result_value_hash(reply)
}

fn print_result(label: &str, reply: &Reply) {
    println!(
        "C08_RESULT label={label} rows={} result_sha256={} columns_sha256={} schema_sha256={}",
        reply.rows.len(),
        result_hash(reply),
        result_value_hash(&reply.columns),
        result_value_hash(&reply.result_schema),
    );
}

fn seal_blocks(engine: &Engine, table: &str, count: usize, max_rows: usize) -> usize {
    seal_with_threshold(engine, table, count, max_rows, 1, 1)
}

fn seal_with_threshold(
    engine: &Engine,
    table: &str,
    count: usize,
    max_rows: usize,
    min_rows: usize,
    min_bytes: usize,
) -> usize {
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
                min_rows,
                min_bytes,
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

fn assert_scan_workers(
    label: &str,
    workers: u64,
    requested_workers: &str,
    available_workers: usize,
    effective_workers: usize,
    fixture_blocks: usize,
) {
    let lane_limit = effective_workers.min(fixture_blocks);
    assert!(
        fixture_blocks >= 2,
        "{label}: fixture must expose multiple blocks"
    );
    if effective_workers <= 1 {
        assert_eq!(
            workers, 0,
            "{label}: one effective worker must use the serial fallback"
        );
    } else {
        assert!(
            lane_limit >= 2,
            "{label}: fixture and worker limit do not allow multiple lanes"
        );
        assert!(
            workers >= 2,
            "{label}: expected multiple scan lanes, got {workers}"
        );
        assert!(
            workers <= lane_limit as u64,
            "{label}: workers_used={workers} exceeds effective worker/block limit {lane_limit}"
        );
    }
    println!(
        "C08_WORKER_ASSERT label={label} requested_workers={requested_workers} available_workers={available_workers} effective_workers={effective_workers} fixture_blocks={fixture_blocks} workers_used={workers}"
    );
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
    JOIN_TASKS.set(0);
    JOIN_TIMES.set((0, 0));
    CpuPool::shared().reset_max_active_for_test();
    reset_stats();
    let parent = Budget::new(512 * 1024 * 1024);
    TEST_PARENT_BUDGET.with(|slot| *slot.borrow_mut() = Some(parent.clone()));
    let cache_before = crate::storage::column_objects::cache_metrics_for_test();
    let wait_before = CpuPool::shared().wait_stats_for_test();
    #[cfg(target_os = "linux")]
    let before = (usage(libc::RUSAGE_SELF), usage(libc::RUSAGE_THREAD));
    let started = Instant::now();
    let reply = session
        .execute(statement, &[], false)
        .unwrap_or_else(|error| panic!("{label}: {error:?}"));
    let elapsed = started.elapsed();
    #[cfg(target_os = "linux")]
    let after = (usage(libc::RUSAGE_SELF), usage(libc::RUSAGE_THREAD));
    let stats = snapshot_stats();
    let (spill_partitions, spill_bytes, runtime_filters, rf_pruned_rows) = LAST_STATS.get();
    let tasks = JOIN_TASKS.get();
    let workers = LAST_WORKERS_USED
        .get()
        .max(if tasks > 0 { tasks + 1 } else { 0 });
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
    let spill_used = crate::execute::spill_used_bytes();
    TEST_PARENT_BUDGET.with(|slot| *slot.borrow_mut() = None);
    crate::execute::route::TEST_QUERY_BUDGET.with(|slot| *slot.borrow_mut() = None);
    crate::execute::spill::TEST_FORCE_JOIN_SPILL_BYTES.set(None);
    crate::sort::TEST_SORT_MEMORY.with(|cell| cell.set(0));
    crate::sort::TEST_SORT_SPILL_LIMIT.with(|cell| cell.set(usize::MAX));
    crate::execute::TEST_SPILL_CAP.set(None);
    crate::execute::TEST_SPILL_ROOT.with(|slot| *slot.borrow_mut() = None);
    #[cfg(target_os = "linux")]
    let ordered_hash = {
        let _timer = phases::enter("ordered_hash");
        result_hash(&reply)
    };
    #[cfg(not(target_os = "linux"))]
    let ordered_hash = result_hash(&reply);
    println!(
        "C08_METRIC label={label} requested_workers={} effective_workers={} wall_ns={} rows={} result_sha256={} workers_used={workers} max_active_permits={} active_permits={} budget_peak={} budget_used={} spill_partitions={spill_partitions} spill_bytes={spill_bytes} runtime_filters={runtime_filters} rf_pruned_rows={rf_pruned_rows} sort_spilled={} object_cache_delta={:?} cpu_wait_delta={:?} subquery_builds={} dependent_plans={} subquery_probes={} batch_exists_rows={} batch_mark_rows={}",
        std::env::var("MORS_PARALLEL_WORKERS").unwrap_or_else(|_| "unset".into()),
        CpuPool::shared().limit(),
        elapsed.as_nanos(),
        reply.rows.len(),
        ordered_hash,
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
    #[cfg(target_os = "linux")]
    println!(
        "C08_DATA {}",
        serde_json::json!({
            "wall_ns":elapsed.as_nanos(),"user_us":after.0[0]-before.0[0],"sys_us":after.0[1]-before.0[1],
            "producer_us":after.1[0]+after.1[1]-before.1[0]-before.1[1],"rss_kib":after.0[2],
            "lanes":workers,"join_tasks":tasks,"queue_worker_cpu_ns":JOIN_TIMES.get(),"scan_lanes":LAST_WORKERS_USED.get(),"effective":CpuPool::shared().limit(),"peak_permits":CpuPool::shared().max_active_for_test(),
            "active":CpuPool::shared().active_for_test(),"wait":wait_delta,"cache":cache_delta,
            "budget_peak":parent.peak(),"budget":parent.used(),"spill":spill_used,
            "partitions":spill_partitions,"bytes":spill_bytes,"filter":[runtime_filters,rf_pruned_rows],
            "nested":[stats.vector_subquery_builds,stats.dependent_subquery_plans,stats.subquery_probes],
            "sorted_disk":crate::sort::TEST_SORT_SPILLED.with(std::cell::Cell::get)
        })
    );
    print_result(label, &reply);
    println!("C08_RESOURCE label={label} spill_used_after={spill_used}");
    assert_eq!(parent.used(), 0, "{label}: query budget was not returned");
    reply
}

fn cancel_and_rerun(
    mut session: Session,
    label: &str,
    statement: &str,
    gate_kind: GateKind,
    sort_memory: Option<usize>,
    spill_root: PathBuf,
    expected: &Reply,
) -> Session {
    std::fs::create_dir_all(&spill_root).unwrap();
    let parent = Budget::new(512 * 1024 * 1024);
    let cancel = session.cancel.clone();
    let (entered_tx, entered_rx) = mpsc::channel();
    let entered_seq = Arc::new(AtomicUsize::new(0));
    let (release_tx, release_rx) = mpsc::sync_channel(1);
    let (cancel_tx, cancel_rx) = mpsc::sync_channel(1);
    let (rerun_tx, rerun_rx) = mpsc::sync_channel(1);
    let release = Arc::new(Mutex::new(release_rx));
    let statement = statement.to_owned();
    let query_parent = parent.clone();
    let query_root = spill_root.clone();
    let handle = std::thread::spawn(move || {
        let started = Instant::now();
        let fired = Arc::new(AtomicBool::new(false));
        install_gate(
            gate_kind,
            gated_hook(
                GateRecorder {
                    entered: entered_tx,
                    sequence: entered_seq,
                },
                release,
                fired,
                None,
                None,
                started,
                0,
            ),
        );
        TEST_PARENT_BUDGET.with(|slot| *slot.borrow_mut() = Some(query_parent));
        crate::execute::TEST_SPILL_ROOT.with(|slot| {
            *slot.borrow_mut() = Some(query_root);
        });
        if let Some(memory) = sort_memory {
            crate::sort::TEST_SORT_MEMORY.with(|slot| slot.set(memory));
        }
        #[cfg(target_os = "linux")]
        let recording = phases::Recording::start(false);
        let result = session.execute(&statement, &[], false);
        #[cfg(target_os = "linux")]
        let _cancelled = recording.finish();
        let finished = Instant::now();
        clear_gates();
        cancel_tx.send((result, finished)).unwrap();
        rerun_rx.recv().unwrap();
        #[cfg(target_os = "linux")]
        let recording = phases::Recording::start(false);
        let rerun = session.execute(&statement, &[], false);
        #[cfg(target_os = "linux")]
        assert!(recording.finish().contains_key("reply"));
        clear_gates();
        TEST_PARENT_BUDGET.with(|slot| *slot.borrow_mut() = None);
        crate::execute::TEST_SPILL_ROOT.with(|slot| *slot.borrow_mut() = None);
        crate::sort::TEST_SORT_MEMORY.with(|slot| slot.set(0));
        (session, rerun)
    });
    let signal = entered_rx
        .recv_timeout(Duration::from_secs(10))
        .unwrap_or_else(|_| panic!("{label}: production gate was not entered"));
    let cancelled = Instant::now();
    cancel.store(true, Ordering::Release);
    release_tx.send(()).unwrap();
    let (cancelled_result, finished) = cancel_rx
        .recv_timeout(Duration::from_secs(10))
        .unwrap_or_else(|_| panic!("{label}: cancelled query did not finish"));
    let error = cancelled_result.unwrap_err();
    assert_eq!(error.code, 1317, "{label}: unexpected cancel error");
    let spill_used_after = crate::execute::spill_used_bytes();
    let root_empty = std::fs::read_dir(&spill_root).unwrap().next().is_none();
    assert_eq!(
        parent.used(),
        0,
        "{label}: budget was not returned after cancel"
    );
    assert_eq!(
        spill_used_after, 0,
        "{label}: spill was not returned after cancel"
    );
    assert!(
        root_empty,
        "{label}: spill root retained files after cancel"
    );
    println!(
        "C08_CANCEL label={label} entered_ns={} cancelled_ns={} finished_ns={} error_code={} budget_used={} spill_used_after={} root_empty={root_empty}",
        signal.entered.duration_since(signal.started).as_nanos(),
        cancelled.duration_since(signal.started).as_nanos(),
        finished.duration_since(signal.started).as_nanos(),
        error.code,
        parent.used(),
        spill_used_after,
    );
    cancel.store(false, Ordering::Release);
    rerun_tx.send(()).unwrap();
    let (session, rerun) = handle.join().unwrap();
    let rerun = rerun.unwrap_or_else(|error| panic!("{label}: rerun failed: {error:?}"));
    assert_eq!(
        serde_json::to_vec(&rerun).unwrap(),
        serde_json::to_vec(expected).unwrap()
    );
    print_result(&format!("{label}_rerun"), &rerun);
    assert_eq!(parent.used(), 0, "{label}: budget was not returned");
    assert_eq!(
        crate::execute::spill_used_bytes(),
        0,
        "{label}: spill leaked"
    );
    assert!(
        std::fs::read_dir(&spill_root).unwrap().next().is_none(),
        "{label}: spill root retained files"
    );
    std::fs::remove_dir_all(spill_root).unwrap();
    session
}

fn budget_failure_and_rerun(
    mut session: Session,
    label: &str,
    statement: &str,
    expected: &Reply,
    spill_root: PathBuf,
) -> Session {
    std::fs::create_dir_all(&spill_root).unwrap();
    let parent = Budget::new(512 * 1024 * 1024);
    let blocker: BlockedReservation = Arc::new(Mutex::new(None));
    let (entered_tx, entered_rx) = mpsc::channel();
    let entered_seq = Arc::new(AtomicUsize::new(0));
    let (release_tx, release_rx) = mpsc::sync_channel(1);
    let (failed_tx, failed_rx) = mpsc::sync_channel(1);
    let (rerun_tx, rerun_rx) = mpsc::sync_channel(1);
    let release = Arc::new(Mutex::new(release_rx));
    let fired = Arc::new(AtomicBool::new(false));
    let query_parent = parent.clone();
    let query_blocker = Arc::clone(&blocker);
    let query_root = spill_root.clone();
    let statement = statement.to_owned();
    let handle = std::thread::spawn(move || {
        let started = Instant::now();
        install_gate(
            GateKind::CandidateRead,
            gated_hook(
                GateRecorder {
                    entered: entered_tx,
                    sequence: entered_seq,
                },
                release,
                fired,
                Some(query_parent.clone()),
                Some(query_blocker),
                started,
                0,
            ),
        );
        TEST_PARENT_BUDGET.with(|slot| *slot.borrow_mut() = Some(query_parent));
        crate::execute::TEST_SPILL_ROOT.with(|slot| {
            *slot.borrow_mut() = Some(query_root);
        });
        let result = session.execute(&statement, &[], false);
        let finished = Instant::now();
        clear_gates();
        failed_tx.send((result, finished)).unwrap();
        rerun_rx.recv().unwrap();
        let rerun = session.execute(&statement, &[], false);
        clear_gates();
        TEST_PARENT_BUDGET.with(|slot| *slot.borrow_mut() = None);
        crate::execute::TEST_SPILL_ROOT.with(|slot| *slot.borrow_mut() = None);
        (session, rerun)
    });
    let signal = entered_rx
        .recv_timeout(Duration::from_secs(10))
        .unwrap_or_else(|_| panic!("{label}: candidate path was not entered"));
    release_tx.send(()).unwrap();
    let (failed_result, finished) = failed_rx
        .recv_timeout(Duration::from_secs(10))
        .unwrap_or_else(|_| panic!("{label}: budget failure did not finish"));
    let error = failed_result.unwrap_err();
    assert_eq!(error.code, 1037, "{label}: unexpected budget error");
    let used_before_release = parent.used();
    *blocker.lock().unwrap() = None;
    let used_after_release = parent.used();
    let spill_used_after = crate::execute::spill_used_bytes();
    let root_empty = std::fs::read_dir(&spill_root).unwrap().next().is_none();
    assert_eq!(used_after_release, 0, "{label}: budget was not returned");
    assert_eq!(spill_used_after, 0, "{label}: spill was not returned");
    assert!(root_empty, "{label}: spill root retained files");
    println!(
        "C08_BUDGET label={label} entered_ns={} finished_ns={} error_code={} used_before_release={} used_after_release={} spill_used_after={} root_empty={root_empty}",
        signal.entered.duration_since(signal.started).as_nanos(),
        finished.duration_since(signal.started).as_nanos(),
        error.code,
        used_before_release,
        used_after_release,
        spill_used_after,
    );
    rerun_tx.send(()).unwrap();
    let (session, rerun) = handle.join().unwrap();
    let rerun = rerun.unwrap_or_else(|error| panic!("{label}: rerun failed: {error:?}"));
    assert_eq!(
        serde_json::to_vec(&rerun).unwrap(),
        serde_json::to_vec(expected).unwrap()
    );
    print_result(&format!("{label}_rerun"), &rerun);
    assert_eq!(parent.used(), 0, "{label}: budget was not returned");
    assert_eq!(
        crate::execute::spill_used_bytes(),
        0,
        "{label}: spill leaked"
    );
    assert!(std::fs::read_dir(&spill_root).unwrap().next().is_none());
    std::fs::remove_dir_all(spill_root).unwrap();
    session
}

#[test]
fn c08_multilane_audit_scenarios() {
    if crate::exec_guard::ran_in_resource_process() {
        return;
    }
    assert!(
        std::thread::available_parallelism().unwrap().get() >= 2,
        "C08 audit requires at least two host CPUs"
    );
    let path = temp_path("scenarios");
    let engine = Engine::open(&path).unwrap();
    engine.stop_column_maintenance_for_test();
    let mut session = engine.session();
    for statement in [
        "CREATE TABLE audit_cold(id INT PRIMARY KEY, k INT, v INT)",
        "CREATE TABLE audit_build(k INT, v INT)",
        "CREATE TABLE audit_probe(k INT, v INT)",
        "CREATE TABLE audit_sort(id INT PRIMARY KEY, k INT)",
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
    let sort_blocks = seal_blocks(&engine, "default.audit_sort", 8, 1000);
    let requested_workers =
        std::env::var("MORS_PARALLEL_WORKERS").unwrap_or_else(|_| "unset".into());
    let available_workers = std::thread::available_parallelism().unwrap().get();
    let effective_workers = CpuPool::shared().limit();
    println!(
        "C08_FIXTURE requested_workers={requested_workers} available_workers={available_workers} effective_workers={effective_workers} cold_blocks={cold_blocks} sort_blocks={sort_blocks} cold_rows=12000 build_rows=2500 probe_rows=2500 sort_rows=12000 outer_rows=3000 inner_rows=900"
    );

    let cold = measure(
        &mut session,
        "cold_scan_aggregate",
        "SELECT COUNT(*), SUM(v) FROM audit_cold WHERE k >= 0",
        None,
        None,
    );
    assert_scan_workers(
        "cold_scan_aggregate",
        LAST_WORKERS_USED.get(),
        &requested_workers,
        available_workers,
        effective_workers,
        cold_blocks,
    );
    assert_eq!(cold.rows, vec![vec![Cell::Int(11369), Cell::Int(68217476)]]);

    let join_sql =
        "SELECT p.k, b.v FROM audit_probe p JOIN audit_build b ON p.k=b.k ORDER BY p.k, b.v";
    let join_normal = measure(&mut session, "hash_join_memory", join_sql, None, None);
    assert_eq!(
        LAST_WORKERS_USED.get(),
        0,
        "small Hash Join must remain on the producer"
    );
    println!(
        "C08_BOUNDARY label=hash_join_memory input_scan_workers_used=0 hash_join_body=producer_serial build=producer probe=producer runtime_filter=producer result_merge=producer spill=producer"
    );
    assert_eq!(JOIN_TASKS.get(), 0);
    let join_spilled = measure(
        &mut session,
        "hash_join_forced_spill",
        join_sql,
        Some(4096),
        None,
    );
    assert_eq!(
        LAST_WORKERS_USED.get(),
        0,
        "Hash Join forced spill must remain on the producer"
    );
    println!(
        "C08_BOUNDARY label=hash_join_forced_spill input_scan_workers_used=0 hash_join_body=producer_serial build=producer probe=producer runtime_filter=producer result_merge=producer spill=producer"
    );
    assert_eq!(
        serde_json::to_vec(&join_normal).unwrap(),
        serde_json::to_vec(&join_spilled).unwrap()
    );
    assert!(!join_normal.rows.is_empty());
    session = cancel_and_rerun(
        session,
        "hash_join_cancel",
        join_sql,
        GateKind::HashJoinBuild,
        None,
        temp_path("hash-join-cancel"),
        &join_normal,
    );

    let sort_sql = "SELECT id, k FROM audit_sort ORDER BY k, id";
    let sort_normal = measure(&mut session, "order_by_memory", sort_sql, None, None);
    assert_scan_workers(
        "order_by_memory",
        LAST_WORKERS_USED.get(),
        &requested_workers,
        available_workers,
        effective_workers,
        sort_blocks,
    );
    let sort_spilled = measure(
        &mut session,
        "order_by_forced_spill",
        sort_sql,
        None,
        Some(64 * 1024),
    );
    assert_scan_workers(
        "order_by_forced_spill",
        LAST_WORKERS_USED.get(),
        &requested_workers,
        available_workers,
        effective_workers,
        sort_blocks,
    );
    assert_eq!(
        serde_json::to_vec(&sort_normal).unwrap(),
        serde_json::to_vec(&sort_spilled).unwrap()
    );
    let page = measure(
        &mut session,
        "order_by_limit_offset",
        "SELECT id, k FROM audit_sort ORDER BY k, id LIMIT 20 OFFSET 30",
        None,
        Some(64 * 1024),
    );
    assert_scan_workers(
        "order_by_limit_offset",
        LAST_WORKERS_USED.get(),
        &requested_workers,
        available_workers,
        effective_workers,
        sort_blocks,
    );
    assert_eq!(page.rows, sort_normal.rows[30..50]);
    assert_eq!(
        serde_json::to_vec(&page.columns).unwrap(),
        serde_json::to_vec(&sort_normal.columns).unwrap()
    );
    assert_eq!(
        serde_json::to_vec(&page.result_schema).unwrap(),
        serde_json::to_vec(&sort_normal.result_schema).unwrap()
    );

    session = cancel_and_rerun(
        session,
        "order_by_cancel",
        sort_sql,
        GateKind::SortRun,
        Some(64 * 1024),
        temp_path("order-by-cancel"),
        &sort_spilled,
    );

    let sort_failure_root = temp_path("order-by-failure");
    std::fs::create_dir_all(&sort_failure_root).unwrap();
    let sort_failure_parent = Budget::new(512 * 1024 * 1024);
    TEST_PARENT_BUDGET.with(|slot| *slot.borrow_mut() = Some(sort_failure_parent.clone()));
    crate::execute::TEST_SPILL_ROOT.with(|slot| {
        *slot.borrow_mut() = Some(sort_failure_root.clone());
    });
    crate::sort::TEST_SORT_MEMORY.with(|cell| cell.set(64 * 1024));
    crate::execute::TEST_SPILL_CAP.set(Some(1));
    #[cfg(target_os = "linux")]
    let recording = phases::Recording::start(false);
    let sort_error = session.execute(sort_sql, &[], false).unwrap_err();
    #[cfg(target_os = "linux")]
    assert!(recording.finish().contains_key("write"));
    TEST_PARENT_BUDGET.with(|slot| *slot.borrow_mut() = None);
    crate::execute::TEST_SPILL_ROOT.with(|slot| *slot.borrow_mut() = None);
    crate::sort::TEST_SORT_MEMORY.with(|cell| cell.set(0));
    crate::sort::TEST_SORT_SPILL_LIMIT.with(|cell| cell.set(usize::MAX));
    crate::execute::TEST_SPILL_CAP.set(None);
    assert_eq!(sort_error.code, 1037);
    assert_eq!(sort_failure_parent.used(), 0);
    assert_eq!(crate::execute::spill_used_bytes(), 0);
    assert!(
        std::fs::read_dir(&sort_failure_root)
            .unwrap()
            .next()
            .is_none()
    );
    println!(
        "C08_SORT_FAILURE error_code={} budget_used={} spill_used_after={} root_empty=true",
        sort_error.code,
        sort_failure_parent.used(),
        crate::execute::spill_used_bytes(),
    );
    std::fs::remove_dir_all(sort_failure_root).unwrap();
    let sort_after_failure = measure(
        &mut session,
        "order_by_after_failure",
        sort_sql,
        None,
        Some(64 * 1024),
    );
    assert_scan_workers(
        "order_by_after_failure",
        LAST_WORKERS_USED.get(),
        &requested_workers,
        available_workers,
        effective_workers,
        sort_blocks,
    );
    assert_eq!(
        serde_json::to_vec(&sort_after_failure).unwrap(),
        serde_json::to_vec(&sort_spilled).unwrap()
    );

    let exists = measure(
        &mut session,
        "correlated_exists",
        "SELECT o.id FROM audit_outer o WHERE EXISTS (SELECT 1 FROM audit_inner i WHERE i.k=o.k AND i.v>o.x) ORDER BY o.id",
        None,
        None,
    );
    assert_eq!(
        LAST_WORKERS_USED.get(),
        0,
        "correlated EXISTS must stay in synchronous run_nested"
    );
    let in_rows = measure(
        &mut session,
        "correlated_in",
        "SELECT o.id FROM audit_outer o WHERE o.k IN (SELECT i.k FROM audit_inner i WHERE i.v>o.x) ORDER BY o.id",
        None,
        None,
    );
    assert_eq!(
        LAST_WORKERS_USED.get(),
        0,
        "correlated IN must stay in synchronous run_nested"
    );
    let scalar = measure(
        &mut session,
        "correlated_scalar",
        "SELECT o.id, (SELECT MAX(i.v) FROM audit_inner i WHERE i.k=o.k) FROM audit_outer o ORDER BY o.id",
        None,
        None,
    );
    assert_eq!(
        LAST_WORKERS_USED.get(),
        0,
        "correlated scalar subquery must stay in synchronous run_nested"
    );
    let exists_baseline = sql(
        &mut session,
        "SELECT o.id FROM audit_outer o JOIN (SELECT k, MAX(v) AS max_v FROM audit_inner GROUP BY k) i ON i.k=o.k AND i.max_v>o.x ORDER BY o.id",
    );
    let in_baseline = sql(
        &mut session,
        "SELECT o.id FROM audit_outer o JOIN (SELECT k, MAX(v) AS max_v FROM audit_inner GROUP BY k) i ON i.k=o.k AND i.max_v>o.x ORDER BY o.id",
    );
    let scalar_baseline = sql(
        &mut session,
        "SELECT o.id, i.max_v FROM audit_outer o LEFT JOIN (SELECT k, MAX(v) AS max_v FROM audit_inner GROUP BY k) i ON i.k=o.k ORDER BY o.id",
    );
    assert_eq!(
        serde_json::to_vec(&exists).unwrap(),
        serde_json::to_vec(&exists_baseline).unwrap()
    );
    assert_eq!(
        serde_json::to_vec(&in_rows).unwrap(),
        serde_json::to_vec(&in_baseline).unwrap()
    );
    assert_eq!(
        scalar.rows, scalar_baseline.rows,
        "correlated scalar rows differ from the independent aggregate baseline"
    );
    let scalar_shape = scalar.result_schema.as_ref().map(|schema| {
        schema
            .fields
            .iter()
            .map(|field| (&field.kind, field.nullable))
            .collect::<Vec<_>>()
    });
    let scalar_baseline_shape = scalar_baseline.result_schema.as_ref().map(|schema| {
        schema
            .fields
            .iter()
            .map(|field| (&field.kind, field.nullable))
            .collect::<Vec<_>>()
    });
    assert_eq!(scalar_shape, scalar_baseline_shape);
    assert!(exists.rows.iter().any(|row| row.contains(&Cell::Int(1))));
    assert!(
        scalar
            .rows
            .iter()
            .any(|row| row.iter().any(|cell| matches!(cell, Cell::Null)))
    );

    for (label, statement, expected) in [
        (
            "correlated_exists",
            "SELECT o.id FROM audit_outer o WHERE EXISTS (SELECT 1 FROM audit_inner i WHERE i.k=o.k AND i.v>o.x) ORDER BY o.id",
            &exists,
        ),
        (
            "correlated_in",
            "SELECT o.id FROM audit_outer o WHERE o.k IN (SELECT i.k FROM audit_inner i WHERE i.v>o.x) ORDER BY o.id",
            &in_rows,
        ),
        (
            "correlated_scalar",
            "SELECT o.id, (SELECT MAX(i.v) FROM audit_inner i WHERE i.k=o.k) FROM audit_outer o ORDER BY o.id",
            &scalar,
        ),
    ] {
        session = budget_failure_and_rerun(
            session,
            label,
            statement,
            expected,
            temp_path(&format!("{label}-budget")),
        );
        session = cancel_and_rerun(
            session,
            &format!("{label}_cancel"),
            statement,
            GateKind::CandidateRead,
            None,
            temp_path(&format!("{label}-cancel")),
            expected,
        );
    }

    let fault_root = temp_path("fault");
    std::fs::create_dir_all(&fault_root).unwrap();
    crate::execute::TEST_SPILL_ROOT.with(|slot| *slot.borrow_mut() = Some(fault_root.clone()));
    let insufficient = Budget::new(0);
    TEST_PARENT_BUDGET.with(|slot| *slot.borrow_mut() = Some(insufficient.clone()));
    let error = session
        .execute("SELECT SUM(v) FROM audit_cold", &[], false)
        .unwrap_err();
    TEST_PARENT_BUDGET.with(|slot| *slot.borrow_mut() = None);
    assert_eq!(error.code, 1037);
    let fault_budget_used = insufficient.used();
    let fault_budget_spill = crate::execute::spill_used_bytes();
    let fault_budget_root_empty = std::fs::read_dir(&fault_root).unwrap().next().is_none();
    assert_eq!(fault_budget_used, 0);
    assert_eq!(fault_budget_spill, 0);
    assert!(fault_budget_root_empty);
    println!(
        "C08_FAULT budget_insufficient code={} parent_used={} spill_used_after={} root_empty={fault_budget_root_empty}",
        error.code, fault_budget_used, fault_budget_spill
    );

    session.cancel.store(true, Ordering::Release);
    let error = session
        .execute("SELECT SUM(v) FROM audit_cold", &[], false)
        .unwrap_err();
    session.cancel.store(false, Ordering::Release);
    assert_eq!(error.code, 1317);
    let fault_cancel_budget = crate::execute::route::TEST_QUERY_BUDGET
        .with(|slot| slot.borrow().as_ref().map_or(0, Budget::used));
    let fault_cancel_spill = crate::execute::spill_used_bytes();
    let fault_cancel_root_empty = std::fs::read_dir(&fault_root).unwrap().next().is_none();
    assert_eq!(fault_cancel_budget, 0);
    assert_eq!(fault_cancel_spill, 0);
    assert!(fault_cancel_root_empty);
    println!(
        "C08_FAULT cancelled code={} reexecute=begin budget_used={} spill_used_after={} root_empty={fault_cancel_root_empty}",
        error.code, fault_cancel_budget, fault_cancel_spill
    );
    crate::execute::TEST_SPILL_ROOT.with(|slot| *slot.borrow_mut() = None);
    std::fs::remove_dir_all(fault_root).unwrap();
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
    if crate::exec_guard::ran_in_resource_process() {
        return;
    }
    assert!(
        std::thread::available_parallelism().unwrap().get() >= 2,
        "C08 fairness requires at least two host CPUs"
    );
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
    let fixture_blocks = seal_blocks(&engine, "default.fairness", 0, 1000);
    let requested_workers =
        std::env::var("MORS_PARALLEL_WORKERS").unwrap_or_else(|_| "unset".into());
    let config = if requested_workers == "unset" {
        "default"
    } else {
        requested_workers.as_str()
    };
    let available_workers = std::thread::available_parallelism().unwrap().get();
    let fairness_statement = "SELECT id, SUM(v) FROM fairness GROUP BY id ORDER BY id";
    crate::sort::TEST_SORT_MEMORY.with(|slot| slot.set(64 * 1024));
    let single_query_started = Instant::now();
    let single_query = engine
        .session()
        .execute(fairness_statement, &[], false)
        .unwrap();
    let single_query_elapsed = single_query_started.elapsed();
    crate::sort::TEST_SORT_MEMORY.with(|slot| slot.set(0));
    assert_eq!(single_query.rows.len(), 20000);

    for concurrency in [2usize, 4] {
        let before = CpuPool::shared().wait_stats_for_test();
        let barrier = Arc::new(Barrier::new(concurrency + 1));
        let cancel_slots = Arc::new(Mutex::new(vec![None; concurrency]));
        let (entered_tx, entered_rx) = mpsc::channel();
        let (launch_tx, launch_rx) = mpsc::channel();
        let launch_seq = Arc::new(AtomicUsize::new(0));
        let entered_seq = Arc::new(AtomicUsize::new(0));
        let mut release_slots = Vec::new();
        let mut handles = Vec::new();
        for index in 0..concurrency {
            let engine = Arc::clone(&engine);
            let barrier = Arc::clone(&barrier);
            let cancel_slots = Arc::clone(&cancel_slots);
            let entered_tx = entered_tx.clone();
            let launch_tx = launch_tx.clone();
            let launch_seq = Arc::clone(&launch_seq);
            let entered_seq = Arc::clone(&entered_seq);
            let (release_tx, release_rx) = mpsc::sync_channel(1);
            release_slots.push(release_tx);
            handles.push(std::thread::spawn(move || {
                let mut session = engine.session();
                cancel_slots.lock().unwrap()[index] = Some(session.cancel.clone());
                let parent = Budget::new(512 * 1024 * 1024);
                TEST_PARENT_BUDGET.with(|slot| *slot.borrow_mut() = Some(parent.clone()));
                let root = temp_path(&format!("fairness-{concurrency}-{index}"));
                std::fs::create_dir_all(&root).unwrap();
                let _cleanup = FairnessThreadCleanup { root: root.clone() };
                crate::execute::TEST_SPILL_ROOT.with(|slot| {
                    *slot.borrow_mut() = Some(root.clone());
                });
                crate::sort::TEST_SORT_MEMORY.with(|slot| slot.set(64 * 1024));
                let started = Instant::now();
                crate::engine::TEST_SESSION_EXECUTE_HOOK.with(|slot| {
                    *slot.borrow_mut() = Some(Box::new(move || {
                        let launch_seq = launch_seq.fetch_add(1, Ordering::AcqRel);
                        launch_tx
                            .send(LaunchSignal {
                                index,
                                launch_seq,
                                started,
                                launched: Instant::now(),
                            })
                            .unwrap();
                    }));
                });
                let fired = Arc::new(AtomicBool::new(false));
                let release = Arc::new(Mutex::new(release_rx));
                install_gate(
                    GateKind::SortRun,
                    gated_hook(
                        GateRecorder {
                            entered: entered_tx,
                            sequence: entered_seq,
                        },
                        release,
                        fired,
                        None,
                        None,
                        started,
                        index,
                    ),
                );
                barrier.wait();
                let wait_before = CpuPool::shared().wait_stats_for_test();
                let result = session.execute(fairness_statement, &[], false);
                let finished = Instant::now();
                let (rows, code, hash) = match result {
                    Ok(reply) => (Some(reply.rows.len()), None, Some(result_hash(&reply))),
                    Err(error) => (None, Some(error.code), None),
                };
                let (spill_partitions, spill_bytes, _, _) = LAST_STATS.get();
                let wait_after = CpuPool::shared().wait_stats_for_test();
                let used = parent.used();
                let peak = parent.peak();
                let root_empty = std::fs::read_dir(&root).unwrap().next().is_none();
                (
                    index,
                    started,
                    finished,
                    rows,
                    code,
                    hash,
                    peak,
                    used,
                    spill_partitions,
                    spill_bytes,
                    (
                        wait_after.0.saturating_sub(wait_before.0),
                        wait_after.1.saturating_sub(wait_before.1),
                    ),
                    root_empty,
                )
            }));
        }
        barrier.wait();
        // One query can occupy the producer permit and up to the effective
        // worker width while its 20,000-row sort is draining. With one
        // effective worker, each earlier query can therefore consume a full
        // measured-query interval before index 0 reaches the permit queue.
        let permit_contention_factor = CpuPool::shared().limit().saturating_add(1) as u32;
        let contention_rounds = concurrency as u32;
        let fairness_deadline = std::cmp::max(
            single_query_elapsed
                .saturating_mul((concurrency + 2) as u32)
                .saturating_mul(permit_contention_factor)
                .saturating_mul(contention_rounds),
            Duration::from_secs(2),
        );
        let deadline = Instant::now() + fairness_deadline;
        let release_all = || {
            for release in &release_slots {
                let _ = release.try_send(());
            }
        };
        let cancel_all = || {
            for cancel in cancel_slots.lock().unwrap().iter().flatten() {
                cancel.store(true, Ordering::Release);
                engine.cancel(cancel);
            }
        };
        let remaining = || deadline.saturating_duration_since(Instant::now());
        let mut launch_signals: Vec<Option<LaunchSignal>> =
            (0..concurrency).map(|_| None).collect();
        let mut failure = None;
        while launch_signals.iter().any(Option::is_none) {
            match launch_rx.recv_timeout(remaining()) {
                Ok(signal)
                    if signal.index < concurrency && launch_signals[signal.index].is_none() =>
                {
                    launch_signals[signal.index] = Some(signal);
                }
                Ok(signal) => {
                    failure = Some(format!(
                        "fairness-{concurrency}: duplicate or invalid launch index {}",
                        signal.index
                    ));
                    break;
                }
                Err(_) => {
                    failure = Some(format!(
                        "fairness-{concurrency}: launch barrier did not release all queries within {:?}",
                        fairness_deadline
                    ));
                    break;
                }
            }
        }
        if let Some(reason) = failure.take() {
            cancel_all();
            release_all();
            let join_failures = join_fairness_threads(handles);
            if join_failures.is_empty() {
                panic!("{reason}");
            }
            panic!("{reason}; fairness-{concurrency}: thread join failed for {join_failures:?}");
        }
        let mut launch_events: Vec<_> = launch_signals.iter().flatten().copied().collect();
        launch_events.sort_unstable_by_key(|signal| signal.launch_seq);
        for (expected, signal) in launch_events.iter().enumerate() {
            assert_eq!(
                signal.launch_seq, expected,
                "fairness-{concurrency}: launch sequence is not contiguous"
            );
        }
        let launch_order: Vec<_> = launch_events.iter().map(|signal| signal.index).collect();
        let mut entered_signals: Vec<Option<GateSignal>> = (0..concurrency).map(|_| None).collect();
        while entered_signals[0].is_none() {
            match entered_rx.recv_timeout(remaining()) {
                Ok(signal)
                    if signal.index < concurrency && entered_signals[signal.index].is_none() =>
                {
                    entered_signals[signal.index] = Some(signal);
                    if signal.index != 0 {
                        let index = signal.index;
                        release_slots[index].send(()).unwrap();
                    }
                }
                Ok(signal) if signal.index < concurrency => {
                    failure = Some(format!(
                        "fairness-{concurrency}: duplicate entered index {}",
                        signal.index
                    ));
                    break;
                }
                Ok(signal) => {
                    failure = Some(format!(
                        "fairness-{concurrency}: invalid entered index {}",
                        signal.index
                    ));
                    break;
                }
                Err(_) => {
                    failure = Some(format!(
                        "fairness-{concurrency}: index 0 did not enter within {:?}",
                        fairness_deadline
                    ));
                    break;
                }
            }
        }
        if let Some(reason) = failure.take() {
            cancel_all();
            release_all();
            let join_failures = join_fairness_threads(handles);
            if join_failures.is_empty() {
                panic!("{reason}");
            }
            panic!("{reason}; fairness-{concurrency}: thread join failed for {join_failures:?}");
        }
        let index_zero_entered = *entered_signals[0].as_ref().unwrap();
        let cancelled = Instant::now();
        if let Some(cancel) = cancel_slots.lock().unwrap()[0].clone() {
            cancel.store(true, Ordering::Release);
            engine.cancel(&cancel);
        }
        release_slots[0].send(()).unwrap();
        while entered_signals.iter().any(Option::is_none) {
            match entered_rx.recv_timeout(remaining()) {
                Ok(signal)
                    if signal.index < concurrency && entered_signals[signal.index].is_none() =>
                {
                    let index = signal.index;
                    entered_signals[index] = Some(signal);
                    release_slots[index].send(()).unwrap();
                }
                Ok(signal) if signal.index < concurrency => {
                    failure = Some(format!(
                        "fairness-{concurrency}: duplicate entered index {}",
                        signal.index
                    ));
                    break;
                }
                Ok(signal) => {
                    failure = Some(format!(
                        "fairness-{concurrency}: invalid entered index {}",
                        signal.index
                    ));
                    break;
                }
                Err(_) => {
                    failure = Some(format!(
                        "fairness-{concurrency}: not all queries entered within {:?}",
                        fairness_deadline
                    ));
                    break;
                }
            }
        }
        if let Some(reason) = failure.take() {
            cancel_all();
            release_all();
            let join_failures = join_fairness_threads(handles);
            if join_failures.is_empty() {
                panic!("{reason}");
            }
            panic!("{reason}; fairness-{concurrency}: thread join failed for {join_failures:?}");
        }
        let mut entered_events: Vec<_> = entered_signals.iter().flatten().copied().collect();
        entered_events.sort_unstable_by_key(|signal| signal.entered_seq);
        for (expected, signal) in entered_events.iter().enumerate() {
            assert_eq!(
                signal.entered_seq, expected,
                "fairness-{concurrency}: entered sequence is not contiguous"
            );
        }
        let entered_order: Vec<_> = entered_events.iter().map(|signal| signal.index).collect();
        let mut results = Vec::with_capacity(handles.len());
        let mut join_failures = Vec::new();
        for (index, handle) in handles.into_iter().enumerate() {
            match handle.join() {
                Ok(result) => results.push(result),
                Err(payload) => join_failures.push((index, panic_payload(payload))),
            }
        }
        if !join_failures.is_empty() {
            panic!("fairness-{concurrency}: thread join failed for {join_failures:?}");
        }
        results.sort_unstable_by_key(|result| result.0);
        let after = CpuPool::shared().wait_stats_for_test();
        let index_zero_finished = results.iter().find(|(index, ..)| *index == 0).unwrap().2;
        println!(
            "C08_FAIRNESS config={config} concurrency={concurrency} requested_workers={requested_workers} available_workers={available_workers} effective_workers={} fixture_blocks={fixture_blocks} launch_barrier_passed=true launch_policy=simultaneous launch_order={launch_order:?} entered_order={entered_order:?} single_query_ms={} deadline_ms={} index0_entered_ns={} index0_cancelled_ns={} index0_finished_ns={} results={results:?} cpu_wait_delta=({}, {}) active_permits={}",
            CpuPool::shared().limit(),
            single_query_elapsed.as_millis(),
            fairness_deadline.as_millis(),
            index_zero_entered
                .entered
                .duration_since(index_zero_entered.started)
                .as_nanos(),
            cancelled
                .duration_since(index_zero_entered.started)
                .as_nanos(),
            index_zero_finished
                .duration_since(index_zero_entered.started)
                .as_nanos(),
            after.0.saturating_sub(before.0),
            after.1.saturating_sub(before.1),
            CpuPool::shared().active_for_test(),
        );
        for result in &results {
            let (
                index,
                started,
                finished,
                rows,
                code,
                hash,
                peak,
                used,
                spill_partitions,
                spill_bytes,
                waits,
                root_empty,
            ) = result;
            let launch = launch_signals[*index].as_ref().unwrap();
            let entered = entered_signals[*index].as_ref().unwrap();
            assert_eq!(launch.started, *started);
            assert_eq!(entered.started, *started);
            assert!(launch.launched <= entered.entered);
            assert!(entered.entered <= *finished);
            println!(
                "C08_FAIR_QUERY config={config} requested_workers={requested_workers} available_workers={available_workers} effective_workers={} concurrency={concurrency} index={index} launch_seq={} launch_ns={} entered_seq={} entered_ns={} cancelled_ns={:?} finished_ns={} rows={rows:?} error_code={code:?} result_sha256={hash:?} budget_peak={peak} budget_used={used} spill_partitions={spill_partitions} spill_bytes={spill_bytes} cpu_wait_delta={:?} spill_root_empty={root_empty}",
                CpuPool::shared().limit(),
                launch.launch_seq,
                launch.launched.duration_since(*started).as_nanos(),
                entered.entered_seq,
                entered.entered.duration_since(*started).as_nanos(),
                if *index == 0 {
                    Some(cancelled.duration_since(*started).as_nanos())
                } else {
                    None
                },
                finished.duration_since(*started).as_nanos(),
                waits,
            );
            assert!(*finished >= entered.entered);
            assert_eq!(*used, 0);
            assert!(*root_empty);
        }
        assert!(
            results
                .iter()
                .any(|(index, _, _, _, code, _, _, _, _, _, _, _)| *index == 0
                    && *code == Some(1317))
        );
        assert!(
            results
                .iter()
                .filter(|(index, _, _, _, _, _, _, _, _, _, _, _)| *index != 0)
                .all(|(_, _, _, rows, code, _, _, _, _, _, _, _)| code.is_none()
                    && rows == &Some(20000))
        );
    }
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}

#[cfg(target_os = "linux")]
fn usage(scope: libc::c_int) -> [i64; 3] {
    let mut data = std::mem::MaybeUninit::<libc::rusage>::uninit();
    // SAFETY: getrusage writes a complete rusage to this aligned slot on success.
    let data = unsafe {
        assert_eq!(libc::getrusage(scope, data.as_mut_ptr()), 0);
        data.assume_init()
    };
    let us = |t: libc::timeval| t.tv_sec * 1_000_000 + t.tv_usec;
    [us(data.ru_utime), us(data.ru_stime), data.ru_maxrss]
}

#[cfg(target_os = "linux")]
#[test]
#[ignore = "C-08.2a isolated release process only"]
fn c08_release_sample() {
    let entered = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let label = std::env::var("C08_CASE").unwrap();
    let path = PathBuf::from(std::env::var_os("C08_DB").unwrap());
    let setup = Instant::now();
    let engine = Engine::open(&path).unwrap();
    engine.stop_column_maintenance_for_test();
    let mut session = engine.session();
    println!("C08_START {entered} {}", setup.elapsed().as_nanos());
    let layout = std::env::var("C08_LAYOUT").ok();
    let option = |key, default| std::env::var(key).map_or(default, |s| s.parse::<usize>().unwrap());
    let size = option("C08_SIZE", 100000);
    let width = option("C08_WIDTH", 0);
    let threshold = option(
        "C08_THRESHOLD",
        if label == "sort_disk" { 256 * 1024 } else { 0 },
    );
    println!("C08_CONFIG {size} {width} {threshold}");
    if label == "fixture" {
        let key_type = match width {
            0 => "INT".to_owned(),
            16 | 64 => format!("VARCHAR({width})"),
            _ => panic!("unsupported width"),
        };
        let ddl = Instant::now();
        for stmt in [
            &format!("CREATE TABLE cold_t(id INT PRIMARY KEY,k {key_type},v INT)"),
            "CREATE TABLE build_t(k INT,v INT)",
            "CREATE TABLE probe_t(k INT,v INT)",
            "CREATE TABLE outer_t(id INT,k INT,x INT)",
            "CREATE TABLE inner_t(k INT,v INT)",
        ] {
            sql(&mut session, stmt);
        }
        println!("ddl_ns={}", ddl.elapsed().as_nanos());
        for (table, n) in [
            ("cold_t", i32::try_from(size).unwrap()),
            ("build_t", 24000),
            ("probe_t", 32000),
            ("outer_t", 6000),
            ("inner_t", 900),
        ] {
            if std::env::var_os("C08_SIZE").is_some() && table != "cold_t" {
                continue;
            }
            let generate = Instant::now();
            let rows = (1..=n)
                .map(|result| {
                    let nullable = |d: i32, m: i32| {
                        if result % d == 0 {
                            "NULL".to_string()
                        } else {
                            (result % m).to_string()
                        }
                    };
                    match table {
                        "cold_t" if width > 0 && result % 19 != 0 => {
                            format!("({result},'{:0width$}',{})", result % 251, result % 97)
                        }
                        "cold_t" => format!("({result},{},{})", nullable(19, 251), result % 97),
                        "build_t" => format!("({},{result})", nullable(37, 12000)),
                        "probe_t" => format!("({},{result})", nullable(41, 16000)),
                        "outer_t" => {
                            format!("({},{},{})", result % 600, nullable(23, 400), result % 11)
                        }
                        _ => format!("({},{})", nullable(29, 300), result % 7),
                    }
                })
                .collect::<Vec<_>>();
            let statements = rows
                .chunks(1000)
                .map(|chunk| format!("INSERT INTO {table} VALUES {}", chunk.join(",")))
                .collect::<Vec<_>>();
            println!(
                "{table} rows={n} generation_ns={}",
                generate.elapsed().as_nanos()
            );
            let write = Instant::now();
            for stmt in statements {
                sql(&mut session, &stmt);
            }
            println!("{table} write_ns={}", write.elapsed().as_nanos());
        }
        let seal = Instant::now();
        let (count, limit) = match size {
            25000 => (12, 2000),
            100000 => (24, 4000),
            400000 => (96, 4000),
            _ => panic!("unsupported size"),
        };
        let blocks = if layout.as_deref() == Some("cold-heavy") {
            seal_with_threshold(
                &engine,
                "default.cold_t",
                count,
                limit,
                limit,
                16 * 1024 * 1024,
            )
        } else {
            seal_blocks(&engine, "default.cold_t", count, limit)
        };
        assert!(blocks >= count);
        println!("blocks={blocks} seal_ns={}", seal.elapsed().as_nanos());
        return;
    }
    let sort = "SELECT k,v FROM cold_t ORDER BY k,v";
    let join = "SELECT p.k,b.v FROM probe_t p JOIN build_t b ON p.k=b.k ORDER BY p.k,b.v";
    let statement = match label.as_str() {
        "scan" => "SELECT COUNT(*),SUM(v) FROM cold_t WHERE k>=0",
        "join" | "join_disk" => join,
        "sort_control" => "SELECT k,v FROM cold_t",
        "sort" | "sort_disk" => sort,
        "page" => "SELECT k,v FROM cold_t ORDER BY k,v LIMIT 20 OFFSET 30",
        "exists" => {
            "SELECT o.id FROM outer_t o WHERE EXISTS (SELECT 1 FROM inner_t i WHERE i.k=o.k AND i.v>o.x) ORDER BY o.id"
        }
        "in" => {
            "SELECT o.id FROM outer_t o WHERE o.k IN (SELECT i.k FROM inner_t i WHERE i.v>o.x) ORDER BY o.id"
        }
        "scalar" => {
            "SELECT o.id,(SELECT MAX(i.v) FROM inner_t i WHERE i.k=o.k) FROM outer_t o ORDER BY o.id, o.k"
        }
        _ => panic!("unknown scenario"),
    };
    let root = temp_path("runs");
    std::fs::create_dir(&root).unwrap();
    crate::execute::TEST_SPILL_ROOT.with(|slot| *slot.borrow_mut() = Some(root.clone()));
    let producer = std::thread::current().id();
    let counts = std::rc::Rc::new(std::cell::Cell::new([0u64; 3]));
    for (i, kind) in [
        GateKind::HashJoinBuild,
        GateKind::SortRun,
        GateKind::CandidateRead,
    ]
    .into_iter()
    .enumerate()
    {
        let counts = counts.clone();
        install_gate(
            kind,
            Box::new(move || {
                assert_eq!(producer, std::thread::current().id());
                let mut c = counts.get();
                c[i] += 1;
                counts.set(c);
            }),
        );
    }
    if layout.is_some() {
        phases::begin_layout();
    }
    let phases = std::env::var_os("C08_PHASES").map(|_| phases::Recording::start(true));
    let reply = measure(
        &mut session,
        &label,
        statement,
        (label == "join_disk").then_some(128 * 1024),
        (threshold > 0).then_some(threshold),
    );
    clear_gates();
    if let Some(layout) = &layout {
        phases::report(layout);
        let mut expected: Vec<_> = (1i64..=i64::try_from(size).unwrap())
            .map(|i| ((i % 19 != 0).then_some(i % 251), i % 97))
            .collect();
        expected.sort_unstable();
        let mut actual: Vec<_> = reply
            .rows
            .iter()
            .map(|row| match row.as_slice() {
                [Cell::Null, Cell::Int(v)] => (None, *v),
                [Cell::Int(k), Cell::Int(v)] if width == 0 => (Some(*k), *v),
                [Cell::Text(k), Cell::Int(v)] if width > 0 => {
                    assert!(k.len() == width && k.bytes().all(|b| b.is_ascii_digit()));
                    (Some(k.parse::<i64>().unwrap()), *v)
                }
                _ => panic!("unexpected k,v"),
            })
            .collect();
        if label == "sort_control" {
            actual.sort_unstable();
        }
        let oracle = if label == "page" {
            &expected[30..50]
        } else {
            &expected[..]
        };
        assert!(actual == oracle, "synthetic rows differ");
    }
    let bag_hash = || {
        let _timer = phases::enter("hash");
        let mut rows: Vec<_> = reply
            .rows
            .iter()
            .map(|row| serde_json::to_vec(row).unwrap())
            .collect();
        rows.sort_unstable();
        result_value_hash(&rows)
    };
    if let Some(recording) = phases {
        let multiset = bag_hash();
        let times = recording.finish();
        let calibration = phases::Recording::start(true);
        for _ in 0..10000 {
            let _empty = phases::enter("empty");
        }
        let empty = calibration.finish();
        println!(
            "C08_PHASES {}",
            serde_json::json!({"phases":times,"multiset":multiset,
            "empty_hook":empty["empty"],"producer_only":true})
        );
    } else if layout.is_some() {
        println!("C08_BAG {}", bag_hash());
    }
    assert!(!reply.rows.is_empty());
    if label == "sort" || label == "sort_disk" {
        assert_eq!(reply.rows.len(), size);
        println!(
            "C08_PAGE {}",
            result_value_hash(&reply.rows[30..50].to_vec())
        );
    }
    if label == "page" {
        println!("C08_PAGE {}", result_value_hash(&reply.rows));
    }
    if label == "scan" {
        assert_eq!(
            reply.rows,
            vec![vec![
                Cell::Int(94737),
                Cell::Int((1..=100000).filter(|x| x % 19 != 0).map(|x| x % 97).sum())
            ]]
        );
    }
    std::fs::remove_dir(root).unwrap();
    println!(
        "C08_END {}",
        serde_json::json!({"empty":true,"hooks":counts.get(),"host":std::thread::available_parallelism().unwrap().get()})
    );
}

// Exclusive producer intervals: pause the parent during each synchronous callback.
#[cfg(target_os = "linux")]
pub(crate) mod phases {
    use std::{
        cell::RefCell,
        collections::BTreeMap,
        sync::atomic::{AtomicBool, Ordering},
        time::Instant,
    };
    type Times = BTreeMap<&'static str, [u64; 3]>;
    struct Trace {
        active: Option<&'static str>,
        wall: Instant,
        cpu: u64,
        totals: Times,
    }
    thread_local! { static TRACE: RefCell<Option<Trace>> = const { RefCell::new(None) }; }
    // Only enabled in the single-test, single-query benchmark process.
    static ISOLATED: AtomicBool = AtomicBool::new(false);

    // One query per process. Workers report only cold deliveries, never thread time.
    static LAYOUT: AtomicBool = AtomicBool::new(false);
    static COLD: std::sync::Mutex<(u64, u64, std::collections::BTreeSet<u64>)> =
        std::sync::Mutex::new((0, 0, std::collections::BTreeSet::new()));
    thread_local! { static HOT: std::cell::Cell<(u64,u64)> = const { std::cell::Cell::new((0,0)) }; }
    thread_local! { static OUTPUT: std::cell::Cell<u64> = const { std::cell::Cell::new(0) }; }
    pub(super) fn begin_layout() {
        LAYOUT.store(true, Ordering::Relaxed);
    }
    pub(crate) fn delivery(id: Option<u64>, rows: u32) {
        if !LAYOUT.load(Ordering::Relaxed) {
            return;
        }
        if let Some(id) = id {
            let mut cold = COLD.lock().unwrap();
            cold.0 += u64::from(rows);
            cold.1 += 1;
            cold.2.insert(id);
        } else {
            let (rows0, n) = HOT.get();
            HOT.set((rows0 + u64::from(rows), n + 1));
        }
    }
    pub(super) fn report(layout: &str) {
        LAYOUT.store(false, Ordering::Relaxed);
        let cold = COLD.lock().unwrap();
        let (rows, n) = HOT.get();
        println!(
            "C08_LAYOUT {}",
            serde_json::json!({"layout": layout,"cold_rows":cold.0,"cold_morsels":cold.1,
            "cold_blocks":cold.2.len(),"input_batches":n+cold.1,"output_batches":OUTPUT.get(),"hot_rows":rows,"hot_morsels":n})
        );
    }

    pub(crate) fn scan_phase(key: &'static str) -> Option<Interval> {
        if !LAYOUT.load(Ordering::Relaxed) || !TRACE.with_borrow(Option::is_some) {
            return None;
        }
        enter(key)
    }

    pub(crate) fn cpu_ns() -> u64 {
        let mut t = libc::timespec {
            tv_sec: 0,
            tv_nsec: 0,
        };
        // SAFETY: t is live and writable and the clock only reads this thread's CPU usage.
        assert_eq!(
            unsafe { libc::clock_gettime(libc::CLOCK_THREAD_CPUTIME_ID, &mut t) },
            0
        );
        t.tv_sec as u64 * 1_000_000_000 + t.tv_nsec as u64
    }

    impl Trace {
        fn switch(&mut self, next: Option<&'static str>) -> Option<&'static str> {
            let now = Instant::now();
            let cpu = cpu_ns();
            if let Some(key) = self.active {
                let entry = self.totals.get_mut(key).unwrap();
                entry[0] += now.duration_since(self.wall).as_nanos() as u64;
                entry[1] += cpu - self.cpu;
            }
            self.wall = now;
            self.cpu = cpu;
            std::mem::replace(&mut self.active, next)
        }
    }

    pub(crate) struct Recording(bool);
    impl Recording {
        pub(super) fn start(isolated: bool) -> Self {
            TRACE.with_borrow_mut(|slot| {
                assert!(slot.is_none());
                *slot = Some(Trace {
                    active: None,
                    wall: Instant::now(),
                    cpu: cpu_ns(),
                    totals: Times::new(),
                });
            });
            if isolated {
                ISOLATED.store(true, Ordering::SeqCst);
            }
            Self(isolated)
        }
        pub(super) fn finish(self) -> Times {
            TRACE.with_borrow_mut(|slot| {
                let trace = slot.take().unwrap();
                assert!(trace.active.is_none());
                trace.totals
            })
        }
    }
    impl Drop for Recording {
        fn drop(&mut self) {
            if self.0 {
                ISOLATED.store(false, Ordering::SeqCst);
            }
            TRACE.with_borrow_mut(|slot| *slot = None);
        }
    }
    pub(crate) struct Interval(Option<&'static str>);
    pub(crate) fn enter(key: &'static str) -> Option<Interval> {
        if key == "reply" && LAYOUT.load(Ordering::Relaxed) {
            OUTPUT.set(OUTPUT.get() + 1);
        }
        TRACE.with_borrow_mut(|slot| {
            let Some(trace) = slot else {
                assert!(
                    !ISOLATED.load(Ordering::SeqCst),
                    "operator hook outside producer"
                );
                return None;
            };
            // Record every callback, time a sparse subset within each scan.
            let key = match (trace.active, key) {
                (Some("hot"), "prepare") => "hot_prepare",
                (Some("hot"), "topn") => "hot_topn",
                (Some("hot"), "reply") => "hot_reply",
                (Some("hot"), "projection") => "hot_projection",
                (Some("hot"), "decode") => "hot_decode",
                (Some("cold"), "prepare") => "cold_prepare",
                (Some("cold"), "topn") => "cold_topn",
                (Some("cold"), "reply") => "cold_reply",
                (Some("cold"), "projection") => "cold_projection",
                (Some("cold"), "decode") => "cold_decode",
                _ => key,
            };
            let entry = trace.totals.entry(key).or_default();
            entry[2] += 1;
            if key.starts_with("hot_") && entry[2] % 256 != 1
                || key.starts_with("cold_") && entry[2] % 5 != 1
            {
                return None;
            }
            Some(Interval(trace.switch(Some(key))))
        })
    }
    impl Drop for Interval {
        fn drop(&mut self) {
            TRACE.with_borrow_mut(|slot| {
                slot.as_mut().unwrap().switch(self.0);
            });
        }
    }
    #[test]
    fn cleanup_on_unwind_and_rerun() {
        let panic = std::panic::catch_unwind(|| {
            let _record = Recording::start(false);
            let _outer = enter("input");
            let _inner = enter("reply");
            panic!("injected failure");
        });
        assert!(panic.is_err());
        assert!(enter("input").is_none());
        let record = Recording::start(false);
        {
            let _timer = enter("reply");
        }
        let times = record.finish();
        assert_eq!(times.len(), 1);
        assert_eq!(times["reply"][2], 1);
        assert!(enter("reply").is_none());
    }
}

type JoinFault = fn(&AtomicBool) -> crate::types::Result<()>;
thread_local! {
    pub(crate) static JOIN_TIMES: std::cell::Cell<(u64,u64)> = const { std::cell::Cell::new((0,0)) };
    pub(crate) static CANCEL_SPILL: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    pub(crate) static JOIN_FAULT: std::cell::Cell<Option<JoinFault>> = const { std::cell::Cell::new(None) };
    pub(crate) static JOIN_TASKS: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

#[test]
#[ignore = "requires isolated process for CPU and spill accounting"]
fn c08_hash_join_matrix() {
    let path = temp_path("hash-matrix");
    let root = temp_path("join-spill");
    std::fs::create_dir(&root).unwrap();
    let mut engine = Engine::open(&path).unwrap();
    engine.stop_column_maintenance_for_test();
    let mut session = engine.session();
    for stmt in [
        "CREATE TABLE singleton(id INT)",
        "INSERT INTO singleton VALUES (1)",
        "CREATE TABLE p(k INT, v INT)",
        "CREATE TABLE b(k INT, v INT)",
    ] {
        sql(&mut session, stmt);
    }
    // Keep the same keys and row counts in the hot layer. Concurrent cold
    // block delivery can reorder the input before bucket construction.
    for (table, n, null_every, keys) in [("p", 22000, 41, 11000), ("b", 20000, 37, 10000)] {
        for start in (1..=n).step_by(1000) {
            let values = (start..start + 1000)
                .map(|row| {
                    if row % null_every == 0 {
                        format!("(NULL,{row})")
                    } else {
                        format!("({},{row})", row % keys)
                    }
                })
                .collect::<Vec<_>>()
                .join(",");
            sql(
                &mut session,
                &format!("INSERT INTO {table} VALUES {values}"),
            );
        }
    }
    let pool = CpuPool::shared();
    let clean = || {
        assert_eq!(pool.active_for_test(), 0);
        assert_eq!(crate::execute::spill_used_bytes(), 0);
        assert!(std::fs::read_dir(&root).unwrap().next().is_none());
        println!("C08_CLEAN permits=0 spill=0 empty=true");
    };
    let inner = "SELECT p.v,b.v FROM p JOIN b ON p.k=b.k";
    let mut cases = vec![
        ("pairs", inner.to_owned()),
        ("limit", format!("{inner} LIMIT 7")),
        ("small", format!("{inner} AND p.v+b.v=2")),
    ];
    for kind in ["INNER", "LEFT", "RIGHT", "FULL"] {
        cases.push((
            kind,
            format!("SELECT p.v,b.v FROM p {kind} JOIN b ON p.k=b.k AND p.v>b.v ORDER BY p.v,b.v"),
        ));
    }
    // A single outer source selects batch EXISTS. A one-row cross product
    // preserves cardinality and selects the decorrelated Semi/Anti join.
    for (kind, op) in [("SEMI", ""), ("ANTI", "NOT")] {
        cases.push((
            kind,
            format!(
                "SELECT p.v FROM p CROSS JOIN singleton WHERE {op} EXISTS (SELECT 1 FROM b WHERE b.k=p.k) ORDER BY p.v"
            ),
        ));
    }
    let mut pairs = None;
    let mut pair_bag = None;
    let mut ordered = std::collections::BTreeMap::new();
    for spill in [None, Some(128 * 1024)] {
        let mode = if spill.is_some() { "disk" } else { "memory" };
        for (kind, stmt) in &cases {
            crate::execute::TEST_SPILL_ROOT.with_borrow_mut(|s| *s = Some(root.clone()));
            let reply = measure(&mut session, &format!("{mode}_{kind}"), stmt, spill, None);
            clean();
            let expected = match *kind {
                "pairs" => 37973,
                "limit" => 7,
                "small" => 1,
                "INNER" => 18987,
                "LEFT" => 31230,
                "RIGHT" => 20001,
                "FULL" => 32244,
                "SEMI" => 19513,
                "ANTI" => 2487,
                _ => unreachable!(),
            };
            assert_eq!(reply.rows.len(), expected, "{kind}");
            assert_eq!(LAST_WORKERS_USED.get(), 0, "unexpected scan lane: {kind}");
            assert_eq!(LAST_STATS.get().0 > 0, spill.is_some(), "{kind}");
            assert_eq!(
                JOIN_TASKS.get(),
                if spill.is_none() {
                    pool.limit() as u64 - 1
                } else {
                    0
                },
                "{kind}"
            );
            match *kind {
                "pairs" => {
                    let mut bag: Vec<_> = reply
                        .rows
                        .iter()
                        .map(|r| serde_json::to_vec(r).unwrap())
                        .collect();
                    bag.sort_unstable();
                    let digest = result_value_hash(&bag);
                    println!("C08_JOIN_BAG {mode} {digest}");
                    assert_eq!(pair_bag.get_or_insert(digest.clone()), &digest);
                    pairs = Some(reply);
                }
                "limit" => assert_eq!(reply.rows, pairs.as_ref().unwrap().rows[..7]),

                _ => {
                    let hash = result_hash(&reply);
                    assert_eq!(ordered.entry(kind).or_insert(hash.clone()), &hash);
                }
            }
        }
        for fault in ["budget", "cap", "cancel", "worker", "panic"] {
            if (fault == "cap" && spill.is_none())
                || (matches!(fault, "worker" | "panic") && (spill.is_some() || pool.limit() == 1))
            {
                continue;
            }
            let parent = Budget::new(if fault == "budget" {
                1
            } else {
                512 * 1024 * 1024
            });
            TEST_PARENT_BUDGET.with_borrow_mut(|s| *s = Some(parent.clone()));
            crate::execute::TEST_SPILL_ROOT.with_borrow_mut(|s| *s = Some(root.clone()));
            crate::execute::spill::TEST_FORCE_JOIN_SPILL_BYTES.set(spill);
            match fault {
                "cap" => crate::execute::TEST_SPILL_CAP.set(Some(1)),
                "worker" => JOIN_FAULT.set(Some(|_| {
                    Err(crate::types::Error::resource("injected build error"))
                })),
                "panic" => JOIN_FAULT.set(Some(|_| panic!("injected build panic"))),
                "cancel" if spill.is_some() => CANCEL_SPILL.set(true),
                "cancel" if pool.limit() > 1 => JOIN_FAULT.set(Some(|cancel| {
                    cancel.store(true, Ordering::Release);
                    Ok(())
                })),
                "cancel" => {
                    let cancel = session.cancel.clone();
                    install_gate(
                        GateKind::HashJoinBuild,
                        Box::new(move || cancel.store(true, Ordering::Release)),
                    );
                }
                _ => {}
            }
            let err = session.execute(inner, &[], false).unwrap_err();
            assert!(!CANCEL_SPILL.get());
            println!(
                "C08_JOIN_FAILURE mode={mode} fault={fault} error={err:?} used={}",
                parent.used()
            );
            match fault {
                "cancel" => assert_eq!((err.code, err.state), (1317, "70100")),
                "panic" => assert!(err.message.contains("morsel worker panicked")),
                _ => assert_eq!((err.code, err.state), (1037, "HY001")),
            }
            if fault == "worker" {
                assert_eq!(err.message, "injected build error");
            }
            assert_eq!(parent.used(), 0);
            clean();
            clear_gates();
            JOIN_FAULT.set(None);
            session.cancel.store(false, Ordering::Release);
            crate::execute::TEST_SPILL_CAP.set(None);
            if fault == "panic" {
                // Scheduler panics are fatal storage errors. The session must
                // reject work until the engine is reopened.
                assert!(err.fatal);
                let stopped = session.execute(inner, &[], false).unwrap_err();
                assert!(stopped.fatal && stopped.message.contains("engine stopped"));
                println!("C08_JOIN_STOPPED {stopped:?}");
                clean();
                drop(session);
                drop(engine);
                engine = Engine::open(&path).unwrap();
                engine.stop_column_maintenance_for_test();
                session = engine.session();
            }
            crate::execute::TEST_SPILL_ROOT.with_borrow_mut(|s| *s = Some(root.clone()));
            let rerun = measure(
                &mut session,
                &format!("{mode}_{fault}_retry"),
                inner,
                spill,
                None,
            );
            assert_eq!(result_hash(&rerun), result_hash(pairs.as_ref().unwrap()));
            clean();
        }
    }
    drop(session);
    drop(engine);
    std::fs::remove_dir(root).unwrap();
    std::fs::remove_dir_all(path).unwrap();
}
