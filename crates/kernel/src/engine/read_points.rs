//! Instance-local leases on confirmed RocksDB snapshots.
use super::*;
use std::{
    collections::VecDeque,
    io::Read,
    sync::atomic::AtomicI64,
    time::{SystemTime, UNIX_EPOCH},
};

const RETENTION: Duration = Duration::from_secs(15 * 60);
const CAPACITY: usize = 64;
const NANOS_PER_MILLI: i64 = 1_000_000;
static LAST_PHYSICAL: AtomicI64 = AtomicI64::new(0);

pub(super) struct ReadPoints {
    instance: u32,
    clock_phase: i64,
    state: crate::lock_order::OrderedMutex<State>,
}

#[derive(Default)]
struct State {
    window: Option<Instant>,
    points: VecDeque<Point>,
}

pub(super) struct Point {
    pub(super) id: String,
    expires: Instant,
    snapshot: Arc<ReadTransaction>,
}

impl ReadPoints {
    pub(super) fn new() -> Result<Self> {
        let mut instance = [0; 4];
        let mut phase = [0; 4];
        std::fs::File::open("/dev/urandom")
            .and_then(|mut random| {
                random.read_exact(&mut instance)?;
                random.read_exact(&mut phase)
            })
            .map_err(storage)?;
        Ok(Self {
            instance: u32::from_ne_bytes(instance),
            clock_phase: i64::from(u32::from_ne_bytes(phase)) % NANOS_PER_MILLI,
            state: crate::lock_order::OrderedMutex::new(
                crate::lock_order::LockLevel::ReadPoints,
                State::default(),
            ),
        })
    }

    pub(super) fn capture(&self, session: &Session) -> Result<Point> {
        check_cancel(&session.cancel)?;
        let snapshot = session.engine.db.begin_retained_read().map_err(storage)?;
        let expires = Instant::now() + RETENTION;
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .ok()
            .and_then(|duration| i64::try_from(duration.as_nanos()).ok())
            .ok_or_else(|| storage("system clock outside the read point range"))?;
        // Keep wall-clock millisecond resolution and use the fraction as
        // independent instance entropy. Order allocations across all engines
        // in this process even when the wall clock does not advance.
        let physical = (now - now % NANOS_PER_MILLI)
            .checked_add(self.clock_phase)
            .ok_or_else(|| storage("read point clock exhausted"))?;
        let previous = LAST_PHYSICAL
            .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |last| {
                last.checked_add(1).map(|next| physical.max(next))
            })
            .map_err(|_| storage("read point clock exhausted"))?;
        let time = physical.max(previous + 1);
        Ok(Point {
            id: format!("{time}-{}", self.instance),
            expires,
            snapshot: Arc::new(snapshot),
        })
    }

    pub(super) fn publish(&self, mut point: Point) -> Result<()> {
        let mut dropped = Vec::new();
        let result = {
            let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
            let now = Instant::now();
            if point.expired(now) {
                return Err(Error::new(
                    20301,
                    "HY000",
                    "historical read point expired during capture",
                ));
            }
            state.reap_into(now, &mut dropped);
            if state.window.is_some_and(|window| now >= window) {
                Err(Error::resource(
                    "historical read points are draining for column reclamation",
                ))
            } else {
                if state.points.len() >= CAPACITY {
                    let Some(evict) = state
                        .points
                        .iter()
                        .enumerate()
                        .filter(|(_, point)| Arc::strong_count(&point.snapshot) == 1)
                        .min_by_key(|(_, point)| point.expires)
                        .map(|(index, _)| index)
                    else {
                        drop(state);
                        drop(dropped);
                        return Err(Error::resource("all historical read points are in use"));
                    };
                    if let Some(evicted) = state.points.remove(evict) {
                        dropped.push(evicted);
                    }
                }
                // GC needs an interval without retained views. Expiring each point
                // independently could pin the whole store indefinitely under a steady
                // stream of captures, even with a small capacity.
                point.expires = point
                    .expires
                    .min(*state.window.get_or_insert(point.expires));
                state.points.push_back(point);
                Ok(())
            }
        };
        drop(dropped);
        result
    }

    pub(super) fn acquire(&self, id: &str) -> Result<Arc<ReadTransaction>> {
        let mut dropped = Vec::new();
        let found = {
            let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
            let now = Instant::now();
            state.reap_into(now, &mut dropped);
            state
                .points
                .iter()
                .find(|point| point.id == id && !point.expired(now))
                .map(|point| point.snapshot.clone())
        };
        drop(dropped);
        found.ok_or_else(|| Error::new(20301, "HY000", "unknown or expired historical read point"))
    }

    pub(super) fn reap(&self) {
        let mut dropped = Vec::new();
        {
            let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
            state.reap_into(Instant::now(), &mut dropped);
        }
        drop(dropped);
    }

    pub(super) fn drained_window(&self) -> Option<Instant> {
        let mut dropped = Vec::new();
        let window = {
            let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
            let now = Instant::now();
            state.reap_into(now, &mut dropped);
            state
                .window
                .filter(|window| now >= *window && state.points.is_empty())
        };
        drop(dropped);
        window
    }

    pub(super) fn complete_gc_window(&self, window: Instant) {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if state.window == Some(window) {
            state.window = None;
        }
    }
}

impl State {
    fn reap_into(&mut self, now: Instant, dropped: &mut Vec<Point>) {
        // Expired borrowers still count towards capacity until they finish.
        // Drop evicted ReadTransactions outside the lock so ReadTransaction::drop
        // never acquires ColumnProtection while holding ReadPoints.
        let mut idx = 0;
        while idx < self.points.len() {
            let keep =
                !self.points[idx].expired(now) || Arc::strong_count(&self.points[idx].snapshot) > 1;
            if keep {
                idx += 1;
            } else if let Some(point) = self.points.remove(idx) {
                dropped.push(point);
            }
        }
    }
}

impl Point {
    fn expired(&self, now: Instant) -> bool {
        now >= self.expires
    }
}

#[cfg(test)]
#[path = "read_points_tests.rs"]
mod tests;
