//! Local transaction holders and waiters, following MatrixOne's lock service
//! (lock.go and lock_table_local.go, Apache-2.0). Rows and conservative
//! exclusive requests share one conflict domain.
use super::{Error, Result, storage};
use crate::types::check_cancel;
use std::{
    collections::{BTreeMap, VecDeque},
    sync::{
        Arc, Condvar, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) enum Lock {
    Row(Vec<u8>),
    Range { start: Vec<u8>, end: Vec<u8> },
    Exclusive,
}

impl Lock {
    fn conflicts(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Row(a), Self::Row(b)) => a == b,
            (Self::Row(key), Self::Range { start, end })
            | (Self::Range { start, end }, Self::Row(key)) => start <= key && key <= end,
            (Self::Range { start: a, end: b }, Self::Range { start: c, end: d }) => {
                a <= d && c <= b
            }
            (Self::Exclusive, _) | (_, Self::Exclusive) => true,
        }
    }
}

#[derive(Default)]
struct State {
    next_id: u64,
    next_waiter: u64,
    holders: BTreeMap<u64, Vec<Lock>>,
    waiters: VecDeque<(u64, u64, Lock)>,
}

#[derive(Default)]
pub(super) struct Owner {
    state: Mutex<State>,
    changed: Condvar,
}

pub(super) struct Transaction {
    owner: Arc<Owner>,
    id: u64,
}

impl Owner {
    pub(super) fn transaction(self: &Arc<Self>) -> Result<Transaction> {
        let mut state = self
            .state
            .lock()
            .map_err(|_| storage("logical lock poisoned"))?;
        state.next_id = state
            .next_id
            .checked_add(1)
            .ok_or_else(|| storage("logical transaction IDs exhausted"))?;
        Ok(Transaction {
            owner: self.clone(),
            id: state.next_id,
        })
    }
}

impl Transaction {
    pub(super) fn acquire(
        &self,
        lock: Lock,
        cancel: &AtomicBool,
        stopped: Option<&AtomicBool>,
        timeout: Duration,
        nowait: bool,
    ) -> Result<()> {
        let started = Instant::now();
        let mut state = self
            .owner
            .state
            .lock()
            .map_err(|_| storage("logical lock poisoned"))?;
        // tryHold: a transaction already holding an equal or broader lock
        // does not queue behind waiters that need its own release.
        if state
            .holders
            .get(&self.id)
            .is_some_and(|held| held.iter().any(|v| *v == Lock::Exclusive || *v == lock))
        {
            check_cancel(cancel)?;
            if stopped.is_some_and(|v| v.load(Ordering::Acquire)) {
                return Err(storage("engine stopped; reopen after storage failure"));
            }
            return Ok(());
        }
        state.next_waiter = state
            .next_waiter
            .checked_add(1)
            .ok_or_else(|| storage("logical waiter IDs exhausted"))?;
        let waiter = state.next_waiter;
        state.waiters.push_back((waiter, self.id, lock.clone()));
        loop {
            let cancelled = check_cancel(cancel).and_then(|()| {
                if stopped.is_some_and(|v| v.load(Ordering::Acquire)) {
                    Err(storage("engine stopped; reopen after storage failure"))
                } else {
                    Ok(())
                }
            });
            if let Err(error) = cancelled {
                state.waiters.retain(|(id, _, _)| *id != waiter);
                self.owner.changed.notify_all();
                return Err(error);
            }
            let blocked_holder = state
                .holders
                .iter()
                .any(|(id, held)| *id != self.id && held.iter().any(|v| v.conflicts(&lock)));
            let blocked_waiter = state
                .waiters
                .iter()
                .take_while(|(id, _, _)| *id != waiter)
                .any(|(_, id, pending)| {
                    *id != self.id
                        && pending.conflicts(&lock)
                        // A waiter already blocked by our locks cannot go first
                        // without waiting for our transaction to finish.
                        && !state.holders.get(&self.id).is_some_and(|held| {
                            held.iter().any(|held| held.conflicts(pending))
                        })
                });
            if !blocked_holder && !blocked_waiter {
                state.waiters.retain(|(id, _, _)| *id != waiter);
                let held = state.holders.entry(self.id).or_default();
                if lock == Lock::Exclusive {
                    held.clear();
                }
                held.push(lock);
                self.owner.changed.notify_all();
                return Ok(());
            }
            if nowait || started.elapsed() >= timeout {
                state.waiters.retain(|(id, _, _)| *id != waiter);
                self.owner.changed.notify_all();
                return Err(Error::new(
                    1205,
                    "HY000",
                    if nowait {
                        "another write transaction is active; retry the transaction"
                    } else {
                        "Lock wait timeout exceeded; try restarting transaction"
                    },
                ));
            }
            let slice = timeout
                .saturating_sub(started.elapsed())
                .min(Duration::from_millis(10));
            state = self
                .owner
                .changed
                .wait_timeout(state, slice)
                .map_err(|_| storage("logical lock poisoned"))?
                .0;
        }
    }
}

impl Drop for Transaction {
    fn drop(&mut self) {
        let mut state = self
            .owner
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        state.holders.remove(&self.id);
        state.waiters.retain(|(_, id, _)| *id != self.id);
        self.owner.changed.notify_all();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;

    fn take(tx: &Transaction, lock: Lock) -> Result<()> {
        tx.acquire(
            lock,
            &AtomicBool::new(false),
            None,
            Duration::from_secs(1),
            false,
        )
    }

    #[test]
    fn ranges_conflict_at_inclusive_boundaries_only_with_overlapping_keys() {
        let owner = Arc::new(Owner::default());
        let a = owner.transaction().unwrap();
        let b = owner.transaction().unwrap();
        take(
            &a,
            Lock::Range {
                start: vec![2],
                end: vec![4],
            },
        )
        .unwrap();
        take(&b, Lock::Row(vec![1])).unwrap();
        take(
            &b,
            Lock::Range {
                start: vec![5],
                end: vec![8],
            },
        )
        .unwrap();
        for lock in [
            Lock::Row(vec![2]),
            Lock::Row(vec![4]),
            Lock::Range {
                start: vec![0],
                end: vec![2],
            },
            Lock::Range {
                start: vec![3],
                end: vec![6],
            },
        ] {
            assert!(
                b.acquire(lock, &AtomicBool::new(false), None, Duration::ZERO, false)
                    .is_err()
            );
        }
        drop(a);
        take(&b, Lock::Row(vec![4])).unwrap();
    }

    #[test]
    fn rows_reenter_upgrade_and_release() {
        let owner = Arc::new(Owner::default());
        let a = owner.transaction().unwrap();
        let b = owner.transaction().unwrap();
        take(&a, Lock::Row(vec![1])).unwrap();
        take(&a, Lock::Row(vec![1])).unwrap();
        take(&b, Lock::Row(vec![2])).unwrap();
        assert!(
            a.acquire(
                Lock::Exclusive,
                &AtomicBool::new(false),
                None,
                Duration::ZERO,
                false
            )
            .is_err()
        );
        drop(b);
        take(&a, Lock::Exclusive).unwrap();
        take(&a, Lock::Row(vec![3])).unwrap();
        let c = owner.transaction().unwrap();
        assert!(
            c.acquire(
                Lock::Row(vec![2]),
                &AtomicBool::new(false),
                None,
                Duration::ZERO,
                false
            )
            .is_err()
        );
        drop(a);
        take(&c, Lock::Row(vec![2])).unwrap();
    }

    #[test]
    fn queued_exclusive_blocks_later_conflicting_row_and_cancel_unblocks() {
        let owner = Arc::new(Owner::default());
        let a = owner.transaction().unwrap();
        take(&a, Lock::Row(vec![1])).unwrap();
        let cancel = Arc::new(AtomicBool::new(false));
        let worker_owner = owner.clone();
        let worker_cancel = cancel.clone();
        let (done_tx, done_rx) = mpsc::channel();
        let worker = std::thread::spawn(move || {
            let b = worker_owner.transaction().unwrap();
            done_tx
                .send(b.acquire(
                    Lock::Exclusive,
                    &worker_cancel,
                    None,
                    Duration::from_secs(2),
                    false,
                ))
                .unwrap();
        });
        let deadline = Instant::now() + Duration::from_secs(1);
        while owner.state.lock().unwrap().waiters.is_empty() {
            assert!(Instant::now() < deadline, "exclusive waiter did not queue");
            std::thread::yield_now();
        }
        let c = owner.transaction().unwrap();
        assert!(
            c.acquire(
                Lock::Row(vec![2]),
                &AtomicBool::new(false),
                None,
                Duration::ZERO,
                false
            )
            .is_err()
        );
        cancel.store(true, Ordering::Release);
        assert!(
            done_rx
                .recv_timeout(Duration::from_secs(1))
                .unwrap()
                .is_err()
        );
        worker.join().unwrap();
        take(&c, Lock::Row(vec![2])).unwrap();
    }

    #[test]
    fn holder_can_upgrade_past_waiter_blocked_by_its_own_row() {
        let owner = Arc::new(Owner::default());
        let a = owner.transaction().unwrap();
        take(&a, Lock::Row(vec![1])).unwrap();
        let worker_owner = owner.clone();
        let (done_tx, done_rx) = mpsc::channel();
        let worker = std::thread::spawn(move || {
            let b = worker_owner.transaction().unwrap();
            done_tx.send(take(&b, Lock::Exclusive)).unwrap();
        });
        let deadline = Instant::now() + Duration::from_secs(1);
        while owner.state.lock().unwrap().waiters.is_empty() {
            assert!(Instant::now() < deadline, "exclusive waiter did not queue");
            std::thread::yield_now();
        }
        take(&a, Lock::Exclusive).unwrap();
        assert!(matches!(done_rx.try_recv(), Err(mpsc::TryRecvError::Empty)));
        drop(a);
        done_rx
            .recv_timeout(Duration::from_secs(1))
            .unwrap()
            .unwrap();
        worker.join().unwrap();
    }

    #[test]
    fn same_row_waits_then_wakes_on_drop() {
        let owner = Arc::new(Owner::default());
        let a = owner.transaction().unwrap();
        take(&a, Lock::Row(vec![1])).unwrap();
        let worker_owner = owner.clone();
        let (done_tx, done_rx) = mpsc::channel();
        let worker = std::thread::spawn(move || {
            let b = worker_owner.transaction().unwrap();
            done_tx.send(take(&b, Lock::Row(vec![1]))).unwrap();
        });
        let deadline = Instant::now() + Duration::from_secs(1);
        while owner.state.lock().unwrap().waiters.is_empty() {
            assert!(Instant::now() < deadline, "row waiter did not queue");
            std::thread::yield_now();
        }
        assert!(matches!(done_rx.try_recv(), Err(mpsc::TryRecvError::Empty)));
        drop(a);
        done_rx
            .recv_timeout(Duration::from_secs(1))
            .unwrap()
            .unwrap();
        worker.join().unwrap();
    }
    #[test]
    fn engine_writes_share_logical_domain_before_native_gate() {
        use super::super::{Engine, TransactionIsolation};
        let path = std::env::temp_dir().join(format!("mors-row-lock-owner-{}", std::process::id()));
        std::fs::create_dir(&path).unwrap();
        let engine =
            Engine::open_with_isolation(&path, TransactionIsolation::ReadCommitted).unwrap();
        let row = engine.logical_locks.transaction().unwrap();
        take(&row, Lock::Row(vec![1])).unwrap();
        let cancelled = AtomicBool::new(false);
        assert!(
            engine
                .write_with_policy(TransactionIsolation::Snapshot, &cancelled, 0)
                .is_err()
        );
        assert!(
            engine
                .write_with_policy(TransactionIsolation::ReadCommitted, &cancelled, 0)
                .is_err()
        );
        let worker_engine = engine.clone();
        let (done_tx, done_rx) = mpsc::channel();
        let worker = std::thread::spawn(move || {
            let (tx, permit) = worker_engine.write().unwrap();
            tx.abort().unwrap();
            drop(permit);
            done_tx.send(()).unwrap();
        });
        let deadline = Instant::now() + Duration::from_secs(1);
        while engine
            .logical_locks
            .state
            .lock()
            .unwrap()
            .waiters
            .is_empty()
        {
            assert!(Instant::now() < deadline, "write did not queue");
            std::thread::yield_now();
        }
        assert!(
            !engine.writing.load(Ordering::Acquire),
            "native gate acquired before logical lock"
        );
        assert!(matches!(done_rx.try_recv(), Err(mpsc::TryRecvError::Empty)));
        drop(row);
        done_rx.recv_timeout(Duration::from_secs(2)).unwrap();
        worker.join().unwrap();
        let row = engine.logical_locks.transaction().unwrap();
        take(&row, Lock::Row(vec![1])).unwrap();
        let mut session = engine.session();
        session
            .execute("SET lock_wait_timeout=1", &[], false)
            .unwrap();
        assert!(
            session
                .execute("CREATE TABLE blocked(id INT PRIMARY KEY)", &[], false)
                .is_err()
        );
        drop(row);
        session
            .execute("CREATE TABLE blocked(id INT PRIMARY KEY)", &[], false)
            .unwrap();
        drop(session);
        drop(engine);
        std::fs::remove_dir_all(path).unwrap();
    }

    #[test]
    fn cache_epoch_stays_uncacheable_until_last_shared_writer_finishes() {
        use super::super::{Engine, TransactionIsolation};
        let path = std::env::temp_dir().join(format!(
            "mors-shared-cache-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let engine =
            Engine::open_with_isolation(&path, TransactionIsolation::ReadCommitted).unwrap();
        let mut a = engine.session();
        let mut b = engine.session();
        let sql = |session: &mut super::super::Session, statement: &str| {
            session.execute(statement, &[], false).unwrap();
        };
        sql(&mut a, "CREATE TABLE t(id INT PRIMARY KEY,v INT)");
        sql(&mut a, "INSERT INTO t VALUES(1,1),(2,2)");
        assert_eq!(engine.cache_epoch.load(Ordering::SeqCst) % 2, 0);
        sql(&mut a, "BEGIN");
        sql(&mut b, "BEGIN");
        sql(&mut a, "UPDATE t SET v=10 WHERE id=1");
        sql(&mut b, "UPDATE t SET v=20 WHERE id=2");
        assert_eq!(engine.cache_epoch.load(Ordering::SeqCst) % 2, 1);
        sql(&mut b, "COMMIT");
        assert_eq!(engine.cache_epoch.load(Ordering::SeqCst) % 2, 1);
        sql(&mut a, "ROLLBACK");
        assert_eq!(engine.cache_epoch.load(Ordering::SeqCst) % 2, 0);
    }
}
