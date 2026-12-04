//! Statement identity and thread CPU clock for opt-in scan diagnostics.
//!
//! Predicate, projection, visibility, and hot payload bytes are disjoint read
//! purposes. Object and inline bytes describe the source of the cold payloads
//! and overlap those purposes. Location and object side bytes are separate
//! metadata reads; directory delivery and decoded cache value bytes describe
//! memory delivery, not additional encoded physical input. Budget overhead is
//! a reservation proxy and must never be included in physical-byte totals.
//! Existing `compressed_bytes` keeps its original contract. I/O handoff wall
//! time includes the operation and reacquisition, not just scheduler waiting.
//! Logical projection uses 8 bytes for integer/float/time values, 16 for a
//! decimal coefficient, 10 for a date, and the value length for variable data.
use std::cell::RefCell;
use std::fmt::{self, Write as _};
use std::sync::{
    Arc, OnceLock,
    atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
    mpsc::{self, SyncSender},
};

// The writer may block forever in the operating system. Producers never wait
// for it: exhausting the shared reservations invalidates the evidence.
const OUTPUT_CAPACITY: usize = 512;
const EVENT_BYTES: usize = 2048;
// Space for a u64 sequence, terminal status, u64 dropped count and CRC.
const EVENT_SUFFIX_BYTES: usize = 256;
struct EventBuffer {
    bytes: [u8; EVENT_BYTES],
    len: usize,
}
impl EventBuffer {
    fn new() -> Self {
        Self {
            bytes: [0; EVENT_BYTES],
            len: 0,
        }
    }
}
impl fmt::Write for EventBuffer {
    fn write_str(&mut self, value: &str) -> fmt::Result {
        let end = self.len.checked_add(value.len()).ok_or(fmt::Error)?;
        let dst = self.bytes.get_mut(self.len..end).ok_or(fmt::Error)?;
        dst.copy_from_slice(value.as_bytes());
        self.len = end;
        Ok(())
    }
}
#[derive(Default)]
pub(crate) struct OutputState {
    lost: AtomicU64,
    next: AtomicU64,
    capacity: AtomicU64,
    format: AtomicU64,
    writer: AtomicU64,
}
#[derive(Clone, Copy)]
enum DropReason {
    Capacity,
    Format,
    Writer,
}
impl OutputState {
    #[cfg(test)]
    pub(crate) fn lost_for_test(&self) -> u64 {
        self.lost.load(Ordering::Relaxed)
    }

    fn drop_event(&self, reason: DropReason) {
        let counter = match reason {
            DropReason::Capacity => &self.capacity,
            DropReason::Format => &self.format,
            DropReason::Writer => &self.writer,
        };
        counter.fetch_add(1, Ordering::Relaxed);
        self.lost.fetch_add(1, Ordering::Relaxed);
    }
}
struct Event {
    buffer: EventBuffer,
    state: Arc<OutputState>,
    output: Arc<Output>,
    delivered: bool,
    reason: DropReason,
    terminal: Option<bool>,
}
impl Drop for Event {
    fn drop(&mut self) {
        if !self.delivered {
            self.state.drop_event(self.reason);
        }
        self.output.slots.fetch_sub(1, Ordering::Release);
        #[cfg(test)]
        self.output.pending.fetch_sub(1, Ordering::Release);
    }
}
struct Output {
    sender: SyncSender<Event>,
    writer: OnceLock<std::thread::Thread>,
    failed: AtomicBool,
    slots: AtomicUsize,
    #[cfg(test)]
    pending: AtomicU64,
}

fn write_stderr(fd: libc::c_int, mut bytes: &[u8]) -> std::io::Result<()> {
    while !bytes.is_empty() {
        // SAFETY: bytes is a valid readable buffer for the duration of write;
        // the OS does not retain its pointer. The writer owns or uses fd.
        let written = unsafe { libc::write(fd, bytes.as_ptr().cast(), bytes.len()) };
        if written < 0 {
            let error = std::io::Error::last_os_error();
            #[cfg(test)]
            if error.raw_os_error() == Some(libc::EPIPE) {
                TEST_EPIPE.store(true, Ordering::Release);
            }
            if error.kind() == std::io::ErrorKind::Interrupted {
                continue;
            }
            return Err(error);
        }
        if written == 0 {
            return Err(std::io::ErrorKind::WriteZero.into());
        }
        bytes = &bytes[written as usize..];
    }
    Ok(())
}
static OUTPUT: OnceLock<Option<Arc<Output>>> = OnceLock::new();

fn block_writer_sigpipe() -> bool {
    #[cfg(test)]
    if std::env::var_os("MORS_P1F1_TEST_SINK").as_deref() == Some(std::ffi::OsStr::new("mask-fail"))
    {
        return false;
    }
    let mut signals = std::mem::MaybeUninit::<libc::sigset_t>::uninit();
    // SAFETY: sigemptyset initializes signals; sigaddset and pthread_sigmask
    // access it only after successful initialization. pthread_sigmask changes
    // the calling writer thread's mask, not the process signal disposition.
    unsafe {
        libc::sigemptyset(signals.as_mut_ptr()) == 0
            && libc::sigaddset(signals.as_mut_ptr(), libc::SIGPIPE) == 0
            && libc::pthread_sigmask(libc::SIG_BLOCK, signals.as_ptr(), std::ptr::null_mut()) == 0
    }
}

// Darwin may deliver pipe SIGPIPE to another thread despite the writer's
// mask. Hold our own descriptor and permit only regular files; checking fd 2
// directly would race with another thread replacing it before write.
#[cfg(target_os = "macos")]
fn regular_stderr() -> Option<std::os::fd::OwnedFd> {
    use std::os::fd::{AsRawFd, FromRawFd};
    // SAFETY: fcntl duplicates a process descriptor without changing its
    // shared status flags; a successful return is a new owned descriptor.
    let fd = unsafe { libc::fcntl(libc::STDERR_FILENO, libc::F_DUPFD_CLOEXEC, 0) };
    if fd < 0 {
        return None;
    }
    // SAFETY: fd was just returned by fcntl and is owned exactly once.
    let fd = unsafe { std::os::fd::OwnedFd::from_raw_fd(fd) };
    let mut stat = std::mem::MaybeUninit::<libc::stat>::uninit();
    // SAFETY: fd remains owned and stat points to writable storage.
    if unsafe { libc::fstat(fd.as_raw_fd(), stat.as_mut_ptr()) } != 0 {
        return None;
    }
    // SAFETY: successful fstat initialized the structure.
    let mode = unsafe { stat.assume_init().st_mode };
    (mode & libc::S_IFMT == libc::S_IFREG).then_some(fd)
}

#[cfg(test)]
pub(crate) fn output_unavailable_for_test() -> bool {
    OUTPUT
        .get()
        .and_then(Option::as_ref)
        .is_some_and(|output| output.failed.load(Ordering::Acquire))
}

impl Output {
    fn fail(&self) {
        self.failed.store(true, Ordering::Release);
    }
}

#[cfg(test)]
pub(crate) static TEST_INIT_HOLD: AtomicBool = AtomicBool::new(false);
#[cfg(test)]
pub(crate) static TEST_INIT_CALLS: AtomicU64 = AtomicU64::new(0);
#[cfg(test)]
pub(crate) static TEST_INIT_ENTERED: AtomicBool = AtomicBool::new(false);

#[cfg(test)]
pub(crate) fn output_initialized_for_test() -> bool {
    OUTPUT.get().is_some()
}

pub(crate) fn initialize_output() {
    #[cfg(test)]
    if TEST_INIT_HOLD.load(Ordering::Acquire) {
        TEST_INIT_CALLS.fetch_add(1, Ordering::Release);
    }
    let _ = OUTPUT.get_or_init(create_output);
}

fn output() -> Option<&'static Arc<Output>> {
    OUTPUT.get().and_then(Option::as_ref)
}

fn create_output() -> Option<Arc<Output>> {
    #[cfg(test)]
    if TEST_INIT_HOLD.load(Ordering::Acquire) {
        TEST_INIT_ENTERED.store(true, Ordering::Release);
        while TEST_INIT_HOLD.load(Ordering::Acquire) {
            std::thread::yield_now();
        }
    }
    let (sender, receiver) = mpsc::sync_channel(OUTPUT_CAPACITY);
    let output = Arc::new(Output {
        sender,
        writer: OnceLock::new(),
        failed: AtomicBool::new(false),
        slots: AtomicUsize::new(0),
        #[cfg(test)]
        pending: AtomicU64::new(0),
    });
    let worker = output.clone();
    let thread = std::thread::Builder::new()
        .name("mors-scan-log".into())
        .spawn(move || {
            if !block_writer_sigpipe() {
                worker.fail();
                return;
            }
            #[cfg(target_os = "macos")]
            let Some(owned_fd) = regular_stderr() else {
                worker.fail();
                return;
            };
            #[cfg(target_os = "macos")]
            let fd = {
                use std::os::fd::AsRawFd;
                owned_fd.as_raw_fd()
            };
            #[cfg(not(target_os = "macos"))]
            let fd = libc::STDERR_FILENO;
            loop {
                let mut event = match receiver.try_recv() {
                    Ok(event) => event,
                    Err(mpsc::TryRecvError::Empty) => {
                        std::thread::park();
                        continue;
                    }
                    Err(mpsc::TryRecvError::Disconnected) => return,
                };
                #[cfg(test)]
                if std::env::var_os("MORS_P1F1_TEST_SINK").as_deref()
                    == Some(std::ffi::OsStr::new("blocked"))
                {
                    loop {
                        std::thread::park();
                    }
                }
                let result = (|| -> std::io::Result<()> {
                    #[cfg(test)]
                    if std::env::var_os("MORS_P1F1_TEST_SINK").as_deref()
                        == Some(std::ffi::OsStr::new("broken-held"))
                    {
                        TEST_WRITER_ENTERED.store(true, Ordering::Release);
                        while !TEST_WRITER_RELEASE.load(Ordering::Acquire) {
                            std::thread::yield_now();
                        }
                        return Err(std::io::Error::other("injected held sink failure"));
                    }
                    #[cfg(test)]
                    if std::env::var_os("MORS_P1F1_TEST_SINK").as_deref()
                        == Some(std::ffi::OsStr::new("broken"))
                    {
                        return Err(std::io::Error::other("injected sink failure"));
                    }
                    let sequence = event.state.next.fetch_add(1, Ordering::Relaxed) + 1;
                    write!(event.buffer, " event_seq={sequence}")
                        .map_err(|_| std::io::Error::other("diagnostic event too long"))?;
                    if let Some(candidate) = event.terminal {
                        let lost = event.state.lost.load(Ordering::Acquire);
                        let complete = lost == 0 && !worker.failed.load(Ordering::Acquire);
                        write!(
                            event.buffer,
                            " evidence_status={} dropped={} strict_cold_eligible={} dropped_capacity={} dropped_format={} dropped_writer={}",
                            if complete { "complete" } else { "lost" },
                            lost,
                            complete && candidate,
                            event.state.capacity.load(Ordering::Acquire),
                            event.state.format.load(Ordering::Acquire),
                            event.state.writer.load(Ordering::Acquire),
                        )
                        .map_err(|_| std::io::Error::other("diagnostic event too long"))?;
                    }
                    let checksum = crc32fast::hash(&event.buffer.bytes[..event.buffer.len]);
                    writeln!(event.buffer, " crc32={checksum:08x}")
                        .map_err(|_| std::io::Error::other("diagnostic event too long"))?;
                    write_stderr(fd, &event.buffer.bytes[..event.buffer.len])
                })();
                let failed = result.is_err();
                if failed {
                    worker.fail();
                } else {
                    event.delivered = true;
                }
                if failed {
                    return;
                }
            }
        })
        .ok()?;
    let _ = output.writer.set(thread.thread().clone());
    Some(output)
}

#[cfg(test)]
pub(crate) static TEST_CLOCK_CALLS: AtomicU64 = AtomicU64::new(0);
#[cfg(test)]
pub(crate) static TEST_EPIPE: AtomicBool = AtomicBool::new(false);
#[cfg(test)]
static TEST_WRITER_ENTERED: AtomicBool = AtomicBool::new(false);
#[cfg(test)]
static TEST_WRITER_RELEASE: AtomicBool = AtomicBool::new(false);
#[cfg(test)]
static TEST_SEND_HOLD: AtomicBool = AtomicBool::new(false);
#[cfg(test)]
static TEST_SEND_ENTERED: AtomicBool = AtomicBool::new(false);

thread_local! {
    static CURRENT: RefCell<Option<Arc<Statement>>> = const { RefCell::new(None) };
    static SCAN_IDS: RefCell<Option<Arc<AtomicU64>>> = const { RefCell::new(None) };
    static OBJECT_READ: RefCell<Option<ObjectReadCounters>> = const { RefCell::new(None) };
}

/// Object handle/directory caching is distinct from payload caching: payloads
/// are still read from the object file on a handle-cache hit.
#[derive(Clone, Copy, Default)]
pub(crate) struct ObjectReadCounters {
    pub(crate) handle_hits: u64,
    pub(crate) handle_misses: u64,
    pub(crate) side_bytes: u64,
    pub(crate) payload_bytes: u64,
    pub(crate) directory_delivery_bytes: u64,
    pub(crate) inline_payload_bytes: u64,
    pub(crate) hot_payload_bytes: u64,
}

pub(crate) struct ObjectReadGuard {
    previous: Option<ObjectReadCounters>,
    active: bool,
}

impl ObjectReadGuard {
    pub(crate) fn start(enabled: bool) -> Self {
        let previous = if enabled {
            OBJECT_READ.with(|slot| slot.replace(Some(ObjectReadCounters::default())))
        } else {
            None
        };
        Self {
            previous,
            active: enabled,
        }
    }

    pub(crate) fn snapshot(&self) -> ObjectReadCounters {
        OBJECT_READ.with(|slot| slot.borrow().unwrap_or_default())
    }
}

impl Drop for ObjectReadGuard {
    fn drop(&mut self) {
        if self.active {
            OBJECT_READ.with(|slot| {
                slot.replace(self.previous.take());
            });
        }
    }
}

pub(crate) fn object_read(update: impl FnOnce(&mut ObjectReadCounters)) {
    OBJECT_READ.with(|slot| {
        if let Some(counters) = slot.borrow_mut().as_mut() {
            update(counters);
        }
    });
}

pub(crate) fn logical_value_bytes(value: crate::batch::BatchValue<'_>) -> u64 {
    use crate::batch::BatchValue;
    use crate::types::Cell;
    match value {
        BatchValue::Null => 0,
        BatchValue::Int(_) | BatchValue::UInt(_) | BatchValue::Float(_) | BatchValue::Time(_) => 8,
        BatchValue::Decimal(_) => 16,
        BatchValue::Date(_) | BatchValue::DateDays(_) => 10,
        BatchValue::DecimalText(v)
        | BatchValue::DateTime(v)
        | BatchValue::Timestamp(v)
        | BatchValue::Text(v) => v.len() as u64,
        BatchValue::Cell(v) => match v {
            Cell::Binary(v) => v.len() as u64,
            Cell::Json(v) => v.len() as u64,
            Cell::Vector(v) => v.len().saturating_mul(std::mem::size_of::<f32>()) as u64,
            Cell::Vector64(v) => v.len().saturating_mul(std::mem::size_of::<f64>()) as u64,
            _ => 0,
        },
    }
}

// One reservation covers formatting, the FIFO and the writer's current write.
struct Slot<'a>(&'a Output);
impl Drop for Slot<'_> {
    fn drop(&mut self) {
        self.0.slots.fetch_sub(1, Ordering::Release);
    }
}

pub(crate) fn enqueue(state: &Arc<OutputState>, args: fmt::Arguments<'_>, terminal: Option<bool>) {
    enqueue_with(state, terminal, |buffer| buffer.write_fmt(args));
}

pub(crate) fn enqueue_with(
    state: &Arc<OutputState>,
    terminal: Option<bool>,
    format: impl FnOnce(&mut dyn fmt::Write) -> fmt::Result,
) {
    let Some(output) = output() else {
        state.drop_event(DropReason::Writer);
        return;
    };
    if output.failed.load(Ordering::Acquire) {
        state.drop_event(DropReason::Writer);
        return;
    }
    if output
        .slots
        .fetch_update(Ordering::AcqRel, Ordering::Acquire, |count| {
            (count < OUTPUT_CAPACITY).then_some(count + 1)
        })
        .is_err()
    {
        state.drop_event(DropReason::Capacity);
        return;
    }
    let slot = Slot(output);
    if output.failed.load(Ordering::Acquire) {
        state.drop_event(DropReason::Writer);
        return;
    }
    let mut buffer = EventBuffer::new();
    if format(&mut buffer).is_err() || buffer.len > EVENT_BYTES - EVENT_SUFFIX_BYTES {
        state.drop_event(DropReason::Format);
        return;
    }
    if output.failed.load(Ordering::Acquire) {
        state.drop_event(DropReason::Writer);
        return;
    }
    #[cfg(test)]
    output.pending.fetch_add(1, Ordering::Relaxed);
    let event = Event {
        buffer,
        state: state.clone(),
        output: output.clone(),
        delivered: false,
        reason: DropReason::Writer,
        terminal,
    };
    std::mem::forget(slot);
    #[cfg(test)]
    if TEST_SEND_HOLD.load(Ordering::Acquire) {
        TEST_SEND_ENTERED.store(true, Ordering::Release);
        while TEST_SEND_HOLD.load(Ordering::Acquire) {
            std::thread::yield_now();
        }
    }
    match output.sender.try_send(event) {
        Ok(()) => {
            if let Some(writer) = output.writer.get() {
                writer.unpark();
            }
        }
        Err(mpsc::TrySendError::Full(mut event)) => event.reason = DropReason::Capacity,
        Err(mpsc::TrySendError::Disconnected(_event)) => {}
    }
}

pub(crate) struct Statement {
    pub(crate) query_id: String,
    output: Arc<OutputState>,
    next_scan: Arc<AtomicU64>,
    routes: AtomicU64,
    route_kind: AtomicU64,
    completed: AtomicU64,
    failed_or_retried: AtomicU64,
    hot_payload_bytes: AtomicU64,
    hot_delivered_rows: AtomicU64,
}

impl Statement {
    #[cfg(test)]
    pub(crate) fn lost_for_test(&self) -> u64 {
        self.output.lost_for_test()
    }

    pub(crate) fn emit(&self, args: fmt::Arguments<'_>) {
        self.enqueue(args, None);
    }

    pub(crate) fn emit_with(&self, format: impl FnOnce(&mut dyn fmt::Write) -> fmt::Result) {
        enqueue_with(&self.output, None, format);
    }

    fn enqueue(&self, args: fmt::Arguments<'_>, terminal: Option<bool>) {
        enqueue(&self.output, args, terminal);
    }
    pub(crate) fn next_scan(&self) -> u64 {
        self.next_scan.fetch_add(1, Ordering::Relaxed)
    }

    pub(crate) fn begin_route(&self, kind: u64) {
        self.route_kind.fetch_or(kind, Ordering::Relaxed);
        self.routes.fetch_add(1, Ordering::Relaxed);
    }

    pub(crate) fn failed_or_retried(&self) {
        self.failed_or_retried.store(1, Ordering::Relaxed);
    }

    pub(crate) fn finish_route(&self, hot_bytes: u64, hot_rows: u64, success: bool) {
        self.record_hot(hot_bytes, hot_rows);
        if success {
            self.completed.fetch_add(1, Ordering::Relaxed);
        } else {
            self.failed_or_retried();
        }
    }

    pub(crate) fn record_hot(&self, hot_bytes: u64, hot_rows: u64) {
        self.hot_payload_bytes
            .fetch_add(hot_bytes, Ordering::Relaxed);
        self.hot_delivered_rows
            .fetch_add(hot_rows, Ordering::Relaxed);
    }
}

#[cfg(test)]
pub(crate) fn wait_for_output_for_test() -> bool {
    let Some(Some(output)) = OUTPUT.get() else {
        return true;
    };
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while output.pending.load(Ordering::Acquire) != 0 {
        if std::time::Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
    true
}

#[cfg(test)]
pub(crate) fn output_queue_is_empty_for_test() -> bool {
    OUTPUT
        .get()
        .and_then(Option::as_ref)
        .is_some_and(|output| output.slots.load(Ordering::Acquire) == 0)
}

#[cfg(test)]
pub(crate) fn output_queue_is_full_for_test() -> bool {
    OUTPUT
        .get()
        .and_then(Option::as_ref)
        .is_some_and(|output| output.slots.load(Ordering::Acquire) == OUTPUT_CAPACITY)
}

/// The statement guard restores nested execution's previous diagnostic context.
pub(crate) struct StatementGuard {
    previous: Option<Arc<Statement>>,
    previous_ids: Option<Arc<AtomicU64>>,
    active: bool,
}

impl StatementGuard {
    #[cfg(test)]
    pub(crate) fn start(query_id: &str) -> Self {
        Self::start_with_cte(query_id, false)
    }

    pub(crate) fn start_with_cte(query_id: &str, cte_enabled: bool) -> Self {
        let enabled = std::env::var_os("MORS_SCAN_DIAGNOSTIC").is_some_and(|v| v == "1");
        Self::start_if_with_cte(query_id, enabled, cte_enabled)
    }

    #[cfg(test)]
    fn start_if(query_id: &str, enabled: bool) -> Self {
        Self::start_if_with_cte(query_id, enabled, false)
    }

    fn start_if_with_cte(query_id: &str, enabled: bool, cte_enabled: bool) -> Self {
        let ids = (enabled || cte_enabled).then(|| Arc::new(AtomicU64::new(1)));
        let previous_ids = SCAN_IDS.with(|current| current.replace(ids.clone()));
        if !enabled {
            return Self {
                previous: None,
                previous_ids,
                active: false,
            };
        }
        let state = Arc::new(Statement {
            query_id: query_id.to_owned(),
            output: Arc::new(OutputState::default()),
            next_scan: ids.expect("enabled scan IDs"),
            routes: AtomicU64::new(0),
            route_kind: AtomicU64::new(0),
            completed: AtomicU64::new(0),
            failed_or_retried: AtomicU64::new(0),
            hot_payload_bytes: AtomicU64::new(0),
            hot_delivered_rows: AtomicU64::new(0),
        });
        initialize_output();
        let previous = CURRENT.with(|current| current.replace(Some(state)));
        Self {
            previous,
            previous_ids,
            active: true,
        }
    }

    pub(crate) fn finish(&self, success: bool) {
        if !self.active {
            return;
        }
        CURRENT.with(|current| {
            let current = current.borrow();
            let Some(state) = current.as_ref() else { return; };
            let routes = state.routes.load(Ordering::Relaxed);
            if routes == 0 { return; }
            let completed = state.completed.load(Ordering::Relaxed);
            let failed = state.failed_or_retried.load(Ordering::Relaxed);
            let hot_bytes = state.hot_payload_bytes.load(Ordering::Relaxed);
            let hot_rows = state.hot_delivered_rows.load(Ordering::Relaxed);
            let kind = state.route_kind.load(Ordering::Relaxed);
            let eligible = success && routes == 1 && completed == 1 && (kind == 1 || kind == 2) && failed == 0 && hot_bytes == 0 && hot_rows == 0;
            state.emit(format_args!("mors_scan query_id={} role=statement route_kind={} routes={} completed={} failed_or_retried={} hot_payload_bytes={} hot_delivered_rows={} sql_status={} strict_cold_candidate={}",
                state.query_id, state.route_kind.load(Ordering::Relaxed), routes, completed, failed,
                hot_bytes, hot_rows, if success { "ok" } else { "error" }, eligible));
            state.enqueue(format_args!("mors_scan query_id={} role=terminal", state.query_id), Some(eligible));
        });
    }
}

impl Drop for StatementGuard {
    fn drop(&mut self) {
        SCAN_IDS.with(|current| {
            current.replace(self.previous_ids.take());
        });
        if self.active {
            CURRENT.with(|current| {
                current.replace(self.previous.take());
            });
        }
    }
}

pub(crate) fn next_cte_scan() -> Option<u64> {
    SCAN_IDS.with(|ids| {
        ids.borrow()
            .as_ref()
            .map(|ids| ids.fetch_add(1, Ordering::Relaxed))
    })
}

pub(crate) fn current() -> Option<Arc<Statement>> {
    CURRENT.with(|current| current.borrow().clone())
}

/// Per-thread CPU time; None means the platform clock is unavailable.
pub(crate) fn thread_cpu_ns() -> Option<u64> {
    #[cfg(test)]
    TEST_CLOCK_CALLS.fetch_add(1, Ordering::Relaxed);
    let mut time = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: time is valid writable storage for clock_gettime; the call does not retain it.
    if unsafe { libc::clock_gettime(libc::CLOCK_THREAD_CPUTIME_ID, &mut time) } != 0 {
        return None;
    }
    let secs = u64::try_from(time.tv_sec).ok()?;
    let nanos = u64::try_from(time.tv_nsec).ok()?;
    secs.checked_mul(1_000_000_000)?.checked_add(nanos)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn w4_p1f_sink_concurrent_exact_frames() {
        const CHILD: &str = "MORS_TEST_CONCURRENT_SINK_CHILD";
        if std::env::var_os(CHILD).is_some() {
            initialize_output();
            let states = [
                Arc::new(OutputState::default()),
                Arc::new(OutputState::default()),
            ];
            let overflow = Arc::new(OutputState::default());
            enqueue(&overflow, format_args!("{}", "x".repeat(EVENT_BYTES)), None);
            assert_eq!(overflow.lost_for_test(), 1);
            assert_eq!(overflow.format.load(Ordering::Acquire), 1);
            enqueue(
                &overflow,
                format_args!("mors_test query_id=2 role=terminal"),
                Some(false),
            );
            // The old implementation discarded under this held mutex even though
            // there was capacity. The new producers never touch that mutex.
            let old_queue_lock = std::sync::Mutex::new(());
            let held = old_queue_lock.lock().unwrap();
            for _ in 0..1024 {
                assert!(old_queue_lock.try_lock().is_err());
            }
            for wave in 0..4 {
                let start = std::sync::Barrier::new(8);
                std::thread::scope(|scope| {
                    for producer in 0..8 {
                        let start = &start;
                        let states = &states;
                        scope.spawn(move || {
                            start.wait();
                            for index in 0..48 {
                                let statement = (producer + index) % 2;
                                enqueue(&states[statement], format_args!(
                                    "mors_test query_id={statement} role=event wave={wave} producer={producer} index={index}"
                                ), None);
                            }
                        });
                    }
                });
                assert!(wait_for_output_for_test());
            }
            drop(held);
            for (statement, state) in states.iter().enumerate() {
                enqueue(
                    state,
                    format_args!("mors_test query_id={statement} role=terminal"),
                    Some(false),
                );
            }
            assert!(wait_for_output_for_test());
            assert!(states.iter().all(|state| state.lost_for_test() == 0));
            return;
        }
        let path =
            std::env::temp_dir().join(format!("mors-sink-concurrent-{}", std::process::id()));
        let file = std::fs::File::create(&path).unwrap();
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "scan_diagnostic::tests::w4_p1f_sink_concurrent_exact_frames",
                "--nocapture",
            ])
            .env(CHILD, "1")
            .stderr(std::process::Stdio::from(file))
            .output()
            .unwrap();
        let bytes = std::fs::read(&path).unwrap();
        std::fs::remove_file(path).unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stdout)
        );
        let mut sequences = [0_u64; 3];
        let mut seen = std::collections::HashSet::new();
        let mut terminals = [0; 3];
        for line in std::str::from_utf8(&bytes).unwrap().lines() {
            let (body, crc) = line.rsplit_once(" crc32=").unwrap();
            assert_eq!(
                u32::from_str_radix(crc, 16).unwrap(),
                crc32fast::hash(body.as_bytes())
            );
            let fields: std::collections::HashMap<_, _> = body
                .split_whitespace()
                .skip(1)
                .map(|field| field.split_once('=').unwrap())
                .collect();
            let statement: usize = fields["query_id"].parse().unwrap();
            sequences[statement] += 1;
            assert_eq!(
                fields["event_seq"].parse::<u64>().unwrap(),
                sequences[statement]
            );
            if fields["role"] == "terminal" {
                terminals[statement] += 1;
                assert_eq!(
                    fields["evidence_status"],
                    if statement == 2 { "lost" } else { "complete" }
                );
                assert_eq!(fields["dropped"], if statement == 2 { "1" } else { "0" });
                assert_eq!(fields["dropped_capacity"], "0");
                assert_eq!(
                    fields["dropped_format"],
                    if statement == 2 { "1" } else { "0" }
                );
                assert_eq!(fields["dropped_writer"], "0");
            } else {
                assert_eq!(terminals[statement], 0);
                let wave = fields["wave"].parse::<usize>().unwrap();
                let producer = fields["producer"].parse::<usize>().unwrap();
                let index = fields["index"].parse::<usize>().unwrap();
                assert!(wave < 4 && producer < 8 && index < 48);
                assert_eq!(statement, (producer + index) % 2);
                assert!(seen.insert((wave, producer, index)));
            }
        }
        assert_eq!(seen.len(), 4 * 8 * 48);
        assert_eq!(terminals, [1, 1, 1]);
    }

    #[test]
    fn w4_p1f_sink_failure_settles_inflight_and_full() {
        const CHILD: &str = "MORS_TEST_SINK_FAILURE_CHILD";
        if let Ok(mode) = std::env::var(CHILD) {
            initialize_output();
            let state = Arc::new(OutputState::default());
            if mode == "blocked" {
                for _ in 0..OUTPUT_CAPACITY {
                    enqueue(&state, format_args!("mors_test event"), None);
                }
                assert!(output_queue_is_full_for_test());
                let formatted = std::cell::Cell::new(false);
                enqueue_with(&state, None, |_| {
                    formatted.set(true);
                    Ok(())
                });
                enqueue(&state, format_args!("mors_test role=terminal"), Some(false));
                assert!(!formatted.get());
                assert_eq!(state.lost_for_test(), 2);
                assert_eq!(state.capacity.load(Ordering::Acquire), 2);
            } else {
                let entered = std::sync::Barrier::new(2);
                let release = std::sync::Barrier::new(2);
                std::thread::scope(|scope| {
                    let state = state.clone();
                    let entered = &entered;
                    let release = &release;
                    scope.spawn(move || {
                        enqueue_with(&state, None, |buffer| {
                            entered.wait();
                            release.wait();
                            buffer.write_str("mors_test inflight")
                        })
                    });
                    entered.wait();
                    let failed_state = Arc::new(OutputState::default());
                    enqueue(&failed_state, format_args!("mors_test fail"), None);
                    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
                    while !TEST_WRITER_ENTERED.load(Ordering::Acquire) {
                        assert!(std::time::Instant::now() < deadline);
                        std::thread::yield_now();
                    }
                    for _ in 0..10 {
                        enqueue(&failed_state, format_args!("mors_test queued"), None);
                    }
                    TEST_SEND_HOLD.store(true, Ordering::Release);
                    let sending_state = Arc::new(OutputState::default());
                    let producer_state = sending_state.clone();
                    let sender = scope.spawn(move || {
                        enqueue(&producer_state, format_args!("mors_test sending"), None);
                    });
                    while !TEST_SEND_ENTERED.load(Ordering::Acquire) {
                        assert!(std::time::Instant::now() < deadline);
                        std::thread::yield_now();
                    }
                    TEST_WRITER_RELEASE.store(true, Ordering::Release);
                    while !output_unavailable_for_test() {
                        assert!(std::time::Instant::now() < deadline);
                        std::thread::yield_now();
                    }
                    release.wait();
                    TEST_SEND_HOLD.store(false, Ordering::Release);
                    sender.join().unwrap();
                    assert!(wait_for_output_for_test());
                    assert_eq!(failed_state.lost_for_test(), 11);
                    assert_eq!(failed_state.writer.load(Ordering::Acquire), 11);
                    assert_eq!(sending_state.lost_for_test(), 1);
                    assert_eq!(sending_state.writer.load(Ordering::Acquire), 1);
                });
                assert_eq!(state.lost_for_test(), 1);
                assert_eq!(state.writer.load(Ordering::Acquire), 1);
                let formatted = std::cell::Cell::new(false);
                enqueue_with(&state, Some(false), |_| {
                    formatted.set(true);
                    Ok(())
                });
                assert!(!formatted.get());
                assert_eq!(state.lost_for_test(), 2);
                assert!(output_queue_is_empty_for_test());
            }
            return;
        }
        for mode in ["blocked", "broken"] {
            let path = std::env::temp_dir()
                .join(format!("mors-sink-failure-{}-{mode}", std::process::id()));
            let file = std::fs::File::create(&path).unwrap();
            let output = std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "scan_diagnostic::tests::w4_p1f_sink_failure_settles_inflight_and_full",
                    "--nocapture",
                ])
                .env(CHILD, mode)
                .env(
                    "MORS_P1F1_TEST_SINK",
                    if mode == "broken" {
                        "broken-held"
                    } else {
                        mode
                    },
                )
                .stderr(std::process::Stdio::from(file))
                .output()
                .unwrap();
            let stderr = std::fs::read(&path).unwrap();
            std::fs::remove_file(path).unwrap();
            assert!(
                output.status.success(),
                "{}\n{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&stderr)
            );
        }
    }

    #[test]
    fn w4_p1f1_statement_scope_and_clock() {
        assert!(current().is_none());
        let outer = StatementGuard::start_if("outer", true);
        assert_eq!(current().unwrap().next_scan(), 1);
        {
            let _inner = StatementGuard::start_if("inner", true);
            assert_eq!(current().unwrap().query_id, "inner");
        }
        assert_eq!(current().unwrap().query_id, "outer");
        assert_eq!(current().unwrap().next_scan(), 2);
        drop(outer);
        assert!(current().is_none());
        let start = thread_cpu_ns().expect("thread CPU clock unavailable");
        assert!(thread_cpu_ns().unwrap() >= start);
    }

    #[test]
    fn w4_p1f3_cte_scan_ids_share_and_restore_statement_scope() {
        assert!(next_cte_scan().is_none());
        let outer = StatementGuard::start_if_with_cte("outer", true, true);
        assert_eq!(current().unwrap().next_scan(), 1);
        assert_eq!(next_cte_scan(), Some(2));
        {
            let _inner = StatementGuard::start_if_with_cte("inner", false, true);
            assert_eq!(next_cte_scan(), Some(1));
        }
        assert_eq!(next_cte_scan(), Some(3));
        drop(outer);
        assert!(next_cte_scan().is_none());
        let _disabled = StatementGuard::start_if_with_cte("disabled", false, false);
        assert!(next_cte_scan().is_none());
    }
}
