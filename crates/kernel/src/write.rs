use crate::context::{EvalContext, OuterColumn};
use crate::expr::{eval, truth};
use crate::schema::{coerce, field_index, has_variable_vector, schema, table_name};
use crate::sql::{Command, relation};
use crate::storage::{CATALOG, DATABASES, FORMAT, ROWS, RowIdLane, View, next_row_id, row_key};
use crate::types::*;
use redb::{ReadableTable, WriteTransaction};
use sqlparser::ast::*;
use std::{
    collections::{BTreeMap, HashSet},
    fmt::Write,
    sync::atomic::AtomicBool,
};

fn protect_system_database(view: &View<'_>, database: &str) -> Result<()> {
    if view.virtual_system_database(database)? {
        return Err(Error::new(
            20101,
            "HY000",
            "internal error: do not have privilege to execute the statement",
        ));
    }
    Ok(())
}

pub(crate) fn protect_system_table(view: &View<'_>, name: &str) -> Result<()> {
    protect_system_database(view, name.split('.').next().unwrap_or_default())
}

fn default_assignment(field: &Field, context: EvalContext<'_>) -> Result<Cell> {
    match &field.default {
        Some(default) if default.sql == "current_timestamp" => {
            let Kind::Timestamp(scale) = field.kind else {
                return Err(storage("invalid CURRENT_TIMESTAMP default"));
            };
            let Cell::DateTime(utc) =
                crate::temporal_conversion::utc_timestamp(context.statement_time, scale)?
            else {
                unreachable!()
            };
            let local = crate::timestamp::display(&utc, context.time_zone)?;
            crate::timestamp::assignment(Cell::Text(local), scale, context.time_zone)
        }
        Some(default) => Ok(default.value.clone()),
        None if field.nullable || field.auto_increment => Ok(Cell::Null),
        None => Err(Error::new(
            20301,
            "HY000",
            format!(
                "invalid input: invalid default value for column '{}'",
                field.name
            ),
        )),
    }
}

fn coerce_in_session(value: Cell, field: &Field, context: EvalContext<'_>) -> Result<Cell> {
    if let Kind::Timestamp(scale) = field.kind
        && value != Cell::Null
    {
        crate::timestamp::assignment(value, scale, context.time_zone)
    } else {
        coerce(value, field)
    }
}

fn bind_timestamp_default(field: &mut Field, context: EvalContext<'_>) -> Result<()> {
    if let Kind::Timestamp(scale) = field.kind
        && let Some(default) = &mut field.default
        && default.sql != "current_timestamp"
    {
        default.value =
            crate::timestamp::assignment(default.value.clone(), scale, context.time_zone)?;
    }
    Ok(())
}

fn creation_time(context: EvalContext<'_>) -> Result<String> {
    let now = crate::temporal_conversion::utc_timestamp(context.statement_time, 0)?;
    let Cell::Timestamp(value) =
        crate::timestamp::assignment(now, 0, &crate::time_zone::TimeZone::utc())?
    else {
        unreachable!()
    };
    Ok(value)
}

fn assignment(
    expr: &Expr,
    field: &Field,
    schema: Option<&Schema>,
    row: &[Cell],
    context: EvalContext<'_>,
) -> Result<Cell> {
    if crate::schema::is_default(expr) {
        return default_assignment(field, context);
    }
    if field.kind.is_binary() || field.kind.is_text() {
        let input = crate::bind::validate_string_conversion(expr, schema, context)?;
        crate::string_cast::validate(&input, field.kind.clone())?;
        if field.kind.is_text()
            && schema.is_none()
            && matches!(expr, Expr::Value(Value::Number(..)))
        {
            // SetInsertValueString preserves direct numeric spelling instead
            // of first rounding it through the general DECIMAL/DOUBLE path.
            return crate::string_cast::insert_text(
                expr,
                Cell::Null,
                &input,
                &field.kind,
                context.time_zone,
            );
        }
        let value = crate::string_functions::expansion_value(expr, &|expr| {
            eval(expr, schema, row, context)
        })?;
        if field.kind.is_text() && schema.is_none() {
            return crate::string_cast::insert_text(
                expr,
                value,
                &input,
                &field.kind,
                context.time_zone,
            );
        }
        // Already bound against the actual schema. Binding without a row
        // schema identifies scalar constants without evaluating them again.
        let column = crate::bind::validate_expr(expr, None).is_err();
        return crate::string_cast::convert_assignment(
            value,
            &input,
            &field.kind,
            context.time_zone,
            column,
        );
    }
    if (field.kind.is_integer() || matches!(field.kind, Kind::Float | Kind::Float32))
        && let Some(value) = crate::string_functions::binary_number(expr)
    {
        return crate::numeric_cast::cast(value?, &field.kind);
    }
    if field.kind == Kind::Uint64
        && let Some(value) = crate::decimal::literal(expr)
        && !value.contains(['.', 'e', 'E'])
    {
        return value.parse().map(Cell::UInt).map_err(|_| {
            Error::new(
                1690,
                "22001",
                format!("data out of range: data type uint64, value '{value}'"),
            )
        });
    }
    if matches!(field.kind, Kind::Decimal(..) | Kind::Time(_))
        && let Some(value) = crate::decimal::literal(expr)
    {
        return Ok(Cell::Decimal(value));
    }
    eval(expr, schema, row, context)
}

pub(crate) fn insert_columns(insert: &Insert, schema: &Schema) -> Result<Vec<usize>> {
    let indices = if insert.columns.is_empty() {
        (0..schema.fields.len()).collect::<Vec<_>>()
    } else {
        insert
            .columns
            .iter()
            .map(|i| field_index(schema, &i.value))
            .collect::<Result<Vec<_>>>()?
    };
    if indices.iter().copied().collect::<HashSet<_>>().len() != indices.len() {
        return Err(bad("duplicate INSERT column"));
    }
    if let Some(query) = &insert.source
        && let SetExpr::Values(values) = query.body.as_ref()
    {
        let all_default = values.rows.first().is_some_and(Vec::is_empty);
        for (row, values) in values.rows.iter().enumerate() {
            if (all_default && !values.is_empty())
                || (!all_default && values.len() != indices.len())
            {
                return Err(value_count(row + 1));
            }
        }
        if all_default && !insert.columns.is_empty() {
            return Err(Error::new(
                20301,
                "HY000",
                "invalid input: insert values does not match the number of columns",
            ));
        }
    }
    Ok(indices)
}

fn update_assignments<'a>(
    assignments: &'a [Assignment],
    schema: &Schema,
    context: EvalContext<'_>,
) -> Result<Vec<(usize, &'a Expr)>> {
    let mut targets = HashSet::new();
    let mut bound = Vec::with_capacity(assignments.len());
    for assignment in assignments {
        check_cancel(context.cancel)?;
        let AssignmentTarget::ColumnName(name) = &assignment.target else {
            return Err(Error::unsupported("tuple assignment is not implemented"));
        };
        if name.0.len() != 1 {
            return Err(Error::unsupported(
                "qualified assignment is not implemented",
            ));
        }
        let index = field_index(schema, &name.0[0].value)?;
        let field = &schema.fields[index];
        if field.auto_increment || !targets.insert(index) {
            return Err(Error::unsupported(
                "primary-key/auto-increment updates or duplicate assignments are not implemented",
            ));
        }
        if crate::schema::is_default(&assignment.value) {
            default_assignment(field, context)?;
        } else {
            let kind = if field.kind.is_text() || field.kind.is_binary() {
                let input = crate::bind::validate_string_conversion(
                    &assignment.value,
                    Some(schema),
                    context,
                )?;
                crate::string_cast::validate(&input, field.kind.clone())?
            } else {
                crate::bind::validate_expr_in(&assignment.value, Some(schema), context)?
            };
            if matches!(field.kind, Kind::Decimal(..))
                && matches!(kind, Kind::Float | Kind::Float32)
                && crate::decimal::literal(&assignment.value).is_none()
            {
                return Err(Error::unsupported(
                    "DECIMAL assignment from floating expression is not implemented",
                ));
            }
        }
        bound.push((index, &assignment.value));
    }
    Ok(bound)
}

fn dml_schema<'a>(
    command: &'a Command,
    view: &View<'_>,
    context: EvalContext<'_>,
) -> Result<(String, Schema, Option<&'a Expr>, Vec<OuterColumn>)> {
    let (name, selection) = match command {
        Command::Insert(insert, _) => (table_name(&insert.table_name, context.database)?, None),
        Command::Update(
            Statement::Update {
                table, selection, ..
            },
            _,
            _,
        ) => (
            table_name(relation(table)?, context.database)?,
            selection.as_ref(),
        ),
        Command::Delete(delete, _) => {
            let FromTable::WithFromKeyword(from) = &delete.from else {
                unreachable!()
            };
            (
                table_name(relation(&from[0])?, context.database)?,
                delete.selection.as_ref(),
            )
        }
        _ => return Err(Error::unsupported("write statement is not implemented")),
    };
    protect_system_table(view, &name)?;
    let schema = view.schema(&name)?;
    if schema.view {
        return Err(Error::unsupported(
            "writes through views are not implemented",
        ));
    }
    let scope_columns = crate::relation_bind::write_scope_columns(command, &schema)?;
    Ok((name, schema, selection, scope_columns))
}

fn insert_assignments(
    insert: &Insert,
    schema: &Schema,
    context: EvalContext<'_>,
) -> Result<Vec<usize>> {
    let columns = insert_columns(insert, schema)?;
    if let Some(source) = &insert.source
        && let SetExpr::Values(values) = source.body.as_ref()
    {
        for row in &values.rows {
            check_cancel(context.cancel)?;
            for (expr, index) in row.iter().zip(&columns) {
                let field = &schema.fields[*index];
                if crate::schema::is_default(expr) {
                    default_assignment(field, context)?;
                } else if field.kind.is_text() || field.kind.is_binary() {
                    let input = crate::bind::validate_string_conversion(expr, None, context)?;
                    crate::string_cast::validate(&input, field.kind.clone())?;
                } else {
                    crate::bind::validate_expr_in(expr, None, context)?;
                }
            }
        }
    }
    Ok(columns)
}

/// Bind prepared DML without evaluating values, scanning rows or opening a write transaction.
/// Qualified names must already have passed relation_bind::write.
pub(crate) fn validate_prepare(
    command: &Command,
    view: &View<'_>,
    context: EvalContext<'_>,
) -> Result<()> {
    if !matches!(
        command,
        Command::Insert(..) | Command::Update(..) | Command::Delete(..)
    ) {
        return Ok(());
    }
    check_cancel(context.cancel)?;
    let (_, schema, selection, scope_columns) = dml_schema(command, view, context)?;
    let context = EvalContext {
        scope_columns: Some(&scope_columns),
        ..context
    };
    if let Some(selection) = selection {
        crate::bind::validate_predicate_in(selection, Some(&schema), context)?;
    }
    match command {
        Command::Insert(insert, _) => {
            insert_assignments(insert, &schema, context)?;
        }
        Command::Update(Statement::Update { assignments, .. }, limit, _) => {
            update_assignments(assignments, &schema, context)?;
            if let Some(limit) = limit {
                crate::bind::validate_expr_in(
                    limit,
                    None,
                    EvalContext {
                        subqueries: None,
                        ..context
                    },
                )?;
            }
        }
        Command::Delete(..) => (),
        _ => unreachable!(),
    }
    Ok(())
}

pub(crate) fn value_count(row: usize) -> Error {
    Error::new(
        1136,
        "21S01",
        format!("Column count doesn't match value count at row {row}"),
    )
}

fn primary_id(value: &Cell, field: &Field) -> Result<i64> {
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

fn encoded_primary_row_key(table: &str, schema: &Schema, row: &[Cell]) -> Result<String> {
    fn variable(bytes: &mut Vec<u8>, tag: u8, value: &[u8]) -> Result<()> {
        bytes.push(tag);
        bytes.extend_from_slice(&u64::try_from(value.len()).map_err(storage)?.to_be_bytes());
        bytes.extend_from_slice(value);
        Ok(())
    }

    let mut bytes = Vec::new();
    for &column in &schema.primary {
        let value = row
            .get(column)
            .ok_or_else(|| storage("invalid primary column"))?;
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

fn primary_row_key(table: &str, schema: &Schema, row: &[Cell]) -> Result<String> {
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
    encoded_primary_row_key(table, schema, row)
}

fn primary_value(value: &Cell, field: &Field) -> Result<String> {
    Ok(match (value, &field.kind) {
        (Cell::Int(value), Kind::Bool) => (value != &0).to_string(),
        (Cell::Int(value), _) => value.to_string(),
        (Cell::UInt(value), _) => value.to_string(),
        (Cell::Float(value), _) => value.to_string(),
        (Cell::Decimal(value) | Cell::Date(value) | Cell::Text(value), _) => value.clone(),
        (Cell::Time(value), Kind::Time(scale)) => crate::time::format(*value, *scale),
        (Cell::DateTime(value), Kind::DateTime(scale))
        | (Cell::Timestamp(value), Kind::Timestamp(scale)) => {
            let length = 19 + if *scale == 0 { 0 } else { 1 + scale };
            value
                .get(..length)
                .ok_or_else(|| storage("invalid primary date/time"))?
                .to_owned()
        }
        (Cell::Binary(value), _) => String::from_utf8_lossy(value).into_owned(),
        _ => return Err(storage("invalid primary value")),
    })
}

fn duplicate_primary(schema: &Schema, row: &[Cell]) -> Result<Error> {
    let values = schema
        .primary
        .iter()
        .map(|&column| primary_value(&row[column], &schema.fields[column]))
        .collect::<Result<Vec<_>>>()?;
    let columns = schema
        .primary
        .iter()
        .map(|&column| schema.fields[column].name.as_str())
        .collect::<Vec<_>>();
    let (value, columns) = if columns.len() == 1 {
        (values[0].clone(), columns[0].to_owned())
    } else {
        (
            format!("({})", values.join(",")),
            format!("({})", columns.join(",")),
        )
    };
    Ok(Error::new(
        1062,
        "23000",
        format!("Duplicate entry '{value}' for key '{columns}'"),
    ))
}

#[cfg(test)]
#[path = "write_tests.rs"]
mod tests;

pub(crate) enum FormatFeature {
    PersistedType,
}

fn require_hyphen_format(
    tx: &WriteTransaction,
    initialize_format: fn(&WriteTransaction, FormatFeature) -> Result<()>,
) -> Result<()> {
    initialize_format(tx, FormatFeature::PersistedType)?;
    let mut format = tx.open_table(FORMAT).map_err(storage)?;
    let version = format
        .get("version")
        .map_err(storage)?
        .map_or(1, |value| value.value());
    format.insert("version", version.max(50)).map_err(storage)?;
    Ok(())
}

fn require_unicode_name_format(
    tx: &WriteTransaction,
    initialize_format: fn(&WriteTransaction, FormatFeature) -> Result<()>,
) -> Result<()> {
    initialize_format(tx, FormatFeature::PersistedType)?;
    crate::indexes::initialize(tx)?;
    let mut format = tx.open_table(FORMAT).map_err(storage)?;
    let version = format
        .get("version")
        .map_err(storage)?
        .map_or(1, |value| value.value());
    format.insert("version", version.max(63)).map_err(storage)?;
    #[cfg(test)]
    crate::ownership::checkpoint("unicode_name_format_written")?;
    Ok(())
}

fn alter_primary(
    tx: &WriteTransaction,
    context: EvalContext<'_>,
    object: &ObjectName,
    add: Option<(&[String], bool)>,
    cancel: &AtomicBool,
    initialize_format: fn(&WriteTransaction, FormatFeature) -> Result<()>,
) -> Result<Reply> {
    let view = View::Write(tx, context.tenant, None);
    let name = table_name(object, context.database)?;
    protect_system_table(&view, &name)?;
    view.database_exists(name.split('.').next().unwrap())?;
    let old_schema = view.schema(&name)?;
    if old_schema.view {
        return Err(Error::new(
            20101,
            "HY000",
            "internal error: do not have privilege to execute the statement",
        ));
    }
    let replace = add.is_some_and(|(_, replace)| replace);
    if (add.is_none() || replace) && old_schema.primary.is_empty() {
        return Err(Error::new(
            1091,
            "42000",
            "Can't DROP 'PRIMARY'; check that column/key exists",
        ));
    }
    if add.is_some_and(|(_, replace)| !replace) && !old_schema.primary.is_empty() {
        return Err(crate::schema::multiple_primary());
    }
    let primary = if let Some((columns, _)) = add {
        let primary = crate::schema::primary_columns(&old_schema.fields, columns)?;
        crate::schema::validate_primary(&old_schema.fields, &primary)?;
        primary
    } else {
        Vec::new()
    };
    let mut schema = old_schema.clone();
    schema.primary = primary;
    for &column in &schema.primary {
        schema.fields[column].nullable = false;
    }

    let old_rows = view.rows(&name, cancel, None)?;
    let mut new_rows = Vec::with_capacity(old_rows.len());
    let mut keys = HashSet::new();
    let mut size = 0usize;
    for (position, (key, row)) in old_rows.iter().enumerate() {
        check_cancel(cancel)?;
        if row.len() != schema.fields.len() {
            return Err(storage("row does not match schema"));
        }
        for &column in &schema.primary {
            if row[column] == Cell::Null {
                coerce(Cell::Null, &schema.fields[column])?;
            }
        }
        let new_key = if schema.primary.is_empty() {
            // MO replaces the dropped primary with its hidden fake identity.
            // Sequential append-lane IDs preserve scan order and let the next
            // INSERT derive its identity from the rewritten maximum.
            row_key(
                &view.key(&name),
                i64::try_from(position + 1).map_err(storage)?,
            )
        } else {
            let new_key = primary_row_key(&view.key(&name), &schema, row)?;
            if !keys.insert(new_key.clone()) {
                return Err(duplicate_primary(&schema, row)?);
            }
            new_key
        };
        size = size
            .saturating_add(key.len())
            .saturating_add(new_key.len())
            .saturating_add(serde_json::to_vec(row).map_err(storage)?.len());
        if size > MAX_SCAN {
            return Err(Error::resource(
                "ALTER TABLE exceeds local-alpha write budget",
            ));
        }
        new_rows.push((new_key, row.clone()));
    }
    let index_changes = crate::indexes::prepare_reshape(
        tx,
        &view.key(&name),
        &old_schema,
        &schema,
        &old_rows,
        &new_rows,
        cancel,
    )?;
    crate::object_ids::initialize_schema(
        tx,
        &view.key(name.split('.').next().unwrap()),
        &mut schema,
    )?;
    let data = serde_json::to_vec(&schema).map_err(storage)?;
    let new_rows = new_rows
        .into_iter()
        .map(|(key, row)| Ok((key, serde_json::to_vec(&row).map_err(storage)?)))
        .collect::<Result<Vec<_>>>()?;
    check_cancel(cancel)?;
    if schema.extended_primary_format() {
        initialize_format(tx, FormatFeature::PersistedType)?;
        crate::indexes::initialize(tx)?;
        let mut format = tx.open_table(FORMAT).map_err(storage)?;
        let version = format
            .get("version")
            .map_err(storage)?
            .map_or(1, |value| value.value());
        format.insert("version", version.max(65)).map_err(storage)?;
    }
    tx.open_table(CATALOG)
        .map_err(storage)?
        .insert(view.key(&name).as_str(), data.as_slice())
        .map_err(storage)?;
    #[cfg(test)]
    crate::ownership::checkpoint("alter_catalog_written")?;
    let mut rows = tx.open_table(ROWS).map_err(storage)?;
    for (key, _) in old_rows {
        rows.remove(key.as_str()).map_err(storage)?;
    }
    for (key, value) in new_rows {
        rows.insert(key.as_str(), value.as_slice())
            .map_err(storage)?;
    }
    drop(rows);
    #[cfg(test)]
    crate::ownership::checkpoint("alter_rows_written")?;
    crate::indexes::apply(tx, index_changes)?;
    #[cfg(test)]
    crate::ownership::checkpoint("alter_indexes_written")?;
    Ok(Reply::default())
}

pub(crate) fn execute(
    (command, selected_rows): (Command, Option<Vec<Row>>),
    tx: &WriteTransaction,
    context: EvalContext<'_>,
    cancel: &AtomicBool,
    sequences: &crate::sequences::Sequences,
    creator: &crate::views::Creator,
    initialize_format: fn(&WriteTransaction, FormatFeature) -> Result<()>,
) -> Result<Reply> {
    let database = context.database;
    let role = creator.role;
    let view = View::Write(tx, context.tenant, None);
    match command {
        Command::DropDatabase(name, if_exists) => {
            if name == "default" {
                return Err(Error::unsupported(
                    "local-alpha built-in default database cannot be dropped",
                ));
            }
            protect_system_database(&view, &name)?;
            if let Err(error) = view.database_exists(&name) {
                return if error.code == 1049 && if_exists {
                    Ok(Reply::default())
                } else if error.code == 1049 {
                    Err(Error::new(
                        1008,
                        "HY000",
                        format!("Can't drop database '{name}'; database doesn't exist"),
                    ))
                } else {
                    Err(error)
                };
            }
            let tables = view.tables(&name)?;
            let start = view.key(&format!("{name}."));
            let end = view.key(&format!("{name}/"));
            check_cancel(cancel)?;
            // Once mutation starts, finish without cancellation; storage failures
            // discard the whole write transaction at the session boundary.
            tx.open_table(ROWS)
                .map_err(storage)?
                .retain_in(start.as_str()..end.as_str(), |_, _| false)
                .map_err(storage)?;
            #[cfg(test)]
            crate::ownership::checkpoint("cleanup_rows_removed")?;
            crate::indexes::cleanup_range(tx, &start, &end)?;
            #[cfg(test)]
            crate::ownership::checkpoint("cleanup_indexes_removed")?;
            let mut catalog = tx.open_table(CATALOG).map_err(storage)?;
            for table in tables {
                catalog
                    .remove(view.key(&format!("{name}.{table}")).as_str())
                    .map_err(storage)?;
            }
            drop(catalog);
            let database_key = view.key(&name);
            tx.open_table(DATABASES)
                .map_err(storage)?
                .remove(database_key.as_str())
                .map_err(storage)?;
            crate::object_ids::remove_database(tx, &database_key)?;
            // Once DDL mutation starts, finish related metadata cleanup before
            // observing cancellation; otherwise an explicit transaction could
            // retain grants for a deleted and subsequently recreated object.
            let finish_cleanup = AtomicBool::new(false);
            crate::ownership::remove_database(tx, context.tenant, &name, &finish_cleanup)?;
            crate::database_privileges::remove_database(tx, context.tenant, &name)?;
            crate::table_privileges::remove_database(tx, context.tenant, &name, &finish_cleanup)?;
            crate::views::remove_database(tx, context.tenant, &name)?;
            #[cfg(test)]
            crate::ownership::checkpoint("database_grants_removed")?;
            Ok(Reply::default())
        }
        Command::CreateDatabase(name, if_not_exists) => {
            if view.virtual_system_database(&name)? {
                return if if_not_exists {
                    Ok(Reply::default())
                } else {
                    Err(Error::new(1007, "HY000", "database already exists"))
                };
            }
            // Database metadata is part of the same durable redb transaction.
            let dbs = tx.open_table(DATABASES).map_err(storage)?;
            let key = view.key(&name);
            if dbs.get(key.as_str()).map_err(storage)?.is_some() {
                return if if_not_exists {
                    Ok(Reply::default())
                } else {
                    Err(Error::new(1007, "HY000", "database already exists"))
                };
            }
            drop(dbs);
            if name.contains('-') {
                require_hyphen_format(tx, initialize_format)?;
            }
            if !name.is_ascii() {
                require_unicode_name_format(tx, initialize_format)?;
            }
            crate::object_ids::create_database(tx, &key)?;
            crate::ownership::record(tx, context.tenant, &name, role)?;
            Ok(Reply::default())
        }
        Command::Create(mut create, extracted_index_options, inferred_schema) => {
            let name = table_name(&create.name, database)?;
            protect_system_table(&view, &name)?;
            view.database_exists(name.split('.').next().unwrap())?;
            let mut catalog = tx.open_table(CATALOG).map_err(storage)?;
            let key = view.key(&name);
            if catalog.get(key.as_str()).map_err(storage)?.is_some() {
                if create.if_not_exists {
                    return Ok(Reply::default());
                }
                return Err(Error::new(
                    1050,
                    "42S01",
                    format!("table {} already exists", name.rsplit('.').next().unwrap()),
                ));
            }
            let mut schema = match inferred_schema {
                Some(schema) => schema,
                None => schema(&create, true, &extracted_index_options)?,
            };
            schema.created_time = Some(creation_time(context)?);
            for field in &mut schema.fields {
                bind_timestamp_default(field, context)?;
            }
            if schema.fields.iter().any(|f| f.auto_increment) {
                sequences.create(
                    tx,
                    &mut schema,
                    u64::from(create.auto_increment_offset.unwrap_or(1)).max(1),
                )?;
            }
            crate::object_ids::initialize_schema(
                tx,
                &view.key(name.split('.').next().unwrap()),
                &mut schema,
            )?;
            let data = serde_json::to_vec(&schema).map_err(storage)?;
            let required = schema
                .fields
                .iter()
                .map(|f| match f.kind {
                    Kind::Binary | Kind::FixedBinary(_) | Kind::Varbinary(_) | Kind::Blob => 61,
                    Kind::Time(_) => 60,
                    Kind::Json => 57,
                    Kind::Uint64 => 56,
                    Kind::Bool => 55,
                    Kind::Timestamp(_) => 54,
                    Kind::DateTime(_) => 52,
                    Kind::Date => 51,
                    Kind::Decimal(..) => 49,
                    Kind::Char(_) => 48,
                    Kind::Uint32 | Kind::Int24 | Kind::Uint24 => 47,
                    Kind::Int8 | Kind::Uint8 | Kind::Int16 | Kind::Uint16 => 46,
                    Kind::Float32 => 6,
                    Kind::Varchar(_) => 4,
                    Kind::Vector64(_) => 2,
                    _ => 1,
                })
                .max()
                .unwrap_or(1)
                .max(if schema.sequence.is_some() { 3 } else { 1 })
                .max(if schema.created_time.is_some() { 67 } else { 1 })
                .max(
                    if schema
                        .fields
                        .iter()
                        .any(|field| field.float_display.is_some())
                    {
                        64
                    } else {
                        1
                    },
                )
                .max(if schema.fields.iter().any(|f| !f.comment.is_empty()) {
                    62
                } else {
                    1
                })
                .max(if schema.indexes.is_empty() { 1 } else { 58 })
                .max(if schema.extended_primary_format() {
                    65
                } else {
                    1
                })
                .max(
                    if schema.fields.iter().any(|field| field.default.is_some()) {
                        53
                    } else {
                        1
                    },
                );
            if required >= 46 {
                initialize_format(tx, FormatFeature::PersistedType)?;
            }
            // Every format from v58 onward requires the secondary-index table,
            // even when this particular schema has no indexes.
            if required >= 58 {
                crate::indexes::initialize(tx)?;
            }
            if required > 1 {
                // Atomically prevent older readers from opening an unknown value/schema type.
                // Existing rows need no rewrite; the minimum reader is never downgraded.
                let mut format = tx.open_table(FORMAT).map_err(storage)?;
                let version = format
                    .get("version")
                    .map_err(storage)?
                    .map(|v| v.value())
                    .unwrap_or(1);
                format
                    .insert("version", version.max(required))
                    .map_err(storage)?;
            }
            if name.contains('-') || schema.fields.iter().any(|field| field.name.contains('-')) {
                require_hyphen_format(tx, initialize_format)?;
            }
            if !name.is_ascii()
                || schema.fields.iter().any(|field| !field.name.is_ascii())
                || schema.indexes.iter().any(|index| !index.name.is_ascii())
            {
                require_unicode_name_format(tx, initialize_format)?;
            }
            catalog
                .insert(key.as_str(), data.as_slice())
                .map_err(storage)?;
            drop(catalog);
            #[cfg(test)]
            if !schema.indexes.is_empty() {
                crate::ownership::checkpoint("index_catalog_written")?;
            }
            #[cfg(test)]
            if schema.fields.iter().any(|field| !field.comment.is_empty()) {
                crate::ownership::checkpoint("column_comment_catalog_written")?;
            }
            crate::ownership::record(tx, context.tenant, &name, role)?;
            if let Some(query) = create.query.take() {
                let insert = Insert {
                    or: None,
                    ignore: false,
                    into: true,
                    table_name: create.name.clone(),
                    table_alias: None,
                    columns: Vec::new(),
                    overwrite: false,
                    source: Some(query),
                    partitioned: None,
                    after_columns: Vec::new(),
                    table: false,
                    on: None,
                    returning: None,
                    replace_into: false,
                    priority: None,
                    insert_alias: None,
                };
                // The catalog mutation has started. Finish the bounded insert
                // just as other multi-step DDL finishes its related cleanup.
                let finish = AtomicBool::new(false);
                execute(
                    (Command::Insert(insert, 0), selected_rows),
                    tx,
                    context,
                    &finish,
                    sequences,
                    creator,
                    initialize_format,
                )?;
            }
            Ok(Reply::default())
        }
        Command::CreateIndex(object, name, columns, unique, options) => {
            let table = table_name(&object, database)?;
            protect_system_table(&view, &table)?;
            view.database_exists(table.split('.').next().unwrap())?;
            let mut schema = view.schema(&table)?;
            if schema.view {
                return Err(Error::new(
                    20101,
                    "HY000",
                    "internal error: primary key cannot be empty for secondary index",
                ));
            }
            if schema.indexes.len() >= 16 {
                return Err(Error::unsupported(
                    "at most 16 secondary indexes are implemented",
                ));
            }
            if schema.indexes.iter().any(|index| index.name == name)
                || (name == "primary" && !schema.primary.is_empty())
            {
                return Err(Error::new(
                    1061,
                    "42000",
                    format!("duplicate key name '{name}'"),
                ));
            }
            let mut indexes = crate::schema::index_definitions(
                &schema.fields,
                &schema.primary,
                vec![(Some(name), columns, unique, options)],
            )?;
            let index = indexes.pop().expect("one index definition");
            if crate::schema::duplicate_fulltext(&schema.indexes, &index) {
                return Err(Error::unsupported(
                    "Fulltext index are not allowed to use the same column",
                ));
            }
            let changes = if index.is_fulltext() {
                None
            } else {
                let rows = view.rows(&table, cancel, None)?;
                crate::indexes::prepare_backfill(
                    tx,
                    &view.key(&table),
                    &schema,
                    &index,
                    rows,
                    cancel,
                )?
            };
            schema.indexes.push(index);
            schema.indexes.sort_by_key(|index| !index.unique);
            crate::object_ids::initialize_schema(
                tx,
                &view.key(table.split('.').next().unwrap()),
                &mut schema,
            )?;
            let data = serde_json::to_vec(&schema).map_err(storage)?;
            check_cancel(cancel)?;
            // From here, storage errors are fatal and the complete write transaction is discarded.
            initialize_format(tx, FormatFeature::PersistedType)?;
            crate::indexes::initialize(tx)?;
            if schema.indexes.iter().any(|index| !index.name.is_ascii()) {
                require_unicode_name_format(tx, initialize_format)?;
            }
            crate::indexes::apply(tx, changes)?;
            #[cfg(test)]
            crate::ownership::checkpoint("index_backfill_entries_written")?;
            tx.open_table(CATALOG)
                .map_err(storage)?
                .insert(view.key(&table).as_str(), data.as_slice())
                .map_err(storage)?;
            #[cfg(test)]
            crate::ownership::checkpoint("index_backfill_catalog_written")?;
            Ok(Reply::default())
        }
        Command::DropIndex(object, name, if_exists) => {
            let table = table_name(&object, database)?;
            protect_system_table(&view, &table)?;
            view.database_exists(table.split('.').next().unwrap())?;
            let mut schema = view.schema(&table)?;
            let Some(position) = schema.indexes.iter().position(|index| index.name == name) else {
                return if if_exists {
                    Ok(Reply::default())
                } else {
                    Err(Error::new(
                        20101,
                        "HY000",
                        format!("internal error: not found index: {name}"),
                    ))
                };
            };
            let index = schema.indexes.remove(position);
            let data = serde_json::to_vec(&schema).map_err(storage)?;
            check_cancel(cancel)?;
            // Once mutation starts, storage errors discard the complete transaction.
            crate::indexes::cleanup_index(tx, &view.key(&table), &index)?;
            #[cfg(test)]
            crate::ownership::checkpoint("index_drop_entries_written")?;
            tx.open_table(CATALOG)
                .map_err(storage)?
                .insert(view.key(&table).as_str(), data.as_slice())
                .map_err(storage)?;
            #[cfg(test)]
            crate::ownership::checkpoint("index_drop_catalog_written")?;
            Ok(Reply::default())
        }
        Command::AlterAddPrimary(object, columns, replace) => alter_primary(
            tx,
            context,
            &object,
            Some((&columns, replace)),
            cancel,
            initialize_format,
        ),
        Command::AlterDropPrimary(object) => {
            alter_primary(tx, context, &object, None, cancel, initialize_format)
        }
        Command::AlterAddColumn(object, mut field, position) => {
            let name = table_name(&object, database)?;
            let hyphen = field.name.contains('-');
            let unicode = !field.name.is_ascii();
            protect_system_table(&view, &name)?;
            let mut schema = view.schema(&name)?;
            if schema.view {
                return Err(Error::new(
                    20101,
                    "HY000",
                    "internal error: do not have privilege to execute the statement",
                ));
            }
            if schema.fields.iter().any(|old| old.name == field.name) {
                return Err(Error::new(1060, "42S21", "duplicate column"));
            }
            if schema.fields.len() >= 64 {
                return Err(Error::unsupported("table requires 1..64 columns"));
            }
            bind_timestamp_default(&mut field, context)?;
            let index = match position {
                None => schema.fields.len(),
                Some(MySQLColumnPosition::First) => 0,
                Some(MySQLColumnPosition::After(column)) => {
                    field_index(&schema, &column.value)? + 1
                }
            };
            // Keep the autonomous counter identity stable when positions move.
            let mut shifted_sequences = false;
            for (old_index, old) in schema.fields.iter_mut().enumerate().skip(index) {
                if old.auto_increment && old.sequence_slot.is_none() {
                    old.sequence_slot = Some(old_index);
                    shifted_sequences = true;
                }
            }
            let required = match field.kind {
                Kind::Binary | Kind::FixedBinary(_) | Kind::Varbinary(_) | Kind::Blob => 61,
                Kind::Time(_) => 60,
                Kind::Json => 57,
                Kind::Uint64 => 56,
                Kind::Bool => 55,
                Kind::Timestamp(_) => 54,
                Kind::DateTime(_) => 52,
                Kind::Date => 51,
                Kind::Decimal(..) => 49,
                Kind::Char(_) => 48,
                Kind::Uint32 | Kind::Int24 | Kind::Uint24 => 47,
                Kind::Int8 | Kind::Uint8 | Kind::Int16 | Kind::Uint16 => 46,
                Kind::Float32 => 6,
                Kind::Varchar(_) => 4,
                Kind::Vector64(_) => 2,
                _ => 1,
            }
            .max(if field.default.is_some() { 53 } else { 1 })
            .max(if field.float_display.is_some() { 64 } else { 1 })
            .max(if field.comment.is_empty() { 1 } else { 62 })
            .max(if shifted_sequences { 59 } else { 1 });
            let affected_views = crate::views::altered_column_schemas(
                &view,
                context.tenant,
                &name,
                crate::views::ColumnChange::Add(&field),
                index,
                cancel,
            )?;
            let rows = view.rows(&name, cancel, None)?;
            let mut changes = Vec::with_capacity(rows.len());
            let mut size = 0usize;
            for (key, mut row) in rows {
                check_cancel(cancel)?;
                if row.len() != schema.fields.len() {
                    return Err(storage("row does not match schema"));
                }
                row.insert(
                    index,
                    if field.default.is_some() {
                        default_assignment(&field, context)?
                    } else {
                        Cell::Null
                    },
                );
                let bytes = serde_json::to_vec(&row).map_err(storage)?;
                size = size.saturating_add(key.len()).saturating_add(bytes.len());
                if size > MAX_SCAN {
                    return Err(Error::resource(
                        "ALTER TABLE exceeds local-alpha write budget",
                    ));
                }
                changes.push((key, bytes));
            }
            schema.fields.insert(index, field);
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
            let data = serde_json::to_vec(&schema).map_err(storage)?;
            check_cancel(cancel)?;
            if required >= 46 {
                initialize_format(tx, FormatFeature::PersistedType)?;
            }
            if required >= 59 {
                crate::indexes::initialize(tx)?;
            }
            if required > 1 {
                let mut format = tx.open_table(FORMAT).map_err(storage)?;
                let version = format
                    .get("version")
                    .map_err(storage)?
                    .map_or(1, |v| v.value());
                format
                    .insert("version", version.max(required))
                    .map_err(storage)?;
            }
            if hyphen {
                require_hyphen_format(tx, initialize_format)?;
            }
            if unicode {
                require_unicode_name_format(tx, initialize_format)?;
            }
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
            let mut table = tx.open_table(ROWS).map_err(storage)?;
            for (key, bytes) in changes {
                table
                    .insert(key.as_str(), bytes.as_slice())
                    .map_err(storage)?;
            }
            #[cfg(test)]
            crate::ownership::checkpoint("alter_rows_written")?;
            Ok(Reply::default())
        }
        Command::AlterDropColumn(object, column) => {
            let name = table_name(&object, database)?;
            protect_system_table(&view, &name)?;
            let old_schema = view.schema(&name)?;
            if old_schema.view {
                return Err(Error::new(
                    20101,
                    "HY000",
                    "internal error: do not have privilege to execute the statement",
                ));
            }
            let index = old_schema
                .fields
                .iter()
                .position(|field| field.name == column)
                .ok_or_else(|| {
                    Error::new(
                        1091,
                        "42000",
                        format!("Can't DROP '{column}'; check that column/key exists"),
                    )
                })?;
            if old_schema.fields.len() == 1 {
                return Err(Error::new(
                    1113,
                    "42000",
                    "A table must have at least 1 column",
                ));
            }
            let affected_views = crate::views::altered_column_schemas(
                &view,
                context.tenant,
                &name,
                crate::views::ColumnChange::Drop,
                index,
                cancel,
            )?;
            let mut schema = old_schema.clone();
            let mut shifted_sequences = false;
            for (old_index, field) in schema.fields.iter_mut().enumerate().skip(index + 1) {
                if field.auto_increment && field.sequence_slot.is_none() {
                    field.sequence_slot = Some(old_index);
                    shifted_sequences = true;
                }
            }
            schema.fields.remove(index);
            if !schema.fields.iter().any(|field| field.auto_increment) {
                // The old object remains available if this transaction rolls back.
                schema.sequence = None;
            }
            let rekey = schema.primary.contains(&index);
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

            let old_rows = view.rows(&name, cancel, None)?;
            let mut new_rows = Vec::with_capacity(old_rows.len());
            let mut keys = HashSet::new();
            let mut size = 0usize;
            for (position, (key, old)) in old_rows.iter().enumerate() {
                check_cancel(cancel)?;
                if old.len() != old_schema.fields.len() {
                    return Err(storage("row does not match schema"));
                }
                let mut row = old.clone();
                row.remove(index);
                let new_key = if rekey && schema.primary.is_empty() {
                    row_key(
                        &view.key(&name),
                        i64::try_from(position + 1).map_err(storage)?,
                    )
                } else if rekey {
                    let new_key = primary_row_key(&view.key(&name), &schema, &row)?;
                    if !keys.insert(new_key.clone()) {
                        return Err(duplicate_primary(&schema, &row)?);
                    }
                    new_key
                } else {
                    key.clone()
                };
                let data = serde_json::to_vec(&row).map_err(storage)?;
                size = size
                    .saturating_add(key.len())
                    .saturating_add(new_key.len())
                    .saturating_add(data.len());
                if size > MAX_SCAN {
                    return Err(Error::resource(
                        "ALTER TABLE exceeds local-alpha write budget",
                    ));
                }
                new_rows.push((new_key, row));
            }
            let index_changes = crate::indexes::prepare_reshape(
                tx,
                &view.key(&name),
                &old_schema,
                &schema,
                &old_rows,
                &new_rows,
                cancel,
            )?;
            crate::object_ids::initialize_schema(
                tx,
                &view.key(name.split('.').next().unwrap()),
                &mut schema,
            )?;
            let data = serde_json::to_vec(&schema).map_err(storage)?;
            // Serialize all row values before changing an explicit transaction.
            let new_rows = new_rows
                .into_iter()
                .map(|(key, row)| Ok((key, serde_json::to_vec(&row).map_err(storage)?)))
                .collect::<Result<Vec<_>>>()?;
            check_cancel(cancel)?;
            if shifted_sequences {
                initialize_format(tx, FormatFeature::PersistedType)?;
                crate::indexes::initialize(tx)?;
                let mut format = tx.open_table(FORMAT).map_err(storage)?;
                let version = format
                    .get("version")
                    .map_err(storage)?
                    .map_or(1, |v| v.value());
                format.insert("version", version.max(59)).map_err(storage)?;
            }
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
            let mut rows = tx.open_table(ROWS).map_err(storage)?;
            for (key, _) in old_rows {
                rows.remove(key.as_str()).map_err(storage)?;
            }
            for (key, value) in new_rows {
                rows.insert(key.as_str(), value.as_slice())
                    .map_err(storage)?;
            }
            drop(rows);
            #[cfg(test)]
            crate::ownership::checkpoint("alter_rows_written")?;
            crate::indexes::apply(tx, index_changes)?;
            #[cfg(test)]
            crate::ownership::checkpoint("alter_indexes_written")?;
            Ok(Reply::default())
        }
        Command::AlterRenameColumn(object, old, new) => {
            let name = table_name(&object, database)?;
            protect_system_table(&view, &name)?;
            let mut schema = view.schema(&name)?;
            if schema.view {
                return Err(Error::new(
                    20101,
                    "HY000",
                    "internal error: do not have privilege to execute the statement",
                ));
            }
            let index = field_index(&schema, &old)?;
            if old == new {
                return Ok(Reply::default());
            }
            if schema.fields.iter().any(|field| field.name == new) {
                return Err(Error::new(1060, "42S21", "duplicate column"));
            }
            let affected_views = crate::views::altered_column_schemas(
                &view,
                context.tenant,
                &name,
                crate::views::ColumnChange::Rename(&new),
                index,
                cancel,
            )?;
            schema.fields[index].name = new.clone();
            let data = serde_json::to_vec(&schema).map_err(storage)?;
            check_cancel(cancel)?;
            if new.contains('-') {
                require_hyphen_format(tx, initialize_format)?;
            }
            if !new.is_ascii() {
                require_unicode_name_format(tx, initialize_format)?;
            }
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
            Ok(Reply::default())
        }
        Command::CreateView(object, query, source) => {
            let name = table_name(&object, database)?;
            protect_system_table(&view, &name)?;
            view.database_exists(name.split('.').next().unwrap())?;
            let key = view.key(&name);
            if tx
                .open_table(CATALOG)
                .map_err(storage)?
                .get(key.as_str())
                .map_err(storage)?
                .is_some()
            {
                return Err(Error::new(
                    1050,
                    "42S01",
                    format!("table {} already exists", name.rsplit('.').next().unwrap()),
                ));
            }
            let query = crate::relation_bind::query(&query, true)?;
            crate::views::ensure_legacy_readable(&query)?;
            let mut schema = crate::views::schema(&query, &view, context, cancel)?;
            schema.created_time = Some(creation_time(context)?);
            crate::object_ids::initialize_schema(
                tx,
                &view.key(name.split('.').next().unwrap()),
                &mut schema,
            )?;
            let data = serde_json::to_vec(&schema).map_err(storage)?;
            if source.is_empty() {
                return Err(storage("missing original CREATE VIEW source"));
            }
            let definition = crate::views::Definition {
                sql: query.to_string(),
                database: database.to_owned(),
                role: creator.role,
                invoker: context.view_security_invoker,
                source: Some(source),
                creator: creator.user,
                definer: creator.definer.clone(),
            };
            check_cancel(cancel)?;
            initialize_format(tx, FormatFeature::PersistedType)?;
            crate::indexes::initialize(tx)?;
            crate::views::require_metadata_format(tx)?;
            if definition.invoker {
                crate::views::require_invoker_format(tx)?;
            }
            if !name.is_ascii() || schema.fields.iter().any(|field| !field.name.is_ascii()) {
                require_unicode_name_format(tx, initialize_format)?;
            }
            if name.contains('-') || schema.fields.iter().any(|field| field.name.contains('-')) {
                require_hyphen_format(tx, initialize_format)?;
            }
            let temporal_version = schema
                .fields
                .iter()
                .map(|field| match field.kind {
                    Kind::Binary | Kind::FixedBinary(_) | Kind::Varbinary(_) | Kind::Blob => 61,
                    Kind::Time(_) => 60,
                    Kind::Json => 57,
                    Kind::Uint64 => 56,
                    Kind::Bool => 55,
                    Kind::Timestamp(_) => 54,
                    Kind::DateTime(_) => 52,
                    Kind::Date => 51,
                    _ => 1,
                })
                .max()
                .unwrap_or(1)
                .max(
                    if schema
                        .fields
                        .iter()
                        .any(|field| field.float_display.is_some())
                    {
                        64
                    } else {
                        1
                    },
                );
            if temporal_version > 1 {
                initialize_format(tx, FormatFeature::PersistedType)?;
                if temporal_version >= 58 {
                    crate::indexes::initialize(tx)?;
                }
                let mut format = tx.open_table(FORMAT).map_err(storage)?;
                let version = format
                    .get("version")
                    .map_err(storage)?
                    .map_or(1, |v| v.value());
                format
                    .insert("version", version.max(temporal_version))
                    .map_err(storage)?;
            }
            tx.open_table(CATALOG)
                .map_err(storage)?
                .insert(key.as_str(), data.as_slice())
                .map_err(storage)?;
            #[cfg(test)]
            crate::ownership::checkpoint("view_catalog_written")?;
            crate::views::insert(tx, context.tenant, &name, &definition)?;
            #[cfg(test)]
            crate::ownership::checkpoint("view_definition_written")?;
            crate::ownership::record(tx, context.tenant, &name, role)?;
            Ok(Reply::default())
        }
        Command::DropView(object, if_exists) => {
            let name = table_name(&object, database)?;
            protect_system_table(&view, &name)?;
            match view.schema(&name) {
                Ok(schema) if schema.view => (),
                Ok(_) => return Err(Error::new(1347, "HY000", "object is not a view")),
                Err(error) if if_exists && error.code == 1146 => return Ok(Reply::default()),
                Err(error) => return Err(error),
            }
            if crate::views::definition(&view, &name)?.is_none() {
                return Err(storage("missing view definition"));
            }
            check_cancel(cancel)?;
            tx.open_table(CATALOG)
                .map_err(storage)?
                .remove(view.key(&name).as_str())
                .map_err(storage)?;
            crate::views::remove_object(tx, context.tenant, &name)?;
            crate::ownership::remove_table(tx, context.tenant, &name, &AtomicBool::new(false))?;
            #[cfg(test)]
            crate::ownership::checkpoint("view_grants_removed")?;
            Ok(Reply::default())
        }
        Command::Drop(name, if_exists) => {
            let name = table_name(&name, database)?;
            protect_system_table(&view, &name)?;
            match view.schema(&name) {
                Ok(schema) if schema.view && if_exists => return Ok(Reply::default()),
                Ok(schema) if schema.view => {
                    return Err(Error::new(1146, "42S02", format!("no such table {name}")));
                }
                Ok(_) => (),
                Err(e) if if_exists && e.code == 1146 => return Ok(Reply::default()),
                Err(e) => return Err(e),
            }
            let start = format!("{}/", view.key(&name));
            let end = format!("{}0", view.key(&name));
            check_cancel(cancel)?;
            tx.open_table(ROWS)
                .map_err(storage)?
                .retain_in(start.as_str()..end.as_str(), |_, _| false)
                .map_err(storage)?;
            #[cfg(test)]
            crate::ownership::checkpoint("cleanup_rows_removed")?;
            crate::indexes::cleanup_range(tx, &start, &end)?;
            #[cfg(test)]
            crate::ownership::checkpoint("cleanup_indexes_removed")?;
            tx.open_table(CATALOG)
                .map_err(storage)?
                .remove(view.key(&name).as_str())
                .map_err(storage)?;
            let finish_cleanup = AtomicBool::new(false);
            crate::ownership::remove_table(tx, context.tenant, &name, &finish_cleanup)?;
            crate::table_privileges::remove_table(tx, context.tenant, &name, &finish_cleanup)?;
            #[cfg(test)]
            crate::ownership::checkpoint("table_grants_removed")?;
            Ok(Reply::default())
        }
        Command::DropMany(names, if_exists) => {
            let mut tables = Vec::with_capacity(names.len());
            for object in names {
                let name = table_name(&object, database)?;
                protect_system_table(&view, &name)?;
                match view.schema(&name) {
                    Ok(schema) if schema.view && !if_exists => {
                        return Err(Error::new(1146, "42S02", format!("no such table {name}")));
                    }
                    Ok(_) => (),
                    Err(error) if if_exists && error.code == 1146 => (),
                    Err(error) => return Err(error),
                }
                tables.push(object);
            }
            check_cancel(cancel)?;
            // As with single-table range cleanup, cancellation after the first
            // mutation must not strand a later table in an explicit transaction.
            let cleanup_cancel = AtomicBool::new(false);
            let cleanup_context = EvalContext {
                cancel: &cleanup_cancel,
                ..context
            };
            for object in tables {
                execute(
                    (Command::Drop(object, if_exists), None),
                    tx,
                    cleanup_context,
                    &cleanup_cancel,
                    sequences,
                    creator,
                    initialize_format,
                )?;
            }
            Ok(Reply::default())
        }
        Command::Truncate(name) => {
            let name = table_name(&name, database)?;
            protect_system_table(&view, &name)?;
            let mut schema = view.schema(&name)?;
            if schema.view {
                return Err(Error::unsupported("TRUNCATE VIEW is not implemented"));
            }
            let start = format!("{}/", view.key(&name));
            let end = format!("{}0", view.key(&name));
            check_cancel(cancel)?;
            if schema.sequence.is_some() {
                // The durable sidecar object can be orphaned on rollback; its ID is never reused.
                sequences.create(tx, &mut schema, 1)?;
                #[cfg(test)]
                crate::ownership::checkpoint("truncate_sequence")?;
                let data = serde_json::to_vec(&schema).map_err(storage)?;
                tx.open_table(CATALOG)
                    .map_err(storage)?
                    .insert(view.key(&name).as_str(), data.as_slice())
                    .map_err(storage)?;
            }
            tx.open_table(ROWS)
                .map_err(storage)?
                .retain_in(start.as_str()..end.as_str(), |_, _| false)
                .map_err(storage)?;
            #[cfg(test)]
            crate::ownership::checkpoint("cleanup_rows_removed")?;
            crate::indexes::cleanup_range(tx, &start, &end)?;
            #[cfg(test)]
            crate::ownership::checkpoint("cleanup_indexes_removed")?;
            #[cfg(test)]
            crate::ownership::checkpoint("truncate_rows")?;
            Ok(Reply::default())
        }
        command => {
            let command = crate::relation_bind::write(command)?;
            let (name, schema, selection, scope_columns) = dml_schema(&command, &view, context)?;
            let context = EvalContext {
                scope_columns: Some(&scope_columns),
                ..context
            };
            if let Some(selection) = selection {
                crate::bind::validate_predicate_in(selection, Some(&schema), context)?;
            }
            let mut changes: Vec<(String, Option<Vec<u8>>)> = Vec::new();
            let mut changed_bytes = 0;
            let mut insert_id = 0;
            let mut matched_update = None;
            let mut requires_variable_vectors = false;
            match &command {
                Command::Insert(insert, _) => {
                    let indices = insert_assignments(insert, &schema, context)?;
                    let selected = indices.iter().copied().collect::<HashSet<_>>();
                    let batch_rows = match insert.source.as_ref().unwrap().body.as_ref() {
                        SetExpr::Values(values) => values.rows.len(),
                        SetExpr::Select(_) => selected_rows.as_ref().map_or(0, Vec::len),
                        _ => return Err(storage("invalid INSERT source")),
                    };
                    let row_lane = RowIdLane::for_batch(batch_rows);
                    let mut hidden = if schema.primary.is_empty() {
                        Some(next_row_id(tx, &view.key(&name), row_lane)?)
                    } else {
                        None
                    };
                    let mut rows = Vec::new();
                    let mut input_bytes = 0;
                    let selected_source = insert
                        .source
                        .as_ref()
                        .is_some_and(|source| matches!(source.body.as_ref(), SetExpr::Select(_)));
                    enum InputRow<'a> {
                        Values(&'a [Expr]),
                        Selected(Row),
                    }
                    let input_rows: Box<dyn Iterator<Item = InputRow<'_>> + '_> =
                        match insert.source.as_ref().unwrap().body.as_ref() {
                            SetExpr::Values(values) => Box::new(
                                values
                                    .rows
                                    .iter()
                                    .map(|row| InputRow::Values(row.as_slice())),
                            ),
                            SetExpr::Select(_) => Box::new(
                                selected_rows
                                    .ok_or_else(|| {
                                        storage("missing materialized INSERT SELECT source")
                                    })?
                                    .into_iter()
                                    .map(InputRow::Selected),
                            ),
                            _ => return Err(storage("invalid INSERT source")),
                        };
                    for (row_index, values) in input_rows.enumerate() {
                        check_cancel(cancel)?;
                        let count = match &values {
                            InputRow::Values(values) => values.len(),
                            InputRow::Selected(values) => values.len(),
                        };
                        if count != indices.len() && !(count == 0 && insert.columns.is_empty()) {
                            return Err(value_count(row_index + 1));
                        }
                        let mut row = vec![Cell::Null; schema.fields.len()];
                        for (index, field) in schema.fields.iter().enumerate() {
                            if count == 0 || !selected.contains(&index) {
                                row[index] = default_assignment(field, context)?;
                            }
                        }
                        match values {
                            InputRow::Values(values) => {
                                for (expr, index) in values.iter().zip(&indices) {
                                    row[*index] = assignment(
                                        expr,
                                        &schema.fields[*index],
                                        None,
                                        &[],
                                        context,
                                    )?;
                                }
                            }
                            InputRow::Selected(values) => {
                                for (value, index) in values.into_iter().zip(&indices) {
                                    row[*index] = value;
                                }
                            }
                        }
                        let row = row
                            .into_iter()
                            .zip(&schema.fields)
                            .map(|(v, f)| {
                                if f.auto_increment && matches!(v, Cell::Null) {
                                    Ok(v)
                                } else {
                                    coerce_in_session(v, f, context)
                                }
                            })
                            .collect::<Result<Row>>()?;
                        if !selected_source {
                            input_bytes += serde_json::to_vec(&row).map_err(storage)?.len();
                            if input_bytes > MAX_SCAN {
                                return Err(Error::resource("write set exceeds 16 MiB"));
                            }
                        }
                        requires_variable_vectors |= has_variable_vector(&row, &schema);
                        rows.push(row);
                    }
                    check_cancel(cancel)?;
                    insert_id = sequences.fill(&schema, &mut rows)?;
                    let data = tx.open_table(ROWS).map_err(storage)?;
                    let mut keys = HashSet::new();
                    for (row_index, row) in rows.into_iter().enumerate() {
                        check_cancel(cancel)?;
                        let key = if schema.primary.is_empty() {
                            let id = hidden
                                .ok_or_else(|| Error::resource("hidden row identity exhausted"))?;
                            if row_index + 1 < batch_rows {
                                hidden = Some(row_lane.advance(id)?);
                            }
                            row_key(&view.key(&name), id)
                        } else {
                            primary_row_key(&view.key(&name), &schema, &row)?
                        };
                        if !keys.insert(key.clone())
                            || data.get(key.as_str()).map_err(storage)?.is_some()
                        {
                            if schema.primary.is_empty() {
                                return Err(Error::new(1062, "23000", "duplicate primary key"));
                            }
                            return Err(duplicate_primary(&schema, &row)?);
                        }
                        let bytes = serde_json::to_vec(&row).map_err(storage)?;
                        if !selected_source {
                            changed_bytes += bytes.len();
                            if changed_bytes > MAX_SCAN {
                                return Err(Error::resource("write set exceeds 16 MiB"));
                            }
                        }
                        changes.push((key, Some(bytes)));
                    }
                }
                Command::Update(Statement::Update { assignments, .. }, limit, _) => {
                    let assignments = update_assignments(assignments, &schema, context)?;
                    let limit = limit.as_ref().map_or(Ok(u64::MAX), |limit| {
                        crate::query::row_count(
                            limit,
                            EvalContext {
                                subqueries: None,
                                ..context
                            },
                            "LIMIT",
                        )
                    })?;
                    let mut matched = 0u64;
                    let mut staged = Vec::new();
                    let mut old_keys = HashSet::new();
                    let mut new_keys = HashSet::new();
                    for (key, row) in view.rows(
                        &name,
                        cancel,
                        crate::expr::primary_key(selection, &schema, context),
                    )? {
                        if matched == limit {
                            break;
                        }
                        check_cancel(cancel)?;
                        if let Some(e) = selection
                            && truth(eval(e, Some(&schema), &row, context)?)? != Some(true)
                        {
                            continue;
                        }
                        matched += 1;
                        let mut new = row.clone();
                        // MO projects all assignments from the original row.
                        for (index, expr) in &assignments {
                            new[*index] = coerce_in_session(
                                assignment(
                                    expr,
                                    &schema.fields[*index],
                                    Some(&schema),
                                    &row,
                                    context,
                                )?,
                                &schema.fields[*index],
                                context,
                            )?;
                        }
                        if new != row {
                            requires_variable_vectors |= has_variable_vector(&new, &schema);
                            let bytes = serde_json::to_vec(&new).map_err(storage)?;
                            changed_bytes += bytes.len();
                            if changed_bytes > MAX_SCAN {
                                return Err(Error::resource("write set exceeds 16 MiB"));
                            }
                            let new_key = if schema.primary.is_empty() {
                                key.clone()
                            } else {
                                primary_row_key(&view.key(&name), &schema, &new)?
                            };
                            if !new_keys.insert(new_key.clone()) {
                                return Err(duplicate_primary(&schema, &new)?);
                            }
                            old_keys.insert(key.clone());
                            staged.push((key, new_key, bytes, new));
                        }
                    }
                    let data = tx.open_table(ROWS).map_err(storage)?;
                    let mut replacements = BTreeMap::new();
                    for key in &old_keys {
                        replacements.insert(key.clone(), None);
                    }
                    for (_, key, bytes, row) in staged {
                        check_cancel(cancel)?;
                        if !old_keys.contains(&key)
                            && data.get(key.as_str()).map_err(storage)?.is_some()
                        {
                            return Err(duplicate_primary(&schema, &row)?);
                        }
                        replacements.insert(key, Some(bytes));
                    }
                    changes.extend(replacements);
                    matched_update = Some(matched);
                }
                Command::Delete(_, _) => {
                    for (key, row) in view.rows(
                        &name,
                        cancel,
                        crate::expr::primary_key(selection, &schema, context),
                    )? {
                        check_cancel(cancel)?;
                        if let Some(e) = selection
                            && truth(eval(e, Some(&schema), &row, context)?)? != Some(true)
                        {
                            continue;
                        }
                        changes.push((key, None));
                    }
                }
                _ => unreachable!(),
            }
            if changed_bytes > MAX_SCAN {
                return Err(Error::resource("write set exceeds 16 MiB"));
            }
            let index_changes =
                crate::indexes::prepare(tx, &view.key(&name), &schema, &changes, cancel)?;
            check_cancel(cancel)?;
            let batched_indexes = index_changes
                .as_ref()
                .is_some_and(crate::indexes::PreparedWrite::is_batched);
            if batched_indexes {
                // Batched maintenance consumes the old rows, so it precedes row replacement.
                crate::indexes::apply_prepared(tx, index_changes.as_ref(), &changes)?;
                #[cfg(test)]
                crate::ownership::checkpoint("index_entries_written")?;
            }
            let affected = matched_update.unwrap_or(changes.len() as u64);
            if requires_variable_vectors {
                let mut format = tx.open_table(FORMAT).map_err(storage)?;
                let version = format
                    .get("version")
                    .map_err(storage)?
                    .map(|v| v.value())
                    .unwrap_or(1);
                format.insert("version", version.max(5)).map_err(storage)?;
            }
            let mut data = tx.open_table(ROWS).map_err(storage)?;
            // Validation finishes before the first mutation: semantic errors preserve statement atomicity.
            // Once applying starts, finish this bounded statement; late cancellation cannot imply rollback.
            for (key, value) in &changes {
                if let Some(bytes) = value {
                    data.insert(key.as_str(), bytes.as_slice())
                        .map_err(storage)?;
                } else {
                    data.remove(key.as_str()).map_err(storage)?;
                }
            }
            drop(data);
            #[cfg(test)]
            crate::ownership::checkpoint("index_rows_written")?;
            if !batched_indexes {
                crate::indexes::apply_prepared(tx, index_changes.as_ref(), &changes)?;
                #[cfg(test)]
                crate::ownership::checkpoint("index_entries_written")?;
            }
            Ok(Reply {
                affected,
                insert_id,
                ..Default::default()
            })
        }
    }
}
