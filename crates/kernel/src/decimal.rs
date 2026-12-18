//! Bounded exact decimal conversion for columns and explicit casts.
use crate::types::*;
use bigdecimal::num_bigint::{BigInt, Sign};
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

// Uses exactly the same parser and limits as mixed DECIMAL comparison.
#[cfg(test)]
pub(crate) fn comparison_key(value: &Cell) -> Result<String> {
    let number = match value {
        Cell::Int(value) => BigDecimal::from(*value),
        Cell::UInt(value) => BigDecimal::from(*value),
        Cell::Decimal(value) => parse(value)?.ok_or_else(|| bad("invalid DECIMAL value"))?,
        _ => {
            return Err(Error::unsupported(
                "mixed DECIMAL comparison is not implemented",
            ));
        }
    };
    let (coefficient, scale) = number.normalized().as_bigint_and_exponent();
    Ok(format!("{coefficient}e{scale}"))
}

pub(crate) fn unix_time_parts(value: &str) -> Result<Option<(i64, u32)>> {
    let Some(number) = parse(value)? else {
        return Ok(None);
    };
    if number < 0 {
        return Ok(None);
    }
    // MO truncates the integer and fractional paths independently, retains
    // nanoseconds, then rounds to microseconds in DatetimeFromUnixWithNsec.
    let whole = number.with_scale_round(0, bigdecimal::RoundingMode::Down);
    let Ok(seconds) = whole.to_string().parse::<i64>() else {
        return Ok(None);
    };
    if !(0..=32_536_771_199).contains(&seconds) {
        return Ok(None);
    }
    let nanos = ((number - whole).with_scale_round(9, bigdecimal::RoundingMode::Down)
        * BigDecimal::from(1_000_000_000u64))
    .with_scale(0)
    .to_string()
    .parse::<u32>()
    .map_err(|_| bad("invalid UNIX nanoseconds"))?;
    if seconds == 32_536_771_199 && nanos > 0 {
        return Ok(None);
    }
    let micros = (nanos + 500) / 1000;
    Ok(Some(if micros == 1_000_000 {
        (seconds + 1, 0)
    } else {
        (seconds, micros)
    }))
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

// MO Parse128/Parse256 count every digit, including leading zeroes. At the
// width boundary only the first discarded digit participates in rounding.
fn parse_literal_fixed(value: &str, width: usize, precision: usize) -> Option<BigDecimal> {
    let (negative, value) = value
        .strip_prefix('-')
        .map_or((false, value), |value| (true, value));
    let bound = BigInt::from(1u8) << (decimal_bits(precision) - 1);
    let mut coefficient = BigInt::from(0u8);
    let mut digits = 0;
    let mut scale = None;
    let mut saw_digit = false;
    for byte in value.bytes() {
        match byte {
            b'.' if scale.is_none() => scale = Some(0),
            b'0'..=b'9' => {
                if digits == width {
                    // Parse128/Parse256 reject another integer digit. After a
                    // decimal point they round once and ignore the remainder.
                    let mut scale = scale?;
                    if byte >= b'5' {
                        coefficient += 1u8;
                        if coefficient >= bound {
                            return None;
                        }
                        // Never remove an integer digit when rounding the first
                        // fractional digit. A negative scale cannot be a SQL scale.
                        if scale > 0 && &coefficient % 10u8 == BigInt::from(0u8) {
                            coefficient /= 10u8;
                            scale -= 1;
                        }
                    }
                    return Some(BigDecimal::new(
                        if negative { -coefficient } else { coefficient },
                        scale,
                    ));
                }
                let digit = BigInt::from(byte - b'0');
                coefficient = coefficient * 10u8 + digit;
                if coefficient >= bound {
                    return None;
                }
                saw_digit = true;
                digits += 1;
                if let Some(scale) = &mut scale {
                    *scale += 1;
                }
            }
            _ => return None,
        }
    }
    if !saw_digit {
        return None;
    }
    Some(BigDecimal::new(
        if negative { -coefficient } else { coefficient },
        scale.unwrap_or(0),
    ))
}

fn decimal_cell(number: BigDecimal) -> Cell {
    let (_, scale) = number.as_bigint_and_exponent();
    Cell::Decimal(format!("{number:.scale$}", scale = scale as usize))
}

fn null_literal(expr: &Expr) -> bool {
    match expr {
        Expr::Value(Value::Null) => true,
        Expr::Nested(inner) => null_literal(inner),
        _ => false,
    }
}

fn boolean_literal(expr: &Expr) -> bool {
    match expr {
        Expr::Value(Value::Boolean(_)) => true,
        Expr::Nested(inner) => boolean_literal(inner),
        _ => false,
    }
}

// Arithmetic operands recover the exact SQL decimal literal before the general
// scalar literal evaluator can classify it as DOUBLE or reject a wide integer.
// Unary signs are bound outside the numeric literal in MO, so width selection
// uses the magnitude and the selected value receives the sign afterwards.
fn arithmetic_literal_number(expr: &Expr) -> Result<Option<(Kind, BigDecimal)>> {
    let Some(value) = literal(expr) else {
        return Ok(None);
    };
    if value.contains(['e', 'E'])
        || (!value.contains('.') && (value.parse::<i64>().is_ok() || value.parse::<u64>().is_ok()))
    {
        return Ok(None);
    }
    if value.len() > MAX_INPUT {
        return Err(Error::resource("DECIMAL input exceeds 1024 bytes"));
    }
    let unsigned = value.strip_prefix('-').unwrap_or(&value);
    let signed = |number: BigDecimal| {
        if value.starts_with('-') {
            -number
        } else {
            number
        }
    };
    if let Some(number) = parse_literal_fixed(unsigned, 38, 38) {
        let (_, scale) = number.as_bigint_and_exponent();
        let (coefficient, _) = number.as_bigint_and_exponent();
        let precision = if scale <= 18 && coefficient <= BigInt::from(999_999_999_999_999_999u64) {
            18
        } else {
            38
        };
        return Ok(Some((
            Kind::Decimal(precision, scale as usize),
            signed(number),
        )));
    }
    let number =
        parse_literal_fixed(unsigned, 76, 65).ok_or_else(|| bad("invalid DECIMAL literal"))?;
    let (_, scale) = number.as_bigint_and_exponent();
    Ok(Some((Kind::Decimal(65, scale as usize), signed(number))))
}

/// A physical constant must fit a fixed-width decimal vector. Wider
/// arithmetic operands follow the existing decimal256 binding rules.
pub(crate) fn fixed_literal(expr: &Expr) -> Result<Option<(Kind, Cell)>> {
    Ok(arithmetic_literal_number(expr)?.and_then(|(kind, number)| {
        matches!(kind, Kind::Decimal(1..=38, _)).then(|| (kind, decimal_cell(number)))
    }))
}

pub(crate) fn arithmetic_literal(expr: &Expr) -> Result<Option<Kind>> {
    Ok(arithmetic_literal_number(expr)?.map(|(kind, _)| kind))
}

pub(crate) fn arithmetic_literal_value(expr: &Expr) -> Result<Option<Cell>> {
    Ok(arithmetic_literal_number(expr)?.map(|(_, number)| decimal_cell(number)))
}

#[derive(Clone, Copy)]
struct ArithmeticOperand {
    precision: usize,
    scale: usize,
}

pub(crate) struct ArithmeticInput<'a> {
    pub(crate) expr: &'a Expr,
    pub(crate) kind: &'a Kind,
    pub(crate) value: Cell,
}

#[derive(Clone)]
pub(crate) struct ArithmeticPlan {
    result: Kind,
    left: Option<ArithmeticOperand>,
    right: Option<ArithmeticOperand>,
}

impl ArithmeticPlan {
    pub(crate) fn result(&self) -> &Kind {
        &self.result
    }
}

impl ArithmeticPlan {
    fn float(op: &BinaryOperator) -> Self {
        Self {
            result: if *op == BinaryOperator::MyIntegerDivide {
                Kind::Int
            } else {
                Kind::Float
            },
            left: None,
            right: None,
        }
    }
}

fn decimal_precision(kind: &Kind) -> Option<usize> {
    match kind {
        Kind::Decimal(precision, _) if *precision <= 18 => Some(18),
        Kind::Decimal(precision, _) if *precision <= 38 => Some(38),
        Kind::Decimal(precision, _) if *precision <= 76 => Some(65),
        _ => None,
    }
}

pub(crate) fn arithmetic_plan(
    op: &BinaryOperator,
    left: &Expr,
    l: &Kind,
    right: &Expr,
    r: &Kind,
) -> Result<Option<ArithmeticPlan>> {
    if !matches!(
        op,
        BinaryOperator::Plus
            | BinaryOperator::Minus
            | BinaryOperator::Multiply
            | BinaryOperator::Divide
            | BinaryOperator::MyIntegerDivide
            | BinaryOperator::Modulo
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
    let lp = decimal_precision(&l);
    let rp = decimal_precision(&r);
    if lp.is_none() && rp.is_none() {
        return Ok(None);
    }
    // A true floating operand and an untyped decimal literal already used DOUBLE
    // in the existing evaluator. Explicit DECIMAL uses the same MO promotion.
    if !typed_decimal
        && (matches!(l, Kind::Float | Kind::Float32) || matches!(r, Kind::Float | Kind::Float32))
    {
        return Ok(None);
    }
    if matches!(l, Kind::Float | Kind::Float32) || matches!(r, Kind::Float | Kind::Float32) {
        return Ok(Some(ArithmeticPlan::float(op)));
    }
    let left_null = null_literal(left);
    let right_null = null_literal(right);
    let string = |kind: &Kind| kind.is_text();
    // fixedTypeCastRule1/2 promotes CHAR/VARCHAR/TEXT with DECIMAL64/128 to
    // DOUBLE. DECIMAL256 instead converts the string to the decimal scale.
    if (!left_null && string(&l) && rp.is_some_and(|precision| precision <= 38))
        || (!right_null && string(&r) && lp.is_some_and(|precision| precision <= 38))
    {
        return Ok(Some(ArithmeticPlan::float(op)));
    }
    if boolean_literal(left) || boolean_literal(right) {
        return Err(Error::unsupported(
            "DECIMAL arithmetic with BOOL is not implemented",
        ));
    }
    // MO's fixed tables have DECIMAL256 on the left for integer combinations.
    // Preserve the asymmetric unsupported right-hand case instead of inventing
    // a conversion absent from fixedTypeCastRule1/2.
    if lp.is_none() && rp == Some(65) && !left_null && l.is_integer() {
        return Err(Error::unsupported(
            "integer and right-hand DECIMAL256 arithmetic is not implemented",
        ));
    }
    let precision = if lp == Some(65) || rp == Some(65) {
        65
    } else if lp == Some(38) || rp == Some(38) {
        38
    } else if (lp == Some(18) && rp == Some(18))
        || (lp == Some(18) && right_null)
        || (rp == Some(18) && left_null)
    {
        18
    } else if lp == Some(18) || rp == Some(18) {
        // An integer and DECIMAL64 are both promoted to DECIMAL128.
        38
    } else {
        return Err(Error::unsupported(
            "DECIMAL arithmetic conversion or width is not implemented",
        ));
    };
    let descriptor = |expr_null: bool,
                      kind: &Kind,
                      source_precision: Option<usize>,
                      other_scale: usize|
     -> Result<ArithmeticOperand> {
        if expr_null {
            return Ok(ArithmeticOperand {
                precision,
                scale: other_scale,
            });
        }
        if let Some(source_precision) = source_precision {
            let Kind::Decimal(_, scale) = kind else {
                unreachable!()
            };
            debug_assert!(source_precision <= precision || precision == 65);
            return Ok(ArithmeticOperand {
                precision,
                scale: *scale,
            });
        }
        if kind.is_integer() || string(kind) {
            return Ok(ArithmeticOperand {
                precision,
                scale: 0,
            });
        }
        Err(Error::unsupported(
            "DECIMAL arithmetic conversion or width is not implemented",
        ))
    };
    let source_scale = |kind: &Kind| match kind {
        Kind::Decimal(_, scale) => *scale,
        _ => 0,
    };
    let mut left_operand = descriptor(left_null, &l, lp, source_scale(&r))?;
    let mut right_operand = descriptor(right_null, &r, rp, source_scale(&l))?;
    if (!left_null && string(&l)) || (!right_null && string(&r)) {
        let scale = left_operand.scale.max(right_operand.scale);
        left_operand.scale = scale;
        right_operand.scale = scale;
    }
    let (ls, rs) = (left_operand.scale, right_operand.scale);
    let scale = match op {
        BinaryOperator::Multiply => 12.max(ls).max(rs).min(ls + rs),
        BinaryOperator::Divide => 12.min(ls + 6).max(ls),
        BinaryOperator::MyIntegerDivide => 0,
        _ => ls.max(rs),
    };
    let result_precision = if matches!(op, BinaryOperator::Multiply | BinaryOperator::Divide) {
        precision.max(38)
    } else if *op == BinaryOperator::Modulo {
        // MOD returns the left post-cast type and only raises its scale. Same
        // family operands retain the declared width; NULL adopts the other side.
        let source = if right_null {
            Some(&l)
        } else if left_null {
            Some(&r)
        } else if lp == rp {
            Some(&l)
        } else {
            None
        };
        match source {
            Some(Kind::Decimal(width, _)) => *width,
            _ => precision,
        }
    } else {
        precision
    };
    let result = if *op == BinaryOperator::MyIntegerDivide {
        Kind::Int
    } else {
        Kind::Decimal(result_precision, scale)
    };
    Ok(Some(ArithmeticPlan {
        result,
        left: Some(left_operand),
        right: Some(right_operand),
    }))
}

// Return None for the existing integer/float/vector owners. The plan is
// recomputed at execution so literal and column operands share the same casts.
pub(crate) fn arithmetic_kind(
    op: &BinaryOperator,
    left: &Expr,
    l: &Kind,
    right: &Expr,
    r: &Kind,
) -> Result<Option<Kind>> {
    Ok(arithmetic_plan(op, left, l, right, r)?.map(|plan| plan.result))
}

fn decimal_bits(precision: usize) -> usize {
    if precision <= 18 {
        64
    } else if precision <= 38 {
        128
    } else {
        256
    }
}

fn coefficient_fits(value: &BigDecimal, precision: usize) -> bool {
    let (coefficient, _) = value.as_bigint_and_exponent();
    let bound = BigInt::from(1u8) << (decimal_bits(precision) - 1);
    coefficient >= -&bound && coefficient < bound
}

fn check_coefficient(value: &BigDecimal, precision: usize) -> Result<()> {
    if coefficient_fits(value, precision) {
        return Ok(());
    }
    Err(Error::new(
        1690,
        "22001",
        format!(
            "data out of range: DECIMAL{} arithmetic",
            decimal_bits(precision)
        ),
    ))
}

fn fixed_decimal(value: &str) -> Option<(i128, usize)> {
    let (negative, value) = value
        .strip_prefix('-')
        .map_or((false, value), |value| (true, value));
    let (whole, fraction) = value
        .split_once('.')
        .map_or((value, ""), |(whole, fraction)| (whole, fraction));
    if whole.is_empty() && fraction.is_empty()
        || fraction.contains('.')
        || value.contains(['e', 'E'])
    {
        return None;
    }
    let mut coefficient = 0i128;
    for byte in whole.bytes().chain(fraction.bytes()) {
        if !byte.is_ascii_digit() {
            return None;
        }
        coefficient = coefficient
            .checked_mul(10)?
            .checked_add(i128::from(byte - b'0'))?;
    }
    if negative {
        coefficient = coefficient.checked_neg()?;
    }
    Some((coefficient, fraction.len()))
}

fn fixed_coefficient(value: &Cell) -> Option<(i128, usize)> {
    match value {
        Cell::Int(value) => Some((i128::from(*value), 0)),
        Cell::UInt(value) => Some((i128::from(*value), 0)),
        Cell::Decimal(value) => fixed_decimal(value),
        _ => None,
    }
}

pub(crate) fn compare_fixed(left: FixedDecimal, right: FixedDecimal) -> Option<Ordering> {
    let scale = left.scale.max(right.scale);
    let scale = |value: FixedDecimal| {
        value
            .coefficient
            .checked_mul(10i128.checked_pow(u32::try_from(scale - value.scale).ok()?)?)
    };
    Some(scale(left)?.cmp(&scale(right)?))
}

fn fixed_fits(value: i128, precision: usize) -> bool {
    if precision <= 18 {
        i64::try_from(value).is_ok()
    } else {
        precision <= 38
    }
}

fn fixed_scale(
    value: i128,
    input_scale: usize,
    target_scale: usize,
    precision: usize,
    round: bool,
) -> Option<i128> {
    let value = match target_scale.cmp(&input_scale) {
        Ordering::Equal => value,
        Ordering::Greater => value
            .checked_mul(10i128.checked_pow(u32::try_from(target_scale - input_scale).ok()?)?)?,
        Ordering::Less if round => {
            let reduction = input_scale - target_scale;
            // MO reduces longer products in separate 19-digit rounding steps.
            if reduction > 19 {
                return None;
            }
            let divisor = 10i128.checked_pow(u32::try_from(reduction).ok()?)?;
            let mut quotient = value / divisor;
            let remainder = value % divisor;
            if remainder.unsigned_abs().checked_mul(2)? >= divisor.unsigned_abs() {
                quotient = quotient.checked_add(if value < 0 { -1 } else { 1 })?;
            }
            quotient
        }
        Ordering::Less => return None,
    };
    fixed_fits(value, precision).then_some(value)
}

fn fixed_cell(value: i128, scale: usize) -> Cell {
    let negative = value < 0;
    let digits = value.unsigned_abs().to_string();
    let mut output = String::new();
    if negative {
        output.push('-');
    }
    if scale == 0 {
        output.push_str(&digits);
    } else if digits.len() <= scale {
        output.push_str("0.");
        output.extend(std::iter::repeat_n('0', scale - digits.len()));
        output.push_str(&digits);
    } else {
        let split = digits.len() - scale;
        output.push_str(&digits[..split]);
        output.push('.');
        output.push_str(&digits[split..]);
    }
    Cell::Decimal(output)
}

#[derive(Clone, Copy, serde::Serialize, serde::Deserialize)]
pub(crate) struct FixedDecimal {
    pub(crate) coefficient: i128,
    pub(crate) scale: usize,
}

impl FixedDecimal {
    /// Exact formatted byte length without constructing the formatted decimal.
    pub(crate) fn formatted_len(self) -> Option<usize> {
        let digits = self
            .coefficient
            .unsigned_abs()
            .checked_ilog10()
            .unwrap_or(0) as usize
            + 1;
        let body = if self.scale == 0 {
            digits
        } else if digits <= self.scale {
            self.scale.checked_add(2)?
        } else {
            digits.checked_add(1)?
        };
        body.checked_add(usize::from(self.coefficient < 0))
    }
    pub(crate) fn parse(value: &str) -> Option<Self> {
        fixed_decimal(value).map(|(coefficient, scale)| Self { coefficient, scale })
    }

    pub(crate) fn from_cell(value: &Cell) -> Option<Self> {
        if matches!(value, Cell::Text(_)) {
            return None;
        }
        let (coefficient, scale) = fixed_coefficient(value)?;
        Some(Self { coefficient, scale })
    }

    pub(crate) fn into_cell(self) -> Cell {
        fixed_cell(self.coefficient, self.scale)
    }
}

fn fixed_arithmetic_value(
    op: &BinaryOperator,
    left: FixedDecimal,
    right: FixedDecimal,
    left_target: ArithmeticOperand,
    right_target: ArithmeticOperand,
    result_precision: usize,
    result_scale: usize,
) -> Option<FixedDecimal> {
    if result_precision > 38 {
        return None;
    }
    let left_value = fixed_scale(
        left.coefficient,
        left.scale,
        left_target.scale,
        left_target.precision,
        false,
    )?;
    let right_value = fixed_scale(
        right.coefficient,
        right.scale,
        right_target.scale,
        right_target.precision,
        false,
    )?;
    let coefficient = match op {
        BinaryOperator::Plus | BinaryOperator::Minus => {
            let left = fixed_scale(
                left_value,
                left_target.scale,
                result_scale,
                left_target.precision,
                false,
            )?;
            let right = fixed_scale(
                right_value,
                right_target.scale,
                result_scale,
                right_target.precision,
                false,
            )?;
            let result = if *op == BinaryOperator::Plus {
                left.checked_add(right)?
            } else {
                left.checked_sub(right)?
            };
            if !fixed_fits(result, result_precision) {
                return None;
            }
            result
        }
        BinaryOperator::Multiply => {
            let raw = left_value.checked_mul(right_value)?;
            let raw_scale = left_target.scale.checked_add(right_target.scale)?;
            fixed_scale(raw, raw_scale, result_scale, result_precision, true)?
        }
        _ => return None,
    };
    Some(FixedDecimal {
        coefficient,
        scale: result_scale,
    })
}

pub(crate) fn fixed_compiled_arithmetic(
    op: &BinaryOperator,
    left: FixedDecimal,
    right: FixedDecimal,
    plan: &ArithmeticPlan,
) -> Option<FixedDecimal> {
    let Kind::Decimal(result_precision, result_scale) = &plan.result else {
        return None;
    };
    fixed_arithmetic_value(
        op,
        left,
        right,
        plan.left?,
        plan.right?,
        *result_precision,
        *result_scale,
    )
}

fn fixed_arithmetic(
    op: &BinaryOperator,
    left: &Cell,
    right: &Cell,
    left_target: ArithmeticOperand,
    right_target: ArithmeticOperand,
    result_precision: usize,
    result_scale: usize,
) -> Option<Cell> {
    fixed_arithmetic_value(
        op,
        FixedDecimal::from_cell(left)?,
        FixedDecimal::from_cell(right)?,
        left_target,
        right_target,
        result_precision,
        result_scale,
    )
    .map(FixedDecimal::into_cell)
}

fn arithmetic_overflow(
    op: &BinaryOperator,
    precision: usize,
    left: &BigDecimal,
    left_scale: usize,
    right: &BigDecimal,
    right_scale: usize,
) -> Error {
    let (name, symbol) = match op {
        BinaryOperator::Plus => ("Add", "+"),
        BinaryOperator::Minus => ("Sub", "-"),
        BinaryOperator::Multiply => ("Mul", "*"),
        BinaryOperator::Divide => ("Div", "/"),
        BinaryOperator::MyIntegerDivide => ("IntDiv", " DIV "),
        BinaryOperator::Modulo => ("Mod", "%"),
        _ => unreachable!("non-decimal arithmetic operator"),
    };
    Error::new(
        20301,
        "HY000",
        format!(
            "invalid input: Decimal{} {name} overflow: {left:.left_scale$}{symbol}{right:.right_scale$}",
            decimal_bits(precision)
        ),
    )
}

fn arithmetic_operand(value: Cell, target: ArithmeticOperand) -> Result<BigDecimal> {
    let text = matches!(value, Cell::Text(_));
    let value = if text {
        coerce(value, target.precision, target.scale)?
    } else {
        value
    };
    let number = match value {
        Cell::Int(value) => BigDecimal::from(value),
        Cell::UInt(value) => BigDecimal::from(value),
        Cell::Text(value) | Cell::Decimal(value) => {
            parse(&value)?.ok_or_else(|| bad("invalid DECIMAL arithmetic operand"))?
        }
        _ => {
            return Err(Error::unsupported(
                "DECIMAL arithmetic operand is not implemented",
            ));
        }
    };
    let number = if text {
        number.with_scale_round(target.scale as i64, RoundingMode::HalfUp)
    } else {
        number.with_scale(target.scale as i64)
    };
    check_coefficient(&number, target.precision)?;
    Ok(number)
}

fn intermediate_precision(precision: usize) -> usize {
    if precision <= 18 { 38 } else { 65 }
}

fn checked_scale(value: &BigDecimal, scale: usize, precision: usize) -> Result<BigDecimal> {
    let scaled = value.with_scale(scale as i64);
    check_coefficient(&scaled, precision)?;
    Ok(scaled)
}

fn power_of_ten(exponent: i64) -> BigInt {
    debug_assert!((0..=256).contains(&exponent));
    BigInt::from(10u8).pow(exponent as u32)
}

fn multiply_scale(value: BigDecimal, target_scale: usize) -> BigDecimal {
    let (_, mut scale) = value.as_bigint_and_exponent();
    let target_scale = target_scale as i64;
    let mut value = value;
    // BigDecimal's multiply-by-one fast path returns the other operand without
    // adding the operand scales. Restoring a larger SQL result scale is exact.
    if scale < target_scale {
        value = value.with_scale(target_scale);
        scale = target_scale;
    }
    // MO's Decimal128/256 kernels round each 19-digit reduction separately.
    // Keep the staged boundary because it is observable on exact half digits.
    while scale > target_scale {
        let step = (scale - target_scale).min(19);
        scale -= step;
        value = value.with_scale_round(scale, RoundingMode::HalfUp);
    }
    value
}

fn decimal_quotient(numerator: BigInt, denominator: BigInt, round: bool) -> BigInt {
    let negative = (numerator.sign() == Sign::Minus) != (denominator.sign() == Sign::Minus);
    let numerator = if numerator.sign() == Sign::Minus {
        -numerator
    } else {
        numerator
    };
    let denominator = if denominator.sign() == Sign::Minus {
        -denominator
    } else {
        denominator
    };
    let mut quotient = &numerator / &denominator;
    let remainder = numerator % &denominator;
    if round && remainder * 2 >= denominator {
        quotient += 1;
    }
    if negative { -quotient } else { quotient }
}

fn division_result(
    left: &BigDecimal,
    right: &BigDecimal,
    result_scale: usize,
    result_precision: usize,
) -> Option<BigDecimal> {
    let (left_coefficient, left_scale) = left.as_bigint_and_exponent();
    let (right_coefficient, right_scale) = right.as_bigint_and_exponent();
    let adjustment = result_scale as i64 - left_scale + right_scale;
    debug_assert!(adjustment >= 0);
    let numerator = BigDecimal::new(left_coefficient * power_of_ten(adjustment), 0);
    // Decimal64/128 division can scale and divide in Decimal256, but the final
    // result must fit the selected result width.
    if !coefficient_fits(&numerator, intermediate_precision(result_precision)) {
        return None;
    }
    let quotient = decimal_quotient(
        numerator.as_bigint_and_exponent().0,
        right_coefficient,
        true,
    );
    let result = BigDecimal::new(quotient, result_scale as i64);
    coefficient_fits(&result, result_precision).then_some(result)
}

pub(crate) fn arithmetic<F>(
    op: &BinaryOperator,
    left: ArithmeticInput<'_>,
    right: ArithmeticInput<'_>,
    kind: &Kind,
    zero_is_error: bool,
    prepared: Option<&ArithmeticPlan>,
    float_divide: F,
) -> Result<Cell>
where
    F: FnOnce(Cell, Cell, bool) -> Result<Cell>,
{
    let (left_expr, left_kind, left) = (left.expr, left.kind, left.value);
    let (right_expr, right_kind, right) = (right.expr, right.kind, right.value);
    if left == Cell::Null || right == Cell::Null {
        return Ok(Cell::Null);
    }
    let plan = match prepared {
        Some(plan) => plan.clone(),
        None => arithmetic_plan(op, left_expr, left_kind, right_expr, right_kind)?
            .ok_or_else(|| Error::unsupported("DECIMAL arithmetic plan is not implemented"))?,
    };
    debug_assert_eq!(kind, &plan.result);
    let (left_target, right_target) = match (plan.left, plan.right) {
        (Some(left), Some(right)) => (left, right),
        _ if *op == BinaryOperator::MyIntegerDivide => {
            return float_divide(left, right, zero_is_error);
        }
        _ => {
            return Err(Error::unsupported(
                "floating DECIMAL arithmetic must use the floating owner",
            ));
        }
    };
    if let Kind::Decimal(result_precision, result_scale) = plan.result
        && let Some(result) = fixed_arithmetic(
            op,
            &left,
            &right,
            left_target,
            right_target,
            result_precision,
            result_scale,
        )
    {
        return Ok(result);
    }
    let left = arithmetic_operand(left, left_target)?;
    let right = arithmetic_operand(right, right_target)?;
    let zero = || {
        if zero_is_error {
            Err(Error::new(1365, "22001", "division by zero"))
        } else {
            Ok(Cell::Null)
        }
    };
    if matches!(
        op,
        BinaryOperator::Divide | BinaryOperator::MyIntegerDivide | BinaryOperator::Modulo
    ) && right.as_bigint_and_exponent().0.sign() == Sign::NoSign
    {
        return zero();
    }
    let error_left = left.clone();
    let error_right = right.clone();
    let overflow = |operation: &BinaryOperator, precision: usize| {
        arithmetic_overflow(
            operation,
            precision,
            &error_left,
            left_target.scale,
            &error_right,
            right_target.scale,
        )
    };
    let Kind::Decimal(result_precision, result_scale) = plan.result else {
        if *op != BinaryOperator::MyIntegerDivide {
            return Err(Error::unsupported("DECIMAL result type is not implemented"));
        }
        // Decimal64 DIV uses MO's Decimal128 kernel; Decimal128 can fall back
        // to Decimal256 for intermediate scaling before its INT64 conversion.
        let kernel_precision = left_target.precision.max(38);
        let (left_coefficient, left_scale) = left.as_bigint_and_exponent();
        let (right_coefficient, right_scale) = right.as_bigint_and_exponent();
        let adjustment = right_scale - left_scale;
        let (numerator, denominator) = if adjustment >= 0 {
            let numerator = BigDecimal::new(left_coefficient * power_of_ten(adjustment), 0);
            if !coefficient_fits(&numerator, 65) {
                return Err(overflow(op, kernel_precision));
            }
            (numerator.as_bigint_and_exponent().0, right_coefficient)
        } else {
            let denominator = BigDecimal::new(right_coefficient * power_of_ten(-adjustment), 0);
            if !coefficient_fits(&denominator, 65) {
                return Err(overflow(op, kernel_precision));
            }
            (left_coefficient, denominator.as_bigint_and_exponent().0)
        };
        let quotient = decimal_quotient(numerator, denominator, false);
        if !coefficient_fits(&BigDecimal::new(quotient.clone(), 0), kernel_precision) {
            return Err(overflow(op, kernel_precision));
        }
        return match quotient.to_string().parse::<i64>() {
            Ok(quotient) => Ok(Cell::Int(quotient)),
            Err(_) if kernel_precision == 38 => {
                let legacy_scale = left_target.scale.max(right_target.scale) + 6;
                if division_result(&left, &right, legacy_scale, 38).is_none() {
                    Err(overflow(&BinaryOperator::Divide, 38))
                } else {
                    Err(Error::new(
                        1690,
                        "22001",
                        "data out of range: data type BIGINT, ",
                    ))
                }
            }
            Err(_) => Err(Error::new(
                1690,
                "22001",
                "data out of range: data type BIGINT, ",
            )),
        };
    };
    match op {
        BinaryOperator::Plus | BinaryOperator::Minus => {
            let left = checked_scale(&left, result_scale, left_target.precision)
                .map_err(|_| overflow(op, result_precision))?;
            let right = checked_scale(&right, result_scale, right_target.precision)
                .map_err(|_| overflow(op, result_precision))?;
            let result = if *op == BinaryOperator::Plus {
                left + right
            } else {
                left - right
            };
            if !coefficient_fits(&result, result_precision) {
                return Err(overflow(op, result_precision));
            }
            Ok(Cell::Decimal(format!("{result:.result_scale$}")))
        }
        BinaryOperator::Multiply => {
            let raw = left * right;
            if result_precision == 65 && !coefficient_fits(&raw, 65) {
                // Decimal256 checks the unscaled product before reducing scale.
                return Err(overflow(op, result_precision));
            }
            let result = multiply_scale(raw, result_scale);
            if !coefficient_fits(&result, result_precision) {
                return Err(overflow(op, result_precision));
            }
            Ok(Cell::Decimal(format!("{result:.result_scale$}")))
        }
        BinaryOperator::Divide => {
            let result = division_result(&left, &right, result_scale, result_precision)
                .ok_or_else(|| overflow(op, result_precision))?;
            Ok(Cell::Decimal(format!("{result:.result_scale$}")))
        }
        BinaryOperator::Modulo => {
            let intermediate = intermediate_precision(left_target.precision);
            let left = checked_scale(&left, result_scale, intermediate)
                .map_err(|_| overflow(op, result_precision))?;
            let right = checked_scale(&right, result_scale, intermediate)
                .map_err(|_| overflow(op, result_precision))?;
            let result = left % right;
            if !coefficient_fits(&result, result_precision) {
                return Err(overflow(op, result_precision));
            }
            Ok(Cell::Decimal(format!("{result:.result_scale$}")))
        }
        BinaryOperator::MyIntegerDivide => unreachable!(),
        _ => Err(Error::unsupported("DECIMAL operator is not implemented")),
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

fn scaled_decimal(
    value: Cell,
    kind: &Kind,
    digits: i64,
    mode: RoundingMode,
    name: &str,
) -> Result<Cell> {
    let Kind::Decimal(precision, output_scale) = kind else {
        unreachable!("DECIMAL scaled math requires a decimal result")
    };
    let value = match value {
        Cell::Int(value) => value.to_string(),
        Cell::UInt(value) => value.to_string(),
        Cell::Text(value) | Cell::Decimal(value) => value,
        _ => {
            return Err(Error::unsupported(
                "DECIMAL scaled math input type is not implemented",
            ));
        }
    };
    let number = parse(&value)?.ok_or_else(|| bad("invalid DECIMAL scaled math input"))?;
    let (_, input_scale) = number.as_bigint_and_exponent();
    let (minimum, maximum, width, bits) = if *precision <= 18 {
        (-18, 19, 18, 64)
    } else if *precision <= 38 {
        (-38, 39, 38, 128)
    } else {
        (-65, 65, 65, 256)
    };
    if matches!(name, "CEIL" | "FLOOR") && digits <= input_scale - width {
        return Err(Error::new(
            1690,
            "22001",
            format!(
                "data out of range: data type decimal{bits}, {}(decimal{bits}({width},{input_scale}),{digits})",
                name.to_ascii_lowercase()
            ),
        ));
    }
    let digits = digits.clamp(minimum, maximum);
    let rounded = if digits >= input_scale {
        number
    } else {
        number.with_scale_round(digits, mode)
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
            format!("data out of range: data type decimal{bits}, {name}"),
        ));
    }
    Ok(Cell::Decimal(format!("{rounded:.output_scale$}")))
}

pub(crate) fn round(value: Cell, kind: &Kind, digits: i64) -> Result<Cell> {
    scaled_decimal(value, kind, digits, RoundingMode::HalfUp, "ROUND")
}

pub(crate) fn ceil(value: Cell, kind: &Kind, digits: i64) -> Result<Cell> {
    scaled_decimal(value, kind, digits, RoundingMode::Ceiling, "CEIL")
}

pub(crate) fn floor(value: Cell, kind: &Kind, digits: i64) -> Result<Cell> {
    scaled_decimal(value, kind, digits, RoundingMode::Floor, "FLOOR")
}

pub(crate) fn truncate(value: Cell, kind: &Kind, digits: i64) -> Result<Cell> {
    scaled_decimal(value, kind, digits, RoundingMode::Down, "TRUNCATE")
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
    if let (Some((left, left_scale)), Some((right, right_scale))) =
        (fixed_coefficient(a), fixed_coefficient(b))
    {
        let scale = left_scale.max(right_scale);
        let align = |value: i128, input_scale: usize| {
            value.checked_mul(10i128.checked_pow(u32::try_from(scale - input_scale).ok()?)?)
        };
        if let (Some(left), Some(right)) = (align(left, left_scale), align(right, right_scale)) {
            return Ok(left.cmp(&right));
        }
    }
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

struct WideDecimalPrefix {
    sum: BigInt,
    minimum: BigInt,
    maximum: BigInt,
}

// A partial group can exceed the result width even when its prefixes are valid
// after adding the preceding groups. Keep that segment in a wider coefficient.
pub(crate) struct DecimalPrefix {
    scale: usize,
    sum: i128,
    minimum: i128,
    maximum: i128,
    wide: Option<WideDecimalPrefix>,
}

enum DecimalCoefficient {
    Fixed(i128),
    Wide(BigInt),
}

pub(crate) fn fixed_aggregate_coefficient(value: &str, scale: usize) -> Option<i128> {
    let (coefficient, input_scale) = fixed_decimal(value)?;
    let shift = scale.checked_sub(input_scale)?;
    coefficient.checked_mul(10i128.checked_pow(u32::try_from(shift).ok()?)?)
}

fn aggregate_coefficient(value: &str, scale: usize, message: &str) -> Result<DecimalCoefficient> {
    if let Some(coefficient) = fixed_aggregate_coefficient(value, scale) {
        return Ok(DecimalCoefficient::Fixed(coefficient));
    }
    let number = parse(value)?.ok_or_else(|| bad(message))?;
    let number = number.with_scale_round(scale as i64, RoundingMode::HalfUp);
    let (coefficient, actual_scale) = number.as_bigint_and_exponent();
    if actual_scale != scale as i64 {
        return Err(bad(message));
    }
    Ok(DecimalCoefficient::Wide(coefficient))
}

impl DecimalPrefix {
    pub(crate) fn new(value: &str, scale: usize) -> Result<Self> {
        Ok(
            match aggregate_coefficient(value, scale, "invalid DECIMAL aggregate input")? {
                DecimalCoefficient::Fixed(value) => Self {
                    scale,
                    sum: value,
                    minimum: value,
                    maximum: value,
                    wide: None,
                },
                DecimalCoefficient::Wide(value) => Self {
                    scale,
                    sum: 0,
                    minimum: 0,
                    maximum: 0,
                    wide: Some(WideDecimalPrefix {
                        sum: value.clone(),
                        minimum: value.clone(),
                        maximum: value,
                    }),
                },
            },
        )
    }

    fn add_wide(&mut self, value: BigInt) {
        if self.wide.is_none() {
            self.wide = Some(WideDecimalPrefix {
                sum: BigInt::from(self.sum),
                minimum: BigInt::from(self.minimum),
                maximum: BigInt::from(self.maximum),
            });
        }
        let wide = self.wide.as_mut().unwrap();
        wide.sum += value;
        if wide.sum < wide.minimum {
            wide.minimum = wide.sum.clone();
        }
        if wide.sum > wide.maximum {
            wide.maximum = wide.sum.clone();
        }
    }

    pub(crate) fn new_fixed(value: FixedDecimal, scale: usize) -> Result<Self> {
        if value.scale == scale {
            return Ok(Self {
                scale,
                sum: value.coefficient,
                minimum: value.coefficient,
                maximum: value.coefficient,
                wide: None,
            });
        }
        let Cell::Decimal(value) = value.into_cell() else {
            unreachable!()
        };
        Self::new(&value, scale)
    }

    fn add_fixed_coefficient(&mut self, value: i128) {
        if self.wide.is_none()
            && let Some(sum) = self.sum.checked_add(value)
        {
            self.sum = sum;
            self.minimum = self.minimum.min(sum);
            self.maximum = self.maximum.max(sum);
            return;
        }
        self.add_wide(BigInt::from(value));
    }

    pub(crate) fn add_fixed(&mut self, value: FixedDecimal) -> Result<()> {
        if value.scale == self.scale {
            self.add_fixed_coefficient(value.coefficient);
            return Ok(());
        }
        let Cell::Decimal(value) = value.into_cell() else {
            unreachable!()
        };
        self.add(&value)
    }

    pub(crate) fn add(&mut self, value: &str) -> Result<()> {
        match aggregate_coefficient(value, self.scale, "invalid DECIMAL aggregate input")? {
            DecimalCoefficient::Fixed(value) => self.add_fixed_coefficient(value),
            DecimalCoefficient::Wide(value) => self.add_wide(value),
        }
        Ok(())
    }

    pub(crate) fn cells(&self) -> (Cell, Cell, Cell) {
        if let Some(wide) = &self.wide {
            let cell =
                |value: &BigInt| decimal_cell(BigDecimal::new(value.clone(), self.scale as i64));
            (cell(&wide.sum), cell(&wide.minimum), cell(&wide.maximum))
        } else {
            (
                fixed_cell(self.sum, self.scale),
                fixed_cell(self.minimum, self.scale),
                fixed_cell(self.maximum, self.scale),
            )
        }
    }

    pub(crate) fn payload(&self) -> usize {
        self.wide.as_ref().map_or(0, |wide| {
            [&wide.sum, &wide.minimum, &wide.maximum]
                .into_iter()
                .map(|value| value.to_str_radix(10).len())
                .sum()
        })
    }
}

pub(crate) fn aggregate_merge(
    base: &str,
    sum: &str,
    minimum: &str,
    maximum: &str,
    precision: usize,
    scale: usize,
) -> Result<Cell> {
    if precision <= 38
        && let Some(base) = fixed_aggregate_coefficient(base, scale)
        && let Some(sum) = fixed_aggregate_coefficient(sum, scale)
        && let Some(minimum) = fixed_aggregate_coefficient(minimum, scale)
        && let Some(maximum) = fixed_aggregate_coefficient(maximum, scale)
    {
        if minimum > maximum {
            return Err(bad("invalid DECIMAL aggregate prefix"));
        }
        let merged = (|| {
            let lower = base.checked_add(minimum)?;
            let upper = base.checked_add(maximum)?;
            let result = base.checked_add(sum)?;
            let bound = 10i128.checked_pow(precision as u32)? as u128;
            if [lower, upper, result]
                .into_iter()
                .any(|value| value.unsigned_abs() >= bound)
            {
                return None;
            }
            Some(fixed_cell(result, scale))
        })();
        if let Some(result) = merged {
            return Ok(result);
        }
    }
    let state =
        |value| match aggregate_coefficient(value, scale, "invalid DECIMAL aggregate state")? {
            DecimalCoefficient::Fixed(value) => Ok(BigInt::from(value)),
            DecimalCoefficient::Wide(value) => Ok(value),
        };
    let base = state(base)?;
    let sum = state(sum)?;
    let minimum = state(minimum)?;
    let maximum = state(maximum)?;
    if minimum > maximum {
        return Err(bad("invalid DECIMAL aggregate prefix"));
    }
    let mut result = Cell::Null;
    for coefficient in [&base + &minimum, &base + &maximum, &base + &sum] {
        result = coerce(
            decimal_cell(BigDecimal::new(coefficient, scale as i64)),
            precision,
            scale,
        )?;
    }
    Ok(result)
}

// Combine two ordered partial prefixes without replaying the already-valid left
// segment. The right segment is relative to the final left sum.
pub(crate) fn aggregate_partial_merge(
    (left_sum, left_minimum, left_maximum): (&str, &str, &str),
    (right_sum, right_minimum, right_maximum): (&str, &str, &str),
    precision: usize,
    scale: usize,
) -> Result<Option<(Cell, Cell, Cell)>> {
    if precision > 38 {
        return Ok(None);
    }
    let fixed = |value| fixed_aggregate_coefficient(value, scale);
    let (
        Some(left_sum),
        Some(left_minimum),
        Some(left_maximum),
        Some(right_sum),
        Some(right_minimum),
        Some(right_maximum),
    ) = (
        fixed(left_sum),
        fixed(left_minimum),
        fixed(left_maximum),
        fixed(right_sum),
        fixed(right_minimum),
        fixed(right_maximum),
    )
    else {
        return Ok(None);
    };
    if left_minimum > left_maximum || right_minimum > right_maximum {
        return Err(bad("invalid DECIMAL aggregate prefix"));
    }
    let overflow = || Error::new(1264, "22003", "numeric aggregate overflow");
    let bound = 10i128.checked_pow(precision as u32).ok_or_else(overflow)? as u128;
    if [left_sum, left_minimum, left_maximum]
        .into_iter()
        .any(|value| value.unsigned_abs() >= bound)
    {
        return Err(overflow());
    }
    let lower = left_sum.checked_add(right_minimum).ok_or_else(overflow)?;
    let upper = left_sum.checked_add(right_maximum).ok_or_else(overflow)?;
    let result = left_sum.checked_add(right_sum).ok_or_else(overflow)?;
    if [lower, upper, result]
        .into_iter()
        .any(|value| value.unsigned_abs() >= bound)
    {
        return Err(overflow());
    }
    Ok(Some((
        fixed_cell(result, scale),
        fixed_cell(left_minimum.min(lower), scale),
        fixed_cell(left_maximum.max(upper), scale),
    )))
}

// Aggregate state always has the input scale and a bounded 38/65 digit width.
pub(crate) fn aggregate_add(
    left: &str,
    right: &str,
    precision: usize,
    scale: usize,
) -> Result<Cell> {
    if precision <= 38
        && let Some((left_coefficient, left_scale)) = fixed_decimal(left)
        && let Some((right_coefficient, right_scale)) = fixed_decimal(right)
        && let Some(left_coefficient) =
            fixed_scale(left_coefficient, left_scale, scale, precision, false)
        && let Some(right_coefficient) =
            fixed_scale(right_coefficient, right_scale, scale, precision, false)
        && let Some(result) = left_coefficient.checked_add(right_coefficient)
        && 10i128
            .checked_pow(precision as u32)
            .is_some_and(|bound| result.unsigned_abs() < bound as u128)
    {
        return Ok(fixed_cell(result, scale));
    }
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
