//! Composable vectorized physical operator tree over DataChunk, Budget, and external spill.
use std::cell::RefCell;
use std::collections::HashSet;
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, AtomicU64, Ordering as AtomicOrdering},
    mpsc::{SyncSender, TryRecvError, sync_channel},
};

use super::{
    Flow,
    aggregate::DecimalSum,
    expression::{
        BoundExpr, BoundPredicate, EvalEnv, ExprScratch, FastRowValue, KeyAtom, KeyRef,
        canonical_atom,
    },
    join::{CompactHashTable, KeyLayout, Probe, ProbeState},
    scheduler::Coordinator,
    spill::{self, ExternalSortRuns, HashPartitions, PARTITIONS, read_record},
    subquery::{SubqueryPlan, SubqueryRuntime, SubqueryState},
};
use crate::{
    batch::{
        BatchValue, DataBatch, DataChunk, SelectionVector, SlotId,
        lease::{Budget, Reservation},
    },
    context::EvalContext,
    query::ParallelPredicate,
    sequences::Sequences,
    sort::{SortDirection, compare_sort_values},
    storage::{
        View,
        column_engine_read::{ColdScanBlock, ColumnMask, Morsel, PruneOp, ScanSource, ScanSpec},
    },
    types::{Cell, Error, Kind, Reply, Result, Schema, bad, check_cancel},
};

pub(crate) const CHUNK_ROWS: usize = 1024;
const JOIN_SPILL_THRESHOLD_BYTES: usize = 224 * 1024 * 1024;
const JOIN_HEADROOM_BYTES: usize = 16 * 1024 * 1024;
const AGG_SPILL_THRESHOLD_BYTES: usize = 360 * 1024 * 1024;
const AGG_HEADROOM_BYTES: usize = 16 * 1024 * 1024;
const SORT_SPILL_THRESHOLD_BYTES: usize = 12 * 1024 * 1024;
pub(super) const SORT_HEADROOM_BYTES: usize = 10 * 1024 * 1024;
const TOPN_HEAP_LIMIT: usize = 16_384;
const MAX_SPILL_DEPTH: usize = 3;
const RF_BLOOM_WORDS: usize = 32 * 1024;
const RF_BLOOM_MAX_ROWS: usize = 524_288;

#[cfg(test)]
thread_local! {
    pub(crate) static TEST_HASH_JOIN_BUILD_HOOK: RefCell<Option<Box<dyn Fn()>>> =
        const { RefCell::new(None) };
    pub(crate) static TEST_SORT_RUN_HOOK: RefCell<Option<Box<dyn Fn()>>> =
        const { RefCell::new(None) };
}

pub(super) fn join_spill_threshold() -> usize {
    #[cfg(test)]
    if let Some(limit) = spill::TEST_FORCE_JOIN_SPILL_BYTES.get() {
        return limit;
    }
    JOIN_SPILL_THRESHOLD_BYTES
}

fn agg_spill_threshold() -> usize {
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
    AGG_SPILL_THRESHOLD_BYTES
}

pub(super) fn sort_spill_threshold() -> usize {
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
    SORT_SPILL_THRESHOLD_BYTES
}

fn join_needs_spill(tbl: &CompactHashTable<'_>, threshold: usize, budget: &Budget) -> bool {
    let allocated = tbl.allocated_bytes();
    let growth_headroom = if tbl.rows() > 0 {
        allocated.saturating_mul(2).saturating_add(2 * 1024 * 1024)
    } else {
        0
    };
    allocated >= threshold || budget.available() < JOIN_HEADROOM_BYTES.max(growth_headroom)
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

#[derive(Clone)]
pub(super) struct RuntimeTarget {
    pub(super) scan_id: usize,
    pub(super) column: usize,
    pub(super) kind: Kind,
}

pub(super) struct KeyRangeBloom {
    min_val: i128,
    max_val: i128,
    is_empty: bool,
    bloom: Option<Vec<u64>>,
}

impl KeyRangeBloom {
    #[inline]
    fn mix(v: i128) -> u64 {
        let mut x = (v as u64) ^ ((v >> 64) as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15);
        x = (x ^ (x >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        x = (x ^ (x >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        x ^ (x >> 31)
    }

    #[inline]
    fn may_contain(&self, v: i128) -> bool {
        if self.is_empty || v < self.min_val || v > self.max_val {
            return false;
        }
        let Some(words) = &self.bloom else {
            return true;
        };
        let bit_mask = words.len() * 64 - 1;
        let h1 = Self::mix(v);
        let h2 = h1.rotate_left(23) ^ 0x517c_c1b7_2722_0a95;
        let p1 = (h1 as usize) & bit_mask;
        let p2 = (h2 as usize) & bit_mask;
        (words[p1 >> 6] & (1u64 << (p1 & 63))) != 0 && (words[p2 >> 6] & (1u64 << (p2 & 63))) != 0
    }

    fn push_prune_ops(&self, col_idx: usize, kind: &Kind, out: &mut Vec<(usize, PruneOp)>) {
        if self.is_empty {
            return;
        }
        let to_cell = |v: i128| -> Option<Cell> {
            match kind {
                Kind::Uint64 => u64::try_from(v).ok().map(Cell::UInt),
                _ => i64::try_from(v).ok().map(Cell::Int),
            }
        };
        if self.min_val == self.max_val {
            if let Some(cell) = to_cell(self.min_val) {
                out.push((col_idx, PruneOp::Eq(cell)));
            }
        } else {
            if let Some(min_cell) = to_cell(self.min_val) {
                out.push((col_idx, PruneOp::Ge(min_cell)));
            }
            if let Some(max_cell) = to_cell(self.max_val) {
                out.push((col_idx, PruneOp::Le(max_cell)));
            }
        }
    }
}

struct RuntimeFilterBuilder {
    min_val: i128,
    max_val: i128,
    count: usize,
    bloom: Option<Vec<u64>>,
}

impl RuntimeFilterBuilder {
    fn new() -> Self {
        Self {
            min_val: i128::MAX,
            max_val: i128::MIN,
            count: 0,
            bloom: Some(vec![0u64; RF_BLOOM_WORDS]),
        }
    }

    #[inline]
    fn insert(&mut self, v: i128) {
        self.min_val = self.min_val.min(v);
        self.max_val = self.max_val.max(v);
        self.count += 1;
        if let Some(words) = &mut self.bloom {
            if self.count > RF_BLOOM_MAX_ROWS {
                self.bloom = None;
                return;
            }
            let bit_mask = words.len() * 64 - 1;
            let h1 = KeyRangeBloom::mix(v);
            let h2 = h1.rotate_left(23) ^ 0x517c_c1b7_2722_0a95;
            let p1 = (h1 as usize) & bit_mask;
            let p2 = (h2 as usize) & bit_mask;
            words[p1 >> 6] |= 1u64 << (p1 & 63);
            words[p2 >> 6] |= 1u64 << (p2 & 63);
        }
    }

    fn finish(self) -> Arc<KeyRangeBloom> {
        Arc::new(KeyRangeBloom {
            min_val: self.min_val,
            max_val: self.max_val,
            is_empty: self.count == 0,
            bloom: if self.count == 0 { None } else { self.bloom },
        })
    }
}

struct RuntimeFilterEntry {
    scan_id: usize,
    col: usize,
    kind: Kind,
    filter: Arc<KeyRangeBloom>,
}

pub(super) struct RuntimeFilterTable {
    entries: Mutex<Vec<RuntimeFilterEntry>>,
}

impl RuntimeFilterTable {
    pub(super) fn new() -> Self {
        Self {
            entries: Mutex::new(Vec::new()),
        }
    }

    fn publish(&self, scan_id: usize, col: usize, kind: Kind, filter: Arc<KeyRangeBloom>) {
        self.entries.lock().unwrap().push(RuntimeFilterEntry {
            scan_id,
            col,
            kind,
            filter,
        });
    }

    fn filters_for(&self, scan_id: usize) -> Vec<(usize, Kind, Arc<KeyRangeBloom>)> {
        self.entries
            .lock()
            .unwrap()
            .iter()
            .filter(|entry| entry.scan_id == scan_id)
            .map(|entry| (entry.col, entry.kind.clone(), entry.filter.clone()))
            .collect()
    }
}

pub(super) type CandidateInput<'a> =
    dyn Fn(Option<&AtomicBool>, &mut dyn FnMut(DataChunk) -> Result<()>) -> Result<()> + 'a;

pub(super) struct ExecContext<'a, 'b, 'c> {
    pub(super) view: &'a View<'a>,
    pub(super) sequences: Option<&'a Sequences>,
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
            sequences: self.sequences,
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
            sequences: self.sequences,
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

    #[allow(clippy::too_many_arguments)]
    pub(super) fn run(
        &self,
        mut reply: Reply,
        view: &View<'_>,
        sequences: Option<&Sequences>,
        context: Option<EvalContext<'_>>,
        budget: &Budget,
        cancel: &AtomicBool,
        coordinator: &mut Coordinator<'_>,
        stats: &ExecutionStats,
        mut sink: Option<&mut crate::types::RowSink<'_>>,
        column_sink: Option<&mut dyn crate::batch::column_result::ColumnResultSink>,
    ) -> Result<Reply> {
        let coordinator = RefCell::new(coordinator);
        let runtime_filters = RuntimeFilterTable::new();
        let stop = AtomicBool::new(false);
        let dependent_candidate_rows = std::sync::atomic::AtomicUsize::new(0);
        let exec = ExecContext {
            view,
            sequences,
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
        self.execute_bound(&exec, &mut |chunk| {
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

pub(super) struct TableFunctionOp {
    pub(super) table: sqlparser::ast::TableWithJoins,
    pub(super) schema: Schema,
}

#[cfg(test)]
std::thread_local! {
    pub(crate) static TEST_FUNCTION_ROWS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

impl TableFunctionOp {
    fn execute(
        &self,
        exec: &ExecContext<'_, '_, '_>,
        sink: &mut dyn FnMut(DataChunk) -> Result<()>,
    ) -> Result<()> {
        if is_limit_stopped(exec) {
            return Ok(());
        }
        let source = crate::series::source(&self.table)?.expect("bound table function");
        let (plan, _) = source.plan(
            exec.eval_env
                .context
                .expect("table function evaluation context"),
            false,
        )?;
        let plan = plan.expect("runtime table function plan");
        let _saved_result = exec.budget.reserve(plan.saved_result_bytes())?;
        let mut gather = ChunkGather::new(self.schema.clone(), exec.budget);
        plan.for_each(exec.cancel, &mut |(_, row)| {
            #[cfg(test)]
            TEST_FUNCTION_ROWS.set(TEST_FUNCTION_ROWS.get() + 1);
            gather.push_cells(&row, exec.cancel, sink)?;
            Ok(!is_limit_stopped(exec))
        })?;
        gather.flush(exec.cancel, sink)
    }
}

pub(super) struct ApplyOp {
    pub(super) input: Box<PhysicalOp>,
    pub(super) table: sqlparser::ast::TableWithJoins,
    pub(super) left_schema: Schema,
    pub(super) output_schema: Schema,
    pub(super) column: String,
}

fn apply_candidate_limit(message: &str) -> Error {
    let mut error = Error::resource(message);
    error.join_candidate_limit = true;
    error
}

impl ApplyOp {
    fn execute(
        &self,
        exec: &ExecContext<'_, '_, '_>,
        sink: &mut dyn FnMut(DataChunk) -> Result<()>,
    ) -> Result<()> {
        let mut source = crate::series::source(&self.table)?.expect("compiled APPLY source");
        source.set_column(&self.column);
        let mut gather = ChunkGather::new(self.output_schema.clone(), exec.budget);
        let mut pairs = 0usize;
        let mut bytes = 0usize;
        self.input.execute(exec, &mut |chunk| {
            for row in 0..chunk.selected().len() {
                if is_limit_stopped(exec) {
                    break;
                }
                check_cancel(exec.cancel)?;
                let mut left = (0..self.left_schema.fields.len())
                    .map(|col| {
                        chunk
                            .value(SlotId(col as u16), row)
                            .map(|value| value.into_cell())
                    })
                    .collect::<Result<Vec<_>>>()?;
                let (generated, _) = source.plan_at(
                    exec.eval_env.context.expect("APPLY evaluation context"),
                    false,
                    Some(&self.left_schema),
                    &left,
                )?;
                let width = left.len();
                let left_bytes = crate::types::row_size(&left);
                generated.expect("runtime APPLY plan").for_each(
                    exec.cancel,
                    &mut |(_, right)| {
                        pairs += 1;
                        if pairs > 1_000_000 {
                            return Err(apply_candidate_limit(
                                "join exceeds 1000000 candidate pairs",
                            ));
                        }
                        bytes = bytes
                            .saturating_add(left_bytes)
                            .saturating_add(crate::types::row_size(&right));
                        if bytes > 128 * 1024 * 1024 {
                            return Err(apply_candidate_limit(
                                "join candidate processing exceeds 128 MiB",
                            ));
                        }
                        left.extend(right);
                        gather.push_cells(&left, exec.cancel, sink)?;
                        left.truncate(width);
                        Ok(!is_limit_stopped(exec))
                    },
                )?;
            }
            Ok(())
        })?;
        gather.flush(exec.cancel, sink)
    }
}

fn execute_one_row(
    exec: &ExecContext<'_, '_, '_>,
    sink: &mut dyn FnMut(DataChunk) -> Result<()>,
) -> Result<()> {
    let schema = super::schema(vec![Kind::Int]);
    let mut batch = DataBatch::new_empty(&schema, None)?;
    batch.push_projected_value(0, &Cell::Int(0))?;
    batch.finish_projected_row();
    let ticket = exec
        .budget
        .reserve(DataBatch::scan_allocation_bound(&schema, 1, 1, 0)?)?;
    sink(DataChunk::from_batch(batch, ticket)?)
}

#[cfg(test)]
std::thread_local! {
    pub(crate) static TEST_DERIVED_EXECUTIONS: std::cell::RefCell<Option<Vec<(String, bool)>>> =
        const { std::cell::RefCell::new(None) };
}

pub(super) struct DerivedOp {
    #[cfg(test)]
    pub(super) trace: Option<(String, bool)>,
    pub(super) plan: PhysicalPlan,
    pub(super) identity_schema: Option<Schema>,
    pub(super) view_scope: Option<crate::context::ViewScope>,
}

impl DerivedOp {
    fn execute(
        &self,
        exec: &ExecContext<'_, '_, '_>,
        sink: &mut dyn FnMut(DataChunk) -> Result<()>,
    ) -> Result<()> {
        if let Some(scope) = &self.view_scope {
            let context = exec
                .eval_env
                .context
                .ok_or_else(|| Error::unsupported("view context required"))?;
            let subqueries = context
                .subqueries
                .ok_or_else(|| Error::unsupported("view context required"))?;
            return subqueries.with_view_scope(scope, exec.view, context, &mut |view, context| {
                let scoped = ExecContext {
                    view,
                    eval_env: EvalEnv {
                        context: Some(context),
                        view: Some(view),
                        ..exec.eval_env
                    },
                    ..*exec
                };
                self.execute_plan(&scoped, sink)
            });
        }
        self.execute_plan(exec, sink)
    }

    fn execute_plan(
        &self,
        exec: &ExecContext<'_, '_, '_>,
        sink: &mut dyn FnMut(DataChunk) -> Result<()>,
    ) -> Result<()> {
        #[cfg(test)]
        if !is_limit_stopped(exec)
            && let Some((query, ordered)) = &self.trace
        {
            TEST_DERIVED_EXECUTIONS.with(|executions| {
                if let Some(trace) = executions.borrow_mut().as_mut() {
                    trace.push((query.clone(), *ordered));
                }
            });
        }
        let Some(schema) = &self.identity_schema else {
            return self.plan.execute_subplan(exec, sink);
        };
        let columns = schema.fields.len() - 1;
        let mut gather = ChunkGather::new(schema.clone(), exec.budget);
        self.plan.execute_subplan(exec, &mut |chunk| {
            for row in 0..chunk.selected().len() {
                check_cancel(exec.cancel)?;
                let mut values = (0..columns)
                    .map(|col| {
                        chunk
                            .value(SlotId(col as u16), row)
                            .map(|val| val.into_cell())
                    })
                    .collect::<Result<Vec<_>>>()?;
                let mut key = String::new();
                for col in columns..chunk.columns().len() {
                    match chunk.value(SlotId(col as u16), row)?.into_cell() {
                        Cell::Text(part) => key.push_str(&part),
                        Cell::Null => (),
                        _ => return Err(crate::row_identity::unsupported()),
                    }
                }
                values.push(Cell::Text(key));
                gather.push_cells(&values, exec.cancel, sink)?;
                if is_limit_stopped(exec) {
                    break;
                }
            }
            gather.flush(exec.cancel, sink)
        })
    }
}

pub(super) fn is_limit_stopped(exec: &ExecContext<'_, '_, '_>) -> bool {
    exec.limit_stop
        .is_some_and(|stop| stop.load(AtomicOrdering::Relaxed))
}

pub(super) enum ScanLookup {
    PrimaryPrefix(Vec<Cell>),
    SecondaryIndex {
        index: Box<crate::types::Index>,
        values: Vec<Cell>,
        sorted_int_pk: bool,
    },
}

pub(super) struct ScanOp {
    pub(super) scan_id: usize,
    pub(super) table: String,
    pub(super) schema: Schema,
    pub(super) early: ColumnMask,
    pub(super) late: Option<ColumnMask>,
    pub(super) predicate: Option<ParallelPredicate>,
    pub(super) prune: Vec<(usize, PruneOp)>,
    pub(super) output_sources: Vec<(bool, usize)>,
    pub(super) lookup: Option<ScanLookup>,
    pub(super) ivfflat_query: Option<Box<sqlparser::ast::Query>>,
    pub(super) fulltext_filter: Option<Box<sqlparser::ast::Expr>>,
    pub(super) include_row_key: bool,
}

#[derive(Clone, Copy)]
struct MorselScanCtx<'a> {
    candidate_rows: Option<(&'a std::sync::atomic::AtomicUsize, usize)>,
    budget: &'a Budget,
    cancel: &'a AtomicBool,
    stats: &'a ExecutionStats,
}

impl MorselScanCtx<'_> {
    fn charge_candidates(self, rows: usize) -> Result<()> {
        if let Some((counter, limit)) = self.candidate_rows {
            super::subquery::charge_candidate_rows(counter, limit, rows)?;
        }
        Ok(())
    }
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

impl ScanOp {
    fn filter_chunk(
        &self,
        chunk: &mut DataChunk,
        rf_checks: &[(usize, bool, Arc<KeyRangeBloom>)],
        ctx: MorselScanCtx<'_>,
    ) -> Result<bool> {
        let count = chunk.selected().len();
        if count == 0 {
            return Ok(false);
        }
        if self.predicate.is_none() && rf_checks.is_empty() {
            return Ok(true);
        }
        check_cancel(ctx.cancel)?;
        let _ticket = ctx.budget.reserve(count * std::mem::size_of::<u32>())?;
        let mut rows = Vec::with_capacity(count);
        for row in 0..count {
            if let Some(predicate) = &self.predicate {
                let ok = predicate.matches_values(true, |column| {
                    chunk.value(
                        SlotId(column.try_into().map_err(|_| bad("invalid filter slot"))?),
                        row,
                    )
                })?;
                if !ok {
                    continue;
                }
            }
            let mut rf_ok = true;
            for (col, unsigned, bloom) in rf_checks {
                let val = chunk.value(SlotId(*col as u16), row)?;
                let matched = match (val, *unsigned) {
                    (BatchValue::Int(v), false) => bloom.may_contain(i128::from(v)),
                    (BatchValue::UInt(v), true) => bloom.may_contain(i128::from(v)),
                    (BatchValue::Null, _) => false,
                    _ => true,
                };
                if !matched {
                    ctx.stats
                        .rf_pruned_rows
                        .fetch_add(1, AtomicOrdering::Relaxed);
                    rf_ok = false;
                    break;
                }
            }
            if rf_ok {
                rows.push(u32::try_from(row).map_err(|_| bad("selection too large"))?);
            }
        }
        if rows.is_empty() {
            return Ok(false);
        }
        let selected = SelectionVector::from_indices(ctx.budget, &rows)?;
        chunk.select(selected)?;
        Ok(true)
    }

    fn needed_mask(&self) -> Vec<bool> {
        let early = self.early.as_slice();
        let late = self.late.as_ref().map(|m| m.as_slice());
        (0..self.schema.fields.len())
            .map(|i| {
                early.get(i).copied().unwrap_or(false)
                    || late.is_some_and(|l| l.get(i).copied().unwrap_or(false))
            })
            .collect()
    }

    #[allow(clippy::too_many_arguments)]
    fn flush_row_batch(
        &self,
        batch: DataBatch,
        selected_cols: usize,
        payload_bytes: usize,
        rf_checks: &[(usize, bool, Arc<KeyRangeBloom>)],
        flat_sources: &[(bool, usize)],
        ctx: MorselScanCtx<'_>,
        sink: &mut dyn FnMut(DataChunk) -> Result<()>,
    ) -> Result<()> {
        if batch.rows() == 0 {
            return Ok(());
        }
        let bound = DataBatch::scan_allocation_bound(
            &self.schema,
            selected_cols,
            batch.rows(),
            payload_bytes,
        )?;
        ctx.charge_candidates(batch.rows())?;
        let ticket = ctx.budget.reserve(bound)?;
        let mut chunk = DataChunk::from_batch(batch, ticket)?;
        if self.filter_chunk(&mut chunk, rf_checks, ctx)? {
            let projected = chunk.project_selected_from(None, flat_sources)?;
            sink(projected)?;
        }
        Ok(())
    }

    fn emit_row_stream(
        &self,
        exec: &ExecContext<'_, '_, '_>,
        needed_mask: &[bool],
        rf_checks: &[(usize, bool, Arc<KeyRangeBloom>)],
        ctx: MorselScanCtx<'_>,
        sink: &mut dyn FnMut(DataChunk) -> Result<()>,
        drive: impl FnOnce(&mut dyn FnMut(crate::types::Row) -> Result<bool>) -> Result<()>,
    ) -> Result<()> {
        let selected_cols = needed_mask.iter().filter(|&&v| v).count();
        let flush_rows = if exec.limit_stop.is_some() {
            1
        } else {
            crate::batch::BATCH_ROWS
        };
        let flat_sources: Vec<(bool, usize)> = self
            .output_sources
            .iter()
            .map(|&(_, col)| (false, col))
            .collect();
        let mut batch = DataBatch::new_empty(&self.schema, Some(needed_mask))?;
        let mut payload_bytes = 0usize;
        let mut flush_err: Option<Error> = None;

        drive(&mut |row| {
            check_cancel(ctx.cancel)?;
            if is_limit_stopped(exec) {
                return Ok(false);
            }
            if row.len() != self.schema.fields.len() {
                return Err(bad("scan row width mismatch"));
            }
            for (col, cell) in row.iter().enumerate() {
                if needed_mask[col] {
                    payload_bytes = payload_bytes.saturating_add(cell_payload_bytes(cell));
                    batch.push_projected_exec_value(col, cell)?;
                }
            }
            batch.finish_projected_row();
            if batch.rows() >= flush_rows {
                let full = std::mem::replace(
                    &mut batch,
                    DataBatch::new_empty(&self.schema, Some(needed_mask))?,
                );
                let bytes = std::mem::take(&mut payload_bytes);
                if let Err(err) = self.flush_row_batch(
                    full,
                    selected_cols,
                    bytes,
                    rf_checks,
                    &flat_sources,
                    ctx,
                    sink,
                ) {
                    flush_err = Some(err);
                    return Ok(false);
                }
            }
            Ok(!is_limit_stopped(exec))
        })?;

        if let Some(err) = flush_err {
            return Err(err);
        }
        if !is_limit_stopped(exec) {
            self.flush_row_batch(
                batch,
                selected_cols,
                payload_bytes,
                rf_checks,
                &flat_sources,
                ctx,
                sink,
            )?;
        }
        Ok(())
    }

    fn emit_sorted_index_rows(
        &self,
        view: &View<'_>,
        keys: Vec<String>,
        exec: &ExecContext<'_, '_, '_>,
        rf_checks: &[(usize, bool, Arc<KeyRangeBloom>)],
        scan_ctx: MorselScanCtx<'_>,
        sink: &mut dyn FnMut(DataChunk) -> Result<()>,
    ) -> Result<()> {
        let mut memory = exec.budget.reserve(0)?;
        let rows = view.sorted_index_rows(&self.table, keys, exec.cancel, &mut memory)?;
        self.emit_row_stream(
            exec,
            &self.needed_mask(),
            rf_checks,
            scan_ctx,
            sink,
            |emit| {
                for (_, row) in rows {
                    if !emit(row)? {
                        break;
                    }
                }
                Ok(())
            },
        )
    }

    fn scan_morsel(
        &self,
        source: &ScanSource<'_>,
        morsel: &Morsel<'_>,
        rf_checks: &[(usize, bool, Arc<KeyRangeBloom>)],
        ctx: MorselScanCtx<'_>,
        io: Option<&crate::rocks::ScanIo<'_>>,
    ) -> Result<Option<DataChunk>> {
        check_cancel(ctx.cancel)?;
        let mut early = source.decode_with_io(morsel, &self.early, None, ctx.cancel, io)?;
        ctx.charge_candidates(early.chunk().selected().len())?;
        if !self.filter_chunk(early.chunk_mut(), rf_checks, ctx)? {
            return Ok(None);
        }

        let out = if let Some(late_mask) = &self.late {
            let late = source.decode_with_io(
                morsel,
                late_mask,
                Some(early.morsel_selection()),
                ctx.cancel,
                io,
            )?;
            let projected = early
                .chunk()
                .project_selected_from(Some(late.chunk()), &self.output_sources)?;
            drop(late);
            drop(early);
            projected
        } else {
            let projected = early
                .chunk()
                .project_selected_from(None, &self.output_sources)?;
            drop(early);
            projected
        };
        Ok(Some(out))
    }

    fn execute(
        &self,
        exec: &ExecContext<'_, '_, '_>,
        sink: &mut dyn FnMut(DataChunk) -> Result<()>,
    ) -> Result<()> {
        let active_filters = exec.runtime_filters.filters_for(self.scan_id);
        if active_filters.iter().any(|(_, _, rf)| rf.is_empty) {
            return Ok(());
        }

        let mut prune = self.prune.clone();
        let mut rf_checks = Vec::new();
        for (col, kind, filter) in &active_filters {
            filter.push_prune_ops(*col, kind, &mut prune);
            if *col < self.early.as_slice().len() && self.early.as_slice()[*col] {
                rf_checks.push((*col, *kind == Kind::Uint64, filter.clone()));
            }
        }
        let scan_ctx = MorselScanCtx {
            candidate_rows: exec.charge_candidate_scans.then(|| {
                (
                    exec.dependent_candidate_rows,
                    super::subquery::candidate_row_limit(),
                )
            }),
            budget: exec.budget,
            cancel: exec.cancel,
            stats: exec.stats,
        };

        if exec.view.virtual_system_table(&self.table)?.is_some() {
            let sequences = exec.sequences.ok_or_else(|| {
                Error::unsupported("virtual system table scan requires engine sequences")
            })?;
            let rows =
                crate::engine::virtual_system_rows(exec.view, &self.table, sequences, exec.cancel)?
                    .ok_or_else(|| bad("virtual system table disappeared"))?;
            let needed = self.needed_mask();
            return self.emit_row_stream(exec, &needed, &rf_checks, scan_ctx, sink, |emit| {
                for (_, row) in rows {
                    if !emit(row)? {
                        break;
                    }
                }
                Ok(())
            });
        }

        let temp_view = exec.view.temporary(&self.table)?;
        let active_view = temp_view.as_ref().unwrap_or(exec.view);

        if active_view.is_snapshot_relation(&self.table) {
            let needed = self.needed_mask();
            return self.emit_row_stream(exec, &needed, &rf_checks, scan_ctx, sink, |emit| {
                active_view.for_each_row(&self.table, exec.cancel, None, None, &mut |(_, row)| {
                    emit(row)
                })
            });
        }

        if self.include_row_key {
            let trace = exec.eval_env.context.and_then(|context| context.lock_trace);
            let lock_source = trace
                .map(|trace| crate::query::lock_source(trace, active_view, &self.table))
                .transpose()?;
            let needed = self.needed_mask();
            let base_schema = Schema {
                fields: self.schema.fields[..self.schema.fields.len().saturating_sub(1)].to_vec(),
                ..self.schema.clone()
            };
            let lock_source = lock_source.map(|id| {
                let table = active_view.key(&self.table);
                let kinds = base_schema
                    .primary
                    .iter()
                    .map(|&i| base_schema.fields[i].kind.clone())
                    .collect::<Vec<_>>();
                (id, table, kinds)
            });
            let append_key = |row: &mut crate::types::Row, key: String| -> Result<()> {
                let key = match (trace, &lock_source) {
                    (Some(trace), Some((id, table, kinds))) => {
                        let sort_key = crate::storage::column_sort_key_for_row(
                            table,
                            &base_schema,
                            kinds,
                            &key,
                            row,
                        )?;
                        trace.key(*id, &sort_key)?
                    }
                    _ => key,
                };
                row.push(Cell::Text(key));
                Ok(())
            };
            return self.emit_row_stream(exec, &needed, &rf_checks, scan_ctx, sink, |emit| {
                if let Some(ScanLookup::PrimaryPrefix(values)) = &self.lookup {
                    active_view.for_each_primary_prefix(
                        &self.table,
                        &base_schema,
                        values,
                        exec.cancel,
                        None,
                        &mut |(key, mut row)| {
                            append_key(&mut row, key)?;
                            emit(row)
                        },
                    )
                } else {
                    active_view.for_each_row(
                        &self.table,
                        exec.cancel,
                        None,
                        None,
                        &mut |(key, mut row)| {
                            append_key(&mut row, key)?;
                            emit(row)
                        },
                    )
                }
            });
        }

        if let Some(filter) = &self.fulltext_filter
            && let Some(context) = exec.eval_env.context
            && let Some(keys) = crate::fulltext::postings::candidates(
                active_view,
                &self.table,
                &self.schema,
                filter,
                context,
                exec.cancel,
            )?
        {
            let key_bytes = keys.iter().map(String::capacity).sum::<usize>();
            let _keys = exec
                .budget
                .reserve(key_bytes + keys.capacity() * size_of::<String>())?;
            return self.emit_sorted_index_rows(
                active_view,
                keys,
                exec,
                &rf_checks,
                scan_ctx,
                sink,
            );
        }

        let dependent_lookup = exec
            .lookup
            .filter(|(scan, _)| *scan == self.scan_id)
            .map(|(_, lookup)| lookup);
        if let Some(lookup) = dependent_lookup.or(self.lookup.as_ref()) {
            let needed = self.needed_mask();
            return match lookup {
                ScanLookup::PrimaryPrefix(values) => {
                    #[cfg(test)]
                    crate::query::PRIMARY_PREFIX_LOOKUPS.with(|count| count.set(count.get() + 1));
                    self.emit_row_stream(exec, &needed, &rf_checks, scan_ctx, sink, |emit| {
                        active_view.for_each_primary_prefix_values(
                            &self.table,
                            &self.schema,
                            values,
                            exec.cancel,
                            Some(&needed),
                            &mut |row| {
                                #[cfg(test)]
                                if dependent_lookup.is_some() {
                                    super::subquery::TEST_PREFIX_ROWS
                                        .set(super::subquery::TEST_PREFIX_ROWS.get() + 1);
                                }
                                emit(row)
                            },
                        )
                    })
                }
                ScanLookup::SecondaryIndex {
                    index,
                    values,
                    sorted_int_pk,
                } => {
                    let keys = crate::storage::lookup(
                        active_view,
                        &self.table,
                        &self.schema,
                        index,
                        values,
                        exec.cancel,
                    )?;
                    if *sorted_int_pk {
                        self.emit_sorted_index_rows(
                            active_view,
                            keys,
                            exec,
                            &rf_checks,
                            scan_ctx,
                            sink,
                        )
                    } else {
                        self.emit_row_stream(exec, &needed, &rf_checks, scan_ctx, sink, |emit| {
                            active_view.for_each_row_by_key(
                                &self.table,
                                keys,
                                exec.cancel,
                                &mut |(_, row)| emit(row),
                            )
                        })
                    }
                }
            };
        }

        if let Some(query) = &self.ivfflat_query
            && let Some(context) = exec.eval_env.context
            && let Some(search) = crate::ivfflat::plan(
                query,
                Some(&self.schema),
                active_view,
                Some(&self.table),
                context,
                exec.cancel,
            )?
        {
            let needed = self.needed_mask();
            return self.emit_row_stream(exec, &needed, &rf_checks, scan_ctx, sink, |emit| {
                search.for_each_row(active_view, &self.table, exec.cancel, &mut |(_, row)| {
                    emit(row)
                })
            });
        }

        #[cfg(test)]
        let disable_pruning = crate::exec_guard::block_pruning_disabled();
        #[cfg(not(test))]
        let disable_pruning = false;
        let prune = if disable_pruning { Vec::new() } else { prune };
        if !active_view.is_committed_read() {
            let needed = self.needed_mask();
            return self.emit_row_stream(exec, &needed, &rf_checks, scan_ctx, sink, |emit| {
                active_view.scan_column_rows(&self.table, exec.cancel, Some(&needed), &prune, emit)
            });
        }

        let spec = ScanSpec {
            batch_rows: crate::batch::BATCH_ROWS,
            prune,
        };

        let outer_io =
            |read: &mut dyn FnMut() -> Result<()>| exec.coordinator.borrow_mut().without_cpu(read);

        exec.view.with_scan_with_io(
            &self.table,
            &spec,
            exec.budget,
            exec.cancel,
            Some(&outer_io),
            |source| {
                let limit_stop = exec.limit_stop;
                let shared_pages = Mutex::new(source.cold_blocks());
                let next_shared_block =
                    |coord: &RefCell<&mut Coordinator<'_>>| -> Result<Option<ColdScanBlock>> {
                        loop {
                            check_cancel(scan_ctx.cancel)?;
                            if limit_stop.is_some_and(|s| s.load(AtomicOrdering::Relaxed)) {
                                return Ok(None);
                            }
                            let block = coord.borrow_mut().pause_with(|coordinator| {
                                let coordinator = RefCell::new(coordinator);
                                let fetch_io = |read: &mut dyn FnMut() -> Result<()>| {
                                    coordinator.borrow_mut().without_cpu(read)
                                };
                                let mut pages = shared_pages.lock().unwrap();
                                pages.next_scan_block(scan_ctx.budget, Some(&fetch_io))
                            })?;
                            let Some(block) = block else {
                                return Ok(None);
                            };
                            if !source.cold_block_may_match(&block.0) {
                                source.record_pruned_block();
                                continue;
                            }
                            return Ok(Some(block));
                        }
                    };

                let scan_res = exec.coordinator.borrow_mut().with_worker(
                    |input: ColdScanInput, peer| {
                        let reader = source.cold_reader(scan_ctx.budget)?;
                        let peer = RefCell::new(peer);
                        let peer_io = |read: &mut dyn FnMut() -> Result<()>| {
                            peer.borrow_mut().without_cpu(read)
                        };
                        let mut counted_worker = false;
                        while let Some(block) = next_shared_block(&peer)? {
                            if input.stop.load(AtomicOrdering::Acquire) {
                                break;
                            }
                            if !counted_worker {
                                scan_ctx
                                    .stats
                                    .workers_used
                                    .fetch_add(1, AtomicOrdering::Relaxed);
                                counted_worker = true;
                            }
                            reader.scan_cold_block(
                                block,
                                scan_ctx.cancel,
                                Some(&peer_io),
                                |morsel, io| {
                                    if input.stop.load(AtomicOrdering::Acquire) {
                                        return Ok(false);
                                    }
                                    if let Some(chunk) =
                                        self.scan_morsel(&reader, morsel, &rf_checks, scan_ctx, io)?
                                    {
                                        return peer
                                            .borrow_mut()
                                            .pause(|| Ok(input.tx.send(chunk).is_ok()));
                                    }
                                    Ok(true)
                                },
                            )?;
                            if input.stop.load(AtomicOrdering::Acquire) {
                                break;
                            }
                        }
                        let metrics = reader.metrics();
                        scan_ctx
                            .stats
                            .zm_seen_blocks
                            .fetch_add(metrics.cold_blocks_seen, AtomicOrdering::Relaxed);
                        scan_ctx
                            .stats
                            .zm_pruned_blocks
                            .fetch_add(metrics.cold_blocks_pruned, AtomicOrdering::Relaxed);
                        scan_ctx
                            .stats
                            .compressed_bytes
                            .fetch_add(metrics.compressed_bytes, AtomicOrdering::Relaxed);
                        #[cfg(test)]
                        {
                            let rt = reader.test_read_trace();
                            let mut dst = scan_ctx.stats.test_trace.lock().unwrap();
                            dst.blocks.extend(rt.blocks);
                            dst.columns.extend(rt.columns);
                            dst.column_bytes = dst.column_bytes.saturating_add(rt.column_bytes);
                        }
                        Ok(())
                    },
                    |primary, worker| {
                        let primary = RefCell::new(primary);
                        let prim_io = |read: &mut dyn FnMut() -> Result<()>| {
                            primary.borrow_mut().without_cpu(read)
                        };
                        let Some(mut worker) = worker else {
                            return source.for_each_morsel_with_io(
                                scan_ctx.cancel,
                                Some(&prim_io),
                                |morsel, io| {
                                    if is_limit_stopped(exec) {
                                        return Ok(false);
                                    }
                                    if let Some(chunk) =
                                        self.scan_morsel(&source, morsel, &rf_checks, scan_ctx, io)?
                                    {
                                        sink(chunk)?;
                                    }
                                    Ok(!is_limit_stopped(exec))
                                },
                            );
                        };

                        let (tx, rx) = sync_channel(16);
                        let stop = worker.stop_signal();
                        let Some(first_worker_block) = next_shared_block(&primary)? else {
                            return source.scan_hot_rows(
                                scan_ctx.cancel,
                                Some(&prim_io),
                                |morsel, io| {
                                    if is_limit_stopped(exec) {
                                        return Ok(false);
                                    }
                                    if let Some(chunk) =
                                        self.scan_morsel(&source, morsel, &rf_checks, scan_ctx, io)?
                                    {
                                        sink(chunk)?;
                                    }
                                    Ok(!is_limit_stopped(exec))
                                },
                            );
                        };
                        // Keep one bounded task per worker. Each task owns its reader and takes
                        // the next block from the shared catalog cursor, while the coordinator
                        // scans the peeked block on its own permit.
                        let worker_count = worker.capacity();
                        scan_ctx
                            .stats
                            .workers_used
                            .fetch_max(1, AtomicOrdering::Relaxed);
                        for _ in 0..worker_count {
                            worker.submit(
                                ColdScanInput {
                                    tx: tx.clone(),
                                    stop: stop.clone(),
                                },
                                scan_ctx.cancel,
                            )?;
                        }
                        drop(tx);

                        let main_res: Result<()> = (|| {
                            let mut next_b = Some(first_worker_block);
                            while let Some(b0) = next_b {
                                source.scan_cold_block(
                                    b0,
                                    scan_ctx.cancel,
                                    Some(&prim_io),
                                    |morsel, io| {
                                        if is_limit_stopped(exec) {
                                            return Ok(false);
                                        }
                                        if let Some(chunk) = self.scan_morsel(
                                            &source, morsel, &rf_checks, scan_ctx, io,
                                        )? {
                                            sink(chunk)?;
                                        }
                                        Ok(!is_limit_stopped(exec))
                                    },
                                )?;
                                if is_limit_stopped(exec) {
                                    stop.store(true, AtomicOrdering::Release);
                                    break;
                                }
                                let mut worker_done = false;
                                loop {
                                    match rx.try_recv() {
                                        Ok(chunk) => {
                                            sink(chunk)?;
                                            if is_limit_stopped(exec) {
                                                stop.store(true, AtomicOrdering::Release);
                                                break;
                                            }
                                        }
                                        Err(TryRecvError::Empty) => break,
                                        Err(TryRecvError::Disconnected) => {
                                            worker_done = true;
                                            break;
                                        }
                                    }
                                }
                                if is_limit_stopped(exec) || worker_done {
                                    break;
                                }
                                next_b = next_shared_block(&primary)?;
                                if next_b.is_none() {
                                    while let Some(chunk) = primary.borrow_mut().receive(&rx)? {
                                        if is_limit_stopped(exec) {
                                            stop.store(true, AtomicOrdering::Release);
                                            break;
                                        }
                                        sink(chunk)?;
                                    }
                                }
                            }
                            Ok(())
                        })();
                        if main_res.is_err() {
                            stop.store(true, AtomicOrdering::Release);
                        }
                        drop(rx);
                        let drain_res = (|| {
                            while worker.pending() {
                                worker.drain(&mut primary.borrow_mut())?;
                            }
                            Ok(())
                        })();
                        main_res?;
                        drain_res?;

                        if is_limit_stopped(exec) {
                            return Ok(());
                        }
                        source.scan_hot_rows(scan_ctx.cancel, Some(&prim_io), |morsel, io| {
                            if is_limit_stopped(exec) {
                                return Ok(false);
                            }
                            if let Some(chunk) =
                                self.scan_morsel(&source, morsel, &rf_checks, scan_ctx, io)?
                            {
                                sink(chunk)?;
                            }
                            Ok(!is_limit_stopped(exec))
                        })
                    },
                );
                let metrics = source.metrics();
                scan_ctx
                    .stats
                    .zm_seen_blocks
                    .fetch_add(metrics.cold_blocks_seen, AtomicOrdering::Relaxed);
                scan_ctx
                    .stats
                    .zm_pruned_blocks
                    .fetch_add(metrics.cold_blocks_pruned, AtomicOrdering::Relaxed);
                scan_ctx
                    .stats
                    .compressed_bytes
                    .fetch_add(metrics.compressed_bytes, AtomicOrdering::Relaxed);
                #[cfg(test)]
                {
                    let rt = source.test_read_trace();
                    let mut dst = scan_ctx.stats.test_trace.lock().unwrap();
                    dst.blocks.extend(rt.blocks);
                    dst.columns.extend(rt.columns);
                    dst.column_bytes = dst.column_bytes.saturating_add(rt.column_bytes);
                }
                scan_res
            },
        )
    }
}

struct ColdScanInput {
    tx: SyncSender<DataChunk>,
    stop: Arc<AtomicBool>,
}

pub(super) struct FilterOp {
    pub(super) input: Box<PhysicalOp>,
    pub(super) predicate: BoundPredicate,
}

impl FilterOp {
    fn execute(
        &self,
        exec: &ExecContext<'_, '_, '_>,
        sink: &mut dyn FnMut(DataChunk) -> Result<()>,
    ) -> Result<()> {
        let mut scratch = ExprScratch::new(exec.budget)
            .with_division_by_zero(exec.eval_env.division_by_zero_is_error);
        self.input.execute(exec, &mut |mut chunk| {
            let selected = self.predicate.select_with_env(
                &chunk,
                &mut scratch,
                &exec.eval_env,
                exec.cancel,
            )?;
            if selected.len() == 0 {
                return Ok(());
            }
            chunk.select(selected)?;
            sink(chunk)
        })
    }
}

pub(super) struct ProjectOp {
    pub(super) input: Box<PhysicalOp>,
    pub(super) exprs: Vec<BoundExpr>,
    pub(super) output_schema: Schema,
    pub(super) split_count: Option<(usize, SlotId, Kind)>,
}

impl ProjectOp {
    fn execute(
        &self,
        exec: &ExecContext<'_, '_, '_>,
        sink: &mut dyn FnMut(DataChunk) -> Result<()>,
    ) -> Result<()> {
        if let Some((_, slot, kind)) = &self.split_count {
            // Check the implicit column cast before SPLIT_PART can report a
            // zero count. Re-read the stable input without retaining its rows.
            self.input
                .execute(&exec.without_limit_stop(), &mut |chunk| {
                    for row in 0..chunk.selected().len() {
                        check_cancel(exec.cancel)?;
                        let value = chunk.value(*slot, row)?.into_cell();
                        if matches!(kind, Kind::Int8 | Kind::Int16 | Kind::Int24 | Kind::Int32)
                            && let Cell::Int(value) = value
                            && value < 0
                        {
                            return Err(Error::new(
                                1690,
                                "22001",
                                format!("data out of range: data type uint, value '{value}'"),
                            ));
                        }
                        crate::numeric_cast::cast(value, &Kind::Uint32)?;
                    }
                    Ok(())
                })?;
        }
        let passthrough: Option<Vec<(bool, usize)>> = self
            .exprs
            .iter()
            .map(|expr| match expr {
                BoundExpr::Slot { slot, .. } => Some((false, slot.0 as usize)),
                _ => None,
            })
            .collect();
        if let Some(sources) = passthrough {
            return self.input.execute(exec, &mut |chunk| {
                if chunk.selected().len() == 0 {
                    return Ok(());
                }
                let projected = chunk.project_selected_from(None, &sources)?;
                drop(chunk);
                sink(projected)
            });
        }
        let patterns = crate::like::Patterns::default();
        let mut gather = ChunkGather::new(self.output_schema.clone(), exec.budget);
        self.input.execute(exec, &mut |chunk| {
            let count = chunk.selected().len();
            let mut evaluated = Vec::with_capacity(self.exprs.len());
            for row in 0..count {
                check_cancel(exec.cancel)?;
                let physical = chunk.selected().get(row)? as usize;
                evaluated.clear();
                for expr in &self.exprs {
                    evaluated.push(expr.row_with_env(
                        &chunk,
                        physical,
                        &exec.eval_env,
                        exec.cancel,
                        &patterns,
                    )?);
                }
                gather.push_cells(&evaluated, exec.cancel, sink)?;
            }
            Ok(())
        })?;
        gather.flush(exec.cancel, sink)
    }
}

pub(super) struct LimitOp {
    pub(super) input: Box<PhysicalOp>,
    pub(super) limit: Option<usize>,
    pub(super) offset: usize,
}

impl LimitOp {
    fn execute(
        &self,
        exec: &ExecContext<'_, '_, '_>,
        sink: &mut dyn FnMut(DataChunk) -> Result<()>,
    ) -> Result<()> {
        if self.limit == Some(0) {
            return Ok(());
        }
        let local_stop = AtomicBool::new(false);
        let child_exec = exec.with_limit_stop(&local_stop);
        let mut seen = 0usize;
        let mut emitted = 0usize;
        let limit = self.limit.unwrap_or(usize::MAX);
        self.input.execute(&child_exec, &mut |mut chunk| {
            if is_limit_stopped(exec) || local_stop.load(AtomicOrdering::Relaxed) {
                local_stop.store(true, AtomicOrdering::Release);
                return Ok(());
            }
            let count = chunk.selected().len();
            if count == 0 {
                return Ok(());
            }
            let mut indices = Vec::new();
            for row in 0..count {
                check_cancel(exec.cancel)?;
                if seen < self.offset {
                    seen += 1;
                    continue;
                }
                if emitted >= limit {
                    local_stop.store(true, AtomicOrdering::Release);
                    if let Some(outer) = exec.limit_stop {
                        outer.store(true, AtomicOrdering::Release);
                    }
                    break;
                }
                indices.push(u32::try_from(row).map_err(|_| bad("selection too large"))?);
                emitted += 1;
                if emitted >= limit {
                    local_stop.store(true, AtomicOrdering::Release);
                    if let Some(outer) = exec.limit_stop {
                        outer.store(true, AtomicOrdering::Release);
                    }
                    break;
                }
            }
            if indices.is_empty() {
                return Ok(());
            }
            if indices.len() < count {
                let sel = SelectionVector::from_indices(exec.budget, &indices)?;
                chunk.select(sel)?;
            }
            sink(chunk)
        })
    }
}

#[cfg(test)]
std::thread_local! {
    pub(crate) static TEST_SPOOL_MATERIALIZATIONS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

enum SpoolStorage {
    Memory {
        bytes: Vec<u8>,
        _ticket: Reservation,
    },
    Spilled(HashPartitions),
}

pub(super) struct SpoolNode {
    pub(super) plan: PhysicalPlan,
    schema: Schema,
    state: Mutex<Option<Arc<SpoolStorage>>>,
}

impl SpoolNode {
    pub(super) fn new(plan: PhysicalPlan, schema: Schema) -> Self {
        Self {
            plan,
            schema,
            state: Mutex::new(None),
        }
    }

    fn materialize(&self, exec: &ExecContext<'_, '_, '_>) -> Result<SpoolStorage> {
        #[cfg(test)]
        TEST_SPOOL_MATERIALIZATIONS.set(TEST_SPOOL_MATERIALIZATIONS.get() + 1);
        let cols = self.schema.fields.len();
        let threshold = agg_spill_threshold();
        let mut mem: Vec<u8> = Vec::new();
        let mut ticket = exec.budget.reserve(0)?;
        let mut spilled: Option<HashPartitions> = None;
        let mut rec = Vec::new();
        let runtime_filters = RuntimeFilterTable::new();
        let build_exec = ExecContext {
            runtime_filters: &runtime_filters,
            ..exec.without_limit_stop()
        };

        self.plan.execute_bound(&build_exec, &mut |chunk| {
            let count = chunk.selected().len();
            for row in 0..count {
                check_cancel(exec.cancel)?;
                rec.clear();
                spill::encode_chunk_row_cells(&chunk, row, cols, &mut rec)?;
                if let Some(parts) = &mut spilled {
                    parts.write_record(0, &rec)?;
                    continue;
                }
                let need = mem.len().saturating_add(4).saturating_add(rec.len());
                let allocation = need.max(mem.capacity().saturating_mul(2));
                let growth_unavailable =
                    need > mem.capacity() && ticket.resize(allocation).is_err();
                if need >= threshold
                    || exec.budget.available() < AGG_HEADROOM_BYTES
                    || growth_unavailable
                {
                    let mut parts = HashPartitions::new("mors-exec-spool", 1)?;
                    let mut pos = 0usize;
                    while pos < mem.len() {
                        let rlen =
                            u32::from_le_bytes(mem[pos..pos + 4].try_into().unwrap()) as usize;
                        pos += 4;
                        parts.write_record(0, &mem[pos..pos + rlen])?;
                        pos += rlen;
                    }
                    mem = Vec::new();
                    ticket.resize(0)?;
                    parts.write_record(0, &rec)?;
                    spilled = Some(parts);
                } else {
                    let rlen = u32::try_from(rec.len())
                        .map_err(|_| Error::resource("spool record exceeds 4 GiB"))?;
                    if need > mem.capacity() {
                        mem.try_reserve_exact(allocation - mem.len())
                            .map_err(|_| Error::resource("spool allocation failed"))?;
                    }
                    mem.extend_from_slice(&rlen.to_le_bytes());
                    mem.extend_from_slice(&rec);
                }
            }
            Ok(())
        })?;

        if let Some(mut parts) = spilled {
            parts.finish_writers()?;
            #[cfg(test)]
            crate::sort::TEST_SORT_SPILLED.with(|cell| cell.set(true));
            exec.stats
                .spill_partitions
                .fetch_add(parts.non_empty_partitions() as u64, AtomicOrdering::Relaxed);
            exec.stats
                .spill_bytes
                .fetch_add(parts.total_bytes() as u64, AtomicOrdering::Relaxed);
            Ok(SpoolStorage::Spilled(parts))
        } else {
            ticket.resize(mem.capacity())?;
            Ok(SpoolStorage::Memory {
                bytes: mem,
                _ticket: ticket,
            })
        }
    }

    fn execute(
        &self,
        exec: &ExecContext<'_, '_, '_>,
        sink: &mut dyn FnMut(DataChunk) -> Result<()>,
    ) -> Result<()> {
        if is_limit_stopped(exec) {
            return Ok(());
        }
        let storage = {
            let mut guard = self.state.lock().unwrap();
            if guard.is_none() {
                *guard = Some(Arc::new(self.materialize(exec)?));
            }
            guard.as_ref().expect("materialized spool").clone()
        };
        let cols = self.schema.fields.len();
        let make_batch = || -> Result<(DataBatch, Reservation)> {
            let bytes = DataBatch::scan_allocation_bound(&self.schema, cols, CHUNK_ROWS, 0)?;
            Ok((
                DataBatch::new_empty(&self.schema, None)?,
                exec.budget.reserve(bytes)?,
            ))
        };
        let mut holder = None;
        let mut payload = 0usize;
        let mut push_rec = |rec: &[u8]| -> Result<bool> {
            check_cancel(exec.cancel)?;
            if is_limit_stopped(exec) {
                return Ok(false);
            }
            if holder.is_none() {
                holder = Some(make_batch()?);
            }
            payload = payload.saturating_add(rec.len());
            let (batch, ticket) = holder.as_mut().unwrap();
            ticket.resize(DataBatch::scan_allocation_bound(
                &self.schema,
                cols,
                CHUNK_ROWS,
                payload,
            )?)?;
            let mut cur = spill::Cursor::new(rec);
            cur.push_to_batch(batch, cols)?;
            if batch.rows() == CHUNK_ROWS || payload >= 1_048_576 {
                let (batch, ticket) = holder.take().unwrap();
                sink(DataChunk::from_batch(batch, ticket)?)?;
                payload = 0;
            }
            Ok(!is_limit_stopped(exec))
        };

        match storage.as_ref() {
            SpoolStorage::Memory { bytes: mem, .. } => {
                let mut pos = 0usize;
                while pos < mem.len() {
                    let rlen = u32::from_le_bytes(mem[pos..pos + 4].try_into().unwrap()) as usize;
                    pos += 4;
                    let rec = &mem[pos..pos + rlen];
                    pos += rlen;
                    if !push_rec(rec)? {
                        break;
                    }
                }
            }
            SpoolStorage::Spilled(parts) => {
                if let Some(mut reader) = parts.open_finished_partition(0)? {
                    let mut rec = Vec::new();
                    while read_record(&mut reader, &mut rec)? {
                        if !push_rec(&rec)? {
                            break;
                        }
                    }
                }
            }
        }
        if let Some((b, t)) = holder.take()
            && b.rows() > 0
            && !is_limit_stopped(exec)
        {
            sink(DataChunk::from_batch(b, t)?)?;
        }
        Ok(())
    }
}

#[derive(Clone, Copy)]
pub(super) enum JoinOutputSlot {
    Probe(usize),
    Build(usize),
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum JoinType {
    Inner,
    Left,
    Right,
    Full,
    Semi,
    Anti,
}

impl JoinType {
    pub(super) fn emits_unmatched(self) -> bool {
        matches!(self, Self::Left | Self::Full | Self::Anti)
    }

    pub(super) fn emits_unmatched_build(self) -> bool {
        matches!(self, Self::Right | Self::Full)
    }

    pub(super) fn drops_empty_build(self) -> bool {
        matches!(self, Self::Inner | Self::Semi | Self::Right)
    }

    pub(super) fn is_semi_or_anti(self) -> bool {
        matches!(self, Self::Semi | Self::Anti)
    }
}

pub(super) struct HashJoinOp {
    pub(super) join_type: JoinType,
    pub(super) build: Box<PhysicalOp>,
    pub(super) probe: Box<PhysicalOp>,
    pub(super) layout: KeyLayout,
    pub(super) build_projected: Vec<SlotId>,
    pub(super) probe_schema: Schema,
    pub(super) output_sources: Vec<JoinOutputSlot>,
    pub(super) output_schema: Schema,
    pub(super) residual: Option<BoundPredicate>,
    pub(super) residual_sources: Vec<JoinOutputSlot>,
    pub(super) residual_schema: Option<Schema>,
    pub(super) runtime_targets: Vec<Option<RuntimeTarget>>,
    pub(super) probe_runtime_targets: Vec<Option<RuntimeTarget>>,
}

#[inline]
fn partition_hash(bytes: &[u8], seed: u64) -> usize {
    let mut h = seed ^ 0x9e37_79b9_7f4a_7c15;
    let mut chunks = bytes.chunks_exact(8);
    for chunk in &mut chunks {
        let v = u64::from_le_bytes(chunk.try_into().unwrap());
        h ^= v.wrapping_mul(0xbf58_476d_1ce4_e5b9);
        h = h.rotate_left(27).wrapping_mul(0x94d0_49bb_1331_11eb);
    }
    let rem = chunks.remainder();
    if !rem.is_empty() {
        let mut tail = [0u8; 8];
        tail[..rem.len()].copy_from_slice(rem);
        let v = u64::from_le_bytes(tail);
        h ^= v.wrapping_mul(0xbf58_476d_1ce4_e5b9);
        h = h.rotate_left(27).wrapping_mul(0x94d0_49bb_1331_11eb);
    }
    (h as usize) % PARTITIONS
}

fn encode_join_partition_record(keys: &[u8], payload: &[u8], out: &mut Vec<u8>) -> Result<()> {
    out.clear();
    let klen = u32::try_from(keys.len()).map_err(|_| Error::resource("join key overflow"))?;
    let plen =
        u32::try_from(payload.len()).map_err(|_| Error::resource("join payload overflow"))?;
    out.extend_from_slice(&klen.to_le_bytes());
    out.extend_from_slice(keys);
    out.extend_from_slice(&plen.to_le_bytes());
    out.extend_from_slice(payload);
    Ok(())
}

impl HashJoinOp {
    fn publish_targets(
        targets: &[Option<RuntimeTarget>],
        builders: Vec<RuntimeFilterBuilder>,
        rf_table: &RuntimeFilterTable,
        stats: &ExecutionStats,
    ) {
        #[cfg(test)]
        if crate::exec_guard::runtime_filter_disabled() {
            return;
        }
        for (target, builder) in targets.iter().zip(builders) {
            if let Some(target) = target {
                stats.runtime_filters.fetch_add(1, AtomicOrdering::Relaxed);
                rf_table.publish(
                    target.scan_id,
                    target.column,
                    target.kind.clone(),
                    builder.finish(),
                );
            }
        }
    }

    fn collect_rf_from_chunk(
        &self,
        chunk: &DataChunk,
        build: bool,
        targets: &[Option<RuntimeTarget>],
        builders: &mut [RuntimeFilterBuilder],
        cancel: &AtomicBool,
    ) -> Result<()> {
        let n = self.layout.key_count().min(8);
        for row in 0..chunk.selected().len() {
            check_cancel(cancel)?;
            let mut all_valid = true;
            let mut vals = [None; 8];
            for (i, slot) in vals.iter_mut().enumerate().take(n) {
                if !self.layout.is_int_part(i) {
                    continue;
                }
                let val = if build {
                    self.layout.build_key_value(chunk, row, i)?
                } else {
                    self.layout.probe_key_value(chunk, row, i)?
                };
                let Some(v) = val else {
                    all_valid = false;
                    break;
                };
                *slot = Some(v);
            }
            if all_valid {
                for (i, v) in vals.iter().enumerate().take(n) {
                    if let Some(v) = v
                        && let Some(builder) = builders.get_mut(i)
                        && targets.get(i).is_some_and(Option::is_some)
                    {
                        builder.insert(*v);
                    }
                }
            }
        }
        Ok(())
    }

    fn emit_unmatched_build_match(
        &self,
        matched: &super::join::MatchRef<'_>,
        cancel: &AtomicBool,
        gather: &mut ChunkGather<'_>,
        sink: &mut dyn FnMut(DataChunk) -> Result<()>,
    ) -> Result<()> {
        gather.push_row_with(cancel, sink, |batch, payload| {
            for (col, source) in self.output_sources.iter().enumerate() {
                match *source {
                    JoinOutputSlot::Probe(_) => {
                        batch.push_projected_fixed(col, BatchValue::Null)?
                    }
                    JoinOutputSlot::Build(bcol) => {
                        matched.push_to_batch(bcol, batch, col, payload)?;
                    }
                }
            }
            Ok(())
        })
    }

    fn emit_unmatched_build_chunk_row(
        &self,
        build_chunk: &DataChunk,
        row: usize,
        cancel: &AtomicBool,
        gather: &mut ChunkGather<'_>,
        sink: &mut dyn FnMut(DataChunk) -> Result<()>,
    ) -> Result<()> {
        gather.push_row_with(cancel, sink, |batch, payload| {
            for (col, source) in self.output_sources.iter().enumerate() {
                let value = match *source {
                    JoinOutputSlot::Probe(_) => BatchValue::Null,
                    JoinOutputSlot::Build(idx) => {
                        build_chunk.value(self.build_projected[idx], row)?
                    }
                };
                if let BatchValue::Text(s)
                | BatchValue::Date(s)
                | BatchValue::DecimalText(s)
                | BatchValue::DateTime(s)
                | BatchValue::Timestamp(s) = value
                {
                    *payload = payload.saturating_add(s.len());
                }
                batch.push_projected_fixed(col, value)?;
            }
            Ok(())
        })
    }

    fn emit_unmatched_build_partition(
        &self,
        mut build_reader: std::io::BufReader<std::fs::File>,
        exec: &ExecContext<'_, '_, '_>,
        unmatched_gather: &mut ChunkGather<'_>,
        sink: &mut dyn FnMut(DataChunk) -> Result<()>,
    ) -> Result<()> {
        let mut rec = Vec::new();
        while read_record(&mut build_reader, &mut rec)? {
            check_cancel(exec.cancel)?;
            if rec.len() < 8 {
                return Err(bad("corrupt join spill record"));
            }
            let klen = u32::from_le_bytes(rec[..4].try_into().unwrap()) as usize;
            let key_end = 4 + klen;
            if rec.len() < key_end + 4 {
                return Err(bad("corrupt join spill record"));
            }
            let plen = u32::from_le_bytes(rec[key_end..key_end + 4].try_into().unwrap()) as usize;
            let payload_end = key_end + 4 + plen;
            let payload = &rec[key_end + 4..payload_end];
            let m = super::join::MatchRef::from_raw_payload(payload);
            self.emit_unmatched_build_match(&m, exec.cancel, unmatched_gather, sink)?;
        }
        Ok(())
    }

    fn emit_unmatched_row(
        &self,
        probe_chunk: &DataChunk,
        row: usize,
        cancel: &AtomicBool,
        gather: &mut ChunkGather<'_>,
        sink: &mut dyn FnMut(DataChunk) -> Result<()>,
    ) -> Result<()> {
        gather.push_row_with(cancel, sink, |batch, payload| {
            for (col, source) in self.output_sources.iter().enumerate() {
                let value = match *source {
                    JoinOutputSlot::Probe(slot) => probe_chunk.value(SlotId(slot as u16), row)?,
                    JoinOutputSlot::Build(_) => BatchValue::Null,
                };
                if let BatchValue::Text(s) | BatchValue::Date(s) | BatchValue::DecimalText(s) =
                    value
                {
                    *payload = payload.saturating_add(s.len());
                }
                batch.push_projected_fixed(col, value)?;
            }
            Ok(())
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn partition_probe_chunk(
        &self,
        probe_chunk: &DataChunk,
        key_helper: &CompactHashTable<'_>,
        key_buf: &mut Vec<u8>,
        rec_buf: &mut Vec<u8>,
        seed: u64,
        build_parts: Option<&HashPartitions>,
        exec: &ExecContext<'_, '_, '_>,
        probe_parts: &mut HashPartitions,
        unmatched_gather: &mut ChunkGather<'_>,
        sink: &mut dyn FnMut(DataChunk) -> Result<()>,
    ) -> Result<usize> {
        let count = probe_chunk.selected().len();
        let cols = self.probe_schema.fields.len();
        let mut spilled = 0usize;
        for row in 0..count {
            check_cancel(exec.cancel)?;
            if !key_helper.encode_probe_keys(probe_chunk, row, key_buf)? {
                if self.join_type.emits_unmatched() {
                    self.emit_unmatched_row(probe_chunk, row, exec.cancel, unmatched_gather, sink)?;
                }
                continue;
            }
            let p = partition_hash(key_buf, seed);
            if build_parts.is_some_and(|bp| bp.partition_rows(p) == 0) {
                if self.join_type.emits_unmatched() {
                    self.emit_unmatched_row(probe_chunk, row, exec.cancel, unmatched_gather, sink)?;
                }
                continue;
            }
            rec_buf.clear();
            spill::encode_chunk_row_cells(probe_chunk, row, cols, rec_buf)?;
            probe_parts.write_record(p, rec_buf)?;
            spilled += 1;
        }
        Ok(spilled)
    }

    fn emit_unmatched_partition(
        &self,
        mut probe_reader: std::io::BufReader<std::fs::File>,
        exec: &ExecContext<'_, '_, '_>,
        unmatched_gather: &mut ChunkGather<'_>,
        sink: &mut dyn FnMut(DataChunk) -> Result<()>,
    ) -> Result<()> {
        let cols = self.probe_schema.fields.len();
        let mut rec = Vec::new();
        let mut batch_holder = Some((
            DataBatch::new_empty(&self.probe_schema, None)?,
            exec.budget.reserve(DataBatch::scan_allocation_bound(
                &self.probe_schema,
                cols,
                CHUNK_ROWS,
                0,
            )?)?,
        ));
        while read_record(&mut probe_reader, &mut rec)? {
            check_cancel(exec.cancel)?;
            if batch_holder.is_none() {
                let ticket = exec.budget.reserve(DataBatch::scan_allocation_bound(
                    &self.probe_schema,
                    cols,
                    CHUNK_ROWS,
                    0,
                )?)?;
                batch_holder = Some((DataBatch::new_empty(&self.probe_schema, None)?, ticket));
            }
            let (batch, _) = batch_holder.as_mut().unwrap();
            let mut cur = spill::Cursor::new(&rec);
            cur.push_to_batch(batch, cols)?;
            if batch.rows() == CHUNK_ROWS {
                let (b, t) = batch_holder.take().unwrap();
                let chunk = DataChunk::from_batch(b, t)?;
                for row in 0..chunk.selected().len() {
                    check_cancel(exec.cancel)?;
                    self.emit_unmatched_row(&chunk, row, exec.cancel, unmatched_gather, sink)?;
                }
            }
        }
        if let Some((b, t)) = batch_holder.take()
            && b.rows() > 0
        {
            let chunk = DataChunk::from_batch(b, t)?;
            for row in 0..chunk.selected().len() {
                check_cancel(exec.cancel)?;
                self.emit_unmatched_row(&chunk, row, exec.cancel, unmatched_gather, sink)?;
            }
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn probe_chunk_into(
        &self,
        table: &CompactHashTable<'_>,
        probe_chunk: &DataChunk,
        mut build_matched: Option<&mut [bool]>,
        exec: &ExecContext<'_, '_, '_>,
        gather: &mut ChunkGather<'_>,
        scratch: &mut ExprScratch,
        unmatched_gather: &mut ChunkGather<'_>,
        sink: &mut dyn FnMut(DataChunk) -> Result<()>,
    ) -> Result<()> {
        if self.join_type.is_semi_or_anti() && self.residual.is_none() {
            let mut key_buf = Vec::new();
            let want = self.join_type == JoinType::Semi;
            for row in 0..probe_chunk.selected().len() {
                check_cancel(exec.cancel)?;
                if table.contains_probe_row(probe_chunk, row, &mut key_buf, exec.cancel)? == want {
                    self.emit_unmatched_row(probe_chunk, row, exec.cancel, gather, sink)?;
                }
            }
            return Ok(());
        }

        if (matches!(
            self.join_type,
            JoinType::Left | JoinType::Right | JoinType::Full
        ) || self.join_type.is_semi_or_anti())
            && let Some(residual) = self.residual.as_ref()
        {
            let probe_count = probe_chunk.selected().len();
            let mut matched_flags = vec![false; probe_count];
            let match_schema = self.residual_schema.as_ref().unwrap_or(&self.output_schema);
            let match_sources = if self.residual_schema.is_some() {
                &self.residual_sources
            } else {
                &self.output_sources
            };
            let mut match_gather = ChunkGather::new(match_schema.clone(), exec.budget);
            let mut match_pairs: Vec<(usize, usize)> = Vec::with_capacity(CHUNK_ROWS);
            let emit_matched_pairs = matches!(
                self.join_type,
                JoinType::Left | JoinType::Right | JoinType::Full
            );
            let mut flush_matches = |chunk: DataChunk,
                                     pairs: &mut Vec<(usize, usize)>,
                                     build_matched: &mut Option<&mut [bool]>|
             -> Result<()> {
                let selected =
                    residual.select_with_env(&chunk, scratch, &exec.eval_env, exec.cancel)?;
                for idx in 0..selected.len() {
                    let sel_row = selected.get(idx)? as usize;
                    let (p_row, b_row) = pairs[sel_row];
                    matched_flags[p_row] = true;
                    if let Some(bm) = build_matched.as_deref_mut() {
                        bm[b_row] = true;
                    }
                }
                pairs.clear();
                if !emit_matched_pairs || selected.len() == 0 {
                    return Ok(());
                }
                let mut filtered = chunk;
                filtered.select(selected)?;
                sink(filtered)
            };

            let mut probe = Probe {
                table,
                input: probe_chunk,
                state: ProbeState::Ready,
            };
            probe.run(exec.cancel, &mut |matched| {
                let row = matched.probe_row;
                match_pairs.push((row, matched.build_row));
                match_gather.push_row_with(
                    exec.cancel,
                    &mut |chunk| flush_matches(chunk, &mut match_pairs, &mut build_matched),
                    |batch, payload| {
                        for (col_idx, source) in match_sources.iter().enumerate() {
                            match *source {
                                JoinOutputSlot::Probe(slot) => {
                                    let value = probe_chunk.value(SlotId(slot as u16), row)?;
                                    if let BatchValue::Text(s)
                                    | BatchValue::Date(s)
                                    | BatchValue::DecimalText(s)
                                    | BatchValue::DateTime(s)
                                    | BatchValue::Timestamp(s) = value
                                    {
                                        *payload = payload.saturating_add(s.len());
                                    }
                                    batch.push_projected_fixed(col_idx, value)?;
                                }
                                JoinOutputSlot::Build(col) => {
                                    matched.push_to_batch(col, batch, col_idx, payload)?;
                                }
                            }
                        }
                        Ok(())
                    },
                )?;
                Ok(Flow::Continue)
            })?;
            match_gather.flush(exec.cancel, &mut |chunk| {
                flush_matches(chunk, &mut match_pairs, &mut build_matched)
            })?;
            if self.join_type.emits_unmatched() || self.join_type == JoinType::Semi {
                let want_matched = self.join_type == JoinType::Semi;
                for (row, &matched) in matched_flags.iter().enumerate() {
                    if matched == want_matched {
                        self.emit_unmatched_row(
                            probe_chunk,
                            row,
                            exec.cancel,
                            unmatched_gather,
                            sink,
                        )?;
                    }
                }
            }
            return Ok(());
        }

        let mut probe = Probe {
            table,
            input: probe_chunk,
            state: ProbeState::Ready,
        };
        if matches!(self.join_type, JoinType::Left | JoinType::Full) {
            probe.run_left(exec.cancel, &mut |row, opt_match| {
                if let (Some(bm), Some(matched)) = (build_matched.as_deref_mut(), &opt_match) {
                    bm[matched.build_row] = true;
                }
                gather.push_row_with(exec.cancel, sink, |batch, payload| {
                    for (col_idx, source) in self.output_sources.iter().enumerate() {
                        match (*source, &opt_match) {
                            (JoinOutputSlot::Probe(slot), _) => {
                                let value = probe_chunk.value(SlotId(slot as u16), row)?;
                                if let BatchValue::Text(s)
                                | BatchValue::Date(s)
                                | BatchValue::DecimalText(s)
                                | BatchValue::DateTime(s)
                                | BatchValue::Timestamp(s) = value
                                {
                                    *payload = payload.saturating_add(s.len());
                                }
                                batch.push_projected_fixed(col_idx, value)?;
                            }
                            (JoinOutputSlot::Build(col), Some(matched)) => {
                                matched.push_to_batch(col, batch, col_idx, payload)?;
                            }
                            (JoinOutputSlot::Build(_), None) => {
                                batch.push_projected_fixed(col_idx, BatchValue::Null)?;
                            }
                        }
                    }
                    Ok(())
                })?;
                Ok(Flow::Continue)
            })?;
        } else {
            probe.run(exec.cancel, &mut |matched| {
                if let Some(bm) = build_matched.as_deref_mut() {
                    bm[matched.build_row] = true;
                }
                let row = matched.probe_row;
                gather.push_row_with(
                    exec.cancel,
                    &mut |chunk| {
                        filter_join_chunk(self.residual.as_ref(), chunk, scratch, exec, sink)
                    },
                    |batch, payload| {
                        for (col_idx, source) in self.output_sources.iter().enumerate() {
                            match *source {
                                JoinOutputSlot::Probe(slot) => {
                                    let value = probe_chunk.value(SlotId(slot as u16), row)?;
                                    if let BatchValue::Text(s)
                                    | BatchValue::Date(s)
                                    | BatchValue::DecimalText(s)
                                    | BatchValue::DateTime(s)
                                    | BatchValue::Timestamp(s) = value
                                    {
                                        *payload = payload.saturating_add(s.len());
                                    }
                                    batch.push_projected_fixed(col_idx, value)?;
                                }
                                JoinOutputSlot::Build(col) => {
                                    matched.push_to_batch(col, batch, col_idx, payload)?;
                                }
                            }
                        }
                        Ok(())
                    },
                )?;
                Ok(Flow::Continue)
            })?;
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn finish_join_with_probe(
        &self,
        table: Option<CompactHashTable<'_>>,
        build_spiller: Option<HashPartitions>,
        build_rows: usize,
        buffered_probe: Vec<DataChunk>,
        probe_spiller: Option<HashPartitions>,
        seed: u64,
        exec: &ExecContext<'_, '_, '_>,
        sink: &mut dyn FnMut(DataChunk) -> Result<()>,
    ) -> Result<()> {
        let mut scratch = ExprScratch::new(exec.budget)
            .with_division_by_zero(exec.eval_env.division_by_zero_is_error);
        let mut gather = ChunkGather::new(self.output_schema.clone(), exec.budget);
        let mut unmatched_gather = ChunkGather::new(self.output_schema.clone(), exec.budget);

        if build_rows == 0 && self.join_type.drops_empty_build() {
            return Ok(());
        }
        if build_rows == 0 && self.join_type.emits_unmatched() {
            for probe_chunk in buffered_probe {
                for row in 0..probe_chunk.selected().len() {
                    check_cancel(exec.cancel)?;
                    self.emit_unmatched_row(
                        &probe_chunk,
                        row,
                        exec.cancel,
                        &mut unmatched_gather,
                        sink,
                    )?;
                }
            }
            if let Some(mut pp) = probe_spiller {
                pp.finish_writers()?;
                for p in 0..PARTITIONS {
                    if pp.partition_rows(p) > 0 {
                        let reader = pp.open_partition(p)?.unwrap();
                        self.emit_unmatched_partition(reader, exec, &mut unmatched_gather, sink)?;
                    }
                    pp.remove_partition(p);
                }
            }
            return unmatched_gather.flush(exec.cancel, sink);
        }

        if probe_spiller.is_none()
            && let Some(mut table) = table
        {
            table.finish()?;
            let mut build_matched = if self.join_type.emits_unmatched_build() {
                vec![false; table.rows()]
            } else {
                Vec::new()
            };
            let bm_opt = if self.join_type.emits_unmatched_build() {
                Some(build_matched.as_mut_slice())
            } else {
                None
            };
            let mut bm_opt = bm_opt;
            for probe_chunk in buffered_probe {
                if is_limit_stopped(exec) {
                    break;
                }
                self.probe_chunk_into(
                    &table,
                    &probe_chunk,
                    bm_opt.as_deref_mut(),
                    exec,
                    &mut gather,
                    &mut scratch,
                    &mut unmatched_gather,
                    sink,
                )?;
            }
            gather.flush(exec.cancel, &mut |chunk| {
                if self.join_type == JoinType::Inner {
                    filter_join_chunk(self.residual.as_ref(), chunk, &mut scratch, exec, sink)
                } else {
                    sink(chunk)
                }
            })?;
            if self.join_type.emits_unmatched_build() {
                table.for_each_unmatched_build(&build_matched, exec.cancel, |m| {
                    self.emit_unmatched_build_match(&m, exec.cancel, &mut unmatched_gather, sink)
                })?;
            }
            drop(table);
            return unmatched_gather.flush(exec.cancel, sink);
        }

        let mut build_parts = if let Some(spiller) = build_spiller {
            spiller
        } else {
            let tbl = table.unwrap();
            let mut parts = HashPartitions::new("mors-exec-join-b", PARTITIONS)?;
            let mut rec_buf = Vec::new();
            tbl.for_each_raw_row(exec.cancel, |keys, payload| {
                encode_join_partition_record(keys, payload, &mut rec_buf)?;
                parts.write_record(partition_hash(keys, seed), &rec_buf)
            })?;
            parts
        };
        build_parts.finish_writers()?;

        let mut probe_parts = if let Some(pp) = probe_spiller {
            pp
        } else {
            let mut parts = HashPartitions::new("mors-exec-join-p", PARTITIONS)?;
            let key_helper = CompactHashTable::new(
                &self.layout,
                &self.build_projected,
                exec.budget,
                ahash::RandomState::new(),
            )?;
            let mut key_buf = Vec::new();
            let mut rec_buf = Vec::new();
            for probe_chunk in buffered_probe {
                if probe_chunk.selected().len() == 0 {
                    continue;
                }
                self.partition_probe_chunk(
                    &probe_chunk,
                    &key_helper,
                    &mut key_buf,
                    &mut rec_buf,
                    seed,
                    Some(&build_parts),
                    exec,
                    &mut parts,
                    &mut unmatched_gather,
                    sink,
                )?;
            }
            parts
        };
        probe_parts.finish_writers()?;

        exec.stats.spill_partitions.fetch_add(
            (build_parts.non_empty_partitions() + probe_parts.non_empty_partitions()) as u64,
            AtomicOrdering::Relaxed,
        );
        exec.stats.spill_bytes.fetch_add(
            (build_parts.total_bytes() + probe_parts.total_bytes()) as u64,
            AtomicOrdering::Relaxed,
        );

        for p in 0..PARTITIONS {
            check_cancel(exec.cancel)?;
            if build_parts.partition_rows(p) > 0 && probe_parts.partition_rows(p) > 0 {
                let build_reader = build_parts.open_partition(p)?.unwrap();
                let probe_reader = probe_parts.open_partition(p)?.unwrap();
                self.execute_spilled_partition(
                    build_reader,
                    probe_reader,
                    &self.probe_schema,
                    0,
                    seed.wrapping_add(1),
                    exec,
                    &mut gather,
                    &mut scratch,
                    &mut unmatched_gather,
                    sink,
                )?;
            } else if probe_parts.partition_rows(p) > 0 && self.join_type.emits_unmatched() {
                let probe_reader = probe_parts.open_partition(p)?.unwrap();
                self.emit_unmatched_partition(probe_reader, exec, &mut unmatched_gather, sink)?;
            } else if build_parts.partition_rows(p) > 0 && self.join_type.emits_unmatched_build() {
                let build_reader = build_parts.open_partition(p)?.unwrap();
                self.emit_unmatched_build_partition(
                    build_reader,
                    exec,
                    &mut unmatched_gather,
                    sink,
                )?;
            }
            build_parts.remove_partition(p);
            probe_parts.remove_partition(p);
        }
        gather.flush(exec.cancel, &mut |chunk| {
            if self.join_type == JoinType::Inner {
                filter_join_chunk(self.residual.as_ref(), chunk, &mut scratch, exec, sink)
            } else {
                sink(chunk)
            }
        })?;
        unmatched_gather.flush(exec.cancel, sink)
    }

    #[allow(clippy::too_many_arguments)]
    fn ingest_build_chunk(
        &self,
        chunk: &DataChunk,
        dedup_build: bool,
        probe_spiller: Option<&HashPartitions>,
        table: &mut Option<CompactHashTable<'_>>,
        build_spiller: &mut Option<HashPartitions>,
        build_rows: &mut usize,
        key_buf: &mut Vec<u8>,
        payload_buf: &mut Vec<u8>,
        rec_buf: &mut Vec<u8>,
        threshold: usize,
        seed: u64,
        exec: &ExecContext<'_, '_, '_>,
        unmatched_gather: &mut ChunkGather<'_>,
        sink: &mut dyn FnMut(DataChunk) -> Result<()>,
    ) -> Result<()> {
        let count = chunk.selected().len();
        if let Some(spiller) = build_spiller {
            let helper = CompactHashTable::new(
                &self.layout,
                &self.build_projected,
                exec.budget,
                ahash::RandomState::new(),
            )?;
            for row in 0..count {
                check_cancel(exec.cancel)?;
                if helper.encode_chunk_row(chunk, row, key_buf, payload_buf)? {
                    let p = partition_hash(key_buf, seed);
                    if probe_spiller.is_some_and(|pp| pp.partition_rows(p) == 0) {
                        if self.join_type.emits_unmatched_build() {
                            self.emit_unmatched_build_chunk_row(
                                chunk,
                                row,
                                exec.cancel,
                                unmatched_gather,
                                sink,
                            )?;
                        }
                        continue;
                    }
                    encode_join_partition_record(key_buf, payload_buf, rec_buf)?;
                    spiller.write_record(p, rec_buf)?;
                    *build_rows += 1;
                } else if self.join_type.emits_unmatched_build() {
                    self.emit_unmatched_build_chunk_row(
                        chunk,
                        row,
                        exec.cancel,
                        unmatched_gather,
                        sink,
                    )?;
                }
            }
            return Ok(());
        }

        let tbl = table.as_mut().unwrap();
        let needs_spill = join_needs_spill(tbl, threshold, exec.budget);
        if !needs_spill {
            let before_rows = tbl.rows();
            if self.join_type.emits_unmatched_build() {
                for row in 0..count {
                    check_cancel(exec.cancel)?;
                    if !tbl.encode_chunk_row(chunk, row, key_buf, payload_buf)? {
                        self.emit_unmatched_build_chunk_row(
                            chunk,
                            row,
                            exec.cancel,
                            unmatched_gather,
                            sink,
                        )?;
                    }
                }
            }
            if dedup_build {
                tbl.build_dedup(chunk, exec.cancel)?;
            } else {
                tbl.build(chunk, exec.cancel)?;
            }
            *build_rows += tbl.rows() - before_rows;
            if join_needs_spill(tbl, threshold, exec.budget) {
                let mut parts = HashPartitions::new("mors-exec-join-b", PARTITIONS)?;
                tbl.for_each_raw_row(exec.cancel, |keys, payload| {
                    encode_join_partition_record(keys, payload, rec_buf)?;
                    parts.write_record(partition_hash(keys, seed), rec_buf)
                })?;
                table.take();
                *build_spiller = Some(parts);
            }
            return Ok(());
        }

        let mut parts = HashPartitions::new("mors-exec-join-b", PARTITIONS)?;
        tbl.for_each_raw_row(exec.cancel, |keys, payload| {
            encode_join_partition_record(keys, payload, rec_buf)?;
            parts.write_record(partition_hash(keys, seed), rec_buf)
        })?;
        let helper = CompactHashTable::new(
            &self.layout,
            &self.build_projected,
            exec.budget,
            ahash::RandomState::new(),
        )?;
        for row in 0..count {
            check_cancel(exec.cancel)?;
            if helper.encode_chunk_row(chunk, row, key_buf, payload_buf)? {
                let p = partition_hash(key_buf, seed);
                if probe_spiller.is_some_and(|pp| pp.partition_rows(p) == 0) {
                    if self.join_type.emits_unmatched_build() {
                        self.emit_unmatched_build_chunk_row(
                            chunk,
                            row,
                            exec.cancel,
                            unmatched_gather,
                            sink,
                        )?;
                    }
                    continue;
                }
                encode_join_partition_record(key_buf, payload_buf, rec_buf)?;
                parts.write_record(p, rec_buf)?;
                *build_rows += 1;
            } else if self.join_type.emits_unmatched_build() {
                self.emit_unmatched_build_chunk_row(
                    chunk,
                    row,
                    exec.cancel,
                    unmatched_gather,
                    sink,
                )?;
            }
        }
        table.take();
        *build_spiller = Some(parts);
        Ok(())
    }

    fn execute(
        &self,
        exec: &ExecContext<'_, '_, '_>,
        sink: &mut dyn FnMut(DataChunk) -> Result<()>,
    ) -> Result<()> {
        let hash = ahash::RandomState::new();
        let mut table = Some(CompactHashTable::new(
            &self.layout,
            &self.build_projected,
            exec.budget,
            hash,
        )?);
        let mut build_spiller: Option<HashPartitions> = None;
        let dedup_build = self.join_type.is_semi_or_anti() && self.residual.is_none();
        let collect_rf = self.join_type == JoinType::Inner && !self.runtime_targets.is_empty();
        let mut rf_builders: Vec<RuntimeFilterBuilder> = if collect_rf {
            self.runtime_targets
                .iter()
                .map(|_| RuntimeFilterBuilder::new())
                .collect()
        } else {
            Vec::new()
        };
        let mut key_buf = Vec::new();
        let mut payload_buf = Vec::new();
        let mut rec_buf = Vec::new();
        let threshold = join_spill_threshold();
        let seed = 0x517c_c1b7_2722_0a95u64;

        let collect_probe_rf = self.probe_runtime_targets.iter().any(Option::is_some);
        if collect_probe_rf {
            let mut probe_rf_builders: Vec<RuntimeFilterBuilder> = self
                .probe_runtime_targets
                .iter()
                .map(|_| RuntimeFilterBuilder::new())
                .collect();
            let mut buffered_probe: Vec<DataChunk> = Vec::new();
            let mut probe_bytes = 0usize;
            let mut buffered_rows = 0usize;
            let mut spilled_probe_rows = 0usize;
            let mut probe_spiller: Option<HashPartitions> = None;
            let key_helper = CompactHashTable::new(
                &self.layout,
                &self.build_projected,
                exec.budget,
                ahash::RandomState::new(),
            )?;
            let mut pre_unmatched = ChunkGather::new(self.output_schema.clone(), exec.budget);
            let probe_exec = exec.without_limit_stop();
            self.probe.execute(&probe_exec, &mut |probe_chunk| {
                let count = probe_chunk.selected().len();
                if count == 0 {
                    return Ok(());
                }
                self.collect_rf_from_chunk(
                    &probe_chunk,
                    false,
                    &self.probe_runtime_targets,
                    &mut probe_rf_builders,
                    exec.cancel,
                )?;
                if let Some(spiller) = &mut probe_spiller {
                    spilled_probe_rows += self.partition_probe_chunk(
                        &probe_chunk,
                        &key_helper,
                        &mut key_buf,
                        &mut rec_buf,
                        seed,
                        None,
                        exec,
                        spiller,
                        &mut pre_unmatched,
                        sink,
                    )?;
                    return Ok(());
                }
                probe_bytes += count * self.probe_schema.fields.len().max(1) * 32;
                buffered_rows += count;
                buffered_probe.push(probe_chunk);
                if probe_bytes > threshold {
                    let mut parts = HashPartitions::new("mors-exec-join-p", PARTITIONS)?;
                    for chunk in buffered_probe.drain(..) {
                        spilled_probe_rows += self.partition_probe_chunk(
                            &chunk,
                            &key_helper,
                            &mut key_buf,
                            &mut rec_buf,
                            seed,
                            None,
                            exec,
                            &mut parts,
                            &mut pre_unmatched,
                            sink,
                        )?;
                    }
                    probe_spiller = Some(parts);
                }
                Ok(())
            })?;

            Self::publish_targets(
                &self.probe_runtime_targets,
                probe_rf_builders,
                exec.runtime_filters,
                exec.stats,
            );
            if buffered_rows == 0 || (probe_spiller.is_some() && spilled_probe_rows == 0) {
                return pre_unmatched.flush(exec.cancel, sink);
            }
            pre_unmatched.flush(exec.cancel, sink)?;

            let build_exec = exec.without_limit_stop();
            let mut build_rows = 0usize;
            let mut dummy_unmatched = ChunkGather::new(self.output_schema.clone(), exec.budget);
            #[cfg(test)]
            TEST_HASH_JOIN_BUILD_HOOK.with(|hook| {
                if let Some(hook) = hook.borrow().as_ref() {
                    hook();
                }
            });
            self.build.execute(&build_exec, &mut |chunk| {
                self.ingest_build_chunk(
                    &chunk,
                    dedup_build,
                    probe_spiller.as_ref(),
                    &mut table,
                    &mut build_spiller,
                    &mut build_rows,
                    &mut key_buf,
                    &mut payload_buf,
                    &mut rec_buf,
                    threshold,
                    seed,
                    exec,
                    &mut dummy_unmatched,
                    sink,
                )
            })?;
            dummy_unmatched.flush(exec.cancel, sink)?;

            return self.finish_join_with_probe(
                table,
                build_spiller,
                build_rows,
                buffered_probe,
                probe_spiller,
                seed,
                exec,
                sink,
            );
        }

        let mut scratch = ExprScratch::new(exec.budget)
            .with_division_by_zero(exec.eval_env.division_by_zero_is_error);
        let mut gather = ChunkGather::new(self.output_schema.clone(), exec.budget);
        let mut unmatched_gather = ChunkGather::new(self.output_schema.clone(), exec.budget);

        let build_exec = exec.without_limit_stop();
        let mut build_rows = 0usize;
        #[cfg(test)]
        TEST_HASH_JOIN_BUILD_HOOK.with(|hook| {
            if let Some(hook) = hook.borrow().as_ref() {
                hook();
            }
        });
        self.build.execute(&build_exec, &mut |chunk| {
            if collect_rf {
                self.collect_rf_from_chunk(
                    &chunk,
                    true,
                    &self.runtime_targets,
                    &mut rf_builders,
                    exec.cancel,
                )?;
            }
            self.ingest_build_chunk(
                &chunk,
                dedup_build,
                None,
                &mut table,
                &mut build_spiller,
                &mut build_rows,
                &mut key_buf,
                &mut payload_buf,
                &mut rec_buf,
                threshold,
                seed,
                exec,
                &mut unmatched_gather,
                sink,
            )
        })?;

        if collect_rf {
            Self::publish_targets(
                &self.runtime_targets,
                rf_builders,
                exec.runtime_filters,
                exec.stats,
            );
        }
        if build_rows == 0 && self.join_type.drops_empty_build() {
            return unmatched_gather.flush(exec.cancel, sink);
        }

        if build_rows == 0 && self.join_type.emits_unmatched() {
            self.probe.execute(exec, &mut |probe_chunk| {
                for row in 0..probe_chunk.selected().len() {
                    check_cancel(exec.cancel)?;
                    self.emit_unmatched_row(
                        &probe_chunk,
                        row,
                        exec.cancel,
                        &mut unmatched_gather,
                        sink,
                    )?;
                }
                Ok(())
            })?;
            return unmatched_gather.flush(exec.cancel, sink);
        }

        if let Some(mut table) = table {
            table.finish()?;
            let mut build_matched = if self.join_type.emits_unmatched_build() {
                vec![false; table.rows()]
            } else {
                Vec::new()
            };
            let mut bm_opt = if self.join_type.emits_unmatched_build() {
                Some(build_matched.as_mut_slice())
            } else {
                None
            };
            self.probe.execute(exec, &mut |probe_chunk| {
                self.probe_chunk_into(
                    &table,
                    &probe_chunk,
                    bm_opt.as_deref_mut(),
                    exec,
                    &mut gather,
                    &mut scratch,
                    &mut unmatched_gather,
                    sink,
                )
            })?;
            gather.flush(exec.cancel, &mut |chunk| {
                if self.join_type == JoinType::Inner {
                    filter_join_chunk(self.residual.as_ref(), chunk, &mut scratch, exec, sink)
                } else {
                    sink(chunk)
                }
            })?;
            if self.join_type.emits_unmatched_build() {
                table.for_each_unmatched_build(&build_matched, exec.cancel, |m| {
                    self.emit_unmatched_build_match(&m, exec.cancel, &mut unmatched_gather, sink)
                })?;
            }
            drop(table);
            return unmatched_gather.flush(exec.cancel, sink);
        }

        let mut build_parts = build_spiller.unwrap();
        build_parts.finish_writers()?;
        let mut probe_parts = HashPartitions::new("mors-exec-join-p", PARTITIONS)?;
        let mut saw_probe_rows = false;
        let key_helper = CompactHashTable::new(
            &self.layout,
            &self.build_projected,
            exec.budget,
            ahash::RandomState::new(),
        )?;
        self.probe.execute(exec, &mut |probe_chunk| {
            let count = probe_chunk.selected().len();
            if count == 0 {
                return Ok(());
            }
            saw_probe_rows = true;
            self.partition_probe_chunk(
                &probe_chunk,
                &key_helper,
                &mut key_buf,
                &mut rec_buf,
                seed,
                Some(&build_parts),
                exec,
                &mut probe_parts,
                &mut unmatched_gather,
                sink,
            )?;
            Ok(())
        })?;
        probe_parts.finish_writers()?;

        exec.stats.spill_partitions.fetch_add(
            (build_parts.non_empty_partitions() + probe_parts.non_empty_partitions()) as u64,
            AtomicOrdering::Relaxed,
        );
        exec.stats.spill_bytes.fetch_add(
            (build_parts.total_bytes() + probe_parts.total_bytes()) as u64,
            AtomicOrdering::Relaxed,
        );

        if !saw_probe_rows {
            if self.join_type.emits_unmatched_build() {
                for p in 0..PARTITIONS {
                    check_cancel(exec.cancel)?;
                    if build_parts.partition_rows(p) > 0 {
                        let build_reader = build_parts.open_partition(p)?.unwrap();
                        self.emit_unmatched_build_partition(
                            build_reader,
                            exec,
                            &mut unmatched_gather,
                            sink,
                        )?;
                    }
                    build_parts.remove_partition(p);
                    probe_parts.remove_partition(p);
                }
                return unmatched_gather.flush(exec.cancel, sink);
            }
            return unmatched_gather.flush(exec.cancel, sink);
        }
        for p in 0..PARTITIONS {
            check_cancel(exec.cancel)?;
            if build_parts.partition_rows(p) > 0 && probe_parts.partition_rows(p) > 0 {
                let build_reader = build_parts.open_partition(p)?.unwrap();
                let probe_reader = probe_parts.open_partition(p)?.unwrap();
                self.execute_spilled_partition(
                    build_reader,
                    probe_reader,
                    &self.probe_schema,
                    0,
                    seed.wrapping_add(1),
                    exec,
                    &mut gather,
                    &mut scratch,
                    &mut unmatched_gather,
                    sink,
                )?;
            } else if build_parts.partition_rows(p) > 0 && self.join_type.emits_unmatched_build() {
                let build_reader = build_parts.open_partition(p)?.unwrap();
                self.emit_unmatched_build_partition(
                    build_reader,
                    exec,
                    &mut unmatched_gather,
                    sink,
                )?;
            }
            build_parts.remove_partition(p);
            probe_parts.remove_partition(p);
        }
        gather.flush(exec.cancel, &mut |chunk| {
            if self.join_type == JoinType::Inner {
                filter_join_chunk(self.residual.as_ref(), chunk, &mut scratch, exec, sink)
            } else {
                sink(chunk)
            }
        })?;
        unmatched_gather.flush(exec.cancel, sink)
    }

    #[allow(clippy::too_many_arguments)]
    fn execute_spilled_partition(
        &self,
        mut build_reader: std::io::BufReader<std::fs::File>,
        mut probe_reader: std::io::BufReader<std::fs::File>,
        probe_schema: &Schema,
        depth: usize,
        seed: u64,
        exec: &ExecContext<'_, '_, '_>,
        gather: &mut ChunkGather<'_>,
        scratch: &mut ExprScratch,
        unmatched_gather: &mut ChunkGather<'_>,
        sink: &mut dyn FnMut(DataChunk) -> Result<()>,
    ) -> Result<()> {
        let mut table = Some(CompactHashTable::new(
            &self.layout,
            &self.build_projected,
            exec.budget,
            ahash::RandomState::new(),
        )?);
        let mut sub_build: Option<HashPartitions> = None;
        let mut rec = Vec::new();
        let threshold = join_spill_threshold();
        let dedup_build = self.join_type.is_semi_or_anti() && self.residual.is_none();

        while read_record(&mut build_reader, &mut rec)? {
            check_cancel(exec.cancel)?;
            if rec.len() < 8 {
                return Err(bad("corrupt join spill record"));
            }
            let klen = u32::from_le_bytes(rec[..4].try_into().unwrap()) as usize;
            let key_end = 4 + klen;
            if rec.len() < key_end + 4 {
                return Err(bad("corrupt join spill record"));
            }
            let keys = &rec[4..key_end];
            let plen = u32::from_le_bytes(rec[key_end..key_end + 4].try_into().unwrap()) as usize;
            let payload_end = key_end + 4 + plen;
            let payload = &rec[key_end + 4..payload_end];

            if let Some(parts) = &mut sub_build {
                let p = partition_hash(keys, seed);
                parts.write_record(p, &rec)?;
                continue;
            }
            let tbl = table.as_mut().unwrap();
            if depth < MAX_SPILL_DEPTH && join_needs_spill(tbl, threshold, exec.budget) {
                let mut parts = HashPartitions::new("mors-exec-join-rb", PARTITIONS)?;
                let mut tmp = Vec::new();
                tbl.for_each_raw_row(exec.cancel, |k, pl| {
                    encode_join_partition_record(k, pl, &mut tmp)?;
                    parts.write_record(partition_hash(k, seed), &tmp)
                })?;
                table.take();
                let p = partition_hash(keys, seed);
                parts.write_record(p, &rec)?;
                sub_build = Some(parts);
            } else if dedup_build {
                tbl.insert_raw_row_dedup(keys, payload, exec.cancel)?;
            } else {
                tbl.insert_raw_row(keys, payload, exec.cancel)?;
            }
        }
        drop(build_reader);

        if let Some(mut sub_b) = sub_build {
            sub_b.finish_writers()?;
            let mut sub_p = HashPartitions::new("mors-exec-join-rp", PARTITIONS)?;
            let cols = probe_schema.fields.len();
            let mut single_gather = ChunkGather::new(probe_schema.clone(), exec.budget);
            let helper = CompactHashTable::new(
                &self.layout,
                &self.build_projected,
                exec.budget,
                ahash::RandomState::new(),
            )?;
            let mut key_buf = Vec::new();
            let mut raw_rows: Vec<Vec<u8>> = Vec::with_capacity(CHUNK_ROWS);
            while read_record(&mut probe_reader, &mut rec)? {
                check_cancel(exec.cancel)?;
                let mut cur = spill::Cursor::new(&rec);
                single_gather.ensure_batch()?;
                let batch = &mut single_gather.batch.as_mut().unwrap().0;
                cur.push_to_batch(batch, cols)?;
                raw_rows.push(rec.clone());
                if batch.rows() == CHUNK_ROWS {
                    let (b, t) = single_gather.batch.take().unwrap();
                    let chunk = DataChunk::from_batch(b, t)?;
                    for (r, raw) in raw_rows.drain(..).enumerate() {
                        if helper.encode_probe_keys(&chunk, r, &mut key_buf)? {
                            let p = partition_hash(&key_buf, seed);
                            if sub_b.partition_rows(p) > 0 {
                                sub_p.write_record(p, &raw)?;
                            } else if self.join_type.emits_unmatched() {
                                self.emit_unmatched_row(
                                    &chunk,
                                    r,
                                    exec.cancel,
                                    unmatched_gather,
                                    sink,
                                )?;
                            }
                        } else if self.join_type.emits_unmatched() {
                            self.emit_unmatched_row(
                                &chunk,
                                r,
                                exec.cancel,
                                unmatched_gather,
                                sink,
                            )?;
                        }
                    }
                }
            }
            if let Some((b, t)) = single_gather.batch.take()
                && b.rows() > 0
            {
                let chunk = DataChunk::from_batch(b, t)?;
                for (r, raw) in raw_rows.drain(..).enumerate() {
                    if helper.encode_probe_keys(&chunk, r, &mut key_buf)? {
                        let p = partition_hash(&key_buf, seed);
                        if sub_b.partition_rows(p) > 0 {
                            sub_p.write_record(p, &raw)?;
                        } else if self.join_type.emits_unmatched() {
                            self.emit_unmatched_row(
                                &chunk,
                                r,
                                exec.cancel,
                                unmatched_gather,
                                sink,
                            )?;
                        }
                    } else if self.join_type.emits_unmatched() {
                        self.emit_unmatched_row(&chunk, r, exec.cancel, unmatched_gather, sink)?;
                    }
                }
            }
            drop(probe_reader);
            sub_p.finish_writers()?;
            exec.stats.spill_partitions.fetch_add(
                (sub_b.non_empty_partitions() + sub_p.non_empty_partitions()) as u64,
                AtomicOrdering::Relaxed,
            );
            exec.stats.spill_bytes.fetch_add(
                (sub_b.total_bytes() + sub_p.total_bytes()) as u64,
                AtomicOrdering::Relaxed,
            );
            for p in 0..PARTITIONS {
                if sub_b.partition_rows(p) > 0 && sub_p.partition_rows(p) > 0 {
                    let br = sub_b.open_partition(p)?.unwrap();
                    let pr = sub_p.open_partition(p)?.unwrap();
                    self.execute_spilled_partition(
                        br,
                        pr,
                        probe_schema,
                        depth + 1,
                        seed.wrapping_add(1),
                        exec,
                        gather,
                        scratch,
                        unmatched_gather,
                        sink,
                    )?;
                } else if sub_b.partition_rows(p) > 0 && self.join_type.emits_unmatched_build() {
                    let br = sub_b.open_partition(p)?.unwrap();
                    self.emit_unmatched_build_partition(br, exec, unmatched_gather, sink)?;
                }
                sub_b.remove_partition(p);
                sub_p.remove_partition(p);
            }
            return Ok(());
        }

        let mut table = table.unwrap();
        if table.rows() == 0 && self.join_type.drops_empty_build() {
            return Ok(());
        }
        table.finish()?;
        let mut build_matched = if self.join_type.emits_unmatched_build() {
            vec![false; table.rows()]
        } else {
            Vec::new()
        };
        let mut bm_opt = if self.join_type.emits_unmatched_build() {
            Some(build_matched.as_mut_slice())
        } else {
            None
        };
        let cols = probe_schema.fields.len();
        let mut batch_holder = Some((
            DataBatch::new_empty(probe_schema, None)?,
            exec.budget.reserve(DataBatch::scan_allocation_bound(
                probe_schema,
                cols,
                CHUNK_ROWS,
                0,
            )?)?,
        ));
        while read_record(&mut probe_reader, &mut rec)? {
            check_cancel(exec.cancel)?;
            if batch_holder.is_none() {
                let ticket = exec.budget.reserve(DataBatch::scan_allocation_bound(
                    probe_schema,
                    cols,
                    CHUNK_ROWS,
                    0,
                )?)?;
                batch_holder = Some((DataBatch::new_empty(probe_schema, None)?, ticket));
            }
            let (batch, _) = batch_holder.as_mut().unwrap();
            let mut cur = spill::Cursor::new(&rec);
            cur.push_to_batch(batch, cols)?;
            if batch.rows() == CHUNK_ROWS {
                let (b, t) = batch_holder.take().unwrap();
                let probe_chunk = DataChunk::from_batch(b, t)?;
                self.probe_chunk_into(
                    &table,
                    &probe_chunk,
                    bm_opt.as_deref_mut(),
                    exec,
                    gather,
                    scratch,
                    unmatched_gather,
                    sink,
                )?;
            }
        }
        if let Some((b, t)) = batch_holder.take()
            && b.rows() > 0
        {
            let probe_chunk = DataChunk::from_batch(b, t)?;
            self.probe_chunk_into(
                &table,
                &probe_chunk,
                bm_opt,
                exec,
                gather,
                scratch,
                unmatched_gather,
                sink,
            )?;
        }
        if self.join_type.emits_unmatched_build() {
            table.for_each_unmatched_build(&build_matched, exec.cancel, |m| {
                self.emit_unmatched_build_match(&m, exec.cancel, unmatched_gather, sink)
            })?;
        }
        Ok(())
    }
}

pub(super) fn filter_join_chunk(
    residual: Option<&BoundPredicate>,
    chunk: DataChunk,
    scratch: &mut ExprScratch,
    exec: &ExecContext<'_, '_, '_>,
    sink: &mut dyn FnMut(DataChunk) -> Result<()>,
) -> Result<()> {
    if let Some(residual) = residual {
        let selected = residual.select_with_env(&chunk, scratch, &exec.eval_env, exec.cancel)?;
        if selected.len() == 0 {
            return Ok(());
        }
        let mut filtered = chunk;
        filtered.select(selected)?;
        sink(filtered)
    } else {
        sink(chunk)
    }
}

pub(super) enum AggregateSpec {
    CountAll,
    Count(BoundExpr),
    CountDistinct(BoundExpr),
    Sum {
        expr: BoundExpr,
        kind: Kind,
        distinct: bool,
    },
    Avg {
        expr: BoundExpr,
        kind: Kind,
        distinct: bool,
    },
    Min(BoundExpr),
    Max(BoundExpr),
    Median {
        expr: BoundExpr,
        kind: Kind,
        distinct: bool,
    },
    Bitwise {
        expr: BoundExpr,
        op: crate::aggregate::bitwise::Bitwise,
    },
    Statistic {
        expr: BoundExpr,
        kind: Kind,
        stat: crate::aggregate::statistics::Statistic,
        distinct: bool,
    },
    AnyValue(BoundExpr),
    GroupConcat {
        exprs: Vec<BoundExpr>,
        separator: String,
        distinct: bool,
    },
}

impl AggregateSpec {
    fn input_count(&self) -> usize {
        match self {
            Self::CountAll => 0,
            Self::GroupConcat { exprs, .. } => exprs.len(),
            _ => 1,
        }
    }
}

enum AggState {
    Count(i64),
    CountDistinct(HashSet<KeyAtom>, usize),
    DecimalSum {
        sum: Box<DecimalSum>,
        distinct: Option<(HashSet<KeyAtom>, usize)>,
    },
    NumericSum {
        kind: Kind,
        value: Cell,
        distinct: Option<(HashSet<KeyAtom>, usize)>,
    },
    DecimalAvg {
        kind: Kind,
        sum: Box<DecimalSum>,
        count: i64,
        distinct: Option<(HashSet<KeyAtom>, usize)>,
    },
    NumericAvg {
        kind: Kind,
        value: Cell,
        count: i64,
        distinct: Option<(HashSet<KeyAtom>, usize)>,
    },
    Extremum {
        is_max: bool,
        value: Cell,
    },
    Median {
        state: crate::aggregate::median::Median,
        bytes: usize,
        distinct: Option<HashSet<KeyAtom>>,
    },
    Bitwise {
        op: crate::aggregate::bitwise::Bitwise,
        value: Cell,
        bytes: usize,
    },
    Statistic {
        stat: crate::aggregate::statistics::Statistic,
        kind: Kind,
        moments: crate::aggregate::statistics::Moments,
        bytes: usize,
        distinct: Option<HashSet<KeyAtom>>,
    },
    AnyValue {
        value: Cell,
        bytes: usize,
    },
    GroupConcat {
        separator: String,
        result: Option<Vec<u8>>,
        bytes: usize,
        distinct: Option<HashSet<Vec<KeyAtom>>>,
    },
}

fn check_distinct_atom(
    distinct: &mut Option<(HashSet<KeyAtom>, usize)>,
    val: &Cell,
) -> Result<bool> {
    let Some((set, bytes)) = distinct.as_mut() else {
        return Ok(true);
    };
    let atom = canonical_atom(val)?;
    if set.contains(&atom) {
        return Ok(false);
    }
    *bytes = bytes.saturating_add(128 + crate::aggregate::core::payload(val));
    if *bytes > crate::types::MAX_RESULT {
        return Err(Error::resource("group/DISTINCT state exceeds 4 MiB"));
    }
    set.insert(atom);
    Ok(true)
}

fn check_distinct_charged(
    distinct: &mut Option<HashSet<KeyAtom>>,
    bytes: &mut usize,
    val: &Cell,
) -> Result<bool> {
    let Some(set) = distinct.as_mut() else {
        return Ok(true);
    };
    let atom = canonical_atom(val)?;
    if set.contains(&atom) {
        return Ok(false);
    }
    crate::aggregate::core::charge(bytes, 128 + crate::aggregate::core::payload(val))?;
    set.insert(atom);
    Ok(true)
}

impl AggState {
    fn new(spec: &AggregateSpec, budget: &Budget) -> Result<Self> {
        Ok(match spec {
            AggregateSpec::CountAll | AggregateSpec::Count(_) => Self::Count(0),
            AggregateSpec::CountDistinct(_) => Self::CountDistinct(HashSet::new(), 0),
            AggregateSpec::Sum { kind, distinct, .. } => {
                let d = distinct.then(|| (HashSet::new(), 0));
                match kind {
                    Kind::Decimal(..) => Self::DecimalSum {
                        sum: Box::new(DecimalSum::new(kind.clone(), budget)?),
                        distinct: d,
                    },
                    _ => Self::NumericSum {
                        kind: kind.clone(),
                        value: Cell::Null,
                        distinct: d,
                    },
                }
            }
            AggregateSpec::Avg { kind, distinct, .. } => {
                let d = distinct.then(|| (HashSet::new(), 0));
                match kind {
                    Kind::Decimal(..) => Self::DecimalAvg {
                        kind: kind.clone(),
                        sum: Box::new(DecimalSum::new(kind.clone(), budget)?),
                        count: 0,
                        distinct: d,
                    },
                    _ => Self::NumericAvg {
                        kind: kind.clone(),
                        value: Cell::Null,
                        count: 0,
                        distinct: d,
                    },
                }
            }
            AggregateSpec::Min(_) => Self::Extremum {
                is_max: false,
                value: Cell::Null,
            },
            AggregateSpec::Max(_) => Self::Extremum {
                is_max: true,
                value: Cell::Null,
            },
            AggregateSpec::Median { kind, distinct, .. } => Self::Median {
                state: crate::aggregate::median::Median::new(Some(kind)),
                bytes: 0,
                distinct: distinct.then(HashSet::new),
            },
            AggregateSpec::Bitwise { op, .. } => Self::Bitwise {
                op: *op,
                value: Cell::Null,
                bytes: 0,
            },
            AggregateSpec::Statistic {
                kind,
                stat,
                distinct,
                ..
            } => Self::Statistic {
                stat: *stat,
                kind: kind.clone(),
                moments: crate::aggregate::statistics::Moments::default(),
                bytes: 0,
                distinct: distinct.then(HashSet::new),
            },
            AggregateSpec::AnyValue(_) => Self::AnyValue {
                value: Cell::Null,
                bytes: 0,
            },
            AggregateSpec::GroupConcat {
                separator,
                distinct,
                ..
            } => Self::GroupConcat {
                separator: separator.clone(),
                result: None,
                bytes: 0,
                distinct: distinct.then(HashSet::new),
            },
        })
    }

    fn push_inputs_fast(
        spec: &AggregateSpec,
        chunk: &DataChunk,
        physical: usize,
        env: &EvalEnv<'_>,
        cancel: &AtomicBool,
        patterns: &crate::like::Patterns,
        out: &mut Vec<FastRowValue>,
    ) -> Result<()> {
        match spec {
            AggregateSpec::CountAll => Ok(()),
            AggregateSpec::GroupConcat { exprs, .. } => {
                for expr in exprs {
                    out.push(expr.fast_row_with_env(chunk, physical, env, cancel, patterns)?);
                }
                Ok(())
            }
            AggregateSpec::Count(expr)
            | AggregateSpec::CountDistinct(expr)
            | AggregateSpec::Sum { expr, .. }
            | AggregateSpec::Avg { expr, .. }
            | AggregateSpec::Min(expr)
            | AggregateSpec::Max(expr)
            | AggregateSpec::Median { expr, .. }
            | AggregateSpec::Bitwise { expr, .. }
            | AggregateSpec::Statistic { expr, .. }
            | AggregateSpec::AnyValue(expr) => {
                out.push(expr.fast_row_with_env(chunk, physical, env, cancel, patterns)?);
                Ok(())
            }
        }
    }

    fn update_fast_slice(
        &mut self,
        spec: &AggregateSpec,
        vals: &[FastRowValue],
        time_zone: &crate::time_zone::TimeZone,
    ) -> Result<()> {
        match (self, spec) {
            (
                Self::DecimalSum {
                    sum,
                    distinct: None,
                },
                AggregateSpec::Sum { .. },
            ) => sum.push_value(vals[0].as_batch_value()),
            (
                Self::DecimalAvg {
                    sum,
                    count,
                    distinct: None,
                    ..
                },
                AggregateSpec::Avg { .. },
            ) => {
                if !matches!(vals[0], FastRowValue::Null) {
                    sum.push_value(vals[0].as_batch_value())?;
                    *count = count.checked_add(1).ok_or_else(|| bad("AVG overflow"))?;
                }
                Ok(())
            }
            (other, _) => {
                let cells: Vec<Cell> = vals
                    .iter()
                    .map(|v| v.as_batch_value().into_cell())
                    .collect();
                other.update_cell_slice(spec, &cells, time_zone)
            }
        }
    }

    fn update_cell_slice(
        &mut self,
        spec: &AggregateSpec,
        vals: &[Cell],
        time_zone: &crate::time_zone::TimeZone,
    ) -> Result<()> {
        match (self, spec) {
            (Self::Count(count), AggregateSpec::CountAll) => {
                *count = count.checked_add(1).ok_or_else(|| bad("COUNT overflow"))?;
            }
            (Self::Count(count), AggregateSpec::Count(_)) => {
                if vals[0] != Cell::Null {
                    *count = count.checked_add(1).ok_or_else(|| bad("COUNT overflow"))?;
                }
            }
            (Self::CountDistinct(set, bytes), AggregateSpec::CountDistinct(_)) => {
                let val = &vals[0];
                if *val != Cell::Null {
                    let atom = canonical_atom(val)?;
                    if !set.contains(&atom) {
                        // Same 4 MiB distinct-key charge as the scalar aggregate.
                        *bytes = bytes.saturating_add(128 + crate::aggregate::core::payload(val));
                        if *bytes > crate::types::MAX_RESULT {
                            return Err(Error::resource("group/DISTINCT state exceeds 4 MiB"));
                        }
                        set.insert(atom);
                    }
                }
            }
            (Self::DecimalSum { sum, distinct }, AggregateSpec::Sum { .. }) => {
                let val = &vals[0];
                if *val != Cell::Null && check_distinct_atom(distinct, val)? {
                    sum.push_value(BatchValue::from_cell(val))?;
                }
            }
            (
                Self::NumericSum {
                    kind,
                    value,
                    distinct,
                },
                AggregateSpec::Sum { .. },
            ) => {
                let val = &vals[0];
                if *val != Cell::Null && check_distinct_atom(distinct, val)? {
                    *value = crate::aggregate::core::numeric_add(kind, value, val)?;
                }
            }
            (
                Self::DecimalAvg {
                    sum,
                    count,
                    distinct,
                    ..
                },
                AggregateSpec::Avg { .. },
            ) => {
                let val = &vals[0];
                if *val != Cell::Null && check_distinct_atom(distinct, val)? {
                    sum.push_value(BatchValue::from_cell(val))?;
                    *count = count.checked_add(1).ok_or_else(|| bad("AVG overflow"))?;
                }
            }
            (
                Self::NumericAvg {
                    kind,
                    value,
                    count,
                    distinct,
                },
                AggregateSpec::Avg { .. },
            ) => {
                let val = &vals[0];
                if *val != Cell::Null && check_distinct_atom(distinct, val)? {
                    *value = crate::aggregate::core::numeric_add(kind, value, val)?;
                    *count = count.checked_add(1).ok_or_else(|| bad("AVG overflow"))?;
                }
            }
            (Self::Extremum { is_max, value }, AggregateSpec::Min(_) | AggregateSpec::Max(_)) => {
                let val = &vals[0];
                if *val != Cell::Null {
                    let replace = match &*value {
                        Cell::Null => true,
                        current => {
                            let order = crate::expr::compare(val, current)?;
                            if *is_max {
                                order.is_gt()
                            } else {
                                order.is_lt()
                            }
                        }
                    };
                    if replace {
                        *value = val.clone();
                    }
                }
            }
            (
                Self::Median {
                    state,
                    bytes,
                    distinct,
                },
                AggregateSpec::Median { .. },
            ) => {
                let val = &vals[0];
                if *val != Cell::Null && check_distinct_charged(distinct, bytes, val)? {
                    state.add(val.clone(), bytes)?;
                }
            }
            (Self::Bitwise { op, value, bytes }, AggregateSpec::Bitwise { .. }) => {
                let val = &vals[0];
                if *val != Cell::Null {
                    op.add(value, val.clone(), bytes)?;
                }
            }
            (
                Self::Statistic {
                    stat: _,
                    kind: _,
                    moments,
                    bytes,
                    distinct,
                },
                AggregateSpec::Statistic { .. },
            ) => {
                let val = &vals[0];
                if *val != Cell::Null && check_distinct_charged(distinct, bytes, val)? {
                    moments.add(val.clone())?;
                }
            }
            (Self::AnyValue { value, bytes }, AggregateSpec::AnyValue(_)) => {
                let val = &vals[0];
                if *val != Cell::Null && *value == Cell::Null {
                    crate::aggregate::core::charge(
                        bytes,
                        128 + crate::aggregate::core::payload(val),
                    )?;
                    *value = val.clone();
                }
            }
            (
                Self::GroupConcat {
                    separator,
                    result,
                    bytes,
                    distinct,
                },
                AggregateSpec::GroupConcat { exprs, .. },
            ) => {
                if vals.contains(&Cell::Null) {
                    return Ok(());
                }
                if let Some(set) = distinct.as_mut() {
                    let keys: Vec<KeyAtom> = vals
                        .iter()
                        .map(canonical_atom)
                        .collect::<Result<Vec<_>>>()?;
                    if set.contains(&keys) {
                        return Ok(());
                    }
                    crate::aggregate::core::charge(
                        bytes,
                        128 + vals
                            .iter()
                            .map(|v| 64 + crate::aggregate::core::payload(v))
                            .sum::<usize>(),
                    )?;
                    set.insert(keys);
                }
                let mut unit = Vec::new();
                for (value, expr) in vals.iter().zip(exprs) {
                    let text = crate::string_functions::expansion_bytes(
                        value.clone(),
                        expr.kind(),
                        time_zone,
                    )?
                    .unwrap();
                    crate::string_functions::append_bytes(&mut unit, &text)?;
                }
                if unit.len() > u16::MAX as usize {
                    return Err(bad("GROUP_CONCAT row exceeds 65535 bytes"));
                }
                let additional = unit.len() + if result.is_none() { 0 } else { separator.len() };
                crate::aggregate::core::charge(bytes, additional)?;
                let had_row = result.is_some();
                let buf = result.get_or_insert_with(Vec::new);
                if had_row {
                    crate::string_functions::append_bytes(buf, separator.as_bytes())?;
                }
                crate::string_functions::append_bytes(buf, &unit)?;
            }
            _ => unreachable!(),
        }
        Ok(())
    }

    fn finish(self) -> Result<Cell> {
        Ok(match self {
            Self::Count(count) => Cell::Int(count),
            Self::CountDistinct(set, _) => {
                Cell::Int(i64::try_from(set.len()).map_err(|_| bad("COUNT overflow"))?)
            }
            Self::DecimalSum { sum, .. } => sum.finish()?.value().clone(),
            Self::NumericSum { value, .. }
            | Self::Extremum { value, .. }
            | Self::Bitwise { value, .. }
            | Self::AnyValue { value, .. } => value,
            Self::DecimalAvg {
                kind, sum, count, ..
            } => crate::aggregate::core::finish_avg_cell(&kind, sum.finish()?.value(), count)?,
            Self::NumericAvg {
                kind, value, count, ..
            } => crate::aggregate::core::finish_avg_cell(&kind, &value, count)?,
            Self::Median { mut state, .. } => state.finish()?,
            Self::Statistic {
                stat,
                kind,
                moments,
                ..
            } => moments.finish(stat, &kind)?,
            Self::GroupConcat { result, .. } => match result {
                None => Cell::Null,
                Some(buf) => crate::string_functions::byte_cell(buf),
            },
        })
    }
}

fn key_hash(hash: &ahash::RandomState, key: &[KeyAtom]) -> u64 {
    hash.hash_one(key)
}

fn key_hash_refs(hash: &ahash::RandomState, key: &[KeyRef<'_>]) -> u64 {
    hash.hash_one(key)
}

struct GroupEntry {
    hash: u64,
    next: usize,
}

struct AggTable<'a> {
    aggregates: &'a [AggregateSpec],
    budget: &'a Budget,
    time_zone: crate::time_zone::TimeZone,
    hash_state: ahash::RandomState,
    key_len: usize,
    entries: Vec<GroupEntry>,
    atoms: Vec<KeyAtom>,
    cells: Vec<Cell>,
    states: Vec<AggState>,
    buckets: Vec<usize>,
    bucket_ticket: Reservation,
    entry_ticket: Reservation,
    rows_ticket: Reservation,
    approx_bytes: usize,
    scratch_fast: Vec<FastRowValue>,
}

impl<'a> AggTable<'a> {
    fn new(
        key_len: usize,
        aggregates: &'a [AggregateSpec],
        budget: &'a Budget,
        time_zone: crate::time_zone::TimeZone,
    ) -> Result<Self> {
        Ok(Self {
            aggregates,
            budget,
            time_zone,
            hash_state: ahash::RandomState::new(),
            key_len,
            entries: Vec::new(),
            atoms: Vec::new(),
            cells: Vec::new(),
            states: Vec::new(),
            buckets: Vec::new(),
            bucket_ticket: budget.reserve(0)?,
            entry_ticket: budget.reserve(0)?,
            rows_ticket: budget.reserve(0)?,
            approx_bytes: 0,
            scratch_fast: Vec::new(),
        })
    }

    fn find(&self, hash: u64, atoms: &[KeyAtom]) -> Result<Option<usize>> {
        if self.buckets.is_empty() {
            return Ok(None);
        }
        let mut cursor = self.buckets[hash as usize % self.buckets.len()];
        while cursor != usize::MAX {
            let entry = &self.entries[cursor];
            if entry.hash == hash
                && &self.atoms[cursor * self.key_len..(cursor + 1) * self.key_len] == atoms
            {
                return Ok(Some(cursor));
            }
            cursor = entry.next;
        }
        Ok(None)
    }

    fn find_refs(&self, hash: u64, keys: &[KeyRef<'_>]) -> Option<usize> {
        if self.buckets.is_empty() {
            return None;
        }
        let mut cursor = self.buckets[hash as usize % self.buckets.len()];
        while cursor != usize::MAX {
            let entry = &self.entries[cursor];
            if entry.hash == hash {
                let entry_atoms = &self.atoms[cursor * self.key_len..(cursor + 1) * self.key_len];
                if entry_atoms
                    .iter()
                    .zip(keys)
                    .all(|(atom, key)| key.matches(atom))
                {
                    return Some(cursor);
                }
            }
            cursor = entry.next;
        }
        None
    }

    fn update_existing_direct(
        &mut self,
        idx: usize,
        chunk: &DataChunk,
        physical: usize,
        env: &EvalEnv<'_>,
        cancel: &AtomicBool,
        patterns: &crate::like::Patterns,
    ) -> Result<()> {
        let agg_len = self.aggregates.len();
        let entry_states = &mut self.states[idx * agg_len..(idx + 1) * agg_len];
        for (state, spec) in entry_states.iter_mut().zip(self.aggregates) {
            self.scratch_fast.clear();
            AggState::push_inputs_fast(
                spec,
                chunk,
                physical,
                env,
                cancel,
                patterns,
                &mut self.scratch_fast,
            )?;
            state.update_fast_slice(spec, &self.scratch_fast, &self.time_zone)?;
        }
        Ok(())
    }

    fn insert_new_fast(
        &mut self,
        hash: u64,
        atoms: &[KeyAtom],
        cells: &[Cell],
        inputs: Vec<FastRowValue>,
        can_spill: bool,
        cancel: &AtomicBool,
    ) -> Result<std::result::Result<(), Vec<FastRowValue>>> {
        let row_bytes = self.row_bytes_estimate(cells);
        let bucket_grow = if self.buckets.is_empty() || self.entries.len() >= self.buckets.len() {
            (self.buckets.len() * 2).max(16) * std::mem::size_of::<usize>()
        } else {
            0
        };
        let entry_grow = if self.entries.len() == self.entries.capacity() {
            (self.entries.capacity() * 2).max(16) * std::mem::size_of::<GroupEntry>()
        } else {
            0
        };
        let next_approx = self.approx_bytes.saturating_add(row_bytes);
        let reserve_need = bucket_grow + entry_grow + row_bytes;
        if can_spill
            && (self.approx_bytes >= agg_spill_threshold()
                || self.budget.available().saturating_sub(reserve_need) < AGG_HEADROOM_BYTES)
        {
            return Ok(Err(inputs));
        }

        check_cancel(cancel)?;
        if bucket_grow > 0 {
            let next_buckets = (self.buckets.len() * 2).max(16);
            self.bucket_ticket = self.budget.reserve(bucket_grow)?;
            self.buckets.resize(next_buckets, usize::MAX);
            self.buckets.fill(usize::MAX);
            for (i, entry) in self.entries.iter_mut().enumerate() {
                let b = entry.hash as usize % self.buckets.len();
                entry.next = self.buckets[b];
                self.buckets[b] = i;
            }
        }
        if entry_grow > 0 {
            self.entry_ticket = self.budget.reserve(entry_grow)?;
        }
        self.rows_ticket.resize(next_approx)?;
        self.approx_bytes = next_approx;

        let state_start = self.states.len();
        self.states.reserve(self.aggregates.len());
        let mut offset = 0usize;
        for spec in self.aggregates {
            let count = spec.input_count();
            let slice = &inputs[offset..offset + count];
            offset += count;
            let mut st = match AggState::new(spec, self.budget) {
                Ok(st) => st,
                Err(e) => {
                    self.states.truncate(state_start);
                    return Err(e);
                }
            };
            if let Err(e) = st.update_fast_slice(spec, slice, &self.time_zone) {
                self.states.truncate(state_start);
                return Err(e);
            }
            self.states.push(st);
        }
        let b = hash as usize % self.buckets.len();
        let index = self.entries.len();
        self.atoms.extend_from_slice(atoms);
        self.cells.extend_from_slice(cells);
        self.entries.push(GroupEntry {
            hash,
            next: self.buckets[b],
        });
        self.buckets[b] = index;
        Ok(Ok(()))
    }

    fn row_bytes_estimate(&self, cells: &[Cell]) -> usize {
        cells
            .iter()
            .map(|c| match c {
                Cell::Text(s) | Cell::Decimal(s) | Cell::Date(s) => s.len() + 32,
                _ => 32,
            })
            .sum::<usize>()
            + self.aggregates.len() * 96
    }

    fn insert_or_update(
        &mut self,
        hash: u64,
        atoms: &[KeyAtom],
        cells: &[Cell],
        inputs: Vec<Cell>,
        can_spill: bool,
        cancel: &AtomicBool,
    ) -> Result<std::result::Result<(), Vec<Cell>>> {
        if let Some(idx) = self.find(hash, atoms)? {
            let agg_len = self.aggregates.len();
            let entry_states = &mut self.states[idx * agg_len..(idx + 1) * agg_len];
            let mut offset = 0usize;
            for (state, spec) in entry_states.iter_mut().zip(self.aggregates) {
                let count = spec.input_count();
                state.update_cell_slice(spec, &inputs[offset..offset + count], &self.time_zone)?;
                offset += count;
            }
            return Ok(Ok(()));
        }
        let fast_inputs: Vec<FastRowValue> = inputs.into_iter().map(FastRowValue::Cell).collect();
        match self.insert_new_fast(hash, atoms, cells, fast_inputs, can_spill, cancel)? {
            Ok(()) => Ok(Ok(())),
            Err(rejected) => Ok(Err(rejected
                .into_iter()
                .map(FastRowValue::into_cell)
                .collect())),
        }
    }

    fn drain_into_gather(
        self,
        group_empty_ok: bool,
        cancel: &AtomicBool,
        gather: &mut ChunkGather<'_>,
        sink: &mut dyn FnMut(DataChunk) -> Result<()>,
    ) -> Result<()> {
        drop(self.buckets);
        drop(self.bucket_ticket);
        drop(self.atoms);
        let agg_len = self.aggregates.len();
        if self.entries.is_empty() && group_empty_ok {
            let mut row = Vec::with_capacity(agg_len);
            for spec in self.aggregates {
                row.push(AggState::new(spec, self.budget)?.finish()?);
            }
            gather.push_cells(&row, cancel, sink)?;
        } else {
            let count = self.entries.len();
            let mut cell_iter = self.cells.into_iter();
            let mut state_iter = self.states.into_iter();
            let mut row = Vec::with_capacity(self.key_len + agg_len);
            for _ in 0..count {
                check_cancel(cancel)?;
                row.clear();
                for _ in 0..self.key_len {
                    row.push(cell_iter.next().unwrap());
                }
                for _ in 0..agg_len {
                    row.push(state_iter.next().unwrap().finish()?);
                }
                gather.push_cells(&row, cancel, sink)?;
            }
        }
        Ok(())
    }
}

pub(super) struct HashAggregateOp {
    pub(super) input: Box<PhysicalOp>,
    pub(super) group_by: Vec<BoundExpr>,
    pub(super) aggregates: Vec<AggregateSpec>,
    pub(super) output_schema: Schema,
}

impl HashAggregateOp {
    fn direct_counts(&self, exec: &ExecContext<'_, '_, '_>) -> Result<Option<Vec<i64>>> {
        if !self.group_by.is_empty() || self.aggregates.is_empty() {
            return Ok(None);
        }
        match self.input.as_ref() {
            PhysicalOp::ColumnScan(scan)
                if scan.predicate.is_none()
                    && scan.lookup.is_none()
                    && scan.prune.is_empty()
                    && scan.ivfflat_query.is_none()
                    && scan.fulltext_filter.is_none()
                    && !scan.include_row_key
                    && !exec.charge_candidate_scans
                    && exec.runtime_filters.filters_for(scan.scan_id).is_empty() =>
            {
                let columns = self
                    .aggregates
                    .iter()
                    .map(|spec| match spec {
                        AggregateSpec::CountAll => Some(None),
                        AggregateSpec::Count(BoundExpr::Slot { slot, .. }) => scan
                            .output_sources
                            .get(usize::from(slot.0))
                            .map(|&(_, column)| Some(column)),
                        _ => None,
                    })
                    .collect::<Option<Vec<_>>>();
                let Some(columns) = columns else {
                    return Ok(None);
                };
                let temporary = exec.view.temporary(&scan.table)?;
                let view = temporary.as_ref().unwrap_or(exec.view);
                let Ok(_scratch) = exec.budget.reserve(crate::types::MAX_SCAN) else {
                    return Ok(None);
                };
                exec.coordinator.borrow_mut().pause(|| {
                    view.parallel_count_with_budget(
                        &scan.table,
                        &scan.schema,
                        exec.cancel,
                        &columns,
                        exec.budget,
                    )
                })
            }
            PhysicalOp::Filter(FilterOp {
                input,
                predicate: BoundPredicate::Expr(_),
            }) if self
                .aggregates
                .iter()
                .all(|spec| matches!(spec, AggregateSpec::CountAll)) =>
            {
                let PhysicalOp::ColumnScan(scan) = input.as_ref() else {
                    return Ok(None);
                };
                if scan.predicate.is_some() || scan.lookup.is_some() || scan.include_row_key {
                    return Ok(None);
                }
                let (Some(filter), Some(context)) = (&scan.fulltext_filter, exec.eval_env.context)
                else {
                    return Ok(None);
                };
                let temporary = exec.view.temporary(&scan.table)?;
                let view = temporary.as_ref().unwrap_or(exec.view);
                Ok(
                    crate::fulltext::run_count(view, &scan.table, &scan.schema, filter, context)?
                        .map(|count| vec![count; self.aggregates.len()]),
                )
            }
            _ => Ok(None),
        }
    }

    fn encode_spill_row(
        group_cells: &[Cell],
        agg_inputs: &[Cell],
        out: &mut Vec<u8>,
    ) -> Result<()> {
        out.clear();
        for c in group_cells {
            spill::encode_cell(c, out)?;
        }
        for c in agg_inputs {
            spill::encode_cell(c, out)?;
        }
        Ok(())
    }

    fn execute(
        &self,
        exec: &ExecContext<'_, '_, '_>,
        sink: &mut dyn FnMut(DataChunk) -> Result<()>,
    ) -> Result<()> {
        if let Some(counts) = self.direct_counts(exec)? {
            let bytes = DataBatch::scan_allocation_bound(&self.output_schema, counts.len(), 1, 0)?;
            let ticket = exec.budget.reserve(bytes)?;
            let mut batch = DataBatch::new_empty(&self.output_schema, None)?;
            for (column, count) in counts.into_iter().enumerate() {
                batch.push_projected_exec_value(column, &Cell::Int(count))?;
            }
            batch.finish_projected_row();
            return sink(DataChunk::from_batch(batch, ticket)?);
        }
        let time_zone = exec
            .eval_env
            .context
            .map_or_else(crate::time_zone::TimeZone::utc, |c| c.time_zone.clone());
        let mut table = AggTable::new(
            self.group_by.len(),
            &self.aggregates,
            exec.budget,
            time_zone,
        )?;
        let hash_state = table.hash_state.clone();
        let mut partitions: Option<HashPartitions> = None;
        let can_spill = !self.group_by.is_empty();
        let mut rec_buf = Vec::new();
        let seed = 0x94d0_49bb_1331_11ebu64;

        let patterns = crate::like::Patterns::default();
        let agg_exec = exec.without_limit_stop();
        let total_agg_inputs: usize = self.aggregates.iter().map(AggregateSpec::input_count).sum();
        let mut fallback_group: Vec<Option<(KeyAtom, Cell)>> =
            (0..self.group_by.len()).map(|_| None).collect();
        let mut cells = Vec::with_capacity(self.group_by.len());
        let mut atoms = Vec::with_capacity(self.group_by.len());
        let mut spill_cells = Vec::with_capacity(total_agg_inputs);
        let mut agg_inputs = Vec::with_capacity(total_agg_inputs);
        let empty_group = self.group_by.is_empty();
        #[cfg(test)]
        let mut traced_batches = 0usize;
        #[cfg(test)]
        let mut traced_rows = 0usize;
        self.input.execute(&agg_exec, &mut |chunk| {
            check_cancel(exec.cancel)?;
            let count = chunk.selected().len();
            #[cfg(test)]
            {
                traced_batches += 1;
                traced_rows += count;
            }
            for row in 0..count {
                let physical = chunk.selected().get(row)? as usize;
                if empty_group {
                    if !table.entries.is_empty() {
                        table.update_existing_direct(
                            0,
                            &chunk,
                            physical,
                            &exec.eval_env,
                            exec.cancel,
                            &patterns,
                        )?;
                    } else {
                        agg_inputs.clear();
                        for spec in &self.aggregates {
                            AggState::push_inputs_fast(
                                spec,
                                &chunk,
                                physical,
                                &exec.eval_env,
                                exec.cancel,
                                &patterns,
                                &mut agg_inputs,
                            )?;
                        }
                        let hash = key_hash_refs(&hash_state, &[]);
                        let taken_inputs = std::mem::replace(
                            &mut agg_inputs,
                            Vec::with_capacity(total_agg_inputs),
                        );
                        let _ = table.insert_new_fast(
                            hash,
                            &[],
                            &[],
                            taken_inputs,
                            false,
                            exec.cancel,
                        )?;
                    }
                    continue;
                }
                fallback_group.fill(None);
                for (i, expr) in self.group_by.iter().enumerate() {
                    if !matches!(expr, BoundExpr::Slot { .. }) {
                        let cell = expr.row_with_env(
                            &chunk,
                            physical,
                            &exec.eval_env,
                            exec.cancel,
                            &patterns,
                        )?;
                        let atom = canonical_atom(&cell)?;
                        fallback_group[i] = Some((atom, cell));
                    }
                }
                let mut stack_refs: [KeyRef<'_>; 8] = std::array::from_fn(|_| KeyRef::Null);
                let mut heap_refs = Vec::new();
                let key_refs: &[KeyRef<'_>] = if self.group_by.len() <= stack_refs.len() {
                    for (i, expr) in self.group_by.iter().enumerate() {
                        stack_refs[i] = match expr {
                            BoundExpr::Slot { slot, .. } => KeyRef::from_batch_value(
                                chunk
                                    .columns()
                                    .get(slot.0 as usize)
                                    .ok_or_else(|| bad("invalid group slot"))?
                                    .value(physical)?,
                            )?,
                            _ => KeyRef::from_atom(&fallback_group[i].as_ref().unwrap().0),
                        };
                    }
                    &stack_refs[..self.group_by.len()]
                } else {
                    heap_refs.reserve_exact(self.group_by.len());
                    for (i, expr) in self.group_by.iter().enumerate() {
                        let kr = match expr {
                            BoundExpr::Slot { slot, .. } => KeyRef::from_batch_value(
                                chunk
                                    .columns()
                                    .get(slot.0 as usize)
                                    .ok_or_else(|| bad("invalid group slot"))?
                                    .value(physical)?,
                            )?,
                            _ => KeyRef::from_atom(&fallback_group[i].as_ref().unwrap().0),
                        };
                        heap_refs.push(kr);
                    }
                    &heap_refs
                };
                let hash = key_hash_refs(&hash_state, key_refs);
                if let Some(idx) = table.find_refs(hash, key_refs) {
                    table.update_existing_direct(
                        idx,
                        &chunk,
                        physical,
                        &exec.eval_env,
                        exec.cancel,
                        &patterns,
                    )?;
                    continue;
                }
                agg_inputs.clear();
                for spec in &self.aggregates {
                    AggState::push_inputs_fast(
                        spec,
                        &chunk,
                        physical,
                        &exec.eval_env,
                        exec.cancel,
                        &patterns,
                        &mut agg_inputs,
                    )?;
                }
                cells.clear();
                atoms.clear();
                for kr in key_refs {
                    atoms.push(kr.to_atom());
                }
                for (i, expr) in self.group_by.iter().enumerate() {
                    if let Some((_, cell)) = fallback_group[i].take() {
                        cells.push(cell);
                    } else {
                        let BoundExpr::Slot { slot, .. } = expr else {
                            unreachable!()
                        };
                        cells.push(
                            chunk.columns()[slot.0 as usize]
                                .value(physical)?
                                .into_cell(),
                        );
                    }
                }
                let allow_spill = can_spill && partitions.is_none();
                let taken_inputs =
                    std::mem::replace(&mut agg_inputs, Vec::with_capacity(total_agg_inputs));
                if let Err(unapplied) = table.insert_new_fast(
                    hash,
                    &atoms,
                    &cells,
                    taken_inputs,
                    can_spill,
                    exec.cancel,
                )? {
                    if allow_spill {
                        partitions = Some(HashPartitions::new("mors-exec-agg", PARTITIONS)?);
                    }
                    let parts = partitions.as_mut().unwrap();
                    spill_cells.clear();
                    spill_cells.extend(unapplied.into_iter().map(FastRowValue::into_cell));
                    Self::encode_spill_row(&cells, &spill_cells, &mut rec_buf)?;
                    let p = ((hash ^ seed) as usize) % parts.partition_count();
                    parts.write_record(p, &rec_buf)?;
                }
            }
            Ok(())
        })?;
        #[cfg(test)]
        {
            crate::aggregate::core::GROUP_BATCH_TRACE
                .with(|trace| trace.set((traced_batches, traced_rows)));
            if !self.aggregates.is_empty() {
                crate::aggregate::FIXED_DECIMAL_BATCH_TRACE
                    .with(|trace| trace.set((traced_batches, traced_rows)));
            }
            crate::exec_guard::record_batch_agg_batches(traced_batches);
        }

        let mut gather = ChunkGather::new(self.output_schema.clone(), exec.budget);
        let group_empty_ok = self.group_by.is_empty() && partitions.is_none();
        table.drain_into_gather(group_empty_ok, exec.cancel, &mut gather, sink)?;

        if let Some(mut parts) = partitions {
            parts.finish_writers()?;
            #[cfg(test)]
            {
                let limit = crate::sort::TEST_SORT_SPILL_LIMIT.with(std::cell::Cell::get);
                if limit < usize::MAX && parts.total_bytes() > limit {
                    return Err(Error::resource("distinct spill limit exceeded"));
                }
            }
            #[cfg(test)]
            crate::sort::TEST_SORT_SPILLED.with(|cell| cell.set(true));
            exec.stats
                .spill_partitions
                .fetch_add(parts.non_empty_partitions() as u64, AtomicOrdering::Relaxed);
            exec.stats
                .spill_bytes
                .fetch_add(parts.total_bytes() as u64, AtomicOrdering::Relaxed);
            for p in 0..parts.partition_count() {
                check_cancel(exec.cancel)?;
                if let Some(reader) = parts.open_partition(p)? {
                    self.execute_partition(reader, 0, exec, &mut gather, sink)?;
                }
                parts.remove_partition(p);
            }
        }
        gather.flush(exec.cancel, sink)
    }

    fn execute_partition(
        &self,
        mut reader: std::io::BufReader<std::fs::File>,
        depth: usize,
        exec: &ExecContext<'_, '_, '_>,
        gather: &mut ChunkGather<'_>,
        sink: &mut dyn FnMut(DataChunk) -> Result<()>,
    ) -> Result<()> {
        let time_zone = exec
            .eval_env
            .context
            .map_or_else(crate::time_zone::TimeZone::utc, |c| c.time_zone.clone());
        let mut table = AggTable::new(
            self.group_by.len(),
            &self.aggregates,
            exec.budget,
            time_zone,
        )?;
        let hash_state = table.hash_state.clone();
        let mut sub_parts: Option<HashPartitions> = None;
        let mut rec = Vec::new();
        let mut cells = Vec::with_capacity(self.group_by.len());
        let mut atoms = Vec::with_capacity(self.group_by.len());
        let total_agg_inputs: usize = self.aggregates.iter().map(AggregateSpec::input_count).sum();
        let seed = 0xbf58_476d_1ce4_e5b9u64.wrapping_add(depth as u64);

        while read_record(&mut reader, &mut rec)? {
            check_cancel(exec.cancel)?;
            let mut cur = spill::Cursor::new(&rec);
            cells.clear();
            atoms.clear();
            for _ in 0..self.group_by.len() {
                let c = cur.decode_cell()?;
                atoms.push(canonical_atom(&c)?);
                cells.push(c);
            }
            let mut agg_inputs = Vec::with_capacity(total_agg_inputs);
            for _ in 0..total_agg_inputs {
                agg_inputs.push(cur.decode_cell()?);
            }
            let hash = key_hash(&hash_state, &atoms);
            let can_spill = depth < MAX_SPILL_DEPTH;
            if let Err(_unapplied) =
                table.insert_or_update(hash, &atoms, &cells, agg_inputs, can_spill, exec.cancel)?
            {
                if sub_parts.is_none() {
                    sub_parts = Some(HashPartitions::new("mors-exec-agg-r", PARTITIONS)?);
                }
                let parts = sub_parts.as_mut().unwrap();
                let p = ((hash ^ seed) as usize) % parts.partition_count();
                parts.write_record(p, &rec)?;
            }
        }
        drop(reader);

        table.drain_into_gather(false, exec.cancel, gather, sink)?;
        if let Some(mut parts) = sub_parts {
            parts.finish_writers()?;
            #[cfg(test)]
            crate::sort::TEST_SORT_SPILLED.with(|cell| cell.set(true));
            exec.stats
                .spill_partitions
                .fetch_add(parts.non_empty_partitions() as u64, AtomicOrdering::Relaxed);
            exec.stats
                .spill_bytes
                .fetch_add(parts.total_bytes() as u64, AtomicOrdering::Relaxed);
            for p in 0..parts.partition_count() {
                check_cancel(exec.cancel)?;
                if let Some(sub_reader) = parts.open_partition(p)? {
                    self.execute_partition(sub_reader, depth + 1, exec, gather, sink)?;
                }
                parts.remove_partition(p);
            }
        }
        Ok(())
    }
}

pub(super) struct WindowOp {
    pub(super) input: Box<PhysicalOp>,
    pub(super) plan: super::window::WindowPlan,
    pub(super) output_schema: Schema,
}

impl WindowOp {
    fn execute(
        &self,
        exec: &ExecContext<'_, '_, '_>,
        sink: &mut dyn FnMut(DataChunk) -> Result<()>,
    ) -> Result<()> {
        self.plan
            .execute(&self.input, &self.output_schema, exec, sink)
    }
}

pub(super) struct SortOp {
    pub(super) input: Box<PhysicalOp>,
    pub(super) keys: Vec<(BoundExpr, SortDirection)>,
    pub(super) limit: Option<usize>,
    pub(super) offset: usize,
    pub(super) output_schema: Schema,
}

fn compare_sort_key_slices(
    left: &[Cell],
    right: &[Cell],
    specs: &[(BoundExpr, SortDirection)],
) -> Result<std::cmp::Ordering> {
    for ((a, (_, direction)), b) in left.iter().zip(specs).zip(right) {
        let order = compare_sort_values(a, b, *direction)?;
        if order != std::cmp::Ordering::Equal {
            return Ok(order);
        }
    }
    Ok(std::cmp::Ordering::Equal)
}

impl SortOp {
    fn execute(
        &self,
        exec: &ExecContext<'_, '_, '_>,
        sink: &mut dyn FnMut(DataChunk) -> Result<()>,
    ) -> Result<()> {
        let input_exec = exec.without_limit_stop();
        if self.limit == Some(0) {
            self.input.execute(&input_exec, &mut |_| Ok(()))?;
            return Ok(());
        }
        if let Some(limit) = self.limit {
            let keep = self.offset.saturating_add(limit);
            if keep <= TOPN_HEAP_LIMIT {
                return self.execute_topn(keep, &input_exec, sink);
            }
        }
        self.execute_full_or_spill(&input_exec, sink)
    }

    fn execute_topn(
        &self,
        keep: usize,
        exec: &ExecContext<'_, '_, '_>,
        sink: &mut dyn FnMut(DataChunk) -> Result<()>,
    ) -> Result<()> {
        // Same container/heap as the scalar TOP operator: equal keys do not
        // take a sequence tie-break, so Init/Fix/Pop decide which duplicates
        // stay and the order they come out.
        struct TopEntry {
            keys: Vec<Cell>,
            row: Vec<Cell>,
            _ticket: Reservation,
        }

        let compare_error = std::cell::RefCell::new(None);
        let cmp = |left: &TopEntry, right: &TopEntry| match compare_sort_key_slices(
            &left.keys,
            &right.keys,
            &self.keys,
        ) {
            Ok(order) => order,
            Err(err) => {
                if compare_error.borrow().is_none() {
                    *compare_error.borrow_mut() = Some(err);
                }
                std::cmp::Ordering::Equal
            }
        };
        let mut top: Vec<TopEntry> = Vec::new();
        let patterns = crate::like::Patterns::default();
        self.input.execute(exec, &mut |chunk| {
            let count = chunk.selected().len();
            let width = chunk.columns().len();
            for row_idx in 0..count {
                check_cancel(exec.cancel)?;
                let physical = chunk.selected().get(row_idx)? as usize;
                let mut keys = Vec::with_capacity(self.keys.len());
                for (expr, _) in &self.keys {
                    keys.push(expr.row_with_env(
                        &chunk,
                        physical,
                        &exec.eval_env,
                        exec.cancel,
                        &patterns,
                    )?);
                }
                if top.len() == keep
                    && !compare_sort_key_slices(&keys, &top[0].keys, &self.keys)?.is_lt()
                {
                    continue;
                }
                let mut row = Vec::with_capacity(width);
                let mut payload_bytes = 64usize;
                for col in 0..width {
                    let cell = chunk.value(SlotId(col as u16), row_idx)?.into_cell();
                    payload_bytes += match &cell {
                        Cell::Text(s) | Cell::Decimal(s) | Cell::Date(s) => s.len() + 24,
                        _ => 24,
                    };
                    row.push(cell);
                }
                let ticket = exec.budget.reserve(payload_bytes)?;
                let item = TopEntry {
                    keys,
                    row,
                    _ticket: ticket,
                };
                if top.len() < keep {
                    top.push(item);
                    if top.len() == keep {
                        crate::sort::top_heap_init(&mut top, &cmp);
                    }
                } else {
                    top[0] = item;
                    crate::sort::top_heap_fix(&mut top, 0, &cmp);
                }
            }
            Ok(())
        })?;
        if let Some(error) = compare_error.borrow_mut().take() {
            return Err(error);
        }
        if top.len() < keep {
            crate::sort::top_heap_init(&mut top, &cmp);
        }
        let mut sorted = Vec::with_capacity(top.len());
        while !top.is_empty() {
            sorted.push(crate::sort::top_heap_pop(&mut top, &cmp));
        }
        sorted.reverse();
        if let Some(error) = compare_error.borrow_mut().take() {
            return Err(error);
        }
        let start = self.offset.min(sorted.len());
        let mut gather = ChunkGather::new(self.output_schema.clone(), exec.budget);
        for entry in sorted.into_iter().skip(start) {
            check_cancel(exec.cancel)?;
            gather.push_cells(&entry.row, exec.cancel, sink)?;
        }
        gather.flush(exec.cancel, sink)
    }

    fn execute_full_or_spill(
        &self,
        exec: &ExecContext<'_, '_, '_>,
        sink: &mut dyn FnMut(DataChunk) -> Result<()>,
    ) -> Result<()> {
        struct SortEntry {
            keys: Vec<Cell>,
            row: Vec<Cell>,
            bytes: usize,
            _ticket: Reservation,
        }

        let sort_entries = |entries: &mut Vec<SortEntry>| -> Result<()> {
            let mut sort_error: Option<Error> = None;
            entries.sort_by(|left, right| {
                if sort_error.is_some() {
                    return std::cmp::Ordering::Equal;
                }
                match compare_sort_key_slices(&left.keys, &right.keys, &self.keys) {
                    Ok(order) => order,
                    Err(err) => {
                        sort_error = Some(err);
                        std::cmp::Ordering::Equal
                    }
                }
            });
            if let Some(error) = sort_error {
                return Err(error);
            }
            Ok(())
        };

        let mut entries: Vec<SortEntry> = Vec::new();
        let mut buffered_bytes = 0usize;
        let mut vec_ticket = exec.budget.reserve(0)?;
        let mut runs: Option<ExternalSortRuns> = None;
        let threshold = sort_spill_threshold();

        let patterns = crate::like::Patterns::default();
        self.input.execute(exec, &mut |chunk| {
            let count = chunk.selected().len();
            let width = chunk.columns().len();
            for row_idx in 0..count {
                check_cancel(exec.cancel)?;
                let physical = chunk.selected().get(row_idx)? as usize;
                let mut keys = Vec::with_capacity(self.keys.len());
                for (expr, _) in &self.keys {
                    keys.push(expr.row_with_env(
                        &chunk,
                        physical,
                        &exec.eval_env,
                        exec.cancel,
                        &patterns,
                    )?);
                }
                let mut row = Vec::with_capacity(width);
                let mut payload_bytes = 64usize;
                for col in 0..width {
                    let cell = chunk.value(SlotId(col as u16), row_idx)?.into_cell();
                    payload_bytes += match &cell {
                        Cell::Text(s) | Cell::Decimal(s) | Cell::Date(s) => s.len() + 24,
                        _ => 24,
                    };
                    row.push(cell);
                }

                if buffered_bytes >= threshold || exec.budget.available() < SORT_HEADROOM_BYTES {
                    sort_entries(&mut entries)?;
                    if runs.is_none() {
                        runs = Some(ExternalSortRuns::new()?);
                    }
                    let drained: Vec<_> = entries.drain(..).map(|e| (e.keys, e.row)).collect();
                    vec_ticket = exec.budget.reserve(0)?;
                    buffered_bytes = 0;
                    runs.as_mut().unwrap().write_run(drained)?;
                    #[cfg(test)]
                    crate::execute::physical::TEST_SORT_RUN_HOOK.with(|hook| {
                        if let Some(hook) = hook.borrow().as_ref() {
                            hook();
                        }
                    });
                }

                if entries.len() == entries.capacity() {
                    let next_cap = (entries.capacity() * 2).max(32);
                    vec_ticket = exec
                        .budget
                        .reserve(next_cap * std::mem::size_of::<SortEntry>())?;
                }
                let ticket = exec.budget.reserve(payload_bytes)?;
                buffered_bytes = buffered_bytes.saturating_add(payload_bytes);
                entries.push(SortEntry {
                    keys,
                    row,
                    bytes: payload_bytes,
                    _ticket: ticket,
                });
            }
            Ok(())
        })?;

        sort_entries(&mut entries)?;
        if let Some(mut external) = runs {
            if !entries.is_empty() {
                let drained: Vec<_> = entries.drain(..).map(|e| (e.keys, e.row)).collect();
                drop(vec_ticket);
                external.write_run(drained)?;
            } else {
                drop(vec_ticket);
            }
            #[cfg(test)]
            crate::sort::TEST_SORT_SPILLED.with(|cell| cell.set(true));
            exec.stats
                .spill_partitions
                .fetch_add(external.run_count() as u64, AtomicOrdering::Relaxed);
            exec.stats
                .spill_bytes
                .fetch_add(external.total_bytes() as u64, AtomicOrdering::Relaxed);

            let directions: Vec<SortDirection> = self.keys.iter().map(|(_, d)| *d).collect();
            let mut gather = ChunkGather::new(self.output_schema.clone(), exec.budget);
            let mut seen = 0usize;
            let mut emitted = 0usize;
            let limit = self.limit.unwrap_or(usize::MAX);
            external.merge_into(&directions, exec.cancel, |row| {
                if seen < self.offset {
                    seen += 1;
                    return Ok(());
                }
                if emitted >= limit {
                    return Ok(());
                }
                emitted += 1;
                gather.push_cells(row, exec.cancel, sink)
            })?;
            return gather.flush(exec.cancel, sink);
        }

        let start = self.offset.min(entries.len());
        let end = self.limit.map_or(entries.len(), |limit| {
            start.saturating_add(limit).min(entries.len())
        });
        let mut gather = ChunkGather::new(self.output_schema.clone(), exec.budget);
        for entry in entries.drain(start..end) {
            check_cancel(exec.cancel)?;
            let _ = entry.bytes;
            gather.push_cells(&entry.row, exec.cancel, sink)?;
        }
        drop(entries);
        drop(vec_ticket);
        gather.flush(exec.cancel, sink)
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::Engine;
    use crate::execute::route::TEST_PARENT_BUDGET;
    use crate::kv::ReadableDatabase;
    use crate::storage::{
        column_layout::{SealBudget, try_auto_seal_table},
        column_mvcc::CommitOutcome,
    };

    static TEST_SPILL_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    struct S2aTestGuards {
        dir: std::path::PathBuf,
        _spill_lock: std::sync::MutexGuard<'static, ()>,
    }

    impl S2aTestGuards {
        fn new(tag: &str, parent_limit: usize) -> (Self, Budget) {
            let lock = TEST_SPILL_LOCK.lock().unwrap_or_else(|e| e.into_inner());
            let parent = Budget::new(parent_limit);
            TEST_PARENT_BUDGET.with(|slot| *slot.borrow_mut() = Some(parent.clone()));
            let dir = std::env::temp_dir().join(format!(
                "mors-s2a-{tag}-{}-{}",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_nanos()
            ));
            let _ = std::fs::remove_dir_all(&dir);
            (
                Self {
                    dir,
                    _spill_lock: lock,
                },
                parent,
            )
        }
    }

    impl Drop for S2aTestGuards {
        fn drop(&mut self) {
            TEST_PARENT_BUDGET.with(|slot| *slot.borrow_mut() = None);
            spill::TEST_FORCE_JOIN_SPILL_BYTES.set(None);
            spill::TEST_FORCE_AGG_SPILL_BYTES.set(None);
            spill::TEST_FORCE_SORT_SPILL_BYTES.set(None);
            spill::TEST_SPILL_CAP.set(None);
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    fn exec(session: &mut crate::engine::Session, sql: &str) -> Reply {
        session
            .execute(sql, &[], false)
            .unwrap_or_else(|e| panic!("{sql}: {} ({})", e.message, e.code))
    }

    fn seal_blocks(engine: &Engine, table: &str, rows_per_block: usize) {
        let db = engine.test_db();
        let snapshot = db.begin_read().unwrap();
        let view = View::Read(&snapshot, 0, None);
        let _access = view.column_access();
        let schema = view.schema(table).unwrap();
        let tid = schema.id.unwrap();
        let pk = schema.primary.clone();
        drop(_access);
        drop(snapshot);
        loop {
            match try_auto_seal_table(
                db,
                0,
                tid,
                &pk,
                1,
                16 * 1024 * 1024,
                SealBudget {
                    max_rows: rows_per_block,
                    max_bytes: 16 * 1024 * 1024,
                    max_blocks: 256,
                },
            )
            .unwrap()
            {
                Some(CommitOutcome::Committed(_)) => continue,
                None => break,
                _ => panic!("unexpected seal outcome"),
            }
        }
    }

    fn assert_physical_algorithms_agree(session: &mut crate::engine::Session, sql: &str) {
        let baseline = spill::TEST_FORCE_JOIN_SPILL_BYTES.with(|join| {
            let previous_join = join.replace(None);
            let previous_agg = spill::TEST_FORCE_AGG_SPILL_BYTES.replace(None);
            let previous_sort = spill::TEST_FORCE_SORT_SPILL_BYTES.replace(None);
            let actual = {
                let _knobs = crate::exec_guard::with_knobs(crate::exec_guard::ExecutionKnobs {
                    disable_block_pruning: true,
                    disable_runtime_filter: true,
                    disable_batch_aggregate: true,
                    ..Default::default()
                });
                exec(session, sql)
            };
            join.set(previous_join);
            spill::TEST_FORCE_AGG_SPILL_BYTES.set(previous_agg);
            spill::TEST_FORCE_SORT_SPILL_BYTES.set(previous_sort);
            actual
        });
        crate::exec_guard::clear_physical_select_count();
        let actual = exec(session, sql);
        assert_eq!(crate::exec_guard::physical_select_count(), 1, "{sql}");
        assert_eq!(actual.rows, baseline.rows, "{sql}");
    }

    #[test]
    fn s2a_cold_block_zonemap_pruning_and_hot_overlay_parity() {
        let (guard, parent) = S2aTestGuards::new("zm", 64 * 1024 * 1024);
        let engine = Engine::open(&guard.dir).unwrap();
        engine.stop_column_maintenance_for_test();
        let mut session = engine.session();

        exec(
            &mut session,
            "CREATE TABLE items (id INT PRIMARY KEY, dt DATE, tag VARCHAR(16), amt DECIMAL(10,2))",
        );
        let mut vals = Vec::new();
        for i in 1..=40 {
            let dt = if i <= 20 { "1995-01-10" } else { "1996-06-15" };
            let tag = if i % 2 == 0 { "EVEN" } else { "ODD" };
            vals.push(format!("({i}, '{dt}', '{tag}', {}.25)", i * 10));
        }
        exec(
            &mut session,
            &format!("INSERT INTO items VALUES {}", vals.join(",")),
        );
        seal_blocks(&engine, "default.items", 5);
        // Update one cold row so its new value moves into hot overlay while old cold version stays covered.
        exec(
            &mut session,
            "UPDATE items SET dt = '1994-12-01' WHERE id = 35",
        );
        exec(
            &mut session,
            "INSERT INTO items VALUES (41, '1995-02-01', 'EVEN', 99.50)",
        );

        assert_physical_algorithms_agree(
            &mut session,
            "SELECT tag, COUNT(*), SUM(amt) FROM items WHERE dt < DATE '1995-06-01' GROUP BY tag ORDER BY tag",
        );

        // Verify ScanSource actually prunes the 1996 cold blocks when scanning with ScanSpec::prune.
        let db = engine.test_db();
        let snapshot = db.begin_read().unwrap();
        let view = View::Read(&snapshot, 0, None);
        let cancel = AtomicBool::new(false);
        let mut pruned = 0u64;
        let spec = ScanSpec {
            batch_rows: 1024,
            prune: vec![(1, PruneOp::Lt(Cell::Date("1995-06-01".into())))],
        };
        view.with_scan("default.items", &spec, &parent, &cancel, |source| {
            source.for_each_morsel(&cancel, |_| Ok(true))?;
            pruned = source.metrics().cold_blocks_pruned;
            Ok(())
        })
        .unwrap();
        assert!(
            pruned >= 3,
            "expected >= 3 pruned cold blocks, got {pruned}"
        );
        assert_eq!(parent.used(), 0);
        drop(snapshot);
        drop(session);
        drop(engine);
    }

    #[test]
    fn s2a_runtime_filter_pushdown_and_empty_short_circuit_parity() {
        let (guard, parent) = S2aTestGuards::new("rf", 64 * 1024 * 1024);
        let engine = Engine::open(&guard.dir).unwrap();
        engine.stop_column_maintenance_for_test();
        let mut session = engine.session();

        exec(
            &mut session,
            "CREATE TABLE dim (id INT PRIMARY KEY, grp VARCHAR(16))",
        );
        exec(
            &mut session,
            "CREATE TABLE mid (id INT PRIMARY KEY, dim_id INT, tag INT)",
        );
        exec(
            &mut session,
            "CREATE TABLE fact (id INT PRIMARY KEY, mid_id INT, val DECIMAL(10,2))",
        );
        exec(
            &mut session,
            "INSERT INTO dim VALUES (1,'KEEP'),(2,'DROP'),(3,'DROP'),(4,'DROP')",
        );
        let mut mid_vals = Vec::new();
        for i in 1..=20 {
            mid_vals.push(format!("({i}, {}, {})", ((i - 1) % 4) + 1, i * 10));
        }
        exec(
            &mut session,
            &format!("INSERT INTO mid VALUES {}", mid_vals.join(",")),
        );
        let mut fact_vals = Vec::new();
        for i in 1..=80 {
            fact_vals.push(format!("({i}, {}, {}.50)", ((i - 1) % 20) + 1, i));
        }
        exec(
            &mut session,
            &format!("INSERT INTO fact VALUES {}", fact_vals.join(",")),
        );
        seal_blocks(&engine, "default.dim", 2);
        seal_blocks(&engine, "default.mid", 5);
        seal_blocks(&engine, "default.fact", 10);

        assert_physical_algorithms_agree(
            &mut session,
            "SELECT f.mid_id, SUM(f.val), COUNT(*) \
             FROM dim d, mid m, fact f \
             WHERE d.id = m.dim_id AND m.id = f.mid_id AND d.grp = 'KEEP' \
             GROUP BY f.mid_id ORDER BY f.mid_id LIMIT 10",
        );
        // Empty build short-circuit check
        assert_physical_algorithms_agree(
            &mut session,
            "SELECT f.id, m.tag FROM dim d, mid m, fact f \
             WHERE d.id = m.dim_id AND m.id = f.mid_id AND d.grp = 'NONE' ORDER BY f.id",
        );
        assert_eq!(spill::spill_used_bytes(), 0);
        assert_eq!(parent.used(), 0);
    }

    #[test]
    fn s2a_forced_join_agg_sort_spill_parity_and_cleanup() {
        let (guard, parent) = S2aTestGuards::new("spill", 64 * 1024 * 1024);
        let engine = Engine::open(&guard.dir).unwrap();
        engine.stop_column_maintenance_for_test();
        let mut session = engine.session();

        exec(
            &mut session,
            "CREATE TABLE b (id INT PRIMARY KEY, tag VARCHAR(16))",
        );
        exec(
            &mut session,
            "CREATE TABLE p (id INT PRIMARY KEY, bid INT, dt DATE, price DECIMAL(10,2), disc DECIMAL(4,2))",
        );
        let mut b_vals = Vec::new();
        for i in 1..=60 {
            b_vals.push(format!("({i}, 'g{}')", i % 15));
        }
        exec(
            &mut session,
            &format!("INSERT INTO b VALUES {}", b_vals.join(",")),
        );

        let mut p_vals = Vec::new();
        for i in 1..=240 {
            let dt = if i % 2 == 0 {
                "1995-03-01"
            } else {
                "1996-01-01"
            };
            let sign = if i % 7 == 0 { "-" } else { "" };
            p_vals.push(format!(
                "({i}, {}, '{dt}', {sign}{}.25, 0.10)",
                ((i - 1) % 60) + 1,
                i
            ));
        }
        exec(
            &mut session,
            &format!("INSERT INTO p VALUES {}", p_vals.join(",")),
        );
        // Force spill at tiny thresholds (256 B) for Join, HashAggregate, and Sort!
        spill::TEST_FORCE_JOIN_SPILL_BYTES.set(Some(256));
        spill::TEST_FORCE_AGG_SPILL_BYTES.set(Some(256));
        spill::TEST_FORCE_SORT_SPILL_BYTES.set(Some(256));

        // TopN bounded heap + Join spill + Agg spill
        assert_physical_algorithms_agree(
            &mut session,
            "SELECT b.id, b.tag, p.dt, SUM(p.price * (1 - p.disc)) AS rev, MIN(p.price), MAX(p.price), COUNT(*) \
             FROM b INNER JOIN p ON b.id = p.bid \
             WHERE p.dt <= DATE '1996-01-01' \
             GROUP BY b.id, b.tag, p.dt \
             ORDER BY rev DESC, b.id ASC LIMIT 7 OFFSET 2",
        );

        // Full external sort spill (no LIMIT -> unbounded ORDER BY)
        assert_physical_algorithms_agree(
            &mut session,
            "SELECT b.tag, SUM(p.price) AS total \
             FROM b INNER JOIN p ON b.id = p.bid \
             GROUP BY b.tag ORDER BY total DESC, b.tag ASC",
        );

        assert_eq!(spill::spill_used_bytes(), 0);
        assert_eq!(parent.used(), 0);
    }

    #[test]
    fn s2a_spill_cap_exceeded_returns_resource_error_without_leak() {
        let (guard, parent) = S2aTestGuards::new("cap", 64 * 1024 * 1024);
        let engine = Engine::open(&guard.dir).unwrap();
        engine.stop_column_maintenance_for_test();
        let mut session = engine.session();

        exec(&mut session, "CREATE TABLE l (id INT PRIMARY KEY, k INT)");
        exec(
            &mut session,
            "CREATE TABLE r (id INT PRIMARY KEY, k INT, pad VARCHAR(64))",
        );
        let mut l_vals = Vec::new();
        let mut r_vals = Vec::new();
        for i in 1..=40 {
            l_vals.push(format!("({i}, {i})"));
            r_vals.push(format!(
                "({i}, {i}, 'payload-padding-for-spill-budget-cap-{i}')"
            ));
        }
        exec(
            &mut session,
            &format!("INSERT INTO l VALUES {}", l_vals.join(",")),
        );
        exec(
            &mut session,
            &format!("INSERT INTO r VALUES {}", r_vals.join(",")),
        );

        spill::TEST_FORCE_JOIN_SPILL_BYTES.set(Some(128));
        spill::TEST_SPILL_CAP.set(Some(128));

        let err = session
            .execute(
                "SELECT l.id, r.pad FROM l INNER JOIN r ON l.k = r.k",
                &[],
                false,
            )
            .unwrap_err();
        assert!(
            err.message.contains("spill budget"),
            "unexpected error: {} ({})",
            err.message,
            err.code
        );
        assert_eq!(spill::spill_used_bytes(), 0);
        assert_eq!(parent.used(), 0);
    }
}
