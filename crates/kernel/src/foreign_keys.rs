use crate::schema::{column_ident, field_index, ident, primary_columns, table_name};
use crate::storage::View;
use crate::types::*;
use sqlparser::ast::{CreateTable, ReferentialAction, TableConstraint};
use std::collections::{HashMap, HashSet};
use std::sync::atomic::AtomicBool;

fn action(value: Option<&ReferentialAction>) -> Result<&'static str> {
    match value {
        None | Some(ReferentialAction::Restrict | ReferentialAction::NoAction) => Ok("RESTRICT"),
        _ => Err(Error::unsupported(
            "only RESTRICT/NO ACTION foreign keys are implemented",
        )),
    }
}

pub(crate) fn referenced_key(schema: &Schema, columns: &[String]) -> Result<Vec<usize>> {
    let columns = primary_columns(&schema.fields, columns)?;
    let valid = schema.primary == columns
        || schema
            .indexes
            .iter()
            .any(|index| index.unique && index.columns == columns);
    if valid {
        Ok(columns)
    } else {
        Err(Error::new(
            20101,
            "HY000",
            "internal error: foreign key referenced columns must be a primary or unique key",
        ))
    }
}

pub(crate) fn bind_create(
    schema: &mut Schema,
    create: &CreateTable,
    view: &View<'_>,
    database: &str,
) -> Result<()> {
    let name = table_name(&create.name, database)?;
    let mut foreign_keys = Vec::new();
    for constraint in &create.constraints {
        let TableConstraint::ForeignKey {
            name: constraint_name,
            columns,
            foreign_table,
            referred_columns,
            on_delete,
            on_update,
            characteristics,
        } = constraint
        else {
            continue;
        };
        if create.temporary || characteristics.is_some() {
            return Err(Error::unsupported(
                "temporary tables and foreign-key constraint characteristics are not implemented",
            ));
        }
        if columns.is_empty() || columns.len() != referred_columns.len() {
            return Err(Error::new(
                1215,
                "HY000",
                "Cannot add foreign key constraint",
            ));
        }
        let columns = columns
            .iter()
            .map(column_ident)
            .collect::<Result<Vec<_>>>()?;
        let referred_columns = referred_columns
            .iter()
            .map(column_ident)
            .collect::<Result<Vec<_>>>()?;
        let foreign_table = table_name(foreign_table, database)?;
        if foreign_table.split('.').next() != name.split('.').next() {
            return Err(Error::unsupported(
                "cross-database foreign keys are not implemented",
            ));
        }
        if view.temporary(&foreign_table)?.is_some() {
            return Err(Error::unsupported(
                "persistent foreign keys cannot reference temporary tables",
            ));
        }
        let parent = if foreign_table == name {
            schema.clone()
        } else {
            view.schema(&foreign_table)?
        };
        if parent.view {
            return Err(Error::new(
                1215,
                "HY000",
                "Cannot add foreign key constraint",
            ));
        }
        let local = primary_columns(&schema.fields, &columns)?;
        let parent_columns = referenced_key(&parent, &referred_columns)?;
        for (&local, &parent_index) in local.iter().zip(&parent_columns) {
            if schema.fields[local].kind != parent.fields[parent_index].kind {
                return Err(Error::new(
                    20101,
                    "HY000",
                    "internal error: foreign key column types do not match",
                ));
            }
        }
        let id = schema
            .id
            .ok_or_else(|| storage("missing foreign-key table identity"))?;
        let name = match constraint_name {
            Some(name) => column_ident(name)?,
            None => ident(&format!("fk_{id}_{}", foreign_keys.len() + 1))?,
        };
        if schema
            .foreign_keys
            .iter()
            .chain(&foreign_keys)
            .any(|old| old.name == name)
        {
            return Err(Error::new(20101, "HY000", "duplicate foreign key name"));
        }
        foreign_keys.push(ForeignKey {
            name,
            columns: local,
            foreign_table,
            referred_columns,
            on_delete: action(on_delete.as_ref())?.into(),
            on_update: action(on_update.as_ref())?.into(),
        });
    }
    schema.foreign_keys.extend(foreign_keys);
    Ok(())
}

pub(crate) fn dependents(view: &View<'_>, table: &str) -> Result<Vec<(String, Schema)>> {
    let database = table.split('.').next().unwrap_or_default();
    let mut result = Vec::new();
    for relation in view.tables(database)? {
        let name = format!("{database}.{relation}");
        let schema = view.schema(&name)?;
        if !schema.view
            && schema
                .foreign_keys
                .iter()
                .any(|key| key.foreign_table == table)
        {
            result.push((name, schema));
        }
    }
    Ok(result)
}

pub(crate) fn check_modify(
    view: &View<'_>,
    table: &str,
    schema: &Schema,
    old_index: usize,
) -> Result<()> {
    if let Some(key) = schema
        .foreign_keys
        .iter()
        .find(|key| key.columns.contains(&old_index))
    {
        return Err(Error::new(
            20101,
            "HY000",
            format!(
                "Cannot change column '{}': used in a foreign key constraint '{}'",
                schema.fields[old_index].name, key.name
            ),
        ));
    }
    let column = &schema.fields[old_index].name;
    for (child, schema) in dependents(view, table)? {
        if let Some(key) = schema
            .foreign_keys
            .iter()
            .find(|key| key.referred_columns.iter().any(|name| name == column))
        {
            return Err(Error::new(
                20101,
                "HY000",
                format!(
                    "Cannot change column '{column}': used in a foreign key constraint '{}' of table '{child}'",
                    key.name
                ),
            ));
        }
    }
    Ok(())
}

fn same_type(left: &Kind, right: &Kind) -> bool {
    std::mem::discriminant(left) == std::mem::discriminant(right)
}

fn declared_width(kind: &Kind) -> usize {
    match kind {
        Kind::Decimal(width, _)
        | Kind::DateTime(width)
        | Kind::Timestamp(width)
        | Kind::Time(width)
        | Kind::FixedBinary(width)
        | Kind::Varbinary(width)
        | Kind::Char(width)
        | Kind::Varchar(width)
        | Kind::Vector(width)
        | Kind::Vector64(width) => *width,
        _ => 0,
    }
}

pub(crate) fn check_modify_definition(
    view: &View<'_>,
    table: &str,
    schema: &Schema,
    old_index: usize,
    new_field: &Field,
) -> Result<()> {
    let original = &schema.fields[old_index];
    if same_type(&original.kind, &new_field.kind)
        && declared_width(&original.kind) == declared_width(&new_field.kind)
        && original.auto_increment == new_field.auto_increment
    {
        return Ok(());
    }
    for key in &schema.foreign_keys {
        for (position, &column) in key.columns.iter().enumerate() {
            if column != old_index {
                continue;
            }
            let parent = if key.foreign_table == table {
                schema.clone()
            } else {
                view.schema(&key.foreign_table)?
            };
            let parent_index = field_index(&parent, &key.referred_columns[position])?;
            let parent_field = &parent.fields[parent_index];
            if !same_type(&new_field.kind, &parent_field.kind)
                || declared_width(&new_field.kind) < declared_width(&parent_field.kind)
                || declared_width(&new_field.kind) < declared_width(&original.kind)
            {
                return Err(Error::new(
                    1832,
                    "HY000",
                    format!(
                        "Cannot change column '{}': used in a foreign key constraint '{}'",
                        original.name, key.name
                    ),
                ));
            }
        }
    }
    for (child, child_schema) in dependents(view, table)? {
        for key in &child_schema.foreign_keys {
            if key.foreign_table == table
                && key
                    .referred_columns
                    .iter()
                    .any(|name| name == &original.name)
            {
                return Err(Error::new(
                    1833,
                    "HY000",
                    format!(
                        "Cannot change column '{}': used in a foreign key constraint '{}' of table '{child}'",
                        original.name, key.name
                    ),
                ));
            }
        }
    }
    Ok(())
}

pub(crate) fn validate_dependencies(view: &View<'_>, table: &str, schema: &Schema) -> Result<()> {
    for key in &schema.foreign_keys {
        let parent = if key.foreign_table == table {
            schema.clone()
        } else {
            view.schema(&key.foreign_table)?
        };
        referenced_key(&parent, &key.referred_columns)?;
    }
    for (child, child_schema) in dependents(view, table)? {
        if child == table {
            continue;
        }
        for key in &child_schema.foreign_keys {
            if key.foreign_table == table {
                referenced_key(schema, &key.referred_columns)?;
            }
        }
    }
    Ok(())
}

// Durable version validation lives in storage so this module can use View
// without introducing a storage/foreign-key dependency cycle.
fn effective_rows(
    view: &View<'_>,
    table: &str,
    schema: &Schema,
    changes: &[(String, Option<Vec<u8>>)],
    cancel: &AtomicBool,
) -> Result<Vec<Row>> {
    let changes = changes
        .iter()
        .map(|(key, value)| {
            Ok((
                key.clone(),
                value
                    .as_ref()
                    .map(|value| serde_json::from_slice::<Row>(value).map_err(storage))
                    .transpose()?,
            ))
        })
        .collect::<Result<HashMap<_, _>>>()?;
    let mut rows = Vec::new();
    let mut existing = HashSet::new();
    for (key, row) in view.rows(table, cancel, None)? {
        existing.insert(key.clone());
        match changes.get(&key) {
            Some(None) => {}
            Some(Some(row)) => rows.push(row.clone()),
            None => rows.push(row),
        }
    }
    let prefix = format!("{}/", view.key(table));
    for (key, row) in &changes {
        if key.starts_with(&prefix)
            && !existing.contains(key)
            && let Some(row) = row
        {
            rows.push(row.clone());
        }
    }
    if rows.iter().any(|row| row.len() != schema.fields.len()) {
        return Err(storage("foreign-key row does not match schema"));
    }
    Ok(rows)
}

fn referenced(parent: &Schema, columns: &[String], row: &Row) -> Result<Vec<Cell>> {
    columns
        .iter()
        .map(|name| {
            let index = field_index(parent, name)?;
            row.get(index)
                .cloned()
                .ok_or_else(|| storage("foreign-key parent row is too short"))
        })
        .collect()
}

fn matching_parent(parent: &Schema, rows: &[Row], key: &ForeignKey, child: &Row) -> Result<bool> {
    let values = key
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
        return Ok(true);
    }
    for row in rows {
        if referenced(parent, &key.referred_columns, row)? == values {
            return Ok(true);
        }
    }
    Ok(false)
}

pub(crate) fn validate_write(
    view: &View<'_>,
    table: &str,
    schema: &Schema,
    changes: &[(String, Option<Vec<u8>>)],
    cancel: &AtomicBool,
) -> Result<()> {
    if changes.is_empty() {
        return Ok(());
    }
    let children = dependents(view, table)?;
    if schema.foreign_keys.is_empty() && children.is_empty() {
        return Ok(());
    }
    let rows = effective_rows(view, table, schema, changes, cancel)?;
    let mut parents = HashMap::new();
    for key in &schema.foreign_keys {
        if key.foreign_table == table {
            continue;
        }
        let parent = view.schema(&key.foreign_table)?;
        let parent_rows = view.rows(&key.foreign_table, cancel, None)?;
        parents.insert(
            key.foreign_table.clone(),
            (
                parent,
                parent_rows
                    .into_iter()
                    .map(|(_, row)| row)
                    .collect::<Vec<_>>(),
            ),
        );
    }
    for key in &schema.foreign_keys {
        let (parent, parent_rows): (&Schema, &[Row]) = if key.foreign_table == table {
            (schema, &rows)
        } else {
            let (parent, rows) = &parents[&key.foreign_table];
            (parent, rows)
        };
        for row in &rows {
            if !matching_parent(parent, parent_rows, key, row)? {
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
    for (child_name, child) in children {
        if child_name == table {
            continue;
        }
        for key in &child.foreign_keys {
            if key.foreign_table != table {
                continue;
            }
            for row in view.rows(&child_name, cancel, None)? {
                if !matching_parent(schema, &rows, key, &row.1)? {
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
    Ok(())
}

pub(crate) fn reject_drop(view: &View<'_>, table: &str) -> Result<()> {
    if dependents(view, table)?
        .iter()
        .any(|(name, _)| name != table)
    {
        return Err(Error::new(
            1217,
            "23000",
            "Cannot delete or update a parent row: a foreign key constraint fails",
        ));
    }
    Ok(())
}
