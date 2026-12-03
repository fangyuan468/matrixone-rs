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
}

struct ExecutionTrace<'a> {
    id: CteId,
    budget: &'a Budget,
    enabled: bool,
    started: std::time::Instant,
    phase_started: std::time::Instant,
    phase: u8,
    complete: bool,
    success: bool,
    scan_starts: usize,
    source_rows: usize,
    spool_rows: usize,
    spool_bytes: usize,
    max_rows: usize,
    join_rows: usize,
    producer_us: u128,
    scan_group_us: u128,
    append_seal_us: u128,
    max_us: u128,
    join_us: u128,
    join_read_us: u128,
}

impl Drop for ExecutionTrace<'_> {
    fn drop(&mut self) {
        match self.phase {
            0 => self.producer_us = self.phase_started.elapsed().as_micros(),
            1 => self.max_us = self.phase_started.elapsed().as_micros(),
            2 => self.join_us = self.phase_started.elapsed().as_micros(),
            _ => {}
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
            let query_id = crate::batch::telemetry_query_id();
            let status = if self.success { "ok" } else { "error" };
            eprintln!(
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
}

impl Builder<'_> {
    fn append(&mut self, chunk: DataChunk) -> Result<()> {
        if self.failed {
            return Err(bad("CTE builder already failed"));
        }
        self.failed = true;
        self.append_inner(chunk)?;
        self.failed = false;
        Ok(())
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
        if self.chunks.len() == self.chunks.capacity() {
            let capacity = self.chunks.capacity().saturating_mul(2).max(4);
            let bytes = capacity
                .checked_mul(size_of::<DataChunk>())
                .filter(|bytes| *bytes <= isize::MAX as usize)
                .ok_or_else(|| Error::resource("CTE batch slots overflow"))?;
            let ticket = self.budget.reserve(bytes)?;
            let mut replacement = Vec::with_capacity(capacity);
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
}

impl<'a> CteSpool<'a> {
    fn new(id: CteId, schema: &'a Schema, budget: &'a Budget) -> Self {
        Self {
            id,
            schema,
            budget,
            state: State::Idle,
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
        let result = (|| {
            check_cancel(cancel)?;
            let mut builder = Builder {
                schema: self.schema,
                budget: self.budget,
                cancel,
                chunks: Vec::new(),
                slots: self.budget.reserve(0)?,
                failed: false,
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
        match result {
            Ok(batches) => {
                self.state = State::Ready(batches);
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
        trace: bool,
    ) -> Result<crate::types::Reply> {
        use crate::batch::SlotId;
        use crate::decimal::{FixedDecimal, fixed_compiled_arithmetic};
        use crate::storage::column_engine_read::ScanSpec;
        use crate::types::{Cell, MAX_RESPONSE, storage};
        use sqlparser::ast::BinaryOperator;
        use std::time::Instant;

        let started = Instant::now();
        let mut stats = ExecutionTrace {
            id: self.id,
            budget,
            enabled: trace,
            started,
            phase_started: started,
            phase: 0,
            complete: false,
            success: false,
            scan_starts: 0,
            source_rows: 0,
            spool_rows: 0,
            spool_bytes: 0,
            max_rows: 0,
            join_rows: 0,
            producer_us: 0,
            scan_group_us: 0,
            append_seal_us: 0,
            max_us: 0,
            join_us: 0,
            join_read_us: 0,
        };
        let query_id = crate::batch::telemetry_query_id();
        let mut spool = CteSpool::new(self.id, &self.schema, budget);
        if trace {
            eprintln!(
                "mors_exec query_id={query_id} route=vector operator=cte_producer_start cte_scope={} cte_ordinal={} starts=1",
                self.id.scope, self.id.ordinal
            );
        }
        spool.materialize(self.id, cancel, |builder| {
            let mut groups = IntegerGroups::new(budget, self.input.product.result().clone())?;
            let scan_started = Instant::now();
            stats.scan_starts = 1;
            view.with_scan_with_io(
                &self.input.name,
                &ScanSpec::default(),
                budget,
                cancel,
                Some(io),
                |source| {
                    source.for_each_morsel_with_io(cancel, Some(io), |morsel, io| {
                        let batch =
                            source.decode_with_io(morsel, &self.input.mask, None, cancel, io)?;
                        let batch = batch.chunk();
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
                    })
                },
            )?;
            stats.scan_group_us = scan_started.elapsed().as_micros();
            let append_started = Instant::now();
            let result = groups.finish(builder);
            stats.append_seal_us = append_started.elapsed().as_micros();
            result
        })?;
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
        }
        if trace {
            eprintln!(
                "mors_exec query_id={query_id} operator=cte_seal cte_scope={} cte_ordinal={} starts=1 completes=1 source_rows={} spool_rows={} spool_bytes={} producer_us={}",
                self.id.scope,
                self.id.ordinal,
                stats.source_rows,
                stats.spool_rows,
                stats.spool_bytes,
                stats.producer_us
            );
            eprintln!(
                "mors_exec query_id={query_id} operator=cte_max_start cte_scope={} cte_ordinal={}",
                self.id.scope, self.id.ordinal
            );
        }
        let mut rows = 0usize;
        let mut maximum: Option<FixedDecimal> = None;
        let max_started = Instant::now();
        stats.phase = 1;
        stats.phase_started = max_started;
        let mut cursor = spool.open(self.id)?;
        while let Some(batch) = cursor.next(cancel)? {
            rows = rows.saturating_add(batch.selected().len());
            for row in 0..batch.selected().len() {
                check_cancel(cancel)?;
                stats.max_rows += 1;
                let value = batch.value(SlotId(1), row)?;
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
        stats.max_us = max_time.as_micros();
        if trace {
            eprintln!(
                "mors_exec query_id={query_id} operator=cte_max_complete cte_scope={} cte_ordinal={} max_rows={rows} max_us={}",
                self.id.scope,
                self.id.ordinal,
                max_time.as_micros()
            );
            eprintln!(
                "mors_exec query_id={query_id} operator=cte_join_start cte_scope={} cte_ordinal={}",
                self.id.scope, self.id.ordinal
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
        let mut cursor = spool.open(self.id)?;
        while let Some(batch) = cursor.next(cancel)? {
            join_rows = join_rows.saturating_add(batch.selected().len());
            for row in 0..batch.selected().len() {
                check_cancel(cancel)?;
                stats.join_rows += 1;
                let value = batch.value(SlotId(1), row)?;
                let key = batch.value(SlotId(0), row)?;
                if let (Some(max), Some(value), BatchValue::Int(key)) =
                    (maximum, value.fixed(), key)
                    && crate::decimal::compare_fixed(value, max) == Some(std::cmp::Ordering::Equal)
                {
                    keys.push(key);
                }
            }
        }
        stats.join_read_us = join_read_started.elapsed().as_micros();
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
        stats.success = true;
        if trace {
            eprintln!(
                "mors_exec query_id={query_id} operator=cte_join join_rows={join_rows} output_rows={} join_us={} total_us={}",
                reply.rows.len(),
                join_started.elapsed().as_micros(),
                started.elapsed().as_micros()
            );
        }
        Ok(reply)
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
