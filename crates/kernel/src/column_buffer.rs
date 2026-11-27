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
/// Counts the row array and owned key/value bytes. Callers must separately
/// budget allocator bookkeeping, encoder scratch space, and external buffers.
pub(crate) struct WriteBuffer {
    pub(crate) rows: Vec<StagedRow>,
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
            .checked_mul(size_of::<StagedRow>())
            .ok_or(BufferError::InvalidBudget)?;
        if row_limit == 0 || array_bytes > byte_limit {
            return Err(BufferError::InvalidBudget);
        }
        let mut rows = Vec::new();
        rows.try_reserve_exact(row_limit)
            .map_err(|_| BufferError::InvalidBudget)?;
        let bytes = rows
            .capacity()
            .checked_mul(size_of::<StagedRow>())
            .ok_or(BufferError::InvalidBudget)?;
        if bytes > byte_limit {
            return Err(BufferError::InvalidBudget);
        }
        Ok(Self {
            rows,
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
        Ok(sequence)
    }

    /// The most recent private mutation for a row, including a tombstone.
    // ponytail: linear scan within the bounded L0; add a charged index if profiling requires it.
    /// Persisted fragments must also be consulted by the transaction owner.
    pub(crate) fn get(&self, row_id: u64) -> Option<&StagedRow> {
        self.rows
            .iter()
            .filter(|row| row.mutation.row_id == row_id)
            .max_by_key(|row| row.sequence)
    }

    pub(crate) fn rollback(&mut self, savepoint: u64) -> Result<(), BufferError> {
        if savepoint > self.next_sequence {
            return Err(BufferError::InvalidSavepoint);
        }
        self.rows.retain(|row| row.sequence < savepoint);
        self.bytes = self.rows.capacity() * size_of::<StagedRow>()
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
        sink(&self.rows)?;
        self.rows.clear();
        self.bytes = self.rows.capacity() * size_of::<StagedRow>();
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

pub(crate) fn visit_fragment(
    bytes: &[u8],
    reference: &FragmentRef,
    mut visit: impl FnMut(StagedRow),
) -> io::Result<()> {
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
            visit(StagedRow {
                sequence,
                expected,
                mutation: Mutation {
                    row_id,
                    sort_key: bytes[end..key_end].into(),
                    value: (value_len != u32::MAX).then(|| bytes[key_end..value_end].into()),
                },
            });
        }
        offset = value_end;
    }
    if offset != bytes.len() {
        return Err(invalid("trailing private fragment data"));
    }
    Ok(())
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

#[allow(dead_code)] // The storage adapter is not yet wired into SQL transactions.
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
    pub(crate) fn push(&mut self, mutation: Mutation) -> Result<u64, (BufferError, Mutation)> {
        if self.pending {
            return Err((BufferError::StagePending, mutation));
        }
        self.buffer.push(mutation)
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
