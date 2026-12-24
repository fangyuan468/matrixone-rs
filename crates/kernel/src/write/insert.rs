use super::assignment::{coerce_in_session, default_assignment, update_assignments, updated_row};
use super::guard::protect_system_table;
use super::input::DmlTarget;
use super::prepare::{delete_order, duplicate_primary, value_count};
#[cfg(test)]
use super::state::{CANCEL_AFTER_ROWS, SELECTED_HIDDEN_ROW_PREPARATIONS};
use crate::context::EvalContext;
use crate::context::OuterColumn;
use crate::context::OuterScope;
use crate::kv::WriteTransaction;
use crate::rocks::sql_writes::Charge;
use crate::schema::field_index;
use crate::schema::table_name;
use crate::sql::Command;
use crate::sql::relation;
use crate::storage::View;
use crate::types::*;
use sqlparser::ast::*;
use std::collections::BTreeMap;
use std::collections::HashMap;
use std::collections::HashSet;
use std::ops::ControlFlow;
use std::ops::RangeInclusive;
use std::sync::atomic::AtomicBool;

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

pub(super) fn duplicate_assignments(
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
pub(super) struct DuplicateState {
    pub(super) rows: BTreeMap<String, Row>,
    pub(super) originals: HashMap<String, Row>,
    inserted: HashSet<String>,
    unique: HashMap<String, String>,
    pub(super) sequence_values: HashMap<usize, u64>,
}

pub(super) enum DuplicateAction<'a, 'context> {
    Ignore,
    Update {
        assignments: &'a [Assignment],
        context: &'context EvalContext<'a>,
    },
}

pub(super) struct DuplicateTarget<'a> {
    pub(super) column: Option<&'a (u64, Schema)>,
    pub(super) view: &'a View<'a>,
    pub(super) tx: DmlTarget<'a>,
    pub(super) name: &'a str,
    pub(super) table: &'a str,
    pub(super) schema: &'a Schema,
    pub(super) cancel: &'a AtomicBool,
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
        Err(storage("missing column table layout"))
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
            for key in crate::indexes::find_unique(&target.tx.entries()?, target.table, &unique)? {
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

    pub(super) fn apply(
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

pub(super) fn dml_schema<'a>(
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

pub(super) fn insert_assignments(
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

/// Additional allocations while a single cell is being assigned.
pub(crate) fn insert_assignment_scratch(kind: &Kind, value: &Cell) -> usize {
    match (kind, value) {
        (_, Cell::Null) => 0,
        (Kind::FixedBinary(width), value) => {
            // Vec::resize may double the old capacity; short numeric/temporal
            // inputs can also allocate a rendered string before padding.
            (*width)
                .max(2 * cell_heap_capacity(value))
                .saturating_add(128)
        }
        (kind, Cell::Text(_) | Cell::Binary(_)) if kind.is_text() || kind.is_binary() => 0,
        (Kind::Json, Cell::Text(text)) => crate::json::assignment_scratch(text),
        (Kind::Decimal(..) | Kind::Date | Kind::DateTime(_) | Kind::Timestamp(_), value) => {
            cell_heap_capacity(value).saturating_add(256)
        }
        (kind, _) if kind.is_text() || kind.is_binary() => 128,
        _ => 0,
    }
}

pub(super) fn selected_row_scratch(
    row: &Row,
    indices: &[usize],
    selected: &HashSet<usize>,
    schema: &Schema,
    reuse: bool,
) -> usize {
    let assignments = row
        .iter()
        .zip(indices)
        .map(|(value, &i)| insert_assignment_scratch(&schema.fields[i].kind, value))
        .sum::<usize>();
    let defaults = schema
        .fields
        .iter()
        .enumerate()
        .filter(|(i, _)| !selected.contains(i))
        .filter_map(|(_, f)| f.default.as_ref().map(|d| (f, d)))
        .map(|(f, d)| {
            cell_heap_capacity(&d.value)
                .saturating_add(insert_assignment_scratch(&f.kind, &d.value))
                .saturating_add(128)
        })
        .sum::<usize>();
    let slots = if reuse {
        0
    } else {
        schema.fields.len() * std::mem::size_of::<Cell>()
    };
    assignments.saturating_add(defaults).saturating_add(slots)
}

#[cfg(test)]
thread_local! {
    // Collected, converted, encoded, prepared column deltas, installed.
    pub(crate) static INSERT_WORKSPACE: std::cell::Cell<[(usize, usize); 5]> =
        const { std::cell::Cell::new([(0, 0); 5]) };
}

#[cfg(test)]
pub(crate) fn record_insert_workspace(phase: usize, charge: &Charge) {
    INSERT_WORKSPACE.with(|trace| {
        let mut counts = trace.get();
        counts[phase] = charge.workspace_usage();
        trace.set(counts);
    });
}

pub(super) fn hash_set_workspace<T>(rows: usize) -> usize {
    // Hashbrown uses a 7/8 load factor and a power-of-two bucket count.
    // Each bucket also has a control byte, plus a mirrored control group.
    if rows == 0 {
        return 0;
    }
    (rows.saturating_mul(8).div_ceil(7))
        .next_power_of_two()
        .max(4)
        .saturating_mul(std::mem::size_of::<T>() + 1)
        .saturating_add(16)
}

pub(super) fn encode_insert_row(row: &Row, charge: &mut Charge) -> Result<Vec<u8>> {
    struct Output<'a> {
        bytes: Vec<u8>,
        capacity: &'a mut Charge,
        failure: Option<std::io::Error>,
    }
    impl std::io::Write for Output<'_> {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            let needed = self.bytes.len().saturating_add(buf.len());
            if let Err(error) = self.capacity.reserve_vec(&mut self.bytes, needed) {
                self.failure = Some(error);
                return Err(std::io::Error::other("INSERT row output allocation failed"));
            }
            self.bytes.extend_from_slice(buf);
            Ok(buf.len())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    let mut output = Output {
        bytes: Vec::new(),
        capacity: charge,
        failure: None,
    };
    // Most rows need only their unescaped payload and type tags. The writer
    // reserves any additional capacity before emitting escaped or binary data.
    let initial = row.len() * 32 + row.iter().map(row_cell_payload).sum::<usize>();
    output
        .capacity
        .reserve_vec(&mut output.bytes, initial)
        .map_err(storage)?;
    let result = serde_json::to_writer(&mut output, row);
    if let Some(error) = output.failure {
        return Err(storage(error));
    }
    result.map_err(storage)?;
    Ok(output.bytes)
}

// A composite key uses a 9-byte type/length header, a binary encoding
// and its hex representation, then a copy with the table prefix.
pub(super) fn insert_row_key_scratch(table: &str, schema: &Schema, row: &Row) -> usize {
    let bytes = schema
        .primary
        .iter()
        .map(|&i| 9usize.saturating_add(cell_heap_capacity(&row[i])))
        .sum::<usize>();
    table
        .len()
        .saturating_add(128)
        .saturating_add(bytes.saturating_mul(8))
}

/// Stage a keyless, index-free INSERT under the caller's statement checkpoint.
pub(crate) fn stage_selected_hidden_rows(
    tx: &WriteTransaction,
    insert: &Insert,
    (schema, columns): (&Schema, &[usize]),
    context: EvalContext<'_>,
    count: usize,
    scope: (u64, u64, u64),
    source: impl FnOnce(&mut crate::types::RowSink<'_>) -> Result<()>,
) -> Result<Reply> {
    let selected = columns.iter().copied().collect::<HashSet<_>>();
    let mut row_index = 0;
    stage_assigned_column_rows(tx, context.cancel, Some(count), scope, None, |sink| {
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

pub(crate) fn stage_assigned_column_rows(
    tx: &WriteTransaction,
    cancel: &AtomicBool,
    count: Option<usize>,
    scope: (u64, u64, u64),
    primary: Option<(usize, &Kind)>,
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
        let encoded;
        let hidden;
        let key: &[u8] = if let Some((column, kind)) = primary {
            encoded = crate::storage::column_format::sort_key_field(kind, &row[column])?;
            &encoded
        } else {
            hidden = hidden_sort_key(row_id);
            &hidden
        };
        tx.stage_new_column_row(scope, row_id, key, row, &mut spill)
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
    #[cfg(test)]
    if primary.is_some() && CANCEL_AFTER_ROWS.with(|armed| armed.replace(false)) {
        cancel.store(true, std::sync::atomic::Ordering::Release);
    }
    check_cancel(cancel)?;
    Ok(Reply {
        affected: affected as u64,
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
