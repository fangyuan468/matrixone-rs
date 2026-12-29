//! Process-wide CPU worker permit pool shared by execution and column storage.
use std::collections::VecDeque;
use std::sync::{
    Condvar, OnceLock,
    atomic::{AtomicBool, AtomicUsize, Ordering},
};

use crate::lock_order::{LockLevel, OrderedMutex};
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

#[derive(Default)]
struct Admission {
    active: usize,
    queue: VecDeque<u64>,
    next: u64,
}

pub(crate) struct CpuPool {
    limit: usize,
    workers: once_cell::sync::OnceCell<rayon_core::ThreadPool>,
    idle: AtomicUsize,
    admission: OrderedMutex<Admission>,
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
            workers: once_cell::sync::OnceCell::new(),
            idle: AtomicUsize::new(limit),
            admission: OrderedMutex::new(LockLevel::CpuAdmission, Admission::default()),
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
        self.admission
            .lock()
            .unwrap_or_else(|err| err.into_inner())
            .active
    }

    #[cfg(test)]
    pub(crate) fn waiting_for_test(&self) -> usize {
        self.admission
            .lock()
            .unwrap_or_else(|err| err.into_inner())
            .queue
            .len()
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
        let mut state = self.admission.lock().unwrap_or_else(|err| err.into_inner());
        let ticket = state.next;
        state.next = ticket.wrapping_add(1);
        state.queue.push_back(ticket);
        #[cfg(test)]
        let queued_at = std::time::Instant::now();
        #[cfg(test)]
        let mut waited = false;
        let result = loop {
            if let Err(error) = check_cancel(cancel) {
                break Err(error);
            }
            if stop.is_some_and(|stop| stop.load(Ordering::Acquire)) {
                break Err(storage("morsel worker stopped"));
            }
            if state.active < self.limit && state.queue.front() == Some(&ticket) {
                state.queue.pop_front();
                state.active += 1;
                // When several permits return together, the next ticket may
                // already have woken and gone back to sleep behind this one.
                if state.active < self.limit && !state.queue.is_empty() {
                    self.available.notify_all();
                }
                #[cfg(test)]
                self.max_active.fetch_max(state.active, Ordering::Relaxed);
                break Ok(CpuPermit { pool: self });
            }
            #[cfg(test)]
            {
                waited = true;
                self.wait_count.fetch_add(1, Ordering::Relaxed);
            }
            state =
                OrderedMutex::wait(&self.available, state).unwrap_or_else(|err| err.into_inner());
        };
        if result.is_err() {
            state.queue.retain(|queued| *queued != ticket);
            self.available.notify_all();
        }
        #[cfg(test)]
        if waited {
            self.wait_nanos
                .fetch_add(queued_at.elapsed().as_nanos() as u64, Ordering::Relaxed);
        }
        result
    }

    pub(crate) fn wake(&self) {
        let _lock = self.admission.lock().unwrap_or_else(|err| err.into_inner());
        self.available.notify_all();
    }

    pub(crate) fn has_idle_worker(&self) -> bool {
        self.limit >= 2 && self.idle.load(Ordering::Relaxed) != 0
    }

    /// Claim the entire team before scheduling any blocking work. Never wait
    /// for another query's team while holding CPU, snapshot or channel state.
    pub(crate) fn try_workers(&self, count: usize) -> Result<Option<WorkerLease<'_>>> {
        if count == 0 || count > self.limit {
            return Ok(None);
        }
        let threads = self.workers.get_or_try_init(|| {
            rayon_core::ThreadPoolBuilder::new()
                .num_threads(self.limit)
                .thread_name(|i| format!("mors-morsel-{i}"))
                .build()
                .map_err(storage)
        })?;
        if self
            .idle
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |idle| {
                idle.checked_sub(count)
            })
            .is_err()
        {
            return Ok(None);
        }
        Ok(Some(WorkerLease {
            threads,
            count,
            idle: &self.idle,
        }))
    }
}

/// A reservation covers the whole scope, including tasks waiting on I/O.
/// It is independent of CPU permits, which are returned while blocked.
pub(crate) struct WorkerLease<'pool> {
    threads: &'pool rayon_core::ThreadPool,
    count: usize,
    idle: &'pool AtomicUsize,
}

impl WorkerLease<'_> {
    pub(crate) fn scope<'scope, T>(&self, body: impl FnOnce(&rayon_core::Scope<'scope>) -> T) -> T {
        self.threads.in_place_scope(body)
    }
}

impl Drop for WorkerLease<'_> {
    fn drop(&mut self) {
        self.idle.fetch_add(self.count, Ordering::Release);
    }
}

pub(crate) struct CpuPermit<'a> {
    pool: &'a CpuPool,
}

impl Drop for CpuPermit<'_> {
    fn drop(&mut self) {
        let mut state = self
            .pool
            .admission
            .lock()
            .unwrap_or_else(|err| err.into_inner());
        state.active -= 1;
        self.pool.available.notify_all();
    }
}
