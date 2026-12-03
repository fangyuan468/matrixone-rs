//! Bounded execution of the grouped inner graph.
use std::sync::atomic::AtomicBool;

use super::{
    Flow,
    expression::{ExprScratch, select_fixed_like},
    group::GroupTable,
    join::{CompactHashTable, MatchRef, Probe, ProbeState},
    plan::{Leaf, ProfitPlan},
    schema,
};
use crate::{
    batch::{
        BatchValue, DataBatch, DataChunk, SlotId,
        lease::{Budget, Reservation},
    },
    decimal::{FixedDecimal, fixed_compiled_arithmetic},
    storage::{
        View,
        column_engine_read::{ScanMetrics, ScanSpec},
    },
    types::{Error, Kind, MAX_RESPONSE, Reply, Result, Schema, bad, check_cancel, storage},
};
use sqlparser::ast::{BinaryOperator, DateTimeField};

#[cfg(test)]
thread_local! {
    pub(super) static TEST_ORDER_LIMIT: std::cell::Cell<Option<usize>> = const { std::cell::Cell::new(None) };
    pub(super) static TEST_SMALL_ORDER: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    pub(super) static TEST_MATCH_LIMIT: std::cell::Cell<Option<u64>> = const { std::cell::Cell::new(None) };
}

impl ProfitPlan {
    fn amount<'a>(
        &self,
        chunk: &'a DataChunk,
        row: usize,
        cost: BatchValue<'_>,
    ) -> Result<BatchValue<'a>> {
        let price = chunk.value(self.price, row)?;
        let discount = chunk.value(self.discount, row)?;
        let quantity = chunk.value(self.quantity, row)?;
        if [price, discount, cost, quantity]
            .iter()
            .any(|v| matches!(v, BatchValue::Null))
        {
            return Ok(BatchValue::Null);
        }
        let fixed = |value: BatchValue<'_>| {
            value
                .fixed()
                .ok_or_else(|| bad("invalid fixed profit operand"))
        };
        // With DECIMAL(15,2) the absolute amount coefficient is < 2.001e30.
        // Every intermediate fits its inferred type. Both execution orders
        // separately bound the number of contributions to each SUM.
        let unit = FixedDecimal {
            coefficient: i128::from(self.unit),
            scale: 0,
        };
        let reduction = fixed_compiled_arithmetic(
            &BinaryOperator::Minus,
            unit,
            fixed(discount)?,
            &self.unit_minus,
        )
        .ok_or_else(|| bad("invalid fixed profit reduction"))?;
        let revenue = fixed_compiled_arithmetic(
            &BinaryOperator::Multiply,
            fixed(price)?,
            reduction,
            &self.revenue,
        )
        .ok_or_else(|| bad("invalid fixed profit revenue"))?;
        let expense = fixed_compiled_arithmetic(
            &BinaryOperator::Multiply,
            fixed(cost)?,
            fixed(quantity)?,
            &self.expense,
        )
        .ok_or_else(|| bad("invalid fixed profit expense"))?;
        let amount =
            fixed_compiled_arithmetic(&BinaryOperator::Minus, revenue, expense, &self.amount)
                .ok_or_else(|| bad("invalid fixed profit amount"))?;
        Ok(BatchValue::Decimal(amount))
    }

    pub(super) fn run(
        &self,
        reply: Reply,
        view: &View<'_>,
        budget: &Budget,
        cancel: &AtomicBool,
        io: &crate::rocks::ScanIo<'_>,
        trace: bool,
    ) -> Result<Reply> {
        let scan = Scan {
            view,
            budget,
            cancel,
            io,
            trace,
        };
        let hash = ahash::RandomState::new();
        let part_payload = [self.part_key];
        let mut part = CompactHashTable::new(&self.j1, &part_payload, budget, hash.clone())?;
        let mut program = crate::like::LikeProgram::compile(&self.pattern, '\\', budget)
            .ok_or_else(|| bad("invalid fixed profit pattern"))?;
        let scratch = ExprScratch::new(budget);
        scan.leaf("filtered", &self.filtered, |mut batch| {
            let selected = select_fixed_like(&batch, self.filter, &mut program, &scratch, cancel)?;
            batch.select(selected)?;
            part.build(&batch, cancel)
        })?;
        part.finish()?;

        let ps_payload = [SlotId(2), SlotId(3)];
        let mut partsupp = CompactHashTable::new(&self.j2, &ps_payload, budget, hash.clone())?;
        let mut gather = Gather::new(
            schema(vec![Kind::Int, Kind::Int, Kind::Decimal(15, 2), Kind::Int]),
            budget,
        );
        let mut j1 = 0;
        scan.leaf("bridge_payload", &self.bridge_payload, |batch| {
            probe(&part, &batch, cancel, |matched| {
                let row = matched.probe_row;
                j1 += 1;
                gather.push(
                    [
                        batch.value(self.ps_part, row)?,
                        batch.value(self.ps_supp, row)?,
                        batch.value(self.cost, row)?,
                        matched.value(0)?,
                    ],
                    &mut partsupp,
                    cancel,
                )
            })
        })?;
        gather.flush(&mut partsupp, cancel)?;
        partsupp.finish()?;
        scan.join("J1", &part, j1);
        drop(part);

        let supplier_payload = [self.supplier_nation];
        let mut supplier =
            CompactHashTable::new(&self.j3, &supplier_payload, budget, hash.clone())?;
        scan.leaf("lookup", &self.lookup, |batch| {
            supplier.build(&batch, cancel)
        })?;
        supplier.finish()?;

        // Build a bounded order side, in this same view and budget. If it is
        // too large, retain the existing narrow detail build. A complete
        // bounded scan counts visible cold AND hot rows, not directory rows.
        let order_date = [self.date];
        let mut small_orders =
            CompactHashTable::new(&self.j4_reverse, &order_date, budget, hash.clone())?;
        let order_limit = 4096;
        #[cfg(test)]
        let order_limit = TEST_ORDER_LIMIT.get().unwrap_or(order_limit);
        #[cfg(test)]
        TEST_SMALL_ORDER.set(false);
        let mut order_rows = 0usize;
        let (complete, order_metrics) = scan.bounded_leaf(&self.dated, |batch| {
            order_rows = order_rows.saturating_add(batch.selected().len());
            if order_rows > order_limit {
                return Ok(false);
            }
            small_orders.build(&batch, cancel)?;
            Ok(true)
        })?;
        if trace {
            let query_id = crate::batch::telemetry_query_id();
            eprintln!(
                "mors_exec query_id={query_id} operator=grouped_join_guard_scan leaf=dated complete={complete} metrics={order_metrics:?}"
            );
        }
        let multiplicity = partsupp
            .max_matches()
            .saturating_mul(supplier.max_matches());
        // < 49,000,000 * 2.001e30 < 1e38, including every possible
        // duplicate J2/J3 match. Unique orders/nation cannot multiply it.
        let match_limit = 49_000_000u64;
        #[cfg(test)]
        let match_limit = TEST_MATCH_LIMIT.get().unwrap_or(match_limit);
        let max_fact = if multiplicity == 0 {
            u64::MAX
        } else {
            match_limit / u64::try_from(multiplicity).unwrap_or(u64::MAX)
        };
        if complete && scan.fact_within(&self.fact, max_fact)? {
            #[cfg(test)]
            TEST_SMALL_ORDER.set(true);
            small_orders.finish()?;
            scan.leaf_metrics("dated", order_metrics);
            let groups = self.run_small(
                &scan,
                budget,
                cancel,
                &partsupp,
                &supplier,
                &small_orders,
                hash,
            )?;
            return self.finish(reply, groups, budget, cancel);
        }
        drop(small_orders);

        let order_payload = [SlotId(1), SlotId(2)];
        let mut order_profit =
            CompactHashTable::new(&self.j4, &order_payload, budget, hash.clone())?;
        let mut gather = Gather::new(
            schema(vec![Kind::Int, Kind::Decimal(38, 4), Kind::Int]),
            budget,
        );
        let (mut j2, mut j3) = (0, 0);
        scan.leaf("fact", &self.fact, |batch| {
            probe(&partsupp, &batch, cancel, |matched| {
                let row = matched.probe_row;
                // The derived J1 equality is additional. Verify both original
                // line-to-part key constraints in J2, including this residual.
                if !matches!((matched.value(1)?, batch.value(self.line_part, row)?),
                    (BatchValue::Int(part), BatchValue::Int(line)) if part == line)
                {
                    return Ok(());
                }
                j2 += 1;
                supplier.probe_signed(
                    batch.value(self.line_supp, row)?,
                    cancel,
                    |supplier_match| {
                        j3 += 1;
                        let amount = self.amount(&batch, row, matched.value(0)?)?;
                        gather.push(
                            [
                                batch.value(self.line_order, row)?,
                                amount,
                                supplier_match.value(0)?,
                            ],
                            &mut order_profit,
                            cancel,
                        )
                    },
                )
            })
        })?;
        gather.flush(&mut order_profit, cancel)?;
        order_profit.finish()?;
        scan.join("J2", &partsupp, j2);
        scan.join("J3", &supplier, j3);
        drop(partsupp);
        drop(supplier);

        let nation_payload = [self.text];
        let mut nation = CompactHashTable::new(&self.j5, &nation_payload, budget, hash)?;
        scan.leaf("label", &self.label, |batch| nation.build(&batch, cancel))?;
        nation.finish()?;

        let mut groups = GroupTable::new(budget, self.amount.result().clone())?;
        let zone = crate::time_zone::TimeZone::utc();
        let (mut j4, mut j5) = (0, 0);
        scan.leaf("dated", &self.dated, |batch| {
            probe(&order_profit, &batch, cancel, |matched| {
                j4 += 1;
                nation.probe_signed(matched.value(1)?, cancel, |nation_match| {
                    j5 += 1;
                    let year = crate::temporal_extract::evaluate(
                        &DateTimeField::Year,
                        batch.value(self.date, matched.probe_row)?.into_cell(),
                        &Kind::Date,
                        &zone,
                    )?;
                    groups.push_values(
                        nation_match.value(0)?,
                        BatchValue::from_cell(&year),
                        matched.value(0)?,
                        cancel,
                    )
                })
            })
        })?;
        scan.join("J4", &order_profit, j4);
        scan.join("J5", &nation, j5);
        drop(order_profit);
        drop(nation);

        self.finish(reply, groups, budget, cancel)
    }

    #[allow(clippy::too_many_arguments)]
    fn run_small(
        &self,
        scan: &Scan<'_, '_>,
        budget: &Budget,
        cancel: &AtomicBool,
        bridge_table: &CompactHashTable<'_>,
        supplier: &CompactHashTable<'_>,
        orders: &CompactHashTable<'_>,
        hash: ahash::RandomState,
    ) -> Result<GroupTable> {
        let nation_payload = [self.text];
        let mut nation = CompactHashTable::new(&self.j5, &nation_payload, budget, hash)?;
        scan.leaf("label", &self.label, |batch| nation.build(&batch, cancel))?;
        nation.finish()?;
        let mut groups = GroupTable::new(budget, self.amount.result().clone())?;
        let zone = crate::time_zone::TimeZone::utc();
        let (mut j2, mut j3, mut j4, mut j5) = (0, 0, 0, 0);
        scan.leaf("fact", &self.fact, |batch| {
            probe(bridge_table, &batch, cancel, |matched| {
                let row = matched.probe_row;
                if !matches!((matched.value(1)?, batch.value(self.line_part, row)?),
                    (BatchValue::Int(part), BatchValue::Int(line)) if part == line)
                {
                    return Ok(());
                }
                j2 += 1;
                supplier.probe_signed(
                    batch.value(self.line_supp, row)?,
                    cancel,
                    |supplier_match| {
                        j3 += 1;
                        orders.probe_signed(
                            batch.value(self.line_order, row)?,
                            cancel,
                            |order_match| {
                                j4 += 1;
                                nation.probe_signed(
                                    supplier_match.value(0)?,
                                    cancel,
                                    |nation_match| {
                                        j5 += 1;
                                        let year = crate::temporal_extract::evaluate(
                                            &DateTimeField::Year,
                                            order_match.value(0)?.into_cell(),
                                            &Kind::Date,
                                            &zone,
                                        )?;
                                        let amount = self.amount(&batch, row, matched.value(0)?)?;
                                        groups.push_values(
                                            nation_match.value(0)?,
                                            BatchValue::from_cell(&year),
                                            amount,
                                            cancel,
                                        )
                                    },
                                )
                            },
                        )
                    },
                )
            })
        })?;
        scan.join("J2", bridge_table, j2);
        scan.join("J3", supplier, j3);
        scan.join("J4", orders, j4);
        scan.join("J5", &nation, j5);
        Ok(groups)
    }

    fn finish(
        &self,
        mut reply: Reply,
        groups: GroupTable,
        budget: &Budget,
        cancel: &AtomicBool,
    ) -> Result<Reply> {
        groups.finish(cancel, |batch| {
            let mut bytes = 0usize;
            let mut output = budget.reserve(0)?;
            let mut output_bound = 0usize;
            for row in 0..batch.selected().len() {
                check_cancel(cancel)?;
                // Charge the result copy and its transient wire-size check
                // before converting the typed slots into client cells.
                let text = batch.value(SlotId(0), row)?;
                let text_len = match text {
                    BatchValue::Text(s) => s.len(),
                    _ => 0,
                };
                let row_bound = text_len.saturating_mul(8).saturating_add(1024);
                let _scratch = budget.reserve(row_bound)?;
                output_bound = output_bound.saturating_add(row_bound);
                output.resize(output_bound)?;
                let values = vec![
                    text.into_cell(),
                    batch.value(SlotId(1), row)?.into_cell(),
                    batch.value(SlotId(2), row)?.into_cell(),
                ];
                bytes = bytes.saturating_add(serde_json::to_vec(&values).map_err(storage)?.len());
                if bytes > MAX_RESPONSE {
                    return Err(Error::resource(
                        "result/sort exceeds 8 MiB; reduce projection or data",
                    ));
                }
                reply.rows.push(values);
            }
            Ok(Flow::Continue)
        })?;
        Ok(reply)
    }
}

fn probe(
    table: &CompactHashTable<'_>,
    input: &DataChunk,
    cancel: &AtomicBool,
    mut emit: impl FnMut(MatchRef<'_>) -> Result<()>,
) -> Result<()> {
    let mut probe = Probe {
        table,
        input,
        state: ProbeState::Ready,
    };
    probe.run(cancel, &mut |matched| {
        emit(matched)?;
        Ok(Flow::Continue)
    })?;
    Ok(())
}

struct Scan<'a, 'v> {
    view: &'a View<'v>,
    budget: &'a Budget,
    cancel: &'a AtomicBool,
    io: &'a crate::rocks::ScanIo<'a>,
    trace: bool,
}
impl Scan<'_, '_> {
    fn leaf(
        &self,
        role: &str,
        leaf: &Leaf,
        mut consume: impl FnMut(DataChunk) -> Result<()>,
    ) -> Result<()> {
        let (_, metrics) = self.bounded_leaf(leaf, |batch| {
            consume(batch)?;
            Ok(true)
        })?;
        self.leaf_metrics(role, metrics);
        Ok(())
    }

    fn bounded_leaf(
        &self,
        leaf: &Leaf,
        mut consume: impl FnMut(DataChunk) -> Result<bool>,
    ) -> Result<(bool, ScanMetrics)> {
        let mut complete = true;
        let mut metrics = ScanMetrics::default();
        self.view.with_scan_with_io(
            &leaf.name,
            &ScanSpec::default(),
            self.budget,
            self.cancel,
            Some(self.io),
            |source| {
                let result =
                    source.for_each_morsel_with_io(self.cancel, Some(self.io), |morsel, io| {
                        let batch =
                            source.decode_with_io(morsel, &leaf.mask, None, self.cancel, io)?;
                        complete = consume(batch.into_chunk())?;
                        Ok(complete)
                    });
                metrics = source.metrics();
                result
            },
        )?;
        Ok((complete, metrics))
    }

    fn leaf_metrics(&self, role: &str, metrics: ScanMetrics) {
        if self.trace {
            let query_id = crate::batch::telemetry_query_id();
            eprintln!(
                "mors_exec query_id={query_id} operator=grouped_join_scan leaf={role} metrics={metrics:?}"
            );
        }
    }

    fn fact_within(&self, leaf: &Leaf, max: u64) -> Result<bool> {
        let mut rows = 0u64;
        self.view.with_scan_with_io(
            &leaf.name, &ScanSpec::default(), self.budget, self.cancel, Some(self.io),
            |source| {
                source.for_each_morsel_with_io(self.cancel, Some(self.io), |morsel, _| {
                    rows = rows.saturating_add(u64::from(morsel.physical_len()));
                    Ok(rows <= max)
                })?;
                if self.trace {
                    let query_id = crate::batch::telemetry_query_id();
                    let metrics = source.metrics();
                    eprintln!("mors_exec query_id={query_id} operator=grouped_join_guard_scan leaf=fact limit={max} metrics={metrics:?}");
                }
                Ok(())
            },
        )?;
        Ok(rows <= max)
    }

    fn join(&self, node: &str, table: &CompactHashTable<'_>, output_rows: usize) {
        if self.trace {
            let query_id = crate::batch::telemetry_query_id();
            let metrics = table.metrics();
            eprintln!(
                "mors_exec query_id={query_id} operator=grouped_join_stage node={node} build_rows={} output_rows={output_rows} encoded_bytes={} allocated_bytes={} build_peak={} query_used={} query_peak={}",
                metrics.retained_rows,
                metrics.encoded_bytes,
                metrics.allocated_bytes,
                metrics.peak_bytes,
                self.budget.used(),
                self.budget.peak(),
            );
        }
    }
}

// Matches crossing a build boundary are gathered into fixed-width vectors.
// A small batch limits simultaneous multicolumn decode and gather reservations.
struct Gather<'a> {
    schema: Schema,
    budget: &'a Budget,
    batch: Option<(DataBatch, Reservation)>,
}
impl<'a> Gather<'a> {
    fn new(schema: Schema, budget: &'a Budget) -> Self {
        Self {
            schema,
            budget,
            batch: None,
        }
    }

    fn push<const N: usize>(
        &mut self,
        values: [BatchValue<'_>; N],
        table: &mut CompactHashTable<'_>,
        cancel: &AtomicBool,
    ) -> Result<()> {
        const ROWS: usize = 128;
        if self.batch.is_none() {
            let bytes = DataBatch::scan_allocation_bound(&self.schema, N, ROWS, 0)?;
            let ticket = self.budget.reserve(bytes)?;
            self.batch = Some((DataBatch::new_empty(&self.schema, None)?, ticket));
        }
        let (batch, _) = self.batch.as_mut().unwrap();
        for (slot, value) in values.into_iter().enumerate() {
            batch.push_projected_fixed(slot, value)?;
        }
        batch.finish_projected_row();
        if batch.rows() == ROWS {
            self.flush(table, cancel)?;
        }
        Ok(())
    }

    fn flush(&mut self, table: &mut CompactHashTable<'_>, cancel: &AtomicBool) -> Result<()> {
        if let Some((batch, ticket)) = self.batch.take() {
            table.build(&DataChunk::from_batch(batch, ticket)?, cancel)?;
        }
        Ok(())
    }
}
