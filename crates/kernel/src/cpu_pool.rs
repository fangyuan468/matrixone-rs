//! Process-wide CPU worker permit pool shared by execution and column storage.
use std::collections::VecDeque;
use std::sync::{
    Condvar, Mutex, OnceLock,
    atomic::{AtomicBool, Ordering},
};

use crate::types::{Result, check_cancel, storage};

const DEFAULT_PARALLEL_WORKERS: usize = 2;

pub(crate) fn effective_worker_limit() -> usize {
    let available = std::thread::available_parallelism().map_or(1, |n| n.get());
    configured_worker_limit(
        available,
        std::env::var("MORS_PARALLEL_WORKERS").ok().as_deref(),
    )
}

pub(crate) fn configured_worker_limit(available: usize, configured: Option<&str>) -> usize {
    let available = available.max(1);
    let requested = configured
        .and_then(|value| value.parse::<usize>().ok())
        .unwrap_or(DEFAULT_PARALLEL_WORKERS);
    available.min(requested).max(1)
}

pub(crate) struct CpuPool {
    limit: usize,
    pub(crate) active: Mutex<usize>,
    pub(crate) waiters: Mutex<VecDeque<u64>>,
    next_waiter: std::sync::atomic::AtomicU64,
    available: Condvar,
    #[cfg(test)]
    wait_count: std::sync::atomic::AtomicU64,
    #[cfg(test)]
    wait_nanos: std::sync::atomic::AtomicU64,
    #[cfg(test)]
    max_active: std::sync::atomic::AtomicUsize,
}

impl CpuPool {
    pub(crate) fn new(limit: usize) -> Self {
        Self {
            limit,
            active: Mutex::new(0),
            waiters: Mutex::new(VecDeque::new()),
            next_waiter: std::sync::atomic::AtomicU64::new(0),
            available: Condvar::new(),
            #[cfg(test)]
            wait_count: std::sync::atomic::AtomicU64::new(0),
            #[cfg(test)]
            wait_nanos: std::sync::atomic::AtomicU64::new(0),
            #[cfg(test)]
            max_active: std::sync::atomic::AtomicUsize::new(0),
        }
    }

    pub(crate) fn shared() -> &'static Self {
        static POOL: OnceLock<CpuPool> = OnceLock::new();
        POOL.get_or_init(|| Self::new(effective_worker_limit()))
    }

    pub(crate) fn limit(&self) -> usize {
        self.limit
    }

    #[cfg(test)]
    pub(crate) fn active_for_test(&self) -> usize {
        *self.active.lock().unwrap_or_else(|err| err.into_inner())
    }

    #[cfg(test)]
    pub(crate) fn wait_stats_for_test(&self) -> (u64, u64) {
        (
            self.wait_count.load(Ordering::Relaxed),
            self.wait_nanos.load(Ordering::Relaxed),
        )
    }

    #[cfg(test)]
    pub(crate) fn reset_max_active_for_test(&self) {
        self.max_active.store(0, Ordering::Relaxed);
    }

    #[cfg(test)]
    pub(crate) fn max_active_for_test(&self) -> usize {
        self.max_active.load(Ordering::Relaxed)
    }

    pub(crate) fn with_permit<T>(
        &self,
        cancel: &AtomicBool,
        run: impl FnOnce() -> Result<T>,
    ) -> Result<T> {
        let _permit = self.acquire(cancel)?;
        run()
    }

    pub(crate) fn acquire(&self, cancel: &AtomicBool) -> Result<CpuPermit<'_>> {
        self.acquire_with_stop(cancel, None)
    }

    pub(crate) fn acquire_with_stop(
        &self,
        cancel: &AtomicBool,
        stop: Option<&AtomicBool>,
    ) -> Result<CpuPermit<'_>> {
        check_cancel(cancel)?;
        if stop.is_some_and(|stop| stop.load(Ordering::Acquire)) {
            return Err(storage("morsel worker stopped"));
        }
        let mut active = self.active.lock().unwrap_or_else(|err| err.into_inner());
        let ticket = self.next_waiter.fetch_add(1, Ordering::Relaxed);
        #[cfg(test)]
        let queued_at = std::time::Instant::now();
        #[cfg(test)]
        let mut waited = false;
        self.waiters
            .lock()
            .unwrap_or_else(|err| err.into_inner())
            .push_back(ticket);
        loop {
            if cancel.load(Ordering::Acquire) {
                self.remove_waiter(ticket);
                self.available.notify_all();
                #[cfg(test)]
                if waited {
                    self.wait_nanos
                        .fetch_add(queued_at.elapsed().as_nanos() as u64, Ordering::Relaxed);
                }
                return Err(check_cancel(cancel).unwrap_err());
            }
            if stop.is_some_and(|stop| stop.load(Ordering::Acquire)) {
                self.remove_waiter(ticket);
                self.available.notify_all();
                #[cfg(test)]
                if waited {
                    self.wait_nanos
                        .fetch_add(queued_at.elapsed().as_nanos() as u64, Ordering::Relaxed);
                }
                return Err(storage("morsel worker stopped"));
            }
            let first = self
                .waiters
                .lock()
                .unwrap_or_else(|err| err.into_inner())
                .front()
                .copied()
                == Some(ticket);
            if *active < self.limit && first {
                self.waiters
                    .lock()
                    .unwrap_or_else(|err| err.into_inner())
                    .pop_front();
                *active += 1;
                #[cfg(test)]
                self.max_active.fetch_max(*active, Ordering::Relaxed);
                #[cfg(test)]
                if waited {
                    self.wait_nanos
                        .fetch_add(queued_at.elapsed().as_nanos() as u64, Ordering::Relaxed);
                }
                return Ok(CpuPermit { pool: self });
            }
            #[cfg(test)]
            {
                waited = true;
                self.wait_count.fetch_add(1, Ordering::Relaxed);
            }
            active = self
                .available
                .wait(active)
                .unwrap_or_else(|err| err.into_inner());
        }
    }

    fn remove_waiter(&self, ticket: u64) {
        let mut waiters = self.waiters.lock().unwrap_or_else(|err| err.into_inner());
        if let Some(index) = waiters.iter().position(|queued| *queued == ticket) {
            waiters.remove(index);
        }
    }

    pub(crate) fn wake(&self) {
        let _lock = self.active.lock().unwrap_or_else(|err| err.into_inner());
        self.available.notify_all();
    }

    pub(crate) fn has_idle_worker(&self) -> bool {
        self.limit >= 2
    }
}

pub(crate) struct CpuPermit<'a> {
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
