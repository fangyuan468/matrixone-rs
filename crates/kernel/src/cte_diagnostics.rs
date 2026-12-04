//! Statement-local, read-only CTE identity and event correlation.
use std::cell::{Cell, RefCell};
#[cfg(test)]
use std::io::Write;
use std::sync::Arc;
use std::time::Instant;

use sqlparser::ast::{Query, SetExpr};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct CteId {
    pub(crate) scope: usize,
    pub(crate) ordinal: usize,
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct CteReference {
    // Original factor ordinal, excluding factors introduced by inlining.
    pub(crate) factor: usize,
    pub(crate) id: CteId,
    // Original SELECT token and source position, before join reordering.
    pub(crate) select_position: Option<(u64, u64)>,
    pub(crate) source_index: usize,
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct Reference {
    pub(crate) binding: CteReference,
    pub(crate) consumer: &'static str,
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct Producer {
    pub(crate) run: u64,
    pub(crate) declaration: Option<CteId>,
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct Generation {
    pub(crate) number: u64,
    pub(crate) producer: Producer,
    pub(crate) ordered: bool,
}

pub(crate) fn declaration(id: Option<CteId>) -> String {
    id.map_or_else(
        || "none".to_owned(),
        |id| format!("{}:{}", id.scope, id.ordinal),
    )
}

pub(crate) fn optional<T: std::fmt::Display>(value: Option<T>) -> String {
    value.map_or_else(|| "none".to_owned(), |value| value.to_string())
}

pub(crate) fn position(value: Option<(u64, u64)>) -> String {
    value.map_or_else(
        || "unverified".to_owned(),
        |(line, col)| format!("{line}:{col}"),
    )
}

struct State {
    query_id: String,
    output: Arc<crate::scan_diagnostic::OutputState>,
    enabled: bool,
    trace_seen: Cell<bool>,
    references: Vec<CteReference>,
    source_suppressed: usize,
    current: Option<Reference>,
    producer: Option<Producer>,
    parallel_fallback: Option<(Producer, u64, u64, ScanBinding)>,
    parallel_success: Option<(Producer, u64, u64, ScanBinding)>,
    sequence: u64,
    next_run: u64,
    next_generation: u64,
    next_consumer: u64,
    started: Instant,
}

thread_local! {
    static CURRENT: RefCell<Option<State>> = const { RefCell::new(None) };
    #[cfg(test)]
    pub(crate) static TEST_EVENTS: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
}

pub(crate) struct Statement(Option<State>);

impl Statement {
    pub(crate) fn start(query_id: &str, enabled: bool) -> Self {
        let trace = std::env::var_os("MORS_EXEC_ROUTE_TRACE").is_some_and(|v| v == "1");
        if enabled || trace {
            crate::scan_diagnostic::initialize_output();
        }
        let state = (enabled || trace).then(|| State {
            query_id: query_id.to_owned(),
            output: Arc::default(),
            enabled,
            trace_seen: Cell::new(false),
            references: Vec::new(),
            source_suppressed: 0,
            current: None,
            producer: None,
            parallel_fallback: None,
            parallel_success: None,
            sequence: 0,
            next_run: 0,
            next_generation: 0,
            next_consumer: 0,
            started: Instant::now(),
        });
        Self(CURRENT.with(|current| current.replace(state)))
    }

    pub(crate) fn finish(&self, success: bool) {
        CURRENT.with(|current| {
            let current = current.borrow();
            if let Some(state) = current.as_ref() {
                let cte = state.enabled && !state.references.is_empty();
                if cte || state.trace_seen.get() {
                    let kind = if cte { "mors_cte" } else { "mors_exec" };
                    crate::scan_diagnostic::enqueue(
                        &state.output,
                        format_args!(
                            "{kind} query_id={} role=terminal sql_status={}",
                            state.query_id,
                            if success { "ok" } else { "error" }
                        ),
                        Some(false),
                    );
                }
                #[cfg(test)]
                {
                    if cte {
                        TEST_CTE_DROPPED.set(TEST_CTE_DROPPED.get() + state.output.lost_for_test());
                    }
                    if state.trace_seen.get() {
                        TEST_TRACE_DROPPED
                            .set(TEST_TRACE_DROPPED.get() + state.output.lost_for_test());
                    }
                }
            }
        });
    }
}

impl Drop for Statement {
    fn drop(&mut self) {
        CURRENT.with(|current| {
            current.replace(self.0.take());
        });
    }
}

pub(crate) fn install(references: Vec<CteReference>) {
    CURRENT.with(|current| {
        if let Some(state) = current.borrow_mut().as_mut().filter(|state| state.enabled) {
            state.references = references;
        }
    });
}

/// Stored view SQL is parsed from a different text and has a different coordinate space.
pub(crate) struct StoredSqlGuard;

pub(crate) fn stored_sql() -> StoredSqlGuard {
    CURRENT.with(|current| {
        if let Some(state) = current.borrow_mut().as_mut() {
            state.source_suppressed += 1;
        }
    });
    StoredSqlGuard
}

impl Drop for StoredSqlGuard {
    fn drop(&mut self) {
        CURRENT.with(|current| {
            if let Some(state) = current.borrow_mut().as_mut() {
                state.source_suppressed -= 1;
            }
        });
    }
}

/// A source is associated before join reordering, using only its original
/// SELECT token and FROM factor position. Ambiguous and synthetic nodes have
/// no association instead of borrowing another source's identity.
pub(crate) fn source(query: &Query, index: usize, consumer: &'static str) -> Option<Reference> {
    let SetExpr::Select(select) = query.body.as_ref() else {
        return None;
    };
    let pos = select.select_token.0.span.start;
    if pos.line == 0 || pos.column == 0 {
        return None;
    }
    CURRENT.with(|current| {
        let current = current.borrow();
        let state = current.as_ref()?;
        if state.source_suppressed != 0 {
            return None;
        }
        let mut matches = state.references.iter().filter(|reference| {
            reference.select_position == Some((pos.line, pos.column))
                && reference.source_index == index
        });
        let first = *matches.next()?;
        if matches.any(|other| other.id != first.id || other.factor != first.factor) {
            return None;
        }
        Some(Reference {
            binding: first,
            consumer,
        })
    })
}

pub(crate) fn single_source_consumer(query: &Query) -> &'static str {
    use sqlparser::ast::{Expr, SelectItem};
    let SetExpr::Select(select) = query.body.as_ref() else {
        return "direct";
    };
    if let [SelectItem::UnnamedExpr(Expr::Function(function))] = select.projection.as_slice()
        && function.name.to_string().eq_ignore_ascii_case("max")
    {
        "max"
    } else {
        "direct"
    }
}

pub(crate) struct ReferenceGuard(Option<Reference>);

pub(crate) fn enter(reference: Option<Reference>) -> ReferenceGuard {
    ReferenceGuard(CURRENT.with(|current| {
        current
            .borrow_mut()
            .as_mut()
            .and_then(|state| std::mem::replace(&mut state.current, reference))
    }))
}

impl Drop for ReferenceGuard {
    fn drop(&mut self) {
        CURRENT.with(|current| {
            if let Some(state) = current.borrow_mut().as_mut() {
                state.current = self.0;
            }
        });
    }
}

pub(crate) fn take_reference() -> Option<Reference> {
    CURRENT.with(|current| current.borrow_mut().as_mut()?.current.take())
}

pub(crate) fn start_producer(reference: Option<Reference>) -> Option<Producer> {
    CURRENT.with(|current| {
        let mut current = current.borrow_mut();
        let state = current.as_mut()?;
        if state.references.is_empty() {
            return None;
        }
        state.next_run += 1;
        Some(Producer {
            run: state.next_run,
            declaration: reference.map(|r| r.binding.id),
        })
    })
}

pub(crate) struct ProducerGuard(Option<Producer>);

pub(crate) fn enter_producer(producer: Option<Producer>) -> ProducerGuard {
    ProducerGuard(CURRENT.with(|current| {
        current
            .borrow_mut()
            .as_mut()
            .and_then(|state| std::mem::replace(&mut state.producer, producer))
    }))
}

impl Drop for ProducerGuard {
    fn drop(&mut self) {
        CURRENT.with(|current| {
            if let Some(state) = current.borrow_mut().as_mut() {
                state.producer = self.0;
            }
        });
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ScanBinding {
    pub(crate) tenant: u64,
    pub(crate) table: u64,
    pub(crate) read_seq: u64,
    pub(crate) catalog_root: u64,
    // Compared only within this producer; never emitted as an address.
    pub(crate) snapshot: usize,
}

pub(crate) fn parallel_start(
    scan: u64,
    attempt: u64,
    workers: usize,
    binding: ScanBinding,
) -> Option<Producer> {
    let producer = CURRENT.with(|current| {
        let current = current.borrow();
        let state = current.as_ref()?;
        (state.enabled && state.source_suppressed == 0)
            .then_some(state.producer?)
            .filter(|producer| producer.declaration.is_some())
    })?;
    record("parallel_attempt_start", || {
        format!(
            "producer_run={} producer_cte={} physical_scan_id={} attempt={} workers={} tenant={} table={} read_seq={} catalog_root={}",
            producer.run,
            declaration(producer.declaration),
            scan,
            attempt,
            workers,
            binding.tenant,
            binding.table,
            binding.read_seq,
            binding.catalog_root
        )
    });
    Some(producer)
}

pub(crate) fn parallel_terminal(
    producer: Producer,
    scan: u64,
    attempt: u64,
    status: &str,
    phase: &str,
    error_code: u16,
    binding: ScanBinding,
) {
    record("parallel_attempt_terminal", || {
        format!(
            "producer_run={} producer_cte={} physical_scan_id={} attempt={} status={} phase={} error_code={} published_rows=0",
            producer.run,
            declaration(producer.declaration),
            scan,
            attempt,
            status,
            phase,
            error_code
        )
    });
    CURRENT.with(|current| {
        if let Some(state) = current.borrow_mut().as_mut() {
            if status == "fallback" {
                state.parallel_fallback = Some((producer, scan, attempt, binding));
            } else if status == "ok" {
                state.parallel_success = Some((producer, scan, attempt, binding));
            }
        }
    });
}

pub(crate) fn parallel_hot_fallback(binding: ScanBinding, error_code: u16) {
    let attempt = CURRENT.with(|current| {
        let mut current = current.borrow_mut();
        let state = current.as_mut()?;
        let item = state.parallel_success?;
        if item.3 != binding || state.producer.map(|p| p.run) != Some(item.0.run) {
            return None;
        }
        state.parallel_success = None;
        state.parallel_fallback = Some(item);
        Some(item)
    });
    if let Some((producer, scan, attempt, _)) = attempt {
        record("parallel_hot_fallback", || {
            format!(
                "producer_run={} producer_cte={} parallel_scan_id={} attempt={} error_code={} published_rows=0",
                producer.run,
                declaration(producer.declaration),
                scan,
                attempt,
                error_code
            )
        });
    }
}

pub(crate) struct PhysicalScan {
    producer: Producer,
    scan: u64,
    route: &'static str,
    kind: &'static str,
    rows: usize,
    status: &'static str,
    stopped: bool,
}

impl PhysicalScan {
    pub(crate) fn start(
        route: &'static str,
        kind: &'static str,
        id: Option<u64>,
        binding: Option<ScanBinding>,
    ) -> Option<Self> {
        let producer = CURRENT.with(|current| {
            let current = current.borrow();
            let state = current.as_ref()?;
            if !state.enabled || state.source_suppressed != 0 {
                return None;
            }
            state
                .producer
                .filter(|producer| producer.declaration.is_some())
        })?;
        let scan = id.or_else(crate::scan_diagnostic::next_cte_scan)?;
        record_route(route, "source_scan_start", || {
            format!(
                "producer_run={} producer_cte={} physical_scan_id={scan} attempt=1 scan_kind={kind}",
                producer.run,
                declaration(producer.declaration)
            )
        });
        let fallback = CURRENT.with(|current| {
            let mut current = current.borrow_mut();
            let state = current.as_mut()?;
            let pending = state.parallel_fallback?;
            if pending.0.run == producer.run
                && pending.0.declaration == producer.declaration
                && Some(pending.3) == binding
            {
                state.parallel_fallback.take()
            } else {
                None
            }
        });
        if let Some((_, previous_scan, attempt, binding)) = fallback {
            record_route(route, "parallel_sequential_takeover", || {
                format!(
                    "producer_run={} producer_cte={} parallel_scan_id={} attempt={} physical_scan_id={} scan_kind={} tenant={} table={} read_seq={} catalog_root={}",
                    producer.run,
                    declaration(producer.declaration),
                    previous_scan,
                    attempt,
                    scan,
                    kind,
                    binding.tenant,
                    binding.table,
                    binding.read_seq,
                    binding.catalog_root
                )
            });
        }
        Some(Self {
            producer,
            scan,
            route,
            kind,
            rows: 0,
            status: "error",
            stopped: false,
        })
    }

    pub(crate) fn rows(&mut self, rows: usize) {
        self.rows = self.rows.saturating_add(rows);
    }

    pub(crate) fn id(&self) -> u64 {
        self.scan
    }

    pub(crate) fn stopped(&mut self) {
        self.stopped = true;
    }

    pub(crate) fn finish<T>(&mut self, result: &crate::types::Result<T>) {
        self.status = match result {
            Err(error) if error.code == 1317 => "cancelled",
            Err(_) => "error",
            Ok(_) if self.stopped => "stopped",
            Ok(_) => "ok",
        };
    }
}

impl Drop for PhysicalScan {
    fn drop(&mut self) {
        record_route(self.route, "source_scan_terminal", || {
            format!(
                "producer_run={} producer_cte={} physical_scan_id={} attempt=1 scan_kind={} rows={} rows_basis={} status={}",
                self.producer.run,
                declaration(self.producer.declaration),
                self.scan,
                self.kind,
                self.rows,
                match self.kind {
                    "cold_batches" => "whole_batches_offered_to_callback",
                    "hot_rows" => "rows_offered_to_callback",
                    "morsel_stream" => "decoded_selected_rows_before_filter",
                    _ => "unavailable",
                },
                self.status
            )
        });
    }
}

pub(crate) fn generation(producer: Option<Producer>, ordered: bool) -> Option<Generation> {
    let producer = producer?;
    CURRENT.with(|current| {
        let mut current = current.borrow_mut();
        let state = current.as_mut()?;
        state.next_generation += 1;
        Some(Generation {
            number: state.next_generation,
            producer,
            ordered,
        })
    })
}

pub(crate) fn record(event: &str, fields: impl FnOnce() -> String) {
    record_route("legacy", event, fields);
}

pub(crate) fn record_route(route: &str, event: &str, fields: impl FnOnce() -> String) {
    CURRENT.with(|current| {
        let mut current = current.borrow_mut();
        if let Some(state) = current
            .as_mut()
            .filter(|state| !state.references.is_empty())
        {
            state.sequence += 1;
            let make_line = || {
                #[cfg(test)]
                TEST_FIELDS_RUN.set(TEST_FIELDS_RUN.get() + 1);
                let fields = fields();
                format!(
                    "mors_cte query_id={} route={route} seq={} at_ns={} event={} {}",
                    state.query_id,
                    state.sequence,
                    state.started.elapsed().as_nanos(),
                    event,
                    fields
                )
            };
            #[cfg(test)]
            if TEST_CAPTURE_EVENTS.get() {
                let line = make_line();
                TEST_EVENTS.with(|events| events.borrow_mut().push(line.clone()));
                if TEST_FAIL_DIAGNOSTIC.get() {
                    fail_test_write(format_args!("{line}"));
                } else {
                    crate::scan_diagnostic::enqueue(&state.output, format_args!("{line}"), None);
                }
                return;
            }
            crate::scan_diagnostic::enqueue_with(&state.output, None, |buffer| {
                let line = make_line();
                #[cfg(test)]
                TEST_EVENTS.with(|events| events.borrow_mut().push(line.clone()));
                buffer.write_str(&line)
            });
        }
    });
}

pub(crate) fn write_diagnostic(args: std::fmt::Arguments<'_>) {
    #[cfg(test)]
    if TEST_FAIL_DIAGNOSTIC.get() {
        fail_test_write(args);
        return;
    }
    CURRENT.with(|current| {
        if let Some(state) = current.borrow().as_ref() {
            state.trace_seen.set(true);
            crate::scan_diagnostic::enqueue(&state.output, args, None);
        }
    });
}

pub(crate) fn write_diagnostic_with(
    format: impl FnOnce(&mut dyn std::fmt::Write) -> std::fmt::Result,
) {
    CURRENT.with(|current| {
        if let Some(state) = current.borrow().as_ref() {
            state.trace_seen.set(true);
            crate::scan_diagnostic::enqueue_with(&state.output, None, format);
        }
    });
}

#[cfg(test)]
fn fail_test_write(args: std::fmt::Arguments<'_>) {
    struct FailedSink;
    impl Write for FailedSink {
        fn write(&mut self, _: &[u8]) -> std::io::Result<usize> {
            TEST_FAILED_WRITES.set(TEST_FAILED_WRITES.get() + 1);
            Err(std::io::Error::other("injected diagnostic I/O failure"))
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let _ = writeln!(FailedSink, "{args}");
}

#[cfg(test)]
thread_local! {
    pub(crate) static TEST_FIELDS_RUN: Cell<usize> = const { Cell::new(0) };
    pub(crate) static TEST_CAPTURE_EVENTS: Cell<bool> = const { Cell::new(true) };
    pub(crate) static TEST_TRACE_DROPPED: Cell<u64> = const { Cell::new(0) };
    pub(crate) static TEST_CTE_DROPPED: Cell<u64> = const { Cell::new(0) };
    pub(crate) static TEST_FAIL_DIAGNOSTIC: Cell<bool> = const { Cell::new(false) };
    pub(crate) static TEST_FAILED_WRITES: Cell<usize> = const { Cell::new(0) };
}

pub(crate) fn next_consumer_instance() -> u64 {
    CURRENT.with(|current| {
        let mut current = current.borrow_mut();
        let state = current.as_mut().expect("CTE reference has statement owner");
        state.next_consumer += 1;
        state.next_consumer
    })
}

pub(crate) struct Consumer {
    instance: u64,
    reference: Reference,
    ordered: bool,
    streaming: bool,
    started: Instant,
    mode: Cell<&'static str>,
    rows: Cell<usize>,
    row_bytes: Cell<usize>,
    variable_payload_bytes: Cell<usize>,
    cpu_start: Option<u64>,
    first_ns: Cell<Option<u128>>,
    last_ns: Cell<Option<u128>>,
    stopped: Cell<bool>,
    producer: Cell<Option<Producer>>,
    generation: Cell<Option<Generation>>,
}

impl Consumer {
    pub(crate) fn new(reference: Reference, ordered: bool, streaming: bool) -> Self {
        let b = reference.binding;
        let instance = next_consumer_instance();
        let started = Instant::now();
        let cpu_start = crate::scan_diagnostic::thread_cpu_ns();
        record("consumer_open", || {
            format!(
                "cte_scope={} cte_ordinal={} ref_factor={} select_position={} source_index={} consumer={} requested_ordered={ordered} consumer_instance={instance}",
                b.id.scope,
                b.id.ordinal,
                b.factor,
                position(b.select_position),
                b.source_index,
                reference.consumer
            )
        });
        Self {
            instance,
            reference,
            ordered,
            streaming,
            started,
            mode: Cell::new("direct"),
            rows: Cell::new(0),
            row_bytes: Cell::new(0),
            variable_payload_bytes: Cell::new(0),
            cpu_start,
            first_ns: Cell::new(None),
            last_ns: Cell::new(None),
            stopped: Cell::new(false),
            producer: Cell::new(None),
            generation: Cell::new(None),
        }
    }

    pub(crate) fn mode(&self, mode: &'static str, generation: Option<Generation>) {
        self.mode.set(mode);
        self.generation.set(generation);
        if let Some(generation) = generation {
            self.producer.set(Some(generation.producer));
        }
    }

    pub(crate) fn producer(&self, producer: Option<Producer>) {
        self.producer.set(producer);
    }

    pub(crate) fn row(&self, row_bytes: usize, variable_payload_bytes: usize) {
        let at = self.started.elapsed().as_nanos();
        if self.first_ns.get().is_none() {
            self.first_ns.set(Some(at));
        }
        self.last_ns.set(Some(at));
        self.rows.set(self.rows.get().saturating_add(1));
        self.row_bytes
            .set(self.row_bytes.get().saturating_add(row_bytes));
        self.variable_payload_bytes.set(
            self.variable_payload_bytes
                .get()
                .saturating_add(variable_payload_bytes),
        );
    }

    pub(crate) fn stop(&self) {
        self.stopped.set(true);
    }
    pub(crate) fn stopped(&self) -> bool {
        self.stopped.get()
    }

    pub(crate) fn close(
        &self,
        result: &crate::types::Result<(crate::types::Reply, crate::types::Schema)>,
    ) {
        let status = match result {
            Err(error) if error.code == 1317 => "cancelled",
            Err(_) => "error",
            Ok(_) if self.stopped.get() => "early_stop",
            Ok((reply, _))
                if self.streaming && self.rows.get() == 0
                    || !self.streaming && reply.rows.is_empty() =>
            {
                "ok_empty"
            }
            Ok(_) => "ok",
        };
        let b = self.reference.binding;
        let generation = self.generation.get();
        let producer = self.producer.get();
        let cpu = self
            .cpu_start
            .zip(crate::scan_diagnostic::thread_cpu_ns())
            .and_then(|(start, end)| end.checked_sub(start));
        record("consumer_close", || {
            format!(
                "cte_scope={} cte_ordinal={} ref_factor={} select_position={} source_index={} consumer={} mode={} measurement={} requested_ordered={} producer_run={} producer_cte={} memo_generation={} rows={} row_size_bytes={} row_size_basis=join_estimate first_ns={} last_ns={} wall_ns={} cpu_ns={} status={status} consumer_instance={} cpu_scope=execute_inclusive_producer_and_downstream variable_payload_bytes={} variable_payload_basis=delivered_owned_variable_cells_excludes_fixed",
                b.id.scope,
                b.id.ordinal,
                b.factor,
                position(b.select_position),
                b.source_index,
                self.reference.consumer,
                self.mode.get(),
                if self.streaming {
                    "sink"
                } else {
                    "materialized_return_consumption_unverified"
                },
                self.ordered,
                optional(producer.map(|p| p.run)),
                declaration(producer.and_then(|p| p.declaration)),
                optional(generation.map(|g| g.number)),
                optional(self.streaming.then_some(self.rows.get())),
                optional(self.streaming.then_some(self.row_bytes.get())),
                optional(self.first_ns.get()),
                optional(self.last_ns.get()),
                self.started.elapsed().as_nanos(),
                cpu.map_or_else(|| "unavailable".to_owned(), |cpu| cpu.to_string()),
                self.instance,
                optional(self.streaming.then_some(self.variable_payload_bytes.get()))
            )
        });
    }
}
