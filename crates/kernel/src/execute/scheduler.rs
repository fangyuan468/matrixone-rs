//! Bound CPU use across sessions and hand off one owned morsel at a time.
use std::sync::{
    Condvar, Mutex, OnceLock,
    atomic::{AtomicBool, Ordering},
    mpsc::{Receiver, SyncSender, sync_channel},
};

use crate::types::{Result, check_cancel, storage};

pub(super) struct CpuPool {
    limit: usize,
    active: Mutex<usize>,
    available: Condvar,
    worker: AtomicBool,
}

impl CpuPool {
    fn new(limit: usize) -> Self {
        Self {
            limit,
            active: Mutex::new(0),
            available: Condvar::new(),
            worker: AtomicBool::new(false),
        }
    }

    pub(super) fn shared() -> &'static Self {
        static POOL: OnceLock<CpuPool> = OnceLock::new();
        POOL.get_or_init(|| {
            let available = std::thread::available_parallelism().map_or(1, |n| n.get());
            let requested = std::env::var("MORS_PARALLEL_WORKERS")
                .ok()
                .and_then(|value| value.parse::<usize>().ok())
                .unwrap_or(2);
            Self::new(available.min(requested).clamp(1, 2))
        })
    }

    fn acquire(&self, cancel: &AtomicBool) -> Result<CpuPermit<'_>> {
        let mut active = self.active.lock().unwrap_or_else(|err| err.into_inner());
        loop {
            check_cancel(cancel)?;
            if *active < self.limit {
                *active += 1;
                return Ok(CpuPermit { pool: self });
            }
            active = self
                .available
                .wait(active)
                .unwrap_or_else(|err| err.into_inner());
        }
    }

    pub(super) fn wake(&self) {
        let _lock = self.active.lock().unwrap_or_else(|err| err.into_inner());
        self.available.notify_all();
    }

    pub(super) fn run_ready<I: Send, O: Send, T>(
        &self,
        cancel: &AtomicBool,
        parallel: bool,
        mut run: impl FnMut(I) -> Result<O> + Send,
        produce: impl FnOnce(&mut Coordinator<'_>, Option<Worker<I, O>>) -> Result<T>,
    ) -> Result<T> {
        let mut coordinator = Coordinator {
            pool: self,
            cancel,
            permit: Some(self.acquire(cancel)?),
        };
        if !parallel || self.limit < 2 || self.worker.swap(true, Ordering::AcqRel) {
            return produce(&mut coordinator, None);
        }
        let _worker = WorkerSlot(&self.worker);
        std::thread::scope(|scope| {
            let (supply, next) = sync_channel(1);
            let (complete, results) = sync_channel(1);
            let task = std::thread::Builder::new()
                .name("mors-morsel".into())
                .spawn_scoped(scope, move || {
                    while let Ok(input) = next.recv() {
                        let result = self.acquire(cancel).and_then(|_permit| run(input));
                        if complete.send(result).is_err() || check_cancel(cancel).is_err() {
                            break;
                        }
                    }
                })
                .map_err(storage)?;
            let result = produce(
                &mut coordinator,
                Some(Worker {
                    supply,
                    results,
                    pending: false,
                }),
            );
            drop(coordinator);
            task.join().map_err(|_| storage("morsel worker panicked"))?;
            result
        })
    }
}

struct WorkerSlot<'a>(&'a AtomicBool);
impl Drop for WorkerSlot<'_> {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

struct CpuPermit<'a> {
    pool: &'a CpuPool,
}
impl Drop for CpuPermit<'_> {
    fn drop(&mut self) {
        let mut active = self
            .pool
            .active
            .lock()
            .unwrap_or_else(|err| err.into_inner());
        *active -= 1;
        self.pool.available.notify_all();
    }
}

pub(super) struct Coordinator<'a> {
    pool: &'a CpuPool,
    cancel: &'a AtomicBool,
    permit: Option<CpuPermit<'a>>,
}

pub(super) struct Worker<I, O> {
    supply: SyncSender<I>,
    results: Receiver<Result<O>>,
    pending: bool,
}

impl Coordinator<'_> {
    pub(super) fn without_cpu(&mut self, read: &mut dyn FnMut() -> Result<()>) -> Result<()> {
        drop(self.permit.take());
        read()?;
        self.permit = Some(self.pool.acquire(self.cancel)?);
        Ok(())
    }
}

impl<I, O> Worker<I, O> {
    pub(super) fn submit(&mut self, input: I, cancel: &AtomicBool) -> Result<()> {
        debug_assert!(!self.pending);
        if self.supply.try_send(input).is_err() {
            check_cancel(cancel)?;
            return Err(storage("morsel worker stopped"));
        }
        self.pending = true;
        Ok(())
    }

    pub(super) fn drain(&mut self, coordinator: &mut Coordinator<'_>) -> Result<Option<O>> {
        if !self.pending {
            return Ok(None);
        }
        self.pending = false;
        drop(coordinator.permit.take());
        let result = self
            .results
            .recv()
            .map_err(|_| storage("morsel worker stopped"));
        coordinator.permit = Some(coordinator.pool.acquire(coordinator.cancel)?);
        result?.map(Some)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Barrier;

    #[test]
    fn w4_p1b3_shared_permits_cancel_waiter() {
        let pool = CpuPool::new(2);
        let cancel = AtomicBool::new(false);
        let first = pool.acquire(&cancel).unwrap();
        let second = pool.acquire(&cancel).unwrap();
        let entering = Barrier::new(2);
        std::thread::scope(|scope| {
            let waiter = scope.spawn(|| {
                entering.wait();
                pool.acquire(&cancel).err().unwrap().code
            });
            entering.wait();
            cancel.store(true, Ordering::Release);
            pool.wake();
            assert_eq!(waiter.join().unwrap(), 1317);
        });
        drop((first, second));
        assert_eq!(*pool.active.lock().unwrap(), 0);
    }

    #[test]
    fn w4_p1b3_worker_order_failure_and_cleanup() {
        let pool = CpuPool::new(2);
        let cancel = AtomicBool::new(false);
        let work = |n| {
            if n == 2 {
                Err(storage("synthetic worker error"))
            } else {
                Ok(n * 10)
            }
        };
        let result = pool.run_ready(&cancel, true, work, |coordinator, worker| {
            let mut worker = worker.unwrap();
            worker.submit(1, &cancel)?;
            assert_eq!(worker.drain(coordinator)?, Some(10));
            worker.submit(2, &cancel)?;
            worker.drain(coordinator)
        });
        assert_eq!(
            result.unwrap_err().message,
            "storage failure: synthetic worker error"
        );
        assert!(!pool.worker.load(Ordering::Acquire));
        assert_eq!(*pool.active.lock().unwrap(), 0);

        pool.run_ready(&cancel, true, work, |_, worker| {
            let mut worker = worker.unwrap();
            worker.submit(3, &cancel)
        })
        .unwrap();
        assert!(!pool.worker.load(Ordering::Acquire));
        assert_eq!(*pool.active.lock().unwrap(), 0);
    }

    #[test]
    fn w4_p1b3_disconnected_submit_prefers_cancel_and_refunds() {
        let pool = CpuPool::new(2);
        let cancel = AtomicBool::new(false);
        for cancelled in [true, false] {
            cancel.store(false, Ordering::Release);
            let result =
                pool.run_ready(&cancel, true, Ok::<u8, crate::types::Error>, |_, worker| {
                    drop(worker);
                    let (supply, receiver) = sync_channel::<u8>(1);
                    let (_complete, results) = sync_channel::<Result<u8>>(1);
                    let barrier = Barrier::new(2);
                    std::thread::scope(|scope| {
                        let closing = scope.spawn(|| {
                            drop(receiver);
                            barrier.wait();
                        });
                        barrier.wait();
                        if cancelled {
                            cancel.store(true, Ordering::Release);
                        }
                        let mut disconnected = Worker {
                            supply,
                            results,
                            pending: false,
                        };
                        let result = disconnected.submit(1, &cancel);
                        closing.join().unwrap();
                        result
                    })
                });
            let error = result.unwrap_err();
            if cancelled {
                assert_eq!(error.code, 1317);
            } else {
                assert_eq!(error.message, "storage failure: morsel worker stopped");
            }
            assert!(!pool.worker.load(Ordering::Acquire));
            assert_eq!(*pool.active.lock().unwrap(), 0);
        }
    }

    #[test]
    fn w4_p1b3_directory_reads_release_permits_at_read_boundary() {
        use crate::batch::lease::Budget;
        use crate::engine::Engine;
        use crate::rocks::ReadableDatabase;
        use crate::storage::{
            View,
            column_engine_read::ScanSpec,
            column_layout::{SealBudget, try_auto_seal_table},
        };
        use std::time::Duration;

        let path = std::env::temp_dir().join(format!(
            "mors-b3-io-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let engine = Engine::open_column_candidate(&path).unwrap();
        engine.stop_column_maintenance_for_test();
        let mut session = engine.session();
        session
            .execute(
                "CREATE TABLE t (id INT PRIMARY KEY, amount DECIMAL(10,2))",
                &[],
                false,
            )
            .unwrap();
        session
            .execute("INSERT INTO t VALUES (1, 2.00)", &[], false)
            .unwrap();
        let db = engine.test_db();
        let snapshot = db.begin_read().unwrap();
        let view = View::Read(&snapshot, 0, None);
        let access = view.column_access();
        let schema = view.schema("default.t").unwrap();
        drop(access);
        drop(snapshot);
        assert!(
            try_auto_seal_table(
                db,
                0,
                schema.id.unwrap(),
                &schema.primary,
                1,
                16 * 1024 * 1024,
                SealBudget {
                    max_rows: 1,
                    max_bytes: 16 * 1024 * 1024,
                    max_blocks: 1
                }
            )
            .unwrap()
            .is_some()
        );

        for yielding in [false, true] {
            let pool = CpuPool::new(2);
            let cancel = AtomicBool::new(false);
            let gate = (Mutex::new(false), Condvar::new());
            let (entered_tx, entered_rx) = std::sync::mpsc::channel();
            let (third_tx, third_rx) = std::sync::mpsc::channel();
            std::thread::scope(|scope| {
                for _ in 0..2 {
                    let entered = entered_tx.clone();
                    let pool = &pool;
                    let cancel = &cancel;
                    let gate = &gate;
                    scope.spawn(move || {
                        let snapshot = db.begin_read().unwrap();
                        let view = View::Read(&snapshot, 0, None);
                        let budget = Budget::new(8 * 1024 * 1024);
                        pool.run_ready(
                            cancel,
                            false,
                            Ok::<u8, crate::types::Error>,
                            |coordinator, _| {
                                let coordinator = std::cell::RefCell::new(coordinator);
                                let first = std::cell::Cell::new(true);
                                let io = |read: &mut dyn FnMut() -> Result<()>| {
                                    let mut controlled = || {
                                        if first.replace(false) {
                                            assert!(
                                                budget.used() > 0,
                                                "cold read must retain its reservations"
                                            );
                                            entered.send(()).unwrap();
                                            let (lock, ready) = gate;
                                            let mut released = lock.lock().unwrap();
                                            while !*released {
                                                released = ready.wait(released).unwrap();
                                            }
                                        }
                                        read()
                                    };
                                    if yielding {
                                        coordinator.borrow_mut().without_cpu(&mut controlled)
                                    } else {
                                        controlled()
                                    }
                                };
                                view.with_scan(
                                    "default.t",
                                    &ScanSpec::default(),
                                    &budget,
                                    cancel,
                                    |source| {
                                        source.for_each_morsel_with_io(cancel, Some(&io), |_, _| {
                                            Ok(false)
                                        })
                                    },
                                )
                            },
                        )
                        .unwrap();
                        assert_eq!(budget.used(), 0);
                    });
                }
                let first = entered_rx.recv_timeout(Duration::from_secs(30));
                let second = entered_rx.recv_timeout(Duration::from_secs(30));
                if first.is_ok() && second.is_ok() {
                    let pool = &pool;
                    let cancel = &cancel;
                    scope.spawn(move || {
                        let permit = pool.acquire(cancel).unwrap();
                        third_tx.send(()).unwrap();
                        drop(permit);
                    });
                    let third = third_rx.recv_timeout(Duration::from_secs(2));
                    let (lock, ready) = &gate;
                    *lock.lock().unwrap() = true;
                    ready.notify_all();
                    assert_eq!(third.is_ok(), yielding);
                } else {
                    let (lock, ready) = &gate;
                    *lock.lock().unwrap() = true;
                    ready.notify_all();
                    panic!("both scans did not reach the directory read boundary");
                }
            });
            assert_eq!(*pool.active.lock().unwrap(), 0);
        }

        for during_init in [false, true] {
            let pool = CpuPool::new(2);
            let cancel = AtomicBool::new(false);
            let budget = Budget::new(8 * 1024 * 1024);
            let snapshot = db.begin_read().unwrap();
            let view = View::Read(&snapshot, 0, None);
            let result = pool.run_ready(
                &cancel,
                false,
                Ok::<u8, crate::types::Error>,
                |coordinator, _| {
                    let coordinator = std::cell::RefCell::new(coordinator);
                    let io = |read: &mut dyn FnMut() -> Result<()>| {
                        coordinator.borrow_mut().without_cpu(&mut || {
                            read()?;
                            cancel.store(true, Ordering::Release);
                            Ok(())
                        })
                    };
                    view.with_scan_with_io(
                        "default.t",
                        &ScanSpec::default(),
                        &budget,
                        &cancel,
                        during_init.then_some(&io as &crate::rocks::ScanIo<'_>),
                        |source| {
                            source.for_each_morsel_with_io(&cancel, Some(&io), |_, _| Ok(false))
                        },
                    )
                },
            );
            assert_eq!(result.unwrap_err().code, 1317);
            assert_eq!(budget.used(), 0);
            assert_eq!(*pool.active.lock().unwrap(), 0);
        }
    }

    #[test]
    fn w4_p1b3_io_error_and_cancel_refund_permit() {
        let pool = CpuPool::new(2);
        let cancel = AtomicBool::new(false);
        let error = pool
            .run_ready(
                &cancel,
                false,
                Ok::<u8, crate::types::Error>,
                |coordinator, _| {
                    coordinator.without_cpu(&mut || Err(storage("synthetic read failure")))
                },
            )
            .unwrap_err();
        assert_eq!(error.message, "storage failure: synthetic read failure");
        assert_eq!(*pool.active.lock().unwrap(), 0);
        let error = pool
            .run_ready(
                &cancel,
                false,
                Ok::<u8, crate::types::Error>,
                |coordinator, _| {
                    coordinator.without_cpu(&mut || {
                        cancel.store(true, Ordering::Release);
                        Ok(())
                    })
                },
            )
            .unwrap_err();
        assert_eq!(error.code, 1317);
        assert_eq!(*pool.active.lock().unwrap(), 0);
    }
}
