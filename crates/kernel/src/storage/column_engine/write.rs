//! Bounded, transaction-private input and durable fragments for the column writer.
//!
//! SQL sort keys are supplied by the shared key encoder. The caller owns SQL
//! locks, coordinated savepoints and atomic publication of rows and indexes.
use crate::kv::{Database, ReadTransaction, ReadableDatabase, WriteTransaction};
use crate::storage::column_format::private_key;
use std::{io, mem::size_of};

#[cfg(test)]
use crate::column_buffer::FRAGMENT_HEADER;
#[cfg(test)]
pub(crate) use crate::column_buffer::{BufferError, Mutation, WriteBuffer};
use crate::column_buffer::{FragmentRef, invalid, visit_fragment};
pub(crate) use crate::column_buffer::{PrivateWrites, StagedRow};

/// Reads only an explicitly held reference; ordinary catalog scans never look
/// at private keys. `max_bytes` limits the encoded record, not returned rows.
pub(crate) fn read_fragment(
    view: &ReadTransaction,
    reference: &FragmentRef,
    max_bytes: usize,
) -> io::Result<Vec<StagedRow>> {
    debug_assert_eq!(
        reference.key(),
        private_key(
            reference.tenant,
            reference.table,
            reference.owner,
            reference.generation,
            reference.piece
        )
    );
    if reference.bytes > max_bytes {
        return Err(io::Error::other("fragment exceeds read budget"));
    }
    let bytes = view
        .column_get_bounded(reference.key(), max_bytes)?
        .ok_or_else(|| invalid("missing private fragment"))?;
    let mut rows = Vec::new();
    visit_fragment(&bytes, reference, |row| rows.push(row))?;
    Ok(rows)
}

impl PrivateWrites {
    /// Test adapter for older fixtures that do not own a writer lease.
    #[cfg(test)]
    fn stage(&mut self, db: &Database) -> io::Result<()> {
        let tx = db.begin_write()?;
        self.stage_in(&tx)
    }
    /// Collect one final mutation per row. max_rows and max_bytes bound all input
    /// mutations, before deduplication. The caller also budgets Vec spare capacity,
    /// one encoded fragment and its decoded scratch, and allocator overhead.
    /// The snapshot must be acquired after staging all referenced fragments.
    pub(crate) fn final_rows(
        &self,
        view: &ReadTransaction,
        max_rows: usize,
        max_bytes: usize,
    ) -> io::Result<Vec<StagedRow>> {
        if self.pending {
            return Err(io::Error::other(
                "fragment commit outcome must be resolved before publish",
            ));
        }
        let mut all = Vec::new();
        let mut used = 0usize;
        let mut add = |row: StagedRow| -> io::Result<()> {
            let size = size_of::<StagedRow>()
                .checked_add(row.mutation.sort_key.len())
                .and_then(|n| n.checked_add(row.mutation.value.as_ref().map_or(0, |v| v.len())))
                .ok_or_else(|| invalid("write set budget overflow"))?;
            used = used
                .checked_add(size)
                .ok_or_else(|| invalid("write set budget overflow"))?;
            if all.len() == max_rows || used > max_bytes {
                return Err(io::Error::other("write set merge budget exceeded"));
            }
            all.try_reserve(1)
                .map_err(|_| io::Error::other("write set allocation failed"))?;
            all.push(row);
            Ok(())
        };
        for reference in &self.fragments {
            for row in read_fragment(view, reference, self.fragment_bytes)? {
                add(row)?;
            }
        }
        for row in &self.buffer.rows {
            add(row.clone())?;
        }
        all.sort_unstable_by_key(|row| (row.mutation.row_id, row.sequence));
        for pair in all.windows(2) {
            if pair[0].mutation.row_id == pair[1].mutation.row_id
                && pair[0].expected != pair[1].expected
            {
                return Err(invalid("inconsistent original row version"));
            }
        }
        all.dedup_by(|later, first| {
            if later.mutation.row_id == first.mutation.row_id {
                std::mem::swap(later, first);
                true
            } else {
                false
            }
        });
        Ok(all)
    }

    /// Publish the effective write set in the caller's existing transaction.
    /// SQL must hold its row/key/constraint locks and abort on any callback error.
    pub(crate) fn apply(
        &self,
        tx: &WriteTransaction,
        view: &ReadTransaction,
        commit_seq: u64,
        mut apply: impl FnMut(&WriteTransaction, u64, &StagedRow) -> io::Result<()>,
    ) -> io::Result<()> {
        let max_rows = self
            .buffer
            .row_limit
            .checked_mul(self.fragment_limit.saturating_add(1))
            .ok_or_else(|| invalid("write set budget overflow"))?;
        let max_bytes = self
            .buffer
            .byte_limit
            .checked_add(
                self.fragment_limit
                    .checked_mul(
                        self.fragment_bytes
                            .checked_mul(size_of::<StagedRow>())
                            .ok_or_else(|| invalid("write set budget overflow"))?,
                    )
                    .ok_or_else(|| invalid("write set budget overflow"))?,
            )
            .ok_or_else(|| invalid("write set budget overflow"))?;
        for row in self.final_rows(view, max_rows, max_bytes)? {
            if row.expected.is_none() && row.mutation.value.is_none() {
                continue;
            }
            apply(tx, commit_seq, &row)?;
        }
        Ok(())
    }
    pub(crate) fn get(&self, db: &Database, row_id: u64) -> io::Result<Option<StagedRow>> {
        if self.pending {
            return Err(io::Error::other(
                "fragment commit outcome must be resolved before read",
            ));
        }
        let mut latest = self.buffer.get(row_id).cloned();
        let mut expected = latest.as_ref().map(|row| row.expected);
        let mut mismatch = false;
        for row in self
            .buffer
            .rows
            .iter()
            .filter(|row| row.mutation.row_id == row_id)
        {
            if expected.is_some_and(|value| value != row.expected) {
                mismatch = true;
            }
            expected = Some(row.expected);
        }
        let view = db.begin_read()?;
        for reference in &self.fragments {
            let bytes = view
                .column_get_bounded(reference.key(), self.fragment_bytes)?
                .ok_or_else(|| invalid("missing private fragment"))?;
            visit_fragment(&bytes, reference, |row| {
                if row.mutation.row_id == row_id {
                    if expected.is_some_and(|value| value != row.expected) {
                        mismatch = true;
                    }
                    expected = Some(row.expected);
                }
                if row.mutation.row_id == row_id
                    && latest
                        .as_ref()
                        .is_none_or(|old| old.sequence < row.sequence)
                {
                    latest = Some(row);
                }
            })?;
        }
        if mismatch {
            return Err(invalid("inconsistent original row version"));
        }
        Ok(latest)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::column_buffer::encode_fragment;

    #[test]
    fn private_fragment_key_matches_column_format() {
        let reference = FragmentRef {
            tenant: 0x0102,
            table: 0x0304,
            owner: 0x0506,
            generation: 0x0708,
            piece: 0x090a,
            bytes: 0,
            checksum: 0,
            first_sequence: 0,
            end_sequence: 0,
        };
        let key = reference.key();
        assert_eq!(key.len(), 38);
        assert_eq!(&key[..2], &[1, 8]);
        assert_eq!(key, private_key(0x0102, 0x0304, 0x0506, 0x0708, 0x090a));
    }

    #[test]
    fn private_fragment_current_read_and_synchronous_cleanup() {
        let db = Database::builder()
            .create_with_backend(crate::kv::backends::InMemoryBackend::new())
            .unwrap();
        let tx = db.begin_write().unwrap();
        let old_view = db.begin_read().unwrap();
        let mut writes = PrivateWrites::new(
            1,
            2,
            3,
            4,
            false,
            2,
            2 * (size_of::<StagedRow>() + 2 * size_of::<usize>()) + 32,
            2,
            256,
        )
        .unwrap();
        writes.push(mutation(1, b"", Some(b"one"))).unwrap();
        writes.stage_in(&tx).unwrap();
        let reference = &writes.fragments()[0];
        assert!(old_view.column_get(reference.key()).unwrap().is_none());
        assert_eq!(
            tx.column_read_private(reference, 256).unwrap()[0]
                .mutation
                .value
                .as_deref(),
            Some(b"one".as_slice())
        );
        assert!(
            tx.column_read_private(reference, reference.bytes - 1)
                .is_err()
        );
        let mut bad = reference.clone();
        bad.checksum ^= 1;
        assert!(tx.column_read_private(&bad, 256).is_err());
        tx.column_delete_private(writes.fragments()).unwrap();
        assert!(tx.column_read_private(reference, 256).is_err());
    }

    #[test]
    fn uncertain_private_cleanup_freezes_auxiliary_writes() {
        let db = Database::builder()
            .create_with_backend(crate::kv::backends::InMemoryBackend::new())
            .unwrap();
        let tx = db.begin_write().unwrap();
        let mut writes = PrivateWrites::new(
            1,
            2,
            3,
            4,
            false,
            1,
            (size_of::<StagedRow>() + 2 * size_of::<usize>()) + 32,
            2,
            256,
        )
        .unwrap();
        writes.push(mutation(1, b"", Some(b"one"))).unwrap();
        writes.stage_in(&tx).unwrap();
        tx.fail_after_column_sync_for_test();
        assert!(tx.column_delete_private(writes.fragments()).is_err());
        assert!(
            tx.column_reserve_ids(0, 1)
                .unwrap_err()
                .to_string()
                .contains("reopen")
        );
        assert!(
            tx.column_delete_private(writes.fragments())
                .unwrap_err()
                .to_string()
                .contains("reopen")
        );
    }

    fn mutation(id: u64, key: &[u8], value: Option<&[u8]>) -> Mutation {
        Mutation {
            row_id: id,
            sort_key: key.into(),
            value: value.map(Into::into),
        }
    }

    #[test]
    fn rocks_final_rows_publish_rollback_conflict_and_reopen() {
        use crate::storage::{
            column_layout as layout,
            column_mvcc::{CommitOutcome, Publisher},
        };
        use crate::types::{Cell, Row};
        let path = std::env::temp_dir().join(format!(
            "mors-r5-merge-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        {
            let db = Database::builder().create(&path).unwrap();
            let publisher = Publisher::open(&db).unwrap();
            assert!(matches!(
                publisher.publish(1, None, None, |tx, seq| layout::commit_row(
                    tx,
                    1,
                    2,
                    Some(7),
                    seq,
                    layout::RowMutation {
                        row_id: 10,
                        expected: None,
                        sort_key: b"a".to_vec(),
                        row: Some(vec![Cell::Int(1)])
                    }
                )),
                CommitOutcome::Committed(1)
            ));
            let before = publisher.read_view().unwrap();
            let mut writes = PrivateWrites::new(
                1,
                2,
                33,
                4,
                true,
                4,
                4 * (size_of::<StagedRow>() + 2 * size_of::<usize>()) + 512,
                4,
                1024,
            )
            .unwrap();
            let payload = |n| serde_json::to_vec(&vec![Cell::Int(n)]).unwrap();
            let put = |id, key: &[u8], n| Mutation {
                row_id: id,
                sort_key: key.into(),
                value: Some(payload(n).into()),
            };
            writes
                .push_with_expected(put(10, b"b", 2), Some(1))
                .unwrap();
            writes.push(put(20, b"z", 9)).unwrap();
            writes.stage(&db).unwrap();
            let point = writes.savepoint();
            writes
                .push_with_expected(mutation(10, b"b", None), Some(1))
                .unwrap();
            writes.stage(&db).unwrap();
            writes.rollback(point).unwrap();
            writes
                .push_with_expected(mutation(10, b"b", None), Some(1))
                .unwrap();
            writes
                .push_with_expected(put(10, b"c", 3), Some(1))
                .unwrap();
            writes.push(mutation(20, b"z", None)).unwrap();
            writes.stage(&db).unwrap();
            let snapshot = db.begin_read().unwrap();
            let final_rows = writes.final_rows(&snapshot, 10, 8192).unwrap();
            assert_eq!(final_rows.len(), 2);
            assert_eq!(final_rows[0].expected, Some(1));
            assert_eq!(final_rows[0].mutation.sort_key.as_ref(), b"c");
            assert!(final_rows[1].mutation.value.is_none());
            assert!(writes.final_rows(&snapshot, 1, 8192).is_err());
            assert!(writes.final_rows(&snapshot, 10, 1).is_err());
            assert_eq!(writes.get(&db, 10).unwrap().unwrap(), final_rows[0]);
            let publish = |tx: &WriteTransaction, seq, row: &StagedRow| {
                let value: Option<Row> = row
                    .mutation
                    .value
                    .as_ref()
                    .map(|v| serde_json::from_slice(v).unwrap());
                layout::commit_row(
                    tx,
                    1,
                    2,
                    Some(7),
                    seq,
                    layout::RowMutation {
                        row_id: row.mutation.row_id,
                        expected: row.expected,
                        sort_key: row.mutation.sort_key.to_vec(),
                        row: value,
                    },
                )
            };
            assert!(matches!(
                publisher.publish(2, None, None, |tx, seq| {
                    writes.apply(tx, &snapshot, seq, |tx, seq, row| {
                        publish(tx, seq, row)?;
                        Err(io::Error::other("injected failure"))
                    })
                }),
                CommitOutcome::Rejected(_)
            ));
            assert!(publisher.resolve(2).unwrap().is_none());
            assert!(matches!(
                publisher.publish(2, None, None, |tx, seq| writes
                    .apply(tx, &snapshot, seq, publish)),
                CommitOutcome::Committed(2)
            ));
            let after = publisher.read_view().unwrap();
            assert_eq!(
                layout::visible_version(&before, 1, 2, 10, 1000).unwrap(),
                Some(1)
            );
            assert_eq!(
                layout::visible_version(&after, 1, 2, 10, 1000).unwrap(),
                Some(2)
            );
            assert_eq!(
                layout::visible_version(&after, 1, 2, 20, 1000).unwrap(),
                None
            );
            assert!(layout::visible_version(&after, 1, 2, 10, 1).is_err());
            assert_eq!(
                layout::lookup(&before, 1, 2, 7, b"a", 100, 10000).unwrap(),
                Some((10, 1))
            );
            assert_eq!(
                layout::lookup(&after, 1, 2, 7, b"a", 100, 10000).unwrap(),
                None
            );
            assert_eq!(
                layout::lookup(&after, 1, 2, 7, b"c", 100, 10000).unwrap(),
                Some((10, 2))
            );
            assert_eq!(
                layout::lookup(&after, 1, 2, 7, b"z", 100, 10000).unwrap(),
                None
            );
            assert!(matches!(
                publisher.publish(3, None, None, |tx, seq| writes
                    .apply(tx, &snapshot, seq, publish)),
                CommitOutcome::Rejected(_)
            ));
            assert!(publisher.resolve(3).unwrap().is_none());
        }
        {
            let db = Database::builder().open(&path).unwrap();
            let publisher = Publisher::open(&db).unwrap();
            let view = publisher.read_view().unwrap();
            assert_eq!(
                layout::lookup(&view, 1, 2, 7, b"c", 100, 10000).unwrap(),
                Some((10, 2))
            );
            assert_eq!(
                layout::hot_row(&view, 1, 2, 10, 2).unwrap().row,
                Some(vec![Cell::Int(3)])
            );
            assert_eq!(publisher.resolve(2).unwrap(), Some(2));
        }
        std::fs::remove_dir_all(path).unwrap();
    }

    #[test]
    fn version_one_private_fragment_is_rejected_without_an_original_version() {
        let row = StagedRow {
            sequence: 4,
            expected: None,
            mutation: mutation(9, b"k", Some(b"v")),
        };
        let mut bytes = encode_fragment(std::slice::from_ref(&row), 256).unwrap();
        bytes.drain(FRAGMENT_HEADER + 16..FRAGMENT_HEADER + 24);
        bytes[4..6].copy_from_slice(&1u16.to_le_bytes());
        let checksum = crc32fast::hash(&bytes[FRAGMENT_HEADER..]);
        bytes[10..14].copy_from_slice(&checksum.to_le_bytes());
        let reference = FragmentRef {
            tenant: 1,
            table: 2,
            owner: 3,
            generation: 4,
            piece: 0,
            bytes: bytes.len(),
            checksum: crc32fast::hash(&bytes),
            first_sequence: 4,
            end_sequence: 5,
        };
        let mut decoded = Vec::new();
        assert!(visit_fragment(&bytes, &reference, |row| decoded.push(row)).is_err());
        assert!(decoded.is_empty());
    }

    #[test]
    fn inconsistent_original_version_is_rejected_for_get_and_merge() {
        let db = Database::builder()
            .create_with_backend(crate::kv::backends::InMemoryBackend::new())
            .unwrap();
        let mut writes = PrivateWrites::new(
            1,
            2,
            3,
            4,
            false,
            2,
            2 * (size_of::<StagedRow>() + 2 * size_of::<usize>()) + 16,
            2,
            256,
        )
        .unwrap();
        writes
            .push_with_expected(mutation(1, b"", Some(b"a")), Some(1))
            .unwrap();
        writes.stage(&db).unwrap();
        writes
            .push_with_expected(mutation(1, b"", Some(b"b")), Some(2))
            .unwrap();
        assert!(writes.get(&db, 1).is_err());
        assert!(
            writes
                .final_rows(&db.begin_read().unwrap(), 10, 4096)
                .is_err()
        );
    }

    #[test]
    fn rocks_fragments_rollback_retry_and_reopen() {
        use crate::storage::column_mvcc::{CommitOutcome, Publisher};
        use std::sync::atomic::{AtomicU64, Ordering};
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let path = std::env::temp_dir().join(format!(
            "mors-write-fragment-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let fragments;
        {
            let db = Database::builder().create(&path).unwrap();
            let publisher = Publisher::open(&db).unwrap();
            let before = publisher.read_view().unwrap();
            let mut writes = PrivateWrites::new(
                1,
                2,
                31,
                7,
                true,
                4,
                4 * (size_of::<StagedRow>() + 2 * size_of::<usize>()) + 64,
                4,
                512,
            )
            .unwrap();
            writes.push(mutation(7, b"b", Some(b"old"))).unwrap();
            let savepoint = writes.savepoint();
            writes.push(mutation(7, b"a", None)).unwrap();
            writes.stage(&db).unwrap();
            assert_eq!(writes.get(&db, 7).unwrap().unwrap().mutation.value, None);
            assert!(
                before
                    .snapshot()
                    .column_get(writes.fragments()[0].key())
                    .unwrap()
                    .is_none()
            );
            writes.rollback(savepoint).unwrap();
            assert_eq!(
                writes
                    .get(&db, 7)
                    .unwrap()
                    .unwrap()
                    .mutation
                    .value
                    .as_deref(),
                Some(b"old".as_slice())
            );
            writes.push(mutation(7, b"c", Some(b"new"))).unwrap();
            writes.stage(&db).unwrap();
            assert_eq!(
                writes
                    .get(&db, 7)
                    .unwrap()
                    .unwrap()
                    .mutation
                    .value
                    .as_deref(),
                Some(b"new".as_slice())
            );
            fragments = writes.fragments().to_vec();
            assert_eq!(fragments.len(), 2);
            let view = publisher.read_view().unwrap();
            assert_eq!(
                read_fragment(view.snapshot(), &fragments[0], 512)
                    .unwrap()
                    .len(),
                1
            );
            assert!(read_fragment(view.snapshot(), &fragments[0], fragments[0].bytes - 1).is_err());
            let outcome = publisher.publish(44, None, None, |tx, seq| {
                writes.apply(tx, view.snapshot(), seq, |tx, seq, row| {
                    tx.column_put([1, 4, 0], row.mutation.value.as_deref().unwrap_or_default())?;
                    tx.column_put([1, 5, 0], seq.to_be_bytes())
                })
            });
            assert!(matches!(outcome, CommitOutcome::Committed(1)));
            assert!(before.snapshot().column_get([1, 4, 0]).unwrap().is_none());
            assert_eq!(
                publisher
                    .read_view()
                    .unwrap()
                    .snapshot()
                    .column_get([1, 4, 0])
                    .unwrap(),
                Some(b"new".to_vec())
            );
        }
        {
            let db = Database::builder().open(&path).unwrap();
            let view = db.begin_read().unwrap();
            let first = read_fragment(&view, &fragments[0], 512).unwrap();
            let second = read_fragment(&view, &fragments[1], 512).unwrap();
            assert_eq!(first[0].mutation.value.as_deref(), Some(b"old".as_slice()));
            assert_eq!(second[0].mutation.value.as_deref(), Some(b"new".as_slice()));
            assert_eq!(view.column_get([1, 4, 0]).unwrap(), Some(b"new".to_vec()));
            assert_eq!(
                view.column_get([1, 5, 0]).unwrap(),
                Some(1u64.to_be_bytes().to_vec())
            );
            assert_eq!(Publisher::open(&db).unwrap().resolve(44).unwrap(), Some(1));
        }
        std::fs::remove_dir_all(path).unwrap();
    }

    #[test]
    fn rocks_apply_is_atomic_and_keeps_mutation_order() {
        use crate::kv::backends::InMemoryBackend;
        use crate::storage::column_mvcc::{CommitOutcome, Publisher};
        let db = Database::builder()
            .create_with_backend(InMemoryBackend::new())
            .unwrap();
        let publisher = Publisher::open(&db).unwrap();
        let mut writes = PrivateWrites::new(
            1,
            2,
            3,
            4,
            true,
            3,
            3 * (size_of::<StagedRow>() + 2 * size_of::<usize>()) + 30,
            2,
            256,
        )
        .unwrap();
        writes
            .push_with_expected(mutation(8, b"z", Some(b"old")), Some(1))
            .unwrap();
        writes
            .push_with_expected(mutation(8, b"a", Some(b"new")), Some(1))
            .unwrap();
        writes.stage(&db).unwrap();
        writes
            .push_with_expected(mutation(8, b"a", None), Some(1))
            .unwrap();
        let staged_view = db.begin_read().unwrap();
        let prior = publisher.read_view().unwrap();
        let row_key = [1, 4, 9];
        let index_key = [1, 5, 9];
        let rejected = publisher.publish(80, None, None, |tx, seq| {
            writes.apply(tx, &staged_view, seq, |tx, seq, row| {
                tx.column_put(row_key, row.sequence.to_be_bytes())?;
                tx.column_put(index_key, seq.to_be_bytes())?;
                if row.sequence == 2 {
                    return Err(io::Error::other("injected failure"));
                }
                Ok(())
            })
        });
        assert!(matches!(rejected, CommitOutcome::Rejected(_)));
        assert!(
            publisher
                .read_view()
                .unwrap()
                .snapshot()
                .column_get(row_key)
                .unwrap()
                .is_none()
        );
        assert!(
            publisher
                .read_view()
                .unwrap()
                .snapshot()
                .column_get(index_key)
                .unwrap()
                .is_none()
        );
        let committed = publisher.publish(80, None, None, |tx, seq| {
            writes.apply(tx, &staged_view, seq, |tx, seq, row| {
                tx.column_put(row_key, row.sequence.to_be_bytes())?;
                tx.column_put(index_key, seq.to_be_bytes())
            })
        });
        assert!(matches!(committed, CommitOutcome::Committed(1)));
        assert!(prior.snapshot().column_get(row_key).unwrap().is_none());
        let current = publisher.read_view().unwrap();
        assert_eq!(
            current.snapshot().column_get(row_key).unwrap(),
            Some(2u64.to_be_bytes().to_vec())
        );
        assert_eq!(
            current.snapshot().column_get(index_key).unwrap(),
            Some(1u64.to_be_bytes().to_vec())
        );
    }

    #[test]
    fn rocks_fragment_idempotence_and_budget() {
        use crate::kv::backends::InMemoryBackend;
        let db = Database::builder()
            .create_with_backend(InMemoryBackend::new())
            .unwrap();
        let make = || {
            PrivateWrites::new(
                1,
                2,
                3,
                4,
                false,
                2,
                2 * (size_of::<StagedRow>() + 2 * size_of::<usize>()) + 16,
                1,
                128,
            )
            .unwrap()
        };
        let mut a = make();
        a.push(mutation(1, b"", Some(b"same"))).unwrap();
        a.stage(&db).unwrap();
        let mut retry = make();
        retry.push(mutation(1, b"", Some(b"same"))).unwrap();
        retry.stage(&db).unwrap();
        assert_eq!(a.fragments(), retry.fragments());
        let mut conflict = make();
        conflict.push(mutation(1, b"", Some(b"other"))).unwrap();
        assert!(
            conflict
                .stage(&db)
                .unwrap_err()
                .to_string()
                .contains("identity reused")
        );
        a.push(mutation(2, b"", None)).unwrap();
        assert!(a.stage(&db).unwrap_err().to_string().contains("budget"));
        assert_eq!(a.get(&db, 2).unwrap().unwrap().mutation.value, None);
        let tx = db.begin_write().unwrap();
        assert!(tx.column_put(a.fragments()[0].key(), b"corrupt").is_err());
        tx.corrupt_private_for_test(&a.fragments()[0].key(), b"corrupt")
            .unwrap();
        drop(tx);
        assert!(a.get(&db, 1).unwrap_err().to_string().contains("fragment"));
        let mut tiny = PrivateWrites::new(
            1,
            2,
            9,
            1,
            false,
            1,
            (size_of::<StagedRow>() + 2 * size_of::<usize>()) + 4,
            1,
            FRAGMENT_HEADER,
        )
        .unwrap();
        tiny.push(mutation(1, b"", Some(b"x"))).unwrap();
        assert!(
            tiny.stage(&db)
                .unwrap_err()
                .to_string()
                .contains("encoding budget")
        );
        tiny.rollback(0).unwrap();
        assert!(tiny.get(&db, 1).unwrap().is_none());
    }

    #[test]
    fn shared_writers_serialize_conflicting_private_identity() {
        use std::sync::{Arc, Barrier};
        let db = Arc::new(
            Database::builder()
                .create_with_backend(crate::kv::backends::InMemoryBackend::new())
                .unwrap(),
        );
        let barrier = Arc::new(Barrier::new(2));
        let handles: Vec<_> = [b"one".as_slice(), b"two".as_slice()]
            .into_iter()
            .map(|value| {
                let db = Arc::clone(&db);
                let barrier = Arc::clone(&barrier);
                std::thread::spawn(move || {
                    let tx = db.begin_shared_write().unwrap();
                    let mut writes = PrivateWrites::new(
                        1,
                        2,
                        3,
                        4,
                        false,
                        1,
                        (size_of::<StagedRow>() + 2 * size_of::<usize>()) + 32,
                        1,
                        128,
                    )
                    .unwrap();
                    writes.push(mutation(1, b"", Some(value))).unwrap();
                    barrier.wait();
                    writes.stage_in(&tx).map_err(|e| e.to_string())
                })
            })
            .collect();
        let outcomes: Vec<_> = handles.into_iter().map(|h| h.join().unwrap()).collect();
        assert_eq!(outcomes.iter().filter(|r| r.is_ok()).count(), 1);
        assert!(
            outcomes
                .iter()
                .any(|r| r.as_ref().is_err_and(|e| e.contains("identity reused")))
        );
    }

    #[test]
    fn borrowed_sync_failure_freezes_writer_until_reopen() {
        let path = std::env::temp_dir().join(format!(
            "mors-private-sync-failure-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let make = || {
            PrivateWrites::new(
                1,
                2,
                3,
                4,
                false,
                1,
                (size_of::<StagedRow>() + 2 * size_of::<usize>()) + 32,
                1,
                128,
            )
            .unwrap()
        };
        {
            let db = Database::builder().create(&path).unwrap();
            let tx = db.begin_write().unwrap();
            let mut writes = make();
            writes.push(mutation(1, b"", Some(b"one"))).unwrap();
            tx.fail_next_column_sync_for_test();
            assert!(writes.stage_in(&tx).is_err());
            assert!(writes.fragments().is_empty());
            assert_eq!(
                writes.push(mutation(2, b"", None)).unwrap_err().0,
                BufferError::StagePending
            );
            let mut retry = make();
            retry.push(mutation(1, b"", Some(b"one"))).unwrap();
            assert!(
                retry
                    .stage_in(&tx)
                    .unwrap_err()
                    .to_string()
                    .contains("reopen")
            );
            drop(tx);
        }
        {
            let db = Database::builder().open(&path).unwrap();
            let tx = db.begin_write().unwrap();
            let mut retry = make();
            retry.push(mutation(1, b"", Some(b"one"))).unwrap();
            retry.stage_in(&tx).unwrap();
            assert_eq!(retry.fragments().len(), 1);
            assert!(tx.column_stage_private(&[1, 4], b"bad").is_err());
        }
        std::fs::remove_dir_all(path).unwrap();
    }

    #[test]
    fn uncertain_private_sync_reopens_and_verifies_identity() {
        let path = std::env::temp_dir().join(format!(
            "mors-private-uncertain-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let make = || {
            PrivateWrites::new(
                1,
                2,
                3,
                4,
                false,
                1,
                (size_of::<StagedRow>() + 2 * size_of::<usize>()) + 32,
                1,
                128,
            )
            .unwrap()
        };
        {
            let db = Database::builder().create(&path).unwrap();
            let tx = db.begin_write().unwrap();
            let mut writes = make();
            writes.push(mutation(1, b"", Some(b"one"))).unwrap();
            tx.fail_after_column_sync_for_test();
            assert!(writes.stage_in(&tx).is_err());
            let mut retry = make();
            retry.push(mutation(1, b"", Some(b"one"))).unwrap();
            assert!(
                retry
                    .stage_in(&tx)
                    .unwrap_err()
                    .to_string()
                    .contains("reopen")
            );
        }
        {
            let db = Database::builder().open(&path).unwrap();
            let tx = db.begin_write().unwrap();
            let mut retry = make();
            retry.push(mutation(1, b"", Some(b"one"))).unwrap();
            retry.stage_in(&tx).unwrap();
            let mut conflict = make();
            conflict.push(mutation(1, b"", Some(b"different"))).unwrap();
            assert!(
                conflict
                    .stage_in(&tx)
                    .unwrap_err()
                    .to_string()
                    .contains("identity reused")
            );
        }
        std::fs::remove_dir_all(path).unwrap();
    }

    #[test]
    fn bounded_and_sorted_with_stable_ties() {
        let base = 3 * (size_of::<StagedRow>() + 2 * size_of::<usize>());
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
        let mut b = WriteBuffer::new(
            true,
            4,
            4 * (size_of::<StagedRow>() + 2 * size_of::<usize>()) + 20,
        )
        .unwrap();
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
        let mut b = WriteBuffer::new(
            true,
            3,
            3 * (size_of::<StagedRow>() + 2 * size_of::<usize>()) + 20,
        )
        .unwrap();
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
        let base = 2 * (size_of::<StagedRow>() + 2 * size_of::<usize>());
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
        let mut b = WriteBuffer::new(
            false,
            2,
            2 * (size_of::<StagedRow>() + 2 * size_of::<usize>()) + 1,
        )
        .unwrap();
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
