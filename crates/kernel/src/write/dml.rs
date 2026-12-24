use super::assignment::{apply_on_update, coerce_in_session, projected_assignment};
use super::guard::protect_system_table;
use super::input::{DmlTarget, MaterializedDelete, MaterializedUpdate, UpdateTarget};
#[cfg(test)]
use super::insert::record_insert_workspace;
use super::insert::{dml_schema, insert_row_key_scratch};
use super::prepare::{duplicate_primary, primary_row_key};
use super::referential::{ReferentialOperation, ReferentialRoot, apply_referential_writes};
use super::stage::replace_column_table;
#[cfg(test)]
use super::state::CANCEL_AFTER_ROWS;
use crate::context::EvalContext;
use crate::kv::WriteTransaction;
use crate::rocks::sql_writes::Charge;
use crate::sql::Command;
use crate::storage::View;
use crate::storage::column_sort_key_for_row;
use crate::types::*;
use std::collections::BTreeMap;
use std::collections::HashMap;
use std::collections::HashSet;
use std::sync::atomic::AtomicBool;

pub(super) fn execute_joined_delete(
    input: MaterializedDelete,
    tx: &WriteTransaction,
    view: &View<'_>,
    cancel: &AtomicBool,
) -> Result<Reply> {
    let mut roots = BTreeMap::new();
    for target in input.targets {
        protect_system_table(view, &target.name)?;
        let prefix = format!("{}/", view.key(&target.name));
        let column = view.column_table(&target.name)?.is_some();
        let (root, keys) = roots.entry(target.name.clone()).or_insert_with(|| {
            (
                ReferentialRoot {
                    name: target.name.clone(),
                    schema: target.schema.clone(),
                    changes: Vec::new(),
                    operation: ReferentialOperation::Delete,
                    fresh_hidden_ids: None,
                    lineage: HashMap::new(),
                    column_original: HashMap::new(),
                },
                HashSet::new(),
            )
        });
        for row in &input.rows {
            check_cancel(cancel)?;
            let Some((key, original)) = target.project(row, &input.output, &prefix)? else {
                continue;
            };
            if keys.insert(key) {
                root.changes.push((key.to_owned(), None));
                if column {
                    root.column_original
                        .insert(key.to_owned(), original.to_vec());
                }
            }
        }
    }
    let roots = roots.into_values().map(|(root, _)| root).collect();
    Ok(Reply {
        affected: apply_referential_writes(tx, view, roots, cancel)?,
        ..Default::default()
    })
}

pub(super) fn execute_multi_update(
    update: MaterializedUpdate,
    tx: &WriteTransaction,
    context: EvalContext<'_>,
    cancel: &AtomicBool,
    sequences: &crate::sequences::Sequences,
) -> Result<Reply> {
    let MaterializedUpdate {
        targets,
        output,
        rows,
    } = update;
    let view = View::Write(tx, context.tenant, None);
    let mut roots = Vec::with_capacity(targets.len());
    let mut affected = 0u64;
    let mut changed_bytes = 0usize;
    for UpdateTarget {
        row: target,
        assignments,
    } in targets
    {
        protect_system_table(&view, &target.name)?;
        let table_key = view.key(&target.name);
        let prefix = format!("{table_key}/");
        let width = target.schema.fields.len();
        let auto_columns = assignments
            .iter()
            .filter(|assignment| target.schema.fields[assignment.column].auto_increment)
            .map(|assignment| assignment.column)
            .collect::<HashSet<_>>();
        let mut sequence_values = HashMap::new();
        let mut matched = HashSet::new();
        let mut old_keys = HashSet::new();
        let mut staged: Vec<(String, Vec<u8>, Row)> = Vec::new();
        for row in &rows {
            check_cancel(cancel)?;
            let Some((old_key, old)) = target.project(row, &output, &prefix)? else {
                continue;
            };
            if !matched.insert(old_key) {
                continue;
            }
            affected = affected.saturating_add(1);
            let mut new = old.to_vec();
            for assignment in &assignments {
                let input = &output.fields[assignment.position].kind;
                new[assignment.column] = coerce_in_session(
                    projected_assignment(
                        &assignment.expression,
                        &row[assignment.position],
                        input,
                        &target.schema.fields[assignment.column],
                        context,
                    )?,
                    &target.schema.fields[assignment.column],
                    context,
                )?;
            }
            apply_on_update(
                &mut new,
                &target.schema,
                |index| {
                    assignments
                        .iter()
                        .any(|assignment| assignment.column == index)
                },
                context,
            )?;
            if !auto_columns.is_empty() {
                crate::sequences::Sequences::record_update(
                    &target.schema,
                    &new,
                    &auto_columns,
                    &mut sequence_values,
                )?;
            }
            if new == old {
                continue;
            }
            let bytes = serde_json::to_vec(&new).map_err(storage)?;
            changed_bytes = changed_bytes.saturating_add(bytes.len());
            if changed_bytes > MAX_SCAN {
                return Err(Error::resource("write set exceeds 16 MiB"));
            }
            old_keys.insert(old_key.to_owned());
            staged.push((old_key.to_owned(), bytes, new));
        }
        sequences.advance_update(&target.schema, &sequence_values)?;
        let column = view.column_table(&target.name)?.is_some();
        let mut column_original = HashMap::new();
        let mut new_keys = HashSet::new();
        let mut lineage = HashMap::new();
        let mut replacements = BTreeMap::new();
        for key in &old_keys {
            replacements.insert(key.clone(), None);
        }
        if column {
            for (old_key, row) in staged.iter().filter_map(|(k, _, _)| {
                rows.iter().find_map(|r| {
                    let row_key = match &r[target.key] {
                        Cell::Text(key) if key == k => Some(key),
                        _ => None,
                    }?;
                    Some((
                        row_key.clone(),
                        r[target.start..target.start + width].to_vec(),
                    ))
                })
            }) {
                column_original.insert(old_key, row);
            }
        }
        for (old_key, bytes, new) in staged {
            check_cancel(cancel)?;
            let new_key = if target.schema.primary.is_empty() {
                old_key.clone()
            } else {
                primary_row_key(&table_key, &target.schema, &new)?
            };
            if !new_keys.insert(new_key.clone()) {
                return Err(duplicate_primary(&target.schema, &new)?);
            }
            lineage.insert(old_key, new_key.clone());
            replacements.insert(new_key, Some(bytes));
        }
        roots.push(ReferentialRoot {
            name: target.name,
            schema: target.schema,
            changes: replacements.into_iter().collect(),
            operation: ReferentialOperation::Update,
            fresh_hidden_ids: None,
            lineage,
            column_original,
        });
    }

    check_cancel(cancel)?;
    apply_referential_writes(tx, &view, roots, cancel)?;
    Ok(Reply {
        affected,
        ..Default::default()
    })
}

#[cfg(test)]
pub(crate) fn take_staged_lineage_probes_for_test() -> usize {
    STAGED_LINEAGE_PROBES.with(|probes| probes.replace(0))
}

#[cfg(test)]
thread_local! {
    static STAGED_LINEAGE_PROBES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

pub(super) fn apply_target_writes(
    target: DmlTarget<'_>,
    view: &View<'_>,
    mut roots: Vec<ReferentialRoot>,
    encoded_charge: Option<Charge>,
    cancel: &AtomicBool,
) -> Result<u64> {
    let DmlTarget::Staged(snapshot) = target else {
        return apply_referential_writes(target.native()?, view, roots, cancel);
    };
    use crate::rocks::sql_writes::{ColumnDelta, ColumnKey, ColumnValue, Origin, RelationBinding};
    let writes = snapshot
        .sql_writes()
        .ok_or_else(|| storage("missing SQL workspace"))?;
    if roots.len() != 1 {
        return Err(Error::unsupported("staged multi-table write"));
    }
    let root = roots.pop().unwrap();
    if view.temporary(&root.name)?.is_some() {
        return Err(Error::unsupported("staged writes to temporary tables"));
    }
    let column = view.column_table(&root.name)?;
    if (root.schema.primary.is_empty()
        && (column.is_none() || root.operation != ReferentialOperation::Delete))
        || !root.schema.foreign_keys.is_empty()
        || !crate::foreign_keys::dependents(view, &root.name)?.is_empty()
        || root.schema.indexes.iter().any(|index| !index.is_regular())
    {
        return Err(Error::unsupported(
            "statement requires a native write transaction",
        ));
    }
    let table = root
        .schema
        .id
        .ok_or_else(|| storage("missing table identity"))?;
    let tenant = match view {
        View::Read(_, tenant, _) => *tenant,
        _ => return Err(storage("staged write requires read view")),
    };
    let table_key = view.key(&root.name);
    let old_rows = root.column_original.clone();
    let mut column_changes = BTreeMap::new();
    // A B-tree node has at most eleven entries and non-root nodes have
    // at least five. Include child pointers and an allowance for the root.
    const DELTA_SLOT: usize = 3
        * (std::mem::size_of::<(ColumnKey, Option<ColumnDelta>)>() + std::mem::size_of::<usize>());
    let mut deltas_charge = encoded_charge
        .as_ref()
        .filter(|_| !root.changes.is_empty())
        .map(|charge| charge.reserve(11 * DELTA_SLOT).map_err(storage))
        .transpose()?;
    let Some((column_tenant, schema)) = column else {
        return Err(storage("missing column table layout"));
    };
    let column_index = {
        if column_tenant != tenant {
            return Err(Error::unsupported("staged writes to shared relations"));
        }
        let index = crate::storage::column_primary_index(&schema)?;
        let read =
            crate::storage::column_mvcc::ReadView::borrow_snapshot(snapshot).map_err(storage)?;
        let kinds = schema
            .primary
            .iter()
            .map(|&i| schema.fields[i].kind.clone())
            .collect::<Vec<_>>();
        let key_for = |row_key: &str, row: &Row| -> Result<ColumnKey> {
            Ok(ColumnKey {
                tenant,
                table,
                primary_index: index,
                sort_key: column_sort_key_for_row(&table_key, &schema, &kinds, row_key, row)?
                    .into(),
            })
        };
        let mut primary = crate::storage::column_layout::PrimaryLookup::new(&read);
        let mut resolve = |key: &ColumnKey| -> Result<Option<ColumnDelta>> {
            if let Some(delta) = writes.get_column(key) {
                return Ok(Some(delta));
            }
            Ok(primary
                .lookup(tenant, table, index, &key.sort_key, 100_000, MAX_SCAN)
                .map_err(storage)?
                .map(|(row_id, begin_seq)| ColumnDelta {
                    origin: Some(Origin { row_id, begin_seq }),
                    current: None,
                }))
        };
        let mut sources_by_target = HashMap::new();
        for (row_key, row) in &root.column_original {
            check_cancel(cancel)?;
            let key = key_for(row_key, row)?;
            let delta =
                resolve(&key)?.ok_or_else(|| storage("column write source missing from index"))?;
            column_changes.insert(
                key.clone(),
                delta.origin.map(|origin| ColumnDelta {
                    origin: Some(origin),
                    current: None,
                }),
            );
            if let Some(target) = root.lineage.get(row_key)
                && sources_by_target
                    .insert(target.as_str(), (key, delta))
                    .is_some()
            {
                return Err(storage("duplicate column update target lineage"));
            }
        }
        for (row_key, value) in &root.changes {
            let Some(value) = value else { continue };
            check_cancel(cancel)?;
            let decode = encoded_charge
                .as_ref()
                .map(|charge| {
                    charge
                        .reserve(row_decode_scratch(&schema, value))
                        .map_err(storage)
                })
                .transpose()?;
            let row: Row = serde_json::from_slice(value).map_err(storage)?;
            let key_space = encoded_charge
                .as_ref()
                .map(|charge| {
                    charge
                        .reserve(insert_row_key_scratch(&table_key, &schema, &row))
                        .map_err(storage)
                })
                .transpose()?;
            let key = key_for(row_key, &row)?;
            let prior = if let Some(delta) = column_changes.get(&key) {
                delta.clone()
            } else {
                resolve(&key)?
            };
            #[cfg(test)]
            STAGED_LINEAGE_PROBES.with(|count| count.set(count.get() + 1));
            let is_source = sources_by_target.get(row_key.as_str());
            if !column_changes.contains_key(&key) {
                let exists = writes
                    .get_column(&key)
                    .map_or(prior.is_some(), |delta| delta.current.is_some());
                if exists {
                    return Err(duplicate_primary(&schema, &row)?);
                }
            }
            if let Some(charge) = deltas_charge.as_mut()
                && !column_changes.contains_key(&key)
            {
                charge
                    .grow(DELTA_SLOT + key.sort_key.len())
                    .map_err(storage)?;
            }
            drop((row, decode, key_space));
            let payload = writes.payload(value).map_err(storage)?;
            let same_source = is_source.filter(|(source, _)| source == &key);
            let current = match same_source.map(|(_, delta)| &delta.current) {
                Some(Some(ColumnValue::Insert(_))) => ColumnValue::Insert(payload),
                Some(_) => ColumnValue::KeepIdentity(payload),
                None => ColumnValue::Insert(payload),
            };
            let origin = prior.and_then(|delta| delta.origin);
            column_changes.insert(
                key,
                Some(ColumnDelta {
                    origin,
                    current: Some(current),
                }),
            );
            #[cfg(test)]
            if let Some(charge) = deltas_charge.as_ref() {
                record_insert_workspace(3, charge);
            }
        }
        Some(index)
    };
    // A duplicate primary key can also repeat a non-unique index entry.
    // Resolve row identity before the index validator checks entry integrity.
    let mut entries = target.entries()?;
    writes
        .record_binding(
            tenant,
            root.name.clone(),
            RelationBinding {
                table_id: table,
                column_primary_index: column_index,
            },
        )
        .map_err(storage)?;
    crate::indexes::write_regular(
        &mut entries,
        &table_key,
        &root.schema,
        &old_rows,
        &root.changes,
        encoded_charge.as_ref(),
        cancel,
    )?;
    let affected = root.changes.len() as u64;
    drop((root.changes, encoded_charge));
    let install = |key, delta| -> Result<()> {
        check_cancel(cancel)?;
        writes.put_column(key, delta).map_err(storage)?;
        #[cfg(test)]
        CANCEL_AFTER_ROWS.with(|armed| {
            if armed.replace(false) {
                cancel.store(true, std::sync::atomic::Ordering::Release);
            }
        });
        Ok(())
    };
    if let Some(mut charge) = deltas_charge {
        // Removing the first entry rebalances and frees nodes as required.
        while let Some((key, delta)) = column_changes.pop_first() {
            let bytes = DELTA_SLOT + key.sort_key.len();
            install(key, delta)?;
            charge.release(bytes);
            #[cfg(test)]
            record_insert_workspace(4, &charge);
        }
    } else {
        for (key, delta) in column_changes {
            install(key, delta)?;
        }
    }
    check_cancel(cancel)?;
    Ok(affected)
}

/// Only the autocommit owner holding the global exclusive lock may
/// replace the physical table after ruling out snapshot and branch references.
pub(crate) fn try_whole_delete(
    command: &Command,
    tx: &WriteTransaction,
    context: EvalContext<'_>,
) -> Result<Option<Reply>> {
    let view = View::Write(tx, context.tenant, None);
    let Command::Delete(delete, parameters) = command else {
        return Ok(None);
    };
    if delete.selection.is_some()
        || delete.limit.is_some()
        || !delete.order_by.is_empty()
        || crate::sql::projected_delete(delete)
    {
        return Ok(None);
    }
    let command = crate::relation_bind::write(Command::Delete(delete.clone(), *parameters))?;
    let (name, mut schema, _, _) = dml_schema(&command, &view, context)?;
    if !schema.foreign_keys.is_empty()
        || !schema.indexes.iter().all(Index::is_regular)
        || schema.secondary_indexes().next().is_none()
        || !matches!(view.column_table(&name)?,Some((tenant,column)) if tenant==context.tenant && column.id==schema.id)
        || !crate::foreign_keys::dependents(&view, &name)?.is_empty()
        || tx.history_registered(&view.key(&name)).map_err(storage)?
        || !tx.history_policies().map_err(storage)?.is_empty()
    {
        return Ok(None);
    }
    let old = schema.id.ok_or_else(|| storage("missing table identity"))?;
    let affected = crate::indexes::verify_whole_delete(tx, &view, &name, &schema, context.cancel)?;
    if affected < 4096 {
        return Ok(None);
    }
    let table = view.key(&name);
    check_cancel(context.cancel)?;
    crate::indexes::cleanup_range(tx, &format!("{table}/"), &format!("{table}0"))?;
    #[cfg(test)]
    crate::ownership::checkpoint("whole_delete_indexes_removed")?;
    check_cancel(context.cancel)?;
    replace_column_table(tx, &view, &name, context.tenant, &mut schema, old, None)?;
    Ok(Some(Reply {
        affected,
        ..Reply::default()
    }))
}
