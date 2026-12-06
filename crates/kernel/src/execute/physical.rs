//! Composable vectorized physical operator tree over DataChunk, Budget, and external spill.
use std::cell::RefCell;
use std::collections::{BinaryHeap, HashSet};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, AtomicU64, Ordering as AtomicOrdering},
    mpsc::{SyncSender, sync_channel},
};

use super::{
    Flow,
    aggregate::DecimalSum,
    expression::{
        BoundExpr, BoundPredicate, EvalEnv, ExprScratch, FastRowValue, KeyAtom, KeyRef,
        SubquerySet, canonical_atom,
    },
    join::{CompactHashTable, KeyLayout, Probe, ProbeState},
    scheduler::Coordinator,
    spill::{self, ExternalSortRuns, HashPartitions, PARTITIONS, read_record},
};
use crate::{
    batch::{
        BatchValue, DataBatch, DataChunk, SelectionVector, SlotId,
        lease::{Budget, Reservation},
    },
    query::ParallelPredicate,
    sort::{SortDirection, compare_sort_values},
    storage::{
        View,
        column_engine_read::{ColdScanBlock, ColumnMask, Morsel, PruneOp, ScanSource, ScanSpec},
    },
    types::{Cell, Error, Kind, Reply, Result, Schema, bad, check_cancel},
};

const CHUNK_ROWS: usize = 1024;
const JOIN_SPILL_THRESHOLD_BYTES: usize = 24 * 1024 * 1024;
const JOIN_HEADROOM_BYTES: usize = 16 * 1024 * 1024;
const AGG_SPILL_THRESHOLD_BYTES: usize = 20 * 1024 * 1024;
const AGG_HEADROOM_BYTES: usize = 16 * 1024 * 1024;
const SORT_SPILL_THRESHOLD_BYTES: usize = 12 * 1024 * 1024;
const SORT_HEADROOM_BYTES: usize = 10 * 1024 * 1024;
const TOPN_HEAP_LIMIT: usize = 16_384;
const MAX_SPILL_DEPTH: usize = 3;
const RF_BLOOM_WORDS: usize = 32 * 1024;
const RF_BLOOM_MAX_ROWS: usize = 524_288;

fn join_spill_threshold() -> usize {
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
    AGG_SPILL_THRESHOLD_BYTES
}

fn sort_spill_threshold() -> usize {
    #[cfg(test)]
    if let Some(limit) = spill::TEST_FORCE_SORT_SPILL_BYTES.get() {
        return limit;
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
    pub(super) zm_pruned_blocks: AtomicU64,
    pub(super) rf_pruned_rows: AtomicU64,
    pub(super) spill_partitions: AtomicU64,
    pub(super) spill_bytes: AtomicU64,
    pub(super) workers_used: AtomicU64,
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

pub(super) struct ExecContext<'a, 'b, 'c> {
    pub(super) view: &'a View<'a>,
    pub(super) budget: &'a Budget,
    pub(super) cancel: &'a AtomicBool,
    pub(super) coordinator: &'b RefCell<&'b mut Coordinator<'c>>,
    pub(super) stats: &'a ExecutionStats,
    pub(super) runtime_filters: &'a RuntimeFilterTable,
    pub(super) eval_env: EvalEnv<'a>,
    pub(super) limit_stop: Option<&'a AtomicBool>,
}

impl<'a, 'b, 'c> ExecContext<'a, 'b, 'c> {
    fn without_limit_stop(&self) -> ExecContext<'_, 'b, 'c> {
        ExecContext {
            view: self.view,
            budget: self.budget,
            cancel: self.cancel,
            coordinator: self.coordinator,
            stats: self.stats,
            runtime_filters: self.runtime_filters,
            eval_env: self.eval_env,
            limit_stop: None,
        }
    }

    fn with_limit_stop<'s>(&'s self, limit_stop: &'s AtomicBool) -> ExecContext<'s, 'b, 'c> {
        ExecContext {
            view: self.view,
            budget: self.budget,
            cancel: self.cancel,
            coordinator: self.coordinator,
            stats: self.stats,
            runtime_filters: self.runtime_filters,
            eval_env: self.eval_env,
            limit_stop: Some(limit_stop),
        }
    }
}

pub(super) struct PhysicalPlan {
    pub(super) root: PhysicalOp,
    pub(super) output_width: usize,
    pub(super) scalar_subqueries: Vec<PhysicalPlan>,
    pub(super) in_subqueries: Vec<PhysicalPlan>,
    pub(super) division_by_zero_is_error: bool,
}

impl PhysicalPlan {
    fn eval_subqueries<'b, 'c>(
        &self,
        view: &View<'_>,
        budget: &Budget,
        cancel: &AtomicBool,
        coordinator: &'b RefCell<&'b mut Coordinator<'c>>,
        stats: &ExecutionStats,
    ) -> Result<(Vec<Cell>, Vec<SubquerySet>)> {
        let mut scalar_values = Vec::with_capacity(self.scalar_subqueries.len());
        for sub in &self.scalar_subqueries {
            scalar_values.push(sub.evaluate_scalar(view, budget, cancel, coordinator, stats)?);
        }
        let mut in_sets = Vec::with_capacity(self.in_subqueries.len());
        for sub in &self.in_subqueries {
            in_sets.push(sub.evaluate_in_list(view, budget, cancel, coordinator, stats)?);
        }
        Ok((scalar_values, in_sets))
    }

    fn evaluate_scalar<'b, 'c>(
        &self,
        view: &View<'_>,
        budget: &Budget,
        cancel: &AtomicBool,
        coordinator: &'b RefCell<&'b mut Coordinator<'c>>,
        stats: &ExecutionStats,
    ) -> Result<Cell> {
        if self.output_width != 1 {
            return Err(Error::new(
                1241,
                "21000",
                "Operand should contain 1 column(s)",
            ));
        }
        let (scalar_values, in_sets) =
            self.eval_subqueries(view, budget, cancel, coordinator, stats)?;
        let runtime_filters = RuntimeFilterTable::new();
        let exec = ExecContext {
            view,
            budget,
            cancel,
            coordinator,
            stats,
            runtime_filters: &runtime_filters,
            eval_env: EvalEnv {
                division_by_zero_is_error: self.division_by_zero_is_error,
                scalar_subqueries: &scalar_values,
                in_subqueries: &in_sets,
            },
            limit_stop: None,
        };
        let mut result: Option<Cell> = None;
        let mut count = 0usize;
        self.root.execute(&exec, &mut |chunk| {
            let selected = chunk.selected().len();
            if selected == 0 {
                return Ok(());
            }
            if chunk.columns().len() != 1 {
                return Err(Error::new(
                    1241,
                    "21000",
                    "Operand should contain 1 column(s)",
                ));
            }
            for row in 0..selected {
                check_cancel(cancel)?;
                count += 1;
                if count > 1 {
                    return Err(Error::new(
                        20101,
                        "HY000",
                        "internal error: scalar subquery returns more than 1 row",
                    ));
                }
                result = Some(chunk.value(SlotId(0), row)?.into_cell());
            }
            Ok(())
        })?;
        check_cancel(cancel)?;
        Ok(result.unwrap_or(Cell::Null))
    }

    fn evaluate_in_list<'b, 'c>(
        &self,
        view: &View<'_>,
        budget: &Budget,
        cancel: &AtomicBool,
        coordinator: &'b RefCell<&'b mut Coordinator<'c>>,
        stats: &ExecutionStats,
    ) -> Result<SubquerySet> {
        if self.output_width != 1 {
            return Err(Error::new(
                1241,
                "21000",
                "Operand should contain 1 column(s)",
            ));
        }
        let (scalar_values, in_sets) =
            self.eval_subqueries(view, budget, cancel, coordinator, stats)?;
        let runtime_filters = RuntimeFilterTable::new();
        let exec = ExecContext {
            view,
            budget,
            cancel,
            coordinator,
            stats,
            runtime_filters: &runtime_filters,
            eval_env: EvalEnv {
                division_by_zero_is_error: self.division_by_zero_is_error,
                scalar_subqueries: &scalar_values,
                in_subqueries: &in_sets,
            },
            limit_stop: None,
        };
        let mut values = HashSet::new();
        let mut has_null = false;
        let mut tickets: Vec<Reservation> = Vec::new();
        self.root.execute(&exec, &mut |chunk| {
            let selected = chunk.selected().len();
            if selected == 0 {
                return Ok(());
            }
            if chunk.columns().len() != 1 {
                return Err(Error::new(
                    1241,
                    "21000",
                    "Operand should contain 1 column(s)",
                ));
            }
            for row in 0..selected {
                check_cancel(cancel)?;
                let cell = chunk.value(SlotId(0), row)?.into_cell();
                if cell == Cell::Null {
                    has_null = true;
                } else {
                    let atom = canonical_atom(&cell)?;
                    if values.insert(atom) {
                        tickets.push(budget.reserve(64)?);
                    }
                }
            }
            Ok(())
        })?;
        check_cancel(cancel)?;
        Ok(SubquerySet { values, has_null })
    }

    pub(super) fn run(
        &self,
        mut reply: Reply,
        view: &View<'_>,
        budget: &Budget,
        cancel: &AtomicBool,
        coordinator: &mut Coordinator<'_>,
        stats: &ExecutionStats,
    ) -> Result<Reply> {
        let coordinator = RefCell::new(coordinator);
        let (scalar_values, in_sets) =
            self.eval_subqueries(view, budget, cancel, &coordinator, stats)?;
        let runtime_filters = RuntimeFilterTable::new();
        let exec = ExecContext {
            view,
            budget,
            cancel,
            coordinator: &coordinator,
            stats,
            runtime_filters: &runtime_filters,
            eval_env: EvalEnv {
                division_by_zero_is_error: self.division_by_zero_is_error,
                scalar_subqueries: &scalar_values,
                in_subqueries: &in_sets,
            },
            limit_stop: None,
        };
        self.root.execute(&exec, &mut |chunk| {
            let count = chunk.selected().len();
            let width = self.output_width.min(chunk.columns().len());
            for row in 0..count {
                check_cancel(cancel)?;
                let mut out = Vec::with_capacity(width);
                for col in 0..width {
                    out.push(chunk.value(SlotId(col as u16), row)?.into_cell());
                }
                reply.rows.push(out);
            }
            Ok(())
        })?;
        check_cancel(cancel)?;
        Ok(reply)
    }
}

pub(super) enum PhysicalOp {
    OneRow,
    ColumnScan(Box<ScanOp>),
    Filter(FilterOp),
    Project(ProjectOp),
    Limit(LimitOp),
    Spool(Arc<SpoolNode>),
    HashJoin(Box<HashJoinOp>),
    HashAggregate(HashAggregateOp),
    Sort(SortOp),
}

impl PhysicalOp {
    pub(super) fn execute(
        &self,
        exec: &ExecContext<'_, '_, '_>,
        sink: &mut dyn FnMut(DataChunk) -> Result<()>,
    ) -> Result<()> {
        check_cancel(exec.cancel)?;
        match self {
            Self::OneRow => execute_one_row(exec, sink),
            Self::ColumnScan(op) => op.execute(exec, sink),
            Self::Filter(op) => op.execute(exec, sink),
            Self::Project(op) => op.execute(exec, sink),
            Self::Limit(op) => op.execute(exec, sink),
            Self::Spool(node) => node.execute(exec, sink),
            Self::HashJoin(op) => op.execute(exec, sink),
            Self::HashAggregate(op) => op.execute(exec, sink),
            Self::Sort(op) => op.execute(exec, sink),
        }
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

fn is_limit_stopped(exec: &ExecContext<'_, '_, '_>) -> bool {
    exec.limit_stop
        .is_some_and(|stop| stop.load(AtomicOrdering::Relaxed))
}

pub(super) struct ScanOp {
    pub(super) scan_id: usize,
    pub(super) table: String,
    pub(super) early: ColumnMask,
    pub(super) late: Option<ColumnMask>,
    pub(super) predicate: Option<ParallelPredicate>,
    pub(super) prune: Vec<(usize, PruneOp)>,
    pub(super) output_sources: Vec<(bool, usize)>,
}

#[derive(Clone, Copy)]
struct MorselScanCtx<'a> {
    budget: &'a Budget,
    cancel: &'a AtomicBool,
    stats: &'a ExecutionStats,
}

impl ScanOp {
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
        let count = early.chunk().selected().len();
        if count == 0 {
            return Ok(None);
        }

        if self.predicate.is_some() || !rf_checks.is_empty() {
            let _ticket = ctx.budget.reserve(count * std::mem::size_of::<u32>())?;
            let mut rows = Vec::with_capacity(count);
            for row in 0..count {
                check_cancel(ctx.cancel)?;
                if let Some(predicate) = &self.predicate {
                    let ok = predicate.matches_values(true, |column| {
                        early.chunk().value(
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
                    let val = early.chunk().value(SlotId(*col as u16), row)?;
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
                return Ok(None);
            }
            let selected = SelectionVector::from_indices(ctx.budget, &rows)?;
            early.chunk_mut().select(selected)?;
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
        let spec = ScanSpec {
            batch_rows: crate::batch::BATCH_ROWS,
            prune,
        };
        let scan_ctx = MorselScanCtx {
            budget: exec.budget,
            cancel: exec.cancel,
            stats: exec.stats,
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
                let scan_res = exec.coordinator.borrow_mut().with_worker(
                    |input: ColdScanInput, peer| {
                        let reader = source.cold_reader(scan_ctx.budget)?;
                        let peer = RefCell::new(peer);
                        let peer_io = |read: &mut dyn FnMut() -> Result<()>| {
                            peer.borrow_mut().without_cpu(read)
                        };
                        reader.scan_cold_block(
                            input.block,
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
                        let metrics = reader.metrics();
                        scan_ctx
                            .stats
                            .zm_pruned_blocks
                            .fetch_add(metrics.cold_blocks_pruned, AtomicOrdering::Relaxed);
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

                        let mut pages = source.cold_blocks();
                        let mut next_block =
                            |prim: &RefCell<&mut Coordinator<'_>>| -> Result<Option<ColdScanBlock>> {
                                let fetch_io = |read: &mut dyn FnMut() -> Result<()>| {
                                    prim.borrow_mut().without_cpu(read)
                                };
                                loop {
                                    check_cancel(scan_ctx.cancel)?;
                                    if is_limit_stopped(exec) {
                                        return Ok(None);
                                    }
                                    let Some(block) =
                                        pages.next_scan_block(scan_ctx.budget, Some(&fetch_io))?
                                    else {
                                        return Ok(None);
                                    };
                                    if !source.cold_block_may_match(&block.0) {
                                        source.record_pruned_block();
                                        continue;
                                    }
                                    return Ok(Some(block));
                                }
                            };

                        let mut current = next_block(&primary)?;
                        while let Some(b0) = current {
                            let b1 = next_block(&primary)?;
                            let pending = if let Some(b1) = b1 {
                                scan_ctx
                                    .stats
                                    .workers_used
                                    .fetch_max(2, AtomicOrdering::Relaxed);
                                let (tx, rx) = sync_channel(8);
                                let stop = Arc::new(AtomicBool::new(false));
                                worker.submit(
                                    ColdScanInput {
                                        block: b1,
                                        tx,
                                        stop: stop.clone(),
                                    },
                                    scan_ctx.cancel,
                                )?;
                                Some((rx, stop))
                            } else {
                                None
                            };

                            let front = source.scan_cold_block(
                                b0,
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

                            if let Some((rx, stop)) = pending {
                                let recv_res = front.and_then(|_| {
                                    while let Some(chunk) = primary.borrow_mut().receive(&rx)? {
                                        if is_limit_stopped(exec) {
                                            stop.store(true, AtomicOrdering::Release);
                                            break;
                                        }
                                        sink(chunk)?;
                                        if is_limit_stopped(exec) {
                                            stop.store(true, AtomicOrdering::Release);
                                            break;
                                        }
                                    }
                                    Ok(())
                                });
                                if recv_res.is_err() {
                                    stop.store(true, AtomicOrdering::Release);
                                }
                                drop(rx);
                                let drain_res = worker.drain(&mut primary.borrow_mut());
                                recv_res?;
                                drain_res?;
                            } else {
                                front?;
                                break;
                            }
                            if is_limit_stopped(exec) {
                                break;
                            }
                            current = next_block(&primary)?;
                        }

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
                    .zm_pruned_blocks
                    .fetch_add(metrics.cold_blocks_pruned, AtomicOrdering::Relaxed);
                scan_res
            },
        )
    }
}

struct ColdScanInput {
    block: ColdScanBlock,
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
}

impl ProjectOp {
    fn execute(
        &self,
        exec: &ExecContext<'_, '_, '_>,
        sink: &mut dyn FnMut(DataChunk) -> Result<()>,
    ) -> Result<()> {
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
                indices.push(chunk.selected().get(row)?);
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
    pub(super) static TEST_SPOOL_MATERIALIZATIONS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

enum SpoolStorage {
    Memory {
        bytes: Vec<u8>,
        _ticket: Reservation,
    },
    Spilled(HashPartitions),
}

pub(super) struct SpoolNode {
    plan: PhysicalPlan,
    schema: Schema,
    state: Mutex<Option<SpoolStorage>>,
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
        let mut spilled: Option<HashPartitions> = None;
        let mut rec = Vec::new();
        let (scalar_values, in_sets) = self.plan.eval_subqueries(
            exec.view,
            exec.budget,
            exec.cancel,
            exec.coordinator,
            exec.stats,
        )?;
        let runtime_filters = RuntimeFilterTable::new();
        let build_exec = ExecContext {
            view: exec.view,
            budget: exec.budget,
            cancel: exec.cancel,
            coordinator: exec.coordinator,
            stats: exec.stats,
            runtime_filters: &runtime_filters,
            eval_env: EvalEnv {
                division_by_zero_is_error: self.plan.division_by_zero_is_error,
                scalar_subqueries: &scalar_values,
                in_subqueries: &in_sets,
            },
            limit_stop: None,
        };

        self.plan.root.execute(&build_exec, &mut |chunk| {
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
                if need >= threshold || exec.budget.available() < AGG_HEADROOM_BYTES {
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
                    parts.write_record(0, &rec)?;
                    spilled = Some(parts);
                } else {
                    let rlen = u32::try_from(rec.len())
                        .map_err(|_| Error::resource("spool record exceeds 4 GiB"))?;
                    mem.extend_from_slice(&rlen.to_le_bytes());
                    mem.extend_from_slice(&rec);
                }
            }
            Ok(())
        })?;

        if let Some(mut parts) = spilled {
            parts.finish_writers()?;
            exec.stats
                .spill_partitions
                .fetch_add(parts.non_empty_partitions() as u64, AtomicOrdering::Relaxed);
            exec.stats
                .spill_bytes
                .fetch_add(parts.total_bytes() as u64, AtomicOrdering::Relaxed);
            Ok(SpoolStorage::Spilled(parts))
        } else {
            let ticket = exec.budget.reserve(mem.len())?;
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
        let mut guard = self.state.lock().unwrap();
        if guard.is_none() {
            *guard = Some(self.materialize(exec)?);
        }
        let cols = self.schema.fields.len();
        let make_batch = || -> Result<(DataBatch, Reservation)> {
            let bytes = DataBatch::scan_allocation_bound(&self.schema, cols, CHUNK_ROWS, 0)?;
            Ok((
                DataBatch::new_empty(&self.schema, None)?,
                exec.budget.reserve(bytes)?,
            ))
        };
        let mut holder = Some(make_batch()?);
        let mut push_rec = |rec: &[u8]| -> Result<bool> {
            check_cancel(exec.cancel)?;
            if is_limit_stopped(exec) {
                return Ok(false);
            }
            if holder.is_none() {
                holder = Some(make_batch()?);
            }
            let (batch, _) = holder.as_mut().unwrap();
            let mut cur = spill::Cursor::new(rec);
            cur.push_to_batch(batch, cols)?;
            if batch.rows() == CHUNK_ROWS {
                let (b, t) = holder.take().unwrap();
                sink(DataChunk::from_batch(b, t)?)?;
            }
            Ok(!is_limit_stopped(exec))
        };

        match guard.as_mut().unwrap() {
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
                if let Some(mut reader) = parts.open_partition(0)? {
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
    pub(super) runtime_targets: Vec<Option<RuntimeTarget>>,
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
    fn publish_runtime_filters(
        &self,
        builders: Vec<RuntimeFilterBuilder>,
        rf_table: &RuntimeFilterTable,
    ) {
        if self.join_type != JoinType::Inner {
            return;
        }
        for (target, builder) in self.runtime_targets.iter().zip(builders) {
            if let Some(target) = target {
                rf_table.publish(
                    target.scan_id,
                    target.column,
                    target.kind.clone(),
                    builder.finish(),
                );
            }
        }
    }

    fn emit_unmatched_row(
        &self,
        probe_chunk: &DataChunk,
        row: usize,
        cancel: &AtomicBool,
        gather: &mut ChunkGather<'_>,
        sink: &mut dyn FnMut(DataChunk) -> Result<()>,
    ) -> Result<()> {
        let mut values = Vec::with_capacity(self.output_sources.len());
        for source in &self.output_sources {
            let value = match *source {
                JoinOutputSlot::Probe(slot) => probe_chunk.value(SlotId(slot as u16), row)?,
                JoinOutputSlot::Build(_) => BatchValue::Null,
            };
            values.push(value);
        }
        gather.push_batch_values(&values, cancel, sink)
    }

    #[allow(clippy::too_many_arguments)]
    fn probe_chunk_into(
        &self,
        table: &CompactHashTable<'_>,
        probe_chunk: &DataChunk,
        exec: &ExecContext<'_, '_, '_>,
        gather: &mut ChunkGather<'_>,
        scratch: &mut ExprScratch,
        unmatched_gather: &mut ChunkGather<'_>,
        sink: &mut dyn FnMut(DataChunk) -> Result<()>,
    ) -> Result<()> {
        if self.join_type == JoinType::Left
            && let Some(residual) = self.residual.as_ref()
        {
            let probe_count = probe_chunk.selected().len();
            let mut matched_flags = vec![false; probe_count];
            let mut match_gather = ChunkGather::new(self.output_schema.clone(), exec.budget);
            let mut match_probe_rows = Vec::with_capacity(CHUNK_ROWS);
            let mut flush_matches = |chunk: DataChunk, rows: &mut Vec<usize>| -> Result<()> {
                let selected =
                    residual.select_with_env(&chunk, scratch, &exec.eval_env, exec.cancel)?;
                for idx in 0..selected.len() {
                    let sel_row = selected.get(idx)? as usize;
                    matched_flags[rows[sel_row]] = true;
                }
                rows.clear();
                if selected.len() == 0 {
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
                let mut values = Vec::with_capacity(self.output_sources.len());
                for source in &self.output_sources {
                    let value = match *source {
                        JoinOutputSlot::Probe(slot) => {
                            probe_chunk.value(SlotId(slot as u16), row)?
                        }
                        JoinOutputSlot::Build(col) => matched.value(col)?,
                    };
                    values.push(value);
                }
                match_probe_rows.push(row);
                match_gather.push_batch_values(&values, exec.cancel, &mut |chunk| {
                    flush_matches(chunk, &mut match_probe_rows)
                })?;
                Ok(Flow::Continue)
            })?;
            match_gather.flush(exec.cancel, &mut |chunk| {
                flush_matches(chunk, &mut match_probe_rows)
            })?;
            for (row, &matched) in matched_flags.iter().enumerate() {
                if !matched {
                    self.emit_unmatched_row(probe_chunk, row, exec.cancel, unmatched_gather, sink)?;
                }
            }
            return Ok(());
        }

        let mut probe = Probe {
            table,
            input: probe_chunk,
            state: ProbeState::Ready,
        };
        if self.join_type == JoinType::Left {
            probe.run_left(exec.cancel, &mut |row, opt_match| {
                let mut values = Vec::with_capacity(self.output_sources.len());
                for source in &self.output_sources {
                    let value = match (*source, &opt_match) {
                        (JoinOutputSlot::Probe(slot), _) => {
                            probe_chunk.value(SlotId(slot as u16), row)?
                        }
                        (JoinOutputSlot::Build(col), Some(matched)) => matched.value(col)?,
                        (JoinOutputSlot::Build(_), None) => BatchValue::Null,
                    };
                    values.push(value);
                }
                gather.push_batch_values(&values, exec.cancel, sink)?;
                Ok(Flow::Continue)
            })?;
        } else {
            probe.run(exec.cancel, &mut |matched| {
                let row = matched.probe_row;
                let mut values = Vec::with_capacity(self.output_sources.len());
                for source in &self.output_sources {
                    let value = match *source {
                        JoinOutputSlot::Probe(slot) => {
                            probe_chunk.value(SlotId(slot as u16), row)?
                        }
                        JoinOutputSlot::Build(col) => matched.value(col)?,
                    };
                    values.push(value);
                }
                gather.push_batch_values(&values, exec.cancel, &mut |chunk| {
                    filter_join_chunk(self.residual.as_ref(), chunk, scratch, exec, sink)
                })?;
                Ok(Flow::Continue)
            })?;
        }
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

        let build_exec = exec.without_limit_stop();
        let mut build_rows = 0usize;
        self.build.execute(&build_exec, &mut |chunk| {
            let count = chunk.selected().len();
            if collect_rf {
                for row in 0..count {
                    check_cancel(exec.cancel)?;
                    let mut all_valid = true;
                    let mut vals = [None; 8];
                    let n = self.layout.key_count().min(8);
                    for (i, slot) in vals.iter_mut().enumerate().take(n) {
                        if !self.layout.is_int_part(i) {
                            continue;
                        }
                        let Some(v) = self.layout.build_key_value(&chunk, row, i)? else {
                            all_valid = false;
                            break;
                        };
                        *slot = Some(v);
                    }
                    if all_valid {
                        for (i, v) in vals.iter().enumerate().take(n) {
                            if let Some(v) = v
                                && let Some(builder) = rf_builders.get_mut(i)
                                && self.runtime_targets[i].is_some()
                            {
                                builder.insert(*v);
                            }
                        }
                    }
                }
            }

            if let Some(spiller) = &mut build_spiller {
                let helper = CompactHashTable::new(
                    &self.layout,
                    &self.build_projected,
                    exec.budget,
                    ahash::RandomState::new(),
                )?;
                for row in 0..count {
                    check_cancel(exec.cancel)?;
                    if helper.encode_chunk_row(&chunk, row, &mut key_buf, &mut payload_buf)? {
                        encode_join_partition_record(&key_buf, &payload_buf, &mut rec_buf)?;
                        let p = partition_hash(&key_buf, seed);
                        spiller.write_record(p, &rec_buf)?;
                        build_rows += 1;
                    }
                }
                return Ok(());
            }

            let tbl = table.as_mut().unwrap();
            let needs_spill = join_needs_spill(tbl, threshold, exec.budget);
            if !needs_spill {
                let before_rows = tbl.rows();
                tbl.build(&chunk, exec.cancel)?;
                build_rows += tbl.rows() - before_rows;
                if join_needs_spill(tbl, threshold, exec.budget) {
                    let mut parts = HashPartitions::new("mors-exec-join-b", PARTITIONS)?;
                    tbl.for_each_raw_row(exec.cancel, |keys, payload| {
                        encode_join_partition_record(keys, payload, &mut rec_buf)?;
                        let p = partition_hash(keys, seed);
                        parts.write_record(p, &rec_buf)
                    })?;
                    table.take();
                    build_spiller = Some(parts);
                }
            } else {
                let mut parts = HashPartitions::new("mors-exec-join-b", PARTITIONS)?;
                tbl.for_each_raw_row(exec.cancel, |keys, payload| {
                    encode_join_partition_record(keys, payload, &mut rec_buf)?;
                    let p = partition_hash(keys, seed);
                    parts.write_record(p, &rec_buf)
                })?;
                let helper = CompactHashTable::new(
                    &self.layout,
                    &self.build_projected,
                    exec.budget,
                    ahash::RandomState::new(),
                )?;
                for row in 0..count {
                    check_cancel(exec.cancel)?;
                    if helper.encode_chunk_row(&chunk, row, &mut key_buf, &mut payload_buf)? {
                        encode_join_partition_record(&key_buf, &payload_buf, &mut rec_buf)?;
                        let p = partition_hash(&key_buf, seed);
                        parts.write_record(p, &rec_buf)?;
                        build_rows += 1;
                    }
                }
                table.take();
                build_spiller = Some(parts);
            }
            Ok(())
        })?;

        self.publish_runtime_filters(rf_builders, exec.runtime_filters);
        if build_rows == 0 && self.join_type == JoinType::Inner {
            return Ok(());
        }

        let mut scratch = ExprScratch::new(exec.budget)
            .with_division_by_zero(exec.eval_env.division_by_zero_is_error);
        let mut gather = ChunkGather::new(self.output_schema.clone(), exec.budget);
        let mut unmatched_gather = ChunkGather::new(self.output_schema.clone(), exec.budget);

        if build_rows == 0 && self.join_type == JoinType::Left {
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
            self.probe.execute(exec, &mut |probe_chunk| {
                self.probe_chunk_into(
                    &table,
                    &probe_chunk,
                    exec,
                    &mut gather,
                    &mut scratch,
                    &mut unmatched_gather,
                    sink,
                )
            })?;
            drop(table);
            gather.flush(exec.cancel, &mut |chunk| {
                if self.join_type == JoinType::Left {
                    sink(chunk)
                } else {
                    filter_join_chunk(self.residual.as_ref(), chunk, &mut scratch, exec, sink)
                }
            })?;
            return unmatched_gather.flush(exec.cancel, sink);
        }

        let mut build_parts = build_spiller.unwrap();
        build_parts.finish_writers()?;
        let mut probe_parts = HashPartitions::new("mors-exec-join-p", PARTITIONS)?;
        let mut saw_probe_rows = false;
        let cols = self.probe_schema.fields.len();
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
            for row in 0..count {
                check_cancel(exec.cancel)?;
                if !key_helper.encode_probe_keys(&probe_chunk, row, &mut key_buf)? {
                    if self.join_type == JoinType::Left {
                        self.emit_unmatched_row(
                            &probe_chunk,
                            row,
                            exec.cancel,
                            &mut unmatched_gather,
                            sink,
                        )?;
                    }
                    continue;
                }
                let p = partition_hash(&key_buf, seed);
                if build_parts.partition_rows(p) == 0 {
                    if self.join_type == JoinType::Left {
                        self.emit_unmatched_row(
                            &probe_chunk,
                            row,
                            exec.cancel,
                            &mut unmatched_gather,
                            sink,
                        )?;
                    }
                    continue;
                }
                rec_buf.clear();
                spill::encode_chunk_row_cells(&probe_chunk, row, cols, &mut rec_buf)?;
                probe_parts.write_record(p, &rec_buf)?;
            }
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
            return Ok(());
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
            }
            build_parts.remove_partition(p);
            probe_parts.remove_partition(p);
        }
        gather.flush(exec.cancel, &mut |chunk| {
            if self.join_type == JoinType::Left {
                sink(chunk)
            } else {
                filter_join_chunk(self.residual.as_ref(), chunk, &mut scratch, exec, sink)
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
                            } else if self.join_type == JoinType::Left {
                                self.emit_unmatched_row(
                                    &chunk,
                                    r,
                                    exec.cancel,
                                    unmatched_gather,
                                    sink,
                                )?;
                            }
                        } else if self.join_type == JoinType::Left {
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
                        } else if self.join_type == JoinType::Left {
                            self.emit_unmatched_row(
                                &chunk,
                                r,
                                exec.cancel,
                                unmatched_gather,
                                sink,
                            )?;
                        }
                    } else if self.join_type == JoinType::Left {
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
                }
                sub_b.remove_partition(p);
                sub_p.remove_partition(p);
            }
            return Ok(());
        }

        let mut table = table.unwrap();
        if table.rows() == 0 && self.join_type == JoinType::Inner {
            return Ok(());
        }
        table.finish()?;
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
                exec,
                gather,
                scratch,
                unmatched_gather,
                sink,
            )?;
        }
        Ok(())
    }
}

fn filter_join_chunk(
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
    Sum { expr: BoundExpr, kind: Kind },
    Avg { expr: BoundExpr, kind: Kind },
    Min(BoundExpr),
    Max(BoundExpr),
}

enum AggState {
    Count(i64),
    CountDistinct(HashSet<KeyAtom>),
    DecimalSum(Box<DecimalSum>),
    NumericSum {
        kind: Kind,
        value: Cell,
    },
    DecimalAvg {
        kind: Kind,
        sum: Box<DecimalSum>,
        count: i64,
    },
    NumericAvg {
        kind: Kind,
        value: Cell,
        count: i64,
    },
    Extremum {
        is_max: bool,
        value: Cell,
    },
}

impl AggState {
    fn new(spec: &AggregateSpec, budget: &Budget) -> Result<Self> {
        Ok(match spec {
            AggregateSpec::CountAll | AggregateSpec::Count(_) => Self::Count(0),
            AggregateSpec::CountDistinct(_) => Self::CountDistinct(HashSet::new()),
            AggregateSpec::Sum { kind, .. } => match kind {
                Kind::Decimal(..) => {
                    Self::DecimalSum(Box::new(DecimalSum::new(kind.clone(), budget)?))
                }
                _ => Self::NumericSum {
                    kind: kind.clone(),
                    value: Cell::Null,
                },
            },
            AggregateSpec::Avg { kind, .. } => match kind {
                Kind::Decimal(..) => Self::DecimalAvg {
                    kind: kind.clone(),
                    sum: Box::new(DecimalSum::new(kind.clone(), budget)?),
                    count: 0,
                },
                _ => Self::NumericAvg {
                    kind: kind.clone(),
                    value: Cell::Null,
                    count: 0,
                },
            },
            AggregateSpec::Min(_) => Self::Extremum {
                is_max: false,
                value: Cell::Null,
            },
            AggregateSpec::Max(_) => Self::Extremum {
                is_max: true,
                value: Cell::Null,
            },
        })
    }

    fn input_fast(
        spec: &AggregateSpec,
        chunk: &DataChunk,
        physical: usize,
        env: &EvalEnv<'_>,
        cancel: &AtomicBool,
        patterns: &crate::like::Patterns,
    ) -> Result<FastRowValue> {
        match spec {
            AggregateSpec::CountAll => Ok(FastRowValue::Null),
            AggregateSpec::Count(expr)
            | AggregateSpec::CountDistinct(expr)
            | AggregateSpec::Sum { expr, .. }
            | AggregateSpec::Avg { expr, .. }
            | AggregateSpec::Min(expr)
            | AggregateSpec::Max(expr) => {
                expr.fast_row_with_env(chunk, physical, env, cancel, patterns)
            }
        }
    }

    fn update_fast(&mut self, spec: &AggregateSpec, val: FastRowValue) -> Result<()> {
        match self {
            Self::DecimalSum(sum) if matches!(spec, AggregateSpec::Sum { .. }) => {
                sum.push_value(val.as_batch_value())
            }
            Self::DecimalAvg { sum, count, .. } if matches!(spec, AggregateSpec::Avg { .. }) => {
                if !matches!(val, FastRowValue::Null) {
                    sum.push_value(val.as_batch_value())?;
                    *count = count.checked_add(1).ok_or_else(|| bad("AVG overflow"))?;
                }
                Ok(())
            }
            _ => self.update_value(spec, val.into_cell()),
        }
    }

    fn update_value(&mut self, spec: &AggregateSpec, val: Cell) -> Result<()> {
        match (self, spec) {
            (Self::Count(count), AggregateSpec::CountAll) => {
                *count = count.checked_add(1).ok_or_else(|| bad("COUNT overflow"))?;
            }
            (Self::Count(count), AggregateSpec::Count(_)) => {
                if val != Cell::Null {
                    *count = count.checked_add(1).ok_or_else(|| bad("COUNT overflow"))?;
                }
            }
            (Self::CountDistinct(set), AggregateSpec::CountDistinct(_)) => {
                if val != Cell::Null {
                    set.insert(canonical_atom(&val)?);
                }
            }
            (Self::DecimalSum(sum), AggregateSpec::Sum { .. }) => {
                sum.push_value(BatchValue::from_cell(&val))?;
            }
            (Self::NumericSum { kind, value }, AggregateSpec::Sum { .. }) => {
                if val != Cell::Null {
                    *value = crate::aggregate::numeric_add(kind, value, &val)?;
                }
            }
            (Self::DecimalAvg { sum, count, .. }, AggregateSpec::Avg { .. }) => {
                if val != Cell::Null {
                    sum.push_value(BatchValue::from_cell(&val))?;
                    *count = count.checked_add(1).ok_or_else(|| bad("AVG overflow"))?;
                }
            }
            (Self::NumericAvg { kind, value, count }, AggregateSpec::Avg { .. }) => {
                if val != Cell::Null {
                    *value = crate::aggregate::numeric_add(kind, value, &val)?;
                    *count = count.checked_add(1).ok_or_else(|| bad("AVG overflow"))?;
                }
            }
            (Self::Extremum { is_max, value }, AggregateSpec::Min(_) | AggregateSpec::Max(_)) => {
                if val != Cell::Null {
                    let replace = match &*value {
                        Cell::Null => true,
                        current => {
                            let order = crate::expr::compare(&val, current)?;
                            if *is_max {
                                order.is_gt()
                            } else {
                                order.is_lt()
                            }
                        }
                    };
                    if replace {
                        *value = val;
                    }
                }
            }
            _ => unreachable!(),
        }
        Ok(())
    }

    fn finish(self) -> Result<Cell> {
        Ok(match self {
            Self::Count(count) => Cell::Int(count),
            Self::CountDistinct(set) => {
                Cell::Int(i64::try_from(set.len()).map_err(|_| bad("COUNT overflow"))?)
            }
            Self::DecimalSum(sum) => sum.finish()?.value().clone(),
            Self::NumericSum { value, .. } | Self::Extremum { value, .. } => value,
            Self::DecimalAvg { kind, sum, count } => {
                crate::aggregate::finish_avg_cell(&kind, sum.finish()?.value(), count)?
            }
            Self::NumericAvg { kind, value, count } => {
                crate::aggregate::finish_avg_cell(&kind, &value, count)?
            }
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
    atoms: Vec<KeyAtom>,
    cells: Vec<Cell>,
    states: Vec<AggState>,
    next: usize,
    _ticket: Reservation,
}

struct AggTable<'a> {
    aggregates: &'a [AggregateSpec],
    budget: &'a Budget,
    hash_state: ahash::RandomState,
    entries: Vec<GroupEntry>,
    buckets: Vec<usize>,
    bucket_ticket: Reservation,
    entry_ticket: Reservation,
    approx_bytes: usize,
}

impl<'a> AggTable<'a> {
    fn new(aggregates: &'a [AggregateSpec], budget: &'a Budget) -> Result<Self> {
        Ok(Self {
            aggregates,
            budget,
            hash_state: ahash::RandomState::new(),
            entries: Vec::new(),
            buckets: Vec::new(),
            bucket_ticket: budget.reserve(0)?,
            entry_ticket: budget.reserve(0)?,
            approx_bytes: 0,
        })
    }

    fn find(&self, hash: u64, atoms: &[KeyAtom]) -> Result<Option<usize>> {
        if self.buckets.is_empty() {
            return Ok(None);
        }
        let mut cursor = self.buckets[hash as usize % self.buckets.len()];
        while cursor != usize::MAX {
            let entry = &self.entries[cursor];
            if entry.hash == hash && entry.atoms == atoms {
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
            if entry.hash == hash
                && entry.atoms.len() == keys.len()
                && entry
                    .atoms
                    .iter()
                    .zip(keys)
                    .all(|(atom, key)| key.matches(atom))
            {
                return Some(cursor);
            }
            cursor = entry.next;
        }
        None
    }

    fn update_existing_fast(&mut self, idx: usize, inputs: &mut Vec<FastRowValue>) -> Result<()> {
        let entry = &mut self.entries[idx];
        for ((state, spec), val) in entry
            .states
            .iter_mut()
            .zip(self.aggregates)
            .zip(inputs.drain(..))
        {
            state.update_fast(spec, val)?;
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
        let ticket = self.budget.reserve(row_bytes)?;
        self.approx_bytes = self.approx_bytes.saturating_add(row_bytes);

        let mut states = Vec::with_capacity(self.aggregates.len());
        for (spec, val) in self.aggregates.iter().zip(inputs) {
            let mut st = AggState::new(spec, self.budget)?;
            st.update_fast(spec, val)?;
            states.push(st);
        }
        let b = hash as usize % self.buckets.len();
        let index = self.entries.len();
        self.entries.push(GroupEntry {
            hash,
            atoms: atoms.to_vec(),
            cells: cells.to_vec(),
            states,
            next: self.buckets[b],
            _ticket: ticket,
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
            + self.aggregates.len() * 576
            + 96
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
            let entry = &mut self.entries[idx];
            for ((state, spec), val) in entry.states.iter_mut().zip(self.aggregates).zip(inputs) {
                state.update_value(spec, val)?;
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
        mut self,
        group_empty_ok: bool,
        cancel: &AtomicBool,
        gather: &mut ChunkGather<'_>,
        sink: &mut dyn FnMut(DataChunk) -> Result<()>,
    ) -> Result<()> {
        drop(self.buckets);
        drop(self.bucket_ticket);
        if self.entries.is_empty() && group_empty_ok {
            let mut row = Vec::with_capacity(self.aggregates.len());
            for spec in self.aggregates {
                row.push(AggState::new(spec, self.budget)?.finish()?);
            }
            gather.push_cells(&row, cancel, sink)?;
        } else {
            for entry in self.entries.drain(..) {
                check_cancel(cancel)?;
                let mut row = entry.cells;
                for state in entry.states {
                    row.push(state.finish()?);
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
        let mut table = AggTable::new(&self.aggregates, exec.budget)?;
        let hash_state = table.hash_state.clone();
        let mut partitions: Option<HashPartitions> = None;
        let can_spill = !self.group_by.is_empty();
        let mut rec_buf = Vec::new();
        let seed = 0x94d0_49bb_1331_11ebu64;

        let patterns = crate::like::Patterns::default();
        let agg_exec = exec.without_limit_stop();
        self.input.execute(&agg_exec, &mut |chunk| {
            let count = chunk.selected().len();
            let mut fallback_group: Vec<Option<(KeyAtom, Cell)>> =
                (0..self.group_by.len()).map(|_| None).collect();
            let mut cells = Vec::with_capacity(self.group_by.len());
            let mut atoms = Vec::with_capacity(self.group_by.len());
            let mut spill_cells = Vec::with_capacity(self.aggregates.len());
            let mut agg_inputs = Vec::with_capacity(self.aggregates.len());
            for row in 0..count {
                check_cancel(exec.cancel)?;
                let physical = chunk.selected().get(row)? as usize;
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
                agg_inputs.clear();
                for spec in &self.aggregates {
                    agg_inputs.push(AggState::input_fast(
                        spec,
                        &chunk,
                        physical,
                        &exec.eval_env,
                        exec.cancel,
                        &patterns,
                    )?);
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
                    table.update_existing_fast(idx, &mut agg_inputs)?;
                    continue;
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
                    std::mem::replace(&mut agg_inputs, Vec::with_capacity(self.aggregates.len()));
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

        let mut gather = ChunkGather::new(self.output_schema.clone(), exec.budget);
        let group_empty_ok = self.group_by.is_empty() && partitions.is_none();
        table.drain_into_gather(group_empty_ok, exec.cancel, &mut gather, sink)?;

        if let Some(mut parts) = partitions {
            parts.finish_writers()?;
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
        let mut table = AggTable::new(&self.aggregates, exec.budget)?;
        let hash_state = table.hash_state.clone();
        let mut sub_parts: Option<HashPartitions> = None;
        let mut rec = Vec::new();
        let mut cells = Vec::with_capacity(self.group_by.len());
        let mut atoms = Vec::with_capacity(self.group_by.len());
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
            let mut agg_inputs = Vec::with_capacity(self.aggregates.len());
            for _ in 0..self.aggregates.len() {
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
        struct TopEntry<'a> {
            keys: Vec<Cell>,
            seq: u64,
            row: Vec<Cell>,
            specs: &'a [(BoundExpr, SortDirection)],
            _ticket: Reservation,
        }
        impl Eq for TopEntry<'_> {}
        impl PartialEq for TopEntry<'_> {
            fn eq(&self, other: &Self) -> bool {
                self.seq == other.seq
            }
        }
        impl Ord for TopEntry<'_> {
            fn cmp(&self, other: &Self) -> std::cmp::Ordering {
                // Max-heap: largest key compares Greater so heap.peek() holds worst element to evict.
                compare_sort_key_slices(&self.keys, &other.keys, self.specs)
                    .unwrap_or(std::cmp::Ordering::Equal)
                    .then_with(|| self.seq.cmp(&other.seq))
            }
        }
        impl PartialOrd for TopEntry<'_> {
            fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
                Some(self.cmp(other))
            }
        }

        let mut heap: BinaryHeap<TopEntry<'_>> = BinaryHeap::with_capacity(keep.min(1024));
        let mut seq = 0u64;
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
                if heap.len() == keep {
                    let worst = heap.peek().unwrap();
                    if compare_sort_key_slices(&keys, &worst.keys, &self.keys)?
                        != std::cmp::Ordering::Less
                    {
                        seq += 1;
                        continue;
                    }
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
                if heap.len() == keep {
                    heap.pop();
                }
                let ticket = exec.budget.reserve(payload_bytes)?;
                heap.push(TopEntry {
                    keys,
                    seq,
                    row,
                    specs: &self.keys,
                    _ticket: ticket,
                });
                seq += 1;
            }
            Ok(())
        })?;

        let sorted = heap.into_sorted_vec();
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
    fn new(schema: Schema, budget: &'a Budget) -> Self {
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

    fn push_batch_values(
        &mut self,
        values: &[BatchValue<'_>],
        cancel: &AtomicBool,
        sink: &mut dyn FnMut(DataChunk) -> Result<()>,
    ) -> Result<()> {
        check_cancel(cancel)?;
        self.ensure_batch()?;
        let added_payload: usize = values
            .iter()
            .map(|v| match v {
                BatchValue::Text(s) | BatchValue::Date(s) | BatchValue::DecimalText(s) => s.len(),
                BatchValue::Cell(Cell::Text(s) | Cell::Date(s) | Cell::Decimal(s)) => s.len(),
                _ => 0,
            })
            .sum();
        self.payload_bytes = self.payload_bytes.saturating_add(added_payload);
        let (batch, _) = self.batch.as_mut().unwrap();
        for (slot, value) in values.iter().enumerate() {
            batch.push_projected_fixed(slot, *value)?;
        }
        batch.finish_projected_row();
        if batch.rows() == CHUNK_ROWS || self.payload_bytes >= 1_048_576 {
            self.flush(cancel, sink)?;
        }
        Ok(())
    }

    fn push_cells(
        &mut self,
        values: &[Cell],
        cancel: &AtomicBool,
        sink: &mut dyn FnMut(DataChunk) -> Result<()>,
    ) -> Result<()> {
        check_cancel(cancel)?;
        self.ensure_batch()?;
        let added_payload: usize = values
            .iter()
            .map(|v| match v {
                Cell::Text(s) | Cell::Date(s) | Cell::Decimal(s) => s.len(),
                _ => 0,
            })
            .sum();
        self.payload_bytes = self.payload_bytes.saturating_add(added_payload);
        let (batch, _) = self.batch.as_mut().unwrap();
        for (slot, value) in values.iter().enumerate() {
            batch.push_projected_value(slot, value)?;
        }
        batch.finish_projected_row();
        if batch.rows() == CHUNK_ROWS || self.payload_bytes >= 1_048_576 {
            self.flush(cancel, sink)?;
        }
        Ok(())
    }

    fn flush(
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
    use crate::execute::route::{LAST_ROUTE, Mode, TEST_MODE, TEST_PARENT_BUDGET};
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
            TEST_MODE.set(None);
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

    fn assert_auto_matches_legacy(session: &mut crate::engine::Session, sql: &str) {
        TEST_MODE.set(Some(Mode::Legacy));
        let legacy = exec(session, sql);
        TEST_MODE.set(Some(Mode::Auto));
        LAST_ROUTE.set(None);
        let auto = exec(session, sql);
        assert_eq!(
            LAST_ROUTE.get(),
            Some(Mode::Vector),
            "expected vector for: {sql}"
        );
        assert_eq!(auto.rows, legacy.rows, "parity mismatch for: {sql}");
        TEST_MODE.set(None);
    }

    #[test]
    fn s2a_cold_block_zonemap_pruning_and_hot_overlay_parity() {
        let (guard, parent) = S2aTestGuards::new("zm", 64 * 1024 * 1024);
        let engine = Engine::open_column_candidate(&guard.dir).unwrap();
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

        assert_auto_matches_legacy(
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
        let engine = Engine::open_column_candidate(&guard.dir).unwrap();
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

        let _stmt = crate::cte_diagnostics::Statement::start("s2a-rf", true);
        assert_auto_matches_legacy(
            &mut session,
            "SELECT f.mid_id, SUM(f.val), COUNT(*) \
             FROM dim d, mid m, fact f \
             WHERE d.id = m.dim_id AND m.id = f.mid_id AND d.grp = 'KEEP' \
             GROUP BY f.mid_id ORDER BY f.mid_id LIMIT 10",
        );
        // Empty build short-circuit check
        assert_auto_matches_legacy(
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
        let engine = Engine::open_column_candidate(&guard.dir).unwrap();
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
        assert_auto_matches_legacy(
            &mut session,
            "SELECT b.id, b.tag, p.dt, SUM(p.price * (1 - p.disc)) AS rev, MIN(p.price), MAX(p.price), COUNT(*) \
             FROM b INNER JOIN p ON b.id = p.bid \
             WHERE p.dt <= DATE '1996-01-01' \
             GROUP BY b.id, b.tag, p.dt \
             ORDER BY rev DESC, b.id ASC LIMIT 7 OFFSET 2",
        );

        // Full external sort spill (no LIMIT -> unbounded ORDER BY)
        assert_auto_matches_legacy(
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
        let engine = Engine::open_column_candidate(&guard.dir).unwrap();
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

        TEST_MODE.set(Some(Mode::Vector));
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
