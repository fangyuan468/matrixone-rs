//! Transaction publication primitives for the column engine.
//!
//! Publication consumes the transaction that owns the staged changes. The SQL
//! session retains its conflict locks until publication returns.

#[cfg(test)]
use crate::kv::ReadableDatabase;
use crate::kv::{Database, ReadTransaction, WriteTransaction};
use std::io;

/// Publication operations are scoped to either an ordinary writer or a
/// verified pair member under its owner's closed physical gate.
pub(super) trait PublicationColumns {
    fn get(&self, key: &[u8]) -> io::Result<Option<Vec<u8>>>;
    fn lock(&self, key: &[u8]) -> io::Result<Option<Vec<u8>>>;
    fn put(&self, key: &[u8], value: &[u8]) -> io::Result<()>;
}

impl PublicationColumns for WriteTransaction {
    fn get(&self, key: &[u8]) -> io::Result<Option<Vec<u8>>> {
        self.column_get(key)
    }
    fn lock(&self, key: &[u8]) -> io::Result<Option<Vec<u8>>> {
        self.column_lock(key)
    }
    fn put(&self, key: &[u8], value: &[u8]) -> io::Result<()> {
        self.column_put(key, value)
    }
}

/// Conservative active physical snapshot watermark, including unbound SQL snapshots.
#[cfg(test)]
pub(crate) fn safe_reclamation_watermark(db: &Database) -> io::Result<u64> {
    db.column_safe_watermark()
}

const INITIALIZED: &[u8] = &[1, 9, 0];
const WATERMARK: &[u8] = &[1, 9, 1];
const ROOT: &[u8] = &[1, 9, 2];

fn invalid(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

fn read_u64(bytes: Option<Vec<u8>>) -> io::Result<Option<u64>> {
    bytes
        .map(|bytes| {
            let bytes = bytes
                .as_slice()
                .try_into()
                .map_err(|_| invalid("invalid column commit metadata length"))?;
            Ok(u64::from_be_bytes(bytes))
        })
        .transpose()
}

/// Distinguish an untouched column namespace from incomplete MVCC metadata.
/// This must run on the same protected snapshot used by GC.
pub(crate) fn gc_watermark(snapshot: &ReadTransaction) -> io::Result<Option<u64>> {
    let marker = snapshot.column_get(INITIALIZED)?;
    let watermark = read_u64(snapshot.column_get(WATERMARK)?)?;
    let root = read_u64(snapshot.column_get(ROOT)?)?;
    match (marker.as_deref(), watermark, root) {
        (Some([1]), Some(watermark), Some(_)) => Ok(Some(watermark)),
        (None, None, None) => {
            for kind in 1..=9 {
                // SQL private spill fragments can survive a crash independently
                // of the published column MVCC namespace.
                if kind == super::column_format::KeyKind::Private as u8 {
                    continue;
                }
                let prefix = [1, kind];
                if snapshot
                    .column_page(&prefix, &prefix, 1)?
                    .next()
                    .transpose()?
                    .is_some()
                {
                    return Err(invalid("column keys without MVCC metadata"));
                }
            }
            Ok(None)
        }
        _ => Err(invalid("incomplete column MVCC metadata")),
    }
}

fn txn_key(id: u64) -> Vec<u8> {
    [b"\x01\x09\x03".as_slice(), &id.to_be_bytes()].concat()
}
fn generation_key(scope: u64) -> Vec<u8> {
    [b"\x01\x09\x04".as_slice(), &scope.to_be_bytes()].concat()
}

enum ReadSnapshot<'a> {
    Owned(ReadTransaction),
    Borrowed(&'a ReadTransaction),
}

impl ReadSnapshot<'_> {
    fn get(&self) -> &ReadTransaction {
        match self {
            Self::Owned(snapshot) => snapshot,
            Self::Borrowed(snapshot) => snapshot,
        }
    }
}

/// A snapshot and its logical watermark are acquired from the same physical view.
pub(crate) struct ReadView<'a> {
    snapshot: ReadSnapshot<'a>,
    pub(crate) read_seq: u64,
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) catalog_root: u64,
}

impl ReadView<'static> {
    pub(crate) fn from_snapshot(snapshot: ReadTransaction) -> io::Result<Self> {
        Self::bind(ReadSnapshot::Owned(snapshot))
    }
}

impl<'a> ReadView<'a> {
    /// Bind column metadata to the read snapshot already selected by SQL.
    pub(crate) fn borrow_snapshot(snapshot: &'a ReadTransaction) -> io::Result<Self> {
        Self::borrow_snapshot_with_io(snapshot, None)
    }

    pub(crate) fn borrow_snapshot_with_io(
        snapshot: &'a ReadTransaction,
        io: Option<&crate::rocks::ScanIo<'_>>,
    ) -> io::Result<Self> {
        let read_metadata = |key| {
            let bytes = snapshot
                .column_get_bounded_with_io(key, 8, io)
                .map_err(|error| {
                    if error.kind() == io::ErrorKind::InvalidData {
                        invalid("invalid column commit metadata length")
                    } else {
                        error
                    }
                })?;
            read_u64(bytes)
        };
        let read_seq =
            read_metadata(WATERMARK)?.ok_or_else(|| invalid("missing column commit watermark"))?;
        let catalog_root =
            read_metadata(ROOT)?.ok_or_else(|| invalid("missing column catalog root"))?;
        Ok(Self {
            snapshot: ReadSnapshot::Borrowed(snapshot),
            read_seq,
            catalog_root,
        })
    }

    pub(crate) fn borrow_named_snapshot_baseline(
        snapshot: &'a ReadTransaction,
    ) -> io::Result<Self> {
        match gc_watermark(snapshot)? {
            Some(_) => Self::borrow_snapshot(snapshot),
            None => Ok(Self {
                snapshot: ReadSnapshot::Borrowed(snapshot),
                read_seq: 0,
                catalog_root: 0,
            }),
        }
    }

    fn bind(snapshot: ReadSnapshot<'a>) -> io::Result<Self> {
        let read_seq = read_u64(snapshot.get().column_get(WATERMARK)?)?
            .ok_or_else(|| invalid("missing column commit watermark"))?;
        let catalog_root = read_u64(snapshot.get().column_get(ROOT)?)?
            .ok_or_else(|| invalid("missing column catalog root"))?;
        Ok(Self {
            snapshot,
            read_seq,
            catalog_root,
        })
    }

    pub(crate) fn snapshot(&self) -> &ReadTransaction {
        self.snapshot.get()
    }

    /// Resolve a transaction result in the same snapshot used to inspect its
    /// published catalog. After an uncertain sync the database must be reopened.
    #[cfg(test)]
    pub(crate) fn committed_transaction(&self, id: u64) -> io::Result<Option<u64>> {
        let result = read_u64(self.snapshot().column_get(txn_key(id))?)?;
        if result.is_some_and(|seq| seq == 0 || seq > self.read_seq) {
            return Err(invalid("column transaction result exceeds watermark"));
        }
        Ok(result)
    }

    #[cfg(test)]
    pub(crate) fn visible(&self, begin: u64, end: Option<u64>) -> bool {
        begin <= self.read_seq && end.is_none_or(|end| self.read_seq < end)
    }
}

#[derive(Clone, Copy)]
#[cfg(test)]
pub(crate) enum Isolation {
    ReadCommitted,
    Snapshot,
}

/// The caller retains this for the entire SQL transaction. RC views last for
/// one statement, whereas SI keeps the original physical view and watermark.
#[cfg(test)]
pub(crate) struct SessionViews {
    isolation: Isolation,
    snapshot: Option<ReadView<'static>>,
}

#[cfg(test)]
impl SessionViews {
    #[cfg(test)]
    pub(crate) fn begin(publisher: &Publisher<'_>, isolation: Isolation) -> io::Result<Self> {
        let snapshot = match isolation {
            Isolation::Snapshot => Some(publisher.read_view()?),
            Isolation::ReadCommitted => None,
        };
        Ok(Self {
            isolation,
            snapshot,
        })
    }

    #[cfg(test)]
    pub(crate) fn statement<'a>(
        &'a mut self,
        publisher: &Publisher<'_>,
    ) -> io::Result<&'a ReadView<'static>> {
        if matches!(self.isolation, Isolation::ReadCommitted) || self.snapshot.is_none() {
            self.snapshot = Some(publisher.read_view()?);
        }
        Ok(self.snapshot.as_ref().expect("view was initialized"))
    }
}

/// Layout guard and its replacement, stored atomically with the publication.
#[derive(Clone, Copy)]
pub(crate) struct Generation {
    pub(crate) scope: u64,
    pub(crate) expected: u64,
    pub(crate) next: u64,
}

pub(crate) enum CommitOutcome {
    Committed(#[allow(dead_code)] u64),
    Rejected(io::Error),
    /// A commit error does not prove that RocksDB failed to persist the batch.
    Unknown(io::Error),
}

pub(crate) struct Publisher<'a> {
    /// Tests open a publisher to read and publish. Production uses the associated functions.
    #[cfg(test)]
    db: &'a Database,
    #[cfg(not(test))]
    _marker: std::marker::PhantomData<&'a Database>,
}

impl<'a> Publisher<'a> {
    /// Initialize the metadata before any column-engine reader is opened.
    #[cfg(test)]
    pub(crate) fn open(db: &'a Database) -> io::Result<Self> {
        let tx = db.begin_write()?;
        Self::initialize_in(&tx)?;
        tx.commit()?;
        Ok(Self { db })
    }

    /// Stage initialization in the existing SQL writer, so initialization can
    /// share the DDL commit boundary without acquiring another writer lease.
    pub(crate) fn initialize_in(tx: &WriteTransaction) -> io::Result<()> {
        let marker = tx.column_lock(INITIALIZED)?;
        let watermark = read_u64(tx.column_get(WATERMARK)?)?;
        let root = read_u64(tx.column_get(ROOT)?)?;
        match (marker.as_deref(), watermark, root) {
            (None, None, None) => {
                tx.column_put(INITIALIZED, [1])?;
                tx.column_put(WATERMARK, 0u64.to_be_bytes())?;
                tx.column_put(ROOT, 0u64.to_be_bytes())?;
            }
            (Some([1]), Some(_), Some(_)) => {}
            _ => return Err(invalid("incomplete column MVCC metadata")),
        }
        Ok(())
    }

    #[cfg(test)]
    pub(crate) fn read_view(&self) -> io::Result<ReadView<'static>> {
        ReadView::from_snapshot(self.db.begin_read()?)
    }

    pub(crate) fn current_watermark_in(tx: &WriteTransaction) -> io::Result<u64> {
        read_u64(tx.column_get(WATERMARK)?)?
            .ok_or_else(|| invalid("missing column commit watermark"))
    }

    pub(crate) fn current_generation_in(tx: &WriteTransaction, scope: u64) -> io::Result<u64> {
        Ok(read_u64(tx.column_get(generation_key(scope))?)?.unwrap_or(0))
    }

    /// After an unknown commit result, reopen the database before resolving
    /// the original transaction ID. An I/O failure can leave a visible
    /// in-memory write without a confirmed WAL sync.
    #[cfg(test)]
    pub(crate) fn resolve(&self, id: u64) -> io::Result<Option<u64>> {
        self.read_view()?.committed_transaction(id)
    }

    #[cfg(test)]
    pub(crate) fn publish(
        &self,
        id: u64,
        generation: Option<Generation>,
        root: Option<u64>,
        apply: impl FnOnce(&WriteTransaction, u64) -> io::Result<()>,
    ) -> CommitOutcome {
        match self.db.begin_write() {
            Ok(tx) => Self::publish_in(tx, id, generation, root, apply),
            Err(error) => CommitOutcome::Rejected(error),
        }
    }

    /// Commit through the SQL owner's existing RocksDB transaction. The
    /// commit gate serializes version assignment through WAL commit.
    /// The callback may use this transaction only, with bounded changes and
    /// all necessary SQL conflict locks held by the caller. Retry uses
    /// the original ID only for a retry of the same logical transaction. If it
    /// already committed, the entire supplied transaction is discarded, including
    /// all writes staged before this call; the callback is not run. Never reuse an
    /// ID for different business writes. SQL allocates fresh transaction IDs from
    /// the durable monotonic column identity reservation before publication.
    pub(crate) fn publish_in(
        tx: WriteTransaction,
        id: u64,
        generation: Option<Generation>,
        root: Option<u64>,
        apply: impl FnOnce(&WriteTransaction, u64) -> io::Result<()>,
    ) -> CommitOutcome {
        Self::publish_checked_in(tx, id, generation, root, None, apply, || {})
    }

    pub(crate) fn publish_in_with_unknown(
        tx: WriteTransaction,
        id: u64,
        generation: Option<Generation>,
        root: Option<u64>,
        apply: impl FnOnce(&WriteTransaction, u64) -> io::Result<()>,
        on_unknown: impl FnOnce(),
    ) -> CommitOutcome {
        Self::publish_checked_in(tx, id, generation, root, None, apply, on_unknown)
    }

    /// Publish objects encoded with a predetermined sequence only if the
    /// sequence still matches under the commit lock.
    pub(crate) fn publish_bulk_in(
        tx: WriteTransaction,
        id: u64,
        generation: Option<Generation>,
        expected_seq: u64,
        on_unknown: impl FnOnce(),
        apply: impl FnOnce(&WriteTransaction, u64) -> io::Result<()>,
    ) -> CommitOutcome {
        Self::publish_checked_in(
            tx,
            id,
            generation,
            None,
            Some(expected_seq),
            apply,
            on_unknown,
        )
    }

    /// Publish a replacement spanning several independently guarded layouts.
    /// The caller owns the staged objects until this outcome is known.
    pub(crate) fn publish_restore_in(
        tx: WriteTransaction,
        id: u64,
        generations: &[Generation],
        expected_seq: u64,
        apply: impl FnOnce(&WriteTransaction, u64) -> io::Result<()>,
        on_unknown: impl FnOnce(),
    ) -> CommitOutcome {
        Self::publish_checked_many_in(
            tx,
            id,
            generations,
            None,
            Some(expected_seq),
            apply,
            (
                || {
                    #[cfg(feature = "restore-crash-test")]
                    restore_crash_checkpoint("before_commit");
                },
                on_unknown,
            ),
        )
    }

    fn publish_checked_in(
        tx: WriteTransaction,
        id: u64,
        generation: Option<Generation>,
        root: Option<u64>,
        expected_seq: Option<u64>,
        apply: impl FnOnce(&WriteTransaction, u64) -> io::Result<()>,
        on_unknown: impl FnOnce(),
    ) -> CommitOutcome {
        Self::publish_checked_many_in(
            tx,
            id,
            generation.as_slice(),
            root,
            expected_seq,
            apply,
            (|| {}, on_unknown),
        )
    }

    fn publish_checked_many_in(
        tx: WriteTransaction,
        id: u64,
        generations: &[Generation],
        root: Option<u64>,
        expected_seq: Option<u64>,
        apply: impl FnOnce(&WriteTransaction, u64) -> io::Result<()>,
        (before_commit, on_unknown): (impl FnOnce(), impl FnOnce()),
    ) -> CommitOutcome {
        match tx.with_commit_lock(|tx| {
            let seq =
                match Self::prepare_columns_many(&tx, id, generations, root, expected_seq, apply) {
                    Ok((seq, false)) => return CommitOutcome::Committed(seq),
                    Ok((seq, true)) => seq,
                    Err(error) => return CommitOutcome::Rejected(error),
                };
            before_commit();
            match tx.commit_locked_with_unknown(on_unknown) {
                Ok(()) => CommitOutcome::Committed(seq),
                Err(crate::rocks::CommitFailure::Rejected(error)) => CommitOutcome::Rejected(error),
                Err(crate::rocks::CommitFailure::Unknown(error)) => CommitOutcome::Unknown(error),
            }
        }) {
            Ok(outcome) => outcome,
            Err(error) => CommitOutcome::Rejected(error),
        }
    }

    /// Prepare the durable writes under the caller's existing commit lock.
    /// A prior result leaves the supplied transaction unapplied.
    #[cfg(test)]
    pub(crate) fn prepare_in(
        tx: &WriteTransaction,
        id: u64,
        generation: Option<Generation>,
        root: Option<u64>,
        expected_seq: Option<u64>,
        apply: impl FnOnce(&WriteTransaction, u64) -> io::Result<()>,
    ) -> io::Result<(u64, bool)> {
        Self::prepare_columns(tx, id, generation, root, expected_seq, apply)
    }

    #[cfg(test)]
    pub(super) fn prepare_columns<C: PublicationColumns>(
        tx: &C,
        id: u64,
        generation: Option<Generation>,
        root: Option<u64>,
        expected_seq: Option<u64>,
        apply: impl FnOnce(&C, u64) -> io::Result<()>,
    ) -> io::Result<(u64, bool)> {
        Self::prepare_columns_many(tx, id, generation.as_slice(), root, expected_seq, apply)
    }

    fn prepare_columns_many<C: PublicationColumns>(
        tx: &C,
        id: u64,
        generations: &[Generation],
        root: Option<u64>,
        expected_seq: Option<u64>,
        apply: impl FnOnce(&C, u64) -> io::Result<()>,
    ) -> io::Result<(u64, bool)> {
        let current = read_u64(tx.lock(WATERMARK)?)?
            .ok_or_else(|| invalid("missing column commit watermark"))?;
        let result_key = txn_key(id);
        if let Some(existing) = read_u64(tx.get(&result_key)?)? {
            if existing == 0 || existing > current {
                return Err(invalid("column transaction result exceeds watermark"));
            }
            if expected_seq.is_some_and(|expected| expected != existing) {
                return Err(io::Error::other("column bulk commit sequence conflict"));
            }
            return Ok((existing, false));
        }
        let mut seen = std::collections::BTreeSet::new();
        for generation in generations {
            if !seen.insert(generation.scope) {
                return Err(invalid("duplicate column layout generation guard"));
            }
            let key = generation_key(generation.scope);
            let actual = read_u64(tx.get(&key)?)?.unwrap_or(0);
            if actual != generation.expected || generation.next <= actual {
                return Err(io::Error::other("column layout generation conflict"));
            }
        }
        let seq = current
            .checked_add(1)
            .ok_or_else(|| invalid("column commit sequence exhausted"))?;
        if expected_seq.is_some_and(|expected| expected != seq) {
            return Err(io::Error::other("column bulk commit sequence conflict"));
        }
        apply(tx, seq)?;
        for generation in generations {
            tx.put(
                &generation_key(generation.scope),
                &generation.next.to_be_bytes(),
            )?;
        }
        if let Some(root) = root {
            tx.put(ROOT, &root.to_be_bytes())?;
        }
        tx.put(WATERMARK, &seq.to_be_bytes())?;
        tx.put(&result_key, &seq.to_be_bytes())?;
        Ok((seq, true))
    }
}

// Explicitly instrumented test binaries park the RESTORE worker at this
// boundary so the test can stop the service before the SQL acknowledgment.
#[cfg(feature = "restore-crash-test")]
pub(crate) fn restore_crash_checkpoint(stage: &str) {
    if std::env::var("MORS_RESTORE_CRASH_STAGE").as_deref() == Ok(stage) {
        eprintln!("MORS_RESTORE_CRASH operation=RESTORE stage={stage}");
        loop {
            std::thread::park();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::kv::{ReadableTable, TableDefinition, backends::InMemoryBackend};
    use std::sync::atomic::{AtomicUsize, Ordering};

    const DATA: TableDefinition<&str, u64> = TableDefinition::new("column_mvcc_test_data");
    const INDEX: TableDefinition<&str, u64> = TableDefinition::new("column_mvcc_test_index");

    fn memory_db() -> Database {
        Database::builder()
            .create_with_backend(InMemoryBackend::new())
            .unwrap()
    }

    fn committed(outcome: CommitOutcome) -> u64 {
        match outcome {
            CommitOutcome::Committed(seq) => seq,
            CommitOutcome::Rejected(error) | CommitOutcome::Unknown(error) => panic!("{error}"),
        }
    }

    #[test]
    fn restore_publication_checks_all_generations_before_applying() {
        let db = memory_db();
        let publisher = Publisher::open(&db).unwrap();
        let guards = [
            Generation {
                scope: 10,
                expected: 0,
                next: 1,
            },
            Generation {
                scope: 20,
                expected: 1,
                next: 2,
            },
        ];
        let tx = db.begin_write().unwrap();
        assert!(matches!(
            Publisher::publish_restore_in(
                tx,
                100,
                &guards,
                1,
                |_, _| panic!("stale guard must reject before apply"),
                || panic!("rejection is not unknown")
            ),
            CommitOutcome::Rejected(_)
        ));
        assert_eq!(publisher.read_view().unwrap().read_seq, 0);
        let tx = db.begin_write().unwrap();
        assert_eq!(Publisher::current_generation_in(&tx, 10).unwrap(), 0);
        drop(tx);

        let guards = [
            Generation {
                scope: 10,
                expected: 0,
                next: 1,
            },
            Generation {
                scope: 20,
                expected: 0,
                next: 1,
            },
        ];
        let tx = db.begin_write().unwrap();
        assert_eq!(
            committed(Publisher::publish_restore_in(
                tx,
                101,
                &guards,
                1,
                |tx, seq| {
                    tx.open_table(DATA)?.insert("restore", seq)?;
                    Ok(())
                },
                || panic!("unexpected unknown")
            )),
            1
        );
        let tx = db.begin_write().unwrap();
        assert_eq!(Publisher::current_generation_in(&tx, 10).unwrap(), 1);
        assert_eq!(Publisher::current_generation_in(&tx, 20).unwrap(), 1);
        drop(tx);
        assert_eq!(publisher.resolve(101).unwrap(), Some(1));

        let duplicate = [
            Generation {
                scope: 10,
                expected: 1,
                next: 2,
            },
            Generation {
                scope: 10,
                expected: 1,
                next: 2,
            },
        ];
        let tx = db.begin_write().unwrap();
        assert!(matches!(
            Publisher::publish_restore_in(
                tx,
                102,
                &duplicate,
                2,
                |_, _| panic!("duplicate guard must reject"),
                || {}
            ),
            CommitOutcome::Rejected(_)
        ));
        assert_eq!(publisher.read_view().unwrap().read_seq, 1);
    }

    #[test]
    fn bulk_publication_checks_sequence_before_applying() {
        let db = memory_db();
        let publisher = Publisher::open(&db).unwrap();
        let tx = db.begin_write().unwrap();
        assert!(matches!(
            Publisher::publish_bulk_in(
                tx,
                1,
                None,
                2,
                || {},
                |_, _| { panic!("stale bulk object must not be applied") }
            ),
            CommitOutcome::Rejected(_)
        ));
        assert_eq!(publisher.read_view().unwrap().read_seq, 0);
        let tx = db.begin_write().unwrap();
        assert_eq!(
            committed(Publisher::publish_bulk_in(
                tx,
                1,
                None,
                1,
                || {},
                |tx, seq| {
                    tx.open_table(DATA)?.insert("bulk-sequence", seq)?;
                    Ok(())
                }
            )),
            1
        );
        let tx = db.begin_write().unwrap();
        assert!(matches!(
            Publisher::publish_bulk_in(
                tx,
                1,
                None,
                2,
                || {},
                |_, _| { panic!("mismatched retry must not be applied") }
            ),
            CommitOutcome::Rejected(_)
        ));
        let tx = db.begin_write().unwrap();
        assert_eq!(
            committed(Publisher::publish_bulk_in(
                tx,
                1,
                None,
                1,
                || {},
                |_, _| { panic!("committed retry must not be applied twice") }
            )),
            1
        );
        let tx = db.begin_write().unwrap();
        assert!(matches!(
            Publisher::publish_bulk_in(
                tx,
                2,
                None,
                1,
                || {},
                |_, _| { panic!("intervening publication must invalidate encoded objects") }
            ),
            CommitOutcome::Rejected(_)
        ));
        assert_eq!(publisher.read_view().unwrap().read_seq, 1);
    }

    #[test]
    fn unbound_physical_snapshot_pins_watermark() {
        let db = Database::builder()
            .create_with_backend(crate::kv::backends::InMemoryBackend::new())
            .unwrap();
        let publisher = Publisher::open(&db).unwrap();
        assert_eq!(safe_reclamation_watermark(&db).unwrap(), 0);
        let unbound = db.begin_read().unwrap();
        assert!(matches!(
            publisher.publish(1, None, None, |_, _| Ok(())),
            CommitOutcome::Committed(1)
        ));
        assert_eq!(safe_reclamation_watermark(&db).unwrap(), 0);
        let bound = ReadView::borrow_snapshot(&unbound).unwrap();
        assert_eq!(bound.read_seq, 0);
        drop(bound);
        drop(unbound);
        assert_eq!(safe_reclamation_watermark(&db).unwrap(), 1);
    }

    #[test]
    fn atomic_publication_snapshot_and_idempotent_retry() {
        let db = memory_db();
        let publisher = Publisher::open(&db).unwrap();
        let before = publisher.read_view().unwrap();
        assert_eq!(before.read_seq, 0);
        let seq = committed(publisher.publish(
            42,
            Some(Generation {
                scope: 1,
                expected: 0,
                next: 1,
            }),
            Some(7),
            |tx, seq| {
                tx.open_table(DATA)?.insert("row", seq)?;
                tx.open_table(INDEX)?.insert("key", seq)?;
                Ok(())
            },
        ));
        assert_eq!(seq, 1);
        let after = publisher.read_view().unwrap();
        assert_eq!((after.read_seq, after.catalog_root), (1, 7));
        assert_eq!(
            after
                .snapshot()
                .open_table(DATA)
                .unwrap()
                .get("row")
                .unwrap()
                .unwrap()
                .value(),
            1
        );
        assert_eq!(
            after
                .snapshot()
                .open_table(INDEX)
                .unwrap()
                .get("key")
                .unwrap()
                .unwrap()
                .value(),
            1
        );
        assert!(before.snapshot().open_table(DATA).is_err());
        assert_eq!(before.catalog_root, 0);
        assert!(before.visible(0, Some(1)));
        assert!(!after.visible(0, Some(1)));
        let calls = AtomicUsize::new(0);
        assert_eq!(
            committed(publisher.publish(42, None, None, |_, _| {
                calls.fetch_add(1, Ordering::SeqCst);
                Ok(())
            })),
            1
        );
        assert_eq!(calls.load(Ordering::SeqCst), 0);
        assert_eq!(publisher.resolve(42).unwrap(), Some(1));
        assert_eq!(publisher.read_view().unwrap().read_seq, 1);
    }

    #[test]
    fn existing_snapshot_retains_old_row_and_index() {
        let db = memory_db();
        let publisher = Publisher::open(&db).unwrap();
        committed(publisher.publish(1, None, Some(10), |tx, seq| {
            tx.open_table(DATA)?.insert("row", seq)?;
            tx.open_table(INDEX)?.insert("key", seq)?;
            Ok(())
        }));
        let old = publisher.read_view().unwrap();
        committed(publisher.publish(2, None, Some(11), |tx, seq| {
            tx.open_table(DATA)?.insert("row", seq)?;
            tx.open_table(INDEX)?.insert("key", seq)?;
            Ok(())
        }));
        let new = publisher.read_view().unwrap();
        for (view, seq, root) in [(&old, 1, 10), (&new, 2, 11)] {
            assert_eq!((view.read_seq, view.catalog_root), (seq, root));
            assert_eq!(
                view.snapshot()
                    .open_table(DATA)
                    .unwrap()
                    .get("row")
                    .unwrap()
                    .unwrap()
                    .value(),
                seq
            );
            assert_eq!(
                view.snapshot()
                    .open_table(INDEX)
                    .unwrap()
                    .get("key")
                    .unwrap()
                    .unwrap()
                    .value(),
                seq
            );
        }
    }

    #[test]
    fn rejected_write_and_stale_generation_leave_no_publication() {
        let db = memory_db();
        let publisher = Publisher::open(&db).unwrap();
        let outcome = publisher.publish(1, None, None, |tx, _| {
            tx.open_table(DATA)?.insert("row", 2)?;
            tx.open_table(INDEX)?.insert("key", 2)?;
            Err(io::Error::other("injected before commit"))
        });
        assert!(matches!(outcome, CommitOutcome::Rejected(_)));
        assert_eq!(publisher.resolve(1).unwrap(), None);
        assert_eq!(publisher.read_view().unwrap().read_seq, 0);
        committed(publisher.publish(
            2,
            Some(Generation {
                scope: 4,
                expected: 0,
                next: 1,
            }),
            None,
            |_, _| Ok(()),
        ));
        let outcome = publisher.publish(
            3,
            Some(Generation {
                scope: 4,
                expected: 0,
                next: 2,
            }),
            None,
            |_, _| panic!("stale generation applied"),
        );
        assert!(matches!(outcome, CommitOutcome::Rejected(_)));
        assert_eq!(publisher.resolve(3).unwrap(), None);
        assert_eq!(publisher.read_view().unwrap().read_seq, 1);
    }

    #[test]
    fn existing_metadata_cannot_be_silently_reinitialized() {
        let db = memory_db();
        Publisher::open(&db).unwrap();
        let tx = db.begin_write().unwrap();
        {
            tx.column_delete(WATERMARK).unwrap();
            tx.column_delete(ROOT).unwrap();
        }
        tx.commit().unwrap();
        assert_eq!(
            Publisher::open(&db).err().unwrap().kind(),
            io::ErrorKind::InvalidData
        );
    }

    #[test]
    fn damaged_transaction_record_is_not_accepted_as_committed() {
        let db = memory_db();
        let publisher = Publisher::open(&db).unwrap();
        let tx = db.begin_write().unwrap();
        tx.column_put(txn_key(5), 9u64.to_be_bytes()).unwrap();
        tx.commit().unwrap();
        assert_eq!(
            publisher.resolve(5).unwrap_err().kind(),
            io::ErrorKind::InvalidData
        );
        assert!(matches!(
            publisher.publish(5, None, None, |_, _| panic!("damaged record applied")),
            CommitOutcome::Rejected(_)
        ));
        assert_eq!(publisher.read_view().unwrap().read_seq, 0);
    }

    #[test]
    fn statement_views_obey_isolation() {
        let db = memory_db();
        let publisher = Publisher::open(&db).unwrap();
        let mut rc = SessionViews::begin(&publisher, Isolation::ReadCommitted).unwrap();
        let mut si = SessionViews::begin(&publisher, Isolation::Snapshot).unwrap();
        assert_eq!(rc.statement(&publisher).unwrap().read_seq, 0);
        assert_eq!(si.statement(&publisher).unwrap().read_seq, 0);
        committed(publisher.publish(1, None, None, |_, _| Ok(())));
        assert_eq!(rc.statement(&publisher).unwrap().read_seq, 1);
        assert_eq!(si.statement(&publisher).unwrap().read_seq, 0);
    }

    #[test]
    fn existing_sql_snapshot_binds_its_own_watermark_and_root() {
        let db = memory_db();
        let publisher = Publisher::open(&db).unwrap();
        let sql_snapshot = db.begin_read().unwrap();
        committed(publisher.publish(1, None, Some(7), |_, _| Ok(())));
        let old = ReadView::from_snapshot(sql_snapshot).unwrap();
        let new = publisher.read_view().unwrap();
        assert_eq!((old.read_seq, old.catalog_root), (0, 0));
        assert_eq!((new.read_seq, new.catalog_root), (1, 7));
    }

    #[test]
    fn concurrent_candidates_cannot_both_replace_generation() {
        let db = memory_db();
        Publisher::open(&db).unwrap();
        let gate = std::sync::Barrier::new(2);
        let outcomes = std::thread::scope(|scope| {
            let run = |id| {
                gate.wait();
                Publisher::open(&db).unwrap().publish(
                    id,
                    Some(Generation {
                        scope: 9,
                        expected: 0,
                        next: 1,
                    }),
                    None,
                    |tx, seq| {
                        tx.open_table(DATA)?.insert("row", seq)?;
                        Ok(())
                    },
                )
            };
            let a = scope.spawn(move || run(1));
            let b = scope.spawn(move || run(2));
            [a.join().unwrap(), b.join().unwrap()]
        });
        assert_eq!(
            outcomes
                .iter()
                .filter(|o| matches!(o, CommitOutcome::Committed(1)))
                .count(),
            1
        );
        assert_eq!(
            outcomes
                .iter()
                .filter(|o| matches!(o, CommitOutcome::Rejected(_)))
                .count(),
            1
        );
        assert_eq!(
            Publisher::open(&db).unwrap().read_view().unwrap().read_seq,
            1
        );
    }

    #[test]
    fn reopen_resolves_completed_commit_and_retry_is_not_reapplied() {
        let dir = std::env::temp_dir().join(format!(
            "mors-column-mvcc-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        {
            let db = Database::builder().create(&dir).unwrap();
            let publisher = Publisher::open(&db).unwrap();
            assert_eq!(
                committed(publisher.publish(77, None, Some(4), |tx, seq| {
                    tx.open_table(DATA)?.insert("row", seq)?;
                    tx.open_table(INDEX)?.insert("key", seq)?;
                    Ok(())
                })),
                1
            );
        }
        {
            let db = Database::builder().open(&dir).unwrap();
            let publisher = Publisher::open(&db).unwrap();
            assert_eq!(publisher.resolve(77).unwrap(), Some(1));
            assert_eq!(
                committed(publisher.publish(77, None, None, |_, _| panic!("retry applied"))),
                1
            );
            let view = publisher.read_view().unwrap();
            assert_eq!((view.read_seq, view.catalog_root), (1, 4));
            assert_eq!(
                view.snapshot()
                    .open_table(DATA)
                    .unwrap()
                    .get("row")
                    .unwrap()
                    .unwrap()
                    .value(),
                1
            );
            assert_eq!(
                view.snapshot()
                    .open_table(INDEX)
                    .unwrap()
                    .get("key")
                    .unwrap()
                    .unwrap()
                    .value(),
                1
            );
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn catalog_column_and_index_share_existing_transaction() {
        use super::super::{column_catalog as catalog, column_format as format};
        use crate::types::{Cell, Field, Kind};

        let dir = std::env::temp_dir().join(format!(
            "mors-column-atomic-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let schema = catalog::SchemaVersion::new(
            7,
            vec![
                serde_json::from_value::<Field>(serde_json::json!({
                    "name": "value", "kind": "Uint64", "nullable": true
                }))
                .unwrap(),
            ],
            vec![],
        )
        .unwrap();
        let column_key = format::column_key(1, 2, 3, 2);
        let sorted = format::sort_key(&[Kind::Uint64], &[Cell::UInt(42)]).unwrap();
        let index_key = format::index_key(1, 2, 4, &sorted, 5, 1);
        let stage = |tx: &WriteTransaction, seq| -> io::Result<()> {
            catalog::create(tx, 1, 2, &schema)?;
            let column_values = [
                vec![Cell::UInt(5), Cell::UInt(6)],
                vec![Cell::UInt(seq), Cell::UInt(seq)],
                vec![Cell::UInt(42), Cell::Null],
            ];
            let mut columns = Vec::new();
            for (id, values) in column_values.iter().enumerate() {
                let encoded = format::encode_column(&Kind::Uint64, 7, values)
                    .map_err(|error| io::Error::other(error.message))?;
                let column_id = id as u32;
                tx.column_put(format::column_key(1, 2, 3, column_id), &encoded.bytes)?;
                columns.push(catalog::ColumnRef {
                    column_id,
                    bytes: encoded.bytes.len() as u64,
                    checksum: crc32fast::hash(&encoded.bytes),
                });
            }
            let block = catalog::BlockMeta {
                block_id: 3,
                schema_version: 7,
                rows: 2,
                encoded_bytes: columns.iter().map(|column| column.bytes).sum(),
                block_indexed: false,
                primary_columns: Vec::new(),
                min_row_id: None,
                max_row_id: None,
                min_sort_key: None,
                max_sort_key: None,
                coverage_token: None,
                statistics: None,
                filter: None,
                column_statistics: Vec::new(),
                columns,
            };
            catalog::publish(tx, 1, 2, 0, &schema, &[block])?;
            tx.column_put(&index_key, 3u64.to_be_bytes())?;
            Ok(())
        };
        {
            let db = Database::builder().create(&dir).unwrap();
            {
                let tx = db.begin_write().unwrap();
                tx.open_table(crate::storage::FORMAT)
                    .unwrap()
                    .insert("version", crate::storage::STORAGE_FORMAT_VERSION)
                    .unwrap();
                tx.commit().unwrap();
            }
            let publisher = Publisher::open(&db).unwrap();
            let before = publisher.read_view().unwrap();
            let tx = db.begin_write().unwrap();
            tx.open_table(DATA).unwrap().insert("row", 5).unwrap();
            assert!(matches!(
                Publisher::publish_in(tx, 40, None, None, |tx, seq| {
                    stage(tx, seq)?;
                    Err(io::Error::other("reject staged column publication"))
                }),
                CommitOutcome::Rejected(_)
            ));
            let rejected = publisher.read_view().unwrap();
            assert_eq!(rejected.read_seq, 0);
            assert!(rejected.snapshot().open_table(DATA).is_err());
            assert!(
                rejected
                    .snapshot()
                    .column_get(&column_key)
                    .unwrap()
                    .is_none()
            );
            assert!(
                rejected
                    .snapshot()
                    .column_get(&index_key)
                    .unwrap()
                    .is_none()
            );
            assert!(catalog::catalog_snapshot(rejected.snapshot(), 1, 2).is_err());
            assert_eq!(publisher.resolve(40).unwrap(), None);
            let tx = db.begin_write().unwrap();
            tx.open_table(DATA).unwrap().insert("row", 5).unwrap();
            assert_eq!(
                committed(Publisher::publish_in(tx, 41, None, Some(1), stage)),
                1
            );
            assert!(catalog::catalog_snapshot(before.snapshot(), 1, 2).is_err());
            assert!(before.snapshot().column_get(&index_key).unwrap().is_none());
        }
        {
            let db = Database::builder().open(&dir).unwrap();
            let publisher = Publisher::open(&db).unwrap();
            assert_eq!(publisher.resolve(41).unwrap(), Some(1));
            let duplicate = db.begin_write().unwrap();
            duplicate
                .column_put(&index_key, b"should be discarded")
                .unwrap();
            assert_eq!(
                committed(Publisher::publish_in(duplicate, 41, None, None, |_, _| {
                    panic!("retry reapplied catalog")
                })),
                1,
            );
            let after = publisher.read_view().unwrap();
            assert_eq!((after.read_seq, after.catalog_root), (1, 1));
            let snapshot = after.snapshot();
            let catalog = catalog::catalog_snapshot(snapshot, 1, 2).unwrap();
            assert_eq!(catalog.generation, 1);
            let page = catalog.block_pages().next_page(1).unwrap();
            assert_eq!(
                snapshot.column_get(&index_key).unwrap().unwrap(),
                3u64.to_be_bytes()
            );
            let payload =
                catalog::read_column(snapshot, 1, 2, 3, &page[0].columns[2], 1024).unwrap();
            assert_eq!(payload, format::FIXTURE_U64_COLUMN);
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn process_kill_before_and_after_publication() {
        const CHILD: &str = "MORS_COLUMN_MVCC_KILL_CHILD";
        const ROOT: &str = "MORS_COLUMN_MVCC_KILL_ROOT";
        if let Ok(mode) = std::env::var(CHILD) {
            let root = std::path::PathBuf::from(std::env::var_os(ROOT).unwrap());
            let db = Database::builder().create(root.join("db")).unwrap();
            let publisher = Publisher::open(&db).unwrap();
            let hold = || -> ! {
                std::fs::write(root.join("ready"), b"ready").unwrap();
                loop {
                    std::thread::park();
                }
            };
            let outcome = publisher.publish(91, None, Some(6), |tx, seq| {
                tx.open_table(DATA)?.insert("row", seq)?;
                tx.open_table(INDEX)?.insert("key", seq)?;
                if mode == "before" {
                    hold();
                }
                Ok(())
            });
            assert_eq!(committed(outcome), 1);
            hold();
        }
        for mode in ["before", "after"] {
            let root = std::env::temp_dir().join(format!(
                "mors-column-mvcc-kill-{}-{}-{}",
                std::process::id(),
                mode,
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
            ));
            std::fs::create_dir(&root).unwrap();
            let mut child = std::process::Command::new(std::env::current_exe().unwrap())
                .arg("--exact")
                .arg("storage::column_mvcc::tests::process_kill_before_and_after_publication")
                .env(CHILD, mode)
                .env(ROOT, &root)
                .spawn()
                .unwrap();
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
            while !root.join("ready").exists() && std::time::Instant::now() < deadline {
                if let Some(status) = child.try_wait().unwrap() {
                    panic!("child exited before fault point: {status}");
                }
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            let reached = root.join("ready").exists();
            child.kill().unwrap();
            child.wait().unwrap();
            assert!(reached, "child did not reach fault point");
            {
                let db = Database::builder().open(root.join("db")).unwrap();
                let publisher = Publisher::open(&db).unwrap();
                let view = publisher.read_view().unwrap();
                if mode == "before" {
                    assert_eq!(publisher.resolve(91).unwrap(), None);
                    assert_eq!((view.read_seq, view.catalog_root), (0, 0));
                    assert!(view.snapshot().open_table(DATA).is_err());
                    assert!(view.snapshot().open_table(INDEX).is_err());
                } else {
                    assert_eq!(publisher.resolve(91).unwrap(), Some(1));
                    assert_eq!((view.read_seq, view.catalog_root), (1, 6));
                    assert_eq!(
                        view.snapshot()
                            .open_table(DATA)
                            .unwrap()
                            .get("row")
                            .unwrap()
                            .unwrap()
                            .value(),
                        1
                    );
                    assert_eq!(
                        view.snapshot()
                            .open_table(INDEX)
                            .unwrap()
                            .get("key")
                            .unwrap()
                            .unwrap()
                            .value(),
                        1
                    );
                    assert_eq!(
                        committed(
                            publisher.publish(91, None, None, |_, _| panic!("retry applied"))
                        ),
                        1
                    );
                }
            }
            std::fs::remove_dir_all(root).unwrap();
        }
    }
}
