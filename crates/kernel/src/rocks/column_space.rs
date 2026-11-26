//! The column engine stores v1 logical keys in a reserved physical namespace.

use super::{ReadTransaction, Result, WriteTransaction};
use rocksdb::{Direction, IteratorMode, ReadOptions};
use std::io;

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
        self.tx
            .get_for_update(physical_key(key.as_ref())?, true)
            .map_err(io::Error::other)
    }

    pub(crate) fn column_put(&self, key: impl AsRef<[u8]>, value: impl AsRef<[u8]>) -> Result<()> {
        self.tx
            .put(physical_key(key.as_ref())?, value)
            .map_err(io::Error::other)
    }

    #[cfg(test)]
    pub(crate) fn column_delete(&self, key: impl AsRef<[u8]>) -> Result<()> {
        self.tx
            .delete(physical_key(key.as_ref())?)
            .map_err(io::Error::other)
    }
}
