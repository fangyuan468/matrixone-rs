//! Admission and execution for a single ungrouped DECIMAL aggregate.
pub(super) mod dual_scan;
use std::ffi::OsString;
use std::sync::atomic::AtomicBool;

use sqlparser::ast::{
    BinaryOperator, Expr, FunctionArg, FunctionArgExpr, FunctionArguments, GroupByExpr, Query,
    SelectItem, SetExpr, TableFactor,
};

use super::aggregate::DecimalSum;
use super::expression::BoundExpr;
use super::scheduler::CpuPool;
use crate::batch::{
    BatchValue, DataChunk, SelectionVector, SlotId,
    lease::{Budget, Reservation},
};
use crate::context::EvalContext;
use crate::query::ParallelPredicate;
use crate::storage::{
    View,
    column_engine_read::{ColumnMask, ScanSpec},
};
use crate::types::{Cell, Error, Kind, Reply, Result, Schema, check_cancel};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Mode {
    Legacy,
    Auto,
    Vector,
}

impl Mode {
    pub(crate) fn parse(value: Option<OsString>) -> Result<Self> {
        match value.as_deref().and_then(|value| value.to_str()) {
            None if value.is_none() => Ok(Self::Auto),
            Some("legacy") => Ok(Self::Legacy),
            Some("auto") => Ok(Self::Auto),
            Some("vector") => Ok(Self::Vector),
            _ => Err(crate::types::bad(
                "MORS_EXEC_ENGINE must be legacy, auto or vector",
            )),
        }
    }

    fn unsupported(self, reason: &'static str) -> Result<Option<Reply>> {
        if self == Self::Vector {
            Err(Error::unsupported(format!("vector execution: {reason}")))
        } else {
            record(Self::Legacy, reason);
            Ok(None)
        }
    }
}

#[cfg(test)]
type TestReadHook = Option<Box<dyn Fn(usize)>>;

#[cfg(test)]
type TestCandidateReadHook = Option<Box<dyn Fn()>>;

#[cfg(test)]
thread_local! {
    pub(crate) static LAST_ROUTE: std::cell::Cell<Option<Mode>> = const { std::cell::Cell::new(None) };
    pub(crate) static LAST_STATS: std::cell::Cell<(u64, u64, u64, u64)> = const { std::cell::Cell::new((0, 0, 0, 0)) };
    pub(crate) static TEST_MODE: std::cell::Cell<Option<Mode>> = const { std::cell::Cell::new(None) };
    pub(crate) static TEST_PARENT_BUDGET: std::cell::RefCell<Option<Budget>> = const { std::cell::RefCell::new(None) };
    pub(crate) static TEST_QUERY_BUDGET: std::cell::RefCell<Option<Budget>> = const { std::cell::RefCell::new(None) };
    pub(crate) static TEST_READ_HOOK: std::cell::RefCell<TestReadHook> = const { std::cell::RefCell::new(None) };
    pub(crate) static TEST_CANDIDATE_READ_HOOK: std::cell::RefCell<TestCandidateReadHook> = const { std::cell::RefCell::new(None) };
    pub(super) static TEST_READ_ERROR: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    pub(super) static TEST_MORSEL_SUBMITTED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

#[cfg(test)]
pub(crate) struct TestModeGuard(Option<Mode>);

#[cfg(test)]
impl Drop for TestModeGuard {
    fn drop(&mut self) {
        TEST_MODE.set(self.0);
    }
}

#[cfg(test)]
pub(crate) fn with_legacy_mode() -> TestModeGuard {
    let previous = TEST_MODE.get();
    TEST_MODE.set(Some(Mode::Legacy));
    TestModeGuard(previous)
}

fn record(mode: Mode, _reason: &str) {
    #[cfg(test)]
    LAST_ROUTE.set(Some(mode));
    #[cfg(not(test))]
    let _ = mode;
}

enum AggregateInput<'a> {
    Product { left: &'a Expr, right: &'a Expr },
    Column(&'a Expr),
}

fn candidate(query: &Query) -> Option<(&sqlparser::ast::ObjectName, &Expr, AggregateInput<'_>)> {
    let SetExpr::Select(select) = query.body.as_ref() else {
        return None;
    };
    let [source] = select.from.as_slice() else {
        return None;
    };
    let TableFactor::Table {
        name,
        args: None,
        version: None,
        ..
    } = &source.relation
    else {
        return None;
    };
    if !source.joins.is_empty()
        || query.with.is_some()
        || query.order_by.is_some()
        || query.limit.is_some()
        || query.offset.is_some()
        || query.fetch.is_some()
        || !query.limit_by.is_empty()
        || !query.locks.is_empty()
        || select.distinct.is_some()
        || select.having.is_some()
        || !matches!(&select.group_by, GroupByExpr::Expressions(keys, modifiers)
            if keys.is_empty() && modifiers.is_empty())
    {
        return None;
    }
    let ([item], Some(predicate)) = (select.projection.as_slice(), &select.selection) else {
        return None;
    };
    let (SelectItem::UnnamedExpr(expr) | SelectItem::ExprWithAlias { expr, .. }) = item else {
        return None;
    };
    let input = sum_input(expr)?;
    let input = match crate::bind::unparenthesized(input) {
        Expr::BinaryOp {
            left,
            op: BinaryOperator::Multiply,
            right,
        } => AggregateInput::Product { left, right },
        column @ Expr::Identifier(_) => AggregateInput::Column(column),
        _ => return None,
    };
    Some((name, predicate, input))
}

pub(super) fn sum_input(expr: &Expr) -> Option<&Expr> {
    let Expr::Function(function) = crate::bind::unparenthesized(expr) else {
        return None;
    };
    if !function.name.to_string().eq_ignore_ascii_case("sum")
        || function.over.is_some()
        || function.filter.is_some()
        || function.null_treatment.is_some()
        || !function.within_group.is_empty()
        || !matches!(function.parameters, FunctionArguments::None)
    {
        return None;
    }
    let FunctionArguments::List(args) = &function.args else {
        return None;
    };
    if args.duplicate_treatment.is_some() || !args.clauses.is_empty() {
        return None;
    }
    let [FunctionArg::Unnamed(FunctionArgExpr::Expr(input))] = args.args.as_slice() else {
        return None;
    };
    Some(input)
}

struct Plan {
    predicate: ParallelPredicate,
    early: ColumnMask,
    late: ColumnMask,
    projection: BoundExpr,
    product_kind: Kind,
    parallel_product: bool,
}

impl Plan {
    fn bind(
        input: AggregateInput<'_>,
        filter: &Expr,
        schema: &Schema,
        context: EvalContext<'_>,
    ) -> Option<Self> {
        match input {
            AggregateInput::Product { left, right } => {
                Self::bind_product(left, right, filter, schema, context)
            }
            AggregateInput::Column(column) => Self::bind_column(column, filter, schema, context),
        }
    }

    fn bind_column(
        column: &Expr,
        filter: &Expr,
        schema: &Schema,
        context: EvalContext<'_>,
    ) -> Option<Self> {
        let Expr::Identifier(name) = crate::bind::unparenthesized(column) else {
            return None;
        };
        if crate::bind::is_unquoted_variable(name) {
            return None;
        }
        let index = crate::schema::field_index(schema, &name.value).ok()?;
        let kind = schema.fields[index].kind.clone();
        if !matches!(kind, Kind::Decimal(1..=38, _)) {
            return None;
        }
        let predicate = ParallelPredicate::new(filter, schema, context)?;
        let early = ColumnMask::new(predicate.columns.clone()).ok()?;
        let mut columns = vec![false; schema.fields.len()];
        columns[index] = true;
        let late = ColumnMask::new(columns).ok()?;
        Some(Self {
            predicate,
            early,
            late,
            projection: BoundExpr::Slot {
                slot: SlotId(index.try_into().ok()?),
                kind: kind.clone(),
            },
            product_kind: kind,
            parallel_product: false,
        })
    }

    fn bind_product(
        left: &Expr,
        right: &Expr,
        filter: &Expr,
        schema: &Schema,
        context: EvalContext<'_>,
    ) -> Option<Self> {
        fn slot(expr: &Expr, schema: &Schema) -> Option<(usize, Kind)> {
            let Expr::Identifier(name) = crate::bind::unparenthesized(expr) else {
                return None;
            };
            if crate::bind::is_unquoted_variable(name) {
                return None;
            }
            let index = crate::schema::field_index(schema, &name.value).ok()?;
            let kind = &schema.fields[index].kind;
            matches!(kind, Kind::Decimal(1..=38, _)).then(|| (index, kind.clone()))
        }
        let (left_index, left_kind) = slot(left, schema)?;
        let (right_index, right_kind) = slot(right, schema)?;
        let arithmetic = crate::decimal::arithmetic_plan(
            &BinaryOperator::Multiply,
            left,
            &left_kind,
            right,
            &right_kind,
        )
        .ok()??;
        let product_kind = arithmetic.result().clone();
        let bound_slot = |index: usize, kind: &Kind| {
            Some(Box::new(BoundExpr::Slot {
                slot: SlotId(index.try_into().ok()?),
                kind: kind.clone(),
            }))
        };
        let (
            Kind::Decimal(left_precision, left_scale),
            Kind::Decimal(right_precision, right_scale),
        ) = (&left_kind, &right_kind)
        else {
            return None;
        };
        // Both operands are schema-bounded DECIMALs. An exact coefficient fits
        // the product family, and its scale is unchanged. Wider products must
        // interleave SQL projection and SUM checks in physical input order.
        let parallel_product = left_precision + right_precision <= 38
            && matches!(product_kind, Kind::Decimal(38, scale) if scale == left_scale + right_scale);
        let projection = BoundExpr::Multiply {
            left: bound_slot(left_index, &left_kind)?,
            right: bound_slot(right_index, &right_kind)?,
            left_expr: Box::new(left.clone()),
            right_expr: Box::new(right.clone()),
            left_kind,
            right_kind,
            plan: arithmetic,
        };
        let predicate = ParallelPredicate::new(filter, schema, context)?;
        let early = ColumnMask::new(predicate.columns.clone()).ok()?;
        let mut columns = vec![false; schema.fields.len()];
        columns[left_index] = true;
        columns[right_index] = true;
        let late = ColumnMask::new(columns).ok()?;
        Some(Self {
            predicate,
            early,
            late,
            projection,
            product_kind,
            parallel_product,
        })
    }

    fn partial(
        &self,
        chunk: DataChunk,
        budget: &Budget,
        cancel: &AtomicBool,
    ) -> Result<PartialBatch> {
        let count = chunk.selected().len();
        let _scratch = budget.reserve(16_384)?;
        let ticket = budget.reserve(count * (std::mem::size_of::<Cell>() + 128))?;
        let mut products = Vec::with_capacity(count);
        let mut sum = DecimalSum::new_partial(self.product_kind.clone(), budget)?;
        for row in 0..count {
            check_cancel(cancel)?;
            let physical = chunk.selected().get(row)? as usize;
            let value = self.projection.row(&chunk, physical)?;
            sum.push_value(BatchValue::from_cell(&value))?;
            products.push(value);
        }
        Ok(PartialBatch {
            products,
            _ticket: ticket,
            sum,
        })
    }

    fn select_rows(
        &self,
        chunk: &DataChunk,
        budget: &Budget,
        cancel: &AtomicBool,
    ) -> Result<SelectionVector> {
        let count = chunk.selected().len();
        let _ticket = budget.reserve(count * std::mem::size_of::<u32>())?;
        let mut rows = Vec::with_capacity(count);
        for row in 0..count {
            check_cancel(cancel)?;
            if self.predicate.matches_values(true, |column| {
                chunk.value(
                    SlotId(
                        column
                            .try_into()
                            .map_err(|_| crate::types::bad("invalid filter slot"))?,
                    ),
                    row,
                )
            })? {
                rows.push(row as u32);
            }
        }
        SelectionVector::from_indices(budget, &rows)
    }
}

struct PartialBatch {
    // Keep a bounded copy for diagnostic replay when a prefix crosses the SUM limit.
    products: Vec<Cell>,
    _ticket: Reservation,
    sum: DecimalSum,
}

impl PartialBatch {
    fn merge(self, sum: &mut DecimalSum, cancel: &AtomicBool) -> Result<()> {
        sum.merge_partial(self.sum, |replay| {
            for value in &self.products {
                check_cancel(cancel)?;
                replay.push_value(BatchValue::from_cell(value))?;
            }
            Ok(())
        })
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct RowSlot {
    pub(super) depth: usize,
    pub(super) index: usize,
}

pub(crate) struct BoundRowSubquery {
    plan: super::subquery::SubqueryPlan,
    hash_mark: bool,
    slots: Vec<RowSlot>,
    state: super::subquery::SubqueryState,
}

pub(crate) struct RowSubqueryBudget {
    budget: Budget,
    _admission: Option<dual_scan::BudgetUser>,
    candidate_rows: std::sync::atomic::AtomicUsize,
}

impl RowSubqueryBudget {
    pub(crate) fn new(cancel: &AtomicBool) -> Result<Self> {
        let parent = ACTIVE_PLAN_BUDGET.with(|slot| slot.borrow().clone());
        let (budget, admission) = match parent {
            Some(parent) => (parent, None),
            None => shared_budget(cancel)?,
        };
        Ok(Self {
            budget: Budget::with_parent(QUERY_BUDGET_BYTES, &budget),
            _admission: admission,
            candidate_rows: std::sync::atomic::AtomicUsize::new(0),
        })
    }
}

impl BoundRowSubquery {
    pub(crate) fn bind(
        expression: Expr,
        outer: Option<&Schema>,
        view: &View<'_>,
        context: EvalContext<'_>,
        expected: Option<&Schema>,
        hash_mark: bool,
        budget: &RowSubqueryBudget,
    ) -> Result<Option<Self>> {
        let Some((plan, slots)) = super::compile::bind_subquery_for_row(
            expression,
            outer,
            view,
            context,
            context.cancel,
        )?
        else {
            return Ok(None);
        };
        let fields = expected.map_or(&[][..], |schema| schema.fields.as_slice());
        if plan.binding.values.len() != fields.len() {
            return Ok(None);
        }
        for (actual, field) in plan.binding.values.iter().zip(fields) {
            // Literal projections carry their exact width. A TEXT consumer
            // accepts that same Cell::Text without truncation or coercion.
            if actual != &field.kind
                && !(field.kind == crate::types::Kind::Text && actual.is_text())
            {
                return Ok(None);
            }
        }
        let state = super::subquery::SubqueryState::new(&budget.budget, 1)?;
        Ok(Some(Self {
            plan,
            hash_mark,
            slots,
            state,
        }))
    }

    pub(crate) fn is_correlated(&self) -> bool {
        !self.slots.is_empty()
    }

    pub(crate) fn probe(
        &self,
        row: &[Cell],
        left: &[Cell],
        view: &View<'_>,
        sequences: &crate::sequences::Sequences,
        context: EvalContext<'_>,
        budget: &RowSubqueryBudget,
    ) -> Result<Cell> {
        self.probe_with(
            |index| {
                row.get(index)
                    .cloned()
                    .ok_or_else(|| crate::types::bad("invalid subquery input row"))
            },
            left,
            view,
            sequences,
            context,
            budget,
        )
    }

    pub(crate) fn probe_with(
        &self,
        mut read: impl FnMut(usize) -> Result<Cell>,
        left: &[Cell],
        view: &View<'_>,
        sequences: &crate::sequences::Sequences,
        context: EvalContext<'_>,
        budget: &RowSubqueryBudget,
    ) -> Result<Cell> {
        use super::subquery::SubqueryResults;
        if matches!(
            self.plan.binding.mode,
            super::subquery::SubqueryMode::Compare { .. }
        ) && left.len() != self.plan.binding.values.len()
        {
            return Err(crate::bind::in_subquery_row_width(left.len()));
        }
        let mut args = self
            .slots
            .iter()
            .map(|slot| {
                if slot.depth == 0 {
                    return read(slot.index);
                }
                std::iter::successors(context.outer, |scope| scope.parent)
                    .nth(slot.depth - 1)
                    .and_then(|scope| scope.row)
                    .and_then(|row| row.get(slot.index))
                    .cloned()
                    .ok_or_else(|| crate::types::bad("missing enclosing subquery row"))
            })
            .collect::<Result<Vec<_>>>()?;
        args.extend_from_slice(left);
        self.with_runtime(view, sequences, context, budget, |runtime| {
            runtime.probe(0, self.hash_mark, &args)
        })
    }

    pub(crate) fn share_candidates(
        &self,
        other: &Self,
        view: &View<'_>,
        sequences: &crate::sequences::Sequences,
        context: EvalContext<'_>,
        budget: &RowSubqueryBudget,
    ) -> Result<()> {
        use super::expression::BoundExpr;
        use super::physical::PhysicalOp;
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
                        && !scan.include_row_key =>
                {
                    Some((&scan.table, scan.output_sources.get(slot)?.1))
                }
                _ => None,
            }
        }
        let (Some(a), Some(b)) = (&self.plan.dependent, &other.plan.dependent) else {
            return Ok(());
        };
        if self.slots != other.slots
            || a.equality != b.equality
            || a.range != b.range
            || [a, b].iter().any(|p| {
                p.prefix.is_some()
                    || p.limit_zero
                    || !p.reuse_partitions
                    || p.charge_scans
                    || !p.right.subqueries.is_empty()
            })
        {
            return Ok(());
        }
        let (small, wide) = if a.right.output_width <= b.right.output_width {
            (a, b)
        } else {
            (b, a)
        };
        if small.right.output_width == 0
            || (0..wide.right.output_width).any(|i| {
                let Some(column) = source(&wide.right.root, i) else {
                    return true;
                };
                i < small.right.output_width && source(&small.right.root, i) != Some(column)
            })
        {
            return Ok(());
        }
        self.with_runtime(view, sequences, context, budget, |runtime| {
            runtime.share_candidates(wide, &other.state)
        })
    }

    pub(crate) fn independent_in_keys(
        &self,
        view: &View<'_>,
        sequences: &crate::sequences::Sequences,
        context: EvalContext<'_>,
        budget: &RowSubqueryBudget,
    ) -> Result<Option<Vec<Vec<crate::keys::EqualityKey>>>> {
        self.with_runtime(view, sequences, context, budget, |runtime| {
            runtime.independent_in_keys(self.hash_mark)
        })
    }

    fn with_runtime<T>(
        &self,
        view: &View<'_>,
        sequences: &crate::sequences::Sequences,
        context: EvalContext<'_>,
        budget: &RowSubqueryBudget,
        consume: impl FnOnce(&super::subquery::SubqueryRuntime<'_, '_, '_, '_>) -> Result<T>,
    ) -> Result<T> {
        use super::{
            expression::EvalEnv,
            physical::{ExecContext, ExecutionStats, RuntimeFilterTable},
            subquery::SubqueryRuntime,
        };
        CpuPool::shared().run_nested(context.cancel, |coordinator| {
            let coordinator = std::cell::RefCell::new(coordinator);
            let filters = RuntimeFilterTable::new();
            let stats = ExecutionStats::default();
            let exec = ExecContext {
                view,
                sequences: Some(sequences),
                budget: &budget.budget,
                cancel: context.cancel,
                coordinator: &coordinator,
                stats: &stats,
                runtime_filters: &filters,
                eval_env: EvalEnv {
                    division_by_zero_is_error: context.division_by_zero_is_error,
                    subqueries: None,
                    context: Some(context),
                    view: Some(view),
                },
                limit_stop: None,
                candidates: None,
                charge_candidate_scans: false,
                dependent_candidate_rows: &budget.candidate_rows,
                lookup: None,
            };
            consume(&SubqueryRuntime {
                exec: &exec,
                plans: std::slice::from_ref(&self.plan),
                state: &self.state,
            })
        })
    }
}

pub(crate) struct Route {
    mode: Mode,
    cpu: &'static CpuPool,
}

fn is_core_select(query: &Query, view: &View<'_>, context: EvalContext<'_>) -> bool {
    if query.with.is_some() || crate::bind::has_subquery(query) {
        return false;
    }
    let SetExpr::Select(select) = query.body.as_ref() else {
        return false;
    };
    fn factor_is_core(factor: &TableFactor, view: &View<'_>, context: EvalContext<'_>) -> bool {
        match factor {
            TableFactor::Table { name, .. } => {
                if let Ok(full_name) = crate::schema::table_name(name, context.database)
                    && crate::views::definition(view, &full_name)
                        .ok()
                        .flatten()
                        .is_some()
                {
                    return false;
                }
                true
            }
            TableFactor::NestedJoin {
                table_with_joins,
                alias: None,
            } => {
                factor_is_core(&table_with_joins.relation, view, context)
                    && table_with_joins
                        .joins
                        .iter()
                        .all(|j| factor_is_core(&j.relation, view, context))
            }
            _ => false,
        }
    }
    select.from.iter().all(|item| {
        factor_is_core(&item.relation, view, context)
            && item
                .joins
                .iter()
                .all(|j| factor_is_core(&j.relation, view, context))
    })
}

impl Route {
    pub(crate) fn captures_read_ctes(&self) -> bool {
        let _ = self.mode;
        true
    }

    pub(crate) fn configured() -> Result<Self> {
        Ok(Self {
            mode: Mode::parse(std::env::var_os("MORS_EXEC_ENGINE"))?,
            cpu: CpuPool::shared(),
        })
    }

    pub(crate) fn wake(&self) {
        self.cpu.wake();
    }

    fn has_index_lookup(filter: Option<&Expr>, schema: &Schema, context: EvalContext<'_>) -> bool {
        crate::expr::primary_key(filter, schema, context).is_some()
            || crate::expr::primary_key_prefix(filter, schema, context).is_some()
            || crate::expr::secondary_lookup(filter, schema, context).is_some()
    }

    pub(crate) fn explain_general(
        &self,
        query: &Query,
        view: &View<'_>,
        context: EvalContext<'_>,
        cancel: &AtomicBool,
        prepare: bool,
    ) -> Result<Option<Reply>> {
        check_cancel(cancel)?;
        let (plan, _, _) = match super::compile::compile_select(
            query,
            view,
            context,
            cancel,
            super::compile::CompileMode::Describe,
        ) {
            Ok(Some(compiled)) => compiled,
            Ok(None) => return Ok(None),
            Err(error) if matches!(error.code, 1049 | 1146) => return Ok(None),
            Err(error) => return Err(error),
        };
        let mut lines = Vec::new();
        plan.root.explain_lines(0, &mut lines);
        Ok(Some(Reply {
            columns: vec![crate::types::Column::new(
                "TP QUERY PLAN".into(),
                &Kind::Text,
            )],
            rows: if prepare {
                vec![]
            } else {
                lines
                    .into_iter()
                    .map(|line| vec![crate::types::Cell::Text(line)])
                    .collect()
            },
            ..Reply::default()
        }))
    }

    pub(crate) fn select_general(
        &self,
        query: &Query,
        view: &View<'_>,
        sequences: &crate::sequences::Sequences,
        context: EvalContext<'_>,
        cancel: &AtomicBool,
    ) -> Result<Option<Reply>> {
        let mode = self.mode;
        #[cfg(test)]
        let mode = TEST_MODE.get().unwrap_or(mode);
        if mode == Mode::Legacy && !is_core_select(query, view, context) {
            return Ok(None);
        }
        self.select_general_inner(query, view, Some(sequences), context, cancel, None)
    }

    #[inline(never)]
    fn select_general_inner(
        &self,
        query: &Query,
        view: &View<'_>,
        sequences: Option<&crate::sequences::Sequences>,
        context: EvalContext<'_>,
        cancel: &AtomicBool,
        sink: Option<&mut crate::types::RowSink<'_>>,
    ) -> Result<Option<Reply>> {
        let cpu = self.cpu;
        check_cancel(cancel)?;
        let lock_root = context.lock_trace.filter(|_| !query.locks.is_empty());
        let (unbounded, lock_slice) = if lock_root.is_some() {
            let limit = query
                .limit
                .as_ref()
                .map(|expr| crate::expr::row_count(expr, context, "LIMIT"))
                .transpose()?
                .unwrap_or(u64::MAX);
            let offset = query
                .offset
                .as_ref()
                .map(|offset| crate::expr::row_count(&offset.value, context, "OFFSET"))
                .transpose()?
                .unwrap_or(0);
            let mut unbounded = query.clone();
            unbounded.locks.clear();
            if limit == 0 {
                (Some(unbounded), None)
            } else {
                unbounded.limit = None;
                unbounded.offset = None;
                (Some(unbounded), Some((offset, limit)))
            }
        } else {
            (None, None)
        };
        let (plan, schema, columns) = match super::compile::compile_select(
            unbounded.as_ref().unwrap_or(query),
            view,
            context,
            cancel,
            super::compile::CompileMode::Execute,
        ) {
            Ok(Some(compiled)) => compiled,
            Ok(None) => return Ok(None),
            Err(error) => return Err(error),
        };
        let reply = Reply {
            columns,
            result_schema: Some(schema),
            ..Reply::default()
        };
        let enclosing_budget = ACTIVE_PLAN_BUDGET.with(|slot| slot.borrow().clone());
        let (budget, _admission) = if let Some(parent) = &enclosing_budget {
            (Budget::with_parent(QUERY_BUDGET_BYTES, parent), None)
        } else {
            let (shared, admission) = shared_budget(cancel)?;
            (Budget::with_parent(QUERY_BUDGET_BYTES, &shared), admission)
        };
        #[cfg(test)]
        LAST_ROUTE.set(Some(Mode::Vector));
        let stats = super::physical::ExecutionStats::default();
        let run = |coordinator: &mut super::scheduler::Coordinator<'_>| {
            let previous = ACTIVE_PLAN_BUDGET.with(|slot| slot.replace(Some(budget.clone())));
            let _scope = ActivePlanBudget(previous);
            #[cfg(test)]
            record_test_read(&budget);
            #[cfg(test)]
            if TEST_READ_ERROR.get() {
                return Err(Error::new(1205, "HY000", "injected scan I/O failure"));
            }
            plan.run(
                reply,
                view,
                sequences,
                Some(context),
                &budget,
                cancel,
                coordinator,
                &stats,
                sink,
            )
        };
        let result = if enclosing_budget.is_some() {
            cpu.run_nested(cancel, run)
        } else {
            cpu.run_ready(
                cancel,
                false,
                |()| Ok(()),
                |coordinator, _| run(coordinator),
            )
        };
        #[cfg(test)]
        LAST_STATS.set((
            stats
                .spill_partitions
                .load(std::sync::atomic::Ordering::Relaxed),
            stats.spill_bytes.load(std::sync::atomic::Ordering::Relaxed),
            stats
                .runtime_filters
                .load(std::sync::atomic::Ordering::Relaxed),
            stats
                .rf_pruned_rows
                .load(std::sync::atomic::Ordering::Relaxed),
        ));
        let mut reply = result?;
        if let Some(trace) = context.lock_trace {
            let key_count = crate::sql::sources(query)?.len();
            let width = reply
                .columns
                .len()
                .checked_sub(key_count)
                .ok_or_else(crate::row_identity::unsupported)?;
            reply.columns.truncate(width);
            if let Some(schema) = &mut reply.result_schema {
                schema.fields.truncate(width);
            }
            for row in &mut reply.rows {
                let mut key = String::new();
                for cell in row.drain(width..) {
                    match cell {
                        crate::types::Cell::Text(part) => key.push_str(&part),
                        crate::types::Cell::Null => {}
                        _ => return Err(crate::row_identity::unsupported()),
                    }
                }
                if lock_root.is_some() {
                    trace.record(&key)?;
                } else {
                    row.push(crate::types::Cell::Text(key));
                }
            }
            if let Some((offset, limit)) = lock_slice {
                let offset = usize::try_from(offset).unwrap_or(usize::MAX);
                let limit = usize::try_from(limit).unwrap_or(usize::MAX);
                reply.rows.drain(..offset.min(reply.rows.len()));
                reply.rows.truncate(limit);
            }
        }
        Ok(Some(reply))
    }

    pub(crate) fn bind_query(
        query: &Query,
        view: &View<'_>,
        context: EvalContext<'_>,
        cancel: &AtomicBool,
    ) -> Result<Schema> {
        check_cancel(cancel)?;
        super::compile::compile_select(
            query,
            view,
            context,
            cancel,
            super::compile::CompileMode::Describe,
        )?
        .map(|(_, schema, _)| schema)
        .ok_or_else(|| Error::unsupported("query shape is not implemented"))
    }

    pub(crate) fn describe_select(
        query: &Query,
        view: &View<'_>,
        context: EvalContext<'_>,
        cancel: &AtomicBool,
        retain_plain_subquery_limit: bool,
    ) -> Result<Option<(Reply, Schema)>> {
        use super::compile::CompileMode;
        check_cancel(cancel)?;
        let mode = if retain_plain_subquery_limit {
            CompileMode::DescribePlain
        } else {
            CompileMode::Describe
        };
        Ok(
            super::compile::compile_select(query, view, context, cancel, mode)?.map(
                |(_, schema, columns)| {
                    (
                        Reply {
                            columns,
                            result_schema: Some(schema.clone()),
                            ..Reply::default()
                        },
                        schema,
                    )
                },
            ),
        )
    }

    pub(crate) fn select_general_for_caller(
        query: &Query,
        view: &View<'_>,
        sequences: Option<&crate::sequences::Sequences>,
        context: EvalContext<'_>,
        cancel: &AtomicBool,
        prepare: bool,
        sink: Option<&mut crate::types::RowSink<'_>>,
    ) -> Result<Option<(Reply, Schema)>> {
        if prepare {
            return Self::describe_select(query, view, context, cancel, false);
        }
        check_cancel(cancel)?;
        let route = Route {
            mode: Mode::Vector,
            cpu: CpuPool::shared(),
        };
        // Locking reads must reconstruct identities and apply the final slice first.
        let (stream, deferred) = if context.lock_trace.is_some() {
            (None, sink)
        } else {
            (sink, None)
        };
        let Some(mut reply) =
            route.select_general_inner(query, view, sequences, context, cancel, stream)?
        else {
            return Ok(None);
        };
        let schema = reply
            .result_schema
            .clone()
            .ok_or_else(|| Error::unsupported("query result schema missing"))?;
        if let Some(sink) = deferred {
            for row in std::mem::take(&mut reply.rows) {
                if !sink(row)? {
                    break;
                }
            }
        }
        Ok(Some((reply, schema)))
    }

    pub(crate) fn select(
        &self,
        query: &Query,
        view: &View<'_>,
        sequences: &crate::sequences::Sequences,
        context: EvalContext<'_>,
        cancel: &AtomicBool,
    ) -> Result<Option<Reply>> {
        let Self { mode, cpu: _ } = *self;
        #[cfg(test)]
        let mode = TEST_MODE.get().unwrap_or(mode);
        let _ = mode;
        // The single-table path handles indexed candidates and filters
        // projected MATCH scores to documents that match the search.
        if !crate::sql::is_multi(query) && crate::fulltext::needed(query) {
            return Ok(None);
        }
        let Some((name, _, _)) = candidate(query) else {
            return self.select_general(query, view, sequences, context, cancel);
        };
        self.select_candidate(name, query, view, sequences, context, cancel)
    }

    #[inline(never)]
    fn select_candidate(
        &self,
        name: &sqlparser::ast::ObjectName,
        query: &Query,
        view: &View<'_>,
        sequences: &crate::sequences::Sequences,
        context: EvalContext<'_>,
        cancel: &AtomicBool,
    ) -> Result<Option<Reply>> {
        let Self { mode, cpu } = *self;
        #[cfg(test)]
        let mode = TEST_MODE.get().unwrap_or(mode);
        if mode == Mode::Legacy {
            return self.select_general(query, view, sequences, context, cancel);
        }
        let fallback_to_general = || -> Result<Option<Reply>> {
            if let Some(reply) = self.select_general(query, view, sequences, context, cancel)? {
                return Ok(Some(reply));
            }
            mode.unsupported("unsupported candidate statement")
        };
        if !view.is_committed_read() {
            return fallback_to_general();
        }
        let name = crate::schema::table_name(name, context.database)?;
        let database = name
            .split_once('.')
            .map_or(context.database, |(database, _)| database);
        if view.temporary(&name)?.is_some()
            || view.virtual_system_table(&name)?.is_some()
            || crate::views::definition(view, &name)?.is_some()
            || view.subscription(context.tenant, database)?.is_some()
        {
            return fallback_to_general();
        }
        let (_, schema) = match view.column_table(&name) {
            // The existing view path supplies the client-facing relation diagnostics.
            Err(error) if matches!(error.code, 1049 | 1146) => return Ok(None),
            Ok(Some(found)) => found,
            Ok(None) => return mode.unsupported("ordinary column table required"),
            Err(error) => return Err(error),
        };
        let bound = crate::relation_bind::query(query, false)?;
        let Some((_, filter, input)) = candidate(&bound) else {
            return mode.unsupported("bound statement shape");
        };
        if Self::has_index_lookup(Some(filter), &schema, context) {
            return fallback_to_general();
        }
        let Some(plan) = Plan::bind(input, filter, &schema, context) else {
            return fallback_to_general();
        };
        let SetExpr::Select(raw_select) = query.body.as_ref() else {
            unreachable!();
        };
        let col_name = match raw_select.projection.first() {
            Some(SelectItem::ExprWithAlias { alias, .. }) => alias.value.clone(),
            Some(SelectItem::UnnamedExpr(e)) => {
                crate::labels::expression(crate::bind::unparenthesized(e))
            }
            _ => "_c0".to_string(),
        };
        let mut schema = super::schema(vec![plan.product_kind.clone()]);
        schema.fields[0].name = col_name.clone();
        let mut reply = Reply {
            columns: vec![schema.fields[0].result_column(col_name)],
            result_schema: Some(schema),
            ..Reply::default()
        };
        let (shared, admission) = shared_budget(cancel)?;
        let budget = Budget::with_parent(QUERY_BUDGET_BYTES, &shared);
        #[cfg(test)]
        if TEST_PARENT_BUDGET.with(|slot| slot.borrow().is_some()) {
            TEST_QUERY_BUDGET.with(|slot| *slot.borrow_mut() = Some(budget.clone()));
        }
        let mut sum = DecimalSum::new(plan.product_kind.clone(), &budget)?;
        record(Mode::Vector, "admitted");
        #[cfg(test)]
        let dual_enabled = dual_scan::TEST_WINDOW.with(|probe| probe.borrow().is_some());
        #[cfg(not(test))]
        let dual_enabled = true;
        if dual_enabled
            && cpu.has_idle_worker()
            && plan.parallel_product
            && let Some(admission) = admission.as_ref()
            && let Some(exclusive) = admission.try_exclusive()
        {
            let scanned = dual_scan::Scan {
                plan: &plan,
                budget: &budget,
                shared: &shared,
                cancel,
                sum: &mut sum,
                admission,
                exclusive: Some(exclusive),
            }
            .run(cpu, view, &name)?;
            if scanned {
                check_cancel(cancel)?;
                reply.rows.push(vec![sum.finish()?.value().clone()]);
                return Ok(Some(reply));
            }
        }
        let execution = cpu.run_ready(
            cancel,
            plan.parallel_product,
            |chunk: crate::batch::DataChunk| plan.partial(chunk, &budget, cancel),
            |coordinator, mut worker| {
                let coordinator = std::cell::RefCell::new(coordinator);
                let io = |read: &mut dyn FnMut() -> Result<()>| {
                    coordinator.borrow_mut().without_cpu(&mut || {
                        #[cfg(test)]
                        record_test_read(&budget);
                        read()
                    })
                };
                let scan = view.with_scan_with_io(
                    &name,
                    &ScanSpec::default(),
                    &budget,
                    cancel,
                    Some(&io),
                    |source| {
                        source.for_each_morsel_with_io(cancel, Some(&io), |morsel, io| {
                            let mut early =
                                source.decode_with_io(morsel, &plan.early, None, cancel, io)?;
                            let selected = plan.select_rows(early.chunk(), &budget, cancel)?;
                            if selected.len() == 0 {
                                return Ok(true);
                            }
                            early.chunk_mut().select(selected)?;
                            let late = source.decode_with_io(
                                morsel,
                                &plan.late,
                                Some(early.morsel_selection()),
                                cancel,
                                io,
                            )?;
                            drop(early);
                            if let Some(worker) = &mut worker {
                                if let Some(previous) =
                                    worker.drain(&mut coordinator.borrow_mut())?
                                {
                                    previous.merge(&mut sum, cancel)?;
                                }
                                worker.submit(late.into_chunk(), cancel)?;
                                #[cfg(test)]
                                TEST_MORSEL_SUBMITTED.with(|slot| slot.set(true));
                            } else {
                                let _scratch = budget.reserve(16_384)?;
                                for row in 0..late.chunk().selected().len() {
                                    check_cancel(cancel)?;
                                    let physical = late.chunk().selected().get(row)? as usize;
                                    let value = plan.projection.row(late.chunk(), physical)?;
                                    sum.push_value(BatchValue::from_cell(&value))?;
                                }
                            }
                            Ok(true)
                        })
                    },
                );
                if let Some(worker) = &mut worker
                    && let Some(previous) = worker.drain(&mut coordinator.borrow_mut())?
                {
                    previous.merge(&mut sum, cancel)?;
                }
                scan
            },
        );
        execution?;
        check_cancel(cancel)?;
        reply.rows.push(vec![sum.finish()?.value().clone()]);
        Ok(Some(reply))
    }
}

thread_local! {
    static ACTIVE_PLAN_BUDGET: std::cell::RefCell<Option<Budget>> = const { std::cell::RefCell::new(None) };
}

struct ActivePlanBudget(Option<Budget>);

impl Drop for ActivePlanBudget {
    fn drop(&mut self) {
        ACTIVE_PLAN_BUDGET.with(|slot| slot.replace(self.0.take()));
    }
}

const QUERY_BUDGET_BYTES: usize = 640 * 1024 * 1024;

fn shared_budget(cancel: &AtomicBool) -> Result<(Budget, Option<dual_scan::BudgetUser>)> {
    static CANDIDATE_BUDGET: std::sync::OnceLock<Budget> = std::sync::OnceLock::new();
    let shared = CANDIDATE_BUDGET.get_or_init(|| Budget::new(2 * QUERY_BUDGET_BYTES));
    #[cfg(test)]
    if let Some(parent) = TEST_PARENT_BUDGET.with(|parent| parent.borrow().clone()) {
        let admission = dual_scan::TEST_WINDOW
            .with(|probe| probe.borrow().is_some())
            .then(|| dual_scan::BudgetUser::enter(cancel))
            .transpose()?;
        return Ok((parent, admission));
    }
    Ok((shared.clone(), Some(dual_scan::BudgetUser::enter(cancel)?)))
}

#[cfg(test)]
fn record_test_read(budget: &Budget) {
    TEST_READ_HOOK.with(|hook| {
        if let Some(hook) = hook.borrow().as_ref() {
            hook(budget.used());
        }
    });
}
