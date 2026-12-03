use std::{
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
};

struct TestDir(PathBuf);

impl TestDir {
    fn new() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let path = std::env::temp_dir().join(format!(
            "mors-late-commit-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir(&path).unwrap();
        Self(path)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TestDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

use rocksdb::{
    LateCommitError, Options, TransactionDB, TransactionDBOptions, TransactionOptions,
    WriteOptions, statistics::Ticker,
};

#[test]
fn writebatch_data_size_tracks_concurrent_transactions_and_rollback() {
    let dir = TestDir::new();
    let mut opts = Options::default();
    opts.create_if_missing(true);
    let db: TransactionDB =
        TransactionDB::open(&opts, &TransactionDBOptions::default(), dir.path()).unwrap();
    let barrier = std::sync::Barrier::new(2);
    std::thread::scope(|scope| {
        for key in [b"batch-a", b"batch-b"] {
            let db = &db;
            let barrier = &barrier;
            scope.spawn(move || {
                let tx = db.transaction();
                barrier.wait();
                let initial = tx.writebatch_data_size();
                assert_eq!(initial, tx.get_writebatch().size_in_bytes());
                tx.put(key, b"value").unwrap();
                tx.set_savepoint();
                let saved = tx.writebatch_data_size();
                tx.delete(key).unwrap();
                assert!(tx.writebatch_data_size() > saved);
                assert_eq!(
                    tx.writebatch_data_size(),
                    tx.get_writebatch().size_in_bytes()
                );
                tx.rollback_to_savepoint().unwrap();
                assert_eq!(tx.writebatch_data_size(), saved);
                tx.commit().unwrap();
            });
        }
    });
    for key in [b"batch-a", b"batch-b"] {
        assert_eq!(db.get(key).unwrap().as_deref(), Some(&b"value"[..]));
    }
}

#[test]
fn read_lock_is_counted_and_no_wait_is_scoped_to_transaction() {
    let dir = TestDir::new();
    let mut opts = Options::default();
    opts.create_if_missing(true);
    let db: TransactionDB =
        TransactionDB::open(&opts, &TransactionDBOptions::default(), dir.path()).unwrap();
    let held = db.transaction_opt(&WriteOptions::default(), &TransactionOptions::default());
    assert_eq!(held.locked_key_count(), 0);
    held.get_for_update(b"held", true).unwrap();
    assert_eq!(held.get_writebatch().len(), 0);
    assert_eq!(held.locked_key_count(), 1);

    let contender = db.transaction_opt(&WriteOptions::default(), &TransactionOptions::default());
    contender.set_no_lock_wait();
    assert!(contender.get_for_update(b"held", true).is_err());
    assert_eq!(contender.locked_key_count(), 0);
    drop(held);
    contender.get_for_update(b"held", true).unwrap();
    assert_eq!(contender.locked_key_count(), 1);
}

#[test]
fn two_late_commits_share_one_wal_sync_and_normal_commit_stays_sync() {
    let dir = TestDir::new();
    let mut opts = Options::default();
    opts.create_if_missing(true);
    opts.enable_statistics();
    let db: TransactionDB =
        TransactionDB::open(&opts, &TransactionDBOptions::default(), dir.path()).unwrap();
    let mut sync = WriteOptions::default();
    sync.set_sync(true);

    let baseline_syncs = opts.get_ticker_count(Ticker::WalFileSynced);
    let baseline_bytes = opts.get_ticker_count(Ticker::WalFileBytes);
    for key in [b"late-a", b"late-b"] {
        let txn = db.transaction_opt(&sync, &TransactionOptions::default());
        txn.put(key, b"value").unwrap();
        txn.commit_without_sync().unwrap();
    }
    assert_eq!(opts.get_ticker_count(Ticker::WalFileSynced), baseline_syncs);
    assert!(opts.get_ticker_count(Ticker::WalFileBytes) > baseline_bytes);
    db.flush_wal(true).unwrap();
    assert_eq!(
        opts.get_ticker_count(Ticker::WalFileSynced),
        baseline_syncs + 1
    );
    drop(db);
    let db: TransactionDB =
        TransactionDB::open(&opts, &TransactionDBOptions::default(), dir.path()).unwrap();
    for key in [b"late-a", b"late-b"] {
        assert_eq!(db.get(key).unwrap().as_deref(), Some(&b"value"[..]));
    }

    // A lone member continues on the ordinary synchronous path.
    let before_normal_commit = opts.get_ticker_count(Ticker::WalFileSynced);
    let txn = db.transaction_opt(&sync, &TransactionOptions::default());
    txn.put(b"normal", b"value").unwrap();
    txn.commit().unwrap();
    assert_eq!(
        opts.get_ticker_count(Ticker::WalFileSynced),
        before_normal_commit + 1
    );
}

#[test]
fn late_commit_rejects_disabled_wal_and_prepared_transaction_intact() {
    let dir = TestDir::new();
    let mut opts = Options::default();
    opts.create_if_missing(true);
    let db: TransactionDB =
        TransactionDB::open(&opts, &TransactionDBOptions::default(), dir.path()).unwrap();
    let mut no_wal = WriteOptions::default();
    no_wal.disable_wal(true);
    let txn = db.transaction_opt(&no_wal, &TransactionOptions::default());
    txn.put(b"no-wal", b"value").unwrap();
    match txn.commit_without_sync() {
        Err(LateCommitError::Rejected {
            transaction,
            reason,
        }) => {
            assert_eq!(reason, "WAL is disabled");
            transaction.rollback().unwrap();
        }
        other => panic!("unexpected result: {other:?}"),
    }
    assert!(db.get(b"no-wal").unwrap().is_none());

    let mut txn_opts = TransactionOptions::default();
    txn_opts.set_skip_prepare(false);
    let txn = db.transaction_opt(&WriteOptions::default(), &txn_opts);
    txn.set_name(b"late-commit-prepared").unwrap();
    txn.put(b"prepared", b"value").unwrap();
    txn.prepare().unwrap();
    match txn.commit_without_sync() {
        Err(LateCommitError::Rejected {
            transaction,
            reason,
        }) => {
            assert_eq!(reason, "transaction is not started");
            transaction.rollback().unwrap();
        }
        other => panic!("unexpected result: {other:?}"),
    }
    assert!(db.get(b"prepared").unwrap().is_none());
}

#[test]
fn late_commit_native_error_destroys_transaction_and_releases_locks() {
    let dir = TestDir::new();
    let mut opts = Options::default();
    opts.create_if_missing(true);
    let db: TransactionDB =
        TransactionDB::open(&opts, &TransactionDBOptions::default(), dir.path()).unwrap();
    let mut txn_opts = TransactionOptions::default();
    txn_opts.set_skip_prepare(false);
    let txn = db.transaction_opt(&WriteOptions::default(), &txn_opts);
    txn.put(b"locked", b"discarded").unwrap();
    assert!(matches!(
        txn.commit_without_sync(),
        Err(LateCommitError::Native(_))
    ));
    assert!(db.get(b"locked").unwrap().is_none());
    let mut immediate = TransactionOptions::default();
    immediate.set_lock_timeout(0);
    let next = db.transaction_opt(&WriteOptions::default(), &immediate);
    next.put(b"locked", b"replacement").unwrap();
    next.commit().unwrap();
    assert_eq!(
        db.get(b"locked").unwrap().as_deref(),
        Some(&b"replacement"[..])
    );
}
