use std::collections::{BTreeSet, HashMap};
use std::ops::ControlFlow;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use sqlparser::ast::{
    BinaryOperator, Distinct, Expr, GroupByExpr, Ident, JoinConstraint, JoinOperator, Query,
    Select, SelectItem, SetExpr, TableFactor, Value, visit_expressions_mut,
};

use crate::execute::subquery::SubqueryPlan;

use super::{
    SharedCompile, TableMask,
    aggregate::{AGG_SLOT_PREFIX, PostAggregate, agg_slot_index, contains_aggregate},
    expr::{
        CompileEnv, balance_boolean_chains, collect_slots, combine_conjuncts, compile_bound_expr,
        compile_bound_expr_with_custom, compile_bound_predicate,
        compile_bound_predicate_with_custom, expr_has_column_or_subquery, fold_constant_ast,
        slot_index, slot_lookup_map, split_conjuncts, supported_column_kind,
    },
    join::{
        LeafNode, assemble_join_pipeline, assemble_outer_join_tree, build_leaf_node,
        classify_inner_predicates, expand_where_conjunct, plan_join_order, predicate_slot_mask,
    },
    logical::{InternalRef, LogicalPlan, ROW_KEY_NAME, UPDATE_ROW_KEY_NAME},
    subquery::{
        CorrelatedJoinSpec, CorrelatedSubqueryMode, SubqueryScope, compile_correlated_subquery,
        compute_ranges_and_info, detach_subqueries, replace_corr_placeholders,
        rewrite_corr_scalar_in_expr, try_extract_exists,
    },
};
use crate::{
    batch::SlotId,
    context::EvalContext,
    execute::{
        expression::{BoundExpr, BoundPredicate},
        physical::{
            AggregateSpec, ApplyOp, DerivedOp, FilterOp, HashAggregateOp, JoinOutputSlot, JoinType,
            LimitOp, PhysicalOp, PhysicalPlan, ProjectOp, RuntimeTarget, SpoolNode,
            TableFunctionOp, WindowOp,
        },
    },
    sort::SortDirection,
    storage::View,
    types::{Column, Error, Kind, Result, Schema},
};

pub(super) fn plain_select(query: &Query) -> Option<&Select> {
    let SetExpr::Select(select) = query.body.as_ref() else {
        return None;
    };
    if query.with.is_some()
        || query.fetch.is_some()
        || query.for_clause.is_some()
        || query.settings.is_some()
        || query.format_clause.is_some()
    {
        return None;
    }
    if !query.locks.is_empty() && crate::sql::select_lock_mode(query).ok()?.is_none() {
        return None;
    }
    if !query.limit_by.is_empty() && crate::sql::rank_mode(query).is_none() {
        return None;
    }
    if select.top.is_some()
        || select.top_before_distinct
        || select.into.is_some()
        || !select.lateral_views.is_empty()
        || select.prewhere.is_some()
        || !select.cluster_by.is_empty()
        || !select.distribute_by.is_empty()
        || !select.sort_by.is_empty()
        || !select.named_window.is_empty()
        || select.qualify.is_some()
        || select.window_before_qualify
        || select.value_table_mode.is_some()
        || select.connect_by.is_some()
    {
        return None;
    }
    Some(select)
}

pub(super) enum JoinTree {
    Leaf(usize),
    Join {
        node_id: usize,
        left: Box<JoinTree>,
        right: Box<JoinTree>,
        join_type: JoinType,
        left_start: usize,
        left_end: usize,
        right_start: usize,
        right_end: usize,
    },
}

impl JoinTree {
    fn range(&self) -> (usize, usize) {
        match self {
            Self::Leaf(t) => (*t, *t + 1),
            Self::Join {
                left_start,
                right_end,
                ..
            } => (*left_start, *right_end),
        }
    }

    fn collect_nullable(&self, out: &mut TableMask) {
        match self {
            Self::Leaf(_) => {}
            Self::Join {
                left,
                right,
                join_type,
                left_start,
                left_end,
                right_start,
                right_end,
                ..
            } => {
                match join_type {
                    JoinType::Left => {
                        for t in *right_start..*right_end {
                            out.insert(t);
                        }
                    }
                    JoinType::Right => {
                        for t in *left_start..*left_end {
                            out.insert(t);
                        }
                    }
                    JoinType::Full => {
                        for t in *left_start..*right_end {
                            out.insert(t);
                        }
                    }
                    JoinType::Inner | JoinType::Semi | JoinType::Anti => {}
                }
                left.collect_nullable(out);
                right.collect_nullable(out);
            }
        }
    }
}

pub(super) struct ParsedSource {
    pub(super) scope_depth: usize,
    pub(super) alias: String,
    pub(super) binding_factor: TableFactor,
    pub(super) schema: Schema,
    pub(super) column_labels: Option<Vec<String>>,
    pub(super) base_table: Option<String>,
    pub(super) is_virtual_system: bool,
    pub(super) derived_op: Option<PhysicalOp>,
    pub(super) est_rows: u64,
    pub(super) join_type: JoinType,
    pub(super) include_row_key: bool,
}

impl ParsedSource {
    fn column_label(&self, column: usize) -> String {
        match &self.column_labels {
            Some(labels) => labels[column].clone(),
            None => format!("{}.{}", self.alias, self.schema.fields[column].name),
        }
    }
}

fn row_key_field() -> crate::types::Field {
    crate::types::Field {
        origin_name: None,
        name: ROW_KEY_NAME.into(),
        kind: Kind::Text,
        nullable: true,
        float_display: None,
        auto_increment: false,
        sequence_slot: None,
        default: None,
        on_update: None,
        comment: String::new(),
    }
}

fn has_update_row_key(query: &Query) -> bool {
    let mut found = false;
    let _ = sqlparser::ast::visit_expressions(query, |expr| {
        if let Expr::CompoundIdentifier(parts) = expr
            && let Some(last) = parts.last()
            && last.quote_style == Some('[')
            && last.value == UPDATE_ROW_KEY_NAME
        {
            found = true;
            return std::ops::ControlFlow::Break(());
        }
        std::ops::ControlFlow::<()>::Continue(())
    });
    found
}

pub(super) struct ParsedSelect<'a> {
    pub(super) select: &'a Select,
    pub(super) distinct: bool,
    pub(super) group_exprs: &'a [Expr],
    pub(super) limit: Option<usize>,
    pub(super) offset: usize,
    pub(super) has_outer_join: bool,
    pub(super) join_tree: Option<JoinTree>,
    pub(super) node_on_exprs: Vec<Vec<Expr>>,
    pub(super) hidden_using_cols: std::collections::HashSet<(usize, usize)>,
    pub(super) merged_using_exprs: std::collections::HashMap<String, Expr>,
    pub(super) full_coalesce_cols: std::collections::HashMap<(usize, usize), (String, Expr)>,
    pub(super) inputs: Vec<ParsedSource>,
    apply: Option<(sqlparser::ast::TableWithJoins, Schema, String)>,
}

#[allow(clippy::too_many_arguments)]
pub(super) fn compile_source_factor(
    factor: &TableFactor,
    join_type: JoinType,
    used_aliases: &mut Vec<String>,
    shared: &mut SharedCompile,
    view: &View<'_>,
    context: EvalContext<'_>,
    cancel: &AtomicBool,
    need_rows_hint: bool,
) -> Result<Option<ParsedSource>> {
    if let Some(schema) = &shared.parameter_source
        && super::subquery::is_parameter_source(factor)
    {
        let alias = super::subquery::PARAMETER_ALIAS.to_owned();
        used_aliases.push(alias.clone());
        return Ok(Some(ParsedSource {
            scope_depth: 0,
            alias,
            binding_factor: factor.clone(),
            schema: schema.clone(),
            column_labels: None,
            base_table: None,
            is_virtual_system: false,
            derived_op: Some(PhysicalOp::CandidateInput),
            est_rows: 1,
            join_type,
            include_row_key: false,
        }));
    }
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
        } if partitions.is_empty() => {
            let table = crate::schema::table_name(name, context.database)?;
            let definition = if view.temporary(&table)?.is_none() {
                crate::views::definition(view, &table)?
            } else {
                None
            };
            let mut derived_op = None;
            let (mut schema, is_virtual_system, est_rows) = if definition.is_some() {
                if shared.view_stack.len() >= 32 || shared.view_stack.contains(&table) {
                    return Err(Error::unsupported("cyclic or excessively nested view"));
                }
                let subqueries = context
                    .subqueries
                    .ok_or_else(|| Error::unsupported("view binding context required"))?;
                shared.view_stack.push(table.clone());
                let bound = subqueries.bind_view(
                    &table,
                    context,
                    shared.check_stored_prepare,
                    &mut |query, view, context| {
                        let context = EvalContext {
                            group_bindings: None,
                            ..context
                        };
                        Ok(
                            compile_select_with_state(query, shared, view, context, cancel)?.map(
                                |(plan, schema, _, rows, _)| crate::context::BoundViewPlan {
                                    plan: Box::new(plan),
                                    schema,
                                    rows,
                                },
                            ),
                        )
                    },
                );
                shared.view_stack.pop();
                let Some((bound, scope)) = bound? else {
                    return Err(Error::unsupported("view query is not implemented"));
                };
                let mut schema = view.schema(&table)?;
                let identity_schema = if context.lock_trace.is_some() {
                    schema.fields.push(row_key_field());
                    (bound.schema.fields.len() > schema.fields.len()).then(|| schema.clone())
                } else {
                    None
                };
                let plan = *bound
                    .plan
                    .downcast::<PhysicalPlan>()
                    .map_err(|_| Error::unsupported("invalid bound view physical plan"))?;
                derived_op = Some(PhysicalOp::Derived(Box::new(DerivedOp {
                    #[cfg(test)]
                    trace: None,
                    plan,
                    identity_schema,
                    view_scope: Some(scope),
                })));
                (schema, false, bound.rows)
            } else if let Some(temp_view) = view.temporary(&table)? {
                (temp_view.schema(&table)?, false, 1024)
            } else if let Some(sys) = view.virtual_system_table(&table)? {
                view.check_system_table_visibility(&table)?;
                (sys.schema()?, true, 1024)
            } else if view.is_snapshot_relation(&table) {
                (view.schema(&table)?, false, 1024)
            } else if let Some((_, s)) = view
                .column_table(&table)
                .map_err(|error| crate::schema::relation_error(&table, error))?
            {
                let est = if need_rows_hint {
                    view.join_cold_rows_hint(&table, cancel)?
                        .unwrap_or(64)
                        .max(1)
                } else {
                    64
                };
                (s, false, est)
            } else {
                return Ok(None);
            };
            if !with_hints.is_empty() {
                let twj = sqlparser::ast::TableWithJoins {
                    relation: factor.clone(),
                    joins: vec![],
                };
                crate::sql::validate_index_hints(&twj, &schema)?;
            }
            let alias_name = alias
                .as_ref()
                .map(|a| a.name.value.clone())
                .or_else(|| name.0.last().map(|id| id.value.clone()))
                .ok_or_else(|| crate::types::bad("empty relation name"))?;
            let identity = (derived_op.is_some() && context.lock_trace.is_some())
                .then(|| schema.fields.pop())
                .flatten();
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
            schema.fields.extend(identity);
            used_aliases.push(alias_name.clone());
            let mut binding_factor = factor.clone();
            if let TableFactor::Table { alias: Some(a), .. } = &mut binding_factor {
                a.columns.clear();
            }
            Ok(Some(ParsedSource {
                scope_depth: 0,
                alias: alias_name,
                binding_factor,
                schema,
                column_labels: None,
                base_table: if derived_op.is_some() {
                    None
                } else {
                    Some(table)
                },
                is_virtual_system,
                derived_op,
                est_rows,
                join_type,
                include_row_key: false,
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

            let tracing = context.lock_trace.is_some();
            let inner_context = EvalContext {
                outer: None,
                scope_columns: None,

                ..context
            };
            let share = !tracing
                && !context
                    .group_bindings
                    .is_some_and(|groups| groups.in_query(subquery))
                && shared.is_shared_derived(subquery)
                && context.subqueries.is_some_and(|subqueries| {
                    subqueries.derived_safe_to_share(subquery, inner_context)
                });
            let cached = share
                .then(|| {
                    shared
                        .spools
                        .iter()
                        .find(|(query, ..)| query == subquery.as_ref())
                })
                .flatten();
            let (op, mut schema, est_rows) = if let Some((_, spool, schema, rows)) = cached {
                (PhysicalOp::Spool(spool.clone()), schema.clone(), *rows)
            } else {
                let previous = std::mem::replace(&mut shared.in_derived, true);
                let compiled =
                    compile_select_with_state(subquery, shared, view, inner_context, cancel);
                shared.in_derived = previous;
                let Some((plan, mut schema, _, rows, _)) = compiled? else {
                    return Ok(None);
                };
                let op = if share {
                    let spool = Arc::new(SpoolNode::new(plan, schema.clone()));
                    shared.spools.push((
                        subquery.as_ref().clone(),
                        spool.clone(),
                        schema.clone(),
                        rows,
                    ));
                    PhysicalOp::Spool(spool)
                } else {
                    let identity_schema = if tracing {
                        let keys = crate::sql::sources(subquery)?.len();
                        schema
                            .fields
                            .truncate(schema.fields.len().saturating_sub(keys));
                        schema.fields.push(row_key_field());
                        (keys > 1).then(|| schema.clone())
                    } else {
                        None
                    };
                    PhysicalOp::Derived(Box::new(DerivedOp {
                        #[cfg(test)]
                        trace: Some((subquery.to_string(), context.join_reorder_forbidden)),
                        plan,
                        identity_schema,
                        view_scope: None,
                    }))
                };
                (op, schema, rows)
            };

            let identity = tracing.then(|| schema.fields.pop()).flatten();
            schema = crate::sql::aliased_schema(schema, alias.as_ref())?;
            schema.fields.extend(identity);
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
                scope_depth: 0,
                alias: alias_name,
                binding_factor,
                schema,
                column_labels: None,
                base_table: None,
                is_virtual_system: false,
                derived_op: Some(op),
                est_rows,
                join_type,
                include_row_key: false,
            }))
        }
        TableFactor::Table {
            args: Some(_),
            version: None,
            with_hints,
            partitions,
            json_path: None,
            ..
        } if with_hints.is_empty() && partitions.is_empty() => {
            let twj = sqlparser::ast::TableWithJoins {
                relation: factor.clone(),
                joins: Vec::new(),
            };
            let Some(series_src) = crate::series::source(&twj)? else {
                return Ok(None);
            };
            let (_, schema) = series_src.plan(context, true)?;
            let est_rows = 64;
            let alias_name = series_src.alias.to_string();
            if used_aliases
                .iter()
                .any(|existing| crate::schema::name_eq(existing, &alias_name))
            {
                return Ok(None);
            }
            used_aliases.push(alias_name.clone());
            let binding_factor = TableFactor::Table {
                name: sqlparser::ast::ObjectName(vec![sqlparser::ast::Ident::new(&alias_name)]),
                alias: None,
                args: None,
                with_hints: Vec::new(),
                version: None,
                with_ordinality: false,
                partitions: Vec::new(),
                json_path: None,
            };
            Ok(Some(ParsedSource {
                scope_depth: 0,
                alias: alias_name,
                binding_factor,
                schema: schema.clone(),
                column_labels: None,
                base_table: None,
                is_virtual_system: false,
                derived_op: Some(PhysicalOp::TableFunction(Box::new(TableFunctionOp {
                    table: twj,
                    schema,
                }))),
                est_rows,
                join_type,
                include_row_key: false,
            }))
        }
        _ => Ok(None),
    }
}

pub(super) fn parse_select_inputs<'a>(
    query: &'a Query,
    shared: &mut SharedCompile,
    view: &View<'_>,
    context: EvalContext<'_>,
    cancel: &AtomicBool,
) -> Result<Option<ParsedSelect<'a>>> {
    parse_select_inputs_with_candidates(query, shared, view, context, cancel, None)
}

fn parse_select_inputs_with_candidates<'a>(
    query: &'a Query,
    shared: &mut SharedCompile,
    view: &View<'_>,
    context: EvalContext<'_>,
    cancel: &AtomicBool,
    candidates: Option<ParsedSource>,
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
    let mut has_outer_join = false;
    let mut node_on_exprs: Vec<Vec<Expr>> = Vec::new();
    let mut hidden_using_cols = std::collections::HashSet::new();
    let mut merged_using_exprs = std::collections::HashMap::new();
    let mut full_coalesce_cols = std::collections::HashMap::new();
    let need_rows_hint = shared.in_derived || query.with.is_some() || crate::sql::is_multi(query);

    fn resolve_using_col(
        inputs: &[ParsedSource],
        hidden: &std::collections::HashSet<(usize, usize)>,
        start: usize,
        end: usize,
        name: &str,
        side: &str,
    ) -> Result<(usize, usize)> {
        let mut found: Option<(usize, usize)> = None;
        for (t, src) in inputs.iter().enumerate().take(end).skip(start) {
            for (c, field) in src.schema.fields.iter().enumerate() {
                if hidden.contains(&(t, c)) {
                    continue;
                }
                if crate::schema::name_eq(&field.name, name) {
                    if found.is_some() {
                        return Err(Error::new(
                            20301,
                            "HY000",
                            format!(
                                "invalid input: common column '{name}' appears more than once in {side} table"
                            ),
                        ));
                    }
                    found = Some((t, c));
                }
            }
        }
        found.ok_or_else(|| {
            Error::new(
                20301,
                "HY000",
                format!("invalid input: column '{name}' specified in USING clause does not exist in {side} table"),
            )
        })
    }

    fn col_ref_expr(inputs: &[ParsedSource], (t, c): (usize, usize)) -> Expr {
        Expr::CompoundIdentifier(vec![
            Ident::new(&inputs[t].alias),
            Ident::new(&inputs[t].schema.fields[c].name),
        ])
    }

    #[allow(clippy::too_many_arguments)]
    fn parse_join_factor(
        factor: &TableFactor,
        join_type: JoinType,
        inputs: &mut Vec<ParsedSource>,
        used_aliases: &mut Vec<String>,
        has_outer_join: &mut bool,
        node_on_exprs: &mut Vec<Vec<Expr>>,
        hidden_using_cols: &mut std::collections::HashSet<(usize, usize)>,
        merged_using_exprs: &mut std::collections::HashMap<String, Expr>,
        full_coalesce_cols: &mut std::collections::HashMap<(usize, usize), (String, Expr)>,
        shared: &mut SharedCompile,
        view: &View<'_>,
        context: EvalContext<'_>,
        cancel: &AtomicBool,
        need_rows_hint: bool,
    ) -> Result<Option<JoinTree>> {
        if let TableFactor::NestedJoin {
            table_with_joins,
            alias: None,
        } = factor
        {
            return parse_table_with_joins(
                table_with_joins,
                inputs,
                used_aliases,
                has_outer_join,
                node_on_exprs,
                hidden_using_cols,
                merged_using_exprs,
                full_coalesce_cols,
                shared,
                view,
                context,
                cancel,
                need_rows_hint,
            );
        }
        let Some(src) = compile_source_factor(
            factor,
            join_type,
            used_aliases,
            shared,
            view,
            context,
            cancel,
            need_rows_hint,
        )?
        else {
            return Ok(None);
        };
        let idx = inputs.len();
        inputs.push(src);
        Ok(Some(JoinTree::Leaf(idx)))
    }

    #[allow(clippy::too_many_arguments)]
    fn parse_table_with_joins(
        item: &sqlparser::ast::TableWithJoins,
        inputs: &mut Vec<ParsedSource>,
        used_aliases: &mut Vec<String>,
        has_outer_join: &mut bool,
        node_on_exprs: &mut Vec<Vec<Expr>>,
        hidden_using_cols: &mut std::collections::HashSet<(usize, usize)>,
        merged_using_exprs: &mut std::collections::HashMap<String, Expr>,
        full_coalesce_cols: &mut std::collections::HashMap<(usize, usize), (String, Expr)>,
        shared: &mut SharedCompile,
        view: &View<'_>,
        context: EvalContext<'_>,
        cancel: &AtomicBool,
        need_rows_hint: bool,
    ) -> Result<Option<JoinTree>> {
        let Some(mut left) = parse_join_factor(
            &item.relation,
            JoinType::Inner,
            inputs,
            used_aliases,
            has_outer_join,
            node_on_exprs,
            hidden_using_cols,
            merged_using_exprs,
            full_coalesce_cols,
            shared,
            view,
            context,
            cancel,
            need_rows_hint,
        )?
        else {
            return Ok(None);
        };

        for join in &item.joins {
            if join.global {
                return Ok(None);
            }
            let (jtype, constraint) = match &join.join_operator {
                JoinOperator::Inner(c) => (JoinType::Inner, Some(c)),
                JoinOperator::LeftOuter(c) => (JoinType::Left, Some(c)),
                JoinOperator::RightOuter(c) => (JoinType::Right, Some(c)),
                JoinOperator::FullOuter(c) => (JoinType::Full, Some(c)),
                JoinOperator::CrossJoin => (JoinType::Inner, None),
                _ => return Ok(None),
            };
            if jtype != JoinType::Inner {
                *has_outer_join = true;
            }
            let Some(right) = parse_join_factor(
                &join.relation,
                jtype,
                inputs,
                used_aliases,
                has_outer_join,
                node_on_exprs,
                hidden_using_cols,
                merged_using_exprs,
                full_coalesce_cols,
                shared,
                view,
                context,
                cancel,
                need_rows_hint,
            )?
            else {
                return Ok(None);
            };
            let (left_start, left_end) = left.range();
            let (right_start, right_end) = right.range();
            let mut on_exprs = Vec::new();
            match constraint {
                Some(JoinConstraint::On(expr)) => {
                    split_conjuncts(expr, &mut on_exprs);
                }
                Some(JoinConstraint::Using(cols)) => {
                    for col in cols {
                        let name = &col.value;
                        let l_pos = resolve_using_col(
                            inputs,
                            hidden_using_cols,
                            left_start,
                            left_end,
                            name,
                            "left",
                        )?;
                        let r_pos = resolve_using_col(
                            inputs,
                            hidden_using_cols,
                            right_start,
                            right_end,
                            name,
                            "right",
                        )?;
                        let l_expr = full_coalesce_cols
                            .get(&l_pos)
                            .map(|(_, e)| e.clone())
                            .unwrap_or_else(|| col_ref_expr(inputs, l_pos));
                        let r_expr = full_coalesce_cols
                            .get(&r_pos)
                            .map(|(_, e)| e.clone())
                            .unwrap_or_else(|| col_ref_expr(inputs, r_pos));
                        on_exprs.push(Expr::BinaryOp {
                            left: Box::new(l_expr.clone()),
                            op: BinaryOperator::Eq,
                            right: Box::new(r_expr.clone()),
                        });
                        hidden_using_cols.insert(r_pos);
                        let merged = match jtype {
                            JoinType::Right => r_expr,
                            JoinType::Full => {
                                let coalesced = Expr::Function(sqlparser::ast::Function {
                                    name: sqlparser::ast::ObjectName(vec![Ident::new("COALESCE")]),
                                    uses_odbc_syntax: false,
                                    parameters: sqlparser::ast::FunctionArguments::None,
                                    args: sqlparser::ast::FunctionArguments::List(
                                        sqlparser::ast::FunctionArgumentList {
                                            duplicate_treatment: None,
                                            args: vec![
                                                sqlparser::ast::FunctionArg::Unnamed(
                                                    sqlparser::ast::FunctionArgExpr::Expr(l_expr),
                                                ),
                                                sqlparser::ast::FunctionArg::Unnamed(
                                                    sqlparser::ast::FunctionArgExpr::Expr(r_expr),
                                                ),
                                            ],
                                            clauses: vec![],
                                        },
                                    ),
                                    filter: None,
                                    null_treatment: None,
                                    over: None,
                                    within_group: vec![],
                                });
                                full_coalesce_cols.insert(l_pos, (name.clone(), coalesced.clone()));
                                coalesced
                            }
                            JoinType::Inner | JoinType::Left | JoinType::Semi | JoinType::Anti => {
                                l_expr
                            }
                        };
                        merged_using_exprs.insert(name.to_ascii_lowercase(), merged);
                    }
                }
                Some(JoinConstraint::Natural) => {
                    let mut common: Vec<String> = Vec::new();
                    for r_src in &inputs[right_start..right_end] {
                        for field in &r_src.schema.fields {
                            let has_left = inputs[left_start..left_end].iter().any(|l_src| {
                                l_src
                                    .schema
                                    .fields
                                    .iter()
                                    .any(|lf| crate::schema::name_eq(&lf.name, &field.name))
                            });
                            if has_left
                                && !common
                                    .iter()
                                    .any(|c| crate::schema::name_eq(c, &field.name))
                            {
                                common.push(field.name.clone());
                            }
                        }
                    }
                    for name in common {
                        let l_pos = resolve_using_col(
                            inputs,
                            hidden_using_cols,
                            left_start,
                            left_end,
                            &name,
                            "left",
                        )?;
                        let r_pos = resolve_using_col(
                            inputs,
                            hidden_using_cols,
                            right_start,
                            right_end,
                            &name,
                            "right",
                        )?;
                        let l_expr = full_coalesce_cols
                            .get(&l_pos)
                            .map(|(_, e)| e.clone())
                            .unwrap_or_else(|| col_ref_expr(inputs, l_pos));
                        let r_expr = full_coalesce_cols
                            .get(&r_pos)
                            .map(|(_, e)| e.clone())
                            .unwrap_or_else(|| col_ref_expr(inputs, r_pos));
                        on_exprs.push(Expr::BinaryOp {
                            left: Box::new(l_expr.clone()),
                            op: BinaryOperator::Eq,
                            right: Box::new(r_expr.clone()),
                        });
                        hidden_using_cols.insert(r_pos);
                        let merged = match jtype {
                            JoinType::Right => r_expr,
                            JoinType::Full => {
                                let coalesced = Expr::Function(sqlparser::ast::Function {
                                    name: sqlparser::ast::ObjectName(vec![Ident::new("COALESCE")]),
                                    uses_odbc_syntax: false,
                                    parameters: sqlparser::ast::FunctionArguments::None,
                                    args: sqlparser::ast::FunctionArguments::List(
                                        sqlparser::ast::FunctionArgumentList {
                                            duplicate_treatment: None,
                                            args: vec![
                                                sqlparser::ast::FunctionArg::Unnamed(
                                                    sqlparser::ast::FunctionArgExpr::Expr(l_expr),
                                                ),
                                                sqlparser::ast::FunctionArg::Unnamed(
                                                    sqlparser::ast::FunctionArgExpr::Expr(r_expr),
                                                ),
                                            ],
                                            clauses: vec![],
                                        },
                                    ),
                                    filter: None,
                                    null_treatment: None,
                                    over: None,
                                    within_group: vec![],
                                });
                                full_coalesce_cols.insert(l_pos, (name.clone(), coalesced.clone()));
                                coalesced
                            }
                            JoinType::Inner | JoinType::Left | JoinType::Semi | JoinType::Anti => {
                                l_expr
                            }
                        };
                        merged_using_exprs.insert(name.to_ascii_lowercase(), merged);
                    }
                }
                Some(JoinConstraint::None) | None => {}
            }
            let node_id = node_on_exprs.len();
            node_on_exprs.push(on_exprs);
            left = JoinTree::Join {
                node_id,
                left: Box::new(left),
                right: Box::new(right),
                join_type: jtype,
                left_start,
                left_end,
                right_start,
                right_end,
            };
        }
        Ok(Some(left))
    }

    let mut join_tree: Option<JoinTree> = None;
    if let Some(source) = candidates {
        debug_assert!(select.from.is_empty());
        inputs.push(source);
        join_tree = Some(JoinTree::Leaf(0));
    }
    let mut apply = None;
    if crate::series::is_apply(query) {
        let first = &select.from[0];
        let right = first
            .joins
            .first()
            .map_or_else(|| &select.from[1].relation, |join| &join.relation);
        let Some(left) = compile_source_factor(
            &first.relation,
            JoinType::Inner,
            &mut used_aliases,
            shared,
            view,
            context,
            cancel,
            true,
        )?
        else {
            return Ok(None);
        };
        let mut table = sqlparser::ast::TableWithJoins {
            relation: right.clone(),
            joins: Vec::new(),
        };
        let original = crate::series::source(&table)?.expect("validated APPLY source");
        let alias = original.alias.clone();
        let column = original.column().to_owned();
        let TableFactor::Table {
            args: Some(args), ..
        } = &mut table.relation
        else {
            unreachable!("validated APPLY arguments");
        };
        let mut exprs = args
            .args
            .iter()
            .map(|arg| {
                let sqlparser::ast::FunctionArg::Unnamed(sqlparser::ast::FunctionArgExpr::Expr(
                    expr,
                )) = arg
                else {
                    unreachable!("validated APPLY expression");
                };
                expr.clone()
            })
            .collect::<Vec<_>>();
        let bind_inputs = [(left.binding_factor.clone(), left.schema.clone())];
        crate::bind::columns::bind_inner_slots(&bind_inputs, &mut exprs)?;
        for (arg, expr) in args.args.iter_mut().zip(exprs) {
            *arg =
                sqlparser::ast::FunctionArg::Unnamed(sqlparser::ast::FunctionArgExpr::Expr(expr));
        }
        let mut left_schema = left.schema.clone();
        for (index, field) in left_schema.fields.iter_mut().enumerate() {
            field.name = InternalRef::join_slot_name(index);
        }
        let mut source = crate::series::source(&table)?.expect("bound APPLY source");
        source.set_column(&column);
        let (_, schema) = source.plan_at(context, true, Some(&left_schema), &[])?;
        inputs.push(left);
        inputs.push(ParsedSource {
            scope_depth: 0,
            alias,
            binding_factor: right.clone(),
            schema,
            column_labels: None,
            base_table: None,
            is_virtual_system: false,
            derived_op: None,
            est_rows: 1024,
            join_type: JoinType::Inner,
            include_row_key: false,
        });
        apply = Some((table, left_schema, column));
    }
    for item in select.from.iter().filter(|_| apply.is_none()) {
        let Some(tree) = parse_table_with_joins(
            item,
            &mut inputs,
            &mut used_aliases,
            &mut has_outer_join,
            &mut node_on_exprs,
            &mut hidden_using_cols,
            &mut merged_using_exprs,
            &mut full_coalesce_cols,
            shared,
            view,
            context,
            cancel,
            need_rows_hint,
        )?
        else {
            return Ok(None);
        };
        join_tree = Some(match join_tree {
            None => tree,
            Some(prev) => {
                let (left_start, left_end) = prev.range();
                let (right_start, right_end) = tree.range();
                let node_id = node_on_exprs.len();
                node_on_exprs.push(Vec::new());
                JoinTree::Join {
                    node_id,
                    left: Box::new(prev),
                    right: Box::new(tree),
                    join_type: JoinType::Inner,
                    left_start,
                    left_end,
                    right_start,
                    right_end,
                }
            }
        });
    }

    if context.lock_trace.is_some() || has_update_row_key(query) {
        for src in &mut inputs {
            if !src.is_virtual_system && src.base_table.is_some() {
                src.include_row_key = true;
                src.schema.fields.push(row_key_field());
            }
        }
    }

    Ok(Some(ParsedSelect {
        select,
        distinct,
        group_exprs,
        limit,
        offset,
        has_outer_join,
        join_tree,
        node_on_exprs,
        hidden_using_cols,
        merged_using_exprs,
        full_coalesce_cols,
        inputs,
        apply,
    }))
}

pub(super) struct BoundClauses {
    pub(super) all_exprs: Vec<Expr>,
    pub(super) where_range: std::ops::Range<usize>,
    pub(super) node_on_ranges: Vec<std::ops::Range<usize>>,
    pub(super) select_range: std::ops::Range<usize>,
    pub(super) projections: Vec<Option<Expr>>,
    pub(super) select_names: Vec<String>,
    pub(super) group_range: std::ops::Range<usize>,
    pub(super) having_index: Option<usize>,
    pub(super) order_range: std::ops::Range<usize>,
    pub(super) order_specs: Vec<(bool, Option<bool>)>,
    pub(super) explicit_order: bool,
    pub(super) filter_fulltext_projection: bool,
    pub(super) ranges: Vec<std::ops::Range<usize>>,
    pub(super) global_info: Vec<(usize, usize, Kind)>,
    pub(super) has_json_widths: bool,
    pub(super) corr_joins: Vec<CorrelatedJoinSpec>,
}

pub(super) fn select_item_name(item: &SelectItem, index: usize) -> String {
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

pub(super) fn trace_output_runtime_target(
    op: &PhysicalOp,
    out_slot: usize,
    view: &View<'_>,
) -> Option<RuntimeTarget> {
    let target = trace_output_scan(op, out_slot, view)?;
    target.kind.is_integer().then_some(target)
}

pub(super) fn trace_output_scan(
    op: &PhysicalOp,
    out_slot: usize,
    view: &View<'_>,
) -> Option<RuntimeTarget> {
    match op {
        PhysicalOp::ColumnScan(scan) => {
            let &(_, col) = scan.output_sources.get(out_slot)?;
            let (_, schema) = view.column_table(&scan.table).ok()??;
            let kind = schema.fields.get(col)?.kind.clone();
            Some(RuntimeTarget {
                scan_id: scan.scan_id,
                column: col,
                kind,
            })
        }
        PhysicalOp::Derived(op) => {
            if op.view_scope.is_some() {
                None
            } else {
                trace_output_scan(&op.plan.root, out_slot, view)
            }
        }
        PhysicalOp::Filter(f) => trace_output_scan(&f.input, out_slot, view),
        PhysicalOp::Project(p) => match p.exprs.get(out_slot)? {
            BoundExpr::Slot { slot, .. } => trace_output_scan(&p.input, slot.0 as usize, view),
            _ => None,
        },
        PhysicalOp::HashAggregate(a) => match a.group_by.get(out_slot)? {
            BoundExpr::Slot { slot, .. } => trace_output_scan(&a.input, slot.0 as usize, view),
            _ => None,
        },
        PhysicalOp::HashJoin(j) => match *j.output_sources.get(out_slot)? {
            JoinOutputSlot::Probe(slot) => trace_output_scan(&j.probe, slot, view),
            JoinOutputSlot::Build(col) if j.join_type == JoinType::Inner => {
                let b_slot = j.build_projected.get(col)?;
                trace_output_scan(&j.build, b_slot.0 as usize, view)
            }
            JoinOutputSlot::Build(_) => None,
        },
        PhysicalOp::NestedLoopJoin(j) => match *j.output_sources.get(out_slot)? {
            JoinOutputSlot::Probe(slot) => trace_output_scan(&j.probe, slot, view),
            JoinOutputSlot::Build(col) if j.join_type == JoinType::Inner => {
                let b_slot = j.build_projected.get(col)?;
                trace_output_scan(&j.build, b_slot.0 as usize, view)
            }
            JoinOutputSlot::Build(_) => None,
        },
        PhysicalOp::OneRow
        | PhysicalOp::CandidateInput
        | PhysicalOp::Apply(_)
        | PhysicalOp::TableFunction(_)
        | PhysicalOp::Set(_)
        | PhysicalOp::Limit(_)
        | PhysicalOp::Spool(_)
        | PhysicalOp::Window(_)
        | PhysicalOp::Sort(_) => None,
    }
}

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

pub(super) fn expand_select_wildcards(
    projection: &[SelectItem],
    parsed: &ParsedSelect<'_>,
    view: &View<'_>,
    lock_trace: bool,
) -> Result<Vec<SelectItem>> {
    if parsed.inputs.is_empty()
        && projection
            .iter()
            .any(|item| matches!(item, SelectItem::Wildcard(_)))
    {
        return Err(crate::bind::no_tables_used());
    }
    let mut expanded_items: Vec<SelectItem> = Vec::with_capacity(projection.len());
    for item in projection {
        match item {
            SelectItem::Wildcard(_) => {
                let single_input = parsed.inputs.len() == 1;
                for (t_idx, src) in parsed.inputs.iter().enumerate() {
                    if single_input
                        && src.is_virtual_system
                        && let Some(name) = src.base_table.as_deref()
                        && let Some(table) = view.virtual_system_table(name)?
                    {
                        table.check_complete_column_support()?;
                    }
                    for (c_idx, field) in src.schema.fields.iter().enumerate() {
                        if (lock_trace && c_idx + 1 == src.schema.fields.len())
                            || parsed.hidden_using_cols.contains(&(t_idx, c_idx))
                        {
                            continue;
                        }
                        if let Some((alias, coalesced)) =
                            parsed.full_coalesce_cols.get(&(t_idx, c_idx))
                        {
                            expanded_items.push(SelectItem::ExprWithAlias {
                                expr: coalesced.clone(),
                                alias: Ident::new(alias),
                            });
                        } else {
                            expanded_items.push(SelectItem::UnnamedExpr(Expr::CompoundIdentifier(
                                vec![Ident::new(&src.alias), Ident::new(&field.name)],
                            )));
                        }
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
                    return Err(crate::bind::missing_table_qualifier(target_alias));
                };
                if parsed.inputs.len() == 1
                    && src.is_virtual_system
                    && let Some(name) = src.base_table.as_deref()
                    && let Some(table) = view.virtual_system_table(name)?
                {
                    table.check_complete_column_support()?;
                }
                let width = src.schema.fields.len() - usize::from(lock_trace);
                for field in &src.schema.fields[..width] {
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
    Ok(expanded_items)
}

pub(super) fn bind_select_clauses(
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
        if InternalRef::is_join_slot_name(&id.value) || is_input_col(&id.value) {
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
        if !matches!(&source.derived_op, Some(PhysicalOp::CandidateInput)));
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
                && !InternalRef::is_join_slot_name(&name.value)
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

pub(super) fn window_slot_index(expr: &Expr) -> Option<usize> {
    let Expr::Identifier(id) = crate::bind::unparenthesized(expr) else {
        return None;
    };
    InternalRef::window_slot_from_name(&id.value)
}

pub(super) fn apply_window_op(
    input_op: PhysicalOp,
    input_schema: Schema,
    mut proj_exprs: Vec<Expr>,
    context: EvalContext<'_>,
) -> Result<(PhysicalOp, Vec<Expr>, Vec<Kind>)> {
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
        crate::execute::window::plan(&win_query, Some(&input_schema), context)?;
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
pub(super) fn build_output_pipeline(
    input_op: PhysicalOp,
    base_slots: &HashMap<usize, (SlotId, Kind)>,
    clauses: &BoundClauses,
    inputs: &[ParsedSource],
    apply_json_widths: bool,
    distinct: bool,
    has_group_by: bool,
    mut limit: Option<usize>,
    offset: usize,
    subqueries: Vec<SubqueryPlan>,
    cenv: &CompileEnv<'_>,
) -> Result<Option<(PhysicalPlan, Schema, Vec<Column>)>> {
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

    let (root_op, mut post_kinds, hidden_order_slots) = if has_aggregates {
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
            crate::aggregate::core::scalar_key(bound.kind())?;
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
        let mut agg_op = PhysicalOp::HashAggregate(HashAggregateOp {
            input: Box::new(input_op),
            group_by: bound_groups,
            aggregates: aggregates.specs,
            output_schema: crate::execute::schema(post_agg_kinds.clone()),
            json_distinct: false,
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
            )?
            else {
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
        let mut win_input_schema = crate::execute::schema(post_agg_kinds.clone());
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
            )?
            else {
                return Ok(None);
            };
            proj_kinds.push(bound.kind().clone());
            proj_exprs.push(bound);
        }
        let proj_op = PhysicalOp::Project(ProjectOp {
            input: Box::new(post_win_op),
            exprs: proj_exprs,
            output_schema: crate::execute::schema(proj_kinds.clone()),
            split_count: None,
        });
        (proj_op, proj_kinds, order_matching_select)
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
            field.name = InternalRef::join_slot_name(g);
            field.kind = kind.clone();
        }
        let (mut post_win_op, win_rewritten, win_kinds) =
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
        // An unordered LIMIT can restrict projection evaluation. Keep the
        // original order when projection contributes to row selection.
        if offset == 0
            && !distinct
            && !filters_projection
            && order_matching_select.is_empty()
            && let Some(count) = limit.take()
        {
            post_win_op = PhysicalOp::Limit(LimitOp {
                input: Box::new(post_win_op),
                limit: Some(count),
                offset: 0,
            });
        }
        let proj_op = PhysicalOp::Project(ProjectOp {
            input: Box::new(post_win_op),
            exprs: proj_exprs,
            output_schema: crate::execute::schema(proj_kinds.clone()),
            split_count,
        });
        (proj_op, proj_kinds, order_matching_select)
    };

    let mut logical = LogicalPlan::Physical(root_op);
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
            } else {
                crate::aggregate::core::scalar_key(kind)?;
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
        logical = LogicalPlan::HashAggregate {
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
    let root_op = logical.lower();

    let mut out_schema = crate::execute::schema(post_kinds[..select_ast.len()].to_vec());
    let mut columns = Vec::with_capacity(select_ast.len());
    for ((field, name), s_expr) in out_schema
        .fields
        .iter_mut()
        .zip(&clauses.select_names)
        .zip(select_ast)
    {
        field.name = name.clone();
        if super::subquery::detached_probe(s_expr).is_none()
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
    let plan = PhysicalPlan {
        root: root_op,
        output_width: select_ast.len(),
        subqueries,
        division_by_zero_is_error: cenv.context.division_by_zero_is_error,
    };
    Ok(Some((plan, out_schema, columns)))
}

pub(super) type CompiledSelectPlan = (PhysicalPlan, Schema, Vec<Column>, u64, Vec<Option<Expr>>);

pub(super) fn derived_nesting_depth(query: &Query) -> usize {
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

pub(super) fn compile_select_with_state(
    query: &Query,
    shared: &mut SharedCompile,
    view: &View<'_>,
    context: EvalContext<'_>,
    cancel: &AtomicBool,
) -> Result<Option<CompiledSelectPlan>> {
    compile_select_input(query, shared, view, context, cancel, None)
}

pub(super) fn compile_select_input(
    query: &Query,
    shared: &mut SharedCompile,
    view: &View<'_>,
    context: EvalContext<'_>,
    cancel: &AtomicBool,
    candidates: Option<ParsedSource>,
) -> Result<Option<CompiledSelectPlan>> {
    if matches!(query.body.as_ref(), SetExpr::Query(_)) {
        let mut query = query.clone();
        crate::sql::flatten_select(&mut query)?;
        return compile_select_with_state(&query, shared, view, context, cancel);
    }
    if matches!(query.body.as_ref(), SetExpr::SetOperation { .. }) {
        return super::set::compile(query, shared, view, context, cancel);
    }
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
    if (uses_fulltext || crate::sql::rank_mode(query).is_some())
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
            Some(query)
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
    build_select_plan(parsed, clauses, subqueries, query, view, shared, &cenv)
}

fn build_select_plan(
    mut parsed: ParsedSelect<'_>,
    mut clauses: BoundClauses,
    subqueries: Vec<SubqueryPlan>,
    query: &Query,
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
    if parsed.inputs.len() == 1 && crate::execute::window::needed(query) {
        for slot in 0..parsed.inputs[0].schema.fields.len() {
            top_slots.insert(slot);
        }
    }

    if clauses.all_exprs[clauses.where_range.clone()]
        .iter()
        .any(crate::execute::window::contains_in_current_query)
    {
        return Err(Error::unsupported("ROW_NUMBER in WHERE is not implemented"));
    }

    if parsed.inputs.is_empty() {
        let base_slots = HashMap::new();
        let mut root_op = PhysicalOp::OneRow;
        let where_exprs = &clauses.all_exprs[clauses.where_range.clone()];
        if let Some(combined) = combine_conjuncts(where_exprs.to_vec()) {
            let Some(pred) = compile_bound_predicate(&combined, &|_| None, cenv)? else {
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
            subqueries,
            cenv,
        )?
        else {
            return Ok(None);
        };
        return Ok(Some((plan, schema, columns, 1, clauses.projections)));
    }

    let (current_op, current_globals, est_max_rows) = if let Some((table, left_schema, column)) =
        parsed.apply.take()
    {
        let globals = (0..clauses.global_info.len()).collect::<Vec<_>>();
        let needed = globals.iter().copied().collect();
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
        let mut output_schema = left_schema.clone();
        output_schema
            .fields
            .extend(parsed.inputs[1].schema.fields.iter().cloned());
        let mut op = PhysicalOp::Apply(Box::new(ApplyOp {
            input: Box::new(leaf.op),
            table,
            left_schema,
            output_schema,
            column,
        }));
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
            op = PhysicalOp::Filter(FilterOp {
                input: Box::new(op),
                predicate,
            });
        }
        (op, globals, est_rows)
    } else if parsed.has_outer_join {
        let table_count = parsed.inputs.len();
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
            )?
            .is_none()
                || collect_node_on_preds(
                    right,
                    clauses,
                    table_count,
                    leaf_predicates,
                    on_exprs_by_node,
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
            let range = clauses.node_on_ranges[*node_id].clone();
            let mut on_expanded = Vec::new();
            for e in &clauses.all_exprs[range] {
                on_expanded.extend(expand_where_conjunct(e, table_count, &clauses.global_info));
            }
            for expr in on_expanded {
                let mut slots = BTreeSet::new();
                if !collect_slots(&expr, &mut slots) {
                    return Ok(None);
                }
                let mut mask = TableMask::default();
                for &slot in &slots {
                    let Some(&(tbl, _, ref kind)) = clauses.global_info.get(slot) else {
                        return Ok(None);
                    };
                    if !supported_column_kind(kind) {
                        return Ok(None);
                    }
                    mask.insert(tbl);
                }
                if let Some(t) = mask.single_index() {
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
        )?
        .is_none()
        {
            return Ok(None);
        }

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
            let Some((mut mask, has_synthetic)) = predicate_slot_mask(
                &slots,
                table_count,
                &clauses.global_info,
                &clauses.corr_joins,
            ) else {
                return Ok(None);
            };
            if !has_synthetic
                && let Some(t) = mask.single_index()
                && !nullable_tables.intersects(&mask)
            {
                leaf_predicates[t].push(expr);
            } else {
                if mask.is_empty() && table_count > 0 {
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
        if all_needed
            .iter()
            .any(|&slot| !supported_column_kind(&clauses.global_info[slot].2))
        {
            return Ok(None);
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
        let Some((current_op, current_globals)) = assemble_outer_join_tree(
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
        let mut all_preds: Vec<Expr> = clauses.all_exprs[clauses.where_range.clone()].to_vec();
        for range in &clauses.node_on_ranges {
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
        if all_needed
            .iter()
            .any(|&slot| !supported_column_kind(&clauses.global_info[slot].2))
        {
            return Ok(None);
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

pub(in crate::execute) enum CompileMode {
    Execute,
    Describe,
}

pub(in crate::execute) fn compile_select(
    query: &Query,
    view: &View<'_>,
    context: EvalContext<'_>,
    cancel: &AtomicBool,
    mode: CompileMode,
) -> Result<Option<CompiledSelectPlan>> {
    let bind_only = !matches!(mode, CompileMode::Execute);
    // Both protocol paths compile the same plain SELECT and admit the
    // same scoped subqueries before either can open a physical plan.
    let view_definition = context
        .subqueries
        .is_some_and(|subqueries| subqueries.is_view_definition());
    let scoped_subquery_limit = context.outer.is_none()
        && !view_definition
        && query.with.is_none()
        && !crate::sql::is_multi(query)
        && !crate::sql::has_derived_source(query)
        && !crate::series::uses(query)
        && plain_select(query).is_some_and(|select| !crate::sql::has_group_keys(select));
    let mut shared = SharedCompile {
        limited_subqueries: scoped_subquery_limit.then(Vec::new),
        check_stored_prepare: bind_only && !view_definition,
        ..SharedCompile::default()
    };
    let context = EvalContext {
        binding_only: bind_only,
        ..context
    };
    shared.count_in_query(query);
    compile_select_with_state(query, &mut shared, view, context, cancel)
}
