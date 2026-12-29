//! Debug-only thread-local lock hierarchy verifier to catch ABBA lock-order
//! inversions during tests without adding release-mode overhead.
//!
//! Canonical acquisition order (strictly ascending when nested on one thread):
//!   WriteGate(1) -> RocksCommit(2) -> RocksWriting(3) -> VisibilityGate(4)
//!   -> VisibilityReaderGate(5) -> ColumnProtection(6)

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum LockLevel {
    WriteGate = 1,
    RocksCommit = 2,
    RocksWriting = 3,
    VisibilityGate = 4,
    VisibilityReaderGate = 5,
    ColumnProtection = 6,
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ascending_lock_order_is_permitted() {
        let _g1 = enter(LockLevel::WriteGate);
        let _g2 = enter(LockLevel::RocksCommit);
        let _g3 = enter(LockLevel::RocksWriting);
        let _g4 = enter(LockLevel::VisibilityGate);
        let _g5 = enter(LockLevel::VisibilityReaderGate);
        let _g6 = enter(LockLevel::ColumnProtection);
    }

    #[test]
    #[cfg(debug_assertions)]
    #[should_panic(expected = "lock order violation")]
    fn descending_lock_order_panics_in_debug() {
        let _outer = enter(LockLevel::ColumnProtection);
        let _inner = enter(LockLevel::WriteGate);
    }
}
