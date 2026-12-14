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
        sink: &mut crate::query::RowSink<'_>,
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
    let (_, output) = select(session, query, view, context, true).ok()?;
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

// Both operands have already been aligned to the same SQL types. Count
// right-hand occurrences for INTERSECT ALL. The outer SELECT applies DISTINCT
// for the other forms after membership filtering, before ordering and LIMIT.
fn filter_set_rows(
    left: Vec<crate::types::Row>,
    right: Vec<crate::types::Row>,
    op: SetOperator,
    all: bool,
    cancel: &AtomicBool,
) -> Result<Vec<crate::types::Row>> {
    let key = |row: &[Cell]| {
        row.iter()
            .map(crate::keys::equality_key)
            .collect::<Result<Vec<_>>>()
    };
    let mut counts = BTreeMap::new();
    let mut remaining = crate::sort::distinct_memory_limit();
    for row in right {
        check_cancel(cancel)?;
        let count = counts.entry(key(&row)?).or_insert(0usize);
        if *count == 0 {
            let bytes = row.iter().fold(128usize, |sum, v| {
                sum.saturating_add(128)
                    .saturating_add(crate::aggregate::payload(v))
            });
            remaining = remaining
                .checked_sub(bytes)
                .ok_or_else(|| Error::resource("set operation exceeds DISTINCT key budget"))?;
        }
        *count += 1;
    }
    let mut kept = Vec::new();
    for row in left {
        check_cancel(cancel)?;
        let found = counts.get_mut(&key(&row)?).is_some_and(|count| {
            if *count == 0 {
                return false;
            }
            if all {
                *count -= 1;
            }
            true
        });
        if found == (op == SetOperator::Intersect) {
            kept.push(row);
        }
    }
    Ok(kept)
}

fn union_column_expressions(body: &SetExpr, width: usize) -> Vec<Option<&Expr>> {
    let select = match body {
        SetExpr::Select(select) => select,
        SetExpr::Query(query) => {
            return union_column_expressions(query.body.as_ref(), width);
        }
        SetExpr::SetOperation { left, right, .. } => {
            let left = union_column_expressions(left, width);
            let right = union_column_expressions(right, width);
            return left
                .into_iter()
                .zip(right)
                .map(|(left, right)| {
                    let left_null = left.is_some_and(crate::conditional::null_literal);
                    let right_null = right.is_some_and(crate::conditional::null_literal);
                    // The children have already been typed. Only an all-NULL
                    // column remains untyped. No other single expression
                    // represents every row of a nested set.
                    if left_null && right_null { left } else { None }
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

// The scalar evaluator returns DOUBLE for fractional literals. Recover the
// exact value from a direct projection before selecting the set's common type.
fn union_literals(
    schema: &mut Schema,
    rows: &mut [crate::types::Row],
    expressions: &[Option<&Expr>],
    cancel: &AtomicBool,
) -> Result<()> {
    for (index, (field, expr)) in schema.fields.iter_mut().zip(expressions).enumerate() {
        let Some(expr) = expr else { continue };
        if field.kind != Kind::Float {
            continue;
        }
        if let Some(kind) = crate::decimal::arithmetic_literal(expr)? {
            let value = crate::decimal::arithmetic_literal_value(expr)?.unwrap();
            field.kind = kind;
            field.float_display = None;
            for row in rows.iter_mut() {
                check_cancel(cancel)?;
                *row.get_mut(index).ok_or_else(|| {
                    crate::types::bad("UNION branch row has a different number of columns")
                })? = value.clone();
            }
        }
    }
    Ok(())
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
                // MO coalesce aligns approximate and decimal operands to DOUBLE.
                return Ok(Kind::Float);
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
    let target = crate::conditional::validate_function(
        "coalesce",
        &[
            left_expr.unwrap_or(&fallback),
            right_expr.unwrap_or(&fallback),
        ],
        &[left.clone(), right.clone()],
        crate::bind::validate_comparison_operands,
    )?;
    // buildUnion resets implicit DATETIME casts to scale 0, but a direct
    // match of DATETIME operands keeps the first operand's scale.
    if matches!(target, Kind::DateTime(_)) && !kinds.iter().all(|k| matches!(k, Kind::DateTime(_)))
    {
        return Ok(Kind::DateTime(0));
    }
    Ok(target)
}

fn calendar_kind(kind: &Kind) -> bool {
    matches!(kind, Kind::Date | Kind::DateTime(_) | Kind::Timestamp(_))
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
        if field.kind.is_number() && *target == Kind::Bool {
            continue;
        }
        if calendar_kind(&field.kind) && matches!(target, Kind::DateTime(_) | Kind::Timestamp(_)) {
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
                    if *target == Kind::Bool {
                        return crate::conditional::coerce_bool(value);
                    }
                    if let Kind::DateTime(scale) = target {
                        // Calendar casts truncate, while ordinary assignments round.
                        let mut local = match value {
                            Cell::Timestamp(utc) => {
                                crate::timestamp::display(&utc, context.time_zone)?
                            }
                            Cell::DateTime(local) => local,
                            other => return crate::datetime::cast(other, *scale),
                        };
                        if *scale < 6 {
                            local.truncate(if *scale == 0 { 19 } else { 20 + *scale });
                        }
                        return crate::datetime::cast(Cell::Text(local), 6);
                    }
                    if let Kind::Timestamp(scale) = target {
                        return crate::timestamp::cast(value, *scale, context.time_zone);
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
    execute_inner(
        session,
        query,
        view,
        context,
        prepare,
        charge_result,
        sink,
        depth,
    )
}

#[allow(clippy::too_many_arguments)]
fn execute_inner(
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
    let memo = if !prepare && depth >= 1 && context.outer.is_none() && context.lock_trace.is_none()
    {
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
        return run_uncached(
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
        let mut sink = sink;
        for row in rows.iter() {
            check_cancel(&session.cancel)?;
            if let Some(sink) = sink.as_deref_mut() {
                if !sink(row.clone())? {
                    break;
                }
            } else {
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
        let (reply, schema) = run_uncached(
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
        subqueries
            .remember_derived(
                query,
                context.join_reorder_forbidden,
                std::rc::Rc::new(reply.rows.clone()),
                &schema,
            )
            .ok();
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
            let row_bytes = crate::join::row_size(&row);
            bytes = bytes.saturating_add(row_bytes);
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
    let result = run_uncached(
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
        subqueries
            .remember_derived(
                query,
                context.join_reorder_forbidden,
                std::rc::Rc::new(std::mem::take(&mut recorded)),
                schema,
            )
            .ok();
    }
    result
}

#[allow(clippy::too_many_arguments)]
fn run_uncached(
    session: &Session,
    query: &Query,
    view: &View<'_>,
    context: EvalContext<'_>,
    prepare: bool,
    charge_result: bool,
    sink: Option<&mut crate::query::RowSink<'_>>,
    depth: usize,
) -> Result<(Reply, Schema)> {
    execute_uncached(
        session,
        query,
        view,
        context,
        prepare,
        charge_result,
        sink,
        depth,
    )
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
        op,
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
        let (mut left, mut schema) = execute(
            session,
            &left_query,
            view,
            branch_context,
            prepare,
            charge_result,
            None,
            depth,
        )?;
        let (mut right, mut right_schema) = execute(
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
        union_literals(
            &mut schema,
            &mut left.rows,
            &left_expressions,
            context.cancel,
        )?;
        union_literals(
            &mut right_schema,
            &mut right.rows,
            &right_expressions,
            context.cancel,
        )?;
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
        let rows = match op {
            SetOperator::Union => left_rows
                .into_iter()
                .chain(right_rows)
                .map(|row| (String::new(), row))
                .collect::<Vec<_>>(),
            SetOperator::Intersect | SetOperator::Except => {
                for field in &schema.fields {
                    crate::aggregate::scalar_key(&field.kind)?;
                }
                filter_set_rows(
                    left_rows,
                    right_rows,
                    *op,
                    *set_quantifier == SetQuantifier::All,
                    &session.cancel,
                )?
                .into_iter()
                .map(|row| (String::new(), row))
                .collect()
            }
        };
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
                                    return {
                                        let __rows = rows;
                                        (precheck)(&__rows)?;
                                        for row in __rows {
                                            if !(emit)(row)? {
                                                return Ok(());
                                            }
                                        }
                                        Ok(())
                                    };
                                }
                                Err(error) if error.code == 1037 && !error.no_batch_retry => {
                                    #[cfg(test)]
                                    crate::join::BATCH_DERIVED_FALLBACK_TRACE
                                        .with(|trace| trace.set(trace.get() + 1));
                                }
                                Err(error) => {
                                    return Err(error);
                                }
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
                        );
                        let rows = rows?;
                        {
                            let __rows = rows;
                            (precheck)(&__rows)?;
                            for row in __rows {
                                if !(emit)(row)? {
                                    return Ok(());
                                }
                            }
                            Ok(())
                        }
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
                            .map(|row| {
                                crate::row_identity::take_key(row, context.lock_trace.is_some())
                            })
                            .collect::<Result<Vec<_>>>()?;
                        precheck(&rows)?;
                        for row in rows {
                            if !emit(row)? {
                                break;
                            }
                        }
                        return Ok(());
                    }
                    let mut inner_sink = |row| {
                        emit(crate::row_identity::take_key(
                            row,
                            context.lock_trace.is_some(),
                        )?)
                    };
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

    #[test]
    fn set_membership_charges_only_distinct_keys_and_honors_cancellation() {
        let cancel = AtomicBool::new(false);
        let one = vec![Cell::Int(1)];
        let two = vec![Cell::Int(2)];
        crate::sort::TEST_DISTINCT_MEMORY.with(|v| v.set(256));
        let keep = filter_set_rows(
            vec![one.clone()],
            vec![one.clone(), one.clone()],
            SetOperator::Intersect,
            true,
            &cancel,
        );
        let fail = filter_set_rows(
            vec![],
            vec![one.clone(), two],
            SetOperator::Except,
            false,
            &cancel,
        );
        crate::sort::TEST_DISTINCT_MEMORY.with(|v| v.set(0));
        assert_eq!(keep.unwrap(), vec![one.clone()]);
        assert_eq!(fail.unwrap_err().code, 1037);
        cancel.store(true, Ordering::Release);
        for (left, right) in [(vec![one.clone()], vec![]), (vec![], vec![one])] {
            assert_eq!(
                filter_set_rows(left, right, SetOperator::Except, false, &cancel)
                    .unwrap_err()
                    .code,
                1317
            );
        }
    }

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

    #[test]
    fn w4_p1f3_stored_view_coordinate_collision() {
        let (path, engine, mut admin) = seeded("view-coordinates");
        sql(&mut admin, "CREATE TABLE view_base(k INT)");
        sql(&mut admin, "INSERT INTO view_base VALUES (1)");
        sql(&mut admin, "SET view_security_type = 'INVOKER'");
        let view_sql = "SELECT z.k AS padding_name_more FROM (SELECT x.k FROM (SELECT k FROM view_base) AS x) AS z";
        sql(&mut admin, &format!("CREATE VIEW vw AS {view_sql}"));
        for statement in [
            "CREATE ROLE view_reader",
            "CREATE USER view_user IDENTIFIED BY 'synthetic' DEFAULT ROLE view_reader",
            "GRANT SELECT ON TABLE default.d TO view_reader",
            "GRANT SELECT ON VIEW default.vw TO view_reader",
            "GRANT SELECT ON TABLE default.view_base TO view_reader",
        ] {
            sql(&mut admin, statement);
        }
        let identity = engine
            .internal_account_user("sys", "view_user", None)
            .unwrap()
            .unwrap()
            .session;
        let mut reader = engine.session_for_user(identity).unwrap();
        let prefix = "WITH a AS (SELECT k FROM d) SELECT (";
        let offset = view_sql.find("SELECT x.k").unwrap();
        let query = format!(
            "{prefix}{}SELECT MAX(k) FROM a) FROM vw",
            " ".repeat(offset - prefix.len())
        );
        assert_eq!(query.find("SELECT MAX(k) FROM a"), Some(offset));
        assert_eq!(ints(&sql(&mut admin, &query)), vec![vec![3]]);
        assert_eq!(ints(&sql(&mut reader, &query)), vec![vec![3]]);
        sql(
            &mut admin,
            "REVOKE SELECT ON TABLE default.view_base FROM view_reader",
        );
        let error = reader.execute(&query, &[], false).unwrap_err();
        assert_eq!(error.code, 20101);
        drop(reader);
        finished(path, admin, engine);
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
        let _legacy = crate::execute::route::with_legacy_mode();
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
    fn w4_p1f3_legacy_same_and_distinct_declarations() {
        let (path, engine, mut session) = seeded("f3-identities");
        for sql_text in [
            "WITH a AS (SELECT k, SUM(v) s FROM d GROUP BY k) SELECT x.k,x.s,y.s FROM a x JOIN a y ON x.k=y.k",
            "WITH a AS (SELECT k, SUM(v) s FROM d GROUP BY k), b AS (SELECT k, SUM(v) s FROM d GROUP BY k) SELECT x.k,x.s,y.s FROM a x JOIN b y ON x.k=y.k",
        ] {
            let expected = sql(&mut session, sql_text);
            let actual = sql(&mut session, sql_text);
            assert_eq!(actual.rows, expected.rows);
            assert_eq!(
                serde_json::to_value(&actual.columns).unwrap(),
                serde_json::to_value(&expected.columns).unwrap()
            );
        }
        finished(path, session, engine);
    }

    #[test]
    fn w4_p1f3_legacy_scalar_join_and_prepare() {
        let (path, engine, mut session) = seeded("f3-scalar");
        let query = "WITH t AS (SELECT k, SUM(v) s FROM d GROUP BY k) SELECT a.k FROM d b JOIN t a ON a.k=b.k WHERE a.s=(SELECT MAX(s) FROM t)";
        let expected = sql(&mut session, query);
        session.execute(query, &[], true).unwrap();
        let actual = sql(&mut session, query);
        assert_eq!(actual.rows, expected.rows);
        finished(path, session, engine);
    }

    #[test]
    fn w4_p1f3_legacy_variable_payload_delivery() {
        let (path, engine, mut session) = seeded("f3-variable-payload");
        sql(&mut session, "CREATE TABLE variable_input(k INT, v TEXT)");
        sql(
            &mut session,
            "INSERT INTO variable_input VALUES (1,'x'),(2,'abcdefgh')",
        );
        let query = "WITH a AS (SELECT k,v FROM variable_input) SELECT x.v FROM a x JOIN a y ON x.k=y.k ORDER BY x.k";
        let expected = sql(&mut session, query);
        assert_eq!(sql(&mut session, query).rows, expected.rows);
        finished(path, session, engine);
    }

    #[test]
    fn w4_p1f3_legacy_empty_is_installed_and_replayed() {
        let (path, engine, mut session) = seeded("f3-empty");
        let query =
            "WITH a AS (SELECT k FROM d WHERE k < 0) SELECT x.k FROM a x JOIN a y ON x.k=y.k";
        let expected = sql(&mut session, query);
        let actual = sql(&mut session, query);
        assert_eq!(actual.rows, expected.rows);
        assert!(actual.rows.is_empty());
        finished(path, session, engine);
    }

    #[test]
    fn w4_p1f3_legacy_limit_preserves_early_stop() {
        let (path, engine, mut session) = seeded("f3-stop");
        let query = "WITH a AS (SELECT k FROM d) SELECT k FROM a LIMIT 1";
        let expected = sql(&mut session, query);
        let actual = sql(&mut session, query);
        assert_eq!(actual.rows, expected.rows);
        finished(path, session, engine);
    }

    #[test]
    fn w4_p1f3_ordered_memo_direction_on_sql() {
        let (path, engine, mut session) = seeded("f3-order");
        for (branches, ordered_first) in [
            (
                "SELECT SUM(CAST(k AS DOUBLE)) FROM t UNION ALL SELECT CAST(k AS DOUBLE) FROM t",
                true,
            ),
            (
                "SELECT CAST(k AS DOUBLE) FROM t UNION ALL SELECT SUM(CAST(k AS DOUBLE)) FROM t",
                false,
            ),
        ] {
            DERIVED_LOOKUPS.with(|trace| *trace.borrow_mut() = Some(Vec::new()));
            sql(
                &mut session,
                &format!("WITH t AS (SELECT k FROM d) {branches}"),
            );
            let lookups = DERIVED_LOOKUPS.with(|trace| trace.borrow_mut().take().unwrap());
            let body = lookups
                .iter()
                .filter(|(query, _, _, _)| query.starts_with("SELECT k FROM d"))
                .collect::<Vec<_>>();
            assert!(
                body.iter()
                    .any(|(_, ordered, hit, _)| *ordered == ordered_first && !hit),
                "{lookups:?}"
            );
            if ordered_first {
                assert!(
                    body.iter().any(|(_, ordered, hit, _)| !ordered && *hit),
                    "{lookups:?}"
                );
            } else {
                assert!(
                    body.iter()
                        .any(|(_, ordered, hit, unconstrained)| *ordered && !hit && *unconstrained),
                    "{lookups:?}"
                );
            }
        }
        finished(path, session, engine);
    }

    #[test]
    fn w4_p1f3_remap_and_historical_authorization_unchanged() {
        use crate::engine::TransactionIsolation;

        let path = opened("remap-history");
        let engine = Engine::open_service(&path, TransactionIsolation::Snapshot, true).unwrap();
        let mut admin = engine.session();
        for statement in [
            "CREATE TABLE hist(id INT PRIMARY KEY)",
            "CREATE TABLE live_a(id INT PRIMARY KEY)",
            "CREATE TABLE live_b(id INT PRIMARY KEY)",
            "INSERT INTO hist VALUES (1)",
            "INSERT INTO live_a VALUES (2)",
            "INSERT INTO live_b VALUES (3)",
            "CREATE SNAPSHOT saved FOR TABLE default hist",
            "CREATE ROLE f3_reader",
            "ALTER ROLE f3_reader ADD RULE \"SELECT id FROM default.live_b\" ON TABLE default.live_a",
            "CREATE USER f3_user IDENTIFIED BY 'synthetic' DEFAULT ROLE f3_reader",
            "GRANT SELECT ON TABLE default.hist TO f3_reader",
            "GRANT SELECT ON TABLE default.live_a TO f3_reader",
            "GRANT SELECT ON TABLE default.live_b TO f3_reader",
        ] {
            sql(&mut admin, statement);
        }
        let identity = engine
            .internal_account_user("sys", "f3_user", None)
            .unwrap()
            .unwrap()
            .session;
        let mut reader = engine.session_for_user(identity).unwrap();
        sql(&mut reader, "SET enable_remap_hint=1");
        for (statement, expected) in [
            ("WITH a AS (SELECT id FROM live_a) SELECT id FROM a", 3),
            (
                "WITH h AS (SELECT id FROM hist {snapshot='saved'}) SELECT id FROM h",
                1,
            ),
            (
                "WITH unused AS (SELECT id FROM live_a) SELECT id FROM hist {snapshot='saved'}",
                1,
            ),
        ] {
            assert_eq!(ints(&sql(&mut reader, statement)), vec![vec![expected]]);
        }
        sql(&mut reader, "SET enable_remap_hint=0");
        assert_eq!(
            ints(&sql(
                &mut reader,
                "WITH h AS (SELECT id FROM hist {snapshot='saved'}) SELECT id FROM h"
            )),
            vec![vec![1]]
        );
        sql(&mut reader, "SET enable_remap_hint=1");
        sql(
            &mut admin,
            "REVOKE SELECT ON TABLE default.live_b FROM f3_reader",
        );
        for statement in [
            "WITH a AS (SELECT id FROM live_a) SELECT id FROM a",
            "WITH unused AS (SELECT id FROM live_a) SELECT id FROM hist {snapshot='saved'}",
            "WITH unused AS (SELECT id FROM live_a) SELECT missing FROM hist {snapshot='saved'}",
        ] {
            let before = reader.execute(statement, &[], false).unwrap_err();
            let after = reader.execute(statement, &[], false).unwrap_err();
            assert_eq!((before.code, &before.message), (after.code, &after.message));
            assert_eq!(
                after.code, 20101,
                "declaration authorization must precede the root error"
            );
        }
        drop(reader);
        drop(admin);
        drop(engine);
        std::fs::remove_dir_all(path).unwrap();
    }

    #[test]
    fn w4_p1f3_budget_pressure_evicts_real_cte_memo() {
        let (path, engine, mut session) = seeded("f3-eviction");
        sql(&mut session, "CREATE TABLE wide(k INT, pad TEXT)");
        sql(
            &mut session,
            "INSERT INTO wide SELECT result, REPEAT('x',30000) FROM generate_series(1,90) g",
        );
        let query = "WITH a AS (SELECT k,pad FROM wide) SELECT (SELECT SUM(k) FROM a), OCTET_LENGTH((SELECT REPLACE(REPEAT('a',30000),'a',REPEAT('b',60)))), (SELECT SUM(k+0) FROM a)";
        let expected = sql(&mut session, query);
        let actual = sql(&mut session, query);
        assert_eq!(actual.rows, expected.rows);
        let rebuild = "WITH a AS (SELECT k,pad FROM wide), b AS (SELECT k,pad FROM wide WHERE k<=60) SELECT (SELECT SUM(k) FROM a), (SELECT SUM(k) FROM b), (SELECT SUM(k+0) FROM a)";
        let expected = sql(&mut session, rebuild);
        let actual = sql(&mut session, rebuild);
        assert_eq!(actual.rows, expected.rows);
        finished(path, session, engine);
    }

    #[test]
    fn w4_p1f3_real_sql_rejects_recording_capacity_without_changing_result() {
        let (path, engine, mut session) = seeded("f3-entry-limit");
        sql(&mut session, "CREATE TABLE wide(k INT, pad TEXT)");
        sql(
            &mut session,
            "INSERT INTO wide SELECT result, REPEAT('x',30000) FROM generate_series(1,150) g",
        );
        let query = "WITH a AS (SELECT k,pad FROM wide) SELECT (SELECT SUM(k) FROM a)";
        let expected = sql(&mut session, query);
        let actual = sql(&mut session, query);
        assert_eq!(actual.rows, expected.rows);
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
        let _legacy = crate::execute::route::with_legacy_mode();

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
        let _legacy = crate::execute::route::with_legacy_mode();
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
        let _legacy = crate::execute::route::with_legacy_mode();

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
