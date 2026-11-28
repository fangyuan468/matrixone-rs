//! Test-only execution observability counters and optimization kill switches.
//!
//! Leaf module with zero upstream `crate::` dependencies to keep the kernel
//! module graph strictly acyclic.

use std::cell::RefCell;
use std::marker::PhantomData;
use std::rc::Rc;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct ExecutionStats {
    // Column block pruning & projection (storage/column_engine/read.rs).
    pub(crate) blocks_total: usize,
    pub(crate) blocks_pruned: usize,
    pub(crate) columns_read: usize,
    pub(crate) column_bytes_read: usize,

    // Vectorized batch execution & fallbacks.
    pub(crate) batch_agg_batches: usize,
    pub(crate) batch_agg_fallbacks: usize,
    pub(crate) batch_probe_batches: usize,
    pub(crate) batch_probe_rows_in: usize,
    pub(crate) batch_probe_rows_out: usize,
    pub(crate) batch_join_group_hits: usize,
    pub(crate) batch_join_group_fallbacks: usize,

    // Runtime Filter.
    pub(crate) rf_drop_ops: usize,
    pub(crate) rf_in_ops: usize,
    pub(crate) rf_unfiltered_ops: usize,
    pub(crate) rf_probe_rows: usize,
    pub(crate) rf_pruned_blocks: usize,

    // Subquery decorrelation & batch semi/anti/mark probing.
    pub(crate) batch_exists_batches: usize,
    pub(crate) batch_exists_rows: usize,
    pub(crate) batch_mark_batches: usize,
    pub(crate) batch_mark_rows: usize,
    pub(crate) subquery_inner_scans: usize,

    // Join order & secondary index lookup.
    pub(crate) join_source_order: Vec<String>,
    pub(crate) hash_build_aliases: Vec<Vec<String>>,
    pub(crate) secondary_index_lookups: usize,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct ExecutionKnobs {
    pub(crate) disable_batch_aggregate: bool,
    pub(crate) disable_block_pruning: bool,
    pub(crate) disable_runtime_filter: bool,
    pub(crate) disable_batch_probe: bool,
    pub(crate) disable_batch_subquery: bool,
    pub(crate) disable_secondary_index_lookup: bool,
}

thread_local! {
    static STATS: RefCell<ExecutionStats> = RefCell::new(ExecutionStats::default());
    static KNOBS: RefCell<ExecutionKnobs> = RefCell::new(ExecutionKnobs::default());
}

pub(crate) struct KnobGuard {
    previous: ExecutionKnobs,
    // KNOBS is thread-local: restoration must happen on the creating thread.
    _thread_bound: PhantomData<Rc<()>>,
}

impl Drop for KnobGuard {
    fn drop(&mut self) {
        KNOBS.with(|knobs| *knobs.borrow_mut() = self.previous);
    }
}

pub(crate) fn with_knobs(knobs: ExecutionKnobs) -> KnobGuard {
    let previous = KNOBS.with(|slot| std::mem::replace(&mut *slot.borrow_mut(), knobs));
    KnobGuard {
        previous,
        _thread_bound: PhantomData,
    }
}

pub(crate) fn reset_stats() {
    STATS.with(|stats| *stats.borrow_mut() = ExecutionStats::default());
}

pub(crate) fn snapshot_stats() -> ExecutionStats {
    STATS.with(|stats| stats.borrow().clone())
}

pub(crate) fn batch_aggregate_disabled() -> bool {
    KNOBS.with(|knobs| knobs.borrow().disable_batch_aggregate)
}

pub(crate) fn block_pruning_disabled() -> bool {
    KNOBS.with(|knobs| knobs.borrow().disable_block_pruning)
}

pub(crate) fn runtime_filter_disabled() -> bool {
    KNOBS.with(|knobs| knobs.borrow().disable_runtime_filter)
}

pub(crate) fn batch_probe_disabled() -> bool {
    KNOBS.with(|knobs| knobs.borrow().disable_batch_probe)
}

pub(crate) fn batch_subquery_disabled() -> bool {
    KNOBS.with(|knobs| knobs.borrow().disable_batch_subquery)
}

pub(crate) fn secondary_index_lookup_disabled() -> bool {
    KNOBS.with(|knobs| knobs.borrow().disable_secondary_index_lookup)
}

pub(crate) fn record_block_seen() {
    STATS.with(|stats| stats.borrow_mut().blocks_total += 1);
}

pub(crate) fn record_block_pruned() {
    STATS.with(|stats| stats.borrow_mut().blocks_pruned += 1);
}

pub(crate) fn record_column_read(bytes: usize) {
    STATS.with(|stats| {
        let mut stats = stats.borrow_mut();
        stats.columns_read += 1;
        stats.column_bytes_read = stats.column_bytes_read.saturating_add(bytes);
    });
}

pub(crate) fn record_batch_agg_batches(batches: usize) {
    STATS.with(|stats| stats.borrow_mut().batch_agg_batches += batches);
}

pub(crate) fn record_batch_agg_fallback() {
    STATS.with(|stats| stats.borrow_mut().batch_agg_fallbacks += 1);
}

pub(crate) fn record_batch_probe(batches: usize, rows_in: usize, rows_out: usize) {
    STATS.with(|stats| {
        let mut stats = stats.borrow_mut();
        stats.batch_probe_batches += batches;
        stats.batch_probe_rows_in += rows_in;
        stats.batch_probe_rows_out += rows_out;
    });
}

pub(crate) fn record_batch_join_group_hit() {
    STATS.with(|stats| stats.borrow_mut().batch_join_group_hits += 1);
}

pub(crate) fn record_batch_join_group_fallback() {
    STATS.with(|stats| stats.borrow_mut().batch_join_group_fallbacks += 1);
}

pub(crate) fn record_rf_drop_op() {
    STATS.with(|stats| stats.borrow_mut().rf_drop_ops += 1);
}

pub(crate) fn record_rf_in_op() {
    STATS.with(|stats| stats.borrow_mut().rf_in_ops += 1);
}

pub(crate) fn record_rf_unfiltered_op() {
    STATS.with(|stats| stats.borrow_mut().rf_unfiltered_ops += 1);
}

pub(crate) fn record_rf_probe_rows(rows: usize) {
    STATS.with(|stats| stats.borrow_mut().rf_probe_rows += rows);
}

pub(crate) fn record_rf_pruned_block() {
    STATS.with(|stats| stats.borrow_mut().rf_pruned_blocks += 1);
}

pub(crate) fn record_batch_exists(rows: usize) {
    STATS.with(|stats| {
        let mut stats = stats.borrow_mut();
        stats.batch_exists_batches += 1;
        stats.batch_exists_rows += rows;
    });
}

pub(crate) fn record_batch_mark(rows: usize) {
    STATS.with(|stats| {
        let mut stats = stats.borrow_mut();
        stats.batch_mark_batches += 1;
        stats.batch_mark_rows += rows;
    });
}

pub(crate) fn record_subquery_inner_scan() {
    STATS.with(|stats| stats.borrow_mut().subquery_inner_scans += 1);
}

pub(crate) fn set_join_source_order(order: Vec<String>) {
    STATS.with(|stats| stats.borrow_mut().join_source_order = order);
}

pub(crate) fn record_hash_build(aliases: Vec<String>) {
    STATS.with(|stats| stats.borrow_mut().hash_build_aliases.push(aliases));
}

pub(crate) fn record_secondary_index_lookup() {
    STATS.with(|stats| stats.borrow_mut().secondary_index_lookups += 1);
}
