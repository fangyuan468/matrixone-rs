//! Typed SQL tables share one WAL-synchronous RocksDB transaction. The SQL
//! session owns write admission and statement isolation.
use rocksdb::{
    BlockBasedOptions, Cache, Env, IteratorMode, Options, SnapshotWithThreadMode, TransactionDB,
    TransactionDBOptions, TransactionOptions, WriteOptions,
};
use std::{
    io,
    path::Path,
    sync::{Arc, Condvar, Mutex},
};

pub(crate) mod columns;
pub(crate) mod generation;
pub(crate) mod history;
mod table;
pub(crate) use redb::{Durability, TableDefinition, TableHandle};
pub(crate) use table::*;
pub(crate) type StorageError = io::Error;
type Result<T> = io::Result<T>;
type NativeTx = rocksdb::Transaction<'static, TransactionDB>;

struct Inner {
    db: TransactionDB,
    persistent: bool,
    writing: Mutex<bool>,
    ready: Condvar,
}

pub(crate) struct Database(Arc<Inner>);
pub(crate) struct Builder {
    cache: usize,
}
pub(crate) mod backends {
    pub(crate) struct InMemoryBackend;
    impl InMemoryBackend {
        pub(crate) fn new() -> Self {
            Self
        }
    }
}
impl Builder {
    pub(crate) fn set_cache_size(&mut self, bytes: usize) -> &mut Self {
        self.cache = bytes;
        self
    }
    pub(crate) fn open(&self, path: impl AsRef<Path>) -> Result<Database> {
        self.build(path.as_ref(), false, None)
    }
    pub(crate) fn create(&self, path: impl AsRef<Path>) -> Result<Database> {
        // A missing CURRENT in an existing SQL store is damage. RocksDB's
        // create_if_missing would otherwise create a fresh manifest there.
        let path = path.as_ref();
        self.build(path, !path.try_exists()?, None)
    }
    pub(crate) fn create_with_backend(&self, _: backends::InMemoryBackend) -> Result<Database> {
        self.build(
            // MockFileSystem requires an absolute path. Each instance has an isolated
            // namespace; the host temp directory already exists for the binding.
            &std::env::temp_dir(),
            true,
            Some(Env::mem_env().map_err(io::Error::other)?),
        )
    }
    fn build(&self, path: &Path, create: bool, env: Option<Env>) -> Result<Database> {
        let mut opts = Options::default();
        opts.create_if_missing(create);
        if let Some(env) = env.as_ref() {
            opts.set_env(env);
        }
        let mut blocks = BlockBasedOptions::default();
        blocks.set_block_cache(&Cache::new_lru_cache(self.cache));
        opts.set_block_based_table_factory(&blocks);
        opts.set_write_buffer_size(self.cache.max(256 * 1024));
        opts.set_max_open_files(128);
        let persistent = env.is_none();
        let db = TransactionDB::open(&opts, &TransactionDBOptions::default(), path)
            .map_err(io::Error::other)?;
        Ok(Database(Arc::new(Inner {
            db,
            persistent,
            writing: Mutex::new(false),
            ready: Condvar::new(),
        })))
    }
}
impl Database {
    pub(crate) fn builder() -> Builder {
        Builder { cache: 8 << 20 }
    }
    pub(crate) fn begin_write(&self) -> Result<WriteTransaction> {
        let mut guard = self
            .0
            .ready
            .wait_while(
                self.0
                    .writing
                    .lock()
                    .map_err(|_| io::Error::other("writer gate poisoned"))?,
                |busy| *busy,
            )
            .map_err(|_| io::Error::other("writer gate poisoned"))?;
        *guard = true;
        drop(guard);
        let lease = WriterLease(self.0.clone());
        let mut options = WriteOptions::default();
        options.set_sync(true);
        let tx = self
            .0
            .db
            .transaction_opt(&options, &TransactionOptions::default());
        // SAFETY: the Arc in lease owns the stable DB allocation. tx is private
        // and dropped before lease, including on abort and error.
        let tx =
            unsafe { std::mem::transmute::<rocksdb::Transaction<'_, TransactionDB>, NativeTx>(tx) };
        Ok(WriteTransaction {
            tx,
            lease,
            columns: Default::default(),
            private_generation: None,
            history: Default::default(),
            history_drop_savepoints: std::cell::Cell::new(0),
            poisoned: std::cell::Cell::new(false),
        })
    }
}
pub(crate) trait ReadableDatabase {
    fn begin_read(&self) -> Result<ReadTransaction>;
}
impl ReadableDatabase for Database {
    fn begin_read(&self) -> Result<ReadTransaction> {
        Ok(ReadTransaction::new(self.0.clone()))
    }
}
struct WriterLease(Arc<Inner>);
impl Drop for WriterLease {
    fn drop(&mut self) {
        *self.0.writing.lock().unwrap_or_else(|err| err.into_inner()) = false;
        self.0.ready.notify_one();
    }
}
pub(crate) struct ReadTransaction {
    snapshot: SnapshotWithThreadMode<'static, TransactionDB>,
    _owner: Arc<Inner>,
}
impl ReadTransaction {
    pub(crate) fn close(self) -> Result<()> {
        drop(self);
        Ok(())
    }
    fn new(owner: Arc<Inner>) -> Self {
        let snapshot = owner.db.snapshot();
        // SAFETY: the private snapshot is dropped before _owner and the Arc
        // allocation does not move when the transaction moves between sessions.
        let snapshot = unsafe {
            std::mem::transmute::<
                SnapshotWithThreadMode<'_, TransactionDB>,
                SnapshotWithThreadMode<'static, TransactionDB>,
            >(snapshot)
        };
        Self {
            snapshot,
            _owner: owner,
        }
    }
}
pub(crate) struct WriteTransaction {
    tx: NativeTx,
    lease: WriterLease,
    columns: columns::ColumnWrites,
    private_generation: Option<generation::Reference>,
    history: history::Pending,
    history_drop_savepoints: std::cell::Cell<usize>,
    poisoned: std::cell::Cell<bool>,
}
pub(crate) struct Savepoint(ReadTransaction);
impl WriteTransaction {
    pub(crate) fn commit(self) -> Result<()> {
        if self.poisoned.get() {
            return Err(io::Error::other(
                "transaction cannot commit after failed statement rollback",
            ));
        }
        self.finish_history()?;
        self.tx.commit().map_err(io::Error::other)
    }
    pub(crate) fn abort(self) -> Result<()> {
        self.tx.rollback().map_err(io::Error::other)
    }

    pub(crate) fn history_drop_statement<T>(
        &self,
        table: &str,
        operation: impl FnOnce() -> crate::types::Result<T>,
    ) -> crate::types::Result<T> {
        if !self
            .history_registered(table)
            .map_err(crate::types::storage)?
        {
            return operation();
        }
        let count = self.history_drop_savepoints.get();
        if count >= 64 {
            return Err(crate::types::Error::resource(
                "too many protected table drops in one transaction",
            ));
        }
        self.history_drop_savepoints.set(count + 1);
        let history = self.history.clone();
        let columns = self.columns.clone();
        self.tx.set_savepoint();
        match operation() {
            Ok(value) => Ok(value),
            Err(error) => {
                if let Err(rollback) = self.tx.rollback_to_savepoint() {
                    self.poisoned.set(true);
                    return Err(crate::types::storage(format!(
                        "protected DROP rollback failed: {rollback}"
                    )));
                }
                self.history.restore(&history);
                self.columns.restore(&columns);
                Err(error)
            }
        }
    }
    fn put(&self, key: impl AsRef<[u8]>, value: impl AsRef<[u8]>) -> Result<()> {
        let key = generation::physical_key(table::Source::Write(self), key.as_ref())?;
        self.tx.put(key, value.as_ref()).map_err(io::Error::other)?;
        Ok(())
    }
    fn delete(&self, key: impl AsRef<[u8]>) -> Result<()> {
        let key = generation::physical_key(table::Source::Write(self), key.as_ref())?;
        self.tx.delete(key).map_err(io::Error::other)?;
        Ok(())
    }
    pub(crate) fn set_durability(&mut self, mode: Durability) -> Result<()> {
        if !matches!(mode, Durability::Immediate) {
            return Err(io::Error::other("only synchronous SQL commits supported"));
        }
        Ok(())
    }
    // Temporary tables alone restore across multiple statement commits. The
    // session creates the savepoint before writing and owns this memory DB.
    pub(crate) fn ephemeral_savepoint(&self) -> Result<Savepoint> {
        Ok(Savepoint(ReadTransaction::new(self.lease.0.clone())))
    }
    pub(crate) fn restore_savepoint(&mut self, point: &Savepoint) -> Result<()> {
        if !Arc::ptr_eq(&self.lease.0, &point.0._owner) {
            return Err(io::Error::other("foreign savepoint"));
        }
        self.columns = Default::default();
        self.history = Default::default();
        for item in self.lease.0.db.iterator(IteratorMode::Start) {
            let (key, _) = item.map_err(io::Error::other)?;
            self.tx.delete(key).map_err(io::Error::other)?;
        }
        for item in point.0.snapshot.iterator(IteratorMode::Start) {
            let (key, value) = item.map_err(io::Error::other)?;
            self.tx.put(key, value).map_err(io::Error::other)?;
        }
        Ok(())
    }
    pub(crate) fn logical_bytes(&self) -> Result<u64> {
        self.tx
            .iterator(IteratorMode::Start)
            .try_fold(0u64, |total, item| {
                let (key, value) = item.map_err(io::Error::other)?;
                Ok(total.saturating_add((key.len() + value.len()) as u64))
            })
    }
}
