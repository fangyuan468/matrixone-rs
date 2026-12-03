//! Typed correlation experiment. Q21 continues to use the SQL executor.
use std::sync::atomic::AtomicBool;

use super::expression::{BoundExpr, BoundPredicate, ExprScratch};
use crate::batch::{DataChunk, SlotId, lease::Budget};
use crate::types::{Error, Kind, Result, check_cancel};
use sqlparser::ast::BinaryOperator as Op;

// Each logical candidate contains both the candidate and current outer slots.
// Both probes must receive the original chunk, never the other's selection.
struct CorrelatedPredicate(BoundPredicate);

impl CorrelatedPredicate {
    fn exists(&self, candidates: &DataChunk, budget: &Budget, cancel: &AtomicBool) -> Result<bool> {
        let scratch = ExprScratch::new(budget);
        scratch.check(candidates)?;
        check_cancel(cancel)?;
        let bytes = self
            .0
            .depth(1)?
            .checked_mul(16384)
            .ok_or_else(|| Error::resource("predicate budget overflow"))?;
        let _reservation = budget.reserve(bytes)?;
        for i in 0..candidates.selected().len() {
            check_cancel(cancel)?;
            let physical = candidates.selected().get(i)? as usize;
            if self.0.row(candidates, physical)? == Some(true) {
                return Ok(true);
            }
        }
        check_cancel(cancel)?;
        Ok(false)
    }
}

pub(crate) fn probe(
    candidates: &DataChunk,
    budget: &Budget,
    cancel: &AtomicBool,
) -> Result<(bool, bool, bool)> {
    let slot = |n| BoundExpr::Slot {
        slot: SlotId(n),
        kind: if n == 2 || n == 3 {
            Kind::Date
        } else {
            Kind::Int
        },
    };
    let cmp = |a, op, b| BoundPredicate::Compare {
        left: Box::new(slot(a)),
        op,
        right: Box::new(slot(b)),
    };
    let and = |a, b| BoundPredicate::And(Box::new(a), Box::new(b));
    let other = || and(cmp(0, Op::Eq, 4), cmp(1, Op::NotEq, 5));
    let late = || cmp(2, Op::Gt, 3);
    let exists = CorrelatedPredicate(other()).exists(candidates, budget, cancel)?;
    let not_exists =
        !CorrelatedPredicate(and(other(), late())).exists(candidates, budget, cancel)?;
    // An independent NOT EXISTS must also start from the unfiltered candidates.
    let no_late =
        !CorrelatedPredicate(and(cmp(0, Op::Eq, 4), late())).exists(candidates, budget, cancel)?;
    Ok((exists, not_exists, no_late))
}

#[test]
fn w4_p1e_selection_budget_and_cancellation() {
    use crate::batch::SelectionVector;
    use crate::execute::chunk;
    use crate::types::Cell;
    use std::sync::atomic::Ordering;

    let budget = Budget::new(1_000_000);
    let mut candidates = chunk(
        &[
            vec![
                Cell::Int(1),
                Cell::Int(10),
                Cell::Date("2020-01-02".into()),
                Cell::Date("2020-01-01".into()),
                Cell::Int(1),
                Cell::Int(10),
            ],
            vec![
                Cell::Int(1),
                Cell::Int(20),
                Cell::Date("2020-01-01".into()),
                Cell::Date("2020-01-01".into()),
                Cell::Int(1),
                Cell::Int(10),
            ],
        ],
        vec![
            Kind::Int,
            Kind::Int,
            Kind::Date,
            Kind::Date,
            Kind::Int,
            Kind::Int,
        ],
        &budget,
    );
    let cancel = AtomicBool::new(false);
    assert_eq!(
        probe(&candidates, &budget, &cancel).unwrap(),
        (true, true, false)
    );
    candidates
        .select(SelectionVector::from_indices(&budget, &[1, 1]).unwrap())
        .unwrap();
    assert_eq!(
        probe(&candidates, &budget, &cancel).unwrap(),
        (true, true, true)
    );
    let used = budget.used();
    let held = budget.reserve(1_000_000 - used).unwrap();
    assert!(probe(&candidates, &budget, &cancel).is_err());
    assert_eq!(budget.used(), 1_000_000);
    drop(held);
    cancel.store(true, Ordering::Release);
    assert_eq!(probe(&candidates, &budget, &cancel).unwrap_err().code, 1317);
    assert_eq!(budget.used(), used);
    drop(candidates);
    assert_eq!(budget.used(), 0);
}
