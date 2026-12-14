//! Bounded transaction-private column mutations.
use std::{io, mem::size_of};

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum BufferError {
    InvalidBudget,
    InvalidKey,
    Full,
    SequenceExhausted,
    InvalidSavepoint,
    StagePending,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Mutation {
    pub(crate) row_id: u64,
    /// Encoded SQL primary key, or empty for a table without a primary key.
    pub(crate) sort_key: Box<[u8]>,
    /// None represents a tombstone, not an absent working-set entry.
    pub(crate) value: Option<Box<[u8]>>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct StagedRow {
    pub(crate) sequence: u64,
    /// Committed version observed before the first mutation; None denotes a new row.
    pub(crate) expected: Option<u64>,
    pub(crate) mutation: Mutation,
}

/// One buffer belongs to one table within one transaction.
/// Counts the row and index arrays and owned key/value bytes. Callers must separately
/// budget allocator bookkeeping, encoder scratch space, and external buffers.
pub(crate) struct WriteBuffer {
    pub(crate) rows: Vec<StagedRow>,
    by_id: Vec<usize>,
    by_key: Vec<usize>,
    has_primary_key: bool,
    pub(crate) byte_limit: usize,
    pub(crate) row_limit: usize,
    bytes: usize,
    next_sequence: u64,
}

impl WriteBuffer {
    pub(crate) fn new(
        has_primary_key: bool,
        row_limit: usize,
        byte_limit: usize,
    ) -> Result<Self, BufferError> {
        let array_bytes = row_limit
            .checked_mul(size_of::<StagedRow>() + 2 * size_of::<usize>())
            .ok_or(BufferError::InvalidBudget)?;
        if row_limit == 0 || array_bytes > byte_limit {
            return Err(BufferError::InvalidBudget);
        }
        let mut rows = Vec::new();
        rows.try_reserve_exact(row_limit)
            .map_err(|_| BufferError::InvalidBudget)?;
        let mut by_id = Vec::<usize>::new();
        let mut by_key = Vec::<usize>::new();
        by_id
            .try_reserve_exact(row_limit)
            .map_err(|_| BufferError::InvalidBudget)?;
        by_key
            .try_reserve_exact(row_limit)
            .map_err(|_| BufferError::InvalidBudget)?;
        let bytes = rows
            .capacity()
            .checked_mul(size_of::<StagedRow>())
            .and_then(|n| {
                by_id
                    .capacity()
                    .checked_mul(size_of::<usize>())
                    .and_then(|b| n.checked_add(b))
            })
            .and_then(|n| {
                by_key
                    .capacity()
                    .checked_mul(size_of::<usize>())
                    .and_then(|b| n.checked_add(b))
            })
            .ok_or(BufferError::InvalidBudget)?;
        if bytes > byte_limit {
            return Err(BufferError::InvalidBudget);
        }
        Ok(Self {
            rows,
            by_id,
            by_key,
            has_primary_key,
            byte_limit,
            row_limit,
            bytes,
            next_sequence: 0,
        })
    }

    #[cfg(test)]
    pub(crate) fn bytes(&self) -> usize {
        self.bytes
    }
    pub(crate) fn len(&self) -> usize {
        self.rows.len()
    }

    /// The checkpoint belongs to the surrounding transaction. Its owner must
    /// also roll back durable fragment references and all other write domains.
    pub(crate) fn savepoint(&self) -> u64 {
        self.next_sequence
    }

    #[cfg(test)]
    pub(crate) fn push(&mut self, mutation: Mutation) -> Result<u64, (BufferError, Mutation)> {
        self.push_with_expected(mutation, None)
    }

    pub(crate) fn push_with_expected(
        &mut self,
        mutation: Mutation,
        expected: Option<u64>,
    ) -> Result<u64, (BufferError, Mutation)> {
        if expected == Some(0) {
            return Err((BufferError::InvalidKey, mutation));
        }
        if !self.has_primary_key && !mutation.sort_key.is_empty() {
            return Err((BufferError::InvalidKey, mutation));
        }
        let Some(next) = self.next_sequence.checked_add(1) else {
            return Err((BufferError::SequenceExhausted, mutation));
        };
        let additional = mutation
            .sort_key
            .len()
            .checked_add(mutation.value.as_ref().map_or(0, |value| value.len()));
        let Some(bytes) = additional.and_then(|additional| self.bytes.checked_add(additional))
        else {
            return Err((BufferError::Full, mutation));
        };
        if self.rows.len() == self.row_limit || bytes > self.byte_limit {
            return Err((BufferError::Full, mutation));
        }
        let sequence = self.next_sequence;
        self.next_sequence = next;
        self.bytes = bytes;
        self.rows.push(StagedRow {
            sequence,
            expected,
            mutation,
        });
        self.index_last();
        Ok(sequence)
    }

    fn index_last(&mut self) {
        let index = self.rows.len() - 1;
        let row = &self.rows[index];
        let id_pos = self.by_id.partition_point(|&i| {
            (self.rows[i].mutation.row_id, self.rows[i].sequence)
                < (row.mutation.row_id, row.sequence)
        });
        self.by_id.insert(id_pos, index);
        let key_pos = self.by_key.partition_point(|&i| {
            (&self.rows[i].mutation.sort_key, self.rows[i].sequence)
                < (&row.mutation.sort_key, row.sequence)
        });
        self.by_key.insert(key_pos, index);
    }

    fn rebuild_index(&mut self) {
        self.by_id.clear();
        self.by_key.clear();
        self.by_id.extend(0..self.rows.len());
        self.by_key.extend(0..self.rows.len());
        self.by_id
            .sort_unstable_by_key(|&i| (self.rows[i].mutation.row_id, self.rows[i].sequence));
        self.by_key.sort_unstable_by(|&a, &b| {
            self.rows[a]
                .mutation
                .sort_key
                .cmp(&self.rows[b].mutation.sort_key)
                .then(self.rows[a].sequence.cmp(&self.rows[b].sequence))
        });
    }

    fn base_bytes(&self) -> usize {
        self.rows.capacity() * size_of::<StagedRow>()
            + (self.by_id.capacity() + self.by_key.capacity()) * size_of::<usize>()
    }

    pub(crate) fn fragment_encoded_len(&self) -> usize {
        self.bytes - self.base_bytes() + FRAGMENT_HEADER + FRAGMENT_ROW * self.rows.len()
    }

    pub(crate) fn fragment_bounds(&self) -> Option<([&[u8]; 2], [u64; 2])> {
        let [first_key, last_key] = [*self.by_key.first()?, *self.by_key.last()?];
        let [first_id, last_id] = [*self.by_id.first()?, *self.by_id.last()?];
        Some((
            [first_key, last_key].map(|i| self.rows[i].mutation.sort_key.as_ref()),
            [first_id, last_id].map(|i| self.rows[i].mutation.row_id),
        ))
    }

    /// The most recent private mutation for a row, including a tombstone.
    /// Persisted fragments must also be consulted by the transaction owner.
    pub(crate) fn get(&self, row_id: u64) -> Option<&StagedRow> {
        let end = self
            .by_id
            .partition_point(|&i| self.rows[i].mutation.row_id <= row_id);
        end.checked_sub(1)
            .map(|i| &self.rows[self.by_id[i]])
            .filter(|r| r.mutation.row_id == row_id)
    }

    pub(crate) fn by_row_id(&self, row_id: u64) -> impl Iterator<Item = &StagedRow> {
        let start = if self.get(row_id).is_some() {
            self.by_id
                .partition_point(|&i| self.rows[i].mutation.row_id < row_id)
        } else {
            self.by_id.len()
        };
        self.by_id[start..]
            .iter()
            .map(|&i| &self.rows[i])
            .take_while(move |r| r.mutation.row_id == row_id)
    }

    pub(crate) fn by_sort_key<'a>(
        &'a self,
        key: &'a [u8],
    ) -> impl Iterator<Item = &'a StagedRow> + 'a {
        let start = self
            .by_key
            .partition_point(|&i| self.rows[i].mutation.sort_key.as_ref() < key);
        self.by_key[start..]
            .iter()
            .map(|&i| &self.rows[i])
            .take_while(move |r| r.mutation.sort_key.as_ref() == key)
    }

    /// Drop staged rows whose sort key fails `keep`, then rebuild the indexes.
    pub(crate) fn retain_sort_keys(&mut self, mut keep: impl FnMut(&[u8]) -> bool) {
        let before = self.rows.len();
        self.rows.retain(|row| keep(row.mutation.sort_key.as_ref()));
        if self.rows.len() == before {
            return;
        }
        self.rebuild_index();
        self.bytes = self.base_bytes()
            + self
                .rows
                .iter()
                .map(|row| {
                    row.mutation.sort_key.len() + row.mutation.value.as_ref().map_or(0, |v| v.len())
                })
                .sum::<usize>();
    }

    pub(crate) fn rollback(&mut self, savepoint: u64) -> Result<(), BufferError> {
        if savepoint > self.next_sequence {
            return Err(BufferError::InvalidSavepoint);
        }
        self.rows.retain(|row| row.sequence < savepoint);
        self.rebuild_index();
        self.bytes = self.base_bytes()
            + self
                .rows
                .iter()
                .map(|row| {
                    row.mutation.sort_key.len() + row.mutation.value.as_ref().map_or(0, |v| v.len())
                })
                .sum::<usize>();
        // Never reuse a sequence: surviving external fragments may contain it.
        Ok(())
    }

    /// The sink must durably accept the whole batch or return an error. If its
    /// outcome is unknown, it must resolve the same fragment identity before
    /// this buffer is retried. Rows remain available on every error.
    pub(crate) fn flush<E>(
        &mut self,
        sink: impl FnOnce(&[StagedRow]) -> Result<(), E>,
    ) -> Result<(), E> {
        self.rows.sort_unstable_by(|a, b| {
            a.mutation
                .sort_key
                .cmp(&b.mutation.sort_key)
                .then(a.mutation.row_id.cmp(&b.mutation.row_id))
                .then(a.sequence.cmp(&b.sequence))
        });
        self.rebuild_index();
        sink(&self.rows)?;
        self.rows.clear();
        self.by_id.clear();
        self.by_key.clear();
        self.bytes = self.base_bytes();
        Ok(())
    }
}

/// Identifies one immutable v1 private-key record. The upper bound may be
/// reduced by rollback without rewriting the record or reusing its identity.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct FragmentRef {
    pub(crate) tenant: u64,
    pub(crate) table: u64,
    pub(crate) owner: u64,
    pub(crate) generation: u64,
    pub(crate) piece: u32,
    pub(crate) bytes: usize,
    pub(crate) checksum: u32,
    pub(crate) first_sequence: u64,
    pub(crate) end_sequence: u64,
}

impl FragmentRef {
    /// The v1 column logical key; all integer components are big endian.
    pub(crate) fn key(&self) -> Vec<u8> {
        let mut key = Vec::with_capacity(38);
        key.extend_from_slice(&[1, 8]);
        key.extend_from_slice(&self.tenant.to_be_bytes());
        key.extend_from_slice(&self.table.to_be_bytes());
        key.extend_from_slice(&self.owner.to_be_bytes());
        key.extend_from_slice(&self.generation.to_be_bytes());
        key.extend_from_slice(&self.piece.to_be_bytes());
        key
    }
}

pub(crate) fn invalid(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

pub(crate) const FRAGMENT_HEADER: usize = 14;
const FRAGMENT_ROW: usize = 32;

pub(crate) fn encode_fragment(rows: &[StagedRow], max_bytes: usize) -> io::Result<Vec<u8>> {
    let count = u32::try_from(rows.len()).map_err(|_| invalid("too many fragment rows"))?;
    let mut len = FRAGMENT_HEADER;
    for row in rows {
        let key_len = u32::try_from(row.mutation.sort_key.len())
            .map_err(|_| invalid("fragment sort key too long"))?;
        let value_len = row.mutation.value.as_ref().map_or(0, |value| value.len());
        if value_len >= u32::MAX as usize {
            return Err(invalid("fragment value too long"));
        }
        len = len
            .checked_add(FRAGMENT_ROW)
            .and_then(|n| n.checked_add(key_len as usize))
            .and_then(|n| n.checked_add(value_len))
            .ok_or_else(|| invalid("fragment size overflow"))?;
    }
    if len > max_bytes {
        return Err(io::Error::other("fragment exceeds encoding budget"));
    }
    let mut out = Vec::new();
    out.try_reserve_exact(len)
        .map_err(|_| io::Error::other("fragment allocation failed"))?;
    out.extend_from_slice(b"MWRT");
    out.extend_from_slice(&2u16.to_le_bytes());
    out.extend_from_slice(&count.to_le_bytes());
    out.extend_from_slice(&[0; 4]);
    for row in rows {
        out.extend_from_slice(&row.sequence.to_le_bytes());
        out.extend_from_slice(&row.mutation.row_id.to_le_bytes());
        out.extend_from_slice(&row.expected.unwrap_or(0).to_le_bytes());
        out.extend_from_slice(&(row.mutation.sort_key.len() as u32).to_le_bytes());
        let value_len = row
            .mutation
            .value
            .as_ref()
            .map_or(u32::MAX, |v| v.len() as u32);
        out.extend_from_slice(&value_len.to_le_bytes());
        out.extend_from_slice(&row.mutation.sort_key);
        if let Some(value) = &row.mutation.value {
            out.extend_from_slice(value);
        }
    }
    let checksum = crc32fast::hash(&out[FRAGMENT_HEADER..]);
    out[10..14].copy_from_slice(&checksum.to_le_bytes());
    Ok(out)
}

#[derive(Clone, Copy)]
pub(crate) struct StagedRowRef<'a> {
    pub(crate) sequence: u64,
    pub(crate) expected: Option<u64>,
    pub(crate) row_id: u64,
    pub(crate) sort_key: &'a [u8],
    pub(crate) value: Option<&'a [u8]>,
}

impl StagedRow {
    pub(crate) fn as_ref(&self) -> StagedRowRef<'_> {
        StagedRowRef {
            sequence: self.sequence,
            expected: self.expected,
            row_id: self.mutation.row_id,
            sort_key: &self.mutation.sort_key,
            value: self.mutation.value.as_deref(),
        }
    }
}

impl From<StagedRowRef<'_>> for StagedRow {
    fn from(row: StagedRowRef<'_>) -> Self {
        Self {
            sequence: row.sequence,
            expected: row.expected,
            mutation: Mutation {
                row_id: row.row_id,
                sort_key: row.sort_key.into(),
                value: row.value.map(Into::into),
            },
        }
    }
}

#[cfg(test)]
pub(crate) fn visit_fragment(
    bytes: &[u8],
    reference: &FragmentRef,
    mut visit: impl FnMut(StagedRow),
) -> io::Result<()> {
    for row in fragment_rows(bytes, reference)? {
        visit(row);
    }
    Ok(())
}

/// Validate the complete record, including the suffix hidden by rollback,
/// before exposing any row to a reader that may stop at the first match.
pub(crate) fn fragment_rows<'a, T: From<StagedRowRef<'a>>>(
    bytes: &'a [u8],
    reference: &FragmentRef,
) -> io::Result<Vec<T>> {
    if bytes.len() != reference.bytes
        || crc32fast::hash(bytes) != reference.checksum
        || bytes.len() < FRAGMENT_HEADER
        || &bytes[..4] != b"MWRT"
        || u16::from_le_bytes(bytes[4..6].try_into().unwrap()) != 2
        || crc32fast::hash(&bytes[FRAGMENT_HEADER..])
            != u32::from_le_bytes(bytes[10..14].try_into().unwrap())
    {
        return Err(invalid(
            "invalid private fragment header, length or checksum",
        ));
    }
    let count = u32::from_le_bytes(bytes[6..10].try_into().unwrap()) as usize;
    if count > (bytes.len() - FRAGMENT_HEADER) / FRAGMENT_ROW {
        return Err(invalid("invalid private fragment row count"));
    }
    let mut rows = Vec::new();
    rows.try_reserve_exact(count)
        .map_err(|_| io::Error::other("private fragment row allocation failed"))?;
    let mut offset = FRAGMENT_HEADER;
    for _ in 0..count {
        let end = offset
            .checked_add(FRAGMENT_ROW)
            .filter(|&end| end <= bytes.len())
            .ok_or_else(|| invalid("truncated private fragment row"))?;
        let row = &bytes[offset..end];
        let sequence = u64::from_le_bytes(row[..8].try_into().unwrap());
        let row_id = u64::from_le_bytes(row[8..16].try_into().unwrap());
        let expected = u64::from_le_bytes(row[16..24].try_into().unwrap());
        let expected = (expected != 0).then_some(expected);
        let key_len = u32::from_le_bytes(row[24..28].try_into().unwrap()) as usize;
        let value_len = u32::from_le_bytes(row[28..32].try_into().unwrap());
        let key_end = end
            .checked_add(key_len)
            .filter(|&end| end <= bytes.len())
            .ok_or_else(|| invalid("truncated private fragment key"))?;
        let value_end = key_end
            .checked_add(if value_len == u32::MAX {
                0
            } else {
                value_len as usize
            })
            .filter(|&end| end <= bytes.len())
            .ok_or_else(|| invalid("truncated private fragment value"))?;
        if sequence < reference.first_sequence {
            return Err(invalid("private fragment sequence below reference"));
        }
        if sequence < reference.end_sequence {
            rows.push(T::from(StagedRowRef {
                sequence,
                expected,
                row_id,
                sort_key: &bytes[end..key_end],
                value: (value_len != u32::MAX).then_some(&bytes[key_end..value_end]),
            }));
        }
        offset = value_end;
    }
    if offset != bytes.len() {
        return Err(invalid("trailing private fragment data"));
    }
    Ok(rows)
}

/// One table in one transaction. The owner must atomically maintain its other
/// row/index/DDL domains at the same savepoint. Fragment IDs never repeat.
pub(crate) struct PrivateWrites {
    pub(crate) buffer: WriteBuffer,
    pub(crate) fragments: Vec<FragmentRef>,
    /// Fragments made completely invisible by rollback still need cleanup.
    pub(crate) retired_fragments: Vec<FragmentRef>,
    pub(crate) tenant: u64,
    pub(crate) table: u64,
    pub(crate) owner: u64,
    pub(crate) generation: u64,
    pub(crate) next_piece: u32,
    pub(crate) fragment_limit: usize,
    pub(crate) fragment_bytes: usize,
    pub(crate) pending: bool,
}

impl PrivateWrites {
    #[allow(clippy::too_many_arguments)] // Independent identity and budget fields are explicit.
    pub(crate) fn new(
        tenant: u64,
        table: u64,
        owner: u64,
        generation: u64,
        has_primary_key: bool,
        row_limit: usize,
        byte_limit: usize,
        fragment_limit: usize,
        fragment_bytes: usize,
    ) -> io::Result<Self> {
        if fragment_limit == 0 || fragment_bytes < FRAGMENT_HEADER {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "invalid fragment budget",
            ));
        }
        let buffer = WriteBuffer::new(has_primary_key, row_limit, byte_limit).map_err(|_| {
            io::Error::new(io::ErrorKind::InvalidInput, "invalid write buffer budget")
        })?;
        Ok(Self {
            buffer,
            fragments: Vec::new(),
            retired_fragments: Vec::new(),
            tenant,
            table,
            owner,
            generation,
            next_piece: 0,
            fragment_limit,
            fragment_bytes,
            pending: false,
        })
    }
    /// expected must identify the original committed row, never an intermediate private write.
    pub(crate) fn push_with_expected(
        &mut self,
        mutation: Mutation,
        expected: Option<u64>,
    ) -> Result<u64, (BufferError, Mutation)> {
        if self.pending {
            return Err((BufferError::StagePending, mutation));
        }
        self.buffer.push_with_expected(mutation, expected)
    }
    pub(crate) fn savepoint(&self) -> u64 {
        self.buffer.savepoint()
    }
    #[cfg(test)]
    pub(crate) fn fragments(&self) -> &[FragmentRef] {
        &self.fragments
    }
    pub(crate) fn rollback(&mut self, savepoint: u64) -> Result<(), BufferError> {
        if self.pending {
            return Err(BufferError::StagePending);
        }
        self.buffer.rollback(savepoint)?;
        self.fragments.retain_mut(|fragment| {
            fragment.end_sequence = fragment.end_sequence.min(savepoint);
            if fragment.first_sequence < fragment.end_sequence {
                true
            } else {
                self.retired_fragments.push(fragment.clone());
                false
            }
        });
        Ok(())
    }
}

/// Versioned transaction-private row encoding. Fragment checksums cover this payload.
pub(crate) fn encode_row(row: &[crate::types::Cell]) -> io::Result<Vec<u8>> {
    use crate::types::Cell;
    fn length(out: &mut Vec<u8>, len: usize) -> io::Result<()> {
        out.extend_from_slice(
            &u32::try_from(len)
                .map_err(|_| invalid("private row field too large"))?
                .to_le_bytes(),
        );
        Ok(())
    }
    let mut out = Vec::with_capacity(5 + row.len() * 9);
    out.push(1);
    length(&mut out, row.len())?;
    for cell in row {
        match cell {
            Cell::Null => out.push(0),
            Cell::Int(v) | Cell::Time(v) => {
                out.push(if matches!(cell, Cell::Int(_)) { 1 } else { 8 });
                out.extend_from_slice(&v.to_le_bytes());
            }
            Cell::UInt(v) => {
                out.push(2);
                out.extend_from_slice(&v.to_le_bytes());
            }
            Cell::Float(v) => {
                out.push(3);
                out.extend_from_slice(&v.to_le_bytes());
            }
            Cell::Decimal(v)
            | Cell::Date(v)
            | Cell::DateTime(v)
            | Cell::Timestamp(v)
            | Cell::Json(v)
            | Cell::Text(v) => {
                out.push(match cell {
                    Cell::Decimal(_) => 4,
                    Cell::Date(_) => 5,
                    Cell::DateTime(_) => 6,
                    Cell::Timestamp(_) => 7,
                    Cell::Json(_) => 9,
                    _ => 10,
                });
                length(&mut out, v.len())?;
                out.extend_from_slice(v.as_bytes());
            }
            Cell::Binary(v) => {
                out.push(11);
                length(&mut out, v.len())?;
                out.extend_from_slice(v);
            }
            Cell::Vector(v) => {
                out.push(12);
                length(&mut out, v.len())?;
                for n in v {
                    out.extend_from_slice(&n.to_le_bytes());
                }
            }
            Cell::Vector64(v) => {
                out.push(13);
                length(&mut out, v.len())?;
                for n in v {
                    out.extend_from_slice(&n.to_le_bytes());
                }
            }
        }
    }
    Ok(out)
}

pub(crate) fn decode_row(data: &[u8]) -> io::Result<crate::types::Row> {
    use crate::types::Cell;
    struct Reader<'a>(&'a [u8]);
    impl<'a> Reader<'a> {
        fn take(&mut self, n: usize) -> io::Result<&'a [u8]> {
            if n > self.0.len() {
                return Err(invalid("truncated private row"));
            }
            let (head, tail) = self.0.split_at(n);
            self.0 = tail;
            Ok(head)
        }
        fn byte(&mut self) -> io::Result<u8> {
            Ok(self.take(1)?[0])
        }
        fn count(&mut self) -> io::Result<usize> {
            Ok(u32::from_le_bytes(self.take(4)?.try_into().unwrap()) as usize)
        }
        fn word(&mut self) -> io::Result<u64> {
            Ok(u64::from_le_bytes(self.take(8)?.try_into().unwrap()))
        }
        fn bytes(&mut self) -> io::Result<&'a [u8]> {
            let n = self.count()?;
            self.take(n)
        }
    }
    let mut r = Reader(data);
    if r.byte()? != 1 {
        return Err(invalid("invalid private row version"));
    }
    let count = r.count()?;
    if count > r.0.len() {
        return Err(invalid("invalid private row cell count"));
    }
    let mut cells = Vec::new();
    cells
        .try_reserve_exact(count)
        .map_err(|_| invalid("private row allocation failed"))?;
    for _ in 0..count {
        let tag = r.byte()?;
        cells.push(match tag {
            0 => Cell::Null,
            1 => Cell::Int(r.word()? as i64),
            2 => Cell::UInt(r.word()?),
            3 => Cell::Float(f64::from_bits(r.word()?)),
            8 => Cell::Time(r.word()? as i64),
            4..=7 | 9 | 10 => {
                let s = std::str::from_utf8(r.bytes()?)
                    .map_err(|_| invalid("invalid private row string"))?
                    .to_owned();
                match tag {
                    4 => Cell::Decimal(s),
                    5 => Cell::Date(s),
                    6 => Cell::DateTime(s),
                    7 => Cell::Timestamp(s),
                    9 => Cell::Json(s),
                    _ => Cell::Text(s),
                }
            }
            11 => Cell::Binary(r.bytes()?.to_vec()),
            12 | 13 => {
                let count = r.count()?;
                let width = if tag == 12 { 4 } else { 8 };
                let bytes = r.take(
                    count
                        .checked_mul(width)
                        .ok_or_else(|| invalid("private vector overflow"))?,
                )?;
                if tag == 12 {
                    Cell::Vector(
                        bytes
                            .chunks_exact(4)
                            .map(|n| f32::from_le_bytes(n.try_into().unwrap()))
                            .collect(),
                    )
                } else {
                    Cell::Vector64(
                        bytes
                            .chunks_exact(8)
                            .map(|n| f64::from_le_bytes(n.try_into().unwrap()))
                            .collect(),
                    )
                }
            }
            _ => return Err(invalid("unknown private row cell type")),
        });
    }
    if !r.0.is_empty() {
        return Err(invalid("trailing private row data"));
    }
    Ok(cells)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::Cell;

    #[test]
    fn fragment_bounds_use_both_orders_across_rollback_and_flush() {
        let mut buffer = WriteBuffer::new(true, 4, 4096).unwrap();
        assert_eq!(buffer.fragment_bounds(), None);
        let row = |row_id, key: &[u8]| Mutation {
            row_id,
            sort_key: key.into(),
            value: None,
        };
        buffer.push(row(7, b"b")).unwrap();
        buffer.push(row(3, b"c")).unwrap();
        let mark = buffer.savepoint();
        buffer.push(row(8, b"a")).unwrap();
        buffer.push(row(1, b"c")).unwrap();
        assert_eq!(buffer.fragment_bounds(), Some(([&b"a"[..], b"c"], [1, 8])));
        assert!(buffer.flush(|_| Err::<(), _>(())).is_err());
        assert_eq!(buffer.fragment_bounds(), Some(([&b"a"[..], b"c"], [1, 8])));
        buffer.rollback(mark).unwrap();
        assert_eq!(buffer.fragment_bounds(), Some(([&b"b"[..], b"c"], [3, 7])));
        buffer.flush(|_| Ok::<(), ()>(())).unwrap();
        assert_eq!(buffer.fragment_bounds(), None);
    }

    #[test]
    fn row_codec_roundtrip_and_rejects_corruption() {
        let row = vec![
            Cell::Null,
            Cell::Int(i64::MIN),
            Cell::UInt(u64::MAX),
            Cell::Float(-1.5),
            Cell::Decimal("-1.25".into()),
            Cell::Date("2026-01-01".into()),
            Cell::DateTime("2026-01-01 01:02:03".into()),
            Cell::Timestamp("2026-01-01 01:02:03".into()),
            Cell::Time(-42),
            Cell::Json("{\"x\":1}".into()),
            Cell::Text("世界".into()),
            Cell::Binary(vec![0, 255]),
            Cell::Vector(vec![1.0, -2.5]),
            Cell::Vector64(vec![3.0, -4.5]),
        ];
        let encoded = encode_row(&row).unwrap();
        assert_eq!(decode_row(&encoded).unwrap(), row);
        for end in 0..encoded.len() {
            assert!(decode_row(&encoded[..end]).is_err(), "truncation {end}");
        }
        let mut bad = encoded.clone();
        bad[0] = 2;
        assert!(decode_row(&bad).is_err());
        let mut bad = encoded.clone();
        bad[5] = 255;
        assert!(decode_row(&bad).is_err());
        let mut bad = encoded.clone();
        bad.push(0);
        assert!(decode_row(&bad).is_err());
        assert!(decode_row(&[1, 1, 0, 0, 0, 10, 1, 0, 0, 0, 255]).is_err());
        assert!(decode_row(&[1, 1, 0, 0, 0, 12, 255, 255, 255, 255]).is_err());
    }

    #[test]
    fn index_tracks_overwrites_rollback_failed_flush_and_budget() {
        let base = 4 * (size_of::<StagedRow>() + 2 * size_of::<usize>());
        assert!(matches!(
            WriteBuffer::new(true, 4, base - 1),
            Err(BufferError::InvalidBudget)
        ));
        let mut b = WriteBuffer::new(true, 4, base + 8).unwrap();
        let m = |key: &'static [u8], val: &'static [u8]| Mutation {
            row_id: 1,
            sort_key: key.into(),
            value: Some(val.into()),
        };
        b.push(m(b"a", b"1")).unwrap();
        let point = b.savepoint();
        b.push(m(b"b", b"2")).unwrap();
        b.push(m(b"a", b"3")).unwrap();
        assert_eq!(b.get(1).unwrap().mutation.value.as_deref(), Some(&b"3"[..]));
        assert_eq!(b.by_sort_key(b"a").count(), 2);
        assert!(b.flush(|_| Err::<(), _>(())).is_err());
        assert_eq!(b.get(1).unwrap().mutation.value.as_deref(), Some(&b"3"[..]));
        b.rollback(point).unwrap();
        assert_eq!(b.get(1).unwrap().mutation.value.as_deref(), Some(&b"1"[..]));
        assert_eq!(b.by_sort_key(b"b").count(), 0);
        assert_eq!(
            b.push(m(b"toolong", b"1")).unwrap_err().0,
            BufferError::Full
        );
        b.flush(|_| Ok::<_, ()>(())).unwrap();
        assert_eq!(b.bytes(), base);
        assert!(b.get(1).is_none());
        assert_eq!(b.by_sort_key(b"a").count(), 0);
    }
}
