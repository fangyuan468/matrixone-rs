//! Physical visibility gate for snapshots and non-locking latest reads.
//!
//! Only the commit owner may close the gate around native publication.
use crate::lock_order::{LockLevel, LockOrderGuard, enter as lock_enter};
use std::io;
use std::sync::{
    RwLock, RwLockReadGuard,
    atomic::{AtomicBool, Ordering},
};

#[derive(Default)]
pub(super) struct Visibility {
    gate: RwLock<()>,
    reader_gate: RwLock<()>,
    faulted: AtomicBool,
}

pub(super) struct ReadGuard<'a> {
    _gate: RwLockReadGuard<'a, ()>,
    _gate_order: Option<LockOrderGuard>,
    _reader_gate: Option<RwLockReadGuard<'a, ()>>,
    _reader_order: Option<LockOrderGuard>,
}

impl Visibility {
    pub(super) fn check_open(&self) -> io::Result<()> {
        if self.faulted.load(Ordering::Acquire) {
            return Err(io::Error::other(
                "physical visibility fault; reopen database",
            ));
        }
        Ok(())
    }

    pub(super) fn read(&self) -> io::Result<ReadGuard<'_>> {
        let gate_order = lock_enter(LockLevel::VisibilityGate);
        let gate = self
            .gate
            .read()
            .map_err(|_| io::Error::other("physical visibility gate poisoned"))?;
        let reader_order = lock_enter(LockLevel::VisibilityReaderGate);
        let reader_gate = self
            .reader_gate
            .read()
            .map_err(|_| io::Error::other("physical visibility gate poisoned"))?;
        self.check_open()?;
        Ok(ReadGuard {
            _gate: gate,
            _gate_order: Some(gate_order),
            _reader_gate: Some(reader_gate),
            _reader_order: Some(reader_order),
        })
    }

    /// Do not wait while the caller holds a native key lock.
    pub(super) fn try_read(&self) -> io::Result<ReadGuard<'_>> {
        // Non-blocking try_read never waits, so it cannot participate in a lock-order deadlock.
        let gate = self.gate.try_read().map_err(|_| {
            io::Error::other("physical visibility gate unavailable; abort transaction")
        })?;
        self.check_open()?;
        Ok(ReadGuard {
            _gate: gate,
            _gate_order: None,
            _reader_gate: None,
            _reader_order: None,
        })
    }

    #[cfg(test)]
    pub(super) fn close(&self) -> io::Result<Closed<'_>> {
        let gate = self
            .gate
            .write()
            .map_err(|_| io::Error::other("physical visibility gate poisoned"))?;
        let reader_gate = self
            .reader_gate
            .write()
            .map_err(|_| io::Error::other("physical visibility gate poisoned"))?;
        self.check_open()?;
        Ok(Closed {
            visibility: self,
            _gate: gate,
            _reader_gate: reader_gate,
            durable: false,
            entered: false,
        })
    }

    /// Close blocking snapshot readers around a synchronous commit without
    /// aborting concurrent shared writers calling `try_read`.
    pub(super) fn close_readers(&self) -> io::Result<ClosedReaders<'_>> {
        let reader_order = lock_enter(LockLevel::VisibilityReaderGate);
        let reader_gate = self
            .reader_gate
            .write()
            .map_err(|_| io::Error::other("physical visibility gate poisoned"))?;
        self.check_open()?;
        Ok(ClosedReaders {
            visibility: self,
            _reader_gate: reader_gate,
            _reader_order: reader_order,
            durable: false,
            entered: false,
        })
    }

    /// Fence all subsequent snapshots and latest reads without waiting for readers.
    pub(super) fn fault(&self) {
        self.faulted.store(true, Ordering::Release);
    }
}

/// Unconfirmed native commits fence the instance before blocked readers wake.
#[cfg(test)]
pub(super) struct Closed<'a> {
    visibility: &'a Visibility,
    _gate: std::sync::RwLockWriteGuard<'a, ()>,
    _reader_gate: std::sync::RwLockWriteGuard<'a, ()>,
    durable: bool,
    entered: bool,
}

#[cfg(test)]
impl Closed<'_> {
    pub(super) fn before_native_commit(&mut self) {
        self.entered = true;
    }

    pub(super) fn durable(mut self) {
        self.durable = true;
    }
}

#[cfg(test)]
impl Drop for Closed<'_> {
    fn drop(&mut self) {
        if self.entered && !self.durable {
            self.visibility.fault();
        }
    }
}

/// Reader-only visibility fence for synchronous native commits.
pub(super) struct ClosedReaders<'a> {
    visibility: &'a Visibility,
    _reader_gate: std::sync::RwLockWriteGuard<'a, ()>,
    _reader_order: LockOrderGuard,
    durable: bool,
    entered: bool,
}

impl ClosedReaders<'_> {
    pub(super) fn before_native_commit(&mut self) {
        self.entered = true;
    }

    pub(super) fn durable(mut self) {
        self.durable = true;
    }
}

impl Drop for ClosedReaders<'_> {
    fn drop(&mut self) {
        if self.entered && !self.durable {
            self.visibility.fault();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::*;
    use std::sync::mpsc;
    use std::time::Duration;

    fn database(label: &str) -> Result<(Database, PathBuf)> {
        let path = std::env::temp_dir().join(format!(
            "mors-visibility-{label}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        Ok((Database::builder().create(&path)?, path))
    }

    #[test]
    fn counter_initialization_follows_existing_snapshot_even_with_gate_closed() -> Result<()> {
        let (db, path) = database("counter-snapshot")?;
        let old = db.begin_read()?;
        assert!(!old.column_ids_initialized()?);
        let tx = db.begin_write()?;
        tx.column_reserve_ids(0, 1)?;
        drop(tx);
        let new = db.begin_read()?;
        assert!(new.column_ids_initialized()?);
        let closed = db.0.visibility.close()?;
        assert!(!old.column_ids_initialized()?);
        assert!(new.column_ids_initialized()?);
        drop(closed);
        drop(old);
        drop(new);
        drop(db);
        std::fs::remove_dir_all(path)?;
        Ok(())
    }

    #[test]
    fn private_cleanup_retains_lease_after_native_transaction_is_dropped() -> Result<()> {
        let (db, path) = database("cleanup-lease")?;
        let tx = db.begin_write()?;
        WriteTransaction::set_sql_spill_rows_for_test(1);
        tx.stage_column_row(
            1,
            2,
            3,
            ColumnRowMutation {
                row_id: 1,
                expected: None,
                sort_key: vec![1],
                row: None,
            },
        )?;
        WriteTransaction::set_sql_spill_rows_for_test(4);
        assert_eq!(tx.sql_private_fragment_count_for_test(), 1);
        tx.tx
            .put(b"held-native-key", b"value")
            .map_err(io::Error::other)?;
        let aux = db.0.column_aux.lock().unwrap();
        let (entered_tx, entered_rx) = mpsc::channel();
        let worker = std::thread::spawn(move || {
            TEST_PRIVATE_CLEANUP_ENTERED.with(|slot| *slot.borrow_mut() = Some(entered_tx));
            drop(tx);
        });
        entered_rx.recv_timeout(Duration::from_secs(5)).unwrap();
        assert!(db.0.writing.lock().unwrap().exclusive);
        assert!(db.try_begin_write()?.is_none());
        let mut options = TransactionOptions::default();
        options.set_lock_timeout(0);
        let probe = db.0.db.transaction_opt(&WriteOptions::default(), &options);
        probe
            .get_for_update(b"held-native-key", true)
            .map_err(io::Error::other)?;
        drop(probe);
        drop(aux);
        worker.join().unwrap();
        assert!(!db.0.writing.lock().unwrap().exclusive);
        drop(db);
        std::fs::remove_dir_all(path)?;
        Ok(())
    }

    fn native_commit(db: &Database, pairs: &[(&[u8], &[u8])], sync: bool) -> Result<()> {
        let mut options = WriteOptions::default();
        options.set_sync(sync);
        let tx =
            db.0.db
                .transaction_opt(&options, &TransactionOptions::default());
        for (key, value) in pairs {
            tx.put(key, value).map_err(io::Error::other)?;
        }
        tx.commit().map_err(io::Error::other)
    }

    #[test]
    fn rejected_before_native_commit_does_not_fence() -> Result<()> {
        let (db, path) = database("rejected")?;
        let owner = db.0.clone();
        let commit = owner.commit.lock().unwrap();
        let closed = owner.visibility.close()?;
        drop(closed);
        drop(commit);
        drop(db.begin_read()?);
        drop(owner);
        drop(db);
        std::fs::remove_dir_all(path)?;
        Ok(())
    }

    #[test]
    fn typed_commit_failure_distinguishes_rejection_and_unknown() -> Result<()> {
        let (db, path) = database("typed-commit")?;
        let tx = db.begin_write()?;
        tx.poisoned.set(true);
        assert!(matches!(
            tx.with_commit_lock(WriteTransaction::commit_locked_typed)?,
            Err(CommitFailure::Rejected(_))
        ));
        drop(db.begin_read()?);

        let (entered, entered_rx) = mpsc::channel();
        let (resume, resume_rx) = mpsc::channel();
        TEST_COMMIT_BARRIER.with(|slot| {
            *slot.borrow_mut() = Some(TestCommitBarrier {
                entered,
                resume: resume_rx,
                fail: true,
            });
        });
        let tx = db.begin_write()?;
        resume.send(()).map_err(io::Error::other)?;
        assert!(matches!(
            tx.with_commit_lock(WriteTransaction::commit_locked_typed)?,
            Err(CommitFailure::Unknown(_))
        ));
        entered_rx.recv().map_err(io::Error::other)?;
        assert!(db.begin_read().is_err());
        drop(db);
        std::fs::remove_dir_all(path)?;
        Ok(())
    }

    #[test]
    fn simulated_native_entry_failure_fences_until_reopen() -> Result<()> {
        let (db, path) = database("native-fault")?;
        let owner = db.0.clone();
        let commit = owner.commit.lock().unwrap();
        let mut closed = owner.visibility.close()?;
        closed.before_native_commit();
        // Model a native commit returning an error at its entry boundary.
        // This does not inject a RocksDB or operating-system failure.
        let injected: Result<()> = Err(io::Error::other("injected native commit error"));
        assert!(injected.is_err());
        drop(closed);
        drop(commit);
        assert!(db.begin_read().is_err());
        assert!(db.begin_write().is_err());
        drop(owner);
        drop(db);
        let reopened = Database::builder().open(&path)?;
        drop(reopened.begin_read()?);
        drop(reopened);
        std::fs::remove_dir_all(path)?;
        Ok(())
    }

    #[test]
    fn ordinary_publisher_watermark_lock_cannot_run_under_closed_gate() -> Result<()> {
        let (db, path) = database("publisher-capability")?;
        let _publisher = crate::storage::column_mvcc::Publisher::open(&db)?;
        let tx = db.begin_shared_write()?;
        let owner = db.0.clone();
        let commit = owner.commit.lock().unwrap();
        let closed = owner.visibility.close()?;
        // publish_checked_in uses this same locking read of WATERMARK. A
        // drainer needs a distinct locked-latest capability before it can
        // prepare another item while keeping the physical gate closed.
        assert!(tx.column_lock([1, 9, 1]).is_err());
        drop(closed);
        drop(commit);
        assert!(tx.commit().is_err());
        drop(owner);
        drop(db);
        std::fs::remove_dir_all(path)?;
        Ok(())
    }

    #[test]
    fn history_and_private_latest_reads_reject_without_waiting_and_poison() -> Result<()> {
        let (db, path) = database("direct-latest")?;
        let tx = db.begin_shared_write()?;
        assert!(!tx.history_registered("default.t")?);
        assert!(!tx.history_policy_exists("policy")?);
        tx.history_reject_replaced_target("default.t", 1, 1)?;
        drop(tx.ephemeral_savepoint()?);
        let fragment = crate::column_buffer::FragmentRef {
            tenant: 1,
            table: 1,
            owner: 1,
            generation: 1,
            piece: 1,
            bytes: 1,
            checksum: 0,
            first_sequence: 1,
            end_sequence: 2,
        };
        assert!(
            tx.column_read_private(&fragment, 1)
                .unwrap_err()
                .to_string()
                .contains("missing private fragment")
        );
        tx.tx
            .put(b"held/history-key", b"private")
            .map_err(io::Error::other)?;
        let owner = db.0.clone();
        let commit = owner.commit.lock().unwrap();
        let closed = owner.visibility.close()?;
        let (checked_tx, checked_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        let worker = std::thread::spawn(move || {
            let errors = [
                tx.history_registered("default.t").unwrap_err(),
                tx.history_policy_exists("policy").unwrap_err(),
                tx.column_read_private(&fragment, 1).unwrap_err(),
                tx.history_reject_replaced_target("default.t", 1, 1)
                    .unwrap_err(),
                match tx.ephemeral_savepoint() {
                    Err(error) => error,
                    Ok(_) => panic!("savepoint unexpectedly passed the closed gate"),
                },
            ];
            checked_tx.send(errors).unwrap();
            release_rx.recv_timeout(Duration::from_secs(5)).unwrap();
            tx.commit().is_err()
        });
        let errors = checked_rx.recv_timeout(Duration::from_secs(2)).unwrap();
        for error in errors {
            assert!(
                error.to_string().contains("visibility gate unavailable"),
                "{error}"
            );
        }
        drop(closed);
        drop(commit);
        release_tx.send(()).unwrap();
        assert!(worker.join().unwrap());
        drop(owner);
        drop(db);
        std::fs::remove_dir_all(path)?;
        Ok(())
    }

    #[test]
    fn two_native_commits_wait_for_one_barrier_and_old_snapshot_drop_progresses() -> Result<()> {
        const T: TableDefinition<&str, &[u8]> = TableDefinition::new("visibility_test");
        let (db, path) = database("sync")?;
        let publisher = crate::storage::column_mvcc::Publisher::open(&db)?;
        let setup = db.begin_write()?;
        setup.open_table(T)?.insert("a", b"old".as_slice())?;
        setup.commit()?;
        native_commit(
            &db,
            &[
                (b"physical-a", b"old"),
                (b"physical-b", b"old"),
                (b"\x05column/\x01\x02\x2a", b"old"),
                (b"audit/index", b"old"),
            ],
            true,
        )?;
        let old = db.begin_read()?;
        let mut active = db.begin_shared_write()?;
        let latest = db.begin_shared_write()?;
        active.open_table(T)?.insert("own", b"local".as_slice())?;
        let owner = db.0.clone();
        let reader_owner = owner.clone();
        let commit = owner.commit.lock().unwrap();
        let mut closed = owner.visibility.close()?;
        closed.before_native_commit();
        let txn1 = [b"\x05column/\x01\x09\x03".as_slice(), &1u64.to_be_bytes()].concat();
        let txn2 = [b"\x05column/\x01\x09\x03".as_slice(), &2u64.to_be_bytes()].concat();
        native_commit(
            &db,
            &[
                (b"physical-a", b"new-a"),
                (b"\x05column/\x01\x09\x01", &1u64.to_be_bytes()),
                (&txn1, &1u64.to_be_bytes()),
            ],
            false,
        )?;
        native_commit(
            &db,
            &[
                (b"physical-b", b"new-b"),
                (b"\x05column/\x01\x02\x2a", b"new"),
                (b"audit/index", b"new"),
                (b"\x05column/\x01\x09\x01", &2u64.to_be_bytes()),
                (&txn2, &2u64.to_be_bytes()),
            ],
            false,
        )?;

        let (started_tx, started_rx) = mpsc::channel();
        let (result_tx, result_rx) = mpsc::channel();
        let (latest_started_tx, latest_started_rx) = mpsc::channel();
        let (latest_result_tx, latest_result_rx) = mpsc::channel();
        let latest_reader = std::thread::spawn(move || {
            latest_started_tx.send(()).unwrap();
            let value = latest.column_get([1, 2, 42]);
            latest_result_tx.send(value).unwrap();
            latest.abort().unwrap();
        });
        let reader = std::thread::spawn(move || {
            let db = Database(reader_owner);
            started_tx.send(()).unwrap();
            let result = db.begin_read().and_then(|view| {
                Ok((
                    view.snapshot.get(b"physical-a").map_err(io::Error::other)?,
                    view.snapshot.get(b"physical-b").map_err(io::Error::other)?,
                ))
            });
            result_tx.send(result).unwrap();
        });
        started_rx.recv_timeout(Duration::from_secs(2)).unwrap();
        latest_started_rx
            .recv_timeout(Duration::from_secs(2))
            .unwrap();
        assert!(result_rx.recv_timeout(Duration::from_millis(100)).is_err());
        let latest_error = latest_result_rx
            .recv_timeout(Duration::from_secs(2))
            .unwrap()
            .unwrap_err();
        assert!(
            latest_error
                .to_string()
                .contains("visibility gate unavailable")
        );
        assert_eq!(
            old.snapshot
                .get(b"physical-a")
                .map_err(io::Error::other)?
                .as_deref(),
            Some(b"old".as_slice())
        );
        assert_eq!(active.open_table(T)?.get("a")?.unwrap().value(), b"old");
        assert_eq!(active.open_table(T)?.get("own")?.unwrap().value(), b"local");
        {
            let old_view = crate::storage::column_mvcc::ReadView::borrow_snapshot(&old)?;
            assert_eq!(old_view.read_seq, 0);
            assert_eq!(old_view.committed_transaction(1)?, None);
        }
        assert_eq!(
            active
                .column_read_snapshot()
                .column_get([1, 2, 42])?
                .as_deref(),
            Some(b"old".as_slice())
        );
        assert_eq!(
            table::Source::Write(&active)
                .raw_get(b"audit/index")?
                .as_deref(),
            Some(b"old".as_slice())
        );
        // Snapshot unregister uses column_protection, not the closed gate.
        drop(old);
        db.0.db.flush_wal(true).map_err(io::Error::other)?;
        closed.durable();
        drop(commit);
        let (a, b) = result_rx.recv_timeout(Duration::from_secs(2)).unwrap()?;
        assert_eq!(a.as_deref(), Some(b"new-a".as_slice()));
        assert_eq!(b.as_deref(), Some(b"new-b".as_slice()));
        reader.join().unwrap();
        latest_reader.join().unwrap();
        let view = publisher.read_view()?;
        assert_eq!(view.read_seq, 2);
        assert_eq!(view.catalog_root, 0);
        assert_eq!(view.committed_transaction(1)?, Some(1));
        assert_eq!(view.committed_transaction(2)?, Some(2));
        drop(view);
        active.refresh_statement_snapshot()?;
        assert_eq!(
            active
                .column_read_snapshot()
                .column_get([1, 2, 42])?
                .as_deref(),
            Some(b"new".as_slice())
        );
        assert_eq!(
            table::Source::Write(&active)
                .raw_get(b"audit/index")?
                .as_deref(),
            Some(b"new".as_slice())
        );
        assert_eq!(active.open_table(T)?.get("own")?.unwrap().value(), b"local");
        active.abort()?;
        drop(owner);
        drop(db);
        std::fs::remove_dir_all(path)?;
        Ok(())
    }

    #[test]
    fn failed_barrier_fences_latest_reads_and_writes_but_not_old_snapshot() -> Result<()> {
        let (db, path) = database("fault")?;
        let publisher = crate::storage::column_mvcc::Publisher::open(&db)?;
        native_commit(
            &db,
            &[(b"physical-a", b"old"), (b"physical-b", b"old")],
            true,
        )?;
        let old = db.begin_read()?;
        let active = db.begin_shared_write()?;
        let owner = db.0.clone();
        let reader_owner = owner.clone();
        let commit = owner.commit.lock().unwrap();
        let mut closed = owner.visibility.close()?;
        closed.before_native_commit();
        let txn1 = [b"\x05column/\x01\x09\x03".as_slice(), &1u64.to_be_bytes()].concat();
        let txn2 = [b"\x05column/\x01\x09\x03".as_slice(), &2u64.to_be_bytes()].concat();
        native_commit(
            &db,
            &[
                (b"physical-a", b"new-a"),
                (b"\x05column/\x01\x09\x01", &1u64.to_be_bytes()),
                (&txn1, &1u64.to_be_bytes()),
            ],
            false,
        )?;
        native_commit(
            &db,
            &[
                (b"physical-b", b"new-b"),
                (b"\x05column/\x01\x09\x01", &2u64.to_be_bytes()),
                (&txn2, &2u64.to_be_bytes()),
            ],
            false,
        )?;
        let (started_tx, started_rx) = mpsc::channel();
        let (result_tx, result_rx) = mpsc::channel();
        let reader = std::thread::spawn(move || {
            let db = Database(reader_owner);
            started_tx.send(()).unwrap();
            result_tx.send(db.begin_read().is_err()).unwrap();
        });
        started_rx.recv_timeout(Duration::from_secs(2)).unwrap();
        assert!(result_rx.recv_timeout(Duration::from_millis(100)).is_err());
        // Simulated sync failure: no system call is failed by this test.
        drop(closed);
        assert!(result_rx.recv_timeout(Duration::from_secs(2)).unwrap());
        reader.join().unwrap();
        drop(commit);
        assert_eq!(
            old.snapshot
                .get(b"physical-a")
                .map_err(io::Error::other)?
                .as_deref(),
            Some(b"old".as_slice())
        );
        assert!(db.begin_read().is_err());
        assert!(publisher.resolve(1).is_err());
        assert!(db.column_safe_watermark().is_err());
        assert!(active.column_get([1, 2, 42]).is_err());
        assert!(active.column_lock([1, 2, 42]).is_err());
        assert!(active.history_registered("default.t").is_err());
        assert!(active.history_policy_exists("policy").is_err());
        assert!(active.commit().is_err());
        assert!(db.begin_write().is_err());
        assert!(db.try_column_gc_phase(|_, _| Ok(())).is_err());
        {
            let leases = owner.writing.lock().unwrap();
            assert_eq!(leases.shared, 0);
            assert!(!leases.exclusive);
        }
        drop(old);
        drop(owner);
        drop(db);
        let reopened = Database::builder().open(&path)?;
        let snapshot = reopened.begin_read()?;
        let view = crate::storage::column_mvcc::ReadView::borrow_snapshot(&snapshot)?;
        let a = snapshot
            .snapshot
            .get(b"physical-a")
            .map_err(io::Error::other)?;
        let b = snapshot
            .snapshot
            .get(b"physical-b")
            .map_err(io::Error::other)?;
        match view.read_seq {
            0 => {
                assert_eq!(a.as_deref(), Some(b"old".as_slice()));
                assert_eq!(b.as_deref(), Some(b"old".as_slice()));
                assert_eq!(view.committed_transaction(1)?, None);
                assert_eq!(view.committed_transaction(2)?, None);
            }
            1 => {
                assert_eq!(a.as_deref(), Some(b"new-a".as_slice()));
                assert_eq!(b.as_deref(), Some(b"old".as_slice()));
                assert_eq!(view.committed_transaction(1)?, Some(1));
                assert_eq!(view.committed_transaction(2)?, None);
            }
            2 => {
                assert_eq!(a.as_deref(), Some(b"new-a".as_slice()));
                assert_eq!(b.as_deref(), Some(b"new-b".as_slice()));
                assert_eq!(view.committed_transaction(1)?, Some(1));
                assert_eq!(view.committed_transaction(2)?, Some(2));
            }
            seq => panic!("unexpected recovered watermark {seq}"),
        }
        drop(view);
        drop(snapshot);
        drop(reopened);
        std::fs::remove_dir_all(path)?;
        Ok(())
    }

    #[test]
    fn logtail_watermark_waits_for_confirmed_publication() -> Result<()> {
        for durable in [true, false] {
            let (db, path) = database("logtail-watermark")?;
            let before = db.published_read_sequence()?;
            let owner = db.0.clone();
            let mut gate = owner.visibility.close_readers()?;
            gate.before_native_commit();
            native_commit(&db, &[(b"k", b"new")], false)?;

            let (started, starting) = mpsc::channel();
            let (sampled, samples) = mpsc::channel();
            let sampler = Database(owner.clone());
            let worker = std::thread::spawn(move || {
                started.send(()).unwrap();
                sampled.send(sampler.published_read_sequence()).unwrap();
            });
            starting.recv_timeout(Duration::from_secs(2)).unwrap();
            assert_eq!(
                samples
                    .recv_timeout(Duration::from_millis(100))
                    .unwrap_err(),
                mpsc::RecvTimeoutError::Timeout
            );
            if durable {
                owner.db.flush_wal(true).map_err(io::Error::other)?;
                gate.durable();
            } else {
                drop(gate);
            }
            let result = samples.recv_timeout(Duration::from_secs(2)).unwrap();
            worker.join().unwrap();
            if durable {
                assert!(result? > before);
            } else {
                assert!(result.unwrap_err().to_string().contains("visibility fault"));
                assert!(db.published_read_sequence().is_err());
            }
            assert!(owner.column_protection.lock().unwrap().snapshots.is_empty());
            drop(owner);
            drop(db);
            std::fs::remove_dir_all(path)?;
        }
        Ok(())
    }

    #[test]
    fn close_readers_fences_blocked_reader_while_allowing_shared_try_read() -> Result<()> {
        let (db, path) = database("close-readers")?;
        native_commit(&db, &[(b"k", b"old")], true)?;
        let shared = db.begin_shared_write()?;
        let owner = db.0.clone();
        let reader_owner = owner.clone();
        let commit = owner.commit.lock().unwrap();
        let mut closed = owner.visibility.close_readers()?;
        closed.before_native_commit();
        // Concurrent shared writer nonblocking reads must stay open under close_readers.
        assert!(!shared.history_registered("default.t")?);
        assert_eq!(shared.column_get([1, 2, 42])?, None);
        native_commit(&db, &[(b"k", b"new")], true)?;

        let (started_tx, started_rx) = mpsc::channel();
        let (result_tx, result_rx) = mpsc::channel();
        let reader = std::thread::spawn(move || {
            let db = Database(reader_owner);
            started_tx.send(()).unwrap();
            let result = db
                .begin_read()
                .and_then(|view| view.snapshot.get(b"k").map_err(io::Error::other));
            result_tx.send(result).unwrap();
        });
        started_rx.recv_timeout(Duration::from_secs(2)).unwrap();
        assert!(result_rx.recv_timeout(Duration::from_millis(100)).is_err());

        // Dropping without durable() models Unknown: faulted is published before
        // reader_gate unlocks, so the blocked reader cannot observe the commit.
        drop(closed);
        drop(commit);
        let reader_err = result_rx
            .recv_timeout(Duration::from_secs(2))
            .unwrap()
            .unwrap_err();
        assert!(
            reader_err.to_string().contains("physical visibility fault"),
            "{reader_err}"
        );
        reader.join().unwrap();
        assert!(shared.column_get([1, 2, 42]).is_err());
        shared.abort()?;
        drop(owner);
        drop(db);
        std::fs::remove_dir_all(path)?;
        Ok(())
    }
}
