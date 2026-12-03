//! Small, bounded Q9 grouping and complete-result ordering.
use super::{Flow, aggregate::DecimalSum, schema};
#[cfg(test)]
use crate::batch::SlotId;
use crate::batch::{
    BatchValue, DataBatch, DataChunk,
    lease::{Budget, Reservation},
};
use crate::sort::{SortDirection, compare_sort_values};
use crate::types::{Cell, Error, Kind, Result, bad, check_cancel};
use std::cmp::Ordering;
use std::sync::atomic::AtomicBool;

struct Group {
    text: Cell,
    year: Cell,
    sum: DecimalSum,
    _key: Reservation,
}

pub(super) struct GroupTable {
    groups: Vec<Group>,
    capacity: Reservation,
    budget: Budget,
    input_kind: Kind,
    failed: bool,
}

impl GroupTable {
    pub(super) fn new(budget: &Budget, input_kind: Kind) -> Result<Self> {
        if !matches!(input_kind, Kind::Decimal(p, s) if (1..=65).contains(&p) && s <= p) {
            return Err(bad("invalid DECIMAL SUM type"));
        }
        Ok(Self {
            groups: Vec::new(),
            capacity: budget.reserve(0)?,
            budget: budget.clone(),
            input_kind,
            failed: false,
        })
    }

    pub(super) fn output_kind(&self) -> Kind {
        crate::aggregate::decimal_sum_result(&self.input_kind)
    }

    #[cfg(test)]
    pub(super) fn push(&mut self, chunk: &DataChunk, cancel: &AtomicBool) -> Result<()> {
        if self.failed {
            return Err(bad("group table already failed"));
        }
        let result = self.push_inner(chunk, cancel);
        if result.is_err() {
            self.failed = true;
        }
        result
    }

    #[cfg(test)]
    fn push_inner(&mut self, chunk: &DataChunk, cancel: &AtomicBool) -> Result<()> {
        check_cancel(cancel)?;
        if !self.budget.same_as(chunk.budget()) {
            return Err(bad("group budget mismatch"));
        }
        for row in 0..chunk.selected().len() {
            check_cancel(cancel)?;
            self.push_values(
                chunk.value(SlotId(0), row)?,
                chunk.value(SlotId(1), row)?,
                chunk.value(SlotId(2), row)?,
                cancel,
            )?;
        }
        check_cancel(cancel)
    }

    pub(super) fn push_values(
        &mut self,
        text: BatchValue<'_>,
        year: BatchValue<'_>,
        amount: BatchValue<'_>,
        cancel: &AtomicBool,
    ) -> Result<()> {
        if self.failed {
            return Err(bad("group table already failed"));
        }
        let result = self.add(text, year, amount, cancel);
        self.failed = result.is_err();
        result
    }

    fn add(
        &mut self,
        text: BatchValue<'_>,
        year: BatchValue<'_>,
        amount: BatchValue<'_>,
        cancel: &AtomicBool,
    ) -> Result<()> {
        check_cancel(cancel)?;
        let text = match text {
            BatchValue::Null => None,
            BatchValue::Text(v) => Some(v),
            BatchValue::Cell(Cell::Text(v)) => Some(v.as_str()),
            _ => return Err(bad("invalid group text")),
        };
        let year = match year {
            BatchValue::Null => None,
            BatchValue::Int(v) => Some(v),
            BatchValue::Cell(Cell::Int(v)) => Some(*v),
            _ => return Err(bad("invalid group year")),
        };
        // ponytail: linear lookup is bounded by the P1 small-result budget;
        // replace with a charged hash table when larger groups are admitted.
        let position = self.groups.iter().position(|group| {
            let same_text = match (&group.text, text) {
                (Cell::Null, None) => true,
                (Cell::Text(a), Some(b)) => a == b,
                _ => false,
            };
            let same_year = match (&group.year, year) {
                (Cell::Null, None) => true,
                (Cell::Int(a), Some(b)) => *a == b,
                _ => false,
            };
            same_text && same_year
        });
        let index = if let Some(index) = position {
            index
        } else {
            if self.groups.len() == self.groups.capacity() {
                let next = self.groups.capacity().saturating_mul(2).max(4);
                let bytes = next
                    .checked_mul(std::mem::size_of::<Group>())
                    .ok_or_else(|| Error::resource("group capacity overflow"))?;
                if bytes > isize::MAX as usize {
                    return Err(Error::resource("group capacity overflow"));
                }
                // Both arrays coexist while moving the old groups.
                let ticket = self.budget.reserve(bytes)?;
                let mut replacement = Vec::with_capacity(next);
                replacement.append(&mut self.groups);
                self.groups = replacement;
                self.capacity = ticket;
            }
            let key = self.budget.reserve(text.map_or(0, str::len))?;
            let sum = DecimalSum::new(self.input_kind.clone(), &self.budget)?;
            self.groups.push(Group {
                text: text.map_or(Cell::Null, |v| Cell::Text(v.to_owned())),
                year: year.map_or(Cell::Null, Cell::Int),
                sum,
                _key: key,
            });
            self.groups.len() - 1
        };
        self.groups[index].sum.push_value(amount)
    }

    pub(super) fn finish(
        mut self,
        cancel: &AtomicBool,
        sink: impl FnOnce(DataChunk) -> Result<Flow>,
    ) -> Result<Flow> {
        if self.failed {
            return Err(bad("group table already failed"));
        }
        check_cancel(cancel)?;
        let text_order = SortDirection {
            ascending: true,
            nulls_first: true,
        };
        let year_order = SortDirection {
            ascending: false,
            nulls_first: false,
        };
        // Stable insertion sort leaves the original sequence as the final key.
        for i in 1..self.groups.len() {
            let mut j = i;
            while j > 0 {
                check_cancel(cancel)?;
                let a = &self.groups[j - 1];
                let b = &self.groups[j];
                let first = compare_sort_values(&a.text, &b.text, text_order)?;
                let order = if first == Ordering::Equal {
                    compare_sort_values(&a.year, &b.year, year_order)?
                } else {
                    first
                };
                if order != Ordering::Greater {
                    break;
                }
                self.groups.swap(j - 1, j);
                j -= 1;
            }
        }
        let count = self.groups.len();
        let key_bytes = self
            .groups
            .iter()
            .try_fold(0usize, |n, g| {
                n.checked_add(match &g.text {
                    Cell::Text(s) => s.len(),
                    _ => 0,
                })
            })
            .ok_or_else(|| Error::resource("output size overflow"))?;
        // The text arena can hold the old capacity alongside a doubled buffer.
        let bytes = count
            .checked_mul(2048)
            .and_then(|n| key_bytes.checked_mul(3).and_then(|k| n.checked_add(k)))
            .and_then(|n| n.checked_add(4096))
            .ok_or_else(|| Error::resource("output size overflow"))?;
        let ticket = self.budget.reserve(bytes)?;
        let sum_kind = self.output_kind();
        let mut batch =
            DataBatch::new_empty(&schema(vec![Kind::Text, Kind::Uint32, sum_kind]), None)?;
        for group in self.groups.drain(..) {
            check_cancel(cancel)?;
            let value = group.sum.finish()?;
            batch.push_projected_value(0, &group.text)?;
            batch.push_projected_value(1, &group.year)?;
            batch.push_projected_value(2, value.value())?;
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
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::execute::chunk;
    use std::sync::atomic::Ordering as AtomicOrdering;

    fn rows() -> Vec<Vec<Cell>> {
        let d = |v: &str| Cell::Decimal(v.into());
        vec![
            vec![Cell::Text("B".into()), Cell::Int(1994), d("1.20")],
            vec![Cell::Null, Cell::Int(1993), d("2.30")],
            vec![Cell::Text("B".into()), Cell::Int(1994), d("3.40")],
            vec![Cell::Text("A".into()), Cell::Null, Cell::Null],
            vec![Cell::Text("A".into()), Cell::Int(1995), d("-0.01")],
            vec![Cell::Text("A".into()), Cell::Int(1994), d("5.00")],
        ]
    }

    #[test]
    fn w4_p1c2_groups_exact_null_order_and_output_lease() {
        let budget = Budget::new(1_000_000);
        let c = chunk(
            &rows(),
            vec![Kind::Text, Kind::Uint32, Kind::Decimal(10, 2)],
            &budget,
        );
        let cancel = AtomicBool::new(false);
        let mut table = GroupTable::new(&budget, Kind::Decimal(10, 2)).unwrap();
        assert_eq!(table.output_kind(), Kind::Decimal(38, 2));
        table.push(&c, &cancel).unwrap();
        let mut output = None;
        assert_eq!(
            table
                .finish(&cancel, |c| {
                    output = Some(c);
                    Ok(Flow::Stop)
                })
                .unwrap(),
            Flow::Stop
        );
        let output = output.unwrap();
        let actual: Vec<_> = (0..output.selected().len())
            .map(|i| {
                (0..3)
                    .map(|j| output.value(SlotId(j), i).unwrap().into_cell())
                    .collect::<Vec<_>>()
            })
            .collect();
        assert_eq!(
            actual,
            vec![
                vec![Cell::Null, Cell::Int(1993), Cell::Decimal("2.30".into())],
                vec![
                    Cell::Text("A".into()),
                    Cell::Int(1995),
                    Cell::Decimal("-0.01".into())
                ],
                vec![
                    Cell::Text("A".into()),
                    Cell::Int(1994),
                    Cell::Decimal("5.00".into())
                ],
                vec![Cell::Text("A".into()), Cell::Null, Cell::Null],
                vec![
                    Cell::Text("B".into()),
                    Cell::Int(1994),
                    Cell::Decimal("4.60".into())
                ],
            ]
        );
        assert!(budget.used() > 0);
        drop(c);
        drop(output);
        assert_eq!(budget.used(), 0);
    }

    #[test]
    fn w4_p1c2_groups_errors_cancel_and_budget_do_not_publish() {
        let budget = Budget::new(100_000);
        let c = chunk(
            &rows(),
            vec![Kind::Text, Kind::Uint32, Kind::Decimal(10, 2)],
            &budget,
        );
        let cancel = AtomicBool::new(false);
        let before = budget.used();
        let mut table = GroupTable::new(&budget, Kind::Decimal(10, 2)).unwrap();
        let hold = budget.reserve(budget.remaining() - 100).unwrap();
        assert!(table.push(&c, &cancel).is_err());
        drop(hold);
        assert!(
            table
                .finish(&cancel, |_| panic!("failed group published"))
                .is_err()
        );
        assert_eq!(budget.used(), before);
        let mut table = GroupTable::new(&budget, Kind::Decimal(10, 2)).unwrap();
        table.push(&c, &cancel).unwrap();
        cancel.store(true, AtomicOrdering::SeqCst);
        assert_eq!(
            table
                .finish(&cancel, |_| panic!("cancelled group published"))
                .unwrap_err()
                .code,
            1317
        );
        assert_eq!(budget.used(), before);
        cancel.store(false, AtomicOrdering::SeqCst);
        let mut table = GroupTable::new(&budget, Kind::Decimal(10, 2)).unwrap();
        table.push(&c, &cancel).unwrap();
        let hold = budget.reserve(budget.remaining() - 100).unwrap();
        assert!(
            table
                .finish(&cancel, |_| panic!("output budget failure published"))
                .is_err()
        );
        drop(hold);
        assert_eq!(budget.used(), before);
        let mut table = GroupTable::new(&budget, Kind::Decimal(10, 2)).unwrap();
        table.push(&c, &cancel).unwrap();
        let error = table
            .finish(&cancel, |_output| Err(Error::resource("sink failed")))
            .unwrap_err();
        assert_eq!(error.message, "sink failed");
        assert_eq!(budget.used(), before);
        drop(c);
        assert_eq!(budget.used(), 0);
    }

    #[test]
    fn w4_p1c2_group_checks_cancellation_after_sink() {
        let budget = Budget::new(100_000);
        let kind = Kind::Decimal(10, 2);
        let cancel = AtomicBool::new(false);
        let input = chunk(
            &rows(),
            vec![Kind::Text, Kind::Uint32, kind.clone()],
            &budget,
        );
        let mut table = GroupTable::new(&budget, kind).unwrap();
        table.push(&input, &cancel).unwrap();
        drop(input);

        let error = table
            .finish(&cancel, |_| {
                cancel.store(true, AtomicOrdering::SeqCst);
                Ok(Flow::Continue)
            })
            .unwrap_err();
        assert_eq!(error.code, 1317);
        assert_eq!(budget.used(), 0);
    }
}
