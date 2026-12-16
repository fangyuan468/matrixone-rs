use std::collections::BTreeSet;
use std::sync::atomic::AtomicBool;

use sqlparser::ast::{
    BinaryOperator, Expr, FunctionArg, FunctionArgExpr, FunctionArguments, Ident, Query,
    SelectItem, UnaryOperator, Value,
};

use super::{
    CORR_PLACEHOLDER_PREFIX, INSUB_PLACEHOLDER_PREFIX, OUTER_SLOT_PREFIX,
    SCALAR_PLACEHOLDER_PREFIX, SharedCompile,
    aggregate::{agg_slot_index, contains_aggregate, rewrite_post_agg_expr, simple_function_args},
    expr::{
        CompileEnv, collect_slots, collect_slots_with, compile_bound_expr_with_custom,
        fold_constant_ast, outer_slot_index, placeholder_index, slot_index, slot_lookup_map,
        split_conjuncts, supported_column_kind, supported_key_kind,
    },
    join::{assemble_join_pipeline, build_leaf_node, classify_inner_predicates, plan_join_order},
    select::{BoundClauses, ParsedSource, compile_select_with_state, parse_select_inputs},
};
use crate::{
    batch::SlotId,
    context::EvalContext,
    execute::{
        expression::{BoundExpr, BoundPredicate, FallbackSource},
        join::KeyLayout,
        physical::{AggregateSpec, HashAggregateOp, JoinType, PhysicalOp, PhysicalPlan, ProjectOp},
    },
    storage::View,
    types::{Kind, Result},
};

pub(super) struct SubqueryScope<'a> {
    pub(super) shared: &'a mut SharedCompile,
    pub(super) view: &'a View<'a>,
    pub(super) context: EvalContext<'a>,
    pub(super) cancel: &'a AtomicBool,
    pub(super) scalars: Vec<(PhysicalPlan, Kind)>,
    pub(super) ins: Vec<(PhysicalPlan, Kind)>,
    pub(super) allow_raw_subqueries: bool,
}

impl SubqueryScope<'_> {
    fn bind_independent(
        &mut self,
        query: &sqlparser::ast::Query,
    ) -> Result<Option<super::select::CompiledSelectPlan>> {
        // The scoped evaluator can validate unresolved names once the
        // containing row's columns are available.
        let previous = self.shared.bind_without_outer;
        self.shared.bind_without_outer = true;
        let plan =
            compile_select_with_state(query, self.shared, self.view, self.context, self.cancel);
        self.shared.bind_without_outer = previous;
        plan
    }
}

pub(super) fn detach_subqueries(
    expr: &mut Expr,
    scope: &mut SubqueryScope<'_>,
) -> Result<Option<()>> {
    match expr {
        Expr::Nested(inner) => detach_subqueries(inner, scope),
        Expr::Subquery(subquery) => {
            let allow_raw = scope.allow_raw_subqueries && scope.context.subqueries.is_some();
            let compiled = scope.bind_independent(subquery);
            let (plan, schema, _, _) = match compiled {
                Ok(Some(compiled)) => compiled,
                // The independent compiler has no binding for the current
                // row. The scoped evaluator validates potentially outer
                // columns against that row before executing the subquery.
                Ok(None) if allow_raw => return Ok(Some(())),
                Err(error) if allow_raw && error.code == 1054 => {
                    return Ok(Some(()));
                }
                Ok(None) => return Ok(None),
                Err(error) => return Err(error),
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
            if crate::bind::has_subquery(target) {
                return Err(crate::types::Error::unsupported(
                    "not supported: a quantified subquery's left operand can't contain subquery",
                ));
            }
            if detach_subqueries(target, scope)?.is_none() {
                return Ok(None);
            }
            let allow_raw = scope.allow_raw_subqueries && scope.context.subqueries.is_some();
            // The physical membership slot is scalar. Row operands still use
            // the scoped evaluator's arity, NULL and comparison rules.
            if matches!(crate::bind::unparenthesized(target), Expr::Tuple(_)) {
                return Ok(allow_raw.then_some(()));
            }
            // The scoped evaluator can reuse a closed membership subquery
            // across independently executing set branches.
            if allow_raw && scope.shared.set_branch {
                return Ok(Some(()));
            }
            let (plan, schema, _, _) = match scope.bind_independent(subquery) {
                Ok(Some(compiled)) => compiled,
                Ok(None) if allow_raw => return Ok(Some(())),
                Err(error) if allow_raw && error.code == 1054 => {
                    return Ok(Some(()));
                }
                Ok(None) => return Ok(None),
                Err(error) => return Err(error),
            };
            if plan.output_width != 1 || schema.fields.len() != 1 {
                return Err(crate::bind::scalar_in_column_count());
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
        Expr::Exists { subquery, negated } => {
            if scope.context.subqueries.is_some() {
                return Ok(scope.allow_raw_subqueries.then_some(()));
            }
            if let sqlparser::ast::SetExpr::Select(select) = subquery.body.as_ref()
                && select.from.is_empty()
                && select.selection.is_none()
                && !matches!(
                    subquery.limit.as_ref(),
                    Some(Expr::Value(Value::Number(n, _))) if n == "0"
                )
            {
                *expr = Expr::Value(Value::Boolean(!*negated));
                return Ok(Some(()));
            }
            let mut exists_query = subquery.as_ref().clone();
            exists_query.order_by = None;
            exists_query.limit = Some(Expr::Value(Value::Number("1".into(), false)));
            exists_query.offset = None;
            if let sqlparser::ast::SetExpr::Select(sel) = exists_query.body.as_mut()
                && sel.distinct.is_none()
                && matches!(
                    &sel.group_by,
                    sqlparser::ast::GroupByExpr::Expressions(g, m) if g.is_empty() && m.is_empty()
                )
                && sel.having.is_none()
            {
                sel.projection = vec![sqlparser::ast::SelectItem::UnnamedExpr(Expr::Value(
                    Value::Number("1".into(), false),
                ))];
            }
            let sqlparser::ast::Statement::Query(mut wrapper) =
                crate::sql::parse("SELECT COUNT(*) FROM (SELECT 1) __mors_exists")?
            else {
                unreachable!()
            };
            if let sqlparser::ast::SetExpr::Select(sel) = wrapper.body.as_mut()
                && let Some(sqlparser::ast::TableFactor::Derived {
                    subquery: inner_sq, ..
                }) = sel.from.first_mut().map(|twj| &mut twj.relation)
            {
                **inner_sq = exists_query;
            }
            let Some((plan, schema, _, _)) = compile_select_with_state(
                &wrapper,
                scope.shared,
                scope.view,
                scope.context,
                scope.cancel,
            )?
            else {
                if scope.allow_raw_subqueries && scope.context.subqueries.is_some() {
                    return Ok(Some(()));
                }
                return Ok(None);
            };
            let kind = schema.fields[0].kind.clone();
            let index = scope.scalars.len();
            scope.scalars.push((plan, kind));
            let placeholder = Box::new(Expr::Value(Value::Placeholder(format!(
                "{SCALAR_PLACEHOLDER_PREFIX}{index}"
            ))));
            *expr = Expr::BinaryOp {
                left: placeholder,
                op: if *negated {
                    sqlparser::ast::BinaryOperator::Eq
                } else {
                    sqlparser::ast::BinaryOperator::Gt
                },
                right: Box::new(Expr::Value(Value::Number("0".into(), false))),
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

pub(super) fn remap_expr_subquery_indices(expr: &mut BoundExpr, scalar_off: usize, in_off: usize) {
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
        BoundExpr::PredicateInt(pred) => {
            remap_pred_subquery_indices(pred, scalar_off, in_off);
        }
        BoundExpr::Slot { .. } | BoundExpr::Const(_) | BoundExpr::MatchAgainst { .. } => {}
    }
}

pub(super) fn remap_pred_subquery_indices(
    pred: &mut BoundPredicate,
    scalar_off: usize,
    in_off: usize,
) {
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

pub(super) fn remap_op_subquery_indices(op: &mut PhysicalOp, scalar_off: usize, in_off: usize) {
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
        PhysicalOp::Apply(a) => remap_op_subquery_indices(&mut a.input, scalar_off, in_off),
        PhysicalOp::Limit(l) => remap_op_subquery_indices(&mut l.input, scalar_off, in_off),
        PhysicalOp::HashJoin(j) => {
            remap_op_subquery_indices(&mut j.build, scalar_off, in_off);
            remap_op_subquery_indices(&mut j.probe, scalar_off, in_off);
            if let Some(res) = &mut j.residual {
                remap_pred_subquery_indices(res, scalar_off, in_off);
            }
        }
        PhysicalOp::NestedLoopJoin(j) => {
            remap_op_subquery_indices(&mut j.build, scalar_off, in_off);
            remap_op_subquery_indices(&mut j.probe, scalar_off, in_off);
            if let Some(cond) = &mut j.condition {
                remap_pred_subquery_indices(cond, scalar_off, in_off);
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
        PhysicalOp::Derived(_) | PhysicalOp::Set(_) | PhysicalOp::TableFunction(_) => {}
    }
}

pub(super) struct CorrelatedEdge {
    pub(super) inner_global: usize,
    pub(super) outer_global: usize,
}

pub(super) struct CorrelatedJoinSpec {
    pub(super) join_type: JoinType,
    pub(super) build_op: PhysicalOp,
    pub(super) inner_globals: Vec<usize>,
    pub(super) inner_info: Vec<(usize, usize, Kind)>,
    pub(super) corr_edges: Vec<CorrelatedEdge>,
    pub(super) corr_residuals: Vec<Expr>,
    pub(super) req_outer_mask: super::TableMask,
    pub(super) req_outer_globals: BTreeSet<usize>,
    pub(super) syn_global: usize,
}

pub(super) enum CorrelatedSubqueryMode {
    Exists(bool),
    ScalarAgg,
}

pub(super) enum ScopeLookup {
    Found(usize),
    AmbiguousOrMissingInScope,
    NotFound,
}

pub(super) fn resolve_in_scope(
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

pub(super) fn bind_correlated_expr(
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

pub(super) fn is_strict_corr_scalar_agg_expr(expr: &Expr) -> bool {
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

pub(super) fn safe_exists_projection_item(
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

pub(super) fn try_extract_exists(expr: &Expr) -> Option<(&Query, bool)> {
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

pub(super) type SourceRangesAndInfo = (Vec<std::ops::Range<usize>>, Vec<(usize, usize, Kind)>);

pub(super) fn compute_ranges_and_info(inputs: &[ParsedSource]) -> SourceRangesAndInfo {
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
pub(super) fn compile_correlated_subquery(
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
        scope.view,
        scope.context,
        scope.cancel,
    )?
    else {
        return Ok(None);
    };
    if inner_parsed.inputs.is_empty()
        || inner_parsed.has_outer_join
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
    for on_list in &inner_parsed.node_on_exprs {
        raw_conjuncts.extend(on_list.iter().cloned());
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
                allow_raw_subqueries: false,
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
    let mut req_outer_mask = super::TableMask::default();
    for &og in &req_outer_globals {
        let (tbl, _, ref okind) = outer_info[og];
        if !supported_key_kind(okind) || tbl >= outer_inputs.len() {
            return Ok(None);
        }
        req_outer_mask.insert(tbl);
    }

    let inner_scalar_kinds: Vec<Kind> = inner_scalars.iter().map(|(_, k)| k.clone()).collect();
    let inner_in_kinds: Vec<Kind> = inner_ins.iter().map(|(_, k)| k.clone()).collect();
    let inner_cenv = CompileEnv {
        ivfflat_query: None,
        join_correlation_filter: None,
        context: scope.context,
        scalar_kinds: &inner_scalar_kinds,
        in_kinds: &inner_in_kinds,
        fulltext_sources: &[],
        outer_columns: &[],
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
        node_on_ranges: Vec::new(),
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
                output_schema: crate::execute::schema(post_agg_kinds.clone()),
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
                        output_schema: crate::execute::schema(proj_kinds),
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

pub(super) fn rewrite_corr_scalar_in_expr(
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

pub(super) fn replace_corr_placeholders(expr: &mut Expr, corr_joins: &[CorrelatedJoinSpec]) {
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
