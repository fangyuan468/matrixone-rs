//! Bounded, transaction-private in-memory input for the column writer.
//!
//! SQL sort keys are supplied by the shared key encoder. A sorted batch is
//! still private: the caller owns durable fragments, savepoints and publication.
use std::mem::size_of;

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum BufferError {
    InvalidBudget,
    InvalidKey,
    Full,
    SequenceExhausted,
    InvalidSavepoint,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Mutation {
    pub(crate) row_id: u64,
    /// Encoded SQL primary key, or empty for a table without a primary key.
    pub(crate) sort_key: Box<[u8]>,
    /// None represents a tombstone, not an absent working-set entry.
    pub(crate) value: Option<Box<[u8]>>,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct StagedRow {
    pub(crate) sequence: u64,
    pub(crate) mutation: Mutation,
}

/// One buffer belongs to one table within one transaction.
/// Counts the row array and owned key/value bytes. Callers must separately
/// budget allocator bookkeeping, encoder scratch space, and external buffers.
pub(crate) struct WriteBuffer {
    rows: Vec<StagedRow>,
    has_primary_key: bool,
    byte_limit: usize,
    row_limit: usize,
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
        self.rows.push(StagedRow { sequence, mutation });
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

#[cfg(test)]
mod tests {
    use super::*;
    fn mutation(id: u64, key: &[u8], value: Option<&[u8]>) -> Mutation {
        Mutation {
            row_id: id,
            sort_key: key.into(),
            value: value.map(Into::into),
        }
    }

    #[test]
    fn bounded_and_sorted_with_stable_ties() {
        let base = 3 * size_of::<StagedRow>();
        let mut b = WriteBuffer::new(true, 3, base + 6).unwrap();
        b.push(mutation(2, b"b", Some(b"v"))).unwrap();
        b.push(mutation(4, b"a", Some(b"v"))).unwrap();
        b.push(mutation(1, b"a", Some(b"v"))).unwrap();
        assert_eq!(b.bytes(), base + 6);
        assert_eq!(
            b.push(mutation(9, b"a", None)).unwrap_err().0,
            BufferError::Full
        );
        b.flush(|rows| {
            assert_eq!(
                rows.iter().map(|r| r.mutation.row_id).collect::<Vec<_>>(),
                [1, 4, 2]
            );
            Ok::<_, ()>(())
        })
        .unwrap();
        assert_eq!(b.bytes(), base);
        assert_eq!(b.len(), 0);
    }

    #[test]
    fn rollback_and_failed_flush_preserve_latest_private_mutation() {
        let mut b = WriteBuffer::new(true, 4, 4 * size_of::<StagedRow>() + 20).unwrap();
        b.push(mutation(7, b"z", Some(b"old"))).unwrap();
        let point = b.savepoint();
        b.push(mutation(7, b"a", None)).unwrap();
        assert!(b.flush(|_| Err("failed")).is_err());
        assert_eq!(b.get(7).unwrap().mutation.value, None);
        b.rollback(point).unwrap();
        assert_eq!(
            b.get(7).unwrap().mutation.value.as_deref(),
            Some(b"old".as_slice())
        );
        let next = b.push(mutation(7, b"b", Some(b"new"))).unwrap();
        assert_eq!(next, 2);
        assert_eq!(
            b.get(7).unwrap().mutation.value.as_deref(),
            Some(b"new".as_slice())
        );
        assert_eq!(b.rollback(100), Err(BufferError::InvalidSavepoint));
    }

    #[test]
    fn retry_keeps_identical_order_and_sequences() {
        let mut b = WriteBuffer::new(true, 3, 3 * size_of::<StagedRow>() + 20).unwrap();
        b.push(mutation(2, b"z", Some(b"b"))).unwrap();
        b.push(mutation(2, b"a", Some(b"a"))).unwrap();
        b.push(mutation(1, b"a", None)).unwrap();
        let mut attempt = Vec::new();
        assert!(
            b.flush(|rows| {
                attempt.extend(rows.iter().map(|row| (row.mutation.row_id, row.sequence)));
                Err::<(), _>("injected")
            })
            .is_err()
        );
        assert_eq!(attempt, [(1, 2), (2, 1), (2, 0)]);
        b.flush(|rows| {
            assert_eq!(
                rows.iter()
                    .map(|row| (row.mutation.row_id, row.sequence))
                    .collect::<Vec<_>>(),
                attempt
            );
            Ok::<_, ()>(())
        })
        .unwrap();
    }

    #[test]
    fn rollback_releases_charged_payload_without_reusing_sequence() {
        let base = 2 * size_of::<StagedRow>();
        let mut b = WriteBuffer::new(false, 2, base + 4).unwrap();
        let savepoint = b.savepoint();
        b.push(mutation(1, b"", Some(b"1234"))).unwrap();
        assert_eq!(b.bytes(), base + 4);
        assert_eq!(
            b.push(mutation(2, b"", Some(b"x"))).unwrap_err().0,
            BufferError::Full
        );
        b.rollback(savepoint).unwrap();
        assert_eq!(b.bytes(), base);
        assert_eq!(b.push(mutation(2, b"", Some(b"1234"))).unwrap(), 1);
    }

    #[test]
    fn row_id_sort_and_budget_errors() {
        assert!(matches!(
            WriteBuffer::new(false, 0, 0),
            Err(BufferError::InvalidBudget)
        ));
        assert!(matches!(
            WriteBuffer::new(false, usize::MAX, usize::MAX),
            Err(BufferError::InvalidBudget)
        ));
        let mut b = WriteBuffer::new(false, 2, 2 * size_of::<StagedRow>() + 1).unwrap();
        assert_eq!(
            b.push(mutation(1, b"bad", None)).unwrap_err().0,
            BufferError::InvalidKey
        );
        assert_eq!(
            b.push(mutation(1, b"", Some(b"xx"))).unwrap_err().0,
            BufferError::Full
        );
        b.push(mutation(9, b"", None)).unwrap();
        b.push(mutation(2, b"", Some(b"x"))).unwrap();
        b.flush(|rows| {
            assert_eq!(
                rows.iter().map(|r| r.mutation.row_id).collect::<Vec<_>>(),
                [2, 9]
            );
            Ok::<_, ()>(())
        })
        .unwrap();
    }
}
