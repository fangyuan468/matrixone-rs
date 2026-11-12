//! Bounded exact decimal conversion for stored columns.
use crate::types::*;
use bigdecimal::{BigDecimal, RoundingMode};
use sqlparser::ast::{Expr, UnaryOperator, Value};
use std::cmp::Ordering;
use std::str::FromStr;

// Bound both the coefficient and the exponent before BigDecimal can rescale.
// SQL requests already have a 64 KiB limit; this tighter bound limits per-cell work.
const MAX_INPUT: usize = 1024;
const MAX_EXPONENT: i32 = 1024;

fn parse(value: &str) -> Result<Option<BigDecimal>> {
    if value.len() > MAX_INPUT {
        return Err(Error::resource("DECIMAL input exceeds 1024 bytes"));
    }
    if let Some((_, exponent)) = value.split_once(['e', 'E']) {
        let Ok(exponent) = exponent.parse::<i32>() else {
            return Ok(None);
        };
        if exponent.unsigned_abs() > MAX_EXPONENT as u32 {
            return Err(Error::resource("DECIMAL exponent exceeds 1024"));
        }
    }
    Ok(BigDecimal::from_str(value).ok())
}

// Only a literal and its unary signs are intercepted; other expressions keep
// normal evaluation and floating intermediates are rejected on assignment.
pub(crate) fn literal(expr: &Expr) -> Option<String> {
    match expr {
        Expr::Value(Value::Number(value, _)) => Some(value.clone()),
        Expr::Nested(inner)
        | Expr::UnaryOp {
            op: UnaryOperator::Plus,
            expr: inner,
        } => literal(inner),
        Expr::UnaryOp {
            op: UnaryOperator::Minus,
            expr: inner,
        } => literal(inner).map(|value| {
            value
                .strip_prefix('-')
                .map(str::to_owned)
                .unwrap_or_else(|| format!("-{value}"))
        }),
        _ => None,
    }
}

pub(crate) fn comparison_literal(expr: &Expr) -> Result<Option<String>> {
    let Some(value) = literal(expr) else {
        return Ok(None);
    };
    if value.contains(['e', 'E']) {
        return Err(Error::unsupported(
            "DECIMAL comparison with scientific numeric literals is not implemented",
        ));
    }
    if value
        .chars()
        .take_while(|c| !matches!(c, 'e' | 'E'))
        .filter(char::is_ascii_digit)
        .count()
        > 38
    {
        return Err(Error::unsupported(
            "DECIMAL comparison with numeric literals over 38 digits is not implemented",
        ));
    }
    Ok(Some(value))
}

pub(crate) fn coerce(value: Cell, precision: usize, scale: usize) -> Result<Cell> {
    let value = match value {
        Cell::Int(value) => value.to_string(),
        Cell::UInt(value) => value.to_string(),
        Cell::Text(value) | Cell::Decimal(value) => value,
        Cell::Float(_) => {
            return Err(Error::unsupported(
                "DECIMAL assignment from floating expression is not implemented",
            ));
        }
        _ => {
            return Err(Error::unsupported(
                "DECIMAL assignment type is not implemented",
            ));
        }
    };
    let out_of_range = || {
        let bits = if precision <= 18 {
            64
        } else if precision <= 38 {
            128
        } else {
            256
        };
        Error::new(
            20301,
            "HY000",
            format!(
                "invalid input: {value} beyond the range, can't be converted to Decimal{bits}({precision},{scale})."
            ),
        )
    };
    let Some(number) = parse(&value)? else {
        return Err(out_of_range());
    };
    let rounded = number.with_scale_round(scale as i64, RoundingMode::HalfUp);
    let (coefficient, _) = rounded.as_bigint_and_exponent();
    if coefficient.to_str_radix(10).trim_start_matches('-').len() > precision {
        return Err(out_of_range());
    }
    Ok(Cell::Decimal(format!("{rounded:.scale$}")))
}

pub(crate) fn compare(a: &Cell, b: &Cell) -> Result<Ordering> {
    fn number(value: &Cell) -> Result<BigDecimal> {
        match value {
            Cell::Int(value) => Ok(BigDecimal::from(*value)),
            Cell::UInt(value) => Ok(BigDecimal::from(*value)),
            Cell::Decimal(value) => parse(value)?.ok_or_else(|| bad("invalid DECIMAL value")),
            _ => Err(Error::unsupported(
                "mixed DECIMAL comparison is not implemented",
            )),
        }
    }
    Ok(number(a)?.cmp(&number(b)?))
}

// Aggregate state always has the input scale and a bounded 38/65 digit width.
pub(crate) fn aggregate_add(
    left: &str,
    right: &str,
    precision: usize,
    scale: usize,
) -> Result<Cell> {
    let left = parse(left)?.ok_or_else(|| bad("invalid DECIMAL aggregate state"))?;
    let right = parse(right)?.ok_or_else(|| bad("invalid DECIMAL aggregate input"))?;
    coerce(Cell::Decimal((left + right).to_string()), precision, scale)
}

pub(crate) fn aggregate_avg(
    value: &str,
    count: i64,
    precision: usize,
    scale: usize,
) -> Result<Cell> {
    use bigdecimal::num_bigint::{BigInt, Sign};

    let number = parse(value)?.ok_or_else(|| bad("invalid DECIMAL aggregate state"))?;
    let (coefficient, input_scale) = number.as_bigint_and_exponent();
    let shift = i64::try_from(scale).unwrap() - input_scale;
    if shift < 0 || count <= 0 {
        return Err(bad("invalid DECIMAL aggregate scale or count"));
    }
    let numerator = coefficient * BigInt::from(10u8).pow(shift as u32);
    let divisor = BigInt::from(count);
    let mut quotient = &numerator / &divisor;
    let remainder = &numerator % &divisor;
    let magnitude = match remainder.sign() {
        Sign::Minus => -&remainder,
        _ => remainder.clone(),
    };
    if magnitude * 2 >= divisor {
        match remainder.sign() {
            Sign::Minus => quotient -= 1,
            Sign::Plus => quotient += 1,
            Sign::NoSign => {}
        }
    }
    coerce(
        Cell::Decimal(BigDecimal::new(quotient, scale as i64).to_string()),
        precision,
        scale,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_bounds_and_resource_limits() {
        for (input, p, s, expected) in [
            ("1.235", 10, 2, "1.24"),
            ("-1.235", 10, 2, "-1.24"),
            ("-0.004", 10, 2, "0.00"),
            (
                "12345678901234567890123456789012345.123456789012345678901234567890",
                65,
                30,
                "12345678901234567890123456789012345.123456789012345678901234567890",
            ),
        ] {
            assert_eq!(
                coerce(Cell::Text(input.into()), p, s).unwrap(),
                Cell::Decimal(expected.into())
            );
        }
        assert_eq!(
            coerce(Cell::Text("99999999.995".into()), 10, 2)
                .unwrap_err()
                .code,
            20301
        );
        assert_eq!(
            coerce(Cell::Text("1e1025".into()), 10, 2).unwrap_err().code,
            1037
        );
        assert_eq!(
            coerce(Cell::Text("1".repeat(1025)), 10, 2)
                .unwrap_err()
                .code,
            1037
        );
        assert_eq!(
            compare(&Cell::Decimal("1.00".into()), &Cell::Int(1)).unwrap(),
            Ordering::Equal
        );
    }

    #[test]
    fn aggregate_avg_rounds_exact_half_away_from_zero() {
        for (value, expected) in [("0.01", "0.00000001"), ("-0.01", "-0.00000001")] {
            assert_eq!(
                aggregate_avg(value, 2_000_000, 38, 8).unwrap(),
                Cell::Decimal(expected.into())
            );
        }
        assert_eq!(
            aggregate_avg("1.00", 3, 38, 8).unwrap(),
            Cell::Decimal("0.33333333".into())
        );
    }
}
