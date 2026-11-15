use crate::bind::validate_expr_in;
use crate::context::EvalContext;
use crate::expr::{compare, eval, truth};
use crate::schema::table_name;
use crate::sql::relation;
use crate::storage::View;
use crate::string_functions::label as string_function_label;
use crate::types::*;
use sqlparser::ast::*;
use std::{
    cell::RefCell,
    cmp::Ordering,
    collections::{BTreeSet, BinaryHeap},
    ops::ControlFlow,
    rc::Rc,
    sync::atomic::AtomicBool,
};

// SQL classification limits this to a projection over the existing single
// empty row input. Bind through the real SELECT path without evaluating any
// expression; other operators must acquire their own explain support first.
pub(crate) fn explain_scalar(
    query: &Query,
    view: &View<'_>,
    context: EvalContext<'_>,
    cancel: &AtomicBool,
    prepare: bool,
) -> Result<Reply> {
    select(query, view, context, cancel, true, |_| Ok(None))?;
    Ok(Reply {
        columns: vec![Column::new("TP QUERY PLAN".into(), &Kind::Text)],
        rows: if prepare {
            vec![]
        } else {
            vec![
                vec![Cell::Text("Project".into())],
                vec![Cell::Text("  ->  Values Scan \"*VALUES*\" ".into())],
            ]
        },
        ..Default::default()
    })
}

pub(crate) fn explain_apply(query: &Query, database: &str, prepare: bool) -> Result<Reply> {
    let SetExpr::Select(select) = query.body.as_ref() else {
        unreachable!()
    };
    let table = &select.from[0];
    let TableFactor::Table {
        name: object,
        alias,
        ..
    } = &table.relation
    else {
        return Err(Error::unsupported(
            "EXPLAIN APPLY requires a stored left table",
        ));
    };
    let name = table_name(object, database)?;
    let left_alias = alias
        .as_ref()
        .map(|alias| alias.name.value.clone())
        .unwrap_or_else(|| object.0.last().unwrap().value.clone());
    struct LeftOnly<'a> {
        alias: &'a str,
    }
    impl Visitor for LeftOnly<'_> {
        type Break = Error;

        fn pre_visit_expr(&mut self, expr: &Expr) -> ControlFlow<Error> {
            match expr {
                Expr::CompoundIdentifier(parts)
                    if parts.len() >= 2
                        && crate::schema::name_eq(&parts[parts.len() - 2].value, self.alias) =>
                {
                    ControlFlow::Continue(())
                }
                Expr::Identifier(_) | Expr::CompoundIdentifier(_) => ControlFlow::Break(
                    Error::unsupported("EXPLAIN APPLY filter requires left table columns"),
                ),
                _ => ControlFlow::Continue(()),
            }
        }
    }
    if let Some(selection) = &select.selection
        && let ControlFlow::Break(error) = selection.visit(&mut LeftOnly { alias: &left_alias })
    {
        return Err(error);
    }
    let mut rows = vec![
        "Project".to_string(),
        "  ->  CROSS APPLY".to_string(),
        format!("        ->  Table Scan on {name}"),
    ];
    if let Some(selection) = &select.selection {
        rows.push(format!("              Filter Cond: ({selection})"));
    }
    rows.push("        ->  Table Function on generate_series".into());
    Ok(Reply {
        columns: vec![Column::new("TP QUERY PLAN".into(), &Kind::Text)],
        rows: if prepare {
            vec![]
        } else {
            rows.into_iter().map(|row| vec![Cell::Text(row)]).collect()
        },
        ..Default::default()
    })
}

pub(crate) use crate::types::{RowSink, RowVisitor};
pub(crate) type RowPrecheck<'a> = dyn Fn(&[(String, Row)]) -> Result<()> + 'a;

pub(crate) fn select<F>(
    query: &Query,
    view: &View<'_>,
    context: EvalContext<'_>,
    cancel: &AtomicBool,
    prepare: bool,
    virtual_rows: F,
) -> Result<(Reply, Schema)>
where
    F: FnOnce(&str) -> Result<Option<Vec<(String, Row)>>>,
{
    select_with_options(
        query,
        view,
        context,
        cancel,
        prepare,
        false,
        true,
        None,
        virtual_rows,
    )
}

/// Execute an ordinary stored table with optional primary-key scan ordering.
#[allow(clippy::too_many_arguments)]
pub(crate) fn select_ordered(
    query: &Query,
    view: &View<'_>,
    context: EvalContext<'_>,
    cancel: &AtomicBool,
    prepare: bool,
    charge_result: bool,
    sink: Option<&mut RowSink<'_>>,
) -> Result<(Reply, Schema)> {
    select_with_options(
        query,
        view,
        context,
        cancel,
        prepare,
        true,
        charge_result,
        sink,
        |_| Ok(None),
    )
}

#[allow(clippy::too_many_arguments)]
fn select_with_options<F>(
    query: &Query,
    view: &View<'_>,
    context: EvalContext<'_>,
    cancel: &AtomicBool,
    prepare: bool,
    ordered_source: bool,
    charge_result: bool,
    sink: Option<&mut RowSink<'_>>,
    virtual_rows: F,
) -> Result<(Reply, Schema)>
where
    F: FnOnce(&str) -> Result<Option<Vec<(String, Row)>>>,
{
    if crate::sql::is_multi(query) {
        return Err(Error::unsupported(
            "multiple sources require join execution",
        ));
    }
    let bound = crate::relation_bind::query(query, false)?;
    let query = &bound;
    let SetExpr::Select(select) = query.body.as_ref() else {
        unreachable!()
    };
    let name = select
        .from
        .first()
        .map(|from| table_name(relation(from)?, context.database))
        .transpose()?;
    let schema = name.as_ref().map(|name| view.schema(name)).transpose()?;
    if let Some(name) = &name
        && matches!(
            view.virtual_system_table(name)?,
            Some(table) if !matches!(
                table,
                crate::storage::SystemTable::Indexes
                    | crate::storage::SystemTable::InformationColumns
                    | crate::storage::SystemTable::InformationSchemata
                    | crate::storage::SystemTable::InformationTables
                    | crate::storage::SystemTable::InformationViews
            )
        )
        && select.projection.iter().any(|item| {
            matches!(
                item,
                SelectItem::Wildcard(_) | SelectItem::QualifiedWildcard(_, _)
            )
        })
    {
        return Err(Error::unsupported(
            "complete system table columns are not implemented",
        ));
    }
    let scope_columns = crate::relation_bind::scope_columns(query, schema.as_ref())?;
    let context = EvalContext {
        scope_columns: Some(&scope_columns),
        ..context
    };
    let input_schema = schema.clone();
    let input = move |order: Option<bool>,
                      materialize: bool,
                      emit: &mut RowVisitor<'_>,
                      precheck: &RowPrecheck<'_>| {
        let mut batches = |rows: Vec<(String, Row)>| {
            precheck(&rows)?;
            for row in rows {
                if !emit(row)? {
                    break;
                }
            }
            Ok(())
        };
        if let Some(name) = &name {
            match virtual_rows(name)? {
                Some(rows) => batches(rows),
                None if materialize => batches(view.rows(
                    name,
                    cancel,
                    crate::expr::primary_key(
                        select.selection.as_ref(),
                        input_schema.as_ref().unwrap(),
                        context,
                    ),
                )?),
                None => view.for_each_row(
                    name,
                    cancel,
                    crate::expr::primary_key(
                        select.selection.as_ref(),
                        input_schema.as_ref().unwrap(),
                        context,
                    ),
                    order,
                    emit,
                ),
            }
        } else {
            batches(vec![(String::new(), vec![])])
        }
    };
    if crate::aggregate::needed(query) {
        let labels = if let (Some(from), Some(schema)) = (select.from.first(), &schema) {
            let TableFactor::Table { name, alias, .. } = &from.relation else {
                unreachable!()
            };
            let qualifier = alias
                .as_ref()
                .map(|alias| &alias.name)
                .unwrap_or_else(|| name.0.last().unwrap());
            schema
                .fields
                .iter()
                .map(|field| format!("{}.{}", qualifier.value, field.name))
                .collect::<Vec<_>>()
        } else {
            vec![]
        };
        let (rewritten, output, plan) =
            crate::aggregate::plan(query, schema.as_ref(), context, &labels)?;
        return json_result_metadata(
            query,
            schema.as_ref(),
            select_rows_with(
                &rewritten,
                Some(output),
                context,
                cancel,
                prepare,
                false,
                charge_result,
                sink,
                |_, _, emit, precheck| {
                    let rows = plan.execute_with(
                        |source| input(None, false, source, &|_| Ok(())),
                        schema.as_ref(),
                        select.selection.as_ref(),
                        context,
                        cancel,
                    )?;
                    precheck(&rows)?;
                    for row in rows {
                        if !emit(row)? {
                            break;
                        }
                    }
                    Ok(())
                },
            ),
        );
    }
    json_result_metadata(
        query,
        schema.as_ref(),
        select_rows_with(
            query,
            schema.clone(),
            context,
            cancel,
            prepare,
            ordered_source,
            charge_result,
            sink,
            input,
        ),
    )
}

// JSON expression plans use MySQL display widths for their companion scalar
// columns. Apply that result-only contract to the whole query, including when
// JSON appears only in a predicate or subquery, without changing stored kinds.
pub(crate) fn json_result_metadata(
    query: &Query,
    source: Option<&Schema>,
    result: Result<(Reply, Schema)>,
) -> Result<(Reply, Schema)> {
    struct Find;
    impl Visitor for Find {
        type Break = ();
        fn pre_visit_expr(&mut self, expr: &Expr) -> ControlFlow<()> {
            if matches!(
                expr,
                Expr::BinaryOp {
                    op: BinaryOperator::Arrow | BinaryOperator::LongArrow,
                    ..
                }
            ) || matches!(expr, Expr::Function(function) if crate::json::is_function(&function.name.to_string().to_ascii_lowercase()))
            {
                ControlFlow::Break(())
            } else {
                ControlFlow::Continue(())
            }
        }
    }
    let (mut reply, output) = result?;
    if query.visit(&mut Find).is_continue() {
        return Ok((reply, output));
    }
    let SetExpr::Select(select) = query.body.as_ref() else {
        unreachable!()
    };
    let mut projections = Vec::with_capacity(reply.columns.len());
    for projection in &select.projection {
        match projection {
            SelectItem::Wildcard(_) | SelectItem::QualifiedWildcard(_, _) => {
                projections.extend(std::iter::repeat_n(
                    None,
                    source.map_or(0, |schema| schema.fields.len()),
                ));
            }
            SelectItem::UnnamedExpr(expr) | SelectItem::ExprWithAlias { expr, .. } => {
                projections.push(Some(expr));
            }
        }
    }
    debug_assert_eq!(projections.len(), reply.columns.len());
    for ((column, field), expression) in reply
        .columns
        .iter_mut()
        .zip(&output.fields)
        .zip(projections)
    {
        let direct = expression.is_none_or(|expression| {
            matches!(
                crate::bind::unparenthesized(expression),
                Expr::Identifier(_)
            )
        });
        match (&field.kind, direct) {
            (Kind::Json, false) => column.length = Some(u32::MAX as usize),
            (Kind::Varchar(length), _) => {
                column.length = Some(if direct || *length != 65535 {
                    *length
                } else {
                    u32::MAX as usize
                });
            }
            (Kind::Int32, _) => column.length = Some(11),
            (Kind::Int, false) => column.length = Some(21),
            // The shared gateway adds sign and decimal-point positions. Keep
            // this JSON-specific display width at 33 under that MO rule.
            (Kind::Decimal(38, 0), false) => column.length = Some(31),
            _ => {}
        }
    }
    Ok((reply, output))
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn select_rows_with<F>(
    query: &Query,
    schema: Option<Schema>,
    context: EvalContext<'_>,
    cancel: &AtomicBool,
    prepare: bool,
    ordered_source: bool,
    charge_result: bool,
    sink: Option<&mut RowSink<'_>>,
    input: F,
) -> Result<(Reply, Schema)>
where
    F: FnOnce(Option<bool>, bool, &mut RowVisitor<'_>, &RowPrecheck<'_>) -> Result<()>,
{
    let SetExpr::Select(select) = query.body.as_ref() else {
        unreachable!()
    };
    let distinct = select.distinct.is_some();
    let mut expressions = Vec::new();
    let mut columns = Vec::new();
    let mut fields = Vec::new();
    for projection in &select.projection {
        match projection {
            SelectItem::Wildcard(options) if *options == WildcardAdditionalOptions::default() => {
                for field in &schema
                    .as_ref()
                    .ok_or_else(crate::bind::no_tables_used)?
                    .fields
                {
                    expressions.push(Expr::Identifier(Ident::new(&field.name)));
                    columns.push(field.result_column(field.name.clone()));
                    fields.push(Field {
                        name: field.name.clone(),
                        kind: field.kind.clone(),
                        nullable: field.nullable,
                        auto_increment: false,
                        float_display: field.float_display,
                        sequence_slot: None,
                        default: field.default.clone(),
                        comment: String::new(),
                    });
                }
            }
            SelectItem::UnnamedExpr(e) | SelectItem::ExprWithAlias { expr: e, .. } => {
                let kind = validate_expr_in(e, schema.as_ref(), context)?;
                // Some predicate binders retain their historical integer
                // representation for durable view schemas. Direct query
                // projections expose MO's logical BOOL result without changing
                // stored SQL or catalog types.
                let kind = if crate::conditional::boolean_expr(e) {
                    Kind::Bool
                } else {
                    kind
                };
                let vector_predicate = vector_predicate(e, schema.as_ref(), context)?;
                let variable = crate::variables::boolean_label(e);
                let policy_variable = crate::variables::password_policy_label(e);
                // MO's appendSelectList strips only the outer parentheses
                // when generating an unnamed projection's heading.
                let heading = crate::bind::unparenthesized(e);
                let name = match projection {
                    SelectItem::ExprWithAlias { alias, .. } => alias.value.clone(),
                    _ => variable
                        .clone()
                        .or_else(|| policy_variable.clone())
                        .or_else(|| match heading {
                            Expr::Identifier(name) => Some(name.value.clone()),
                            _ => None,
                        })
                        .or_else(|| between_label(heading))
                        .or_else(|| like_label(heading))
                        .or_else(|| not_equal_label(heading))
                        .or_else(|| crate::numeric_cast::label(heading))
                        .or_else(|| crate::conditional::label(heading))
                        .or_else(|| string_function_label(heading))
                        .or_else(|| metric_label(heading))
                        .or_else(|| unary_vector_label(heading))
                        .or_else(|| slice_label(heading))
                        .or_else(|| {
                            (crate::vector_ops::is_vector(&kind) || vector_predicate)
                                .then(|| vector_label(heading))
                                .flatten()
                        })
                        .unwrap_or_else(|| heading.to_string()),
                };
                let source_field = match heading {
                    Expr::Identifier(name) => schema.as_ref().and_then(|schema| {
                        let index = crate::schema::field_index(schema, &name.value).ok()?;
                        schema.fields.get(index)
                    }),
                    _ => None,
                };
                let field = Field {
                    name: name.clone(),
                    kind: kind.clone(),
                    nullable: source_field.is_none_or(|field| field.nullable),
                    auto_increment: false,
                    float_display: source_field.and_then(|field| field.float_display),
                    sequence_slot: None,
                    default: source_field.and_then(|field| field.default.clone()),
                    comment: String::new(),
                };
                let mut column = match heading {
                    Expr::Value(
                        Value::SingleQuotedString(value) | Value::DoubleQuotedString(value),
                    ) => {
                        // base_binder exposes non-empty literals as VARCHAR(rune width)
                        // and empty literals as CHAR(0), independently of storage TEXT.
                        let width = value.chars().count();
                        let kind = if width == 0 {
                            Kind::Char(0)
                        } else {
                            Kind::Varchar(width)
                        };
                        let mut column = Column::new(name, &kind);
                        if width > 0 {
                            column.length = Some(width);
                        }
                        column
                    }
                    Expr::Value(Value::Null) => {
                        // Preserve the existing NULL result contract in this TEXT-only block.
                        let mut column = field.result_column(name);
                        column.length = None;
                        column
                    }
                    _ => field.result_column(name),
                };
                if variable.is_some() {
                    column.kind = "system_bool".into();
                } else if policy_variable.is_some() {
                    column.kind = "system_variable".into();
                } else if vector_predicate {
                    column.kind = "boolean".into();
                } else if matches!(e, Expr::Function(f) if f.name.to_string().eq_ignore_ascii_case("normalize_l2"))
                {
                    column.kind = "vector_normalized".into();
                    column.dimension = match kind {
                        Kind::Vector(dimension) | Kind::Vector64(dimension) => Some(dimension),
                        _ => unreachable!(),
                    };
                } else if metric_label(e).is_some() {
                    column.kind = "vector_metric".into();
                } else if matches!(e, Expr::Function(f) if f.name.to_string().eq_ignore_ascii_case("database"))
                {
                    column.kind = "varchar".into();
                }
                fields.push(field);
                columns.push(column);
                expressions.push(e.clone());
            }
            _ => return Err(Error::unsupported("projection is not implemented")),
        }
    }
    if distinct {
        for field in &fields {
            crate::aggregate::scalar_key(&field.kind)?;
        }
    }
    if let Some(selection) = &select.selection {
        crate::bind::validate_predicate_in(selection, schema.as_ref(), context)?;
    }
    let mut orders = Vec::new();
    if let Some(order) = &query.order_by {
        for item in &order.exprs {
            if item.nulls_first.is_some() || item.with_fill.is_some() {
                return Err(Error::unsupported("ORDER BY modifier is not implemented"));
            }
            // MO ignores a NULL sort key, including parenthesized NULL.
            if distinct
                && matches!(
                    crate::aggregate::normalized(&item.expr),
                    Expr::Value(Value::Null)
                )
            {
                continue;
            }
            if distinct
                && let Expr::Identifier(name) = &item.expr
                && columns
                    .iter()
                    .filter(|column| crate::schema::name_eq(&column.name, &name.value))
                    .take(2)
                    .count()
                    > 1
            {
                return Err(Error::unsupported(
                    "ORDER BY duplicate output names is not implemented",
                ));
            }
            if distinct
                && (matches!(&item.expr, Expr::Value(value) if !matches!(value, Value::Number(position, false) if position.bytes().all(|c| c.is_ascii_digit())))
                    || matches!(&item.expr, Expr::UnaryOp { op: UnaryOperator::Minus | UnaryOperator::Plus, expr } if matches!(expr.as_ref(), Expr::Value(Value::Number(_, false)))))
            {
                return Err(Error::new(
                    1149,
                    "42000",
                    "SQL syntax error: unsupported constant in ORDER BY",
                ));
            }
            let expression = if distinct
                && let Expr::Value(Value::Number(position, false)) = &item.expr
                && position.bytes().all(|c| c.is_ascii_digit())
            {
                let index = position
                    .parse::<usize>()
                    .ok()
                    .and_then(|n| n.checked_sub(1))
                    .filter(|&n| n < expressions.len())
                    .ok_or_else(|| {
                        Error::new(1149, "42000", "ORDER BY position is not in select list")
                    })?;
                expressions[index].clone()
            } else if let Expr::Identifier(name) = &item.expr {
                columns
                    .iter()
                    .position(|c| crate::schema::name_eq(&c.name, &name.value))
                    .map(|i| expressions[i].clone())
                    .unwrap_or_else(|| item.expr.clone())
            } else {
                item.expr.clone()
            };
            let expression = if distinct {
                expand_order_aliases(expression, &select.projection)
            } else {
                expression
            };
            if validate_expr_in(&expression, schema.as_ref(), context)? == Kind::Json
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
            if distinct
                && !expressions.iter().any(|projected| {
                    crate::aggregate::normalized(projected)
                        == crate::aggregate::normalized(&expression)
                })
            {
                return Err(Error::new(
                    1149,
                    "42000",
                    "SQL syntax error: for SELECT DISTINCT, ORDER BY expressions must appear in select list",
                ));
            }
            orders.push((expression, item.asc.unwrap_or(true)));
        }
    }
    // LIMIT/OFFSET are evaluated during preparation, so they must not execute
    // a predicate subquery before the prepared statement runs.
    let limit_context = EvalContext {
        subqueries: None,
        ..context
    };
    let limit = query.limit.as_ref().map_or(Ok(u64::MAX), |expression| {
        row_count(expression, limit_context, "LIMIT")
    })?;
    let offset = query.offset.as_ref().map_or(Ok(0), |offset| {
        row_count(&offset.value, limit_context, "OFFSET")
    })?;
    let take = offset.saturating_add(limit);
    let output = Schema {
        fields,
        id: None,
        database_id: None,
        primary_id: None,
        primary: vec![],
        indexes: vec![],
        sequence: None,
        created_time: None,
        view: false,
    };
    if prepare || limit == 0 {
        return Ok((
            Reply {
                columns,
                ..Default::default()
            },
            output,
        ));
    }
    // DISTINCT still computes its keys. Until non-DISTINCT ordinal ordering
    // resolves its projection position, retain the existing evaluation path.
    let output_needed = !context.exists_only
        || distinct
        || query.order_by.as_ref().is_some_and(|order| {
            order
                .exprs
                .iter()
                .any(|item| matches!(&item.expr, Expr::Value(Value::Number(..))))
        });
    let split_possible = output_needed
        && select.selection.is_none()
        && query.limit.is_none()
        && expressions.iter().any(|expression| {
            matches!(
                crate::bind::unparenthesized(expression),
                Expr::Function(function)
                    if function.name.to_string().eq_ignore_ascii_case("split_part")
            )
        });
    let precheck = |rows: &[(String, Row)]| {
        if output_needed && select.selection.is_none() && query.limit.is_none() {
            validate_split_count_columns(&expressions, schema.as_ref(), rows, cancel)
        } else {
            Ok(())
        }
    };
    let scan_order = if ordered_source && orders.len() == 1 {
        schema.as_ref().and_then(|schema| {
            let primary = schema.single_primary()?;
            if schema.extended_primary_format() {
                return None;
            }
            let Expr::Identifier(name) = &orders[0].0 else {
                return None;
            };
            (crate::schema::field_index(schema, &name.value).ok()? == primary)
                .then_some(orders[0].1)
        })
    } else {
        None
    };
    let ordered = scan_order.is_some();
    let take = usize::try_from(take).unwrap_or(usize::MAX);
    let offset_rows = usize::try_from(offset).unwrap_or(usize::MAX);
    let directions = Rc::new(orders.iter().map(|(_, asc)| *asc).collect::<Vec<_>>());
    let comparison_error = Rc::new(RefCell::new(None));
    let mut heap = BinaryHeap::new();
    let mut top = Vec::new();
    let mut seen = BTreeSet::new();
    let mut distinct_bytes = 0usize;
    let mut matched = 0u64;
    let mut returned = 0u64;
    let mut reply_rows = Vec::new();
    let mut result_bytes = 0usize;
    let mut scan_bytes = 0usize;
    let mut sink = sink;
    let collect_result = sink.is_none();
    let mut deliver = |row: Row| {
        if charge_result && collect_result {
            result_bytes =
                result_bytes.saturating_add(serde_json::to_vec(&row).map_err(storage)?.len());
            if result_bytes > MAX_RESULT {
                return Err(Error::resource(
                    "result/sort exceeds 4 MiB; reduce projection or data",
                ));
            }
        }
        if let Some(sink) = sink.as_deref_mut() {
            sink(row)
        } else {
            reply_rows.push(row);
            Ok(true)
        }
    };
    input(
        scan_order,
        split_possible,
        &mut |(_, input)| {
            check_cancel(cancel)?;
            if let Some(selection) = &select.selection
                && truth(eval(selection, schema.as_ref(), &input, context)?)? != Some(true)
            {
                return Ok(true);
            }
            let row = if output_needed {
                expressions
                    .iter()
                    .map(|e| eval(e, schema.as_ref(), &input, context))
                    .collect::<Result<Row>>()?
            } else {
                Vec::new()
            };
            if distinct {
                let key = row
                    .iter()
                    .map(crate::aggregate::key)
                    .collect::<Result<Vec<_>>>()?;
                if seen.contains(&key) {
                    return Ok(true);
                }
                let payload = row.iter().fold(0usize, |sum, value| {
                    sum.saturating_add(crate::aggregate::payload(value))
                });
                distinct_bytes = distinct_bytes
                    .saturating_add(128)
                    .saturating_add(row.len().saturating_mul(128))
                    .saturating_add(payload);
                if distinct_bytes > MAX_RESULT {
                    return Err(Error::resource("SELECT DISTINCT state exceeds 4 MiB"));
                }
                seen.insert(key);
            }
            let keys = orders
                .iter()
                .map(|(e, _)| eval(e, schema.as_ref(), &input, context))
                .collect::<Result<Row>>()?;
            if matched < offset && (orders.is_empty() || ordered) {
                matched = matched.saturating_add(1);
                return Ok(true);
            }
            matched = matched.saturating_add(1);
            if orders.is_empty() || ordered {
                let more = deliver(row)?;
                returned = returned.saturating_add(1);
                return Ok(more && returned < limit);
            }
            if charge_result && collect_result && offset == 0 && take == usize::MAX {
                scan_bytes = scan_bytes
                    .saturating_add(serde_json::to_vec(&row).map_err(storage)?.len())
                    .saturating_add(serde_json::to_vec(&keys).map_err(storage)?.len());
                if scan_bytes > MAX_RESULT {
                    return Err(Error::resource(
                        "result/sort exceeds 4 MiB; reduce projection or data",
                    ));
                }
            }
            let candidate = RankedRow {
                row,
                keys,
                sequence: matched,
                directions: Rc::clone(&directions),
                error: Rc::clone(&comparison_error),
            };
            if take == usize::MAX {
                heap.push(candidate);
            } else if top.len() < take {
                top.push(candidate);
                if top.len() == take {
                    top_heap_init(&mut top);
                }
            } else if candidate.compare_keys(&top[0]).is_lt() {
                top[0] = candidate;
                top_heap_fix(&mut top, 0);
            }
            Ok(true)
        },
        &precheck,
    )?;
    if let Some(error) = comparison_error.borrow_mut().take() {
        return Err(error);
    }
    let ordered = if take == usize::MAX {
        heap.into_sorted_vec()
    } else {
        if top.len() < take {
            top_heap_init(&mut top);
        }
        let mut ordered = Vec::with_capacity(top.len());
        while !top.is_empty() {
            ordered.push(top_heap_pop(&mut top));
        }
        ordered.reverse();
        ordered
    };
    for candidate in ordered.into_iter().skip(offset_rows) {
        if !deliver(candidate.row)? {
            break;
        }
    }
    Ok((
        Reply {
            columns,
            rows: reply_rows,
            ..Default::default()
        },
        output,
    ))
}

pub(crate) fn row_count(expression: &Expr, context: EvalContext<'_>, clause: &str) -> Result<u64> {
    match eval(expression, None, &[], context)? {
        Cell::Int(value) if value >= 0 => Ok(value as u64),
        Cell::UInt(value) => Ok(value),
        Cell::Null => Err(bad(format!("SQL syntax error: {clause} cannot be NULL"))),
        _ => Err(bad(format!(
            "SQL syntax error: {clause} must be a non-negative integer"
        ))),
    }
}

struct RankedRow {
    row: Row,
    keys: Row,
    sequence: u64,
    directions: Rc<Vec<bool>>,
    error: Rc<RefCell<Option<Error>>>,
}
impl PartialEq for RankedRow {
    fn eq(&self, other: &Self) -> bool {
        self.cmp(other).is_eq()
    }
}
impl Eq for RankedRow {}
impl PartialOrd for RankedRow {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}
impl Ord for RankedRow {
    fn cmp(&self, other: &Self) -> Ordering {
        self.compare_keys(other)
            .then_with(|| self.sequence.cmp(&other.sequence))
    }
}

impl RankedRow {
    fn compare_keys(&self, other: &Self) -> Ordering {
        for (index, ascending) in self.directions.iter().enumerate() {
            match compare(&self.keys[index], &other.keys[index]) {
                Ok(ordering) if !ordering.is_eq() => {
                    return if *ascending {
                        ordering
                    } else {
                        ordering.reverse()
                    };
                }
                Err(error) => {
                    let mut slot = self.error.borrow_mut();
                    if slot.is_none() {
                        *slot = Some(error);
                    }
                    return Ordering::Equal;
                }
                _ => {}
            }
        }
        Ordering::Equal
    }
}

// MO's bounded TOP operator uses container/heap directly. Equal sort keys do
// not acquire a sequence-number tie-break: heap.Init/Fix/Pop determine which
// duplicates remain and their output order. Unbounded sorting above retains
// the existing sequence order instead of changing the full-sort contract.
fn top_heap_init(rows: &mut [RankedRow]) {
    for root in (0..rows.len() / 2).rev() {
        top_heap_down(rows, root, rows.len());
    }
}

fn top_heap_fix(rows: &mut [RankedRow], root: usize) {
    if !top_heap_down(rows, root, rows.len()) {
        let mut child = root;
        while child > 0 {
            let parent = (child - 1) / 2;
            if !rows[child].compare_keys(&rows[parent]).is_gt() {
                break;
            }
            rows.swap(parent, child);
            child = parent;
        }
    }
}

fn top_heap_pop(rows: &mut Vec<RankedRow>) -> RankedRow {
    let remaining = rows.len() - 1;
    rows.swap(0, remaining);
    top_heap_down(rows, 0, remaining);
    rows.pop().unwrap()
}

fn top_heap_down(rows: &mut [RankedRow], mut root: usize, len: usize) -> bool {
    let original = root;
    loop {
        let left = root * 2 + 1;
        if left >= len {
            break;
        }
        let right = left + 1;
        let child = if right < len && rows[right].compare_keys(&rows[left]).is_gt() {
            right
        } else {
            left
        };
        if !rows[child].compare_keys(&rows[root]).is_gt() {
            break;
        }
        rows.swap(root, child);
        root = child;
    }
    root > original
}

// MO evaluates the implicit UINT32 cast over the input column before calling
// SPLIT_PART. For direct text/column projections, range errors must therefore
// precede a zero-count error in an earlier row. Keep this bounded to pure
// column inputs without WHERE/LIMIT and one SPLIT_PART projection alongside
// plain columns/literals: do not reorder errors from other functions or evaluate
// skipped branches, filters, count expressions or subqueries speculatively.
fn validate_split_count_columns(
    expressions: &[Expr],
    schema: Option<&Schema>,
    input: &[(String, Row)],
    cancel: &AtomicBool,
) -> Result<()> {
    let Some(schema) = schema else {
        return Ok(());
    };
    let mut split = None;
    for expr in expressions {
        match crate::bind::unparenthesized(expr) {
            Expr::Identifier(_) | Expr::Value(_) => {}
            Expr::Function(function)
                if function.name.to_string().eq_ignore_ascii_case("split_part")
                    && split.is_none() =>
            {
                split = Some(function);
            }
            _ => return Ok(()),
        }
    }
    if let Some(function) = split {
        let args = crate::bind::args(function)?;
        let [value, separator, count] = args.as_slice() else {
            return Ok(());
        };
        if ![value, separator]
            .iter()
            .all(|arg| match crate::bind::unparenthesized(arg) {
                Expr::Identifier(name) => crate::schema::field_index(schema, &name.value)
                    .is_ok_and(|i| schema.fields[i].kind.is_text()),
                Expr::Value(
                    Value::SingleQuotedString(_) | Value::DoubleQuotedString(_) | Value::Null,
                ) => true,
                _ => false,
            })
        {
            return Ok(());
        }
        let Expr::Identifier(name) = crate::bind::unparenthesized(count) else {
            return Ok(());
        };
        let index = crate::schema::field_index(schema, &name.value)?;
        let kind = &schema.fields[index].kind;
        if !kind.is_integer() {
            return Ok(());
        }
        for (_, row) in input {
            check_cancel(cancel)?;
            // MO's vector cast uses "uint" for negative signed inputs up to
            // INT32, whereas INT64 and UINT64 narrowing diagnose "uint32".
            if matches!(kind, Kind::Int8 | Kind::Int16 | Kind::Int24 | Kind::Int32)
                && let Cell::Int(value) = row[index]
                && value < 0
            {
                return Err(Error::new(
                    1690,
                    "22001",
                    format!("data out of range: data type uint, value '{value}'"),
                ));
            }
            crate::numeric_cast::cast(row[index].clone(), &Kind::Uint32)?;
        }
    }
    Ok(())
}

// MO's order binder resolves aliases inside the expression before applying
// the DISTINCT projection-membership check.
fn expand_order_aliases(mut expr: Expr, projection: &[SelectItem]) -> Expr {
    struct Expand<'a> {
        projection: &'a [SelectItem],
        query_depth: usize,
    }
    impl VisitorMut for Expand<'_> {
        type Break = ();
        fn pre_visit_query(&mut self, _: &mut Query) -> ControlFlow<()> {
            self.query_depth += 1;
            ControlFlow::Continue(())
        }
        fn post_visit_query(&mut self, _: &mut Query) -> ControlFlow<()> {
            self.query_depth -= 1;
            ControlFlow::Continue(())
        }
        fn pre_visit_expr(&mut self, expr: &mut Expr) -> ControlFlow<()> {
            let Expr::Identifier(name) = expr else {
                return ControlFlow::Continue(());
            };
            if self.query_depth != 0 {
                return ControlFlow::Continue(());
            }
            if let Some(replacement) = self.projection.iter().find_map(|item| match item {
                SelectItem::ExprWithAlias { expr, alias }
                    if crate::schema::name_eq(&alias.value, &name.value) =>
                {
                    Some(expr.clone())
                }
                _ => None,
            }) {
                *expr = replacement;
            }
            ControlFlow::Continue(())
        }
    }
    let _ = VisitMut::visit(
        &mut expr,
        &mut Expand {
            projection,
            query_depth: 0,
        },
    );
    expr
}

fn between_label(expr: &Expr) -> Option<String> {
    let Expr::Between {
        expr,
        low,
        high,
        negated,
    } = expr
    else {
        return None;
    };
    let operand = |value: &Expr| match value {
        Expr::Value(Value::SingleQuotedString(v) | Value::DoubleQuotedString(v)) => Some(v.clone()),
        Expr::Value(Value::Number(v, _)) => Some(v.clone()),
        Expr::Value(Value::Boolean(v)) => Some(v.to_string()),
        Expr::Value(Value::Null) => Some("null".into()),
        Expr::Identifier(v) => Some(v.value.clone()),
        _ => None,
    };
    Some(format!(
        "{} {}between {} and {}",
        operand(expr)?,
        if *negated { "not " } else { "" },
        operand(low)?,
        operand(high)?
    ))
}

fn not_equal_label(expr: &Expr) -> Option<String> {
    let Expr::BinaryOp {
        left,
        op: BinaryOperator::NotEq,
        right,
    } = expr
    else {
        return None;
    };
    let operand = |expr: &Expr| match expr {
        Expr::Value(Value::SingleQuotedString(value) | Value::DoubleQuotedString(value)) => {
            value.clone()
        }
        Expr::Value(Value::Null) => "null".into(),
        _ => unary_vector_label(expr).unwrap_or_else(|| expr.to_string()),
    };
    Some(format!("{} != {}", operand(left), operand(right)))
}

fn like_label(expr: &Expr) -> Option<String> {
    let (value, pattern, negated, operator) = match expr {
        Expr::Like {
            expr,
            pattern,
            negated,
            ..
        } => (expr, pattern, negated, "like"),
        Expr::ILike {
            expr,
            pattern,
            negated,
            ..
        } => (expr, pattern, negated, "ilike"),
        _ => return None,
    };
    let operand = |value: &Expr| match value {
        Expr::Value(Value::SingleQuotedString(v) | Value::DoubleQuotedString(v)) => {
            // MO formats backslashes in string expressions for column labels,
            // but preserves the escapes that are significant to LIKE.
            if !v.contains('\\') {
                return Some(v.clone());
            }
            let mut result = String::new();
            let mut chars = v.chars().peekable();
            while let Some(ch) = chars.next() {
                match ch {
                    '\\' if matches!(chars.peek(), Some('_' | '%')) => result.push('\\'),
                    '\\' => result.push_str(r"\\"),
                    '\n' => result.push_str(r"\n"),
                    '\0' => result.push_str(r"\0"),
                    '\r' => result.push_str(r"\r"),
                    '\u{8}' => result.push_str(r"\b"),
                    '\u{1a}' => result.push_str(r"\Z"),
                    '\t' => result.push_str(r"\t"),
                    _ => result.push(ch),
                }
            }
            Some(result)
        }
        Expr::Value(Value::Null) => Some("null".into()),
        Expr::Identifier(v) => Some(v.value.clone()),
        _ => None,
    };
    Some(format!(
        "{} {}{} {}",
        operand(value)?,
        if *negated { "not " } else { "" },
        operator,
        operand(pattern)?
    ))
}

fn vector_predicate(
    expr: &Expr,
    schema: Option<&Schema>,
    context: EvalContext<'_>,
) -> Result<bool> {
    let Expr::BinaryOp { left, op, right } = expr else {
        return Ok(false);
    };
    if !matches!(
        op,
        BinaryOperator::Eq
            | BinaryOperator::NotEq
            | BinaryOperator::Lt
            | BinaryOperator::LtEq
            | BinaryOperator::Gt
            | BinaryOperator::GtEq
    ) {
        return Ok(false);
    }
    Ok(
        crate::vector_ops::is_vector(&validate_expr_in(left, schema, context)?)
            || crate::vector_ops::is_vector(&validate_expr_in(right, schema, context)?),
    )
}

fn vector_label(expr: &Expr) -> Option<String> {
    let Expr::BinaryOp { left, op, right } = expr else {
        return None;
    };
    let operand = |expr: &Expr| match expr {
        Expr::Value(Value::SingleQuotedString(value) | Value::DoubleQuotedString(value)) => {
            value.clone()
        }
        Expr::Value(Value::Null) => "null".into(),
        _ => expr.to_string(),
    };
    Some(format!("{} {op} {}", operand(left), operand(right)))
}

fn unary_vector_label(expr: &Expr) -> Option<String> {
    let Expr::Function(function) = expr else {
        return None;
    };
    let name = function.name.to_string().to_ascii_lowercase();
    if !matches!(name.as_str(), "abs" | "sqrt") {
        return None;
    }
    let args = crate::bind::args(function).ok()?;
    let [arg] = args.as_slice() else {
        return None;
    };
    Some(format!("{name}({})", unary_vector_argument(arg)))
}

fn unary_vector_argument(expr: &Expr) -> String {
    match expr {
        Expr::Cast {
            kind: CastKind::Cast,
            expr,
            data_type,
            format: None,
        } => format!(
            "cast({} as {})",
            unary_vector_argument(expr),
            data_type.to_string().to_ascii_lowercase()
        ),
        Expr::Value(Value::SingleQuotedString(value) | Value::DoubleQuotedString(value)) => {
            value.clone()
        }
        Expr::Value(Value::Null) => "null".into(),
        _ => unary_vector_label(expr)
            .or_else(|| slice_label(expr))
            .unwrap_or_else(|| expr.to_string()),
    }
}

fn slice_label(expr: &Expr) -> Option<String> {
    let Expr::Function(function) = expr else {
        return None;
    };
    let name = function.name.to_string();
    if !name.eq_ignore_ascii_case("subvector") {
        return None;
    }
    let args = crate::bind::args(function).ok()?;
    let args = args
        .iter()
        .map(|arg| unary_vector_argument(arg))
        .collect::<Vec<_>>()
        .join(", ");
    Some(format!("{name}({args})"))
}

// MO prints string and NULL arguments without SQL quotes in these direct projections.
fn metric_label(expr: &Expr) -> Option<String> {
    let Expr::Function(function) = expr else {
        return None;
    };
    let name = function.name.to_string().to_ascii_lowercase();
    if !crate::vector_metrics::is_metric(&name) {
        return None;
    }
    let arguments = crate::bind::args(function).ok()?;
    let arguments = arguments
        .iter()
        .map(|expr| match expr {
            Expr::Value(Value::SingleQuotedString(value) | Value::DoubleQuotedString(value)) => {
                value.clone()
            }
            Expr::Value(Value::Null) => "null".into(),
            _ => expr.to_string(),
        })
        .collect::<Vec<_>>()
        .join(", ");
    Some(format!("{name}({arguments})"))
}
