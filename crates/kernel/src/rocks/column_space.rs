//! The column engine stores v1 logical keys in a reserved physical namespace.

use super::{ReadTransaction, Result, WriteTransaction};
use rocksdb::{Direction, IteratorMode, ReadOptions, WriteBatchWithTransaction, WriteOptions};
use std::io;
use std::ops::RangeInclusive;

const PREFIX: &[u8] = b"\x05column/";

#[cfg(test)]
thread_local! {
    static COPY_TRACE: std::cell::Cell<(usize, usize)> = const { std::cell::Cell::new((0, 0)) };
    static HOT_KEY_TRACE: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    static COLUMN_BORROW_CURSOR_TRACE: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    static ITER_EOF_TRACE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

#[cfg(test)]
pub(crate) fn column_hot_key_trace(reset: bool) -> usize {
    HOT_KEY_TRACE.with(|trace| {
        let value = trace.get();
        if reset {
            trace.set(0);
        }
        value
    })
}

#[cfg(test)]
pub(crate) fn column_copy_trace(reset: bool) -> (usize, usize) {
    COPY_TRACE.with(|trace| {
        let value = trace.get();
        if reset {
            trace.set((0, 0));
        }
        value
    })
}

#[cfg(test)]
pub(crate) fn take_column_borrow_cursor_count() -> usize {
    COLUMN_BORROW_CURSOR_TRACE.with(|trace| trace.replace(0))
}

impl super::Database {
    /// Latest physical read point that is safe to advertise to new transactions.
    pub(crate) fn published_read_sequence(&self) -> Result<u64> {
        let _visible = self.0.visibility.read()?;
        // Auxiliary batches share the physical sequence space but have their own
        // sync fence. Wait for them too before exposing a position.
        let aux = self
            .0
            .column_aux
            .lock()
            .map_err(|_| io::Error::other("column auxiliary gate poisoned"))?;
        if aux.uncertain {
            return Err(io::Error::other(
                "column sync outcome unknown; reopen required",
            ));
        }
        let snapshot = self.0.db.snapshot();
        self.0.visibility.check_open()?;
        Ok(snapshot.sequence_number())
    }

    /// Only the SQL spill namespace is ownerless after a process restart.
    pub(crate) fn reclaim_sql_private_fragments(&self) -> Result<()> {
        const PAGE: usize = 256;
        let mut prefix = PREFIX.to_vec();
        prefix.extend_from_slice(&[1, 8]);
        prefix.extend_from_slice(&[0; 16]);
        let mut from = prefix.clone();
        loop {
            let mut iter = self.0.db.raw_iterator();
            iter.seek(&from);
            let mut keys = Vec::new();
            while keys.len() < PAGE {
                let Some(key) = iter.key() else { break };
                if !key.starts_with(&prefix) {
                    break;
                }
                keys.push(key.to_vec());
                iter.next();
            }
            iter.status().map_err(io::Error::other)?;
            drop(iter);
            if keys.is_empty() {
                break;
            }
            from = keys.last().unwrap().clone();
            from.push(0);
            let mut batch = WriteBatchWithTransaction::<true>::default();
            let mut deletes = 0;
            for key in &keys {
                let logical = &key[PREFIX.len()..];
                if logical.len() == 38 && logical[18..26] != [0; 8] && logical[26..34] == [0; 8] {
                    batch.delete(key);
                    deletes += 1;
                }
            }
            if deletes > 0 {
                let mut options = WriteOptions::default();
                options.set_sync(true);
                self.0
                    .db
                    .write_opt(batch, &options)
                    .map_err(io::Error::other)?;
            }
        }
        Ok(())
    }
}

pub(super) fn physical_key(logical: &[u8]) -> Result<Vec<u8>> {
    if !matches!(logical, [1, 1..=9, ..]) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "invalid v1 column engine key",
        ));
    }
    #[cfg(test)]
    if logical.starts_with(&[1, 4]) {
        HOT_KEY_TRACE.with(|trace| trace.set(trace.get() + 1));
    }
    Ok([PREFIX, logical].concat())
}

fn copy_column_value(value: &[u8], max_bytes: usize) -> Result<Vec<u8>> {
    if value.len() > max_bytes {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "column engine value exceeds read bound",
        ));
    }
    #[cfg(test)]
    COPY_TRACE.with(|trace| {
        let (keys, values) = trace.get();
        trace.set((keys, values + 1));
    });
    Ok(value.to_vec())
}

fn column_iterator_options(first: &[u8], physical_prefix: &[u8]) -> ReadOptions {
    let mut end = physical_prefix.to_vec();
    // The fixed physical namespace contains bytes below 0xff.
    let index = end.iter().rposition(|byte| *byte < u8::MAX).unwrap();
    end[index] += 1;
    end.truncate(index + 1);
    let mut options = ReadOptions::default();
    options.set_iterate_lower_bound(first.to_vec());
    options.set_iterate_upper_bound(end);
    options
}

/// A lazily opened exact-read cursor confined to a single column namespace.
/// Values are borrowed under the CPU permit and cannot outlive a seek.
pub(crate) struct ColumnBorrowCursor<'a> {
    snapshot: &'a ReadTransaction,
    prefix: Vec<u8>,
    iter: Option<rocksdb::DBRawIteratorWithThreadMode<'a, rocksdb::TransactionDB>>,
}

impl ColumnBorrowCursor<'_> {
    pub(crate) fn read<T>(
        &mut self,
        key: &[u8],
        gate: Option<&super::ScanIo<'_>>,
        read: impl FnOnce(&[u8]) -> crate::types::Result<T>,
    ) -> crate::types::Result<T> {
        let key = physical_key(key).map_err(crate::types::storage)?;
        if !key.starts_with(&self.prefix) {
            return Err(crate::types::storage(
                "column key outside exact-read cursor",
            ));
        }
        let snapshot = self.snapshot;
        let prefix = &self.prefix;
        super::scan_io(gate, || {
            let iter = self.iter.get_or_insert_with(|| {
                #[cfg(test)]
                COLUMN_BORROW_CURSOR_TRACE.with(|trace| trace.set(trace.get() + 1));
                let options = column_iterator_options(prefix, prefix);
                snapshot.snapshot.raw_iterator_opt(options)
            });
            iter.seek(&key);
            iter.status().map_err(io::Error::other)
        })
        .map_err(super::scan_read_error)?;
        let iter = self.iter.as_ref().expect("exact-read cursor invoked");
        if iter.key() != Some(key.as_slice()) {
            return Err(crate::types::storage("missing column engine value"));
        }
        read(
            iter.value()
                .ok_or_else(|| crate::types::storage("column iterator missing value"))?,
        )
    }
}

impl ReadTransaction {
    pub(crate) fn column_borrow_cursor(&self, prefix: &[u8]) -> Result<ColumnBorrowCursor<'_>> {
        Ok(ColumnBorrowCursor {
            snapshot: self,
            prefix: physical_key(prefix)?,
            iter: None,
        })
    }

    /// Visit borrowed records without first materializing a page of keys and values.
    pub(crate) fn column_visit_from_with_io(
        &self,
        prefix: &[u8],
        from: &[u8],
        gate: Option<&super::ScanIo<'_>>,
        mut visit: impl FnMut(&[u8], &[u8]) -> crate::types::Result<bool>,
    ) -> crate::types::Result<()> {
        if !from.starts_with(prefix) {
            return Err(crate::types::storage("invalid column iterator bounds"));
        }
        let physical = physical_key(prefix).map_err(crate::types::storage)?;
        let start = physical_key(from).map_err(crate::types::storage)?;
        let mut iter = self
            .snapshot
            .raw_iterator_opt(column_iterator_options(&start, &physical));
        super::scan_io(gate, || {
            iter.seek(&start);
            iter.status().map_err(io::Error::other)
        })
        .map_err(super::scan_read_error)?;
        while let Some(key) = iter.key() {
            if !key.starts_with(&physical) {
                break;
            }
            let value = iter
                .value()
                .ok_or_else(|| crate::types::storage("column iterator missing value"))?;
            if !visit(&key[PREFIX.len()..], value)? {
                break;
            }
            super::scan_io(gate, || {
                iter.next();
                iter.status().map_err(io::Error::other)
            })
            .map_err(super::scan_read_error)?;
        }
        #[cfg(test)]
        ITER_EOF_TRACE.set(iter.key().is_none());
        iter.status().map_err(crate::types::storage)
    }

    pub(crate) fn column_with_pinned_with_io<T>(
        &self,
        key: &[u8],
        gate: Option<&super::ScanIo<'_>>,
        read: impl FnOnce(&[u8]) -> crate::types::Result<T>,
    ) -> crate::types::Result<T> {
        let key = physical_key(key).map_err(crate::types::storage)?;
        #[cfg(test)]
        COLUMN_BORROW_CURSOR_TRACE.with(|trace| trace.set(trace.get() + 1));
        self.scan_borrowed_record_with_io(&key, gate, read)?
            .ok_or_else(|| crate::types::storage("missing column engine value"))
    }

    pub(crate) fn column_with_optional_pinned_with_io<T>(
        &self,
        key: &[u8],
        gate: Option<&super::ScanIo<'_>>,
        read: impl FnOnce(&[u8]) -> crate::types::Result<T>,
    ) -> crate::types::Result<Option<T>> {
        let key = physical_key(key).map_err(crate::types::storage)?;
        self.scan_borrowed_record_with_io(&key, gate, read)
    }

    /// Seek on the snapshot without CPU; inspect and copy the pinned value only
    /// after the permit has been reacquired.
    pub(crate) fn column_get_bounded_with_io(
        &self,
        key: impl AsRef<[u8]>,
        max_bytes: usize,
        gate: Option<&super::ScanIo<'_>>,
    ) -> Result<Option<Vec<u8>>> {
        if gate.is_none() {
            return self.column_get_bounded(key, max_bytes);
        }
        let key = physical_key(key.as_ref())?;
        self.borrow_physical_record_with_io(&key, gate, |value| copy_column_value(value, max_bytes))
    }

    /// Visit snapshot records after native seek/next has returned and CPU is held.
    pub(crate) fn column_visit_raw_with_io(
        &self,
        prefix: &[u8],
        from: &[u8],
        gate: Option<&super::ScanIo<'_>>,
        mut visit: impl FnMut(&[u8], &[u8]) -> Result<bool>,
    ) -> Result<()> {
        if !from.starts_with(prefix) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "invalid column iterator bounds",
            ));
        }
        let physical = physical_key(prefix)?;
        let start = physical_key(from)?;
        let mut iter = self
            .snapshot
            .raw_iterator_opt(column_iterator_options(&start, &physical));
        super::scan_io(gate, || {
            iter.seek(&start);
            iter.status().map_err(io::Error::other)
        })?;
        while let Some(key) = iter.key() {
            if !key.starts_with(&physical) {
                break;
            }
            let value = iter
                .value()
                .ok_or_else(|| io::Error::other("column iterator missing value"))?;
            if !visit(&key[PREFIX.len()..], value)? {
                break;
            }
            super::scan_io(gate, || {
                iter.next();
                iter.status().map_err(io::Error::other)
            })?;
        }
        #[cfg(test)]
        ITER_EOF_TRACE.set(iter.key().is_none());
        iter.status().map_err(io::Error::other)
    }

    /// Bytes allocated for the physical form of a logical column key.
    pub(crate) fn column_physical_key_bytes(key: &[u8]) -> Option<usize> {
        PREFIX.len().checked_add(key.len())
    }

    /// Find the first logical key at or after `from` without copying its value.
    pub(crate) fn column_next_key(&self, prefix: &[u8], from: &[u8]) -> Result<Option<Vec<u8>>> {
        self.column_next_key_bounded(prefix, from, usize::MAX)
    }

    pub(crate) fn column_next_key_bounded(
        &self,
        prefix: &[u8],
        from: &[u8],
        max_len: usize,
    ) -> Result<Option<Vec<u8>>> {
        if !from.starts_with(prefix) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "invalid column key bounds",
            ));
        }
        let first = physical_key(from)?;
        let physical_prefix = physical_key(prefix)?;
        let mut iter = self.snapshot.raw_iterator();
        iter.seek(first);
        iter.status().map_err(io::Error::other)?;
        let Some(key) = iter.key().filter(|key| key.starts_with(&physical_prefix)) else {
            return Ok(None);
        };
        let logical = &key[PREFIX.len()..];
        if logical.len() > max_len {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "column engine key exceeds read bound",
            ));
        }
        #[cfg(test)]
        COPY_TRACE.with(|trace| {
            let (keys, values) = trace.get();
            trace.set((keys + 1, values));
        });
        Ok(Some(logical.to_vec()))
    }

    pub(crate) fn column_get(&self, key: impl AsRef<[u8]>) -> Result<Option<Vec<u8>>> {
        self.column_get_bounded(key, usize::MAX)
    }

    pub(crate) fn column_get_bounded(
        &self,
        key: impl AsRef<[u8]>,
        max_bytes: usize,
    ) -> Result<Option<Vec<u8>>> {
        let key = physical_key(key.as_ref())?;
        #[cfg(test)]
        {
            let mut upper = key.clone();
            upper.push(0);
            let mut options = ReadOptions::default();
            options.set_iterate_lower_bound(key.clone());
            options.set_iterate_upper_bound(upper);
            let mut iter = self.snapshot.raw_iterator_opt(options);
            iter.seek(&key);
            iter.status().map_err(io::Error::other)?;
            if iter.key() != Some(key.as_slice()) {
                return Ok(None);
            }
            let value = iter
                .value()
                .ok_or_else(|| io::Error::other("column iterator missing value"))?;
            if value.len() > max_bytes {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "column engine value exceeds read bound",
                ));
            }
            Ok(Some(value.to_vec()))
        }
        #[cfg(not(test))]
        self.snapshot
            .get_pinned(key)
            .map_err(io::Error::other)?
            .map(|value| copy_column_value(&value, max_bytes))
            .transpose()
    }

    /// Iterate up to `limit` records in the logical prefix, starting at `from`.
    pub(crate) fn column_page<'a>(
        &'a self,
        prefix: &[u8],
        from: &[u8],
        limit: usize,
    ) -> Result<impl Iterator<Item = super::table::RawItem> + 'a> {
        if !from.starts_with(prefix) || limit == 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "invalid column engine page bounds",
            ));
        }
        let first = physical_key(from)?;
        let options = column_iterator_options(&first, &physical_key(prefix)?);
        let items = self
            .snapshot
            .iterator_opt(IteratorMode::From(&first, Direction::Forward), options);
        Ok(items.take(limit).map(|item| {
            let (key, value) = item.map_err(io::Error::other)?;
            let logical = key.strip_prefix(PREFIX).ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::InvalidData,
                    "invalid column engine namespace",
                )
            })?;
            Ok((logical.into(), value))
        }))
    }
}

impl WriteTransaction {
    pub(crate) fn require_column_exclusive(&self) -> Result<()> {
        if self.lease.1 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "column snapshot requires exclusive writer",
            ));
        }
        Ok(())
    }

    /// Enumerate a prefix in the native transaction, including staged writes.
    #[cfg(test)]
    pub(crate) fn column_keys(&self, prefix: &[u8]) -> Result<Vec<Vec<u8>>> {
        let first = physical_key(prefix)?;
        let mut keys = Vec::new();
        for item in self
            .tx
            .iterator(IteratorMode::From(&first, Direction::Forward))
        {
            let (key, _) = item.map_err(io::Error::other)?;
            if !key.starts_with(&first) {
                break;
            }
            keys.push(key[PREFIX.len()..].to_vec());
        }
        Ok(keys)
    }

    /// Read a private record from the current database state rather than the
    /// transaction's older SQL snapshot. Only an explicit reference grants
    /// access; the record is validated before its rows are returned.
    pub(crate) fn column_read_private(
        &self,
        reference: &crate::column_buffer::FragmentRef,
        max_bytes: usize,
    ) -> Result<Vec<crate::column_buffer::StagedRow>> {
        let value = self.column_pin_private(reference, max_bytes)?;
        crate::column_buffer::fragment_rows(&value, reference)
    }

    pub(super) fn column_pin_private(
        &self,
        reference: &crate::column_buffer::FragmentRef,
        max_bytes: usize,
    ) -> Result<rocksdb::DBPinnableSlice<'_>> {
        #[cfg(test)]
        super::SQL_COLUMN_MERGE_READS.with(|count| count.set(count.get() + 1));
        if reference.bytes > max_bytes {
            return Err(io::Error::other("private fragment exceeds read budget"));
        }
        let key = physical_key(&reference.key())?;
        let visible = self
            .lease
            .0
            .visibility
            .try_read()
            .inspect_err(|_| self.poisoned.set(true))?;
        let value = self
            .lease
            .0
            .db
            .get_pinned(key)
            .map_err(io::Error::other)?
            .ok_or_else(|| crate::column_buffer::invalid("missing private fragment"))?;
        drop(visible);
        if value.len() > max_bytes {
            return Err(crate::column_buffer::invalid(
                "private fragment exceeds read budget",
            ));
        }
        Ok(value)
    }

    pub(crate) fn column_get(&self, key: impl AsRef<[u8]>) -> Result<Option<Vec<u8>>> {
        self.column_get_bounded(key, usize::MAX)
    }

    pub(crate) fn column_get_bounded(
        &self,
        key: impl AsRef<[u8]>,
        max_bytes: usize,
    ) -> Result<Option<Vec<u8>>> {
        let fetch = || {
            self.tx
                .get_pinned(physical_key(key.as_ref())?)
                .map_err(io::Error::other)?
                .map(|value| copy_column_value(&value, max_bytes))
                .transpose()
        };
        #[cfg(test)]
        if self.test_closed_access.get() {
            reject_private(key.as_ref())?;
            return fetch();
        }
        // A writer can already own native keys. Waiting for the gate here
        // can prevent the publisher from acquiring one of those keys.
        #[cfg(test)]
        super::TEST_COLUMN_LATEST_ENTERED.with(|slot| {
            if let Some(sender) = slot.borrow_mut().take() {
                let _ = sender.try_send(());
            }
        });
        let _visible = self
            .lease
            .0
            .visibility
            .try_read()
            .inspect_err(|_| self.poisoned.set(true))?;
        fetch()
    }

    pub(crate) fn column_lock(&self, key: impl AsRef<[u8]>) -> Result<Option<Vec<u8>>> {
        self.column_lock_checked(key.as_ref(), || {})
    }

    fn column_lock_checked(
        &self,
        key: &[u8],
        after_check: impl FnOnce(),
    ) -> Result<Option<Vec<u8>>> {
        reject_private(key)?;
        #[cfg(test)]
        if self.test_closed_access.get() {
            after_check();
            if let Some(locks) = self.test_column_locks.borrow_mut().as_mut() {
                locks.push(key.to_vec());
            }
            let value = self
                .tx
                .get_for_update(physical_key(key)?, true)
                .map_err(io::Error::other)?;
            self.test_closed_reads
                .borrow_mut()
                .push((key.to_vec(), value.clone()));
            return Ok(value);
        }
        // This transaction may already hold other native key locks. Neither
        // check may wait for a visibility writer, and RocksDB must not wait
        // for a key while holding the gate.
        drop(
            self.lease
                .0
                .visibility
                .try_read()
                .inspect_err(|_| self.poisoned.set(true))?,
        );
        after_check();
        #[cfg(test)]
        if let Some(locks) = self.test_column_locks.borrow_mut().as_mut() {
            locks.push(key.to_vec());
        }
        let value = self
            .tx
            .get_for_update(physical_key(key)?, true)
            .map_err(io::Error::other)?;
        // A gate can close between the first check and the native read. Never
        // wait for it with a key lock held; reject and force a rollback.
        let _visible = self
            .lease
            .0
            .visibility
            .try_read()
            .inspect_err(|_| self.poisoned.set(true))?;
        Ok(value)
    }

    pub(crate) fn column_put(&self, key: impl AsRef<[u8]>, value: impl AsRef<[u8]>) -> Result<()> {
        reject_private(key.as_ref())?;
        self.physical_put(physical_key(key.as_ref())?, value)
    }

    pub(crate) fn column_delete(&self, key: impl AsRef<[u8]>) -> Result<()> {
        reject_private(key.as_ref())?;
        self.physical_delete(physical_key(key.as_ref())?)
    }

    /// Visit this transaction's own column keys, including unpublished puts.
    /// The snapshot taken at begin_write does not see those puts.
    pub(crate) fn column_visit_own(
        &self,
        prefix: &[u8],
        mut visit: impl FnMut(&[u8], &[u8]) -> Result<bool>,
    ) -> Result<()> {
        let physical = physical_key(prefix)?;
        let options = column_iterator_options(&physical, &physical);
        let _visible = self
            .lease
            .0
            .visibility
            .try_read()
            .inspect_err(|_| self.poisoned.set(true))?;
        let iter = self
            .tx
            .iterator_opt(IteratorMode::From(&physical, Direction::Forward), options);
        for item in iter {
            let (key, value) = item.map_err(io::Error::other)?;
            if !key.starts_with(&physical) {
                break;
            }
            if !visit(&key[PREFIX.len()..], &value)? {
                break;
            }
        }
        Ok(())
    }
}

pub(super) fn reject_private(key: &[u8]) -> Result<()> {
    if key.starts_with(&[1, 8]) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "private fragments require the synchronous owner",
        ));
    }
    Ok(())
}

/// Best-effort cleanup for a dropped SQL writer. The auxiliary gate remains
/// poisoned on any uncertain synchronous outcome.
pub(super) fn cleanup_private_on_drop<'a>(
    owner: &super::Inner,
    references: impl Iterator<Item = &'a crate::column_buffer::FragmentRef>,
) -> Result<()> {
    delete_private(owner, references, |batch| {
        let mut options = WriteOptions::default();
        options.set_sync(true);
        owner
            .db
            .write_opt(batch, &options)
            .map_err(io::Error::other)
    })
}

fn delete_private<'a>(
    owner: &super::Inner,
    references: impl Iterator<Item = &'a crate::column_buffer::FragmentRef>,
    sync: impl FnOnce(WriteBatchWithTransaction<true>) -> Result<()>,
) -> Result<()> {
    let mut keys = references.peekable();
    if keys.peek().is_none() {
        return Ok(());
    }
    #[cfg(test)]
    super::TEST_PRIVATE_CLEANUP_ENTERED.with(|slot| {
        if let Some(sender) = slot.borrow_mut().take() {
            let _ = sender.send(());
        }
    });
    let mut aux = owner
        .column_aux
        .lock()
        .map_err(|_| io::Error::other("column auxiliary gate poisoned"))?;
    if aux.uncertain {
        return Err(io::Error::other(
            "column sync outcome unknown; reopen required",
        ));
    }
    let mut batch = WriteBatchWithTransaction::<true>::default();
    for reference in keys {
        batch.delete(physical_key(&reference.key())?);
    }
    if let Err(error) = sync(batch) {
        aux.uncertain = true;
        return Err(error);
    }
    Ok(())
}

const COUNTERS: [&[u8]; 4] = [
    b"\x01format\0column_last_row_id",
    b"\x01format\0column_last_block_id",
    b"\x01format\0column_last_transaction_id",
    b"\x01format\0column_last_generation_id",
];

// The failure flag and the unused durable IDs are ordered by column_aux.
#[derive(Default)]
pub(super) struct ColumnAux {
    uncertain: bool,
    row_ids: IdentityWindow,
    transaction_ids: IdentityWindow,
}

const ID_WINDOW_SIZE: u64 = 32;

#[derive(Default)]
struct IdentityWindow {
    used_through: u64,
    end: u64,
}

impl IdentityWindow {
    fn take(&mut self, count: u64) -> Option<RangeInclusive<u64>> {
        if self.end - self.used_through < count {
            return None;
        }
        let first = self.used_through + 1;
        self.used_through += count;
        Some(first..=self.used_through)
    }
}

#[cfg(test)]
thread_local! {
    static COLUMN_ROW_RESERVATIONS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

impl WriteTransaction {
    #[cfg(test)]
    pub(crate) fn take_column_row_reservations_for_test() -> usize {
        COLUMN_ROW_RESERVATIONS.with(|count| count.replace(0))
    }

    #[cfg(test)]
    pub(crate) fn corrupt_private_for_test(&self, logical: &[u8], value: &[u8]) -> Result<()> {
        let mut batch = WriteBatchWithTransaction::<true>::default();
        batch.put(physical_key(logical)?, value);
        self.column_sync(batch)
    }

    #[cfg(test)]
    pub(crate) fn fail_after_column_sync_for_test(&self) {
        self.column_fail_sync.set(2);
    }

    // All auxiliary writes are direct, synchronous WAL batches; no native key
    // locks are acquired under the auxiliary mutex. Commit never takes it.
    fn column_sync(&self, batch: WriteBatchWithTransaction<true>) -> Result<()> {
        #[cfg(test)]
        let fault = self.column_fail_sync.replace(0);
        #[cfg(test)]
        if fault == 1 {
            return Err(io::Error::other("injected column sync failure"));
        }
        let mut options = WriteOptions::default();
        options.set_sync(true);
        self.lease
            .0
            .db
            .write_opt(batch, &options)
            .map_err(io::Error::other)?;
        #[cfg(test)]
        if fault == 2 {
            return Err(io::Error::other("injected uncertain column sync outcome"));
        }
        Ok(())
    }

    pub(crate) fn column_stage_private(&self, logical: &[u8], value: &[u8]) -> Result<()> {
        self.column_stage_private_batch(std::iter::once((logical, value)))
    }

    pub(super) fn column_stage_private_batch<'a>(
        &self,
        entries: impl Iterator<Item = (impl AsRef<[u8]>, &'a [u8])>,
    ) -> Result<()> {
        let mut aux = self
            .lease
            .0
            .column_aux
            .lock()
            .map_err(|_| io::Error::other("column auxiliary gate poisoned"))?;
        if aux.uncertain {
            return Err(io::Error::other(
                "column sync outcome unknown; reopen required",
            ));
        }
        let mut batch = WriteBatchWithTransaction::<true>::default();
        let mut previous = None;
        for (logical, value) in entries {
            let logical = logical.as_ref();
            if logical.len() != 38 || !logical.starts_with(&[1, 8]) {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "invalid private fragment key",
                ));
            }
            let key = physical_key(logical)?;
            if previous.as_ref().is_some_and(|old| old >= &key) {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "unordered private fragment batch",
                ));
            }
            match self.lease.0.db.get(&key).map_err(io::Error::other)? {
                Some(existing) if existing != value => {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "private fragment identity reused with different contents",
                    ));
                }
                Some(_) => {}
                None => batch.put(&key, value),
            }
            previous = Some(key);
        }
        if batch.is_empty() {
            return Ok(());
        }
        if let Err(error) = self.column_sync(batch) {
            aux.uncertain = true;
            return Err(error);
        }
        Ok(())
    }

    pub(crate) fn column_reserve_ids(
        &self,
        kind: usize,
        count: u64,
    ) -> Result<RangeInclusive<u64>> {
        self.column_reserve_ids_up_to(kind, count, count)
    }

    pub(crate) fn column_reserve_ids_up_to(
        &self,
        kind: usize,
        count: u64,
        preferred: u64,
    ) -> Result<RangeInclusive<u64>> {
        if kind >= COUNTERS.len() || count == 0 || preferred < count {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "invalid column identity reservation",
            ));
        }
        let mut aux = self
            .lease
            .0
            .column_aux
            .lock()
            .map_err(|_| io::Error::other("column auxiliary gate poisoned"))?;
        if aux.uncertain {
            return Err(io::Error::other(
                "column identity sync outcome unknown; reopen required",
            ));
        }
        let mut window = match kind {
            0 => Some(&mut aux.row_ids),
            2 => Some(&mut aux.transaction_ids),
            _ => None,
        };
        let shared = window.is_some() && preferred == count;
        if shared && let Some(ids) = window.as_deref_mut().and_then(|window| window.take(count)) {
            return Ok(ids);
        }

        let db = &self.lease.0.db;
        let values = COUNTERS
            .iter()
            .map(|key| db.get(key).map_err(io::Error::other))
            .collect::<Result<Vec<_>>>()?;
        let present = values.iter().filter(|v| v.is_some()).count();
        let mut batch = WriteBatchWithTransaction::<true>::default();
        if present == 0 {
            // Exclusive admission excludes uncommitted legacy writers as well
            // as commits racing bootstrap. Shared writers must initialize first.
            if self.lease.1 {
                return Err(io::Error::other(
                    "column identity bootstrap requires an exclusive writer",
                ));
            }
            for prefix in [
                &[1, 2][..],
                &[1, 3],
                &[1, 4],
                &[1, 5],
                &[1, 6],
                &[1, 7],
                &[1, 8],
                &[1, 9, 3],
                &[1, 9, 4],
            ] {
                let start = physical_key(prefix)?;
                if self
                    .tx
                    .iterator(IteratorMode::From(&start, Direction::Forward))
                    .next()
                    .transpose()
                    .map_err(io::Error::other)?
                    .is_some_and(|(key, _)| key.starts_with(&start))
                {
                    return Err(io::Error::other(
                        "column identity bootstrap requires existing-key migration",
                    ));
                }
            }
            for key in COUNTERS {
                batch.put(key, 0u64.to_le_bytes());
            }
        } else if present != COUNTERS.len() {
            return Err(io::Error::other("incomplete column identity counters"));
        }
        let previous = match &values[kind] {
            None => 0,
            Some(value) => u64::from_le_bytes(value.as_slice().try_into().map_err(|_| {
                io::Error::new(
                    io::ErrorKind::InvalidData,
                    "invalid column identity counter",
                )
            })?),
        };
        let durable_count = if shared {
            count.max(ID_WINDOW_SIZE)
        } else {
            preferred
        };
        let last = previous
            .checked_add(durable_count)
            .or_else(|| previous.checked_add(count))
            .ok_or_else(|| {
                io::Error::new(io::ErrorKind::OutOfMemory, "column identities exhausted")
            })?;
        batch.put(COUNTERS[kind], last.to_le_bytes());
        #[cfg(test)]
        super::test_crash_marker("MORS_TEST_ID_BEFORE_SYNC")?;
        if let Err(error) = self.column_sync(batch) {
            aux.uncertain = true;
            return Err(error);
        }
        #[cfg(test)]
        if let Err(error) = super::test_crash_marker("MORS_TEST_ID_AFTER_SYNC") {
            aux.uncertain = true;
            return Err(error);
        }
        #[cfg(test)]
        if kind == 0 {
            COLUMN_ROW_RESERVATIONS.with(|count| count.set(count.get() + 1));
        }
        let granted = if shared { previous + count } else { last };
        if let Some(window) = window {
            // Advance only after sync. Discard an insufficient older suffix
            // instead of returning a range spanning two reservations.
            *window = IdentityWindow {
                used_through: granted,
                end: last,
            };
        }
        Ok((previous + 1)..=granted)
    }
}

impl crate::column_buffer::PrivateWrites {
    /// Stage through an existing lease. A failed synchronous write has an
    /// uncertain outcome: retain the buffer and reopen before retrying its ID.
    pub(crate) fn stage_in(&mut self, tx: &WriteTransaction) -> io::Result<()> {
        if self.pending {
            return Err(io::Error::other(
                "fragment commit outcome must be resolved before publish",
            ));
        }
        if self.buffer.len() == 0 {
            return Ok(());
        }
        let piece = self.reserve_fragment(0)?;
        let mut attempted_commit = false;
        let reference = self.flush_fragment(piece, |reference, bytes| {
            if let Err(error) = tx.column_stage_private(&reference.key(), &bytes) {
                attempted_commit = error.kind() == io::ErrorKind::Other;
                return Err(error);
            }
            #[cfg(test)]
            if reference.tenant == 0 && reference.table == 0 && reference.generation == 0 {
                super::test_crash_marker("MORS_TEST_COLUMN_PRIVATE_FRAGMENT_SYNCED")?;
            }
            Ok(reference)
        });
        match reference {
            Ok(reference) => self.accept_fragment(reference),
            Err(error) => {
                self.pending |= attempted_commit;
                return Err(error);
            }
        }
        Ok(())
    }

    pub(super) fn reserve_fragment(&mut self, queued: usize) -> Result<u32> {
        if self.fragments.len() + self.retired_fragments.len() + queued >= self.fragment_limit {
            return Err(io::Error::other("fragment reference budget exhausted"));
        }
        self.fragments
            .try_reserve(queued + 1)
            .map_err(|_| io::Error::other("fragment reference allocation failed"))?;
        self.next_piece
            .checked_add(u32::try_from(queued + 1).map_err(io::Error::other)?)
            .map(|end| end - 1)
            .ok_or_else(|| crate::column_buffer::invalid("fragment IDs exhausted"))
    }

    pub(super) fn accept_fragment(&mut self, reference: crate::column_buffer::FragmentRef) {
        debug_assert_eq!(reference.piece, self.next_piece);
        self.next_piece += 1;
        self.fragments.push(reference);
    }

    pub(super) fn flush_fragment<T>(
        &mut self,
        piece: u32,
        accept: impl FnOnce(crate::column_buffer::FragmentRef, Vec<u8>) -> Result<T>,
    ) -> Result<T> {
        let mut staged = None;
        self.buffer.flush(|rows| {
            let bytes = crate::column_buffer::encode_fragment(rows, self.fragment_bytes)?;
            let (first_sequence, last_sequence) = rows
                .iter()
                .map(|row| row.sequence)
                .fold((u64::MAX, 0), |(first, last), seq| {
                    (first.min(seq), last.max(seq))
                });
            let end_sequence = last_sequence
                .checked_add(1)
                .filter(|end| first_sequence < *end)
                .ok_or_else(|| crate::column_buffer::invalid("invalid fragment sequence"))?;
            let reference = crate::column_buffer::FragmentRef {
                tenant: self.tenant,
                table: self.table,
                owner: self.owner,
                generation: self.generation,
                piece,
                bytes: bytes.len(),
                checksum: crc32fast::hash(&bytes),
                first_sequence,
                end_sequence,
            };
            staged = Some(accept(reference, bytes)?);
            Ok::<_, io::Error>(())
        })?;
        Ok(staged.expect("nonempty fragment staged"))
    }
}

#[cfg(test)]
mod visibility_tests {
    use super::*;
    use crate::rocks::{Database, ReadableDatabase};
    use std::sync::mpsc;
    use std::time::Duration;

    #[test]
    fn w4_p1b3_native_borrowed_iterators_stop_at_prefix_bound() -> Result<()> {
        let path = std::env::temp_dir().join(format!(
            "mors-r3-prefix-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let db = Database::builder().create(&path)?;
        let prefix = [1, 2, 42, 255];
        for key in [[1, 2, 42, 255, 0], [1, 2, 42, 255, 1], [1, 2, 43, 0, 0]] {
            db.0.db
                .put(physical_key(&key)?, b"x")
                .map_err(io::Error::other)?;
        }
        let snapshot = db.begin_read()?;
        let gate = |read: &mut dyn FnMut() -> crate::types::Result<()>| read();
        let mut seen = Vec::new();
        ITER_EOF_TRACE.set(false);
        snapshot
            .column_visit_from_with_io(&prefix, &prefix, Some(&gate), |key, _| {
                seen.push(key.to_vec());
                Ok(true)
            })
            .unwrap();
        assert_eq!(seen.len(), 2);
        let typed_eof = ITER_EOF_TRACE.get();
        seen.clear();
        ITER_EOF_TRACE.set(false);
        snapshot.column_visit_raw_with_io(&prefix, &prefix, Some(&gate), |key, _| {
            seen.push(key.to_vec());
            Ok(true)
        })?;
        assert_eq!(seen.len(), 2);
        let raw_eof = ITER_EOF_TRACE.get();
        assert!(
            typed_eof && raw_eof,
            "native iterator EOF: typed={typed_eof}, raw={raw_eof}"
        );
        seen.clear();
        let from = [1, 2, 42, 255, 1];
        snapshot.column_visit_raw_with_io(&prefix, &from, Some(&gate), |key, _| {
            seen.push(key.to_vec());
            Ok(true)
        })?;
        assert_eq!(seen, vec![from.to_vec()]);
        assert!(ITER_EOF_TRACE.get());
        drop(snapshot);
        drop(db);
        std::fs::remove_dir_all(path)?;
        Ok(())
    }

    #[test]
    fn reclaim_sql_private_only_removes_well_formed_zero_scope_keys() -> Result<()> {
        let path = std::env::temp_dir().join(format!(
            "mors-reclaim-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let db = Database::builder().create(&path)?;
        let mut reference = crate::column_buffer::FragmentRef {
            tenant: 0,
            table: 0,
            owner: 1,
            generation: 0,
            piece: 0,
            bytes: 0,
            checksum: 0,
            first_sequence: 0,
            end_sequence: 0,
        };
        for piece in 0..300 {
            reference.piece = piece;
            db.0.db
                .put(physical_key(&reference.key())?, b"x")
                .map_err(io::Error::other)?;
        }
        reference.generation = 1;
        let other_generation = physical_key(&reference.key())?;
        db.0.db
            .put(&other_generation, b"x")
            .map_err(io::Error::other)?;
        reference.generation = 0;
        reference.tenant = 1;
        let other_tenant = physical_key(&reference.key())?;
        db.0.db.put(&other_tenant, b"x").map_err(io::Error::other)?;
        reference.tenant = 0;
        let mut malformed = physical_key(&reference.key())?;
        malformed.push(0);
        db.0.db.put(&malformed, b"x").map_err(io::Error::other)?;
        db.reclaim_sql_private_fragments()?;
        reference.piece = 0;
        assert!(
            db.0.db
                .get(physical_key(&reference.key())?)
                .map_err(io::Error::other)?
                .is_none()
        );
        for key in [&other_generation, &other_tenant, &malformed] {
            assert!(db.0.db.get(key).map_err(io::Error::other)?.is_some());
        }
        drop(db);
        std::fs::remove_dir_all(path)?;
        Ok(())
    }

    #[test]
    fn locking_read_rechecks_without_waiting_and_poisoned_transaction_cannot_commit() -> Result<()>
    {
        let path = std::env::temp_dir().join(format!(
            "mors-lock-visibility-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let db = Database::builder().create(&path)?;
        let writer = db.begin_shared_write()?;
        let owner = db.0.clone();
        let mut options = WriteOptions::default();
        options.set_sync(false);
        let native = owner.db.transaction_opt(&options, &Default::default());
        // Hold this key before the reader attempts get_for_update.
        native
            .put(physical_key(&[1, 2, 42])?, b"unsynced")
            .map_err(io::Error::other)?;
        let (checked_tx, checked_rx) = mpsc::channel();
        let (resume_tx, resume_rx) = mpsc::channel();
        let (result_tx, result_rx) = mpsc::channel();
        let (finish_tx, finish_rx) = mpsc::channel();
        let (committed_tx, committed_rx) = mpsc::channel();
        let reader = std::thread::spawn(move || {
            let result = writer.column_lock_checked(&[1, 2, 42], || {
                checked_tx.send(()).unwrap();
                resume_rx.recv_timeout(Duration::from_secs(2)).unwrap();
            });
            result_tx.send(result.is_err()).unwrap();
            finish_rx.recv_timeout(Duration::from_secs(2)).unwrap();
            committed_tx.send(writer.commit().is_err()).unwrap();
        });
        checked_rx.recv_timeout(Duration::from_secs(2)).unwrap();
        let commit = owner.commit.lock().unwrap();
        let mut closed = owner.visibility.close()?;
        closed.before_native_commit();
        resume_tx.send(()).unwrap();
        assert!(result_rx.recv_timeout(Duration::from_millis(100)).is_err());
        native.commit().map_err(io::Error::other)?;
        // The second check returns an error while the gate is still closed.
        assert!(result_rx.recv_timeout(Duration::from_secs(2)).unwrap());
        owner.db.flush_wal(true).map_err(io::Error::other)?;
        closed.durable();
        drop(commit);
        finish_tx.send(()).unwrap();
        assert!(committed_rx.recv_timeout(Duration::from_secs(2)).unwrap());
        reader.join().unwrap();
        drop(owner);
        drop(db);
        std::fs::remove_dir_all(path)?;
        Ok(())
    }
}

#[cfg(test)]
mod identity_window_tests {
    use super::*;
    use crate::column_buffer::FragmentRef;
    use crate::kv::ReadableDatabase;
    use crate::object_ids::{ColumnIdKind, reserve_column_ids_in};
    use crate::rocks::{ColumnRowMutation, Database};
    use crate::storage::column_format::column_key;
    use crate::storage::column_mvcc::{CommitOutcome, Publisher};

    fn high_water(db: &Database, kind: usize) -> u64 {
        let value = db.0.db.get(COUNTERS[kind]).unwrap().unwrap();
        u64::from_le_bytes(value.try_into().unwrap())
    }

    #[test]
    fn windows_preserve_contiguous_grants_and_capacity() {
        let db = Database::builder()
            .create_with_backend(crate::kv::backends::InMemoryBackend::new())
            .unwrap();
        let tx = db.begin_write().unwrap();
        assert_eq!(tx.column_reserve_ids(0, 31).unwrap(), 1..=31);
        assert_eq!(high_water(&db, 0), 32);
        assert_eq!(tx.column_reserve_ids(0, 2).unwrap(), 33..=34);
        assert_eq!(high_water(&db, 0), 64);
        assert_eq!(tx.column_reserve_ids_up_to(0, 5, 12).unwrap(), 65..=76);
        assert_eq!(tx.column_reserve_ids(0, 40).unwrap(), 77..=116);
        assert_eq!(
            tx.column_reserve_ids(0, u64::MAX - 118).unwrap(),
            117..=u64::MAX - 2
        );
        assert_eq!(
            tx.column_reserve_ids_up_to(0, 2, 16).unwrap(),
            u64::MAX - 1..=u64::MAX
        );
        assert_eq!(
            tx.column_reserve_ids(0, 1).unwrap_err().kind(),
            io::ErrorKind::OutOfMemory
        );

        assert_eq!(
            tx.column_reserve_ids(2, u64::MAX - 2).unwrap(),
            1..=u64::MAX - 2
        );
        assert_eq!(
            tx.column_reserve_ids(2, 2).unwrap(),
            u64::MAX - 1..=u64::MAX
        );
        assert_eq!(
            tx.column_reserve_ids(2, 1).unwrap_err().kind(),
            io::ErrorKind::OutOfMemory
        );
        assert_eq!(high_water(&db, 2), u64::MAX);
    }

    #[test]
    fn auxiliary_failure_fences_cached_ids_of_both_kinds() {
        for operation in [
            "before-sync",
            "after-sync",
            "private-stage",
            "private-delete",
        ] {
            let db = Database::builder()
                .create_with_backend(crate::kv::backends::InMemoryBackend::new())
                .unwrap();
            let tx = db.begin_write().unwrap();
            assert_eq!(tx.column_reserve_ids(0, 1).unwrap(), 1..=1);
            assert_eq!(tx.column_reserve_ids(2, 1).unwrap(), 1..=1);
            let fragment = FragmentRef {
                tenant: 1,
                table: 2,
                owner: 1,
                generation: 3,
                piece: 0,
                bytes: 0,
                checksum: 0,
                first_sequence: 0,
                end_sequence: 0,
            };
            let failure = match operation {
                "before-sync" | "after-sync" => {
                    tx.column_fail_sync
                        .set(if operation == "before-sync" { 1 } else { 2 });
                    tx.column_reserve_ids(0, 32).map(|_| ())
                }
                "private-stage" => {
                    tx.fail_after_column_sync_for_test();
                    tx.column_stage_private(&fragment.key(), b"private")
                }
                _ => {
                    tx.column_stage_private(&fragment.key(), b"private")
                        .unwrap();
                    delete_private(&db.0, std::iter::once(&fragment), |_| {
                        Err(io::Error::other("injected private cleanup sync failure"))
                    })
                }
            };
            assert!(
                failure.unwrap_err().to_string().contains("injected"),
                "{operation}"
            );
            assert_eq!(
                high_water(&db, 0),
                if operation == "after-sync" { 64 } else { 32 }
            );
            assert_eq!(high_water(&db, 2), 32);
            assert!(
                db.published_read_sequence()
                    .unwrap_err()
                    .to_string()
                    .contains("column sync outcome unknown"),
                "{operation}"
            );
            for kind in [0, 2] {
                assert!(
                    tx.column_reserve_ids(kind, 1)
                        .unwrap_err()
                        .to_string()
                        .contains("reopen"),
                    "{operation}, kind={kind}"
                );
            }
        }
    }

    #[test]
    fn new_publications_and_private_spills_share_transaction_identity() {
        let db = Database::builder()
            .create_with_backend(crate::kv::backends::InMemoryBackend::new())
            .unwrap();
        let publisher = Publisher::open(&db).unwrap();
        let tx = db.begin_write().unwrap();
        let id = |tx: &WriteTransaction| {
            *reserve_column_ids_in(tx, ColumnIdKind::Transaction, 1)
                .unwrap()
                .start()
        };
        let first = id(&tx);
        let first_key = column_key(1, 2, 1, 0);
        assert!(matches!(
            Publisher::publish_in(tx, first, None, None, |tx, _| tx
                .column_put(&first_key, b"first")),
            CommitOutcome::Committed(1)
        ));
        let tx = db.begin_write().unwrap();
        WriteTransaction::set_sql_spill_rows_for_test(1);
        let staged = tx.stage_column_row(
            1,
            2,
            3,
            ColumnRowMutation {
                row_id: 1,
                expected: None,
                sort_key: vec![1],
                row: None,
            },
        );
        WriteTransaction::set_sql_spill_rows_for_test(4);
        staged.unwrap();
        let owner = tx
            .column_pending
            .borrow()
            .as_ref()
            .unwrap()
            .writes
            .fragments[0]
            .owner;
        assert_eq!(owner, first + 1);
        assert_eq!(tx.sql_private_fragment_count_for_test(), 1);
        tx.abort().unwrap();

        let tx = db.begin_write().unwrap();
        let next = id(&tx);
        assert_eq!(next, owner + 1);
        assert_eq!(high_water(&db, 2), 32);
        let next_key = column_key(1, 2, 2, 0);
        assert!(matches!(
            Publisher::publish_in(tx, next, None, None, |tx, _| tx
                .column_put(&next_key, b"next")),
            CommitOutcome::Committed(2)
        ));
        let view = publisher.read_view().unwrap();
        assert_eq!(view.committed_transaction(first).unwrap(), Some(1));
        assert_eq!(view.committed_transaction(owner).unwrap(), None);
        assert_eq!(view.committed_transaction(next).unwrap(), Some(2));
        assert_eq!(
            view.snapshot().column_get(first_key).unwrap(),
            Some(b"first".to_vec())
        );
        assert_eq!(
            view.snapshot().column_get(next_key).unwrap(),
            Some(b"next".to_vec())
        );
    }

    #[test]
    fn durable_id_refill_survives_kill_on_either_side_of_sync() {
        const PATH_ENV: &str = "MORS_TEST_ID_KILL_PATH";
        let committed_key = column_key(1, 2, 1, 0);
        let pending_key = column_key(1, 2, 2, 0);
        if let Some(path) = std::env::var_os(PATH_ENV) {
            let path = std::path::PathBuf::from(path);
            let db = Database::builder().open(&path).unwrap();
            let tx = db.begin_write().unwrap();
            tx.column_put(&pending_key, b"pending").unwrap();
            std::fs::write(path.join("ready.arm"), b"arm").unwrap();
            tx.column_reserve_ids(0, 1).unwrap();
            panic!("refill returned before crash checkpoint");
        }
        for (position, checkpoint, expected) in [
            ("before", "MORS_TEST_ID_BEFORE_SYNC", 32),
            ("after", "MORS_TEST_ID_AFTER_SYNC", 64),
        ] {
            let path = std::env::temp_dir()
                .join(format!("mors-id-kill-{position}-{}", std::process::id()));
            {
                let db = Database::builder().create(&path).unwrap();
                let tx = db.begin_write().unwrap();
                assert_eq!(tx.column_reserve_ids(0, 1).unwrap(), 1..=1);
                tx.column_put(&committed_key, b"committed").unwrap();
                tx.commit().unwrap();
            }
            let ready = path.join("ready");
            let mut child = std::process::Command::new(std::env::current_exe().unwrap())
                .arg("--exact")
                .arg(
                    concat!(
                        module_path!(),
                        "::durable_id_refill_survives_kill_on_either_side_of_sync"
                    )
                    .trim_start_matches("mors_kernel::"),
                )
                .env(PATH_ENV, &path)
                .env(checkpoint, &ready)
                .spawn()
                .unwrap();
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
            while !ready.exists() {
                assert!(
                    child.try_wait().unwrap().is_none(),
                    "child exited before {position} marker"
                );
                if std::time::Instant::now() >= deadline {
                    child.kill().unwrap();
                    child.wait().unwrap();
                    panic!("missing {position} checkpoint");
                }
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            child.kill().unwrap();
            assert!(!child.wait().unwrap().success());
            {
                let db = Database::builder().open(&path).unwrap();
                assert_eq!(high_water(&db, 0), expected);
                let view = db.begin_read().unwrap();
                assert_eq!(
                    view.column_get(&committed_key).unwrap(),
                    Some(b"committed".to_vec())
                );
                assert_eq!(view.column_get(&pending_key).unwrap(), None);
                let tx = db.begin_write().unwrap();
                assert_eq!(
                    tx.column_reserve_ids(0, 1).unwrap(),
                    expected + 1..=expected + 1
                );
            }
            std::fs::remove_dir_all(path).unwrap();
        }
    }
}
