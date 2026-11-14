use crate::bind::validate_expr_in;
use crate::context::EvalContext;
use crate::expr::{compare, eval, truth};
use crate::schema::table_name;
use crate::sql::relation;
use crate::storage::View;
use crate::string_functions::label as string_function_label;
use crate::types::*;
use sqlparser::ast::*;
use std::{cmp::Ordering, collections::BTreeSet, ops::ControlFlow, sync::atomic::AtomicBool};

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
        && view.virtual_system_table(name)?.is_some()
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
    let input = || {
        if let Some(name) = &name {
            match virtual_rows(name)? {
                Some(rows) => Ok(rows),
                None => view.rows(
                    name,
                    cancel,
                    crate::expr::primary_key(
                        select.selection.as_ref(),
                        schema.as_ref().unwrap(),
                        context,
                    ),
                ),
            }
        } else {
            Ok(vec![(String::new(), vec![])])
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
            select_rows(&rewritten, Some(output), context, cancel, prepare, || {
                plan.execute(
                    input()?,
                    schema.as_ref(),
                    select.selection.as_ref(),
                    context,
                    cancel,
                )
            }),
        );
    }
    json_result_metadata(
        query,
        schema.as_ref(),
        select_rows(query, schema.clone(), context, cancel, prepare, input),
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
            (Kind::Decimal(38, 0), false) => column.length = Some(32),
            _ => {}
        }
    }
    Ok((reply, output))
}

pub(crate) fn select_rows<F>(
    query: &Query,
    schema: Option<Schema>,
    context: EvalContext<'_>,
    cancel: &AtomicBool,
    prepare: bool,
    input: F,
) -> Result<(Reply, Schema)>
where
    F: FnOnce() -> Result<Vec<(String, Row)>>,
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
                    .ok_or_else(|| bad("wildcard requires a table"))?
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
                        default: None,
                        comment: String::new(),
                    });
                }
            }
            SelectItem::UnnamedExpr(e) | SelectItem::ExprWithAlias { expr: e, .. } => {
                let kind = validate_expr_in(e, schema.as_ref(), context)?;
                // IN-list's execution binder retains its historical integer
                // representation, also used by durable view schemas. A direct
                // query projection exposes its logical BOOL result, like IN
                // subqueries, without changing stored SQL or catalog types.
                let kind = if matches!(crate::bind::unparenthesized(e), Expr::InList { .. }) {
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
                let float_display = match heading {
                    Expr::Identifier(name) => schema.as_ref().and_then(|schema| {
                        let index = crate::schema::field_index(schema, &name.value).ok()?;
                        schema.fields[index].float_display
                    }),
                    _ => None,
                };
                let field = Field {
                    name: name.clone(),
                    kind: kind.clone(),
                    nullable: true,
                    auto_increment: false,
                    float_display,
                    sequence_slot: None,
                    default: None,
                    comment: String::new(),
                };
                let mut column = field.result_column(name);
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
    let limit = if let Some(e) = &query.limit {
        // LIMIT is evaluated during preparation, so it must not execute a
        // predicate subquery before the prepared statement runs.
        let limit_context = EvalContext {
            subqueries: None,
            ..context
        };
        match eval(e, None, &[], limit_context)? {
            Cell::Int(n) if n >= 0 => usize::try_from(n).map_err(|_| bad("LIMIT out of range"))?,
            _ => return Err(bad("LIMIT must be a nonnegative integer")),
        }
    } else {
        usize::MAX
    };
    let output = Schema {
        fields,
        primary: None,
        indexes: vec![],
        sequence: None,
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
    let input = input()?;
    let mut rows = Vec::new();
    let mut bytes = 0;
    let mut seen = BTreeSet::new();
    let mut distinct_bytes = 0usize;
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
    if output_needed && select.selection.is_none() && query.limit.is_none() {
        validate_split_count_columns(&expressions, schema.as_ref(), &input, cancel)?;
    }
    for (_, input) in input {
        check_cancel(cancel)?;
        if let Some(selection) = &select.selection
            && truth(eval(selection, schema.as_ref(), &input, context)?)? != Some(true)
        {
            continue;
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
                continue;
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
        bytes += serde_json::to_vec(&row).map_err(storage)?.len()
            + serde_json::to_vec(&keys).map_err(storage)?.len();
        if bytes > MAX_RESULT {
            return Err(Error::resource(
                "result/sort exceeds 4 MiB; reduce projection or data",
            ));
        }
        rows.push((row, keys));
        if orders.is_empty() && rows.len() >= limit {
            break;
        }
    }
    let mut comparison_error = None;
    rows.sort_by(|a, b| {
        for (i, (_, ascending)) in orders.iter().enumerate() {
            match compare(&a.1[i], &b.1[i]) {
                Ok(cmp) if !cmp.is_eq() => return if *ascending { cmp } else { cmp.reverse() },
                Err(e) => {
                    comparison_error = Some(e);
                    return Ordering::Equal;
                }
                _ => {}
            }
        }
        Ordering::Equal
    });
    if let Some(error) = comparison_error {
        return Err(error);
    }
    rows.truncate(limit);
    Ok((
        Reply {
            columns,
            rows: rows.into_iter().map(|(row, _)| row).collect(),
            ..Default::default()
        },
        output,
    ))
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
