use std::collections::{BTreeSet, HashMap};
use std::ops::ControlFlow;
use std::sync::atomic::AtomicBool;

use sqlparser::ast::{
    BinaryOperator, Expr, GroupByExpr, Ident, Query, SelectItem, SetExpr, TableFactor, Value,
    visit_expressions_mut,
};

use super::{
    CompiledSelectPlan, SharedCompile, TableMask,
    aggregate::{AGG_SLOT_PREFIX, PostAggregate, agg_slot_index},
    expr::{
        CompileEnv, balance_boolean_chains, collect_slots, combine_conjuncts, compile_bound_expr,
        compile_bound_expr_with_custom, compile_bound_predicate,
        compile_bound_predicate_with_custom, expr_has_column_or_subquery, fold_constant_ast,
        slot_index, slot_lookup_map, split_conjuncts,
    },
    join::{
        LeafNode, assemble_join_pipeline, assemble_join_tree, build_leaf_node,
        classify_inner_predicates, expand_where_conjunct, join_where_like_guard,
        movable_join_predicate, plan_join_order, predicate_slot_mask,
    },
    logical::{BoundQuery, BoundSubquery, LogicalPlan},
    slots::{InternalRef, ROW_KEY_NAME, UPDATE_ROW_KEY_NAME},
    source::{
        BoundClauses, JoinTree, ParsedSelect, ParsedSource, expand_select_wildcards,
        parse_select_inputs_with_candidates, select_item_name,
    },
    subquery::{
        CorrelatedSubqueryMode, SubqueryScope, compile_correlated_subquery,
        compute_ranges_and_info, detach_subqueries, replace_corr_placeholders,
        rewrite_corr_scalar_in_expr, try_extract_exists,
    },
    syntax::contains_aggregate,
};
use crate::{
    batch::SlotId,
    context::EvalContext,
    execute::{
        expression::{BoundExpr, BoundPredicate},
        plan::{AggregateSpec, JoinType},
    },
    sort::SortDirection,
    storage::View,
    types::{Column, Error, Kind, Result, Schema},
};

fn validate_where_literals(
    exprs: &[Expr],
    global_info: &[(usize, usize, Kind)],
    context: EvalContext<'_>,
) -> Result<()> {
    let mut parts = Vec::new();
    for expr in exprs {
        split_conjuncts(expr, &mut parts);
    }
    for part in parts {
        match crate::bind::unparenthesized(&part) {
            Expr::Between { low, high, .. } => {
                let zero_err = context.division_by_zero_is_error
                    || (crate::variables::sql_mode_enabled(
                        context.sql_mode,
                        "ERROR_FOR_DIVISION_BY_ZERO",
                    ) && crate::variables::sql_mode_enabled(
                        context.sql_mode,
                        "STRICT_TRANS_TABLES",
                    ));
                let eval_ctx = EvalContext {
                    division_by_zero_is_error: zero_err,
                    ..context
                };
                for bound in [low, high] {
                    if !expr_has_column_or_subquery(bound)
                        && !contains_aggregate(bound)
                        && !crate::expr::contains_volatile_scalar(bound)
                    {
                        crate::expr::eval(bound, None, &[], eval_ctx)?;
                    }
                }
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
                for (col, lit) in [(left, right), (right, left)] {
                    if let Some(slot) = slot_index(col)
                        && global_info
                            .get(slot)
                            .is_some_and(|(_, _, kind)| *kind == Kind::Date)
                        && let Expr::Value(Value::SingleQuotedString(s)) =
                            crate::bind::unparenthesized(lit)
                    {
                        crate::date::comparison(crate::types::Cell::Text(s.clone()))?;
                    }
                }
            }
            _ => {}
        }
    }
    Ok(())
}

fn bind_select_clauses(
    query: &Query,
    parsed: &ParsedSelect<'_>,
    scope: &mut SubqueryScope<'_>,
) -> Result<Option<BoundClauses>> {
    let select = parsed.select;
    if let Some(selection) = &select.selection {
        crate::aggregate::core::reject_where_aggregate(selection)?;
    }

    let bindings = scope.context.group_bindings;
    let parameter_sources = bindings.and_then(|sources| sources.get(select));
    let projection = parameter_sources.map_or(&select.projection, |sources| &sources.projection);
    let mut expanded_items = expand_select_wildcards(
        projection,
        parsed,
        scope.view,
        scope.context.lock_trace.is_some(),
    )?;
    if expanded_items.is_empty() {
        return Ok(None);
    }

    let mut select_exprs = Vec::with_capacity(expanded_items.len());
    let mut select_aliases: Vec<Option<String>> = Vec::with_capacity(expanded_items.len());
    let mut select_names = Vec::with_capacity(expanded_items.len());
    for (i, item) in expanded_items.iter().enumerate() {
        if let Some(bindings) = bindings.filter(|_| parameter_sources.is_some())
            && matches!(item, SelectItem::UnnamedExpr(_))
        {
            let mut plain = item.clone();
            crate::sql::materialize_group_parameters(&mut plain, bindings);
            select_names.push(select_item_name(&plain, i));
        } else {
            select_names.push(select_item_name(item, i));
        }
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

    let mut node_on_ranges = Vec::with_capacity(parsed.node_on_exprs.len());
    for on_list in &parsed.node_on_exprs {
        let s = all_exprs.len();
        all_exprs.extend(on_list.iter().cloned());
        let e = all_exprs.len();
        node_on_ranges.push(s..e);
    }

    let select_start = all_exprs.len();
    all_exprs.extend(select_exprs.iter().cloned());
    if scope.context.lock_trace.is_some() {
        for src in &parsed.inputs {
            all_exprs.push(Expr::CompoundIdentifier(vec![
                Ident::new(&src.alias),
                Ident::with_quote('[', UPDATE_ROW_KEY_NAME),
            ]));
            select_names.push(ROW_KEY_NAME.into());
        }
    }
    let select_end = all_exprs.len();

    let is_input_col = |name: &str| {
        parsed
            .inputs
            .iter()
            .any(|src| crate::schema::field_index(&src.schema, name).is_ok())
    };
    let resolve_alias = |expr: &Expr| -> Option<usize> {
        let Expr::Identifier(id) = crate::bind::unparenthesized(expr) else {
            return None;
        };
        if crate::bind::columns::input_slot(id).is_some() || is_input_col(&id.value) {
            return None;
        }
        let mut matches = select_aliases.iter().enumerate().filter_map(|(i, alias)| {
            alias
                .as_ref()
                .filter(|a| crate::schema::name_eq(a, &id.value))
                .map(|_| i)
        });
        let first = matches.next()?;
        matches.next().is_none().then_some(first)
    };

    let group_start = all_exprs.len();
    let group_exprs = match parameter_sources.map(|sources| &sources.group_by) {
        Some(GroupByExpr::Expressions(keys, _)) => keys,
        _ => parsed.group_exprs,
    };
    let mut group_projection = vec![None; select_exprs.len()];
    let mut explicit_key = Vec::with_capacity(group_exprs.len());
    for (group_index, g_expr) in group_exprs.iter().enumerate() {
        let source = match crate::bind::unparenthesized(g_expr) {
            Expr::Value(Value::Number(n, _)) => {
                let index = n
                    .parse::<usize>()
                    .ok()
                    .and_then(|n| n.checked_sub(1))
                    .filter(|&index| index < select_exprs.len())
                    .ok_or_else(|| crate::types::bad("invalid GROUP BY position"))?;
                Some(index)
            }
            _ => resolve_alias(g_expr),
        };
        explicit_key.push(source.is_none());
        let resolved = if let Some(index) = source {
            let expr = &select_exprs[index];
            group_projection[index].get_or_insert(group_index);
            expr.clone()
        } else {
            g_expr.clone()
        };
        all_exprs.push(resolved);
    }
    let group_end = all_exprs.len();
    let mut input_projections = select_exprs.clone();
    for (index, group) in group_projection.iter().enumerate() {
        if group.is_none() {
            continue;
        }
        let referenced = super::group::projection_ref(index);
        all_exprs[select_start + index] = referenced.clone();
        select_exprs[index] = referenced.clone();
        if let SelectItem::ExprWithAlias { expr, .. } = &mut expanded_items[index] {
            *expr = referenced;
        }
    }

    let having = parameter_sources.map_or(&select.having, |sources| &sources.having);
    let having_index = if let Some(having) = having {
        let mut combined_fields = Vec::new();
        for src in &parsed.inputs {
            combined_fields.extend(src.schema.fields.iter().cloned());
        }
        let combined_schema = Schema {
            fields: combined_fields,
            id: None,
            database_id: None,
            primary_id: None,
            primary: Vec::new(),
            indexes: Vec::new(),
            foreign_keys: Vec::new(),
            sequence: None,
            created_time: None,
            comment: String::new(),
            view: false,
        };
        let idx = all_exprs.len();
        all_exprs.push(crate::bind::expand_select_aliases(
            having,
            &expanded_items,
            Some(&combined_schema),
            crate::bind::SelectAliasMode::AfterColumns,
        ));
        Some(idx)
    } else {
        None
    };

    let order_start = all_exprs.len();
    let mut order_specs = Vec::new();
    let order = parameter_sources.map_or(&query.order_by, |sources| &sources.order_by);
    if let Some(order) = order {
        let historical_schema = match parsed.inputs.as_slice() {
            [source]
                if source
                    .base_table
                    .as_deref()
                    .is_some_and(|name| scope.view.is_snapshot_relation(name)) =>
            {
                Some(&source.schema)
            }
            _ => None,
        };
        for item in &order.exprs {
            let ordinal = crate::bind::order_position(
                crate::bind::unparenthesized(&item.expr),
                select_exprs.len(),
            )?
            .map(|pos| select_exprs[pos].clone());
            let expr = if let Some(o) = ordinal {
                o
            } else if let Expr::Identifier(id) = crate::bind::unparenthesized(&item.expr) {
                match crate::bind::resolve_order_identifier(&expanded_items, id) {
                    Ok(Some(resolved)) => resolved,
                    Ok(None) => item.expr.clone(),
                    Err(_) if matches!(item.expr, Expr::Nested(_)) && is_input_col(&id.value) => {
                        item.expr.clone()
                    }
                    Err(error) => return Err(error),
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
            let asc = item.asc != Some(false);
            let nulls_first = item.nulls_first.or_else(|| {
                (asc && historical_schema.is_some_and(|schema| {
                    crate::ivfflat::historical_distance_nulls_last(
                        &item.expr,
                        &select.projection,
                        schema,
                    )
                }))
                .then_some(false)
            });
            order_specs.push((asc, nulls_first));
        }
    }
    let direct_fulltext = parsed.inputs.len() == 1
        && !scope.shared.in_derived
        && !scope.shared.set_branch
        && !scope
            .context
            .subqueries
            .is_some_and(|subqueries| subqueries.is_view_definition());
    if order.is_none()
        && direct_fulltext
        && group_start == group_end
        && having_index.is_none()
        && !select_exprs.iter().any(contains_aggregate)
    {
        let scores = select
            .selection
            .iter()
            .filter(|expr| crate::fulltext::is_projection(expr))
            .chain(
                select_exprs
                    .iter()
                    .filter(|expr| crate::fulltext::is_projection(expr)),
            );
        for score in scores {
            if !all_exprs[order_start..].iter().any(|expr| {
                crate::aggregate::normalized(expr) == crate::aggregate::normalized(score)
            }) {
                all_exprs.push(score.clone());
                order_specs.push((false, None));
            }
        }
    }
    let order_end = all_exprs.len();

    if group_start != group_end {
        let (before, after) = all_exprs.split_at_mut(group_end);
        let (projection, keys) = before.split_at_mut(group_start);
        super::group::bind_references(
            keys,
            &explicit_key,
            &group_projection,
            &input_projections,
            projection[select_start..select_end].iter_mut().chain(after),
            parsed,
            scope,
        )?;
    }
    if let Some(bindings) = bindings.filter(|_| parameter_sources.is_some()) {
        crate::sql::materialize_group_parameters(&mut all_exprs, bindings);
        crate::sql::materialize_group_parameters(&mut input_projections, bindings);
    }
    let (outer_ranges, outer_info) = compute_ranges_and_info(&parsed.inputs);
    let mut has_json_widths = false;
    for expr in &mut all_exprs {
        balance_boolean_chains(expr);
        if !has_json_widths && crate::query::has_json_expression(expr) {
            has_json_widths = true;
        }
    }
    let mut corr_joins = Vec::new();
    let batch_exists = matches!(&parsed.inputs[..], [source]
        if !matches!(&source.derived_op, Some(LogicalPlan::CandidateInput)));
    if !parsed.inputs.is_empty() && parsed.apply.is_none() {
        for expr in &mut all_exprs[where_start..where_end] {
            if let Some((subquery, negated)) = try_extract_exists(expr) {
                // An ordinary single source can probe from its column batch.
                // A dependent plan runs separately for each candidate partition.
                // Keep its nested EXISTS decorrelated into the local join plan.
                if batch_exists {
                    continue;
                }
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
        if detach_subqueries(expr, scope, &parsed.inputs)?.is_none() {
            return Ok(None);
        }
        if !(select_start..select_end).contains(&idx) {
            fold_constant_ast(expr, scope.context);
        }
    }

    if batch_exists {
        super::subquery::share_exists_candidates(&all_exprs[where_start..where_end], scope);
    }

    if !parsed.merged_using_exprs.is_empty() {
        for expr in &mut all_exprs {
            let _ = visit_expressions_mut(expr, |node| {
                if let Expr::Identifier(id) = node
                    && let Some(replacement) = parsed
                        .merged_using_exprs
                        .get(&id.value.to_ascii_lowercase())
                {
                    *node = replacement.clone();
                }
                ControlFlow::<()>::Continue(())
            });
        }
    }

    let (ranges, mut global_info) = {
        let bind_inputs: Vec<(TableFactor, Schema)> = parsed
            .inputs
            .iter()
            .map(|src| (src.binding_factor.clone(), src.schema.clone()))
            .collect();
        fn assign_on_scopes(
            node: &JoinTree,
            ranges: &[std::ops::Range<usize>],
            scopes: &mut [Option<std::ops::Range<usize>>],
        ) {
            if let JoinTree::Join {
                node_id,
                left,
                right,
                left_start,
                right_end,
                ..
            } = node
            {
                scopes[ranges[*node_id].clone()].fill(Some(*left_start..*right_end));
                assign_on_scopes(left, ranges, scopes);
                assign_on_scopes(right, ranges, scopes);
            }
        }
        let mut on_scopes = vec![None; all_exprs.len()];
        if let Some(tree) = &parsed.join_tree {
            assign_on_scopes(tree, &node_on_ranges, &mut on_scopes);
        }
        let binding = if scope.shared.bind_without_outer {
            crate::bind::columns::InnerSlotBinding::WithoutOuterScope
        } else if scope.shared.set_branch
            || scope.shared.in_derived
            || parsed.inputs.iter().any(|input| input.derived_op.is_some())
        {
            crate::bind::columns::InnerSlotBinding::Strict
        } else {
            crate::bind::columns::InnerSlotBinding::Permissive
        };
        let ranges = crate::bind::columns::bind_inner_slots_scoped(
            &bind_inputs,
            &mut all_exprs,
            &on_scopes,
            scope.context.outer,
            binding,
        )?;
        let mut global_info: Vec<(usize, usize, Kind)> = Vec::new();
        for (table_idx, (src, range)) in parsed.inputs.iter().zip(&ranges).enumerate() {
            debug_assert_eq!(range.start, global_info.len());
            for (col_idx, field) in src.schema.fields.iter().enumerate() {
                global_info.push((table_idx, col_idx, field.kind.clone()));
            }
        }
        (ranges, global_info)
    };

    for range in &node_on_ranges {
        for expr in &all_exprs[range.clone()] {
            if let Expr::Identifier(name) = crate::bind::unparenthesized(expr)
                && crate::bind::columns::input_slot(name).is_none()
                && !crate::bind::is_unquoted_variable(name)
            {
                return Err(Error::new(
                    20301,
                    "HY000",
                    format!("invalid input: column {} does not exist", name.value),
                ));
            }
        }
    }

    validate_where_literals(
        &all_exprs[where_start..where_end],
        &global_info,
        scope.context,
    )?;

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

    // Positions come from the expanded SELECT list, before folding and slot
    // rewrites. Extra lock identity slots have no SQL projection.
    let mut projections: Vec<_> = input_projections.into_iter().map(Some).collect();
    projections.resize_with(select_end - select_start, || None);
    Ok(Some(BoundClauses {
        all_exprs,
        projections,
        where_range: where_start..where_end,
        node_on_ranges,
        select_range: select_start..select_end,
        select_names,
        group_range: group_start..group_end,
        having_index,
        order_range: order_start..order_end,
        order_specs,
        explicit_order: order.is_some(),
        filter_fulltext_projection: direct_fulltext,
        ranges,
        global_info,
        has_json_widths,
        corr_joins,
    }))
}

fn window_slot_index(expr: &Expr) -> Option<usize> {
    match InternalRef::parse(expr) {
        Some(InternalRef::WindowSlot(slot)) => Some(slot),
        _ => None,
    }
}

type WindowProjection = (LogicalPlan, Vec<Expr>, Vec<(SlotId, Kind)>);

fn apply_window_op(
    mut input_op: LogicalPlan,
    input_schema: Schema,
    mut proj_exprs: Vec<Expr>,
    cenv: &CompileEnv<'_>,
) -> Result<WindowProjection> {
    if !proj_exprs
        .iter()
        .any(crate::execute::window::contains_in_current_query)
    {
        return Ok((input_op, proj_exprs, Vec::new()));
    }
    for expr in &mut proj_exprs {
        let _ = visit_expressions_mut(expr, |node| {
            if let Expr::Value(Value::Placeholder(tag)) = node
                && tag.starts_with(AGG_SLOT_PREFIX)
            {
                *node = Expr::Identifier(crate::bind::columns::bound_ident(tag.as_str()));
            }
            ControlFlow::<()>::Continue(())
        });
    }
    let (mut plan, fields) =
        crate::execute::window::plan(&mut proj_exprs, input_schema, cenv.context)?;
    // Partition and order keys can be ordinary batch expressions. Keep
    // fallible, volatile or non-native expressions at their evaluation site.
    // In particular FIRST_VALUE must not evaluate discarded arguments.
    use crate::execute::window::EvalSlot;
    let base = plan.source.fields.len();
    let input_slot = |expr: &Expr| {
        let Expr::Identifier(id) = crate::bind::unparenthesized(expr) else {
            return None;
        };
        if id.quote_style != Some('[') {
            return None;
        }
        let pos = crate::schema::field_index(&plan.source, &id.value).ok()?;
        Some((
            SlotId(u16::try_from(pos).ok()?),
            plan.source.fields[pos].kind.clone(),
        ))
    };
    let mut extra = Vec::new();
    for window in &mut plan.windows {
        for key in window
            .partition
            .iter_mut()
            .chain(window.order.iter_mut().map(|order| &mut order.slot))
        {
            let EvalSlot::Expr(expr) = key else { continue };
            if let Some(bound) =
                super::expr::compile_bound_expr_fast(expr, &|_| None, None, cenv, Some(&input_slot))
                && bound.kind().is_integer()
                && bound.references_any_slot()
                && bound.is_infallible_for_pushdown()
            {
                *key = EvalSlot::Column(base + extra.len());
                extra.push(bound);
            }
        }
    }
    if base + extra.len() + fields.len() > usize::from(u16::MAX) {
        return Err(Error::resource("window column count exceeds slot capacity"));
    }
    if !extra.is_empty() {
        let mut exprs: Vec<_> = plan
            .source
            .fields
            .iter()
            .enumerate()
            .map(|(i, f)| BoundExpr::Slot {
                slot: SlotId(i as u16),
                kind: f.kind.clone(),
            })
            .collect();
        let hidden = crate::execute::schema(extra.iter().map(|e| e.kind().clone()).collect());
        for window in &mut plan.windows {
            window.output += extra.len();
        }
        exprs.extend(extra);
        plan.source.fields.extend(hidden.fields);
        input_op = LogicalPlan::Project {
            input: Box::new(input_op),
            exprs,
            output_schema: plan.source.clone(),
            split_count: None,
        };
    }
    let mut output_schema = plan.source.clone();
    let slots = fields
        .iter()
        .enumerate()
        .map(|(i, f)| {
            (
                SlotId((output_schema.fields.len() + i) as u16),
                f.kind.clone(),
            )
        })
        .collect();
    output_schema.fields.extend(fields);
    let window = LogicalPlan::Window {
        input: Box::new(input_op),
        plan: Box::new(plan),
        output_schema,
    };
    Ok((window, proj_exprs, slots))
}

fn split_count_projection(
    expressions: &[Expr],
    base_slots: &HashMap<usize, (SlotId, Kind)>,
) -> Option<(usize, SlotId, Kind)> {
    let mut split = None;
    let column = |expr| base_slots.get(&slot_index(expr)?);
    for (index, expression) in expressions.iter().enumerate() {
        match crate::bind::unparenthesized(expression) {
            Expr::Identifier(_) | Expr::Value(_) => {}
            Expr::Function(function)
                if split.is_none()
                    && function.name.to_string().eq_ignore_ascii_case("split_part") =>
            {
                let args = crate::bind::args(function).ok()?;
                let [value, separator, count] = args.as_slice() else {
                    return None;
                };
                if ![value, separator].into_iter().all(|arg| {
                    column(arg).is_some_and(|(_, kind)| kind.is_text())
                        || matches!(
                            crate::bind::unparenthesized(arg),
                            Expr::Value(
                                Value::SingleQuotedString(_)
                                    | Value::DoubleQuotedString(_)
                                    | Value::Null
                            )
                        )
                }) {
                    return None;
                }
                let (slot, kind) = column(count)?;
                if !kind.is_integer() {
                    return None;
                }
                split = Some((index, *slot, kind.clone()));
            }
            _ => return None,
        }
    }
    split
}

#[allow(clippy::too_many_arguments)]
fn build_output_pipeline(
    input_op: LogicalPlan,
    base_slots: &HashMap<usize, (SlotId, Kind)>,
    clauses: &BoundClauses,
    inputs: &[ParsedSource],
    apply_json_widths: bool,
    distinct: bool,
    has_group_by: bool,
    mut limit: Option<usize>,
    offset: usize,
    subqueries: Vec<BoundSubquery>,
    cenv: &CompileEnv<'_>,
) -> Result<Option<(BoundQuery, Schema, Vec<Column>)>> {
    let select_ast = &clauses.all_exprs[clauses.select_range.clone()];
    let group_ast = &clauses.all_exprs[clauses.group_range.clone()];
    let order_ast = &clauses.all_exprs[clauses.order_range.clone()];
    let having_ast = clauses.having_index.map(|i| &clauses.all_exprs[i]);
    let has_aggregates = has_group_by
        || select_ast.iter().any(contains_aggregate)
        || having_ast.is_some_and(contains_aggregate)
        || order_ast.iter().any(contains_aggregate);
    let filters_projection =
        clauses.filter_fulltext_projection && select_ast.iter().any(crate::fulltext::is_projection);
    if !has_aggregates && having_ast.is_some() {
        let mut ungrouped_col = None;
        for expr in select_ast.iter().chain(having_ast) {
            let _ = sqlparser::ast::visit_expressions(expr, |node| {
                if let Some(g) = super::expr::slot_index(node)
                    && let Some(&(input_idx, col_idx, _)) = clauses.global_info.get(g)
                {
                    ungrouped_col = Some(inputs[input_idx].column_label(col_idx));
                    return std::ops::ControlFlow::Break(());
                }
                std::ops::ControlFlow::Continue(())
            });
            if ungrouped_col.is_some() {
                break;
            }
        }
        if let Some(label) = ungrouped_col {
            return Err(crate::aggregate::core::ungrouped_column(&label));
        }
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

    let (mut logical, mut post_kinds, hidden_order_slots) = if has_aggregates {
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
                compile_bound_expr(g_expr, &|g| base_slots.get(&g).cloned(), None, cenv)?
            else {
                return Ok(None);
            };
            crate::aggregate::core::group_key(bound.kind())?;
            group_kinds.push(bound.kind().clone());
            bound_groups.push(bound);
        }

        let group_columns = group_ast.iter().map(slot_index).collect::<Vec<_>>();
        let column_label = |global: usize| {
            let &(input, column, _) = clauses.global_info.get(global)?;
            Some(inputs[input].column_label(column))
        };
        let mut aggregates = PostAggregate {
            group_columns: &group_columns,
            group_count: group_kinds.len(),
            base_slots,
            cenv,
            column_label: Some(&column_label),
            specs: Vec::new(),
            kinds: Vec::new(),
            keys: Vec::new(),
        };
        let mut rewritten_selects = Vec::with_capacity(select_ast.len());
        for s_expr in select_ast {
            let Some(rewritten) = aggregates.rewrite(s_expr)? else {
                return Ok(None);
            };
            rewritten_selects.push(rewritten);
        }
        let rewritten_having = match having_ast {
            Some(h) => {
                let Some(rewritten) = aggregates.rewrite(h)? else {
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
                    crate::aggregate::core::normalized(o_expr),
                    Expr::Value(Value::Null)
                )
            {
                continue;
            }
            let norm = crate::aggregate::core::normalized(o_expr);
            if let Some(pos) = select_ast
                .iter()
                .position(|s| crate::aggregate::core::normalized(s) == norm)
            {
                order_matching_select.push((Ok(pos), spec));
            } else {
                if distinct {
                    return Err(distinct_order_err());
                }
                let Some(rewritten) = aggregates.rewrite(o_expr)? else {
                    return Ok(None);
                };
                let extra_pos = select_ast.len() + extra_order_rewritten.len();
                extra_order_rewritten.push(rewritten);
                order_matching_select.push((Err(extra_pos), spec));
            }
        }

        let mut post_agg_kinds = group_kinds;
        post_agg_kinds.extend(aggregates.kinds);
        let mut agg_op = LogicalPlan::Aggregate {
            input: Box::new(input_op),
            group_by: bound_groups,
            aggregates: aggregates.specs,
            output_schema: crate::execute::schema(post_agg_kinds.clone()),
            json_distinct: false,
        };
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
            )?
            else {
                return Ok(None);
            };
            agg_op = LogicalPlan::Filter {
                input: Box::new(agg_op),
                predicate: pred,
            };
        }

        let all_rewritten: Vec<Expr> = rewritten_selects
            .into_iter()
            .chain(extra_order_rewritten)
            .collect();
        let mut win_input_schema = crate::execute::schema(post_agg_kinds.clone());
        for (i, field) in win_input_schema.fields.iter_mut().enumerate() {
            field.name = format!("{AGG_SLOT_PREFIX}{i}");
        }
        let (post_win_op, win_rewritten, win_slots) =
            apply_window_op(agg_op, win_input_schema, all_rewritten, cenv)?;
        let post_win_lookup = |idx_expr: &Expr| -> Option<(SlotId, Kind)> {
            if let Some(idx) = agg_slot_index(idx_expr) {
                return Some((SlotId(idx as u16), post_agg_kinds.get(idx)?.clone()));
            }
            let w_idx = window_slot_index(idx_expr)?;
            win_slots.get(w_idx).cloned()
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
            )?
            else {
                return Ok(None);
            };
            proj_kinds.push(bound.kind().clone());
            proj_exprs.push(bound);
        }
        let proj_plan = LogicalPlan::Project {
            input: Box::new(post_win_op),
            exprs: proj_exprs,
            output_schema: crate::execute::schema(proj_kinds.clone()),
            split_count: None,
        };
        (proj_plan, proj_kinds, order_matching_select)
    } else {
        let mut raw_proj_exprs: Vec<Expr> = select_ast.to_vec();
        let mut order_matching_select = Vec::with_capacity(order_ast.len());
        for (o_expr, &spec) in order_ast.iter().zip(&clauses.order_specs) {
            if distinct
                && matches!(
                    crate::aggregate::core::normalized(o_expr),
                    Expr::Value(Value::Null)
                )
            {
                continue;
            }
            let norm = crate::aggregate::core::normalized(o_expr);
            if let Some(pos) = select_ast
                .iter()
                .position(|s| crate::aggregate::core::normalized(s) == norm)
            {
                order_matching_select.push((Ok(pos), spec));
            } else {
                if distinct && clauses.explicit_order {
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
        let mut win_input_schema = crate::execute::schema(vec![Kind::Int; base_width]);
        for (&g, (slot, kind)) in base_slots {
            let field = &mut win_input_schema.fields[slot.0 as usize];
            field.name = crate::bind::columns::input_slot_name(g);
            field.kind = kind.clone();
        }
        let (post_win_op, win_rewritten, win_slots) =
            apply_window_op(input_op, win_input_schema, raw_proj_exprs, cenv)?;
        let win_lookup = |idx_expr: &Expr| -> Option<(SlotId, Kind)> {
            let w_idx = window_slot_index(idx_expr)?;
            win_slots.get(w_idx).cloned()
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
            )?
            else {
                return Ok(None);
            };
            proj_kinds.push(bound.kind().clone());
            proj_exprs.push(bound);
        }
        let split_count = if limit.is_none()
            && clauses.where_range.is_empty()
            && cenv.context.lock_trace.is_none()
            && matches!(inputs, [source] if source.base_table.is_some() && !source.is_virtual_system)
        {
            split_count_projection(select_ast, base_slots)
        } else {
            None
        };
        let mut proj_input = post_win_op;
        // An unordered LIMIT can restrict projection evaluation. Keep the
        // original order when projection contributes to row selection.
        if offset == 0
            && !distinct
            && !filters_projection
            && order_matching_select.is_empty()
            && let Some(count) = limit.take()
        {
            proj_input = LogicalPlan::Limit {
                input: Box::new(proj_input),
                limit: Some(count),
                offset: 0,
            };
        }
        let proj_plan = LogicalPlan::Project {
            input: Box::new(proj_input),
            exprs: proj_exprs,
            output_schema: crate::execute::schema(proj_kinds.clone()),
            split_count,
        };
        (proj_plan, proj_kinds, order_matching_select)
    };

    if !has_aggregates && filters_projection {
        for (i, expr) in select_ast.iter().enumerate() {
            if crate::fulltext::is_projection(expr) {
                logical = LogicalPlan::Filter {
                    input: Box::new(logical),
                    predicate: BoundPredicate::IsNull {
                        expr: Box::new(BoundExpr::Slot {
                            slot: SlotId(i as u16),
                            kind: post_kinds[i].clone(),
                        }),
                        negated: true,
                    },
                };
            }
        }
    }

    if distinct {
        let mut dedup_groups = Vec::with_capacity(select_ast.len());
        let mut json_distinct = false;
        for (i, kind) in post_kinds[..select_ast.len()].iter().enumerate() {
            if *kind == Kind::Json {
                json_distinct = true;
            }
            dedup_groups.push(BoundExpr::Slot {
                slot: SlotId(i as u16),
                kind: kind.clone(),
            });
        }
        // Hidden DISTINCT keys are scores of a matched WHERE expression.
        // Each is non-NULL, so ANY_VALUE keeps the first score in each group.
        let aggregates = post_kinds
            .iter()
            .enumerate()
            .skip(select_ast.len())
            .map(|(i, kind)| {
                AggregateSpec::AnyValue(BoundExpr::Slot {
                    slot: SlotId(i as u16),
                    kind: kind.clone(),
                })
            })
            .collect();
        logical = LogicalPlan::Aggregate {
            input: Box::new(logical),
            group_by: dedup_groups,
            aggregates,
            output_schema: crate::execute::schema(post_kinds.clone()),
            json_distinct,
        };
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
        logical = LogicalPlan::Sort {
            input: Box::new(logical),
            keys: sort_keys,
            limit: None,
            offset: 0,
            output_schema: crate::execute::schema(post_kinds.clone()),
        };
        if limit.is_some() || offset > 0 {
            logical = LogicalPlan::Limit {
                input: Box::new(logical),
                limit,
                offset,
            };
        }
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
            logical = LogicalPlan::Project {
                input: Box::new(logical),
                exprs: trim_exprs,
                output_schema: crate::execute::schema(trim_kinds.clone()),
                split_count: None,
            };
            post_kinds = trim_kinds;
        }
    } else if limit.is_some() || offset > 0 {
        logical = LogicalPlan::Limit {
            input: Box::new(logical),
            limit,
            offset,
        };
    }
    let root_op = logical.optimize();

    let mut out_schema = crate::execute::schema(post_kinds[..select_ast.len()].to_vec());
    let mut columns = Vec::with_capacity(select_ast.len());
    for ((field, name), s_expr) in out_schema
        .fields
        .iter_mut()
        .zip(&clauses.select_names)
        .zip(select_ast)
    {
        field.name = name.clone();
        if super::slots::detached_probe(s_expr).is_none()
            && crate::conditional::boolean_expr(s_expr)
        {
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
            field.default.clone_from(&src_field.default);
        }
        columns.push(crate::query::projection_column(
            field,
            Some(s_expr),
            apply_json_widths,
        ));
    }
    let plan = BoundQuery {
        root: root_op,
        output_width: select_ast.len(),
        subqueries,
        division_by_zero_is_error: cenv.context.division_by_zero_is_error,
    };
    Ok(Some((plan, out_schema, columns)))
}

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

fn preserves_source_order(query: &Query) -> bool {
    use sqlparser::ast::{Visit, Visitor};
    struct OrderSensitive(usize);
    impl Visitor for OrderSensitive {
        fn pre_visit_query(&mut self, _: &Query) -> std::ops::ControlFlow<()> {
            self.0 += 1;
            std::ops::ControlFlow::Continue(())
        }
        fn post_visit_query(&mut self, _: &Query) -> std::ops::ControlFlow<()> {
            self.0 -= 1;
            std::ops::ControlFlow::Continue(())
        }
        type Break = ();
        fn pre_visit_expr(&mut self, expr: &Expr) -> std::ops::ControlFlow<()> {
            if self.0 == 0
                && matches!(expr, Expr::Function(f) if f.over.is_some() || [
                "sum", "avg", "min", "max", "group_concat", "any_value", "median",
                "variance", "stddev", "stddev_pop", "stddev_samp", "var_pop", "var_samp",
            ].iter().any(|name| f.name.to_string().eq_ignore_ascii_case(name)))
            {
                std::ops::ControlFlow::Break(())
            } else {
                std::ops::ControlFlow::Continue(())
            }
        }
    }
    if query.limit.is_some() || query.offset.is_some() {
        return true;
    }
    let SetExpr::Select(select) = query.body.as_ref() else {
        return false;
    };
    select.projection.iter().any(|item| {
        matches!(item, SelectItem::UnnamedExpr(expr) | SelectItem::ExprWithAlias {expr, ..}
            if Visit::visit(expr, &mut OrderSensitive(0)).is_break())
    })
}

pub(super) fn compile_plain(
    query: &Query,
    shared: &mut SharedCompile,
    view: &View<'_>,
    context: EvalContext<'_>,
    cancel: &AtomicBool,
    candidates: Option<ParsedSource>,
) -> Result<Option<CompiledSelectPlan>> {
    if derived_nesting_depth(query) > 8 {
        return Err(crate::types::Error::resource(
            "more than 8 nested derived tables",
        ));
    }
    let source_context = EvalContext {
        join_reorder_forbidden: context.join_reorder_forbidden || preserves_source_order(query),
        ..context
    };
    let subqueries;
    let Some(parsed) = parse_select_inputs_with_candidates(
        query,
        shared,
        view,
        source_context,
        cancel,
        candidates,
    )?
    else {
        return Ok(None);
    };
    if parsed.distinct
        && let Some(order_by) = &query.order_by
        && order_by.exprs.iter().any(|item| {
            !matches!(
                crate::aggregate::core::normalized(&item.expr),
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
    let Some(clauses) = ({
        let mut scope = SubqueryScope {
            shared,
            view,
            context,
            cancel,
            plans: Vec::new(),
            dependent_builds: Vec::new(),
        };
        let clauses = bind_select_clauses(query, &parsed, &mut scope)?;
        subqueries = scope.plans;
        clauses
    }) else {
        return Ok(None);
    };

    let bindings: Vec<_> = subqueries.iter().map(|plan| plan.binding.clone()).collect();
    let uses_fulltext = crate::fulltext::needed(query);
    // Stored views are parsed from different SQL with independent source positions.
    let rank = if shared.view_stack.is_empty() {
        shared.query_meta.rank(query)
    } else {
        None
    };
    if (uses_fulltext || rank.is_some())
        && parsed.inputs.iter().any(|source| {
            source
                .base_table
                .as_deref()
                .is_some_and(|name| view.is_snapshot_relation(name))
        })
    {
        return Err(Error::unsupported(
            "index searches on historical relations are not implemented",
        ));
    }
    if uses_fulltext && parsed.inputs.len() > 1 {
        for expr in &clauses.all_exprs[clauses.where_range.clone()] {
            crate::fulltext::validate_join_filter(expr)?;
        }
        let total_nodes = clauses.node_on_ranges.len();
        for (node_idx, range) in clauses.node_on_ranges.iter().enumerate() {
            for expr in &clauses.all_exprs[range.clone()] {
                if crate::fulltext::contains(expr) && node_idx + 1 != total_nodes {
                    return Err(Error::unsupported(
                        "MATCH in nested JOIN ON is not implemented",
                    ));
                }
                crate::fulltext::validate_join_filter(expr)?;
            }
        }
    }
    let fulltext_sources: Vec<super::expr::FulltextSource> = if uses_fulltext {
        parsed
            .inputs
            .iter()
            .zip(&clauses.ranges)
            .map(|(src, range)| super::expr::FulltextSource {
                table_name: src.base_table.clone(),
                schema: src.schema.clone(),
                global_range: range.clone(),
            })
            .collect()
    } else {
        Vec::new()
    };
    let ivfflat_query = match parsed.inputs.as_slice() {
        [source]
            if source.base_table.is_some()
                && query.order_by.is_some()
                && query.limit.is_some()
                && source
                    .schema
                    .indexes
                    .iter()
                    .any(crate::types::Index::is_ivfflat) =>
        {
            Some((query, rank))
        }
        _ => None,
    };
    let cenv = CompileEnv {
        context,
        ivfflat_query,
        subqueries: &bindings,
        fulltext_sources: &fulltext_sources,
        binding_complete: !shared.bind_without_outer,
    };
    build_select_plan(parsed, clauses, subqueries, view, shared, &cenv)
}

fn build_select_plan(
    mut parsed: ParsedSelect<'_>,
    mut clauses: BoundClauses,
    subqueries: Vec<BoundSubquery>,
    view: &View<'_>,
    shared: &mut SharedCompile,
    cenv: &CompileEnv<'_>,
) -> Result<Option<CompiledSelectPlan>> {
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
    if clauses.all_exprs[clauses.where_range.clone()]
        .iter()
        .any(crate::execute::window::contains_in_current_query)
    {
        return Err(Error::unsupported("ROW_NUMBER in WHERE is not implemented"));
    }

    if parsed.inputs.is_empty() {
        let base_slots = HashMap::new();
        let mut root_op = LogicalPlan::OneRow;
        let where_exprs = &clauses.all_exprs[clauses.where_range.clone()];
        if let Some(combined) = combine_conjuncts(where_exprs.to_vec()) {
            let Some(pred) = compile_bound_predicate(&combined, &|_| None, cenv)? else {
                return Ok(None);
            };
            root_op = LogicalPlan::Filter {
                input: Box::new(root_op),
                predicate: pred,
            };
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
            subqueries,
            cenv,
        )?
        else {
            return Ok(None);
        };
        return Ok(Some((plan, schema, columns, 1, clauses.projections)));
    }

    let table_count = parsed.inputs.len();
    let where_exprs = &clauses.all_exprs[clauses.where_range.clone()];
    let movable = |expr| movable_join_predicate(expr, &clauses.global_info, cenv);
    let keep_where = table_count > 1
        && where_exprs
            .iter()
            .any(|expr| !movable(expr) && !join_where_like_guard(expr, &clauses.global_info));
    let ordered_on = clauses.node_on_ranges.iter().any(|range| {
        clauses.all_exprs[range.clone()]
            .iter()
            .any(|expr| !movable(expr))
    });
    let (current_op, current_globals, est_max_rows) = if let Some((source, mut left_schema)) =
        parsed.apply.take()
    {
        let mut needed = top_slots.clone();
        for expr in source
            .args
            .iter()
            .chain(&clauses.all_exprs[clauses.where_range.clone()])
        {
            if super::expr::expr_has_raw_subquery(expr) || !collect_slots(expr, &mut needed) {
                needed.extend(clauses.ranges[0].clone());
                break;
            }
        }
        let est_rows = parsed.inputs[0].est_rows;
        let Some(leaf) = build_leaf_node(
            &mut parsed,
            &clauses,
            &[],
            &needed,
            &BTreeSet::new(),
            0,
            shared.alloc_scan_id(),
            est_rows as f64,
            cenv,
        )?
        else {
            return Ok(None);
        };
        // The field names retain the original bound global positions even
        // after unused columns have been removed from the left batch.
        let mut globals = leaf.globals;
        left_schema.fields = globals
            .iter()
            .map(|&g| left_schema.fields[g].clone())
            .collect();
        let source = super::source::bind_apply_source(source, &parsed.inputs[1].schema, &globals);
        globals.extend(clauses.ranges[1].clone());
        let mut output_schema = left_schema.clone();
        output_schema
            .fields
            .extend(parsed.inputs[1].schema.fields.iter().cloned());
        let mut op = LogicalPlan::Apply {
            input: Box::new(leaf.op),
            source,
            left_schema: Box::new(left_schema),
            output_schema,
        };
        if let Some(expr) =
            combine_conjuncts(clauses.all_exprs[clauses.where_range.clone()].to_vec())
        {
            let slots = slot_lookup_map(&globals, &clauses.global_info);
            let predicate = match compile_bound_predicate(&expr, &|i| slots.get(&i).cloned(), cenv)
            {
                Ok(Some(predicate)) => predicate,
                // Unsupported filter features leave this APPLY shape unavailable.
                // Binding errors still propagate through the shared compiler.
                Ok(None) => return Ok(None),
                Err(error) if error.state == "0A000" => return Ok(None),
                Err(error) => return Err(error),
            };
            op = LogicalPlan::Filter {
                input: Box::new(op),
                predicate,
            };
        }
        (op, globals, est_rows)
    } else if parsed.has_outer_join || ordered_on {
        let tree = parsed.join_tree.take().unwrap();
        let mut nullable_tables = TableMask::default();
        tree.collect_nullable(&mut nullable_tables);

        let mut leaf_predicates: Vec<Vec<Expr>> = vec![Vec::new(); table_count];
        let mut where_residuals: Vec<(TableMask, Expr, BTreeSet<usize>)> = Vec::new();
        let mut on_exprs_by_node: Vec<Vec<Expr>> = vec![Vec::new(); clauses.node_on_ranges.len()];

        fn collect_node_on_preds(
            node: &JoinTree,
            clauses: &BoundClauses,
            table_count: usize,
            leaf_predicates: &mut [Vec<Expr>],
            on_exprs_by_node: &mut [Vec<Expr>],
            cenv: &CompileEnv<'_>,
        ) -> Result<Option<()>> {
            let JoinTree::Join {
                node_id,
                left,
                right,
                join_type,
                left_start,
                left_end,
                right_start,
                right_end,
            } = node
            else {
                return Ok(Some(()));
            };
            if collect_node_on_preds(
                left,
                clauses,
                table_count,
                leaf_predicates,
                on_exprs_by_node,
                cenv,
            )?
            .is_none()
                || collect_node_on_preds(
                    right,
                    clauses,
                    table_count,
                    leaf_predicates,
                    on_exprs_by_node,
                    cenv,
                )?
                .is_none()
            {
                return Ok(None);
            }
            let mut left_nullable = TableMask::default();
            left.collect_nullable(&mut left_nullable);
            let mut right_nullable = TableMask::default();
            right.collect_nullable(&mut right_nullable);
            let mut left_mask = TableMask::default();
            for t in *left_start..*left_end {
                left_mask.insert(t);
            }
            let mut right_mask = TableMask::default();
            for t in *right_start..*right_end {
                right_mask.insert(t);
            }
            let on = &clauses.all_exprs[clauses.node_on_ranges[*node_id].clone()];
            let move_on = on
                .iter()
                .all(|expr| movable_join_predicate(expr, &clauses.global_info, cenv));
            let on_expanded = if move_on {
                on.iter()
                    .flat_map(|expr| expand_where_conjunct(expr, table_count, &clauses.global_info))
                    .collect()
            } else {
                // Retain the equi-keys and evaluate the remaining terms on
                // candidate pairs at this JOIN, before null extension.
                on.to_vec()
            };
            for expr in on_expanded {
                let mut slots = BTreeSet::new();
                if !collect_slots(&expr, &mut slots) {
                    return Ok(None);
                }
                let mut mask = TableMask::default();
                for &slot in &slots {
                    let Some(&(tbl, _, _)) = clauses.global_info.get(slot) else {
                        return Ok(None);
                    };
                    mask.insert(tbl);
                }
                if move_on && let Some(t) = mask.single_index() {
                    let can_push = match join_type {
                        JoinType::Left => {
                            right_mask.intersects(&mask) && !right_nullable.intersects(&mask)
                        }
                        JoinType::Right => {
                            left_mask.intersects(&mask) && !left_nullable.intersects(&mask)
                        }
                        JoinType::Inner => {
                            !left_nullable.intersects(&mask) && !right_nullable.intersects(&mask)
                        }
                        JoinType::Full | JoinType::Semi | JoinType::Anti => false,
                    };
                    if can_push {
                        leaf_predicates[t].push(expr);
                        continue;
                    }
                }
                on_exprs_by_node[*node_id].push(expr);
            }
            Ok(Some(()))
        }

        if collect_node_on_preds(
            &tree,
            &clauses,
            table_count,
            &mut leaf_predicates,
            &mut on_exprs_by_node,
            cenv,
        )?
        .is_none()
        {
            return Ok(None);
        }

        let where_expanded = if keep_where {
            combine_conjuncts(where_exprs.to_vec())
                .into_iter()
                .collect::<Vec<_>>()
        } else {
            where_exprs
                .iter()
                .flat_map(|expr| expand_where_conjunct(expr, table_count, &clauses.global_info))
                .collect()
        };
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
            let Some((mut mask, has_synthetic)) = predicate_slot_mask(
                &slots,
                table_count,
                &clauses.global_info,
                &clauses.corr_joins,
            ) else {
                return Ok(None);
            };
            if !keep_where
                && !has_synthetic
                && let Some(t) = mask.single_index()
                && !nullable_tables.intersects(&mask)
            {
                leaf_predicates[t].push(expr);
            } else {
                if keep_where {
                    mask = TableMask::for_sources(table_count);
                } else if mask.is_empty() && table_count > 0 {
                    mask.insert(0);
                }
                where_residuals.push((mask, expr, slots));
            }
        }

        let mut est_rows = Vec::with_capacity(table_count);
        let mut selectivities = vec![1.0f64; table_count];
        for (t, list) in leaf_predicates.iter().enumerate() {
            for pred in list {
                selectivities[t] = super::join::leaf_and_selectivity(selectivities[t], pred);
            }
            est_rows.push(parsed.inputs[t].est_rows);
        }

        let mut all_needed = top_slots.clone();
        for corr in &clauses.corr_joins {
            all_needed.extend(corr.req_outer_globals.iter().copied());
        }
        for (_, _, slots) in &where_residuals {
            all_needed.extend(slots.iter().copied());
        }
        for list in &on_exprs_by_node {
            for e in list {
                collect_slots(e, &mut all_needed);
            }
        }

        let empty_keys = BTreeSet::new();
        let mut leaf_nodes: Vec<Option<LeafNode>> = Vec::with_capacity(table_count);
        for t in 0..table_count {
            let filtered_rows = (est_rows[t] as f64 * selectivities[t]).max(1.0);
            let scan_id = shared.alloc_scan_id();
            let Some(leaf) = build_leaf_node(
                &mut parsed,
                &clauses,
                &leaf_predicates[t],
                &all_needed,
                &empty_keys,
                t,
                scan_id,
                filtered_rows,
                cenv,
            )?
            else {
                return Ok(None);
            };
            leaf_nodes.push(Some(leaf));
        }

        let corr_joins = std::mem::take(&mut clauses.corr_joins);
        let Some((current_op, current_globals)) = assemble_join_tree(
            &tree,
            &mut leaf_nodes,
            &on_exprs_by_node,
            &where_residuals,
            &top_slots,
            &clauses.global_info,
            corr_joins,
            view,
            cenv,
        )?
        else {
            return Ok(None);
        };
        (
            current_op,
            current_globals,
            est_rows.into_iter().max().unwrap_or(1024),
        )
    } else {
        let mut all_preds = if keep_where {
            combine_conjuncts(where_exprs.to_vec())
                .into_iter()
                .collect()
        } else {
            where_exprs.to_vec()
        };
        for range in &clauses.node_on_ranges {
            all_preds.extend(clauses.all_exprs[range.clone()].iter().cloned());
        }
        let Some(preds) = classify_inner_predicates(
            &all_preds,
            parsed.inputs.len(),
            &clauses.global_info,
            &clauses.corr_joins,
            cenv,
        ) else {
            return Ok(None);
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

        let mut leaf_nodes: Vec<Option<LeafNode>> = Vec::with_capacity(parsed.inputs.len());
        for t in 0..parsed.inputs.len() {
            let filtered_rows =
                (join_plan.est_rows[t] as f64 * join_plan.selectivities[t]).max(1.0);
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
                cenv,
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
            None,
            &top_slots,
            &clauses.global_info,
            corr_joins,
            view,
            cenv,
        )?
        else {
            return Ok(None);
        };
        (
            current_op,
            current_globals,
            join_plan.est_rows.iter().copied().max().unwrap_or(1024),
        )
    };
    let est_rows = parsed.limit.map_or(est_max_rows, |l| l as u64).max(1);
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
        subqueries,
        cenv,
    )?
    .map(|(plan, schema, columns)| (plan, schema, columns, est_rows, clauses.projections)))
}
