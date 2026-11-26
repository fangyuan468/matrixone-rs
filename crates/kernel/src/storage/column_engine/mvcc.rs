//! Transaction publication primitives for the column engine.
//!
//! All column-engine publications must use the exclusive RocksDB writer lease.
//! Callers must retain the SQL lock owner's conflict locks through publication;
//! this module does not acquire or replace those locks.

// Integration owns the first production callers and removes this allowance.
#![allow(dead_code)]
use crate::kv::{
    Database, ReadTransaction, ReadableDatabase, ReadableTable, TableDefinition, WriteTransaction,
};
use std::io;

const META: TableDefinition<&str, u64> = TableDefinition::new("column_mvcc_v1");
const WATERMARK: &str = "watermark";
const ROOT: &str = "catalog_root";

fn invalid(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

fn txn_key(id: u64) -> String {
    format!("txn/{id:016x}")
}
fn generation_key(scope: u64) -> String {
    format!("generation/{scope:016x}")
}

/// A snapshot and its logical watermark are acquired from the same physical view.
pub(crate) struct ReadView {
    snapshot: ReadTransaction,
    pub(crate) read_seq: u64,
    pub(crate) catalog_root: u64,
}

impl ReadView {
    pub(crate) fn snapshot(&self) -> &ReadTransaction {
        &self.snapshot
    }

    pub(crate) fn visible(&self, begin: u64, end: Option<u64>) -> bool {
        begin <= self.read_seq && end.is_none_or(|end| self.read_seq < end)
    }
}

#[derive(Clone, Copy)]
pub(crate) enum Isolation {
    ReadCommitted,
    Snapshot,
}

/// The caller retains this for the entire SQL transaction. RC views last for
/// one statement, whereas SI keeps the original physical view and watermark.
pub(crate) struct SessionViews {
    isolation: Isolation,
    snapshot: Option<ReadView>,
}

impl SessionViews {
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

    pub(crate) fn statement<'a>(
        &'a mut self,
        publisher: &Publisher<'_>,
    ) -> io::Result<&'a ReadView> {
        if matches!(self.isolation, Isolation::ReadCommitted) || self.snapshot.is_none() {
            self.snapshot = Some(publisher.read_view()?);
        }
        Ok(self.snapshot.as_ref().expect("view was initialized"))
    }
}

/// Layout guard and its replacement, stored atomically with the publication.
pub(crate) struct Generation {
    pub(crate) scope: u64,
    pub(crate) expected: u64,
    pub(crate) next: u64,
}

pub(crate) enum CommitOutcome {
    Committed(u64),
    Rejected(io::Error),
    /// A commit error does not prove that RocksDB failed to persist the batch.
    Unknown(io::Error),
}

pub(crate) struct Publisher<'a> {
    db: &'a Database,
}

impl<'a> Publisher<'a> {
    /// Initialize the metadata table before any column-engine reader is opened.
    pub(crate) fn open(db: &'a Database) -> io::Result<Self> {
        let tx = db.begin_write()?;
        let existed = tx.list_tables()?.any(|name| name.name() == META.name());
        {
            let mut meta = tx.open_table(META)?;
            match (meta.get(WATERMARK)?.is_some(), meta.get(ROOT)?.is_some()) {
                (false, false) if !existed => {
                    meta.insert(WATERMARK, 0)?;
                    meta.insert(ROOT, 0)?;
                }
                (true, true) => {}
                _ => return Err(invalid("incomplete column MVCC metadata")),
            }
        }
        tx.commit()?;
        Ok(Self { db })
    }

    pub(crate) fn read_view(&self) -> io::Result<ReadView> {
        let snapshot = self.db.begin_read()?;
        let (read_seq, catalog_root) = {
            let meta = snapshot.open_table(META)?;
            let seq = meta
                .get(WATERMARK)?
                .ok_or_else(|| invalid("missing column commit watermark"))?
                .value();
            let root = meta
                .get(ROOT)?
                .ok_or_else(|| invalid("missing column catalog root"))?
                .value();
            (seq, root)
        };
        Ok(ReadView {
            snapshot,
            read_seq,
            catalog_root,
        })
    }

    /// Query a transaction record in the current physical snapshot. After an
    /// unknown commit result, stop the original attempt and reopen/recover the
    /// database before using this result to decide whether to retry: an I/O
    /// failure can leave a visible in-memory write without a confirmed WAL sync.
    pub(crate) fn resolve(&self, id: u64) -> io::Result<Option<u64>> {
        let snapshot = self.db.begin_read()?;
        let meta = snapshot.open_table(META)?;
        let watermark = meta
            .get(WATERMARK)?
            .ok_or_else(|| invalid("missing column commit watermark"))?
            .value();
        let result = meta.get(txn_key(id).as_str())?.map(|value| value.value());
        if result.is_some_and(|seq| seq == 0 || seq > watermark) {
            return Err(invalid("column transaction result exceeds watermark"));
        }
        Ok(result)
    }

    /// Run final validation and publication under the existing exclusive writer
    /// lease. `apply` must write only bounded, prevalidated changes and keep all
    /// SQL conflict locks alive until this method returns. It must not commit,
    /// acquire another writer lease, or access a different RocksDB database.
    /// Transaction IDs must never be reused for a different transaction. On
    /// retry, an existing record wins without running `apply`. After an unknown
    /// outcome the caller must reopen and resolve before retrying.
    pub(crate) fn publish(
        &self,
        id: u64,
        generation: Option<Generation>,
        root: Option<u64>,
        apply: impl FnOnce(&WriteTransaction, u64) -> io::Result<()>,
    ) -> CommitOutcome {
        let tx = match self.db.begin_write() {
            Ok(tx) => tx,
            Err(e) => return CommitOutcome::Rejected(e),
        };
        let prepare = || -> io::Result<u64> {
            let mut meta = tx.open_table(META)?;
            let current = meta
                .get(WATERMARK)?
                .ok_or_else(|| invalid("missing column commit watermark"))?
                .value();
            if let Some(existing) = meta.get(txn_key(id).as_str())? {
                let seq = existing.value();
                if seq == 0 || seq > current {
                    return Err(invalid("column transaction result exceeds watermark"));
                }
                return Ok(seq);
            }
            if let Some(ref generation) = generation {
                let key = generation_key(generation.scope);
                let actual = meta.get(key.as_str())?.map_or(0, |v| v.value());
                if actual != generation.expected || generation.next <= actual {
                    return Err(io::Error::other("column layout generation conflict"));
                }
            }
            let seq = current
                .checked_add(1)
                .ok_or_else(|| invalid("column commit sequence exhausted"))?;
            apply(&tx, seq)?;
            if let Some(generation) = generation {
                meta.insert(generation_key(generation.scope).as_str(), generation.next)?;
            }
            if let Some(root) = root {
                meta.insert(ROOT, root)?;
            }
            meta.insert(WATERMARK, seq)?;
            meta.insert(txn_key(id).as_str(), seq)?;
            Ok(seq)
        };
        let seq = match prepare() {
            Ok(seq) => seq,
            Err(e) => return CommitOutcome::Rejected(e),
        };
        match tx.commit() {
            Ok(()) => CommitOutcome::Committed(seq),
            Err(e) => CommitOutcome::Unknown(e),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::kv::backends::InMemoryBackend;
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
            let mut meta = tx.open_table(META).unwrap();
            meta.remove(WATERMARK).unwrap();
            meta.remove(ROOT).unwrap();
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
        tx.open_table(META)
            .unwrap()
            .insert(txn_key(5).as_str(), 9)
            .unwrap();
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
