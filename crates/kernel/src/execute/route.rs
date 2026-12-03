//! Admission and execution for a single ungrouped DECIMAL aggregate.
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
    pub(super) static TEST_READ_HOOK: std::cell::RefCell<TestReadHook> = const { std::cell::RefCell::new(None) };
    pub(super) static TEST_READ_ERROR: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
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
        eprintln!(
            "mors_exec query_id={query_id} route={route} operator=decimal_sum reason={reason}"
        );
    }
}

fn candidate(query: &Query) -> Option<(&sqlparser::ast::ObjectName, &Expr, &Expr, &Expr)> {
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
    let Expr::BinaryOp {
        left,
        op: BinaryOperator::Multiply,
        right,
    } = crate::bind::unparenthesized(input)
    else {
        return None;
    };
    Some((name, predicate, left, right))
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
            eprintln!(
                "mors_exec query_id={query_id} route=legacy operator=derived_select reason=existing_path"
            );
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
        let shared = shared_budget();
        let budget = Budget::with_parent(64 * 1024 * 1024, &shared);
        #[cfg(test)]
        LAST_ROUTE.set(Some(Mode::Vector));
        let query_id = crate::batch::telemetry_query_id();
        if trace {
            eprintln!(
                "mors_exec query_id={query_id} route=vector operator=derived_select reason=grouped_profit leaves=6 joins=5 original_equalities=6"
            );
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
        if trace {
            let status = if result.is_ok() { "ok" } else { "error" };
            eprintln!(
                "mors_exec query_id={query_id} operator=grouped_join_complete status={status} query_used={} query_peak={} parent_used={} parent_lifetime_peak={}",
                budget.used(),
                budget.peak(),
                shared.used(),
                shared.peak()
            );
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
        let shared = shared_budget();
        let budget = Budget::with_parent(64 * 1024 * 1024, &shared);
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
                plan.run(reply, view, &budget, cancel, &io, trace)
            },
        );
        if trace {
            let status = if result.is_ok() { "ok" } else { "error" };
            eprintln!(
                "mors_exec query_id={query_id} operator=cte_complete cte_scope={} cte_ordinal={} status={status} query_used={} query_peak={} parent_used={} parent_lifetime_peak={}",
                plan.id.scope,
                plan.id.ordinal,
                budget.used(),
                budget.peak(),
                shared.used(),
                shared.peak()
            );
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
        let Some((name, _, _, _)) = candidate(query) else {
            return Ok(None);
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
        let Some((_, filter, left, right)) = candidate(&bound) else {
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
        let Some(plan) = Plan::bind(left, right, filter, &schema, context) else {
            return mode.unsupported("predicate or aggregate input type", trace);
        };
        let shared = shared_budget();
        let budget = Budget::with_parent(64 * 1024 * 1024, &shared);
        let mut sum = DecimalSum::new(plan.product_kind.clone(), &budget)?;
        record(Mode::Vector, "admitted", trace);
        let execution = cpu.run_ready(
            cancel,
            plan.parallel_product,
            |chunk| plan.partial(chunk, &budget, cancel),
            |coordinator, mut worker| {
                let coordinator = std::cell::RefCell::new(coordinator);
                let io = |read: &mut dyn FnMut() -> Result<()>| coordinator.borrow_mut().without_cpu(&mut || {
                    #[cfg(test)]
                    record_test_read(&budget);
                    read()
                });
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
                        let mut early = source.decode_with_io(morsel, &plan.early, None, cancel, io)?;
                        count_decode(&early);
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
                        count_decode(&late);
                        drop(early);
                        if let Some(worker) = &mut worker {
                            if let Some(previous) = worker.drain(&mut coordinator.borrow_mut())? {
                                previous.merge(&mut sum, cancel)?;
                            }
                            worker.submit(late.into_chunk(), cancel)?;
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
                        Ok(true)
                    });
                    if trace {
                        let query_id = crate::batch::telemetry_query_id();
                        eprintln!(
                            "mors_exec query_id={query_id} operator=scan partials={partials} decoded_cold={decoded_cold} decoded_hot={decoded_hot} metrics={:?}",
                            source.metrics()
                        );
                    }
                    result
                });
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
            eprintln!(
                "mors_exec query_id={query_id} operator=decimal_sum scan_status={status} query_used={} query_peak={} parent_used={} parent_lifetime_peak={}",
                budget.used(),
                budget.peak(),
                shared.used(),
                shared.peak()
            );
        }
        execution?;
        check_cancel(cancel)?;
        reply.rows.push(vec![sum.finish()?.value().clone()]);
        Ok(Some(reply))
    }
}

fn shared_budget() -> Budget {
    static CANDIDATE_BUDGET: std::sync::OnceLock<Budget> = std::sync::OnceLock::new();
    let shared = CANDIDATE_BUDGET.get_or_init(|| Budget::new(128 * 1024 * 1024));
    #[cfg(test)]
    if let Some(parent) = TEST_PARENT_BUDGET.with(|parent| parent.borrow().clone()) {
        return parent;
    }
    shared.clone()
}

#[cfg(test)]
fn record_test_read(budget: &Budget) {
    TEST_READ_HOOK.with(|hook| {
        if let Some(hook) = hook.borrow().as_ref() {
            hook(budget.used());
        }
    });
}
