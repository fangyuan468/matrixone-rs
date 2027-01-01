use super::*;

#[test]
fn native_abort_disconnect_success() {
    check_native_abort(false, false);
}

#[test]
fn native_abort_disconnect_failure() {
    check_native_abort(false, true);
}

#[test]
fn native_abort_rollback_success() {
    check_native_abort(true, false);
}

#[test]
fn native_abort_rollback_failure() {
    check_native_abort(true, true);
}

fn check_native_abort(explicit_rollback: bool, fail: bool) {
    use crate::rocks::{FAIL_SQL_NATIVE_ABORT, sql_writes::BudgetKind};

    let path = std::env::temp_dir().join(format!(
        "mors-native-abort-{}-{explicit_rollback}-{fail}",
        std::process::id()
    ));
    let open = || Engine::open_service(&path, TransactionIsolation::Snapshot, false).unwrap();
    let engine = open();
    let mut writer = engine.session();
    let mut reader = engine.session();
    let sql = |session: &mut Session, statement| session.execute(statement, &[], false);
    sql(&mut writer, "CREATE TABLE t(id INT, v INT)").unwrap();
    sql(&mut writer, "INSERT INTO t VALUES (1,10),(2,20)").unwrap();
    sql(&mut reader, "BEGIN").unwrap();
    sql(&mut writer, "BEGIN").unwrap();
    sql(&mut writer, "UPDATE t SET v=11 WHERE id=1").unwrap();
    assert!(matches!(writer.transaction, Some(Transaction::Write(_))));
    assert!(writer.permit.as_ref().unwrap().may_publish);
    let locks = &engine.instance_budget;
    assert!(locks.used(BudgetKind::Locks) > 0);
    let epoch = engine.write_epoch.load(Ordering::Acquire);

    FAIL_SQL_NATIVE_ABORT.with(|armed| armed.set(fail));
    if explicit_rollback {
        let result = sql(&mut writer, "ROLLBACK");
        if fail {
            let error = result.unwrap_err();
            assert_eq!(
                (error.code, error.state, error.fatal),
                (1105, "HY000", true)
            );
            assert!(error.message.contains("injected native abort failure"));
        } else {
            assert!(!result.unwrap().in_transaction);
        }
        assert!(writer.transaction.is_none());
        assert!(writer.permit.is_none());
        assert!(writer.logical.is_none());
    } else {
        engine.cancel(&writer.cancel);
    }
    drop(writer);
    assert!(!engine.writing.load(Ordering::Acquire));
    assert_eq!(locks.used(BudgetKind::Locks), 0);
    assert_eq!(
        engine.write_epoch.load(Ordering::Acquire),
        epoch + u64::from(fail),
        "write epoch must advance only when abort is unconfirmed"
    );
    assert!(
        !FAIL_SQL_NATIVE_ABORT.with(|armed| armed.replace(false)),
        "the native abort path must consume the injection"
    );

    let stopped = explicit_rollback && fail;
    assert_eq!(engine.stopped.load(Ordering::Acquire), stopped);
    const UPDATE: &str = "UPDATE t SET v=21 WHERE id=2";
    let result = sql(&mut reader, UPDATE);
    if stopped {
        assert!(result.unwrap_err().message.contains("engine stopped"));
    } else {
        if fail {
            let error = result.unwrap_err();
            assert_eq!((error.code, error.state), (1235, "0A000"));
            assert!(error.message.contains("current REPEATABLE READ snapshot"));
        } else {
            assert_eq!(result.unwrap().affected, 1);
        }
        sql(&mut reader, "ROLLBACK").unwrap();
    }
    drop(reader);
    let engine = if stopped {
        drop(engine);
        open()
    } else {
        engine
    };
    let mut fresh = engine.session();
    assert_eq!(
        sql(&mut fresh, "SELECT v FROM t ORDER BY id").unwrap().rows,
        vec![vec![Cell::Int(10)], vec![Cell::Int(20)]]
    );
    sql(&mut fresh, "BEGIN").unwrap();
    assert_eq!(sql(&mut fresh, UPDATE).unwrap().affected, 1);
    sql(&mut fresh, "COMMIT").unwrap();
    assert_eq!(
        sql(&mut fresh, "SELECT v FROM t WHERE id=2").unwrap().rows,
        vec![vec![Cell::Int(21)]]
    );
    drop(fresh);
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn queued_exclusive_writer_blocks_new_shared_writers() {
    use std::sync::mpsc;

    let path = std::env::temp_dir().join(format!(
        "mors-write-gate-fairness-{}-{:?}",
        std::process::id(),
        std::thread::current().id()
    ));
    let engine = Engine::open(&path).unwrap();
    let logical = Arc::new(engine.logical_locks.transaction().unwrap());
    let (first_tx, first_permit) = engine
        .write_wait(
            &AtomicBool::new(false),
            Duration::from_secs(5),
            logical,
            true,
        )
        .unwrap();
    let (entered_tx, entered_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    let exclusive_engine = engine.clone();
    let exclusive = std::thread::spawn(move || {
        let logical = Arc::new(exclusive_engine.logical_locks.transaction().unwrap());
        let (tx, permit) = exclusive_engine
            .write_wait(
                &AtomicBool::new(false),
                Duration::from_secs(5),
                logical,
                false,
            )
            .unwrap();
        entered_tx.send(()).unwrap();
        release_rx.recv_timeout(Duration::from_secs(5)).unwrap();
        drop(tx);
        drop(permit);
    });
    let deadline = Instant::now() + Duration::from_secs(5);
    while engine.write_gate.lock().unwrap().waiting_exclusive == 0 {
        assert!(Instant::now() < deadline, "exclusive writer did not queue");
        std::thread::yield_now();
    }
    let (shared_tx, shared_rx) = mpsc::channel();
    let shared_engine = engine.clone();
    let shared = std::thread::spawn(move || {
        let logical = Arc::new(shared_engine.logical_locks.transaction().unwrap());
        let (tx, permit) = shared_engine
            .write_wait(
                &AtomicBool::new(false),
                Duration::from_secs(5),
                logical,
                true,
            )
            .unwrap();
        shared_tx.send(()).unwrap();
        drop(tx);
        drop(permit);
    });
    assert!(shared_rx.recv_timeout(Duration::from_millis(50)).is_err());
    drop(first_tx);
    drop(first_permit);
    entered_rx.recv_timeout(Duration::from_secs(5)).unwrap();
    assert!(shared_rx.recv_timeout(Duration::from_millis(50)).is_err());
    release_tx.send(()).unwrap();
    shared_rx.recv_timeout(Duration::from_secs(5)).unwrap();
    exclusive.join().unwrap();
    shared.join().unwrap();
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn first_write_checkpoint_failure_preserves_snapshot_and_releases_permit() {
    let path = std::env::temp_dir().join(format!(
        "mors-first-write-checkpoint-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let engine = Engine::open(&path).unwrap();
    let mut writer = engine.session();
    let mut other = engine.session();
    writer
        .execute("CREATE TABLE t(id INT PRIMARY KEY)", &[], false)
        .unwrap();
    writer.execute("BEGIN", &[], false).unwrap();
    FAIL_FIRST_WRITE_CHECKPOINT.with(|fail| fail.set(true));
    assert!(writer.ensure_write_transaction(false).is_err());
    assert!(matches!(
        writer.transaction,
        Some(Transaction::Snapshot { .. })
    ));
    assert!(writer.permit.is_none());
    assert!(!engine.writing.load(Ordering::Acquire));
    other
        .execute("CREATE DATABASE available", &[], false)
        .unwrap();
    writer.execute("ROLLBACK", &[], false).unwrap();
    writer.execute("BEGIN", &[], false).unwrap();
    writer
        .execute("INSERT INTO t VALUES (2)", &[], false)
        .unwrap();
    writer.execute("COMMIT", &[], false).unwrap();
    drop(writer);
    drop(other);
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}
