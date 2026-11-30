//! Immediate reservation and ordered native commit of two identified writers.
use super::*;
use std::ops::Deref;
use std::sync::{Weak, atomic::AtomicBool};

#[cfg(test)]
thread_local! {
    pub(super) static FAIL_CONSTRUCTION: Cell<bool> = const { Cell::new(false) };
    pub(crate) static BEFORE_PAIR_FLUSH: RefCell<Option<TestCommitBarrier>> = const { RefCell::new(None) };
    pub(crate) static AFTER_PAIR_FLUSH: RefCell<Option<TestCommitBarrier>> = const { RefCell::new(None) };
    pub(crate) static FAIL_PAIR_AFTER_FIRST: Cell<bool> = const { Cell::new(false) };
}

/// Holds the seal until both this owner and every issued writer have gone away.
pub(super) struct PairCore {
    owner: Arc<Inner>,
    aborted: AtomicBool,
}

impl Drop for PairCore {
    fn drop(&mut self) {
        let mut state = self.owner.writing.lock().unwrap_or_else(|e| e.into_inner());
        debug_assert!(state.pair_sealed && state.shared == 2 && !state.exclusive);
        state.shared -= 2;
        state.pair_sealed = false;
        self.owner.ready.notify_all();
    }
}

/// A member is bound to one group, one owner and one of the two slots.
/// Cloning or retaining this ticket cannot extend the seal.
#[derive(Clone)]
pub(crate) struct PairMember {
    group: Weak<PairCore>,
    slot: usize,
}

pub(crate) struct SealedPair {
    core: Option<Arc<PairCore>>,
    used: [bool; 2],
}

/// Native transaction and private cleanup must finish before releasing core.
pub(crate) struct PairWrite {
    tx: Option<WriteTransaction>,
    core: Arc<PairCore>,
    slot: usize,
}

/// This borrow is created only for a verified pair member under the commit
/// lock and closed visibility gate. It has no snapshot or auxiliary writes.
#[allow(dead_code)] // The MVCC caller is not connected yet.
pub(crate) struct PairColumns<'a>(&'a NativeTx);

#[allow(dead_code)] // The MVCC caller is not connected yet.
impl PairColumns<'_> {
    pub(crate) fn get(&self, key: &[u8]) -> Result<Option<Vec<u8>>> {
        column_space::reject_private(key)?;
        self.0
            .get(column_space::physical_key(key)?)
            .map_err(io::Error::other)
    }

    pub(crate) fn lock(&self, key: &[u8]) -> Result<Option<Vec<u8>>> {
        column_space::reject_private(key)?;
        self.0
            .get_for_update(column_space::physical_key(key)?, true)
            .map_err(io::Error::other)
    }

    pub(crate) fn put(&self, key: &[u8], value: &[u8]) -> Result<()> {
        column_space::reject_private(key)?;
        self.0
            .put(column_space::physical_key(key)?, value)
            .map_err(io::Error::other)
    }
}

#[derive(Debug)]
#[allow(dead_code)] // The MVCC caller is not connected yet.
pub(crate) enum PairCommitError {
    Rejected(io::Error),
    FirstUnknown { first: io::Error, second: io::Error },
    BothUnknown(io::Error),
}

impl Database {
    #[cfg(test)]
    pub(crate) fn test_pair_is_sealed(&self) -> bool {
        self.0.writing.lock().unwrap().pair_sealed
    }

    #[cfg(test)]
    pub(crate) fn test_latest_gate_is_closed(&self) -> bool {
        self.0.visibility.try_read().is_err()
    }

    /// Caller has already acquired both logical locks and Engine permits.
    /// Busy, concurrent admission, stopping or an unavailable visibility gate
    /// immediately returns None, without draining or changing writer state.
    pub(crate) fn try_seal_pair(&self, stopping: &AtomicBool) -> Result<Option<SealedPair>> {
        let mut state = match self.0.writing.try_lock() {
            Ok(state) => state,
            Err(std::sync::TryLockError::WouldBlock) => return Ok(None),
            Err(std::sync::TryLockError::Poisoned(_)) => {
                return Err(io::Error::other("writer gate poisoned"));
            }
        };
        #[cfg(test)]
        if state.test_draining {
            return Ok(None);
        }
        if stopping.load(Ordering::Acquire)
            || state.pair_sealed
            || state.exclusive
            || state.shared != 0
        {
            return Ok(None);
        }
        // The try operation cannot wait for an existing physical close.
        let visible = match self.0.visibility.try_read() {
            Ok(visible) => visible,
            Err(_) => return Ok(None),
        };
        state.shared = 2;
        state.pair_sealed = true;
        let core = Arc::new(PairCore {
            owner: self.0.clone(),
            aborted: AtomicBool::new(false),
        });
        drop(visible);
        Ok(Some(SealedPair {
            core: Some(core),
            used: [false; 2],
        }))
    }
}

impl SealedPair {
    /// Owns both native writes and returns only after their shared WAL sync.
    /// The MVCC caller must first prove the two logical mutations are
    /// eligible. Prepare each member's bounded writes through its restricted
    /// borrow. B sees the latest database state after A releases its locks.
    #[allow(dead_code)] // The MVCC caller is not connected yet.
    pub(crate) fn commit_pair<A, B>(
        &self,
        db: &Database,
        first: WriteTransaction,
        second: WriteTransaction,
        prepare_first: impl FnOnce(PairColumns<'_>) -> Result<A>,
        prepare_second: impl FnOnce(PairColumns<'_>) -> Result<B>,
    ) -> std::result::Result<(A, B), PairCommitError> {
        let owner = &db.0;
        if !owner.persistent {
            return Err(PairCommitError::Rejected(io::Error::other(
                "pair WAL sync requires a persistent database",
            )));
        }
        let _commit = owner
            .commit
            .lock()
            .map_err(|_| PairCommitError::Rejected(io::Error::other("commit gate poisoned")))?;
        self.check_unlocked_native_members(db, &first, &second)
            .map_err(PairCommitError::Rejected)?;
        // The pair already owns both slots. Native key acquisition under the
        // visibility gate still fails immediately if a key is contended.
        first.tx.set_no_lock_wait();
        second.tx.set_no_lock_wait();
        let mut closed = owner
            .visibility
            .close()
            .map_err(PairCommitError::Rejected)?;
        let first_result =
            prepare_first(PairColumns(&first.tx)).map_err(PairCommitError::Rejected)?;
        closed.before_native_commit();
        match first.tx.commit_without_sync() {
            Ok(()) => {}
            Err(rocksdb::LateCommitError::Rejected { reason, .. }) => {
                closed.first_native_rejected();
                return Err(PairCommitError::Rejected(io::Error::other(reason)));
            }
            Err(rocksdb::LateCommitError::Native(error)) => {
                return Err(first_unknown(
                    io::Error::other(error),
                    io::Error::other("second native commit not entered"),
                ));
            }
        }
        #[cfg(test)]
        if FAIL_PAIR_AFTER_FIRST.with(|flag| flag.replace(false)) {
            return Err(first_unknown(
                io::Error::other("WAL sync not reached"),
                io::Error::other("injected failure before second prepare"),
            ));
        }
        let second_result = prepare_second(PairColumns(&second.tx))
            .map_err(|error| first_unknown(io::Error::other("WAL sync not reached"), error))?;
        match second.tx.commit_without_sync() {
            Ok(()) => {}
            Err(rocksdb::LateCommitError::Rejected { reason, .. }) => {
                return Err(first_unknown(
                    io::Error::other("WAL sync not reached"),
                    io::Error::other(reason),
                ));
            }
            Err(rocksdb::LateCommitError::Native(error)) => {
                return Err(PairCommitError::BothUnknown(io::Error::other(error)));
            }
        }
        #[cfg(test)]
        if let Some(barrier) = BEFORE_PAIR_FLUSH.with(|slot| slot.borrow_mut().take()) {
            let pause = || -> Result<()> {
                barrier.entered.send(()).map_err(io::Error::other)?;
                barrier
                    .resume
                    .recv_timeout(std::time::Duration::from_secs(5))
                    .map_err(io::Error::other)?;
                if barrier.fail {
                    return Err(io::Error::other("injected failure before pair WAL sync"));
                }
                Ok(())
            };
            pause().map_err(PairCommitError::BothUnknown)?;
        }
        owner
            .db
            .flush_wal(true)
            .map_err(|error| PairCommitError::BothUnknown(io::Error::other(error)))?;
        closed.durable();
        if crate::batch::telemetry_enabled() {
            eprintln!("paired_wal durable_native_commits=2 successful_flushes=1 group_size=2");
        }
        #[cfg(test)]
        if let Some(barrier) = AFTER_PAIR_FLUSH.with(|slot| slot.borrow_mut().take()) {
            barrier
                .entered
                .send(())
                .map_err(|error| PairCommitError::BothUnknown(io::Error::other(error)))?;
            barrier
                .resume
                .recv_timeout(std::time::Duration::from_secs(5))
                .map_err(|error| PairCommitError::BothUnknown(io::Error::other(error)))?;
        }
        Ok((first_result, second_result))
    }

    /// This checks only ownership and already-held native state. A publisher
    /// must additionally validate both staged mutations and latest metadata
    /// under the commit boundary before it can enter native commit.
    pub(crate) fn check_unlocked_native_members(
        &self,
        db: &Database,
        first: &WriteTransaction,
        second: &WriteTransaction,
    ) -> Result<()> {
        let core = self
            .core
            .as_ref()
            .ok_or_else(|| io::Error::other("pair aborted"))?;
        if self.used != [true, true]
            || core.aborted.load(Ordering::Acquire)
            || !Arc::ptr_eq(&db.0, &core.owner)
        {
            return Err(io::Error::other("pair is not a live complete seal"));
        }
        for (slot, tx) in [first, second].into_iter().enumerate() {
            let member = tx.lease.4.as_ref().is_some_and(|(member, member_slot)| {
                Arc::ptr_eq(member, core) && *member_slot == slot
            });
            let pending = tx.column_pending.borrow();
            if !member
                || !Arc::ptr_eq(&tx.lease.0, &core.owner)
                || tx.poisoned.get()
                || tx.private_generation.is_some()
                || !tx.pending_history_empty()
                || tx.native_savepoint_depth.get() != 0
                || tx.statement.borrow().is_some()
                || !tx.sql_savepoints.borrow().is_empty()
                || !tx.new_column_tables.borrow().is_empty()
                || pending.as_ref().is_some_and(|p| {
                    p.writes.pending
                        || !p.writes.fragments.is_empty()
                        || !p.writes.retired_fragments.is_empty()
                })
                || tx.tx.locked_key_count() != 0
                || !tx.tx.get_writebatch().is_empty()
            {
                return Err(io::Error::other(
                    "pair member has unproved native or private state",
                ));
            }
        }
        Ok(())
    }

    pub(crate) fn members(&self) -> Result<[PairMember; 2]> {
        let group = Arc::downgrade(
            self.core
                .as_ref()
                .ok_or_else(|| io::Error::other("pair aborted"))?,
        );
        Ok([
            PairMember {
                group: group.clone(),
                slot: 0,
            },
            PairMember { group, slot: 1 },
        ])
    }

    /// Consumes exactly the ticket's slot. Any error aborts the pair; issued
    /// transactions retain the seal until their native and private cleanup ends.
    pub(crate) fn begin_member(&mut self, db: &Database, member: &PairMember) -> Result<PairWrite> {
        let result = self.begin_member_inner(db, member);
        if result.is_err() {
            self.abort();
        }
        result
    }

    fn begin_member_inner(&mut self, db: &Database, member: &PairMember) -> Result<PairWrite> {
        let core = self
            .core
            .as_ref()
            .ok_or_else(|| io::Error::other("pair aborted"))?;
        if !Arc::ptr_eq(&db.0, &core.owner)
            || !Weak::ptr_eq(&member.group, &Arc::downgrade(core))
            || member.slot >= 2
            || self.used[member.slot]
        {
            return Err(io::Error::other(
                "pair member owner, group or slot mismatch",
            ));
        }
        self.used[member.slot] = true;
        let foreground = !MAINTENANCE_THREAD.with(Cell::get);
        if foreground {
            db.0.foreground_writes.fetch_add(1, Ordering::Relaxed);
            db.0.record_foreground_write();
        }
        let lease = WriterLease(
            db.0.clone(),
            true,
            foreground,
            false,
            Some((core.clone(), member.slot)),
        );
        let tx = db.write_from_lease(lease, true)?;
        Ok(PairWrite {
            tx: Some(tx),
            core: core.clone(),
            slot: member.slot,
        })
    }

    pub(crate) fn abort(&mut self) {
        if let Some(core) = self.core.take() {
            core.aborted.store(true, Ordering::Release);
        }
    }
}

fn first_unknown(first: io::Error, second: io::Error) -> PairCommitError {
    PairCommitError::FirstUnknown { first, second }
}

impl Deref for PairWrite {
    type Target = WriteTransaction;
    fn deref(&self) -> &Self::Target {
        self.tx.as_ref().expect("live pair writer")
    }
}
impl PairWrite {
    #[cfg(test)]
    fn try_exclusive(&mut self) -> Result<bool> {
        self.tx.as_mut().expect("live pair writer").try_exclusive()
    }
    /// Synchronous members can use the ordinary SQL publisher. The transaction
    /// retains its seal through the lease, including through private cleanup.
    pub(crate) fn into_sync_transaction(mut self) -> Result<WriteTransaction> {
        let valid_lease = self.tx.as_ref().is_some_and(|tx| {
            tx.lease
                .4
                .as_ref()
                .is_some_and(|(core, slot)| Arc::ptr_eq(core, &self.core) && *slot == self.slot)
        });
        if !valid_lease || self.core.aborted.load(Ordering::Acquire) {
            return Err(io::Error::other("pair aborted"));
        }
        Ok(self.tx.take().expect("live pair writer"))
    }

    #[cfg(test)]
    fn commit(self) -> Result<()> {
        self.into_sync_transaction()?.commit()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::column_mvcc::{Publisher, ReadView};
    use std::sync::mpsc;
    use std::time::Duration;

    fn database() -> Result<Database> {
        Database::builder().create_with_backend(backends::InMemoryBackend::new())
    }
    fn pair(db: &Database) -> Result<SealedPair> {
        Ok(db
            .try_seal_pair(&AtomicBool::new(false))?
            .expect("idle pair"))
    }

    const WATERMARK: &[u8] = &[1, 9, 1];
    const VALUE_A: &[u8] = &[1, 2, 41];
    const VALUE_B: &[u8] = &[1, 2, 42];

    fn persistent_pair_path() -> PathBuf {
        std::env::temp_dir().join(format!(
            "mors-native-pair-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ))
    }

    fn staged_native_pair(
        db: &Database,
    ) -> Result<(SealedPair, WriteTransaction, WriteTransaction)> {
        Publisher::open(db)?;
        let seed = db.begin_write()?;
        seed.column_put(VALUE_A, b"old")?;
        seed.column_put(VALUE_B, b"old")?;
        seed.commit()?;
        let mut group = pair(db)?;
        let [a, b] = group.members()?;
        let a = group.begin_member(db, &a)?.into_sync_transaction()?;
        let b = group.begin_member(db, &b)?.into_sync_transaction()?;
        Ok((group, a, b))
    }

    fn stage_native_row(
        columns: PairColumns<'_>,
        id: u64,
        previous: u64,
        key: &[u8],
    ) -> Result<u64> {
        assert_eq!(
            columns.lock(WATERMARK)?.as_deref(),
            Some(previous.to_be_bytes().as_slice())
        );
        let seq = previous + 1;
        let result_key = [&[1, 9, 3], id.to_be_bytes().as_slice()].concat();
        columns.put(key, b"new")?;
        columns.put(&result_key, &seq.to_be_bytes())?;
        columns.put(WATERMARK, &seq.to_be_bytes())?;
        Ok(seq)
    }

    #[test]
    fn native_pair_boundary_waits_for_shared_wal_sync() -> Result<()> {
        let path = persistent_pair_path();
        let db = Database::builder().create(&path)?;
        let (group, a, b) = staged_native_pair(&db)?;
        let old = db.begin_read()?;
        let worker_db = Database(db.0.clone());
        let (entered_tx, entered_rx) = mpsc::channel();
        let (resume_tx, resume_rx) = mpsc::channel();
        let worker = std::thread::spawn(move || {
            BEFORE_PAIR_FLUSH.with(|slot| {
                slot.replace(Some(TestCommitBarrier {
                    entered: entered_tx,
                    resume: resume_rx,
                    fail: false,
                }));
            });
            group.commit_pair(
                &worker_db,
                a,
                b,
                |columns| stage_native_row(columns, 101, 0, VALUE_A),
                |columns| stage_native_row(columns, 102, 1, VALUE_B),
            )
        });
        entered_rx.recv_timeout(Duration::from_secs(5)).unwrap();
        assert!(db.try_begin_write()?.is_none());
        assert_eq!(old.column_get(VALUE_A)?.as_deref(), Some(b"old".as_slice()));
        assert_eq!(old.column_get(VALUE_B)?.as_deref(), Some(b"old".as_slice()));
        let reader_db = Database(db.0.clone());
        let (read_entered_tx, read_entered_rx) = mpsc::channel();
        let (result_tx, result_rx) = mpsc::channel();
        let reader = std::thread::spawn(move || {
            TEST_SNAPSHOT_ENTERED.with(|slot| slot.replace(Some(read_entered_tx)));
            result_tx.send(reader_db.begin_read()).unwrap();
        });
        read_entered_rx
            .recv_timeout(Duration::from_secs(5))
            .unwrap();
        assert!(matches!(
            result_rx.recv_timeout(Duration::from_millis(80)),
            Err(mpsc::RecvTimeoutError::Timeout)
        ));
        resume_tx.send(()).unwrap();
        assert_eq!(worker.join().unwrap().unwrap(), (1, 2));
        let snapshot = result_rx.recv_timeout(Duration::from_secs(5)).unwrap()?;
        reader.join().unwrap();
        assert_eq!(
            snapshot.column_get(VALUE_A)?.as_deref(),
            Some(b"new".as_slice())
        );
        assert_eq!(
            snapshot.column_get(VALUE_B)?.as_deref(),
            Some(b"new".as_slice())
        );
        let view = ReadView::borrow_snapshot(&snapshot)?;
        assert_eq!(view.read_seq, 2);
        assert_eq!(view.committed_transaction(101)?, Some(1));
        assert_eq!(view.committed_transaction(102)?, Some(2));
        drop(snapshot);
        drop(old);
        drop(db);
        let reopened = Database::builder().open(&path)?;
        let view = ReadView::from_snapshot(reopened.begin_read()?)?;
        assert_eq!(view.read_seq, 2);
        assert_eq!(view.committed_transaction(101)?, Some(1));
        assert_eq!(view.committed_transaction(102)?, Some(2));
        drop(view);
        drop(reopened);
        std::fs::remove_dir_all(path)?;
        Ok(())
    }

    #[test]
    fn native_pair_boundary_fences_first_unknown_and_reopens_prefix() -> Result<()> {
        let path = persistent_pair_path();
        let db = Database::builder().create(&path)?;
        let (group, a, b) = staged_native_pair(&db)?;
        let old = db.begin_read()?;
        let failure = group.commit_pair(
            &db,
            a,
            b,
            |columns| stage_native_row(columns, 101, 0, VALUE_A),
            |columns| -> Result<u64> {
                stage_native_row(columns, 102, 1, VALUE_B)?;
                Err(io::Error::other("B rejected before entering native commit"))
            },
        );
        let Err(PairCommitError::FirstUnknown { first, second }) = failure else {
            panic!("expected individual outcomes: {failure:?}");
        };
        assert_eq!(first.to_string(), "WAL sync not reached");
        assert_eq!(
            second.to_string(),
            "B rejected before entering native commit"
        );
        assert!(
            db.begin_read()
                .err()
                .unwrap()
                .to_string()
                .contains("reopen database")
        );
        assert_eq!(old.column_get(VALUE_A)?.as_deref(), Some(b"old".as_slice()));
        drop(old);
        drop(group);
        drop(db);
        let db = Database::builder().open(&path)?;
        let snapshot = db.begin_read()?;
        let view = ReadView::borrow_snapshot(&snapshot)?;
        let first = view.committed_transaction(101)?;
        assert_eq!(first.unwrap_or(0), view.read_seq);
        assert_eq!(view.committed_transaction(102)?, None);
        assert_eq!(
            snapshot.column_get(VALUE_B)?.as_deref(),
            Some(b"old".as_slice())
        );
        let first_value: &[u8] = if first.is_some() { b"new" } else { b"old" };
        assert_eq!(snapshot.column_get(VALUE_A)?.as_deref(), Some(first_value));
        drop(snapshot);
        drop(db);
        std::fs::remove_dir_all(path)?;
        Ok(())
    }

    #[test]
    fn native_pair_boundary_rejects_in_memory_wal_before_preparing() -> Result<()> {
        let db = database()?;
        let (group, a, b) = staged_native_pair(&db)?;
        let failure = group.commit_pair(
            &db,
            a,
            b,
            |_| -> Result<()> { panic!("unsupported WAL must reject before A prepares") },
            |_| -> Result<()> { panic!("unsupported WAL must reject before B prepares") },
        );
        assert!(matches!(failure, Err(PairCommitError::Rejected(_))));
        let snapshot = db.begin_read()?;
        assert_eq!(
            snapshot.column_get(VALUE_A)?.as_deref(),
            Some(b"old".as_slice())
        );
        Ok(())
    }

    #[test]
    fn native_pair_boundary_fences_both_when_wal_sync_is_not_confirmed() -> Result<()> {
        let path = persistent_pair_path();
        let db = Database::builder().create(&path)?;
        let (group, a, b) = staged_native_pair(&db)?;
        let (entered_tx, entered_rx) = mpsc::channel();
        let (resume_tx, resume_rx) = mpsc::channel();
        resume_tx.send(()).unwrap();
        BEFORE_PAIR_FLUSH.with(|slot| {
            slot.replace(Some(TestCommitBarrier {
                entered: entered_tx,
                resume: resume_rx,
                fail: true,
            }));
        });
        let failure = group.commit_pair(
            &db,
            a,
            b,
            |columns| stage_native_row(columns, 101, 0, VALUE_A),
            |columns| stage_native_row(columns, 102, 1, VALUE_B),
        );
        let Err(PairCommitError::BothUnknown(error)) = failure else {
            panic!("expected both members unknown: {failure:?}");
        };
        entered_rx.try_recv().unwrap();
        assert_eq!(error.to_string(), "injected failure before pair WAL sync");
        assert!(db.begin_read().is_err());
        drop(group);
        drop(db);
        let reopened = Database::builder().open(&path)?;
        let view = ReadView::from_snapshot(reopened.begin_read()?)?;
        let first = view.committed_transaction(101)?;
        let second = view.committed_transaction(102)?;
        assert!(matches!(
            (first, second, view.read_seq),
            (None, None, 0) | (Some(1), None, 1) | (Some(1), Some(2), 2)
        ));
        drop(view);
        drop(reopened);
        std::fs::remove_dir_all(path)?;
        Ok(())
    }

    #[test]
    fn slots_are_identified_single_use_and_two_real_commits_remain_sealed() -> Result<()> {
        let db = database()?;
        let mut group = pair(&db)?;
        let [first, second] = group.members()?;
        assert!(db.try_seal_pair(&AtomicBool::new(false))?.is_none());
        drop(db.begin_read()?);
        let mut a = group.begin_member(&db, &first)?;
        let mut b = group.begin_member(&db, &second)?;
        assert!(!a.try_exclusive()?);
        assert!(!b.try_exclusive()?);
        a.put(b"pair-a", b"first")?;
        b.put(b"pair-b", b"second")?;
        assert!(db.try_begin_write()?.is_none());
        a.commit()?;
        assert!(db.try_begin_write()?.is_none());
        b.commit()?;
        assert_eq!(
            db.0.db.get(b"pair-a").map_err(io::Error::other)?.as_deref(),
            Some(b"first".as_slice())
        );
        assert_eq!(
            db.0.db.get(b"pair-b").map_err(io::Error::other)?.as_deref(),
            Some(b"second".as_slice())
        );
        assert!(db.try_begin_write()?.is_none());
        assert!(group.begin_member(&db, &first).is_err());
        drop(db.try_begin_write()?.expect("abort unsealed pair"));
        let mut next = pair(&db)?;
        let [_, second] = next.members()?;
        let member = next.begin_member(&db, &second)?;
        assert!(next.begin_member(&db, &second).is_err());
        assert!(db.try_begin_write()?.is_none());
        drop(member);
        drop(db.try_begin_write()?.expect("second slot released"));
        Ok(())
    }

    #[test]
    fn opened_transactions_retain_distinct_slot_and_owner() -> Result<()> {
        let db = database()?;
        let mut group = pair(&db)?;
        let [a, b] = group.members()?;
        let a = group.begin_member(&db, &a)?.into_sync_transaction()?;
        let b = group.begin_member(&db, &b)?.into_sync_transaction()?;
        let (a_core, a_slot) = a.lease.4.as_ref().unwrap();
        let (b_core, b_slot) = b.lease.4.as_ref().unwrap();
        assert!(Arc::ptr_eq(a_core, b_core));
        assert_eq!((*a_slot, *b_slot), (0, 1));
        drop(a);
        drop(b);
        drop(group);
        drop(db.try_begin_write()?.expect("pair lease released"));
        Ok(())
    }

    #[test]
    fn native_preflight_rejects_read_locks_even_with_empty_batch() -> Result<()> {
        let db = database()?;
        let mut group = pair(&db)?;
        let [a, b] = group.members()?;
        let a = group.begin_member(&db, &a)?.into_sync_transaction()?;
        let b = group.begin_member(&db, &b)?.into_sync_transaction()?;
        group.check_unlocked_native_members(&db, &a, &b)?;
        assert!(group.check_unlocked_native_members(&db, &b, &a).is_err());
        a.column_lock([1, 9, 1])?;
        assert_eq!(a.tx.get_writebatch().len(), 0);
        assert!(group.check_unlocked_native_members(&db, &a, &b).is_err());
        Ok(())
    }

    #[test]
    fn wrong_database_and_wrong_group_abort_without_aliasing() -> Result<()> {
        let db = database()?;
        let other = database()?;
        let mut a = pair(&db)?;
        let mut b = pair(&other)?;
        let [a0, _] = a.members()?;
        let [b0, _] = b.members()?;
        assert!(a.begin_member(&db, &b0).is_err());
        drop(db.try_begin_write()?.expect("wrong group rolled back"));
        assert!(b.begin_member(&db, &a0).is_err());
        drop(
            other
                .try_begin_write()?
                .expect("wrong database rolled back"),
        );
        let mut new_group = pair(&db)?;
        assert!(new_group.begin_member(&db, &a0).is_err());
        drop(db.try_begin_write()?.expect("stale group rolled back"));
        Ok(())
    }

    #[test]
    fn active_writers_contention_and_stop_decline_without_side_effects() -> Result<()> {
        let db = database()?;
        let stopping = AtomicBool::new(false);
        let shared = db.begin_shared_write()?;
        assert!(db.try_seal_pair(&stopping)?.is_none());
        drop(shared);
        let exclusive = db.begin_write()?;
        assert!(db.try_seal_pair(&stopping)?.is_none());
        drop(exclusive);
        let worker_db = Database(db.0.clone());
        let (ready_tx, ready_rx) = mpsc::sync_channel(0);
        let (release_tx, release_rx) = mpsc::sync_channel(0);
        let worker = std::thread::spawn(move || {
            Database::mark_maintenance_thread();
            let background = worker_db
                .try_begin_write()
                .unwrap()
                .expect("background admission");
            ready_tx.send(()).unwrap();
            release_rx.recv().unwrap();
            drop(background);
        });
        ready_rx.recv_timeout(Duration::from_secs(5)).unwrap();
        assert!(db.try_seal_pair(&stopping)?.is_none());
        release_tx.send(()).unwrap();
        worker.join().unwrap();
        let guard = db.0.writing.lock().unwrap();
        assert!(db.try_seal_pair(&stopping)?.is_none());
        drop(guard);
        stopping.store(true, Ordering::Release);
        assert!(db.try_seal_pair(&stopping)?.is_none());
        drop(db.try_begin_write()?.expect("stop did not change state"));
        Ok(())
    }

    #[test]
    fn ordinary_writer_waits_and_member_does_not_reenter_admission() -> Result<()> {
        let db = database()?;
        let mut group = pair(&db)?;
        let [a, b] = group.members()?;
        let writer_db = Database(db.0.clone());
        let (entered_tx, entered_rx) = mpsc::sync_channel(1);
        let (done_tx, done_rx) = mpsc::channel();
        let thread = std::thread::spawn(move || {
            TEST_WRITER_ADMISSION_ENTERED.with(|s| *s.borrow_mut() = Some(entered_tx));
            let result = writer_db.begin_shared_write();
            done_tx.send(result.is_ok()).unwrap();
        });
        entered_rx.recv_timeout(Duration::from_secs(5)).unwrap();
        assert!(done_rx.try_recv().is_err());
        assert!(db.try_begin_write()?.is_none());
        let first = group.begin_member(&db, &a)?;
        let second = group.begin_member(&db, &b)?;
        drop(first);
        drop(second);
        assert!(done_rx.try_recv().is_err());
        drop(group);
        assert!(done_rx.recv_timeout(Duration::from_secs(5)).unwrap());
        thread.join().unwrap();
        Ok(())
    }

    #[test]
    fn unused_and_failed_native_construction_release_reservations() -> Result<()> {
        let db = database()?;
        drop(pair(&db)?);
        drop(db.try_begin_write()?.expect("unused slots released"));
        let mut group = pair(&db)?;
        let [a, _] = group.members()?;
        FAIL_CONSTRUCTION.with(|flag| flag.set(true));
        assert!(group.begin_member(&db, &a).is_err());
        drop(db.try_begin_write()?.expect("failed construction released"));
        Ok(())
    }

    #[test]
    fn aborted_or_dropped_pair_stays_sealed_until_member_cleanup() -> Result<()> {
        let db = database()?;
        let mut group = pair(&db)?;
        let [a, _] = group.members()?;
        let member = group.begin_member(&db, &a)?;
        assert!(group.begin_member(&db, &a).is_err());
        assert!(db.try_begin_write()?.is_none());
        assert!(member.commit().is_err());
        drop(db.try_begin_write()?.expect("last member released"));
        let mut group = pair(&db)?;
        let [a, _] = group.members()?;
        let member = group.begin_member(&db, &a)?;
        drop(group);
        assert!(db.try_begin_write()?.is_none());
        drop(member);
        drop(db.try_begin_write()?.expect("drop released"));
        Ok(())
    }

    #[test]
    fn pair_seal_covers_private_cleanup_after_native_drop() -> Result<()> {
        let db = database()?;
        // First use of the identity allocator requires an exclusive writer.
        db.begin_write()?.column_reserve_ids(2, 1)?;
        let mut group = pair(&db)?;
        let [a, _] = group.members()?;
        let member = group.begin_member(&db, &a)?.into_sync_transaction()?;
        WriteTransaction::set_sql_spill_rows_for_test(1);
        member.stage_column_row(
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
        assert_eq!(member.sql_private_fragment_count_for_test(), 1);
        member
            .tx
            .put(b"pair-held-key", b"value")
            .map_err(io::Error::other)?;
        let aux = db.0.column_aux.lock().unwrap();
        let (entered_tx, entered_rx) = mpsc::channel();
        let worker = std::thread::spawn(move || {
            TEST_PRIVATE_CLEANUP_ENTERED.with(|slot| *slot.borrow_mut() = Some(entered_tx));
            drop(member);
        });
        drop(group);
        entered_rx.recv_timeout(Duration::from_secs(5)).unwrap();
        assert!(db.try_begin_write()?.is_none());
        let mut options = TransactionOptions::default();
        options.set_lock_timeout(0);
        let probe = db.0.db.transaction_opt(&WriteOptions::default(), &options);
        probe
            .get_for_update(b"pair-held-key", true)
            .map_err(io::Error::other)?;
        drop(probe);
        drop(aux);
        worker.join().unwrap();
        drop(db.try_begin_write()?.expect("cleanup released pair"));
        Ok(())
    }
}
