//! Ordered DECIMAL SUM over a physical selection.
use crate::batch::{
    BatchValue, TypedScalar,
    lease::{Budget, Reservation},
};
#[cfg(test)]
use crate::batch::{ChunkVector, SelectionVector};
use crate::types::{Cell, Error, Kind, Result, bad};

const MAX_DECIMAL128_COEF: i128 = 99_999_999_999_999_999_999_999_999_999_999_999_999_i128;

pub(super) struct DecimalSum {
    input_kind: Kind,
    value: Cell,
    fixed_acc: Option<i128>,
    fixed_scale: Option<usize>,
    prefix: Option<crate::decimal::DecimalPrefix>,
    partial: bool,
    scratch_checked: bool,
    // The reservation follows the output value when finish transfers ownership.
    reservation: Reservation,
    budget: Budget,
}

/// An ordered segment retains immutable references to the actual inputs used
/// to construct its prefix, so failure can be replayed without copying rows.
#[cfg(test)]
pub(super) struct DecimalPartial<'a> {
    state: DecimalSum,
    inputs: &'a [(&'a ChunkVector, &'a SelectionVector)],
}

#[cfg(test)]
impl<'a> DecimalPartial<'a> {
    pub(super) fn new(
        kind: Kind,
        budget: &Budget,
        inputs: &'a [(&'a ChunkVector, &'a SelectionVector)],
    ) -> Result<Self> {
        let mut state = DecimalSum::new_partial(kind, budget)?;
        for (values, selection) in inputs {
            if !values.belongs_to(budget) || !selection.belongs_to(budget) {
                return Err(bad("DECIMAL SUM input budget mismatch"));
            }
            state.push(values, selection)?;
        }
        Ok(Self { state, inputs })
    }
}

impl DecimalSum {
    pub(super) fn new(input_kind: Kind, budget: &Budget) -> Result<Self> {
        match input_kind {
            Kind::Decimal(p, s) if (1..=65).contains(&p) && s <= p => {}
            _ => return Err(bad("invalid DECIMAL SUM type")),
        }
        let fixed_scale = if let Kind::Decimal(p, scale) = input_kind
            && (1..=38).contains(&p)
            && matches!(
                crate::aggregate::core::decimal_sum_result(&input_kind),
                Kind::Decimal(38, out_scale) if out_scale == scale
            ) {
            Some(scale)
        } else {
            None
        };
        Ok(Self {
            input_kind,
            value: Cell::Null,
            fixed_acc: None,
            fixed_scale,
            prefix: None,
            partial: false,
            scratch_checked: false,
            reservation: budget.reserve(512)?,
            budget: budget.clone(),
        })
    }

    /// Only use for a segment whose input evaluation cannot fail independently;
    /// the coordinator must merge segments in input order.
    pub(super) fn new_partial(input_kind: Kind, budget: &Budget) -> Result<Self> {
        let mut result = Self::new(input_kind, budget)?;
        result.partial = true;
        result.fixed_scale = None;
        Ok(result)
    }

    fn flush_fixed(&mut self) {
        if let (Some(coef), Some(scale)) = (self.fixed_acc.take(), self.fixed_scale.take()) {
            self.value = crate::decimal::FixedDecimal {
                coefficient: coef,
                scale,
            }
            .into_cell();
        } else {
            self.fixed_scale = None;
        }
    }

    #[cfg(test)]
    pub(super) fn push(&mut self, values: &ChunkVector, sel: &SelectionVector) -> Result<()> {
        for index in 0..sel.len() {
            self.push_value(values.value(sel.get(index)? as usize)?)?;
        }
        Ok(())
    }

    /// An error terminates the aggregate; the caller must discard it.
    pub(super) fn push_value(&mut self, value: BatchValue<'_>) -> Result<()> {
        // Fast evaluation can wrap a SQL NULL as Cell::Null instead of BatchValue::Null.
        if value.is_null() || matches!(value, BatchValue::Cell(Cell::Null)) {
            return Ok(());
        }
        if self.scratch_checked
            && self.value == Cell::Null
            && let Some(target_scale) = self.fixed_scale
            && let BatchValue::Decimal(d) = value
            && d.scale == target_scale
            && let Some(next) = self.fixed_acc.unwrap_or(0).checked_add(d.coefficient)
            && next
                .checked_abs()
                .is_some_and(|abs| abs <= MAX_DECIMAL128_COEF)
        {
            self.fixed_acc = Some(next);
            return Ok(());
        }
        let text_len = |s: &str| -> Result<usize> {
            // Unbounded exponents can make the exact owner's temporary
            // allocation far larger than the text. Such inputs need a
            // separately budgeted path and are not admitted here.
            if s.len() > 128 || s.contains(['e', 'E']) {
                return Err(Error::unsupported("unbounded DECIMAL SUM input"));
            }
            Ok(s.len())
        };
        let input_len = match value {
            BatchValue::Decimal(v) => v
                .formatted_len()
                .filter(|n| *n <= 128)
                .map(|n| n.max(64))
                .ok_or_else(|| Error::unsupported("unbounded DECIMAL SUM input"))?,
            BatchValue::DecimalText(s) => text_len(s)?,
            BatchValue::Cell(Cell::Decimal(s)) => text_len(s)?,
            _ => return Err(bad("invalid DECIMAL aggregate input")),
        };
        let bytes = input_len
            .checked_mul(16)
            .and_then(|n| n.checked_add(8192))
            .ok_or_else(|| Error::resource("DECIMAL SUM scratch overflow"))?;
        if !self.scratch_checked {
            let _scratch = self.budget.reserve(bytes)?;
            self.scratch_checked = true;
        } else if self.budget.available() < bytes {
            return Err(Error::resource("execution memory budget exceeded"));
        }
        if let Some(target_scale) = self.fixed_scale
            && self.value == Cell::Null
        {
            let fixed = match value {
                BatchValue::Decimal(v) => Some(v),
                BatchValue::DecimalText(s) => crate::decimal::FixedDecimal::parse(s),
                BatchValue::Cell(Cell::Decimal(s)) => crate::decimal::FixedDecimal::parse(s),
                _ => None,
            };
            if let Some(d) = fixed
                && d.scale <= target_scale
                && let Some(factor) = u32::try_from(target_scale - d.scale)
                    .ok()
                    .and_then(|exp| 10i128.checked_pow(exp))
                && let Some(scaled) = d.coefficient.checked_mul(factor)
                && let Some(next) = self.fixed_acc.unwrap_or(0).checked_add(scaled)
                && next
                    .checked_abs()
                    .is_some_and(|abs| abs <= MAX_DECIMAL128_COEF)
            {
                self.fixed_acc = Some(next);
                return Ok(());
            }
            self.flush_fixed();
        }
        let input = value.into_cell();
        if self.partial {
            let Cell::Decimal(text) = input else {
                unreachable!()
            };
            let Kind::Decimal(_, scale) = self.input_kind else {
                unreachable!()
            };
            // Rounding an operand independently is not equivalent to rounding
            // the accumulated value when signs differ.
            if text
                .split_once('.')
                .is_some_and(|(_, fraction)| fraction.len() > scale)
            {
                return Err(Error::unsupported("partial input exceeds aggregate scale"));
            }
            if let Some(prefix) = &mut self.prefix {
                prefix.add(&text)?;
            } else {
                self.prefix = Some(crate::decimal::DecimalPrefix::new(&text, scale)?);
            }
        } else {
            self.value =
                crate::aggregate::core::numeric_add(&self.input_kind, &self.value, &input)?;
        }
        Ok(())
    }

    #[cfg(test)]
    pub(super) fn merge(&mut self, partial: DecimalPartial<'_>) -> Result<()> {
        self.merge_partial(partial.state, |replay| {
            for (values, selection) in partial.inputs {
                replay.push(values, selection)?;
            }
            Ok(())
        })
    }

    pub(super) fn merge_partial(
        &mut self,
        partial: Self,
        replay_inputs: impl FnOnce(&mut Self) -> Result<()>,
    ) -> Result<()> {
        if self.input_kind != partial.input_kind || !self.budget.same_as(&partial.budget) {
            return Err(bad("DECIMAL SUM type mismatch"));
        }
        if self.partial {
            return Err(Error::unsupported("cannot merge into an unguarded partial"));
        }
        self.flush_fixed();
        let Some(prefix) = &partial.prefix else {
            return Ok(());
        };
        let merged = {
            let _scratch = self.budget.reserve(16384)?;
            let (sum, min, max) = prefix.cells();
            let (Cell::Decimal(sum), Cell::Decimal(min), Cell::Decimal(max)) = (sum, min, max)
            else {
                unreachable!()
            };
            let Kind::Decimal(precision, scale) =
                crate::aggregate::core::decimal_sum_result(&self.input_kind)
            else {
                unreachable!()
            };
            let base = match &self.value {
                Cell::Null => "0",
                Cell::Decimal(v) => v,
                _ => unreachable!(),
            };
            crate::decimal::aggregate_merge(base, &sum, &min, &max, precision, scale)
        };
        // Release the prefix and its scratch reservation before replay, so the
        // scalar path has the same budget available as an ordinary push.
        drop(partial);
        match merged {
            Ok(value) => {
                self.value = value;
                Ok(())
            }
            Err(guard_error) => {
                // Replay only to recover the diagnostic. A failed merge leaves
                // the aggregate at the successfully merged prefix.
                let mut replay = Self::new(self.input_kind.clone(), &self.budget)?;
                replay.value = self.value.clone();
                replay_inputs(&mut replay)?;
                Err(guard_error)
            }
        }
    }

    pub(super) fn finish(mut self) -> Result<TypedScalar> {
        if self.partial {
            return Err(Error::unsupported("unguarded partial cannot be finished"));
        }
        self.flush_fixed();
        let kind = crate::aggregate::core::decimal_sum_result(&self.input_kind);
        Ok(TypedScalar::new(kind, self.value)?.with_reservation(self.reservation))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::execute::chunk;

    fn decimal(s: &str) -> Cell {
        Cell::Decimal(s.into())
    }
    fn run(rows: &[Cell], kind: Kind, indices: &[u32]) -> (Kind, Cell) {
        let budget = Budget::new(1_000_000);
        let data: Vec<_> = rows.iter().cloned().map(|v| vec![v]).collect();
        let c = chunk(&data, vec![kind.clone()], &budget);
        let selection = SelectionVector::from_indices(&budget, indices).unwrap();
        let mut sum = DecimalSum::new(kind, &budget).unwrap();
        sum.push(&c.columns()[0], &selection).unwrap();
        let result = sum.finish().unwrap();
        (result.kind().clone(), result.value().clone())
    }

    #[test]
    fn w4_p1b2_empty_null_sparse_repeat_and_scales() {
        let kind = Kind::Decimal(10, 2);
        assert_eq!(
            run(&[], kind.clone(), &[]),
            (Kind::Decimal(38, 2), Cell::Null)
        );
        assert_eq!(
            run(&[Cell::Null], kind.clone(), &[0]),
            (Kind::Decimal(38, 2), Cell::Null)
        );
        assert_eq!(
            run(
                &[decimal("1.20"), Cell::Null, decimal("2.35")],
                kind,
                &[2, 1, 0, 2]
            ),
            (Kind::Decimal(38, 2), decimal("5.90"))
        );
        let budget = Budget::new(100_000);
        let mut sum = DecimalSum::new(Kind::Decimal(10, 2), &budget).unwrap();
        for s in ["1.2", "2.345", "-0.05"] {
            let v = ChunkVector::Const(TypedScalar::new(Kind::Decimal(10, 2), decimal(s)).unwrap());
            sum.push(&v, &SelectionVector::Range { start: 0, len: 1 })
                .unwrap();
        }
        let expected = ["1.2", "2.345", "-0.05"].iter().fold(Cell::Null, |acc, s| {
            crate::aggregate::core::numeric_add(&Kind::Decimal(10, 2), &acc, &decimal(s)).unwrap()
        });
        assert_eq!(sum.finish().unwrap().value(), &expected);
    }

    #[test]
    fn w4_p1b2_wide_overflow_order_and_budget_release() {
        let wide = Kind::Decimal(65, 0);
        let a = "9".repeat(64);
        assert_eq!(
            run(&[decimal(&a), decimal("1")], wide.clone(), &[0, 1]),
            (wide, decimal(&format!("1{}", "0".repeat(64))))
        );
        let scaled = format!("{}.25", "9".repeat(45));
        let scalar = crate::aggregate::core::numeric_add(
            &Kind::Decimal(65, 2),
            &decimal(&scaled),
            &decimal("0.75"),
        )
        .unwrap();
        assert_eq!(
            run(
                &[decimal(&scaled), decimal("0.75")],
                Kind::Decimal(65, 2),
                &[0, 1]
            ),
            (Kind::Decimal(65, 2), scalar)
        );
        let budget = Budget::new(100_000);
        let mut sum = DecimalSum::new(Kind::Decimal(38, 0), &budget).unwrap();
        let max = "9".repeat(38);
        for s in [&max[..], "1"] {
            let v = ChunkVector::Const(TypedScalar::new(Kind::Decimal(38, 0), decimal(s)).unwrap());
            let result = sum.push(&v, &SelectionVector::Range { start: 0, len: 1 });
            if s == "1" {
                assert!(result.is_err());
            } else {
                result.unwrap();
            }
        }
        drop(sum);
        assert_eq!(budget.used(), 0);
        let tight = Budget::new(512);
        let mut sum = DecimalSum::new(Kind::Decimal(10, 0), &tight).unwrap();
        let v = ChunkVector::Const(TypedScalar::new(Kind::Decimal(10, 0), decimal("1")).unwrap());
        assert!(
            sum.push(&v, &SelectionVector::Range { start: 0, len: 1 })
                .is_err()
        );
        drop(sum);
        assert_eq!(tight.used(), 0);
    }

    #[test]
    fn w4_p1b2_merge_empty_partial() {
        let budget = Budget::new(100_000);
        let mut a = DecimalSum::new(Kind::Decimal(10, 0), &budget).unwrap();
        let empty = DecimalPartial::new(Kind::Decimal(10, 0), &budget, &[]).unwrap();
        a.merge(empty).unwrap();
        assert_eq!(a.finish().unwrap().value(), &Cell::Null);
        assert_eq!(budget.used(), 0);
    }

    #[test]
    fn w4_p1b2_wide_prefix_and_selection_order() {
        let budget = Budget::new(100_000);
        let max = "9".repeat(65);
        let rows = vec![vec![decimal(&max)], vec![decimal("1")], vec![decimal("-1")]];
        let chunk = crate::execute::chunk(&rows, vec![Kind::Decimal(65, 0)], &budget);
        let mut sum = DecimalSum::new(Kind::Decimal(65, 0), &budget).unwrap();
        let selected = SelectionVector::from_indices(&budget, &[0, 1, 2]).unwrap();
        let error = sum.push(&chunk.columns()[0], &selected).unwrap_err();
        let scalar_error = crate::aggregate::core::numeric_add(
            &Kind::Decimal(65, 0),
            &decimal(&max),
            &decimal("1"),
        )
        .unwrap_err();
        assert_eq!(
            (error.code, error.state),
            (scalar_error.code, scalar_error.state)
        );
        drop(sum);
        drop(selected);
        let selected = SelectionVector::from_indices(&budget, &[0, 2, 1]).unwrap();
        let mut sum = DecimalSum::new(Kind::Decimal(65, 0), &budget).unwrap();
        sum.push(&chunk.columns()[0], &selected).unwrap();
        let output = sum.finish().unwrap();
        assert_eq!(output.value(), &decimal(&max));
        assert_eq!(output.kind(), &Kind::Decimal(65, 0));
        drop(output);
        drop(selected);
        drop(chunk);
        let negative = format!("-{max}");
        let rows = vec![
            vec![decimal(&negative)],
            vec![decimal("-1")],
            vec![decimal("1")],
        ];
        let chunk = crate::execute::chunk(&rows, vec![Kind::Decimal(65, 0)], &budget);
        let mut sum = DecimalSum::new(Kind::Decimal(65, 0), &budget).unwrap();
        assert!(
            sum.push(
                &chunk.columns()[0],
                &SelectionVector::Range { start: 0, len: 3 }
            )
            .is_err()
        );
        drop(sum);
        drop(chunk);
        assert_eq!(budget.used(), 0);
    }
}

#[cfg(test)]
mod prefix_tests {
    use super::*;
    fn push(sum: &mut DecimalSum, s: &str) {
        let v = ChunkVector::Const(
            TypedScalar::new(Kind::Decimal(38, 0), Cell::Decimal(s.into())).unwrap(),
        );
        sum.push(&v, &SelectionVector::Range { start: 0, len: 1 })
            .unwrap();
    }
    #[test]
    fn w4_p1b2_ordered_prefix_merge_cancellation_and_guard() {
        let budget = Budget::new(100_000);
        let kind = Kind::Decimal(38, 0);
        let max = "9".repeat(38);
        let mut base = DecimalSum::new(kind.clone(), &budget).unwrap();
        push(&mut base, &format!("-{max}"));
        let values =
            ChunkVector::Const(TypedScalar::new(kind.clone(), Cell::Decimal(max.clone())).unwrap());
        let twice = SelectionVector::Range { start: 0, len: 2 };
        let inputs = [(&values, &twice)];
        let partial = DecimalPartial::new(kind.clone(), &budget, &inputs).unwrap();
        base.merge(partial).unwrap();
        assert_eq!(base.finish().unwrap().value(), &Cell::Decimal(max.clone()));
        let mut base = DecimalSum::new(kind.clone(), &budget).unwrap();
        push(&mut base, &max);
        let rows = vec![
            vec![Cell::Decimal("1".into())],
            vec![Cell::Decimal("-1".into())],
        ];
        let c = crate::execute::chunk(&rows, vec![kind.clone()], &budget);
        let selection = SelectionVector::Range { start: 0, len: 2 };
        let inputs = [(&c.columns()[0], &selection)];
        let partial = DecimalPartial::new(kind, &budget, &inputs).unwrap();
        assert!(base.merge(partial).is_err());

        let wide = Kind::Decimal(65, 0);
        let max = "9".repeat(65);
        let mut base = DecimalSum::new(wide.clone(), &budget).unwrap();
        let value = ChunkVector::Const(
            TypedScalar::new(wide.clone(), Cell::Decimal(format!("-{max}"))).unwrap(),
        );
        base.push(&value, &SelectionVector::Range { start: 0, len: 1 })
            .unwrap();
        let value =
            ChunkVector::Const(TypedScalar::new(wide.clone(), Cell::Decimal(max.clone())).unwrap());
        let selection = SelectionVector::Range { start: 0, len: 2 };
        let inputs = [(&value, &selection)];
        let partial = DecimalPartial::new(wide, &budget, &inputs).unwrap();
        base.merge(partial).unwrap();
        assert_eq!(base.finish().unwrap().value(), &Cell::Decimal(max));
    }
}

#[cfg(test)]
mod prefix_domain_tests {
    use super::*;
    #[test]
    fn w4_p1b2_partial_rejects_rounded_inputs() {
        let budget = Budget::new(100_000);
        let kind = Kind::Decimal(10, 2);
        let value = ChunkVector::Const(
            TypedScalar::new(kind.clone(), Cell::Decimal("-0.005".into())).unwrap(),
        );
        let mut partial = DecimalSum::new_partial(kind, &budget).unwrap();
        assert!(
            partial
                .push(&value, &SelectionVector::Range { start: 0, len: 1 })
                .is_err()
        );
    }
}

#[cfg(test)]
mod r1_regression_tests {
    use super::*;
    use crate::execute::chunk;

    #[test]
    fn w4_p1b2_r1_first_overflow_diagnostic() {
        let budget = Budget::new(1_000_000);
        let kind = Kind::Decimal(38, 0);
        let max = "9".repeat(38);
        let rows = ["99", "1", "2", "-3"].map(|v| vec![Cell::Decimal(v.into())]);
        let c = chunk(&rows, vec![kind.clone()], &budget);
        let sel = SelectionVector::from_indices(&budget, &[1, 2, 3]).unwrap();
        let mut base = DecimalSum::new(kind.clone(), &budget).unwrap();
        let initial =
            ChunkVector::Const(TypedScalar::new(kind.clone(), Cell::Decimal(max.clone())).unwrap());
        base.push(&initial, &SelectionVector::Range { start: 0, len: 1 })
            .unwrap();
        let inputs = [(&c.columns()[0], &sel)];
        let partial = DecimalPartial::new(kind.clone(), &budget, &inputs).unwrap();
        let expected = crate::aggregate::core::numeric_add(
            &kind,
            &Cell::Decimal(max),
            &Cell::Decimal("1".into()),
        )
        .unwrap_err();
        let actual = base.merge(partial).unwrap_err();
        assert_eq!(
            (actual.code, actual.state, actual.message),
            (expected.code, expected.state, expected.message)
        );
    }

    #[test]
    fn w4_p1b2_r1_sum_rejects_oversized_fixed() {
        let budget = Budget::new(100_000);
        let scalar = TypedScalar::new(
            Kind::Decimal(10, 2),
            Cell::Decimal(format!("0.{}", "0".repeat(100_000))),
        )
        .unwrap();
        assert!(
            matches!(BatchValue::from_cell(scalar.value()), BatchValue::Decimal(v) if v.scale == 100_000)
        );
        let vector = ChunkVector::Const(scalar);
        let mut sum = DecimalSum::new(Kind::Decimal(10, 2), &budget).unwrap();
        let error = sum
            .push(&vector, &SelectionVector::Range { start: 0, len: 1 })
            .unwrap_err();
        assert_eq!((error.code, error.state), (1235, "0A000"));
        drop(sum);
        assert_eq!(budget.used(), 0);

        // A legacy flat column can contain a FixedDecimal with an enormous
        // scale; it must take the same pre-format rejection path as a const.
        let row = vec![Cell::Decimal(format!("0.{}", "0".repeat(100_000)))];
        let c = chunk(&[row], vec![Kind::Decimal(10, 2)], &budget);
        assert!(
            matches!(c.columns()[0].value(0).unwrap(), BatchValue::Decimal(v) if v.scale == 100_000)
        );
        let before = budget.used();
        let mut sum = DecimalSum::new(Kind::Decimal(10, 2), &budget).unwrap();
        let error = sum
            .push(
                &c.columns()[0],
                &SelectionVector::Range { start: 0, len: 1 },
            )
            .unwrap_err();
        assert_eq!((error.code, error.state), (1235, "0A000"));
        drop(sum);
        assert_eq!(budget.used(), before);
        drop(c);
        assert_eq!(budget.used(), 0);
    }

    #[test]
    fn w4_p1b2_r1_replay_negative_sparse_repeated_and_refund() {
        for negative in [false, true] {
            let budget = Budget::new(1_000_000);
            let kind = Kind::Decimal(38, 0);
            let max = "9".repeat(38);
            let start = if negative { format!("-{max}") } else { max };
            let sign = if negative { "-" } else { "" };
            let rows = [
                "99".to_owned(),
                format!("{sign}1"),
                format!("{sign}2"),
                if negative {
                    "3".to_owned()
                } else {
                    "-3".to_owned()
                },
            ];
            let data: Vec<_> = rows
                .iter()
                .map(|s| vec![Cell::Decimal(s.clone())])
                .collect();
            let c = chunk(&data, vec![kind.clone()], &budget);
            let sel = SelectionVector::from_indices(&budget, &[1, 2, 1, 3]).unwrap();
            let mut base = DecimalSum::new(kind.clone(), &budget).unwrap();
            let initial = ChunkVector::Const(
                TypedScalar::new(kind.clone(), Cell::Decimal(start.clone())).unwrap(),
            );
            base.push(&initial, &SelectionVector::Range { start: 0, len: 1 })
                .unwrap();
            let inputs = [(&c.columns()[0], &sel)];
            let partial = DecimalPartial::new(kind.clone(), &budget, &inputs).unwrap();
            let expected = crate::aggregate::core::numeric_add(
                &kind,
                &Cell::Decimal(start),
                &Cell::Decimal(rows[1].clone()),
            )
            .unwrap_err();
            let hold = budget.reserve(budget.remaining() - 16384).unwrap();
            let actual = base.merge(partial).unwrap_err();
            assert_eq!(
                (actual.code, actual.state, actual.message),
                (expected.code, expected.state, expected.message)
            );
            drop(hold);
            drop(base);
            drop(sel);
            drop(c);
            assert_eq!(budget.used(), 0);
        }
    }

    #[test]
    fn w4_p1b2_r1_partial_rejects_foreign_budget_without_leak() {
        let budget = Budget::new(100_000);
        let foreign = Budget::new(100_000);
        let c = chunk(
            &[vec![Cell::Decimal("1".into())]],
            vec![Kind::Decimal(10, 0)],
            &foreign,
        );
        let sel = SelectionVector::Range { start: 0, len: 1 };
        let inputs = [(&c.columns()[0], &sel)];
        assert!(DecimalPartial::new(Kind::Decimal(10, 0), &budget, &inputs).is_err());
        assert_eq!(budget.used(), 0);
        drop(c);
        assert_eq!(foreign.used(), 0);
    }

    #[test]
    fn w4_p1b2_r1_replay_keeps_cross_batch_order() {
        let budget = Budget::new(100_000);
        let kind = Kind::Decimal(38, 0);
        let max = "9".repeat(38);
        let c = chunk(
            &[
                vec![Cell::Decimal("-1".into())],
                vec![Cell::Decimal("2".into())],
                vec![Cell::Decimal("-1".into())],
            ],
            vec![kind.clone()],
            &budget,
        );
        let first = SelectionVector::Range { start: 0, len: 1 };
        let second = SelectionVector::Range { start: 1, len: 2 };
        let inputs = [(&c.columns()[0], &first), (&c.columns()[0], &second)];
        let partial = DecimalPartial::new(kind.clone(), &budget, &inputs).unwrap();
        let mut sum = DecimalSum::new(kind.clone(), &budget).unwrap();
        let initial =
            ChunkVector::Const(TypedScalar::new(kind.clone(), Cell::Decimal(max.clone())).unwrap());
        sum.push(&initial, &SelectionVector::Range { start: 0, len: 1 })
            .unwrap();
        let before = Cell::Decimal(max);
        let previous =
            crate::aggregate::core::numeric_add(&kind, &before, &Cell::Decimal("-1".into()))
                .unwrap();
        let expected =
            crate::aggregate::core::numeric_add(&kind, &previous, &Cell::Decimal("2".into()))
                .unwrap_err();
        let actual = sum.merge(partial).unwrap_err();
        assert_eq!(
            (actual.code, actual.state, actual.message),
            (expected.code, expected.state, expected.message)
        );
        assert_eq!(sum.finish().unwrap().value(), &before);
    }
}
