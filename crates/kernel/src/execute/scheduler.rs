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

impl<I, O> Worker<I, O> {
    pub(super) fn submit(&mut self, input: I) -> Result<()> {
        debug_assert!(!self.pending);
        self.supply
            .try_send(input)
            .map_err(|_| storage("morsel worker stopped"))?;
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
            worker.submit(1)?;
            assert_eq!(worker.drain(coordinator)?, Some(10));
            worker.submit(2)?;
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
            worker.submit(3)
        })
        .unwrap();
        assert!(!pool.worker.load(Ordering::Acquire));
        assert_eq!(*pool.active.lock().unwrap(), 0);
    }
}
