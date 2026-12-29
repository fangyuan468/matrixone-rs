//! SELECT input binding, scope metadata and traceable source columns.
use super::{
    SharedCompile, TableMask,
    expr::split_conjuncts,
    logical::{BoundDerived, BoundQuery, LogicalPlan, SpoolRef},
    slots::{PARAMETER_ALIAS, ROW_KEY_NAME, UPDATE_ROW_KEY_NAME},
};
use crate::{
    context::EvalContext,
    execute::{
        expression::BoundExpr,
        plan::{JoinOutputSlot, JoinType, RuntimeTarget},
    },
    storage::View,
    types::{Error, Kind, Result, Schema},
};
use sqlparser::ast::{
    BinaryOperator, Distinct, Expr, GroupByExpr, Ident, JoinConstraint, JoinOperator, Query,
    Select, SelectItem, SetExpr, TableFactor,
};
use std::collections::BTreeSet;
use std::sync::{Arc, atomic::AtomicBool};

fn is_parameter_source(factor: &TableFactor) -> bool {
    matches!(factor, TableFactor::Table { name, alias: None, args: None, .. }
        if matches!(name.0.as_slice(), [id]
            if id.quote_style == Some('[') && id.value == PARAMETER_ALIAS))
}

pub(super) struct CorrelatedEdge {
    pub(super) inner_global: usize,
    pub(super) outer_global: usize,
}

pub(super) struct CorrelatedJoinSpec {
    pub(super) join_type: JoinType,
    pub(super) build_op: LogicalPlan,
    pub(super) inner_globals: Vec<usize>,
    pub(super) inner_info: Vec<(usize, usize, Kind)>,
    pub(super) corr_edges: Vec<CorrelatedEdge>,
    pub(super) corr_residuals: Vec<Expr>,
    pub(super) req_outer_mask: super::TableMask,
    pub(super) req_outer_globals: BTreeSet<usize>,
    pub(super) syn_global: usize,
}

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
    if !query.limit_by.is_empty() {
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

    pub(super) fn collect_nullable(&self, out: &mut TableMask) {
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
    pub(super) derived_op: Option<LogicalPlan>,
    pub(super) est_rows: u64,
    pub(super) join_type: JoinType,
    pub(super) include_row_key: bool,
}

impl ParsedSource {
    pub(super) fn column_label(&self, column: usize) -> String {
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
    pub(super) apply: Option<(crate::series::BoundSource, Schema)>,
}

#[allow(clippy::too_many_arguments)]
fn compile_source_factor(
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
        && is_parameter_source(factor)
    {
        let alias = PARAMETER_ALIAS.to_owned();
        used_aliases.push(alias.clone());
        return Ok(Some(ParsedSource {
            scope_depth: 0,
            alias,
            binding_factor: factor.clone(),
            schema: schema.clone(),
            column_labels: None,
            base_table: None,
            is_virtual_system: false,
            derived_op: Some(LogicalPlan::CandidateInput),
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
                        Ok(shared
                            .compile_query(query, view, context, cancel, None)?
                            .map(|(plan, schema, _, rows, _)| crate::context::BoundViewPlan {
                                plan: Box::new(plan),
                                schema,
                                rows,
                            }))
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
                    .downcast::<BoundQuery>()
                    .map_err(|_| Error::unsupported("invalid bound view plan"))?;
                derived_op = Some(LogicalPlan::Derived(Box::new(BoundDerived {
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
                        .find(|(query, ..)| shared.query_meta.same_plan(query, subquery))
                })
                .flatten();
            let (op, mut schema, est_rows) = if let Some((_, spool, _, rows)) = cached {
                (
                    LogicalPlan::Spool(spool.clone()),
                    spool.schema.clone(),
                    *rows,
                )
            } else {
                let previous = std::mem::replace(&mut shared.in_derived, true);
                let compiled = shared.compile_query(subquery, view, inner_context, cancel, None);
                shared.in_derived = previous;
                let Some((plan, mut schema, _, rows, _)) = compiled? else {
                    return Ok(None);
                };
                let op = if share {
                    let spool = Arc::new(SpoolRef {
                        id: shared.spools.len(),
                        schema: schema.clone(),
                        safe_candidate: plan.is_safe_candidate(),
                    });
                    shared
                        .spools
                        .push((subquery.as_ref().clone(), spool.clone(), plan, rows));
                    LogicalPlan::Spool(spool)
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
                    LogicalPlan::Derived(Box::new(BoundDerived {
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
            let Some(series_src) = crate::series::bind_source(factor)? else {
                return Ok(None);
            };
            let (_, schema) = series_src.borrowed().plan(context, true)?;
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
                derived_op: Some(LogicalPlan::TableFunction {
                    source: Box::new(series_src),
                    label: if shared.explain {
                        factor.to_string()
                    } else {
                        String::new()
                    },
                    schema,
                }),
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

pub(super) fn parse_select_inputs_with_candidates<'a>(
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
        let Some(mut source) = crate::series::bind_source(right)? else {
            return Ok(None);
        };
        let alias = source.alias.clone();
        // Retain UNNEST's original column label when replacing argument names.
        let bind_inputs = [(left.binding_factor.clone(), left.schema.clone())];
        crate::bind::columns::bind_inner_slots(&bind_inputs, &mut source.args)?;
        let mut left_schema = left.schema.clone();
        for (index, field) in left_schema.fields.iter_mut().enumerate() {
            field.name = crate::bind::columns::input_slot_name(index);
        }
        let (_, schema) = source
            .borrowed()
            .plan_at(context, true, Some(&left_schema), &[])?;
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
        apply = Some((source, left_schema));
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
    op: &LogicalPlan,
    out_slot: usize,
    view: &View<'_>,
) -> Option<RuntimeTarget> {
    let target = trace_output_scan(op, out_slot, view)?;
    target.kind.is_integer().then_some(target)
}

pub(super) fn trace_output_scan(
    op: &LogicalPlan,
    out_slot: usize,
    view: &View<'_>,
) -> Option<RuntimeTarget> {
    match op {
        LogicalPlan::Scan(scan) => {
            let &col = scan.columns.get(out_slot)?;
            let (_, schema) = view.column_table(&scan.table).ok()??;
            let kind = schema.fields.get(col)?.kind.clone();
            Some(RuntimeTarget {
                scan_id: scan.scan_id,
                column: col,
                kind,
            })
        }
        LogicalPlan::Derived(op) => {
            if op.view_scope.is_some() {
                None
            } else {
                trace_output_scan(&op.plan.root, out_slot, view)
            }
        }
        LogicalPlan::Filter { input, .. } => trace_output_scan(input, out_slot, view),
        LogicalPlan::Project { input, exprs, .. } => match exprs.get(out_slot)? {
            BoundExpr::Slot { slot, .. } => trace_output_scan(input, slot.0 as usize, view),
            _ => None,
        },
        LogicalPlan::Aggregate {
            input, group_by, ..
        } => match group_by.get(out_slot)? {
            BoundExpr::Slot { slot, .. } => trace_output_scan(input, slot.0 as usize, view),
            _ => None,
        },
        LogicalPlan::Join(j) => match *j.output_sources.get(out_slot)? {
            JoinOutputSlot::Probe(slot) => trace_output_scan(&j.probe, slot, view),
            JoinOutputSlot::Build(col) if j.join_type == JoinType::Inner => {
                let b_slot = j.build_projected.get(col)?;
                trace_output_scan(&j.build, b_slot.0 as usize, view)
            }
            JoinOutputSlot::Build(_) => None,
        },
        LogicalPlan::OneRow
        | LogicalPlan::CandidateInput
        | LogicalPlan::Apply { .. }
        | LogicalPlan::TableFunction { .. }
        | LogicalPlan::Set(_)
        | LogicalPlan::Limit { .. }
        | LogicalPlan::Spool(_)
        | LogicalPlan::Window { .. }
        | LogicalPlan::Sort { .. } => None,
    }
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

/// At this point the table function has already checked its arity and SQL
/// types. Only direct integer columns and literal values bypass row binding.
pub(super) fn bind_apply_source(
    source: crate::series::BoundSource,
    schema: &Schema,
    globals: &[usize],
) -> crate::execute::plan::ApplySource {
    use crate::execute::plan::{ApplySource, SeriesArgument};
    if source.is_integer_series(schema) {
        let args = source
            .args
            .iter()
            .map(|expr| {
                if let Some(global) = super::expr::slot_index(expr) {
                    let index = globals.iter().position(|g| *g == global)?;
                    return Some(SeriesArgument::Column(crate::batch::SlotId(
                        u16::try_from(index).ok()?,
                    )));
                }
                let literal = super::expr::literal_scalar(expr, Some(&Kind::Int))?;
                match literal.value() {
                    crate::types::Cell::Int(n) => Some(SeriesArgument::Constant(Some(*n))),
                    crate::types::Cell::Null => Some(SeriesArgument::Constant(None)),
                    _ => None,
                }
            })
            .collect::<Option<Vec<_>>>();
        if let Some(args) = args {
            return ApplySource::IntegerSeries(args);
        }
    }
    ApplySource::Function(source)
}
