//! Execute non-lateral derived sources in the caller's existing transaction view.
use super::*;
use crate::types::Schema;
use sqlparser::ast::{
    Distinct, Expr, Ident, Query, SelectItem, SetExpr, SetOperator, SetQuantifier,
};

pub(super) fn select(
    session: &Session,
    query: &Query,
    view: &View<'_>,
    context: EvalContext<'_>,
    prepare: bool,
) -> Result<(Reply, Schema)> {
    execute(session, query, view, context, prepare, true, None, 0)
}

/// Apply the derived-query multi-source checks before any source is read.
/// The caller supplies the same view and context that will execute the query.
fn authorize_inner_sources(
    session: &Session,
    query: &Query,
    view: &View<'_>,
    context: EvalContext<'_>,
    view_definition: bool,
) -> Result<()> {
    if !view_definition && let Some(principal) = &session.principal {
        roles::check(
            view,
            principal,
            false,
            session.secondary_roles,
            &session.cancel,
        )?;
    }
    for source in crate::sql::sources(query)? {
        if crate::series::source(&source)?.is_some()
            || crate::sql::derived_source(&source)?.is_some()
        {
            continue;
        }
        let name = crate::schema::table_name(crate::sql::relation(&source)?, context.database)?;
        view.check_system_table_visibility(&name)?;
        if !view_definition && let Some(principal) = &session.principal {
            let mut select = crate::sql::empty_select();
            select.from.push(source);
            let one = crate::sql::bare_query(SetExpr::Select(Box::new(select)));
            roles::authorize(
                view,
                principal,
                &crate::sql::Command::Select(one, 0),
                &session.database,
                session.secondary_roles,
                &session.cancel,
            )?;
        }
    }
    Ok(())
}

/// INSERT SELECT writes into the target transaction; its intermediate rows are
/// not a client result and therefore do not use the client result byte budget.
pub(super) fn select_unbounded(
    session: &Session,
    query: &Query,
    view: &View<'_>,
    context: EvalContext<'_>,
    prepare: bool,
) -> Result<(Reply, Schema)> {
    execute(session, query, view, context, prepare, false, None, 0)
}

/// A view-independent, directly projected integer source. It is prepared in
/// the statement view, then consumed without retaining the writer's borrow.
pub(super) struct IndependentSource {
    query: Query,
    source: crate::series::Plan,
    input: Schema,
    output: Schema,
}

impl IndependentSource {
    pub(super) fn width(&self) -> usize {
        self.output.fields.len()
    }

    pub(super) fn integer_plan(&self) -> &crate::series::Plan {
        &self.source
    }

    pub(super) fn execute(
        &self,
        context: EvalContext<'_>,
        cancel: &AtomicBool,
        sink: &mut crate::query::RowSink<'_>,
    ) -> Result<()> {
        let scope = crate::relation_bind::scope_columns(&self.query, Some(&self.input))?;
        let context = EvalContext {
            scope_columns: Some(&scope),
            subqueries: None,
            ..context
        };
        let (_, actual) = crate::query::select_rows_with(
            &self.query,
            Some(self.input.clone()),
            context,
            cancel,
            false,
            false,
            false,
            Some(sink),
            |_, materialize, emit, _| {
                if materialize {
                    return Err(storage(
                        "independent INSERT source requested materialization",
                    ));
                }
                self.source.for_each(cancel, emit)
            },
        )?;
        if actual.fields.len() != self.output.fields.len()
            || actual
                .fields
                .iter()
                .zip(&self.output.fields)
                .any(|(a, b)| a.kind != b.kind || a.float_display != b.float_display)
        {
            return Err(storage(
                "INSERT SELECT source schema changed during execution",
            ));
        }
        Ok(())
    }
}

pub(super) fn independent_source(
    session: &Session,
    query: &Query,
    view: &View<'_>,
    context: EvalContext<'_>,
) -> Option<IndependentSource> {
    let SetExpr::Select(select_body) = query.body.as_ref() else {
        return None;
    };
    let mut query_shape = query.clone();
    *query_shape.body = SetExpr::Select(Box::new(crate::sql::empty_select()));
    if query_shape != crate::sql::bare_query(SetExpr::Select(Box::new(crate::sql::empty_select())))
    {
        return None;
    }
    let mut shape = (**select_body).clone();
    shape.select_token = crate::sql::empty_select().select_token;
    shape.from.clear();
    shape.projection.clear();
    if shape != crate::sql::empty_select()
        || select_body.from.len() != 1
        || select_body.projection.is_empty()
        || !select_body.projection.iter().all(
            |item| matches!(item, SelectItem::Wildcard(options) if *options == Default::default()),
        )
    {
        return None;
    }
    let series = crate::series::source(&select_body.from[0]).ok()??;
    if !series.independent_integer_arguments() {
        return None;
    }
    let (source, input) = series.plan(context, false).ok()?;
    let source = source?;
    if !source.integer_fits_i32() {
        return None;
    }
    let (_, output) = select(session, query, view, context, true).ok()?;
    let query = crate::relation_bind::query(query, false).ok()?;
    Some(IndependentSource {
        query,
        source,
        input,
        output,
    })
}

fn union_column_expressions(body: &SetExpr, width: usize) -> Vec<Option<&Expr>> {
    let select = match body {
        SetExpr::Select(select) => select,
        SetExpr::Query(query) => {
            return union_column_expressions(query.body.as_ref(), width);
        }
        SetExpr::SetOperation {
            left,
            right,
            op: SetOperator::Union,
            ..
        } => {
            let left = union_column_expressions(left, width);
            let right = union_column_expressions(right, width);
            return left
                .into_iter()
                .zip(right)
                .map(|(left, right)| {
                    let left_null = left.is_some_and(crate::conditional::null_literal);
                    let right_null = right.is_some_and(crate::conditional::null_literal);
                    match (left_null, right_null) {
                        (true, true) | (false, true) => left,
                        (true, false) => right,
                        (false, false) => left.or(right),
                    }
                })
                .collect();
        }
        _ => return vec![None; width],
    };
    let wildcards = select
        .projection
        .iter()
        .filter(|item| matches!(item, SelectItem::Wildcard(_)))
        .count();
    if wildcards > 1 {
        return vec![None; width];
    }
    let direct = select.projection.len() - wildcards;
    let wildcard_width = width.saturating_sub(direct);
    let mut expressions = Vec::with_capacity(width);
    for item in &select.projection {
        match item {
            SelectItem::Wildcard(_) => {
                expressions.extend(std::iter::repeat_n(None, wildcard_width));
            }
            SelectItem::UnnamedExpr(expr) | SelectItem::ExprWithAlias { expr, .. } => {
                expressions.push(Some(expr));
            }
            _ => return vec![None; width],
        }
    }
    if expressions.len() == width {
        expressions
    } else {
        vec![None; width]
    }
}

fn union_decimal_kind(kinds: &[&Kind]) -> Result<Kind> {
    let mut scale = 0usize;
    let mut integral = 0usize;
    for kind in kinds {
        let (width, decimal_scale) = match kind {
            Kind::Decimal(precision, scale) => (precision.saturating_sub(*scale), *scale),
            Kind::Int8 | Kind::Uint8 => (3, 0),
            Kind::Int16 | Kind::Uint16 => (5, 0),
            Kind::Int24 | Kind::Uint24 | Kind::Int32 | Kind::Uint32 => (10, 0),
            Kind::Int => (19, 0),
            Kind::Uint64 => (20, 0),
            _ => unreachable!(),
        };
        integral = integral.max(width);
        scale = scale.max(decimal_scale);
    }
    let precision = integral.checked_add(scale).ok_or_else(|| {
        Error::unsupported("UNION DECIMAL type alignment precision is not implemented")
    })?;
    if precision > 65 {
        return Err(Error::unsupported(
            "UNION DECIMAL type alignment beyond 65 digits is not implemented",
        ));
    }
    Ok(Kind::Decimal(precision, scale))
}

fn union_kind(
    left: &Kind,
    left_expr: Option<&Expr>,
    right: &Kind,
    right_expr: Option<&Expr>,
) -> Result<Kind> {
    if left == right {
        return Ok(left.clone());
    }
    if left_expr.is_some_and(crate::conditional::null_literal) {
        return Ok(right.clone());
    }
    if right_expr.is_some_and(crate::conditional::null_literal) {
        return Ok(left.clone());
    }
    let kinds = [left, right];
    if kinds.iter().any(|kind| kind.is_text())
        && kinds.iter().all(|kind| kind.is_text() || kind.is_number())
    {
        // MO mixedStringNumericToVarchar uses the maximum VARCHAR width.
        return Ok(Kind::Varchar(65535));
    }
    if kinds.iter().all(|kind| kind.is_number()) {
        let decimal = kinds.iter().any(|kind| matches!(kind, Kind::Decimal(..)));
        let floating = kinds
            .iter()
            .any(|kind| matches!(kind, Kind::Float | Kind::Float32));
        if decimal {
            if floating {
                return Err(Error::unsupported(
                    "UNION mixed DECIMAL and floating types are not implemented",
                ));
            }
            return union_decimal_kind(&kinds);
        }
        if kinds.iter().any(|kind| **kind == Kind::Float) {
            return Ok(Kind::Float);
        }
        if kinds.iter().any(|kind| **kind == Kind::Float32) {
            return Ok(Kind::Float32);
        }
    }
    let fallback = Expr::Identifier(Ident::new("union_branch"));
    crate::conditional::validate_function(
        "coalesce",
        &[
            left_expr.unwrap_or(&fallback),
            right_expr.unwrap_or(&fallback),
        ],
        &[left.clone(), right.clone()],
        crate::bind::validate_comparison_operands,
    )
}

fn align_union_rows(
    rows: Vec<crate::types::Row>,
    source: &Schema,
    expressions: &[Option<&Expr>],
    targets: &[Kind],
    context: EvalContext<'_>,
) -> Result<Vec<crate::types::Row>> {
    for ((field, expression), target) in source.fields.iter().zip(expressions).zip(targets) {
        if expression.is_some_and(crate::conditional::null_literal) || field.kind == *target {
            continue;
        }
        if target.is_text() {
            crate::string_cast::validate(&field.kind, target.clone())?;
        } else if matches!(target, Kind::Decimal(..)) {
            crate::decimal::validate_cast(&field.kind, false, target.clone())?;
        } else if target.is_number() {
            crate::numeric_cast::validate(&field.kind, target.clone())?;
        } else {
            return Err(Error::unsupported(
                "UNION branch result conversion is not implemented",
            ));
        }
    }
    rows.into_iter()
        .map(|row| {
            check_cancel(context.cancel)?;
            if row.len() != targets.len() {
                return Err(crate::types::bad(
                    "UNION branch row has a different number of columns",
                ));
            }
            row.into_iter()
                .zip(&source.fields)
                .zip(targets)
                .map(|((value, field), target)| {
                    if value == Cell::Null || field.kind == *target {
                        return Ok(value);
                    }
                    if target.is_text() {
                        crate::string_cast::convert(
                            value,
                            &field.kind,
                            target,
                            context.time_zone,
                            true,
                        )
                    } else if matches!(target, Kind::Decimal(..)) {
                        crate::decimal::cast(value, target)
                    } else if target.is_number() {
                        crate::numeric_cast::cast(value, target)
                    } else {
                        Err(Error::unsupported(
                            "UNION branch result conversion is not implemented",
                        ))
                    }
                })
                .collect()
        })
        .collect()
}

#[cfg(test)]
type DerivedLookupTrace = Vec<(String, bool, bool, bool)>;

#[cfg(test)]
thread_local! {
    static DERIVED_EXECUTIONS: std::cell::RefCell<Option<Vec<(String, bool)>>> = const { std::cell::RefCell::new(None) };
    pub(crate) static DERIVED_LOOKUPS: std::cell::RefCell<Option<DerivedLookupTrace>> = const { std::cell::RefCell::new(None) };
    static DERIVED_MEMO_HITS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

// Same-statement derived/CTE reuse: the first complete execution of a body
// runs the normal branches below while the memo records its rows; later
// references of the same Query AST replay them through the caller's own
// machinery. Depth 0 covers the statement itself and scalar-subquery tops
// (whose non-correlated results already live in the subquery entries cache),
// and body call sites always strip the outer scope before recursing — a
// correlated body fails binding exactly as it does today. An outer that
// stayed bound would break that invariant, so sharing is refused then too.
#[allow(clippy::too_many_arguments)]
pub(super) fn execute(
    session: &Session,
    query: &Query,
    view: &View<'_>,
    context: EvalContext<'_>,
    prepare: bool,
    charge_result: bool,
    sink: Option<&mut crate::query::RowSink<'_>>,
    depth: usize,
) -> Result<(Reply, Schema)> {
    check_cancel(&session.cancel)?;
    let memo = if !prepare && depth >= 1 && context.outer.is_none() {
        context.subqueries
    } else {
        None
    };
    let memo = match memo {
        Some(subqueries) if context.join_reorder_forbidden => {
            if subqueries.derived_safe_to_share(query, context)? {
                Some(subqueries)
            } else {
                None
            }
        }
        other => other,
    };
    let Some(subqueries) = memo else {
        #[cfg(test)]
        if !prepare && depth >= 1 {
            DERIVED_EXECUTIONS.with(|executions| {
                if let Some(executions) = executions.borrow_mut().as_mut() {
                    executions.push((query.to_string(), context.join_reorder_forbidden));
                }
            });
        }
        return execute_uncached(
            session,
            query,
            view,
            context,
            prepare,
            charge_result,
            sink,
            depth,
        );
    };
    let cached = subqueries.derived_rows(query, context.join_reorder_forbidden)?;
    #[cfg(test)]
    DERIVED_LOOKUPS.with(|trace| {
        if let Some(trace) = trace.borrow_mut().as_mut() {
            trace.push((
                query.to_string(),
                context.join_reorder_forbidden,
                cached.is_some(),
                context.join_reorder_forbidden
                    && cached.is_none()
                    && subqueries.derived_rows(query, false).unwrap().is_some(),
            ));
        }
    });
    if let Some((rows, schema)) = cached {
        #[cfg(test)]
        DERIVED_MEMO_HITS.with(|hits| hits.set(hits.get() + 1));
        // Rows are already projected; field names must never be re-evaluated.
        let columns = schema
            .fields
            .iter()
            .map(|field| field.result_column(field.name.clone()))
            .collect();
        let mut reply = Reply {
            columns,
            result_schema: Some(schema.clone()),
            ..Default::default()
        };
        let mut bytes = 0usize;
        let mut sink = sink;
        for row in rows.iter() {
            check_cancel(&session.cancel)?;
            if let Some(sink) = sink.as_deref_mut() {
                if !sink(row.clone())? {
                    break;
                }
            } else {
                if charge_result {
                    bytes = bytes.saturating_add(
                        serde_json::to_vec(row)
                            .map_err(crate::types::storage)?
                            .len(),
                    );
                    if bytes > crate::types::MAX_RESPONSE {
                        return Err(crate::types::Error::resource(
                            "result/sort exceeds 8 MiB; reduce projection or data",
                        ));
                    }
                }
                reply.rows.push(row.clone());
            }
        }
        return Ok((reply, schema));
    }
    #[cfg(test)]
    DERIVED_EXECUTIONS.with(|executions| {
        if let Some(executions) = executions.borrow_mut().as_mut() {
            executions.push((query.to_string(), context.join_reorder_forbidden));
        }
    });
    let Some(sink) = sink else {
        let (reply, schema) = execute_uncached(
            session,
            query,
            view,
            context,
            prepare,
            charge_result,
            None,
            depth,
        )?;
        // Sharing is best effort: the shared-materialization budget only
        // decides whether later references can replay this body; the rows
        // stay with the caller either way.
        let _ = subqueries.remember_derived(
            query,
            context.join_reorder_forbidden,
            std::rc::Rc::new(reply.rows.clone()),
            &schema,
        );
        return Ok((reply, schema));
    };
    // Streaming callers: forward every row while teeing into the memo. A sink
    // that stops early (LIMIT, EXISTS) leaves the recording incomplete and
    // the body unshared; the join's row metric bounds the transient side.
    let mut recorded = Vec::new();
    let mut recording = true;
    let mut stopped = false;
    let mut bytes = 0usize;
    let mut forward = |row: crate::types::Row| {
        if recording {
            bytes = bytes.saturating_add(crate::join::row_size(&row));
            if bytes <= crate::types::MAX_RESULT {
                recorded.push(row.clone());
            } else {
                recording = false;
                recorded = Vec::new();
            }
        }
        let keep = sink(row)?;
        if !keep {
            stopped = true;
        }
        Ok(keep)
    };
    let result = execute_uncached(
        session,
        query,
        view,
        context,
        prepare,
        charge_result,
        Some(&mut forward),
        depth,
    );
    if recording
        && !stopped
        && let Ok((_, schema)) = &result
    {
        let _ = subqueries.remember_derived(
            query,
            context.join_reorder_forbidden,
            std::rc::Rc::new(std::mem::take(&mut recorded)),
            schema,
        );
    }
    result
}

#[allow(clippy::too_many_arguments)]
fn execute_uncached(
    session: &Session,
    query: &Query,
    view: &View<'_>,
    context: EvalContext<'_>,
    prepare: bool,
    charge_result: bool,
    sink: Option<&mut crate::query::RowSink<'_>>,
    depth: usize,
) -> Result<(Reply, Schema)> {
    let view_definition = context.subqueries.is_some_and(|s| s.is_view_definition());
    if let SetExpr::SetOperation {
        left,
        right,
        op: SetOperator::Union,
        set_quantifier,
    } = query.body.as_ref()
    {
        let branch = |body: &SetExpr| crate::sql::bare_query(body.clone());
        let left_query = branch(left);
        let right_query = branch(right);
        // UNION distinct, ordering, and offsets need branch values even when
        // the enclosing EXISTS only tests whether the final rows are empty.
        let branch_context = EvalContext {
            exists_only: false,
            join_reorder_forbidden: context.join_reorder_forbidden
                || query.limit.is_some()
                || query.offset.is_some()
                || query.fetch.is_some()
                || !query.limit_by.is_empty(),
            ..context
        };
        let (left, mut schema) = execute(
            session,
            &left_query,
            view,
            branch_context,
            prepare,
            charge_result,
            None,
            depth,
        )?;
        let (right, right_schema) = execute(
            session,
            &right_query,
            view,
            branch_context,
            prepare,
            charge_result,
            None,
            depth,
        )?;
        if schema.fields.len() != right_schema.fields.len() {
            return Err(Error::unsupported(
                "SELECT statements have different number of columns",
            ));
        }
        let left_expressions =
            union_column_expressions(left_query.body.as_ref(), schema.fields.len());
        let right_expressions =
            union_column_expressions(right_query.body.as_ref(), right_schema.fields.len());
        let targets = schema
            .fields
            .iter()
            .zip(&right_schema.fields)
            .zip(left_expressions.iter().zip(&right_expressions))
            .map(|((left, right), (left_expr, right_expr))| {
                union_kind(&left.kind, *left_expr, &right.kind, *right_expr)
            })
            .collect::<Result<Vec<_>>>()?;
        let left_rows = align_union_rows(left.rows, &schema, &left_expressions, &targets, context)?;
        let right_rows = align_union_rows(
            right.rows,
            &right_schema,
            &right_expressions,
            &targets,
            context,
        )?;
        for ((field, right), target) in schema
            .fields
            .iter_mut()
            .zip(right_schema.fields)
            .zip(targets)
        {
            if field.kind != target {
                field.kind = target;
                field.float_display = None;
            }
            field.nullable |= right.nullable;
        }
        let mut rows = left_rows
            .into_iter()
            .map(|row| (String::new(), row))
            .collect::<Vec<_>>();
        rows.extend(right_rows.into_iter().map(|row| (String::new(), row)));
        // This constant only constructs a synthetic wildcard SELECT. No user
        // SQL is reconstructed; the original outer clauses stay as AST nodes.
        let sqlparser::ast::Statement::Query(mut materialized) = crate::sql::parse("SELECT *")?
        else {
            unreachable!()
        };
        materialized.order_by = query.order_by.clone();
        materialized.limit = query.limit.clone();
        materialized.offset = query.offset.clone();
        let SetExpr::Select(select) = materialized.body.as_mut() else {
            unreachable!()
        };
        select.distinct = match set_quantifier {
            SetQuantifier::All => None,
            SetQuantifier::None | SetQuantifier::Distinct => Some(Distinct::Distinct),
            _ => {
                return Err(Error::unsupported(
                    "UNION BY NAME quantifier is not implemented",
                ));
            }
        };
        let scope_columns = crate::relation_bind::scope_columns(&materialized, Some(&schema))?;
        let context = EvalContext {
            scope_columns: Some(&scope_columns),
            ..context
        };
        return crate::query::select_rows_with(
            &materialized,
            Some(schema),
            context,
            &session.cancel,
            prepare,
            false,
            charge_result,
            sink,
            move |_, _, emit, precheck| {
                precheck(&rows)?;
                for row in rows {
                    if !emit(row)? {
                        break;
                    }
                }
                Ok(())
            },
        );
    }
    if let Some((inner, alias)) = crate::sql::derived(query) {
        if depth >= 8 {
            return Err(Error::resource("more than 8 nested derived tables"));
        }
        let (_, schema) = execute(
            session,
            inner,
            view,
            EvalContext {
                exists_only: false,
                outer: None,
                scope_columns: None,
                ..context
            },
            true,
            charge_result,
            None,
            depth + 1,
        )?;
        let schema = crate::sql::aliased_schema(schema, alias)?;
        let bound = crate::relation_bind::query(query, false)?;
        let scope_columns = crate::relation_bind::scope_columns(&bound, Some(&schema))?;
        let context = EvalContext {
            scope_columns: Some(&scope_columns),
            ..context
        };
        if crate::aggregate::needed(&bound) {
            let (rewritten, output, plan) =
                crate::aggregate::plan(&bound, Some(&schema), context, &[])?;
            let context = EvalContext {
                join_reorder_forbidden: context.join_reorder_forbidden
                    || !plan.join_direction_reorderable()
                    || bound.limit.is_some()
                    || bound.offset.is_some()
                    || bound.fetch.is_some()
                    || !bound.limit_by.is_empty(),
                ..context
            };
            let SetExpr::Select(select) = bound.body.as_ref() else {
                unreachable!()
            };
            return crate::query::json_result_metadata(
                query,
                Some(&schema),
                crate::query::select_rows_with(
                    &rewritten,
                    Some(output),
                    context,
                    &session.cancel,
                    prepare,
                    false,
                    charge_result,
                    sink,
                    |_, _, emit, precheck| {
                        let filter = select.selection.as_ref().map(|selection| {
                            crate::expr::CompiledFilter::compile(selection, Some(&schema), context)
                        });
                        if !prepare
                            && matches!(view, View::Read(..))
                            && context.outer.is_none()
                            && crate::sql::is_multi(inner)
                            && plan.has_groups()
                            && plan.batch_support(&schema)
                            && filter.as_ref().is_none_or(|filter| filter.batch_support())
                        {
                            let result = plan.execute_group_inputs(
                                |consume| {
                                    let execute_system = |name: &str| {
                                        virtual_system_rows(
                                            view,
                                            name,
                                            &session.engine.sequences,
                                            &session.cancel,
                                        )
                                    };
                                    crate::join::projected_batches(
                                        inner,
                                        view,
                                        EvalContext {
                                            exists_only: false,
                                            outer: None,
                                            scope_columns: None,
                                            ..context
                                        },
                                        &session.cancel,
                                        depth + 1,
                                        &execute_system,
                                        &schema,
                                        &mut |input| match input {
                                            crate::join::ProjectionInput::Batch(batch) => {
                                                let selected = if let Some(filter) = &filter {
                                                    filter.select_batch(
                                                        batch,
                                                        Some(&schema),
                                                        context,
                                                    )?
                                                } else {
                                                    (0..batch.rows() as u32).collect()
                                                };
                                                consume(crate::aggregate::GroupInput::Batch(
                                                    batch, &selected,
                                                ))
                                            }
                                            crate::join::ProjectionInput::Row(row) => {
                                                if let Some(filter) = &filter
                                                    && crate::expr::truth(
                                                        filter.eval_with_prefilter(
                                                            Some(&schema),
                                                            row,
                                                            context,
                                                        )?,
                                                    )? != Some(true)
                                                {
                                                    return Ok(true);
                                                }
                                                consume(crate::aggregate::GroupInput::Row(row))
                                            }
                                        },
                                    )
                                },
                                &schema,
                                context,
                                &session.cancel,
                            );
                            match result {
                                Ok(rows) => {
                                    #[cfg(test)]
                                    crate::join::BATCH_DERIVED_TRACE
                                        .with(|trace| trace.borrow_mut().3 += 1);
                                    precheck(&rows)?;
                                    for row in rows {
                                        if !emit(row)? {
                                            break;
                                        }
                                    }
                                    return Ok(());
                                }
                                Err(error) if error.code == 1037 && !error.no_batch_retry => {
                                    #[cfg(test)]
                                    crate::join::BATCH_DERIVED_FALLBACK_TRACE
                                        .with(|trace| trace.set(trace.get() + 1));
                                    if std::env::var_os("MORS_BATCH_OPERATOR_TRACE").is_some() {
                                        eprintln!("batch_derived_group_fallback");
                                    }
                                }
                                Err(error) => return Err(error),
                            }
                        }
                        let rows = plan.execute_with(
                            |source| {
                                let mut inner_sink = |row| source((String::new(), row));
                                execute(
                                    session,
                                    inner,
                                    view,
                                    EvalContext {
                                        exists_only: false,
                                        outer: None,
                                        scope_columns: None,
                                        ..context
                                    },
                                    false,
                                    charge_result,
                                    Some(&mut inner_sink),
                                    depth + 1,
                                )?;
                                Ok(())
                            },
                            Some(&schema),
                            select.selection.as_ref(),
                            context,
                            &session.cancel,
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
        let context = EvalContext {
            join_reorder_forbidden: context.join_reorder_forbidden
                || bound.limit.is_some()
                || bound.offset.is_some()
                || bound.fetch.is_some()
                || !bound.limit_by.is_empty(),
            ..context
        };
        return crate::query::json_result_metadata(
            query,
            Some(&schema),
            crate::query::select_rows_with(
                &bound,
                Some(schema.clone()),
                context,
                &session.cancel,
                prepare,
                false,
                charge_result,
                sink,
                |_, materialize, emit, precheck| {
                    if materialize {
                        let (reply, _) = execute(
                            session,
                            inner,
                            view,
                            EvalContext {
                                exists_only: false,
                                outer: None,
                                scope_columns: None,
                                ..context
                            },
                            false,
                            charge_result,
                            None,
                            depth + 1,
                        )?;
                        let rows = reply
                            .rows
                            .into_iter()
                            .map(|row| (String::new(), row))
                            .collect::<Vec<_>>();
                        precheck(&rows)?;
                        for row in rows {
                            if !emit(row)? {
                                break;
                            }
                        }
                        return Ok(());
                    }
                    let mut inner_sink = |row| emit((String::new(), row));
                    execute(
                        session,
                        inner,
                        view,
                        EvalContext {
                            exists_only: false,
                            outer: None,
                            scope_columns: None,
                            ..context
                        },
                        false,
                        charge_result,
                        Some(&mut inner_sink),
                        depth + 1,
                    )?;
                    Ok(())
                },
            ),
        );
    }

    if !crate::sql::is_multi(query) && crate::series::uses(query) {
        if !view_definition && let Some(principal) = &session.principal {
            roles::check(
                view,
                principal,
                false,
                session.secondary_roles,
                &session.cancel,
            )?;
        }
        let SetExpr::Select(select) = query.body.as_ref() else {
            unreachable!()
        };
        let series = crate::series::source(&select.from[0])?.unwrap();
        let (generated, schema) = series.plan(context, prepare)?;
        let bound = crate::relation_bind::query(query, false)?;
        let scope_columns = crate::relation_bind::scope_columns(&bound, Some(&schema))?;
        let context = EvalContext {
            scope_columns: Some(&scope_columns),
            ..context
        };
        if crate::aggregate::needed(&bound) {
            let (rewritten, output, plan) =
                crate::aggregate::plan(&bound, Some(&schema), context, &[])?;
            let SetExpr::Select(select) = bound.body.as_ref() else {
                unreachable!()
            };
            return crate::query::json_result_metadata(
                query,
                Some(&schema),
                crate::query::select_rows_with(
                    &rewritten,
                    Some(output),
                    context,
                    &session.cancel,
                    prepare,
                    false,
                    charge_result,
                    sink,
                    |_, _, emit, precheck| {
                        let rows = plan.execute_with(
                            |source| {
                                generated
                                    .as_ref()
                                    .unwrap()
                                    .for_each(&session.cancel, source)
                            },
                            Some(&schema),
                            select.selection.as_ref(),
                            context,
                            &session.cancel,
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
        return crate::query::json_result_metadata(
            query,
            Some(&schema),
            crate::query::select_rows_with(
                &bound,
                Some(schema.clone()),
                context,
                &session.cancel,
                prepare,
                false,
                charge_result,
                sink,
                |_, materialize, emit, precheck| {
                    let generated = generated.as_ref().unwrap();
                    if materialize {
                        let rows = generated.rows(&session.cancel)?;
                        precheck(&rows)?;
                        for row in rows {
                            if !emit(row)? {
                                break;
                            }
                        }
                        Ok(())
                    } else {
                        generated.for_each(&session.cancel, emit)
                    }
                },
            ),
        );
    }

    if crate::sql::is_multi(query) {
        authorize_inner_sources(session, query, view, context, view_definition)?;
        let execute_derived =
            |inner: &Query,
             prepare: bool,
             depth: usize,
             sink: Option<&mut crate::query::RowSink<'_>>| {
                execute(
                    session,
                    inner,
                    view,
                    EvalContext {
                        exists_only: false,
                        outer: None,
                        scope_columns: None,
                        join_reorder_forbidden: context.join_reorder_forbidden
                            || crate::aggregate::needed(query)
                            || query.limit.is_some()
                            || query.offset.is_some()
                            || query.fetch.is_some()
                            || !query.limit_by.is_empty(),
                        ..context
                    },
                    prepare,
                    charge_result,
                    sink,
                    depth,
                )
            };
        let execute_system = |name: &str| {
            virtual_system_rows(view, name, &session.engine.sequences, &session.cancel)
        };
        return crate::join::select(
            query,
            view,
            context,
            &session.cancel,
            prepare,
            depth,
            Some(&execute_derived),
            &execute_system,
            sink,
        );
    }
    if view_definition {
        return context
            .subqueries
            .expect("view execution context")
            .select_view_leaf(query, context, prepare, charge_result, sink);
    }
    let command = crate::sql::Command::Select(query.clone(), 0);
    if let Some((name, _)) = crate::table_privileges::target(&command, &session.database)? {
        view.check_system_table_visibility(&name)?;
    }
    if let Some(principal) = &session.principal {
        roles::authorize(
            view,
            principal,
            &command,
            &session.database,
            session.secondary_roles,
            &session.cancel,
        )?;
    }
    view_query::select_stream(
        session,
        query,
        view,
        &session.engine.sequences,
        context,
        &session.cancel,
        prepare,
        charge_result,
        sink,
        session.principal.as_ref(),
        session.secondary_roles,
    )
}

#[cfg(test)]
mod derived_reuse_tests {
    use super::*;

    fn opened(name: &str) -> std::path::PathBuf {
        let base =
            std::env::temp_dir().join(format!("mors-derived-reuse-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).unwrap();
        base
    }

    fn sql(session: &mut Session, statement: &str) -> Reply {
        session.execute(statement, &[], false).unwrap()
    }

    fn ints(reply: &Reply) -> Vec<Vec<i64>> {
        let mut rows: Vec<Vec<i64>> = reply
            .rows
            .iter()
            .map(|row| {
                row.iter()
                    .map(|cell| match cell {
                        crate::types::Cell::Int(value) => *value,
                        other => panic!("unexpected cell {other:?}"),
                    })
                    .collect()
            })
            .collect();
        rows.sort();
        rows
    }

    fn hits() -> usize {
        DERIVED_MEMO_HITS.with(|count| count.get())
    }

    fn reset_hits() {
        DERIVED_MEMO_HITS.with(|count| count.set(0));
    }

    fn seeded(name: &str) -> (std::path::PathBuf, std::sync::Arc<Engine>, Session) {
        let path = opened(name);
        let engine = Engine::open(&path).unwrap();
        let mut session = engine.session();
        sql(&mut session, "CREATE TABLE d(k INT, v INT)");
        sql(
            &mut session,
            "INSERT INTO d VALUES(1,10),(1,11),(2,20),(3,30)",
        );
        (path, engine, session)
    }

    fn finished(path: std::path::PathBuf, session: Session, engine: std::sync::Arc<Engine>) {
        drop(session);
        drop(engine);
        std::fs::remove_dir_all(path).unwrap();
    }

    #[test]
    fn replay_preserves_quoted_variable_like_columns() {
        let (path, engine, mut session) = seeded("quoted-vars");
        sql(&mut session, "CREATE TABLE t(k INT PRIMARY KEY)");
        sql(&mut session, "INSERT INTO t VALUES (7)");
        sql(&mut session, "SET @memo_v = 100");
        for name in ["@memo_v", "@@memo_v"] {
            reset_hits();
            let statement = format!(
                "WITH c AS (SELECT k AS `{name}` FROM t) SELECT `{name}` AS n FROM c UNION ALL SELECT `{name}` AS n FROM c LIMIT 20"
            );
            assert_eq!(ints(&sql(&mut session, &statement)), vec![vec![7], vec![7]]);
            assert!(hits() > 0);
        }
        finished(path, session, engine);
    }

    #[test]
    fn optional_derived_cache_yields_to_required_subquery() {
        let (path, engine, mut session) = seeded("budget");
        sql(&mut session, "CREATE TABLE wide(k INT, pad TEXT)");
        sql(
            &mut session,
            "INSERT INTO wide SELECT result, REPEAT('x',30000) FROM generate_series(1,90) g",
        );
        let reply = sql(
            &mut session,
            "SELECT SUM(k) FROM (SELECT k,pad FROM wide) d UNION ALL SELECT OCTET_LENGTH((SELECT REPLACE(REPEAT('a',30000),'a',REPEAT('b',60))))",
        );
        assert_eq!(ints(&reply), vec![vec![4095], vec![1800000]]);
        finished(path, session, engine);
    }

    #[test]
    fn shared_cte_body_replays_for_second_reference() {
        let (path, engine, mut session) = seeded("join");
        reset_hits();
        let reply = sql(
            &mut session,
            "WITH t AS (SELECT k, sum(v) s FROM d GROUP BY k) \
             SELECT a.k, a.s, b.s FROM t a JOIN t b ON a.k=b.k",
        );
        assert_eq!(
            ints(&reply),
            vec![vec![1, 21, 21], vec![2, 20, 20], vec![3, 30, 30]]
        );
        assert!(hits() >= 1, "CTE references in one statement must share");
        finished(path, session, engine);
    }

    #[test]
    fn distinct_derived_bodies_share_nothing() {
        let (path, engine, mut session) = seeded("distinct");
        reset_hits();
        let reply = sql(
            &mut session,
            "SELECT a.k, b.k FROM (SELECT k FROM d WHERE k=1) a \
             JOIN (SELECT k FROM d WHERE k=2) b ON a.k < b.k",
        );
        assert_eq!(ints(&reply), vec![vec![1, 2], vec![1, 2]]);
        assert_eq!(hits(), 0);
        finished(path, session, engine);
    }

    #[test]
    fn cte_body_shared_between_join_and_scalar_predicate() {
        // Predicate pre-evaluation resolves the scalar reference before the
        // join streams, so the scalar side registers the body first and the
        // FROM position replays it: one execution instead of two scans.
        let (path, engine, mut session) = seeded("q15-like");
        reset_hits();
        let reply = sql(
            &mut session,
            "WITH t AS (SELECT k, sum(v) s FROM d GROUP BY k) \
             SELECT a.k FROM d b JOIN t a ON a.k=b.k \
             WHERE a.s = (SELECT max(s) FROM t)",
        );
        assert_eq!(ints(&reply), vec![vec![3]]);
        assert!(
            hits() >= 1,
            "the scalar predicate must replay the join body"
        );
        finished(path, session, engine);
    }

    #[test]
    fn q15_decimal_cte_materializes_once() {
        let (path, engine, mut session) = seeded("q15-decimal");
        sql(&mut session, "CREATE TABLE supplier(s_suppkey INT)");
        sql(&mut session, "INSERT INTO supplier VALUES (1),(2)");
        sql(
            &mut session,
            "CREATE TABLE lineitem(suppkey INT, price DECIMAL(12,2))",
        );
        sql(
            &mut session,
            "INSERT INTO lineitem VALUES (1,10.00),(1,5.00),(2,12.00)",
        );
        DERIVED_EXECUTIONS.with(|executions| *executions.borrow_mut() = Some(Vec::new()));
        let reply = sql(
            &mut session,
            "WITH revenue0 AS (SELECT suppkey, SUM(price) total_revenue FROM lineitem GROUP BY suppkey) SELECT s_suppkey FROM supplier, revenue0 WHERE s_suppkey=suppkey AND total_revenue = (SELECT max(total_revenue) FROM revenue0) ORDER BY s_suppkey",
        );
        assert_eq!(ints(&reply), vec![vec![1]]);
        let bodies = DERIVED_EXECUTIONS.with(|executions| {
            executions
                .borrow_mut()
                .take()
                .unwrap()
                .into_iter()
                .filter(|(query, _)| query.starts_with("SELECT suppkey, SUM(price)"))
                .collect::<Vec<_>>()
        });
        assert_eq!(bodies.len(), 1, "{bodies:?}");
        finished(path, session, engine);
    }

    #[test]
    fn correlated_scalar_reference_stays_correct() {
        let (path, engine, mut session) = seeded("correlated");
        let reply = sql(
            &mut session,
            "SELECT o.k, (SELECT count(*) FROM (SELECT k FROM d) c WHERE c.k = o.k) FROM d o",
        );
        assert_eq!(
            ints(&reply),
            vec![vec![1, 2], vec![1, 2], vec![2, 1], vec![3, 1]]
        );
        finished(path, session, engine);
    }

    #[test]
    fn insert_select_shares_derived_body_within_statement() {
        let (path, engine, mut session) = seeded("insert-select");
        sql(&mut session, "CREATE TABLE out(k1 INT, k2 INT)");
        reset_hits();
        sql(
            &mut session,
            "INSERT INTO out SELECT a.k, b.k FROM (SELECT k FROM d) a \
             JOIN (SELECT k FROM d) b ON a.k=b.k",
        );
        assert!(
            hits() >= 1,
            "derived references inside INSERT SELECT must share"
        );
        let reply = sql(&mut session, "SELECT k1, k2 FROM out");
        assert_eq!(
            ints(&reply),
            vec![
                vec![1, 1],
                vec![1, 1],
                vec![1, 1],
                vec![1, 1],
                vec![2, 2],
                vec![3, 3]
            ]
        );
        finished(path, session, engine);
    }

    #[test]
    fn ordered_limited_body_replay_keeps_rows() {
        let (path, engine, mut session) = seeded("ordered");
        reset_hits();
        let reply = sql(
            &mut session,
            "WITH top AS (SELECT k, v FROM d ORDER BY v DESC LIMIT 2) \
             SELECT a.v FROM top a JOIN top b ON a.k=b.k",
        );
        assert_eq!(ints(&reply), vec![vec![20], vec![30]]);
        assert!(hits() >= 1);
        finished(path, session, engine);
    }
}
