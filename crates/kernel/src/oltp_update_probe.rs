//! Manual phase split for autocommit column updates. Not part of `make check`.
use std::sync::{Arc, Barrier};
use std::time::{Duration, Instant};

use crate::engine::{Engine, TransactionIsolation};
use crate::write_phase::{self, Sample};

fn exec(session: &mut crate::engine::Session, sql: &str) {
    session
        .execute(sql, &[], false)
        .unwrap_or_else(|error| panic!("{sql}: {} ({})", error.message, error.code));
}

fn load(session: &mut crate::engine::Session, rows: i64) {
    exec(
        session,
        "CREATE TABLE sbtest (id INT PRIMARY KEY, k INT, c VARCHAR(32), pad VARCHAR(16))",
    );
    let mut start = 1;
    while start <= rows {
        let end = (start + 99).min(rows);
        let mut sql = String::from("INSERT INTO sbtest VALUES ");
        for id in start..=end {
            if id != start {
                sql.push(',');
            }
            sql.push_str(&format!("({id},{id},'r{id}','p')"));
        }
        exec(session, &sql);
        start = end + 1;
    }
}

fn percentile(samples: &mut [Duration], pct: usize) -> Duration {
    if samples.is_empty() {
        return Duration::ZERO;
    }
    samples.sort_unstable();
    samples[(samples.len() - 1) * pct / 100]
}

fn phase_line(samples: &[Sample]) -> String {
    if samples.is_empty() {
        return "phases=none".into();
    }
    let n = samples.len() as u128;
    let avg = |pick: fn(&Sample) -> Duration| {
        Duration::from_nanos(
            u64::try_from(
                samples
                    .iter()
                    .map(|sample| pick(sample).as_nanos())
                    .sum::<u128>()
                    / n,
            )
            .unwrap_or(u64::MAX),
        )
    };
    let shared = samples.iter().filter(|sample| sample.shared).count();
    format!(
        "n={n} shared={shared} logical_avg={:?} admit_avg={:?} exec_avg={:?} commit_avg={:?}",
        avg(|sample| sample.logical),
        avg(|sample| sample.admit),
        avg(|sample| sample.exec),
        avg(|sample| sample.commit),
    )
}

fn run(
    engine: &Arc<Engine>,
    threads: usize,
    each: usize,
    point: bool,
) -> (Duration, Vec<Duration>, Vec<Sample>) {
    write_phase::reset();
    let barrier = Arc::new(Barrier::new(threads));
    let mut workers = Vec::with_capacity(threads);
    for thread in 0..threads {
        let engine = Arc::clone(engine);
        let barrier = Arc::clone(&barrier);
        workers.push(std::thread::spawn(move || {
            let mut session = engine.session();
            barrier.wait();
            let mut walls = Vec::with_capacity(each);
            for step in 0..each {
                let id = 1 + thread + step * threads;
                let sql = if point {
                    format!("UPDATE sbtest SET k = k + 1 WHERE id = {id}")
                } else {
                    format!("UPDATE sbtest SET pad = 'z' WHERE c = 'r{id}'")
                };
                let started = Instant::now();
                session
                    .execute(&sql, &[], false)
                    .map_err(|error| format!("{sql}: {} ({})", error.message, error.code))?;
                walls.push(started.elapsed());
            }
            Ok::<_, String>(walls)
        }));
    }
    let started = Instant::now();
    let mut walls = Vec::new();
    for worker in workers {
        walls.extend(
            worker
                .join()
                .expect("worker panicked")
                .expect("update failed"),
        );
    }
    (started.elapsed(), walls, write_phase::take())
}

fn report(label: &str, elapsed: Duration, mut walls: Vec<Duration>, phases: &[Sample]) {
    let ops = walls.len();
    let qps = ops as f64 / elapsed.as_secs_f64();
    eprintln!(
        "oltp_probe {label} ops={ops} wall={elapsed:?} qps={qps:.1} p50={:?} p100={:?} {}",
        percentile(&mut walls, 50),
        percentile(&mut walls, 100),
        phase_line(phases)
    );
}

#[test]
#[ignore = "manual phase split for the 20-way autocommit UPDATE probe"]
fn autocommit_column_update_phases() {
    write_phase::set_enabled(true);
    let path = std::env::temp_dir().join(format!(
        "mors-oltp-update-probe-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos()
    ));
    let _ = std::fs::remove_dir_all(&path);
    let engine = Engine::open_service(&path, TransactionIsolation::ReadCommitted, false)
        .expect("open service");
    let mut session = engine.session();
    load(&mut session, 10_000);
    drop(session);
    write_phase::reset();

    let (elapsed, walls, phases) = run(&engine, 1, 20, true);
    report("pk_threads=1", elapsed, walls, &phases);
    let single_p50 = {
        let mut walls = phases
            .iter()
            .map(|sample| sample.exec + sample.commit + sample.admit + sample.logical)
            .collect::<Vec<_>>();
        percentile(&mut walls, 50)
    };
    let each = if single_p50 > Duration::from_millis(500) {
        2
    } else {
        8
    };
    let (elapsed, walls, phases) = run(&engine, 20, each, true);
    report("pk_threads=20", elapsed, walls, &phases);
    let (elapsed, walls, phases) = run(&engine, 1, 5, false);
    report("non_pk_threads=1", elapsed, walls, &phases);
    let (elapsed, walls, phases) = run(&engine, 20, 2, false);
    report("non_pk_threads=20", elapsed, walls, &phases);

    drop(engine);
    let _ = std::fs::remove_dir_all(&path);
}

#[test]
fn non_point_autocommit_update_locks_matched_row() {
    let path = std::env::temp_dir().join(format!(
        "mors-oltp-update-pin-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos()
    ));
    let _ = std::fs::remove_dir_all(&path);
    let engine = Engine::open_service(&path, TransactionIsolation::ReadCommitted, false)
        .expect("open service");
    let mut session = engine.session();
    exec(&mut session, "SET lock_wait_timeout=2");
    exec(
        &mut session,
        "CREATE TABLE sbtest (id INT PRIMARY KEY, k INT, c VARCHAR(32), pad VARCHAR(16))",
    );
    exec(
        &mut session,
        "INSERT INTO sbtest VALUES (1,0,'a','p'),(2,0,'a','p'),(3,0,'b','p'),(4,0,'d','p')",
    );
    let missed = session
        .execute("UPDATE sbtest SET pad='z' WHERE c='missing'", &[], false)
        .expect("missing update");
    assert_eq!(missed.affected, 0);
    exec(&mut session, "UPDATE sbtest SET k=7 WHERE c='a'");
    let rows = session
        .execute(
            "SELECT id, k FROM sbtest WHERE c='a' ORDER BY id",
            &[],
            false,
        )
        .expect("read multi");
    assert_eq!(rows.rows.len(), 2);
    assert_eq!(rows.rows[0][1], crate::types::Cell::Int(7));
    assert_eq!(rows.rows[1][1], crate::types::Cell::Int(7));

    let barrier = Arc::new(Barrier::new(2));
    let mut workers = Vec::new();
    for (thread, key) in [(0, "b"), (1, "d")] {
        let engine = Arc::clone(&engine);
        let barrier = Arc::clone(&barrier);
        workers.push(std::thread::spawn(move || {
            let mut session = engine.session();
            exec(&mut session, "SET lock_wait_timeout=2");
            barrier.wait();
            exec(
                &mut session,
                &format!("UPDATE sbtest SET pad='t{thread}' WHERE c='{key}'"),
            );
        }));
    }
    for worker in workers {
        worker.join().expect("worker panicked");
    }
    let pads = session
        .execute(
            "SELECT pad FROM sbtest WHERE c IN ('b','d') ORDER BY c",
            &[],
            false,
        )
        .expect("read pads");
    assert_eq!(pads.rows[0][0], crate::types::Cell::Text("t0".into()));
    assert_eq!(pads.rows[1][0], crate::types::Cell::Text("t1".into()));

    let barrier = Arc::new(Barrier::new(2));
    let mut workers = Vec::new();
    for _ in 0..2 {
        let engine = Arc::clone(&engine);
        let barrier = Arc::clone(&barrier);
        workers.push(std::thread::spawn(move || {
            let mut session = engine.session();
            exec(&mut session, "SET lock_wait_timeout=2");
            barrier.wait();
            session
                .execute("UPDATE sbtest SET k=k+1 WHERE c='b'", &[], false)
                .map(|reply| reply.affected)
                .expect("same row update")
        }));
    }
    let affected = workers
        .into_iter()
        .map(|worker| worker.join().expect("worker panicked"))
        .sum::<u64>();
    assert_eq!(affected, 2);
    let value = session
        .execute("SELECT k FROM sbtest WHERE id=3", &[], false)
        .expect("read k");
    assert_eq!(value.rows[0][0], crate::types::Cell::Int(2));
    drop(engine);
    let _ = std::fs::remove_dir_all(&path);
}

#[test]
fn non_point_autocommit_update_pins_negative_primary_keys() {
    let path = std::env::temp_dir().join(format!(
        "mors-oltp-update-neg-pk-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos()
    ));
    let _ = std::fs::remove_dir_all(&path);
    let engine = Engine::open_service(&path, TransactionIsolation::ReadCommitted, false)
        .expect("open service");
    let mut session = engine.session();
    exec(&mut session, "SET lock_wait_timeout=2");
    exec(
        &mut session,
        "CREATE TABLE sbtest (id BIGINT PRIMARY KEY, k INT, c INT, pad VARCHAR(16))",
    );
    exec(
        &mut session,
        &format!(
            "INSERT INTO sbtest VALUES ({},0,-5,'p'),(-1,0,-1,'p')",
            i64::MIN
        ),
    );
    let barrier = Arc::new(Barrier::new(2));
    let mut workers = Vec::new();
    for (thread, c) in [(0, -5), (1, -1)] {
        let engine = Arc::clone(&engine);
        let barrier = Arc::clone(&barrier);
        workers.push(std::thread::spawn(move || {
            let mut session = engine.session();
            exec(&mut session, "SET lock_wait_timeout=2");
            barrier.wait();
            exec(
                &mut session,
                &format!("UPDATE sbtest SET k = k + 1, pad = 't{thread}' WHERE c = {c}"),
            );
        }));
    }
    for worker in workers {
        worker.join().expect("worker panicked");
    }
    let rows = session
        .execute("SELECT id, k, pad FROM sbtest ORDER BY id", &[], false)
        .expect("read updated rows");
    assert_eq!(
        rows.rows,
        vec![
            vec![
                crate::types::Cell::Int(i64::MIN),
                crate::types::Cell::Int(1),
                crate::types::Cell::Text("t0".into()),
            ],
            vec![
                crate::types::Cell::Int(-1),
                crate::types::Cell::Int(1),
                crate::types::Cell::Text("t1".into()),
            ],
        ]
    );
    drop(engine);
    let _ = std::fs::remove_dir_all(&path);
}

#[test]
fn non_pk_indexed_char_update_uses_secondary_index_and_row_locks() {
    let path = std::env::temp_dir().join(format!(
        "mors-oltp-update-idx-char-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos()
    ));
    let _ = std::fs::remove_dir_all(&path);
    let engine = Engine::open_service(&path, TransactionIsolation::ReadCommitted, false)
        .expect("open service");
    let mut session = engine.session();
    exec(
        &mut session,
        "CREATE TABLE sbtest_idx (id INT PRIMARY KEY, k INT, c CHAR(32), pad CHAR(16), INDEX idx_c (c))",
    );
    exec(
        &mut session,
        "INSERT INTO sbtest_idx VALUES (1,1,'key-one','p'),(2,2,'key-two','p')",
    );
    crate::exec_guard::reset_stats();
    exec(
        &mut session,
        "UPDATE sbtest_idx SET pad = 'upd-1' WHERE c = 'key-one'",
    );
    assert!(
        crate::exec_guard::snapshot_stats().secondary_index_lookups >= 1,
        "expected secondary index lookup on indexed CHAR column update"
    );
    let barrier = Arc::new(Barrier::new(2));
    let mut workers = Vec::new();
    for (thread, key) in [(0, "key-one"), (1, "key-two")] {
        let engine = Arc::clone(&engine);
        let barrier = Arc::clone(&barrier);
        workers.push(std::thread::spawn(move || {
            let mut session = engine.session();
            exec(&mut session, "SET lock_wait_timeout=2");
            barrier.wait();
            exec(
                &mut session,
                &format!("UPDATE sbtest_idx SET k = k + 1, pad = 't{thread}' WHERE c = '{key}'"),
            );
        }));
    }
    for worker in workers {
        worker.join().expect("worker panicked");
    }
    let rows = session
        .execute("SELECT id, k, pad FROM sbtest_idx ORDER BY id", &[], false)
        .expect("read updated rows");
    assert_eq!(
        rows.rows,
        vec![
            vec![
                crate::types::Cell::Int(1),
                crate::types::Cell::Int(2),
                crate::types::Cell::Text("t0".into()),
            ],
            vec![
                crate::types::Cell::Int(2),
                crate::types::Cell::Int(3),
                crate::types::Cell::Text("t1".into()),
            ],
        ]
    );
    drop(engine);
    let _ = std::fs::remove_dir_all(&path);
}
