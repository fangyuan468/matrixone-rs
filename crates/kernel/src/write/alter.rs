use super::assignment::{bind_timestamp_default, coerce_in_session, default_assignment};
use super::guard::{private_column_table, protect_system_table, validate_column_schema};
use super::prepare::{duplicate_primary, primary_row_key};
use crate::context::EvalContext;
use crate::kv::WriteTransaction;
use crate::schema::coerce;
use crate::schema::field_index;
use crate::schema::table_name;
use crate::sql::AlterOperation;
use crate::storage::CATALOG;
use crate::storage::View;
use crate::storage::row_key;
use crate::types::*;
use sqlparser::ast::*;
use std::collections::HashMap;
use std::collections::HashSet;
use std::sync::atomic::AtomicBool;

fn modify_mo_type_name(kind: &Kind) -> &'static str {
    match kind {
        Kind::Bool => "BOOL",
        Kind::Int => "BIGINT",
        Kind::Uint64 => "BIGINT UNSIGNED",
        Kind::Int32 => "INT",
        Kind::Uint32 => "INT UNSIGNED",
        Kind::Int24 => "MEDIUMINT",
        Kind::Uint24 => "MEDIUMINT UNSIGNED",
        Kind::Int8 => "TINYINT",
        Kind::Uint8 => "TINYINT UNSIGNED",
        Kind::Int16 => "SMALLINT",
        Kind::Uint16 => "SMALLINT UNSIGNED",
        Kind::Float => "DOUBLE",
        Kind::Float32 => "FLOAT",
        Kind::Decimal(..) => "DECIMAL",
        Kind::Date => "DATE",
        Kind::DateTime(_) => "DATETIME",
        Kind::Timestamp(_) => "TIMESTAMP",
        Kind::Time(_) => "TIME",
        Kind::Json => "JSON",
        Kind::Text => "TEXT",
        Kind::Binary | Kind::FixedBinary(_) => "BINARY",
        Kind::Varbinary(_) => "VARBINARY",
        Kind::Blob => "BLOB",
        Kind::Char(_) => "CHAR",
        Kind::Varchar(_) => "VARCHAR",
        Kind::Vector(_) => "VECF32",
        Kind::Vector64(_) => "VECF64",
    }
}

fn validate_modify_type(old: &Kind, new: &Kind) -> Result<()> {
    if old == new {
        return Ok(());
    }
    match new {
        kind if kind.is_text() || kind.is_binary() => {
            crate::string_cast::validate(old, new.clone()).map(|_| ())
        }
        kind if kind.is_integer() || matches!(kind, Kind::Float | Kind::Float32) => {
            crate::numeric_cast::validate(
                if old.is_binary() { &Kind::Text } else { old },
                new.clone(),
            )
            .map(|_| ())
        }
        Kind::Decimal(..) if old.is_number() || old.is_text() || matches!(old, Kind::Bool) => {
            Ok(())
        }
        Kind::Bool if old.is_number() || old.is_text() || matches!(old, Kind::Bool) => Ok(()),
        Kind::Date
            if matches!(
                old,
                Kind::Date
                    | Kind::DateTime(_)
                    | Kind::Timestamp(_)
                    | Kind::Text
                    | Kind::Char(_)
                    | Kind::Varchar(_)
            ) =>
        {
            Ok(())
        }
        Kind::DateTime(_) | Kind::Timestamp(_)
            if matches!(
                old,
                Kind::Date
                    | Kind::DateTime(_)
                    | Kind::Timestamp(_)
                    | Kind::Text
                    | Kind::Char(_)
                    | Kind::Varchar(_)
            ) =>
        {
            Ok(())
        }
        Kind::Time(_)
            if matches!(
                old,
                Kind::Time(_) | Kind::Text | Kind::Char(_) | Kind::Varchar(_) | Kind::Decimal(..)
            ) =>
        {
            Ok(())
        }
        Kind::Json if old.is_text() || matches!(old, Kind::Blob | Kind::Json) => Ok(()),
        Kind::Json => Err(Error::new(
            20105,
            "HY000",
            format!(
                "not supported: currently unsupport change from original type {} to {}",
                modify_mo_type_name(old),
                modify_mo_type_name(new)
            ),
        )),
        Kind::Vector(_) | Kind::Vector64(_)
            if matches!(
                old,
                Kind::Vector(_) | Kind::Vector64(_) | Kind::Text | Kind::Char(_) | Kind::Varchar(_)
            ) =>
        {
            Ok(())
        }
        _ => Err(Error::unsupported(
            "ALTER TABLE MODIFY COLUMN type conversion is not implemented",
        )),
    }
}

fn modify_value(value: Cell, old: &Field, new: &Field, context: EvalContext<'_>) -> Result<Cell> {
    if value == Cell::Null {
        return coerce_in_session(value, new, context);
    }
    let converted = match &new.kind {
        kind if kind.is_text() || kind.is_binary() => {
            crate::string_cast::convert(value, &old.kind, kind, context.time_zone, true)?
        }
        kind if kind.is_integer() || matches!(kind, Kind::Float | Kind::Float32) => {
            let value = if old.kind.is_binary() {
                crate::string_cast::convert(value, &old.kind, &Kind::Text, context.time_zone, true)?
            } else {
                value
            };
            crate::numeric_cast::cast(value, kind)?
        }
        Kind::Decimal(..) => {
            let value = match value {
                Cell::Float(value) => Cell::Text(value.to_string()),
                value => value,
            };
            crate::decimal::cast(value, &new.kind)?
        }
        Kind::Bool => crate::boolean::comparison(value)?,
        Kind::Date => crate::date::cast(value)?,
        Kind::DateTime(scale) => match value {
            Cell::Timestamp(value) => crate::datetime::cast(
                Cell::Text(crate::timestamp::display(&value, context.time_zone)?),
                *scale,
            )?,
            value => crate::datetime::cast(value, *scale)?,
        },
        Kind::Timestamp(scale) => crate::timestamp::cast(value, *scale, context.time_zone)?,
        Kind::Time(scale) => crate::time::cast(value, *scale)?,
        Kind::Json => {
            let value = if matches!(value, Cell::Json(_) | Cell::Text(_)) {
                value
            } else {
                crate::string_cast::convert(value, &old.kind, &Kind::Text, context.time_zone, true)?
            };
            crate::json::assignment(value)?
        }
        kind @ (Kind::Vector(_) | Kind::Vector64(_)) => crate::vector::coerce(value, kind)?,
        _ => return Err(storage("missing MODIFY COLUMN conversion")),
    };
    coerce_in_session(converted, new, context)
}

fn move_column(columns: &mut [usize], from: usize, to: usize) {
    for column in columns {
        *column = if *column == from {
            to
        } else if from < to && *column > from && *column <= to {
            *column - 1
        } else if from > to && *column >= to && *column < from {
            *column + 1
        } else {
            *column
        };
    }
}

pub(crate) fn try_drop_column_primary(
    object: &ObjectName,
    tx: &WriteTransaction,
    view: &View<'_>,
    context: EvalContext<'_>,
) -> Result<Option<Reply>> {
    use crate::storage::column_catalog as catalog;
    let name = table_name(object, context.database)?;
    protect_system_table(view, &name)?;
    let Some((tenant, old_schema)) = view.column_table(&name)? else {
        return Ok(None);
    };
    let cancel = context.cancel;
    let old = old_schema
        .id
        .ok_or_else(|| storage("missing relation identity"))?;
    if tenant != context.tenant
        || old_schema.primary.is_empty()
        || !old_schema.indexes.is_empty()
        || !old_schema.foreign_keys.is_empty()
        || old_schema.sequence.is_some()
        || old_schema
            .fields
            .iter()
            .any(|f| f.auto_increment || f.sequence_slot.is_some())
        || tx.has_column_pending()
        || view.read_key(&name)? != view.key(&name)
        || tx.history_registered(&view.key(&name)).map_err(storage)?
        || !tx.history_policies().map_err(storage)?.is_empty()
    {
        return Ok(None);
    }
    let mut schema = old_schema;
    schema.primary.clear();
    let column_schema =
        catalog::SchemaVersion::new(1, schema.fields.clone(), Vec::new()).map_err(storage)?;
    let Some(blocks) = catalog::hidden_key_replacement(tx, tenant, old, &column_schema, cancel)?
    else {
        return Ok(None);
    };
    crate::foreign_keys::validate_dependencies(view, &name, &schema)?;
    let affected_views =
        crate::views::altered_column_schemas(view, tenant, &name, &[], &schema, cancel)?;
    schema.id = None;
    schema.primary_id = None;
    let (database, _) = name
        .split_once('.')
        .ok_or_else(|| storage("invalid relation name"))?;
    crate::object_ids::initialize_schema(tx, &view.key(database), &mut schema)?;
    let new = schema.id.ok_or_else(|| storage("missing table identity"))?;
    catalog::create(tx, tenant, new, &column_schema).map_err(storage)?;
    catalog::activate_new_table(tx, tenant, new).map_err(storage)?;
    for block in &blocks {
        check_cancel(cancel)?;
        catalog::share_block_locations(tx, tenant, old, new, block).map_err(storage)?;
    }
    catalog::publish(tx, tenant, new, 0, &column_schema, &blocks).map_err(storage)?;
    catalog::detach(tx, tenant, old).map_err(storage)?;
    tx.retire_column_table(tenant, old).map_err(storage)?;
    let data = serde_json::to_vec(&schema).map_err(storage)?;
    let mut sql_catalog = tx.open_table(CATALOG).map_err(storage)?;
    sql_catalog
        .insert(view.key(&name).as_str(), data.as_slice())
        .map_err(storage)?;
    for (key, value) in affected_views {
        sql_catalog
            .insert(key.as_str(), value.as_slice())
            .map_err(storage)?;
    }
    drop(sql_catalog);
    check_cancel(cancel)?;
    #[cfg(test)]
    crate::ownership::checkpoint("alter_catalog_written")?;
    Ok(Some(Reply::default()))
}

pub(crate) fn private_primary_alter(operations: &[AlterOperation], schema: &Schema) -> bool {
    matches!(
        operations,
        [AlterOperation::AddPrimary(_) | AlterOperation::DropPrimary]
    ) && schema.indexes.is_empty()
        && schema.foreign_keys.is_empty()
        && schema.sequence.is_none()
        && schema.fields.iter().all(|field| !field.auto_increment)
}

pub(super) fn alter(
    tx: &WriteTransaction,
    context: EvalContext<'_>,
    object: &ObjectName,
    mut operations: Vec<AlterOperation>,
    cancel: &AtomicBool,
    sequences: &crate::sequences::Sequences,
) -> Result<Reply> {
    let view = View::Write(tx, context.tenant, None);
    let name = table_name(object, context.database)?;
    protect_system_table(&view, &name)?;
    view.database_exists(name.split('.').next().unwrap())?;
    let old_schema = view.schema(&name)?;
    let column_table = view.column_table(&name)?;
    if column_table.is_some() && tx.history_registered(&view.key(&name)).map_err(storage)? {
        return Err(Error::unsupported(
            "ALTER TABLE of a history-protected column table is not implemented",
        ));
    }
    if old_schema.view {
        return Err(Error::new(
            20101,
            "HY000",
            "internal error: do not have privilege to execute the statement",
        ));
    }
    let needs_rows = column_table.is_some()
        || operations.iter().any(|operation| {
            !matches!(
                operation,
                AlterOperation::RenameColumn(..) | AlterOperation::DropIndex(..)
            )
        });
    let private_table = if column_table.is_some() {
        private_column_table(tx, &view, &name, context.tenant, &old_schema)?
    } else {
        None
    };
    // Appending one column keeps the private identity. Every other change
    // rebuilds that identity from the staged rows, including a later RENAME
    // or DROP COLUMN in the same transaction.
    let private_rekey =
        private_table.filter(|_| !matches!(&operations[..], [AlterOperation::AddColumn(_, None)]));
    let old_rows = if let Some(table) = private_rekey {
        use crate::storage::column_layout::bulk_load::estimate_row_bytes;
        let index = crate::storage::column_primary_index(&old_schema)?;
        let mut bytes = 0usize;
        let mut rows = Vec::new();
        let key = view.key(&name);
        tx.scan_private_column_entries(cancel, |tenant, id, row_index, mutation| {
            if tenant != context.tenant || id != table {
                return Ok(true);
            }
            if row_index != index || mutation.expected.is_some() {
                return Err(storage("invalid private column row identity"));
            }
            if let Some(row) = mutation.row {
                if row.len() != old_schema.fields.len() {
                    return Err(storage("row does not match schema"));
                }
                let old_key = if old_schema.primary.is_empty() {
                    row_key(&key, mutation.row_id as i64)
                } else {
                    primary_row_key(&key, &old_schema, &row)?
                };
                bytes = bytes
                    .saturating_add(estimate_row_bytes(&row)?)
                    .saturating_add(old_key.len());
                if bytes > MAX_SCAN / 2 || rows.len() >= 100_000 {
                    return Err(Error::resource(
                        "ALTER TABLE exceeds local-alpha write budget",
                    ));
                }
                rows.push((old_key, row));
            }
            Ok(true)
        })
        .map_err(crate::rocks::scan_read_error)?;
        rows
    } else if let Some(table) = private_table {
        if !matches!(&operations[..], [AlterOperation::AddColumn(_, None)]) {
            return Err(Error::unsupported(
                "only appending a column to a private table is supported",
            ));
        }
        // Existing mutations use the original row width. Reject them before
        // changing either catalog, including deletes and spilled fragments.
        tx.scan_private_column_rows(cancel, |tenant, id, _| {
            if tenant == context.tenant && id == table {
                return Err(Error::unsupported(
                    "adding a column after writing private rows is not implemented",
                ));
            }
            Ok(true)
        })?;
        Vec::new()
    } else if needs_rows {
        view.rows(&name, cancel, None)?
    } else {
        Vec::new()
    };
    for (_, row) in &old_rows {
        if row.len() != old_schema.fields.len() {
            return Err(storage("row does not match schema"));
        }
    }

    let mut schema = old_schema.clone();
    let mut rows = old_rows.clone();
    let mut positions = Vec::with_capacity(operations.len());
    let mut modify_origins = Vec::with_capacity(operations.len());
    let mut changed = false;
    let mut rows_changed = false;
    let mut primary_changed = false;
    let mut reshape_indexes = false;
    let mut dropped_column = false;
    let mut dropped_indexes = Vec::new();
    // MO's COPY planner applies each option to one CopyTableDef. Build the
    // equivalent final mapping before the first write to an explicit transaction.
    for operation in &mut operations {
        let mut position = None;
        let mut modify_origin = None;
        match operation {
            AlterOperation::AddColumn(field, column_position) => {
                if schema.fields.iter().any(|old| old.name == field.name) {
                    return Err(Error::new(1060, "42S21", "duplicate column"));
                }
                if schema.fields.len() >= 64 {
                    return Err(Error::unsupported("table requires 1..64 columns"));
                }
                bind_timestamp_default(field, context)?;
                let index = match column_position {
                    None => schema.fields.len(),
                    Some(MySQLColumnPosition::First) => 0,
                    Some(MySQLColumnPosition::After(column)) => {
                        field_index(&schema, &column.value)? + 1
                    }
                };
                for (old_index, old) in schema.fields.iter_mut().enumerate().skip(index) {
                    if old.auto_increment && old.sequence_slot.is_none() {
                        old.sequence_slot = Some(old_index);
                    }
                }
                for (_, row) in &mut rows {
                    check_cancel(cancel)?;
                    row.insert(
                        index,
                        if field.default.is_some() {
                            default_assignment(field, context)?
                        } else {
                            Cell::Null
                        },
                    );
                }
                schema.fields.insert(index, field.as_ref().clone());
                for primary in &mut schema.primary {
                    if *primary >= index {
                        *primary += 1;
                    }
                }
                for secondary in &mut schema.indexes {
                    for column in &mut secondary.columns {
                        if *column >= index {
                            *column += 1;
                        }
                    }
                }
                for foreign_key in &mut schema.foreign_keys {
                    for column in &mut foreign_key.columns {
                        if *column >= index {
                            *column += 1;
                        }
                    }
                }
                position = Some(index);
                changed = true;
                rows_changed = true;
            }
            AlterOperation::ModifyColumn {
                column,
                field,
                position: column_position,
                primary,
                default_null,
                indexes,
            } => {
                let old_index = field_index(&schema, column)?;
                crate::foreign_keys::check_modify_definition(
                    &view, &name, &schema, old_index, field,
                )?;
                let old_field = schema.fields[old_index].clone();
                validate_modify_type(&old_field.kind, &field.kind)?;
                if field.auto_increment
                    && !old_field.auto_increment
                    && old_schema.fields.iter().any(|field| field.auto_increment)
                {
                    return Err(Error::unsupported(
                        "adding a second AUTO_INCREMENT column by MODIFY is not implemented",
                    ));
                }
                bind_timestamp_default(field, context)?;
                if old_field.auto_increment && field.auto_increment {
                    field.sequence_slot = old_field
                        .sequence_slot
                        .or_else(|| (column_position.is_some()).then_some(old_index));
                }

                schema.fields.remove(old_index);
                let target = match column_position {
                    None => old_index,
                    Some(MySQLColumnPosition::First) => 0,
                    Some(MySQLColumnPosition::After(column)) => {
                        field_index(&schema, &column.value)? + 1
                    }
                };
                move_column(&mut schema.primary, old_index, target);
                for index in &mut schema.indexes {
                    move_column(&mut index.columns, old_index, target);
                }
                for foreign_key in &mut schema.foreign_keys {
                    move_column(&mut foreign_key.columns, old_index, target);
                }
                let primary_type_changed = schema.primary.contains(&target)
                    && (old_field.kind != field.kind
                        || old_field.float_display != field.float_display);
                if *primary {
                    if !schema.primary.is_empty() {
                        return Err(crate::schema::multiple_primary());
                    }
                    schema.primary = vec![target];
                    primary_changed = true;
                }
                if schema.primary.contains(&target) {
                    if *default_null {
                        return Err(Error::new(
                            1171,
                            "42000",
                            "All parts of a PRIMARY KEY must be NOT NULL; if you need NULL in a key, use UNIQUE instead",
                        ));
                    }
                    field.nullable = false;
                }
                rows_changed |= old_field.kind != field.kind
                    || old_field.float_display != field.float_display
                    || old_index != target
                    || *primary;
                reshape_indexes |= old_field.kind != field.kind
                    || old_field.float_display != field.float_display
                    || old_index != target
                    || !indexes.is_empty();
                primary_changed |= primary_type_changed;
                schema.fields.insert(target, field.as_ref().clone());
                for (_, row) in &mut rows {
                    check_cancel(cancel)?;
                    let value = modify_value(row.remove(old_index), &old_field, field, context)?;
                    row.insert(target, value);
                }
                for index in indexes {
                    if schema.indexes.len() >= 16 {
                        return Err(Error::unsupported(
                            "at most 16 secondary indexes are implemented",
                        ));
                    }
                    index.columns = vec![target];
                    index.id = None;
                    let base = crate::schema::ident(&index.name)?;
                    let mut name = base.clone();
                    let mut suffix = 2;
                    while schema.indexes.iter().any(|old| old.name == name) {
                        name = crate::schema::ident(&format!("{base}_{suffix}"))?;
                        suffix += 1;
                    }
                    index.name = name;
                    schema.indexes.push(index.clone());
                }
                if !schema.fields.iter().any(|field| field.auto_increment) {
                    schema.sequence = None;
                }
                position = Some(target);
                modify_origin = Some(old_index);
                changed = true;
            }
            AlterOperation::DropColumn(column) => {
                let index = schema
                    .fields
                    .iter()
                    .position(|field| field.name == *column)
                    .ok_or_else(|| {
                        Error::new(
                            1091,
                            "42000",
                            format!("Can't DROP '{column}'; check that column/key exists"),
                        )
                    })?;
                if schema.fields.len() == 1 {
                    return Err(Error::new(
                        1113,
                        "42000",
                        "A table must have at least 1 column",
                    ));
                }
                crate::foreign_keys::check_modify(&view, &name, &schema, index)?;
                for (old_index, field) in schema.fields.iter_mut().enumerate().skip(index + 1) {
                    if field.auto_increment && field.sequence_slot.is_none() {
                        field.sequence_slot = Some(old_index);
                    }
                }
                schema.fields.remove(index);
                for (_, row) in &mut rows {
                    check_cancel(cancel)?;
                    row.remove(index);
                }
                if schema.primary.contains(&index) {
                    primary_changed = true;
                }
                schema.primary.retain(|&column| column != index);
                for primary in &mut schema.primary {
                    if *primary > index {
                        *primary -= 1;
                    }
                }
                for secondary in &mut schema.indexes {
                    secondary.columns.retain(|&column| column != index);
                    for column in &mut secondary.columns {
                        if *column > index {
                            *column -= 1;
                        }
                    }
                }
                schema
                    .indexes
                    .retain(|secondary| !secondary.columns.is_empty());
                for foreign_key in &mut schema.foreign_keys {
                    for column in &mut foreign_key.columns {
                        if *column > index {
                            *column -= 1;
                        }
                    }
                }
                if !schema.fields.iter().any(|field| field.auto_increment) {
                    schema.sequence = None;
                }
                position = Some(index);
                changed = true;
                rows_changed = true;
                dropped_column = true;
            }
            AlterOperation::DropIndex(index_name) => {
                let position = schema
                    .indexes
                    .iter()
                    .position(|index| index.name == *index_name)
                    .ok_or_else(|| {
                        Error::new(
                            1091,
                            "42000",
                            format!("Can't DROP '{index_name}'; check that column/key exists"),
                        )
                    })?;
                dropped_indexes.push(schema.indexes.remove(position));
                changed = true;
            }
            AlterOperation::RenameColumn(old, new) => {
                let index = field_index(&schema, old)?;
                if old == new {
                    positions.push(None);
                    modify_origins.push(None);
                    continue;
                }
                if schema.fields.iter().any(|field| field.name == *new) {
                    return Err(Error::new(1060, "42S21", "duplicate column"));
                }
                crate::foreign_keys::check_modify(&view, &name, &schema, index)?;
                schema.fields[index].name = new.clone();
                schema.fields[index].origin_name = None;
                position = Some(index);
                changed = true;
            }
            AlterOperation::AddPrimary(columns) => {
                if !schema.primary.is_empty() {
                    return Err(crate::schema::multiple_primary());
                }
                let primary = crate::schema::primary_columns(&schema.fields, columns)?;
                crate::schema::validate_primary(&schema.fields, &primary)?;
                schema.primary = primary;
                for &column in &schema.primary {
                    schema.fields[column].nullable = false;
                }
                changed = true;
                rows_changed = true;
                primary_changed = true;
            }
            AlterOperation::DropPrimary => {
                if schema.primary.is_empty() {
                    return Err(Error::new(
                        1091,
                        "42000",
                        "Can't DROP 'PRIMARY'; check that column/key exists",
                    ));
                }
                schema.primary.clear();
                changed = true;
                rows_changed = true;
                primary_changed = true;
            }
            AlterOperation::AddForeignKey(constraint) => {
                crate::foreign_keys::bind_constraint(
                    &mut schema,
                    constraint,
                    &view,
                    context.database,
                    &name,
                    false,
                )?;
                changed = true;
            }
            AlterOperation::DropForeignKey(constraint) => {
                let before = schema.foreign_keys.len();
                schema.foreign_keys.retain(|key| key.name != *constraint);
                if before == schema.foreign_keys.len() {
                    return Err(Error::new(
                        20101,
                        "HY000",
                        format!("Can't DROP '{constraint}'; check that column/key exists"),
                    ));
                }
                changed = true;
            }
        }
        positions.push(position);
        modify_origins.push(modify_origin);
    }
    if !changed {
        return Ok(Reply::default());
    }
    if column_table.is_some() {
        validate_column_schema(&schema)?;
    }
    crate::schema::validate_primary(&schema.fields, &schema.primary)?;
    for index in &mut schema.indexes {
        if (rows_changed || !dropped_indexes.is_empty())
            && matches!(index.algorithm, IndexAlgorithm::FulltextRun { .. })
        {
            // The old posting prefix is discarded below.
            index.algorithm = IndexAlgorithm::Fulltext;
        }
        if index.shares_primary() && !index.matches_primary(&schema.fields, &schema.primary) {
            index.algorithm = IndexAlgorithm::Default;
            reshape_indexes = true;
        }
    }
    crate::foreign_keys::validate_dependencies(&view, &name, &schema)?;
    if !schema.foreign_keys.is_empty() {
        let final_rows = rows.iter().map(|(_, row)| row.clone()).collect::<Vec<_>>();
        crate::foreign_keys::validate_rows(&view, &name, &schema, &final_rows, cancel)?;
    }

    if rows_changed {
        for index in schema
            .indexes
            .iter()
            .filter(|index| crate::fulltext::json::needs_validation(&schema, index))
        {
            if index.columns.iter().any(|&column| {
                let kind = &schema.fields[column].kind;
                *kind != Kind::Json && !kind.is_text()
            }) {
                return Err(Error::unsupported(
                    "FULLTEXT json requires JSON or text columns",
                ));
            }
            for (_, row) in &rows {
                check_cancel(cancel)?;
                crate::fulltext::json::validate_document(index, row, cancel)?;
            }
        }
    }

    if primary_changed {
        let mut keys = HashSet::new();
        for (position, (key, row)) in rows.iter_mut().enumerate() {
            check_cancel(cancel)?;
            if schema.primary.is_empty() {
                *key = row_key(
                    &view.key(&name),
                    i64::try_from(position + 1).map_err(storage)?,
                );
            } else {
                for &column in &schema.primary {
                    if row[column] == Cell::Null {
                        coerce(Cell::Null, &schema.fields[column])?;
                    }
                }
                let new_key = primary_row_key(&view.key(&name), &schema, row)?;
                if !keys.insert(new_key.clone()) {
                    return Err(duplicate_primary(&schema, row)?);
                }
                *key = new_key;
            }
        }
    }

    let changes = operations
        .iter()
        .zip(positions)
        .zip(modify_origins)
        .filter_map(|((operation, position), modify_origin)| {
            let position = position?;
            match operation {
                AlterOperation::AddColumn(field, _) => {
                    Some((position, crate::views::ColumnChange::Add(field)))
                }
                AlterOperation::ModifyColumn { field, .. } => Some((
                    position,
                    crate::views::ColumnChange::Modify {
                        from: modify_origin.expect("MODIFY origin"),
                        field,
                    },
                )),
                AlterOperation::DropColumn(_) => Some((position, crate::views::ColumnChange::Drop)),
                AlterOperation::RenameColumn(_, new) => {
                    Some((position, crate::views::ColumnChange::Rename(new)))
                }
                _ => None,
            }
        })
        .collect::<Vec<_>>();
    let affected_views = crate::views::altered_column_schemas(
        &view,
        context.tenant,
        &name,
        &changes,
        &schema,
        cancel,
    )?;
    let column_alter_ids = if column_table.is_some() && !rows.is_empty() {
        Some(crate::object_ids::reserve_column_ids_in(
            tx,
            crate::object_ids::ColumnIdKind::Row,
            rows.len() as u64,
        )?)
    } else {
        None
    };
    if let Some(ids) = column_alter_ids.as_ref()
        && schema.primary.is_empty()
        && (!old_schema.indexes.is_empty() || !schema.indexes.is_empty())
    {
        let table_key = view.key(&name);
        for ((key, _), row_id) in rows.iter_mut().zip(ids.clone()) {
            *key = row_key(&table_key, row_id as i64);
        }
        reshape_indexes = true;
    }
    let index_changes = if dropped_column || primary_changed || reshape_indexes {
        crate::indexes::prepare_reshape(
            tx,
            &view.key(&name),
            &old_schema,
            &schema,
            &old_rows,
            &rows,
            cancel,
        )?
    } else {
        None
    };
    if !old_schema.fields.iter().any(|field| field.auto_increment)
        && schema.fields.iter().any(|field| field.auto_increment)
    {
        let mut starts = HashMap::new();
        for (index, _) in schema
            .fields
            .iter()
            .enumerate()
            .filter(|(_, f)| f.auto_increment)
        {
            let high = rows
                .iter()
                .filter_map(|(_, row)| match row.get(index) {
                    Some(Cell::Int(value)) if *value > 0 => Some(*value as u64),
                    Some(Cell::UInt(value)) => Some(*value),
                    _ => None,
                })
                .max()
                .unwrap_or(0);
            starts.insert(
                index,
                high.checked_add(1).ok_or_else(|| {
                    Error::new(1690, "22003", "AUTO_INCREMENT value out of range")
                })?,
            );
        }
        sequences.create_with_starts(
            tx,
            &mut schema,
            context.auto_increment_offset,
            Some(&starts),
        )?;
    }
    let append_private = private_table.filter(|_| private_rekey.is_none());
    if append_private.is_none()
        && let Some((tenant, old_column_schema)) = &column_table
    {
        let old_id = old_column_schema
            .id
            .ok_or_else(|| storage("missing relation identity"))?;
        crate::storage::column_catalog::detach(tx, *tenant, old_id).map_err(storage)?;
        schema.id = None;
        schema.primary_id = None;
    }
    crate::object_ids::initialize_schema(
        tx,
        &view.key(name.split('.').next().unwrap()),
        &mut schema,
    )?;
    if let Some(id) = append_private {
        crate::storage::column_catalog::append_private_column(
            tx,
            context.tenant,
            id,
            schema
                .fields
                .last()
                .ok_or_else(|| storage("missing appended column"))?,
        )
        .map_err(storage)?;
    } else if let Some((tenant, _)) = &column_table {
        let id = schema.id.ok_or_else(|| storage("missing table identity"))?;
        let column_schema = crate::storage::column_catalog::SchemaVersion::new(
            1,
            schema.fields.clone(),
            schema.indexes.clone(),
        )
        .map_err(storage)?;
        crate::storage::column_catalog::create(tx, *tenant, id, &column_schema).map_err(storage)?;
        crate::storage::column_catalog::activate_new_table(tx, *tenant, id).map_err(storage)?;
        if let Some(previous) = private_rekey {
            tx.drop_new_column_table(*tenant, previous)
                .map_err(storage)?;
            tx.record_new_column_table(*tenant, id);
        } else if let Some(old_id) = old_schema.id.filter(|old| *old != id) {
            // The committed snapshot still names the old identity. Retire it
            // and publish the replacement as a private table so later
            // statements in this transaction read the staged rows.
            tx.forget_column_pending_table(*tenant, old_id)
                .map_err(storage)?;
            tx.retire_column_table(*tenant, old_id).map_err(storage)?;
            tx.record_new_column_table(*tenant, id);
        }
        if !rows.is_empty() {
            let index = crate::storage::column_primary_index(&schema)?;
            let primary_kinds = schema
                .primary
                .iter()
                .map(|&i| schema.fields[i].kind.clone())
                .collect::<Vec<_>>();
            let ids = column_alter_ids.expect("column alter row ids reserved above");
            for ((_, row), row_id) in rows.iter().zip(ids) {
                check_cancel(cancel)?;
                let sort_key = if schema.primary.is_empty() {
                    crate::storage::column_format::sort_key_field(
                        &Kind::Uint64,
                        &Cell::UInt(row_id),
                    )?
                } else {
                    let values = schema
                        .primary
                        .iter()
                        .map(|&i| row[i].clone())
                        .collect::<Vec<_>>();
                    crate::storage::column_format::sort_key(&primary_kinds, &values)?
                };
                tx.stage_column_row(
                    *tenant,
                    id,
                    index,
                    crate::storage::column_layout::RowMutation {
                        row_id,
                        expected: None,
                        sort_key,
                        row: Some(row.clone()),
                    },
                )
                .map_err(|error| Error::resource(&format!("column write set: {error}")))?;
            }
        }
        if rows_changed {
            #[cfg(test)]
            crate::ownership::checkpoint("alter_rows_written")?;
        }
    }
    let data = serde_json::to_vec(&schema).map_err(storage)?;
    check_cancel(cancel)?;

    let mut catalog = tx.open_table(CATALOG).map_err(storage)?;
    catalog
        .insert(view.key(&name).as_str(), data.as_slice())
        .map_err(storage)?;
    for (key, value) in affected_views {
        catalog
            .insert(key.as_str(), value.as_slice())
            .map_err(storage)?;
    }
    drop(catalog);
    #[cfg(test)]
    crate::ownership::checkpoint("alter_catalog_written")?;
    if dropped_column || primary_changed || reshape_indexes {
        crate::indexes::apply(tx, index_changes)?;
    } else {
        for index in &dropped_indexes {
            crate::indexes::cleanup_index(tx, &view.key(&name), index)?;
        }
    }
    if rows_changed || !dropped_indexes.is_empty() {
        for index in old_schema
            .indexes
            .iter()
            .filter(|index| index.is_fulltext())
        {
            crate::fulltext::postings::cleanup_index(tx, &view.key(&name), index)?;
        }
    }
    if dropped_column || primary_changed || reshape_indexes || !dropped_indexes.is_empty() {
        #[cfg(test)]
        crate::ownership::checkpoint("alter_indexes_written")?;
    }
    Ok(Reply::default())
}
