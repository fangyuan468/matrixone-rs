//! Shared scalar ordering for query result rows and window partitions.
use crate::aggregate::external::{decode_pair, encode_pair, pair_len};
use crate::context::SpillBudget;
use crate::expr::compare;
use crate::types::*;
use sqlparser::ast::Expr;
use std::{
    cell::RefCell,
    cmp::Ordering,
    collections::BinaryHeap,
    fs::{File, OpenOptions},
    io::{BufReader, BufWriter, Read, Write},
    path::{Path, PathBuf},
    rc::Rc,
    sync::atomic::{AtomicBool, AtomicU64, Ordering as AtomicOrdering},
};

#[derive(Clone, Copy)]
pub(crate) struct SortDirection {
    pub ascending: bool,
    pub nulls_first: bool,
}

pub(crate) struct SortKey {
    pub expression: Expr,
    pub direction: SortDirection,
}

impl SortKey {
    pub(crate) fn new(
        expression: Expr,
        ascending: Option<bool>,
        nulls_first: Option<bool>,
    ) -> Self {
        let ascending = ascending.unwrap_or(true);
        Self {
            expression,
            direction: SortDirection {
                ascending,
                nulls_first: nulls_first.unwrap_or(ascending),
            },
        }
    }
}

pub(crate) fn compare_sort_values(
    a: &Cell,
    b: &Cell,
    direction: SortDirection,
) -> Result<Ordering> {
    match (a, b) {
        (Cell::Null, Cell::Null) => Ok(Ordering::Equal),
        (Cell::Null, _) => Ok(if direction.nulls_first {
            Ordering::Less
        } else {
            Ordering::Greater
        }),
        (_, Cell::Null) => Ok(if direction.nulls_first {
            Ordering::Greater
        } else {
            Ordering::Less
        }),
        _ => compare(a, b).map(|ordering| {
            if direction.ascending {
                ordering
            } else {
                ordering.reverse()
            }
        }),
    }
}

const MAX_RUNS: usize = 64;
const MAX_SPILL_BYTES: usize = 256 * 1024 * 1024;
const SORT_MEMORY_BYTES: usize = 128 * 1024 * 1024;
static TEMP_SEQUENCE: AtomicU64 = AtomicU64::new(0);

#[cfg(test)]
thread_local! {
    pub(crate) static TEST_SORT_MEMORY: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    pub(crate) static TEST_SORT_SPILL_LIMIT: std::cell::Cell<usize> = const { std::cell::Cell::new(usize::MAX) };
    pub(crate) static TEST_SORT_SPILLED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    pub(crate) static TEST_DISTINCT_MEMORY: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

pub(crate) fn distinct_memory_limit() -> usize {
    #[cfg(test)]
    {
        let forced = TEST_DISTINCT_MEMORY.with(std::cell::Cell::get);
        if forced != 0 {
            return forced;
        }
    }
    MAX_RESULT
}

fn memory_limit() -> usize {
    #[cfg(test)]
    {
        let forced = TEST_SORT_MEMORY.with(std::cell::Cell::get);
        if forced != 0 {
            return forced;
        }
    }
    SORT_MEMORY_BYTES
}

fn spill_limit() -> usize {
    #[cfg(test)]
    {
        MAX_SPILL_BYTES.min(TEST_SORT_SPILL_LIMIT.with(std::cell::Cell::get))
    }
    #[cfg(not(test))]
    {
        MAX_SPILL_BYTES
    }
}

fn temporary(error: impl std::fmt::Display) -> Error {
    Error::new(
        1105,
        "HY000",
        format!("external sort temporary storage failure: {error}"),
    )
}

struct Item {
    row: Row,
    keys: Row,
    sequence: u64,
}

fn compare_items(
    left: &Item,
    right: &Item,
    directions: &[SortDirection],
    error: &RefCell<Option<Error>>,
) -> Ordering {
    compare_keys(left, right, directions, error).map_or(Ordering::Equal, |order| {
        order.then_with(|| left.sequence.cmp(&right.sequence))
    })
}

fn compare_keys(
    left: &Item,
    right: &Item,
    directions: &[SortDirection],
    error: &RefCell<Option<Error>>,
) -> Option<Ordering> {
    for (index, direction) in directions.iter().enumerate() {
        match compare_sort_values(&left.keys[index], &right.keys[index], *direction) {
            Ok(ordering) if !ordering.is_eq() => return Some(ordering),
            Err(found) => {
                let mut slot = error.borrow_mut();
                if slot.is_none() {
                    *slot = Some(found);
                }
                return None;
            }
            _ => {}
        }
    }
    Some(Ordering::Equal)
}

pub(crate) struct RowOrder {
    take: usize,
    directions: Rc<Vec<SortDirection>>,
    error: Rc<RefCell<Option<Error>>>,
    top: Vec<Item>,
    external: Option<ExternalRowSort>,
}

impl RowOrder {
    pub(crate) fn new(directions: Vec<SortDirection>, take: usize, budget: SpillBudget) -> Self {
        let directions = Rc::new(directions);
        let error = Rc::new(RefCell::new(None));
        let external = (!directions.is_empty() && take == usize::MAX)
            .then(|| ExternalRowSort::new(Rc::clone(&directions), budget, Rc::clone(&error)));
        Self {
            take,
            directions,
            error,
            top: Vec::new(),
            external,
        }
    }

    pub(crate) fn push(
        &mut self,
        row: Row,
        keys: Row,
        sequence: u64,
        cancel: &AtomicBool,
    ) -> Result<()> {
        if let Some(sorter) = &mut self.external {
            return sorter.push(row, keys, sequence, cancel);
        }
        if self.take == 0 {
            return Ok(());
        }
        let cmp = |a: &Item, b: &Item| {
            compare_keys(a, b, &self.directions, &self.error).unwrap_or(Ordering::Equal)
        };
        let item = Item {
            row,
            keys,
            sequence,
        };
        if self.top.len() < self.take {
            self.top.push(item);
            if self.top.len() == self.take {
                top_heap_init(&mut self.top, &cmp);
            }
        } else if cmp(&item, &self.top[0]).is_lt() {
            self.top[0] = item;
            top_heap_fix(&mut self.top, 0, &cmp);
        }
        Ok(())
    }

    pub(crate) fn into_rows(mut self, cancel: &AtomicBool) -> Result<Vec<Row>> {
        let rows = if let Some(sorter) = self.external.take() {
            sorter.into_rows(cancel)?
        } else {
            let cmp = |a: &Item, b: &Item| {
                compare_keys(a, b, &self.directions, &self.error).unwrap_or(Ordering::Equal)
            };
            if self.top.len() < self.take {
                top_heap_init(&mut self.top, &cmp);
            }
            let mut rows = Vec::with_capacity(self.top.len());
            while !self.top.is_empty() {
                rows.push(top_heap_pop(&mut self.top, &cmp).row);
            }
            rows.reverse();
            rows
        };
        if let Some(error) = self.error.borrow_mut().take() {
            return Err(error);
        }
        Ok(rows)
    }
}

// MO's bounded TOP operator uses container/heap directly. Equal sort keys do
// not acquire a sequence-number tie-break: heap.Init/Fix/Pop determine which
// duplicates remain and their output order. Unbounded sorting above retains
// the existing sequence order instead of changing the full-sort contract.
pub(crate) fn top_heap_init<T>(rows: &mut [T], cmp: &impl Fn(&T, &T) -> Ordering) {
    for root in (0..rows.len() / 2).rev() {
        top_heap_down(rows, root, rows.len(), cmp);
    }
}

pub(crate) fn top_heap_fix<T>(rows: &mut [T], root: usize, cmp: &impl Fn(&T, &T) -> Ordering) {
    if !top_heap_down(rows, root, rows.len(), cmp) {
        let mut child = root;
        while child > 0 {
            let parent = (child - 1) / 2;
            if !cmp(&rows[child], &rows[parent]).is_gt() {
                break;
            }
            rows.swap(parent, child);
            child = parent;
        }
    }
}

pub(crate) fn top_heap_pop<T>(rows: &mut Vec<T>, cmp: &impl Fn(&T, &T) -> Ordering) -> T {
    let remaining = rows.len() - 1;
    rows.swap(0, remaining);
    top_heap_down(rows, 0, remaining, cmp);
    rows.pop().unwrap()
}

fn top_heap_down<T>(
    rows: &mut [T],
    mut root: usize,
    len: usize,
    cmp: &impl Fn(&T, &T) -> Ordering,
) -> bool {
    let original = root;
    loop {
        let left = root * 2 + 1;
        if left >= len {
            break;
        }
        let right = left + 1;
        let child = if right < len && cmp(&rows[right], &rows[left]).is_gt() {
            right
        } else {
            left
        };
        if !cmp(&rows[child], &rows[root]).is_gt() {
            break;
        }
        rows.swap(root, child);
        root = child;
    }
    root > original
}

struct Run {
    path: PathBuf,
    bytes: usize,
}

#[derive(Default)]
struct Runs(Vec<Run>);

impl Drop for Runs {
    fn drop(&mut self) {
        for run in &self.0 {
            let _ = std::fs::remove_file(&run.path);
        }
    }
}

/// Unbounded SQL ORDER BY. Memory runs and spilled runs share one total order
/// with `compare_sort_values`, then input sequence. Top-k LIMIT does not use this.
pub(crate) struct ExternalRowSort {
    directions: Rc<Vec<SortDirection>>,
    error: Rc<RefCell<Option<Error>>>,
    memory: Vec<Item>,
    mem_bytes: usize,
    spilled: usize,
    runs: Runs,
    prefix: PathBuf,
    next_run: usize,
    budget: SpillBudget,
}

impl Drop for ExternalRowSort {
    fn drop(&mut self) {
        self.budget
            .set(self.budget.get().saturating_sub(self.spilled));
    }
}

impl ExternalRowSort {
    pub(crate) fn new(
        directions: Rc<Vec<SortDirection>>,
        budget: SpillBudget,
        error: Rc<RefCell<Option<Error>>>,
    ) -> Self {
        let id = TEMP_SEQUENCE.fetch_add(1, AtomicOrdering::Relaxed);
        Self {
            directions,
            error,
            memory: Vec::new(),
            mem_bytes: 0,
            spilled: 0,
            runs: Runs::default(),
            prefix: std::env::temp_dir().join(format!("mors-sort-{}-{id}", std::process::id())),
            next_run: 0,
            budget,
        }
    }

    pub(crate) fn push(
        &mut self,
        row: Row,
        keys: Row,
        sequence: u64,
        cancel: &AtomicBool,
    ) -> Result<()> {
        check_cancel(cancel)?;
        let charge = pair_len(&keys, &row);
        if !self.memory.is_empty() && self.mem_bytes.saturating_add(charge) > memory_limit() {
            self.flush(cancel)?;
        }
        self.mem_bytes = self.mem_bytes.saturating_add(charge);
        self.memory.push(Item {
            row,
            keys,
            sequence,
        });
        if self.mem_bytes > memory_limit() {
            self.flush(cancel)?;
        }
        Ok(())
    }

    fn create_run(&mut self) -> Result<BufWriter<File>> {
        let index = self.next_run;
        self.next_run = self
            .next_run
            .checked_add(1)
            .ok_or_else(|| Error::resource("external sort run sequence exhausted"))?;
        let path = self.prefix.with_extension(format!("{index}.tmp"));
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let file = options.open(&path).map_err(temporary)?;
        self.runs.0.push(Run { path, bytes: 0 });
        Ok(BufWriter::new(file))
    }

    fn write_item(
        &mut self,
        writer: &mut BufWriter<File>,
        item: &Item,
        cancel: &AtomicBool,
    ) -> Result<()> {
        check_cancel(cancel)?;
        let encoded = encode_pair(&item.keys, &item.row, item.sequence);
        let charge = encoded.len().saturating_add(8);
        self.spilled = self.spilled.saturating_add(charge);
        self.budget.set(self.budget.get().saturating_add(charge));
        if self.budget.get() > spill_limit() {
            return Err(Error::resource(
                "external sort exceeds 256 MiB spill budget",
            ));
        }
        self.runs.0.last_mut().unwrap().bytes =
            self.runs.0.last().unwrap().bytes.saturating_add(charge);
        writer
            .write_all(&(encoded.len() as u64).to_be_bytes())
            .and_then(|_| writer.write_all(&encoded))
            .map_err(temporary)?;
        #[cfg(test)]
        TEST_SORT_SPILLED.with(|flag| flag.set(true));
        Ok(())
    }

    fn coalesce(&mut self, cancel: &AtomicBool) -> Result<()> {
        self.runs.0.sort_unstable_by_key(|run| run.bytes);
        let old = Runs(self.runs.0.drain(..2.min(self.runs.0.len())).collect());
        let old_bytes = old
            .0
            .iter()
            .map(|run| run.bytes)
            .fold(0usize, usize::saturating_add);
        let mut writer = self.create_run()?;
        let directions = Rc::clone(&self.directions);
        let error = Rc::clone(&self.error);
        let mut emit = |item: Item| {
            self.write_item(&mut writer, &item, cancel)?;
            Ok(true)
        };
        merge_runs(&old.0, &directions, &error, cancel, &mut emit)?;
        writer.flush().map_err(temporary)?;
        drop(old);
        self.spilled = self.spilled.saturating_sub(old_bytes);
        self.budget.set(self.budget.get().saturating_sub(old_bytes));
        Ok(())
    }

    fn flush(&mut self, cancel: &AtomicBool) -> Result<()> {
        if self.memory.is_empty() {
            return Ok(());
        }
        check_cancel(cancel)?;
        if self.runs.0.len() == MAX_RUNS {
            self.coalesce(cancel)?;
        }
        let directions = Rc::clone(&self.directions);
        let error = Rc::clone(&self.error);
        self.memory
            .sort_unstable_by(|left, right| compare_items(left, right, &directions, &error));
        let mut writer = self.create_run()?;
        for item in std::mem::take(&mut self.memory) {
            self.write_item(&mut writer, &item, cancel)?;
        }
        writer.flush().map_err(temporary)?;
        self.mem_bytes = 0;
        Ok(())
    }

    pub(crate) fn into_rows(mut self, cancel: &AtomicBool) -> Result<Vec<Row>> {
        // ponytail: the sorted statement result is assembled before the 8 MiB
        // frame split. Pull-from-merge is the streaming ABI when the result
        // itself cannot reside in memory.
        let mut rows = Vec::new();
        if self.runs.0.is_empty() {
            let directions = Rc::clone(&self.directions);
            let error = Rc::clone(&self.error);
            self.memory
                .sort_unstable_by(|left, right| compare_items(left, right, &directions, &error));
            rows.extend(
                std::mem::take(&mut self.memory)
                    .into_iter()
                    .map(|item| item.row),
            );
            return Ok(rows);
        }
        self.flush(cancel)?;
        let directions = Rc::clone(&self.directions);
        let error = Rc::clone(&self.error);
        merge_runs(&self.runs.0, &directions, &error, cancel, &mut |item| {
            rows.push(item.row);
            Ok(true)
        })?;
        Ok(rows)
    }
}

fn merge_runs(
    runs: &[Run],
    directions: &Rc<Vec<SortDirection>>,
    error: &Rc<RefCell<Option<Error>>>,
    cancel: &AtomicBool,
    emit: &mut dyn FnMut(Item) -> Result<bool>,
) -> Result<()> {
    let mut heap = BinaryHeap::new();
    let mut readers = Vec::with_capacity(runs.len());
    for (index, run) in runs.iter().enumerate() {
        let mut reader = RunReader::new(&run.path)?;
        if let Some(item) = reader.read(cancel)? {
            heap.push(HeapItem {
                item,
                run: index,
                directions: Rc::clone(directions),
                error: Rc::clone(error),
            });
        }
        readers.push(reader);
    }
    while let Some(HeapItem {
        item,
        run,
        directions,
        error,
    }) = heap.pop()
    {
        check_cancel(cancel)?;
        if let Some(next) = readers[run].read(cancel)? {
            heap.push(HeapItem {
                item: next,
                run,
                directions: Rc::clone(&directions),
                error: Rc::clone(&error),
            });
        }
        if !emit(item)? {
            break;
        }
    }
    Ok(())
}

struct HeapItem {
    item: Item,
    run: usize,
    directions: Rc<Vec<SortDirection>>,
    error: Rc<RefCell<Option<Error>>>,
}

impl PartialEq for HeapItem {
    fn eq(&self, other: &Self) -> bool {
        self.cmp(other).is_eq()
    }
}
impl Eq for HeapItem {}
impl PartialOrd for HeapItem {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}
impl Ord for HeapItem {
    fn cmp(&self, other: &Self) -> Ordering {
        compare_items(&other.item, &self.item, &self.directions, &self.error)
            .then_with(|| other.run.cmp(&self.run))
    }
}

struct RunReader {
    reader: BufReader<File>,
}

impl RunReader {
    fn new(path: &Path) -> Result<Self> {
        Ok(Self {
            reader: BufReader::new(File::open(path).map_err(temporary)?),
        })
    }

    fn read(&mut self, cancel: &AtomicBool) -> Result<Option<Item>> {
        check_cancel(cancel)?;
        let mut length = [0u8; 8];
        let read = self.reader.read(&mut length[..1]).map_err(temporary)?;
        if read == 0 {
            return Ok(None);
        }
        self.reader
            .read_exact(&mut length[1..])
            .map_err(temporary)?;
        let length = usize::try_from(u64::from_be_bytes(length))
            .map_err(|_| bad("invalid external sort record length"))?;
        if length > MAX_SPILL_BYTES {
            return Err(temporary("external sort record exceeds spill budget"));
        }
        let mut encoded = vec![0; length];
        self.reader.read_exact(&mut encoded).map_err(temporary)?;
        let (keys, row, sequence) = decode_pair(&encoded)?;
        Ok(Some(Item {
            row,
            keys,
            sequence,
        }))
    }
}

const DISTINCT_PARTITIONS: usize = 32;

fn equality_key_to_cell(key: &crate::keys::EqualityKey) -> Cell {
    match key {
        crate::keys::EqualityKey::Null => Cell::Null,
        crate::keys::EqualityKey::Int(v) => Cell::Int(*v),
        crate::keys::EqualityKey::UInt(v) => Cell::UInt(*v),
        crate::keys::EqualityKey::Float(bits) => Cell::Float(f64::from_bits(*bits)),
        crate::keys::EqualityKey::Decimal(s) => Cell::Decimal(s.clone()),
        crate::keys::EqualityKey::Date(s) => Cell::Date(s.clone()),
        crate::keys::EqualityKey::DateTime(s) => Cell::DateTime(s.clone()),
        crate::keys::EqualityKey::Timestamp(s) => Cell::Timestamp(s.clone()),
        crate::keys::EqualityKey::Time(v) => Cell::Time(*v),
        crate::keys::EqualityKey::Text(s) => Cell::Text(s.clone()),
        crate::keys::EqualityKey::Binary(b) => Cell::Binary(b.clone()),
        crate::keys::EqualityKey::DateDays(d) => Cell::Int(i64::from(*d)),
    }
}

fn partition_for_key(key: &[crate::keys::EqualityKey]) -> usize {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    key.hash(&mut hasher);
    (hasher.finish() as usize) % DISTINCT_PARTITIONS
}

struct DistinctFiles(Vec<Option<PathBuf>>);

impl Drop for DistinctFiles {
    fn drop(&mut self) {
        for slot in &mut self.0 {
            if let Some(path) = slot.take() {
                let _ = std::fs::remove_file(path);
            }
        }
    }
}

/// Spill-backed deduplication for SELECT DISTINCT once in-memory state exceeds 4 MiB.
pub(crate) struct ExternalRowDistinct {
    prefix: PathBuf,
    files: DistinctFiles,
    writers: Vec<Option<BufWriter<File>>>,
    spilled: usize,
    budget: SpillBudget,
}

impl Drop for ExternalRowDistinct {
    fn drop(&mut self) {
        self.writers.clear();
        self.budget
            .set(self.budget.get().saturating_sub(self.spilled));
    }
}

impl ExternalRowDistinct {
    pub(crate) fn new(budget: SpillBudget) -> Self {
        let id = TEMP_SEQUENCE.fetch_add(1, AtomicOrdering::Relaxed);
        Self {
            prefix: std::env::temp_dir().join(format!("mors-distinct-{}-{id}", std::process::id())),
            files: DistinctFiles(vec![None; DISTINCT_PARTITIONS]),
            writers: (0..DISTINCT_PARTITIONS).map(|_| None).collect(),
            spilled: 0,
            budget,
        }
    }

    fn write_record(
        &mut self,
        partition: usize,
        encoded: &[u8],
        cancel: &AtomicBool,
    ) -> Result<()> {
        check_cancel(cancel)?;
        let charge = encoded.len().saturating_add(8);
        self.spilled = self.spilled.saturating_add(charge);
        self.budget.set(self.budget.get().saturating_add(charge));
        if self.budget.get() > spill_limit() {
            return Err(Error::resource(
                "SELECT DISTINCT exceeds 256 MiB spill budget",
            ));
        }
        if self.writers[partition].is_none() {
            let path = self.prefix.with_extension(format!("p{partition}.tmp"));
            let mut options = OpenOptions::new();
            options.write(true).create_new(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                options.mode(0o600);
            }
            let file = options.open(&path).map_err(temporary)?;
            self.files.0[partition] = Some(path);
            self.writers[partition] = Some(BufWriter::new(file));
        }
        let writer = self.writers[partition].as_mut().unwrap();
        writer
            .write_all(&(encoded.len() as u64).to_be_bytes())
            .map_err(temporary)?;
        writer.write_all(encoded).map_err(temporary)?;
        Ok(())
    }

    pub(crate) fn push_emitted_key(
        &mut self,
        key: &[crate::keys::EqualityKey],
        cancel: &AtomicBool,
    ) -> Result<()> {
        let partition = partition_for_key(key);
        let row: Row = key.iter().map(equality_key_to_cell).collect();
        let empty = Row::new();
        let encoded = encode_pair(&empty, &row, u64::MAX);
        self.write_record(partition, &encoded, cancel)
    }

    pub(crate) fn push_candidate(
        &mut self,
        key: &[crate::keys::EqualityKey],
        row: &Row,
        order_keys: &Row,
        sequence: u64,
        cancel: &AtomicBool,
    ) -> Result<()> {
        debug_assert!(sequence < u64::MAX);
        let partition = partition_for_key(key);
        let encoded = encode_pair(order_keys, row, sequence);
        self.write_record(partition, &encoded, cancel)
    }

    pub(crate) fn for_each_deduped(
        mut self,
        cancel: &AtomicBool,
        mut emit: impl FnMut(Row, Row, u64) -> Result<bool>,
    ) -> Result<()> {
        for slot in &mut self.writers {
            if let Some(mut writer) = slot.take() {
                writer.flush().map_err(temporary)?;
            }
        }
        for partition in 0..DISTINCT_PARTITIONS {
            let Some(path) = self.files.0[partition].take() else {
                continue;
            };
            let result = (|| -> Result<bool> {
                let mut reader = BufReader::new(File::open(&path).map_err(temporary)?);
                let mut part_seen =
                    std::collections::BTreeSet::<Vec<crate::keys::EqualityKey>>::new();
                loop {
                    check_cancel(cancel)?;
                    let mut len_buf = [0u8; 8];
                    let read = reader.read(&mut len_buf[..1]).map_err(temporary)?;
                    if read == 0 {
                        break;
                    }
                    reader.read_exact(&mut len_buf[1..]).map_err(temporary)?;
                    let len = usize::try_from(u64::from_be_bytes(len_buf))
                        .map_err(|_| bad("invalid external distinct record length"))?;
                    if len > MAX_SPILL_BYTES {
                        return Err(temporary("external distinct record exceeds spill budget"));
                    }
                    let mut encoded = vec![0; len];
                    reader.read_exact(&mut encoded).map_err(temporary)?;
                    let (order_keys, row, sequence) = decode_pair(&encoded)?;
                    let key = row
                        .iter()
                        .map(crate::keys::equality_key)
                        .collect::<Result<Vec<_>>>()?;
                    if sequence == u64::MAX {
                        part_seen.insert(key);
                    } else if part_seen.insert(key) && !emit(row, order_keys, sequence)? {
                        return Ok(false);
                    }
                }
                Ok(true)
            })();
            let _ = std::fs::remove_file(&path);
            if !result? {
                break;
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Force;

    impl Force {
        fn new(memory: usize, spill: usize) -> Self {
            TEST_SORT_MEMORY.with(|cell| cell.set(memory));
            TEST_SORT_SPILL_LIMIT.with(|cell| cell.set(spill));
            TEST_SORT_SPILLED.with(|cell| cell.set(false));
            Self
        }
    }

    impl Drop for Force {
        fn drop(&mut self) {
            TEST_SORT_MEMORY.with(|cell| cell.set(0));
            TEST_SORT_SPILL_LIMIT.with(|cell| cell.set(usize::MAX));
            TEST_SORT_SPILLED.with(|cell| cell.set(false));
        }
    }

    fn ascending() -> Rc<Vec<SortDirection>> {
        Rc::new(vec![SortDirection {
            ascending: true,
            nulls_first: true,
        }])
    }

    fn run(values: &[Option<i64>], memory: usize) -> (Vec<Option<i64>>, bool) {
        let _force = Force::new(memory, usize::MAX);
        let cancel = AtomicBool::new(false);
        let error = Rc::new(RefCell::new(None));
        let budget = SpillBudget::default();
        budget.set(40);
        let mut sort = ExternalRowSort::new(ascending(), budget.clone(), error);
        let prefix = sort.prefix.clone();
        for (sequence, key) in values.iter().enumerate() {
            let key = match key {
                Some(value) => Cell::Int(*value),
                None => Cell::Null,
            };
            sort.push(
                vec![Cell::Int(sequence as i64)],
                vec![key],
                sequence as u64,
                &cancel,
            )
            .unwrap();
        }
        let rows = sort.into_rows(&cancel).unwrap();
        assert_eq!(budget.get(), 40);
        let stem = prefix.file_name().unwrap().to_owned();
        let leftover = std::fs::read_dir(std::env::temp_dir())
            .unwrap()
            .any(|entry| {
                entry.ok().is_some_and(|entry| {
                    entry
                        .file_name()
                        .to_string_lossy()
                        .contains(stem.to_string_lossy().as_ref())
                })
            });
        assert!(!leftover);
        let spilled = TEST_SORT_SPILLED.with(std::cell::Cell::get);
        let ids = rows
            .into_iter()
            .map(|row| match row[0] {
                Cell::Int(value) => Some(value),
                _ => panic!("missing row id"),
            })
            .collect();
        (ids, spilled)
    }

    #[test]
    fn spilled_runs_keep_nulls_direction_and_input_sequence() {
        let input = [Some(2), Some(1), None, Some(2), Some(1)];
        let (memory, spilled_memory) = run(&input, SORT_MEMORY_BYTES);
        let (spilled, did_spill) = run(&input, 1);
        assert!(!spilled_memory);
        assert!(did_spill);
        assert_eq!(memory, spilled);
        // NULLS FIRST, then key 1 (input 1 then 4), then key 2 (input 0 then 3).
        assert_eq!(spilled, vec![Some(2), Some(1), Some(4), Some(0), Some(3)]);
    }

    #[test]
    fn coalesce_keeps_order_and_a_failed_spill_releases_the_budget() {
        let values: Vec<_> = (0..70).map(Some).collect();
        let (rows, spilled) = run(&values, 1);
        assert!(spilled);
        assert_eq!(rows, (0..70).map(Some).collect::<Vec<_>>());

        let _force = Force::new(1, 0);
        let cancel = AtomicBool::new(false);
        let budget = SpillBudget::default();
        budget.set(7);
        let error = Rc::new(RefCell::new(None));
        let mut sort = ExternalRowSort::new(ascending(), budget.clone(), error);
        let prefix = sort.prefix.clone();
        let failure = sort
            .push(vec![Cell::Int(1)], vec![Cell::Int(1)], 0, &cancel)
            .unwrap_err();
        assert_eq!(failure.code, 1037);
        assert!(!failure.aggregate_spill_limit);
        assert_eq!(
            failure.message,
            "external sort exceeds 256 MiB spill budget"
        );
        drop(sort);
        assert_eq!(budget.get(), 7);
        assert!(!prefix.with_extension("0.tmp").exists());
    }

    #[test]
    fn external_distinct_spills_dedups_refunds_budget_and_handles_failures() {
        let budget = SpillBudget::default();
        budget.set(11);
        let cancel = AtomicBool::new(false);
        let mut distinct = ExternalRowDistinct::new(budget.clone());
        let prefix = distinct.prefix.clone();
        let emitted = vec![crate::keys::equality_key(&Cell::Int(1)).unwrap()];
        distinct.push_emitted_key(&emitted, &cancel).unwrap();
        let rows = [
            vec![Cell::Int(1)],
            vec![Cell::Int(2)],
            vec![Cell::Null],
            vec![Cell::Int(2)],
            vec![Cell::Null],
            vec![Cell::Int(3)],
        ];
        for (seq, row) in rows.iter().enumerate() {
            let key: Vec<_> = row
                .iter()
                .map(crate::keys::equality_key)
                .collect::<Result<_>>()
                .unwrap();
            distinct
                .push_candidate(&key, row, row, seq as u64, &cancel)
                .unwrap();
        }
        let mut seen = Vec::new();
        distinct
            .for_each_deduped(&cancel, |row, _, _| {
                seen.push(row);
                Ok(true)
            })
            .unwrap();
        assert_eq!(budget.get(), 11);
        seen.sort_by_key(|r| format!("{r:?}"));
        assert_eq!(
            seen,
            vec![vec![Cell::Int(2)], vec![Cell::Int(3)], vec![Cell::Null],]
        );
        let stem = prefix.file_name().unwrap().to_string_lossy().into_owned();
        assert!(
            !std::fs::read_dir(std::env::temp_dir())
                .unwrap()
                .any(|entry| {
                    entry
                        .ok()
                        .is_some_and(|e| e.file_name().to_string_lossy().contains(stem.as_str()))
                })
        );

        // Enforce 256 MiB / TEST_SORT_SPILL_LIMIT error and Drop cleanup.
        let _force = Force::new(1, 0);
        let mut limited = ExternalRowDistinct::new(budget.clone());
        let limited_prefix = limited.prefix.clone();
        let failure = limited.push_emitted_key(&emitted, &cancel).unwrap_err();
        assert_eq!(failure.code, 1037);
        assert_eq!(
            failure.message,
            "SELECT DISTINCT exceeds 256 MiB spill budget"
        );
        drop(limited);
        assert_eq!(budget.get(), 11);
        assert!(!limited_prefix.with_extension("p0.tmp").exists());
    }
}
