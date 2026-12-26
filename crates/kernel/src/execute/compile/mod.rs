//! General SQL SELECT compilation into a composable PhysicalOp tree.
use std::sync::Arc;

use sqlparser::ast::{
    Expr, FunctionArg, FunctionArgExpr, FunctionArguments, GroupByExpr, JoinConstraint,
    JoinOperator, Query, SelectItem, SetExpr, TableFactor,
};

use super::physical::SpoolNode;
use crate::types::Schema;

mod aggregate;
mod expr;
mod group;
mod join;
mod join_order;
mod select;
mod set;
mod subquery;
#[cfg(test)]
mod tests;

pub(super) use select::{CompileMode, compile_select};
pub(super) use subquery::{bind_subquery_for_row, describe_subquery_for_row, projection_nulls};

pub(super) const SUBQUERY_PLACEHOLDER_PREFIX: &str = "__mors_subquery_";
pub(super) const CORR_PLACEHOLDER_PREFIX: &str = "__mors_corr_";
pub(super) const OUTER_SLOT_PREFIX: &str = "__mors_outer_";

#[derive(Clone, Default, PartialEq, Eq)]
pub(super) struct TableMask(Vec<u64>);

impl TableMask {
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
    limited_subqueries: Option<Vec<subquery::ScopedSubquery>>,
    view_stack: Vec<String>,
    pub(super) derived_counts: Vec<(Query, usize)>,
    pub(super) spools: Vec<(Query, Arc<SpoolNode>, Schema, u64)>,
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
    build: Arc<super::subquery::SharedBuild>,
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
