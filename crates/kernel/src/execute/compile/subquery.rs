use std::collections::BTreeSet;
use std::ops::ControlFlow;
use std::sync::atomic::AtomicBool;

use sqlparser::ast::{
    BinaryOperator, Expr, FunctionArg, FunctionArgExpr, FunctionArguments, Ident, JoinConstraint,
    JoinOperator, Query, SelectItem, SetExpr, SetOperator, TableFactor, UnaryOperator, Value,
    VisitMut, VisitorMut,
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
        BoundClauses, CompiledSelectPlan, JoinTree, ParsedSource, compile_select_input,
        compile_select_with_state, expand_select_wildcards, parse_select_inputs,
    },
};
use crate::{
    batch::SlotId,
    bind::columns::ColumnLookup,
    context::{EvalContext, GroupBindings, GroupExpressions, SubquerySchema},
    execute::{
        expression::{BoundExpr, BoundPredicate, FallbackSource},
        join::KeyLayout,
        physical::{AggregateSpec, HashAggregateOp, JoinType, PhysicalOp, PhysicalPlan, ProjectOp},
        subquery::{
            DependentPlan, PartitionSlice, PrefixProbe, RangeKey, SubqueryBinding, SubqueryMode,
            SubqueryPlan, same_hash_domain,
        },
    },
    storage::{SystemTable, View},
    types::{Kind, Result},
};

pub(super) struct SubqueryScope<'a> {
    pub(super) shared: &'a mut SharedCompile,
    pub(super) view: &'a View<'a>,
    pub(super) context: EvalContext<'a>,
    pub(super) cancel: &'a AtomicBool,
    pub(super) plans: Vec<SubqueryPlan>,
    pub(super) dependent_builds: Vec<(Query, Vec<Expr>, usize)>,
}

pub(super) struct ScopedSubquery {
    query: Query,
    database: String,
    sources: Vec<TableFactor>,
}

impl SubqueryScope<'_> {
    fn admit_scoped_subquery(&mut self, query: &Query, inputs: &[ParsedSource]) -> Result<()> {
        let Some(subqueries) = &mut self.shared.limited_subqueries else {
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
                Ok(Some(_)) => ControlFlow::Continue(()),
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
) -> Result<Option<Vec<usize>>> {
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
                crate::bind::row_values(crate::bind::unparenthesized(left)).to_vec(),
            )
        }
        _ => return Ok(Some(Vec::new())),
    };
    let query = crate::sql::subquery_body(query);
    crate::sql::validate_subquery(query)?;
    let Some((mut plan, fields, keys, slots, partition_slice, dependent, mut literal_nulls)) =
        bind_subquery_query(query, inputs, scope, &mode)?
    else {
        // The independent attempt deliberately hides the outer frame.
        // Diagnose only the failed query block, with its actual outer
        // slots restored, for both preparation and direct execution.
        if !scope.shared.bind_without_outer
            && let Some(execution) = scope.context.subqueries
        {
            let mut fields = Vec::new();
            let mut columns = Vec::new();
            for source in inputs {
                let origin = std::sync::Arc::new(source.binding_factor.clone());
                for field in &source.schema.fields {
                    columns.push(crate::context::OuterColumn {
                        origin: Some(origin.clone()),
                        qualifier: Some(source.alias.clone()),
                        name: field.name.clone(),
                        storage_name: field.name.clone(),
                        index: fields.len(),
                    });
                    fields.push(field.clone());
                }
            }
            let mut schema = crate::execute::schema(Vec::new());
            schema.fields = fields;
            let context = EvalContext {
                scope_columns: Some(&columns),
                ..scope.context
            };
            execution.schema(query, context, (!inputs.is_empty()).then_some(&schema))?;
        }
        return Ok(None);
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
                crate::bind::quantified_subquery_column_count(left.len())
            });
        }
        SubqueryMode::Exists { .. } => {
            // The ordinary binder has validated the projection. Existence only
            // consumes rows, and can discard an ordinary final projection.
            if keys.is_empty() || dependent.is_some() {
                plan.discard_existence_projection();
            }
            values.clear();
            literal_nulls.clear();
        }
        _ => {}
    }
    scope.admit_scoped_subquery(query, inputs)?;
    let dependency_width = slots.len();
    let mut args = Vec::with_capacity(dependency_width + left.len());
    if !slots.is_empty() {
        let (_, info) = compute_ranges_and_info(inputs);
        args.extend(slots.iter().map(|&slot| source_column(inputs, &info[slot])));
    }
    args.extend(left);
    let binding = SubqueryBinding {
        batch_filter: inputs.len() == 1
            && (matches!(mode, SubqueryMode::Exists { .. })
                || (is_in && query.limit.is_none() && query.offset.is_none())),
        check_scalar_before_case: matches!(mode, SubqueryMode::Scalar)
            && dependent
                .as_ref()
                .is_none_or(|plan| plan.check_scalar_before_case),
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
        if dependent.reuse_partitions
            && scope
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
    Ok(Some(slots))
}

pub(super) fn share_exists_candidates(predicates: &[Expr], scope: &mut SubqueryScope<'_>) {
    if scope.context.lock_trace.is_some()
        || scope.context.candidate_primary_in.is_some()
        || !scope.shared.view_stack.is_empty()
    {
        return;
    }
    #[cfg(test)]
    if crate::exec_guard::candidate_sharing_disabled() {
        return;
    }
    // Only a projection of unfiltered base columns has the same input
    // regardless of the alias used in the two query blocks.
    fn source(op: &PhysicalOp, slot: usize) -> Option<(&str, usize)> {
        match op {
            PhysicalOp::Project(p) => match p.exprs.get(slot)? {
                BoundExpr::Slot { slot, .. } => source(&p.input, slot.0 as usize),
                _ => None,
            },
            PhysicalOp::ColumnScan(scan)
                if scan.predicate.is_none()
                    && scan.prune.is_empty()
                    && scan.lookup.is_none()
                    && scan.ivfflat_query.is_none()
                    && scan.fulltext_filter.is_none()
                    && !scan.include_row_key =>
            {
                Some((&scan.table, scan.output_sources.get(slot)?.1))
            }
            _ => None,
        }
    }

    for pair in predicates.windows(2) {
        let (Some((first, args)), Some((second, other_args))) =
            (detached_probe(&pair[0]), detached_probe(&pair[1]))
        else {
            continue;
        };
        if first == second || args != other_args {
            continue;
        }
        let (a, b) = (&scope.plans[first], &scope.plans[second]);
        if !matches!(
            (&a.binding.mode, &b.binding.mode),
            (
                SubqueryMode::Exists { negated: false },
                SubqueryMode::Exists { negated: true }
            ) | (
                SubqueryMode::Exists { negated: true },
                SubqueryMode::Exists { negated: false }
            )
        ) {
            continue;
        }
        let (Some(a), Some(b)) = (&a.dependent, &b.dependent) else {
            continue;
        };
        if a.equality != b.equality
            || a.range != b.range
            || [a, b].iter().any(|p| {
                p.prefix.is_some()
                    || p.limit_zero
                    || !p.reuse_partitions
                    || p.charge_scans
                    || p.reuse_slot.is_some()
                    || p.candidate_peer.is_some()
                    || !p.right.subqueries.is_empty()
            })
        {
            continue;
        }
        let (small, wide, build) = if a.right.output_width <= b.right.output_width {
            (a, b, second)
        } else {
            (b, a, first)
        };
        if small.right.output_width == 0
            || (0..wide.right.output_width).any(|i| {
                let Some(column) = source(&wide.right.root, i) else {
                    return true;
                };
                i < small.right.output_width && source(&small.right.root, i) != Some(column)
            })
        {
            continue;
        }
        scope.plans[first]
            .dependent
            .as_mut()
            .unwrap()
            .candidate_peer = Some((second, build));
        scope.plans[second]
            .dependent
            .as_mut()
            .unwrap()
            .candidate_peer = Some((first, build));
    }
}

fn compile_row_integer_extrema(
    query: &Query,
    input: &ParsedSource,
    scope: &mut SubqueryScope<'_>,
) -> Result<Option<(SubqueryPlan, Vec<usize>)>> {
    if query.with.is_some() || query.order_by.is_some() || !crate::sql::is_multi(query) {
        return Ok(None);
    }
    let SetExpr::Select(select) = query.body.as_ref() else {
        return Ok(None);
    };
    let [SelectItem::UnnamedExpr(expr) | SelectItem::ExprWithAlias { expr, .. }] =
        select.projection.as_slice()
    else {
        return Ok(None);
    };
    let Some((function, [FunctionArg::Unnamed(FunctionArgExpr::Expr(argument))])) =
        simple_function_args(crate::bind::unparenthesized(expr))
    else {
        return Ok(None);
    };
    if function.name.0.len() != 1
        || !["min", "max"]
            .iter()
            .any(|name| function.name.0[0].value.eq_ignore_ascii_case(name))
        || crate::bind::columns::column_reference(argument).is_none()
    {
        return Ok(None);
    }
    let outer = std::slice::from_ref(input);
    let (ranges, info) = compute_ranges_and_info(outer);
    let Some(grouped) = compile_correlated_subquery(
        query,
        CorrelatedSubqueryMode::IntegerExtrema,
        outer,
        &ranges,
        &info,
        scope,
    )?
    else {
        return Ok(None);
    };
    let ((_, _, result), groups) = grouped.inner_info.split_last().expect("scalar output");
    let keys: Vec<_> = groups.iter().map(|(_, _, kind)| kind.clone()).collect();
    if grouped.corr_edges.len() != keys.len() {
        return Ok(None);
    }
    let mut slots = vec![None; keys.len()];
    for edge in grouped.corr_edges {
        if slots[edge.inner_global]
            .replace(edge.outer_global)
            .is_some()
        {
            return Ok(None);
        }
    }
    let Some(slots) = slots.into_iter().collect::<Option<Vec<_>>>() else {
        return Ok(None);
    };
    Ok(Some((
        SubqueryPlan {
            plan: PhysicalPlan {
                root: grouped.build_op,
                output_width: keys.len() + 1,
                subqueries: std::mem::take(&mut scope.plans),
                division_by_zero_is_error: scope.context.division_by_zero_is_error,
            },
            binding: SubqueryBinding {
                batch_filter: false,
                mode: SubqueryMode::Scalar,
                check_scalar_before_case: false,
                keys,
                values: vec![result.clone()],
                literal_nulls: vec![false],
                in_predicate: false,
                partition_slice: None,
            },
            shared: None,
            dependent: None,
        },
        slots,
    )))
}

// A slot-only input (for example INSERT VALUES) has no catalog relation.
// This factor carries its scope label only and never becomes a scan.
fn input_factor(alias: &str) -> TableFactor {
    TableFactor::Table {
        name: sqlparser::ast::ObjectName(vec![Ident::new(alias)]),
        alias: None,
        args: None,
        with_hints: Vec::new(),
        version: None,
        with_ordinality: false,
        partitions: Vec::new(),
        json_path: None,
    }
}

type BoundSubqueryQuery = (
    PhysicalPlan,
    Vec<crate::types::Field>,
    Vec<Kind>,
    Vec<usize>,
    Option<PartitionSlice>,
    Option<Box<DependentPlan>>,
    Vec<bool>,
);

fn bind_subquery_query(
    query: &Query,
    inputs: &[ParsedSource],
    scope: &mut SubqueryScope<'_>,
    mode: &SubqueryMode,
) -> Result<Option<BoundSubqueryQuery>> {
    if let Some((plan, schema, _, _, projections)) = scope.bind_independent(query)? {
        return Ok(Some((
            plan,
            schema.fields,
            Vec::new(),
            Vec::new(),
            None,
            None,
            projection_nulls(&projections),
        )));
    }
    if let Some(correlation) = simple_correlation(query, inputs, scope, mode)? {
        return Ok(scope.bind_independent(&correlation.query)?.map(
            |(plan, schema, _, _, projections)| {
                let literal_nulls = projection_nulls(&projections[correlation.keys.len()..]);
                (
                    plan,
                    schema.fields,
                    correlation.keys,
                    correlation.slots,
                    correlation.slice,
                    None,
                    literal_nulls,
                )
            },
        ));
    }
    let correlation = match dependent_correlation(query, inputs, scope, mode)? {
        Some(plan) => Some(plan),
        None => parameterized_query(query, inputs, scope)?,
    };
    Ok(correlation.map(
        |((plan, schema, _, _, projections), keys, slots, dependent)| {
            (
                plan,
                schema.fields,
                keys,
                slots,
                None,
                Some(Box::new(dependent)),
                projection_nulls(&projections),
            )
        },
    ))
}

pub(in crate::execute) fn projection_nulls(projections: &[Option<Expr>]) -> Vec<bool> {
    projections
        .iter()
        .map(|expr| expr.as_ref().is_some_and(crate::conditional::null_literal))
        .collect()
}

fn row_sources(
    outer: Option<&crate::types::Schema>,
    context: EvalContext<'_>,
) -> Option<(Vec<ParsedSource>, Vec<super::super::route::RowSlot>)> {
    // The caller may have projected or reordered its row. Preserve its physical
    // slots separately from the logical ranges used by the correlation binder.
    let mut inputs = Vec::new();
    let mut row_slots = Vec::new();
    for (scope_depth, (schema, columns)) in crate::context::scope_frames(context, outer).enumerate()
    {
        let Some(outer) = schema else {
            continue;
        };
        for group in columns.chunk_by(|a, b| a.qualifier == b.qualifier && a.origin == b.origin) {
            let first = &group[0];
            let alias = first.qualifier.as_deref().unwrap_or_default();
            let mut schema = crate::execute::schema(Vec::new());
            for column in group {
                let field = outer.fields.get(column.index)?;
                if field.name != column.storage_name {
                    return None;
                }
                let mut field = field.clone();
                field.name.clone_from(&column.name);
                schema.fields.push(field);
                row_slots.push(super::super::route::RowSlot {
                    depth: scope_depth,
                    index: column.index,
                });
            }
            inputs.push(ParsedSource {
                scope_depth,
                alias: alias.to_owned(),
                binding_factor: first
                    .origin
                    .as_deref()
                    .cloned()
                    .unwrap_or_else(|| input_factor(alias)),
                schema,
                column_labels: None,
                base_table: None,
                is_virtual_system: false,
                derived_op: None,
                est_rows: 1,
                join_type: JoinType::Inner,
                include_row_key: false,
            });
        }
    }
    Some((inputs, row_slots))
}

pub(in crate::execute) fn describe_subquery_for_row(
    query: &Query,
    outer: Option<&crate::types::Schema>,
    view: &View<'_>,
    context: EvalContext<'_>,
) -> Result<Option<(SubquerySchema, bool)>> {
    let Some((inputs, _)) = row_sources(outer, context) else {
        return Ok(None);
    };
    let mut shared = SharedCompile::default();
    let mut scope = SubqueryScope {
        shared: &mut shared,
        view,
        context: EvalContext {
            binding_only: true,
            ..context
        },
        cancel: context.cancel,
        plans: Vec::new(),
        dependent_builds: Vec::new(),
    };
    let mode = SubqueryMode::Compare {
        op: BinaryOperator::Eq,
        all: false,
        negated: false,
    };
    Ok(bind_subquery_query(query, &inputs, &mut scope, &mode)?.map(
        |(_, fields, keys, slots, _, dependent, literal_nulls)| {
            let mut schema = crate::execute::schema(Vec::new());
            schema.fields = fields
                .into_iter()
                .skip(if dependent.is_some() { 0 } else { keys.len() })
                .collect();
            (
                SubquerySchema {
                    schema,
                    literal_nulls,
                },
                !slots.is_empty(),
            )
        },
    ))
}

pub(in crate::execute) fn bind_subquery_for_row(
    mut expression: Expr,
    outer: Option<&crate::types::Schema>,
    view: &View<'_>,
    context: EvalContext<'_>,
    cancel: &AtomicBool,
) -> Result<Option<(SubqueryPlan, Vec<super::super::route::RowSlot>)>> {
    let Some((inputs, row_slots)) = row_sources(outer, context) else {
        return Ok(None);
    };
    let mut shared = SharedCompile::default();
    let mut scope = SubqueryScope {
        shared: &mut shared,
        view,
        context,
        cancel,
        plans: Vec::new(),
        dependent_builds: Vec::new(),
    };
    if let Expr::Subquery(query) = &expression {
        let query = crate::sql::subquery_body(query);
        if let [input] = inputs.as_slice()
            && let Some((plan, slots)) = compile_row_integer_extrema(query, input, &mut scope)?
        {
            return Ok(Some((
                plan,
                slots.into_iter().map(|slot| row_slots[slot]).collect(),
            )));
        }
    }
    let Some(slots) = detach_subquery(&mut expression, &mut scope, &inputs)? else {
        return Ok(None);
    };
    let Some(plan) = scope.plans.pop() else {
        return Ok(None);
    };
    Ok(Some((
        plan,
        slots.into_iter().map(|slot| row_slots[slot]).collect(),
    )))
}

fn repeatable_aggregate(function: &sqlparser::ast::Function) -> bool {
    function.name.0.len() == 1
        && ["count", "sum", "avg", "min", "max"]
            .iter()
            .any(|name| function.name.0[0].value.eq_ignore_ascii_case(name))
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
    slots: Vec<usize>,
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
        let outer_kind = &outer_info[outer_key].2;
        let kind = &source.schema.fields[inner_key].kind;
        if !supported_key_kind(kind) || !same_hash_domain(kind, outer_kind) {
            return Ok(None);
        }
        keys.push(kind.clone());
        projection.push(SelectItem::UnnamedExpr(column(source, inner_key)));
        outer_args.push(outer_key);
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
        slots: outer_args,
        slice,
    }))
}

type DependentCorrelation = (CompiledSelectPlan, Vec<Kind>, Vec<usize>, DependentPlan);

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

fn signed_bounds(kind: &Kind) -> Option<[i128; 2]> {
    let bits = match kind {
        Kind::Int => 64,
        Kind::Int32 | Kind::Int24 => 32,
        Kind::Int16 => 16,
        Kind::Int8 => 8,
        _ => return None,
    };
    let limit = 1i128 << (bits - 1);
    Some([-limit, limit - 1])
}

fn signed_expression_bounds(
    expr: &Expr,
    column_bounds: &impl Fn(&Expr) -> Option<[i128; 2]>,
) -> Option<[i128; 2]> {
    let expr = crate::bind::unparenthesized(expr);
    if let Some(bounds) = column_bounds(expr) {
        return Some(bounds);
    }
    let bounds = match expr {
        Expr::Value(Value::Number(value, false)) => {
            let value = i128::from(value.parse::<i64>().ok()?);
            [value, value]
        }
        Expr::UnaryOp {
            op: UnaryOperator::Minus,
            expr,
        } => {
            let [min, max] = signed_expression_bounds(expr, column_bounds)?;
            [-max, -min]
        }
        Expr::BinaryOp { left, op, right } => {
            let [lmin, lmax] = signed_expression_bounds(left, column_bounds)?;
            let [rmin, rmax] = signed_expression_bounds(right, column_bounds)?;
            match op {
                BinaryOperator::Plus => [lmin + rmin, lmax + rmax],
                BinaryOperator::Minus => [lmin - rmax, lmax - rmin],
                BinaryOperator::Multiply => {
                    let values = [lmin * rmin, lmin * rmax, lmax * rmin, lmax * rmax];
                    [*values.iter().min()?, *values.iter().max()?]
                }
                _ => return None,
            }
        }
        _ => return None,
    };
    bounds
        .iter()
        .all(|&n| i64::try_from(n).is_ok())
        .then_some(bounds)
}

fn safe_candidate_source(source: &ParsedSource) -> bool {
    fn safe_plan(plan: &super::super::physical::PhysicalPlan) -> bool {
        fn safe_input(op: &PhysicalOp) -> bool {
            match op {
                // Fused scan predicates only compare bound scalar columns
                // with constants validated when the scan program is built.
                PhysicalOp::ColumnScan(_) => true,
                PhysicalOp::Derived(derived) => safe_plan(&derived.plan),
                PhysicalOp::Spool(spool) => safe_plan(&spool.plan),
                PhysicalOp::Set(set) if set.operator == SetOperator::Union && set.all => {
                    [&set.left, &set.right]
                        .into_iter()
                        .all(|branch| branch.is_passthrough() && safe_plan(&branch.plan))
                }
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

fn total_local_join_predicate(
    predicate: &Expr,
    columns: &[(usize, usize, Kind)],
    tenant: u64,
) -> bool {
    let operand_kind = |expr: &Expr| {
        let expr = crate::bind::unparenthesized(expr);
        match expr {
            Expr::Value(Value::Null) => Some(None),
            Expr::Value(Value::SingleQuotedString(_)) => Some(Some(Kind::Text)),
            Expr::Value(Value::Number(value, false)) if value.parse::<i64>().is_ok() => {
                Some(Some(Kind::Int))
            }
            _ if u32::try_from(tenant).is_ok()
                && simple_function_args(expr).is_some_and(|(function, args)| {
                    function.name.0.len() == 1
                        && function.name.0[0].value.eq_ignore_ascii_case("current_account_id")
                        && args.is_empty()
                        && matches!(function.args, FunctionArguments::List(ref list) if list.duplicate_treatment.is_none())
                }) =>
            {
                Some(Some(Kind::Uint32))
            }
            _ => slot_index(expr).map(|slot| Some(columns[slot].2.clone())),
        }
    };
    let comparable = |left, right| match (operand_kind(left), operand_kind(right)) {
        (Some(Some(left)), Some(Some(right))) => {
            (left.is_integer() && right.is_integer()) || (left.is_text() && right.is_text())
        }
        (Some(None), Some(_)) | (Some(_), Some(None)) => true,
        _ => false,
    };
    match crate::bind::unparenthesized(predicate) {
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
        } => comparable(left, right),
        Expr::InList { expr, list, .. } => {
            !list.is_empty() && list.iter().all(|item| comparable(expr, item))
        }
        Expr::IsNull(expr) | Expr::IsNotNull(expr) => operand_kind(expr).is_some(),
        Expr::Value(Value::Boolean(_) | Value::Null) => true,
        _ => false,
    }
}

fn bind_candidate_join_conditions(
    tree: &JoinTree,
    on: &[Vec<Expr>],
    inputs: &[ParsedSource],
    ranges: &[std::ops::Range<usize>],
    columns: &[(usize, usize, Kind)],
    tenant: u64,
    slots: &mut BTreeSet<usize>,
) -> bool {
    let JoinTree::Join {
        node_id,
        left,
        right,
        left_start,
        right_start,
        right_end,
        ..
    } = tree
    else {
        return true;
    };
    let span = *left_start..*right_end;
    let mut has_key = false;
    for expr in &on[*node_id] {
        let mut bound = expr.clone();
        if !bind_correlated_expr(
            &mut bound,
            &inputs[span.clone()],
            &ranges[span.clone()],
            &[],
            &[],
            &mut false,
        ) || !total_local_join_predicate(&bound, columns, tenant)
            || !collect_slots(&bound, slots)
        {
            return false;
        }
        if let Expr::BinaryOp {
            left,
            op: BinaryOperator::Eq,
            right,
        } = &bound
            && let (Some(left), Some(right)) = (slot_index(left), slot_index(right))
        {
            has_key |= (columns[left].0 < *right_start) != (columns[right].0 < *right_start);
        }
    }
    has_key
        && [left, right].into_iter().all(|child| {
            bind_candidate_join_conditions(child, on, inputs, ranges, columns, tenant, slots)
        })
}

const CANDIDATE_ALIAS: &str = "__mors_candidates";

fn resolve_candidate_order(query: &mut Query) -> Result<()> {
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
}

struct CandidateDependencies<'s, 'a> {
    distinct: bool,
    scope: &'s mut SubqueryScope<'a>,
    inner: &'s [ParsedSource],
    inner_ranges: &'s [std::ops::Range<usize>],
    outer: &'s [ParsedSource],
    outer_ranges: &'s [std::ops::Range<usize>],
    nested: Vec<Vec<ParsedSource>>,
    query_depth: usize,
    inner_slots: BTreeSet<usize>,
    outer_slots: BTreeSet<usize>,
    reuse_partitions: bool,
}

fn nested_bindings_are_local(parsed: &super::select::ParsedSelect<'_>) -> bool {
    let select = parsed.select;
    let (ranges, _) = compute_ranges_and_info(&parsed.inputs);
    let local = |expr: &Expr| {
        !crate::bind::has_subquery(expr)
            && sqlparser::ast::visit_expressions(expr, |expr| {
                let Some(column) = crate::bind::columns::column_reference(expr) else {
                    return ControlFlow::Continue(());
                };
                if column.database.is_none()
                    && matches!(
                        resolve_in_scope(column.qualifier, column.column, &parsed.inputs, &ranges),
                        ColumnLookup::Found { .. }
                    )
                {
                    ControlFlow::Continue(())
                } else {
                    ControlFlow::Break(())
                }
            })
            .is_continue()
    };
    parsed.node_on_exprs.iter().flatten().all(local)
        && ((parsed.group_exprs.is_empty() && select.having.is_none())
            || (parsed.group_exprs.iter().all(local)
                && select.having.as_ref().is_none_or(local)
                && select.projection.iter().all(|item| match item {
                    SelectItem::UnnamedExpr(expr) | SelectItem::ExprWithAlias { expr, .. } => {
                        local(expr)
                    }
                    _ => false,
                })))
}

impl VisitorMut for CandidateDependencies<'_, '_> {
    type Break = Option<crate::types::Error>;

    fn pre_visit_query(&mut self, query: &mut Query) -> ControlFlow<Self::Break> {
        self.query_depth += 1;
        if self.query_depth == 1 {
            return ControlFlow::Continue(());
        }
        let SetExpr::Select(select) = query.body.as_ref() else {
            return ControlFlow::Break(None);
        };
        // A two-source inner join uses the same local scope as the enclosing
        // SELECT. More FROM items can introduce boundaries between ON clauses.
        let has_joins = select.from.iter().any(|source| !source.joins.is_empty());
        if query.with.is_some()
            || !matches!(&select.group_by,
                sqlparser::ast::GroupByExpr::Expressions(_, modifiers)
                    if modifiers.is_empty())
            || select.from.iter().any(|source| {
                !matches!(source.relation, TableFactor::Table { args: None, .. })
                    || source.joins.iter().any(|join| {
                        !matches!(join.relation, TableFactor::Table { args: None, .. })
                            || !matches!(
                                join.join_operator,
                                JoinOperator::Inner(JoinConstraint::On(_))
                            )
                    })
            })
        {
            return ControlFlow::Break(None);
        }
        if let Err(error) = resolve_candidate_order(query) {
            return ControlFlow::Break(Some(error));
        }
        let parsed = match parse_select_inputs(
            query,
            self.scope.shared,
            self.scope.view,
            self.scope.context,
            self.scope.cancel,
        ) {
            Ok(Some(parsed)) => parsed,
            Ok(None) => return ControlFlow::Break(None),
            Err(error) => return ControlFlow::Break(Some(error)),
        };
        if parsed.inputs.iter().any(|source| {
            source.base_table.is_none() || crate::schema::name_eq(&source.alias, CANDIDATE_ALIAS)
        }) {
            return ControlFlow::Break(None);
        }
        if (has_joins && parsed.inputs.len() != 2) || !nested_bindings_are_local(&parsed) {
            return ControlFlow::Break(None);
        }
        self.nested.push(parsed.inputs);
        ControlFlow::Continue(())
    }

    fn post_visit_query(&mut self, _: &mut Query) -> ControlFlow<Self::Break> {
        if self.query_depth > 1 {
            self.nested.pop();
        }
        self.query_depth -= 1;
        ControlFlow::Continue(())
    }

    fn pre_visit_expr(&mut self, expr: &mut Expr) -> ControlFlow<Self::Break> {
        if let Expr::Function(function) = expr {
            if function.over.is_some() {
                return ControlFlow::Break(None);
            }
            self.reuse_partitions &= repeatable_aggregate(function);
        }
        if !matches!(expr, Expr::Identifier(_) | Expr::CompoundIdentifier(_)) {
            return ControlFlow::Continue(());
        }
        let Some(reference) = crate::bind::columns::column_reference(expr) else {
            return ControlFlow::Break(None);
        };
        if reference.database.is_some() {
            return ControlFlow::Break(None);
        }
        for sources in self.nested.iter().rev() {
            match crate::bind::columns::resolve_column_slot(
                reference.qualifier,
                reference.column,
                sources
                    .iter()
                    .map(|source| (source.alias.as_str(), source.schema.fields.as_slice(), 0)),
            ) {
                ColumnLookup::Found { .. } => return ControlFlow::Continue(()),
                ColumnLookup::MissingInRelation | ColumnLookup::Ambiguous => {
                    return ControlFlow::Break(None);
                }
                ColumnLookup::NotFound => {}
            }
        }
        let resolve = |sources, ranges| {
            resolve_in_scope(reference.qualifier, reference.column, sources, ranges)
        };
        let (outer, slot) = match resolve(self.inner, self.inner_ranges) {
            ColumnLookup::Found { slot, .. } => (false, slot),
            ColumnLookup::MissingInRelation
                if !self.distinct
                    && !self
                        .scope
                        .context
                        .subqueries
                        .is_some_and(|s| s.is_view_definition()) =>
            {
                return ControlFlow::Break(None);
            }
            ColumnLookup::MissingInRelation => {
                // A visible local qualifier shadows outer relations. Diagnose
                // its field before checking DISTINCT projection membership.
                return ControlFlow::Break(Some(crate::types::Error::new(
                    20301,
                    "HY000",
                    format!(
                        "invalid input: column '{}' does not exist",
                        reference.column.value
                    ),
                )));
            }
            ColumnLookup::NotFound => match resolve(self.outer, self.outer_ranges) {
                ColumnLookup::Found { slot, .. } => (true, slot),
                _ => return ControlFlow::Break(None),
            },
            _ => return ControlFlow::Break(None),
        };
        if outer {
            self.outer_slots.insert(slot);
        } else {
            self.inner_slots.insert(slot);
        }
        let column = candidate_column(outer, slot);
        *expr = if self.nested.is_empty() {
            column
        } else {
            let Expr::Identifier(name) = column else {
                unreachable!()
            };
            Expr::CompoundIdentifier(vec![Ident::new(CANDIDATE_ALIAS), name])
        };
        ControlFlow::Continue(())
    }
}

pub(super) const PARAMETER_ALIAS: &str = "__mors_dependent_values";

pub(super) fn is_parameter_source(factor: &TableFactor) -> bool {
    matches!(factor, TableFactor::Table { name, alias: None, args: None, .. }
        if matches!(name.0.as_slice(), [id]
            if id.quote_style == Some('[') && id.value == PARAMETER_ALIAS))
}

fn rewrite_set_branch(
    branch: &mut SetExpr,
    outer: &[ParsedSource],
    outer_ranges: &[std::ops::Range<usize>],
    scope: &mut SubqueryScope<'_>,
    slots: &mut BTreeSet<usize>,
) -> Result<Option<()>> {
    match branch {
        SetExpr::SetOperation { left, right, .. } => {
            if rewrite_set_branch(left, outer, outer_ranges, scope, slots)?.is_none() {
                return Ok(None);
            }
            return rewrite_set_branch(right, outer, outer_ranges, scope, slots);
        }
        SetExpr::Query(query) if query.with.is_none() => {
            return rewrite_set_branch(&mut query.body, outer, outer_ranges, scope, slots);
        }
        _ => {}
    }
    let mut block = crate::sql::bare_query(branch.clone());
    let SetExpr::Select(select) = block.body.as_ref() else {
        return Ok(None);
    };
    if select.from.iter().any(|item| {
        let supported_source = |relation: &TableFactor| {
            matches!(
                relation,
                TableFactor::Table { args: None, .. } | TableFactor::Derived { lateral: false, .. }
            )
        };
        item.joins.len() > 1
            || !supported_source(&item.relation)
            || item.joins.iter().any(|join| {
                !supported_source(&join.relation)
                    || !matches!(
                        join.join_operator,
                        JoinOperator::Inner(JoinConstraint::On(_)) | JoinOperator::CrossJoin
                    )
            })
    }) || crate::bind::has_subquery(select.as_ref())
    {
        return Ok(None);
    }
    let Some(parsed) = parse_select_inputs(
        &block,
        scope.shared,
        scope.view,
        scope.context,
        scope.cancel,
    )?
    else {
        return Ok(None);
    };
    if parsed.inputs.iter().any(|source| {
        !safe_candidate_source(source) || crate::schema::name_eq(&source.alias, PARAMETER_ALIAS)
    }) {
        return Ok(None);
    }
    if (!parsed.group_exprs.is_empty() || select.having.is_some())
        && !nested_bindings_are_local(&parsed)
    {
        let (local_ranges, _) = compute_ranges_and_info(&parsed.inputs);
        let uses_outer_aggregate = |expr: &Expr| {
            !crate::bind::has_subquery(expr)
                && sqlparser::ast::visit_expressions(expr, |node| {
                    if crate::aggregate::core::aggregate(node) {
                        let mut bound = node.clone();
                        let mut captures_outer = false;
                        if bind_correlated_expr(
                            &mut bound,
                            &parsed.inputs,
                            &local_ranges,
                            outer,
                            outer_ranges,
                            &mut captures_outer,
                        ) && captures_outer
                        {
                            return ControlFlow::Break(());
                        }
                    }
                    ControlFlow::Continue(())
                })
                .is_break()
        };
        // Parameterizing a grouped block cannot change which query owns
        // an aggregate over an enclosing query's columns.
        if select
            .having
            .iter()
            .chain(select.projection.iter().filter_map(|item| match item {
                SelectItem::UnnamedExpr(expr) | SelectItem::ExprWithAlias { expr, .. } => {
                    Some(expr)
                }
                _ => None,
            }))
            .any(uses_outer_aggregate)
        {
            return Err(crate::types::Error::unsupported(
                "correlated references at this query stage are not implemented",
            ));
        }
        return Ok(None);
    }
    if parsed
        .inputs
        .iter()
        .flat_map(|source| &source.schema.fields)
        .any(|field| {
            field
                .name
                .to_ascii_lowercase()
                .starts_with("__mors_candidate_out_")
        })
    {
        return Ok(None);
    }
    let mut projection = expand_select_wildcards(&select.projection, &parsed, scope.view, false)?;
    let mut selection = select.selection.clone();
    let (local_ranges, _) = compute_ranges_and_info(&parsed.inputs);
    let resolve = |expr: &Expr, local: std::ops::Range<usize>| {
        let Some(column) = crate::bind::columns::column_reference(expr) else {
            return Ok(None);
        };
        if column.database.is_some() {
            return Err(());
        }
        match resolve_in_scope(
            column.qualifier,
            column.column,
            &parsed.inputs[local.clone()],
            &local_ranges[local],
        ) {
            ColumnLookup::Found { .. } => Ok(None),
            ColumnLookup::NotFound => {
                match resolve_in_scope(column.qualifier, column.column, outer, outer_ranges) {
                    ColumnLookup::Found { slot, .. } => Ok(Some(slot)),
                    _ => Err(()),
                }
            }
            _ => Err(()),
        }
    };
    if sqlparser::ast::visit_expressions(&projection, |expr| {
        match resolve(expr, 0..parsed.inputs.len()) {
            Ok(None) => ControlFlow::Continue(()),
            _ => ControlFlow::Break(()),
        }
    })
    .is_break()
    {
        return Ok(None);
    }
    let mut bind = |predicate: &mut Expr, local: std::ops::Range<usize>| {
        sqlparser::ast::visit_expressions_mut(predicate, |expr| {
            match resolve(expr, local.clone()) {
                Ok(Some(slot)) => {
                    slots.insert(slot);
                    let Expr::Identifier(name) = candidate_column(true, slot) else {
                        unreachable!()
                    };
                    *expr = Expr::CompoundIdentifier(vec![Ident::new(PARAMETER_ALIAS), name]);
                    ControlFlow::Continue(())
                }
                Ok(None) => ControlFlow::Continue(()),
                Err(()) => ControlFlow::Break(()),
            }
        })
        .is_continue()
    };
    if selection
        .as_mut()
        .is_some_and(|expr| !bind(expr, 0..parsed.inputs.len()))
    {
        return Ok(None);
    }
    // An INNER JOIN sees only its own operands and the enclosing scopes.
    // Resolve before moving the predicate into the parameterized filter.
    let mut from = select.from.clone();
    let mut start = 0;
    let mut filters = Vec::new();
    for item in &mut from {
        let mut end = start + 1;
        for join in &mut item.joins {
            end += 1;
            if let JoinOperator::Inner(JoinConstraint::On(expr)) = &mut join.join_operator {
                if !bind(expr, start..end) {
                    return Ok(None);
                }
                filters.push(expr.clone());
                join.join_operator = JoinOperator::CrossJoin;
            }
        }
        start = end;
    }
    filters.extend(selection);
    let SetExpr::Select(select) = block.body.as_mut() else {
        unreachable!()
    };
    select.projection.clear();
    select.projection.append(&mut projection);
    select.selection = combine_conjuncts(filters);
    select.from = from;
    select.from.insert(
        0,
        sqlparser::ast::TableWithJoins {
            relation: TableFactor::Table {
                name: sqlparser::ast::ObjectName(vec![Ident::with_quote('[', PARAMETER_ALIAS)]),
                alias: None,
                args: None,
                with_hints: Vec::new(),
                version: None,
                with_ordinality: false,
                partitions: Vec::new(),
                json_path: None,
            },
            joins: Vec::new(),
        },
    );
    *branch = *block.body;
    Ok(Some(()))
}

fn parameterized_query(
    query: &Query,
    outer: &[ParsedSource],
    scope: &mut SubqueryScope<'_>,
) -> Result<Option<DependentCorrelation>> {
    if outer.is_empty()
        || query.with.is_some()
        || scope.context.lock_trace.is_some()
        || scope.shared.parameter_source.is_some()
    {
        return Ok(None);
    }
    let mut candidate = query.clone();
    let (outer_ranges, outer_info) = compute_ranges_and_info(outer);
    let reuse_partitions = sqlparser::ast::visit_expressions(query, |expr| match expr {
        Expr::Function(f) if repeatable_aggregate(f) => ControlFlow::Continue(()),
        Expr::Function(_) | Expr::IntroducedString { .. } => ControlFlow::Break(()),
        Expr::Identifier(id) if crate::bind::is_unquoted_variable(id) => ControlFlow::Break(()),
        Expr::CompoundIdentifier(ids) if ids.iter().any(crate::bind::is_unquoted_variable) => {
            ControlFlow::Break(())
        }
        _ => ControlFlow::Continue(()),
    })
    .is_continue();
    let mut slots = BTreeSet::new();
    {
        let branch = candidate.body.as_mut();
        if rewrite_set_branch(branch, outer, &outer_ranges, scope, &mut slots)?.is_none() {
            return Ok(None);
        }
    }
    if slots.is_empty() {
        return Ok(None);
    }
    let keys: Vec<_> = slots
        .iter()
        .map(|&slot| outer_info[slot].2.clone())
        .collect();
    if keys.iter().any(|kind| !supported_key_kind(kind)) {
        return Ok(None);
    }
    let mut schema = crate::execute::schema(keys.clone());
    for (field, slot) in schema.fields.iter_mut().zip(slots.iter().copied()) {
        let Expr::Identifier(name) = candidate_column(true, slot) else {
            unreachable!()
        };
        field.name = name.value;
    }
    scope.shared.parameter_source = Some(schema.clone());
    let compiled = scope.bind_independent(&candidate);
    scope.shared.parameter_source = None;
    let Some(compiled) = compiled? else {
        return Ok(None);
    };
    let limit_zero = matches!(&compiled.0.root, PhysicalOp::Limit(limit) if limit.limit == Some(0));
    Ok(Some((
        compiled,
        keys,
        slots.iter().copied().collect(),
        DependentPlan {
            reuse_slot: None,
            candidate_peer: None,
            reuse_partitions,
            check_scalar_before_case: false,
            limit_zero,
            right: super::super::physical::PhysicalPlan {
                root: PhysicalOp::OneRow,
                output_width: 1,
                subqueries: Vec::new(),
                division_by_zero_is_error: false,
            },
            schema,
            equality: Vec::new(),
            range: None,
            prefix: None,
            charge_scans: true,
        },
    )))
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
    if outer.is_empty() || query.with.is_some() || scope.context.lock_trace.is_some() {
        return Ok(None);
    }
    let Some(parsed) =
        parse_select_inputs(query, scope.shared, scope.view, scope.context, scope.cancel)?
    else {
        return Ok(None);
    };
    if crate::series::is_apply(query) || !parsed.merged_using_exprs.is_empty() {
        return Ok(None);
    }
    let inner = &parsed.inputs;
    let mut catalogs = Vec::new();
    for (index, source) in inner.iter().enumerate() {
        if source.is_virtual_system
            && let Some(table) = &source.base_table
            && let Some(catalog) = scope.view.virtual_system_table(table)?
            && catalog.snapshot_metadata()
        {
            catalogs.push((index, catalog));
        } else if !safe_candidate_source(source) {
            return Ok(None);
        }
    }
    let (inner_ranges, inner_info) = compute_ranges_and_info(inner);
    let has_cross_join = parsed
        .node_on_exprs
        .iter()
        .filter(|on| !on.is_empty())
        .count()
        != inner.len().saturating_sub(1);
    let has_additional_on = parsed.node_on_exprs.iter().flatten().any(|on| {
        let Expr::BinaryOp {
            left,
            op: BinaryOperator::Eq,
            right,
        } = crate::bind::unparenthesized(on)
        else {
            return true;
        };
        crate::bind::columns::column_reference(left).is_none()
            || crate::bind::columns::column_reference(right).is_none()
    });
    if has_cross_join && parsed.has_outer_join {
        return Ok(None);
    }
    let mut on_slots = BTreeSet::new();
    if (has_additional_on || !catalogs.is_empty())
        && (parsed.has_outer_join
            || has_cross_join
            || inner.len() < 2
            || !matches!(mode, SubqueryMode::Scalar | SubqueryMode::Exists { .. })
            || outer.iter().any(|source| source.scope_depth != 0)
            || crate::bind::has_subquery(query)
            || scope.context.tenant != scope.view.tenant()
            || !parsed.join_tree.as_ref().is_some_and(|tree| {
                bind_candidate_join_conditions(
                    tree,
                    &parsed.node_on_exprs,
                    inner,
                    &inner_ranges,
                    &inner_info,
                    scope.context.tenant,
                    &mut on_slots,
                )
            }))
    {
        return Ok(None);
    }
    let (outer_ranges, outer_info) = compute_ranges_and_info(outer);
    // Projection-only capture must not give a new aggregate owner to an
    // expression such as HAVING SUM(outer_column) = inner_column.
    if select.selection.is_none()
        && (select.having.as_ref().is_some_and(contains_aggregate)
            || select.projection.iter().any(|item| match item {
                SelectItem::UnnamedExpr(expr) | SelectItem::ExprWithAlias { expr, .. } => {
                    contains_aggregate(expr)
                }
                _ => false,
            }))
    {
        return Ok(None);
    }
    let mut predicates = Vec::new();
    if let Some(selection) = &select.selection {
        split_conjuncts(selection, &mut predicates);
    }
    let predicate_count = predicates.len();
    let local_kind = |expr: &Expr| slot_index(expr).map(|slot| &inner_info[slot].2);
    let outer_kind = |expr: &Expr| outer_slot_index(expr).map(|slot| &outer_info[slot].2);
    let local_bounds = |expr: &Expr| local_kind(expr).and_then(signed_bounds);
    let either_kind = |expr: &Expr| local_kind(expr).or_else(|| outer_kind(expr));
    let either_bounds = |expr: &Expr| either_kind(expr).and_then(signed_bounds);
    let mut check_scalar_before_case = predicate_count > 0
        && parsed.limit.is_none_or(|limit| limit > 1)
        && parsed.group_exprs.is_empty()
        && select.having.is_none()
        && query.order_by.is_none()
        && select.projection.iter().all(|item| {
            safe_exists_projection_item(item, inner, &inner_ranges, outer, &outer_ranges)
        });
    let binds_edge = |expr: &Expr| {
        let Expr::BinaryOp {
            left,
            op: BinaryOperator::Eq,
            right,
        } = crate::bind::unparenthesized(expr)
        else {
            return None;
        };
        let left = slot_index(left)?;
        let right = slot_index(right)?;
        let (left_table, _, left_kind) = &inner_info[left];
        let (right_table, _, right_kind) = &inner_info[right];
        if left_table == right_table || !same_hash_domain(left_kind, right_kind) {
            return None;
        }
        Some((*left_table, *right_table))
    };
    let mut local_join_edges = Vec::new();
    let mut local_join_predicates = Vec::new();
    let mut safe_to_filter_candidates = true;
    if has_cross_join {
        for on in parsed.node_on_exprs.iter().flatten() {
            let mut bound = on.clone();
            if bind_correlated_expr(
                &mut bound,
                inner,
                &inner_ranges,
                outer,
                &outer_ranges,
                &mut false,
            ) && let Some(edge) = binds_edge(&bound)
            {
                local_join_edges.push(edge);
            }
        }
    }
    let mut equality = Vec::new();
    let mut expression_equality = None;
    let mut range = None;
    let mut has_ordered_comparison = false;
    let mut used_outer = false;
    let mut has_unindexed_filter = false;
    let has_nested_filter = select
        .selection
        .as_ref()
        .is_some_and(crate::bind::has_subquery);
    for mut predicate in predicates {
        let original = predicate.clone();
        if !bind_correlated_expr(
            &mut predicate,
            inner,
            &inner_ranges,
            outer,
            &outer_ranges,
            &mut used_outer,
        ) {
            if has_nested_filter {
                check_scalar_before_case = false;
                safe_to_filter_candidates = false;
                continue;
            }
            return Ok(None);
        }
        let Expr::BinaryOp { left, op, right } = crate::bind::unparenthesized(&predicate) else {
            let mut inner_slots = BTreeSet::new();
            let mut outer_slots = BTreeSet::new();
            has_unindexed_filter |=
                collect_slots_with(&predicate, &mut inner_slots, Some(&mut outer_slots))
                    && !inner_slots.is_empty()
                    && !outer_slots.is_empty();
            check_scalar_before_case = false;
            safe_to_filter_candidates = false;
            continue;
        };
        let comparison = matches!(
            op,
            BinaryOperator::Eq
                | BinaryOperator::NotEq
                | BinaryOperator::Lt
                | BinaryOperator::LtEq
                | BinaryOperator::Gt
                | BinaryOperator::GtEq
        );
        let domains = either_kind(left).zip(either_kind(right));
        let total_comparison = comparison
            && (domains.is_some_and(|(left, right)| same_hash_domain(left, right))
                || (signed_expression_bounds(left, &either_bounds).is_some()
                    && signed_expression_bounds(right, &either_bounds).is_some()));
        check_scalar_before_case &= total_comparison;
        safe_to_filter_candidates &= total_comparison
            || (comparison
                && domains.is_some_and(|(left, right)| RangeKey::scale_for(left, right).is_some()));
        if has_cross_join && let Some(edge) = binds_edge(&predicate) {
            local_join_edges.push(edge);
            local_join_predicates.push(original.clone());
        }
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
                _ => {
                    if predicate_count == 1
                        && *op == BinaryOperator::Eq
                        && let Expr::BinaryOp {
                            left: original_left,
                            right: original_right,
                            ..
                        } = crate::bind::unparenthesized(&original)
                    {
                        expression_equality =
                            [(left, right, original_left), (right, left, original_right)]
                                .into_iter()
                                .find_map(|(expression, key, original)| {
                                    let key = outer_slot_index(key)?;
                                    signed_bounds(&outer_info[key].2)?;
                                    signed_expression_bounds(expression, &local_bounds)?;
                                    Some((original.as_ref().clone(), key))
                                });
                    }
                    if matches!(
                        op,
                        BinaryOperator::Eq
                            | BinaryOperator::NotEq
                            | BinaryOperator::Lt
                            | BinaryOperator::LtEq
                            | BinaryOperator::Gt
                            | BinaryOperator::GtEq
                            | BinaryOperator::Or
                    ) {
                        let mut inner_slots = BTreeSet::new();
                        let mut outer_slots = BTreeSet::new();
                        collect_slots_with(&predicate, &mut inner_slots, Some(&mut outer_slots));
                        has_unindexed_filter |= !inner_slots.is_empty() && !outer_slots.is_empty();
                    }
                    continue;
                }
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
        } else if (ordered || op == BinaryOperator::Eq)
            && range.as_ref().is_none_or(|range: &RangeKey| {
                op == BinaryOperator::Eq && range.op != BinaryOperator::Eq
                    || range.op == BinaryOperator::NotEq && op != BinaryOperator::NotEq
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
    let column_comparison = !equality.is_empty() || range.is_some() || has_ordered_comparison;
    let mut needs_cross_lookup = has_cross_join;
    if has_cross_join && safe_to_filter_candidates {
        let mut connected = BTreeSet::from([0]);
        loop {
            let previous = connected.len();
            for &(left, right) in &local_join_edges {
                if connected.contains(&left) || connected.contains(&right) {
                    connected.extend([left, right]);
                }
            }
            if connected.len() == previous {
                break;
            }
        }
        needs_cross_lookup = connected.len() != inner.len();
    }
    if needs_cross_lookup
        && (inner.len() != 2 || equality.is_empty() || equality.len() != predicate_count)
    {
        return Ok(None);
    }
    if used_outer && !column_comparison && !has_unindexed_filter && !has_nested_filter {
        return Ok(None);
    }
    // Expression comparisons without an index run in the candidate SELECT.
    // This keeps fallible arithmetic in the partition that consumes it.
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
    candidate_select.projection =
        expand_select_wildcards(&candidate_select.projection, &parsed, scope.view, false)?;
    let mut logical = if let Some(sources) = group_sources {
        let mut logical = candidate.clone();
        let SetExpr::Select(select) = logical.body.as_mut() else {
            unreachable!()
        };
        select.projection =
            expand_select_wildcards(&sources.projection, &parsed, scope.view, false)?;
        select.group_by.clone_from(&sources.group_by);
        select.having.clone_from(&sources.having);
        logical.order_by.clone_from(&sources.order_by);
        Some(logical)
    } else {
        None
    };
    resolve_candidate_order(&mut candidate)?;
    if let Some(logical) = &mut logical {
        resolve_candidate_order(logical)?;
    }
    let mut rewrite = CandidateDependencies {
        distinct: matches!(candidate.body.as_ref(), SetExpr::Select(select) if select.distinct.is_some()),
        scope,
        inner,
        inner_ranges: &inner_ranges,
        outer,
        outer_ranges: &outer_ranges,
        nested: Vec::new(),
        query_depth: 0,
        inner_slots: BTreeSet::new(),
        outer_slots: BTreeSet::new(),
        reuse_partitions: true,
    };
    for query in std::iter::once(&mut candidate).chain(logical.as_mut()) {
        match query.visit(&mut rewrite) {
            ControlFlow::Continue(()) => {}
            ControlFlow::Break(None) => return Ok(None),
            ControlFlow::Break(Some(error)) => return Err(error),
        }
    }
    let CandidateDependencies {
        inner_slots,
        outer_slots,
        reuse_partitions,
        ..
    } = rewrite;
    if outer_slots.is_empty() {
        return Ok(None);
    }
    if inner_slots.iter().chain(&on_slots).any(|&slot| {
        let (source, column, _) = inner_info[slot];
        catalogs
            .iter()
            .any(|&(index, catalog): &(usize, SystemTable)| {
                index == source && !catalog.snapshot_metadata_column(column)
            })
    }) {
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
    right_select.selection = if needs_cross_lookup {
        None
    } else {
        combine_conjuncts(local_join_predicates)
    };
    right_select.group_by = sqlparser::ast::GroupByExpr::Expressions(Vec::new(), Vec::new());
    right_select.having = None;
    right_select.distinct = None;
    right_select.projection = inner_slots
        .iter()
        .map(|&slot| SelectItem::UnnamedExpr(source_column(inner, &inner_info[slot])))
        .collect();
    let carries_only_cardinality = right_select.projection.is_empty();
    if carries_only_cardinality {
        right_select
            .projection
            .push(SelectItem::UnnamedExpr(Expr::Value(Value::Number(
                "1".into(),
                false,
            ))));
    }
    let expression_equality = expression_equality.map(|(expression, dependency)| {
        let slot = right_select.projection.len();
        right_select
            .projection
            .push(SelectItem::UnnamedExpr(expression));
        (slot, dependency)
    });
    let Some((right, right_schema, _, _, _)) = scope.bind_independent(&right)? else {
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
            .take(right_schema.fields.len() - usize::from(expression_equality.is_some()))
            .map(|f| f.kind.clone())
            .chain(keys.iter().cloned())
            .collect(),
    );
    for (field, (outer, slot)) in schema
        .fields
        .iter_mut()
        .skip(usize::from(carries_only_cardinality))
        .zip(
            inner_slots
                .iter()
                .map(|&i| (false, i))
                .chain(outer_slots.iter().map(|&i| (true, i))),
        )
    {
        let Expr::Identifier(name) = candidate_column(outer, slot) else {
            unreachable!()
        };
        field.name = name.value;
    }
    let column_labels = carries_only_cardinality
        .then(|| right_schema.fields[0].name.clone())
        .into_iter()
        .chain(
            inner_slots
                .iter()
                .map(|&slot| source_column(inner, &inner_info[slot]).to_string()),
        )
        .chain(
            outer_slots
                .iter()
                .map(|&slot| source_column(outer, &outer_info[slot]).to_string()),
        )
        .collect();
    let alias = CANDIDATE_ALIAS;
    let source = ParsedSource {
        scope_depth: 0,
        alias: alias.to_owned(),
        binding_factor: input_factor(alias),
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
    let compiled = compile_select_input(
        &candidate,
        scope.shared,
        scope.view,
        EvalContext {
            group_bindings: rewritten_bindings.as_ref(),
            ..scope.context
        },
        scope.cancel,
        Some(source),
    );
    let Some(plan) = compiled? else {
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
    let prefix = inner.iter().zip(&inner_ranges).find_map(|(source, slots)| {
        if inner.len() != 1 && (!needs_cross_lookup || source.base_table.is_none()) {
            return None;
        }
        let fields: Vec<_> = source
            .schema
            .primary
            .iter()
            .map_while(|&primary| {
                let field = &source.schema.fields[primary];
                let &(_, dependency) = equality.iter().find(|&&(slot, dep)| {
                    let outer = &outer_info[dep].2;
                    slot == slots.start + primary
                        && ((field.kind.is_integer() && outer.is_integer())
                            || (matches!(field.kind, Kind::Varchar(_)) && &field.kind == outer))
                })?;
                Some((argument_position(dependency), field.clone()))
            })
            .collect();
        if fields.is_empty() || (needs_cross_lookup && fields.len() != source.schema.primary.len())
        {
            return None;
        }
        let first = slots.start + source.schema.primary[0];
        super::select::trace_output_scan(&right.root, input_position(first), scope.view).map(
            |target| PrefixProbe {
                scan_id: target.scan_id,
                fields,
            },
        )
    });
    if needs_cross_lookup && prefix.is_none() {
        return Ok(None);
    }
    Ok(Some((
        plan,
        keys,
        outer_slots.iter().copied().collect(),
        DependentPlan {
            charge_scans: false,
            reuse_slot: None,
            candidate_peer: None,
            reuse_partitions,
            check_scalar_before_case: check_scalar_before_case && reuse_partitions,
            limit_zero: parsed.limit == Some(0),
            right,
            schema,
            equality: equality
                .into_iter()
                .map(|(inner, outer)| (input_position(inner), argument_position(outer)))
                .chain(expression_equality.map(|(slot, outer)| (slot, argument_position(outer))))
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
                if let FallbackSource::Expression(expr) = src {
                    remap_expr_subquery_indices(expr, offset);
                }
            }
        }
        BoundExpr::PredicateValue {
            predicate: pred, ..
        } => {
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
    IntegerExtrema,
}

pub(super) fn resolve_in_scope(
    qualifier: Option<&Ident>,
    column: &Ident,
    inputs: &[ParsedSource],
    ranges: &[std::ops::Range<usize>],
) -> ColumnLookup {
    // Search the nearest block first. A shadowing relation with a missing
    // field is a binding error, not a reference to a more distant relation.
    let mut start = 0;
    for frame in inputs.chunk_by(|a, b| a.scope_depth == b.scope_depth) {
        let found = crate::bind::columns::resolve_column_slot(
            qualifier,
            column,
            frame.iter().zip(&ranges[start..]).map(|(source, range)| {
                (
                    source.alias.as_str(),
                    source.schema.fields.as_slice(),
                    range.start,
                )
            }),
        );
        match found {
            ColumnLookup::Found { slot, relation } => {
                return ColumnLookup::Found {
                    slot,
                    relation: start + relation,
                };
            }
            ColumnLookup::NotFound => start += frame.len(),
            other => return other,
        }
    }
    ColumnLookup::NotFound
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
            let Some(reference) = crate::bind::columns::column_reference(expr) else {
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
    let integer_extrema = matches!(mode, CorrelatedSubqueryMode::IntegerExtrema);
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
        || (integer_extrema
            && inner_parsed
                .inputs
                .iter()
                .any(|input| input.base_table.is_none() || input.is_virtual_system))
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
        CorrelatedSubqueryMode::ScalarAgg | CorrelatedSubqueryMode::IntegerExtrema => {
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
            if integer_extrema
                && (proj_slots.len() != 1
                    || !inner_global_info[*proj_slots.first().expect("local extrema column")]
                        .2
                        .is_integer())
            {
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
        if integer_extrema {
            let integer = |operand: &Expr| {
                let operand = crate::bind::unparenthesized(operand);
                slot_index(operand).is_some_and(|slot| inner_global_info[slot].2.is_integer())
                    || outer_slot_index(operand).is_some_and(|slot| outer_info[slot].2.is_integer())
                    || matches!(operand, Expr::Value(Value::Number(value, _))
                        if value.parse::<i64>().is_ok())
            };
            if !matches!(crate::bind::unparenthesized(&conjunct),
                Expr::BinaryOp { left, op: BinaryOperator::Eq, right }
                    if integer(left) && integer(right))
            {
                return Ok(None);
            }
        }
        if !used_outer {
            let mut inner_scope = SubqueryScope {
                shared: scope.shared,
                view: scope.view,
                context: scope.context,
                cancel: scope.cancel,
                plans: inner_plans,
                dependent_builds: Vec::new(),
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
        if matches!(
            mode,
            CorrelatedSubqueryMode::ScalarAgg | CorrelatedSubqueryMode::IntegerExtrema
        ) {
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
        context: scope.context,
        subqueries: &bindings,
        fulltext_sources: &[],
        binding_complete: false,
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

    if integer_extrema && !inner_join_plan.connected {
        return Ok(None);
    }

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
        projections: Vec::new(),
        select_names: Vec::new(),
        group_range: 0..0,
        having_index: None,
        order_range: 0..0,
        order_specs: Vec::new(),
        explicit_order: false,
        filter_fulltext_projection: false,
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
        CorrelatedSubqueryMode::ScalarAgg | CorrelatedSubqueryMode::IntegerExtrema => {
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
                json_distinct: false,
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
                        split_count: None,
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
            if let Some(dependent) = &mut plan.dependent {
                if let Some(slot) = &mut dependent.reuse_slot {
                    *slot += offset;
                }
                if let Some((peer, build)) = &mut dependent.candidate_peer {
                    *peer += offset;
                    *build += offset;
                }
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
