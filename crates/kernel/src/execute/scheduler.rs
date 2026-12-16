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

    #[cfg(test)]
    pub(super) fn active_for_test(&self) -> usize {
        *self.active.lock().unwrap_or_else(|err| err.into_inner())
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

    pub(super) fn has_idle_worker(&self) -> bool {
        self.limit >= 2 && !self.worker.load(Ordering::Acquire)
    }

    /// A raw correlated subquery can invoke another column plan on the
    /// producer thread. It runs synchronously under the producer's permit.
    pub(super) fn run_nested<T>(
        &self,
        cancel: &AtomicBool,
        produce: impl FnOnce(&mut Coordinator<'_>) -> Result<T>,
    ) -> Result<T> {
        check_cancel(cancel)?;
        produce(&mut Coordinator {
            pool: self,
            cancel,
            permit: None,
        })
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
        if parallel {
            coordinator.with_worker(|input, _| run(input), produce)
        } else {
            produce(&mut coordinator, None)
        }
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
    pub(super) fn with_worker<I: Send, O: Send, T>(
        &mut self,
        mut run: impl FnMut(I, &mut Coordinator<'_>) -> Result<O> + Send,
        produce: impl FnOnce(&mut Coordinator<'_>, Option<Worker<I, O>>) -> Result<T>,
    ) -> Result<T> {
        let (pool, cancel) = (self.pool, self.cancel);
        if self.permit.is_none() || pool.limit < 2 || pool.worker.swap(true, Ordering::AcqRel) {
            return produce(self, None);
        }
        let _worker = WorkerSlot(&pool.worker);
        std::thread::scope(|scope| {
            let (supply, next) = sync_channel(1);
            let (complete, results) = sync_channel(1);
            let task = std::thread::Builder::new()
                .name("mors-morsel".into())
                .spawn_scoped(scope, move || {
                    while let Ok(input) = next.recv() {
                        let result = pool.acquire(cancel).and_then(|permit| {
                            run(
                                input,
                                &mut Coordinator {
                                    pool,
                                    cancel,
                                    permit: Some(permit),
                                },
                            )
                        });
                        if complete.send(result).is_err() || check_cancel(cancel).is_err() {
                            break;
                        }
                    }
                })
                .map_err(storage)?;
            let result = produce(
                self,
                Some(Worker {
                    supply,
                    results,
                    pending: false,
                }),
            );
            // A stopped producer may leave a read in flight. Let it reacquire
            // CPU and release its snapshot borrow before returning.
            drop(self.permit.take());
            task.join().map_err(|_| storage("morsel worker panicked"))?;
            result
        })
    }

    pub(super) fn receive<T>(&mut self, receiver: &Receiver<T>) -> Result<Option<T>> {
        drop(self.permit.take());
        let item = receiver.recv().ok();
        check_cancel(self.cancel)?;
        self.permit = Some(self.pool.acquire(self.cancel)?);
        Ok(item)
    }

    pub(super) fn pause<T>(&mut self, wait: impl FnOnce() -> Result<T>) -> Result<T> {
        check_cancel(self.cancel)?;
        if self.permit.is_none() {
            return wait();
        }
        drop(self.permit.take());
        let result = wait()?;
        self.permit = Some(self.pool.acquire(self.cancel)?);
        Ok(result)
    }

    pub(super) fn without_cpu(&mut self, read: &mut dyn FnMut() -> Result<()>) -> Result<()> {
        self.pause(read)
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
        check_cancel(coordinator.cancel)?;
        let output = result??;
        coordinator.permit = Some(coordinator.pool.acquire(coordinator.cancel)?);
        Ok(Some(output))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Barrier;

    #[test]
    fn w4_p1b3_missing_object_error_does_not_wait_for_cache_or_cpu() {
        use crate::storage::{
            column_format::encode_column,
            column_objects::{ColumnObjects, with_cache_lock_for_test},
        };
        use crate::types::{Cell, Kind};
        use std::time::Duration;
        let path = std::env::temp_dir().join(format!(
            "mors-r3-missing-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        std::fs::create_dir_all(&path).unwrap();
        let objects = ColumnObjects::open(&path).unwrap();
        let payload = encode_column(&Kind::Int, 7, &[Cell::Int(12)])
            .unwrap()
            .bytes;
        let mut range = objects
            .persist(31, &[(9, 2, &payload)], 4096)
            .unwrap()
            .remove(0);
        range.object_id = 32;
        let pool = CpuPool::new(2);
        let cancel = AtomicBool::new(false);
        let (entered_tx, entered_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let (done_tx, done_rx) = std::sync::mpsc::channel();
        std::thread::scope(|scope| {
            let pool_ref = &pool;
            let cancel_ref = &cancel;
            let objects_ref = &objects;
            let range_ref = &range;
            scope.spawn(move || {
                let result = pool_ref.run_ready(
                    cancel_ref,
                    false,
                    Ok::<u8, crate::types::Error>,
                    |coordinator, _| {
                        let cell = std::cell::RefCell::new(coordinator);
                        let calls = std::cell::Cell::new(0);
                        let gate = |read: &mut dyn FnMut() -> Result<()>| {
                            cell.borrow_mut().without_cpu(&mut || {
                                if calls.replace(calls.get() + 1) == 0 {
                                    entered_tx.send(()).unwrap();
                                    release_rx.recv().unwrap();
                                }
                                read()
                            })
                        };
                        Ok(objects_ref
                            .read_with_io(range_ref, 4096, Some(&gate))
                            .unwrap_err()
                            .kind())
                    },
                );
                done_tx.send(result).unwrap();
            });
            entered_rx.recv_timeout(Duration::from_secs(30)).unwrap();
            let first = pool.acquire(&cancel).unwrap();
            let second = pool.acquire(&cancel).unwrap();
            let result = with_cache_lock_for_test(|| {
                release_tx.send(()).unwrap();
                done_rx.recv_timeout(Duration::from_secs(2))
            });
            drop((first, second));
            assert_eq!(
                result
                    .expect("missing object waited for cache or CPU")
                    .unwrap(),
                std::io::ErrorKind::NotFound
            );
        });
        assert_eq!(*pool.active.lock().unwrap(), 0);
        std::fs::remove_dir_all(path).unwrap();
    }

    #[test]
    fn w4_p1b3_earlier_worker_error_does_not_wait_for_cpu() {
        use crate::batch::lease::Budget;
        use std::time::Duration;
        let pool = CpuPool::new(2);
        let cancel = AtomicBool::new(false);
        let parent = Budget::new(1024);
        let budget = Budget::with_parent(1024, &parent);
        let (worked_tx, worked_rx) = std::sync::mpsc::channel();
        let (entered_tx, entered_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let (done_tx, done_rx) = std::sync::mpsc::channel();
        std::thread::scope(|scope| {
            let pool_ref = &pool;
            let cancel_ref = &cancel;
            let budget_ref = &budget;
            scope.spawn(move || {
                let result = pool_ref.run_ready(
                    cancel_ref,
                    true,
                    |ticket: crate::batch::lease::Reservation| {
                        drop(ticket);
                        worked_tx.send(()).unwrap();
                        Err::<u8, _>(crate::types::Error::resource("earlier worker budget error"))
                    },
                    |coordinator, worker| {
                        let mut worker = worker.unwrap();
                        worker.submit(budget_ref.reserve(100)?, cancel_ref)?;
                        let cell = std::cell::RefCell::new(coordinator);
                        let gate = |read: &mut dyn FnMut() -> Result<()>| {
                            cell.borrow_mut().without_cpu(read)
                        };
                        let scan = crate::rocks::scan_io(Some(&gate), || {
                            worked_rx.recv().unwrap();
                            entered_tx.send(()).unwrap();
                            release_rx.recv().unwrap();
                            Err::<(), _>(std::io::Error::other("later native error"))
                        })
                        .map_err(crate::rocks::scan_read_error);
                        worker.drain(&mut cell.borrow_mut())?;
                        scan
                    },
                );
                done_tx.send(result).unwrap();
            });
            entered_rx.recv_timeout(Duration::from_secs(30)).unwrap();
            let first = pool.acquire(&cancel).unwrap();
            let second = pool.acquire(&cancel).unwrap();
            release_tx.send(()).unwrap();
            let result = done_rx.recv_timeout(Duration::from_secs(2));
            drop((first, second));
            let error = result.expect("worker error waited for CPU").unwrap_err();
            assert_eq!(error.code, 1037);
            assert!(error.message.contains("earlier worker budget error"));
        });
        assert_eq!(parent.used(), 0);
        assert!(!pool.worker.load(Ordering::Acquire));
        assert_eq!(*pool.active.lock().unwrap(), 0);
    }

    #[test]
    fn w4_p1b3_disconnected_drain_prefers_cancel_without_cpu() {
        use std::time::Duration;
        let pool = CpuPool::new(2);
        let cancel = AtomicBool::new(false);
        let first = pool.acquire(&cancel).unwrap();
        let second = pool.acquire(&cancel).unwrap();
        let (done_tx, done_rx) = std::sync::mpsc::channel();
        std::thread::scope(|scope| {
            scope.spawn(|| {
                let (supply, _next) = sync_channel::<()>(1);
                let (complete, results) = sync_channel::<Result<()>>(1);
                drop(complete);
                let mut worker = Worker {
                    supply,
                    results,
                    pending: true,
                };
                let mut coordinator = Coordinator {
                    pool: &pool,
                    cancel: &cancel,
                    permit: None,
                };
                let error = worker.drain(&mut coordinator).unwrap_err();
                cancel.store(true, Ordering::Release);
                worker.pending = true;
                let cancelled = worker.drain(&mut coordinator).unwrap_err();
                done_tx.send((error, cancelled)).unwrap();
            });
            let result = done_rx.recv_timeout(Duration::from_secs(2));
            drop((first, second));
            let (error, cancelled) = result.expect("disconnected drain waited for CPU");
            assert!(error.message.contains("morsel worker stopped"));
            assert_eq!(cancelled.code, 1317);
        });
        assert_eq!(*pool.active.lock().unwrap(), 0);
    }

    #[test]
    fn w4_p1b3_native_read_error_does_not_wait_for_cpu() {
        use std::time::Duration;
        let pool = CpuPool::new(2);
        let cancel = AtomicBool::new(false);
        let (entered_tx, entered_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let (done_tx, done_rx) = std::sync::mpsc::channel();
        std::thread::scope(|scope| {
            let pool_ref = &pool;
            let cancel_ref = &cancel;
            scope.spawn(move || {
                let result = pool_ref.run_ready(
                    cancel_ref,
                    false,
                    Ok::<u8, crate::types::Error>,
                    |coordinator, _| {
                        let cell = std::cell::RefCell::new(coordinator);
                        let gate = |read: &mut dyn FnMut() -> Result<()>| {
                            cell.borrow_mut().without_cpu(read)
                        };
                        crate::rocks::scan_io(Some(&gate), || {
                            entered_tx.send(()).unwrap();
                            release_rx.recv().unwrap();
                            Err::<(), _>(std::io::Error::new(
                                std::io::ErrorKind::NotFound,
                                "synthetic native read",
                            ))
                        })
                        .map_err(crate::rocks::scan_read_error)
                    },
                );
                done_tx.send(result).unwrap();
            });
            entered_rx.recv_timeout(Duration::from_secs(30)).unwrap();
            let first = pool.acquire(&cancel).unwrap();
            let second = pool.acquire(&cancel).unwrap();
            release_tx.send(()).unwrap();
            let result = done_rx.recv_timeout(Duration::from_secs(2));
            drop((first, second));
            let error = result.expect("native failure waited for CPU").unwrap_err();
            assert!(error.message.contains("synthetic native read"));
        });
        assert_eq!(*pool.active.lock().unwrap(), 0);
    }

    #[test]
    fn w4_p1b3_object_cache_releases_lock_before_cpu_reacquisition() {
        use crate::storage::{column_format::encode_column, column_objects::ColumnObjects};
        use crate::types::{Cell, Kind};
        use std::time::Duration;
        let path = std::env::temp_dir().join(format!(
            "mors-r2-cache-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        std::fs::create_dir_all(&path).unwrap();
        let objects = ColumnObjects::open(&path).unwrap();
        let payload = encode_column(&Kind::Int, 7, &[Cell::Int(12)])
            .unwrap()
            .bytes;
        let ranges = objects.persist(31, &[(9, 2, &payload)], 4096).unwrap();
        assert_eq!(objects.read(&ranges[0], 4096).unwrap(), payload);
        let pool = CpuPool::new(2);
        let cancel = AtomicBool::new(false);
        let (entered_tx, entered_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let (read_tx, read_rx) = std::sync::mpsc::channel();
        std::thread::scope(|scope| {
            let pool_ref = &pool;
            let cancel_ref = &cancel;
            let objects_ref = &objects;
            let range = &ranges[0];
            scope.spawn(move || {
                pool_ref
                    .run_ready(
                        cancel_ref,
                        false,
                        Ok::<u8, crate::types::Error>,
                        |coordinator, _| {
                            let cell = std::cell::RefCell::new(coordinator);
                            let calls = std::cell::Cell::new(0);
                            let gate = |read: &mut dyn FnMut() -> Result<()>| {
                                cell.borrow_mut().without_cpu(&mut || {
                                    read()?;
                                    calls.set(calls.get() + 1);
                                    if calls.get() == 2 {
                                        entered_tx.send(()).unwrap();
                                        release_rx.recv().unwrap();
                                    }
                                    Ok(())
                                })
                            };
                            objects_ref
                                .read_with_io(range, 4096, Some(&gate))
                                .map_err(crate::rocks::scan_read_error)
                        },
                    )
                    .unwrap();
            });
            entered_rx.recv_timeout(Duration::from_secs(30)).unwrap();
            let first = pool.acquire(&cancel).unwrap();
            let second = pool.acquire(&cancel).unwrap();
            release_tx.send(()).unwrap();
            let objects_ref = &objects;
            let range = &ranges[0];
            scope.spawn(move || read_tx.send(objects_ref.read(range, 4096)).unwrap());
            let result = read_rx.recv_timeout(Duration::from_secs(2));
            drop((first, second));
            assert!(
                result
                    .expect("noncooperative reader blocked on cache lock")
                    .is_ok()
            );
        });
        assert_eq!(*pool.active.lock().unwrap(), 0);
        std::fs::remove_dir_all(path).unwrap();
    }

    #[test]
    fn w4_p1b3_cancelled_object_read_does_not_wait_for_cache_cleanup() {
        use crate::storage::{
            column_format::encode_column,
            column_objects::{ColumnObjects, with_cache_lock_for_test},
        };
        use crate::types::{Cell, Kind};
        use std::time::Duration;
        let path = std::env::temp_dir().join(format!(
            "mors-r2-cancel-cache-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        std::fs::create_dir_all(&path).unwrap();
        let objects = ColumnObjects::open(&path).unwrap();
        let payload = encode_column(&Kind::Int, 7, &[Cell::Int(12)])
            .unwrap()
            .bytes;
        let ranges = objects.persist(31, &[(9, 2, &payload)], 4096).unwrap();
        let pool = CpuPool::new(2);
        let cancel = AtomicBool::new(false);
        let (entered_tx, entered_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let (done_tx, done_rx) = std::sync::mpsc::channel();
        std::thread::scope(|scope| {
            let pool_ref = &pool;
            let cancel_ref = &cancel;
            let objects_ref = &objects;
            let range = &ranges[0];
            scope.spawn(move || {
                let result = pool_ref.run_ready(
                    cancel_ref,
                    false,
                    Ok::<u8, crate::types::Error>,
                    |coordinator, _| {
                        let cell = std::cell::RefCell::new(coordinator);
                        let gate = |read: &mut dyn FnMut() -> Result<()>| {
                            cell.borrow_mut().without_cpu(&mut || {
                                read()?;
                                entered_tx.send(()).unwrap();
                                release_rx.recv().unwrap();
                                Ok(())
                            })
                        };
                        objects_ref
                            .read_with_io(range, 4096, Some(&gate))
                            .map_err(crate::rocks::scan_read_error)
                    },
                );
                done_tx.send(result).unwrap();
            });
            entered_rx.recv_timeout(Duration::from_secs(30)).unwrap();
            let first = pool.acquire(&cancel).unwrap();
            let second = pool.acquire(&cancel).unwrap();
            with_cache_lock_for_test(|| {
                cancel.store(true, Ordering::Release);
                pool.wake();
                release_tx.send(()).unwrap();
                let result = done_rx.recv_timeout(Duration::from_secs(2));
                assert_eq!(
                    result
                        .expect("cancelled read waited for cache lock")
                        .unwrap_err()
                        .code,
                    1317
                );
            });
            drop((first, second));
        });
        assert_eq!(*pool.active.lock().unwrap(), 0);
        std::fs::remove_dir_all(path).unwrap();
    }

    #[test]
    fn w4_p1b3_worker_inflight_failure_and_cancellation_refund_shared_budget() {
        use crate::batch::lease::Budget;
        let pool = CpuPool::new(2);
        let cancel = AtomicBool::new(false);
        let parent = Budget::new(1024);
        let budget = Budget::with_parent(1024, &parent);
        let result = pool.run_ready(
            &cancel,
            true,
            |ticket: crate::batch::lease::Reservation| {
                drop(ticket);
                Err::<u8, _>(storage("earlier worker error"))
            },
            |coordinator, worker| {
                let mut worker = worker.unwrap();
                worker.submit(budget.reserve(100)?, &cancel)?;
                let cell = std::cell::RefCell::new(coordinator);
                let gate =
                    |read: &mut dyn FnMut() -> Result<()>| cell.borrow_mut().without_cpu(read);
                let scan = crate::rocks::scan_io(Some(&gate), || {
                    Err::<(), _>(std::io::Error::other("later read error"))
                })
                .map_err(crate::rocks::scan_read_error);
                worker.drain(&mut cell.borrow_mut())?;
                scan
            },
        );
        assert!(result.unwrap_err().message.contains("earlier worker error"));
        assert_eq!(parent.used(), 0);
        assert!(!pool.worker.load(Ordering::Acquire));
        assert_eq!(*pool.active.lock().unwrap(), 0);
        let result = pool.run_ready(
            &cancel,
            true,
            |ticket: crate::batch::lease::Reservation| {
                drop(ticket);
                Ok::<u8, crate::types::Error>(1)
            },
            |coordinator, worker| {
                let mut worker = worker.unwrap();
                worker.submit(budget.reserve(100)?, &cancel)?;
                cancel.store(true, Ordering::Release);
                pool.wake();
                worker.drain(coordinator)?;
                Ok(())
            },
        );
        assert_eq!(result.unwrap_err().code, 1317);
        assert_eq!(parent.used(), 0);
        assert!(!pool.worker.load(Ordering::Acquire));
        assert_eq!(*pool.active.lock().unwrap(), 0);
    }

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
        let engine = Engine::open(&path).unwrap();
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
