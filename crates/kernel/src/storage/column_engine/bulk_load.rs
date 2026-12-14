//! Streaming block-indexed bulk load directly into immutable MOBJ v2 objects.
//!
//! Writes zero per-row RocksDB keys (`PrimaryIndex`, `RowPosition`, `RowHead`,
//! `TABLE_HOT_INDEX`, `Overlay`, or hot rows). All row validation, batch sort,
//! duplicate detection, durable ID reservation, and `.mobj` persistence happen
//! outside `with_commit_lock`; `Publisher::publish_bulk_in` atomically checks
//! the commit sequence and publishes directory, MREFs, and the required database format.

use super::super::{
    column_catalog as catalog, column_format as format, column_mvcc as mvcc,
    column_objects::{ColumnObjects, ObjectRange, PendingLink, sync_object_directory},
};
use crate::kv::WriteTransaction;
use crate::object_ids::{ColumnIdKind, reserve_column_id_range};
use crate::types::{Cell, Error, Kind, Result, Row, Schema, check_cancel, storage};
use std::{
    borrow::Borrow,
    cmp::Ordering,
    collections::{BTreeSet, VecDeque},
    fs, io,
    path::PathBuf,
    sync::atomic::AtomicBool,
};

pub(crate) const BLOCK_MAX_ROWS: usize = 8192;
pub(crate) const BLOCK_MAX_BYTES: usize = 16 * 1024 * 1024;
pub(crate) const MAX_BULK_BLOCKS: usize = 16_384;
pub(crate) const MAX_METADATA_BYTES: usize = 256 * 1024 * 1024;
const MAX_PENDING_LINKS: usize = 4;
const ENTRY_OVERHEAD: usize = 64;
const FIXED_TX_METADATA_BYTES: usize = 512;

/// A cold block requires overlay-aware deduplication, even for IGNORE.
pub(crate) fn series_target_eligible(
    tx: &WriteTransaction,
    tenant: u64,
    table: u64,
    primary_index: u64,
    ignore: bool,
) -> Result<bool> {
    let snapshot = tx.column_read_snapshot();
    let catalog = catalog::catalog_snapshot(snapshot, tenant, table).map_err(storage)?;
    if !catalog
        .block_pages()
        .next_page(1)
        .map_err(storage)?
        .is_empty()
    {
        return Ok(false);
    }
    if ignore {
        return Ok(true);
    }
    let mut prefix = format::table_prefix(format::KeyKind::Index, tenant, table);
    prefix.extend_from_slice(&primary_index.to_be_bytes());
    Ok(snapshot
        .column_page(&prefix, &prefix, 1)
        .map_err(storage)?
        .next()
        .transpose()
        .map_err(storage)?
        .is_none())
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct BulkLoadLimits {
    pub(crate) max_block_rows: usize,
    pub(crate) max_block_bytes: usize,
    pub(crate) max_blocks: usize,
    pub(crate) max_metadata_bytes: usize,
}

impl Default for BulkLoadLimits {
    fn default() -> Self {
        Self {
            max_block_rows: BLOCK_MAX_ROWS,
            max_block_bytes: BLOCK_MAX_BYTES,
            max_blocks: MAX_BULK_BLOCKS,
            max_metadata_bytes: MAX_METADATA_BYTES,
        }
    }
}

impl BulkLoadLimits {
    pub(crate) fn active() -> Self {
        #[cfg(test)]
        if let Some(limits) = FORCE_BULK_LOAD_LIMITS.with(|cell| *cell.borrow()) {
            return limits;
        }
        Self::default()
    }

    pub(crate) fn batch_flush_bytes(&self) -> usize {
        (self.max_block_bytes / 2).max(1)
    }
}

#[cfg(test)]
thread_local! {
    pub(crate) static FAIL_BULK_LOAD_BEFORE_PUBLISH: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    pub(crate) static FAIL_BULK_LOAD_AFTER_COMMIT: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    pub(crate) static FAIL_BULK_LOAD_AFTER_OBJECT_WRITE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    pub(crate) static FORCE_BULK_LOAD_LIMITS: std::cell::RefCell<Option<BulkLoadLimits>> = const { std::cell::RefCell::new(None) };
}

#[derive(Debug)]
struct MetadataBudget {
    used: usize,
    limit: usize,
}

impl MetadataBudget {
    fn new(limit: usize) -> Self {
        Self { used: 0, limit }
    }

    fn charge(&mut self, bytes: usize) -> Result<()> {
        let next = self
            .used
            .checked_add(bytes)
            .ok_or_else(|| Error::resource("bulk load metadata budget overflow"))?;
        if next > self.limit {
            return Err(Error::resource("bulk load metadata byte limit exceeded"));
        }
        self.used = next;
        Ok(())
    }
}

fn checked_add(a: usize, b: usize) -> Result<usize> {
    a.checked_add(b)
        .ok_or_else(|| Error::resource("bulk load metadata budget overflow"))
}

fn checked_mul(a: usize, b: usize) -> Result<usize> {
    a.checked_mul(b)
        .ok_or_else(|| Error::resource("bulk load metadata budget overflow"))
}

// Same payload the sealed-block reader charges while the decoded columns stay live.
fn scan_cell_payload(cell: &Cell) -> Result<usize> {
    match cell {
        Cell::Decimal(v)
        | Cell::Date(v)
        | Cell::DateTime(v)
        | Cell::Timestamp(v)
        | Cell::Json(v)
        | Cell::Text(v) => Ok(v.len()),
        Cell::Binary(v) => Ok(v.len()),
        Cell::Vector(v) => checked_mul(v.len(), std::mem::size_of::<f32>()),
        Cell::Vector64(v) => checked_mul(v.len(), std::mem::size_of::<f64>()),
        _ => Ok(0),
    }
}

fn block_meta_memory_bytes(meta: &catalog::BlockMeta) -> Result<usize> {
    let mut total = std::mem::size_of::<catalog::BlockMeta>();
    total = checked_add(
        total,
        checked_mul(meta.primary_columns.len(), std::mem::size_of::<u32>())?,
    )?;
    total = checked_add(total, meta.min_sort_key.as_ref().map_or(0, Vec::len))?;
    total = checked_add(total, meta.max_sort_key.as_ref().map_or(0, Vec::len))?;
    total = checked_add(total, meta.statistics.as_ref().map_or(0, Vec::len))?;
    total = checked_add(total, meta.filter.as_ref().map_or(0, Vec::len))?;
    for stats in &meta.column_statistics {
        total = checked_add(total, std::mem::size_of::<catalog::ColumnStatistics>())?;
        total = checked_add(total, stats.payload.len())?;
    }
    total = checked_add(
        total,
        checked_mul(
            meta.columns.len(),
            std::mem::size_of::<catalog::ColumnRef>(),
        )?,
    )?;
    Ok(total)
}

pub(crate) fn estimate_row_bytes(row: &[Cell]) -> Result<usize> {
    // batch_flush_bytes reserves half the read budget for the second
    // uncompressed copy. Account for hidden columns and cell arrays here
    // so compressible wide rows don't routinely need a second encoding.
    // try_encode_chunk still checks actual encoded and decoded sizes.
    let mut total = checked_add(
        std::mem::size_of::<Cell>() + 24,
        checked_mul(row.len(), std::mem::size_of::<Cell>())?,
    )?;
    for cell in row {
        let cell_bytes = match cell {
            Cell::Null => 1,
            Cell::Int(_) | Cell::UInt(_) | Cell::Float(_) | Cell::Time(_) => 8,
            Cell::Decimal(s) => s.len().max(16),
            Cell::Date(s)
            | Cell::DateTime(s)
            | Cell::Timestamp(s)
            | Cell::Json(s)
            | Cell::Text(s) => checked_add(4, s.len())?,
            Cell::Binary(b) => checked_add(4, b.len())?,
            Cell::Vector(v) => checked_mul(v.len(), std::mem::size_of::<f32>())?,
            Cell::Vector64(v) => checked_mul(v.len(), std::mem::size_of::<f64>())?,
        };
        total = checked_add(total, cell_bytes)?;
    }
    Ok(total)
}

/// Removes written `.mobj` files if the bulk load aborts or is definitively
/// rejected before commit. Disarmed on `Committed` and strictly disarmed on
/// `Unknown` so uncertain commits never lose object files.
struct UnpublishedObjects {
    root: PathBuf,
    ids: Vec<u64>,
    leases: Vec<crate::rocks::PendingSeal>,
    pending: VecDeque<PendingLink>,
    link_failed: bool,
    armed: bool,
}

impl UnpublishedObjects {
    fn new(root: PathBuf) -> Self {
        Self {
            root,
            ids: Vec::new(),
            leases: Vec::new(),
            pending: VecDeque::new(),
            link_failed: false,
            armed: true,
        }
    }

    fn track(&mut self, object_id: u64, lease: crate::rocks::PendingSeal) {
        self.ids.push(object_id);
        self.leases.push(lease);
    }

    // A failed job must never leave another job racing unlink or publication.
    // Only the producer may retain jobs, and only to make room for a new one.
    fn wait_for_links(&mut self, retain: usize) -> io::Result<()> {
        let mut failure = None;
        while self.pending.len() > retain || self.link_failed {
            // Let a group finish creating its files before starting any
            // file syncs. Keep at most the original four handles in flight.
            if matches!(self.pending.front(), Some(PendingLink::Ready(_))) {
                for _ in 0..self.pending.len() {
                    let task = self.pending.pop_front().unwrap();
                    match task.start() {
                        Ok(task) => self.pending.push_back(task),
                        Err(err) => {
                            self.link_failed = true;
                            failure.get_or_insert(err);
                        }
                    }
                }
            }
            let Some(task) = self.pending.pop_front() else {
                break;
            };
            if let Err(err) = task.join() {
                self.link_failed = true;
                failure.get_or_insert(err);
            }
        }
        if let Some(err) = failure {
            return Err(err);
        }
        if self.link_failed && self.armed {
            return Err(io::Error::other("earlier object sync failed"));
        }
        Ok(())
    }

    fn sync_links(&mut self) -> Result<()> {
        self.wait_for_links(0).map_err(storage)?;
        if !self.ids.is_empty() {
            sync_object_directory(&self.root).map_err(storage)?;
        }
        Ok(())
    }

    fn disarm(&mut self) {
        self.armed = false;
    }

    fn discard_last(&mut self) -> io::Result<()> {
        let Some(&id) = self.ids.last() else {
            return Ok(());
        };
        let path = self.root.join(format!("{id:016x}.mobj"));
        match fs::remove_file(path) {
            Ok(()) => fs::File::open(&self.root)?.sync_all()?,
            Err(err) if err.kind() == io::ErrorKind::NotFound => {}
            Err(err) => return Err(err),
        }
        ColumnObjects::open(&self.root)?.evict(id);
        self.ids.pop();
        self.leases.pop();
        Ok(())
    }

    fn cleanup(&mut self) -> io::Result<()> {
        if !self.armed {
            return Ok(());
        }
        self.armed = false;
        // A cancelled statement must not unlink before its last worker exits.
        let mut failure = self.wait_for_links(0).err();
        let objects = ColumnObjects::open(&self.root);
        if let Err(error) = &objects {
            failure.get_or_insert_with(|| io::Error::new(error.kind(), error.to_string()));
        }
        let mut removed = false;
        for id in self.ids.drain(..) {
            let path = self.root.join(format!("{id:016x}.mobj"));
            match fs::remove_file(&path) {
                Ok(()) => {
                    removed = true;
                }
                Err(err) if err.kind() == io::ErrorKind::NotFound => {}
                Err(err) => {
                    if failure.is_none() {
                        failure = Some(err);
                    }
                }
            }
            if let Ok(objects) = &objects {
                objects.evict(id);
            }
        }
        if removed
            && let Err(err) = fs::File::open(&self.root).and_then(|dir| dir.sync_all())
            && failure.is_none()
        {
            failure = Some(err);
        }
        self.leases.clear();
        match failure {
            Some(err) => Err(err),
            None => Ok(()),
        }
    }
}

impl Drop for UnpublishedObjects {
    fn drop(&mut self) {
        if let Err(err) = self.cleanup() {
            eprintln!("bulk load unpublished object cleanup failed: {err}");
        }
    }
}

const BLOCKS_PER_OBJECT: usize = 8;
// Published object location (JSON + catalog header + marker). Above the widest u64 fields.
const SCAN_LOCATION_OVERHEAD: usize = 256;

struct EncodedBlock {
    meta: catalog::BlockMeta,
    columns: Vec<(u32, Vec<u8>)>,
    cold_row_start: Option<u64>,
}

#[derive(Default)]
struct ObjectGroup {
    blocks: Vec<EncodedBlock>,
    charge: usize,
    statistics: usize,
}

struct StagedBlock {
    meta: catalog::BlockMeta,
    locations: Vec<(u32, Vec<u8>)>,
    pk_ranges: Vec<ObjectRange>,
    cold_row_start: Option<u64>,
}

fn stage_block_locations(
    tx: &WriteTransaction,
    tenant: u64,
    table: u64,
    blocks: &[StagedBlock],
) -> io::Result<()> {
    for block in blocks {
        catalog::mark_object_block(tx, tenant, table, block.meta.block_id)?;
        for (column, location) in &block.locations {
            let key = format::column_key(tenant, table, block.meta.block_id, *column);
            if tx.column_lock(&key)?.is_some() {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "block payload ID reused",
                ));
            }
            tx.column_put(key, location)?;
        }
    }
    Ok(())
}

/// Only the durable, unused suffix belongs to this loader. A short suffix
/// cannot be spliced to another reservation, even for the same transaction.
#[derive(Default)]
struct IdWindow {
    used_through: u64,
    end: u64,
}

impl IdWindow {
    fn take(
        &mut self,
        tx: &WriteTransaction,
        kind: ColumnIdKind,
        count: u64,
        blocks: u64,
    ) -> Result<std::ops::RangeInclusive<u64>> {
        if count == 0 || self.end - self.used_through < count {
            let ids = reserve_column_id_range(tx, kind, count, count.saturating_mul(blocks))?;
            self.used_through = *ids.start() - 1;
            self.end = *ids.end();
        }
        let first = self.used_through + 1;
        self.used_through += count;
        Ok(first..=self.used_through)
    }
}

#[derive(Default)]
struct BulkIds {
    blocks: IdWindow,
    rows: IdWindow,
}

pub(crate) struct BulkLoader<T = WriteTransaction> {
    tx: T,
    tenant: u64,
    table: u64,
    primary_index: u64,
    schema: Schema,
    catalog_schema: catalog::SchemaVersion,
    primary_positions: Vec<usize>,
    primary_columns: Vec<u32>,
    primary_kinds: Vec<Kind>,
    expected_generation: u64,
    expected_mvcc_generation: u64,
    expected_commit_seq: u64,
    limits: BulkLoadLimits,
    metadata: MetadataBudget,
    existing_blocks: Vec<catalog::BlockMeta>,
    used_block_ids: BTreeSet<u64>,
    ids: Option<BulkIds>,
    has_existing_index_entries: bool,
    group: Option<ObjectGroup>,
    staged: Vec<StagedBlock>,
    objects: UnpublishedObjects,
    total_rows: u64,
}

struct KeyRanges(Vec<(u32, Vec<u8>, Vec<u8>)>);

impl KeyRanges {
    fn disjoint(&self, block: &catalog::BlockMeta) -> Result<bool> {
        for (column, lower, upper) in &self.0 {
            if let Some(stats) = super::block_column_stats(block, *column).map_err(storage)?
                && !stats.may_intersect(Some((lower, true)), Some((upper, true)))
            {
                return Ok(true);
            }
        }
        Ok(false)
    }
}

impl<T: Borrow<WriteTransaction>> BulkLoader<T> {
    pub(crate) fn begin(
        tx: T,
        tenant: u64,
        table: u64,
        primary_index: u64,
        schema: Schema,
        limits: BulkLoadLimits,
    ) -> Result<Self> {
        if limits.max_block_rows == 0
            || limits.max_block_rows > u32::MAX as usize
            || limits.max_block_bytes == 0
            || limits.max_blocks == 0
            || limits.max_metadata_bytes == 0
        {
            return Err(Error::resource("invalid bulk load limits"));
        }
        if table == 0
            || primary_index == 0
            || (schema.primary.is_empty()
                && (schema.id != Some(table)
                    || schema.primary_id.is_some()
                    || primary_index != crate::storage::column_primary_index(&schema)?))
        {
            return Err(storage("invalid column table identity for bulk load"));
        }
        let expected_commit_seq;
        let expected_generation;
        let expected_mvcc_generation;
        let catalog_schema;
        let primary_positions = schema.primary.clone();
        let primary_columns;
        let primary_kinds;
        let mut existing_blocks = Vec::new();
        let mut used_block_ids = BTreeSet::new();
        let has_existing_index_entries;
        let mut metadata = MetadataBudget::new(limits.max_metadata_bytes);
        metadata.charge(FIXED_TX_METADATA_BYTES)?;
        let root;
        {
            let writer = tx.borrow();
            let snapshot = writer.column_read_snapshot();
            let view = mvcc::ReadView::borrow_snapshot(snapshot).map_err(storage)?;
            let tx_watermark = mvcc::Publisher::current_watermark_in(writer).map_err(storage)?;
            if tx_watermark != view.read_seq {
                return Err(storage("column watermark changed before bulk load"));
            }
            expected_commit_seq = view
                .read_seq
                .checked_add(1)
                .ok_or_else(|| storage("column commit sequence exhausted"))?;
            let cat = catalog::catalog_snapshot(snapshot, tenant, table).map_err(storage)?;
            let tx_gen = catalog::current_generation_in(writer, tenant, table).map_err(storage)?;
            if tx_gen != Some(cat.generation) {
                return Err(storage(
                    "column catalog generation changed before bulk load",
                ));
            }
            if cat.schema.columns.len() != schema.fields.len()
                || cat
                    .schema
                    .columns
                    .iter()
                    .zip(&schema.fields)
                    .any(|(c, f)| c.field.name != f.name || c.field.kind != f.kind)
            {
                return Err(storage("column catalog schema mismatch"));
            }
            let mut pk_cols = Vec::with_capacity(primary_positions.len());
            let mut pk_kinds = Vec::with_capacity(primary_positions.len());
            for &pos in &primary_positions {
                let col = cat
                    .schema
                    .columns
                    .get(pos)
                    .ok_or_else(|| storage("invalid primary key column position"))?;
                pk_cols.push(col.id);
                pk_kinds.push(col.field.kind.clone());
            }
            // Unlike private restore, a bulk insert reserves fresh sorted
            // IDs and publishes an immutable index over the hidden column.
            if primary_positions.is_empty() {
                pk_cols.push(format::ROW_ID_COLUMN);
                pk_kinds.push(Kind::Uint64);
            }
            expected_generation = cat.generation;
            expected_mvcc_generation =
                mvcc::Publisher::current_generation_in(writer, table).map_err(storage)?;
            if expected_mvcc_generation > expected_generation {
                return Err(storage("column layout generation exceeds catalog"));
            }
            catalog_schema = cat.schema.clone();
            primary_columns = pk_cols;
            primary_kinds = pk_kinds;
            let next_generation = expected_generation
                .checked_add(1)
                .ok_or_else(|| storage("layout generation exhausted"))?;
            let mut pages = cat.block_pages();
            loop {
                // Do not materialize a full directory page before accounting
                // for its entries. One record is still decoded before it can
                // be charged; the budget therefore remains incomplete.
                let page = pages.next_page(1).map_err(storage)?;
                if page.is_empty() {
                    break;
                }
                for block in page {
                    if existing_blocks.len() >= limits.max_blocks {
                        return Err(Error::resource("bulk load block limit exceeded"));
                    }
                    let mem = block_meta_memory_bytes(&block)?;
                    let encoded = catalog::encoded_block_bytes(&block).map_err(storage)?;
                    let key_len =
                        format::block_key(tenant, table, next_generation, block.block_id).len();
                    let cost = checked_add(
                        mem,
                        checked_add(key_len, checked_add(encoded, ENTRY_OVERHEAD)?)?,
                    )?;
                    metadata.charge(cost)?;
                    used_block_ids.insert(block.block_id);
                    existing_blocks.push(block);
                }
            }
            let mut idx_prefix = format::table_prefix(format::KeyKind::Index, tenant, table);
            idx_prefix.extend_from_slice(&primary_index.to_be_bytes());
            has_existing_index_entries = snapshot
                .column_page(&idx_prefix, &idx_prefix, 1)
                .map_err(storage)?
                .next()
                .transpose()
                .map_err(storage)?
                .is_some();
            root = snapshot
                .create_column_object_root()
                .map_err(storage)?
                .to_path_buf();
        }
        Ok(Self {
            tx,
            tenant,
            table,
            primary_index,
            schema,
            catalog_schema,
            primary_positions,
            primary_columns,
            primary_kinds,
            expected_generation,
            expected_mvcc_generation,
            expected_commit_seq,
            limits,
            metadata,
            existing_blocks,
            used_block_ids,
            ids: Some(BulkIds::default()),
            has_existing_index_entries,
            group: None,
            staged: Vec::new(),
            objects: UnpublishedObjects::new(root),
            total_rows: 0,
        })
    }

    /// Sort, deduplicate (intra-batch, cross-batch, and existing table), encode
    /// as MOBJ v2, and persist one or more blocks. Returns `Ok(Some(dup_row))`
    /// if a primary key conflict is detected.
    pub(crate) fn flush_batch(
        &mut self,
        rows: Vec<Row>,
        cancel: &AtomicBool,
    ) -> Result<Option<Row>> {
        self.flush_insert_batch(rows, false, cancel)
    }

    pub(crate) fn flush_insert_batch(
        &mut self,
        rows: Vec<Row>,
        ignore: bool,
        cancel: &AtomicBool,
    ) -> Result<Option<Row>> {
        if ignore && (self.primary_positions.is_empty() || !self.existing_blocks.is_empty()) {
            return Err(storage("bulk IGNORE requires hot primary keys only"));
        }
        if rows.is_empty() {
            return Ok(None);
        }
        check_cancel(cancel)?;
        if self.primary_positions.is_empty() {
            let mut keyed = Vec::with_capacity(rows.len());
            for row in rows {
                check_cancel(cancel)?;
                if row.len() != self.catalog_schema.columns.len() {
                    return Err(storage("bulk load row width mismatch"));
                }
                keyed.push((Vec::new(), row));
            }
            self.persist_sorted_chunks(keyed, None, cancel)?;
            return Ok(None);
        }
        let mut keyed = Vec::with_capacity(rows.len());
        for row in rows {
            check_cancel(cancel)?;
            if row.len() != self.catalog_schema.columns.len() {
                return Err(storage("bulk load row width mismatch"));
            }
            let fields = self.primary_positions.iter().map(|&pos| &row[pos]);
            if fields.clone().any(|value| matches!(value, Cell::Null)) {
                return Err(crate::types::bad("NULL primary key"));
            }
            let key = format::sort_key_fields(&self.primary_kinds, fields)?;
            keyed.push((key, row));
        }
        keyed.sort_unstable_by(|a, b| a.0.cmp(&b.0));
        for pair in keyed.windows(2) {
            if pair[0].0 == pair[1].0 {
                return Ok(Some(pair[1].1.clone()));
            }
        }
        if let Some(dup) = self.check_duplicates(&mut keyed, ignore, cancel)? {
            return Ok(Some(dup));
        }
        if !keyed.is_empty() {
            self.persist_sorted_chunks(keyed, None, cancel)?;
        }
        Ok(None)
    }

    // Seek to the next possible hit instead of probing every generated key.
    // A physical hit can be a tombstone. Resolve all versions at the same
    // read sequence as the loader before dropping the input row.
    fn filter_hot_conflicts(
        &self,
        sorted: &mut Vec<(Vec<u8>, Row)>,
        cancel: &AtomicBool,
    ) -> Result<()> {
        if !self.has_existing_index_entries {
            return Ok(());
        }
        let snapshot = self.tx.borrow().column_read_snapshot();
        let view = mvcc::ReadView::borrow_snapshot(snapshot).map_err(storage)?;
        let mut prefix = format::table_prefix(format::KeyKind::Index, self.tenant, self.table);
        prefix.extend_from_slice(&self.primary_index.to_be_bytes());
        let mut start = prefix.clone();
        let mut pos = 0;
        let mut skip = vec![false; sorted.len()];
        while pos < sorted.len() {
            check_cancel(cancel)?;
            start.truncate(prefix.len());
            start.extend_from_slice(&sorted[pos].0);
            let Some((key, _)) = snapshot
                .column_page(&prefix, &start, 1)
                .map_err(storage)?
                .next()
                .transpose()
                .map_err(storage)?
            else {
                break;
            };
            // The index suffix is row ID followed by inverted commit sequence.
            let field = key
                .get(prefix.len()..key.len().saturating_sub(16))
                .filter(|v| !v.is_empty())
                .ok_or_else(|| storage("invalid primary index record"))?;
            if field < sorted[pos].0.as_slice() {
                return Err(storage("invalid primary index order"));
            }
            pos += sorted[pos..].partition_point(|(k, _)| k.as_slice() < field);
            if pos < sorted.len() && sorted[pos].0 == field {
                let latest = super::lookup_primary_index_only(
                    &view,
                    self.tenant,
                    self.table,
                    self.primary_index,
                    field,
                    100_000,
                    crate::types::MAX_SCAN,
                )
                .map_err(storage)?;
                skip[pos] = latest.values().any(|(_, live)| *live);
                pos += 1;
            }
        }
        let mut flags = skip.into_iter();
        sorted.retain(|_| !flags.next().unwrap());
        Ok(())
    }

    fn check_duplicates(
        &mut self,
        sorted: &mut Vec<(Vec<u8>, Row)>,
        ignore: bool,
        cancel: &AtomicBool,
    ) -> Result<Option<Row>> {
        let c_min = sorted.first().unwrap().0.as_slice();
        let c_max = sorted.last().unwrap().0.as_slice();
        // Overlap requires the same checked, durable primary-key read as
        // a single-block object. Disjoint ranges need no payload read.
        if self.group.as_ref().is_some_and(|group| {
            group.blocks.iter().any(|b| {
                b.meta.min_sort_key.as_deref().is_none_or(|lo| c_max >= lo)
                    && b.meta.max_sort_key.as_deref().is_none_or(|hi| c_min <= hi)
            })
        }) {
            self.flush_group()?;
        }
        let objects = ColumnObjects::open(&self.objects.root).map_err(storage)?;

        // 1. Cross-batch deduplication against earlier blocks written in this load.
        let mut component_ranges = None;
        for prev in &self.staged {
            check_cancel(cancel)?;
            let p_min = prev
                .meta
                .min_sort_key
                .as_deref()
                .ok_or_else(|| storage("missing staged block min sort key"))?;
            let p_max = prev
                .meta
                .max_sort_key
                .as_deref()
                .ok_or_else(|| storage("missing staged block max sort key"))?;
            if c_max < p_min || c_min > p_max {
                continue;
            }
            let lo = sorted.partition_point(|(k, _)| k.as_slice() < p_min);
            let hi = sorted.partition_point(|(k, _)| k.as_slice() <= p_max);
            if lo >= hi {
                continue;
            }
            if !self.bloom_may_intersect(&prev.meta, &sorted[lo..hi])? {
                continue;
            }
            // Lexicographic bounds can overlap even when a trailing key
            // component is disjoint. Only use statistics from this loader.
            if self.primary_positions.len() > 1 {
                if component_ranges.is_none() {
                    component_ranges = Some(self.integer_key_ranges(sorted, cancel)?);
                }
                if let Some(ranges) = &component_ranges
                    && ranges.disjoint(&prev.meta)?
                {
                    continue;
                }
            }
            self.objects.wait_for_links(0).map_err(storage)?;
            let pk_cols = self.decode_staged_pk_columns(&objects, prev)?;
            if let Some(dup_idx) =
                self.find_overlap_index(&pk_cols, prev.meta.rows as usize, &sorted[lo..hi], cancel)?
            {
                return Ok(Some(sorted[lo + dup_idx].1.clone()));
            }
        }

        // 2. Deduplication against pre-existing committed table state (if non-empty).
        if ignore {
            self.filter_hot_conflicts(sorted, cancel)?;
            return Ok(None);
        }
        if self.has_existing_index_entries || !self.existing_blocks.is_empty() {
            let snapshot = self.tx.borrow().column_read_snapshot();
            let view = mvcc::ReadView::borrow_snapshot(snapshot).map_err(storage)?;
            if self.has_existing_index_entries {
                for (key, row) in sorted.iter() {
                    check_cancel(cancel)?;
                    let latest = super::lookup_primary_index_only(
                        &view,
                        self.tenant,
                        self.table,
                        self.primary_index,
                        key,
                        100_000,
                        crate::types::MAX_SCAN,
                    )
                    .map_err(storage)?;
                    if latest.values().any(|(_, live)| *live) {
                        return Ok(Some(row.clone()));
                    }
                }
            }
            for existing in &self.existing_blocks {
                check_cancel(cancel)?;
                if !existing.block_indexed {
                    continue;
                }
                let e_min = existing
                    .min_sort_key
                    .as_deref()
                    .ok_or_else(|| storage("missing existing block min sort key"))?;
                let e_max = existing
                    .max_sort_key
                    .as_deref()
                    .ok_or_else(|| storage("missing existing block max sort key"))?;
                if c_max < e_min || c_min > e_max {
                    continue;
                }
                let lo = sorted.partition_point(|(k, _)| k.as_slice() < e_min);
                let hi = sorted.partition_point(|(k, _)| k.as_slice() <= e_max);
                if lo >= hi {
                    continue;
                }
                if !self.bloom_may_intersect(existing, &sorted[lo..hi])? {
                    continue;
                }
                let block_schema = if existing.schema_version == self.catalog_schema.version {
                    std::borrow::Cow::Borrowed(&self.catalog_schema)
                } else {
                    std::borrow::Cow::Owned(
                        catalog::block_schema(
                            snapshot,
                            self.tenant,
                            self.table,
                            existing.schema_version,
                        )
                        .map_err(storage)?,
                    )
                };
                let mut existing_pk_kinds = Vec::with_capacity(existing.primary_columns.len());
                let mut existing_pk_cols = Vec::with_capacity(existing.primary_columns.len());
                let mut used = 0usize;
                for &col_id in &existing.primary_columns {
                    let kind = block_schema
                        .columns
                        .iter()
                        .find(|c| c.id == col_id)
                        .ok_or_else(|| storage("missing existing block primary column"))?
                        .field
                        .kind
                        .clone();
                    let remaining = self
                        .limits
                        .max_block_bytes
                        .checked_sub(used)
                        .ok_or_else(|| Error::resource("bulk load dedup budget exceeded"))?;
                    let (vals, cost) = super::read_and_decode_column(
                        snapshot,
                        self.tenant,
                        self.table,
                        existing,
                        col_id,
                        &kind,
                        remaining,
                    )
                    .map_err(storage)?;
                    used = checked_add(used, cost)?;
                    existing_pk_kinds.push(kind);
                    existing_pk_cols.push(vals);
                }
                if existing_pk_kinds != self.primary_kinds {
                    // Schema PK kinds changed; fall back to exact lookup for overlapping keys.
                    for (key, row) in &sorted[lo..hi] {
                        check_cancel(cancel)?;
                        if super::lookup(
                            &view,
                            self.tenant,
                            self.table,
                            self.primary_index,
                            key,
                            100_000,
                            crate::types::MAX_SCAN,
                        )
                        .map_err(storage)?
                        .is_some()
                        {
                            return Ok(Some(row.clone()));
                        }
                    }
                    continue;
                }
                let mut i = lo;
                let mut j = 0usize;
                let e_rows = existing.rows as usize;
                let mut cached_j: Option<(usize, Vec<u8>)> = None;
                while i < hi && j < e_rows {
                    check_cancel(cancel)?;
                    let e_key = match &cached_j {
                        Some((idx, key)) if *idx == j => key.as_slice(),
                        _ => {
                            let vals: Vec<Cell> =
                                existing_pk_cols.iter().map(|c| c[j].clone()).collect();
                            let key = format::sort_key(&existing_pk_kinds, &vals)?;
                            cached_j = Some((j, key));
                            cached_j.as_ref().unwrap().1.as_slice()
                        }
                    };
                    match sorted[i].0.as_slice().cmp(e_key) {
                        Ordering::Less => i += 1,
                        Ordering::Greater => j += 1,
                        Ordering::Equal => {
                            // Verify the matched block row was not deleted or PK-moved.
                            if super::lookup(
                                &view,
                                self.tenant,
                                self.table,
                                self.primary_index,
                                &sorted[i].0,
                                100_000,
                                crate::types::MAX_SCAN,
                            )
                            .map_err(storage)?
                            .is_some()
                            {
                                return Ok(Some(sorted[i].1.clone()));
                            }
                            i += 1;
                            j += 1;
                        }
                    }
                }
            }
        }
        Ok(None)
    }

    fn integer_key_ranges(
        &self,
        batch: &[(Vec<u8>, Row)],
        cancel: &AtomicBool,
    ) -> Result<KeyRanges> {
        let mut ranges = Vec::new();
        for i in 1..self.primary_positions.len() {
            if self.primary_kinds[i] != Kind::Int32 {
                continue;
            }
            let pos = self.primary_positions[i];
            let mut min = i64::MAX;
            let mut max = i64::MIN;
            for (_, row) in batch {
                check_cancel(cancel)?;
                let Cell::Int(n) = row[pos] else {
                    return Err(storage("invalid INT in encoded primary key"));
                };
                min = min.min(n);
                max = max.max(n);
            }
            ranges.push((
                self.primary_columns[i],
                format::sort_key_field(&Kind::Int32, &Cell::Int(min))?,
                format::sort_key_field(&Kind::Int32, &Cell::Int(max))?,
            ));
        }
        Ok(KeyRanges(ranges))
    }

    fn bloom_may_intersect(
        &self,
        block: &catalog::BlockMeta,
        candidates: &[(Vec<u8>, Row)],
    ) -> Result<bool> {
        if block.primary_columns.len() != 1 || self.primary_columns.len() != 1 {
            return Ok(true);
        }
        let Some(stats) =
            super::block_column_stats(block, block.primary_columns[0]).map_err(storage)?
        else {
            return Ok(true);
        };
        Ok(candidates.iter().any(|(k, _)| {
            stats.may_intersect(Some((k.as_slice(), true)), Some((k.as_slice(), true)))
                && stats.may_contain(k.as_slice())
        }))
    }

    fn decode_staged_pk_columns(
        &self,
        objects: &ColumnObjects,
        block: &StagedBlock,
    ) -> Result<Vec<Vec<Cell>>> {
        let mut cols = Vec::with_capacity(self.primary_kinds.len());
        let mut used = 0usize;
        for (range, kind) in block.pk_ranges.iter().zip(&self.primary_kinds) {
            let remaining = self
                .limits
                .max_block_bytes
                .checked_sub(used)
                .ok_or_else(|| Error::resource("bulk load dedup budget exceeded"))?;
            let encoded = objects.read(range, remaining).map_err(storage)?;
            let values = format::decode_column_bounded(
                kind,
                block.meta.schema_version,
                &encoded,
                remaining.saturating_sub(encoded.len()),
            )?;
            if values.len() != block.meta.rows as usize {
                return Err(storage("staged block row count mismatch"));
            }
            used = checked_add(used, encoded.len())?;
            cols.push(values);
        }
        Ok(cols)
    }

    fn find_overlap_index(
        &self,
        prev_pk_cols: &[Vec<Cell>],
        prev_rows: usize,
        candidates: &[(Vec<u8>, Row)],
        cancel: &AtomicBool,
    ) -> Result<Option<usize>> {
        let mut i = 0usize;
        let mut j = 0usize;
        let mut cached_j: Option<(usize, Vec<u8>)> = None;
        while i < candidates.len() && j < prev_rows {
            check_cancel(cancel)?;
            let p_key = match &cached_j {
                Some((idx, key)) if *idx == j => key.as_slice(),
                _ => {
                    let vals: Vec<Cell> = prev_pk_cols.iter().map(|c| c[j].clone()).collect();
                    let key = format::sort_key(&self.primary_kinds, &vals)?;
                    cached_j = Some((j, key));
                    cached_j.as_ref().unwrap().1.as_slice()
                }
            };
            match candidates[i].0.as_slice().cmp(p_key) {
                Ordering::Less => i += 1,
                Ordering::Greater => j += 1,
                Ordering::Equal => return Ok(Some(i)),
            }
        }
        Ok(None)
    }

    /// Private rows have already reserved their hidden identities. Keep gaps
    /// left by rolled-back or deleted rows, including when a batch splits.
    pub(crate) fn flush_hidden_append(
        &mut self,
        ids: &[u64],
        rows: Vec<Row>,
        cancel: &AtomicBool,
    ) -> Result<()> {
        if self.primary_columns != [format::ROW_ID_COLUMN]
            || ids.len() != rows.len()
            || ids.is_empty()
            || ids[0] == 0
            || ids.len() > self.limits.max_block_rows
            || ids.windows(2).any(|p| p[0] >= p[1])
            || self
                .staged
                .last()
                .and_then(|b| b.meta.max_row_id)
                .is_some_and(|last| last >= ids[0])
            || rows
                .iter()
                .any(|row| row.len() != self.catalog_schema.columns.len())
        {
            return Err(storage("invalid private hidden append batch"));
        }
        let keyed = rows.into_iter().map(|row| (Vec::new(), row)).collect();
        self.persist_sorted_chunks(keyed, Some(ids), cancel)
    }

    fn persist_sorted_chunks(
        &mut self,
        mut sorted: Vec<(Vec<u8>, Row)>,
        reserved: Option<&[u64]>,
        cancel: &AtomicBool,
    ) -> Result<()> {
        check_cancel(cancel)?;
        let mut encoded = self.try_encode_chunk(&sorted)?;
        if encoded.is_none() {
            if sorted.len() <= 1 {
                return Err(Error::resource("bulk load row exceeds block byte limit"));
            }
            let mid = sorted.len() / 2;
            let right = sorted.split_off(mid);
            self.persist_sorted_chunks(sorted, reserved.map(|ids| &ids[..mid]), cancel)?;
            self.persist_sorted_chunks(right, reserved.map(|ids| &ids[mid..]), cancel)?;
            return Ok(());
        }
        let sort_bounds =
            if self.primary_columns.is_empty() || self.primary_columns == [format::ROW_ID_COLUMN] {
                None
            } else {
                Some((
                    sorted.first().unwrap().0.clone(),
                    sorted.last().unwrap().0.clone(),
                ))
            };
        if !self.persist_encoded_chunk(
            sorted.len(),
            reserved,
            sort_bounds,
            encoded.take().unwrap(),
        )? {
            if sorted.len() <= 1 {
                return Err(Error::resource("bulk load row exceeds block byte limit"));
            }
            let mid = sorted.len() / 2;
            let right = sorted.split_off(mid);
            self.persist_sorted_chunks(sorted, reserved.map(|ids| &ids[..mid]), cancel)?;
            self.persist_sorted_chunks(right, reserved.map(|ids| &ids[mid..]), cancel)?;
        }
        Ok(())
    }

    fn persist_encoded_chunk(
        &mut self,
        rows: usize,
        reserved: Option<&[u64]>,
        sort_bounds: Option<(Vec<u8>, Vec<u8>)>,
        encoded: EncodedChunk,
    ) -> Result<bool> {
        let EncodedChunk {
            mut columns,
            references,
            column_statistics,
            statistics_bytes,
            payload_bytes,
        } = encoded;
        let total_blocks = checked_add(
            checked_add(self.existing_blocks.len(), self.staged.len())?,
            self.group.as_ref().map_or(0, |g| g.blocks.len()),
        )?;
        if total_blocks >= self.limits.max_blocks {
            return Err(Error::resource("bulk load block limit exceeded"));
        }
        let row_count = rows as u64;
        if self.primary_columns.is_empty() {
            self.metadata.charge(checked_mul(rows, 1024)?)?;
        }
        let blocks = if row_count >= 4096 && reserved.is_none() && self.ids.is_some() {
            (self.limits.max_blocks - total_blocks).min(16) as u64
        } else {
            1
        };
        let mut single = BulkIds::default();
        let ids = self.ids.as_mut().unwrap_or(&mut single);
        let block_id = *ids
            .blocks
            .take(self.tx.borrow(), ColumnIdKind::Block, 1, blocks)?
            .start();
        if block_id == 0 || !self.used_block_ids.insert(block_id) {
            return Err(storage("reserved duplicate or zero column block ID"));
        }
        let (min_row_id, max_row_id, row_id_cells): (_, _, Vec<Cell>) = if let Some(ids) = reserved
        {
            (
                ids[0],
                ids[ids.len() - 1],
                ids.iter().copied().map(Cell::UInt).collect(),
            )
        } else {
            let row_ids = ids
                .rows
                .take(self.tx.borrow(), ColumnIdKind::Row, row_count, blocks)?;
            (
                *row_ids.start(),
                *row_ids.end(),
                row_ids.map(Cell::UInt).collect(),
            )
        };
        let begin_seq_cells = vec![Cell::UInt(self.expected_commit_seq); rows];
        let mut hidden_cols = Vec::with_capacity(2);
        let mut hidden_refs = Vec::with_capacity(2);
        let mut hidden_stats = Vec::with_capacity(2);
        let mut total_encoded_bytes = checked_add(payload_bytes, statistics_bytes)?;
        for (col_id, values) in [
            (format::ROW_ID_COLUMN, row_id_cells),
            (format::BEGIN_SEQ_COLUMN, begin_seq_cells),
        ] {
            let enc = format::encode_cold_column(
                &Kind::Uint64,
                self.catalog_schema.version,
                &values,
                false,
                catalog::ENABLE_MCOL_LZ4_WRITE,
            )?;
            let stats = format::encode_stats(&enc.stats)?;
            total_encoded_bytes = checked_add(total_encoded_bytes, stats.len())?;
            total_encoded_bytes = checked_add(total_encoded_bytes, enc.bytes.len())?;
            if total_encoded_bytes > self.limits.max_block_bytes {
                return Ok(false);
            }
            hidden_stats.push(catalog::ColumnStatistics {
                column_id: col_id,
                schema_version: self.catalog_schema.version,
                payload: stats,
            });
            hidden_refs.push(catalog::ColumnRef {
                column_id: col_id,
                bytes: enc.bytes.len() as u64,
                checksum: crc32fast::hash(&enc.bytes),
            });
            hidden_cols.push((col_id, enc.bytes));
        }
        let mut all_columns = hidden_cols;
        all_columns.append(&mut columns);
        let mut all_refs = hidden_refs;
        all_refs.extend(references);
        let mut all_stats = hidden_stats;
        all_stats.extend(column_statistics);
        let all_payload_bytes = all_columns
            .iter()
            .try_fold(0usize, |sum, (_, bytes)| checked_add(sum, bytes.len()))?;
        let all_stats_bytes = total_encoded_bytes - all_payload_bytes;
        let object_budget = self
            .limits
            .max_block_bytes
            .checked_sub(all_stats_bytes)
            .ok_or_else(|| Error::resource("bulk load object byte budget exceeded"))?;
        let indexed = !self.primary_columns.is_empty();
        let (min_sort_key, max_sort_key) = if self.primary_columns == [format::ROW_ID_COLUMN] {
            (
                Some(format::sort_key_field(
                    &Kind::Uint64,
                    &Cell::UInt(min_row_id),
                )?),
                Some(format::sort_key_field(
                    &Kind::Uint64,
                    &Cell::UInt(max_row_id),
                )?),
            )
        } else {
            sort_bounds.map_or((None, None), |(low, high)| (Some(low), Some(high)))
        };
        let encoded_bytes = all_refs
            .iter()
            .try_fold(0u64, |sum, r| sum.checked_add(r.bytes))
            .ok_or_else(|| Error::resource("bulk load block size overflow"))?;
        let meta = catalog::BlockMeta {
            block_id,
            schema_version: self.catalog_schema.version,
            rows: u32::try_from(rows).map_err(storage)?,
            encoded_bytes,
            block_indexed: indexed,
            primary_columns: self.primary_columns.clone(),
            min_row_id: indexed.then_some(min_row_id),
            max_row_id: indexed.then_some(max_row_id),
            min_sort_key,
            max_sort_key,
            coverage_token: None,
            statistics: None,
            filter: None,
            column_statistics: all_stats,
            columns: all_refs,
        };
        catalog::validate_block_meta(&meta, &self.catalog_schema).map_err(storage)?;

        let block = EncodedBlock {
            meta,
            columns: all_columns,
            cold_row_start: (!indexed).then_some(min_row_id),
        };
        let large = rows >= BLOCK_MAX_ROWS / 2;
        if large && self.group.is_some() {
            // Bound the queue by owned capacities, including per-column
            // space for the object headers, directory, ranges and input refs.
            let mut charge = checked_add(128, block_meta_memory_bytes(&block.meta)?)?;
            charge = checked_add(charge, checked_mul(block.columns.capacity(), 256)?)?;
            for (_, bytes) in &block.columns {
                charge = checked_add(charge, bytes.capacity())?;
            }
            let window = self.limits.max_block_bytes.min(2 * 1024 * 1024);
            if self
                .group
                .as_ref()
                .is_some_and(|g| g.charge.saturating_add(charge) > window)
            {
                self.flush_group()?;
            }
            if charge <= window && self.metadata.limit.saturating_sub(self.metadata.used) >= charge
            {
                self.metadata.charge(charge)?;
                let group = self.group.as_mut().unwrap();
                group.charge += charge;
                group.statistics += all_stats_bytes;
                group.blocks.push(block);
                if group.blocks.len() == BLOCKS_PER_OBJECT {
                    self.flush_group()?;
                }
                return Ok(true);
            }
        }
        self.flush_group()?;
        self.write_object(vec![block], object_budget, large)
    }

    fn flush_group(&mut self) -> Result<()> {
        let Some(g) = self.group.as_mut() else {
            return Ok(());
        };
        if g.blocks.is_empty() {
            return Ok(());
        }
        let group = std::mem::take(g);
        let budget = self
            .limits
            .max_block_bytes
            .checked_sub(group.statistics)
            .ok_or_else(|| Error::resource("bulk object statistics exceed budget"))?;
        let result = self.write_object(group.blocks, budget, true);
        self.metadata.used -= group.charge;
        if !result? {
            return Err(Error::resource("grouped object exceeds budget"));
        }
        Ok(())
    }

    // False requests a smaller chunk before staging any locations.
    fn write_object(
        &mut self,
        blocks: Vec<EncodedBlock>,
        object_budget: usize,
        large: bool,
    ) -> Result<bool> {
        let object_id = blocks[0].meta.block_id;
        let inputs: Vec<_> = blocks
            .iter()
            .flat_map(|b| {
                b.columns
                    .iter()
                    .map(|(id, bytes)| (b.meta.block_id, *id, bytes.as_slice()))
            })
            .collect();
        let lease = self
            .tx
            .borrow()
            .column_read_snapshot()
            .pending_column_seal(object_id);
        let objects = ColumnObjects::open(&self.objects.root).map_err(storage)?;

        let retain = if large && self.ids.is_some() {
            MAX_PENDING_LINKS - 1
        } else {
            0
        };
        self.objects.wait_for_links(retain).map_err(storage)?;
        // An ordinary ID is never reused. Take ownership only after exclusive
        // creation so a collision cannot put someone else's file in cleanup.
        let reserved_file = if self.ids.is_some() {
            Some(objects.create_reserved(object_id).map_err(storage)?)
        } else {
            let path = self.objects.root.join(format!("{object_id:016x}.mobj"));
            if path.try_exists().map_err(storage)? {
                return Err(storage("reserved column object ID already exists"));
            }
            None
        };
        self.objects.track(object_id, lease);
        // Always persist MOBJ v2 for block-indexed Format 86 blocks, even when
        // The same transaction publishes the current column format.
        let pending = large.then_some(&mut self.objects.pending);
        let persisted =
            objects.link_unpublished(object_id, &inputs, object_budget, pending, reserved_file);
        #[cfg(test)]
        let persisted = if persisted.is_ok()
            && FAIL_BULK_LOAD_AFTER_OBJECT_WRITE.with(|armed| armed.replace(false))
        {
            self.objects.wait_for_links(0).map_err(storage)?;
            Err(io::Error::other("injected error after object link"))
        } else {
            persisted
        };
        let ranges = match persisted {
            Ok(ranges) => ranges,
            Err(error) if error.kind() == io::ErrorKind::InvalidInput => {
                self.objects.discard_last().map_err(storage)?;
                return Ok(false);
            }
            Err(error) => return Err(storage(error)),
        };
        if ranges.len() != inputs.len() {
            return Err(storage("bulk load object range count mismatch"));
        }
        let mut ranges = ranges.into_iter();
        for EncodedBlock {
            meta,
            columns: all_columns,
            cold_row_start,
        } in blocks
        {
            let block_id = meta.block_id;
            let mut locations = Vec::with_capacity(all_columns.len());
            let mut range_by_col = std::collections::BTreeMap::new();
            for (range, (id, bytes)) in ranges.by_ref().take(all_columns.len()).zip(&all_columns) {
                if range.object_id != object_id
                    || range.block_id != block_id
                    || range.column_id != *id
                    || range.len != bytes.len() as u64
                    || range.checksum != crc32fast::hash(bytes)
                {
                    return Err(storage("bulk load object range identity mismatch"));
                }
                let encoded_loc = catalog::encode_object_location(&catalog::ObjectLocation {
                    object_id: range.object_id,
                    block_id: range.block_id,
                    column_id: range.column_id,
                    offset: range.offset,
                    len: range.len,
                    checksum: range.checksum,
                    directory_index: range.directory_index,
                })
                .map_err(storage)?;
                range_by_col.insert(*id, range);
                locations.push((*id, encoded_loc));
            }
            let mut pk_ranges = Vec::with_capacity(self.primary_columns.len());
            for &col_id in &self.primary_columns {
                let range = range_by_col
                    .remove(&col_id)
                    .ok_or_else(|| storage("missing primary key object range"))?;
                pk_ranges.push(range);
            }
            self.charge_staged_block(&meta, &locations, &pk_ranges)?;
            self.total_rows = self
                .total_rows
                .checked_add(u64::from(meta.rows))
                .ok_or_else(|| Error::resource("bulk load row count overflow"))?;
            self.staged.push(StagedBlock {
                meta,
                locations,
                pk_ranges,
                cold_row_start,
            });
        }
        Ok(true)
    }

    fn try_encode_chunk(&self, sorted: &[(Vec<u8>, Row)]) -> Result<Option<EncodedChunk>> {
        let mut columns = Vec::with_capacity(self.catalog_schema.columns.len());
        let mut references = Vec::with_capacity(self.catalog_schema.columns.len());
        let mut column_statistics = Vec::with_capacity(self.catalog_schema.columns.len());
        let mut payload_bytes = 0usize;
        let mut statistics_bytes = 0usize;
        // A block must fit the reader's decoded-column budget as well as the
        // object budget. Decoded columns stay live while the output batch is
        // charged, so both have to fit together.
        let read_budget = self.limits.max_block_bytes.min(crate::types::MAX_SCAN);
        let stored_cols = checked_add(self.catalog_schema.columns.len(), 2)?;
        let siblings = if sorted.len() >= BLOCK_MAX_ROWS / 2 {
            BLOCKS_PER_OBJECT
        } else {
            1
        };
        // The reader subtracts the object directory once, then charges it again
        // inside every column together with the published location record.
        let directory = checked_add(checked_mul(checked_mul(stored_cols, siblings)?, 40)?, 64)?;
        let column_overhead = checked_add(SCAN_LOCATION_OVERHEAD, directory)?;
        let hidden_cost = checked_mul(
            sorted.len(),
            checked_mul(2, checked_add(std::mem::size_of::<Cell>(), 24)?)?,
        )?;
        let identity = checked_mul(
            sorted.len(),
            std::mem::size_of::<super::super::column_engine_read::BaseVersion>()
                + 2 * std::mem::size_of::<u32>()
                + std::mem::size_of::<super::super::column_engine_read::RowIdentity>(),
        )?;
        let mut decoded_cost = checked_add(hidden_cost, checked_add(identity, 128)?)?;
        decoded_cost = checked_add(decoded_cost, checked_mul(stored_cols, column_overhead)?)?;
        let scan_budget = read_budget.saturating_sub(directory);
        let mut output_body = checked_mul(
            sorted.len(),
            2 * std::mem::size_of::<super::super::column_engine_read::RowIdentity>(),
        )?;
        for (i, col) in self.catalog_schema.columns.iter().enumerate() {
            let mut values = Vec::with_capacity(sorted.len());
            for (_, row) in sorted {
                let cell = &row[i];
                if !col.field.nullable && matches!(cell, Cell::Null) {
                    return Err(crate::types::bad("NULL in non-nullable column"));
                }
                values.push(cell);
            }
            let include_bloom = self.primary_columns.contains(&col.id);
            let encoded = format::encode_cold_column(
                &col.field.kind,
                self.catalog_schema.version,
                &values,
                include_bloom,
                catalog::ENABLE_MCOL_LZ4_WRITE,
            )?;
            if encoded.bytes.len() < 32 {
                return Err(storage("invalid encoded bulk column header"));
            }
            let uncompressed =
                u32::from_le_bytes(encoded.bytes[24..28].try_into().unwrap()) as usize;
            let cost = checked_add(
                checked_mul(sorted.len(), std::mem::size_of::<Cell>())?,
                checked_add(checked_mul(uncompressed, 2)?, encoded.bytes.len())?,
            )?;
            decoded_cost = checked_add(decoded_cost, cost)?;
            let mut payloads = 0usize;
            for cell in &values {
                payloads = checked_add(payloads, scan_cell_payload(cell)?)?;
            }
            output_body = checked_add(
                output_body,
                checked_add(
                    checked_mul(sorted.len(), std::mem::size_of::<Cell>())?,
                    payloads,
                )?,
            )?;
            let output = checked_mul(2, output_body)?;
            if decoded_cost.saturating_add(output) > scan_budget {
                return Ok(None);
            }
            let stats = format::encode_stats(&encoded.stats)?;
            statistics_bytes = checked_add(statistics_bytes, stats.len())?;
            payload_bytes = checked_add(payload_bytes, encoded.bytes.len())?;
            if checked_add(payload_bytes, statistics_bytes)? > self.limits.max_block_bytes {
                return Ok(None);
            }
            column_statistics.push(catalog::ColumnStatistics {
                column_id: col.id,
                schema_version: self.catalog_schema.version,
                payload: stats,
            });
            references.push(catalog::ColumnRef {
                column_id: col.id,
                bytes: encoded.bytes.len() as u64,
                checksum: crc32fast::hash(&encoded.bytes),
            });
            columns.push((col.id, encoded.bytes));
        }
        Ok(Some(EncodedChunk {
            columns,
            references,
            column_statistics,
            statistics_bytes,
            payload_bytes,
        }))
    }

    fn charge_staged_block(
        &mut self,
        meta: &catalog::BlockMeta,
        locations: &[(u32, Vec<u8>)],
        pk_ranges: &[ObjectRange],
    ) -> Result<()> {
        let next_gen = self
            .expected_generation
            .checked_add(1)
            .ok_or_else(|| storage("layout generation exhausted"))?;
        let mut cost = std::mem::size_of::<StagedBlock>();
        cost = checked_add(cost, std::mem::size_of::<crate::rocks::PendingSeal>())?;
        cost = checked_add(cost, block_meta_memory_bytes(meta)?)?;
        cost = checked_add(
            cost,
            checked_mul(pk_ranges.len(), std::mem::size_of::<ObjectRange>())?,
        )?;
        let block_key_len =
            format::block_key(self.tenant, self.table, next_gen, meta.block_id).len();
        let encoded_meta_len = catalog::encoded_block_bytes(meta).map_err(storage)?;
        cost = checked_add(
            cost,
            checked_add(
                block_key_len,
                checked_add(encoded_meta_len, ENTRY_OVERHEAD)?,
            )?,
        )?;
        // object_block_key(tenant, table, block_id) = table_prefix(18) + 1 + 8 = 27 bytes + 1 byte val
        cost = checked_add(cost, checked_add(28, ENTRY_OVERHEAD)?)?;
        for (col_id, loc_bytes) in locations {
            let col_key_len =
                format::column_key(self.tenant, self.table, meta.block_id, *col_id).len();
            // In-memory location copy + serialized RocksDB KV entry + framing.
            let mem_loc = checked_add(std::mem::size_of::<(u32, Vec<u8>)>(), loc_bytes.len())?;
            let tx_loc = checked_add(col_key_len, checked_add(loc_bytes.len(), ENTRY_OVERHEAD)?)?;
            cost = checked_add(cost, checked_add(mem_loc, tx_loc)?)?;
        }
        self.metadata.charge(cost)
    }

    pub(crate) fn abort(mut self) -> Result<()> {
        self.objects.cleanup().map_err(storage)
    }
}

impl<'a> BulkLoader<&'a WriteTransaction> {
    /// Construct the loader against a newly created, still-private SQL table.
    /// Its transaction and unpublished objects stay with the RESTORE owner.
    pub(crate) fn begin_restore(
        tx: &'a WriteTransaction,
        tenant: u64,
        table: u64,
        primary_index: u64,
        schema: Schema,
        limits: BulkLoadLimits,
    ) -> Result<Self> {
        if limits.max_block_rows == 0
            || limits.max_block_rows > u32::MAX as usize
            || limits.max_block_bytes == 0
            || limits.max_blocks == 0
            || limits.max_metadata_bytes == 0
        {
            return Err(Error::resource("invalid bulk load limits"));
        }
        if table == 0
            || primary_index == 0
            || schema.id != Some(table)
            || crate::storage::column_primary_index(&schema)? != primary_index
            || !tx.is_new_column_table(tenant, table)
        {
            return Err(storage("invalid private column table identity for restore"));
        }
        catalog::validate_private_new_table(tx, tenant, table, &schema).map_err(storage)?;
        let catalog_schema =
            catalog::SchemaVersion::new(1, schema.fields.clone(), schema.indexes.clone())
                .map_err(storage)?;
        let mut primary_columns = Vec::with_capacity(schema.primary.len());
        let mut primary_kinds = Vec::with_capacity(schema.primary.len());
        for &position in &schema.primary {
            let column = catalog_schema
                .columns
                .get(position)
                .ok_or_else(|| storage("invalid primary key column position"))?;
            primary_columns.push(column.id);
            primary_kinds.push(column.field.kind.clone());
        }
        let expected_commit_seq = mvcc::Publisher::current_watermark_in(tx)
            .map_err(storage)?
            .checked_add(1)
            .ok_or_else(|| storage("column commit sequence exhausted"))?;
        let expected_mvcc_generation =
            mvcc::Publisher::current_generation_in(tx, table).map_err(storage)?;
        if expected_mvcc_generation != 0 {
            return Err(storage("private column table has existing MVCC generation"));
        }
        let mut metadata = MetadataBudget::new(limits.max_metadata_bytes);
        metadata.charge(FIXED_TX_METADATA_BYTES)?;
        let root = tx
            .column_read_snapshot()
            .create_column_object_root()
            .map_err(storage)?
            .to_path_buf();
        Ok(Self {
            tx,
            tenant,
            table,
            primary_index,
            primary_positions: schema.primary.clone(),
            schema,
            catalog_schema,
            primary_columns,
            primary_kinds,
            expected_generation: 0,
            expected_mvcc_generation,
            expected_commit_seq,
            limits,
            metadata,
            existing_blocks: Vec::new(),
            used_block_ids: BTreeSet::new(),
            ids: None,
            has_existing_index_entries: false,
            group: None,
            staged: Vec::new(),
            objects: UnpublishedObjects::new(root),
            total_rows: 0,
        })
    }

    pub(crate) fn begin_private_copy(
        tx: &'a WriteTransaction,
        tenant: u64,
        table: u64,
        schema: Schema,
        limits: BulkLoadLimits,
    ) -> Result<Self> {
        let mut loader = Self::begin_restore(tx, tenant, table, u64::MAX, schema, limits)?;
        if !loader.primary_positions.is_empty()
            || loader
                .schema
                .fields
                .iter()
                .any(|field| field.kind != Kind::Int32)
        {
            return Err(storage("invalid private INT copy layout"));
        }
        loader.primary_columns = vec![format::ROW_ID_COLUMN];
        loader.primary_kinds = vec![Kind::Uint64];
        loader.ids = Some(BulkIds::default());
        loader.group = Some(ObjectGroup::default());
        Ok(loader)
    }

    pub(crate) fn flush_int32_vectors(
        &mut self,
        values: &[Vec<i64>],
        validity: &[Vec<u8>],
        cancel: &AtomicBool,
    ) -> Result<()> {
        check_cancel(cancel)?;
        let rows = values.first().map_or(0, Vec::len);
        if rows == 0
            || rows > self.limits.max_block_rows
            || values.len() != self.catalog_schema.columns.len()
            || values.len() != validity.len()
            || values.iter().any(|column| column.len() != rows)
        {
            return Err(storage("invalid private INT copy vectors"));
        }
        let mut chunk = EncodedChunk::default();
        for ((values, validity), col) in values
            .iter()
            .zip(validity)
            .zip(&self.catalog_schema.columns)
        {
            let enc = format::encode_int32_vector(
                self.catalog_schema.version,
                values,
                validity,
                col.field.nullable,
                catalog::ENABLE_MCOL_LZ4_WRITE,
            )?;
            let stats = format::encode_stats(&enc.stats)?;
            chunk.statistics_bytes = checked_add(chunk.statistics_bytes, stats.len())?;
            chunk.payload_bytes = checked_add(chunk.payload_bytes, enc.bytes.len())?;
            chunk.column_statistics.push(catalog::ColumnStatistics {
                column_id: col.id,
                schema_version: self.catalog_schema.version,
                payload: stats,
            });
            chunk.references.push(catalog::ColumnRef {
                column_id: col.id,
                bytes: enc.bytes.len() as u64,
                checksum: crc32fast::hash(&enc.bytes),
            });
            chunk.columns.push((col.id, enc.bytes));
        }
        if !self.persist_encoded_chunk(rows, None, None, chunk)? {
            return Err(Error::resource("private INT copy block exceeds byte limit"));
        }
        Ok(())
    }

    pub(crate) fn finish_private_copy(mut self, cancel: &AtomicBool) -> Result<BulkCommit> {
        check_cancel(cancel)?;
        self.flush_group()?;
        self.objects.sync_links()?;
        check_cancel(cancel)?;
        Ok(self.into_commit().1)
    }

    /// A no-primary-key batch keeps input order even when it splits into blocks.
    pub(crate) fn flush_restore_hidden_batch(
        &mut self,
        rows: Vec<Row>,
        cancel: &AtomicBool,
    ) -> Result<impl Iterator<Item = u64> + '_> {
        if !self.primary_positions.is_empty() {
            return Err(storage("expected a restore batch without a primary key"));
        }
        let first = self.staged.len();
        self.flush_batch(rows, cancel)?;
        Ok(self.staged[first..].iter().flat_map(|block| {
            block
                .cold_row_start
                .into_iter()
                .flat_map(|start| (0..u64::from(block.meta.rows)).map(move |offset| start + offset))
        }))
    }

    /// Stage directory updates into the SQL writer without committing it.
    /// Keep the returned guard until the single encompassing commit resolves.
    pub(crate) fn stage_restore(mut self, cancel: &AtomicBool) -> Result<StagedRestoreBlocks> {
        check_cancel(cancel)?;
        self.objects.sync_links()?;
        #[cfg(feature = "restore-crash-test")]
        if !self.objects.ids.is_empty() {
            super::mvcc::restore_crash_checkpoint("after_object_sync");
        }
        let blocks = self.staged.len();
        let mut object_bytes = 0usize;
        for id in &self.objects.ids {
            let path = self.objects.root.join(format!("{id:016x}.mobj"));
            let len = usize::try_from(fs::metadata(path).map_err(storage)?.len())
                .map_err(|_| Error::resource("restore object size overflow"))?;
            object_bytes = object_bytes
                .checked_add(len)
                .ok_or_else(|| Error::resource("restore object size overflow"))?;
        }
        let generation = if self.staged.is_empty() {
            None
        } else {
            for block in &self.staged {
                check_cancel(cancel)?;
                if let Some(start) = block.cold_row_start {
                    super::stage_restored_cold_rows(
                        self.tx,
                        self.tenant,
                        self.table,
                        self.primary_index,
                        block.meta.block_id,
                        start,
                        block.meta.rows,
                        self.expected_commit_seq,
                        cancel,
                    )?;
                }
            }
            stage_block_locations(self.tx, self.tenant, self.table, &self.staged)
                .map_err(storage)?;
            check_cancel(cancel)?;
            let blocks = self
                .staged
                .drain(..)
                .map(|block| block.meta)
                .collect::<Vec<_>>();
            catalog::publish(
                self.tx,
                self.tenant,
                self.table,
                0,
                &self.catalog_schema,
                &blocks,
            )
            .map_err(storage)?;
            check_cancel(cancel)?;
            Some(mvcc::Generation {
                scope: self.table,
                expected: self.expected_mvcc_generation,
                next: 1,
            })
        };
        Ok(StagedRestoreBlocks {
            generation,
            expected_seq: self.expected_commit_seq,
            metadata_bytes: self.metadata.used,
            blocks,
            object_bytes,
            objects: self.objects,
        })
    }
}

pub(crate) struct StagedRestoreBlocks {
    pub(crate) generation: Option<mvcc::Generation>,
    pub(crate) expected_seq: u64,
    pub(crate) metadata_bytes: usize,
    pub(crate) blocks: usize,
    pub(crate) object_bytes: usize,
    objects: UnpublishedObjects,
}

impl StagedRestoreBlocks {
    pub(crate) fn finish(mut self, outcome: &mvcc::CommitOutcome) -> io::Result<()> {
        match outcome {
            mvcc::CommitOutcome::Committed(_) | mvcc::CommitOutcome::Unknown(_) => {
                self.objects.disarm();
                Ok(())
            }
            mvcc::CommitOutcome::Rejected(_) => self.objects.cleanup(),
        }
    }
}

/// Detach the object guard from a borrowed writer before moving the
/// transaction into the publisher. No directory entry is visible yet.
pub(crate) struct BulkCommit {
    tenant: u64,
    table: u64,
    catalog_schema: catalog::SchemaVersion,
    expected_generation: u64,
    expected_mvcc_generation: u64,
    expected_commit_seq: u64,
    existing_blocks: Vec<catalog::BlockMeta>,
    staged: Vec<StagedBlock>,
    objects: UnpublishedObjects,
    total_rows: u64,
}

impl<T> BulkLoader<T> {
    pub(crate) fn into_commit(self) -> (T, BulkCommit) {
        (
            self.tx,
            BulkCommit {
                tenant: self.tenant,
                table: self.table,
                catalog_schema: self.catalog_schema,
                expected_generation: self.expected_generation,
                expected_mvcc_generation: self.expected_mvcc_generation,
                expected_commit_seq: self.expected_commit_seq,
                existing_blocks: self.existing_blocks,
                staged: self.staged,
                objects: self.objects,
                total_rows: self.total_rows,
            },
        )
    }
}

impl BulkLoader<WriteTransaction> {
    pub(crate) fn writer(&self) -> &WriteTransaction {
        &self.tx
    }

    pub(crate) fn group_integer_inserts(&mut self) {
        if !self.primary_positions.is_empty()
            && self.schema.fields.iter().all(|f| f.kind.is_integer())
        {
            self.group.get_or_insert_default();
        }
    }

    pub(crate) fn commit(mut self, cancel: &AtomicBool) -> Result<u64> {
        check_cancel(cancel)?;
        self.flush_group()?;
        let (tx, commit) = self.into_commit();
        commit.publish(tx, cancel, |_, _| Ok(()), || {})
    }
}

impl BulkCommit {
    pub(crate) fn identity(&self) -> (u64, u64) {
        (self.tenant, self.table)
    }

    pub(crate) fn rows(&self) -> u64 {
        self.total_rows
    }

    fn read_private_column(
        &self,
        objects: &ColumnObjects,
        block: &StagedBlock,
        id: u32,
        kind: &Kind,
    ) -> Result<Vec<Cell>> {
        let (_, location) = block
            .locations
            .iter()
            .find(|(col, _)| *col == id)
            .ok_or_else(|| storage("missing private copy column"))?;
        let reference = block
            .meta
            .columns
            .iter()
            .find(|reference| reference.column_id == id)
            .ok_or_else(|| storage("missing private copy column reference"))?;
        let location = catalog::object_location(location, block.meta.block_id, reference)
            .map_err(storage)?
            .ok_or_else(|| storage("missing private copy column object"))?;
        let range = ObjectRange {
            object_id: location.object_id,
            block_id: location.block_id,
            column_id: location.column_id,
            offset: location.offset,
            len: location.len,
            checksum: location.checksum,
            directory_index: location.directory_index,
        };
        let bytes = objects.read(&range, BLOCK_MAX_BYTES).map_err(storage)?;
        let values = format::decode_column_bounded(
            kind,
            block.meta.schema_version,
            &bytes,
            BLOCK_MAX_BYTES,
        )?;
        if values.len() != block.meta.rows as usize {
            return Err(storage("private copy column row count mismatch"));
        }
        Ok(values)
    }

    pub(crate) fn for_each_private_row(
        &self,
        projection: Option<&[bool]>,
        cancel: &AtomicBool,
        mut visit: impl FnMut(u64, &mut Row) -> Result<bool>,
    ) -> Result<()> {
        let objects = ColumnObjects::open(&self.objects.root).map_err(storage)?;
        for block in &self.staged {
            check_cancel(cancel)?;
            let ids =
                self.read_private_column(&objects, block, format::ROW_ID_COLUMN, &Kind::Uint64)?;
            let mut columns = Vec::with_capacity(self.catalog_schema.columns.len());
            for (i, col) in self.catalog_schema.columns.iter().enumerate() {
                columns.push(if projection.is_none_or(|mask| mask[i]) {
                    Some(
                        self.read_private_column(&objects, block, col.id, &col.field.kind)?
                            .into_iter(),
                    )
                } else {
                    None
                });
            }
            let mut row = Vec::with_capacity(columns.len());
            for id in ids {
                check_cancel(cancel)?;
                let Cell::UInt(id) = id else {
                    return Err(storage("invalid private copy row identity"));
                };
                row.clear();
                row.extend(columns.iter_mut().map(|values| {
                    values
                        .as_mut()
                        .and_then(Iterator::next)
                        .unwrap_or(Cell::Null)
                }));
                if !visit(id, &mut row)? {
                    return Ok(());
                }
            }
        }
        Ok(())
    }

    pub(crate) fn private_counts(
        &self,
        columns: &[Option<usize>],
        cancel: &AtomicBool,
    ) -> Result<Vec<i64>> {
        let mut counts = vec![0i64; columns.len()];
        for block in &self.staged {
            check_cancel(cancel)?;
            for (sum, column) in counts.iter_mut().zip(columns) {
                let rows = block.meta.rows;
                let nulls = if let Some(i) = column {
                    let id = self.catalog_schema.columns[*i].id;
                    super::block_column_stats(&block.meta, id)
                        .map_err(storage)?
                        .ok_or_else(|| storage("missing private copy column statistics"))?
                        .null_count
                } else {
                    0
                };
                *sum += i64::from(rows - nulls);
            }
        }
        Ok(counts)
    }

    pub(crate) fn publish(
        mut self,
        tx: WriteTransaction,
        cancel: &AtomicBool,
        apply: impl FnOnce(&WriteTransaction, u64) -> io::Result<()>,
        on_unknown: impl FnOnce(),
    ) -> Result<u64> {
        check_cancel(cancel)?;
        if self.staged.is_empty() {
            self.objects.disarm();
            return Ok(0);
        }
        self.objects.sync_links()?;
        check_cancel(cancel)?;
        let next_generation = self
            .expected_generation
            .checked_add(1)
            .ok_or_else(|| storage("layout generation exhausted"))?;
        let txn_id = *crate::object_ids::reserve_column_ids_in(
            &tx,
            crate::object_ids::ColumnIdKind::Transaction,
            1,
        )?
        .start();
        let tenant = self.tenant;
        let table = self.table;
        let expected_generation = self.expected_generation;
        let expected_seq = self.expected_commit_seq;
        let schema = self.catalog_schema.clone();
        let mut all_blocks = std::mem::take(&mut self.existing_blocks);
        let staged = std::mem::take(&mut self.staged);
        let generation = mvcc::Generation {
            scope: table,
            expected: self.expected_mvcc_generation,
            next: next_generation,
        };
        let outcome = mvcc::Publisher::publish_bulk_in(
            tx,
            txn_id,
            Some(generation),
            expected_seq,
            on_unknown,
            |tx, seq| {
                if seq != expected_seq {
                    return Err(io::Error::other("column bulk commit sequence conflict"));
                }
                apply(tx, seq)?;
                stage_block_locations(tx, tenant, table, &staged)?;
                all_blocks.extend(staged.into_iter().map(|b| b.meta));
                catalog::publish(tx, tenant, table, expected_generation, &schema, &all_blocks)?;
                if cancel.load(std::sync::atomic::Ordering::Acquire) {
                    return Err(io::Error::new(
                        io::ErrorKind::Interrupted,
                        "bulk publication cancelled",
                    ));
                }
                #[cfg(test)]
                if FAIL_BULK_LOAD_BEFORE_PUBLISH.with(|armed| armed.replace(false)) {
                    return Err(io::Error::other(
                        "injected column bulk load publication failure",
                    ));
                }
                #[cfg(test)]
                if let Some(path) = std::env::var_os("MORS_TEST_BULK_LOAD_BEFORE_PUBLISH") {
                    std::fs::write(path, b"ready")?;
                    loop {
                        std::thread::park();
                    }
                }
                Ok(())
            },
        );
        #[cfg(test)]
        let outcome = if FAIL_BULK_LOAD_AFTER_COMMIT.with(|armed| armed.replace(false)) {
            match outcome {
                mvcc::CommitOutcome::Committed(_) => mvcc::CommitOutcome::Unknown(
                    io::Error::other("injected lost bulk load commit acknowledgement"),
                ),
                other => other,
            }
        } else {
            outcome
        };
        match outcome {
            mvcc::CommitOutcome::Committed(_) => {
                // Keep objects on disk; release PendingSeal leases after commit.
                self.objects.disarm();
                #[cfg(test)]
                if let Some(path) = std::env::var_os("MORS_TEST_BULK_LOAD_AFTER_PUBLISH") {
                    let _ = std::fs::write(path, b"ready");
                    loop {
                        std::thread::park();
                    }
                }
                Ok(self.total_rows)
            }
            mvcc::CommitOutcome::Rejected(error) => {
                // Commit definitely did not occur: immediately remove orphan objects.
                self.objects.cleanup().map_err(storage)?;
                Err(Error::new(
                    1105,
                    "HY000",
                    format!("bulk load commit rejected: {error}"),
                ))
            }
            mvcc::CommitOutcome::Unknown(error) => {
                // NEVER delete objects when commit outcome is uncertain!
                self.objects.disarm();
                Err(storage(format!(
                    "commit outcome unknown txn_id={txn_id}: {error}"
                )))
            }
        }
    }
}

#[derive(Default)]
struct EncodedChunk {
    columns: Vec<(u32, Vec<u8>)>,
    references: Vec<catalog::ColumnRef>,
    column_statistics: Vec<catalog::ColumnStatistics>,
    statistics_bytes: usize,
    payload_bytes: usize,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::kv::{Database, ReadableDatabase};
    use crate::storage::{column_catalog as catalog, column_layout as layout, column_mvcc as mvcc};
    use crate::types::{Field, Kind, Schema};

    fn test_dir(label: &str) -> PathBuf {
        std::env::temp_dir().join(format!(
            "mors-r17b-bulk-{label}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ))
    }

    fn simple_schema() -> (Schema, catalog::SchemaVersion) {
        let fields = vec![
            Field {
                origin_name: None,
                name: "id".into(),
                kind: Kind::Int,
                nullable: false,
                default: None,
                on_update: None,
                auto_increment: false,
                sequence_slot: None,
                comment: String::new(),
                float_display: None,
            },
            Field {
                origin_name: None,
                name: "v".into(),
                kind: Kind::Varchar(32),
                nullable: false,
                default: None,
                on_update: None,
                auto_increment: false,
                sequence_slot: None,
                comment: String::new(),
                float_display: None,
            },
        ];
        let schema = Schema {
            fields: fields.clone(),
            primary: vec![0],
            primary_id: Some(7),
            id: Some(2),
            database_id: None,
            indexes: Vec::new(),
            foreign_keys: Vec::new(),
            sequence: None,
            view: false,
            created_time: None,
            comment: String::new(),
        };
        let cat = catalog::SchemaVersion::new(1, fields, Vec::new()).unwrap();
        (schema, cat)
    }

    fn count_mobj(root: &std::path::Path) -> usize {
        match fs::read_dir(root) {
            Ok(entries) => entries
                .filter_map(std::result::Result::ok)
                .filter(|e| e.file_name().to_str().is_some_and(|n| n.ends_with(".mobj")))
                .count(),
            Err(e) if e.kind() == io::ErrorKind::NotFound => 0,
            Err(e) => panic!("read_dir failed: {e}"),
        }
    }

    #[test]
    fn overlapping_composite_keys_use_inclusive_component_ranges() {
        let dir = test_dir("compound-key-ranges");
        let db = Database::builder().create(&dir).unwrap();
        let _publisher = mvcc::Publisher::open(&db).unwrap();
        let (mut schema, _) = simple_schema();
        schema.fields[1].kind = Kind::Int32;
        schema.primary.push(1);
        let cat = catalog::SchemaVersion::new(1, schema.fields.clone(), Vec::new()).unwrap();
        let tx = db.begin_write().unwrap();
        tx.open_table(crate::storage::FORMAT)
            .unwrap()
            .insert("version", crate::storage::STORAGE_FORMAT_VERSION)
            .unwrap();
        catalog::create(&tx, 1, 2, &cat).unwrap();
        catalog::activate_new_table(&tx, 1, 2).unwrap();
        tx.commit().unwrap();
        let mut loader = BulkLoader::begin(
            db.begin_write().unwrap(),
            1,
            2,
            7,
            schema,
            BulkLoadLimits::default(),
        )
        .unwrap();
        let cancel = AtomicBool::new(false);
        let row = |a, b| vec![Cell::Int(a), Cell::Int(b)];
        let batch = |x, y| vec![row(0, x), row(2, y)];
        assert_eq!(loader.flush_batch(batch(4, -3), &cancel).unwrap(), None);
        let point = |n| {
            loader
                .integer_key_ranges(&[(Vec::new(), row(1, n))], &cancel)
                .unwrap()
        };
        let mut block = loader.staged[0].meta.clone();
        for n in [-4, 5] {
            assert!(point(n).disjoint(&block).unwrap());
        }
        for n in [-3, 0, 4] {
            assert!(!point(n).disjoint(&block).unwrap());
        }
        block.column_statistics.clear();
        assert!(!point(5).disjoint(&block).unwrap());
        assert_eq!(loader.flush_batch(batch(9, 5), &cancel).unwrap(), None);
        assert_eq!(loader.flush_batch(batch(-4, -7), &cancel).unwrap(), None);
        for dup in [row(0, 4), row(2, -3), row(0, 9)] {
            assert_eq!(
                loader
                    .flush_batch(vec![row(1, 6), dup.clone()], &cancel)
                    .unwrap(),
                Some(dup)
            );
        }
        loader.abort().unwrap();
        drop(db);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn metadata_budget_checks_limits_and_overflow() {
        let mut budget = MetadataBudget::new(1024);
        budget.charge(512).unwrap();
        budget.charge(512).unwrap();
        let exceeded = budget.charge(1).unwrap_err();
        assert_eq!(exceeded.code, 1037);
        assert!(exceeded.message.contains("byte limit exceeded"));
        let mut max_budget = MetadataBudget::new(usize::MAX);
        max_budget.charge(usize::MAX - 4).unwrap();
        let overflow = max_budget.charge(8).unwrap_err();
        assert_eq!(overflow.code, 1037);
        assert!(overflow.message.contains("overflow"));
        assert_eq!(checked_mul(usize::MAX, 2).unwrap_err().code, 1037);
    }

    #[test]
    fn unpublished_cleanup_reports_removal_failure() {
        let root = test_dir("cleanup-error");
        fs::create_dir_all(root.join("0000000000000001.mobj")).unwrap();
        let mut objects = UnpublishedObjects::new(root.clone());
        objects.ids.push(1);
        assert!(objects.cleanup().is_err());
        assert!(root.join("0000000000000001.mobj").is_dir());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn private_restore_blocks_commit_together_and_rejected_files_are_removed() {
        let dir = test_dir("restore-staging");
        let db = Database::builder().create(&dir).unwrap();
        let publisher = mvcc::Publisher::open(&db).unwrap();
        let (schema, cat) = simple_schema();
        let cancel = AtomicBool::new(false);
        for table in [2, 3] {
            let tx = db.begin_write().unwrap();
            tx.open_table(crate::storage::FORMAT)
                .unwrap()
                .insert("version", crate::storage::STORAGE_FORMAT_VERSION)
                .unwrap();
            catalog::create(&tx, 1, table, &cat).unwrap();
            catalog::activate_new_table(&tx, 1, table).unwrap();
            tx.record_new_column_table(1, table);
            let object_root = tx
                .column_read_snapshot()
                .create_column_object_root()
                .unwrap()
                .to_path_buf();
            let mut target_schema = schema.clone();
            target_schema.id = Some(table);
            let mut loader = BulkLoader::begin_restore(
                &tx,
                1,
                table,
                7,
                target_schema,
                BulkLoadLimits::default(),
            )
            .unwrap();
            assert!(
                loader
                    .flush_batch(vec![vec![Cell::Int(10), Cell::Text("a".into())]], &cancel)
                    .unwrap()
                    .is_none()
            );
            let staged = loader.stage_restore(&cancel).unwrap();
            let generation = staged.generation;
            let expected_seq = if table == 2 { 1 } else { 3 };
            let outcome = mvcc::Publisher::publish_restore_in(
                tx,
                table + 100,
                generation.as_slice(),
                expected_seq,
                |_, _| Ok(()),
                || {},
            );
            if table == 2 {
                assert!(matches!(outcome, mvcc::CommitOutcome::Committed(1)));
            } else {
                assert!(matches!(outcome, mvcc::CommitOutcome::Rejected(_)));
            }
            staged.finish(&outcome).unwrap();
            assert_eq!(count_mobj(&object_root), 1);
        }
        let view = publisher.read_view().unwrap();
        let key = format::sort_key(&[Kind::Int], &[Cell::Int(10)]).unwrap();
        assert!(
            layout::lookup(&view, 1, 2, 7, &key, 100, crate::types::MAX_SCAN)
                .unwrap()
                .is_some()
        );
        assert!(!catalog::has_catalog(view.snapshot(), 1, 3).unwrap());
        drop(view);
        drop(db);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn private_restore_unknown_retains_object_and_resolves_after_reopen() {
        let dir = test_dir("restore-unknown");
        let db = Database::builder().create(&dir).unwrap();
        let publisher = mvcc::Publisher::open(&db).unwrap();
        let (schema, cat) = simple_schema();
        let tx = db.begin_write().unwrap();
        tx.open_table(crate::storage::FORMAT)
            .unwrap()
            .insert("version", crate::storage::STORAGE_FORMAT_VERSION)
            .unwrap();
        catalog::create(&tx, 1, 2, &cat).unwrap();
        catalog::activate_new_table(&tx, 1, 2).unwrap();
        tx.record_new_column_table(1, 2);
        let root = tx
            .column_read_snapshot()
            .create_column_object_root()
            .unwrap()
            .to_path_buf();
        let cancel = AtomicBool::new(false);
        let mut loader =
            BulkLoader::begin_restore(&tx, 1, 2, 7, schema, BulkLoadLimits::default()).unwrap();
        assert!(
            loader
                .flush_batch(vec![vec![Cell::Int(10), Cell::Text("a".into())]], &cancel)
                .unwrap()
                .is_none()
        );
        let staged = loader.stage_restore(&cancel).unwrap();
        let generation = staged.generation;
        let fenced = std::cell::Cell::new(false);
        crate::rocks::FAIL_SQL_AFTER_NATIVE_COMMIT.with(|armed| armed.set(true));
        let outcome = mvcc::Publisher::publish_restore_in(
            tx,
            101,
            generation.as_slice(),
            1,
            |_, _| Ok(()),
            || fenced.set(true),
        );
        assert!(matches!(outcome, mvcc::CommitOutcome::Unknown(_)));
        assert!(fenced.get());
        staged.finish(&outcome).unwrap();
        assert_eq!(count_mobj(&root), 1);
        assert!(publisher.read_view().is_err());
        drop(db);

        let db = Database::builder().open(&dir).unwrap();
        let publisher = mvcc::Publisher::open(&db).unwrap();
        assert_eq!(publisher.resolve(101).unwrap(), Some(1));
        let view = publisher.read_view().unwrap();
        let key = format::sort_key(&[Kind::Int], &[Cell::Int(10)]).unwrap();
        assert!(
            layout::lookup(&view, 1, 2, 7, &key, 100, crate::types::MAX_SCAN)
                .unwrap()
                .is_some()
        );
        drop(view);
        drop(db);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn private_restore_two_tables_publish_as_one_transaction() {
        let dir = test_dir("restore-two-tables");
        let db = Database::builder().create(&dir).unwrap();
        let publisher = mvcc::Publisher::open(&db).unwrap();
        let (schema, cat) = simple_schema();
        let tx = db.begin_write().unwrap();
        tx.open_table(crate::storage::FORMAT)
            .unwrap()
            .insert("version", crate::storage::STORAGE_FORMAT_VERSION)
            .unwrap();
        let cancel = AtomicBool::new(false);
        let mut staged = Vec::new();
        for table in [2, 3] {
            catalog::create(&tx, 1, table, &cat).unwrap();
            catalog::activate_new_table(&tx, 1, table).unwrap();
            tx.record_new_column_table(1, table);
            let mut table_schema = schema.clone();
            table_schema.id = Some(table);
            let mut loader = BulkLoader::begin_restore(
                &tx,
                1,
                table,
                7,
                table_schema,
                BulkLoadLimits::default(),
            )
            .unwrap();
            assert!(
                loader
                    .flush_batch(
                        vec![vec![Cell::Int(table as i64), Cell::Text("a".into())]],
                        &cancel
                    )
                    .unwrap()
                    .is_none()
            );
            staged.push(loader.stage_restore(&cancel).unwrap());
        }
        let generations = staged
            .iter()
            .filter_map(|item| item.generation)
            .collect::<Vec<_>>();
        assert_eq!(generations.len(), 2);
        let outcome = mvcc::Publisher::publish_restore_in(
            tx,
            101,
            &generations,
            1,
            |_, _| Ok(()),
            || panic!("unexpected unknown"),
        );
        assert!(matches!(outcome, mvcc::CommitOutcome::Committed(1)));
        for blocks in staged {
            blocks.finish(&outcome).unwrap();
        }
        assert_eq!(publisher.resolve(101).unwrap(), Some(1));
        let view = publisher.read_view().unwrap();
        for table in [2, 3] {
            let key = format::sort_key(&[Kind::Int], &[Cell::Int(table as i64)]).unwrap();
            assert!(
                layout::lookup(&view, 1, table, 7, &key, 100, crate::types::MAX_SCAN)
                    .unwrap()
                    .is_some()
            );
        }
        drop(view);
        drop(db);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn private_restore_without_primary_key_preserves_duplicate_rows() {
        let dir = test_dir("restore-no-primary");
        let db = Database::builder().create(&dir).unwrap();
        let publisher = mvcc::Publisher::open(&db).unwrap();
        let (mut schema, _) = simple_schema();
        schema.primary.clear();
        schema.primary_id = None;
        let cat =
            catalog::SchemaVersion::new(1, schema.fields.clone(), schema.indexes.clone()).unwrap();
        let tx = db.begin_write().unwrap();
        tx.open_table(crate::storage::FORMAT)
            .unwrap()
            .insert("version", crate::storage::STORAGE_FORMAT_VERSION)
            .unwrap();
        catalog::create(&tx, 1, 2, &cat).unwrap();
        catalog::activate_new_table(&tx, 1, 2).unwrap();
        tx.record_new_column_table(1, 2);
        let cancel = AtomicBool::new(false);
        let mut loader =
            BulkLoader::begin_restore(&tx, 1, 2, u64::MAX, schema, BulkLoadLimits::default())
                .unwrap();
        let row = vec![Cell::Int(10), Cell::Text("duplicate".into())];
        use crate::storage::column_objects::OBJECT_DIR_SYNCS;
        OBJECT_DIR_SYNCS.with(|n| n.set(0));
        let first = loader
            .flush_restore_hidden_batch(vec![row.clone()], &cancel)
            .unwrap()
            .collect::<Vec<_>>();
        let second = loader
            .flush_restore_hidden_batch(vec![row.clone()], &cancel)
            .unwrap()
            .collect::<Vec<_>>();
        assert_eq!(first.len(), 1);
        let first = first[0];
        assert_eq!(second, vec![first + 1]);
        assert_eq!(OBJECT_DIR_SYNCS.with(|n| n.get()), 0);
        let staged = loader.stage_restore(&cancel).unwrap();
        assert_eq!(OBJECT_DIR_SYNCS.with(|n| n.get()), 1);
        let generation = staged.generation;
        let outcome = mvcc::Publisher::publish_restore_in(
            tx,
            101,
            generation.as_slice(),
            1,
            |_, _| Ok(()),
            || {},
        );
        assert!(matches!(outcome, mvcc::CommitOutcome::Committed(1)));
        staged.finish(&outcome).unwrap();
        let view = publisher.read_view().unwrap();
        for id in first..first + 2 {
            let key = format::sort_key_field(&Kind::Uint64, &Cell::UInt(id)).unwrap();
            assert_eq!(
                layout::lookup(&view, 1, 2, u64::MAX, &key, 100, crate::types::MAX_SCAN).unwrap(),
                Some((id, 1))
            );
            assert_eq!(
                layout::read_version(&view, 1, 2, id, 1, crate::types::MAX_SCAN).unwrap(),
                Some(row.clone())
            );
        }
        drop(view);
        drop(db);
        let db = Database::builder().open(&dir).unwrap();
        let publisher = mvcc::Publisher::open(&db).unwrap();
        let key = format::sort_key_field(&Kind::Uint64, &Cell::UInt(first)).unwrap();
        let tx = db.begin_write().unwrap();
        let changed = vec![Cell::Int(20), Cell::Text("changed".into())];
        let outcome = mvcc::Publisher::publish_in(tx, 102, None, None, |tx, seq| {
            layout::commit_row(
                tx,
                1,
                2,
                Some(u64::MAX),
                seq,
                layout::RowMutation {
                    row_id: first,
                    expected: Some(1),
                    sort_key: key,
                    row: Some(changed.clone()),
                },
            )
        });
        assert!(matches!(outcome, mvcc::CommitOutcome::Committed(2)));
        let view = publisher.read_view().unwrap();
        assert_eq!(
            layout::read_version(&view, 1, 2, first, 2, crate::types::MAX_SCAN).unwrap(),
            Some(changed)
        );
        assert_eq!(
            layout::read_version(&view, 1, 2, first + 1, 1, crate::types::MAX_SCAN).unwrap(),
            Some(row)
        );
        drop(view);
        drop(db);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn private_restore_cancel_and_no_primary_metadata_budget_cleanup() {
        let dir = test_dir("restore-cancel");
        let db = Database::builder().create(&dir).unwrap();
        let _publisher = mvcc::Publisher::open(&db).unwrap();
        let (mut schema, _) = simple_schema();
        schema.primary.clear();
        schema.primary_id = None;
        let cat =
            catalog::SchemaVersion::new(1, schema.fields.clone(), schema.indexes.clone()).unwrap();
        let tx = db.begin_write().unwrap();
        tx.open_table(crate::storage::FORMAT)
            .unwrap()
            .insert("version", crate::storage::STORAGE_FORMAT_VERSION)
            .unwrap();
        catalog::create(&tx, 1, 2, &cat).unwrap();
        catalog::activate_new_table(&tx, 1, 2).unwrap();
        tx.record_new_column_table(1, 2);
        let root = tx
            .column_read_snapshot()
            .create_column_object_root()
            .unwrap()
            .to_path_buf();
        let cancel = AtomicBool::new(false);
        let row = vec![Cell::Int(10), Cell::Text("duplicate".into())];
        let limits = BulkLoadLimits {
            max_metadata_bytes: FIXED_TX_METADATA_BYTES + 1023,
            ..BulkLoadLimits::default()
        };
        let mut loader =
            BulkLoader::begin_restore(&tx, 1, 2, u64::MAX, schema.clone(), limits).unwrap();
        assert_eq!(
            loader
                .flush_batch(vec![row.clone()], &cancel)
                .unwrap_err()
                .code,
            1037
        );
        drop(loader);
        assert_eq!(count_mobj(&root), 0);

        let mut loader =
            BulkLoader::begin_restore(&tx, 1, 2, u64::MAX, schema, BulkLoadLimits::default())
                .unwrap();
        assert!(loader.flush_batch(vec![row], &cancel).unwrap().is_none());
        assert_eq!(count_mobj(&root), 1);
        cancel.store(true, std::sync::atomic::Ordering::Release);
        match loader.stage_restore(&cancel) {
            Err(error) => assert_eq!(error.code, 1317),
            Ok(_) => panic!("cancelled restore staging unexpectedly succeeded"),
        }
        assert_eq!(count_mobj(&root), 0);
        drop(tx);
        drop(db);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn block_indexed_lookup_version_compact_all_dead_conflict_and_corruption() {
        let dir = test_dir("lifecycle");
        let db = Database::builder().create(&dir).unwrap();
        let publisher = mvcc::Publisher::open(&db).unwrap();
        let (schema, cat) = simple_schema();
        {
            let tx = db.begin_write().unwrap();
            tx.open_table(crate::storage::FORMAT)
                .unwrap()
                .insert("version", crate::storage::STORAGE_FORMAT_VERSION)
                .unwrap();
            catalog::create(&tx, 1, 2, &cat).unwrap();
            catalog::activate_new_table(&tx, 1, 2).unwrap();
            tx.commit().unwrap();
        }
        let cancel = AtomicBool::new(false);
        // Bulk load 2 blocks of 4 rows each (single-column INT PK exercises Bloom).
        let limits = BulkLoadLimits {
            max_block_rows: 4,
            max_block_bytes: 1024 * 1024,
            max_blocks: 64,
            max_metadata_bytes: 16 * 1024 * 1024,
        };
        let tx = db.begin_write().unwrap();
        let mut loader = BulkLoader::begin(tx, 1, 2, 7, schema.clone(), limits).unwrap();
        assert!(
            loader
                .flush_batch(
                    vec![
                        vec![Cell::Int(10), Cell::Text("a".into())],
                        vec![Cell::Int(20), Cell::Text("b".into())],
                        vec![Cell::Int(30), Cell::Text("c".into())],
                        vec![Cell::Int(40), Cell::Text("d".into())],
                    ],
                    &cancel
                )
                .unwrap()
                .is_none()
        );
        assert!(
            loader
                .flush_batch(
                    vec![
                        vec![Cell::Int(15), Cell::Text("e".into())],
                        vec![Cell::Int(25), Cell::Text("f".into())],
                        vec![Cell::Int(35), Cell::Text("g".into())],
                        vec![Cell::Int(45), Cell::Text("h".into())],
                    ],
                    &cancel
                )
                .unwrap()
                .is_none()
        );
        assert_eq!(loader.commit(&cancel).unwrap(), 8);

        let view = publisher.read_view().unwrap();
        let root = view.snapshot().column_object_root().unwrap().to_path_buf();
        assert_eq!(count_mobj(&root), 2);
        // Verify lookup, visible_version, position, and projected read on untouched rows.
        let key25 = format::sort_key(&[Kind::Int], &[Cell::Int(25)]).unwrap();
        let (rid25, seq25) = layout::lookup(&view, 1, 2, 7, &key25, 100, 65536)
            .unwrap()
            .unwrap();
        assert_eq!(
            layout::visible_version(&view, 1, 2, rid25, 65536).unwrap(),
            Some(seq25)
        );
        assert!(matches!(
            layout::position(&view, 1, 2, rid25, seq25).unwrap(),
            layout::Position::Block { .. }
        ));
        assert_eq!(
            layout::read_version_projected(&view, 1, 2, rid25, seq25, 65536, Some(&[false, true]))
                .unwrap(),
            Some(vec![Cell::Null, Cell::Text("f".into())])
        );
        // Repeated block-indexed lookup on an unchanged generation reuses the cached directory and block location.
        crate::storage::column_catalog::BLOCK_READ_TRACE.with(|trace| trace.set((0, 0)));
        let (found_id, found_seq, located) =
            layout::lookup_located(&view, 1, 2, 7, &key25, 100, 65536)
                .unwrap()
                .unwrap();
        assert_eq!((found_id, found_seq), (rid25, seq25));
        assert!(located.is_some());
        assert_eq!(
            layout::read_version_projected_located(
                &view,
                1,
                2,
                found_id,
                found_seq,
                65536,
                Some(&[false, true]),
                located.as_ref(),
            )
            .unwrap(),
            Some(vec![Cell::Null, Cell::Text("f".into())])
        );
        assert_eq!(
            crate::storage::column_catalog::BLOCK_READ_TRACE.with(|trace| trace.get()),
            (0, 0)
        );
        let key_missing = format::sort_key(&[Kind::Int], &[Cell::Int(999)]).unwrap();
        assert_eq!(
            layout::lookup(&view, 1, 2, 7, &key_missing, 100, 65536).unwrap(),
            None
        );

        // Prepare compact on the 2 block-indexed blocks, then race with an update on rid25.
        let stale_compact = layout::prepare_compact(
            &view,
            1,
            2,
            900,
            2,
            layout::SealBudget {
                max_rows: 16,
                max_bytes: 1024 * 1024,
                max_blocks: 16,
            },
        )
        .unwrap()
        .unwrap();
        drop(view);
        assert!(matches!(
            publisher.publish(901, None, None, |tx, seq| {
                layout::commit_row(
                    tx,
                    1,
                    2,
                    Some(7),
                    seq,
                    layout::RowMutation {
                        row_id: rid25,
                        expected: Some(seq25),
                        sort_key: key25.clone(),
                        row: Some(vec![Cell::Int(25), Cell::Text("f2".into())]),
                    },
                )
            }),
            mvcc::CommitOutcome::Committed(_)
        ));
        // Concurrent update invalidates stale block-indexed compact candidate!
        assert!(matches!(
            layout::publish_compact(db.begin_write().unwrap(), 902, stale_compact),
            mvcc::CommitOutcome::Rejected(_)
        ));

        // Re-prepare and publish compact cleanly; merged block keeps block_indexed = true.
        let view = publisher.read_view().unwrap();
        let compact = layout::prepare_compact(
            &view,
            1,
            2,
            903,
            2,
            layout::SealBudget {
                max_rows: 16,
                max_bytes: 1024 * 1024,
                max_blocks: 16,
            },
        )
        .unwrap()
        .unwrap();
        drop(view);
        assert!(matches!(
            layout::publish_compact(db.begin_write().unwrap(), 904, compact),
            mvcc::CommitOutcome::Committed(_)
        ));
        assert!(catalog::reclaim_unreachable_objects(&db).unwrap() >= 2);
        assert_eq!(count_mobj(&root), 1);

        // Verify post-compact lookup finds both untouched and updated rows.
        let view = publisher.read_view().unwrap();
        let (rid25_new, seq25_new) = layout::lookup(&view, 1, 2, 7, &key25, 100, 65536)
            .unwrap()
            .unwrap();
        assert_eq!(rid25_new, rid25);
        assert!(seq25_new > seq25);
        assert_eq!(
            layout::read_version(&view, 1, 2, rid25, seq25_new, 65536).unwrap(),
            Some(vec![Cell::Int(25), Cell::Text("f2".into())])
        );
        let key40 = format::sort_key(&[Kind::Int], &[Cell::Int(40)]).unwrap();
        let (rid40, seq40) = layout::lookup(&view, 1, 2, 7, &key40, 100, 65536)
            .unwrap()
            .unwrap();
        assert_eq!(
            layout::read_version(&view, 1, 2, rid40, seq40, 65536).unwrap(),
            Some(vec![Cell::Int(40), Cell::Text("d".into())])
        );
        drop(view);

        // Delete every remaining row, compact 2 all-dead blocks -> unlinks with no new object.
        let tx = db.begin_write().unwrap();
        let mut loader2 = BulkLoader::begin(tx, 1, 2, 7, schema.clone(), limits).unwrap();
        assert!(
            loader2
                .flush_batch(vec![vec![Cell::Int(50), Cell::Text("z".into())]], &cancel)
                .unwrap()
                .is_none()
        );
        assert_eq!(loader2.commit(&cancel).unwrap(), 1);
        let mut next_txn = 910u64;
        for id in [10, 15, 20, 25, 30, 35, 40, 45, 50] {
            let k = format::sort_key(&[Kind::Int], &[Cell::Int(id)]).unwrap();
            let view = publisher.read_view().unwrap();
            let (rid, seq) = layout::lookup(&view, 1, 2, 7, &k, 100, 65536)
                .unwrap()
                .unwrap();
            drop(view);
            next_txn += 1;
            assert!(matches!(
                publisher.publish(next_txn, None, None, |tx, s| {
                    layout::commit_row(
                        tx,
                        1,
                        2,
                        Some(7),
                        s,
                        layout::RowMutation {
                            row_id: rid,
                            expected: Some(seq),
                            sort_key: k,
                            row: None,
                        },
                    )
                }),
                mvcc::CommitOutcome::Committed(_)
            ));
        }
        let view = publisher.read_view().unwrap();
        let all_dead = layout::prepare_compact(
            &view,
            1,
            2,
            950,
            2,
            layout::SealBudget {
                max_rows: 16,
                max_bytes: 1024 * 1024,
                max_blocks: 16,
            },
        )
        .unwrap()
        .unwrap();
        drop(view);
        assert!(matches!(
            layout::publish_compact(db.begin_write().unwrap(), 951, all_dead),
            mvcc::CommitOutcome::Committed(_)
        ));
        assert_eq!(catalog::reclaim_unreachable_objects(&db).unwrap(), 2);
        assert_eq!(count_mobj(&root), 0);

        // Bulk load one fresh block, then corrupt its `.mobj` and prove fail-closed lookup.
        let tx = db.begin_write().unwrap();
        let mut loader3 = BulkLoader::begin(tx, 1, 2, 7, schema, limits).unwrap();
        assert!(
            loader3
                .flush_batch(vec![vec![Cell::Int(77), Cell::Text("ok".into())]], &cancel)
                .unwrap()
                .is_none()
        );
        assert_eq!(loader3.commit(&cancel).unwrap(), 1);
        let mobj_path = fs::read_dir(&root)
            .unwrap()
            .filter_map(std::result::Result::ok)
            .find(|e| e.file_name().to_str().is_some_and(|n| n.ends_with(".mobj")))
            .unwrap()
            .path();
        let original_bytes = fs::read(&mobj_path).unwrap();
        // Tamper the MOBJ footer CRC -> lookup MUST fail closed (never Ok(None)).
        let mut bad_footer = original_bytes.clone();
        *bad_footer.last_mut().unwrap() ^= 0xff;
        fs::write(&mobj_path, bad_footer).unwrap();
        let view = publisher.read_view().unwrap();
        let key77 = format::sort_key(&[Kind::Int], &[Cell::Int(77)]).unwrap();
        assert!(layout::lookup(&view, 1, 2, 7, &key77, 100, 65536).is_err());
        drop(view);
        // Restore `.mobj`, then remove it completely -> lookup MUST fail closed.
        fs::remove_file(&mobj_path).unwrap();
        let view = publisher.read_view().unwrap();
        assert!(layout::lookup(&view, 1, 2, 7, &key77, 100, 65536).is_err());
        drop(view);
        drop(db);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn durable_bulk_id_windows_refill_without_reusing_abandoned_ids() {
        let dir = test_dir("id-window");
        {
            let db = Database::builder().create(&dir).unwrap();
            let tx = db.begin_write().unwrap();
            let mut window = IdWindow::default();
            let mut take = |n| window.take(&tx, ColumnIdKind::Row, n, 3);
            assert_eq!(take(4).unwrap(), 1..=4);
            assert_eq!(take(5).unwrap(), 5..=9);
            assert_eq!(take(4).unwrap(), 13..=16);
            tx.fail_after_column_sync_for_test();
            assert_eq!(take(8).unwrap(), 17..=24);
            assert!(take(3).unwrap_err().message.contains("uncertain"));
            assert!(take(3).unwrap_err().message.contains("reopen"));
        }
        {
            let db = Database::builder().open(&dir).unwrap();
            let tx = db.begin_write().unwrap();
            let mut window = IdWindow::default();
            assert_eq!(window.take(&tx, ColumnIdKind::Row, 2, 16).unwrap(), 34..=35);
            let last = u64::MAX;
            tx.column_reserve_ids(1, last - 2).unwrap();
            let mut blocks = IdWindow::default();
            assert_eq!(
                blocks.take(&tx, ColumnIdKind::Block, 2, 16).unwrap(),
                last - 1..=last
            );
            assert_eq!(
                blocks
                    .take(&tx, ColumnIdKind::Block, 1, 16)
                    .unwrap_err()
                    .code,
                1037
            );
        }
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn pending_object_is_joined_on_read_abort_error_and_cancel() {
        use crate::storage::column_objects::FAIL_BACKGROUND_SYNC;
        let dir = test_dir("in-flight");
        let db = Database::builder().create(&dir).unwrap();
        let _publisher = mvcc::Publisher::open(&db).unwrap();
        let (schema, cat) = simple_schema();
        {
            let tx = db.begin_write().unwrap();
            tx.open_table(crate::storage::FORMAT)
                .unwrap()
                .insert("version", crate::storage::STORAGE_FORMAT_VERSION)
                .unwrap();
            catalog::create(&tx, 1, 2, &cat).unwrap();
            catalog::activate_new_table(&tx, 1, 2).unwrap();
            tx.commit().unwrap();
        }
        let cancel = AtomicBool::new(false);
        let root = {
            let view = db.begin_read().unwrap();
            view.create_column_object_root().unwrap().to_path_buf()
        };

        let row = |i: usize| vec![Cell::Int(i as i64), Cell::Text("value".into())];
        let occupied = root.join("0000000000000001.mobj");
        fs::write(&occupied, b"prior object").unwrap();
        let mut collision = BulkLoader::begin(
            db.begin_write().unwrap(),
            1,
            2,
            7,
            schema.clone(),
            BulkLoadLimits::default(),
        )
        .unwrap();
        assert!(collision.flush_batch(vec![row(10)], &cancel).is_err());
        collision.abort().unwrap();
        assert_eq!(fs::read(&occupied).unwrap(), b"prior object");
        fs::remove_file(occupied).unwrap();
        let start = || {
            let mut loader = BulkLoader::begin(
                db.begin_write().unwrap(),
                1,
                2,
                7,
                schema.clone(),
                BulkLoadLimits::default(),
            )
            .unwrap();
            loader
                .flush_batch((0..BLOCK_MAX_ROWS).map(row).collect(), &cancel)
                .unwrap();
            assert_eq!(loader.objects.pending.len(), 1);
            assert!(matches!(
                loader.objects.pending.front(),
                Some(PendingLink::Ready(_))
            ));
            loader
        };
        let mut loader = start();
        assert_eq!(
            loader.flush_batch(vec![row(101)], &cancel).unwrap(),
            Some(row(101))
        );
        assert!(loader.objects.pending.is_empty());
        loader.abort().unwrap();
        assert_eq!(count_mobj(&root), 0);
        start().abort().unwrap();
        assert_eq!(count_mobj(&root), 0);
        FAIL_BACKGROUND_SYNC.with(|flag| flag.set(true));
        let mut loader = start();
        for block in 1..MAX_PENDING_LINKS {
            let first = block * BLOCK_MAX_ROWS;
            loader
                .flush_batch((first..first + BLOCK_MAX_ROWS).map(row).collect(), &cancel)
                .unwrap();
        }
        assert_eq!(loader.objects.pending.len(), MAX_PENDING_LINKS);
        let error = loader.commit(&cancel).unwrap_err();
        assert!(
            error.message.contains("injected background sync failure"),
            "{error:?}"
        );
        assert_eq!(count_mobj(&root), 0);
        let mut loader = start();
        for block in 1..=MAX_PENDING_LINKS {
            let first = block * BLOCK_MAX_ROWS;
            loader
                .flush_batch((first..first + BLOCK_MAX_ROWS).map(row).collect(), &cancel)
                .unwrap();
        }
        assert_eq!(loader.objects.pending.len(), MAX_PENDING_LINKS);
        assert!(matches!(
            loader.objects.pending.front(),
            Some(PendingLink::Running(_))
        ));
        assert!(matches!(
            loader.objects.pending.back(),
            Some(PendingLink::Ready(_))
        ));
        cancel.store(true, std::sync::atomic::Ordering::Release);
        assert_eq!(loader.commit(&cancel).unwrap_err().code, 1317);
        assert_eq!(count_mobj(&root), 0);
        assert_eq!(fs::read_dir(&root).unwrap().count(), 0);
        drop(db);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn grouped_object_overlap_and_failed_sync_leave_no_publication() {
        use super::super::super::column_objects::FAIL_BACKGROUND_SYNC;
        let dir = test_dir("grouped-overlap");
        let db = Database::builder().create(&dir).unwrap();
        let _publisher = mvcc::Publisher::open(&db).unwrap();
        let (mut schema, _) = simple_schema();
        schema.fields[1].kind = Kind::Int;
        let cat = catalog::SchemaVersion::new(1, schema.fields.clone(), Vec::new()).unwrap();
        let tx = db.begin_write().unwrap();
        tx.open_table(crate::storage::FORMAT)
            .unwrap()
            .insert("version", crate::storage::STORAGE_FORMAT_VERSION)
            .unwrap();
        catalog::create(&tx, 1, 2, &cat).unwrap();
        catalog::activate_new_table(&tx, 1, 2).unwrap();
        tx.commit().unwrap();
        let root = db
            .begin_read()
            .unwrap()
            .create_column_object_root()
            .unwrap()
            .to_path_buf();
        let cancel = AtomicBool::new(false);
        let row = |n: usize| vec![Cell::Int(n as i64), Cell::Int(42)];
        for fail in [false, true] {
            let mut loader = BulkLoader::begin(
                db.begin_write().unwrap(),
                1,
                2,
                7,
                schema.clone(),
                BulkLoadLimits::default(),
            )
            .unwrap();
            loader.group_integer_inserts();
            for i in 0..2 {
                let first = i * BLOCK_MAX_ROWS;
                assert!(
                    loader
                        .flush_batch((first..first + BLOCK_MAX_ROWS).map(row).collect(), &cancel)
                        .unwrap()
                        .is_none()
                );
            }
            assert_eq!(count_mobj(&root), 0);
            if fail {
                FAIL_BACKGROUND_SYNC.with(|f| f.set(true));
                assert!(
                    loader
                        .commit(&cancel)
                        .unwrap_err()
                        .message
                        .contains("injected background sync failure")
                );
            } else {
                let dup = row(BLOCK_MAX_ROWS + 1);
                assert_eq!(
                    loader.flush_batch(vec![dup.clone()], &cancel).unwrap(),
                    Some(dup)
                );
                assert_eq!(count_mobj(&root), 1);
                loader.abort().unwrap();
            }
            assert_eq!(count_mobj(&root), 0);
        }
        drop(db);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn block_limit_and_metadata_limit_clean_up_orphan_objects() {
        let dir = test_dir("limits");
        let db = Database::builder().create(&dir).unwrap();
        let _publisher = mvcc::Publisher::open(&db).unwrap();
        let (schema, cat) = simple_schema();
        {
            let tx = db.begin_write().unwrap();
            tx.open_table(crate::storage::FORMAT)
                .unwrap()
                .insert("version", crate::storage::STORAGE_FORMAT_VERSION)
                .unwrap();
            catalog::create(&tx, 1, 2, &cat).unwrap();
            catalog::activate_new_table(&tx, 1, 2).unwrap();
            tx.commit().unwrap();
        }
        let cancel = AtomicBool::new(false);
        let root = {
            let view = db.begin_read().unwrap();
            view.create_column_object_root().unwrap().to_path_buf()
        };

        // 1. Exceed max_blocks = 2 on the 3rd batch -> Error::resource (1037) + 0 orphan .mobj.
        let tx = db.begin_write().unwrap();
        let mut loader = BulkLoader::begin(
            tx,
            1,
            2,
            7,
            schema.clone(),
            BulkLoadLimits {
                max_block_rows: 2,
                max_block_bytes: 1024 * 1024,
                max_blocks: 2,
                max_metadata_bytes: 16 * 1024 * 1024,
            },
        )
        .unwrap();
        loader
            .flush_batch(
                vec![
                    vec![Cell::Int(1), Cell::Text("a".into())],
                    vec![Cell::Int(2), Cell::Text("b".into())],
                ],
                &cancel,
            )
            .unwrap();
        loader
            .flush_batch(
                vec![
                    vec![Cell::Int(3), Cell::Text("c".into())],
                    vec![Cell::Int(4), Cell::Text("d".into())],
                ],
                &cancel,
            )
            .unwrap();
        assert_eq!(count_mobj(&root), 2);
        let err = loader
            .flush_batch(vec![vec![Cell::Int(5), Cell::Text("e".into())]], &cancel)
            .unwrap_err();
        assert_eq!(err.code, 1037);
        assert!(err.message.contains("block limit"));
        loader.abort().unwrap();
        assert_eq!(count_mobj(&root), 0);

        // 2. Exceed max_metadata_bytes on batch 2 -> Error::resource (1037) + 0 orphan .mobj.
        let tx = db.begin_write().unwrap();
        let mut probe = BulkLoader::begin(
            tx,
            1,
            2,
            7,
            schema.clone(),
            BulkLoadLimits {
                max_block_rows: 2,
                max_block_bytes: 1024 * 1024,
                max_blocks: 16,
                max_metadata_bytes: 1024 * 1024,
            },
        )
        .unwrap();
        probe
            .flush_batch(vec![vec![Cell::Int(1), Cell::Text("a".into())]], &cancel)
            .unwrap();
        let one_block_metadata = probe.metadata.used;
        probe.abort().unwrap();
        assert_eq!(count_mobj(&root), 0);

        let tx = db.begin_write().unwrap();
        let mut loader = BulkLoader::begin(
            tx,
            1,
            2,
            7,
            schema,
            BulkLoadLimits {
                max_block_rows: 2,
                max_block_bytes: 1024 * 1024,
                max_blocks: 16,
                max_metadata_bytes: one_block_metadata + 64,
            },
        )
        .unwrap();
        loader
            .flush_batch(vec![vec![Cell::Int(1), Cell::Text("a".into())]], &cancel)
            .unwrap();
        assert_eq!(count_mobj(&root), 1);
        let err = loader
            .flush_batch(vec![vec![Cell::Int(2), Cell::Text("b".into())]], &cancel)
            .unwrap_err();
        assert_eq!(err.code, 1037);
        assert!(err.message.contains("metadata byte limit"));
        loader.abort().unwrap();
        assert_eq!(count_mobj(&root), 0);
        drop(db);
        fs::remove_dir_all(dir).unwrap();
    }
}
