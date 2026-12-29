//! Materialize INSERT sources in the same authorized transaction as the write.
use super::*;
use crate::sql::Command;
use crate::types::{Row, Schema};
use crate::write::WriteInput;
use sqlparser::ast::{Expr, Insert, Query, SelectItem, SetExpr};

#[cfg(test)]
thread_local! {
    pub(super) static MATERIALIZED_INSERT_ROWS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

fn load_insert(load: &crate::load::LoadData) -> Insert {
    Insert {
        or: None,
        ignore: false,
        into: true,
        table_name: load.table.clone(),
        table_alias: None,
        columns: load
            .columns
            .iter()
            .filter(|column| !(column.quote_style.is_none() && column.value.starts_with('@')))
            .cloned()
            .collect(),
        overwrite: false,
        // This empty SELECT is an internal marker for materialized input. The
        // rows come from LOAD, never from executing that marker as SQL.
        source: Some(Box::new(crate::sql::bare_query(SetExpr::Select(Box::new(
            crate::sql::empty_select(),
        ))))),
        partitioned: None,
        after_columns: Vec::new(),
        table: true,
        on: None,
        returning: None,
        replace_into: false,
        priority: None,
        insert_alias: None,
    }
}

pub(super) fn source(command: &Command) -> Option<&sqlparser::ast::Query> {
    let query = match command {
        Command::Insert(insert, _) => insert.source.as_deref()?,
        Command::Create(create, ..) => create.query.as_deref()?,
        _ => return None,
    };
    matches!(query.body.as_ref(), SetExpr::Select(_)).then_some(query)
}

pub(super) fn materialize(
    session: &Session,
    command: Command,
    view: &View<'_>,
    context: EvalContext<'_>,
    prepare: bool,
    variables: &crate::load::LoadVariables,
) -> Result<(Command, Option<WriteInput>)> {
    materialize_inner(session, command, view, context, prepare, variables, None)
}

pub(super) fn materialize_staged(
    session: &Session,
    command: Command,
    view: &View<'_>,
    context: EvalContext<'_>,
    variables: &crate::load::LoadVariables,
    writes: &crate::rocks::sql_writes::SqlWrites,
) -> Result<(Command, Option<WriteInput>)> {
    materialize_inner(
        session,
        command,
        view,
        context,
        false,
        variables,
        Some(writes),
    )
}

fn materialize_inner(
    session: &Session,
    mut command: Command,
    view: &View<'_>,
    context: EvalContext<'_>,
    prepare: bool,
    variables: &crate::load::LoadVariables,
    staged: Option<&crate::rocks::sql_writes::SqlWrites>,
) -> Result<(Command, Option<WriteInput>)> {
    if let Command::Load(load) = command {
        let target = crate::schema::table_name(&load.table, context.database)?;
        crate::write::protect_system_table(view, &target)?;
        let target_schema = view.schema(&target)?;
        let column_target = view.column_table(&target)?.is_some();
        if target_schema.view {
            return Err(Error::unsupported(
                "writes through views are not implemented",
            ));
        }
        let insert = load_insert(&load);
        if !load.columns.is_empty() && insert.columns.is_empty() {
            return Err(Error::unsupported("LOAD DATA requires a table column"));
        }
        if !matches!(load.source, crate::load::LoadSource::Text(_))
            && insert.columns.len() != load.columns.len()
        {
            return Err(Error::unsupported(
                "Parquet LOAD DATA variable columns are not implemented",
            ));
        }
        let columns = crate::write::insert_columns(&insert, &target_schema)?;
        // MO's external reader treats LOCAL input as non-strict even when the
        // session is in STRICT_TRANS_TABLES; server files retain session mode.
        let strict = crate::variables::sql_mode_enabled(context.sql_mode, "STRICT_TRANS_TABLES")
            && !matches!(&load.source, crate::load::LoadSource::Text(source) if source.local);
        let stream_text = !prepare
            && matches!(load.source, crate::load::LoadSource::Text(_))
            && (session.transaction.is_none() || column_target)
            && view.temporary(&target)?.is_none()
            && target_schema.foreign_keys.is_empty()
            && crate::foreign_keys::dependents(view, &target)?.is_empty();
        if stream_text {
            let crate::load::LoadSource::Text(source) = load.source else {
                unreachable!()
            };
            return Ok((
                Command::Insert(insert, 0),
                Some(WriteInput::TextLoad(crate::load::TextInput {
                    source,
                    columns: crate::load::text_columns(&target_schema, &columns, &load.columns)?,
                    strict,
                    variables: variables.clone(),
                })),
            ));
        }
        if prepare {
            return Ok((
                Command::Insert(insert, 0),
                Some(WriteInput::Load(Vec::new())),
            ));
        }
        let rows = crate::load::rows(
            &load.source,
            &target_schema,
            &columns,
            strict,
            context.cancel,
            &load.columns,
            variables,
        )?;
        return Ok((Command::Insert(insert, 0), Some(WriteInput::Load(rows))));
    }
    let authorize_derived = |s: &Session, q: &Query, v: &View<'_>, c: EvalContext<'_>| {
        select_source::authorize_inner_sources(s, q, v, c, false)
    };
    if let Command::Delete(delete, _) = &command
        && crate::sql::projected_delete(delete)
    {
        let input = multi_update::materialize_delete(
            session,
            delete,
            view,
            context,
            prepare,
            &authorize_derived,
        )?;
        return Ok((command, Some(WriteInput::Delete(Box::new(input)))));
    }
    if crate::sql::projected_update(&command) {
        let Command::Update(statement, limit, order_by, _) = &command else {
            unreachable!()
        };
        let update = multi_update::materialize(
            statement,
            limit.as_deref(),
            order_by,
            multi_update::MaterializeContext {
                session,
                view,
                context,
                prepare,
                authorize_derived: &authorize_derived,
            },
        )?;
        return Ok((command, Some(WriteInput::Update(Box::new(update)))));
    }
    if let Command::Create(create, _, inferred, _, _) = &mut command
        && let Some(source) = create.like.as_ref().or(create.clone.as_ref())
    {
        let cloning = create.clone.is_some();
        let source = crate::schema::table_name(source, context.database)?;
        view.database_exists(source.split('.').next().unwrap())?;
        if view.virtual_system_table(&source)?.is_some() {
            return Err(Error::new(
                20101,
                "HY000",
                format!("internal error: {source} is not BASE TABLE"),
            ));
        }
        // Resolve through the authorized statement View so explicit transactions,
        // temporary sources and persistent targets share one schema snapshot.
        let source_schema = view.schema(&source)?;
        let schema = crate::schema::create_like_schema(source_schema.clone(), &source)?;
        *inferred = Some(schema);
        if cloning {
            let auto_increment_starts = if view.temporary(&source)?.is_some() {
                session
                    .temporary
                    .as_ref()
                    .ok_or_else(|| storage("temporary clone source is missing"))?
                    .clone_starts(&source_schema)?
            } else {
                session.engine.sequences.clone_starts(&source_schema)?
            };
            return Ok((
                command,
                Some(WriteInput::Clone(Box::new(crate::write::CloneInput {
                    source,
                    schema: source_schema,
                    auto_increment_starts,
                }))),
            ));
        }
        return Ok((command, None));
    }
    let Some(query) = source(&command).cloned() else {
        return Ok((command, None));
    };
    if matches!(command, Command::Create(..)) {
        let subqueries = subquery::Execution::new(session, view, context);
        let context = EvalContext {
            subqueries: Some(&subqueries),
            ..context
        };
        // CTAS derives its table from the complete source query. LIMIT and
        // OFFSET therefore remain query clauses, including for empty input.
        let (_, schema) = select_source::select(session, &query, view, context, true)?;
        let schema = crate::schema::ctas_schema(schema)?;
        let Command::Create(_, _, inferred, _, _) = &mut command else {
            unreachable!();
        };
        *inferred = Some(schema.clone());
        if prepare {
            return Ok((command, Some(WriteInput::Rows(Vec::new()))));
        }
        let (reply, actual) = select_source::select(session, &query, view, context, false)?;
        if schema.fields.len() != actual.fields.len()
            || schema
                .fields
                .iter()
                .zip(&actual.fields)
                .any(|(expected, actual)| {
                    expected.kind != actual.kind || expected.float_display != actual.float_display
                })
        {
            return Err(storage(
                "CREATE TABLE AS source schema changed during execution",
            ));
        }
        return Ok((command, Some(WriteInput::Rows(reply.rows))));
    }
    let Command::Insert(insert, _) = &command else {
        unreachable!();
    };
    let target = crate::schema::table_name(&insert.table_name, context.database)?;
    crate::write::protect_system_table(view, &target)?;
    let target_schema = view.schema(&target)?;
    if target_schema.view {
        return Err(Error::unsupported(
            "writes through views are not implemented",
        ));
    }
    let columns = crate::write::insert_columns(insert, &target_schema)?;
    let subqueries = subquery::Execution::new(session, view, context);
    let context = EvalContext {
        subqueries: Some(&subqueries),
        ..context
    };
    // Bind and authorize even for an empty source. A zero-row SELECT must not
    // hide an invalid column count or a revoked source privilege.
    let (_, schema) = select_source::select(session, &query, view, context, true)?;
    if columns.len() != schema.fields.len() {
        return Err(crate::write::value_count(1));
    }
    let SetExpr::Select(select) = query.body.as_ref() else {
        unreachable!();
    };
    let conversions =
        ProjectionAssignments::bind(select, &columns, &schema, &target_schema, context, prepare)?;
    if prepare {
        return Ok((command, Some(WriteInput::Rows(Vec::new()))));
    }
    if let Some(writes) = staged {
        let mut rows = Vec::new();
        let mut charge = writes.charge(0).map_err(storage)?;
        let (_, actual) = select_source::execute(
            session,
            &query,
            view,
            context,
            false,
            Some(&mut |mut row| {
                check_cancel(context.cancel)?;
                let before = crate::types::row_heap_capacity(&row);
                charge.grow(before).map_err(storage)?;
                let scratch = charge
                    .reserve(conversions.scratch_bytes(&row))
                    .map_err(storage)?;
                conversions.apply(&mut row, context)?;
                charge
                    .replace(before, crate::types::row_heap_capacity(&row), scratch)
                    .map_err(storage)?;
                let needed = rows.len() + 1;
                charge.reserve_vec(&mut rows, needed).map_err(storage)?;
                rows.push(row);
                #[cfg(test)]
                crate::write::record_insert_workspace(0, &charge);
                Ok(true)
            }),
        )?;
        validate_output(&schema, &actual)?;
        #[cfg(test)]
        MATERIALIZED_INSERT_ROWS.with(|count| count.set(rows.len()));
        return Ok((command, Some(WriteInput::StagedRows(rows, charge))));
    }
    let (reply, actual) = select_source::select(session, &query, view, context, false)?;
    validate_output(&schema, &actual)?;
    let mut rows = reply.rows;
    #[cfg(test)]
    MATERIALIZED_INSERT_ROWS.with(|count| count.set(rows.len()));
    for row in &mut rows {
        check_cancel(context.cancel)?;
        conversions.apply(row, context)?;
    }
    Ok((command, Some(WriteInput::Rows(rows))))
}

fn validate_output(schema: &Schema, actual: &Schema) -> Result<()> {
    if schema.fields.len() != actual.fields.len()
        || schema
            .fields
            .iter()
            .zip(&actual.fields)
            .any(|(expected, actual)| {
                expected.kind != actual.kind || expected.float_display != actual.float_display
            })
    {
        return Err(storage(
            "INSERT SELECT source schema changed during execution",
        ));
    }
    Ok(())
}

struct ProjectionAssignments<'a> {
    columns: &'a [usize],
    source: &'a Schema,
    target: &'a Schema,
    numbers: Vec<Option<Cell>>,
    text: Vec<Option<Cell>>,
    column_errors: Vec<bool>,
}

impl<'a> ProjectionAssignments<'a> {
    fn bind(
        select: &sqlparser::ast::Select,
        columns: &'a [usize],
        schema: &'a Schema,
        target_schema: &'a Schema,
        context: EvalContext<'_>,
        prepare: bool,
    ) -> Result<Self> {
        // Only direct literals carry MO's binary-number flag. Materializing a
        // binary column or a derived expression must not turn its bytes into an
        // integer. Wildcard projections do not carry literal provenance here.
        let explicit_projection = select.projection.iter().all(|item| {
            matches!(
                item,
                SelectItem::UnnamedExpr(_) | SelectItem::ExprWithAlias { .. }
            )
        });
        let mut literal_numbers = vec![None; columns.len()];
        let mut literal_text = vec![None; columns.len()];
        // Wildcard expansion does not carry per-expression provenance here. Keep
        // its existing diagnostics rather than mislabel a mixed scalar projection.
        let mut column_errors = vec![false; columns.len()];
        for (index, (&column, source)) in columns.iter().zip(&schema.fields).enumerate() {
            let target = &target_schema.fields[column].kind;
            if explicit_projection {
                let expr = match &select.projection[index] {
                    SelectItem::UnnamedExpr(expr) | SelectItem::ExprWithAlias { expr, .. } => expr,
                    _ => unreachable!(),
                };
                // Aggregates/subqueries need their normal source context and do
                // not bind as row-independent scalar constants here.
                column_errors[index] = crate::bind::validate_expr(expr, None).is_err();
            }
            if target.is_binary() || target.is_text() {
                crate::string_cast::validate(&source.kind, target.clone())?;
                if target.is_text() && explicit_projection {
                    let expr = match &select.projection[index] {
                        SelectItem::UnnamedExpr(expr) | SelectItem::ExprWithAlias { expr, .. } => {
                            expr
                        }
                        _ => unreachable!(),
                    };
                    if !prepare && let Some(literal) = crate::decimal::literal(expr) {
                        // Preserve exact direct-literal precision, just as the
                        // VALUES owner does; no arbitrary source SQL is re-executed
                        // and column/derived values retain their kind.
                        let value = Cell::Text(literal);
                        literal_text[index] = Some(crate::string_cast::convert(
                            value,
                            &source.kind,
                            target,
                            context.time_zone,
                            false,
                        )?);
                    }
                }
            } else if source.kind.is_binary()
                && (target.is_integer() || matches!(target, Kind::Float | Kind::Float32))
            {
                let expr = if explicit_projection {
                    match &select.projection[index] {
                        SelectItem::UnnamedExpr(expr) | SelectItem::ExprWithAlias { expr, .. } => {
                            Some(expr)
                        }
                        _ => unreachable!(),
                    }
                } else {
                    None
                };
                let expr = expr.filter(|expr| matches!(
                    crate::bind::unparenthesized(expr),
                    sqlparser::ast::Expr::Value(sqlparser::ast::Value::HexStringLiteral(_) | sqlparser::ast::Value::SingleQuotedByteStringLiteral(_))
                        | sqlparser::ast::Expr::IntroducedString { .. }
                )).ok_or_else(|| {
                    Error::unsupported("INSERT SELECT binary-to-number conversion requires a direct literal in an explicit projection")
                })?;
                if !prepare {
                    literal_numbers[index] = Some(crate::numeric_cast::cast(
                        crate::string_functions::binary_number(expr).expect("checked literal")?,
                        target,
                    )?);
                }
            }
        }
        Ok(Self {
            columns,
            source: schema,
            target: target_schema,
            numbers: literal_numbers,
            text: literal_text,
            column_errors,
        })
    }

    // After binding, each position here is either an unmodified series
    // value or an immutable text literal. The caller validates target coercion.
    fn integer_template(
        &self,
        select: &sqlparser::ast::Select,
        input: &Schema,
        context: EvalContext<'_>,
    ) -> Result<Option<(Row, Vec<usize>)>> {
        use sqlparser::ast::Value;
        let [field] = input.fields.as_slice() else {
            return Ok(None);
        };
        let mut template = Vec::with_capacity(self.columns.len());
        let mut positions = Vec::new();
        for (i, item) in select.projection.iter().enumerate() {
            let target = &self.target.fields[self.columns[i]].kind;
            let expr = match item {
                SelectItem::Wildcard(_) => None,
                SelectItem::UnnamedExpr(expr) | SelectItem::ExprWithAlias { expr, .. } => {
                    Some(crate::bind::unparenthesized(expr))
                }
                _ => return Ok(None),
            };
            match expr {
                Some(
                    expr @ Expr::Value(Value::SingleQuotedString(_) | Value::DoubleQuotedString(_)),
                ) if target.is_text() => {
                    template.push(crate::expr::eval(expr, None, &[], context)?);
                }
                None | Some(Expr::Identifier(_))
                    if matches!(target, Kind::Int | Kind::Int32)
                        && self.source.fields[i].kind == Kind::Int =>
                {
                    if let Some(Expr::Identifier(id)) = expr
                        && crate::schema::column_ident(id)? != field.name
                    {
                        return Ok(None);
                    }
                    positions.push(i);
                    template.push(Cell::Null);
                }
                _ => return Ok(None),
            }
        }
        self.apply(&mut template, context)?;
        Ok(Some((template, positions)))
    }

    fn scratch_bytes(&self, row: &[Cell]) -> usize {
        // Text and binary casts take ownership of the input allocation.
        // Fixed binary padding may reallocate, and literal assignment clones.
        self.columns
            .iter()
            .zip(row)
            .enumerate()
            .map(|(i, (&column, value))| {
                if let Some(literal) = &self.text[i] {
                    return crate::types::cell_heap_capacity(literal);
                }
                let target = &self.target.fields[column].kind;
                if target.is_text() || target.is_binary() {
                    crate::write::insert_assignment_scratch(target, value)
                } else {
                    0
                }
            })
            .sum()
    }

    fn apply(&self, row: &mut [Cell], context: EvalContext<'_>) -> Result<()> {
        for (index, ((&column, source), value)) in self
            .columns
            .iter()
            .zip(&self.source.fields)
            .zip(row)
            .enumerate()
        {
            let target = &self.target.fields[column].kind;
            if let Some(number) = &self.numbers[index] {
                *value = number.clone();
            } else if let Some(text) = &self.text[index] {
                *value = text.clone();
            } else if source.kind == Kind::Blob
                && matches!(target, Kind::Vector(_) | Kind::Vector64(_))
                && let Cell::Binary(bytes) = value
            {
                *value = crate::vector::from_blob(bytes, target)?;
            } else if target.is_binary() || target.is_text() {
                *value = crate::string_cast::convert_assignment(
                    std::mem::replace(value, Cell::Null),
                    &source.kind,
                    target,
                    context.time_zone,
                    self.column_errors[index],
                )?;
            }
        }
        Ok(())
    }
}

pub(super) fn plain_insert(insert: &Insert) -> bool {
    !insert.ignore
        && insert.on.is_none()
        && !insert.replace_into
        && !insert.overwrite
        && insert.or.is_none()
        && insert.partitioned.is_none()
        && insert.after_columns.is_empty()
        && insert.returning.is_none()
        && insert.insert_alias.is_none()
}

pub(super) fn stage_direct_copy(
    session: &Session,
    command: &Command,
    tx: &WriteTransaction,
    view: &View<'_>,
    context: EvalContext<'_>,
) -> Result<Option<Reply>> {
    let Command::Insert(insert, _) = command else {
        return Ok(None);
    };
    // The source scan must not visit the private write set as the sink grows it.
    if !plain_insert(insert) || tx.has_column_pending() {
        return Ok(None);
    }
    let Some(query) = source(command) else {
        return Ok(None);
    };
    let Some(select) = plain_projection(query) else {
        return Ok(None);
    };
    if !select.projection.iter().all(|item| match item {
        SelectItem::Wildcard(options) | SelectItem::QualifiedWildcard(_, options) => {
            *options == Default::default()
        }
        SelectItem::UnnamedExpr(expr) | SelectItem::ExprWithAlias { expr, .. } => matches!(
            crate::bind::unparenthesized(expr),
            Expr::Identifier(_) | Expr::CompoundIdentifier(_)
        ),
    }) {
        return Ok(None);
    }
    let Ok(source) = crate::sql::relation(&select.from[0]) else {
        return Ok(None);
    };
    let name = crate::schema::table_name(&insert.table_name, context.database)?;
    crate::write::protect_system_table(view, &name)?;
    let Ok(source) = crate::schema::table_name(source, context.database) else {
        return Ok(None);
    };
    if view.temporary(&source)?.is_some()
        || view.temporary(&name)?.is_some()
        || view.is_snapshot_relation(&source)
    {
        return Ok(None);
    }
    let Some((tenant, target)) = view.column_table(&name)? else {
        return Ok(None);
    };
    let Ok(Some((owner, input))) = view.column_table(&source) else {
        return Ok(None);
    };
    if tenant != context.tenant
        || owner != tenant
        || target.id == input.id
        || input.view
        || view.private_new_column_table(&source, owner, &input)?
        || view.read_key(&source)? != view.key(&source)
        || view.read_key(&name)? != view.key(&name)
        || target.view
        || !target.primary.is_empty()
        || !target.indexes.is_empty()
        || !target.foreign_keys.is_empty()
        || target.sequence.is_some()
        || target.fields.iter().any(|field| {
            field.kind != Kind::Int32 || field.auto_increment || field.sequence_slot.is_some()
        })
        || !crate::foreign_keys::dependents(view, &name)?.is_empty()
    {
        return Ok(None);
    }
    let columns = crate::write::insert_columns(insert, &target)?;
    if columns.len() != target.fields.len() {
        return Ok(None);
    }
    let (_, output) = select_source::select(session, query, view, context, true)?;
    if columns.len() != output.fields.len() {
        return Err(crate::write::value_count(1));
    }
    if columns.iter().zip(&output.fields).any(|(&index, source)| {
        source.kind != Kind::Int32 || (source.nullable && !target.fields[index].nullable)
    }) {
        return Ok(None);
    }
    let bound = crate::relation_bind::query(query, false)?;
    let SetExpr::Select(bound) = bound.body.as_ref() else {
        unreachable!();
    };
    let mut positions = Vec::with_capacity(columns.len());
    for item in &bound.projection {
        match item {
            SelectItem::Wildcard(_) => positions.extend(0..input.fields.len()),
            SelectItem::UnnamedExpr(expr) | SelectItem::ExprWithAlias { expr, .. } => {
                let Expr::Identifier(ident) = crate::bind::unparenthesized(expr) else {
                    return Ok(None);
                };
                if ident.value.starts_with('@') {
                    return Ok(None);
                }
                positions.push(crate::schema::field_index(&input, &ident.value)?);
            }
            _ => return Ok(None),
        }
    }
    if positions.len() != columns.len()
        || positions
            .iter()
            .any(|&position| input.fields[position].kind != Kind::Int32)
    {
        return Ok(None);
    }
    let mut projection = vec![false; input.fields.len()];
    let mut source_columns = vec![0; positions.len()];
    for (&position, &column) in positions.iter().zip(&columns) {
        projection[position] = true;
        source_columns[column] = position;
    }
    let table = target.id.ok_or_else(|| storage("missing table identity"))?;
    use crate::storage::column_layout::bulk_load::{BulkLoadLimits, BulkLoader};
    if !source_columns.is_empty()
        && session.column_copy.borrow().is_none()
        && tx.column_read_snapshot().column_object_root().is_ok()
        && view.format_version()? == crate::storage::STORAGE_FORMAT_VERSION
        && view.private_new_column_table(&name, tenant, &target)?
        && tx.history_policies().map_err(storage)?.is_empty()
    {
        let limits = BulkLoadLimits::active();
        // Keep both the staging vectors and a later decoded block within the reader budget.
        let rows_per_block = limits
            .max_block_rows
            .min(limits.max_block_bytes / 64 / (source_columns.len() + 2));
        if rows_per_block > 0 {
            let mut loader = BulkLoader::begin_private_copy(tx, tenant, table, target, limits)?;
            let mut values = vec![Vec::<i64>::new(); source_columns.len()];
            let mut validity = vec![Vec::<u8>::new(); source_columns.len()];
            let mut flush = |values: &mut [Vec<i64>], validity: &mut [Vec<u8>]| -> Result<()> {
                if !values[0].is_empty() {
                    loader.flush_int32_vectors(values, validity, context.cancel)?;
                    values.iter_mut().for_each(Vec::clear);
                    validity.iter_mut().for_each(Vec::clear);
                }
                Ok(())
            };
            view.for_each_batch(
                &source,
                &input,
                context.cancel,
                Some(&projection),
                &[],
                &mut |batch| {
                    let mut offset = 0;
                    while offset < batch.rows() {
                        let start = values[0].len();
                        let take = (rows_per_block - start).min(batch.rows() - offset);
                        for ((values, mask), &column) in
                            values.iter_mut().zip(&mut validity).zip(&source_columns)
                        {
                            let (input, bits) = batch
                                .signed_column_bits(column)
                                .ok_or_else(|| storage("missing INT copy source vector"))?;
                            values.extend_from_slice(&input[offset..offset + take]);
                            let end = start + take;
                            if start.is_multiple_of(8)
                                && offset.is_multiple_of(8)
                                && take.is_multiple_of(8)
                            {
                                if let Some(bits) = bits {
                                    mask.extend(
                                        (offset / 8..(offset + take) / 8)
                                            .map(|i| (bits[i / 8] >> (i % 8 * 8)) as u8),
                                    );
                                } else {
                                    mask.resize(end / 8, 0xff);
                                }
                            } else {
                                mask.resize(end.div_ceil(8), 0);
                                for i in 0..take {
                                    let at = offset + i;
                                    if bits.is_none_or(|bits| bits[at / 64] & (1 << (at % 64)) != 0)
                                    {
                                        mask[(start + i) / 8] |= 1 << ((start + i) % 8);
                                    }
                                }
                            }
                        }
                        offset += take;
                        if values[0].len() == rows_per_block {
                            flush(&mut values, &mut validity)?;
                        }
                    }
                    Ok(true)
                },
            )?;
            flush(&mut values, &mut validity)?;
            let blocks = loader.finish_private_copy(context.cancel)?;
            let affected = blocks.rows();
            if affected > 0 {
                tx.set_private_column_copy(tenant, table, true)
                    .map_err(storage)?;
                *session.column_copy.borrow_mut() = Some(blocks);
            }
            return Ok(Some(Reply {
                affected,
                ..Reply::default()
            }));
        }
    }
    let index = crate::storage::column_primary_index(&target)?;
    let mut row = vec![Cell::Null; source_columns.len()];
    crate::write::stage_assigned_column_rows(
        tx,
        context.cancel,
        None,
        (tenant, table, index),
        None,
        |visit| {
            view.for_each_batch(
                &source,
                &input,
                context.cancel,
                Some(&projection),
                &[],
                &mut |batch| {
                    for i in 0..batch.rows() {
                        let source = batch.row(i);
                        for ((cell, &position), field) in
                            row.iter_mut().zip(&source_columns).zip(&target.fields)
                        {
                            use crate::batch::BatchValue;
                            *cell = match source.value(position)? {
                                BatchValue::Int(value) if i32::try_from(value).is_ok() => {
                                    Cell::Int(value)
                                }
                                BatchValue::Null if field.nullable => Cell::Null,
                                value => crate::schema::coerce(value.into_cell(), field)?,
                            };
                        }
                        visit(&row)?;
                    }
                    Ok(true)
                },
            )
        },
    )
    .map(Some)
}

pub(super) fn stage_independent_series(
    session: &Session,
    command: &Command,
    tx: &WriteTransaction,
    view: &View<'_>,
    context: EvalContext<'_>,
) -> Result<Option<Reply>> {
    let Command::Insert(insert, _) = command else {
        return Ok(None);
    };
    if !plain_insert(insert) {
        return Ok(None);
    }
    let Some(query) = source(command) else {
        return Ok(None);
    };
    let Some((select, series)) = independent_series(query) else {
        return Ok(None);
    };
    if !series.independent_integer_arguments() {
        return Ok(None);
    }
    // Only direct values can be evaluated without consulting the changing write view.
    if !select.projection.iter().all(|item| match item {
        SelectItem::Wildcard(options) => *options == Default::default(),
        SelectItem::UnnamedExpr(expr) | SelectItem::ExprWithAlias { expr, .. } => matches!(
            crate::bind::unparenthesized(expr),
            Expr::Value(_) | Expr::Identifier(_) | Expr::CompoundIdentifier(_),
        ),
        _ => false,
    }) {
        return Ok(None);
    }
    let name = crate::schema::table_name(&insert.table_name, context.database)?;
    if view.temporary(&name)?.is_some() {
        return Ok(None);
    }
    crate::write::protect_system_table(view, &name)?;
    let target = view.schema(&name)?;
    if target.view
        || !target.indexes.is_empty()
        || !target.foreign_keys.is_empty()
        || target.sequence.is_some()
        || target.fields.iter().any(|field| {
            field.auto_increment || matches!(field.kind, Kind::Vector(_) | Kind::Vector64(_))
        })
    {
        return Ok(None);
    }
    let primary = match target.primary.as_slice() {
        [] => None,
        [column] if matches!(target.fields[*column].kind, Kind::Int | Kind::Int32) => {
            if tx.history_registered(&view.key(&name)).map_err(storage)? {
                return Ok(None);
            }
            Some(*column)
        }
        _ => return Ok(None),
    };
    let Some((tenant, column_schema)) = view.column_table(&name)? else {
        return Ok(None);
    };
    if tenant != context.tenant
        || view.read_key(&name)? != view.key(&name)
        || !crate::foreign_keys::dependents(view, &name)?.is_empty()
    {
        return Ok(None);
    }
    let columns = crate::write::insert_columns(insert, &target)?;
    if columns.len() != target.fields.len() {
        return Ok(None);
    }
    let (_, output) = select_source::select(session, query, view, context, true)?;
    if columns.len() != output.fields.len() {
        return Err(crate::write::value_count(1));
    }
    // The series contributes exactly one field per wildcard, so projection
    // items and output positions correspond even when mixing * and literals.
    if select.projection.len() != output.fields.len() {
        return Ok(None);
    }
    // Keep row-dependent string conversion on the materialized path: its
    // errors precede target coercion errors in the ordinary INSERT SELECT.
    if columns
        .iter()
        .zip(&select.projection)
        .any(|(&index, item)| {
            let kind = &target.fields[index].kind;
            (kind.is_binary() || kind.is_text())
                && !matches!(item,
            SelectItem::UnnamedExpr(expr) | SelectItem::ExprWithAlias { expr, .. }
                if matches!(crate::bind::unparenthesized(expr), Expr::Value(_)))
        })
    {
        return Ok(None);
    }
    let assignments =
        ProjectionAssignments::bind(select, &columns, &output, &target, context, false)?;
    let (generated, input) = series.plan(context, false)?;
    let Some(generated @ crate::series::Plan::Integer(range)) = generated else {
        return Err(storage("independent INTEGER series did not bind"));
    };
    let count = generated.integer_len().expect("integer series");
    if count == 0 {
        return Ok(None);
    }
    let table = column_schema
        .id
        .ok_or_else(|| storage("missing table identity"))?;
    let index = crate::storage::column_primary_index(&column_schema)?;
    let scope = (tenant, table, index);
    let template = assignments.integer_template(select, &input, context)?;
    // A directly projected series key is unique by construction. Other
    // primary-key projections still need the ordinary write validation.
    if let Some(primary) = primary
        && !template.as_ref().is_some_and(|(_, positions)| {
            positions
                .iter()
                .any(|&position| columns[position] == primary)
        })
    {
        return Ok(None);
    }
    if let Some((mut template, positions)) = template {
        // A successful ordinary assignment with a representative value also
        // validates the constant fields and puts the row in target order.
        // If any value can fail, let the original per-row path own the error.
        if generated.integer_fits_i32()
            || positions
                .iter()
                .all(|&pos| target.fields[columns[pos]].kind == Kind::Int)
        {
            for &pos in &positions {
                template[pos] = Cell::Int(0);
            }
            let assigned = crate::write::prepare_selected_insert_row(
                template.clone(),
                &columns,
                &columns.iter().copied().collect(),
                &target,
                context,
                0,
                insert.columns.is_empty(),
            );
            if let Ok(mut assigned) = assigned {
                if let Some(primary) = primary {
                    // Scan the same transaction view the statement will write.
                    // Uniqueness within the generated source is already proven.
                    let mut projection = vec![false; target.fields.len()];
                    projection[primary] = true;
                    let mut available = true;
                    let mut remaining = count;
                    view.for_each_row(
                        &name,
                        context.cancel,
                        None,
                        Some(&projection),
                        &mut |(_, row)| {
                            let Cell::Int(key) = row[primary] else {
                                return Err(storage("invalid signed series primary key"));
                            };
                            // Don't scan a larger target to avoid collecting
                            // a smaller source.
                            available = remaining > 0 && !range.contains(key);
                            remaining = remaining.saturating_sub(1);
                            Ok(available)
                        },
                    )?;
                    if !available {
                        return Ok(None);
                    }
                }
                let positions = positions
                    .iter()
                    .map(|&pos| columns[pos])
                    .collect::<Vec<_>>();
                return crate::write::stage_assigned_column_rows(
                    tx,
                    context.cancel,
                    Some(count),
                    scope,
                    primary.map(|column| (column, &target.fields[column].kind)),
                    |visit| {
                        range.for_each_value(context.cancel, |value| {
                            for &pos in &positions {
                                assigned[pos] = Cell::Int(value);
                            }
                            visit(&assigned)?;
                            Ok(true)
                        })
                    },
                )
                .map(Some);
            }
        }
        if primary.is_some() {
            return Ok(None);
        }
        return crate::write::stage_selected_hidden_rows(
            tx,
            insert,
            (&target, &columns),
            context,
            count,
            scope,
            |visit| {
                range.for_each_value(context.cancel, |value| {
                    for &pos in &positions {
                        template[pos] = Cell::Int(value);
                    }
                    visit(template.clone())
                })
            },
        )
        .map(Some);
    }
    crate::write::stage_selected_hidden_rows(
        tx,
        insert,
        (&target, &columns),
        context,
        count,
        scope,
        |visit| {
            let (_, actual) = select_source::execute(
                session,
                query,
                view,
                context,
                false,
                Some(&mut |mut row| {
                    assignments.apply(&mut row, context)?;
                    visit(row)
                }),
            )?;
            validate_output(&output, &actual)
        },
    )
    .map(Some)
}

/// A view-independent literal series with a bounded projection. It is prepared in
/// the statement view, then consumed without retaining the writer's borrow.
pub(super) struct IndependentSource {
    query: Query,
    source: crate::series::Plan,
    input: Schema,
    output: Schema,
    projection: Vec<crate::series::Projection>,
}

impl IndependentSource {
    pub(super) fn projection(&self) -> &[crate::series::Projection] {
        &self.projection
    }

    pub(super) fn plan(&self) -> &crate::series::Plan {
        &self.source
    }

    pub(super) fn execute(
        &self,
        context: EvalContext<'_>,
        cancel: &AtomicBool,
        sink: &mut crate::types::RowSink<'_>,
    ) -> Result<()> {
        // independent_series excludes predicates, ordering, limits and joins.
        // Binding has verified that every output here is the single integer
        // input. Pass it directly to the same bounded INSERT sink.
        if let crate::series::Plan::Integer(range) = self.source
            && self
                .projection
                .iter()
                .all(|p| *p == crate::series::Projection::Identity)
            && self
                .output
                .fields
                .iter()
                .all(|field| field.kind == Kind::Int && field.float_display.is_none())
        {
            return range.for_each_value(cancel, |value| {
                sink(vec![Cell::Int(value); self.projection.len()])
            });
        }
        let scope = crate::relation_bind::scope_columns(&self.query, Some(&self.input))?;
        let context = EvalContext {
            scope_columns: Some(&scope),
            subqueries: None,
            ..context
        };
        let SetExpr::Select(select) = self.query.body.as_ref() else {
            unreachable!("bound independent source is a SELECT")
        };
        self.source.for_each(cancel, &mut |(_, input)| {
            let mut output = Vec::with_capacity(select.projection.len());
            for item in &select.projection {
                match item {
                    SelectItem::Wildcard(_) => output.extend_from_slice(&input),
                    SelectItem::UnnamedExpr(expr) | SelectItem::ExprWithAlias { expr, .. } => {
                        output.push(crate::expr::eval(expr, Some(&self.input), &input, context)?);
                    }
                    _ => unreachable!("bound independent source projection"),
                }
            }
            sink(output)
        })
    }
}

fn int32_literal(expr: &Expr) -> Option<i32> {
    use sqlparser::ast::{UnaryOperator, Value};
    let (literal, negate) = match expr {
        Expr::UnaryOp {
            op: UnaryOperator::Minus,
            expr,
        } => (expr.as_ref(), true),
        Expr::UnaryOp {
            op: UnaryOperator::Plus,
            expr,
        } => (expr.as_ref(), false),
        _ => (expr, false),
    };
    let Expr::Value(Value::Number(n, false)) = literal else {
        return None;
    };
    let magnitude = n.parse::<u32>().ok()?;
    let value = i64::from(magnitude);
    i32::try_from(if negate { -value } else { value }).ok()
}

// Only closed text expressions with a known non-NULL result. Use the
// ordinary evaluator for actual values, including encoding and SQL modes.
fn constant_text_bytes(expr: &Expr) -> Option<usize> {
    use sqlparser::ast::Value;
    match expr {
        Expr::Value(Value::SingleQuotedString(text) | Value::DoubleQuotedString(text)) => {
            Some(text.len())
        }
        Expr::Function(f) if f.name.to_string().eq_ignore_ascii_case("repeat") => {
            let args = crate::bind::args(f).ok()?;
            let [
                Expr::Value(Value::SingleQuotedString(text) | Value::DoubleQuotedString(text)),
                count,
            ] = args.as_slice()
            else {
                return None;
            };
            text.len()
                .checked_mul(int32_literal(count)?.max(0) as usize)
                .filter(|size| *size <= 65535)
        }
        _ => None,
    }
}

// CONCAT of a fixed prefix, one canonical signed decimal and a fixed
// suffix preserves distinct series values. SQL || binds to the same call.
fn affixed_integer_bytes(expr: &Expr, direct: impl Fn(&Expr) -> bool) -> Option<usize> {
    let mut pending = vec![expr];
    let mut bytes = 0usize;
    let mut found = false;
    while let Some(part) = pending.pop() {
        if direct(part) {
            if found {
                return None;
            }
            found = true;
        } else if let Expr::Function(f) = part
            && f.name.to_string().eq_ignore_ascii_case("concat")
        {
            pending.extend(crate::bind::args(f).ok()?);
        } else {
            bytes = bytes.checked_add(constant_text_bytes(part)?)?;
        }
    }
    found.then_some(bytes)
}

pub(super) fn independent_source(
    session: &Session,
    query: &Query,
    view: &View<'_>,
    context: EvalContext<'_>,
) -> Option<IndependentSource> {
    let (select_body, series) = independent_series(query)?;
    if !series.independent_integer_arguments() && !series.independent_datetime_arguments() {
        return None;
    }
    let (source, input) = series.plan(context, false).ok()?;
    let source = source?;
    let integer = source.integer_fits_i32();
    if !integer && source.unique_datetime_text_width().is_none() {
        return None;
    }
    // A positive divisor cannot cause divide-by-zero or MIN % -1.
    // Remainders can repeat, so retain the exact positions of the inputs
    // that are known to be injective after binding.
    let [field] = input.fields.as_slice() else {
        return None;
    };
    let direct = |expr: &Expr| matches!(expr,Expr::Identifier(id) if crate::schema::column_ident(id).is_ok_and(|name| name==field.name));
    use crate::series::Projection;
    let mut projection = Vec::with_capacity(select_body.projection.len());
    for item in &select_body.projection {
        let expr = match item {
            SelectItem::Wildcard(options) if *options == Default::default() => {
                projection.push(Projection::Identity);
                continue;
            }
            SelectItem::UnnamedExpr(expr) | SelectItem::ExprWithAlias { expr, .. } => expr,
            _ => return None,
        };
        projection.push(match expr {
            expr if direct(expr) => Projection::Identity,
            expr if int32_literal(expr).is_some() => Projection::Integer,
            Expr::Value(sqlparser::ast::Value::Null) if integer => Projection::Null,
            Expr::BinaryOp {
                left,
                op: sqlparser::ast::BinaryOperator::Modulo,
                right,
            } if integer
                && direct(left)
                && matches!(right.as_ref(),Expr::Value(sqlparser::ast::Value::Number(n,false)) if n.parse::<i32>().is_ok_and(|v|v>0)) =>
            {
                Projection::Integer
            }
            expr if integer => match constant_text_bytes(expr) {
                Some(bytes) => Projection::ConstantText(bytes),
                None => Projection::AffixedInteger(affixed_integer_bytes(expr, direct)?),
            },
            _ => return None,
        });
    }
    let (_, output) = super::select_source::select(session, query, view, context, true).ok()?;
    if output.fields.len() != projection.len() {
        return None;
    }
    let query = crate::relation_bind::query(query, false).ok()?;
    Some(IndependentSource {
        query,
        source,
        input,
        output,
        projection,
    })
}

pub(super) fn plain_projection(query: &Query) -> Option<&sqlparser::ast::Select> {
    let SetExpr::Select(select) = query.body.as_ref() else {
        return None;
    };
    let mut shape = query.clone();
    *shape.body = SetExpr::Select(Box::new(crate::sql::empty_select()));
    if shape != crate::sql::bare_query(SetExpr::Select(Box::new(crate::sql::empty_select()))) {
        return None;
    }
    let mut shape = (**select).clone();
    shape.select_token = crate::sql::empty_select().select_token;
    shape.from.clear();
    shape.projection.clear();
    if shape != crate::sql::empty_select() || select.from.len() != 1 || select.projection.is_empty()
    {
        return None;
    }
    Some(select)
}

pub(super) fn independent_series(
    query: &Query,
) -> Option<(&sqlparser::ast::Select, crate::series::Source<'_>)> {
    let select = plain_projection(query)?;
    let series = crate::series::source(&select.from[0]).ok()??;
    Some((select, series))
}
