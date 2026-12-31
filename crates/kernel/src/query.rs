//! Query result metadata, EXPLAIN display and shared scan helpers.
use crate::bind::validate_expr_in;
use crate::context::EvalContext;
use crate::keys::ComparisonOp;
use crate::schema::table_name;
use crate::storage::View;
use crate::types::*;
use sqlparser::ast::*;
use std::ops::ControlFlow;

pub(crate) fn has_json_expression(ast: &impl Visit) -> bool {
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
    ast.visit(&mut Find).is_break()
}

pub(crate) fn projection_column(
    field: &Field,
    expression: Option<&Expr>,
    apply_json_widths: bool,
) -> Column {
    let mut column = field.result_column(field.name.clone());
    if let Some(e) = expression {
        let heading = crate::bind::unparenthesized(e);
        if let Expr::Value(Value::SingleQuotedString(value) | Value::DoubleQuotedString(value)) =
            heading
        {
            let width = value.chars().count();
            if width > 0 {
                column.length = Some(width);
            }
        }
        let boolean_var = crate::variables::boolean_label(e).is_some();
        let policy_var = crate::variables::password_policy_label(e).is_some()
            || crate::variables::session_integer_label(heading).is_some();
        if boolean_var {
            column.kind = "system_bool".into();
        } else if policy_var {
            column.kind = "system_variable".into();
        } else if matches!(e, Expr::Function(f) if f.name.to_string().eq_ignore_ascii_case("normalize_l2"))
        {
            column.kind = "vector_normalized".into();
            column.dimension = match field.kind {
                Kind::Vector(dimension) | Kind::Vector64(dimension) => Some(dimension),
                _ => None,
            };
        } else if vector_metric(e) {
            column.kind = "vector_metric".into();
        } else if matches!(e, Expr::Function(f) if f.name.to_string().eq_ignore_ascii_case("database"))
        {
            column.kind = "varchar".into();
        }
    }
    if !apply_json_widths {
        return column;
    }
    let direct = expression.is_none_or(|expression| {
        matches!(
            crate::bind::unparenthesized(expression),
            Expr::Identifier(_)
        )
    });
    let default_json_width = field.kind == Kind::Json
        && expression.is_some_and(|expr| {
            matches!(crate::bind::unparenthesized(expr), Expr::Function(f) if {
                let name = f.name.to_string().to_ascii_lowercase();
                crate::json::is_constructor(&name)
                    || crate::json::Modifier::for_function(&name).is_some()
            })
        });
    let json_unquote = expression.is_some_and(|expr| {
        matches!(crate::bind::unparenthesized(expr), Expr::Function(function)
            if function.name.to_string().eq_ignore_ascii_case("json_unquote"))
    });
    match (&field.kind, direct) {
        (Kind::Json, false) if !default_json_width => column.length = Some(u32::MAX as usize),
        // JSON_UNQUOTE has a normal VARCHAR result in MO's protocol. Keep
        // the default VARCHAR width instead of the JSON arrow BLOB mapping.
        (Kind::Varchar(length), _) if !json_unquote => {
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
    column
}

// Only the classified single-table COUNT executes during ANALYZE.
pub(crate) fn explain_scalar(
    query: &Query,
    view: &View<'_>,
    context: EvalContext<'_>,
    prepare: bool,
    analyze: bool,
    run: impl FnOnce() -> Result<usize>,
) -> Result<Reply> {
    let source = crate::sql::sources(query)?;
    let (scan, description) = if let [source] = source.as_slice()
        && let Ok(name) = crate::sql::relation(source)
    {
        let name = table_name(name, context.database)?;
        let (_, schema) = view.column_table(&name)?.ok_or_else(|| {
            Error::unsupported("EXPLAIN table scan is only supported for column tables")
        })?;
        let description = if analyze {
            count_description(query, &schema)?
        } else {
            String::new()
        };
        (format!("  ->  Table Scan on {name}"), description)
    } else {
        ("  ->  Values Scan \"*VALUES*\" ".into(), String::new())
    };
    let start = std::time::Instant::now();
    let rows_count = run()?;
    Ok(Reply {
        columns: vec![Column::new("TP QUERY PLAN".into(), &Kind::Text)],
        rows: if prepare {
            vec![]
        } else {
            let mut rows = vec![vec![Cell::Text("Project".into())], vec![Cell::Text(scan)]];
            if analyze {
                if let SetExpr::Select(select) = query.body.as_ref()
                    && let Some(predicate) = &select.selection
                {
                    rows.push(vec![Cell::Text(format!("      Filter Cond: {predicate}"))]);
                }
                rows.push(vec![Cell::Text(format!(
                    "      Aggregate Functions: {description}"
                ))]);
                rows.push(vec![Cell::Text(format!(
                    "Execution time={}ns, output rows={}",
                    start.elapsed().as_nanos(),
                    rows_count
                ))]);
            }
            rows
        },
        ..Default::default()
    })
}

fn count_description(query: &Query, schema: &Schema) -> Result<String> {
    // The statement classifier has checked that this is one direct COUNT
    // over a single stored table, with no grouping or result modifiers.
    let bound = crate::relation_bind::query(query)?;
    let SetExpr::Select(select) = bound.body.as_ref() else {
        unreachable!()
    };
    let (SelectItem::UnnamedExpr(expr) | SelectItem::ExprWithAlias { expr, .. }) =
        &select.projection[0]
    else {
        unreachable!()
    };
    let Expr::Function(function) = crate::bind::unparenthesized(expr) else {
        unreachable!()
    };
    let FunctionArguments::List(args) = &function.args else {
        unreachable!()
    };
    let FunctionArg::Unnamed(FunctionArgExpr::Expr(Expr::Identifier(column))) = &args.args[0]
    else {
        return Ok("starcount(1)".into());
    };
    let position = crate::schema::field_index(schema, &column.value)?;
    let field = &schema.fields[position];
    let TableFactor::Table { name, alias, .. } = &select.from[0].relation else {
        unreachable!()
    };
    let qualifier = alias
        .as_ref()
        .map(|alias| &alias.name)
        .unwrap_or_else(|| name.0.last().unwrap());
    let operation = if field.nullable { "count" } else { "starcount" };
    Ok(format!("{operation}({}.{})", qualifier.value, field.name))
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
    let function = if select.from.len() == 2 {
        &select.from[1].relation
    } else {
        &select.from[0].joins[0].relation
    };
    let TableFactor::Table { name: function, .. } = function else {
        return Err(Error::unsupported(
            "EXPLAIN APPLY requires a table function",
        ));
    };
    rows.push(format!(
        "        ->  Table Function on {}",
        function.0[0].value
    ));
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

pub(crate) fn lock_source(
    trace: &crate::row_identity::Trace,
    view: &View<'_>,
    name: &str,
) -> Result<u64> {
    use crate::row_identity::unsupported;
    if view.is_snapshot_relation(name)
        || view.temporary(name)?.is_some()
        || view.virtual_system_table(name)?.is_some()
        || view.read_key(name)? != view.key(name)
    {
        return Err(unsupported());
    }
    let Some((owner, schema)) = view.column_table(name)? else {
        return Err(unsupported());
    };
    let id = schema
        .id
        .filter(|_| owner == view.tenant())
        .ok_or_else(unsupported)?;
    trace.add_source(name, id);
    Ok(id)
}

const PARALLEL_PREDICATE_NODES: usize = 32;
const PARALLEL_PREDICATE_AST_NODES: usize = 128;

#[derive(Clone, Copy)]
enum IntegerPredicateNode {
    Empty,
    Compare {
        column: usize,
        literal: i64,
        op: ComparisonOp,
    },
    CompareFixed {
        column: usize,
        literal: crate::decimal::FixedDecimal,
        op: ComparisonOp,
    },
    CompareDate {
        column: usize,
        literal: i32,
        op: ComparisonOp,
    },
    CompareText {
        column: usize,
        literal_idx: u8,
        op: ComparisonOp,
    },
    IsNull {
        column: usize,
        negated: bool,
    },
    And,
    Or,
}

#[cfg(test)]
thread_local! {
    pub(crate) static PRIMARY_PREFIX_LOOKUPS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Shared scan predicate compiled for vectorized cold/hot block filtering.
#[derive(Clone)]
pub(crate) struct ParallelPredicate {
    nodes: [IntegerPredicateNode; PARALLEL_PREDICATE_NODES],
    len: usize,
    text_literals: Vec<String>,
    pub(crate) columns: Vec<bool>,
    #[cfg(test)]
    pub(crate) prune: Vec<(usize, crate::storage::column_engine_read::PruneOp)>,
}

/// The interpreter evaluates every AND operand, including after false or
/// NULL. Do not prune any part if another part could raise an error.
pub(crate) fn column_prune_expr(
    expr: &Expr,
    schema: &Schema,
    context: EvalContext<'_>,
) -> Vec<(usize, crate::storage::column_engine_read::PruneOp)> {
    use crate::storage::column_engine_read::{PruneOp, PrunePredicate};
    fn column(expr: &Expr, schema: &Schema, context: EvalContext<'_>) -> Option<usize> {
        match crate::bind::unparenthesized(expr) {
            Expr::Identifier(name)
                if name.quote_style.is_some() || !name.value.starts_with('@') =>
            {
                crate::schema::field_index(schema, &name.value).ok()
            }
            Expr::CompoundIdentifier(parts)
                if (2..=3).contains(&parts.len())
                    && parts
                        .iter()
                        .all(|part| part.quote_style.is_some() || !part.value.starts_with('@')) =>
            {
                crate::context::resolve_scope(
                    Some(schema),
                    context.scope_columns,
                    &parts[parts.len() - 2].value,
                    &parts[parts.len() - 1].value,
                )
                .ok()?
                .map(|column| column.index())
            }
            _ => None,
        }
    }
    fn literal(expr: &Expr, kind: &Kind, context: EvalContext<'_>) -> Option<Cell> {
        let expr = crate::bind::unparenthesized(expr);
        fn simple(expr: &Expr) -> bool {
            match crate::bind::unparenthesized(expr) {
                Expr::Value(_) | Expr::TypedString { .. } => true,
                Expr::UnaryOp {
                    op: UnaryOperator::Plus | UnaryOperator::Minus,
                    expr,
                } => simple(expr),
                _ => false,
            }
        }
        if !simple(expr) {
            return None;
        }
        let value = if matches!(kind, Kind::Decimal(..)) {
            match crate::decimal::comparison_literal(expr).ok()? {
                Some(value) => Cell::Decimal(value),
                None => match expr {
                    Expr::Value(Value::SingleQuotedString(v) | Value::DoubleQuotedString(v)) => {
                        Cell::Decimal(v.clone())
                    }
                    _ => return None,
                },
            }
        } else {
            let value = crate::expr::eval(expr, None, &[], context).ok()?;
            match kind {
                Kind::Date => crate::date::comparison(value).ok()?,
                Kind::DateTime(scale) => crate::datetime::comparison(value, *scale).ok()?,
                Kind::Timestamp(scale) => {
                    crate::timestamp::comparison(value, *scale, context.time_zone).ok()?
                }
                Kind::Time(scale) if matches!(value, Cell::Text(_)) => {
                    crate::time::comparison(value, *scale).ok()?
                }
                _ => value,
            }
        };
        PrunePredicate::supports(kind, &value).then_some(value)
    }
    fn visit(
        expr: &Expr,
        schema: &Schema,
        context: EvalContext<'_>,
        out: &mut Vec<(usize, PruneOp)>,
    ) -> Option<()> {
        match crate::bind::unparenthesized(expr) {
            Expr::BinaryOp {
                left,
                op: BinaryOperator::And,
                right,
            } => {
                visit(left, schema, context, out)?;
                visit(right, schema, context, out)
            }
            Expr::BinaryOp { left, op, right } => {
                let (index, value, reverse) = if let Some(index) = column(left, schema, context) {
                    (index, right.as_ref(), false)
                } else {
                    (column(right, schema, context)?, left.as_ref(), true)
                };
                let kind = &schema.fields.get(index)?.kind;
                let value = literal(value, kind, context)?;
                let op = crate::expr::comparison_op(op)?;
                let op = match if reverse { op.reversed() } else { op } {
                    ComparisonOp::Eq => PruneOp::Eq(value),
                    ComparisonOp::Lt => PruneOp::Lt(value),
                    ComparisonOp::LtEq => PruneOp::Le(value),
                    ComparisonOp::Gt => PruneOp::Gt(value),
                    ComparisonOp::GtEq => PruneOp::Ge(value),
                    ComparisonOp::NotEq => return None,
                };
                out.push((index, op));
                Some(())
            }
            Expr::Between {
                expr,
                low,
                high,
                negated: false,
            } => {
                let index = column(expr, schema, context)?;
                let kind = &schema.fields.get(index)?.kind;
                let low = literal(low, kind, context)?;
                let high = literal(high, kind, context)?;
                out.push((index, PruneOp::Ge(low)));
                out.push((index, PruneOp::Le(high)));
                Some(())
            }
            Expr::IsNull(inner) => {
                out.push((column(inner, schema, context)?, PruneOp::IsNull));
                Some(())
            }
            Expr::IsNotNull(inner) => {
                out.push((column(inner, schema, context)?, PruneOp::IsNotNull));
                Some(())
            }
            _ => None,
        }
    }
    let mut out = Vec::new();
    if visit(expr, schema, context, &mut out).is_none() {
        out.clear();
    }
    out
}

/// Postfix tests over bound output slots, before resolving a branch's columns.
pub(crate) enum ScanTest {
    Null {
        slot: usize,
        negated: bool,
    },
    Integer {
        slot: usize,
        op: ComparisonOp,
        literal: i64,
    },
    Decimal {
        slot: usize,
        op: ComparisonOp,
        literal: crate::decimal::FixedDecimal,
    },
    Date {
        slot: usize,
        op: ComparisonOp,
        literal: i32,
    },
    Text {
        slot: usize,
        op: ComparisonOp,
        literal: String,
    },
    And,
    Or,
}

impl ParallelPredicate {
    fn empty(width: usize) -> Self {
        Self {
            nodes: [IntegerPredicateNode::Empty; PARALLEL_PREDICATE_NODES],
            len: 0,
            text_literals: Vec::new(),
            columns: vec![false; width],
            #[cfg(test)]
            prune: Vec::new(),
        }
    }

    fn push(&mut self, node: IntegerPredicateNode) -> Option<()> {
        *self.nodes.get_mut(self.len)? = node;
        self.len += 1;
        Some(())
    }

    fn push_text_literal(&mut self, literal: String) -> Option<u8> {
        let index = u8::try_from(self.text_literals.len()).ok()?;
        self.text_literals.push(literal);
        Some(index)
    }

    /// Combine independently valid programs only if the entire conjunction
    /// fits. The caller keeps the residual filter when this returns false.
    fn conjoin(&mut self, other: Self) -> bool {
        if self.columns.len() != other.columns.len()
            || self.len + other.len + 1 > self.nodes.len()
            || self.text_literals.len() + other.text_literals.len() > usize::from(u8::MAX) + 1
        {
            return false;
        }
        let text_offset = self.text_literals.len() as u8;
        let start = self.len;
        let end = self.len + other.len;
        self.nodes[start..end].copy_from_slice(&other.nodes[..other.len]);
        if text_offset > 0 {
            for node in &mut self.nodes[start..end] {
                if let IntegerPredicateNode::CompareText { literal_idx, .. } = node {
                    *literal_idx += text_offset;
                }
            }
        }
        self.text_literals.extend(other.text_literals);
        self.nodes[end] = IntegerPredicateNode::And;
        self.len = end + 1;
        for (used, additional) in self.columns.iter_mut().zip(other.columns) {
            *used |= additional;
        }
        #[cfg(test)]
        self.prune.extend(other.prune);
        true
    }

    pub(crate) fn add_conjunct(
        target: &mut Option<Self>,
        expr: &Expr,
        schema: &Schema,
        context: EvalContext<'_>,
    ) -> bool {
        let Some(filter) = Self::new(expr, schema, context) else {
            return false;
        };
        if let Some(base) = target {
            return base.conjoin(filter);
        }
        *target = Some(filter);
        true
    }

    /// Resolve a complete predicate through one branch's column map.
    pub(crate) fn with_tests(
        width: usize,
        base: Option<&Self>,
        tests: &[ScanTest],
        column: impl Fn(usize) -> Option<usize>,
    ) -> Option<Self> {
        let mut result = Self::empty(width);
        let mut depth = 0;
        for test in tests {
            let mut resolve = |slot| {
                let index = column(slot)?;
                *result.columns.get_mut(index)? = true;
                depth += 1;
                Some(index)
            };
            let node = match test {
                ScanTest::Null { slot, negated } => IntegerPredicateNode::IsNull {
                    column: resolve(*slot)?,
                    negated: *negated,
                },
                ScanTest::Integer { slot, op, literal } => IntegerPredicateNode::Compare {
                    column: resolve(*slot)?,
                    op: *op,
                    literal: *literal,
                },
                ScanTest::Decimal { slot, op, literal } => IntegerPredicateNode::CompareFixed {
                    column: resolve(*slot)?,
                    op: *op,
                    literal: *literal,
                },
                ScanTest::Date { slot, op, literal } => IntegerPredicateNode::CompareDate {
                    column: resolve(*slot)?,
                    op: *op,
                    literal: *literal,
                },
                ScanTest::Text { slot, op, literal } => {
                    let column = resolve(*slot)?;
                    let literal_idx = result.push_text_literal(literal.clone())?;
                    IntegerPredicateNode::CompareText {
                        column,
                        op: *op,
                        literal_idx,
                    }
                }
                ScanTest::And | ScanTest::Or => {
                    if depth < 2 {
                        return None;
                    }
                    depth -= 1;
                    if matches!(test, ScanTest::And) {
                        IntegerPredicateNode::And
                    } else {
                        IntegerPredicateNode::Or
                    }
                }
            };
            result.push(node)?;
        }
        if depth != 1 {
            return None;
        }
        if let Some(base) = base {
            let mut combined = base.clone();
            return combined.conjoin(result).then_some(combined);
        }
        Some(result)
    }

    pub(crate) fn new(expr: &Expr, schema: &Schema, context: EvalContext<'_>) -> Option<Self> {
        // Bound the input walk separately from the generated fixed-size program.
        struct NodeCount(usize);
        impl Visitor for NodeCount {
            type Break = ();
            fn pre_visit_expr(&mut self, _: &Expr) -> ControlFlow<()> {
                self.0 += 1;
                if self.0 > PARALLEL_PREDICATE_AST_NODES {
                    ControlFlow::Break(())
                } else {
                    ControlFlow::Continue(())
                }
            }
        }
        if expr.visit(&mut NodeCount(0)).is_break() || crate::aggregate::parallel_has_variable(expr)
        {
            return None;
        }
        let mut result = Self::empty(schema.fields.len());
        #[cfg(test)]
        {
            result.prune = column_prune_expr(expr, schema, context);
        }
        fn column(expr: &Expr, schema: &Schema) -> Option<usize> {
            let Expr::Identifier(name) = crate::bind::unparenthesized(expr) else {
                return None;
            };
            crate::schema::field_index(schema, &name.value).ok()
        }
        fn comparison(
            column_expr: &Expr,
            literal_expr: &Expr,
            op: ComparisonOp,
            schema: &Schema,
            context: EvalContext<'_>,
            result: &mut ParallelPredicate,
        ) -> Option<IntegerPredicateNode> {
            let column = column(column_expr, schema)?;
            let kind = &schema.fields.get(column)?.kind;
            if !crate::scalar_math::constant(literal_expr) {
                return None;
            }
            let literal = crate::expr::comparison_value(
                literal_expr,
                column_expr,
                Some(schema),
                &[],
                context,
            )
            .ok()?;
            let node = if kind.is_integer() {
                // Preserve the existing exact-integer admission and coercions.
                let Expr::Value(Value::Number(number, _)) =
                    crate::bind::unparenthesized(literal_expr)
                else {
                    return None;
                };
                IntegerPredicateNode::Compare {
                    column,
                    literal: number.parse().ok()?,
                    op,
                }
            } else if matches!(kind, Kind::Decimal(1..=38, _)) {
                let literal_kind = validate_expr_in(literal_expr, Some(schema), context).ok()?;
                if !(literal_kind.is_integer()
                    || matches!(
                        literal_kind,
                        Kind::Decimal(..) | Kind::Float | Kind::Float32
                    ))
                {
                    return None;
                }
                let literal = crate::decimal::FixedDecimal::from_cell(&literal)?;
                IntegerPredicateNode::CompareFixed {
                    column,
                    literal,
                    op,
                }
            } else if matches!(kind, Kind::Date) {
                let Cell::Date(literal) = literal else {
                    return None;
                };
                let literal = crate::batch::canonical_date_days(&literal)?;
                IntegerPredicateNode::CompareDate {
                    column,
                    literal,
                    op,
                }
            } else if kind.is_text() {
                let Cell::Text(literal) = literal else {
                    return None;
                };
                let literal_idx = result.push_text_literal(literal)?;
                IntegerPredicateNode::CompareText {
                    column,
                    literal_idx,
                    op,
                }
            } else {
                return None;
            };
            result.columns[column] = true;
            Some(node)
        }
        fn emit(
            expr: &Expr,
            schema: &Schema,
            context: EvalContext<'_>,
            result: &mut ParallelPredicate,
        ) -> Option<()> {
            let node = match crate::bind::unparenthesized(expr) {
                Expr::BinaryOp {
                    left,
                    op: BinaryOperator::And | BinaryOperator::Or,
                    right,
                } => {
                    emit(left, schema, context, result)?;
                    emit(right, schema, context, result)?;
                    if matches!(
                        crate::bind::unparenthesized(expr),
                        Expr::BinaryOp {
                            op: BinaryOperator::And,
                            ..
                        }
                    ) {
                        IntegerPredicateNode::And
                    } else {
                        IntegerPredicateNode::Or
                    }
                }
                Expr::BinaryOp { left, op, right } => {
                    let op = crate::expr::comparison_op(op)?;
                    if column(left, schema).is_some() {
                        comparison(left, right, op, schema, context, result)?
                    } else {
                        comparison(right, left, op.reversed(), schema, context, result)?
                    }
                }
                Expr::Between {
                    expr: value,
                    low,
                    high,
                    negated: false,
                } => {
                    let lower =
                        comparison(value, low, ComparisonOp::GtEq, schema, context, result)?;
                    result.push(lower)?;
                    let upper =
                        comparison(value, high, ComparisonOp::LtEq, schema, context, result)?;
                    result.push(upper)?;
                    IntegerPredicateNode::And
                }
                Expr::IsNull(value) | Expr::IsNotNull(value) => {
                    let column = column(value, schema)?;
                    let kind = &schema.fields[column].kind;
                    if !(kind.is_integer()
                        || kind.is_text()
                        || matches!(kind, Kind::Date | Kind::Decimal(1..=38, _)))
                    {
                        return None;
                    }
                    result.columns[column] = true;
                    IntegerPredicateNode::IsNull {
                        column,
                        negated: matches!(crate::bind::unparenthesized(expr), Expr::IsNotNull(_)),
                    }
                }
                _ => return None,
            };
            result.push(node)
        }
        emit(expr, schema, context, &mut result)?;
        Some(result)
    }

    #[cfg(test)]
    fn matches(&self, row: &[Cell]) -> Result<bool> {
        if row.len() != self.columns.len() {
            return Err(Self::invalid_input());
        }
        self.matches_values(false, |column| {
            row.get(column)
                .map(crate::batch::BatchValue::from_cell)
                .ok_or_else(Self::invalid_input)
        })
    }

    fn invalid_input() -> Error {
        // The sequential path reproduces any user-visible error.
        Error::new(1037, "HY001", String::new())
    }

    pub(crate) fn matches_values<'a>(
        &self,
        allow_scalar_fallback: bool,
        mut value: impl FnMut(usize) -> Result<crate::batch::BatchValue<'a>>,
    ) -> Result<bool> {
        use crate::batch::BatchValue;
        let mut stack = [None; PARALLEL_PREDICATE_NODES];
        let mut len = 0;
        for node in &self.nodes[..self.len] {
            let result = match *node {
                IntegerPredicateNode::Compare {
                    column,
                    literal,
                    op,
                } => {
                    let column_value = value(column)?;
                    let order = match column_value {
                        BatchValue::Null => None,
                        BatchValue::Int(v) => Some(i128::from(v).cmp(&i128::from(literal))),
                        BatchValue::UInt(v) => Some(i128::from(v).cmp(&i128::from(literal))),
                        _ => return Err(Self::invalid_input()),
                    };
                    order.map(|order| op.test(order))
                }
                IntegerPredicateNode::CompareFixed {
                    column,
                    literal,
                    op,
                } => {
                    let column_value = value(column)?;
                    if column_value.is_null() {
                        None
                    } else {
                        let fixed_order = column_value
                            .fixed()
                            .and_then(|fixed| crate::decimal::compare_fixed(fixed, literal));
                        let order = match fixed_order {
                            Some(order) => order,
                            None if allow_scalar_fallback => crate::decimal::compare(
                                &column_value.into_cell(),
                                &literal.into_cell(),
                            )?,
                            None => return Err(Self::invalid_input()),
                        };
                        Some(op.test(order))
                    }
                }
                IntegerPredicateNode::CompareDate {
                    column,
                    literal,
                    op,
                } => {
                    let order = match value(column)? {
                        BatchValue::Null => None,
                        BatchValue::DateDays(days) => Some(days.cmp(&literal)),
                        BatchValue::Date(text) => {
                            Some(match crate::batch::canonical_date_days(text) {
                                Some(days) => days.cmp(&literal),
                                None if allow_scalar_fallback => {
                                    match BatchValue::DateDays(literal).into_cell() {
                                        Cell::Date(literal) => text.cmp(&literal),
                                        _ => unreachable!(),
                                    }
                                }
                                None => return Err(Self::invalid_input()),
                            })
                        }
                        _ => return Err(Self::invalid_input()),
                    };
                    order.map(|order| op.test(order))
                }
                IntegerPredicateNode::CompareText {
                    column,
                    literal_idx,
                    op,
                } => {
                    let target = self
                        .text_literals
                        .get(usize::from(literal_idx))
                        .ok_or_else(Self::invalid_input)?
                        .as_str();
                    let order = match value(column)? {
                        BatchValue::Null => None,
                        BatchValue::Text(text) => Some(text.cmp(target)),
                        _ => return Err(Self::invalid_input()),
                    };
                    order.map(|order| op.test(order))
                }
                IntegerPredicateNode::IsNull { column, negated } => {
                    Some(value(column)?.is_null() != negated)
                }
                IntegerPredicateNode::And | IntegerPredicateNode::Or => {
                    let right = stack[len - 1];
                    let left = stack[len - 2];
                    len -= 2;
                    if matches!(node, IntegerPredicateNode::And) {
                        match (left, right) {
                            (Some(false), _) | (_, Some(false)) => Some(false),
                            (Some(true), Some(true)) => Some(true),
                            _ => None,
                        }
                    } else {
                        match (left, right) {
                            (Some(true), _) | (_, Some(true)) => Some(true),
                            (Some(false), Some(false)) => Some(false),
                            _ => None,
                        }
                    }
                }
                IntegerPredicateNode::Empty => unreachable!(),
            };
            stack[len] = result;
            len += 1;
        }
        Ok(len == 1 && stack[0] == Some(true))
    }
}

/// Verify that a query block preserves physical row identities for locking reads.
pub(crate) fn check_row_preserving_query(query: &Query, root_locks: bool) -> Result<()> {
    struct RowPreserving<'a> {
        root: &'a Query,
        root_locks: bool,
    }
    impl sqlparser::ast::Visitor for RowPreserving<'_> {
        type Break = ();

        fn pre_visit_query(&mut self, query: &Query) -> std::ops::ControlFlow<()> {
            if !matches!(query.body.as_ref(), SetExpr::Select(select)
                if select.distinct.is_none())
                || (!query.locks.is_empty() && !(self.root_locks && std::ptr::eq(query, self.root)))
                || query.with.is_some()
                || query.fetch.is_some()
                || !query.limit_by.is_empty()
                || crate::aggregate::core::needed(query)
                || crate::series::uses(query)
            {
                return std::ops::ControlFlow::Break(());
            }
            std::ops::ControlFlow::Continue(())
        }

        fn pre_visit_expr(&mut self, expr: &Expr) -> std::ops::ControlFlow<()> {
            let safe_name = |name: &sqlparser::ast::Ident| {
                let name = name.value.to_ascii_lowercase();
                !name.starts_with('@') && !name.starts_with("__mors_")
            };
            match expr {
                Expr::Identifier(name) if safe_name(name) => (),
                Expr::CompoundIdentifier(names) if names.iter().all(safe_name) => (),
                Expr::Value(_)
                | Expr::Nested(_)
                | Expr::UnaryOp { .. }
                | Expr::BinaryOp { .. }
                | Expr::IsNull(_)
                | Expr::IsNotNull(_)
                | Expr::Between { .. }
                | Expr::InList { .. } => (),
                _ => return std::ops::ControlFlow::Break(()),
            }
            std::ops::ControlFlow::Continue(())
        }
    }
    if sqlparser::ast::Visit::visit(
        query,
        &mut RowPreserving {
            root: query,
            root_locks,
        },
    )
    .is_break()
    {
        return Err(crate::row_identity::unsupported());
    }
    Ok(())
}

#[cfg(test)]
impl crate::storage::ParallelScanPredicate for ParallelPredicate {
    fn columns(&self) -> &[bool] {
        &self.columns
    }
    fn prune(&self) -> &[(usize, crate::storage::column_engine_read::PruneOp)] {
        &self.prune
    }
    fn matches_cold(&self, row: &crate::storage::column_engine_read::ScanRow<'_>) -> Result<bool> {
        self.matches_values(false, |column| row.value(column))
    }
    fn with_filter<T>(
        &self,
        _schema: &Schema,
        _cancel: &std::sync::atomic::AtomicBool,
        f: impl FnOnce(&mut crate::storage::RowPredicate<'_>) -> T,
    ) -> T {
        f(&mut |row| self.matches(row))
    }
}

fn vector_metric(expr: &Expr) -> bool {
    matches!(
        expr,
        Expr::Function(function)
            if crate::vector_metrics::is_metric(&function.name.to_string().to_ascii_lowercase())
    )
}

#[cfg(test)]
mod parallel_predicate_tests {
    use super::*;

    #[test]
    fn w4_p1b3_legacy_date_fallback_preserves_parallel_contract() {
        let mut predicate = ParallelPredicate {
            nodes: [IntegerPredicateNode::Empty; PARALLEL_PREDICATE_NODES],
            len: 1,
            text_literals: Vec::new(),
            columns: vec![true],
            #[cfg(test)]
            prune: Vec::new(),
        };
        predicate.nodes[0] = IntegerPredicateNode::CompareDate {
            column: 0,
            literal: crate::batch::canonical_date_days("2020-01-01").unwrap(),
            op: ComparisonOp::Lt,
        };
        assert!(
            predicate
                .matches(&[Cell::Date("2019-12-31".into())])
                .unwrap()
        );
        assert_eq!(
            predicate
                .matches(&[Cell::Date("0000-00-00".into())])
                .unwrap_err()
                .code,
            1037
        );
        assert!(
            predicate
                .matches_values(true, |_| Ok(crate::batch::BatchValue::Date("0000-00-00")))
                .unwrap()
        );
    }

    #[test]
    fn integer_program_null_order_and_invalid_input() {
        let mut predicate = ParallelPredicate {
            nodes: [IntegerPredicateNode::Empty; PARALLEL_PREDICATE_NODES],
            len: 3,
            text_literals: Vec::new(),
            columns: vec![true, true],
            #[cfg(test)]
            prune: Vec::new(),
        };
        predicate.nodes[0] = IntegerPredicateNode::Compare {
            column: 0,
            literal: 0,
            op: ComparisonOp::Gt,
        };
        predicate.nodes[1] = IntegerPredicateNode::Compare {
            column: 1,
            literal: 0,
            op: ComparisonOp::Eq,
        };
        predicate.nodes[2] = IntegerPredicateNode::Or;
        assert!(
            predicate
                .matches(&[Cell::UInt(u64::MAX), Cell::Null])
                .unwrap()
        );
        assert!(predicate.matches(&[Cell::Null, Cell::Int(0)]).unwrap());
        assert!(!predicate.matches(&[Cell::Null, Cell::Int(1)]).unwrap());
        assert!(!predicate.matches(&[Cell::Int(-1), Cell::Null]).unwrap());
        predicate.nodes[2] = IntegerPredicateNode::And;
        assert!(!predicate.matches(&[Cell::Null, Cell::Int(0)]).unwrap());
        assert!(!predicate.matches(&[Cell::Int(-1), Cell::Null]).unwrap());
        assert!(
            predicate
                .matches(&[Cell::UInt(u64::MAX), Cell::Int(0)])
                .unwrap()
        );
        for row in [
            vec![Cell::Int(0)],
            vec![Cell::Date("2020-01-01".into()), Cell::Int(0)],
            vec![Cell::Decimal("0".into()), Cell::Int(0)],
        ] {
            let error = predicate.matches(&row).unwrap_err();
            assert_eq!(error.code, 1037);
            assert!(error.message.is_empty());
        }
        assert!(
            std::mem::size_of_val(&predicate.nodes)
                + std::mem::size_of::<[Option<bool>; PARALLEL_PREDICATE_NODES]>()
                < 512 * 1024
        );
    }

    #[test]
    fn scan_tests_support_text_date_decimal_and_conjoin_remapping() {
        let day = crate::batch::canonical_date_days("2026-06-15").unwrap();
        let fixed = crate::decimal::FixedDecimal::parse("12.50").unwrap();
        let base = ParallelPredicate::with_tests(
            3,
            None,
            &[ScanTest::Text {
                slot: 0,
                op: ComparisonOp::Eq,
                literal: "alpha".into(),
            }],
            Some,
        )
        .unwrap();
        let combined = ParallelPredicate::with_tests(
            3,
            Some(&base),
            &[
                ScanTest::Date {
                    slot: 1,
                    op: ComparisonOp::GtEq,
                    literal: day,
                },
                ScanTest::Decimal {
                    slot: 2,
                    op: ComparisonOp::Lt,
                    literal: fixed,
                },
                ScanTest::And,
                ScanTest::Text {
                    slot: 0,
                    op: ComparisonOp::NotEq,
                    literal: "beta".into(),
                },
                ScanTest::And,
            ],
            Some,
        )
        .unwrap();
        assert!(
            combined
                .matches(&[
                    Cell::Text("alpha".into()),
                    Cell::Date("2026-06-15".into()),
                    Cell::Decimal("10.00".into()),
                ])
                .unwrap()
        );
        assert!(
            !combined
                .matches(&[
                    Cell::Text("beta".into()),
                    Cell::Date("2026-06-15".into()),
                    Cell::Decimal("10.00".into()),
                ])
                .unwrap()
        );
        assert!(
            !combined
                .matches(&[
                    Cell::Null,
                    Cell::Date("2026-06-15".into()),
                    Cell::Decimal("10.00".into()),
                ])
                .unwrap()
        );
        assert!(
            !combined
                .matches(&[
                    Cell::Text("alpha".into()),
                    Cell::Date("2026-06-14".into()),
                    Cell::Decimal("10.00".into()),
                ])
                .unwrap()
        );
        assert!(
            !combined
                .matches(&[
                    Cell::Text("alpha".into()),
                    Cell::Date("2026-06-15".into()),
                    Cell::Decimal("12.50".into()),
                ])
                .unwrap()
        );
    }
}
