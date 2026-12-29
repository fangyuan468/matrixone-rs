//! Shared subquery binding, key domains and per-query candidate limits.
use crate::types::{Cell, Error, Kind, Result, bad};
use sqlparser::ast::BinaryOperator;
#[cfg(test)]
use std::cell::Cell as Counter;
use std::sync::atomic::Ordering;

const MAX_DEPENDENT_CANDIDATE_ROWS: usize = 16_000_000;

#[derive(Clone)]
pub(super) enum SubqueryMode {
    Scalar,
    Exists {
        negated: bool,
    },
    Compare {
        op: BinaryOperator,
        all: bool,
        negated: bool,
    },
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct PartitionSlice {
    pub(super) limit: Option<usize>,
    pub(super) offset: usize,
}

#[derive(Clone)]
pub(super) struct SubqueryBinding {
    pub(super) mode: SubqueryMode,
    pub(super) check_scalar_before_case: bool,
    pub(super) keys: Vec<Kind>,
    pub(super) values: Vec<Kind>,
    pub(super) literal_nulls: Vec<bool>,
    pub(super) in_predicate: bool,
    pub(super) batch_filter: bool,
    pub(super) partition_slice: Option<PartitionSlice>,
}

impl SubqueryBinding {
    pub(super) fn same_build(&self, other: &Self) -> bool {
        std::mem::discriminant(&self.mode) == std::mem::discriminant(&other.mode)
            && self.values == other.values
            && self.partition_slice == other.partition_slice
    }

    pub(super) fn kind(&self) -> &Kind {
        match self.mode {
            SubqueryMode::Scalar => &self.values[0],
            _ => &Kind::Bool,
        }
    }
}

pub(super) fn same_hash_domain(a: &Kind, b: &Kind) -> bool {
    a == b
        || (a.is_integer() && b.is_integer())
        || (a.is_text() && b.is_text())
        || (a.is_binary() && b.is_binary())
        || matches!(
            (a, b),
            (Kind::Float | Kind::Float32, Kind::Float | Kind::Float32)
        )
        || matches!((a, b), (Kind::Decimal(..), Kind::Decimal(..)))
}

pub(super) struct PrefixProbe {
    pub(super) scan_id: usize,
    pub(super) fields: Vec<(usize, crate::types::Field)>,
}

#[derive(PartialEq, Eq)]
pub(super) struct RangeKey {
    pub(super) inner: usize,
    pub(super) outer: usize,
    pub(super) op: BinaryOperator,
    pub(super) scale: usize,
}

impl RangeKey {
    pub(super) fn scale_for(left: &Kind, right: &Kind) -> Option<usize> {
        fn digits(kind: &Kind) -> Option<(usize, usize)> {
            match kind {
                Kind::Decimal(p, s) => Some((p.checked_sub(*s)?, *s)),
                Kind::Uint64 => Some((20, 0)),
                kind if kind.is_integer() => Some((19, 0)),
                _ => None,
            }
        }
        let (left_whole, left_scale) = digits(left)?;
        let (right_whole, right_scale) = digits(right)?;
        let scale = left_scale.max(right_scale);
        (left_whole.max(right_whole).checked_add(scale)? <= 38).then_some(scale)
    }

    pub(super) fn order(&self, cell: &Cell) -> Result<Option<i128>> {
        if *cell == Cell::Null {
            return Ok(None);
        }
        let exact = crate::decimal::FixedDecimal::from_cell(cell)
            .and_then(|d| {
                let shift = self.scale.checked_sub(d.scale)?;
                let factor = 10i128.checked_pow(u32::try_from(shift).ok()?)?;
                d.coefficient.checked_mul(factor)
            })
            .ok_or_else(|| bad("invalid numeric value in candidate range"))?;
        Ok(Some(exact))
    }
}

pub(super) fn candidate_row_limit() -> usize {
    let limit = MAX_DEPENDENT_CANDIDATE_ROWS;
    #[cfg(test)]
    let limit = TEST_CANDIDATE_LIMIT.get().unwrap_or(limit);
    limit
}

pub(super) fn charge_candidate_rows(
    counter: &std::sync::atomic::AtomicUsize,
    limit: usize,
    rows: usize,
) -> Result<()> {
    counter
        .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |previous| {
            previous.checked_add(rows).filter(|&count| count <= limit)
        })
        .map_err(|_| Error::resource("dependent subqueries exceed candidate budget"))?;
    #[cfg(test)]
    TEST_CANDIDATE_ROWS.set(TEST_CANDIDATE_ROWS.get() + rows);
    Ok(())
}

#[cfg(test)]
thread_local! {
    pub(super) static TEST_GROUP_ROWS: Counter<usize> = const { Counter::new(0) };
    pub(super) static TEST_EXISTS_KEYS: Counter<usize> = const { Counter::new(0) };
    pub(super) static TEST_EXISTS_PROBES: Counter<usize> = const { Counter::new(0) };
    pub(super) static TEST_CANCEL_EXISTS: Counter<bool> = const { Counter::new(false) };
    pub(super) static TEST_STARTS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    pub(super) static TEST_BUILD_ROWS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    pub(super) static TEST_PREFIX_ROWS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    pub(super) static TEST_CANDIDATE_LIMIT: Counter<Option<usize>> = const { Counter::new(None) };
    pub(super) static TEST_CANDIDATE_ROWS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    pub(super) static TEST_PARTITIONS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    pub(super) static TEST_COMPARISONS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}
