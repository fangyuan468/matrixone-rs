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
    pub(crate) subquery_build_rows: usize,
    pub(crate) vector_subquery_builds: usize,
    pub(crate) dependent_subquery_plans: usize,
    pub(crate) subquery_probes: usize,
    pub(crate) physical_selects: usize,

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
    pub(crate) disable_candidate_sharing: bool,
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

pub(crate) fn candidate_sharing_disabled() -> bool {
    KNOBS.with(|knobs| {
        let knobs = knobs.borrow();
        knobs.disable_candidate_sharing || knobs.disable_batch_subquery
    })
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

pub(crate) fn record_subquery_build_rows(rows: usize) {
    STATS.with(|stats| stats.borrow_mut().subquery_build_rows += rows);
}

pub(crate) fn record_vector_subquery_build() {
    STATS.with(|stats| stats.borrow_mut().vector_subquery_builds += 1);
}

pub(crate) fn record_dependent_subquery_plan() {
    STATS.with(|stats| stats.borrow_mut().dependent_subquery_plans += 1);
}

pub(crate) fn record_subquery_probe() {
    STATS.with(|stats| stats.borrow_mut().subquery_probes += 1);
}

pub(crate) fn record_secondary_index_lookup() {
    STATS.with(|stats| stats.borrow_mut().secondary_index_lookups += 1);
}

pub(crate) fn record_physical_select() {
    STATS.with(|stats| stats.borrow_mut().physical_selects += 1);
}

pub(crate) fn clear_physical_select_count() {
    STATS.with(|stats| stats.borrow_mut().physical_selects = 0);
}

pub(crate) fn physical_select_count() -> usize {
    STATS.with(|stats| stats.borrow().physical_selects)
}

/// Tests that inspect global CPU permits or disk bytes must own the process.
/// Other libtest threads may legitimately hold reservations at the same time.
/// Return true only after the named test ran and passed in a child process.
#[must_use]
pub(crate) fn ran_in_resource_process() -> bool {
    let thread = std::thread::current();
    let test_name = thread.name().expect("expected a named libtest thread");
    // An exact single-test invocation is already isolated. Run inline so
    // external VmHWM sampling measures the process that owns the query.
    let isolated = ["--exact", test_name, "--nocapture"];
    if std::env::args_os().skip(1).eq(isolated) {
        return false;
    }
    let output = std::process::Command::new(std::env::current_exe().unwrap())
        .args(isolated)
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    print!("{stdout}");
    eprint!("{}", String::from_utf8_lossy(&output.stderr));
    assert!(
        output.status.success()
            && stdout.contains("test result: ok. 1 passed; 0 failed; 0 ignored;"),
        "isolated test {test_name} did not pass: {}",
        output.status
    );
    true
}
