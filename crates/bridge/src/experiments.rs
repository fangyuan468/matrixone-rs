//! Experimental ABI only: measure call granularity and cooperative cancellation.
use std::sync::atomic::{AtomicBool, Ordering};

pub struct Operation {
    cancelled: AtomicBool,
    started: AtomicBool,
}

/// # Safety
/// `values` must point to `len` readable u64s (or be null when len=0).
/// `out` must be writable. Neither pointer is retained after this call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mors_lab_sum(values: *const u64, len: usize, out: *mut u64) -> i32 {
    if out.is_null() || (len != 0 && values.is_null()) || len > isize::MAX as usize / 8 {
        return -1;
    }
    let values = if len == 0 {
        &[]
    } else {
        // SAFETY: caller guarantees a readable slice of this length.
        unsafe { std::slice::from_raw_parts(values, len) }
    };
    let sum = values.iter().fold(0u64, |a, b| a.wrapping_add(*b));
    // SAFETY: caller guarantees writable output; input is no longer read.
    unsafe { out.write(sum) };
    0
}

#[unsafe(no_mangle)]
pub extern "C" fn mors_lab_cancel_new() -> *mut Operation {
    Box::into_raw(Box::new(Operation {
        cancelled: AtomicBool::new(false),
        started: AtomicBool::new(false),
    }))
}

/// # Safety
/// Live handle returned by new; free must not overlap this call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mors_lab_cancel(handle: *const Operation) {
    if !handle.is_null() {
        // SAFETY: caller guarantees live handle; concurrent atomic access is allowed.
        unsafe { &*handle }.cancelled.store(true, Ordering::Release);
    }
}

/// Synthetic long operation; returns 1 on cancellation, 0 on completion, -1 on null.
/// # Safety
/// Live handle; free must not overlap run. Concurrent cancel is allowed.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mors_lab_run(handle: *const Operation, rounds: u64) -> i32 {
    if handle.is_null() {
        return -1;
    }
    // SAFETY: caller guarantees live handle for the duration of this call.
    let operation = unsafe { &*handle };
    operation.started.store(true, Ordering::Release);
    for i in 0..rounds {
        if i % 1024 == 0 && operation.cancelled.load(Ordering::Acquire) {
            return 1;
        }
        std::hint::black_box(i.wrapping_mul(17));
    }
    0
}

/// # Safety
/// Live handle; free must not overlap this call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mors_lab_started(handle: *const Operation) -> bool {
    // SAFETY: caller guarantees the handle remains live for this call.
    !handle.is_null() && unsafe { &*handle }.started.load(Ordering::Acquire)
}

/// # Safety
/// Exactly once per non-null new result, after all run/cancel calls have finished.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn mors_lab_cancel_free(handle: *mut Operation) {
    if !handle.is_null() {
        // SAFETY: caller transfers unique ownership back after all borrowers finish.
        drop(unsafe { Box::from_raw(handle) });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sum_checks_empty_overflow_and_null() {
        let mut out = 99;
        let values = [u64::MAX, 2];
        // SAFETY: arrays/output are valid and alive for each call.
        unsafe {
            assert_eq!(mors_lab_sum(values.as_ptr(), 2, &mut out), 0);
            assert_eq!(out, 1);
            assert_eq!(mors_lab_sum(std::ptr::null(), 0, &mut out), 0);
            assert_eq!(out, 0);
            assert_eq!(mors_lab_sum(std::ptr::null(), 1, &mut out), -1);
            assert_eq!(mors_lab_run(std::ptr::null(), 1), -1);
        }
    }

    #[test]
    fn cancellation_and_release() {
        let handle = mors_lab_cancel_new();
        // SAFETY: no free occurs until the operation completes.
        unsafe {
            assert_eq!(mors_lab_run(handle, 10), 0);
            mors_lab_cancel(handle);
            assert_eq!(mors_lab_run(handle, 100_000), 1);
            mors_lab_cancel_free(handle);
        }
    }
}
