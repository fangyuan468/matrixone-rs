//! Snapshot-resolved physical generations for an initially empty SQL table.
use super::{
    table::{RawIter, Source},
    *,
};
use rocksdb::{Direction, WriteBatchWithTransaction};
use std::iter::Peekable;
use std::ops::DerefMut;

const REFS: &[u8] = b"\x03generation/ref/";
const DATA: &[u8] = b"\x04generation/";
const NEXT: &[u8] = b"\x03generation/next";
pub(super) const LAYOUT: &[u8] = b"&str:&[u8]+sql-columns-v5-generations";
const FAMILIES: [&[u8]; 3] = [b"rows_v1", b"sql_column_blocks_v1", b"sql_columns_v1"];
const SEGMENT_LIMIT: usize = 1024 * 1024;
const WORKSPACE_BYTES_LIMIT: usize = 256 * 1024 * 1024;
const WORKSPACE_GENERATION_LIMIT: usize = 256;

/// Called only after the database has been opened exclusively and its format
/// validated, before any session or snapshot can exist in this process.
pub(crate) fn reclaim_unreferenced(db: &Database) -> Result<()> {
    let raw = &db.0.db;
    let next = raw.get(NEXT).map_err(io::Error::other)?;
    let next = next
        .map(|value| {
            <[u8; 8]>::try_from(value.as_slice())
                .map(u64::from_be_bytes)
                .map_err(|_| {
                    io::Error::new(io::ErrorKind::InvalidData, "invalid generation counter")
                })
        })
        .transpose()?;
    if next == Some(0) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "invalid generation counter",
        ));
    }
    let refs = || raw.iterator(IteratorMode::From(REFS, Direction::Forward));
    // Validate all evidence before deleting anything, including references that
    // happen to sort after the first candidate orphan.
    for item in refs() {
        let (key, value) = item.map_err(io::Error::other)?;
        if !key.starts_with(REFS) {
            break;
        }
        let reference = decode_reference(&key[REFS.len()..], &value)?;
        if next.is_none_or(|next| u64::from_be_bytes(reference.id) >= next) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "generation reference beyond counter",
            ));
        }
    }
    let data = || raw.iterator(IteratorMode::From(DATA, Direction::Forward));
    for item in data() {
        let (key, _) = item.map_err(io::Error::other)?;
        if !key.starts_with(DATA) {
            break;
        }
        let Some(id) = key.get(DATA.len()..DATA.len() + 8) else {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "invalid generation data key",
            ));
        };
        let id = u64::from_be_bytes(id.try_into().unwrap());
        let logical = &key[DATA.len() + 8..];
        if id == 0
            || next.is_none_or(|next| id >= next)
            || key.len() + 16 > SEGMENT_LIMIT
            || name_for_key(logical).is_none_or(|name| !valid_name(name))
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "invalid generation data key",
            ));
        }
    }

    let mut options = WriteOptions::default();
    options.set_sync(true);
    let mut batch = WriteBatchWithTransaction::<true>::default();
    let mut current = None;
    let mut live = false;
    for item in data() {
        let (key, _) = item.map_err(io::Error::other)?;
        if !key.starts_with(DATA) {
            break;
        }
        let id: [u8; 8] = key[DATA.len()..DATA.len() + 8].try_into().unwrap();
        if current != Some(id) {
            current = Some(id);
            live = false;
            for reference in refs() {
                let (name, value) = reference.map_err(io::Error::other)?;
                if !name.starts_with(REFS) {
                    break;
                }
                if decode_reference(&name[REFS.len()..], &value)?.id == id {
                    live = true;
                    break;
                }
            }
        }
        if !live {
            if batch.size_in_bytes() + key.len() + 16 > SEGMENT_LIMIT {
                raw.write_opt(batch, &options).map_err(io::Error::other)?;
                #[cfg(test)]
                crate::ownership::checkpoint("generation_gc_batch")
                    .map_err(|error| io::Error::other(error.message))?;
                batch = WriteBatchWithTransaction::<true>::default();
            }
            batch.delete(key);
        }
    }
    if !batch.is_empty() {
        raw.write_opt(batch, &options).map_err(io::Error::other)?;
        #[cfg(test)]
        crate::ownership::checkpoint("generation_gc_batch")
            .map_err(|error| io::Error::other(error.message))?;
    }
    Ok(())
}

#[derive(Clone)]
pub(super) struct Reference {
    name: Vec<u8>,
    id: [u8; 8],
}
impl Reference {
    fn data_prefix(&self) -> Vec<u8> {
        [DATA, &self.id].concat()
    }
    fn scope(&self, family: &[u8]) -> Vec<u8> {
        [b"\x01".as_slice(), family, b"\0", &self.name, b"/"].concat()
    }
    fn contains(&self, key: &[u8]) -> bool {
        FAMILIES
            .iter()
            .any(|family| key.starts_with(&self.scope(family)))
    }
    fn physical(&self, logical: &[u8]) -> Vec<u8> {
        [self.data_prefix().as_slice(), logical].concat()
    }
}
fn reference_key(name: &[u8]) -> Vec<u8> {
    [REFS, name].concat()
}
fn valid_name(name: &[u8]) -> bool {
    if name.is_empty() || name.contains(&0) || std::str::from_utf8(name).is_err() {
        return false;
    }
    let logical = if name.first() == Some(&1) {
        if name.len() < 18 || name[17] != b'/' || !name[1..17].iter().all(u8::is_ascii_hexdigit) {
            return false;
        }
        &name[18..]
    } else {
        name
    };
    !logical.is_empty() && !logical.contains(&b'/')
}
fn decode_reference(name: &[u8], value: &[u8]) -> Result<Reference> {
    let id = value
        .strip_prefix(b"P")
        .and_then(|v| <[u8; 8]>::try_from(v).ok())
        .ok_or_else(|| {
            io::Error::new(io::ErrorKind::InvalidData, "invalid generation reference")
        })?;
    if !valid_name(name) || id == [0; 8] {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "invalid generation name",
        ));
    }
    Ok(Reference {
        name: name.to_vec(),
        id,
    })
}
pub(super) fn published(tx: &WriteTransaction, name: &str) -> Result<bool> {
    let bytes = tx
        .tx
        .get(reference_key(name.as_bytes()))
        .map_err(io::Error::other)?;
    if let Some(bytes) = bytes {
        decode_reference(name.as_bytes(), &bytes)?;
        return Ok(true);
    }
    Ok(false)
}
fn name_for_key(key: &[u8]) -> Option<&[u8]> {
    for (index, family) in FAMILIES.iter().enumerate() {
        let prefix = [b"\x01".as_slice(), family, b"\0"].concat();
        if let Some(rest) = key.strip_prefix(prefix.as_slice()) {
            let end = rest.iter().rposition(|b| *b == b'/')?;
            let name_end = if index == 2 {
                rest[..end].iter().rposition(|b| *b == b'/')?
            } else {
                end
            };
            return Some(&rest[..name_end]);
        }
    }
    None
}
fn private(source: Source<'_>) -> Option<&Reference> {
    match source {
        Source::Read(_) => None,
        Source::Write(tx) => tx.private_generation.as_ref(),
    }
}
pub(super) fn physical_key(source: Source<'_>, logical: &[u8]) -> Result<Vec<u8>> {
    let Some(name) = name_for_key(logical) else {
        return Ok(logical.to_vec());
    };
    if let Some(reference) = private(source).filter(|r| r.name == name) {
        return Ok(reference.physical(logical));
    }
    match source.raw_get(&reference_key(name))? {
        Some(value) => Ok(decode_reference(name, &value)?.physical(logical)),
        None => Ok(logical.to_vec()),
    }
}
fn references(source: Source<'_>) -> Result<Vec<Reference>> {
    let mut end = REFS.to_vec();
    *end.last_mut().unwrap() += 1;
    let mut refs = source
        .raw_iter_page(REFS.to_vec(), end, IteratorMode::Start, 64)
        .map(|item| {
            let (key, value) = item?;
            decode_reference(&key[REFS.len()..], &value)
        })
        .collect::<Result<Vec<_>>>()?;
    if let Some(reference) = private(source) {
        refs.retain(|existing| existing.name != reference.name);
        refs.push(reference.clone());
    }
    Ok(refs)
}
pub(super) fn iter<'a>(
    source: Source<'a>,
    low: Vec<u8>,
    high: Vec<u8>,
    mode: IteratorMode<'_>,
    page: usize,
) -> RawIter<'a> {
    let relevant = FAMILIES.iter().any(|family| {
        let start = [b"\x01".as_slice(), family, b"\0"].concat();
        let mut end = start.clone();
        *end.last_mut().unwrap() = 1;
        low < end && start < high
    });
    if !relevant {
        return source.raw_iter_page(low, high, mode, page);
    }
    let refs = match references(source) {
        Ok(refs) => refs,
        Err(error) => return Box::new(std::iter::once(Err(error))),
    };
    if refs.is_empty() {
        return source.raw_iter_page(low, high, mode, page);
    }
    let reverse = matches!(mode, IteratorMode::End);
    let direction = || {
        if reverse {
            IteratorMode::End
        } else {
            IteratorMode::Start
        }
    };
    let base_refs = refs.clone();
    let base = source
        .raw_iter_page(low.clone(), high.clone(), direction(), page)
        .filter(move |item| {
            item.as_ref()
                .map_or(true, |(key, _)| !base_refs.iter().any(|r| r.contains(key)))
        });
    let mut streams: Vec<Peekable<RawIter<'a>>> = vec![(Box::new(base) as RawIter<'a>).peekable()];
    for reference in refs {
        for family in FAMILIES {
            let start = reference.scope(family);
            let mut end = start.clone();
            *end.last_mut().unwrap() += 1;
            let lo = low.clone().max(start);
            let hi = high.clone().min(end);
            if lo >= hi {
                continue;
            }
            let prefix = reference.data_prefix();
            let physical_low = [prefix.as_slice(), lo.as_slice()].concat();
            let physical_high = [prefix.as_slice(), hi.as_slice()].concat();
            let prefix_len = prefix.len();
            let stream = source
                .raw_iter_page(physical_low, physical_high, direction(), page)
                .map(move |item| item.map(|(key, value)| (key[prefix_len..].into(), value)));
            streams.push((Box::new(stream) as RawIter<'a>).peekable());
        }
    }
    Box::new(std::iter::from_fn(move || {
        let mut chosen: Option<usize> = None;
        let mut chosen_key: Option<Box<[u8]>> = None;
        for (index, stream) in streams.iter_mut().enumerate() {
            match stream.peek() {
                Some(Err(_)) => return stream.next(),
                None => continue,
                Some(Ok(_)) => (),
            }
            let key = &stream.peek().as_ref().unwrap().as_ref().unwrap().0;
            let replace = if let Some(previous_key) = &chosen_key {
                if reverse {
                    key > previous_key
                } else {
                    key < previous_key
                }
            } else {
                true
            };
            if replace {
                chosen = Some(index);
                chosen_key = Some(key.clone());
            }
        }
        chosen.and_then(|index| streams[index].next())
    }))
}

/// Physical data accepted by the generation writer. A caller must maintain the
/// same row/derived-column consistency as ordinary SQL writes.
#[derive(Clone, Copy)]
pub(crate) enum Family {
    Rows,
    Blocks,
    Payload,
}
impl Family {
    fn name(self) -> &'static [u8] {
        FAMILIES[match self {
            Self::Rows => 0,
            Self::Blocks => 1,
            Self::Payload => 2,
        }]
    }
    fn key(self, key: &str) -> Vec<u8> {
        [b"\x01".as_slice(), self.name(), b"\0", key.as_bytes()].concat()
    }

    pub(crate) fn logical_key(self, raw: &[u8]) -> Result<&str> {
        let suffix = raw
            .strip_prefix(b"\x01")
            .and_then(|key| key.strip_prefix(self.name()))
            .and_then(|key| key.strip_prefix(b"\0"))
            .ok_or_else(|| io::Error::other("invalid generation family key"))?;
        std::str::from_utf8(suffix).map_err(io::Error::other)
    }
}
pub(crate) struct Change<'a> {
    pub family: Family,
    pub key: &'a str,
    pub value: Option<&'a [u8]>,
}
pub(crate) struct Generation<T: DerefMut<Target = WriteTransaction> = Box<WriteTransaction>> {
    tx: T,
    reference: Reference,
    failed: bool,
    #[cfg(test)]
    fail_next_seal: bool,
    #[cfg(test)]
    fail_stage_after_reference: bool,
}
impl WriteTransaction {
    /// Check eligibility without consuming the writer or hiding storage errors.
    pub(crate) fn empty_generation_candidate(&self, name: &str) -> Result<bool> {
        if !self.lease.0.persistent
            || !valid_name(name.as_bytes())
            || self.history_registered(name)?
            || self.private_generation.is_some()
        {
            return Ok(false);
        }
        const ROWS: TableDefinition<&str, &[u8]> = TableDefinition::new("rows_v1");
        for def in [ROWS, columns::BLOCKS, columns::PAYLOAD] {
            let table = self.open_table(def)?;
            let low = format!("{name}/");
            let high = format!("{name}0");
            if table
                .range(low.as_str()..high.as_str())?
                .next()
                .transpose()?
                .is_some()
            {
                return Ok(false);
            }
        }
        Ok(true)
    }
    /// The caller must validate the SQL schema while holding this transaction.
    /// The writer lease remains held until publication or drop.
    pub(crate) fn begin_generation(mut self, name: &str) -> Result<Generation> {
        let reference = self.prepare_generation(name)?;
        Ok(Generation {
            tx: Box::new(self),
            reference,
            failed: false,
            #[cfg(test)]
            fail_next_seal: false,
            #[cfg(test)]
            fail_stage_after_reference: false,
        })
    }

    pub(crate) fn begin_generation_borrowed(
        &mut self,
        name: &str,
    ) -> Result<Generation<&mut Self>> {
        let reference = self.prepare_generation(name)?;
        Ok(Generation {
            tx: self,
            reference,
            failed: false,
            #[cfg(test)]
            fail_next_seal: false,
            #[cfg(test)]
            fail_stage_after_reference: false,
        })
    }

    fn prepare_generation(&mut self, name: &str) -> Result<Reference> {
        if !self.lease.0.persistent {
            return Err(io::Error::other("generation requires persistent store"));
        }
        if !valid_name(name.as_bytes()) {
            return Err(io::Error::other("unsupported generation name"));
        }
        if self.history_registered(name)? {
            return Err(io::Error::other(
                "generation cannot replace PITR-protected rows",
            ));
        }
        if self.private_generation.is_some() {
            return Err(io::Error::other(
                "transaction already has a private generation",
            ));
        }
        let tx = self;
        const ROWS: TableDefinition<&str, &[u8]> = TableDefinition::new("rows_v1");
        for def in [ROWS, columns::BLOCKS, columns::PAYLOAD] {
            let table = tx.open_table(def)?;
            let low = format!("{name}/");
            let high = format!("{name}0");
            if table
                .range(low.as_str()..high.as_str())?
                .next()
                .transpose()?
                .is_some()
            {
                return Err(io::Error::other("generation table family is not empty"));
            }
        }
        let next = tx.lease.0.db.get(NEXT).map_err(io::Error::other)?;
        let id = match next {
            None => 1,
            Some(bytes) => u64::from_be_bytes(bytes.as_slice().try_into().map_err(|_| {
                io::Error::new(io::ErrorKind::InvalidData, "invalid generation counter")
            })?),
        };
        if id == 0
            || references(Source::Write(tx))?
                .iter()
                .any(|reference| u64::from_be_bytes(reference.id) >= id)
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "generation counter would reuse an ID",
            ));
        }
        let seek = [DATA, &id.to_be_bytes()].concat();
        if tx
            .lease
            .0
            .db
            .iterator(IteratorMode::From(&seek, Direction::Forward))
            .next()
            .transpose()
            .map_err(io::Error::other)?
            .is_some_and(|(key, _)| key.starts_with(DATA))
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "generation counter would reuse private data",
            ));
        }
        let following = id
            .checked_add(1)
            .ok_or_else(|| io::Error::other("generation IDs exhausted"))?;
        if tx.generation_count >= WORKSPACE_GENERATION_LIMIT {
            return Err(io::Error::other(crate::types::GenerationBudgetExceeded(
                "transaction generation count exceeds 256",
            )));
        }
        let mut batch = WriteBatchWithTransaction::<true>::default();
        batch.put(NEXT, following.to_be_bytes());
        #[cfg(test)]
        eprintln!("generation_counter_batch_bytes={}", batch.size_in_bytes());
        let mut options = WriteOptions::default();
        options.set_sync(true);
        tx.lease
            .0
            .db
            .write_opt(batch, &options)
            .map_err(io::Error::other)?;
        tx.generation_count += 1;
        let reference = Reference {
            name: name.as_bytes().to_vec(),
            id: id.to_be_bytes(),
        };
        tx.private_generation = Some(reference.clone());
        Ok(reference)
    }
}
impl<T: DerefMut<Target = WriteTransaction>> Generation<T> {
    /// Synchronously seals a bounded write batch. Repeated keys fold in order;
    /// failure leaves the generation unpublished and prevents later publication.
    pub(crate) fn seal(&mut self, changes: &[Change<'_>]) -> Result<usize> {
        self.seal_if_fits(changes)?
            .ok_or_else(|| io::Error::other("generation segment exceeds 1 MiB"))
    }

    /// Returns None without writing when the batch exceeds the segment limit.
    pub(crate) fn seal_if_fits(&mut self, changes: &[Change<'_>]) -> Result<Option<usize>> {
        if self.failed {
            return Err(io::Error::other("generation write failed"));
        }
        let mut batch = WriteBatchWithTransaction::<true>::default();
        for change in changes {
            if change.key.len() > SEGMENT_LIMIT
                || change.value.is_some_and(|v| v.len() > SEGMENT_LIMIT)
            {
                return Ok(None);
            }
            let key = change.family.key(change.key);
            if !self.reference.contains(&key)
                || name_for_key(&key) != Some(self.reference.name.as_slice())
            {
                return Err(io::Error::other("generation key outside table"));
            }
            let key = self.reference.physical(&key);
            let estimate = batch
                .size_in_bytes()
                .checked_add(key.len())
                .and_then(|bytes| bytes.checked_add(change.value.map_or(0, |v| v.len())))
                .and_then(|bytes| bytes.checked_add(16))
                .ok_or_else(|| io::Error::other("generation segment size overflow"))?;
            if estimate > SEGMENT_LIMIT {
                return Ok(None);
            }
            if let Some(value) = change.value {
                batch.put(key, value);
            } else {
                batch.delete(key);
            }
            if batch.size_in_bytes() > SEGMENT_LIMIT {
                return Ok(None);
            }
        }
        let bytes = batch.size_in_bytes();
        if self.tx.generation_bytes.saturating_add(bytes) > WORKSPACE_BYTES_LIMIT {
            return Err(io::Error::other(crate::types::GenerationBudgetExceeded(
                "transaction generation workspace exceeds 256 MiB",
            )));
        }
        let mut options = WriteOptions::default();
        options.set_sync(true);
        #[cfg(test)]
        if self.fail_next_seal {
            self.failed = true;
            return Err(io::Error::other("injected segment sync failure"));
        }
        if let Err(error) = self.tx.lease.0.db.write_opt(batch, &options) {
            self.failed = true;
            return Err(io::Error::other(error));
        }
        self.tx.generation_bytes += bytes;
        #[cfg(test)]
        eprintln!(
            "generation_sealed_records={} bytes={bytes} limit={SEGMENT_LIMIT}",
            changes.len()
        );
        Ok(Some(bytes))
    }
    pub(crate) fn get(&self, family: Family, key: &str) -> Result<Option<Vec<u8>>> {
        Source::Write(&self.tx).get(&family.key(key))
    }
    pub(crate) fn range(
        &self,
        family: Family,
        low: &str,
        high: &str,
        reverse: bool,
    ) -> RawIter<'_> {
        // Admission gave this load exclusive access to one empty table. The
        // iterator needs only its private keys and must ignore older generations.
        let start = self.reference.scope(family.name());
        let mut end = start.clone();
        *end.last_mut().unwrap() += 1;
        let low = family.key(low).max(start);
        let high = family.key(high).min(end);
        if low >= high {
            return Box::new(std::iter::empty());
        }
        let prefix_len = DATA.len() + self.reference.id.len();
        let mode = if reverse {
            IteratorMode::End
        } else {
            IteratorMode::Start
        };
        Box::new(
            Source::Write(&self.tx)
                .raw_iter_page(
                    self.reference.physical(&low),
                    self.reference.physical(&high),
                    mode,
                    64,
                )
                .map(move |item| item.map(|(key, value)| (key[prefix_len..].into(), value))),
        )
    }
    /// Abandon an unreferenced generation while preserving the surrounding transaction.
    pub(crate) fn discard(mut self) {
        self.tx.private_generation = None;
    }

    /// Stage the reference in the transaction; sealed rows remain private until commit.
    pub(crate) fn stage(mut self) -> Result<T> {
        if self.failed {
            self.tx.private_generation = None;
            return Err(io::Error::other("generation write failed"));
        }
        let savepoint = match self.tx.native_savepoint() {
            Ok(savepoint) => savepoint,
            Err(error) => {
                self.tx.private_generation = None;
                return Err(error);
            }
        };
        let result = (|| {
            self.tx.put(
                reference_key(&self.reference.name),
                [b"P".as_slice(), &self.reference.id].concat(),
            )?;
            #[cfg(test)]
            if self.fail_stage_after_reference {
                return Err(io::Error::other("injected generation stage failure"));
            }
            let prior_layout = self.tx.tx.get(b"\0rows_v1").map_err(io::Error::other)?;
            self.tx.put(
                b"\0rows_v1",
                super::history::preserve_layout(prior_layout.as_deref(), LAYOUT),
            )
        })();
        if let Err(error) = result {
            self.tx.private_generation = None;
            self.tx.rollback_native_savepoint(savepoint)?;
            return Err(error);
        }
        if let Err(error) = self.tx.release_native_savepoint(savepoint) {
            self.tx.private_generation = None;
            return Err(error);
        }
        self.tx.forget_column_hints();
        #[cfg(test)]
        {
            let batch = self.tx.tx.get_writebatch();
            eprintln!(
                "generation_stage_records={} bytes={}",
                batch.len(),
                batch.size_in_bytes()
            );
        }
        // The staged reference is now part of the native transaction and is
        // resolved by ordinary transactional reads, including later writes.
        self.tx.private_generation = None;
        Ok(self.tx)
    }
}

impl Generation {
    pub(crate) fn publish(self) -> Result<()> {
        self.stage()?.commit()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn restore_native_write_budget_counts_physical_writes_and_savepoints() -> Result<()> {
        let root = path("restore-native-budget")?;
        let db = setup(&root.join("db"))?;
        let tx = db.begin_write()?;
        tx.physical_put(b"prior", b"value")?;
        let before = tx.tx.writebatch_data_size();
        WriteTransaction::set_restore_native_limit_for_test(Some(before - 1));
        assert_eq!(
            crate::types::storage(tx.enable_restore_write_limit().unwrap_err()).code,
            1037
        );
        assert_eq!(tx.native_write_limit.get(), None);
        WriteTransaction::set_restore_native_limit_for_test(Some(before + 200));
        tx.begin_statement()?;
        tx.enable_restore_write_limit()?;
        tx.physical_put(b"a", b"one")?;
        tx.column_put(b"\x01\x09column", b"two")?;
        tx.end_statement(true)?;
        assert_eq!(tx.native_write_limit.get(), None);
        assert_eq!(tx.tx.writebatch_data_size(), before);
        tx.enable_restore_write_limit()?;
        tx.sql_savepoint("s".into())?;
        tx.physical_put(b"a", b"one")?;
        tx.physical_delete(b"a")?;
        tx.column_delete(b"\x01\x09column")?;
        assert!(tx.tx.writebatch_data_size() > before);
        assert!(tx.sql_rollback_to("s")?);
        assert_eq!(tx.tx.writebatch_data_size(), before);
        assert!(tx.native_write_limit.get().is_some());
        tx.enable_restore_write_limit()?;
        let error = tx.physical_put(b"large", [0; 256]).unwrap_err();
        assert_eq!(crate::types::storage(error).code, 1037);
        assert_eq!(tx.tx.writebatch_data_size(), before);
        let mut deletes = 0;
        loop {
            let size = tx.tx.writebatch_data_size();
            match tx.physical_delete(format!("deleted-key-{deletes}")) {
                Ok(()) => deletes += 1,
                Err(error) => {
                    assert_eq!(crate::types::storage(error).code, 1037);
                    assert_eq!(tx.tx.writebatch_data_size(), size);
                    break;
                }
            }
        }
        assert!(deletes > 1);
        WriteTransaction::set_restore_native_limit_for_test(None);
        drop(tx);
        drop(db);
        std::fs::remove_dir_all(root)?;
        Ok(())
    }

    #[test]
    fn native_checkpoint_unwinds_successful_nested_generation() -> Result<()> {
        let root = path("nested-native-checkpoint")?;
        let db_path = root.join("db");
        let db = setup(&db_path)?;
        let mut tx = db.begin_write()?;
        tx.charge_column_bytes(123);
        let column_budget = tx.column_budget_left();
        let mut prior = tx.begin_generation_borrowed("target")?;
        prior.seal(&[Change {
            family: Family::Rows,
            key: "target/0001",
            value: Some(b"prior"),
        }])?;
        prior.stage()?;
        assert_eq!(tx.column_budget_left(), column_budget);
        let checkpoint = tx.native_savepoint()?;
        tx.tx
            .put(b"statement-write", b"discard")
            .map_err(io::Error::other)?;
        let mut nested = tx.begin_generation_borrowed("second")?;
        nested.seal(&[Change {
            family: Family::Rows,
            key: "second/0001",
            value: Some(b"nested"),
        }])?;
        nested.stage()?;
        assert_eq!(tx.column_budget_left(), column_budget);
        assert_eq!(tx.native_savepoint_depth.get(), checkpoint + 1);
        assert_eq!(
            tx.open_table(crate::storage::ROWS)?
                .get("second/0001")?
                .unwrap()
                .value(),
            b"nested"
        );
        assert!(
            db.begin_read()?
                .open_table(crate::storage::ROWS)?
                .get("second/0001")?
                .is_none()
        );
        tx.rollback_native_savepoint(checkpoint)?;
        assert_eq!(tx.native_savepoint_depth.get(), checkpoint);
        assert!(
            tx.tx
                .get(b"statement-write")
                .map_err(io::Error::other)?
                .is_none()
        );
        assert!(
            tx.open_table(crate::storage::ROWS)?
                .get("second/0001")?
                .is_none()
        );
        assert_eq!(
            tx.open_table(crate::storage::ROWS)?
                .get("target/0001")?
                .unwrap()
                .value(),
            b"prior"
        );
        tx.commit()?;
        drop(db);
        let reopened = Database::builder().open(&db_path)?;
        let read = reopened.begin_read()?;
        let rows = read.open_table(crate::storage::ROWS)?;
        assert_eq!(rows.get("target/0001")?.unwrap().value(), b"prior");
        assert!(rows.get("second/0001")?.is_none());
        Ok(())
    }

    #[test]
    fn native_checkpoint_preserves_outer_scope_after_stage_failure() -> Result<()> {
        let root = path("failed-native-stage")?;
        let db_path = root.join("db");
        let db = setup(&db_path)?;
        let mut tx = db.begin_write()?;
        tx.charge_column_bytes(123);
        let column_budget = tx.column_budget_left();
        tx.tx
            .put(b"prior-write", b"prior")
            .map_err(io::Error::other)?;
        let checkpoint = tx.native_savepoint()?;
        tx.tx
            .put(b"statement-write", b"discard")
            .map_err(io::Error::other)?;
        let mut generation = tx.begin_generation_borrowed("target")?;
        generation.seal(&[Change {
            family: Family::Rows,
            key: "target/0001",
            value: Some(b"discard"),
        }])?;
        generation.fail_stage_after_reference = true;
        assert!(generation.stage().is_err());
        assert_eq!(tx.column_budget_left(), column_budget);
        assert_eq!(tx.native_savepoint_depth.get(), checkpoint + 1);
        assert!(
            tx.tx
                .get(reference_key(b"target"))
                .map_err(io::Error::other)?
                .is_none()
        );
        assert_eq!(
            tx.tx
                .get(b"statement-write")
                .map_err(io::Error::other)?
                .as_deref(),
            Some(b"discard".as_slice())
        );
        tx.rollback_native_savepoint(checkpoint)?;
        assert!(
            tx.tx
                .get(b"statement-write")
                .map_err(io::Error::other)?
                .is_none()
        );
        assert_eq!(
            tx.tx
                .get(b"prior-write")
                .map_err(io::Error::other)?
                .as_deref(),
            Some(b"prior".as_slice())
        );
        assert!(tx.private_generation.is_none());
        tx.commit()?;
        drop(db);
        let reopened = Database::builder().open(&db_path)?;
        assert_eq!(
            reopened
                .0
                .db
                .get(b"prior-write")
                .map_err(io::Error::other)?
                .as_deref(),
            Some(b"prior".as_slice())
        );
        assert!(
            reopened
                .0
                .db
                .get(b"statement-write")
                .map_err(io::Error::other)?
                .is_none()
        );
        assert!(
            reopened
                .begin_read()?
                .open_table(crate::storage::ROWS)?
                .get("target/0001")?
                .is_none()
        );
        Ok(())
    }

    #[test]
    fn workspace_budget_is_shared_across_generations_and_preserves_prior_stage() -> Result<()> {
        let root = path("workspace-budget")?;
        let db = setup(&root.join("db"))?;
        let mut tx = db.begin_write()?;
        let mut first = tx.begin_generation_borrowed("target")?;
        first.seal(&[Change {
            family: Family::Rows,
            key: "target/0001",
            value: Some(b"kept"),
        }])?;
        first.stage()?;
        assert_eq!(tx.generation_count, 1);
        assert!(tx.generation_bytes > 0);
        tx.generation_bytes = WORKSPACE_BYTES_LIMIT - 1;
        let mut second = tx.begin_generation_borrowed("second")?;
        let error = second
            .seal(&[Change {
                family: Family::Rows,
                key: "second/0001",
                value: Some(b"too much"),
            }])
            .unwrap_err();
        let sql_error = crate::types::storage(error);
        assert_eq!(sql_error.code, 1037);
        assert!(!sql_error.fatal);
        second.discard();
        assert_eq!(tx.generation_count, 2);
        assert_eq!(tx.generation_bytes, WORKSPACE_BYTES_LIMIT - 1);
        tx.generation_count = WORKSPACE_GENERATION_LIMIT;
        let error = match tx.begin_generation_borrowed("second") {
            Ok(_) => panic!("generation count limit not enforced"),
            Err(error) => error,
        };
        assert_eq!(crate::types::storage(error).code, 1037);
        tx.commit()?;
        let read = db.begin_read()?;
        assert_eq!(
            read.open_table(crate::storage::ROWS)?
                .get("target/0001")?
                .unwrap()
                .value(),
            b"kept"
        );
        assert!(
            read.open_table(crate::storage::ROWS)?
                .get("second/0001")?
                .is_none()
        );
        Ok(())
    }

    #[test]
    fn startup_reclaim_keeps_references_and_refuses_corrupt_evidence() -> Result<()> {
        let root = path("gc-validation")?;
        let db = setup(&root.join("db"))?;
        let mut live = crate::storage::begin_empty_generation(&db, "target")?;
        live.seal(&[Change {
            family: Family::Rows,
            key: "target/0001",
            value: Some(b"live"),
        }])?;
        let live_id = live.reference.id;
        live.publish()?;
        let mut abandoned = crate::storage::begin_empty_generation(&db, "second")?;
        abandoned.seal(&[Change {
            family: Family::Rows,
            key: "second/0001",
            value: Some(b"orphan"),
        }])?;
        let orphan_id = abandoned.reference.id;
        drop(abandoned);
        let live_key = [DATA, &live_id, Family::Rows.key("target/0001").as_slice()].concat();
        let orphan_key = [DATA, &orphan_id, Family::Rows.key("second/0001").as_slice()].concat();
        db.0.db
            .put(reference_key(b"corrupt"), b"bad")
            .map_err(io::Error::other)?;
        assert!(reclaim_unreferenced(&db).is_err());
        assert!(
            db.0.db
                .get(&orphan_key)
                .map_err(io::Error::other)?
                .is_some()
        );
        db.0.db
            .delete(reference_key(b"corrupt"))
            .map_err(io::Error::other)?;
        reclaim_unreferenced(&db)?;
        reclaim_unreferenced(&db)?;
        assert!(
            db.0.db
                .get(&orphan_key)
                .map_err(io::Error::other)?
                .is_none()
        );
        assert!(db.0.db.get(&live_key).map_err(io::Error::other)?.is_some());
        assert_eq!(
            db.begin_read()?
                .open_table(crate::storage::ROWS)?
                .get("target/0001")?
                .unwrap()
                .value(),
            b"live"
        );
        Ok(())
    }

    #[test]
    #[ignore = "subprocess fixture for the parent fault-injection test"]
    fn gc_crash_child() -> Result<()> {
        let path = std::env::var_os("MORS_GENERATION_GC_DB").expect("missing parent test fixture");
        let db = Database::builder().open(path)?;
        reclaim_unreferenced(&db)
    }

    #[test]
    fn interrupted_gc_retries_without_removing_published_generation() -> Result<()> {
        use std::{
            io::BufRead,
            process::{Command, Stdio},
        };
        let root = path("gc-crash")?;
        let dbpath = root.join("db");
        let db = setup(&dbpath)?;
        let mut live = crate::storage::begin_empty_generation(&db, "target")?;
        live.seal(&[Change {
            family: Family::Rows,
            key: "target/0001",
            value: Some(b"live"),
        }])?;
        live.publish()?;
        let mut orphan = crate::storage::begin_empty_generation(&db, "second")?;
        let orphan_id = orphan.reference.id;
        let keys: Vec<_> = (0..1600)
            .map(|i| format!("second/{i:05}{}", "x".repeat(900)))
            .collect();
        for group in keys.chunks(400) {
            let changes: Vec<_> = group
                .iter()
                .map(|key| Change {
                    family: Family::Rows,
                    key,
                    value: Some(b"x"),
                })
                .collect();
            orphan.seal(&changes)?;
        }
        drop(orphan);
        drop(db);
        let mut child = Command::new(std::env::current_exe()?)
            .args([
                "--ignored",
                "--exact",
                "rocks::generation::tests::gc_crash_child",
                "--nocapture",
            ])
            .env("MORS_GENERATION_GC_DB", &dbpath)
            .env("MORS_TEST_OWNERSHIP_CRASH", "generation_gc_batch")
            .stdout(Stdio::piped())
            .spawn()?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| io::Error::other("missing child stdout"))?;
        let mut ready = false;
        for line in std::io::BufReader::new(stdout).lines() {
            if line?.contains("ownership-checkpoint:generation_gc_batch") {
                ready = true;
                break;
            }
        }
        if !ready {
            let _ = child.kill();
            let _ = child.wait();
            return Err(io::Error::other("GC child did not reach checkpoint"));
        }
        child.kill()?;
        assert!(!child.wait()?.success());
        let db = Database::builder().open(&dbpath)?;
        let prefix = [DATA, &orphan_id].concat();
        let remaining =
            db.0.db
                .iterator(IteratorMode::From(&prefix, Direction::Forward))
                .take_while(|item| item.as_ref().is_ok_and(|(key, _)| key.starts_with(&prefix)))
                .count();
        assert!(
            remaining > 0 && remaining < keys.len(),
            "remaining={remaining}"
        );
        drop(db);
        let status = Command::new(std::env::current_exe()?)
            .args([
                "--ignored",
                "--exact",
                "rocks::generation::tests::gc_crash_child",
                "--nocapture",
            ])
            .env("MORS_GENERATION_GC_DB", &dbpath)
            .env("MORS_TEST_OWNERSHIP_FAIL", "generation_gc_batch")
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()?;
        assert!(!status.success(), "fault injection unexpectedly succeeded");
        let db = Database::builder().open(&dbpath)?;
        reclaim_unreferenced(&db)?;
        assert!(
            !db.0
                .db
                .iterator(IteratorMode::From(&prefix, Direction::Forward))
                .next()
                .transpose()
                .map_err(io::Error::other)?
                .is_some_and(|(key, _)| key.starts_with(&prefix))
        );
        assert_eq!(
            db.begin_read()?
                .open_table(crate::storage::ROWS)?
                .get("target/0001")?
                .unwrap()
                .value(),
            b"live"
        );
        Ok(())
    }
    use crate::rocks::{ReadableDatabase, ReadableTable};

    fn setup(path: &Path) -> Result<Database> {
        let db = Database::builder().create(path)?;
        let tx = db.begin_write()?;
        let mut catalog = tx.open_table(crate::storage::CATALOG)?;
        for name in ["target", "second"] {
            catalog.insert(name, br#"{"fields":[],"primary":[]}"#.as_slice())?;
        }
        let mut rows = tx.open_table(crate::storage::ROWS)?;
        rows.insert("other/0001", b"other".as_slice())?;
        tx.commit()?;
        Ok(db)
    }
    fn path(name: &str) -> Result<std::path::PathBuf> {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_err(io::Error::other)?
            .as_nanos();
        let root = std::env::temp_dir().join(format!(
            "mors-generation-{name}-{}-{nanos}",
            std::process::id()
        ));
        std::fs::create_dir(&root)?;
        Ok(root)
    }
    fn rows(tx: &ReadTransaction) -> Result<Vec<(String, Vec<u8>)>> {
        tx.open_table(crate::storage::ROWS)?
            .iter()?
            .map(|item| {
                let (key, value) = item?;
                Ok((key.value().to_string(), value.value().to_vec()))
            })
            .collect()
    }
    #[test]
    fn borrowed_generation_sync_failure_preserves_existing_transaction() -> Result<()> {
        const OTHER: TableDefinition<&str, &[u8]> = TableDefinition::new("workspace_other");
        let root = path("borrowed-failure")?;
        let path = root.join("db");
        let db = setup(&path)?;
        let mut tx = db.begin_write()?;
        tx.open_table(OTHER)?
            .insert("before", b"preserved".as_slice())?;
        let mut generation = tx.begin_generation_borrowed("target")?;
        generation.seal(&[Change {
            family: Family::Rows,
            key: "target/0001",
            value: Some(b"orphan"),
        }])?;
        generation.fail_next_seal = true;
        assert!(
            generation
                .seal(&[Change {
                    family: Family::Rows,
                    key: "target/0002",
                    value: Some(b"failed"),
                }])
                .is_err()
        );
        generation.discard();
        assert!(
            tx.open_table(crate::storage::ROWS)?
                .get("target/0001")?
                .is_none()
        );
        tx.commit()?;
        drop(db);
        let db = Database::builder().open(&path)?;
        let read = db.begin_read()?;
        assert_eq!(
            read.open_table(OTHER)?.get("before")?.unwrap().value(),
            b"preserved"
        );
        assert!(
            read.open_table(crate::storage::ROWS)?
                .get("target/0001")?
                .is_none()
        );
        Ok(())
    }

    #[test]
    fn sync_segments_publish_snapshot_ranges_and_later_writes() -> Result<()> {
        let root = path("visibility")?;
        let path = root.join("db");
        let db = setup(&path)?;
        let old = db.begin_read()?;
        let mut generation = crate::storage::begin_empty_generation(&db, "target")?;
        let names: Vec<String> = (0..130).map(|i| format!("target/{i:04}")).collect();
        for chunk in names.chunks(40) {
            let changes: Vec<_> = chunk
                .iter()
                .map(|key| Change {
                    family: Family::Rows,
                    key,
                    value: Some(b"first"),
                })
                .collect();
            let bytes = generation.seal(&changes)?;
            eprintln!("generation_segment_records={} bytes={bytes}", changes.len());
        }
        let changes = [
            Change {
                family: Family::Rows,
                key: "target/0001",
                value: Some(b"replaced"),
            },
            Change {
                family: Family::Rows,
                key: "target/0002",
                value: None,
            },
            Change {
                family: Family::Rows,
                key: "target/0002",
                value: Some(b"last"),
            },
            Change {
                family: Family::Blocks,
                key: "target/0001",
                value: Some(br#"{"end":"target/0003"}"#),
            },
            Change {
                family: Family::Payload,
                key: "target/0001/0",
                value: Some(b"column"),
            },
        ];
        eprintln!(
            "generation_segment_records={} bytes={}",
            changes.len(),
            generation.seal(&changes)?
        );
        assert_eq!(
            generation.get(Family::Rows, "target/0001")?.as_deref(),
            Some(b"replaced".as_slice())
        );
        assert_eq!(
            generation.get(Family::Rows, "target/0002")?.as_deref(),
            Some(b"last".as_slice())
        );
        let forward = generation
            .range(Family::Rows, "target/0000", "target/0130", false)
            .collect::<Result<Vec<_>>>()?;
        let backward = generation
            .range(Family::Rows, "target/0000", "target/0130", true)
            .collect::<Result<Vec<_>>>()?;
        assert_eq!(forward.len(), 130);
        assert_eq!(
            forward.iter().rev().collect::<Vec<_>>(),
            backward.iter().collect::<Vec<_>>()
        );
        let during = db.begin_read()?;
        assert_eq!(rows(&during)?.len(), 1);
        generation.publish()?;
        assert_eq!(rows(&old)?.len(), 1);
        assert_eq!(rows(&during)?.len(), 1);
        let published = db.begin_read()?;
        let all = rows(&published)?;
        assert_eq!(all.len(), 131);
        assert_eq!(all[0].0, "other/0001");
        assert_eq!(all[2], ("target/0001".to_owned(), b"replaced".to_vec()));
        assert_eq!(
            published
                .open_table(columns::PAYLOAD)?
                .get("target/0001/0")?
                .unwrap()
                .value(),
            b"column"
        );
        let aborted = db.begin_write()?;
        aborted
            .open_table(crate::storage::ROWS)?
            .insert("target/0001", b"aborted".as_slice())?;
        assert!(
            aborted
                .open_table(columns::BLOCKS)?
                .get("target/0001")?
                .is_none()
        );
        aborted.abort()?;
        let after_abort = db.begin_read()?;
        assert_eq!(
            after_abort
                .open_table(crate::storage::ROWS)?
                .get("target/0001")?
                .unwrap()
                .value(),
            b"replaced"
        );
        assert!(
            after_abort
                .open_table(columns::BLOCKS)?
                .get("target/0001")?
                .is_some()
        );
        drop(after_abort);
        let writer = db.begin_write()?;
        writer
            .open_table(crate::storage::ROWS)?
            .insert("target/0001", b"changed".as_slice())?;
        assert!(
            writer
                .open_table(columns::BLOCKS)?
                .get("target/0001")?
                .is_none()
        );
        assert!(
            writer
                .open_table(columns::PAYLOAD)?
                .get("target/0001/0")?
                .is_none()
        );
        writer
            .open_table(crate::storage::ROWS)?
            .remove("target/0002")?;
        writer.commit()?;
        assert!(
            published
                .open_table(columns::BLOCKS)?
                .get("target/0001")?
                .is_some()
        );
        let current = db.begin_read()?;
        assert_eq!(
            current
                .open_table(crate::storage::ROWS)?
                .get("target/0001")?
                .unwrap()
                .value(),
            b"changed"
        );
        assert!(
            current
                .open_table(crate::storage::ROWS)?
                .get("target/0002")?
                .is_none()
        );
        drop(current);
        drop(published);
        drop(during);
        drop(old);
        drop(db);
        let db = Database::builder().open(&path)?;
        let reopened = db.begin_read()?;
        assert_eq!(rows(&reopened)?.len(), 130);
        assert_eq!(
            reopened
                .open_table(crate::storage::ROWS)?
                .get("target/0001")?
                .unwrap()
                .value(),
            b"changed"
        );
        drop(reopened);
        drop(db);
        std::fs::remove_dir_all(root)?;
        Ok(())
    }
    #[test]
    fn rejected_batch_abort_and_retry_are_isolated() -> Result<()> {
        let root = path("failure")?;
        let path = root.join("db");
        let db = setup(&path)?;
        let mut generation = crate::storage::begin_empty_generation(&db, "target")?;
        let large = vec![1; SEGMENT_LIMIT];
        assert!(
            generation
                .seal(&[
                    Change {
                        family: Family::Rows,
                        key: "target/0001",
                        value: Some(b"prefix")
                    },
                    Change {
                        family: Family::Rows,
                        key: "target/0002",
                        value: Some(&large)
                    },
                ])
                .is_err()
        );
        assert!(
            generation
                .seal(&[Change {
                    family: Family::Rows,
                    key: "other/0001",
                    value: Some(b"bad")
                }])
                .is_err()
        );
        assert_eq!(generation.get(Family::Rows, "target/0001")?, None);
        generation.seal(&[Change {
            family: Family::Rows,
            key: "target/0001",
            value: Some(b"orphan"),
        }])?;
        generation.fail_next_seal = true;
        assert!(
            generation
                .seal(&[Change {
                    family: Family::Rows,
                    key: "target/0002",
                    value: Some(b"failed")
                }])
                .is_err()
        );
        assert!(generation.publish().is_err());
        let mut retry = crate::storage::begin_empty_generation(&db, "target")?;
        assert_eq!(retry.get(Family::Rows, "target/0001")?, None);
        retry.seal(&[Change {
            family: Family::Rows,
            key: "target/0001",
            value: Some(b"retry"),
        }])?;
        retry.publish()?;
        let read = db.begin_read()?;
        assert_eq!(
            read.open_table(crate::storage::ROWS)?
                .get("target/0001")?
                .unwrap()
                .value(),
            b"retry"
        );
        drop(read);
        drop(db);
        let db = Database::builder().open(&path)?;
        assert!(crate::storage::begin_empty_generation(&db, "target").is_err());
        let read = db.begin_read()?;
        assert_eq!(
            read.open_table(crate::storage::ROWS)?
                .get("target/0001")?
                .unwrap()
                .value(),
            b"retry"
        );
        drop(read);
        drop(db);
        std::fs::remove_dir_all(root)?;
        Ok(())
    }

    #[test]
    fn multiple_generations_and_recreated_empty_scope() -> Result<()> {
        let root = path("multiple")?;
        let db = setup(&root.join("db"))?;
        let mut first = crate::storage::begin_empty_generation(&db, "target")?;
        first.seal(&[Change {
            family: Family::Rows,
            key: "target/0001",
            value: Some(b"old"),
        }])?;
        first.publish()?;
        let old = db.begin_read()?;
        let mut second = crate::storage::begin_empty_generation(&db, "second")?;
        second.seal(&[Change {
            family: Family::Rows,
            key: "second/0001",
            value: Some(b"second"),
        }])?;
        second.publish()?;
        let both = db.begin_read()?;
        let table = both.open_table(crate::storage::ROWS)?;
        let forward = table
            .iter()?
            .map(|item| item.map(|(key, _)| key.value().to_owned()))
            .collect::<Result<Vec<_>>>()?;
        let reverse = table
            .iter()?
            .rev()
            .map(|item| item.map(|(key, _)| key.value().to_owned()))
            .collect::<Result<Vec<_>>>()?;
        assert_eq!(forward, ["other/0001", "second/0001", "target/0001"]);
        assert_eq!(
            forward.iter().rev().collect::<Vec<_>>(),
            reverse.iter().collect::<Vec<_>>()
        );
        let deleting = db.begin_write()?;
        deleting
            .open_table(crate::storage::ROWS)?
            .retain_in("target/".."target0", |_, _| false)?;
        deleting.commit()?;
        let mut recreated = crate::storage::begin_empty_generation(&db, "target")?;
        assert_eq!(recreated.get(Family::Rows, "target/0001")?, None);
        recreated.seal(&[Change {
            family: Family::Rows,
            key: "target/0001",
            value: Some(b"new"),
        }])?;
        assert_eq!(
            recreated.get(Family::Rows, "target/0001")?.as_deref(),
            Some(b"new".as_slice())
        );
        recreated.publish()?;
        let current = db.begin_read()?;
        assert_eq!(
            current
                .open_table(crate::storage::ROWS)?
                .get("target/0001")?
                .unwrap()
                .value(),
            b"new"
        );
        assert_eq!(
            old.open_table(crate::storage::ROWS)?
                .get("target/0001")?
                .unwrap()
                .value(),
            b"old"
        );
        assert_eq!(
            both.open_table(crate::storage::ROWS)?
                .get("target/0001")?
                .unwrap()
                .value(),
            b"old"
        );
        drop(current);
        drop(both);
        drop(old);
        drop(db);
        std::fs::remove_dir_all(root)?;
        Ok(())
    }

    #[test]
    fn corrupt_reference_and_counter_are_rejected() -> Result<()> {
        let root = path("format")?;
        let db = setup(&root.join("db"))?;
        let mut generation = crate::storage::begin_empty_generation(&db, "target")?;
        generation.seal(&[Change {
            family: Family::Rows,
            key: "target/0001",
            value: Some(b"data"),
        }])?;
        generation.publish()?;
        let before_corruption = db.begin_read()?;
        db.0.db
            .put(NEXT, 1u64.to_be_bytes())
            .map_err(io::Error::other)?;
        assert!(crate::storage::begin_empty_generation(&db, "second").is_err());
        db.0.db
            .put(reference_key(b"target"), b"bad")
            .map_err(io::Error::other)?;
        let writer = db.begin_write()?;
        assert!(crate::storage::generation_candidate(&writer, "target").is_err());
        drop(writer);
        let damaged = db.begin_read()?;
        assert!(
            damaged
                .open_table(crate::storage::ROWS)?
                .get("target/0001")
                .is_err()
        );
        assert!(
            damaged
                .open_table(crate::storage::ROWS)?
                .iter()?
                .next()
                .unwrap()
                .is_err()
        );
        assert_eq!(
            before_corruption
                .open_table(crate::storage::ROWS)?
                .get("target/0001")?
                .unwrap()
                .value(),
            b"data"
        );
        drop(damaged);
        drop(before_corruption);
        drop(db);
        std::fs::remove_dir_all(root)?;
        Ok(())
    }

    #[test]
    #[ignore = "subprocess fixture for the parent fault-injection test"]
    fn crash_child() -> Result<()> {
        use std::io::Write;
        let path =
            std::env::var_os("MORS_GENERATION_CRASH_DB").expect("missing parent test fixture");
        let db = Database::builder().open(path)?;
        let mut generation = crate::storage::begin_empty_generation(&db, "target")?;
        generation.seal(&[
            Change {
                family: Family::Rows,
                key: "target/0001",
                value: Some(b"sealed"),
            },
            Change {
                family: Family::Payload,
                key: "target/0001/0",
                value: Some(b"payload"),
            },
            Change {
                family: Family::Blocks,
                key: "target/0001",
                value: Some(b"header"),
            },
        ])?;
        if std::env::var_os("MORS_GENERATION_CRASH_PUBLISHED").is_some() {
            generation.publish()?;
        }
        println!("MORS_GENERATION_READY");
        std::io::stdout().flush()?;
        loop {
            std::thread::park();
        }
    }

    #[test]
    fn process_kill_before_and_after_publish() -> Result<()> {
        use std::{
            io::BufRead,
            process::{Command, Stdio},
        };
        let root = path("crash")?;
        let path = root.join("db");
        drop(setup(&path)?);
        for published in [false, true] {
            let mut command = Command::new(std::env::current_exe()?);
            command
                .args([
                    "--ignored",
                    "--exact",
                    "rocks::generation::tests::crash_child",
                    "--nocapture",
                ])
                .env("MORS_GENERATION_CRASH_DB", &path)
                .stdout(Stdio::piped());
            if published {
                command.env("MORS_GENERATION_CRASH_PUBLISHED", "1");
            }
            let mut child = command.spawn()?;
            let stdout = child
                .stdout
                .take()
                .ok_or_else(|| io::Error::other("missing child stdout"))?;
            let mut ready = false;
            for line in std::io::BufReader::new(stdout).lines() {
                if line?.contains("MORS_GENERATION_READY") {
                    ready = true;
                    break;
                }
            }
            if !ready {
                let _ = child.kill();
                let _ = child.wait();
                return Err(io::Error::other("child did not seal"));
            }
            child.kill()?;
            assert!(!child.wait()?.success());
            let db = Database::builder().open(&path)?;
            let read = db.begin_read()?;
            let value = read
                .open_table(crate::storage::ROWS)?
                .get("target/0001")?
                .map(|v| v.value().to_vec());
            assert_eq!(
                value.as_deref(),
                if published {
                    Some(b"sealed".as_slice())
                } else {
                    None
                }
            );
            let source = Source::Read(&read);
            for (family, key, expected) in [
                (Family::Payload, "target/0001/0", b"payload".as_slice()),
                (Family::Blocks, "target/0001", b"header".as_slice()),
            ] {
                let value = source.get(&family.key(key))?;
                assert_eq!(value.as_deref(), published.then_some(expected));
            }
        }
        std::fs::remove_dir_all(root)?;
        Ok(())
    }

    #[test]
    fn sql_engine_reads_and_updates_published_real_rows() -> Result<()> {
        use crate::engine::{Cell, Engine};
        let root = path("sql")?;
        let engine = Engine::open(&root).unwrap();
        let mut session = engine.session();
        session
            .execute(
                "CREATE TABLE items(id INT PRIMARY KEY, value INT)",
                &[],
                false,
            )
            .unwrap();
        drop(session);
        drop(engine);
        let db = Database::builder().open(root.join("mors.rocks"))?;
        let read = db.begin_read()?;
        let catalog = read.open_table(crate::storage::CATALOG)?;
        let name = catalog
            .iter()?
            .map(|item| item.map(|(key, _)| key.value().to_owned()))
            .collect::<Result<Vec<_>>>()?
            .into_iter()
            .find(|name| name.ends_with(".items"))
            .ok_or_else(|| io::Error::other("SQL table missing from catalog"))?;
        drop(catalog);
        drop(read);
        let mut generation = crate::storage::begin_empty_generation(&db, &name)?;
        let keys: Vec<_> = (1..=64)
            .map(|id| crate::storage::row_key(&name, id))
            .collect();
        let values: Vec<_> = (1..=64)
            .map(|id| {
                serde_json::to_vec(&vec![Cell::Int(id), Cell::Int(id * 10)])
                    .map_err(io::Error::other)
            })
            .collect::<Result<_>>()?;
        let changes: Vec<_> = keys
            .iter()
            .zip(&values)
            .map(|(key, value)| Change {
                family: Family::Rows,
                key,
                value: Some(value),
            })
            .collect();
        eprintln!(
            "generation_sql_segment_records={} bytes={}",
            changes.len(),
            generation.seal(&changes)?
        );
        generation.publish()?;
        let tx = db.begin_write()?;
        let schema = tx
            .open_table(crate::storage::CATALOG)?
            .get(name.as_str())?
            .unwrap()
            .value()
            .to_vec();
        let schema = serde_json::from_slice(&schema).map_err(io::Error::other)?;
        let prefixes = keys
            .iter()
            .filter_map(|key| columns::bucket(key).map(str::to_owned))
            .collect();
        let mut pending = crate::storage::column_blocks::Pending::default();
        let cancel = std::sync::atomic::AtomicBool::new(false);
        pending
            .add(&tx, schema, prefixes, &cancel)
            .map_err(|error| io::Error::other(error.message))?;
        pending
            .flush(&tx, &cancel)
            .map_err(|error| io::Error::other(error.message))?;
        assert!(
            tx.open_table(columns::BLOCKS)?
                .iter()?
                .next()
                .transpose()?
                .is_some()
        );
        assert!(
            tx.open_table(columns::PAYLOAD)?
                .iter()?
                .next()
                .transpose()?
                .is_some()
        );
        tx.commit()?;
        assert_eq!(
            db.begin_read()?
                .snapshot
                .get(b"\0rows_v1")
                .map_err(io::Error::other)?
                .as_deref(),
            Some(LAYOUT)
        );
        drop(db);
        let engine = Engine::open(&root).unwrap();
        let mut session = engine.session();
        // The generation above publishes rows_v1. SQL reads the column engine,
        // so the same 64 values are inserted there before the totals are checked.
        let values = (1..=64)
            .map(|id| format!("({id},{})", id * 10))
            .collect::<Vec<_>>()
            .join(",");
        session
            .execute(&format!("INSERT INTO items VALUES {values}"), &[], false)
            .unwrap();
        assert_eq!(
            session
                .execute("SELECT COUNT(*),SUM(value) FROM items", &[], false)
                .unwrap()
                .rows,
            vec![vec![Cell::Int(64), Cell::Int(20800)]]
        );
        session
            .execute("UPDATE items SET value=11 WHERE id=1", &[], false)
            .unwrap();
        session
            .execute("DELETE FROM items WHERE id=2", &[], false)
            .unwrap();
        session
            .execute("INSERT INTO items VALUES (65,650)", &[], false)
            .unwrap();
        assert_eq!(
            session
                .execute("SELECT COUNT(*),SUM(value) FROM items", &[], false)
                .unwrap()
                .rows,
            vec![vec![Cell::Int(64), Cell::Int(21431)]]
        );
        drop(session);
        drop(engine);
        let engine = Engine::open(&root).unwrap();
        let mut session = engine.session();
        assert_eq!(
            session
                .execute("SELECT COUNT(*),SUM(value) FROM items", &[], false)
                .unwrap()
                .rows,
            vec![vec![Cell::Int(64), Cell::Int(21431)]]
        );
        session.execute("DROP TABLE items", &[], false).unwrap();
        session
            .execute(
                "CREATE TABLE items(id INT PRIMARY KEY, value INT)",
                &[],
                false,
            )
            .unwrap();
        session
            .execute("INSERT INTO items VALUES(7,70)", &[], false)
            .unwrap();
        assert_eq!(
            session
                .execute("SELECT id,value FROM items", &[], false)
                .unwrap()
                .rows,
            vec![vec![Cell::Int(7), Cell::Int(70)]]
        );
        drop(session);
        drop(engine);
        std::fs::remove_dir_all(root)?;
        Ok(())
    }

    #[test]
    fn admission_rejects_ineligible_sql_and_incoming_foreign_keys() -> Result<()> {
        use crate::engine::Engine;
        let root = path("admission")?;
        let engine = Engine::open(&root).unwrap();
        let mut session = engine.session();
        for sql in [
            "CREATE TABLE plain(id INT PRIMARY KEY)",
            "CREATE TABLE indexed(id INT PRIMARY KEY, v INT, UNIQUE KEY uk(v))",
            "CREATE TABLE numbered(id INT PRIMARY KEY AUTO_INCREMENT)",
            "CREATE TABLE nonempty(id INT PRIMARY KEY)",
            "INSERT INTO nonempty VALUES (1)",
        ] {
            session.execute(sql, &[], false).unwrap();
        }
        drop(session);
        drop(engine);
        let db = Database::builder().open(root.join("mors.rocks"))?;
        let read = db.begin_read()?;
        let names = read
            .open_table(crate::storage::CATALOG)?
            .iter()?
            .map(|item| item.map(|(key, _)| key.value().to_owned()))
            .collect::<Result<Vec<_>>>()?;
        drop(read);
        let name = |suffix: &str| {
            names
                .iter()
                .find(|name| name.ends_with(&format!(".{suffix}")))
                .unwrap()
                .as_str()
        };
        // UNIQUE KEY and AUTO_INCREMENT stay on the SQL schema, so those
        // tables are not generation candidates. Column rows are not in
        // rows_v1; do not install a generation over the nonempty table.
        let writer = db.begin_write()?;
        assert!(crate::storage::generation_candidate(
            &writer,
            name("plain")
        )?);
        assert!(!crate::storage::generation_candidate(
            &writer,
            name("indexed")
        )?);
        assert!(!crate::storage::generation_candidate(
            &writer,
            name("numbered")
        )?);
        assert!(crate::storage::generation_candidate(
            &writer,
            name("nonempty")
        )?);
        drop(writer);
        drop(crate::storage::begin_empty_generation(&db, name("plain"))?);
        drop(db);
        let engine = Engine::open(&root).unwrap();
        let mut session = engine.session();
        session.execute("CREATE TABLE child(id INT PRIMARY KEY, parent INT, FOREIGN KEY(parent) REFERENCES plain(id))", &[], false).unwrap();
        drop(session);
        drop(engine);
        let db = Database::builder().open(root.join("mors.rocks"))?;
        assert!(crate::storage::begin_empty_generation(&db, name("plain")).is_err());
        drop(db);
        std::fs::remove_dir_all(root)?;
        Ok(())
    }
}
