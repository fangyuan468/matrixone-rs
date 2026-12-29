//! Immutable local objects for independently addressable MCOL column blocks.
//! The catalog publishes references only after `persist` succeeds.
use crate::lock_order::{LockLevel, OrderedMutex, OrderedMutexGuard};
use crate::rocks::{ScanIo, scan_io};
use std::collections::{BTreeMap, HashMap, VecDeque};
use std::fs::{self, File, OpenOptions};
use std::hash::{Hash, Hasher};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::os::unix::fs::{FileExt, MetadataExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, OnceLock, TryLockError, mpsc};

const HEADER: u64 = 32;
const ENTRY: u64 = 32;
const MCOL_VERSION: u16 = 1;
const OBJECT_VERSION: u16 = 2;
const DIRECTORY_ENTRY: u64 = 40;
const FOOTER: u64 = 32;
const MAX_DIRECTORY_ENTRIES: u32 = 65_536;
// A cache miss may materialize the complete v2 directory during an object
// read. The test scan reserves this upper bound before entering the owner.
pub(crate) const MAX_READ_DIRECTORY_BYTES: usize =
    MAX_DIRECTORY_ENTRIES as usize * DIRECTORY_ENTRY as usize;
static TEMP_SEQUENCE: AtomicU64 = AtomicU64::new(0);
#[cfg(test)]
pub(crate) static FAIL_AFTER_PAYLOAD_ONCE: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);
const CACHE_SHARDS: usize = 16;
const CACHE_HANDLES: usize = 512;
const CACHE_BYTES: usize = 32 * 1024 * 1024;
const SHARD_CACHE_HANDLES: usize = CACHE_HANDLES / CACHE_SHARDS;
const SHARD_CACHE_BYTES: usize = CACHE_BYTES / CACHE_SHARDS;

#[derive(Clone, Copy, PartialEq, Eq)]
struct FileIdentity {
    device: u64,
    inode: u64,
    len: u64,
    modified: (i64, i64),
    changed: (i64, i64),
}

impl FileIdentity {
    fn from_metadata(meta: &fs::Metadata) -> Self {
        Self {
            device: meta.dev(),
            inode: meta.ino(),
            len: meta.len(),
            modified: (meta.mtime(), meta.mtime_nsec()),
            changed: (meta.ctime(), meta.ctime_nsec()),
        }
    }
}

struct CachedObject {
    path: PathBuf,
    identity: FileIdentity,
    version: u16,
    count: u64,
    directory_offset: u64,
    directory: Vec<u8>,
}

#[derive(Default)]
struct ObjectCache {
    entries: HashMap<PathBuf, (u64, Arc<CachedObject>)>,
    lru: BTreeMap<u64, PathBuf>,
    next_tick: u64,
    bytes: usize,
}

impl ObjectCache {
    fn remove(&mut self, path: &Path) {
        if let Some((tick, entry)) = self.entries.remove(path) {
            self.lru.remove(&tick);
            self.bytes -= entry.directory.len();
        }
    }
    fn touch(&mut self, path: &Path, identity: FileIdentity) -> Option<Arc<CachedObject>> {
        let matches = self
            .entries
            .get(path)
            .is_some_and(|(_, entry)| entry.identity == identity);
        if !matches {
            self.remove(path);
            return None;
        }
        let (old_tick, entry) = self.entries.get_mut(path).expect("checked entry");
        self.lru.remove(old_tick);
        self.next_tick = self.next_tick.wrapping_add(1);
        *old_tick = self.next_tick;
        let result = Arc::clone(entry);
        self.lru.insert(self.next_tick, path.to_path_buf());
        Some(result)
    }
    fn insert(&mut self, path: PathBuf, entry: Arc<CachedObject>) {
        self.remove(&path);
        // A single directory larger than the shard budget is intentionally
        // uncached. Evicting healthy entries cannot make this entry fit and
        // would turn every access into a shard-wide cache flush.
        if entry.directory.len() > SHARD_CACHE_BYTES {
            return;
        }
        while self.entries.len() >= SHARD_CACHE_HANDLES
            || self.bytes + entry.directory.len() > SHARD_CACHE_BYTES
        {
            let Some((_, oldest_path)) = self.lru.pop_first() else {
                return;
            };
            if let Some((_, old)) = self.entries.remove(&oldest_path) {
                self.bytes -= old.directory.len();
            }
        }
        self.next_tick = self.next_tick.wrapping_add(1);
        let tick = self.next_tick;
        self.bytes += entry.directory.len();
        self.lru.insert(tick, path.clone());
        self.entries.insert(path, (tick, entry));
    }
}

fn cache_shards() -> &'static [OrderedMutex<ObjectCache>; CACHE_SHARDS] {
    static CACHE: OnceLock<[OrderedMutex<ObjectCache>; CACHE_SHARDS]> = OnceLock::new();
    CACHE.get_or_init(|| {
        std::array::from_fn(|_| {
            OrderedMutex::new(LockLevel::ObjectCacheShard, ObjectCache::default())
        })
    })
}

fn shard_index(path: &Path) -> usize {
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    path.hash(&mut hasher);
    (hasher.finish() as usize) & (CACHE_SHARDS - 1)
}

fn cache_for(path: &Path) -> &'static OrderedMutex<ObjectCache> {
    &cache_shards()[shard_index(path)]
}

static CACHE_HITS: AtomicU64 = AtomicU64::new(0);
static CACHE_MISSES: AtomicU64 = AtomicU64::new(0);
static CACHE_LOCK_WAITS: AtomicU64 = AtomicU64::new(0);
static CACHE_ERRORS: AtomicU64 = AtomicU64::new(0);
static CACHE_CANCELLATIONS: AtomicU64 = AtomicU64::new(0);

fn cache_lock(path: &Path) -> OrderedMutexGuard<'static, ObjectCache> {
    let shard = cache_for(path);
    match shard.try_lock() {
        Ok(guard) => guard,
        Err(TryLockError::WouldBlock) => {
            CACHE_LOCK_WAITS.fetch_add(1, Ordering::Relaxed);
            shard.lock().unwrap_or_else(|err| err.into_inner())
        }
        Err(TryLockError::Poisoned(err)) => err.into_inner(),
    }
}

#[cfg(test)]
pub(crate) fn with_cache_lock_for_test<T>(run: impl FnOnce() -> T) -> T {
    // Acquire all shards in fixed index order via try_lock/lock so test callers
    // can deterministically pause any cached object path without triggering
    // same-level assertions across shards.
    let mut guards = Vec::with_capacity(CACHE_SHARDS);
    for shard in cache_shards() {
        let g = loop {
            match shard.try_lock() {
                Ok(g) => break g,
                Err(TryLockError::Poisoned(err)) => break err.into_inner(),
                Err(TryLockError::WouldBlock) => std::thread::yield_now(),
            }
        };
        guards.push(g);
    }
    let out = run();
    drop(guards);
    out
}

#[cfg(test)]
pub(crate) fn cache_metrics_for_test() -> (u64, u64, u64, u64, u64) {
    (
        CACHE_HITS.load(Ordering::Relaxed),
        CACHE_MISSES.load(Ordering::Relaxed),
        CACHE_LOCK_WAITS.load(Ordering::Relaxed),
        CACHE_ERRORS.load(Ordering::Relaxed),
        CACHE_CANCELLATIONS.load(Ordering::Relaxed),
    )
}

#[cfg(test)]
fn cached_object(path: &Path, id: u64, budget: usize) -> io::Result<(Arc<CachedObject>, usize)> {
    cached_object_with_io(path, id, budget, None)
}

fn cached_object_with_io(
    path: &Path,
    id: u64,
    budget: usize,
    io: Option<&ScanIo<'_>>,
) -> io::Result<(Arc<CachedObject>, usize)> {
    // Check the path on every read: catalog GC unlinks objects independently of
    // this owner. An in-flight Arc remains valid only until that read finishes.
    let identity = match scan_io(io, || fs::metadata(path)) {
        Ok(meta) => FileIdentity::from_metadata(&meta),
        Err(error) => {
            if error
                .get_ref()
                .is_some_and(|source| source.is::<crate::rocks::ScanIoError>())
            {
                CACHE_CANCELLATIONS.fetch_add(1, Ordering::Relaxed);
            } else {
                CACHE_ERRORS.fetch_add(1, Ordering::Relaxed);
            }
            if !error
                .get_ref()
                .is_some_and(|e| e.is::<crate::rocks::ScanIoError>())
            {
                // The ordinary cleanup can block; the gate checks cancellation before
                // entering it, and the sentinel avoids reacquiring CPU on an error path.
                let _ = scan_io(io, || {
                    if io.is_some() {
                        // Another installation may hold this lock during metadata I/O.
                        // The failed path is revalidated on its next access.
                        if let Ok(mut cache) = cache_for(path).try_lock() {
                            cache.remove(path);
                        }
                    } else {
                        cache_lock(path).remove(path);
                    }
                    Err::<(), _>(io::Error::other("cache cleanup after failed read"))
                });
            }
            return Err(error);
        }
    };
    // The guard must be dropped inside the handoff, before reacquiring CPU.
    let hit = scan_io(io, || Ok(cache_lock(path).touch(path, identity)))?;
    if let Some(hit) = hit {
        CACHE_HITS.fetch_add(1, Ordering::Relaxed);
        return Ok((hit, 0));
    }
    CACHE_MISSES.fetch_add(1, Ordering::Relaxed);
    let file = scan_io(io, || File::open(path))?;
    let opened = FileIdentity::from_metadata(&scan_io(io, || file.metadata())?);
    if opened != identity {
        return Err(invalid("object changed during open"));
    }
    let actual = identity.len;
    let mut header = [0; 32];
    scan_io(io, || file.read_exact_at(&mut header, 0))?;
    let version = u16::from_le_bytes([header[4], header[5]]);
    if &header[..4] != b"MOBJ"
        || version != OBJECT_VERSION
        || header[6..8] != [0, 0]
        || u64_at(&header, 8) != id
        || u32_at(&header, 16) == 0
        || u64_at(&header, 20) != actual
        || u32_at(&header, 28) != crc32fast::hash(&header[..28])
    {
        return Err(invalid("invalid object header or size"));
    }
    let count = u64::from(u32_at(&header, 16));
    if count > actual.saturating_sub(HEADER) / ENTRY {
        return Err(invalid("invalid object entry count"));
    }
    if actual < HEADER + FOOTER {
        return Err(invalid("truncated object footer"));
    }
    let mut tail = [0; 32];
    scan_io(io, || file.read_exact_at(&mut tail, actual - FOOTER))?;
    let directory_offset = u64_at(&tail, 8);
    if &tail[..4] != b"MEND"
        || tail[4..6] != OBJECT_VERSION.to_le_bytes()
        || tail[6..8] != [0; 2]
        || tail[20..28] != [0; 8]
        || u64::from(u32_at(&tail, 16)) != count
        || count > u64::from(MAX_DIRECTORY_ENTRIES)
        || u32_at(&tail, 28) != crc32fast::hash(&tail[..28])
        || directory_offset < HEADER
        || directory_offset
            .checked_add(count * DIRECTORY_ENTRY)
            .and_then(|n| n.checked_add(FOOTER))
            != Some(actual)
    {
        return Err(invalid("invalid object footer"));
    }
    let size = (count * DIRECTORY_ENTRY) as usize;
    let directory_used = size
        .checked_add(64)
        .ok_or_else(|| input("object directory exceeds budget"))?;
    if directory_used > budget {
        return Err(input("object directory exceeds budget"));
    }
    let mut directory = Vec::new();
    directory
        .try_reserve_exact(size)
        .map_err(|_| input("object directory allocation failed"))?;
    directory.resize(size, 0);
    scan_io(io, || file.read_exact_at(&mut directory, directory_offset))?;
    let entry = Arc::new(CachedObject {
        path: path.to_owned(),
        identity,
        version,
        count,
        directory_offset,
        directory,
    });
    // Revalidate file identity outside the shard lock, then install under the shard lock.
    scan_io(io, || {
        if FileIdentity::from_metadata(&fs::metadata(path)?) != identity {
            return Err(invalid("object changed during open"));
        }
        let mut cache = cache_lock(path);
        cache.insert(path.to_owned(), Arc::clone(&entry));
        Ok(())
    })?;
    Ok((entry, directory_used))
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct ObjectRange {
    pub object_id: u64,
    pub block_id: u64,
    pub column_id: u32,
    pub offset: u64,
    pub len: u64,
    pub checksum: u32,
    pub directory_index: u32,
}

pub(crate) struct ColumnObjects {
    root: PathBuf,
}

fn invalid(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

fn input(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, message)
}

fn u32_at(bytes: &[u8], offset: usize) -> u32 {
    u32::from_le_bytes(bytes[offset..offset + 4].try_into().unwrap())
}

fn u64_at(bytes: &[u8], offset: usize) -> u64 {
    u64::from_le_bytes(bytes[offset..offset + 8].try_into().unwrap())
}

fn mcol(bytes: &[u8], budget: usize, verify_lz4: bool) -> io::Result<()> {
    if bytes.len() < 32
        || &bytes[..4] != b"MCOL"
        || bytes[4..6] != MCOL_VERSION.to_le_bytes()
        || bytes[9] > 2
        || bytes[10..12] != [0, 0]
    {
        return Err(invalid("invalid MCOL header or version"));
    }
    let length = u32_at(bytes, 24) as usize;
    let payload = &bytes[32..];
    let mut crc = crc32fast::Hasher::new();
    crc.update(&bytes[..28]);
    crc.update(payload);
    if crc.finalize() != u32_at(bytes, 28) {
        return Err(invalid("MCOL checksum mismatch"));
    }
    if bytes[9] == 0 && payload.len() != length {
        return Err(invalid("invalid MCOL length"));
    }
    if bytes[9] == 1 {
        if !payload.len().is_multiple_of(2) {
            return Err(invalid("invalid MCOL RLE"));
        }
        let mut expanded = 0usize;
        for pair in payload.chunks_exact(2) {
            if pair[0] == 0 {
                return Err(invalid("invalid MCOL RLE"));
            }
            expanded = expanded
                .checked_add(pair[0] as usize)
                .ok_or_else(|| invalid("MCOL RLE length overflow"))?;
            if expanded > length {
                return Err(invalid("invalid MCOL RLE length"));
            }
        }
        if expanded != length {
            return Err(invalid("invalid MCOL RLE length"));
        }
    }
    if bytes[9] == 2 {
        if length > budget {
            return Err(input("column exceeds budget"));
        }
        if length > 0 && payload.is_empty() {
            return Err(invalid("invalid MCOL LZ4"));
        }
        if verify_lz4 {
            let mut expanded = Vec::new();
            expanded
                .try_reserve_exact(length)
                .map_err(|_| input("column allocation failed"))?;
            expanded.resize(length, 0);
            let written = lz4_flex::block::decompress_into(payload, &mut expanded)
                .map_err(|_| invalid("invalid MCOL LZ4"))?;
            if written != length {
                return Err(invalid("invalid MCOL LZ4 length"));
            }
        }
    }
    Ok(())
}

fn object_header(id: u64, count: u32, size: u64, version: u16) -> [u8; 32] {
    let mut out = [0u8; 32];
    out[..4].copy_from_slice(b"MOBJ");
    out[4..6].copy_from_slice(&version.to_le_bytes());
    out[8..16].copy_from_slice(&id.to_le_bytes());
    out[16..20].copy_from_slice(&count.to_le_bytes());
    out[20..28].copy_from_slice(&size.to_le_bytes());
    let checksum = crc32fast::hash(&out[..28]);
    out[28..32].copy_from_slice(&checksum.to_le_bytes());
    out
}

fn entry_header(range: &ObjectRange) -> [u8; 32] {
    let mut out = [0u8; 32];
    out[..8].copy_from_slice(&range.block_id.to_le_bytes());
    out[8..12].copy_from_slice(&range.column_id.to_le_bytes());
    out[16..24].copy_from_slice(&range.len.to_le_bytes());
    out[24..28].copy_from_slice(&range.checksum.to_le_bytes());
    let checksum = crc32fast::hash(&out[..28]);
    out[28..32].copy_from_slice(&checksum.to_le_bytes());
    out
}

fn directory_entry(range: &ObjectRange) -> [u8; 40] {
    let mut out = [0u8; 40];
    out[..8].copy_from_slice(&range.block_id.to_le_bytes());
    out[8..12].copy_from_slice(&range.column_id.to_le_bytes());
    out[16..24].copy_from_slice(&range.offset.to_le_bytes());
    out[24..32].copy_from_slice(&range.len.to_le_bytes());
    out[32..36].copy_from_slice(&range.checksum.to_le_bytes());
    let checksum = crc32fast::hash(&out[..36]);
    out[36..40].copy_from_slice(&checksum.to_le_bytes());
    out
}

fn footer(offset: u64, count: u32) -> [u8; 32] {
    let mut out = [0u8; 32];
    out[..4].copy_from_slice(b"MEND");
    out[4..6].copy_from_slice(&OBJECT_VERSION.to_le_bytes());
    out[8..16].copy_from_slice(&offset.to_le_bytes());
    out[16..20].copy_from_slice(&count.to_le_bytes());
    let crc = crc32fast::hash(&out[..28]);
    out[28..32].copy_from_slice(&crc.to_le_bytes());
    out
}

type SyncJob = Box<dyn FnOnce() -> io::Result<()> + Send + 'static>;

struct SyncPool {
    sender: mpsc::SyncSender<(SyncJob, mpsc::Sender<io::Result<()>>)>,
}

impl SyncPool {
    fn shared() -> &'static Self {
        static POOL: OnceLock<SyncPool> = OnceLock::new();
        POOL.get_or_init(|| {
            const WORKERS: usize = 4;
            const QUEUE: usize = 8;
            let (sender, receiver) =
                mpsc::sync_channel::<(SyncJob, mpsc::Sender<io::Result<()>>)>(QUEUE);
            let receiver = Arc::new(std::sync::Mutex::new(receiver));
            for index in 0..WORKERS {
                let receiver = Arc::clone(&receiver);
                std::thread::Builder::new()
                    .name(format!("mobj-sync-{index}"))
                    .stack_size(128 * 1024)
                    .spawn(move || {
                        loop {
                            let Ok((job, result)) = receiver
                                .lock()
                                .unwrap_or_else(|error| error.into_inner())
                                .recv()
                            else {
                                break;
                            };
                            let _ = result.send(job());
                        }
                    })
                    .expect("mobj sync worker pool must start");
            }
            SyncPool { sender }
        })
    }

    fn submit(&self, job: SyncJob) -> io::Result<mpsc::Receiver<io::Result<()>>> {
        let (result, receiver) = mpsc::channel();
        self.sender
            .send((job, result))
            .map_err(|_| io::Error::other("object sync worker pool stopped"))?;
        Ok(receiver)
    }
}

pub(crate) enum PendingLink {
    Ready(Box<dyn FnOnce() -> io::Result<()> + Send>),
    Running(mpsc::Receiver<io::Result<()>>),
}

impl PendingLink {
    pub(crate) fn start(self) -> io::Result<Self> {
        match self {
            Self::Ready(job) => SyncPool::shared().submit(job).map(Self::Running),
            running => Ok(running),
        }
    }
    pub(crate) fn join(self) -> io::Result<()> {
        match self {
            Self::Running(receiver) => receiver
                .recv()
                .unwrap_or_else(|_| Err(io::Error::other("object sync task panicked"))),
            Self::Ready(job) => job(),
        }
    }
}

struct TempFile(PathBuf);
impl Drop for TempFile {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

#[cfg(test)]
thread_local! {
    pub(crate) static FAIL_BACKGROUND_SYNC: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    pub(crate) static OBJECT_DIR_SYNCS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    pub(crate) static FAIL_OBJECT_DIR_SYNC: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

pub(crate) fn sync_object_directory(root: &std::path::Path) -> io::Result<()> {
    #[cfg(test)]
    {
        OBJECT_DIR_SYNCS.with(|count| count.set(count.get() + 1));
        if FAIL_OBJECT_DIR_SYNC.with(|flag| flag.replace(false)) {
            return Err(io::Error::other("injected object directory sync failure"));
        }
    }
    File::open(root)?.sync_all()
}

impl ColumnObjects {
    /// `root` must already exist; its creation and parent durability belong to the caller.
    pub(crate) fn open(root: &Path) -> io::Result<Self> {
        if !fs::metadata(root)?.is_dir() {
            return Err(input("object root is not a directory"));
        }
        Ok(Self {
            root: root.to_owned(),
        })
    }

    fn path(&self, id: u64) -> PathBuf {
        self.root.join(format!("{id:016x}.mobj"))
    }

    pub(crate) fn evict(&self, object_id: u64) {
        let path = self.path(object_id);
        cache_lock(&path).remove(&path);
    }

    fn temporary(&self) -> io::Result<(TempFile, File)> {
        loop {
            let seq = TEMP_SEQUENCE.fetch_add(1, Ordering::Relaxed);
            let path = self
                .root
                .join(format!(".{}.{}.tmp", std::process::id(), seq));
            match OpenOptions::new()
                .write(true)
                .read(true)
                .create_new(true)
                .open(&path)
            {
                Ok(file) => return Ok((TempFile(path), file)),
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(e),
            }
        }
    }

    /// Budget includes the object bytes and returned range array, even though
    /// input payloads are borrowed and streamed to the file.
    pub(crate) fn persist(
        &self,
        object_id: u64,
        columns: &[(u64, u32, &[u8])],
        budget: usize,
    ) -> io::Result<Vec<ObjectRange>> {
        let ranges = self.link_version(object_id, columns, budget, None, None)?;
        sync_object_directory(&self.root)?;
        Ok(ranges)
    }

    /// The caller owns a durable ID reservation and a pending seal.
    pub(crate) fn create_reserved(&self, id: u64) -> io::Result<File> {
        OpenOptions::new()
            .write(true)
            .read(true)
            .create_new(true)
            .open(self.path(id))
    }

    /// Only for guarded, unpublished objects. The loader must sync their
    /// common directory after the last link and before publishing any MREF.
    pub(crate) fn link_unpublished(
        &self,
        object_id: u64,
        columns: &[(u64, u32, &[u8])],
        budget: usize,
        pending: Option<&mut VecDeque<PendingLink>>,
        reserved: Option<File>,
    ) -> io::Result<Vec<ObjectRange>> {
        self.link_version(object_id, columns, budget, pending, reserved)
    }

    fn link_version(
        &self,
        object_id: u64,
        columns: &[(u64, u32, &[u8])],
        budget: usize,
        pending: Option<&mut VecDeque<PendingLink>>,
        reserved: Option<File>,
    ) -> io::Result<Vec<ObjectRange>> {
        let count = u32::try_from(columns.len()).map_err(|_| input("too many object columns"))?;
        if count == 0 || count > MAX_DIRECTORY_ENTRIES {
            return Err(input("invalid object column count"));
        }
        let range_bytes = columns
            .len()
            .checked_mul(std::mem::size_of::<ObjectRange>())
            .ok_or_else(|| input("object budget overflow"))?;
        let mut size = HEADER;
        for &(_, _, bytes) in columns {
            size = size
                .checked_add(ENTRY)
                .and_then(|n| n.checked_add(bytes.len() as u64))
                .ok_or_else(|| input("object length overflow"))?;
        }
        let directory_offset = size;
        size = size
            .checked_add(u64::from(count) * DIRECTORY_ENTRY)
            .and_then(|n| n.checked_add(FOOTER))
            .ok_or_else(|| input("object length overflow"))?;
        let charged = usize::try_from(size)
            .ok()
            .and_then(|n| n.checked_add(range_bytes))
            .ok_or_else(|| input("object budget overflow"))?;
        if charged > budget {
            return Err(input("object exceeds budget"));
        }
        for &(_, _, bytes) in columns {
            mcol(bytes, budget, true)?;
        }
        let mut ranges = Vec::new();
        ranges
            .try_reserve_exact(columns.len())
            .map_err(|_| input("object range allocation failed"))?;
        let mut offset = HEADER;
        for (index, &(block_id, column_id, bytes)) in columns.iter().enumerate() {
            offset += ENTRY;
            let len = bytes.len() as u64;
            ranges.push(ObjectRange {
                object_id,
                block_id,
                column_id,
                offset,
                len,
                checksum: crc32fast::hash(bytes),
                directory_index: index as u32,
            });
            offset += len;
        }
        ranges.sort_unstable_by_key(|range| (range.block_id, range.column_id));
        if ranges.windows(2).any(|pair| {
            (pair[0].block_id, pair[0].column_id) == (pair[1].block_id, pair[1].column_id)
        }) {
            return Err(input("duplicate block and column"));
        }
        ranges.sort_unstable_by_key(|range| range.offset);
        let header = object_header(object_id, count, size, OBJECT_VERSION);
        let (temp, mut file) = if let Some(file) = reserved {
            (None, file)
        } else {
            let (temp, file) = self.temporary()?;
            (Some(temp), file)
        };
        file.write_all(&header)?;
        #[cfg(test)]
        if temp.is_none()
            && let Some(marker) = std::env::var_os("MORS_TEST_RESERVED_OBJECT_HEADER")
        {
            fs::write(marker, b"header")?;
            loop {
                std::thread::park();
            }
        }
        for (range, &(_, _, payload)) in ranges.iter().zip(columns) {
            file.write_all(&entry_header(range))?;
            file.write_all(payload)?;
        }
        for range in &ranges {
            file.write_all(&directory_entry(range))?;
        }
        file.write_all(&footer(directory_offset, count))?;
        file.flush()?;
        file.seek(SeekFrom::Start(0))?;
        compare(&mut file, &header, &ranges, columns, directory_offset)?;
        if let Some(tasks) = pending {
            // Only the bulk loader reserves an exclusive, never reused name.
            // No input slices or transaction references escape this call.
            let destination = self.path(object_id);
            #[cfg(test)]
            let fail = FAIL_BACKGROUND_SYNC.with(|flag| flag.replace(false));
            let deferred = temp.is_none();
            let task = PendingLink::Ready(Box::new(move || {
                #[cfg(test)]
                if fail {
                    return Err(io::Error::other("injected background sync failure"));
                }
                file.sync_all()?;
                if let Some(temp) = temp {
                    fs::hard_link(&temp.0, destination)?;
                    fs::remove_file(&temp.0)?;
                }
                Ok(())
            }));
            tasks.push_back(if deferred { task } else { task.start()? });
            return Ok(ranges);
        }
        file.sync_all()?;
        let Some(temp) = temp else {
            return Ok(ranges);
        };
        match fs::hard_link(&temp.0, self.path(object_id)) {
            Ok(()) => {}
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
                let mut existing = File::open(self.path(object_id))?;
                compare(&mut existing, &header, &ranges, columns, directory_offset).map_err(
                    |e| {
                        if e.kind() == io::ErrorKind::InvalidData
                            || e.kind() == io::ErrorKind::UnexpectedEof
                        {
                            io::Error::new(
                                io::ErrorKind::AlreadyExists,
                                "object ID already has different or damaged content",
                            )
                        } else {
                            e
                        }
                    },
                )?;
            }
            Err(e) => return Err(e),
        }
        fs::remove_file(&temp.0)?;
        Ok(ranges)
    }

    #[cfg(test)]
    pub(crate) fn evict_for_test(&self, id: u64) {
        let path = self.path(id);
        cache_lock(&path).remove(&path);
    }

    pub(crate) fn read(&self, range: &ObjectRange, budget: usize) -> io::Result<Vec<u8>> {
        self.read_with_io(range, budget, None)
    }

    pub(crate) fn read_with_io(
        &self,
        range: &ObjectRange,
        budget: usize,
        io: Option<&ScanIo<'_>>,
    ) -> io::Result<Vec<u8>> {
        self.read_impl(range, budget, false, io)
            .map(|(bytes, _)| bytes)
    }

    pub(crate) fn read_accounted(
        &self,
        range: &ObjectRange,
        budget: usize,
    ) -> io::Result<(Vec<u8>, usize)> {
        self.read_impl(range, budget, true, None)
    }

    /// Verify object header, tail `MEND` directory, and range metadata without reading payloads.
    pub(crate) fn verify_range_metadata(
        &self,
        range: &ObjectRange,
        budget: usize,
    ) -> io::Result<()> {
        let (len, _, end) = validate_range_bounds(range, budget)?;
        let directory_budget = budget - len;
        let (object, directory_used) = cached_object_with_io(
            &self.path(range.object_id),
            range.object_id,
            directory_budget,
            None,
        )?;
        verify_cached_range_metadata(&object, range, end, directory_used, None)
    }

    fn read_impl(
        &self,
        range: &ObjectRange,
        budget: usize,
        accounted: bool,
        io: Option<&ScanIo<'_>>,
    ) -> io::Result<(Vec<u8>, usize)> {
        let (len, entry_offset, end) = validate_range_bounds(range, budget)?;
        let directory_budget = if accounted { budget - len } else { usize::MAX };
        let (object, directory_used) = cached_object_with_io(
            &self.path(range.object_id),
            range.object_id,
            directory_budget,
            io,
        )?;
        verify_cached_range_metadata(&object, range, end, directory_used, io)?;
        if object.version != OBJECT_VERSION {
            return Err(invalid("unsupported object version"));
        }
        let file = scan_io(io, || File::open(&object.path))?;
        let mut entry = [0; 32];
        scan_io(io, || file.read_exact_at(&mut entry, entry_offset))?;
        if entry != entry_header(range) {
            return Err(invalid("object range identity or checksum mismatch"));
        }
        let mut bytes = Vec::new();
        bytes
            .try_reserve_exact(len)
            .map_err(|_| input("column allocation failed"))?;
        bytes.resize(len, 0);
        scan_io(io, || file.read_exact_at(&mut bytes, range.offset))?;
        #[cfg(test)]
        if FAIL_AFTER_PAYLOAD_ONCE.swap(false, Ordering::AcqRel) {
            return Err(invalid("injected object checksum failure"));
        }
        if crc32fast::hash(&bytes) != range.checksum {
            return Err(invalid("column checksum mismatch"));
        }
        mcol(&bytes, budget, false)?;
        Ok((bytes, directory_used))
    }
}

fn validate_range_bounds(range: &ObjectRange, budget: usize) -> io::Result<(usize, u64, u64)> {
    let len = usize::try_from(range.len).map_err(|_| input("range length overflow"))?;
    if len > budget {
        return Err(input("column exceeds budget"));
    }
    let entry_offset = range
        .offset
        .checked_sub(ENTRY)
        .ok_or_else(|| invalid("range before entry"))?;
    let end = range
        .offset
        .checked_add(range.len)
        .ok_or_else(|| invalid("range overflow"))?;
    if entry_offset < HEADER {
        return Err(invalid("range before object data"));
    }
    Ok((len, entry_offset, end))
}

fn verify_cached_range_metadata(
    object: &CachedObject,
    range: &ObjectRange,
    end: u64,
    directory_used: usize,
    io: Option<&ScanIo<'_>>,
) -> io::Result<()> {
    let file = scan_io(io, || File::open(&object.path))?;
    if end > object.identity.len {
        return Err(invalid("invalid object range"));
    }
    if object.version != OBJECT_VERSION {
        return Err(invalid("unsupported object version"));
    }
    let index = range.directory_index;
    if u64::from(index) >= object.count {
        return Err(invalid("object directory index out of bounds"));
    }
    let slot = index as usize * DIRECTORY_ENTRY as usize;
    if object.directory[slot..slot + DIRECTORY_ENTRY as usize] != directory_entry(range)
        || end > object.directory_offset
    {
        return Err(invalid("invalid object directory entry or checksum"));
    }

    // A path stat can retain the same timestamps after a same-size rewrite.
    // A v2 miss just validated these bytes. A hit only proves handle identity.
    if directory_used == 0 {
        scan_io(io, || {
            let mut bytes = [0; 32];
            let count = object.count as u32;
            file.read_exact_at(&mut bytes, 0)?;
            if bytes != object_header(range.object_id, count, object.identity.len, object.version) {
                return Err(invalid("invalid cached object header"));
            }
            file.read_exact_at(&mut bytes, object.identity.len - FOOTER)?;
            if bytes != footer(object.directory_offset, count) {
                return Err(invalid("invalid cached object footer"));
            }
            let mut entry = [0; DIRECTORY_ENTRY as usize];
            file.read_exact_at(
                &mut entry,
                object.directory_offset + u64::from(index) * DIRECTORY_ENTRY,
            )?;
            if entry != directory_entry(range) {
                return Err(invalid("invalid cached object directory entry"));
            }
            Ok(())
        })?;
    }
    Ok(())
}

fn compare(
    file: &mut File,
    header: &[u8; 32],
    ranges: &[ObjectRange],
    columns: &[(u64, u32, &[u8])],
    directory_offset: u64,
) -> io::Result<()> {
    fn part(file: &mut File, mut expected: &[u8]) -> io::Result<()> {
        let mut buffer = [0u8; 8192];
        while !expected.is_empty() {
            let n = expected.len().min(buffer.len());
            file.read_exact(&mut buffer[..n])?;
            if buffer[..n] != expected[..n] {
                return Err(invalid("object content differs"));
            }
            expected = &expected[n..];
        }
        Ok(())
    }
    part(file, header)?;
    for (range, &(_, _, payload)) in ranges.iter().zip(columns) {
        part(file, &entry_header(range))?;
        part(file, payload)?;
    }
    if header[4..6] != OBJECT_VERSION.to_le_bytes() {
        return Err(invalid("unsupported object version"));
    }
    for range in ranges {
        part(file, &directory_entry(range))?;
    }
    part(file, &footer(directory_offset, ranges.len() as u32))?;
    let mut extra = [0; 1];
    if file.read(&mut extra)? != 0 {
        return Err(invalid("trailing object bytes"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::column_format::{decode_column, encode_column, encode_column_rle};
    use crate::types::{Cell, Kind};
    use std::sync::{Arc, Barrier};

    struct TestDir(PathBuf);
    impl TestDir {
        fn new() -> Self {
            let path = std::env::temp_dir().join(format!(
                "mors-object-{}-{}",
                std::process::id(),
                TEMP_SEQUENCE.fetch_add(1, Ordering::Relaxed)
            ));
            fs::create_dir(&path).unwrap();
            Self(path)
        }
    }
    impl Drop for TestDir {
        fn drop(&mut self) {
            fs::remove_dir_all(&self.0).unwrap();
        }
    }
    fn encoded(value: i64) -> Vec<u8> {
        encode_column(&Kind::Int, 7, &[Cell::Int(value), Cell::Null])
            .unwrap()
            .bytes
    }
    fn columns<'a>(a: &'a [u8], b: &'a [u8]) -> [(u64, u32, &'a [u8]); 3] {
        [(9, 2, a), (9, 3, b), (10, 2, b)]
    }

    #[test]
    fn rejects_v1_object_and_damaged_v2_footer() {
        let dir = TestDir::new();
        let objects = ColumnObjects::open(&dir.0).unwrap();
        let payload = encoded(21);
        let range = ObjectRange {
            object_id: 90,
            block_id: 9,
            column_id: 2,
            offset: HEADER + ENTRY,
            len: payload.len() as u64,
            checksum: crc32fast::hash(&payload),
            directory_index: 0,
        };
        let mut v1 = object_header(90, 1, range.offset + range.len, 1).to_vec();
        v1.extend_from_slice(&entry_header(&range));
        v1.extend_from_slice(&payload);
        fs::write(objects.path(90), &v1).unwrap();
        assert!(objects.read(&range, 4096).is_err());
        let ranges = objects.persist(91, &[(9, 2, &payload)], 4096).unwrap();
        let path = objects.path(91);
        let original = fs::read(&path).unwrap();
        assert_eq!(&original[4..6], &OBJECT_VERSION.to_le_bytes());
        for pos in [
            original.len() - 32,
            original.len() - 24,
            original.len() - 12,
            original.len() - 1,
            original.len() - 72,
        ] {
            let mut corrupt = original.clone();
            corrupt[pos] ^= 1;
            fs::write(&path, corrupt).unwrap();
            assert!(
                objects.read(&ranges[0], 4096).is_err(),
                "corruption at {pos}"
            );
        }
        for len in [0, 31, original.len() - 33, original.len() - 1] {
            fs::write(&path, &original[..len]).unwrap();
            assert!(
                objects.read(&ranges[0], 4096).is_err(),
                "truncation at {len}"
            );
        }
    }

    #[test]
    fn projection_reopen_and_idempotent_retry() {
        let dir = TestDir::new();
        let a = encoded(42);
        let b = encode_column_rle(&Kind::Int, 7, &[Cell::Int(77), Cell::Null])
            .unwrap()
            .bytes;
        let objects = ColumnObjects::open(&dir.0).unwrap();
        let ranges = objects.persist(11, &columns(&a, &b), 4096).unwrap();
        assert_eq!(ranges.len(), 3);
        assert_eq!(ranges, objects.persist(11, &columns(&a, &b), 4096).unwrap());
        drop(objects);
        let objects = ColumnObjects::open(&dir.0).unwrap();
        let result = objects.read(&ranges[1], b.len()).unwrap();
        assert_eq!(result, b);
        assert_eq!(
            decode_column(&Kind::Int, 7, &result).unwrap(),
            vec![Cell::Int(77), Cell::Null]
        );
        assert_eq!(objects.read(&ranges[2], b.len()).unwrap(), b);
        assert_eq!(
            objects
                .persist(11, &columns(&encoded(43), &b), 4096)
                .unwrap_err()
                .kind(),
            io::ErrorKind::AlreadyExists
        );
        assert_eq!(objects.read(&ranges[0], a.len()).unwrap(), a);
    }

    #[test]
    fn uncached_directory_is_charged_before_allocation() {
        let dir = TestDir::new();
        let objects = ColumnObjects::open(&dir.0).unwrap();
        let payload = encoded(42);
        let range = objects
            .persist(1, &[(1, 2, &payload)], 4096)
            .unwrap()
            .remove(0);
        let cost = DIRECTORY_ENTRY as usize + 64;
        let error = objects
            .read_accounted(&range, payload.len() + cost - 1)
            .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
        assert!(error.to_string().contains("exceeds budget"));
        let (actual, used) = objects
            .read_accounted(&range, payload.len() + cost)
            .unwrap();
        assert_eq!(actual, payload);
        assert_eq!(used, cost);
        assert_eq!(objects.read_accounted(&range, payload.len()).unwrap().1, 0);
    }

    #[test]
    fn validates_ranges_corruption_and_budget() {
        let dir = TestDir::new();
        let objects = ColumnObjects::open(&dir.0).unwrap();
        let a = encoded(42);
        assert!(objects.persist(1, &[(1, 2, &a)], 1).is_err());
        assert!(objects.persist(1, &[(1, 2, &a), (1, 2, &a)], 4096).is_err());
        let mut bad = a.clone();
        bad[4] = 2;
        assert!(objects.persist(1, &[(1, 2, &bad)], 4096).is_err());
        let range = objects.persist(1, &[(1, 2, &a)], 4096).unwrap().remove(0);
        assert!(objects.read(&range, a.len() - 1).is_err());
        let mut forged = range.clone();
        forged.offset = u64::MAX;
        forged.len = 2;
        assert!(objects.read(&forged, 100).is_err());
        forged = range.clone();
        forged.column_id += 1;
        assert!(objects.read(&forged, 4096).is_err());
        forged = range.clone();
        forged.directory_index = u32::MAX;
        assert!(objects.read(&forged, 4096).is_err());
        forged.directory_index = 1;
        assert!(objects.read(&forged, 4096).is_err());
        let path = objects.path(1);
        let original = fs::read(&path).unwrap();
        for position in [
            4,
            8,
            20,
            28,
            32,
            48,
            60,
            range.offset as usize,
            original.len() - 1,
        ] {
            let mut corrupt = original.clone();
            corrupt[position] ^= 1;
            fs::write(&path, &corrupt).unwrap();
            assert!(objects.read(&range, 4096).is_err(), "position {position}");
        }
        fs::write(&path, &original[..original.len() - 1]).unwrap();
        assert!(objects.read(&range, 4096).is_err());
        fs::write(&path, &original).unwrap();
        assert_eq!(objects.read(&range, 4096).unwrap(), a);
    }

    #[test]
    fn cached_range_checks_live_framing_even_when_file_identity_is_reused() {
        let dir = TestDir::new();
        let objects = ColumnObjects::open(&dir.0).unwrap();
        let range = objects
            .persist(1, &[(1, 2, &encoded(42))], 4096)
            .unwrap()
            .remove(0);
        let path = objects.path(1);
        let object = cached_object(&path, 1, 4096).unwrap().0;
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .open(&path)
            .unwrap();
        let end = range.offset + range.len;
        for offset in [0, object.directory_offset, object.identity.len - 1] {
            let mut original = [0];
            file.read_exact_at(&mut original, offset).unwrap();
            file.write_all_at(&[original[0] ^ 1], offset).unwrap();
            assert_eq!(
                verify_cached_range_metadata(&object, &range, end, 0, None)
                    .unwrap_err()
                    .kind(),
                io::ErrorKind::InvalidData
            );
            file.write_all_at(&original, offset).unwrap();
            verify_cached_range_metadata(&object, &range, end, 0, None).unwrap();
        }
    }

    #[test]
    fn projection_does_not_read_unselected_payloads() {
        let dir = TestDir::new();
        let objects = ColumnObjects::open(&dir.0).unwrap();
        let a = encoded(1);
        let b = encoded(2);
        let ranges = objects
            .persist(20, &[(1, 2, &a), (1, 3, &b)], 4096)
            .unwrap();
        let path = objects.path(20);
        let mut data = fs::read(&path).unwrap();
        data[ranges[0].offset as usize + 32] ^= 1;
        fs::write(path, data).unwrap();
        assert!(objects.read(&ranges[0], 4096).is_err());
        assert_eq!(objects.read(&ranges[1], 4096).unwrap(), b);
    }

    #[test]
    fn rejects_forged_entry_inside_column_payload() {
        let dir = TestDir::new();
        let objects = ColumnObjects::open(&dir.0).unwrap();
        let nested = encoded(99);
        let mut forged = ObjectRange {
            object_id: 22,
            block_id: 999,
            column_id: 42,
            offset: 0,
            len: nested.len() as u64,
            checksum: crc32fast::hash(&nested),
            directory_index: 0,
        };
        let mut embedded = entry_header(&forged).to_vec();
        embedded.extend_from_slice(&nested);
        let outer = encode_column(&Kind::Blob, 7, &[Cell::Binary(embedded)])
            .unwrap()
            .bytes;
        let actual = objects
            .persist(22, &[(1, 2, &outer)], 4096)
            .unwrap()
            .remove(0);
        let prefix = entry_header(&forged);
        let relative = outer
            .windows(prefix.len())
            .position(|part| part == prefix)
            .unwrap();
        forged.offset = actual.offset + relative as u64 + ENTRY;
        assert!(objects.read(&forged, 4096).is_err());
        assert_eq!(objects.read(&actual, 4096).unwrap(), outer);
    }

    #[test]
    fn failed_install_and_orphan_temp_are_not_objects() {
        let dir = TestDir::new();
        let objects = ColumnObjects::open(&dir.0).unwrap();
        let bytes = encoded(5);
        fs::write(dir.0.join(".orphan.tmp"), b"incomplete").unwrap();
        fs::create_dir(objects.path(7)).unwrap();
        assert!(objects.persist(7, &[(1, 2, &bytes)], 4096).is_err());
        assert_eq!(fs::read_dir(&dir.0).unwrap().count(), 2);
        let missing = ObjectRange {
            object_id: 8,
            block_id: 1,
            column_id: 2,
            offset: 64,
            len: bytes.len() as u64,
            checksum: crc32fast::hash(&bytes),
            directory_index: 0,
        };
        assert_eq!(
            objects.read(&missing, 4096).unwrap_err().kind(),
            io::ErrorKind::NotFound
        );
    }

    #[test]
    fn cache_reuses_evicts_and_detects_unlink_with_concurrent_pread() {
        let dir = TestDir::new();
        let objects = Arc::new(ColumnObjects::open(&dir.0).unwrap());
        let payload = encoded(42);
        let range = objects
            .persist(1, &[(1, 2, &payload)], 4096)
            .unwrap()
            .remove(0);
        objects.evict_for_test(1);
        let metrics_before = cache_metrics_for_test();
        let first = cached_object(&objects.path(1), 1, usize::MAX).unwrap().0;
        let second = cached_object(&objects.path(1), 1, usize::MAX).unwrap().0;
        assert!(Arc::ptr_eq(&first, &second));
        let metrics_after = cache_metrics_for_test();
        assert!(
            metrics_after.0 > metrics_before.0,
            "cache hit was not recorded"
        );
        assert!(
            metrics_after.1 > metrics_before.1,
            "cache miss was not recorded"
        );
        let (started_tx, started_rx) = std::sync::mpsc::channel();
        let path = objects.path(1);
        let metrics_before_lock = cache_metrics_for_test();
        let blocked = std::thread::spawn(move || {
            started_tx.send(()).unwrap();
            cached_object(&path, 1, usize::MAX).unwrap();
        });
        with_cache_lock_for_test(|| {
            started_rx.recv().unwrap();
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
            while cache_metrics_for_test().2 == metrics_before_lock.2 {
                assert!(
                    std::time::Instant::now() < deadline,
                    "cache lock wait was not recorded"
                );
                std::thread::yield_now();
            }
        });
        blocked.join().unwrap();
        assert!(cache_metrics_for_test().2 > metrics_before_lock.2);
        let workers: Vec<_> = (0..8)
            .map(|_| {
                let objects = Arc::clone(&objects);
                let range = range.clone();
                let payload = payload.clone();
                std::thread::spawn(move || {
                    for _ in 0..30 {
                        assert_eq!(objects.read(&range, 4096).unwrap(), payload);
                    }
                })
            })
            .collect();
        for worker in workers {
            worker.join().unwrap();
        }
        // The cache evicts per shard. A total of CACHE_HANDLES new paths
        // alone does not guarantee even one eviction from the first shard.
        let mut inserted = [0; CACHE_SHARDS];
        for id in 2..=100_000 {
            let count = &mut inserted[shard_index(&objects.path(id))];
            if *count > SHARD_CACHE_HANDLES {
                continue;
            }
            *count += 1;
            let range = objects
                .persist(id, &[(1, 2, &payload)], 4096)
                .unwrap()
                .remove(0);
            objects.read(&range, 4096).unwrap();
            if inserted.iter().all(|&count| count > SHARD_CACHE_HANDLES) {
                break;
            }
        }
        {
            assert!(inserted.iter().all(|&count| count > SHARD_CACHE_HANDLES));
            let mut total_entries = 0usize;
            let mut total_bytes = 0usize;
            for shard in cache_shards() {
                let cache = shard.lock().unwrap();
                assert!(cache.entries.len() <= SHARD_CACHE_HANDLES);
                assert!(cache.bytes <= SHARD_CACHE_BYTES);
                total_entries += cache.entries.len();
                total_bytes += cache.bytes;
            }
            assert!(total_entries <= CACHE_HANDLES);
            assert!(total_bytes <= CACHE_BYTES);
            let p1 = objects.path(1);
            assert!(!cache_lock(&p1).entries.contains_key(&p1));
        }
        let metrics_before_error = cache_metrics_for_test();
        objects.read(&range, 4096).unwrap();
        fs::remove_file(objects.path(1)).unwrap();
        assert_eq!(
            objects.read(&range, 4096).unwrap_err().kind(),
            io::ErrorKind::NotFound
        );
        assert!(cache_metrics_for_test().3 > metrics_before_error.3);
        let p1 = objects.path(1);
        assert!(!cache_for(&p1).lock().unwrap().entries.contains_key(&p1));
    }

    #[test]
    fn oversized_directory_does_not_flush_shard() {
        let dir = TestDir::new();
        let path = dir.0.join("cache-entry");
        File::create(&path).unwrap();
        let identity = FileIdentity::from_metadata(&fs::metadata(&path).unwrap());
        let cached = |size| {
            Arc::new(CachedObject {
                path: path.clone(),
                identity,
                version: OBJECT_VERSION,
                count: 1,
                directory_offset: 0,
                directory: vec![0; size],
            })
        };
        let mut cache = ObjectCache::default();
        cache.insert(PathBuf::from("healthy"), cached(16));
        cache.insert(PathBuf::from("oversized"), cached(SHARD_CACHE_BYTES + 1));
        assert_eq!(cache.entries.len(), 1);
        assert!(cache.entries.contains_key(Path::new("healthy")));
        assert_eq!(cache.bytes, 16);
    }

    #[test]
    fn gc_unlink_immediately_evicts_cached_object() {
        use crate::kv::{Database, ReadableDatabase};
        use crate::storage::column_catalog::reclaim_unreachable_objects;
        let dir = TestDir::new();
        let db = Database::builder().create(dir.0.join("db")).unwrap();
        crate::storage::column_mvcc::Publisher::open(&db).unwrap();
        let snapshot = db.begin_read().unwrap();
        let root = snapshot.create_column_object_root().unwrap().to_path_buf();
        let objects = ColumnObjects::open(&root).unwrap();
        let payload = encoded(42);
        let range = objects
            .persist(777, &[(1, 2, &payload)], 4096)
            .unwrap()
            .remove(0);
        assert_eq!(objects.read(&range, 4096).unwrap(), payload);
        let held = cached_object(&objects.path(777), 777, usize::MAX)
            .unwrap()
            .0;
        let p777 = objects.path(777);
        assert!(cache_for(&p777).lock().unwrap().entries.contains_key(&p777));
        drop(snapshot);
        assert_eq!(reclaim_unreachable_objects(&db).unwrap(), 1);
        assert!(!objects.path(777).exists());
        assert!(!cache_for(&p777).lock().unwrap().entries.contains_key(&p777));
        // A concurrent reader may retain its own Arc until its read completes.
        assert_eq!(Arc::strong_count(&held), 1);
        drop(held);
        drop(db);
    }

    #[test]
    fn concurrent_idempotence_and_conflict() {
        let dir = TestDir::new();
        let objects = Arc::new(ColumnObjects::open(&dir.0).unwrap());
        let barrier = Arc::new(Barrier::new(8));
        let threads: Vec<_> = (0..8)
            .map(|_| {
                let objects = Arc::clone(&objects);
                let barrier = Arc::clone(&barrier);
                std::thread::spawn(move || {
                    let bytes = encoded(10);
                    barrier.wait();
                    objects.persist(4, &[(1, 2, &bytes)], 4096).unwrap()
                })
            })
            .collect();
        let ranges: Vec<_> = threads.into_iter().map(|t| t.join().unwrap()).collect();
        assert!(ranges.iter().all(|r| *r == ranges[0]));
        assert_eq!(objects.read(&ranges[0][0], 4096).unwrap(), encoded(10));
        let barrier = Arc::new(Barrier::new(2));
        let threads: Vec<_> = (20..22)
            .map(|value| {
                let objects = Arc::clone(&objects);
                let barrier = Arc::clone(&barrier);
                std::thread::spawn(move || {
                    let bytes = encoded(value);
                    barrier.wait();
                    objects.persist(5, &[(1, 2, &bytes)], 4096)
                })
            })
            .collect();
        let outcomes: Vec<_> = threads.into_iter().map(|t| t.join().unwrap()).collect();
        assert_eq!(outcomes.iter().filter(|r| r.is_ok()).count(), 1);
        assert_eq!(
            outcomes
                .iter()
                .filter(|r| r
                    .as_ref()
                    .is_err_and(|e| e.kind() == io::ErrorKind::AlreadyExists))
                .count(),
            1
        );
        assert_eq!(fs::read_dir(&dir.0).unwrap().count(), 2);
    }

    #[test]
    fn persists_reads_and_rejects_damaged_or_oversized_lz4_mcol() {
        let dir = TestDir::new();
        let objects = ColumnObjects::open(&dir.0).unwrap();
        let values = vec![Cell::Int(7); 512];
        let encoded =
            crate::storage::column_format::encode_column_compressed(&Kind::Int, 1, &values, false)
                .unwrap();
        assert_eq!(encoded.bytes[9], 2);
        let range = objects
            .persist(90, &[(1, 1, &encoded.bytes)], 64 * 1024)
            .unwrap()
            .remove(0);
        assert_eq!(objects.read(&range, 64 * 1024).unwrap(), encoded.bytes);

        // Oversized uncompressed header length must be rejected on both read and persist.
        assert_eq!(
            objects.read(&range, 1024).unwrap_err().kind(),
            io::ErrorKind::InvalidInput
        );
        assert_eq!(
            objects
                .persist(91, &[(1, 1, &encoded.bytes)], 1024)
                .unwrap_err()
                .kind(),
            io::ErrorKind::InvalidInput
        );

        // Damaged/truncated LZ4 payload with recomputed CRC must be rejected by persist.
        let mut damaged = encoded.bytes.clone();
        damaged.pop();
        let mut crc = crc32fast::Hasher::new();
        crc.update(&damaged[..28]);
        crc.update(&damaged[32..]);
        damaged[28..32].copy_from_slice(&crc.finalize().to_le_bytes());
        assert_eq!(
            objects
                .persist(92, &[(1, 1, &damaged)], 64 * 1024)
                .unwrap_err()
                .kind(),
            io::ErrorKind::InvalidData
        );
    }
}
