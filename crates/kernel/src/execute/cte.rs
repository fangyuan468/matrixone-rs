//! Statement-local CTE batch ownership and publication barrier.
use std::mem::size_of;
use std::sync::atomic::AtomicBool;

use super::aggregate::DecimalSum;
use crate::batch::BatchValue;
use crate::batch::{
    DataChunk,
    lease::{Budget, Reservation},
};
use crate::sql::CteId;
use crate::types::Kind;
use crate::types::{Error, Result, Schema, bad, check_cancel};

fn measured_cpu(start: Option<u64>) -> Option<u64> {
    start
        .zip(crate::scan_diagnostic::thread_cpu_ns())
        .and_then(|(start, end)| end.checked_sub(start))
}

fn cpu_text(value: Option<u64>) -> String {
    value.map_or_else(|| "unavailable".to_owned(), |value| value.to_string())
}

fn stage_status<T>(result: &Result<T>) -> &'static str {
    match result {
        Ok(_) => "ok",
        Err(error) if error.code == 1317 => "cancelled",
        Err(_) => "error",
    }
}

struct CursorTrace {
    reference: crate::sql::CteReference,
    consumer: &'static str,
    instance: u64,
    started: std::time::Instant,
    cpu_start: Option<u64>,
    rows: usize,
    logical_slot_bytes: Option<usize>,
    first_ns: Option<u128>,
    last_ns: Option<u128>,
    complete: bool,
}

impl CursorTrace {
    fn new(reference: crate::sql::CteReference, consumer: &'static str) -> Self {
        let instance = crate::cte_diagnostics::next_consumer_instance();
        let started = std::time::Instant::now();
        let cpu_start = crate::scan_diagnostic::thread_cpu_ns();
        crate::cte_diagnostics::record_route("vector", "consumer_cursor_open", || {
            format!(
                "cte_scope={} cte_ordinal={} ref_factor={} select_position={} source_index={} consumer={} consumer_instance={} producer_run=1 memo_generation=1",
                reference.id.scope,
                reference.id.ordinal,
                reference.factor,
                crate::cte_diagnostics::position(reference.select_position),
                reference.source_index,
                consumer,
                instance
            )
        });
        Self {
            reference,
            consumer,
            instance,
            started,
            cpu_start,
            rows: 0,
            logical_slot_bytes: Some(0),
            first_ns: None,
            last_ns: None,
            complete: false,
        }
    }

    fn row(&mut self, width: Option<usize>) {
        let now = self.started.elapsed().as_nanos();
        self.first_ns.get_or_insert(now);
        self.last_ns = Some(now);
        self.rows = self.rows.saturating_add(1);
        self.logical_slot_bytes = self
            .logical_slot_bytes
            .zip(width)
            .map(|(total, width)| total.saturating_add(width));
    }
}

impl Drop for CursorTrace {
    fn drop(&mut self) {
        let cpu = measured_cpu(self.cpu_start);
        let status = if self.complete {
            if self.rows == 0 { "ok_empty" } else { "ok" }
        } else {
            "error_or_cancelled"
        };
        crate::cte_diagnostics::record_route("vector", "consumer_cursor_close", || {
            format!(
                "cte_scope={} cte_ordinal={} ref_factor={} select_position={} source_index={} consumer={} consumer_instance={} producer_run=1 memo_generation=1 rows={} logical_slot_bytes={} logical_slot_basis=fixed_width_including_null_excludes_validity read_payload_bytes=unavailable first_ns={} last_ns={} wall_ns={} cpu_ns={} cpu_scope=thread_cursor_open_to_close_inclusive status={}",
                self.reference.id.scope,
                self.reference.id.ordinal,
                self.reference.factor,
                crate::cte_diagnostics::position(self.reference.select_position),
                self.reference.source_index,
                self.consumer,
                self.instance,
                self.rows,
                crate::cte_diagnostics::optional(self.logical_slot_bytes),
                crate::cte_diagnostics::optional(self.first_ns),
                crate::cte_diagnostics::optional(self.last_ns),
                self.started.elapsed().as_nanos(),
                cpu_text(cpu),
                status
            )
        });
    }
}

// Construct even the query ID only after the shared sink has reserved a slot.
macro_rules! trace_event {
    ($query_id:ident, $($args:tt)*) => {
        crate::cte_diagnostics::write_diagnostic_with(|buffer| {
            let $query_id = crate::batch::telemetry_query_id();
            buffer.write_fmt(format_args!($($args)*))
        })
    };
}

#[cfg(test)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct TestMetrics {
    pub(super) starts: usize,
    pub(super) completes: usize,
    pub(super) source_rows: usize,
    pub(super) spool_rows: usize,
    pub(super) max_rows: usize,
    pub(super) join_rows: usize,
}

#[cfg(test)]
thread_local! {
    pub(super) static TEST_METRICS: std::cell::Cell<TestMetrics> = std::cell::Cell::new(TestMetrics::default());
    pub(super) static TEST_CTE_DETAIL: std::cell::RefCell<Option<TestCteDetail>> = const { std::cell::RefCell::new(None) };
    pub(super) static TEST_CANCEL_AFTER_APPEND: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    pub(super) static TEST_AFTER_CTE_JOIN: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    pub(super) static TEST_CANCEL_BEFORE_CURSOR_NEXT: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

#[cfg(test)]
#[derive(Debug)]
pub(super) struct TestCteDetail {
    pub(super) has_query_id: bool,
    pub(super) complete: bool,
    pub(super) spool_rows: usize,
    pub(super) payload_bytes: Option<usize>,
    pub(super) capacity_bytes: Option<usize>,
    pub(super) spool_budget_bytes: Option<usize>,
    pub(super) max_rows: usize,
    pub(super) max_bytes: Option<usize>,
    pub(super) join_rows: usize,
    pub(super) join_bytes: Option<usize>,
    pub(super) max_first_ns: Option<u128>,
    pub(super) max_last_ns: Option<u128>,
    pub(super) join_first_ns: Option<u128>,
    pub(super) join_last_ns: Option<u128>,
}

struct ExecutionTrace<'a> {
    id: CteId,
    max_reference: crate::sql::CteReference,
    join_reference: crate::sql::CteReference,
    budget: &'a Budget,
    error_code: Option<u16>,
    enabled: bool,
    detailed: bool,
    started: std::time::Instant,
    phase_started: std::time::Instant,
    phase: u8,
    complete: bool,
    success: bool,
    output_empty: bool,
    scan_starts: usize,
    physical_scan_id: Option<u64>,
    source_rows: usize,
    spool_rows: usize,
    appended_rows: usize,
    spool_bytes: usize,
    max_rows: usize,
    join_rows: usize,
    producer_us: u128,
    scan_group_us: u128,
    scan_group_complete: bool,
    append_seal_us: u128,
    max_us: u128,
    join_us: u128,
    join_read_us: u128,
    join_read_started: Option<std::time::Instant>,
    append_ns: u128,
    seal_ns: u128,
    payload_bytes: Option<usize>,
    capacity_bytes: Option<usize>,
    capacity_peak_bytes: Option<usize>,
    spool_budget_bytes: Option<usize>,
    max_bytes: Option<usize>,
    join_bytes: Option<usize>,
    max_first_ns: Option<u128>,
    max_last_ns: Option<u128>,
    join_first_ns: Option<u128>,
    join_last_ns: Option<u128>,
    max_open_ns: Option<u128>,
    max_close_ns: Option<u128>,
    join_open_ns: Option<u128>,
    join_close_ns: Option<u128>,
}

impl Drop for ExecutionTrace<'_> {
    fn drop(&mut self) {
        match self.phase {
            0 => self.producer_us = self.phase_started.elapsed().as_micros(),
            1 => self.max_us = self.phase_started.elapsed().as_micros(),
            2 => self.join_us = self.phase_started.elapsed().as_micros(),
            _ => {}
        }
        if let Some(started) = self.join_read_started {
            self.join_read_us = started.elapsed().as_micros();
        }
        if self.max_open_ns.is_some() && self.max_close_ns.is_none() {
            self.max_close_ns = Some(self.started.elapsed().as_nanos());
        }
        if self.join_open_ns.is_some() && self.join_close_ns.is_none() {
            self.join_close_ns = Some(self.started.elapsed().as_nanos());
        }
        #[cfg(test)]
        TEST_METRICS.set(TestMetrics {
            starts: 1,
            completes: usize::from(self.complete),
            source_rows: self.source_rows,
            spool_rows: self.spool_rows,
            max_rows: self.max_rows,
            join_rows: self.join_rows,
        });
        if self.enabled {
            let status = if self.success { "ok" } else { "error" };
            trace_event!(
                query_id,
                "mors_exec query_id={query_id} operator=cte_terminal cte_scope={} cte_ordinal={} status={status} starts=1 completes={} source_scans={} source_rows={} spool_rows={} spool_bytes={} max_rows={} join_rows={} producer_us={} scan_group_us={} append_seal_us={} max_us={} join_read_us={} join_us={} total_us={} query_used={}",
                self.id.scope,
                self.id.ordinal,
                usize::from(self.complete),
                self.scan_starts,
                self.source_rows,
                self.spool_rows,
                self.spool_bytes,
                self.max_rows,
                self.join_rows,
                self.producer_us,
                self.scan_group_us,
                self.append_seal_us,
                self.max_us,
                self.join_read_us,
                self.join_us,
                self.started.elapsed().as_micros(),
                self.budget.used()
            );
        }
        if self.detailed {
            #[cfg(test)]
            TEST_CTE_DETAIL.with(|slot| {
                *slot.borrow_mut() = Some(TestCteDetail {
                    has_query_id: crate::batch::test_has_query_id(),
                    complete: self.complete,
                    spool_rows: self.spool_rows,
                    payload_bytes: self.payload_bytes,
                    capacity_bytes: self.capacity_bytes,
                    spool_budget_bytes: self.spool_budget_bytes,
                    max_rows: self.max_rows,
                    max_bytes: self.max_bytes,
                    join_rows: self.join_rows,
                    join_bytes: self.join_bytes,
                    max_first_ns: self.max_first_ns,
                    max_last_ns: self.max_last_ns,
                    join_first_ns: self.join_first_ns,
                    join_last_ns: self.join_last_ns,
                });
            });
            let status = if self.success {
                if self.output_empty { "ok_empty" } else { "ok" }
            } else if self.error_code == Some(1317) {
                "cancelled"
            } else {
                "error"
            };
            // The monotonic offsets share the producer's start as origin;
            // absent values remain absent, including on partial execution.
            use crate::cte_diagnostics::{optional, position};
            crate::cte_diagnostics::record_route("vector", "terminal", || {
                format!(
                    "cte_scope={} cte_ordinal={} producer_run=1 memo_generation={} status={status} starts=1 completes={} scan_starts={} scan_rows={} appended_rows={} spool_rows={} payload_bytes={} capacity_bytes={} capacity_peak_bytes={} capacity_peak_scope=append_and_slot_growth_vector_capacity spool_budget_bytes={} append_wall_ns={} seal_wall_ns={} cpu_ns=unavailable max_ref_factor={} max_select_position={} max_source_index={} max_slots={} max_rows={} max_slot_bytes={} max_open_ns={} max_first_ns={} max_last_ns={} max_close_ns={} max_wall_us={} join_ref_factor={} join_select_position={} join_source_index={} join_slots={} join_rows={} join_slot_bytes={} slot_bytes_basis=logical_fixed_width_including_null_excludes_validity join_open_ns={} join_first_ns={} join_last_ns={} join_close_ns={} join_read_wall_us={} producer_wall_us={} scan_group_wall_us={} total_wall_us={} input_scan_id={} physical_scan_id={}",
                    self.id.scope,
                    self.id.ordinal,
                    if self.complete { "1" } else { "none" },
                    usize::from(self.complete),
                    self.scan_starts,
                    self.source_rows,
                    self.appended_rows,
                    self.spool_rows,
                    optional(self.payload_bytes),
                    optional(self.capacity_bytes),
                    optional(self.capacity_peak_bytes),
                    optional(self.spool_budget_bytes),
                    self.append_ns,
                    self.seal_ns,
                    self.max_reference.factor,
                    position(self.max_reference.select_position),
                    self.max_reference.source_index,
                    usize::from(self.max_open_ns.is_some()),
                    self.max_rows,
                    optional(self.max_bytes),
                    optional(self.max_open_ns),
                    optional(self.max_first_ns),
                    optional(self.max_last_ns),
                    optional(self.max_close_ns),
                    self.max_us,
                    self.join_reference.factor,
                    position(self.join_reference.select_position),
                    self.join_reference.source_index,
                    2 * usize::from(self.join_open_ns.is_some()),
                    self.join_rows,
                    optional(self.join_bytes),
                    optional(self.join_open_ns),
                    optional(self.join_first_ns),
                    optional(self.join_last_ns),
                    optional(self.join_close_ns),
                    self.join_read_us,
                    self.producer_us,
                    optional(self.scan_group_complete.then_some(self.scan_group_us)),
                    self.started.elapsed().as_micros(),
                    if self.scan_starts == 0 {
                        "none"
                    } else {
                        "typed_cte_input_1"
                    },
                    optional(self.physical_scan_id),
                )
            });
        }
    }
}

struct IntegerGroup {
    key: Option<i64>,
    sum: DecimalSum,
}

/// Sorted slots preserve each group's input order while bounding allocation.
struct IntegerGroups {
    groups: Vec<IntegerGroup>,
    slots: Reservation,
    budget: Budget,
    kind: Kind,
    failed: bool,
}

impl IntegerGroups {
    fn new(budget: &Budget, kind: Kind) -> Result<Self> {
        Ok(Self {
            groups: Vec::new(),
            slots: budget.reserve(0)?,
            budget: budget.clone(),
            kind,
            failed: false,
        })
    }

    fn push(
        &mut self,
        key: BatchValue<'_>,
        amount: BatchValue<'_>,
        cancel: &AtomicBool,
    ) -> Result<()> {
        if self.failed {
            return Err(bad("CTE groups already failed"));
        }
        self.failed = true;
        self.push_inner(key, amount, cancel)?;
        self.failed = false;
        Ok(())
    }

    fn push_inner(
        &mut self,
        key: BatchValue<'_>,
        amount: BatchValue<'_>,
        cancel: &AtomicBool,
    ) -> Result<()> {
        check_cancel(cancel)?;
        let key = match key {
            BatchValue::Null => None,
            BatchValue::Int(v) => Some(v),
            BatchValue::UInt(v) => {
                Some(i64::try_from(v).map_err(|_| bad("invalid CTE integer group key"))?)
            }
            _ => return Err(bad("invalid CTE integer group key")),
        };
        let index = match self.groups.binary_search_by_key(&key, |group| group.key) {
            Ok(index) => index,
            Err(index) => {
                if self.groups.len() == self.groups.capacity() {
                    let capacity = self.groups.capacity().saturating_mul(2).max(4);
                    let bytes = capacity
                        .checked_mul(size_of::<IntegerGroup>())
                        .filter(|bytes| *bytes <= isize::MAX as usize)
                        .ok_or_else(|| Error::resource("CTE group slots overflow"))?;
                    let ticket = self.budget.reserve(bytes)?;
                    let mut replacement = Vec::with_capacity(capacity);
                    replacement.append(&mut self.groups);
                    self.groups = replacement;
                    self.slots = ticket;
                }
                let sum = DecimalSum::new(self.kind.clone(), &self.budget)?;
                self.groups.insert(index, IntegerGroup { key, sum });
                index
            }
        };
        self.groups[index].sum.push_value(amount)
    }

    fn finish(self, out: &mut Builder<'_>) -> Result<()> {
        use crate::batch::DataBatch;
        use crate::types::Cell;
        if self.failed {
            return Err(bad("CTE groups already failed"));
        }
        if out.schema.fields.len() != 2
            || !out.schema.fields[0].kind.is_integer()
            || out.schema.fields[0].kind == Kind::Uint64
            || out.schema.fields[1].kind != crate::aggregate::decimal_sum_result(&self.kind)
            || !out.budget.same_as(&self.budget)
        {
            return Err(bad("CTE group output schema or budget mismatch"));
        }
        let mut remaining = self.groups.len();
        let mut groups = self.groups.into_iter();
        while remaining != 0 {
            check_cancel(out.cancel)?;
            let count = remaining.min(1024);
            let bytes = count
                .checked_mul(2048)
                .and_then(|n| n.checked_add(4096))
                .ok_or_else(|| Error::resource("CTE output size overflow"))?;
            let ticket = out.budget.reserve(bytes)?;
            let mut batch = DataBatch::new_empty(out.schema, None)?;
            for group in groups.by_ref().take(count) {
                check_cancel(out.cancel)?;
                let key = group.key.map_or(Cell::Null, Cell::Int);
                let sum = group.sum.finish()?;
                batch.push_projected_value(0, &key)?;
                batch.push_projected_value(1, sum.value())?;
                batch.finish_projected_row();
            }
            out.append(DataChunk::from_batch(batch, ticket)?)?;
            remaining -= count;
        }
        Ok(())
    }
}

enum State {
    Idle,
    Building,
    Ready(Batches),
    Failed,
}

struct Batches {
    chunks: Vec<DataChunk>,
    _slots: Reservation,
}

struct Builder<'a> {
    schema: &'a Schema,
    budget: &'a Budget,
    cancel: &'a AtomicBool,
    chunks: Vec<DataChunk>,
    slots: Reservation,
    failed: bool,
    append_ns: Option<&'a std::cell::Cell<u128>>,
    append_cpu_ns: Option<&'a std::cell::Cell<Option<u64>>>,
    appended_rows: Option<&'a std::cell::Cell<usize>>,
    capacity_peak: Option<&'a std::cell::Cell<Option<usize>>>,
}

impl Builder<'_> {
    fn measure_capacity(&self, incoming: &DataChunk, extra_slots: usize) {
        let Some(peak) = self.capacity_peak else {
            return;
        };
        let current = self
            .chunks
            .iter()
            .chain(std::iter::once(incoming))
            .try_fold(
                self.chunks
                    .capacity()
                    .saturating_mul(size_of::<DataChunk>())
                    .saturating_add(extra_slots),
                |total, chunk| {
                    chunk
                        .cte_allocation()
                        .map(|(_, capacity, _)| total.saturating_add(capacity))
                },
            );
        peak.set(
            peak.get()
                .zip(current)
                .map(|(peak, current)| peak.max(current)),
        );
    }

    fn append(&mut self, chunk: DataChunk) -> Result<()> {
        let started = self.append_ns.map(|_| std::time::Instant::now());
        if self.failed {
            return Err(bad("CTE builder already failed"));
        }
        self.failed = true;
        let cpu_start = self
            .append_cpu_ns
            .and_then(|_| crate::scan_diagnostic::thread_cpu_ns());
        let result = self.append_inner(chunk);
        if let Some(total) = self.append_cpu_ns {
            total.set(
                total
                    .get()
                    .zip(measured_cpu(cpu_start))
                    .map(|(total, delta)| total.saturating_add(delta)),
            );
        }
        if let (Some(started), Some(total)) = (started, self.append_ns) {
            total.set(total.get().saturating_add(started.elapsed().as_nanos()));
        }
        if result.is_ok() {
            self.failed = false;
            if let Some(rows) = self.appended_rows {
                rows.set(
                    rows.get()
                        .saturating_add(self.chunks.last().unwrap().selected().len()),
                );
            }
            #[cfg(test)]
            if TEST_CANCEL_AFTER_APPEND.get() {
                self.cancel
                    .store(true, std::sync::atomic::Ordering::Release);
            }
        }
        result
    }

    fn append_inner(&mut self, chunk: DataChunk) -> Result<()> {
        check_cancel(self.cancel)?;
        if !chunk.budget().same_as(self.budget)
            || chunk.columns().len() != self.schema.fields.len()
            || chunk
                .columns()
                .iter()
                .zip(&self.schema.fields)
                .any(|(column, field)| !column.matches_cte_kind(&field.kind))
        {
            return Err(bad("CTE batch schema or budget mismatch"));
        }
        self.measure_capacity(&chunk, 0);
        if self.chunks.len() == self.chunks.capacity() {
            let capacity = self.chunks.capacity().saturating_mul(2).max(4);
            let bytes = capacity
                .checked_mul(size_of::<DataChunk>())
                .filter(|bytes| *bytes <= isize::MAX as usize)
                .ok_or_else(|| Error::resource("CTE batch slots overflow"))?;
            let ticket = self.budget.reserve(bytes)?;
            let mut replacement = Vec::with_capacity(capacity);
            self.measure_capacity(
                &chunk,
                replacement
                    .capacity()
                    .saturating_mul(size_of::<DataChunk>()),
            );
            replacement.append(&mut self.chunks);
            self.chunks = replacement;
            self.slots = ticket;
        }
        self.chunks.push(chunk);
        Ok(())
    }
}

struct CteSpool<'a> {
    id: CteId,
    schema: &'a Schema,
    budget: &'a Budget,
    state: State,
    measure: bool,
    append_ns: u128,
    seal_ns: u128,
    append_cpu_ns: Option<u64>,
    seal_cpu_ns: Option<u64>,
    appended_rows: usize,
    capacity_peak_bytes: Option<usize>,
}

impl<'a> CteSpool<'a> {
    fn new(id: CteId, schema: &'a Schema, budget: &'a Budget) -> Self {
        Self {
            id,
            schema,
            budget,
            state: State::Idle,
            measure: false,
            append_ns: 0,
            seal_ns: 0,
            append_cpu_ns: None,
            seal_cpu_ns: None,
            appended_rows: 0,
            capacity_peak_bytes: None,
        }
    }

    fn materialize(
        &mut self,
        id: CteId,
        cancel: &AtomicBool,
        build: impl FnOnce(&mut Builder<'_>) -> Result<()>,
    ) -> Result<()> {
        if id != self.id || !matches!(self.state, State::Idle) {
            return Err(bad("CTE spool is not idle or identity differs"));
        }
        self.state = State::Building;
        let append_ns = std::cell::Cell::new(0u128);
        let append_cpu_ns = std::cell::Cell::new(Some(0u64));
        let appended_rows = std::cell::Cell::new(0usize);
        let capacity_peak = std::cell::Cell::new(Some(0usize));
        let result = (|| {
            check_cancel(cancel)?;
            let mut builder = Builder {
                schema: self.schema,
                budget: self.budget,
                cancel,
                chunks: Vec::new(),
                slots: self.budget.reserve(0)?,
                failed: false,
                append_ns: self.measure.then_some(&append_ns),
                append_cpu_ns: self.measure.then_some(&append_cpu_ns),
                appended_rows: self.measure.then_some(&appended_rows),
                capacity_peak: self.measure.then_some(&capacity_peak),
            };
            build(&mut builder)?;
            if builder.failed {
                return Err(bad("CTE builder failed"));
            }
            check_cancel(cancel)?;
            Ok(Batches {
                chunks: builder.chunks,
                _slots: builder.slots,
            })
        })();
        self.append_ns = append_ns.get();
        self.append_cpu_ns = self.measure.then(|| append_cpu_ns.get()).flatten();
        self.appended_rows = appended_rows.get();
        self.capacity_peak_bytes = self.measure.then(|| capacity_peak.get()).flatten();
        match result {
            Ok(batches) => {
                let started = self.measure.then(std::time::Instant::now);
                let cpu_start = self
                    .measure
                    .then(crate::scan_diagnostic::thread_cpu_ns)
                    .flatten();
                self.state = State::Ready(batches);
                if self.measure {
                    self.seal_cpu_ns = measured_cpu(cpu_start);
                }
                if let Some(started) = started {
                    self.seal_ns = started.elapsed().as_nanos();
                }
                Ok(())
            }
            Err(error) => {
                self.state = State::Failed;
                Err(error)
            }
        }
    }

    fn open(&self, id: CteId) -> Result<CteCursor<'_>> {
        if id != self.id {
            return Err(bad("CTE spool identity differs"));
        }
        let State::Ready(batches) = &self.state else {
            return Err(bad("CTE spool is not sealed"));
        };
        Ok(CteCursor { batches, offset: 0 })
    }
}

struct CteCursor<'a> {
    batches: &'a Batches,
    offset: usize,
}

impl<'a> CteCursor<'a> {
    fn next(&mut self, cancel: &AtomicBool) -> Result<Option<&'a DataChunk>> {
        #[cfg(test)]
        if TEST_CANCEL_BEFORE_CURSOR_NEXT.get() {
            cancel.store(true, std::sync::atomic::Ordering::Release);
        }
        check_cancel(cancel)?;
        let batch = self.batches.chunks.get(self.offset);
        if batch.is_some() {
            self.offset += 1;
        }
        Ok(batch)
    }
}

impl super::plan::CtePlan {
    pub(super) fn run(
        &self,
        mut reply: crate::types::Reply,
        view: &crate::storage::View<'_>,
        budget: &Budget,
        cancel: &AtomicBool,
        io: &crate::rocks::ScanIo<'_>,
        diagnostics: (bool, bool),
    ) -> Result<crate::types::Reply> {
        use crate::batch::SlotId;
        use crate::decimal::{FixedDecimal, fixed_compiled_arithmetic};
        use crate::storage::column_engine_read::ScanSpec;
        use crate::types::{Cell, MAX_RESPONSE, storage};
        use sqlparser::ast::BinaryOperator;
        use std::time::Instant;

        let (trace, detailed) = diagnostics;
        let started = Instant::now();
        let mut stats = ExecutionTrace {
            id: self.id,
            max_reference: self.max_reference,
            join_reference: self.join_reference,
            budget,
            error_code: None,
            enabled: trace,
            detailed,
            started,
            phase_started: started,
            phase: 0,
            complete: false,
            success: false,
            output_empty: false,
            scan_starts: 0,
            physical_scan_id: None,
            source_rows: 0,
            spool_rows: 0,
            appended_rows: 0,
            spool_bytes: 0,
            max_rows: 0,
            join_rows: 0,
            producer_us: 0,
            scan_group_us: 0,
            scan_group_complete: false,
            append_seal_us: 0,
            max_us: 0,
            join_us: 0,
            join_read_us: 0,
            join_read_started: None,
            append_ns: 0,
            seal_ns: 0,
            payload_bytes: None,
            capacity_bytes: None,
            capacity_peak_bytes: None,
            spool_budget_bytes: None,
            max_bytes: Some(0),
            join_bytes: Some(0),
            max_first_ns: None,
            max_last_ns: None,
            join_first_ns: None,
            join_last_ns: None,
            max_open_ns: None,
            max_close_ns: None,
            join_open_ns: None,
            join_close_ns: None,
        };
        let result = (|| {
            let mut spool = CteSpool::new(self.id, &self.schema, budget);
            spool.measure = detailed;
            if trace {
                trace_event!(
                    query_id,
                    "mors_exec query_id={query_id} route=vector operator=cte_producer_start cte_scope={} cte_ordinal={} starts=1",
                    self.id.scope,
                    self.id.ordinal
                );
            }
            let materialized = spool.materialize(self.id, cancel, |builder| {
            let mut groups = IntegerGroups::new(budget, self.input.product.result().clone())?;
            let scan_started = Instant::now();
            let scan_cpu_start = detailed.then(crate::scan_diagnostic::thread_cpu_ns).flatten();
            let scan_result = view.with_scan_with_io(
                &self.input.name,
                &ScanSpec::default(),
                budget,
                cancel,
                Some(io),
                |source| {
                    stats.scan_starts = 1;
                    let _producer_scope = crate::cte_diagnostics::enter_producer(detailed.then_some(crate::cte_diagnostics::Producer { run: 1, declaration: Some(self.id) }));
                    let mut physical_scan = crate::cte_diagnostics::PhysicalScan::start("vector", "morsel_stream", None, None);
                    stats.physical_scan_id = physical_scan.as_ref().map(|scan| scan.id());
                    if detailed {
                        crate::cte_diagnostics::record_route("vector", "input_scan_start", || format!("producer_run=1 input_scan_id=typed_cte_input_1 physical_scan_id={}", crate::cte_diagnostics::optional(physical_scan.as_ref().map(|scan| scan.id()))));
                    }
                    let result = source.for_each_morsel_with_io(cancel, Some(io), |morsel, io| {
                        let batch =
                            source.decode_with_io(morsel, &self.input.mask, None, cancel, io)?;
                        let batch = batch.chunk();
                        if let Some(scan) = &mut physical_scan { scan.rows(batch.selected().len()); }
                        stats.source_rows =
                            stats.source_rows.saturating_add(batch.selected().len());
                        for row in 0..batch.selected().len() {
                            check_cancel(cancel)?;
                            if !self.input.predicate.matches_values(true, |column| {
                                batch.value(
                                    SlotId(
                                        column
                                            .try_into()
                                            .map_err(|_| bad("invalid filter slot"))?,
                                    ),
                                    row,
                                )
                            })? {
                                continue;
                            }
                            let price = batch.value(self.input.price, row)?;
                            let discount = batch.value(self.input.discount, row)?;
                            let amount = if price.is_null() || discount.is_null() {
                                BatchValue::Null
                            } else {
                                let price =
                                    price.fixed().ok_or_else(|| bad("invalid CTE price"))?;
                                let discount = discount
                                    .fixed()
                                    .ok_or_else(|| bad("invalid CTE discount"))?;
                                let one = FixedDecimal {
                                    coefficient: 1,
                                    scale: 0,
                                };
                                let reduction = fixed_compiled_arithmetic(
                                    &BinaryOperator::Minus,
                                    one,
                                    discount,
                                    &self.input.reduction,
                                )
                                .ok_or_else(|| bad("invalid CTE reduction"))?;
                                BatchValue::Decimal(
                                    fixed_compiled_arithmetic(
                                        &BinaryOperator::Multiply,
                                        price,
                                        reduction,
                                        &self.input.product,
                                    )
                                    .ok_or_else(|| bad("invalid CTE product"))?,
                                )
                            };
                            groups.push(batch.value(self.input.group, row)?, amount, cancel)?;
                        }
                        Ok(true)
                    });
                    if let Some(scan) = &mut physical_scan { scan.finish(&result); }
                    if detailed {
                        let status = match &result {
                            Err(error) if error.code == 1317 => "cancelled",
                            Err(_) => "error",
                            Ok(()) if stats.source_rows == 0 => "ok_empty",
                            Ok(()) => "ok",
                        };
                        crate::cte_diagnostics::record_route("vector", "input_scan_terminal", || format!("producer_run=1 input_scan_id=typed_cte_input_1 physical_scan_id={} rows={} status={status}", crate::cte_diagnostics::optional(physical_scan.as_ref().map(|scan| scan.id())), stats.source_rows));
                    }
                    result
                },
            );
            if detailed {
                let scan_cpu = measured_cpu(scan_cpu_start);
                crate::cte_diagnostics::record_route("vector", "stage_cpu", || format!("cte_scope={} cte_ordinal={} producer_run=1 stage=scan_group cpu_ns={} wall_ns={} cpu_scope=thread_inclusive_scan_decode_group_io_callbacks status={}", self.id.scope, self.id.ordinal, cpu_text(scan_cpu), scan_started.elapsed().as_nanos(), stage_status(&scan_result)));
            }
            scan_result?;
            stats.scan_group_us = scan_started.elapsed().as_micros();
            stats.scan_group_complete = true;
            let append_started = Instant::now();
            let result = groups.finish(builder);
            stats.append_seal_us = append_started.elapsed().as_micros();
            result
        });
            stats.append_ns = spool.append_ns;
            stats.seal_ns = spool.seal_ns;
            stats.appended_rows = spool.appended_rows;
            stats.capacity_peak_bytes = spool.capacity_peak_bytes;
            if detailed {
                crate::cte_diagnostics::record_route("vector", "stage_cpu", || {
                    format!(
                        "cte_scope={} cte_ordinal={} producer_run=1 stage=append_seal append_cpu_ns={} append_wall_ns={} seal_cpu_ns={} seal_wall_ns={} cpu_scope=append_calls_and_ready_transition status={}",
                        self.id.scope,
                        self.id.ordinal,
                        cpu_text(spool.append_cpu_ns),
                        spool.append_ns,
                        cpu_text(spool.seal_cpu_ns),
                        spool.seal_ns,
                        stage_status(&materialized)
                    )
                });
            }
            materialized?;
            stats.complete = true;
            stats.producer_us = started.elapsed().as_micros();
            stats.append_seal_us = stats.producer_us.saturating_sub(stats.scan_group_us);
            stats.spool_bytes = budget.used();
            if let State::Ready(batches) = &spool.state {
                stats.spool_rows = batches
                    .chunks
                    .iter()
                    .map(|batch| batch.selected().len())
                    .sum();
                if detailed {
                    let usage = batches.chunks.iter().try_fold(
                        (
                            0usize,
                            batches.chunks.capacity() * size_of::<DataChunk>(),
                            batches._slots.bytes(),
                        ),
                        |(payload, capacity, proxy), batch| {
                            let (p, c, b) = batch.cte_allocation()?;
                            Some((
                                payload.saturating_add(p),
                                capacity.saturating_add(c),
                                proxy.saturating_add(b),
                            ))
                        },
                    );
                    if let Some((payload, capacity, proxy)) = usage {
                        stats.payload_bytes = Some(payload);
                        stats.capacity_bytes = Some(capacity);
                        stats.spool_budget_bytes = Some(proxy);
                    }
                }
            }
            if trace {
                trace_event!(
                    query_id,
                    "mors_exec query_id={query_id} operator=cte_seal cte_scope={} cte_ordinal={} starts=1 completes=1 source_rows={} spool_rows={} spool_bytes={} producer_us={}",
                    self.id.scope,
                    self.id.ordinal,
                    stats.source_rows,
                    stats.spool_rows,
                    stats.spool_bytes,
                    stats.producer_us
                );
                trace_event!(
                    query_id,
                    "mors_exec query_id={query_id} operator=cte_max_start cte_scope={} cte_ordinal={}",
                    self.id.scope,
                    self.id.ordinal
                );
            }
            let mut rows = 0usize;
            let mut maximum: Option<FixedDecimal> = None;
            let max_started = Instant::now();
            stats.phase = 1;
            stats.phase_started = max_started;
            let mut cursor_trace = detailed.then(|| CursorTrace::new(self.max_reference, "max"));
            let mut cursor = spool.open(self.id)?;
            if detailed {
                stats.max_open_ns = Some(started.elapsed().as_nanos());
            }
            while let Some(batch) = cursor.next(cancel)? {
                rows = rows.saturating_add(batch.selected().len());
                for row in 0..batch.selected().len() {
                    check_cancel(cancel)?;
                    let value = batch.value(SlotId(1), row)?;
                    stats.max_rows += 1;
                    if detailed {
                        if let Some(trace) = &mut cursor_trace {
                            trace.row(batch.cte_slot_width(SlotId(1)));
                        }
                        let now = started.elapsed().as_nanos();
                        stats.max_first_ns.get_or_insert(now);
                        stats.max_last_ns = Some(now);
                        stats.max_bytes = stats
                            .max_bytes
                            .zip(batch.cte_slot_width(SlotId(1)))
                            .map(|(total, width)| total.saturating_add(width));
                    }
                    if value.is_null() {
                        continue;
                    }
                    let value = value.fixed().ok_or_else(|| bad("invalid CTE maximum"))?;
                    if maximum
                        .map(|old| {
                            crate::decimal::compare_fixed(value, old)
                                .ok_or_else(|| bad("CTE maximum overflow"))
                        })
                        .transpose()?
                        .is_none_or(|order| order.is_gt())
                    {
                        maximum = Some(value);
                    }
                }
            }
            let max_time = max_started.elapsed();
            if let Some(trace) = &mut cursor_trace {
                trace.complete = true;
            }
            drop(cursor_trace);
            if detailed {
                stats.max_close_ns = Some(started.elapsed().as_nanos());
            }
            stats.max_us = max_time.as_micros();
            if trace {
                trace_event!(
                    query_id,
                    "mors_exec query_id={query_id} operator=cte_max_complete cte_scope={} cte_ordinal={} max_rows={rows} max_us={}",
                    self.id.scope,
                    self.id.ordinal,
                    max_time.as_micros()
                );
                trace_event!(
                    query_id,
                    "mors_exec query_id={query_id} operator=cte_join_start cte_scope={} cte_ordinal={}",
                    self.id.scope,
                    self.id.ordinal
                );
            }
            let join_started = Instant::now();
            stats.phase = 2;
            stats.phase_started = join_started;
            let _keys_ticket = budget.reserve(
                rows.checked_mul(std::mem::size_of::<i64>())
                    .ok_or_else(|| Error::resource("CTE join keys overflow"))?,
            )?;
            let mut keys = Vec::with_capacity(rows);
            let mut join_rows = 0usize;
            let join_read_started = Instant::now();
            stats.join_read_started = Some(join_read_started);
            let mut cursor_trace = detailed.then(|| CursorTrace::new(self.join_reference, "join"));
            let mut cursor = spool.open(self.id)?;
            if detailed {
                stats.join_open_ns = Some(started.elapsed().as_nanos());
            }
            while let Some(batch) = cursor.next(cancel)? {
                join_rows = join_rows.saturating_add(batch.selected().len());
                for row in 0..batch.selected().len() {
                    check_cancel(cancel)?;
                    let value = batch.value(SlotId(1), row)?;
                    let key = batch.value(SlotId(0), row)?;
                    stats.join_rows += 1;
                    if detailed {
                        if let Some(trace) = &mut cursor_trace {
                            trace.row(
                                batch
                                    .cte_slot_width(SlotId(1))
                                    .zip(batch.cte_slot_width(SlotId(0)))
                                    .map(|(value, key)| value.saturating_add(key)),
                            );
                        }
                        let now = started.elapsed().as_nanos();
                        stats.join_first_ns.get_or_insert(now);
                        stats.join_last_ns = Some(now);
                        stats.join_bytes = stats
                            .join_bytes
                            .zip(batch.cte_slot_width(SlotId(1)))
                            .zip(batch.cte_slot_width(SlotId(0)))
                            .map(|((total, value), key)| {
                                total.saturating_add(value).saturating_add(key)
                            });
                    }
                    if let (Some(max), Some(value), BatchValue::Int(key)) =
                        (maximum, value.fixed(), key)
                        && crate::decimal::compare_fixed(value, max)
                            == Some(std::cmp::Ordering::Equal)
                    {
                        keys.push(key);
                    }
                }
            }
            stats.join_read_us = join_read_started.elapsed().as_micros();
            if let Some(trace) = &mut cursor_trace {
                trace.complete = true;
            }
            drop(cursor_trace);
            if detailed {
                stats.join_close_ns = Some(started.elapsed().as_nanos());
            }
            stats.join_read_started = None;
            #[cfg(test)]
            TEST_AFTER_CTE_JOIN.set(true);
            let mut output = Vec::<(i64, usize, Vec<Cell>)>::new();
            let mut ticket = budget.reserve(0)?;
            let mut output_bound = 0usize;
            let mut encoded_bytes = 0usize;
            view.with_scan_with_io(
                &self.supplier,
                &ScanSpec::default(),
                budget,
                cancel,
                Some(io),
                |source| {
                    source.for_each_morsel_with_io(cancel, Some(io), |morsel, io| {
                        let batch =
                            source.decode_with_io(morsel, &self.supplier_mask, None, cancel, io)?;
                        let batch = batch.chunk();
                        for row in 0..batch.selected().len() {
                            check_cancel(cancel)?;
                            let BatchValue::Int(key) =
                                batch.value(SlotId(self.slots.supplier_key as u16), row)?
                            else {
                                continue;
                            };
                            if keys.binary_search(&key).is_err() {
                                continue;
                            }
                            let mut values = [BatchValue::Null; 4];
                            let mut bound = 2048usize;
                            for (index, value) in values.iter_mut().enumerate() {
                                *value =
                                    batch.value(SlotId(self.slots.projected[index] as u16), row)?;
                                if let BatchValue::Text(text) = value {
                                    bound = bound.saturating_add(text.len().saturating_mul(8));
                                }
                            }
                            output_bound = output_bound
                                .checked_add(bound)
                                .ok_or_else(|| Error::resource("CTE output overflow"))?;
                            ticket.resize(output_bound)?;
                            let mut row_values = values
                                .into_iter()
                                .map(BatchValue::into_cell)
                                .collect::<Vec<_>>();
                            row_values.push(maximum.expect("key implies maximum").into_cell());
                            encoded_bytes = encoded_bytes.saturating_add(
                                serde_json::to_vec(&row_values).map_err(storage)?.len(),
                            );
                            if encoded_bytes > MAX_RESPONSE {
                                return Err(Error::resource(
                                    "result/sort exceeds 8 MiB; reduce projection or data",
                                ));
                            }
                            output.push((key, output.len(), row_values));
                        }
                        Ok(true)
                    })
                },
            )?;
            output.sort_unstable_by_key(|(key, ordinal, _)| (*key, *ordinal));
            reply.rows = output.into_iter().map(|(_, _, values)| values).collect();
            stats.join_us = join_started.elapsed().as_micros();
            stats.phase = 3;
            if trace {
                trace_event!(
                    query_id,
                    "mors_exec query_id={query_id} operator=cte_join join_rows={join_rows} output_rows={} join_us={} total_us={}",
                    reply.rows.len(),
                    join_started.elapsed().as_micros(),
                    started.elapsed().as_micros()
                );
            }
            Ok(reply)
        })();
        stats.success = result.is_ok();
        stats.output_empty = result.as_ref().is_ok_and(|reply| reply.rows.is_empty());
        stats.error_code = result.as_ref().err().map(|error: &Error| error.code);
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::batch::SlotId;
    use crate::execute::{chunk, schema};
    use crate::types::{Cell, Kind};
    use std::sync::atomic::Ordering;

    fn id() -> CteId {
        CteId {
            scope: 0,
            ordinal: 0,
        }
    }

    #[test]
    fn w4_p1f3_typed_allocation_and_two_cursors() {
        let parent = Budget::new(1_000_000);
        let budget = Budget::with_parent(1_000_000, &parent);
        let output = schema(vec![Kind::Int, Kind::Decimal(38, 2)]);
        let cancel = AtomicBool::new(false);
        let mut groups = IntegerGroups::new(&budget, Kind::Decimal(15, 2)).unwrap();
        groups
            .push(BatchValue::Null, BatchValue::Null, &cancel)
            .unwrap();
        let value = Cell::Decimal("1.25".into());
        groups
            .push(BatchValue::Int(1), BatchValue::from_cell(&value), &cancel)
            .unwrap();
        let mut spool = CteSpool::new(id(), &output, &budget);
        spool.measure = true;
        spool
            .materialize(id(), &cancel, |builder| groups.finish(builder))
            .unwrap();
        let mut max = spool.open(id()).unwrap();
        let mut join = spool.open(id()).unwrap();
        let batch = max.next(&cancel).unwrap().unwrap();
        assert!(std::ptr::eq(batch, join.next(&cancel).unwrap().unwrap()));
        let (payload, capacity, proxy) = batch.cte_allocation().unwrap();
        // Two physical slots per row, plus one validity word for each column.
        assert_eq!(payload, 2 * (8 + 16) + 2 * 8);
        assert!(capacity > payload);
        assert!(proxy >= capacity);
        assert_eq!(batch.cte_slot_width(SlotId(0)), Some(8));
        assert_eq!(batch.cte_slot_width(SlotId(1)), Some(16));
        assert!(max.next(&cancel).unwrap().is_none());
        assert!(join.next(&cancel).unwrap().is_none());
        drop(spool);
        assert_eq!((budget.used(), parent.used()), (0, 0));
    }

    #[test]
    fn w4_p1f3_spool_capacity_peak_includes_reallocation_overlap() {
        let budget = Budget::new(1_000_000);
        let output = schema(vec![Kind::Int]);
        let cancel = AtomicBool::new(false);
        let mut spool = CteSpool::new(id(), &output, &budget);
        spool.measure = true;
        spool
            .materialize(id(), &cancel, |builder| {
                for value in 0..5 {
                    builder.append(chunk(&[vec![Cell::Int(value)]], vec![Kind::Int], &budget))?;
                }
                Ok(())
            })
            .unwrap();
        let State::Ready(batches) = &spool.state else {
            panic!("expected sealed spool")
        };
        assert_eq!(batches.chunks.capacity(), 8);
        let final_capacity = batches
            .chunks
            .iter()
            .map(|chunk| chunk.cte_allocation().unwrap().1)
            .sum::<usize>()
            + batches.chunks.capacity() * size_of::<DataChunk>();
        assert_eq!(
            spool.capacity_peak_bytes,
            Some(final_capacity + 4 * size_of::<DataChunk>())
        );
        drop(spool);
        assert_eq!(budget.used(), 0);
    }

    #[test]
    fn w4_p1f3_partial_append_is_not_published() {
        let parent = Budget::new(100_000);
        let budget = Budget::with_parent(100_000, &parent);
        let output = schema(vec![Kind::Int]);
        let cancel = AtomicBool::new(false);
        for cancelled in [false, true] {
            let mut spool = CteSpool::new(id(), &output, &budget);
            spool.measure = true;
            let result = spool.materialize(id(), &cancel, |builder| {
                builder.append(chunk(&[vec![Cell::Int(7)]], vec![Kind::Int], &budget))?;
                if cancelled {
                    cancel.store(true, Ordering::SeqCst);
                    Ok(())
                } else {
                    Err(Error::resource("synthetic failure"))
                }
            });
            assert!(result.is_err());
            assert_eq!(spool.appended_rows, 1);
            assert!(spool.open(id()).is_err());
            drop(spool);
            assert_eq!((budget.used(), parent.used()), (0, 0));
            cancel.store(false, Ordering::SeqCst);
        }
    }

    #[test]
    fn w4_p1d2_integer_groups_exact_null_and_growth() {
        let parent = Budget::new(20_000_000);
        let budget = Budget::with_parent(20_000_000, &parent);
        let cancel = AtomicBool::new(false);
        let mut groups = IntegerGroups::new(&budget, Kind::Decimal(15, 2)).unwrap();
        for key in (0..10_000).rev() {
            groups
                .push(BatchValue::Int(key), BatchValue::Null, &cancel)
                .unwrap();
        }
        groups
            .push(BatchValue::Null, BatchValue::Null, &cancel)
            .unwrap();
        let one = Cell::Decimal("1.25".into());
        let two = Cell::Decimal("2.75".into());
        groups
            .push(BatchValue::Int(42), BatchValue::from_cell(&one), &cancel)
            .unwrap();
        groups
            .push(BatchValue::Int(42), BatchValue::from_cell(&two), &cancel)
            .unwrap();
        assert_eq!(groups.groups.len(), 10_001);
        let IntegerGroups { groups, slots, .. } = groups;
        drop(slots);
        assert_eq!(groups[0].key, None);
        let mut selected = groups.into_iter().filter(|group| group.key == Some(42));
        assert_eq!(
            selected.next().unwrap().sum.finish().unwrap().value(),
            &Cell::Decimal("4.00".into())
        );
        drop(selected);
        assert_eq!((budget.used(), parent.used()), (0, 0));
    }

    #[test]
    fn w4_p1d2_integer_groups_seal_typed_batches() {
        let parent = Budget::new(20_000_000);
        let budget = Budget::with_parent(20_000_000, &parent);
        let output = schema(vec![Kind::Int, Kind::Decimal(38, 2)]);
        let cancel = AtomicBool::new(false);
        let mut groups = IntegerGroups::new(&budget, Kind::Decimal(15, 2)).unwrap();
        let value = Cell::Decimal("1.25".into());
        for key in 0..1025 {
            groups
                .push(BatchValue::Int(key), BatchValue::from_cell(&value), &cancel)
                .unwrap();
        }
        let mut spool = CteSpool::new(id(), &output, &budget);
        spool
            .materialize(id(), &cancel, |out| groups.finish(out))
            .unwrap();
        let mut cursor = spool.open(id()).unwrap();
        let first = cursor.next(&cancel).unwrap().unwrap();
        assert_eq!(first.selected().len(), 1024);
        assert_eq!(
            first.value(SlotId(1), 0).unwrap().into_cell(),
            Cell::Decimal("1.25".into())
        );
        assert_eq!(cursor.next(&cancel).unwrap().unwrap().selected().len(), 1);
        assert!(cursor.next(&cancel).unwrap().is_none());
        drop(spool);
        assert_eq!((budget.used(), parent.used()), (0, 0));
    }

    #[test]
    fn w4_p1d2_spool_two_independent_cursors_and_empty() {
        let parent = Budget::new(100_000);
        let budget = Budget::with_parent(100_000, &parent);
        let schema = schema(vec![Kind::Int]);
        let cancel = AtomicBool::new(false);
        let mut spool = CteSpool::new(id(), &schema, &budget);
        assert!(spool.open(id()).is_err());
        spool
            .materialize(id(), &cancel, |out| {
                out.append(chunk(&[vec![Cell::Int(1)]], vec![Kind::Int], &budget))?;
                out.append(chunk(&[vec![Cell::Int(2)]], vec![Kind::Int], &budget))
            })
            .unwrap();
        let mut max = spool.open(id()).unwrap();
        let mut join = spool.open(id()).unwrap();
        let first = max.next(&cancel).unwrap().unwrap();
        assert!(std::ptr::eq(first, join.next(&cancel).unwrap().unwrap()));
        assert_eq!(
            max.next(&cancel)
                .unwrap()
                .unwrap()
                .value(SlotId(0), 0)
                .unwrap()
                .into_cell(),
            Cell::Int(2)
        );
        assert!(max.next(&cancel).unwrap().is_none());
        assert_eq!(
            join.next(&cancel)
                .unwrap()
                .unwrap()
                .value(SlotId(0), 0)
                .unwrap()
                .into_cell(),
            Cell::Int(2)
        );
        assert!(join.next(&cancel).unwrap().is_none());
        let mut join_first = spool.open(id()).unwrap();
        assert!(join_first.next(&cancel).unwrap().is_some());
        assert!(join_first.next(&cancel).unwrap().is_some());
        assert!(join_first.next(&cancel).unwrap().is_none());
        let mut max_second = spool.open(id()).unwrap();
        assert_eq!(
            max_second
                .next(&cancel)
                .unwrap()
                .unwrap()
                .value(SlotId(0), 0)
                .unwrap()
                .into_cell(),
            Cell::Int(1)
        );
        cancel.store(true, Ordering::SeqCst);
        assert_eq!(max_second.next(&cancel).err().unwrap().code, 1317);
        cancel.store(false, Ordering::SeqCst);
        assert_eq!(
            max_second
                .next(&cancel)
                .unwrap()
                .unwrap()
                .value(SlotId(0), 0)
                .unwrap()
                .into_cell(),
            Cell::Int(2)
        );
        assert!(spool.materialize(id(), &cancel, |_| Ok(())).is_err());
        drop(spool);
        assert_eq!((budget.used(), parent.used()), (0, 0));
        let mut empty = CteSpool::new(id(), &schema, &budget);
        empty.materialize(id(), &cancel, |_| Ok(())).unwrap();
        assert!(empty.open(id()).unwrap().next(&cancel).unwrap().is_none());
    }

    #[test]
    fn w4_p1d2_spool_failure_and_cancel_never_publish() {
        let parent = Budget::new(100_000);
        let budget = Budget::with_parent(100_000, &parent);
        let schema = schema(vec![Kind::Int]);
        let cancel = AtomicBool::new(false);
        let mut spool = CteSpool::new(id(), &schema, &budget);
        assert!(
            spool
                .materialize(id(), &cancel, |out| {
                    out.append(chunk(&[vec![Cell::Int(1)]], vec![Kind::Int], &budget))?;
                    Err(Error::resource("injected producer failure"))
                })
                .is_err()
        );
        assert!(spool.open(id()).is_err());
        assert!(spool.materialize(id(), &cancel, |_| Ok(())).is_err());
        drop(spool);
        assert_eq!((budget.used(), parent.used()), (0, 0));
        let mut spool = CteSpool::new(id(), &schema, &budget);
        assert!(
            spool
                .materialize(id(), &cancel, |out| {
                    out.append(chunk(&[vec![Cell::Int(1)]], vec![Kind::Int], &budget))?;
                    cancel.store(true, Ordering::SeqCst);
                    Ok(())
                })
                .is_err()
        );
        assert!(spool.open(id()).is_err());
        drop(spool);
        assert_eq!((budget.used(), parent.used()), (0, 0));
    }

    #[test]
    fn w4_p1d2_spool_budget_error_cannot_be_suppressed() {
        let parent = Budget::new(100_000);
        let budget = Budget::with_parent(100_000, &parent);
        let schema = schema(vec![Kind::Int]);
        let cancel = AtomicBool::new(false);
        let batch = chunk(&[vec![Cell::Int(1)]], vec![Kind::Int], &budget);
        let hold = budget.reserve(budget.remaining()).unwrap();
        let mut spool = CteSpool::new(id(), &schema, &budget);
        assert!(
            spool
                .materialize(id(), &cancel, |out| {
                    assert!(out.append(batch).is_err());
                    Ok(())
                })
                .is_err()
        );
        assert!(spool.open(id()).is_err());
        drop(spool);
        drop(hold);
        assert_eq!((budget.used(), parent.used()), (0, 0));
    }

    #[test]
    fn w4_p1d2_spool_rejects_foreign_identity_budget_and_width() {
        let parent = Budget::new(100_000);
        let budget = Budget::with_parent(100_000, &parent);
        let foreign = Budget::new(100_000);
        let schema = schema(vec![Kind::Int]);
        let cancel = AtomicBool::new(false);
        let mut spool = CteSpool::new(id(), &schema, &budget);
        let other = CteId {
            scope: 0,
            ordinal: 1,
        };
        assert!(spool.materialize(other, &cancel, |_| Ok(())).is_err());
        assert!(
            spool
                .materialize(id(), &cancel, |out| {
                    out.append(chunk(&[vec![Cell::Int(1)]], vec![Kind::Int], &foreign))
                })
                .is_err()
        );
        assert!(spool.open(id()).is_err());
        drop(spool);
        assert_eq!((budget.used(), parent.used(), foreign.used()), (0, 0, 0));
        let mut spool = CteSpool::new(id(), &schema, &budget);
        assert!(
            spool
                .materialize(id(), &cancel, |out| {
                    out.append(chunk(
                        &[vec![Cell::Int(1), Cell::Int(2)]],
                        vec![Kind::Int, Kind::Int],
                        &budget,
                    ))
                })
                .is_err()
        );
        drop(spool);
        assert_eq!((budget.used(), parent.used()), (0, 0));
        let mut spool = CteSpool::new(id(), &schema, &budget);
        assert!(
            spool
                .materialize(id(), &cancel, |out| {
                    out.append(chunk(
                        &[vec![Cell::Decimal("1.00".into())]],
                        vec![Kind::Decimal(15, 2)],
                        &budget,
                    ))
                })
                .is_err()
        );
        assert!(spool.open(id()).is_err());
        drop(spool);
        assert_eq!((budget.used(), parent.used()), (0, 0));
    }
}
