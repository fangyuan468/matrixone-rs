//! RC column writers use real independent SQL sessions and a persistent store.
use super::*;
use crate::storage::{column_layout, column_mvcc::CommitOutcome};
use std::sync::{Barrier, mpsc};

fn sql(s: &mut Session, text: &str) -> Reply {
    s.execute(text, &[], false)
        .unwrap_or_else(|e| panic!("{text}: {e:?}"))
}
fn path(name: &str) -> std::path::PathBuf {
    std::env::temp_dir().join(format!(
        "mors-r14-{name}-{}-{:?}",
        std::process::id(),
        std::thread::current().id()
    ))
}
fn rc(engine: &Arc<Engine>) -> Session {
    let mut session = engine.session();
    sql(
        &mut session,
        "SET SESSION transaction_isolation = 'READ-COMMITTED'",
    );
    session
}
fn seal(engine: &Engine) {
    let snapshot = engine.db.begin_read().unwrap();
    let view = View::Read(&snapshot, 0, None);
    let _access = view.column_access();
    let schema = view.schema("default.t").unwrap();
    drop(_access);
    drop(snapshot);
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        match column_layout::try_auto_seal_table(
            &engine.db,
            0,
            schema.id.unwrap(),
            &schema.primary,
            2,
            65536,
            column_layout::SealBudget {
                max_rows: 100,
                max_bytes: 65536,
                max_blocks: 10,
            },
        )
        .unwrap()
        {
            Some(CommitOutcome::Committed(_)) => break,
            None => {
                assert!(Instant::now() < deadline, "sealing remained busy");
                std::thread::sleep(Duration::from_millis(10));
            }
            Some(_) => panic!("initial sealing was rejected or its result is unknown"),
        }
    }
}
fn generation(engine: &Engine) -> u64 {
    let snapshot = engine.db.begin_read().unwrap();
    let view = View::Read(&snapshot, 0, None);
    let _access = view.column_access();
    let table = view.schema("default.t").unwrap().id.unwrap();
    crate::storage::column_catalog::catalog_snapshot(&snapshot, 0, table)
        .unwrap()
        .generation
}
fn check_catalog(engine: &Engine) {
    let tx = engine.db.begin_write().unwrap();
    let version = tx
        .open_table(FORMAT)
        .unwrap()
        .get("version")
        .unwrap()
        .unwrap()
        .value();
    crate::storage::column_catalog::inspect_sql_catalog(&tx, version).unwrap();
}

#[test]
fn cold_indexed_disjoint_writers_commit_and_reopen() {
    let path = path("disjoint");
    let engine = Engine::open_column_candidate(&path).unwrap();
    let mut a = rc(&engine);
    sql(
        &mut a,
        "CREATE TABLE t(id INT PRIMARY KEY AUTO_INCREMENT, k INT, v VARCHAR(20), INDEX k_1(k))",
    );
    sql(&mut a, "INSERT INTO t VALUES(1,10,'a'),(2,20,'b')");
    seal(&engine);
    sql(&mut a, "BEGIN");
    sql(&mut a, "UPDATE t SET k=11 WHERE id=1");
    assert!(engine.db.try_begin_write().unwrap().is_none());
    let snapshot = engine.db.begin_read().unwrap();
    let view = View::Read(&snapshot, 0, None);
    let access = view.column_access();
    let schema = view.schema("default.t").unwrap();
    drop(access);
    drop(snapshot);
    assert!(
        column_layout::try_auto_seal_table(
            &engine.db,
            0,
            schema.id.unwrap(),
            &schema.primary,
            1,
            65536,
            column_layout::SealBudget {
                max_rows: 100,
                max_bytes: 65536,
                max_blocks: 10
            },
        )
        .unwrap()
        .is_none()
    );
    let (sent, recv) = mpsc::channel();
    let other = engine.clone();
    let thread = std::thread::spawn(move || {
        let mut b = rc(&other);
        sql(&mut b, "BEGIN");
        sql(&mut b, "UPDATE t SET k=21 WHERE id=2");
        sql(&mut b, "INSERT INTO t VALUES(100,30,'c')");
        sql(&mut b, "COMMIT");
        sent.send(()).unwrap();
    });
    let completed = recv.recv_timeout(Duration::from_secs(10));
    sql(&mut a, "COMMIT");
    thread.join().unwrap();
    completed.expect("disjoint writer blocked behind uncommitted transaction");
    drop(a);
    check_catalog(&engine);
    drop(engine);
    let engine = Engine::open_column_candidate(&path).unwrap();
    let mut s = rc(&engine);
    assert_eq!(
        sql(&mut s, "SELECT id,k FROM t ORDER BY id").rows,
        vec![
            vec![Cell::Int(1), Cell::Int(11)],
            vec![Cell::Int(2), Cell::Int(21)],
            vec![Cell::Int(100), Cell::Int(30)]
        ]
    );
    assert_eq!(
        sql(&mut s, "SELECT id FROM t WHERE k=21").rows,
        vec![vec![Cell::Int(2)]]
    );
    check_catalog(&engine);
    drop(s);
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn same_key_wait_refresh_and_timeout() {
    let path = path("wait");
    let engine = Engine::open_column_candidate(&path).unwrap();
    let mut a = rc(&engine);
    sql(&mut a, "CREATE TABLE t(id INT PRIMARY KEY, v INT)");
    sql(&mut a, "INSERT INTO t VALUES(1,10),(2,20)");
    seal(&engine);
    sql(&mut a, "BEGIN");
    sql(&mut a, "UPDATE t SET v=v+1 WHERE id=1");
    let (started, ready) = mpsc::channel();
    let (done, result) = mpsc::channel();
    let other = engine.clone();
    let thread = std::thread::spawn(move || {
        let mut b = rc(&other);
        sql(&mut b, "BEGIN");
        started.send(()).unwrap();
        sql(&mut b, "UPDATE t SET v=v+1 WHERE id=1");
        sql(&mut b, "COMMIT");
        done.send(()).unwrap();
    });
    ready.recv_timeout(Duration::from_secs(5)).unwrap();
    assert!(result.recv_timeout(Duration::from_millis(200)).is_err());
    sql(&mut a, "COMMIT");
    result.recv_timeout(Duration::from_secs(10)).unwrap();
    thread.join().unwrap();
    assert_eq!(
        sql(&mut a, "SELECT v FROM t WHERE id=1").rows,
        vec![vec![Cell::Int(12)]]
    );
    sql(&mut a, "BEGIN");
    sql(&mut a, "UPDATE t SET v=99 WHERE id=1");
    let mut b = rc(&engine);
    sql(&mut b, "SET lock_wait_timeout=1");
    sql(&mut b, "BEGIN");
    assert_eq!(
        b.execute("UPDATE t SET v=100 WHERE id=1", &[], false)
            .unwrap_err()
            .code,
        1205
    );
    sql(&mut b, "ROLLBACK");
    sql(&mut a, "ROLLBACK");
    assert_eq!(
        sql(&mut b, "SELECT v FROM t WHERE id=1").rows,
        vec![vec![Cell::Int(12)]]
    );
    drop(b);
    drop(a);
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn unique_conflict_does_not_leak() {
    let path = path("unique");
    let engine = Engine::open_column_candidate(&path).unwrap();
    let mut a = rc(&engine);
    let mut b = rc(&engine);
    sql(
        &mut a,
        "CREATE TABLE t(id INT PRIMARY KEY, u VARCHAR(20), UNIQUE KEY u_1(u))",
    );
    sql(&mut a, "BEGIN");
    sql(&mut a, "INSERT INTO t VALUES(1,'same')");
    sql(&mut b, "BEGIN");
    let error = b
        .execute("INSERT INTO t VALUES(2,'same')", &[], false)
        .unwrap_err();
    assert!(error.code == 1205 || error.code == 1062, "{error:?}");
    sql(&mut b, "ROLLBACK");
    sql(&mut a, "COMMIT");
    let error = b
        .execute("INSERT INTO t VALUES(2,'same')", &[], false)
        .unwrap_err();
    assert_eq!(error.code, 1062);
    assert_eq!(
        sql(&mut a, "SELECT COUNT(*) FROM t").rows,
        vec![vec![Cell::Int(1)]]
    );
    drop(b);
    drop(a);
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn parallel_distinct_keys_and_reopen() {
    let path = path("stress");
    let engine = Engine::open_column_candidate(&path).unwrap();
    let mut s = rc(&engine);
    sql(
        &mut s,
        "CREATE TABLE t(id INT PRIMARY KEY, k INT, INDEX k_1(k))",
    );
    sql(&mut s, "INSERT INTO t VALUES(1,0),(2,0),(3,0),(4,0)");
    seal(&engine);
    let initial_generation = generation(&engine);
    engine
        .column_maintenance
        .as_ref()
        .unwrap()
        .configure_test(2, 2, Duration::from_millis(20));
    let barrier = Arc::new(Barrier::new(4));
    let mut threads = Vec::new();
    for id in 1..=4 {
        let engine = engine.clone();
        let barrier = barrier.clone();
        threads.push(std::thread::spawn(move || {
            let mut s = rc(&engine);
            barrier.wait();
            for n in 0..100 {
                sql(&mut s, "BEGIN");
                sql(&mut s, &format!("UPDATE t SET k=k+1 WHERE id={id}"));
                let key = id * 1000 + n;
                sql(&mut s, &format!("INSERT INTO t VALUES({key},{key})"));
                sql(&mut s, &format!("DELETE FROM t WHERE id={key}"));
                sql(&mut s, "COMMIT");
            }
        }));
    }
    for thread in threads {
        thread.join().unwrap();
    }
    let deadline = Instant::now() + Duration::from_secs(10);
    while generation(&engine) == initial_generation {
        assert!(
            Instant::now() < deadline,
            "background maintenance did not publish"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(
        sql(&mut s, "SELECT COUNT(*), SUM(k) FROM t").rows,
        vec![vec![Cell::Int(4), Cell::Int(400)]]
    );
    drop(s);
    check_catalog(&engine);
    drop(engine);
    let engine = Engine::open_column_candidate(&path).unwrap();
    let mut s = rc(&engine);
    assert_eq!(
        sql(&mut s, "SELECT COUNT(*), SUM(k) FROM t").rows,
        vec![vec![Cell::Int(4), Cell::Int(400)]]
    );
    assert_eq!(
        sql(&mut s, "SELECT COUNT(*) FROM t WHERE k=100").rows,
        vec![vec![Cell::Int(4)]]
    );
    check_catalog(&engine);
    drop(s);
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn maintenance_backs_off_for_readers_and_resumes_when_idle() {
    let path = path("maintenance-pacing");
    let engine = Engine::open_column_candidate(&path).unwrap();
    let mut s = rc(&engine);
    sql(&mut s, "CREATE TABLE t(id INT PRIMARY KEY, k INT)");
    sql(&mut s, "INSERT INTO t VALUES(1,10),(2,20),(3,30),(4,40)");
    let initial = generation(&engine);
    let readers: Vec<_> = (0..4).map(|_| engine.db.begin_read().unwrap()).collect();
    assert!(engine.db.foreground_busy());
    engine
        .column_maintenance
        .as_ref()
        .unwrap()
        .configure_test_pacing(2, 2, Duration::from_millis(20), true);
    std::thread::sleep(Duration::from_millis(1500));
    assert_eq!(
        generation(&engine),
        initial,
        "maintenance ignored busy readers"
    );
    let idle_at = Instant::now();
    drop(readers);
    let deadline = idle_at + Duration::from_secs(5);
    while generation(&engine) == initial {
        assert!(
            Instant::now() < deadline,
            "maintenance did not resume after readers left"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
    eprintln!("maintenance resumed after {:?}", idle_at.elapsed());
    drop(s);
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn maintenance_drains_multiple_batches_without_waiting_for_period() {
    let path = path("maintenance-drain");
    let engine = Engine::open_column_candidate(&path).unwrap();
    let mut s = rc(&engine);
    sql(&mut s, "CREATE TABLE t(id INT PRIMARY KEY, k INT)");
    let values = (1..=513)
        .map(|id| format!("({id},{id})"))
        .collect::<Vec<_>>()
        .join(",");
    sql(&mut s, &format!("INSERT INTO t VALUES {values}"));
    let initial = generation(&engine);
    std::thread::sleep(Duration::from_millis(250));
    engine
        .column_maintenance
        .as_ref()
        .unwrap()
        .configure_test_pacing(2, 100, Duration::from_secs(30), true);
    let deadline = Instant::now() + Duration::from_secs(10);
    while generation(&engine) < initial + 3 {
        assert!(
            Instant::now() < deadline,
            "maintenance did not drain the hot rows"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(
        sql(&mut s, "SELECT COUNT(*) FROM t").rows,
        vec![vec![Cell::Int(513)]]
    );
    drop(s);
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn foreground_activity_excludes_the_maintenance_thread() {
    let path = path("maintenance-activity");
    let engine = Engine::open_column_candidate(&path).unwrap();
    std::thread::sleep(Duration::from_millis(250));
    assert!(!engine.db.foreground_busy());
    let writer = engine.db.begin_write().unwrap();
    assert!(engine.db.foreground_busy());
    drop(writer);
    assert!(engine.db.foreground_busy());
    std::thread::sleep(Duration::from_millis(250));
    assert!(!engine.db.foreground_busy());
    let db = engine.db.clone();
    std::thread::spawn(move || {
        Database::mark_maintenance_thread();
        let readers: Vec<_> = (0..4).map(|_| db.begin_read().unwrap()).collect();
        let writer = db.begin_write().unwrap();
        assert!(!db.foreground_busy());
        drop((writer, readers));
        assert!(!db.foreground_busy());
    })
    .join()
    .unwrap();
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn rc_commit_invalidates_si_write_upgrade() {
    let path = path("si");
    let engine = Engine::open_column_candidate(&path).unwrap();
    let mut si = engine.session();
    let mut writer = rc(&engine);
    sql(&mut si, "CREATE TABLE t(id INT PRIMARY KEY, v INT)");
    sql(&mut si, "INSERT INTO t VALUES(1,10),(2,20)");
    sql(&mut si, "BEGIN");
    sql(&mut si, "SELECT * FROM t");
    sql(&mut writer, "UPDATE t SET v=21 WHERE id=2");
    assert_eq!(
        si.execute("UPDATE t SET v=11 WHERE id=1", &[], false)
            .unwrap_err()
            .code,
        20619
    );
    sql(&mut si, "ROLLBACK");
    drop(si);
    drop(writer);
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn crash_with_overlapping_rc_transactions() {
    const ENV: &str = "MORS_R14_RC_CRASH_PATH";
    if let Some(path) = std::env::var_os(ENV) {
        let engine = Engine::open_column_candidate(Path::new(&path)).unwrap();
        let mut a = rc(&engine);
        let mut b = rc(&engine);
        sql(&mut a, "BEGIN");
        sql(&mut a, "UPDATE t SET k=11 WHERE id=1");
        sql(&mut b, "BEGIN");
        sql(&mut b, "UPDATE t SET k=21 WHERE id=2");
        sql(&mut b, "COMMIT");
        std::fs::write(Path::new(&path).join("ready"), b"committed").unwrap();
        loop {
            std::thread::park();
        }
    }
    for mode in ["before", "after"] {
        let path = path(mode);
        {
            let engine = Engine::open_column_candidate(&path).unwrap();
            let mut s = rc(&engine);
            sql(
                &mut s,
                "CREATE TABLE t(id INT PRIMARY KEY, k INT, INDEX k_1(k))",
            );
            sql(&mut s, "INSERT INTO t VALUES(1,10),(2,20)");
            seal(&engine);
        }
        let mut command = std::process::Command::new(std::env::current_exe().unwrap());
        command
            .arg("--exact")
            .arg("engine::column_concurrency_tests::crash_with_overlapping_rc_transactions")
            .env(ENV, &path)
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null());
        if mode == "before" {
            command.env("MORS_TEST_COLUMN_SQL_BEFORE_PUBLISH", path.join("ready"));
        }
        let mut child = command.spawn().unwrap();
        let deadline = Instant::now() + Duration::from_secs(30);
        while !path.join("ready").exists() {
            assert!(
                child.try_wait().unwrap().is_none(),
                "child failed before {mode} checkpoint"
            );
            if Instant::now() >= deadline {
                child.kill().unwrap();
                child.wait().unwrap();
                panic!("child did not reach {mode} checkpoint");
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        child.kill().unwrap();
        child.wait().unwrap();
        let engine = Engine::open_column_candidate(&path).unwrap();
        let mut s = rc(&engine);
        let k = if mode == "after" { 21 } else { 20 };
        assert_eq!(
            sql(&mut s, "SELECT id,k FROM t ORDER BY id").rows,
            vec![
                vec![Cell::Int(1), Cell::Int(10)],
                vec![Cell::Int(2), Cell::Int(k)]
            ]
        );
        assert_eq!(
            sql(&mut s, &format!("SELECT id FROM t WHERE k={k}")).rows,
            vec![vec![Cell::Int(2)]]
        );
        check_catalog(&engine);
        drop(s);
        drop(engine);
        std::fs::remove_dir_all(path).unwrap();
    }
}

#[test]
fn admission_retains_unsafe_boundaries() {
    let path = path("admission");
    let engine = Engine::open_column_candidate(&path).unwrap();
    let mut s = rc(&engine);
    sql(
        &mut s,
        "CREATE TABLE t(id INT PRIMARY KEY AUTO_INCREMENT, v INT, INDEX i(v))",
    );
    let admitted = |text: &str| {
        let command = crate::sql::compile(text, &[], false).unwrap();
        row_lock_sql::candidate(&s, &command)
            .unwrap()
            .is_some_and(|candidate| candidate.shared_write)
    };
    assert!(admitted("INSERT INTO t VALUES(1,1)"));
    assert!(admitted("UPDATE t SET v=v+1 WHERE id=1"));
    assert!(!admitted("INSERT INTO t(v) VALUES(1)"));
    assert!(!admitted("INSERT INTO t VALUES(0,1)"));
    assert!(!admitted("UPDATE t SET id=2 WHERE id=1"));
    assert!(!admitted("UPDATE t SET v=2 WHERE id>1"));
    assert!(!admitted("DELETE FROM t WHERE v=1"));
    drop(s);
    {
        let tx = engine.db.begin_write().unwrap();
        let mut format = tx.open_table(FORMAT).unwrap();
        format.remove("column_last_row_id").unwrap();
        drop(format);
        tx.commit().unwrap();
    }
    let s = rc(&engine);
    let command = crate::sql::compile("INSERT INTO t VALUES(3,3)", &[], false).unwrap();
    assert!(
        !row_lock_sql::candidate(&s, &command)
            .unwrap()
            .is_some_and(|candidate| candidate.shared_write)
    );
    drop(s);
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}
