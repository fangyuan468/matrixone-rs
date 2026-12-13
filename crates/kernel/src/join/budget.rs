//! A statement-shared, scoped reservation. Exhaustion is distinct from SQL errors.
use crate::context::SpillBudget;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct OptimizationBudgetExhausted;

pub(crate) struct Reservation {
    budget: SpillBudget,
    limit: usize,
    bytes: usize,
}

impl Reservation {
    pub(crate) fn new(budget: SpillBudget, limit: usize) -> Self {
        Self {
            budget,
            limit,
            bytes: 0,
        }
    }

    pub(crate) fn reserve(
        &mut self,
        bytes: usize,
    ) -> std::result::Result<(), OptimizationBudgetExhausted> {
        let next = self
            .budget
            .get()
            .checked_add(bytes)
            .ok_or(OptimizationBudgetExhausted)?;
        let own = self
            .bytes
            .checked_add(bytes)
            .ok_or(OptimizationBudgetExhausted)?;
        if next > self.limit {
            return Err(OptimizationBudgetExhausted);
        }
        self.budget.set(next);
        self.bytes = own;
        Ok(())
    }

    #[cfg(test)]
    pub(crate) fn bytes(&self) -> usize {
        self.bytes
    }
}

impl Drop for Reservation {
    fn drop(&mut self) {
        self.budget
            .set(self.budget.get().saturating_sub(self.bytes));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{cell::Cell, rc::Rc};

    #[test]
    fn shared_reservations_release_only_owned_charges() {
        let budget = Rc::new(Cell::new(3));
        {
            let mut first = Reservation::new(budget.clone(), 10);
            let mut second = Reservation::new(budget.clone(), 10);
            first.reserve(4).unwrap();
            assert_eq!(second.reserve(4), Err(OptimizationBudgetExhausted));
            second.reserve(3).unwrap();
            assert_eq!(budget.get(), 10);
            drop(first);
            assert_eq!(budget.get(), 6);
        }
        assert_eq!(budget.get(), 3);
    }
}
