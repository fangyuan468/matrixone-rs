//! Ordered DECIMAL SUM over a physical selection.
use crate::batch::{
    BatchValue, ChunkVector, SelectionVector, TypedScalar,
    lease::{Budget, Reservation},
};
use crate::types::{Cell, Error, Kind, Result, bad};

pub(super) struct DecimalSum {
    input_kind: Kind,
    value: Cell,
    prefix: Option<crate::decimal::DecimalPrefix>,
    partial: bool,
    // The reservation follows the output value when finish transfers ownership.
    reservation: Reservation,
    budget: Budget,
}

impl DecimalSum {
    pub(super) fn new(input_kind: Kind, budget: &Budget) -> Result<Self> {
        match input_kind {
            Kind::Decimal(p, s) if (1..=65).contains(&p) && s <= p => {}
            _ => return Err(bad("invalid DECIMAL SUM type")),
        }
        Ok(Self {
            input_kind,
            value: Cell::Null,
            prefix: None,
            partial: false,
            reservation: budget.reserve(512)?,
            budget: budget.clone(),
        })
    }

    /// Only use for a segment whose input evaluation cannot fail independently;
    /// the coordinator must merge segments in input order.
    pub(super) fn new_partial(input_kind: Kind, budget: &Budget) -> Result<Self> {
        let mut result = Self::new(input_kind, budget)?;
        result.partial = true;
        Ok(result)
    }

    /// An error terminates the aggregate; the caller must discard it.
    pub(super) fn push(&mut self, values: &ChunkVector, sel: &SelectionVector) -> Result<()> {
        for index in 0..sel.len() {
            let value = values.value(sel.get(index)? as usize)?;
            if value.is_null() {
                continue;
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
                BatchValue::Decimal(_) => 64,
                BatchValue::DecimalText(s) => text_len(s)?,
                BatchValue::Cell(Cell::Decimal(s)) => text_len(s)?,
                _ => return Err(bad("invalid DECIMAL aggregate input")),
            };
            // The scalar exact owner allocates transient coefficients and strings.
            // Reserve before materializing the one input and release after the call.
            let bytes = input_len
                .checked_mul(16)
                .and_then(|n| n.checked_add(8192))
                .ok_or_else(|| Error::resource("DECIMAL SUM scratch overflow"))?;
            let _scratch = self.budget.reserve(bytes)?;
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
                self.value = crate::aggregate::numeric_add(&self.input_kind, &self.value, &input)?;
            }
        }
        Ok(())
    }

    pub(super) fn merge(&mut self, partial: Self) -> Result<()> {
        if self.input_kind != partial.input_kind || !self.budget.same_as(&partial.budget) {
            return Err(bad("DECIMAL SUM type mismatch"));
        }
        if self.partial {
            return Err(Error::unsupported("cannot merge into an unguarded partial"));
        }
        if !partial.partial && matches!(partial.value, Cell::Null) {
            return Ok(());
        }
        if !partial.partial {
            return Err(Error::unsupported("partial has no ordered prefix proof"));
        }
        let Some(prefix) = partial.prefix else {
            return Ok(());
        };
        let _scratch = self.budget.reserve(16384)?;
        let (sum, min, max) = prefix.cells();
        let (Cell::Decimal(sum), Cell::Decimal(min), Cell::Decimal(max)) = (sum, min, max) else {
            unreachable!()
        };
        let Kind::Decimal(precision, scale) =
            crate::aggregate::decimal_sum_result(&self.input_kind)
        else {
            unreachable!()
        };
        let base = match &self.value {
            Cell::Null => "0",
            Cell::Decimal(v) => v,
            _ => unreachable!(),
        };
        self.value = crate::decimal::aggregate_merge(base, &sum, &min, &max, precision, scale)?;
        Ok(())
    }

    pub(super) fn finish(self) -> Result<TypedScalar> {
        if self.partial {
            return Err(Error::unsupported("unguarded partial cannot be finished"));
        }
        let kind = crate::aggregate::decimal_sum_result(&self.input_kind);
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
            crate::aggregate::numeric_add(&Kind::Decimal(10, 2), &acc, &decimal(s)).unwrap()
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
        let scalar = crate::aggregate::numeric_add(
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
    fn w4_p1b2_merge_refuses_unproven_partials() {
        let budget = Budget::new(100_000);
        let mut a = DecimalSum::new(Kind::Decimal(10, 0), &budget).unwrap();
        let mut b = DecimalSum::new(Kind::Decimal(10, 0), &budget).unwrap();
        let v = ChunkVector::Const(TypedScalar::new(Kind::Decimal(10, 0), decimal("1")).unwrap());
        b.push(&v, &SelectionVector::Range { start: 0, len: 1 })
            .unwrap();
        assert!(a.merge(b).is_err());
        a.merge(DecimalSum::new(Kind::Decimal(10, 0), &budget).unwrap())
            .unwrap();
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
        let scalar_error =
            crate::aggregate::numeric_add(&Kind::Decimal(65, 0), &decimal(&max), &decimal("1"))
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
        let mut partial = DecimalSum::new_partial(kind.clone(), &budget).unwrap();
        push(&mut partial, &max);
        push(&mut partial, &max);
        base.merge(partial).unwrap();
        assert_eq!(base.finish().unwrap().value(), &Cell::Decimal(max.clone()));
        let mut base = DecimalSum::new(kind.clone(), &budget).unwrap();
        push(&mut base, &max);
        let mut partial = DecimalSum::new_partial(kind, &budget).unwrap();
        push(&mut partial, "1");
        push(&mut partial, "-1");
        assert!(base.merge(partial).is_err());

        let wide = Kind::Decimal(65, 0);
        let max = "9".repeat(65);
        let mut base = DecimalSum::new(wide.clone(), &budget).unwrap();
        let mut partial = DecimalSum::new_partial(wide.clone(), &budget).unwrap();
        let value = ChunkVector::Const(
            TypedScalar::new(wide.clone(), Cell::Decimal(format!("-{max}"))).unwrap(),
        );
        base.push(&value, &SelectionVector::Range { start: 0, len: 1 })
            .unwrap();
        for text in [&max, &max] {
            let value = ChunkVector::Const(
                TypedScalar::new(wide.clone(), Cell::Decimal(text.clone())).unwrap(),
            );
            partial
                .push(&value, &SelectionVector::Range { start: 0, len: 1 })
                .unwrap();
        }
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
