use super::prepare::{duplicate_primary, primary_row_key};
use super::stage::stage_column_table_write;
use crate::kv::WriteTransaction;
use crate::storage::View;
use crate::types::*;
use std::collections::BTreeMap;
use std::collections::HashMap;
use std::ops::RangeInclusive;
use std::sync::atomic::AtomicBool;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum ReferentialOperation {
    Insert,
    Update,
    Delete,
}

pub(super) struct ReferentialRoot {
    pub(super) name: String,
    pub(super) schema: Schema,
    pub(super) changes: Vec<(String, Option<Vec<u8>>)>,
    pub(super) operation: ReferentialOperation,
    pub(super) fresh_hidden_ids: Option<RangeInclusive<u64>>,
    pub(super) lineage: HashMap<String, String>,
    pub(super) column_original: HashMap<String, Vec<Cell>>,
}

struct ReferentialTable {
    schema: Schema,
    original: BTreeMap<String, Row>,
    rows: BTreeMap<String, Row>,
}

struct ReferentialEvent {
    name: String,
    operation: ReferentialOperation,
    before: BTreeMap<String, Row>,
    after: BTreeMap<String, Row>,
    lineage: HashMap<String, String>,
}

struct PreparedReferentialWrite {
    name: String,
    changes: Vec<(String, Option<Vec<u8>>)>,
    column_original: HashMap<String, Row>,
}

fn load_referential_rows(
    view: &View<'_>,
    table: &str,
    cancel: &AtomicBool,
) -> Result<BTreeMap<String, Row>> {
    Ok(view.rows(table, cancel, None)?.into_iter().collect())
}

fn current_referential_rows(
    view: &View<'_>,
    states: &BTreeMap<String, ReferentialTable>,
    table: &str,
    cancel: &AtomicBool,
) -> Result<Vec<Row>> {
    if let Some(state) = states.get(table) {
        Ok(state.rows.values().cloned().collect())
    } else {
        Ok(view
            .rows(table, cancel, None)?
            .into_iter()
            .map(|(_, row)| row)
            .collect())
    }
}

fn prepare_referential_writes(
    view: &View<'_>,
    roots: Vec<ReferentialRoot>,
    cancel: &AtomicBool,
) -> Result<Vec<PreparedReferentialWrite>> {
    let mut related = false;
    for root in &roots {
        if !root.schema.foreign_keys.is_empty()
            || !crate::foreign_keys::dependents(view, &root.name)?.is_empty()
        {
            related = true;
            break;
        }
    }
    if !related {
        return Ok(roots
            .into_iter()
            .map(|root| PreparedReferentialWrite {
                name: root.name,
                changes: root.changes,
                column_original: root.column_original,
            })
            .collect());
    }

    let mut states = BTreeMap::new();
    let mut events = std::collections::VecDeque::new();
    let mut root_columns = HashMap::new();
    for root in roots {
        if states.contains_key(&root.name) {
            return Err(storage("duplicate referential write root"));
        }
        let is_column = view.column_table(&root.name)?.is_some();
        if is_column {
            root_columns.insert(root.name.clone(), root.column_original);
        }
        let original = load_referential_rows(view, &root.name, cancel)?;
        let mut rows = original.clone();
        for (key, value) in &root.changes {
            match value {
                Some(value) => {
                    let row: Row = serde_json::from_slice(value).map_err(storage)?;
                    if row.len() != root.schema.fields.len() {
                        return Err(storage("foreign-key row does not match schema"));
                    }
                    if is_column
                        && root.operation == ReferentialOperation::Insert
                        && !root_columns[&root.name].contains_key(key)
                        && original.contains_key(key)
                    {
                        return Err(duplicate_primary(&root.schema, &row)?);
                    }
                    rows.insert(key.clone(), row);
                }
                None => {
                    rows.remove(key);
                }
            }
        }
        if root.operation != ReferentialOperation::Insert {
            events.push_back(ReferentialEvent {
                name: root.name.clone(),
                operation: root.operation,
                before: original.clone(),
                after: rows.clone(),
                lineage: root.lineage,
            });
        }
        states.insert(
            root.name.clone(),
            ReferentialTable {
                schema: root.schema,
                original,
                rows,
            },
        );
    }

    let mut steps = 0usize;
    while let Some(event) = events.pop_front() {
        steps += 1;
        if steps > 64 {
            return Err(Error::resource(
                "foreign-key cascade exceeds the bounded dependency depth",
            ));
        }
        check_cancel(cancel)?;
        let parent_schema = states
            .get(&event.name)
            .ok_or_else(|| storage("missing cascade parent state"))?
            .schema
            .clone();
        for (child_name, _) in crate::foreign_keys::dependents(view, &event.name)? {
            if !states.contains_key(&child_name) {
                let schema = view.schema(&child_name)?;
                let rows = load_referential_rows(view, &child_name, cancel)?;
                states.insert(
                    child_name.clone(),
                    ReferentialTable {
                        schema,
                        original: rows.clone(),
                        rows,
                    },
                );
            }
            let child_schema = states[&child_name].schema.clone();
            let before = states[&child_name].rows.clone();
            let mut current_keys = before
                .keys()
                .map(|key| (key.clone(), key.clone()))
                .collect::<HashMap<_, _>>();
            let mut lineage: HashMap<String, String> = HashMap::new();
            let mut changed = false;
            for foreign_key in child_schema
                .foreign_keys
                .iter()
                .filter(|key| key.foreign_table == event.name)
            {
                for old_child_key in before.keys() {
                    check_cancel(cancel)?;
                    let child_key = current_keys
                        .get(old_child_key)
                        .cloned()
                        .ok_or_else(|| storage("missing cascade child identity"))?;
                    let Some(child) = states[&child_name].rows.get(&child_key).cloned() else {
                        continue;
                    };
                    let values = foreign_key
                        .columns
                        .iter()
                        .map(|&column| {
                            child
                                .get(column)
                                .cloned()
                                .ok_or_else(|| storage("foreign-key child row is too short"))
                        })
                        .collect::<Result<Vec<_>>>()?;
                    if values.contains(&Cell::Null) {
                        continue;
                    }
                    let mut old_parent = None;
                    for (parent_key, row) in &event.before {
                        if crate::foreign_keys::referenced(
                            &parent_schema,
                            &foreign_key.referred_columns,
                            row,
                        )? == values
                        {
                            old_parent = Some(parent_key);
                            break;
                        }
                    }
                    let Some(old_parent_key) = old_parent else {
                        continue;
                    };
                    let new_parent = match event.operation {
                        ReferentialOperation::Update => event
                            .lineage
                            .get(old_parent_key)
                            .and_then(|key| event.after.get(key))
                            .or_else(|| event.after.get(old_parent_key)),
                        ReferentialOperation::Delete => event.after.get(old_parent_key),
                        ReferentialOperation::Insert => {
                            return Err(storage("invalid insert cascade event"));
                        }
                    };
                    if let Some(parent) = new_parent
                        && crate::foreign_keys::referenced(
                            &parent_schema,
                            &foreign_key.referred_columns,
                            parent,
                        )? == values
                    {
                        continue;
                    }
                    let action = match event.operation {
                        ReferentialOperation::Update => foreign_key.on_update.as_str(),
                        ReferentialOperation::Delete => foreign_key.on_delete.as_str(),
                        ReferentialOperation::Insert => unreachable!(),
                    };
                    if matches!(action, "RESTRICT" | "NO ACTION" | "SET DEFAULT") {
                        return Err(Error::new(
                            1451,
                            "23000",
                            format!(
                                "Cannot delete or update a parent row: a foreign key constraint fails (`{}`)",
                                foreign_key.name
                            ),
                        ));
                    }
                    let mut new_child = child.clone();
                    match action {
                        "SET NULL" => {
                            for &column in &foreign_key.columns {
                                new_child[column] = crate::schema::coerce(
                                    Cell::Null,
                                    &child_schema.fields[column],
                                )?;
                            }
                        }
                        "CASCADE" if event.operation == ReferentialOperation::Delete => {
                            states
                                .get_mut(&child_name)
                                .ok_or_else(|| storage("missing cascade child state"))?
                                .rows
                                .remove(&child_key);
                            changed = true;
                            continue;
                        }
                        "CASCADE" => {
                            let parent = new_parent.ok_or_else(|| {
                                storage("missing updated parent lineage for CASCADE")
                            })?;
                            let values = crate::foreign_keys::referenced(
                                &parent_schema,
                                &foreign_key.referred_columns,
                                parent,
                            )?;
                            for (&column, value) in foreign_key.columns.iter().zip(values) {
                                new_child[column] = value;
                            }
                        }
                        _ => return Err(storage("invalid foreign-key referential action")),
                    }
                    let table_key = view.key(&child_name);
                    let new_key = if child_schema.primary.is_empty() {
                        child_key.clone()
                    } else {
                        primary_row_key(&table_key, &child_schema, &new_child)?
                    };
                    if new_key != child_key && states[&child_name].rows.contains_key(&new_key) {
                        return Err(duplicate_primary(&child_schema, &new_child)?);
                    }
                    let rekeyed = lineage
                        .iter()
                        .filter(|(_, key)| **key == child_key)
                        .map(|(key, _)| key.clone())
                        .collect::<Vec<_>>();
                    for old_key in rekeyed {
                        lineage.insert(old_key, new_key.clone());
                    }
                    lineage.insert(child_key.clone(), new_key.clone());
                    let child_state = states
                        .get_mut(&child_name)
                        .ok_or_else(|| storage("missing cascade child state"))?;
                    child_state.rows.remove(&child_key);
                    child_state.rows.insert(new_key.clone(), new_child);
                    current_keys.insert(old_child_key.clone(), new_key);
                    changed = true;
                }
            }
            if changed {
                events.push_back(ReferentialEvent {
                    name: child_name.clone(),
                    operation: event.operation,
                    before,
                    after: states[&child_name].rows.clone(),
                    lineage,
                });
            }
        }
    }

    let affected = states.keys().cloned().collect::<Vec<_>>();
    for table in affected {
        let schema = states[&table].schema.clone();
        let rows = current_referential_rows(view, &states, &table, cancel)?;
        for key in &schema.foreign_keys {
            let parent = if key.foreign_table == table {
                schema.clone()
            } else if let Some(state) = states.get(&key.foreign_table) {
                state.schema.clone()
            } else {
                view.schema(&key.foreign_table)?
            };
            let parent_rows = current_referential_rows(view, &states, &key.foreign_table, cancel)?;
            for row in &rows {
                if !crate::foreign_keys::matching_parent(&parent, &parent_rows, key, row)? {
                    return Err(Error::new(
                        1452,
                        "23000",
                        format!(
                            "Cannot add or update a child row: a foreign key constraint fails (`{}`)",
                            key.name
                        ),
                    ));
                }
            }
        }
        for (child_name, child_schema) in crate::foreign_keys::dependents(view, &table)? {
            let child_rows = current_referential_rows(view, &states, &child_name, cancel)?;
            for key in child_schema
                .foreign_keys
                .iter()
                .filter(|key| key.foreign_table == table)
            {
                for row in &child_rows {
                    if !crate::foreign_keys::matching_parent(&schema, &rows, key, row)? {
                        return Err(Error::new(
                            1451,
                            "23000",
                            format!(
                                "Cannot delete or update a parent row: a foreign key constraint fails (`{}`)",
                                key.name
                            ),
                        ));
                    }
                }
            }
        }
    }

    let mut prepared = Vec::new();
    let mut changed_bytes = 0usize;
    for (name, state) in states {
        let keys = state
            .original
            .keys()
            .chain(state.rows.keys())
            .cloned()
            .collect::<std::collections::BTreeSet<_>>();
        let mut changes = Vec::new();
        let mut column_original = HashMap::new();
        for key in keys {
            check_cancel(cancel)?;
            let old = state.original.get(&key);
            let new = state.rows.get(&key);
            if old == new {
                continue;
            }
            if let Some(old_row) = old {
                column_original.insert(key.clone(), old_row.clone());
            }
            let value = new
                .map(|row| serde_json::to_vec(row).map_err(storage))
                .transpose()?;
            changed_bytes = changed_bytes.saturating_add(key.len());
            changed_bytes = changed_bytes.saturating_add(value.as_ref().map_or(0, Vec::len));
            if changed_bytes > MAX_SCAN {
                return Err(Error::resource("write set exceeds 16 MiB"));
            }
            changes.push((key, value));
        }
        if !changes.is_empty() {
            prepared.push(PreparedReferentialWrite {
                name,
                changes,
                column_original,
            });
        }
    }
    Ok(prepared)
}

pub(super) fn apply_referential_writes(
    tx: &WriteTransaction,
    view: &View<'_>,
    roots: Vec<ReferentialRoot>,
    cancel: &AtomicBool,
) -> Result<u64> {
    if roots.len() == 1
        && let Some((tenant, schema)) = view.column_table(&roots[0].name)?
        && roots[0].schema.foreign_keys.is_empty()
        && crate::foreign_keys::dependents(view, &roots[0].name)?.is_empty()
    {
        let root = &roots[0];
        if root.operation == ReferentialOperation::Insert
            && root.column_original.is_empty()
            && root.changes.iter().any(|(_, value)| value.is_none())
        {
            return Err(Error::unsupported("column insert requires ordinary rows"));
        }
        return stage_column_table_write(
            tx,
            view,
            tenant,
            &root.name,
            &schema,
            &root.column_original,
            &root.changes,
            root.fresh_hidden_ids.as_ref(),
            cancel,
        );
    }
    let writes = prepare_referential_writes(view, roots, cancel)?;
    let mut column_writes = Vec::new();
    for write in writes {
        let (tenant, col_schema) = view
            .column_table(&write.name)?
            .ok_or_else(|| storage("missing column table layout"))?;
        column_writes.push((tenant, col_schema, write));
    }
    check_cancel(cancel)?;
    let mut deleted: u64 = 0;
    for (tenant, col_schema, write) in &column_writes {
        stage_column_table_write(
            tx,
            view,
            *tenant,
            &write.name,
            col_schema,
            &write.column_original,
            &write.changes,
            None,
            cancel,
        )?;
        deleted = deleted.saturating_add(
            write
                .changes
                .iter()
                .filter(|(_, value)| value.is_none())
                .count() as u64,
        );
    }
    Ok(deleted)
}

/// Apply an already checked branch delta through the normal row/index owner.
pub(crate) fn apply_branch_delta(
    tx: &WriteTransaction,
    view: &View<'_>,
    name: String,
    schema: Schema,
    changes: Vec<(String, Option<Vec<u8>>)>,
    column_original: HashMap<String, Vec<Cell>>,
    cancel: &AtomicBool,
) -> Result<()> {
    if !schema.foreign_keys.is_empty() || !crate::foreign_keys::dependents(view, &name)?.is_empty()
    {
        return Err(Error::unsupported(
            "data branch merge with foreign keys is not implemented",
        ));
    }
    apply_referential_writes(
        tx,
        view,
        vec![ReferentialRoot {
            name,
            schema,
            changes,
            operation: ReferentialOperation::Insert,
            fresh_hidden_ids: None,
            lineage: HashMap::new(),
            column_original,
        }],
        cancel,
    )?;
    Ok(())
}
