use std::collections::{BTreeSet, HashMap};

use sqlparser::ast::{BinaryOperator, Expr, Value};

use super::{
    TableMask,
    expr::{
        CompileEnv, collect_slots, collect_slots_with, combine_conjuncts, combine_disjuncts,
        compile_bound_predicate, compile_bound_predicate_with_custom, leaf_selectivity,
        outer_slot_index, remap_expr_to_local, slot_index, slot_lookup_map, split_conjuncts,
        split_disjuncts,
    },
    join_order,
    logical::{BoundJoin, BoundScan, JoinCondition, LogicalPlan},
    source::{
        BoundClauses, CorrelatedJoinSpec, JoinTree, ParsedSelect, ParsedSource,
        trace_output_runtime_target,
    },
};
use crate::{
    batch::SlotId,
    execute::{
        join::supports_key_pair,
        plan::{JoinOutputSlot, JoinType, ScanLookup},
    },
    query::ParallelPredicate,
    storage::{View, column_engine_read::PruneOp},
    types::{Kind, Result},
};

pub(super) struct JoinEdge {
    pub(super) left_table: usize,
    pub(super) left_col: usize,
    pub(super) left_global: usize,
    pub(super) right_table: usize,
    pub(super) right_col: usize,
    pub(super) right_global: usize,
}

pub(super) fn expand_where_conjunct(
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
    if branches.iter().any(crate::expr::contains_volatile_scalar) {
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
        if in_all
            && !crate::expr::contains_volatile_scalar(candidate)
            && !lifted.contains(candidate)
        {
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
                && !out.iter().any(|existing| existing == &disj)
            {
                out.push(disj);
            }
        }
    }
    out
}

pub(super) struct PredicatePlan {
    pub(super) leaf_predicates: Vec<Vec<Expr>>,
    pub(super) join_edges: Vec<JoinEdge>,
    pub(super) residuals: Vec<(TableMask, Expr, BTreeSet<usize>)>,
}

pub(super) fn predicate_slot_mask(
    slots: &BTreeSet<usize>,
    table_count: usize,
    global_info: &[(usize, usize, Kind)],
    corr_joins: &[CorrelatedJoinSpec],
) -> Option<(TableMask, bool)> {
    let mut mask = TableMask::default();
    let mut has_synthetic = false;
    for &slot in slots {
        let &(t, syn_col, _) = global_info.get(slot)?;
        if t >= table_count {
            has_synthetic = true;
            mask.union_with(&corr_joins.get(syn_col)?.req_outer_mask);
        } else {
            mask.insert(t);
        }
    }
    Some((mask, has_synthetic))
}

pub(super) fn movable_join_predicate(
    expr: &Expr,
    global_info: &[(usize, usize, Kind)],
    cenv: &CompileEnv<'_>,
) -> bool {
    if crate::expr::contains_volatile_scalar(expr) {
        return false;
    }
    let slot_lookup = |index: usize| {
        let (_, _, kind) = global_info.get(index)?;
        Some((SlotId(u16::try_from(index).ok()?), kind.clone()))
    };
    compile_bound_predicate(expr, &slot_lookup, cenv)
        .is_ok_and(|predicate| predicate.is_some_and(|bound| bound.is_infallible_for_pushdown()))
}

// Keep the existing scan work-limit semantics for a single-source dynamic
// text pattern in WHERE, including its interaction with candidate pruning.
pub(super) fn join_where_like_guard(expr: &Expr, global_info: &[(usize, usize, Kind)]) -> bool {
    let Expr::Like {
        expr: value,
        pattern,
        any: false,
        escape_char: None,
        ..
    } = crate::bind::unparenthesized(expr)
    else {
        return false;
    };
    let text_source = |expr: &Expr| {
        let (source, _, kind) = global_info.get(slot_index(expr)?)?;
        kind.is_text().then_some(*source)
    };
    text_source(value).is_some_and(|source| text_source(pattern) == Some(source))
}

pub(super) fn classify_inner_predicates(
    predicates: &[Expr],
    table_count: usize,
    global_info: &[(usize, usize, Kind)],
    corr_joins: &[CorrelatedJoinSpec],
    cenv: &CompileEnv<'_>,
) -> Option<PredicatePlan> {
    let mut expanded = Vec::with_capacity(predicates.len());
    for pred in predicates {
        let movable = movable_join_predicate(pred, global_info, cenv);
        if movable {
            expanded.extend(
                expand_where_conjunct(pred, table_count, global_info)
                    .into_iter()
                    .map(|expr| (expr, true)),
            );
        } else if join_where_like_guard(pred, global_info) {
            expanded.push((pred.clone(), true));
        } else {
            expanded.push((pred.clone(), false));
        }
    }

    let mut leaf_predicates: Vec<Vec<Expr>> = vec![Vec::new(); table_count];
    let mut join_edges: Vec<JoinEdge> = Vec::new();
    let mut residuals: Vec<(TableMask, Expr, BTreeSet<usize>)> = Vec::new();
    let all = TableMask::for_sources(table_count);

    for (expr, movable) in expanded {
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
        let has_raw_subquery = super::expr::expr_has_raw_subquery(&expr);
        let (mut mask, has_synthetic) = if has_raw_subquery {
            (all.clone(), true)
        } else {
            predicate_slot_mask(&slots, table_count, global_info, corr_joins)?
        };
        if !has_synthetic
            && let Expr::BinaryOp {
                left,
                op: BinaryOperator::Eq,
                right,
            } = crate::bind::unparenthesized(&expr)
            && let (Some(lg), Some(rg)) = (slot_index(left), slot_index(right))
        {
            let (lt, lcol, lkind) = &global_info[lg];
            let (rt, rcol, rkind) = &global_info[rg];
            if *lt < table_count && *rt < table_count && lt != rt && supports_key_pair(lkind, rkind)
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
        if !has_synthetic
            && (movable || table_count == 1)
            && let Some(single) = mask.single_index()
        {
            leaf_predicates[single].push(expr);
        } else {
            if !movable {
                mask = all.clone();
            } else if mask.is_empty() && table_count > 0 {
                mask.insert(0);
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

pub(super) struct JoinOrderPlan {
    pub(super) connected: bool,
    pub(super) order: Vec<usize>,
    pub(super) est_rows: Vec<u64>,
    pub(super) selectivities: Vec<f64>,
}

pub(super) struct LeafNode {
    pub(super) op: LogicalPlan,
    pub(super) globals: Vec<usize>,
    pub(super) filtered_rows: f64,
}

pub(super) fn leaf_and_selectivity(current: f64, pred: &Expr) -> f64 {
    join_order::and_selectivity(current, leaf_selectivity(pred))
}

pub(super) fn plan_join_order(
    parsed: &ParsedSelect<'_>,
    preds: &PredicatePlan,
) -> Option<JoinOrderPlan> {
    let table_count = parsed.inputs.len();
    let mut est_rows = Vec::with_capacity(table_count);
    let mut selectivities = vec![1.0f64; table_count];
    for (t, list) in preds.leaf_predicates.iter().enumerate() {
        for pred in list {
            selectivities[t] =
                join_order::and_selectivity(selectivities[t], leaf_selectivity(pred));
        }
        est_rows.push(parsed.inputs[t].est_rows);
    }

    if table_count <= 1 {
        return Some(JoinOrderPlan {
            connected: true,
            order: if table_count == 0 { vec![] } else { vec![0] },
            est_rows,
            selectivities,
        });
    }
    if parsed.has_outer_join {
        return Some(JoinOrderPlan {
            connected: false,
            order: (0..table_count).collect(),
            est_rows,
            selectivities,
        });
    }
    let mut adj: Vec<Vec<usize>> = vec![Vec::new(); table_count];
    for edge in &preds.join_edges {
        adj[edge.left_table].push(edge.right_table);
        adj[edge.right_table].push(edge.left_table);
    }
    let mut visited = vec![false; table_count];
    let mut components: Vec<Vec<usize>> = Vec::new();
    for start in 0..table_count {
        if visited[start] {
            continue;
        }
        visited[start] = true;
        let mut comp = vec![start];
        let mut stack = vec![start];
        while let Some(node) = stack.pop() {
            for &next in &adj[node] {
                if !visited[next] {
                    visited[next] = true;
                    comp.push(next);
                    stack.push(next);
                }
            }
        }
        comp.sort_unstable();
        components.push(comp);
    }
    if components.len() == 1 {
        let estimates: Vec<join_order::Estimate> = est_rows
            .iter()
            .zip(&selectivities)
            .map(|(&rows, &selectivity)| join_order::Estimate { rows, selectivity })
            .collect();
        let graph: Vec<join_order::Edge> = preds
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
                join_order::Edge {
                    left: edge.left_table,
                    right: edge.right_table,
                    selectivity: 1.0 / domain.max(1) as f64,
                }
            })
            .collect();
        return Some(JoinOrderPlan {
            connected: true,
            order: join_order::order(&estimates, &graph),
            est_rows,
            selectivities,
        });
    }

    // Multiple disconnected components (e.g., CROSS JOIN or Theta join):
    // order each component and sort components by estimated cardinality.
    let mut comp_plans: Vec<(f64, Vec<usize>)> = Vec::with_capacity(components.len());
    for comp in components {
        let mut local_idx = HashMap::with_capacity(comp.len());
        for (i, &t) in comp.iter().enumerate() {
            local_idx.insert(t, i);
        }
        let estimates: Vec<join_order::Estimate> = comp
            .iter()
            .map(|&t| join_order::Estimate {
                rows: est_rows[t],
                selectivity: selectivities[t],
            })
            .collect();
        let graph: Vec<join_order::Edge> = preds
            .join_edges
            .iter()
            .filter_map(|edge| {
                let l = *local_idx.get(&edge.left_table)?;
                let r = *local_idx.get(&edge.right_table)?;
                let lu = parsed.inputs[edge.left_table].schema.primary == [edge.left_col];
                let ru = parsed.inputs[edge.right_table].schema.primary == [edge.right_col];
                let domain = match (lu, ru) {
                    (true, true) => est_rows[edge.left_table].max(est_rows[edge.right_table]),
                    (true, false) => est_rows[edge.left_table],
                    (false, true) => est_rows[edge.right_table],
                    (false, false) => 1,
                };
                Some(join_order::Edge {
                    left: l,
                    right: r,
                    selectivity: 1.0 / domain.max(1) as f64,
                })
            })
            .collect();
        let local_order = join_order::order(&estimates, &graph);
        let global_order: Vec<usize> = local_order.into_iter().map(|i| comp[i]).collect();
        let comp_rows: f64 = comp
            .iter()
            .map(|&t| (est_rows[t].max(1) as f64) * selectivities[t])
            .product();
        comp_plans.push((comp_rows, global_order));
    }
    comp_plans.sort_by(|a, b| a.0.total_cmp(&b.0));
    let order = comp_plans.into_iter().flat_map(|(_, ord)| ord).collect();
    Some(JoinOrderPlan {
        connected: false,
        order,
        est_rows,
        selectivities,
    })
}

#[allow(clippy::too_many_arguments)]
pub(super) fn build_leaf_node(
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
        if let Some(combined) = combine_conjuncts(leaf_predicates.to_vec()) {
            let globals: Vec<_> = range.clone().collect();
            let slot_map = slot_lookup_map(&globals, global_info);
            let Some(pred) =
                compile_bound_predicate(&combined, &|g| slot_map.get(&g).cloned(), cenv)?
            else {
                return Ok(None);
            };
            node = LogicalPlan::Filter {
                input: Box::new(node),
                predicate: pred,
            }
            .optimize();
        }
        let globals = node.retain_input_columns(range, all_needed);
        return Ok(Some(LeafNode {
            op: node,
            globals,
            filtered_rows,
        }));
    }

    let table = src.base_table.as_deref().unwrap();
    let is_virtual_system = src.is_virtual_system;
    let mut parallel_predicate = None;
    let mut residual_leaf_exprs = Vec::new();
    let mut local_conjuncts = Vec::new();
    let mut prune_ops: Vec<(usize, PruneOp)> = Vec::new();
    for pred in leaf_predicates {
        if let Some(local) = remap_expr_to_local(pred, range.start, schema) {
            local_conjuncts.push(local.clone());
            prune_ops.extend(crate::query::column_prune_expr(
                &local,
                schema,
                cenv.context,
            ));
            if !ParallelPredicate::add_conjunct(
                &mut parallel_predicate,
                &local,
                schema,
                cenv.context,
            ) {
                residual_leaf_exprs.push(pred.clone());
            }
        } else {
            residual_leaf_exprs.push(pred.clone());
        }
    }
    let local_where = combine_conjuncts(local_conjuncts);
    let lookup = if is_virtual_system {
        None
    } else if let Some(local_where) = &local_where {
        if let Some(values) =
            crate::expr::primary_key_prefix(Some(local_where), schema, cenv.context)
        {
            Some(ScanLookup::PrimaryPrefix(values))
        } else if (!src.include_row_key
            || cenv
                .context
                .lock_trace
                .is_some_and(crate::row_identity::Trace::is_shared))
            && let Some((index, values)) =
                crate::expr::secondary_lookup(Some(local_where), schema, cenv.context)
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

    let columns = leaf_output_globals
        .iter()
        .map(|&g| g - range.start)
        .collect();
    let join_keys = leaf_output_globals
        .iter()
        .filter(|g| join_key_globals.contains(g))
        .map(|&g| g - range.start)
        .collect();
    let mut node = LogicalPlan::Scan(Box::new(BoundScan {
        scan_id,
        table: table.to_string(),
        schema: schema.clone(),
        columns,
        join_keys,
        predicate: parallel_predicate,
        prune: prune_ops,
        lookup,
        ivfflat_query: cenv
            .ivfflat_query
            .map(|(query, rank)| (Box::new(query.clone()), rank)),
        fulltext_filter: local_where.filter(crate::fulltext::contains).map(Box::new),
        include_row_key: src.include_row_key,
    }));

    if let Some(combined) = combine_conjuncts(residual_leaf_exprs) {
        let slot_map = slot_lookup_map(&leaf_output_globals, global_info);
        let Some(pred) = compile_bound_predicate(&combined, &|g| slot_map.get(&g).cloned(), cenv)?
        else {
            return Ok(None);
        };
        node = LogicalPlan::Filter {
            input: Box::new(node),
            predicate: pred,
        };
    }
    Ok(Some(LeafNode {
        op: node,
        globals: leaf_output_globals,
        filtered_rows,
    }))
}

pub(super) fn apply_ready_residuals(
    current_op: &mut LogicalPlan,
    current_globals: &[usize],
    current_mask: &TableMask,
    residuals: &[(TableMask, Expr, BTreeSet<usize>)],
    residual_placed: &mut [bool],
    global_info: &[(usize, usize, Kind)],
    cenv: &CompileEnv<'_>,
) -> Result<Option<()>> {
    let mut ready = Vec::new();
    for (idx, (mask, expr, slots)) in residuals.iter().enumerate() {
        if !residual_placed[idx]
            && mask.is_subset_of(current_mask)
            && slots.iter().all(|g| current_globals.contains(g))
        {
            ready.push(expr.clone());
            residual_placed[idx] = true;
        }
    }
    if let Some(combined) = combine_conjuncts(ready) {
        let slot_map = slot_lookup_map(current_globals, global_info);
        let Some(pred) = compile_bound_predicate(&combined, &|g| slot_map.get(&g).cloned(), cenv)?
        else {
            return Ok(None);
        };
        let prev = std::mem::replace(current_op, LogicalPlan::OneRow);
        *current_op = LogicalPlan::Filter {
            input: Box::new(prev),
            predicate: pred,
        };
    }
    Ok(Some(()))
}

#[allow(clippy::too_many_arguments)]
pub(super) fn attach_correlated_joins(
    mut current_op: LogicalPlan,
    mut current_globals: Vec<usize>,
    current_mask: &TableMask,
    corr_joins: Vec<CorrelatedJoinSpec>,
    residuals: &[(TableMask, Expr, BTreeSet<usize>)],
    residual_placed: &mut [bool],
    top_slots: &BTreeSet<usize>,
    global_info: &[(usize, usize, Kind)],
    view: &View<'_>,
    cenv: &CompileEnv<'_>,
) -> Result<Option<(LogicalPlan, Vec<usize>)>> {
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
                build_op: LogicalPlan::OneRow,
                inner_globals: Vec::new(),
                inner_info: Vec::new(),
                corr_edges: Vec::new(),
                corr_residuals: Vec::new(),
                req_outer_mask: TableMask::default(),
                req_outer_globals: BTreeSet::new(),
                syn_global: usize::MAX,
            },
        );
        if !corr.req_outer_mask.is_subset_of(current_mask) {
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
                )?
                else {
                    return Ok(None);
                };
                residual = Some(pred);
                residual_schema = Some(crate::execute::schema(residual_kinds));
            }
        }

        let probe_schema = crate::execute::schema(
            current_globals
                .iter()
                .map(|&g| global_info[g].2.clone())
                .collect(),
        );
        let output_schema = crate::execute::schema(output_kinds);
        let runtime_targets = vec![None; key_parts.len()];
        current_op = LogicalPlan::Join(Box::new(BoundJoin {
            join_type: corr.join_type,
            build: corr.build_op,
            probe: current_op,
            condition: JoinCondition::Equi {
                keys: key_parts,
                runtime_targets,
                probe_runtime_targets,
            },
            build_projected,
            probe_schema,
            output_sources,
            output_schema,
            residual,
            residual_sources,
            residual_schema,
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
pub(super) fn assemble_join_pipeline(
    inputs: &[ParsedSource],
    est_rows: &[u64],
    order: &[usize],
    leaf_nodes: &mut [Option<LeafNode>],
    join_edges: &[JoinEdge],
    residuals: &[(TableMask, Expr, BTreeSet<usize>)],
    step_residuals_by_table: Option<&[Vec<Expr>]>,
    top_slots: &BTreeSet<usize>,
    global_info: &[(usize, usize, Kind)],
    corr_joins: Vec<CorrelatedJoinSpec>,
    view: &View<'_>,
    cenv: &CompileEnv<'_>,
) -> Result<Option<(LogicalPlan, Vec<usize>)>> {
    if order.is_empty() {
        return Ok(Some((LogicalPlan::OneRow, Vec::new())));
    }
    let first = order[0];
    let LeafNode {
        op: mut current_op,
        globals: mut current_globals,
        filtered_rows: mut current_rows,
    } = leaf_nodes[first].take().unwrap();
    let mut current_mask = TableMask::single(first);
    let mut residual_placed = vec![false; residuals.len()];

    if step_residuals_by_table.is_none()
        && apply_ready_residuals(
            &mut current_op,
            &current_globals,
            &current_mask,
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
        let next_mask = TableMask::single(next_table);
        let join_type = inputs[next_table].join_type;
        let step_edges: Vec<&JoinEdge> = join_edges
            .iter()
            .filter(|edge| {
                let mut em = TableMask::single(edge.left_table);
                em.insert(edge.right_table);
                em.intersects(&current_mask) && em.intersects(&next_mask)
            })
            .collect();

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

        let mut combined_mask = current_mask.clone();
        combined_mask.union_with(&next_mask);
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
                    && mask.is_subset_of(&combined_mask)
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
            let later_mask = TableMask::single(later_table);
            for edge in join_edges {
                let mut em = TableMask::single(edge.left_table);
                em.insert(edge.right_table);
                if em.intersects(&later_mask) {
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
                compile_bound_predicate(&combined, &|g| slot_map.get(&g).cloned(), cenv)?
            else {
                return Ok(None);
            };
            Some(pred)
        } else {
            None
        };

        let probe_schema = crate::execute::schema(
            probe_globals
                .iter()
                .map(|&g| global_info[g].2.clone())
                .collect(),
        );
        let output_schema = crate::execute::schema(output_kinds);

        if step_edges.is_empty() {
            let build_schema = crate::execute::schema(
                build_globals
                    .iter()
                    .map(|&g| global_info[g].2.clone())
                    .collect(),
            );
            current_op = LogicalPlan::Join(Box::new(BoundJoin {
                join_type,
                build: build_op,
                probe: probe_op,
                build_projected,
                condition: JoinCondition::Other { build_schema },
                probe_schema,
                output_sources,
                output_schema,
                residual,
                residual_sources: Vec::new(),
                residual_schema: None,
            }));
        } else {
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

            current_op = LogicalPlan::Join(Box::new(BoundJoin {
                join_type,
                build: build_op,
                probe: probe_op,
                condition: JoinCondition::Equi {
                    keys: key_parts,
                    runtime_targets,
                    probe_runtime_targets: Vec::new(),
                },
                build_projected,
                probe_schema,
                output_sources,
                output_schema,
                residual,
                residual_sources: Vec::new(),
                residual_schema: None,
            }));
        }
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
            &current_mask,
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
        let Some(pred) = compile_bound_predicate(&combined, &|g| slot_map.get(&g).cloned(), cenv)?
        else {
            return Ok(None);
        };
        current_op = LogicalPlan::Filter {
            input: Box::new(current_op),
            predicate: pred,
        };
    }

    Ok(Some((current_op, current_globals)))
}

#[allow(clippy::too_many_arguments)]
pub(super) fn assemble_join_tree(
    tree: &JoinTree,
    leaf_nodes: &mut [Option<LeafNode>],
    on_exprs_by_node: &[Vec<Expr>],
    where_residuals: &[(TableMask, Expr, BTreeSet<usize>)],
    top_slots: &BTreeSet<usize>,
    global_info: &[(usize, usize, Kind)],
    corr_joins: Vec<CorrelatedJoinSpec>,
    view: &View<'_>,
    cenv: &CompileEnv<'_>,
) -> Result<Option<(LogicalPlan, Vec<usize>)>> {
    fn collect_tree_needed(
        node: &JoinTree,
        on_exprs_by_node: &[Vec<Expr>],
        out: &mut BTreeSet<usize>,
    ) {
        match node {
            JoinTree::Leaf(_) => {}
            JoinTree::Join {
                node_id,
                left,
                right,
                ..
            } => {
                for expr in &on_exprs_by_node[*node_id] {
                    collect_slots(expr, out);
                }
                collect_tree_needed(left, on_exprs_by_node, out);
                collect_tree_needed(right, on_exprs_by_node, out);
            }
        }
    }

    #[allow(clippy::type_complexity)]
    fn build_node(
        node: &JoinTree,
        leaf_nodes: &mut [Option<LeafNode>],
        on_exprs_by_node: &[Vec<Expr>],
        above_needed: &BTreeSet<usize>,
        global_info: &[(usize, usize, Kind)],
        view: &View<'_>,
        cenv: &CompileEnv<'_>,
    ) -> Result<Option<(LogicalPlan, Vec<usize>, TableMask, f64)>> {
        match node {
            JoinTree::Leaf(t) => {
                let LeafNode {
                    op,
                    globals,
                    filtered_rows,
                } = leaf_nodes[*t].take().unwrap();
                Ok(Some((op, globals, TableMask::single(*t), filtered_rows)))
            }
            JoinTree::Join {
                node_id,
                left,
                right,
                join_type,
                ..
            } => {
                let mut child_needed = above_needed.clone();
                for expr in &on_exprs_by_node[*node_id] {
                    collect_slots(expr, &mut child_needed);
                }
                let Some((left_op, left_globals, left_mask, left_rows)) = build_node(
                    left,
                    leaf_nodes,
                    on_exprs_by_node,
                    &child_needed,
                    global_info,
                    view,
                    cenv,
                )?
                else {
                    return Ok(None);
                };
                let Some((right_op, right_globals, right_mask, right_rows)) = build_node(
                    right,
                    leaf_nodes,
                    on_exprs_by_node,
                    &child_needed,
                    global_info,
                    view,
                    cenv,
                )?
                else {
                    return Ok(None);
                };

                let mut step_edges: Vec<(usize, usize)> = Vec::new();
                let mut step_residuals: Vec<Expr> = Vec::new();
                for expr in &on_exprs_by_node[*node_id] {
                    if let Expr::BinaryOp {
                        left: lexpr,
                        op: BinaryOperator::Eq,
                        right: rexpr,
                    } = crate::bind::unparenthesized(expr)
                        && let (Some(lg), Some(rg)) = (slot_index(lexpr), slot_index(rexpr))
                    {
                        let l_in_left = left_globals.contains(&lg);
                        let l_in_right = right_globals.contains(&lg);
                        let r_in_left = left_globals.contains(&rg);
                        let r_in_right = right_globals.contains(&rg);
                        if (l_in_left && r_in_right) || (l_in_right && r_in_left) {
                            let (lg_side, rg_side) = if l_in_left { (lg, rg) } else { (rg, lg) };
                            if supports_key_pair(&global_info[lg_side].2, &global_info[rg_side].2) {
                                step_edges.push((lg_side, rg_side));
                                continue;
                            }
                        }
                    }
                    step_residuals.push(expr.clone());
                }

                // For Left join, probe = left, build = right.
                // For Right join, probe = left, build = right with JoinType::Right
                // (or swap if Inner/Full and left is smaller).
                let build_right = match join_type {
                    JoinType::Left | JoinType::Right => true,
                    JoinType::Inner | JoinType::Full => right_rows <= left_rows,
                    JoinType::Semi | JoinType::Anti => true,
                };
                let (build_op, build_globals, probe_op, probe_globals) = if build_right {
                    (right_op, right_globals, left_op, left_globals)
                } else {
                    (left_op, left_globals, right_op, right_globals)
                };

                let mut build_projected = Vec::new();
                let mut new_globals = Vec::new();
                let mut output_sources = Vec::new();
                let mut output_kinds = Vec::new();
                for (i, &g) in probe_globals.iter().enumerate() {
                    if above_needed.contains(&g)
                        || step_residuals.iter().any(|e| {
                            let mut s = BTreeSet::new();
                            collect_slots(e, &mut s);
                            s.contains(&g)
                        })
                    {
                        new_globals.push(g);
                        output_sources.push(JoinOutputSlot::Probe(i));
                        output_kinds.push(global_info[g].2.clone());
                    }
                }
                for (i, &g) in build_globals.iter().enumerate() {
                    if !new_globals.contains(&g)
                        && (above_needed.contains(&g)
                            || step_residuals.iter().any(|e| {
                                let mut s = BTreeSet::new();
                                collect_slots(e, &mut s);
                                s.contains(&g)
                            }))
                    {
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
                        compile_bound_predicate(&combined, &|g| slot_map.get(&g).cloned(), cenv)?
                    else {
                        return Ok(None);
                    };
                    Some(pred)
                } else {
                    None
                };

                let probe_schema = crate::execute::schema(
                    probe_globals
                        .iter()
                        .map(|&g| global_info[g].2.clone())
                        .collect(),
                );
                let output_schema = crate::execute::schema(output_kinds);

                let op = if step_edges.is_empty() {
                    let build_schema = crate::execute::schema(
                        build_globals
                            .iter()
                            .map(|&g| global_info[g].2.clone())
                            .collect(),
                    );
                    LogicalPlan::Join(Box::new(BoundJoin {
                        join_type: *join_type,
                        build: build_op,
                        probe: probe_op,
                        build_projected,
                        condition: JoinCondition::Other { build_schema },
                        probe_schema,
                        output_sources,
                        output_schema,
                        residual,
                        residual_sources: Vec::new(),
                        residual_schema: None,
                    }))
                } else {
                    let mut key_parts = Vec::with_capacity(step_edges.len());
                    let mut runtime_targets = Vec::with_capacity(step_edges.len());
                    for (lg, rg) in step_edges {
                        let (build_g, probe_g) = if build_right { (rg, lg) } else { (lg, rg) };
                        let b_pos = build_globals.iter().position(|&g| g == build_g).unwrap();
                        let p_pos = probe_globals.iter().position(|&g| g == probe_g).unwrap();
                        if *join_type == JoinType::Inner {
                            runtime_targets
                                .push(trace_output_runtime_target(&probe_op, p_pos, view));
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
                    LogicalPlan::Join(Box::new(BoundJoin {
                        join_type: *join_type,
                        build: build_op,
                        probe: probe_op,
                        condition: JoinCondition::Equi {
                            keys: key_parts,
                            runtime_targets,
                            probe_runtime_targets: Vec::new(),
                        },
                        build_projected,
                        probe_schema,
                        output_sources,
                        output_schema,
                        residual,
                        residual_sources: Vec::new(),
                        residual_schema: None,
                    }))
                };
                let mut combined_mask = left_mask;
                combined_mask.union_with(&right_mask);
                let est = left_rows.max(right_rows).max(1.0);
                Ok(Some((op, new_globals, combined_mask, est)))
            }
        }
    }

    let mut needed = top_slots.clone();
    for (_, _, slots) in where_residuals {
        needed.extend(slots.iter().copied());
    }
    for corr in &corr_joins {
        needed.extend(corr.req_outer_globals.iter().copied());
    }
    collect_tree_needed(tree, on_exprs_by_node, &mut needed);

    let Some((mut current_op, mut current_globals, current_mask, _)) = build_node(
        tree,
        leaf_nodes,
        on_exprs_by_node,
        &needed,
        global_info,
        view,
        cenv,
    )?
    else {
        return Ok(None);
    };

    let mut residual_placed = vec![false; where_residuals.len()];
    if apply_ready_residuals(
        &mut current_op,
        &current_globals,
        &current_mask,
        where_residuals,
        &mut residual_placed,
        global_info,
        cenv,
    )?
    .is_none()
    {
        return Ok(None);
    }

    if !corr_joins.is_empty() {
        let Some((next_op, next_globals)) = attach_correlated_joins(
            current_op,
            current_globals,
            &current_mask,
            corr_joins,
            where_residuals,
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
    for (idx, (_, expr, _)) in where_residuals.iter().enumerate() {
        if !residual_placed[idx] {
            unplaced.push(expr.clone());
        }
    }
    if let Some(combined) = combine_conjuncts(unplaced) {
        let slot_map = slot_lookup_map(&current_globals, global_info);
        let Some(pred) = compile_bound_predicate(&combined, &|g| slot_map.get(&g).cloned(), cenv)?
        else {
            return Ok(None);
        };
        current_op = LogicalPlan::Filter {
            input: Box::new(current_op),
            predicate: pred,
        };
    }

    Ok(Some((current_op, current_globals)))
}

#[cfg(test)]
mod tests {
    use super::expand_where_conjunct;
    use sqlparser::{dialect::MySqlDialect, parser::Parser};

    fn predicate(sql: &str) -> sqlparser::ast::Expr {
        Parser::parse_sql(&MySqlDialect {}, sql)
            .unwrap()
            .into_iter()
            .next()
            .and_then(|statement| match statement {
                sqlparser::ast::Statement::Query(query) => match *query.body {
                    sqlparser::ast::SetExpr::Select(select) => select.selection,
                    _ => None,
                },
                _ => None,
            })
            .unwrap()
    }

    #[test]
    fn single_table_or_is_not_added_twice_or_factored_when_volatile() {
        let expr = predicate(
            "SELECT * FROM t WHERE (id + SLEEP(0) = 1 AND id = 1) OR (id + SLEEP(0) = 1 AND id = 2)",
        );
        let expanded = expand_where_conjunct(
            &expr,
            1,
            &[
                (0, 0, crate::types::Kind::Int),
                (0, 1, crate::types::Kind::Int),
            ],
        );
        assert_eq!(expanded.len(), 1);
    }
}
