//! Bounded pre-lock SQL readiness. This does not change native write options.
use super::{Database, Engine, Error, Permit, Result, WriteTransaction, row_locks, storage};
use crate::rocks::pair_admission::{PairMember, SealedPair};
use crate::types::check_cancel;
use std::{
    collections::VecDeque,
    sync::{
        Arc, Condvar, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

const MAX_TICKETS: usize = 32;
const MAX_BYTES: usize = 256 * 1024;
const TICKET_OVERHEAD: usize = 128;

struct Entry {
    id: u64,
    key: Vec<u8>,
    identity: Option<(u64, u64, String)>,
    bytes: usize,
    // The first ticket's identity names a selected pair; peer is the other
    // ticket. Singles have neither. These identities are not storage permits.
    selected: Option<(u64, Option<u64>)>,
    cancel: Arc<AtomicBool>,
    enqueued: Instant,
    timeout: Duration,
    reservation: Option<PairedWrite>,
    claimed: bool,
    pending: Option<(WriteTransaction, u64)>,
    completion: Option<PairCompletion>,
    publishing: bool,
}

enum PairCompletion {
    Fallback(Box<WriteTransaction>, u64),
    Done(Result<()>),
}

#[derive(Default)]
struct State {
    next: u64,
    entries: VecDeque<Entry>,
    bytes: usize,
    active: usize,
}

#[derive(Default)]
pub(super) struct Ingress {
    state: Mutex<State>,
    changed: Condvar,
    // Explicitly enabled by the embedding Engine owner; default is off.
    pub(super) opt_in: AtomicBool,
}

pub(super) struct Ticket {
    ingress: Arc<Ingress>,
    id: u64,
    pub(super) key: Vec<u8>,
    pub(super) identity: Option<(u64, u64, String)>,
    started: Instant,
    timeout: Duration,
    committed_pair_member: bool,
}

/// A slot from the same Rocks seal and its already admitted SQL row lock.
/// Dropping it releases the seal reference before the SQL permit.
pub(super) struct PairedWrite {
    seal: PairSeal,
    member: PairMember,
    permit: Permit,
}

pub(super) type PairSeal = Arc<Mutex<SealedPair>>;

impl PairedWrite {
    pub(super) fn open(
        self,
        db: &Database,
    ) -> Result<(WriteTransaction, Permit, Option<PairSeal>)> {
        let tx = self
            .seal
            .lock()
            .map_err(|_| storage("paired write seal poisoned"))?
            .begin_member(db, &self.member)
            .and_then(|writer| writer.into_sync_transaction())
            .map_err(storage)?;
        let mut permit = self.permit;
        permit.may_publish = true;
        #[cfg(test)]
        super::TEST_LAST_WRITE_SHARED.with(|value| value.set(Some(true)));
        Ok((tx, permit, Some(self.seal)))
    }
}

impl Ticket {
    pub(super) fn remaining(&self) -> Duration {
        self.timeout.saturating_sub(self.started.elapsed())
    }

    pub(super) fn mark_pair_member_committed(&mut self) {
        self.committed_pair_member = true;
    }

    #[cfg(test)]
    fn selection(&self) -> (u64, Option<u64>) {
        let state = self.ingress.state.lock().unwrap();
        state.entries[state.position(self.id)].selected.unwrap()
    }

    pub(super) fn take_pair(&self, engine: &Arc<Engine>) -> Result<Option<PairedWrite>> {
        let mut state = self
            .ingress
            .state
            .lock()
            .map_err(|_| storage("ready ingress lock poisoned"))?;
        let index = state.position(self.id);
        let entry = &state.entries[index];
        if entry.cancel.load(Ordering::Acquire)
            || entry.enqueued.elapsed() >= entry.timeout
            || engine.stopped.load(Ordering::Acquire)
        {
            state.decline(index);
            return Ok(None);
        }
        if let Some(reservation) = state.entries[index].reservation.take() {
            state.entries[index].claimed = true;
            return Ok(Some(reservation));
        }
        let Some((_, Some(peer))) = state.entries[index].selected else {
            return Ok(None);
        };
        let other = state.position(peer);
        let first = index.min(other);
        let second = index.max(other);
        // Both tickets arrived before either requested a business lock.
        let pair = [&state.entries[first], &state.entries[second]];
        if pair.iter().any(|entry| {
            entry.claimed
                || entry.cancel.load(Ordering::Acquire)
                || entry.enqueued.elapsed() >= entry.timeout
        }) {
            state.decline(index);
            return Ok(None);
        }
        let Some([a, b]) = engine.try_reserve_ready_pair(
            pair.map(|entry| (entry.key.as_slice(), entry.cancel.as_ref())),
        )?
        else {
            state.decline(index);
            return Ok(None);
        };
        state.entries[first].reservation = Some(a);
        state.entries[second].reservation = Some(b);
        state.entries[index].claimed = true;
        Ok(state.entries[index].reservation.take())
    }

    pub(super) fn decline_pair(&self) {
        let mut state = self.ingress.state.lock().unwrap_or_else(|e| e.into_inner());
        let index = state.position(self.id);
        state.decline(index);
        self.ingress.changed.notify_all();
    }

    pub(super) fn publish(
        &self,
        engine: &Engine,
        tx: WriteTransaction,
        id: u64,
        seal: Arc<Mutex<SealedPair>>,
    ) -> Result<Option<(WriteTransaction, u64)>> {
        use crate::rocks::pair_admission::PairCommitError;
        use crate::storage::column_layout::{
            HotPairAttemptError, HotPairPreflightError, try_publish_hot_pair,
        };
        let mut state = self.ingress.state.lock().unwrap_or_else(|e| e.into_inner());
        let index = state.position(self.id);
        state.entries[index].pending = Some((tx, id));
        self.ingress.changed.notify_all();
        loop {
            let index = state.position(self.id);
            if let Some(completion) = state.entries[index].completion.take() {
                return match completion {
                    PairCompletion::Fallback(tx, id) => Ok(Some((*tx, id))),
                    PairCompletion::Done(result) => result.map(|()| None),
                };
            }
            if !state.entries[index].publishing {
                let entry = &state.entries[index];
                let expired = entry.enqueued.elapsed() >= entry.timeout;
                let cancelled = entry.cancel.load(Ordering::Acquire);
                let stopped = engine.stopped.load(Ordering::Acquire);
                if expired || cancelled || stopped {
                    let pending = state.entries[index].pending.take();
                    state.decline(index);
                    self.ingress.changed.notify_all();
                    drop(pending);
                    if stopped {
                        return Err(storage("engine stopped; reopen after storage failure"));
                    }
                    if cancelled {
                        return Err(Error::new(1317, "70100", "Query execution was interrupted"));
                    }
                    return Err(Error::new(
                        1205,
                        "HY000",
                        "Lock wait timeout exceeded; try restarting transaction",
                    ));
                }
                let Some((_, Some(peer))) = state.entries[index].selected else {
                    return Ok(state.entries[index].pending.take());
                };
                let other = state.position(peer);
                let peer_entry = &state.entries[other];
                if peer_entry.cancel.load(Ordering::Acquire)
                    || peer_entry.enqueued.elapsed() >= peer_entry.timeout
                    || engine.stopped.load(Ordering::Acquire)
                {
                    state.decline(index);
                    self.ingress.changed.notify_all();
                    return Ok(state.entries[index].pending.take());
                }
                if state.entries[other].pending.is_some() {
                    let first = index.min(other);
                    let second = index.max(other);
                    let (a, a_id) = state.entries[first].pending.take().unwrap();
                    let (b, b_id) = state.entries[second].pending.take().unwrap();
                    state.entries[first].publishing = true;
                    state.entries[second].publishing = true;
                    let first_id = state.entries[first].id;
                    let second_id = state.entries[second].id;
                    let identity = state.entries[first]
                        .identity
                        .clone()
                        .expect("paired SQL identity");
                    let mut guard = PublishingGuard {
                        ingress: self.ingress.clone(),
                        ids: [first_id, second_id],
                        armed: true,
                    };
                    drop(state);
                    let outcome = {
                        let seal = seal.lock().unwrap_or_else(|e| e.into_inner());
                        try_publish_hot_pair(
                            &engine.db,
                            &seal,
                            a,
                            b,
                            identity.0,
                            &identity.2,
                            [a_id, b_id],
                        )
                    };
                    let pair = match outcome {
                        Ok(_) => [PairCompletion::Done(Ok(())), PairCompletion::Done(Ok(()))],
                        Err(HotPairAttemptError::Preflight {
                            error: HotPairPreflightError::Ineligible(_),
                            transactions,
                        }) => {
                            let (a, b) = *transactions;
                            [
                                PairCompletion::Fallback(Box::new(a), a_id),
                                PairCompletion::Fallback(Box::new(b), b_id),
                            ]
                        }
                        Err(HotPairAttemptError::Preflight {
                            error: HotPairPreflightError::Storage(error),
                            ..
                        }) => {
                            let msg = error.to_string();
                            [
                                PairCompletion::Done(Err(storage(msg.clone()))),
                                PairCompletion::Done(Err(storage(msg))),
                            ]
                        }
                        Err(HotPairAttemptError::Commit(error)) => {
                            let rejected = |message: String| {
                                Error::new(1105, "HY000", format!("commit rejected: {message}"))
                            };
                            let unknown = |id, message: String| {
                                storage(format!("commit outcome unknown txn_id={id}: {message}"))
                            };
                            match error {
                                PairCommitError::Rejected(e) => {
                                    let msg = e.to_string();
                                    [
                                        PairCompletion::Done(Err(rejected(msg.clone()))),
                                        PairCompletion::Done(Err(rejected(msg))),
                                    ]
                                }
                                PairCommitError::FirstUnknown { first, second } => [
                                    PairCompletion::Done(Err(unknown(a_id, first.to_string()))),
                                    PairCompletion::Done(Err(rejected(second.to_string()))),
                                ],
                                PairCommitError::BothUnknown(e) => {
                                    let msg = e.to_string();
                                    [
                                        PairCompletion::Done(Err(unknown(a_id, msg.clone()))),
                                        PairCompletion::Done(Err(unknown(b_id, msg))),
                                    ]
                                }
                            }
                        }
                    };
                    state = self.ingress.state.lock().unwrap_or_else(|e| e.into_inner());
                    for (slot, result) in [first_id, second_id].into_iter().zip(pair) {
                        let pos = state.position(slot);
                        state.entries[pos].completion = Some(result);
                    }
                    guard.armed = false;
                    self.ingress.changed.notify_all();
                    continue;
                }
            }
            state = self
                .ingress
                .changed
                .wait_timeout(state, Duration::from_millis(10))
                .unwrap_or_else(|e| e.into_inner())
                .0;
        }
    }
}

struct PublishingGuard {
    ingress: Arc<Ingress>,
    ids: [u64; 2],
    armed: bool,
}
impl Drop for PublishingGuard {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        let mut state = self.ingress.state.lock().unwrap_or_else(|e| e.into_inner());
        for id in self.ids {
            if let Some(entry) = state.entries.iter_mut().find(|entry| entry.id == id) {
                entry.completion = Some(PairCompletion::Done(Err(storage(
                    "paired commit outcome unknown after publisher exit",
                ))));
            }
        }
        self.ingress.changed.notify_all();
    }
}

impl State {
    fn position(&self, id: u64) -> usize {
        self.entries
            .iter()
            .position(|entry| entry.id == id)
            .expect("live readiness ticket")
    }

    fn decline(&mut self, index: usize) {
        let entry = &mut self.entries[index];
        drop(entry.reservation.take());
        if let Some((_, Some(peer))) = entry.selected {
            entry.selected = Some((entry.id, None));
            let other = self.position(peer);
            let entry = &mut self.entries[other];
            drop(entry.reservation.take());
            entry.selected = Some((entry.id, None));
        }
    }
}

impl Engine {
    fn try_reserve_ready_pair(
        self: &Arc<Self>,
        keys: [(&[u8], &AtomicBool); 2],
    ) -> Result<Option<[PairedWrite; 2]>> {
        let try_row = |(key, cancel): (&[u8], &AtomicBool)| {
            let logical = Arc::new(self.logical_locks.transaction()?);
            match logical.acquire(
                row_locks::Lock::Row(key.to_vec()),
                cancel,
                Some(&self.stopped),
                Duration::ZERO,
                true,
            ) {
                Ok(()) => Ok(Some(logical)),
                Err(error) if error.code == 1205 || error.code == 1317 => Ok(None),
                Err(error) => Err(error),
            }
        };
        let Some(first) = try_row(keys[0])? else {
            return Ok(None);
        };
        let Some(second) = try_row(keys[1])? else {
            return Ok(None);
        };
        let mut gate = match self.write_gate.try_lock() {
            Ok(gate) => gate,
            Err(std::sync::TryLockError::WouldBlock) => return Ok(None),
            Err(std::sync::TryLockError::Poisoned(_)) => {
                return Err(storage("write gate lock poisoned"));
            }
        };
        if gate.shared != 0
            || gate.waiting_exclusive != 0
            || self.writing.load(Ordering::Acquire)
            || self.stopped.load(Ordering::Acquire)
        {
            return Ok(None);
        }
        gate.shared = 2;
        gate.paired = true;
        let _ = self
            .cache_epoch
            .fetch_update(Ordering::SeqCst, Ordering::SeqCst, |v| v.checked_add(1));
        drop(gate);
        let permits = [first, second].map(|logical| Permit {
            engine: self.clone(),
            shared: true,
            may_publish: false,
            _logical: logical,
        });

        let Some(seal) = self.db.try_seal_pair(&self.stopped).map_err(storage)? else {
            return Ok(None);
        };
        let [first, second] = seal.members().map_err(storage)?;
        let seal = Arc::new(Mutex::new(seal));
        let [a, b] = permits;
        Ok(Some([
            PairedWrite {
                seal: seal.clone(),
                member: first,
                permit: a,
            },
            PairedWrite {
                seal,
                member: second,
                permit: b,
            },
        ]))
    }
}

impl Ingress {
    pub(super) fn enabled(&self) -> bool {
        self.opt_in.load(Ordering::Acquire)
    }

    pub(super) fn wake(&self) {
        self.changed.notify_all();
    }

    pub(super) fn enter(
        self: &Arc<Self>,
        key: Vec<u8>,
        identity: Option<(u64, u64, String)>,
        sql_bytes: usize,
        cancel: Arc<AtomicBool>,
        stopped: &AtomicBool,
        timeout: Duration,
    ) -> Result<Option<Ticket>> {
        check_cancel(&cancel)?;
        if stopped.load(Ordering::Acquire) {
            return Err(storage("engine stopped; reopen after storage failure"));
        }
        let Some(bytes) = sql_bytes
            .checked_add(key.len())
            .and_then(|n| n.checked_add(key.len()))
            .and_then(|n| n.checked_add(TICKET_OVERHEAD))
        else {
            return Ok(None);
        };
        let mut state = self
            .state
            .lock()
            .map_err(|_| storage("ready ingress lock poisoned"))?;
        if state.entries.len() >= MAX_TICKETS || bytes > MAX_BYTES.saturating_sub(state.bytes) {
            return Ok(None);
        }
        let Some(id) = state.next.checked_add(1) else {
            return Ok(None);
        };
        state.next = id;
        let started = Instant::now();
        state.bytes += bytes;
        state.entries.push_back(Entry {
            id,
            key,
            identity: identity.clone(),
            bytes,
            selected: None,
            cancel: cancel.clone(),
            enqueued: started,
            timeout,
            reservation: None,
            claimed: false,
            pending: None,
            completion: None,
            publishing: false,
        });
        Self::select(&mut state);
        self.changed.notify_all();
        let mut ticket = Ticket {
            ingress: self.clone(),
            id,
            key: Vec::new(),
            identity,
            started,
            timeout,
            committed_pair_member: false,
        };
        loop {
            let result = check_cancel(&cancel).and_then(|()| {
                if stopped.load(Ordering::Acquire) {
                    Err(storage("engine stopped; reopen after storage failure"))
                } else {
                    Ok(())
                }
            });
            if let Err(error) = result {
                drop(state);
                drop(ticket);
                return Err(error);
            }
            if let Some(entry) = state
                .entries
                .iter()
                .find(|entry| entry.id == id && entry.selected.is_some())
            {
                ticket.key = entry.key.clone();
                return Ok(Some(ticket));
            }
            if started.elapsed() >= timeout {
                drop(state);
                drop(ticket);
                return Err(Error::new(
                    1205,
                    "HY000",
                    "Lock wait timeout exceeded; try restarting transaction",
                ));
            }
            let slice = timeout
                .saturating_sub(started.elapsed())
                .min(Duration::from_millis(10));
            state = match self.changed.wait_timeout(state, slice) {
                Ok((state, _)) => state,
                Err(poisoned) => poisoned.into_inner().0,
            };
        }
    }

    // Only the two consecutive FIFO heads may form a pair. A same-key head
    // runs alone; later requests never overtake it.
    fn select(state: &mut State) {
        if state.active != 0 || state.entries.is_empty() {
            return;
        }
        let first = state.entries[0].id;
        let pair = state
            .entries
            .get(1)
            .filter(|second| {
                second.key != state.entries[0].key && second.identity == state.entries[0].identity
            })
            .map(|second| second.id);
        state.entries[0].selected = Some((first, pair));
        state.active = 1;
        if let Some(second) = pair {
            state.entries[1].selected = Some((first, Some(first)));
            debug_assert_eq!(state.entries[1].id, second);
            state.active = 2;
        }
    }
}

impl Drop for Ticket {
    fn drop(&mut self) {
        let mut state = self.ingress.state.lock().unwrap_or_else(|e| e.into_inner());
        let position = state.position(self.id);
        // An unsuccessful member cannot leave its unclaimed peer slot sealed.
        if !self.committed_pair_member {
            state.decline(position);
        } else if let Some((_, Some(peer))) = state.entries[position].selected {
            let other = state.position(peer);
            let survivor = &mut state.entries[other];
            survivor.selected = Some((survivor.id, None));
        }
        let entry = state.entries.remove(position).expect("ticket present");
        state.bytes -= entry.bytes;
        if entry.selected.is_some() {
            state.active -= 1;
        }
        Ingress::select(&mut state);
        self.ingress.changed.notify_all();
    }
}

#[cfg(test)]
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum TestPoint {
    BeforeClaim,
    AfterClaim,
}

#[cfg(test)]
struct TestPause {
    point: TestPoint,
    arrived: std::sync::mpsc::Sender<()>,
    resume: std::sync::mpsc::Receiver<()>,
}

#[cfg(test)]
thread_local! {
    static TEST_PAUSE: std::cell::RefCell<Option<TestPause>> = const {
        std::cell::RefCell::new(None)
    };
}

#[cfg(test)]
pub(super) fn test_pause(point: TestPoint) -> Result<()> {
    TEST_PAUSE.with(|slot| {
        let mut slot = slot.borrow_mut();
        if slot.as_ref().is_some_and(|hook| hook.point == point) {
            let hook = slot.take().expect("matching test pause");
            hook.arrived.send(()).map_err(storage)?;
            hook.resume
                .recv_timeout(Duration::from_secs(10))
                .map_err(storage)?;
        }
        Ok(())
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::{Engine, Session, TEST_SQL_STAGING, TestSqlStagingHook};
    use crate::kv::ReadableDatabase;
    use crate::types::{Cell, Reply};
    use std::sync::mpsc;

    fn sql(session: &mut Session, statement: &str) -> Reply {
        session.execute(statement, &[], false).unwrap()
    }

    fn setup(name: &str) -> (std::path::PathBuf, Arc<Engine>, Session) {
        let path = std::env::temp_dir().join(format!(
            "mors-ready-{name}-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let engine = Engine::open_column_candidate(&path).unwrap();
        engine.column_maintenance.as_ref().unwrap().stop_for_test();
        let mut session = engine.session();
        sql(
            &mut session,
            "SET SESSION transaction_isolation = 'READ-COMMITTED'",
        );
        sql(
            &mut session,
            "CREATE TABLE t(id INT PRIMARY KEY, k INT NOT NULL)",
        );
        sql(&mut session, "INSERT INTO t VALUES(1,10),(2,20),(3,30)");
        engine.set_paired_wal_publication(true);
        (path, engine, session)
    }

    fn wait_entries(engine: &Engine, count: usize) {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            if engine.ready_ingress.state.lock().unwrap().entries.len() == count {
                return;
            }
            assert!(Instant::now() < deadline, "expected {count} tickets");
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    #[test]
    fn ready_update_excludes_effectful_and_cross_row_expressions() {
        let (path, engine, mut session) = setup("expressions");
        for (statement, expected) in [
            ("UPDATE t SET k=k+1 WHERE id=1", true),
            ("UPDATE t SET k=`k`+1 WHERE id=1", true),
            ("UPDATE t SET k=12 WHERE id=1", true),
            ("UPDATE t SET k=@x WHERE id=1", false),
            ("UPDATE t SET k=k+(@x*2) WHERE id=1", false),
            ("UPDATE t SET k=@@autocommit WHERE id=1", false),
            ("UPDATE t SET k=RAND() WHERE id=1", false),
            ("UPDATE t SET k=(SELECT 1) WHERE id=1", false),
            ("UPDATE t SET id=2 WHERE id=1", false),
        ] {
            let command = crate::sql::compile(statement, &[], false).unwrap();
            assert_eq!(
                super::super::row_lock_sql::ready_update(&session, &command)
                    .unwrap()
                    .is_some(),
                expected,
                "{statement}"
            );
        }
        sql(&mut session, "SET @x=42");
        sql(&mut session, "UPDATE t SET k=@x WHERE id=1");
        assert_eq!(
            sql(&mut session, "SELECT k FROM t WHERE id=1").rows,
            vec![vec![Cell::Int(42)]]
        );
        drop(session);
        drop(engine);
        std::fs::remove_dir_all(path).unwrap();
    }

    type Writer = (
        std::thread::JoinHandle<Result<Reply>>,
        Arc<AtomicBool>,
        mpsc::Receiver<(u64, crate::rocks::TestSqlStaging)>,
        mpsc::Sender<()>,
    );
    fn writer(engine: &Arc<Engine>, id: i32, pause: bool) -> Writer {
        let mut session = engine.session();
        sql(
            &mut session,
            "SET SESSION transaction_isolation = 'READ-COMMITTED'",
        );
        let cancel = session.cancel.clone();
        let (ready, received) = mpsc::channel();
        let (resume, wait) = mpsc::channel();
        let thread = std::thread::spawn(move || {
            if pause {
                crate::rocks::TEST_RECORD_COLUMN_LOCKS.with(|armed| armed.set(true));
                TEST_SQL_STAGING.with(|slot| {
                    *slot.borrow_mut() = Some(TestSqlStagingHook {
                        ready,
                        resume: wait,
                    })
                });
            }
            session.execute(&format!("UPDATE t SET k=k+1 WHERE id={id}"), &[], false)
        });
        (thread, cancel, received, resume)
    }

    #[test]
    fn session_pair_waits_for_one_real_wal_sync() {
        let (path, engine, mut setup) = setup("pair-wal");
        let leader = writer(&engine, 1, true);
        leader.2.recv_timeout(Duration::from_secs(10)).unwrap();
        let (entered, boundary) = mpsc::channel();
        let (done, results) = mpsc::channel();
        let mut workers = Vec::new();
        let mut releases = Vec::new();
        let mut cancels = Vec::new();
        for id in [2, 3] {
            let mut session = engine.session();
            sql(
                &mut session,
                "SET SESSION transaction_isolation = 'READ-COMMITTED'",
            );
            cancels.push(session.cancel.clone());
            let entered = entered.clone();
            let done = done.clone();
            let (release, wait) = mpsc::channel();
            releases.push(release);
            workers.push(std::thread::spawn(move || {
                crate::rocks::pair_admission::BEFORE_PAIR_FLUSH.with(|slot| {
                    *slot.borrow_mut() = Some(crate::rocks::TestCommitBarrier {
                        entered,
                        resume: wait,
                        fail: false,
                    });
                });
                done.send(session.execute(
                    &format!("UPDATE t SET k=k+1 WHERE id={id}"),
                    &[],
                    false,
                ))
                .unwrap();
            }));
            wait_entries(&engine, id as usize);
        }
        let old = engine.db.begin_read().unwrap();
        leader.3.send(()).unwrap();
        leader.0.join().unwrap().unwrap();
        // The hook is after both native commits and immediately before the
        // single flush_wal(true), on the ordinary Session publication path.
        boundary.recv_timeout(Duration::from_secs(10)).unwrap();
        assert!(results.recv_timeout(Duration::from_millis(100)).is_err());
        assert!(engine.db.test_latest_gate_is_closed());
        let view = super::super::View::Read(&old, 0, None);
        let _access = view.column_access();
        let rows = view
            .rows("default.t", &AtomicBool::new(false), None)
            .unwrap();
        assert_eq!(
            rows.into_iter().map(|(_, row)| row).collect::<Vec<_>>(),
            vec![
                vec![Cell::Int(1), Cell::Int(10)],
                vec![Cell::Int(2), Cell::Int(20)],
                vec![Cell::Int(3), Cell::Int(30)]
            ]
        );
        drop(_access);
        let reader_engine = engine.clone();
        let (reading, read_entered) = mpsc::channel();
        let (read_done, read_result) = mpsc::channel();
        let reader = std::thread::spawn(move || {
            crate::rocks::TEST_SNAPSHOT_ENTERED.with(|slot| *slot.borrow_mut() = Some(reading));
            read_done.send(reader_engine.db.begin_read()).unwrap();
        });
        read_entered.recv_timeout(Duration::from_secs(5)).unwrap();
        assert!(
            read_result
                .recv_timeout(Duration::from_millis(100))
                .is_err()
        );
        for cancel in cancels {
            cancel.store(true, Ordering::Release);
        }
        for release in releases {
            let _ = release.send(());
        }
        for _ in 0..2 {
            results
                .recv_timeout(Duration::from_secs(10))
                .unwrap()
                .unwrap();
        }
        drop(
            read_result
                .recv_timeout(Duration::from_secs(10))
                .unwrap()
                .unwrap(),
        );
        reader.join().unwrap();
        for worker in workers {
            worker.join().unwrap();
        }
        assert_eq!(
            sql(&mut setup, "SELECT id,k FROM t ORDER BY id").rows,
            vec![
                vec![Cell::Int(1), Cell::Int(11)],
                vec![Cell::Int(2), Cell::Int(21)],
                vec![Cell::Int(3), Cell::Int(31)]
            ]
        );
        drop(old);
        drop(setup);
        drop(engine);
        let reopened = Engine::open_column_candidate(&path).unwrap();
        let mut session = reopened.session();
        assert_eq!(
            sql(&mut session, "SELECT id,k FROM t ORDER BY id").rows,
            vec![
                vec![Cell::Int(1), Cell::Int(11)],
                vec![Cell::Int(2), Cell::Int(21)],
                vec![Cell::Int(3), Cell::Int(31)]
            ]
        );
        drop(session);
        drop(reopened);
        std::fs::remove_dir_all(path).unwrap();
    }

    #[test]
    fn session_staged_peer_cancel_preserves_survivor() {
        let (path, engine, mut setup) = setup("staged-cancel");
        let leader = writer(&engine, 1, true);
        leader.2.recv_timeout(Duration::from_secs(10)).unwrap();
        let first = writer(&engine, 2, true);
        wait_entries(&engine, 2);
        let second = writer(&engine, 3, true);
        wait_entries(&engine, 3);
        leader.3.send(()).unwrap();
        leader.0.join().unwrap().unwrap();
        first.2.recv_timeout(Duration::from_secs(10)).unwrap();
        second.2.recv_timeout(Duration::from_secs(10)).unwrap();
        first.3.send(()).unwrap();
        let deadline = Instant::now() + Duration::from_secs(10);
        while !engine
            .ready_ingress
            .state
            .lock()
            .unwrap()
            .entries
            .iter()
            .any(|e| e.pending.is_some())
        {
            assert!(Instant::now() < deadline);
            std::thread::yield_now();
        }
        second.1.store(true, Ordering::Release);
        second.3.send(()).unwrap();
        assert_eq!(second.0.join().unwrap().unwrap_err().code, 1317);
        first.0.join().unwrap().unwrap();
        assert_eq!(
            sql(&mut setup, "SELECT id,k FROM t ORDER BY id").rows,
            vec![
                vec![Cell::Int(1), Cell::Int(11)],
                vec![Cell::Int(2), Cell::Int(21)],
                vec![Cell::Int(3), Cell::Int(30)]
            ]
        );
        drop(setup);
        drop(engine);
        std::fs::remove_dir_all(path).unwrap();
    }

    #[test]
    fn session_constraint_failure_wakes_staged_peer() {
        let (path, engine, mut setup) = setup("constraint");
        let leader = writer(&engine, 1, true);
        leader.2.recv_timeout(Duration::from_secs(10)).unwrap();
        let first = writer(&engine, 2, true);
        wait_entries(&engine, 2);
        let mut session = engine.session();
        sql(
            &mut session,
            "SET SESSION transaction_isolation = 'READ-COMMITTED'",
        );
        let (arrived, ready) = mpsc::channel();
        let (resume, wait) = mpsc::channel();
        let second = std::thread::spawn(move || {
            TEST_PAUSE.with(|slot| {
                *slot.borrow_mut() = Some(TestPause {
                    point: TestPoint::AfterClaim,
                    arrived,
                    resume: wait,
                })
            });
            session.execute("UPDATE t SET k=NULL WHERE id=3", &[], false)
        });
        wait_entries(&engine, 3);
        leader.3.send(()).unwrap();
        leader.0.join().unwrap().unwrap();
        first.2.recv_timeout(Duration::from_secs(10)).unwrap();
        ready.recv_timeout(Duration::from_secs(10)).unwrap();
        first.3.send(()).unwrap();
        let deadline = Instant::now() + Duration::from_secs(10);
        while !engine
            .ready_ingress
            .state
            .lock()
            .unwrap()
            .entries
            .iter()
            .any(|e| e.pending.is_some())
        {
            assert!(Instant::now() < deadline);
            std::thread::yield_now();
        }
        resume.send(()).unwrap();
        assert_eq!(second.join().unwrap().unwrap_err().code, 3819);
        first.0.join().unwrap().unwrap();
        assert_eq!(
            sql(&mut setup, "SELECT k FROM t WHERE id=2").rows,
            vec![vec![Cell::Int(21)]]
        );
        assert_eq!(
            sql(&mut setup, "SELECT k FROM t WHERE id=3").rows,
            vec![vec![Cell::Int(30)]]
        );
        drop(setup);
        drop(engine);
        std::fs::remove_dir_all(path).unwrap();
    }

    #[test]
    fn session_ineligible_cold_rows_return_original_transactions() {
        let (path, engine, mut setup) = setup("cold-fallback");
        super::super::column_concurrency_tests::seal(&engine);
        let leader = writer(&engine, 1, true);
        leader.2.recv_timeout(Duration::from_secs(10)).unwrap();
        let first = writer(&engine, 2, true);
        wait_entries(&engine, 2);
        let second = writer(&engine, 3, true);
        wait_entries(&engine, 3);
        leader.3.send(()).unwrap();
        leader.0.join().unwrap().unwrap();
        let (first_id, _) = first.2.recv_timeout(Duration::from_secs(10)).unwrap();
        let (second_id, _) = second.2.recv_timeout(Duration::from_secs(10)).unwrap();
        assert_ne!(first_id, second_id);
        first.3.send(()).unwrap();
        second.3.send(()).unwrap();
        first.0.join().unwrap().unwrap();
        second.0.join().unwrap().unwrap();
        let view = crate::storage::column_mvcc::Publisher::open(&engine.db)
            .unwrap()
            .read_view()
            .unwrap();
        assert!(view.committed_transaction(first_id).unwrap().is_some());
        assert!(view.committed_transaction(second_id).unwrap().is_some());
        drop(view);
        assert_eq!(
            sql(&mut setup, "SELECT id,k FROM t ORDER BY id").rows,
            vec![
                vec![Cell::Int(1), Cell::Int(11)],
                vec![Cell::Int(2), Cell::Int(21)],
                vec![Cell::Int(3), Cell::Int(31)]
            ]
        );
        drop(setup);
        drop(engine);
        std::fs::remove_dir_all(path).unwrap();
    }

    #[test]
    fn session_different_tables_do_not_pair() {
        let (path, engine, mut setup) = setup("different-tables");
        sql(&mut setup, "CREATE TABLE other(id INT PRIMARY KEY, k INT)");
        sql(&mut setup, "INSERT INTO other VALUES(3,30)");
        let leader = writer(&engine, 1, true);
        leader.2.recv_timeout(Duration::from_secs(10)).unwrap();
        let first = writer(&engine, 2, true);
        wait_entries(&engine, 2);
        let mut session = engine.session();
        sql(
            &mut session,
            "SET SESSION transaction_isolation = 'READ-COMMITTED'",
        );
        let other = std::thread::spawn(move || {
            session.execute("UPDATE other SET k=k+1 WHERE id=3", &[], false)
        });
        wait_entries(&engine, 3);
        leader.3.send(()).unwrap();
        leader.0.join().unwrap().unwrap();
        first.2.recv_timeout(Duration::from_secs(10)).unwrap();
        {
            let state = engine.ready_ingress.state.lock().unwrap();
            assert_eq!(state.active, 1);
            assert!(state.entries[0].selected.unwrap().1.is_none());
            assert!(state.entries[1].selected.is_none());
        }
        first.3.send(()).unwrap();
        first.0.join().unwrap().unwrap();
        other.join().unwrap().unwrap();
        assert_eq!(
            sql(&mut setup, "SELECT k FROM other WHERE id=3").rows,
            vec![vec![Cell::Int(31)]]
        );
        drop(setup);
        drop(engine);
        std::fs::remove_dir_all(path).unwrap();
    }

    #[test]
    fn session_pair_distributes_unknown_by_native_slot() {
        for both in [false, true] {
            let (path, engine, setup) = setup(if both {
                "both-unknown"
            } else {
                "first-unknown"
            });
            let leader = writer(&engine, 1, true);
            leader.2.recv_timeout(Duration::from_secs(10)).unwrap();
            let (done, results) = mpsc::channel();
            let (boundary, boundary_result) = mpsc::channel();
            let mut workers = Vec::new();
            for id in [2, 3] {
                let mut session = engine.session();
                sql(
                    &mut session,
                    "SET SESSION transaction_isolation = 'READ-COMMITTED'",
                );
                let done = done.clone();
                let boundary = boundary.clone();
                workers.push(std::thread::spawn(move || {
                    if both {
                        let (resume, wait) = mpsc::channel();
                        resume.send(()).unwrap();
                        crate::rocks::pair_admission::BEFORE_PAIR_FLUSH.with(|slot| {
                            *slot.borrow_mut() = Some(crate::rocks::TestCommitBarrier {
                                entered: boundary,
                                resume: wait,
                                fail: true,
                            });
                        });
                    } else {
                        crate::rocks::pair_admission::FAIL_PAIR_AFTER_FIRST
                            .with(|flag| flag.set(true));
                    }
                    done.send((
                        id,
                        session.execute(&format!("UPDATE t SET k=k+1 WHERE id={id}"), &[], false),
                    ))
                    .unwrap();
                }));
                wait_entries(&engine, id as usize);
            }
            leader.3.send(()).unwrap();
            leader.0.join().unwrap().unwrap();
            if both {
                boundary_result
                    .recv_timeout(Duration::from_secs(10))
                    .unwrap();
            }
            let mut errors = std::collections::BTreeMap::new();
            for _ in 0..2 {
                let (id, result) = results.recv_timeout(Duration::from_secs(10)).unwrap();
                errors.insert(id, result.unwrap_err());
            }
            assert!(errors[&2].message.contains("commit outcome unknown"));
            if both {
                assert!(errors[&3].message.contains("commit outcome unknown"));
            } else {
                assert!(errors[&3].message.contains("commit rejected"));
            }
            assert!(engine.db.begin_read().is_err());
            for worker in workers {
                worker.join().unwrap();
            }
            drop(setup);
            drop(engine);
            let reopened = Engine::open_column_candidate(&path).unwrap();
            let mut session = reopened.session();
            let rows = sql(&mut session, "SELECT id,k FROM t ORDER BY id").rows;
            assert!(
                rows == vec![
                    vec![Cell::Int(1), Cell::Int(11)],
                    vec![Cell::Int(2), Cell::Int(20)],
                    vec![Cell::Int(3), Cell::Int(30)]
                ] || rows
                    == vec![
                        vec![Cell::Int(1), Cell::Int(11)],
                        vec![Cell::Int(2), Cell::Int(21)],
                        vec![Cell::Int(3), Cell::Int(30)]
                    ]
                    || (both
                        && rows
                            == vec![
                                vec![Cell::Int(1), Cell::Int(11)],
                                vec![Cell::Int(2), Cell::Int(21)],
                                vec![Cell::Int(3), Cell::Int(31)]
                            ])
            );
            drop(session);
            drop(reopened);
            std::fs::remove_dir_all(path).unwrap();
        }
    }

    #[test]
    fn session_pair_process_kill_recovers_valid_prefix() {
        const PATH_ENV: &str = "MORS_TEST_SESSION_PAIR_KILL_PATH";
        const MODE_ENV: &str = "MORS_TEST_SESSION_PAIR_KILL_MODE";
        if let Some(path) = std::env::var_os(PATH_ENV) {
            let path = std::path::PathBuf::from(path);
            let after = std::env::var(MODE_ENV).unwrap() == "after";
            let engine = Engine::open_column_candidate(&path).unwrap();
            engine.column_maintenance.as_ref().unwrap().stop_for_test();
            engine.set_paired_wal_publication(true);
            let leader = writer(&engine, 1, true);
            leader.2.recv_timeout(Duration::from_secs(10)).unwrap();
            let (entered, boundary) = mpsc::channel();
            let mut releases = Vec::new();
            let mut workers = Vec::new();
            for id in [2, 3] {
                let mut session = engine.session();
                sql(
                    &mut session,
                    "SET SESSION transaction_isolation = 'READ-COMMITTED'",
                );
                let entered = entered.clone();
                let (release, wait) = mpsc::channel();
                releases.push(release);
                workers.push(std::thread::spawn(move || {
                    let hook = crate::rocks::TestCommitBarrier {
                        entered,
                        resume: wait,
                        fail: false,
                    };
                    if after {
                        crate::rocks::pair_admission::AFTER_PAIR_FLUSH
                            .with(|slot| *slot.borrow_mut() = Some(hook));
                    } else {
                        crate::rocks::pair_admission::BEFORE_PAIR_FLUSH
                            .with(|slot| *slot.borrow_mut() = Some(hook));
                    }
                    session.execute(&format!("UPDATE t SET k=k+1 WHERE id={id}"), &[], false)
                }));
                wait_entries(&engine, id as usize);
            }
            leader.3.send(()).unwrap();
            leader.0.join().unwrap().unwrap();
            boundary.recv_timeout(Duration::from_secs(10)).unwrap();
            std::fs::write(path.join("pair-kill-ready"), b"ready").unwrap();
            // Retain both release senders until the parent kills this process.
            let _keep = (releases, workers);
            loop {
                std::thread::park();
            }
        }
        for mode in ["before", "after"] {
            let (path, engine, setup) = setup(&format!("kill-{mode}"));
            drop(setup);
            drop(engine);
            let mut child = std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "engine::ready_ingress::tests::session_pair_process_kill_recovers_valid_prefix",
                ])
                .env(PATH_ENV, &path)
                .env(MODE_ENV, mode)
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .spawn()
                .unwrap();
            let deadline = Instant::now() + Duration::from_secs(30);
            while !path.join("pair-kill-ready").exists() {
                assert!(
                    child.try_wait().unwrap().is_none(),
                    "child exited before {mode} checkpoint"
                );
                if Instant::now() >= deadline {
                    child.kill().unwrap();
                    child.wait().unwrap();
                    panic!("child timed out before {mode} checkpoint");
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            child.kill().unwrap();
            child.wait().unwrap();
            let reopened = Engine::open_column_candidate(&path).unwrap();
            let mut session = reopened.session();
            let rows = sql(&mut session, "SELECT id,k FROM t ORDER BY id").rows;
            let old = vec![
                vec![Cell::Int(1), Cell::Int(11)],
                vec![Cell::Int(2), Cell::Int(20)],
                vec![Cell::Int(3), Cell::Int(30)],
            ];
            let first = vec![
                vec![Cell::Int(1), Cell::Int(11)],
                vec![Cell::Int(2), Cell::Int(21)],
                vec![Cell::Int(3), Cell::Int(30)],
            ];
            let both = vec![
                vec![Cell::Int(1), Cell::Int(11)],
                vec![Cell::Int(2), Cell::Int(21)],
                vec![Cell::Int(3), Cell::Int(31)],
            ];
            assert!(
                rows == both || (mode == "before" && (rows == old || rows == first)),
                "{mode}: {rows:?}"
            );
            assert_eq!(
                sql(&mut session, "SELECT k FROM t WHERE id=2").rows,
                vec![vec![rows[1][1].clone()]]
            );
            assert_eq!(
                sql(&mut session, "SELECT k FROM t WHERE id=3").rows,
                vec![vec![rows[2][1].clone()]]
            );
            drop(session);
            drop(reopened);
            std::fs::remove_dir_all(path).unwrap();
        }
    }

    #[test]
    fn selected_peer_drop_downgrades_survivor() {
        let ingress = Arc::new(Ingress::default());
        let stopped = Arc::new(AtomicBool::new(false));
        let leader = ingress
            .enter(
                vec![0],
                None,
                1,
                Arc::new(AtomicBool::new(false)),
                &stopped,
                Duration::from_secs(10),
            )
            .unwrap()
            .unwrap();
        let (send, receive) = mpsc::channel();
        let mut threads = Vec::new();
        for key in [1, 2] {
            let ingress = ingress.clone();
            let stopped = stopped.clone();
            let send = send.clone();
            threads.push(std::thread::spawn(move || {
                let ticket = ingress
                    .enter(
                        vec![key],
                        None,
                        1,
                        Arc::new(AtomicBool::new(false)),
                        &stopped,
                        Duration::from_secs(10),
                    )
                    .unwrap()
                    .unwrap();
                assert!(send.send(ticket).is_ok());
            }));
        }
        let deadline = Instant::now() + Duration::from_secs(10);
        while ingress.state.lock().unwrap().entries.len() != 3 {
            assert!(Instant::now() < deadline);
            std::thread::yield_now();
        }
        drop(leader);
        let first = receive.recv_timeout(Duration::from_secs(10)).unwrap();
        let second = receive.recv_timeout(Duration::from_secs(10)).unwrap();
        assert_eq!(first.selection().1, Some(second.id));
        drop(second);
        let survivor = first.selection();
        assert_eq!(survivor, (first.id, None));
        drop(first);
        for thread in threads {
            thread.join().unwrap();
        }
        let state = ingress.state.lock().unwrap();
        assert_eq!((state.active, state.bytes, state.entries.len()), (0, 0, 0));
    }

    #[test]
    fn session_fifo_pair_executes_real_updates() {
        let (path, engine, mut setup) = setup("pair");
        let leader = writer(&engine, 1, true);
        leader.2.recv_timeout(Duration::from_secs(10)).unwrap();
        let first = writer(&engine, 2, true);
        wait_entries(&engine, 2);
        let second = writer(&engine, 3, true);
        wait_entries(&engine, 3);
        {
            let state = engine.ready_ingress.state.lock().unwrap();
            assert_eq!(state.active, 1);
            assert!(
                state
                    .entries
                    .iter()
                    .skip(1)
                    .all(|entry| entry.selected.is_none())
            );
            // A separate transaction can take each queued row now: neither
            // waiting Session owns its business row lock.
            for entry in state.entries.iter().skip(1) {
                let tx = engine.logical_locks.transaction().unwrap();
                tx.acquire(
                    crate::engine::row_locks::Lock::Row(entry.key.clone()),
                    &AtomicBool::new(false),
                    None,
                    Duration::ZERO,
                    true,
                )
                .unwrap();
            }
        }
        leader.3.send(()).unwrap();
        leader.0.join().unwrap().unwrap();
        first.2.recv_timeout(Duration::from_secs(10)).unwrap();
        second.2.recv_timeout(Duration::from_secs(10)).unwrap();
        {
            let state = engine.ready_ingress.state.lock().unwrap();
            assert_eq!(state.active, 2);
            let a = &state.entries[0];
            let b = &state.entries[1];
            assert_ne!(a.key, b.key);
            assert_eq!(a.selected, Some((a.id, Some(b.id))));
            assert_eq!(b.selected, Some((a.id, Some(a.id))));
        }
        {
            let gate = engine.write_gate.lock().unwrap();
            assert!(gate.paired);
            assert_eq!(gate.shared, 2);
        }
        assert!(engine.db.test_pair_is_sealed());
        let cancel = AtomicBool::new(false);
        let third = Arc::new(engine.logical_locks.transaction().unwrap());
        third
            .acquire(
                row_locks::Lock::Row(b"third-writer".to_vec()),
                &cancel,
                None,
                Duration::ZERO,
                true,
            )
            .unwrap();
        let error = engine
            .write_wait(&cancel, Duration::ZERO, third, true)
            .err()
            .expect("third SQL writer must stay outside the pair");
        assert_eq!(error.code, 1205);
        first.3.send(()).unwrap();
        second.3.send(()).unwrap();
        first.0.join().unwrap().unwrap();
        second.0.join().unwrap().unwrap();
        wait_entries(&engine, 0);
        assert!(!engine.db.test_pair_is_sealed());
        {
            let gate = engine.write_gate.lock().unwrap();
            assert!(!gate.paired);
            assert_eq!(gate.shared, 0);
        }
        assert_eq!(
            sql(&mut setup, "SELECT id,k FROM t ORDER BY id").rows,
            vec![
                vec![Cell::Int(1), Cell::Int(11)],
                vec![Cell::Int(2), Cell::Int(21)],
                vec![Cell::Int(3), Cell::Int(31)]
            ]
        );
        drop(setup);
        drop(engine);
        std::fs::remove_dir_all(path).unwrap();
    }

    #[test]
    fn pair_declines_if_either_admission_layer_is_busy() {
        let (path, engine, session) = setup("busy");
        let cancel = AtomicBool::new(false);
        let keys = [
            (b"pair-a".as_slice(), &cancel),
            (b"pair-b".as_slice(), &cancel),
        ];

        // An ordinary SQL writer owns its permit and has yet to open Rocks.
        engine.write_gate.lock().unwrap().shared = 1;
        let pending_sql = Permit {
            engine: engine.clone(),
            shared: true,
            may_publish: false,
            _logical: Arc::new(engine.logical_locks.transaction().unwrap()),
        };
        assert!(engine.try_reserve_ready_pair(keys).unwrap().is_none());
        assert!(!engine.db.test_pair_is_sealed());
        assert_eq!(engine.write_gate.lock().unwrap().shared, 1);
        drop(pending_sql);

        // A storage owner can use Rocks without holding a SQL permit.
        let native = engine.db.begin_write().unwrap();
        assert!(engine.try_reserve_ready_pair(keys).unwrap().is_none());
        {
            let gate = engine.write_gate.lock().unwrap();
            assert_eq!(gate.shared, 0);
            assert!(!gate.paired);
        }
        drop(native);

        let pair = engine.try_reserve_ready_pair(keys).unwrap().unwrap();
        assert!(engine.db.test_pair_is_sealed());
        drop(pair);
        assert!(!engine.db.test_pair_is_sealed());
        assert_eq!(engine.write_gate.lock().unwrap().shared, 0);

        drop(session);
        drop(engine);
        std::fs::remove_dir_all(path).unwrap();
    }

    struct PausedWriter {
        thread: std::thread::JoinHandle<()>,
        cancel: Arc<AtomicBool>,
        arrived: mpsc::Receiver<()>,
        resume: mpsc::Sender<()>,
        result: mpsc::Receiver<Result<Reply>>,
    }

    fn paused_writer(
        engine: &Arc<Engine>,
        id: i32,
        point: TestPoint,
        seconds: u32,
    ) -> PausedWriter {
        let mut session = engine.session();
        sql(
            &mut session,
            "SET SESSION transaction_isolation = 'READ-COMMITTED'",
        );
        sql(&mut session, &format!("SET lock_wait_timeout={seconds}"));
        let cancel = session.cancel.clone();
        let (arrived, ready) = mpsc::channel();
        let (resume, wait) = mpsc::channel();
        let (send, result) = mpsc::channel();
        let thread = std::thread::spawn(move || {
            TEST_PAUSE.with(|slot| {
                *slot.borrow_mut() = Some(TestPause {
                    point,
                    arrived,
                    resume: wait,
                });
            });
            let reply = session.execute(&format!("UPDATE t SET k=k+1 WHERE id={id}"), &[], false);
            send.send(reply).unwrap();
        });
        PausedWriter {
            thread,
            cancel,
            arrived: ready,
            resume,
            result,
        }
    }

    #[test]
    fn session_cancel_after_claim_releases_unclaimed_peer() {
        let (path, engine, mut session) = setup("claim-cancel");
        let leader = writer(&engine, 1, true);
        leader.2.recv_timeout(Duration::from_secs(10)).unwrap();
        let first = paused_writer(&engine, 2, TestPoint::AfterClaim, 50);
        wait_entries(&engine, 2);
        let second = paused_writer(&engine, 3, TestPoint::BeforeClaim, 50);
        wait_entries(&engine, 3);
        leader.3.send(()).unwrap();
        leader.0.join().unwrap().unwrap();
        first.arrived.recv_timeout(Duration::from_secs(10)).unwrap();
        second
            .arrived
            .recv_timeout(Duration::from_secs(10))
            .unwrap();
        assert!(engine.db.test_pair_is_sealed());

        first.cancel.store(true, Ordering::Release);
        first.resume.send(()).unwrap();
        let result = first.result.recv_timeout(Duration::from_secs(10)).unwrap();
        assert_eq!(result.unwrap_err().code, 1317);
        first.thread.join().unwrap();
        assert!(!engine.db.test_pair_is_sealed());
        {
            let gate = engine.write_gate.lock().unwrap();
            assert_eq!(gate.shared, 0);
            assert!(!gate.paired);
        }

        second.resume.send(()).unwrap();
        second
            .result
            .recv_timeout(Duration::from_secs(10))
            .unwrap()
            .unwrap();
        second.thread.join().unwrap();
        wait_entries(&engine, 0);
        assert_eq!(
            sql(&mut session, "SELECT id,k FROM t ORDER BY id").rows,
            vec![
                vec![Cell::Int(1), Cell::Int(11)],
                vec![Cell::Int(2), Cell::Int(20)],
                vec![Cell::Int(3), Cell::Int(31)],
            ],
        );
        drop(session);
        drop(engine);
        std::fs::remove_dir_all(path).unwrap();
    }

    #[test]
    fn session_expired_ticket_cannot_restart_row_lock_wait() {
        let (path, engine, session) = setup("claim-timeout");
        let writer = paused_writer(&engine, 1, TestPoint::BeforeClaim, 1);
        writer
            .arrived
            .recv_timeout(Duration::from_secs(10))
            .unwrap();
        let key = engine.ready_ingress.state.lock().unwrap().entries[0]
            .key
            .clone();
        let blocker = engine.logical_locks.transaction().unwrap();
        blocker
            .acquire(
                row_locks::Lock::Row(key),
                &AtomicBool::new(false),
                None,
                Duration::ZERO,
                true,
            )
            .unwrap();
        std::thread::sleep(Duration::from_millis(1_100));
        writer.resume.send(()).unwrap();
        let result = writer
            .result
            .recv_timeout(Duration::from_millis(700))
            .unwrap();
        assert_eq!(result.unwrap_err().code, 1205);
        writer.thread.join().unwrap();
        drop(blocker);
        wait_entries(&engine, 0);
        drop(session);
        drop(engine);
        std::fs::remove_dir_all(path).unwrap();
    }

    #[test]
    fn session_same_key_and_single_remain_live() {
        let (path, engine, mut setup) = setup("same");
        let leader = writer(&engine, 1, true);
        leader.2.recv_timeout(Duration::from_secs(10)).unwrap();
        let first = writer(&engine, 2, true);
        wait_entries(&engine, 2);
        let second = writer(&engine, 2, false);
        wait_entries(&engine, 3);
        leader.3.send(()).unwrap();
        leader.0.join().unwrap().unwrap();
        first.2.recv_timeout(Duration::from_secs(10)).unwrap();
        {
            let state = engine.ready_ingress.state.lock().unwrap();
            assert_eq!(state.active, 1);
            assert_eq!(state.entries[0].selected, Some((state.entries[0].id, None)));
            assert!(state.entries[1].selected.is_none());
        }
        first.3.send(()).unwrap();
        first.0.join().unwrap().unwrap();
        second.0.join().unwrap().unwrap();
        wait_entries(&engine, 0);
        assert_eq!(
            sql(&mut setup, "SELECT k FROM t WHERE id=2").rows,
            vec![vec![Cell::Int(22)]]
        );
        drop(setup);
        drop(engine);
        std::fs::remove_dir_all(path).unwrap();
    }

    #[test]
    fn session_cancel_and_stop_release_queued_budget() {
        let (path, engine, setup) = setup("cancel");
        let leader = writer(&engine, 1, true);
        leader.2.recv_timeout(Duration::from_secs(10)).unwrap();
        let cancelled = writer(&engine, 2, false);
        wait_entries(&engine, 2);
        cancelled.1.store(true, Ordering::Release);
        assert_eq!(cancelled.0.join().unwrap().unwrap_err().code, 1317);
        wait_entries(&engine, 1);
        let stopped = writer(&engine, 3, false);
        wait_entries(&engine, 2);
        engine.stop();
        assert!(stopped.0.join().unwrap().is_err());
        wait_entries(&engine, 1);
        leader.3.send(()).unwrap();
        let _ = leader.0.join().unwrap();
        wait_entries(&engine, 0);
        assert_eq!(engine.ready_ingress.state.lock().unwrap().bytes, 0);
        drop(setup);
        drop(engine);
        std::fs::remove_dir_all(path).unwrap();
    }
}
