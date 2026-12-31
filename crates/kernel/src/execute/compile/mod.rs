//! Bind SQL scopes and optimize the resulting logical query before execution.
use std::sync::{Arc, atomic::AtomicBool};

use sqlparser::ast::{
    Expr, FunctionArg, FunctionArgExpr, FunctionArguments, GroupByExpr, JoinConstraint,
    JoinOperator, Query, SelectItem, SetExpr, TableFactor,
};

use crate::{
    context::EvalContext,
    storage::View,
    types::{Column, Result, Schema},
};
use logical::{BoundQuery, SpoolRef};

mod aggregate;
mod expr;
mod group;
mod join;
mod join_order;
mod logical;
mod lower;
mod select;
mod set;
mod slots;
mod source;
mod subquery;
mod syntax;
#[cfg(test)]
mod tests;

pub(super) use lower::bind_subquery_for_row;
pub(super) use subquery::{describe_subquery_for_row, projection_nulls};

#[derive(Clone, Default, PartialEq, Eq)]
pub(super) struct TableMask(Vec<u64>);

impl TableMask {
    pub(super) fn for_sources(count: usize) -> Self {
        let mut mask = Self::default();
        for i in 0..count {
            mask.insert(i);
        }
        mask
    }

    pub(super) fn single(idx: usize) -> Self {
        let mut m = Self::default();
        m.insert(idx);
        m
    }

    pub(super) fn insert(&mut self, idx: usize) {
        let word = idx / 64;
        if word >= self.0.len() {
            self.0.resize(word + 1, 0);
        }
        self.0[word] |= 1u64 << (idx % 64);
    }

    pub(super) fn union_with(&mut self, other: &Self) {
        if other.0.len() > self.0.len() {
            self.0.resize(other.0.len(), 0);
        }
        for (a, b) in self.0.iter_mut().zip(&other.0) {
            *a |= *b;
        }
    }

    pub(super) fn is_subset_of(&self, other: &Self) -> bool {
        self.0.iter().enumerate().all(|(i, &w)| {
            let ow = other.0.get(i).copied().unwrap_or(0);
            (w & !ow) == 0
        })
    }

    pub(super) fn intersects(&self, other: &Self) -> bool {
        self.0.iter().zip(&other.0).any(|(&a, &b)| (a & b) != 0)
    }

    pub(super) fn count_ones(&self) -> usize {
        self.0.iter().map(|w| w.count_ones() as usize).sum()
    }

    pub(super) fn single_index(&self) -> Option<usize> {
        if self.count_ones() != 1 {
            return None;
        }
        for (i, &w) in self.0.iter().enumerate() {
            if w != 0 {
                return Some(i * 64 + w.trailing_zeros() as usize);
            }
        }
        None
    }

    pub(super) fn is_empty(&self) -> bool {
        self.0.iter().all(|&w| w == 0)
    }
}

#[derive(Default)]
pub(super) struct SharedCompile {
    check_stored_prepare: bool,
    explain: bool,
    limited_subqueries: Option<Vec<subquery::ScopedSubquery>>,
    view_stack: Vec<String>,
    query_meta: crate::sql::ParsedQueryMeta,
    pub(super) derived_counts: Vec<(Query, usize)>,
    spools: Vec<(Query, Arc<SpoolRef>, BoundQuery, u64)>,
    pub(super) subquery_builds: Vec<SharedSubqueryBuild>,
    pub(super) next_scan_id: usize,
    pub(super) in_derived: bool,
    pub(super) set_branch: bool,
    pub(super) bind_without_outer: bool,
    pub(super) parameter_source: Option<Schema>,
}

pub(super) struct SharedSubqueryBuild {
    database: String,
    query: Query,
    binding: super::subquery::SubqueryBinding,
}

pub(super) struct BoundStatement {
    query: BoundQuery,
    spools: Vec<(BoundQuery, Schema)>,
}

type CompiledSelectPlan<P = BoundQuery> = (P, Schema, Vec<Column>, u64, Vec<Option<Expr>>);

pub(in crate::execute) enum CompileMode {
    Execute,
    Describe,
    Explain,
}

pub(in crate::execute) fn compile_select(
    input: crate::sql::SelectInput<'_>,
    view: &View<'_>,
    context: EvalContext<'_>,
    cancel: &AtomicBool,
    mode: CompileMode,
) -> Result<Option<CompiledSelectPlan<BoundStatement>>> {
    let query = input.query;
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
        && source::plain_select(query).is_some_and(|select| !crate::sql::has_group_keys(select));
    let mut shared = SharedCompile {
        query_meta: input.meta,
        explain: matches!(mode, CompileMode::Explain),
        limited_subqueries: scoped_subquery_limit.then(Vec::new),
        check_stored_prepare: bind_only && !view_definition,
        ..SharedCompile::default()
    };
    let context = EvalContext {
        binding_only: bind_only,
        ..context
    };
    shared.count_in_query(query);
    let Some((query, schema, columns, rows, projections)) =
        shared.compile_query(query, view, context, cancel, None)?
    else {
        return Ok(None);
    };
    let plan = BoundStatement {
        query,
        spools: shared.into_spools(),
    };
    Ok(Some((plan, schema, columns, rows, projections)))
}

impl SharedCompile {
    fn into_spools(self) -> Vec<(BoundQuery, Schema)> {
        self.spools
            .into_iter()
            .map(|(_, spool, plan, _)| (plan, spool.schema.clone()))
            .collect()
    }

    /// All query bodies, including nested view, set and dependent inputs, use
    /// the same statement state and share the scan-ID and spool namespaces.
    fn compile_query(
        &mut self,
        query: &Query,
        view: &View<'_>,
        context: EvalContext<'_>,
        cancel: &AtomicBool,
        candidates: Option<source::ParsedSource>,
    ) -> Result<Option<CompiledSelectPlan>> {
        match query.body.as_ref() {
            SetExpr::Query(_) => {
                let mut flat = query.clone();
                crate::sql::flatten_select(&mut flat)?;
                self.compile_query(&flat, view, context, cancel, None)
            }
            SetExpr::SetOperation { .. } => set::compile(query, self, view, context, cancel),
            _ => select::compile_plain(query, self, view, context, cancel, candidates),
        }
    }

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
        let select = match query.body.as_ref() {
            SetExpr::Select(select) => select,
            SetExpr::Query(inner) => return self.count_in_query(inner),
            SetExpr::SetOperation { left, right, .. } => {
                for branch in [left, right] {
                    self.count_in_query(&crate::sql::bare_query(branch.as_ref().clone()));
                }
                return;
            }
            _ => return,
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
                        .find(|(q, _)| self.query_meta.same_plan(q, subquery))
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
            .find(|(q, _)| self.query_meta.same_plan(q, query))
            .is_some_and(|(_, count)| *count >= 2)
    }
}
