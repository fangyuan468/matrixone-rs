//! Group-local order statistics. Partial medians cannot be merged.
use crate::{
    decimal::{FixedDecimal, fixed_aggregate_coefficient},
    types::*,
};
use std::cmp::Ordering;

pub(crate) fn result_kind(input: &Kind) -> Result<Kind> {
    match input {
        Kind::Decimal(39.., _) | Kind::Decimal(_, 38..) => Err(Error::unsupported(
            "MEDIAN requires a DECIMAL128 result with one extra fractional digit",
        )),
        Kind::Decimal(_, scale) => Ok(Kind::Decimal(38, scale + 1)),
        _ => Ok(Kind::Float),
    }
}

pub(crate) enum Median {
    Numeric(Vec<f64>),
    Decimal { scale: usize, values: Vec<i128> },
}

fn push<T>(values: &mut Vec<T>, value: T, bytes: &mut usize) -> Result<()> {
    if values.len() == values.capacity() {
        let extra = values.capacity().max(4);
        super::charge(bytes, extra * size_of::<T>())?;
        values
            .try_reserve_exact(extra)
            .map_err(|_| Error::resource("MEDIAN allocation failed"))?;
    }
    values.push(value);
    Ok(())
}

// The left partition is unordered, but its maximum is the lower middle.
fn middle<T: Copy>(values: &mut [T], cmp: fn(&T, &T) -> Ordering) -> Option<(T, Option<T>)> {
    if values.is_empty() {
        return None;
    }
    let even = values.len().is_multiple_of(2);
    let (left, upper, _) = values.select_nth_unstable_by(values.len() / 2, cmp);
    let lower = if even {
        left.iter().copied().max_by(cmp)
    } else {
        None
    };
    Some((*upper, lower))
}

fn overflow() -> Error {
    Error::new(1264, "22003", "MEDIAN result out of range")
}

impl Median {
    pub(crate) fn new(input: Option<&Kind>) -> Self {
        if let Some(Kind::Decimal(_, scale)) = input {
            Self::Decimal {
                scale: *scale,
                values: Vec::new(),
            }
        } else {
            Self::Numeric(Vec::new())
        }
    }

    pub(crate) fn add(&mut self, value: Cell, bytes: &mut usize) -> Result<()> {
        match self {
            Self::Numeric(values) => {
                // Conversion is monotone. MO converts the middle operands
                // independently to DOUBLE before the addition.
                let number = match value {
                    Cell::Int(n) => n as f64,
                    Cell::UInt(n) => n as f64,
                    Cell::Float(n) if n.is_finite() => n,
                    _ => return Err(bad("invalid numeric MEDIAN input")),
                };
                push(values, number, bytes)
            }
            Self::Decimal { scale, values } => {
                let Cell::Decimal(text) = value else {
                    return Err(bad("invalid decimal MEDIAN input"));
                };
                let coefficient =
                    fixed_aggregate_coefficient(&text, *scale).ok_or_else(overflow)?;
                push(values, coefficient, bytes)
            }
        }
    }

    pub(crate) fn finish(&mut self) -> Result<Cell> {
        match self {
            Self::Numeric(values) => {
                let Some((upper, lower)) = middle(values, f64::total_cmp) else {
                    return Ok(Cell::Null);
                };
                let result = lower.map_or(upper, |lower| (lower + upper) / 2.0);
                if !result.is_finite() {
                    return Err(overflow());
                }
                Ok(Cell::Float(result))
            }
            Self::Decimal { scale, values } => {
                let Some((upper, lower)) = middle(values, i128::cmp) else {
                    return Ok(Cell::Null);
                };
                // Match MO's checked Decimal128 addition and scale-up before halving.
                let coefficient = if let Some(lower) = lower {
                    lower
                        .checked_add(upper)
                        .and_then(|sum| sum.checked_mul(10))
                        .ok_or_else(overflow)?
                        / 2
                } else {
                    upper.checked_mul(10).ok_or_else(overflow)?
                };
                if coefficient.unsigned_abs() >= 10u128.pow(38) {
                    return Err(overflow());
                }
                Ok(FixedDecimal {
                    coefficient,
                    scale: *scale + 1,
                }
                .into_cell())
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn median_charges_before_allocating_and_preserves_previous_values() {
        let mut state = Median::new(Some(&Kind::Int));
        let mut bytes = MAX_RESULT - 4 * size_of::<f64>();
        for value in [8, -9, 3, 1] {
            state.add(Cell::Int(value), &mut bytes).unwrap();
        }
        assert_eq!(bytes, MAX_RESULT);
        assert_eq!(state.add(Cell::Int(0), &mut bytes).unwrap_err().code, 1037);
        assert_eq!(state.finish().unwrap(), Cell::Float(2.0));
    }
}
