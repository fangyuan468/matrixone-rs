use std::collections::{BTreeSet, HashMap, HashSet};
use std::ops::ControlFlow;

use sqlparser::ast::{
    BinaryOperator, CastKind, DataType, DateTimeField, Expr, FunctionArg, FunctionArgExpr,
    FunctionArguments, Ident, UnaryOperator, Value, Visit, Visitor, visit_expressions,
};

use super::{
    slots::{InternalRef, detached_probe},
    syntax::{contains_aggregate, is_aggregate_name, is_distinct_function, simple_function_args},
};
use crate::{
    batch::{SlotId, TypedScalar},
    context::EvalContext,
    execute::expression::{
        BoundExpr, BoundPredicate, FallbackSource, MatchAgainstExpr, NativeScalarFunc,
        ScalarFallbackExpr, calendar_text_comparison, canonical_atom,
    },
    execute::subquery::{SubqueryBinding, SubqueryMode, same_hash_domain},
    keys::ComparisonOp,
    string_functions::TextUnary,
    types::{Cell, Error, Kind, Result, Schema},
};

pub(super) fn slot_index(expr: &Expr) -> Option<usize> {
    InternalRef::join_slot(expr)
}

pub(super) fn outer_slot_index(expr: &Expr) -> Option<usize> {
    InternalRef::outer_slot(expr)
}

pub(super) fn placeholder_index(expr: &Expr, prefix: &str) -> Option<usize> {
    let Expr::Value(Value::Placeholder(tag)) = crate::bind::unparenthesized(expr) else {
        return None;
    };
    tag.strip_prefix(prefix)?.parse().ok()
}

pub(super) fn expr_has_column_or_subquery(expr: &Expr) -> bool {
    visit_expressions(expr, |node| match node {
        Expr::Identifier(_)
        | Expr::CompoundIdentifier(_)
        | Expr::Subquery(_)
        | Expr::InSubquery { .. }
        | Expr::Exists { .. }
        | Expr::Value(Value::Placeholder(_)) => ControlFlow::Break(()),
        _ => ControlFlow::Continue(()),
    })
    .is_break()
}

pub(super) fn cell_to_ast(cell: &Cell) -> Option<Expr> {
    Some(match cell {
        Cell::Null => Expr::Value(Value::Null),
        Cell::Int(v) => {
            if *v < 0 {
                Expr::UnaryOp {
                    op: UnaryOperator::Minus,
                    expr: Box::new(Expr::Value(Value::Number(
                        v.unsigned_abs().to_string(),
                        false,
                    ))),
                }
            } else {
                Expr::Value(Value::Number(v.to_string(), false))
            }
        }
        Cell::UInt(_) | Cell::Float(_) => return None,
        Cell::Decimal(s) => {
            if !s.contains('.') {
                return None;
            }
            if let Some(rest) = s.strip_prefix('-') {
                Expr::UnaryOp {
                    op: UnaryOperator::Minus,
                    expr: Box::new(Expr::Value(Value::Number(rest.to_string(), false))),
                }
            } else {
                Expr::Value(Value::Number(s.clone(), false))
            }
        }
        Cell::Text(s) => Expr::Value(Value::SingleQuotedString(s.clone())),
        Cell::Date(s) => Expr::TypedString {
            data_type: DataType::Date,
            value: s.clone(),
        },
        _ => return None,
    })
}

/// Constants available before execution must be independent of the session
/// and bounded before invoking the scalar evaluator.
fn bounded_constant(expr: &Expr) -> bool {
    const MAX_NODES: usize = 64;
    const MAX_DEPTH: usize = 8;
    const MAX_LITERAL_BYTES: usize = 1024;

    struct Proof {
        nodes: usize,
        depth: usize,
        literal_bytes: usize,
    }

    impl Visitor for Proof {
        type Break = ();

        fn pre_visit_expr(&mut self, expr: &Expr) -> ControlFlow<()> {
            self.nodes += 1;
            self.depth += 1;
            if self.nodes > MAX_NODES || self.depth > MAX_DEPTH {
                return ControlFlow::Break(());
            }
            let allowed = match expr {
                Expr::Value(Value::Number(value, _) | Value::SingleQuotedString(value)) => {
                    self.literal_bytes += value.len();
                    self.literal_bytes <= MAX_LITERAL_BYTES
                }
                Expr::Value(Value::Null | Value::Boolean(_))
                | Expr::Nested(_)
                | Expr::Case { .. }
                | Expr::IsNull(_)
                | Expr::IsNotNull(_)
                | Expr::Between { .. }
                | Expr::InList { .. }
                | Expr::Trim { .. }
                | Expr::Substring { .. } => true,
                Expr::UnaryOp { op, .. } => {
                    matches!(
                        op,
                        UnaryOperator::Plus | UnaryOperator::Minus | UnaryOperator::Not
                    )
                }
                Expr::BinaryOp { op, .. } => matches!(
                    op,
                    BinaryOperator::Plus
                        | BinaryOperator::Minus
                        | BinaryOperator::Multiply
                        | BinaryOperator::Divide
                        | BinaryOperator::MyIntegerDivide
                        | BinaryOperator::Modulo
                        | BinaryOperator::BitwiseAnd
                        | BinaryOperator::BitwiseOr
                        | BinaryOperator::BitwiseXor
                        | BinaryOperator::Eq
                        | BinaryOperator::NotEq
                        | BinaryOperator::Lt
                        | BinaryOperator::LtEq
                        | BinaryOperator::Gt
                        | BinaryOperator::GtEq
                        | BinaryOperator::And
                        | BinaryOperator::Or
                ),
                Expr::Cast {
                    kind: CastKind::Cast,
                    data_type,
                    format: None,
                    ..
                } => {
                    crate::numeric_cast::target(data_type).is_some()
                        || crate::decimal::target(data_type).ok().flatten().is_some()
                }
                Expr::Ceil { .. } | Expr::Floor { .. } => true,
                Expr::Function(function) => {
                    let ([name], FunctionArguments::List(args)) =
                        (function.name.0.as_slice(), &function.args)
                    else {
                        return ControlFlow::Break(());
                    };
                    // Inspect modifiers structurally before the ordinary binder
                    // formats arguments, which can contain still-unchecked trees.
                    name.quote_style.is_none()
                        && name.value.len() <= 32
                        && !function.uses_odbc_syntax
                        && matches!(function.parameters, FunctionArguments::None)
                        && function.filter.is_none()
                        && function.null_treatment.is_none()
                        && function.over.is_none()
                        && function.within_group.is_empty()
                        && args.duplicate_treatment.is_none()
                        && args.clauses.is_empty()
                        && args.args.len() <= MAX_NODES
                        && args.args.iter().all(|arg| {
                            matches!(arg, FunctionArg::Unnamed(FunctionArgExpr::Expr(_)))
                        })
                        && uses_bounded_scalar(&name.value.to_ascii_lowercase())
                }
                _ => false,
            };
            if allowed {
                ControlFlow::Continue(())
            } else {
                ControlFlow::Break(())
            }
        }

        fn post_visit_expr(&mut self, _: &Expr) -> ControlFlow<()> {
            self.depth -= 1;
            ControlFlow::Continue(())
        }
    }

    expr.visit(&mut Proof {
        nodes: 0,
        depth: 0,
        literal_bytes: 0,
    })
    .is_continue()
}

fn uses_bounded_scalar(name: &str) -> bool {
    crate::scalar_math::supports(name)
        || crate::conditional::supports(name)
        || crate::string_functions::bounded_scalar(name)
        || matches!(name, "abs" | "sqrt" | "mod" | "isnull")
}

#[derive(Clone, Copy)]
enum ConstantFold {
    Bounded,
    Execution,
}

fn evaluate_constant(
    expr: &Expr,
    context: EvalContext<'_>,
    scope: ConstantFold,
) -> Option<TypedScalar> {
    if matches!(scope, ConstantFold::Execution) && context.binding_only {
        return None;
    }
    if !bounded_constant(expr)
        && (matches!(scope, ConstantFold::Bounded)
            || expr_has_column_or_subquery(expr)
            || contains_aggregate(expr)
            || crate::expr::contains_volatile_scalar(expr))
    {
        return None;
    }

    let cache = crate::context::EvaluationCache::default();
    let context = match scope {
        ConstantFold::Bounded => EvalContext {
            // A zero divisor has no session-independent scalar identity.
            division_by_zero_is_error: true,
            evaluation_cache: Some(&cache),
            ..context
        },
        ConstantFold::Execution => context,
    };
    let kind = crate::bind::validate_expr_in(expr, None, context).ok()?;
    let value = crate::expr::eval(expr, None, &[], context).ok()?;
    TypedScalar::new(kind, value).ok()
}

fn fold_constant_literal(
    expr: &Expr,
    context: EvalContext<'_>,
    scope: ConstantFold,
) -> Option<Expr> {
    if matches!(
        crate::bind::unparenthesized(expr),
        Expr::Value(_) | Expr::TypedString { .. }
    ) {
        return None;
    }
    let scalar = evaluate_constant(expr, context, scope)?;
    let literal = cell_to_ast(scalar.value())?;
    (crate::bind::validate_expr_in(&literal, None, context)
        .ok()
        .as_ref()
        == Some(scalar.kind()))
    .then_some(literal)
}

pub(super) fn comparison_constant(expr: &Expr, context: EvalContext<'_>) -> Option<Expr> {
    fold_constant_literal(expr, context, ConstantFold::Bounded)
}

pub(super) fn fold_constant_expr(
    expr: &Expr,
    expected: Option<&Kind>,
    context: EvalContext<'_>,
) -> Option<TypedScalar> {
    literal_scalar(expr, expected)
        .or_else(|| evaluate_constant(expr, context, ConstantFold::Execution))
}

pub(super) fn fold_constant_ast(expr: &mut Expr, context: EvalContext<'_>) {
    if context.binding_only {
        return;
    }
    if let Some(literal) = fold_constant_literal(expr, context, ConstantFold::Execution) {
        *expr = literal;
        return;
    }
    match expr {
        Expr::Nested(inner) => fold_constant_ast(inner, context),
        Expr::UnaryOp { expr: inner, .. }
        | Expr::IsNull(inner)
        | Expr::IsNotNull(inner)
        | Expr::Extract { expr: inner, .. } => fold_constant_ast(inner, context),
        Expr::BinaryOp { left, right, .. } => {
            fold_constant_ast(left, context);
            fold_constant_ast(right, context);
        }
        Expr::Between {
            expr: target,
            low,
            high,
            ..
        } => {
            fold_constant_ast(target, context);
            fold_constant_ast(low, context);
            fold_constant_ast(high, context);
        }
        Expr::InList {
            expr: target, list, ..
        } => {
            fold_constant_ast(target, context);
            for item in list {
                fold_constant_ast(item, context);
            }
        }
        Expr::Like { expr: target, .. } => fold_constant_ast(target, context),
        Expr::Case {
            operand,
            conditions,
            results,
            else_result,
        } => {
            if let Some(op) = operand {
                fold_constant_ast(op, context);
            }
            for c in conditions {
                fold_constant_ast(c, context);
            }
            for r in results {
                fold_constant_ast(r, context);
            }
            if let Some(e) = else_result {
                fold_constant_ast(e, context);
            }
        }
        _ => {}
    }
}

pub(super) fn split_conjuncts(expr: &Expr, out: &mut Vec<Expr>) {
    match crate::bind::unparenthesized(expr) {
        Expr::BinaryOp {
            left,
            op: BinaryOperator::And,
            right,
        } => {
            split_conjuncts(left, out);
            split_conjuncts(right, out);
        }
        other => out.push(other.clone()),
    }
}

pub(super) fn split_disjuncts(expr: &Expr, out: &mut Vec<Expr>) {
    match crate::bind::unparenthesized(expr) {
        Expr::BinaryOp {
            left,
            op: BinaryOperator::Or,
            right,
        } => {
            split_disjuncts(left, out);
            split_disjuncts(right, out);
        }
        other => out.push(other.clone()),
    }
}

pub(super) fn collect_slots(expr: &Expr, out: &mut BTreeSet<usize>) -> bool {
    collect_slots_with(expr, out, None)
}

pub(super) fn collect_slots_with(
    expr: &Expr,
    out: &mut BTreeSet<usize>,
    outer_out: Option<&mut BTreeSet<usize>>,
) -> bool {
    let mut query_depth = 0usize;
    struct SlotCollector<'a> {
        query_depth: &'a mut usize,
        out: &'a mut BTreeSet<usize>,
        outer_out: Option<&'a mut BTreeSet<usize>>,
    }
    impl sqlparser::ast::Visitor for SlotCollector<'_> {
        type Break = ();
        fn pre_visit_query(&mut self, _: &sqlparser::ast::Query) -> ControlFlow<()> {
            *self.query_depth += 1;
            ControlFlow::Continue(())
        }
        fn post_visit_query(&mut self, _: &sqlparser::ast::Query) -> ControlFlow<()> {
            *self.query_depth = self.query_depth.saturating_sub(1);
            ControlFlow::Continue(())
        }
        fn pre_visit_expr(&mut self, node: &Expr) -> ControlFlow<()> {
            if *self.query_depth > 0 {
                return ControlFlow::Continue(());
            }
            match node {
                Expr::MatchAgainst { columns, .. } => {
                    for col in columns {
                        if let Some(index) = crate::bind::columns::input_slot(col) {
                            self.out.insert(index);
                        }
                    }
                    ControlFlow::Continue(())
                }
                Expr::Identifier(id) => {
                    if let Some(index) = crate::bind::columns::input_slot(id) {
                        self.out.insert(index);
                        ControlFlow::Continue(())
                    } else if let Some(outer_set) = self.outer_out.as_deref_mut()
                        && let Some(index) = InternalRef::outer_slot_ident(id)
                    {
                        outer_set.insert(index);
                        ControlFlow::Continue(())
                    } else {
                        // The scalar binder resolves remaining names in the enclosing
                        // scope. They do not refer to slots in this input batch.
                        ControlFlow::Continue(())
                    }
                }
                _ => ControlFlow::Continue(()),
            }
        }
    }
    let flow = sqlparser::ast::Visit::visit(
        expr,
        &mut SlotCollector {
            query_depth: &mut query_depth,
            out,
            outer_out,
        },
    );
    flow.is_continue()
}

pub(super) fn supported_key_kind(kind: &Kind) -> bool {
    !matches!(kind, Kind::Json | Kind::Vector(_) | Kind::Vector64(_))
}

pub(super) fn remap_expr_to_local(expr: &Expr, base: usize, schema: &Schema) -> Option<Expr> {
    Some(match crate::bind::unparenthesized(expr) {
        Expr::Identifier(id) => {
            let global = crate::bind::columns::input_slot(id)?;
            let local = global.checked_sub(base)?;
            let field = schema.fields.get(local)?;
            Expr::Identifier(Ident::new(&field.name))
        }
        Expr::Value(_) | Expr::TypedString { .. } => {
            if InternalRef::subquery_slot(expr).is_some() {
                return None;
            }
            expr.clone()
        }
        Expr::UnaryOp { op, expr } => Expr::UnaryOp {
            op: *op,
            expr: Box::new(remap_expr_to_local(expr, base, schema)?),
        },
        Expr::BinaryOp { left, op, right } => Expr::BinaryOp {
            left: Box::new(remap_expr_to_local(left, base, schema)?),
            op: op.clone(),
            right: Box::new(remap_expr_to_local(right, base, schema)?),
        },
        Expr::Between {
            expr,
            negated,
            low,
            high,
        } => Expr::Between {
            expr: Box::new(remap_expr_to_local(expr, base, schema)?),
            negated: *negated,
            low: Box::new(remap_expr_to_local(low, base, schema)?),
            high: Box::new(remap_expr_to_local(high, base, schema)?),
        },
        Expr::InList {
            expr,
            list,
            negated,
        } => {
            let mut remapped = Vec::with_capacity(list.len());
            for item in list {
                remapped.push(remap_expr_to_local(item, base, schema)?);
            }
            Expr::InList {
                expr: Box::new(remap_expr_to_local(expr, base, schema)?),
                list: remapped,
                negated: *negated,
            }
        }
        Expr::MatchAgainst {
            columns,
            match_value,
            opt_search_modifier,
        } => {
            let columns = columns
                .iter()
                .map(|column| {
                    let global = crate::bind::columns::input_slot(column)?;
                    let field = schema.fields.get(global.checked_sub(base)?)?;
                    Some(Ident::new(&field.name))
                })
                .collect::<Option<Vec<_>>>()?;
            Expr::MatchAgainst {
                columns,
                match_value: match_value.clone(),
                opt_search_modifier: opt_search_modifier.clone(),
            }
        }
        Expr::Cast {
            kind,
            expr,
            data_type,
            format,
        } => Expr::Cast {
            kind: kind.clone(),
            expr: Box::new(remap_expr_to_local(expr, base, schema)?),
            data_type: data_type.clone(),
            format: format.clone(),
        },
        Expr::IsNull(inner) => Expr::IsNull(Box::new(remap_expr_to_local(inner, base, schema)?)),
        Expr::IsNotNull(inner) => {
            Expr::IsNotNull(Box::new(remap_expr_to_local(inner, base, schema)?))
        }
        Expr::Like {
            negated,
            any,
            expr,
            pattern,
            escape_char,
        } => Expr::Like {
            negated: *negated,
            any: *any,
            expr: Box::new(remap_expr_to_local(expr, base, schema)?),
            pattern: pattern.clone(),
            escape_char: escape_char.clone(),
        },
        Expr::Interval(interval) => {
            if expr_has_column_or_subquery(&interval.value) {
                return None;
            }
            expr.clone()
        }
        Expr::Extract {
            field,
            syntax,
            expr,
        } => Expr::Extract {
            field: field.clone(),
            syntax: syntax.clone(),
            expr: Box::new(remap_expr_to_local(expr, base, schema)?),
        },
        Expr::Substring {
            expr,
            substring_from,
            substring_for,
            special,
        } => Expr::Substring {
            expr: Box::new(remap_expr_to_local(expr, base, schema)?),
            substring_from: match substring_from.as_deref() {
                Some(f) => Some(Box::new(remap_expr_to_local(f, base, schema)?)),
                None => None,
            },
            substring_for: match substring_for.as_deref() {
                Some(l) => Some(Box::new(remap_expr_to_local(l, base, schema)?)),
                None => None,
            },
            special: *special,
        },
        Expr::Case {
            operand,
            conditions,
            results,
            else_result,
        } => {
            let operand = match operand.as_deref() {
                Some(op) => Some(Box::new(remap_expr_to_local(op, base, schema)?)),
                None => None,
            };
            let conditions = conditions
                .iter()
                .map(|c| remap_expr_to_local(c, base, schema))
                .collect::<Option<Vec<_>>>()?;
            let results = results
                .iter()
                .map(|r| remap_expr_to_local(r, base, schema))
                .collect::<Option<Vec<_>>>()?;
            let else_result = match else_result.as_deref() {
                Some(e) => Some(Box::new(remap_expr_to_local(e, base, schema)?)),
                None => None,
            };
            Expr::Case {
                operand,
                conditions,
                results,
                else_result,
            }
        }
        Expr::Function(f) => {
            let FunctionArguments::List(args) = &f.args else {
                return None;
            };
            if !args.clauses.is_empty()
                || args.duplicate_treatment.is_some()
                || is_aggregate_name(&f.name.to_string())
            {
                return None;
            }
            let mut next_args = args.clone();
            for arg in &mut next_args.args {
                let FunctionArg::Unnamed(FunctionArgExpr::Expr(e)) = arg else {
                    return None;
                };
                *e = remap_expr_to_local(e, base, schema)?;
            }
            let mut next_f = f.clone();
            next_f.args = FunctionArguments::List(next_args);
            Expr::Function(next_f)
        }
        _ => return None,
    })
}

/// `IN` constants are matched by canonical atom. A DECIMAL or DOUBLE literal
/// compared with FLOAT/FLOAT32 must use that float's rounding, or `0.1` misses
/// the stored single-precision value. Hash membership is valid only when the
/// probe and every normalized literal use the same key domain.
fn membership_literal(target: &Kind, kind: &Kind, cell: &Cell) -> Option<Cell> {
    if !matches!(target, Kind::Float | Kind::Float32) {
        return (target == kind || target.is_integer() && kind.is_integer()).then(|| cell.clone());
    }
    if matches!(kind, Kind::Decimal(..)) {
        return crate::numeric_cast::cast(cell.clone(), target).ok();
    }
    if *target == Kind::Float32 && *kind == Kind::Float {
        let Cell::Float(value) = cell else {
            return Some(cell.clone());
        };
        let rounded = *value as f32;
        if !rounded.is_finite() {
            return None;
        }
        return Some(Cell::Float(f64::from(rounded)));
    }
    match cell {
        Cell::Float(_) => Some(cell.clone()),
        Cell::Int(value) if value.unsigned_abs() <= (1 << 53) => Some(Cell::Float(*value as f64)),
        _ => None,
    }
}

pub(super) fn literal_scalar(expr: &Expr, expected: Option<&Kind>) -> Option<TypedScalar> {
    let expr = crate::bind::unparenthesized(expr);
    if let Some(kind) = expected
        && matches!(expr, Expr::Value(Value::Null))
    {
        return TypedScalar::new(kind.clone(), Cell::Null).ok();
    }
    if let Expr::TypedString { data_type, value } = expr {
        if matches!(data_type, DataType::Date) {
            let kind = Kind::Date;
            let cell = crate::temporal_conversion::unary(
                "DATE",
                Cell::Text(value.clone()),
                &Kind::Text,
                &crate::time_zone::TimeZone::utc(),
            )
            .ok()?;
            return TypedScalar::new(kind, cell).ok();
        }
        return None;
    }
    if let Expr::Value(Value::SingleQuotedString(s)) = expr
        && expected.is_some()
    {
        if matches!(expected, Some(Kind::Date)) {
            let cell = crate::temporal_conversion::unary(
                "DATE",
                Cell::Text(s.clone()),
                &Kind::Text,
                &crate::time_zone::TimeZone::utc(),
            )
            .ok()?;
            return TypedScalar::new(Kind::Date, cell).ok();
        }
        return TypedScalar::new(Kind::Text, Cell::Text(s.clone())).ok();
    }
    if let Some((kind, cell)) = crate::bind::projection_literal(expr).ok()? {
        return TypedScalar::new(kind, cell).ok();
    }
    match expr {
        Expr::Value(Value::Number(v, false)) if !v.contains(['.', 'e', 'E']) => {
            if let Ok(n) = v.parse::<i64>() {
                TypedScalar::new(Kind::Int, Cell::Int(n)).ok()
            } else if let Ok(n) = v.parse::<u64>() {
                TypedScalar::new(Kind::Uint64, Cell::UInt(n)).ok()
            } else {
                None
            }
        }
        Expr::Value(Value::Number(v, false)) if v.contains(['e', 'E']) => {
            let n = v.parse::<f64>().ok()?;
            n.is_finite()
                .then(|| TypedScalar::new(Kind::Float, Cell::Float(n)).ok())
                .flatten()
        }
        Expr::UnaryOp {
            op: UnaryOperator::Minus,
            expr: inner,
        } => match crate::bind::unparenthesized(inner) {
            Expr::Value(Value::Number(v, false)) if !v.contains(['.', 'e', 'E']) => {
                let n = format!("-{v}").parse::<i64>().ok()?;
                TypedScalar::new(Kind::Int, Cell::Int(n)).ok()
            }
            Expr::Value(Value::Number(v, false)) if v.contains(['e', 'E']) => {
                let n = format!("-{v}").parse::<f64>().ok()?;
                n.is_finite()
                    .then(|| TypedScalar::new(Kind::Float, Cell::Float(n)).ok())
                    .flatten()
            }
            _ => None,
        },
        _ => None,
    }
}

pub(super) struct FulltextSource {
    pub(super) table_name: Option<String>,
    pub(super) schema: Schema,
    pub(super) global_range: std::ops::Range<usize>,
}

pub(super) struct CompileEnv<'a> {
    pub(super) ivfflat_query: Option<(&'a sqlparser::ast::Query, Option<crate::sql::RankMode>)>,
    pub(super) context: EvalContext<'a>,
    pub(super) subqueries: &'a [SubqueryBinding],
    pub(super) fulltext_sources: &'a [FulltextSource],
    pub(super) binding_complete: bool,
}

pub(super) fn expr_has_raw_subquery(expr: &Expr) -> bool {
    let mut found = false;
    let _ = visit_expressions(expr, |node| {
        if matches!(
            node,
            Expr::Subquery(_) | Expr::InSubquery { .. } | Expr::Exists { .. }
        ) {
            found = true;
            return ControlFlow::Break(());
        }
        ControlFlow::Continue(())
    });
    found
}

pub(super) fn same_comparison_domain(l: &Kind, r: &Kind) -> bool {
    crate::expr::comparison_domain(l, r)
        .is_some_and(|domain| domain != crate::expr::ComparisonDomain::IntegerText)
}

pub(super) type CustomSlotLookup<'a> = dyn Fn(&Expr) -> Option<(SlotId, Kind)> + 'a;

pub(super) fn compile_bound_expr(
    expr: &Expr,
    slot_lookup: &dyn Fn(usize) -> Option<(SlotId, Kind)>,
    expected_kind: Option<&Kind>,
    cenv: &CompileEnv<'_>,
) -> Result<Option<BoundExpr>> {
    compile_bound_expr_with_custom(expr, slot_lookup, expected_kind, cenv, None)
}

fn compile_scalar_fallback(
    expr: &Expr,
    slot_lookup: &dyn Fn(usize) -> Option<(SlotId, Kind)>,
    cenv: &CompileEnv<'_>,
    custom: Option<&CustomSlotLookup<'_>>,
) -> Result<Option<BoundExpr>> {
    if contains_aggregate(expr) {
        return Ok(None);
    }
    let mut rewritten = expr.clone();
    let mut sources: Vec<FallbackSource> = Vec::new();
    let mut kinds: Vec<Kind> = Vec::new();
    let mut names: Vec<String> = Vec::new();
    let mut chunk_slots: HashMap<u16, String> = HashMap::new();
    let mut bind_error = None;

    let mut query_depth = 0usize;
    struct Rewrite<'a, 'b> {
        query_depth: &'a mut usize,
        cenv: &'a CompileEnv<'b>,
        custom: Option<&'a CustomSlotLookup<'a>>,
        slot_lookup: &'a dyn Fn(usize) -> Option<(SlotId, Kind)>,
        sources: &'a mut Vec<FallbackSource>,
        kinds: &'a mut Vec<Kind>,
        names: &'a mut Vec<String>,
        chunk_slots: &'a mut HashMap<u16, String>,
        bind_error: &'a mut Option<Error>,
    }
    impl sqlparser::ast::VisitorMut for Rewrite<'_, '_> {
        type Break = ();
        fn pre_visit_query(&mut self, _: &mut sqlparser::ast::Query) -> ControlFlow<()> {
            *self.query_depth += 1;
            ControlFlow::Continue(())
        }
        fn post_visit_query(&mut self, _: &mut sqlparser::ast::Query) -> ControlFlow<()> {
            *self.query_depth = self.query_depth.saturating_sub(1);
            ControlFlow::Continue(())
        }
        fn pre_visit_expr(&mut self, node: &mut Expr) -> ControlFlow<()> {
            if *self.query_depth > 0 {
                return ControlFlow::Continue(());
            }
            if matches!(
                node,
                Expr::Subquery(_) | Expr::InSubquery { .. } | Expr::Exists { .. }
            ) && self.cenv.context.subqueries.is_none()
            {
                return ControlFlow::Break(());
            }
            if matches!(node, Expr::Function(function) if function.over.is_some()) {
                return ControlFlow::Break(());
            }
            if InternalRef::is_subquery_or_corr(node) {
                return ControlFlow::Break(());
            }
            if let Some(lookup) = self.custom
                && let Some((slot, kind)) = lookup(node)
            {
                let name = self.chunk_slots.entry(slot.0).or_insert_with(|| {
                    let name = InternalRef::scalar_fallback_name(self.sources.len());
                    self.sources.push(FallbackSource::ChunkSlot(slot));
                    self.kinds.push(kind);
                    self.names.push(name.clone());
                    name
                });
                *node = Expr::Identifier(crate::bind::columns::bound_ident(name.as_str()));
                return ControlFlow::Continue(());
            }
            if let Some(global) = slot_index(node) {
                let Some((slot, kind)) = (self.slot_lookup)(global) else {
                    return ControlFlow::Break(());
                };
                let name = self.chunk_slots.entry(slot.0).or_insert_with(|| {
                    let name = InternalRef::scalar_fallback_name(self.sources.len());
                    self.sources.push(FallbackSource::ChunkSlot(slot));
                    self.kinds.push(kind);
                    self.names.push(name.clone());
                    name
                });
                *node = Expr::Identifier(crate::bind::columns::bound_ident(name.as_str()));
                return ControlFlow::Continue(());
            }
            if matches!(node, Expr::MatchAgainst { .. }) {
                match compile_match_against(node, self.slot_lookup, self.cenv, false) {
                    Ok(Some(bound)) => {
                        let name = InternalRef::scalar_fallback_name(self.sources.len());
                        self.kinds.push(bound.kind().clone());
                        self.sources
                            .push(FallbackSource::Expression(Box::new(bound)));
                        self.names.push(name.clone());
                        *node = Expr::Identifier(crate::bind::columns::bound_ident(name));
                        return ControlFlow::Continue(());
                    }
                    Ok(None) => return ControlFlow::Break(()),
                    Err(error) => {
                        *self.bind_error = Some(error);
                        return ControlFlow::Break(());
                    }
                }
            }
            if let Some((index, args)) = detached_probe(node) {
                let bound = match compile_subquery_probe(
                    index,
                    args,
                    self.slot_lookup,
                    self.cenv,
                    self.custom,
                ) {
                    Ok(Some(bound)) => bound,
                    Ok(None) => return ControlFlow::Break(()),
                    Err(error) => {
                        *self.bind_error = Some(error);
                        return ControlFlow::Break(());
                    }
                };
                let name = InternalRef::scalar_fallback_name(self.sources.len());
                self.kinds.push(bound.kind().clone());
                self.sources
                    .push(FallbackSource::Expression(Box::new(bound)));
                self.names.push(name.clone());
                *node = Expr::Identifier(crate::bind::columns::bound_ident(name));
            }
            ControlFlow::Continue(())
        }
    }
    let flow = sqlparser::ast::VisitMut::visit(
        &mut rewritten,
        &mut Rewrite {
            query_depth: &mut query_depth,
            cenv,
            custom,
            slot_lookup,
            sources: &mut sources,
            kinds: &mut kinds,
            names: &mut names,
            chunk_slots: &mut chunk_slots,
            bind_error: &mut bind_error,
        },
    );
    if let Some(error) = bind_error {
        return Err(error);
    }
    if flow.is_break() {
        return Ok(None);
    }
    if expr_has_raw_subquery(&rewritten) {
        return Ok(None);
    }
    let mut schema = crate::execute::schema(kinds);
    for (field, name) in schema.fields.iter_mut().zip(names) {
        field.name = name;
    }
    let kind = match crate::bind::validate_expr_in(
        &rewritten,
        Some(&schema),
        cenv.context.for_bound_slots(),
    ) {
        Ok(kind) => kind,
        Err(error) if cenv.binding_complete => return Err(error),
        Err(_) => return Ok(None),
    };
    Ok(Some(BoundExpr::ScalarFallback(Box::new(
        ScalarFallbackExpr {
            expr: rewritten,
            sources,
            schema,
            kind,
        },
    ))))
}

pub(super) fn compile_bound_expr_with_custom(
    expr: &Expr,
    slot_lookup: &dyn Fn(usize) -> Option<(SlotId, Kind)>,
    expected_kind: Option<&Kind>,
    cenv: &CompileEnv<'_>,
    custom: Option<&CustomSlotLookup<'_>>,
) -> Result<Option<BoundExpr>> {
    if let Some((index, args)) = detached_probe(expr) {
        return compile_subquery_probe(index, args, slot_lookup, cenv, custom);
    }
    if let Some(bound) = compile_match_against(expr, slot_lookup, cenv, false)? {
        return Ok(Some(bound));
    }
    if let Some(bound) = compile_bound_expr_fast(expr, slot_lookup, expected_kind, cenv, custom) {
        return Ok(Some(bound));
    }
    if matches!(
        crate::bind::unparenthesized(expr),
        Expr::BinaryOp {
            op: BinaryOperator::Eq
                | BinaryOperator::NotEq
                | BinaryOperator::Lt
                | BinaryOperator::LtEq
                | BinaryOperator::Gt
                | BinaryOperator::GtEq,
            ..
        } | Expr::Between { .. }
            | Expr::InList { .. }
    ) && let Some(predicate) = compile_bound_predicate_fast(expr, slot_lookup, cenv, custom)
        && predicate.uses_calendar_text()
    {
        let kind = if matches!(predicate, BoundPredicate::Between { .. }) {
            Kind::Bool
        } else {
            Kind::Int
        };
        return Ok(Some(BoundExpr::PredicateValue {
            predicate: Box::new(predicate),
            kind,
        }));
    }
    if let Some(bound) = compile_scalar_fallback(expr, slot_lookup, cenv, custom)? {
        return Ok(Some(bound));
    }
    if let Some(pred) = compile_logical_predicate(expr, slot_lookup, cenv, custom)? {
        return Ok(Some(BoundExpr::PredicateValue {
            predicate: Box::new(pred),
            kind: Kind::Int,
        }));
    }
    Ok(None)
}

fn compile_subquery_probe(
    index: usize,
    args: &[Expr],
    slot_lookup: &dyn Fn(usize) -> Option<(SlotId, Kind)>,
    cenv: &CompileEnv<'_>,
    custom: Option<&CustomSlotLookup<'_>>,
) -> Result<Option<BoundExpr>> {
    let Some(binding) = cenv.subqueries.get(index) else {
        return Ok(None);
    };
    let mut bound = Vec::with_capacity(args.len());
    for (index, arg) in args.iter().enumerate() {
        let right = index
            .checked_sub(binding.keys.len())
            .and_then(|index| binding.values.get(index));
        // A bare fractional literal is FLOAT in a membership comparison
        // against a floating column. Arithmetic contexts can instead infer
        // a fixed-point kind for the same token.
        if matches!(right, Some(Kind::Float | Kind::Float32))
            && matches!(
                crate::bind::unparenthesized(arg),
                Expr::Value(Value::Number(..))
            )
            && let Cell::Float(value) = crate::expr::eval(arg, None, &[], cenv.context)?
        {
            bound.push(BoundExpr::Const(TypedScalar::new(
                Kind::Float,
                Cell::Float(value),
            )?));
        } else if let Some(arg) =
            compile_bound_expr_with_custom(arg, slot_lookup, None, cenv, custom)?
        {
            bound.push(arg);
        } else {
            return Ok(None);
        }
    }
    let mut hashed = matches!(
        binding.mode,
        SubqueryMode::Compare {
            op: ComparisonOp::Eq,
            all: false,
            ..
        }
    );
    if matches!(binding.mode, SubqueryMode::Compare { .. }) {
        let offset = binding.keys.len();
        for (n, (arg, right)) in bound[offset..].iter().zip(&binding.values).enumerate() {
            let left = arg.kind();
            let ast = &args[offset + n];
            if binding.in_predicate {
                crate::bind::validate_in_subquery_pair(
                    ast,
                    left,
                    right,
                    binding.literal_nulls[n],
                    binding.values.len() > 1,
                )?;
            } else {
                crate::bind::validate_quantified_pair(ast, left, right, binding.literal_nulls[n])?;
            }
            hashed &= same_hash_domain(left, right) && supported_key_kind(left);
        }
    }
    Ok(Some(BoundExpr::Subquery {
        index,
        kind: binding.kind().clone(),
        args: bound,
        hashed,
    }))
}

fn probe_bound_expr(
    expr: &Expr,
    slot_lookup: &dyn Fn(usize) -> Option<(SlotId, Kind)>,
    expected_kind: Option<&Kind>,
    cenv: &CompileEnv<'_>,
    custom: Option<&CustomSlotLookup<'_>>,
) -> Option<BoundExpr> {
    compile_bound_expr_with_custom(expr, slot_lookup, expected_kind, cenv, custom)
        .ok()
        .flatten()
}

fn compile_match_against(
    expr: &Expr,
    slot_lookup: &dyn Fn(usize) -> Option<(SlotId, Kind)>,
    cenv: &CompileEnv<'_>,
    as_filter: bool,
) -> Result<Option<BoundExpr>> {
    let Expr::MatchAgainst {
        columns,
        match_value,
        opt_search_modifier,
    } = crate::bind::unparenthesized(expr)
    else {
        return Ok(None);
    };
    let index = |column: &Ident| crate::bind::columns::input_slot(column);
    let Some(globals) = columns.iter().map(index).collect::<Option<Vec<_>>>() else {
        return Err(crate::fulltext::missing_index());
    };
    let Some(source) = cenv.fulltext_sources.iter().find(|source| {
        !globals.is_empty()
            && globals
                .iter()
                .all(|global| source.global_range.contains(global))
    }) else {
        return Err(crate::fulltext::missing_index());
    };
    let mut col_names = Vec::with_capacity(globals.len());
    let mut slot_map = Vec::with_capacity(globals.len());
    for global in globals {
        let column = global - source.global_range.start;
        col_names.push(Ident::new(&source.schema.fields[column].name));
        let Some((slot, _)) = slot_lookup(global) else {
            return Ok(None);
        };
        slot_map.push((column, slot));
    }
    let table = source
        .table_name
        .as_ref()
        .ok_or_else(crate::fulltext::missing_index)?;
    crate::fulltext::validate(
        &col_names,
        match_value,
        opt_search_modifier,
        Some(&source.schema),
    )?;
    Ok(Some(BoundExpr::MatchAgainst(Box::new(MatchAgainstExpr {
        table_name: table.clone(),
        table_schema: source.schema.clone(),
        col_names,
        slot_map,
        match_value: match_value.clone(),
        modifier: opt_search_modifier.clone(),
        as_filter,
    }))))
}

pub(super) fn compile_bound_expr_fast(
    expr: &Expr,
    slot_lookup: &dyn Fn(usize) -> Option<(SlotId, Kind)>,
    expected_kind: Option<&Kind>,
    cenv: &CompileEnv<'_>,
    custom: Option<&CustomSlotLookup<'_>>,
) -> Option<BoundExpr> {
    if let Some(lookup) = custom
        && let Some((slot, kind)) = lookup(expr)
    {
        return Some(BoundExpr::Slot { slot, kind });
    }
    if let Some(global) = slot_index(expr) {
        let (slot, kind) = slot_lookup(global)?;
        return Some(BoundExpr::Slot { slot, kind });
    }
    if let Some(scalar) = fold_constant_expr(expr, expected_kind, cenv.context) {
        return Some(BoundExpr::Const(scalar));
    }
    // TRIM has its own parser node. Its unary form accepts the same
    // byte-preserving inputs as the ordinary one-argument text functions.
    let text_unary = |name: &str, func: TextUnary, e: &Expr| {
        let target = probe_bound_expr(e, slot_lookup, Some(&Kind::Text), cenv, custom)?;
        if !(target.kind().is_text()
            || target.kind().is_binary()
            || (func == TextUnary::Crc32 && *target.kind() == Kind::Json))
        {
            return None;
        }
        let kind =
            crate::string_functions::validate(name, &[e], std::slice::from_ref(target.kind()))
                .ok()?;
        Some(BoundExpr::ScalarFunc {
            func: NativeScalarFunc::Text(func),
            args: vec![target],
            kind,
        })
    };
    match crate::bind::unparenthesized(expr) {
        Expr::Extract {
            field: DateTimeField::Year,
            expr: inner,
            ..
        } => {
            let inner = probe_bound_expr(inner, slot_lookup, Some(&Kind::Date), cenv, custom)?;
            if *inner.kind() != Kind::Date {
                return None;
            }
            Some(BoundExpr::Year(Box::new(inner)))
        }
        Expr::Substring {
            expr: inner,
            substring_from,
            substring_for,
            ..
        } => {
            let target = probe_bound_expr(inner, slot_lookup, Some(&Kind::Text), cenv, custom)?;
            if !target.kind().is_text() {
                return None;
            }
            let from = probe_bound_expr(
                substring_from.as_deref()?,
                slot_lookup,
                Some(&Kind::Int),
                cenv,
                custom,
            )?;
            if !from.kind().is_integer() {
                return None;
            }
            let len = match substring_for.as_deref() {
                Some(e) => Some(probe_bound_expr(
                    e,
                    slot_lookup,
                    Some(&Kind::Int),
                    cenv,
                    custom,
                )?),
                None => None,
            };
            if let Some(l) = &len
                && !l.kind().is_integer()
            {
                return None;
            }
            let mut values = vec![inner.as_ref(), substring_from.as_deref()?];
            let mut kinds = vec![target.kind().clone(), from.kind().clone()];
            if let Some(l_expr) = substring_for.as_deref()
                && let Some(l_bound) = &len
            {
                values.push(l_expr);
                kinds.push(l_bound.kind().clone());
            }
            let kind = crate::string_functions::validate("substring", &values, &kinds).ok()?;
            Some(BoundExpr::Substring {
                expr: Box::new(target),
                from: Box::new(from),
                len: len.map(Box::new),
                kind,
            })
        }
        Expr::Function(f) => {
            let (_, args) = simple_function_args(expr)?;
            if is_distinct_function(f) != Some(false) {
                return None;
            }
            let name = f.name.to_string().to_ascii_lowercase();
            if matches!(name.as_str(), "substring" | "substr") && matches!(args.len(), 2 | 3) {
                let mut expr_args = Vec::with_capacity(args.len());
                for arg in args {
                    let FunctionArg::Unnamed(FunctionArgExpr::Expr(e)) = arg else {
                        return None;
                    };
                    expr_args.push(e);
                }
                let target =
                    probe_bound_expr(expr_args[0], slot_lookup, Some(&Kind::Text), cenv, custom)?;
                if !target.kind().is_text() {
                    return None;
                }
                let from =
                    probe_bound_expr(expr_args[1], slot_lookup, Some(&Kind::Int), cenv, custom)?;
                if !from.kind().is_integer() {
                    return None;
                }
                let len = if expr_args.len() == 3 {
                    let l = probe_bound_expr(
                        expr_args[2],
                        slot_lookup,
                        Some(&Kind::Int),
                        cenv,
                        custom,
                    )?;
                    if !l.kind().is_integer() {
                        return None;
                    }
                    Some(Box::new(l))
                } else {
                    None
                };
                let mut kinds = vec![target.kind().clone(), from.kind().clone()];
                if let Some(l_bound) = &len {
                    kinds.push(l_bound.kind().clone());
                }
                let kind =
                    crate::string_functions::validate("substring", &expr_args, &kinds).ok()?;
                Some(BoundExpr::Substring {
                    expr: Box::new(target),
                    from: Box::new(from),
                    len,
                    kind,
                })
            } else if matches!(name.as_str(), "coalesce" | "ifnull") {
                let valid_arity = if name == "ifnull" {
                    args.len() == 2
                } else {
                    !args.is_empty()
                };
                if !valid_arity {
                    return None;
                }
                let mut expr_args = Vec::with_capacity(args.len());
                let mut bound_args = Vec::with_capacity(args.len());
                let mut kinds = Vec::with_capacity(args.len());
                for arg in args {
                    let FunctionArg::Unnamed(FunctionArgExpr::Expr(e)) = arg else {
                        return None;
                    };
                    let b = probe_bound_expr(e, slot_lookup, None, cenv, custom)?;
                    kinds.push(b.kind().clone());
                    expr_args.push(e);
                    bound_args.push(b);
                }
                // Bind homogeneous non-null types natively; mixed/edge coercions stay on fallback.
                let first_kind = kinds.first()?.clone();
                if !kinds.iter().all(|k| *k == first_kind) {
                    return None;
                }
                Some(BoundExpr::ScalarFunc {
                    func: NativeScalarFunc::Coalesce,
                    args: bound_args,
                    kind: first_kind,
                })
            } else if args.len() == 1
                && let Some(func) = TextUnary::bind(&name)
            {
                let FunctionArg::Unnamed(FunctionArgExpr::Expr(e)) = &args[0] else {
                    return None;
                };
                text_unary(&name, func, e)
            } else if name == "concat" && args.len() >= 2 {
                let mut expr_args = Vec::with_capacity(args.len());
                let mut bound_args = Vec::with_capacity(args.len());
                let mut kinds = Vec::with_capacity(args.len());
                for arg in args {
                    let FunctionArg::Unnamed(FunctionArgExpr::Expr(e)) = arg else {
                        return None;
                    };
                    let b = probe_bound_expr(e, slot_lookup, Some(&Kind::Text), cenv, custom)?;
                    if !b.kind().is_text() {
                        return None;
                    }
                    kinds.push(b.kind().clone());
                    expr_args.push(e);
                    bound_args.push(b);
                }
                let kind = crate::string_functions::validate("concat", &expr_args, &kinds).ok()?;
                if !kind.is_text() {
                    return None;
                }
                Some(BoundExpr::ScalarFunc {
                    func: NativeScalarFunc::Concat,
                    args: bound_args,
                    kind,
                })
            } else if name == "abs" && args.len() == 1 {
                let FunctionArg::Unnamed(FunctionArgExpr::Expr(e)) = &args[0] else {
                    return None;
                };
                if crate::conditional::boolean_expr(e) {
                    return None;
                }
                let target = probe_bound_expr(e, slot_lookup, None, cenv, custom)?;
                let kind = target.kind().clone();
                if !matches!(kind, Kind::Int | Kind::Float | Kind::Float32) {
                    return None;
                }
                Some(BoundExpr::ScalarFunc {
                    func: NativeScalarFunc::Abs,
                    args: vec![target],
                    kind,
                })
            } else if matches!(name.as_str(), "floor" | "ceil" | "ceiling") && args.len() == 1 {
                let FunctionArg::Unnamed(FunctionArgExpr::Expr(e)) = &args[0] else {
                    return None;
                };
                if crate::conditional::boolean_expr(e) {
                    return None;
                }
                let target = probe_bound_expr(e, slot_lookup, None, cenv, custom)?;
                let target_kind = target.kind().clone();
                if !matches!(target_kind, Kind::Int | Kind::Float) {
                    return None;
                }
                let kind =
                    crate::scalar_math::validate(name.as_str(), &[e], &[target_kind]).ok()?;
                if !matches!(kind, Kind::Int | Kind::Float) {
                    return None;
                }
                let func = if name == "floor" {
                    NativeScalarFunc::Floor
                } else {
                    NativeScalarFunc::Ceil
                };
                Some(BoundExpr::ScalarFunc {
                    func,
                    args: vec![target],
                    kind,
                })
            } else {
                compile_extra_native_func(name.as_str(), args, slot_lookup, cenv, custom)
            }
        }
        Expr::Trim {
            expr: inner,
            trim_where: None,
            trim_what: None,
            trim_characters: None,
        } => text_unary("trim", TextUnary::Trim, inner),
        Expr::Floor { expr: inner, field } | Expr::Ceil { expr: inner, field } => {
            crate::scalar_math::rounding_ast(field).ok()?;
            if crate::conditional::boolean_expr(inner) {
                return None;
            }
            let target = probe_bound_expr(inner, slot_lookup, None, cenv, custom)?;
            let target_kind = target.kind().clone();
            if !matches!(target_kind, Kind::Int | Kind::Float) {
                return None;
            }
            let is_floor = matches!(expr, Expr::Floor { .. });
            let name = if is_floor { "floor" } else { "ceil" };
            let kind =
                crate::scalar_math::validate(name, &[inner.as_ref()], &[target_kind]).ok()?;
            if !matches!(kind, Kind::Int | Kind::Float) {
                return None;
            }
            Some(BoundExpr::ScalarFunc {
                func: if is_floor {
                    NativeScalarFunc::Floor
                } else {
                    NativeScalarFunc::Ceil
                },
                args: vec![target],
                kind,
            })
        }
        Expr::UnaryOp {
            op: UnaryOperator::Minus,
            expr: inner,
        } => {
            let inner_bound = probe_bound_expr(inner, slot_lookup, expected_kind, cenv, custom)?;
            let kind = inner_bound.kind().clone();
            if !matches!(kind, Kind::Decimal(1..=38, _)) {
                return None;
            }
            let zero = Expr::Value(Value::Number("0".into(), false));
            let zero_bound = BoundExpr::Const(TypedScalar::new(Kind::Int, Cell::Int(0)).ok()?);
            let plan = crate::decimal::arithmetic_plan(
                &BinaryOperator::Minus,
                &zero,
                &Kind::Int,
                inner,
                &kind,
            )
            .ok()??;
            if !matches!(plan.result(), Kind::Decimal(1..=38, _)) {
                return None;
            }
            Some(BoundExpr::Subtract {
                left: Box::new(zero_bound),
                right: Box::new(inner_bound),
                plan,
            })
        }
        Expr::BinaryOp { left, op, right }
            if matches!(
                op,
                BinaryOperator::Plus
                    | BinaryOperator::Minus
                    | BinaryOperator::Multiply
                    | BinaryOperator::Divide
            ) =>
        {
            let l_bound = probe_bound_expr(left, slot_lookup, None, cenv, custom)?;
            let r_bound = probe_bound_expr(right, slot_lookup, None, cenv, custom)?;
            let l_kind = l_bound.kind().clone();
            let r_kind = r_bound.kind().clone();
            if crate::vector_ops::is_vector(&l_kind) || crate::vector_ops::is_vector(&r_kind) {
                if ![&l_bound, &r_bound].into_iter().all(|arg| {
                    matches!(arg, BoundExpr::Slot { .. } | BoundExpr::Const(_))
                        && (arg.kind().is_number() || crate::vector_ops::is_vector(arg.kind()))
                }) {
                    return None;
                }
                let kind = crate::vector_ops::arithmetic_kind(op, &l_kind, &r_kind, left, right)
                    .ok()??;
                return Some(BoundExpr::ScalarBinary {
                    op: op.clone(),
                    left: Box::new(l_bound),
                    right: Box::new(r_bound),
                    kind,
                });
            }
            if let Some(plan) =
                crate::decimal::arithmetic_plan(op, left, &l_kind, right, &r_kind).ok()?
                && matches!(plan.result(), Kind::Decimal(1..=38, _))
            {
                let l_box = Box::new(l_bound);
                let r_box = Box::new(r_bound);
                return Some(match op {
                    BinaryOperator::Plus => BoundExpr::Add {
                        left: l_box,
                        right: r_box,
                        plan,
                    },
                    BinaryOperator::Minus => BoundExpr::Subtract {
                        left: l_box,
                        right: r_box,
                        plan,
                    },
                    BinaryOperator::Multiply => BoundExpr::Multiply {
                        left: l_box,
                        right: r_box,
                        plan,
                    },
                    BinaryOperator::Divide => BoundExpr::Divide {
                        left: l_box,
                        right: r_box,
                        plan,
                    },
                    _ => unreachable!(),
                });
            }
            let out_kind = crate::arithmetic::validate(op, left, &l_kind, right, &r_kind).ok()?;
            Some(BoundExpr::ScalarBinary {
                op: op.clone(),
                left: Box::new(l_bound),
                right: Box::new(r_bound),
                kind: out_kind,
            })
        }
        Expr::Case {
            operand,
            conditions,
            results,
            else_result,
        } => {
            // Bind a bare WHEN MATCH as a scalar score so CASE's type
            // check sees FLOAT instead of the WHERE membership predicate.
            if operand.is_none() && conditions.iter().any(crate::fulltext::is_projection) {
                return None;
            }
            // Keep the eager cardinality check for plans that require it.
            // Dependent expressions with deferred evaluation stay in CASE.
            if visit_expressions(expr, |node| {
                if detached_probe(node).is_some_and(|(index, _)| {
                    cenv.subqueries
                        .get(index)
                        .is_some_and(|binding| binding.check_scalar_before_case)
                }) {
                    ControlFlow::Break(())
                } else {
                    ControlFlow::Continue(())
                }
            })
            .is_break()
            {
                return None;
            }
            if conditions.is_empty() || conditions.len() != results.len() {
                return None;
            }
            let bound_op = match operand.as_deref() {
                Some(op) => Some(probe_bound_expr(op, slot_lookup, None, cenv, custom)?),
                None => None,
            };
            let mut bound_results = Vec::with_capacity(results.len());
            let mut bound_conds = Vec::with_capacity(conditions.len());
            for (cond, res) in conditions.iter().zip(results) {
                let pred = if let Some(op_expr) = operand.as_deref() {
                    let op_left = probe_bound_expr(op_expr, slot_lookup, None, cenv, custom)?;
                    let val_right =
                        probe_comparison_operand(cond, slot_lookup, op_left.kind(), cenv, custom)?;
                    let op_is_bool =
                        *op_left.kind() == Kind::Bool || crate::conditional::boolean_expr(op_expr);
                    let cond_is_bool =
                        *val_right.kind() == Kind::Bool || crate::conditional::boolean_expr(cond);
                    if op_is_bool != cond_is_bool
                        || !same_comparison_domain(op_left.kind(), val_right.kind())
                    {
                        return None;
                    }
                    BoundPredicate::Compare {
                        left: Box::new(op_left),
                        op: ComparisonOp::Eq,
                        right: Box::new(val_right),
                    }
                } else {
                    probe_bound_predicate(cond, slot_lookup, cenv, custom)?
                };
                bound_conds.push(pred);
                bound_results.push(probe_bound_expr(
                    res,
                    slot_lookup,
                    expected_kind,
                    cenv,
                    custom,
                )?);
            }
            let else_bound = if let Some(e) = else_result.as_deref() {
                probe_bound_expr(e, slot_lookup, expected_kind, cenv, custom)?
            } else {
                let null_kind = bound_results[0].kind().clone();
                BoundExpr::Const(TypedScalar::new(null_kind, Cell::Null).ok()?)
            };
            // The internal probe is encoded as an IN-list. CASE's shared
            // type rules must see the scalar's bound kind, rather than the
            // synthetic IN-list's boolean type.
            let case_result = |result: &Expr| {
                if detached_probe(result).is_some() {
                    Expr::Value(Value::Placeholder(String::new()))
                } else {
                    result.clone()
                }
            };
            let type_results: Vec<_> = results.iter().map(case_result).collect();
            let type_else = else_result.as_deref().map(case_result);
            let result_kind = crate::conditional::validate_case(
                operand.as_deref(),
                conditions,
                &type_results,
                type_else.as_ref(),
                |e| {
                    if let Some(op) = &bound_op
                        && std::ptr::eq(e, operand.as_deref().unwrap())
                    {
                        return Ok(op.kind().clone());
                    }
                    for (r_ast, r_bound) in type_results.iter().zip(&bound_results) {
                        if std::ptr::eq(e, r_ast) {
                            return Ok(r_bound.kind().clone());
                        }
                    }
                    if let Some(e_ast) = type_else.as_ref()
                        && std::ptr::eq(e, e_ast)
                    {
                        return Ok(else_bound.kind().clone());
                    }
                    Ok(Kind::Bool)
                },
                crate::bind::validate_comparison_operands,
            )
            .ok()?;
            Some(BoundExpr::Case {
                branches: bound_conds.into_iter().zip(bound_results).collect(),
                else_branch: Box::new(else_bound),
                kind: result_kind,
            })
        }
        _ => None,
    }
}

pub(super) fn compile_bound_predicate(
    expr: &Expr,
    slot_lookup: &dyn Fn(usize) -> Option<(SlotId, Kind)>,
    cenv: &CompileEnv<'_>,
) -> Result<Option<BoundPredicate>> {
    compile_bound_predicate_with_custom(expr, slot_lookup, cenv, None)
}

pub(super) fn compile_bound_predicate_with_custom(
    expr: &Expr,
    slot_lookup: &dyn Fn(usize) -> Option<(SlotId, Kind)>,
    cenv: &CompileEnv<'_>,
    custom: Option<&CustomSlotLookup<'_>>,
) -> Result<Option<BoundPredicate>> {
    if let Some((index, args)) = detached_probe(expr) {
        return Ok(
            compile_subquery_probe(index, args, slot_lookup, cenv, custom)?
                .map(|bound| BoundPredicate::Expr(Box::new(bound))),
        );
    }
    if let Some(bound) = compile_match_against(expr, slot_lookup, cenv, true)? {
        return Ok(Some(BoundPredicate::Expr(Box::new(bound))));
    }
    if let Some(pred) = compile_bound_predicate_fast(expr, slot_lookup, cenv, custom) {
        return Ok(Some(pred));
    }
    if let Some(pred) = compile_logical_predicate(expr, slot_lookup, cenv, custom)? {
        return Ok(Some(pred));
    }
    let Some(bound) = compile_scalar_fallback(expr, slot_lookup, cenv, custom)? else {
        return Ok(None);
    };
    if matches!(
        bound.kind(),
        Kind::Json | Kind::Vector(_) | Kind::Vector64(_)
    ) {
        return Ok(None);
    }
    Ok(Some(BoundPredicate::Expr(Box::new(bound))))
}

fn probe_bound_predicate(
    expr: &Expr,
    slot_lookup: &dyn Fn(usize) -> Option<(SlotId, Kind)>,
    cenv: &CompileEnv<'_>,
    custom: Option<&CustomSlotLookup<'_>>,
) -> Option<BoundPredicate> {
    compile_bound_predicate_with_custom(expr, slot_lookup, cenv, custom)
        .ok()
        .flatten()
}

pub(super) fn balance_boolean_chains(root: &mut Expr) {
    let mut worklist: Vec<&mut Expr> = vec![root];
    while let Some(node) = worklist.pop() {
        match node {
            Expr::Nested(inner) | Expr::UnaryOp { expr: inner, .. } => {
                worklist.push(inner.as_mut());
            }
            Expr::BinaryOp { op, .. } if matches!(op, BinaryOperator::And | BinaryOperator::Or) => {
                let target_op = op.clone();
                let mut leaves = Vec::new();
                let mut extract = vec![std::mem::replace(node, Expr::Value(Value::Null))];
                while let Some(cur) = extract.pop() {
                    match cur {
                        Expr::Nested(inner) => extract.push(*inner),
                        Expr::BinaryOp {
                            left,
                            op: cur_op,
                            right,
                        } if cur_op == target_op => {
                            extract.push(*right);
                            extract.push(*left);
                        }
                        other => leaves.push(other),
                    }
                }
                if let Some(balanced) = fold_balanced(leaves, |l, r| Expr::BinaryOp {
                    left: Box::new(l),
                    op: target_op.clone(),
                    right: Box::new(r),
                }) {
                    *node = balanced;
                    let mut down: Vec<&mut Expr> = vec![node];
                    while let Some(cur) = down.pop() {
                        let same_op = matches!(cur, Expr::BinaryOp { op, .. } if *op == target_op);
                        if same_op {
                            if let Expr::BinaryOp { left, right, .. } = cur {
                                down.push(right.as_mut());
                                down.push(left.as_mut());
                            }
                        } else {
                            worklist.push(cur);
                        }
                    }
                }
            }
            Expr::BinaryOp { left, right, .. } => {
                worklist.push(right.as_mut());
                worklist.push(left.as_mut());
            }
            _ => {}
        }
    }
}

pub(super) fn collect_bool_chain<'a>(expr: &'a Expr, target_op: &BinaryOperator) -> Vec<&'a Expr> {
    let mut out = Vec::new();
    let mut stack = vec![expr];
    while let Some(cur) = stack.pop() {
        match crate::bind::unparenthesized(cur) {
            Expr::BinaryOp { left, op, right } if op == target_op => {
                stack.push(right);
                stack.push(left);
            }
            other => out.push(other),
        }
    }
    out
}

pub(super) fn fold_balanced<T>(mut layer: Vec<T>, combine: impl Fn(T, T) -> T) -> Option<T> {
    if layer.is_empty() {
        return None;
    }
    while layer.len() > 1 {
        let mut next = Vec::with_capacity(layer.len().div_ceil(2));
        let mut iter = layer.into_iter();
        while let Some(a) = iter.next() {
            if let Some(b) = iter.next() {
                next.push(combine(a, b));
            } else {
                next.push(a);
            }
        }
        layer = next;
    }
    layer.into_iter().next()
}

fn compile_logical_predicate(
    expr: &Expr,
    slot_lookup: &dyn Fn(usize) -> Option<(SlotId, Kind)>,
    cenv: &CompileEnv<'_>,
    custom: Option<&CustomSlotLookup<'_>>,
) -> Result<Option<BoundPredicate>> {
    match crate::bind::unparenthesized(expr) {
        Expr::BinaryOp { op, .. } if matches!(op, BinaryOperator::And | BinaryOperator::Or) => {
            let parts = collect_bool_chain(expr, op);
            let mut compiled = Vec::with_capacity(parts.len());
            for part in &parts {
                if let Some(predicate) =
                    compile_bound_predicate_with_custom(part, slot_lookup, cenv, custom)?
                {
                    compiled.push(predicate);
                }
            }
            if compiled.len() != parts.len() {
                return Ok(None);
            }
            Ok(fold_balanced(compiled, |a, b| {
                if *op == BinaryOperator::And {
                    BoundPredicate::And(Box::new(a), Box::new(b))
                } else {
                    BoundPredicate::Or(Box::new(a), Box::new(b))
                }
            }))
        }
        Expr::UnaryOp {
            op: UnaryOperator::Not,
            expr: inner,
        } => Ok(
            compile_bound_predicate_with_custom(inner, slot_lookup, cenv, custom)?
                .map(|predicate| BoundPredicate::Not(Box::new(predicate))),
        ),
        _ => Ok(None),
    }
}

fn probe_comparison_operand(
    expr: &Expr,
    slot_lookup: &dyn Fn(usize) -> Option<(SlotId, Kind)>,
    other: &Kind,
    cenv: &CompileEnv<'_>,
    custom: Option<&CustomSlotLookup<'_>>,
) -> Option<BoundExpr> {
    // Keep calendar comparison text intact until the comparison conversion.
    let expected = if calendar_text_comparison(&Kind::Text, other)
        && matches!(
            crate::bind::unparenthesized(expr),
            Expr::Value(Value::SingleQuotedString(_) | Value::DoubleQuotedString(_))
        ) {
        None
    } else {
        Some(other)
    };
    probe_bound_expr(expr, slot_lookup, expected, cenv, custom)
}

pub(super) fn compile_bound_predicate_fast(
    expr: &Expr,
    slot_lookup: &dyn Fn(usize) -> Option<(SlotId, Kind)>,
    cenv: &CompileEnv<'_>,
    custom: Option<&CustomSlotLookup<'_>>,
) -> Option<BoundPredicate> {
    match crate::bind::unparenthesized(expr) {
        Expr::BinaryOp { left, op, right } => {
            let op = crate::expr::comparison_op(op)?;
            let l_probe = probe_bound_expr(left, slot_lookup, None, cenv, custom);
            let r_probe = probe_bound_expr(right, slot_lookup, None, cenv, custom);
            let (l, r) = match (l_probe, r_probe) {
                (Some(l), Some(r)) => (l, r),
                (Some(l), None) => {
                    let r = probe_bound_expr(right, slot_lookup, Some(l.kind()), cenv, custom)?;
                    (l, r)
                }
                (None, Some(r)) => {
                    let l = probe_bound_expr(left, slot_lookup, Some(r.kind()), cenv, custom)?;
                    (l, r)
                }
                (None, None) => return None,
            };
            let integer_text = crate::expr::comparison_domain(l.kind(), r.kind())
                == Some(crate::expr::ComparisonDomain::IntegerText)
                && (!matches!(l.kind(), Kind::Uint64) || !matches!(&r, BoundExpr::Const(_)))
                && (!matches!(r.kind(), Kind::Uint64) || !matches!(&l, BoundExpr::Const(_)));
            if !(same_comparison_domain(l.kind(), r.kind()) || integer_text)
                || !supported_key_kind(l.kind())
                || !supported_key_kind(r.kind())
                || matches!(l.kind(), Kind::Decimal(39.., _))
                || matches!(r.kind(), Kind::Decimal(39.., _))
            {
                return None;
            }
            Some(BoundPredicate::Compare {
                left: Box::new(l),
                op,
                right: Box::new(r),
            })
        }
        Expr::Between {
            expr: target,
            negated,
            low,
            high,
        } => {
            let t = probe_bound_expr(target, slot_lookup, None, cenv, custom)?;
            let lo = probe_comparison_operand(low, slot_lookup, t.kind(), cenv, custom)?;
            let hi = probe_comparison_operand(high, slot_lookup, t.kind(), cenv, custom)?;
            if !same_comparison_domain(t.kind(), lo.kind())
                || !same_comparison_domain(t.kind(), hi.kind())
                || !supported_key_kind(t.kind())
            {
                return None;
            }
            Some(BoundPredicate::Between {
                expr: Box::new(t),
                low: Box::new(lo),
                high: Box::new(hi),
                negated: *negated,
            })
        }
        Expr::InList {
            expr: target,
            list,
            negated,
        } => {
            let t = probe_bound_expr(target, slot_lookup, None, cenv, custom)?;
            if !supported_key_kind(t.kind()) {
                return None;
            }
            let mut items = Vec::with_capacity(list.len());
            let mut const_atoms = Some(HashSet::new());
            let mut has_null_const = false;
            for item in list {
                let b = probe_comparison_operand(item, slot_lookup, t.kind(), cenv, custom)?;
                if !same_comparison_domain(t.kind(), b.kind()) {
                    return None;
                }
                if let (Some(set), BoundExpr::Const(scalar)) = (&mut const_atoms, &b) {
                    let cell = scalar.value();
                    if *cell == Cell::Null {
                        has_null_const = true;
                    } else if let Some(cell) = membership_literal(t.kind(), scalar.kind(), cell) {
                        match canonical_atom(&cell) {
                            Ok(atom) => {
                                set.insert(atom);
                            }
                            Err(_) => const_atoms = None,
                        }
                    } else {
                        const_atoms = None;
                    }
                } else {
                    const_atoms = None;
                }
                items.push(b);
            }
            Some(BoundPredicate::InList {
                expr: Box::new(t),
                list: items,
                const_atoms,
                has_null_const,
                negated: *negated,
            })
        }
        Expr::IsNull(inner) => Some(BoundPredicate::IsNull {
            expr: Box::new(probe_bound_expr(inner, slot_lookup, None, cenv, custom)?),
            negated: false,
        }),
        Expr::IsNotNull(inner) => Some(BoundPredicate::IsNull {
            expr: Box::new(probe_bound_expr(inner, slot_lookup, None, cenv, custom)?),
            negated: true,
        }),
        Expr::Like {
            negated,
            any: false,
            expr: target,
            pattern,
            escape_char,
        } => {
            let target = probe_bound_expr(target, slot_lookup, None, cenv, custom)?;
            if !target.kind().is_text() {
                return None;
            }
            let Expr::Value(Value::SingleQuotedString(pattern)) =
                crate::bind::unparenthesized(pattern)
            else {
                return None;
            };
            let escape = match escape_char {
                None => '\\',
                Some(s) if s.chars().count() == 1 => s.chars().next().unwrap(),
                _ => return None,
            };
            Some(BoundPredicate::like(
                Box::new(target),
                pattern.clone(),
                escape,
                *negated,
            ))
        }
        _ => None,
    }
}

pub(super) fn leaf_selectivity(expr: &Expr) -> f64 {
    match crate::bind::unparenthesized(expr) {
        Expr::BinaryOp {
            left,
            op: BinaryOperator::Eq,
            right,
        } if slot_index(left).is_some() != slot_index(right).is_some() => 0.01,
        Expr::BinaryOp {
            op: BinaryOperator::NotEq,
            ..
        } => 0.9,
        Expr::BinaryOp {
            op:
                BinaryOperator::Lt | BinaryOperator::LtEq | BinaryOperator::Gt | BinaryOperator::GtEq,
            ..
        }
        | Expr::Between { negated: false, .. } => 0.1,
        Expr::InList { negated: false, .. } => 0.1,
        Expr::Like { negated: false, .. } => 0.25,
        _ => 1.0,
    }
}

pub(super) fn combine_conjuncts(exprs: Vec<Expr>) -> Option<Expr> {
    fold_balanced(exprs, |a, b| Expr::BinaryOp {
        left: Box::new(a),
        op: BinaryOperator::And,
        right: Box::new(b),
    })
}

pub(super) fn combine_disjuncts(exprs: Vec<Expr>) -> Option<Expr> {
    fold_balanced(exprs, |a, b| Expr::BinaryOp {
        left: Box::new(a),
        op: BinaryOperator::Or,
        right: Box::new(b),
    })
}

#[inline(never)]
fn compile_extra_native_func(
    name: &str,
    args: &[FunctionArg],
    slot_lookup: &dyn Fn(usize) -> Option<(SlotId, Kind)>,
    cenv: &CompileEnv<'_>,
    custom: Option<&CustomSlotLookup<'_>>,
) -> Option<BoundExpr> {
    if let Some(metric) = crate::vector_metrics::Metric::parse(name) {
        if args.len() != metric.arity() {
            return None;
        }
        let mut inputs = Vec::with_capacity(args.len());
        for arg in args {
            let FunctionArg::Unnamed(FunctionArgExpr::Expr(e)) = arg else {
                return None;
            };
            let input = compile_bound_expr_fast(e, slot_lookup, None, cenv, custom)?;
            match &input {
                BoundExpr::Slot {
                    kind: Kind::Vector(_) | Kind::Vector64(_),
                    ..
                } => {}
                BoundExpr::Const(s)
                    if matches!(
                        s.value(),
                        Cell::Null | Cell::Text(_) | Cell::Vector(_) | Cell::Vector64(_)
                    ) => {}
                _ => return None,
            }
            inputs.push(input);
        }
        let wide = metric.wide(
            inputs.iter().any(|i| matches!(i.kind(), Kind::Vector(_))),
            inputs.iter().any(|i| matches!(i.kind(), Kind::Vector64(_))),
        );
        for input in &mut inputs {
            if let BoundExpr::Const(s) = input
                && matches!(s.value(), Cell::Text(_))
            {
                // Invalid literals must still respect empty input and NULL propagation.
                let values = crate::vector::decode(s.value().clone(), wide).ok()?;
                let n = values.len();
                *s = if wide {
                    TypedScalar::new(Kind::Vector64(n), Cell::Vector64(values)).ok()?
                } else {
                    TypedScalar::new(
                        Kind::Vector(n),
                        Cell::Vector(values.into_iter().map(|v| v as f32).collect()),
                    )
                    .ok()?
                };
            }
        }
        return Some(BoundExpr::ScalarFunc {
            func: NativeScalarFunc::VectorMetric { metric, wide },
            args: inputs,
            kind: if metric == crate::vector_metrics::Metric::Dimensions {
                Kind::Int
            } else {
                Kind::Float
            },
        });
    }
    if name == "if" {
        let [
            FunctionArg::Unnamed(FunctionArgExpr::Expr(condition)),
            FunctionArg::Unnamed(FunctionArgExpr::Expr(when_true)),
            FunctionArg::Unnamed(FunctionArgExpr::Expr(when_false)),
        ] = args
        else {
            return None;
        };
        let bind_column = |expr: &Expr| {
            let (slot, kind) = slot_lookup(slot_index(expr)?)?;
            matches!(
                kind,
                Kind::Int | Kind::Int32 | Kind::Int24 | Kind::Int16 | Kind::Int8
            )
            .then_some(BoundExpr::Slot { slot, kind })
        };
        let columns = [
            bind_column(condition)?,
            bind_column(when_true)?,
            bind_column(when_false)?,
        ];
        let kinds = columns.each_ref().map(|column| column.kind().clone());
        let kind = crate::conditional::validate_function(
            name,
            &[condition, when_true, when_false],
            &kinds,
            crate::bind::validate_comparison_operands,
        )
        .ok()?;
        // The column kernel forwards the chosen value without a conversion.
        if kind != kinds[1] || kind != kinds[2] {
            return None;
        }
        Some(BoundExpr::ScalarFunc {
            func: NativeScalarFunc::If,
            args: Vec::from(columns),
            kind,
        })
    } else if name == "space" {
        let [FunctionArg::Unnamed(FunctionArgExpr::Expr(count))] = args else {
            return None;
        };
        // Other arguments need the scalar path's literal, coercion, or
        // deferred evaluation rules.
        let (slot, count_kind) = custom
            .and_then(|lookup| lookup(count))
            .or_else(|| slot_lookup(slot_index(count)?))?;
        if !count_kind.is_integer() {
            return None;
        }
        let kind =
            crate::string_functions::validate(name, &[count], std::slice::from_ref(&count_kind))
                .ok()?;
        Some(BoundExpr::ScalarFunc {
            func: NativeScalarFunc::Space,
            args: vec![BoundExpr::Slot {
                slot,
                kind: count_kind,
            }],
            kind,
        })
    } else if matches!(name, "repeat" | "instr") {
        let [
            FunctionArg::Unnamed(FunctionArgExpr::Expr(source)),
            FunctionArg::Unnamed(FunctionArgExpr::Expr(other)),
        ] = args
        else {
            return None;
        };
        let bind_leaf = |expr: &Expr, literal_kind: Kind| {
            if let Some(index) = slot_index(expr) {
                let (slot, kind) = custom
                    .and_then(|lookup| lookup(expr))
                    .or_else(|| slot_lookup(index))?;
                let exact = if literal_kind == Kind::Text {
                    kind.is_text()
                } else {
                    kind.is_integer()
                };
                return exact.then_some(BoundExpr::Slot { slot, kind });
            }
            let literal = crate::bind::unparenthesized(expr);
            let value = match (literal, &literal_kind) {
                (Expr::Value(Value::Null), _) => Cell::Null,
                (
                    Expr::Value(Value::SingleQuotedString(text) | Value::DoubleQuotedString(text)),
                    Kind::Text,
                ) => Cell::Text(text.clone()),
                (Expr::Value(Value::Number(_, false)), Kind::Int) => {
                    Cell::Int(crate::decimal::literal(literal)?.parse().ok()?)
                }
                (
                    Expr::UnaryOp {
                        op: UnaryOperator::Plus | UnaryOperator::Minus,
                        expr: inner,
                    },
                    Kind::Int,
                ) if matches!(
                    crate::bind::unparenthesized(inner),
                    Expr::Value(Value::Number(_, false))
                ) =>
                {
                    Cell::Int(crate::decimal::literal(literal)?.parse().ok()?)
                }
                _ => return None,
            };
            Some(BoundExpr::Const(
                TypedScalar::new(literal_kind, value).ok()?,
            ))
        };
        let (func, other_kind) = if name == "repeat" {
            (NativeScalarFunc::Repeat, Kind::Int)
        } else {
            (NativeScalarFunc::Instr, Kind::Text)
        };
        let source_arg = bind_leaf(source, Kind::Text)?;
        let other_arg = bind_leaf(other, other_kind)?;
        if !matches!(source_arg, BoundExpr::Slot { .. })
            && !matches!(other_arg, BoundExpr::Slot { .. })
        {
            return None;
        }
        let kind = crate::string_functions::validate(
            name,
            &[source, other],
            &[source_arg.kind().clone(), other_arg.kind().clone()],
        )
        .ok()?;
        Some(BoundExpr::ScalarFunc {
            func,
            args: vec![source_arg, other_arg],
            kind,
        })
    } else if matches!(name, "nullif" | "ifnull") && args.len() == 2 {
        let FunctionArg::Unnamed(FunctionArgExpr::Expr(e0)) = &args[0] else {
            return None;
        };
        let FunctionArg::Unnamed(FunctionArgExpr::Expr(e1)) = &args[1] else {
            return None;
        };
        if crate::conditional::boolean_expr(e0) || crate::conditional::boolean_expr(e1) {
            return None;
        }
        let b0 = probe_bound_expr(e0, slot_lookup, None, cenv, custom)?;
        let b1 = probe_bound_expr(e1, slot_lookup, None, cenv, custom)?;
        if b0.kind() != b1.kind() {
            return None;
        }
        let kind = b0.kind().clone();
        let func = if name == "ifnull" {
            NativeScalarFunc::Coalesce
        } else {
            NativeScalarFunc::NullIf
        };
        Some(BoundExpr::ScalarFunc {
            func,
            args: vec![b0, b1],
            kind,
        })
    } else if (name == "concat_ws" && args.len() >= 2) || (name == "replace" && args.len() == 3) {
        let mut expr_args = Vec::with_capacity(args.len());
        let mut bound_args = Vec::with_capacity(args.len());
        let mut kinds = Vec::with_capacity(args.len());
        for arg in args {
            let FunctionArg::Unnamed(FunctionArgExpr::Expr(e)) = arg else {
                return None;
            };
            let b = probe_bound_expr(e, slot_lookup, Some(&Kind::Text), cenv, custom)?;
            if !b.kind().is_text() {
                return None;
            }
            kinds.push(b.kind().clone());
            expr_args.push(e);
            bound_args.push(b);
        }
        let kind = crate::string_functions::validate(name, &expr_args, &kinds).ok()?;
        if !kind.is_text() {
            return None;
        }
        let func = if name == "concat_ws" {
            NativeScalarFunc::ConcatWs
        } else {
            NativeScalarFunc::Replace
        };
        Some(BoundExpr::ScalarFunc {
            func,
            args: bound_args,
            kind,
        })
    } else if matches!(name, "startswith" | "endswith" | "strcmp") && args.len() == 2 {
        let (
            FunctionArg::Unnamed(FunctionArgExpr::Expr(e0)),
            FunctionArg::Unnamed(FunctionArgExpr::Expr(e1)),
        ) = (&args[0], &args[1])
        else {
            return None;
        };
        let b0 = probe_bound_expr(e0, slot_lookup, Some(&Kind::Text), cenv, custom)?;
        let b1 = probe_bound_expr(e1, slot_lookup, Some(&Kind::Text), cenv, custom)?;
        if !b0.kind().is_text() || !b1.kind().is_text() {
            return None;
        }
        let kind = crate::string_functions::validate(
            name,
            &[e0, e1],
            &[b0.kind().clone(), b1.kind().clone()],
        )
        .ok()?;
        let func = match name {
            "startswith" => NativeScalarFunc::StartsWith,
            "endswith" => NativeScalarFunc::EndsWith,
            "strcmp" => NativeScalarFunc::Strcmp,
            _ => unreachable!(),
        };
        Some(BoundExpr::ScalarFunc {
            func,
            args: vec![b0, b1],
            kind,
        })
    } else if matches!(name, "sign" | "sqrt") && args.len() == 1 {
        let FunctionArg::Unnamed(FunctionArgExpr::Expr(e)) = &args[0] else {
            return None;
        };
        if crate::conditional::boolean_expr(e) {
            return None;
        }
        let target = probe_bound_expr(e, slot_lookup, None, cenv, custom)?;
        let target_kind = target.kind().clone();
        if !matches!(target_kind, Kind::Int | Kind::Float) {
            return None;
        }
        if name == "sign" {
            let kind = crate::scalar_math::validate("sign", &[e], &[target_kind]).ok()?;
            if !matches!(kind, Kind::Int | Kind::Float) {
                return None;
            }
            Some(BoundExpr::ScalarFunc {
                func: NativeScalarFunc::Sign,
                args: vec![target],
                kind,
            })
        } else {
            Some(BoundExpr::ScalarFunc {
                func: NativeScalarFunc::Sqrt,
                args: vec![target],
                kind: Kind::Float,
            })
        }
    } else {
        None
    }
}

pub(super) fn slot_lookup_map(
    globals: &[usize],
    global_info: &[(usize, usize, Kind)],
) -> HashMap<usize, (SlotId, Kind)> {
    globals
        .iter()
        .enumerate()
        .map(|(i, &g)| (g, (SlotId(i as u16), global_info[g].2.clone())))
        .collect()
}
