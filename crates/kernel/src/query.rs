use crate::bind::validate_expr_in;
use crate::context::EvalContext;
use crate::expr::{eval, row_count, truth};
use crate::labels;
use crate::schema::table_name;
use crate::sort::{ExternalRowDistinct, RowOrder, SortKey, distinct_memory_limit};
use crate::sql::relation;
use crate::storage::View;
use crate::types::*;
use sqlparser::ast::*;
use std::{
    cmp::Ordering, collections::BTreeSet, ops::ControlFlow, rc::Rc, sync::atomic::AtomicBool,
};

// Only exact integer and text literals are used here; other SQL coercions
// retain the normal scan until their equality semantics have a proven index
// encoding.
pub(crate) fn secondary_lookup(
    selection: Option<&Expr>,
    schema: &Schema,
    context: EvalContext<'_>,
) -> Option<(Index, Vec<Cell>)> {
    #[cfg(test)]
    if crate::exec_guard::secondary_index_lookup_disabled() {
        return None;
    }
    fn conjuncts<'a>(expr: &'a Expr, out: &mut Vec<&'a Expr>) {
        match crate::bind::unparenthesized(expr) {
            Expr::BinaryOp {
                left,
                op: BinaryOperator::And,
                right,
            } => {
                conjuncts(left, out);
                conjuncts(right, out);
            }
            expr => out.push(expr),
        }
    }
    fn integer_literal(expr: &Expr) -> bool {
        match crate::bind::unparenthesized(expr) {
            Expr::Value(Value::Number(number, _)) => number.parse::<i128>().is_ok(),
            Expr::UnaryOp {
                op: UnaryOperator::Minus,
                expr,
            } => integer_literal(expr),
            _ => false,
        }
    }
    fn match_column_literal(
        expression: &Expr,
        field: &Field,
        context: EvalContext<'_>,
    ) -> Option<Cell> {
        if field.kind.is_integer() {
            if !integer_literal(expression) {
                return None;
            }
            let value = eval(expression, None, &[], context).ok()?;
            return crate::schema::coerce(value, field).ok();
        }
        if field.kind.is_text()
            && let Expr::Value(Value::SingleQuotedString(text) | Value::DoubleQuotedString(text)) =
                crate::bind::unparenthesized(expression)
        {
            return Some(Cell::Text(text.clone()));
        }
        None
    }
    let mut predicates = Vec::new();
    conjuncts(selection?, &mut predicates);
    let unique_first = schema
        .indexes
        .iter()
        .filter(|index| index.has_secondary_entries() && index.unique);
    let non_unique = schema
        .indexes
        .iter()
        .filter(|index| index.has_secondary_entries() && !index.unique);
    for index in unique_first.chain(non_unique) {
        let mut values = Vec::new();
        for &column in &index.columns {
            let field = &schema.fields[column];
            if !field.kind.is_integer() && !field.kind.is_text() {
                break;
            }
            let value = predicates.iter().find_map(|predicate| {
                let Expr::BinaryOp {
                    left,
                    op: BinaryOperator::Eq,
                    right,
                } = predicate
                else {
                    return None;
                };
                [(left, right), (right, left)]
                    .into_iter()
                    .find_map(|(column, expression)| {
                        let Expr::Identifier(name) = crate::bind::unparenthesized(column) else {
                            return None;
                        };
                        if !crate::schema::name_eq(&name.value, &field.name) {
                            return None;
                        }
                        match_column_literal(expression, field, context)
                    })
            });
            let Some(value) = value else { break };
            values.push(value);
        }
        if values.len() == index.columns.len() && !values.is_empty() {
            return Some((index.clone(), values));
        }
    }
    None
}

// Only the classified single-table COUNT executes during ANALYZE.
pub(crate) fn explain_scalar(
    query: &Query,
    view: &View<'_>,
    context: EvalContext<'_>,
    cancel: &AtomicBool,
    prepare: bool,
    analyze: bool,
) -> Result<Reply> {
    let source = crate::sql::sources(query)?;
    let scan = if let [source] = source.as_slice()
        && let Ok(name) = crate::sql::relation(source)
    {
        let name = table_name(name, context.database)?;
        if view.column_table(&name)?.is_none() {
            return Err(Error::unsupported(
                "EXPLAIN table scan is only supported for column tables",
            ));
        }
        format!("  ->  Table Scan on {name}")
    } else {
        "  ->  Values Scan \"*VALUES*\" ".into()
    };
    let mut description = String::new();
    let start = std::time::Instant::now();
    let (result, _) = select_with_options(
        query,
        view,
        context,
        cancel,
        prepare || !analyze,
        false,
        true,
        None,
        analyze.then_some(&mut description),
        |_| Ok(None),
    )?;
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
                    result.rows.len()
                ))]);
            }
            rows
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

pub(crate) use crate::types::{RowSink, RowVisitor};
pub(crate) type RowPrecheck<'a> = dyn Fn(&[(String, Row)]) -> Result<()> + 'a;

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

// SELECT and aggregate consumers use row values only. Preserve the keyed scan
// for write views, whose callers may depend on the existing identity contract.
fn scan_select_rows(
    view: &View<'_>,
    name: &str,
    cancel: &AtomicBool,
    options: crate::storage::RowScan<'_>,
    prefilter: Option<crate::storage::ScanPrefilter<'_>>,
    emit: &mut RowVisitor<'_>,
) -> Result<()> {
    if view.is_committed_read()
        && view.temporary(name)?.is_none()
        && view.column_table(name)?.is_some()
    {
        view.scan_rows_values(name, cancel, options, prefilter, &mut |row| {
            emit((String::new(), row))
        })
    } else {
        view.scan_rows(name, cancel, options, prefilter, emit)
    }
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
    select_with_options(
        query,
        view,
        context,
        cancel,
        prepare,
        false,
        true,
        None,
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
        None,
        |_| Ok(None),
    )
}

pub(crate) fn has_subquery(node: &impl Visit) -> bool {
    struct Find;
    impl Visitor for Find {
        type Break = ();

        fn pre_visit_expr(&mut self, expr: &Expr) -> ControlFlow<Self::Break> {
            if matches!(
                expr,
                Expr::Subquery(_) | Expr::Exists { .. } | Expr::InSubquery { .. }
            ) {
                ControlFlow::Break(())
            } else {
                ControlFlow::Continue(())
            }
        }
    }
    node.visit(&mut Find).is_break()
}

fn single_source_correlation_filter(
    query: &Query,
    schema: &Schema,
    context: EvalContext<'_>,
) -> Result<Option<Rc<Query>>> {
    fn conjuncts<'a>(expr: &'a Expr, output: &mut Vec<&'a Expr>) {
        match crate::bind::unparenthesized(expr) {
            Expr::BinaryOp {
                left,
                op: BinaryOperator::And,
                right,
            } => {
                conjuncts(left, output);
                conjuncts(right, output);
            }
            // Preserve grouping when the prefilter is rendered and parsed again.
            _ => output.push(expr),
        }
    }
    let SetExpr::Select(select) = query.body.as_ref() else {
        return Ok(None);
    };
    if select.from.len() != 1
        || !select.from[0].joins.is_empty()
        || !matches!(
            select.from[0].relation,
            TableFactor::Table { args: None, .. }
        )
    {
        return Ok(None);
    }
    let Some(selection) = &select.selection else {
        return Ok(None);
    };
    let mut predicates = Vec::new();
    conjuncts(selection, &mut predicates);
    let mut necessary = None;
    for predicate in predicates {
        if crate::context::independently_evaluable(predicate, schema, context) {
            let right = Box::new(predicate.clone());
            necessary = Some(match necessary.take() {
                Some(left) => Box::new(Expr::BinaryOp {
                    left,
                    op: BinaryOperator::And,
                    right,
                }),
                None => right,
            });
        }
    }
    let Some(selection) = necessary else {
        return Ok(None);
    };
    // Only necessary conjuncts are copied. The original outer predicate still
    // decides which rows probe the grouped cache and owns all NULL semantics.
    let mut filtered = crate::sql::empty_select();
    filtered.projection = vec![SelectItem::Wildcard(WildcardAdditionalOptions::default())];
    filtered.from = select.from.clone();
    filtered.selection = Some(*selection);
    Ok(Some(Rc::new(crate::sql::bare_query(SetExpr::Select(
        Box::new(filtered),
    )))))
}

fn scan_projection(query: &Query, schema: &Schema) -> Option<Vec<bool>> {
    let SetExpr::Select(select) = query.body.as_ref() else {
        return None;
    };
    if select.projection.iter().any(|item| {
        matches!(
            item,
            SelectItem::Wildcard(_) | SelectItem::QualifiedWildcard(_, _)
        )
    }) {
        return None;
    }
    // Visit nested scopes as well. A same-named inner column can only retain an
    // extra outer column; every possible reference into this row stays covered.
    struct Used<'a> {
        schema: &'a Schema,
        columns: Vec<bool>,
    }
    impl Visitor for Used<'_> {
        type Break = ();
        fn pre_visit_expr(&mut self, expr: &Expr) -> ControlFlow<()> {
            if let Expr::MatchAgainst { columns, .. } = expr {
                for column in columns {
                    if let Ok(index) = crate::schema::field_index(self.schema, &column.value) {
                        self.columns[index] = true;
                    }
                }
            }
            let name = match expr {
                Expr::Identifier(name) => Some(&name.value),
                Expr::CompoundIdentifier(parts) => parts.last().map(|part| &part.value),
                _ => None,
            };
            if let Some(name) = name
                && let Ok(index) = crate::schema::field_index(self.schema, name)
            {
                self.columns[index] = true;
            }
            ControlFlow::Continue(())
        }
    }
    let mut used = Used {
        schema,
        columns: vec![false; schema.fields.len()],
    };
    let _ = query.visit(&mut used);
    Some(used.columns)
}

// Restrict early evaluation to comparisons whose operands cannot fail for any
// stored value. More general expressions keep the ordinary residual path.
fn early_integer_predicate(expr: &Expr, schema: &Schema) -> Option<Vec<bool>> {
    fn column(expr: &Expr, schema: &Schema) -> Option<usize> {
        let Expr::Identifier(name) = crate::bind::unparenthesized(expr) else {
            return None;
        };
        if name.quote_style.is_none() && name.value.starts_with('@') {
            return None;
        }
        let index = crate::schema::field_index(schema, &name.value).ok()?;
        schema.fields[index].kind.is_integer().then_some(index)
    }
    fn visit(expr: &Expr, schema: &Schema, used: &mut [bool]) -> Option<()> {
        match crate::bind::unparenthesized(expr) {
            Expr::BinaryOp {
                left,
                op: BinaryOperator::And | BinaryOperator::Or,
                right,
            } => {
                visit(left, schema, used)?;
                visit(right, schema, used)
            }
            Expr::BinaryOp {
                left,
                op:
                    BinaryOperator::Eq
                    | BinaryOperator::NotEq
                    | BinaryOperator::Lt
                    | BinaryOperator::LtEq
                    | BinaryOperator::Gt
                    | BinaryOperator::GtEq,
                right,
            } => {
                let (index, literal) = column(left, schema)
                    .map(|i| (i, right.as_ref()))
                    .or_else(|| column(right, schema).map(|i| (i, left.as_ref())))?;
                let Expr::Value(Value::Number(number, _)) = crate::bind::unparenthesized(literal)
                else {
                    return None;
                };
                number.parse::<i64>().ok()?;
                used[index] = true;
                Some(())
            }
            Expr::IsNull(value) | Expr::IsNotNull(value) => {
                used[column(value, schema)?] = true;
                Some(())
            }
            _ => None,
        }
    }
    let mut used = vec![false; schema.fields.len()];
    visit(expr, schema, &mut used)?;
    Some(used)
}

fn early_scan_predicate(
    expr: &Expr,
    schema: &Schema,
    context: EvalContext<'_>,
) -> Option<Vec<bool>> {
    // The existing pruning owner accepts a conjunction only if every term can
    // safely be evaluated; reuse that proof for these scalar storage types.
    let prune = crate::expr::CompiledFilter::column_prune_expr(expr, schema, context);
    if !prune.is_empty()
        && prune.iter().all(|(column, _)| {
            schema.fields.get(*column).is_some_and(|field| {
                field.kind.is_integer() || matches!(field.kind, Kind::Date | Kind::Decimal(..))
            })
        })
    {
        let mut used = vec![false; schema.fields.len()];
        for (column, _) in prune {
            used[column] = true;
        }
        return Some(used);
    }
    early_integer_predicate(expr, schema)
}

// This postfix program has a fixed maximum size and is shared by reference.
// Worker evaluation uses only a fixed stack; it never compiles or clones SQL.
const PARALLEL_PREDICATE_NODES: usize = 32;
const PARALLEL_PREDICATE_AST_NODES: usize = 128;

#[derive(Clone, Copy)]
enum IntegerPredicateNode {
    Empty,
    Compare {
        column: usize,
        literal: i64,
        op: IntegerComparison,
        reversed: bool,
    },
    CompareFixed {
        column: usize,
        literal: crate::decimal::FixedDecimal,
        op: IntegerComparison,
        reversed: bool,
    },
    CompareDate {
        column: usize,
        literal: i32,
        op: IntegerComparison,
        reversed: bool,
    },
    IsNull {
        column: usize,
        negated: bool,
    },
    And,
    Or,
}

#[derive(Clone, Copy)]
enum IntegerComparison {
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
}

impl IntegerComparison {
    fn test(self, order: Ordering) -> bool {
        match self {
            Self::Eq => order.is_eq(),
            Self::Ne => !order.is_eq(),
            Self::Lt => order.is_lt(),
            Self::Le => !order.is_gt(),
            Self::Gt => order.is_gt(),
            Self::Ge => !order.is_lt(),
        }
    }
}

#[cfg(test)]
thread_local! {
    pub(crate) static PRIMARY_PREFIX_LOOKUPS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

pub(crate) struct ParallelPredicate {
    nodes: [IntegerPredicateNode; PARALLEL_PREDICATE_NODES],
    len: usize,
    pub(crate) columns: Vec<bool>,
    pub(crate) prune: Vec<(usize, crate::storage::column_engine_read::PruneOp)>,
}

impl ParallelPredicate {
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
        let mut result = Self {
            nodes: [IntegerPredicateNode::Empty; PARALLEL_PREDICATE_NODES],
            len: 0,
            columns: vec![false; schema.fields.len()],
            prune: crate::expr::CompiledFilter::column_prune_expr(expr, schema, context),
        };
        fn column(expr: &Expr, schema: &Schema) -> Option<usize> {
            let Expr::Identifier(name) = crate::bind::unparenthesized(expr) else {
                return None;
            };
            crate::schema::field_index(schema, &name.value).ok()
        }
        #[allow(clippy::too_many_arguments)]
        fn comparison(
            column_expr: &Expr,
            literal_expr: &Expr,
            op: IntegerComparison,
            reversed: bool,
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
                    reversed,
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
                    reversed,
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
                    reversed,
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
                    let op = match op {
                        BinaryOperator::Eq => IntegerComparison::Eq,
                        BinaryOperator::NotEq => IntegerComparison::Ne,
                        BinaryOperator::Lt => IntegerComparison::Lt,
                        BinaryOperator::LtEq => IntegerComparison::Le,
                        BinaryOperator::Gt => IntegerComparison::Gt,
                        BinaryOperator::GtEq => IntegerComparison::Ge,
                        _ => return None,
                    };
                    let (column, literal, reversed) = column(left, schema)
                        .map(|index| (index, right.as_ref(), false))
                        .or_else(|| {
                            column(right, schema).map(|index| (index, left.as_ref(), true))
                        })?;
                    let column_expr = if reversed { right } else { left };
                    let _ = column;
                    comparison(column_expr, literal, op, reversed, schema, context, result)?
                }
                Expr::Between {
                    expr: value,
                    low,
                    high,
                    negated: false,
                } => {
                    let lower = comparison(
                        value,
                        low,
                        IntegerComparison::Ge,
                        false,
                        schema,
                        context,
                        result,
                    )?;
                    *result.nodes.get_mut(result.len)? = lower;
                    result.len += 1;
                    let upper = comparison(
                        value,
                        high,
                        IntegerComparison::Le,
                        false,
                        schema,
                        context,
                        result,
                    )?;
                    *result.nodes.get_mut(result.len)? = upper;
                    result.len += 1;
                    IntegerPredicateNode::And
                }
                Expr::IsNull(value) | Expr::IsNotNull(value) => {
                    let column = column(value, schema)?;
                    let kind = &schema.fields[column].kind;
                    if !(kind.is_integer() || matches!(kind, Kind::Date | Kind::Decimal(1..=38, _)))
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
            *result.nodes.get_mut(result.len)? = node;
            result.len += 1;
            Some(())
        }
        emit(expr, schema, context, &mut result)?;
        Some(result)
    }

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
                    reversed,
                } => {
                    let column_value = value(column)?;
                    let order = match column_value {
                        BatchValue::Null => None,
                        BatchValue::Int(v) => Some(i128::from(v).cmp(&i128::from(literal))),
                        BatchValue::UInt(v) => Some(i128::from(v).cmp(&i128::from(literal))),
                        _ => return Err(Self::invalid_input()),
                    };
                    order.map(|order| op.test(if reversed { order.reverse() } else { order }))
                }
                IntegerPredicateNode::CompareFixed {
                    column,
                    literal,
                    op,
                    reversed,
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
                        Some(op.test(if reversed { order.reverse() } else { order }))
                    }
                }
                IntegerPredicateNode::CompareDate {
                    column,
                    literal,
                    op,
                    reversed,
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
                    order.map(|order| op.test(if reversed { order.reverse() } else { order }))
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
        _cancel: &AtomicBool,
        f: impl FnOnce(&mut crate::storage::RowPredicate<'_>) -> T,
    ) -> T {
        f(&mut |row| self.matches(row))
    }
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
    analysis: Option<&mut String>,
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
    let historical = name
        .as_deref()
        .is_some_and(|name| view.is_snapshot_relation(name));
    if historical && (crate::fulltext::needed(query) || crate::sql::rank_mode(query).is_some()) {
        return Err(Error::unsupported(
            "index searches on historical relations are not implemented",
        ));
    }
    let ordered_source = ordered_source
        && !historical
        && match &name {
            Some(name) => view.column_table(name)?.is_none(),
            None => true,
        };
    if let (Some(from), Some(schema)) = (select.from.first(), schema.as_ref()) {
        crate::sql::validate_index_hints(from, schema)?;
    }
    if let Some(name) = &name
        && select.projection.iter().any(|item| {
            matches!(
                item,
                SelectItem::Wildcard(_) | SelectItem::QualifiedWildcard(_, _)
            )
        })
        && let Some(table) = view.virtual_system_table(name)?
    {
        table.check_complete_column_support()?;
    }
    let mut scope_columns = crate::relation_bind::scope_columns(query, schema.as_ref())?;
    let fulltext = crate::fulltext::Statement::new(view, name.clone(), schema.as_ref());
    let evaluation_cache = crate::context::EvaluationCache::default();
    let correlation_filter = if let Some(schema) = &schema {
        let current = EvalContext {
            scope_columns: Some(&scope_columns),
            fulltext: Some(&fulltext),
            fulltext_filter: false,
            evaluation_cache: Some(&evaluation_cache),
            ..context
        };
        single_source_correlation_filter(query, schema, current)?
    } else {
        None
    };
    if let Some(filter) = correlation_filter {
        for column in &mut scope_columns {
            column.correlation_filter = Some(filter.clone());
        }
    }
    let context = EvalContext {
        scope_columns: Some(&scope_columns),
        fulltext: Some(&fulltext),
        fulltext_filter: false,
        evaluation_cache: Some(&evaluation_cache),
        ..context
    };
    let ivfflat = if prepare || historical {
        None
    } else {
        crate::ivfflat::plan(
            query,
            schema.as_ref(),
            view,
            name.as_deref(),
            context,
            cancel,
        )?
    };
    let fulltext_candidates = if !prepare && !historical && ivfflat.is_none() {
        match (&name, &schema, &select.selection) {
            (Some(name), Some(schema), Some(selection)) => crate::fulltext::postings::candidates(
                view, name, schema, selection, context, cancel,
            )?,
            _ => None,
        }
    } else {
        None
    };
    let input_schema = schema.clone();
    let scan_projection = input_schema
        .as_ref()
        .and_then(|schema| scan_projection(query, schema));
    let storage_prefilter = if prepare {
        None
    } else {
        input_schema.as_ref().and_then(|schema| {
            select.selection.as_ref().and_then(|selection| {
                crate::expr::CompiledFilter::independent_in_prefilter(
                    selection,
                    schema,
                    context,
                    view.is_committed_read().then(|| {
                        scan_projection
                            .as_ref()
                            .map_or(schema.fields.len(), |projection| {
                                projection.iter().filter(|&&selected| selected).count()
                            })
                    }),
                )
            })
        })
    }
    .filter(|(_, prefilter, _)| {
        let output_columns = scan_projection
            .as_ref()
            .map_or(prefilter.len(), |projection| {
                projection.iter().filter(|&&selected| selected).count()
            });
        prefilter.iter().filter(|&&selected| selected).count() < output_columns
    });
    // Finish the outer scan before computing nested reads on the write view.
    let materialize_nested_read =
        matches!(view, View::Write(..)) && (crate::fulltext::needed(query) || has_subquery(query));
    let ordered_storage = ordered_source
        && !prepare
        && ivfflat.is_none()
        && fulltext_candidates.is_none()
        && !materialize_nested_read
        && if let (Some(name), Some(_)) = (&name, &schema) {
            view.temporary(name)?.is_none()
        } else {
            false
        };
    let column_scan = (!prepare || analysis.is_some())
        && ivfflat.is_none()
        && fulltext_candidates.is_none()
        && match &name {
            Some(name) => view.column_table(name)?.is_some(),
            None => false,
        };
    let secondary = if column_scan && !prepare {
        schema
            .as_ref()
            .and_then(|schema| secondary_lookup(select.selection.as_ref(), schema, context))
    } else {
        None
    };
    let batch_projection = scan_projection.clone();
    let batch_name = name.clone();
    let batch_storage = crate::aggregate::needed(query)
        && match (&name, &schema) {
            (Some(name), Some(schema))
                if !prepare
                    && secondary.is_none()
                    && ivfflat.is_none()
                    && fulltext_candidates.is_none()
                    && !materialize_nested_read
                    && (storage_prefilter.is_none()
                        || select.selection.as_ref().is_some_and(|selection| {
                            let filter = crate::expr::CompiledFilter::compile_where(
                                selection,
                                Some(schema),
                                context,
                            );
                            filter.has_batch_subquery() && filter.batch_where_support()
                        }))
                    && !schema.view
                    && crate::batch::DataBatch::supports(schema, batch_projection.as_deref())
                    && crate::expr::primary_key(select.selection.as_ref(), schema, context)
                        .is_none()
                    && crate::expr::primary_key_prefix(
                        select.selection.as_ref(),
                        schema,
                        context,
                    )
                    .is_none() =>
            {
                view.temporary(name)?.is_none() && view.virtual_system_table(name)?.is_none()
            }
            _ => false,
        };
    fn has_candidate_in(expr: &Expr, query: &Query) -> bool {
        match crate::bind::unparenthesized(expr) {
            Expr::BinaryOp {
                left,
                op: BinaryOperator::And,
                right,
            } => has_candidate_in(left, query) || has_candidate_in(right, query),
            Expr::InSubquery {
                subquery,
                negated: false,
                ..
            } => subquery.as_ref() == query,
            _ => false,
        }
    }
    let input = move |order: Option<bool>,
                      materialize: bool,
                      emit: &mut RowVisitor<'_>,
                      precheck: &RowPrecheck<'_>| {
        // Binding and aggregate finalization still own validation and the
        // single empty-group row; a literal-false filter has no source rows.
        if select.selection.as_ref().is_some_and(|selection| {
            matches!(
                crate::bind::unparenthesized(selection),
                Expr::Value(Value::Boolean(false))
            )
        }) {
            return Ok(());
        }
        if let (Some(trace), Some(name), Some(schema)) = (context.lock_trace, &name, &input_schema)
            && !schema.view
        {
            let id = lock_source(trace, view, name)?;
            return view.for_each_row(
                name,
                cancel,
                crate::expr::primary_key(select.selection.as_ref(), schema, context),
                order,
                scan_projection.as_deref(),
                &mut |(key, row)| emit((trace.key(id, &key)?, row)),
            );
        }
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
                None if fulltext_candidates.is_some() => batches(view.sorted_index_rows(
                    name,
                    fulltext_candidates.clone().unwrap(),
                    cancel,
                )?),
                None if secondary.is_some() => {
                    let (index, values) = secondary.as_ref().unwrap();
                    let schema = input_schema.as_ref().unwrap();
                    let keys = crate::storage::lookup(view, name, schema, index, values, cancel)?;
                    // Other primary formats already use the visibility scan in
                    // table order. Preserve that order for LIMIT without ORDER BY.
                    if schema.single_primary().is_some_and(|pos| {
                        matches!(
                            schema.fields[pos].kind,
                            Kind::Int | Kind::Int32 | Kind::Int24 | Kind::Int16 | Kind::Int8
                        )
                    }) {
                        return batches(view.sorted_index_rows(name, keys, cancel)?);
                    }
                    let mut rows = Vec::new();
                    view.for_each_row_by_key(name, keys, cancel, &mut |row| {
                        rows.push(row);
                        Ok(true)
                    })?;
                    batches(rows)
                }
                None => match ivfflat {
                    Some(search) if materialize || materialize_nested_read => {
                        let mut rows = Vec::new();
                        search.for_each_row(view, name, cancel, &mut |row| {
                            rows.push(row);
                            Ok(true)
                        })?;
                        batches(rows)
                    }
                    Some(search) => search.for_each_row(view, name, cancel, emit),
                    None if materialize || materialize_nested_read => {
                        let schema = input_schema.as_ref().unwrap();
                        if view.column_table(name)?.is_none() {
                            return batches(view.rows(
                                name,
                                cancel,
                                crate::expr::primary_key(
                                    select.selection.as_ref(),
                                    schema,
                                    context,
                                ),
                            )?);
                        }
                        let column_prune =
                            select.selection.as_ref().map_or_else(Vec::new, |expr| {
                                crate::expr::CompiledFilter::column_prune_expr(
                                    expr, schema, context,
                                )
                            });
                        let mut rows = Vec::new();
                        scan_select_rows(
                            view,
                            name,
                            cancel,
                            crate::storage::RowScan {
                                point: crate::expr::primary_key(
                                    select.selection.as_ref(),
                                    schema,
                                    context,
                                ),
                                column_prune: &column_prune,
                                ..Default::default()
                            },
                            None,
                            &mut |row| {
                                rows.push(row);
                                Ok(true)
                            },
                        )?;
                        batches(rows)
                    }
                    None => {
                        let schema = input_schema.as_ref().unwrap();
                        if let (Some(candidate), Some(subqueries)) =
                            (context.candidate_primary_in, context.subqueries)
                            && view.is_committed_read()
                            && candidate.table == name
                            && !historical
                            && select.selection.as_ref().is_some_and(|selection| {
                                has_candidate_in(selection, candidate.query)
                            })
                            && view.temporary(name)?.is_none()
                            && view.column_table(name)?.is_none()
                            && let Some(&primary) = schema.primary.first()
                        {
                            let mut stopped = false;
                            let mut reader = None;
                            let mut visit = |key: i64| {
                                let Ok(value) =
                                    crate::schema::coerce(Cell::Int(key), &schema.fields[primary])
                                else {
                                    return Ok(true);
                                };
                                let reader = match &mut reader {
                                    Some(reader) => reader,
                                    slot @ None => slot.insert(view.primary_prefix_reader(name)?),
                                };
                                reader.visit(
                                    schema,
                                    &[value],
                                    cancel,
                                    scan_projection.as_deref(),
                                    &mut |row| {
                                        let more = emit(row)?;
                                        stopped = !more;
                                        Ok(more)
                                    },
                                )?;
                                Ok(!stopped)
                            };
                            if subqueries.for_each_integer_in_key(
                                candidate.query,
                                context,
                                Some(schema),
                                &mut visit,
                            )? {
                                return Ok(());
                            }
                        }
                        let column_prune =
                            select.selection.as_ref().map_or_else(Vec::new, |expr| {
                                crate::expr::CompiledFilter::column_prune_expr(
                                    expr, schema, context,
                                )
                            });
                        let primary = crate::expr::primary_key_prefix(
                            select.selection.as_ref(),
                            schema,
                            context,
                        );
                        if let Some(values) = primary
                            && view.temporary(name)?.is_none()
                        {
                            #[cfg(test)]
                            PRIMARY_PREFIX_LOOKUPS.with(|count| count.set(count.get() + 1));
                            view.for_each_primary_prefix(
                                name,
                                schema,
                                &values,
                                cancel,
                                scan_projection.as_deref(),
                                emit,
                            )
                        } else if let Some((prefilter, prefilter_projection, cache_key)) =
                            &storage_prefilter
                        {
                            let mut candidate = |row: &[Cell]| {
                                Ok(truth(prefilter.eval_with_prefilter(
                                    Some(schema),
                                    row,
                                    context,
                                )?)? != Some(false))
                            };
                            let reuse = if has_subquery(query) {
                                cache_key.as_ref().and_then(|key| {
                                    context
                                        .subqueries
                                        .map(|subqueries| crate::storage::ScanReuse {
                                            cache: subqueries.scan_cache(),
                                            key,
                                        })
                                })
                            } else {
                                None
                            };
                            scan_select_rows(
                                view,
                                name,
                                cancel,
                                crate::storage::RowScan {
                                    point: crate::expr::primary_key(
                                        select.selection.as_ref(),
                                        schema,
                                        context,
                                    ),
                                    ascending: order,
                                    projection: scan_projection.as_deref(),
                                    reuse,
                                    column_prune: &column_prune,
                                },
                                Some(crate::storage::ScanPrefilter {
                                    projection: prefilter_projection,
                                    filter: &mut candidate,
                                }),
                                emit,
                            )
                        } else if let Some(early_columns) = select
                            .selection
                            .as_ref()
                            .filter(|_| context.outer.is_none() && !has_subquery(query))
                            .and_then(|selection| early_scan_predicate(selection, schema, context))
                        {
                            let filter = crate::expr::CompiledFilter::compile_where(
                                select.selection.as_ref().unwrap(),
                                Some(schema),
                                context,
                            );
                            let mut early = |row: &[Cell]| {
                                Ok(truth(filter.eval(Some(schema), row, context)?)? == Some(true))
                            };
                            view.scan_rows_early(
                                name,
                                cancel,
                                crate::storage::RowScan {
                                    point: crate::expr::primary_key(
                                        select.selection.as_ref(),
                                        schema,
                                        context,
                                    ),
                                    ascending: order,
                                    projection: scan_projection.as_deref(),
                                    reuse: None,
                                    column_prune: &column_prune,
                                },
                                crate::storage::ScanPrefilter {
                                    projection: &early_columns,
                                    filter: &mut early,
                                },
                                emit,
                            )
                        } else {
                            scan_select_rows(
                                view,
                                name,
                                cancel,
                                crate::storage::RowScan {
                                    point: crate::expr::primary_key(
                                        select.selection.as_ref(),
                                        schema,
                                        context,
                                    ),
                                    ascending: order,
                                    projection: scan_projection.as_deref(),
                                    reuse: None,
                                    column_prune: &column_prune,
                                },
                                None,
                                emit,
                            )
                        }
                    }
                },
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
        let (rewritten, output, mut plan) =
            crate::aggregate::plan(query, schema.as_ref(), context, &labels)?;
        if column_scan
            && !plan.has_groups()
            && let Some(schema) = &schema
        {
            plan.bind_scan_counts(schema, &labels, analysis)?;
        } else if analysis.is_some() {
            return Err(Error::unsupported("expected a column table scan"));
        }
        let ordered_groups = ordered_storage
            && schema
                .as_ref()
                .is_some_and(|schema| plan.groups_follow_primary(schema));
        let batch_selection = select.selection.as_ref().map(|selection| {
            crate::expr::CompiledFilter::compile_where(selection, schema.as_ref(), context)
        });
        let plan_batch_support = schema
            .as_ref()
            .is_some_and(|schema| plan.batch_support(schema));
        let selection_batch_support = batch_selection.as_ref().is_none_or(|selection| {
            selection.batch_where_support()
                && (!selection.has_batch_subquery() || plan.has_groups())
        });
        let batch_enabled = batch_storage
            && context.candidate_primary_in.is_none()
            && !ordered_groups
            && plan_batch_support
            && selection_batch_support;
        #[cfg(test)]
        let batch_enabled = batch_enabled && !crate::exec_guard::batch_aggregate_disabled();
        let parallel_enabled =
            batch_storage && context.candidate_primary_in.is_none() && !ordered_groups;
        #[cfg(test)]
        let parallel_enabled = parallel_enabled && !crate::exec_guard::batch_aggregate_disabled();
        if crate::batch::telemetry_enabled() && !batch_enabled {
            let query_id = crate::batch::telemetry_query_id();
            eprintln!(
                "{{\"event\":\"batch_fallback\",\"query_id\":{query_id},\"batch_storage\":{batch_storage},\"ordered_groups\":{ordered_groups},\"plan_batch_support\":{plan_batch_support},\"selection_batch_support\":{selection_batch_support}}}"
            );
        }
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
                    if parallel_enabled
                        && context.outer.is_none()
                        && !has_subquery(query)
                        && let Some(selection) = select.selection.as_ref()
                        && let Some(schema) = schema.as_ref()
                        && let Some(columns) = plan.parallel_count_columns()
                        && columns.iter().all(Option::is_none)
                        && let Some(count) = crate::fulltext::run_count(
                            view,
                            batch_name.as_ref().unwrap(),
                            schema,
                            crate::bind::unparenthesized(selection),
                            context,
                        )?
                    {
                        let rows = plan.finish_parallel_counts(vec![count; columns.len()])?;
                        precheck(&rows)?;
                        for row in rows {
                            if !emit(row)? {
                                break;
                            }
                        }
                        return Ok(());
                    }
                    // Scalar safe filtering does not require vector predicate support.
                    // Failure retries through the original sequential path.
                    if batch_storage
                        && !ordered_groups
                        && context.candidate_primary_in.is_none()
                        && context.outer.is_none()
                        && !has_subquery(query)
                        && !crate::batch::telemetry_enabled()
                        && std::env::var_os("MORS_BATCH_OPERATOR_TRACE").is_none()
                        && let Some(selection) = select.selection.as_ref()
                        && let Some(schema_ref) = schema.as_ref()
                        && let Some(predicate) =
                            ParallelPredicate::new(selection, schema_ref, context)
                        && let Some(input) =
                            plan.parallel_aggregate_input(schema_ref, true, context)
                        && let Some(state) = view.parallel_aggregate(
                            batch_name.as_ref().unwrap(),
                            schema_ref,
                            cancel,
                            &input.projection,
                            &crate::aggregate::AggregateReducer {
                                plan: &plan,
                                input: &input,
                            },
                            Some(&predicate),
                        )?
                    {
                        let rows = plan.finish_parallel_aggregates(state, cancel)?;
                        precheck(&rows)?;
                        for row in rows {
                            if !emit(row)? {
                                break;
                            }
                        }
                        return Ok(());
                    }
                    if !batch_enabled
                        && select.selection.is_none()
                        && parallel_enabled
                        && !crate::batch::telemetry_enabled()
                        && std::env::var_os("MORS_BATCH_OPERATOR_TRACE").is_none()
                        && context.outer.is_none()
                        && !has_subquery(query)
                        && let Some(schema_ref) = schema.as_ref()
                        && let Some(input) =
                            plan.parallel_aggregate_input(schema_ref, false, context)
                        && let Some(state) = view.parallel_aggregate(
                            batch_name.as_ref().unwrap(),
                            schema_ref,
                            cancel,
                            &input.projection,
                            &crate::aggregate::AggregateReducer {
                                plan: &plan,
                                input: &input,
                            },
                            None::<&ParallelPredicate>,
                        )?
                    {
                        let rows = plan.finish_parallel_aggregates(state, cancel)?;
                        precheck(&rows)?;
                        for row in rows {
                            if !emit(row)? {
                                break;
                            }
                        }
                        return Ok(());
                    }
                    #[cfg(test)]
                    if !batch_enabled
                        && !crate::exec_guard::batch_aggregate_disabled()
                        && !ordered_groups
                        && batch_storage
                    {
                        crate::exec_guard::record_batch_agg_fallback();
                    }
                    if batch_enabled {
                        let name = batch_name.as_ref().unwrap();
                        let schema_ref = schema.as_ref().unwrap();
                        let telemetry = crate::batch::telemetry_enabled();
                        let started = telemetry.then(std::time::Instant::now);
                        let mut filter_time = std::time::Duration::ZERO;
                        let mut update_time = std::time::Duration::ZERO;
                        let mut input_batches = 0usize;
                        let mut input_rows = 0usize;
                        let mut selected_rows = 0usize;
                        let column_prune =
                            batch_selection.as_ref().map_or_else(Vec::new, |filter| {
                                filter.column_prune(schema_ref, context)
                            });
                        let early_columns = select
                            .selection
                            .as_ref()
                            .filter(|_| context.outer.is_none() && !has_subquery(query))
                            .and_then(|selection| {
                                early_scan_predicate(selection, schema_ref, context)
                            });
                        if !telemetry
                            && std::env::var_os("MORS_BATCH_OPERATOR_TRACE").is_none()
                            && select.selection.is_none()
                            && context.outer.is_none()
                            && !has_subquery(query)
                            && let Some(input) =
                                plan.parallel_aggregate_input(schema_ref, false, context)
                            && let Some(state) = view.parallel_aggregate(
                                name,
                                schema_ref,
                                cancel,
                                &input.projection,
                                &crate::aggregate::AggregateReducer {
                                    plan: &plan,
                                    input: &input,
                                },
                                None::<&ParallelPredicate>,
                            )?
                        {
                            let rows = plan.finish_parallel_aggregates(state, cancel)?;
                            precheck(&rows)?;
                            for row in rows {
                                if !emit(row)? {
                                    break;
                                }
                            }
                            return Ok(());
                        }
                        if !telemetry
                            && std::env::var_os("MORS_BATCH_OPERATOR_TRACE").is_none()
                            && select.selection.is_none()
                            && context.outer.is_none()
                            && !has_subquery(query)
                            && let Some((groups, columns)) = plan.parallel_group_counts(schema_ref)
                            && let Some(state) = view.parallel_group_count(
                                name,
                                schema_ref,
                                cancel,
                                &groups,
                                &columns,
                                &crate::aggregate::CountGroupReducer {
                                    groups: &groups,
                                    columns: &columns,
                                },
                            )?
                        {
                            let rows = plan.finish_parallel_groups(state)?;
                            precheck(&rows)?;
                            for row in rows {
                                if !emit(row)? {
                                    break;
                                }
                            }
                            return Ok(());
                        }
                        if !telemetry
                            && std::env::var_os("MORS_BATCH_OPERATOR_TRACE").is_none()
                            && select.selection.is_none()
                            && context.outer.is_none()
                            && !has_subquery(query)
                            && let Some(columns) = plan.parallel_count_columns()
                            && let Some(counts) =
                                view.parallel_count(name, schema_ref, cancel, &columns)?
                        {
                            let rows = plan.finish_parallel_counts(counts)?;
                            precheck(&rows)?;
                            for row in rows {
                                if !emit(row)? {
                                    break;
                                }
                            }
                            return Ok(());
                        }
                        if plan.has_groups() || plan.vector_batch_support() {
                            let result = plan.execute_group_batches(
                                |input| {
                                    let mut early_filter = |row: &[Cell]| {
                                        Ok(truth(batch_selection.as_ref().unwrap().eval(
                                            Some(schema_ref),
                                            row,
                                            EvalContext {
                                                fulltext_filter: true,
                                                ..context
                                            },
                                        )?)? == Some(true))
                                    };
                                    view.for_each_batch_filtered(
                                        name,
                                        schema_ref,
                                        cancel,
                                        batch_projection.as_deref(),
                                        &|zones, integers| {
                                            batch_selection.as_ref().is_none_or(|f| {
                                                f.may_match_block(
                                                    zones, integers, schema_ref, context,
                                                )
                                            })
                                        },
                                        &column_prune,
                                        early_columns.as_ref().map(|projection| {
                                            crate::storage::ScanPrefilter {
                                                projection,
                                                filter: &mut early_filter,
                                            }
                                        }),
                                        &mut |batch| {
                                            let selected = if let Some(selection) = &batch_selection
                                            {
                                                selection.select_batch(
                                                    &batch,
                                                    Some(schema_ref),
                                                    EvalContext {
                                                        fulltext_filter: true,
                                                        ..context
                                                    },
                                                )?
                                            } else {
                                                (0..batch.rows() as u32).collect()
                                            };
                                            input(&batch, &selected)
                                        },
                                    )
                                },
                                schema_ref,
                                context,
                                cancel,
                            );
                            match result {
                                Ok(rows) => {
                                    precheck(&rows)?;
                                    for row in rows {
                                        if !emit(row)? {
                                            break;
                                        }
                                    }
                                    return Ok(());
                                }
                                Err(error) if error.code == 1037 => {
                                    #[cfg(test)]
                                    {
                                        crate::aggregate::GROUP_BATCH_FALLBACK_TRACE
                                            .with(|trace| trace.set(trace.get() + 1));
                                        crate::exec_guard::record_batch_agg_fallback();
                                    }
                                    if std::env::var_os("MORS_BATCH_OPERATOR_TRACE").is_some() {
                                        eprintln!(
                                            "batch_group_fallback reason=resource_or_unsupported_batch"
                                        );
                                    }
                                    // No rows have been emitted. Re-read the same view through
                                    // the existing external aggregate and its spill budget.
                                }
                                Err(error) => return Err(error),
                            }
                        } else {
                            let rows = plan.execute_batch_with(
                                |input| {
                                    let mut early_filter = |row: &[Cell]| {
                                        Ok(truth(batch_selection.as_ref().unwrap().eval(
                                            Some(schema_ref),
                                            row,
                                            EvalContext {
                                                fulltext_filter: true,
                                                ..context
                                            },
                                        )?)? == Some(true))
                                    };
                                    view.for_each_batch_filtered(
                                        name,
                                        schema_ref,
                                        cancel,
                                        batch_projection.as_deref(),
                                        &|zones, integers| {
                                            batch_selection.as_ref().is_none_or(|f| {
                                                f.may_match_block(
                                                    zones, integers, schema_ref, context,
                                                )
                                            })
                                        },
                                        &column_prune,
                                        early_columns.as_ref().map(|projection| {
                                            crate::storage::ScanPrefilter {
                                                projection,
                                                filter: &mut early_filter,
                                            }
                                        }),
                                        &mut |batch| {
                                            input_batches += 1;
                                            input_rows += batch.rows();
                                            let filtering = telemetry.then(std::time::Instant::now);
                                            let selected = if let Some(selection) = &batch_selection
                                            {
                                                let predicate = EvalContext {
                                                    fulltext_filter: true,
                                                    ..context
                                                };
                                                selection.select_batch(
                                                    &batch,
                                                    Some(schema_ref),
                                                    predicate,
                                                )?
                                            } else {
                                                (0..batch.rows() as u32).collect()
                                            };
                                            if let Some(filtering) = filtering {
                                                filter_time += filtering.elapsed();
                                            }
                                            selected_rows += selected.len();
                                            let updating = telemetry.then(std::time::Instant::now);
                                            let mut accepting = true;
                                            for row in selected {
                                                if !input(crate::batch::RowRef::Batch(
                                                    batch.row(row as usize),
                                                ))? {
                                                    accepting = false;
                                                    break;
                                                }
                                            }
                                            if let Some(updating) = updating {
                                                update_time += updating.elapsed();
                                            }
                                            if !accepting {
                                                return Ok(false);
                                            }
                                            Ok(true)
                                        },
                                    )
                                },
                                schema.as_ref(),
                                context,
                                cancel,
                            )?;
                            #[cfg(test)]
                            crate::exec_guard::record_batch_agg_batches(input_batches);
                            if crate::batch::telemetry_enabled() {
                                let query_id = crate::batch::telemetry_query_id();
                                eprintln!(
                                    "{{\"event\":\"batch_aggregate\",\"query_id\":{query_id},\"table\":{name:?},\"input_batches\":{input_batches},\"input_rows\":{input_rows},\"selected_rows\":{selected_rows},\"output_groups\":{},\"filter_ms\":{:.3},\"aggregate_update_ms\":{:.3},\"aggregate_total_ms\":{:.3}}}",
                                    rows.len(),
                                    filter_time.as_secs_f64() * 1000.0,
                                    update_time.as_secs_f64() * 1000.0,
                                    started.unwrap().elapsed().as_secs_f64() * 1000.0,
                                );
                            }
                            precheck(&rows)?;
                            for row in rows {
                                if !emit(row)? {
                                    break;
                                }
                            }
                            return Ok(());
                        }
                    }
                    if ordered_groups {
                        return plan.for_each_with(
                            |source| input(Some(true), false, source, &|_| Ok(())),
                            schema.as_ref(),
                            select.selection.as_ref(),
                            context,
                            cancel,
                            true,
                            &mut |row| {
                                precheck(std::slice::from_ref(&row))?;
                                emit(row)
                            },
                        );
                    }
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
        let default_json_width = field.kind == Kind::Json
            && expression.is_some_and(|expr| {
                matches!(crate::bind::unparenthesized(expr), Expr::Function(f) if {
                    let name = f.name.to_string().to_ascii_lowercase();
                    crate::json::is_constructor(&name)
                        || crate::json::Modifier::for_function(&name).is_some()
                })
            });
        match (&field.kind, direct) {
            (Kind::Json, false) if !default_json_width => column.length = Some(u32::MAX as usize),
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
    if !crate::window::needed(query) {
        return select_rows_without_window(
            query,
            schema,
            context,
            cancel,
            prepare,
            ordered_source,
            charge_result,
            sink,
            input,
        );
    }
    let (rewritten, windowed, plan) = crate::window::plan(query, schema.as_ref(), context)?;
    select_rows_without_window(
        &rewritten,
        Some(windowed),
        context,
        cancel,
        prepare,
        false,
        charge_result,
        sink,
        |_, _, emit, precheck| {
            let mut rows = Vec::new();
            let mut bytes = 0usize;
            input(
                None,
                true,
                &mut |(source, row)| {
                    check_cancel(cancel)?;
                    if let Some(selection) = plan.selection() {
                        let predicate = EvalContext {
                            fulltext_filter: true,
                            ..context
                        };
                        if truth(eval(selection, Some(plan.source()), &row, predicate)?)?
                            != Some(true)
                        {
                            return Ok(true);
                        }
                    }
                    crate::window::charge(&mut bytes, &row)?;
                    rows.push((source, row));
                    Ok(true)
                },
                &|_| Ok(()),
            )?;
            precheck(&rows)?;
            for row in plan.execute(rows, &mut bytes, context, cancel)? {
                if !emit(row)? {
                    break;
                }
            }
            Ok(())
        },
    )
}

#[allow(clippy::too_many_arguments)]
fn select_rows_without_window<F>(
    query: &Query,
    schema: Option<Schema>,
    context: EvalContext<'_>,
    cancel: &AtomicBool,
    prepare: bool,
    ordered_source: bool,
    _charge_result: bool,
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
    // An expanded wildcard refers to input positions, even when multiple
    // columns in a materialized set have the same display name.
    let mut wildcard_sources = Vec::new();
    let mut columns = Vec::new();
    let mut fields = Vec::new();
    for projection in &select.projection {
        match projection {
            SelectItem::Wildcard(options) if *options == WildcardAdditionalOptions::default() => {
                for (index, field) in schema
                    .as_ref()
                    .ok_or_else(crate::bind::no_tables_used)?
                    .fields
                    .iter()
                    .enumerate()
                {
                    wildcard_sources.push(Some(index));
                    expressions.push(Expr::Identifier(Ident::new(&field.name)));
                    columns.push(field.result_column(field.name.clone()));
                    fields.push(Field {
                        origin_name: None,
                        name: field.name.clone(),
                        kind: field.kind.clone(),
                        nullable: field.nullable,
                        auto_increment: false,
                        float_display: field.float_display,
                        sequence_slot: None,
                        default: field.default.clone(),
                        on_update: None,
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
                let boolean_variable = crate::variables::boolean_label(e);
                let variable = boolean_variable
                    .clone()
                    .or_else(|| crate::variables::protected_databases_label(e));
                let policy_variable = crate::variables::password_policy_label(e);
                // MO's appendSelectList strips the outer parentheses
                // when generating an unnamed projection's heading.
                let heading = crate::bind::unparenthesized(e);
                let session_integer = crate::variables::session_integer_label(heading);
                let name = match projection {
                    SelectItem::ExprWithAlias { alias, .. } => alias.value.clone(),
                    _ => variable
                        .clone()
                        .or_else(|| policy_variable.clone())
                        .or_else(|| session_integer.clone())
                        .unwrap_or_else(|| labels::expression(heading)),
                };
                let source_field = match heading {
                    Expr::Identifier(name) => schema.as_ref().and_then(|schema| {
                        let index = crate::schema::field_index(schema, &name.value).ok()?;
                        schema.fields.get(index)
                    }),
                    _ => None,
                };
                let field = Field {
                    origin_name: None,
                    name: name.clone(),
                    kind: kind.clone(),
                    nullable: source_field.is_none_or(|field| field.nullable),
                    auto_increment: false,
                    float_display: source_field.and_then(|field| field.float_display),
                    sequence_slot: None,
                    default: source_field.and_then(|field| field.default.clone()),
                    on_update: None,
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
                if boolean_variable.is_some() {
                    column.kind = "system_bool".into();
                } else if policy_variable.is_some() || session_integer.is_some() {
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
                } else if vector_metric(e) {
                    column.kind = "vector_metric".into();
                } else if matches!(e, Expr::Function(f) if f.name.to_string().eq_ignore_ascii_case("database"))
                {
                    column.kind = "varchar".into();
                }
                fields.push(field);
                columns.push(column);
                wildcard_sources.push(None);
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
    let mut order_sources = Vec::new();
    if let Some(order) = &query.order_by {
        for item in &order.exprs {
            if item.with_fill.is_some() {
                return Err(Error::unsupported("ORDER BY WITH FILL is not implemented"));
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
                && matches!(&item.expr, Expr::Value(value) if !matches!(value, Value::Number(..)))
            {
                return Err(Error::new(
                    1149,
                    "42000",
                    "SQL syntax error: unsupported constant in ORDER BY",
                ));
            }
            let ordinal = crate::bind::order_position(&item.expr, expressions.len())?;
            let source = ordinal.and_then(|i| wildcard_sources[i]);
            order_sources.push(source);
            let expression = if let Some(index) = ordinal {
                expressions[index].clone()
            } else {
                let projected = if let Expr::Identifier(name) = &item.expr {
                    crate::bind::resolve_order_identifier(&select.projection, name)?
                } else {
                    None
                };
                projected.unwrap_or_else(|| {
                    crate::bind::expand_select_aliases(
                        &item.expr,
                        &select.projection,
                        schema.as_ref(),
                        crate::bind::SelectAliasMode::BeforeColumns,
                    )
                })
            };
            let order_kind = match source {
                Some(index) => schema.as_ref().expect("wildcard source").fields[index]
                    .kind
                    .clone(),
                None => validate_expr_in(&expression, schema.as_ref(), context)?,
            };
            if order_kind == Kind::Json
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
            orders.push(SortKey::new(expression, item.asc, item.nulls_first));
        }
    }
    // MO turns each direct MATCH into an inner join and, without an explicit
    // sort, orders filter scores before distinct projection scores.
    if query.order_by.is_none() {
        if let Some(selection) = &select.selection
            && crate::fulltext::is_projection(selection)
        {
            orders.push(SortKey::new(selection.clone(), Some(false), None));
        }
        for expression in &expressions {
            if crate::fulltext::is_projection(expression)
                && !orders.iter().any(|existing| {
                    crate::aggregate::normalized(&existing.expression)
                        == crate::aggregate::normalized(expression)
                })
            {
                orders.push(SortKey::new(expression.clone(), Some(false), None));
            }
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
        foreign_keys: vec![],
        sequence: None,
        created_time: None,
        comment: String::new(),
        view: false,
    };
    let lock_root = context.lock_trace.filter(|_| !query.locks.is_empty());
    if prepare || limit == 0 {
        return Ok((
            Reply {
                columns,
                result_schema: Some(output.clone()),
                ..Default::default()
            },
            output,
        ));
    }
    let compiled_selection = select.selection.as_ref().map(|selection| {
        if select.from.len() == 1
            && select.from[0].joins.is_empty()
            && matches!(
                select.from[0].relation,
                TableFactor::Table { args: None, .. }
            )
        {
            crate::expr::CompiledFilter::compile_where(selection, schema.as_ref(), context)
        } else {
            crate::expr::CompiledFilter::compile(selection, schema.as_ref(), context)
        }
    });
    // DISTINCT computes its keys; ordinal ordering also retains projection evaluation.
    let output_needed = !context.exists_only
        || distinct
        || query.order_by.as_ref().is_some_and(|order| {
            order
                .exprs
                .iter()
                .any(|item| matches!(&item.expr, Expr::Value(Value::Number(..))))
        });
    let arithmetic = expressions
        .iter()
        .map(|expr| crate::expr::SignedArithmetic::compile(expr, schema.as_ref(), context))
        .collect::<Vec<_>>();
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
            let Expr::Identifier(name) = &orders[0].expression else {
                return None;
            };
            (crate::schema::field_index(schema, &name.value).ok()? == primary)
                .then_some(orders[0].direction.ascending)
        })
    } else {
        None
    };
    let ordered = scan_order.is_some();
    let take = usize::try_from(take).unwrap_or(usize::MAX);
    let offset_rows = usize::try_from(offset).unwrap_or(usize::MAX);
    let mut sorter = RowOrder::new(
        if ordered {
            Vec::new()
        } else {
            orders.iter().map(|order| order.direction).collect()
        },
        take,
        context.spill_budget.cloned().unwrap_or_default(),
    );
    let mut seen: BTreeSet<Vec<crate::keys::EqualityKey>> = BTreeSet::new();
    let mut distinct_bytes = 0usize;
    let mut distinct_spill: Option<ExternalRowDistinct> = None;
    let mut distinct_seq = 0u64;
    let mut matched = 0u64;
    let mut returned = 0u64;
    let mut reply_rows = Vec::new();
    let mut sink = sink;
    input(
        scan_order,
        split_possible,
        &mut |(key, input)| {
            check_cancel(cancel)?;
            if let Some(selection) = &compiled_selection {
                let predicate = EvalContext {
                    fulltext_filter: true,
                    ..context
                };
                if truth(selection.eval_with_prefilter(schema.as_ref(), &input, predicate)?)?
                    != Some(true)
                {
                    return Ok(true);
                }
            }
            if let Some(trace) = lock_root {
                trace.record(&key)?;
                if (orders.is_empty() || ordered) && returned >= limit {
                    return Ok(true);
                }
            }
            let read_source = |index: usize| {
                input
                    .get(index)
                    .cloned()
                    .ok_or_else(|| bad("invalid row for column reference"))
            };
            let row = if output_needed {
                expressions
                    .iter()
                    .zip(&arithmetic)
                    .zip(&wildcard_sources)
                    .map(|((e, plan), source)| match (source, plan) {
                        (Some(index), _) => read_source(*index),
                        (_, Some(plan)) => plan.eval(&input),
                        _ => eval(e, schema.as_ref(), &input, context),
                    })
                    .collect::<Result<Row>>()?
            } else {
                Vec::new()
            };
            if expressions.iter().zip(&row).any(|(expression, value)| {
                crate::fulltext::is_projection(expression) && *value == Cell::Null
            }) {
                return Ok(true);
            }
            let keys = orders
                .iter()
                .enumerate()
                .map(|(i, order)| match order_sources.get(i) {
                    Some(Some(index)) => read_source(*index),
                    _ => eval(&order.expression, schema.as_ref(), &input, context),
                })
                .collect::<Result<Row>>()?;
            if distinct {
                let key = row
                    .iter()
                    .map(crate::keys::equality_key)
                    .collect::<Result<Vec<_>>>()?;
                if let Some(spiller) = distinct_spill.as_mut() {
                    distinct_seq = distinct_seq.saturating_add(1);
                    spiller.push_candidate(&key, &row, &keys, distinct_seq, cancel)?;
                    return Ok(true);
                }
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
                if distinct_bytes > distinct_memory_limit() {
                    let mut spiller =
                        ExternalRowDistinct::new(context.spill_budget.cloned().unwrap_or_default());
                    for emitted in std::mem::take(&mut seen) {
                        spiller.push_emitted_key(&emitted, cancel)?;
                    }
                    distinct_seq = matched.saturating_add(1);
                    spiller.push_candidate(&key, &row, &keys, distinct_seq, cancel)?;
                    distinct_spill = Some(spiller);
                    return Ok(true);
                }
                seen.insert(key);
            }
            let mut row = row;
            if context.lock_trace.is_some() && lock_root.is_none() {
                row.push(Cell::Text(key));
            }
            let more = accept_post_distinct_row(
                row,
                keys,
                None,
                orders.is_empty() || ordered,
                offset,
                limit,
                cancel,
                &mut matched,
                &mut returned,
                &mut reply_rows,
                sink.as_deref_mut(),
                &mut sorter,
            )?;
            Ok(more || lock_root.is_some())
        },
        &precheck,
    )?;
    if let Some(spiller) = distinct_spill {
        spiller.for_each_deduped(cancel, |row, keys, sequence| {
            accept_post_distinct_row(
                row,
                keys,
                Some(sequence),
                orders.is_empty() || ordered,
                offset,
                limit,
                cancel,
                &mut matched,
                &mut returned,
                &mut reply_rows,
                sink.as_deref_mut(),
                &mut sorter,
            )
        })?;
    }
    let ordered_rows = sorter.into_rows(cancel)?;
    let mut deliver = |row: Row| {
        if let Some(sink) = sink.as_deref_mut() {
            sink(row)
        } else {
            reply_rows.push(row);
            Ok(true)
        }
    };
    for row in ordered_rows.into_iter().skip(offset_rows) {
        if !deliver(row)? {
            break;
        }
    }
    Ok((
        Reply {
            columns,
            rows: reply_rows,
            result_schema: Some(output.clone()),
            ..Default::default()
        },
        output,
    ))
}

#[allow(clippy::too_many_arguments)]
fn accept_post_distinct_row(
    row: Row,
    keys: Row,
    override_sequence: Option<u64>,
    stream_direct: bool,
    offset: u64,
    limit: u64,
    cancel: &AtomicBool,
    matched: &mut u64,
    returned: &mut u64,
    reply_rows: &mut Vec<Row>,
    sink: Option<&mut RowSink<'_>>,
    sorter: &mut RowOrder,
) -> Result<bool> {
    if *matched < offset && stream_direct {
        *matched = matched.saturating_add(1);
        return Ok(true);
    }
    *matched = matched.saturating_add(1);
    let sequence = override_sequence.unwrap_or(*matched);
    if stream_direct {
        if *returned >= limit {
            return Ok(false);
        }
        let more = if let Some(sink) = sink {
            sink(row)?
        } else {
            reply_rows.push(row);
            true
        };
        *returned = returned.saturating_add(1);
        return Ok(more && *returned < limit);
    }
    sorter.push(row, keys, sequence, cancel)?;
    Ok(true)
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
            columns: vec![true],
            prune: Vec::new(),
        };
        predicate.nodes[0] = IntegerPredicateNode::CompareDate {
            column: 0,
            literal: crate::batch::canonical_date_days("2020-01-01").unwrap(),
            op: IntegerComparison::Lt,
            reversed: false,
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
            columns: vec![true, true],
            prune: Vec::new(),
        };
        predicate.nodes[0] = IntegerPredicateNode::Compare {
            column: 0,
            literal: 0,
            op: IntegerComparison::Gt,
            reversed: false,
        };
        predicate.nodes[1] = IntegerPredicateNode::Compare {
            column: 1,
            literal: 0,
            op: IntegerComparison::Eq,
            reversed: false,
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
}
