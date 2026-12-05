//! Per-statement write phase samples. Recording stays off unless a test enables it.
use std::cell::RefCell;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

static ENABLED: AtomicBool = AtomicBool::new(false);
static SAMPLES: Mutex<Vec<Sample>> = Mutex::new(Vec::new());

thread_local! {
    static CURRENT: RefCell<Option<Partial>> = const { RefCell::new(None) };
}

#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Sample {
    pub logical: Duration,
    pub admit: Duration,
    pub exec: Duration,
    pub commit: Duration,
    pub shared: bool,
}

#[derive(Clone, Copy, Default)]
struct Partial {
    logical: Duration,
    admit: Duration,
    exec: Duration,
    commit: Duration,
    shared: bool,
    hit: bool,
}

pub(crate) struct StatementGuard;

pub(crate) fn set_enabled(enabled: bool) {
    ENABLED.store(enabled, Ordering::Release);
}

pub(crate) fn enabled() -> bool {
    ENABLED.load(Ordering::Acquire)
}

pub(crate) fn reset() {
    if let Ok(mut samples) = SAMPLES.lock() {
        samples.clear();
    }
}

pub(crate) fn take() -> Vec<Sample> {
    SAMPLES
        .lock()
        .map(|mut samples| std::mem::take(&mut *samples))
        .unwrap_or_default()
}

pub(crate) fn statement() -> Option<StatementGuard> {
    if !enabled() {
        return None;
    }
    CURRENT.with(|slot| *slot.borrow_mut() = Some(Partial::default()));
    Some(StatementGuard)
}

impl Drop for StatementGuard {
    fn drop(&mut self) {
        let partial = CURRENT.with(|slot| slot.borrow_mut().take());
        let Some(partial) = partial else {
            return;
        };
        if !partial.hit {
            return;
        }
        if let Ok(mut samples) = SAMPLES.lock() {
            samples.push(Sample {
                logical: partial.logical,
                admit: partial.admit,
                exec: partial.exec,
                commit: partial.commit,
                shared: partial.shared,
            });
        }
    }
}

fn add(update: impl FnOnce(&mut Partial)) {
    if !enabled() {
        return;
    }
    CURRENT.with(|slot| {
        if let Some(partial) = slot.borrow_mut().as_mut() {
            partial.hit = true;
            update(partial);
        }
    });
}

pub(crate) fn add_logical(elapsed: Duration) {
    add(|partial| partial.logical += elapsed);
}

pub(crate) fn add_admit(elapsed: Duration, shared: bool) {
    add(|partial| {
        partial.admit += elapsed;
        partial.shared = shared;
    });
}

pub(crate) fn add_exec(elapsed: Duration) {
    add(|partial| partial.exec += elapsed);
}

pub(crate) fn add_commit(elapsed: Duration) {
    add(|partial| partial.commit += elapsed);
}
