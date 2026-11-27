//! Typed SQL tables share one WAL-synchronous RocksDB transaction. The SQL
//! session owns write admission and statement isolation.
use rocksdb::{
    BlockBasedOptions, Cache, Env, IteratorMode, Options, SnapshotWithThreadMode, TransactionDB,
    TransactionDBOptions, TransactionOptions, WriteOptions,
};
use std::{
    cell::{Cell, RefCell},
    collections::BTreeMap,
    io,
    path::{Path, PathBuf},
    sync::{
        Arc, Condvar, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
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
    pub(crate) fn begin_write(&self) -> Result<WriteTransaction> {
        self.begin_write_mode(false)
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
        let lease = WriterLease(self.0.clone(), shared);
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
            column_snapshot: ReadTransaction::new(self.0.clone()),
            statement_snapshot: None,
            #[cfg(test)]
            history_test_clock: None,
            #[cfg(test)]
            column_fail_sync: Cell::new(0),
        };
        write.refresh_statement_snapshot();
        Ok(write)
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
struct WriterLease(Arc<Inner>, bool);
impl Drop for WriterLease {
    fn drop(&mut self) {
        let mut state = self.0.writing.lock().unwrap_or_else(|err| err.into_inner());
        if self.1 {
            state.shared -= 1;
        } else {
            state.exclusive = false;
        }
        self.0.ready.notify_all();
    }
}
pub(crate) struct ReadTransaction {
    snapshot: SnapshotWithThreadMode<'static, TransactionDB>,
    _owner: Arc<Inner>,
    pub(crate) column_access: AtomicBool,
    column_watermark: u64,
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
    column_pending: RefCell<Option<crate::column_buffer::WriteBuffer>>,
    sql_savepoints: RefCell<Vec<SqlSavepoint>>,
    column_snapshot: ReadTransaction,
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
}
impl WriteTransaction {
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
        let mut pending = self.column_pending.borrow_mut();
        if pending.is_none() {
            *pending = Some(
                crate::column_buffer::WriteBuffer::new(true, 65_536, crate::types::MAX_SCAN)
                    .map_err(|e| io::Error::other(format!("column write budget: {e:?}")))?,
            );
        }
        let mut key = Vec::with_capacity(24 + row.sort_key.len());
        key.extend_from_slice(&tenant.to_be_bytes());
        key.extend_from_slice(&table.to_be_bytes());
        key.extend_from_slice(&index.to_be_bytes());
        key.extend_from_slice(&row.sort_key);
        let value = row
            .row
            .map(|row| serde_json::to_vec(&row))
            .transpose()
            .map_err(io::Error::other)?;
        pending
            .as_mut()
            .unwrap()
            .push_with_expected(
                crate::column_buffer::Mutation {
                    row_id: row.row_id,
                    sort_key: key.into_boxed_slice(),
                    value: value.map(Vec::into_boxed_slice),
                },
                row.expected,
            )
            .map_err(|(e, _)| io::Error::other(format!("column write budget: {e:?}")))?;
        Ok(())
    }

    pub(crate) fn column_rows(&self) -> Result<Vec<(u64, u64, u64, ColumnRowMutation)>> {
        let pending = self.column_pending.borrow();
        let Some(buffer) = pending.as_ref() else {
            return Ok(Vec::new());
        };
        let mut rows = buffer.rows.clone();
        rows.sort_unstable_by_key(|row| (row.mutation.row_id, row.sequence));
        for pair in rows.windows(2) {
            if pair[0].mutation.row_id == pair[1].mutation.row_id
                && pair[0].expected != pair[1].expected
            {
                return Err(io::Error::other("inconsistent original row version"));
            }
        }
        rows.dedup_by(|later, first| {
            if later.mutation.row_id == first.mutation.row_id {
                std::mem::swap(later, first);
                true
            } else {
                false
            }
        });
        rows.into_iter()
            .map(|staged| {
                let key = &staged.mutation.sort_key;
                if key.len() < 24 {
                    return Err(io::Error::other("invalid pending column key"));
                }
                let n = |start| u64::from_be_bytes(key[start..start + 8].try_into().unwrap());
                let row = staged
                    .mutation
                    .value
                    .map(|v| serde_json::from_slice(&v))
                    .transpose()
                    .map_err(io::Error::other)?;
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
            })
            .collect()
    }
    fn column_checkpoint(&self) -> u64 {
        self.column_pending
            .borrow()
            .as_ref()
            .map_or(0, |buffer| buffer.savepoint())
    }
    fn rollback_column(&self, point: u64) -> Result<()> {
        if let Some(buffer) = self.column_pending.borrow_mut().as_mut() {
            buffer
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
        self.column_snapshot = ReadTransaction::new(self.lease.0.clone());
        if self.lease.1 {
            self.statement_snapshot = Some(ReadTransaction::new(self.lease.0.clone()));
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

    pub(crate) fn commit(self) -> Result<()> {
        if self.poisoned.get() {
            return Err(io::Error::other(
                "transaction cannot commit after failed statement rollback",
            ));
        }
        // PITR's clock and old values must be published in the same order as
        // the corresponding durable RocksDB commits.
        let _commit = self
            .lease
            .0
            .commit
            .lock()
            .map_err(|_| io::Error::other("commit gate poisoned"))?;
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
