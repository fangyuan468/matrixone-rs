use super::{ChunkGather, ExecContext, PhysicalOp, SORT_HEADROOM_BYTES, sort_spill_threshold};
use crate::batch::lease::Reservation;
use crate::batch::{DataChunk, SlotId};
use crate::execute::expression::BoundExpr;
use crate::execute::spill::ExternalSortRuns;
use crate::sort::{SortDirection, compare_sort_values};
use crate::types::{Cell, Error, Result, Schema, check_cancel};
use std::sync::atomic::Ordering as AtomicOrdering;

const TOPN_HEAP_LIMIT: usize = 16_384;

pub(in crate::execute) struct SortOp {
    pub(in crate::execute) input: Box<PhysicalOp>,
    pub(in crate::execute) keys: Vec<(BoundExpr, SortDirection)>,
    pub(in crate::execute) limit: Option<usize>,
    pub(in crate::execute) offset: usize,
    pub(in crate::execute) output_schema: Schema,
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
    pub(super) fn execute(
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
            #[cfg(all(test, target_os = "linux"))]
            let _topn = crate::c08_multilane_audit_tests::phases::enter("topn");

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

        #[cfg(all(test, target_os = "linux"))]
        let _topn = crate::c08_multilane_audit_tests::phases::enter("topn");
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

        #[cfg(all(test, target_os = "linux"))]
        let _select = crate::c08_multilane_audit_tests::phases::enter("select");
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
            _ticket: Reservation,
        }

        let sort_entries = |entries: &mut Vec<SortEntry>| -> Result<()> {
            let mut sort_error: Option<Error> = None;

            #[cfg(all(test, target_os = "linux"))]
            let _compare = crate::c08_multilane_audit_tests::phases::enter("compare");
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

        // Borrow the run while writing so both the payload and vector capacity
        // remain charged until the corresponding allocations are released.
        let write_run = |runs: &mut ExternalSortRuns, entries: &[SortEntry]| {
            runs.write_run(
                entries
                    .iter()
                    .map(|e| (e.keys.as_slice(), e.row.as_slice())),
                exec.budget,
                exec.cancel,
            )
        };
        let mut entries: Vec<SortEntry> = Vec::new();
        let mut buffered_bytes = 0usize;
        let mut vec_ticket = exec.budget.reserve(0)?;
        let mut runs: Option<ExternalSortRuns> = None;
        let threshold = sort_spill_threshold(exec.budget);

        let patterns = crate::like::Patterns::default();
        self.input.execute(exec, &mut |chunk| {
            #[cfg(all(test, target_os = "linux"))]
            let _prepare = crate::c08_multilane_audit_tests::phases::enter("prepare");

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

                if !entries.is_empty()
                    && (buffered_bytes >= threshold
                        || exec.budget.available() < SORT_HEADROOM_BYTES)
                {
                    sort_entries(&mut entries)?;

                    #[cfg(all(test, target_os = "linux"))]
                    let _write = crate::c08_multilane_audit_tests::phases::enter("write");
                    let external = match runs.as_mut() {
                        Some(external) => external,
                        None => runs.insert(ExternalSortRuns::new()?),
                    };
                    write_run(external, &entries)?;
                    entries.clear();
                    buffered_bytes = 0;
                    #[cfg(test)]
                    crate::execute::physical::TEST_SORT_RUN_HOOK.with(|hook| {
                        if let Some(hook) = hook.borrow().as_ref() {
                            hook();
                        }
                    });
                }

                if entries.len() == entries.capacity() {
                    let next_cap = (entries.capacity() * 2).max(32);
                    let next_ticket = exec
                        .budget
                        .reserve(next_cap * std::mem::size_of::<SortEntry>())?;
                    entries
                        .try_reserve_exact(next_cap - entries.len())
                        .map_err(|_| Error::resource("sort entry allocation failed"))?;
                    vec_ticket = next_ticket;
                }
                let ticket = exec.budget.reserve(payload_bytes)?;
                buffered_bytes = buffered_bytes.saturating_add(payload_bytes);
                entries.push(SortEntry {
                    keys,
                    row,
                    _ticket: ticket,
                });
            }
            Ok(())
        })?;

        sort_entries(&mut entries)?;
        if let Some(mut external) = runs {
            if !entries.is_empty() {
                #[cfg(all(test, target_os = "linux"))]
                let _write = crate::c08_multilane_audit_tests::phases::enter("write");
                write_run(&mut external, &entries)?;
            }
            drop(entries);
            drop(vec_ticket);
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

            #[cfg(all(test, target_os = "linux"))]
            let _merge = crate::c08_multilane_audit_tests::phases::enter("merge");
            external.merge_into(&directions, exec.budget, exec.cancel, |row| {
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

        #[cfg(all(test, target_os = "linux"))]
        let _select = crate::c08_multilane_audit_tests::phases::enter("select");
        let start = self.offset.min(entries.len());
        let end = self.limit.map_or(entries.len(), |limit| {
            start.saturating_add(limit).min(entries.len())
        });
        let mut gather = ChunkGather::new(self.output_schema.clone(), exec.budget);
        for entry in entries.drain(start..end) {
            check_cancel(exec.cancel)?;
            gather.push_cells(&entry.row, exec.cancel, sink)?;
        }
        drop(entries);
        drop(vec_ticket);
        gather.flush(exec.cancel, sink)
    }
}
