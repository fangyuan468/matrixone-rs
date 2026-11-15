//! Bounded exact decimal conversion for columns and explicit casts.
use crate::types::*;
use bigdecimal::{BigDecimal, RoundingMode};
use sqlparser::ast::{BinaryOperator, DataType, ExactNumberInfo, Expr, UnaryOperator, Value};
use std::cmp::Ordering;
use std::str::FromStr;

// Bound both the coefficient and the exponent before BigDecimal can rescale.
// SQL requests already have a 64 KiB limit; this tighter bound limits per-cell work.
const MAX_INPUT: usize = 1024;
const MAX_EXPONENT: i32 = 1024;

pub(crate) fn target(data_type: &DataType) -> Result<Option<Kind>> {
    let (DataType::Decimal(info) | DataType::Numeric(info) | DataType::Dec(info)) = data_type
    else {
        return Ok(None);
    };
    let (precision, scale) = match info {
        ExactNumberInfo::None => (38, 0),
        ExactNumberInfo::Precision(p) => (*p, 0),
        ExactNumberInfo::PrecisionAndScale(p, s) => (*p, *s),
    };
    if !(1..=65).contains(&precision) || scale > precision {
        return Err(bad(
            "DECIMAL precision must be 1..65 and scale must not exceed precision",
        ));
    }
    Ok(Some(Kind::Decimal(precision as usize, scale as usize)))
}

pub(crate) fn validate_cast(input: &Kind, literal: bool, target: Kind) -> Result<Kind> {
    if literal
        || input.is_integer()
        || input.is_text()
        || matches!(input, Kind::Bool | Kind::Decimal(..))
    {
        Ok(target)
    } else {
        Err(Error::unsupported(
            "DECIMAL CAST from this type is not implemented",
        ))
    }
}

pub(crate) fn cast(value: Cell, target: &Kind) -> Result<Cell> {
    let Kind::Decimal(precision, scale) = target else {
        unreachable!();
    };
    if value == Cell::Null {
        return Ok(Cell::Null);
    }
    coerce(value, *precision, *scale)
}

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

pub(crate) fn unix_time_parts(value: &str) -> Result<Option<(i64, u32)>> {
    let Some(number) = parse(value)? else {
        return Ok(None);
    };
    if number < 0 || number > 32_536_771_199i64 {
        return Ok(None);
    }
    let whole = number.with_scale(0);
    let seconds = whole
        .to_string()
        .parse()
        .map_err(|_| bad("invalid UNIX seconds"))?;
    let micros = ((number - whole) * BigDecimal::from(1_000_000))
        .with_scale(0)
        .to_string()
        .parse()
        .map_err(|_| bad("invalid UNIX microseconds"))?;
    Ok(Some((seconds, micros)))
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

// Arithmetic operands recover the exact SQL decimal literal before the general
// scalar literal evaluator can classify it as DOUBLE or reject a wide integer.
pub(crate) fn arithmetic_literal(expr: &Expr) -> Result<Option<Kind>> {
    let Some(value) = literal(expr) else {
        return Ok(None);
    };
    if value.contains(['e', 'E'])
        || (!value.contains('.') && (value.parse::<i64>().is_ok() || value.parse::<u64>().is_ok()))
    {
        return Ok(None);
    }
    let number = parse(&value)?.ok_or_else(|| bad("invalid DECIMAL literal"))?;
    let (_, scale) = number.as_bigint_and_exponent();
    if !(0..=38).contains(&scale) {
        return Err(Error::unsupported(
            "arithmetic DECIMAL literal scale over 38 is not implemented",
        ));
    }
    let precision = if value.len() < 18 && scale < 18 {
        18
    } else {
        38
    };
    check_coefficient(&number, precision)?;
    Ok(Some(Kind::Decimal(precision, scale as usize)))
}

// Return None for the existing integer/float/vector owners. Mixed decimal/float
// and decimal/string coercions need their own fixed-MO conversion rules.
pub(crate) fn arithmetic_kind(
    op: &BinaryOperator,
    left: &Expr,
    l: &Kind,
    right: &Expr,
    r: &Kind,
) -> Result<Option<Kind>> {
    if !matches!(
        op,
        BinaryOperator::Plus | BinaryOperator::Minus | BinaryOperator::Multiply
    ) {
        return Ok(None);
    }
    // Vector/scalar operations use their existing floating conversion owner.
    if matches!(l, Kind::Vector(_) | Kind::Vector64(_))
        || matches!(r, Kind::Vector(_) | Kind::Vector64(_))
    {
        return Ok(None);
    }
    let typed_decimal = matches!(l, Kind::Decimal(..)) || matches!(r, Kind::Decimal(..));
    let l = arithmetic_literal(left)?.unwrap_or_else(|| l.clone());
    let r = arithmetic_literal(right)?.unwrap_or_else(|| r.clone());
    if !matches!(l, Kind::Decimal(..)) && !matches!(r, Kind::Decimal(..)) {
        return Ok(None);
    }
    // A true floating operand and a decimal literal already used DOUBLE in the
    // existing evaluator. Explicit DECIMAL mixed with floating values stays out.
    if !typed_decimal
        && (matches!(l, Kind::Float | Kind::Float32) || matches!(r, Kind::Float | Kind::Float32))
    {
        return Ok(None);
    }
    fn null(expr: &Expr) -> bool {
        match expr {
            Expr::Value(Value::Null) => true,
            Expr::Nested(inner) => null(inner),
            _ => false,
        }
    }
    fn boolean(expr: &Expr) -> bool {
        match expr {
            Expr::Value(Value::Boolean(_)) => true,
            Expr::Nested(inner) => boolean(inner),
            _ => false,
        }
    }
    let descriptor = |expr: &Expr, kind: &Kind| match kind {
        _ if null(expr) => Ok((0, 0)),
        _ if boolean(expr) => Err(Error::unsupported(
            "DECIMAL arithmetic with BOOL is not implemented",
        )),
        Kind::Decimal(p, s) if *p <= 38 && *s <= 38 => Ok((if *p <= 18 { 18 } else { 38 }, *s)),
        kind if kind.is_integer() => Ok((38, 0)),
        _ => Err(Error::unsupported(
            "DECIMAL arithmetic conversion or width is not implemented",
        )),
    };
    let (lp, ls) = descriptor(left, &l)?;
    let (rp, rs) = descriptor(right, &r)?;
    let precision = if *op == BinaryOperator::Multiply {
        38
    } else {
        lp.max(rp)
    };
    let scale = if *op == BinaryOperator::Multiply {
        12.max(ls).max(rs).min(ls + rs)
    } else {
        ls.max(rs)
    };
    Ok(Some(Kind::Decimal(precision, scale)))
}

fn check_coefficient(value: &BigDecimal, precision: usize) -> Result<()> {
    use bigdecimal::num_bigint::BigInt;
    let (coefficient, _) = value.as_bigint_and_exponent();
    let bits = if precision <= 18 { 64 } else { 128 };
    let bound = BigInt::from(1u8) << (bits - 1);
    if coefficient < -&bound || coefficient >= bound {
        return Err(Error::new(
            1690,
            "22001",
            format!("data out of range: DECIMAL{bits} arithmetic"),
        ));
    }
    Ok(())
}

pub(crate) fn arithmetic(
    op: &BinaryOperator,
    left: Cell,
    right: Cell,
    kind: &Kind,
) -> Result<Cell> {
    if left == Cell::Null || right == Cell::Null {
        return Ok(Cell::Null);
    }
    let Kind::Decimal(precision, scale) = kind else {
        unreachable!()
    };
    let number = |value: Cell| match value {
        Cell::Int(v) => Ok(BigDecimal::from(v)),
        Cell::UInt(v) => Ok(BigDecimal::from(v)),
        Cell::Decimal(v) => parse(&v)?.ok_or_else(|| bad("invalid DECIMAL arithmetic operand")),
        _ => Err(Error::unsupported(
            "DECIMAL arithmetic operand is not implemented",
        )),
    };
    let (mut left, mut right) = (number(left)?, number(right)?);
    if *op != BinaryOperator::Multiply {
        left = left.with_scale(*scale as i64);
        right = right.with_scale(*scale as i64);
        check_coefficient(&left, *precision)?;
        check_coefficient(&right, *precision)?;
    }
    let result = match op {
        BinaryOperator::Plus => left + right,
        BinaryOperator::Minus => left - right,
        BinaryOperator::Multiply => left * right,
        _ => unreachable!(),
    }
    .with_scale(*scale as i64);
    check_coefficient(&result, *precision)?;
    Ok(Cell::Decimal(format!("{result:.scale$}")))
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

// MO rounds signed decimal casts, but truncates unsigned decimal casts.
// A floating intermediate would lose integer boundary bits here.
pub(crate) fn integer(value: &str, unsigned: bool) -> Result<Cell> {
    let number = parse(value)?.ok_or_else(|| bad("invalid DECIMAL value"))?;
    let rounded = number.with_scale_round(
        0,
        if unsigned {
            RoundingMode::Down
        } else {
            RoundingMode::HalfUp
        },
    );
    let display = if unsigned && number < 0 && rounded == 0 {
        "-0".to_string()
    } else {
        format!("{rounded:.0}")
    };
    let range = || {
        Error::new(
            1690,
            "22001",
            format!(
                "data out of range: data type {}, value '{display}'",
                if unsigned { "uint64" } else { "int64" }
            ),
        )
    };
    if unsigned {
        display.parse::<u64>().map(Cell::UInt).map_err(|_| range())
    } else {
        display.parse::<i64>().map(Cell::Int).map_err(|_| range())
    }
}

pub(crate) fn abs(value: Cell, kind: &Kind) -> Result<Cell> {
    let value = match value {
        Cell::Decimal(value) => {
            Cell::Decimal(value.strip_prefix('-').unwrap_or(&value).to_string())
        }
        value => value,
    };
    cast(value, kind)
}

pub(crate) fn round(value: Cell, kind: &Kind, digits: i64) -> Result<Cell> {
    let Kind::Decimal(precision, output_scale) = kind else {
        unreachable!("DECIMAL ROUND requires a decimal result")
    };
    let value = match value {
        Cell::Int(value) => value.to_string(),
        Cell::UInt(value) => value.to_string(),
        Cell::Text(value) | Cell::Decimal(value) => value,
        _ => {
            return Err(Error::unsupported(
                "DECIMAL ROUND input type is not implemented",
            ));
        }
    };
    let number = parse(&value)?.ok_or_else(|| bad("invalid DECIMAL ROUND input"))?;
    let (_, input_scale) = number.as_bigint_and_exponent();
    let (minimum, maximum, bits) = if *precision <= 18 {
        (-18, 19, 64)
    } else if *precision <= 38 {
        (-38, 39, 128)
    } else {
        (-65, 65, 256)
    };
    let digits = digits.clamp(minimum, maximum);
    let rounded = if digits >= input_scale {
        number
    } else {
        number.with_scale_round(digits, RoundingMode::HalfUp)
    };
    // MO's isConst flag controls the fixed-width representation. Text cells
    // instead carry their display scale explicitly, so normalize exactly once.
    let rounded = rounded.with_scale(*output_scale as i64);
    let (coefficient, _) = rounded.as_bigint_and_exponent();
    let bound = bigdecimal::num_bigint::BigInt::from(1u8) << (bits - 1);
    if coefficient < -&bound || coefficient >= bound {
        return Err(Error::new(
            1690,
            "22001",
            format!("data out of range: data type decimal{bits}, ROUND"),
        ));
    }
    Ok(Cell::Decimal(format!("{rounded:.output_scale$}")))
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
    // MO Parse64/Parse128/Parse256 skip ASCII spaces, including interior ones.
    // Check the original input first so spaces cannot bypass the work budget.
    if value.len() > MAX_INPUT {
        return Err(Error::resource("DECIMAL input exceeds 1024 bytes"));
    }
    let Some(number) = parse(&value.replace(' ', ""))? else {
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
    fn round_preserves_literal_and_dynamic_result_scales() {
        for (input, input_kind, output_kind, digits, expected) in [
            ("5.64", (18, 2), (18, 1), 1, "5.6"),
            ("5.64", (18, 2), (18, 0), -1, "10"),
            ("1.132500", (16, 6), (16, 3), 3, "1.133"),
            ("1.132500", (16, 6), (16, 6), 3, "1.133000"),
            ("1.2345", (5, 4), (5, 4), 2, "1.2300"),
            ("99999", (5, 0), (5, 0), -1, "100000"),
        ] {
            let (precision, input_scale) = input_kind;
            let (output_precision, output_scale) = output_kind;
            assert_eq!(precision, output_precision);
            let value = coerce(Cell::Text(input.into()), precision, input_scale).unwrap();
            assert_eq!(
                round(
                    value,
                    &Kind::Decimal(output_precision, output_scale),
                    digits
                )
                .unwrap(),
                Cell::Decimal(expected.into())
            );
        }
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
