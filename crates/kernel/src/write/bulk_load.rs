use super::input::WriteInput;
use super::insert::{
    dml_schema, duplicate_assignments, insert_assignments, insert_columns,
    prepare_selected_insert_row,
};
use super::prepare::duplicate_primary;
#[cfg(test)]
use super::state::CANCEL_AFTER_GENERATION_STAGE;
use crate::context::EvalContext;
use crate::context::OuterColumn;
use crate::kv::WriteTransaction;
use crate::schema::table_name;
use crate::sql::Command;
use crate::storage::View;
use crate::types::*;
use sqlparser::ast::*;
use std::collections::HashSet;
use std::sync::atomic::AtomicBool;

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
    // The bulk loader publishes rows without a PITR preimage. A registered
    // table must use the ordinary insert path, which records the insert.
    if tx.history_registered(&view.key(&name)).map_err(storage)? {
        return Ok(None);
    }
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
    #[cfg(test)]
    {
        CANCEL_AFTER_GENERATION_STAGE.with(|armed| {
            if armed.replace(false) {
                cancel.store(true, std::sync::atomic::Ordering::Release);
            }
        });
    }
    let affected = loader.commit(cancel)?;
    Ok(Reply {
        affected,
        insert_id,
        ..Default::default()
    })
}
