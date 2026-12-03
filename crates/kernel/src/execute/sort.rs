//! Bounded complete-result sort for the Q9 output shape.
use super::{Flow, schema};
use crate::batch::{BatchValue, DataBatch, DataChunk, SlotId};
use crate::sort::{SortDirection, compare_sort_values};
use crate::types::{Cell, Error, Kind, Result, check_cancel};
use std::cmp::Ordering;
use std::sync::atomic::AtomicBool;

pub(super) fn finish(
    input: DataChunk,
    amount: Kind,
    cancel: &AtomicBool,
    sink: impl FnOnce(DataChunk) -> Result<Flow>,
) -> Result<Flow> {
    check_cancel(cancel)?;
    if !matches!(amount, Kind::Decimal(p, s) if (1..=65).contains(&p) && s <= p) {
        return Err(crate::types::bad("invalid sort amount type"));
    }
    let budget = input.budget().clone();
    let count = input.selected().len();
    let indices_bytes = count
        .checked_mul(std::mem::size_of::<usize>())
        .ok_or_else(|| Error::resource("sort size overflow"))?;
    let _indices = budget.reserve(indices_bytes)?;
    let mut indices: Vec<usize> = (0..count).collect();
    let text_order = SortDirection {
        ascending: true,
        nulls_first: true,
    };
    let year_order = SortDirection {
        ascending: false,
        nulls_first: false,
    };
    let mut max_text = 0usize;
    let mut text_bytes = 0usize;
    for row in 0..count {
        check_cancel(cancel)?;
        let text = input.value(SlotId(0), row)?;
        let len = match text {
            BatchValue::Text(s) => s.len(),
            BatchValue::Cell(Cell::Text(s)) => s.len(),
            BatchValue::Null => 0,
            _ => return Err(crate::types::bad("invalid sort text")),
        };
        match input.value(SlotId(1), row)? {
            BatchValue::Int(_) | BatchValue::Null | BatchValue::Cell(Cell::Int(_)) => {}
            _ => return Err(crate::types::bad("invalid sort year")),
        }
        let bounded = |s: &str| s.len() <= 128 && !s.contains(['e', 'E']);
        match input.value(SlotId(2), row)? {
            BatchValue::Null => {}
            BatchValue::Decimal(v) if v.formatted_len().is_some_and(|n| n <= 128) => {}
            BatchValue::DecimalText(s) if bounded(s) => {}
            BatchValue::Cell(Cell::Decimal(s)) if bounded(s) => {}
            _ => return Err(Error::unsupported("sort amount outside fixed domain")),
        }
        max_text = max_text.max(len);
        text_bytes = text_bytes
            .checked_add(len)
            .ok_or_else(|| Error::resource("sort size overflow"))?;
    }
    let scratch_bytes = max_text
        .checked_mul(2)
        .and_then(|n| n.checked_add(1024))
        .ok_or_else(|| Error::resource("sort scratch overflow"))?;
    let _scratch = budget.reserve(scratch_bytes)?;
    // Small P1 results use stable insertion sort; equal keys retain input sequence.
    for i in 1..count {
        let mut j = i;
        while j > 0 {
            check_cancel(cancel)?;
            let a = indices[j - 1];
            let b = indices[j];
            let left = input.value(SlotId(0), a)?.into_cell();
            let right = input.value(SlotId(0), b)?.into_cell();
            let order = compare_sort_values(&left, &right, text_order)?;
            let order = if order == Ordering::Equal {
                compare_sort_values(
                    &input.value(SlotId(1), a)?.into_cell(),
                    &input.value(SlotId(1), b)?.into_cell(),
                    year_order,
                )?
            } else {
                order
            };
            if order != Ordering::Greater {
                break;
            }
            indices.swap(j - 1, j);
            j -= 1;
        }
    }
    // The text arena can hold the old capacity alongside a doubled buffer.
    let bytes = count
        .checked_mul(2048)
        .and_then(|n| text_bytes.checked_mul(3).and_then(|t| n.checked_add(t)))
        .and_then(|n| n.checked_add(4096))
        .ok_or_else(|| Error::resource("sort output overflow"))?;
    let ticket = budget.reserve(bytes)?;
    let mut batch = DataBatch::new_empty(&schema(vec![Kind::Text, Kind::Uint32, amount]), None)?;
    for row in indices {
        check_cancel(cancel)?;
        for col in 0..3 {
            batch.push_projected_value(col, &input.value(SlotId(col as u16), row)?.into_cell())?;
        }
        batch.finish_projected_row();
    }
    let output = DataChunk::from_batch(batch, ticket)?;
    check_cancel(cancel)?;
    let flow = sink(output)?;
    if flow == Flow::Continue {
        check_cancel(cancel)?;
    }
    Ok(flow)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::batch::lease::Budget;
    use crate::execute::chunk;

    #[test]
    fn w4_p1c2_sort_ties_null_and_output_ownership() {
        let budget = Budget::new(100_000);
        let kind = Kind::Decimal(10, 2);
        let rows = [
            vec![
                Cell::Text("B".into()),
                Cell::Int(1994),
                Cell::Decimal("1.00".into()),
            ],
            vec![
                Cell::Text("A".into()),
                Cell::Int(1994),
                Cell::Decimal("2.00".into()),
            ],
            vec![
                Cell::Text("A".into()),
                Cell::Int(1994),
                Cell::Decimal("3.00".into()),
            ],
            vec![
                Cell::Text("A".into()),
                Cell::Null,
                Cell::Decimal("4.00".into()),
            ],
            vec![Cell::Null, Cell::Int(1995), Cell::Decimal("5.00".into())],
        ];
        let input = chunk(&rows, vec![Kind::Text, Kind::Uint32, kind.clone()], &budget);
        let cancel = AtomicBool::new(false);
        let mut result = None;
        assert_eq!(
            finish(input, kind, &cancel, |c| {
                result = Some(c);
                Ok(Flow::Stop)
            })
            .unwrap(),
            Flow::Stop
        );
        let output = result.unwrap();
        let amounts: Vec<_> = (0..5)
            .map(|i| output.value(SlotId(2), i).unwrap().into_cell())
            .collect();
        assert_eq!(
            amounts,
            ["5.00", "2.00", "3.00", "4.00", "1.00"].map(|s| Cell::Decimal(s.into()))
        );
        assert!(budget.used() > 0);
        drop(output);
        assert_eq!(budget.used(), 0);
    }

    #[test]
    fn w4_p1c2_sort_budget_cancel_and_sink_error_refund() {
        use std::sync::atomic::Ordering as AtomicOrdering;
        let budget = Budget::new(100_000);
        let kind = Kind::Decimal(10, 2);
        let rows = [vec![
            Cell::Text("A".into()),
            Cell::Int(1994),
            Cell::Decimal("2.00".into()),
        ]];
        let cancel = AtomicBool::new(false);
        let input = chunk(&rows, vec![Kind::Text, Kind::Uint32, kind.clone()], &budget);
        let hold = budget.reserve(budget.remaining() - 100).unwrap();
        assert!(
            finish(input, kind.clone(), &cancel, |_| panic!(
                "budget failure published"
            ))
            .is_err()
        );
        drop(hold);
        assert_eq!(budget.used(), 0);
        let input = chunk(&rows, vec![Kind::Text, Kind::Uint32, kind.clone()], &budget);
        cancel.store(true, AtomicOrdering::SeqCst);
        assert_eq!(
            finish(input, kind.clone(), &cancel, |_| panic!("cancel published"))
                .unwrap_err()
                .code,
            1317
        );
        assert_eq!(budget.used(), 0);
        cancel.store(false, AtomicOrdering::SeqCst);
        let input = chunk(&rows, vec![Kind::Text, Kind::Uint32, kind.clone()], &budget);
        let error = finish(input, kind, &cancel, |_output| {
            Err(Error::resource("sink failed"))
        })
        .unwrap_err();
        assert_eq!(error.message, "sink failed");
        assert_eq!(budget.used(), 0);
        let unbounded = [vec![
            Cell::Text("A".into()),
            Cell::Int(1994),
            Cell::Decimal(format!("0.{}", "0".repeat(200))),
        ]];
        let input = chunk(
            &unbounded,
            vec![Kind::Text, Kind::Uint32, Kind::Decimal(10, 2)],
            &budget,
        );
        assert_eq!(
            finish(input, Kind::Decimal(10, 2), &cancel, |_| panic!(
                "unbounded amount published"
            ))
            .unwrap_err()
            .code,
            1235
        );
        assert_eq!(budget.used(), 0);
    }

    #[test]
    fn w4_p1c2_sort_checks_cancellation_after_sink() {
        let budget = Budget::new(100_000);
        let kind = Kind::Decimal(10, 2);
        let cancel = AtomicBool::new(false);
        let rows = [vec![
            Cell::Text("A".into()),
            Cell::Int(1994),
            Cell::Decimal("2.00".into()),
        ]];
        let input = chunk(&rows, vec![Kind::Text, Kind::Uint32, kind.clone()], &budget);

        let error = finish(input, kind, &cancel, |_| {
            cancel.store(true, std::sync::atomic::Ordering::SeqCst);
            Ok(Flow::Continue)
        })
        .unwrap_err();
        assert_eq!(error.code, 1317);
        assert_eq!(budget.used(), 0);
    }

    #[test]
    fn w4_p1c2_sort_charges_text_arena_growth() {
        let cancel = AtomicBool::new(false);
        let kind = Kind::Decimal(10, 2);
        // The 65th text crosses the 4 MiB arena capacity and can require
        // both the old 4 MiB and new 8 MiB buffers during growth.
        let rows = vec![
            vec![
                Cell::Text("x".repeat(64 * 1024)),
                Cell::Int(1994),
                Cell::Decimal("2.00".into()),
            ];
            65
        ];
        let budget = Budget::new(18 * 1024 * 1024);
        let input = chunk(&rows, vec![Kind::Text, Kind::Uint32, kind.clone()], &budget);
        let error = finish(input, kind.clone(), &cancel, |_| Ok(Flow::Continue)).unwrap_err();
        assert_eq!(error.code, 1037);
        assert_eq!(budget.used(), 0);

        let budget = Budget::new(24 * 1024 * 1024);
        let input = chunk(&rows, vec![Kind::Text, Kind::Uint32, kind.clone()], &budget);
        assert_eq!(
            finish(input, kind, &cancel, |output| {
                assert_eq!(output.selected().len(), rows.len());
                Ok(Flow::Continue)
            })
            .unwrap(),
            Flow::Continue
        );
        assert_eq!(budget.used(), 0);
    }
}
