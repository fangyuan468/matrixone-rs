//! Bound CPU use across sessions and hand off one owned morsel at a time.
use std::collections::VecDeque;
use std::sync::{
    Arc, OnceLock,
    atomic::{AtomicBool, Ordering},
    mpsc::{Receiver, SyncSender, sync_channel},
};
#[cfg(test)]
use std::sync::{Condvar, Mutex};

#[cfg(test)]
use crate::cpu_pool::configured_worker_limit;
pub(crate) use crate::cpu_pool::{CpuPermit, CpuPool};
use crate::types::{Error, Result, check_cancel, storage};

#[cfg(test)]
thread_local! {
    pub(super) static LEASED_LANES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

impl CpuPool {
    /// A raw correlated subquery can invoke another column plan on the
    /// producer thread. It runs synchronously under the producer's permit.
    pub(super) fn run_nested<T>(
        &self,
        cancel: &AtomicBool,
        produce: impl FnOnce(&mut Coordinator<'_>) -> Result<T>,
    ) -> Result<T> {
        check_cancel(cancel)?;
        produce(&mut Coordinator {
            nested: true,
            pool: self,
            cancel,
            stop: None,
            permit: None,
        })
    }

    pub(super) fn run_ready<I: Send, O: Send, T>(
        &self,
        cancel: &AtomicBool,
        parallel: bool,
        run: impl Fn(I) -> Result<O> + Send + Sync,
        produce: impl FnOnce(&mut Coordinator<'_>, Option<Worker<I, O>>) -> Result<T>,
    ) -> Result<T> {
        self.run_bounded(
            cancel,
            if parallel { self.limit() } else { 1 },
            run,
            produce,
        )
    }

    /// Count the producer as one lane. A fixed number of tasks need not
    /// create a thread for every available CPU.
    pub(super) fn run_bounded<I: Send, O: Send, T>(
        &self,
        cancel: &AtomicBool,
        lanes: usize,
        run: impl Fn(I) -> Result<O> + Send + Sync,
        produce: impl FnOnce(&mut Coordinator<'_>, Option<Worker<I, O>>) -> Result<T>,
    ) -> Result<T> {
        let mut coordinator = Coordinator {
            nested: false,
            pool: self,
            cancel,
            stop: None,
            permit: Some(self.acquire(cancel)?),
        };
        coordinator.run_team(lanes, |input, _| run(input), produce)
    }
}

fn signal_stop(pool: &CpuPool, stop: &AtomicBool) {
    stop.store(true, Ordering::Release);
    pool.wake();
}

pub(super) struct Coordinator<'a> {
    // Nested plans borrow the caller's CPU and must never acquire another permit.
    nested: bool,
    pool: &'a CpuPool,
    cancel: &'a AtomicBool,
    stop: Option<&'a AtomicBool>,
    permit: Option<CpuPermit<'a>>,
}

struct ProducerGuard<'a, 'b> {
    coordinator: &'a mut Coordinator<'b>,
    stop: &'a AtomicBool,
}

impl Drop for ProducerGuard<'_, '_> {
    fn drop(&mut self) {
        if std::thread::panicking() {
            signal_stop(self.coordinator.pool, self.stop);
        }
        // A stopped producer may leave a read in flight. Let it reacquire
        // CPU and release its snapshot borrow before the scope returns.
        drop(self.coordinator.permit.take());
    }
}

pub(super) struct Worker<I, O> {
    lanes: Vec<WorkerLane<I, O>>,
    pending: VecDeque<usize>,
    next_lane: usize,
    stop: Arc<AtomicBool>,
    fatal_error: Arc<OnceLock<Error>>,
}

struct WorkerLane<I, O> {
    supply: SyncSender<I>,
    results: Receiver<Result<O>>,
}

impl<'a> Coordinator<'a> {
    pub(super) fn parallel_pool(&self) -> Option<&'a CpuPool> {
        (!self.nested && self.stop.is_none() && self.pool.has_idle_worker()).then_some(self.pool)
    }

    pub(super) fn with_worker_limit<I: Send, O: Send, T>(
        &mut self,
        lanes: usize,
        run: impl Fn(I, &mut Coordinator<'_>) -> Result<O> + Send + Sync,
        produce: impl FnOnce(&mut Coordinator<'_>, Option<Worker<I, O>>) -> Result<T>,
    ) -> Result<T> {
        // A scan can be followed by another scan or a blocking operator.
        // The team drops our permit before joining, so restore the caller's
        // admission on success. Nested queries never own a permit.
        let admitted = self.permit.is_some();
        let output = self.run_team(lanes, run, produce)?;
        if admitted && self.permit.is_none() {
            self.permit = Some(self.pool.acquire_with_stop(self.cancel, self.stop)?);
        }
        Ok(output)
    }

    fn run_team<I: Send, O: Send, T>(
        &mut self,
        lanes: usize,
        run: impl Fn(I, &mut Coordinator<'_>) -> Result<O> + Send + Sync,
        produce: impl FnOnce(&mut Coordinator<'_>, Option<Worker<I, O>>) -> Result<T>,
    ) -> Result<T> {
        let (pool, cancel) = (self.pool, self.cancel);
        let lane_count = lanes.min(pool.limit());
        if self.permit.is_none() || lane_count < 2 {
            return produce(self, None);
        }
        let Some(team) = pool.try_workers(lane_count - 1)? else {
            return produce(self, None);
        };
        team.scope(|scope| {
            let run = &run;
            let stop = Arc::new(AtomicBool::new(false));
            let fatal_error = Arc::new(OnceLock::new());
            let mut lanes = Vec::with_capacity(lane_count - 1);
            // A producer panic can strand peers waiting for its permit. The
            // guard runs inside the scope, before Rayon waits for the peers.
            let guard = ProducerGuard {
                coordinator: self,
                stop: &stop,
            };
            for _ in 0..lane_count - 1 {
                let (supply, next) = sync_channel(1);
                let (complete, results) = sync_channel(1);
                let stop = Arc::clone(&stop);
                let fatal_error = Arc::clone(&fatal_error);
                scope.spawn(move |_| {
                    while !stop.load(Ordering::Acquire) {
                        let Ok(input) = next.recv() else {
                            break;
                        };
                        if stop.load(Ordering::Acquire) {
                            break;
                        }
                        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                            pool.acquire_with_stop(cancel, Some(stop.as_ref()))
                                .and_then(|permit| {
                                    run(
                                        input,
                                        &mut Coordinator {
                                            nested: false,
                                            pool,
                                            cancel,
                                            stop: Some(stop.as_ref()),
                                            permit: Some(permit),
                                        },
                                    )
                                })
                        }))
                        .unwrap_or_else(|_| Err(storage("morsel worker panicked")));
                        if let Err(error) = &result {
                            if !is_worker_stop_error(error) && !cancel.load(Ordering::Acquire) {
                                fatal_error.get_or_init(|| error.clone());
                            }
                            signal_stop(pool, stop.as_ref());
                        }
                        if complete.send(result).is_err() {
                            signal_stop(pool, stop.as_ref());
                            break;
                        }
                        if check_cancel(cancel).is_err() {
                            signal_stop(pool, stop.as_ref());
                            break;
                        }
                        if stop.load(Ordering::Acquire) {
                            break;
                        }
                    }
                });
                lanes.push(WorkerLane { supply, results });
                #[cfg(test)]
                LEASED_LANES.set(LEASED_LANES.get() + 1);
            }
            let result = produce(
                guard.coordinator,
                Some(Worker {
                    lanes,
                    pending: VecDeque::new(),
                    next_lane: 0,
                    stop: Arc::clone(&stop),
                    fatal_error: Arc::clone(&fatal_error),
                }),
            )
            .map_err(|error| prefer_worker_error(error, &fatal_error, cancel));
            if result.is_err() {
                signal_stop(pool, stop.as_ref());
            }
            result
        })
    }

    pub(super) fn receive<T>(&mut self, receiver: &Receiver<T>) -> Result<Option<T>> {
        drop(self.permit.take());
        let item = receiver.recv().ok();
        check_cancel(self.cancel)?;
        self.permit = Some(self.pool.acquire_with_stop(self.cancel, self.stop)?);
        Ok(item)
    }

    pub(super) fn pause<T>(&mut self, wait: impl FnOnce() -> Result<T>) -> Result<T> {
        self.pause_with(|_| wait())
    }

    pub(super) fn pause_with<T>(&mut self, wait: impl FnOnce(&mut Self) -> Result<T>) -> Result<T> {
        check_cancel(self.cancel)?;
        if self.permit.is_none() {
            return wait(self);
        }
        drop(self.permit.take());
        let result = wait(self)?;
        self.permit = Some(self.pool.acquire_with_stop(self.cancel, self.stop)?);
        Ok(result)
    }

    pub(super) fn without_cpu(&mut self, read: &mut dyn FnMut() -> Result<()>) -> Result<()> {
        self.pause(read)
    }
}

impl<I, O> Worker<I, O> {
    pub(super) fn capacity(&self) -> usize {
        self.lanes.len().saturating_sub(self.pending.len())
    }

    pub(super) fn pending(&self) -> bool {
        !self.pending.is_empty()
    }

    pub(super) fn stop_signal(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.stop)
    }

    pub(super) fn submit(&mut self, input: I, cancel: &AtomicBool) -> Result<()> {
        if self.stop.load(Ordering::Acquire) {
            return Err(prefer_worker_error(
                storage("morsel worker stopped"),
                &self.fatal_error,
                cancel,
            ));
        }
        if self.lanes.is_empty() {
            return Err(prefer_worker_error(
                storage("morsel worker stopped"),
                &self.fatal_error,
                cancel,
            ));
        }
        let mut input = Some(input);
        let mut disconnected = true;
        for offset in 0..self.lanes.len() {
            if self.stop.load(Ordering::Acquire) {
                return Err(prefer_worker_error(
                    storage("morsel worker stopped"),
                    &self.fatal_error,
                    cancel,
                ));
            }
            let index = (self.next_lane + offset) % self.lanes.len();
            match self.lanes[index].supply.try_send(input.take().unwrap()) {
                Ok(()) => {
                    self.pending.push_back(index);
                    self.next_lane = (index + 1) % self.lanes.len();
                    return Ok(());
                }
                Err(std::sync::mpsc::TrySendError::Full(value)) => {
                    disconnected = false;
                    input = Some(value);
                }
                Err(std::sync::mpsc::TrySendError::Disconnected(value)) => input = Some(value),
            }
        }
        check_cancel(cancel)?;
        if self.stop.load(Ordering::Acquire) {
            return Err(prefer_worker_error(
                storage("morsel worker stopped"),
                &self.fatal_error,
                cancel,
            ));
        }
        if disconnected {
            return Err(prefer_worker_error(
                storage("morsel worker stopped"),
                &self.fatal_error,
                cancel,
            ));
        }
        Err(storage("morsel worker queue is full or stopped"))
    }

    pub(super) fn drain(&mut self, coordinator: &mut Coordinator<'_>) -> Result<Option<O>> {
        let Some(index) = self.pending.pop_front() else {
            return Ok(None);
        };
        drop(coordinator.permit.take());
        let result = self.lanes[index]
            .results
            .recv()
            .map_err(|_| storage("morsel worker stopped"));
        if result.is_err() {
            signal_stop(coordinator.pool, self.stop.as_ref());
        }
        if let Err(error) = check_cancel(coordinator.cancel) {
            signal_stop(coordinator.pool, self.stop.as_ref());
            return Err(error);
        }
        let result = match result {
            Ok(result) => result,
            Err(error) => {
                return Err(prefer_worker_error(
                    error,
                    &self.fatal_error,
                    coordinator.cancel,
                ));
            }
        };
        let output = match result {
            Ok(output) => output,
            Err(error) => {
                signal_stop(coordinator.pool, self.stop.as_ref());
                return Err(prefer_worker_error(
                    error,
                    &self.fatal_error,
                    coordinator.cancel,
                ));
            }
        };
        coordinator.permit = Some(
            coordinator
                .pool
                .acquire_with_stop(coordinator.cancel, Some(self.stop.as_ref()))
                .map_err(|error| {
                    prefer_worker_error(error, &self.fatal_error, coordinator.cancel)
                })?,
        );
        Ok(Some(output))
    }
}

fn is_worker_stop_error(error: &Error) -> bool {
    error.message == "storage failure: morsel worker stopped"
}

fn prefer_worker_error(error: Error, fatal_error: &OnceLock<Error>, cancel: &AtomicBool) -> Error {
    if !is_worker_stop_error(&error) {
        return error;
    }
    if cancel.load(Ordering::Acquire) {
        return check_cancel(cancel).unwrap_err();
    }
    fatal_error.get().cloned().unwrap_or(error)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Barrier;

    #[test]
    fn successive_scan_teams_restore_the_outer_cpu_permit() {
        let pool = CpuPool::new(2);
        let cancel = AtomicBool::new(false);
        pool.run_ready(
            &cancel,
            false,
            |()| Ok(()),
            |outer, _| {
                for v in [7, 9] {
                    let got = outer.with_worker_limit(
                        2,
                        |v: i32, _| Ok(v + 1),
                        |primary, worker| {
                            let mut w = worker.expect("a new scan can use the available team");
                            w.submit(v, &cancel)?;
                            Ok(w.drain(primary)?.unwrap())
                        },
                    )?;
                    assert_eq!(got, v + 1);
                    assert_eq!(pool.active_for_test(), 1, "post-scan work must hold CPU");
                }
                Ok(())
            },
        )
        .unwrap();
        assert_eq!(pool.active_for_test(), 0);
    }

    #[test]
    fn worker_thread_survives_sequential_queries_and_borrowed_inputs() {
        let pool = CpuPool::new(2);
        let cancel = AtomicBool::new(false);
        let mut ids = std::collections::HashSet::new();
        let mut input = [0; 16];
        for (i, v) in input.iter_mut().enumerate() {
            let id = pool
                .run_ready(
                    &cancel,
                    true,
                    |slot: &mut usize| {
                        *slot = i + 1;
                        Ok(std::thread::current().id())
                    },
                    |coordinator, worker| {
                        let mut w = worker.unwrap();
                        w.submit(v, &cancel)?;
                        Ok(w.drain(coordinator)?.unwrap())
                    },
                )
                .unwrap();
            ids.insert(id);
            assert_eq!(pool.active_for_test(), 0);
        }
        assert_eq!(input, std::array::from_fn(|i| i + 1));
        // Rayon may choose any thread in the fixed team across scopes.
        assert!(ids.len() <= pool.limit(), "created {} threads", ids.len());
    }

    #[test]
    fn busy_pool_does_not_queue_blocking_lanes_and_refunds_on_panic() {
        let pool = CpuPool::new(2);
        let cancel = AtomicBool::new(false);
        let busy = pool.try_workers(2).unwrap().unwrap();
        pool.run_ready(
            &cancel,
            true,
            |()| panic!("busy lanes must not run"),
            |_, worker: Option<Worker<(), ()>>| {
                assert!(worker.is_none());
                assert_eq!(pool.active_for_test(), 1);
                Ok(())
            },
        )
        .unwrap();
        drop(busy);
        let run = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _ = pool.run_ready(
                &cancel,
                true,
                |()| Ok(()),
                |_, worker| -> Result<()> {
                    let mut worker = worker.unwrap();
                    worker.submit((), &cancel)?;
                    panic!("producer failed");
                },
            );
        }));
        assert!(run.is_err());
        assert_eq!(pool.active_for_test(), 0);
        assert!(pool.try_workers(2).unwrap().is_some());
        pool.run_ready(
            &cancel,
            true,
            |n: i32| Ok(n + 1),
            |coordinator, worker| {
                let mut worker = worker.unwrap();
                worker.submit(41, &cancel)?;
                assert_eq!(worker.drain(coordinator)?, Some(42));
                Ok(())
            },
        )
        .unwrap();
    }

    #[test]
    fn configured_worker_limit_has_one_explicit_policy() {
        assert_eq!(configured_worker_limit(8, None), 2);
        assert_eq!(configured_worker_limit(8, Some("1")), 1);
        assert_eq!(configured_worker_limit(8, Some("2")), 2);
        assert_eq!(configured_worker_limit(8, Some("4")), 4);
        assert_eq!(configured_worker_limit(8, Some("0")), 1);
        assert_eq!(configured_worker_limit(8, Some("-1")), 2);
        assert_eq!(configured_worker_limit(8, Some("invalid")), 2);
        assert_eq!(configured_worker_limit(2, Some("4")), 2);
        assert_eq!(configured_worker_limit(0, Some("4")), 1);
    }

    #[test]
    fn bounded_lanes_include_the_producer_and_never_exceed_the_pool() {
        let pool = CpuPool::new(4);
        let cancel = AtomicBool::new(false);
        for (requested, peers) in [(1, 0), (2, 1), (8, 3)] {
            pool.run_bounded(
                &cancel,
                requested,
                |()| Ok(()),
                |_, worker| {
                    assert_eq!(worker.map_or(0, |w| w.capacity()), peers);
                    assert_eq!(pool.active_for_test(), 1);
                    Ok(())
                },
            )
            .unwrap();
            assert_eq!(pool.active_for_test(), 0);
        }
    }

    #[test]
    fn configured_four_workers_run_bounded_tasks_on_distinct_lanes() {
        let pool = CpuPool::new(4);
        let cancel = AtomicBool::new(false);
        let barrier = Arc::new(Barrier::new(3));
        let thread_ids = Arc::new(Mutex::new(std::collections::HashSet::new()));
        let result = pool
            .run_ready(
                &cancel,
                true,
                {
                    let barrier = Arc::clone(&barrier);
                    let thread_ids = Arc::clone(&thread_ids);
                    move |value: usize| {
                        thread_ids
                            .lock()
                            .unwrap()
                            .insert(std::thread::current().id());
                        barrier.wait();
                        Ok::<_, crate::types::Error>(value * 2)
                    }
                },
                |coordinator, worker| {
                    let mut worker = worker.unwrap();
                    assert_eq!(worker.capacity(), 3);
                    for value in 1..=3 {
                        worker.submit(value, &cancel)?;
                    }
                    let mut values = Vec::new();
                    while worker.pending() {
                        values.push(worker.drain(coordinator)?.unwrap());
                    }
                    values.sort_unstable();
                    Ok(values)
                },
            )
            .unwrap();
        assert_eq!(result, vec![2, 4, 6]);
        assert_eq!(thread_ids.lock().unwrap().len(), 3);
        assert_eq!(pool.active_for_test(), 0);
    }

    #[test]
    fn worker_limit_one_two_and_four_has_expected_lane_count() {
        for (limit, expected) in [(1, None), (2, Some(1)), (4, Some(3))] {
            let pool = CpuPool::new(limit);
            let cancel = AtomicBool::new(false);
            pool.run_ready(
                &cancel,
                true,
                |_: ()| Ok::<_, crate::types::Error>(()),
                |_, worker| {
                    assert_eq!(worker.as_ref().map(Worker::capacity), expected);
                    Ok(())
                },
            )
            .unwrap();
            assert_eq!(pool.active_for_test(), 0);
        }
    }

    #[test]
    fn cpu_waiters_acquire_permits_in_fifo_ticket_order() {
        use std::time::{Duration, Instant};

        let pool = CpuPool::new(1);
        let cancel = AtomicBool::new(false);
        let held = pool.acquire(&cancel).unwrap();
        let (order_tx, order_rx) = std::sync::mpsc::channel();
        std::thread::scope(|scope| {
            let pool_ref = &pool;
            let cancel_ref = &cancel;
            for index in 0..3 {
                let order_tx = order_tx.clone();
                scope.spawn(move || {
                    let permit = pool_ref.acquire(cancel_ref).unwrap();
                    order_tx.send(index).unwrap();
                    drop(permit);
                });
                let deadline = Instant::now() + Duration::from_secs(2);
                while pool.waiting_for_test() < index + 1 {
                    assert!(Instant::now() < deadline, "waiter did not join the queue");
                    std::thread::yield_now();
                }
            }
            drop(held);
            let order: Vec<_> = (0..3).map(|_| order_rx.recv().unwrap()).collect();
            assert_eq!(order, vec![0, 1, 2]);
        });
        assert_eq!(pool.active_for_test(), 0);
    }

    #[test]
    fn simultaneous_cpu_returns_fill_all_free_slots_without_another_release() {
        use std::time::{Duration, Instant};

        let pool = CpuPool::new(4);
        let cancel = AtomicBool::new(false);
        for _ in 0..8 {
            std::thread::scope(|scope| {
                let pool = &pool;
                let cancel = &cancel;
                let occupied = (0..pool.limit())
                    .map(|_| pool.acquire(cancel).unwrap())
                    .collect::<Vec<_>>();
                let (send, recv) = std::sync::mpsc::channel();
                for index in 0..pool.limit() {
                    let send = send.clone();
                    scope.spawn(move || {
                        let permit = pool.acquire(cancel).unwrap();
                        let _ = send.send(permit);
                    });
                    let deadline = Instant::now() + Duration::from_secs(3);
                    while pool.waiting_for_test() <= index {
                        assert!(Instant::now() < deadline, "waiter did not enqueue");
                        std::thread::yield_now();
                    }
                }
                drop(send);
                drop(occupied);
                // Holding the new permits prevents a later drop from
                // accidentally waking a stranded ticket and masking the bug.
                let granted = (0..pool.limit())
                    .map(|_| recv.recv_timeout(Duration::from_secs(3)).unwrap())
                    .collect::<Vec<_>>();
                assert_eq!(pool.waiting_for_test(), 0);
                assert_eq!(pool.active_for_test(), pool.limit());
                drop(granted);
            });
            assert_eq!(pool.active_for_test(), 0);
        }
    }

    #[test]
    fn cancelled_cpu_waiter_is_removed_before_the_next_ticket_runs() {
        use std::time::{Duration, Instant};

        let pool = CpuPool::new(1);
        let held_cancel = AtomicBool::new(false);
        let held = pool.acquire(&held_cancel).unwrap();
        let cancelled = AtomicBool::new(false);
        let next_cancel = AtomicBool::new(false);
        let (cancelled_tx, cancelled_rx) = std::sync::mpsc::channel();
        let (next_tx, next_rx) = std::sync::mpsc::channel();
        std::thread::scope(|scope| {
            scope.spawn(|| {
                cancelled_tx
                    .send(pool.acquire(&cancelled).err().unwrap().code)
                    .unwrap();
            });
            let deadline = Instant::now() + Duration::from_secs(2);
            while pool.waiting_for_test() == 0 {
                assert!(
                    Instant::now() < deadline,
                    "cancelled waiter did not join queue"
                );
                std::thread::yield_now();
            }
            scope.spawn(|| {
                let permit = pool.acquire(&next_cancel).unwrap();
                next_tx.send(()).unwrap();
                drop(permit);
            });
            let deadline = Instant::now() + Duration::from_secs(2);
            while pool.waiting_for_test() < 2 {
                assert!(Instant::now() < deadline, "next waiter did not join queue");
                std::thread::yield_now();
            }
            cancelled.store(true, Ordering::Release);
            pool.wake();
            assert_eq!(
                cancelled_rx.recv_timeout(Duration::from_secs(2)).unwrap(),
                1317
            );
            drop(held);
            next_rx.recv_timeout(Duration::from_secs(2)).unwrap();
        });
        assert_eq!(pool.active_for_test(), 0);
    }

    #[test]
    fn worker_stop_wakes_queued_cpu_waiter_without_running_it() {
        use std::time::{Duration, Instant};

        let pool = CpuPool::new(2);
        let cancel = AtomicBool::new(false);
        let coordinator_permit = pool.acquire(&cancel).unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let run_calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let (first_ready_tx, first_ready_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let (first_error_tx, first_error_rx) = std::sync::mpsc::channel();

        std::thread::scope(|scope| {
            let pool_ref = &pool;
            let cancel_ref = &cancel;
            let stop_ref = Arc::clone(&stop);
            scope.spawn(move || {
                let permit = pool_ref
                    .acquire_with_stop(cancel_ref, Some(stop_ref.as_ref()))
                    .unwrap();
                first_ready_tx.send(()).unwrap();
                release_rx.recv().unwrap();
                let error = storage("synthetic first worker error");
                signal_stop(pool_ref, stop_ref.as_ref());
                drop(permit);
                first_error_tx.send(error).unwrap();
            });

            first_ready_rx.recv_timeout(Duration::from_secs(2)).unwrap();
            let pool_ref = &pool;
            let cancel_ref = &cancel;
            let stop_ref = Arc::clone(&stop);
            let run_calls_ref = Arc::clone(&run_calls);
            let queued = scope.spawn(move || {
                match pool_ref.acquire_with_stop(cancel_ref, Some(stop_ref.as_ref())) {
                    Ok(permit) => {
                        run_calls_ref.fetch_add(1, Ordering::Relaxed);
                        drop(permit);
                        Ok(())
                    }
                    Err(error) => Err(error),
                }
            });
            let deadline = Instant::now() + Duration::from_secs(2);
            while pool.waiting_for_test() == 0 {
                assert!(Instant::now() < deadline, "worker did not join CPU queue");
                std::thread::yield_now();
            }

            release_tx.send(()).unwrap();
            let first_error = first_error_rx.recv_timeout(Duration::from_secs(2)).unwrap();
            assert_eq!(
                first_error.message,
                "storage failure: synthetic first worker error"
            );
            let queued_error = queued.join().unwrap().unwrap_err();
            assert_eq!(
                queued_error.message,
                "storage failure: morsel worker stopped"
            );
        });

        drop(coordinator_permit);
        assert_eq!(run_calls.load(Ordering::Relaxed), 0);
        assert_eq!(pool.active_for_test(), 0);
    }

    #[test]
    fn worker_coordinator_stop_blocks_reacquire_after_without_cpu() {
        use std::time::{Duration, Instant};

        let pool = CpuPool::new(3);
        let cancel = AtomicBool::new(false);
        let (entered_tx, entered_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let release_rx = Arc::new(Mutex::new(release_rx));
        let (failed_tx, failed_rx) = std::sync::mpsc::channel();
        let lanes_ready = Arc::new(Barrier::new(2));
        let after_work = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let after_work_ref = Arc::clone(&after_work);
        let mut coordinator = Coordinator {
            nested: false,
            pool: &pool,
            cancel: &cancel,
            stop: None,
            permit: Some(pool.acquire(&cancel).unwrap()),
        };

        let result = coordinator.with_worker_limit(
            pool.limit(),
            move |id: usize, worker_coordinator| {
                if id == 0 {
                    let lanes_ready = Arc::clone(&lanes_ready);
                    let mut read = || {
                        lanes_ready.wait();
                        entered_tx.send(()).unwrap();
                        release_rx
                            .lock()
                            .unwrap_or_else(|err| err.into_inner())
                            .recv()
                            .unwrap();
                        Ok(())
                    };
                    let result = worker_coordinator.without_cpu(&mut read);
                    if result.is_ok() {
                        after_work_ref.fetch_add(1, Ordering::Relaxed);
                    }
                    result
                } else {
                    lanes_ready.wait();
                    failed_tx.send(()).unwrap();
                    Err::<(), _>(storage("later lane real error"))
                }
            },
            |coordinator, worker| {
                let mut worker = worker.unwrap();
                worker.submit(0, &cancel)?;
                worker.submit(1, &cancel)?;
                entered_rx
                    .recv_timeout(Duration::from_secs(2))
                    .expect("first worker did not release CPU");
                failed_rx
                    .recv_timeout(Duration::from_secs(2))
                    .expect("later worker did not fail");
                let stop = worker.stop_signal();
                let deadline = Instant::now() + Duration::from_secs(2);
                while !stop.load(Ordering::Acquire) {
                    assert!(Instant::now() < deadline, "worker stop was not published");
                    std::thread::yield_now();
                }
                release_tx.send(()).unwrap();
                worker.drain(coordinator)
            },
        );

        assert_eq!(
            result.unwrap_err().message,
            "storage failure: later lane real error"
        );
        assert_eq!(after_work.load(Ordering::Relaxed), 0);
        assert_eq!(pool.active_for_test(), 0);
    }

    #[test]
    fn published_worker_error_beats_stopped_lane_error() {
        use std::time::{Duration, Instant};

        struct Task {
            id: usize,
            stop: Arc<AtomicBool>,
        }

        let pool = CpuPool::new(3);
        let cancel = AtomicBool::new(false);
        let (failed_tx, failed_rx) = std::sync::mpsc::channel();
        let result = pool.run_ready(
            &cancel,
            true,
            move |task: Task| {
                if task.id == 1 {
                    failed_tx.send(()).unwrap();
                    return Err(storage("later lane real error"));
                }
                while !task.stop.load(Ordering::Acquire) {
                    std::thread::yield_now();
                }
                Err::<(), _>(storage("morsel worker stopped"))
            },
            |coordinator, worker| {
                let mut worker = worker.unwrap();
                let stop = worker.stop_signal();
                worker.submit(
                    Task {
                        id: 0,
                        stop: Arc::clone(&stop),
                    },
                    &cancel,
                )?;
                worker.submit(
                    Task {
                        id: 1,
                        stop: Arc::clone(&stop),
                    },
                    &cancel,
                )?;
                failed_rx
                    .recv_timeout(Duration::from_secs(2))
                    .expect("later worker did not publish its failure");
                let deadline = Instant::now() + Duration::from_secs(2);
                while !stop.load(Ordering::Acquire) {
                    assert!(Instant::now() < deadline, "worker stop was not published");
                    std::thread::yield_now();
                }
                worker.drain(coordinator)
            },
        );

        assert_eq!(
            result.unwrap_err().message,
            "storage failure: later lane real error"
        );
        assert_eq!(pool.active_for_test(), 0);
    }

    #[test]
    fn producer_submit_preserves_published_worker_error() {
        use std::time::{Duration, Instant};

        struct Task {
            id: usize,
            stop: Arc<AtomicBool>,
        }

        let pool = CpuPool::new(3);
        let cancel = AtomicBool::new(false);
        let (failed_tx, failed_rx) = std::sync::mpsc::channel();
        let extra_runs = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let extra_runs_ref = Arc::clone(&extra_runs);
        let result = pool.run_ready(
            &cancel,
            true,
            move |task: Task| {
                if task.id == 1 {
                    failed_tx.send(()).unwrap();
                    return Err(storage("synthetic peer error"));
                }
                while !task.stop.load(Ordering::Acquire) {
                    std::thread::yield_now();
                }
                if task.id == 2 {
                    extra_runs_ref.fetch_add(1, Ordering::Relaxed);
                }
                Err::<(), _>(storage("morsel worker stopped"))
            },
            |_, worker| {
                let mut worker = worker.unwrap();
                let stop = worker.stop_signal();
                worker.submit(
                    Task {
                        id: 0,
                        stop: Arc::clone(&stop),
                    },
                    &cancel,
                )?;
                worker.submit(
                    Task {
                        id: 1,
                        stop: Arc::clone(&stop),
                    },
                    &cancel,
                )?;
                failed_rx
                    .recv_timeout(Duration::from_secs(2))
                    .expect("peer worker did not start failing");
                let deadline = Instant::now() + Duration::from_secs(2);
                while !stop.load(Ordering::Acquire) {
                    assert!(Instant::now() < deadline, "worker stop was not published");
                    std::thread::yield_now();
                }
                let error = worker.submit(Task { id: 2, stop }, &cancel).unwrap_err();
                assert_eq!(error.message, "storage failure: synthetic peer error");
                Ok(())
            },
        );

        result.unwrap();
        assert_eq!(extra_runs.load(Ordering::Relaxed), 0);
        assert_eq!(pool.active_for_test(), 0);
    }

    #[test]
    fn drain_reacquire_preserves_published_worker_error() {
        use std::time::{Duration, Instant};

        let pool = CpuPool::new(3);
        let cancel = AtomicBool::new(false);
        let (entered_tx, entered_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let release_rx = Arc::new(Mutex::new(release_rx));
        let (failed_tx, failed_rx) = std::sync::mpsc::channel();
        let lanes_ready = Arc::new(Barrier::new(2));
        let mut coordinator = Coordinator {
            nested: false,
            pool: &pool,
            cancel: &cancel,
            stop: None,
            permit: Some(pool.acquire(&cancel).unwrap()),
        };

        let result = coordinator.with_worker_limit(
            pool.limit(),
            move |id: usize, worker_coordinator| {
                if id == 0 {
                    let lanes_ready = Arc::clone(&lanes_ready);
                    drop(worker_coordinator.permit.take());
                    lanes_ready.wait();
                    entered_tx.send(()).unwrap();
                    release_rx
                        .lock()
                        .unwrap_or_else(|err| err.into_inner())
                        .recv()
                        .unwrap();
                    return Ok(());
                }
                lanes_ready.wait();
                failed_tx.send(()).unwrap();
                Err::<(), _>(storage("synthetic peer error"))
            },
            |coordinator, worker| {
                let mut worker = worker.unwrap();
                worker.submit(0, &cancel)?;
                worker.submit(1, &cancel)?;
                entered_rx
                    .recv_timeout(Duration::from_secs(2))
                    .expect("lane 0 did not reach its pause");
                failed_rx
                    .recv_timeout(Duration::from_secs(2))
                    .expect("lane 1 did not start failing");
                let stop = worker.stop_signal();
                let deadline = Instant::now() + Duration::from_secs(2);
                while !stop.load(Ordering::Acquire) {
                    assert!(Instant::now() < deadline, "worker stop was not published");
                    std::thread::yield_now();
                }
                release_tx.send(()).unwrap();
                let error = worker.drain(coordinator).unwrap_err();
                assert_eq!(error.message, "storage failure: synthetic peer error");
                Ok(())
            },
        );

        // The producer inspected the peer error and explicitly returned
        // success, so its outer coordinator still owns one CPU permit.
        result.unwrap();
        assert_eq!(pool.active_for_test(), 1);
        drop(coordinator);
        assert_eq!(pool.active_for_test(), 0);
    }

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
        assert_eq!(pool.active_for_test(), 0);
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
        assert_eq!(pool.active_for_test(), 0);
        assert_eq!(pool.active_for_test(), 0);
    }

    #[test]
    fn disconnected_result_broadcasts_stop_and_refunds_cpu() {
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
                    lanes: vec![WorkerLane { supply, results }],
                    pending: VecDeque::from([0]),
                    next_lane: 0,
                    stop: Arc::new(AtomicBool::new(false)),
                    fatal_error: Arc::new(OnceLock::new()),
                };
                let mut coordinator = Coordinator {
                    nested: false,
                    pool: &pool,
                    cancel: &cancel,
                    stop: None,
                    permit: None,
                };
                let error = worker.drain(&mut coordinator).unwrap_err();
                assert!(worker.stop.load(Ordering::Acquire));
                cancel.store(true, Ordering::Release);
                worker.pending.push_back(0);
                let cancelled = worker.drain(&mut coordinator).unwrap_err();
                done_tx.send((error, cancelled)).unwrap();
            });
            let result = done_rx.recv_timeout(Duration::from_secs(2));
            drop((first, second));
            let (error, cancelled) = result.expect("disconnected drain waited for CPU");
            assert!(error.message.contains("morsel worker stopped"));
            assert_eq!(cancelled.code, 1317);
        });
        assert_eq!(pool.active_for_test(), 0);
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
        assert_eq!(pool.active_for_test(), 0);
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
        assert_eq!(pool.active_for_test(), 0);
        std::fs::remove_dir_all(path).unwrap();
    }

    #[test]
    fn w4_p1b3_cancelled_object_read_does_not_wait_for_cache_cleanup() {
        use crate::storage::{
            column_format::encode_column,
            column_objects::{ColumnObjects, cache_metrics_for_test, with_cache_lock_for_test},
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
        let metrics_before = cache_metrics_for_test();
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
        assert_eq!(pool.active_for_test(), 0);
        assert!(
            cache_metrics_for_test().4 > metrics_before.4,
            "cancelled cache read was not recorded"
        );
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
        assert_eq!(pool.active_for_test(), 0);
        assert_eq!(pool.active_for_test(), 0);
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
        assert_eq!(pool.active_for_test(), 0);
        assert_eq!(pool.active_for_test(), 0);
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
        assert_eq!(pool.active_for_test(), 0);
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
        assert_eq!(pool.active_for_test(), 0);
        assert_eq!(pool.active_for_test(), 0);

        pool.run_ready(&cancel, true, work, |_, worker| {
            let mut worker = worker.unwrap();
            worker.submit(3, &cancel)
        })
        .unwrap();
        assert_eq!(pool.active_for_test(), 0);
        assert_eq!(pool.active_for_test(), 0);
    }

    #[test]
    fn four_lanes_broadcast_worker_error_and_stop_peers() {
        struct Task {
            id: usize,
            stop: Arc<AtomicBool>,
        }

        let pool = CpuPool::new(4);
        let cancel = AtomicBool::new(false);
        let result = pool.run_ready(
            &cancel,
            true,
            |task: Task| {
                if task.id == 0 {
                    return Err(storage("synthetic first worker error"));
                }
                while !task.stop.load(Ordering::Acquire) {
                    std::thread::yield_now();
                }
                Ok(())
            },
            |coordinator, worker| {
                let mut worker = worker.unwrap();
                let stop = worker.stop_signal();
                for id in 0..3 {
                    worker.submit(
                        Task {
                            id,
                            stop: stop.clone(),
                        },
                        &cancel,
                    )?;
                }
                worker.drain(coordinator)
            },
        );
        assert_eq!(
            result.unwrap_err().message,
            "storage failure: synthetic first worker error"
        );
        assert_eq!(pool.active_for_test(), 0);
    }

    #[test]
    fn four_lanes_convert_worker_panic_to_error_and_stop_peers() {
        struct Task {
            id: usize,
            stop: Arc<AtomicBool>,
        }

        let pool = CpuPool::new(4);
        let cancel = AtomicBool::new(false);
        let result = pool.run_ready(
            &cancel,
            true,
            |task: Task| {
                if task.id == 0 {
                    panic!("synthetic worker panic");
                }
                while !task.stop.load(Ordering::Acquire) {
                    std::thread::yield_now();
                }
                Ok(())
            },
            |coordinator, worker| {
                let mut worker = worker.unwrap();
                let stop = worker.stop_signal();
                for id in 0..3 {
                    worker.submit(
                        Task {
                            id,
                            stop: stop.clone(),
                        },
                        &cancel,
                    )?;
                }
                worker.drain(coordinator)
            },
        );
        assert_eq!(
            result.unwrap_err().message,
            "storage failure: morsel worker panicked"
        );
        assert_eq!(pool.active_for_test(), 0);
    }

    #[test]
    fn stopped_worker_rejects_submit_without_invoking_run() {
        let pool = CpuPool::new(2);
        let cancel = AtomicBool::new(false);
        let run_calls = std::sync::atomic::AtomicUsize::new(0);
        let result = pool.run_ready(
            &cancel,
            true,
            |_: usize| {
                run_calls.fetch_add(1, Ordering::Relaxed);
                Ok::<_, crate::types::Error>(())
            },
            |_, worker| {
                let mut worker = worker.unwrap();
                let stop = worker.stop_signal();
                signal_stop(&pool, stop.as_ref());
                let error = worker.submit(1, &cancel).unwrap_err();
                assert_eq!(error.message, "storage failure: morsel worker stopped");
                Ok(())
            },
        );
        result.unwrap();
        assert_eq!(run_calls.load(Ordering::Relaxed), 0);
        assert_eq!(pool.active_for_test(), 0);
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
                            lanes: vec![WorkerLane { supply, results }],
                            pending: VecDeque::new(),
                            next_lane: 0,
                            stop: Arc::new(AtomicBool::new(false)),
                            fatal_error: Arc::new(OnceLock::new()),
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
            assert_eq!(pool.active_for_test(), 0);
            assert_eq!(pool.active_for_test(), 0);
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
            assert_eq!(pool.active_for_test(), 0);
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
            assert_eq!(pool.active_for_test(), 0);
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
        assert_eq!(pool.active_for_test(), 0);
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
        assert_eq!(pool.active_for_test(), 0);
    }
}
