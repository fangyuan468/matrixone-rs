use std::collections::BTreeSet;
use std::ops::ControlFlow;
use std::sync::atomic::AtomicBool;

use sqlparser::ast::{
    BinaryOperator, Expr, FunctionArg, FunctionArgExpr, FunctionArguments, Ident, Query,
    SelectItem, SetExpr, TableFactor, UnaryOperator, Value, VisitMut, VisitorMut,
};

use super::{
    CORR_PLACEHOLDER_PREFIX, OUTER_SLOT_PREFIX, SUBQUERY_PLACEHOLDER_PREFIX, SharedCompile,
    SharedSubqueryBuild,
    aggregate::{PostAggregate, agg_slot_index, contains_aggregate, simple_function_args},
    expr::{
        CompileEnv, collect_slots, collect_slots_with, combine_conjuncts,
        compile_bound_expr_with_custom, fold_constant_ast, outer_slot_index, placeholder_index,
        slot_index, slot_lookup_map, split_conjuncts, supported_column_kind, supported_key_kind,
    },
    join::{assemble_join_pipeline, build_leaf_node, classify_inner_predicates, plan_join_order},
    select::{
        BoundClauses, CompiledSelectPlan, ParsedSource, compile_select_input,
        compile_select_with_state, parse_select_inputs,
    },
};
use crate::{
    batch::SlotId,
    context::{EvalContext, GroupBindings, GroupExpressions},
    execute::{
        expression::{BoundExpr, BoundPredicate, FallbackSource},
        join::KeyLayout,
        physical::{AggregateSpec, HashAggregateOp, JoinType, PhysicalOp, ProjectOp},
        subquery::{
            DependentPlan, PartitionSlice, PrefixProbe, RangeKey, SubqueryBinding, SubqueryMode,
            SubqueryPlan, same_hash_domain,
        },
    },
    join::ColumnLookup,
    storage::View,
    types::{Kind, Result},
};

pub(super) struct SubqueryScope<'a> {
    pub(super) shared: &'a mut SharedCompile,
    pub(super) view: &'a View<'a>,
    pub(super) context: EvalContext<'a>,
    pub(super) cancel: &'a AtomicBool,
    pub(super) plans: Vec<SubqueryPlan>,
    pub(super) dependent_builds: Vec<(Query, Vec<Expr>, usize)>,
    pub(super) allow_raw_subqueries: bool,
}

pub(super) struct ScopedSubquery {
    query: Query,
    database: String,
    sources: Vec<TableFactor>,
}

impl SubqueryScope<'_> {
    fn admit_prepared_subquery(&mut self, query: &Query, inputs: &[ParsedSource]) -> Result<()> {
        let Some(subqueries) = &mut self.shared.plain_prepare_subqueries else {
            return Ok(());
        };
        let database = self.context.database;
        let sources = || inputs.iter().map(|source| &source.binding_factor);
        if subqueries.iter().any(|bound| {
            bound.database == database
                && &bound.query == query
                && bound.sources.iter().eq(sources())
        }) {
            return Ok(());
        }
        if subqueries.len() >= crate::bind::MAX_SCOPED_SUBQUERIES {
            return Err(crate::bind::scoped_subquery_limit());
        }
        subqueries.push(ScopedSubquery {
            query: query.clone(),
            database: database.to_owned(),
            sources: sources().cloned().collect(),
        });
        Ok(())
    }

    fn bind_independent(
        &mut self,
        query: &sqlparser::ast::Query,
    ) -> Result<Option<super::select::CompiledSelectPlan>> {
        // The scoped evaluator can validate unresolved names once the
        // containing row's columns are available.
        let previous = self.shared.bind_without_outer;
        let context = EvalContext {
            outer: None,
            ..self.context
        };
        self.shared.bind_without_outer = true;
        let plan = compile_select_with_state(query, self.shared, self.view, context, self.cancel);
        self.shared.bind_without_outer = previous;
        plan
    }
}

pub(super) fn detach_subqueries(
    expr: &mut Expr,
    scope: &mut SubqueryScope<'_>,
    inputs: &[ParsedSource],
) -> Result<Option<()>> {
    struct Detach<'a, 'b> {
        scope: &'a mut SubqueryScope<'b>,
        depth: usize,
        quantified_rhs: Option<*const Expr>,
        inputs: &'a [ParsedSource],
    }

    impl VisitorMut for Detach<'_, '_> {
        type Break = Option<crate::types::Error>;

        fn pre_visit_query(&mut self, _: &mut Query) -> ControlFlow<Self::Break> {
            self.depth += 1;
            ControlFlow::Continue(())
        }

        fn post_visit_query(&mut self, _: &mut Query) -> ControlFlow<Self::Break> {
            self.depth -= 1;
            ControlFlow::Continue(())
        }

        fn pre_visit_expr(&mut self, node: &mut Expr) -> ControlFlow<Self::Break> {
            if self.depth != 0 {
                return ControlFlow::Continue(());
            }
            let target = match &*node {
                Expr::AnyOp { left, .. } | Expr::AllOp { left, .. } => Some(left.as_ref()),
                Expr::InSubquery { expr, .. } => Some(expr.as_ref()),
                _ => None,
            };
            if target.is_some_and(crate::bind::has_subquery) {
                return ControlFlow::Break(Some(crate::bind::quantified_left_subquery()));
            }
            if let Expr::AnyOp { right, .. } | Expr::AllOp { right, .. } = node
                && let subquery @ Expr::Subquery(_) = crate::bind::unparenthesized(right)
            {
                // Bind the RHS with its enclosing comparison rather than as a scalar.
                self.quantified_rhs = Some(std::ptr::from_ref(subquery));
            }
            ControlFlow::Continue(())
        }

        fn post_visit_expr(&mut self, node: &mut Expr) -> ControlFlow<Self::Break> {
            if self.depth != 0 {
                return ControlFlow::Continue(());
            }
            if self.quantified_rhs == Some(std::ptr::from_ref(node)) {
                self.quantified_rhs = None;
                return ControlFlow::Continue(());
            }
            match detach_subquery(node, self.scope, self.inputs) {
                Ok(Some(())) => ControlFlow::Continue(()),
                Ok(None) => ControlFlow::Break(None),
                Err(error) => ControlFlow::Break(Some(error)),
            }
        }
    }

    match expr.visit(&mut Detach {
        scope,
        depth: 0,
        quantified_rhs: None,
        inputs,
    }) {
        ControlFlow::Continue(()) => Ok(Some(())),
        ControlFlow::Break(None) => Ok(None),
        ControlFlow::Break(Some(error)) => Err(error),
    }
}

pub(super) fn detached_probe(expr: &Expr) -> Option<(usize, &[Expr])> {
    let Expr::InList { expr, list, .. } = crate::bind::unparenthesized(expr) else {
        return None;
    };
    let [marker] = list.as_slice() else {
        return None;
    };
    let Expr::Tuple(args) = expr.as_ref() else {
        return None;
    };
    Some((
        placeholder_index(marker, SUBQUERY_PLACEHOLDER_PREFIX)?,
        args,
    ))
}

fn detach_subquery(
    expr: &mut Expr,
    scope: &mut SubqueryScope<'_>,
    inputs: &[ParsedSource],
) -> Result<Option<()>> {
    let mut is_in = false;
    let all = matches!(expr, Expr::AllOp { .. });
    let (query, mode, left) = match &*expr {
        Expr::Subquery(query) => (query.as_ref(), SubqueryMode::Scalar, Vec::new()),
        Expr::Exists { subquery, negated } => (
            subquery.as_ref(),
            SubqueryMode::Exists { negated: *negated },
            Vec::new(),
        ),
        Expr::InSubquery {
            expr,
            subquery,
            negated,
        } => {
            is_in = true;
            (
                subquery.as_ref(),
                SubqueryMode::Compare {
                    op: BinaryOperator::Eq,
                    all: false,
                    negated: *negated,
                },
                crate::bind::row_values(expr).to_vec(),
            )
        }
        Expr::AnyOp {
            left,
            compare_op,
            right,
            ..
        }
        | Expr::AllOp {
            left,
            compare_op,
            right,
        } => {
            let Expr::Subquery(query) = crate::bind::unparenthesized(right) else {
                return Err(crate::types::Error::unsupported(
                    "quantified comparison requires a subquery",
                ));
            };
            crate::expr::comparison_matches(std::cmp::Ordering::Equal, compare_op)?;
            (
                query.as_ref(),
                SubqueryMode::Compare {
                    op: if all && *compare_op == BinaryOperator::NotEq {
                        BinaryOperator::Eq
                    } else {
                        compare_op.clone()
                    },
                    all: all && *compare_op != BinaryOperator::NotEq,
                    negated: all && *compare_op == BinaryOperator::NotEq,
                },
                vec![left.as_ref().clone()],
            )
        }
        _ => return Ok(Some(())),
    };
    let query = crate::sql::subquery_body(query);
    crate::sql::validate_subquery(query)?;
    let independent = scope.bind_independent(query)?;
    let (mut plan, fields, keys, mut args, partition_slice, dependent) =
        if let Some((plan, schema, _, _)) = independent {
            (plan, schema.fields, Vec::new(), Vec::new(), None, None)
        } else if let Some(correlation) = simple_correlation(query, inputs, scope, &mode)? {
            let Some((plan, schema, _, _)) = scope.bind_independent(&correlation.query)? else {
                return Ok(scope.allow_raw_subqueries.then_some(()));
            };
            (
                plan,
                schema.fields,
                correlation.keys,
                correlation.args,
                correlation.slice,
                None,
            )
        } else if let Some(correlation) = dependent_correlation(query, inputs, scope, &mode)? {
            let ((plan, schema, _, _), keys, args, dependent) = correlation;
            (
                plan,
                schema.fields,
                keys,
                args,
                None,
                Some(Box::new(dependent)),
            )
        } else {
            return Ok(scope.allow_raw_subqueries.then_some(()));
        };
    let mut values: Vec<Kind> = fields
        .iter()
        .skip(if dependent.is_some() { 0 } else { keys.len() })
        .map(|f| f.kind.clone())
        .collect();
    match &mode {
        SubqueryMode::Scalar if values.len() != 1 => {
            return Err(crate::bind::scalar_subquery_column_count());
        }
        SubqueryMode::Compare { .. } if values.len() != left.len() => {
            return Err(if is_in {
                crate::bind::in_subquery_row_width(left.len())
            } else {
                crate::bind::quantified_subquery_column_count()
            });
        }
        SubqueryMode::Exists { .. } => {
            // The ordinary binder has validated the projection. Existence only
            // consumes rows, and can discard an ordinary final projection.
            if keys.is_empty() || dependent.is_some() {
                plan.discard_existence_projection();
            }
            values.clear();
        }
        _ => {}
    }
    scope.admit_prepared_subquery(query, inputs)?;
    let literal_nulls = (0..values.len())
        .map(|n| crate::bind::subquery_null_projection(query, n))
        .collect();
    let dependency_width = args.len();
    args.extend(left);
    let binding = SubqueryBinding {
        mode,
        keys,
        values,
        literal_nulls,
        in_predicate: is_in,
        partition_slice,
    };
    let shared = if binding.keys.is_empty()
        && scope.shared.view_stack.is_empty()
        && scope.context.lock_trace.is_none()
        && scope
            .context
            .subqueries
            .is_some_and(|subqueries| subqueries.derived_safe_to_share(query, scope.context))
    {
        let database = scope.context.database;
        let builds = &mut scope.shared.subquery_builds;
        if let Some(entry) = builds.iter().find(|entry| {
            entry.database == database
                && entry.query == *query
                && entry.binding.same_build(&binding)
        }) {
            Some(entry.build.clone())
        } else {
            let build = std::sync::Arc::new(Default::default());
            builds.push(SharedSubqueryBuild {
                database: database.to_string(),
                query: query.clone(),
                binding: binding.clone(),
                build: std::sync::Arc::clone(&build),
            });
            Some(build)
        }
    } else {
        None
    };
    let index = scope.plans.len();
    let mut dependent = dependent;
    if let Some(dependent) = dependent.as_mut() {
        #[cfg(test)]
        crate::exec_guard::record_dependent_subquery_plan();
        // Scope-local reuse of one deterministic bound RHS, including its
        // ordered bound dependencies. Parameterized statements compile each
        // occurrence independently because AST values have already been bound.
        if scope
            .context
            .group_bindings
            .is_some_and(|bindings| !bindings.has_parameters)
        {
            let dependencies = &args[..dependency_width];
            if let Some((_, _, slot)) = scope.dependent_builds.iter().find(|(rhs, deps, slot)| {
                rhs == query
                    && deps == dependencies
                    && scope.plans[*slot].binding.same_build(&binding)
            }) {
                dependent.reuse_slot = Some(*slot);
            } else {
                scope
                    .dependent_builds
                    .push((query.clone(), dependencies.to_vec(), index));
            }
        }
    }
    scope.plans.push(SubqueryPlan {
        plan,
        binding,
        shared,
        dependent,
    });
    *expr = Expr::InList {
        expr: Box::new(Expr::Tuple(args)),
        list: vec![Expr::Value(Value::Placeholder(format!(
            "{SUBQUERY_PLACEHOLDER_PREFIX}{index}"
        )))],
        negated: false,
    };
    Ok(Some(()))
}

fn repeatable_filter(expr: &Expr) -> bool {
    sqlparser::ast::visit_expressions(expr, |node| match node {
        Expr::Function(_) | Expr::Subquery(_) | Expr::Exists { .. } | Expr::InSubquery { .. } => {
            ControlFlow::Break(())
        }
        _ => ControlFlow::Continue(()),
    })
    .is_continue()
}

struct SimpleCorrelation {
    query: Query,
    keys: Vec<Kind>,
    args: Vec<Expr>,
    slice: Option<PartitionSlice>,
}

fn simple_correlation(
    query: &Query,
    outer: &[ParsedSource],
    scope: &mut SubqueryScope<'_>,
    mode: &SubqueryMode,
) -> Result<Option<SimpleCorrelation>> {
    let SetExpr::Select(select) = query.body.as_ref() else {
        return Ok(None);
    };
    let [from] = select.from.as_slice() else {
        return Ok(None);
    };
    if outer.is_empty()
        // The existing multi-source EXISTS path restricts the build to
        // surviving join keys. Preserve that bounded build.
        || (outer.len() > 1 && matches!(mode, SubqueryMode::Exists { .. }))
        || query.with.is_some()
        || (query.order_by.is_some() && query.limit.is_none() && query.offset.is_none())
        || !query.limit_by.is_empty()
        || !from.joins.is_empty()
        || !matches!(&from.relation, TableFactor::Table { args: None, .. })
        || select.distinct.is_some()
        || select.having.is_some()
        || !matches!(&select.group_by, sqlparser::ast::GroupByExpr::Expressions(keys, modifiers)
            if keys.is_empty() && modifiers.is_empty())
    {
        return Ok(None);
    }
    let Some(selection) = &select.selection else {
        return Ok(None);
    };
    let Some(parsed) =
        parse_select_inputs(query, scope.shared, scope.view, scope.context, scope.cancel)?
    else {
        return Ok(None);
    };
    let [source] = parsed.inputs.as_slice() else {
        return Ok(None);
    };
    if source.base_table.is_none() {
        return Ok(None);
    }
    let inner = parsed.inputs.as_slice();
    let (inner_ranges, _) = compute_ranges_and_info(inner);
    let (outer_ranges, outer_info) = compute_ranges_and_info(outer);
    if !select
        .projection
        .iter()
        .all(|item| safe_exists_projection_item(item, inner, &inner_ranges, &[], &[]))
    {
        // Correlated projection expressions can have outer dependencies or
        // require a fresh volatile evaluation for each outer row.
        return Ok(None);
    }
    let slice = (parsed.limit.is_some() || parsed.offset != 0).then_some(PartitionSlice {
        limit: parsed.limit,
        offset: parsed.offset,
    });
    let column = |source: &ParsedSource, pos: usize| {
        Expr::CompoundIdentifier(vec![
            Ident::new(&source.alias),
            Ident::new(&source.schema.fields[pos].name),
        ])
    };
    let mut order = query.order_by.clone();
    if let Some(order) = &mut order {
        if slice.is_none() {
            return Ok(None);
        }
        for item in &mut order.exprs {
            // Resolve aliases before prepending key columns. Only local field
            // reads are safe to sort for keys the outer query never consumes.
            if let Expr::Identifier(id) = crate::bind::unparenthesized(&item.expr)
                && let Some(resolved) =
                    crate::bind::resolve_order_identifier(&select.projection, id)?
            {
                item.expr = resolved;
            }
            let mut bound = item.expr.clone();
            if !bind_correlated_expr(&mut bound, inner, &inner_ranges, &[], &[], &mut false) {
                return Ok(None);
            }
            let Some(slot) = slot_index(&bound) else {
                return Ok(None);
            };
            item.expr = column(source, slot);
        }
    }
    let mut predicates = Vec::new();
    split_conjuncts(selection, &mut predicates);
    let mut filters = Vec::new();
    let mut keys = Vec::new();
    let mut outer_args = Vec::new();
    let mut projection = Vec::new();
    for predicate in predicates {
        let mut bound = predicate.clone();
        let mut used_outer = false;
        if !bind_correlated_expr(
            &mut bound,
            inner,
            &inner_ranges,
            outer,
            &outer_ranges,
            &mut used_outer,
        ) {
            return Ok(None);
        }
        if !used_outer {
            // Do not hoist a volatile predicate out of an outer-row evaluation.
            if !repeatable_filter(&predicate)
                || (slice.is_some()
                    && !matches!(crate::bind::unparenthesized(&bound),
                        Expr::IsNull(column) | Expr::IsNotNull(column) if slot_index(column).is_some()))
            {
                return Ok(None);
            }
            filters.push(predicate);
            continue;
        }
        let Expr::BinaryOp {
            left,
            op: BinaryOperator::Eq,
            right,
        } = crate::bind::unparenthesized(&bound)
        else {
            return Ok(None);
        };
        let (Some(inner_key), Some(outer_key)) = (if let Some(inner_key) = slot_index(left) {
            (Some(inner_key), outer_slot_index(right))
        } else {
            (slot_index(right), outer_slot_index(left))
        }) else {
            return Ok(None);
        };
        let (table, field, ref outer_kind) = outer_info[outer_key];
        let kind = &source.schema.fields[inner_key].kind;
        if !supported_key_kind(kind) || !same_hash_domain(kind, outer_kind) {
            return Ok(None);
        }
        keys.push(kind.clone());
        projection.push(SelectItem::UnnamedExpr(column(source, inner_key)));
        outer_args.push(column(&outer[table], field));
    }
    if keys.is_empty() {
        return Ok(None);
    }
    let mut rewritten = query.clone();
    if slice.is_some() {
        // The existing sort returns each key's subsequence in SQL order.
        // The subquery build applies the slice separately to each key.
        rewritten.limit = None;
        rewritten.offset = None;
        rewritten.order_by = order;
    }
    let SetExpr::Select(select) = rewritten.body.as_mut() else {
        unreachable!()
    };
    select.selection = combine_conjuncts(filters);
    if !matches!(mode, SubqueryMode::Exists { .. }) {
        projection.append(&mut select.projection);
    }
    select.projection = projection;
    Ok(Some(SimpleCorrelation {
        query: rewritten,
        keys,
        args: outer_args,
        slice,
    }))
}

type DependentCorrelation = (CompiledSelectPlan, Vec<Kind>, Vec<Expr>, DependentPlan);

fn source_column(inputs: &[ParsedSource], (source, pos, _): &(usize, usize, Kind)) -> Expr {
    Expr::CompoundIdentifier(vec![
        Ident::new(&inputs[*source].alias),
        Ident::new(&inputs[*source].schema.fields[*pos].name),
    ])
}

fn candidate_column(outer: bool, slot: usize) -> Expr {
    Expr::Identifier(Ident::new(format!(
        "__mors_candidate_{}_{slot}",
        if outer { "out" } else { "in" }
    )))
}

fn safe_candidate_source(source: &ParsedSource) -> bool {
    fn safe_plan(plan: &super::super::physical::PhysicalPlan) -> bool {
        fn safe_input(op: &PhysicalOp) -> bool {
            match op {
                PhysicalOp::ColumnScan(scan) => scan.predicate.is_none(),
                PhysicalOp::Derived(derived) => safe_plan(&derived.plan),
                PhysicalOp::Spool(spool) => safe_plan(&spool.plan),
                PhysicalOp::Project(project) => {
                    project
                        .exprs
                        .iter()
                        .all(|expr| matches!(expr, BoundExpr::Slot { .. } | BoundExpr::Const(_)))
                        && safe_input(&project.input)
                }
                _ => false,
            }
        }
        plan.subqueries.is_empty() && safe_input(&plan.root)
    }
    if source.is_virtual_system {
        return false;
    }
    match &source.derived_op {
        Some(PhysicalOp::Derived(derived)) => safe_plan(&derived.plan),
        Some(PhysicalOp::Spool(spool)) => safe_plan(&spool.plan),
        _ => source.base_table.is_some(),
    }
}

fn dependent_correlation(
    query: &Query,
    outer: &[ParsedSource],
    scope: &mut SubqueryScope<'_>,
    mode: &SubqueryMode,
) -> Result<Option<DependentCorrelation>> {
    let SetExpr::Select(select) = query.body.as_ref() else {
        return Ok(None);
    };
    let Some(selection) = &select.selection else {
        return Ok(None);
    };
    if outer.is_empty() || query.with.is_some() || scope.context.lock_trace.is_some() {
        return Ok(None);
    }
    let Some(parsed) =
        parse_select_inputs(query, scope.shared, scope.view, scope.context, scope.cancel)?
    else {
        return Ok(None);
    };
    if parsed.inputs.is_empty()
        || parsed
            .inputs
            .iter()
            .any(|source| !safe_candidate_source(source))
        || crate::series::is_apply(query)
        || !parsed.merged_using_exprs.is_empty()
    {
        return Ok(None);
    }
    let inner = &parsed.inputs;
    let (inner_ranges, inner_info) = compute_ranges_and_info(inner);
    if parsed
        .node_on_exprs
        .iter()
        .filter(|on| !on.is_empty())
        .count()
        != inner.len() - 1
        || parsed.node_on_exprs.iter().flatten().any(|on| {
            let Expr::BinaryOp {
                left,
                op: BinaryOperator::Eq,
                right,
            } = crate::bind::unparenthesized(on)
            else {
                return true;
            };
            crate::join::column_reference(left).is_none()
                || crate::join::column_reference(right).is_none()
        })
    {
        return Ok(None);
    }
    let (outer_ranges, outer_info) = compute_ranges_and_info(outer);
    let mut bound = selection.clone();
    let mut used_outer = false;
    if !bind_correlated_expr(
        &mut bound,
        inner,
        &inner_ranges,
        outer,
        &outer_ranges,
        &mut used_outer,
    ) || !used_outer
    {
        return Ok(None);
    }

    let mut predicates = Vec::new();
    split_conjuncts(&bound, &mut predicates);
    let mut equality = Vec::new();
    let mut range = None;
    let mut has_ordered_comparison = false;
    for predicate in &predicates {
        let Expr::BinaryOp { left, op, right } = crate::bind::unparenthesized(predicate) else {
            continue;
        };
        let (inner, outer, op) = match (slot_index(left), outer_slot_index(right)) {
            (Some(inner), Some(outer)) => (inner, outer, op.clone()),
            _ => match (slot_index(right), outer_slot_index(left)) {
                (Some(inner), Some(outer)) => (
                    inner,
                    outer,
                    match op {
                        BinaryOperator::Lt => BinaryOperator::Gt,
                        BinaryOperator::LtEq => BinaryOperator::GtEq,
                        BinaryOperator::Gt => BinaryOperator::Lt,
                        BinaryOperator::GtEq => BinaryOperator::LtEq,
                        op => op.clone(),
                    },
                ),
                _ => continue,
            },
        };
        let ordered = matches!(
            op,
            BinaryOperator::Lt
                | BinaryOperator::LtEq
                | BinaryOperator::Gt
                | BinaryOperator::GtEq
                | BinaryOperator::NotEq
        );
        let ikind = &inner_info[inner].2;
        let okind = &outer_info[outer].2;
        // Where a range cannot be indexed safely (for instance with text),
        // keep comparison semantics in the candidate SELECT.
        has_ordered_comparison |= ordered && same_hash_domain(ikind, okind);
        if op == BinaryOperator::Eq && supported_key_kind(ikind) && same_hash_domain(ikind, okind) {
            equality.push((inner, outer));
        } else if ordered
            && range.as_ref().is_none_or(|range: &RangeKey| {
                range.op == BinaryOperator::NotEq && op != BinaryOperator::NotEq
            })
            && let Some(scale) = RangeKey::scale_for(ikind, okind)
        {
            range = Some(RangeKey {
                inner,
                outer,
                op,
                scale,
            });
        }
    }
    if equality.is_empty() && range.is_none() && !has_ordered_comparison {
        return Ok(None);
    }
    let bind_column = |column: &mut Expr| {
        if !matches!(column, Expr::Identifier(_) | Expr::CompoundIdentifier(_)) {
            return true;
        }
        let mut from_outer = false;
        bind_correlated_expr(
            column,
            inner,
            &inner_ranges,
            outer,
            &outer_ranges,
            &mut from_outer,
        )
    };
    // Only operations whose evaluation can be shared across the same
    // dependency can use a shared candidate partition.
    let mut candidate = query.clone();
    let SetExpr::Select(candidate_select) = candidate.body.as_mut() else {
        unreachable!()
    };
    candidate_select.from.clear();
    let group_sources = scope
        .context
        .group_bindings
        .and_then(|bindings| bindings.get(select));
    if group_sources.is_none()
        && matches!(mode, SubqueryMode::Exists { .. })
        && candidate_select.projection.iter().all(|item| {
            safe_exists_projection_item(item, inner, &inner_ranges, outer, &outer_ranges)
        })
        && candidate.order_by.is_none()
        && candidate_select.distinct.is_none()
        && candidate_select.having.is_none()
        && parsed.group_exprs.is_empty()
    {
        candidate_select.projection = vec![SelectItem::UnnamedExpr(Expr::Value(Value::Number(
            "1".into(),
            false,
        )))];
    }
    if candidate_select.projection.iter().any(|item| {
        matches!(
            item,
            SelectItem::Wildcard(_) | SelectItem::QualifiedWildcard(..)
        )
    }) {
        return Ok(None);
    }
    let resolve_order = |query: &mut Query| -> Result<()> {
        let SetExpr::Select(select) = query.body.as_ref() else {
            unreachable!()
        };
        if let Some(order) = &mut query.order_by {
            for item in &mut order.exprs {
                if let Expr::Identifier(id) = crate::bind::unparenthesized(&item.expr) {
                    if let Some(resolved) =
                        crate::bind::resolve_order_identifier(&select.projection, id)?
                    {
                        item.expr = resolved;
                    }
                } else {
                    item.expr = crate::bind::expand_select_aliases(
                        &item.expr,
                        &select.projection,
                        None,
                        crate::bind::SelectAliasMode::BeforeColumns,
                    );
                }
            }
        }
        Ok(())
    };
    let mut logical = if let Some(sources) = group_sources {
        let mut logical = candidate.clone();
        let SetExpr::Select(select) = logical.body.as_mut() else {
            unreachable!()
        };
        select.projection.clone_from(&sources.projection);
        select.group_by.clone_from(&sources.group_by);
        select.having.clone_from(&sources.having);
        logical.order_by.clone_from(&sources.order_by);
        Some(logical)
    } else {
        None
    };
    resolve_order(&mut candidate)?;
    if let Some(logical) = &mut logical {
        resolve_order(logical)?;
    }
    let mut inner_slots = BTreeSet::new();
    let mut outer_slots = BTreeSet::new();
    let mut rewrite = |expr: &mut Expr| {
        match expr {
            Expr::Function(function)
                if function.over.is_some()
                    || !["count", "sum", "avg", "min", "max"].iter().any(|name| {
                        function.name.0.len() == 1
                            && function.name.0[0].value.eq_ignore_ascii_case(name)
                    }) =>
            {
                return ControlFlow::Break(());
            }
            Expr::Subquery(_)
            | Expr::InSubquery { .. }
            | Expr::Exists { .. }
            | Expr::AnyOp { .. }
            | Expr::AllOp { .. } => return ControlFlow::Break(()),
            _ => {}
        }
        if !bind_column(expr) {
            return ControlFlow::Break(());
        }
        if let Some(slot) = slot_index(expr) {
            inner_slots.insert(slot);
            *expr = candidate_column(false, slot);
        } else if let Some(slot) = outer_slot_index(expr) {
            outer_slots.insert(slot);
            *expr = candidate_column(true, slot);
        }
        ControlFlow::Continue(())
    };
    if sqlparser::ast::visit_expressions_mut(&mut candidate, &mut rewrite).is_break()
        || logical.as_mut().is_some_and(|logical| {
            sqlparser::ast::visit_expressions_mut(logical, &mut rewrite).is_break()
        })
    {
        return Ok(None);
    }

    let mut right = query.clone();
    right.limit = None;
    right.offset = None;
    right.order_by = None;
    let SetExpr::Select(right_select) = right.body.as_mut() else {
        unreachable!()
    };
    right_select.select_token.0.token = sqlparser::tokenizer::Token::EOF;
    right_select.selection = None;
    right_select.group_by = sqlparser::ast::GroupByExpr::Expressions(Vec::new(), Vec::new());
    right_select.having = None;
    right_select.distinct = None;
    right_select.projection = inner_slots
        .iter()
        .map(|&slot| SelectItem::UnnamedExpr(source_column(inner, &inner_info[slot])))
        .collect();
    let Some((right, right_schema, _, _)) = scope.bind_independent(&right)? else {
        return Ok(None);
    };
    let keys: Vec<_> = outer_slots
        .iter()
        .map(|&slot| outer_info[slot].2.clone())
        .collect();
    if keys.iter().any(|kind| !supported_key_kind(kind)) {
        return Ok(None);
    }
    let mut schema = crate::execute::schema(
        right_schema
            .fields
            .iter()
            .map(|f| f.kind.clone())
            .chain(keys.iter().cloned())
            .collect(),
    );
    for (field, (outer, slot)) in schema.fields.iter_mut().zip(
        inner_slots
            .iter()
            .map(|&i| (false, i))
            .chain(outer_slots.iter().map(|&i| (true, i))),
    ) {
        let Expr::Identifier(name) = candidate_column(outer, slot) else {
            unreachable!()
        };
        field.name = name.value;
    }
    let column_labels = inner_slots
        .iter()
        .map(|&slot| source_column(inner, &inner_info[slot]).to_string())
        .chain(
            outer_slots
                .iter()
                .map(|&slot| source_column(outer, &outer_info[slot]).to_string()),
        )
        .collect();
    let alias = "__mors_candidates";
    let source = ParsedSource {
        alias: alias.to_owned(),
        binding_factor: TableFactor::Table {
            name: sqlparser::ast::ObjectName(vec![Ident::new(alias)]),
            alias: None,
            args: None,
            with_hints: Vec::new(),
            version: None,
            with_ordinality: false,
            partitions: Vec::new(),
            json_path: None,
        },
        origin: None,
        schema: schema.clone(),
        column_labels: Some(column_labels),
        base_table: None,
        is_virtual_system: false,
        derived_op: Some(PhysicalOp::CandidateInput),
        est_rows: 1024,
        join_type: JoinType::Inner,
        include_row_key: false,
    };
    let mut rewritten_bindings = None;
    if let Some(logical) = logical {
        let SetExpr::Select(logical_select) = *logical.body else {
            unreachable!()
        };
        let SetExpr::Select(candidate_select) = candidate.body.as_mut() else {
            unreachable!()
        };
        candidate_select.select_token.0.token =
            sqlparser::tokenizer::Token::Placeholder("0".into());
        rewritten_bindings = Some(GroupBindings {
            has_parameters: true,
            values: scope
                .context
                .group_bindings
                .expect("bound parameter sources")
                .values
                .clone(),
            blocks: vec![Some(GroupExpressions {
                projection: logical_select.projection,
                group_by: logical_select.group_by,
                having: logical_select.having,
                order_by: logical.order_by,
            })],
        });
    }
    let Some(plan) = compile_select_input(
        &candidate,
        scope.shared,
        scope.view,
        EvalContext {
            group_bindings: rewritten_bindings.as_ref(),
            ..scope.context
        },
        scope.cancel,
        Some(source),
    )?
    else {
        return Ok(None);
    };
    let input_position = |slot| {
        inner_slots
            .iter()
            .position(|&value| value == slot)
            .expect("bound input position")
    };
    let argument_position = |slot| {
        outer_slots
            .iter()
            .position(|&value| value == slot)
            .expect("bound dependency position")
    };
    let args = outer_slots
        .iter()
        .map(|&slot| source_column(outer, &outer_info[slot]))
        .collect();
    let prefix = if let [inner] = inner.as_slice() {
        let fields: Vec<_> = inner
            .schema
            .primary
            .iter()
            .map_while(|&primary| {
                let field = &inner.schema.fields[primary];
                let &(_, dependency) = equality.iter().find(|&&(slot, dep)| {
                    slot == primary && field.kind.is_integer() && outer_info[dep].2.is_integer()
                })?;
                Some((argument_position(dependency), field.clone()))
            })
            .collect();
        if let Some(&first) = inner.schema.primary.first().filter(|_| !fields.is_empty()) {
            super::select::trace_output_runtime_target(
                &right.root,
                input_position(first),
                scope.view,
            )
            .map(|target| PrefixProbe {
                scan_id: target.scan_id,
                fields,
            })
        } else {
            None
        }
    } else {
        None
    };
    if prefix.is_none() && outer.len() > 1 && matches!(mode, SubqueryMode::Exists { .. }) {
        // The established multi-source EXISTS path can restrict its build to
        // surviving outer join keys. Preserve that path when no prefix is available.
        return Ok(None);
    }
    Ok(Some((
        plan,
        keys,
        args,
        DependentPlan {
            reuse_slot: None,
            limit_zero: parsed.limit == Some(0),
            right,
            schema,
            equality: equality
                .into_iter()
                .map(|(inner, outer)| (input_position(inner), argument_position(outer)))
                .collect(),
            range: range.map(|r| RangeKey {
                inner: input_position(r.inner),
                outer: argument_position(r.outer),
                op: r.op,
                scale: r.scale,
            }),
            prefix,
        },
    )))
}

pub(super) fn remap_expr_subquery_indices(expr: &mut BoundExpr, offset: usize) {
    match expr {
        BoundExpr::Subquery { index, args, .. } => {
            *index += offset;
            for arg in args {
                remap_expr_subquery_indices(arg, offset);
            }
        }
        BoundExpr::Add { left, right, .. }
        | BoundExpr::Multiply { left, right, .. }
        | BoundExpr::Subtract { left, right, .. }
        | BoundExpr::Divide { left, right, .. }
        | BoundExpr::ScalarBinary { left, right, .. } => {
            remap_expr_subquery_indices(left, offset);
            remap_expr_subquery_indices(right, offset);
        }
        BoundExpr::Year(inner) => remap_expr_subquery_indices(inner, offset),
        BoundExpr::Substring {
            expr, from, len, ..
        } => {
            remap_expr_subquery_indices(expr, offset);
            remap_expr_subquery_indices(from, offset);
            if let Some(l) = len {
                remap_expr_subquery_indices(l, offset);
            }
        }
        BoundExpr::Case {
            branches,
            else_branch,
            ..
        } => {
            for (c, r) in branches {
                remap_pred_subquery_indices(c, offset);
                remap_expr_subquery_indices(r, offset);
            }
            remap_expr_subquery_indices(else_branch, offset);
        }
        BoundExpr::ScalarFallback(fb) => {
            for src in &mut fb.sources {
                if let FallbackSource::Subquery(expr) = src {
                    remap_expr_subquery_indices(expr, offset);
                }
            }
        }
        BoundExpr::PredicateInt(pred) => {
            remap_pred_subquery_indices(pred, offset);
        }
        BoundExpr::Slot { .. } | BoundExpr::Const(_) | BoundExpr::MatchAgainst { .. } => {}
    }
}

pub(super) fn remap_pred_subquery_indices(pred: &mut BoundPredicate, offset: usize) {
    match pred {
        BoundPredicate::Compare { left, right, .. } => {
            remap_expr_subquery_indices(left, offset);
            remap_expr_subquery_indices(right, offset);
        }
        BoundPredicate::IsNull { expr, .. } | BoundPredicate::Like { expr, .. } => {
            remap_expr_subquery_indices(expr, offset);
        }
        BoundPredicate::Between {
            expr, low, high, ..
        } => {
            remap_expr_subquery_indices(expr, offset);
            remap_expr_subquery_indices(low, offset);
            remap_expr_subquery_indices(high, offset);
        }
        BoundPredicate::InList { expr, list, .. } => {
            remap_expr_subquery_indices(expr, offset);
            for item in list {
                remap_expr_subquery_indices(item, offset);
            }
        }
        BoundPredicate::Not(inner) => remap_pred_subquery_indices(inner, offset),
        BoundPredicate::And(l, r) | BoundPredicate::Or(l, r) => {
            remap_pred_subquery_indices(l, offset);
            remap_pred_subquery_indices(r, offset);
        }
        BoundPredicate::Expr(inner) => remap_expr_subquery_indices(inner, offset),
    }
}

pub(super) fn remap_op_subquery_indices(op: &mut PhysicalOp, offset: usize) {
    match op {
        PhysicalOp::OneRow
        | PhysicalOp::CandidateInput
        | PhysicalOp::ColumnScan(_)
        | PhysicalOp::Spool(_) => {}
        PhysicalOp::Filter(f) => {
            remap_op_subquery_indices(&mut f.input, offset);
            remap_pred_subquery_indices(&mut f.predicate, offset);
        }
        PhysicalOp::Project(p) => {
            remap_op_subquery_indices(&mut p.input, offset);
            for e in &mut p.exprs {
                remap_expr_subquery_indices(e, offset);
            }
        }
        PhysicalOp::Apply(a) => remap_op_subquery_indices(&mut a.input, offset),
        PhysicalOp::Limit(l) => remap_op_subquery_indices(&mut l.input, offset),
        PhysicalOp::HashJoin(j) => {
            remap_op_subquery_indices(&mut j.build, offset);
            remap_op_subquery_indices(&mut j.probe, offset);
            if let Some(res) = &mut j.residual {
                remap_pred_subquery_indices(res, offset);
            }
        }
        PhysicalOp::NestedLoopJoin(j) => {
            remap_op_subquery_indices(&mut j.build, offset);
            remap_op_subquery_indices(&mut j.probe, offset);
            if let Some(cond) = &mut j.condition {
                remap_pred_subquery_indices(cond, offset);
            }
        }
        PhysicalOp::HashAggregate(a) => {
            remap_op_subquery_indices(&mut a.input, offset);
            for g in &mut a.group_by {
                remap_expr_subquery_indices(g, offset);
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
                        remap_expr_subquery_indices(e, offset);
                    }
                    AggregateSpec::GroupConcat { exprs, .. } => {
                        for e in exprs {
                            remap_expr_subquery_indices(e, offset);
                        }
                    }
                }
            }
        }
        PhysicalOp::Sort(s) => {
            remap_op_subquery_indices(&mut s.input, offset);
            for (e, _) in &mut s.keys {
                remap_expr_subquery_indices(e, offset);
            }
        }
        PhysicalOp::Window(w) => {
            remap_op_subquery_indices(&mut w.input, offset);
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

pub(super) fn resolve_in_scope(
    qualifier: Option<&Ident>,
    column: &Ident,
    inputs: &[ParsedSource],
    ranges: &[std::ops::Range<usize>],
) -> ColumnLookup {
    crate::join::resolve_column_slot(
        qualifier,
        column,
        inputs.iter().zip(ranges).map(|(source, range)| {
            (
                source.alias.as_str(),
                source.schema.fields.as_slice(),
                range.start,
            )
        }),
    )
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
        Expr::Identifier(_) | Expr::CompoundIdentifier(_) => {
            let Some(reference) = crate::join::column_reference(expr) else {
                return false;
            };
            if reference.database.is_some() {
                return false;
            }
            let resolve = |inputs, ranges| {
                resolve_in_scope(reference.qualifier, reference.column, inputs, ranges)
            };
            let reference = match resolve(inner_inputs, inner_ranges) {
                ColumnLookup::Found { slot, .. } => format!("__mors_join_{slot}"),
                ColumnLookup::NotFound => match resolve(outer_inputs, outer_ranges) {
                    ColumnLookup::Found { slot, .. } => {
                        *used_outer = true;
                        format!("{OUTER_SLOT_PREFIX}{slot}")
                    }
                    _ => return false,
                },
                _ => return false,
            };
            *expr = Expr::Identifier(Ident::new(reference));
            true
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
    let mut inner_plans = Vec::new();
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
                plans: inner_plans,
                dependent_builds: Vec::new(),
                allow_raw_subqueries: false,
            };
            let ok = detach_subqueries(&mut conjunct, &mut inner_scope, &[])?.is_some();
            inner_plans = inner_scope.plans;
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

    let bindings: Vec<_> = inner_plans
        .iter()
        .map(|plan| plan.binding.clone())
        .collect();
    let inner_cenv = CompileEnv {
        ivfflat_query: None,
        join_correlation_filter: None,
        context: scope.context,
        subqueries: &bindings,
        fulltext_sources: &[],
        outer_columns: &[],
        binding_complete: false,
        grouped_scope: None,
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
            let mut aggregate = PostAggregate {
                group_columns: &[],
                group_count: group_kinds.len(),
                base_slots: &inner_base_slots,
                cenv: &inner_cenv,
                column_label: None,
                specs: Vec::new(),
                kinds: Vec::new(),
                keys: Vec::new(),
            };
            let Some(rewritten_proj) = aggregate.rewrite(&bound_proj)? else {
                return Ok(None);
            };
            let agg_kinds = aggregate.kinds;
            let mut post_agg_kinds = group_kinds.clone();
            post_agg_kinds.extend(agg_kinds.iter().cloned());
            let agg_op = PhysicalOp::HashAggregate(HashAggregateOp {
                input: Box::new(inner_op),
                group_by: bound_groups,
                aggregates: aggregate.specs,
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
                )?
                else {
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

    let offset = scope.plans.len();
    if offset > 0 {
        remap_op_subquery_indices(&mut inner_op, offset);
        for plan in &mut inner_plans {
            if let Some(slot) = plan
                .dependent
                .as_mut()
                .and_then(|plan| plan.reuse_slot.as_mut())
            {
                *slot += offset;
            }
        }
    }
    scope.plans.extend(inner_plans);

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
