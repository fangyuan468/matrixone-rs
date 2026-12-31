//! Debug-only thread-local lock hierarchy verifier to catch ABBA lock-order
//! inversions during tests without adding release-mode overhead.
//!
//! Nested blocking acquisitions must ascend in LockLevel declaration order.
//! A non-blocking acquisition is allowed at any level but does not mask
//! higher guards held by the same thread.

use std::ops::{Deref, DerefMut};
use std::sync::{
    Condvar, LockResult, Mutex, MutexGuard, PoisonError, RwLock, RwLockReadGuard, RwLockWriteGuard,
    TryLockError, TryLockResult, WaitTimeoutResult,
};
use std::time::Duration;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum LockLevel {
    BridgeEngines,
    BridgeSessions,
    BridgeBuffers,
    BridgeLoads,
    BridgeSessionState,
    BridgePending,
    BridgeTypedWorkers,
    BridgeStreamQueue,
    AdminSessions,
    TemporaryDatabaseVersions,
    QueryResultGlobals,
    QueryResultWriting,
    SequenceStore,
    RocksCommit,
    WriteGate,
    VisibilityGate,
    VisibilityReaderGate,
    SqlWritesState,
    ColumnProtection,
    ColumnAux,
    RowLocks,
    RocksWriting,
    BlockIndexedCache,
    RowLockCharges,
    ReadPoints,
    PrivilegeCacheGlobals,
    ProtectedDatabasesGlobals,
    ColumnMaintenanceState,
    MaintenanceWorker,
    LoadInput,
    LoadVariables,
    DualScanAdmission,
    ColdScanCursor,
    ScanBlock,
    ObjectCacheShard,
    ScanMetrics,
    ScanResults,
    RuntimeFilters,
    CpuAdmission,
}

#[cfg(debug_assertions)]
mod inner {
    use super::LockLevel;
    use std::cell::RefCell;

    thread_local! {
        static HELD: RefCell<Vec<LockLevel>> = const { RefCell::new(Vec::new()) };
    }

    pub(crate) struct LockOrderGuard {
        level: LockLevel,
    }

    pub(crate) fn enter(level: LockLevel) -> LockOrderGuard {
        if let Err(msg) = check_can_enter(level) {
            panic!("{msg}");
        }
        HELD.with(|held| held.borrow_mut().push(level));
        LockOrderGuard { level }
    }

    /// Record a non-blocking `try_lock`/`try_read` acquisition on the thread-local
    /// stack without asserting against higher already-held locks (since non-blocking
    /// acquisition cannot deadlock), while ensuring subsequent blocking acquisitions
    /// of lower levels are still caught.
    pub(crate) fn enter_nonblocking(level: LockLevel) -> LockOrderGuard {
        HELD.with(|held| {
            held.borrow_mut().push(level);
        });
        LockOrderGuard { level }
    }

    /// Check whether `level` can be re-entered without panicking while a mutex
    /// guard is still held (preventing mutex poisoning on lock-order violations).
    pub(crate) fn check_can_enter(level: LockLevel) -> Result<(), String> {
        HELD.with(|held| {
            let stack = held.borrow();
            if let Some(&top) = stack.iter().max()
                && top >= level
            {
                return Err(format!(
                    "lock order violation: attempting to acquire {level:?} while holding {top:?} (stack: {stack:?})"
                ));
            }
            Ok(())
        })
    }

    impl Drop for LockOrderGuard {
        fn drop(&mut self) {
            HELD.with(|held| {
                let mut stack = held.borrow_mut();
                if let Some(pos) = stack.iter().rposition(|&l| l == self.level) {
                    stack.remove(pos);
                }
            });
        }
    }
}

#[cfg(not(debug_assertions))]
mod inner {
    use super::LockLevel;

    pub(crate) struct LockOrderGuard;

    #[inline(always)]
    pub(crate) fn enter(_level: LockLevel) -> LockOrderGuard {
        LockOrderGuard
    }

    #[inline(always)]
    pub(crate) fn enter_nonblocking(_level: LockLevel) -> LockOrderGuard {
        LockOrderGuard
    }

    #[inline(always)]
    pub(crate) fn check_can_enter(_level: LockLevel) -> Result<(), String> {
        Ok(())
    }
}

pub(crate) use inner::{LockOrderGuard, check_can_enter, enter, enter_nonblocking};

/// A `Mutex<T>` paired with a compile-time `LockLevel` so callers cannot forget
/// to verify lock ordering or leave stale frames on the thread-local stack
/// across `Condvar::wait_timeout`.
pub struct OrderedMutex<T> {
    level: LockLevel,
    inner: Mutex<T>,
}

pub struct OrderedMutexGuard<'a, T> {
    // Field drop order matters: release the underlying mutex before popping
    // the thread-local lock-order stack frame.
    guard: MutexGuard<'a, T>,
    _order: LockOrderGuard,
    level: LockLevel,
}

impl<T> OrderedMutex<T> {
    pub const fn new(level: LockLevel, value: T) -> Self {
        Self {
            level,
            inner: Mutex::new(value),
        }
    }

    pub fn lock(&self) -> LockResult<OrderedMutexGuard<'_, T>> {
        let order = enter(self.level);
        match self.inner.lock() {
            Ok(guard) => Ok(OrderedMutexGuard {
                guard,
                _order: order,
                level: self.level,
            }),
            Err(poisoned) => Err(PoisonError::new(OrderedMutexGuard {
                guard: poisoned.into_inner(),
                _order: order,
                level: self.level,
            })),
        }
    }

    /// Non-blocking try_lock never waits, so it cannot participate in a lock-order
    /// deadlock; if acquired, it still pushes the level onto the thread-local stack
    /// so subsequent nested blocking acquisitions are validated.
    pub fn try_lock(&self) -> TryLockResult<OrderedMutexGuard<'_, T>> {
        match self.inner.try_lock() {
            Ok(guard) => Ok(OrderedMutexGuard {
                guard,
                _order: enter_nonblocking(self.level),
                level: self.level,
            }),
            Err(TryLockError::WouldBlock) => Err(TryLockError::WouldBlock),
            Err(TryLockError::Poisoned(poisoned)) => Err(TryLockError::Poisoned(PoisonError::new(
                OrderedMutexGuard {
                    guard: poisoned.into_inner(),
                    _order: enter_nonblocking(self.level),
                    level: self.level,
                },
            ))),
        }
    }

    pub fn into_inner(self) -> LockResult<T> {
        self.inner.into_inner()
    }

    // Reacquiring after a condvar wait may block even if try_lock originally
    // succeeded. Check before sleeping, while there is still no wait cycle.
    fn prepare_wait(guard: OrderedMutexGuard<'_, T>) -> (LockLevel, MutexGuard<'_, T>) {
        let OrderedMutexGuard {
            guard: raw,
            _order,
            level,
        } = guard;
        drop(_order);
        if let Err(msg) = check_can_enter(level) {
            drop(raw);
            panic!("{msg}");
        }
        (level, raw)
    }

    fn reenter_after_wait<'a>(
        level: LockLevel,
        guard: MutexGuard<'a, T>,
    ) -> OrderedMutexGuard<'a, T> {
        if let Err(msg) = check_can_enter(level) {
            drop(guard);
            panic!("{msg}");
        }
        let order = enter(level);
        OrderedMutexGuard {
            guard,
            _order: order,
            level,
        }
    }

    /// Temporarily pop the lock-order frame while sleeping in `Condvar::wait_timeout`
    /// and re-enter it before returning the reacquired guard.
    pub fn wait_timeout<'a>(
        condvar: &Condvar,
        guard: OrderedMutexGuard<'a, T>,
        dur: Duration,
    ) -> LockResult<(OrderedMutexGuard<'a, T>, WaitTimeoutResult)> {
        let (level, raw) = Self::prepare_wait(guard);
        let result = condvar.wait_timeout(raw, dur);
        match result {
            Ok((next, timeout)) => Ok((Self::reenter_after_wait(level, next), timeout)),
            Err(poisoned) => {
                let (next, timeout) = poisoned.into_inner();
                Err(PoisonError::new((
                    Self::reenter_after_wait(level, next),
                    timeout,
                )))
            }
        }
    }

    pub(crate) fn wait<'a>(
        condvar: &Condvar,
        guard: OrderedMutexGuard<'a, T>,
    ) -> LockResult<OrderedMutexGuard<'a, T>> {
        let (level, raw) = Self::prepare_wait(guard);
        match condvar.wait(raw) {
            Ok(next) => Ok(Self::reenter_after_wait(level, next)),
            Err(poisoned) => Err(PoisonError::new(Self::reenter_after_wait(
                level,
                poisoned.into_inner(),
            ))),
        }
    }

    pub(crate) fn wait_while<'a, F>(
        condvar: &Condvar,
        mut guard: OrderedMutexGuard<'a, T>,
        mut condition: F,
    ) -> LockResult<OrderedMutexGuard<'a, T>>
    where
        F: FnMut(&mut T) -> bool,
    {
        while condition(&mut *guard) {
            guard = Self::wait(condvar, guard)?;
        }
        Ok(guard)
    }

    #[cfg(test)]
    pub(crate) fn wait_timeout_while<'a, F>(
        condvar: &Condvar,
        guard: OrderedMutexGuard<'a, T>,
        dur: Duration,
        condition: F,
    ) -> LockResult<(OrderedMutexGuard<'a, T>, WaitTimeoutResult)>
    where
        F: FnMut(&mut T) -> bool,
    {
        let (level, raw) = Self::prepare_wait(guard);
        let result = condvar.wait_timeout_while(raw, dur, condition);
        match result {
            Ok((next, timeout)) => Ok((Self::reenter_after_wait(level, next), timeout)),
            Err(poisoned) => {
                let (next, timeout) = poisoned.into_inner();
                Err(PoisonError::new((
                    Self::reenter_after_wait(level, next),
                    timeout,
                )))
            }
        }
    }
}

/// An `RwLock<T>` paired with a compile-time `LockLevel` so every blocking read
/// and write acquisition is checked against the canonical lock hierarchy.
pub struct OrderedRwLock<T> {
    level: LockLevel,
    inner: RwLock<T>,
}

pub struct OrderedRwLockReadGuard<'a, T> {
    // Release the underlying lock before popping the lock-order frame.
    guard: RwLockReadGuard<'a, T>,
    _order: Option<LockOrderGuard>,
}

pub struct OrderedRwLockWriteGuard<'a, T> {
    guard: RwLockWriteGuard<'a, T>,
    _order: LockOrderGuard,
}

impl<T> OrderedRwLock<T> {
    pub const fn new(level: LockLevel, value: T) -> Self {
        Self {
            level,
            inner: RwLock::new(value),
        }
    }

    pub fn read(&self) -> LockResult<OrderedRwLockReadGuard<'_, T>> {
        let order = enter(self.level);
        match self.inner.read() {
            Ok(guard) => Ok(OrderedRwLockReadGuard {
                guard,
                _order: Some(order),
            }),
            Err(poisoned) => Err(PoisonError::new(OrderedRwLockReadGuard {
                guard: poisoned.into_inner(),
                _order: Some(order),
            })),
        }
    }

    pub fn try_read(&self) -> TryLockResult<OrderedRwLockReadGuard<'_, T>> {
        match self.inner.try_read() {
            Ok(guard) => Ok(OrderedRwLockReadGuard {
                guard,
                _order: Some(enter_nonblocking(self.level)),
            }),
            Err(TryLockError::WouldBlock) => Err(TryLockError::WouldBlock),
            Err(TryLockError::Poisoned(poisoned)) => Err(TryLockError::Poisoned(PoisonError::new(
                OrderedRwLockReadGuard {
                    guard: poisoned.into_inner(),
                    _order: Some(enter_nonblocking(self.level)),
                },
            ))),
        }
    }

    pub fn write(&self) -> LockResult<OrderedRwLockWriteGuard<'_, T>> {
        let order = enter(self.level);
        match self.inner.write() {
            Ok(guard) => Ok(OrderedRwLockWriteGuard {
                guard,
                _order: order,
            }),
            Err(poisoned) => Err(PoisonError::new(OrderedRwLockWriteGuard {
                guard: poisoned.into_inner(),
                _order: order,
            })),
        }
    }
}

impl<T> Deref for OrderedRwLockReadGuard<'_, T> {
    type Target = T;
    fn deref(&self) -> &Self::Target {
        &self.guard
    }
}

impl<T> Deref for OrderedRwLockWriteGuard<'_, T> {
    type Target = T;
    fn deref(&self) -> &Self::Target {
        &self.guard
    }
}

impl<T> DerefMut for OrderedRwLockWriteGuard<'_, T> {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.guard
    }
}

impl<T> Deref for OrderedMutexGuard<'_, T> {
    type Target = T;
    fn deref(&self) -> &Self::Target {
        &self.guard
    }
}

impl<T> DerefMut for OrderedMutexGuard<'_, T> {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.guard
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ascending_lock_order_is_permitted() {
        let _g1 = enter(LockLevel::RocksCommit);
        let _g2 = enter(LockLevel::WriteGate);
        let _g3 = enter(LockLevel::VisibilityGate);
        let _g4 = enter(LockLevel::VisibilityReaderGate);
        let _g5 = enter(LockLevel::ColumnProtection);
        let _g6 = enter(LockLevel::ColumnAux);
        let _g7 = enter(LockLevel::RowLocks);
        let _g8 = enter(LockLevel::RocksWriting);
        let _g9 = enter(LockLevel::BlockIndexedCache);
        let _g10 = enter(LockLevel::RowLockCharges);
        let _g11 = enter(LockLevel::ReadPoints);
    }

    #[test]
    #[cfg(debug_assertions)]
    #[should_panic(expected = "lock order violation")]
    fn descending_lock_order_panics_in_debug() {
        let _outer = enter(LockLevel::ColumnProtection);
        let _inner = enter(LockLevel::WriteGate);
    }

    #[test]
    fn ordered_mutex_wait_timeout_preserves_hierarchy() {
        let m = OrderedMutex::new(LockLevel::WriteGate, 0u32);
        let cv = Condvar::new();
        let g = m.lock().unwrap();
        let (mut g, _) = OrderedMutex::wait_timeout(&cv, g, Duration::from_millis(1)).unwrap();
        *g += 1;
        assert_eq!(*g, 1);
    }

    #[test]
    #[cfg(debug_assertions)]
    #[should_panic(expected = "lock order violation")]
    fn try_read_tracks_held_level_for_subsequent_blocking_locks() {
        let rw = OrderedRwLock::new(LockLevel::ColumnProtection, 1u32);
        let low = OrderedMutex::new(LockLevel::WriteGate, 2u32);
        let _r = rw.try_read().unwrap();
        let _l = low.lock().unwrap();
    }

    #[cfg(debug_assertions)]
    #[test]
    fn try_lock_cannot_hide_a_higher_held_level_or_reenter_it_during_wait() {
        let high = OrderedMutex::new(LockLevel::CpuAdmission, ());
        let middle = OrderedMutex::new(LockLevel::ScanBlock, ());
        let low = OrderedMutex::new(LockLevel::SequenceStore, ());
        let _high = high.lock().unwrap();
        let acquired = low.try_lock().unwrap();
        let blocked = std::panic::catch_unwind(|| drop(middle.lock().unwrap()));
        assert!(blocked.is_err());
        assert!(!middle.inner.is_poisoned());
        let wait = std::panic::catch_unwind(|| {
            drop(OrderedMutex::wait_timeout(
                &Condvar::new(),
                acquired,
                Duration::ZERO,
            ));
        });
        assert!(wait.is_err());
        assert!(!low.inner.is_poisoned());
    }

    #[cfg(debug_assertions)]
    #[test]
    fn wait_condition_observes_lock_level() {
        let lock = OrderedMutex::new(LockLevel::ScanBlock, ());
        let guard = lock.lock().unwrap();
        drop(
            OrderedMutex::wait_while(&Condvar::new(), guard, |_| {
                assert!(check_can_enter(LockLevel::ColdScanCursor).is_err());
                assert!(check_can_enter(LockLevel::CpuAdmission).is_ok());
                false
            })
            .unwrap(),
        );
        assert!(check_can_enter(LockLevel::ColdScanCursor).is_ok());
    }
}
