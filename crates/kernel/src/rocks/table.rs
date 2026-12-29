use super::codec::{Key, Value};
use super::*;
use rocksdb::ReadOptions;
use std::{
    borrow::Borrow,
    marker::PhantomData,
    ops::{Bound, RangeBounds},
};

#[derive(Clone, Copy)]
pub(super) enum Source<'a> {
    Read(&'a ReadTransaction),
    Write(&'a WriteTransaction),
}
pub(super) type RawItem = Result<(Box<[u8]>, Box<[u8]>)>;
pub(super) type RawIter<'a> = Box<dyn Iterator<Item = RawItem> + 'a>;
#[cfg(test)]
thread_local! {
    static TEST_READ_MARKER_GETS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

impl<'a> Source<'a> {
    pub(super) fn get(self, key: &[u8]) -> Result<Option<Vec<u8>>> {
        // Only secondary-index entries can be present in the SQL overlay.
        // Catalog reads during replay must not reenter the held workspace lock.
        if let Self::Read(tx) = self
            && let Some(writes) = tx.sql_writes()
            && key.starts_with(sql_writes::SECONDARY_PREFIX)
            && let Some(value) = writes.get_kv(key)
        {
            return Ok(value.map(|v| v.bytes().to_vec()));
        }
        self.raw_get(key)
    }
    pub(super) fn raw_get(self, key: &[u8]) -> Result<Option<Vec<u8>>> {
        #[cfg(test)]
        if matches!(self, Self::Read(_)) && key.first() == Some(&0) {
            TEST_READ_MARKER_GETS.with(|count| count.set(count.get() + 1));
        }
        match self {
            Self::Read(tx) => tx.snapshot.get(key),
            Self::Write(tx) => {
                let _visible = if tx.statement_snapshot.is_none() {
                    Some(
                        tx.lease
                            .0
                            .visibility
                            .try_read()
                            .inspect_err(|_| tx.poisoned.set(true))?,
                    )
                } else {
                    None
                };
                let mut options = ReadOptions::default();
                if let Some(snapshot) = &tx.statement_snapshot {
                    options.set_snapshot(&*snapshot.snapshot);
                }
                tx.tx.get_opt(key, &options)
            }
        }
        .map_err(io::Error::other)
    }
    fn iter(self, low: Vec<u8>, high: Vec<u8>, mode: IteratorMode<'_>) -> RawIter<'a> {
        self.iter_page(low, high, mode, 64)
    }
    pub(super) fn iter_page(
        self,
        low: Vec<u8>,
        high: Vec<u8>,
        mode: IteratorMode<'_>,
        page: usize,
    ) -> RawIter<'a> {
        let reverse = matches!(mode, IteratorMode::End);
        let mut base = self
            .raw_iter_page(low.clone(), high.clone(), mode, page)
            .peekable();
        let Self::Read(tx) = self else {
            return Box::new(base);
        };
        let Some(writes) = tx.sql_writes() else {
            return Box::new(base);
        };
        let (mut lo, mut hi) = (low, high);
        let mut overlay = None;
        Box::new(std::iter::from_fn(move || {
            loop {
                if overlay.is_none() && lo < hi {
                    overlay = writes.next_kv(&lo, &hi, reverse);
                }
                if matches!(base.peek(), Some(Err(_))) {
                    return base.next();
                }
                let key = base
                    .peek()
                    .and_then(|v| v.as_ref().ok())
                    .map(|(k, _)| k.as_ref());
                let pick_overlay = match (key, overlay.as_ref()) {
                    (_, None) => false,
                    (None, Some(_)) => true,
                    (Some(k), Some((o, _))) => {
                        if reverse {
                            o.as_ref() >= k
                        } else {
                            o.as_ref() <= k
                        }
                    }
                };
                if !pick_overlay {
                    return base.next();
                }
                let (k, v) = overlay.take().unwrap();
                if key == Some(k.as_ref()) {
                    base.next();
                }
                if reverse {
                    hi = k.to_vec();
                } else {
                    lo = k.to_vec();
                    lo.push(0);
                }
                if let Some(v) = v {
                    return Some(Ok((k, v.bytes().into())));
                }
            }
        }))
    }
    pub(super) fn raw_iter_page(
        self,
        low: Vec<u8>,
        high: Vec<u8>,
        mode: IteratorMode<'_>,
        page: usize,
    ) -> RawIter<'a> {
        let options = move |lo: &[u8], hi: &[u8]| {
            let mut opts = ReadOptions::default();
            opts.set_iterate_lower_bound(lo.to_vec());
            opts.set_iterate_upper_bound(hi.to_vec());
            if let Self::Write(tx) = self
                && let Some(snapshot) = &tx.statement_snapshot
            {
                opts.set_snapshot(&*snapshot.snapshot);
            }
            opts
        };
        if let Self::Read(tx) = self {
            return Box::new(
                tx.snapshot
                    .iterator_opt(mode, options(&low, &high))
                    .map(|item| item.map_err(io::Error::other)),
            );
        }
        let Self::Write(tx) = self else {
            unreachable!()
        };
        // RocksDB invalidates write-batch iterator slices when the transaction
        // is modified. A SQL callback may update another table or this row.
        // Release native cursors before handing owned records to the caller.
        let reverse = matches!(mode, IteratorMode::End);
        let (mut low, mut high) = (low, high);
        let mut buffered = std::collections::VecDeque::new();
        let mut done = false;
        Box::new(std::iter::from_fn(move || {
            if buffered.is_empty() && !done {
                let _visible = if tx.statement_snapshot.is_none() {
                    match tx.lease.0.visibility.try_read() {
                        Ok(visible) => Some(visible),
                        Err(error) => {
                            tx.poisoned.set(true);
                            done = true;
                            return Some(Err(error));
                        }
                    }
                } else {
                    None
                };
                let direction = if reverse {
                    IteratorMode::End
                } else {
                    IteratorMode::Start
                };
                let mut iter = tx.tx.iterator_opt(direction, options(&low, &high));
                let mut bytes = 0usize;
                while buffered.len() < page && bytes < 64 * 1024 {
                    match iter.next() {
                        Some(Ok((key, value))) => {
                            // Enforce bounds on the write-batch overlay too.
                            if key.as_ref() < low.as_slice() || key.as_ref() >= high.as_slice() {
                                done = true;
                                break;
                            }
                            bytes = bytes.saturating_add(key.len() + value.len());
                            buffered.push_back(Ok((key, value)));
                        }
                        other => {
                            if let Some(error) = other {
                                buffered.push_back(error.map_err(io::Error::other));
                            }
                            done = true;
                            break;
                        }
                    }
                }
                if let Some(Ok((key, _))) = buffered.back() {
                    if reverse {
                        high = key.to_vec();
                    } else {
                        low = key.to_vec();
                        low.push(0);
                    }
                }
            }
            buffered.pop_front()
        }))
    }
    fn table<K: Key + 'static, V: Value + 'static>(
        self,
        def: TableDefinition<K, V>,
    ) -> Result<Table<'a, K, V>> {
        self.table_with_io(def, None)
    }

    fn table_with_io<K: Key + 'static, V: Value + 'static>(
        self,
        def: TableDefinition<K, V>,
        gate: Option<&super::ScanIo<'_>>,
    ) -> Result<Table<'a, K, V>> {
        // Metadata and user keys occupy disjoint ranges. Table names are
        // internal static descriptors and cannot contain a NUL.
        let name = def.name().as_bytes();
        let marker = [b"\0".as_slice(), name].concat();
        let mut types = format!("{}:{}", K::NAME, V::NAME);
        let is_format = def.name() == super::FORMAT.name();
        if is_format {
            // ADR 0220. Readers must agree on the row layout before they
            // can see the version or any counters. Extra keys can be ignored.
            types.push_str("/MHDRMPOS");
        }
        let valid = |found: &[u8]| found == types.as_bytes();
        // The table marker is outside the data namespace. On a read
        // snapshot, validate the borrowed RocksDB value before any copying.
        // Staged overlays retain the ordinary owner path and its semantics.
        let marker_valid = match self {
            Self::Read(tx) if tx.sql_writes().is_none() => {
                tx.borrow_physical_record_with_io(&marker, gate, |value| Ok(valid(value)))?
            }
            _ => super::scan_io(gate, || self.get(&marker))?
                .as_deref()
                .map(valid),
        };
        match marker_valid {
            Some(true) => {}
            Some(false) => {
                let kind = if is_format {
                    io::ErrorKind::Unsupported
                } else {
                    io::ErrorKind::Other
                };
                return Err(io::Error::new(
                    kind,
                    format!("wrong types for {}", def.name()),
                ));
            }
            None => match self {
                Self::Read(_) => {
                    return Err(io::Error::other(format!("missing table {}", def.name())));
                }
                Self::Write(tx) => tx.physical_put(marker, types)?,
            },
        }
        Ok(Table {
            source: self,
            prefix: [b"\x01".as_slice(), name, b"\0"].concat(),
            types: PhantomData,
            overlay_write: false,
        })
    }
    fn names(self) -> Result<std::vec::IntoIter<Name>> {
        self.iter(vec![0], vec![1], IteratorMode::Start)
            .map(|item| {
                let (key, _) = item.map_err(io::Error::other)?;
                Ok(Name(
                    String::from_utf8(key[1..].to_vec()).map_err(io::Error::other)?,
                ))
            })
            .collect::<Result<Vec<_>>>()
            .map(Vec::into_iter)
    }
}
pub(crate) struct Name(String);
impl Name {
    pub(crate) fn name(&self) -> &str {
        &self.0
    }
}
impl ReadTransaction {
    pub(super) fn borrow_physical_record_with_io<T>(
        &self,
        physical: &[u8],
        gate: Option<&super::ScanIo<'_>>,
        read: impl FnOnce(&[u8]) -> Result<T>,
    ) -> Result<Option<T>> {
        let mut upper = physical.to_vec();
        upper.push(0);
        let mut options = ReadOptions::default();
        options.set_iterate_lower_bound(physical.to_vec());
        options.set_iterate_upper_bound(upper);
        let mut iter = self.snapshot.raw_iterator_opt(options);
        super::scan_io(gate, || {
            iter.seek(physical);
            iter.status().map_err(io::Error::other)
        })?;
        if iter.key() != Some(physical) {
            return Ok(None);
        }
        let value = iter
            .value()
            .ok_or_else(|| io::Error::other("iterator missing value"))?;
        read(value).map(Some)
    }

    #[cfg(test)]
    pub(super) fn scan_borrowed_record<T>(
        &self,
        physical: &[u8],
        read: impl FnOnce(&[u8]) -> crate::types::Result<T>,
    ) -> crate::types::Result<Option<T>> {
        self.scan_borrowed_record_with_io(physical, None, read)
    }

    pub(super) fn scan_borrowed_record_with_io<T>(
        &self,
        physical: &[u8],
        gate: Option<&super::ScanIo<'_>>,
        read: impl FnOnce(&[u8]) -> crate::types::Result<T>,
    ) -> crate::types::Result<Option<T>> {
        let mut result = None;
        self.borrow_physical_record_with_io(physical, gate, |value| {
            result = Some(read(value));
            Ok(())
        })
        .map_err(super::scan_read_error)?;
        result.transpose()
    }
    #[cfg(test)]
    pub(crate) fn scan_table_record<V: Value>(
        &self,
        def: TableDefinition<&'static str, V>,
        key: &str,
        read: impl FnOnce(&[u8]) -> crate::types::Result<()>,
    ) -> crate::types::Result<bool> {
        self.scan_table_record_with_io(def, key, None, read)
    }

    pub(crate) fn scan_table_record_with_io<V: Value>(
        &self,
        def: TableDefinition<&'static str, V>,
        key: &str,
        gate: Option<&super::ScanIo<'_>>,
        read: impl FnOnce(&[u8]) -> crate::types::Result<()>,
    ) -> crate::types::Result<bool> {
        let table = self
            .open_table_with_io(def, gate)
            .map_err(super::scan_read_error)?;
        let logical = key_bytes::<&str>(&table.prefix, &key);
        Ok(self
            .scan_borrowed_record_with_io(&logical, gate, |bytes| {
                if !V::valid(bytes) {
                    return Err(crate::types::storage("invalid typed table value"));
                }
                read(bytes)
            })?
            .is_some())
    }

    /// Borrow the authoritative SQL catalog value while reserving its decoded schema.
    pub(crate) fn scan_catalog_schema_with_io(
        &self,
        key: &str,
        budget: &crate::batch::lease::Budget,
        gate: Option<&super::ScanIo<'_>>,
    ) -> crate::types::Result<Option<(crate::types::Schema, crate::batch::lease::Reservation)>>
    {
        use crate::types::{Error, storage};
        let table = self
            .open_table_with_io(super::CATALOG, gate)
            .map_err(super::scan_read_error)?;
        let logical = key_bytes::<&str>(&table.prefix, &key);
        self.scan_borrowed_record_with_io(&logical, gate, |bytes| {
            let bound = bytes
                .len()
                .checked_mul(128)
                .and_then(|n| n.checked_add(4096))
                .ok_or_else(|| Error::resource("SQL schema budget overflow"))?;
            let ticket = budget.reserve(bound)?;
            let schema = serde_json::from_slice(bytes).map_err(storage)?;
            Ok((schema, ticket))
        })
    }
    pub(crate) fn open_workspace_entries(&self) -> Result<Table<'_, &'static str, u8>> {
        self.open_workspace_table(super::SECONDARY_ENTRIES)
    }
    fn open_workspace_table<K: Key + 'static, V: Value + 'static>(
        &self,
        def: TableDefinition<K, V>,
    ) -> Result<Table<'_, K, V>> {
        if def.name() != super::SECONDARY_ENTRIES.name() {
            return Err(io::Error::other("workspace table not permitted"));
        }
        if self.sql_writes().is_none() {
            return Err(io::Error::other("missing SQL workspace"));
        }
        let mut table = Source::Read(self).table(def)?;
        table.overlay_write = true;
        Ok(table)
    }
    pub(crate) fn open_table<K: Key + 'static, V: Value + 'static>(
        &self,
        def: TableDefinition<K, V>,
    ) -> Result<Table<'_, K, V>> {
        Source::Read(self).table(def)
    }

    pub(crate) fn open_table_with_io<K: Key + 'static, V: Value + 'static>(
        &self,
        def: TableDefinition<K, V>,
        gate: Option<&super::ScanIo<'_>>,
    ) -> Result<Table<'_, K, V>> {
        Source::Read(self).table_with_io(def, gate)
    }
}
impl WriteTransaction {
    pub(crate) fn open_table<K: Key + 'static, V: Value + 'static>(
        &self,
        def: TableDefinition<K, V>,
    ) -> Result<Table<'_, K, V>> {
        Source::Write(self).table(def)
    }
    pub(crate) fn list_tables(&self) -> Result<std::vec::IntoIter<Name>> {
        Source::Write(self).names()
    }
    pub(crate) fn delete_table<K: Key + 'static, V: Value + 'static>(
        &self,
        def: TableDefinition<K, V>,
    ) -> Result<bool> {
        let key = [b"\0".as_slice(), def.name().as_bytes()].concat();
        if self.tx.get(&key).map_err(io::Error::other)?.is_none() {
            return Ok(false);
        }
        let mut table = self.open_table(def)?;
        table.retain(|_, _| false)?;
        self.physical_delete(key)?;
        Ok(true)
    }
}
pub(crate) struct Table<'a, K: 'static, V: 'static> {
    source: Source<'a>,
    prefix: Vec<u8>,
    overlay_write: bool,
    types: PhantomData<(K, V)>,
}
pub(crate) struct AccessGuard<'a, V: 'static> {
    raw: Vec<u8>,
    kind: PhantomData<&'a V>,
}
impl<V: Value + 'static> AccessGuard<'_, V> {
    fn new(raw: Vec<u8>) -> Result<Self> {
        if !V::valid(&raw) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "invalid typed table value",
            ));
        }
        Ok(Self {
            raw,
            kind: PhantomData,
        })
    }
    pub(crate) fn value(&self) -> V::SelfType<'_> {
        V::from_bytes(&self.raw)
    }
}
fn key_bytes<K: Key + 'static>(prefix: &[u8], key: &K::SelfType<'_>) -> Vec<u8> {
    let raw = K::as_bytes(key);
    let mut out = Vec::with_capacity(prefix.len() + raw.as_ref().len());
    out.extend_from_slice(prefix);
    if K::REVERSE_BYTES {
        out.extend(raw.as_ref().iter().rev());
    } else {
        out.extend_from_slice(raw.as_ref());
    }
    out
}
type Item<K, V> = Result<(AccessGuard<'static, K>, AccessGuard<'static, V>)>;
pub(crate) struct Range<'a, K, V> {
    front: RawIter<'a>,
    back: RawIter<'a>,
    front_key: Option<Box<[u8]>>,
    back_key: Option<Box<[u8]>>,
    prefix_len: usize,
    finished: bool,
    types: PhantomData<(K, V)>,
}
impl<K: Key + 'static, V: Value + 'static> Range<'_, K, V> {
    fn take_edge(&mut self, reverse: bool) -> Option<Item<K, V>> {
        if self.finished {
            return None;
        }
        let item = if reverse {
            self.back.next()
        } else {
            self.front.next()
        };
        let (key, value) = match item {
            Some(Ok(pair)) => pair,
            Some(Err(err)) => {
                self.finished = true;
                return Some(Err(io::Error::other(err)));
            }
            None => {
                self.finished = true;
                return None;
            }
        };
        if self.back_key.as_ref().is_some_and(|edge| &key >= edge)
            || self.front_key.as_ref().is_some_and(|edge| &key <= edge)
        {
            self.finished = true;
            return None;
        }
        let mut decoded = key[self.prefix_len..].to_vec();
        if K::REVERSE_BYTES {
            decoded.reverse();
        }
        if reverse {
            self.back_key = Some(key);
        } else {
            self.front_key = Some(key);
        }
        Some(AccessGuard::new(decoded).and_then(|k| Ok((k, AccessGuard::new(value.into_vec())?))))
    }
}
impl<K: Key + 'static, V: Value + 'static> Iterator for Range<'_, K, V> {
    type Item = Item<K, V>;
    fn next(&mut self) -> Option<Self::Item> {
        self.take_edge(false)
    }
}
impl<K: Key + 'static, V: Value + 'static> DoubleEndedIterator for Range<'_, K, V> {
    fn next_back(&mut self) -> Option<Self::Item> {
        self.take_edge(true)
    }
}
pub(crate) trait ReadableTable<K: Key + 'static, V: Value + 'static> {
    fn inner(&self) -> &Table<'_, K, V>;
    fn get<'a>(
        &self,
        key: impl Borrow<K::SelfType<'a>>,
    ) -> Result<Option<AccessGuard<'static, V>>> {
        let t = self.inner();
        t.source
            .get(&key_bytes::<K>(&t.prefix, key.borrow()))?
            .map(AccessGuard::new)
            .transpose()
    }
    /// Last key between the inclusive bounds, including the write overlay.
    /// A single-item page avoids copying a full write-iterator page for a point lookup.
    #[cfg(test)]
    fn predecessor<'a>(
        &self,
        low: impl Borrow<K::SelfType<'a>>,
        high: impl Borrow<K::SelfType<'a>>,
    ) -> Result<Option<(AccessGuard<'static, K>, AccessGuard<'static, V>)>> {
        let t = self.inner();
        let lo = key_bytes::<K>(&t.prefix, low.borrow());
        let mut hi = key_bytes::<K>(&t.prefix, high.borrow());
        hi.push(0);
        if lo >= hi {
            return Ok(None);
        }
        t.source
            .iter_page(lo, hi, IteratorMode::End, 1)
            .next()
            .map(|item| {
                let (key, value) = item.map_err(io::Error::other)?;
                let mut decoded = key[t.prefix.len()..].to_vec();
                if K::REVERSE_BYTES {
                    decoded.reverse();
                }
                Ok((
                    AccessGuard::new(decoded)?,
                    AccessGuard::new(value.into_vec())?,
                ))
            })
            .transpose()
    }
    fn range<'a, KR: Borrow<K::SelfType<'a>> + 'a>(
        &self,
        range: impl RangeBounds<KR>,
    ) -> Result<Range<'_, K, V>> {
        let t = self.inner();
        let bound = |key: &KR, after: bool| {
            let mut k = key_bytes::<K>(&t.prefix, key.borrow());
            if after {
                k.push(0)
            }
            k
        };
        let low = match range.start_bound() {
            Bound::Included(k) => bound(k, false),
            Bound::Excluded(k) => bound(k, true),
            Bound::Unbounded => t.prefix.clone(),
        };
        let high = match range.end_bound() {
            Bound::Included(k) => bound(k, true),
            Bound::Excluded(k) => bound(k, false),
            Bound::Unbounded => {
                let mut end = t.prefix.clone();
                *end.last_mut().unwrap() = 1;
                end
            }
        };
        let finished = low >= high;
        Ok(Range {
            front: t
                .source
                .iter(low.clone(), high.clone(), IteratorMode::Start),
            back: t.source.iter(low, high, IteratorMode::End),
            prefix_len: t.prefix.len(),
            front_key: None,
            back_key: None,
            finished,
            types: PhantomData,
        })
    }
    fn iter(&self) -> Result<Range<'_, K, V>> {
        self.range::<K::SelfType<'_>>(..)
    }
    fn first(&self) -> Result<Option<(AccessGuard<'static, K>, AccessGuard<'static, V>)>> {
        self.iter()?.next().transpose()
    }
}
impl<K: Key + 'static, V: Value + 'static> ReadableTable<K, V> for Table<'_, K, V> {
    fn inner(&self) -> &Table<'_, K, V> {
        self
    }
}
pub(crate) trait ReadableTableMetadata {
    fn len(&self) -> Result<u64>;
}
impl<K: Key + 'static, V: Value + 'static> ReadableTableMetadata for Table<'_, K, V> {
    fn len(&self) -> Result<u64> {
        self.iter()?.try_fold(0, |n, i| i.map(|_| n + 1))
    }
}
impl<K: Key + 'static, V: Value + 'static> Table<'_, K, V> {
    fn writer(&self) -> Result<&WriteTransaction> {
        match self.source {
            Source::Write(w) => Ok(w),
            Source::Read(_) => Err(io::Error::other("read-only table")),
        }
    }
    pub(crate) fn insert<'a, 'b>(
        &mut self,
        key: impl Borrow<K::SelfType<'a>>,
        val: impl Borrow<V::SelfType<'b>>,
    ) -> Result<Option<AccessGuard<'static, V>>> {
        if self.overlay_write {
            let old = self.get(key.borrow())?;
            let Source::Read(tx) = self.source else {
                unreachable!()
            };
            let writes = tx.sql_writes().unwrap();
            let value = writes.payload(V::as_bytes(val.borrow()).as_ref())?;
            writes.put_kv(
                key_bytes::<K>(&self.prefix, key.borrow()).into(),
                Some(value),
            )?;
            return Ok(old);
        }
        let old = self.get(key.borrow())?;
        if let Source::Write(tx) = self.source {
            tx.history_write(
                &self.prefix,
                K::as_bytes(key.borrow()).as_ref(),
                old.as_ref().map(|v| v.raw.as_slice()),
                Some(V::as_bytes(val.borrow()).as_ref()),
            )?;
        }
        self.writer()?.put(
            key_bytes::<K>(&self.prefix, key.borrow()),
            V::as_bytes(val.borrow()),
        )?;
        if old.is_none() && self.prefix == b"\x01catalog_v1\0" {
            let tx = self.writer()?;
            if tx.is_history_hierarchy_enabled()? {
                let name = K::as_bytes(key.borrow());
                let name = std::str::from_utf8(name.as_ref()).map_err(io::Error::other)?;
                let bytes = V::as_bytes(val.borrow());
                let schema = serde_json::from_slice(bytes.as_ref()).map_err(io::Error::other)?;
                tx.history_new_table(name, &schema)?;
            }
        }
        Ok(old)
    }
    pub(crate) fn remove<'a>(
        &mut self,
        key: impl Borrow<K::SelfType<'a>>,
    ) -> Result<Option<AccessGuard<'static, V>>> {
        if self.overlay_write {
            let old = self.get(key.borrow())?;
            if old.is_some() {
                let Source::Read(tx) = self.source else {
                    unreachable!()
                };
                tx.sql_writes()
                    .unwrap()
                    .put_kv(key_bytes::<K>(&self.prefix, key.borrow()).into(), None)?;
            }
            return Ok(old);
        }
        let old = self.get(key.borrow())?;
        if old.is_some() {
            if let Source::Write(tx) = self.source {
                tx.history_write(
                    &self.prefix,
                    K::as_bytes(key.borrow()).as_ref(),
                    old.as_ref().map(|v| v.raw.as_slice()),
                    None,
                )?;
            }
            self.writer()?
                .delete(key_bytes::<K>(&self.prefix, key.borrow()))?;
        }
        Ok(old)
    }
    pub(crate) fn retain_in<'a, KR: Borrow<K::SelfType<'a>> + 'a>(
        &mut self,
        bounds: impl RangeBounds<KR>,
        mut keep: impl FnMut(K::SelfType<'_>, V::SelfType<'_>) -> bool,
    ) -> Result<()> {
        let writer = self.writer()?;
        for row in self.range(bounds)? {
            let (k, v) = row?;
            if !keep(k.value(), v.value()) {
                if let Source::Write(tx) = self.source {
                    tx.history_write(
                        &self.prefix,
                        K::as_bytes(&k.value()).as_ref(),
                        Some(&v.raw),
                        None,
                    )?;
                }
                writer.delete(key_bytes::<K>(&self.prefix, &k.value()))?;
            }
        }
        Ok(())
    }
    pub(crate) fn retain(
        &mut self,
        keep: impl FnMut(K::SelfType<'_>, V::SelfType<'_>) -> bool,
    ) -> Result<()> {
        self.retain_in::<K::SelfType<'_>>(.., keep)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_or_wrong_row_layout_refuses_open_and_verification_before_writes() -> Result<()> {
        use crate::engine::{Engine, TransactionIsolation};
        let path = std::env::temp_dir().join(format!("mors-row-layout-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&path);
        let engine = Engine::open(&path).unwrap();
        let mut session = engine.session();
        session
            .execute("CREATE TABLE t(id INT PRIMARY KEY)", &[], false)
            .unwrap();
        session
            .execute("INSERT INTO t VALUES(1)", &[], false)
            .unwrap();
        drop(session);
        let tx = engine.test_db().begin_write()?;
        tx.open_table(FORMAT)?.insert("probe", 42)?;
        tx.commit()?;
        drop(engine);

        let store = path.join(crate::storage::DATABASE_FILE);
        let marker = b"\0format";
        let db = Database::builder().open(&store)?;
        let valid = db.0.db.get(marker).map_err(io::Error::other)?.unwrap();
        assert_eq!(valid, b"&str:u64/MHDRMPOS");
        drop(db);
        for broken in [b"&str:u64".as_slice(), b"&str:u64/MHDR????", b""] {
            let db = Database::builder().open(&store)?;
            db.0.db.put(marker, broken).map_err(io::Error::other)?;
            drop(db);
            for error in [
                Engine::open(&path).err().unwrap(),
                Engine::open_service(&path, TransactionIsolation::Snapshot, false)
                    .err()
                    .unwrap(),
                Engine::verify_storage(&path).unwrap_err(),
            ] {
                assert_eq!(error.code, 1235);
                assert_eq!(
                    error.message,
                    "unsupported storage format; rebuild the development database for the current format"
                );
            }
            let db = Database::builder().open(&store)?;
            assert_eq!(
                db.0.db.get(marker).map_err(io::Error::other)?.unwrap(),
                broken
            );
            let tx = db.begin_write()?;
            assert!(tx.open_table(FORMAT).is_err());
            drop(tx);
            db.0.db.put(marker, &valid).map_err(io::Error::other)?;
            let read = db.begin_read()?;
            let format = read.open_table(FORMAT)?;
            assert_eq!(
                format.get("version")?.unwrap().value(),
                crate::storage::STORAGE_FORMAT_VERSION
            );
            assert_eq!(format.get("probe")?.unwrap().value(), 42);
        }
        let engine = Engine::open(&path).unwrap();
        assert_eq!(
            engine
                .session()
                .execute("SELECT id FROM t", &[], false)
                .unwrap()
                .rows,
            vec![vec![crate::types::Cell::Int(1)]]
        );
        drop(engine);
        std::fs::remove_dir_all(path)?;
        Ok(())
    }

    #[test]
    fn w4_r5_marker_open_uses_borrowed_snapshot() -> Result<()> {
        use crate::{
            batch::lease::Budget,
            engine::Engine,
            storage::{View, column_engine_read::ScanSpec},
        };
        use std::sync::atomic::AtomicBool;
        let path = std::env::temp_dir().join(format!("mors-r5-marker-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&path);
        let engine = Engine::open(&path).unwrap();
        let mut session = engine.session();
        session
            .execute("CREATE TABLE items(id INT PRIMARY KEY)", &[], false)
            .unwrap();
        let db = engine.test_db();
        let before = db.begin_read()?;
        let marker = b"\0databases_v1";
        db.0.db
            .put(marker, vec![b'x'; 32 * 1024 * 1024])
            .map_err(io::Error::other)?;
        let corrupted = db.begin_read()?;
        for snapshot in [&before, &corrupted] {
            TEST_READ_MARKER_GETS.with(|count| count.set(0));
            let view = View::Read(snapshot, 0, None);
            let result = view.with_scan(
                "default.items",
                &ScanSpec::default(),
                &Budget::new(1),
                &AtomicBool::new(false),
                |_| Ok(()),
            );
            let error = result.unwrap_err();
            if std::ptr::eq(snapshot, &before) {
                assert_eq!(error.code, 1037);
            } else {
                assert_eq!(error.code, 1105);
                assert!(error.message.contains("wrong types"));
            }
            assert_eq!(
                TEST_READ_MARKER_GETS.with(|count| count.get()),
                0,
                "table marker must be borrowed, never copied by get"
            );
        }
        drop((before, corrupted, session, engine));
        let _ = std::fs::remove_dir_all(path);
        Ok(())
    }

    #[test]
    fn w4_r5_table_markers_are_borrowed_for_each_catalog_and_sst() -> Result<()> {
        use crate::{
            engine::Engine,
            storage::{CATALOG, DATABASES, FORMAT},
        };
        let path = std::env::temp_dir().join(format!("mors-r5-tables-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&path);
        let engine = Engine::open(&path).unwrap();
        let db = engine.test_db();
        fn exercise<V: Value>(
            db: &Database,
            def: TableDefinition<&'static str, V>,
            flush: bool,
        ) -> Result<()> {
            let marker = [b"\0".as_slice(), def.name().as_bytes()].concat();
            let original = db.0.db.get(&marker).map_err(io::Error::other)?.unwrap();
            let before = db.begin_read()?;
            db.0.db
                .put(&marker, vec![b'x'; 32 * 1024])
                .map_err(io::Error::other)?;
            if flush {
                db.0.db.flush().map_err(io::Error::other)?;
            }
            let corrupt = db.begin_read()?;
            TEST_READ_MARKER_GETS.with(|count| count.set(0));
            assert!(
                !before
                    .scan_table_record(def, "synthetic-missing", |_| Ok(()))
                    .unwrap()
            );
            let error = corrupt
                .scan_table_record(def, "synthetic-missing", |_| Ok(()))
                .unwrap_err();
            assert_eq!(error.code, 1105);
            assert!(error.message.contains("wrong types"));
            db.0.db.delete(&marker).map_err(io::Error::other)?;
            if flush {
                db.0.db.flush().map_err(io::Error::other)?;
            }
            let missing = db.begin_read()?;
            let error = missing
                .scan_table_record(def, "synthetic-missing", |_| Ok(()))
                .unwrap_err();
            assert_eq!(error.code, 1105);
            assert!(error.message.contains("missing table"));
            assert_eq!(TEST_READ_MARKER_GETS.with(|count| count.get()), 0);
            db.0.db.put(&marker, original).map_err(io::Error::other)?;
            Ok(())
        }
        for flush in [false, true] {
            exercise(db, DATABASES, flush)?;
            exercise(db, FORMAT, flush)?;
            exercise(db, CATALOG, flush)?;
            exercise(db, crate::publication_storage::SUBSCRIPTIONS, flush)?;
            exercise(db, crate::publication_storage::PUBLICATIONS, flush)?;
        }
        drop(engine);
        let _ = std::fs::remove_dir_all(path);
        Ok(())
    }

    #[test]
    fn w4_r5_sql_propagates_unrelated_bad_database_value() -> Result<()> {
        use crate::engine::Engine;
        let path = std::env::temp_dir().join(format!("mors-r5-databases-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&path);
        let engine = Engine::open(&path).unwrap();
        let mut session = engine.session();
        session.execute("USE default", &[], false).unwrap();
        session
            .execute("CREATE TABLE items(id INT PRIMARY KEY)", &[], false)
            .unwrap();
        engine
            .test_db()
            .0
            .db
            .put(b"\x01databases_v1\0unrelated", [1u8, 2])
            .map_err(io::Error::other)?;
        assert_eq!(
            session.execute("USE default", &[], false).unwrap_err().code,
            1105
        );
        let snapshot = engine.test_db().begin_read()?;
        let budget = crate::batch::lease::Budget::new(8 * 1024 * 1024);
        crate::storage::View::Read(&snapshot, 0, None)
            .with_scan(
                "default.items",
                &crate::storage::column_engine_read::ScanSpec::default(),
                &budget,
                &std::sync::atomic::AtomicBool::new(false),
                |_| Ok(()),
            )
            .unwrap();
        assert_eq!(budget.used(), 0);
        drop(snapshot);
        drop((session, engine));
        let _ = std::fs::remove_dir_all(path);
        Ok(())
    }

    #[test]
    fn w4_r5_publication_max_record_precedes_budget() -> Result<()> {
        use crate::{
            batch::lease::Budget,
            engine::Engine,
            storage::{View, column_engine_read::ScanSpec},
        };
        use std::sync::atomic::AtomicBool;
        let path = std::env::temp_dir().join(format!("mors-r5-max-record-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&path);
        let engine = Engine::open(&path).unwrap();
        let mut system = engine.session();
        for sql in [
            "CREATE ACCOUNT publisher ADMIN_NAME admin IDENTIFIED BY 'synthetic'",
            "CREATE ACCOUNT subscriber ADMIN_NAME admin IDENTIFIED BY 'synthetic'",
        ] {
            system.execute(sql, &[], false).unwrap();
        }
        let publisher = engine
            .internal_account_admin("publisher", "admin")
            .unwrap()
            .unwrap()
            .tenant;
        let subscriber = engine
            .internal_account_admin("subscriber", "admin")
            .unwrap()
            .unwrap()
            .tenant;
        let mut pub_session = engine.session_for_tenant(publisher).unwrap();
        for sql in [
            "CREATE DATABASE source",
            "CREATE TABLE source.items(id INT PRIMARY KEY)",
            "CREATE PUBLICATION shared_items DATABASE source ACCOUNT subscriber",
        ] {
            pub_session.execute(sql, &[], false).unwrap();
        }
        let mut sub_session = engine.session_for_tenant(subscriber).unwrap();
        sub_session
            .execute(
                "CREATE DATABASE shared FROM publisher PUBLICATION shared_items",
                &[],
                false,
            )
            .unwrap();
        let db = engine.test_db();
        let pub_key = crate::publication_storage::publication_key(publisher, "shared_items");
        let sub_key = crate::publication_storage::subscription_key(subscriber, "shared");
        let marker = b"\0publications_v1";
        let original_marker = db.0.db.get(marker).map_err(io::Error::other)?.unwrap();
        db.0.db
            .put(marker, b"wrong types")
            .map_err(io::Error::other)?;
        let sql_error = pub_session
            .execute("SELECT id FROM source.items", &[], false)
            .unwrap_err();
        let snapshot = db.begin_read()?;
        let typed_error = |tenant, relation, bytes| {
            let budget = Budget::new(bytes);
            let result = View::Read(&snapshot, tenant, None).with_scan(
                relation,
                &ScanSpec::default(),
                &budget,
                &AtomicBool::new(false),
                |_| Ok(()),
            );
            assert_eq!(budget.used(), 0);
            result.err().map(|error| error.code)
        };
        assert_eq!(
            [
                Some(sql_error.code),
                typed_error(publisher, "source.items", 8 * 1024 * 1024),
                typed_error(subscriber, "shared.items", 1),
            ],
            [Some(1105); 3]
        );
        drop(snapshot);
        db.0.db
            .put(marker, original_marker)
            .map_err(io::Error::other)?;
        let original = {
            let snap = db.begin_read()?;
            snap.open_table(crate::publication_storage::PUBLICATIONS)?
                .get(pub_key.as_str())?
                .unwrap()
                .value()
                .to_vec()
        };
        for (len, expected) in [
            (crate::publication_storage::MAX_RECORD, 1037),
            (crate::publication_storage::MAX_RECORD + 1, 1105),
        ] {
            let tx = db.begin_write()?;
            tx.open_table(crate::publication_storage::PUBLICATIONS)?
                .insert(pub_key.as_str(), vec![b'!'; len].as_slice())?;
            tx.commit()?;
            let snapshot = db.begin_read()?;
            let budget = Budget::new(128 * 1024);
            let error = View::Read(&snapshot, subscriber, None)
                .with_scan(
                    "shared.items",
                    &ScanSpec::default(),
                    &budget,
                    &AtomicBool::new(false),
                    |_| Ok(()),
                )
                .unwrap_err();
            assert_eq!(error.code, expected);
            if expected == 1105 {
                assert!(error.message.contains("exceeds size limit"));
            }
            assert_eq!(budget.used(), 0);
        }
        let tx = db.begin_write()?;
        tx.open_table(crate::publication_storage::PUBLICATIONS)?
            .insert(pub_key.as_str(), original.as_slice())?;
        tx.open_table(crate::publication_storage::SUBSCRIPTIONS)?
            .insert(
                sub_key.as_str(),
                vec![b'!'; crate::publication_storage::MAX_RECORD + 1].as_slice(),
            )?;
        tx.commit()?;
        let snapshot = db.begin_read()?;
        let budget = Budget::new(1);
        let error = View::Read(&snapshot, subscriber, None)
            .with_scan(
                "shared.items",
                &ScanSpec::default(),
                &budget,
                &AtomicBool::new(false),
                |_| Ok(()),
            )
            .unwrap_err();
        assert_eq!(error.code, 1105);
        assert!(error.message.contains("exceeds size limit"));
        assert_eq!(budget.used(), 0);
        drop((snapshot, sub_session, pub_session, system, engine));
        let _ = std::fs::remove_dir_all(path);
        Ok(())
    }

    #[test]
    fn w4_p1b1_borrowed_record_snapshot_memtable_and_sst() -> Result<()> {
        use crate::batch::lease::Budget;
        let db = Database::builder().create_with_backend(backends::InMemoryBackend::new())?;
        db.0.db.put(b"test-a", b"old").map_err(io::Error::other)?;
        db.0.db
            .put(b"test-a\0", b"neighbor")
            .map_err(io::Error::other)?;
        db.0.db.put(b"test-empty", b"").map_err(io::Error::other)?;
        let old = db.begin_read()?;
        db.0.db.put(b"test-a", b"new").map_err(io::Error::other)?;
        for flush in [false, true] {
            if flush {
                db.0.db.flush().map_err(io::Error::other)?;
            }
            let budget = Budget::new(2);
            let error = old
                .scan_borrowed_record(b"test-a", |value| {
                    let _ticket = budget.reserve(value.len())?;
                    Ok(())
                })
                .unwrap_err();
            assert_eq!(error.code, 1037);
            assert_eq!(budget.used(), 0);
            assert_eq!(
                old.scan_borrowed_record(b"test-a", |v| Ok(v.to_vec()))
                    .unwrap(),
                Some(b"old".to_vec())
            );
            assert_eq!(
                old.scan_borrowed_record(b"test-empty", |v| Ok(v.len()))
                    .unwrap(),
                Some(0)
            );
            assert_eq!(
                old.scan_borrowed_record(b"test", |v| Ok(v.len())).unwrap(),
                None
            );
            let error = old
                .scan_borrowed_record::<()>(b"test-a", |_| {
                    Err(crate::types::storage("synthetic failure"))
                })
                .unwrap_err();
            assert!(error.message.contains("synthetic failure"));
            let current = db.begin_read()?;
            assert_eq!(
                current
                    .scan_borrowed_record(b"test-a", |v| Ok(v.to_vec()))
                    .unwrap(),
                Some(b"new".to_vec())
            );
        }
        Ok(())
    }

    #[test]
    fn workspace_overlay_merges_typed_reads() -> Result<()> {
        use crate::storage::{CATALOG, SECONDARY_ENTRIES};
        let db = Database::builder().create_with_backend(backends::InMemoryBackend::new())?;
        let setup = db.begin_write()?;
        for k in ["a", "b", "c", "e"] {
            setup.open_table(SECONDARY_ENTRIES)?.insert(k, 1)?;
        }
        setup.open_table(CATALOG)?;
        setup.commit()?;
        let writes = Arc::new(super::super::sql_writes::SqlWrites::default());
        let read = db.begin_read()?.with_sql_writes(writes);
        assert!(read.open_workspace_table(CATALOG).is_err());
        assert!(read.open_table(SECONDARY_ENTRIES)?.insert("z", 0).is_err());
        let mut table = read.open_workspace_entries()?;
        table.insert("b", 2)?;
        table.remove("c")?;
        table.insert("d", 3)?;
        assert_eq!(
            read.open_table(SECONDARY_ENTRIES)?
                .get("b")?
                .unwrap()
                .value(),
            2
        );
        assert_eq!(table.get("b")?.unwrap().value(), 2);
        assert!(table.get("c")?.is_none());
        let collect = |range: Range<'_, &'static str, u8>| -> Result<Vec<String>> {
            range
                .map(|v| v.map(|(k, _)| k.value().to_owned()))
                .collect()
        };
        assert_eq!(collect(table.iter()?)?, ["a", "b", "d", "e"]);
        assert_eq!(
            table
                .iter()?
                .rev()
                .map(|v| v.unwrap().0.value().to_owned())
                .collect::<Vec<_>>(),
            ["e", "d", "b", "a"]
        );
        let mut range = table.range("b"..="e")?;
        assert_eq!(range.next().unwrap()?.0.value(), "b");
        assert_eq!(range.next_back().unwrap()?.0.value(), "e");
        assert_eq!(range.next_back().unwrap()?.0.value(), "d");
        assert!(range.next().is_none());
        assert_eq!(table.predecessor("a", "c")?.unwrap().0.value(), "b");
        Ok(())
    }

    #[test]
    fn latest_page_recreation_rejects_without_waiting_for_visibility_barrier() -> Result<()> {
        use std::sync::mpsc;
        use std::time::Duration;

        let path = std::env::temp_dir().join(format!(
            "mors-page-visibility-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let db = Database::builder().create(&path)?;
        db.0.db
            .put(b"audit/a", b"old-a")
            .map_err(io::Error::other)?;
        db.0.db
            .put(b"audit/b", b"old-b")
            .map_err(io::Error::other)?;
        let writer = db.begin_write()?;
        // Reproduce the lock-order concern: the writer owns a native key
        // before it tries to recreate the next latest-read page.
        writer
            .tx
            .put(b"held/native-key", b"private")
            .map_err(io::Error::other)?;
        let (ready_tx, ready_rx) = mpsc::channel();
        let (continue_tx, continue_rx) = mpsc::channel();
        let (result_tx, result_rx) = mpsc::channel();
        let reader = std::thread::spawn(move || {
            let mut page = Source::Write(&writer).raw_iter_page(
                b"audit/".to_vec(),
                b"audit0".to_vec(),
                IteratorMode::Start,
                1,
            );
            let first = page.next().unwrap().unwrap();
            ready_tx.send(first.1.to_vec()).unwrap();
            continue_rx.recv_timeout(Duration::from_secs(2)).unwrap();
            let direct = writer.column_get([1, 2, 42]).unwrap_err();
            let raw = Source::Write(&writer).raw_get(b"audit/b").unwrap_err();
            let second = page.next().unwrap().unwrap_err();
            drop(page);
            result_tx.send([direct, raw, second]).unwrap();
            writer.commit().is_err()
        });
        assert_eq!(
            ready_rx.recv_timeout(Duration::from_secs(2)).unwrap(),
            b"old-a"
        );
        let owner = db.0.clone();
        let _commit = owner.commit.lock().unwrap();
        let mut closed = owner.visibility.close()?;
        closed.before_native_commit();
        let mut options = WriteOptions::default();
        options.set_sync(false);
        let tx =
            db.0.db
                .transaction_opt(&options, &TransactionOptions::default());
        tx.put(b"audit/b", b"new-b").map_err(io::Error::other)?;
        tx.commit().map_err(io::Error::other)?;
        continue_tx.send(()).unwrap();
        let errors = result_rx.recv_timeout(Duration::from_secs(2)).unwrap();
        for error in errors {
            assert!(error.to_string().contains("visibility gate unavailable"));
        }
        db.0.db.flush_wal(true).map_err(io::Error::other)?;
        closed.durable();
        drop(_commit);
        assert!(reader.join().unwrap());
        let fresh = db.begin_write()?;
        assert_eq!(
            Source::Write(&fresh).raw_get(b"audit/b")?.as_deref(),
            Some(b"new-b".as_slice())
        );
        fresh.abort()?;
        drop(owner);
        drop(db);
        std::fs::remove_dir_all(path)?;
        Ok(())
    }

    // Models the physical gap introduced by a prospective sync=false commit.
    // This deliberately bypasses SQL admission; production writes remain sync=true.
    #[test]
    fn unsynced_native_commit_is_visible_to_latest_reads_and_recreated_pages() -> Result<()> {
        let path = std::env::temp_dir().join(format!(
            "mors-unsynced-read-audit-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let db = Database::builder().create(&path)?;
        let column_key = [1, 2, 42];
        let physical_column_key = [b"\x05column/".as_slice(), &column_key].concat();
        db.0.db
            .put(b"audit/a", b"old-a")
            .map_err(io::Error::other)?;
        db.0.db
            .put(b"audit/b", b"old-b")
            .map_err(io::Error::other)?;
        db.0.db
            .put(&physical_column_key, b"old-column")
            .map_err(io::Error::other)?;
        db.0.db.flush_wal(true).map_err(io::Error::other)?;

        let old = db.begin_read()?;
        let writer = db.begin_write()?;
        assert!(writer.statement_snapshot.is_none());
        let mut pages = Source::Write(&writer).raw_iter_page(
            b"audit/".to_vec(),
            b"audit0".to_vec(),
            IteratorMode::Start,
            1,
        );
        assert_eq!(&*pages.next().transpose()?.unwrap().1, b"old-a");

        let mut options = WriteOptions::default();
        options.set_sync(false);
        let native =
            db.0.db
                .transaction_opt(&options, &TransactionOptions::default());
        native.put(b"audit/b", b"new-b").map_err(io::Error::other)?;
        native
            .put(&physical_column_key, b"new-column")
            .map_err(io::Error::other)?;
        native.commit().map_err(io::Error::other)?;
        // Deterministic pause: no WAL barrier has run since native commit.
        assert_eq!(&*pages.next().transpose()?.unwrap().1, b"new-b");
        assert_eq!(
            writer.column_get(column_key)?.as_deref(),
            Some(b"new-column".as_slice())
        );
        assert_eq!(
            writer.column_lock(column_key)?.as_deref(),
            Some(b"new-column".as_slice())
        );
        assert_eq!(
            old.column_get(column_key)?.as_deref(),
            Some(b"old-column".as_slice())
        );
        assert_eq!(
            db.begin_read()?.column_get(column_key)?.as_deref(),
            Some(b"new-column".as_slice())
        );
        db.0.db.flush_wal(true).map_err(io::Error::other)?;
        drop(pages);
        writer.abort()?;
        drop(old);
        drop(db);
        std::fs::remove_dir_all(path)?;
        Ok(())
    }

    #[test]
    fn shared_writers_keep_statement_snapshot_and_own_overlay() -> Result<()> {
        const T: TableDefinition<&str, &[u8]> = TableDefinition::new("shared_writer_test");
        let db = Database::builder().create_with_backend(backends::InMemoryBackend::new())?;
        let setup = db.begin_write()?;
        setup.open_table(T)?.insert("a", b"a0".as_slice())?;
        setup.open_table(T)?.insert("b", b"b0".as_slice())?;
        setup.commit()?;

        let mut first = db.begin_shared_write()?;
        let second = db.begin_shared_write()?;
        first.open_table(T)?.insert("a", b"a1".as_slice())?;
        second.open_table(T)?.insert("b", b"b1".as_slice())?;
        let external = db.begin_read()?;
        assert_eq!(external.open_table(T)?.get("a")?.unwrap().value(), b"a0");
        assert_eq!(external.open_table(T)?.get("b")?.unwrap().value(), b"b0");
        assert_eq!(first.open_table(T)?.get("a")?.unwrap().value(), b"a1");
        second.commit()?;
        assert_eq!(first.open_table(T)?.get("b")?.unwrap().value(), b"b0");
        first.refresh_statement_snapshot()?;
        assert_eq!(first.open_table(T)?.get("a")?.unwrap().value(), b"a1");
        assert_eq!(first.open_table(T)?.get("b")?.unwrap().value(), b"b1");
        first.abort()?;
        let latest = db.begin_read()?;
        assert_eq!(latest.open_table(T)?.get("a")?.unwrap().value(), b"a0");
        assert_eq!(latest.open_table(T)?.get("b")?.unwrap().value(), b"b1");
        Ok(())
    }

    #[test]
    fn shared_writer_history_follows_commit_order_after_reopen() -> Result<()> {
        use crate::{
            engine::Engine,
            storage::{CATALOG, row_key},
            types::{Cell, Schema},
        };
        let now_ignored = &();
        let _ = now_ignored;
        let now = || -> u64 {
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
                .try_into()
                .unwrap()
        };
        let root = std::env::temp_dir().join(format!(
            "mors-shared-history-{}-{}",
            std::process::id(),
            now()
        ));
        {
            let engine = Engine::open(&root).unwrap();
            let mut session = engine.session();
            session
                .execute("CREATE TABLE t(id INT PRIMARY KEY,v INT)", &[], false)
                .unwrap();
            session
                .execute("INSERT INTO t VALUES(1,10),(2,20)", &[], false)
                .unwrap();
        }
        let path = root.join("mors.rocks");
        let id;
        // Wall-clock readings may equal a commit stamp. Fix both commit stamps
        // and cuts so each cut has an unambiguous position in this test.
        let baseline = 2_000_000_000u64;
        let (before, between, after) = (baseline + 10, baseline + 30, baseline + 50);
        {
            let db = Database::builder().open(&path)?;
            let mut setup = db.begin_write()?;
            let schema: Schema = serde_json::from_slice(
                setup
                    .open_table(CATALOG)?
                    .get("default.t")?
                    .unwrap()
                    .value(),
            )
            .unwrap();
            id = schema.id.unwrap();
            let primary_index = schema.primary_id.unwrap();
            setup.history_test_clock = Some(baseline);
            setup.register_history("default.t", id)?;
            setup.commit()?;
            let stage_update = |tx: &mut WriteTransaction, key: i64, v: i64| -> Result<()> {
                let logical = row_key("default.t", key);
                let sort_key = crate::storage::column_format::sort_key_field(
                    &schema.fields[0].kind,
                    &Cell::Int(key),
                )
                .map_err(|e| io::Error::other(e.message))?;
                let (row_id, expected) = {
                    let view = crate::storage::View::Write(tx, 0, None);
                    let _access = view.column_access();
                    let read = crate::storage::column_mvcc::ReadView::borrow_snapshot(
                        tx.column_read_snapshot(),
                    )?;
                    crate::storage::column_layout::lookup(
                        &read,
                        0,
                        id,
                        primary_index,
                        &sort_key,
                        100,
                        65536,
                    )?
                    .unwrap()
                };
                let new_row = vec![Cell::Int(key), Cell::Int(v)];
                let bytes = serde_json::to_vec(&new_row).unwrap();
                tx.history_write(
                    history::ROW_PREFIX,
                    logical.as_bytes(),
                    None,
                    Some(bytes.as_slice()),
                )?;
                tx.stage_column_row(
                    0,
                    id,
                    primary_index,
                    crate::rocks::ColumnRowMutation {
                        row_id,
                        expected: Some(expected),
                        sort_key,
                        row: Some(new_row),
                    },
                )
                .map_err(io::Error::other)
            };
            let publish = |tx: WriteTransaction| -> Result<()> {
                let tx_id = *crate::object_ids::reserve_column_ids_in(
                    &tx,
                    crate::object_ids::ColumnIdKind::Transaction,
                    1,
                )
                .map_err(|e| io::Error::other(e.message))?
                .start();
                match crate::storage::column_mvcc::Publisher::publish_in(
                    tx,
                    tx_id,
                    None,
                    None,
                    |tx, seq| {
                        tx.for_each_column_row(|tenant, table, index, row| {
                            crate::storage::column_layout::commit_row(
                                tx,
                                tenant,
                                table,
                                Some(index),
                                seq,
                                row,
                            )
                        })
                    },
                ) {
                    crate::storage::column_mvcc::CommitOutcome::Committed(_) => Ok(()),
                    crate::storage::column_mvcc::CommitOutcome::Rejected(e)
                    | crate::storage::column_mvcc::CommitOutcome::Unknown(e) => Err(e),
                }
            };
            let mut first = db.begin_shared_write()?;
            let mut second = db.begin_shared_write()?;
            first.history_test_clock = Some(baseline + 40);
            second.history_test_clock = Some(baseline + 20);
            stage_update(&mut first, 1, 11)?;
            stage_update(&mut second, 2, 21)?;
            publish(second)?;
            publish(first)?;
        }
        let db = Database::builder().open(&path)?;
        let read = db.begin_read()?;
        let read_view = crate::storage::View::Read(&read, 0, None);
        let _read_access = read_view.column_access();
        let versions: Vec<_> = read
            .snapshot
            .iterator(IteratorMode::From(
                b"\x02pitr-version/",
                rocksdb::Direction::Forward,
            ))
            .map(|item| item.map_err(io::Error::other))
            .take_while(|item| match item {
                Ok((key, _)) => key.starts_with(b"\x02pitr-version/"),
                Err(_) => true,
            })
            .collect::<Result<Vec<_>>>()?;
        eprintln!("cuts before={before} between={between} after={after}");
        eprintln!(
            "persisted clock={:?}",
            read.snapshot
                .get(b"\x02pitr-clock")
                .map_err(io::Error::other)?
        );
        for (key, value) in &versions {
            let end = key.len();
            let row_key_bytes = &key[b"\x02pitr-version/".len() + 8..end - 17];
            let time = u64::from_be_bytes(key[end - 16..end - 8].try_into().unwrap());
            let sequence = u64::from_be_bytes(key[end - 8..].try_into().unwrap());
            eprintln!(
                "version row={:?} physical={} sequence={} preimage={:?}",
                String::from_utf8_lossy(row_key_bytes),
                time,
                sequence,
                String::from_utf8_lossy(value)
            );
        }
        let row = |key, at| -> Vec<Cell> {
            let bytes = read
                .history_row("default.t", id, &row_key("default.t", key), at)
                .unwrap()
                .unwrap();
            serde_json::from_slice(&bytes).unwrap()
        };
        for at in [before, between, after] {
            eprintln!("read cut={at} row1={:?} row2={:?}", row(1, at), row(2, at));
        }
        assert_eq!(row(1, before), vec![Cell::Int(1), Cell::Int(10)]);
        assert_eq!(row(2, before), vec![Cell::Int(2), Cell::Int(20)]);
        assert_eq!(row(1, between), vec![Cell::Int(1), Cell::Int(10)]);
        assert_eq!(row(2, between), vec![Cell::Int(2), Cell::Int(21)]);
        assert_eq!(row(1, after), vec![Cell::Int(1), Cell::Int(11)]);
        assert_eq!(row(2, after), vec![Cell::Int(2), Cell::Int(21)]);
        assert_eq!(versions.len(), 2);
        for (key, _) in &versions {
            let end = key.len();
            let row_key_bytes = &key[b"\x02pitr-version/".len() + 8..end - 17];
            let time = u64::from_be_bytes(key[end - 16..end - 8].try_into().unwrap());
            let sequence = u64::from_be_bytes(key[end - 8..].try_into().unwrap());
            if row_key_bytes == row_key("default.t", 1).as_bytes() {
                assert_eq!((time, sequence), (baseline + 40, 3));
            } else {
                assert_eq!(row_key_bytes, row_key("default.t", 2).as_bytes());
                assert_eq!((time, sequence), (baseline + 20, 2));
            }
        }
        Ok(())
    }

    // Shared transactions publish their HLC in commit order, including when
    // the physical clock repeats or moves backwards.
    #[test]
    fn shared_history_uses_logical_time_on_repeated_and_backward_wall_clock() -> Result<()> {
        use crate::{
            engine::Engine,
            storage::{CATALOG, row_key},
            types::{Cell, Schema},
        };
        let now_ignored = &();
        let _ = now_ignored;
        let root = std::env::temp_dir().join(format!(
            "mors-history-fixed-clock-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        {
            let engine = Engine::open(&root).unwrap();
            let mut session = engine.session();
            session
                .execute("CREATE TABLE t(id INT PRIMARY KEY,v INT)", &[], false)
                .unwrap();
            session
                .execute("INSERT INTO t VALUES(1,10),(2,20)", &[], false)
                .unwrap();
        }
        let path = root.join("mors.rocks");
        let id;
        let stamp = 2_000_000_000u64;
        let one = row_key("default.t", 1);
        let two = row_key("default.t", 2);
        let value = |key, v| serde_json::to_vec(&vec![Cell::Int(key), Cell::Int(v)]).unwrap();
        {
            let db = Database::builder().open(&path)?;
            let mut setup = db.begin_write()?;
            let schema: Schema = serde_json::from_slice(
                setup
                    .open_table(CATALOG)?
                    .get("default.t")?
                    .unwrap()
                    .value(),
            )
            .unwrap();
            id = schema.id.unwrap();
            let primary_index = schema.primary_id.unwrap();
            setup.history_test_clock = Some(stamp - 100);
            setup.register_history("default.t", id)?;
            setup.commit()?;
            let stage_update = |tx: &mut WriteTransaction, key: i64, v: i64| -> Result<()> {
                let logical = row_key("default.t", key);
                let sort_key = crate::storage::column_format::sort_key_field(
                    &schema.fields[0].kind,
                    &Cell::Int(key),
                )
                .map_err(|e| io::Error::other(e.message))?;
                let (row_id, expected) = {
                    let view = crate::storage::View::Write(tx, 0, None);
                    let _access = view.column_access();
                    let read = crate::storage::column_mvcc::ReadView::borrow_snapshot(
                        tx.column_read_snapshot(),
                    )?;
                    crate::storage::column_layout::lookup(
                        &read,
                        0,
                        id,
                        primary_index,
                        &sort_key,
                        100,
                        65536,
                    )?
                    .unwrap()
                };
                let new_row = vec![Cell::Int(key), Cell::Int(v)];
                let bytes = serde_json::to_vec(&new_row).unwrap();
                tx.history_write(
                    history::ROW_PREFIX,
                    logical.as_bytes(),
                    None,
                    Some(bytes.as_slice()),
                )?;
                tx.stage_column_row(
                    0,
                    id,
                    primary_index,
                    crate::rocks::ColumnRowMutation {
                        row_id,
                        expected: Some(expected),
                        sort_key,
                        row: Some(new_row),
                    },
                )
                .map_err(io::Error::other)
            };
            let publish = |tx: WriteTransaction| -> Result<()> {
                let tx_id = *crate::object_ids::reserve_column_ids_in(
                    &tx,
                    crate::object_ids::ColumnIdKind::Transaction,
                    1,
                )
                .map_err(|e| io::Error::other(e.message))?
                .start();
                match crate::storage::column_mvcc::Publisher::publish_in(
                    tx,
                    tx_id,
                    None,
                    None,
                    |tx, seq| {
                        tx.for_each_column_row(|tenant, table, index, row| {
                            crate::storage::column_layout::commit_row(
                                tx,
                                tenant,
                                table,
                                Some(index),
                                seq,
                                row,
                            )
                        })
                    },
                ) {
                    crate::storage::column_mvcc::CommitOutcome::Committed(_) => Ok(()),
                    crate::storage::column_mvcc::CommitOutcome::Rejected(e)
                    | crate::storage::column_mvcc::CommitOutcome::Unknown(e) => Err(e),
                }
            };
            let mut first = db.begin_shared_write()?;
            let mut second = db.begin_shared_write()?;
            first.history_test_clock = Some(stamp);
            second.history_test_clock = Some(stamp);
            stage_update(&mut first, 1, 11)?;
            stage_update(&mut second, 2, 21)?;
            let before = db.begin_read()?;
            publish(second)?;
            let between = db.begin_read()?;
            publish(first)?;
            let after = db.begin_read()?;
            let before_view = crate::storage::View::Read(&before, 0, None);
            let between_view = crate::storage::View::Read(&between, 0, None);
            let after_view = crate::storage::View::Read(&after, 0, None);
            let _before_access = before_view.column_access();
            let _between_access = between_view.column_access();
            let _after_access = after_view.column_access();
            let point =
                |physical, logical| crate::rocks::history::HistoryTime { physical, logical };
            let first_commit = point(stamp, 0);
            let second_commit = point(stamp, 1);
            assert_eq!(between.history_time()?, Some(first_commit));
            assert_eq!(after.history_time()?, Some(second_commit));
            let hist = |read: &ReadTransaction, key: &str, at| -> Vec<Cell> {
                let bytes = read
                    .history_row_at("default.t", id, key, at)
                    .unwrap()
                    .unwrap();
                serde_json::from_slice(&bytes).unwrap()
            };
            assert_eq!(
                hist(&before, &one, first_commit),
                vec![Cell::Int(1), Cell::Int(10)]
            );
            assert_eq!(
                hist(&before, &two, first_commit),
                vec![Cell::Int(2), Cell::Int(20)]
            );
            assert_eq!(
                hist(&between, &one, first_commit),
                vec![Cell::Int(1), Cell::Int(10)]
            );
            assert_eq!(
                hist(&between, &two, first_commit),
                vec![Cell::Int(2), Cell::Int(21)]
            );
            assert_eq!(
                hist(&after, &one, point(stamp - 1, 0)),
                vec![Cell::Int(1), Cell::Int(10)]
            );
            assert_eq!(
                hist(&after, &two, point(stamp - 1, 0)),
                vec![Cell::Int(2), Cell::Int(20)]
            );
            assert_eq!(
                hist(&after, &one, second_commit),
                vec![Cell::Int(1), Cell::Int(11)]
            );
            assert_eq!(
                hist(&after, &two, second_commit),
                vec![Cell::Int(2), Cell::Int(21)]
            );

            assert_eq!(
                hist(&after, &one, first_commit),
                vec![Cell::Int(1), Cell::Int(10)]
            );
            let prefix = [b"\x02pitr-version/".as_slice(), &id.to_be_bytes()].concat();
            let versions = after
                .snapshot
                .iterator(IteratorMode::From(&prefix, rocksdb::Direction::Forward))
                .map(|item| item.map_err(io::Error::other))
                .take_while(|item| match item {
                    Ok((key, _)) => key.starts_with(&prefix),
                    Err(_) => true,
                })
                .collect::<Result<Vec<_>>>()?;
            assert_eq!(versions.len(), 2);
            for (key, expected, seq, logical) in [
                (&one, value(1, 10), 3u64, 1u32),
                (&two, value(2, 20), 2u64, 0u32),
            ] {
                let (version, preimage) = versions
                    .iter()
                    .find(|(v, _)| v[prefix.len()..].starts_with(key.as_bytes()))
                    .unwrap();
                assert_eq!(
                    u64::from_be_bytes(
                        version[version.len() - 16..version.len() - 8]
                            .try_into()
                            .unwrap()
                    ),
                    stamp
                );
                assert_eq!(
                    u64::from_be_bytes(version[version.len() - 8..].try_into().unwrap()),
                    seq
                );
                assert_eq!(
                    preimage.as_ref(),
                    [b"\x03".as_slice(), &logical.to_be_bytes(), &expected].concat()
                );
            }
            let mut rolled_back = db.begin_shared_write()?;
            rolled_back.history_test_clock = Some(stamp + 1);
            stage_update(&mut rolled_back, 2, 98)?;
            rolled_back.abort()?;
            assert_eq!(db.begin_read()?.history_time()?, Some(second_commit));
            let mut backward = db.begin_shared_write()?;
            backward.history_test_clock = Some(stamp - 1);
            stage_update(&mut backward, 1, 99)?;
            publish(backward)?;
            let latest = db.begin_read()?;
            let latest_view = crate::storage::View::Read(&latest, 0, None);
            let _latest_access = latest_view.column_access();
            let third_commit = point(stamp, 2);
            assert_eq!(latest.history_time()?, Some(third_commit));
            assert_eq!(
                hist(&latest, &one, second_commit),
                vec![Cell::Int(1), Cell::Int(11)]
            );
            assert_eq!(
                hist(&latest, &one, third_commit),
                vec![Cell::Int(1), Cell::Int(99)]
            );
            assert_eq!(
                hist(&latest, &two, third_commit),
                vec![Cell::Int(2), Cell::Int(21)]
            );
        }
        let db = Database::builder().open(&path)?;
        let read = db.begin_read()?;
        let read_view = crate::storage::View::Read(&read, 0, None);
        let _read_access = read_view.column_access();
        assert_eq!(
            serde_json::from_slice::<Vec<Cell>>(
                &read.history_row("default.t", id, &one, stamp - 1)?.unwrap()
            )
            .unwrap(),
            vec![Cell::Int(1), Cell::Int(10)]
        );
        assert_eq!(
            serde_json::from_slice::<Vec<Cell>>(
                &read.history_row("default.t", id, &two, stamp)?.unwrap()
            )
            .unwrap(),
            vec![Cell::Int(2), Cell::Int(21)]
        );
        Ok(())
    }

    #[test]
    fn bounded_predecessor_sees_transaction_overlay_without_crossing_tables() -> Result<()> {
        const BLOCKS: TableDefinition<&str, &[u8]> = TableDefinition::new("predecessor_test");
        let db = Database::builder().create_with_backend(backends::InMemoryBackend::new())?;
        let initial = db.begin_write()?;
        {
            let mut table = initial.open_table(BLOCKS)?;
            for n in 0..128 {
                let key = format!("a/{n:04}");
                table.insert(key.as_str(), b"old".as_slice())?;
            }
            table.insert("b/0000", b"other".as_slice())?;
        }
        initial.commit()?;
        let old = db.begin_read()?;
        let tx = db.begin_write()?;
        let mut table = tx.open_table(BLOCKS)?;
        table.remove("a/0060")?;
        table.insert("a/0060x", b"new".as_slice())?;
        let predecessor = |end: &str| -> Result<Option<(String, Vec<u8>)>> {
            table
                .range("a/"..=end)?
                .next_back()
                .transpose()
                .map(|item| {
                    item.map(|(key, value)| (key.value().to_owned(), value.value().to_vec()))
                })
        };
        assert_eq!(predecessor("a/0060")?.unwrap().0, "a/0059");
        assert_eq!(predecessor("a/0061")?.unwrap().0, "a/0061");
        assert_eq!(
            predecessor("a/0060z")?.unwrap(),
            ("a/0060x".into(), b"new".to_vec())
        );
        assert!(predecessor("a/")?.is_none());
        assert_eq!(predecessor("a/zzzz")?.unwrap().0, "a/0127");
        assert_eq!(
            table.predecessor("a/", "a/0061")?.unwrap().0.value(),
            "a/0061"
        );
        assert_eq!(
            table.predecessor("a/", "a/0060")?.unwrap().0.value(),
            "a/0059"
        );
        assert_eq!(
            table.predecessor("a/", "a/0060z")?.unwrap().0.value(),
            "a/0060x"
        );
        assert!(table.predecessor("a/", "a/")?.is_none());
        assert_eq!(
            table.predecessor("a/", "a/zzzz")?.unwrap().0.value(),
            "a/0127"
        );
        assert_eq!(
            old.open_table(BLOCKS)?.get("a/0060")?.unwrap().value(),
            b"old"
        );
        tx.abort()?;
        assert!(
            db.begin_read()?
                .open_table(BLOCKS)?
                .get("a/0060x")?
                .is_none()
        );
        Ok(())
    }

    #[test]
    fn ordered_write_pages_and_snapshots_preserve_table_bounds() -> Result<()> {
        const ITEMS: TableDefinition<u64, u64> = TableDefinition::new("items");
        const SIDE: TableDefinition<u64, u64> = TableDefinition::new("items_aux");
        let db = Database::builder().create_with_backend(backends::InMemoryBackend::new())?;
        let initial = db.begin_write()?;
        for n in 0..320 {
            initial.open_table(ITEMS)?.insert(n, n)?;
        }
        initial.open_table(SIDE)?.insert(7, 11)?;
        initial.commit()?;
        let snapshot = db.begin_read()?;
        let update = db.begin_write()?;
        {
            let mut items = update.open_table(ITEMS)?;
            items.retain_in(30..=290, |k, _| k % 2 == 1)?;
            let mut range = items.range(245..=265)?;
            assert_eq!(range.next().transpose()?.unwrap().0.value(), 245);
            assert_eq!(range.next_back().transpose()?.unwrap().0.value(), 265);
            let middle = range
                .rev()
                .map(|r| r.map(|(k, _)| k.value()))
                .collect::<Result<Vec<_>>>()?;
            assert_eq!(middle, (247..=263).rev().step_by(2).collect::<Vec<_>>());
        }
        update.commit()?;
        assert_eq!(snapshot.open_table(ITEMS)?.len()?, 320);
        let after = db.begin_read()?;
        assert_eq!(after.open_table(ITEMS)?.len()?, 189);
        assert_eq!(after.open_table(SIDE)?.get(7)?.unwrap().value(), 11);
        Ok(())
    }
}
