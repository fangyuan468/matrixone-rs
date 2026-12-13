use crate::context::{EvalContext, OuterColumn, OuterScope};
use crate::expr::{eval, truth};
use crate::kv::{ReadTransaction, ReadableTable, WriteTransaction};
use crate::schema::{coerce, field_index, has_variable_vector, schema, table_name};
use crate::sql::{AlterOperation, Command, relation};
use crate::storage::{
    CATALOG, DATABASES, FORMAT, FormatFeature, ROWS, RowIdLane, View, next_row_id, row_key,
};
use crate::types::*;
use sqlparser::ast::*;
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    ops::{ControlFlow, RangeInclusive},
    sync::atomic::AtomicBool,
};

#[cfg(test)]
thread_local! {
    pub(crate) static CANCEL_AFTER_COLUMN_CREATE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    pub(crate) static SELECTED_HIDDEN_ROW_PREPARATIONS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

pub(crate) fn duplicate_database(name: &str) -> Error {
    Error::new(1007, "HY000", format!("database {name} already exists"))
}

fn history_drop_error(error: std::io::Error) -> Error {
    if error.kind() == std::io::ErrorKind::Unsupported {
        Error::unsupported(error.to_string())
    } else {
        storage(error)
    }
}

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

/// Check the complete database DROP scope before any catalog or row mutation.
/// RESTORE uses the same checks before it starts staging a replacement.
pub(crate) struct DropDatabasePlan {
    tables: Vec<String>,
    column_ranges: Vec<(String, String)>,
    columns: Vec<(u64, u64)>,
}

pub(crate) fn preflight_drop_database(
    tx: &WriteTransaction,
    view: &View<'_>,
    tenant: u64,
    name: &str,
    cancel: &AtomicBool,
) -> Result<DropDatabasePlan> {
    if name == "default" {
        return Err(Error::unsupported(
            "local-alpha built-in default database cannot be dropped",
        ));
    }
    protect_system_database(view, name)?;
    view.check_drop_database(tenant, name)?;
    view.database_exists(name)?;
    let tables = if view.subscription(tenant, name)?.is_some() {
        Vec::new()
    } else {
        view.tables(name)?
    };
    let mut column_ranges = Vec::new();
    let mut columns = Vec::new();
    for table in &tables {
        check_cancel(cancel)?;
        let table_name = format!("{name}.{table}");
        view.without_temporary().schema(&table_name)?;
        if let Some((column_tenant, schema)) = view.column_table(&table_name)? {
            if tx
                .history_registered(&view.key(&table_name))
                .map_err(storage)?
            {
                return Err(Error::unsupported(
                    "DROP DATABASE containing a history-protected column table is not implemented",
                ));
            }
            let key = view.key(&table_name);
            column_ranges.push((format!("{key}/"), format!("{key}0")));
            columns.push((
                column_tenant,
                schema
                    .id
                    .ok_or_else(|| storage("missing relation identity"))?,
            ));
        }
    }
    column_ranges.sort_unstable();
    tx.history_check_database_drop(tenant, crate::object_ids::database_id(tx, &view.key(name))?)
        .map_err(storage)?;
    Ok(DropDatabasePlan {
        tables,
        column_ranges,
        columns,
    })
}

// Verify the original SQL and column definitions before changing either one.
fn private_column_table(
    tx: &WriteTransaction,
    view: &View<'_>,
    table: &str,
    tenant: u64,
    schema: &Schema,
) -> Result<Option<u64>> {
    if let Some(id) = schema.id
        && tx.is_new_column_table(tenant, id)
        && view.private_new_column_table(table, tenant, schema)?
    {
        return Ok(Some(id));
    }
    Ok(None)
}

pub(crate) fn validate_column_schema(schema: &Schema, create_from_table: bool) -> Result<()> {
    let unsupported = if create_from_table {
        Some("CREATE TABLE AS SELECT or CLONE is not supported on column tables")
    } else if schema.primary.iter().any(|&i| {
        matches!(
            schema.fields[i].kind,
            Kind::Json | Kind::Vector(_) | Kind::Vector64(_)
        )
    }) {
        Some("JSON and vector primary keys are not supported on column tables")
    } else {
        None
    };
    if let Some(reason) = unsupported {
        return Err(Error::unsupported(reason));
    }
    Ok(())
}

struct CloneRelation<'a> {
    view: &'a View<'a>,
    name: &'a str,
}

fn clone_column_data(
    source: CloneRelation<'_>,
    tx: &WriteTransaction,
    target: CloneRelation<'_>,
    target_schema: &Schema,
    tenant: u64,
    target_column: bool,
    cancel: &AtomicBool,
) -> Result<()> {
    let _source_access = source.view.column_access();
    let mut rows = Vec::new();
    source
        .view
        .for_each_row(source.name, cancel, None, None, None, &mut |(_, row)| {
            rows.push(row);
            Ok(true)
        })?;
    if rows.is_empty() {
        return Ok(());
    }
    let target_key = target.view.key(target.name);
    let mut indexed_rows = target_schema
        .indexes
        .iter()
        .any(|index| !index.shares_primary())
        .then(|| Vec::with_capacity(rows.len()));
    if target_column {
        let table = target_schema
            .id
            .ok_or_else(|| storage("missing table identity"))?;
        let index = crate::storage::column_primary_index(target_schema)?;
        let primary_kinds = target_schema
            .primary
            .iter()
            .map(|&i| target_schema.fields[i].kind.clone())
            .collect::<Vec<_>>();
        let ids = crate::object_ids::reserve_column_ids_in(
            tx,
            crate::object_ids::ColumnIdKind::Row,
            rows.len() as u64,
        )?;
        for (row, row_id) in rows.into_iter().zip(ids) {
            check_cancel(cancel)?;
            let sort_key = if target_schema.primary.is_empty() {
                crate::storage::column_format::sort_key_field(&Kind::Uint64, &Cell::UInt(row_id))?
            } else {
                let values = target_schema
                    .primary
                    .iter()
                    .map(|&i| row[i].clone())
                    .collect::<Vec<_>>();
                crate::storage::column_format::sort_key(&primary_kinds, &values)?
            };
            if let Some(indexed) = indexed_rows.as_mut() {
                let key = if target_schema.primary.is_empty() {
                    row_key(&target_key, i64::try_from(row_id).map_err(storage)?)
                } else {
                    primary_row_key(&target_key, target_schema, &row)?
                };
                indexed.push((key, row.clone()));
            }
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
            .map_err(|error| Error::resource(&format!("column write set: {error}")))?;
        }
    } else {
        let row_lane = RowIdLane::for_batch(rows.len());
        let mut hidden = if target_schema.primary.is_empty() {
            Some(next_row_id(tx, &target_key, row_lane)?)
        } else {
            None
        };
        let mut table = tx.open_table(ROWS).map_err(storage)?;
        let count = rows.len();
        for (i, row) in rows.into_iter().enumerate() {
            check_cancel(cancel)?;
            let key = if target_schema.primary.is_empty() {
                let id = hidden.ok_or_else(|| Error::resource("hidden row identity exhausted"))?;
                if i + 1 < count {
                    hidden = Some(row_lane.advance(id)?);
                }
                row_key(&target_key, id)
            } else {
                primary_row_key(&target_key, target_schema, &row)?
            };
            let bytes = serde_json::to_vec(&row).map_err(storage)?;
            table
                .insert(key.as_str(), bytes.as_slice())
                .map_err(storage)?;
            if let Some(indexed) = indexed_rows.as_mut() {
                indexed.push((key, row));
            }
        }
    }
    if let Some(indexed_rows) = indexed_rows {
        for index in target_schema.secondary_indexes() {
            let changes = crate::indexes::prepare_backfill(
                tx,
                &target_key,
                target_schema,
                index,
                indexed_rows.clone(),
                cancel,
            )?;
            crate::indexes::apply(tx, changes)?;
        }
        for index in target_schema
            .indexes
            .iter()
            .filter(|index| index.is_ivfflat())
        {
            let changes = crate::ivfflat::prepare_backfill(
                tx,
                target.view,
                target.name,
                target_schema,
                index,
                cancel,
            )?;
            crate::ivfflat::apply(tx, Some(&changes))?;
        }
    }
    Ok(())
}

/// Validate table-specific DROP protection without modifying the transaction.
pub(crate) fn preflight_drop_table(
    tx: &WriteTransaction,
    view: &View<'_>,
    name: &str,
    schema: &Schema,
    cancel: &AtomicBool,
) -> Result<bool> {
    protect_system_table(view, name)?;
    crate::foreign_keys::reject_drop(view, name)?;
    tx.history_check_drop(&view.key(name))
        .map_err(history_drop_error)?;
    let column_table = view.column_table(name)?.is_some();
    let history_registered = tx.history_registered(&view.key(name)).map_err(storage)?;
    if column_table && history_registered {
        return Err(Error::unsupported(
            "DROP of a history-protected column table is not implemented",
        ));
    }
    if history_registered {
        crate::branch_metadata::reject_history_drop_with_branch(
            tx,
            view.tenant(),
            schema
                .id
                .ok_or_else(|| storage("missing relation identity"))?,
        )?;
        let start = format!("{}/", view.key(name));
        let end = format!("{}0", view.key(name));
        let mut total = 0usize;
        let mut count = 0usize;
        for row in tx
            .open_table(ROWS)
            .map_err(storage)?
            .range(start.as_str()..end.as_str())
            .map_err(storage)?
        {
            let (key, value) = row.map_err(storage)?;
            count += 1;
            total = total
                .saturating_add(key.value().len())
                .saturating_add(value.value().len());
            if count > crate::types::MAX_SCAN / 64 || total > crate::types::MAX_SCAN {
                return Err(Error::resource(
                    "PITR protected DROP exceeds history budget",
                ));
            }
        }
    }
    check_cancel(cancel)?;
    Ok(column_table)
}

fn current_timestamp_assignment(
    field: &Field,
    expression_scale: Option<usize>,
    context: EvalContext<'_>,
) -> Result<Cell> {
    if !matches!(field.kind, Kind::Timestamp(_) | Kind::DateTime(_)) {
        return Err(storage("invalid CURRENT_TIMESTAMP column"));
    }
    // Keep microseconds when the expression has no explicit FSP. The target
    // assignment performs the same rounding as an explicit CURRENT_TIMESTAMP().
    let Cell::DateTime(utc) = crate::temporal_conversion::utc_timestamp(
        context.statement_time,
        expression_scale.unwrap_or(6),
    )?
    else {
        unreachable!()
    };
    coerce_in_session(Cell::Timestamp(utc), field, context)
}

fn default_assignment(field: &Field, context: EvalContext<'_>) -> Result<Cell> {
    match &field.default {
        Some(default) if default.sql == "current_timestamp" => {
            current_timestamp_assignment(field, default.timestamp_scale, context)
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

fn auto_increment_null(field: &Field) -> Error {
    Error::new(
        3819,
        "HY000",
        format!(
            "constraint violation: Column '{}' cannot be null",
            field.name
        ),
    )
}

fn coerce_in_session(value: Cell, field: &Field, context: EvalContext<'_>) -> Result<Cell> {
    match (value, &field.kind) {
        // INSERT bypasses this branch so its NULL can still allocate a sequence value.
        (Cell::Null, _) if field.auto_increment => Err(auto_increment_null(field)),
        (Cell::Null, _) => coerce(Cell::Null, field),
        (value, Kind::Timestamp(scale)) => {
            crate::timestamp::assignment(value, *scale, context.time_zone)
        }
        (Cell::Timestamp(utc), Kind::DateTime(scale)) => {
            let local = crate::timestamp::display(&utc, context.time_zone)?;
            crate::datetime::assignment(Cell::Text(local), *scale)
        }
        (value, _) => coerce(value, field),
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
    if schema.is_none()
        && field.kind.is_integer()
        && matches!(expr, Expr::Value(Value::Number(value, _)) if value.contains(['.', 'e', 'E']))
    {
        // MO checks a bare VALUES float before converting it toward zero.
        // Other expressions retain the general numeric assignment rounding.
        let Cell::Float(value) = eval(expr, schema, row, context)? else {
            unreachable!()
        };
        crate::numeric_cast::cast(Cell::Float(value), &field.kind)?;
        return crate::numeric_cast::cast(Cell::Float(value.trunc()), &field.kind);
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
    let value = eval(expr, schema, row, context)?;
    if schema.is_none()
        && matches!(field.kind, Kind::Vector(_) | Kind::Vector64(_))
        && let Cell::Binary(bytes) = &value
        && crate::bind::validate_expr_in(expr, schema, context)? == Kind::Blob
    {
        return crate::vector::from_blob(bytes, &field.kind);
    }
    Ok(value)
}

// Index-lock admission uses precisely the same conversion as the DML owner.
// Only side-effect-free literals are admitted; other expressions keep the
// conservative exclusive writer path.
pub(crate) fn index_lock_literal(
    expr: &Expr,
    field: &Field,
    context: EvalContext<'_>,
) -> Option<Cell> {
    if !matches!(expr, Expr::Value(Value::Number(..) | Value::Null))
        && !(matches!(field.kind, Kind::Varchar(_))
            && matches!(expr, Expr::Value(Value::SingleQuotedString(_))))
    {
        return None;
    }
    let value = assignment(expr, field, None, &[], context).ok()?;
    coerce_in_session(value, field, context).ok()
}

pub(crate) fn validate_projected_assignment(
    expression: &Expr,
    input: &Kind,
    field: &Field,
    context: EvalContext<'_>,
) -> Result<()> {
    if crate::schema::is_default(expression) {
        return default_assignment(field, context).map(|_| ());
    }
    if field.kind.is_text() || field.kind.is_binary() {
        crate::string_cast::validate(input, field.kind.clone())?;
    }
    if matches!(field.kind, Kind::Decimal(..))
        && matches!(input, Kind::Float | Kind::Float32)
        && crate::decimal::literal(expression).is_none()
    {
        return Err(Error::unsupported(
            "DECIMAL assignment from floating expression is not implemented",
        ));
    }
    Ok(())
}

fn projected_assignment(
    expression: &Expr,
    projected: &Cell,
    input: &Kind,
    field: &Field,
    context: EvalContext<'_>,
) -> Result<Cell> {
    if crate::schema::is_default(expression) {
        return default_assignment(field, context);
    }
    if field.kind.is_binary() || field.kind.is_text() {
        let value =
            crate::string_functions::expansion_value(expression, &|_| Ok(projected.clone()))?;
        let column = crate::bind::validate_expr(expression, None).is_err();
        return crate::string_cast::convert_assignment(
            value,
            input,
            &field.kind,
            context.time_zone,
            column,
        );
    }
    if (field.kind.is_integer() || matches!(field.kind, Kind::Float | Kind::Float32))
        && let Some(value) = crate::string_functions::binary_number(expression)
    {
        return crate::numeric_cast::cast(value?, &field.kind);
    }
    if field.kind == Kind::Uint64
        && let Some(value) = crate::decimal::literal(expression)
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
        && let Some(value) = crate::decimal::literal(expression)
    {
        return Ok(Cell::Decimal(value));
    }
    Ok(projected.clone())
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

pub(crate) fn update_assignments<'a>(
    assignments: &'a [Assignment],
    schema: &Schema,
    context: EvalContext<'_>,
    allow_auto_increment: bool,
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
        if (field.auto_increment && !allow_auto_increment) || !targets.insert(index) {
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

fn apply_on_update(
    updated: &mut Row,
    schema: &Schema,
    assigned: impl Fn(usize) -> bool,
    context: EvalContext<'_>,
) -> Result<()> {
    for (index, field) in schema.fields.iter().enumerate() {
        let Some(on_update) = &field.on_update else {
            continue;
        };
        if assigned(index) {
            continue;
        }
        updated[index] = current_timestamp_assignment(field, on_update.scale, context)?;
    }
    Ok(())
}

pub(crate) fn updated_row(
    row: &[Cell],
    assignments: &[(usize, &Expr)],
    schema: &Schema,
    context: EvalContext<'_>,
) -> Result<Row> {
    let mut updated = row.to_vec();
    // Explicit and automatic assignments all read the original row, matching
    // MO's update projection rather than observing assignment order.
    for (index, expression) in assignments {
        updated[*index] = coerce_in_session(
            assignment(
                expression,
                &schema.fields[*index],
                Some(schema),
                row,
                context,
            )?,
            &schema.fields[*index],
            context,
        )?;
    }
    apply_on_update(
        &mut updated,
        schema,
        |index| assignments.iter().any(|(assigned, _)| *assigned == index),
        context,
    )?;
    Ok(updated)
}

const INSERT_VALUES_QUALIFIER: &str = "__mors_insert_values";

fn insert_value_columns(schema: &Schema) -> Vec<OuterColumn> {
    schema
        .fields
        .iter()
        .enumerate()
        .map(|(index, field)| OuterColumn {
            origin: None,
            qualifier: Some(INSERT_VALUES_QUALIFIER.into()),
            name: field.name.clone(),
            storage_name: field.name.clone(),
            index,
            correlation_filter: None,
            join_correlation_filter: None,
        })
        .collect()
}

fn bind_insert_values(expression: &mut Expr) -> Result<()> {
    struct Binder;
    impl VisitorMut for Binder {
        type Break = Error;

        fn pre_visit_expr(&mut self, expression: &mut Expr) -> ControlFlow<Error> {
            let Expr::Function(function) = expression else {
                return ControlFlow::Continue(());
            };
            if function.name.0.len() != 1
                || function.name.0[0].quote_style.is_some()
                || !function.name.0[0].value.eq_ignore_ascii_case("values")
            {
                return ControlFlow::Continue(());
            }
            let FunctionArguments::List(arguments) = &function.args else {
                return ControlFlow::Break(Error::unsupported(
                    "VALUES in conflict update requires one column",
                ));
            };
            let valid_shape = function.parameters == FunctionArguments::None
                && function.filter.is_none()
                && function.over.is_none()
                && function.within_group.is_empty()
                && function.null_treatment.is_none()
                && arguments.duplicate_treatment.is_none()
                && arguments.clauses.is_empty()
                && arguments.args.len() == 1;
            let column = valid_shape
                .then_some(&arguments.args[0])
                .and_then(|argument| match argument {
                    FunctionArg::Unnamed(FunctionArgExpr::Expr(Expr::Identifier(column))) => {
                        Some(column.clone())
                    }
                    _ => None,
                });
            let Some(column) = column else {
                return ControlFlow::Break(Error::unsupported(
                    "VALUES in conflict update requires one column",
                ));
            };
            *expression = Expr::CompoundIdentifier(vec![
                Ident::with_quote('[', INSERT_VALUES_QUALIFIER),
                column,
            ]);
            ControlFlow::Continue(())
        }
    }
    match expression.visit(&mut Binder) {
        ControlFlow::Continue(()) => Ok(()),
        ControlFlow::Break(error) => Err(error),
    }
}

fn duplicate_assignments(
    insert: &Insert,
    schema: &Schema,
    context: EvalContext<'_>,
) -> Result<Vec<Assignment>> {
    let Some(OnInsert::DuplicateKeyUpdate(assignments)) = &insert.on else {
        return Ok(Vec::new());
    };
    let mut assignments = assignments.clone();
    for assignment in &assignments {
        let AssignmentTarget::ColumnName(name) = &assignment.target else {
            continue;
        };
        if name.0.len() != 1 {
            continue;
        }
        let index = field_index(schema, &name.0[0].value)?;
        let unique = schema.primary.contains(&index)
            || schema
                .indexes
                .iter()
                .any(|unique| unique.unique && unique.columns.contains(&index));
        if unique {
            return Err(Error::new(
                1105,
                "HY000",
                "internal error: do not support update primary key/unique key for on duplicate key update",
            ));
        }
    }
    for assignment in &mut assignments {
        bind_insert_values(&mut assignment.value)?;
    }
    let columns = insert_value_columns(schema);
    let correlated = std::cell::Cell::new(false);
    let values = OuterScope {
        schema: Some(schema),
        columns: &columns,
        row: None,
        parent: None,
        correlated: &correlated,
    };
    update_assignments(
        &assignments,
        schema,
        EvalContext {
            outer: Some(&values),
            ..context
        },
        true,
    )?;
    Ok(assignments)
}

struct DuplicateConflict {
    key: String,
    row: Row,
    duplicate: Error,
}

#[derive(Default)]
struct DuplicateState {
    rows: BTreeMap<String, Row>,
    originals: HashMap<String, Row>,
    inserted: HashSet<String>,
    unique: HashMap<String, String>,
    sequence_values: HashMap<usize, u64>,
}

enum DuplicateAction<'a, 'context> {
    Ignore,
    Update {
        assignments: &'a [Assignment],
        context: &'context EvalContext<'a>,
    },
}

struct DuplicateTarget<'a> {
    column: Option<&'a (u64, Schema)>,
    view: &'a View<'a>,
    tx: DmlTarget<'a>,
    name: &'a str,
    table: &'a str,
    schema: &'a Schema,
    cancel: &'a AtomicBool,
}

impl DuplicateState {
    fn current_row(
        &self,
        target: &DuplicateTarget<'_>,
        key: &str,
        primary_values: Option<&[Cell]>,
    ) -> Result<Option<Row>> {
        if let Some(row) = self.rows.get(key) {
            return Ok(Some(row.clone()));
        }
        if let Some((tenant, col_schema)) = target.column {
            if let Some(primary_values) = primary_values {
                return target.view.column_row_by_primary(
                    target.name,
                    *tenant,
                    col_schema,
                    primary_values,
                );
            }
            let mut found = None;
            target.view.for_each_row_by_key(
                target.name,
                vec![key.to_owned()],
                target.cancel,
                &mut |(_, row)| {
                    found = Some(row);
                    Ok(false)
                },
            )?;
            return Ok(found);
        }
        target
            .tx
            .rows()?
            .get(key)
            .map_err(storage)?
            .map(|value| serde_json::from_slice(value.value()).map_err(storage))
            .transpose()
    }

    fn primary_conflict(
        &self,
        target: &DuplicateTarget<'_>,
        key: &str,
        candidate: &[Cell],
    ) -> Result<Option<DuplicateConflict>> {
        if target.schema.primary.is_empty() {
            return Ok(None);
        }
        let primary_values = target
            .schema
            .primary
            .iter()
            .map(|&i| candidate[i].clone())
            .collect::<Vec<_>>();
        match self.current_row(target, key, Some(&primary_values))? {
            Some(row) => Ok(Some(DuplicateConflict {
                key: key.into(),
                row,
                duplicate: duplicate_primary(target.schema, candidate)?,
            })),
            None => Ok(None),
        }
    }

    fn unique_conflicts(
        &self,
        target: &DuplicateTarget<'_>,
        candidate: &[Cell],
    ) -> Result<Vec<DuplicateConflict>> {
        let mut conflicts: Vec<DuplicateConflict> = Vec::new();
        for index in target
            .schema
            .indexes
            .iter()
            .filter(|index| index.unique && index.has_secondary_entries())
        {
            let Some(unique) =
                crate::indexes::unique_key(target.table, index, target.schema, candidate)?
            else {
                continue;
            };
            let mut keys = Vec::new();
            if let Some(key) = self.unique.get(&unique.prefix) {
                keys.push(key.clone());
            }
            for key in crate::indexes::find_unique(
                &target.tx.entries()?,
                target.view.format_version()?,
                target.table,
                &unique,
            )? {
                if !keys.contains(&key) {
                    keys.push(key);
                }
            }
            for key in keys {
                if conflicts.iter().any(|conflict| conflict.key == key) {
                    continue;
                }
                let Some(row) = self.current_row(target, &key, None)? else {
                    continue;
                };
                conflicts.push(DuplicateConflict {
                    key,
                    row,
                    duplicate: Error::duplicate_entry(&unique.duplicate),
                });
            }
        }
        Ok(conflicts)
    }

    fn insert(&mut self, table: &str, schema: &Schema, key: String, row: Row) -> Result<()> {
        for index in schema
            .indexes
            .iter()
            .filter(|index| index.unique && index.has_secondary_entries())
        {
            if let Some(unique) = crate::indexes::unique_key(table, index, schema, &row)?
                && let Some(previous) = self.unique.insert(unique.prefix, key.clone())
                && previous != key
            {
                return Err(Error::duplicate_entry(unique.duplicate));
            }
        }
        self.inserted.insert(key.clone());
        self.rows.insert(key, row);
        Ok(())
    }

    fn update(
        &mut self,
        conflict: DuplicateConflict,
        candidate: &[Cell],
        assignments: &[Assignment],
        schema: &Schema,
        context: EvalContext<'_>,
    ) -> Result<u64> {
        let columns = insert_value_columns(schema);
        let correlated = std::cell::Cell::new(false);
        let values = OuterScope {
            schema: Some(schema),
            columns: &columns,
            row: Some(candidate),
            parent: None,
            correlated: &correlated,
        };
        let context = EvalContext {
            outer: Some(&values),
            ..context
        };
        let assignments = update_assignments(assignments, schema, context, true)?;
        let auto_columns = assignments
            .iter()
            .filter(|(index, _)| schema.fields[*index].auto_increment)
            .map(|(index, _)| *index)
            .collect::<HashSet<_>>();
        let updated = updated_row(&conflict.row, &assignments, schema, context)?;
        crate::sequences::Sequences::record_update(
            schema,
            &updated,
            &auto_columns,
            &mut self.sequence_values,
        )?;
        if !self.inserted.contains(&conflict.key) {
            self.originals
                .entry(conflict.key.clone())
                .or_insert(conflict.row);
        }
        self.rows.insert(conflict.key, updated);
        // MO's MultiUpdate counts the replacement row once, including a
        // conflict update whose projected values are unchanged.
        Ok(1)
    }

    fn apply(
        &mut self,
        target: &DuplicateTarget<'_>,
        candidate: (String, Row),
        action: DuplicateAction<'_, '_>,
    ) -> Result<u64> {
        let (key, candidate) = candidate;
        let primary = self.primary_conflict(target, &key, &candidate)?;
        let unique = self.unique_conflicts(target, &candidate)?;
        if matches!(&action, DuplicateAction::Ignore) && (primary.is_some() || !unique.is_empty()) {
            return Ok(0);
        }
        let conflict = if let Some(primary) = primary {
            if let Some(conflict) = unique
                .into_iter()
                .find(|conflict| conflict.key != primary.key)
            {
                return Err(conflict.duplicate);
            }
            Some(primary)
        } else {
            if unique.iter().skip(1).any(|conflict| {
                unique
                    .first()
                    .is_some_and(|first| first.key != conflict.key)
            }) {
                let mut unique = unique;
                return Err(unique.remove(1).duplicate);
            }
            unique.into_iter().next()
        };
        if let Some(conflict) = conflict {
            match action {
                DuplicateAction::Ignore => Ok(0),
                DuplicateAction::Update {
                    assignments,
                    context,
                } => self.update(conflict, &candidate, assignments, target.schema, *context),
            }
        } else {
            self.insert(target.table, target.schema, key, candidate)?;
            Ok(1)
        }
    }
}

fn dml_schema<'a>(
    command: &'a Command,
    view: &View<'_>,
    context: EvalContext<'_>,
) -> Result<(String, Schema, Option<&'a Expr>, Vec<OuterColumn>)> {
    let (name, selection) = match command {
        Command::Insert(insert, _) => (table_name(&insert.table_name, context.database)?, None),
        Command::Update(statement, _, _, _) => {
            let Statement::Update {
                table, selection, ..
            } = statement.as_ref()
            else {
                unreachable!()
            };
            (
                table_name(relation(table)?, context.database)?,
                selection.as_ref(),
            )
        }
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

pub(crate) fn prepare_selected_insert_row(
    values: Row,
    indices: &[usize],
    selected: &HashSet<usize>,
    schema: &Schema,
    context: EvalContext<'_>,
    row_index: usize,
    empty_columns: bool,
) -> Result<Row> {
    let count = values.len();
    if count != indices.len() && !(count == 0 && empty_columns) {
        return Err(value_count(row_index + 1));
    }
    let mut row = if empty_columns && count == schema.fields.len() {
        values
    } else {
        let mut row = vec![Cell::Null; schema.fields.len()];
        for (index, field) in schema.fields.iter().enumerate() {
            if count == 0 || !selected.contains(&index) {
                row[index] = default_assignment(field, context)?;
            }
        }
        for (value, index) in values.into_iter().zip(indices) {
            row[*index] = value;
        }
        row
    };
    for (value, field) in row.iter_mut().zip(&schema.fields) {
        if !(field.auto_increment && matches!(value, Cell::Null)) {
            *value = coerce_in_session(std::mem::replace(value, Cell::Null), field, context)?;
        }
    }
    Ok(row)
}

/// Stage a keyless, index-free INSERT under the caller's statement checkpoint.
pub(crate) fn stage_selected_hidden_rows(
    tx: &WriteTransaction,
    insert: &Insert,
    (schema, columns): (&Schema, &[usize]),
    context: EvalContext<'_>,
    count: usize,
    scope: (u64, u64, u64),
    source: impl FnOnce(&mut crate::query::RowSink<'_>) -> Result<()>,
) -> Result<Reply> {
    let selected = columns.iter().copied().collect::<HashSet<_>>();
    let mut row_index = 0;
    stage_assigned_hidden_rows(tx, context.cancel, Some(count), scope, |sink| {
        source(&mut |values| {
            check_cancel(context.cancel)?;
            #[cfg(test)]
            SELECTED_HIDDEN_ROW_PREPARATIONS.with(|count| count.set(count.get() + 1));
            let row = prepare_selected_insert_row(
                values,
                columns,
                &selected,
                schema,
                context,
                row_index,
                insert.columns.is_empty(),
            )?;
            sink(&row)?;
            row_index += 1;
            Ok(true)
        })
    })
}

pub(crate) fn stage_assigned_hidden_rows(
    tx: &WriteTransaction,
    cancel: &AtomicBool,
    count: Option<usize>,
    scope: (u64, u64, u64),
    source: impl FnOnce(&mut dyn FnMut(&[Cell]) -> Result<()>) -> Result<()>,
) -> Result<Reply> {
    use crate::storage::column_format::hidden_sort_key;
    let mut spill = tx.begin_column_spill_batch();
    let mut ids = None::<RangeInclusive<u64>>;
    let mut affected = 0usize;
    source(&mut |row| {
        check_cancel(cancel)?;
        if count.is_some_and(|count| affected >= count) {
            return Err(storage(
                "independent INSERT source row count changed during execution",
            ));
        }
        if ids.as_ref().is_none_or(RangeInclusive::is_empty) {
            const MIN_WINDOW: usize = crate::storage::column_layout::bulk_load::BLOCK_MAX_ROWS;
            const PREFERRED_WINDOW: usize = 16 * MIN_WINDOW;
            // Only the unused suffix of this window is lost on a short source or error.
            let preferred =
                count.map_or(PREFERRED_WINDOW, |n| (n - affected).min(PREFERRED_WINDOW));
            ids = Some(crate::object_ids::reserve_column_id_range(
                tx,
                crate::object_ids::ColumnIdKind::Row,
                preferred.min(MIN_WINDOW) as u64,
                preferred as u64,
            )?);
        }
        let row_id = ids
            .as_mut()
            .and_then(Iterator::next)
            .ok_or_else(|| storage("missing row identity"))?;
        tx.stage_hidden_append_row(scope, row_id, &hidden_sort_key(row_id), row, &mut spill)
            .map_err(|error| Error::resource(&format!("column write set: {error}")))?;
        affected += 1;
        Ok(())
    })?;
    check_cancel(cancel)?;
    if count.is_some_and(|count| affected != count) {
        return Err(storage(
            "independent INSERT source row count changed during execution",
        ));
    }
    tx.finish_column_spill_batch(spill)
        .map_err(|error| Error::resource(&format!("column write set: {error}")))?;
    check_cancel(cancel)?;
    Ok(Reply {
        affected: affected as u64,
        ..Default::default()
    })
}

#[derive(Default)]
struct InsertChunk {
    identities: Vec<(i64, usize)>,
    payload: Vec<u8>,
}

#[derive(Default)]
struct CompactInsert {
    chunks: Vec<InsertChunk>,
    len: usize,
}

impl CompactInsert {
    fn push(&mut self, id: i64, row: &Row) -> Result<()> {
        if self.chunks.last().is_none_or(|chunk| {
            chunk.identities.len() >= crate::batch::BATCH_ROWS
                || chunk.payload.len() >= crate::batch::BATCH_BYTES
        }) {
            self.chunks.push(InsertChunk::default());
        }
        let chunk = self.chunks.last_mut().unwrap();
        serde_json::to_writer(&mut chunk.payload, row).map_err(storage)?;
        chunk.identities.push((id, chunk.payload.len()));
        self.len += 1;
        Ok(())
    }

    fn rows(&self) -> impl Iterator<Item = (i64, &[u8])> {
        self.chunks.iter().flat_map(|chunk| {
            chunk.identities.iter().scan(0, |start, &(id, end)| {
                let row = &chunk.payload[*start..end];
                *start = end;
                Some((id, row))
            })
        })
    }

    fn apply(
        self,
        tx: &WriteTransaction,
        table: &str,
        schema: Schema,
        primary: usize,
        cancel: &AtomicBool,
    ) -> Result<Reply> {
        let data = tx.open_table(ROWS).map_err(storage)?;
        let mut seen = HashSet::new();
        // Validate all assignments before probing existing keys, as in ordinary INSERT.
        for (id, _) in self.rows() {
            check_cancel(cancel)?;
            if !seen.insert(id)
                || data
                    .get(row_key(table, id).as_str())
                    .map_err(storage)?
                    .is_some()
            {
                let mut row = vec![Cell::Null; schema.fields.len()];
                row[primary] = if schema.fields[primary].kind == Kind::Uint64 {
                    Cell::UInt((id as u64) ^ (1 << 63))
                } else {
                    Cell::Int(id)
                };
                return Err(duplicate_primary(&schema, &row)?);
            }
        }
        drop(seen);
        drop(data);
        let prefixes = crate::storage::column_blocks::dense_key_prefixes(
            self.len,
            self.rows()
                .take_while(|_| !cancel.load(std::sync::atomic::Ordering::Acquire))
                .map(|(id, _)| row_key(table, id)),
        );
        check_cancel(cancel)?;
        apply_row_changes(
            tx,
            self.rows().map(|(id, row)| (row_key(table, id), Some(row))),
            cancel,
        )?;
        #[cfg(test)]
        for stage in [
            "index_rows_written",
            "fulltext_postings_written",
            "index_entries_written",
        ] {
            crate::ownership::checkpoint(stage)?;
        }
        finish_dense_rows(tx, prefixes.map(|p| (schema, p)), None, cancel)?;
        Ok(Reply {
            affected: self.len as u64,
            ..Default::default()
        })
    }
}

pub(crate) struct GenerationLoad {
    schema: Schema,
    key: String,
    scope: Vec<OuterColumn>,
}

pub(crate) fn generation_load_candidate(
    command: &Command,
    input: &Option<WriteInput>,
    tx: &WriteTransaction,
    view: &View<'_>,
    context: EvalContext<'_>,
) -> Result<Option<GenerationLoad>> {
    if !matches!(input, Some(WriteInput::TextLoad(_))) {
        return Ok(None);
    }
    let Command::Insert(insert, _) = command else {
        return Ok(None);
    };
    if insert.ignore || insert.on.is_some() || insert.replace_into {
        return Ok(None);
    }
    let (name, schema, _, scope) = dml_schema(command, view, context)?;
    if view.column_table(&name)?.is_some() {
        return Ok(None);
    }
    if schema
        .fields
        .iter()
        .any(|f| matches!(f.kind, Kind::Vector(_) | Kind::Vector64(_)))
    {
        return Ok(None);
    }
    let key = view.key(&name);
    if !crate::storage::generation_candidate(tx, &key).map_err(storage)? {
        return Ok(None);
    }
    Ok(Some(GenerationLoad { schema, key, scope }))
}

pub(crate) struct ColumnBulkLoad {
    secondary_table: Option<String>,
    tenant: u64,
    table: u64,
    primary_index: u64,
    schema: Schema,
    scope: Vec<OuterColumn>,
}

fn column_format_supported(kind: &Kind) -> bool {
    match kind {
        Kind::Uint64
        | Kind::Bool
        | Kind::Int
        | Kind::Int32
        | Kind::Int24
        | Kind::Int16
        | Kind::Int8
        | Kind::Uint32
        | Kind::Uint24
        | Kind::Uint16
        | Kind::Uint8
        | Kind::Float
        | Kind::Float32
        | Kind::Date
        | Kind::DateTime(_)
        | Kind::Timestamp(_)
        | Kind::Time(_)
        | Kind::Json => true,
        Kind::Decimal(p, s) => (1..=65).contains(p) && s <= p,
        Kind::Vector(n) | Kind::Vector64(n) => (1..=4096).contains(n),
        k if k.is_text() || k.is_binary() => true,
        _ => false,
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum BulkKey {
    Primary,
    HiddenIntegers,
    Series,
}

pub(crate) fn column_bulk_load_candidate(
    command: &Command,
    input: &Option<WriteInput>,
    tx: &WriteTransaction,
    view: &View<'_>,
    context: EvalContext<'_>,
) -> Result<Option<ColumnBulkLoad>> {
    let key = match input {
        Some(WriteInput::TextLoad(_)) => BulkKey::Primary,
        Some(WriteInput::Rows(rows))
            if rows.len()
                >= crate::storage::column_layout::bulk_load::BulkLoadLimits::active()
                    .max_block_rows =>
        {
            BulkKey::HiddenIntegers
        }
        _ => return Ok(None),
    };
    column_bulk_target(command, tx, view, context, key)
}

fn column_bulk_target(
    command: &Command,
    tx: &WriteTransaction,
    view: &View<'_>,
    context: EvalContext<'_>,
    key: BulkKey,
) -> Result<Option<ColumnBulkLoad>> {
    let Command::Insert(insert, _) = command else {
        return Ok(None);
    };
    if (insert.ignore && key != BulkKey::Series)
        || insert.on.is_some()
        || insert.replace_into
        || insert.overwrite
        || insert.or.is_some()
    {
        return Ok(None);
    }
    if tx.has_column_pending() || tx.column_read_snapshot().column_object_root().is_err() {
        return Ok(None);
    }
    let (name, schema, _, scope) = dml_schema(command, view, context)?;
    if view.temporary(&name)?.is_some() {
        return Ok(None);
    }
    let Some((tenant, column_schema)) = view.column_table(&name)? else {
        return Ok(None);
    };
    let hidden = schema.primary.is_empty();
    // The series caller proves unique keys are injective or absent.
    // Primary-backed constraints and scan-only ngram need no separate writes.
    let series_indexes = key == BulkKey::Series
        && !hidden
        && schema.indexes.iter().all(|index| {
            index.is_regular()
                || (index.is_fulltext()
                    && index.parser == "ngram"
                    && !crate::fulltext::postings::eligible(index))
        });
    if insert.ignore
        && (hidden
            || !schema.indexes.is_empty()
            || schema.fields.iter().any(|f| f.kind != Kind::Int32)
            || tenant != context.tenant
            || view.read_key(&name)? != view.key(&name)
            || tx.history_registered(&view.key(&name)).map_err(storage)?
            || !tx
                .column_read_snapshot()
                .history_policies()
                .map_err(storage)?
                .is_empty())
    {
        return Ok(None);
    }
    if schema.view
        || !schema.foreign_keys.is_empty()
        || !crate::foreign_keys::dependents(view, &name)?.is_empty()
        || (!schema.indexes.is_empty() && !series_indexes)
        || (key == BulkKey::Primary && hidden)
        || (key == BulkKey::HiddenIntegers && !hidden)
    {
        return Ok(None);
    }
    let Some(table) = column_schema.id else {
        return Ok(None);
    };
    if hidden
        && (schema.sequence.is_some()
            || tx.history_registered(&view.key(&name)).map_err(storage)?
            || !tx
                .column_read_snapshot()
                .history_policies()
                .map_err(storage)?
                .is_empty()
            || !insert
                .source
                .as_ref()
                .is_some_and(|s| matches!(s.body.as_ref(), SetExpr::Select(_)))
            || schema.fields.iter().any(|f| {
                !(f.kind == Kind::Int32
                    || key == BulkKey::Series && matches!(f.kind, Kind::Text | Kind::Varchar(_)))
                    || f.auto_increment
                    || f.sequence_slot.is_some()
            })
            || insert_columns(insert, &schema)?.len() != schema.fields.len()
            || tenant != context.tenant
            || view.read_key(&name)? != view.key(&name))
    {
        return Ok(None);
    }
    let primary_index = crate::storage::column_primary_index(&column_schema)?;
    if !schema
        .fields
        .iter()
        .all(|field| column_format_supported(&field.kind))
    {
        return Ok(None);
    }
    if schema.primary.iter().any(|&i| {
        let Some(field) = schema.fields.get(i) else {
            return true;
        };
        field.nullable
            || matches!(
                field.kind,
                Kind::Text | Kind::Blob | Kind::Json | Kind::Vector(_) | Kind::Vector64(_)
            )
    }) {
        return Ok(None);
    }
    Ok(Some(ColumnBulkLoad {
        secondary_table: None,
        tenant,
        table,
        primary_index,
        schema,
        scope,
    }))
}

/// The detached series cannot raise row conversion errors, use a
/// sequence, or repeat a key. Require an empty target to preserve duplicate
/// error order, except when IGNORE can filter committed hot keys.
pub(crate) fn column_bulk_stream_candidate(
    command: &Command,
    projection: &[crate::series::Projection],
    source: &crate::series::Plan,
    tx: &WriteTransaction,
    view: &View<'_>,
    context: EvalContext<'_>,
) -> Result<Option<ColumnBulkLoad>> {
    use crate::series::Projection;
    let Some(mut plan) = column_bulk_target(command, tx, view, context, BulkKey::Series)? else {
        return Ok(None);
    };
    let hidden = plan.schema.primary.is_empty();
    if hidden
        && !source.integer_len().is_some_and(|n| {
            n >= crate::storage::column_layout::bulk_load::BulkLoadLimits::active().max_block_rows
        })
    {
        return Ok(None);
    }
    let Command::Insert(insert, _) = command else {
        return Ok(None);
    };
    let Ok(indices) = insert_columns(insert, &plan.schema) else {
        return Ok(None);
    };
    let width = projection.len();
    if width != plan.schema.fields.len()
        || indices.len() != width
        || indices.iter().copied().collect::<HashSet<_>>().len() != width
        || (!hidden
            && !indices.iter().zip(projection).any(|(column, value)| {
                matches!(value, Projection::Identity | Projection::AffixedInteger(_))
                    && plan.schema.primary.contains(column)
            }))
        || plan.schema.sequence.is_some()
        || plan
            .schema
            .fields
            .iter()
            .any(|field| field.auto_increment || field.sequence_slot.is_some())
    {
        return Ok(None);
    }
    let fields = &plan.schema.fields;
    let compatible = indices.iter().zip(projection).all(|(&pos, value)| {
        let field = &fields[pos];
        if let Some(required) = source.unique_datetime_text_width() {
            return match value {
                Projection::Identity => {
                    matches!(field.kind, Kind::Varchar(width) if width >= required)
                }
                Projection::Integer => field.kind == Kind::Int32,
                _ => false,
            };
        }
        match (value, &field.kind) {
            (Projection::Null, Kind::Int32 | Kind::Text | Kind::Varchar(_)) => field.nullable,
            (Projection::ConstantText(bytes), Kind::Varchar(width)) => bytes <= width,
            (Projection::ConstantText(_), Kind::Text) => true,
            (Projection::AffixedInteger(bytes), Kind::Varchar(width)) => width
                .checked_sub(*bytes)
                .is_some_and(|remaining| source.integer_fits_varchar(remaining)),
            (Projection::Identity | Projection::Integer, Kind::Int32 | Kind::Int) => true,
            (Projection::Integer, Kind::Varchar(width)) => *width >= 11,
            (Projection::Identity, Kind::Varchar(width)) => source.integer_fits_varchar(*width),
            (Projection::Identity, Kind::Float32) => {
                source.integer_fits_float32_exact() && field.float_display.is_none()
            }
            (Projection::Identity, Kind::Decimal(p, s)) => source.integer_fits_decimal(*p, *s),
            _ => false,
        }
    });
    if !compatible {
        return Ok(None);
    }
    for index in plan.schema.secondary_indexes() {
        if index.skips_nulls()
            && indices.iter().zip(projection).any(|(column, value)| {
                matches!(value, Projection::Null) && index.columns.contains(column)
            })
        {
            continue;
        }
        // Preserve duplicate/error ordering by proving a complete integer
        // component varies with every step. Still probe the transactional index.
        if index.unique
            && !indices.iter().zip(projection).any(|(&pos, value)| {
                matches!(value, Projection::Identity)
                    && (match fields[pos].kind {
                        Kind::Int32 => source.integer_fits_i32(),
                        Kind::Int => source.integer_len().is_some(),
                        _ => false,
                    })
                    && index.columns.iter().enumerate().any(|(i, &column)| {
                        column == pos && index.prefix_lengths.get(i).copied().flatten().is_none()
                    })
            })
        {
            return Ok(None);
        }
        if plan.secondary_table.is_none() {
            let name = table_name(&insert.table_name, context.database)?;
            let key = view.key(&name);
            if plan.tenant != context.tenant
                || view.read_key(&name)? != key
                || tx.history_registered(&key).map_err(storage)?
                || !tx
                    .column_read_snapshot()
                    .history_policies()
                    .map_err(storage)?
                    .is_empty()
            {
                return Ok(None);
            }
            crate::indexes::validate_regular_format(view.format_version()?, &plan.schema)?;
            plan.secondary_table = Some(key);
        }
    }
    if insert.ignore && !source.integer_fits_i32() {
        return Ok(None);
    }
    if !crate::storage::column_layout::bulk_load::series_target_eligible(
        tx,
        plan.tenant,
        plan.table,
        plan.primary_index,
        insert.ignore,
    )? {
        return Ok(None);
    }
    Ok(Some(plan))
}

pub(crate) fn execute_column_bulk_load(
    plan: ColumnBulkLoad,
    command: Command,
    input: WriteInput,
    tx: WriteTransaction,
    context: EvalContext<'_>,
    cancel: &AtomicBool,
    sequences: &crate::sequences::Sequences,
) -> Result<Reply> {
    execute_column_bulk_stream(plan, command, tx, context, cancel, sequences, |consume| {
        match input {
            WriteInput::TextLoad(input) => crate::load::stream_text(&input, cancel, consume),
            WriteInput::Rows(rows) => {
                // Source and assignment expressions have finished, including
                // self-reads. Bound the additional target conversion buffers.
                let mut rows = rows.into_iter();
                let limit = crate::storage::column_layout::bulk_load::BLOCK_MAX_ROWS;
                while rows.len() != 0 {
                    check_cancel(cancel)?;
                    consume(rows.by_ref().take(limit).collect())?;
                }
                Ok(())
            }
            _ => Err(storage("invalid column bulk load input")),
        }
    })
}

pub(crate) fn execute_column_bulk_stream(
    plan: ColumnBulkLoad,
    command: Command,
    tx: WriteTransaction,
    context: EvalContext<'_>,
    cancel: &AtomicBool,
    sequences: &crate::sequences::Sequences,
    source: impl FnOnce(&mut dyn FnMut(Vec<Row>) -> Result<()>) -> Result<()>,
) -> Result<Reply> {
    use crate::storage::column_layout::bulk_load::{
        BulkLoadLimits, BulkLoader, estimate_row_bytes,
    };
    let Command::Insert(insert, _) = command else {
        return Err(storage("invalid column bulk load command"));
    };
    let context = EvalContext {
        scope_columns: Some(&plan.scope),
        ..context
    };
    let indices = insert_assignments(&insert, &plan.schema, context)?;
    duplicate_assignments(&insert, &plan.schema, context)?;
    let selected: HashSet<_> = indices.iter().copied().collect();
    let zero_is_auto =
        !crate::variables::sql_mode_enabled(context.sql_mode, "NO_AUTO_VALUE_ON_ZERO");
    let limits = BulkLoadLimits::active();
    let flush_bytes = limits.batch_flush_bytes();
    let mut loader = BulkLoader::begin(
        tx,
        plan.tenant,
        plan.table,
        plan.primary_index,
        plan.schema.clone(),
        limits,
    )?;
    loader.group_integer_inserts();
    let mut pending_rows: Vec<Row> = Vec::new();
    let mut pending_bytes = 0usize;
    let mut row_number = 0usize;
    let mut insert_id = 0u64;
    let mut index_bytes = 0;
    let mut flush_pending = |loader: &mut BulkLoader,
                             pending_rows: &mut Vec<Row>,
                             pending_bytes: &mut usize|
     -> Result<()> {
        if pending_rows.is_empty() {
            return Ok(());
        }
        let batch = std::mem::take(pending_rows);
        *pending_bytes = 0;
        if let Some(table) = &plan.secondary_table {
            crate::indexes::stage_secondary_batch(
                loader.writer(),
                table,
                &plan.schema,
                &batch,
                &mut index_bytes,
                cancel,
            )?;
        }
        if let Some(duplicate) = loader.flush_insert_batch(batch, insert.ignore, cancel)? {
            return Err(duplicate_primary(&plan.schema, &duplicate)?);
        }
        Ok(())
    };
    let stream_result = source(&mut |rows| {
        // Match the existing LOAD path: sequence allocation sees the whole
        // parser batch, independently of the physical object block size.
        let mut prepared = Vec::with_capacity(rows.len());
        for values in rows {
            check_cancel(cancel)?;
            let row = prepare_selected_insert_row(
                values,
                &indices,
                &selected,
                &plan.schema,
                context,
                row_number,
                insert.columns.is_empty(),
            )?;
            row_number += 1;
            prepared.push(row);
        }
        let allocated = sequences.fill(&plan.schema, &mut prepared, zero_is_auto)?;
        if allocated != 0 {
            insert_id = allocated;
        }
        for row in prepared {
            let row_bytes = estimate_row_bytes(&row)?;
            if !pending_rows.is_empty()
                && (pending_rows.len() >= limits.max_block_rows
                    || pending_bytes.saturating_add(row_bytes) > flush_bytes)
            {
                flush_pending(&mut loader, &mut pending_rows, &mut pending_bytes)?;
            }
            pending_bytes = pending_bytes.saturating_add(row_bytes);
            pending_rows.push(row);
        }
        Ok(())
    })
    .and_then(|()| flush_pending(&mut loader, &mut pending_rows, &mut pending_bytes));
    if let Err(mut error) = stream_result {
        if let Err(cleanup) = loader.abort() {
            error
                .message
                .push_str(&format!("; bulk load cleanup failed: {}", cleanup.message));
        }
        return Err(error);
    }
    let affected = loader.commit(cancel)?;
    Ok(Reply {
        affected,
        insert_id,
        ..Default::default()
    })
}

pub(crate) fn execute_generation_load(
    plan: GenerationLoad,
    command: Command,
    input: WriteInput,
    tx: WriteTransaction,
    context: EvalContext<'_>,
    cancel: &AtomicBool,
) -> Result<Reply> {
    let mut generation = tx.begin_generation(&plan.key).map_err(storage)?;
    let reply = generation_load_rows(plan, command, input, &mut generation, context, cancel)?;
    generation
        .publish()
        .map_err(|e| storage(format!("commit outcome unknown: {e}")))?;
    Ok(reply)
}

pub(crate) fn stage_generation_load(
    plan: GenerationLoad,
    command: Command,
    input: WriteInput,
    tx: &mut WriteTransaction,
    context: EvalContext<'_>,
    cancel: &AtomicBool,
) -> Result<Reply> {
    let mut generation = tx.begin_generation_borrowed(&plan.key).map_err(storage)?;
    let result = generation_load_rows(plan, command, input, &mut generation, context, cancel);
    match result {
        Ok(reply) => {
            generation.stage().map_err(storage)?;
            #[cfg(test)]
            CANCEL_AFTER_GENERATION_STAGE.with(|armed| {
                if armed.replace(false) {
                    cancel.store(true, std::sync::atomic::Ordering::Release);
                }
            });
            check_cancel(cancel)?;
            Ok(reply)
        }
        Err(error) => {
            generation.discard();
            Err(error)
        }
    }
}

#[cfg(test)]
thread_local! {
    pub(crate) static CANCEL_AFTER_GENERATION_STAGE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

fn generation_load_rows<T: std::ops::DerefMut<Target = WriteTransaction>>(
    plan: GenerationLoad,
    command: Command,
    input: WriteInput,
    generation: &mut crate::rocks::generation::Generation<T>,
    context: EvalContext<'_>,
    cancel: &AtomicBool,
) -> Result<Reply> {
    use crate::rocks::generation::{Change, Family};
    let Command::Insert(insert, _) = command else {
        return Err(storage("invalid generation command"));
    };
    let WriteInput::TextLoad(input) = input else {
        return Err(storage("invalid generation input"));
    };
    let context = EvalContext {
        scope_columns: Some(&plan.scope),
        ..context
    };
    let indices = insert_assignments(&insert, &plan.schema, context)?;
    duplicate_assignments(&insert, &plan.schema, context)?;
    let selected: HashSet<_> = indices.iter().copied().collect();
    let mut affected = 0u64;
    let mut hidden = 1i64;
    let mut overlay: BTreeMap<String, Vec<u8>> = BTreeMap::new();
    let mut bytes = 0usize;
    let mut sealed = 0usize;
    // Only successfully sealed keys contribute to this bound. Keys above it
    // cannot be in the private generation, even if later input is unordered.
    let mut sealed_max: Option<String> = None;
    let flush = |generation: &mut crate::rocks::generation::Generation<T>,
                 overlay: &mut BTreeMap<String, Vec<u8>>,
                 bytes: &mut usize,
                 sealed: &mut usize,
                 sealed_max: &mut Option<String>|
     -> Result<()> {
        if !overlay.is_empty() {
            let changes = overlay
                .iter()
                .map(|(key, value)| Change {
                    family: Family::Rows,
                    key,
                    value: Some(value),
                })
                .collect::<Vec<_>>();
            *sealed += generation.seal(&changes).map_err(storage)?;
            if let Some((last, _)) = overlay.last_key_value()
                && sealed_max.as_ref().is_none_or(|max| last > max)
            {
                *sealed_max = Some(last.clone());
            }
            overlay.clear();
            *bytes = 0;
        }
        Ok(())
    };
    crate::load::stream_text(&input, cancel, |rows| {
        for (index, values) in rows.into_iter().enumerate() {
            check_cancel(cancel)?;
            let row = prepare_selected_insert_row(
                values,
                &indices,
                &selected,
                &plan.schema,
                context,
                index,
                insert.columns.is_empty(),
            )?;
            let key = if plan.schema.primary.is_empty() {
                let key = row_key(&plan.key, hidden);
                hidden = RowIdLane::Append.advance(hidden)?;
                key
            } else {
                primary_row_key(&plan.key, &plan.schema, &row)?
            };
            if overlay.contains_key(&key)
                || (sealed_max.as_ref().is_some_and(|max| &key <= max)
                    && generation
                        .get(Family::Rows, &key)
                        .map_err(storage)?
                        .is_some())
            {
                if plan.schema.primary.is_empty() {
                    return Err(Error::duplicate_entry("duplicate primary key"));
                }
                return Err(duplicate_primary(&plan.schema, &row)?);
            }
            let value = serde_json::to_vec(&row).map_err(storage)?;
            // Keep enough headroom for the physical prefix and Rocks batch framing.
            let entry = key.len().saturating_add(value.len()).saturating_add(128);
            if entry > 1024 * 1024 {
                return Err(Error::resource("generation row exceeds 1 MiB"));
            }
            if bytes.saturating_add(entry) > 512 * 1024 {
                flush(
                    generation,
                    &mut overlay,
                    &mut bytes,
                    &mut sealed,
                    &mut sealed_max,
                )?;
            }
            bytes += entry;
            overlay.insert(key, value);
            affected += 1;
        }
        flush(
            generation,
            &mut overlay,
            &mut bytes,
            &mut sealed,
            &mut sealed_max,
        )
    })?;
    check_cancel(cancel)?;
    crate::storage::column_blocks::seal_generation(generation, &plan.key, &plan.schema, cancel)?;
    check_cancel(cancel)?;
    if crate::batch::telemetry_enabled() {
        eprintln!(
            "{{\"event\":\"load_generation\",\"rows\":{affected},\"sealed_bytes\":{sealed}}}"
        );
    }
    Ok(Reply {
        affected,
        ..Default::default()
    })
}

/// Bind prepared DML without evaluating values, scanning rows or opening a write transaction.
/// Qualified names must already have passed relation_bind::write.
pub(crate) fn validate_prepare(
    command: &Command,
    view: &View<'_>,
    context: EvalContext<'_>,
) -> Result<()> {
    if crate::sql::projected_write(command) {
        return Ok(());
    }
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
            duplicate_assignments(insert, &schema, context)?;
        }
        Command::Update(statement, limit, _, _) => {
            let Statement::Update { assignments, .. } = statement.as_ref() else {
                unreachable!()
            };
            update_assignments(assignments, &schema, context, true)?;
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
        Command::Delete(delete, _) => {
            delete_order(&delete.order_by, &schema, context)?;
            if let Some(limit) = &delete.limit {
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
        _ => unreachable!(),
    }
    Ok(())
}

fn delete_order(
    order: &[OrderByExpr],
    schema: &Schema,
    context: EvalContext<'_>,
) -> Result<Vec<crate::sort::SortKey>> {
    order
        .iter()
        .map(|item| {
            if item.with_fill.is_some() {
                return Err(Error::unsupported("ORDER BY WITH FILL is not implemented"));
            }
            // MO binds ordinals against its delete projection: stored columns,
            // including the hidden row identity after the visible fields.
            let ordinal = crate::bind::order_position(&item.expr, schema.fields.len() + 1)
                .map_err(|e| Error::new(e.code, "HY000", e.message))?;
            let expression = match ordinal {
                Some(index) if index == schema.fields.len() => {
                    return Err(Error::unsupported(
                        "ORDER BY the hidden row identity is not implemented",
                    ));
                }
                Some(index) => Expr::Identifier(Ident::new(&schema.fields[index].name)),
                None => item.expr.clone(),
            };
            let kind = crate::bind::validate_expr_in(&expression, Some(schema), context)?;
            if kind == Kind::Json
                && !matches!(
                    crate::bind::unparenthesized(&expression),
                    Expr::BinaryOp {
                        op: BinaryOperator::Arrow,
                        ..
                    }
                )
            {
                return Err(Error::unsupported("JSON ordering is not implemented"));
            }
            Ok(crate::sort::SortKey::new(
                expression,
                item.asc,
                item.nulls_first,
            ))
        })
        .collect()
}

pub(crate) fn value_count(row: usize) -> Error {
    Error::new(
        1136,
        "21S01",
        format!("Column count doesn't match value count at row {row}"),
    )
}

fn primary_row_key(table: &str, schema: &Schema, row: &[Cell]) -> Result<String> {
    crate::storage::primary_row_key(table, schema, row)
}

pub(crate) fn primary_value(value: &Cell, field: &Field) -> Result<String> {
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
    Ok(Error::duplicate_entry(format!(
        "Duplicate entry '{value}' for key '{columns}'"
    )))
}

#[cfg(test)]
#[path = "foreign_key_write_tests.rs"]
mod foreign_key_tests;
#[cfg(test)]
#[path = "write_tests.rs"]
mod tests;

fn require_hyphen_format(tx: &WriteTransaction, initialize_format: InitializeFormat) -> Result<()> {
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

fn altered_field_format(field: &Field) -> u64 {
    (match field.kind {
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
    .max(if field.default.is_some() { 53 } else { 1 })
    .max(if field.requires_automatic_timestamp_v68() {
        68
    } else {
        1
    })
    .max(if field.float_display.is_some() { 64 } else { 1 })
    .max(if field.comment.is_empty() { 1 } else { 62 })
}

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

fn alter(
    tx: &WriteTransaction,
    context: EvalContext<'_>,
    object: &ObjectName,
    mut operations: Vec<AlterOperation>,
    cancel: &AtomicBool,
    sequences: &crate::sequences::Sequences,
    initialize_format: fn(&WriteTransaction, FormatFeature) -> Result<()>,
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
    let private_rekey = private_table.filter(|_| private_primary_alter(&operations, &old_schema));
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
    let mut required = 1u64;
    let mut hyphen = false;
    let mut unicode = false;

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
                        required = required.max(59);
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
                required = required.max(altered_field_format(field));
                hyphen |= field.name.contains('-');
                unicode |= !field.name.is_ascii();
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
                    if field.sequence_slot.is_some() {
                        required = required.max(59);
                    }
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
                required = required.max(altered_field_format(field));
                hyphen |= field.name.contains('-');
                unicode |= !field.name.is_ascii();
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
                    required = required.max(59);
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
                        required = required.max(59);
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
                hyphen |= new.contains('-');
                unicode |= !new.is_ascii();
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
                required = required.max(70);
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
        validate_column_schema(&schema, false)?;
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

    let serialized_rows = if rows_changed && column_table.is_none() {
        let mut serialized = Vec::with_capacity(rows.len());
        let mut size = 0usize;
        for ((old_key, _), (new_key, row)) in old_rows.iter().zip(&rows) {
            check_cancel(cancel)?;
            let bytes = serde_json::to_vec(row).map_err(storage)?;
            size = size
                .saturating_add(new_key.len())
                .saturating_add(bytes.len());
            if primary_changed || dropped_column {
                size = size.saturating_add(old_key.len());
            }
            if size > MAX_SCAN {
                return Err(Error::resource(
                    "ALTER TABLE exceeds local-alpha write budget",
                ));
            }
            serialized.push((new_key.clone(), bytes));
        }
        serialized
    } else {
        Vec::new()
    };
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
        required = required.max(3);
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
    }
    let data = serde_json::to_vec(&schema).map_err(storage)?;
    check_cancel(cancel)?;

    required = required.max(if schema.extended_primary_format() {
        65
    } else {
        1
    });
    required = required.max(if schema.comment.is_empty() { 1 } else { 76 });
    required = required.max(
        if schema
            .indexes
            .iter()
            .any(|index| !index.prefix_lengths.is_empty())
        {
            76
        } else {
            1
        },
    );
    required = required.max(if schema.foreign_keys.is_empty() {
        1
    } else {
        70
    });
    if required >= 46 {
        initialize_format(tx, FormatFeature::PersistedType)?;
    }
    if required >= 59 {
        crate::indexes::initialize(tx)?;
    }
    if required >= 76 {
        initialize_format(tx, FormatFeature::TableMetadata)?;
    }
    if required > 1 {
        let mut format = tx.open_table(FORMAT).map_err(storage)?;
        let version = format
            .get("version")
            .map_err(storage)?
            .map_or(1, |value| value.value());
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
    if rows_changed && column_table.is_none() {
        let mut table = tx.open_table(ROWS).map_err(storage)?;
        if primary_changed || dropped_column {
            for (key, _) in &old_rows {
                check_cancel(cancel)?;
                table.remove(key.as_str()).map_err(storage)?;
            }
        }
        for (key, bytes) in serialized_rows {
            check_cancel(cancel)?;
            table
                .insert(key.as_str(), bytes.as_slice())
                .map_err(storage)?;
        }
        drop(table);
        #[cfg(test)]
        crate::ownership::checkpoint("alter_rows_written")?;
    }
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

#[derive(Clone)]
pub(crate) struct UpdateAssignment {
    pub column: usize,
    pub expression: Expr,
    pub position: usize,
}

pub(crate) struct ProjectedTarget {
    pub name: String,
    pub schema: Schema,
    pub start: usize,
    pub key: usize,
}

impl ProjectedTarget {
    fn project<'a>(
        &self,
        row: &'a Row,
        output: &Schema,
        prefix: &str,
    ) -> Result<Option<(&'a str, &'a [Cell])>> {
        if row.len() != output.fields.len() {
            return Err(storage("invalid joined write projection row"));
        }
        match row.get(self.key) {
            Some(Cell::Null) => Ok(None),
            Some(Cell::Text(key)) if key.starts_with(prefix) => {
                let original = row
                    .get(self.start..self.start + self.schema.fields.len())
                    .ok_or_else(|| storage("invalid joined write projection row"))?;
                Ok(Some((key, original)))
            }
            _ => Err(storage("invalid joined write row identity")),
        }
    }
}

pub(crate) struct UpdateTarget {
    pub row: ProjectedTarget,
    pub assignments: Vec<UpdateAssignment>,
}

pub(crate) struct MaterializedDelete {
    pub targets: Vec<ProjectedTarget>,
    pub output: Schema,
    pub rows: Vec<Row>,
}

pub(crate) struct MaterializedUpdate {
    pub targets: Vec<UpdateTarget>,
    pub output: Schema,
    pub rows: Vec<Row>,
}

pub(crate) struct CloneInput {
    pub source: String,
    pub schema: Schema,
    pub auto_increment_starts: HashMap<usize, u64>,
}

pub(crate) enum WriteInput {
    Rows(Vec<Row>),
    Load(Vec<Row>),
    TextLoad(crate::load::TextInput),
    Update(Box<MaterializedUpdate>),
    Delete(Box<MaterializedDelete>),
    Clone(Box<CloneInput>),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ReferentialOperation {
    Insert,
    Update,
    Delete,
}

struct ReferentialRoot {
    name: String,
    schema: Schema,
    changes: Vec<(String, Option<Vec<u8>>)>,
    operation: ReferentialOperation,
    fresh_hidden_ids: Option<RangeInclusive<u64>>,
    lineage: HashMap<String, String>,
    column_original: HashMap<String, Vec<Cell>>,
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
    schema: Schema,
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
                schema: root.schema,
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
                schema: state.schema,
                changes,
                column_original,
            });
        }
    }
    Ok(prepared)
}

#[derive(Default)]
struct PendingColumns {
    inner: crate::storage::column_blocks::Pending,
}

pub(crate) fn dml_rows(
    view: &View<'_>,
    name: &str,
    schema: &Schema,
    selection: Option<&Expr>,
    context: EvalContext<'_>,
    cancel: &AtomicBool,
) -> Result<Vec<(String, Row)>> {
    if view.column_table(name)?.is_some()
        && let Some((index, values)) = crate::query::secondary_lookup(selection, schema, context)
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

fn column_write_sort_key(
    table: &str,
    schema: &Schema,
    kinds: &[Kind],
    key: &str,
    row: &Row,
) -> Result<Vec<u8>> {
    if schema.primary.is_empty() {
        let id = crate::storage::column_hidden_row_id(table, key)?;
        crate::storage::column_format::sort_key_field(&Kind::Uint64, &Cell::UInt(id))
    } else {
        let values = schema
            .primary
            .iter()
            .map(|&i| row[i].clone())
            .collect::<Vec<_>>();
        crate::storage::column_format::sort_key(kinds, &values)
    }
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
fn stage_column_table_write(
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
        column_write_sort_key(&table_key, schema, &primary_kinds, row_key, row)
    };

    let mut changes_map: BTreeMap<&str, Option<&Vec<u8>>> = BTreeMap::new();
    for (key, value) in changes {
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
    if posting_changes.is_some() {
        crate::ownership::checkpoint("index_rows_written")?;
    }
    Ok(changes_map.len() as u64)
}

fn stage_column_insert(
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

fn apply_row_changes<K: AsRef<str>, V: AsRef<[u8]>>(
    tx: &WriteTransaction,
    changes: impl IntoIterator<Item = (K, Option<V>)>,
    cancel: &AtomicBool,
) -> Result<()> {
    let mut data = tx.open_table(ROWS).map_err(storage)?;
    for (key, value) in changes {
        check_cancel(cancel)?;
        if let Some(bytes) = value {
            data.insert(key.as_ref(), bytes.as_ref()).map_err(storage)?;
        } else {
            data.remove(key.as_ref()).map_err(storage)?;
        }
    }
    Ok(())
}

fn finish_dense_rows(
    tx: &WriteTransaction,
    blocks: impl IntoIterator<Item = (Schema, std::collections::BTreeSet<String>)>,
    mut pending: Option<&mut PendingColumns>,
    cancel: &AtomicBool,
) -> Result<()> {
    #[cfg(test)]
    let mut blocks = blocks.into_iter().peekable();
    #[cfg(test)]
    if blocks.peek().is_some() {
        CANCEL_AFTER_ROWS.with(|armed| {
            if armed.replace(false) {
                cancel.store(true, std::sync::atomic::Ordering::Release);
            }
        });
    }
    for (schema, prefixes) in blocks {
        if let Some(pending) = pending.as_deref_mut() {
            pending.inner.add(tx, schema, prefixes, cancel)?;
        } else {
            let mut pending = crate::storage::column_blocks::Pending::default();
            pending.add(tx, schema, prefixes, cancel)?;
            pending.flush(tx, cancel)?;
        }
    }
    Ok(())
}

fn apply_referential_writes(
    tx: &WriteTransaction,
    view: &View<'_>,
    roots: Vec<ReferentialRoot>,
    cancel: &AtomicBool,
    pending: Option<&mut PendingColumns>,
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
    let mut prepared = Vec::with_capacity(writes.len());
    let mut column_writes = Vec::new();
    let mut blocks = Vec::new();
    for write in writes {
        if let Some((tenant, col_schema)) = view.column_table(&write.name)? {
            column_writes.push((tenant, col_schema, write));
            continue;
        }
        let table_key = view.key(&write.name);
        let postings = crate::fulltext::postings::prepare(
            tx,
            &table_key,
            &write.schema,
            &write.changes,
            cancel,
        )?;
        let indexes =
            crate::indexes::prepare(tx, &table_key, &write.schema, &write.changes, cancel)?;
        if let Some(prefixes) = crate::storage::column_blocks::dense_prefixes(&write.changes) {
            blocks.push((write.schema, prefixes));
        }
        prepared.push((table_key, write.changes, indexes, postings));
    }
    check_cancel(cancel)?;
    let batched_indexes = prepared.iter().any(|(_, _, indexes, _)| {
        indexes
            .as_ref()
            .is_some_and(crate::indexes::PreparedWrite::is_batched)
    });
    if batched_indexes {
        for (_, changes, indexes, _) in &prepared {
            if indexes
                .as_ref()
                .is_some_and(crate::indexes::PreparedWrite::is_batched)
            {
                crate::indexes::apply_prepared(tx, indexes.as_ref(), changes)?;
            }
        }
        #[cfg(test)]
        crate::ownership::checkpoint("index_entries_written")?;
    }
    if !prepared.is_empty() {
        apply_row_changes(
            tx,
            prepared.iter().flat_map(|(_, changes, _, _)| {
                changes.iter().map(|(key, value)| (key, value.as_deref()))
            }),
            cancel,
        )?;
    }
    #[cfg(test)]
    crate::ownership::checkpoint("index_rows_written")?;
    for (_, changes, indexes, postings) in &prepared {
        if !indexes
            .as_ref()
            .is_some_and(crate::indexes::PreparedWrite::is_batched)
        {
            crate::indexes::apply_prepared(tx, indexes.as_ref(), changes)?;
        }
        crate::fulltext::postings::apply(tx, postings.as_ref())?;
    }
    #[cfg(test)]
    crate::ownership::checkpoint("fulltext_postings_written")?;
    if !batched_indexes {
        #[cfg(test)]
        crate::ownership::checkpoint("index_entries_written")?;
    }
    finish_dense_rows(tx, blocks, pending, cancel)?;
    let mut deleted: u64 = prepared
        .iter()
        .map(|(_, changes, _, _)| {
            changes.iter().filter(|(_, value)| value.is_none()).count() as u64
        })
        .sum();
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

#[cfg(test)]
thread_local! {
    pub(crate) static CANCEL_AFTER_ROWS: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Apply an already checked branch delta through the normal row/index owner.
pub(crate) fn apply_branch_delta(
    tx: &WriteTransaction,
    view: &View<'_>,
    name: String,
    schema: Schema,
    changes: Vec<(String, Option<Vec<u8>>)>,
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
            column_original: HashMap::new(),
        }],
        cancel,
        None,
    )?;
    Ok(())
}

fn execute_joined_delete(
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
        affected: apply_referential_writes(tx, view, roots, cancel, None)?,
        ..Default::default()
    })
}

fn execute_multi_update(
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
    let mut requires_variable_vectors = false;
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
            requires_variable_vectors |= has_variable_vector(&new, &target.schema);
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
        let data = if column {
            None
        } else {
            Some(tx.open_table(ROWS).map_err(storage)?)
        };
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
            if let Some(data) = &data {
                if data.get(old_key.as_str()).map_err(storage)?.is_none() {
                    return Err(storage("multi-table UPDATE source row disappeared"));
                }
                if !old_keys.contains(&new_key)
                    && data.get(new_key.as_str()).map_err(storage)?.is_some()
                {
                    return Err(duplicate_primary(&target.schema, &new)?);
                }
            }
            lineage.insert(old_key, new_key.clone());
            replacements.insert(new_key, Some(bytes));
        }
        drop(data);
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
    if requires_variable_vectors {
        let mut format = tx.open_table(FORMAT).map_err(storage)?;
        let version = format
            .get("version")
            .map_err(storage)?
            .map_or(1, |value| value.value());
        format.insert("version", version.max(5)).map_err(storage)?;
    }
    apply_referential_writes(tx, &view, roots, cancel, None)?;
    Ok(Reply {
        affected,
        ..Default::default()
    })
}

type InitializeFormat = fn(&WriteTransaction, FormatFeature) -> Result<()>;

#[derive(Clone, Copy)]
#[allow(dead_code)] // The session owner connects staged execution in the next slice.
enum DmlTarget<'a> {
    Native(&'a WriteTransaction),
    Staged(&'a ReadTransaction),
}

impl DmlTarget<'_> {
    fn rows(&self) -> Result<crate::kv::Table<'_, &'static str, &'static [u8]>> {
        match self {
            Self::Native(tx) => tx.open_table(ROWS),
            Self::Staged(tx) => tx.open_workspace_rows(),
        }
        .map_err(storage)
    }

    fn entries(&self) -> Result<crate::kv::Table<'_, &'static str, u8>> {
        match self {
            Self::Native(tx) => tx.open_table(crate::storage::SECONDARY_ENTRIES),
            Self::Staged(tx) => tx.open_workspace_entries(),
        }
        .map_err(storage)
    }

    fn native(&self) -> Result<&WriteTransaction> {
        match self {
            Self::Native(tx) => Ok(tx),
            Self::Staged(_) => Err(Error::unsupported(
                "statement requires a native write transaction",
            )),
        }
    }
}

#[allow(clippy::type_complexity)]
fn staged_replace(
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

#[cfg(test)]
pub(crate) fn take_staged_lineage_probes_for_test() -> usize {
    STAGED_LINEAGE_PROBES.with(|probes| probes.replace(0))
}

#[cfg(test)]
thread_local! {
    static STAGED_LINEAGE_PROBES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

fn apply_target_writes(
    target: DmlTarget<'_>,
    view: &View<'_>,
    mut roots: Vec<ReferentialRoot>,
    cancel: &AtomicBool,
    pending: Option<&mut PendingColumns>,
) -> Result<u64> {
    let DmlTarget::Staged(snapshot) = target else {
        return apply_referential_writes(target.native()?, view, roots, cancel, pending);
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
    let mut old_rows = root.column_original.clone();
    if column.is_none() {
        crate::indexes::validate_regular_format(view.format_version()?, &root.schema)?;
        let rows = target.rows()?;
        for (key, _) in &root.changes {
            if let Some(value) = rows.get(key.as_str()).map_err(storage)? {
                old_rows.insert(
                    key.clone(),
                    serde_json::from_slice(value.value()).map_err(storage)?,
                );
            }
        }
    }
    let mut column_changes = BTreeMap::new();
    let column_index = if let Some((column_tenant, schema)) = column {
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
                sort_key: column_write_sort_key(&table_key, &schema, &kinds, row_key, row)?.into(),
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
            let row: Row = serde_json::from_slice(value).map_err(storage)?;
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
        }
        Some(index)
    } else {
        None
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
        cancel,
    )?;
    if column_index.is_some() {
        for (key, delta) in column_changes {
            writes.put_column(key, delta).map_err(storage)?;
        }
    } else {
        let mut rows = target.rows()?;
        for (key, value) in &root.changes {
            match value {
                Some(value) => {
                    rows.insert(key.as_str(), value.as_slice())
                        .map_err(storage)?;
                }
                None => {
                    rows.remove(key.as_str()).map_err(storage)?;
                }
            }
        }
    }
    Ok(root.changes.len() as u64)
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

fn replace_column_table(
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

pub(crate) fn execute(
    (command, selected_rows): (Command, Option<WriteInput>),
    (tx, source_view): (&WriteTransaction, &View<'_>),
    context: EvalContext<'_>,
    cancel: &AtomicBool,
    sequences: &crate::sequences::Sequences,
    creator: &crate::views::Creator,
    initialize_format: fn(&WriteTransaction, FormatFeature) -> Result<()>,
) -> Result<Reply> {
    execute_with_columns(
        (command, selected_rows),
        (DmlTarget::Native(tx), source_view),
        context,
        cancel,
        sequences,
        (creator, initialize_format),
        None,
    )
}

#[allow(dead_code)] // The session owner connects staged execution in the next slice.
pub(crate) fn execute_staged(
    command: Command,
    snapshot: &ReadTransaction,
    view: &View<'_>,
    context: EvalContext<'_>,
    cancel: &AtomicBool,
    sequences: &crate::sequences::Sequences,
    creator: &crate::views::Creator,
) -> Result<Reply> {
    let writes = snapshot
        .sql_writes()
        .ok_or_else(|| storage("missing SQL workspace"))?;
    if !matches!(view, View::Read(tx, _, _) if std::ptr::eq(*tx, snapshot)) {
        return Err(storage("staged DML snapshot does not match view"));
    }
    let checkpoint = writes.checkpoint();
    let result = execute_with_columns(
        (command, None),
        (DmlTarget::Staged(snapshot), view),
        context,
        cancel,
        sequences,
        (creator, |_, _| {
            Err(Error::unsupported("staged format initialization"))
        }),
        None,
    );
    if result.is_err() {
        writes.rollback_to(checkpoint);
    }
    result
}

fn execute_with_columns(
    (command, selected_rows): (Command, Option<WriteInput>),
    (target, source_view): (DmlTarget<'_>, &View<'_>),
    context: EvalContext<'_>,
    cancel: &AtomicBool,
    sequences: &crate::sequences::Sequences,
    (creator, initialize_format): (&crate::views::Creator, InitializeFormat),
    pending: Option<&mut PendingColumns>,
) -> Result<Reply> {
    let database = context.database;
    let role = creator.role;
    let view = match target {
        DmlTarget::Native(tx) => View::Write(tx, context.tenant, None),
        DmlTarget::Staged(tx) => match source_view {
            View::Read(_, tenant, temporary) => View::Read(tx, *tenant, *temporary),
            _ => return Err(storage("staged DML requires a read view")),
        },
    };
    let _ddl_column_access = matches!(
        command,
        Command::Create(..)
            | Command::Truncate(..)
            | Command::Drop(..)
            | Command::DropDatabase(..)
            | Command::Alter(..)
            | Command::CreateIndex(..)
            | Command::DropIndex(..)
    )
    .then(|| view.column_access())
    .flatten();
    if matches!(&command, Command::Delete(delete, _) if crate::sql::projected_delete(delete)) {
        let Some(WriteInput::Delete(input)) = selected_rows else {
            return Err(storage("missing materialized DELETE projection"));
        };
        return execute_joined_delete(*input, target.native()?, &view, cancel);
    }
    if crate::sql::projected_update(&command) {
        let tx = target.native()?;
        let Some(WriteInput::Update(update)) = selected_rows else {
            return Err(storage("missing materialized UPDATE projection"));
        };
        return execute_multi_update(*update, tx, context, cancel, sequences);
    }
    let selected_rows = match selected_rows {
        Some(WriteInput::TextLoad(input)) => {
            let tx = target.native()?;
            let Command::Insert(insert, parameters) = &command else {
                return Err(storage("unexpected text LOAD write command"));
            };
            let mut reply = Reply::default();
            let mut batches = 0usize;
            let mut columns = PendingColumns::default();
            crate::load::stream_text(&input, cancel, |rows| {
                batches += 1;
                let batch = execute_with_columns(
                    (
                        Command::Insert(insert.clone(), *parameters),
                        Some(WriteInput::Load(rows)),
                    ),
                    (target, source_view),
                    context,
                    cancel,
                    sequences,
                    (creator, initialize_format),
                    Some(&mut columns),
                )?;
                reply.affected = reply.affected.saturating_add(batch.affected);
                if batch.insert_id != 0 {
                    reply.insert_id = batch.insert_id;
                }
                Ok(())
            })?;
            columns.inner.flush(tx, cancel)?;
            if batches == 0 {
                return execute(
                    (command, Some(WriteInput::Load(Vec::new()))),
                    (tx, source_view),
                    context,
                    cancel,
                    sequences,
                    creator,
                    initialize_format,
                );
            }
            return Ok(reply);
        }
        selected_rows => selected_rows,
    };
    let mut clone_input = None;
    let mut load_input = false;
    let selected_rows = match selected_rows {
        Some(WriteInput::Rows(rows)) => Some(rows),
        Some(WriteInput::Load(rows)) => {
            load_input = true;
            Some(rows)
        }
        Some(WriteInput::Clone(input)) => {
            clone_input = Some(*input);
            None
        }
        None => None,
        Some(WriteInput::TextLoad(_)) => {
            return Err(storage("text LOAD input bypassed streaming dispatch"));
        }
        Some(WriteInput::Update(_) | WriteInput::Delete(_)) => {
            return Err(storage("unexpected multi-table UPDATE write input"));
        }
    };
    if !matches!(
        &command,
        Command::Insert(..) | Command::Update(..) | Command::Delete(..)
    ) {
        let tx = target.native()?;
        return match command {
            Command::CreateDataBranch { .. }
            | Command::MergeDataBranch { .. }
            | Command::DiffDataBranch { .. }
            | Command::CreateSnapshot { .. }
            | Command::DropSnapshot { .. }
            | Command::RestoreAccount { .. }
            | Command::RestoreDatabase { .. }
            | Command::RestoreTable { .. }
            | Command::RestoreCluster { .. } => Err(storage(
                "snapshot command bypassed persistent write dispatch",
            )),
            Command::DropDatabase(name, if_exists) => {
                let DropDatabasePlan {
                    tables,
                    column_ranges,
                    columns,
                } = match preflight_drop_database(tx, &view, context.tenant, &name, cancel) {
                    Ok(plan) => plan,
                    Err(error) if error.code == 1049 && if_exists => return Ok(Reply::default()),
                    Err(error) if error.code == 1049 => {
                        return Err(Error::new(
                            1008,
                            "HY000",
                            format!("Can't drop database '{name}'; database doesn't exist"),
                        ));
                    }
                    Err(error) => return Err(error),
                };
                let start = view.key(&format!("{name}."));
                let end = view.key(&format!("{name}/"));
                check_cancel(cancel)?;
                for (tenant, table) in columns {
                    crate::storage::column_catalog::detach(tx, tenant, table).map_err(storage)?;
                }
                // Once mutation starts, finish without cancellation; storage failures
                // discard the whole write transaction at the session boundary.
                let mut legacy_ranges = Vec::with_capacity(column_ranges.len() + 1);
                crate::indexes::cleanup_range(tx, &start, &end)?;
                let mut next = start;
                for (column_start, column_end) in column_ranges {
                    if next < column_start {
                        legacy_ranges.push((next, column_start));
                    }
                    next = column_end;
                }
                if next < end {
                    legacy_ranges.push((next, end));
                }
                for (start, end) in &legacy_ranges {
                    tx.open_table(ROWS)
                        .map_err(storage)?
                        .retain_in(start.as_str()..end.as_str(), |_, _| false)
                        .map_err(storage)?;
                }
                #[cfg(test)]
                crate::ownership::checkpoint("cleanup_rows_removed")?;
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
                crate::publication_storage::remove_subscription(
                    tx,
                    view.format_version()?,
                    context.tenant,
                    &name,
                )?;
                // Once DDL mutation starts, finish related metadata cleanup before
                // observing cancellation; otherwise an explicit transaction could
                // retain grants for a deleted and subsequently recreated object.
                let finish_cleanup = AtomicBool::new(false);
                crate::ownership::remove_database(tx, context.tenant, &name, &finish_cleanup)?;
                crate::database_privileges::remove_database(tx, context.tenant, &name)?;
                crate::table_privileges::remove_database(
                    tx,
                    context.tenant,
                    &name,
                    &finish_cleanup,
                )?;
                crate::views::remove_database(tx, context.tenant, &name)?;
                #[cfg(test)]
                crate::ownership::checkpoint("database_grants_removed")?;
                Ok(Reply::default())
            }
            Command::CreateDatabase(name, if_not_exists, source) => {
                if view.contains_database(&name)? {
                    return if if_not_exists {
                        Ok(Reply::default())
                    } else {
                        Err(duplicate_database(&name))
                    };
                }
                let key = view.key(&name);
                if name.contains('-') {
                    require_hyphen_format(tx, initialize_format)?;
                }
                if !name.is_ascii() {
                    require_unicode_name_format(tx, initialize_format)?;
                }
                let id = crate::object_ids::create_database(tx, &key)?;
                if let Some(source) = source {
                    crate::object_ids::record_database_sql(tx, id, &source)?;
                }
                crate::ownership::record(tx, context.tenant, &name, role, initialize_format)?;
                Ok(Reply {
                    affected: 1,
                    ..Default::default()
                })
            }
            Command::Create(
                mut create,
                extracted_index_options,
                inferred_schema,
                wide_auto_increment_start,
                _,
            ) => {
                let name = table_name(&create.name, database)?;
                protect_system_table(&view, &name)?;
                view.database_exists(name.split('.').next().unwrap())?;
                let catalog = tx.open_table(CATALOG).map_err(storage)?;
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
                    None => {
                        let mut schema = schema(&create, true, &extracted_index_options)?;
                        crate::default_expr::bind_schema(&create, &mut schema)?;
                        schema
                    }
                };
                match &create.comment {
                    Some(CommentDef::WithEq(comment) | CommentDef::WithoutEq(comment)) => {
                        schema.comment.clone_from(comment);
                    }
                    Some(CommentDef::AfterColumnDefsWithoutEq(_)) => {
                        return Err(Error::unsupported(
                            "table comment placement is not implemented",
                        ));
                    }
                    None if create.query.is_some() => schema.comment.clear(),
                    None => {}
                }
                schema.created_time = Some(creation_time(context)?);
                for field in &mut schema.fields {
                    bind_timestamp_default(field, context)?;
                }
                if schema.fields.iter().any(|f| f.auto_increment) {
                    let option = wide_auto_increment_start
                        .or_else(|| create.auto_increment_offset.map(u64::from));
                    let start = match option {
                        Some(start) if start != 0 => start,
                        _ => context.auto_increment_offset,
                    };
                    if let Some(input) = clone_input.as_ref() {
                        sequences.create_cloned(
                            tx,
                            &mut schema,
                            start,
                            &input.auto_increment_starts,
                        )?;
                    } else {
                        sequences.create(tx, &mut schema, start)?;
                    }
                }
                crate::object_ids::initialize_schema(
                    tx,
                    &view.key(name.split('.').next().unwrap()),
                    &mut schema,
                )?;
                drop(catalog);
                if clone_input
                    .as_ref()
                    .is_some_and(|input| !input.schema.foreign_keys.is_empty())
                {
                    return Err(Error::unsupported(
                        "CREATE TABLE CLONE with foreign keys is not implemented",
                    ));
                }
                if create.clone.is_none() {
                    crate::foreign_keys::bind_create(&mut schema, &create, &view, database)?;
                }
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
                    .max(if schema.comment.is_empty() { 1 } else { 76 })
                    .max(
                        if schema
                            .indexes
                            .iter()
                            .any(|index| !index.prefix_lengths.is_empty())
                        {
                            76
                        } else {
                            1
                        },
                    )
                    .max(
                        if schema
                            .fields
                            .iter()
                            .any(Field::requires_automatic_timestamp_v68)
                        {
                            68
                        } else {
                            1
                        },
                    )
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
                    .max(if schema.foreign_keys.is_empty() {
                        1
                    } else {
                        70
                    })
                    .max(if schema.indexes.iter().any(Index::is_ivfflat) {
                        69
                    } else {
                        1
                    })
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
                if required >= 69 {
                    crate::ivfflat::initialize(tx)?;
                }
                if required >= 76 {
                    initialize_format(tx, FormatFeature::TableMetadata)?;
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
                if name.contains('-') || schema.fields.iter().any(|field| field.name.contains('-'))
                {
                    require_hyphen_format(tx, initialize_format)?;
                }
                if !name.is_ascii()
                    || schema.fields.iter().any(|field| !field.name.is_ascii())
                    || schema.indexes.iter().any(|index| !index.name.is_ascii())
                {
                    require_unicode_name_format(tx, initialize_format)?;
                }
                // CLONE copies raw rows below, bypassing ordinary posting writes.
                // Its indexes remain scan-only until they are explicitly rebuilt.
                if !create.temporary
                    && clone_input.is_none()
                    && schema
                        .indexes
                        .iter()
                        .any(|index| index.is_fulltext() && index.parser == "json_value")
                {
                    initialize_format(tx, FormatFeature::TableMetadata)?;
                    crate::fulltext::postings::initialize(tx)?;
                    for index in schema
                        .indexes
                        .iter()
                        .filter(|index| index.is_fulltext() && index.parser == "json_value")
                    {
                        let postings =
                            crate::fulltext::postings::backfill(&key, index, &[], cancel)?;
                        crate::fulltext::postings::apply(tx, Some(&postings))?;
                    }
                }
                if tx.column_candidate() && !create.temporary {
                    validate_column_schema(&schema, create.query.is_some())?;
                    let id = schema.id.ok_or_else(|| storage("missing table identity"))?;
                    let column_schema = crate::storage::column_catalog::SchemaVersion::new(
                        1,
                        schema.fields.clone(),
                        schema.indexes.clone(),
                    )
                    .map_err(storage)?;
                    initialize_format(tx, FormatFeature::BranchMetadata)?;
                    crate::storage::column_mvcc::Publisher::initialize_in(tx).map_err(storage)?;
                    crate::object_ids::reserve_column_ids_in(
                        tx,
                        crate::object_ids::ColumnIdKind::Row,
                        1,
                    )?;
                    crate::storage::column_catalog::create(tx, context.tenant, id, &column_schema)
                        .map_err(storage)?;
                    crate::storage::column_catalog::activate_new_table(tx, context.tenant, id)
                        .map_err(storage)?;
                }
                let mut catalog = tx.open_table(CATALOG).map_err(storage)?;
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
                #[cfg(test)]
                if !schema.comment.is_empty() {
                    crate::ownership::checkpoint("table_comment_catalog_written")?;
                }
                crate::ownership::record(tx, context.tenant, &name, role, initialize_format)?;
                if tx.column_candidate() && !create.temporary {
                    tx.record_new_column_table(
                        context.tenant,
                        schema.id.ok_or_else(|| storage("missing table identity"))?,
                    );
                    #[cfg(test)]
                    if CANCEL_AFTER_COLUMN_CREATE.with(|armed| armed.replace(false)) {
                        cancel.store(true, std::sync::atomic::Ordering::Release);
                        check_cancel(cancel)?;
                    }
                }
                if let Some(input) = clone_input {
                    // Catalog mutation has started. Finish the complete raw copy so a
                    // recoverable cancellation cannot expose a partially cloned table.
                    let finish = AtomicBool::new(false);
                    let target_column = tx.column_candidate() && !create.temporary;
                    let source_column = source_view.column_table(&input.source)?.is_some();
                    if target_column || source_column {
                        clone_column_data(
                            CloneRelation {
                                view: source_view,
                                name: &input.source,
                            },
                            tx,
                            CloneRelation {
                                view: &view,
                                name: &name,
                            },
                            &schema,
                            context.tenant,
                            target_column,
                            &finish,
                        )?;
                    } else {
                        crate::storage::clone_rows(
                            source_view,
                            &input.source,
                            tx,
                            &view,
                            &name,
                            &finish,
                        )?;
                        crate::indexes::clone(
                            (source_view, &input.source, &input.schema),
                            tx,
                            &view,
                            &name,
                            &schema,
                            &finish,
                        )?;
                        crate::ivfflat::clone(
                            (source_view, &input.source, &input.schema),
                            tx,
                            &view,
                            &name,
                            &schema,
                            &finish,
                        )?;
                    }
                    #[cfg(test)]
                    crate::ownership::checkpoint("clone_data_written")?;
                }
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
                        (
                            Command::Insert(insert, 0),
                            selected_rows.map(WriteInput::Rows),
                        ),
                        (tx, source_view),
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
                    vec![(Some(name.clone()), columns, unique, options)],
                )?;
                let index = indexes.pop().expect("one index definition");
                crate::schema::check_fulltext_columns(&schema.indexes, &index)?;
                if crate::schema::duplicate_ivfflat(&schema.indexes, &index) {
                    return Err(Error::unsupported(
                        "Multiple IVFFLAT indexes are not allowed to use the same column",
                    ));
                }
                let private_table =
                    private_column_table(tx, &view, &table, context.tenant, &schema)?;
                if private_table.is_some() && index.is_fulltext() {
                    return Err(Error::unsupported(
                        "fulltext index creation on a private table requires autocommit",
                    ));
                }
                let index_name = index.name.clone();
                schema.indexes.push(index);
                schema.indexes.sort_by_key(|index| !index.unique);
                crate::object_ids::initialize_schema(
                    tx,
                    &view.key(table.split('.').next().unwrap()),
                    &mut schema,
                )?;
                let position = schema
                    .indexes
                    .iter()
                    .position(|index| index.name == index_name)
                    .ok_or_else(|| storage("new index definition is missing"))?;
                let index = &schema.indexes[position];
                if crate::fulltext::json::needs_validation(&schema, index) {
                    view.for_each_row(&table, cancel, None, None, None, &mut |(_, row)| {
                        crate::fulltext::json::validate_document(index, &row, cancel)?;
                        Ok(true)
                    })?;
                }
                let posting_changes = if crate::fulltext::postings::eligible(index)
                    && view.temporary(&table)?.is_none()
                {
                    if let Some((algorithm, changes)) = crate::fulltext::postings::backfill_run(
                        &view, &table, &schema, index, cancel,
                    )? {
                        schema.indexes[position].algorithm = algorithm;
                        Some(changes)
                    } else {
                        let rows = view.rows(&table, cancel, None)?;
                        Some(crate::fulltext::postings::backfill(
                            &view.key(&table),
                            index,
                            &rows,
                            cancel,
                        )?)
                    }
                } else {
                    None
                };
                let index = &schema.indexes[position];
                let changes = if index.is_fulltext() {
                    None
                } else if index.is_ivfflat() {
                    if view.temporary(&table)?.is_some() {
                        return Err(Error::unsupported(
                            "IVFFLAT indexes on temporary tables are not implemented",
                        ));
                    }
                    Some(crate::indexes::Changes::ivfflat(
                        crate::ivfflat::prepare_backfill(
                            tx, &view, &table, &schema, index, cancel,
                        )?,
                    ))
                } else {
                    let rows = if index.shares_primary() {
                        Vec::new()
                    } else {
                        view.rows(&table, cancel, None)?
                    };
                    crate::indexes::prepare_backfill(
                        tx,
                        &view.key(&table),
                        &schema,
                        index,
                        rows,
                        cancel,
                    )?
                };
                let data = serde_json::to_vec(&schema).map_err(storage)?;
                check_cancel(cancel)?;
                // From here, storage errors are fatal and the complete write transaction is discarded.
                initialize_format(tx, FormatFeature::PersistedType)?;
                if !index.prefix_lengths.is_empty() {
                    initialize_format(tx, FormatFeature::TableMetadata)?;
                    let mut format = tx.open_table(FORMAT).map_err(storage)?;
                    let version = format
                        .get("version")
                        .map_err(storage)?
                        .map_or(1, |value| value.value());
                    format.insert("version", version.max(76)).map_err(storage)?;
                }
                crate::indexes::initialize(tx)?;
                if posting_changes.is_some() {
                    initialize_format(tx, FormatFeature::TableMetadata)?;
                    crate::fulltext::postings::initialize(tx)?;
                }
                if index.is_ivfflat() {
                    crate::ivfflat::initialize(tx)?;
                }
                if schema.indexes.iter().any(|index| !index.name.is_ascii()) {
                    require_unicode_name_format(tx, initialize_format)?;
                }
                if let Some(id) = private_table {
                    crate::storage::column_catalog::set_private_indexes(
                        tx,
                        context.tenant,
                        id,
                        &schema.indexes,
                    )
                    .map_err(storage)?;
                }
                crate::indexes::apply(tx, changes)?;
                crate::fulltext::postings::apply(tx, posting_changes.as_ref())?;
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
                let Some(position) = schema.indexes.iter().position(|index| index.name == name)
                else {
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
                let private_table =
                    private_column_table(tx, &view, &table, context.tenant, &schema)?;
                let index = schema.indexes.remove(position);
                if private_table.is_some() && !index.is_regular() {
                    return Err(Error::unsupported(
                        "dropping a special index on a private table requires autocommit",
                    ));
                }
                crate::foreign_keys::validate_dependencies(&view, &table, &schema)?;
                let data = serde_json::to_vec(&schema).map_err(storage)?;
                check_cancel(cancel)?;
                // Once mutation starts, storage errors discard the complete transaction.
                if let Some(id) = private_table {
                    crate::storage::column_catalog::set_private_indexes(
                        tx,
                        context.tenant,
                        id,
                        &schema.indexes,
                    )
                    .map_err(storage)?;
                }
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
            Command::Alter(object, operations) => alter(
                tx,
                context,
                &object,
                operations,
                cancel,
                sequences,
                initialize_format,
            ),
            Command::CreateView(object, query, source) => {
                crate::relation_bind::validate_view_aliases(&query)?;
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
                let expanded_relations = crate::sql::is_multi(&query)
                    || crate::query::has_subquery(&query)
                    || crate::sql::has_derived(&query);
                let query = if expanded_relations {
                    query
                } else {
                    crate::relation_bind::query(&query, true)?
                };
                crate::views::validate_dependencies(&query, &view, database, &name, cancel)?;
                let mut bound = expanded_relations || crate::aggregate::needed(&query);
                let mut schema = if bound {
                    crate::views::bound_schema(&query, &view, context, cancel)?
                } else {
                    crate::views::ensure_legacy_readable(&query)?;
                    let (legacy_schema, needs_binding) =
                        crate::views::schema_for_create(&query, &view, context, cancel)?;
                    if needs_binding {
                        bound = true;
                        crate::views::bound_schema(&query, &view, context, cancel)?
                    } else {
                        legacy_schema
                    }
                };
                if bound
                    && !matches!(crate::sql::compile_stored(&query.to_string(), false),
                    Ok(crate::sql::Command::Select(ref parsed, 0)) if parsed == &query)
                {
                    return Err(Error::unsupported("view definition cannot be rebound"));
                }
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
                    bound,
                };
                check_cancel(cancel)?;
                initialize_format(tx, FormatFeature::PersistedType)?;
                crate::indexes::initialize(tx)?;
                crate::views::require_metadata_format(tx)?;
                if definition.bound {
                    initialize_format(tx, FormatFeature::BranchMetadata)?;
                    crate::views::require_bound_format(tx)?;
                }
                if definition.invoker {
                    crate::views::require_invoker_format(tx)?;
                }
                if !name.is_ascii() || schema.fields.iter().any(|field| !field.name.is_ascii()) {
                    require_unicode_name_format(tx, initialize_format)?;
                }
                if name.contains('-') || schema.fields.iter().any(|field| field.name.contains('-'))
                {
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
                crate::ownership::record(tx, context.tenant, &name, role, initialize_format)?;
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
                tx.history_check_drop(&view.key(&name))
                    .map_err(history_drop_error)?;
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
                let drop_table = || -> Result<Reply> {
                    let schema = match view.schema(&name) {
                        Ok(schema) if schema.view && if_exists => return Ok(Reply::default()),
                        Ok(schema) if schema.view => {
                            return Err(Error::new(1146, "42S02", format!("no such table {name}")));
                        }
                        Ok(schema) => schema,
                        Err(e) if if_exists && e.code == 1146 => return Ok(Reply::default()),
                        Err(e) => return Err(e),
                    };
                    let column_table = preflight_drop_table(tx, &view, &name, &schema, cancel)?;
                    if column_table {
                        let table = schema
                            .id
                            .ok_or_else(|| storage("missing relation identity"))?;
                        let private =
                            private_column_table(tx, &view, &name, context.tenant, &schema)?;
                        crate::storage::column_catalog::detach(tx, context.tenant, table)
                            .map_err(storage)?;
                        if let Some(id) = private {
                            tx.drop_new_column_table(context.tenant, id)
                                .map_err(storage)?;
                        } else {
                            tx.retire_column_table(context.tenant, table)
                                .map_err(storage)?;
                        }
                    }
                    let start = format!("{}/", view.key(&name));
                    let end = format!("{}0", view.key(&name));
                    if !column_table {
                        tx.open_table(ROWS)
                            .map_err(storage)?
                            .retain_in(start.as_str()..end.as_str(), |_, _| false)
                            .map_err(storage)?;
                        #[cfg(test)]
                        crate::ownership::checkpoint("cleanup_rows_removed")?;
                    }
                    crate::indexes::cleanup_range(tx, &start, &end)?;
                    #[cfg(test)]
                    crate::ownership::checkpoint("cleanup_indexes_removed")?;
                    let archived = {
                        let db = name
                            .split_once('.')
                            .ok_or_else(|| storage("invalid relation name"))?
                            .0;
                        let db_id = crate::object_ids::database_id(tx, &view.key(db))?;
                        tx.history_drop_catalog(&view.key(&name), db_id)
                            .map_err(history_drop_error)?
                    };
                    if !archived {
                        tx.open_table(CATALOG)
                            .map_err(storage)?
                            .remove(view.key(&name).as_str())
                            .map_err(storage)?;
                    }
                    let finish_cleanup = AtomicBool::new(false);
                    crate::ownership::remove_table(tx, context.tenant, &name, &finish_cleanup)?;
                    crate::table_privileges::remove_table(
                        tx,
                        context.tenant,
                        &name,
                        &finish_cleanup,
                    )?;
                    #[cfg(test)]
                    crate::ownership::checkpoint("table_grants_removed")?;
                    Ok(Reply::default())
                };
                tx.history_drop_statement(&view.key(&name), drop_table)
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
                        Ok(schema) if schema.view => {
                            tables.push(object);
                            continue;
                        }
                        Ok(_) => (),
                        Err(error) if if_exists && error.code == 1146 => {
                            tables.push(object);
                            continue;
                        }
                        Err(error) => return Err(error),
                    }
                    {
                        tx.history_check_drop(&view.key(&name))
                            .map_err(history_drop_error)?;
                        if tx.history_registered(&view.key(&name)).map_err(storage)? {
                            return Err(Error::unsupported(
                                "multiple DROP involving a history-protected table is not implemented",
                            ));
                        }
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
                        (tx, source_view),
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
                if !schema.foreign_keys.is_empty() {
                    return Err(Error::unsupported(
                        "TRUNCATE a table with foreign keys is not implemented",
                    ));
                }
                crate::foreign_keys::reject_drop(&view, &name)?;
                if view.column_table(&name)?.is_some() {
                    tx.history_check_drop(&view.key(&name))
                        .map_err(history_drop_error)?;
                    if tx.history_registered(&view.key(&name)).map_err(storage)? {
                        return Err(Error::unsupported(
                            "TRUNCATE of a history-protected column table is not implemented",
                        ));
                    }
                    let old = schema.id.ok_or_else(|| storage("missing table identity"))?;
                    let private = private_column_table(tx, &view, &name, context.tenant, &schema)?;
                    let start = format!("{}/", view.key(&name));
                    let end = format!("{}0", view.key(&name));
                    crate::indexes::cleanup_range_preserving_ivfflat_centroids(tx, &start, &end)?;
                    if schema.sequence.is_some() {
                        sequences.create(tx, &mut schema, 1)?;
                    }
                    replace_column_table(
                        tx,
                        &view,
                        &name,
                        context.tenant,
                        &mut schema,
                        old,
                        private,
                    )?;
                    return Ok(Reply::default());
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
                crate::indexes::cleanup_range_preserving_ivfflat_centroids(tx, &start, &end)?;
                #[cfg(test)]
                crate::ownership::checkpoint("cleanup_indexes_removed")?;
                #[cfg(test)]
                crate::ownership::checkpoint("truncate_rows")?;
                Ok(Reply::default())
            }
            _ => Err(Error::unsupported("write statement is not implemented")),
        };
    }
    {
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
        let mut column_original = HashMap::new();
        let mut update_lineage = HashMap::new();
        let mut changed_bytes = 0;
        let mut insert_id = 0;
        let mut fresh_hidden_ids = None;
        let mut matched_update = None;
        let mut requires_variable_vectors = false;
        match &command {
            Command::Insert(insert, _) => {
                // The target layout belongs to this statement's view. Only
                // candidate rows and their conflicts change during the batch.
                let column_table = view.column_table(&name)?;
                if column_table.is_some()
                    && (!matches!(&insert.on, None | Some(OnInsert::DuplicateKeyUpdate(_)))
                        || insert.overwrite
                        || insert.or.is_some()
                        || (!load_input
                            && !insert.source.as_ref().is_some_and(|source| {
                                matches!(source.body.as_ref(), SetExpr::Values(_))
                                    || (matches!(source.body.as_ref(), SetExpr::Select(_))
                                        && selected_rows.is_some())
                            })))
                {
                    return Err(Error::unsupported(
                        "column candidate does not support this INSERT form",
                    ));
                }
                let indices = insert_assignments(insert, &schema, context)?;
                let conflict_assignments = duplicate_assignments(insert, &schema, context)?;
                let selected = indices.iter().copied().collect::<HashSet<_>>();
                let batch_rows = match insert.source.as_ref().unwrap().body.as_ref() {
                    SetExpr::Values(values) => values.rows.len(),
                    SetExpr::Select(_) => selected_rows.as_ref().map_or(0, Vec::len),
                    _ => return Err(storage("invalid INSERT source")),
                };
                let row_lane = RowIdLane::for_batch(batch_rows);
                fresh_hidden_ids =
                    if schema.primary.is_empty() && column_table.is_some() && batch_rows != 0 {
                        Some(crate::object_ids::reserve_column_ids_in(
                            target.native()?,
                            crate::object_ids::ColumnIdKind::Row,
                            batch_rows as u64,
                        )?)
                    } else {
                        None
                    };
                let mut column_hidden = fresh_hidden_ids.clone();
                let mut hidden = if schema.primary.is_empty() && column_hidden.is_none() {
                    Some(next_row_id(target.native()?, &view.key(&name), row_lane)?)
                } else {
                    None
                };
                let mut rows = Vec::new();
                let mut input_bytes = 0;
                let bounded_input = load_input
                    || !insert
                        .source
                        .as_ref()
                        .is_some_and(|source| matches!(source.body.as_ref(), SetExpr::Select(_)));
                let compact_primary = if !bounded_input
                    && matches!(target, DmlTarget::Native(_))
                    && !insert.ignore
                    && !insert.replace_into
                    && !insert.overwrite
                    && insert.or.is_none()
                    && insert.on.is_none()
                    && schema.sequence.is_none()
                    && schema.indexes.is_empty()
                    && schema.foreign_keys.is_empty()
                    && !schema.fields.iter().any(|field| {
                        field.auto_increment
                            || matches!(field.kind, Kind::Vector(_) | Kind::Vector64(_))
                    })
                    && column_table.is_none()
                    && crate::foreign_keys::dependents(&view, &name)?.is_empty()
                {
                    schema
                        .single_primary()
                        .filter(|&column| schema.fields[column].kind.is_integer())
                } else {
                    None
                };
                let mut compact = CompactInsert::default();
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
                    let row = match values {
                        InputRow::Selected(values) => prepare_selected_insert_row(
                            values,
                            &indices,
                            &selected,
                            &schema,
                            context,
                            row_index,
                            insert.columns.is_empty(),
                        )?,
                        InputRow::Values(values) => {
                            let count = values.len();
                            if count != indices.len() && !(count == 0 && insert.columns.is_empty())
                            {
                                return Err(value_count(row_index + 1));
                            }
                            let mut row = vec![Cell::Null; schema.fields.len()];
                            for (index, field) in schema.fields.iter().enumerate() {
                                if count == 0 || !selected.contains(&index) {
                                    row[index] = default_assignment(field, context)?;
                                }
                            }
                            for (expr, index) in values.iter().zip(&indices) {
                                row[*index] =
                                    assignment(expr, &schema.fields[*index], None, &[], context)?;
                            }
                            row.into_iter()
                                .zip(&schema.fields)
                                .map(|(v, f)| {
                                    if f.auto_increment && matches!(v, Cell::Null) {
                                        Ok(v)
                                    } else {
                                        coerce_in_session(v, f, context)
                                    }
                                })
                                .collect::<Result<Row>>()?
                        }
                    };
                    if let Some(primary) = compact_primary {
                        let id =
                            crate::storage::primary_id(&row[primary], &schema.fields[primary])?;
                        compact.push(id, &row)?;
                        continue;
                    }
                    if bounded_input {
                        input_bytes += serde_json::to_vec(&row).map_err(storage)?.len();
                        if input_bytes > MAX_SCAN {
                            return Err(Error::resource("write set exceeds 16 MiB"));
                        }
                    }
                    requires_variable_vectors |= has_variable_vector(&row, &schema);
                    rows.push(row);
                }
                check_cancel(cancel)?;
                if let Some(primary) = compact_primary {
                    return compact.apply(
                        target.native()?,
                        &view.key(&name),
                        schema,
                        primary,
                        cancel,
                    );
                }
                insert_id = sequences.fill(
                    &schema,
                    &mut rows,
                    !crate::variables::sql_mode_enabled(context.sql_mode, "NO_AUTO_VALUE_ON_ZERO"),
                )?;
                if insert.replace_into
                    && (matches!(target, DmlTarget::Staged(_))
                        || (column_table.is_some() && !schema.primary.is_empty()))
                {
                    let (replacement_changes, originals, affected) =
                        staged_replace(&view, &name, &schema, rows, context, cancel)?;
                    changes = replacement_changes;
                    column_original = originals;
                    matched_update = Some(affected);
                } else if insert.ignore
                    || matches!(&insert.on, Some(OnInsert::DuplicateKeyUpdate(_)))
                {
                    fresh_hidden_ids = None;
                    let table_key = view.key(&name);
                    let duplicate_target = DuplicateTarget {
                        column: column_table.as_ref(),
                        view: &view,
                        tx: target,
                        name: &name,
                        table: &table_key,
                        schema: &schema,
                        cancel,
                    };
                    let mut state = DuplicateState::default();
                    let mut affected = 0;
                    for (row_index, row) in rows.into_iter().enumerate() {
                        check_cancel(cancel)?;
                        let key = if schema.primary.is_empty() {
                            let id = if let Some(ids) = column_hidden.as_mut() {
                                ids.next().ok_or_else(|| {
                                    Error::resource("hidden row identity exhausted")
                                })? as i64
                            } else {
                                let id = hidden.ok_or_else(|| {
                                    Error::resource("hidden row identity exhausted")
                                })?;
                                if row_index + 1 < batch_rows {
                                    hidden = Some(row_lane.advance(id)?);
                                }
                                id
                            };
                            row_key(&table_key, id)
                        } else {
                            primary_row_key(&table_key, &schema, &row)?
                        };
                        let action = if insert.ignore {
                            DuplicateAction::Ignore
                        } else {
                            DuplicateAction::Update {
                                assignments: &conflict_assignments,
                                context: &context,
                            }
                        };
                        affected += state.apply(&duplicate_target, (key, row), action)?;
                    }
                    sequences.advance_update(&schema, &state.sequence_values)?;
                    column_original = state.originals;
                    for (key, row) in state.rows {
                        let bytes = serde_json::to_vec(&row).map_err(storage)?;
                        if bounded_input {
                            changed_bytes += bytes.len();
                            if changed_bytes > MAX_SCAN {
                                return Err(Error::resource("write set exceeds 16 MiB"));
                            }
                        }
                        changes.push((key, Some(bytes)));
                    }
                    matched_update = Some(affected);
                } else if !bounded_input
                    && !insert.replace_into
                    && let Some(ids) = column_hidden.as_mut()
                    && schema.indexes.is_empty()
                    && schema.foreign_keys.is_empty()
                    && schema.sequence.is_none()
                    && schema.fields.iter().all(|field| {
                        !field.auto_increment
                            && field.sequence_slot.is_none()
                            && (field.kind.is_integer() || field.kind.is_text())
                    })
                    && let Some((tenant, stored)) = column_table.as_ref()
                    && crate::foreign_keys::dependents(&view, &name)?.is_empty()
                {
                    // The source is fully bound and converted. A fresh range
                    // makes every row distinct without encoding SQL row keys,
                    // sorting them and decoding the same rows from JSON.
                    let tx = target.native()?;
                    let table = stored.id.ok_or_else(|| storage("missing table identity"))?;
                    let index = crate::storage::column_primary_index(stored)?;
                    let affected = rows.len() as u64;
                    if ids.is_empty()
                        || *ids.start() == 0
                        || ids.end() - ids.start() + 1 != affected
                    {
                        return Err(storage("invalid reserved hidden row range"));
                    }
                    for (row_id, row) in ids.zip(rows) {
                        check_cancel(cancel)?;
                        let sort_key = crate::storage::column_format::sort_key_field(
                            &Kind::Uint64,
                            &Cell::UInt(row_id),
                        )?;
                        stage_column_insert(tx, *tenant, table, index, row_id, sort_key, row)?;
                    }
                    return Ok(Reply {
                        affected,
                        insert_id,
                        ..Default::default()
                    });
                } else {
                    let data = if column_table.is_some() {
                        None
                    } else {
                        Some(target.rows()?)
                    };
                    let table_key = view.key(&name);
                    let integer_primary = schema
                        .single_primary()
                        .filter(|&column| schema.fields[column].kind.is_integer());
                    let mut integers = HashSet::new();
                    let mut keys = HashSet::new();
                    for (row_index, row) in rows.into_iter().enumerate() {
                        check_cancel(cancel)?;
                        let (key, unique) = if let Some(column) = integer_primary {
                            let id =
                                crate::storage::primary_id(&row[column], &schema.fields[column])?;
                            (row_key(&table_key, id), integers.insert(id))
                        } else if schema.primary.is_empty() {
                            let id = if let Some(ids) = column_hidden.as_mut() {
                                ids.next().ok_or_else(|| {
                                    Error::resource("hidden row identity exhausted")
                                })? as i64
                            } else {
                                let id = hidden.ok_or_else(|| {
                                    Error::resource("hidden row identity exhausted")
                                })?;
                                if row_index + 1 < batch_rows {
                                    hidden = Some(row_lane.advance(id)?);
                                }
                                id
                            };
                            let key = row_key(&table_key, id);
                            let unique = keys.insert(key.clone());
                            (key, unique)
                        } else {
                            let key = primary_row_key(&table_key, &schema, &row)?;
                            let unique = keys.insert(key.clone());
                            (key, unique)
                        };
                        if !unique
                            || if let Some(data) = &data {
                                data.get(key.as_str()).map_err(storage)?.is_some()
                            } else {
                                false
                            }
                        {
                            if schema.primary.is_empty() {
                                return Err(Error::duplicate_entry("duplicate primary key"));
                            }
                            return Err(duplicate_primary(&schema, &row)?);
                        }
                        let bytes = serde_json::to_vec(&row).map_err(storage)?;
                        if bounded_input {
                            changed_bytes += bytes.len();
                            if changed_bytes > MAX_SCAN {
                                return Err(Error::resource("write set exceeds 16 MiB"));
                            }
                        }
                        changes.push((key, Some(bytes)));
                    }
                }
            }
            Command::Update(statement, limit, _, _) => {
                let Statement::Update { assignments, .. } = statement.as_ref() else {
                    unreachable!()
                };
                let assignments = update_assignments(assignments, &schema, context, true)?;
                let limit = limit.as_ref().map_or(Ok(u64::MAX), |limit| {
                    crate::expr::row_count(
                        limit,
                        EvalContext {
                            subqueries: None,
                            ..context
                        },
                        "LIMIT",
                    )
                })?;
                let auto_columns = assignments
                    .iter()
                    .filter(|(index, _)| schema.fields[*index].auto_increment)
                    .map(|(index, _)| *index)
                    .collect::<HashSet<_>>();
                let mut sequence_values = HashMap::new();
                let mut matched = 0u64;
                let mut staged = Vec::new();
                let mut old_keys = HashSet::new();
                let rows = dml_rows(&view, &name, &schema, selection, context, cancel)?;
                // The statement holds one write view until all changes have
                // been validated. Resolve the target layout once for this view.
                let column = view.column_table(&name)?.is_some();
                let table_key = view.key(&name);
                for (key, row) in rows {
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
                    let new = updated_row(&row, &assignments, &schema, context)?;
                    if !auto_columns.is_empty() {
                        crate::sequences::Sequences::record_update(
                            &schema,
                            &new,
                            &auto_columns,
                            &mut sequence_values,
                        )?;
                    }
                    if new != row {
                        if column {
                            column_original.insert(key.clone(), row);
                        }
                        requires_variable_vectors |= has_variable_vector(&new, &schema);
                        let bytes = serde_json::to_vec(&new).map_err(storage)?;
                        changed_bytes += bytes.len();
                        if changed_bytes > MAX_SCAN {
                            return Err(Error::resource("write set exceeds 16 MiB"));
                        }
                        old_keys.insert(key.clone());
                        staged.push((key, bytes, new));
                    }
                }
                sequences.advance_update(&schema, &sequence_values)?;
                let mut new_keys = HashSet::new();
                let data = if column { None } else { Some(target.rows()?) };
                let mut replacements = BTreeMap::new();
                for key in &old_keys {
                    replacements.insert(key.clone(), None);
                }
                for (old_key, bytes, row) in staged {
                    check_cancel(cancel)?;
                    let key = if schema.primary.is_empty() {
                        old_key.clone()
                    } else {
                        primary_row_key(&table_key, &schema, &row)?
                    };
                    if !new_keys.insert(key.clone()) {
                        return Err(duplicate_primary(&schema, &row)?);
                    }
                    if !old_keys.contains(&key)
                        && if let Some(data) = &data {
                            data.get(key.as_str()).map_err(storage)?.is_some()
                        } else {
                            false
                        }
                    {
                        return Err(duplicate_primary(&schema, &row)?);
                    }
                    update_lineage.insert(old_key, key.clone());
                    replacements.insert(key, Some(bytes));
                }
                changes.extend(replacements);
                matched_update = Some(matched);
            }
            Command::Delete(delete, _) => {
                let limit_context = EvalContext {
                    subqueries: None,
                    ..context
                };
                let limit = if let Some(limit) = &delete.limit {
                    crate::bind::validate_expr_in(limit, None, limit_context)?;
                    crate::expr::row_count(limit, limit_context, "LIMIT")?
                } else {
                    u64::MAX
                };
                let orders = delete_order(&delete.order_by, &schema, context)?;
                if limit != 0 {
                    let column = view.column_table(&name)?.is_some();
                    let mut mark = |key, row| {
                        if column {
                            column_original.insert(key, row);
                        }
                    };
                    let mut sort = (!orders.is_empty()).then(|| {
                        crate::sort::RowOrder::new(
                            orders.iter().map(|order| order.direction).collect(),
                            usize::try_from(limit).unwrap_or(usize::MAX),
                            context.spill_budget.cloned().unwrap_or_default(),
                        )
                    });
                    let mut sort_bytes = 0usize;
                    let mut sequence = 0u64;
                    // Nested predicates need a closed scan on a write view, and
                    // secondary lookups validate the complete candidate set.
                    // Even without LIMIT, retain only matches. Mutations
                    // are applied after the scan completes successfully.
                    let stream = column
                        && orders.is_empty()
                        && !selection.is_some_and(|e| {
                            crate::query::has_subquery(e) || crate::fulltext::contains(e)
                        })
                        && crate::query::secondary_lookup(selection, &schema, context).is_none();
                    let mut select_row = |(key, row): (String, Row)| -> Result<bool> {
                        check_cancel(cancel)?;
                        let ordinal = sequence;
                        sequence += 1;
                        if !stream
                            && let Some(e) = selection
                            && truth(eval(e, Some(&schema), &row, context)?)? != Some(true)
                        {
                            return Ok(true);
                        }
                        if let Some(sort) = &mut sort {
                            let keys = orders
                                .iter()
                                .map(|order| eval(&order.expression, Some(&schema), &row, context))
                                .collect::<Result<Row>>()?;
                            let mut row = row;
                            row.push(Cell::Text(key));
                            sort_bytes = sort_bytes
                                .saturating_add(crate::aggregate::external::pair_len(&keys, &row));
                            if sort_bytes > MAX_SCAN {
                                return Err(Error::resource(
                                    "ordered DELETE exceeds 16 MiB selection budget",
                                ));
                            }
                            sort.push(row, keys, ordinal, cancel)?;
                        } else {
                            changes.push((key.clone(), None));
                            mark(key, row);
                            return Ok((changes.len() as u64) < limit);
                        }
                        Ok(true)
                    };
                    if stream {
                        let filter = selection.map(|e| {
                            crate::expr::CompiledFilter::compile(e, Some(&schema), context)
                        });
                        let mut matches = |row: &[Cell]| {
                            let Some(filter) = &filter else {
                                return Ok(true);
                            };
                            Ok(truth(filter.eval(Some(&schema), row, context)?)? == Some(true))
                        };
                        view.scan_rows(
                            &name,
                            cancel,
                            crate::storage::RowScan {
                                point: crate::expr::primary_key(selection, &schema, context),
                                ..Default::default()
                            },
                            filter.as_ref().map(|_| crate::storage::ScanPrefilter {
                                projection: &[],
                                filter: &mut matches,
                            }),
                            &mut select_row,
                        )?;
                    } else {
                        for row in dml_rows(&view, &name, &schema, selection, context, cancel)? {
                            if !select_row(row)? {
                                break;
                            }
                        }
                    }
                    if let Some(sort) = sort {
                        for mut row in sort.into_rows(cancel)? {
                            check_cancel(cancel)?;
                            let Some(Cell::Text(key)) = row.pop() else {
                                return Err(storage("missing ordered DELETE row key"));
                            };
                            changes.push((key.clone(), None));
                            mark(key, row);
                        }
                    }
                }
            }
            _ => unreachable!(),
        }
        if changed_bytes > MAX_SCAN {
            return Err(Error::resource("write set exceeds 16 MiB"));
        }
        let affected = matched_update.unwrap_or(changes.len() as u64);
        if requires_variable_vectors {
            let mut format = target.native()?.open_table(FORMAT).map_err(storage)?;
            let version = format
                .get("version")
                .map_err(storage)?
                .map(|v| v.value())
                .unwrap_or(1);
            format.insert("version", version.max(5)).map_err(storage)?;
        }
        let operation = match &command {
            Command::Insert(_, _) => ReferentialOperation::Insert,
            Command::Update(..) => ReferentialOperation::Update,
            Command::Delete(_, _) => ReferentialOperation::Delete,
            _ => unreachable!(),
        };
        let referential_affected = apply_target_writes(
            target,
            &view,
            vec![ReferentialRoot {
                name,
                schema,
                changes,
                operation,
                fresh_hidden_ids,
                lineage: update_lineage,
                column_original,
            }],
            cancel,
            pending,
        )?;
        let affected = if operation == ReferentialOperation::Delete {
            referential_affected
        } else {
            affected
        };
        Ok(Reply {
            affected,
            insert_id,
            ..Default::default()
        })
    }
}

#[cfg(test)]
mod staged_tests {
    use super::*;
    use crate::kv::ReadableDatabase;
    use std::sync::Arc;

    fn staged_dml(column: bool) {
        let dir = std::env::temp_dir().join(format!(
            "mors-staged-{}-{:?}-{column}",
            std::process::id(),
            std::thread::current().id()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let db = crate::kv::Database::builder()
            .create(dir.join(crate::storage::DATABASE_FILE))
            .unwrap();
        if column {
            db.enable_column_candidate();
        }
        let cancel = AtomicBool::new(false);
        let like = crate::like::Patterns::default();
        let regexp = crate::regexp::Patterns::default();
        let zone = crate::time_zone::TimeZone::utc();
        let context = EvalContext {
            database: "default",
            current_role: "moadmin",
            tenant: 0,
            last_insert_id: 0,
            autocommit: false,
            transaction_isolation: "READ-COMMITTED",
            transaction_read_only: false,
            sql_mode: "",
            character_set_results: "utf8mb4",
            auto_increment_offset: 1,
            max_allowed_packet: crate::types::MAX_SQL_REQUEST as u64,
            wait_timeout: crate::variables::DEFAULT_IDLE_TIMEOUT,
            interactive_timeout: crate::variables::DEFAULT_IDLE_TIMEOUT,
            lock_wait_timeout: 50,
            privilege_cache_enabled: false,
            privilege_cache_global: false,
            remap_hint: false,
            protected_databases: "",
            protected_databases_global: "",
            query_results: None,
            view_security_invoker: false,
            time_zone: &zone,
            block_encryption_mode: "aes-128-ecb",
            fulltext_relevancy_algorithm: "",
            fulltext_bloom_filter_pushdown: false,
            ivf_probe_limit: 1,
            ivf_preload_entries: false,
            fulltext: None,
            fulltext_filter: false,
            user_variables: None,
            statement_time: std::time::SystemTime::now(),
            password_policy: Default::default(),
            division_by_zero_is_error: false,
            cancel: &cancel,
            like_patterns: &like,
            regexp_patterns: &regexp,
            subqueries: None,
            candidate_primary_in: None,
            outer: None,
            scope_columns: None,
            exists_only: false,
            evaluation_cache: None,
            validate_in_range_constants: crate::expr::validate_in_range_constants,
            spill_budget: None,
            join_reorder_forbidden: false,
            lock_trace: None,
        };
        let creator = crate::views::Creator {
            role: None,
            user: None,
            definer: None,
        };
        let sequences = crate::sequences::Sequences::memory();
        let init = |tx: &WriteTransaction, _: FormatFeature| crate::indexes::initialize(tx);
        {
            let tx = db.begin_write().unwrap();
            tx.open_table(FORMAT)
                .unwrap()
                .insert(
                    "version",
                    if column {
                        crate::storage::column_catalog::HOT_V2_FORMAT_VERSION
                    } else {
                        1
                    },
                )
                .unwrap();
            tx.open_table(DATABASES)
                .unwrap()
                .insert("default", 1)
                .unwrap();
            tx.open_table(CATALOG).unwrap();
            tx.open_table(ROWS).unwrap();
            crate::object_ids::migrate(&tx).unwrap();
            crate::indexes::initialize(&tx).unwrap();
            tx.commit().unwrap();
        }
        for sql in [
            "CREATE TABLE t(id BIGINT PRIMARY KEY, u BIGINT, v BIGINT, UNIQUE KEY uk(u), KEY ix(v))",
            "INSERT INTO t VALUES(1,10,100),(2,20,200)",
        ] {
            let native = db.begin_write().unwrap();
            let view = View::Write(&native, 0, None);
            let access = view.column_access();
            execute(
                (crate::sql::compile(sql, &[], false).unwrap(), None),
                (&native, &view),
                context,
                &cancel,
                &sequences,
                &creator,
                init,
            )
            .unwrap_or_else(|error| panic!("{sql}: {error:?}"));
            drop(access);
            if column && sql.starts_with("INSERT") {
                let id = *crate::object_ids::reserve_column_ids_in(
                    &native,
                    crate::object_ids::ColumnIdKind::Transaction,
                    1,
                )
                .unwrap()
                .start();
                let outcome = crate::storage::column_mvcc::Publisher::publish_in(
                    native,
                    id,
                    None,
                    None,
                    |tx, seq| {
                        tx.for_each_column_row(|tenant, table, index, row| {
                            crate::storage::column_layout::commit_row(
                                tx,
                                tenant,
                                table,
                                Some(index),
                                seq,
                                row,
                            )
                        })
                    },
                );
                assert!(matches!(
                    outcome,
                    crate::storage::column_mvcc::CommitOutcome::Committed(_)
                ));
            } else {
                native.commit().unwrap();
            }
        }
        if column {
            use crate::object_ids::{ColumnIdKind, reserve_column_ids};
            use crate::storage::{column_format, column_layout, column_mvcc};
            let snapshot = db.begin_read().unwrap();
            let view = View::Read(&snapshot, 0, None);
            let access = view.column_access();
            let schema = view.schema("default.t").unwrap();
            let read = column_mvcc::ReadView::borrow_snapshot(&snapshot).unwrap();
            let key = column_format::sort_key_field(&schema.fields[0].kind, &Cell::Int(1)).unwrap();
            let identity = column_layout::lookup(
                &read,
                0,
                schema.id.unwrap(),
                schema.primary_id.unwrap(),
                &key,
                100,
                65536,
            )
            .unwrap()
            .unwrap();
            let reserve = |kind| *reserve_column_ids(&db, kind, 1).unwrap().start();
            let candidate = column_layout::prepare_seal(
                &read,
                0,
                schema.id.unwrap(),
                reserve(ColumnIdKind::Block),
                &schema.primary,
                &[identity],
                column_layout::SealBudget {
                    max_rows: 100,
                    max_bytes: 65536,
                    max_blocks: 10,
                },
            )
            .unwrap();
            let transaction = reserve(ColumnIdKind::Transaction);
            let generation = reserve(ColumnIdKind::Generation);
            assert!(matches!(
                column_layout::publish_seal(
                    db.begin_write().unwrap(),
                    transaction,
                    generation,
                    candidate
                ),
                column_mvcc::CommitOutcome::Committed(_)
            ));
            drop(read);
            drop(access);
            drop(snapshot);
        }
        let writes = Arc::new(crate::rocks::sql_writes::SqlWrites::default());
        let tx = db.begin_read().unwrap().with_sql_writes(writes.clone());
        let view = View::Read(&tx, 0, None);
        let _access = view.column_access();
        let exec = |sql: &str| {
            execute_staged(
                crate::sql::compile(sql, &[], false).unwrap(),
                &tx,
                &view,
                context,
                &cancel,
                &sequences,
                &creator,
            )
        };
        let scan = || {
            let mut rows = Vec::new();
            view.for_each_row("default.t", &cancel, None, None, None, &mut |(_, row)| {
                rows.push(row);
                Ok(true)
            })
            .unwrap();
            rows.sort_by_key(|row| {
                if let Cell::Int(n) = row[0] {
                    n
                } else {
                    panic!("unexpected key")
                }
            });
            rows
        };
        exec("INSERT INTO t VALUES(3,30,300)").unwrap();
        exec("UPDATE t SET u=11, v=101 WHERE id=1").unwrap();
        let point = writes.checkpoint();
        exec("DELETE FROM t WHERE id=2").unwrap();
        assert_eq!(
            scan(),
            vec![
                vec![Cell::Int(1), Cell::Int(11), Cell::Int(101)],
                vec![Cell::Int(3), Cell::Int(30), Cell::Int(300)]
            ]
        );
        let Command::Select(range, _) = crate::sql::compile(
            "SELECT id, u, v FROM t WHERE id >= 1 AND id < 3",
            &[],
            false,
        )
        .unwrap() else {
            unreachable!()
        };
        let (range_reply, _) =
            crate::query::select(&range, &view, context, &cancel, false, |_| Ok(None)).unwrap();
        assert_eq!(
            range_reply.rows,
            vec![vec![Cell::Int(1), Cell::Int(11), Cell::Int(101)]]
        );
        let schema = view.schema("default.t").unwrap();
        let uk = schema.indexes.iter().find(|index| index.unique).unwrap();
        let ix = schema.indexes.iter().find(|index| !index.unique).unwrap();
        assert_eq!(
            crate::storage::lookup(&view, "default.t", &schema, uk, &[Cell::Int(11)], &cancel)
                .unwrap()
                .len(),
            1
        );
        assert_eq!(
            crate::storage::lookup(&view, "default.t", &schema, ix, &[Cell::Int(101)], &cancel)
                .unwrap()
                .len(),
            1
        );
        for index in [uk, ix] {
            let value = if index.unique { 11 } else { 101 };
            let keys = crate::storage::lookup(
                &view,
                "default.t",
                &schema,
                index,
                &[Cell::Int(value)],
                &cancel,
            )
            .unwrap();
            let mut indexed_rows = Vec::new();
            view.for_each_row_by_key("default.t", keys, &cancel, &mut |(_, row)| {
                indexed_rows.push(row);
                Ok(true)
            })
            .unwrap();
            assert_eq!(
                indexed_rows,
                vec![vec![Cell::Int(1), Cell::Int(11), Cell::Int(101)]]
            );
        }
        assert_eq!(
            exec("INSERT INTO t VALUES(4,11,400)").unwrap_err().code,
            1062
        );
        assert_eq!(
            exec("INSERT INTO t VALUES(4,40,400),(5,11,500)")
                .unwrap_err()
                .code,
            1062
        );
        assert_eq!(scan().len(), 2);
        writes.rollback_to(point);
        assert_eq!(scan().len(), 3);
        assert_eq!(
            crate::storage::lookup(&view, "default.t", &schema, uk, &[Cell::Int(20)], &cancel)
                .unwrap()
                .len(),
            1
        );
        let replace_point = writes.checkpoint();
        let mut replace =
            crate::sql::compile("INSERT INTO t VALUES(4,20,400)", &[], false).unwrap();
        let Command::Insert(insert, _) = &mut replace else {
            unreachable!()
        };
        insert.replace_into = true;
        assert_eq!(
            execute_staged(replace, &tx, &view, context, &cancel, &sequences, &creator)
                .unwrap()
                .affected,
            2
        );
        assert_eq!(
            scan().iter().map(|row| row[0].clone()).collect::<Vec<_>>(),
            vec![Cell::Int(1), Cell::Int(3), Cell::Int(4)]
        );
        writes.rollback_to(replace_point);
        if column {
            exec("DELETE FROM t WHERE id=1").unwrap();
            exec("INSERT INTO t VALUES(1,12,102)").unwrap();
            exec("UPDATE t SET id=4 WHERE id=1").unwrap();
            assert_eq!(
                scan().iter().map(|r| r[0].clone()).collect::<Vec<_>>(),
                vec![Cell::Int(2), Cell::Int(3), Cell::Int(4)]
            );
            let mut rows = Vec::new();
            view.for_each_row(
                "default.t",
                &cancel,
                Some(4),
                None,
                None,
                &mut |(_, row)| {
                    rows.push(row);
                    Ok(true)
                },
            )
            .unwrap();
            assert_eq!(rows.len(), 1);
            assert_eq!(
                crate::storage::lookup(&view, "default.t", &schema, uk, &[Cell::Int(12)], &cancel)
                    .unwrap()
                    .len(),
                1
            );
            assert_eq!(
                crate::storage::lookup(&view, "default.t", &schema, ix, &[Cell::Int(102)], &cancel)
                    .unwrap()
                    .len(),
                1
            );
            assert!(
                crate::storage::lookup(&view, "default.t", &schema, uk, &[Cell::Int(11)], &cancel)
                    .unwrap()
                    .is_empty()
            );
        }
        drop(_access);
        drop(tx);
        drop(writes);
        drop(db);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn staged_row_dml_reads_own_writes() {
        staged_dml(false);
    }

    #[test]
    fn staged_column_dml_reads_own_writes() {
        staged_dml(true);
    }
}
