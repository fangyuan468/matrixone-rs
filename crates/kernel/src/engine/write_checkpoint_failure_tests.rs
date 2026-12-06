use super::*;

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
