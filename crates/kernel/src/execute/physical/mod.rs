//! Composable vectorized physical operator tree over DataChunk, Budget, and external spill.
use std::cell::RefCell;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering as AtomicOrdering};

use crate::batch::lease::{Budget, Reservation};
use crate::batch::{DataBatch, DataChunk, SlotId};
use crate::context::EvalContext;
use crate::execute::expression::{BoundExpr, EvalEnv};
use crate::execute::scheduler::Coordinator;
#[cfg(test)]
use crate::execute::spill;
use crate::execute::subquery::{SubqueryPlan, SubqueryRuntime, SubqueryState};
use crate::sequences::Sequences;
use crate::storage::View;
use crate::types::{Cell, Reply, Result, Schema, bad, check_cancel};

mod aggregate;
mod hash_join;
mod pipeline;
mod runtime_filter;
mod scan;
mod sort;
#[cfg(test)]
mod tests;

use pipeline::execute_one_row;

pub(super) use super::join::NestedLoopJoinOp;
pub(super) use super::set::SetOp;
pub(super) use aggregate::{AggregateSpec, HashAggregateOp};
pub(super) use hash_join::{HashJoinOp, JoinOutputSlot, JoinType, filter_join_chunk};
pub(super) use pipeline::{
    ApplyOp, DerivedOp, FilterOp, LimitOp, ProjectOp, SpoolNode, TableFunctionOp,
};
#[cfg(test)]
pub(crate) use pipeline::{
    TEST_DERIVED_EXECUTIONS, TEST_FUNCTION_ROWS, TEST_SPOOL_MATERIALIZATIONS,
};
pub(super) use runtime_filter::{KeyRangeBloom, RuntimeFilterTable, RuntimeTarget};
pub(super) use scan::{ScanLookup, ScanOp};
pub(super) use sort::{SortOp, WindowOp};

pub(crate) const CHUNK_ROWS: usize = 1024;
const JOIN_SPILL_THRESHOLD_BYTES: usize = 224 * 1024 * 1024;
const AGG_SPILL_THRESHOLD_BYTES: usize = 360 * 1024 * 1024;
const AGG_HEADROOM_BYTES: usize = 16 * 1024 * 1024;
const SORT_SPILL_THRESHOLD_BYTES: usize = 12 * 1024 * 1024;
pub(super) const SORT_HEADROOM_BYTES: usize = 10 * 1024 * 1024;
const MAX_SPILL_DEPTH: usize = 3;

#[cfg(test)]
thread_local! {
    pub(crate) static TEST_HASH_JOIN_BUILD_HOOK: RefCell<Option<Box<dyn Fn()>>> =
        const { RefCell::new(None) };
    pub(crate) static TEST_SORT_RUN_HOOK: RefCell<Option<Box<dyn Fn()>>> =
        const { RefCell::new(None) };
}

pub(super) fn join_spill_threshold(budget: &Budget) -> usize {
    #[cfg(test)]
    if let Some(limit) = spill::TEST_FORCE_JOIN_SPILL_BYTES.get() {
        return limit;
    }
    JOIN_SPILL_THRESHOLD_BYTES.min(budget.available().saturating_mul(3) / 4)
}

fn agg_spill_threshold(budget: &Budget) -> usize {
    #[cfg(test)]
    if let Some(limit) = spill::TEST_FORCE_AGG_SPILL_BYTES.get() {
        return limit;
    }
    #[cfg(test)]
    {
        let test_mem = crate::sort::TEST_DISTINCT_MEMORY.with(std::cell::Cell::get);
        if test_mem > 0 {
            return test_mem;
        }
    }
    AGG_SPILL_THRESHOLD_BYTES.min(budget.available().saturating_mul(3) / 4)
}

pub(super) fn sort_spill_threshold(budget: &Budget) -> usize {
    #[cfg(test)]
    if let Some(limit) = spill::TEST_FORCE_SORT_SPILL_BYTES.get() {
        return limit;
    }
    #[cfg(test)]
    {
        let test_mem = crate::sort::TEST_SORT_MEMORY.with(std::cell::Cell::get);
        if test_mem > 0 {
            return test_mem;
        }
    }
    let avail = budget.available();
    let dynamic = avail.saturating_sub(SORT_HEADROOM_BYTES / 2).max(avail / 2);
    SORT_SPILL_THRESHOLD_BYTES.min(dynamic)
}

#[derive(Default)]
pub(super) struct ExecutionStats {
    pub(super) zm_seen_blocks: AtomicU64,
    pub(super) zm_pruned_blocks: AtomicU64,
    pub(super) compressed_bytes: AtomicU64,
    pub(super) rf_pruned_rows: AtomicU64,
    pub(super) runtime_filters: AtomicU64,
    pub(super) spill_partitions: AtomicU64,
    pub(super) spill_bytes: AtomicU64,
    pub(super) workers_used: AtomicU64,
    #[cfg(test)]
    pub(super) test_trace: std::sync::Mutex<crate::storage::column_engine_read::ReadTrace>,
}

pub(super) type CandidateInput<'a> =
    dyn Fn(Option<&AtomicBool>, &mut dyn FnMut(DataChunk) -> Result<()>) -> Result<()> + 'a;

pub(crate) type VirtualSystemRowsFn = fn(
    &View<'_>,
    &str,
    &Sequences,
    &AtomicBool,
) -> Result<Option<Vec<(String, crate::types::Row)>>>;

#[derive(Clone, Copy)]
pub(crate) struct SystemTableAccess<'a> {
    pub(crate) sequences: &'a Sequences,
    pub(crate) virtual_rows: VirtualSystemRowsFn,
}

impl<'a> SystemTableAccess<'a> {
    pub(crate) fn new(sequences: &'a Sequences, virtual_rows: VirtualSystemRowsFn) -> Self {
        Self {
            sequences,
            virtual_rows,
        }
    }
}

pub(super) struct ExecContext<'a, 'b, 'c> {
    pub(super) view: &'a View<'a>,
    pub(super) system_tables: Option<SystemTableAccess<'a>>,
    pub(super) budget: &'a Budget,
    pub(super) cancel: &'a AtomicBool,
    pub(super) coordinator: &'b RefCell<&'b mut Coordinator<'c>>,
    pub(super) stats: &'a ExecutionStats,
    pub(super) runtime_filters: &'a RuntimeFilterTable,
    pub(super) eval_env: EvalEnv<'a>,
    pub(super) limit_stop: Option<&'a AtomicBool>,
    pub(super) candidates: Option<&'a CandidateInput<'a>>,
    pub(super) charge_candidate_scans: bool,
    pub(super) dependent_candidate_rows: &'a std::sync::atomic::AtomicUsize,
    pub(super) lookup: Option<(usize, &'a ScanLookup)>,
}

impl<'a, 'b, 'c> ExecContext<'a, 'b, 'c> {
    pub(super) fn without_limit_stop(&self) -> ExecContext<'_, 'b, 'c> {
        ExecContext {
            view: self.view,
            system_tables: self.system_tables,
            budget: self.budget,
            cancel: self.cancel,
            coordinator: self.coordinator,
            stats: self.stats,
            runtime_filters: self.runtime_filters,
            eval_env: self.eval_env,
            limit_stop: None,
            candidates: self.candidates,
            charge_candidate_scans: self.charge_candidate_scans,
            dependent_candidate_rows: self.dependent_candidate_rows,
            lookup: self.lookup,
        }
    }

    fn with_limit_stop<'s>(&'s self, limit_stop: &'s AtomicBool) -> ExecContext<'s, 'b, 'c> {
        ExecContext {
            view: self.view,
            system_tables: self.system_tables,
            budget: self.budget,
            cancel: self.cancel,
            coordinator: self.coordinator,
            stats: self.stats,
            runtime_filters: self.runtime_filters,
            eval_env: self.eval_env,
            limit_stop: Some(limit_stop),
            candidates: self.candidates,
            charge_candidate_scans: self.charge_candidate_scans,
            dependent_candidate_rows: self.dependent_candidate_rows,
            lookup: self.lookup,
        }
    }
}

pub(crate) struct PhysicalPlan {
    pub(super) root: PhysicalOp,
    pub(super) output_width: usize,
    pub(super) subqueries: Vec<SubqueryPlan>,
    pub(super) division_by_zero_is_error: bool,
}

impl PhysicalPlan {
    pub(super) fn discard_existence_projection(&mut self) {
        let mut root = &mut self.root;
        while let PhysicalOp::Limit(limit) = root {
            root = &mut limit.input;
        }
        if let PhysicalOp::Project(project) = root {
            *root = std::mem::replace(&mut *project.input, PhysicalOp::OneRow);
        }
        if let PhysicalOp::Sort(sort) = root
            && let PhysicalOp::Project(project) = sort.input.as_mut()
        {
            // Preserve order keys, including output aliases and ordinals.
            for (index, expr) in project.exprs.iter_mut().enumerate() {
                if !sort.keys.iter().any(|(key, _)| {
                    matches!(key, BoundExpr::Slot { slot, .. } if usize::from(slot.0) == index)
                }) {
                    if project.split_count.as_ref().is_some_and(|(projection, _, _)| *projection == index) {
                        project.split_count = None;
                    }
                    *expr = BoundExpr::Const(
                        crate::batch::TypedScalar::new(expr.kind().clone(), Cell::Null)
                            .expect("typed null"),
                    );
                }
            }
        }
    }

    fn execute_bound(
        &self,
        parent: &ExecContext<'_, '_, '_>,
        sink: &mut dyn FnMut(DataChunk) -> Result<()>,
    ) -> Result<()> {
        let subquery_state = SubqueryState::new(parent.budget, self.subqueries.len())?;
        let runtime = SubqueryRuntime {
            exec: parent,
            plans: &self.subqueries,
            state: &subquery_state,
        };
        let fulltext = crate::fulltext::ScoreCache::default();
        let exec = ExecContext {
            eval_env: EvalEnv {
                fulltext: Some(&fulltext),
                division_by_zero_is_error: self.division_by_zero_is_error,
                subqueries: Some(&runtime),
                ..parent.eval_env
            },
            ..*parent
        };
        self.root.execute(&exec, sink)
    }

    /// A child owns its subquery slots and its local stop signal.
    pub(super) fn execute_subplan(
        &self,
        parent: &ExecContext<'_, '_, '_>,
        sink: &mut dyn FnMut(DataChunk) -> Result<()>,
    ) -> Result<()> {
        self.execute_subplan_until(parent, &mut |chunk| {
            sink(chunk)?;
            Ok(true)
        })
    }

    pub(super) fn execute_subplan_until(
        &self,
        parent: &ExecContext<'_, '_, '_>,
        sink: &mut dyn FnMut(DataChunk) -> Result<bool>,
    ) -> Result<()> {
        if is_limit_stopped(parent) {
            return Ok(());
        }
        let local_stop = AtomicBool::new(false);
        self.execute_bound(&parent.with_limit_stop(&local_stop), &mut |chunk| {
            if is_limit_stopped(parent) || !sink(chunk)? || is_limit_stopped(parent) {
                local_stop.store(true, AtomicOrdering::Release);
            }
            Ok(())
        })
    }
}

pub(super) struct PlanRunCtx<'a, 'b, 'c> {
    pub(super) view: &'a View<'a>,
    pub(super) system_tables: Option<SystemTableAccess<'a>>,
    pub(super) context: Option<EvalContext<'a>>,
    pub(super) budget: &'a Budget,
    pub(super) cancel: &'a AtomicBool,
    pub(super) coordinator: &'b mut Coordinator<'c>,
    pub(super) stats: &'a ExecutionStats,
}

impl PhysicalPlan {
    pub(super) fn run(
        &self,
        mut reply: Reply,
        ctx: PlanRunCtx<'_, '_, '_>,
        mut sink: Option<&mut crate::types::RowSink<'_>>,
        column_sink: Option<&mut dyn crate::batch::column_result::ColumnResultSink>,
    ) -> Result<Reply> {
        let PlanRunCtx {
            view,
            system_tables,
            context,
            budget,
            cancel,
            coordinator,
            stats,
        } = ctx;
        let coordinator = RefCell::new(coordinator);
        let runtime_filters = RuntimeFilterTable::new();
        let stop = AtomicBool::new(false);
        let dependent_candidate_rows = std::sync::atomic::AtomicUsize::new(0);
        let exec = ExecContext {
            view,
            system_tables,
            budget,
            cancel,
            coordinator: &coordinator,
            stats,
            runtime_filters: &runtime_filters,
            eval_env: EvalEnv {
                division_by_zero_is_error: self.division_by_zero_is_error,
                subqueries: None,
                context,
                view: Some(view),
                fulltext: None,
            },
            limit_stop: sink.as_ref().map(|_| &stop),
            candidates: None,
            charge_candidate_scans: false,
            dependent_candidate_rows: &dependent_candidate_rows,
            lookup: None,
        };
        use crate::batch::column_result::{ChunkAction, ColumnChunkView};
        let mut column_sink = column_sink.filter(|_| sink.is_none());
        if let Some(cs) = column_sink.as_deref_mut()
            && !cs.begin(&reply.columns)
        {
            column_sink = None;
        }
        let zone = exec.eval_env.context.map(|c| c.time_zone);
        let mut finished = false;

        #[cfg(all(test, target_os = "linux"))]
        let _input = crate::c08_multilane_audit_tests::phases::enter("input");
        self.execute_bound(&exec, &mut |chunk| {
            #[cfg(all(test, target_os = "linux"))]
            let _reply = crate::c08_multilane_audit_tests::phases::enter("reply");

            if finished {
                return Ok(());
            }
            let count = chunk.selected().len();
            let width = self.output_width.min(chunk.columns().len());
            let mut start = 0;
            if let Some(cs) = column_sink.as_deref_mut() {
                check_cancel(cancel)?;
                if count == 0 {
                    return Ok(());
                }
                let view = ColumnChunkView::new(&chunk, width, zone);
                match cs.push_chunk(&view)? {
                    ChunkAction::Consumed => return Ok(()),
                    ChunkAction::FallbackToRows { resume_row } => {
                        if resume_row > count {
                            return Err(crate::types::bad("invalid column result resume row"));
                        }
                        cs.drain_rows(&mut reply.rows)?;
                        column_sink = None;
                        reply.timestamps_displayed = true;
                        start = resume_row;
                    }
                }
            }
            for row in start..count {
                check_cancel(cancel)?;
                let mut out = Vec::with_capacity(width);
                for col in 0..width {
                    let mut cell = chunk.value(SlotId(col as u16), row)?.into_cell();
                    if reply.timestamps_displayed
                        && let Some(z) = zone
                        && let crate::types::Cell::Timestamp(v) = &mut cell
                    {
                        *v = crate::timestamp::display(v, z)?;
                    }
                    out.push(cell);
                }
                if let Some(consume) = &mut sink {
                    if !consume(out)? {
                        finished = true;
                        stop.store(true, AtomicOrdering::Release);
                        break;
                    }
                } else {
                    reply.rows.push(out);
                }
            }
            Ok(())
        })?;
        #[cfg(all(test, target_os = "linux"))]
        drop(_input);
        check_cancel(cancel)?;
        // Vector scans record pruning on this plan's stats. The calling thread
        // owns the test counter; worker threads must not touch it.
        #[cfg(test)]
        {
            let seen = stats.zm_seen_blocks.load(AtomicOrdering::Relaxed);
            for _ in 0..seen {
                crate::exec_guard::record_block_seen();
            }
            let pruned = stats.zm_pruned_blocks.load(AtomicOrdering::Relaxed);
            for _ in 0..pruned {
                crate::exec_guard::record_block_pruned();
            }
            let bytes = stats.compressed_bytes.load(AtomicOrdering::Relaxed);
            if bytes > 0 {
                crate::exec_guard::record_column_read(bytes as usize);
            }
            if seen > 0 {
                let mut trace = stats.test_trace.lock().unwrap().clone();
                trace.blocks.sort_unstable();
                trace.blocks.dedup();
                crate::storage::COLUMN_BATCH_TRACE.with(|slot| *slot.borrow_mut() = Some(trace));
            }
        }
        Ok(reply)
    }
}

pub(super) enum PhysicalOp {
    OneRow,
    CandidateInput,
    Apply(Box<ApplyOp>),
    TableFunction(Box<TableFunctionOp>),
    Derived(Box<DerivedOp>),
    Set(Box<super::set::SetOp>),
    ColumnScan(Box<ScanOp>),
    Filter(FilterOp),
    Project(ProjectOp),
    Limit(LimitOp),
    Spool(Arc<SpoolNode>),
    HashJoin(Box<HashJoinOp>),
    NestedLoopJoin(Box<super::join::NestedLoopJoinOp>),
    HashAggregate(HashAggregateOp),
    Window(Box<WindowOp>),
    Sort(SortOp),
}

impl PhysicalOp {
    pub(super) fn explain_lines(&self, depth: usize, out: &mut Vec<String>) {
        let indent = "  ".repeat(depth);
        match self {
            Self::OneRow => out.push(format!("{indent}OneRow")),
            Self::CandidateInput => out.push(format!("{indent}CandidateInput")),
            Self::Apply(op) => {
                out.push(format!("{indent}CrossApply"));
                op.input.explain_lines(depth + 1, out);
            }
            Self::TableFunction(op) => {
                out.push(format!("{indent}TableFunction({})", op.table.relation))
            }
            Self::Derived(op) => {
                if op.view_scope.is_some() {
                    out.push(format!("{indent}View"));
                    op.plan.root.explain_lines(depth + 1, out);
                } else {
                    op.plan.root.explain_lines(depth, out);
                }
            }
            Self::Set(op) => {
                let quantifier = if op.all { "ALL" } else { "DISTINCT" };
                out.push(format!("{indent}{:?}({quantifier})", op.operator));
                op.left.plan.root.explain_lines(depth + 1, out);
                op.right.plan.root.explain_lines(depth + 1, out);
            }
            Self::ColumnScan(op) => {
                let pred = if op.predicate.is_some() {
                    " [filter]"
                } else {
                    ""
                };
                out.push(format!("{indent}ColumnScan({}){pred}", op.table));
            }
            Self::Filter(op) => {
                out.push(format!("{indent}Filter"));
                op.input.explain_lines(depth + 1, out);
            }
            Self::Project(op) => {
                out.push(format!("{indent}Project(cols={})", op.exprs.len()));
                op.input.explain_lines(depth + 1, out);
            }
            Self::Limit(op) => {
                out.push(format!(
                    "{indent}Limit(limit={:?}, offset={})",
                    op.limit, op.offset
                ));
                op.input.explain_lines(depth + 1, out);
            }
            Self::Spool(op) => {
                out.push(format!("{indent}Spool"));
                op.plan.root.explain_lines(depth + 1, out);
            }
            Self::HashJoin(op) => {
                let jtype = match op.join_type {
                    JoinType::Inner => "INNER",
                    JoinType::Left => "LEFT",
                    JoinType::Right => "RIGHT",
                    JoinType::Full => "FULL",
                    JoinType::Semi => "SEMI",
                    JoinType::Anti => "ANTI",
                };
                let rf = if op.runtime_targets.iter().any(Option::is_some)
                    || op.probe_runtime_targets.iter().any(Option::is_some)
                {
                    " [runtime-filter]"
                } else {
                    ""
                };
                out.push(format!(
                    "{indent}HashJoin({jtype}, keys={}){rf}",
                    op.layout.key_count()
                ));
                op.probe.explain_lines(depth + 1, out);
                op.build.explain_lines(depth + 1, out);
            }
            Self::NestedLoopJoin(op) => {
                let jtype = match op.join_type {
                    JoinType::Inner => "INNER",
                    JoinType::Left => "LEFT",
                    JoinType::Right => "RIGHT",
                    JoinType::Full => "FULL",
                    JoinType::Semi => "SEMI",
                    JoinType::Anti => "ANTI",
                };
                out.push(format!("{indent}NestedLoopJoin({jtype})"));
                op.probe.explain_lines(depth + 1, out);
                op.build.explain_lines(depth + 1, out);
            }
            Self::HashAggregate(op) => {
                out.push(format!(
                    "{indent}HashAggregate(groups={}, aggs={})",
                    op.group_by.len(),
                    op.aggregates.len()
                ));
                op.input.explain_lines(depth + 1, out);
            }
            Self::Window(_) => {
                out.push(format!("{indent}Window"));
            }
            Self::Sort(op) => {
                out.push(format!("{indent}Sort(keys={})", op.keys.len()));
                op.input.explain_lines(depth + 1, out);
            }
        }
    }

    pub(super) fn execute(
        &self,
        exec: &ExecContext<'_, '_, '_>,
        sink: &mut dyn FnMut(DataChunk) -> Result<()>,
    ) -> Result<()> {
        check_cancel(exec.cancel)?;
        match self {
            Self::OneRow => execute_one_row(exec, sink),
            Self::CandidateInput => {
                let input = exec
                    .candidates
                    .ok_or_else(|| bad("missing candidate input"))?;
                input(exec.limit_stop, sink)
            }
            Self::Apply(op) => op.execute(exec, sink),
            Self::TableFunction(op) => op.execute(exec, sink),
            Self::Derived(op) => op.execute(exec, sink),
            Self::ColumnScan(op) => op.execute(exec, sink),
            Self::Set(op) => op.execute(exec, sink),
            Self::Filter(op) => op.execute(exec, sink),
            Self::Project(op) => op.execute(exec, sink),
            Self::Limit(op) => op.execute(exec, sink),
            Self::Spool(node) => node.execute(exec, sink),
            Self::HashJoin(op) => op.execute(exec, sink),
            Self::NestedLoopJoin(op) => op.execute(exec, sink),
            Self::HashAggregate(op) => op.execute(exec, sink),
            Self::Window(op) => op.execute(exec, sink),
            Self::Sort(op) => op.execute(exec, sink),
        }
    }
}

pub(super) fn is_limit_stopped(exec: &ExecContext<'_, '_, '_>) -> bool {
    exec.limit_stop
        .is_some_and(|stop| stop.load(AtomicOrdering::Relaxed))
}

fn cell_payload_bytes(cell: &Cell) -> usize {
    match cell {
        Cell::Decimal(s)
        | Cell::Date(s)
        | Cell::DateTime(s)
        | Cell::Timestamp(s)
        | Cell::Text(s)
        | Cell::Json(s) => s.len(),
        Cell::Binary(b) => b.len(),
        Cell::Vector(v) => v.len() * std::mem::size_of::<f32>(),
        Cell::Vector64(v) => v.len() * std::mem::size_of::<f64>(),
        _ => 0,
    }
}

pub(super) struct ChunkGather<'a> {
    schema: Schema,
    budget: &'a Budget,
    pub(super) batch: Option<(DataBatch, Reservation)>,
    payload_bytes: usize,
}

impl<'a> ChunkGather<'a> {
    pub(super) fn new(schema: Schema, budget: &'a Budget) -> Self {
        Self {
            schema,
            budget,
            batch: None,
            payload_bytes: 0,
        }
    }

    pub(super) fn ensure_batch(&mut self) -> Result<()> {
        if self.batch.is_none() {
            let bytes = DataBatch::scan_allocation_bound(
                &self.schema,
                self.schema.fields.len(),
                CHUNK_ROWS,
                0,
            )?;
            let ticket = self.budget.reserve(bytes)?;
            self.batch = Some((DataBatch::new_empty(&self.schema, None)?, ticket));
            self.payload_bytes = 0;
        }
        Ok(())
    }

    pub(super) fn push_row_with(
        &mut self,
        cancel: &AtomicBool,
        sink: &mut dyn FnMut(DataChunk) -> Result<()>,
        fill: impl FnOnce(&mut DataBatch, &mut usize) -> Result<()>,
    ) -> Result<()> {
        self.ensure_batch()?;
        let (batch, _) = self.batch.as_mut().unwrap();
        fill(batch, &mut self.payload_bytes)?;
        batch.finish_projected_row();
        if batch.rows() == CHUNK_ROWS || self.payload_bytes >= 1_048_576 {
            self.flush(cancel, sink)?;
        }
        Ok(())
    }

    pub(super) fn push_cells(
        &mut self,
        values: &[Cell],
        cancel: &AtomicBool,
        sink: &mut dyn FnMut(DataChunk) -> Result<()>,
    ) -> Result<()> {
        self.ensure_batch()?;
        let added_payload = values.iter().map(cell_payload_bytes).sum::<usize>();
        self.payload_bytes = self.payload_bytes.saturating_add(added_payload);
        let (batch, ticket) = self.batch.as_mut().unwrap();
        if added_payload != 0 {
            ticket.resize(DataBatch::scan_allocation_bound(
                &self.schema,
                self.schema.fields.len(),
                CHUNK_ROWS,
                self.payload_bytes,
            )?)?;
        }
        for (slot, value) in values.iter().enumerate() {
            batch.push_projected_exec_value(slot, value)?;
        }
        batch.finish_projected_row();
        if batch.rows() == CHUNK_ROWS || self.payload_bytes >= 1_048_576 {
            self.flush(cancel, sink)?;
        }
        Ok(())
    }

    pub(super) fn flush(
        &mut self,
        cancel: &AtomicBool,
        sink: &mut dyn FnMut(DataChunk) -> Result<()>,
    ) -> Result<()> {
        check_cancel(cancel)?;
        if let Some((batch, ticket)) = self.batch.take() {
            self.payload_bytes = 0;
            if batch.rows() > 0 {
                let chunk = DataChunk::from_batch(batch, ticket)?;
                sink(chunk)?;
            }
        }
        Ok(())
    }
}
