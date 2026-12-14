pub(crate) mod column_blocks;
#[path = "storage/column_engine/catalog.rs"]
pub(crate) mod column_catalog;
#[path = "storage/column_engine/read.rs"]
pub(crate) mod column_engine_read;
#[path = "storage/column_engine/format.rs"]
pub(crate) mod column_format;
#[path = "storage/column_engine/layout.rs"]
pub(crate) mod column_layout;
#[path = "storage/column_engine/mvcc.rs"]
pub(crate) mod column_mvcc;
#[path = "storage/column_engine/object.rs"]
pub(crate) mod column_objects;
#[path = "storage/snapshot_rows.rs"]
mod snapshot_rows;
use crate::kv::{ReadTransaction, ReadableTable, TableDefinition, WriteTransaction};
use crate::types::*;
use serde::de::{DeserializeSeed, IgnoredAny, SeqAccess, Visitor};
use serde::{Deserialize, Deserializer};
use std::{
    fmt::Write as _,
    rc::Rc,
    sync::atomic::{AtomicBool, Ordering},
};

// Match the column reader's projected-cell accounting for streamed hot rows.
// The decoded input row is bounded separately by the layout page budget.
fn column_hot_row_cost(row: &[Cell], projection: &[bool]) -> Result<usize> {
    let mut cost = 2 * std::mem::size_of::<column_engine_read::RowIdentity>();
    for (value, required) in row.iter().zip(projection) {
        if !required {
            continue;
        }
        let payload = match value {
            Cell::Decimal(v)
            | Cell::Date(v)
            | Cell::DateTime(v)
            | Cell::Timestamp(v)
            | Cell::Json(v)
            | Cell::Text(v) => v.len(),
            Cell::Binary(v) => v.len(),
            Cell::Vector(v) => v
                .len()
                .checked_mul(std::mem::size_of::<f32>())
                .ok_or_else(|| Error::resource("column scan budget overflow"))?,
            Cell::Vector64(v) => v
                .len()
                .checked_mul(std::mem::size_of::<f64>())
                .ok_or_else(|| Error::resource("column scan budget overflow"))?,
            _ => 0,
        };
        cost = cost
            .checked_add(std::mem::size_of::<Cell>())
            .and_then(|n| n.checked_add(payload))
            .ok_or_else(|| Error::resource("column scan budget overflow"))?;
    }
    cost.checked_mul(2)
        .ok_or_else(|| Error::resource("column scan budget overflow"))
}

fn check_column_hot_row(row: &[Cell], projection: &[bool]) -> Result<usize> {
    let cost = column_hot_row_cost(row, projection)?;
    if cost > MAX_SCAN {
        return Err(Error::resource("column scan budget exceeded"));
    }
    Ok(cost)
}

/// Lower bound of live unsealed row heads. Callers use it only when no sealed
/// block exists, so a sealed row is not counted twice.
fn live_hot_row_hint(
    snapshot: &ReadTransaction,
    tenant: u64,
    table: u64,
    cancel: &AtomicBool,
) -> Result<u64> {
    const CAP: u64 = 16_384;
    let mut prefix = column_format::table_prefix(column_format::KeyKind::Table, tenant, table);
    prefix.push(column_format::TABLE_ROW_HEAD);
    let mut rows = 0u64;
    snapshot.column_visit_from_with_io(&prefix, &prefix, None, |key, value| {
        check_cancel(cancel)?;
        if key.len() == prefix.len() + 8 && !hot_head_deleted(value) {
            rows = rows.saturating_add(1);
        }
        Ok(rows < CAP)
    })?;
    Ok(rows)
}

fn hot_head_deleted(bytes: &[u8]) -> bool {
    if bytes.len() < 10 || &bytes[..6] != b"MLAY\x02\x00" {
        return true;
    }
    serde_json::from_slice::<serde_json::Value>(&bytes[10..])
        .ok()
        .and_then(|value| value.get("deleted").and_then(|deleted| deleted.as_bool()))
        .unwrap_or(true)
}

pub(crate) enum ColumnProbeDelivery {
    Batch(crate::batch::DataBatch),
    Wide(Row),
}

#[cfg(test)]
thread_local! {
    pub(crate) static TEST_HOT_FAIL_AFTER: std::cell::Cell<usize> = const { std::cell::Cell::new(usize::MAX) };
    pub(crate) static TEST_HOT_FAIL_ONCE: std::cell::Cell<Option<usize>> = const { std::cell::Cell::new(None) };
}

// Keep hot-row input bounded independently of the number of live rows. The
// cursor and all row reads use the same snapshot as the sealed-block scan.
fn for_each_column_hot(
    view: &column_mvcc::ReadView<'_>,
    tenant: u64,
    table: u64,
    cancel: &AtomicBool,
    emit: impl FnMut(u64, u64, Row) -> Result<bool>,
) -> Result<()> {
    for_each_column_hot_bounded(view, tenant, table, cancel, MAX_SCAN, emit)
}

fn for_each_column_hot_bounded(
    view: &column_mvcc::ReadView<'_>,
    tenant: u64,
    table: u64,
    cancel: &AtomicBool,
    budget: usize,
    mut emit: impl FnMut(u64, u64, Row) -> Result<bool>,
) -> Result<()> {
    for_each_column_hot_bounded_with_bytes(
        view,
        tenant,
        table,
        cancel,
        budget,
        |id, seq, row, _| emit(id, seq, row),
    )
}

fn for_each_column_hot_bounded_with_bytes(
    view: &column_mvcc::ReadView<'_>,
    tenant: u64,
    table: u64,
    cancel: &AtomicBool,
    budget: usize,
    mut emit: impl FnMut(u64, u64, Row, usize) -> Result<bool>,
) -> Result<()> {
    for_each_column_hot_observed(view, tenant, table, cancel, budget, None, &mut emit)
}

#[allow(clippy::too_many_arguments)]
fn for_each_column_hot_observed(
    view: &column_mvcc::ReadView<'_>,
    tenant: u64,
    table: u64,
    cancel: &AtomicBool,
    budget: usize,
    observed: Option<(&std::cell::Cell<u64>, &std::cell::Cell<u64>)>,
    mut emit: impl FnMut(u64, u64, Row, usize) -> Result<bool>,
) -> Result<()> {
    for_each_column_hot_pages(
        view,
        tenant,
        table,
        cancel,
        budget,
        observed,
        |row| match row {
            Some((id, seq, row, bytes)) => emit(id, seq, row, bytes),
            None => Ok(true),
        },
    )
}

struct HotScanError(Error);

impl From<std::io::Error> for HotScanError {
    fn from(value: std::io::Error) -> Self {
        Self(storage(value))
    }
}

fn for_each_column_hot_pages(
    view: &column_mvcc::ReadView<'_>,
    tenant: u64,
    table: u64,
    cancel: &AtomicBool,
    budget: usize,
    observed: Option<(&std::cell::Cell<u64>, &std::cell::Cell<u64>)>,
    mut emit: impl FnMut(Option<(u64, u64, Row, usize)>) -> Result<bool>,
) -> Result<()> {
    let mut cursor = None;
    #[cfg(test)]
    let mut read_rows = 0usize;
    loop {
        check_cancel(cancel)?;
        let next = column_layout::visit_hot_candidate_page(
            view,
            tenant,
            table,
            cursor.as_deref(),
            1024,
            budget,
            observed.map(|(candidate, _)| candidate),
            |hot, encoded_bytes| {
                check_cancel(cancel).map_err(HotScanError)?;
                #[cfg(test)]
                {
                    if TEST_HOT_FAIL_ONCE
                        .with(|limit| limit.get().is_some_and(|limit| read_rows >= limit))
                    {
                        TEST_HOT_FAIL_ONCE.with(|limit| limit.set(None));
                        return Err(HotScanError(storage(
                            "injected one-shot hot row read failure",
                        )));
                    }
                    if TEST_HOT_FAIL_AFTER.with(|limit| read_rows >= limit.get()) {
                        return Err(HotScanError(storage("injected hot row read failure")));
                    }
                    read_rows += 1;
                }
                let row = hot
                    .row
                    .ok_or_else(|| HotScanError(storage("live hot row is a tombstone")))?;
                emit(Some((hot.row_id, hot.begin_seq, row, encoded_bytes))).map_err(HotScanError)
            },
        )
        .map_err(|HotScanError(error)| error)?;
        match next {
            None => return Ok(()),
            Some(next) if cursor.as_ref() != Some(&next) => {
                if !emit(None)? {
                    return Ok(());
                }
                cursor = Some(next);
            }
            Some(_) => return Err(storage("hot scan cursor did not advance")),
        }
    }
}

fn parallel_count_workers() -> Option<usize> {
    parallel_workers(2)
}

fn parallel_workers(minimum: usize) -> Option<usize> {
    let workers = std::thread::available_parallelism()
        .map_or(1, |n| n.get())
        .min(8);
    let workers = std::env::var("MORS_PARALLEL_WORKERS")
        .ok()
        .and_then(|value| value.parse::<usize>().ok())
        .map_or(workers, |limit| workers.min(limit));
    #[cfg(test)]
    let workers = column_engine_read::PARALLEL_COUNT_TEST_LIMIT
        .with(|slot| slot.get().map_or(workers, |limit| workers.min(limit)));
    if workers < minimum {
        return None;
    }
    #[cfg(test)]
    if !column_engine_read::PARALLEL_COUNT_TEST_ENABLED.with(|slot| slot.get())
        || crate::exec_guard::batch_aggregate_disabled()
        || crate::exec_guard::block_pruning_disabled()
        || crate::exec_guard::runtime_filter_disabled()
        || crate::exec_guard::batch_probe_disabled()
        || crate::exec_guard::batch_subquery_disabled()
        || crate::exec_guard::secondary_index_lookup_disabled()
    {
        return None;
    }
    Some(workers)
}

#[cfg(test)]
thread_local! {
    pub(crate) static ROW_DECODE_TRACE: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    pub(crate) static COLUMN_BATCH_TRACE: std::cell::RefCell<Option<column_engine_read::ReadTrace>> = const { std::cell::RefCell::new(None) };
    pub(crate) static COLUMN_TABLE_LOOKUPS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    pub(crate) static COLUMN_KEY_CANDIDATE_TRACE: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    pub(crate) static COLUMN_OUTPUT_KEY_TRACE: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

fn decode_row(
    bytes: &[u8],
    projection: Option<&[bool]>,
) -> std::result::Result<Row, serde_json::Error> {
    #[cfg(test)]
    ROW_DECODE_TRACE.with(|count| count.set(count.get() + 1));
    let Some(projection) = projection else {
        return serde_json::from_slice(bytes);
    };
    struct CellSeed(bool);
    impl<'de> DeserializeSeed<'de> for CellSeed {
        type Value = Cell;
        fn deserialize<D>(self, deserializer: D) -> std::result::Result<Cell, D::Error>
        where
            D: Deserializer<'de>,
        {
            if self.0 {
                Cell::deserialize(deserializer)
            } else {
                IgnoredAny::deserialize(deserializer).map(|_| Cell::Null)
            }
        }
    }
    struct DecodeRow<'a>(&'a [bool]);
    impl<'de, 'a> DeserializeSeed<'de> for DecodeRow<'a> {
        type Value = Row;
        fn deserialize<D>(self, deserializer: D) -> std::result::Result<Row, D::Error>
        where
            D: Deserializer<'de>,
        {
            struct RowVisitor<'a>(&'a [bool]);
            impl<'de> Visitor<'de> for RowVisitor<'_> {
                type Value = Row;
                fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                    formatter.write_str("a persisted row")
                }
                fn visit_seq<A>(self, mut sequence: A) -> std::result::Result<Row, A::Error>
                where
                    A: SeqAccess<'de>,
                {
                    let mut index = 0;
                    let mut row = Vec::with_capacity(self.0.len());
                    while let Some(value) = sequence
                        .next_element_seed(CellSeed(self.0.get(index).copied().unwrap_or(true)))?
                    {
                        row.push(value);
                        index += 1;
                    }
                    Ok(row)
                }
            }
            deserializer.deserialize_seq(RowVisitor(self.0))
        }
    }
    let mut deserializer = serde_json::Deserializer::from_slice(bytes);
    let row = DecodeRow(projection).deserialize(&mut deserializer)?;
    deserializer.end()?;
    Ok(row)
}

fn bind_column_prune(
    predicates: &[(usize, column_engine_read::PruneOp)],
    schema: &Schema,
    catalog: &column_catalog::SchemaVersion,
) -> Vec<column_engine_read::PrunePredicate> {
    predicates
        .iter()
        .filter_map(|(index, op)| {
            let column = catalog.columns.get(*index)?;
            let field = schema.fields.get(*index)?;
            if column.field.name != field.name || column.field.kind != field.kind {
                return None;
            }
            Some(column_engine_read::PrunePredicate {
                column_id: column.id,
                kind: field.kind.clone(),
                op: op.clone(),
            })
        })
        .collect()
}

pub(crate) type RowPredicate<'a> = dyn FnMut(&[Cell]) -> Result<bool> + 'a;

// SQL owns predicate compilation; storage only invokes a worker-local callback.
pub(crate) trait ParallelScanPredicate: Sync {
    fn columns(&self) -> &[bool];
    fn prune(&self) -> &[(usize, column_engine_read::PruneOp)];
    fn matches_cold(&self, row: &column_engine_read::ScanRow<'_>) -> Result<bool>;
    fn with_filter<T>(
        &self,
        schema: &Schema,
        cancel: &AtomicBool,
        f: impl FnOnce(&mut RowPredicate<'_>) -> T,
    ) -> T;
}

// SQL owns the state and its semantics; storage schedules and orders blocks.
pub(crate) trait ParallelBlockReducer: Sync {
    type State: Send;
    fn new_state(&self, budget: usize) -> Self::State;
    fn add_row(&self, state: &mut Self::State, row: crate::batch::RowRef<'_>) -> Result<()>;
    fn validate(
        &self,
        state: &Self::State,
        checkpoint: &mut dyn FnMut() -> Result<()>,
    ) -> Result<()>;
    fn merge(&self, state: &mut Self::State, partial: Self::State) -> Result<()>;
}

pub(crate) struct ScanPrefilter<'a> {
    pub(crate) projection: &'a [bool],
    pub(crate) filter: &'a mut dyn FnMut(&[Cell]) -> Result<bool>,
}

#[derive(Default)]
pub(crate) struct RowScan<'a> {
    pub(crate) point: Option<i64>,
    pub(crate) ascending: Option<bool>,
    pub(crate) projection: Option<&'a [bool]>,
    pub(crate) reuse: Option<ScanReuse<'a>>,
    pub(crate) column_prune: &'a [(usize, column_engine_read::PruneOp)],
}

#[derive(Clone, Copy)]
struct BatchScan<'a> {
    schema: &'a Schema,
    cancel: &'a AtomicBool,
    projection: Option<&'a [bool]>,
}

#[derive(Clone, PartialEq, Eq, Hash)]
pub(crate) struct ScanCacheKey {
    columns: Vec<usize>,
    keys: Vec<Vec<crate::keys::EqualityKey>>,
}

impl ScanCacheKey {
    pub(crate) fn from_rows(
        columns: Vec<usize>,
        nullable: bool,
        rows: &[Row],
        kinds: &[Kind],
    ) -> Option<Self> {
        let keys = rows
            .iter()
            .map(|row| {
                row.iter()
                    .map(|cell| crate::keys::equality_key(cell).ok())
                    .collect::<Option<Vec<_>>>()
            })
            .collect::<Option<Vec<_>>>()?;
        Self::from_keys(columns, nullable, keys, kinds)
    }

    pub(crate) fn from_keys(
        columns: Vec<usize>,
        nullable: bool,
        mut keys: Vec<Vec<crate::keys::EqualityKey>>,
        kinds: &[Kind],
    ) -> Option<Self> {
        let signed_integer = |kind: &Kind| {
            matches!(
                kind,
                Kind::Int | Kind::Int32 | Kind::Int24 | Kind::Int8 | Kind::Int16
            )
        };
        if columns.len() != kinds.len()
            || !kinds.iter().all(signed_integer)
            || (!keys.is_empty() && nullable)
            || keys
                .iter()
                .flatten()
                .any(|key| !matches!(key, crate::keys::EqualityKey::Int(_)))
            || keys.iter().any(|key| key.len() != columns.len())
        {
            return None;
        }
        keys.sort();
        keys.dedup();
        Some(Self { columns, keys })
    }

    pub(crate) fn bytes(&self) -> usize {
        std::mem::size_of::<Self>()
            .saturating_add(
                self.columns
                    .len()
                    .saturating_mul(std::mem::size_of::<usize>()),
            )
            .saturating_add(self.keys.iter().fold(0usize, |bytes, key| {
                bytes
                    .saturating_add(std::mem::size_of::<Vec<crate::keys::EqualityKey>>())
                    .saturating_add(
                        key.len()
                            .saturating_mul(std::mem::size_of::<crate::keys::EqualityKey>()),
                    )
            }))
    }
}

pub(crate) type CachedRows = Vec<(String, Vec<u8>)>;

/// Statement-local candidate rows shared by equivalent read-view prefilters.
/// Implementations own the memory account and may decline an optional cache.
pub(crate) trait StatementScanCache {
    fn get(&self, table: &str, key: &ScanCacheKey) -> Option<Rc<CachedRows>>;
    fn remaining(&self) -> usize;
    fn insert(&self, table: &str, key: ScanCacheKey, rows: CachedRows) -> Rc<CachedRows>;
}

#[derive(Clone, Copy)]
pub(crate) struct ScanReuse<'a> {
    pub cache: &'a dyn StatementScanCache,
    pub key: &'a ScanCacheKey,
}

fn decode_candidate(
    bytes: &[u8],
    projection: Option<&[bool]>,
    prefilter: &mut Option<ScanPrefilter<'_>>,
) -> Result<Option<Row>> {
    if let Some(prefilter) = prefilter {
        let row = decode_row(bytes, Some(prefilter.projection)).map_err(storage)?;
        if !(prefilter.filter)(&row)? {
            return Ok(None);
        }
    }
    Ok(Some(decode_row(bytes, projection).map_err(storage)?))
}

pub(crate) const SECONDARY_ENTRIES: TableDefinition<&str, u8> =
    TableDefinition::new("secondary_indexes_v1");

pub(crate) fn secondary_key_values(
    table: &str,
    index: &Index,
    schema: &Schema,
    row: &[Cell],
) -> Result<(String, Vec<Cell>)> {
    if row.len() != schema.fields.len() {
        return Err(storage("invalid indexed row"));
    }
    let values = index
        .columns
        .iter()
        .enumerate()
        .map(|(position, &i)| {
            let value = row.get(i).ok_or_else(|| storage("invalid index column"))?;
            match index.prefix_lengths.get(position).copied().flatten() {
                Some(length) => match value {
                    Cell::Text(value) => {
                        Ok(Cell::Text(value.chars().take(length as usize).collect()))
                    }
                    Cell::Binary(value) => Ok(Cell::Binary(
                        value.iter().take(length as usize).copied().collect(),
                    )),
                    Cell::Null => Ok(Cell::Null),
                    _ => Err(storage("invalid index prefix value")),
                },
                None => Ok(value.clone()),
            }
        })
        .collect::<Result<Vec<_>>>()?;
    // The catalog, not the current column type, selects the equality codec.
    // The tags cannot collide with the hex-encoded JSON used for other cells.
    if let IndexAlgorithm::Packed { compact, .. } = index.algorithm {
        let width = if compact { 1 } else { 16 };
        let encoded = match values.as_slice() {
            [Cell::Int(v)] => Some(format!("i{v:0width$x}")),
            [Cell::UInt(v)] => Some(format!("u{v:0width$x}")),
            [Cell::Null] => Some(String::from("n")),
            _ => None,
        };
        if let Some(encoded) = encoded {
            return Ok((format!("{table}/{}/{encoded}/", index.name), values));
        }
    }
    let bytes = serde_json::to_vec(&values).map_err(storage)?;
    let mut encoded = String::with_capacity(bytes.len().saturating_mul(2));
    for byte in bytes {
        write!(&mut encoded, "{byte:02x}").map_err(storage)?;
    }
    let prefix = format!("{table}/{}/{encoded}/", index.name);
    Ok((prefix, values))
}

pub(crate) const CATALOG: TableDefinition<&str, &[u8]> = TableDefinition::new("catalog_v1");
pub(crate) const ROWS: TableDefinition<&str, &[u8]> = TableDefinition::new("rows_v1");

/// Inspect the same transaction that will be transferred to the generation.
pub(crate) fn generation_candidate(tx: &WriteTransaction, name: &str) -> std::io::Result<bool> {
    let catalog = tx.open_table(CATALOG)?;
    let mut found = false;
    for item in catalog.iter()? {
        let (key, value) = item?;
        let schema: Schema =
            serde_json::from_slice(value.value()).map_err(std::io::Error::other)?;
        if !schema.foreign_keys.is_empty() {
            return Ok(false);
        }
        if key.value() == name {
            found = true;
            if schema.view
                || !schema.indexes.is_empty()
                || schema.sequence.is_some()
                || schema.fields.iter().any(|field| field.auto_increment)
            {
                return Ok(false);
            }
        }
    }
    drop(catalog);
    if !found {
        return Ok(false);
    }
    tx.empty_generation_candidate(name)
}

/// Admit only an ordinary empty SQL table while holding the storage writer.
/// Session/engine callers must also retain their existing SQL write permit.
#[allow(dead_code)]
pub(crate) fn begin_empty_generation(
    db: &crate::rocks::Database,
    name: &str,
) -> std::io::Result<crate::rocks::generation::Generation> {
    let tx = db.begin_write()?;
    if !generation_candidate(&tx, name)? {
        return Err(std::io::Error::other("ineligible generation table"));
    }
    tx.begin_generation(name)
}
pub(crate) const DATABASES: TableDefinition<&str, u8> = TableDefinition::new("databases_v1");
pub(crate) const DATABASE_IDS: TableDefinition<&str, u64> = TableDefinition::new("database_ids_v1");
pub(crate) const DATABASE_CREATE_SQL: TableDefinition<u64, &str> =
    TableDefinition::new("database_create_sql_v1");
pub(crate) const DATABASE_FILE: &str = "mors.rocks";
pub(crate) const STORAGE_FORMAT_VERSION: u64 = 90;

#[cfg(test)]
pub(crate) fn open_test_database(path: &std::path::Path) -> crate::kv::Database {
    crate::kv::Database::builder()
        .open(path.join(DATABASE_FILE))
        .expect("open the existing test database with the active storage backend")
}

pub(crate) const FORMAT: TableDefinition<&str, u64> = TableDefinition::new("format");
pub(crate) const TENANTS: TableDefinition<u64, u8> = TableDefinition::new("tenants_v1");
pub(crate) const SYSTEM_DATABASE: &str = "mo_catalog";
pub(crate) const INFORMATION_SCHEMA_DATABASE: &str = "information_schema";
pub(crate) const SYSTEM_USER_TABLE: &str = "mo_catalog.mo_user";
pub(crate) const SYSTEM_ROLE_TABLE: &str = "mo_catalog.mo_role";
pub(crate) const SYSTEM_ACCOUNT_TABLE: &str = "mo_catalog.mo_account";
pub(crate) const SYSTEM_DATABASE_TABLE: &str = "mo_catalog.mo_database";
pub(crate) const SYSTEM_TABLES_TABLE: &str = "mo_catalog.mo_tables";
pub(crate) const SYSTEM_COLUMNS_TABLE: &str = "mo_catalog.mo_columns";
pub(crate) const SYSTEM_INDEXES_TABLE: &str = "mo_catalog.mo_indexes";
pub(crate) const SYSTEM_USER_GRANT_TABLE: &str = "mo_catalog.mo_user_grant";
pub(crate) const SYSTEM_ROLE_GRANT_TABLE: &str = "mo_catalog.mo_role_grant";
pub(crate) const SYSTEM_ROLE_PRIVS_TABLE: &str = "mo_catalog.mo_role_privs";
pub(crate) const SYSTEM_ROLE_RULE_TABLE: &str = "mo_catalog.mo_role_rule";
pub(crate) const SYSTEM_PUBLICATIONS_TABLE: &str = "mo_catalog.mo_pubs";
pub(crate) const SYSTEM_SUBSCRIPTIONS_TABLE: &str = "mo_catalog.mo_subs";
pub(crate) const SYSTEM_INFORMATION_COLUMNS_TABLE: &str = "information_schema.columns";
pub(crate) const SYSTEM_INFORMATION_SCHEMATA_TABLE: &str = "information_schema.schemata";
pub(crate) const SYSTEM_INFORMATION_TABLES_TABLE: &str = "information_schema.tables";
pub(crate) const SYSTEM_INFORMATION_VIEWS_TABLE: &str = "information_schema.views";
pub(crate) const SYSTEM_STATISTICS_TABLE: &str = "information_schema.statistics";

pub(crate) const CLONE_BATCH_ROWS: usize = 4096;
pub(crate) const CLONE_BATCH_BYTES: usize = 1024 * 1024;

pub(crate) fn validate_schema_version(tx: &WriteTransaction) -> Result<()> {
    let catalog = tx.open_table(CATALOG).map_err(storage)?;
    for entry in catalog.iter().map_err(storage)? {
        let (_key, value) = entry.map_err(storage)?;
        let schema: Schema = serde_json::from_slice(value.value()).map_err(storage)?;
        let mut primary = Vec::with_capacity(schema.primary.len());
        for &column in &schema.primary {
            let Some(field) = schema.fields.get(column) else {
                return Err(storage("invalid persisted primary key column"));
            };
            if primary.contains(&column)
                || field.nullable
                || matches!(
                    field.kind,
                    Kind::Text | Kind::Blob | Kind::Json | Kind::Vector(_) | Kind::Vector64(_)
                )
            {
                return Err(storage("invalid persisted primary key metadata"));
            }
            primary.push(column);
        }
        if let Some(created_time) = &schema.created_time {
            crate::timestamp::primary(created_time)?;
        }
        if schema.comment.chars().count() > 2048 {
            return Err(storage("invalid persisted table comment length"));
        }
        for field in &schema.fields {
            if let Some(on_update) = &field.on_update
                && (!matches!(field.kind, Kind::Timestamp(_) | Kind::DateTime(_))
                    || on_update.scale.is_some_and(|scale| scale > 6)
                    || on_update.sql.is_empty())
            {
                return Err(storage("invalid persisted ON UPDATE metadata"));
            }
            if field.default.as_ref().is_some_and(|default| {
                default.timestamp_scale.is_some_and(|scale| {
                    scale > 6
                        || default.sql != "current_timestamp"
                        || !matches!(field.kind, Kind::Timestamp(_) | Kind::DateTime(_))
                })
            }) {
                return Err(storage("invalid persisted CURRENT_TIMESTAMP precision"));
            }
            if let Some(display) = field.float_display
                && (!matches!(field.kind, Kind::Float | Kind::Float32)
                    || display.precision > 255
                    || display
                        .scale
                        .is_some_and(|scale| scale > 30 || scale > display.precision))
            {
                return Err(storage("invalid persisted floating display metadata"));
            }
            if field.comment.chars().count() > 1024 {
                return Err(storage("invalid persisted column comment length"));
            }
            if matches!(field.kind, Kind::FixedBinary(n) if n > 255)
                || matches!(field.kind, Kind::Varbinary(n) if n > 65535)
            {
                return Err(storage("invalid persisted binary length"));
            }
        }
        for index in &schema.indexes {
            let valid_prefixes =
                index.prefix_lengths.is_empty()
                    || (index.is_regular()
                        && index.prefix_lengths.iter().any(Option::is_some)
                        && index.prefix_lengths.len() == index.columns.len()
                        && index.prefix_lengths.iter().zip(&index.columns).all(
                            |(prefix, &column)| {
                                prefix.is_none_or(|length| {
                                    schema.fields.get(column).is_some_and(|field| {
                                        crate::schema::valid_index_prefix(field, length)
                                    })
                                })
                            },
                        ));
            let valid_options = if index.is_fulltext() {
                index.valid_key_storage(&schema)
                    && !index.unique
                    && !schema.primary.is_empty()
                    && match index.parser.as_str() {
                        "json" | "json_value" => index.columns.iter().all(|&column| {
                            schema.fields.get(column).is_some_and(|field| {
                                field.kind == Kind::Json || field.kind.is_text()
                            })
                        }),
                        "" | "default" | "ngram" => index.columns.iter().all(|&column| {
                            schema
                                .fields
                                .get(column)
                                .is_some_and(|field| field.kind.is_text())
                        }),
                        _ => false,
                    }
                    && index.lists == 0
                    && index.op_type.is_empty()
                    && index.ivfflat_catalog_ids.is_none()
            } else if index.is_ivfflat() {
                !index.unique
                    && index.id.is_some()
                    && index.ivfflat_catalog_ids.is_some()
                    && index.lists > 0
                    && crate::schema::IVFFLAT_OP_TYPES.contains(&index.op_type.as_str())
                    && index.parser.is_empty()
                    && index.columns.len() == 1
                    && schema.fields.get(index.columns[0]).is_some_and(|field| {
                        matches!(field.kind, Kind::Vector(_) | Kind::Vector64(_))
                    })
            } else {
                index.valid_key_storage(&schema)
                    && index.parser.is_empty()
                    && index.lists == 0
                    && index.op_type.is_empty()
                    && index.ivfflat_catalog_ids.is_none()
            };
            if !valid_options || !valid_prefixes || index.comment.chars().count() > 2048 {
                return Err(storage("invalid persisted secondary index options"));
            }
        }
        if schema.foreign_keys.iter().any(|key| {
            key.name.is_empty()
                || key.columns.is_empty()
                || key.columns.len() != key.referred_columns.len()
                || key
                    .columns
                    .iter()
                    .any(|&column| column >= schema.fields.len())
                || !matches!(
                    key.on_delete.as_str(),
                    "RESTRICT" | "NO ACTION" | "CASCADE" | "SET NULL" | "SET DEFAULT"
                )
                || !matches!(
                    key.on_update.as_str(),
                    "RESTRICT" | "NO ACTION" | "CASCADE" | "SET NULL" | "SET DEFAULT"
                )
        }) {
            return Err(storage("invalid persisted foreign-key metadata"));
        }
    }
    Ok(())
}

pub(crate) use crate::keys::{prefix, tenant_key};
pub(crate) use crate::system_relations::SystemTable;

#[derive(Clone, Copy, Default)]
pub(crate) struct ViewLayers<'a> {
    temporary: Option<&'a ReadTransaction>,
    snapshots: Option<&'a std::collections::BTreeMap<String, SnapshotRelation>>,
    column_copy: Option<&'a std::cell::RefCell<Option<column_layout::bulk_load::BulkCommit>>>,
}

impl<'a> ViewLayers<'a> {
    pub(crate) fn temporary(temporary: Option<&'a ReadTransaction>) -> Option<Self> {
        temporary.map(|tx| Self {
            temporary: Some(tx),
            ..Self::default()
        })
    }

    pub(crate) fn with_column_copy(
        temporary: Option<&'a ReadTransaction>,
        column_copy: &'a std::cell::RefCell<Option<column_layout::bulk_load::BulkCommit>>,
    ) -> Option<Self> {
        Some(Self {
            temporary,
            column_copy: Some(column_copy),
            snapshots: None,
        })
    }
}

#[derive(Clone, Copy)]
pub(crate) enum View<'a> {
    Read(&'a ReadTransaction, u64, Option<ViewLayers<'a>>),
    Write(&'a WriteTransaction, u64, Option<ViewLayers<'a>>),
}

pub(crate) use snapshot_rows::{SnapshotRelation, SnapshotRows};

struct PendingRow {
    id: Option<u64>,
    expected: Option<u64>,
    row: Option<Row>,
}

enum ColumnPending<'a> {
    Native(&'a WriteTransaction),
    Sql(&'a crate::rocks::sql_writes::SqlWrites),
}

impl ColumnPending<'_> {
    fn for_each_insert(
        &self,
        tenant: u64,
        table: u64,
        cancel: &AtomicBool,
        mut emit: impl FnMut(PendingRow) -> Result<bool>,
    ) -> Result<()> {
        if let Self::Native(tx) = self {
            return tx.scan_private_column_rows(cancel, |t, relation, row| {
                if t != tenant || relation != table || row.expected.is_some() || row.row.is_none() {
                    return Ok(true);
                }
                emit(PendingRow {
                    id: Some(row.row_id),
                    expected: None,
                    row: row.row,
                })
            });
        }
        let mut keep = true;
        self.for_each(tenant, table, |row| {
            if keep && row.row.is_some() {
                keep = emit(row)?;
            }
            Ok(())
        })
    }

    fn by_key(
        &self,
        tenant: u64,
        table: u64,
        index: u64,
        key: &[u8],
    ) -> Result<Option<PendingRow>> {
        match self {
            Self::Native(tx) => Ok(tx
                .column_row_by_key(tenant, table, index, key)
                .map_err(storage)?
                .map(|row| PendingRow {
                    id: Some(row.row_id),
                    expected: row.expected,
                    row: row.row,
                })),
            Self::Sql(writes) => {
                let key = crate::rocks::sql_writes::ColumnKey {
                    tenant,
                    table,
                    primary_index: index,
                    sort_key: key.into(),
                };
                writes
                    .get_column(&key)
                    .map(|delta| {
                        let row = match delta.current {
                            Some(
                                crate::rocks::sql_writes::ColumnValue::KeepIdentity(value)
                                | crate::rocks::sql_writes::ColumnValue::Insert(value),
                            ) => Some(serde_json::from_slice(value.bytes()).map_err(storage)?),
                            None => None,
                        };
                        Ok(PendingRow {
                            id: delta.origin.map(|o| o.row_id),
                            expected: delta.origin.map(|o| o.begin_seq),
                            row,
                        })
                    })
                    .transpose()
            }
        }
    }

    fn by_id(&self, tenant: u64, table: u64, id: u64) -> Result<Option<PendingRow>> {
        match self {
            Self::Native(tx) => tx
                .column_row_by_id(id)
                .map_err(storage)?
                .map(|(t, relation, _, row)| {
                    if t != tenant || relation != table {
                        return Err(storage("private row base identity mismatch"));
                    }
                    Ok(PendingRow {
                        id: Some(row.row_id),
                        expected: row.expected,
                        row: row.row,
                    })
                })
                .transpose(),
            Self::Sql(writes) => writes
                .column_by_id(tenant, table, id)
                .map(|(_, delta)| {
                    let row = match delta.current {
                        Some(crate::rocks::sql_writes::ColumnValue::KeepIdentity(value)) => {
                            Some(serde_json::from_slice(value.bytes()).map_err(storage)?)
                        }
                        _ => None,
                    };
                    Ok(PendingRow {
                        id: Some(id),
                        expected: delta.origin.map(|o| o.begin_seq),
                        row,
                    })
                })
                .transpose(),
        }
    }

    fn for_each(
        &self,
        tenant: u64,
        table: u64,
        mut emit: impl FnMut(PendingRow) -> Result<()>,
    ) -> Result<()> {
        let Self::Sql(writes) = self else {
            return Ok(());
        };
        let columns = writes.column_entries();
        for (key, delta) in columns {
            if key.tenant != tenant || key.table != table {
                continue;
            }
            let row = match delta.current {
                Some(crate::rocks::sql_writes::ColumnValue::Insert(value)) => {
                    Some(serde_json::from_slice(value.bytes()).map_err(storage)?)
                }
                _ => None,
            };
            emit(PendingRow {
                id: None,
                expected: delta.origin.map(|o| o.begin_seq),
                row,
            })?;
        }
        Ok(())
    }
}

fn column_point_value(schema: &Schema, value: i64) -> Cell {
    if schema
        .single_primary()
        .is_some_and(|i| schema.fields[i].kind == Kind::Uint64)
    {
        Cell::UInt((value as u64) ^ (1 << 63))
    } else {
        Cell::Int(value)
    }
}

pub(crate) struct ColumnAccess<'a> {
    flag: &'a AtomicBool,
    previous: bool,
}
impl Drop for ColumnAccess<'_> {
    fn drop(&mut self) {
        self.flag.store(self.previous, Ordering::Release);
    }
}

// Join ordering needs a bounded heuristic. Large relations remain incomplete
// instead of paying for a full statistics scan before the actual query scan.
pub(crate) const STATS_SCAN_ROWS: usize = 1024;

#[derive(Clone, Copy)]
pub(crate) struct ScanStats {
    pub(crate) rows: u64,
    pub(crate) bytes: u64,
    pub(crate) complete: bool,
}

/// A relation resolved in one transaction view. Repeated probes share the
/// physical table handle and namespace but read each key in that same view.
pub(crate) struct PrimaryPrefixReader<T> {
    table: T,
    name: String,
}

impl<T: ReadableTable<&'static str, &'static [u8]>> PrimaryPrefixReader<T> {
    pub(crate) fn visit(
        &self,
        schema: &Schema,
        values: &[Cell],
        cancel: &AtomicBool,
        projection: Option<&[bool]>,
        emit: &mut dyn FnMut((String, Row)) -> Result<bool>,
    ) -> Result<()> {
        let start = primary_key_prefix(&self.name, schema, values)?;
        if values.len() == schema.primary.len() {
            check_cancel(cancel)?;
            if let Some(value) = self.table.get(start.as_str()).map_err(storage)? {
                emit((
                    start,
                    decode_row(value.value(), projection).map_err(storage)?,
                ))?;
            }
            return Ok(());
        }
        let end = format!("{}0", self.name);
        for entry in self
            .table
            .range(start.as_str()..end.as_str())
            .map_err(storage)?
        {
            check_cancel(cancel)?;
            let (key, value) = entry.map_err(storage)?;
            if !key.value().starts_with(&start) {
                break;
            }
            if !emit((
                key.value().into(),
                decode_row(value.value(), projection).map_err(storage)?,
            ))? {
                break;
            }
        }
        Ok(())
    }
}

impl View<'_> {
    /// Resolve one visible row on a column table directly by primary key cells.
    pub(crate) fn column_row_by_primary(
        &self,
        name: &str,
        tenant: u64,
        schema: &Schema,
        values: &[Cell],
    ) -> Result<Option<Row>> {
        if schema.primary.is_empty() {
            return Ok(None);
        }
        let table = schema
            .id
            .ok_or_else(|| storage("missing column table identity"))?;
        let index = column_primary_index(schema)?;
        let kinds = schema
            .primary
            .iter()
            .map(|&i| schema.fields[i].kind.clone())
            .collect::<Vec<_>>();
        let key = column_format::sort_key(&kinds, values)?;
        let pending = match self {
            Self::Write(tx, _, _) if tx.has_column_pending() => Some(ColumnPending::Native(tx)),
            Self::Read(tx, _, _) => tx.sql_writes().map(|writes| ColumnPending::Sql(writes)),
            _ => None,
        };
        if let Some(pending) = pending
            && let Some(row) = pending.by_key(tenant, table, index, &key)?
        {
            return Ok(row.row);
        }
        if self.private_new_column_table(name, tenant, schema)? {
            return Ok(None);
        }
        let snapshot = match self {
            Self::Read(tx, _, _) => *tx,
            Self::Write(tx, _, _) => tx.column_read_snapshot(),
        };
        let view = column_mvcc::ReadView::borrow_snapshot(snapshot).map_err(storage)?;
        let Some((id, seq)) =
            column_layout::lookup(&view, tenant, table, index, &key, 100_000, MAX_SCAN)
                .map_err(storage)?
        else {
            return Ok(None);
        };
        column_layout::read_version_projected(&view, tenant, table, id, seq, MAX_SCAN, None)
            .map_err(storage)
    }

    pub(crate) fn is_committed_read(&self) -> bool {
        matches!(self, Self::Read(tx, _, _) if tx.sql_writes().is_none())
    }

    pub(crate) fn column_ids_initialized(&self) -> Result<bool> {
        let snapshot = match self {
            Self::Read(tx, _, _) => *tx,
            Self::Write(tx, _, _) => tx.column_read_snapshot(),
        };
        snapshot.column_ids_initialized().map_err(storage)
    }

    pub(crate) fn column_access(&self) -> Option<ColumnAccess<'_>> {
        let flag = match self {
            Self::Read(tx, _, _) if tx.column_candidate() => &tx.column_access,
            Self::Write(tx, _, _) if tx.column_candidate() => &tx.column_access,
            _ => return None,
        };
        Some(ColumnAccess {
            flag,
            previous: flag.swap(true, Ordering::AcqRel),
        })
    }

    fn column_allowed(&self) -> bool {
        // Every engine opens the column layout. SQL sees those tables without a
        // per-call opt-in; damaged markers still fail closed.
        match self {
            Self::Read(tx, _, _) => tx.column_candidate(),
            Self::Write(tx, _, _) => tx.column_candidate(),
        }
    }

    pub(crate) fn column_table(&self, name: &str) -> Result<Option<(u64, Schema)>> {
        #[cfg(test)]
        COLUMN_TABLE_LOOKUPS.with(|count| count.set(count.get() + 1));
        if self.is_snapshot_relation(name) {
            return Ok(None);
        }
        let (schema, tenant) = self.schema_metadata(name)?;
        let (Some(tenant), Some(id)) = (tenant, schema.id) else {
            return Ok(None);
        };
        let key = column_catalog::layout_key(tenant, id);
        let marker = match self {
            Self::Read(tx, _, _) => tx.column_get(key),
            Self::Write(tx, _, _) => tx.column_get(key),
        }
        .map_err(storage)?;
        match marker.as_deref() {
            None => Ok(None),
            Some([1]) if self.column_allowed() => Ok(Some((tenant, schema))),
            other => {
                column_catalog::require_legacy_layout(other)?;
                Ok(None)
            }
        }
    }

    /// Expose a typed morsel scan bound strictly to this read-only snapshot.
    #[cfg(test)]
    pub(crate) fn with_scan(
        &self,
        name: &str,
        spec: &column_engine_read::ScanSpec,
        budget: &crate::batch::lease::Budget,
        cancel: &AtomicBool,
        run: impl FnOnce(column_engine_read::ScanSource<'_>) -> Result<()>,
    ) -> Result<()> {
        self.with_scan_with_io(name, spec, budget, cancel, None, run)
    }

    pub(crate) fn with_scan_with_io(
        &self,
        name: &str,
        spec: &column_engine_read::ScanSpec,
        budget: &crate::batch::lease::Budget,
        cancel: &AtomicBool,
        io: Option<&crate::rocks::ScanIo<'_>>,
        run: impl FnOnce(column_engine_read::ScanSource<'_>) -> Result<()>,
    ) -> Result<()> {
        check_cancel(cancel)?;
        if let Some(temporary) = self.layers().temporary
            && temporary.scan_table_record_with_io(
                CATALOG,
                &tenant_key(self.tenant(), name),
                io,
                |_| Ok(()),
            )?
        {
            self.scan_database_exists(name.split('.').next().unwrap(), io)?;
            return Err(Error::unsupported(
                "vectorized morsel scan does not support temporary tables",
            ));
        }
        let Self::Read(tx, _, _) = self else {
            return Err(Error::unsupported(
                "vectorized morsel scan requires a committed read-only snapshot",
            ));
        };
        if tx.sql_writes().is_some() {
            return Err(Error::unsupported(
                "vectorized morsel scan does not support uncommitted staged writes",
            ));
        }
        let _access = self.column_access();
        self.check_system_table_visibility_with_io(name, io)?;
        if self.virtual_system_table_with_io(name, io)?.is_some() {
            return Err(Error::unsupported(
                "vectorized morsel scan requires a column table",
            ));
        }
        if let Some((database, _)) = name.split_once('.') {
            self.scan_database_exists(database, io)?;
        }
        // Keep the reservations through resolution and schema binding, including errors.
        let reservations = std::cell::RefCell::new(Vec::new());
        // Match read_relation: validate both tables before reading or
        // charging any subscription records.
        tx.open_table_with_io(crate::publication_storage::SUBSCRIPTIONS, io)
            .map_err(crate::rocks::scan_read_error)?;
        tx.open_table_with_io(crate::publication_storage::PUBLICATIONS, io)
            .map_err(crate::rocks::scan_read_error)?;
        let read = |definition, key: String| -> Result<Option<Vec<u8>>> {
            let mut result = None;
            tx.scan_table_record_with_io(definition, &key, io, |bytes| {
                crate::publication_storage::check_record_size(bytes)?;
                let bound = bytes
                    .len()
                    .checked_mul(128)
                    .and_then(|v| v.checked_add(4096))
                    .ok_or_else(|| Error::resource("publication metadata budget overflow"))?;
                let ticket = budget.reserve(bound)?;
                result = Some(bytes.to_vec());
                reservations.borrow_mut().push(ticket);
                Ok(())
            })?;
            Ok(result)
        };
        let resolved = crate::publication_storage::resolve_relation_with(
            self.tenant(),
            name,
            |tenant, database| {
                read(
                    crate::publication_storage::SUBSCRIPTIONS,
                    crate::publication_storage::subscription_key(tenant, database),
                )?
                .map(|bytes| crate::publication_storage::valid_record(&bytes))
                .transpose()
            },
            |tenant, publication| {
                read(
                    crate::publication_storage::PUBLICATIONS,
                    crate::publication_storage::publication_key(tenant, publication),
                )?
                .map(|bytes| crate::publication_storage::valid_record(&bytes))
                .transpose()
            },
        )?;
        let (tenant, key) = resolved.map_or_else(
            || (self.tenant(), self.key(name)),
            |resolved| (resolved.tenant, tenant_key(resolved.tenant, &resolved.name)),
        );
        // Fields drop in declaration order, so the charge outlives the schema.
        struct ChargedSchema {
            schema: Schema,
            _ticket: crate::batch::lease::Reservation,
        }
        let (schema, ticket) = tx
            .scan_catalog_schema_with_io(&key, budget, io)?
            .ok_or_else(|| Error::new(1146, "42S02", format!("no such table {name}")))?;
        let schema = ChargedSchema {
            schema,
            _ticket: ticket,
        };
        let Some(table) = schema.schema.id else {
            return Err(Error::unsupported(
                "vectorized morsel scan requires a column table",
            ));
        };
        let marker = tx.column_with_optional_pinned_with_io(
            &column_catalog::layout_key(tenant, table),
            io,
            |bytes| {
                if bytes == [1] && self.column_allowed() {
                    return Ok(true);
                }
                column_catalog::require_legacy_layout(Some(bytes))?;
                Ok(false)
            },
        )?;
        if marker != Some(true) {
            return Err(Error::unsupported(
                "vectorized morsel scan requires a column table",
            ));
        }
        let view = column_mvcc::ReadView::borrow_snapshot_with_io(tx, io)
            .map_err(crate::rocks::scan_read_error)?;
        if spec.batch_rows == 0 {
            return Err(storage("scan spec batch_rows must be positive"));
        }
        let source = column_engine_read::ScanSource::open(
            &view,
            tenant,
            table,
            &schema.schema,
            spec,
            budget,
            cancel,
            io,
        )?;
        run(source)
    }

    pub(crate) fn private_new_column_table(
        &self,
        name: &str,
        tenant: u64,
        schema: &Schema,
    ) -> Result<bool> {
        let Self::Write(tx, _, _) = self else {
            return Ok(false);
        };
        let table = schema
            .id
            .ok_or_else(|| storage("missing column table identity"))?;
        if !tx.is_new_column_table(tenant, table) {
            return Ok(false);
        }
        let (resolved_tenant, key) = self.read_relation(name)?;
        let (current, current_tenant) = self.schema_metadata(name)?;
        if resolved_tenant != tenant
            || current_tenant != Some(tenant)
            || current.id != Some(table)
            || key != self.key(name)
            || {
                let snapshot = tx
                    .column_read_snapshot()
                    .open_table(CATALOG)
                    .map_err(storage)?;
                if let Some(old) = snapshot.get(key.as_str()).map_err(storage)? {
                    let prior: Schema = serde_json::from_slice(old.value()).map_err(storage)?;
                    !prior
                        .id
                        .is_some_and(|id| id != table && tx.retired_column_table(tenant, id))
                } else {
                    false
                }
            }
        {
            return Err(storage(
                "private SQL table identity conflicts with committed catalog",
            ));
        }
        column_catalog::validate_private_new_table(tx, tenant, table, schema).map_err(storage)?;
        Ok(true)
    }

    #[allow(clippy::too_many_arguments)] // Carries the existing scan options and visitor across the storage boundary.
    fn column_scan(
        &self,
        name: &str,
        tenant: u64,
        schema: &Schema,
        cancel: &AtomicBool,
        point: Option<&[Cell]>,
        projection: Option<&[bool]>,
        prefilter: Option<ScanPrefilter<'_>>,
        emit: &mut RowVisitor<'_>,
    ) -> Result<()> {
        self.column_scan_pruned(
            name,
            tenant,
            schema,
            cancel,
            point,
            projection,
            prefilter,
            &[],
            None,
            None,
            true,
            emit,
        )
    }

    fn private_copy(
        &self,
        tenant: u64,
        table: u64,
    ) -> Result<Option<std::cell::Ref<'_, column_layout::bulk_load::BulkCommit>>> {
        let Self::Write(tx, _, _) = self else {
            return Ok(None);
        };
        if !tx.private_column_copy(tenant, table) {
            return Ok(None);
        }
        let copy = self
            .layers()
            .column_copy
            .ok_or_else(|| storage("missing private copy view"))?;
        std::cell::Ref::filter_map(copy.borrow(), |copy| {
            copy.as_ref()
                .filter(|copy| copy.identity() == (tenant, table))
        })
        .map(Some)
        .map_err(|_| storage("missing private copy blocks"))
    }

    #[allow(clippy::too_many_arguments)]
    fn column_scan_pruned(
        &self,
        name: &str,
        tenant: u64,
        schema: &Schema,
        cancel: &AtomicBool,
        point: Option<&[Cell]>,
        projection: Option<&[bool]>,
        mut prefilter: Option<ScanPrefilter<'_>>,
        column_prune: &[(usize, column_engine_read::PruneOp)],
        prefix: Option<&[u8]>,
        mut early_filter: Option<ScanPrefilter<'_>>,
        output_key: bool,
        emit: &mut RowVisitor<'_>,
    ) -> Result<()> {
        let table = schema
            .id
            .ok_or_else(|| storage("missing column table identity"))?;
        let index = column_primary_index(schema)?;
        let pending = match self {
            Self::Write(tx, _, _) if tx.has_column_pending() => Some(ColumnPending::Native(tx)),
            Self::Read(tx, _, _) => tx.sql_writes().map(|writes| ColumnPending::Sql(writes)),
            _ => None,
        };
        let table_key = if output_key {
            Some(self.read_key(name)?)
        } else {
            None
        };
        let mut scan_projection = (0..schema.fields.len())
            .map(|i| {
                projection.is_none_or(|p| p.get(i).copied().unwrap_or(true))
                    || prefilter
                        .as_ref()
                        .is_some_and(|p| p.projection.get(i).copied().unwrap_or(true))
            })
            .collect::<Vec<_>>();
        if output_key {
            for &primary in &schema.primary {
                scan_projection[primary] = true;
            }
        }
        let mut visit = |id: Option<u64>, mut row: Row| -> Result<bool> {
            check_cancel(cancel)?;
            #[cfg(test)]
            if output_key {
                COLUMN_KEY_CANDIDATE_TRACE.with(|count| count.set(count.get() + 1));
            }
            if let Some(filter) = prefilter.as_mut()
                && !(filter.filter)(&row)?
            {
                return Ok(true);
            }
            #[cfg(test)]
            if output_key {
                COLUMN_OUTPUT_KEY_TRACE.with(|count| count.set(count.get() + 1));
            }
            let key = match &table_key {
                None => String::new(),
                Some(table_key) if schema.primary.is_empty() => row_key(
                    table_key,
                    id.ok_or_else(|| storage("missing physical row identity"))? as i64,
                ),
                Some(table_key) => primary_row_key(table_key, schema, &row)?,
            };
            if let Some(projection) = projection {
                for (i, cell) in row.iter_mut().enumerate() {
                    if !projection.get(i).copied().unwrap_or(true) {
                        *cell = Cell::Null;
                    }
                }
            }
            emit((key, row))
        };
        if self.private_new_column_table(name, tenant, schema)? {
            if let Some(copy) = self.private_copy(tenant, table)? {
                return copy.for_each_private_row(Some(&scan_projection), cancel, |id, row| {
                    visit(Some(id), std::mem::take(row))
                });
            }
            let mut stopped = false;
            let mut point_hit = false;
            if let Some(ColumnPending::Native(tx)) = &pending {
                if let Some(values) = point {
                    let kinds = schema
                        .primary
                        .iter()
                        .map(|&i| schema.fields[i].kind.clone())
                        .collect::<Vec<_>>();
                    let key = column_format::sort_key(&kinds, values)?;
                    if let Some(row) = tx
                        .column_row_by_key(tenant, table, index, &key)
                        .map_err(storage)?
                    {
                        if row.expected.is_some() {
                            return Err(storage("private new table has committed row identity"));
                        }
                        if let Some(value) = row.row {
                            point_hit = true;
                            stopped = !visit(Some(row.row_id), value)?;
                        }
                    }
                } else {
                    tx.scan_private_column_rows(cancel, |t, relation, row| {
                        if stopped || t != tenant || relation != table {
                            return Ok(!stopped);
                        }
                        if row.expected.is_some() {
                            return Err(storage("private new table has committed row identity"));
                        }
                        row.row.map_or(Ok(true), |value| {
                            let keep = visit(Some(row.row_id), value)?;
                            stopped = !keep;
                            Ok(keep)
                        })
                    })?;
                }
            }
            if !stopped && !point_hit {
                let Self::Write(tx, _, _) = self else {
                    return Ok(());
                };
                column_catalog::for_each_unpublished_sql_row(
                    tx,
                    tenant,
                    table,
                    schema,
                    point,
                    cancel,
                    |id, row| {
                        let keep = visit(Some(id), row)?;
                        stopped = !keep;
                        Ok(keep)
                    },
                )?;
            }
            return Ok(());
        }
        let snapshot = match self {
            Self::Read(tx, _, _) => *tx,
            Self::Write(tx, _, _) => tx.column_read_snapshot(),
        };
        let view = column_mvcc::ReadView::borrow_snapshot(snapshot).map_err(storage)?;
        if let Some(values) = point {
            let kinds = schema
                .primary
                .iter()
                .map(|&i| schema.fields[i].kind.clone())
                .collect::<Vec<_>>();
            let key = column_format::sort_key(&kinds, values)?;
            if let Some(row) = pending
                .as_ref()
                .map(|pending| pending.by_key(tenant, table, index, &key))
                .transpose()?
                .flatten()
            {
                if let Some(value) = row.row {
                    visit(row.id, value)?;
                }
                return Ok(());
            }
            if let Some((id, seq, located)) =
                column_layout::lookup_located(&view, tenant, table, index, &key, 100_000, MAX_SCAN)
                    .map_err(storage)?
                && let Some(row) = column_layout::read_version_projected_located(
                    &view,
                    tenant,
                    table,
                    id,
                    seq,
                    MAX_SCAN,
                    Some(&scan_projection),
                    located.as_ref(),
                )
                .map_err(storage)?
            {
                visit(Some(id), row)?;
            }
            return Ok(());
        }
        let inputs = column_layout::scan_coverage(&view, tenant, table, 100_000, MAX_SCAN)
            .map_err(storage)?;
        if !self.is_committed_read() || pending.is_some() {
            early_filter = None;
        }
        let predicates = early_filter.as_ref().map_or_else(
            || vec![false; schema.fields.len()],
            |filter| filter.projection.to_vec(),
        );
        let catalog = column_catalog::catalog_snapshot(snapshot, tenant, table).map_err(storage)?;
        let prune = bind_column_prune(column_prune, schema, &catalog.schema);
        // Insertions have no old block identity and are emitted independently.
        // Updates/deletes still require visiting their base identities below.
        let deletes = match &pending {
            Some(ColumnPending::Native(tx)) => tx.column_base_deletes(tenant, table, cancel)?,
            _ => None,
        };
        let private_base_rows = match (&pending, &deletes) {
            (_, Some(rows)) => !rows.is_empty(),
            (Some(ColumnPending::Native(_)), None) => true,
            (Some(pending), None) if !prune.is_empty() || prefix.is_some() => {
                let mut found = false;
                pending.for_each(tenant, table, |row| {
                    found |= row.expected.is_some();
                    Ok(())
                })?;
                found
            }
            _ => false,
        };
        let private_by_id = |pending: &ColumnPending<'_>, id: u64| {
            if let Some(rows) = &deletes {
                return Ok(rows
                    .binary_search_by_key(&id, |entry| entry.0)
                    .ok()
                    .map(|i| PendingRow {
                        id: Some(id),
                        expected: Some(rows[i].1),
                        row: None,
                    }));
            }
            pending.by_id(tenant, table, id)
        };
        let mut stopped = false;
        let trace = column_engine_read::scan_rows(
            &view,
            tenant,
            table,
            column_engine_read::ScanRowsRequest {
                scan: column_engine_read::ScanRequest {
                    schema,
                    projection: &scan_projection,
                    predicate_columns: &predicates,
                    inputs: &inputs,
                    budget: MAX_SCAN,
                    cancel,
                },
                private: &[],
                target: None,
            },
            |block| {
                if private_base_rows {
                    return Ok(true);
                }
                let prefix_matches = prefix.is_none_or(|prefix| {
                    !block
                        .max_sort_key
                        .as_deref()
                        .is_some_and(|max| max < prefix)
                        && !block
                            .min_sort_key
                            .as_deref()
                            .is_some_and(|min| min > prefix && !min.starts_with(prefix))
                });
                Ok(prefix_matches
                    && prune
                        .iter()
                        .all(|p| p.may_match_block(block, &catalog.schema)))
            },
            |row| match early_filter.as_mut() {
                Some(filter) => (filter.filter)(row),
                None => Ok(true),
            },
            |batch, identities| {
                for (i, identity) in identities.iter().enumerate() {
                    if let Some(pending) = &pending
                        && let Some(private) = private_by_id(pending, identity.row_id)?
                    {
                        if private.expected != identity.begin_seq {
                            return Err(storage("private row base identity mismatch"));
                        }
                        if let Some(row) = private.row
                            && !visit(Some(identity.row_id), row)?
                        {
                            stopped = true;
                            return Ok(false);
                        }
                        continue;
                    }
                    let row = (0..schema.fields.len())
                        .map(|column| {
                            if scan_projection[column] {
                                batch.row(i).value(column).map(|value| value.into_cell())
                            } else {
                                Ok(Cell::Null)
                            }
                        })
                        .collect::<Result<Row>>()?;
                    if !visit(Some(identity.row_id), row)? {
                        stopped = true;
                        return Ok(false);
                    }
                }
                Ok(true)
            },
        )?;
        #[cfg(test)]
        COLUMN_BATCH_TRACE.with(|slot| *slot.borrow_mut() = Some(trace));
        #[cfg(not(test))]
        let _ = trace;
        if !stopped {
            let hot = for_each_column_hot_observed(
                &view,
                tenant,
                table,
                cancel,
                MAX_SCAN,
                None,
                |id, seq, mut row, _| {
                    if row.len() != schema.fields.len() {
                        return Err(storage("invalid hot row width"));
                    }
                    if let Some(pending) = &pending
                        && let Some(private) = private_by_id(pending, id)?
                    {
                        if private.expected != Some(seq) {
                            return Err(storage("private row base identity mismatch"));
                        }
                        if let Some(row) = private.row {
                            check_column_hot_row(&row, &scan_projection)?;
                            stopped = !visit(Some(id), row)?;
                        }
                    } else {
                        check_column_hot_row(&row, &scan_projection)?;
                        for (i, cell) in row.iter_mut().enumerate() {
                            if !scan_projection[i] {
                                *cell = Cell::Null;
                            }
                        }
                        stopped = !visit(Some(id), row)?;
                    }
                    Ok(!stopped)
                },
            );
            hot?;
        }
        if !stopped && let Some(pending) = &pending {
            pending.for_each_insert(tenant, table, cancel, |private| match private.row {
                Some(row) => visit(private.id, row),
                None => Ok(true),
            })?;
        }
        Ok(())
    }
    pub(crate) fn format_version(&self) -> Result<u64> {
        macro_rules! read {
            ($tx:expr) => {
                $tx.open_table(FORMAT)
                    .map_err(storage)?
                    .get("version")
                    .map_err(storage)?
                    .map(|value| value.value())
                    .ok_or_else(|| storage("missing storage format version"))?
            };
        }
        Ok(match self {
            Self::Read(tx, _, _) => read!(tx),
            Self::Write(tx, _, _) => read!(tx),
        })
    }

    pub(crate) fn subscription(
        &self,
        tenant: u64,
        database: &str,
    ) -> Result<Option<crate::publication_storage::Subscription>> {
        match self {
            Self::Read(tx, _, _) => crate::publication_storage::read_subscription(
                &tx.open_table(crate::publication_storage::SUBSCRIPTIONS)
                    .map_err(storage)?,
                tenant,
                database,
            ),
            Self::Write(tx, _, _) => crate::publication_storage::read_subscription(
                &tx.open_table(crate::publication_storage::SUBSCRIPTIONS)
                    .map_err(storage)?,
                tenant,
                database,
            ),
        }
    }

    pub(crate) fn check_drop_database(&self, tenant: u64, database: &str) -> Result<()> {
        match self {
            Self::Read(tx, _, _) => crate::publication_storage::check_drop_database(
                &tx.open_table(crate::publication_storage::PUBLICATIONS)
                    .map_err(storage)?,
                tenant,
                database,
            ),
            Self::Write(tx, _, _) => crate::publication_storage::check_drop_database(
                &tx.open_table(crate::publication_storage::PUBLICATIONS)
                    .map_err(storage)?,
                tenant,
                database,
            ),
        }
    }

    fn layers(&self) -> ViewLayers<'_> {
        match self {
            Self::Read(_, _, layers) | Self::Write(_, _, layers) => layers.unwrap_or_default(),
        }
    }

    pub(crate) fn with_snapshot_relations<'b>(
        &'b self,
        snapshots: &'b std::collections::BTreeMap<String, SnapshotRelation>,
    ) -> View<'b> {
        let layers = ViewLayers {
            snapshots: Some(snapshots),
            ..self.layers()
        };
        match self {
            Self::Read(tx, tenant, _) => View::Read(tx, *tenant, Some(layers)),
            Self::Write(tx, tenant, _) => View::Write(tx, *tenant, Some(layers)),
        }
    }

    fn snapshot_relation(&self, name: &str) -> Option<&SnapshotRelation> {
        self.layers().snapshots?.get(name)
    }

    pub(crate) fn is_snapshot_relation(&self, name: &str) -> bool {
        self.snapshot_relation(name).is_some()
    }

    pub(crate) fn without_temporary(&self) -> View<'_> {
        let layers = Some(ViewLayers {
            temporary: None,
            ..self.layers()
        });
        match self {
            Self::Read(tx, tenant, _) => View::Read(tx, *tenant, layers),
            Self::Write(tx, tenant, _) => View::Write(tx, *tenant, layers),
        }
    }

    pub(crate) fn with_tenant(&self, tenant: u64) -> View<'_> {
        match self {
            Self::Read(tx, _, _) => View::Read(tx, tenant, None),
            Self::Write(tx, _, _) => View::Write(tx, tenant, None),
        }
    }

    pub(crate) fn temporary(&self, name: &str) -> Result<Option<View<'_>>> {
        let Some(tx) = self.layers().temporary else {
            return Ok(None);
        };
        if self.is_snapshot_relation(name) {
            return Ok(None);
        }
        let tenant = self.tenant();
        let key = tenant_key(tenant, name);
        if tx
            .open_table(CATALOG)
            .map_err(storage)?
            .get(key.as_str())
            .map_err(storage)?
            .is_some()
        {
            self.database_exists(name.split('.').next().unwrap())?;
            // The session store is column-only. Opt in for this read snapshot so
            // schema and row access share the caller's temporary transaction.
            if tx.column_candidate() {
                tx.column_access.store(true, Ordering::Release);
            }
            Ok(Some(View::Read(tx, tenant, None)))
        } else {
            Ok(None)
        }
    }

    /// Existing user-created databases retain precedence over the new virtual
    /// system namespace so an upgrade cannot hide preexisting data.
    pub(crate) fn virtual_system_database(&self, name: &str) -> Result<bool> {
        self.virtual_system_database_with_io(name, None)
    }

    fn virtual_system_database_with_io(
        &self,
        name: &str,
        io: Option<&crate::rocks::ScanIo<'_>>,
    ) -> Result<bool> {
        if !crate::system_relations::is_virtual_database(name) {
            return Ok(false);
        }
        let key = self.key(name);
        let exists = match self {
            Self::Read(tx, _, _) if io.is_some() => {
                tx.scan_table_record_with_io(DATABASES, &key, io, |_| Ok(()))?
            }
            Self::Read(tx, _, _) => {
                #[cfg(test)]
                {
                    tx.scan_table_record(DATABASES, &key, |_| Ok(()))?
                }
                #[cfg(not(test))]
                {
                    tx.open_table(DATABASES)
                        .map_err(storage)?
                        .get(key.as_str())
                        .map_err(storage)?
                        .is_some()
                }
            }
            Self::Write(tx, _, _) => tx
                .open_table(DATABASES)
                .map_err(storage)?
                .get(key.as_str())
                .map_err(storage)?
                .is_some(),
        };
        Ok(!exists)
    }

    pub(crate) fn virtual_system_table(&self, name: &str) -> Result<Option<SystemTable>> {
        self.virtual_system_table_with_io(name, None)
    }

    fn virtual_system_table_with_io(
        &self,
        name: &str,
        io: Option<&crate::rocks::ScanIo<'_>>,
    ) -> Result<Option<SystemTable>> {
        let (database, table) = match name {
            SYSTEM_USER_TABLE => (SYSTEM_DATABASE, SystemTable::User),
            SYSTEM_ROLE_TABLE => (SYSTEM_DATABASE, SystemTable::Role),
            SYSTEM_ACCOUNT_TABLE => (SYSTEM_DATABASE, SystemTable::Account),
            SYSTEM_DATABASE_TABLE => (SYSTEM_DATABASE, SystemTable::Database),
            SYSTEM_TABLES_TABLE => (SYSTEM_DATABASE, SystemTable::Tables),
            SYSTEM_COLUMNS_TABLE => (SYSTEM_DATABASE, SystemTable::Columns),
            SYSTEM_INDEXES_TABLE => (SYSTEM_DATABASE, SystemTable::Indexes),
            SYSTEM_USER_GRANT_TABLE => (SYSTEM_DATABASE, SystemTable::UserGrant),
            SYSTEM_ROLE_GRANT_TABLE => (SYSTEM_DATABASE, SystemTable::RoleGrant),
            SYSTEM_ROLE_PRIVS_TABLE => (SYSTEM_DATABASE, SystemTable::RolePrivs),
            SYSTEM_ROLE_RULE_TABLE => (SYSTEM_DATABASE, SystemTable::RoleRule),
            SYSTEM_PUBLICATIONS_TABLE => (SYSTEM_DATABASE, SystemTable::Publications),
            SYSTEM_SUBSCRIPTIONS_TABLE => (SYSTEM_DATABASE, SystemTable::Subscriptions),
            SYSTEM_INFORMATION_COLUMNS_TABLE => {
                (INFORMATION_SCHEMA_DATABASE, SystemTable::InformationColumns)
            }
            SYSTEM_INFORMATION_SCHEMATA_TABLE => (
                INFORMATION_SCHEMA_DATABASE,
                SystemTable::InformationSchemata,
            ),
            SYSTEM_INFORMATION_TABLES_TABLE => {
                (INFORMATION_SCHEMA_DATABASE, SystemTable::InformationTables)
            }
            SYSTEM_INFORMATION_VIEWS_TABLE => {
                (INFORMATION_SCHEMA_DATABASE, SystemTable::InformationViews)
            }
            SYSTEM_STATISTICS_TABLE => (INFORMATION_SCHEMA_DATABASE, SystemTable::Statistics),
            _ => {
                let Some(table) = crate::system_relations::lookup(name) else {
                    return Ok(None);
                };
                if matches!(table, SystemTable::Static(_))
                    && table.database() == SYSTEM_DATABASE
                    && matches!(self, Self::Read(_, tenant, _) | Self::Write(_, tenant, _) if *tenant != 0)
                {
                    return Ok(None);
                }
                (table.database(), table)
            }
        };
        Ok(self
            .virtual_system_database_with_io(database, io)?
            .then_some(table))
    }

    pub(crate) fn check_system_table_visibility(&self, name: &str) -> Result<()> {
        self.check_system_table_visibility_with_io(name, None)
    }

    fn check_system_table_visibility_with_io(
        &self,
        name: &str,
        io: Option<&crate::rocks::ScanIo<'_>>,
    ) -> Result<()> {
        if self.tenant() != 0
            && self.virtual_system_table_with_io(name, io)? == Some(SystemTable::Pitr)
        {
            return Err(Error::new(1146, "42S02", format!("no such table {name}")));
        }
        if matches!(self, Self::Read(_, tenant, _) | Self::Write(_, tenant, _) if *tenant != 0)
            && self.virtual_system_table_with_io(name, io)? == Some(SystemTable::Account)
        {
            return Err(Error::new(
                1064,
                "42000",
                "system account catalog is not accessible",
            ));
        }
        Ok(())
    }

    pub(crate) fn check_tenant(&self) -> Result<()> {
        fn check(table: &impl ReadableTable<u64, u8>, tenant: u64) -> Result<()> {
            match table
                .get(tenant)
                .map_err(storage)?
                .map(|marker| marker.value())
            {
                Some(1) => Ok(()),
                Some(_) => Err(storage("invalid tenant namespace marker")),
                None => Err(Error::new(1045, "28000", "unknown tenant namespace")),
            }
        }
        match self {
            Self::Read(_, 0, _) | Self::Write(_, 0, _) => Ok(()),
            Self::Read(tx, tenant, _) => check(&tx.open_table(TENANTS).map_err(storage)?, *tenant),
            Self::Write(tx, tenant, _) => check(&tx.open_table(TENANTS).map_err(storage)?, *tenant),
        }
    }

    pub(crate) fn tenant(&self) -> u64 {
        match self {
            Self::Read(_, tenant, _) | Self::Write(_, tenant, _) => *tenant,
        }
    }

    pub(crate) fn key(&self, name: &str) -> String {
        tenant_key(self.tenant(), name)
    }

    /// The current persistent IDs determine which name-based grants can
    /// authorize a frozen table. Temporary tables and subscriptions do not
    /// contribute identities to this lookup.
    pub(crate) fn snapshot_privilege_scope(
        &self,
        name: &str,
        database_id: u64,
        table_id: u64,
    ) -> Result<String> {
        let (database, _) = name
            .split_once('.')
            .ok_or_else(|| storage("invalid qualified snapshot relation"))?;
        let database_key = self.key(database);
        let table_key = self.key(name);
        macro_rules! scope {
            ($tx:expr) => {{
                let databases = $tx.open_table(DATABASE_IDS).map_err(storage)?;
                let current = databases.get(database_key.as_str()).map_err(storage)?;
                if current.is_none_or(|value| value.value() != database_id) {
                    return Ok("*".to_owned());
                }
                let catalog = $tx.open_table(CATALOG).map_err(storage)?;
                if let Some(value) = catalog.get(table_key.as_str()).map_err(storage)? {
                    let schema: Schema = serde_json::from_slice(value.value()).map_err(storage)?;
                    if schema.database_id == Some(database_id) && schema.id == Some(table_id) {
                        return Ok(name.to_owned());
                    }
                }
            }};
        }
        match self {
            Self::Read(tx, _, _) => scope!(tx),
            Self::Write(tx, _, _) => scope!(tx),
        }
        Ok(format!("{database}.*"))
    }

    pub(crate) fn read_key(&self, name: &str) -> Result<String> {
        Ok(self.read_relation(name)?.1)
    }

    fn read_relation(&self, name: &str) -> Result<(u64, String)> {
        if name.starts_with(crate::schema::SNAPSHOT_RELATION_PREFIX) {
            return Err(Error::unsupported(
                "live table access for a historical relation",
            ));
        }
        let resolved = match self {
            Self::Read(tx, tenant, _) => crate::publication_storage::resolve_relation(
                &tx.open_table(crate::publication_storage::SUBSCRIPTIONS)
                    .map_err(storage)?,
                &tx.open_table(crate::publication_storage::PUBLICATIONS)
                    .map_err(storage)?,
                *tenant,
                name,
            )?,
            Self::Write(tx, tenant, _) => crate::publication_storage::resolve_relation(
                &tx.open_table(crate::publication_storage::SUBSCRIPTIONS)
                    .map_err(storage)?,
                &tx.open_table(crate::publication_storage::PUBLICATIONS)
                    .map_err(storage)?,
                *tenant,
                name,
            )?,
        };
        if let Some(resolved) = resolved {
            Ok((resolved.tenant, tenant_key(resolved.tenant, &resolved.name)))
        } else {
            Ok((self.tenant(), self.key(name)))
        }
    }

    pub(crate) fn schema(&self, name: &str) -> Result<Schema> {
        if let Some(relation) = self.snapshot_relation(name) {
            return Ok(relation.schema.clone());
        }
        let (schema, tenant) = self.schema_metadata(name)?;
        if let (Some(tenant), Some(id)) = (tenant, schema.id) {
            let marker_key = column_catalog::layout_key(tenant, id);
            let marker = match self {
                Self::Read(tx, _, _) => tx.column_get(marker_key),
                Self::Write(tx, _, _) => tx.column_get(marker_key),
            }
            .map_err(storage)?;
            if !(self.column_allowed() && marker.as_deref() == Some(&[1])) {
                column_catalog::require_legacy_layout(marker.as_deref())?;
            }
        }
        Ok(schema)
    }

    // Metadata-only callers (such as dependency discovery and grant target
    // validation) may inspect column tables without enabling row access.
    // Subsequent data access still goes through the regular layout guard.
    pub(crate) fn constraint_schema(&self, name: &str) -> Result<Schema> {
        let (schema, tenant) = self.schema_metadata(name)?;
        if let (Some(tenant), Some(id)) = (tenant, schema.id) {
            let marker_key = column_catalog::layout_key(tenant, id);
            let (marker, candidate) = match self {
                Self::Read(tx, _, _) => (tx.column_get(marker_key), tx.column_candidate()),
                Self::Write(tx, _, _) => (tx.column_get(marker_key), tx.column_candidate()),
            };
            let marker = marker.map_err(storage)?;
            if !(candidate && marker.as_deref() == Some(&[1])) {
                column_catalog::require_legacy_layout(marker.as_deref())?;
            }
        }
        Ok(schema)
    }

    // The source tenant is returned with persisted metadata so a caller that
    // implements a column-aware access path can resolve the matching layout.
    // Temporary and virtual relations have no persistent layout marker.
    fn schema_metadata(&self, name: &str) -> Result<(Schema, Option<u64>)> {
        if let Some(temporary) = self.temporary(name)? {
            return temporary.schema(name).map(|schema| (schema, None));
        }
        self.check_system_table_visibility(name)?;
        if let Some(table) = self.virtual_system_table(name)? {
            return table.schema().map(|schema| (schema, None));
        }
        if let Some((database, _)) = name.split_once('.') {
            self.database_exists(database)?;
        }
        fn get(
            table: &impl ReadableTable<&'static str, &'static [u8]>,
            name: &str,
            key: &str,
        ) -> Result<Schema> {
            let bytes = table
                .get(key)
                .map_err(storage)?
                .ok_or_else(|| Error::new(1146, "42S02", format!("no such table {name}")))?;
            serde_json::from_slice(bytes.value()).map_err(storage)
        }
        let (tenant, key) = self.read_relation(name)?;
        let schema = match self {
            Self::Read(tx, _, _) => get(&tx.open_table(CATALOG).map_err(storage)?, name, &key),
            Self::Write(tx, _, _) => get(&tx.open_table(CATALOG).map_err(storage)?, name, &key),
        }?;
        Ok((schema, Some(tenant)))
    }
    pub(crate) fn scan_stats(
        &self,
        name: &str,
        cancel: &AtomicBool,
        row_limit: usize,
    ) -> Result<ScanStats> {
        if self.is_snapshot_relation(name) {
            return Ok(ScanStats {
                rows: 0,
                bytes: 0,
                complete: false,
            });
        }
        if let Some((tenant, schema)) = self.column_table(name)? {
            let mut stats = ScanStats {
                rows: 0,
                bytes: 0,
                complete: true,
            };
            self.column_scan(
                name,
                tenant,
                &schema,
                cancel,
                None,
                None,
                None,
                &mut |(key, row)| {
                    stats.rows = stats.rows.saturating_add(1);
                    stats.bytes = stats
                        .bytes
                        .saturating_add(key.len() as u64)
                        .saturating_add(serde_json::to_vec(&row).map_err(storage)?.len() as u64);
                    Ok(stats.rows <= row_limit as u64)
                },
            )?;
            stats.complete = stats.rows <= row_limit as u64;
            return Ok(stats);
        }
        if let Some(temporary) = self.temporary(name)? {
            return temporary.scan_stats(name, cancel, row_limit);
        }
        fn scan(
            table: &impl ReadableTable<&'static str, &'static [u8]>,
            name: &str,
            cancel: &AtomicBool,
            row_limit: usize,
        ) -> Result<ScanStats> {
            let start = format!("{name}/");
            let end = format!("{name}0");
            let mut stats = ScanStats {
                rows: 0,
                bytes: 0,
                complete: true,
            };
            for entry in table
                .range(start.as_str()..end.as_str())
                .map_err(storage)?
                .take(row_limit.saturating_add(1))
            {
                check_cancel(cancel)?;
                let (_, value) = entry.map_err(storage)?;
                stats.rows = stats.rows.saturating_add(1);
                stats.bytes = stats.bytes.saturating_add(value.value().len() as u64);
            }
            stats.complete = stats.rows <= row_limit as u64;
            Ok(stats)
        }
        let name = self.read_key(name)?;
        match self {
            Self::Read(tx, _, _) => scan(
                &tx.open_table(ROWS).map_err(storage)?,
                &name,
                cancel,
                row_limit,
            ),
            Self::Write(tx, _, _) => scan(
                &tx.open_table(ROWS).map_err(storage)?,
                &name,
                cancel,
                row_limit,
            ),
        }
    }

    // Physical cold rows are only a cost hint: overlays, deletes, old
    // versions and hot rows prevent treating this as a logical row count.
    pub(crate) fn join_cold_rows_hint(
        &self,
        name: &str,
        cancel: &AtomicBool,
    ) -> Result<Option<u64>> {
        let Self::Read(snapshot, _, _) = self else {
            return Ok(None);
        };
        let Some((tenant, schema)) = self.column_table(name)? else {
            return Ok(None);
        };
        let table = schema
            .id
            .ok_or_else(|| storage("missing column table identity"))?;
        let catalog = column_catalog::catalog_snapshot(snapshot, tenant, table).map_err(storage)?;
        // An incomplete directory is not a count. A sealed table keeps its
        // block hint; an all-hot table uses live heads instead of the 1024 guess.
        const MAX_HINT_BLOCKS: u64 = 4096;
        if catalog.block_count > MAX_HINT_BLOCKS {
            return Ok(None);
        }
        if catalog.block_count == 0 {
            let hot = live_hot_row_hint(snapshot, tenant, table, cancel)?;
            return Ok((hot > 0).then_some(hot));
        }
        self.cold_rows_hint(name, cancel)
    }

    pub(crate) fn cold_rows_hint(&self, name: &str, cancel: &AtomicBool) -> Result<Option<u64>> {
        check_cancel(cancel)?;
        let Some((tenant, schema)) = self.column_table(name)? else {
            return Ok(None);
        };
        let snapshot = match self {
            Self::Read(tx, _, _) => *tx,
            Self::Write(tx, _, _) => {
                if self.private_new_column_table(name, tenant, &schema)? {
                    return Ok(None);
                }
                tx.column_read_snapshot()
            }
        };
        let table = schema
            .id
            .ok_or_else(|| storage("missing column table identity"))?;
        let catalog = column_catalog::catalog_snapshot(snapshot, tenant, table).map_err(storage)?;
        // Keep metadata work bounded; an incomplete directory is not a count.
        const MAX_HINT_BLOCKS: u64 = 4096;
        if catalog.block_count == 0 || catalog.block_count > MAX_HINT_BLOCKS {
            return Ok(None);
        }
        let mut pages = catalog.block_pages();
        let mut rows = 0u64;
        let mut blocks = 0u64;
        loop {
            check_cancel(cancel)?;
            let page = pages.next_page(64).map_err(storage)?;
            if page.is_empty() {
                break;
            }
            for block in page {
                blocks = blocks.saturating_add(1);
                rows = rows.saturating_add(u64::from(block.rows));
            }
        }
        Ok((blocks == catalog.block_count).then_some(rows))
    }

    pub(crate) fn for_each_row_by_key(
        &self,
        name: &str,
        keys: Vec<String>,
        cancel: &AtomicBool,
        emit: &mut RowVisitor<'_>,
    ) -> Result<()> {
        self.visit_index_rows(name, keys, cancel, false, emit)
    }

    /// Fulltext postings and a regular index equality range supply sorted,
    /// unique row identities. A dense scan must restore that order before LIMIT.
    pub(crate) fn sorted_index_rows(
        &self,
        name: &str,
        keys: Vec<String>,
        cancel: &AtomicBool,
    ) -> Result<Vec<(String, Row)>> {
        // Use a batch and 1% of physical cold rows as cost thresholds.
        // Visibility and missing-key checks still use the original view.
        let dense = keys.len() >= crate::batch::BATCH_ROWS
            && self
                .cold_rows_hint(name, cancel)?
                .is_some_and(|rows| rows.div_ceil(100) <= keys.len() as u64);
        let mut rows = Vec::new();
        self.visit_index_rows(name, keys, cancel, dense, &mut |row| {
            rows.push(row);
            Ok(true)
        })?;
        if dense {
            check_cancel(cancel)?;
            rows.sort_unstable_by(|a, b| a.0.cmp(&b.0));
        }
        Ok(rows)
    }

    fn visit_index_rows(
        &self,
        name: &str,
        keys: Vec<String>,
        cancel: &AtomicBool,
        dense: bool,
        emit: &mut RowVisitor<'_>,
    ) -> Result<()> {
        if let Some((tenant, schema)) = self.column_table(name)? {
            let mut bytes = 0usize;
            let mut count = 0usize;
            let mut guarded_emit = |row: (String, Row)| {
                count = count.saturating_add(1);
                bytes = bytes
                    .saturating_add(row.0.len())
                    .saturating_add(serde_json::to_vec(&row.1).map_err(storage)?.len());
                if count > 100_000 || bytes > MAX_SCAN {
                    return Err(Error::resource(
                        "secondary index candidate scan exceeds local-alpha budget",
                    ));
                }
                emit(row)
            };
            if !dense
                && !schema.extended_primary_format()
                && let Some(primary) = schema.single_primary()
                && matches!(
                    schema.fields[primary].kind,
                    Kind::Int | Kind::Int32 | Kind::Int24 | Kind::Int16 | Kind::Int8
                )
            {
                let table = self.read_key(name)?;
                let prefix = format!("{table}/");
                for key in keys {
                    check_cancel(cancel)?;
                    let encoded = key
                        .strip_prefix(&prefix)
                        .filter(|suffix| suffix.len() == 16)
                        .ok_or_else(|| storage("invalid secondary index row identity"))?;
                    let id =
                        (u64::from_str_radix(encoded, 16).map_err(storage)? ^ (1 << 63)) as i64;
                    let mut found = false;
                    let mut stopped = false;
                    self.column_scan(
                        name,
                        tenant,
                        &schema,
                        cancel,
                        Some(&[Cell::Int(id)]),
                        None,
                        None,
                        &mut |row| {
                            if row.0 != key || found {
                                return Err(storage("invalid secondary index candidate row"));
                            }
                            found = true;
                            stopped = !guarded_emit(row)?;
                            Ok(!stopped)
                        },
                    )?;
                    if !found {
                        return Err(storage("secondary index candidate row is missing"));
                    }
                    if stopped {
                        break;
                    }
                }
                return Ok(());
            }
            let mut remaining = keys.into_iter().collect::<std::collections::HashSet<_>>();
            if remaining.is_empty() {
                return Ok(());
            }
            let mut stopped = false;
            self.column_scan(
                name,
                tenant,
                &schema,
                cancel,
                None,
                None,
                None,
                &mut |(key, row)| {
                    if remaining.remove(&key) && !guarded_emit((key, row))? {
                        stopped = true;
                        return Ok(false);
                    }
                    Ok(true)
                },
            )?;
            if !stopped && !remaining.is_empty() {
                return Err(storage("secondary index candidate row is missing"));
            }
            return Ok(());
        }
        if self.temporary(name)?.is_some() {
            return Err(storage("IVFFLAT candidate source is temporary"));
        }
        fn get(
            table: &impl ReadableTable<&'static str, &'static [u8]>,
            keys: Vec<String>,
            cancel: &AtomicBool,
            emit: &mut RowVisitor<'_>,
        ) -> Result<()> {
            let mut bytes = 0usize;
            for key in keys {
                check_cancel(cancel)?;
                let value = table
                    .get(key.as_str())
                    .map_err(storage)?
                    .ok_or_else(|| storage("IVFFLAT candidate row is missing"))?;
                bytes = bytes
                    .saturating_add(key.len())
                    .saturating_add(value.value().len());
                if bytes > MAX_SCAN {
                    return Err(Error::resource(
                        "IVFFLAT candidate scan exceeds local-alpha budget",
                    ));
                }
                let row = serde_json::from_slice(value.value()).map_err(storage)?;
                if !emit((key, row))? {
                    break;
                }
            }
            Ok(())
        }
        match self {
            Self::Read(tx, _, _) => get(&tx.open_table(ROWS).map_err(storage)?, keys, cancel, emit),
            Self::Write(tx, _, _) => {
                get(&tx.open_table(ROWS).map_err(storage)?, keys, cancel, emit)
            }
        }
    }

    pub(crate) fn rows(
        &self,
        name: &str,
        cancel: &AtomicBool,
        point: Option<i64>,
    ) -> Result<Vec<(String, Row)>> {
        if self.is_snapshot_relation(name) {
            let mut rows = Vec::new();
            let mut bytes = 0usize;
            self.for_each_row(name, cancel, point, None, None, &mut |(key, row)| {
                bytes = bytes
                    .saturating_add(key.len() + serde_json::to_vec(&row).map_err(storage)?.len());
                if bytes > MAX_SCAN || rows.len() >= 100_000 {
                    return Err(Error::resource("historical query scan budget exceeded"));
                }
                rows.push((key, row));
                Ok(true)
            })?;
            return Ok(rows);
        }
        if let Some((tenant, schema)) = self.column_table(name)? {
            let mut rows = Vec::new();
            self.column_scan(
                name,
                tenant,
                &schema,
                cancel,
                point
                    .map(|value| vec![column_point_value(&schema, value)])
                    .as_deref(),
                None,
                None,
                &mut |row| {
                    rows.push(row);
                    Ok(true)
                },
            )?;
            return Ok(rows);
        }
        if let Some(temporary) = self.temporary(name)? {
            return temporary.rows(name, cancel, point);
        }
        fn scan(
            table: &impl ReadableTable<&'static str, &'static [u8]>,
            name: &str,
            cancel: &AtomicBool,
            point: Option<i64>,
        ) -> Result<Vec<(String, Row)>> {
            let mut result = Vec::new();
            let mut size = 0;
            if let Some(id) = point {
                check_cancel(cancel)?;
                let key = row_key(name, id);
                if let Some(value) = table.get(key.as_str()).map_err(storage)? {
                    result.push((key, serde_json::from_slice(value.value()).map_err(storage)?));
                }
                return Ok(result);
            }
            let start = format!("{name}/");
            let end = format!("{name}0");
            for entry in table.range(start.as_str()..end.as_str()).map_err(storage)? {
                check_cancel(cancel)?;
                let (key, value) = entry.map_err(storage)?;
                size += key.value().len() + value.value().len();
                if size > MAX_SCAN || result.len() >= 100_000 {
                    return Err(Error::resource("scan exceeds local-alpha budget"));
                }
                result.push((
                    key.value().into(),
                    serde_json::from_slice(value.value()).map_err(storage)?,
                ));
            }
            Ok(result)
        }
        let name = self.read_key(name)?;
        match self {
            Self::Read(tx, _, _) => {
                scan(&tx.open_table(ROWS).map_err(storage)?, &name, cancel, point)
            }
            Self::Write(tx, _, _) => {
                scan(&tx.open_table(ROWS).map_err(storage)?, &name, cancel, point)
            }
        }
    }
    pub(crate) fn has_column_blocks(&self, name: &str) -> Result<bool> {
        if !self.is_committed_read() {
            return Ok(false);
        }
        self.table_has_column_blocks(name)
    }

    // Admission also needs the write overlay; unlike scan eligibility this
    // does not permit column scans from a write transaction.
    pub(crate) fn table_has_column_blocks(&self, name: &str) -> Result<bool> {
        if self.is_snapshot_relation(name) {
            return Ok(false);
        }
        let enabled = match self {
            Self::Read(tx, _, _) => tx.has_column_layout(),
            Self::Write(tx, _, _) => tx.has_column_layout(),
        }
        .map_err(storage)?;
        if !enabled {
            return Ok(false);
        }
        let name = self.read_key(name)?;
        let start = format!("{name}/");
        let end = format!("{name}0");
        let headers = match self {
            Self::Read(tx, _, _) => tx.open_table(crate::rocks::columns::BLOCKS),
            Self::Write(tx, _, _) => tx.open_table(crate::rocks::columns::BLOCKS),
        }
        .map_err(storage)?;
        Ok(headers
            .range(start.as_str()..end.as_str())
            .map_err(storage)?
            .next()
            .transpose()
            .map_err(storage)?
            .is_some())
    }

    pub(crate) fn parallel_count(
        &self,
        name: &str,
        schema: &Schema,
        cancel: &AtomicBool,
        columns: &[Option<usize>],
    ) -> Result<Option<Vec<i64>>> {
        if let Self::Write(tx, _, _) = self
            && let Some((tenant, stored)) = self.column_table(name)?
            && let Some(table) = stored.id
            && tx.private_column_copy(tenant, table)
            && self.private_new_column_table(name, tenant, &stored)?
            && let Some(copy) = self.private_copy(tenant, table)?
        {
            return copy.private_counts(columns, cancel).map(Some);
        }
        if !self.is_committed_read() {
            return Ok(None);
        }
        let Self::Read(snapshot, _, _) = self else {
            return Ok(None);
        };
        let Some(workers) = parallel_count_workers() else {
            return Ok(None);
        };
        let Some((tenant, stored_schema)) = self.column_table(name)? else {
            return Ok(None);
        };
        let view = column_mvcc::ReadView::borrow_snapshot(snapshot).map_err(storage)?;
        let table = stored_schema
            .id
            .ok_or_else(|| storage("missing column table identity"))?;
        // Reserve most of the total budget for worker scratch and catalog pages.
        let inputs = match column_layout::scan_coverage(&view, tenant, table, 8192, MAX_SCAN / 16) {
            Ok(inputs) => inputs,
            Err(_) => return Ok(None),
        };
        let Some(mut counts) = column_engine_read::parallel_count_cold(
            &view, tenant, table, schema, &inputs, cancel, workers, columns,
        )?
        else {
            return Ok(None);
        };
        let mut projection = vec![false; schema.fields.len()];
        for &column in columns.iter().flatten() {
            projection[column] = true;
        }
        let mut batch = crate::batch::DataBatch::new(schema, Some(&projection))?;
        let mut bytes = 0usize;
        let mut budget_used = 0usize;
        for_each_column_hot(&view, tenant, table, cancel, |_, _, row| {
            if row.len() != schema.fields.len() {
                return Err(storage("invalid hot row width"));
            }
            budget_used = budget_used
                .checked_add(check_column_hot_row(&row, &projection)?)
                .ok_or_else(|| Error::resource("column scan budget overflow"))?;
            if budget_used > MAX_SCAN {
                return Err(Error::resource("column scan budget exceeded"));
            }
            bytes = bytes.saturating_add(serde_json::to_vec(&row).map_err(storage)?.len());
            for (i, value) in row.iter().enumerate() {
                if projection[i] {
                    batch.push_projected_value(i, value)?;
                }
            }
            batch.finish_projected_row();
            for (count, column) in counts.iter_mut().zip(columns) {
                if column.is_none_or(|i| row[i] != Cell::Null) {
                    *count = count
                        .checked_add(1)
                        .ok_or_else(|| storage("COUNT overflow"))?;
                }
            }
            if batch.rows() >= crate::batch::BATCH_ROWS || bytes >= crate::batch::BATCH_BYTES {
                batch = crate::batch::DataBatch::new(schema, Some(&projection))?;
                bytes = 0;
                budget_used = 0;
            }
            Ok(true)
        })?;
        #[cfg(test)]
        column_engine_read::PARALLEL_COUNT_COMPLETE.with(|slot| slot.set(true));
        Ok(Some(counts))
    }

    pub(crate) fn parallel_group_count<R: ParallelBlockReducer>(
        &self,
        name: &str,
        schema: &Schema,
        cancel: &AtomicBool,
        groups: &[usize],
        columns: &[Option<usize>],
        reducer: &R,
    ) -> Result<Option<R::State>> {
        if !self.is_committed_read() {
            return Ok(None);
        }
        let Self::Read(snapshot, _, _) = self else {
            return Ok(None);
        };
        let Some(workers) = parallel_count_workers() else {
            return Ok(None);
        };
        let Some((tenant, stored_schema)) = self.column_table(name)? else {
            return Ok(None);
        };
        let view = column_mvcc::ReadView::borrow_snapshot(snapshot).map_err(storage)?;
        let table = stored_schema
            .id
            .ok_or_else(|| storage("missing column table identity"))?;
        let inputs = match column_layout::scan_coverage(&view, tenant, table, 8192, MAX_SCAN / 16) {
            Ok(inputs) => inputs,
            Err(_) => return Ok(None),
        };
        #[cfg(test)]
        column_engine_read::PARALLEL_OUTCOME.with(|slot| slot.set(slot.get() | 1));
        let Some(mut state) = column_engine_read::parallel_group_count_cold(
            &view, tenant, table, schema, &inputs, cancel, workers, groups, columns, reducer,
        )?
        else {
            #[cfg(test)]
            column_engine_read::PARALLEL_OUTCOME.with(|slot| slot.set(slot.get() | 2));
            return Ok(None);
        };
        let mut projection = vec![false; schema.fields.len()];
        for &column in groups.iter().chain(columns.iter().flatten()) {
            projection[column] = true;
        }
        let mut budget_used = 0usize;
        let mut rows = 0usize;
        let hot = for_each_column_hot(&view, tenant, table, cancel, |_, _, row| {
            if row.len() != schema.fields.len() {
                return Err(storage("invalid hot row width"));
            }
            budget_used = budget_used
                .checked_add(check_column_hot_row(&row, &projection)?)
                .ok_or_else(|| Error::resource("column scan budget overflow"))?;
            if budget_used > MAX_SCAN {
                return Err(Error::resource("column scan budget exceeded"));
            }
            reducer.add_row(&mut state, crate::batch::RowRef::Cells(&row))?;
            rows += 1;
            if rows == crate::batch::BATCH_ROWS {
                rows = 0;
                budget_used = 0;
            }
            Ok(true)
        });
        match hot {
            Ok(()) => {
                #[cfg(test)]
                column_engine_read::PARALLEL_OUTCOME.with(|slot| slot.set(slot.get() | 4));
                Ok(Some(state))
            }
            Err(error) if error.code == 1037 => {
                #[cfg(test)]
                column_engine_read::PARALLEL_OUTCOME.with(|slot| slot.set(slot.get() | 2));
                Ok(None)
            }
            Err(error) => Err(error),
        }
    }

    pub(crate) fn parallel_aggregate<P: ParallelScanPredicate, R: ParallelBlockReducer>(
        &self,
        name: &str,
        schema: &Schema,
        cancel: &AtomicBool,
        projection_columns: &[usize],
        reducer: &R,
        predicate: Option<&P>,
    ) -> Result<Option<R::State>> {
        if !self.is_committed_read() {
            return Ok(None);
        }
        let Self::Read(snapshot, _, _) = self else {
            return Ok(None);
        };
        let Some(workers) = parallel_workers(if cfg!(test) { 1 } else { 2 }) else {
            return Ok(None);
        };
        let Some((tenant, stored_schema)) = self.column_table(name)? else {
            return Ok(None);
        };
        let view = column_mvcc::ReadView::borrow_snapshot(snapshot).map_err(storage)?;
        let table = stored_schema
            .id
            .ok_or_else(|| storage("missing column table identity"))?;
        let inputs = match column_layout::scan_coverage(&view, tenant, table, 8192, MAX_SCAN / 16) {
            Ok(inputs) => inputs,
            Err(_) => return Ok(None),
        };
        #[cfg(test)]
        column_engine_read::PARALLEL_OUTCOME.with(|slot| slot.set(slot.get() | 1));
        let Some(mut state) = column_engine_read::parallel_aggregate_cold(
            &view,
            tenant,
            table,
            schema,
            &inputs,
            cancel,
            workers,
            projection_columns,
            reducer,
            predicate,
        )?
        else {
            #[cfg(test)]
            column_engine_read::PARALLEL_OUTCOME.with(|slot| slot.set(slot.get() | 2));
            return Ok(None);
        };
        let mut projection = vec![false; schema.fields.len()];
        for &column in projection_columns {
            projection[column] = true;
        }
        if let Some(predicate) = predicate {
            for (selected, required) in projection.iter_mut().zip(predicate.columns()) {
                *selected |= *required;
            }
        }
        let mut budget_used = 0usize;
        let mut rows = 0usize;
        let mut scan_hot = |mut filter: Option<&mut RowPredicate<'_>>| {
            for_each_column_hot_observed(
                &view,
                tenant,
                table,
                cancel,
                MAX_SCAN / 4,
                None,
                |_, _, row, _encoded_bytes| {
                    if row.len() != schema.fields.len() {
                        return Err(storage("invalid hot row width"));
                    }
                    budget_used = budget_used
                        .checked_add(check_column_hot_row(&row, &projection)?)
                        .ok_or_else(|| Error::resource("column scan budget overflow"))?;
                    if budget_used > MAX_SCAN / 4 {
                        return Err(Error::resource("column scan budget exceeded"));
                    }
                    rows += 1;
                    if rows == crate::batch::BATCH_ROWS {
                        rows = 0;
                        budget_used = 0;
                    }
                    if let Some(filter) = filter.as_mut()
                        && !filter(&row)?
                    {
                        return Ok(true);
                    }
                    let mut single = reducer.new_state(MAX_RESULT / 4);
                    reducer.add_row(&mut single, crate::batch::RowRef::Cells(&row))?;
                    reducer.merge(&mut state, single)?;
                    Ok(true)
                },
            )
        };
        let hot = if let Some(predicate) = predicate {
            predicate.with_filter(schema, cancel, |filter| scan_hot(Some(filter)))
        } else {
            scan_hot(None)
        };
        match hot {
            Ok(()) => {
                #[cfg(test)]
                column_engine_read::PARALLEL_OUTCOME.with(|slot| slot.set(slot.get() | 4));
                Ok(Some(state))
            }
            Err(error) => {
                #[cfg(test)]
                if std::env::var_os("MORS_TEST_PARALLEL_DIAG").is_some() {
                    eprintln!("aggregate hot error: {error:?}");
                }
                #[cfg(not(test))]
                let _ = error;
                #[cfg(test)]
                column_engine_read::PARALLEL_OUTCOME.with(|slot| slot.set(slot.get() | 2));
                check_cancel(cancel)?;
                Ok(None)
            }
        }
    }

    /// Stream an authoritative read-only column scan with bounded output batches.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn for_each_column_probe(
        &self,
        name: &str,
        schema: &Schema,
        cancel: &AtomicBool,
        projection: Option<&[bool]>,
        column_prune: &[(usize, column_engine_read::PruneOp)],
        batch_bytes: usize,
        emit: &mut dyn FnMut(ColumnProbeDelivery) -> Result<bool>,
    ) -> Result<()> {
        if !self.is_committed_read() {
            return self.for_each_batch_filtered(
                name,
                schema,
                cancel,
                projection,
                &|_, _| true,
                column_prune,
                None,
                &mut |batch| emit(ColumnProbeDelivery::Batch(batch)),
            );
        }
        let Self::Read(snapshot, _, _) = self else {
            return Err(storage("column probe requires a read view"));
        };
        let (tenant, stored) = self
            .column_table(name)?
            .ok_or_else(|| storage("column probe requires an authoritative table"))?;
        let table = stored
            .id
            .ok_or_else(|| storage("missing column table identity"))?;
        let view = column_mvcc::ReadView::borrow_snapshot(snapshot).map_err(storage)?;
        check_cancel(cancel)?;
        let inputs = column_layout::scan_coverage(&view, tenant, table, 100_000, MAX_SCAN)
            .map_err(storage)?;
        check_cancel(cancel)?;
        let catalog = column_catalog::catalog_snapshot(snapshot, tenant, table).map_err(storage)?;
        let prune = bind_column_prune(column_prune, schema, &catalog.schema);
        let projection = (0..schema.fields.len())
            .map(|i| projection.is_none_or(|p| p.get(i).copied().unwrap_or(true)))
            .collect::<Vec<_>>();
        let predicate_columns = vec![false; schema.fields.len()];
        let accepting = std::cell::Cell::new(true);
        let emit = std::cell::RefCell::new(emit);
        let trace = column_engine_read::scan_rows_bounded(
            &view,
            tenant,
            table,
            column_engine_read::ScanRowsRequest {
                scan: column_engine_read::ScanRequest {
                    schema,
                    projection: &projection,
                    predicate_columns: &predicate_columns,
                    inputs: &inputs,
                    budget: MAX_SCAN,
                    cancel,
                },
                private: &[],
                target: None,
            },
            |block| {
                Ok(prune
                    .iter()
                    .all(|p| p.may_match_block(block, &catalog.schema)))
            },
            |_| Ok(true),
            |batch, _| {
                check_cancel(cancel)?;
                accepting.set(emit.borrow_mut()(ColumnProbeDelivery::Batch(batch))?);
                Ok(accepting.get())
            },
            batch_bytes,
            &mut |row, _| {
                check_cancel(cancel)?;
                accepting.set(emit.borrow_mut()(ColumnProbeDelivery::Wide(row))?);
                Ok(accepting.get())
            },
        )?;
        if accepting.get() {
            let mut batch = crate::batch::DataBatch::new_empty(schema, Some(&projection))?;
            let mut bytes = 0usize;
            macro_rules! flush_hot_batch {
                () => {{
                    if batch.rows() != 0 {
                        let full = std::mem::replace(
                            &mut batch,
                            crate::batch::DataBatch::new_empty(schema, Some(&projection))?,
                        );
                        bytes = 0;
                        if !emit.borrow_mut()(ColumnProbeDelivery::Batch(full))? {
                            accepting.set(false);
                        } else {
                            check_cancel(cancel)?;
                        }
                    }
                    accepting.get()
                }};
            }
            let hot_result =
                for_each_column_hot_pages(&view, tenant, table, cancel, MAX_SCAN, None, |item| {
                    let Some((_, _, mut row, _)) = item else {
                        return Ok(flush_hot_batch!());
                    };
                    check_cancel(cancel)?;
                    if row.len() != schema.fields.len() {
                        return Err(storage("invalid hot row width"));
                    }
                    let cost = check_column_hot_row(&row, &projection)?;
                    if batch.rows() > 0
                        && (batch.rows() == crate::batch::BATCH_ROWS
                            || bytes.saturating_add(cost) > batch_bytes)
                        && !flush_hot_batch!()
                    {
                        return Ok(false);
                    }
                    if cost > batch_bytes {
                        for (value, required) in row.iter_mut().zip(&projection) {
                            if !required {
                                *value = Cell::Null;
                            }
                        }
                        check_cancel(cancel)?;
                        accepting.set(emit.borrow_mut()(ColumnProbeDelivery::Wide(row))?);
                        return Ok(accepting.get());
                    }
                    for (i, value) in row.iter().enumerate() {
                        if projection[i] {
                            batch.push_projected_value(i, value)?;
                        }
                    }
                    batch.finish_projected_row();
                    bytes = bytes.saturating_add(cost);
                    if batch.rows() == crate::batch::BATCH_ROWS || bytes >= batch_bytes {
                        return Ok(flush_hot_batch!());
                    }
                    Ok(true)
                });
            if let Err(error) = hot_result {
                if batch.rows() != 0 {
                    if !emit.borrow_mut()(ColumnProbeDelivery::Batch(batch))? {
                        return Ok(());
                    }
                    check_cancel(cancel)?;
                }
                return Err(error);
            }
            if accepting.get() && batch.rows() != 0 {
                check_cancel(cancel)?;
                if emit.borrow_mut()(ColumnProbeDelivery::Batch(batch))? {
                    check_cancel(cancel)?;
                }
            }
        }
        #[cfg(test)]
        COLUMN_BATCH_TRACE.with(|slot| *slot.borrow_mut() = Some(trace));
        #[cfg(not(test))]
        let _ = trace;
        Ok(())
    }

    /// Decode a persistent range directly into typed columns in the same view.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn for_each_batch(
        &self,
        name: &str,
        schema: &Schema,
        cancel: &AtomicBool,
        projection: Option<&[bool]>,
        may_match: &column_blocks::MayMatch<'_>,
        column_prune: &[(usize, column_engine_read::PruneOp)],
        emit: &mut dyn FnMut(crate::batch::DataBatch) -> Result<bool>,
    ) -> Result<()> {
        self.for_each_batch_filtered(
            name,
            schema,
            cancel,
            projection,
            may_match,
            column_prune,
            None,
            emit,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn for_each_batch_filtered(
        &self,
        name: &str,
        schema: &Schema,
        cancel: &AtomicBool,
        projection: Option<&[bool]>,
        may_match: &column_blocks::MayMatch<'_>,
        column_prune: &[(usize, column_engine_read::PruneOp)],
        mut prefilter: Option<ScanPrefilter<'_>>,
        emit: &mut dyn FnMut(crate::batch::DataBatch) -> Result<bool>,
    ) -> Result<()> {
        if self.is_snapshot_relation(name) {
            return self.snapshot_batches(name, schema, cancel, projection, prefilter, emit);
        }
        if let Some((tenant, stored_schema)) = self.column_table(name)? {
            if prefilter.is_none()
                && column_prune.is_empty()
                && let Some(mask) = projection.filter(|mask| {
                    mask.len() == schema.fields.len() && mask.iter().all(|&col| !col)
                })
                && let Some(table) = stored_schema.id
                && let Some(copy) = self.private_copy(tenant, table)?
            {
                self.private_new_column_table(name, tenant, &stored_schema)?;
                let mut remaining = copy.rows();
                while remaining > 0 {
                    check_cancel(cancel)?;
                    let rows = remaining.min(crate::batch::BATCH_ROWS as u64) as usize;
                    if !emit(crate::batch::DataBatch::empty_projection(
                        schema, mask, rows,
                    )?)? {
                        break;
                    }
                    remaining -= rows as u64;
                }
                return Ok(());
            }
            if matches!(self, Self::Read(tx, _, _) if tx.sql_writes().is_some())
                || matches!(self, Self::Write(tx, _, _) if tx.has_column_pending())
                || self.private_new_column_table(name, tenant, &stored_schema)?
            {
                let mut batch = crate::batch::DataBatch::new(schema, projection)?;
                let mut bytes = 0usize;
                let mut accepting = true;
                self.column_scan_pruned(
                    name,
                    tenant,
                    schema,
                    cancel,
                    None,
                    projection,
                    None,
                    column_prune,
                    None,
                    None,
                    true,
                    &mut |(_, row)| {
                        bytes =
                            bytes.saturating_add(serde_json::to_vec(&row).map_err(storage)?.len());
                        for (i, value) in row.iter().enumerate() {
                            if projection.is_none_or(|p| p.get(i).copied().unwrap_or(true)) {
                                batch.push_projected_value(i, value)?;
                            }
                        }
                        batch.finish_projected_row();
                        if batch.rows() >= crate::batch::BATCH_ROWS
                            || bytes >= crate::batch::BATCH_BYTES
                        {
                            let full = std::mem::replace(
                                &mut batch,
                                crate::batch::DataBatch::new(schema, projection)?,
                            );
                            bytes = 0;
                            accepting = emit(full)?;
                        }
                        Ok(accepting)
                    },
                )?;
                if accepting && batch.rows() != 0 {
                    emit(batch)?;
                }
                return Ok(());
            }
            let snapshot = match self {
                Self::Read(tx, _, _) => *tx,
                Self::Write(tx, _, _) => tx.column_read_snapshot(),
            };
            let view = column_mvcc::ReadView::borrow_snapshot(snapshot).map_err(storage)?;
            let table = stored_schema
                .id
                .ok_or_else(|| storage("missing column table identity"))?;
            let inputs = column_layout::scan_coverage(&view, tenant, table, 100_000, MAX_SCAN)
                .map_err(storage)?;
            let catalog =
                column_catalog::catalog_snapshot(snapshot, tenant, table).map_err(storage)?;
            let prune = bind_column_prune(column_prune, schema, &catalog.schema);
            let projection = (0..schema.fields.len())
                .map(|i| projection.is_none_or(|p| p.get(i).copied().unwrap_or(true)))
                .collect::<Vec<_>>();
            // The write path can replace or delete a base row after the cold
            // scan, so it must never filter on the old version.
            if !matches!(self, Self::Read(..)) {
                prefilter = None;
            }
            let predicate_columns = prefilter.as_ref().map_or_else(
                || vec![false; schema.fields.len()],
                |filter| filter.projection.to_vec(),
            );
            let mut accepting = true;
            let trace = column_engine_read::scan_rows(
                &view,
                tenant,
                table,
                column_engine_read::ScanRowsRequest {
                    scan: column_engine_read::ScanRequest {
                        schema,
                        projection: &projection,
                        predicate_columns: &predicate_columns,
                        inputs: &inputs,
                        budget: MAX_SCAN,
                        cancel,
                    },
                    private: &[],
                    target: None,
                },
                |block| {
                    Ok(prune
                        .iter()
                        .all(|p| p.may_match_block(block, &catalog.schema)))
                },
                |row| match prefilter.as_mut() {
                    Some(filter) => (filter.filter)(row),
                    None => Ok(true),
                },
                |batch, _| {
                    accepting = emit(batch)?;
                    Ok(accepting)
                },
            )?;
            if accepting {
                let mut batch = crate::batch::DataBatch::new(schema, Some(&projection))?;
                let mut bytes = 0usize;
                let mut budget_used = 0usize;
                for_each_column_hot(&view, tenant, table, cancel, |_, _, row| {
                    if row.len() != schema.fields.len() {
                        return Err(storage("invalid hot row width"));
                    }
                    budget_used = budget_used
                        .checked_add(check_column_hot_row(&row, &projection)?)
                        .ok_or_else(|| Error::resource("column scan budget overflow"))?;
                    if budget_used > MAX_SCAN {
                        return Err(Error::resource("column scan budget exceeded"));
                    }
                    bytes = bytes.saturating_add(serde_json::to_vec(&row).map_err(storage)?.len());
                    for (i, value) in row.iter().enumerate() {
                        if projection[i] {
                            batch.push_projected_value(i, value)?;
                        }
                    }
                    batch.finish_projected_row();
                    if batch.rows() >= crate::batch::BATCH_ROWS
                        || bytes >= crate::batch::BATCH_BYTES
                    {
                        let full = std::mem::replace(
                            &mut batch,
                            crate::batch::DataBatch::new(schema, Some(&projection))?,
                        );
                        bytes = 0;
                        budget_used = 0;
                        accepting = emit(full)?;
                    }
                    Ok(accepting)
                })?;
                if accepting && batch.rows() != 0 {
                    emit(batch)?;
                }
            }
            #[cfg(test)]
            COLUMN_BATCH_TRACE.with(|slot| *slot.borrow_mut() = Some(trace));
            #[cfg(not(test))]
            let _ = trace;
            return Ok(());
        }
        fn scan(
            table: &impl ReadableTable<&'static str, &'static [u8]>,
            _name: &str,
            range: std::ops::Range<&str>,
            BatchScan {
                schema,
                cancel,
                projection,
            }: BatchScan<'_>,
            emit: &mut dyn FnMut(crate::batch::DataBatch) -> Result<bool>,
        ) -> Result<bool> {
            use crate::batch::{BATCH_BYTES, BATCH_ROWS, DataBatch};

            let mut range = table.range(range).map_err(storage)?.peekable();
            if range.peek().is_none() {
                return Ok(true);
            }
            let mut accepting = true;
            let mut batch = DataBatch::new(schema, projection)?;
            for entry in range {
                check_cancel(cancel)?;
                let (_, value) = entry.map_err(storage)?;
                if batch.rows() > 0
                    && (batch.rows() == BATCH_ROWS
                        || batch.encoded_bytes.saturating_add(value.value().len()) > BATCH_BYTES)
                {
                    let next = DataBatch::new(schema, projection)?;
                    if !emit(std::mem::replace(&mut batch, next))? {
                        accepting = false;
                        break;
                    }
                }
                crate::batch::decode_into(&mut batch, value.value())?;
            }
            if batch.rows() > 0 {
                accepting = emit(batch)?;
            }
            Ok(accepting)
        }
        if self.temporary(name)?.is_some() {
            return Err(bad("temporary batch scan is unavailable"));
        }
        let name = self.read_key(name)?;
        let start = format!("{name}/");
        let end = format!("{name}0");
        let options = BatchScan {
            schema,
            cancel,
            projection,
        };
        match self {
            Self::Read(tx, _, _) => {
                let table = tx.open_table(ROWS).map_err(storage)?;
                if tx.sql_writes().is_none() && tx.has_column_layout().map_err(storage)? {
                    return column_blocks::scan(
                        tx,
                        &name,
                        options,
                        may_match,
                        |lo, hi, emit| scan(&table, &name, lo..hi, options, emit),
                        emit,
                    );
                }
                scan(&table, &name, start.as_str()..end.as_str(), options, emit)?;
            }
            Self::Write(tx, _, _) => {
                scan(
                    &tx.open_table(ROWS).map_err(storage)?,
                    &name,
                    start.as_str()..end.as_str(),
                    options,
                    emit,
                )?;
            }
        }
        Ok(())
    }

    /// Visit a consistent table range without materializing the complete scan.
    /// Primary-key identities are encoded in their signed numeric order.
    pub(crate) fn for_each_row(
        &self,
        name: &str,
        cancel: &AtomicBool,
        point: Option<i64>,
        ascending: Option<bool>,
        projection: Option<&[bool]>,
        emit: &mut dyn FnMut((String, Row)) -> Result<bool>,
    ) -> Result<()> {
        self.scan_rows(
            name,
            cancel,
            RowScan {
                point,
                ascending,
                projection,
                reuse: None,
                column_prune: &[],
            },
            None,
            emit,
        )
    }

    pub(crate) fn scan_rows(
        &self,
        name: &str,
        cancel: &AtomicBool,
        mut options: RowScan<'_>,
        prefilter: Option<ScanPrefilter<'_>>,
        emit: &mut dyn FnMut((String, Row)) -> Result<bool>,
    ) -> Result<()> {
        if let Some(relation) = self.snapshot_relation(name) {
            let point = options
                .point
                .map(|value| column_point_value(&relation.schema, value));
            return self.scan_snapshot_rows(
                name,
                relation,
                cancel,
                point.as_slice(),
                options.projection,
                prefilter,
                emit,
            );
        }
        if let Some(temporary) = self.temporary(name)? {
            options.reuse = None;
            return temporary.scan_rows(name, cancel, options, prefilter, emit);
        }
        if let Some((tenant, schema)) = self.column_table(name)? {
            return self.column_scan_pruned(
                name,
                tenant,
                &schema,
                cancel,
                options
                    .point
                    .map(|value| vec![column_point_value(&schema, value)])
                    .as_deref(),
                options.projection,
                prefilter,
                options.column_prune,
                None,
                None,
                true,
                emit,
            );
        }
        fn scan(
            table: &impl ReadableTable<&'static str, &'static [u8]>,
            name: &str,
            cancel: &AtomicBool,
            RowScan {
                point,
                ascending,
                projection,
                reuse,
                column_prune: _,
            }: RowScan<'_>,
            mut prefilter: Option<ScanPrefilter<'_>>,
            emit: &mut dyn FnMut((String, Row)) -> Result<bool>,
        ) -> Result<()> {
            if let Some(id) = point {
                check_cancel(cancel)?;
                let key = row_key(name, id);
                if let Some(value) = table.get(key.as_str()).map_err(storage)?
                    && let Some(row) = decode_candidate(value.value(), projection, &mut prefilter)?
                {
                    emit((key, row))?;
                }
                return Ok(());
            }
            let capture_limit = reuse.map_or(0, |reuse| reuse.cache.remaining());
            let mut captured = reuse.map(|_| (CachedRows::new(), 0usize));
            let mut complete = true;
            let start = format!("{name}/");
            let end = format!("{name}0");
            let range = table.range(start.as_str()..end.as_str()).map_err(storage)?;
            if ascending == Some(false) {
                for entry in range.rev() {
                    if !visit(
                        entry,
                        cancel,
                        projection,
                        &mut prefilter,
                        &mut captured,
                        capture_limit,
                        emit,
                    )? {
                        complete = false;
                        break;
                    }
                }
            } else {
                for entry in range {
                    if !visit(
                        entry,
                        cancel,
                        projection,
                        &mut prefilter,
                        &mut captured,
                        capture_limit,
                        emit,
                    )? {
                        complete = false;
                        break;
                    }
                }
            }
            if complete && let (Some(reuse), Some((rows, _))) = (reuse, captured) {
                let rows = reuse.cache.insert(name, reuse.key.clone(), rows);
                emit_rows(&rows, cancel, projection, &mut prefilter, emit)?;
            }
            return Ok(());

            fn emit_rows(
                rows: &CachedRows,
                cancel: &AtomicBool,
                projection: Option<&[bool]>,
                prefilter: &mut Option<ScanPrefilter<'_>>,
                emit: &mut dyn FnMut((String, Row)) -> Result<bool>,
            ) -> Result<bool> {
                for (key, bytes) in rows {
                    check_cancel(cancel)?;
                    let Some(row) = decode_candidate(bytes, projection, prefilter)? else {
                        continue;
                    };
                    if !emit((key.clone(), row))? {
                        return Ok(false);
                    }
                }
                Ok(true)
            }

            fn visit(
                entry: std::result::Result<
                    (
                        crate::kv::AccessGuard<'_, &str>,
                        crate::kv::AccessGuard<'_, &[u8]>,
                    ),
                    crate::kv::StorageError,
                >,
                cancel: &AtomicBool,
                projection: Option<&[bool]>,
                prefilter: &mut Option<ScanPrefilter<'_>>,
                captured: &mut Option<(CachedRows, usize)>,
                capture_limit: usize,
                emit: &mut dyn FnMut((String, Row)) -> Result<bool>,
            ) -> Result<bool> {
                check_cancel(cancel)?;
                let (key, value) = entry.map_err(storage)?;
                if captured.is_some() {
                    let candidate_projection =
                        prefilter.as_ref().map(|prefilter| prefilter.projection);
                    if decode_candidate(value.value(), candidate_projection, prefilter)?.is_none() {
                        return Ok(true);
                    }
                    let charge = std::mem::size_of::<(String, Vec<u8>)>()
                        .saturating_add(key.value().len())
                        .saturating_add(value.value().len());
                    let fits = if let Some((rows, bytes)) = captured {
                        if bytes.saturating_add(charge) <= capture_limit {
                            *bytes = bytes.saturating_add(charge);
                            rows.push((key.value().into(), value.value().into()));
                            true
                        } else {
                            false
                        }
                    } else {
                        unreachable!()
                    };
                    if fits {
                        return Ok(true);
                    }
                    let (rows, _) = captured.take().unwrap();
                    if !emit_rows(&rows, cancel, projection, prefilter, emit)? {
                        return Ok(false);
                    }
                }
                let Some(row) = decode_candidate(value.value(), projection, prefilter)? else {
                    return Ok(true);
                };
                emit((key.value().into(), row))
            }
        }
        let name = self.read_key(name)?;
        options.reuse = options
            .reuse
            .filter(|_| options.point.is_none() && options.ascending != Some(false));
        if let Some(reuse) = options.reuse
            && let Some(rows) = reuse.cache.get(&name, reuse.key)
        {
            let mut prefilter = prefilter;
            for (key, bytes) in rows.iter() {
                check_cancel(cancel)?;
                let Some(row) = decode_candidate(bytes, options.projection, &mut prefilter)? else {
                    continue;
                };
                if !emit((key.clone(), row))? {
                    break;
                }
            }
            return Ok(());
        }
        match self {
            Self::Read(tx, _, _) => scan(
                &tx.open_table(ROWS).map_err(storage)?,
                &name,
                cancel,
                options,
                prefilter,
                emit,
            ),
            Self::Write(tx, _, _) => scan(
                &tx.open_table(ROWS).map_err(storage)?,
                &name,
                cancel,
                options,
                prefilter,
                emit,
            ),
        }
    }

    /// Visit row values without constructing an output identity for a read-only
    /// column scan. Other sources retain their existing scan semantics.
    pub(crate) fn scan_rows_values(
        &self,
        name: &str,
        cancel: &AtomicBool,
        options: RowScan<'_>,
        prefilter: Option<ScanPrefilter<'_>>,
        emit: &mut dyn FnMut(Row) -> Result<bool>,
    ) -> Result<()> {
        if self.is_committed_read()
            && self.temporary(name)?.is_none()
            && let Some((tenant, schema)) = self.column_table(name)?
        {
            return self.column_scan_pruned(
                name,
                tenant,
                &schema,
                cancel,
                options
                    .point
                    .map(|v| vec![column_point_value(&schema, v)])
                    .as_deref(),
                options.projection,
                prefilter,
                options.column_prune,
                None,
                None,
                false,
                &mut |(_, row)| emit(row),
            );
        }
        self.scan_rows(name, cancel, options, prefilter, &mut |(_, row)| emit(row))
    }

    /// The caller must prove the early predicate is deterministic and cannot
    /// raise an error for any stored row. Residual filtering remains upstream.
    pub(crate) fn scan_rows_early(
        &self,
        name: &str,
        cancel: &AtomicBool,
        options: RowScan<'_>,
        early_filter: ScanPrefilter<'_>,
        emit: &mut RowVisitor<'_>,
    ) -> Result<()> {
        if self.is_committed_read()
            && options.point.is_none()
            && options.reuse.is_none()
            && self.temporary(name)?.is_none()
            && let Some((tenant, schema)) = self.column_table(name)?
        {
            return self.column_scan_pruned(
                name,
                tenant,
                &schema,
                cancel,
                None,
                options.projection,
                None,
                options.column_prune,
                None,
                Some(early_filter),
                true,
                emit,
            );
        }
        self.scan_rows(name, cancel, options, None, emit)
    }

    /// Visit values matching a primary prefix without constructing output keys.
    pub(crate) fn for_each_primary_prefix_values(
        &self,
        name: &str,
        schema: &Schema,
        values: &[Cell],
        cancel: &AtomicBool,
        projection: Option<&[bool]>,
        emit: &mut dyn FnMut(Row) -> Result<bool>,
    ) -> Result<()> {
        if self.is_committed_read()
            && let Some((tenant, stored)) = self.column_table(name)?
        {
            if values.is_empty() || values.len() > stored.primary.len() {
                return Err(bad("invalid primary key prefix"));
            }
            if values.len() == stored.primary.len() {
                return self.column_scan_pruned(
                    name,
                    tenant,
                    &stored,
                    cancel,
                    Some(values),
                    projection,
                    None,
                    &[],
                    None,
                    None,
                    false,
                    &mut |(_, row)| emit(row),
                );
            }
            let indices = &stored.primary[..values.len()];
            let kinds = indices
                .iter()
                .map(|&i| stored.fields[i].kind.clone())
                .collect::<Vec<_>>();
            let prefix = column_format::sort_key(&kinds, values)?;
            let mut predicate_columns = vec![false; stored.fields.len()];
            for &i in indices {
                predicate_columns[i] = true;
            }
            let matches = |row: &[Cell]| -> Result<bool> {
                let values = indices.iter().map(|&i| row[i].clone()).collect::<Vec<_>>();
                Ok(column_format::sort_key(&kinds, &values)? == prefix)
            };
            let mut early = |row: &[Cell]| matches(row);
            let mut residual = |row: &[Cell]| matches(row);
            return self.column_scan_pruned(
                name,
                tenant,
                &stored,
                cancel,
                None,
                projection,
                Some(ScanPrefilter {
                    projection: &predicate_columns,
                    filter: &mut residual,
                }),
                &[],
                Some(&prefix),
                Some(ScanPrefilter {
                    projection: &predicate_columns,
                    filter: &mut early,
                }),
                false,
                &mut |(_, row)| emit(row),
            );
        }
        self.for_each_primary_prefix(name, schema, values, cancel, projection, &mut |(_, row)| {
            emit(row)
        })
    }

    /// Visit rows whose persisted primary key starts with `values`.
    /// The original join predicate remains responsible for the full equality check.
    pub(crate) fn for_each_primary_prefix(
        &self,
        name: &str,
        schema: &Schema,
        values: &[Cell],
        cancel: &AtomicBool,
        projection: Option<&[bool]>,
        emit: &mut dyn FnMut((String, Row)) -> Result<bool>,
    ) -> Result<()> {
        if let Some(relation) = self.snapshot_relation(name) {
            if values.is_empty() || values.len() > relation.schema.primary.len() {
                return Err(bad("invalid primary key prefix"));
            }
            return self.scan_snapshot_rows(name, relation, cancel, values, projection, None, emit);
        }
        if let Some((tenant, schema)) = self.column_table(name)? {
            if values.is_empty() || values.len() > schema.primary.len() {
                return Err(bad("invalid primary key prefix"));
            }
            if values.len() < schema.primary.len() {
                let kinds = schema
                    .primary
                    .iter()
                    .take(values.len())
                    .map(|&i| schema.fields[i].kind.clone())
                    .collect::<Vec<_>>();
                let prefix = column_format::sort_key(&kinds, values)?;
                return self.column_scan_pruned(
                    name,
                    tenant,
                    &schema,
                    cancel,
                    None,
                    None,
                    None,
                    &[],
                    Some(&prefix),
                    None,
                    true,
                    &mut |(key, mut row)| {
                        let fields = schema
                            .primary
                            .iter()
                            .take(values.len())
                            .map(|&i| row[i].clone())
                            .collect::<Vec<_>>();
                        if column_format::sort_key(&kinds, &fields)? != prefix {
                            return Ok(true);
                        }
                        if let Some(projection) = projection {
                            for (i, cell) in row.iter_mut().enumerate() {
                                if !projection.get(i).copied().unwrap_or(true) {
                                    *cell = Cell::Null;
                                }
                            }
                        }
                        emit((key, row))
                    },
                );
            }
            return self.column_scan(
                name,
                tenant,
                &schema,
                cancel,
                Some(values),
                projection,
                None,
                emit,
            );
        }
        if let Self::Write(tx, _, _) = self {
            if self.temporary(name)?.is_some() {
                return Err(bad("temporary primary prefix scan is unavailable"));
            }
            return PrimaryPrefixReader {
                name: self.read_key(name)?,
                table: tx.open_table(ROWS).map_err(storage)?,
            }
            .visit(schema, values, cancel, projection, emit);
        }
        self.primary_prefix_reader(name)?
            .visit(schema, values, cancel, projection, emit)
    }

    pub(crate) fn primary_prefix_reader(
        &self,
        name: &str,
    ) -> Result<PrimaryPrefixReader<impl ReadableTable<&'static str, &'static [u8]> + '_>> {
        if self.column_table(name)?.is_some() {
            return Err(Error::unsupported(
                "shared column primary probes are not implemented",
            ));
        }
        let Self::Read(tx, _, _) = self else {
            return Err(bad("a shared primary probe requires a read snapshot"));
        };
        if self.temporary(name)?.is_some() {
            return Err(bad("temporary primary prefix scan is unavailable"));
        }
        Ok(PrimaryPrefixReader {
            name: self.read_key(name)?,
            table: tx.open_table(ROWS).map_err(storage)?,
        })
    }

    pub(crate) fn databases(&self) -> Result<Vec<String>> {
        fn list(t: &impl ReadableTable<&'static str, u8>, tenant: u64) -> Result<Vec<String>> {
            let prefix = prefix(tenant);
            t.iter()
                .map_err(storage)?
                .filter_map(|x| match x {
                    Err(e) => Some(Err(storage(e))),
                    Ok((key, _)) => {
                        let value = key.value();
                        if tenant == 0 && value.starts_with('\x01') {
                            None
                        } else {
                            value.strip_prefix(&prefix).map(|name| Ok(name.to_owned()))
                        }
                    }
                })
                .collect()
        }
        let mut names = match self {
            Self::Read(tx, tenant, _) => list(&tx.open_table(DATABASES).map_err(storage)?, *tenant),
            Self::Write(tx, tenant, _) => {
                list(&tx.open_table(DATABASES).map_err(storage)?, *tenant)
            }
        }?;
        for name in [
            SYSTEM_DATABASE,
            INFORMATION_SCHEMA_DATABASE,
            crate::system_relations::MYSQL_DATABASE,
        ] {
            if self.virtual_system_database(name)? && !names.iter().any(|existing| existing == name)
            {
                names.push(name.into());
            }
        }
        names.sort();
        Ok(names)
    }
    pub(crate) fn contains_database(&self, name: &str) -> Result<bool> {
        if self.tenant() == 0 && name.starts_with('\x01') {
            return Ok(false);
        }
        fn contains(table: &impl ReadableTable<&'static str, u8>, key: &str) -> Result<bool> {
            Ok(table.get(key).map_err(storage)?.is_some())
        }
        let key = self.key(name);
        let found = match self {
            Self::Read(tx, _, _) => contains(&tx.open_table(DATABASES).map_err(storage)?, &key)?,
            Self::Write(tx, _, _) => contains(&tx.open_table(DATABASES).map_err(storage)?, &key)?,
        };
        Ok(found || self.virtual_system_database(name)?)
    }

    pub(crate) fn database_exists(&self, name: &str) -> Result<()> {
        if self.databases()?.iter().any(|s| s == name) {
            Ok(())
        } else {
            Err(Error::new(
                1049,
                "42000",
                format!("unknown database {name}"),
            ))
        }
    }

    fn scan_database_exists(
        &self,
        name: &str,
        io: Option<&crate::rocks::ScanIo<'_>>,
    ) -> Result<()> {
        let Self::Read(tx, _, _) = self else {
            return self.database_exists(name);
        };
        let exists = !(self.tenant() == 0 && name.starts_with('\x01'))
            && tx.scan_table_record_with_io(DATABASES, &self.key(name), io, |_| Ok(()))?;
        if exists || self.virtual_system_database_with_io(name, io)? {
            Ok(())
        } else {
            Err(Error::new(
                1049,
                "42000",
                format!("unknown database {name}"),
            ))
        }
    }
    pub(crate) fn subscription_tables(
        &self,
        tenant: u64,
        database: &str,
    ) -> Result<Option<Vec<String>>> {
        let publication = match self {
            Self::Read(tx, _, _) => crate::publication_storage::read_active_publication(
                &tx.open_table(crate::publication_storage::SUBSCRIPTIONS)
                    .map_err(storage)?,
                &tx.open_table(crate::publication_storage::PUBLICATIONS)
                    .map_err(storage)?,
                tenant,
                database,
            )?,
            Self::Write(tx, _, _) => crate::publication_storage::read_active_publication(
                &tx.open_table(crate::publication_storage::SUBSCRIPTIONS)
                    .map_err(storage)?,
                &tx.open_table(crate::publication_storage::PUBLICATIONS)
                    .map_err(storage)?,
                tenant,
                database,
            )?,
        };
        let Some(publication) = publication else {
            return Ok(None);
        };
        let source = match self {
            Self::Read(tx, _, _) => Self::Read(tx, publication.tenant, None),
            Self::Write(tx, _, _) => Self::Write(tx, publication.tenant, None),
        };
        let mut tables = source
            .tables(&publication.database)?
            .into_iter()
            .filter(|table| crate::publication_storage::published_table(&publication, table))
            .collect::<Vec<_>>();
        tables.sort();
        Ok(Some(tables))
    }

    // SHOW excludes views in subscription databases only. Do not change
    // direct relation binding or the publication's full catalog membership.
    pub(crate) fn show_tables(&self, database: &str, cancel: &AtomicBool) -> Result<Vec<String>> {
        let names = self.tables(database)?;
        if self.subscription(self.tenant(), database)?.is_none() {
            return Ok(names);
        }
        let persistent = self.without_temporary();
        let mut visible = Vec::new();
        for name in names {
            check_cancel(cancel)?;
            let (schema, _) = persistent.schema_metadata(&format!("{database}.{name}"))?;
            if !schema.view {
                visible.push(name);
            }
        }
        Ok(visible)
    }

    pub(crate) fn tables(&self, database: &str) -> Result<Vec<String>> {
        if let Some(tables) = self.subscription_tables(self.tenant(), database)? {
            return Ok(tables);
        }
        if self.virtual_system_database(database)? {
            let mut names = crate::system_relations::table_names(database)
                .ok_or_else(|| Error::new(1049, "42000", format!("unknown database {database}")))?;
            if database == SYSTEM_DATABASE
                && matches!(self, Self::Read(_, tenant, _) | Self::Write(_, tenant, _) if *tenant != 0)
            {
                names.retain(|name| {
                    matches!(
                        name.as_str(),
                        "mo_columns"
                            | "mo_database"
                            | "mo_indexes"
                            | "mo_role"
                            | "mo_role_grant"
                            | "mo_role_privs"
                            | "mo_pubs"
                            | "mo_subs"
                            | "mo_tables"
                            | "mo_user"
                            | "mo_user_grant"
                    )
                });
            }
            names.sort();
            return Ok(names);
        }
        fn list(
            t: &impl ReadableTable<&'static str, &'static [u8]>,
            prefix: &str,
        ) -> Result<Vec<String>> {
            let mut names = Vec::new();
            for row in t.iter().map_err(storage)? {
                let (k, _) = row.map_err(storage)?;
                if let Some(name) = k.value().strip_prefix(prefix) {
                    names.push(name.into());
                }
            }
            Ok(names)
        }
        let prefix = self.key(&format!("{database}."));
        match self {
            Self::Read(tx, _, _) => list(&tx.open_table(CATALOG).map_err(storage)?, &prefix),
            Self::Write(tx, _, _) => list(&tx.open_table(CATALOG).map_err(storage)?, &prefix),
        }
    }
}

/// Copy persisted rows in bounded batches while retaining their physical identities.
pub(crate) fn clone_rows(
    source_view: &View<'_>,
    source: &str,
    tx: &WriteTransaction,
    target_view: &View<'_>,
    target: &str,
    cancel: &AtomicBool,
) -> Result<()> {
    if let Some(temporary) = source_view.temporary(source)? {
        return clone_rows(&temporary, source, tx, target_view, target, cancel);
    }
    fn batch(
        table: &impl ReadableTable<&'static str, &'static [u8]>,
        start: &str,
        end: &str,
        cancel: &AtomicBool,
    ) -> Result<Vec<(String, Vec<u8>)>> {
        let mut rows = Vec::new();
        let mut bytes = 0usize;
        for entry in table
            .range(start..end)
            .map_err(storage)?
            .take(CLONE_BATCH_ROWS)
        {
            check_cancel(cancel)?;
            let (key, value) = entry.map_err(storage)?;
            bytes = bytes.saturating_add(key.value().len() + value.value().len());
            rows.push((key.value().to_owned(), value.value().to_vec()));
            if bytes >= CLONE_BATCH_BYTES {
                break;
            }
        }
        Ok(rows)
    }

    let source_key = source_view.read_key(source)?;
    let source_prefix = format!("{source_key}/");
    let target_prefix = format!("{}/", target_view.key(target));
    let end = format!("{source_key}0");
    let mut start = source_prefix.clone();
    loop {
        let batch = match source_view {
            View::Read(source, _, _) => batch(
                &source.open_table(ROWS).map_err(storage)?,
                &start,
                &end,
                cancel,
            )?,
            View::Write(source, _, _) => batch(
                &source.open_table(ROWS).map_err(storage)?,
                &start,
                &end,
                cancel,
            )?,
        };
        let Some(last) = batch.last().map(|(key, _)| key.clone()) else {
            break;
        };
        let mut rows = tx.open_table(ROWS).map_err(storage)?;
        for (key, value) in batch {
            check_cancel(cancel)?;
            let suffix = key
                .strip_prefix(&source_prefix)
                .filter(|suffix| !suffix.is_empty() && !suffix.contains('/'))
                .ok_or_else(|| storage("invalid clone source row key"))?;
            rows.insert(
                format!("{target_prefix}{suffix}").as_str(),
                value.as_slice(),
            )
            .map_err(storage)?;
        }
        start = format!("{last}\0");
    }
    Ok(())
}

/// Resolve a complete regular index key in the same snapshot as the row view.
pub(crate) fn lookup(
    view: &View<'_>,
    name: &str,
    schema: &Schema,
    index: &Index,
    values: &[Cell],
    cancel: &AtomicBool,
) -> Result<Vec<String>> {
    #[cfg(test)]
    crate::exec_guard::record_secondary_index_lookup();
    let table = view.read_key(name)?;
    if !index.has_secondary_entries() || values.len() != index.columns.len() {
        return Err(storage("invalid secondary index lookup"));
    }
    let mut row = vec![Cell::Null; schema.fields.len()];
    for (&column, value) in index.columns.iter().zip(values) {
        row[column] = value.clone();
    }
    let (prefix, _) = secondary_key_values(&table, index, schema, &row)?;
    let end = format!("{prefix}\x7f");
    fn scan(
        entries: &impl ReadableTable<&'static str, u8>,
        table: &str,
        prefix: &str,
        end: &str,
        cancel: &AtomicBool,
    ) -> Result<Vec<String>> {
        let mut keys = Vec::new();
        let mut bytes = 0usize;
        for entry in entries.range(prefix..end).map_err(storage)? {
            check_cancel(cancel)?;
            let (key, _) = entry.map_err(storage)?;
            let suffix = key
                .value()
                .strip_prefix(prefix)
                .ok_or_else(|| storage("invalid secondary index range"))?;
            if suffix.is_empty() || suffix.contains('/') {
                return Err(storage("invalid secondary index row identity"));
            }
            let key = format!("{table}/{suffix}");
            bytes = bytes.saturating_add(key.len());
            if bytes > MAX_SCAN || keys.len() >= 100_000 {
                return Err(Error::resource(
                    "secondary index lookup exceeds local-alpha budget",
                ));
            }
            keys.push(key);
        }
        Ok(keys)
    }
    let result = match view {
        View::Read(tx, _, _) => scan(
            &tx.open_table(SECONDARY_ENTRIES).map_err(storage)?,
            &table,
            &prefix,
            &end,
            cancel,
        ),
        View::Write(tx, _, _) => scan(
            &tx.open_table(SECONDARY_ENTRIES).map_err(storage)?,
            &table,
            &prefix,
            &end,
            cancel,
        ),
    };
    #[cfg(feature = "restore-crash-test")]
    if result.as_ref().is_ok_and(|keys| !keys.is_empty())
        && std::env::var_os("MORS_RESTORE_INDEX_TRACE").is_some()
    {
        eprintln!("MORS_RESTORE_INDEX_HIT");
    }
    result
}

pub(crate) fn row_key(table: &str, key: i64) -> String {
    format!("{table}/{:016x}", (key as u64) ^ (1 << 63))
}

pub(crate) fn primary_id(value: &Cell, field: &Field) -> Result<i64> {
    match value {
        Cell::Int(id) => Ok(*id),
        Cell::UInt(id) if field.kind == Kind::Uint64 => Ok((id ^ (1 << 63)) as i64),
        Cell::Date(value) => crate::date::primary(value),
        Cell::DateTime(value) => crate::datetime::primary(value),
        Cell::Timestamp(value) => crate::timestamp::primary(value),
        Cell::Time(value) => Ok(*value),
        _ => Err(bad("invalid primary key")),
    }
}

fn encoded_primary_row_key<'a>(
    table: &str,
    values: impl IntoIterator<Item = &'a Cell>,
) -> Result<String> {
    fn variable(bytes: &mut Vec<u8>, tag: u8, value: &[u8]) -> Result<()> {
        bytes.push(tag);
        bytes.extend_from_slice(&u64::try_from(value.len()).map_err(storage)?.to_be_bytes());
        bytes.extend_from_slice(value);
        Ok(())
    }

    let mut bytes = Vec::new();
    for value in values {
        match value {
            Cell::Int(value) => {
                bytes.push(1);
                bytes.extend_from_slice(&value.to_be_bytes());
            }
            Cell::UInt(value) => {
                bytes.push(2);
                bytes.extend_from_slice(&value.to_be_bytes());
            }
            Cell::Float(value) if value.is_finite() => {
                bytes.push(3);
                let value = if *value == 0.0 { 0.0 } else { *value };
                bytes.extend_from_slice(&value.to_bits().to_be_bytes());
            }
            Cell::Decimal(value) => variable(&mut bytes, 4, value.as_bytes())?,
            Cell::Date(value) => variable(&mut bytes, 5, value.as_bytes())?,
            Cell::DateTime(value) => variable(&mut bytes, 6, value.as_bytes())?,
            Cell::Timestamp(value) => variable(&mut bytes, 7, value.as_bytes())?,
            Cell::Text(value) => variable(&mut bytes, 8, value.as_bytes())?,
            Cell::Time(value) => {
                bytes.push(9);
                bytes.extend_from_slice(&value.to_be_bytes());
            }
            Cell::Binary(value) => variable(&mut bytes, 10, value)?,
            _ => return Err(bad("invalid primary key")),
        }
        if bytes.len() > MAX_SCAN / 2 {
            return Err(Error::resource(
                "primary key exceeds local-alpha write budget",
            ));
        }
    }
    let mut encoded = String::with_capacity(bytes.len() * 2 + 1);
    encoded.push('k');
    for byte in bytes {
        write!(&mut encoded, "{byte:02x}").map_err(storage)?;
    }
    Ok(format!("{table}/{encoded}"))
}

// Reserve this identity solely for the synthetic RowId key in tables without an explicit primary key.
pub(crate) fn column_primary_index(schema: &Schema) -> Result<u64> {
    schema
        .primary_id
        .or_else(|| schema.primary.is_empty().then_some(u64::MAX))
        .ok_or_else(|| storage("missing primary index identity"))
}

pub(crate) fn column_hidden_row_id(table: &str, key: &str) -> Result<u64> {
    let encoded = key
        .strip_prefix(&format!("{table}/"))
        .ok_or_else(|| storage("invalid hidden row identity prefix"))?;
    let value = u64::from_str_radix(encoded, 16).map_err(storage)? ^ (1 << 63);
    if value == 0 {
        return Err(storage("invalid hidden row identity"));
    }
    Ok(value)
}

pub(crate) fn primary_row_key(table: &str, schema: &Schema, row: &[Cell]) -> Result<String> {
    if !schema.extended_primary_format()
        && let Some(primary) = schema.single_primary()
    {
        return Ok(row_key(
            table,
            primary_id(&row[primary], &schema.fields[primary])?,
        ));
    }
    if schema.primary.is_empty() {
        return Err(storage("missing primary key"));
    }
    let values = schema
        .primary
        .iter()
        .map(|&column| {
            row.get(column)
                .ok_or_else(|| storage("invalid primary column"))
        })
        .collect::<Result<Vec<_>>>()?;
    encoded_primary_row_key(table, values)
}

pub(crate) fn primary_key_prefix(table: &str, schema: &Schema, values: &[Cell]) -> Result<String> {
    if values.is_empty() || values.len() > schema.primary.len() {
        return Err(bad("invalid primary key prefix"));
    }
    if !schema.extended_primary_format() {
        let primary = schema
            .single_primary()
            .ok_or_else(|| bad("invalid legacy primary key prefix"))?;
        if values.len() != 1 {
            return Err(bad("invalid legacy primary key prefix"));
        }
        return Ok(row_key(
            table,
            primary_id(&values[0], &schema.fields[primary])?,
        ));
    }
    encoded_primary_row_key(table, values)
}

const BULK_BATCH_MIN_ROWS: usize = 4096;
const BULK_ROW_ID_START: i64 = 1 << 62;

/// Small writes share an appendable physical range; large writes use independent
/// bulk ranges, matching MO's workspace/block split without new persisted metadata.
#[derive(Clone, Copy)]
pub(crate) enum RowIdLane {
    Append,
    Bulk,
}

impl RowIdLane {
    pub(crate) fn for_batch(rows: usize) -> Self {
        if rows >= BULK_BATCH_MIN_ROWS {
            Self::Bulk
        } else {
            Self::Append
        }
    }

    pub(crate) fn advance(self, id: i64) -> Result<i64> {
        let limit = match self {
            Self::Append => BULK_ROW_ID_START - 1,
            Self::Bulk => i64::MAX,
        };
        id.checked_add(1)
            .filter(|next| *next <= limit)
            .ok_or_else(|| Error::resource("hidden row identity exhausted"))
    }
}

// Hidden identities have no external sequence semantics. A deleted tail may be
// reused only because its secondary entries are removed in the same transaction.
pub(crate) fn next_row_id(tx: &WriteTransaction, table: &str, lane: RowIdLane) -> Result<i64> {
    let data = tx.open_table(ROWS).map_err(storage)?;
    let prefix = format!("{table}/");
    let (start, end, first) = match lane {
        RowIdLane::Append => (prefix.clone(), row_key(table, BULK_ROW_ID_START), 1),
        RowIdLane::Bulk => (
            row_key(table, BULK_ROW_ID_START),
            format!("{table}0"),
            BULK_ROW_ID_START,
        ),
    };
    let mut range = data.range(start.as_str()..end.as_str()).map_err(storage)?;
    match range.next_back().transpose().map_err(storage)? {
        Some((key, _)) => {
            let encoded = key
                .value()
                .strip_prefix(&prefix)
                .ok_or_else(|| storage("invalid row identity prefix"))?;
            let last = (u64::from_str_radix(encoded, 16).map_err(storage)? ^ (1 << 63)) as i64;
            lane.advance(last)
        }
        None => Ok(first),
    }
}

fn history_tenant(table: &str) -> Result<u64> {
    if let Some(rest) = table.strip_prefix('\u{1}') {
        let (id, _) = rest
            .split_once('/')
            .ok_or_else(|| storage("invalid history table"))?;
        u64::from_str_radix(id, 16).map_err(storage)
    } else {
        Ok(0)
    }
}

fn history_key_bits(table: &str, row_key: &str) -> Result<u64> {
    let encoded = row_key
        .strip_prefix(&format!("{table}/"))
        .ok_or_else(|| storage("invalid history row key"))?;
    if encoded.len() != 16 || !encoded.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err(storage("unsupported history row key"));
    }
    Ok(u64::from_str_radix(encoded, 16).map_err(storage)? ^ (1 << 63))
}

fn history_sort_key(schema: &Schema, row_id: u64, row: &[Cell]) -> Result<Vec<u8>> {
    if schema.primary.is_empty() {
        return column_format::sort_key_field(&Kind::Uint64, &Cell::UInt(row_id));
    }
    let kinds = schema
        .primary
        .iter()
        .map(|&index| schema.fields[index].kind.clone())
        .collect::<Vec<_>>();
    let values = schema
        .primary
        .iter()
        .map(|&index| {
            row.get(index)
                .cloned()
                .ok_or_else(|| storage("invalid history primary"))
        })
        .collect::<Result<Vec<_>>>()?;
    column_format::sort_key(&kinds, &values)
}

fn history_logical_key(table: &str, schema: &Schema, row_id: u64, row: &[Cell]) -> Result<String> {
    if schema.primary.is_empty() {
        Ok(row_key(table, row_id as i64))
    } else {
        primary_row_key(table, schema, row)
    }
}

pub(crate) fn is_column_history_table(tx: &WriteTransaction, table: &str, id: u64) -> Result<bool> {
    if !tx.column_candidate() {
        return Ok(false);
    }
    let marker = tx
        .column_get(column_catalog::layout_key(history_tenant(table)?, id))
        .map_err(storage)?;
    Ok(marker.as_deref() == Some(&[1]))
}

/// Current column row for a history key, using the caller's schema. The SQL
/// catalog may already be gone after DROP.
pub(crate) fn column_visible_history_row(
    tx: &WriteTransaction,
    table: &str,
    schema: &Schema,
    row_key: &str,
) -> Result<Option<Vec<u8>>> {
    if !tx.column_candidate() {
        return Ok(None);
    }
    let Some(id) = schema.id else {
        return Ok(None);
    };
    let tenant = history_tenant(table)?;
    let marker = tx
        .column_get(column_catalog::layout_key(tenant, id))
        .map_err(storage)?;
    if marker.as_deref() != Some(&[1]) {
        return Ok(None);
    }
    let index = column_primary_index(schema)?;
    let sort_key = if schema.primary.is_empty() {
        column_format::sort_key_field(
            &Kind::Uint64,
            &Cell::UInt(history_key_bits(table, row_key)?),
        )?
    } else {
        let kind = schema
            .single_primary()
            .and_then(|column| schema.fields.get(column))
            .map(|field| field.kind.clone())
            .ok_or_else(|| storage("invalid history primary"))?;
        let bits = history_key_bits(table, row_key)?;
        let cell = if kind == Kind::Uint64 {
            Cell::UInt(bits ^ (1 << 63))
        } else if kind.is_integer() {
            Cell::Int(bits as i64)
        } else {
            return Err(storage("unsupported history primary"));
        };
        column_format::sort_key_field(&kind, &cell)?
    };
    let view =
        column_mvcc::ReadView::borrow_snapshot(tx.column_read_snapshot()).map_err(storage)?;
    let Some((row_id, seq)) =
        column_layout::lookup(&view, tenant, id, index, &sort_key, 100_000, MAX_SCAN)
            .map_err(storage)?
    else {
        return Ok(None);
    };
    let Some(row) =
        column_layout::read_version_projected(&view, tenant, id, row_id, seq, MAX_SCAN, None)
            .map_err(storage)?
    else {
        return Ok(None);
    };
    Ok(Some(serde_json::to_vec(&row).map_err(storage)?))
}

/// Current column row encoded as the PITR JSON value when it is not in `rows_v1`.
pub(crate) fn column_history_value(
    tx: &ReadTransaction,
    table: &str,
    row_key: &str,
) -> Result<Option<Vec<u8>>> {
    // Layout marker `[1]` is the durable column identity. A raw reopen does
    // not set the process-local column_candidate flag, and PITR still has to
    // read the current column row when `rows_v1` has no image.
    let Some(bytes) = tx
        .open_table(CATALOG)
        .map_err(storage)?
        .get(table)
        .map_err(storage)?
    else {
        return Ok(None);
    };
    let schema: Schema = serde_json::from_slice(bytes.value()).map_err(storage)?;
    let Some(id) = schema.id else {
        return Ok(None);
    };
    let tenant = history_tenant(table)?;
    let marker = tx
        .column_get(column_catalog::layout_key(tenant, id))
        .map_err(storage)?;
    if marker.as_deref() != Some(&[1]) {
        return Ok(None);
    }
    let index = column_primary_index(&schema)?;
    let sort_key = if schema.primary.is_empty() {
        column_format::sort_key_field(
            &Kind::Uint64,
            &Cell::UInt(history_key_bits(table, row_key)?),
        )?
    } else {
        let kind = schema
            .single_primary()
            .and_then(|column| schema.fields.get(column))
            .map(|field| field.kind.clone())
            .ok_or_else(|| storage("invalid history primary"))?;
        let bits = history_key_bits(table, row_key)?;
        let cell = if kind == Kind::Uint64 {
            // `row_key` stores `primary_id`, which xors a uint64 with the sign bit.
            Cell::UInt(bits ^ (1 << 63))
        } else if kind.is_integer() {
            Cell::Int(bits as i64)
        } else {
            return Err(storage("unsupported history primary"));
        };
        column_format::sort_key_field(&kind, &cell)?
    };
    let view = column_mvcc::ReadView::borrow_snapshot(tx).map_err(storage)?;
    let Some((row_id, seq)) =
        column_layout::lookup(&view, tenant, id, index, &sort_key, 100_000, MAX_SCAN)
            .map_err(storage)?
    else {
        return Ok(None);
    };
    let Some(row) =
        column_layout::read_version_projected(&view, tenant, id, row_id, seq, MAX_SCAN, None)
            .map_err(storage)?
    else {
        return Ok(None);
    };
    Ok(Some(serde_json::to_vec(&row).map_err(storage)?))
}

/// Walk committed hot rows and sealed coverage. Private overlays are excluded,
/// matching the PITR snapshot that supplies historical preimages.
fn for_each_visible_column_row(
    tx: &WriteTransaction,
    table: &str,
    schema: &Schema,
    mut visit: impl FnMut(u64, u64, Row) -> Result<()>,
) -> Result<()> {
    let table_id = schema
        .id
        .ok_or_else(|| storage("missing history table identity"))?;
    let tenant = history_tenant(table)?;
    let view =
        column_mvcc::ReadView::borrow_snapshot(tx.column_read_snapshot()).map_err(storage)?;
    let cancel = AtomicBool::new(false);
    for_each_column_hot(&view, tenant, table_id, &cancel, |row_id, seq, row| {
        visit(row_id, seq, row)?;
        Ok(true)
    })?;
    let inputs = column_layout::scan_coverage(&view, tenant, table_id, 100_000, MAX_SCAN)
        .map_err(storage)?;
    if inputs.coverage.is_empty() {
        return Ok(());
    }
    let projection = vec![true; schema.fields.len()];
    let predicate_columns = vec![false; schema.fields.len()];
    let mut sealed = Vec::new();
    column_engine_read::scan_rows(
        &view,
        tenant,
        table_id,
        column_engine_read::ScanRowsRequest {
            scan: column_engine_read::ScanRequest {
                schema,
                projection: &projection,
                predicate_columns: &predicate_columns,
                inputs: &inputs,
                budget: MAX_SCAN,
                cancel: &cancel,
            },
            private: &[],
            target: None,
        },
        |_| Ok(true),
        |_| Ok(true),
        |_, identities| {
            for identity in identities {
                let Some(seq) = identity.begin_seq else {
                    return Err(storage("uncommitted column history row"));
                };
                sealed.push((identity.row_id, seq));
            }
            Ok(true)
        },
    )?;
    for (row_id, seq) in sealed {
        let Some(row) = column_layout::read_version_projected(
            &view, tenant, table_id, row_id, seq, MAX_SCAN, None,
        )
        .map_err(storage)?
        else {
            return Err(storage("missing sealed history row"));
        };
        visit(row_id, seq, row)?;
    }
    Ok(())
}

pub(crate) fn collect_column_history_keys(
    tx: &WriteTransaction,
    table: &str,
    schema: &Schema,
    keys: &mut std::collections::BTreeSet<String>,
) -> Result<()> {
    // A changed row is already in the version log and still visible in the
    // current column scan. That overlap is one identity. Only a key repeated
    // inside this scan is corrupt.
    let mut live = std::collections::BTreeSet::new();
    for_each_visible_column_row(tx, table, schema, |row_id, _, row| {
        let key = history_logical_key(table, schema, row_id, &row)?;
        if !live.insert(key.clone()) {
            return Err(storage("duplicate column history identity"));
        }
        keys.insert(key);
        if keys.len() > MAX_SCAN / 64 {
            return Err(storage("PITR restore exceeds row budget"));
        }
        Ok(())
    })
}

struct RestoredColumnWrite<'a> {
    tenant: u64,
    table_id: u64,
    index: u64,
    row_id: u64,
    expected: Option<u64>,
    sort_key: Vec<u8>,
    row: Option<Row>,
    logical_key: &'a str,
    old: Option<&'a [u8]>,
}

fn stage_restored_column_row(
    tx: &WriteTransaction,
    write: RestoredColumnWrite<'_>,
    on_row: &mut dyn FnMut() -> Result<()>,
) -> Result<()> {
    let RestoredColumnWrite {
        tenant,
        table_id,
        index,
        row_id,
        expected,
        sort_key,
        row,
        logical_key,
        old,
    } = write;
    let new_bytes = match &row {
        Some(row) => Some(serde_json::to_vec(row).map_err(storage)?),
        None => None,
    };
    tx.history_write(
        true,
        b"\x01rows_v1\0",
        logical_key.as_bytes(),
        old,
        new_bytes.as_deref(),
    )
    .map_err(storage)?;
    tx.stage_column_row(
        tenant,
        table_id,
        index,
        crate::rocks::ColumnRowMutation {
            row_id,
            expected,
            sort_key,
            row,
        },
    )
    .map_err(storage)?;
    on_row()
}

/// Rewrite one history-protected column table to the restored logical rows.
pub(crate) fn restore_column_history(
    tx: &WriteTransaction,
    table: &str,
    schema: &Schema,
    desired: &[(String, Option<Vec<u8>>)],
    // Callers own row-id allocation and the per-row fault point. Naming those
    // modules here would cycle storage with object_ids and ownership.
    reserve_rows: &mut dyn FnMut(u64) -> Result<std::ops::RangeInclusive<u64>>,
    on_row: &mut dyn FnMut() -> Result<()>,
) -> Result<()> {
    let table_id = schema
        .id
        .ok_or_else(|| storage("missing history table identity"))?;
    let tenant = history_tenant(table)?;
    let index = column_primary_index(schema)?;
    let mut current: std::collections::BTreeMap<String, (u64, u64, Vec<u8>, Row)> =
        std::collections::BTreeMap::new();
    for_each_visible_column_row(tx, table, schema, |row_id, seq, row| {
        let key = history_logical_key(table, schema, row_id, &row)?;
        let sort_key = history_sort_key(schema, row_id, &row)?;
        if current.insert(key, (row_id, seq, sort_key, row)).is_some() {
            return Err(storage("duplicate column history identity"));
        }
        Ok(())
    })?;
    let mut wanted = std::collections::BTreeMap::<&str, Option<Row>>::new();
    for (key, value) in desired {
        let row = match value {
            Some(bytes) => Some(serde_json::from_slice(bytes).map_err(storage)?),
            None => None,
        };
        wanted.insert(key.as_str(), row);
    }
    // A hidden RowId is the history key. Restore it in place, including a
    // deleted head, so a later restore still sees one identity. Primary-key
    // tables allocate a fresh RowId because the key is the primary value.
    let mut pending_inserts = Vec::new();
    for (key, value) in desired {
        if current.contains_key(key) {
            continue;
        }
        let Some(bytes) = value else {
            continue;
        };
        let row: Row = serde_json::from_slice(bytes).map_err(storage)?;
        let reuse = if schema.primary.is_empty() {
            let historical = column_hidden_row_id(table, key)?;
            let expected =
                column_layout::row_head_seq(tx, tenant, table_id, historical).map_err(storage)?;
            Some((historical, expected))
        } else {
            None
        };
        pending_inserts.push((key.as_str(), row, reuse));
    }
    let inserts = pending_inserts
        .iter()
        .filter(|(_, _, reuse)| reuse.is_none())
        .count() as u64;
    let mut fresh = if inserts == 0 {
        None
    } else {
        Some(reserve_rows(inserts)?)
    }
    .into_iter()
    .flatten();
    for (key, (row_id, seq, sort_key, row)) in &current {
        match wanted.get(key.as_str()) {
            Some(Some(restored)) if restored == row => {}
            Some(Some(restored)) => {
                let sort_key = history_sort_key(schema, *row_id, restored)?;
                let old = serde_json::to_vec(row).map_err(storage)?;
                stage_restored_column_row(
                    tx,
                    RestoredColumnWrite {
                        tenant,
                        table_id,
                        index,
                        row_id: *row_id,
                        expected: Some(*seq),
                        sort_key,
                        row: Some(restored.clone()),
                        logical_key: key,
                        old: Some(&old),
                    },
                    on_row,
                )?;
            }
            Some(None) | None => {
                let old = serde_json::to_vec(row).map_err(storage)?;
                stage_restored_column_row(
                    tx,
                    RestoredColumnWrite {
                        tenant,
                        table_id,
                        index,
                        row_id: *row_id,
                        expected: Some(*seq),
                        sort_key: sort_key.clone(),
                        row: None,
                        logical_key: key,
                        old: Some(&old),
                    },
                    on_row,
                )?;
            }
        }
    }
    for (key, row, reuse) in pending_inserts {
        let (row_id, expected, sort_key) = if let Some((row_id, expected)) = reuse {
            let sort_key = column_format::sort_key_field(&Kind::Uint64, &Cell::UInt(row_id))?;
            (row_id, expected, sort_key)
        } else {
            let row_id = fresh
                .next()
                .ok_or_else(|| storage("missing row identity"))?;
            let sort_key = if schema.primary.is_empty() {
                column_format::sort_key_field(&Kind::Uint64, &Cell::UInt(row_id))?
            } else {
                history_sort_key(schema, row_id, &row)?
            };
            (row_id, None, sort_key)
        };
        stage_restored_column_row(
            tx,
            RestoredColumnWrite {
                tenant,
                table_id,
                index,
                row_id,
                expected,
                sort_key,
                row: Some(row),
                logical_key: key,
                old: None,
            },
            on_row,
        )?;
    }
    Ok(())
}

/// Record a delete preimage for every visible column row. Column DROP does not
/// walk `rows_v1`, so without this the version log misses rows that were never
/// updated after insert.
pub(crate) fn archive_column_drop_history(
    tx: &WriteTransaction,
    table: &str,
    schema: &Schema,
) -> Result<()> {
    for_each_visible_column_row(tx, table, schema, |row_id, _, row| {
        let key = history_logical_key(table, schema, row_id, &row)?;
        let old = serde_json::to_vec(&row).map_err(storage)?;
        tx.history_write(
            true,
            b"\x01rows_v1\0",
            key.as_bytes(),
            Some(old.as_slice()),
            None,
        )
        .map_err(storage)?;
        Ok(())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn staged_column_adapter_reads_reinsert_and_undo() {
        use crate::rocks::sql_writes::{ColumnDelta, ColumnKey, ColumnValue, Origin, SqlWrites};
        let writes = SqlWrites::default();
        let key = ColumnKey {
            tenant: 1,
            table: 2,
            primary_index: 3,
            sort_key: b"key".as_slice().into(),
        };
        let origin = Origin {
            row_id: 4,
            begin_seq: 5,
        };
        let payload = writes
            .payload(&serde_json::to_vec(&vec![Cell::Int(8)]).unwrap())
            .unwrap();
        writes
            .put_column(
                key.clone(),
                Some(ColumnDelta {
                    origin: Some(origin),
                    current: Some(ColumnValue::KeepIdentity(payload.clone())),
                }),
            )
            .unwrap();
        let checkpoint = writes.checkpoint();
        writes
            .put_column(
                key.clone(),
                Some(ColumnDelta {
                    origin: Some(origin),
                    current: Some(ColumnValue::Insert(payload)),
                }),
            )
            .unwrap();
        let pending = ColumnPending::Sql(&writes);
        assert_eq!(
            pending
                .by_key(1, 2, 3, b"key")
                .unwrap()
                .unwrap()
                .row
                .unwrap(),
            vec![Cell::Int(8)]
        );
        assert!(pending.by_id(1, 2, 4).unwrap().unwrap().row.is_none());
        let mut inserts = 0;
        pending
            .for_each(1, 2, |row| {
                inserts += usize::from(row.row.is_some());
                Ok(())
            })
            .unwrap();
        assert_eq!(inserts, 1);
        writes.rollback_to(checkpoint);
        assert_eq!(
            pending.by_id(1, 2, 4).unwrap().unwrap().row.unwrap(),
            vec![Cell::Int(8)]
        );
        writes
            .put_column(
                key,
                Some(ColumnDelta {
                    origin: Some(origin),
                    current: None,
                }),
            )
            .unwrap();
        assert!(
            pending
                .by_key(1, 2, 3, b"key")
                .unwrap()
                .unwrap()
                .row
                .is_none()
        );
    }

    #[test]
    fn streamed_hot_row_budget_respects_projection() {
        let row = vec![Cell::Text("x".repeat(MAX_SCAN / 2))];
        assert!(check_column_hot_row(&row, &[true]).is_err());
        assert!(check_column_hot_row(&row, &[false]).is_ok());
        assert!(check_column_hot_row(&[Cell::Text("small".into())], &[true]).is_ok());
    }

    #[test]
    fn projected_decode_preserves_source_positions_and_trailing_columns() {
        let row = vec![
            Cell::Int(7),
            Cell::Text("unused long text".into()),
            Cell::Decimal("12.30".into()),
            Cell::Date("1998-08-11".into()),
        ];
        let bytes = serde_json::to_vec(&row).unwrap();
        assert_eq!(
            decode_row(&bytes, Some(&[true, false, true])).unwrap(),
            vec![
                Cell::Int(7),
                Cell::Null,
                Cell::Decimal("12.30".into()),
                Cell::Date("1998-08-11".into()),
            ]
        );
        assert_eq!(decode_row(&bytes, None).unwrap(), row);
    }

    #[test]
    fn candidate_decode_filters_before_output_projection() {
        let row = vec![
            Cell::Int(7),
            Cell::Text("unused long text".into()),
            Cell::Decimal("12.30".into()),
            Cell::Date("1998-08-11".into()),
        ];
        let bytes = serde_json::to_vec(&row).unwrap();
        let prefilter_projection = [true, false, false, false];
        let output_projection = [false, false, true, false];
        let keep = std::cell::Cell::new(false);
        let mut visits = 0;
        let mut filter = |row: &[Cell]| {
            visits += 1;
            assert_eq!(row, [Cell::Int(7), Cell::Null, Cell::Null, Cell::Null]);
            Ok(keep.get())
        };
        let mut prefilter = Some(ScanPrefilter {
            projection: &prefilter_projection,
            filter: &mut filter,
        });
        assert_eq!(
            decode_candidate(&bytes, Some(&output_projection), &mut prefilter).unwrap(),
            None
        );
        keep.set(true);
        assert_eq!(
            decode_candidate(&bytes, Some(&output_projection), &mut prefilter).unwrap(),
            Some(vec![
                Cell::Null,
                Cell::Null,
                Cell::Decimal("12.30".into()),
                Cell::Null,
            ])
        );
        assert_eq!(visits, 2);
    }

    #[test]
    fn scan_cache_keys_require_equivalent_non_null_membership() {
        let rows = vec![vec![Cell::Int(2)], vec![Cell::Int(1)], vec![Cell::Int(2)]];
        let key = ScanCacheKey::from_rows(vec![3], false, &rows, &[Kind::Int]).unwrap();
        let reordered = ScanCacheKey::from_keys(
            vec![3],
            false,
            vec![
                vec![crate::keys::EqualityKey::Int(1)],
                vec![crate::keys::EqualityKey::Int(2)],
            ],
            &[Kind::Int],
        )
        .unwrap();
        assert!(key == reordered);
        assert!(key != ScanCacheKey::from_rows(vec![4], false, &rows, &[Kind::Int]).unwrap());
        assert!(ScanCacheKey::from_rows(vec![3], true, &rows, &[Kind::Int]).is_none());
        assert!(
            ScanCacheKey::from_rows(
                vec![3],
                false,
                &[vec![Cell::Int(1)], vec![Cell::Null]],
                &[Kind::Int],
            )
            .is_none()
        );
        assert!(ScanCacheKey::from_rows(vec![3], true, &[], &[Kind::Int]).is_some());
        assert!(ScanCacheKey::from_rows(vec![3], false, &rows, &[Kind::Uint64]).is_none());
        assert!(
            ScanCacheKey::from_rows(
                vec![3],
                false,
                &[vec![Cell::Decimal("1.0".into())]],
                &[Kind::Decimal(10, 1)],
            )
            .is_none()
        );
    }

    #[test]
    fn projected_decode_supports_every_persisted_cell_type() {
        let row = vec![
            Cell::Null,
            Cell::Int(-7),
            Cell::UInt(u64::MAX),
            Cell::Float(1.25),
            Cell::Decimal("12.30".into()),
            Cell::Date("1998-08-11".into()),
            Cell::DateTime("1998-08-11 01:02:03.000004".into()),
            Cell::Timestamp("1998-08-11 01:02:03.000004".into()),
            Cell::Time(-1234),
            Cell::Json("{\"a\":1}".into()),
            Cell::Text("text".into()),
            Cell::Binary(vec![0, 1, 255]),
            Cell::Vector(vec![1.25, -2.5]),
            Cell::Vector64(vec![1.25, -2.5]),
        ];
        let bytes = serde_json::to_vec(&row).unwrap();
        assert_eq!(
            decode_row(&bytes, Some(&vec![true; row.len()])).unwrap(),
            row
        );
        let projection = (0..row.len())
            .map(|index| index % 2 == 0)
            .collect::<Vec<_>>();
        let expected = row
            .iter()
            .zip(&projection)
            .map(
                |(cell, selected)| {
                    if *selected { cell.clone() } else { Cell::Null }
                },
            )
            .collect::<Vec<_>>();
        assert_eq!(decode_row(&bytes, Some(&projection)).unwrap(), expected);
    }
}
