//! Debug-only thread-local lock hierarchy verifier to catch ABBA lock-order
//! inversions during tests without adding release-mode overhead.
//!
//! Canonical acquisition order (strictly ascending when nested on one thread):
//!   RocksCommit(1) -> WriteGate(2) -> VisibilityGate(3) -> VisibilityReaderGate(4)
//!   -> ColumnProtection(5) -> ColumnAux(6) -> RowLocks(7) -> RocksWriting(8)
//!   -> BlockIndexedCache(9) -> RowLockCharges(10) -> ReadPoints(11)

use std::ops::{Deref, DerefMut};
use std::sync::{
    Condvar, LockResult, Mutex, MutexGuard, PoisonError, RwLock, RwLockReadGuard, RwLockWriteGuard,
    TryLockError, TryLockResult, WaitTimeoutResult,
};
use std::time::Duration;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum LockLevel {
    RocksCommit = 1,
    WriteGate = 2,
    VisibilityGate = 3,
    VisibilityReaderGate = 4,
    ColumnProtection = 5,
    ColumnAux = 6,
    RowLocks = 7,
    RocksWriting = 8,
    BlockIndexedCache = 9,
    RowLockCharges = 10,
    ReadPoints = 11,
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
        HELD.with(|held| {
            let mut stack = held.borrow_mut();
            if let Some(&top) = stack.last() {
                assert!(
                    top < level,
                    "lock order violation: attempting to acquire {level:?} while holding {top:?} (stack: {stack:?})"
                );
            }
            stack.push(level);
        });
        LockOrderGuard { level }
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
}

pub(crate) use inner::{LockOrderGuard, enter};

/// A `Mutex<T>` paired with a compile-time `LockLevel` so callers cannot forget
/// to verify lock ordering or leave stale frames on the thread-local stack
/// across `Condvar::wait_timeout`.
pub(crate) struct OrderedMutex<T> {
    level: LockLevel,
    inner: Mutex<T>,
}

pub(crate) struct OrderedMutexGuard<'a, T> {
    // Field drop order matters: release the underlying mutex before popping
    // the thread-local lock-order stack frame.
    guard: MutexGuard<'a, T>,
    _order: LockOrderGuard,
    level: LockLevel,
}

impl<T> OrderedMutex<T> {
    pub(crate) const fn new(level: LockLevel, value: T) -> Self {
        Self {
            level,
            inner: Mutex::new(value),
        }
    }

    pub(crate) fn lock(&self) -> LockResult<OrderedMutexGuard<'_, T>> {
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
    /// so subsequent nested acquisitions are validated.
    pub(crate) fn try_lock(&self) -> TryLockResult<OrderedMutexGuard<'_, T>> {
        match self.inner.try_lock() {
            Ok(guard) => Ok(OrderedMutexGuard {
                guard,
                _order: enter(self.level),
                level: self.level,
            }),
            Err(TryLockError::WouldBlock) => Err(TryLockError::WouldBlock),
            Err(TryLockError::Poisoned(poisoned)) => Err(TryLockError::Poisoned(PoisonError::new(
                OrderedMutexGuard {
                    guard: poisoned.into_inner(),
                    _order: enter(self.level),
                    level: self.level,
                },
            ))),
        }
    }

    /// Temporarily pop the lock-order frame while sleeping in `Condvar::wait_timeout`
    /// and re-enter it before returning the reacquired guard.
    pub(crate) fn wait_timeout<'a>(
        condvar: &Condvar,
        guard: OrderedMutexGuard<'a, T>,
        dur: Duration,
    ) -> LockResult<(OrderedMutexGuard<'a, T>, WaitTimeoutResult)> {
        let OrderedMutexGuard {
            guard: raw,
            _order,
            level,
        } = guard;
        drop(_order);
        let result = condvar.wait_timeout(raw, dur);
        let order = enter(level);
        match result {
            Ok((next, timeout)) => Ok((
                OrderedMutexGuard {
                    guard: next,
                    _order: order,
                    level,
                },
                timeout,
            )),
            Err(poisoned) => {
                let (next, timeout) = poisoned.into_inner();
                Err(PoisonError::new((
                    OrderedMutexGuard {
                        guard: next,
                        _order: order,
                        level,
                    },
                    timeout,
                )))
            }
        }
    }

    pub(crate) fn wait_while<'a, F>(
        condvar: &Condvar,
        guard: OrderedMutexGuard<'a, T>,
        condition: F,
    ) -> LockResult<OrderedMutexGuard<'a, T>>
    where
        F: FnMut(&mut T) -> bool,
    {
        let OrderedMutexGuard {
            guard: raw,
            _order,
            level,
        } = guard;
        drop(_order);
        let result = condvar.wait_while(raw, condition);
        let order = enter(level);
        match result {
            Ok(next) => Ok(OrderedMutexGuard {
                guard: next,
                _order: order,
                level,
            }),
            Err(poisoned) => Err(PoisonError::new(OrderedMutexGuard {
                guard: poisoned.into_inner(),
                _order: order,
                level,
            })),
        }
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
        let OrderedMutexGuard {
            guard: raw,
            _order,
            level,
        } = guard;
        drop(_order);
        let result = condvar.wait_timeout_while(raw, dur, condition);
        let order = enter(level);
        match result {
            Ok((next, timeout)) => Ok((
                OrderedMutexGuard {
                    guard: next,
                    _order: order,
                    level,
                },
                timeout,
            )),
            Err(poisoned) => {
                let (next, timeout) = poisoned.into_inner();
                Err(PoisonError::new((
                    OrderedMutexGuard {
                        guard: next,
                        _order: order,
                        level,
                    },
                    timeout,
                )))
            }
        }
    }
}

/// An `RwLock<T>` paired with a compile-time `LockLevel` so every blocking read
/// and write acquisition is checked against the canonical lock hierarchy.
pub(crate) struct OrderedRwLock<T> {
    level: LockLevel,
    inner: RwLock<T>,
}

pub(crate) struct OrderedRwLockReadGuard<'a, T> {
    // Release the underlying lock before popping the lock-order frame.
    guard: RwLockReadGuard<'a, T>,
    _order: Option<LockOrderGuard>,
}

pub(crate) struct OrderedRwLockWriteGuard<'a, T> {
    guard: RwLockWriteGuard<'a, T>,
    _order: LockOrderGuard,
}

impl<T> OrderedRwLock<T> {
    pub(crate) const fn new(level: LockLevel, value: T) -> Self {
        Self {
            level,
            inner: RwLock::new(value),
        }
    }

    pub(crate) fn read(&self) -> LockResult<OrderedRwLockReadGuard<'_, T>> {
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

    pub(crate) fn try_read(&self) -> TryLockResult<OrderedRwLockReadGuard<'_, T>> {
        match self.inner.try_read() {
            Ok(guard) => Ok(OrderedRwLockReadGuard {
                guard,
                _order: None,
            }),
            Err(TryLockError::WouldBlock) => Err(TryLockError::WouldBlock),
            Err(TryLockError::Poisoned(poisoned)) => Err(TryLockError::Poisoned(PoisonError::new(
                OrderedRwLockReadGuard {
                    guard: poisoned.into_inner(),
                    _order: None,
                },
            ))),
        }
    }

    pub(crate) fn write(&self) -> LockResult<OrderedRwLockWriteGuard<'_, T>> {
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
}
