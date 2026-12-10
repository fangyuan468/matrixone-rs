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
pub(super) fn seal(engine: &Engine) {
    let snapshot = engine.db.begin_read().unwrap();
    assert!(
        snapshot
            .open_table(FORMAT)
            .unwrap()
            .get("version")
            .unwrap()
            .is_some()
    );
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
fn sql_two_shared_updates_stage_without_native_publication_locks() {
    let path = path("sql-two-stage");
    let engine = Engine::open_column_candidate(&path).unwrap();
    engine.column_maintenance.as_ref().unwrap().stop_for_test();
    let mut setup = rc(&engine);
    sql(&mut setup, "CREATE TABLE t(id INT PRIMARY KEY, k INT)");
    sql(&mut setup, "INSERT INTO t VALUES(1,10),(2,20)");
    let snapshot = engine.db.begin_read().unwrap();
    let old_seq = crate::storage::column_mvcc::ReadView::borrow_snapshot(&snapshot)
        .unwrap()
        .read_seq;
    let (ready_tx, ready_rx) = mpsc::channel();
    let (done_tx, done_rx) = mpsc::channel();
    let mut resumes = Vec::new();
    let mut writers = Vec::new();
    for id in [1, 2] {
        let writer_engine = engine.clone();
        let ready = ready_tx.clone();
        let done = done_tx.clone();
        let (resume, wait) = mpsc::channel();
        resumes.push(resume);
        writers.push(std::thread::spawn(move || {
            let mut session = rc(&writer_engine);
            crate::rocks::TEST_RECORD_COLUMN_LOCKS.with(|armed| armed.set(true));
            TEST_SQL_STAGING.with(|slot| {
                *slot.borrow_mut() = Some(TestSqlStagingHook {
                    ready,
                    resume: wait,
                });
            });
            let result =
                session.execute(&format!("UPDATE t SET k=k+100 WHERE id={id}"), &[], false);
            done.send(result).unwrap();
        }));
    }
    let first = ready_rx.recv_timeout(Duration::from_secs(10)).unwrap();
    let second = ready_rx.recv_timeout(Duration::from_secs(10)).unwrap();
    assert_ne!(first.0, second.0);
    for (_, staged) in [&first, &second] {
        assert!(staged.shared, "{staged:?}");
        assert_eq!(staged.column_seq, old_seq);
        assert_eq!(staged.statement_seq, old_seq);
        assert_eq!(staged.native_batch_len, 0, "{staged:?}");
        assert!(staged.native_lock_reads.is_empty(), "{staged:?}");
        assert!(!staged.has_fragments, "{staged:?}");
        assert!(staged.history_empty, "{staged:?}");
        assert!(!staged.history_registered, "{staged:?}");
        assert_eq!(staged.rows.len(), 1, "{staged:?}");
        assert!(staged.rows[0].4.is_some(), "{staged:?}");
        assert!(staged.rows[0].5, "{staged:?}");
    }
    assert_eq!(first.1.rows[0].0, second.1.rows[0].0);
    assert_eq!(first.1.rows[0].1, second.1.rows[0].1);
    assert_eq!(first.1.rows[0].2, second.1.rows[0].2);
    assert_ne!(first.1.rows[0].3, second.1.rows[0].3);
    assert!(done_rx.recv_timeout(Duration::from_millis(100)).is_err());
    for resume in resumes {
        resume.send(()).unwrap();
    }
    for _ in 0..2 {
        done_rx
            .recv_timeout(Duration::from_secs(10))
            .unwrap()
            .unwrap();
    }
    for writer in writers {
        writer.join().unwrap();
    }
    assert_eq!(
        sql(&mut setup, "SELECT id,k FROM t ORDER BY id").rows,
        vec![
            vec![Cell::Int(1), Cell::Int(110)],
            vec![Cell::Int(2), Cell::Int(120)],
        ]
    );
    drop(snapshot);
    drop(setup);
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn sql_two_writers_one_wal_barrier() {
    check_two_sql_wal_barrier(false);
}

#[test]
fn sql_two_writers_simulated_wal_barrier_failure() {
    check_two_sql_wal_barrier(true);
}

// Releases both bounded checkpoints and joins workers even if an assertion fails.
struct ThirdWriterCleanup {
    path: std::path::PathBuf,
    releases: Vec<mpsc::SyncSender<()>>,
    threads: Vec<std::thread::JoinHandle<()>>,
}

impl Drop for ThirdWriterCleanup {
    fn drop(&mut self) {
        for release in &self.releases {
            let _ = release.try_send(());
        }
        for thread in self.threads.drain(..) {
            let _ = thread.join();
        }
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

#[test]
fn third_shared_sql_writer_rejects_under_test_group_gate() {
    check_third_shared_sql_writer(false);
}

#[test]
fn third_shared_sql_writer_drains_before_test_group_gate() {
    check_third_shared_sql_writer(true);
}

fn check_third_shared_sql_writer(drain: bool) {
    use crate::storage::column_mvcc::Publisher;

    let path = path(if drain {
        "third-shared-drain"
    } else {
        "third-shared-under-group-gate"
    });
    let mut cleanup = ThirdWriterCleanup {
        path: path.clone(),
        releases: Vec::new(),
        threads: Vec::new(),
    };
    let engine = Engine::open_column_candidate(&path).unwrap();
    engine.column_maintenance.as_ref().unwrap().stop_for_test();
    let mut setup = rc(&engine);
    sql(&mut setup, "CREATE TABLE t(id INT PRIMARY KEY, k INT)");
    sql(&mut setup, "INSERT INTO t VALUES(1,10),(2,20),(3,30)");

    let (items_tx, items_rx) = mpsc::sync_channel(2);
    let (done_tx, done_rx) = mpsc::sync_channel(2);
    for id in [1, 2] {
        let engine = engine.clone();
        let items = items_tx.clone();
        let done = done_tx.clone();
        cleanup.threads.push(std::thread::spawn(move || {
            let mut session = rc(&engine);
            crate::rocks::TEST_RECORD_COLUMN_LOCKS.with(|armed| armed.set(true));
            crate::rocks::TEST_GROUP_TX.with(|armed| armed.set(true));
            TEST_SQL_GROUP.with(|slot| *slot.borrow_mut() = Some(items));
            let result =
                session.execute(&format!("UPDATE t SET k=k+100 WHERE id={id}"), &[], false);
            let _ = done.send((id, result));
        }));
    }
    let first = items_rx.recv_timeout(Duration::from_secs(10)).unwrap();
    let second = items_rx.recv_timeout(Duration::from_secs(10)).unwrap();
    assert_ne!(first.id, second.id);
    for item in [&first, &second] {
        assert!(item.staged.shared && item.staged.history_empty);
        assert!(!item.staged.has_fragments && !item.staged.history_registered);
        assert_eq!(item.staged.native_batch_len, 0);
        assert!(item.staged.native_lock_reads.is_empty());
        assert_eq!(item.staged.rows.len(), 1);
        assert!(item.staged.rows[0].4.is_some());
    }
    assert_ne!(first.staged.rows[0].3, second.staged.rows[0].3);

    let (ready_tx, ready_rx) = mpsc::sync_channel(1);
    let (schema_tx, schema_rx) = mpsc::sync_channel(1);
    let (third_release, third_wait) = mpsc::sync_channel(1);
    cleanup.releases.push(third_release.clone());
    let (third_done_tx, third_done_rx) = mpsc::sync_channel(1);
    let third_engine = engine.clone();
    cleanup.threads.push(std::thread::spawn(move || {
        let mut session = rc(&third_engine);
        TEST_SQL_BEFORE_WRITE.with(|slot| {
            *slot.borrow_mut() = Some(TestSqlBeforeWrite {
                ready: ready_tx,
                resume: third_wait,
                latest: schema_tx,
            });
        });
        let result = session.execute("UPDATE t SET k=k+100 WHERE id=3", &[], false);
        let _ = third_done_tx.send(result);
    }));
    // This checkpoint is inside the autocommit branch, after write_wait has
    // returned both the actual shared Permit and native WriteTransaction.
    assert!(ready_rx.recv_timeout(Duration::from_secs(10)).unwrap());

    let (closed_tx, closed_rx) = mpsc::sync_channel(1);
    let (draining_tx, draining_rx) = mpsc::sync_channel(1);
    let (batch_release, batch_wait) = mpsc::sync_channel(1);
    cleanup.releases.push(batch_release.clone());
    let batch_engine = engine.clone();
    cleanup.threads.push(std::thread::spawn(move || {
        let TestSqlGroupItem {
            tx: first_tx,
            id: first_id,
            reply: first_reply,
            ..
        } = first;
        let TestSqlGroupItem {
            tx: second_tx,
            id: second_id,
            reply: second_reply,
            ..
        } = second;
        let publish = |group: &mut crate::rocks::TestClosedGroup<'_>,
                       first_tx: WriteTransaction,
                       second_tx: WriteTransaction| {
            let (one, new) = group.with_tx(&first_tx, |tx| {
                Publisher::prepare_in(tx, first_id, None, None, None, apply_sql_column_rows)
            })?;
            if !new {
                return Err(std::io::Error::other("unexpected first replay"));
            }
            group.commit(first_tx)?;
            closed_tx.send(()).map_err(std::io::Error::other)?;
            batch_wait
                .recv_timeout(Duration::from_secs(15))
                .map_err(std::io::Error::other)?;
            let (two, new) = group.with_tx(&second_tx, |tx| {
                Publisher::prepare_in(tx, second_id, None, None, None, apply_sql_column_rows)
            })?;
            if !new {
                return Err(std::io::Error::other("unexpected second replay"));
            }
            group.commit(second_tx)?;
            group.flush()?;
            Ok((one, two))
        };
        let outcome = if drain {
            batch_engine
                .db
                .test_drained_group(first_tx, second_tx, draining_tx, publish)
        } else {
            batch_engine
                .db
                .test_closed_group(|group| publish(group, first_tx, second_tx))
        };
        match outcome {
            Ok((one, two)) => {
                let _ = first_reply.send(CommitOutcome::Committed(one));
                let _ = second_reply.send(CommitOutcome::Committed(two));
            }
            Err(error) => {
                let message = error.to_string();
                let _ = first_reply.send(CommitOutcome::Unknown(std::io::Error::other(
                    message.clone(),
                )));
                let _ = second_reply.send(CommitOutcome::Unknown(std::io::Error::other(message)));
            }
        }
    }));
    let (new_ready_tx, new_ready_rx) = mpsc::sync_channel(1);
    let (new_done_tx, new_done_rx) = mpsc::sync_channel(1);
    if drain {
        draining_rx.recv_timeout(Duration::from_secs(10)).unwrap();
        let new_engine = engine.clone();
        cleanup.threads.push(std::thread::spawn(move || {
            crate::rocks::TEST_WRITER_ADMISSION_ENTERED.with(|slot| {
                *slot.borrow_mut() = Some(new_ready_tx);
            });
            let result = new_engine.db.begin_shared_write();
            let _ = new_done_tx.send(result.map(drop));
        }));
        assert!(new_ready_rx.recv_timeout(Duration::from_secs(10)).unwrap());
        assert!(
            new_done_rx
                .recv_timeout(Duration::from_millis(100))
                .is_err()
        );
        assert!(closed_rx.try_recv().is_err());
    } else {
        // The event follows A's native commit and precedes the only flush.
        closed_rx.recv_timeout(Duration::from_secs(10)).unwrap();
    }
    third_release.send(()).unwrap();
    schema_rx.recv_timeout(Duration::from_secs(10)).unwrap();
    let third = third_done_rx.recv_timeout(Duration::from_secs(10)).unwrap();
    let stopped = engine.stopped.load(Ordering::Acquire);
    if drain {
        closed_rx.recv_timeout(Duration::from_secs(10)).unwrap();
        assert!(
            new_done_rx
                .recv_timeout(Duration::from_millis(100))
                .is_err()
        );
    }
    batch_release.send(()).unwrap();
    let first_done = done_rx.recv_timeout(Duration::from_secs(10)).unwrap();
    let second_done = done_rx.recv_timeout(Duration::from_secs(10)).unwrap();
    if drain {
        new_done_rx
            .recv_timeout(Duration::from_secs(10))
            .unwrap()
            .unwrap();
    }
    for thread in cleanup.threads.drain(..) {
        thread.join().unwrap();
    }
    if drain {
        third.unwrap();
        assert!(!stopped);
    } else {
        let error = third.unwrap_err();
        assert!(error.fatal, "{error:?}");
        assert!(
            error
                .message
                .contains("physical visibility gate unavailable"),
            "{error:?}"
        );
        assert!(
            stopped,
            "third writer must stop the instance on fatal storage error"
        );
    }
    first_done.1.unwrap();
    second_done.1.unwrap();
    if drain {
        sql(&mut setup, "SELECT 1");
    } else {
        assert!(setup.execute("SELECT 1", &[], false).unwrap_err().fatal);
    }
    drop(setup);
    drop(engine);
    let reopened = Engine::open_column_candidate(&path).unwrap();
    reopened
        .column_maintenance
        .as_ref()
        .unwrap()
        .stop_for_test();
    let mut reader = rc(&reopened);
    assert_eq!(
        sql(&mut reader, "SELECT id,k FROM t ORDER BY id").rows,
        vec![
            vec![Cell::Int(1), Cell::Int(110)],
            vec![Cell::Int(2), Cell::Int(120)],
            vec![Cell::Int(3), Cell::Int(if drain { 130 } else { 30 })]
        ]
    );
}

fn check_two_sql_wal_barrier(fail: bool) {
    use crate::storage::{
        column_format as format,
        column_mvcc::{Publisher, ReadView},
    };
    let path = path(if fail {
        "two-wal-fault"
    } else {
        "two-wal-success"
    });
    let engine = Engine::open_column_candidate(&path).unwrap();
    engine.column_maintenance.as_ref().unwrap().stop_for_test();
    let mut setup = rc(&engine);
    sql(&mut setup, "CREATE TABLE t(id INT PRIMARY KEY, k INT)");
    sql(&mut setup, "INSERT INTO t VALUES(1,10),(2,20)");
    let old = engine.db.begin_read().unwrap();
    assert!(
        old.open_table(FORMAT)
            .unwrap()
            .get("version")
            .unwrap()
            .is_some()
    );
    let old_view = ReadView::borrow_snapshot(&old).unwrap();
    let old_seq = old_view.read_seq;
    let root = old_view.catalog_root;
    let old_to_drop = engine.db.begin_read().unwrap();
    let old_to_read = engine.db.begin_read().unwrap();
    let (items_tx, items_rx) = mpsc::sync_channel(2);
    let (done_tx, done_rx) = mpsc::channel();
    let mut writers = Vec::new();
    for id in [1, 2] {
        let writer_engine = engine.clone();
        let items = items_tx.clone();
        let done = done_tx.clone();
        writers.push(std::thread::spawn(move || {
            let mut session = rc(&writer_engine);
            crate::rocks::TEST_RECORD_COLUMN_LOCKS.with(|armed| armed.set(true));
            crate::rocks::TEST_GROUP_TX.with(|armed| armed.set(true));
            TEST_SQL_GROUP.with(|slot| *slot.borrow_mut() = Some(items));
            let result =
                session.execute(&format!("UPDATE t SET k=k+100 WHERE id={id}"), &[], false);
            done.send((id, result)).unwrap();
        }));
    }
    let first = items_rx.recv_timeout(Duration::from_secs(10)).unwrap();
    let second = items_rx.recv_timeout(Duration::from_secs(10)).unwrap();
    assert_ne!(first.id, second.id);
    for item in [&first, &second] {
        let staged = &item.staged;
        assert!(
            staged.shared
                && staged.history_empty
                && !staged.history_registered
                && !staged.has_fragments,
            "{staged:?}"
        );
        assert_eq!(
            (staged.column_seq, staged.statement_seq),
            (old_seq, old_seq)
        );
        assert_eq!(staged.native_batch_len, 0);
        assert!(staged.native_lock_reads.is_empty(), "{staged:?}");
        assert_eq!(staged.rows.len(), 1);
        assert!(staged.rows[0].4.is_some() && staged.rows[0].5);
    }
    let a = first.staged.rows[0].clone();
    let b = second.staged.rows[0].clone();
    assert_eq!((a.0, a.1, a.2), (b.0, b.1, b.2));
    assert_ne!(a.3, b.3);
    let ids = [first.id, second.id];
    let mut token_key = format::table_prefix(format::KeyKind::Table, a.0, a.1);
    token_key.push(format::TABLE_CHANGE_TOKEN);
    let token = u64::from_be_bytes(
        old.column_get(&token_key)
            .unwrap()
            .unwrap()
            .try_into()
            .unwrap(),
    );
    let generation = crate::storage::column_catalog::catalog_snapshot(&old, a.0, a.1)
        .unwrap()
        .generation;
    for row in [&a, &b] {
        let expected = row.4.unwrap();
        assert_eq!(
            column_layout::lookup(&old_view, row.0, row.1, row.2, &row.6, 100, 65536).unwrap(),
            Some((row.3, expected))
        );
        assert!(matches!(
            column_layout::position(&old_view, row.0, row.1, row.3, expected).unwrap(),
            column_layout::Position::Hot { .. }
        ));
    }
    let (event_tx, event_rx) = mpsc::channel();
    let (resume_tx, resume_rx) = mpsc::channel();
    let batch_engine = engine.clone();
    let batch = std::thread::spawn(move || {
        let TestSqlGroupItem {
            tx: first_tx,
            id: first_id,
            reply: first_reply,
            ..
        } = first;
        let TestSqlGroupItem {
            tx: second_tx,
            id: second_id,
            reply: second_reply,
            ..
        } = second;
        let outcome = batch_engine.db.test_closed_group(|group| {
            let (first_seq, first_new) = group.with_tx(&first_tx, |tx| {
                Publisher::prepare_in(tx, first_id, None, None, None, apply_sql_column_rows)
            })?;
            if !first_new {
                return Err(std::io::Error::other("unexpected transaction replay"));
            }
            let first_reads = first_tx.test_closed_reads();
            group.commit(first_tx)?;
            event_tx
                .send((first_seq, first_reads))
                .map_err(std::io::Error::other)?;
            resume_rx
                .recv_timeout(Duration::from_secs(15))
                .map_err(std::io::Error::other)?;
            let (second_seq, second_new) = group.with_tx(&second_tx, |tx| {
                Publisher::prepare_in(tx, second_id, None, None, None, apply_sql_column_rows)
            })?;
            if !second_new {
                return Err(std::io::Error::other("unexpected transaction replay"));
            }
            let second_reads = second_tx.test_closed_reads();
            group.commit(second_tx)?;
            event_tx
                .send((second_seq, second_reads))
                .map_err(std::io::Error::other)?;
            resume_rx
                .recv_timeout(Duration::from_secs(15))
                .map_err(std::io::Error::other)?;
            if fail {
                return Err(std::io::Error::other("simulated WAL barrier failure"));
            }
            group.flush()?;
            Ok((first_seq, second_seq))
        });
        match outcome {
            Ok((one, two)) => {
                first_reply.send(CommitOutcome::Committed(one)).unwrap();
                second_reply.send(CommitOutcome::Committed(two)).unwrap();
            }
            Err(error) => {
                let message = error.to_string();
                first_reply
                    .send(CommitOutcome::Unknown(std::io::Error::other(
                        message.clone(),
                    )))
                    .unwrap();
                second_reply
                    .send(CommitOutcome::Unknown(std::io::Error::other(message)))
                    .unwrap();
            }
        }
    });
    let (seq1, reads1) = event_rx.recv_timeout(Duration::from_secs(10)).unwrap();
    assert_eq!(seq1, old_seq + 1);
    let (entered_tx, entered_rx) = mpsc::channel();
    let (read_tx, read_rx) = mpsc::channel();
    let reader_engine = engine.clone();
    let reader = std::thread::spawn(move || {
        crate::rocks::TEST_SNAPSHOT_ENTERED.with(|slot| *slot.borrow_mut() = Some(entered_tx));
        read_tx.send(reader_engine.db.begin_read()).unwrap();
    });
    entered_rx.recv_timeout(Duration::from_secs(5)).unwrap();
    assert!(read_rx.recv_timeout(Duration::from_millis(100)).is_err());
    assert!(done_rx.recv_timeout(Duration::from_millis(100)).is_err());
    let (old_read_tx, old_read_rx) = mpsc::channel();
    let old_reader = std::thread::spawn(move || {
        let view = View::Read(&old_to_read, 0, None);
        let _access = view.column_access();
        let rows = view
            .rows("default.t", &AtomicBool::new(false), None)
            .unwrap();
        old_read_tx
            .send(rows.into_iter().map(|(_, row)| row).collect::<Vec<_>>())
            .unwrap();
    });
    let old_rows = old_read_rx.recv_timeout(Duration::from_secs(5)).unwrap();
    assert_eq!(old_rows.len(), 2);
    assert!(old_rows.contains(&vec![Cell::Int(1), Cell::Int(10)]));
    assert!(old_rows.contains(&vec![Cell::Int(2), Cell::Int(20)]));
    old_reader.join().unwrap();
    let (dropped_tx, dropped_rx) = mpsc::channel();
    let old_dropper = std::thread::spawn(move || {
        drop(old_to_drop);
        dropped_tx.send(()).unwrap();
    });
    dropped_rx.recv_timeout(Duration::from_secs(5)).unwrap();
    old_dropper.join().unwrap();
    resume_tx.send(()).unwrap();
    let (seq2, reads2) = event_rx.recv_timeout(Duration::from_secs(10)).unwrap();
    assert_eq!(seq2, old_seq + 2);
    for (reads, expected_watermark, expected_token) in
        [(&reads1, old_seq, token), (&reads2, old_seq + 1, token + 1)]
    {
        assert_eq!(reads.len(), 3, "{reads:?}");
        assert_eq!(reads[0].0, vec![1, 9, 1]);
        assert_eq!(
            reads[0].1.as_deref(),
            Some(expected_watermark.to_be_bytes().as_slice())
        );
        assert_eq!(reads[1].0, token_key);
        assert_eq!(
            reads[1].1.as_deref(),
            Some(expected_token.to_be_bytes().as_slice())
        );
    }
    assert!(read_rx.recv_timeout(Duration::from_millis(100)).is_err());
    assert!(done_rx.recv_timeout(Duration::from_millis(100)).is_err());
    resume_tx.send(()).unwrap();
    batch.join().unwrap();
    let read_result = read_rx.recv_timeout(Duration::from_secs(10)).unwrap();
    reader.join().unwrap();
    let responses = [
        done_rx.recv_timeout(Duration::from_secs(10)).unwrap(),
        done_rx.recv_timeout(Duration::from_secs(10)).unwrap(),
    ];
    for writer in writers {
        writer.join().unwrap();
    }
    if fail {
        assert!(read_result.is_err());
        assert!(engine.db.begin_read().is_err());
        let old_sql = View::Read(&old, 0, None);
        let _access = old_sql.column_access();
        let old_rows = old_sql
            .rows("default.t", &AtomicBool::new(false), None)
            .unwrap();
        assert_eq!(old_rows.len(), 2);
        assert!(
            old_rows
                .iter()
                .any(|(_, row)| *row == vec![Cell::Int(1), Cell::Int(10)])
        );
        assert!(
            old_rows
                .iter()
                .any(|(_, row)| *row == vec![Cell::Int(2), Cell::Int(20)])
        );
        drop(_access);
        let mut reported = Vec::new();
        for (_, result) in responses {
            let error = result.unwrap_err();
            assert!(error.fatal, "{error:?}");
            reported.push(
                error
                    .message
                    .split("txn_id=")
                    .nth(1)
                    .unwrap()
                    .split(':')
                    .next()
                    .unwrap()
                    .parse::<u64>()
                    .unwrap(),
            );
        }
        reported.sort();
        let mut expected = ids;
        expected.sort();
        assert_eq!(reported, expected);
    } else {
        for (_, result) in responses {
            result.unwrap();
        }
    }
    drop(old_view);
    drop(old);
    drop(setup);
    if fail {
        drop(engine);
        let reopened = Engine::open_column_candidate(&path).unwrap();
        reopened
            .column_maintenance
            .as_ref()
            .unwrap()
            .stop_for_test();
        let snapshot = reopened.db.begin_read().unwrap();
        check_two_sql_snapshot(&snapshot, old_seq, root, token, generation, ids, [&a, &b]);
        drop(snapshot);
        drop(reopened);
    } else {
        let snapshot = read_result.unwrap();
        assert_eq!(
            ReadView::borrow_snapshot(&snapshot).unwrap().read_seq,
            old_seq + 2
        );
        check_two_sql_snapshot(&snapshot, old_seq, root, token, generation, ids, [&a, &b]);
        drop(snapshot);
        drop(engine);
    }
    std::fs::remove_dir_all(path).unwrap();
}

fn check_two_sql_snapshot(
    snapshot: &crate::rocks::ReadTransaction,
    old_seq: u64,
    root: u64,
    token: u64,
    generation: u64,
    ids: [u64; 2],
    rows: [&crate::rocks::TestSqlRow; 2],
) {
    use crate::storage::{column_format as format, column_mvcc::ReadView};
    let view = ReadView::borrow_snapshot(snapshot).unwrap();
    assert!((old_seq..=old_seq + 2).contains(&view.read_seq));
    let count = view.read_seq - old_seq;
    assert_eq!(view.catalog_root, root);
    let mut token_key = format::table_prefix(format::KeyKind::Table, rows[0].0, rows[0].1);
    token_key.push(format::TABLE_CHANGE_TOKEN);
    assert_eq!(
        snapshot.column_get(token_key).unwrap().unwrap(),
        (token + count).to_be_bytes()
    );
    assert_eq!(
        crate::storage::column_catalog::catalog_snapshot(snapshot, rows[0].0, rows[0].1)
            .unwrap()
            .generation,
        generation
    );
    for (i, row) in rows.iter().enumerate() {
        let published = count > i as u64;
        let seq = if published {
            old_seq + 1 + i as u64
        } else {
            row.4.unwrap()
        };
        assert_eq!(
            view.committed_transaction(ids[i]).unwrap(),
            published.then_some(seq)
        );
        assert_eq!(
            column_layout::lookup(&view, row.0, row.1, row.2, &row.6, 100, 65536).unwrap(),
            Some((row.3, seq))
        );
        assert!(matches!(
            column_layout::position(&view, row.0, row.1, row.3, seq).unwrap(),
            column_layout::Position::Hot { .. }
        ));
        let hot = column_layout::hot_row(&view, row.0, row.1, row.3, seq).unwrap();
        let cells = hot.row.unwrap();
        let Cell::Int(id) = cells[0] else {
            panic!("unexpected primary key");
        };
        assert_eq!(
            cells[1],
            Cell::Int(id * 10 + if published { 100 } else { 0 })
        );
    }
}

#[test]
fn sql_commit_waits_for_test_wal_barrier_and_fresh_reads() {
    check_sql_test_wal_barrier(false);
    check_sql_test_wal_barrier(true);
}

fn check_sql_test_wal_barrier(indexed: bool) {
    let path = path(if indexed {
        "sql-wal-indexed"
    } else {
        "sql-wal-plain"
    });
    let engine = Engine::open_column_candidate(&path).unwrap();
    let mut setup = rc(&engine);
    let ddl = if indexed {
        "CREATE TABLE t(id INT PRIMARY KEY, k INT, INDEX k_1(k))"
    } else {
        "CREATE TABLE t(id INT PRIMARY KEY, k INT)"
    };
    sql(&mut setup, ddl);
    sql(&mut setup, "INSERT INTO t VALUES(1,10),(2,20)");
    let old = engine.db.begin_read().unwrap();
    let old_seq = crate::storage::column_mvcc::ReadView::borrow_snapshot(&old)
        .unwrap()
        .read_seq;

    let (ready_tx, ready_rx) = mpsc::channel();
    let (start_tx, start_rx) = mpsc::channel();
    let (snapshot_tx, snapshot_rx) = mpsc::channel();
    let (read_tx, read_rx) = mpsc::channel();
    let reader_engine = engine.clone();
    let reader = std::thread::spawn(move || {
        let mut session = rc(&reader_engine);
        crate::rocks::TEST_SNAPSHOT_ENTERED.with(|slot| {
            *slot.borrow_mut() = Some(snapshot_tx);
        });
        ready_tx.send(()).unwrap();
        start_rx.recv_timeout(Duration::from_secs(15)).unwrap();
        read_tx
            .send(session.execute("SELECT id,k FROM t WHERE id=1", &[], false))
            .unwrap();
    });
    ready_rx.recv_timeout(Duration::from_secs(10)).unwrap();
    let (entered_tx, entered_rx) = mpsc::channel();
    let (resume_tx, resume_rx) = mpsc::channel();
    let (done_tx, done_rx) = mpsc::channel();
    let writer_engine = engine.clone();
    let writer = std::thread::spawn(move || {
        let mut session = rc(&writer_engine);
        crate::rocks::TEST_COMMIT_BARRIER.with(|slot| {
            *slot.borrow_mut() = Some(crate::rocks::TestCommitBarrier {
                entered: entered_tx,
                resume: resume_rx,
                fail: false,
            });
        });
        done_tx
            .send(session.execute("UPDATE t SET k=k+100 WHERE id=1", &[], false))
            .unwrap();
    });
    entered_rx.recv_timeout(Duration::from_secs(10)).unwrap();
    start_tx.send(()).unwrap();
    snapshot_rx.recv_timeout(Duration::from_secs(5)).unwrap();
    assert!(done_rx.recv_timeout(Duration::from_millis(100)).is_err());
    assert!(read_rx.recv_timeout(Duration::from_millis(100)).is_err());
    assert_eq!(
        crate::storage::column_mvcc::ReadView::borrow_snapshot(&old)
            .unwrap()
            .read_seq,
        old_seq
    );
    {
        let view = View::Read(&old, 0, None);
        let _access = view.column_access();
        let rows = view
            .rows("default.t", &AtomicBool::new(false), Some(1))
            .unwrap();
        assert_eq!(
            rows.into_iter().map(|(_, row)| row).collect::<Vec<_>>(),
            vec![vec![Cell::Int(1), Cell::Int(10)]]
        );
    }
    resume_tx.send(()).unwrap();
    done_rx
        .recv_timeout(Duration::from_secs(10))
        .unwrap()
        .unwrap();
    assert_eq!(
        read_rx
            .recv_timeout(Duration::from_secs(10))
            .unwrap()
            .unwrap()
            .rows,
        vec![vec![Cell::Int(1), Cell::Int(110)]]
    );
    writer.join().unwrap();
    reader.join().unwrap();
    assert_eq!(
        sql(&mut setup, "SELECT id FROM t WHERE k=110").rows,
        vec![vec![Cell::Int(1)]]
    );
    assert_eq!(
        sql(&mut setup, "SELECT id,k FROM t WHERE id >= 1 ORDER BY id").rows,
        vec![
            vec![Cell::Int(1), Cell::Int(110)],
            vec![Cell::Int(2), Cell::Int(20)]
        ]
    );
    drop(old);
    drop(setup);
    drop(engine);
    let reopened = Engine::open_column_candidate(&path).unwrap();
    let mut session = rc(&reopened);
    assert_eq!(
        sql(&mut session, "SELECT id FROM t WHERE k=110").rows,
        vec![vec![Cell::Int(1)]]
    );
    drop(session);
    drop(reopened);
    std::fs::remove_dir_all(path).unwrap();
}

#[test]
fn sql_simulated_wal_failure_fences_until_reopen() {
    let path = path("sql-wal-fault");
    let engine = Engine::open_column_candidate(&path).unwrap();
    let mut setup = rc(&engine);
    sql(
        &mut setup,
        "CREATE TABLE t(id INT PRIMARY KEY, k INT, INDEX k_1(k))",
    );
    sql(&mut setup, "INSERT INTO t VALUES(1,10)");
    let old = engine.db.begin_read().unwrap();
    let old_seq = crate::storage::column_mvcc::ReadView::borrow_snapshot(&old)
        .unwrap()
        .read_seq;
    let (entered_tx, entered_rx) = mpsc::channel();
    let (resume_tx, resume_rx) = mpsc::channel();
    let (done_tx, done_rx) = mpsc::channel();
    let writer_engine = engine.clone();
    let writer = std::thread::spawn(move || {
        let mut session = rc(&writer_engine);
        crate::rocks::TEST_COMMIT_BARRIER.with(|slot| {
            *slot.borrow_mut() = Some(crate::rocks::TestCommitBarrier {
                entered: entered_tx,
                resume: resume_rx,
                fail: true,
            });
        });
        done_tx
            .send(session.execute("UPDATE t SET k=k+100 WHERE id=1", &[], false))
            .unwrap();
    });
    entered_rx.recv_timeout(Duration::from_secs(10)).unwrap();
    assert!(done_rx.recv_timeout(Duration::from_millis(100)).is_err());
    resume_tx.send(()).unwrap();
    let error = done_rx
        .recv_timeout(Duration::from_secs(10))
        .unwrap()
        .unwrap_err();
    assert!(error.fatal, "{error:?}");
    let id: u64 = error
        .message
        .split("txn_id=")
        .nth(1)
        .unwrap()
        .split(':')
        .next()
        .unwrap()
        .parse()
        .unwrap();
    writer.join().unwrap();
    assert!(engine.db.begin_read().is_err());
    assert!(setup.execute("SELECT * FROM t", &[], false).is_err());
    assert_eq!(
        crate::storage::column_mvcc::ReadView::borrow_snapshot(&old)
            .unwrap()
            .read_seq,
        old_seq
    );
    drop(old);
    drop(setup);
    drop(engine);
    let reopened = Engine::open_column_candidate(&path).unwrap();
    let publisher = crate::storage::column_mvcc::Publisher::open(&reopened.db).unwrap();
    let outcome = publisher.resolve(id).unwrap();
    let mut session = rc(&reopened);
    match outcome {
        Some(seq) => {
            assert!(seq > old_seq);
            let recovered = reopened.db.begin_read().unwrap();
            assert!(
                crate::storage::column_mvcc::ReadView::borrow_snapshot(&recovered)
                    .unwrap()
                    .read_seq
                    >= seq
            );
            drop(recovered);
            assert_eq!(
                sql(&mut session, "SELECT k FROM t WHERE id=1").rows,
                vec![vec![Cell::Int(110)]]
            );
            assert_eq!(
                sql(&mut session, "SELECT id FROM t WHERE k=110").rows,
                vec![vec![Cell::Int(1)]]
            );
            assert!(
                sql(&mut session, "SELECT id FROM t WHERE k=10")
                    .rows
                    .is_empty()
            );
        }
        None => {
            assert_eq!(
                sql(&mut session, "SELECT k FROM t WHERE id=1").rows,
                vec![vec![Cell::Int(10)]]
            );
            assert_eq!(
                sql(&mut session, "SELECT id FROM t WHERE k=10").rows,
                vec![vec![Cell::Int(1)]]
            );
            assert!(
                sql(&mut session, "SELECT id FROM t WHERE k=110")
                    .rows
                    .is_empty()
            );
        }
    }
    drop(session);
    drop(reopened);
    std::fs::remove_dir_all(path).unwrap();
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
    // Under ADR 0181 Transaction::Staged, an explicit RC writer holds only logical locks
    // and its private workspace across statements (no native write transaction).
    assert!(engine.db.try_begin_write().unwrap().is_some());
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
    sql(
        &mut s,
        "CREATE TABLE extra(id INT PRIMARY KEY, a INT AUTO_INCREMENT, UNIQUE KEY ua(a))",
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
    assert!(!admitted("INSERT INTO extra VALUES(1,0)"));
    assert!(!admitted("UPDATE extra SET a=10 WHERE id=1"));
    sql(
        &mut s,
        "CREATE TABLE point_update(id INT NOT NULL PRIMARY KEY, k INT DEFAULT 0, c CHAR(120), pad CHAR(60))",
    );
    let command =
        crate::sql::compile("UPDATE point_update SET k=k+100 WHERE id=1", &[], false).unwrap();
    assert!(
        row_lock_sql::candidate(&s, &command)
            .unwrap()
            .is_some_and(|candidate| candidate.shared_write)
    );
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

#[test]
fn workload_point_update_actually_opens_shared_autocommit_writer() {
    let path = path("workload-admission");
    let engine = Engine::open_column_candidate(&path).unwrap();
    let mut s = rc(&engine);
    for (table, primary) in [
        ("sbtest1", "INT PRIMARY KEY"),
        ("sbtest2", "INT PRIMARY KEY AUTO_INCREMENT"),
    ] {
        sql(
            &mut s,
            &format!("CREATE TABLE {table}(id {primary}, k INT, c CHAR(120), pad CHAR(60))"),
        );
        sql(
            &mut s,
            &format!("INSERT INTO {table} VALUES(1,10,'c','pad')"),
        );
        let snapshot = engine.db.begin_read().unwrap();
        let view = View::Read(&snapshot, 0, None);
        let access = view.column_access();
        let schema = view.schema(&format!("default.{table}")).unwrap();
        assert!(schema.indexes.is_empty());
        drop(access);
        drop(snapshot);
        TEST_LAST_WRITE_SHARED.with(|value| value.set(None));
        sql(&mut s, &format!("UPDATE {table} SET k=k+100 WHERE id=1"));
        assert_eq!(TEST_LAST_WRITE_SHARED.with(|value| value.get()), Some(true));
        assert_eq!(
            sql(&mut s, &format!("SELECT k FROM {table} WHERE id=1")).rows,
            vec![vec![Cell::Int(110)]]
        );
        TEST_LAST_WRITE_SHARED.with(|value| value.set(None));
        sql(&mut s, &format!("UPDATE {table} SET k=k+1 WHERE id>0"));
        assert_eq!(
            TEST_LAST_WRITE_SHARED.with(|value| value.get()),
            Some(false)
        );
    }
    drop(s);
    drop(engine);
    std::fs::remove_dir_all(path).unwrap();
}
