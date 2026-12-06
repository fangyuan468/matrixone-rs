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
use super::plan::{CheckedReadSelectCtes, CteBinding, CteShape, ProfitBinding, ProfitShape};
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
            None if value.is_none() => Ok(Self::Legacy),
            Some("legacy") => Ok(Self::Legacy),
            Some("auto") => Ok(Self::Auto),
            Some("vector") => Ok(Self::Vector),
            _ => Err(crate::types::bad(
                "MORS_EXEC_ENGINE must be legacy, auto or vector",
            )),
        }
    }

    fn unsupported(self, reason: &'static str, trace: bool) -> Result<Option<Reply>> {
        if self == Self::Vector {
            Err(Error::unsupported(format!("vector execution: {reason}")))
        } else {
            record(Self::Legacy, reason, trace);
            Ok(None)
        }
    }
}

#[cfg(test)]
type TestReadHook = Option<Box<dyn Fn(usize)>>;

#[cfg(test)]
thread_local! {
    pub(super) static LAST_ROUTE: std::cell::Cell<Option<Mode>> = const { std::cell::Cell::new(None) };
    pub(crate) static TEST_MODE: std::cell::Cell<Option<Mode>> = const { std::cell::Cell::new(None) };
    pub(super) static TEST_PARENT_BUDGET: std::cell::RefCell<Option<Budget>> = const { std::cell::RefCell::new(None) };
    pub(super) static TEST_QUERY_BUDGET: std::cell::RefCell<Option<Budget>> = const { std::cell::RefCell::new(None) };
    pub(super) static TEST_READ_HOOK: std::cell::RefCell<TestReadHook> = const { std::cell::RefCell::new(None) };
    pub(super) static TEST_READ_ERROR: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    pub(super) static TEST_MORSEL_SUBMITTED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

fn record(mode: Mode, reason: &str, trace: bool) {
    #[cfg(test)]
    LAST_ROUTE.set(Some(mode));
    if trace {
        let route = match mode {
            Mode::Legacy | Mode::Auto => "legacy",
            Mode::Vector => "vector",
        };
        let query_id = crate::batch::telemetry_query_id();
        crate::cte_diagnostics::write_diagnostic(format_args!(
            "mors_exec query_id={query_id} route={route} operator=decimal_sum reason={reason}"
        ));
    }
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

pub(crate) struct Route {
    mode: Mode,
    trace: bool,
    cpu: &'static CpuPool,
}

impl Route {
    pub(crate) fn captures_read_ctes(&self) -> bool {
        #[cfg(test)]
        if let Some(mode) = TEST_MODE.get() {
            return mode != Mode::Legacy;
        }
        self.mode != Mode::Legacy
    }

    pub(crate) fn configured() -> Result<Self> {
        Ok(Self {
            mode: Mode::parse(std::env::var_os("MORS_EXEC_ENGINE"))?,
            trace: std::env::var_os("MORS_EXEC_ROUTE_TRACE").is_some_and(|value| value == "1"),
            cpu: CpuPool::shared(),
        })
    }

    pub(crate) fn wake(&self) {
        self.cpu.wake();
    }

    pub(crate) fn record_legacy_derived(&self) {
        #[cfg(test)]
        LAST_ROUTE.set(Some(Mode::Legacy));
        if self.trace {
            let query_id = crate::batch::telemetry_query_id();
            crate::cte_diagnostics::write_diagnostic(format_args!(
                "mors_exec query_id={query_id} route=legacy operator=derived_select reason=existing_path"
            ));
        }
    }

    pub(crate) fn select_derived(
        &self,
        query: &Query,
        view: &View<'_>,
        context: EvalContext<'_>,
        cancel: &AtomicBool,
        prepare: impl FnOnce() -> Result<Reply>,
    ) -> Result<Option<Reply>> {
        let Self { mode, trace, cpu } = *self;
        #[cfg(test)]
        let mode = TEST_MODE.get().unwrap_or(mode);
        if mode == Mode::Legacy || !view.is_committed_read() {
            return Ok(None);
        }
        let Some(shape) = ProfitShape::recognize(query) else {
            return Ok(None);
        };
        check_cancel(cancel)?;
        let reply = prepare()?;
        let plan = match shape.bind(view, context)? {
            ProfitBinding::Bound(plan) => plan,
            ProfitBinding::OtherRelation => return Ok(None),
            ProfitBinding::Unsupported => {
                if mode == Mode::Vector {
                    return Err(Error::unsupported(
                        "vector execution: unsupported grouped profit plan",
                    ));
                }
                return Ok(None);
            }
        };
        let (shared, _admission) = shared_budget(cancel)?;
        let budget = Budget::with_parent(QUERY_BUDGET_BYTES, &shared);
        #[cfg(test)]
        LAST_ROUTE.set(Some(Mode::Vector));
        let query_id = crate::batch::telemetry_query_id();
        if trace {
            crate::cte_diagnostics::write_diagnostic(format_args!(
                "mors_exec query_id={query_id} route=vector operator=derived_select reason=grouped_profit leaves=6 joins=5 original_equalities=6"
            ));
        }
        let result = cpu.run_ready(
            cancel,
            false,
            |()| Ok(()),
            |coordinator, _| {
                let coordinator = std::cell::RefCell::new(coordinator);
                let io = |read: &mut dyn FnMut() -> Result<()>| {
                    coordinator.borrow_mut().without_cpu(&mut || {
                        #[cfg(test)]
                        record_test_read(&budget);
                        #[cfg(test)]
                        if TEST_READ_ERROR.get() {
                            return Err(Error::new(1205, "HY000", "injected scan I/O failure"));
                        }
                        read()
                    })
                };
                plan.run(reply, view, &budget, cancel, &io, trace)
            },
        );
        if crate::join::diagnostic::enabled() {
            let event = crate::join::diagnostic::Event::new("vector", "grouped_join".into(), 0);
            event.set("record_type", "resources");
            event.set("query_budget_limit_bytes", 64 * 1024 * 1024usize);
            event.set("query_budget_used_bytes", budget.used());
            event.set("query_budget_peak_bytes", budget.peak());
            event.set("parent_budget_used_bytes", shared.used());
            event.set("parent_lifetime_peak_bytes", shared.peak());
            match &result {
                Ok(_) => event.set("status", "complete"),
                Err(error) => {
                    event.set("status", "error");
                    event.set("error_code", error.code);
                }
            }
        }
        if trace {
            let status = if result.is_ok() { "ok" } else { "error" };
            crate::cte_diagnostics::write_diagnostic(format_args!(
                "mors_exec query_id={query_id} operator=grouped_join_complete status={status} query_used={} query_peak={} parent_used={} parent_lifetime_peak={}",
                budget.used(),
                budget.peak(),
                shared.used(),
                shared.peak()
            ));
        }
        result.map(Some)
    }

    pub(crate) fn select_cte(
        &self,
        checked: &CheckedReadSelectCtes,
        view: &View<'_>,
        context: EvalContext<'_>,
        cancel: &AtomicBool,
        prepare: impl FnOnce() -> Result<Reply>,
    ) -> Result<Option<Reply>> {
        let Self { mode, trace, cpu } = *self;
        #[cfg(test)]
        let mode = TEST_MODE.get().unwrap_or(mode);
        if mode == Mode::Legacy || !view.is_committed_read() {
            return Ok(None);
        }
        let Some(shape) = CteShape::recognize(checked) else {
            return Ok(None);
        };
        check_cancel(cancel)?;
        let reply = prepare()?;
        let plan = match shape.bind(checked, view, context)? {
            CteBinding::Bound(plan) => plan,
            CteBinding::OtherRelation => return Ok(None),
            CteBinding::Unsupported => {
                return mode.unsupported("unsupported grouped CTE plan", trace);
            }
        };
        let (shared, _admission) = shared_budget(cancel)?;
        let budget = Budget::with_parent(QUERY_BUDGET_BYTES, &shared);
        #[cfg(test)]
        LAST_ROUTE.set(Some(Mode::Vector));
        let query_id = crate::batch::telemetry_query_id();
        let result = cpu.run_ready(
            cancel,
            false,
            |()| Ok(()),
            |coordinator, _| {
                let coordinator = std::cell::RefCell::new(coordinator);
                let io = |read: &mut dyn FnMut() -> Result<()>| {
                    coordinator.borrow_mut().without_cpu(&mut || {
                        #[cfg(test)]
                        record_test_read(&budget);
                        #[cfg(test)]
                        if TEST_READ_ERROR.get() {
                            return Err(Error::new(1205, "HY000", "injected scan I/O failure"));
                        }
                        read()
                    })
                };
                plan.run(
                    reply,
                    view,
                    &budget,
                    cancel,
                    &io,
                    (trace, crate::batch::cte_telemetry_enabled()),
                )
            },
        );
        if crate::batch::cte_telemetry_enabled() {
            let (status, code) = match &result {
                Ok(reply) if reply.rows.is_empty() => ("ok_empty", 0),
                Ok(_) => ("ok", 0),
                Err(error) if error.code == 1317 => ("cancelled", error.code),
                Err(error) if error.code == 1037 => ("resource_exhausted", error.code),
                Err(error) => ("error", error.code),
            };
            crate::cte_diagnostics::record_route("vector", "execution_terminal", || {
                format!(
                    "cte_scope={} cte_ordinal={} status={status} error_code={code} query_budget_used={} query_budget_peak={} parent_budget_used={}",
                    plan.id.scope,
                    plan.id.ordinal,
                    budget.used(),
                    budget.peak(),
                    shared.used()
                )
            });
        }
        if trace {
            let status = if result.is_ok() { "ok" } else { "error" };
            crate::cte_diagnostics::write_diagnostic(format_args!(
                "mors_exec query_id={query_id} operator=cte_complete cte_scope={} cte_ordinal={} status={status} query_used={} query_peak={} parent_used={} parent_lifetime_peak={}",
                plan.id.scope,
                plan.id.ordinal,
                budget.used(),
                budget.peak(),
                shared.used(),
                shared.peak()
            ));
        }
        result.map(Some)
    }

    pub(crate) fn select_general(
        &self,
        query: &Query,
        view: &View<'_>,
        context: EvalContext<'_>,
        cancel: &AtomicBool,
        prepare: impl FnOnce() -> Result<Reply>,
    ) -> Result<Option<Reply>> {
        let Self { mode, trace, cpu } = *self;
        #[cfg(test)]
        let mode = TEST_MODE.get().unwrap_or(mode);
        if mode == Mode::Legacy || !view.is_committed_read() {
            return Ok(None);
        }
        check_cancel(cancel)?;
        let Some(plan) = super::compile::compile_select(query, view, context, cancel)? else {
            return Ok(None);
        };
        let reply = prepare()?;
        let (shared, _admission) = shared_budget(cancel)?;
        let budget = Budget::with_parent(QUERY_BUDGET_BYTES, &shared);
        #[cfg(test)]
        LAST_ROUTE.set(Some(Mode::Vector));
        let stats = super::physical::ExecutionStats::default();
        let query_id = crate::batch::telemetry_query_id();
        if trace {
            crate::cte_diagnostics::write_diagnostic(format_args!(
                "mors_exec query_id={query_id} route=vector operator=physical_plan reason=general_compiled"
            ));
        }
        let result = cpu.run_ready(
            cancel,
            false,
            |()| Ok(()),
            |coordinator, _| {
                #[cfg(test)]
                record_test_read(&budget);
                #[cfg(test)]
                if TEST_READ_ERROR.get() {
                    return Err(Error::new(1205, "HY000", "injected scan I/O failure"));
                }
                plan.run(reply, view, &budget, cancel, coordinator, &stats)
            },
        );
        if trace {
            use std::sync::atomic::Ordering::Relaxed;
            let status = if result.is_ok() { "ok" } else { "error" };
            crate::cte_diagnostics::write_diagnostic(format_args!(
                "mors_exec query_id={query_id} operator=physical_plan_complete status={status} query_used={} query_peak={} parent_used={} parent_lifetime_peak={} pruned_blocks={} rf_pruned_rows={} spill_partitions={} spill_bytes={} workers={}",
                budget.used(),
                budget.peak(),
                shared.used(),
                shared.peak(),
                stats.zm_pruned_blocks.load(Relaxed),
                stats.rf_pruned_rows.load(Relaxed),
                stats.spill_partitions.load(Relaxed),
                stats.spill_bytes.load(Relaxed),
                stats.workers_used.load(Relaxed).max(1)
            ));
        }
        result.map(Some)
    }

    pub(crate) fn select(
        &self,
        query: &Query,
        view: &View<'_>,
        context: EvalContext<'_>,
        cancel: &AtomicBool,
    ) -> Result<Option<Reply>> {
        let Self { mode, trace, cpu } = *self;
        #[cfg(test)]
        let mode = TEST_MODE.get().unwrap_or(mode);
        if mode == Mode::Legacy && !trace && !cfg!(test) {
            return Ok(None);
        }
        let Some((name, _, _)) = candidate(query) else {
            return self.select_general(query, view, context, cancel, || {
                crate::query::select_ordered(query, view, context, cancel, true, true, None)
                    .map(|(reply, _)| reply)
            });
        };
        if mode == Mode::Legacy {
            record(mode, "configured", trace);
            return Ok(None);
        }
        if !view.is_committed_read() {
            record(Mode::Legacy, "private_writes", trace);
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
            record(Mode::Legacy, "relation_class", trace);
            return Ok(None);
        }
        // Keep SQL binding and the wire result schema in the existing owner.
        let (mut reply, _) =
            match crate::query::select_ordered(query, view, context, cancel, true, true, None) {
                // The existing view path supplies the client-facing relation diagnostics.
                Err(error) if matches!(error.code, 1049 | 1146) => return Ok(None),
                binding => binding?,
            };
        let bound = crate::relation_bind::query(query, false)?;
        let Some((_, filter, input)) = candidate(&bound) else {
            return mode.unsupported("bound statement shape", trace);
        };
        let Some((_, schema)) = view.column_table(&name)? else {
            return mode.unsupported("ordinary column table required", trace);
        };
        if crate::expr::primary_key(Some(filter), &schema, context).is_some()
            || crate::expr::primary_key_prefix(Some(filter), &schema, context).is_some()
            || crate::query::secondary_integer_lookup(Some(filter), &schema, context).is_some()
        {
            return mode.unsupported("index lookup", trace);
        }
        let Some(plan) = Plan::bind(input, filter, &schema, context) else {
            return mode.unsupported("predicate or aggregate input type", trace);
        };
        let (shared, admission) = shared_budget(cancel)?;
        let budget = Budget::with_parent(QUERY_BUDGET_BYTES, &shared);
        #[cfg(test)]
        if TEST_PARENT_BUDGET.with(|slot| slot.borrow().is_some()) {
            TEST_QUERY_BUDGET.with(|slot| *slot.borrow_mut() = Some(budget.clone()));
        }
        let mut sum = DecimalSum::new(plan.product_kind.clone(), &budget)?;
        record(Mode::Vector, "admitted", trace);
        let diagnostic = crate::scan_diagnostic::current();
        #[cfg(test)]
        let dual_enabled = dual_scan::TEST_WINDOW.with(|probe| probe.borrow().is_some());
        #[cfg(not(test))]
        let dual_enabled = true;
        if dual_enabled
            && cpu.has_idle_worker()
            && plan.parallel_product
            && !trace
            && diagnostic.is_none()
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
        let diagnostic_scan = diagnostic.as_ref().map(|state| state.next_scan());
        // One worker input can be pending at a time; its hot marker is set
        // before the channel handoff and is not changed until that input drains.
        let worker_is_hot = std::sync::atomic::AtomicBool::new(false);
        let execution = cpu.run_ready(
            cancel,
            plan.parallel_product,
            |chunk: crate::batch::DataChunk| {
                let is_hot = diagnostic.is_some() && worker_is_hot.load(std::sync::atomic::Ordering::Acquire);
                let started = diagnostic.as_ref().filter(|_| !is_hot).and_then(|_| crate::scan_diagnostic::thread_cpu_ns());
                let result = plan.partial(chunk, &budget, cancel);
                if let Some(diagnostic) = &diagnostic {
                    let elapsed = if is_hot { None } else {
                        started.zip(crate::scan_diagnostic::thread_cpu_ns())
                            .map(|(start, end)| end.saturating_sub(start))
                    };
                    diagnostic.emit_with(|buffer| {
                        let cpu = elapsed.map_or_else(|| "NA".to_string(), |ns| ns.to_string());
                        let status = if result.is_ok() { "ok" } else { "error" };
                        buffer.write_fmt(format_args!("mors_scan query_id={} scan={} route=vector role=sum_worker attempt=1 worker={:?} morsels=1 cpu_ns={} cycles=NA status={}", diagnostic.query_id, diagnostic_scan.unwrap(), std::thread::current().id(), cpu, status))
                    });
                }
                result
            },
            |coordinator, mut worker| {
                let coordinator = std::cell::RefCell::new(coordinator);
                let wait_ns = std::cell::Cell::new(0u64);
                let io = |read: &mut dyn FnMut() -> Result<()>| {
                    let started = diagnostic.as_ref().map(|_| std::time::Instant::now());
                    let result = coordinator.borrow_mut().without_cpu(&mut || {
                        #[cfg(test)]
                        record_test_read(&budget);
                        read()
                    });
                    if let Some(started) = started {
                        wait_ns.set(wait_ns.get().saturating_add(started.elapsed().as_nanos().min(u128::from(u64::MAX)) as u64));
                    }
                    result
                };
                let scan_started = diagnostic.as_ref().and_then(|_| crate::scan_diagnostic::thread_cpu_ns());
                if let Some(diagnostic) = &diagnostic { diagnostic.begin_route(2); }
                let object_reads = crate::scan_diagnostic::ObjectReadGuard::start(diagnostic.is_some());
                let excluded_cpu = std::cell::Cell::new(Some(0u64));
                let mut saw_hot = false;
                let mut storage_metrics = None;
                let mut trace_metrics = None;
                let mut scan_morsels = 0u64;
                let mut selected_rows = 0u64;
                let mut zero_selected_morsels = 0u64;
                let mut projected_morsels = 0u64;
                let mut no_selected_blocks = 0u64;
                let mut current_block: Option<(u64, bool)> = None;
                let scan = view.with_scan_with_io(&name, &ScanSpec::default(), &budget, cancel, Some(&io), |source| {
                    let mut partials = 0usize;
                    let mut decoded_cold = 0u64;
                    let mut decoded_hot = 0u64;
                    let mut count_decode = |batch: &crate::storage::column_engine_read::DecodedChunk| {
                        if trace {
                            let counter = if batch.is_hot() { &mut decoded_hot } else { &mut decoded_cold };
                            *counter = counter.saturating_add(batch.read_bytes().decoded);
                        }
                    };
                    let result = source.for_each_morsel_with_io(cancel, Some(&io), |morsel, io| {
                        if diagnostic.is_some() && morsel.is_hot() { saw_hot = true; }
                        if diagnostic.is_some() { scan_morsels = scan_morsels.saturating_add(1); }
                        if diagnostic.is_some() && let Some(id) = morsel.cold_block_id() {
                            if current_block.is_some_and(|(previous, _)| previous != id) {
                                if current_block.is_some_and(|(_, selected)| !selected) {
                                    no_selected_blocks = no_selected_blocks.saturating_add(1);
                                }
                                current_block = None;
                            }
                            if current_block.is_none() { current_block = Some((id, false)); }
                        }
                        let mut early = source.decode_with_io(morsel, &plan.early, None, cancel, io)?;
                        count_decode(&early);
                        let selected = plan.select_rows(early.chunk(), &budget, cancel)?;
                        if diagnostic.is_some() { selected_rows = selected_rows.saturating_add(selected.len() as u64); }
                        if selected.len() == 0 {
                            if diagnostic.is_some() { zero_selected_morsels = zero_selected_morsels.saturating_add(1); }
                            return Ok(true);
                        }
                        if diagnostic.is_some() && !morsel.is_hot() && let Some((_, selected)) = &mut current_block {
                            *selected = true;
                        }
                        early.chunk_mut().select(selected)?;
                        let late = source.decode_with_io(
                            morsel,
                            &plan.late,
                            Some(early.morsel_selection()),
                            cancel,
                            io,
                        )?;
                        if diagnostic.is_some() { projected_morsels = projected_morsels.saturating_add(1); }
                        count_decode(&late);
                        drop(early);
                        let excluded_start = diagnostic.as_ref().filter(|_| !morsel.is_hot()).and_then(|_| crate::scan_diagnostic::thread_cpu_ns());
                        let aggregate_result = (|| -> Result<()> {
                            if let Some(worker) = &mut worker {
                                if let Some(previous) = worker.drain(&mut coordinator.borrow_mut())? {
                                    previous.merge(&mut sum, cancel)?;
                                }
                                if diagnostic.is_some() {
                                    worker_is_hot.store(morsel.is_hot(), std::sync::atomic::Ordering::Release);
                                }
                                worker.submit(late.into_chunk(), cancel)?;
                                #[cfg(test)]
                                TEST_MORSEL_SUBMITTED.with(|slot| slot.set(true));
                                partials += 1;
                            } else {
                                let _scratch = budget.reserve(16_384)?;
                                for row in 0..late.chunk().selected().len() {
                                    check_cancel(cancel)?;
                                    let physical = late.chunk().selected().get(row)? as usize;
                                    let value = plan.projection.row(late.chunk(), physical)?;
                                    sum.push_value(BatchValue::from_cell(&value))?;
                                }
                            }
                            Ok(())
                        })();
                        if diagnostic.is_some() && !morsel.is_hot() {
                            excluded_cpu.set(excluded_start.zip(crate::scan_diagnostic::thread_cpu_ns())
                                .zip(excluded_cpu.get())
                                .map(|((start, end), sum)| sum.saturating_add(end.saturating_sub(start))));
                        }
                        aggregate_result?;
                        Ok(true)
                    });
                    storage_metrics = source.diagnostic_metrics().map(|counters| (counters, source.metrics()));
                    if trace {
                        trace_metrics = Some((partials, decoded_cold, decoded_hot, source.metrics()));
                    }
                    result
                });
                if let Some(diagnostic) = &diagnostic {
                    if current_block.is_some_and(|(_, selected)| !selected) {
                        no_selected_blocks = no_selected_blocks.saturating_add(1);
                    }
                    let objects = object_reads.snapshot();
                    let elapsed = scan_started.zip(crate::scan_diagnostic::thread_cpu_ns())
                        .zip(excluded_cpu.get())
                        .map(|((start, end), excluded)| end.saturating_sub(start).saturating_sub(excluded));
                    let status = if scan.is_ok() { "ok" } else { "error" };
                    let hot_bytes = objects.hot_payload_bytes;
                    let hot_rows = storage_metrics.map_or(0, |(_, metrics)| metrics.hot_rows);
                    diagnostic.finish_route(hot_bytes, hot_rows, scan.is_ok() && storage_metrics.is_some());
                    if let Some((counters, metrics)) = storage_metrics {
                        diagnostic.emit_with(|buffer| {
                            let decode_cpu = counters.decode_cpu_ns.map_or_else(|| "NA".to_string(), |ns| ns.to_string());
                            buffer.write_fmt(format_args!("mors_scan query_id={} scan={} route=vector role=storage attempt=1 cold_blocks={} pruned={} invisible_blocks={} repeated_payload_bytes={} encoded_cache_delivery_bytes=0 cold_rows={} hot_rows={} predicate_bytes={} projection_bytes={} visibility_bytes={} hot_bytes={} object_bytes={} inline_bytes={} location_bytes={} decoded_cache_requests={} decoded_cache_value_bytes={} logical_projection_bytes={} decode_cpu_ns={} compressed_bytes={} decoded_bytes={}",
                                diagnostic.query_id, diagnostic_scan.unwrap(), counters.cold_blocks, counters.pruned_blocks, counters.invisible_blocks, counters.repeated_payload_bytes, metrics.cold_rows, metrics.hot_rows,
                                counters.predicate_bytes, counters.projection_bytes, counters.visibility_bytes,
                                counters.hot_bytes, counters.object_bytes, counters.inline_bytes, counters.location_bytes,
                                counters.decoded_cache_requests, counters.decoded_cache_value_bytes, counters.logical_projection_bytes, decode_cpu, metrics.compressed_bytes, metrics.decoded_bytes))
                        });
                    }
                    diagnostic.emit_with(|buffer| {
                        let cpu = if saw_hot || objects.hot_payload_bytes > 0 { "NA".to_string() } else { elapsed.map_or_else(|| "NA".to_string(), |ns| ns.to_string()) };
                        buffer.write_fmt(format_args!("mors_scan query_id={} scan={} route=vector role=coordinator attempt=1 morsels={} zero_selected_morsels={} projected_morsels={} no_selected_blocks={} selected_rows={} scan_cpu_ns={} hot_scan_cpu_ns=NA hot_ns_per_byte=NA cycles=NA io_handoff_wall_ns={} pure_wait_ns=NA status={} storage_metrics_available={} incomplete_io_bytes=NA object_side_bytes={} object_payload_read_bytes={} inline_payload_read_bytes={} hot_payload_read_bytes={} object_handle_hits={} object_handle_misses={} directory_delivery_bytes={}", diagnostic.query_id, diagnostic_scan.unwrap(), scan_morsels, zero_selected_morsels, projected_morsels, no_selected_blocks, selected_rows, cpu, wait_ns.get(), status, storage_metrics.is_some(), objects.side_bytes, objects.payload_bytes, objects.inline_payload_bytes, objects.hot_payload_bytes, objects.handle_hits, objects.handle_misses, objects.directory_delivery_bytes))
                    });
                }
                if let Some((partials, decoded_cold, decoded_hot, metrics)) = trace_metrics {
                    let query_id = crate::batch::telemetry_query_id();
                    crate::cte_diagnostics::write_diagnostic(format_args!("mors_exec query_id={query_id} operator=scan partials={partials} decoded_cold={decoded_cold} decoded_hot={decoded_hot} metrics={metrics:?}"));
                }
                // Finish earlier input before propagating any error from scan lookahead.
                if let Some(worker) = &mut worker
                    && let Some(previous) = worker.drain(&mut coordinator.borrow_mut())?
                {
                    previous.merge(&mut sum, cancel)?;
                }
                scan
            },
        );
        if trace {
            let query_id = crate::batch::telemetry_query_id();
            let status = if execution.is_ok() { "ok" } else { "error" };
            crate::cte_diagnostics::write_diagnostic(format_args!(
                "mors_exec query_id={query_id} operator=decimal_sum scan_status={status} query_used={} query_peak={} parent_used={} parent_lifetime_peak={}",
                budget.used(),
                budget.peak(),
                shared.used(),
                shared.peak()
            ));
        }
        execution?;
        check_cancel(cancel)?;
        reply.rows.push(vec![sum.finish()?.value().clone()]);
        Ok(Some(reply))
    }
}

const QUERY_BUDGET_BYTES: usize = 64 * 1024 * 1024;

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
