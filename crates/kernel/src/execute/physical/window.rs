//! Window partitioning, ordering and value computation.
use super::{ChunkGather, ExecContext, PhysicalOp, SORT_HEADROOM_BYTES, sort_spill_threshold};
use crate::{
    batch::{DataChunk, lease::Reservation},
    context::EvalContext,
    execute::{
        scheduler::Coordinator,
        spill::ExternalSortRuns,
        window::{Window, WindowKind, WindowPlan},
    },
    sort::{SortDirection, compare_sort_values},
    types::*,
};
use std::{cell::RefCell, cmp::Ordering, sync::atomic::AtomicBool};

pub(in crate::execute) struct WindowOp {
    pub(in crate::execute) input: Box<PhysicalOp>,
    pub(in crate::execute) plan: WindowPlan,
    pub(in crate::execute) output_schema: Schema,
}

impl WindowOp {
    pub(super) fn execute(
        &self,
        exec: &ExecContext<'_, '_, '_>,
        sink: &mut dyn FnMut(DataChunk) -> Result<()>,
    ) -> Result<()> {
        self.plan
            .execute(&self.input, &self.output_schema, exec, sink)
    }
}

type RowEmit<'a> = &'a mut dyn FnMut(Row) -> Result<()>;
type RowFeed<'a> = &'a mut dyn FnMut(RowEmit<'_>) -> Result<()>;

fn estimated_cell_bytes(cell: &Cell) -> usize {
    crate::types::row_cell_payload(cell).saturating_add(16)
}

fn estimated_row_bytes(row: &[Cell]) -> usize {
    let cells = row
        .iter()
        .map(estimated_cell_bytes)
        .fold(0usize, usize::saturating_add);
    cells.saturating_add(128)
}

fn sum_add(acc: &mut Cell, arg: Cell, out_kind: &Kind) -> Result<()> {
    if matches!(arg, Cell::Null) {
        return Ok(());
    }
    match out_kind {
        Kind::Int => {
            let add = match arg {
                Cell::Int(v) => i128::from(v),
                Cell::UInt(v) => i128::from(v),
                Cell::Float(v) => v as i128,
                _ => return Err(bad("invalid SUM window operand")),
            };
            let cur = match *acc {
                Cell::Null => 0i128,
                Cell::Int(v) => i128::from(v),
                _ => unreachable!(),
            };
            let next = cur
                .checked_add(add)
                .and_then(|v| i64::try_from(v).ok())
                .ok_or_else(|| bad("integer SUM overflow"))?;
            *acc = Cell::Int(next);
        }
        Kind::Uint64 => {
            let add = match arg {
                Cell::UInt(v) => v,
                Cell::Int(v) if v >= 0 => v as u64,
                _ => return Err(bad("invalid unsigned SUM window operand")),
            };
            let cur = match *acc {
                Cell::Null => 0u64,
                Cell::UInt(v) => v,
                _ => unreachable!(),
            };
            *acc = Cell::UInt(
                cur.checked_add(add)
                    .ok_or_else(|| bad("unsigned SUM overflow"))?,
            );
        }
        Kind::Float => {
            let add = match arg {
                Cell::Float(v) => v,
                Cell::Int(v) => v as f64,
                Cell::UInt(v) => v as f64,
                Cell::Decimal(ref s) => s.parse::<f64>().unwrap_or(f64::NAN),
                _ => return Err(bad("invalid float SUM window operand")),
            };
            let cur = match *acc {
                Cell::Null => 0.0,
                Cell::Float(v) => v,
                _ => unreachable!(),
            };
            *acc = Cell::Float(cur + add);
        }
        Kind::Decimal(p, s) => {
            let coerced = crate::decimal::coerce(arg, *p, *s)?;
            match (std::mem::replace(acc, Cell::Null), coerced) {
                (Cell::Null, val) => *acc = val,
                (Cell::Decimal(left), Cell::Decimal(right)) => {
                    *acc = crate::decimal::aggregate_add(&left, &right, *p, *s)?;
                }
                _ => return Err(bad("invalid DECIMAL SUM window operand")),
            }
        }
        _ => return Err(bad("invalid SUM window output type")),
    }
    Ok(())
}

fn fold_window_acc(kind: &WindowKind, acc: &mut Cell, arg: Cell) -> Result<()> {
    match kind {
        WindowKind::CountStar => {
            if let Cell::Int(n) = *acc {
                *acc = Cell::Int(
                    n.checked_add(1)
                        .ok_or_else(|| Error::resource("COUNT exceeds int64"))?,
                );
            }
        }
        WindowKind::Count(_) => {
            if !matches!(arg, Cell::Null)
                && let Cell::Int(n) = *acc
            {
                *acc = Cell::Int(
                    n.checked_add(1)
                        .ok_or_else(|| Error::resource("COUNT exceeds int64"))?,
                );
            }
        }
        WindowKind::Sum { out_kind, .. } => sum_add(acc, arg, out_kind)?,
        WindowKind::Min(_) => {
            if !matches!(arg, Cell::Null) {
                match *acc {
                    Cell::Null => *acc = arg,
                    ref cur if crate::expr::compare(&arg, cur)? == Ordering::Less => *acc = arg,
                    _ => {}
                }
            }
        }
        WindowKind::Max(_) => {
            if !matches!(arg, Cell::Null) {
                match *acc {
                    Cell::Null => *acc = arg,
                    ref cur if crate::expr::compare(&arg, cur)? == Ordering::Greater => *acc = arg,
                    _ => {}
                }
            }
        }
        WindowKind::RowNumber | WindowKind::FirstValue(_) => unreachable!(),
    }
    Ok(())
}

fn initial_acc(kind: &WindowKind) -> Cell {
    match kind {
        WindowKind::CountStar | WindowKind::Count(_) => Cell::Int(0),
        _ => Cell::Null,
    }
}

fn keys_equal(left: &[Cell], right: &[Cell], dirs: &[SortDirection]) -> Result<bool> {
    if left.len() != right.len() {
        return Ok(false);
    }
    for ((a, b), dir) in left.iter().zip(right).zip(dirs) {
        if compare_sort_values(a, b, *dir)? != Ordering::Equal {
            return Ok(false);
        }
    }
    Ok(true)
}

#[cfg(test)]
thread_local! {
    pub(super) static WINDOW_SORT_TASKS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

fn sort_key_runs(
    rows: &mut [(Vec<Cell>, Vec<Cell>)],
    directions: &[SortDirection],
    cancel: &AtomicBool,
    coordinator: &RefCell<&mut Coordinator<'_>>,
) -> Result<()> {
    // A scan may call the sink with its coordinator already borrowed. Nested
    // plans and these callbacks must keep using the caller's permit.
    if rows.len() < 4096 {
        return sort_key_runs_serial(rows, directions, cancel);
    }
    let Ok(mut coord) = coordinator.try_borrow_mut() else {
        return sort_key_runs_serial(rows, directions, cancel);
    };
    let Some(pool) = coord.parallel_pool() else {
        return sort_key_runs_serial(rows, directions, cancel);
    };
    let chunks = pool.limit().min(rows.len() / 2048);
    let width = rows.len().div_ceil(chunks);
    // Release the outer permit while the sort acquires one for its producer.
    coord.pause(|| {
        pool.run_bounded(
            cancel,
            chunks,
            |chunk: &mut [(Vec<Cell>, Vec<Cell>)]| sort_key_runs_serial(chunk, directions, cancel),
            |primary, worker| {
                let Some(mut worker) = worker else {
                    return Ok(());
                };
                let mut ranges = rows.chunks_mut(width);
                let first = ranges.next().expect("nonempty window sort");
                for range in ranges {
                    worker.submit(range, cancel)?;
                }
                sort_key_runs_serial(first, directions, cancel)?;
                while worker.drain(primary)?.is_some() {
                    #[cfg(test)]
                    WINDOW_SORT_TASKS.set(WINDOW_SORT_TASKS.get() + 1);
                }
                Ok(())
            },
        )?;
        // Only reborrow the whole slice once all scoped tasks have joined.
        pool.with_permit(cancel, || sort_key_runs_serial(rows, directions, cancel))
    })
}

fn sort_key_runs_serial(
    rows: &mut [(Vec<Cell>, Vec<Cell>)],
    directions: &[SortDirection],
    cancel: &AtomicBool,
) -> Result<()> {
    check_cancel(cancel)?;
    let mut compare_error = None;
    let mut checks = 0u32;
    rows.sort_by(|(ka, _), (kb, _)| {
        if compare_error.is_some() {
            return Ordering::Equal;
        }
        checks = checks.wrapping_add(1);
        if checks & 1023 == 0
            && let Err(error) = check_cancel(cancel)
        {
            compare_error.get_or_insert(error);
            return Ordering::Equal;
        }
        for ((a, b), dir) in ka.iter().zip(kb).zip(directions) {
            match compare_sort_values(a, b, *dir) {
                Ok(Ordering::Equal) => {}
                Ok(ord) => return ord,
                Err(error) => {
                    compare_error.get_or_insert(error);
                    return Ordering::Equal;
                }
            }
        }
        Ordering::Equal
    });
    if let Some(error) = compare_error {
        return Err(error);
    }
    Ok(())
}

struct RankedItem<P> {
    index: usize,
    partition: P,
    order: Row,
    arg: Cell,
}

struct WindowEval<'source, 'context> {
    source: &'source Schema,
    context: EvalContext<'context>,
}

fn push_window_cell(
    rows: &mut [Row],
    tickets: &mut Vec<Reservation>,
    budget: &crate::batch::lease::Budget,
    window: &Window,
    row_idx: usize,
    value: Cell,
) -> Result<()> {
    debug_assert_eq!(rows[row_idx].len(), window.output);
    tickets.push(budget.reserve(estimated_cell_bytes(&value))?);
    rows[row_idx].push(value);
    Ok(())
}

fn eval_window_arg(
    window: &Window,
    source: &Schema,
    row: &[Cell],
    context: EvalContext<'_>,
) -> Result<Cell> {
    match &window.kind {
        WindowKind::FirstValue(_) | WindowKind::RowNumber | WindowKind::CountStar => Ok(Cell::Null),
        _ => match window.kind.arg_slot() {
            Some(slot) => slot.eval_owned(source, row, context),
            None => Ok(Cell::Null),
        },
    }
}

fn assign_window_values<P: Ord>(
    mut ranked: Vec<RankedItem<P>>,
    rows: &mut [Row],
    tickets: &mut Vec<Reservation>,
    budget: &crate::batch::lease::Budget,
    window: &Window,
    cancel: &AtomicBool,
    eval: &WindowEval<'_, '_>,
) -> Result<()> {
    check_cancel(cancel)?;
    let mut comparison_error = None;
    let mut checks = 0u32;
    ranked.sort_by(|a, b| {
        checks = checks.wrapping_add(1);
        if checks & 1023 == 0
            && let Err(error) = check_cancel(cancel)
        {
            comparison_error.get_or_insert(error);
            return Ordering::Equal;
        }
        match a.partition.cmp(&b.partition) {
            Ordering::Equal => {}
            ordering => return ordering,
        }
        for (index, key) in window.order.iter().enumerate() {
            match compare_sort_values(&a.order[index], &b.order[index], key.direction) {
                Ok(Ordering::Equal) => {}
                Ok(ordering) => return ordering,
                Err(error) => {
                    comparison_error.get_or_insert(error);
                    return Ordering::Equal;
                }
            }
        }
        a.index.cmp(&b.index)
    });
    if let Some(error) = comparison_error {
        return Err(error);
    }
    check_cancel(cancel)?;
    let mut p_start = 0usize;
    while p_start < ranked.len() {
        let mut p_end = p_start + 1;
        while p_end < ranked.len() && ranked[p_end].partition == ranked[p_start].partition {
            p_end += 1;
        }
        match &window.kind {
            WindowKind::RowNumber => {
                for (offset, item) in ranked[p_start..p_end].iter().enumerate() {
                    let number = i64::try_from(offset + 1)
                        .map_err(|_| Error::resource("ROW_NUMBER exceeds int64"))?;
                    push_window_cell(rows, tickets, budget, window, item.index, Cell::Int(number))?;
                }
            }
            WindowKind::FirstValue(slot) => {
                let first =
                    slot.eval_owned(eval.source, &rows[ranked[p_start].index], eval.context)?;
                for item in &ranked[p_start..p_end] {
                    push_window_cell(rows, tickets, budget, window, item.index, first.clone())?;
                }
            }
            WindowKind::CountStar
            | WindowKind::Count(_)
            | WindowKind::Sum { .. }
            | WindowKind::Min(_)
            | WindowKind::Max(_) => {
                let mut acc = initial_acc(&window.kind);
                if window.order.is_empty() {
                    for item in &ranked[p_start..p_end] {
                        fold_window_acc(&window.kind, &mut acc, item.arg.clone())?;
                    }
                    for item in &ranked[p_start..p_end] {
                        push_window_cell(rows, tickets, budget, window, item.index, acc.clone())?;
                    }
                } else {
                    let mut peer_start = p_start;
                    while peer_start < p_end {
                        let mut peer_end = peer_start + 1;
                        while peer_end < p_end && ranked[peer_end].order == ranked[peer_start].order
                        {
                            peer_end += 1;
                        }
                        for item in &ranked[peer_start..peer_end] {
                            fold_window_acc(&window.kind, &mut acc, item.arg.clone())?;
                        }
                        for item in &ranked[peer_start..peer_end] {
                            push_window_cell(
                                rows,
                                tickets,
                                budget,
                                window,
                                item.index,
                                acc.clone(),
                            )?;
                        }
                        peer_start = peer_end;
                    }
                }
            }
        }
        p_start = p_end;
    }
    Ok(())
}

impl WindowPlan {
    fn execute(
        &self,
        input: &PhysicalOp,
        output_schema: &Schema,
        exec: &ExecContext<'_, '_, '_>,
        sink: &mut dyn FnMut(DataChunk) -> Result<()>,
    ) -> Result<()> {
        let context = exec
            .eval_env
            .context
            .ok_or_else(|| Error::unsupported("window execution requires EvalContext"))?;
        let mut gather = ChunkGather::new(output_schema.clone(), exec.budget);
        let base_width = self.source.fields.len();
        let win_exec = exec.without_limit_stop();
        self.execute_with_feed(
            context,
            exec,
            &mut |push_row| {
                input.execute(&win_exec, &mut |chunk| {
                    check_cancel(exec.cancel)?;
                    let count = chunk.selected().len();
                    for row_idx in 0..count {
                        let physical = chunk.selected().get(row_idx)? as usize;
                        let mut row = Vec::with_capacity(base_width + self.windows.len());
                        for col in chunk.columns().iter().take(base_width) {
                            row.push(col.value(physical)?.into_cell());
                        }
                        push_row(row)?;
                    }
                    Ok(())
                })
            },
            &mut |row| gather.push_cells(&row, exec.cancel, sink),
        )?;
        gather.flush(exec.cancel, sink)
    }

    fn execute_with_feed(
        &self,
        context: EvalContext<'_>,
        exec: &ExecContext<'_, '_, '_>,
        feed: RowFeed<'_>,
        emit: RowEmit<'_>,
    ) -> Result<()> {
        let eval_cache = crate::context::EvaluationCache::default();
        let eval_context = EvalContext {
            evaluation_cache: context.evaluation_cache.or(Some(&eval_cache)),
            ..context
        };
        if self.windows.len() == 1 {
            return self.execute_single(&self.windows[0], exec, eval_context, feed, emit);
        }
        self.execute_multi(exec.budget, exec.cancel, eval_context, feed, emit)
    }

    fn execute_single(
        &self,
        window: &Window,
        exec: &ExecContext<'_, '_, '_>,
        eval_context: EvalContext<'_>,
        feed: RowFeed<'_>,
        emit: RowEmit<'_>,
    ) -> Result<()> {
        let (budget, cancel) = (exec.budget, exec.cancel);
        let part_len = window.partition.len();
        let order_len = window.order.len();
        let asc = SortDirection {
            ascending: true,
            nulls_first: true,
        };
        let mut directions = Vec::with_capacity(part_len + order_len + 1);
        directions.resize(part_len, asc);
        directions.extend(window.order.iter().map(|o| o.direction));
        directions.push(asc);

        let threshold = sort_spill_threshold(budget);
        let mut in_mem: Vec<(Vec<Cell>, Vec<Cell>)> = Vec::new();
        let mut tickets: Vec<Reservation> = Vec::new();
        let mut buffered_bytes = 0usize;
        let mut runs: Option<ExternalSortRuns> = None;
        let mut row_seq = 0i64;
        let spill_run = |runs: &mut ExternalSortRuns, rows: &mut Vec<(Vec<Cell>, Vec<Cell>)>| {
            sort_key_runs(rows, &directions, cancel, exec.coordinator)?;
            runs.write_run(
                rows.iter()
                    .map(|(keys, row)| (keys.as_slice(), row.as_slice())),
                budget,
                cancel,
            )?;
            rows.clear();
            Ok::<_, Error>(())
        };

        feed(&mut |row| {
            check_cancel(cancel)?;
            let mut keys = Vec::with_capacity(part_len + order_len + 1);
            for slot in &window.partition {
                keys.push(slot.eval_owned(&self.source, &row, eval_context)?);
            }
            for ord in &window.order {
                keys.push(ord.slot.eval_owned(&self.source, &row, eval_context)?);
            }
            keys.push(Cell::Int(row_seq));
            row_seq = row_seq.saturating_add(1);

            let bytes = estimated_row_bytes(&row).saturating_add(estimated_row_bytes(&keys));
            tickets.push(budget.reserve(bytes)?);
            buffered_bytes = buffered_bytes.saturating_add(bytes);
            in_mem.push((keys, row));

            if buffered_bytes >= threshold || budget.available() < SORT_HEADROOM_BYTES {
                let spill_runs = match runs.as_mut() {
                    Some(r) => r,
                    None => runs.insert(ExternalSortRuns::new()?),
                };
                spill_run(spill_runs, &mut in_mem)?;
                tickets.clear();
                buffered_bytes = 0;
            }
            Ok(())
        })?;

        let part_dirs = &directions[..part_len];
        let order_dirs = &directions[part_len..part_len + order_len];
        let mut current_part: Option<Vec<Cell>> = None;
        let mut current_order: Option<Vec<Cell>> = None;
        let mut row_num = 0i64;
        let mut first_val: Option<Cell> = None;
        let mut acc = initial_acc(&window.kind);
        let mut pending_rows: Vec<Vec<Cell>> = Vec::new();
        let mut pending_tickets: Vec<Reservation> = Vec::new();

        fn flush_pending(
            pending: &mut Vec<Vec<Cell>>,
            p_tickets: &mut Vec<Reservation>,
            val: &Cell,
            emit: &mut dyn FnMut(Row) -> Result<()>,
        ) -> Result<()> {
            for mut r in pending.drain(..) {
                r.push(val.clone());
                emit(r)?;
            }
            p_tickets.clear();
            Ok(())
        }

        let mut process_row = |keys: Vec<Cell>, mut row: Vec<Cell>| -> Result<()> {
            let (part_key, rest) = keys.split_at(part_len);
            let order_key = &rest[..order_len];
            let same_part = match current_part.as_deref() {
                Some(prev) => keys_equal(prev, part_key, part_dirs)?,
                None => false,
            };
            if !same_part {
                if !pending_rows.is_empty() {
                    flush_pending(&mut pending_rows, &mut pending_tickets, &acc, emit)?;
                }
                current_part = Some(part_key.to_vec());
                current_order = None;
                row_num = 0;
                first_val = None;
                acc = initial_acc(&window.kind);
            }
            match &window.kind {
                WindowKind::RowNumber => {
                    row_num = row_num
                        .checked_add(1)
                        .ok_or_else(|| Error::resource("ROW_NUMBER exceeds int64"))?;
                    row.push(Cell::Int(row_num));
                    emit(row)?;
                }
                WindowKind::FirstValue(slot) => {
                    let val = match &first_val {
                        Some(v) => v.clone(),
                        None => {
                            let v = slot.eval_owned(&self.source, &row, eval_context)?;
                            first_val = Some(v.clone());
                            v
                        }
                    };
                    row.push(val);
                    emit(row)?;
                }
                WindowKind::CountStar
                | WindowKind::Count(_)
                | WindowKind::Sum { .. }
                | WindowKind::Min(_)
                | WindowKind::Max(_) => {
                    let arg = match window.kind.arg_slot() {
                        Some(slot) => slot.eval_owned(&self.source, &row, eval_context)?,
                        None => Cell::Null,
                    };
                    if order_len == 0 {
                        fold_window_acc(&window.kind, &mut acc, arg)?;
                        pending_tickets.push(budget.reserve(estimated_row_bytes(&row))?);
                        pending_rows.push(row);
                    } else {
                        let same_order = match current_order.as_deref() {
                            Some(prev) => keys_equal(prev, order_key, order_dirs)?,
                            None => false,
                        };
                        if !same_order && !pending_rows.is_empty() {
                            flush_pending(&mut pending_rows, &mut pending_tickets, &acc, emit)?;
                        }
                        current_order = Some(order_key.to_vec());
                        fold_window_acc(&window.kind, &mut acc, arg)?;
                        pending_tickets.push(budget.reserve(estimated_row_bytes(&row))?);
                        pending_rows.push(row);
                    }
                }
            }
            Ok(())
        };

        if let Some(mut spill_runs) = runs {
            if !in_mem.is_empty() {
                spill_run(&mut spill_runs, &mut in_mem)?;
                tickets.clear();
            }
            drop(in_mem);
            spill_runs.merge_with_keys(&directions, budget, cancel, process_row)?;
        } else {
            sort_key_runs(&mut in_mem, &directions, cancel, exec.coordinator)?;
            for (keys, row) in in_mem {
                process_row(keys, row)?;
            }
            tickets.clear();
        }
        if !pending_rows.is_empty() {
            flush_pending(&mut pending_rows, &mut pending_tickets, &acc, emit)?;
        }
        Ok(())
    }

    fn execute_multi(
        &self,
        budget: &crate::batch::lease::Budget,
        cancel: &AtomicBool,
        eval_context: EvalContext<'_>,
        feed: RowFeed<'_>,
        emit: RowEmit<'_>,
    ) -> Result<()> {
        let mut rows: Vec<Row> = Vec::new();
        let mut tickets: Vec<Reservation> = Vec::new();
        feed(&mut |mut row| {
            check_cancel(cancel)?;
            row.reserve(self.windows.len());
            tickets.push(budget.reserve(estimated_row_bytes(&row))?);
            rows.push(row);
            Ok(())
        })?;
        if rows.is_empty() {
            return Ok(());
        }

        let mut scratch = Cell::Null;
        let eval = WindowEval {
            source: &self.source,
            context: eval_context,
        };
        for window in &self.windows {
            let mut rank_tickets: Vec<Reservation> = Vec::new();
            match window.partition.as_slice() {
                [] => {
                    let mut ranked = Vec::with_capacity(rows.len());
                    for (index, row) in rows.iter().enumerate() {
                        if index & 1023 == 0 {
                            check_cancel(cancel)?;
                        }
                        let mut order = Vec::with_capacity(window.order.len());
                        for item in &window.order {
                            order.push(item.slot.eval_owned(&self.source, row, eval_context)?);
                        }
                        let arg = eval_window_arg(window, &self.source, row, eval.context)?;
                        let bytes =
                            estimated_row_bytes(&order).saturating_add(estimated_cell_bytes(&arg));
                        rank_tickets.push(budget.reserve(bytes)?);
                        ranked.push(RankedItem {
                            index,
                            partition: (),
                            order,
                            arg,
                        });
                    }
                    assign_window_values(
                        ranked,
                        &mut rows,
                        &mut tickets,
                        budget,
                        window,
                        cancel,
                        &eval,
                    )?;
                }
                [slot] => {
                    let mut ranked = Vec::with_capacity(rows.len());
                    for (index, row) in rows.iter().enumerate() {
                        if index & 1023 == 0 {
                            check_cancel(cancel)?;
                        }
                        let part_cell =
                            slot.eval_borrowed(&self.source, row, eval_context, &mut scratch)?;
                        let partition = crate::keys::equality_key(part_cell)?;
                        let mut order = Vec::with_capacity(window.order.len());
                        for item in &window.order {
                            order.push(item.slot.eval_owned(&self.source, row, eval_context)?);
                        }
                        let arg = eval_window_arg(window, &self.source, row, eval.context)?;
                        let bytes = estimated_cell_bytes(part_cell)
                            .saturating_add(estimated_row_bytes(&order))
                            .saturating_add(estimated_cell_bytes(&arg));
                        rank_tickets.push(budget.reserve(bytes)?);
                        ranked.push(RankedItem {
                            index,
                            partition,
                            order,
                            arg,
                        });
                    }
                    assign_window_values(
                        ranked,
                        &mut rows,
                        &mut tickets,
                        budget,
                        window,
                        cancel,
                        &eval,
                    )?;
                }
                slots => {
                    let mut ranked = Vec::with_capacity(rows.len());
                    for (index, row) in rows.iter().enumerate() {
                        if index & 1023 == 0 {
                            check_cancel(cancel)?;
                        }
                        let mut partition = Vec::with_capacity(slots.len());
                        let mut part_bytes = 128usize;
                        for slot in slots {
                            let cell =
                                slot.eval_borrowed(&self.source, row, eval_context, &mut scratch)?;
                            part_bytes = part_bytes.saturating_add(estimated_cell_bytes(cell));
                            partition.push(crate::keys::equality_key(cell)?);
                        }
                        let mut order = Vec::with_capacity(window.order.len());
                        for item in &window.order {
                            order.push(item.slot.eval_owned(&self.source, row, eval_context)?);
                        }
                        let arg = eval_window_arg(window, &self.source, row, eval.context)?;
                        let bytes = part_bytes
                            .saturating_add(estimated_row_bytes(&order))
                            .saturating_add(estimated_cell_bytes(&arg));
                        rank_tickets.push(budget.reserve(bytes)?);
                        ranked.push(RankedItem {
                            index,
                            partition,
                            order,
                            arg,
                        });
                    }
                    assign_window_values(
                        ranked,
                        &mut rows,
                        &mut tickets,
                        budget,
                        window,
                        cancel,
                        &eval,
                    )?;
                }
            }
        }

        for row in rows {
            emit(row)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cpu_pool::CpuPool;

    const ASC: SortDirection = SortDirection {
        ascending: true,
        nulls_first: true,
    };

    fn rows(n: i64) -> Vec<(Vec<Cell>, Row)> {
        (0..n)
            .map(|i| (vec![Cell::Int(i % 7)], vec![Cell::Int(i)]))
            .collect()
    }

    fn check_sorted(
        n: i64,
        cancel: &AtomicBool,
        coord: &mut Coordinator<'_>,
        borrowed: bool,
    ) -> Result<usize> {
        let coordinator = RefCell::new(coord);
        let _scan = borrowed.then(|| coordinator.borrow_mut());
        let mut actual = rows(n);
        WINDOW_SORT_TASKS.set(0);
        sort_key_runs(&mut actual, &[ASC], cancel, &coordinator)?;
        let expected = (0..7).flat_map(|i| (i..n).step_by(7));
        assert!(
            actual
                .into_iter()
                .map(|(_, row)| row)
                .eq(expected.map(|i| vec![Cell::Int(i)]))
        );
        Ok(WINDOW_SORT_TASKS.get())
    }

    #[test]
    fn window_sort_respects_worker_limits_and_borrowed_coordinators() {
        let cancel = AtomicBool::new(false);
        for (limit, n, tasks) in [
            (1, 4096, 0),
            (2, 4095, 0),
            (2, 4096, 1),
            (4, 4096, 1),
            (4, 8193, 3),
        ] {
            let pool = CpuPool::new(limit);
            pool.run_ready(
                &cancel,
                false,
                |()| Ok(()),
                |coord, _| {
                    assert_eq!(check_sorted(n, &cancel, coord, false)?, tasks);
                    assert_eq!(pool.active_for_test(), 1);
                    assert_eq!(check_sorted(n, &cancel, coord, true)?, 0);
                    pool.run_nested(&cancel, |nested| {
                        assert_eq!(check_sorted(n, &cancel, nested, false)?, 0);
                        Ok(())
                    })
                },
            )
            .unwrap();
            assert_eq!(pool.active_for_test(), 0);
            assert!(pool.max_active_for_test() <= limit);
        }
    }

    #[test]
    fn window_sort_shares_cpu_across_sessions_and_releases_on_error() {
        let pool = CpuPool::new(2);
        let cancel = AtomicBool::new(false);
        let start = std::sync::Barrier::new(2);
        std::thread::scope(|scope| {
            for _ in 0..2 {
                scope.spawn(|| {
                    pool.run_ready(
                        &cancel,
                        false,
                        |()| Ok(()),
                        |coord, _| {
                            start.wait();
                            assert_eq!(check_sorted(8192, &cancel, coord, false)?, 1);
                            Ok(())
                        },
                    )
                    .unwrap();
                });
            }
        });
        assert_eq!(pool.max_active_for_test(), 2);
        assert_eq!(pool.active_for_test(), 0);
        for cancelled in [false, true] {
            let mut input = rows(4096);
            // Only the worker's half contains a comparison error.
            input[2048].0[0] = Cell::Text("mismatch".to_owned());
            let error = pool
                .run_ready(
                    &cancel,
                    false,
                    |()| Ok(()),
                    |coord, _| {
                        cancel.store(cancelled, std::sync::atomic::Ordering::Release);
                        sort_key_runs(&mut input, &[ASC], &cancel, &RefCell::new(coord))
                    },
                )
                .unwrap_err();
            assert_eq!(error.code, if cancelled { 1317 } else { 1235 });
            assert_eq!(pool.active_for_test(), 0);
            cancel.store(false, std::sync::atomic::Ordering::Release);
        }
        // A successful parallel scan must return the producer's permit.
        pool.run_ready(
            &cancel,
            false,
            |()| Ok(()),
            |coord, _| {
                coord.with_worker_limit(pool.limit(), |(), _| Ok(()), |_, _| Ok(()))?;
                assert_eq!(pool.active_for_test(), 1);
                assert_eq!(check_sorted(4096, &cancel, coord, false)?, 1);
                assert_eq!(pool.active_for_test(), 1);
                Ok(())
            },
        )
        .unwrap();
    }
}
