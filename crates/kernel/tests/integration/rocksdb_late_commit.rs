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

use rocksdb::{Options, TransactionDB, TransactionDBOptions};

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
