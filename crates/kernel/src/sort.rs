//! Shared scalar ordering for query result rows and window partitions.
use crate::expr::compare;
use crate::types::*;
use sqlparser::ast::Expr;
use std::cmp::Ordering;

#[derive(Clone, Copy)]
pub(crate) struct SortDirection {
    pub ascending: bool,
    pub nulls_first: bool,
}

pub(crate) struct SortKey {
    pub expression: Expr,
    pub direction: SortDirection,
}

impl SortKey {
    pub(crate) fn new(
        expression: Expr,
        ascending: Option<bool>,
        nulls_first: Option<bool>,
    ) -> Self {
        let ascending = ascending.unwrap_or(true);
        Self {
            expression,
            direction: SortDirection {
                ascending,
                nulls_first: nulls_first.unwrap_or(ascending),
            },
        }
    }
}

pub(crate) fn compare_sort_values(
    a: &Cell,
    b: &Cell,
    direction: SortDirection,
) -> Result<Ordering> {
    match (a, b) {
        (Cell::Null, Cell::Null) => Ok(Ordering::Equal),
        (Cell::Null, _) => Ok(if direction.nulls_first {
            Ordering::Less
        } else {
            Ordering::Greater
        }),
        (_, Cell::Null) => Ok(if direction.nulls_first {
            Ordering::Greater
        } else {
            Ordering::Less
        }),
        _ => compare(a, b).map(|ordering| {
            if direction.ascending {
                ordering
            } else {
                ordering.reverse()
            }
        }),
    }
}
