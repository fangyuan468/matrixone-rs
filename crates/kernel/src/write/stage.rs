use super::prepare::{duplicate_primary, primary_row_key};
#[cfg(test)]
use super::state::{CANCEL_AFTER_GENERATION_STAGE, CANCEL_AFTER_ROWS};
use crate::context::EvalContext;
use crate::kv::WriteTransaction;
use crate::storage::CATALOG;
use crate::storage::View;
use crate::storage::column_sort_key_for_row;
use crate::types::*;
use sqlparser::ast::*;
use std::collections::BTreeMap;
use std::collections::HashMap;
use std::collections::HashSet;
use std::ops::RangeInclusive;
use std::sync::atomic::AtomicBool;

pub(crate) fn dml_rows(
    view: &View<'_>,
    name: &str,
    schema: &Schema,
    selection: Option<&Expr>,
    context: EvalContext<'_>,
    cancel: &AtomicBool,
) -> Result<Vec<(String, Row)>> {
    if view.column_table(name)?.is_some()
        && let Some((index, values)) = crate::expr::secondary_lookup(selection, schema, context)
    {
        let keys = crate::storage::lookup(view, name, schema, &index, &values, cancel)?;
        let mut rows = Vec::new();
        view.for_each_row_by_key(name, keys, cancel, &mut |row| {
            rows.push(row);
            Ok(true)
        })?;
        return Ok(rows);
    }
    view.rows(
        name,
        cancel,
        crate::expr::primary_key(selection, schema, context),
    )
}

/// A statement-local projection of the latest private integer keys.
struct PrivateKey {
    rank: u64,
    id: u64,
    expected: Option<u64>,
    live: bool,
}

struct PrivateIntegerKeys(Vec<PrivateKey>);

impl PrivateIntegerKeys {
    fn find(&self, key: &[u8]) -> crate::types::Result<Option<(u64, Option<u64>, bool)>> {
        let rank = crate::storage::column_format::integer_sort_rank(key)
            .ok_or_else(|| crate::types::storage("invalid integer lookup key"))?;
        let at = self.0.partition_point(|row| row.rank < rank);
        Ok(self
            .0
            .get(at)
            .filter(|r| r.rank == rank)
            .map(|r| (r.id, r.expected, r.live)))
    }
}

/// A point probe may decode an entire spilled fragment twice. For a
/// batch, scan the same private versions once before changing any rows.
fn private_integer_keys(
    tx: &WriteTransaction,
    scope: (u64, u64, u64),
    probes: usize,
    cancel: &AtomicBool,
) -> crate::types::Result<Option<PrivateIntegerKeys>> {
    let Some((fragments, count)) = tx.private_fragment_shape() else {
        return Ok(None);
    };
    if probes <= fragments {
        return Ok(None);
    }
    if count > MAX_SCAN / std::mem::size_of::<PrivateKey>() {
        return Ok(None);
    }
    let mut keys = Vec::new();
    if keys.try_reserve_exact(count).is_err() {
        return Ok(None);
    }
    let result = tx.scan_private_column_entries(cancel, |tenant, table, index, row| {
        if (tenant, table, index) == scope {
            if keys.len() >= count {
                return Err(storage("invalid private mutation count"));
            }
            let rank = crate::storage::column_format::integer_sort_rank(&row.sort_key)
                .ok_or_else(|| storage("invalid private integer key"))?;
            keys.push(PrivateKey {
                rank,
                id: row.row_id,
                expected: row.expected,
                live: row.row.is_some(),
            });
        }
        Ok(true)
    });
    if let Err(err) = result {
        if err
            .get_ref()
            .is_some_and(|e| e.is::<crate::types::GenerationBudgetExceeded>())
        {
            return Ok(None);
        }
        return Err(crate::rocks::scan_read_error(err));
    }
    // A deletion followed by reuse of the same key must return the live row.
    keys.sort_unstable_by_key(|row| (row.rank, !row.live));
    if keys
        .windows(2)
        .any(|pair| pair[0].rank == pair[1].rank && pair[1].live)
    {
        return Err(storage("duplicate live private primary key"));
    }
    Ok(Some(PrivateIntegerKeys(keys)))
}

#[allow(clippy::too_many_arguments)]
pub(super) fn stage_column_table_write(
    tx: &WriteTransaction,
    view: &View<'_>,
    tenant: u64,
    name: &str,
    schema: &Schema,
    column_original: &HashMap<String, Row>,
    changes: &[(String, Option<Vec<u8>>)],
    fresh_hidden_ids: Option<&RangeInclusive<u64>>,
    cancel: &AtomicBool,
) -> Result<u64> {
    if changes.is_empty() {
        return Ok(0);
    }
    for (key, value) in changes {
        check_cancel(cancel)?;
        let old = match column_original.get(key) {
            Some(row) => Some(serde_json::to_vec(row).map_err(storage)?),
            None => None,
        };
        tx.history_write(
            crate::rocks::history::ROW_PREFIX,
            key.as_bytes(),
            old.as_deref(),
            value.as_deref(),
        )
        .map_err(storage)?;
    }
    let table_key = view.key(name);
    let table = schema.id.ok_or_else(|| storage("missing table identity"))?;
    let index = crate::storage::column_primary_index(schema)?;
    let primary_kinds = schema
        .primary
        .iter()
        .map(|&i| schema.fields[i].kind.clone())
        .collect::<Vec<_>>();
    let snapshot = tx.column_read_snapshot();
    let private_new = view.private_new_column_table(name, tenant, schema)?;
    let read = if private_new {
        None
    } else {
        Some(crate::storage::column_mvcc::ReadView::borrow_snapshot(snapshot).map_err(storage)?)
    };
    let mut primary = read
        .as_ref()
        .map(crate::storage::column_layout::PrimaryLookup::new);
    let mut lookup = |key: &[u8]| -> Result<Option<(u64, u64)>> {
        match &mut primary {
            Some(primary) => primary
                .lookup(tenant, table, index, key, 100_000, MAX_SCAN)
                .map_err(storage),
            None => Ok(None),
        }
    };
    let sort_key_for = |row_key: &str, row: &Row| {
        column_sort_key_for_row(&table_key, schema, &primary_kinds, row_key, row)
    };

    let mut changes_map: BTreeMap<&str, Option<&Vec<u8>>> = BTreeMap::new();
    for (key, value) in changes {
        check_cancel(cancel)?;
        changes_map.insert(key.as_str(), value.as_ref());
    }

    // IDs in the append prefix are fresh and strictly increasing. Resolve
    // all requested hidden keys during one validated pass over the fragments.
    let appended = if schema.primary.is_empty()
        && column_original.len() > 1
        && column_original.len() <= MAX_SCAN / std::mem::size_of::<(u64, bool)>()
        && tx.column_appends_only()
    {
        let mut ids = Vec::with_capacity(column_original.len());
        for key in column_original.keys() {
            check_cancel(cancel)?;
            ids.push((
                crate::storage::column_hidden_row_id(&table_key, key)?,
                false,
            ));
        }
        ids.sort_unstable();
        tx.scan_private_column_rows(cancel, |t, relation, row| {
            if (t, relation) == (tenant, table)
                && let Ok(at) = ids.binary_search_by_key(&row.row_id, |item| item.0)
            {
                if row.expected.is_some()
                    || row.row.is_none()
                    || crate::storage::column_format::decode_hidden_key(&row.sort_key)
                        != Some(row.row_id)
                {
                    return Err(storage("invalid private hidden row identity"));
                }
                ids[at].1 = true;
            }
            Ok(true)
        })?;
        Some(ids)
    } else {
        None
    };

    let private_keys = if matches!(primary_kinds.as_slice(),[kind] if kind.is_integer()) {
        private_integer_keys(tx, (tenant, table, index), changes_map.len(), cancel)?
    } else {
        None
    };
    let private_row = |sort_key: &[u8]| {
        if let Some(keys) = &private_keys {
            keys.find(sort_key)
        } else {
            Ok(tx
                .column_row_by_key(tenant, table, index, sort_key)
                .map_err(storage)?
                .map(|r| (r.row_id, r.expected, r.row.is_some())))
        }
    };

    let mut existing_mutations = Vec::with_capacity(column_original.len());
    for (key, old) in column_original {
        check_cancel(cancel)?;
        let sort_key = sort_key_for(key, old)?;
        let pending = if let Some(ids) = &appended {
            let id = crate::storage::column_hidden_row_id(&table_key, key)?;
            let at = ids
                .binary_search_by_key(&id, |item| item.0)
                .map_err(|_| storage("missing hidden write source"))?;
            ids[at].1.then_some((id, None))
        } else {
            private_row(&sort_key)?.and_then(|(id, expected, live)| live.then_some((id, expected)))
        };
        let (row_id, expected) = if let Some(identity) = pending {
            identity
        } else {
            let (row_id, seq) = lookup(&sort_key)?
                .ok_or_else(|| storage("column write source missing from index"))?;
            (row_id, Some(seq))
        };
        let new_row = changes_map
            .get(key.as_str())
            .copied()
            .flatten()
            .map(|bytes| serde_json::from_slice::<Row>(bytes).map_err(storage))
            .transpose()?;
        existing_mutations.push(crate::storage::column_layout::RowMutation {
            row_id,
            expected,
            sort_key,
            row: new_row,
        });
    }

    let mut inserts = Vec::new();
    let mut target_keys = HashSet::new();
    for (&row_key, &value) in &changes_map {
        check_cancel(cancel)?;
        if column_original.contains_key(row_key) {
            continue;
        }
        let Some(bytes) = value else {
            continue;
        };
        let row: Row = serde_json::from_slice(bytes).map_err(storage)?;
        let hidden_id = if schema.primary.is_empty() {
            Some(crate::storage::column_hidden_row_id(&table_key, row_key)?)
        } else {
            None
        };
        let sort_key = if let Some(id) = hidden_id {
            crate::storage::column_format::sort_key_field(&Kind::Uint64, &Cell::UInt(id))?
        } else {
            sort_key_for(row_key, &row)?
        };
        // The durable allocator has already excluded every earlier row identity.
        if !hidden_id.is_some_and(|id| fresh_hidden_ids.is_some_and(|ids| ids.contains(&id))) {
            let pending = private_row(&sort_key)?;
            if !target_keys.insert(sort_key.clone())
                || if let Some((_, _, live)) = pending {
                    live
                } else {
                    lookup(&sort_key)?.is_some()
                }
            {
                return Err(duplicate_primary(schema, &row)?);
            }
        }
        inserts.push((sort_key, row, hidden_id));
    }

    let posting_changes = crate::fulltext::postings::prepare_column(
        tx,
        &table_key,
        schema,
        column_original,
        changes,
        cancel,
    )?;
    crate::indexes::write_column(tx, &table_key, schema, column_original, changes, cancel)?;
    crate::fulltext::postings::apply(tx, posting_changes.as_ref())?;
    #[cfg(test)]
    if posting_changes.is_some() {
        crate::ownership::checkpoint("fulltext_postings_written")?;
    }

    for mutation in existing_mutations {
        check_cancel(cancel)?;
        tx.stage_column_row(tenant, table, index, mutation)
            .map_err(|error| Error::resource(&format!("column write set: {error}")))?;
    }
    let new_count = inserts.iter().filter(|(_, _, id)| id.is_none()).count() as u64;
    let mut ids = if new_count > 0 {
        Some(crate::object_ids::reserve_column_ids_in(
            tx,
            crate::object_ids::ColumnIdKind::Row,
            new_count,
        )?)
    } else {
        None
    }
    .into_iter()
    .flatten();
    for (sort_key, row, reserved) in inserts {
        check_cancel(cancel)?;
        let row_id = reserved
            .or_else(|| ids.next())
            .ok_or_else(|| storage("missing row identity"))?;
        stage_column_insert(tx, tenant, table, index, row_id, sort_key, row)?;
    }
    #[cfg(test)]
    {
        crate::ownership::checkpoint("index_rows_written")?;
        crate::ownership::checkpoint("index_entries_written")?;
        CANCEL_AFTER_ROWS.with(|armed| {
            if armed.replace(false) {
                cancel.store(true, std::sync::atomic::Ordering::Release);
            }
        });
        // In-transaction column LOAD does not publish a row-store generation.
        // The same injection point is the staged column write.
        CANCEL_AFTER_GENERATION_STAGE.with(|armed| {
            if armed.replace(false) {
                cancel.store(true, std::sync::atomic::Ordering::Release);
            }
        });
        check_cancel(cancel)?;
    }
    Ok(changes_map.len() as u64)
}

pub(super) fn stage_column_insert(
    tx: &WriteTransaction,
    tenant: u64,
    table: u64,
    index: u64,
    row_id: u64,
    sort_key: Vec<u8>,
    row: Row,
) -> Result<()> {
    tx.stage_column_row(
        tenant,
        table,
        index,
        crate::storage::column_layout::RowMutation {
            row_id,
            expected: None,
            sort_key,
            row: Some(row),
        },
    )
    .map_err(|error| Error::resource(&format!("column write set: {error}")))
}

#[allow(clippy::type_complexity)]
pub(super) fn staged_replace(
    view: &View<'_>,
    name: &str,
    schema: &Schema,
    rows: Vec<Row>,
    context: EvalContext<'_>,
    cancel: &AtomicBool,
) -> Result<(Vec<(String, Option<Vec<u8>>)>, HashMap<String, Row>, u64)> {
    if schema.primary.is_empty() || schema.indexes.iter().any(|index| !index.is_regular()) {
        return Err(Error::unsupported(
            "REPLACE requires a native write transaction",
        ));
    }
    let table = view.key(name);
    let unique_prefixes = |row: &Row| -> Result<Vec<String>> {
        schema
            .indexes
            .iter()
            .filter(|index| index.unique && index.has_secondary_entries())
            .filter_map(
                |index| match crate::indexes::unique_key(&table, index, schema, row) {
                    Ok(Some(key)) => Some(Ok(key.prefix)),
                    Ok(None) => None,
                    Err(error) => Some(Err(error)),
                },
            )
            .collect()
    };
    // ponytail: REPLACE scans the bounded visible table; use indexed conflict probes if this becomes a throughput bottleneck.
    let mut current = BTreeMap::new();
    let mut unique = HashMap::new();
    for (key, row) in dml_rows(view, name, schema, None, context, cancel)? {
        for prefix in unique_prefixes(&row)? {
            unique.insert(prefix, key.clone());
        }
        current.insert(key, row);
    }
    let mut changed = HashSet::new();
    let mut originals = HashMap::new();
    let mut inserted = HashSet::new();
    let mut affected = 0u64;
    for row in rows {
        check_cancel(cancel)?;
        let key = primary_row_key(&table, schema, &row)?;
        let prefixes = unique_prefixes(&row)?;
        let mut conflicts = HashSet::new();
        if current.contains_key(&key) {
            conflicts.insert(key.clone());
        }
        for prefix in &prefixes {
            if let Some(key) = unique.get(prefix) {
                conflicts.insert(key.clone());
            }
        }
        for conflict in conflicts {
            let old = current
                .remove(&conflict)
                .ok_or_else(|| storage("missing REPLACE conflict row"))?;
            for prefix in unique_prefixes(&old)? {
                unique.remove(&prefix);
            }
            if !inserted.contains(&conflict) {
                originals.insert(conflict.clone(), old);
            }
            changed.insert(conflict);
            affected = affected.saturating_add(1);
        }
        for prefix in prefixes {
            unique.insert(prefix, key.clone());
        }
        inserted.insert(key.clone());
        changed.insert(key.clone());
        current.insert(key, row);
        affected = affected.saturating_add(1);
    }
    let mut changes = Vec::with_capacity(changed.len());
    for key in changed {
        let value = current
            .get(&key)
            .map(serde_json::to_vec)
            .transpose()
            .map_err(storage)?;
        changes.push((key, value));
    }
    Ok((changes, originals, affected))
}

pub(super) fn replace_column_table(
    tx: &WriteTransaction,
    view: &View<'_>,
    name: &str,
    tenant: u64,
    schema: &mut Schema,
    old: u64,
    private: Option<u64>,
) -> Result<()> {
    schema.id = None;
    schema.primary_id = None;
    let database = name
        .split_once('.')
        .ok_or_else(|| storage("invalid relation name"))?
        .0;
    crate::object_ids::initialize_schema(tx, &view.key(database), schema)?;
    let column_schema = crate::storage::column_catalog::SchemaVersion::new(
        1,
        schema.fields.clone(),
        schema.indexes.clone(),
    )
    .map_err(storage)?;
    let id = schema.id.ok_or_else(|| storage("missing table identity"))?;
    crate::storage::column_catalog::create(tx, tenant, id, &column_schema).map_err(storage)?;
    crate::storage::column_catalog::activate_new_table(tx, tenant, id).map_err(storage)?;
    if let Some(previous) = private {
        tx.drop_new_column_table(tenant, previous)
            .map_err(storage)?;
    } else {
        tx.retire_column_table(tenant, old).map_err(storage)?;
    }
    tx.record_new_column_table(tenant, id);
    let data = serde_json::to_vec(schema).map_err(storage)?;
    tx.open_table(CATALOG)
        .map_err(storage)?
        .insert(view.key(name).as_str(), data.as_slice())
        .map_err(storage)?;
    Ok(())
}
