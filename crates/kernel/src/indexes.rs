//! Transactional secondary index entries for supported CREATE TABLE definitions.
use crate::kv::{ReadableTable, WriteTransaction};
use crate::storage::{FORMAT, ROWS};
use crate::types::*;
use std::{
    collections::HashSet,
    sync::atomic::{AtomicBool, Ordering},
};

use crate::storage::SECONDARY_ENTRIES as ENTRIES;
const VERSION: u64 = 58;
const MAX_WRITE_ENTRIES: usize = 100_000;
// At most two deltas per row and index: one MO block's worth of entries.
const WRITE_BATCH_ROWS: usize = 4096;

pub(crate) fn initialize(tx: &WriteTransaction) -> Result<()> {
    tx.open_table(ENTRIES).map_err(storage)?;
    #[cfg(test)]
    crate::ownership::checkpoint("index_table_created")?;
    let mut format = tx.open_table(FORMAT).map_err(storage)?;
    let version = format
        .get("version")
        .map_err(storage)?
        .map_or(1, |v| v.value());
    format
        .insert("version", version.max(VERSION))
        .map_err(storage)?;
    #[cfg(test)]
    crate::ownership::checkpoint("index_format_written")?;
    Ok(())
}

pub(crate) fn validate_version(tx: &WriteTransaction, version: u64) -> Result<()> {
    let present = tx
        .list_tables()
        .map_err(storage)?
        .any(|t| t.name() == ENTRIES.name());
    if present != (version >= VERSION) {
        return Err(storage("missing or unexpected secondary index metadata"));
    }
    Ok(())
}

fn version(tx: &WriteTransaction) -> Result<u64> {
    Ok(tx
        .open_table(FORMAT)
        .map_err(storage)?
        .get("version")
        .map_err(storage)?
        .map_or(1, |v| v.value()))
}

struct Entry {
    key: String,
    prefix: String,
    unique: bool,
    duplicate: String,
}

pub(crate) struct UniqueKey {
    pub(crate) prefix: String,
    pub(crate) duplicate: String,
}

fn key_parts(
    table: &str,
    index: &Index,
    schema: &Schema,
    row: &[Cell],
) -> Result<(String, bool, String)> {
    let (prefix, values) = crate::storage::secondary_key_values(table, index, schema, row)?;
    let unique = index.unique && values.iter().all(|v| !matches!(v, Cell::Null));
    let display = |value: &Cell, field: &Field| -> Result<String> {
        Ok(match (value, &field.kind) {
            (Cell::Int(v), Kind::Bool) => (v != &0).to_string(),
            (Cell::Int(v), _) => v.to_string(),
            (Cell::UInt(v), _) => v.to_string(),
            (Cell::Float(v), _) => v.to_string(),
            (Cell::Time(v), Kind::Time(scale)) => crate::time::format(*v, *scale),
            (Cell::DateTime(v), Kind::DateTime(scale))
            | (Cell::Timestamp(v), Kind::Timestamp(scale)) => {
                let length = 19 + if *scale == 0 { 0 } else { 1 + scale };
                v.get(..length)
                    .ok_or_else(|| storage("invalid indexed date/time"))?
                    .to_owned()
            }
            (Cell::Decimal(v) | Cell::Date(v) | Cell::Text(v), _) => v.clone(),
            (Cell::Binary(v), _) => String::from_utf8_lossy(v).into_owned(),
            (Cell::Null, _) => String::new(),
            _ => return Err(storage("invalid indexed value")),
        })
    };
    let values = values
        .iter()
        .zip(&index.columns)
        .map(|(value, &column)| display(value, &schema.fields[column]))
        .collect::<Result<Vec<_>>>()?;
    let columns = index
        .columns
        .iter()
        .map(|&i| schema.fields[i].name.as_str())
        .collect::<Vec<_>>();
    let (value, columns) = if columns.len() == 1 {
        (values[0].clone(), columns[0].to_owned())
    } else {
        (
            format!("({})", values.join(",")),
            format!("({})", columns.join(",")),
        )
    };
    Ok((
        prefix,
        unique,
        format!("Duplicate entry '{value}' for key '{columns}'"),
    ))
}

pub(crate) fn unique_key(
    table: &str,
    index: &Index,
    schema: &Schema,
    row: &[Cell],
) -> Result<Option<UniqueKey>> {
    let (prefix, unique, duplicate) = key_parts(table, index, schema, row)?;
    Ok(unique.then_some(UniqueKey { prefix, duplicate }))
}

fn entry(
    table: &str,
    index: &Index,
    schema: &Schema,
    row_key: &str,
    row: &[Cell],
) -> Result<Option<Entry>> {
    let row_id = row_key
        .strip_prefix(&format!("{table}/"))
        .ok_or_else(|| storage("invalid indexed row key"))?;
    let legacy_identity = row_id.len() == 16 && row_id.bytes().all(|b| b.is_ascii_hexdigit());
    let encoded_identity = row_id.strip_prefix('k').is_some_and(|encoded| {
        !encoded.is_empty()
            && encoded.len() % 2 == 0
            && encoded.bytes().all(|b| b.is_ascii_hexdigit())
    });
    if !legacy_identity && !encoded_identity {
        return Err(storage("invalid indexed row"));
    }
    let (prefix, unique, duplicate) = key_parts(table, index, schema, row)?;
    // key_parts already checked row width, prefix types and key positions.
    // For these UNIQUE definitions only, a NULL component omits the whole entry.
    if index.skips_nulls() && !unique {
        return Ok(None);
    }
    Ok(Some(Entry {
        key: format!("{prefix}{row_id}"),
        prefix,
        unique,
        duplicate,
    }))
}

pub(crate) fn find_unique(
    entries: &impl ReadableTable<&'static str, u8>,
    format_version: u64,
    table: &str,
    key: &UniqueKey,
) -> Result<Vec<String>> {
    if format_version < VERSION {
        return Err(storage("index definition predates its storage format"));
    }
    let end = format!("{}\x7f", key.prefix);
    let mut rows = Vec::new();
    for found in entries
        .range(key.prefix.as_str()..end.as_str())
        .map_err(storage)?
    {
        let (entry, _) = found.map_err(storage)?;
        let entry = entry.value();
        let suffix = entry
            .strip_prefix(&key.prefix)
            .ok_or_else(|| storage("invalid secondary index range"))?;
        if suffix.is_empty() || suffix.contains('/') {
            return Err(storage("invalid secondary index row identity"));
        }
        rows.push(format!("{table}/{suffix}"));
    }
    Ok(rows)
}

pub(crate) struct Changes {
    remove: HashSet<String>,
    insert: Vec<String>,
    ivfflat: Option<crate::ivfflat::Changes>,
}

impl Changes {
    pub(crate) fn ivfflat(changes: crate::ivfflat::Changes) -> Self {
        Self {
            remove: HashSet::new(),
            insert: Vec::new(),
            ivfflat: Some(changes),
        }
    }
}

pub(crate) struct PreparedWrite {
    kind: PreparedWriteKind,
    ivfflat: Option<crate::ivfflat::Changes>,
}

enum PreparedWriteKind {
    Inline(Changes),
    Batched { table: String, schema: Schema },
}

impl PreparedWrite {
    pub(crate) fn is_batched(&self) -> bool {
        matches!(self.kind, PreparedWriteKind::Batched { .. })
    }
}

/// Validate the complete old index set and stage its replacement before DDL mutates rows.
pub(crate) fn prepare_reshape(
    tx: &WriteTransaction,
    table: &str,
    old_schema: &Schema,
    new_schema: &Schema,
    old_rows: &[(String, Row)],
    new_rows: &[(String, Row)],
    cancel: &AtomicBool,
) -> Result<Option<Changes>> {
    if version(tx)? < VERSION {
        if !old_schema.indexes.is_empty() || !new_schema.indexes.is_empty() {
            return Err(storage("index definition predates its storage format"));
        }
        return Ok(None);
    }
    let entries = tx.open_table(ENTRIES).map_err(storage)?;
    let mut remove = HashSet::new();
    let mut insert = Vec::new();
    let mut keys = HashSet::new();
    let mut unique = HashSet::new();
    let mut size = 0usize;
    for (key, row) in old_rows {
        for index in &old_schema.indexes {
            if !index.has_secondary_entries() {
                continue;
            }
            check_cancel(cancel)?;
            let Some(entry) = entry(table, index, old_schema, key, row)? else {
                continue;
            };
            size = size.saturating_add(entry.key.len());
            if !remove.insert(entry.key.clone())
                || entries.get(entry.key.as_str()).map_err(storage)?.is_none()
            {
                return Err(storage("missing or duplicate secondary index entry"));
            }
            if size > MAX_SCAN || remove.len() >= 100_000 {
                return Err(Error::resource(
                    "secondary index reshape exceeds local-alpha budget",
                ));
            }
        }
    }
    let start = format!("{table}/");
    let end = format!("{table}0");
    for found in entries
        .range(start.as_str()..end.as_str())
        .map_err(storage)?
    {
        check_cancel(cancel)?;
        let (key, _) = found.map_err(storage)?;
        if !remove.contains(key.value()) {
            return Err(storage("unexpected secondary index entry"));
        }
    }
    for (key, row) in new_rows {
        for index in &new_schema.indexes {
            if !index.has_secondary_entries() {
                continue;
            }
            check_cancel(cancel)?;
            let Some(entry) = entry(table, index, new_schema, key, row)? else {
                continue;
            };
            size = size.saturating_add(entry.key.len());
            if !keys.insert(entry.key.clone()) {
                return Err(storage("duplicate secondary index entry"));
            }
            if entry.unique && !unique.insert(entry.prefix) {
                return Err(Error::duplicate_entry(entry.duplicate));
            }
            insert.push(entry.key);
            if size > MAX_SCAN || remove.len().saturating_add(insert.len()) >= 100_000 {
                return Err(Error::resource(
                    "secondary index reshape exceeds local-alpha budget",
                ));
            }
        }
    }
    let ivfflat =
        crate::ivfflat::prepare_reshape(tx, table, old_schema, new_schema, new_rows, cancel)?;
    Ok(Some(Changes {
        remove,
        insert,
        ivfflat,
    }))
}

/// Stage all new entries before changing the format, catalog, or an explicit transaction.
pub(crate) fn prepare_backfill(
    tx: &WriteTransaction,
    table: &str,
    schema: &Schema,
    index: &Index,
    rows: Vec<(String, Row)>,
    cancel: &AtomicBool,
) -> Result<Option<Changes>> {
    if !index.is_regular() {
        return Ok(None);
    }
    if version(tx)? >= VERSION {
        let entries = tx.open_table(ENTRIES).map_err(storage)?;
        let prefix = format!("{table}/{}/", index.name);
        let end = format!("{prefix}\x7f");
        if entries
            .range(prefix.as_str()..end.as_str())
            .map_err(storage)?
            .next()
            .is_some()
        {
            return Err(storage("unexpected existing index entries"));
        }
    }
    if index.shares_primary() {
        return Ok(None);
    }
    let mut insert = Vec::with_capacity(rows.len());
    let mut unique = HashSet::new();
    let mut size = 0usize;
    for (key, row) in rows {
        check_cancel(cancel)?;
        let Some(entry) = entry(table, index, schema, &key, &row)? else {
            continue;
        };
        size = size.saturating_add(entry.key.len());
        if size > MAX_SCAN || insert.len() >= 100_000 {
            return Err(Error::resource(
                "secondary index backfill exceeds local-alpha budget",
            ));
        }
        if entry.unique && !unique.insert(entry.prefix) {
            let value = entry
                .duplicate
                .rsplit_once(" for key ")
                .map_or(&entry.duplicate[..], |(v, _)| v);
            return Err(Error::duplicate_entry(format!(
                "{value} for key '__mo_index_idx_col'"
            )));
        }
        insert.push(entry.key);
    }
    Ok(Some(Changes {
        remove: HashSet::new(),
        insert,
        ivfflat: None,
    }))
}

/// Prepare a column-table statement using the owner's visible rows, including
/// private fragments. The native transaction owns both these entries and the
/// column publication, and its savepoints roll back both sides.
pub(crate) fn prepare_column(
    tx: &WriteTransaction,
    table: &str,
    schema: &Schema,
    old_rows: &std::collections::HashMap<String, Row>,
    changes: &[(String, Option<Vec<u8>>)],
    cancel: &AtomicBool,
) -> Result<Option<Changes>> {
    if !schema
        .indexes
        .iter()
        .any(|index| index.has_secondary_entries() || index.is_ivfflat())
        || changes.is_empty()
    {
        return Ok(None);
    }
    if version(tx)? < VERSION {
        return Err(storage("index definition predates its storage format"));
    }
    let regular = if schema.indexes.iter().any(Index::has_secondary_entries) {
        let entries = tx.open_table(ENTRIES).map_err(storage)?;
        match prepare_regular(&entries, table, schema, old_rows, changes, cancel)? {
            RegularPlan::None => None,
            RegularPlan::Inline(plan) => Some(plan),
            RegularPlan::WriteSet => {
                return Err(Error::resource(
                    "secondary index write exceeds local-alpha budget",
                ));
            }
        }
    } else {
        None
    };
    let ivfflat = prepare_column_ivfflat(tx, table, schema, old_rows, changes, cancel)?;
    match (regular, ivfflat) {
        (None, None) => Ok(None),
        (Some(mut changes), ivfflat) => {
            changes.ivfflat = ivfflat;
            Ok(Some(changes))
        }
        (None, Some(ivfflat)) => Ok(Some(Changes {
            remove: HashSet::new(),
            insert: Vec::new(),
            ivfflat: Some(ivfflat),
        })),
    }
}

fn prepare_column_ivfflat(
    tx: &WriteTransaction,
    table: &str,
    schema: &Schema,
    old_rows: &std::collections::HashMap<String, Row>,
    changes: &[(String, Option<Vec<u8>>)],
    cancel: &AtomicBool,
) -> Result<Option<crate::ivfflat::Changes>> {
    if schema.indexes.iter().any(Index::is_ivfflat) {
        let mut merged: std::collections::BTreeMap<String, (Option<Row>, Option<Row>)> = old_rows
            .iter()
            .map(|(key, row)| (key.clone(), (Some(row.clone()), None)))
            .collect();
        for (key, value) in changes {
            check_cancel(cancel)?;
            let new = value
                .as_ref()
                .map(|bytes| serde_json::from_slice::<Row>(bytes).map_err(storage))
                .transpose()?;
            merged.entry(key.clone()).or_default().1 = new;
        }
        let rows = merged
            .into_iter()
            .map(|(key, (old, new))| (key, old, new))
            .collect::<Vec<_>>();
        crate::ivfflat::prepare_write(tx, table, schema, &rows, cancel)
    } else {
        Ok(None)
    }
}

/// Apply DML inside the caller's isolated statement write set.
pub(crate) fn write_column(
    tx: &WriteTransaction,
    table: &str,
    schema: &Schema,
    old_rows: &std::collections::HashMap<String, Row>,
    changes: &[(String, Option<Vec<u8>>)],
    cancel: &AtomicBool,
) -> Result<()> {
    if !schema
        .indexes
        .iter()
        .any(|index| index.has_secondary_entries() || index.is_ivfflat())
        || changes.is_empty()
    {
        return Ok(());
    }
    if version(tx)? < VERSION {
        return Err(storage("index definition predates its storage format"));
    }
    let ivfflat = prepare_column_ivfflat(tx, table, schema, old_rows, changes, cancel)?;
    if schema.indexes.iter().any(Index::has_secondary_entries) {
        let mut entries = tx.open_table(ENTRIES).map_err(storage)?;
        write_regular(&mut entries, table, schema, old_rows, changes, cancel)?;
    }
    crate::ivfflat::apply(tx, ivfflat.as_ref())
}

/// Account for all batches in a restored table, not just the current batch.
pub(crate) fn charge_restore(
    changes: Option<&Changes>,
    bytes: &mut usize,
    entries: &mut usize,
) -> Result<()> {
    if let Some(changes) = changes {
        for key in &changes.insert {
            *bytes = bytes.saturating_add(key.len()).saturating_add(64);
            *entries = entries.saturating_add(1);
            if *bytes > MAX_SCAN || *entries > MAX_WRITE_ENTRIES {
                return Err(Error::resource(
                    "restore index write exceeds local-alpha budget",
                ));
            }
        }
    }
    Ok(())
}

enum RegularPlan {
    None,
    Inline(Changes),
    WriteSet,
}

fn prepare_regular(
    entries: &impl ReadableTable<&'static str, u8>,
    table: &str,
    schema: &Schema,
    old_rows: &std::collections::HashMap<String, Row>,
    changes: &[(String, Option<Vec<u8>>)],
    cancel: &AtomicBool,
) -> Result<RegularPlan> {
    if !schema.indexes.iter().any(Index::has_secondary_entries) || changes.is_empty() {
        return Ok(RegularPlan::None);
    }
    let mut remove = HashSet::new();
    let mut add = Vec::new();
    let mut size = 0usize;
    let mut count = 0usize;
    for (key, row) in old_rows {
        for index in schema.secondary_indexes() {
            check_cancel(cancel)?;
            count += 1;
            if count > MAX_WRITE_ENTRIES {
                return Ok(RegularPlan::WriteSet);
            }
            let Some(entry) = entry(table, index, schema, key, row)? else {
                continue;
            };
            size = size
                .saturating_add(entry.key.len())
                .saturating_add(entry.prefix.len())
                .saturating_add(entry.duplicate.len())
                .saturating_add(std::mem::size_of::<Entry>());
            if size > MAX_SCAN {
                return Ok(RegularPlan::WriteSet);
            }
            if entries.get(entry.key.as_str()).map_err(storage)?.is_none()
                || !remove.insert(entry.key)
            {
                return Err(storage("missing or duplicate secondary index entry"));
            }
        }
    }
    for (key, value) in changes {
        let Some(value) = value else { continue };
        let row: Row = serde_json::from_slice(value).map_err(storage)?;
        for index in schema.secondary_indexes() {
            check_cancel(cancel)?;
            count += 1;
            if count > MAX_WRITE_ENTRIES {
                return Ok(RegularPlan::WriteSet);
            }
            let Some(entry) = entry(table, index, schema, key, &row)? else {
                continue;
            };
            size = size
                .saturating_add(entry.key.len())
                .saturating_add(entry.prefix.len())
                .saturating_add(entry.duplicate.len())
                .saturating_add(std::mem::size_of::<Entry>());
            if size > MAX_SCAN {
                return Ok(RegularPlan::WriteSet);
            }
            add.push(entry);
        }
    }
    let mut keys = HashSet::new();
    let mut unique = HashSet::new();
    for entry in &add {
        check_cancel(cancel)?;
        if !keys.insert(entry.key.clone()) {
            return Err(storage("duplicate secondary index entry"));
        }
        if entry.unique {
            if !unique.insert(entry.prefix.clone()) {
                return Err(Error::duplicate_entry(&entry.duplicate));
            }
            let end = format!("{}\x7f", entry.prefix);
            for found in entries
                .range(entry.prefix.as_str()..end.as_str())
                .map_err(storage)?
            {
                let (key, _) = found.map_err(storage)?;
                if !remove.contains(key.value()) {
                    return Err(Error::duplicate_entry(&entry.duplicate));
                }
            }
        } else if entries.get(entry.key.as_str()).map_err(storage)?.is_some()
            && !remove.contains(&entry.key)
        {
            return Err(storage("unexpected secondary index entry"));
        }
    }
    Ok(RegularPlan::Inline(Changes {
        remove,
        insert: add.into_iter().map(|entry| entry.key).collect(),
        ivfflat: None,
    }))
}

/// Validate the exact sorted key set before retiring a table. Unlike a
/// count, this also detects missing entries paired with unexpected keys.
pub(crate) fn verify_whole_delete(
    tx: &WriteTransaction,
    view: &crate::storage::View<'_>,
    name: &str,
    schema: &Schema,
    cancel: &AtomicBool,
) -> Result<u64> {
    if version(tx)? < VERSION {
        return Err(storage("index definition predates its storage format"));
    }
    let table = view.key(name);
    let mut expected = Vec::new();
    let mut bytes = 0;
    let mut affected = 0;
    view.scan_rows(name, cancel, Default::default(), None, &mut |(key, row)| {
        check_cancel(cancel)?;
        for index in schema.secondary_indexes() {
            if let Some(item) = entry(&table, index, schema, &key, &row)? {
                charge_write_entry(&mut bytes, &item.key)?;
                expected.push(item.key);
            }
        }
        affected += 1;
        Ok(true)
    })?;
    expected.sort_unstable();
    let entries = tx.open_table(ENTRIES).map_err(storage)?;
    let low = format!("{table}/");
    let high = format!("{table}0");
    let mut actual = entries
        .range(low.as_str()..high.as_str())
        .map_err(storage)?;
    for key in expected {
        check_cancel(cancel)?;
        if actual
            .next()
            .transpose()
            .map_err(storage)?
            .is_none_or(|(k, v)| k.value() != key || v.value() != 1)
        {
            return Err(storage("missing or unexpected secondary index entry"));
        }
    }
    if actual.next().transpose().map_err(storage)?.is_some() {
        return Err(storage("unexpected secondary index entry"));
    }
    Ok(affected)
}

fn charge_write_entry(bytes: &mut usize, key: &str) -> Result<()> {
    *bytes = bytes.saturating_add(key.len()).saturating_add(64);
    if *bytes > crate::rocks::sql_writes::LIMIT {
        return Err(Error::resource(
            "secondary index write set exceeds transaction budget",
        ));
    }
    Ok(())
}

fn stage_entry(
    entries: &mut crate::kv::Table<'_, &'static str, u8>,
    entry: Entry,
    bytes: &mut usize,
) -> Result<()> {
    charge_write_entry(bytes, &entry.key)?;
    if entry.unique {
        let end = format!("{}\x7f", entry.prefix);
        if entries
            .range(entry.prefix.as_str()..end.as_str())
            .map_err(storage)?
            .next()
            .transpose()
            .map_err(storage)?
            .is_some()
        {
            return Err(Error::duplicate_entry(&entry.duplicate));
        }
    }
    if entries
        .insert(entry.key.as_str(), 1)
        .map_err(storage)?
        .is_some()
    {
        return Err(storage("unexpected secondary index entry"));
    }
    Ok(())
}

/// The series writer owns the entire transaction. Check each key against
/// earlier batches using the same private index as large DML statements.
pub(crate) fn stage_secondary_batch(
    tx: &WriteTransaction,
    table: &str,
    schema: &Schema,
    rows: &[Row],
    bytes: &mut usize,
    cancel: &AtomicBool,
) -> Result<()> {
    let mut entries = tx.open_table(ENTRIES).map_err(storage)?;
    for row in rows {
        check_cancel(cancel)?;
        let key = crate::storage::primary_row_key(table, schema, row)?;
        for index in schema.secondary_indexes() {
            let Some(item) = entry(table, index, schema, &key, row)? else {
                continue;
            };
            stage_entry(&mut entries, item, bytes)?;
        }
    }
    Ok(())
}

/// Large statements use the same private table as the uniqueness workspace.
/// The caller must roll back the statement if any delta fails.
pub(crate) fn write_regular(
    entries: &mut crate::kv::Table<'_, &'static str, u8>,
    table: &str,
    schema: &Schema,
    old_rows: &std::collections::HashMap<String, Row>,
    changes: &[(String, Option<Vec<u8>>)],
    cancel: &AtomicBool,
) -> Result<()> {
    let indexes = schema.secondary_indexes().count();
    if indexes == 0 || changes.is_empty() {
        return Ok(());
    }
    let inserted = changes.iter().filter(|(_, value)| value.is_some()).count();
    if old_rows
        .len()
        .saturating_add(inserted)
        .saturating_mul(indexes)
        <= MAX_WRITE_ENTRIES
    {
        match prepare_regular(entries, table, schema, old_rows, changes, cancel)? {
            RegularPlan::Inline(plan) => return apply_regular(entries, &plan),
            RegularPlan::None => return Ok(()),
            RegularPlan::WriteSet => (),
        }
    }
    // Bound retained transaction deltas separately from inline plan memory.
    // The staged overlay also charges its entries and undo records.
    let mut bytes = 0usize;
    // All old index values leave before any replacement is checked. This
    // permits unique-value exchanges and primary-key moves in one statement.
    for (row_key, row) in old_rows {
        for index in schema.secondary_indexes() {
            check_cancel(cancel)?;
            let Some(entry) = entry(table, index, schema, row_key, row)? else {
                continue;
            };
            charge_write_entry(&mut bytes, &entry.key)?;
            if entries
                .remove(entry.key.as_str())
                .map_err(storage)?
                .is_none()
            {
                return Err(storage("missing or duplicate secondary index entry"));
            }
        }
    }
    for (row_key, value) in changes {
        check_cancel(cancel)?;
        let Some(value) = value else { continue };
        let row: Row = serde_json::from_slice(value).map_err(storage)?;
        for index in schema.secondary_indexes() {
            check_cancel(cancel)?;
            let Some(entry) = entry(table, index, schema, row_key, &row)? else {
                continue;
            };
            stage_entry(entries, entry, &mut bytes)?;
        }
    }
    Ok(())
}

/// Validate the complete post-statement index set before mutating any table.
pub(crate) fn prepare(
    tx: &WriteTransaction,
    table: &str,
    schema: &Schema,
    changes: &[(String, Option<Vec<u8>>)],
    cancel: &AtomicBool,
) -> Result<Option<PreparedWrite>> {
    if !schema
        .indexes
        .iter()
        .any(|index| index.has_secondary_entries() || index.is_ivfflat())
        || changes.is_empty()
    {
        return Ok(None);
    }
    if version(tx)? < VERSION {
        return Err(storage("index definition predates its storage format"));
    }
    let rows = tx.open_table(ROWS).map_err(storage)?;
    let entries = tx.open_table(ENTRIES).map_err(storage)?;
    let mut remove = HashSet::new();
    let mut add = Vec::new();
    let mut size = 0usize;
    let track_ivfflat = schema.indexes.iter().any(Index::is_ivfflat);
    let mut ivfflat_rows = Vec::new();
    for (key, value) in changes {
        check_cancel(cancel)?;
        let old = rows
            .get(key.as_str())
            .map_err(storage)?
            .map(|v| serde_json::from_slice::<Row>(v.value()).map_err(storage))
            .transpose()?;
        let new = value
            .as_ref()
            .map(|v| serde_json::from_slice::<Row>(v).map_err(storage))
            .transpose()?;
        if track_ivfflat {
            ivfflat_rows.push((key.clone(), old.clone(), new.clone()));
        }
        for index in &schema.indexes {
            if !index.has_secondary_entries() {
                continue;
            }
            if let Some(row) = &old
                && let Some(entry) = entry(table, index, schema, key, row)?
            {
                size = size.saturating_add(entry.key.len());
                if entries.get(entry.key.as_str()).map_err(storage)?.is_none() {
                    return Err(storage("missing secondary index entry"));
                }
                remove.insert(entry.key);
            }
            if let Some(row) = &new
                && let Some(entry) = entry(table, index, schema, key, row)?
            {
                size = size.saturating_add(entry.key.len());
                add.push(entry);
            }
            if size > MAX_SCAN || add.len().saturating_add(remove.len()) > MAX_WRITE_ENTRIES {
                if schema
                    .indexes
                    .iter()
                    .any(|index| index.unique && index.has_secondary_entries())
                {
                    return Err(Error::resource(
                        "secondary index write exceeds local-alpha budget",
                    ));
                }
                drop(entries);
                drop(rows);
                validate_batched(tx, table, schema, changes, cancel)?;
                let ivfflat =
                    crate::ivfflat::prepare_write(tx, table, schema, &ivfflat_rows, cancel)?;
                return Ok(Some(PreparedWrite {
                    kind: PreparedWriteKind::Batched {
                        table: table.to_owned(),
                        schema: schema.clone(),
                    },
                    ivfflat,
                }));
            }
        }
    }
    let mut new_keys = HashSet::new();
    let mut unique = HashSet::new();
    for entry in &add {
        check_cancel(cancel)?;
        if !new_keys.insert(entry.key.clone()) {
            return Err(storage("duplicate secondary index entry"));
        }
        if entry.unique {
            if !unique.insert(entry.prefix.clone()) {
                return Err(Error::duplicate_entry(&entry.duplicate));
            }
            let end = format!("{}\x7f", entry.prefix);
            for found in entries
                .range(entry.prefix.as_str()..end.as_str())
                .map_err(storage)?
            {
                check_cancel(cancel)?;
                let (key, _) = found.map_err(storage)?;
                if !remove.contains(key.value()) {
                    return Err(Error::duplicate_entry(&entry.duplicate));
                }
            }
        } else if entries.get(entry.key.as_str()).map_err(storage)?.is_some()
            && !remove.contains(&entry.key)
        {
            return Err(storage("unexpected secondary index entry"));
        }
    }
    let ivfflat = crate::ivfflat::prepare_write(tx, table, schema, &ivfflat_rows, cancel)?;
    Ok(Some(PreparedWrite {
        kind: PreparedWriteKind::Inline(Changes {
            remove,
            insert: add.into_iter().map(|e| e.key).collect(),
            ivfflat: None,
        }),
        ivfflat,
    }))
}

fn validate_batched(
    tx: &WriteTransaction,
    table: &str,
    schema: &Schema,
    changes: &[(String, Option<Vec<u8>>)],
    cancel: &AtomicBool,
) -> Result<()> {
    let rows = tx.open_table(ROWS).map_err(storage)?;
    let entries = tx.open_table(ENTRIES).map_err(storage)?;
    for (key, value) in changes {
        check_cancel(cancel)?;
        let old = rows
            .get(key.as_str())
            .map_err(storage)?
            .map(|v| serde_json::from_slice::<Row>(v.value()).map_err(storage))
            .transpose()?;
        let new = value
            .as_ref()
            .map(|v| serde_json::from_slice::<Row>(v).map_err(storage))
            .transpose()?;
        for index in &schema.indexes {
            if !index.has_secondary_entries() {
                continue;
            }
            check_cancel(cancel)?;
            let old_entry = old
                .as_ref()
                .map(|row| entry(table, index, schema, key, row))
                .transpose()?
                .flatten();
            if let Some(old_entry) = &old_entry
                && entries
                    .get(old_entry.key.as_str())
                    .map_err(storage)?
                    .is_none()
            {
                return Err(storage("missing secondary index entry"));
            }
            if let Some(row) = &new {
                let Some(new_entry) = entry(table, index, schema, key, row)? else {
                    continue;
                };
                if entries
                    .get(new_entry.key.as_str())
                    .map_err(storage)?
                    .is_some()
                    && !old_entry
                        .as_ref()
                        .is_some_and(|old| old.key == new_entry.key)
                {
                    return Err(storage("unexpected secondary index entry"));
                }
            }
        }
    }
    Ok(())
}

fn apply_batched(
    tx: &WriteTransaction,
    table: &str,
    schema: &Schema,
    changes: &[(String, Option<Vec<u8>>)],
) -> Result<()> {
    // The caller has validated every delta. Old rows remain available until all
    // index batches are applied, so semantic errors cannot leave a partial statement.
    let rows = tx.open_table(ROWS).map_err(storage)?;
    let mut entries = tx.open_table(ENTRIES).map_err(storage)?;
    for index in &schema.indexes {
        if !index.has_secondary_entries() {
            continue;
        }
        for chunk in changes.chunks(WRITE_BATCH_ROWS) {
            let mut remove = Vec::new();
            let mut insert = Vec::new();
            for (key, value) in chunk {
                let old = rows
                    .get(key.as_str())
                    .map_err(storage)?
                    .map(|v| serde_json::from_slice::<Row>(v.value()).map_err(storage))
                    .transpose()?;
                if let Some(row) = &old
                    && let Some(old_entry) = entry(table, index, schema, key, row)?
                {
                    remove.push(old_entry.key);
                }
                if let Some(value) = value {
                    let new = serde_json::from_slice::<Row>(value).map_err(storage)?;
                    if let Some(new_entry) = entry(table, index, schema, key, &new)? {
                        insert.push(new_entry.key);
                    }
                }
            }
            for key in remove {
                entries.remove(key.as_str()).map_err(storage)?;
            }
            for key in insert {
                entries.insert(key.as_str(), 1).map_err(storage)?;
            }
        }
    }
    Ok(())
}

fn apply_changes(tx: &WriteTransaction, changes: &Changes) -> Result<()> {
    let mut entries = tx.open_table(ENTRIES).map_err(storage)?;
    apply_regular(&mut entries, changes)
}

pub(crate) fn apply_regular(
    entries: &mut crate::kv::Table<'_, &'static str, u8>,
    changes: &Changes,
) -> Result<()> {
    for key in &changes.remove {
        entries.remove(key.as_str()).map_err(storage)?;
    }
    for key in &changes.insert {
        entries.insert(key.as_str(), 1).map_err(storage)?;
    }
    Ok(())
}

pub(crate) fn validate_regular_format(version: u64, schema: &Schema) -> Result<()> {
    if schema.indexes.iter().any(|index| index.is_regular()) && version < VERSION {
        return Err(storage("index definition predates its storage format"));
    }
    Ok(())
}

pub(crate) fn apply_prepared(
    tx: &WriteTransaction,
    prepared: Option<&PreparedWrite>,
    changes: &[(String, Option<Vec<u8>>)],
) -> Result<()> {
    let Some(prepared) = prepared else {
        return Ok(());
    };
    match &prepared.kind {
        PreparedWriteKind::Inline(changes) => apply_changes(tx, changes)?,
        PreparedWriteKind::Batched { table, schema } => {
            apply_batched(tx, table, schema, changes)?;
        }
    }
    crate::ivfflat::apply(tx, prepared.ivfflat.as_ref())
}

pub(crate) fn apply(tx: &WriteTransaction, changes: Option<Changes>) -> Result<()> {
    if let Some(changes) = changes {
        apply_changes(tx, &changes)?;
        crate::ivfflat::apply(tx, changes.ivfflat.as_ref())?;
    }
    Ok(())
}

/// Copy regular index entries without rebuilding them through bounded DML batches.
pub(crate) fn clone(
    (source_view, source, source_schema): (&crate::storage::View<'_>, &str, &Schema),
    tx: &WriteTransaction,
    target_view: &crate::storage::View<'_>,
    target: &str,
    target_schema: &Schema,
    cancel: &AtomicBool,
) -> Result<()> {
    if let Some(temporary) = source_view.temporary(source)? {
        return clone(
            (&temporary, source, source_schema),
            tx,
            target_view,
            target,
            target_schema,
            cancel,
        );
    }
    fn batch(
        table: &impl ReadableTable<&'static str, u8>,
        start: &str,
        end: &str,
        cancel: &AtomicBool,
    ) -> Result<Vec<(String, u8)>> {
        let mut entries = Vec::new();
        let mut bytes = 0usize;
        for entry in table
            .range(start..end)
            .map_err(storage)?
            .take(crate::storage::CLONE_BATCH_ROWS)
        {
            check_cancel(cancel)?;
            let (key, value) = entry.map_err(storage)?;
            bytes = bytes.saturating_add(key.value().len() + 1);
            entries.push((key.value().to_owned(), value.value()));
            if bytes >= crate::storage::CLONE_BATCH_BYTES {
                break;
            }
        }
        Ok(entries)
    }

    for source_index in source_schema.secondary_indexes() {
        let target_index = target_schema
            .indexes
            .iter()
            .find(|index| index.name == source_index.name)
            .filter(|index| {
                index.has_secondary_entries()
                    && index.algorithm == source_index.algorithm
                    && index.unique == source_index.unique
                    && index.columns == source_index.columns
            })
            .ok_or_else(|| storage("clone target secondary index mismatch"))?;
        let source_prefix = format!("{}/{}/", source_view.read_key(source)?, source_index.name);
        let target_prefix = format!("{}/{}/", target_view.key(target), target_index.name);
        let end = format!("{source_prefix}\x7f");
        let mut start = source_prefix.clone();
        loop {
            let batch = match source_view {
                crate::storage::View::Read(source, _, _) => batch(
                    &source.open_table(ENTRIES).map_err(storage)?,
                    &start,
                    &end,
                    cancel,
                )?,
                crate::storage::View::Write(source, _, _) => batch(
                    &source.open_table(ENTRIES).map_err(storage)?,
                    &start,
                    &end,
                    cancel,
                )?,
            };
            let Some(last) = batch.last().map(|(key, _)| key.clone()) else {
                break;
            };
            let mut entries = tx.open_table(ENTRIES).map_err(storage)?;
            for (key, value) in batch {
                check_cancel(cancel)?;
                let suffix = key
                    .strip_prefix(&source_prefix)
                    .filter(|suffix| !suffix.is_empty())
                    .ok_or_else(|| storage("invalid clone source index key"))?;
                entries
                    .insert(format!("{target_prefix}{suffix}").as_str(), value)
                    .map_err(storage)?;
            }
            start = format!("{last}\0");
        }
    }
    Ok(())
}

/// Remove one object range inside the caller's transaction.
pub(crate) fn cleanup_range(tx: &WriteTransaction, start: &str, end: &str) -> Result<()> {
    cleanup_range_impl(tx, start, end, false)
}

pub(crate) fn cleanup_range_preserving_ivfflat_centroids(
    tx: &WriteTransaction,
    start: &str,
    end: &str,
) -> Result<()> {
    cleanup_range_impl(tx, start, end, true)
}

fn cleanup_range_impl(
    tx: &WriteTransaction,
    start: &str,
    end: &str,
    preserve_ivfflat_centroids: bool,
) -> Result<()> {
    if version(tx)? < VERSION {
        return Ok(());
    }
    tx.open_table(ENTRIES)
        .map_err(storage)?
        .retain_in(start..end, |_, _| false)
        .map_err(storage)?;
    crate::ivfflat::cleanup_range(tx, start, end, preserve_ivfflat_centroids)?;
    crate::fulltext::postings::cleanup_range(tx, start, end)
}

pub(crate) fn cleanup_index(tx: &WriteTransaction, table: &str, index: &Index) -> Result<()> {
    if index.is_fulltext() {
        return crate::fulltext::postings::cleanup_index(tx, table, index);
    }
    if index.is_ivfflat() {
        return crate::ivfflat::cleanup_index(tx, table, index);
    }
    if version(tx)? < VERSION {
        return Err(storage("index definition predates its storage format"));
    }
    let start = format!("{table}/{}/", index.name);
    let end = format!("{start}\x7f");
    cleanup_range(tx, &start, &end)
}

pub(crate) fn remove_tenant(tx: &WriteTransaction, tenant: u64, cancel: &AtomicBool) -> Result<()> {
    if version(tx)? < VERSION {
        return Ok(());
    }
    let start = crate::storage::tenant_key(tenant, "");
    let end = format!("\x01{tenant:016x}0");
    tx.open_table(ENTRIES)
        .map_err(storage)?
        .retain_in(start.as_str()..end.as_str(), |_, _| {
            cancel.load(Ordering::Acquire)
        })
        .map_err(storage)?;
    check_cancel(cancel)?;
    crate::ivfflat::remove_tenant(tx, &start, &end)?;
    crate::fulltext::postings::cleanup_range(tx, &start, &end)
}
