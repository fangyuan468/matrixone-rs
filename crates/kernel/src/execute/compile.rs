//! General SQL SELECT compilation into a composable PhysicalOp tree.
use std::collections::{BTreeSet, HashMap, HashSet};
use std::ops::ControlFlow;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use sqlparser::ast::{
    BinaryOperator, DataType, DateTimeField, Distinct, DuplicateTreatment, Expr, FunctionArg,
    FunctionArgExpr, FunctionArgumentClause, FunctionArguments, GroupByExpr, Ident, JoinConstraint,
    JoinOperator, Query, Select, SelectItem, SetExpr, TableFactor, UnaryOperator, Value,
    visit_expressions, visit_expressions_mut,
};

use super::{
    expression::{BoundExpr, BoundPredicate, FallbackSource, ScalarFallbackExpr, canonical_atom},
    join::KeyLayout,
    physical::{
        AggregateSpec, FilterOp, HashAggregateOp, HashJoinOp, JoinOutputSlot, JoinType, LimitOp,
        PhysicalOp, PhysicalPlan, ProjectOp, RuntimeTarget, ScanLookup, ScanOp, SortOp, SpoolNode,
        WindowOp,
    },
};
use crate::{
    batch::{SlotId, TypedScalar},
    context::EvalContext,
    join::planner,
    query::ParallelPredicate,
    sort::SortDirection,
    storage::{
        View,
        column_engine_read::{ColumnMask, PruneOp},
    },
    types::{Cell, Column, Error, Kind, Result, Schema},
};

const SCALAR_PLACEHOLDER_PREFIX: &str = "__mors_scalar_";
const INSUB_PLACEHOLDER_PREFIX: &str = "__mors_insub_";
const CORR_PLACEHOLDER_PREFIX: &str = "__mors_corr_";
const OUTER_SLOT_PREFIX: &str = "__mors_outer_";

struct SharedCompile {
    derived_counts: Vec<(Query, usize)>,
    spools: Vec<(Query, Arc<SpoolNode>, Schema, u64)>,
    next_scan_id: usize,
    force_rows_hint: bool,
}

impl SharedCompile {
    fn alloc_scan_id(&mut self) -> usize {
        let id = self.next_scan_id;
        self.next_scan_id += 1;
        id
    }

    fn count_in_expr(&mut self, expr: &Expr) {
        let mut stack = vec![expr];
        while let Some(cur) = stack.pop() {
            match crate::bind::unparenthesized(cur) {
                Expr::Subquery(q)
                | Expr::InSubquery { subquery: q, .. }
                | Expr::Exists { subquery: q, .. } => {
                    self.count_in_query(q);
                }
                Expr::UnaryOp { expr, .. }
                | Expr::IsNull(expr)
                | Expr::IsNotNull(expr)
                | Expr::Extract { expr, .. } => stack.push(expr),
                Expr::BinaryOp { left, right, .. } => {
                    stack.push(right);
                    stack.push(left);
                }
                Expr::Between {
                    expr, low, high, ..
                } => {
                    stack.push(high);
                    stack.push(low);
                    stack.push(expr);
                }
                Expr::InList { expr, list, .. } => {
                    for item in list {
                        stack.push(item);
                    }
                    stack.push(expr);
                }
                Expr::Like { expr, pattern, .. } => {
                    stack.push(pattern);
                    stack.push(expr);
                }
                Expr::Substring {
                    expr,
                    substring_from,
                    substring_for,
                    ..
                } => {
                    if let Some(l) = substring_for {
                        stack.push(l);
                    }
                    if let Some(f) = substring_from {
                        stack.push(f);
                    }
                    stack.push(expr);
                }
                Expr::Case {
                    operand,
                    conditions,
                    results,
                    else_result,
                } => {
                    if let Some(e) = else_result {
                        stack.push(e);
                    }
                    for (c, r) in conditions.iter().zip(results) {
                        stack.push(r);
                        stack.push(c);
                    }
                    if let Some(op) = operand {
                        stack.push(op);
                    }
                }
                Expr::Function(f) => {
                    if let FunctionArguments::List(args) = &f.args {
                        for arg in &args.args {
                            if let FunctionArg::Unnamed(FunctionArgExpr::Expr(e)) = arg {
                                stack.push(e);
                            }
                        }
                    }
                }
                _ => {}
            }
        }
    }

    fn count_in_query(&mut self, query: &Query) {
        let SetExpr::Select(select) = query.body.as_ref() else {
            return;
        };
        for item in &select.from {
            let mut factors = vec![&item.relation];
            for j in &item.joins {
                factors.push(&j.relation);
                if let JoinOperator::Inner(JoinConstraint::On(e))
                | JoinOperator::LeftOuter(JoinConstraint::On(e)) = &j.join_operator
                {
                    self.count_in_expr(e);
                }
            }
            for factor in factors {
                if let TableFactor::Derived { subquery, .. } = factor {
                    if let Some((_, count)) = self
                        .derived_counts
                        .iter_mut()
                        .find(|(q, _)| q == subquery.as_ref())
                    {
                        *count += 1;
                    } else {
                        self.derived_counts.push((subquery.as_ref().clone(), 1));
                    }
                    self.count_in_query(subquery);
                }
            }
        }
        if let Some(sel) = &select.selection {
            self.count_in_expr(sel);
        }
        for item in &select.projection {
            if let SelectItem::UnnamedExpr(e) | SelectItem::ExprWithAlias { expr: e, .. } = item {
                self.count_in_expr(e);
            }
        }
        if let GroupByExpr::Expressions(exprs, _) = &select.group_by {
            for e in exprs {
                self.count_in_expr(e);
            }
        }
        if let Some(having) = &select.having {
            self.count_in_expr(having);
        }
        if let Some(order) = &query.order_by {
            for item in &order.exprs {
                self.count_in_expr(&item.expr);
            }
        }
    }

    fn is_shared_derived(&self, query: &Query) -> bool {
        self.derived_counts
            .iter()
            .find(|(q, _)| q == query)
            .is_some_and(|(_, count)| *count >= 2)
    }
}

struct SubqueryScope<'a> {
    shared: &'a mut SharedCompile,
    view: &'a View<'a>,
    context: EvalContext<'a>,
    cancel: &'a AtomicBool,
    scalars: Vec<(PhysicalPlan, Kind)>,
    ins: Vec<(PhysicalPlan, Kind)>,
}

fn slot_index(expr: &Expr) -> Option<usize> {
    let Expr::Identifier(id) = crate::bind::unparenthesized(expr) else {
        return None;
    };
    id.value.strip_prefix("__mors_join_")?.parse().ok()
}

fn outer_slot_index(expr: &Expr) -> Option<usize> {
    let Expr::Identifier(id) = crate::bind::unparenthesized(expr) else {
        return None;
    };
    id.value.strip_prefix(OUTER_SLOT_PREFIX)?.parse().ok()
}

fn placeholder_index(expr: &Expr, prefix: &str) -> Option<usize> {
    let Expr::Value(Value::Placeholder(tag)) = crate::bind::unparenthesized(expr) else {
        return None;
    };
    tag.strip_prefix(prefix)?.parse().ok()
}

fn plain_select(query: &Query) -> Option<&Select> {
    let SetExpr::Select(select) = query.body.as_ref() else {
        return None;
    };
    let mut remainder = select.as_ref().clone();
    let empty = crate::sql::empty_select();
    remainder.select_token = empty.select_token.clone();
    remainder.distinct = None;
    remainder.from.clear();
    remainder.projection.clear();
    remainder.selection = None;
    remainder.group_by = empty.group_by.clone();
    remainder.having = None;
    let mut shell = query.clone();
    *shell.body = SetExpr::Select(Box::new(remainder));
    shell.order_by = None;
    shell.limit = None;
    shell.offset = None;
    (shell == crate::sql::bare_query(SetExpr::Select(Box::new(empty)))).then_some(select)
}

fn expr_has_column_or_subquery(expr: &Expr) -> bool {
    if slot_index(expr).is_some()
        || placeholder_index(expr, SCALAR_PLACEHOLDER_PREFIX).is_some()
        || placeholder_index(expr, INSUB_PLACEHOLDER_PREFIX).is_some()
    {
        return true;
    }
    match crate::bind::unparenthesized(expr) {
        Expr::Identifier(_)
        | Expr::CompoundIdentifier(_)
        | Expr::Subquery(_)
        | Expr::InSubquery { .. }
        | Expr::Exists { .. } => true,
        Expr::UnaryOp { expr, .. }
        | Expr::IsNull(expr)
        | Expr::IsNotNull(expr)
        | Expr::Extract { expr, .. } => expr_has_column_or_subquery(expr),
        Expr::BinaryOp { left, right, .. } => {
            expr_has_column_or_subquery(left) || expr_has_column_or_subquery(right)
        }
        Expr::Between {
            expr, low, high, ..
        } => {
            expr_has_column_or_subquery(expr)
                || expr_has_column_or_subquery(low)
                || expr_has_column_or_subquery(high)
        }
        Expr::InList { expr, list, .. } => {
            expr_has_column_or_subquery(expr) || list.iter().any(expr_has_column_or_subquery)
        }
        Expr::Like { expr, pattern, .. } => {
            expr_has_column_or_subquery(expr) || expr_has_column_or_subquery(pattern)
        }
        Expr::Substring {
            expr,
            substring_from,
            substring_for,
            ..
        } => {
            expr_has_column_or_subquery(expr)
                || substring_from
                    .as_deref()
                    .is_some_and(expr_has_column_or_subquery)
                || substring_for
                    .as_deref()
                    .is_some_and(expr_has_column_or_subquery)
        }
        Expr::Case {
            operand,
            conditions,
            results,
            else_result,
        } => {
            operand.as_deref().is_some_and(expr_has_column_or_subquery)
                || conditions.iter().any(expr_has_column_or_subquery)
                || results.iter().any(expr_has_column_or_subquery)
                || else_result
                    .as_deref()
                    .is_some_and(expr_has_column_or_subquery)
        }
        Expr::Function(f) => match &f.args {
            FunctionArguments::List(args) => args.args.iter().any(|arg| match arg {
                FunctionArg::Unnamed(FunctionArgExpr::Expr(e)) => expr_has_column_or_subquery(e),
                _ => false,
            }),
            _ => false,
        },
        _ => false,
    }
}

fn cell_to_ast(cell: &Cell) -> Option<Expr> {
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

fn fold_constant_expr(
    expr: &Expr,
    expected: Option<&Kind>,
    context: EvalContext<'_>,
) -> Option<TypedScalar> {
    if let Some(scalar) = literal_scalar(expr, expected) {
        return Some(scalar);
    }
    if expr_has_column_or_subquery(expr)
        || contains_aggregate(expr)
        || crate::expr::contains_sleep(expr)
    {
        return None;
    }
    let kind = crate::bind::validate_expr_in(expr, None, context).ok()?;
    if !supported_column_kind(&kind) {
        return None;
    }
    let cell = crate::expr::eval(expr, None, &[], context).ok()?;
    TypedScalar::new(kind, cell).ok()
}

fn fold_constant_ast(expr: &mut Expr, context: EvalContext<'_>) {
    if matches!(
        crate::bind::unparenthesized(expr),
        Expr::Value(_) | Expr::TypedString { .. }
    ) {
        return;
    }
    if !expr_has_column_or_subquery(expr)
        && !contains_aggregate(expr)
        && !crate::expr::contains_sleep(expr)
        && let Ok(kind) = crate::bind::validate_expr_in(expr, None, context)
        && supported_column_kind(&kind)
        && let Ok(cell) = crate::expr::eval(expr, None, &[], context)
        && let Some(lit) = cell_to_ast(&cell)
        && crate::bind::validate_expr_in(&lit, None, context)
            .ok()
            .as_ref()
            == Some(&kind)
    {
        *expr = lit;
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

fn detach_subqueries(expr: &mut Expr, scope: &mut SubqueryScope<'_>) -> Result<Option<()>> {
    match expr {
        Expr::Nested(inner) => detach_subqueries(inner, scope),
        Expr::Subquery(subquery) => {
            let Some((plan, schema, _, _)) = compile_select_with_state(
                subquery,
                scope.shared,
                scope.view,
                scope.context,
                scope.cancel,
            )?
            else {
                return Ok(None);
            };
            if plan.output_width != 1 || schema.fields.len() != 1 {
                return Ok(None);
            }
            let kind = schema.fields[0].kind.clone();
            let index = scope.scalars.len();
            scope.scalars.push((plan, kind));
            *expr = Expr::Value(Value::Placeholder(format!(
                "{SCALAR_PLACEHOLDER_PREFIX}{index}"
            )));
            Ok(Some(()))
        }
        Expr::InSubquery {
            expr: target,
            subquery,
            negated,
        } => {
            if detach_subqueries(target, scope)?.is_none() {
                return Ok(None);
            }
            let Some((plan, schema, _, _)) = compile_select_with_state(
                subquery,
                scope.shared,
                scope.view,
                scope.context,
                scope.cancel,
            )?
            else {
                return Ok(None);
            };
            if plan.output_width != 1 || schema.fields.len() != 1 {
                return Ok(None);
            }
            let kind = schema.fields[0].kind.clone();
            let index = scope.ins.len();
            scope.ins.push((plan, kind));
            let target_box = std::mem::replace(target.as_mut(), Expr::Value(Value::Null));
            *expr = Expr::InList {
                expr: Box::new(target_box),
                list: vec![Expr::Value(Value::Placeholder(format!(
                    "{INSUB_PLACEHOLDER_PREFIX}{index}"
                )))],
                negated: *negated,
            };
            Ok(Some(()))
        }
        Expr::UnaryOp { expr: inner, .. }
        | Expr::IsNull(inner)
        | Expr::IsNotNull(inner)
        | Expr::Extract { expr: inner, .. } => detach_subqueries(inner, scope),
        Expr::BinaryOp { left, right, .. } => {
            if detach_subqueries(left, scope)?.is_none() {
                return Ok(None);
            }
            detach_subqueries(right, scope)
        }
        Expr::Between {
            expr: target,
            low,
            high,
            ..
        } => {
            if detach_subqueries(target, scope)?.is_none()
                || detach_subqueries(low, scope)?.is_none()
            {
                return Ok(None);
            }
            detach_subqueries(high, scope)
        }
        Expr::InList {
            expr: target, list, ..
        } => {
            if detach_subqueries(target, scope)?.is_none() {
                return Ok(None);
            }
            for item in list {
                if detach_subqueries(item, scope)?.is_none() {
                    return Ok(None);
                }
            }
            Ok(Some(()))
        }
        Expr::Like {
            expr: target,
            pattern,
            ..
        } => {
            if detach_subqueries(target, scope)?.is_none() {
                return Ok(None);
            }
            detach_subqueries(pattern, scope)
        }
        Expr::Substring {
            expr: target,
            substring_from,
            substring_for,
            ..
        } => {
            if detach_subqueries(target, scope)?.is_none() {
                return Ok(None);
            }
            if let Some(f) = substring_from.as_deref_mut()
                && detach_subqueries(f, scope)?.is_none()
            {
                return Ok(None);
            }
            if let Some(l) = substring_for.as_deref_mut()
                && detach_subqueries(l, scope)?.is_none()
            {
                return Ok(None);
            }
            Ok(Some(()))
        }
        Expr::Case {
            operand,
            conditions,
            results,
            else_result,
        } => {
            if let Some(op) = operand.as_deref_mut()
                && detach_subqueries(op, scope)?.is_none()
            {
                return Ok(None);
            }
            for c in conditions {
                if detach_subqueries(c, scope)?.is_none() {
                    return Ok(None);
                }
            }
            for r in results {
                if detach_subqueries(r, scope)?.is_none() {
                    return Ok(None);
                }
            }
            if let Some(e) = else_result.as_deref_mut()
                && detach_subqueries(e, scope)?.is_none()
            {
                return Ok(None);
            }
            Ok(Some(()))
        }
        Expr::Function(f) => {
            if let FunctionArguments::List(args) = &mut f.args {
                for arg in &mut args.args {
                    if let FunctionArg::Unnamed(FunctionArgExpr::Expr(e)) = arg
                        && detach_subqueries(e, scope)?.is_none()
                    {
                        return Ok(None);
                    }
                }
            }
            Ok(Some(()))
        }
        _ => Ok(Some(())),
    }
}

fn split_conjuncts(expr: &Expr, out: &mut Vec<Expr>) {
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

fn split_disjuncts(expr: &Expr, out: &mut Vec<Expr>) {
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

fn simple_function_args(expr: &Expr) -> Option<(&sqlparser::ast::Function, &[FunctionArg])> {
    let Expr::Function(f) = crate::bind::unparenthesized(expr) else {
        return None;
    };
    if f.over.is_some()
        || f.filter.is_some()
        || f.null_treatment.is_some()
        || !f.within_group.is_empty()
        || !matches!(f.parameters, FunctionArguments::None)
    {
        return None;
    }
    let FunctionArguments::List(args) = &f.args else {
        return None;
    };
    if !args.clauses.is_empty() {
        return None;
    }
    Some((f, args.args.as_slice()))
}

fn is_distinct_function(f: &sqlparser::ast::Function) -> Option<bool> {
    let FunctionArguments::List(args) = &f.args else {
        return None;
    };
    match args.duplicate_treatment {
        None => Some(false),
        Some(DuplicateTreatment::Distinct) => Some(true),
        Some(DuplicateTreatment::All) => None,
    }
}

fn is_aggregate_name(name: &str) -> bool {
    matches!(
        name.to_ascii_lowercase().as_str(),
        "count"
            | "sum"
            | "avg"
            | "min"
            | "max"
            | "median"
            | "group_concat"
            | "any_value"
            | "bit_and"
            | "bit_or"
            | "bit_xor"
            | "var_pop"
            | "variance"
            | "var_samp"
            | "std"
            | "stddev"
            | "stddev_pop"
            | "stddev_samp"
    )
}

fn collect_slots(expr: &Expr, out: &mut BTreeSet<usize>) -> bool {
    collect_slots_with(expr, out, None)
}

fn collect_slots_with(
    expr: &Expr,
    out: &mut BTreeSet<usize>,
    mut outer_out: Option<&mut BTreeSet<usize>>,
) -> bool {
    let flow = visit_expressions(expr, |node| match node {
        Expr::Subquery(_) | Expr::InSubquery { .. } | Expr::Exists { .. } => ControlFlow::Break(()),
        Expr::Identifier(id) => {
            if let Some(index) = id
                .value
                .strip_prefix("__mors_join_")
                .and_then(|s| s.parse::<usize>().ok())
            {
                out.insert(index);
                ControlFlow::Continue(())
            } else if let Some(outer_set) = outer_out.as_deref_mut()
                && let Some(index) = id
                    .value
                    .strip_prefix(OUTER_SLOT_PREFIX)
                    .and_then(|s| s.parse::<usize>().ok())
            {
                outer_set.insert(index);
                ControlFlow::Continue(())
            } else if id.value.starts_with('@') {
                ControlFlow::Continue(())
            } else {
                ControlFlow::Break(())
            }
        }
        _ => ControlFlow::Continue(()),
    });
    flow.is_continue()
}

fn supported_column_kind(_kind: &Kind) -> bool {
    true
}

fn supported_key_kind(kind: &Kind) -> bool {
    !matches!(kind, Kind::Json | Kind::Vector(_) | Kind::Vector64(_))
}

fn remap_expr_to_local(expr: &Expr, base: usize, schema: &Schema) -> Option<Expr> {
    Some(match crate::bind::unparenthesized(expr) {
        Expr::Identifier(id) => {
            let global: usize = id.value.strip_prefix("__mors_join_")?.parse().ok()?;
            let local = global.checked_sub(base)?;
            let field = schema.fields.get(local)?;
            Expr::Identifier(Ident::new(&field.name))
        }
        Expr::Value(_) | Expr::TypedString { .. } => {
            if placeholder_index(expr, SCALAR_PLACEHOLDER_PREFIX).is_some()
                || placeholder_index(expr, INSUB_PLACEHOLDER_PREFIX).is_some()
            {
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
/// the stored single-precision value. Integer literals stay exact.
fn float_membership_literal(target: &Kind, kind: &Kind, cell: &Cell) -> Option<Cell> {
    if !matches!(target, Kind::Float | Kind::Float32) || *cell == Cell::Null {
        return Some(cell.clone());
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
    Some(cell.clone())
}

fn literal_scalar(expr: &Expr, expected: Option<&Kind>) -> Option<TypedScalar> {
    let expr = crate::bind::unparenthesized(expr);
    if matches!(expr, Expr::Value(Value::Null)) {
        return TypedScalar::new(expected.cloned().unwrap_or(Kind::Bool), Cell::Null).ok();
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
    if let Expr::Value(Value::SingleQuotedString(s)) = expr {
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
        let kind = if expected.is_some() {
            Kind::Text
        } else if s.is_empty() {
            Kind::Char(0)
        } else {
            Kind::Varchar(s.chars().count())
        };
        return TypedScalar::new(kind, Cell::Text(s.clone())).ok();
    }
    if let Some(kind) = crate::decimal::arithmetic_literal(expr).ok().flatten() {
        let cell = crate::decimal::arithmetic_literal_value(expr)
            .ok()
            .flatten()?;
        if matches!(kind, Kind::Decimal(1..=38, _)) {
            return TypedScalar::new(kind, cell).ok();
        }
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

struct CompileEnv<'a> {
    context: EvalContext<'a>,
    scalar_kinds: &'a [Kind],
    in_kinds: &'a [Kind],
}

fn same_comparison_domain(l: &Kind, r: &Kind) -> bool {
    let numeric =
        |k: &Kind| k.is_integer() || matches!(k, Kind::Decimal(..) | Kind::Float | Kind::Float32);
    (*l == Kind::Date && *r == Kind::Date)
        || (l.is_text() && r.is_text())
        || (numeric(l) && numeric(r))
}

type CustomSlotLookup<'a> = dyn Fn(&Expr) -> Option<(SlotId, Kind)> + 'a;

fn compile_bound_expr(
    expr: &Expr,
    slot_lookup: &dyn Fn(usize) -> Option<(SlotId, Kind)>,
    expected_kind: Option<&Kind>,
    cenv: &CompileEnv<'_>,
) -> Option<BoundExpr> {
    compile_bound_expr_with_custom(expr, slot_lookup, expected_kind, cenv, None)
}

fn compile_scalar_fallback(
    expr: &Expr,
    slot_lookup: &dyn Fn(usize) -> Option<(SlotId, Kind)>,
    cenv: &CompileEnv<'_>,
    custom: Option<&CustomSlotLookup<'_>>,
) -> Option<BoundExpr> {
    if contains_aggregate(expr) {
        return None;
    }
    let mut rewritten = expr.clone();
    let mut sources: Vec<FallbackSource> = Vec::new();
    let mut kinds: Vec<Kind> = Vec::new();
    let mut names: Vec<String> = Vec::new();
    let mut chunk_slots: HashMap<u16, String> = HashMap::new();
    let mut sub_slots: HashMap<usize, String> = HashMap::new();

    let flow = visit_expressions_mut(&mut rewritten, |node| {
        if matches!(
            node,
            Expr::Subquery(_)
                | Expr::InSubquery { .. }
                | Expr::Exists { .. }
                | Expr::Value(
                    Value::SingleQuotedByteStringLiteral(_)
                        | Value::DoubleQuotedByteStringLiteral(_)
                        | Value::HexStringLiteral(_)
                )
        ) {
            return ControlFlow::Break(());
        }
        if let Expr::Identifier(id) = node
            && id.value.starts_with('@')
        {
            return ControlFlow::Break(());
        }
        if let Expr::CompoundIdentifier(parts) = node
            && parts.first().is_some_and(|p| p.value.starts_with('@'))
        {
            return ControlFlow::Break(());
        }
        if let Expr::Function(f) = node {
            if f.over.is_some() {
                return ControlFlow::Break(());
            }
            let fname = f.name.to_string().to_ascii_lowercase();
            if matches!(
                fname.as_str(),
                "char" | "serial_extract" | "encode" | "decode" | "split_part"
            ) {
                return ControlFlow::Break(());
            }
        }
        if placeholder_index(node, INSUB_PLACEHOLDER_PREFIX).is_some()
            || placeholder_index(node, CORR_PLACEHOLDER_PREFIX).is_some()
        {
            return ControlFlow::Break(());
        }
        if let Some(lookup) = custom
            && let Some((slot, kind)) = lookup(node)
        {
            if !supported_column_kind(&kind) {
                return ControlFlow::Break(());
            }
            let name = chunk_slots.entry(slot.0).or_insert_with(|| {
                let name = format!("__mors_sf_{}", sources.len());
                sources.push(FallbackSource::ChunkSlot(slot));
                kinds.push(kind);
                names.push(name.clone());
                name
            });
            *node = Expr::Identifier(Ident::new(name.as_str()));
            return ControlFlow::Continue(());
        }
        if let Some(global) = slot_index(node) {
            let Some((slot, kind)) = slot_lookup(global) else {
                return ControlFlow::Break(());
            };
            if !supported_column_kind(&kind) {
                return ControlFlow::Break(());
            }
            let name = chunk_slots.entry(slot.0).or_insert_with(|| {
                let name = format!("__mors_sf_{}", sources.len());
                sources.push(FallbackSource::ChunkSlot(slot));
                kinds.push(kind);
                names.push(name.clone());
                name
            });
            *node = Expr::Identifier(Ident::new(name.as_str()));
            return ControlFlow::Continue(());
        }
        if let Some(index) = placeholder_index(node, SCALAR_PLACEHOLDER_PREFIX) {
            let Some(kind) = cenv.scalar_kinds.get(index).cloned() else {
                return ControlFlow::Break(());
            };
            if !supported_column_kind(&kind) {
                return ControlFlow::Break(());
            }
            let name = sub_slots.entry(index).or_insert_with(|| {
                let name = format!("__mors_sf_{}", sources.len());
                sources.push(FallbackSource::ScalarSubquery(index));
                kinds.push(kind);
                names.push(name.clone());
                name
            });
            *node = Expr::Identifier(Ident::new(name.as_str()));
            return ControlFlow::Continue(());
        }
        ControlFlow::Continue(())
    });
    if flow.is_break() {
        return None;
    }
    let mut schema = super::schema(kinds);
    for (field, name) in schema.fields.iter_mut().zip(names) {
        field.name = name;
    }
    let kind = crate::bind::validate_expr_in(&rewritten, Some(&schema), cenv.context).ok()?;
    if !supported_column_kind(&kind) {
        return None;
    }
    Some(BoundExpr::ScalarFallback(Box::new(ScalarFallbackExpr {
        expr: rewritten,
        sources,
        schema,
        kind,
    })))
}

fn compile_bound_expr_with_custom(
    expr: &Expr,
    slot_lookup: &dyn Fn(usize) -> Option<(SlotId, Kind)>,
    expected_kind: Option<&Kind>,
    cenv: &CompileEnv<'_>,
    custom: Option<&CustomSlotLookup<'_>>,
) -> Option<BoundExpr> {
    if let Some(bound) = compile_bound_expr_fast(expr, slot_lookup, expected_kind, cenv, custom) {
        return Some(bound);
    }
    compile_scalar_fallback(expr, slot_lookup, cenv, custom)
}

fn compile_bound_expr_fast(
    expr: &Expr,
    slot_lookup: &dyn Fn(usize) -> Option<(SlotId, Kind)>,
    expected_kind: Option<&Kind>,
    cenv: &CompileEnv<'_>,
    custom: Option<&CustomSlotLookup<'_>>,
) -> Option<BoundExpr> {
    if let Some(lookup) = custom
        && let Some((slot, kind)) = lookup(expr)
    {
        if !supported_column_kind(&kind) {
            return None;
        }
        return Some(BoundExpr::Slot { slot, kind });
    }
    if let Some(global) = slot_index(expr) {
        let (slot, kind) = slot_lookup(global)?;
        if !supported_column_kind(&kind) {
            return None;
        }
        return Some(BoundExpr::Slot { slot, kind });
    }
    if let Some(index) = placeholder_index(expr, SCALAR_PLACEHOLDER_PREFIX) {
        let kind = cenv.scalar_kinds.get(index)?.clone();
        return Some(BoundExpr::ScalarSubquery { index, kind });
    }
    if let Some(scalar) = fold_constant_expr(expr, expected_kind, cenv.context) {
        return Some(BoundExpr::Const(scalar));
    }
    match crate::bind::unparenthesized(expr) {
        Expr::Extract {
            field: DateTimeField::Year,
            expr: inner,
            ..
        } => {
            let inner = compile_bound_expr_with_custom(
                inner,
                slot_lookup,
                Some(&Kind::Date),
                cenv,
                custom,
            )?;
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
            let target = compile_bound_expr_with_custom(
                inner,
                slot_lookup,
                Some(&Kind::Text),
                cenv,
                custom,
            )?;
            if !target.kind().is_text() {
                return None;
            }
            let from = compile_bound_expr_with_custom(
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
                Some(e) => Some(compile_bound_expr_with_custom(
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
                let target = compile_bound_expr_with_custom(
                    expr_args[0],
                    slot_lookup,
                    Some(&Kind::Text),
                    cenv,
                    custom,
                )?;
                if !target.kind().is_text() {
                    return None;
                }
                let from = compile_bound_expr_with_custom(
                    expr_args[1],
                    slot_lookup,
                    Some(&Kind::Int),
                    cenv,
                    custom,
                )?;
                if !from.kind().is_integer() {
                    return None;
                }
                let len = if expr_args.len() == 3 {
                    let l = compile_bound_expr_with_custom(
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
            } else {
                None
            }
        }
        Expr::UnaryOp {
            op: UnaryOperator::Minus,
            expr: inner,
        } => {
            let inner_bound =
                compile_bound_expr_with_custom(inner, slot_lookup, expected_kind, cenv, custom)?;
            let kind = inner_bound.kind().clone();
            let zero = Expr::Value(Value::Number("0".into(), false));
            let zero_bound = BoundExpr::Const(TypedScalar::new(Kind::Int, Cell::Int(0)).ok()?);
            if matches!(kind, Kind::Decimal(1..=38, _)) {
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
                    left_expr: Box::new(zero),
                    right_expr: Box::new(inner.as_ref().clone()),
                    left_kind: Kind::Int,
                    right_kind: kind,
                    plan,
                })
            } else {
                let out_kind = crate::arithmetic::validate(
                    &BinaryOperator::Minus,
                    &zero,
                    &Kind::Int,
                    inner,
                    &kind,
                )
                .ok()?;
                Some(BoundExpr::ScalarBinary {
                    op: BinaryOperator::Minus,
                    left: Box::new(zero_bound),
                    right: Box::new(inner_bound),
                    kind: out_kind,
                })
            }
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
            let l_bound = compile_bound_expr_with_custom(left, slot_lookup, None, cenv, custom)?;
            let r_bound = compile_bound_expr_with_custom(right, slot_lookup, None, cenv, custom)?;
            let l_kind = l_bound.kind().clone();
            let r_kind = r_bound.kind().clone();
            if let Some(plan) =
                crate::decimal::arithmetic_plan(op, left, &l_kind, right, &r_kind).ok()?
                && matches!(plan.result(), Kind::Decimal(1..=38, _))
            {
                let l_box = Box::new(l_bound);
                let r_box = Box::new(r_bound);
                let l_ast = Box::new(left.as_ref().clone());
                let r_ast = Box::new(right.as_ref().clone());
                return Some(match op {
                    BinaryOperator::Plus => BoundExpr::Add {
                        left: l_box,
                        right: r_box,
                        left_expr: l_ast,
                        right_expr: r_ast,
                        left_kind: l_kind,
                        right_kind: r_kind,
                        plan,
                    },
                    BinaryOperator::Minus => BoundExpr::Subtract {
                        left: l_box,
                        right: r_box,
                        left_expr: l_ast,
                        right_expr: r_ast,
                        left_kind: l_kind,
                        right_kind: r_kind,
                        plan,
                    },
                    BinaryOperator::Multiply => BoundExpr::Multiply {
                        left: l_box,
                        right: r_box,
                        left_expr: l_ast,
                        right_expr: r_ast,
                        left_kind: l_kind,
                        right_kind: r_kind,
                        plan,
                    },
                    BinaryOperator::Divide => BoundExpr::Divide {
                        left: l_box,
                        right: r_box,
                        left_expr: l_ast,
                        right_expr: r_ast,
                        left_kind: l_kind,
                        right_kind: r_kind,
                        plan,
                    },
                    _ => unreachable!(),
                });
            }
            let out_kind = crate::arithmetic::validate(op, left, &l_kind, right, &r_kind).ok()?;
            if !supported_column_kind(&out_kind) {
                return None;
            }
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
            if conditions.is_empty() || conditions.len() != results.len() {
                return None;
            }
            let bound_op = match operand.as_deref() {
                Some(op) => Some(compile_bound_expr_with_custom(
                    op,
                    slot_lookup,
                    None,
                    cenv,
                    custom,
                )?),
                None => None,
            };
            let mut bound_results = Vec::with_capacity(results.len());
            let mut bound_conds = Vec::with_capacity(conditions.len());
            for (cond, res) in conditions.iter().zip(results) {
                let pred = if let Some(op_expr) = operand.as_deref() {
                    let op_left =
                        compile_bound_expr_with_custom(op_expr, slot_lookup, None, cenv, custom)?;
                    let val_right = compile_bound_expr_with_custom(
                        cond,
                        slot_lookup,
                        Some(op_left.kind()),
                        cenv,
                        custom,
                    )?;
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
                        op: BinaryOperator::Eq,
                        right: Box::new(val_right),
                    }
                } else {
                    compile_bound_predicate_with_custom(cond, slot_lookup, cenv, custom)?
                };
                bound_conds.push(pred);
                bound_results.push(compile_bound_expr_with_custom(
                    res,
                    slot_lookup,
                    expected_kind,
                    cenv,
                    custom,
                )?);
            }
            let else_bound = if let Some(e) = else_result.as_deref() {
                compile_bound_expr_with_custom(e, slot_lookup, expected_kind, cenv, custom)?
            } else {
                let null_kind = bound_results[0].kind().clone();
                BoundExpr::Const(TypedScalar::new(null_kind, Cell::Null).ok()?)
            };
            let result_kind = crate::conditional::validate_case(
                operand.as_deref(),
                conditions,
                results,
                else_result.as_deref(),
                |e| {
                    if let Some(op) = &bound_op
                        && std::ptr::eq(e, operand.as_deref().unwrap())
                    {
                        return Ok(op.kind().clone());
                    }
                    for (r_ast, r_bound) in results.iter().zip(&bound_results) {
                        if std::ptr::eq(e, r_ast) {
                            return Ok(r_bound.kind().clone());
                        }
                    }
                    if let Some(e_ast) = else_result.as_deref()
                        && std::ptr::eq(e, e_ast)
                    {
                        return Ok(else_bound.kind().clone());
                    }
                    Ok(Kind::Bool)
                },
                crate::bind::validate_comparison_operands,
            )
            .ok()?;
            if !supported_column_kind(&result_kind) {
                return None;
            }
            Some(BoundExpr::Case {
                branches: bound_conds.into_iter().zip(bound_results).collect(),
                else_branch: Box::new(else_bound),
                kind: result_kind,
            })
        }
        _ => None,
    }
}

fn compile_bound_predicate(
    expr: &Expr,
    slot_lookup: &dyn Fn(usize) -> Option<(SlotId, Kind)>,
    cenv: &CompileEnv<'_>,
) -> Option<BoundPredicate> {
    compile_bound_predicate_with_custom(expr, slot_lookup, cenv, None)
}

fn compile_bound_predicate_with_custom(
    expr: &Expr,
    slot_lookup: &dyn Fn(usize) -> Option<(SlotId, Kind)>,
    cenv: &CompileEnv<'_>,
    custom: Option<&CustomSlotLookup<'_>>,
) -> Option<BoundPredicate> {
    if let Some(pred) = compile_bound_predicate_fast(expr, slot_lookup, cenv, custom) {
        return Some(pred);
    }
    let bound = compile_scalar_fallback(expr, slot_lookup, cenv, custom)?;
    if matches!(
        bound.kind(),
        Kind::Json | Kind::Vector(_) | Kind::Vector64(_)
    ) {
        return None;
    }
    Some(BoundPredicate::Expr(Box::new(bound)))
}

fn balance_boolean_chains(root: &mut Expr) {
    let mut worklist: Vec<*mut Expr> = vec![root as *mut Expr];
    while let Some(ptr) = worklist.pop() {
        // Safety: every pointer in `worklist` points to a distinct disjoint node
        // owned by `root`, and children are only pushed after replacing/matching `ptr`.
        let node = unsafe { &mut *ptr };
        match node {
            Expr::Nested(inner) => worklist.push(inner.as_mut() as *mut Expr),
            Expr::UnaryOp { expr: inner, .. } => worklist.push(inner.as_mut() as *mut Expr),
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
                    let mut down = vec![node as *mut Expr];
                    while let Some(cur_ptr) = down.pop() {
                        let cur = unsafe { &mut *cur_ptr };
                        if let Expr::BinaryOp { left, op, right } = cur
                            && *op == target_op
                        {
                            down.push(right.as_mut() as *mut Expr);
                            down.push(left.as_mut() as *mut Expr);
                        } else {
                            worklist.push(cur_ptr);
                        }
                    }
                }
            }
            Expr::BinaryOp { left, right, .. } => {
                worklist.push(right.as_mut() as *mut Expr);
                worklist.push(left.as_mut() as *mut Expr);
            }
            _ => {}
        }
    }
}

fn collect_bool_chain<'a>(expr: &'a Expr, target_op: &BinaryOperator) -> Vec<&'a Expr> {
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

fn fold_balanced<T>(mut layer: Vec<T>, combine: impl Fn(T, T) -> T) -> Option<T> {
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

fn compile_bound_predicate_fast(
    expr: &Expr,
    slot_lookup: &dyn Fn(usize) -> Option<(SlotId, Kind)>,
    cenv: &CompileEnv<'_>,
    custom: Option<&CustomSlotLookup<'_>>,
) -> Option<BoundPredicate> {
    match crate::bind::unparenthesized(expr) {
        Expr::BinaryOp {
            op: BinaryOperator::And,
            ..
        } => {
            let parts = collect_bool_chain(expr, &BinaryOperator::And);
            let mut compiled = Vec::with_capacity(parts.len());
            for part in parts {
                compiled.push(compile_bound_predicate_with_custom(
                    part,
                    slot_lookup,
                    cenv,
                    custom,
                )?);
            }
            fold_balanced(compiled, |a, b| {
                BoundPredicate::And(Box::new(a), Box::new(b))
            })
        }
        Expr::BinaryOp {
            op: BinaryOperator::Or,
            ..
        } => {
            let parts = collect_bool_chain(expr, &BinaryOperator::Or);
            let mut compiled = Vec::with_capacity(parts.len());
            for part in parts {
                compiled.push(compile_bound_predicate_with_custom(
                    part,
                    slot_lookup,
                    cenv,
                    custom,
                )?);
            }
            fold_balanced(compiled, |a, b| {
                BoundPredicate::Or(Box::new(a), Box::new(b))
            })
        }
        Expr::UnaryOp {
            op: UnaryOperator::Not,
            expr: inner,
        } => Some(BoundPredicate::Not(Box::new(
            compile_bound_predicate_with_custom(inner, slot_lookup, cenv, custom)?,
        ))),
        Expr::BinaryOp { left, op, right }
            if matches!(
                op,
                BinaryOperator::Eq
                    | BinaryOperator::NotEq
                    | BinaryOperator::Lt
                    | BinaryOperator::LtEq
                    | BinaryOperator::Gt
                    | BinaryOperator::GtEq
            ) =>
        {
            let l_probe = compile_bound_expr_with_custom(left, slot_lookup, None, cenv, custom);
            let r_probe = compile_bound_expr_with_custom(right, slot_lookup, None, cenv, custom);
            let (l, r) = match (l_probe, r_probe) {
                (Some(l), Some(r)) => (l, r),
                (Some(l), None) => {
                    let r = compile_bound_expr_with_custom(
                        right,
                        slot_lookup,
                        Some(l.kind()),
                        cenv,
                        custom,
                    )?;
                    (l, r)
                }
                (None, Some(r)) => {
                    let l = compile_bound_expr_with_custom(
                        left,
                        slot_lookup,
                        Some(r.kind()),
                        cenv,
                        custom,
                    )?;
                    (l, r)
                }
                (None, None) => return None,
            };
            if !same_comparison_domain(l.kind(), r.kind())
                || !supported_key_kind(l.kind())
                || !supported_key_kind(r.kind())
                || matches!(l.kind(), Kind::Decimal(39.., _))
                || matches!(r.kind(), Kind::Decimal(39.., _))
            {
                return None;
            }
            Some(BoundPredicate::Compare {
                left: Box::new(l),
                op: op.clone(),
                right: Box::new(r),
            })
        }
        Expr::Between {
            expr: target,
            negated,
            low,
            high,
        } => {
            let t = compile_bound_expr_with_custom(target, slot_lookup, None, cenv, custom)?;
            let lo =
                compile_bound_expr_with_custom(low, slot_lookup, Some(t.kind()), cenv, custom)?;
            let hi =
                compile_bound_expr_with_custom(high, slot_lookup, Some(t.kind()), cenv, custom)?;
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
            let t = compile_bound_expr_with_custom(target, slot_lookup, None, cenv, custom)?;
            if !supported_key_kind(t.kind()) {
                return None;
            }
            if let [single] = list.as_slice()
                && let Some(index) = placeholder_index(single, INSUB_PLACEHOLDER_PREFIX)
            {
                let sub_kind = cenv.in_kinds.get(index)?;
                if !same_comparison_domain(t.kind(), sub_kind) {
                    return None;
                }
                return Some(BoundPredicate::InSubquery {
                    expr: Box::new(t),
                    index,
                    negated: *negated,
                });
            }
            let mut items = Vec::with_capacity(list.len());
            let mut const_atoms = Some(HashSet::new());
            let mut has_null_const = false;
            for item in list {
                let b = compile_bound_expr_with_custom(
                    item,
                    slot_lookup,
                    Some(t.kind()),
                    cenv,
                    custom,
                )?;
                if !same_comparison_domain(t.kind(), b.kind()) {
                    return None;
                }
                if let (Some(set), BoundExpr::Const(scalar)) = (&mut const_atoms, &b) {
                    let cell = scalar.value();
                    if *cell == Cell::Null {
                        has_null_const = true;
                    } else if let Some(cell) =
                        float_membership_literal(t.kind(), scalar.kind(), cell)
                    {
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
            expr: Box::new(compile_bound_expr_with_custom(
                inner,
                slot_lookup,
                None,
                cenv,
                custom,
            )?),
            negated: false,
        }),
        Expr::IsNotNull(inner) => Some(BoundPredicate::IsNull {
            expr: Box::new(compile_bound_expr_with_custom(
                inner,
                slot_lookup,
                None,
                cenv,
                custom,
            )?),
            negated: true,
        }),
        Expr::Like {
            negated,
            any: false,
            expr: target,
            pattern,
            escape_char,
        } => {
            let target = compile_bound_expr_with_custom(target, slot_lookup, None, cenv, custom)?;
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

fn is_aggregate_call(expr: &Expr) -> Option<&sqlparser::ast::Function> {
    let Expr::Function(f) = crate::bind::unparenthesized(expr) else {
        return None;
    };
    if f.over.is_none()
        && f.filter.is_none()
        && f.null_treatment.is_none()
        && f.within_group.is_empty()
        && matches!(f.parameters, FunctionArguments::None)
        && is_aggregate_name(&f.name.to_string())
    {
        Some(f)
    } else {
        None
    }
}

fn contains_aggregate(expr: &Expr) -> bool {
    if is_aggregate_call(expr).is_some() {
        return true;
    }
    match crate::bind::unparenthesized(expr) {
        Expr::UnaryOp { expr, .. }
        | Expr::Extract { expr, .. }
        | Expr::Cast { expr, .. }
        | Expr::IsNull(expr)
        | Expr::IsNotNull(expr)
        | Expr::IsTrue(expr)
        | Expr::IsNotTrue(expr)
        | Expr::IsFalse(expr)
        | Expr::IsNotFalse(expr)
        | Expr::IsUnknown(expr)
        | Expr::IsNotUnknown(expr) => contains_aggregate(expr),
        Expr::BinaryOp { left, right, .. } => contains_aggregate(left) || contains_aggregate(right),
        Expr::Between {
            expr, low, high, ..
        } => contains_aggregate(expr) || contains_aggregate(low) || contains_aggregate(high),
        Expr::InList { expr, list, .. } => {
            contains_aggregate(expr) || list.iter().any(contains_aggregate)
        }
        Expr::Like { expr, .. } | Expr::Substring { expr, .. } => contains_aggregate(expr),
        Expr::Case {
            operand,
            conditions,
            results,
            else_result,
        } => {
            operand.as_deref().is_some_and(contains_aggregate)
                || conditions.iter().any(contains_aggregate)
                || results.iter().any(contains_aggregate)
                || else_result.as_deref().is_some_and(contains_aggregate)
        }
        Expr::Function(f) => {
            let in_args = match &f.args {
                FunctionArguments::List(args) => args.args.iter().any(|arg| match arg {
                    FunctionArg::Unnamed(FunctionArgExpr::Expr(e)) => contains_aggregate(e),
                    _ => false,
                }),
                _ => false,
            };
            let in_over = matches!(&f.over, Some(sqlparser::ast::WindowType::WindowSpec(spec)) if {
                spec.partition_by.iter().any(contains_aggregate)
                    || spec.order_by.iter().any(|o| contains_aggregate(&o.expr))
            });
            in_args || in_over
        }
        _ => false,
    }
}

fn is_null_literal(expr: &Expr) -> bool {
    matches!(crate::bind::unparenthesized(expr), Expr::Value(Value::Null))
}

fn agg_bad_arg_error(name: &str, kind: &Kind, arg: &Expr) -> Error {
    let type_name = if crate::aggregate::boolean_expression(arg) {
        "BOOL"
    } else if name == "median"
        && matches!(
            crate::bind::unparenthesized(arg),
            Expr::Value(Value::SingleQuotedString(s) | Value::DoubleQuotedString(s)) if s.is_empty()
        )
    {
        "CHAR"
    } else {
        crate::vector_ops::type_name(kind, arg)
    };
    Error::new(
        20203,
        "HY000",
        format!("invalid argument aggregate function {name}, bad value [{type_name}]"),
    )
}

fn compile_agg_arg(
    arg: &Expr,
    slot_lookup: &dyn Fn(usize) -> Option<(SlotId, Kind)>,
    cenv: &CompileEnv<'_>,
) -> Result<Option<(BoundExpr, Kind)>> {
    if let Some((decimal_kind, value)) = crate::aggregate::decimal_literal(arg)? {
        let scalar = TypedScalar::new(decimal_kind.clone(), value)?;
        return Ok(Some((BoundExpr::Const(scalar), decimal_kind)));
    }
    let Some(bound) = compile_bound_expr(arg, slot_lookup, None, cenv) else {
        return Ok(None);
    };
    let kind = bound.kind().clone();
    Ok(Some((bound, kind)))
}

fn parse_aggregate(
    expr: &Expr,
    slot_lookup: &dyn Fn(usize) -> Option<(SlotId, Kind)>,
    cenv: &CompileEnv<'_>,
) -> Result<Option<(AggregateSpec, Kind)>> {
    let Some(f) = is_aggregate_call(expr) else {
        return Ok(None);
    };
    let FunctionArguments::List(args) = &f.args else {
        return Ok(None);
    };
    let name = f.name.to_string().to_ascii_lowercase();
    let distinct = args.duplicate_treatment == Some(DuplicateTreatment::Distinct);

    if name == "group_concat" {
        let mut separator = ",".to_owned();
        match args.clauses.as_slice() {
            [] => {}
            [FunctionArgumentClause::Separator(Value::SingleQuotedString(value))] => {
                separator = value.clone();
            }
            _ => {
                return Err(Error::unsupported(
                    "GROUP_CONCAT modifier is not implemented",
                ));
            }
        }
        if args.args.is_empty() {
            return Err(crate::types::bad(
                "GROUP_CONCAT requires at least one argument",
            ));
        }
        let mut exprs = Vec::with_capacity(args.args.len());
        for item in &args.args {
            let FunctionArg::Unnamed(FunctionArgExpr::Expr(arg)) = item else {
                return Err(crate::types::bad("GROUP_CONCAT requires expressions"));
            };
            if contains_aggregate(arg) {
                return Ok(None);
            }
            let Some((bound, kind)) = compile_agg_arg(arg, slot_lookup, cenv)? else {
                return Ok(None);
            };
            crate::aggregate::scalar_key(&kind)?;
            exprs.push(bound);
        }
        return Ok(Some((
            AggregateSpec::GroupConcat {
                exprs,
                separator,
                distinct,
            },
            Kind::Text,
        )));
    }

    if !args.clauses.is_empty() {
        return Err(Error::unsupported("aggregate modifier is not implemented"));
    }

    if name == "count"
        && args.duplicate_treatment.is_none()
        && matches!(
            args.args.as_slice(),
            [FunctionArg::Unnamed(FunctionArgExpr::Wildcard)]
        )
    {
        return Ok(Some((AggregateSpec::CountAll, Kind::Int)));
    }

    let arg = match args.args.as_slice() {
        [FunctionArg::Unnamed(FunctionArgExpr::Expr(arg))] => arg,
        _ if matches!(name.as_str(), "bit_and" | "bit_or" | "bit_xor") => {
            return Err(crate::types::bad(
                "bitwise aggregate requires one expression",
            ));
        }
        _ if name == "median"
            || crate::aggregate::statistics::Statistic::named(&name).is_some() =>
        {
            return Err(crate::types::bad(
                "statistical aggregate requires one expression",
            ));
        }
        _ => {
            return Err(Error::unsupported(
                "aggregate requires one expression, or COUNT(*)",
            ));
        }
    };

    if contains_aggregate(arg) {
        return Ok(None);
    }

    let Some((bound, mut kind)) = compile_agg_arg(arg, slot_lookup, cenv)? else {
        return Ok(None);
    };

    if matches!(
        name.as_str(),
        "min" | "max" | "bit_and" | "bit_or" | "bit_xor"
    ) && is_null_literal(arg)
    {
        kind = Kind::Uint8;
    }

    let is_numeric_agg = matches!(name.as_str(), "sum" | "avg" | "median")
        || crate::aggregate::statistics::Statistic::named(&name).is_some();
    if is_numeric_agg {
        if is_null_literal(arg) {
            kind = Kind::Int;
        } else if crate::aggregate::boolean_expression(arg) || !kind.is_number() {
            return Err(agg_bad_arg_error(&name, &kind, arg));
        }
    }

    match name.as_str() {
        "count" => {
            if distinct {
                crate::aggregate::scalar_key(&kind)?;
                Ok(Some((AggregateSpec::CountDistinct(bound), Kind::Int)))
            } else {
                Ok(Some((AggregateSpec::Count(bound), Kind::Int)))
            }
        }
        "sum" => {
            if matches!(kind, Kind::Decimal(39.., _)) {
                return Ok(None);
            }
            if distinct {
                crate::aggregate::scalar_key(&kind)?;
            }
            let out_kind = crate::aggregate::decimal_sum_result(&kind);
            Ok(Some((
                AggregateSpec::Sum {
                    expr: bound,
                    kind,
                    distinct,
                },
                out_kind,
            )))
        }
        "avg" => {
            if matches!(kind, Kind::Decimal(39.., _)) {
                return Ok(None);
            }
            if distinct {
                crate::aggregate::scalar_key(&kind)?;
            }
            let out_kind = crate::aggregate::decimal_avg_result(&kind);
            Ok(Some((
                AggregateSpec::Avg {
                    expr: bound,
                    kind,
                    distinct,
                },
                out_kind,
            )))
        }
        "min" => {
            crate::aggregate::scalar_key(&kind)?;
            Ok(Some((AggregateSpec::Min(bound), kind)))
        }
        "max" => {
            crate::aggregate::scalar_key(&kind)?;
            Ok(Some((AggregateSpec::Max(bound), kind)))
        }
        "median" => {
            crate::aggregate::scalar_key(&kind)?;
            let out_kind = crate::aggregate::median::result_kind(&kind)?;
            Ok(Some((
                AggregateSpec::Median {
                    expr: bound,
                    kind,
                    distinct,
                },
                out_kind,
            )))
        }
        "bit_and" | "bit_or" | "bit_xor" => {
            let op = match name.as_str() {
                "bit_and" => crate::aggregate::bitwise::Bitwise::And,
                "bit_or" => crate::aggregate::bitwise::Bitwise::Or,
                _ => crate::aggregate::bitwise::Bitwise::Xor,
            };
            let out_kind = op.bind(&name, arg, &kind, args.duplicate_treatment)?;
            crate::aggregate::scalar_key(&kind)?;
            Ok(Some((AggregateSpec::Bitwise { expr: bound, op }, out_kind)))
        }
        "any_value" => {
            if matches!(
                kind,
                Kind::Vector(_) | Kind::Vector64(_) | Kind::Decimal(39.., _)
            ) {
                return Err(Error::unsupported(
                    "ANY_VALUE input type is not implemented",
                ));
            }
            if crate::aggregate::boolean_expression(arg) {
                kind = Kind::Bool;
            }
            Ok(Some((AggregateSpec::AnyValue(bound), kind)))
        }
        _ => {
            let Some(stat) = crate::aggregate::statistics::Statistic::named(&name) else {
                return Ok(None);
            };
            if matches!(kind, Kind::Decimal(39.., _)) {
                return Err(Error::unsupported(
                    "statistical aggregates with DECIMAL256 are not implemented",
                ));
            }
            crate::aggregate::scalar_key(&kind)?;
            let out_kind = crate::aggregate::decimal_avg_result(&kind);
            Ok(Some((
                AggregateSpec::Statistic {
                    expr: bound,
                    kind,
                    stat,
                    distinct,
                },
                out_kind,
            )))
        }
    }
}

const AGG_SLOT_PREFIX: &str = "__mors_agg_";

fn agg_slot_index(expr: &Expr) -> Option<usize> {
    match crate::bind::unparenthesized(expr) {
        Expr::Value(Value::Placeholder(tag)) => tag.strip_prefix(AGG_SLOT_PREFIX)?.parse().ok(),
        Expr::Identifier(id) => id.value.strip_prefix(AGG_SLOT_PREFIX)?.parse().ok(),
        _ => None,
    }
}

#[allow(clippy::too_many_arguments)]
fn rewrite_post_agg_expr(
    expr: &Expr,
    group_ast: &[Expr],
    group_kinds: &[Kind],
    base_slots: &HashMap<usize, (SlotId, Kind)>,
    cenv: &CompileEnv<'_>,
    agg_specs: &mut Vec<AggregateSpec>,
    agg_kinds: &mut Vec<Kind>,
    agg_ast_keys: &mut Vec<Expr>,
) -> Result<Option<Expr>> {
    let norm = crate::bind::unparenthesized(expr);
    if let Some(pos) = group_ast
        .iter()
        .position(|g| crate::bind::unparenthesized(g) == norm)
    {
        return Ok(Some(Expr::Value(Value::Placeholder(format!(
            "{AGG_SLOT_PREFIX}{pos}"
        )))));
    }
    if is_aggregate_call(norm).is_some() {
        let slot_idx = if let Some(prev) = agg_ast_keys.iter().position(|k| k == norm) {
            group_kinds.len() + prev
        } else {
            let Some((spec, kind)) = parse_aggregate(norm, &|g| base_slots.get(&g).cloned(), cenv)?
            else {
                return Ok(None);
            };
            let idx = group_kinds.len() + agg_specs.len();
            agg_specs.push(spec);
            agg_kinds.push(kind);
            agg_ast_keys.push(norm.clone());
            idx
        };
        return Ok(Some(Expr::Value(Value::Placeholder(format!(
            "{AGG_SLOT_PREFIX}{slot_idx}"
        )))));
    }
    macro_rules! rec {
        ($e:expr) => {
            match rewrite_post_agg_expr(
                $e,
                group_ast,
                group_kinds,
                base_slots,
                cenv,
                agg_specs,
                agg_kinds,
                agg_ast_keys,
            )? {
                Some(v) => v,
                None => return Ok(None),
            }
        };
    }
    Ok(Some(match norm {
        Expr::Identifier(_) => return Ok(None),
        Expr::Value(_) | Expr::TypedString { .. } | Expr::Interval(_) => norm.clone(),
        Expr::UnaryOp { op, expr: inner } => Expr::UnaryOp {
            op: *op,
            expr: Box::new(rec!(inner)),
        },
        Expr::BinaryOp { left, op, right } => Expr::BinaryOp {
            left: Box::new(rec!(left)),
            op: op.clone(),
            right: Box::new(rec!(right)),
        },
        Expr::Between {
            expr: target,
            negated,
            low,
            high,
        } => Expr::Between {
            expr: Box::new(rec!(target)),
            negated: *negated,
            low: Box::new(rec!(low)),
            high: Box::new(rec!(high)),
        },
        Expr::InList {
            expr: target,
            list,
            negated,
        } => {
            let mut items = Vec::with_capacity(list.len());
            for item in list {
                items.push(rec!(item));
            }
            Expr::InList {
                expr: Box::new(rec!(target)),
                list: items,
                negated: *negated,
            }
        }
        Expr::IsNull(inner) => Expr::IsNull(Box::new(rec!(inner))),
        Expr::IsNotNull(inner) => Expr::IsNotNull(Box::new(rec!(inner))),
        Expr::IsTrue(inner) => Expr::IsTrue(Box::new(rec!(inner))),
        Expr::IsNotTrue(inner) => Expr::IsNotTrue(Box::new(rec!(inner))),
        Expr::IsFalse(inner) => Expr::IsFalse(Box::new(rec!(inner))),
        Expr::IsNotFalse(inner) => Expr::IsNotFalse(Box::new(rec!(inner))),
        Expr::IsUnknown(inner) => Expr::IsUnknown(Box::new(rec!(inner))),
        Expr::IsNotUnknown(inner) => Expr::IsNotUnknown(Box::new(rec!(inner))),
        Expr::Cast {
            kind,
            expr: inner,
            data_type,
            format,
        } => Expr::Cast {
            kind: kind.clone(),
            expr: Box::new(rec!(inner)),
            data_type: data_type.clone(),
            format: format.clone(),
        },
        Expr::Tuple(items) => {
            let mut next = Vec::with_capacity(items.len());
            for item in items {
                next.push(rec!(item));
            }
            Expr::Tuple(next)
        }
        Expr::Like {
            negated,
            any,
            expr: target,
            pattern,
            escape_char,
        } => Expr::Like {
            negated: *negated,
            any: *any,
            expr: Box::new(rec!(target)),
            pattern: pattern.clone(),
            escape_char: escape_char.clone(),
        },
        Expr::Extract {
            field,
            syntax,
            expr: inner,
        } => Expr::Extract {
            field: field.clone(),
            syntax: syntax.clone(),
            expr: Box::new(rec!(inner)),
        },
        Expr::Substring {
            expr: target,
            substring_from,
            substring_for,
            special,
        } => Expr::Substring {
            expr: Box::new(rec!(target)),
            substring_from: match substring_from.as_deref() {
                Some(f) => Some(Box::new(rec!(f))),
                None => None,
            },
            substring_for: match substring_for.as_deref() {
                Some(l) => Some(Box::new(rec!(l))),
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
            let new_op = match operand.as_deref() {
                Some(op) => Some(Box::new(rec!(op))),
                None => None,
            };
            let mut new_conds = Vec::with_capacity(conditions.len());
            for c in conditions {
                new_conds.push(rec!(c));
            }
            let mut new_results = Vec::with_capacity(results.len());
            for r in results {
                new_results.push(rec!(r));
            }
            let new_else = match else_result.as_deref() {
                Some(e) => Some(Box::new(rec!(e))),
                None => None,
            };
            Expr::Case {
                operand: new_op,
                conditions: new_conds,
                results: new_results,
                else_result: new_else,
            }
        }
        Expr::Function(f) => {
            let FunctionArguments::List(args) = &f.args else {
                return Ok(None);
            };
            let mut next_args = args.args.clone();
            for arg in &mut next_args {
                match arg {
                    FunctionArg::Unnamed(FunctionArgExpr::Expr(e)) => {
                        *e = rec!(e);
                    }
                    FunctionArg::Unnamed(FunctionArgExpr::Wildcard) if f.over.is_some() => {}
                    _ => return Ok(None),
                }
            }
            let mut next_f = f.clone();
            let mut next_list = args.clone();
            next_list.args = next_args;
            next_f.args = FunctionArguments::List(next_list);
            if let Some(sqlparser::ast::WindowType::WindowSpec(spec)) = &mut next_f.over {
                for p in &mut spec.partition_by {
                    *p = rec!(p);
                }
                for o in &mut spec.order_by {
                    o.expr = rec!(&o.expr);
                }
            }
            Expr::Function(next_f)
        }
        _ => return Ok(None),
    }))
}

fn leaf_selectivity(expr: &Expr) -> f64 {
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

struct JoinEdge {
    left_table: usize,
    left_col: usize,
    left_global: usize,
    right_table: usize,
    right_col: usize,
    right_global: usize,
}

fn combine_conjuncts(exprs: Vec<Expr>) -> Option<Expr> {
    fold_balanced(exprs, |a, b| Expr::BinaryOp {
        left: Box::new(a),
        op: BinaryOperator::And,
        right: Box::new(b),
    })
}

fn combine_disjuncts(exprs: Vec<Expr>) -> Option<Expr> {
    fold_balanced(exprs, |a, b| Expr::BinaryOp {
        left: Box::new(a),
        op: BinaryOperator::Or,
        right: Box::new(b),
    })
}

fn slot_lookup_map(
    globals: &[usize],
    global_info: &[(usize, usize, Kind)],
) -> HashMap<usize, (SlotId, Kind)> {
    globals
        .iter()
        .enumerate()
        .map(|(i, &g)| (g, (SlotId(i as u16), global_info[g].2.clone())))
        .collect()
}

struct ParsedSource {
    alias: String,
    binding_factor: TableFactor,
    schema: Schema,
    base_table: Option<String>,
    is_virtual_system: bool,
    derived_op: Option<PhysicalOp>,
    est_rows: u64,
    join_type: JoinType,
    on_exprs: Vec<Expr>,
}

struct ParsedSelect<'a> {
    select: &'a Select,
    distinct: bool,
    group_exprs: &'a [Expr],
    limit: Option<usize>,
    offset: usize,
    has_left_join: bool,
    inputs: Vec<ParsedSource>,
}

#[allow(clippy::too_many_arguments)]
fn compile_source_factor(
    factor: &TableFactor,
    join_type: JoinType,
    on_exprs: Vec<Expr>,
    used_aliases: &mut Vec<String>,
    shared: &mut SharedCompile,
    sub_scalars: &mut Vec<(PhysicalPlan, Kind)>,
    sub_ins: &mut Vec<(PhysicalPlan, Kind)>,
    view: &View<'_>,
    context: EvalContext<'_>,
    cancel: &AtomicBool,
    need_rows_hint: bool,
) -> Result<Option<ParsedSource>> {
    match factor {
        TableFactor::Table {
            name,
            args: None,
            version: None,
            with_hints,
            partitions,
            json_path: None,
            alias,
            ..
        } if with_hints.is_empty() && partitions.is_empty() => {
            let table = crate::schema::table_name(name, context.database)?;
            if crate::views::definition(view, &table)?.is_some() {
                return Ok(None);
            }
            let (mut schema, is_virtual_system, est_rows) =
                if let Some(temp_view) = view.temporary(&table)? {
                    (temp_view.schema(&table)?, false, 1024)
                } else if let Some(sys) = view.virtual_system_table(&table)? {
                    (sys.schema()?, true, 1024)
                } else if let Some((_, s)) = view.column_table(&table)? {
                    let est = if need_rows_hint {
                        view.join_cold_rows_hint(&table, cancel)?
                            .unwrap_or(1024)
                            .max(1)
                    } else {
                        1024
                    };
                    (s, false, est)
                } else {
                    return Ok(None);
                };
            let alias_name = alias
                .as_ref()
                .map(|a| a.name.value.clone())
                .or_else(|| name.0.last().map(|id| id.value.clone()))
                .ok_or_else(|| crate::types::bad("empty relation name"))?;
            if let Some(a) = alias
                && !a.columns.is_empty()
            {
                if a.columns.len() != schema.fields.len() {
                    return Ok(None);
                }
                for (field, col_ident) in schema.fields.iter_mut().zip(&a.columns) {
                    field.name = col_ident.name.value.clone();
                }
            }
            if used_aliases
                .iter()
                .any(|existing| crate::schema::name_eq(existing, &alias_name))
            {
                return Ok(None);
            }
            used_aliases.push(alias_name.clone());
            let mut binding_factor = factor.clone();
            if let TableFactor::Table { alias: Some(a), .. } = &mut binding_factor {
                a.columns.clear();
            }
            Ok(Some(ParsedSource {
                alias: alias_name,
                binding_factor,
                schema,
                base_table: Some(table),
                is_virtual_system,
                derived_op: None,
                est_rows,
                join_type,
                on_exprs,
            }))
        }
        TableFactor::Derived {
            lateral: false,
            subquery,
            alias,
        } => {
            let alias_name = alias
                .as_ref()
                .map(|a| a.name.value.clone())
                .unwrap_or_else(|| format!("__derived_{}", used_aliases.len()));
            if used_aliases
                .iter()
                .any(|existing| crate::schema::name_eq(existing, &alias_name))
            {
                return Ok(None);
            }
            used_aliases.push(alias_name.clone());

            let (op, mut schema, est_rows) = if shared.is_shared_derived(subquery) {
                if let Some((_, spool, cached_schema, est)) = shared
                    .spools
                    .iter()
                    .find(|(q, _, _, _)| q == subquery.as_ref())
                {
                    (
                        PhysicalOp::Spool(spool.clone()),
                        cached_schema.clone(),
                        *est,
                    )
                } else {
                    let prev_hint = shared.force_rows_hint;
                    shared.force_rows_hint = true;
                    let compiled =
                        compile_select_with_state(subquery, shared, view, context, cancel);
                    shared.force_rows_hint = prev_hint;
                    let Some((plan, sub_schema, _, est)) = compiled? else {
                        return Ok(None);
                    };
                    let spool = Arc::new(SpoolNode::new(plan, sub_schema.clone()));
                    shared.spools.push((
                        subquery.as_ref().clone(),
                        spool.clone(),
                        sub_schema.clone(),
                        est,
                    ));
                    (PhysicalOp::Spool(spool), sub_schema, est)
                }
            } else {
                let prev_hint = shared.force_rows_hint;
                shared.force_rows_hint = true;
                let compiled = compile_select_with_state(subquery, shared, view, context, cancel);
                shared.force_rows_hint = prev_hint;
                let Some((mut plan, sub_schema, _, est)) = compiled? else {
                    return Ok(None);
                };
                // Remap subqueries inside non-spooled derived sources into the outer plan env.
                let scalar_offset = sub_scalars.len();
                let in_offset = sub_ins.len();
                if scalar_offset > 0 || in_offset > 0 {
                    remap_op_subquery_indices(&mut plan.root, scalar_offset, in_offset);
                }
                for s in plan.scalar_subqueries {
                    sub_scalars.push((s, Kind::Int));
                }
                for s in plan.in_subqueries {
                    sub_ins.push((s, Kind::Int));
                }
                (plan.root, sub_schema, est)
            };

            if let Some(a) = alias
                && !a.columns.is_empty()
            {
                if a.columns.len() != schema.fields.len() {
                    return Ok(None);
                }
                for (field, col_ident) in schema.fields.iter_mut().zip(&a.columns) {
                    field.name = col_ident.name.value.clone();
                }
            }
            let binding_factor = TableFactor::Table {
                name: sqlparser::ast::ObjectName(vec![Ident::new(&alias_name)]),
                alias: None,
                args: None,
                with_hints: vec![],
                version: None,
                with_ordinality: false,
                partitions: vec![],
                json_path: None,
            };
            Ok(Some(ParsedSource {
                alias: alias_name,
                binding_factor,
                schema,
                base_table: None,
                is_virtual_system: false,
                derived_op: Some(op),
                est_rows,
                join_type,
                on_exprs,
            }))
        }
        _ => Ok(None),
    }
}

fn remap_expr_subquery_indices(expr: &mut BoundExpr, scalar_off: usize, in_off: usize) {
    match expr {
        BoundExpr::ScalarSubquery { index, .. } => *index += scalar_off,
        BoundExpr::Add { left, right, .. }
        | BoundExpr::Multiply { left, right, .. }
        | BoundExpr::Subtract { left, right, .. }
        | BoundExpr::Divide { left, right, .. }
        | BoundExpr::ScalarBinary { left, right, .. } => {
            remap_expr_subquery_indices(left, scalar_off, in_off);
            remap_expr_subquery_indices(right, scalar_off, in_off);
        }
        BoundExpr::Year(inner) => remap_expr_subquery_indices(inner, scalar_off, in_off),
        BoundExpr::Substring {
            expr, from, len, ..
        } => {
            remap_expr_subquery_indices(expr, scalar_off, in_off);
            remap_expr_subquery_indices(from, scalar_off, in_off);
            if let Some(l) = len {
                remap_expr_subquery_indices(l, scalar_off, in_off);
            }
        }
        BoundExpr::Case {
            branches,
            else_branch,
            ..
        } => {
            for (c, r) in branches {
                remap_pred_subquery_indices(c, scalar_off, in_off);
                remap_expr_subquery_indices(r, scalar_off, in_off);
            }
            remap_expr_subquery_indices(else_branch, scalar_off, in_off);
        }
        BoundExpr::ScalarFallback(fb) => {
            for src in &mut fb.sources {
                if let FallbackSource::ScalarSubquery(index) = src {
                    *index += scalar_off;
                }
            }
        }
        BoundExpr::Slot { .. } | BoundExpr::Const(_) => {}
    }
}

fn remap_pred_subquery_indices(pred: &mut BoundPredicate, scalar_off: usize, in_off: usize) {
    match pred {
        BoundPredicate::Compare { left, right, .. } => {
            remap_expr_subquery_indices(left, scalar_off, in_off);
            remap_expr_subquery_indices(right, scalar_off, in_off);
        }
        BoundPredicate::IsNull { expr, .. } | BoundPredicate::Like { expr, .. } => {
            remap_expr_subquery_indices(expr, scalar_off, in_off);
        }
        BoundPredicate::Between {
            expr, low, high, ..
        } => {
            remap_expr_subquery_indices(expr, scalar_off, in_off);
            remap_expr_subquery_indices(low, scalar_off, in_off);
            remap_expr_subquery_indices(high, scalar_off, in_off);
        }
        BoundPredicate::InList { expr, list, .. } => {
            remap_expr_subquery_indices(expr, scalar_off, in_off);
            for item in list {
                remap_expr_subquery_indices(item, scalar_off, in_off);
            }
        }
        BoundPredicate::InSubquery { expr, index, .. } => {
            remap_expr_subquery_indices(expr, scalar_off, in_off);
            *index += in_off;
        }
        BoundPredicate::Not(inner) => remap_pred_subquery_indices(inner, scalar_off, in_off),
        BoundPredicate::And(l, r) | BoundPredicate::Or(l, r) => {
            remap_pred_subquery_indices(l, scalar_off, in_off);
            remap_pred_subquery_indices(r, scalar_off, in_off);
        }
        BoundPredicate::Expr(inner) => remap_expr_subquery_indices(inner, scalar_off, in_off),
    }
}

fn remap_op_subquery_indices(op: &mut PhysicalOp, scalar_off: usize, in_off: usize) {
    match op {
        PhysicalOp::OneRow | PhysicalOp::ColumnScan(_) | PhysicalOp::Spool(_) => {}
        PhysicalOp::Filter(f) => {
            remap_op_subquery_indices(&mut f.input, scalar_off, in_off);
            remap_pred_subquery_indices(&mut f.predicate, scalar_off, in_off);
        }
        PhysicalOp::Project(p) => {
            remap_op_subquery_indices(&mut p.input, scalar_off, in_off);
            for e in &mut p.exprs {
                remap_expr_subquery_indices(e, scalar_off, in_off);
            }
        }
        PhysicalOp::Limit(l) => remap_op_subquery_indices(&mut l.input, scalar_off, in_off),
        PhysicalOp::HashJoin(j) => {
            remap_op_subquery_indices(&mut j.build, scalar_off, in_off);
            remap_op_subquery_indices(&mut j.probe, scalar_off, in_off);
            if let Some(res) = &mut j.residual {
                remap_pred_subquery_indices(res, scalar_off, in_off);
            }
        }
        PhysicalOp::HashAggregate(a) => {
            remap_op_subquery_indices(&mut a.input, scalar_off, in_off);
            for g in &mut a.group_by {
                remap_expr_subquery_indices(g, scalar_off, in_off);
            }
            for agg in &mut a.aggregates {
                match agg {
                    AggregateSpec::CountAll => {}
                    AggregateSpec::Count(e)
                    | AggregateSpec::CountDistinct(e)
                    | AggregateSpec::Sum { expr: e, .. }
                    | AggregateSpec::Avg { expr: e, .. }
                    | AggregateSpec::Min(e)
                    | AggregateSpec::Max(e)
                    | AggregateSpec::Median { expr: e, .. }
                    | AggregateSpec::Bitwise { expr: e, .. }
                    | AggregateSpec::Statistic { expr: e, .. }
                    | AggregateSpec::AnyValue(e) => {
                        remap_expr_subquery_indices(e, scalar_off, in_off);
                    }
                    AggregateSpec::GroupConcat { exprs, .. } => {
                        for e in exprs {
                            remap_expr_subquery_indices(e, scalar_off, in_off);
                        }
                    }
                }
            }
        }
        PhysicalOp::Sort(s) => {
            remap_op_subquery_indices(&mut s.input, scalar_off, in_off);
            for (e, _) in &mut s.keys {
                remap_expr_subquery_indices(e, scalar_off, in_off);
            }
        }
        PhysicalOp::Window(w) => {
            remap_op_subquery_indices(&mut w.input, scalar_off, in_off);
        }
    }
}

fn parse_select_inputs<'a>(
    query: &'a Query,
    shared: &mut SharedCompile,
    sub_scalars: &mut Vec<(PhysicalPlan, Kind)>,
    sub_ins: &mut Vec<(PhysicalPlan, Kind)>,
    view: &View<'_>,
    context: EvalContext<'_>,
    cancel: &AtomicBool,
) -> Result<Option<ParsedSelect<'a>>> {
    let Some(select) = plain_select(query) else {
        return Ok(None);
    };
    let distinct = match &select.distinct {
        None => false,
        Some(Distinct::Distinct) => true,
        Some(Distinct::On(_)) => return Ok(None),
    };
    let GroupByExpr::Expressions(group_exprs, group_modifiers) = &select.group_by else {
        return Ok(None);
    };
    if !group_modifiers.is_empty() {
        return Ok(None);
    }
    if let Some(order) = &query.order_by
        && (order.interpolate.is_some() || order.exprs.iter().any(|item| item.with_fill.is_some()))
    {
        return Ok(None);
    }
    let limit_context = EvalContext {
        subqueries: None,
        ..context
    };
    let limit = query
        .limit
        .as_ref()
        .map(|expr| crate::expr::row_count(expr, limit_context, "LIMIT"))
        .transpose()?
        .map(usize::try_from)
        .transpose()
        .map_err(|_| crate::types::bad("LIMIT out of range"))?;
    let offset = query
        .offset
        .as_ref()
        .map(|off| crate::expr::row_count(&off.value, limit_context, "OFFSET"))
        .transpose()?
        .map(usize::try_from)
        .transpose()
        .map_err(|_| crate::types::bad("OFFSET out of range"))?
        .unwrap_or(0);

    let mut inputs = Vec::new();
    let mut used_aliases = Vec::new();
    let mut has_left_join = false;
    let need_rows_hint = shared.force_rows_hint
        || query.with.is_some()
        || select.from.len() > 1
        || select.from.iter().any(|item| !item.joins.is_empty());
    for item in &select.from {
        if item
            .joins
            .iter()
            .any(|j| matches!(j.join_operator, JoinOperator::LeftOuter(_)))
        {
            has_left_join = true;
        }
        let Some(first) = compile_source_factor(
            &item.relation,
            JoinType::Inner,
            Vec::new(),
            &mut used_aliases,
            shared,
            sub_scalars,
            sub_ins,
            view,
            context,
            cancel,
            need_rows_hint,
        )?
        else {
            return Ok(None);
        };
        inputs.push(first);
        for join in &item.joins {
            if join.global {
                return Ok(None);
            }
            let (jtype, on_exprs) = match &join.join_operator {
                JoinOperator::Inner(JoinConstraint::On(expr)) => {
                    let mut list = Vec::new();
                    split_conjuncts(expr, &mut list);
                    (JoinType::Inner, list)
                }
                JoinOperator::LeftOuter(JoinConstraint::On(expr)) => {
                    let mut list = Vec::new();
                    split_conjuncts(expr, &mut list);
                    (JoinType::Left, list)
                }
                JoinOperator::Inner(JoinConstraint::None) | JoinOperator::CrossJoin => {
                    (JoinType::Inner, Vec::new())
                }
                _ => return Ok(None),
            };
            let Some(next) = compile_source_factor(
                &join.relation,
                jtype,
                on_exprs,
                &mut used_aliases,
                shared,
                sub_scalars,
                sub_ins,
                view,
                context,
                cancel,
                need_rows_hint,
            )?
            else {
                return Ok(None);
            };
            inputs.push(next);
        }
    }
    if has_left_join && select.from.len() != 1 {
        return Ok(None);
    }
    if inputs.len() > 8 {
        return Ok(None);
    }

    Ok(Some(ParsedSelect {
        select,
        distinct,
        group_exprs,
        limit,
        offset,
        has_left_join,
        inputs,
    }))
}

struct CorrelatedEdge {
    inner_global: usize,
    outer_global: usize,
}

struct CorrelatedJoinSpec {
    join_type: JoinType,
    build_op: PhysicalOp,
    inner_globals: Vec<usize>,
    inner_info: Vec<(usize, usize, Kind)>,
    corr_edges: Vec<CorrelatedEdge>,
    corr_residuals: Vec<Expr>,
    req_outer_mask: u16,
    req_outer_globals: BTreeSet<usize>,
    syn_global: usize,
}

enum CorrelatedSubqueryMode {
    Exists(bool),
    ScalarAgg,
}

struct BoundClauses {
    all_exprs: Vec<Expr>,
    where_range: std::ops::Range<usize>,
    on_ranges: Vec<std::ops::Range<usize>>,
    select_range: std::ops::Range<usize>,
    select_names: Vec<String>,
    group_range: std::ops::Range<usize>,
    having_index: Option<usize>,
    order_range: std::ops::Range<usize>,
    order_specs: Vec<(bool, Option<bool>)>,
    ranges: Vec<std::ops::Range<usize>>,
    global_info: Vec<(usize, usize, Kind)>,
    has_json_widths: bool,
    corr_joins: Vec<CorrelatedJoinSpec>,
}

fn select_item_name(item: &SelectItem, index: usize) -> String {
    match item {
        SelectItem::ExprWithAlias { alias, .. } => alias.value.clone(),
        SelectItem::UnnamedExpr(e) => {
            let heading = crate::bind::unparenthesized(e);
            if let Some(label) = crate::variables::boolean_label(e)
                .or_else(|| crate::variables::protected_databases_label(e))
                .or_else(|| crate::variables::password_policy_label(e))
                .or_else(|| crate::variables::session_integer_label(heading))
            {
                return label;
            }
            match e {
                Expr::Identifier(id) => id.value.clone(),
                Expr::CompoundIdentifier(parts) => parts
                    .last()
                    .map(|id| id.value.clone())
                    .unwrap_or_else(|| format!("_c{index}")),
                _ => crate::labels::expression(heading),
            }
        }
        _ => format!("_c{index}"),
    }
}

enum ScopeLookup {
    Found(usize),
    AmbiguousOrMissingInScope,
    NotFound,
}

fn resolve_in_scope(
    qual: Option<&Ident>,
    col: &Ident,
    inputs: &[ParsedSource],
    ranges: &[std::ops::Range<usize>],
) -> ScopeLookup {
    if let Some(q) = qual {
        let mut saw_alias = false;
        let mut found = None;
        for (idx, (src, range)) in inputs.iter().zip(ranges).enumerate() {
            if !crate::schema::name_eq(&src.alias, &q.value) {
                continue;
            }
            saw_alias = true;
            if let Ok(col_idx) = crate::schema::field_index(&src.schema, &col.value) {
                if found.is_some() {
                    return ScopeLookup::AmbiguousOrMissingInScope;
                }
                found = Some((idx, range.start + col_idx));
            }
        }
        return match (saw_alias, found) {
            (_, Some((_, g))) => ScopeLookup::Found(g),
            (true, None) => ScopeLookup::AmbiguousOrMissingInScope,
            (false, None) => ScopeLookup::NotFound,
        };
    }

    let mut found = None;
    for (src, range) in inputs.iter().zip(ranges) {
        if let Ok(col_idx) = crate::schema::field_index(&src.schema, &col.value) {
            if found.is_some() {
                return ScopeLookup::AmbiguousOrMissingInScope;
            }
            found = Some(range.start + col_idx);
        }
    }
    found.map_or(ScopeLookup::NotFound, ScopeLookup::Found)
}

fn bind_correlated_expr(
    expr: &mut Expr,
    inner_inputs: &[ParsedSource],
    inner_ranges: &[std::ops::Range<usize>],
    outer_inputs: &[ParsedSource],
    outer_ranges: &[std::ops::Range<usize>],
    used_outer: &mut bool,
) -> bool {
    match expr {
        Expr::Nested(inner) => bind_correlated_expr(
            inner,
            inner_inputs,
            inner_ranges,
            outer_inputs,
            outer_ranges,
            used_outer,
        ),
        Expr::Identifier(id) => {
            if crate::bind::is_unquoted_variable(id) {
                return false;
            }
            match resolve_in_scope(None, id, inner_inputs, inner_ranges) {
                ScopeLookup::Found(ig) => {
                    *expr = Expr::Identifier(Ident::new(format!("__mors_join_{ig}")));
                    true
                }
                ScopeLookup::AmbiguousOrMissingInScope => false,
                ScopeLookup::NotFound => {
                    match resolve_in_scope(None, id, outer_inputs, outer_ranges) {
                        ScopeLookup::Found(og) => {
                            *used_outer = true;
                            *expr =
                                Expr::Identifier(Ident::new(format!("{OUTER_SLOT_PREFIX}{og}")));
                            true
                        }
                        ScopeLookup::AmbiguousOrMissingInScope | ScopeLookup::NotFound => false,
                    }
                }
            }
        }
        Expr::CompoundIdentifier(parts) => {
            if parts.len() != 2 || crate::bind::is_unquoted_variable(&parts[0]) {
                return false;
            }
            let (qual, col) = (&parts[0], &parts[1]);
            match resolve_in_scope(Some(qual), col, inner_inputs, inner_ranges) {
                ScopeLookup::Found(ig) => {
                    *expr = Expr::Identifier(Ident::new(format!("__mors_join_{ig}")));
                    true
                }
                ScopeLookup::AmbiguousOrMissingInScope => false,
                ScopeLookup::NotFound => {
                    match resolve_in_scope(Some(qual), col, outer_inputs, outer_ranges) {
                        ScopeLookup::Found(og) => {
                            *used_outer = true;
                            *expr =
                                Expr::Identifier(Ident::new(format!("{OUTER_SLOT_PREFIX}{og}")));
                            true
                        }
                        ScopeLookup::AmbiguousOrMissingInScope | ScopeLookup::NotFound => false,
                    }
                }
            }
        }
        Expr::Value(_) | Expr::TypedString { .. } | Expr::Interval(_) => true,
        Expr::UnaryOp { expr: inner, .. }
        | Expr::IsNull(inner)
        | Expr::IsNotNull(inner)
        | Expr::Extract { expr: inner, .. }
        | Expr::Cast { expr: inner, .. } => bind_correlated_expr(
            inner,
            inner_inputs,
            inner_ranges,
            outer_inputs,
            outer_ranges,
            used_outer,
        ),
        Expr::BinaryOp { left, right, .. } => {
            bind_correlated_expr(
                left,
                inner_inputs,
                inner_ranges,
                outer_inputs,
                outer_ranges,
                used_outer,
            ) && bind_correlated_expr(
                right,
                inner_inputs,
                inner_ranges,
                outer_inputs,
                outer_ranges,
                used_outer,
            )
        }
        Expr::Between {
            expr: target,
            low,
            high,
            ..
        } => {
            bind_correlated_expr(
                target,
                inner_inputs,
                inner_ranges,
                outer_inputs,
                outer_ranges,
                used_outer,
            ) && bind_correlated_expr(
                low,
                inner_inputs,
                inner_ranges,
                outer_inputs,
                outer_ranges,
                used_outer,
            ) && bind_correlated_expr(
                high,
                inner_inputs,
                inner_ranges,
                outer_inputs,
                outer_ranges,
                used_outer,
            )
        }
        Expr::InList {
            expr: target, list, ..
        } => {
            bind_correlated_expr(
                target,
                inner_inputs,
                inner_ranges,
                outer_inputs,
                outer_ranges,
                used_outer,
            ) && list.iter_mut().all(|item| {
                bind_correlated_expr(
                    item,
                    inner_inputs,
                    inner_ranges,
                    outer_inputs,
                    outer_ranges,
                    used_outer,
                )
            })
        }
        Expr::InSubquery { expr: target, .. } => {
            let mut target_outer = false;
            let ok = bind_correlated_expr(
                target,
                inner_inputs,
                inner_ranges,
                outer_inputs,
                outer_ranges,
                &mut target_outer,
            );
            ok && !target_outer
        }
        Expr::Like {
            expr: target,
            pattern,
            ..
        } => {
            bind_correlated_expr(
                target,
                inner_inputs,
                inner_ranges,
                outer_inputs,
                outer_ranges,
                used_outer,
            ) && bind_correlated_expr(
                pattern,
                inner_inputs,
                inner_ranges,
                outer_inputs,
                outer_ranges,
                used_outer,
            )
        }
        Expr::Substring {
            expr: target,
            substring_from,
            substring_for,
            ..
        } => {
            bind_correlated_expr(
                target,
                inner_inputs,
                inner_ranges,
                outer_inputs,
                outer_ranges,
                used_outer,
            ) && substring_from.as_deref_mut().is_none_or(|e| {
                bind_correlated_expr(
                    e,
                    inner_inputs,
                    inner_ranges,
                    outer_inputs,
                    outer_ranges,
                    used_outer,
                )
            }) && substring_for.as_deref_mut().is_none_or(|e| {
                bind_correlated_expr(
                    e,
                    inner_inputs,
                    inner_ranges,
                    outer_inputs,
                    outer_ranges,
                    used_outer,
                )
            })
        }
        Expr::Case {
            operand,
            conditions,
            results,
            else_result,
        } => {
            operand.as_deref_mut().is_none_or(|e| {
                bind_correlated_expr(
                    e,
                    inner_inputs,
                    inner_ranges,
                    outer_inputs,
                    outer_ranges,
                    used_outer,
                )
            }) && conditions.iter_mut().all(|c| {
                bind_correlated_expr(
                    c,
                    inner_inputs,
                    inner_ranges,
                    outer_inputs,
                    outer_ranges,
                    used_outer,
                )
            }) && results.iter_mut().all(|r| {
                bind_correlated_expr(
                    r,
                    inner_inputs,
                    inner_ranges,
                    outer_inputs,
                    outer_ranges,
                    used_outer,
                )
            }) && else_result.as_deref_mut().is_none_or(|e| {
                bind_correlated_expr(
                    e,
                    inner_inputs,
                    inner_ranges,
                    outer_inputs,
                    outer_ranges,
                    used_outer,
                )
            })
        }
        Expr::Function(f) => match &mut f.args {
            FunctionArguments::List(args) => args.args.iter_mut().all(|arg| match arg {
                FunctionArg::Unnamed(FunctionArgExpr::Wildcard) => true,
                FunctionArg::Unnamed(FunctionArgExpr::Expr(e)) => bind_correlated_expr(
                    e,
                    inner_inputs,
                    inner_ranges,
                    outer_inputs,
                    outer_ranges,
                    used_outer,
                ),
                _ => false,
            }),
            FunctionArguments::None => true,
            _ => false,
        },
        _ => false,
    }
}

fn is_strict_corr_scalar_agg_expr(expr: &Expr) -> bool {
    let norm = crate::bind::unparenthesized(expr);
    if simple_function_args(norm).is_some_and(|(f, args)| {
        let name = f.name.to_string().to_ascii_lowercase();
        matches!(name.as_str(), "min" | "max" | "sum" | "avg")
            && matches!(args, [FunctionArg::Unnamed(FunctionArgExpr::Expr(e))] if !contains_aggregate(e))
    }) {
        return true;
    }
    match norm {
        Expr::Value(_) | Expr::TypedString { .. } => true,
        Expr::UnaryOp { expr: inner, .. } => is_strict_corr_scalar_agg_expr(inner),
        Expr::BinaryOp {
            left,
            op:
                BinaryOperator::Plus
                | BinaryOperator::Minus
                | BinaryOperator::Multiply
                | BinaryOperator::Divide,
            right,
        } => is_strict_corr_scalar_agg_expr(left) && is_strict_corr_scalar_agg_expr(right),
        _ => false,
    }
}

fn safe_exists_projection_item(
    item: &SelectItem,
    inner_inputs: &[ParsedSource],
    inner_ranges: &[std::ops::Range<usize>],
    outer_inputs: &[ParsedSource],
    outer_ranges: &[std::ops::Range<usize>],
) -> bool {
    match item {
        SelectItem::Wildcard(_) => true,
        SelectItem::QualifiedWildcard(name, _) => name.0.last().is_some_and(|id| {
            inner_inputs
                .iter()
                .any(|src| crate::schema::name_eq(&src.alias, &id.value))
        }),
        SelectItem::UnnamedExpr(e) | SelectItem::ExprWithAlias { expr: e, .. } => {
            match crate::bind::unparenthesized(e) {
                Expr::Value(_) | Expr::TypedString { .. } => true,
                Expr::Identifier(_) | Expr::CompoundIdentifier(_) => {
                    let mut cloned = e.clone();
                    let mut used_outer = false;
                    bind_correlated_expr(
                        &mut cloned,
                        inner_inputs,
                        inner_ranges,
                        outer_inputs,
                        outer_ranges,
                        &mut used_outer,
                    )
                }
                _ => false,
            }
        }
    }
}

fn try_extract_exists(expr: &Expr) -> Option<(&Query, bool)> {
    match crate::bind::unparenthesized(expr) {
        Expr::Exists { subquery, negated } => Some((subquery, *negated)),
        Expr::UnaryOp {
            op: UnaryOperator::Not,
            expr: inner,
        } => {
            let (q, neg) = try_extract_exists(inner)?;
            Some((q, !neg))
        }
        _ => None,
    }
}

type SourceRangesAndInfo = (Vec<std::ops::Range<usize>>, Vec<(usize, usize, Kind)>);

fn compute_ranges_and_info(inputs: &[ParsedSource]) -> SourceRangesAndInfo {
    let mut ranges = Vec::with_capacity(inputs.len());
    let mut info = Vec::new();
    let mut offset = 0usize;
    for (t, src) in inputs.iter().enumerate() {
        let end = offset + src.schema.fields.len();
        ranges.push(offset..end);
        for (col_idx, field) in src.schema.fields.iter().enumerate() {
            info.push((t, col_idx, field.kind.clone()));
        }
        offset = end;
    }
    (ranges, info)
}

#[allow(clippy::too_many_arguments)]
fn compile_correlated_subquery(
    subquery: &Query,
    mode: CorrelatedSubqueryMode,
    outer_inputs: &[ParsedSource],
    outer_ranges: &[std::ops::Range<usize>],
    outer_info: &[(usize, usize, Kind)],
    scope: &mut SubqueryScope<'_>,
) -> Result<Option<CorrelatedJoinSpec>> {
    let mut inner_scalars: Vec<(PhysicalPlan, Kind)> = Vec::new();
    let mut inner_ins: Vec<(PhysicalPlan, Kind)> = Vec::new();
    let Some(mut inner_parsed) = parse_select_inputs(
        subquery,
        scope.shared,
        &mut inner_scalars,
        &mut inner_ins,
        scope.view,
        scope.context,
        scope.cancel,
    )?
    else {
        return Ok(None);
    };
    if inner_parsed.inputs.is_empty()
        || inner_parsed.has_left_join
        || inner_parsed.distinct
        || !inner_parsed.group_exprs.is_empty()
        || inner_parsed.limit.is_some()
        || inner_parsed.offset != 0
        || inner_parsed.select.having.is_some()
    {
        return Ok(None);
    }
    let (inner_ranges, mut inner_global_info) = compute_ranges_and_info(&inner_parsed.inputs);

    let mut proj_slots = BTreeSet::new();
    let bound_proj_expr = match mode {
        CorrelatedSubqueryMode::Exists(_) => {
            if inner_parsed.select.projection.is_empty()
                || !inner_parsed.select.projection.iter().all(|item| {
                    safe_exists_projection_item(
                        item,
                        &inner_parsed.inputs,
                        &inner_ranges,
                        outer_inputs,
                        outer_ranges,
                    )
                })
            {
                return Ok(None);
            }
            None
        }
        CorrelatedSubqueryMode::ScalarAgg => {
            let [item] = inner_parsed.select.projection.as_slice() else {
                return Ok(None);
            };
            let raw_proj = match item {
                SelectItem::UnnamedExpr(e) | SelectItem::ExprWithAlias { expr: e, .. } => e.clone(),
                _ => return Ok(None),
            };
            if !contains_aggregate(&raw_proj) || !is_strict_corr_scalar_agg_expr(&raw_proj) {
                return Ok(None);
            }
            let mut bound_proj = raw_proj;
            let mut used_outer = false;
            if !bind_correlated_expr(
                &mut bound_proj,
                &inner_parsed.inputs,
                &inner_ranges,
                outer_inputs,
                outer_ranges,
                &mut used_outer,
            ) || used_outer
            {
                return Ok(None);
            }
            fold_constant_ast(&mut bound_proj, scope.context);
            if !collect_slots(&bound_proj, &mut proj_slots) {
                return Ok(None);
            }
            Some(bound_proj)
        }
    };

    let mut raw_conjuncts = Vec::new();
    for src in &inner_parsed.inputs {
        raw_conjuncts.extend(src.on_exprs.iter().cloned());
    }
    if let Some(sel) = &inner_parsed.select.selection {
        split_conjuncts(sel, &mut raw_conjuncts);
    }

    let mut pure_inner_preds = Vec::new();
    let mut corr_edges = Vec::new();
    let mut corr_residuals = Vec::new();
    let mut req_outer_globals = BTreeSet::new();
    let mut inner_all_needed = proj_slots;
    for mut conjunct in raw_conjuncts {
        let mut used_outer = false;
        if !bind_correlated_expr(
            &mut conjunct,
            &inner_parsed.inputs,
            &inner_ranges,
            outer_inputs,
            outer_ranges,
            &mut used_outer,
        ) {
            return Ok(None);
        }
        if !used_outer {
            let mut inner_scope = SubqueryScope {
                shared: scope.shared,
                view: scope.view,
                context: scope.context,
                cancel: scope.cancel,
                scalars: inner_scalars,
                ins: inner_ins,
            };
            let ok = detach_subqueries(&mut conjunct, &mut inner_scope)?.is_some();
            inner_scalars = inner_scope.scalars;
            inner_ins = inner_scope.ins;
            if !ok {
                return Ok(None);
            }
            fold_constant_ast(&mut conjunct, scope.context);
            pure_inner_preds.push(conjunct);
            continue;
        }
        if let Expr::BinaryOp {
            left,
            op: BinaryOperator::Eq,
            right,
        } = crate::bind::unparenthesized(&conjunct)
        {
            let matched = match (
                (slot_index(left), outer_slot_index(right)),
                (outer_slot_index(left), slot_index(right)),
            ) {
                ((Some(ig), Some(og)), _) | (_, (Some(og), Some(ig))) => Some((ig, og)),
                _ => None,
            };
            if let Some((ig, og)) = matched {
                let ikind = &inner_global_info[ig].2;
                let okind = &outer_info[og].2;
                if supported_key_kind(ikind)
                    && supported_key_kind(okind)
                    && KeyLayout::bind(&[(SlotId(0), ikind.clone(), SlotId(0), okind.clone())])
                        .is_ok()
                {
                    inner_all_needed.insert(ig);
                    req_outer_globals.insert(og);
                    corr_edges.push(CorrelatedEdge {
                        inner_global: ig,
                        outer_global: og,
                    });
                    continue;
                }
            }
        }
        if matches!(mode, CorrelatedSubqueryMode::ScalarAgg) {
            return Ok(None);
        }
        let mut res_in = BTreeSet::new();
        let mut res_out = BTreeSet::new();
        if !collect_slots_with(&conjunct, &mut res_in, Some(&mut res_out)) {
            return Ok(None);
        }
        inner_all_needed.extend(res_in);
        req_outer_globals.extend(res_out);
        fold_constant_ast(&mut conjunct, scope.context);
        corr_residuals.push(conjunct);
    }

    if corr_edges.is_empty() {
        return Ok(None);
    }
    let mut req_outer_mask = 0u16;
    for &og in &req_outer_globals {
        let (tbl, _, ref okind) = outer_info[og];
        if !supported_key_kind(okind) || tbl >= outer_inputs.len() {
            return Ok(None);
        }
        req_outer_mask |= 1u16 << tbl;
    }

    let inner_scalar_kinds: Vec<Kind> = inner_scalars.iter().map(|(_, k)| k.clone()).collect();
    let inner_in_kinds: Vec<Kind> = inner_ins.iter().map(|(_, k)| k.clone()).collect();
    let inner_cenv = CompileEnv {
        context: scope.context,
        scalar_kinds: &inner_scalar_kinds,
        in_kinds: &inner_in_kinds,
    };

    let Some(inner_preds) = classify_inner_predicates(
        &pure_inner_preds,
        inner_parsed.inputs.len(),
        &inner_global_info,
        &[],
    ) else {
        return Ok(None);
    };
    let Some(inner_join_plan) = plan_join_order(&inner_parsed, &inner_preds) else {
        return Ok(None);
    };

    let mut inner_join_key_globals = BTreeSet::new();
    for edge in &inner_preds.join_edges {
        inner_all_needed.insert(edge.left_global);
        inner_all_needed.insert(edge.right_global);
        inner_join_key_globals.insert(edge.left_global);
        inner_join_key_globals.insert(edge.right_global);
    }
    for edge in &corr_edges {
        inner_join_key_globals.insert(edge.inner_global);
    }
    for (_, _, slots) in &inner_preds.residuals {
        inner_all_needed.extend(slots.iter().copied());
    }
    if inner_all_needed
        .iter()
        .any(|&g| !supported_column_kind(&inner_global_info[g].2))
    {
        return Ok(None);
    }

    let inner_clauses = BoundClauses {
        all_exprs: Vec::new(),
        where_range: 0..0,
        on_ranges: Vec::new(),
        select_range: 0..0,
        select_names: Vec::new(),
        group_range: 0..0,
        having_index: None,
        order_range: 0..0,
        order_specs: Vec::new(),
        ranges: inner_ranges,
        global_info: inner_global_info.clone(),
        has_json_widths: false,
        corr_joins: Vec::new(),
    };
    let mut inner_leaf_nodes = Vec::with_capacity(inner_parsed.inputs.len());
    for t in 0..inner_parsed.inputs.len() {
        let filtered_rows =
            (inner_join_plan.est_rows[t] as f64 * inner_join_plan.selectivities[t]).max(1.0);
        let scan_id = scope.shared.alloc_scan_id();
        let Some(leaf) = build_leaf_node(
            &mut inner_parsed,
            &inner_clauses,
            &inner_preds.leaf_predicates[t],
            &inner_all_needed,
            &inner_join_key_globals,
            t,
            scan_id,
            filtered_rows,
            &inner_cenv,
        )?
        else {
            return Ok(None);
        };
        inner_leaf_nodes.push(Some(leaf));
    }
    let Some((mut inner_op, mut inner_globals)) = assemble_join_pipeline(
        &inner_parsed.inputs,
        &inner_join_plan.est_rows,
        &inner_join_plan.order,
        &mut inner_leaf_nodes,
        &inner_preds.join_edges,
        &inner_preds.residuals,
        None,
        &inner_all_needed,
        &inner_global_info,
        Vec::new(),
        scope.view,
        &inner_cenv,
    )?
    else {
        return Ok(None);
    };

    let join_type = match mode {
        CorrelatedSubqueryMode::Exists(negated) => {
            if negated {
                JoinType::Anti
            } else {
                JoinType::Semi
            }
        }
        CorrelatedSubqueryMode::ScalarAgg => {
            let bound_proj = bound_proj_expr.unwrap();
            let inner_base_slots = slot_lookup_map(&inner_globals, &inner_global_info);
            let mut group_globals = Vec::new();
            for edge in &corr_edges {
                if !group_globals.contains(&edge.inner_global) {
                    group_globals.push(edge.inner_global);
                }
            }
            let mut bound_groups = Vec::with_capacity(group_globals.len());
            let mut group_kinds = Vec::with_capacity(group_globals.len());
            for &g in &group_globals {
                let Some((slot, kind)) = inner_base_slots.get(&g).cloned() else {
                    return Ok(None);
                };
                group_kinds.push(kind.clone());
                bound_groups.push(BoundExpr::Slot { slot, kind });
            }
            let mut agg_specs = Vec::new();
            let mut agg_kinds = Vec::new();
            let mut agg_ast_keys = Vec::new();
            let Some(rewritten_proj) = rewrite_post_agg_expr(
                &bound_proj,
                &[],
                &group_kinds,
                &inner_base_slots,
                &inner_cenv,
                &mut agg_specs,
                &mut agg_kinds,
                &mut agg_ast_keys,
            )?
            else {
                return Ok(None);
            };
            let mut post_agg_kinds = group_kinds.clone();
            post_agg_kinds.extend(agg_kinds.iter().cloned());
            let agg_op = PhysicalOp::HashAggregate(HashAggregateOp {
                input: Box::new(inner_op),
                group_by: bound_groups,
                aggregates: agg_specs,
                output_schema: super::schema(post_agg_kinds.clone()),
            });
            let (final_op, agg_kind) = if agg_slot_index(&rewritten_proj)
                == Some(group_globals.len())
                && agg_kinds.len() == 1
            {
                (agg_op, agg_kinds[0].clone())
            } else {
                let post_agg_lookup = |idx_expr: &Expr| -> Option<(SlotId, Kind)> {
                    let idx = agg_slot_index(idx_expr)?;
                    Some((SlotId(idx as u16), post_agg_kinds.get(idx)?.clone()))
                };
                let Some(post_expr) = compile_bound_expr_with_custom(
                    &rewritten_proj,
                    &|_| None,
                    None,
                    &inner_cenv,
                    Some(&post_agg_lookup),
                ) else {
                    return Ok(None);
                };
                let out_kind = post_expr.kind().clone();
                let mut proj_exprs = Vec::with_capacity(group_kinds.len() + 1);
                let mut proj_kinds = group_kinds.clone();
                for (i, k) in group_kinds.iter().enumerate() {
                    proj_exprs.push(BoundExpr::Slot {
                        slot: SlotId(i as u16),
                        kind: k.clone(),
                    });
                }
                proj_kinds.push(out_kind.clone());
                proj_exprs.push(post_expr);
                (
                    PhysicalOp::Project(ProjectOp {
                        input: Box::new(agg_op),
                        exprs: proj_exprs,
                        output_schema: super::schema(proj_kinds),
                    }),
                    out_kind,
                )
            };
            inner_op = final_op;
            inner_globals = (0..=group_globals.len()).collect();
            inner_global_info = group_globals
                .iter()
                .enumerate()
                .map(|(pos, &g)| (0, pos, inner_global_info[g].2.clone()))
                .collect();
            inner_global_info.push((0, group_globals.len(), agg_kind));
            for edge in &mut corr_edges {
                edge.inner_global = group_globals
                    .iter()
                    .position(|&g| g == edge.inner_global)
                    .unwrap();
            }
            JoinType::Left
        }
    };

    let scalar_off = scope.scalars.len();
    let in_off = scope.ins.len();
    if scalar_off > 0 || in_off > 0 {
        remap_op_subquery_indices(&mut inner_op, scalar_off, in_off);
    }
    scope.scalars.extend(inner_scalars);
    scope.ins.extend(inner_ins);

    Ok(Some(CorrelatedJoinSpec {
        join_type,
        build_op: inner_op,
        inner_globals,
        inner_info: inner_global_info,
        corr_edges,
        corr_residuals,
        req_outer_mask,
        req_outer_globals,
        syn_global: usize::MAX,
    }))
}

fn rewrite_corr_scalar_in_expr(
    expr: &mut Expr,
    outer_inputs: &[ParsedSource],
    outer_ranges: &[std::ops::Range<usize>],
    outer_info: &[(usize, usize, Kind)],
    scope: &mut SubqueryScope<'_>,
    corr_joins: &mut Vec<CorrelatedJoinSpec>,
) -> Result<()> {
    match expr {
        Expr::Nested(inner) => rewrite_corr_scalar_in_expr(
            inner,
            outer_inputs,
            outer_ranges,
            outer_info,
            scope,
            corr_joins,
        ),
        Expr::Subquery(subquery) => {
            if let Some(spec) = compile_correlated_subquery(
                subquery,
                CorrelatedSubqueryMode::ScalarAgg,
                outer_inputs,
                outer_ranges,
                outer_info,
                scope,
            )? {
                let idx = corr_joins.len();
                corr_joins.push(spec);
                *expr = Expr::Value(Value::Placeholder(format!(
                    "{CORR_PLACEHOLDER_PREFIX}{idx}"
                )));
            }
            Ok(())
        }
        Expr::UnaryOp { expr: inner, .. }
        | Expr::IsNull(inner)
        | Expr::IsNotNull(inner)
        | Expr::Extract { expr: inner, .. }
        | Expr::Cast { expr: inner, .. } => rewrite_corr_scalar_in_expr(
            inner,
            outer_inputs,
            outer_ranges,
            outer_info,
            scope,
            corr_joins,
        ),
        Expr::BinaryOp { left, right, .. } => {
            rewrite_corr_scalar_in_expr(
                left,
                outer_inputs,
                outer_ranges,
                outer_info,
                scope,
                corr_joins,
            )?;
            rewrite_corr_scalar_in_expr(
                right,
                outer_inputs,
                outer_ranges,
                outer_info,
                scope,
                corr_joins,
            )
        }
        Expr::Between {
            expr: target,
            low,
            high,
            ..
        } => {
            rewrite_corr_scalar_in_expr(
                target,
                outer_inputs,
                outer_ranges,
                outer_info,
                scope,
                corr_joins,
            )?;
            rewrite_corr_scalar_in_expr(
                low,
                outer_inputs,
                outer_ranges,
                outer_info,
                scope,
                corr_joins,
            )?;
            rewrite_corr_scalar_in_expr(
                high,
                outer_inputs,
                outer_ranges,
                outer_info,
                scope,
                corr_joins,
            )
        }
        Expr::InList {
            expr: target, list, ..
        } => {
            rewrite_corr_scalar_in_expr(
                target,
                outer_inputs,
                outer_ranges,
                outer_info,
                scope,
                corr_joins,
            )?;
            for item in list {
                rewrite_corr_scalar_in_expr(
                    item,
                    outer_inputs,
                    outer_ranges,
                    outer_info,
                    scope,
                    corr_joins,
                )?;
            }
            Ok(())
        }
        Expr::Case {
            operand,
            conditions,
            results,
            else_result,
        } => {
            if let Some(op) = operand {
                rewrite_corr_scalar_in_expr(
                    op,
                    outer_inputs,
                    outer_ranges,
                    outer_info,
                    scope,
                    corr_joins,
                )?;
            }
            for (c, r) in conditions.iter_mut().zip(results.iter_mut()) {
                rewrite_corr_scalar_in_expr(
                    c,
                    outer_inputs,
                    outer_ranges,
                    outer_info,
                    scope,
                    corr_joins,
                )?;
                rewrite_corr_scalar_in_expr(
                    r,
                    outer_inputs,
                    outer_ranges,
                    outer_info,
                    scope,
                    corr_joins,
                )?;
            }
            if let Some(e) = else_result {
                rewrite_corr_scalar_in_expr(
                    e,
                    outer_inputs,
                    outer_ranges,
                    outer_info,
                    scope,
                    corr_joins,
                )?;
            }
            Ok(())
        }
        _ => Ok(()),
    }
}

fn replace_corr_placeholders(expr: &mut Expr, corr_joins: &[CorrelatedJoinSpec]) {
    if let Some(idx) = placeholder_index(expr, CORR_PLACEHOLDER_PREFIX) {
        let syn_g = corr_joins[idx].syn_global;
        *expr = Expr::Identifier(Ident::new(format!("__mors_join_{syn_g}")));
        return;
    }
    match expr {
        Expr::Nested(inner)
        | Expr::UnaryOp { expr: inner, .. }
        | Expr::IsNull(inner)
        | Expr::IsNotNull(inner)
        | Expr::Extract { expr: inner, .. }
        | Expr::Cast { expr: inner, .. } => replace_corr_placeholders(inner, corr_joins),
        Expr::BinaryOp { left, right, .. } => {
            replace_corr_placeholders(left, corr_joins);
            replace_corr_placeholders(right, corr_joins);
        }
        Expr::Between {
            expr: target,
            low,
            high,
            ..
        } => {
            replace_corr_placeholders(target, corr_joins);
            replace_corr_placeholders(low, corr_joins);
            replace_corr_placeholders(high, corr_joins);
        }
        Expr::InList {
            expr: target, list, ..
        } => {
            replace_corr_placeholders(target, corr_joins);
            for item in list {
                replace_corr_placeholders(item, corr_joins);
            }
        }
        Expr::Like {
            expr: target,
            pattern,
            ..
        } => {
            replace_corr_placeholders(target, corr_joins);
            replace_corr_placeholders(pattern, corr_joins);
        }
        Expr::Case {
            operand,
            conditions,
            results,
            else_result,
        } => {
            if let Some(op) = operand {
                replace_corr_placeholders(op, corr_joins);
            }
            for (c, r) in conditions.iter_mut().zip(results.iter_mut()) {
                replace_corr_placeholders(c, corr_joins);
                replace_corr_placeholders(r, corr_joins);
            }
            if let Some(e) = else_result {
                replace_corr_placeholders(e, corr_joins);
            }
        }
        _ => {}
    }
}

fn trace_output_runtime_target(
    op: &PhysicalOp,
    out_slot: usize,
    view: &View<'_>,
) -> Option<RuntimeTarget> {
    match op {
        PhysicalOp::ColumnScan(scan) => {
            let &(_, col) = scan.output_sources.get(out_slot)?;
            let (_, schema) = view.column_table(&scan.table).ok()??;
            let kind = schema.fields.get(col)?.kind.clone();
            kind.is_integer().then_some(RuntimeTarget {
                scan_id: scan.scan_id,
                column: col,
                kind,
            })
        }
        PhysicalOp::Filter(f) => trace_output_runtime_target(&f.input, out_slot, view),
        PhysicalOp::Project(p) => match p.exprs.get(out_slot)? {
            BoundExpr::Slot { slot, .. } => {
                trace_output_runtime_target(&p.input, slot.0 as usize, view)
            }
            _ => None,
        },
        PhysicalOp::HashAggregate(a) => match a.group_by.get(out_slot)? {
            BoundExpr::Slot { slot, .. } => {
                trace_output_runtime_target(&a.input, slot.0 as usize, view)
            }
            _ => None,
        },
        PhysicalOp::HashJoin(j) => match *j.output_sources.get(out_slot)? {
            JoinOutputSlot::Probe(slot) => trace_output_runtime_target(&j.probe, slot, view),
            JoinOutputSlot::Build(col) if j.join_type == JoinType::Inner => {
                let b_slot = j.build_projected.get(col)?;
                trace_output_runtime_target(&j.build, b_slot.0 as usize, view)
            }
            JoinOutputSlot::Build(_) => None,
        },
        PhysicalOp::OneRow
        | PhysicalOp::Limit(_)
        | PhysicalOp::Spool(_)
        | PhysicalOp::Window(_)
        | PhysicalOp::Sort(_) => None,
    }
}

fn bind_select_clauses(
    query: &Query,
    parsed: &ParsedSelect<'_>,
    scope: &mut SubqueryScope<'_>,
) -> Result<Option<BoundClauses>> {
    let select = parsed.select;
    let mut expanded_items: Vec<SelectItem> = Vec::with_capacity(select.projection.len());
    for item in &select.projection {
        match item {
            SelectItem::Wildcard(_) => {
                let single_input = parsed.inputs.len() == 1;
                for src in &parsed.inputs {
                    if single_input
                        && src.is_virtual_system
                        && let Some(name) = src.base_table.as_deref()
                        && let Some(table) = scope.view.virtual_system_table(name)?
                    {
                        table.check_complete_column_support()?;
                    }
                    for field in &src.schema.fields {
                        expanded_items.push(SelectItem::UnnamedExpr(Expr::CompoundIdentifier(
                            vec![Ident::new(&src.alias), Ident::new(&field.name)],
                        )));
                    }
                }
            }
            SelectItem::QualifiedWildcard(name, _) => {
                let target_alias = name
                    .0
                    .last()
                    .map(|id| id.value.as_str())
                    .ok_or_else(|| crate::types::bad("invalid wildcard qualifier"))?;
                let Some(src) = parsed
                    .inputs
                    .iter()
                    .find(|src| crate::schema::name_eq(&src.alias, target_alias))
                else {
                    return Ok(None);
                };
                if parsed.inputs.len() == 1
                    && src.is_virtual_system
                    && let Some(name) = src.base_table.as_deref()
                    && let Some(table) = scope.view.virtual_system_table(name)?
                {
                    table.check_complete_column_support()?;
                }
                for field in &src.schema.fields {
                    expanded_items.push(SelectItem::UnnamedExpr(Expr::CompoundIdentifier(vec![
                        Ident::new(&src.alias),
                        Ident::new(&field.name),
                    ])));
                }
            }
            SelectItem::UnnamedExpr(_) | SelectItem::ExprWithAlias { .. } => {
                expanded_items.push(item.clone());
            }
        }
    }
    if expanded_items.is_empty() {
        return Ok(None);
    }

    let mut select_exprs = Vec::with_capacity(expanded_items.len());
    let mut select_aliases: Vec<Option<String>> = Vec::with_capacity(expanded_items.len());
    let mut select_names = Vec::with_capacity(expanded_items.len());
    for (i, item) in expanded_items.iter().enumerate() {
        select_names.push(select_item_name(item, i));
        match item {
            SelectItem::UnnamedExpr(e) => {
                select_exprs.push(e.clone());
                select_aliases.push(match crate::bind::unparenthesized(e) {
                    Expr::Identifier(id) => Some(id.value.clone()),
                    Expr::CompoundIdentifier(parts) => parts.last().map(|id| id.value.clone()),
                    _ => None,
                });
            }
            SelectItem::ExprWithAlias { expr, alias } => {
                select_exprs.push(expr.clone());
                select_aliases.push(Some(alias.value.clone()));
            }
            _ => return Ok(None),
        }
    }

    let mut all_exprs = Vec::new();
    let where_start = all_exprs.len();
    if let Some(selection) = &select.selection {
        split_conjuncts(selection, &mut all_exprs);
    }
    let where_end = all_exprs.len();

    let mut on_ranges = Vec::with_capacity(parsed.inputs.len());
    for src in &parsed.inputs {
        let s = all_exprs.len();
        all_exprs.extend(src.on_exprs.iter().cloned());
        let e = all_exprs.len();
        on_ranges.push(s..e);
    }

    let select_start = all_exprs.len();
    all_exprs.extend(select_exprs.iter().cloned());
    let select_end = all_exprs.len();

    let is_input_col = |name: &str| {
        parsed
            .inputs
            .iter()
            .any(|src| crate::schema::field_index(&src.schema, name).is_ok())
    };
    let resolve_alias = |expr: &Expr| -> Option<Expr> {
        let Expr::Identifier(id) = crate::bind::unparenthesized(expr) else {
            return None;
        };
        if id.value.starts_with("__mors_join_") || is_input_col(&id.value) {
            return None;
        }
        let mut matches = select_aliases.iter().enumerate().filter_map(|(i, alias)| {
            alias
                .as_ref()
                .filter(|a| crate::schema::name_eq(a, &id.value))
                .map(|_| select_exprs[i].clone())
        });
        let first = matches.next()?;
        matches.next().is_none().then_some(first)
    };

    let group_start = all_exprs.len();
    for g_expr in parsed.group_exprs {
        let resolved = match crate::bind::unparenthesized(g_expr) {
            Expr::Value(Value::Number(n, _)) => {
                let index = n
                    .parse::<usize>()
                    .ok()
                    .and_then(|n| n.checked_sub(1))
                    .ok_or_else(|| crate::types::bad("invalid GROUP BY position"))?;
                select_exprs
                    .get(index)
                    .cloned()
                    .ok_or_else(|| crate::types::bad("invalid GROUP BY position"))?
            }
            _ => resolve_alias(g_expr).unwrap_or_else(|| g_expr.clone()),
        };
        all_exprs.push(resolved);
    }
    let group_end = all_exprs.len();

    let having_index = if let Some(having) = &select.having {
        let idx = all_exprs.len();
        all_exprs.push(resolve_alias(having).unwrap_or_else(|| having.clone()));
        Some(idx)
    } else {
        None
    };

    let order_start = all_exprs.len();
    let mut order_specs = Vec::new();
    if let Some(order) = &query.order_by {
        for item in &order.exprs {
            let ordinal = match crate::bind::order_position(
                crate::bind::unparenthesized(&item.expr),
                select_exprs.len(),
            ) {
                Ok(Some(pos)) => Some(select_exprs[pos].clone()),
                Ok(None) => None,
                Err(_) => return Ok(None),
            };
            let expr = if let Some(o) = ordinal {
                o
            } else if let Expr::Identifier(id) = crate::bind::unparenthesized(&item.expr) {
                match crate::bind::resolve_order_identifier(&expanded_items, id) {
                    Ok(Some(resolved)) => resolved,
                    Ok(None) => item.expr.clone(),
                    Err(_) => return Ok(None),
                }
            } else {
                // ORDER BY gives select aliases priority inside expressions
                // such as `b AS a ... ORDER BY a+0`, matching the legacy binder.
                crate::bind::expand_select_aliases(
                    &item.expr,
                    &expanded_items,
                    None,
                    crate::bind::SelectAliasMode::BeforeColumns,
                )
            };
            all_exprs.push(expr);
            order_specs.push((item.asc != Some(false), item.nulls_first));
        }
    }
    let order_end = all_exprs.len();

    let (outer_ranges, outer_info) = compute_ranges_and_info(&parsed.inputs);
    let mut has_json_widths = false;
    for expr in &mut all_exprs {
        balance_boolean_chains(expr);
        if !has_json_widths && crate::query::has_json_expression(expr) {
            has_json_widths = true;
        }
    }
    let mut corr_joins = Vec::new();
    if !parsed.inputs.is_empty() {
        for expr in &mut all_exprs[where_start..where_end] {
            if let Some((subquery, negated)) = try_extract_exists(expr) {
                if let Some(spec) = compile_correlated_subquery(
                    subquery,
                    CorrelatedSubqueryMode::Exists(negated),
                    &parsed.inputs,
                    &outer_ranges,
                    &outer_info,
                    scope,
                )? {
                    corr_joins.push(spec);
                    *expr = Expr::Value(Value::Boolean(true));
                }
            } else {
                rewrite_corr_scalar_in_expr(
                    expr,
                    &parsed.inputs,
                    &outer_ranges,
                    &outer_info,
                    scope,
                    &mut corr_joins,
                )?;
            }
        }
    }

    for (idx, expr) in all_exprs.iter_mut().enumerate() {
        if detach_subqueries(expr, scope)?.is_none() {
            return Ok(None);
        }
        if !(select_start..select_end).contains(&idx) {
            fold_constant_ast(expr, scope.context);
        }
    }

    let (ranges, mut global_info) = if parsed.inputs.is_empty() {
        (Vec::new(), Vec::new())
    } else {
        let bind_inputs: Vec<(TableFactor, Schema)> = parsed
            .inputs
            .iter()
            .map(|src| (src.binding_factor.clone(), src.schema.clone()))
            .collect();
        let Ok(ranges) = crate::join::bind_inner_slots(&bind_inputs, &mut all_exprs) else {
            return Ok(None);
        };
        let mut global_info: Vec<(usize, usize, Kind)> = Vec::new();
        for (table_idx, (src, range)) in parsed.inputs.iter().zip(&ranges).enumerate() {
            debug_assert_eq!(range.start, global_info.len());
            for (col_idx, field) in src.schema.fields.iter().enumerate() {
                global_info.push((table_idx, col_idx, field.kind.clone()));
            }
        }
        (ranges, global_info)
    };

    if !corr_joins.is_empty() {
        for (corr_idx, spec) in corr_joins.iter_mut().enumerate() {
            if spec.join_type == JoinType::Left {
                let syn_g = global_info.len();
                spec.syn_global = syn_g;
                let agg_kind = spec.inner_info.last().unwrap().2.clone();
                global_info.push((usize::MAX, corr_idx, agg_kind));
            }
        }
        for expr in &mut all_exprs[where_start..where_end] {
            replace_corr_placeholders(expr, &corr_joins);
        }
    }

    Ok(Some(BoundClauses {
        all_exprs,
        where_range: where_start..where_end,
        on_ranges,
        select_range: select_start..select_end,
        select_names,
        group_range: group_start..group_end,
        having_index,
        order_range: order_start..order_end,
        order_specs,
        ranges,
        global_info,
        has_json_widths,
        corr_joins,
    }))
}

fn expand_where_conjunct(
    expr: &Expr,
    table_count: usize,
    global_info: &[(usize, usize, Kind)],
) -> Vec<Expr> {
    let norm = crate::bind::unparenthesized(expr);
    let Expr::BinaryOp {
        op: BinaryOperator::Or,
        ..
    } = norm
    else {
        return vec![norm.clone()];
    };
    let mut branches = Vec::new();
    split_disjuncts(norm, &mut branches);
    if branches.len() < 2 {
        return vec![norm.clone()];
    }
    let branch_conjuncts: Vec<Vec<Expr>> = branches
        .iter()
        .map(|b| {
            let mut cs = Vec::new();
            split_conjuncts(b, &mut cs);
            cs
        })
        .collect();

    let mut lifted = Vec::new();
    let mut first_remaining = Vec::new();
    for candidate in &branch_conjuncts[0] {
        let in_all = branch_conjuncts[1..]
            .iter()
            .all(|cs| cs.iter().any(|other| other == candidate));
        if in_all && !lifted.contains(candidate) {
            lifted.push(candidate.clone());
        } else {
            first_remaining.push(candidate.clone());
        }
    }
    let mut out = lifted.clone();
    let mut rem_branches = Vec::with_capacity(branch_conjuncts.len());
    if !first_remaining.is_empty() {
        rem_branches.push(first_remaining);
        for cs in &branch_conjuncts[1..] {
            let rem: Vec<Expr> = cs.iter().filter(|c| !lifted.contains(c)).cloned().collect();
            if rem.is_empty() {
                rem_branches.clear();
                break;
            }
            rem_branches.push(rem);
        }
    }
    if !rem_branches.is_empty() {
        let rebuilt: Vec<Expr> = rem_branches
            .iter()
            .filter_map(|cs| combine_conjuncts(cs.clone()))
            .collect();
        if let Some(or_expr) = combine_disjuncts(rebuilt) {
            out.push(or_expr);
        }
        // Derive sound single-table pre-filters when every OR branch constrains table `t`.
        for t in 0..table_count {
            let mut per_branch = Vec::with_capacity(rem_branches.len());
            let mut valid = true;
            for cs in &rem_branches {
                let mut t_cs = Vec::new();
                for c in cs {
                    let mut slots = BTreeSet::new();
                    if collect_slots(c, &mut slots)
                        && !slots.is_empty()
                        && slots
                            .iter()
                            .all(|&s| global_info.get(s).is_some_and(|info| info.0 == t))
                    {
                        t_cs.push(c.clone());
                    }
                }
                if let Some(conj) = combine_conjuncts(t_cs) {
                    per_branch.push(conj);
                } else {
                    valid = false;
                    break;
                }
            }
            if valid
                && per_branch.len() == rem_branches.len()
                && let Some(disj) = combine_disjuncts(per_branch)
            {
                out.push(disj);
            }
        }
    }
    out
}

struct PredicatePlan {
    leaf_predicates: Vec<Vec<Expr>>,
    join_edges: Vec<JoinEdge>,
    residuals: Vec<(u16, Expr, BTreeSet<usize>)>,
}

fn predicate_slot_mask(
    slots: &BTreeSet<usize>,
    table_count: usize,
    global_info: &[(usize, usize, Kind)],
    corr_joins: &[CorrelatedJoinSpec],
) -> Option<(u16, bool)> {
    let mut mask = 0u16;
    let mut has_synthetic = false;
    for &slot in slots {
        let &(t, syn_col, ref kind) = global_info.get(slot)?;
        if !supported_column_kind(kind) {
            return None;
        }
        if t >= table_count {
            has_synthetic = true;
            mask |= corr_joins.get(syn_col)?.req_outer_mask;
        } else {
            mask |= 1u16 << t;
        }
    }
    Some((mask, has_synthetic))
}

fn classify_inner_predicates(
    predicates: &[Expr],
    table_count: usize,
    global_info: &[(usize, usize, Kind)],
    corr_joins: &[CorrelatedJoinSpec],
) -> Option<PredicatePlan> {
    let mut expanded = Vec::with_capacity(predicates.len());
    for p in predicates {
        expanded.extend(expand_where_conjunct(p, table_count, global_info));
    }

    let mut leaf_predicates: Vec<Vec<Expr>> = vec![Vec::new(); table_count];
    let mut join_edges: Vec<JoinEdge> = Vec::new();
    let mut residuals: Vec<(u16, Expr, BTreeSet<usize>)> = Vec::new();

    for expr in expanded {
        if matches!(
            crate::bind::unparenthesized(&expr),
            Expr::Value(Value::Boolean(true))
        ) {
            continue;
        }
        let mut slots = BTreeSet::new();
        if !collect_slots(&expr, &mut slots) {
            return None;
        }
        let (mask, has_synthetic) =
            predicate_slot_mask(&slots, table_count, global_info, corr_joins)?;
        if has_synthetic || mask.count_ones() == 0 {
            residuals.push((mask.max(1), expr, slots));
        } else if mask.count_ones() == 1 {
            leaf_predicates[mask.trailing_zeros() as usize].push(expr);
        } else {
            if let Expr::BinaryOp {
                left,
                op: BinaryOperator::Eq,
                right,
            } = crate::bind::unparenthesized(&expr)
                && let (Some(lg), Some(rg)) = (slot_index(left), slot_index(right))
            {
                let (lt, lcol, lkind) = &global_info[lg];
                let (rt, rcol, rkind) = &global_info[rg];
                if *lt < table_count
                    && *rt < table_count
                    && lt != rt
                    && KeyLayout::bind(&[(SlotId(0), lkind.clone(), SlotId(0), rkind.clone())])
                        .is_ok()
                {
                    join_edges.push(JoinEdge {
                        left_table: *lt,
                        left_col: *lcol,
                        left_global: lg,
                        right_table: *rt,
                        right_col: *rcol,
                        right_global: rg,
                    });
                    continue;
                }
            }
            residuals.push((mask, expr, slots));
        }
    }

    Some(PredicatePlan {
        leaf_predicates,
        join_edges,
        residuals,
    })
}

struct JoinOrderPlan {
    order: Vec<usize>,
    est_rows: Vec<u64>,
    selectivities: Vec<f64>,
}

struct LeafNode {
    op: PhysicalOp,
    globals: Vec<usize>,
    filtered_rows: f64,
}

fn plan_join_order(parsed: &ParsedSelect<'_>, preds: &PredicatePlan) -> Option<JoinOrderPlan> {
    let table_count = parsed.inputs.len();
    let mut est_rows = Vec::with_capacity(table_count);
    let mut selectivities = vec![1.0f64; table_count];
    for (t, list) in preds.leaf_predicates.iter().enumerate() {
        for pred in list {
            selectivities[t] = planner::and_selectivity(selectivities[t], leaf_selectivity(pred));
        }
        est_rows.push(parsed.inputs[t].est_rows);
    }

    if table_count <= 1 {
        return Some(JoinOrderPlan {
            order: if table_count == 0 { vec![] } else { vec![0] },
            est_rows,
            selectivities,
        });
    }
    if parsed.has_left_join {
        return Some(JoinOrderPlan {
            order: (0..table_count).collect(),
            est_rows,
            selectivities,
        });
    }
    let mut adj = vec![0u16; table_count];
    for edge in &preds.join_edges {
        adj[edge.left_table] |= 1 << edge.right_table;
        adj[edge.right_table] |= 1 << edge.left_table;
    }
    let mut visited = 1u16;
    let mut stack = vec![0usize];
    while let Some(node) = stack.pop() {
        let neighbors = adj[node] & !visited;
        for next in 0..table_count {
            if neighbors & (1 << next) != 0 {
                visited |= 1 << next;
                stack.push(next);
            }
        }
    }
    if visited.count_ones() as usize != table_count {
        return None;
    }
    let estimates: Vec<planner::Estimate> = est_rows
        .iter()
        .zip(&selectivities)
        .map(|(&rows, &selectivity)| planner::Estimate { rows, selectivity })
        .collect();
    let graph: Vec<planner::Edge> = preds
        .join_edges
        .iter()
        .map(|edge| {
            let lu = parsed.inputs[edge.left_table].schema.primary == [edge.left_col];
            let ru = parsed.inputs[edge.right_table].schema.primary == [edge.right_col];
            let domain = match (lu, ru) {
                (true, true) => est_rows[edge.left_table].max(est_rows[edge.right_table]),
                (true, false) => est_rows[edge.left_table],
                (false, true) => est_rows[edge.right_table],
                (false, false) => 1,
            };
            planner::Edge {
                left: edge.left_table,
                right: edge.right_table,
                selectivity: 1.0 / domain.max(1) as f64,
            }
        })
        .collect();
    Some(JoinOrderPlan {
        order: planner::order(&estimates, &graph),
        est_rows,
        selectivities,
    })
}

#[allow(clippy::too_many_arguments)]
fn build_leaf_node(
    parsed: &mut ParsedSelect<'_>,
    clauses: &BoundClauses,
    leaf_predicates: &[Expr],
    all_needed: &BTreeSet<usize>,
    join_key_globals: &BTreeSet<usize>,
    table_idx: usize,
    scan_id: usize,
    filtered_rows: f64,
    cenv: &CompileEnv<'_>,
) -> Result<Option<LeafNode>> {
    let range = clauses.ranges[table_idx].clone();
    let global_info = &clauses.global_info;
    let src = &mut parsed.inputs[table_idx];
    let schema = &src.schema;

    if let Some(mut node) = src.derived_op.take() {
        let globals: Vec<usize> = range.clone().collect();
        if let Some(combined) = combine_conjuncts(leaf_predicates.to_vec()) {
            let slot_map = slot_lookup_map(&globals, global_info);
            let Some(pred) =
                compile_bound_predicate(&combined, &|g| slot_map.get(&g).cloned(), cenv)
            else {
                return Ok(None);
            };
            node = PhysicalOp::Filter(FilterOp {
                input: Box::new(node),
                predicate: pred,
            });
        }
        return Ok(Some(LeafNode {
            op: node,
            globals,
            filtered_rows,
        }));
    }

    let table = src.base_table.as_deref().unwrap();
    let is_virtual_system = src.is_virtual_system;
    let mut pushdown_exprs = Vec::new();
    let mut residual_leaf_exprs = Vec::new();
    let mut local_conjuncts = Vec::new();
    let mut prune_ops: Vec<(usize, PruneOp)> = Vec::new();
    for pred in leaf_predicates {
        if let Some(local) = remap_expr_to_local(pred, range.start, schema) {
            local_conjuncts.push(local.clone());
            prune_ops.extend(crate::expr::CompiledFilter::column_prune_expr(
                &local,
                schema,
                cenv.context,
            ));
            if ParallelPredicate::new(&local, schema, cenv.context).is_some() {
                pushdown_exprs.push(local);
            } else {
                residual_leaf_exprs.push(pred.clone());
            }
        } else {
            residual_leaf_exprs.push(pred.clone());
        }
    }
    let lookup = if is_virtual_system {
        None
    } else if let Some(local_where) = combine_conjuncts(local_conjuncts) {
        if let Some(values) =
            crate::expr::primary_key_prefix(Some(&local_where), schema, cenv.context)
        {
            Some(ScanLookup::PrimaryPrefix(values))
        } else if let Some((index, values)) =
            crate::query::secondary_lookup(Some(&local_where), schema, cenv.context)
        {
            let sorted_int_pk = schema.single_primary().is_some_and(|pos| {
                matches!(
                    schema.fields[pos].kind,
                    Kind::Int | Kind::Int32 | Kind::Int24 | Kind::Int16 | Kind::Int8
                )
            });
            Some(ScanLookup::SecondaryIndex {
                index: Box::new(index),
                values,
                sorted_int_pk,
            })
        } else {
            None
        }
    } else {
        None
    };
    let parallel_predicate = if let Some(combined) = combine_conjuncts(pushdown_exprs) {
        Some(
            ParallelPredicate::new(&combined, schema, cenv.context)
                .ok_or_else(|| crate::types::bad("leaf predicate vanished"))?,
        )
    } else {
        None
    };

    let mut leaf_output_globals: Vec<usize> = all_needed
        .iter()
        .copied()
        .filter(|g| range.contains(g))
        .collect();
    let mut filter_slots = BTreeSet::new();
    for expr in &residual_leaf_exprs {
        collect_slots(expr, &mut filter_slots);
    }
    for g in filter_slots {
        if !leaf_output_globals.contains(&g) {
            leaf_output_globals.push(g);
        }
    }
    if leaf_output_globals.is_empty() {
        leaf_output_globals.push(range.start);
    }

    let mut early_bits = parallel_predicate
        .as_ref()
        .map_or_else(|| vec![false; schema.fields.len()], |p| p.columns.clone());
    let has_rf_early = leaf_output_globals
        .iter()
        .any(|g| join_key_globals.contains(g));
    let mut late_bits = vec![false; schema.fields.len()];
    let mut has_late = false;
    let mut output_sources = Vec::with_capacity(leaf_output_globals.len());

    let use_split = parallel_predicate.is_some() || has_rf_early;
    for &g in &leaf_output_globals {
        let local = g - range.start;
        let is_early_col = early_bits[local] || join_key_globals.contains(&g);
        if use_split && !is_early_col {
            late_bits[local] = true;
            has_late = true;
            output_sources.push((true, local));
        } else {
            early_bits[local] = true;
            output_sources.push((false, local));
        }
    }

    let early = ColumnMask::new(early_bits)?;
    let late = if has_late {
        Some(ColumnMask::new(late_bits)?)
    } else {
        None
    };
    let mut node = PhysicalOp::ColumnScan(Box::new(ScanOp {
        scan_id,
        table: table.to_string(),
        schema: schema.clone(),
        early,
        late,
        predicate: parallel_predicate,
        prune: prune_ops,
        output_sources,
        lookup,
    }));

    if let Some(combined) = combine_conjuncts(residual_leaf_exprs) {
        let slot_map = slot_lookup_map(&leaf_output_globals, global_info);
        let Some(pred) = compile_bound_predicate(&combined, &|g| slot_map.get(&g).cloned(), cenv)
        else {
            return Ok(None);
        };
        node = PhysicalOp::Filter(FilterOp {
            input: Box::new(node),
            predicate: pred,
        });
    }
    Ok(Some(LeafNode {
        op: node,
        globals: leaf_output_globals,
        filtered_rows,
    }))
}

fn apply_ready_residuals(
    current_op: &mut PhysicalOp,
    current_globals: &[usize],
    current_mask: u16,
    residuals: &[(u16, Expr, BTreeSet<usize>)],
    residual_placed: &mut [bool],
    global_info: &[(usize, usize, Kind)],
    cenv: &CompileEnv<'_>,
) -> Result<Option<()>> {
    let mut ready = Vec::new();
    for (idx, (mask, expr, slots)) in residuals.iter().enumerate() {
        if !residual_placed[idx]
            && (*mask & !current_mask) == 0
            && slots.iter().all(|g| current_globals.contains(g))
        {
            ready.push(expr.clone());
            residual_placed[idx] = true;
        }
    }
    if let Some(combined) = combine_conjuncts(ready) {
        let slot_map = slot_lookup_map(current_globals, global_info);
        let Some(pred) = compile_bound_predicate(&combined, &|g| slot_map.get(&g).cloned(), cenv)
        else {
            return Ok(None);
        };
        let prev = std::mem::replace(current_op, PhysicalOp::OneRow);
        *current_op = PhysicalOp::Filter(FilterOp {
            input: Box::new(prev),
            predicate: pred,
        });
    }
    Ok(Some(()))
}

#[allow(clippy::too_many_arguments)]
fn attach_correlated_joins(
    mut current_op: PhysicalOp,
    mut current_globals: Vec<usize>,
    current_mask: u16,
    corr_joins: Vec<CorrelatedJoinSpec>,
    residuals: &[(u16, Expr, BTreeSet<usize>)],
    residual_placed: &mut [bool],
    top_slots: &BTreeSet<usize>,
    global_info: &[(usize, usize, Kind)],
    view: &View<'_>,
    cenv: &CompileEnv<'_>,
) -> Result<Option<(PhysicalOp, Vec<usize>)>> {
    let (semi_anti, scalar_aggs): (Vec<_>, Vec<_>) = corr_joins
        .into_iter()
        .partition(|c| c.join_type != JoinType::Left);
    let mut ordered = semi_anti;
    ordered.extend(scalar_aggs);

    for pos in 0..ordered.len() {
        let corr = std::mem::replace(
            &mut ordered[pos],
            CorrelatedJoinSpec {
                join_type: JoinType::Semi,
                build_op: PhysicalOp::OneRow,
                inner_globals: Vec::new(),
                inner_info: Vec::new(),
                corr_edges: Vec::new(),
                corr_residuals: Vec::new(),
                req_outer_mask: 0,
                req_outer_globals: BTreeSet::new(),
                syn_global: usize::MAX,
            },
        );
        if (corr.req_outer_mask & !current_mask) != 0 {
            return Ok(None);
        }

        let mut keep = top_slots.clone();
        for (r_idx, (_, _, slots)) in residuals.iter().enumerate() {
            if !residual_placed[r_idx] {
                keep.extend(slots.iter().copied());
            }
        }
        for rem in &ordered[pos + 1..] {
            keep.extend(rem.req_outer_globals.iter().copied());
        }

        let mut key_parts = Vec::with_capacity(corr.corr_edges.len());
        let mut probe_runtime_targets = Vec::with_capacity(corr.corr_edges.len());
        for edge in &corr.corr_edges {
            let Some(b_pos) = corr
                .inner_globals
                .iter()
                .position(|&g| g == edge.inner_global)
            else {
                return Ok(None);
            };
            let Some(p_pos) = current_globals.iter().position(|&g| g == edge.outer_global) else {
                return Ok(None);
            };
            probe_runtime_targets.push(trace_output_runtime_target(&corr.build_op, b_pos, view));
            key_parts.push((
                SlotId(b_pos as u16),
                corr.inner_info[edge.inner_global].2.clone(),
                SlotId(p_pos as u16),
                global_info[edge.outer_global].2.clone(),
            ));
        }
        let layout = KeyLayout::bind(&key_parts)?;

        let mut new_globals = Vec::new();
        let mut output_sources = Vec::new();
        let mut output_kinds = Vec::new();
        for (i, &g) in current_globals.iter().enumerate() {
            if keep.contains(&g) {
                new_globals.push(g);
                output_sources.push(JoinOutputSlot::Probe(i));
                output_kinds.push(global_info[g].2.clone());
            }
        }

        let mut build_projected = Vec::new();
        let mut residual = None;
        let mut residual_sources = Vec::new();
        let mut residual_schema = None;

        if corr.join_type == JoinType::Left {
            let agg_pos = corr.inner_globals.len() - 1;
            build_projected.push(SlotId(agg_pos as u16));
            new_globals.push(corr.syn_global);
            output_sources.push(JoinOutputSlot::Build(0));
            output_kinds.push(corr.inner_info[agg_pos].2.clone());
        } else {
            if new_globals.is_empty() && !current_globals.is_empty() {
                new_globals.push(current_globals[0]);
                output_sources.push(JoinOutputSlot::Probe(0));
                output_kinds.push(global_info[current_globals[0]].2.clone());
            }
            if let Some(combined) = combine_conjuncts(corr.corr_residuals) {
                let mut res_in = BTreeSet::new();
                let mut res_out = BTreeSet::new();
                if !collect_slots_with(&combined, &mut res_in, Some(&mut res_out)) {
                    return Ok(None);
                }
                let mut residual_kinds = Vec::with_capacity(res_out.len() + res_in.len());
                let mut outer_res_map = HashMap::new();
                for og in res_out {
                    let Some(p_pos) = current_globals.iter().position(|&g| g == og) else {
                        return Ok(None);
                    };
                    let idx = residual_sources.len();
                    let kind = global_info[og].2.clone();
                    residual_sources.push(JoinOutputSlot::Probe(p_pos));
                    residual_kinds.push(kind.clone());
                    outer_res_map.insert(og, (SlotId(idx as u16), kind));
                }
                let mut inner_res_map = HashMap::new();
                for ig in res_in {
                    let Some(b_pos) = corr.inner_globals.iter().position(|&g| g == ig) else {
                        return Ok(None);
                    };
                    let payload_idx = build_projected.len();
                    build_projected.push(SlotId(b_pos as u16));
                    let idx = residual_sources.len();
                    let kind = corr.inner_info[ig].2.clone();
                    residual_sources.push(JoinOutputSlot::Build(payload_idx));
                    residual_kinds.push(kind.clone());
                    inner_res_map.insert(ig, (SlotId(idx as u16), kind));
                }
                let custom = |expr: &Expr| -> Option<(SlotId, Kind)> {
                    let og = outer_slot_index(expr)?;
                    outer_res_map.get(&og).cloned()
                };
                let Some(pred) = compile_bound_predicate_with_custom(
                    &combined,
                    &|ig| inner_res_map.get(&ig).cloned(),
                    cenv,
                    Some(&custom),
                ) else {
                    return Ok(None);
                };
                residual = Some(pred);
                residual_schema = Some(super::schema(residual_kinds));
            }
        }

        let probe_schema = super::schema(
            current_globals
                .iter()
                .map(|&g| global_info[g].2.clone())
                .collect(),
        );
        let output_schema = super::schema(output_kinds);
        let runtime_targets = vec![None; key_parts.len()];
        current_op = PhysicalOp::HashJoin(Box::new(HashJoinOp {
            join_type: corr.join_type,
            build: Box::new(corr.build_op),
            probe: Box::new(current_op),
            layout,
            build_projected,
            probe_schema,
            output_sources,
            output_schema,
            residual,
            residual_sources,
            residual_schema,
            runtime_targets,
            probe_runtime_targets,
        }));
        current_globals = new_globals;
        if apply_ready_residuals(
            &mut current_op,
            &current_globals,
            current_mask,
            residuals,
            residual_placed,
            global_info,
            cenv,
        )?
        .is_none()
        {
            return Ok(None);
        }
    }

    Ok(Some((current_op, current_globals)))
}

#[allow(clippy::too_many_arguments)]
fn assemble_join_pipeline(
    inputs: &[ParsedSource],
    est_rows: &[u64],
    order: &[usize],
    leaf_nodes: &mut [Option<LeafNode>],
    join_edges: &[JoinEdge],
    residuals: &[(u16, Expr, BTreeSet<usize>)],
    step_residuals_by_table: Option<&[Vec<Expr>]>,
    top_slots: &BTreeSet<usize>,
    global_info: &[(usize, usize, Kind)],
    corr_joins: Vec<CorrelatedJoinSpec>,
    view: &View<'_>,
    cenv: &CompileEnv<'_>,
) -> Result<Option<(PhysicalOp, Vec<usize>)>> {
    if order.is_empty() {
        return Ok(Some((PhysicalOp::OneRow, Vec::new())));
    }
    let first = order[0];
    let LeafNode {
        op: mut current_op,
        globals: mut current_globals,
        filtered_rows: mut current_rows,
    } = leaf_nodes[first].take().unwrap();
    let mut current_mask = 1u16 << first;
    let mut residual_placed = vec![false; residuals.len()];

    if step_residuals_by_table.is_none()
        && apply_ready_residuals(
            &mut current_op,
            &current_globals,
            current_mask,
            residuals,
            &mut residual_placed,
            global_info,
            cenv,
        )?
        .is_none()
    {
        return Ok(None);
    }

    for (step, &next_table) in order.iter().enumerate().skip(1) {
        let LeafNode {
            op: next_op,
            globals: next_globals,
            filtered_rows: next_rows,
        } = leaf_nodes[next_table].take().unwrap();
        let next_mask = 1u16 << next_table;
        let join_type = inputs[next_table].join_type;
        let step_edges: Vec<&JoinEdge> = join_edges
            .iter()
            .filter(|edge| {
                let em = (1u16 << edge.left_table) | (1u16 << edge.right_table);
                (em & current_mask) != 0 && (em & next_mask) != 0
            })
            .collect();
        if step_edges.is_empty() {
            return Ok(None);
        }

        // Preserve left-hand probe rows for LEFT JOIN; never swap probe and build sides.
        let build_next = if join_type == JoinType::Left {
            true
        } else {
            next_rows <= current_rows
        };
        let (build_op, build_globals, probe_op, probe_globals) = if build_next {
            (next_op, next_globals, current_op, current_globals)
        } else {
            (current_op, current_globals, next_op, next_globals)
        };

        let mut key_parts = Vec::with_capacity(step_edges.len());
        let mut runtime_targets = Vec::with_capacity(step_edges.len());
        for edge in &step_edges {
            let (next_g, cur_g) = if edge.left_table == next_table {
                (edge.left_global, edge.right_global)
            } else {
                (edge.right_global, edge.left_global)
            };
            let (build_g, probe_g) = if build_next {
                (next_g, cur_g)
            } else {
                (cur_g, next_g)
            };
            let Some(b_pos) = build_globals.iter().position(|&g| g == build_g) else {
                return Ok(None);
            };
            let Some(p_pos) = probe_globals.iter().position(|&g| g == probe_g) else {
                return Ok(None);
            };
            if join_type == JoinType::Inner {
                runtime_targets.push(trace_output_runtime_target(&probe_op, p_pos, view));
            } else {
                runtime_targets.push(None);
            }
            key_parts.push((
                SlotId(b_pos as u16),
                global_info[build_g].2.clone(),
                SlotId(p_pos as u16),
                global_info[probe_g].2.clone(),
            ));
        }
        let layout = KeyLayout::bind(&key_parts)?;

        let combined_mask = current_mask | next_mask;
        let mut step_residuals = Vec::new();
        let mut step_residual_slots = BTreeSet::new();
        if let Some(per_table) = step_residuals_by_table {
            for expr in &per_table[next_table] {
                let mut slots = BTreeSet::new();
                if !collect_slots(expr, &mut slots) {
                    return Ok(None);
                }
                step_residuals.push(expr.clone());
                step_residual_slots.extend(slots);
            }
        } else {
            for (idx, (mask, expr, slots)) in residuals.iter().enumerate() {
                if !residual_placed[idx]
                    && (*mask & !combined_mask) == 0
                    && slots
                        .iter()
                        .all(|g| probe_globals.contains(g) || build_globals.contains(g))
                {
                    step_residuals.push(expr.clone());
                    step_residual_slots.extend(slots.iter().copied());
                    residual_placed[idx] = true;
                }
            }
        }

        let mut keep = top_slots.clone();
        keep.extend(step_residual_slots);
        for corr in &corr_joins {
            keep.extend(corr.req_outer_globals.iter().copied());
        }
        for &later_table in &order[step + 1..] {
            let later_mask = 1u16 << later_table;
            for edge in join_edges {
                let em = (1u16 << edge.left_table) | (1u16 << edge.right_table);
                if (em & later_mask) != 0 {
                    keep.insert(edge.left_global);
                    keep.insert(edge.right_global);
                }
            }
            if let Some(per_table) = step_residuals_by_table {
                for expr in &per_table[later_table] {
                    collect_slots(expr, &mut keep);
                }
            }
        }
        for (idx, (_, _, slots)) in residuals.iter().enumerate() {
            if !residual_placed[idx] {
                keep.extend(slots.iter().copied());
            }
        }

        let mut build_projected = Vec::new();
        let mut new_globals = Vec::new();
        let mut output_sources = Vec::new();
        let mut output_kinds = Vec::new();
        for (i, &g) in probe_globals.iter().enumerate() {
            if keep.contains(&g) {
                new_globals.push(g);
                output_sources.push(JoinOutputSlot::Probe(i));
                output_kinds.push(global_info[g].2.clone());
            }
        }
        for (i, &g) in build_globals.iter().enumerate() {
            if keep.contains(&g) && !new_globals.contains(&g) {
                let payload_idx = build_projected.len();
                build_projected.push(SlotId(i as u16));
                new_globals.push(g);
                output_sources.push(JoinOutputSlot::Build(payload_idx));
                output_kinds.push(global_info[g].2.clone());
            }
        }
        if new_globals.is_empty() {
            new_globals.push(probe_globals[0]);
            output_sources.push(JoinOutputSlot::Probe(0));
            output_kinds.push(global_info[probe_globals[0]].2.clone());
        }

        let residual = if let Some(combined) = combine_conjuncts(step_residuals) {
            let slot_map = slot_lookup_map(&new_globals, global_info);
            let Some(pred) =
                compile_bound_predicate(&combined, &|g| slot_map.get(&g).cloned(), cenv)
            else {
                return Ok(None);
            };
            Some(pred)
        } else {
            None
        };

        let probe_schema = super::schema(
            probe_globals
                .iter()
                .map(|&g| global_info[g].2.clone())
                .collect(),
        );
        let output_schema = super::schema(output_kinds);
        current_op = PhysicalOp::HashJoin(Box::new(HashJoinOp {
            join_type,
            build: Box::new(build_op),
            probe: Box::new(probe_op),
            layout,
            build_projected,
            probe_schema,
            output_sources,
            output_schema,
            residual,
            residual_sources: Vec::new(),
            residual_schema: None,
            runtime_targets,
            probe_runtime_targets: Vec::new(),
        }));
        current_globals = new_globals;
        current_mask = combined_mask;
        let mut join_sel = None::<f64>;
        for edge in &step_edges {
            let lu = inputs[edge.left_table].schema.primary == [edge.left_col];
            let ru = inputs[edge.right_table].schema.primary == [edge.right_col];
            let domain = match (lu, ru) {
                (true, true) => est_rows[edge.left_table].max(est_rows[edge.right_table]),
                (true, false) => est_rows[edge.left_table],
                (false, true) => est_rows[edge.right_table],
                (false, false) => continue,
            };
            let sel = 1.0 / domain.max(1) as f64;
            join_sel = Some(join_sel.map_or(sel, |prev| prev.min(sel)));
        }
        current_rows = match join_sel {
            Some(sel) => (current_rows * next_rows * sel).max(1.0),
            None => (current_rows * next_rows * 0.1)
                .min(current_rows.max(next_rows) * 4.0)
                .max(1.0),
        };
    }

    if !corr_joins.is_empty() {
        let Some((next_op, next_globals)) = attach_correlated_joins(
            current_op,
            current_globals,
            current_mask,
            corr_joins,
            residuals,
            &mut residual_placed,
            top_slots,
            global_info,
            view,
            cenv,
        )?
        else {
            return Ok(None);
        };
        current_op = next_op;
        current_globals = next_globals;
    }

    let mut unplaced = Vec::new();
    for (idx, (_, expr, _)) in residuals.iter().enumerate() {
        if !residual_placed[idx] {
            unplaced.push(expr.clone());
        }
    }
    if let Some(combined) = combine_conjuncts(unplaced) {
        let slot_map = slot_lookup_map(&current_globals, global_info);
        let Some(pred) = compile_bound_predicate(&combined, &|g| slot_map.get(&g).cloned(), cenv)
        else {
            return Ok(None);
        };
        current_op = PhysicalOp::Filter(FilterOp {
            input: Box::new(current_op),
            predicate: pred,
        });
    }

    Ok(Some((current_op, current_globals)))
}

#[allow(clippy::too_many_arguments)]
fn window_slot_index(expr: &Expr) -> Option<usize> {
    let Expr::Identifier(id) = crate::bind::unparenthesized(expr) else {
        return None;
    };
    id.value.strip_prefix("__mors_window_")?.parse().ok()
}

fn apply_window_op(
    input_op: PhysicalOp,
    input_schema: Schema,
    mut proj_exprs: Vec<Expr>,
    context: EvalContext<'_>,
) -> Result<(PhysicalOp, Vec<Expr>, Vec<Kind>)> {
    if !proj_exprs
        .iter()
        .any(crate::window::contains_in_current_query)
    {
        return Ok((input_op, proj_exprs, Vec::new()));
    }
    for expr in &mut proj_exprs {
        let _ = visit_expressions_mut(expr, |node| {
            if let Expr::Value(Value::Placeholder(tag)) = node
                && tag.starts_with(AGG_SLOT_PREFIX)
            {
                *node = Expr::Identifier(Ident::new(tag.as_str()));
            }
            ControlFlow::<()>::Continue(())
        });
    }
    let base_len = input_schema.fields.len();
    let win_query = Query {
        with: None,
        body: Box::new(SetExpr::Select(Box::new(Select {
            select_token: sqlparser::ast::helpers::attached_token::AttachedToken::empty(),
            distinct: None,
            top: None,
            top_before_distinct: false,
            projection: proj_exprs
                .into_iter()
                .map(SelectItem::UnnamedExpr)
                .collect(),
            into: None,
            from: Vec::new(),
            lateral_views: Vec::new(),
            prewhere: None,
            selection: None,
            group_by: GroupByExpr::Expressions(Vec::new(), Vec::new()),
            cluster_by: Vec::new(),
            distribute_by: Vec::new(),
            sort_by: Vec::new(),
            having: None,
            named_window: Vec::new(),
            qualify: None,
            window_before_qualify: false,
            value_table_mode: None,
            connect_by: None,
        }))),
        order_by: None,
        limit: None,
        limit_by: Vec::new(),
        offset: None,
        fetch: None,
        locks: Vec::new(),
        for_clause: None,
        settings: None,
        format_clause: None,
    };
    let (rewritten_query, windowed_schema, win_plan) =
        crate::window::plan(&win_query, Some(&input_schema), context)?;
    let SetExpr::Select(rewritten_select) = rewritten_query.body.as_ref() else {
        unreachable!();
    };
    let rewritten_exprs = rewritten_select
        .projection
        .iter()
        .map(|item| match item {
            SelectItem::UnnamedExpr(e) | SelectItem::ExprWithAlias { expr: e, .. } => e.clone(),
            _ => unreachable!(),
        })
        .collect();
    let win_kinds = windowed_schema.fields[base_len..]
        .iter()
        .map(|f| f.kind.clone())
        .collect();
    let win_op = PhysicalOp::Window(Box::new(WindowOp {
        input: Box::new(input_op),
        plan: win_plan,
        output_schema: windowed_schema,
    }));
    Ok((win_op, rewritten_exprs, win_kinds))
}

#[allow(clippy::too_many_arguments)]
fn build_output_pipeline(
    input_op: PhysicalOp,
    base_slots: &HashMap<usize, (SlotId, Kind)>,
    clauses: &BoundClauses,
    inputs: &[ParsedSource],
    apply_json_widths: bool,
    distinct: bool,
    has_group_by: bool,
    limit: Option<usize>,
    offset: usize,
    sub_scalars: Vec<(PhysicalPlan, Kind)>,
    sub_ins: Vec<(PhysicalPlan, Kind)>,
    cenv: &CompileEnv<'_>,
) -> Result<Option<(PhysicalPlan, Schema, Vec<Column>)>> {
    let select_ast = &clauses.all_exprs[clauses.select_range.clone()];
    let group_ast = &clauses.all_exprs[clauses.group_range.clone()];
    let order_ast = &clauses.all_exprs[clauses.order_range.clone()];
    let having_ast = clauses.having_index.map(|i| &clauses.all_exprs[i]);
    let has_aggregates = has_group_by
        || select_ast.iter().any(contains_aggregate)
        || having_ast.is_some_and(contains_aggregate);
    if !has_aggregates && having_ast.is_some() {
        return Err(crate::types::Error::unsupported(
            "HAVING without grouping or an aggregate is not implemented",
        ));
    }

    let distinct_order_err = || {
        crate::types::Error::new(
            1149,
            "42000",
            "SQL syntax error: for SELECT DISTINCT, ORDER BY expressions must appear in select list",
        )
    };

    let (mut root_op, mut post_kinds, hidden_order_slots) = if has_aggregates {
        let mut bound_groups = Vec::with_capacity(group_ast.len());
        let mut group_kinds = Vec::with_capacity(group_ast.len());
        for g_expr in group_ast {
            if contains_aggregate(g_expr) {
                return Err(Error::new(
                    20301,
                    "HY000",
                    "invalid input: GROUP BY clause cannot contain aggregate functions",
                ));
            }
            let Some(bound) =
                compile_bound_expr(g_expr, &|g| base_slots.get(&g).cloned(), None, cenv)
            else {
                return Ok(None);
            };
            crate::aggregate::scalar_key(bound.kind())?;
            group_kinds.push(bound.kind().clone());
            bound_groups.push(bound);
        }

        let mut agg_specs = Vec::new();
        let mut agg_kinds = Vec::new();
        let mut agg_ast_keys = Vec::new();
        let mut rewritten_selects = Vec::with_capacity(select_ast.len());
        for s_expr in select_ast {
            let Some(rewritten) = rewrite_post_agg_expr(
                s_expr,
                group_ast,
                &group_kinds,
                base_slots,
                cenv,
                &mut agg_specs,
                &mut agg_kinds,
                &mut agg_ast_keys,
            )?
            else {
                return Ok(None);
            };
            rewritten_selects.push(rewritten);
        }
        let rewritten_having = match having_ast {
            Some(h) => {
                let Some(rewritten) = rewrite_post_agg_expr(
                    h,
                    group_ast,
                    &group_kinds,
                    base_slots,
                    cenv,
                    &mut agg_specs,
                    &mut agg_kinds,
                    &mut agg_ast_keys,
                )?
                else {
                    return Ok(None);
                };
                Some(rewritten)
            }
            None => None,
        };

        let mut order_matching_select = Vec::with_capacity(order_ast.len());
        let mut extra_order_rewritten = Vec::new();
        for (o_expr, &spec) in order_ast.iter().zip(&clauses.order_specs) {
            if distinct
                && matches!(
                    crate::aggregate::normalized(o_expr),
                    Expr::Value(Value::Null)
                )
            {
                continue;
            }
            let norm = crate::aggregate::normalized(o_expr);
            if let Some(pos) = select_ast
                .iter()
                .position(|s| crate::aggregate::normalized(s) == norm)
            {
                order_matching_select.push((Ok(pos), spec));
            } else {
                if distinct {
                    return Err(distinct_order_err());
                }
                let Some(rewritten) = rewrite_post_agg_expr(
                    o_expr,
                    group_ast,
                    &group_kinds,
                    base_slots,
                    cenv,
                    &mut agg_specs,
                    &mut agg_kinds,
                    &mut agg_ast_keys,
                )?
                else {
                    return Ok(None);
                };
                let extra_pos = select_ast.len() + extra_order_rewritten.len();
                extra_order_rewritten.push(rewritten);
                order_matching_select.push((Err(extra_pos), spec));
            }
        }

        let mut post_agg_kinds = group_kinds;
        post_agg_kinds.extend(agg_kinds);
        if inputs.len() > 1
            && agg_specs
                .iter()
                .any(|spec| matches!(spec, AggregateSpec::AnyValue(_)))
        {
            return Ok(None);
        }
        let mut agg_op = PhysicalOp::HashAggregate(HashAggregateOp {
            input: Box::new(input_op),
            group_by: bound_groups,
            aggregates: agg_specs,
            output_schema: super::schema(post_agg_kinds.clone()),
        });
        if let Some(having_rewritten) = rewritten_having {
            let post_agg_lookup = |idx_expr: &Expr| -> Option<(SlotId, Kind)> {
                let idx = agg_slot_index(idx_expr)?;
                Some((SlotId(idx as u16), post_agg_kinds.get(idx)?.clone()))
            };
            let Some(pred) = compile_bound_predicate_with_custom(
                &having_rewritten,
                &|_| None,
                cenv,
                Some(&post_agg_lookup),
            ) else {
                return Ok(None);
            };
            agg_op = PhysicalOp::Filter(FilterOp {
                input: Box::new(agg_op),
                predicate: pred,
            });
        }

        let all_rewritten: Vec<Expr> = rewritten_selects
            .into_iter()
            .chain(extra_order_rewritten)
            .collect();
        let mut win_input_schema = super::schema(post_agg_kinds.clone());
        for (i, field) in win_input_schema.fields.iter_mut().enumerate() {
            field.name = format!("{AGG_SLOT_PREFIX}{i}");
        }
        let win_base = post_agg_kinds.len();
        let (post_win_op, win_rewritten, win_kinds) =
            apply_window_op(agg_op, win_input_schema, all_rewritten, cenv.context)?;
        let post_win_lookup = |idx_expr: &Expr| -> Option<(SlotId, Kind)> {
            if let Some(idx) = agg_slot_index(idx_expr) {
                return Some((SlotId(idx as u16), post_agg_kinds.get(idx)?.clone()));
            }
            let w_idx = window_slot_index(idx_expr)?;
            Some((
                SlotId((win_base + w_idx) as u16),
                win_kinds.get(w_idx)?.clone(),
            ))
        };

        let mut proj_exprs = Vec::with_capacity(win_rewritten.len());
        let mut proj_kinds = Vec::with_capacity(win_rewritten.len());
        for expr in win_rewritten {
            let Some(bound) = compile_bound_expr_with_custom(
                &expr,
                &|_| None,
                None,
                cenv,
                Some(&post_win_lookup),
            ) else {
                return Ok(None);
            };
            proj_kinds.push(bound.kind().clone());
            proj_exprs.push(bound);
        }
        let proj_op = PhysicalOp::Project(ProjectOp {
            input: Box::new(post_win_op),
            exprs: proj_exprs,
            output_schema: super::schema(proj_kinds.clone()),
        });
        (proj_op, proj_kinds, order_matching_select)
    } else {
        let mut raw_proj_exprs: Vec<Expr> = select_ast.to_vec();
        let mut order_matching_select = Vec::with_capacity(order_ast.len());
        for (o_expr, &spec) in order_ast.iter().zip(&clauses.order_specs) {
            if distinct
                && matches!(
                    crate::aggregate::normalized(o_expr),
                    Expr::Value(Value::Null)
                )
            {
                continue;
            }
            let norm = crate::aggregate::normalized(o_expr);
            if let Some(pos) = select_ast
                .iter()
                .position(|s| crate::aggregate::normalized(s) == norm)
            {
                order_matching_select.push((Ok(pos), spec));
            } else {
                if distinct {
                    return Err(distinct_order_err());
                }
                let extra_pos = raw_proj_exprs.len();
                raw_proj_exprs.push(o_expr.clone());
                order_matching_select.push((Err(extra_pos), spec));
            }
        }

        let base_width = base_slots
            .values()
            .map(|(s, _)| s.0 as usize + 1)
            .max()
            .unwrap_or(0)
            .max(1);
        let mut win_input_schema = super::schema(vec![Kind::Int; base_width]);
        for (&g, (slot, kind)) in base_slots {
            let field = &mut win_input_schema.fields[slot.0 as usize];
            field.name = format!("__mors_join_{g}");
            field.kind = kind.clone();
        }
        let (post_win_op, win_rewritten, win_kinds) =
            apply_window_op(input_op, win_input_schema, raw_proj_exprs, cenv.context)?;
        let win_lookup = |idx_expr: &Expr| -> Option<(SlotId, Kind)> {
            let w_idx = window_slot_index(idx_expr)?;
            Some((
                SlotId((base_width + w_idx) as u16),
                win_kinds.get(w_idx)?.clone(),
            ))
        };

        let mut proj_exprs = Vec::with_capacity(win_rewritten.len());
        let mut proj_kinds = Vec::with_capacity(win_rewritten.len());
        for expr in win_rewritten {
            let Some(bound) = compile_bound_expr_with_custom(
                &expr,
                &|g| base_slots.get(&g).cloned(),
                None,
                cenv,
                Some(&win_lookup),
            ) else {
                return Ok(None);
            };
            proj_kinds.push(bound.kind().clone());
            proj_exprs.push(bound);
        }
        let proj_op = PhysicalOp::Project(ProjectOp {
            input: Box::new(post_win_op),
            exprs: proj_exprs,
            output_schema: super::schema(proj_kinds.clone()),
        });
        (proj_op, proj_kinds, order_matching_select)
    };

    if distinct {
        let mut dedup_groups = Vec::with_capacity(select_ast.len());
        for (i, kind) in post_kinds[..select_ast.len()].iter().enumerate() {
            crate::aggregate::scalar_key(kind)?;
            dedup_groups.push(BoundExpr::Slot {
                slot: SlotId(i as u16),
                kind: kind.clone(),
            });
        }
        root_op = PhysicalOp::HashAggregate(HashAggregateOp {
            input: Box::new(root_op),
            group_by: dedup_groups,
            aggregates: Vec::new(),
            output_schema: super::schema(post_kinds[..select_ast.len()].to_vec()),
        });
        post_kinds.truncate(select_ast.len());
    }

    if !hidden_order_slots.is_empty() {
        let mut sort_keys = Vec::with_capacity(hidden_order_slots.len());
        let mut has_extra_sort_cols = false;
        for (target_res, (asc, nulls_first)) in hidden_order_slots {
            let pos = match target_res {
                Ok(p) => p,
                Err(p) => {
                    has_extra_sort_cols = true;
                    p
                }
            };
            if post_kinds[pos] == Kind::Json {
                return Err(crate::types::Error::unsupported(
                    "JSON ordering is not implemented",
                ));
            }
            let direction = SortDirection {
                ascending: asc,
                nulls_first: nulls_first.unwrap_or(asc),
            };
            sort_keys.push((
                BoundExpr::Slot {
                    slot: SlotId(pos as u16),
                    kind: post_kinds[pos].clone(),
                },
                direction,
            ));
        }
        root_op = PhysicalOp::Sort(SortOp {
            input: Box::new(root_op),
            keys: sort_keys,
            limit,
            offset,
            output_schema: super::schema(post_kinds.clone()),
        });
        if has_extra_sort_cols {
            let trim_kinds = post_kinds[..select_ast.len()].to_vec();
            let trim_exprs = trim_kinds
                .iter()
                .enumerate()
                .map(|(i, k)| BoundExpr::Slot {
                    slot: SlotId(i as u16),
                    kind: k.clone(),
                })
                .collect();
            root_op = PhysicalOp::Project(ProjectOp {
                input: Box::new(root_op),
                exprs: trim_exprs,
                output_schema: super::schema(trim_kinds.clone()),
            });
            post_kinds = trim_kinds;
        }
    } else if limit.is_some() || offset > 0 {
        root_op = PhysicalOp::Limit(LimitOp {
            input: Box::new(root_op),
            limit,
            offset,
        });
    }

    let mut out_schema = super::schema(post_kinds[..select_ast.len()].to_vec());
    let mut columns = Vec::with_capacity(select_ast.len());
    for ((field, name), s_expr) in out_schema
        .fields
        .iter_mut()
        .zip(&clauses.select_names)
        .zip(select_ast)
    {
        field.name = name.clone();
        if crate::conditional::boolean_expr(s_expr) {
            field.kind = Kind::Bool;
        }
        if let Some(global) = slot_index(s_expr)
            && let Some(&(table_idx, col_idx, _)) = clauses.global_info.get(global)
            && let Some(src_field) = inputs
                .get(table_idx)
                .and_then(|src| src.schema.fields.get(col_idx))
        {
            field.nullable = src_field.nullable;
            field.float_display = src_field.float_display;
        }
        columns.push(crate::query::projection_column(
            field,
            Some(s_expr),
            apply_json_widths,
        ));
    }
    let plan = PhysicalPlan {
        root: root_op,
        output_width: select_ast.len(),
        scalar_subqueries: sub_scalars.into_iter().map(|(p, _)| p).collect(),
        in_subqueries: sub_ins.into_iter().map(|(p, _)| p).collect(),
        division_by_zero_is_error: cenv.context.division_by_zero_is_error,
    };
    Ok(Some((plan, out_schema, columns)))
}

type CompiledSelectPlan = (PhysicalPlan, Schema, Vec<Column>, u64);

fn derived_nesting_depth(query: &Query) -> usize {
    let SetExpr::Select(select) = query.body.as_ref() else {
        return 0;
    };
    let mut max_depth = 0;
    for twj in &select.from {
        if let TableFactor::Derived { subquery, .. } = &twj.relation {
            max_depth = max_depth.max(1 + derived_nesting_depth(subquery));
        }
        for join in &twj.joins {
            if let TableFactor::Derived { subquery, .. } = &join.relation {
                max_depth = max_depth.max(1 + derived_nesting_depth(subquery));
            }
        }
    }
    max_depth
}

fn compile_select_with_state(
    query: &Query,
    shared: &mut SharedCompile,
    view: &View<'_>,
    context: EvalContext<'_>,
    cancel: &AtomicBool,
) -> Result<Option<CompiledSelectPlan>> {
    if derived_nesting_depth(query) > 8 {
        return Err(crate::types::Error::resource(
            "more than 8 nested derived tables",
        ));
    }
    let mut sub_scalars: Vec<(PhysicalPlan, Kind)> = Vec::new();
    let mut sub_ins: Vec<(PhysicalPlan, Kind)> = Vec::new();
    let Some(mut parsed) = parse_select_inputs(
        query,
        shared,
        &mut sub_scalars,
        &mut sub_ins,
        view,
        context,
        cancel,
    )?
    else {
        return Ok(None);
    };
    if parsed.distinct
        && let Some(order_by) = &query.order_by
        && order_by.exprs.iter().any(|item| {
            !matches!(
                crate::aggregate::normalized(&item.expr),
                Expr::Value(Value::Null)
            ) && matches!(&item.expr, Expr::Value(value) if !matches!(value, Value::Number(..)))
        })
    {
        return Err(crate::types::Error::new(
            1149,
            "42000",
            "SQL syntax error: unsupported constant in ORDER BY",
        ));
    }
    if parsed.inputs.iter().any(|src| {
        src.schema
            .indexes
            .iter()
            .any(|idx| idx.algorithm == crate::types::IndexAlgorithm::Ivfflat)
    }) && (parsed.limit.is_some()
        || query.order_by.is_some()
        || matches!(
            query.body.as_ref(),
            SetExpr::Select(s) if s.selection.is_some()
        ))
    {
        return Ok(None);
    }
    let Some(mut clauses) = ({
        let mut scope = SubqueryScope {
            shared,
            view,
            context,
            cancel,
            scalars: sub_scalars,
            ins: sub_ins,
        };
        let clauses = bind_select_clauses(query, &parsed, &mut scope)?;
        sub_scalars = scope.scalars;
        sub_ins = scope.ins;
        clauses
    }) else {
        return Ok(None);
    };

    let scalar_kinds: Vec<Kind> = sub_scalars.iter().map(|(_, k)| k.clone()).collect();
    let in_kinds: Vec<Kind> = sub_ins.iter().map(|(_, k)| k.clone()).collect();
    let cenv = CompileEnv {
        context,
        scalar_kinds: &scalar_kinds,
        in_kinds: &in_kinds,
    };

    let mut top_slots = BTreeSet::new();
    for range in [
        clauses.select_range.clone(),
        clauses.group_range.clone(),
        clauses.order_range.clone(),
    ] {
        for expr in &clauses.all_exprs[range] {
            if !collect_slots(expr, &mut top_slots) {
                return Ok(None);
            }
        }
    }
    if let Some(hi) = clauses.having_index
        && !collect_slots(&clauses.all_exprs[hi], &mut top_slots)
    {
        return Ok(None);
    }
    if parsed.inputs.len() == 1 && crate::window::needed(query) {
        for slot in 0..parsed.inputs[0].schema.fields.len() {
            top_slots.insert(slot);
        }
    }

    if clauses.all_exprs[clauses.where_range.clone()]
        .iter()
        .any(crate::window::contains_in_current_query)
    {
        return Err(Error::unsupported("ROW_NUMBER in WHERE is not implemented"));
    }

    if parsed.inputs.is_empty() {
        let base_slots = HashMap::new();
        let mut root_op = PhysicalOp::OneRow;
        let where_exprs = &clauses.all_exprs[clauses.where_range.clone()];
        if let Some(combined) = combine_conjuncts(where_exprs.to_vec()) {
            let Some(pred) = compile_bound_predicate(&combined, &|_| None, &cenv) else {
                return Ok(None);
            };
            root_op = PhysicalOp::Filter(FilterOp {
                input: Box::new(root_op),
                predicate: pred,
            });
        }
        let Some((plan, schema, columns)) = build_output_pipeline(
            root_op,
            &base_slots,
            &clauses,
            &parsed.inputs,
            clauses.has_json_widths,
            parsed.distinct,
            !parsed.group_exprs.is_empty(),
            parsed.limit,
            parsed.offset,
            sub_scalars,
            sub_ins,
            &cenv,
        )?
        else {
            return Ok(None);
        };
        return Ok(Some((plan, schema, columns, 1)));
    }

    let (preds, step_residuals_by_table) = if parsed.has_left_join {
        let table_count = parsed.inputs.len();
        let mut leaf_predicates: Vec<Vec<Expr>> = vec![Vec::new(); table_count];
        let mut join_edges: Vec<JoinEdge> = Vec::new();
        let mut residuals: Vec<(u16, Expr, BTreeSet<usize>)> = Vec::new();
        let mut per_table_on: Vec<Vec<Expr>> = vec![Vec::new(); table_count];

        for (t, range) in clauses.on_ranges.iter().enumerate() {
            if t == 0 {
                continue;
            }
            let mut on_expanded = Vec::new();
            for e in &clauses.all_exprs[range.clone()] {
                on_expanded.extend(expand_where_conjunct(e, table_count, &clauses.global_info));
            }
            for expr in on_expanded {
                let mut slots = BTreeSet::new();
                if !collect_slots(&expr, &mut slots) {
                    return Ok(None);
                }
                let mut mask = 0u16;
                for &slot in &slots {
                    let Some(&(tbl, _, ref kind)) = clauses.global_info.get(slot) else {
                        return Ok(None);
                    };
                    if !supported_column_kind(kind) {
                        return Ok(None);
                    }
                    mask |= 1u16 << tbl;
                }
                if mask == (1u16 << t) {
                    // Predicates on the right-hand side of a LEFT JOIN push down safely.
                    leaf_predicates[t].push(expr);
                } else if let Expr::BinaryOp {
                    left,
                    op: BinaryOperator::Eq,
                    right,
                } = crate::bind::unparenthesized(&expr)
                    && let (Some(lg), Some(rg)) = (slot_index(left), slot_index(right))
                {
                    let (lt, lcol, lkind) = &clauses.global_info[lg];
                    let (rt, rcol, rkind) = &clauses.global_info[rg];
                    if ((*lt < t && *rt == t) || (*rt < t && *lt == t))
                        && KeyLayout::bind(&[(SlotId(0), lkind.clone(), SlotId(0), rkind.clone())])
                            .is_ok()
                    {
                        join_edges.push(JoinEdge {
                            left_table: *lt,
                            left_col: *lcol,
                            left_global: lg,
                            right_table: *rt,
                            right_col: *rcol,
                            right_global: rg,
                        });
                    } else {
                        per_table_on[t].push(expr);
                    }
                } else {
                    per_table_on[t].push(expr);
                }
            }
        }
        let first_nullable = parsed
            .inputs
            .iter()
            .position(|src| src.join_type == JoinType::Left)
            .unwrap_or(table_count);
        let mut where_expanded = Vec::new();
        for e in &clauses.all_exprs[clauses.where_range.clone()] {
            where_expanded.extend(expand_where_conjunct(e, table_count, &clauses.global_info));
        }
        for expr in where_expanded {
            if matches!(
                crate::bind::unparenthesized(&expr),
                Expr::Value(Value::Boolean(true))
            ) {
                continue;
            }
            let mut slots = BTreeSet::new();
            if !collect_slots(&expr, &mut slots) {
                return Ok(None);
            }
            let Some((mask, has_synthetic)) = predicate_slot_mask(
                &slots,
                table_count,
                &clauses.global_info,
                &clauses.corr_joins,
            ) else {
                return Ok(None);
            };
            if !has_synthetic
                && mask.count_ones() == 1
                && (mask.trailing_zeros() as usize) < first_nullable
            {
                leaf_predicates[mask.trailing_zeros() as usize].push(expr);
            } else {
                residuals.push((mask.max(1), expr, slots));
            }
        }
        (
            PredicatePlan {
                leaf_predicates,
                join_edges,
                residuals,
            },
            Some(per_table_on),
        )
    } else {
        let mut all_preds: Vec<Expr> = clauses.all_exprs[clauses.where_range.clone()].to_vec();
        for range in &clauses.on_ranges {
            all_preds.extend(clauses.all_exprs[range.clone()].iter().cloned());
        }
        let Some(preds) = classify_inner_predicates(
            &all_preds,
            parsed.inputs.len(),
            &clauses.global_info,
            &clauses.corr_joins,
        ) else {
            return Ok(None);
        };
        (preds, None)
    };

    let Some(join_plan) = plan_join_order(&parsed, &preds) else {
        return Ok(None);
    };

    let mut all_needed = top_slots.clone();
    let mut join_key_globals = BTreeSet::new();
    for edge in &preds.join_edges {
        all_needed.insert(edge.left_global);
        all_needed.insert(edge.right_global);
        join_key_globals.insert(edge.left_global);
        join_key_globals.insert(edge.right_global);
    }
    for corr in &clauses.corr_joins {
        all_needed.extend(corr.req_outer_globals.iter().copied());
        for edge in &corr.corr_edges {
            join_key_globals.insert(edge.outer_global);
        }
    }
    for (_, _, slots) in &preds.residuals {
        all_needed.extend(slots.iter().copied());
    }
    if let Some(per_table) = &step_residuals_by_table {
        for list in per_table {
            for e in list {
                collect_slots(e, &mut all_needed);
            }
        }
    }
    if all_needed
        .iter()
        .any(|&slot| !supported_column_kind(&clauses.global_info[slot].2))
    {
        return Ok(None);
    }

    let mut leaf_nodes: Vec<Option<LeafNode>> = Vec::with_capacity(parsed.inputs.len());
    for t in 0..parsed.inputs.len() {
        let filtered_rows = (join_plan.est_rows[t] as f64 * join_plan.selectivities[t]).max(1.0);
        let scan_id = shared.alloc_scan_id();
        let Some(leaf) = build_leaf_node(
            &mut parsed,
            &clauses,
            &preds.leaf_predicates[t],
            &all_needed,
            &join_key_globals,
            t,
            scan_id,
            filtered_rows,
            &cenv,
        )?
        else {
            return Ok(None);
        };
        leaf_nodes.push(Some(leaf));
    }

    let corr_joins = std::mem::take(&mut clauses.corr_joins);
    let Some((current_op, current_globals)) = assemble_join_pipeline(
        &parsed.inputs,
        &join_plan.est_rows,
        &join_plan.order,
        &mut leaf_nodes,
        &preds.join_edges,
        &preds.residuals,
        step_residuals_by_table.as_deref(),
        &top_slots,
        &clauses.global_info,
        corr_joins,
        view,
        &cenv,
    )?
    else {
        return Ok(None);
    };
    let est_rows = parsed
        .limit
        .map_or(
            join_plan.est_rows.iter().copied().max().unwrap_or(1024),
            |l| l as u64,
        )
        .max(1);
    let base_slots = slot_lookup_map(&current_globals, &clauses.global_info);
    Ok(build_output_pipeline(
        current_op,
        &base_slots,
        &clauses,
        &parsed.inputs,
        clauses.has_json_widths,
        parsed.distinct,
        !parsed.group_exprs.is_empty(),
        parsed.limit,
        parsed.offset,
        sub_scalars,
        sub_ins,
        &cenv,
    )?
    .map(|(plan, schema, columns)| (plan, schema, columns, est_rows)))
}

pub(super) fn compile_select(
    query: &Query,
    view: &View<'_>,
    context: EvalContext<'_>,
    cancel: &AtomicBool,
) -> Result<Option<(PhysicalPlan, Schema, Vec<Column>)>> {
    let mut shared = SharedCompile {
        derived_counts: Vec::new(),
        spools: Vec::new(),
        next_scan_id: 0,
        force_rows_hint: false,
    };
    shared.count_in_query(query);
    Ok(
        compile_select_with_state(query, &mut shared, view, context, cancel)?
            .map(|(plan, schema, columns, _)| (plan, schema, columns)),
    )
}

#[cfg(test)]
mod tests {
    use crate::engine::Engine;
    use crate::execute::route::{LAST_ROUTE, Mode, TEST_MODE};
    use crate::types::Cell;

    fn exec(session: &mut crate::engine::Session, sql: &str) -> crate::types::Reply {
        session
            .execute(sql, &[], false)
            .unwrap_or_else(|err| panic!("{sql}: {} ({})", err.message, err.code))
    }

    fn assert_parity(session: &mut crate::engine::Session, sql: &str, expect_vector: bool) {
        TEST_MODE.set(Some(Mode::Legacy));
        LAST_ROUTE.set(None);
        let legacy = exec(session, sql);

        TEST_MODE.set(Some(Mode::Auto));
        LAST_ROUTE.set(None);
        let auto = exec(session, sql);
        assert_eq!(
            auto.columns
                .iter()
                .map(|c| (&c.name, &c.kind))
                .collect::<Vec<_>>(),
            legacy
                .columns
                .iter()
                .map(|c| (&c.name, &c.kind))
                .collect::<Vec<_>>(),
            "column metadata mismatch for: {sql}"
        );
        assert_eq!(auto.rows, legacy.rows, "row mismatch for: {sql}");
        if expect_vector {
            assert_eq!(
                LAST_ROUTE.get(),
                Some(Mode::Vector),
                "expected vector route for: {sql}"
            );
        } else {
            assert_ne!(
                LAST_ROUTE.get(),
                Some(Mode::Vector),
                "expected legacy fallback for: {sql}"
            );
        }
        TEST_MODE.set(None);
    }

    #[test]
    fn w4_p2_general_physical_plan_multi_join_agg_sort_matches_legacy() {
        struct ParentBudgetGuard;
        impl Drop for ParentBudgetGuard {
            fn drop(&mut self) {
                super::super::route::TEST_PARENT_BUDGET.with(|slot| *slot.borrow_mut() = None);
            }
        }
        let parent_budget = crate::batch::lease::Budget::new(128 * 1024 * 1024);
        super::super::route::TEST_PARENT_BUDGET
            .with(|slot| *slot.borrow_mut() = Some(parent_budget.clone()));
        let _budget_guard = ParentBudgetGuard;

        let path = std::env::temp_dir().join(format!(
            "mors-w4-p2-general-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        let _ = std::fs::remove_dir_all(&path);
        let engine = Engine::open(&path).unwrap();
        engine.stop_column_maintenance_for_test();
        let mut session = engine.session();

        for stmt in [
            "CREATE TABLE grp (id INT PRIMARY KEY, label VARCHAR(24), tag VARCHAR(24))",
            "CREATE TABLE mid (id INT PRIMARY KEY, grp_id INT, code BIGINT)",
            "CREATE TABLE leaf (k1 INT, k2 INT, mid_id INT, price DECIMAL(10,2), disc DECIMAL(4,2), dt DATE, flag VARCHAR(4), qty INT, PRIMARY KEY(k1, k2))",
            "INSERT INTO grp VALUES (1,'alpha','warm-red'),(2,'beta','cool-blue'),(3,NULL,'warm-gold')",
            "INSERT INTO mid VALUES (10,1,100),(20,2,200),(30,1,300),(40,3,400),(50,NULL,500)",
            "INSERT INTO leaf VALUES \
             (1,1,10,10.00,0.10,'2024-03-01','A',2),\
             (1,2,10,20.00,0.00,'2024-07-15','A',3),\
             (2,1,20,30.00,0.20,'2025-01-10','B',5),\
             (2,2,30,15.50,0.10,'2025-05-01','A',NULL),\
             (3,1,40,NULL,0.05,'2024-11-20','C',4),\
             (3,2,NULL,99.00,0.00,'2024-01-01','A',1)",
        ] {
            exec(&mut session, stmt);
        }
        // Seal into cold blocks, then apply hot overlay rows to exercise mixed cold+hot scan.
        {
            use crate::kv::ReadableDatabase;
            use crate::storage::{
                View,
                column_layout::{SealBudget, try_auto_seal_table},
                column_mvcc::CommitOutcome,
            };
            let db = engine.test_db();
            for table_name in ["default.leaf", "default.mid"] {
                let snapshot = db.begin_read().unwrap();
                let view = View::Read(&snapshot, 0, None);
                let access = view.column_access();
                let schema = view.schema(table_name).unwrap();
                drop(access);
                drop(snapshot);
                assert!(matches!(
                    try_auto_seal_table(
                        db,
                        0,
                        schema.id.unwrap(),
                        &schema.primary,
                        1,
                        16 * 1024 * 1024,
                        SealBudget {
                            max_rows: 1,
                            max_bytes: 16 * 1024 * 1024,
                            max_blocks: 128,
                        },
                    )
                    .unwrap(),
                    Some(CommitOutcome::Committed(_))
                ));
            }
        }
        exec(
            &mut session,
            "INSERT INTO leaf VALUES (4,1,30,40.00,0.25,'2024-08-08','B',6)",
        );
        exec(
            &mut session,
            "UPDATE leaf SET qty = 7 WHERE k1 = 1 AND k2 = 1",
        );

        // 1. Multi-table INNER JOIN + DP join order + column pruning + LIKE + arithmetic + GROUP BY + ORDER BY + LIMIT
        assert_parity(
            &mut session,
            "SELECT g.label, EXTRACT(YEAR FROM l.dt) AS yr, COUNT(*) AS cnt, COUNT(l.price) AS pcnt, \
             SUM(l.price * (1 - l.disc)) AS net, MIN(l.qty) AS mn, MAX(l.qty) AS mx \
             FROM leaf l \
             INNER JOIN mid m ON l.mid_id = m.id \
             INNER JOIN grp g ON m.grp_id = g.id \
             WHERE g.tag LIKE '%warm%' AND l.dt >= DATE '2024-01-01' \
             GROUP BY g.label, yr \
             ORDER BY yr DESC, g.label ASC LIMIT 10",
            true,
        );

        // 2. Comma join syntax + post-join DECIMAL residual + ordinal ORDER BY + OFFSET/LIMIT
        assert_parity(
            &mut session,
            "SELECT g.id, SUM(l.qty) AS total_qty, SUM(l.price + l.disc) AS sum_pd \
             FROM grp g, mid m, leaf l \
             WHERE g.id = m.grp_id AND m.id = l.mid_id AND m.code > 100 AND (l.price + l.disc) > 10.00 \
             GROUP BY g.id \
             ORDER BY 2 DESC, 1 ASC LIMIT 1 OFFSET 1",
            true,
        );

        // 3. Ungrouped aggregates on multi-table join returning empty set (COUNT(*)=0, others NULL)
        assert_parity(
            &mut session,
            "SELECT COUNT(*), COUNT(l.price), SUM(l.price), MIN(l.dt), MAX(l.flag) \
             FROM leaf l INNER JOIN mid m ON l.mid_id = m.id \
             WHERE m.code > 99999",
            true,
        );

        // 4. Grouped aggregates returning empty set (0 rows)
        assert_parity(
            &mut session,
            "SELECT l.flag, COUNT(*) FROM leaf l WHERE l.k1 < 0 GROUP BY l.flag",
            true,
        );

        // 5. Single-table GROUP BY with NULL group keys and multi-column aggregates
        assert_parity(
            &mut session,
            "SELECT flag, COUNT(*), COUNT(price), SUM(price * (1 - disc)), MIN(dt), MAX(qty) \
             FROM leaf GROUP BY flag ORDER BY flag ASC",
            true,
        );

        // 6. Single-table scan + filter + projection + ORDER BY + LIMIT without aggregates
        assert_parity(
            &mut session,
            "SELECT k1, k2, price - disc AS adj, dt FROM leaf WHERE price IS NOT NULL ORDER BY adj DESC, k1 ASC, k2 ASC LIMIT 4 OFFSET 1",
            true,
        );

        // 7. S2B shapes (LEFT JOIN, DISTINCT) now run on Vector; unsupported shapes fall back cleanly
        assert_parity(
            &mut session,
            "SELECT l.k1, m.code FROM leaf l LEFT JOIN mid m ON l.mid_id = m.id ORDER BY l.k1, l.k2",
            true,
        );
        assert_parity(
            &mut session,
            "SELECT DISTINCT flag FROM leaf ORDER BY flag",
            true,
        );
        assert_parity(
            &mut session,
            "SELECT l.k1, m.code FROM leaf l RIGHT JOIN mid m ON l.mid_id = m.id ORDER BY l.k1, m.code",
            false,
        );

        // 8. Composite integer equi-join + NULL join keys excluded
        exec(
            &mut session,
            "CREATE TABLE comp (a INT, b INT, note VARCHAR(16))",
        );
        exec(
            &mut session,
            "INSERT INTO comp VALUES (1,1,'hit1'),(1,2,'hit2'),(4,1,'hit4'),(NULL,1,'null')",
        );
        assert_parity(
            &mut session,
            "SELECT c.note, l.qty FROM comp c INNER JOIN leaf l ON c.a = l.k1 AND c.b = l.k2 ORDER BY c.note",
            true,
        );
        assert_eq!(
            exec(
                &mut session,
                "SELECT c.note FROM comp c INNER JOIN leaf l ON c.a = l.k1 AND c.b = l.k2 ORDER BY c.note"
            )
            .rows,
            vec![
                vec![Cell::Text("hit1".into())],
                vec![Cell::Text("hit2".into())],
                vec![Cell::Text("hit4".into())],
            ]
        );

        assert_eq!(parent_budget.used(), 0);
        drop(_budget_guard);
        drop(session);
        drop(engine);
        let _ = std::fs::remove_dir_all(&path);
    }

    #[test]
    fn s2b_operators_expressions_left_join_cte_subquery_parity() {
        struct CleanupGuard;
        impl Drop for CleanupGuard {
            fn drop(&mut self) {
                TEST_MODE.set(None);
                super::super::spill::TEST_FORCE_JOIN_SPILL_BYTES.set(None);
                super::super::spill::TEST_FORCE_AGG_SPILL_BYTES.set(None);
                super::super::spill::TEST_FORCE_SORT_SPILL_BYTES.set(None);
                super::super::route::TEST_PARENT_BUDGET.with(|slot| *slot.borrow_mut() = None);
            }
        }
        let parent_budget = crate::batch::lease::Budget::new(128 * 1024 * 1024);
        super::super::route::TEST_PARENT_BUDGET
            .with(|slot| *slot.borrow_mut() = Some(parent_budget.clone()));
        let _guard = CleanupGuard;

        let path = std::env::temp_dir().join(format!(
            "mors-s2b-compile-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = std::fs::remove_dir_all(&path);
        let engine = Engine::open(&path).unwrap();
        engine.stop_column_maintenance_for_test();
        let mut session = engine.session();

        for stmt in [
            "CREATE TABLE orders_t (oid INT, cust_id INT, tag VARCHAR(32), dt DATE, amt DECIMAL(12,2), ship VARCHAR(16))",
            "CREATE TABLE cust_t (cid INT, code VARCHAR(32), dt DATE, credit DECIMAL(12,2), seg VARCHAR(16))",
            "INSERT INTO cust_t VALUES \
                (1,'C01','1995-03-10',100.50,'GOLD'), \
                (2,'C02','1995-03-20',200.00,'SILVER'), \
                (3,'C03','1995-04-01',50.25,'BRONZE'), \
                (4,'C04','1995-05-01',NULL,'NONE')",
            "INSERT INTO orders_t VALUES \
                (10,1,'alpha-ship','1995-03-10',40.00,'AIR'), \
                (11,1,'alpha-rail','1995-03-11',60.50,'RAIL'), \
                (12,2,'beta-air','1995-03-20',125.00,'GOLD'), \
                (13,2,'beta-sea','1995-03-21',75.00,'SEA'), \
                (14,9,'orphan','1995-04-01',10.00,'MAIL'), \
                (15,NULL,'null-cust','1995-04-02',20.00,'AIR')",
        ] {
            exec(&mut session, stmt);
        }

        // Piece-by-piece + combined: AVG, COUNT(DISTINCT), CASE, SUBSTRING/SUBSTR, division, DATE +- INTERVAL, HAVING, ORDER BY
        assert_parity(
            &mut session,
            "SELECT AVG(amt), COUNT(DISTINCT ship) FROM orders_t",
            true,
        );
        assert_parity(
            &mut session,
            "SELECT SUM(CASE WHEN ship = 'AIR' THEN amt ELSE 0 END) FROM orders_t",
            true,
        );
        assert_parity(
            &mut session,
            "SELECT SUM(amt) / SUM(amt) FROM orders_t",
            true,
        );
        assert_parity(
            &mut session,
            "SELECT oid FROM orders_t WHERE dt >= DATE '1995-03-15' - INTERVAL '10' DAY ORDER BY oid",
            true,
        );
        assert_parity(
            &mut session,
            "SELECT oid FROM orders_t WHERE ((ship IN ('AIR', 'RAIL') AND amt BETWEEN 30.00 AND 150.00) OR (NOT (ship = 'MAIL') AND SUBSTRING(tag, 1, 4) = 'beta')) ORDER BY oid",
            true,
        );
        assert_parity(
            &mut session,
            "SELECT o.cust_id, AVG(o.amt) AS avg_amt, COUNT(DISTINCT o.ship) AS ship_cnt, \
                    SUM(CASE WHEN o.ship = 'AIR' THEN o.amt ELSE 0 END) / SUM(o.amt) AS air_share \
             FROM orders_t o \
             WHERE o.cust_id IS NOT NULL \
               AND o.dt >= DATE '1995-03-15' - INTERVAL '10' DAY \
               AND ((o.ship IN ('AIR', 'RAIL') AND o.amt BETWEEN 30.00 AND 150.00) \
                    OR (NOT (o.ship = 'MAIL') AND SUBSTRING(o.tag, 1, 4) = 'beta')) \
             GROUP BY o.cust_id \
             HAVING COUNT(DISTINCT o.ship) >= 1 \
             ORDER BY AVG(o.amt) DESC, o.cust_id ASC",
            true,
        );
        assert_parity(
            &mut session,
            "SELECT o.oid FROM orders_t o ORDER BY SUBSTR(o.tag, 2, 4) ASC, o.oid DESC",
            true,
        );

        // Division by zero in SELECT matches Legacy NULL semantics on Vector
        assert_parity(
            &mut session,
            "SELECT amt / 0 FROM orders_t WHERE oid = 10",
            true,
        );

        // Unordered LIMIT/OFFSET + DISTINCT
        TEST_MODE.set(Some(Mode::Auto));
        LAST_ROUTE.set(None);
        let limited = exec(&mut session, "SELECT oid FROM orders_t LIMIT 3 OFFSET 1");
        assert_eq!(LAST_ROUTE.get(), Some(Mode::Vector));
        assert_eq!(limited.rows.len(), 3);
        TEST_MODE.set(None);

        assert_parity(
            &mut session,
            "SELECT DISTINCT ship FROM orders_t WHERE ship IS NOT NULL ORDER BY ship",
            true,
        );

        // LEFT JOIN (in-memory & forced spill) + ON residual + ON right-side pushdown
        let left_queries = [
            "SELECT c.cid, o.oid, o.amt FROM cust_t c LEFT JOIN orders_t o ON c.cid = o.cust_id AND o.amt > 50 ORDER BY c.cid, o.oid",
            "SELECT c.cid, COUNT(o.oid) AS oc FROM cust_t c LEFT JOIN orders_t o ON c.cid = o.cust_id AND o.ship <> 'MAIL' GROUP BY c.cid ORDER BY c.cid",
            // Text, Date, and Decimal equi-joins
            "SELECT o.oid, c.seg FROM orders_t o INNER JOIN cust_t c ON o.dt = c.dt ORDER BY o.oid, c.cid",
            "SELECT o.oid, c.code FROM orders_t o INNER JOIN cust_t c ON o.amt = c.credit ORDER BY o.oid",
            "SELECT o.oid, c.code FROM orders_t o INNER JOIN cust_t c ON o.ship = c.seg ORDER BY o.oid, c.cid",
            // Derived table with column rename list + multi-ref CTE via SpoolNode
            "SELECT s.k, s.total_amt FROM (SELECT cust_id, SUM(amt) FROM orders_t WHERE cust_id IS NOT NULL GROUP BY cust_id) AS s(k, total_amt) ORDER BY s.k",
            "WITH sums AS (SELECT cust_id AS cid, SUM(amt) AS tot FROM orders_t WHERE cust_id IS NOT NULL GROUP BY cust_id) \
             SELECT c.cid, a.tot, b.tot FROM cust_t c LEFT JOIN sums a ON c.cid = a.cid LEFT JOIN sums b ON c.cid = b.cid AND b.tot > 100 ORDER BY c.cid",
            // Uncorrelated scalar subquery (1 row and empty -> NULL) + IN/NOT IN subquery
            "SELECT oid, amt FROM orders_t WHERE amt > (SELECT AVG(amt) FROM orders_t) ORDER BY oid",
            "SELECT oid, (SELECT MAX(credit) FROM cust_t WHERE cid < 0) AS empty_max FROM orders_t ORDER BY oid",
            "SELECT cid FROM cust_t WHERE cid IN (SELECT cust_id FROM orders_t WHERE ship = 'AIR') ORDER BY cid",
            "SELECT cid FROM cust_t WHERE cid NOT IN (SELECT cust_id FROM orders_t WHERE cust_id IS NOT NULL AND ship = 'RAIL') ORDER BY cid",
            "SELECT oid FROM orders_t WHERE oid IN (SELECT cid FROM cust_t WHERE cid < 0)",
        ];
        for sql in left_queries {
            assert_parity(&mut session, sql, true);
        }

        // Forced spill on LEFT JOIN + Spool + Agg + Sort (verify SpoolNode materializes once)
        super::super::spill::TEST_FORCE_JOIN_SPILL_BYTES.set(Some(64));
        super::super::spill::TEST_FORCE_AGG_SPILL_BYTES.set(Some(64));
        super::super::spill::TEST_FORCE_SORT_SPILL_BYTES.set(Some(64));
        super::super::physical::TEST_SPOOL_MATERIALIZATIONS.set(0);
        assert_parity(
            &mut session,
            "WITH cte AS (SELECT cust_id AS cid, COUNT(*) AS cnt, SUM(amt) AS tot FROM orders_t GROUP BY cust_id) \
             SELECT c.cid, a.cnt, b.tot FROM cust_t c LEFT JOIN cte a ON c.cid = a.cid LEFT JOIN cte b ON c.cid = b.cid ORDER BY c.cid",
            true,
        );
        assert_eq!(super::super::physical::TEST_SPOOL_MATERIALIZATIONS.get(), 1);
        super::super::spill::TEST_FORCE_JOIN_SPILL_BYTES.set(None);
        super::super::spill::TEST_FORCE_AGG_SPILL_BYTES.set(None);
        super::super::spill::TEST_FORCE_SORT_SPILL_BYTES.set(None);

        // NOT IN (SELECT col WITH NULL) must return 0 rows per SQL-3VL
        assert_parity(
            &mut session,
            "SELECT cid FROM cust_t WHERE cid NOT IN (SELECT cust_id FROM orders_t)",
            true,
        );

        // Multi-row scalar subquery must return identical 20101 cardinality error in both modes
        let mut codes = Vec::new();
        for mode in [Mode::Legacy, Mode::Vector] {
            TEST_MODE.set(Some(mode));
            let err = session
                .execute(
                    "SELECT oid FROM orders_t WHERE amt = (SELECT credit FROM cust_t)",
                    &[],
                    false,
                )
                .unwrap_err();
            codes.push(err.code);
        }
        assert_eq!(codes, vec![20101, 20101]);
        TEST_MODE.set(None);

        assert_eq!(parent_budget.used(), 0);
        drop(_guard);
        drop(session);
        drop(engine);
        let _ = std::fs::remove_dir_all(&path);
    }

    #[test]
    fn s2c_correlated_subquery_semi_anti_agg_parity() {
        struct CleanupGuard;
        impl Drop for CleanupGuard {
            fn drop(&mut self) {
                TEST_MODE.set(None);
                super::super::spill::TEST_FORCE_JOIN_SPILL_BYTES.set(None);
                super::super::spill::TEST_FORCE_AGG_SPILL_BYTES.set(None);
                super::super::spill::TEST_FORCE_SORT_SPILL_BYTES.set(None);
                super::super::route::TEST_PARENT_BUDGET.with(|slot| *slot.borrow_mut() = None);
            }
        }
        let parent_budget = crate::batch::lease::Budget::new(128 * 1024 * 1024);
        super::super::route::TEST_PARENT_BUDGET
            .with(|slot| *slot.borrow_mut() = Some(parent_budget.clone()));
        let _guard = CleanupGuard;

        let path = std::env::temp_dir().join(format!(
            "mors-s2c-compile-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = std::fs::remove_dir_all(&path);
        let engine = Engine::open(&path).unwrap();
        engine.stop_column_maintenance_for_test();
        let mut session = engine.session();

        for stmt in [
            "CREATE TABLE c_cust (c_custkey INT, c_name VARCHAR(32), c_acctbal DECIMAL(12,2), c_phone VARCHAR(16))",
            "CREATE TABLE c_orders (o_orderkey INT, o_custkey INT, o_status VARCHAR(8))",
            "CREATE TABLE c_line (l_orderkey INT, l_partkey INT, l_suppkey INT, l_qty DECIMAL(12,2), l_commit DATE, l_receipt DATE)",
            "CREATE TABLE c_part (p_partkey INT, p_brand VARCHAR(16))",
            "CREATE TABLE c_ps (ps_partkey INT, ps_suppkey INT, ps_cost DECIMAL(12,2), ps_avail INT)",
            "INSERT INTO c_cust VALUES \
                (1,'A',100.00,'24-111'),(2,'B',200.00,'33-222'),(3,'C',50.00,'24-333'),(4,'D',300.00,'99-444'),(NULL,'N',10.00,'24-000')",
            "INSERT INTO c_orders VALUES \
                (10,1,'F'),(11,1,'O'),(12,3,'F'),(13,NULL,'F'),(14,2,'F')",
            "INSERT INTO c_line VALUES \
                (10,100,1,10.00,'1995-01-01','1995-01-05'),\
                (10,100,2,20.00,'1995-01-05','1995-01-02'),\
                (10,100,2,30.00,'1995-01-01','1995-01-10'),\
                (11,101,1,40.00,'1995-01-01','1995-01-05'),\
                (12,100,3,5.00,'1995-01-10','1995-01-05'),\
                (14,101,1,50.00,'1995-01-01','1995-01-03'),\
                (14,101,3,60.00,'1995-01-05','1995-01-02'),\
                (NULL,100,1,99.00,'1995-01-01','1995-01-05')",
            "INSERT INTO c_part VALUES (100,'B1'),(101,'B1'),(102,'B2'),(NULL,'B1')",
            "INSERT INTO c_ps VALUES (100,1,10.00,10),(100,2,25.00,20),(100,3,10.00,5),(101,1,15.00,50),(102,1,5.00,10)",
        ] {
            exec(&mut session, stmt);
        }

        let vector_queries = [
            // Correlated EXISTS & NOT EXISTS (including NULL keys and duplicate build keys)
            "SELECT o.o_orderkey FROM c_orders o WHERE EXISTS (SELECT * FROM c_line l WHERE l.l_orderkey = o.o_orderkey AND l.l_commit < l.l_receipt) ORDER BY o.o_orderkey",
            "SELECT c.c_name FROM c_cust c WHERE NOT EXISTS (SELECT * FROM c_orders o WHERE o.o_custkey = c.c_custkey) ORDER BY c.c_name",
            // Q21-style Semi + Anti with <> residual and same-table correlation alias
            "SELECT l1.l_orderkey, l1.l_suppkey FROM c_line l1 \
             WHERE EXISTS (SELECT * FROM c_line l2 WHERE l2.l_orderkey = l1.l_orderkey AND l2.l_suppkey <> l1.l_suppkey) \
               AND NOT EXISTS (SELECT * FROM c_line l3 WHERE l3.l_orderkey = l1.l_orderkey AND l3.l_suppkey <> l1.l_suppkey AND l3.l_receipt > l3.l_commit) \
             ORDER BY l1.l_orderkey, l1.l_suppkey",
            // Q17-style correlated AVG with multiplier and same-name table shadowing (unqualified l_partkey)
            "SELECT p.p_partkey, SUM(l.l_qty) FROM c_part p, c_line l \
             WHERE p.p_partkey = l.l_partkey AND p.p_brand = 'B1' \
               AND l.l_qty < (SELECT 0.5 * AVG(l_qty) FROM c_line WHERE l_partkey = p.p_partkey) \
             GROUP BY p.p_partkey ORDER BY p.p_partkey",
            // Q2-style MIN over multi-table join
            "SELECT p.p_partkey, ps.ps_suppkey, ps.ps_cost FROM c_part p, c_ps ps \
             WHERE p.p_partkey = ps.ps_partkey \
               AND ps.ps_cost = (SELECT MIN(ps_cost) FROM c_ps WHERE ps_partkey = p.p_partkey) \
             ORDER BY p.p_partkey, ps.ps_suppkey",
            // Q20-style multi-key correlated SUM nested inside IN subquery
            "SELECT ps.ps_partkey, ps.ps_suppkey FROM c_ps ps \
             WHERE ps.ps_partkey IN (SELECT p_partkey FROM c_part WHERE p_brand = 'B1') \
               AND ps.ps_avail > (SELECT 0.5 * SUM(l_qty) FROM c_line WHERE l_partkey = ps_partkey AND l_suppkey = ps_suppkey) \
             ORDER BY ps.ps_partkey, ps.ps_suppkey",
            // Q22-style derived table with uncorrelated AVG + correlated NOT EXISTS
            "SELECT cs.code, COUNT(*) AS cnt FROM ( \
                SELECT SUBSTRING(c_phone FROM 1 FOR 2) AS code, c_acctbal \
                FROM c_cust \
                WHERE c_acctbal > (SELECT AVG(c_acctbal) FROM c_cust WHERE c_acctbal > 0) \
                  AND NOT EXISTS (SELECT * FROM c_orders WHERE o_custkey = c_custkey) \
             ) AS cs GROUP BY cs.code ORDER BY cs.code",
            // Unmatched NULL & empty build check for Anti
            "SELECT c.c_name FROM c_cust c WHERE NOT EXISTS (SELECT * FROM c_orders o WHERE o.o_custkey = c.c_custkey AND o.o_status = 'Z') ORDER BY c.c_name",
        ];

        for sql in &vector_queries {
            assert_parity(&mut session, sql, true);
        }

        // Verify spill path works for Semi/Anti (with & without residual) and ScalarAgg
        super::super::spill::TEST_FORCE_JOIN_SPILL_BYTES.set(Some(64));
        super::super::spill::TEST_FORCE_AGG_SPILL_BYTES.set(Some(64));
        for sql in &vector_queries {
            assert_parity(&mut session, sql, true);
        }
        super::super::spill::TEST_FORCE_JOIN_SPILL_BYTES.set(None);
        super::super::spill::TEST_FORCE_AGG_SPILL_BYTES.set(None);

        // COUNT(*) correlated subquery must fall back safely (not hit COUNT bug)
        assert_parity(
            &mut session,
            "SELECT c.c_custkey FROM c_cust c WHERE 0 = (SELECT COUNT(*) FROM c_orders o WHERE o.o_custkey = c.c_custkey) ORDER BY c.c_custkey",
            false,
        );

        assert_eq!(parent_budget.used(), 0);
        drop(_guard);
        drop(session);
        drop(engine);
        let _ = std::fs::remove_dir_all(&path);
    }

    #[test]
    fn phase_a_cut2_single_table_aggregates_distinct_window_and_dual_parity() {
        struct ParentBudgetGuard;
        impl Drop for ParentBudgetGuard {
            fn drop(&mut self) {
                super::super::route::TEST_PARENT_BUDGET.with(|slot| *slot.borrow_mut() = None);
            }
        }
        let parent_budget = crate::batch::lease::Budget::new(128 * 1024 * 1024);
        super::super::route::TEST_PARENT_BUDGET
            .with(|slot| *slot.borrow_mut() = Some(parent_budget.clone()));
        let _guard = ParentBudgetGuard;

        let path = std::env::temp_dir().join(format!(
            "mors-p2-single-table-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let engine = Engine::open(&path).unwrap();
        engine.stop_column_maintenance_for_test();
        let mut session = engine.session();

        for stmt in [
            "CREATE TABLE p2_t (id INT PRIMARY KEY, grp VARCHAR(16), v INT, f DOUBLE, d DECIMAL(10, 2), b VARBINARY(8), s VARCHAR(32))",
            "CREATE TABLE p2_empty (id INT PRIMARY KEY, grp VARCHAR(16), v INT)",
            "INSERT INTO p2_t VALUES \
                (1, 'a', 10, 1.5, 10.25, X'0f', 'x'), \
                (2, 'a', 20, 2.5, 20.50, X'03', 'y'), \
                (3, 'a', 20, 2.5, 20.50, X'07', 'x'), \
                (4, 'b', 5, 0.0, 5.00, X'0a', 'z'), \
                (5, 'b', NULL, -0.0, NULL, NULL, NULL), \
                (6, NULL, 100, 3.5, 100.00, X'01', 'w')",
        ] {
            exec(&mut session, stmt);
        }

        let vector_queries = [
            // Full aggregates: MEDIAN, BIT_AND/OR/XOR, STDDEV*/VAR*, ANY_VALUE, GROUP_CONCAT
            "SELECT grp, MEDIAN(v), MEDIAN(DISTINCT v), MEDIAN(d) FROM p2_t GROUP BY grp ORDER BY grp",
            "SELECT BIT_AND(v), BIT_OR(v), BIT_XOR(v), BIT_AND(b), BIT_OR(b), BIT_XOR(b) FROM p2_t",
            "SELECT grp, STDDEV(v), STDDEV_POP(v), STDDEV_SAMP(v), VAR_POP(v), VAR_SAMP(v), VARIANCE(v) FROM p2_t GROUP BY grp ORDER BY grp",
            "SELECT STDDEV(DISTINCT v), VAR_SAMP(DISTINCT d) FROM p2_t",
            "SELECT grp, ANY_VALUE(s), GROUP_CONCAT(s SEPARATOR '|') FROM p2_t GROUP BY grp ORDER BY grp",
            "SELECT grp, GROUP_CONCAT(DISTINCT s SEPARATOR ';'), GROUP_CONCAT(id, s) FROM p2_t GROUP BY grp ORDER BY grp",
            // DISTINCT aggregates
            "SELECT grp, SUM(DISTINCT v), AVG(DISTINCT v), SUM(DISTINCT d), AVG(DISTINCT d), MIN(DISTINCT v), MAX(DISTINCT v) FROM p2_t GROUP BY grp ORDER BY grp",
            // Empty set aggregates
            "SELECT COUNT(*), SUM(v), MEDIAN(v), STDDEV(v), BIT_AND(v), GROUP_CONCAT(grp) FROM p2_empty",
            // SELECT DISTINCT (including Float and ORDER BY)
            "SELECT DISTINCT grp, s FROM p2_t ORDER BY grp, s",
            "SELECT DISTINCT f FROM p2_t ORDER BY f",
            // Complex HAVING & post-agg expressions
            "SELECT grp, SUM(v) + COUNT(v) AS total, COALESCE(SUM(v), 0) FROM p2_t GROUP BY grp HAVING SUM(v) + COUNT(v) > 10 ORDER BY total DESC",
            // Window functions (ROW_NUMBER, COUNT, SUM, MIN, MAX, FIRST_VALUE)
            "SELECT id, grp, v, \
                ROW_NUMBER() OVER (PARTITION BY grp ORDER BY v, id) AS rn, \
                COUNT(*) OVER (PARTITION BY grp) AS cnt, \
                SUM(v) OVER (PARTITION BY grp ORDER BY id) AS run_sum, \
                MIN(v) OVER (PARTITION BY grp) AS min_v, \
                MAX(v) OVER (PARTITION BY grp) AS max_v, \
                FIRST_VALUE(v) OVER (PARTITION BY grp ORDER BY id) AS fv \
             FROM p2_t ORDER BY id",
            "SELECT id, ROW_NUMBER() OVER (ORDER BY v) FROM p2_empty ORDER BY id",
            // No FROM / DUAL / SLEEP / ORDER BY alias & ordinal / LIMIT / OFFSET
            "SELECT 1 + 2 AS c, SLEEP(0.001)",
            "SELECT 42 FROM DUAL",
            "SELECT id, v + 1 AS v1 FROM p2_t ORDER BY 2 DESC, id ASC LIMIT 3 OFFSET 1",
            "SELECT id, v FROM p2_t WHERE v IS NOT NULL ORDER BY v DESC, id LIMIT 2 OFFSET 1",
        ];

        for sql in &vector_queries {
            assert_parity(&mut session, sql, true);
        }

        // Aggregate + Window combined (supported in vector executor)
        TEST_MODE.set(Some(Mode::Auto));
        LAST_ROUTE.set(None);
        let agg_win = exec(
            &mut session,
            "SELECT grp, SUM(v) AS sv, ROW_NUMBER() OVER (ORDER BY SUM(v) DESC, grp) AS rn FROM p2_t GROUP BY grp ORDER BY rn",
        );
        assert_eq!(LAST_ROUTE.get(), Some(Mode::Vector));
        assert_eq!(
            agg_win.rows,
            vec![
                vec![Cell::Null, Cell::Int(100), Cell::Int(1)],
                vec![Cell::Text("a".into()), Cell::Int(50), Cell::Int(2)],
                vec![Cell::Text("b".into()), Cell::Int(5), Cell::Int(3)],
            ]
        );
        TEST_MODE.set(None);

        // Verify spill path works for new aggregates & DISTINCT
        super::super::spill::TEST_FORCE_AGG_SPILL_BYTES.set(Some(64));
        for sql in [
            "SELECT grp, MEDIAN(v), STDDEV_SAMP(v), BIT_XOR(v), GROUP_CONCAT(DISTINCT s SEPARATOR ';'), SUM(DISTINCT v) FROM p2_t GROUP BY grp ORDER BY grp",
            "SELECT DISTINCT grp, s FROM p2_t ORDER BY grp, s",
        ] {
            assert_parity(&mut session, sql, true);
        }
        super::super::spill::TEST_FORCE_AGG_SPILL_BYTES.set(None);

        assert_eq!(parent_budget.used(), 0);
        drop(_guard);
        drop(session);
        drop(engine);
        let _ = std::fs::remove_dir_all(&path);
    }
}
