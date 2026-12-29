//! Local transaction holders and waiters, following MatrixOne's lock service
//! (lock.go and lock_table_local.go, Apache-2.0). Rows and conservative
//! exclusive requests share one conflict domain.
use super::{Error, Result, storage};
use crate::rocks::sql_writes::{BudgetKind, Charge, InstanceBudget, LIMIT, TxnBudget};
use crate::types::check_cancel;
use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    sync::{
        Arc, Condvar,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub(super) enum Lock {
    Row(Vec<u8>),
    SharedRow(Vec<u8>),
    Range {
        start: Vec<u8>,
        end: Vec<u8>,
    },
    /// Prevent exclusive operations when there is no row or unique key to lock.
    Intent,
    Exclusive,
}

impl Lock {
    pub(super) fn request_bytes(key_bytes: usize) -> usize {
        key_bytes.saturating_add(std::mem::size_of::<Self>())
    }

    pub(super) fn held_bytes(key_bytes: usize) -> usize {
        key_bytes.saturating_mul(2).saturating_add(256)
    }

    fn key_capacity(&self) -> usize {
        match self {
            Self::Row(key) | Self::SharedRow(key) => key.capacity(),
            Self::Range { start, end } => start.capacity().saturating_add(end.capacity()),
            Self::Intent | Self::Exclusive => 0,
        }
    }

    fn conflicts(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::SharedRow(_), Self::SharedRow(_)) => false,
            (Self::Row(a) | Self::SharedRow(a), Self::Row(b) | Self::SharedRow(b)) => a == b,
            (Self::Row(key) | Self::SharedRow(key), Self::Range { start, end })
            | (Self::Range { start, end }, Self::Row(key) | Self::SharedRow(key)) => {
                start <= key && key <= end
            }
            (Self::Range { start: a, end: b }, Self::Range { start: c, end: d }) => {
                a <= d && c <= b
            }
            (Self::Exclusive, _) | (_, Self::Exclusive) => true,
            (Self::Intent, _) | (_, Self::Intent) => false,
        }
    }

    fn covers(&self, requested: &Self) -> bool {
        self == requested
            || *self == Self::Exclusive
            || matches!(requested, Self::SharedRow(_) if self.conflicts(requested))
    }
}

type KeyRange = (Vec<u8>, Vec<u8>);

#[derive(Default)]
struct State {
    next_id: u64,
    next_waiter: u64,
    holders: BTreeMap<u64, Vec<Lock>>,
    // Secondary indexes avoid O(txns * held_locks) scans on point-lock acquisition.
    row_exclusive: BTreeMap<Vec<u8>, BTreeMap<u64, usize>>,
    row_shared: BTreeMap<Vec<u8>, BTreeMap<u64, usize>>,
    ranges: BTreeMap<u64, Vec<KeyRange>>,
    // Ordered by range start key so point-key conflict checks only scan ranges with start <= key.
    range_starts: BTreeMap<Vec<u8>, Vec<(Vec<u8>, u64)>>,
    exclusives: BTreeSet<u64>,
    waiters: VecDeque<(u64, u64, Lock)>,
}

impl State {
    fn index_lock(&mut self, txn: u64, lock: &Lock) {
        match lock {
            Lock::Row(key) => {
                *self
                    .row_exclusive
                    .entry(key.clone())
                    .or_default()
                    .entry(txn)
                    .or_default() += 1;
            }
            Lock::SharedRow(key) => {
                *self
                    .row_shared
                    .entry(key.clone())
                    .or_default()
                    .entry(txn)
                    .or_default() += 1;
            }
            Lock::Range { start, end } => {
                self.ranges
                    .entry(txn)
                    .or_default()
                    .push((start.clone(), end.clone()));
                self.range_starts
                    .entry(start.clone())
                    .or_default()
                    .push((end.clone(), txn));
            }
            Lock::Exclusive => {
                self.exclusives.insert(txn);
            }
            Lock::Intent => {}
        }
    }

    fn unindex_lock(&mut self, txn: u64, lock: &Lock) {
        fn dec(index: &mut BTreeMap<Vec<u8>, BTreeMap<u64, usize>>, key: &[u8], txn: u64) {
            if let Some(txns) = index.get_mut(key) {
                if let Some(count) = txns.get_mut(&txn) {
                    *count -= 1;
                    if *count == 0 {
                        txns.remove(&txn);
                    }
                }
                if txns.is_empty() {
                    index.remove(key);
                }
            }
        }
        match lock {
            Lock::Row(key) => dec(&mut self.row_exclusive, key, txn),
            Lock::SharedRow(key) => dec(&mut self.row_shared, key, txn),
            Lock::Range { start, end } => {
                if let Some(list) = self.ranges.get_mut(&txn) {
                    if let Some(pos) = list.iter().rposition(|(s, e)| s == start && e == end) {
                        list.swap_remove(pos);
                    }
                    if list.is_empty() {
                        self.ranges.remove(&txn);
                    }
                }
                if let Some(entries) = self.range_starts.get_mut(start) {
                    if let Some(pos) = entries
                        .iter()
                        .rposition(|(e, owner)| e == end && *owner == txn)
                    {
                        entries.swap_remove(pos);
                    }
                    if entries.is_empty() {
                        self.range_starts.remove(start);
                    }
                }
            }
            Lock::Exclusive => {
                if !self
                    .holders
                    .get(&txn)
                    .is_some_and(|held| held.iter().any(|l| matches!(l, Lock::Exclusive)))
                {
                    self.exclusives.remove(&txn);
                }
            }
            Lock::Intent => {}
        }
    }

    fn visit_range_blockers(&self, key: &[u8], transaction: u64, mut visit: impl FnMut(u64)) {
        if self.range_starts.is_empty() {
            return;
        }
        for (_, entries) in self
            .range_starts
            .range::<[u8], _>((std::ops::Bound::Unbounded, std::ops::Bound::Included(key)))
        {
            for (end, owner) in entries {
                if *owner != transaction && key <= end.as_slice() {
                    visit(*owner);
                }
            }
        }
    }

    fn grant(&mut self, txn: u64, lock: Lock) {
        self.index_lock(txn, &lock);
        self.holders.entry(txn).or_default().push(lock);
    }

    fn truncate(&mut self, txn: u64, checkpoint: usize) {
        let removed = if let Some(held) = self.holders.get_mut(&txn) {
            let drained = if checkpoint < held.len() {
                held.split_off(checkpoint)
            } else {
                Vec::new()
            };
            if held.is_empty() {
                self.holders.remove(&txn);
            }
            drained
        } else {
            return;
        };
        for lock in &removed {
            self.unindex_lock(txn, lock);
        }
    }

    fn release_txn(&mut self, txn: u64) {
        if let Some(removed) = self.holders.remove(&txn) {
            for lock in &removed {
                self.unindex_lock(txn, lock);
            }
        }
    }

    fn holds_covering(&self, txn: u64, requested: &Lock) -> bool {
        if self.exclusives.contains(&txn) {
            return true;
        }
        match requested {
            Lock::Row(key) => self
                .row_exclusive
                .get(key)
                .is_some_and(|txns| txns.contains_key(&txn)),
            Lock::SharedRow(key) => {
                self.row_shared
                    .get(key)
                    .is_some_and(|txns| txns.contains_key(&txn))
                    || self
                        .row_exclusive
                        .get(key)
                        .is_some_and(|txns| txns.contains_key(&txn))
                    || self.ranges.get(&txn).is_some_and(|list| {
                        list.iter().any(|(start, end)| {
                            start.as_slice() <= key.as_slice() && key.as_slice() <= end.as_slice()
                        })
                    })
            }
            _ => self
                .holders
                .get(&txn)
                .is_some_and(|held| held.iter().any(|v| v.covers(requested))),
        }
    }

    fn txn_conflicts_with(&self, txn: u64, pending: &Lock) -> bool {
        if self.exclusives.contains(&txn) {
            return true;
        }
        match pending {
            Lock::Row(key) => {
                self.row_exclusive
                    .get(key)
                    .is_some_and(|txns| txns.contains_key(&txn))
                    || self
                        .row_shared
                        .get(key)
                        .is_some_and(|txns| txns.contains_key(&txn))
                    || self.ranges.get(&txn).is_some_and(|list| {
                        list.iter().any(|(start, end)| {
                            start.as_slice() <= key.as_slice() && key.as_slice() <= end.as_slice()
                        })
                    })
            }
            Lock::SharedRow(key) => {
                self.row_exclusive
                    .get(key)
                    .is_some_and(|txns| txns.contains_key(&txn))
                    || self.ranges.get(&txn).is_some_and(|list| {
                        list.iter().any(|(start, end)| {
                            start.as_slice() <= key.as_slice() && key.as_slice() <= end.as_slice()
                        })
                    })
            }
            Lock::Intent => false,
            Lock::Exclusive => self.holders.contains_key(&txn),
            Lock::Range { .. } => self
                .holders
                .get(&txn)
                .is_some_and(|held| held.iter().any(|held| held.conflicts(pending))),
        }
    }

    // This is the same FIFO admission predicate used when granting a lock.
    fn blockers(&self, ticket: u64, transaction: u64, lock: &Lock, mut visit: impl FnMut(u64)) {
        for &id in &self.exclusives {
            if id != transaction {
                visit(id);
            }
        }
        match lock {
            Lock::Row(key) => {
                if let Some(txns) = self.row_exclusive.get(key) {
                    for &id in txns.keys() {
                        if id != transaction {
                            visit(id);
                        }
                    }
                }
                if let Some(txns) = self.row_shared.get(key) {
                    for &id in txns.keys() {
                        if id != transaction {
                            visit(id);
                        }
                    }
                }
                self.visit_range_blockers(key, transaction, &mut visit);
            }
            Lock::SharedRow(key) => {
                if let Some(txns) = self.row_exclusive.get(key) {
                    for &id in txns.keys() {
                        if id != transaction {
                            visit(id);
                        }
                    }
                }
                self.visit_range_blockers(key, transaction, &mut visit);
            }
            Lock::Range { start, end } => {
                for (_, txns) in self.row_exclusive.range(start.clone()..=end.clone()) {
                    for &id in txns.keys() {
                        if id != transaction {
                            visit(id);
                        }
                    }
                }
                for (_, txns) in self.row_shared.range(start.clone()..=end.clone()) {
                    for &id in txns.keys() {
                        if id != transaction {
                            visit(id);
                        }
                    }
                }
                for (&id, list) in &self.ranges {
                    if id != transaction
                        && list.iter().any(|(s, e)| {
                            start.as_slice() <= e.as_slice() && s.as_slice() <= end.as_slice()
                        })
                    {
                        visit(id);
                    }
                }
            }
            Lock::Intent => {}
            Lock::Exclusive => {
                for &id in self.holders.keys() {
                    if id != transaction {
                        visit(id);
                    }
                }
            }
        }
        for (_, id, pending) in self.waiters.iter().take_while(|(id, _, _)| *id != ticket) {
            if *id != transaction
                && pending.conflicts(lock)
                && !self.txn_conflicts_with(transaction, pending)
            {
                visit(*id);
            }
        }
    }

    fn closes_cycle(&self, origin: u64) -> Result<bool> {
        // Bound temporary graph state independently of the lock table; this is
        // not yet a transaction-wide or instance-wide lock accounting budget.
        const MAX_GRAPH_TRANSACTIONS: usize = 65_536;
        if self.waiters.len() > MAX_GRAPH_TRANSACTIONS {
            return Err(Error::resource("logical lock wait graph exceeds budget"));
        }
        let waiting: BTreeMap<_, _> = self
            .waiters
            .iter()
            .map(|(ticket, id, lock)| (*id, (*ticket, lock)))
            .collect();
        let mut seen = BTreeSet::new();
        let mut stack = vec![origin];
        seen.insert(origin);
        while let Some(id) = stack.pop() {
            let Some((ticket, lock)) = waiting.get(&id) else {
                continue;
            };
            let mut cycle = false;
            self.blockers(*ticket, id, lock, |blocked_by| {
                if blocked_by == origin {
                    cycle = true;
                } else if waiting.contains_key(&blocked_by) && seen.insert(blocked_by) {
                    stack.push(blocked_by);
                }
            });
            if cycle {
                return Ok(true);
            }
        }
        Ok(false)
    }
}

pub(super) struct Owner {
    state: crate::lock_order::OrderedMutex<State>,
    changed: Condvar,
    instance: Arc<InstanceBudget>,
    lock_limit: usize,
}

pub(super) struct Transaction {
    owner: Arc<Owner>,
    id: u64,
    pub(super) budget: Arc<TxnBudget>,
    charges: crate::lock_order::OrderedMutex<Vec<Charge>>,
}

impl Default for Owner {
    fn default() -> Self {
        Self::new(Arc::default())
    }
}

impl Owner {
    pub(super) fn new(instance: Arc<InstanceBudget>) -> Self {
        Self {
            state: crate::lock_order::OrderedMutex::new(
                crate::lock_order::LockLevel::RowLocks,
                State::default(),
            ),
            changed: Condvar::new(),
            instance,
            lock_limit: 128 * 1024,
        }
    }
    pub(super) fn wake_with_flag(&self, flag: &AtomicBool) {
        let _state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        flag.store(true, Ordering::Release);
        self.changed.notify_all();
    }

    pub(super) fn transaction(self: &Arc<Self>) -> Result<Transaction> {
        self.transaction_with_budget(TxnBudget::new(self.instance.clone(), LIMIT))
    }

    pub(super) fn transaction_with_budget(
        self: &Arc<Self>,
        budget: Arc<TxnBudget>,
    ) -> Result<Transaction> {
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
            budget,
            charges: crate::lock_order::OrderedMutex::new(
                crate::lock_order::LockLevel::RowLockCharges,
                Vec::new(),
            ),
        })
    }
}

impl Transaction {
    pub(super) fn checkpoint(&self) -> Result<usize> {
        let state = self
            .owner
            .state
            .lock()
            .map_err(|_| storage("logical lock poisoned"))?;
        Ok(state.holders.get(&self.id).map_or(0, Vec::len))
    }

    pub(super) fn rollback_to(&self, checkpoint: usize) {
        let mut state = self
            .owner
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        state.truncate(self.id, checkpoint);
        self.charges
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .truncate(checkpoint);
        self.owner.changed.notify_all();
    }

    pub(super) fn acquire_many(
        &self,
        requests: &[Lock],
        cancel: &AtomicBool,
        stopped: Option<&AtomicBool>,
        timeout: Duration,
        nowait: bool,
    ) -> Result<()> {
        let bytes = requests.iter().fold(0usize, |total, lock| {
            total.saturating_add(Lock::request_bytes(lock.key_capacity()))
        });
        let _charge = self
            .budget
            .reserve(BudgetKind::Locks, bytes)
            .map_err(storage)?;
        self.acquire_owned(requests.to_vec(), cancel, stopped, timeout, nowait)
    }

    // The caller accounts for the owned request buffer until this call returns.
    pub(super) fn acquire_owned(
        &self,
        mut requests: Vec<Lock>,
        cancel: &AtomicBool,
        stopped: Option<&AtomicBool>,
        timeout: Duration,
        nowait: bool,
    ) -> Result<()> {
        let checkpoint = self.checkpoint()?;
        let deadline = Instant::now()
            .checked_add(timeout)
            .ok_or_else(|| storage("lock deadline overflow"))?;
        requests.sort_unstable();
        requests.dedup();
        // A fresh owner cannot already hold a request from this sorted batch.
        // Exclusive sorts last, and each SQL owner acquires from one session.
        let check_held = checkpoint != 0;
        for lock in requests {
            if let Err(error) = self.acquire_one(
                lock,
                cancel,
                stopped,
                deadline.saturating_duration_since(Instant::now()),
                nowait,
                check_held,
            ) {
                self.rollback_to(checkpoint);
                return Err(error);
            }
        }
        Ok(())
    }

    pub(super) fn acquire(
        &self,
        lock: Lock,
        cancel: &AtomicBool,
        stopped: Option<&AtomicBool>,
        timeout: Duration,
        nowait: bool,
    ) -> Result<()> {
        self.acquire_one(lock, cancel, stopped, timeout, nowait, true)
    }

    fn acquire_one(
        &self,
        lock: Lock,
        cancel: &AtomicBool,
        stopped: Option<&AtomicBool>,
        timeout: Duration,
        nowait: bool,
        check_held: bool,
    ) -> Result<()> {
        let started = Instant::now();
        let mut state = self
            .owner
            .state
            .lock()
            .map_err(|_| storage("logical lock poisoned"))?;
        // tryHold: a transaction already holding an equal or broader lock
        // does not queue behind waiters that need its own release.
        if check_held && state.holds_covering(self.id, &lock) {
            check_cancel(cancel)?;
            if let Some(stopped) = stopped {
                check_cancel(stopped)?;
            }
            return Ok(());
        }
        if state.holders.get(&self.id).map_or(0, Vec::len) >= self.owner.lock_limit {
            return Err(Error::resource("logical lock count limit exceeded"));
        }
        let bytes = Lock::held_bytes(lock.key_capacity());
        let charge = self
            .budget
            .reserve(BudgetKind::Locks, bytes)
            .map_err(storage)?;
        state.next_waiter = state
            .next_waiter
            .checked_add(1)
            .ok_or_else(|| storage("logical waiter IDs exhausted"))?;
        let waiter = state.next_waiter;
        state.waiters.push_back((waiter, self.id, lock.clone()));
        loop {
            let cancelled =
                check_cancel(cancel).and_then(|()| stopped.map_or(Ok(()), check_cancel));
            if let Err(error) = cancelled {
                state.waiters.retain(|(id, _, _)| *id != waiter);
                self.owner.changed.notify_all();
                return Err(error);
            }
            let mut blocked = false;
            state.blockers(waiter, self.id, &lock, |_| blocked = true);
            if !blocked {
                state.waiters.retain(|(id, _, _)| *id != waiter);
                state.grant(self.id, lock);
                self.charges
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .push(charge);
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
            let graph_bytes = state
                .waiters
                .len()
                .checked_mul(192)
                .ok_or_else(|| Error::resource("logical lock graph size overflow"));
            let graph_charge = graph_bytes.and_then(|bytes| {
                self.budget
                    .reserve(BudgetKind::Locks, bytes)
                    .map_err(storage)
            });
            let outcome = match graph_charge {
                Ok(_charge) => state.closes_cycle(self.id),
                Err(error) => Err(error),
            };
            match outcome {
                Ok(false) => {}
                outcome => {
                    state.waiters.retain(|(id, _, _)| *id != waiter);
                    self.owner.changed.notify_all();
                    return match outcome {
                        Ok(true) => Err(Error::new(20701, "HY000", "deadlock detected")),
                        Err(error) => Err(error),
                        Ok(false) => unreachable!(),
                    };
                }
            }
            let slice = timeout
                .saturating_sub(started.elapsed())
                .min(Duration::from_millis(10));
            state =
                crate::lock_order::OrderedMutex::wait_timeout(&self.owner.changed, state, slice)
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
        state.release_txn(self.id);
        state.waiters.retain(|(_, id, _)| *id != self.id);
        self.owner.changed.notify_all();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;

    #[test]
    fn shared_read_uses_secondary_index_and_tracks_physical_keys() {
        use super::super::{Cell, Engine, TransactionIsolation};
        let path = std::env::temp_dir().join(format!("mors-shared-index-{}", std::process::id()));
        let engine =
            Engine::open_service(&path, TransactionIsolation::ReadCommitted, false).unwrap();
        let mut reader = engine.session();
        let mut writer = engine.session();
        for sql in [
            "CREATE TABLE t(id VARCHAR(16) PRIMARY KEY,v INT,KEY by_v(v))",
            "INSERT INTO t VALUES('b',42),('a',42),('z',99)",
            "BEGIN",
        ] {
            reader.execute(sql, &[], false).unwrap();
        }
        writer
            .execute("SET lock_wait_timeout=1", &[], false)
            .unwrap();
        let sql = "SELECT id FROM t WHERE v=? ORDER BY id DESC FOR SHARE";
        reader.execute(sql, &[], true).unwrap();
        assert!(owner_holds(&engine).is_empty(), "PREPARE acquired a lock");
        crate::exec_guard::reset_stats();
        let result = reader.execute(sql, &[Cell::Int(42)], false).unwrap();
        assert_eq!(
            result.rows,
            ["b", "a"].map(|id| vec![Cell::Text(id.into())])
        );
        let stats = crate::exec_guard::snapshot_stats();
        assert_eq!(stats.physical_selects, 2);
        assert_eq!(stats.secondary_index_lookups, 2);
        let locks = owner_holds(&engine);
        assert_eq!(locks.len(), 3, "{locks:?}");
        assert_eq!(
            locks
                .iter()
                .filter(|l| matches!(l, Lock::SharedRow(_)))
                .count(),
            2
        );
        let error = writer
            .execute("DELETE FROM t WHERE id='b'", &[], false)
            .unwrap_err();
        assert_eq!((error.code, error.state), (1205, "HY000"));
        writer
            .execute("DELETE FROM t WHERE id='z'", &[], false)
            .unwrap();
        drop(reader);
        writer
            .execute("DELETE FROM t WHERE id='b'", &[], false)
            .unwrap();
        drop(writer);
        drop(engine);
        std::fs::remove_dir_all(path).unwrap();

        fn owner_holds(engine: &Engine) -> Vec<Lock> {
            engine
                .logical_locks
                .state
                .lock()
                .unwrap()
                .holders
                .values()
                .flatten()
                .cloned()
                .collect()
        }
    }

    #[test]
    fn shared_upgrade_honors_queue_range_and_cancel() {
        let owner = Arc::new(Owner::default());
        let first = owner.transaction().unwrap();
        let second = owner.transaction().unwrap();
        let third = owner.transaction().unwrap();
        let shared = Lock::SharedRow(vec![2]);
        let exclusive = Lock::Row(vec![2]);
        take(&first, shared.clone()).unwrap();
        take(&second, shared.clone()).unwrap();

        let cancelled = AtomicBool::new(false);
        let (send, recv) = mpsc::channel();
        std::thread::scope(|scope| {
            scope.spawn(|| {
                send.send(first.acquire(
                    exclusive.clone(),
                    &cancelled,
                    None,
                    Duration::from_secs(5),
                    false,
                ))
                .unwrap();
            });
            let deadline = Instant::now() + Duration::from_secs(2);
            while owner.state.lock().unwrap().waiters.is_empty() {
                assert!(Instant::now() < deadline, "upgrade did not queue");
                std::thread::yield_now();
            }
            // This reader would be compatible with the holders alone.
            let error = third
                .acquire(shared.clone(), &cancelled, None, Duration::ZERO, false)
                .unwrap_err();
            assert_eq!(error.code, 1205);
            take(&third, Lock::Row(vec![3])).unwrap();
            let error = second
                .acquire(
                    exclusive.clone(),
                    &cancelled,
                    None,
                    Duration::from_secs(1),
                    false,
                )
                .unwrap_err();
            assert_eq!(error.code, 20701);
            owner.wake_with_flag(&cancelled);
            assert_eq!(
                recv.recv_timeout(Duration::from_secs(2))
                    .unwrap()
                    .unwrap_err()
                    .code,
                1317
            );
        });

        let range = Lock::Range {
            start: vec![1],
            end: vec![2],
        };
        let active = AtomicBool::new(false);
        drop(second);
        // Cancellation preserved the first shared hold.
        assert_eq!(
            third
                .acquire(range.clone(), &active, None, Duration::ZERO, false)
                .unwrap_err()
                .code,
            1205
        );
        let checkpoint = first.checkpoint().unwrap();
        take(&first, exclusive).unwrap();
        take(&first, shared.clone()).unwrap();
        assert_eq!(first.checkpoint().unwrap(), checkpoint + 1);
        assert_eq!(
            third
                .acquire(shared.clone(), &active, None, Duration::ZERO, false)
                .unwrap_err()
                .code,
            1205
        );
        first.rollback_to(checkpoint);
        take(&third, shared).unwrap();
        drop(first);
        drop(third);
        assert_eq!(owner.instance.used(BudgetKind::Locks), 0);
    }

    #[test]
    fn shared_lock_budget_failure_preserves_earlier_modes() {
        let owner = Arc::new(Owner::default());
        let budget = TxnBudget::new(owner.instance.clone(), 960);
        let locked = owner.transaction_with_budget(budget.clone()).unwrap();
        let other = owner.transaction().unwrap();
        take(&locked, Lock::Row(vec![1])).unwrap();
        take(&locked, Lock::SharedRow(vec![2])).unwrap();
        let before = budget.used_kind(BudgetKind::Locks);
        let error = locked
            .acquire_many(
                &[Lock::SharedRow(vec![3]), Lock::SharedRow(vec![4])],
                &AtomicBool::new(false),
                None,
                Duration::ZERO,
                false,
            )
            .unwrap_err();
        assert_eq!((error.code, error.state), (1037, "HY001"));
        assert_eq!(budget.used_kind(BudgetKind::Locks), before);
        assert_eq!(locked.checkpoint().unwrap(), 2);
        let active = AtomicBool::new(false);
        for req in [Lock::SharedRow(vec![1]), Lock::Row(vec![2])] {
            assert_eq!(
                other
                    .acquire(req, &active, None, Duration::ZERO, false)
                    .unwrap_err()
                    .code,
                1205
            );
        }
        take(&other, Lock::Row(vec![3])).unwrap();
        take(&other, Lock::Row(vec![4])).unwrap();
        drop(locked);
        assert_eq!(budget.used_kind(BudgetKind::Locks), 0);
    }

    #[test]
    fn lock_count_and_bytes_are_released_on_rollback_and_drop() {
        let owner = Owner {
            lock_limit: 2,
            ..Owner::default()
        };
        let owner = Arc::new(owner);
        let tx = owner.transaction().unwrap();
        take(&tx, Lock::Row(vec![1])).unwrap();
        let checkpoint = tx.checkpoint().unwrap();
        take(&tx, Lock::Row(vec![2])).unwrap();
        let error = take(&tx, Lock::Row(vec![3])).unwrap_err();
        assert_eq!(
            (error.code, error.state, error.fatal),
            (1037, "HY001", false)
        );
        tx.rollback_to(checkpoint);
        assert_eq!(tx.charges.lock().unwrap().len(), 1);
        take(&tx, Lock::Row(vec![3])).unwrap();
        tx.rollback_to(0);
        assert!(tx.charges.lock().unwrap().is_empty());
        assert_eq!(tx.budget.used_kind(BudgetKind::Locks), 0);
        assert_eq!(owner.instance.used(BudgetKind::Locks), 0);
        assert!(owner.state.lock().unwrap().holders.is_empty());
    }

    #[test]
    fn instance_lock_budget_limits_multiple_transactions_and_is_refunded() {
        let instance = Arc::new(InstanceBudget::with_limit(600));
        let owner = Arc::new(Owner::new(instance.clone()));
        let first = owner.transaction().unwrap();
        let second = owner.transaction().unwrap();
        take(&first, Lock::Row(vec![1; 40])).unwrap();
        let error = take(&second, Lock::Row(vec![2; 40])).unwrap_err();
        assert_eq!(
            (error.code, error.state, error.fatal),
            (1037, "HY001", false)
        );
        assert_eq!(second.budget.used_kind(BudgetKind::Locks), 0);
        drop(first);
        take(&second, Lock::Row(vec![2; 40])).unwrap();
        drop(second);
        assert_eq!(instance.used(BudgetKind::Locks), 0);
    }

    #[test]
    fn session_disconnect_refunds_workspace_and_locks_after_statement_failure() {
        use super::super::{Engine, Transaction as SqlTransaction, TransactionIsolation};
        let path =
            std::env::temp_dir().join(format!("mors-budget-disconnect-{}", std::process::id()));
        let engine =
            Engine::open_with_isolation(&path, TransactionIsolation::ReadCommitted).unwrap();
        let mut session = engine.session();
        session
            .execute("CREATE TABLE t(id INT PRIMARY KEY)", &[], false)
            .unwrap();
        session.execute("BEGIN", &[], false).unwrap();
        session
            .execute("INSERT INTO t VALUES(1)", &[], false)
            .unwrap();
        let SqlTransaction::Staged(staged) = session.transaction.as_ref().unwrap() else {
            panic!("expected staged transaction")
        };
        let budget = staged.writes.budget();
        assert!(budget.used_kind(BudgetKind::Workspace) > 0);
        assert!(budget.used_kind(BudgetKind::Locks) > 0);
        assert!(
            session
                .execute("INSERT INTO t VALUES(1)", &[], false)
                .is_err()
        );
        drop(session);
        assert_eq!(budget.used_kind(BudgetKind::Workspace), 0);
        assert_eq!(budget.used_kind(BudgetKind::Locks), 0);
        assert_eq!(engine.instance_budget.used(BudgetKind::Workspace), 0);
        assert_eq!(engine.instance_budget.used(BudgetKind::Locks), 0);
        drop(engine);
        std::fs::remove_dir_all(path).unwrap();
    }

    #[test]
    fn sessions_share_workspace_limit_and_refund_on_rollback_and_disconnect() {
        use super::super::{Engine, Transaction as SqlTransaction, TransactionIsolation};
        let path = std::env::temp_dir().join(format!(
            "mors-budget-multiple-sessions-{}",
            std::process::id()
        ));
        let mut engine =
            Engine::open_with_isolation(&path, TransactionIsolation::ReadCommitted).unwrap();
        {
            let mut setup = engine.session();
            setup
                .execute(
                    "CREATE TABLE t(id INT PRIMARY KEY, v VARCHAR(4000))",
                    &[],
                    false,
                )
                .unwrap();
        }
        let instance = Arc::new(InstanceBudget::with_limit(6000));
        let inner = Arc::get_mut(&mut engine).unwrap();
        inner.instance_budget = instance.clone();
        inner.logical_locks = Arc::new(Owner::new(instance.clone()));
        let mut first = engine.session();
        let mut second = engine.session();
        first.execute("BEGIN", &[], false).unwrap();
        second.execute("BEGIN", &[], false).unwrap();
        let value = "x".repeat(2200);
        first
            .execute(&format!("INSERT INTO t VALUES(1, '{value}')"), &[], false)
            .unwrap();
        let SqlTransaction::Staged(staged) = first.transaction.as_ref().unwrap() else {
            panic!("expected staged transaction")
        };
        let first_budget = staged.writes.budget();
        let first_used = first_budget.used_kind(BudgetKind::Workspace);
        assert!(first_used > 0 && first_used < 6000);
        let error = second
            .execute(&format!("INSERT INTO t VALUES(2, '{value}')"), &[], false)
            .unwrap_err();
        assert_eq!(
            (error.code, error.state, error.fatal),
            (1037, "HY001", false)
        );
        assert_eq!(instance.used(BudgetKind::Workspace), first_used);
        first.execute("ROLLBACK", &[], false).unwrap();
        assert_eq!(first_budget.used_kind(BudgetKind::Workspace), 0);
        assert_eq!(first_budget.used_kind(BudgetKind::Locks), 0);
        second
            .execute(&format!("INSERT INTO t VALUES(2, '{value}')"), &[], false)
            .unwrap();
        let SqlTransaction::Staged(staged) = second.transaction.as_ref().unwrap() else {
            panic!("expected staged transaction")
        };
        let second_budget = staged.writes.budget();
        drop(second);
        assert_eq!(second_budget.used_kind(BudgetKind::Workspace), 0);
        assert_eq!(second_budget.used_kind(BudgetKind::Locks), 0);
        assert_eq!(instance.used(BudgetKind::Workspace), 0);
        assert_eq!(instance.used(BudgetKind::Locks), 0);
        let mut third = engine.session();
        third
            .execute("INSERT INTO t VALUES(3, 'ok')", &[], false)
            .unwrap();
        drop(third);
        drop(first);
        drop(engine);
        std::fs::remove_dir_all(path).unwrap();
    }

    #[test]
    fn sessions_share_lock_limit_and_failed_statement_refunds() {
        use super::super::{Engine, Transaction as SqlTransaction, TransactionIsolation};
        let path =
            std::env::temp_dir().join(format!("mors-session-lock-limit-{}", std::process::id()));
        let mut engine =
            Engine::open_with_isolation(&path, TransactionIsolation::ReadCommitted).unwrap();
        {
            let mut setup = engine.session();
            setup
                .execute("CREATE TABLE t(id INT PRIMARY KEY)", &[], false)
                .unwrap();
            setup
                .execute("INSERT INTO t VALUES(1),(2)", &[], false)
                .unwrap();
        }
        let instance = Arc::new(InstanceBudget::with_limit(500));
        let inner = Arc::get_mut(&mut engine).unwrap();
        inner.instance_budget = instance.clone();
        inner.logical_locks = Arc::new(Owner::new(instance.clone()));
        let mut a = engine.session();
        let mut b = engine.session();
        a.execute("BEGIN", &[], false).unwrap();
        b.execute("BEGIN", &[], false).unwrap();
        a.execute("SELECT id FROM t WHERE id=1 FOR UPDATE", &[], false)
            .unwrap();
        let SqlTransaction::Staged(staged) = a.transaction.as_ref().unwrap() else {
            panic!("expected staged transaction")
        };
        let budget_a = staged.writes.budget();
        let held = budget_a.used_kind(BudgetKind::Locks);
        assert!(held > 0 && held < 500);
        let error = b
            .execute("SELECT id FROM t WHERE id=2 FOR UPDATE", &[], false)
            .unwrap_err();
        assert_eq!(
            (error.code, error.state, error.fatal),
            (1037, "HY001", false)
        );
        assert_eq!(instance.used(BudgetKind::Locks), held);
        a.execute("ROLLBACK", &[], false).unwrap();
        assert_eq!(budget_a.used_kind(BudgetKind::Locks), 0);
        b.execute("SELECT id FROM t WHERE id=2 FOR UPDATE", &[], false)
            .unwrap();
        let SqlTransaction::Staged(staged) = b.transaction.as_ref().unwrap() else {
            panic!("expected staged transaction")
        };
        let budget_b = staged.writes.budget();
        drop(b);
        assert_eq!(budget_b.used_kind(BudgetKind::Locks), 0);
        assert_eq!(instance.used(BudgetKind::Locks), 0);
        assert_eq!(instance.used(BudgetKind::Workspace), 0);
        drop(a);
        drop(engine);
        std::fs::remove_dir_all(path).unwrap();
    }

    #[test]
    fn replay_buffer_limit_preserves_transaction_and_locks() {
        use super::super::{Engine, Transaction as SqlTransaction, TransactionIsolation};
        let path = std::env::temp_dir().join(format!("mors-replay-budget-{}", std::process::id()));
        let mut engine =
            Engine::open_with_isolation(&path, TransactionIsolation::ReadCommitted).unwrap();
        {
            let mut setup = engine.session();
            setup
                .execute(
                    "CREATE TABLE t(id INT PRIMARY KEY, v VARCHAR(4000))",
                    &[],
                    false,
                )
                .unwrap();
            setup
                .execute("INSERT INTO t VALUES(1, 'old'), (2, 'old')", &[], false)
                .unwrap();
        }
        const LIMIT_BYTES: usize = 20_000;
        let instance = Arc::new(InstanceBudget::with_limit(LIMIT_BYTES));
        let inner = Arc::get_mut(&mut engine).unwrap();
        inner.instance_budget = instance.clone();
        inner.logical_locks = Arc::new(Owner::new(instance.clone()));
        let mut session = engine.session();
        session.execute("BEGIN", &[], false).unwrap();
        for id in [1, 2] {
            let reply = session
                .execute(
                    &format!("UPDATE t SET v=REPEAT('x', 2000) WHERE id={id}"),
                    &[],
                    false,
                )
                .unwrap();
            assert_eq!(reply.affected, 1);
        }
        let before = instance.used(BudgetKind::Workspace);
        // Column updates live in the staged column write set. Match replay_into,
        // which charges sort_key twice, the row three times, and a fixed header.
        let (budget, replay_bytes) = {
            let SqlTransaction::Staged(staged) = session.transaction.as_ref().unwrap() else {
                panic!("expected staged transaction")
            };
            let budget = staged.writes.budget();
            let state = staged.writes.read_state();
            let kv_replay_bytes: usize = state
                .kv()
                .map(|(key, value)| key.len() + value.map_or(0, |value| value.bytes().len()))
                .sum();
            let col_replay_bytes: usize = state
                .columns()
                .map(|(key, delta)| {
                    let row_bytes = match &delta.current {
                        Some(
                            crate::rocks::sql_writes::ColumnValue::KeepIdentity(value)
                            | crate::rocks::sql_writes::ColumnValue::Insert(value),
                        ) => value.bytes().len(),
                        None => 0,
                    };
                    key.sort_key
                        .len()
                        .saturating_mul(2)
                        .saturating_add(row_bytes.saturating_mul(3))
                        .saturating_add(256)
                })
                .sum();
            (budget, kv_replay_bytes + col_replay_bytes)
        };
        assert!(replay_bytes > 0);
        let other = TxnBudget::new(instance.clone(), LIMIT_BYTES);
        let blocker = other
            .reserve(
                BudgetKind::Workspace,
                LIMIT_BYTES - before - replay_bytes + 1,
            )
            .unwrap();
        let held_locks = budget.used_kind(BudgetKind::Locks);
        let error = session.execute("COMMIT", &[], false).unwrap_err();
        assert_eq!(
            (error.code, error.state, error.fatal),
            (1037, "HY001", false)
        );
        assert!(matches!(
            session.transaction,
            Some(SqlTransaction::Staged(_))
        ));
        assert_eq!(budget.used_kind(BudgetKind::Locks), held_locks);
        drop(blocker);
        assert_eq!(instance.used(BudgetKind::Workspace), before);
        let mut reader = engine.session();
        assert_eq!(
            reader
                .execute("SELECT id FROM t WHERE v='old' ORDER BY id", &[], false)
                .unwrap()
                .rows,
            [1, 2].map(|id| vec![super::super::Cell::Int(id)])
        );
        let blocker = other
            .reserve(BudgetKind::Workspace, LIMIT_BYTES - before - replay_bytes)
            .unwrap();
        session
            .execute("COMMIT", &[], false)
            .expect("the native replay fits without a second copy of the staged write set");
        assert_eq!(
            reader
                .execute(
                    "SELECT id FROM t WHERE LENGTH(v)=2000 ORDER BY id",
                    &[],
                    false
                )
                .unwrap()
                .rows,
            [1, 2].map(|id| vec![super::super::Cell::Int(id)])
        );
        drop(reader);
        drop(blocker);
        assert_eq!(instance.used(BudgetKind::Workspace), 0);
        assert_eq!(instance.used(BudgetKind::Locks), 0);
        drop(session);
        drop(engine);
        std::fs::remove_dir_all(path).unwrap();
    }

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
    fn stopped_wakes_waiter_as_query_interrupted() {
        let owner = Arc::new(Owner::default());
        let holder = owner.transaction().unwrap();
        take(&holder, Lock::Row(vec![1])).unwrap();
        let waiter = owner.transaction().unwrap();
        let stopped = Arc::new(AtomicBool::new(false));
        let worker_stopped = Arc::clone(&stopped);
        let worker = std::thread::spawn(move || {
            waiter.acquire(
                Lock::Row(vec![1]),
                &AtomicBool::new(false),
                Some(&worker_stopped),
                Duration::from_secs(30),
                false,
            )
        });
        let deadline = Instant::now() + Duration::from_secs(1);
        while owner.state.lock().unwrap().waiters.is_empty() {
            assert!(Instant::now() < deadline, "waiter did not queue");
            std::thread::yield_now();
        }
        owner.wake_with_flag(&stopped);
        let error = worker.join().unwrap().unwrap_err();
        assert_eq!(
            (error.code, error.state, error.message.as_str()),
            (1317, "70100", "query interrupted")
        );
    }

    #[test]
    fn acquire_many_rolls_back_only_new_locks_on_conflict() {
        let owner = Arc::new(Owner::default());
        let a = owner.transaction().unwrap();
        let b = owner.transaction().unwrap();
        let c = owner.transaction().unwrap();
        take(&a, Lock::Row(vec![2])).unwrap();
        take(&b, Lock::Row(vec![0])).unwrap();
        let error = b
            .acquire_many(
                &[
                    Lock::Row(vec![3]),
                    Lock::Row(vec![2]),
                    Lock::Row(vec![1]),
                    Lock::Row(vec![1]),
                ],
                &AtomicBool::new(false),
                None,
                Duration::ZERO,
                true,
            )
            .unwrap_err();
        assert_eq!(error.code, 1205);
        take(&c, Lock::Row(vec![1])).unwrap();
        assert_eq!(
            c.acquire(
                Lock::Row(vec![0]),
                &AtomicBool::new(false),
                None,
                Duration::ZERO,
                true
            )
            .unwrap_err()
            .code,
            1205
        );
        drop(b);
        take(&c, Lock::Row(vec![0])).unwrap();
    }

    #[test]
    fn deadlock_victim_is_waiter_and_releases_after_rollback() {
        let owner = Arc::new(Owner::default());
        let first = owner.transaction().unwrap();
        let second = owner.transaction().unwrap();
        take(&first, Lock::Row(vec![1])).unwrap();
        take(&second, Lock::Row(vec![2])).unwrap();
        let (sender, receiver) = mpsc::channel();
        let worker = std::thread::spawn(move || {
            let result = take(&second, Lock::Row(vec![1]));
            sender.send(result).unwrap();
        });
        let deadline = Instant::now() + Duration::from_secs(1);
        while owner.state.lock().unwrap().waiters.is_empty() {
            assert!(Instant::now() < deadline, "waiter did not queue");
            std::thread::yield_now();
        }
        let error = take(&first, Lock::Row(vec![2])).unwrap_err();
        assert_eq!(
            (error.code, error.state, error.message.as_str()),
            (20701, "HY000", "deadlock detected")
        );
        assert!(matches!(
            receiver.try_recv(),
            Err(mpsc::TryRecvError::Empty)
        ));
        drop(first);
        receiver
            .recv_timeout(Duration::from_secs(1))
            .unwrap()
            .unwrap();
        worker.join().unwrap();
        assert_eq!(owner.instance.used(BudgetKind::Locks), 0);
    }

    #[test]
    fn graph_detects_two_and_three_transaction_cycles_and_ignores_unrelated_waiters() {
        let mut state = State::default();
        for id in 1..=3 {
            state.grant(id, Lock::Row(vec![id as u8]));
        }
        state.waiters.push_back((1, 1, Lock::Row(vec![2])));
        state.waiters.push_back((2, 2, Lock::Row(vec![1])));
        assert!(state.closes_cycle(1).unwrap());
        assert!(state.closes_cycle(2).unwrap());
        assert!(!state.closes_cycle(3).unwrap());
        state.waiters[1] = (2, 2, Lock::Row(vec![3]));
        state.waiters.push_back((3, 3, Lock::Row(vec![1])));
        assert!(state.closes_cycle(1).unwrap());
        assert!(state.closes_cycle(2).unwrap());
        assert!(state.closes_cycle(3).unwrap());
    }

    #[test]
    fn graph_includes_fifo_blocker_using_actual_admission_rule() {
        let mut state = State::default();
        state.grant(1, Lock::Row(vec![1]));
        state.grant(3, Lock::Row(vec![2]));
        state.waiters.push_back((
            1,
            2,
            Lock::Range {
                start: vec![2],
                end: vec![4],
            },
        ));
        state.waiters.push_back((2, 1, Lock::Row(vec![4])));
        state.waiters.push_back((3, 3, Lock::Row(vec![1])));
        assert!(state.closes_cycle(1).unwrap());
        assert!(state.closes_cycle(2).unwrap());
        assert!(state.closes_cycle(3).unwrap());
        state.waiters.pop_front();
        assert!(!state.closes_cycle(1).unwrap());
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
        owner.wake_with_flag(&cancel);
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
    fn sql_three_session_lock_cycle_aborts_closing_waiter() {
        use super::super::{Engine, TransactionIsolation};
        let path =
            std::env::temp_dir().join(format!("mors-lock-cycle-three-{}", std::process::id()));
        let engine =
            Engine::open_with_isolation(&path, TransactionIsolation::ReadCommitted).unwrap();
        let mut sessions = [engine.session(), engine.session(), engine.session()];
        sessions[0]
            .execute("CREATE TABLE t(id INT PRIMARY KEY)", &[], false)
            .unwrap();
        sessions[0]
            .execute("INSERT INTO t VALUES(1),(2),(3)", &[], false)
            .unwrap();
        for (index, session) in sessions.iter_mut().enumerate() {
            session.execute("BEGIN", &[], false).unwrap();
            session
                .execute(
                    &format!("SELECT id FROM t WHERE id={} FOR UPDATE", index + 1),
                    &[],
                    false,
                )
                .unwrap();
        }
        let [mut first, mut second, mut third] = sessions;
        let (sender, receiver) = mpsc::channel();
        let sender2 = sender.clone();
        let first_worker = std::thread::spawn(move || {
            first
                .execute("SELECT id FROM t WHERE id=2 FOR UPDATE", &[], false)
                .unwrap();
            first.execute("COMMIT", &[], false).unwrap();
            sender.send(()).unwrap();
        });
        let wait_for = |count| {
            let deadline = Instant::now() + Duration::from_secs(2);
            while engine.logical_locks.state.lock().unwrap().waiters.len() < count {
                assert!(Instant::now() < deadline, "SQL waiters did not queue");
                std::thread::yield_now();
            }
        };
        wait_for(1);
        let second_worker = std::thread::spawn(move || {
            second
                .execute("SELECT id FROM t WHERE id=3 FOR UPDATE", &[], false)
                .unwrap();
            second.execute("COMMIT", &[], false).unwrap();
            sender2.send(()).unwrap();
        });
        wait_for(2);
        let error = third
            .execute("SELECT id FROM t WHERE id=1 FOR UPDATE", &[], false)
            .unwrap_err();
        assert_eq!(
            (error.code, error.state, error.message.as_str()),
            (20701, "HY000", "deadlock detected")
        );
        assert!(
            !third
                .execute("SELECT 1", &[], false)
                .unwrap()
                .in_transaction
        );
        receiver.recv_timeout(Duration::from_secs(3)).unwrap();
        receiver.recv_timeout(Duration::from_secs(3)).unwrap();
        first_worker.join().unwrap();
        second_worker.join().unwrap();
        drop(third);
        drop(engine);
        std::fs::remove_dir_all(path).unwrap();
    }

    #[test]
    fn sql_deadlock_aborts_victim_and_wakes_survivor() {
        use super::super::{Engine, Transaction as SqlTransaction, TransactionIsolation};
        let path = std::env::temp_dir().join(format!("mors-lock-cycle-{}", std::process::id()));
        let engine =
            Engine::open_with_isolation(&path, TransactionIsolation::ReadCommitted).unwrap();
        let mut a = engine.session();
        let mut b = engine.session();
        let sql = |session: &mut super::super::Session, statement: &str| {
            session.execute(statement, &[], false).unwrap()
        };
        sql(&mut a, "CREATE TABLE t(id INT PRIMARY KEY,v INT)");
        sql(&mut a, "INSERT INTO t VALUES(1,0),(2,0)");
        sql(&mut a, "BEGIN");
        sql(&mut b, "BEGIN");
        sql(&mut a, "SELECT id FROM t WHERE id=1 FOR UPDATE");
        sql(&mut b, "SELECT id FROM t WHERE id=2 FOR UPDATE");
        let SqlTransaction::Staged(staged) = a.transaction.as_ref().unwrap() else {
            panic!("expected staged transaction")
        };
        let victim_budget = staged.writes.budget();
        assert!(victim_budget.used_kind(BudgetKind::Locks) > 0);
        let (sender, receiver) = mpsc::channel();
        let worker = std::thread::spawn(move || {
            let result = b.execute("SELECT id FROM t WHERE id=1 FOR UPDATE", &[], false);
            sender.send((result, b)).unwrap();
        });
        let deadline = Instant::now() + Duration::from_secs(2);
        while engine
            .logical_locks
            .state
            .lock()
            .unwrap()
            .waiters
            .is_empty()
        {
            assert!(Instant::now() < deadline, "SQL waiter did not queue");
            std::thread::yield_now();
        }
        let error = a
            .execute("SELECT id FROM t WHERE id=2 FOR UPDATE", &[], false)
            .unwrap_err();
        assert_eq!(
            (error.code, error.state, error.message.as_str()),
            (20701, "HY000", "deadlock detected")
        );
        assert!(!sql(&mut a, "SELECT 1").in_transaction);
        assert_eq!(victim_budget.used_kind(BudgetKind::Locks), 0);
        assert_eq!(victim_budget.used_kind(BudgetKind::Workspace), 0);
        let (result, mut b) = receiver.recv_timeout(Duration::from_secs(2)).unwrap();
        result.unwrap();
        worker.join().unwrap();
        sql(&mut b, "UPDATE t SET v=1 WHERE id=1");
        sql(&mut b, "COMMIT");
        assert_eq!(engine.instance_budget.used(BudgetKind::Locks), 0);
        assert_eq!(engine.instance_budget.used(BudgetKind::Workspace), 0);
        assert_eq!(
            sql(&mut a, "SELECT v FROM t WHERE id=1").rows,
            vec![vec![super::super::Cell::Int(1)]]
        );
        drop(a);
        drop(b);
        drop(engine);
        std::fs::remove_dir_all(path).unwrap();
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
                .write_with_policy(TransactionIsolation::Snapshot, &cancelled, Duration::ZERO)
                .is_err()
        );
        assert!(
            engine
                .write_with_policy(
                    TransactionIsolation::ReadCommitted,
                    &cancelled,
                    Duration::ZERO
                )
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
        // Staged RC writers hold no native shared permit; cache_epoch remains even
        // while explicit transactions stay uncacheable via `with_view_cached`.
        let epoch_before_commit = engine.cache_epoch.load(Ordering::SeqCst);
        assert_eq!(epoch_before_commit % 2, 0);
        sql(&mut b, "COMMIT");
        let epoch_after_commit = engine.cache_epoch.load(Ordering::SeqCst);
        assert_eq!(epoch_after_commit % 2, 0);
        assert!(epoch_after_commit > epoch_before_commit);
        sql(&mut a, "ROLLBACK");
        assert_eq!(engine.cache_epoch.load(Ordering::SeqCst) % 2, 0);
        // Native shared write permits still mark cache_epoch odd until the last drops.
        let cancel = std::sync::atomic::AtomicBool::new(false);
        let (tx1, p1) = engine
            .write_wait(
                &cancel,
                std::time::Duration::from_secs(5),
                Arc::new(engine.logical_locks.transaction().unwrap()),
                true,
            )
            .unwrap();
        let (tx2, p2) = engine
            .write_wait(
                &cancel,
                std::time::Duration::from_secs(5),
                Arc::new(engine.logical_locks.transaction().unwrap()),
                true,
            )
            .unwrap();
        assert_eq!(engine.cache_epoch.load(Ordering::SeqCst) % 2, 1);
        drop(tx1);
        drop(p1);
        assert_eq!(engine.cache_epoch.load(Ordering::SeqCst) % 2, 1);
        drop(tx2);
        drop(p2);
        assert_eq!(engine.cache_epoch.load(Ordering::SeqCst) % 2, 0);
    }

    use crate::engine::{Engine, TransactionIsolation};
    use std::sync::{Arc, Barrier};

    fn exec(session: &mut crate::engine::Session, sql: &str) {
        session
            .execute(sql, &[], false)
            .unwrap_or_else(|error| panic!("{sql}: {} ({})", error.message, error.code));
    }

    #[test]
    fn ivfflat_shares_instance_workspace_with_waiting_writer() {
        use crate::engine::Transaction as SqlTransaction;
        use BudgetKind::{Locks, Workspace};
        for count in [3, 256] {
            let path = std::env::temp_dir().join(format!("ivf-instance-{}", std::process::id()));
            let mut engine =
                Engine::open_service(&path, TransactionIsolation::ReadCommitted, false).unwrap();
            let create = "CREATE INDEX vi USING ivfflat ON t(v) LISTS=2";
            let peak = {
                let mut s = engine.session();
                exec(&mut s, "CREATE TABLE t(id INT PRIMARY KEY,v VECF32(1))");
                exec(&mut s, "CREATE TABLE other(id INT PRIMARY KEY)");
                let rows = (1..=count)
                    .map(|i| format!("({i},'[{i}]')"))
                    .collect::<Vec<_>>()
                    .join(",");
                exec(&mut s, &format!("INSERT INTO t VALUES {rows},(0,NULL)"));
                exec(&mut s, "BEGIN");
                let Some(SqlTransaction::Staged(tx)) = &s.transaction else {
                    unreachable!()
                };
                let budget = tx.writes.budget();
                exec(&mut s, create);
                exec(&mut s, "ROLLBACK");
                budget.workspace_peak()
            };
            let instance = Arc::new(InstanceBudget::with_limit(peak));
            let inner = Arc::get_mut(&mut engine).unwrap();
            inner.instance_budget = instance.clone();
            inner.logical_locks = Arc::new(Owner::new(instance.clone()));
            // The three-row IVF peak is smaller than INSERT's own workspace.
            // Compare the waiting writer to its isolated result under the same cap.
            let insert = "INSERT INTO other VALUES(1)";
            let write = move |mut peer: crate::engine::Session| {
                let result = peer
                    .execute(insert, &[], false)
                    .err()
                    .map(|e| (e.code, e.state, e.fatal));
                exec(&mut peer, "ROLLBACK");
                result
            };
            let mut solo = engine.session();
            exec(&mut solo, "BEGIN");
            exec(&mut solo, "SAVEPOINT pending");
            let isolated = write(solo);
            assert_eq!(
                isolated,
                if count == 3 {
                    Some((1037, "HY001", false))
                } else {
                    None
                }
            );
            let mut ddl = engine.session();
            exec(&mut ddl, "BEGIN");
            let Some(SqlTransaction::Staged(tx)) = &ddl.transaction else {
                unreachable!()
            };
            let budget = tx.writes.budget();
            ddl.promote_staged_exclusive().unwrap();
            let mut peer = engine.session();
            exec(&mut peer, "BEGIN");
            exec(&mut peer, "SAVEPOINT pending");
            let held = instance.used(Workspace);
            assert!(held > 0 && held < peak);
            let waiter = std::thread::spawn(move || write(peer));
            let deadline = Instant::now() + Duration::from_secs(5);
            while engine
                .logical_locks
                .state
                .lock()
                .unwrap()
                .waiters
                .is_empty()
            {
                assert!(Instant::now() < deadline, "writer did not queue");
                std::thread::yield_now();
            }
            let e = ddl.execute(create, &[], false).unwrap_err();
            assert_eq!((e.code, e.state, e.fatal), (1037, "HY001", false));
            assert_eq!(budget.used_kind(Workspace), 0);
            assert_eq!(instance.used(Workspace), held);
            assert!(!waiter.is_finished());
            eprintln!(
                "instance limit={peak} peer={held} ddl_peak={}",
                budget.workspace_peak()
            );
            exec(&mut ddl, "ROLLBACK");
            assert_eq!(waiter.join().unwrap(), isolated);
            assert_eq!(instance.used(Workspace), 0);
            assert_eq!(instance.used(Locks), 0);
            exec(&mut ddl, create);
            assert_eq!(instance.used(Workspace), 0);
            drop((ddl, engine));
            std::fs::remove_dir_all(path).unwrap();
        }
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
                    &format!(
                        "UPDATE sbtest_idx SET k = k + 1, pad = 't{thread}' WHERE c = '{key}'"
                    ),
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

    #[test]
    fn service_rr_commit_cancellation_refunds_partial_and_fully_acquired_locks() {
        use super::super::{Engine, Session, Transaction as SqlTransaction, TransactionIsolation};
        let path =
            std::env::temp_dir().join(format!("mors-rr-commit-cancel-{}", std::process::id()));
        let engine =
            Engine::open_service(&path, TransactionIsolation::ReadCommitted, false).unwrap();
        let sql =
            |session: &mut Session, statement| session.execute(statement, &[], false).unwrap();
        let mut rc = engine.session();
        sql(&mut rc, "CREATE TABLE t(id INT PRIMARY KEY, v INT)");
        sql(&mut rc, "INSERT INTO t VALUES(1,10),(2,20)");
        for native in [false, true] {
            let mut rr = engine.session();
            sql(&mut rr, "SET TRANSACTION ISOLATION LEVEL REPEATABLE READ");
            sql(&mut rr, "SET lock_wait_timeout=10");
            sql(&mut rr, "BEGIN");
            sql(&mut rr, "UPDATE t SET v=v+1 WHERE id BETWEEN 1 AND 2");
            let Some(SqlTransaction::Staged(staged)) = rr.transaction.as_ref() else {
                panic!("expected staged transaction")
            };
            let budget = staged.writes.budget();
            let cancel = rr.cancel.clone();
            let mut writer = None;
            if native {
                // A native writer on disjoint logical scope holds the publication
                // permit. RR must refund both row locks if that wait is canceled.
                let logical = Arc::new(engine.logical_locks.transaction().unwrap());
                take(&logical, Lock::Intent).unwrap();
                writer = Some(
                    engine
                        .write_wait(&AtomicBool::new(false), Duration::ZERO, logical, false)
                        .unwrap(),
                );
            } else {
                sql(&mut rc, "BEGIN");
                sql(&mut rc, "SELECT v FROM t WHERE id=2 FOR UPDATE");
            }
            let worker = std::thread::spawn(move || {
                let error = rr.execute("COMMIT", &[], false).unwrap_err();
                (rr, error)
            });
            let deadline = Instant::now() + Duration::from_secs(5);
            loop {
                let waiting = if native {
                    engine.write_gate.lock().unwrap().waiting_exclusive == 1
                } else {
                    !engine
                        .logical_locks
                        .state
                        .lock()
                        .unwrap()
                        .waiters
                        .is_empty()
                };
                if waiting {
                    break;
                }
                assert!(Instant::now() < deadline, "commit did not wait");
                std::thread::yield_now();
            }
            assert!(budget.used_kind(BudgetKind::Locks) > 0);
            engine.cancel(&cancel);
            let (mut rr, error) = worker.join().unwrap();
            assert_eq!((error.code, error.state), (1317, "70100"));
            assert_eq!(budget.used_kind(BudgetKind::Locks), 0);
            if let Some((tx, permit)) = writer {
                drop(tx);
                drop(permit);
            } else {
                sql(&mut rc, "ROLLBACK");
            }
            cancel.store(false, Ordering::Release);
            assert!(sql(&mut rr, "SELECT v FROM t").in_transaction);
            assert!(!sql(&mut rr, "COMMIT").in_transaction);
            assert_eq!(budget.used_kind(BudgetKind::Locks), 0);
            assert_eq!(budget.used_kind(BudgetKind::Workspace), 0);
        }
        assert_eq!(
            sql(&mut rc, "SELECT v FROM t ORDER BY id").rows,
            vec![
                vec![crate::types::Cell::Int(12)],
                vec![crate::types::Cell::Int(22)]
            ]
        );
        drop((rc, engine));
        std::fs::remove_dir_all(path).unwrap();
    }
    #[test]
    fn service_rr_insert_select_workspace_accounting() {
        use super::super::{Engine, Transaction, TransactionIsolation, insert_select};
        use crate::types::Cell;
        let path = std::env::temp_dir().join(format!("mors-rr-copy-budget-{}", std::process::id()));
        let engine = Engine::open_service(&path, TransactionIsolation::Snapshot, false).unwrap();
        let mut session = engine.session();
        let mut observer = engine.session();
        let run = |session: &mut super::super::Session, sql: &str| {
            session
                .execute(sql, &[], false)
                .unwrap_or_else(|err| panic!("{sql}: {err:?}"))
        };
        run(
            &mut session,
            "CREATE TABLE dst(id INT PRIMARY KEY, v VARCHAR(2048))",
        );
        run(&mut session, "CREATE TABLE ints(id INT PRIMARY KEY, v INT)");
        for (count, width) in [(100, 64), (1000, 64), (5000, 1024), (30000, 0)] {
            run(&mut session, "BEGIN");
            let Some(Transaction::Staged(staged)) = &session.transaction else {
                panic!("missing staged transaction")
            };
            let budget = staged.writes.budget();
            let start = Instant::now();
            crate::write::INSERT_WORKSPACE.with(|trace| trace.set([(0, 0); 5]));
            let (target, value) = if width != 0 {
                ("dst", format!("REPEAT('x',{width})"))
            } else {
                ("ints", "result".to_owned())
            };
            let reply = run(
                &mut session,
                &format!(
                    "INSERT INTO {target} SELECT result,{value} FROM generate_series(1,{count},1) g",
                ),
            );
            assert_eq!(reply.affected, count);
            let phases = crate::write::INSERT_WORKSPACE.with(|trace| trace.get());
            let retained = budget.used_kind(BudgetKind::Workspace);
            eprintln!(
                "rows={count} elapsed_us={} stages_live_and_peak={phases:?} workspace_retained={retained}",
                start.elapsed().as_micros(),
            );
            assert!(phases.iter().all(|(live, peak)| *live > 0 && peak >= live));
            assert!(retained < phases[4].0);
            assert_eq!(
                run(&mut observer, &format!("SELECT COUNT(*) FROM {target}")).rows,
                [[Cell::Int(0)]],
            );
            run(&mut session, "ROLLBACK");
            assert_eq!(budget.used_kind(BudgetKind::Workspace), 0);
        }

        // Limit workspace before each independent statement without shrinking
        // the operator budget. The blocker models other sessions' allocations.
        run(&mut session, "BEGIN");
        run(&mut session, "INSERT INTO ints VALUES(-1,1)");
        let Some(Transaction::Staged(staged)) = &session.transaction else {
            panic!("missing staged transaction")
        };
        let budget = staged.writes.budget();
        let before = budget.used_kind(BudgetKind::Workspace);
        let blocker = TxnBudget::new(engine.instance_budget.clone(), usize::MAX);
        for (statement, headroom, expected_rows) in [
            (
                "INSERT INTO dst SELECT result,REPEAT('x',2048) FROM generate_series(1,20000,1) g",
                None,
                0,
            ),
            (
                "INSERT INTO ints SELECT result,result FROM generate_series(1,100,1) g",
                Some(65_000),
                100,
            ),
        ] {
            let hold = headroom.map(|bytes| {
                blocker
                    .reserve(BudgetKind::Workspace, LIMIT * 4 - before - bytes)
                    .unwrap()
            });
            budget.reset_workspace_peak();
            insert_select::MATERIALIZED_INSERT_ROWS.with(|n| n.set(0));
            crate::write::INSERT_WORKSPACE.with(|trace| trace.set([(0, 0); 5]));
            let error = session.execute(statement, &[], false).unwrap_err();
            assert_eq!((error.code, error.state), (1037, "HY001"));
            let materialized = insert_select::MATERIALIZED_INSERT_ROWS.with(|n| n.get());
            assert_eq!(materialized, expected_rows);
            let phases = crate::write::INSERT_WORKSPACE.with(|trace| trace.get());
            assert_eq!(phases[1].0 > 0, headroom.is_some());
            assert_eq!(phases[4].0 > 0, headroom.is_some());
            let after = budget.used_kind(BudgetKind::Workspace);
            eprintln!(
                "failed_materialized={materialized} live_and_peak={phases:?} workspace_before={before} workspace_after={after}"
            );
            assert_eq!(after, before);
            assert_eq!(budget.used_kind(BudgetKind::Locks), 0);
            drop(hold);
            assert_eq!(engine.instance_budget.used(BudgetKind::Workspace), before);
            assert_eq!(
                run(&mut session, "SELECT COUNT(*) FROM ints").rows,
                [[Cell::Int(1)]]
            );
            assert_eq!(
                run(&mut session, "SELECT COUNT(*) FROM dst").rows,
                [[Cell::Int(0)]]
            );
        }
        run(&mut session, "INSERT INTO ints VALUES(-2,2)");
        run(&mut session, "COMMIT");
        assert_eq!(budget.used_kind(BudgetKind::Workspace), 0);
        assert_eq!(
            run(&mut observer, "SELECT COUNT(*) FROM ints").rows,
            [[Cell::Int(2)]]
        );
        drop((session, observer, engine));
        std::fs::remove_dir_all(path).unwrap();
    }

    #[test]
    fn service_rr_bulk_commit_lock_scaling() {
        use super::super::{Engine, Session, Transaction as SqlTransaction, TransactionIsolation};
        use crate::types::Cell;

        let path = std::env::temp_dir().join(format!("mors-rr-bulk-{}", std::process::id()));
        let engine =
            Engine::open_service(&path, TransactionIsolation::ReadCommitted, false).unwrap();
        let run = |session: &mut Session, sql: &str| {
            session
                .execute(sql, &[], false)
                .unwrap_or_else(|error| panic!("{sql}: {error:?}"))
        };
        let mut observer = engine.session();
        let mut holder = engine.session();
        let mut rr = engine.session();
        let database = format!("database_{}", "a".repeat(55));
        let table = format!("table_{}", "b".repeat(58));
        run(&mut observer, &format!("CREATE DATABASE {database}"));
        for session in [&mut observer, &mut holder, &mut rr] {
            run(session, &format!("USE {database}"));
        }
        run(
            &mut observer,
            &format!("CREATE TABLE {table}(id INT PRIMARY KEY,v INT)"),
        );
        for start in (0..35_000).step_by(1000) {
            let values = (start + 1..=start + 1000)
                .map(|id| format!("({id},10)"))
                .collect::<Vec<_>>()
                .join(",");
            run(
                &mut observer,
                &format!("INSERT INTO {table} VALUES {values}"),
            );
        }
        run(
            &mut observer,
            "CREATE TABLE other(id INT PRIMARY KEY,v INT)",
        );
        run(&mut observer, "INSERT INTO other VALUES (1,10)");
        run(
            &mut rr,
            "SET SESSION TRANSACTION ISOLATION LEVEL REPEATABLE READ",
        );
        run(&mut rr, "SET lock_wait_timeout=10");
        let sum = format!("SELECT SUM(v) FROM {table}");
        let total = |session: &mut Session, value| {
            assert_eq!(run(session, &sum).rows, vec![vec![Cell::Int(value)]]);
        };

        let measure = |rr: &mut Session, update: &str, rows, requests, label| {
            run(rr, "BEGIN");
            let started = Instant::now();
            assert_eq!(run(rr, update).affected, rows);
            let update_ms = started.elapsed().as_millis();
            let Some(SqlTransaction::Staged(staged)) = rr.transaction.as_ref() else {
                panic!("expected staged transaction")
            };
            let budget = staged.writes.budget();
            let logical = rr.logical_lock_owner().unwrap();
            super::super::row_lock_sql::acquire_staged_commit_locks(rr, staged, &logical).unwrap();
            assert_eq!(logical.checkpoint().unwrap(), requests);
            let lock_peak_bytes = budget.lock_peak();
            drop(logical);
            assert_eq!(budget.used_kind(BudgetKind::Locks), 0);
            let started = Instant::now();
            assert!(!run(rr, "COMMIT").in_transaction);
            let commit_ms = started.elapsed().as_millis();
            assert_eq!(budget.used_kind(BudgetKind::Locks), 0);
            assert_eq!(budget.used_kind(BudgetKind::Workspace), 0);
            eprintln!(
                "{label} rows={rows} update_ms={update_ms} commit_ms={commit_ms} requests={requests} lock_peak_bytes={lock_peak_bytes}"
            );
        };
        let mut committed = 350_000;
        for (rows, requests) in [(1000, 1000), (10_000, 1), (20_000, 1), (35_000, 1)] {
            measure(
                &mut rr,
                &format!("UPDATE {table} SET v=v+1 WHERE id<={rows}"),
                rows,
                requests,
                "dense",
            );
            committed += rows as i64;
            total(&mut observer, committed);
        }

        run(
            &mut observer,
            "CREATE TABLE sparse(id INT PRIMARY KEY,v INT UNIQUE)",
        );
        run(
            &mut observer,
            "INSERT INTO sparse VALUES(1,100),(10000,200),(35000,300)",
        );
        measure(
            &mut rr,
            "UPDATE sparse SET v=v+1 WHERE id IN (1,35000)",
            2,
            6,
            "sparse_unique",
        );
        assert_eq!(
            run(&mut observer, "SELECT v FROM sparse ORDER BY id").rows,
            vec![
                vec![Cell::Int(101)],
                vec![Cell::Int(200)],
                vec![Cell::Int(301)]
            ],
        );

        let all = format!("UPDATE {table} SET v=v+1 WHERE id<=35000");
        run(&mut rr, "BEGIN");
        assert_eq!(run(&mut rr, &all).affected, 35_000);
        total(&mut rr, committed + 35_000);
        total(&mut observer, committed);
        run(&mut rr, "ROLLBACK");
        total(&mut observer, committed);

        run(&mut rr, "BEGIN");
        assert_eq!(run(&mut rr, &all).affected, 35_000);
        let Some(SqlTransaction::Staged(staged)) = rr.transaction.as_ref() else {
            panic!("expected staged transaction")
        };
        let budget = staged.writes.budget();
        let limiter = TxnBudget::new(engine.instance_budget.clone(), usize::MAX);
        let reservation = limiter.reserve(BudgetKind::Locks, LIMIT * 4 - 1).unwrap();
        let error = rr.execute("COMMIT", &[], false).unwrap_err();
        assert_eq!((error.code, error.state), (1037, "HY001"));
        assert_eq!(budget.used_kind(BudgetKind::Locks), 0);
        total(&mut rr, committed + 35_000);
        total(&mut observer, committed);
        drop(reservation);
        run(&mut rr, "ROLLBACK");
        assert_eq!(budget.used_kind(BudgetKind::Workspace), 0);
        assert_eq!(engine.instance_budget.used(BudgetKind::Locks), 0);

        // Row 35000 is outside the write set. The promoted range still
        // waits for it, and a different table can publish during that wait.
        run(&mut holder, "BEGIN");
        run(
            &mut holder,
            &format!("SELECT v FROM {table} WHERE id=35000 FOR UPDATE"),
        );
        run(&mut rr, "BEGIN");
        assert_eq!(
            run(&mut rr, &format!("UPDATE {table} SET v=v+1 WHERE id<35000")).affected,
            34_999
        );
        let Some(SqlTransaction::Staged(staged)) = rr.transaction.as_ref() else {
            panic!("expected staged transaction")
        };
        let budget = staged.writes.budget();
        let cancel = rr.cancel.clone();
        let worker = std::thread::spawn(move || {
            let error = rr.execute("COMMIT", &[], false).unwrap_err();
            (rr, error)
        });
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            if !engine
                .logical_locks
                .state
                .lock()
                .unwrap()
                .waiters
                .is_empty()
            {
                break;
            }
            assert!(Instant::now() < deadline, "promoted row range did not wait");
            std::thread::yield_now();
        }
        run(&mut observer, "SET lock_wait_timeout=1");
        assert_eq!(
            run(&mut observer, "UPDATE other SET v=v+1 WHERE id=1").affected,
            1
        );
        engine.cancel(&cancel);
        let (mut rr, error) = worker.join().unwrap();
        assert_eq!((error.code, error.state), (1317, "70100"));
        assert_eq!(budget.used_kind(BudgetKind::Locks), 0);
        total(&mut observer, committed);
        run(&mut holder, "COMMIT");
        cancel.store(false, Ordering::Release);
        assert!(!run(&mut rr, "COMMIT").in_transaction);
        total(&mut observer, committed + 34_999);
        assert_eq!(budget.used_kind(BudgetKind::Locks), 0);
        assert_eq!(budget.used_kind(BudgetKind::Workspace), 0);
        assert_eq!(engine.instance_budget.used(BudgetKind::Locks), 0);
        drop((observer, holder, rr, limiter, engine));
        std::fs::remove_dir_all(path).unwrap();
    }
}
