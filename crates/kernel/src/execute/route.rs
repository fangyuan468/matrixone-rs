//! Query compilation, execution and statement resource admission.
pub(super) mod dual_scan;
use std::sync::atomic::AtomicBool;

use sqlparser::ast::{
    BinaryOperator, Expr, FunctionArg, FunctionArgExpr, FunctionArguments, GroupByExpr, Query,
    SelectItem, SetExpr, TableFactor,
};

use super::RowSlot;
use super::aggregate::DecimalSum;
use super::expression::BoundExpr;
use super::scheduler::CpuPool;
use crate::batch::{
    BatchValue, DataChunk, SelectionVector, SlotId,
    lease::{Budget, Reservation},
};
use crate::context::{EvalContext, SubquerySchema};
use crate::query::ParallelPredicate;
use crate::sql::SelectInput;
use crate::storage::{
    View,
    column_engine_read::{ColumnMask, ScanSpec},
};
use crate::types::{Cell, Error, Kind, Reply, Result, Schema, check_cancel};

#[cfg(test)]
type TestReadHook = Option<Box<dyn Fn(usize)>>;

#[cfg(test)]
type TestCandidateReadHook = Option<Box<dyn Fn()>>;

#[cfg(test)]
thread_local! {
    pub(crate) static TEST_DISABLE_DECIMAL_SPECIALIZATION: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    pub(crate) static LAST_STATS: std::cell::Cell<(u64, u64, u64, u64)> = const { std::cell::Cell::new((0, 0, 0, 0)) };
    pub(crate) static LAST_WORKERS_USED: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
    pub(crate) static TEST_PARENT_BUDGET: std::cell::RefCell<Option<Budget>> = const { std::cell::RefCell::new(None) };
    pub(crate) static TEST_QUERY_BUDGET: std::cell::RefCell<Option<Budget>> = const { std::cell::RefCell::new(None) };
    pub(crate) static TEST_READ_HOOK: std::cell::RefCell<TestReadHook> = const { std::cell::RefCell::new(None) };
    pub(crate) static TEST_CANDIDATE_READ_HOOK: std::cell::RefCell<TestCandidateReadHook> = const { std::cell::RefCell::new(None) };
    pub(super) static TEST_READ_ERROR: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    pub(super) static TEST_MORSEL_SUBMITTED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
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

pub(crate) struct BoundRowSubquery {
    plan: super::physical::SubqueryPlan,
    hash_mark: bool,
    slots: Vec<RowSlot>,
    state: super::physical::SubqueryState,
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
        let state = super::physical::SubqueryState::new(&budget.budget, 1)?;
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
        system_tables: super::SystemTableAccess<'_>,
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
            system_tables,
            context,
            budget,
        )
    }

    pub(crate) fn probe_with(
        &self,
        mut read: impl FnMut(usize) -> Result<Cell>,
        left: &[Cell],
        view: &View<'_>,
        system_tables: super::SystemTableAccess<'_>,
        context: EvalContext<'_>,
        budget: &RowSubqueryBudget,
    ) -> Result<Cell> {
        use super::expression::SubqueryResults;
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
        self.with_runtime(view, system_tables, context, budget, |runtime| {
            runtime.probe(0, self.hash_mark, &args)
        })
    }

    fn with_runtime<T>(
        &self,
        view: &View<'_>,
        system_tables: super::SystemTableAccess<'_>,
        context: EvalContext<'_>,
        budget: &RowSubqueryBudget,
        consume: impl FnOnce(&super::physical::SubqueryRuntime<'_, '_, '_, '_>) -> Result<T>,
    ) -> Result<T> {
        use super::{
            expression::EvalEnv,
            physical::SubqueryRuntime,
            physical::{ExecContext, ExecutionStats, RuntimeFilterTable},
        };
        CpuPool::shared().run_nested(context.cancel, |coordinator| {
            let coordinator = std::cell::RefCell::new(coordinator);
            let filters = RuntimeFilterTable::new();
            let stats = ExecutionStats::default();
            let exec = ExecContext {
                view,
                system_tables: Some(system_tables),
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
                    fulltext: None,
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
    cpu: &'static CpuPool,
}

impl Route {
    pub(crate) fn new() -> Self {
        Self {
            cpu: CpuPool::shared(),
        }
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
        let (plan, _, _, _, _) = match super::compile::compile_select(
            SelectInput::plain(query),
            view,
            context,
            cancel,
            super::compile::CompileMode::Explain,
        ) {
            Ok(Some(compiled)) => compiled,
            Ok(None) => return Ok(None),
            Err(error) if matches!(error.code, 1049 | 1146) => return Ok(None),
            Err(error) => return Err(error),
        };
        let mut lines = Vec::new();
        if !prepare {
            plan.lower()?.root.explain_lines(0, &mut lines);
        }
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

    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    fn select_general_inner(
        &self,
        input: SelectInput<'_>,
        view: &View<'_>,
        system_tables: Option<super::SystemTableAccess<'_>>,
        context: EvalContext<'_>,
        cancel: &AtomicBool,
        sink: Option<&mut crate::types::RowSink<'_>>,
        column_sink: Option<&mut dyn crate::batch::column_result::ColumnResultSink>,
    ) -> Result<Reply> {
        let cpu = self.cpu;
        let query = input.query;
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
        let (plan, schema, columns, _, _) = match super::compile::compile_select(
            SelectInput {
                query: unbounded.as_ref().unwrap_or(query),
                ..input
            },
            view,
            context,
            cancel,
            super::compile::CompileMode::Execute,
        ) {
            Ok(Some(compiled)) => compiled,
            Ok(None) => return Err(unsupported_shape(query)),
            Err(error) => return Err(error),
        };
        let reply = Reply {
            columns,
            result_schema: Some(schema),
            ..Reply::default()
        };
        #[cfg(test)]
        let allow_specialization = !TEST_DISABLE_DECIMAL_SPECIALIZATION.get();
        #[cfg(not(test))]
        let allow_specialization = true;
        if allow_specialization
            && sink.is_none()
            && column_sink.is_none()
            && context.lock_trace.is_none()
            && let Some((name, _, _)) = candidate(query)
            && let Some(reply) =
                self.select_candidate(name, query, view, context, cancel, &reply)?
        {
            return Ok(reply);
        }
        let plan = plan.lower()?;
        let enclosing_budget = ACTIVE_PLAN_BUDGET.with(|slot| slot.borrow().clone());
        let (budget, _admission) = if let Some(parent) = &enclosing_budget {
            (Budget::with_parent(QUERY_BUDGET_BYTES, parent), None)
        } else {
            let (shared, admission) = shared_budget(cancel)?;
            (Budget::with_parent(QUERY_BUDGET_BYTES, &shared), admission)
        };
        let column_sink = column_sink.filter(|_| context.lock_trace.is_none() && sink.is_none());
        let stats = super::physical::ExecutionStats::default();
        let run = |coordinator: &mut super::scheduler::Coordinator<'_>| {
            let previous = ACTIVE_PLAN_BUDGET.with(|slot| slot.replace(Some(budget.clone())));
            let _scope = ActivePlanBudget(previous);
            #[cfg(test)]
            crate::exec_guard::record_physical_select();
            #[cfg(test)]
            record_test_read(&budget);
            #[cfg(test)]
            if TEST_READ_ERROR.get() {
                return Err(Error::new(1205, "HY000", "injected scan I/O failure"));
            }
            plan.run(
                reply,
                super::physical::PlanRunCtx {
                    view,
                    system_tables,
                    context: Some(context),
                    budget: &budget,
                    cancel,
                    coordinator,
                    stats: &stats,
                },
                sink,
                column_sink,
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
        #[cfg(test)]
        LAST_WORKERS_USED.set(
            stats
                .workers_used
                .load(std::sync::atomic::Ordering::Relaxed),
        );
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
        Ok(reply)
    }

    pub(crate) fn bind_query(
        query: &Query,
        view: &View<'_>,
        context: EvalContext<'_>,
        cancel: &AtomicBool,
    ) -> Result<Schema> {
        check_cancel(cancel)?;
        super::compile::compile_select(
            SelectInput::plain(query),
            view,
            context,
            cancel,
            super::compile::CompileMode::Describe,
        )?
        .map(|(_, schema, _, _, _)| schema)
        .ok_or_else(|| unsupported_shape(query))
    }

    pub(crate) fn describe_subquery(
        query: &Query,
        source: Option<&Schema>,
        view: &View<'_>,
        context: EvalContext<'_>,
    ) -> Result<Option<(SubquerySchema, bool)>> {
        super::compile::describe_subquery_for_row(query, source, view, context)
    }

    pub(crate) fn describe_select(
        input: SelectInput<'_>,
        view: &View<'_>,
        context: EvalContext<'_>,
        cancel: &AtomicBool,
    ) -> Result<(Reply, Schema)> {
        Self::describe_projection(input, view, context, cancel)
            .map(|(reply, description)| (reply, description.schema))
    }

    pub(crate) fn describe_projection(
        input: SelectInput<'_>,
        view: &View<'_>,
        context: EvalContext<'_>,
        cancel: &AtomicBool,
    ) -> Result<(Reply, SubquerySchema)> {
        check_cancel(cancel)?;
        let query = input.query;
        let (_, schema, columns, _, projections) = super::compile::compile_select(
            input,
            view,
            context,
            cancel,
            super::compile::CompileMode::Describe,
        )?
        .ok_or_else(|| unsupported_shape(query))?;
        Ok((
            Reply {
                columns,
                result_schema: Some(schema.clone()),
                ..Reply::default()
            },
            SubquerySchema {
                schema,
                literal_nulls: super::compile::projection_nulls(&projections),
            },
        ))
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn select_general_for_caller(
        input: SelectInput<'_>,
        view: &View<'_>,
        system_tables: Option<super::SystemTableAccess<'_>>,
        context: EvalContext<'_>,
        cancel: &AtomicBool,
        prepare: bool,
        sink: Option<&mut crate::types::RowSink<'_>>,
        column_sink: Option<&mut dyn crate::batch::column_result::ColumnResultSink>,
    ) -> Result<(Reply, Schema)> {
        if prepare {
            return Self::describe_select(input, view, context, cancel);
        }
        check_cancel(cancel)?;
        let route = Route::new();
        // Locking reads must reconstruct identities and apply the final slice first.
        let (stream, deferred) = if context.lock_trace.is_some() {
            (None, sink)
        } else {
            (sink, None)
        };
        let mut reply = route.select_general_inner(
            input,
            view,
            system_tables,
            context,
            cancel,
            stream,
            column_sink,
        )?;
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
        Ok((reply, schema))
    }

    pub(crate) fn select(
        &self,
        input: SelectInput<'_>,
        view: &View<'_>,
        system_tables: super::SystemTableAccess<'_>,
        context: EvalContext<'_>,
        cancel: &AtomicBool,
        column_sink: Option<&mut dyn crate::batch::column_result::ColumnResultSink>,
    ) -> Result<Reply> {
        self.select_general_inner(
            input,
            view,
            Some(system_tables),
            context,
            cancel,
            None,
            column_sink,
        )
    }

    #[inline(never)]
    fn select_candidate(
        &self,
        name: &sqlparser::ast::ObjectName,
        query: &Query,
        view: &View<'_>,
        context: EvalContext<'_>,
        cancel: &AtomicBool,
        result: &Reply,
    ) -> Result<Option<Reply>> {
        let cpu = self.cpu;
        if !view.is_committed_read() {
            return Ok(None);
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
            return Ok(None);
        }
        let (_, schema) = match view.column_table(&name) {
            // The existing view path supplies the client-facing relation diagnostics.
            Err(error) if matches!(error.code, 1049 | 1146) => return Ok(None),
            Ok(Some(found)) => found,
            Ok(None) => return Ok(None),
            Err(error) => return Err(error),
        };
        let bound = crate::relation_bind::query(query)?;
        let Some((_, filter, input)) = candidate(&bound) else {
            return Ok(None);
        };
        if Self::has_index_lookup(Some(filter), &schema, context) {
            return Ok(None);
        }
        let Some(plan) = Plan::bind(input, filter, &schema, context) else {
            return Ok(None);
        };
        let mut reply = Reply {
            columns: result.columns.clone(),
            result_schema: result.result_schema.clone(),
            ..Reply::default()
        };
        let (shared, admission) = shared_budget(cancel)?;
        let budget = Budget::with_parent(QUERY_BUDGET_BYTES, &shared);
        #[cfg(test)]
        if TEST_PARENT_BUDGET.with(|slot| slot.borrow().is_some()) {
            TEST_QUERY_BUDGET.with(|slot| *slot.borrow_mut() = Some(budget.clone()));
        }
        let mut sum = DecimalSum::new(plan.product_kind.clone(), &budget)?;
        #[cfg(test)]
        crate::exec_guard::record_physical_select();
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
                                if worker.capacity() == 0
                                    && let Some(previous) =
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
                if let Some(worker) = &mut worker {
                    while worker.pending()
                        && let Some(previous) = worker.drain(&mut coordinator.borrow_mut())?
                    {
                        previous.merge(&mut sum, cancel)?;
                    }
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

fn unsupported_shape(query: &Query) -> Error {
    Error::unsupported(if crate::series::is_apply(query) {
        "derived join shape is not implemented"
    } else {
        "query shape is not implemented"
    })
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
