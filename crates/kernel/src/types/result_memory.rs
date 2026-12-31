//! Native result allocations outlive the operator budget while a caller fetches.
use super::{Cell, Error, Reply, Result, Row};
use std::{
    cell::Cell as Flag,
    mem::size_of,
    sync::atomic::{AtomicUsize, Ordering},
};

pub const NATIVE_RESULT_BYTES: usize = 128 * 1024 * 1024;
static USED: AtomicUsize = AtomicUsize::new(0);

thread_local! {
    static NATIVE: Flag<bool> = const { Flag::new(false) };
}

/// Native calls materialize results on the synchronous query producer.
pub fn with_native_result_memory<T>(f: impl FnOnce() -> T) -> T {
    struct Restore(bool);
    impl Drop for Restore {
        fn drop(&mut self) {
            NATIVE.set(self.0);
        }
    }
    let _scope = Restore(NATIVE.replace(true));
    f()
}

#[derive(Debug, Default)]
pub struct ResultMemory(usize);

impl Drop for ResultMemory {
    fn drop(&mut self) {
        self.release(self.0);
    }
}

impl ResultMemory {
    pub fn used() -> usize {
        USED.load(Ordering::Acquire)
    }

    pub fn bytes(&self) -> usize {
        self.0
    }

    pub fn try_reserve(&mut self, add: usize) -> Result<()> {
        if add != 0 {
            USED.fetch_update(Ordering::AcqRel, Ordering::Acquire, |used| {
                used.checked_add(add)
                    .filter(|total| *total <= NATIVE_RESULT_BYTES)
            })
            .map_err(|_| Error::resource("typed result buffer limit exceeded"))?;
            self.0 += add;
        }
        Ok(())
    }

    pub fn release(&mut self, bytes: usize) {
        let bytes = bytes.min(self.0);
        if bytes != 0 {
            USED.fetch_sub(bytes, Ordering::AcqRel);
            self.0 -= bytes;
        }
    }

    pub fn row_payload_bytes(row: &[Cell]) -> usize {
        std::mem::size_of_val(row)
            + row
                .iter()
                .map(crate::types::row_cell_payload)
                .sum::<usize>()
    }
}

fn row_bytes(row: &[Cell]) -> usize {
    size_of::<Row>() + ResultMemory::row_payload_bytes(row)
}

impl Reply {
    pub(crate) fn reserve_native_row(&mut self, width: usize) -> Result<()> {
        self.reserve_native_cell(size_of::<Row>() + width * size_of::<Cell>())
    }

    pub(crate) fn reserve_native_cell(&mut self, bytes: usize) -> Result<()> {
        if NATIVE.get() {
            self.result_memory.try_reserve(bytes)?;
        }
        Ok(())
    }

    /// Finish accounting for metadata replies and the final representation of
    /// timestamps/compact scalars. The already owned reservation stays live.
    pub fn take_result_memory(&mut self) -> Result<ResultMemory> {
        let bytes = self.rows.iter().map(|row| row_bytes(row)).sum::<usize>();
        self.result_memory
            .try_reserve(bytes.saturating_sub(self.result_memory.bytes()))?;
        Ok(std::mem::take(&mut self.result_memory))
    }

    /// A decoded typed frame and its restored rows coexist during conversion.
    pub fn reserve_restored_row_bytes(&mut self, rows: usize, columns: usize) -> Result<()> {
        self.result_memory
            .try_reserve(rows * (size_of::<Row>() + columns * size_of::<Cell>()))
    }

    pub fn reserve_restored_payload(&mut self, bytes: usize) -> Result<()> {
        self.result_memory.try_reserve(bytes)
    }
}
