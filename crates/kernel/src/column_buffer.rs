//! Bounded transaction-private column mutations.
use std::mem::size_of;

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
