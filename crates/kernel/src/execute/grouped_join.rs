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
    pub(super) static TEST_CANCEL_AT_TRACE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    pub(super) static TEST_CPU_AT_TRACE: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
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
        let records = crate::join::diagnostic::enabled()
            .then(|| std::rc::Rc::new(std::cell::RefCell::new(Vec::new())));
        let result = self.run_inner(reply, view, budget, cancel, io, trace, records.as_ref());
        if let Some(records) = &records {
            crate::join::diagnostic::flush(records, result.as_ref().err().map(|error| error.code));
        }
        result
    }

    #[allow(clippy::too_many_arguments)]
    fn run_inner(
        &self,
        reply: Reply,
        view: &View<'_>,
        budget: &Budget,
        cancel: &AtomicBool,
        io: &crate::rocks::ScanIo<'_>,
        trace: bool,
        records: Option<&crate::join::diagnostic::Records>,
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
        part.observe(
            "J1",
            1,
            &self.filtered.name,
            &self.bridge_payload.name,
            records,
        );
        observe_instances(&part, &[&self.filtered], &[&self.bridge_payload]);
        let mut program = crate::like::LikeProgram::compile(&self.pattern, '\\', budget)
            .ok_or_else(|| bad("invalid fixed profit pattern"))?;
        let scratch = ExprScratch::new(budget);
        scan.leaf("filtered", &self.filtered, |mut batch| {
            if let Some(event) = part.observation() {
                event.add("filter_input_rows", batch.selected().len());
            }
            let selected = select_fixed_like(&batch, self.filter, &mut program, &scratch, cancel)?;
            if let Some(event) = part.observation() {
                event.add("filter_selected_rows", selected.len());
            }
            batch.select(selected)?;
            part.build(&batch, cancel)
        })?;
        part.finish()?;

        let ps_payload = [SlotId(2), SlotId(3)];
        let mut partsupp = CompactHashTable::new(&self.j2, &ps_payload, budget, hash.clone())?;
        partsupp.observe("J2", 1, "J1", &self.fact.name, records);
        observe_instances(
            &partsupp,
            &[&self.filtered, &self.bridge_payload],
            &[&self.fact],
        );
        if let Some(event) = partsupp.observation() {
            event.set("residual", serde_json::json!({"build_payload_slot": 1, "probe_slot": self.line_part.0, "operation": "equal"}));
        }
        let mut gather = Gather::new(
            schema(vec![Kind::Int, Kind::Int, Kind::Decimal(15, 2), Kind::Int]),
            budget,
        );
        if let Some(event) = part.observation() {
            event.set("gather_buffered_rows", 0usize);
        }
        let mut j1 = 0;
        scan.leaf("bridge_payload", &self.bridge_payload, |batch| {
            probe(&part, &batch, cancel, |matched| {
                let row = matched.probe_row;
                j1 += 1;
                if let Some(event) = part.observation() {
                    event.add("output_rows", 1);
                }
                gather.push(
                    [
                        batch.value(self.ps_part, row)?,
                        batch.value(self.ps_supp, row)?,
                        batch.value(self.cost, row)?,
                        matched.value(0)?,
                    ],
                    &mut partsupp,
                    cancel,
                    part.observation(),
                )
            })
        })?;
        gather.flush(&mut partsupp, cancel, part.observation())?;
        partsupp.finish()?;
        scan.join("J1", &part, j1);
        drop(part);

        let supplier_payload = [self.supplier_nation];
        let mut supplier =
            CompactHashTable::new(&self.j3, &supplier_payload, budget, hash.clone())?;
        supplier.observe("J3", 1, &self.lookup.name, "J2", records);
        observe_instances(
            &supplier,
            &[&self.lookup],
            &[&self.filtered, &self.bridge_payload, &self.fact],
        );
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
        small_orders.observe("J4", 1, &self.dated.name, "J3", records);
        observe_instances(
            &small_orders,
            &[&self.dated],
            &[
                &self.filtered,
                &self.bridge_payload,
                &self.fact,
                &self.lookup,
            ],
        );
        let j4_invocation = small_orders
            .observation()
            .and_then(|event| event.invocation());
        let order_limit = 4096;
        #[cfg(test)]
        let order_limit = TEST_ORDER_LIMIT.get().unwrap_or(order_limit);
        #[cfg(test)]
        TEST_SMALL_ORDER.set(false);
        let mut order_rows = 0usize;
        let (complete, order_metrics) = scan.bounded_leaf(&self.dated, |batch| {
            order_rows = order_rows.saturating_add(batch.selected().len());
            if let Some(event) = small_orders.observation() {
                event.set("guard_input_rows", order_rows);
            }
            if order_rows > order_limit {
                return Ok(false);
            }
            small_orders.build(&batch, cancel)?;
            Ok(true)
        })?;
        if let Some(event) = small_orders.observation() {
            event.set("guard_input_rows", order_rows);
            event.set("guard_complete", complete);
        }
        if trace {
            crate::cte_diagnostics::write_diagnostic_with(|buffer| {
                let query_id = crate::batch::telemetry_query_id();
                write!(
                    buffer,
                    "mors_exec query_id={query_id} operator=grouped_join_guard_scan leaf=dated complete={complete} metrics={order_metrics:?}"
                )
            });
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
        let fact_within = if complete {
            Some(scan.fact_within(&self.fact, max_fact)?)
        } else {
            None
        };
        if fact_within == Some(true) {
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
                records,
            )?;
            return self.finish(reply, groups, budget, cancel);
        }
        if let Some(event) = small_orders.observation() {
            event.set("status", "abandoned");
            event.set(
                "abandon_reason",
                if complete {
                    "fact_guard"
                } else {
                    "order_guard"
                },
            );
        }
        drop(small_orders);

        let order_payload = [SlotId(1), SlotId(2)];
        let mut order_profit =
            CompactHashTable::new(&self.j4, &order_payload, budget, hash.clone())?;
        order_profit.observe("J4", 2, "J3", &self.dated.name, records);
        observe_instances(
            &order_profit,
            &[
                &self.filtered,
                &self.bridge_payload,
                &self.fact,
                &self.lookup,
            ],
            &[&self.dated],
        );
        if let Some(invocation) = j4_invocation {
            order_profit.set_invocation(invocation);
        }
        let mut gather = Gather::new(
            schema(vec![Kind::Int, Kind::Decimal(38, 4), Kind::Int]),
            budget,
        );
        if let Some(event) = supplier.observation() {
            event.set("gather_buffered_rows", 0usize);
        }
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
                if let Some(event) = partsupp.observation() {
                    event.add("output_rows", 1);
                    event.add("delivered_rows", 1);
                }
                supplier
                    .probe_signed(
                        batch.value(self.line_supp, row)?,
                        cancel,
                        |supplier_match| {
                            j3 += 1;
                            if let Some(event) = supplier.observation() {
                                event.add("output_rows", 1);
                            }
                            let amount = self.amount(&batch, row, matched.value(0)?)?;
                            gather.push(
                                [
                                    batch.value(self.line_order, row)?,
                                    amount,
                                    supplier_match.value(0)?,
                                ],
                                &mut order_profit,
                                cancel,
                                supplier.observation(),
                            )
                        },
                    )
                    .inspect(|_| {
                        if let Some(event) = partsupp.observation() {
                            event.add("downstream_success_rows", 1);
                        }
                    })
            })
        })?;
        gather.flush(&mut order_profit, cancel, supplier.observation())?;
        order_profit.finish()?;
        scan.join("J2", &partsupp, j2);
        scan.join("J3", &supplier, j3);
        drop(partsupp);
        drop(supplier);

        let nation_payload = [self.text];
        let mut nation = CompactHashTable::new(&self.j5, &nation_payload, budget, hash)?;
        nation.observe("J5", 1, &self.label.name, "J4", records);
        observe_instances(
            &nation,
            &[&self.label],
            &[
                &self.filtered,
                &self.bridge_payload,
                &self.fact,
                &self.lookup,
                &self.dated,
            ],
        );
        scan.leaf("label", &self.label, |batch| nation.build(&batch, cancel))?;
        nation.finish()?;

        let mut groups = GroupTable::new(budget, self.amount.result().clone())?;
        let zone = crate::time_zone::TimeZone::utc();
        let (mut j4, mut j5) = (0, 0);
        scan.leaf("dated", &self.dated, |batch| {
            probe(&order_profit, &batch, cancel, |matched| {
                j4 += 1;
                if let Some(event) = order_profit.observation() {
                    event.add("output_rows", 1);
                    event.add("delivered_rows", 1);
                }
                nation
                    .probe_signed(matched.value(1)?, cancel, |nation_match| {
                        j5 += 1;
                        if let Some(event) = nation.observation() {
                            event.add("output_rows", 1);
                            event.add("delivered_rows", 1);
                        }
                        let year = crate::temporal_extract::evaluate(
                            &DateTimeField::Year,
                            batch.value(self.date, matched.probe_row)?.into_cell(),
                            &Kind::Date,
                            &zone,
                        )?;
                        let result = groups.push_values(
                            nation_match.value(0)?,
                            BatchValue::from_cell(&year),
                            matched.value(0)?,
                            cancel,
                        );
                        if result.is_ok()
                            && let Some(event) = nation.observation()
                        {
                            event.add("downstream_success_rows", 1);
                        }
                        result
                    })
                    .inspect(|_| {
                        if let Some(event) = order_profit.observation() {
                            event.add("downstream_success_rows", 1);
                        }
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
        records: Option<&crate::join::diagnostic::Records>,
    ) -> Result<GroupTable> {
        let nation_payload = [self.text];
        let mut nation = CompactHashTable::new(&self.j5, &nation_payload, budget, hash)?;
        nation.observe("J5", 1, &self.label.name, "J4", records);
        observe_instances(
            &nation,
            &[&self.label],
            &[
                &self.filtered,
                &self.bridge_payload,
                &self.fact,
                &self.lookup,
                &self.dated,
            ],
        );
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
                if let Some(event) = bridge_table.observation() {
                    event.add("output_rows", 1);
                    event.add("delivered_rows", 1);
                }
                supplier
                    .probe_signed(
                        batch.value(self.line_supp, row)?,
                        cancel,
                        |supplier_match| {
                            j3 += 1;
                            if let Some(event) = supplier.observation() {
                                event.add("output_rows", 1);
                                event.add("delivered_rows", 1);
                            }
                            orders
                                .probe_signed(
                                    batch.value(self.line_order, row)?,
                                    cancel,
                                    |order_match| {
                                        j4 += 1;
                                        if let Some(event) = orders.observation() {
                                            event.add("output_rows", 1);
                                            event.add("delivered_rows", 1);
                                        }
                                        nation
                                            .probe_signed(
                                                supplier_match.value(0)?,
                                                cancel,
                                                |nation_match| {
                                                    j5 += 1;
                                                    if let Some(event) = nation.observation() {
                                                        event.add("output_rows", 1);
                                                        event.add("delivered_rows", 1);
                                                    }
                                                    let year = crate::temporal_extract::evaluate(
                                                        &DateTimeField::Year,
                                                        order_match.value(0)?.into_cell(),
                                                        &Kind::Date,
                                                        &zone,
                                                    )?;
                                                    let amount = self.amount(
                                                        &batch,
                                                        row,
                                                        matched.value(0)?,
                                                    )?;
                                                    let result = groups.push_values(
                                                        nation_match.value(0)?,
                                                        BatchValue::from_cell(&year),
                                                        amount,
                                                        cancel,
                                                    );
                                                    if result.is_ok()
                                                        && let Some(event) = nation.observation()
                                                    {
                                                        event.add("downstream_success_rows", 1);
                                                    }
                                                    result
                                                },
                                            )
                                            .inspect(|_| {
                                                if let Some(event) = orders.observation() {
                                                    event.add("downstream_success_rows", 1);
                                                }
                                            })
                                    },
                                )
                                .inspect(|_| {
                                    if let Some(event) = supplier.observation() {
                                        event.add("downstream_success_rows", 1);
                                    }
                                })
                        },
                    )
                    .inspect(|_| {
                        if let Some(event) = bridge_table.observation() {
                            event.add("downstream_success_rows", 1);
                        }
                    })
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

fn observe_instances(table: &CompactHashTable<'_>, build: &[&Leaf], probe: &[&Leaf]) {
    if let Some(event) = table.observation() {
        let values = |leaves: &[&Leaf]| {
            leaves
                .iter()
                .map(|leaf| serde_json::json!({"name": leaf.name, "instance": leaf.instance}))
                .collect::<Vec<_>>()
        };
        event.set("build_instances", serde_json::json!(values(build)));
        event.set("probe_instances", serde_json::json!(values(probe)));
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
            crate::cte_diagnostics::write_diagnostic_with(|buffer| {
                let query_id = crate::batch::telemetry_query_id();
                write!(
                    buffer,
                    "mors_exec query_id={query_id} operator=grouped_join_scan leaf={role} metrics={metrics:?}"
                )
            });
            #[cfg(test)]
            if TEST_CANCEL_AT_TRACE.replace(false) {
                TEST_CPU_AT_TRACE.set(super::scheduler::CpuPool::shared().active_for_test());
                self.cancel
                    .store(true, std::sync::atomic::Ordering::Release);
            }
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
                    crate::cte_diagnostics::write_diagnostic_with(|buffer| {
                        let query_id = crate::batch::telemetry_query_id();
                        let metrics = source.metrics();
                        write!(buffer, "mors_exec query_id={query_id} operator=grouped_join_guard_scan leaf=fact limit={max} metrics={metrics:?}")
                    });
                }
                Ok(())
            },
        )?;
        Ok(rows <= max)
    }

    fn join(&self, node: &str, table: &CompactHashTable<'_>, output_rows: usize) {
        if let Some(event) = table.observation() {
            event.set("status", "complete");
            event.set("output_rows", output_rows);
        }
        if self.trace {
            crate::cte_diagnostics::write_diagnostic_with(|buffer| {
                let query_id = crate::batch::telemetry_query_id();
                let metrics = table.metrics();
                write!(
                    buffer,
                    "mors_exec query_id={query_id} operator=grouped_join_stage node={node} build_rows={} output_rows={output_rows} encoded_bytes={} allocated_bytes={} build_peak={} query_used={} query_peak={}",
                    metrics.retained_rows,
                    metrics.encoded_bytes,
                    metrics.allocated_bytes,
                    metrics.peak_bytes,
                    self.budget.used(),
                    self.budget.peak(),
                )
            });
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
        source: Option<&crate::join::diagnostic::Event>,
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
        if let Some(event) = source {
            event.add("gather_buffered_rows", 1);
        }
        if batch.rows() == ROWS {
            self.flush(table, cancel, source)?;
        }
        Ok(())
    }

    fn flush(
        &mut self,
        table: &mut CompactHashTable<'_>,
        cancel: &AtomicBool,
        source: Option<&crate::join::diagnostic::Event>,
    ) -> Result<()> {
        if let Some((batch, ticket)) = self.batch.take() {
            let rows = batch.rows();
            let chunk = DataChunk::from_batch(batch, ticket)?;
            if let Some(event) = source {
                event.add("delivered_rows", rows);
            }
            let result = table.build(&chunk, cancel);
            if result.is_ok()
                && let Some(event) = source
            {
                event.add("downstream_success_rows", rows);
            }
            result?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod diagnostic_tests {
    use super::*;
    use crate::execute::join::KeyLayout;
    use crate::join::diagnostic::TestCommandOutput;
    use std::sync::atomic::Ordering;

    #[test]
    fn w4_p1f2_gather_delivery_at_flush_and_failed_build() {
        if std::env::var_os("MORS_P1F2_GATHER_CHILD").is_some() {
            let _statement = crate::join::diagnostic::Statement::start("test-gather");
            let budget = Budget::new(1_000_000);
            let layout = KeyLayout::bind(&[(SlotId(0), Kind::Int, SlotId(0), Kind::Int)]).unwrap();
            let cancel = AtomicBool::new(false);
            let mut table =
                CompactHashTable::new(&layout, &[], &budget, ahash::RandomState::new()).unwrap();
            for flush in [false, true] {
                let event = crate::join::diagnostic::Event::new(
                    "vector",
                    if flush { "flush" } else { "buffer" }.into(),
                    1,
                );
                let mut gather = Gather::new(schema(vec![Kind::Int]), &budget);
                gather
                    .push([BatchValue::Int(7)], &mut table, &cancel, Some(&event))
                    .unwrap();
                cancel.store(true, Ordering::Release);
                if flush {
                    assert_eq!(
                        gather
                            .flush(&mut table, &cancel, Some(&event))
                            .unwrap_err()
                            .code,
                        1317
                    );
                }
                drop(gather);
                cancel.store(false, Ordering::Release);
            }
            return;
        }
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "execute::grouped_join::diagnostic_tests::w4_p1f2_gather_delivery_at_flush_and_failed_build", "--nocapture"])
            .env("MORS_P1F2_GATHER_CHILD", "1")
            .env("MORS_JOIN_EVENTS", "1")
            .join_test_output().unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let stderr = String::from_utf8(output.stderr).unwrap();
        let events = stderr
            .lines()
            .filter_map(|line| line.strip_prefix("mors_join_event "))
            .map(|line| {
                serde_json::from_str::<serde_json::Value>(line.split(" event_seq=").next().unwrap())
                    .unwrap()
            })
            .collect::<Vec<_>>();
        let buffered = events
            .iter()
            .find(|event| event["node"] == "buffer")
            .unwrap();
        assert_eq!(buffered["gather_buffered_rows"], 1);
        assert!(buffered.get("delivered_rows").is_none());
        let failed = events
            .iter()
            .find(|event| event["node"] == "flush")
            .unwrap();
        assert_eq!(failed["gather_buffered_rows"], 1);
        assert_eq!(failed["delivered_rows"], 1);
        assert!(failed.get("downstream_success_rows").is_none());
    }
}
