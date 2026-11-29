//! Typed SQL tables share one WAL-synchronous RocksDB transaction. The SQL
//! session owns write admission and statement isolation.
use rocksdb::{
    BlockBasedOptions, Cache, Env, IteratorMode, Options, SnapshotWithThreadMode, TransactionDB,
    TransactionDBOptions, TransactionOptions, WriteOptions,
};
use std::{
    cell::{Cell, RefCell},
    collections::{BTreeMap, BTreeSet},
    io,
    path::{Path, PathBuf},
    sync::{
        Arc, Condvar, Mutex,
        atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
    },
    time::Instant,
};

mod codec;
mod column_space;
pub(crate) mod columns;
pub(crate) mod generation;
pub(crate) mod history;
mod table;
pub(crate) use codec::TableDefinition;
pub(crate) use table::*;
pub(crate) type StorageError = io::Error;
type Result<T> = io::Result<T>;
type NativeTx = rocksdb::Transaction<'static, TransactionDB>;

pub(crate) struct ColumnRowMutation {
    pub(crate) row_id: u64,
    pub(crate) expected: Option<u64>,
    pub(crate) sort_key: Vec<u8>,
    pub(crate) row: Option<crate::types::Row>,
}

struct Inner {
    db: TransactionDB,
    persistent: bool,
    column_object_root: Option<PathBuf>,
    writing: Mutex<WriterState>,
    ready: Condvar,
    commit: Mutex<()>,
    foreground_reads: AtomicUsize,
    foreground_writes: AtomicUsize,
    last_foreground_write: AtomicU64,
    activity_start: Instant,
    // True after an auxiliary write has an uncertain sync outcome.
    column_aux: Mutex<bool>,
    column_candidate: AtomicBool,
    column_protection: Mutex<ColumnProtection>,
    #[cfg(test)]
    fail_column_gc_sync: AtomicBool,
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
        blocks.set_block_cache(&Cache::new_lru_cache(self.cache));
        opts.set_block_based_table_factory(&blocks);
        opts.set_write_buffer_size(self.cache.max(256 * 1024));
        opts.set_max_open_files(128);
        let persistent = env.is_none();
        let column_object_root = if persistent {
            let legacy = path.join("column-objects");
            let root = if path.file_name().is_some_and(|name| name == "mors.rocks") {
                match std::fs::symlink_metadata(&legacy) {
                    Ok(_) => legacy,
                    Err(error) if error.kind() == io::ErrorKind::NotFound => path
                        .parent()
                        .unwrap_or(Path::new("."))
                        .join("column-objects"),
                    Err(error) => return Err(error),
                }
            } else {
                legacy
            };
            Some(root)
        } else {
            None
        };
        let db = TransactionDB::open(&opts, &TransactionDBOptions::default(), path)
            .map_err(io::Error::other)?;
        Ok(Database(Arc::new(Inner {
            db,
            persistent,
            column_object_root,
            writing: Mutex::new(WriterState::default()),
            ready: Condvar::new(),
            commit: Mutex::new(()),
            foreground_reads: AtomicUsize::new(0),
            foreground_writes: AtomicUsize::new(0),
            last_foreground_write: AtomicU64::new(0),
            activity_start: Instant::now(),
            column_aux: Mutex::new(false),
            column_candidate: AtomicBool::new(false),
            column_protection: Mutex::new(ColumnProtection::default()),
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

    pub(crate) fn enable_column_candidate(&self) {
        self.0.column_candidate.store(true, Ordering::Release);
    }
    pub(crate) fn column_safe_watermark(&self) -> Result<u64> {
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
        Builder { cache: 8 << 20 }
    }
}

impl Inner {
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

impl Database {
    // A shared writer cannot bootstrap these counters. Existing column tables
    // created through SQL have already reserved an ID under exclusive admission.
    pub(crate) fn column_ids_initialized(&self) -> Result<bool> {
        for key in [
            b"\x01format\0column_last_row_id".as_slice(),
            b"\x01format\0column_last_block_id",
            b"\x01format\0column_last_transaction_id",
            b"\x01format\0column_last_generation_id",
        ] {
            if self.0.db.get(key).map_err(io::Error::other)?.is_none() {
                return Ok(false);
            }
        }
        Ok(true)
    }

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
        if guard.exclusive || guard.shared != 0 {
            return Ok(None);
        }
        guard.exclusive = true;
        drop(guard);
        Ok(Some(self.write_with_lease(false)))
    }

    // The caller must hold logical locks that exclude every conflicting row,
    // metadata, index and generation change for the lifetime of this lease.
    pub(crate) fn begin_shared_write(&self) -> Result<WriteTransaction> {
        self.begin_write_mode(true)
    }

    fn begin_write_mode(&self, shared: bool) -> Result<WriteTransaction> {
        let mut guard = self
            .0
            .ready
            .wait_while(
                self.0
                    .writing
                    .lock()
                    .map_err(|_| io::Error::other("writer gate poisoned"))?,
                |state| state.exclusive || (!shared && state.shared != 0),
            )
            .map_err(|_| io::Error::other("writer gate poisoned"))?;
        if shared {
            guard.shared += 1;
        } else {
            guard.exclusive = true;
        }
        drop(guard);
        Ok(self.write_with_lease(shared))
    }

    fn write_with_lease(&self, shared: bool) -> WriteTransaction {
        let foreground = !MAINTENANCE_THREAD.with(Cell::get);
        if foreground {
            self.0.foreground_writes.fetch_add(1, Ordering::Relaxed);
            self.0.record_foreground_write();
        }
        let lease = WriterLease(self.0.clone(), shared, foreground);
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
        let mut write = WriteTransaction {
            tx,
            lease,
            columns: Default::default(),
            private_generation: None,
            generation_bytes: 0,
            generation_count: 0,
            native_savepoint_depth: Cell::new(0),
            statement: RefCell::new(None),
            history: Default::default(),
            history_drop_savepoints: std::cell::Cell::new(0),
            poisoned: std::cell::Cell::new(false),
            column_access: AtomicBool::new(false),
            column_pending: RefCell::new(None),
            sql_savepoints: RefCell::new(Vec::new()),
            new_column_tables: RefCell::new(BTreeSet::new()),
            column_snapshot: ReadTransaction::new(self.0.clone()),
            statement_snapshot: None,
            #[cfg(test)]
            history_test_clock: None,
            #[cfg(test)]
            column_fail_sync: Cell::new(0),
        };
        write.refresh_statement_snapshot();
        write
    }
}
pub(crate) trait ReadableDatabase {
    fn begin_read(&self) -> Result<ReadTransaction>;
}
impl ReadableDatabase for Database {
    fn begin_read(&self) -> Result<ReadTransaction> {
        let mut snapshot = ReadTransaction::new(self.0.clone());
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
    snapshot: SnapshotWithThreadMode<'static, TransactionDB>,
    _owner: Arc<Inner>,
    pub(crate) column_access: AtomicBool,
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
        let count = state.seals.get_mut(&self.id).expect("registered seal");
        *count -= 1;
        if *count == 0 {
            state.seals.remove(&self.id);
        }
    }
}

impl Drop for ReadTransaction {
    fn drop(&mut self) {
        if self.foreground {
            self._owner.foreground_reads.fetch_sub(1, Ordering::Relaxed);
        }
        let mut state = self
            ._owner
            .column_protection
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let count = state
            .snapshots
            .get_mut(&self.column_watermark)
            .expect("registered snapshot");
        *count -= 1;
        if *count == 0 {
            state.snapshots.remove(&self.column_watermark);
        }
    }
}
impl ReadTransaction {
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
    pub(crate) fn column_candidate(&self) -> bool {
        self._owner.column_candidate.load(Ordering::Acquire)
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
    fn new(owner: Arc<Inner>) -> Self {
        let mut protection = owner
            .column_protection
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let snapshot = owner.db.snapshot();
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
            column_access: AtomicBool::new(false),
            column_watermark: watermark,
            foreground: false,
        }
    }
}
pub(crate) struct WriteTransaction {
    tx: NativeTx,
    lease: WriterLease,
    columns: columns::ColumnWrites,
    private_generation: Option<generation::Reference>,
    generation_bytes: usize,
    generation_count: usize,
    native_savepoint_depth: Cell<usize>,
    statement: RefCell<Option<StatementCheckpoint>>,
    history: history::Pending,
    statement_snapshot: Option<ReadTransaction>,
    #[cfg(test)]
    history_test_clock: Option<u64>,
    #[cfg(test)]
    column_fail_sync: Cell<u8>,
    history_drop_savepoints: std::cell::Cell<usize>,
    poisoned: std::cell::Cell<bool>,
    pub(crate) column_access: AtomicBool,
    column_pending: RefCell<Option<SqlColumnPending>>,
    sql_savepoints: RefCell<Vec<SqlSavepoint>>,
    new_column_tables: RefCell<BTreeSet<(u64, u64)>>,
    column_snapshot: ReadTransaction,
}
struct SqlColumnPending {
    writes: crate::column_buffer::PrivateWrites,
    owner: Arc<Inner>,
    bounds: Vec<ColumnFragmentBounds>,
}
struct ColumnFragmentBounds {
    min_key: Box<[u8]>,
    max_key: Box<[u8]>,
    min_row: u64,
    max_row: u64,
}
#[cfg(test)]
thread_local! {
    static SQL_COLUMN_SPILL_ROWS: Cell<usize> = const { Cell::new(4) };
    static SQL_COLUMN_MERGE_READS: Cell<usize> = const { Cell::new(0) };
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
    columns: columns::ColumnWrites,
    history: history::Pending,
}
struct StatementCheckpoint {
    native: usize,
    columns: columns::ColumnWrites,
    history: history::Statement,
    column: u64,
    new_column_tables: BTreeSet<(u64, u64)>,
}
impl WriteTransaction {
    pub(crate) fn record_new_column_table(&self, tenant: u64, table: u64) {
        self.new_column_tables.borrow_mut().insert((tenant, table));
    }

    pub(crate) fn is_new_column_table(&self, tenant: u64, table: u64) -> bool {
        self.new_column_tables.borrow().contains(&(tenant, table))
    }
    #[cfg(test)]
    pub(crate) fn set_sql_spill_rows_for_test(rows: usize) {
        SQL_COLUMN_SPILL_ROWS.with(|limit| limit.set(rows));
    }
    #[cfg(test)]
    pub(crate) fn take_sql_merge_reads_for_test() -> usize {
        SQL_COLUMN_MERGE_READS.with(|count| count.replace(0))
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
            });
        }
        let pending = pending.as_mut().unwrap();
        let mut key = Vec::with_capacity(24 + row.sort_key.len());
        key.extend_from_slice(&tenant.to_be_bytes());
        key.extend_from_slice(&table.to_be_bytes());
        key.extend_from_slice(&index.to_be_bytes());
        key.extend_from_slice(&row.sort_key);
        let value = row
            .row
            .map(|row| crate::column_buffer::encode_row(&row))
            .transpose()?;
        let mut mutation = Mutation {
            row_id: row.row_id,
            sort_key: key.into_boxed_slice(),
            value: value.map(Vec::into_boxed_slice),
        };
        loop {
            match pending.writes.push_with_expected(mutation, row.expected) {
                Ok(_) => break,
                Err((BufferError::Full, returned)) if pending.writes.buffer.len() != 0 => {
                    self.flush_column_pending(pending)?;
                    mutation = returned;
                }
                Err((error, _)) => {
                    return Err(io::Error::other(format!("column write budget: {error:?}")));
                }
            }
        }
        if pending.writes.buffer.len() == pending.writes.buffer.row_limit {
            self.flush_column_pending(pending)?;
        }
        Ok(())
    }

    fn flush_column_pending(&self, pending: &mut SqlColumnPending) -> Result<()> {
        let writes = &mut pending.writes;
        pending
            .bounds
            .try_reserve(1)
            .map_err(|_| io::Error::other("fragment bounds allocation failed"))?;
        let rows = &writes.buffer.rows;
        fn prefix(row: &crate::column_buffer::StagedRow) -> &[u8] {
            &row.mutation.sort_key
        }
        let min_key = rows
            .iter()
            .map(prefix)
            .min()
            .ok_or_else(|| io::Error::other("empty column fragment"))?
            .into();
        let max_key = rows.iter().map(prefix).max().unwrap().into();
        let min_row = rows.iter().map(|row| row.mutation.row_id).min().unwrap();
        let max_row = rows.iter().map(|row| row.mutation.row_id).max().unwrap();
        if writes.owner == 0 {
            writes.owner = *self.column_reserve_ids(2, 1)?.start();
        }
        writes.stage_in(self)?;
        pending.bounds.push(ColumnFragmentBounds {
            min_key,
            max_key,
            min_row,
            max_row,
        });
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

    fn decode_column_row(
        staged: crate::column_buffer::StagedRow,
    ) -> Result<(u64, u64, u64, ColumnRowMutation)> {
        let key = &staged.mutation.sort_key;
        if key.len() < 24 {
            return Err(io::Error::other("invalid pending column key"));
        }
        let n = |start| u64::from_be_bytes(key[start..start + 8].try_into().unwrap());
        let row = staged
            .mutation
            .value
            .map(|v| crate::column_buffer::decode_row(&v))
            .transpose()?;
        Ok((
            n(0),
            n(8),
            n(16),
            ColumnRowMutation {
                row_id: staged.mutation.row_id,
                expected: staged.expected,
                sort_key: key[24..].to_vec(),
                row,
            },
        ))
    }

    /// Merge per-fragment row-id runs, then revisit each fragment once to emit
    /// only its latest visible version. The compact version index has a hard
    /// memory limit independent of the size of the staged row payloads.
    pub(crate) fn for_each_column_row(
        &self,
        mut visit: impl FnMut(u64, u64, u64, ColumnRowMutation) -> Result<()>,
    ) -> Result<()> {
        use std::{cmp::Reverse, collections::BinaryHeap, mem::size_of};
        #[derive(Clone, Copy)]
        struct Version {
            id: u64,
            sequence: u64,
            expected: Option<u64>,
        }
        const MERGE_BYTES: usize = 256 * 1024 * 1024;
        let pending = self.column_pending.borrow();
        let Some(pending) = pending.as_ref() else {
            return Ok(());
        };
        let writes = &pending.writes;
        if writes.pending {
            return Err(io::Error::other(
                "fragment commit outcome must be resolved before read",
            ));
        }
        let run_count = writes.fragments.len() + 1;
        let overhead = run_count
            .checked_mul(size_of::<Vec<Version>>() + size_of::<Reverse<(u64, u64, usize, usize)>>())
            .ok_or_else(|| io::Error::other("write set merge budget overflow"))?;
        if overhead > MERGE_BYTES {
            return Err(io::Error::other("write set merge budget exceeded"));
        }
        let mut runs: Vec<Vec<Version>> = Vec::new();
        runs.try_reserve_exact(run_count)
            .map_err(|_| io::Error::other("write set merge allocation failed"))?;
        let mut count = 0usize;
        let mut add_run = |rows: &[crate::column_buffer::StagedRow]| -> Result<()> {
            count = count
                .checked_add(rows.len())
                .ok_or_else(|| io::Error::other("write set merge budget overflow"))?;
            // One copy in the runs and at most one in the final index.
            let bytes = count
                .checked_mul(2 * size_of::<Version>())
                .and_then(|n| n.checked_add(overhead))
                .ok_or_else(|| io::Error::other("write set merge budget overflow"))?;
            if bytes > MERGE_BYTES {
                return Err(io::Error::other("write set merge budget exceeded"));
            }
            let mut run = Vec::new();
            run.try_reserve_exact(rows.len())
                .map_err(|_| io::Error::other("write set merge allocation failed"))?;
            run.extend(rows.iter().map(|r| Version {
                id: r.mutation.row_id,
                sequence: r.sequence,
                expected: r.expected,
            }));
            run.sort_unstable_by_key(|v| (v.id, v.sequence));
            runs.push(run);
            Ok(())
        };
        for reference in &writes.fragments {
            add_run(&self.column_read_private(reference, writes.fragment_bytes)?)?;
        }
        add_run(&writes.buffer.rows)?;
        let mut heap = BinaryHeap::new();
        heap.try_reserve_exact(run_count)
            .map_err(|_| io::Error::other("write set merge allocation failed"))?;
        for (i, run) in runs.iter().enumerate() {
            if let Some(v) = run.first() {
                heap.push(Reverse((v.id, v.sequence, i, 0usize)));
            }
        }
        let mut latest: Vec<Version> = Vec::new();
        latest
            .try_reserve_exact(count)
            .map_err(|_| io::Error::other("write set merge allocation failed"))?;
        while let Some(Reverse((_, _, i, j))) = heap.pop() {
            let v = runs[i][j];
            if let Some(last) = latest.last_mut().filter(|last| last.id == v.id) {
                if last.expected != v.expected {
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
        drop(runs);
        drop(heap);
        let mut emit = |staged: crate::column_buffer::StagedRow| -> Result<()> {
            let Ok(i) = latest.binary_search_by_key(&staged.mutation.row_id, |v| v.id) else {
                return Err(io::Error::other("missing private row version"));
            };
            if latest[i].sequence == staged.sequence {
                let (tenant, table, index, row) = Self::decode_column_row(staged)?;
                visit(tenant, table, index, row)?;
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
            columns: self.columns.clone(),
            history: self.history.clone(),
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
        self.columns.restore(&point.columns);
        self.history.restore(&point.history);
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
    pub(crate) fn column_candidate(&self) -> bool {
        self.lease.0.column_candidate.load(Ordering::Acquire)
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
            columns: self.columns.clone(),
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
            self.columns.restore(&checkpoint.columns);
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
        }
        Ok(())
    }

    pub(crate) fn refresh_statement_snapshot(&mut self) {
        // Index reads and column reads use separate RocksDB snapshots. Prevent
        // a commit between them so they describe the same committed state.
        let owner = self.lease.0.clone();
        let _commit = self.lease.1.then(|| {
            owner
                .commit
                .lock()
                .unwrap_or_else(|error| error.into_inner())
        });
        self.column_snapshot = ReadTransaction::new(owner.clone());
        if self.lease.1 {
            self.statement_snapshot = Some(ReadTransaction::new(owner.clone()));
        }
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
        if state.exclusive || state.shared != 1 {
            return Ok(false);
        }
        state.shared = 0;
        state.exclusive = true;
        self.lease.1 = false;
        self.statement_snapshot = None;
        Ok(true)
    }

    // Hold the same gate for publication preparation and the durable commit.
    pub(crate) fn with_commit_lock<T>(self, f: impl FnOnce(Self) -> T) -> Result<T> {
        let owner = self.lease.0.clone();
        let _commit = owner
            .commit
            .lock()
            .map_err(|_| io::Error::other("commit gate poisoned"))?;
        Ok(f(self))
    }

    pub(crate) fn commit_locked(self) -> Result<()> {
        if self.poisoned.get() {
            return Err(io::Error::other(
                "transaction cannot commit after failed statement rollback",
            ));
        }
        self.finish_history()?;
        self.tx.commit().map_err(io::Error::other)
    }

    pub(crate) fn commit(self) -> Result<()> {
        self.with_commit_lock(Self::commit_locked)?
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
