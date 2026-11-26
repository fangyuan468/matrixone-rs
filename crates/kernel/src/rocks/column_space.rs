//! The column engine stores v1 logical keys in a reserved physical namespace.

use super::{ReadTransaction, Result, WriteTransaction};
use rocksdb::{Direction, IteratorMode, ReadOptions, WriteBatchWithTransaction, WriteOptions};
use std::io;
use std::ops::RangeInclusive;

const PREFIX: &[u8] = b"\x05column/";

fn physical_key(logical: &[u8]) -> Result<Vec<u8>> {
    if !matches!(logical, [1, 1..=9, ..]) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "invalid v1 column engine key",
        ));
    }
    Ok([PREFIX, logical].concat())
}

impl ReadTransaction {
    pub(crate) fn column_get(&self, key: impl AsRef<[u8]>) -> Result<Option<Vec<u8>>> {
        self.column_get_bounded(key, usize::MAX)
    }

    pub(crate) fn column_get_bounded(
        &self,
        key: impl AsRef<[u8]>,
        max_bytes: usize,
    ) -> Result<Option<Vec<u8>>> {
        let key = physical_key(key.as_ref())?;
        self.snapshot
            .get_pinned(key)
            .map_err(io::Error::other)?
            .map(|value| {
                if value.len() > max_bytes {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "column engine value exceeds read bound",
                    ));
                }
                Ok(value.to_vec())
            })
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
        let mut end = physical_key(prefix)?;
        let index = end.iter().rposition(|byte| *byte < u8::MAX).unwrap();
        end[index] += 1;
        end.truncate(index + 1);
        let mut options = ReadOptions::default();
        options.set_iterate_lower_bound(first.clone());
        options.set_iterate_upper_bound(end);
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
    pub(crate) fn column_get(&self, key: impl AsRef<[u8]>) -> Result<Option<Vec<u8>>> {
        self.tx
            .get(physical_key(key.as_ref())?)
            .map_err(io::Error::other)
    }

    pub(crate) fn column_lock(&self, key: impl AsRef<[u8]>) -> Result<Option<Vec<u8>>> {
        reject_private(key.as_ref())?;
        self.tx
            .get_for_update(physical_key(key.as_ref())?, true)
            .map_err(io::Error::other)
    }

    pub(crate) fn column_put(&self, key: impl AsRef<[u8]>, value: impl AsRef<[u8]>) -> Result<()> {
        reject_private(key.as_ref())?;
        self.tx
            .put(physical_key(key.as_ref())?, value)
            .map_err(io::Error::other)
    }

    #[cfg(test)]
    pub(crate) fn column_delete(&self, key: impl AsRef<[u8]>) -> Result<()> {
        reject_private(key.as_ref())?;
        self.tx
            .delete(physical_key(key.as_ref())?)
            .map_err(io::Error::other)
    }
}

fn reject_private(key: &[u8]) -> Result<()> {
    if key.starts_with(&[1, 8]) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "private fragments require the synchronous owner",
        ));
    }
    Ok(())
}

const COUNTERS: [&[u8]; 4] = [
    b"\x01format\0column_last_row_id",
    b"\x01format\0column_last_block_id",
    b"\x01format\0column_last_transaction_id",
    b"\x01format\0column_last_generation_id",
];

impl WriteTransaction {
    #[cfg(test)]
    pub(crate) fn corrupt_private_for_test(&self, logical: &[u8], value: &[u8]) -> Result<()> {
        let mut batch = WriteBatchWithTransaction::<true>::default();
        batch.put(physical_key(logical)?, value);
        self.column_sync(batch)
    }

    #[cfg(test)]
    pub(crate) fn fail_next_column_sync_for_test(&self) {
        self.column_fail_sync.set(1);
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
        if logical.len() != 38 || !logical.starts_with(&[1, 8]) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "invalid private fragment key",
            ));
        }
        let key = physical_key(logical)?;
        let mut uncertain = self
            .lease
            .0
            .column_aux
            .lock()
            .map_err(|_| io::Error::other("column auxiliary gate poisoned"))?;
        if *uncertain {
            return Err(io::Error::other(
                "column sync outcome unknown; reopen required",
            ));
        }
        match self.lease.0.db.get(&key).map_err(io::Error::other)? {
            Some(existing) if existing != value => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "private fragment identity reused with different contents",
                ));
            }
            Some(_) => return Ok(()),
            None => {}
        }
        let mut batch = WriteBatchWithTransaction::<true>::default();
        batch.put(key, value);
        if let Err(error) = self.column_sync(batch) {
            *uncertain = true;
            return Err(error);
        }
        Ok(())
    }

    pub(crate) fn column_reserve_ids(
        &self,
        kind: usize,
        count: u64,
    ) -> Result<RangeInclusive<u64>> {
        if kind >= COUNTERS.len() || count == 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "invalid column identity reservation",
            ));
        }
        let mut uncertain = self
            .lease
            .0
            .column_aux
            .lock()
            .map_err(|_| io::Error::other("column auxiliary gate poisoned"))?;
        if *uncertain {
            return Err(io::Error::other(
                "column identity sync outcome unknown; reopen required",
            ));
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
        let last = previous.checked_add(count).ok_or_else(|| {
            io::Error::new(io::ErrorKind::OutOfMemory, "column identities exhausted")
        })?;
        batch.put(COUNTERS[kind], last.to_le_bytes());
        if let Err(error) = self.column_sync(batch) {
            *uncertain = true;
            return Err(error);
        }
        Ok((previous + 1)..=last)
    }
}
