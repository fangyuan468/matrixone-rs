//! Typed SQL tables share one WAL-synchronous RocksDB transaction. The SQL
//! session owns write admission and statement isolation.
use rocksdb::{
    BlockBasedOptions, Cache, Env, IteratorMode, Options, SnapshotWithThreadMode, TransactionDB,
    TransactionDBOptions, TransactionOptions, WriteOptions,
};
use std::{
    cell::{Cell, RefCell},
    collections::{BTreeMap, VecDeque},
    io,
    path::{Path, PathBuf},
    sync::{
        Arc, Condvar,
        atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};

mod codec;
mod column_space;
#[cfg(test)]
pub(crate) use column_space::column_copy_trace;
#[cfg(test)]
pub(crate) use column_space::column_hot_key_trace;
#[cfg(test)]
pub(crate) use column_space::take_column_borrow_cursor_count;
pub(crate) mod history;
pub(crate) mod sql_writes;
mod table;
mod visibility;
pub(crate) use codec::TableDefinition;
pub(crate) use table::*;
pub(crate) const CATALOG: TableDefinition<&str, &[u8]> = TableDefinition::new("catalog_v1");
pub(crate) const DATABASES: TableDefinition<&str, u8> = TableDefinition::new("databases_v1");
pub(crate) const DATABASE_IDS: TableDefinition<&str, u64> = TableDefinition::new("database_ids_v1");
pub(crate) const DATABASE_CREATE_SQL: TableDefinition<u64, &str> =
    TableDefinition::new("database_create_sql_v1");
pub(crate) const FORMAT: TableDefinition<&str, u64> = TableDefinition::new("format");
pub(crate) const SECONDARY_ENTRIES: TableDefinition<&str, u8> =
    TableDefinition::new("secondary_indexes_v1");
type Result<T> = io::Result<T>;
type NativeTx = rocksdb::Transaction<'static, TransactionDB>;

/// Scoped permit handoff around synchronous storage operations.
pub(crate) type ScanIo<'a> =
    dyn Fn(&mut dyn FnMut() -> crate::types::Result<()>) -> crate::types::Result<()> + 'a;

#[derive(Debug)]
pub(crate) struct ScanIoError(pub(crate) crate::types::Error);

impl std::fmt::Display for ScanIoError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0.message)
    }
}
impl std::error::Error for ScanIoError {}

pub(crate) fn scan_io<T>(
    gate: Option<&ScanIo<'_>>,
    read: impl FnOnce() -> io::Result<T>,
) -> io::Result<T> {
    let Some(gate) = gate else { return read() };
    let mut read = Some(read);
    let mut output = None;
    let status = gate(&mut || {
        let result = read.take().expect("scan read invoked twice")();
        let failed = result.is_err();
        output = Some(result);
        if failed {
            // The wrapper returns the original native error below; this signal
            // only prevents the coordinator from waiting to reacquire CPU.
            Err(crate::types::storage("native scan read failed"))
        } else {
            Ok(())
        }
    });
    if output.as_ref().is_some_and(|result| result.is_err()) {
        return output.expect("scan read result");
    }
    status.map_err(|error| io::Error::other(ScanIoError(error)))?;
    output.expect("scan read not invoked")
}

pub(crate) fn scan_read_error(error: io::Error) -> crate::types::Error {
    if error
        .get_ref()
        .is_some_and(|inner| inner.is::<ScanIoError>())
    {
        return error
            .into_inner()
            .unwrap()
            .downcast::<ScanIoError>()
            .unwrap()
            .0;
    }
    crate::types::storage(error)
}

#[cfg(test)]
fn test_crash_marker(variable: &str) -> io::Result<()> {
    if let Some(path) = std::env::var_os(variable) {
        let path = PathBuf::from(path);
        if path.with_extension("arm").exists() {
            std::fs::write(path, b"ready")?;
            loop {
                std::thread::park();
            }
        }
    }
    Ok(())
}

pub(crate) enum CommitFailure {
    Rejected(io::Error),
    Unknown(io::Error),
}

pub(crate) struct ColumnRowMutation {
    pub(crate) row_id: u64,
    pub(crate) expected: Option<u64>,
    pub(crate) sort_key: Vec<u8>,
    pub(crate) row: Option<crate::types::Row>,
}

#[cfg(test)]
pub(crate) type TestSqlRow = (u64, u64, u64, u64, Option<u64>, bool, Vec<u8>);
#[cfg(test)]
type TestClosedRead = (Vec<u8>, Option<Vec<u8>>);

#[cfg(test)]
#[derive(Debug)]
pub(crate) struct TestSqlStaging {
    pub(crate) shared: bool,
    pub(crate) column_seq: u64,
    pub(crate) statement_seq: u64,
    pub(crate) native_batch_len: usize,
    pub(crate) native_lock_reads: Vec<Vec<u8>>,
    pub(crate) has_fragments: bool,
    pub(crate) history_empty: bool,
    pub(crate) history_registered: bool,
    pub(crate) rows: Vec<TestSqlRow>,
}

struct Inner {
    db: TransactionDB,
    column_object_root: Option<PathBuf>,
    writing: crate::lock_order::OrderedMutex<WriterState>,
    ready: Condvar,
    commit: crate::lock_order::OrderedMutex<()>,
    visibility: visibility::Visibility,
    foreground_reads: AtomicUsize,
    foreground_writes: AtomicUsize,
    last_foreground_write: AtomicU64,
    activity_start: Instant,
    column_aux: crate::lock_order::OrderedMutex<column_space::ColumnAux>,
    column_protection: crate::lock_order::OrderedMutex<ColumnProtection>,
    block_indexed_cache: crate::lock_order::OrderedMutex<BlockIndexedCache>,
    column_history_bridge: std::sync::OnceLock<&'static dyn history::ColumnHistoryBridge>,
    #[cfg(test)]
    fail_column_gc_sync: AtomicBool,
}

type BlockIndexedKey = (u64, u64, u64, u64, u64);
type CachedBlockDir = Arc<dyn std::any::Any + Send + Sync>;

#[derive(Default)]
struct BlockIndexedCache {
    entries: VecDeque<(BlockIndexedKey, CachedBlockDir)>,
}

impl BlockIndexedCache {
    const MAX_ENTRIES: usize = 64;

    fn get(&mut self, key: BlockIndexedKey) -> Option<CachedBlockDir> {
        let index = self.entries.iter().position(|(k, _)| *k == key)?;
        let item = self.entries.remove(index)?;
        let value = Arc::clone(&item.1);
        self.entries.push_back(item);
        Some(value)
    }

    fn insert(&mut self, key: BlockIndexedKey, blocks: CachedBlockDir) {
        if let Some(index) = self.entries.iter().position(|(k, _)| *k == key) {
            self.entries.remove(index);
        }
        if self.entries.len() >= Self::MAX_ENTRIES {
            self.entries.pop_front();
        }
        self.entries.push_back((key, blocks));
    }
}

#[derive(Default)]
struct ColumnProtection {
    snapshots: BTreeMap<u64, usize>,
    seals: BTreeMap<u64, usize>,
}

#[derive(Default)]
struct WriterState {
    exclusive: bool,
    shared: usize,
    #[cfg(test)]
    test_draining: bool,
}

pub(crate) struct Database(Arc<Inner>);

// This capability exists only while the same owner's commit lock and physical
// gate are held. It cannot be constructed or retained by an ordinary writer.
#[cfg(test)]
pub(crate) struct TestClosedGroup<'a> {
    owner: &'a Arc<Inner>,
    _commit: &'a crate::lock_order::OrderedMutexGuard<'a, ()>,
    closed: Option<visibility::Closed<'a>>,
    _lease: WriterLease,
}

#[cfg(test)]
impl Database {
    // Test-only proof of the lease boundary. This is not a production queue:
    // members are supplied explicitly and a timeout aborts the whole attempt.
    pub(crate) fn test_drained_group<T>(
        &self,
        first: WriteTransaction,
        second: WriteTransaction,
        draining: std::sync::mpsc::SyncSender<()>,
        f: impl FnOnce(&mut TestClosedGroup<'_>, WriteTransaction, WriteTransaction) -> Result<T>,
    ) -> Result<T> {
        if !Arc::ptr_eq(&self.0, &first.lease.0)
            || !Arc::ptr_eq(&self.0, &second.lease.0)
            || !first.lease.1
            || !second.lease.1
            || !first.test_group
            || !second.test_group
        {
            return Err(io::Error::other("invalid test drain members"));
        }
        let mut state = self
            .0
            .writing
            .lock()
            .map_err(|_| io::Error::other("writer gate poisoned"))?;
        if state.test_draining || state.exclusive || state.shared < 2 {
            return Err(io::Error::other("test drain admission unavailable"));
        }
        state.test_draining = true;
        let guard = TestDrainGuard(self.0.clone());
        if draining.try_send(()).is_err() {
            drop(state);
            return Err(io::Error::other("test drain observer disconnected"));
        }
        let (state, _) = crate::lock_order::OrderedMutex::wait_timeout_while(
            &self.0.ready,
            state,
            std::time::Duration::from_secs(15),
            |state| state.exclusive || state.shared != 2,
        )
        .map_err(|_| io::Error::other("writer gate poisoned"))?;
        let drained = !state.exclusive && state.shared == 2;
        drop(state);
        if !drained {
            return Err(io::Error::other("test drain timed out"));
        }
        let result = self.test_closed_group(|group| f(group, first, second));
        drop(guard);
        result
    }

    pub(crate) fn test_closed_group<T>(
        &self,
        f: impl FnOnce(&mut TestClosedGroup<'_>) -> Result<T>,
    ) -> Result<T> {
        let owner = &self.0;
        let commit = owner
            .commit
            .lock()
            .map_err(|_| io::Error::other("commit gate poisoned"))?;
        {
            let mut writers = owner
                .writing
                .lock()
                .map_err(|_| io::Error::other("writer gate poisoned"))?;
            if writers.exclusive || writers.shared < 2 {
                return Err(io::Error::other("test group requires two shared writers"));
            }
            writers.shared += 1;
        }
        let lease = WriterLease(owner.clone(), true, false);
        let closed = owner.visibility.close()?;
        let mut group = TestClosedGroup {
            owner,
            _commit: &commit,
            closed: Some(closed),
            _lease: lease,
        };
        f(&mut group)
    }
}

#[cfg(test)]
struct TestDrainGuard(Arc<Inner>);

#[cfg(test)]
impl Drop for TestDrainGuard {
    fn drop(&mut self) {
        let mut state = self
            .0
            .writing
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        state.test_draining = false;
        self.0.ready.notify_all();
    }
}

#[cfg(test)]
impl TestClosedGroup<'_> {
    fn check(&self, tx: &WriteTransaction) -> Result<()> {
        if !Arc::ptr_eq(self.owner, &tx.lease.0) || !tx.lease.1 || !tx.test_group {
            return Err(io::Error::other(
                "test group transaction owner or mode mismatch",
            ));
        }
        let pending = tx.column_pending.borrow();
        if pending.as_ref().is_some_and(|p| {
            !p.writes.fragments.is_empty() || !p.writes.retired_fragments.is_empty()
        }) || !tx.test_history_empty()
        {
            return Err(io::Error::other(
                "test group excludes private fragments and history",
            ));
        }
        Ok(())
    }

    pub(crate) fn with_tx<T>(
        &self,
        tx: &WriteTransaction,
        f: impl FnOnce(&WriteTransaction) -> Result<T>,
    ) -> Result<T> {
        self.check(tx)?;
        if self.closed.is_none() || tx.test_closed_access.replace(true) {
            return Err(io::Error::other(
                "test group capability unavailable or reentered",
            ));
        }
        struct Reset<'a>(&'a Cell<bool>);
        impl Drop for Reset<'_> {
            fn drop(&mut self) {
                self.0.set(false);
            }
        }
        let _reset = Reset(&tx.test_closed_access);
        f(tx)
    }

    pub(crate) fn commit(&mut self, mut tx: WriteTransaction) -> Result<()> {
        self.check(&tx)?;
        if tx.poisoned.get() || tx.test_closed_access.get() || !tx.test_history_empty() {
            return Err(io::Error::other("test group transaction not eligible"));
        }
        tx.finish_history()?;
        self.closed
            .as_mut()
            .ok_or_else(|| io::Error::other("test group gate open"))?
            .before_native_commit();
        // SAFETY: after entering native commit, tx is dropped when this call returns.
        unsafe { tx.tx.commit_retaining() }.map_err(io::Error::other)
    }

    pub(crate) fn flush(&mut self) -> Result<()> {
        if self.closed.is_none() {
            return Err(io::Error::other("test group gate open"));
        }
        self.owner.db.flush_wal(true).map_err(io::Error::other)?;
        self.closed
            .take()
            .ok_or_else(|| io::Error::other("test group gate open"))?
            .durable();
        Ok(())
    }
}
pub(crate) struct Builder {
    cache: usize,
    hyper_clock_cache: bool,
    column_history_bridge: Option<&'static dyn history::ColumnHistoryBridge>,
}
pub(crate) mod backends {
    pub(crate) struct InMemoryBackend;
    impl InMemoryBackend {
        pub(crate) fn new() -> Self {
            Self
        }
    }
}
// Sync files before their containing directories, before publishing the tree.
fn sync_service_tree(path: &Path) -> Result<()> {
    for entry in std::fs::read_dir(path)? {
        let entry = entry?;
        let kind = entry.file_type()?;
        if kind.is_dir() {
            sync_service_tree(&entry.path())?;
        } else if kind.is_file() {
            #[cfg(test)]
            service_creation_checkpoint("service_rocks_during_sync")?;
            std::fs::File::open(entry.path())?.sync_all()?;
        } else {
            return Err(io::Error::other(
                "unexpected entry in service store staging directory",
            ));
        }
    }
    std::fs::File::open(path)?.sync_all()
}

impl Builder {
    pub(crate) fn set_cache_size(&mut self, bytes: usize) -> &mut Self {
        self.cache = bytes;
        self
    }
    pub(crate) fn set_column_history_bridge(
        &mut self,
        bridge: &'static dyn history::ColumnHistoryBridge,
    ) -> &mut Self {
        self.column_history_bridge = Some(bridge);
        self
    }
    pub(crate) fn use_hyper_clock_cache(&mut self) {
        self.hyper_clock_cache = true;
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
    /// Publish a newly created service store inside its writable data directory.
    /// Existing stores always use the normal damage checks in `create`.
    pub(crate) fn create_service(&self, path: &Path) -> Result<Database> {
        use std::os::unix::fs::DirBuilderExt;

        match std::fs::symlink_metadata(path) {
            Ok(_) => return self.create(path),
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let parent = path
            .parent()
            .ok_or_else(|| io::Error::other("missing store parent"))?;
        let stage = loop {
            let id = NEXT.fetch_add(1, Ordering::Relaxed);
            let candidate = parent.join(format!(".mors-rocks-init-{}-{id}", std::process::id()));
            match std::fs::DirBuilder::new().mode(0o700).create(&candidate) {
                Ok(()) => break candidate,
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(error) => return Err(error),
            }
        };
        let mut published = false;
        let result = (|| {
            #[cfg(test)]
            service_creation_checkpoint("service_rocks_before_create")?;
            drop(self.build(&stage, true, None)?);
            sync_service_tree(&stage)?;
            #[cfg(test)]
            service_creation_checkpoint("service_rocks_before_publish")?;
            install_new_store(&stage, path)?;
            published = true;
            std::fs::File::open(parent)?.sync_all()?;
            #[cfg(test)]
            service_creation_checkpoint("service_rocks_after_publish")?;
            self.create(path)
        })();
        if !published {
            let _ = std::fs::remove_dir_all(stage);
        }
        result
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
        let block_cache = if self.hyper_clock_cache {
            Cache::new_hyper_clock_cache(self.cache, 0)
        } else {
            Cache::new_lru_cache(self.cache)
        };
        blocks.set_block_cache(&block_cache);
        opts.set_block_based_table_factory(&blocks);
        opts.set_write_buffer_size(self.cache.max(256 * 1024));
        opts.set_max_open_files(128);
        let column_object_root = if env.is_none() {
            let root = if path.file_name().is_some_and(|name| name == "mors.rocks") {
                path.parent()
                    .unwrap_or(Path::new("."))
                    .join("column-objects")
            } else {
                path.join("column-objects")
            };
            Some(root)
        } else {
            None
        };
        let db = TransactionDB::open(&opts, &TransactionDBOptions::default(), path)
            .map_err(io::Error::other)?;
        Ok(Database(Arc::new(Inner {
            db,
            column_object_root,
            writing: crate::lock_order::OrderedMutex::new(
                crate::lock_order::LockLevel::RocksWriting,
                WriterState::default(),
            ),
            ready: Condvar::new(),
            commit: crate::lock_order::OrderedMutex::new(
                crate::lock_order::LockLevel::RocksCommit,
                (),
            ),
            visibility: visibility::Visibility::default(),
            foreground_reads: AtomicUsize::new(0),
            foreground_writes: AtomicUsize::new(0),
            last_foreground_write: AtomicU64::new(0),
            activity_start: Instant::now(),
            column_aux: crate::lock_order::OrderedMutex::new(
                crate::lock_order::LockLevel::ColumnAux,
                column_space::ColumnAux::default(),
            ),
            column_protection: crate::lock_order::OrderedMutex::new(
                crate::lock_order::LockLevel::ColumnProtection,
                ColumnProtection::default(),
            ),
            block_indexed_cache: crate::lock_order::OrderedMutex::new(
                crate::lock_order::LockLevel::BlockIndexedCache,
                BlockIndexedCache::default(),
            ),
            column_history_bridge: {
                let cell = std::sync::OnceLock::new();
                if let Some(bridge) = self.column_history_bridge {
                    let _ = cell.set(bridge);
                }
                cell
            },
            #[cfg(test)]
            fail_column_gc_sync: AtomicBool::new(false),
        })))
    }
}

// Atomic no-replace matters when another service or a pre-existing path wins
// the race. Plain rename can silently replace an empty directory or symlink.
fn install_new_store(stage: &Path, path: &Path) -> Result<()> {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;

    let stage = CString::new(stage.as_os_str().as_bytes())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "invalid store path"))?;
    let path = CString::new(path.as_os_str().as_bytes())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "invalid store path"))?;
    // SAFETY: both C strings are NUL-terminated and live throughout the call;
    // the OS only reads them, and the exclusive flag prevents replacement.
    #[cfg(target_os = "linux")]
    let result = unsafe {
        libc::renameat2(
            libc::AT_FDCWD,
            stage.as_ptr(),
            libc::AT_FDCWD,
            path.as_ptr(),
            libc::RENAME_NOREPLACE,
        )
    };
    // SAFETY: the same pointer and lifetime conditions apply to renamex_np.
    #[cfg(target_os = "macos")]
    let result = unsafe { libc::renamex_np(stage.as_ptr(), path.as_ptr(), libc::RENAME_EXCL) };
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    return Err(io::Error::other(
        "exclusive store installation is unsupported",
    ));
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    if result == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

#[cfg(test)]
fn service_creation_checkpoint(stage: &str) -> Result<()> {
    use std::io::Write;
    if std::env::var("MORS_TEST_SERVICE_FAIL").as_deref() == Ok(stage) {
        return Err(io::Error::other("injected service store creation failure"));
    }
    if std::env::var("MORS_TEST_SERVICE_CRASH").as_deref() == Ok(stage) {
        println!("service-checkpoint:{stage}");
        std::io::stdout().flush()?;
        loop {
            std::thread::park();
        }
    }
    Ok(())
}

impl Database {
    // The maintenance worker is dedicated to this role for its entire lifetime.
    pub(crate) fn mark_maintenance_thread() {
        MAINTENANCE_THREAD.with(|value| value.set(true));
    }

    pub(crate) fn foreground_busy(&self) -> bool {
        self.foreground_writing() || self.0.foreground_reads.load(Ordering::Relaxed) >= 4
    }

    pub(crate) fn foreground_writing(&self) -> bool {
        let recent = self.0.last_foreground_write.load(Ordering::Relaxed);
        self.0.foreground_writes.load(Ordering::Relaxed) != 0
            || (recent != 0 && self.0.activity_millis().saturating_sub(recent) < 200)
    }

    #[cfg(test)]
    pub(crate) fn foreground_read_count(&self) -> usize {
        self.0.foreground_reads.load(Ordering::Relaxed)
    }

    #[cfg(test)]
    pub(crate) fn column_safe_watermark(&self) -> Result<u64> {
        let _visible = self.0.visibility.read()?;
        let protection = self
            .0
            .column_protection
            .lock()
            .map_err(|_| io::Error::other("column protection poisoned"))?;
        if let Some((&oldest, _)) = protection.snapshots.first_key_value() {
            return Ok(oldest);
        }
        let value = self
            .0
            .db
            .get(b"\x05column/\x01\x09\x01")
            .map_err(io::Error::other)?
            .ok_or_else(|| io::Error::other("missing column commit watermark"))?;
        let bytes: [u8; 8] = value
            .as_slice()
            .try_into()
            .map_err(|_| io::Error::other("invalid column commit watermark"))?;
        Ok(u64::from_be_bytes(bytes))
    }
    #[cfg(test)]
    pub(crate) fn fail_next_column_gc_sync(&self) {
        self.0.fail_column_gc_sync.store(true, Ordering::Release);
    }
    /// Excludes writers and snapshot/lease registration during one GC phase.
    /// The sole permitted snapshot is the one owned by this exclusive writer.
    pub(crate) fn column_gc_phase<T>(
        &self,
        action: impl FnOnce(&WriteTransaction, &BTreeMap<u64, usize>) -> Result<T>,
    ) -> Result<T> {
        let tx = self.begin_write()?;
        self.column_gc_phase_with(tx, action)
    }
    pub(crate) fn try_column_gc_phase<T>(
        &self,
        action: impl FnOnce(&WriteTransaction, &BTreeMap<u64, usize>) -> Result<T>,
    ) -> Result<T> {
        let tx = self.try_begin_write()?.ok_or_else(|| {
            io::Error::new(io::ErrorKind::WouldBlock, "writer prevents column GC")
        })?;
        self.column_gc_phase_with(tx, action)
    }
    fn column_gc_phase_with<T>(
        &self,
        tx: WriteTransaction,
        action: impl FnOnce(&WriteTransaction, &BTreeMap<u64, usize>) -> Result<T>,
    ) -> Result<T> {
        let state = self
            .0
            .column_protection
            .lock()
            .map_err(|_| io::Error::other("column protection poisoned"))?;
        if state.snapshots.values().sum::<usize>() != 1 {
            return Err(io::Error::new(
                io::ErrorKind::WouldBlock,
                "active snapshots prevent column GC",
            ));
        }
        // A previous sync may have returned an unknown outcome while its
        // changes remained visible. Persist the entire WAL before trusting
        // the visible catalog as evidence for an irreversible unlink.
        #[cfg(test)]
        if self.0.fail_column_gc_sync.swap(false, Ordering::AcqRel) {
            return Err(io::Error::other("injected column GC WAL sync failure"));
        }
        self.0.db.flush_wal(true).map_err(io::Error::other)?;
        let result = action(&tx, &state.seals)?;
        drop(state);
        tx.commit()?;
        Ok(result)
    }
    pub(crate) fn builder() -> Builder {
        Builder {
            cache: 8 << 20,
            hyper_clock_cache: false,
            column_history_bridge: None,
        }
    }
}

impl Inner {
    pub(super) fn column_history_bridge(
        &self,
    ) -> Result<&'static dyn history::ColumnHistoryBridge> {
        #[cfg(test)]
        if self.column_history_bridge.get().is_none() {
            let _ = self
                .column_history_bridge
                .set(crate::storage::column_history_bridge());
        }
        self.column_history_bridge
            .get()
            .copied()
            .ok_or_else(|| io::Error::other("column history bridge is not initialized"))
    }
    /// Sync the parent even when the directory exists: another creator may
    /// have installed it without completing the parent sync yet.
    fn create_column_object_root(&self) -> Result<&Path> {
        let root = self
            .column_object_root
            .as_deref()
            .ok_or_else(|| io::Error::other("column objects require a persistent database"))?;
        match std::fs::create_dir(root) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                if !std::fs::symlink_metadata(root)?.file_type().is_dir() {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "column object root is not a directory",
                    ));
                }
            }
            Err(error) => return Err(error),
        }
        let parent = root
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        std::fs::File::open(parent)?.sync_all()?;
        Ok(root)
    }
}

impl ReadTransaction {
    // A shared writer cannot bootstrap these counters. Existing column tables
    // created through SQL have already reserved an ID under exclusive admission.
    pub(crate) fn column_ids_initialized(&self) -> Result<bool> {
        for key in [
            b"\x01format\0column_last_row_id".as_slice(),
            b"\x01format\0column_last_block_id",
            b"\x01format\0column_last_transaction_id",
            b"\x01format\0column_last_generation_id",
        ] {
            if self.snapshot.get(key).map_err(io::Error::other)?.is_none() {
                return Ok(false);
            }
        }
        Ok(true)
    }

    pub(crate) fn cached_indexed_blocks(&self, key: BlockIndexedKey) -> Option<CachedBlockDir> {
        self._owner
            .block_indexed_cache
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(key)
    }

    pub(crate) fn cache_indexed_blocks(&self, key: BlockIndexedKey, blocks: CachedBlockDir) {
        self._owner
            .block_indexed_cache
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(key, blocks);
    }
}

impl Database {
    pub(crate) fn begin_write(&self) -> Result<WriteTransaction> {
        self.begin_write_mode(false)
    }

    pub(crate) fn try_begin_write(&self) -> Result<Option<WriteTransaction>> {
        let mut guard = match self.0.writing.try_lock() {
            Ok(guard) => guard,
            Err(std::sync::TryLockError::WouldBlock) => return Ok(None),
            Err(std::sync::TryLockError::Poisoned(_)) => {
                return Err(io::Error::other("writer gate poisoned"));
            }
        };
        #[cfg(test)]
        if guard.test_draining {
            return Ok(None);
        }
        if guard.exclusive || guard.shared != 0 {
            return Ok(None);
        }
        guard.exclusive = true;
        drop(guard);
        self.write_with_lease(false).map(Some)
    }

    /// SQL admission observes the same deadline and cancellation as the outer gate.
    pub(crate) fn begin_sql_write(
        &self,
        shared: bool,
        deadline: Instant,
        cancelled: &AtomicBool,
        stopped: &AtomicBool,
    ) -> Result<Option<WriteTransaction>> {
        let mut guard = self
            .0
            .writing
            .lock()
            .map_err(|_| io::Error::other("writer gate poisoned"))?;
        loop {
            if cancelled.load(Ordering::Acquire) || stopped.load(Ordering::Acquire) {
                return Err(io::Error::new(
                    io::ErrorKind::Interrupted,
                    "query interrupted",
                ));
            }
            #[cfg(test)]
            let draining = guard.test_draining;
            #[cfg(not(test))]
            let draining = false;
            if !draining && !guard.exclusive && (shared || guard.shared == 0) {
                if shared {
                    guard.shared += 1;
                } else {
                    guard.exclusive = true;
                }
                drop(guard);
                return self.write_with_lease(shared).map(Some);
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Ok(None);
            }
            guard = crate::lock_order::OrderedMutex::wait_timeout(
                &self.0.ready,
                guard,
                remaining.min(Duration::from_millis(10)),
            )
            .map_err(|_| io::Error::other("writer gate poisoned"))?
            .0;
        }
    }

    pub(crate) fn wake_sql_writers(&self) {
        let _guard = self
            .0
            .writing
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        self.0.ready.notify_all();
    }

    // The caller must hold logical locks that exclude every conflicting row,
    // metadata, index and generation change for the lifetime of this lease.
    #[cfg(test)]
    pub(crate) fn begin_shared_write(&self) -> Result<WriteTransaction> {
        self.begin_write_mode(true)
    }

    fn begin_write_mode(&self, shared: bool) -> Result<WriteTransaction> {
        let mut guard = crate::lock_order::OrderedMutex::wait_while(
            &self.0.ready,
            self.0
                .writing
                .lock()
                .map_err(|_| io::Error::other("writer gate poisoned"))?,
            |state| {
                #[cfg(test)]
                {
                    TEST_WRITER_ADMISSION_ENTERED.with(|slot| {
                        if let Some(sender) = slot.borrow_mut().take() {
                            let _ = sender.try_send(state.test_draining);
                        }
                    });
                    if state.test_draining {
                        return true;
                    }
                }
                state.exclusive || (!shared && state.shared != 0)
            },
        )
        .map_err(|_| io::Error::other("writer gate poisoned"))?;
        if shared {
            guard.shared += 1;
        } else {
            guard.exclusive = true;
        }
        drop(guard);
        self.write_with_lease(shared)
    }

    fn write_with_lease(&self, shared: bool) -> Result<WriteTransaction> {
        let foreground = !MAINTENANCE_THREAD.with(Cell::get);
        if foreground {
            self.0.foreground_writes.fetch_add(1, Ordering::Relaxed);
            self.0.record_foreground_write();
        }
        let lease = WriterLease(self.0.clone(), shared, foreground);
        self.write_from_lease(lease)
    }

    fn write_from_lease(&self, lease: WriterLease) -> Result<WriteTransaction> {
        #[cfg(test)]
        let shared = lease.1;
        // Fail the visibility check before creating the native transaction.
        let column_snapshot = ReadTransaction::new(self.0.clone())?;
        #[cfg(test)]
        let test_barrier = TEST_COMMIT_BARRIER.with(|slot| slot.borrow_mut().take());
        #[cfg(test)]
        let test_group = TEST_GROUP_TX.with(Cell::get);
        #[cfg(test)]
        if test_group && (!shared || test_barrier.is_some()) {
            return Err(io::Error::other("test group requires a shared writer"));
        }
        let mut options = WriteOptions::default();
        options.set_sync(true);
        #[cfg(test)]
        if test_barrier.is_some() || test_group {
            options.set_sync(false);
            options.disable_wal(false);
        }
        #[cfg(test)]
        let mut transaction_options = TransactionOptions::default();
        #[cfg(not(test))]
        let transaction_options = TransactionOptions::default();
        #[cfg(test)]
        if test_group {
            transaction_options.set_lock_timeout(0);
        }
        let tx = self.0.db.transaction_opt(&options, &transaction_options);
        // SAFETY: the Arc in lease owns the stable DB allocation. tx is private
        // and dropped before lease, including on abort and error.
        let tx =
            unsafe { std::mem::transmute::<rocksdb::Transaction<'_, TransactionDB>, NativeTx>(tx) };
        let mut write = WriteTransaction {
            tx: std::mem::ManuallyDrop::new(tx),
            lease,
            native_savepoint_depth: Cell::new(0),
            native_write_limit: Cell::new(None),
            native_limit_savepoints: RefCell::new(Vec::new()),
            statement: RefCell::new(None),
            history: Default::default(),
            history_drop_savepoints: std::cell::Cell::new(0),
            poisoned: std::cell::Cell::new(false),
            column_access: AtomicUsize::new(0),
            column_pending: RefCell::new(None),
            sql_savepoints: RefCell::new(Vec::new()),
            new_column_tables: RefCell::new(BTreeMap::new()),
            column_snapshot,
            statement_snapshot: None,
            workspace_charge: RefCell::new(None),
            #[cfg(test)]
            history_test_clock: None,
            #[cfg(test)]
            column_fail_sync: Cell::new(0),
            #[cfg(test)]
            test_barrier: RefCell::new(test_barrier),
            #[cfg(test)]
            test_column_locks: TEST_RECORD_COLUMN_LOCKS
                .with(|armed| RefCell::new(armed.get().then(Vec::new))),
            #[cfg(test)]
            test_group,
            #[cfg(test)]
            test_closed_access: Cell::new(false),
            #[cfg(test)]
            test_closed_reads: RefCell::new(Vec::new()),
        };
        write.refresh_statement_snapshot()?;
        Ok(write)
    }
}
impl Database {
    /// The registry pins the same confirmed view and column watermark as an
    /// ordinary read, without counting its idle retention as foreground work.
    pub(crate) fn begin_retained_read(&self) -> Result<ReadTransaction> {
        ReadTransaction::new(self.0.clone())
    }
}

pub(crate) trait ReadableDatabase {
    fn begin_read(&self) -> Result<ReadTransaction>;
}
impl ReadableDatabase for Database {
    fn begin_read(&self) -> Result<ReadTransaction> {
        let mut snapshot = ReadTransaction::new(self.0.clone())?;
        if !MAINTENANCE_THREAD.with(Cell::get) {
            self.0.foreground_reads.fetch_add(1, Ordering::Relaxed);
            snapshot.foreground = true;
        }
        Ok(snapshot)
    }
}
thread_local! {
    static MAINTENANCE_THREAD: Cell<bool> = const { Cell::new(false) };
}

// A single test-owned SQL transaction can pause after its native commit. This
// is deliberately unavailable in production and is not a group scheduler.
#[cfg(test)]
pub(crate) struct TestCommitBarrier {
    pub(crate) entered: std::sync::mpsc::Sender<()>,
    pub(crate) resume: std::sync::mpsc::Receiver<()>,
    pub(crate) fail: bool,
}

#[cfg(test)]
thread_local! {
    pub(crate) static TEST_COLUMN_LATEST_ENTERED: RefCell<Option<std::sync::mpsc::SyncSender<()>>> = const { RefCell::new(None) };
    pub(crate) static TEST_WRITER_ADMISSION_ENTERED: RefCell<Option<std::sync::mpsc::SyncSender<bool>>> = const { RefCell::new(None) };
    pub(crate) static TEST_COMMIT_BARRIER: RefCell<Option<TestCommitBarrier>> = const { RefCell::new(None) };
    pub(crate) static FAIL_SQL_AFTER_NATIVE_COMMIT: Cell<bool> = const { Cell::new(false) };
    pub(crate) static FAIL_SQL_NATIVE_ABORT: Cell<bool> = const { Cell::new(false) };
    pub(crate) static TEST_UNKNOWN_RETAINED: Cell<bool> = const { Cell::new(false) };
    pub(crate) static TEST_SNAPSHOT_ENTERED: RefCell<Option<std::sync::mpsc::Sender<()>>> = const { RefCell::new(None) };
    pub(crate) static TEST_RECORD_COLUMN_LOCKS: Cell<bool> = const { Cell::new(false) };
    pub(crate) static TEST_GROUP_TX: Cell<bool> = const { Cell::new(false) };
    pub(crate) static TEST_PRIVATE_CLEANUP_ENTERED: RefCell<Option<std::sync::mpsc::Sender<()>>> = const { RefCell::new(None) };
}
impl Inner {
    fn activity_millis(&self) -> u64 {
        self.activity_start
            .elapsed()
            .as_millis()
            .min(u128::from(u64::MAX - 1)) as u64
            + 1
    }
    fn record_foreground_write(&self) {
        self.last_foreground_write
            .fetch_max(self.activity_millis(), Ordering::Relaxed);
    }
}
// Fields: database, shared admission, foreground write.
struct WriterLease(Arc<Inner>, bool, bool);
impl Drop for WriterLease {
    fn drop(&mut self) {
        let mut state = self.0.writing.lock().unwrap_or_else(|err| err.into_inner());
        if self.1 {
            state.shared -= 1;
        } else {
            state.exclusive = false;
        }
        self.0.ready.notify_all();
        if self.2 {
            self.0.record_foreground_write();
            self.0.foreground_writes.fetch_sub(1, Ordering::Relaxed);
        }
    }
}
pub(crate) struct ReadTransaction {
    // Dropped explicitly in `Drop::drop` before `_owner` releases the DB Arc.
    snapshot: std::mem::ManuallyDrop<SnapshotWithThreadMode<'static, TransactionDB>>,
    sql_writes: Option<Arc<sql_writes::SqlWrites>>,
    _owner: Arc<Inner>,
    pub(crate) column_access: AtomicUsize,
    column_watermark: u64,
    foreground: bool,
}

pub(crate) struct PendingSeal {
    owner: Arc<Inner>,
    id: u64,
}
impl Drop for PendingSeal {
    fn drop(&mut self) {
        let mut state = self
            .owner
            .column_protection
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if let Some(count) = state.seals.get_mut(&self.id) {
            *count = count.saturating_sub(1);
            if *count == 0 {
                state.seals.remove(&self.id);
            }
        } else {
            debug_assert!(
                std::thread::panicking(),
                "PendingSeal dropped without registered seal id={}",
                self.id
            );
        }
    }
}

impl Drop for ReadTransaction {
    fn drop(&mut self) {
        // SAFETY: `snapshot` is exclusively owned by this ReadTransaction and
        // must be dropped before `_owner` can release the underlying DB Arc.
        unsafe {
            std::mem::ManuallyDrop::drop(&mut self.snapshot);
        }
        if self.foreground {
            self._owner.foreground_reads.fetch_sub(1, Ordering::Relaxed);
        }
        let mut state = self
            ._owner
            .column_protection
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if let Some(count) = state.snapshots.get_mut(&self.column_watermark) {
            *count = count.saturating_sub(1);
            if *count == 0 {
                state.snapshots.remove(&self.column_watermark);
            }
        } else {
            debug_assert!(
                std::thread::panicking(),
                "ReadTransaction dropped without registered snapshot watermark={}",
                self.column_watermark
            );
        }
    }
}
impl ReadTransaction {
    pub(super) fn column_history_bridge(
        &self,
    ) -> Result<&'static dyn history::ColumnHistoryBridge> {
        self._owner.column_history_bridge()
    }
    pub(crate) fn with_sql_writes(mut self, writes: Arc<sql_writes::SqlWrites>) -> Self {
        self.sql_writes = Some(writes);
        self
    }
    pub(crate) fn sql_writes(&self) -> Option<&Arc<sql_writes::SqlWrites>> {
        self.sql_writes.as_ref()
    }
    pub(crate) fn pending_column_seal(&self, id: u64) -> PendingSeal {
        let mut state = self
            ._owner
            .column_protection
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        *state.seals.entry(id).or_default() += 1;
        PendingSeal {
            owner: self._owner.clone(),
            id,
        }
    }
    pub(crate) fn create_column_object_root(&self) -> Result<&Path> {
        self._owner.create_column_object_root()
    }
    pub(crate) fn column_object_root(&self) -> Result<&Path> {
        self._owner
            .column_object_root
            .as_deref()
            .ok_or_else(|| io::Error::other("column objects require a persistent database"))
    }
    pub(crate) fn close(self) -> Result<()> {
        drop(self);
        Ok(())
    }
    fn new(owner: Arc<Inner>) -> Result<Self> {
        Self::new_impl(owner, false)
    }

    fn try_new(owner: Arc<Inner>) -> Result<Self> {
        Self::new_impl(owner, true)
    }

    fn new_impl(owner: Arc<Inner>, nonblocking: bool) -> Result<Self> {
        #[cfg(test)]
        TEST_SNAPSHOT_ENTERED.with(|slot| {
            if let Some(entered) = slot.borrow_mut().take() {
                let _ = entered.send(());
            }
        });
        let _visible = if nonblocking {
            owner.visibility.try_read()?
        } else {
            owner.visibility.read()?
        };
        let mut protection = owner
            .column_protection
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let snapshot = owner.db.snapshot();
        owner.visibility.check_open()?;
        // Missing, damaged or unreadable metadata conservatively pins sequence zero.
        let watermark = snapshot
            .get(b"\x05column/\x01\x09\x01")
            .ok()
            .flatten()
            .and_then(|v| <[u8; 8]>::try_from(v.as_slice()).ok())
            .map(u64::from_be_bytes)
            .unwrap_or(0);
        *protection.snapshots.entry(watermark).or_default() += 1;
        drop(protection);
        drop(_visible);
        // SAFETY: the private snapshot is dropped before _owner and the Arc
        // allocation does not move when the transaction moves between sessions.
        let snapshot = unsafe {
            std::mem::transmute::<
                SnapshotWithThreadMode<'_, TransactionDB>,
                SnapshotWithThreadMode<'static, TransactionDB>,
            >(snapshot)
        };
        Ok(Self {
            snapshot: std::mem::ManuallyDrop::new(snapshot),
            sql_writes: None,
            _owner: owner,
            column_access: AtomicUsize::new(0),
            column_watermark: watermark,
            foreground: false,
        })
    }
}
pub(crate) struct WriteTransaction {
    // Dropped explicitly in `Drop::drop` before private cleanup and `lease`
    // release the underlying TransactionDB Arc.
    tx: std::mem::ManuallyDrop<NativeTx>,
    native_savepoint_depth: Cell<usize>,
    native_write_limit: Cell<Option<usize>>,
    native_limit_savepoints: RefCell<Vec<Option<usize>>>,
    statement: RefCell<Option<StatementCheckpoint>>,
    history: history::Pending,
    statement_snapshot: Option<ReadTransaction>,
    #[cfg(test)]
    history_test_clock: Option<u64>,
    #[cfg(test)]
    column_fail_sync: Cell<u8>,
    #[cfg(test)]
    test_barrier: RefCell<Option<TestCommitBarrier>>,
    #[cfg(test)]
    test_column_locks: RefCell<Option<Vec<Vec<u8>>>>,
    #[cfg(test)]
    test_group: bool,
    #[cfg(test)]
    test_closed_access: Cell<bool>,
    #[cfg(test)]
    test_closed_reads: RefCell<Vec<TestClosedRead>>,
    history_drop_savepoints: std::cell::Cell<usize>,
    poisoned: std::cell::Cell<bool>,
    pub(crate) column_access: AtomicUsize,
    column_pending: RefCell<Option<SqlColumnPending>>,
    sql_savepoints: RefCell<Vec<SqlSavepoint>>,
    new_column_tables: RefCell<BTreeMap<(u64, u64), PrivateTableState>>,
    column_snapshot: ReadTransaction,
    workspace_charge: RefCell<Option<sql_writes::Charge>>,
    lease: WriterLease,
}

impl Drop for WriteTransaction {
    fn drop(&mut self) {
        // SAFETY: `tx` is exclusively owned by this WriteTransaction and must
        // be dropped before `lease` can release the underlying DB Arc.
        unsafe {
            std::mem::ManuallyDrop::drop(&mut self.tx);
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum PrivateTableState {
    Created,
    Copied,
    Dropped,
    // This committed ID was displaced by DDL in this transaction.
    Retired,
}

#[derive(Clone, Copy)]
enum SqlColumnOrigin {
    Existing(u64),
    Insert,
    RemovedInsert,
    DroppedTable,
}

impl SqlColumnOrigin {
    fn expected(self) -> Option<u64> {
        match self {
            Self::Existing(seq) => Some(seq),
            Self::Insert | Self::RemovedInsert | Self::DroppedTable => None,
        }
    }
}

#[derive(Clone, Copy)]
struct SqlColumnVersion {
    id: u64,
    sequence: u64,
    origin: SqlColumnOrigin,
}

// None records a validated private append set whose tables were all dropped.
pub(crate) struct SqlColumnRowPlan(Option<Vec<SqlColumnVersion>>);

impl SqlColumnRowPlan {
    pub(crate) fn has_mutations(&self) -> bool {
        self.0.as_ref().is_some_and(|rows| {
            rows.iter().any(|row| {
                matches!(
                    row.origin,
                    SqlColumnOrigin::Insert | SqlColumnOrigin::Existing(_)
                )
            })
        })
    }
}

pub(crate) struct ColumnAppendScope {
    pub(crate) identity: (u64, u64, u64),
}

fn pending_column_relation(key: &[u8]) -> io::Result<(u64, u64)> {
    if key.len() < 16 {
        return Err(io::Error::other("invalid pending column key"));
    }
    Ok((
        u64::from_be_bytes(key[0..8].try_into().unwrap()),
        u64::from_be_bytes(key[8..16].try_into().unwrap()),
    ))
}

struct SqlColumnPending {
    writes: crate::column_buffer::PrivateWrites,
    owner: Arc<Inner>,
    bounds: Vec<ColumnFragmentBounds>,
    append_prefix: SqlColumnAppendPrefix,
}
enum SqlColumnAppendPrefix {
    Appending(u64),
    // Earlier sequences have distinct, fresh IDs. Rollback cannot reuse them.
    OverridesFrom(u64),
}
struct ColumnFragmentBounds {
    min_key: Box<[u8]>,
    max_key: Box<[u8]>,
    min_row: u64,
    max_row: u64,
}

struct EncodedColumnFragment {
    reference: crate::column_buffer::FragmentRef,
    bounds: ColumnFragmentBounds,
    bytes: Vec<u8>,
}

pub(crate) struct ColumnSpillBatch {
    pieces: Vec<EncodedColumnFragment>,
    bytes: usize,
    preserve_prior_tail: bool,
}

#[cfg(test)]
thread_local! {
    static SQL_COLUMN_SPILL_ROWS: Cell<usize> = const { Cell::new(4) };
    static SQL_COLUMN_FRAGMENT_SYNCS: Cell<usize> = const { Cell::new(0) };
    static SQL_COLUMN_MERGE_READS: Cell<usize> = const { Cell::new(0) };
    static SQL_COLUMN_MERGE_BYTES: Cell<usize> = const { Cell::new(256 * 1024 * 1024) };
    static RESTORE_NATIVE_LIMIT: Cell<Option<usize>> = const { Cell::new(None) };
}
impl Drop for SqlColumnPending {
    fn drop(&mut self) {
        let _ = column_space::cleanup_private_on_drop(
            &self.owner,
            self.writes
                .fragments
                .iter()
                .chain(&self.writes.retired_fragments),
        );
    }
}
pub(crate) struct Savepoint(ReadTransaction);
struct SqlSavepoint {
    name: String,
    native: usize,
    column: u64,
    history: history::Pending,
    new_column_tables: BTreeMap<(u64, u64), PrivateTableState>,
}
struct StatementCheckpoint {
    native: usize,
    history: history::Statement,
    column: u64,
    new_column_tables: BTreeMap<(u64, u64), PrivateTableState>,
}
impl WriteTransaction {
    pub(crate) fn enable_restore_write_limit(&self) -> Result<()> {
        const LIMIT: usize = 256 * 1024 * 1024;
        #[cfg(test)]
        let limit = RESTORE_NATIVE_LIMIT.with(|limit| limit.get().unwrap_or(LIMIT));
        #[cfg(not(test))]
        let limit = LIMIT;
        if self.native_write_limit.get().is_none() {
            if self.tx.writebatch_data_size() > limit {
                return Err(io::Error::other(crate::types::GenerationBudgetExceeded(
                    "restore native write batch limit exceeded",
                )));
            }
            self.native_write_limit.set(Some(limit));
        }
        Ok(())
    }

    #[cfg(test)]
    pub(crate) fn set_restore_native_limit_for_test(limit: Option<usize>) {
        RESTORE_NATIVE_LIMIT.with(|value| value.set(limit));
    }

    #[cfg(test)]
    pub(crate) fn limit_next_native_write_for_test(&self) {
        self.native_write_limit
            .set(Some(self.tx.writebatch_data_size()));
    }

    #[cfg(test)]
    pub(crate) fn native_write_size_for_test(&self) -> usize {
        self.tx.writebatch_data_size()
    }

    fn check_native_write(&self, key: &[u8], value_len: usize) -> Result<()> {
        if let Some(limit) = self.native_write_limit.get() {
            let size = self.tx.writebatch_data_size();
            if size
                .saturating_add(key.len())
                .saturating_add(value_len)
                .saturating_add(32)
                > limit
            {
                return Err(io::Error::other(crate::types::GenerationBudgetExceeded(
                    "restore native write batch limit exceeded",
                )));
            }
        }
        Ok(())
    }

    fn physical_put(&self, key: impl AsRef<[u8]>, value: impl AsRef<[u8]>) -> Result<()> {
        self.check_native_write(key.as_ref(), value.as_ref().len())?;
        self.tx.put(key, value).map_err(io::Error::other)
    }

    fn physical_delete(&self, key: impl AsRef<[u8]>) -> Result<()> {
        self.check_native_write(key.as_ref(), 0)?;
        self.tx.delete(key).map_err(io::Error::other)
    }

    #[cfg(test)]
    pub(crate) fn test_sql_staging(&self) -> Result<TestSqlStaging> {
        let mut rows = Vec::new();
        self.for_each_column_row(|tenant, table, index, row| {
            if row.row.is_some() || row.expected.is_some() {
                rows.push((
                    tenant,
                    table,
                    index,
                    row.row_id,
                    row.expected,
                    row.row.is_some(),
                    row.sort_key,
                ));
            }
            Ok(())
        })?;
        let pending = self.column_pending.borrow();
        let has_fragments = pending.as_ref().is_some_and(|p| {
            !p.writes.fragments.is_empty() || !p.writes.retired_fragments.is_empty()
        });
        let statement = self
            .statement_snapshot
            .as_ref()
            .ok_or_else(|| io::Error::other("test requires a shared statement snapshot"))?;
        let snapshot_seq = |snapshot: &ReadTransaction| -> Result<u64> {
            let bytes = snapshot
                .snapshot
                .get(b"\x05column/\x01\x09\x01")
                .map_err(io::Error::other)?
                .ok_or_else(|| io::Error::other("missing snapshot watermark"))?;
            let bytes: [u8; 8] = bytes
                .as_slice()
                .try_into()
                .map_err(|_| io::Error::other("invalid snapshot watermark"))?;
            Ok(u64::from_be_bytes(bytes))
        };
        Ok(TestSqlStaging {
            shared: self.lease.1,
            column_seq: snapshot_seq(&self.column_snapshot)?,
            statement_seq: snapshot_seq(statement)?,
            native_batch_len: self.tx.get_writebatch().len(),
            native_lock_reads: self
                .test_column_locks
                .borrow()
                .clone()
                .ok_or_else(|| io::Error::other("test native lock recording was not armed"))?,
            has_fragments,
            history_empty: self.test_history_empty(),
            history_registered: self.history_registered("default.t")?,
            rows,
        })
    }

    #[cfg(test)]
    pub(crate) fn test_closed_reads(&self) -> Vec<TestClosedRead> {
        self.test_closed_reads.borrow().clone()
    }

    pub(crate) fn record_new_column_table(&self, tenant: u64, table: u64) {
        self.new_column_tables
            .borrow_mut()
            .insert((tenant, table), PrivateTableState::Created);
    }

    pub(crate) fn is_new_column_table(&self, tenant: u64, table: u64) -> bool {
        matches!(
            self.new_column_tables.borrow().get(&(tenant, table)),
            Some(PrivateTableState::Created | PrivateTableState::Copied)
        )
    }

    pub(crate) fn private_column_copy(&self, tenant: u64, table: u64) -> bool {
        self.new_column_tables.borrow().get(&(tenant, table)) == Some(&PrivateTableState::Copied)
    }

    pub(crate) fn has_private_column_copy(&self) -> bool {
        self.new_column_tables
            .borrow()
            .values()
            .any(|state| *state == PrivateTableState::Copied)
    }

    pub(crate) fn set_private_column_copy(
        &self,
        tenant: u64,
        table: u64,
        copied: bool,
    ) -> Result<()> {
        let (from, to) = if copied {
            (PrivateTableState::Created, PrivateTableState::Copied)
        } else {
            (PrivateTableState::Copied, PrivateTableState::Created)
        };
        let mut tables = self.new_column_tables.borrow_mut();
        let state = tables
            .get_mut(&(tenant, table))
            .filter(|state| **state == from)
            .ok_or_else(|| io::Error::other("missing private column copy table"))?;
        *state = to;
        Ok(())
    }

    pub(crate) fn retired_column_table(&self, tenant: u64, table: u64) -> bool {
        self.new_column_tables.borrow().get(&(tenant, table)) == Some(&PrivateTableState::Retired)
    }

    pub(crate) fn discard_column_pending_if_only(&self, tenant: u64, table: u64) -> Result<()> {
        self.discard_column_pending_for(&[(tenant, table)])
    }

    /// Drop unpublished column rows when every one of them belongs to a table
    /// this statement is dropping. Pending rows of any other table stay put.
    pub(crate) fn discard_column_pending_for(&self, tables: &[(u64, u64)]) -> Result<()> {
        match self.pending_column_relations()? {
            None => Ok(()),
            Some(relations) if relations.iter().all(|item| tables.contains(item)) => {
                *self.column_pending.borrow_mut() = None;
                Ok(())
            }
            // Pending rows belong to tables this statement is not retiring.
            Some(relations) if relations.iter().all(|item| !tables.contains(item)) => Ok(()),
            Some(_) => Err(io::Error::other(
                "cannot retire a committed table with pending column writes",
            )),
        }
    }

    fn pending_column_relations(&self) -> Result<Option<Vec<(u64, u64)>>> {
        let (fragments, fragment_bytes, mut relations) = {
            let pending = self.column_pending.borrow();
            let Some(state) = pending.as_ref() else {
                return Ok(None);
            };
            if state.writes.pending {
                return Err(io::Error::other(
                    "fragment commit outcome must be resolved before drop",
                ));
            }
            let mut relations = Vec::new();
            for row in &state.writes.buffer.rows {
                relations.push(pending_column_relation(&row.mutation.sort_key)?);
            }
            (
                state.writes.fragments.clone(),
                state.writes.fragment_bytes,
                relations,
            )
        };
        for reference in &fragments {
            for row in self.column_read_private(reference, fragment_bytes)? {
                relations.push(pending_column_relation(&row.mutation.sort_key)?);
            }
        }
        if relations.is_empty() {
            Ok(None)
        } else {
            Ok(Some(relations))
        }
    }

    /// Drop this table's unpublished mutations so a replacement identity can
    /// be retired and staged. Fragments that already contain the table stay
    /// intact and the caller gets an error instead of a partial rewrite.
    pub(crate) fn forget_column_pending_table(&self, tenant: u64, table: u64) -> Result<()> {
        let empty = {
            let mut slot = self.column_pending.borrow_mut();
            let Some(pending) = slot.as_mut() else {
                return Ok(());
            };
            let mut prefix = [0u8; 16];
            prefix[..8].copy_from_slice(&tenant.to_be_bytes());
            prefix[8..].copy_from_slice(&table.to_be_bytes());
            for bounds in &pending.bounds {
                let min = pending_column_relation(&bounds.min_key)?;
                let max = pending_column_relation(&bounds.max_key)?;
                let spans = bounds.min_key.as_ref() < prefix.as_slice()
                    && bounds.max_key.as_ref() >= prefix.as_slice();
                if min == (tenant, table) || max == (tenant, table) || spans {
                    return Err(io::Error::other(
                        "cannot reshape a table whose pending rows already spilled",
                    ));
                }
            }
            pending
                .writes
                .buffer
                .retain_sort_keys(|key| !key.starts_with(&prefix));
            pending.writes.buffer.len() == 0 && pending.writes.fragments.is_empty()
        };
        if empty {
            *self.column_pending.borrow_mut() = None;
        }
        Ok(())
    }

    pub(crate) fn retire_column_table(&self, tenant: u64, table: u64) -> Result<()> {
        if self
            .pending_column_relations()?
            .is_some_and(|relations| relations.contains(&(tenant, table)))
        {
            return Err(io::Error::other(
                "cannot retire a committed table with pending column writes",
            ));
        }
        let mut tables = self.new_column_tables.borrow_mut();
        let std::collections::btree_map::Entry::Vacant(entry) = tables.entry((tenant, table))
        else {
            return Err(io::Error::other("conflicting retired table identity"));
        };
        entry.insert(PrivateTableState::Retired);
        Ok(())
    }

    pub(crate) fn drop_new_column_table(&self, tenant: u64, table: u64) -> Result<()> {
        let mut tables = self.new_column_tables.borrow_mut();
        let Some(state @ (PrivateTableState::Created | PrivateTableState::Copied)) =
            tables.get_mut(&(tenant, table))
        else {
            return Err(io::Error::other("missing private column table"));
        };
        *state = PrivateTableState::Dropped;
        Ok(())
    }
    #[cfg(test)]
    pub(crate) fn set_sql_spill_rows_for_test(rows: usize) {
        SQL_COLUMN_SPILL_ROWS.with(|limit| limit.set(rows));
    }
    #[cfg(test)]
    pub(crate) fn set_sql_merge_bytes_for_test(bytes: usize) -> usize {
        SQL_COLUMN_MERGE_BYTES.with(|limit| limit.replace(bytes))
    }
    #[cfg(test)]
    pub(crate) fn take_sql_merge_reads_for_test() -> usize {
        SQL_COLUMN_MERGE_READS.with(|count| count.replace(0))
    }
    #[cfg(test)]
    pub(crate) fn take_sql_fragment_syncs_for_test() -> usize {
        SQL_COLUMN_FRAGMENT_SYNCS.with(|count| count.replace(0))
    }

    #[cfg(test)]
    pub(crate) fn sql_private_fragment_count_for_test(&self) -> usize {
        self.column_pending
            .borrow()
            .as_ref()
            .map_or(0, |pending| pending.writes.fragments.len())
    }

    #[cfg(test)]
    pub(crate) fn corrupt_sql_private_for_test(&self) -> Result<()> {
        let pending = self.column_pending.borrow();
        let reference = pending
            .as_ref()
            .and_then(|pending| pending.writes.fragments.first())
            .ok_or_else(|| io::Error::other("no private fragment"))?;
        self.corrupt_private_for_test(&reference.key(), b"corrupt")
    }

    pub(crate) fn column_read_snapshot(&self) -> &ReadTransaction {
        &self.column_snapshot
    }

    pub(crate) fn stage_column_row(
        &self,
        tenant: u64,
        table: u64,
        index: u64,
        row: ColumnRowMutation,
    ) -> Result<()> {
        self.stage_column_row_bytes(
            (tenant, table, index),
            row.row_id,
            row.expected,
            &row.sort_key,
            row.row.as_deref(),
        )
    }

    pub(crate) fn stage_column_row_bytes(
        &self,
        (tenant, table, index): (u64, u64, u64),
        row_id: u64,
        expected: Option<u64>,
        sort_key: &[u8],
        row: Option<&[crate::types::Cell]>,
    ) -> Result<()> {
        self.stage_column_row_buffered(
            (tenant, table, index),
            row_id,
            expected,
            sort_key,
            row,
            None,
        )
    }

    pub(crate) fn begin_column_spill_batch(&self) -> ColumnSpillBatch {
        ColumnSpillBatch {
            pieces: Vec::new(),
            bytes: 0,
            preserve_prior_tail: self
                .column_pending
                .borrow()
                .as_ref()
                .is_some_and(|pending| pending.writes.buffer.len() != 0),
        }
    }

    pub(crate) fn stage_new_column_row(
        &self,
        scope: (u64, u64, u64),
        row_id: u64,
        key: &[u8],
        row: &[crate::types::Cell],
        batch: &mut ColumnSpillBatch,
    ) -> Result<()> {
        self.stage_column_row_buffered(scope, row_id, None, key, Some(row), Some(batch))
    }

    fn stage_column_row_buffered(
        &self,
        (tenant, table, index): (u64, u64, u64),
        row_id: u64,
        expected: Option<u64>,
        sort_key: &[u8],
        row: Option<&[crate::types::Cell]>,
        mut spill: Option<&mut ColumnSpillBatch>,
    ) -> Result<()> {
        use crate::column_buffer::{BufferError, Mutation, PrivateWrites};
        #[cfg(test)]
        let rows = SQL_COLUMN_SPILL_ROWS.with(Cell::get);
        #[cfg(not(test))]
        let rows = 4096;
        const BYTES: usize = 8 * 1024 * 1024;
        const FRAGMENT_BYTES: usize = 16 * 1024 * 1024;
        const FRAGMENTS: usize = 65_536;
        let mut pending = self.column_pending.borrow_mut();
        if pending.is_none() {
            *pending = Some(SqlColumnPending {
                writes: PrivateWrites::new(
                    0,
                    0,
                    0,
                    0,
                    true,
                    rows,
                    BYTES,
                    FRAGMENTS,
                    FRAGMENT_BYTES,
                )?,
                owner: self.lease.0.clone(),
                bounds: Vec::new(),
                append_prefix: SqlColumnAppendPrefix::Appending(0),
            });
        }
        let pending = pending.as_mut().unwrap();
        let mut key = Vec::with_capacity(24 + sort_key.len());
        key.extend_from_slice(&tenant.to_be_bytes());
        key.extend_from_slice(&table.to_be_bytes());
        key.extend_from_slice(&index.to_be_bytes());
        key.extend_from_slice(sort_key);
        let value = row.map(crate::column_buffer::encode_row).transpose()?;
        let mut mutation = Mutation {
            row_id,
            sort_key: key.into_boxed_slice(),
            value: value.map(Vec::into_boxed_slice),
        };
        let appended = matches!(pending.append_prefix, SqlColumnAppendPrefix::Appending(previous)
            if row_id > previous && expected.is_none() && mutation.value.is_some());
        loop {
            match pending.writes.push_with_expected(mutation, expected) {
                Ok(sequence) => {
                    if matches!(pending.append_prefix, SqlColumnAppendPrefix::Appending(_)) {
                        pending.append_prefix = if appended {
                            SqlColumnAppendPrefix::Appending(row_id)
                        } else {
                            SqlColumnAppendPrefix::OverridesFrom(sequence)
                        };
                    }
                    break;
                }
                Err((BufferError::Full, returned)) if pending.writes.buffer.len() != 0 => {
                    self.flush_column_pending(pending, spill.as_deref_mut())?;
                    mutation = returned;
                }
                Err((error, _)) => {
                    return Err(io::Error::other(format!("column write budget: {error:?}")));
                }
            }
        }
        if pending.writes.buffer.len() == pending.writes.buffer.row_limit {
            self.flush_column_pending(pending, spill)?;
        }
        Ok(())
    }

    fn flush_column_pending(
        &self,
        pending: &mut SqlColumnPending,
        spill: Option<&mut ColumnSpillBatch>,
    ) -> Result<()> {
        const MAX_BATCH_BYTES: usize = 8 * 1024 * 1024;
        const MAX_BATCH_PIECES: usize = 8;
        let mut spill = match spill {
            Some(batch) if !batch.preserve_prior_tail => Some(batch),
            Some(batch) => {
                // A spill containing pre-statement rows must survive source errors.
                batch.preserve_prior_tail = false;
                None
            }
            None => None,
        };
        if let Some(batch) = spill.as_deref_mut()
            && batch.bytes + pending.writes.buffer.fragment_encoded_len() > MAX_BATCH_BYTES
        {
            self.sync_column_spill_batch(pending, batch)?;
        }
        let writes = &mut pending.writes;
        let queued = spill.as_ref().map_or(0, |batch| batch.pieces.len());
        pending
            .bounds
            .try_reserve(queued + 1)
            .map_err(|_| io::Error::other("fragment bounds allocation failed"))?;
        let ([min_key, max_key], [min_row, max_row]) = writes
            .buffer
            .fragment_bounds()
            .ok_or_else(|| io::Error::other("empty column fragment"))?;
        let bounds = ColumnFragmentBounds {
            min_key: min_key.into(),
            max_key: max_key.into(),
            min_row,
            max_row,
        };
        if writes.owner == 0 {
            writes.owner = *self.column_reserve_ids(2, 1)?.start();
        }
        if let Some(batch) = spill {
            let piece = writes.reserve_fragment(queued)?;
            batch
                .pieces
                .try_reserve(1)
                .map_err(|_| io::Error::other("private spill batch allocation failed"))?;
            let fragment = writes.flush_fragment(piece, |reference, bytes| {
                Ok(EncodedColumnFragment {
                    reference,
                    bounds,
                    bytes,
                })
            })?;
            debug_assert!(batch.bytes + fragment.bytes.len() <= MAX_BATCH_BYTES);
            batch.bytes += fragment.bytes.len();
            batch.pieces.push(fragment);
            if batch.pieces.len() == MAX_BATCH_PIECES || batch.bytes >= MAX_BATCH_BYTES {
                self.sync_column_spill_batch(pending, batch)?;
            }
        } else {
            writes.stage_in(self)?;
            #[cfg(test)]
            SQL_COLUMN_FRAGMENT_SYNCS.with(|count| count.set(count.get() + 1));
            pending.bounds.push(bounds);
        }
        Ok(())
    }

    // Queued rows belong to the current independent source statement. A failed
    // source can drop the queue and roll back the durable groups at its checkpoint.
    pub(crate) fn finish_column_spill_batch(&self, mut batch: ColumnSpillBatch) -> Result<()> {
        if batch.pieces.is_empty() {
            return Ok(());
        }
        let mut pending = self.column_pending.borrow_mut();
        self.sync_column_spill_batch(pending.as_mut().expect("queued column spills"), &mut batch)
    }

    fn sync_column_spill_batch(
        &self,
        pending: &mut SqlColumnPending,
        batch: &mut ColumnSpillBatch,
    ) -> Result<()> {
        if batch.pieces.is_empty() {
            return Ok(());
        }
        if let Err(error) = self.column_stage_private_batch(
            batch
                .pieces
                .iter()
                .map(|fragment| (fragment.reference.key(), fragment.bytes.as_slice())),
        ) {
            pending.writes.pending |= error.kind() == io::ErrorKind::Other;
            return Err(error);
        }
        #[cfg(test)]
        {
            SQL_COLUMN_FRAGMENT_SYNCS.with(|count| count.set(count.get() + 1));
            test_crash_marker("MORS_TEST_COLUMN_PRIVATE_FRAGMENT_SYNCED")?;
        }
        for fragment in batch.pieces.drain(..) {
            pending.writes.accept_fragment(fragment.reference);
            pending.bounds.push(fragment.bounds);
        }
        batch.bytes = 0;
        Ok(())
    }

    pub(crate) fn has_column_pending(&self) -> bool {
        self.column_pending
            .borrow()
            .as_ref()
            .is_some_and(|pending| {
                pending.writes.buffer.len() != 0 || !pending.writes.fragments.is_empty()
            })
    }

    /// Bytes still sitting in the unflushed column buffer. Flushed fragments
    /// are already inside the native transaction and show up in `logical_bytes`.
    pub(crate) fn column_pending_bytes(&self) -> u64 {
        self.column_pending.borrow().as_ref().map_or(0, |pending| {
            pending.writes.buffer.fragment_encoded_len() as u64
        })
    }

    /// Find one row without materializing the transaction's full write set.
    pub(crate) fn column_row_by_id(
        &self,
        row_id: u64,
    ) -> Result<Option<(u64, u64, u64, ColumnRowMutation)>> {
        let pending = self.column_pending.borrow();
        let Some(pending) = pending.as_ref() else {
            return Ok(None);
        };
        let writes = &pending.writes;
        if writes.pending {
            return Err(io::Error::other(
                "fragment commit outcome must be resolved before read",
            ));
        }
        let mut latest: Option<crate::column_buffer::StagedRow> = None;
        let mut consider = |row: crate::column_buffer::StagedRow| -> Result<()> {
            if row.mutation.row_id != row_id {
                return Ok(());
            }
            if let Some(old) = &latest {
                if old.expected != row.expected {
                    return Err(io::Error::other("inconsistent original row version"));
                }
                if old.sequence >= row.sequence {
                    return Ok(());
                }
            }
            latest = Some(row);
            Ok(())
        };
        for reference in &writes.fragments {
            let bounds = &pending.bounds[reference.piece as usize];
            if row_id < bounds.min_row || row_id > bounds.max_row {
                continue;
            }
            for row in self.column_read_private(reference, writes.fragment_bytes)? {
                consider(row)?;
            }
        }
        for row in writes.buffer.by_row_id(row_id) {
            consider(row.clone())?;
        }
        latest.map(Self::decode_column_row).transpose()
    }

    pub(crate) fn column_row_by_key(
        &self,
        tenant: u64,
        table: u64,
        index: u64,
        sort_key: &[u8],
    ) -> Result<Option<ColumnRowMutation>> {
        let pending = self.column_pending.borrow();
        let Some(pending) = pending.as_ref() else {
            return Ok(None);
        };
        let writes = &pending.writes;
        if writes.pending {
            return Err(io::Error::other(
                "fragment commit outcome must be resolved before read",
            ));
        }
        let mut deleted = None;
        let mut search = Vec::with_capacity(24 + sort_key.len());
        search.extend_from_slice(&tenant.to_be_bytes());
        search.extend_from_slice(&table.to_be_bytes());
        search.extend_from_slice(&index.to_be_bytes());
        search.extend_from_slice(sort_key);
        let mut consider =
            |row: &crate::column_buffer::StagedRow| -> Result<Option<ColumnRowMutation>> {
                let key = &row.mutation.sort_key;
                if key.len() < 24 {
                    return Err(io::Error::other("invalid pending column key"));
                }
                if key[..8] != tenant.to_be_bytes()
                    || key[8..16] != table.to_be_bytes()
                    || key[16..24] != index.to_be_bytes()
                    || &key[24..] != sort_key
                {
                    return Ok(None);
                }
                if let Some((t, relation, _, latest)) =
                    self.column_row_by_id(row.mutation.row_id)?
                    && t == tenant
                    && relation == table
                    && latest.sort_key == sort_key
                {
                    if latest.row.is_some() {
                        return Ok(Some(latest));
                    }
                    deleted = Some(latest);
                }
                Ok(None)
            };
        for reference in &writes.fragments {
            let bounds = &pending.bounds[reference.piece as usize];
            if search.as_slice() < bounds.min_key.as_ref()
                || search.as_slice() > bounds.max_key.as_ref()
            {
                continue;
            }
            let rows = self.column_read_private(reference, writes.fragment_bytes)?;
            let first =
                rows.partition_point(|row| row.mutation.sort_key.as_ref() < search.as_slice());
            for row in rows[first..]
                .iter()
                .take_while(|row| row.mutation.sort_key.as_ref() == search.as_slice())
            {
                if let Some(found) = consider(row)? {
                    return Ok(Some(found));
                }
            }
        }
        for row in writes.buffer.by_sort_key(&search) {
            if let Some(found) = consider(row)? {
                return Ok(Some(found));
            }
        }
        Ok(deleted)
    }

    fn column_row_identity(key: &[u8]) -> Result<(u64, u64, u64)> {
        if key.len() < 24 {
            return Err(io::Error::other("invalid pending column key"));
        }
        let n = |start| u64::from_be_bytes(key[start..start + 8].try_into().unwrap());
        Ok((n(0), n(8), n(16)))
    }

    fn decode_column_row(
        staged: crate::column_buffer::StagedRow,
    ) -> Result<(u64, u64, u64, ColumnRowMutation)> {
        let key = &staged.mutation.sort_key;
        let (tenant, table, index) = Self::column_row_identity(key)?;
        let row = staged
            .mutation
            .value
            .map(|v| crate::column_buffer::decode_row(&v))
            .transpose()?;
        Ok((
            tenant,
            table,
            index,
            ColumnRowMutation {
                row_id: staged.mutation.row_id,
                expected: staged.expected,
                sort_key: key[24..].to_vec(),
                row,
            },
        ))
    }

    /// Number of spilled pieces and an upper bound on all staged row versions.
    pub(crate) fn private_fragment_shape(&self) -> Option<(usize, usize)> {
        let pending = self.column_pending.borrow();
        let writes = &pending.as_ref()?.writes;
        if writes.fragments.is_empty() {
            return None;
        }
        Some((
            writes.fragments.len(),
            usize::try_from(writes.savepoint()).ok()?,
        ))
    }

    pub(crate) fn column_appends_only(&self) -> bool {
        self.column_pending
            .borrow()
            .as_ref()
            .is_some_and(|pending| {
                !pending.writes.pending
                    && matches!(pending.append_prefix, SqlColumnAppendPrefix::Appending(_))
            })
    }

    /// Some contains the complete set of deleted base rows for this scan.
    /// None retains the general by-ID lookup for updates or oversized tails.
    pub(crate) fn column_base_deletes(
        &self,
        tenant: u64,
        table: u64,
        cancel: &AtomicBool,
    ) -> crate::types::Result<Option<Vec<(u64, u64)>>> {
        use crate::types::{check_cancel, storage};
        let pending = self.column_pending.borrow();
        let Some(pending) = pending.as_ref() else {
            return Ok(Some(Vec::new()));
        };
        let writes = &pending.writes;
        if writes.pending {
            return Err(storage(
                "fragment commit outcome must be resolved before read",
            ));
        }
        let SqlColumnAppendPrefix::OverridesFrom(from) = pending.append_prefix else {
            return Ok(Some(Vec::new()));
        };
        let mut scope = [0; 16];
        scope[..8].copy_from_slice(&tenant.to_be_bytes());
        scope[8..].copy_from_slice(&table.to_be_bytes());
        let mut deleted = Vec::new();
        let mut collect = |rows: &[crate::column_buffer::StagedRow]| {
            for row in rows {
                if row.sequence < from || !row.mutation.sort_key.starts_with(&scope) {
                    continue;
                }
                let Some(seq) = row.expected else {
                    continue;
                };
                if row.mutation.value.is_some()
                    || deleted.len() >= crate::types::MAX_SCAN / std::mem::size_of::<(u64, u64)>()
                {
                    return false;
                }
                deleted.push((row.mutation.row_id, seq));
            }
            true
        };
        for reference in &writes.fragments {
            if reference.end_sequence <= from {
                continue;
            }
            check_cancel(cancel)?;
            let rows = self
                .column_read_private(reference, writes.fragment_bytes)
                .map_err(storage)?;
            if !collect(&rows) {
                return Ok(None);
            }
        }
        if !collect(&writes.buffer.rows) {
            return Ok(None);
        }
        deleted.sort_unstable();
        if deleted.windows(2).any(|pair| pair[0].0 == pair[1].0) {
            return Ok(None);
        }
        Ok(Some(deleted))
    }

    fn sql_column_merge_budget() -> usize {
        #[cfg(not(test))]
        {
            256 * 1024 * 1024
        }
        #[cfg(test)]
        {
            SQL_COLUMN_MERGE_BYTES.with(Cell::get)
        }
    }

    /// A sequence span is only an admission hint (rollback can leave holes).
    /// The caller must validate every live identity and the complete SQL schema.
    pub(crate) fn large_column_append_scope(
        &self,
        block_rows: usize,
    ) -> Result<Option<ColumnAppendScope>> {
        let pending = self.column_pending.borrow();
        let Some(pending) = pending.as_ref() else {
            return Ok(None);
        };
        let Some(first) = pending.writes.fragments.first() else {
            return Ok(None);
        };
        let first = &pending.bounds[first.piece as usize];
        let end = match pending.append_prefix {
            SqlColumnAppendPrefix::Appending(_) => pending.writes.savepoint(),
            SqlColumnAppendPrefix::OverridesFrom(seq) => seq,
        };
        let reaches_merge_limit = end
            >= (Self::sql_column_merge_budget() / (2 * std::mem::size_of::<SqlColumnVersion>()))
                as u64;
        if (!reaches_merge_limit && end < block_rows as u64)
            || !self.new_column_tables.borrow().is_empty()
        {
            return Ok(None);
        }
        Ok(Some(ColumnAppendScope {
            identity: Self::column_row_identity(&first.min_key)?,
        }))
    }

    pub(crate) fn scan_private_column_rows(
        &self,
        cancel: &AtomicBool,
        mut visit: impl FnMut(u64, u64, ColumnRowMutation) -> crate::types::Result<bool>,
    ) -> crate::types::Result<()> {
        self.scan_private_column_entries(cancel, |tenant, table, _, row| visit(tenant, table, row))
            .map_err(scan_read_error)
    }

    fn visit_private_rows(
        &self,
        writes: &crate::column_buffer::PrivateWrites,
        check: impl Fn() -> Result<()>,
        mut emit: impl FnMut(crate::column_buffer::StagedRowRef<'_>) -> Result<bool>,
    ) -> Result<()> {
        for reference in &writes.fragments {
            check()?;
            let value = self.column_pin_private(reference, writes.fragment_bytes)?;
            for row in crate::column_buffer::fragment_rows(&value, reference)? {
                if !emit(row)? {
                    return Ok(());
                }
            }
        }
        for row in &writes.buffer.rows {
            if !emit(row.as_ref())? {
                break;
            }
        }
        Ok(())
    }

    pub(crate) fn scan_private_column_entries(
        &self,
        cancel: &AtomicBool,
        mut visit: impl FnMut(u64, u64, u64, ColumnRowMutation) -> crate::types::Result<bool>,
    ) -> Result<()> {
        let pending = self.column_pending.borrow();
        let Some(pending) = pending.as_ref() else {
            return Ok(());
        };
        let check =
            || crate::types::check_cancel(cancel).map_err(|e| io::Error::other(ScanIoError(e)));
        let writes = &pending.writes;
        let prefix_end = match pending.append_prefix {
            SqlColumnAppendPrefix::Appending(_) => u64::MAX,
            SqlColumnAppendPrefix::OverridesFrom(sequence) => sequence,
        };
        if writes.pending {
            return Err(io::Error::other(
                "fragment commit outcome must be resolved before read",
            ));
        }
        let tail = if prefix_end != u64::MAX {
            self.merge_sql_column_versions(pending, prefix_end, check)?
        } else {
            Vec::new()
        };
        let mut emit = |staged: crate::column_buffer::StagedRow| {
            check()?;
            let sequence = staged.sequence;
            match tail.binary_search_by_key(&staged.mutation.row_id, |version| version.id) {
                Ok(at) if sequence < prefix_end => {
                    if staged.expected != tail[at].origin.expected() {
                        return Err(io::Error::other("inconsistent original row version"));
                    }
                    // The suffix owns this fresh row's latest version.
                    return Ok(true);
                }
                Ok(at) if tail[at].sequence != sequence => return Ok(true),
                Err(_) if sequence >= prefix_end => {
                    return Err(io::Error::other("missing private row version"));
                }
                _ => {}
            }
            let (tenant, table, index, row) = Self::decode_column_row(staged)?;
            visit(tenant, table, index, row).map_err(|e| io::Error::other(ScanIoError(e)))
        };
        for reference in &writes.fragments {
            check()?;
            for row in self.column_read_private(reference, writes.fragment_bytes)? {
                if !emit(row)? {
                    return Ok(());
                }
            }
        }
        for row in &writes.buffer.rows {
            if !emit(row.clone())? {
                break;
            }
        }
        Ok(())
    }

    /// Merge per-fragment row-id runs within a hard budget independent of payload sizes.
    pub(crate) fn plan_sql_column_rows(&self) -> Result<SqlColumnRowPlan> {
        let pending = self.column_pending.borrow();
        let Some(pending) = pending.as_ref() else {
            return Ok(SqlColumnRowPlan(Some(Vec::new())));
        };
        if self.validate_dropped_hidden_append(pending)? {
            return Ok(SqlColumnRowPlan(None));
        }
        self.merge_sql_column_versions(pending, 0, || Ok(()))
            .map(|rows| SqlColumnRowPlan(Some(rows)))
    }

    fn validate_dropped_hidden_append(&self, pending: &SqlColumnPending) -> Result<bool> {
        let writes = &pending.writes;
        let Some(first) = writes.fragments.first() else {
            return Ok(false);
        };
        if writes.pending || !matches!(pending.append_prefix, SqlColumnAppendPrefix::Appending(_)) {
            return Ok(false);
        }
        let prefix = &pending.bounds[first.piece as usize].min_key;
        let (tenant, table, index) = Self::column_row_identity(prefix)?;
        if index != u64::MAX
            || self.new_column_tables.borrow().get(&(tenant, table))
                != Some(&PrivateTableState::Dropped)
        {
            return Ok(false);
        }
        let prefix = &prefix[..24];
        if writes.fragments.iter().any(|fragment| {
            let bounds = &pending.bounds[fragment.piece as usize];
            !bounds.min_key.starts_with(prefix) || !bounds.max_key.starts_with(prefix)
        }) || writes
            .buffer
            .rows
            .iter()
            .any(|row| !row.mutation.sort_key.starts_with(prefix))
        {
            return Ok(false);
        }
        // A single hidden-key run spills in row-ID order. Validate the stream
        // and its payloads without allocating a merge entry for discarded rows.
        let mut previous = 0;
        self.visit_private_rows(
            writes,
            || Ok(()),
            |row| {
                let Some(payload) = row.value.filter(|_| row.expected.is_none()) else {
                    return Err(io::Error::other("invalid append in dropped private table"));
                };
                if row.row_id <= previous
                    || row
                        .sort_key
                        .get(..25)
                        .is_none_or(|key| !key.starts_with(prefix) || key[24] != 1)
                    || row.sort_key.get(25..) != Some(row.row_id.to_be_bytes().as_slice())
                {
                    return Err(io::Error::other(
                        "invalid hidden row key in dropped private table",
                    ));
                }
                previous = row.row_id;
                crate::column_buffer::decode_row(payload)?;
                Ok(true)
            },
        )?;
        Ok(true)
    }

    fn merge_sql_column_versions(
        &self,
        pending: &SqlColumnPending,
        from: u64,
        check: impl Fn() -> Result<()>,
    ) -> Result<Vec<SqlColumnVersion>> {
        use std::{cmp::Reverse, collections::BinaryHeap, mem::size_of};
        let merge_bytes = Self::sql_column_merge_budget();
        let writes = &pending.writes;
        if writes.pending {
            return Err(io::Error::other(
                "fragment commit outcome must be resolved before read",
            ));
        }
        let budget = |message| io::Error::other(crate::types::GenerationBudgetExceeded(message));
        let fragments = writes
            .fragments
            .iter()
            .filter(|fragment| fragment.end_sequence > from);
        let run_count = fragments.clone().count() + 1;
        let overhead = run_count
            .checked_mul(
                size_of::<Vec<SqlColumnVersion>>() + size_of::<Reverse<(u64, u64, usize, usize)>>(),
            )
            .ok_or_else(|| budget("write set merge budget overflow"))?;
        if overhead > merge_bytes {
            return Err(budget("write set merge budget exceeded"));
        }
        let mut runs: Vec<Vec<SqlColumnVersion>> = Vec::new();
        runs.try_reserve_exact(run_count)
            .map_err(|_| budget("write set merge allocation failed"))?;
        let mut count = 0usize;
        let mut add_run = |rows: &[crate::column_buffer::StagedRow]| -> Result<()> {
            check()?;
            let suffix = rows.iter().filter(|row| row.sequence >= from);
            let len = suffix.clone().count();
            count = count
                .checked_add(len)
                .ok_or_else(|| budget("write set merge budget overflow"))?;
            // One copy in the runs and at most one in the final index.
            let bytes = count
                .checked_mul(2 * size_of::<SqlColumnVersion>())
                .and_then(|n| n.checked_add(overhead))
                .ok_or_else(|| budget("write set merge budget overflow"))?;
            if bytes > merge_bytes {
                return Err(budget("write set merge budget exceeded"));
            }
            let mut run = Vec::new();
            run.try_reserve_exact(len)
                .map_err(|_| budget("write set merge allocation failed"))?;
            let tables = self.new_column_tables.borrow();
            for r in suffix {
                let mut origin = match (r.expected, &r.mutation.value) {
                    (Some(seq), _) => SqlColumnOrigin::Existing(seq),
                    (None, Some(_)) => SqlColumnOrigin::Insert,
                    (None, None) => SqlColumnOrigin::RemovedInsert,
                };
                if !tables.is_empty() {
                    let (tenant, table, _) = Self::column_row_identity(&r.mutation.sort_key)?;
                    if tables.get(&(tenant, table)) == Some(&PrivateTableState::Dropped) {
                        if r.expected.is_some() {
                            return Err(io::Error::other("committed row in dropped private table"));
                        }
                        origin = SqlColumnOrigin::DroppedTable;
                    }
                }
                run.push(SqlColumnVersion {
                    id: r.mutation.row_id,
                    sequence: r.sequence,
                    origin,
                });
            }
            run.sort_unstable_by_key(|v| (v.id, v.sequence));
            runs.push(run);
            Ok(())
        };
        for reference in fragments {
            check()?;
            add_run(&self.column_read_private(reference, writes.fragment_bytes)?)?;
        }
        add_run(&writes.buffer.rows)?;
        let mut heap = BinaryHeap::new();
        heap.try_reserve_exact(run_count)
            .map_err(|_| budget("write set merge allocation failed"))?;
        for (i, run) in runs.iter().enumerate() {
            if let Some(v) = run.first() {
                heap.push(Reverse((v.id, v.sequence, i, 0usize)));
            }
        }
        let mut latest: Vec<SqlColumnVersion> = Vec::new();
        latest
            .try_reserve_exact(count)
            .map_err(|_| budget("write set merge allocation failed"))?;
        while let Some(Reverse((_, _, i, j))) = heap.pop() {
            check()?;
            let v = runs[i][j];
            if let Some(last) = latest.last_mut().filter(|last| last.id == v.id) {
                if last.origin.expected() != v.origin.expected() {
                    return Err(io::Error::other("inconsistent original row version"));
                }
                *last = v;
            } else {
                latest.push(v);
            }
            if let Some(next) = runs[i].get(j + 1) {
                heap.push(Reverse((next.id, next.sequence, i, j + 1)));
            }
        }
        Ok(latest)
    }

    pub(crate) fn for_each_column_row(
        &self,
        visit: impl FnMut(u64, u64, u64, ColumnRowMutation) -> Result<()>,
    ) -> Result<()> {
        self.visit_sql_column_rows(&self.plan_sql_column_rows()?, visit)
    }

    /// The plan belongs to this transaction's unchanged staged rows.
    pub(crate) fn visit_sql_column_rows(
        &self,
        plan: &SqlColumnRowPlan,
        mut visit: impl FnMut(u64, u64, u64, ColumnRowMutation) -> Result<()>,
    ) -> Result<()> {
        let pending = self.column_pending.borrow();
        let Some(pending) = pending.as_ref() else {
            return Ok(());
        };
        let writes = &pending.writes;
        let Some(latest) = &plan.0 else {
            return Ok(());
        };
        let mut emit = |staged: crate::column_buffer::StagedRow| -> Result<()> {
            let Ok(i) = latest.binary_search_by_key(&staged.mutation.row_id, |v| v.id) else {
                return Err(io::Error::other("missing private row version"));
            };
            if latest[i].sequence == staged.sequence {
                let (tenant, table, index, row) = Self::decode_column_row(staged)?;
                // Keep decoding the entire private write set, including retired tables.
                if !matches!(latest[i].origin, SqlColumnOrigin::DroppedTable) {
                    visit(tenant, table, index, row)?;
                }
            }
            Ok(())
        };
        for reference in &writes.fragments {
            for row in self.column_read_private(reference, writes.fragment_bytes)? {
                emit(row)?;
            }
        }
        for row in &writes.buffer.rows {
            emit(row.clone())?;
        }
        Ok(())
    }

    fn column_checkpoint(&self) -> u64 {
        self.column_pending
            .borrow()
            .as_ref()
            .map_or(0, |pending| pending.writes.savepoint())
    }
    fn rollback_column(&self, point: u64) -> Result<()> {
        if let Some(pending) = self.column_pending.borrow_mut().as_mut() {
            pending
                .writes
                .rollback(point)
                .map_err(|e| io::Error::other(format!("column rollback: {e:?}")))?;
        }
        Ok(())
    }
    pub(crate) fn has_sql_savepoints(&self) -> bool {
        !self.sql_savepoints.borrow().is_empty()
    }
    pub(crate) fn sql_savepoint(&self, name: String) -> Result<()> {
        if self.statement.borrow().is_some() {
            return Err(io::Error::other("active statement checkpoint"));
        }
        let mut points = self.sql_savepoints.borrow_mut();
        if let Some(index) = points.iter().position(|point| point.name == name) {
            self.release_native_savepoint(points[index].native)?;
            points.truncate(index);
        }
        if self.native_savepoint_depth.get() >= 1024 {
            return Err(io::Error::new(
                io::ErrorKind::OutOfMemory,
                "savepoint limit exceeded",
            ));
        }
        let native = self.native_savepoint()?;
        points.push(SqlSavepoint {
            name,
            native,
            column: self.column_checkpoint(),
            history: self.history.clone(),
            new_column_tables: self.new_column_tables.borrow().clone(),
        });
        Ok(())
    }
    pub(crate) fn sql_rollback_to(&self, name: &str) -> Result<bool> {
        let mut points = self.sql_savepoints.borrow_mut();
        let Some(index) = points.iter().rposition(|point| point.name == name) else {
            return Ok(false);
        };
        let point = &points[index];
        self.rollback_native_savepoint(point.native)?;
        self.rollback_column(point.column)?;
        self.history.restore(&point.history);
        self.new_column_tables
            .borrow_mut()
            .clone_from(&point.new_column_tables);
        let native = self.native_savepoint()?;
        points[index].native = native;
        points.truncate(index + 1);
        Ok(true)
    }
    pub(crate) fn sql_release(&self, name: &str) -> Result<bool> {
        let mut points = self.sql_savepoints.borrow_mut();
        let Some(index) = points.iter().rposition(|point| point.name == name) else {
            return Ok(false);
        };
        self.release_native_savepoint(points[index].native)?;
        points.truncate(index);
        Ok(true)
    }
    #[cfg(test)]
    pub(crate) fn history_pending_rows_for_test(&self) -> usize {
        self.history.row_count()
    }
    #[cfg(test)]
    pub(crate) fn native_savepoint_depth_for_test(&self) -> usize {
        self.native_savepoint_depth.get()
    }
    fn native_savepoint(&self) -> Result<usize> {
        let previous = self.native_savepoint_depth.get();
        let next = previous
            .checked_add(1)
            .ok_or_else(|| io::Error::other("native savepoint depth exhausted"))?;
        self.tx.set_savepoint();
        self.native_limit_savepoints
            .borrow_mut()
            .push(self.native_write_limit.get());
        self.native_savepoint_depth.set(next);
        Ok(previous)
    }

    fn release_native_savepoint(&self, previous: usize) -> Result<()> {
        let depth = self.native_savepoint_depth.get();
        if previous >= depth {
            return Err(io::Error::other("invalid native savepoint depth"));
        }
        for remaining in (previous..depth).rev() {
            if let Err(error) = self.tx.pop_savepoint() {
                self.poisoned.set(true);
                return Err(io::Error::other(error));
            }
            self.native_savepoint_depth.set(remaining);
            self.native_limit_savepoints.borrow_mut().pop();
        }
        Ok(())
    }

    pub(crate) fn begin_statement(&self) -> Result<()> {
        if self.statement.borrow().is_some() {
            return Ok(());
        }
        let history = self.history.begin_statement()?;
        let native = match self.native_savepoint() {
            Ok(native) => native,
            Err(error) => {
                self.history.end_statement(history, true)?;
                return Err(error);
            }
        };
        self.statement.replace(Some(StatementCheckpoint {
            native,
            history,
            column: self.column_checkpoint(),
            new_column_tables: self.new_column_tables.borrow().clone(),
        }));
        Ok(())
    }

    pub(crate) fn end_statement(&self, rollback: bool) -> Result<()> {
        let Some(checkpoint) = self.statement.borrow_mut().take() else {
            return Ok(());
        };
        let result = if rollback {
            self.rollback_native_savepoint(checkpoint.native)
        } else {
            self.release_native_savepoint(checkpoint.native)
        };
        if result.is_err() {
            self.poisoned.set(true);
            return result;
        }
        if rollback {
            self.rollback_column(checkpoint.column)?;
            *self.new_column_tables.borrow_mut() = checkpoint.new_column_tables;
        }
        if let Err(error) = self.history.end_statement(checkpoint.history, rollback) {
            self.poisoned.set(true);
            return Err(error);
        }
        Ok(())
    }

    fn rollback_native_savepoint(&self, previous: usize) -> Result<()> {
        let depth = self.native_savepoint_depth.get();
        if previous >= depth {
            return Err(io::Error::other("invalid native savepoint depth"));
        }
        for remaining in (previous..depth).rev() {
            if let Err(error) = self.tx.rollback_to_savepoint() {
                self.poisoned.set(true);
                return Err(io::Error::other(error));
            }
            self.native_savepoint_depth.set(remaining);
            let limit = self
                .native_limit_savepoints
                .borrow_mut()
                .pop()
                .expect("native savepoint state");
            self.native_write_limit.set(limit);
        }
        Ok(())
    }

    // In-flight writers may hold native keys. They cannot wait on a closed
    // physical gate while creating a history, statement or savepoint view.
    fn try_owned_snapshot(&self) -> Result<ReadTransaction> {
        ReadTransaction::try_new(self.lease.0.clone()).inspect_err(|_| self.poisoned.set(true))
    }

    pub(crate) fn refresh_statement_snapshot(&mut self) -> Result<()> {
        // Index reads and column reads use separate RocksDB snapshots. Prevent
        // a commit between them so they describe the same committed state.
        let owner = self.lease.0.clone();
        let _commit = self.lease.1.then(|| {
            owner
                .commit
                .lock()
                .unwrap_or_else(|error| error.into_inner())
        });
        let column = self.try_owned_snapshot()?;
        if self.lease.1 {
            self.statement_snapshot = Some(self.try_owned_snapshot()?);
        }
        self.column_snapshot = column;
        Ok(())
    }

    pub(crate) fn try_exclusive(&mut self) -> Result<bool> {
        if !self.lease.1 {
            return Ok(true);
        }
        let mut state = self
            .lease
            .0
            .writing
            .lock()
            .map_err(|_| io::Error::other("writer gate poisoned"))?;
        #[cfg(test)]
        if state.test_draining {
            return Ok(false);
        }
        if state.exclusive || state.shared != 1 {
            return Ok(false);
        }
        state.shared = 0;
        state.exclusive = true;
        self.lease.1 = false;
        self.statement_snapshot = None;
        Ok(true)
    }

    // Admission installs a zero-byte handle. Promotion replaces it with the
    // replay reservation from the same transaction budget.
    pub(crate) fn workspace_charge(&self) -> Result<sql_writes::Charge> {
        self.workspace_charge
            .borrow()
            .as_ref()
            .ok_or_else(|| io::Error::other("missing SQL workspace budget"))?
            .reserve(0)
    }

    pub(crate) fn attach_workspace_charge(&self, charge: sql_writes::Charge) {
        *self.workspace_charge.borrow_mut() = Some(charge);
    }

    pub(super) fn column_history_bridge(
        &self,
    ) -> Result<&'static dyn history::ColumnHistoryBridge> {
        self.lease.0.column_history_bridge()
    }
    // Hold the same gate for publication preparation and the durable commit.
    pub(crate) fn with_commit_lock<T>(self, f: impl FnOnce(Self) -> T) -> Result<T> {
        let owner = self.lease.0.clone();
        let _commit = owner
            .commit
            .lock()
            .map_err(|_| io::Error::other("commit gate poisoned"))?;
        drop(owner.visibility.read()?);
        Ok(f(self))
    }

    pub(crate) fn commit_locked(self) -> Result<()> {
        self.commit_locked_typed().map_err(|failure| match failure {
            CommitFailure::Rejected(error) | CommitFailure::Unknown(error) => error,
        })
    }

    pub(crate) fn commit_locked_typed(self) -> std::result::Result<(), CommitFailure> {
        self.commit_locked_with_unknown(|| {})
    }

    pub(crate) fn commit_locked_with_unknown(
        mut self,
        on_unknown: impl FnOnce(),
    ) -> std::result::Result<(), CommitFailure> {
        let result = (|| {
            if self.poisoned.get() {
                return Err(CommitFailure::Rejected(io::Error::other(
                    "transaction cannot commit after a failed statement rollback or visibility check",
                )));
            }
            self.finish_history().map_err(CommitFailure::Rejected)?;
            let owner = self.lease.0.clone();
            #[cfg(test)]
            let barrier = self.test_barrier.borrow_mut().take();
            #[cfg(test)]
            if let Some(barrier) = barrier {
                let mut closed = owner.visibility.close().map_err(CommitFailure::Rejected)?;
                closed.before_native_commit();
                // SAFETY: after entering native commit, self.tx is only dropped;
                // keeping it alive lets the caller fence the engine on an unknown result.
                unsafe { self.tx.commit_retaining() }
                    .map_err(|error| CommitFailure::Unknown(io::Error::other(error)))?;
                test_crash_marker("MORS_TEST_COMMIT_AFTER_NATIVE_BEFORE_REPLY")
                    .map_err(CommitFailure::Unknown)?;
                if FAIL_SQL_AFTER_NATIVE_COMMIT.with(|armed| armed.replace(false)) {
                    return Err(CommitFailure::Unknown(io::Error::other(
                        "injected lost commit acknowledgement",
                    )));
                }
                barrier
                    .entered
                    .send(())
                    .map_err(|error| CommitFailure::Unknown(io::Error::other(error)))?;
                barrier
                    .resume
                    .recv_timeout(std::time::Duration::from_secs(15))
                    .map_err(|error| CommitFailure::Unknown(io::Error::other(error)))?;
                if barrier.fail {
                    return Err(CommitFailure::Unknown(io::Error::other(
                        "simulated WAL barrier failure",
                    )));
                }
                owner
                    .db
                    .flush_wal(true)
                    .map_err(|error| CommitFailure::Unknown(io::Error::other(error)))?;
                closed.durable();
                return Ok(());
            }
            // Ordinary commits use synchronous WAL durability; closing only
            // reader_gate fences concurrent snapshot readers on Unknown without
            // aborting concurrent shared writers calling visibility.try_read.
            let mut closed = owner
                .visibility
                .close_readers()
                .map_err(CommitFailure::Rejected)?;
            closed.before_native_commit();
            // SAFETY: after entering native commit, self.tx is only dropped;
            // keeping it alive lets the caller fence the engine on an unknown result.
            unsafe { self.tx.commit_retaining() }
                .map_err(|error| CommitFailure::Unknown(io::Error::other(error)))?;
            #[cfg(test)]
            test_crash_marker("MORS_TEST_COMMIT_AFTER_NATIVE_BEFORE_REPLY")
                .map_err(CommitFailure::Unknown)?;
            #[cfg(test)]
            if FAIL_SQL_AFTER_NATIVE_COMMIT.with(|armed| armed.replace(false)) {
                return Err(CommitFailure::Unknown(io::Error::other(
                    "injected lost commit acknowledgement",
                )));
            }
            closed.durable();
            Ok(())
        })();
        if matches!(result, Err(CommitFailure::Unknown(_))) {
            self.lease.0.visibility.fault();
            on_unknown();
            #[cfg(test)]
            {
                assert!(self.lease.0.visibility.read().is_err());
                let state = self.lease.0.writing.lock().unwrap();
                assert!(state.exclusive || state.shared > 0);
                TEST_UNKNOWN_RETAINED.with(|observed| observed.set(true));
            }
        }
        result
    }

    pub(crate) fn commit(self) -> Result<()> {
        self.with_commit_lock(Self::commit_locked)?
    }
    pub(crate) fn abort(self) -> Result<()> {
        #[cfg(test)]
        if FAIL_SQL_NATIVE_ABORT.with(|armed| armed.replace(false)) {
            return Err(io::Error::other("injected native abort failure"));
        }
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
        let checkpoint = self.native_savepoint().map_err(crate::types::storage)?;
        match operation() {
            Ok(value) => {
                self.release_native_savepoint(checkpoint)
                    .map_err(crate::types::storage)?;
                Ok(value)
            }
            Err(error) => {
                if let Err(rollback) = self.rollback_native_savepoint(checkpoint) {
                    return Err(crate::types::storage(format!(
                        "protected DROP rollback failed: {rollback}"
                    )));
                }
                self.history.restore(&history);
                Err(error)
            }
        }
    }
    fn put(&self, key: impl AsRef<[u8]>, value: impl AsRef<[u8]>) -> Result<()> {
        self.physical_put(key.as_ref(), value.as_ref())?;
        Ok(())
    }
    fn delete(&self, key: impl AsRef<[u8]>) -> Result<()> {
        self.physical_delete(key.as_ref())?;
        Ok(())
    }
    // Temporary tables alone restore across multiple statement commits. The
    // session creates the savepoint before writing and owns this memory DB.
    pub(crate) fn ephemeral_savepoint(&self) -> Result<Savepoint> {
        Ok(Savepoint(self.try_owned_snapshot()?))
    }
    pub(crate) fn restore_savepoint(&mut self, point: &Savepoint) -> Result<()> {
        if !Arc::ptr_eq(&self.lease.0, &point.0._owner) {
            return Err(io::Error::other("foreign savepoint"));
        }
        self.history = Default::default();
        for item in self.lease.0.db.iterator(IteratorMode::Start) {
            let (key, _) = item.map_err(io::Error::other)?;
            self.physical_delete(key)?;
        }
        for item in point.0.snapshot.iterator(IteratorMode::Start) {
            let (key, value) = item.map_err(io::Error::other)?;
            self.physical_put(key, value)?;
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

#[cfg(test)]
mod service_install_tests {
    use super::*;

    #[test]
    fn exclusive_install_preserves_existing_paths_and_has_one_winner() {
        use std::os::unix::fs::{MetadataExt, symlink};
        let root =
            std::env::temp_dir().join(format!("mors-exclusive-install-{}", std::process::id()));
        std::fs::create_dir(&root).unwrap();
        let stage = root.join("stage");
        let target = root.join("target");
        std::fs::create_dir(&stage).unwrap();
        std::fs::create_dir(&target).unwrap();
        let inode = std::fs::metadata(&target).unwrap().ino();
        assert!(install_new_store(&stage, &target).is_err());
        assert_eq!(std::fs::metadata(&target).unwrap().ino(), inode);
        std::fs::remove_dir(&target).unwrap();
        symlink("missing", &target).unwrap();
        assert!(install_new_store(&stage, &target).is_err());
        assert_eq!(std::fs::read_link(&target).unwrap(), Path::new("missing"));
        std::fs::remove_file(&target).unwrap();
        let second = root.join("second");
        std::fs::create_dir(&second).unwrap();
        let barrier = Arc::new(std::sync::Barrier::new(2));
        let handles: Vec<_> = [stage, second]
            .into_iter()
            .map(|source| {
                let barrier = barrier.clone();
                let target = target.clone();
                std::thread::spawn(move || {
                    barrier.wait();
                    install_new_store(&source, &target).is_ok()
                })
            })
            .collect();
        assert_eq!(
            handles
                .into_iter()
                .map(|thread| thread.join().unwrap())
                .filter(|won| *won)
                .count(),
            1
        );
        std::fs::remove_dir_all(root).unwrap();
    }
}
