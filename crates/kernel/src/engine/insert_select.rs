//! Materialize INSERT sources in the same authorized transaction as the write.
use super::*;
use crate::sql::Command;
use crate::write::WriteInput;
use sqlparser::ast::{Insert, SelectItem, SetExpr};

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
    mut command: Command,
    view: &View<'_>,
    context: EvalContext<'_>,
    prepare: bool,
    variables: &crate::load::LoadVariables,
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
        let transactional_generation = if !prepare
            && matches!(load.source, crate::load::LoadSource::Text(_))
            && session.transaction.is_some()
            && view.temporary(&target)?.is_none()
            && !column_target
            && !target_schema.fields.iter().any(|field| {
                matches!(
                    field.kind,
                    crate::types::Kind::Vector(_) | crate::types::Kind::Vector64(_)
                )
            }) {
            match view {
                View::Write(tx, _, _) => {
                    crate::storage::generation_candidate(tx, &view.key(&target)).map_err(storage)?
                }
                View::Read(..) => false,
            }
        } else {
            false
        };
        let stream_text = !prepare
            && matches!(load.source, crate::load::LoadSource::Text(_))
            && (session.transaction.is_none() || transactional_generation)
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
    if let Command::Delete(delete, _) = &command
        && crate::sql::projected_delete(delete)
    {
        let input = multi_update::materialize_delete(session, delete, view, context, prepare)?;
        return Ok((command, Some(WriteInput::Delete(Box::new(input)))));
    }
    if crate::sql::projected_update(&command) {
        let Command::Update(statement, limit, order_by, _) = &command else {
            unreachable!()
        };
        let update = multi_update::materialize(
            session,
            statement,
            limit.as_deref(),
            order_by,
            view,
            context,
            prepare,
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
        let (_, schema) = derived_query::select(session, &query, view, context, true)?;
        let schema = crate::schema::ctas_schema(schema)?;
        let Command::Create(_, _, inferred, _, _) = &mut command else {
            unreachable!();
        };
        *inferred = Some(schema.clone());
        if prepare {
            return Ok((command, Some(WriteInput::Rows(Vec::new()))));
        }
        let (reply, actual) =
            derived_query::select_unbounded(session, &query, view, context, false)?;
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
    let (_, schema) = derived_query::select(session, &query, view, context, true)?;
    if columns.len() != schema.fields.len() {
        return Err(crate::write::value_count(1));
    }
    let SetExpr::Select(select) = query.body.as_ref() else {
        unreachable!();
    };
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
                    SelectItem::UnnamedExpr(expr) | SelectItem::ExprWithAlias { expr, .. } => expr,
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
    if prepare {
        return Ok((command, Some(WriteInput::Rows(Vec::new()))));
    }
    let (reply, actual) = derived_query::select_unbounded(session, &query, view, context, false)?;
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
    let mut rows = reply.rows;
    for row in &mut rows {
        check_cancel(context.cancel)?;
        for (index, ((&column, source), value)) in
            columns.iter().zip(&schema.fields).zip(row).enumerate()
        {
            let target = &target_schema.fields[column].kind;
            if let Some(number) = &literal_numbers[index] {
                *value = number.clone();
            } else if let Some(text) = &literal_text[index] {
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
                    column_errors[index],
                )?;
            }
        }
    }
    Ok((command, Some(WriteInput::Rows(rows))))
}
