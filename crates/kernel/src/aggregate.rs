//! Aggregate names, result types, and scalar accumulator rules.
#[cfg(test)]
mod batch_tests;
pub(crate) mod bitwise;
pub(crate) mod core;
pub(crate) mod external;
pub(crate) mod median;
pub(crate) mod statistics;
pub(crate) use core::*;

use sqlparser::ast::*;
use std::ops::ControlFlow;

pub(crate) fn parallel_has_variable(expr: &Expr) -> bool {
    struct Variables;
    impl Visitor for Variables {
        type Break = ();
        fn pre_visit_expr(&mut self, expr: &Expr) -> ControlFlow<()> {
            if matches!(expr, Expr::Identifier(name) if name.quote_style.is_none() && name.value.starts_with('@'))
            {
                return ControlFlow::Break(());
            }
            ControlFlow::Continue(())
        }
    }
    expr.visit(&mut Variables).is_break()
}

#[cfg(test)]
thread_local! {
    pub(crate) static FIXED_DECIMAL_BATCH_TRACE: std::cell::Cell<(usize, usize)> = const { std::cell::Cell::new((0, 0)) };
}
