//! Ordered cold-block scan with a second, temporary budget lane.
use std::cell::RefCell;
use std::sync::{
    Arc, Condvar,
    atomic::Ordering,
    mpsc::{SyncSender, sync_channel},
};
use std::time::Duration;

use super::*;
use crate::lock_order::{LockLevel, OrderedMutex};
use crate::storage::column_engine_read::{ColdScanBlock, ScanIo, ScanSource};

struct Admission {
    active: usize,
    waiting: usize,
    exclusive: bool,
}

static ADMISSION: OrderedMutex<Admission> = OrderedMutex::new(
    LockLevel::DualScanAdmission,
    Admission {
        active: 0,
        waiting: 0,
        exclusive: false,
    },
);
static AVAILABLE: Condvar = Condvar::new();

pub(super) struct BudgetUser;

impl BudgetUser {
    pub(super) fn enter(cancel: &AtomicBool) -> Result<Self> {
        let mut state = ADMISSION
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        state.waiting += 1;
        while state.exclusive && check_cancel(cancel).is_ok() {
            // No CPU permit is held while waiting. Cancellation is independent
            // of the completion of a synchronous read in the admitted pair.
            (state, _) = OrderedMutex::wait_timeout(&AVAILABLE, state, Duration::from_millis(10))
                .unwrap_or_else(|poisoned| poisoned.into_inner());
        }
        state.waiting -= 1;
        check_cancel(cancel)?;
        state.active += 1;
        Ok(Self)
    }

    pub(super) fn try_exclusive(&self) -> Option<Exclusive<'_>> {
        let mut state = ADMISSION
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if state.active != 1 || state.waiting != 0 || state.exclusive {
            return None;
        }
        state.exclusive = true;
        Some(Exclusive { _user: self })
    }
}

impl Drop for BudgetUser {
    fn drop(&mut self) {
        ADMISSION
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .active -= 1;
    }
}

pub(super) struct Exclusive<'a> {
    _user: &'a BudgetUser,
}

impl Drop for Exclusive<'_> {
    fn drop(&mut self) {
        ADMISSION
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .exclusive = false;
        AVAILABLE.notify_all();
    }
}

pub(super) struct Scan<'a> {
    pub(super) plan: &'a Plan,
    pub(super) budget: &'a Budget,
    pub(super) shared: &'a Budget,
    pub(super) cancel: &'a AtomicBool,
    pub(super) sum: &'a mut DecimalSum,
    pub(super) admission: &'a BudgetUser,
    pub(super) exclusive: Option<Exclusive<'a>>,
}

#[cfg(test)]
type TestWindow = std::sync::Arc<dyn Fn(u64, bool) -> Result<()> + Send + Sync>;
#[cfg(test)]
thread_local! {
    pub(in crate::execute) static TEST_WINDOW: RefCell<Option<TestWindow>> = const { RefCell::new(None) };
}

struct PeerInput {
    block: ColdScanBlock,
    windows: SyncSender<DataChunk>,
    stop: Arc<AtomicBool>,
}

impl Plan {
    fn scan_window(
        &self,
        source: &ScanSource<'_>,
        morsel: &crate::storage::column_engine_read::Morsel<'_>,
        budget: &Budget,
        cancel: &AtomicBool,
        io: Option<&ScanIo<'_>>,
    ) -> Result<Option<DataChunk>> {
        let mut early = source.decode_with_io(morsel, &self.early, None, cancel, io)?;
        let selected = self.select_rows(early.chunk(), budget, cancel)?;
        if selected.len() == 0 {
            return Ok(None);
        }
        early.chunk_mut().select(selected)?;
        let late = source.decode_with_io(
            morsel,
            &self.late,
            Some(early.morsel_selection()),
            cancel,
            io,
        )?;
        Ok(Some(late.into_chunk()))
    }
}

impl Scan<'_> {
    pub(super) fn run(&mut self, cpu: &CpuPool, view: &View<'_>, name: &str) -> Result<bool> {
        let Self {
            plan,
            budget,
            shared,
            cancel,
            sum,
            admission,
            exclusive,
        } = self;
        let peer_budget = Budget::with_parent(QUERY_BUDGET_BYTES, shared);
        #[cfg(test)]
        let test_window = TEST_WINDOW.with(|probe| probe.borrow().clone());
        #[cfg(test)]
        let projected = |morsel: &crate::storage::column_engine_read::Morsel<'_>, peer| {
            if let (Some(probe), Some(block)) = (&test_window, morsel.cold_block_id()) {
                probe(block, peer)?;
            }
            Ok::<_, Error>(())
        };
        cpu.run_ready(
            cancel,
            false,
            |()| Ok(()),
            |coordinator, _| {
                let mut executed = false;
                let coordinator = RefCell::new(coordinator);
                let io = |read: &mut dyn FnMut() -> Result<()>| {
                    coordinator.borrow_mut().without_cpu(read)
                };
                view.with_scan_with_io(
                    name,
                    &ScanSpec::default(),
                    budget,
                    cancel,
                    Some(&io),
                    |source| {
                        coordinator.borrow_mut().with_worker_limit(
                            2,
                            |input: PeerInput, peer| {
                                let reader = source.cold_reader(&peer_budget)?;
                                let peer = RefCell::new(peer);
                                let io = |read: &mut dyn FnMut() -> Result<()>| {
                                    peer.borrow_mut().without_cpu(read)
                                };
                                reader.scan_cold_block(
                                    input.block,
                                    cancel,
                                    Some(&io),
                                    |morsel, io| {
                                        if input.stop.load(Ordering::Acquire) {
                                            return Ok(false);
                                        }
                                        let Some(window) = plan.scan_window(
                                            &reader,
                                            morsel,
                                            &peer_budget,
                                            cancel,
                                            io,
                                        )?
                                        else {
                                            return Ok(true);
                                        };
                                        #[cfg(test)]
                                        projected(morsel, true)?;
                                        peer.borrow_mut()
                                            .pause(|| Ok(input.windows.send(window).is_ok()))
                                    },
                                )?;
                                Ok(())
                            },
                            |primary, worker| {
                                let Some(mut worker) = worker else {
                                    return Ok(());
                                };
                                let worker_stop = worker.stop_signal();
                                executed = true;
                                let primary = RefCell::new(primary);
                                let io = |read: &mut dyn FnMut() -> Result<()>| {
                                    primary.borrow_mut().without_cpu(read)
                                };
                                let mut pages = source.cold_blocks();
                                let mut fold = |window| {
                                    plan.partial(window, budget, cancel)?.merge(sum, cancel)
                                };
                                loop {
                                    check_cancel(cancel)?;
                                    let Some(block) = pages.next_scan_block(budget, Some(&io))?
                                    else {
                                        break;
                                    };
                                    let pair =
                                        exclusive.take().or_else(|| admission.try_exclusive());
                                    let (mut pending, mut next_error, mut end) =
                                        (None, None, false);
                                    if pair.is_some() {
                                        match pages.next_scan_block(&peer_budget, Some(&io)) {
                                            Ok(Some(block)) => {
                                                let (windows, receiver) = sync_channel(0);
                                                let stop = worker_stop.clone();
                                                worker.submit(
                                                    PeerInput {
                                                        block,
                                                        windows,
                                                        stop: stop.clone(),
                                                    },
                                                    cancel,
                                                )?;
                                                pending = Some((receiver, stop));
                                            }
                                            Ok(None) => end = true,
                                            Err(error) => next_error = Some(error),
                                        }
                                    }
                                    let front = source.scan_cold_block(
                                        block,
                                        cancel,
                                        Some(&io),
                                        |morsel, io| {
                                            if let Some(window) = plan
                                                .scan_window(&source, morsel, budget, cancel, io)?
                                            {
                                                #[cfg(test)]
                                                projected(morsel, false)?;
                                                fold(window)?;
                                            }
                                            Ok(true)
                                        },
                                    );
                                    if let Some((receiver, stop)) = pending {
                                        let received = front.and_then(|_| {
                                            while let Some(window) =
                                                primary.borrow_mut().receive(&receiver)?
                                            {
                                                fold(window)?;
                                            }
                                            Ok(true)
                                        });
                                        // Close the rendezvous before waiting for a peer that
                                        // still owns a subsequent window or is in native I/O.
                                        if received.is_err() {
                                            stop.store(true, Ordering::Release);
                                        }
                                        drop(receiver);
                                        let finished = worker.drain(&mut primary.borrow_mut());
                                        received?;
                                        finished?;
                                    } else {
                                        front?;
                                    }
                                    drop(pair);
                                    if let Some(error) = next_error {
                                        return Err(error);
                                    }
                                    if end {
                                        break;
                                    }
                                }
                                // Empty cold directory also releases the temporary
                                // exclusive admission before starting the hot tail.
                                drop(exclusive.take());
                                source.scan_hot_rows(cancel, Some(&io), |morsel, io| {
                                    if let Some(window) =
                                        plan.scan_window(&source, morsel, budget, cancel, io)?
                                    {
                                        fold(window)?;
                                    }
                                    Ok(true)
                                })
                            },
                        )
                    },
                )?;
                Ok(executed)
            },
        )
    }
}
