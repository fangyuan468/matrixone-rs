//! MO scalar math overloads and exact rounding shared by expression paths.
use crate::types::*;
use fhex::FromHex;
use sqlparser::ast::{CeilFloorKind, DateTimeField, Expr, Value, Visit, Visitor};
use std::ops::ControlFlow;

pub(crate) fn supports(name: &str) -> bool {
    matches!(
        name,
        "sin"
            | "cos"
            | "tan"
            | "cot"
            | "acos"
            | "asin"
            | "atan"
            | "atan2"
            | "sinh"
            | "exp"
            | "ln"
            | "log"
            | "log2"
            | "log10"
            | "degrees"
            | "radians"
            | "pi"
            | "sign"
            | "power"
            | "pow"
            | "ceil"
            | "ceiling"
            | "floor"
            | "round"
            | "truncate"
    )
}

fn is_scaled(name: &str) -> bool {
    matches!(name, "round" | "ceil" | "ceiling" | "floor" | "truncate")
}

pub(crate) fn rounding_ast(field: &CeilFloorKind) -> Result<()> {
    if matches!(
        field,
        CeilFloorKind::DateTimeField(DateTimeField::NoDateTime)
    ) {
        Ok(())
    } else {
        Err(Error::unsupported(
            "rounding scale and datetime units are not implemented",
        ))
    }
}

pub(crate) fn validate(name: &str, values: &[&Expr], kinds: &[Kind]) -> Result<Kind> {
    let valid_arity = match name {
        "pi" => values.is_empty(),
        "power" | "pow" | "atan2" => values.len() == 2,
        "atan" | "log" | "round" | "ceil" | "ceiling" | "floor" | "truncate" => {
            (1..=2).contains(&values.len())
        }
        _ => values.len() == 1,
    };
    if !valid_arity {
        return Err(Error::unsupported(
            "scalar math argument count is not implemented",
        ));
    }
    if is_scaled(name) && values.len() == 2 && !constant(values[1]) {
        return Err(not_const(name));
    }
    if values.iter().zip(kinds).any(|(expr, kind)| {
        crate::arithmetic::boolean_literal(expr)
            || (!crate::conditional::null_literal(expr)
                && !(kind.is_integer()
                    || kind.is_text()
                    || matches!(kind, Kind::Float | Kind::Float32 | Kind::Decimal(..))))
    }) {
        let labels = values
            .iter()
            .zip(kinds)
            .map(|(expr, kind)| match kind {
                _ if crate::arithmetic::boolean_literal(expr) => "BOOL",
                Kind::Decimal(precision, _) if *precision <= 18 => "DECIMAL64",
                Kind::Decimal(precision, _) if *precision <= 38 => "DECIMAL128",
                Kind::Decimal(..) => "DECIMAL256",
                kind => crate::vector_ops::type_name(kind, expr),
            })
            .collect::<Vec<_>>()
            .join(" ");
        return Err(Error::new(
            20203,
            "HY000",
            format!("invalid argument function {name}, bad value [{labels}]"),
        ));
    }
    if name == "sign" {
        return Ok(Kind::Int);
    }
    if is_scaled(name) {
        if crate::conditional::null_literal(values[0]) {
            // fixedTypeMatch chooses the first (UINT64) overload for untyped NULL.
            return Ok(Kind::Uint64);
        }
        let literal = crate::decimal::arithmetic_literal(values[0])?;
        let kind = literal.as_ref().unwrap_or(&kinds[0]);
        if let Kind::Decimal(precision, scale) = kind {
            // TRUNCATE retains the input scale. base_binder reduces the other
            // decimal results only for a direct INT64 scale literal.
            let output_scale = if name == "truncate" {
                *scale
            } else if values.len() == 1 {
                0
            } else {
                crate::decimal::literal(values[1])
                    .and_then(|value| value.parse::<i64>().ok())
                    .map_or(*scale, |digits| (*scale).min(digits.clamp(0, 38) as usize))
            };
            return Ok(Kind::Decimal(*precision, output_scale));
        }
        return Ok(
            if *kind == Kind::Uint64
                || matches!(
                    kind,
                    Kind::Uint8 | Kind::Uint16 | Kind::Uint24 | Kind::Uint32
                )
            {
                Kind::Uint64
            } else if kind.is_integer()
                || (kind.is_text() && !matches!(name, "ceil" | "ceiling" | "floor"))
            {
                Kind::Int
            } else {
                Kind::Float
            },
        );
    }
    Ok(Kind::Float)
}

// MO CeilStr and FloorStr call ParseFloat directly, whereas ordinary numeric
// CAST maps malformed float text to zero. Do not conflate the two contracts.
fn scaled_text(text: &str) -> Result<Cell> {
    let error = |reason| {
        Error::new(
            20101,
            "HY000",
            format!("strconv.ParseFloat: parsing {text:?}: {reason}"),
        )
    };
    let unsigned = text.trim_start_matches(['+', '-']);
    let number = if unsigned.starts_with("0x") || unsigned.starts_with("0X") {
        let normalized = crate::numeric_cast::normalize_hex_float(text)
            .ok_or_else(|| error("invalid syntax"))?;
        f64::from_hex(&normalized)
            .filter(|value| value.is_finite())
            .ok_or_else(|| error("value out of range"))?
    } else {
        let valid_separators = text.bytes().enumerate().all(|(index, byte)| {
            byte != b'_'
                || (index > 0
                    && text.as_bytes()[index - 1].is_ascii_digit()
                    && text
                        .as_bytes()
                        .get(index + 1)
                        .is_some_and(u8::is_ascii_digit))
        });
        if !valid_separators {
            return Err(error("invalid syntax"));
        }
        let normalized = text.contains('_').then(|| text.replace('_', ""));
        let normalized = normalized.as_deref().unwrap_or(text);
        let number = normalized
            .parse::<f64>()
            .map_err(|_| error("invalid syntax"))?;
        if number.is_infinite() {
            return Err(error("value out of range"));
        }
        number
    };
    if !number.is_finite() {
        return Err(Error::unsupported(
            "non-finite scalar math is not implemented",
        ));
    }
    Ok(Cell::Float(number))
}

// fmt's %v uses FormatFloat('g', -1, 64): shortest round-trip digits,
// scientific notation below -4 or from exponent 6, and a signed two-digit exponent.
fn go_float(value: f64) -> String {
    let scientific = format!("{value:e}");
    let (mantissa, exponent) = scientific
        .split_once('e')
        .expect("scientific notation contains an exponent");
    let exponent = exponent
        .parse::<i32>()
        .expect("scientific notation has an integer exponent");
    if (-4..6).contains(&exponent) {
        value.to_string()
    } else {
        format!("{mantissa}e{:+03}", exponent)
    }
}

fn evaluate_sign(value: Cell) -> Result<Cell> {
    let sign = match value {
        Cell::Int(value) => value.signum(),
        Cell::UInt(value) => i64::from(value > 0),
        Cell::Float(value) => {
            if value > 0.0 {
                1
            } else if value < 0.0 {
                -1
            } else {
                0
            }
        }
        Cell::Decimal(value) => {
            let ordering = crate::decimal::compare(&Cell::Decimal(value), &Cell::Int(0))?;
            match ordering {
                std::cmp::Ordering::Less => -1,
                std::cmp::Ordering::Equal => 0,
                std::cmp::Ordering::Greater => 1,
            }
        }
        Cell::Text(value) => {
            let Cell::Float(value) = crate::numeric_cast::cast(Cell::Text(value), &Kind::Float)?
            else {
                unreachable!()
            };
            if value > 0.0 {
                1
            } else if value < 0.0 {
                -1
            } else {
                0
            }
        }
        _ => return Err(Error::unsupported("SIGN input type is not implemented")),
    };
    Ok(Cell::Int(sign))
}

pub(crate) fn evaluate(name: &str, values: Vec<Cell>, kind: &Kind) -> Result<Cell> {
    if name == "pi" {
        return Ok(Cell::Float(std::f64::consts::PI));
    }
    if values.contains(&Cell::Null) {
        return Ok(Cell::Null);
    }
    let mut values = values.into_iter();
    let value = values
        .next()
        .ok_or_else(|| bad("missing scalar math argument"))?;
    if name == "sign" {
        return evaluate_sign(value);
    }
    if matches!(name, "ceil" | "ceiling" | "floor") && kind.is_integer() {
        // Integer rounding with the default scale is exact, including UINT64_MAX.
        return crate::numeric_cast::cast(value, kind);
    }
    let value = if matches!(name, "ceil" | "ceiling") {
        match value {
            Cell::Text(text) => scaled_text(&text)?,
            value => crate::numeric_cast::cast(value, &Kind::Float)?,
        }
    } else {
        crate::numeric_cast::cast(value, &Kind::Float)?
    };
    let Cell::Float(x) = value else {
        unreachable!()
    };
    let second = values
        .next()
        .map(|value| crate::numeric_cast::cast(value, &Kind::Float))
        .transpose()?
        .map(|value| {
            let Cell::Float(value) = value else {
                unreachable!()
            };
            value
        });
    let result = match name {
        "sin" => x.sin(),
        "cos" => x.cos(),
        "tan" => x.tan(),
        "cot" if x == 0.0 => return Ok(Cell::Null),
        // Preserve momath.Cot's formula, including its floating point rounding.
        "cot" => (std::f64::consts::FRAC_PI_2 - x).tan(),
        "acos" if !(-1.0..=1.0).contains(&x) => return Ok(Cell::Null),
        "acos" => x.acos(),
        "asin" if !(-1.0..=1.0).contains(&x) => return Ok(Cell::Null),
        "asin" => x.asin(),
        "atan" => second.map_or_else(|| x.atan(), |other| x.atan2(other)),
        "atan2" => x.atan2(second.ok_or_else(|| bad("missing ATAN2 argument"))?),
        // Go's portable Sinh evaluates exp(abs(x))/2 beyond 21. Its
        // intermediate overflow is observable on inputs where libm stays finite.
        "sinh" if x.abs() > 21.0 => {
            let result = x.abs().exp() * 0.5;
            if x < 0.0 { -result } else { result }
        }
        "sinh" => x.sinh(),
        "exp" => x.exp(),
        "ln" if x <= 0.0 => return Ok(Cell::Null),
        "ln" => x.ln(),
        "log" => match second {
            None if x <= 0.0 => return Ok(Cell::Null),
            None => x.ln(),
            Some(_) if x <= 0.0 || x == 1.0 => return Ok(Cell::Null),
            Some(input) if input <= 0.0 => return Ok(Cell::Null),
            Some(input) => input.ln() / x.ln(),
        },
        "log2" if x <= 0.0 => return Ok(Cell::Null),
        "log2" => x.log2(),
        "log10" if x <= 0.0 => return Ok(Cell::Null),
        "log10" => x.log10(),
        "sqrt" if x < 0.0 => return Ok(Cell::Null),
        "sqrt" => x.sqrt(),
        "degrees" => x * (180.0 / std::f64::consts::PI),
        "radians" => x * (std::f64::consts::PI / 180.0),
        "power" | "pow" => x.powf(second.ok_or_else(|| bad("missing power exponent"))?),
        "ceil" | "ceiling" => x.ceil(),
        "floor" => x.floor(),
        _ => {
            return Err(Error::unsupported(
                "scalar math function is not implemented",
            ));
        }
    };
    if !result.is_finite() {
        let message = if matches!(name, "exp" | "sinh") && result.is_infinite() {
            format!(
                "data out of range: data type float64, DOUBLE value is out of range in '{name}({})'",
                go_float(x)
            )
        } else {
            format!("data out of range: scalar {name}")
        };
        return Err(Error::new(1690, "22001", message));
    }
    Ok(Cell::Float(result))
}

pub(crate) fn constant(expr: &Expr) -> bool {
    struct Constant;
    impl Visitor for Constant {
        type Break = ();

        fn pre_visit_expr(&mut self, expr: &Expr) -> ControlFlow<()> {
            match expr {
                Expr::Identifier(_)
                | Expr::CompoundIdentifier(_)
                | Expr::MatchAgainst { .. }
                | Expr::Subquery(_)
                | Expr::Exists { .. }
                | Expr::InSubquery { .. }
                | Expr::AnyOp { .. }
                | Expr::AllOp { .. }
                | Expr::Value(Value::Placeholder(_)) => ControlFlow::Break(()),
                Expr::Function(function) => {
                    let name = function.name.to_string().to_ascii_lowercase();
                    if matches!(name.as_str(), "abs" | "sqrt") || supports(&name) {
                        ControlFlow::Continue(())
                    } else {
                        ControlFlow::Break(())
                    }
                }
                _ => ControlFlow::Continue(()),
            }
        }
    }
    expr.visit(&mut Constant).is_continue()
}

fn not_const(name: &str) -> Error {
    let name = if name == "ceiling" { "ceil" } else { name };
    Error::new(
        20203,
        "HY000",
        format!("invalid argument the second argument of the {name}, bad value not const"),
    )
}

pub(crate) fn validate_null_scale(name: &str, expr: &Expr) -> Result<()> {
    fn null(expr: &Expr) -> bool {
        match expr {
            Expr::Value(Value::Null) => true,
            Expr::Nested(inner) | Expr::Cast { expr: inner, .. } => null(inner),
            _ => false,
        }
    }
    if null(expr) {
        Err(not_const(name))
    } else {
        Ok(())
    }
}

fn round_range(kind: &str) -> Error {
    Error::new(
        1690,
        "22001",
        format!("data out of range: data type {kind}, ROUND"),
    )
}

// Fixed MO roundInt64 deliberately keeps its signed negative-remainder
// behavior, including exact negative multiples moving one more step downward.
fn round_signed(value: i64, digits: i64) -> Result<i64> {
    if digits >= 0 {
        return Ok(value);
    }
    if digits <= -19 {
        return Ok(0);
    }
    let scale = 10i64.pow(digits.unsigned_abs() as u32);
    let step1 = value / scale * scale;
    let step2 = value % scale;
    if value > 0 {
        if step2 >= scale / 2 {
            step1.checked_add(scale).ok_or_else(|| round_range("int64"))
        } else {
            Ok(step1)
        }
    } else if value < 0 {
        if step2 <= scale / 2 {
            step1.checked_sub(scale).ok_or_else(|| round_range("int64"))
        } else {
            Ok(step1)
        }
    } else {
        Ok(0)
    }
}

fn round_unsigned(value: u64, digits: i64) -> Result<u64> {
    if digits >= 0 {
        return Ok(value);
    }
    if digits <= -20 {
        return Ok(0);
    }
    let scale = 10u64.pow(digits.unsigned_abs() as u32);
    let step1 = value / scale * scale;
    if value % scale >= scale / 2 {
        step1
            .checked_add(scale)
            .ok_or_else(|| round_range("uint64"))
    } else {
        Ok(step1)
    }
}

fn round_float(value: f64, digits: i64) -> f64 {
    if digits == 0 {
        value.round_ties_even()
    } else if digits >= 308 {
        value
    } else if digits <= -308 {
        0.0
    } else {
        let scale = 10f64.powi(digits.unsigned_abs() as i32);
        if digits > 0 {
            (value * scale).round_ties_even() / scale
        } else {
            (value / scale).round_ties_even() * scale
        }
    }
}

fn scaled_range(kind: &str, name: &str) -> Error {
    Error::new(
        1690,
        "22001",
        format!(
            "data out of range: data type {kind}, {}",
            name.to_ascii_uppercase()
        ),
    )
}

fn ceil_signed(value: i64, digits: i64) -> Result<i64> {
    if digits >= 0 {
        return Ok(value);
    }
    if digits <= -19 {
        return Ok(0);
    }
    let scale = 10i64.pow(digits.unsigned_abs() as u32);
    let truncated = value / scale * scale;
    if value > 0 && value % scale != 0 {
        truncated
            .checked_add(scale)
            .ok_or_else(|| scaled_range("int64", "ceil"))
    } else {
        Ok(truncated)
    }
}

fn floor_signed(value: i64, digits: i64) -> Result<i64> {
    if digits >= 0 {
        return Ok(value);
    }
    if digits <= -19 {
        return Ok(0);
    }
    let scale = 10i64.pow(digits.unsigned_abs() as u32);
    let truncated = value / scale * scale;
    if value < 0 && value % scale != 0 {
        truncated
            .checked_sub(scale)
            .ok_or_else(|| scaled_range("int64", "floor"))
    } else {
        Ok(truncated)
    }
}

fn truncate_signed(value: i64, digits: i64) -> i64 {
    if digits >= 0 {
        return value;
    }
    if digits <= -19 {
        return 0;
    }
    let scale = 10i64.pow(digits.unsigned_abs() as u32);
    value / scale * scale
}

fn ceil_unsigned(value: u64, digits: i64) -> Result<u64> {
    if digits >= 0 {
        return Ok(value);
    }
    if digits <= -20 {
        return Ok(0);
    }
    let scale = 10u64.pow(digits.unsigned_abs() as u32);
    let truncated = value / scale * scale;
    if value.is_multiple_of(scale) {
        Ok(truncated)
    } else {
        truncated
            .checked_add(scale)
            .ok_or_else(|| scaled_range("uint64", "ceil"))
    }
}

fn truncate_unsigned(value: u64, digits: i64) -> u64 {
    if digits >= 0 {
        return value;
    }
    if digits <= -20 {
        return 0;
    }
    let scale = 10u64.pow(digits.unsigned_abs() as u32);
    value / scale * scale
}

fn pow10(digits: i64) -> f64 {
    if digits > 308 {
        f64::INFINITY
    } else if digits < -323 {
        0.0
    } else {
        10f64.powi(digits as i32)
    }
}

fn scaled_float(name: &str, value: f64, digits: i64) -> f64 {
    match name {
        "ceil" if digits == 0 => value.ceil(),
        "ceil" => {
            let scale = pow10(digits);
            (value * scale).ceil() / scale
        }
        "floor" if digits == 0 => value.floor(),
        "floor" => {
            let scale = pow10(digits);
            (value * scale).floor() / scale
        }
        "truncate" if digits == 0 => value.trunc(),
        "truncate" if digits >= 308 => value,
        "truncate" if digits <= -308 => 0.0,
        "truncate" => {
            let scale = pow10(digits.unsigned_abs() as i64);
            if digits > 0 {
                (value * scale).trunc() / scale
            } else {
                (value / scale).trunc() * scale
            }
        }
        _ => unreachable!("unsupported scaled floating function"),
    }
}

pub(crate) fn evaluate_scaled(
    name: &str,
    mut values: Vec<Cell>,
    scale: Option<&Expr>,
    kind: &Kind,
) -> Result<Cell> {
    let name = if name == "ceiling" { "ceil" } else { name };
    let scale_value = if scale.is_some() { values.pop() } else { None };
    if scale.is_some_and(|expr| !constant(expr)) || scale_value == Some(Cell::Null) {
        return Err(not_const(name));
    }
    let digits = match scale_value {
        Some(value) => match crate::numeric_cast::cast(value, &Kind::Int)? {
            Cell::Int(value) => value,
            _ => unreachable!("INT64 scale cast returned another type"),
        },
        None => 0,
    };
    let value = values
        .pop()
        .ok_or_else(|| bad(format!("missing {} argument", name.to_ascii_uppercase())))?;
    if value == Cell::Null {
        return Ok(Cell::Null);
    }
    if matches!(kind, Kind::Decimal(..)) {
        return match name {
            "round" => crate::decimal::round(value, kind, digits),
            "ceil" => crate::decimal::ceil(value, kind, digits),
            "floor" => crate::decimal::floor(value, kind, digits),
            "truncate" => crate::decimal::truncate(value, kind, digits),
            _ => unreachable!("unsupported scaled DECIMAL function"),
        };
    }
    let value = match value {
        Cell::Text(text) if matches!(name, "ceil" | "floor") => scaled_text(&text)?,
        value => crate::numeric_cast::cast(value, kind)?,
    };
    match value {
        Cell::Int(value) => match name {
            "round" => round_signed(value, digits).map(Cell::Int),
            "ceil" => ceil_signed(value, digits).map(Cell::Int),
            "floor" => floor_signed(value, digits).map(Cell::Int),
            "truncate" => Ok(Cell::Int(truncate_signed(value, digits))),
            _ => unreachable!(),
        },
        Cell::UInt(value) => match name {
            "round" => round_unsigned(value, digits).map(Cell::UInt),
            "ceil" => ceil_unsigned(value, digits).map(Cell::UInt),
            "floor" | "truncate" => Ok(Cell::UInt(truncate_unsigned(value, digits))),
            _ => unreachable!(),
        },
        Cell::Float(value) => {
            let result = if name == "round" {
                round_float(value, digits)
            } else {
                scaled_float(name, value, digits)
            };
            if result.is_finite() {
                Ok(Cell::Float(result))
            } else {
                Err(Error::new(
                    1690,
                    "22001",
                    format!("data out of range: scalar {name}"),
                ))
            }
        }
        _ => unreachable!("scaled math overload returned another type"),
    }
}

pub(crate) fn evaluate_round(values: Vec<Cell>, scale: Option<&Expr>, kind: &Kind) -> Result<Cell> {
    evaluate_scaled("round", values, scale, kind)
}

#[cfg(test)]
mod tests {
    use super::go_float;

    #[test]
    fn go_float_uses_shortest_digits_and_general_exponent_thresholds() {
        for (value, expected) in [
            (0.0001, "0.0001"),
            (0.00001, "1e-05"),
            (999999.0, "999999"),
            (1000000.0, "1e+06"),
            (1234567.5, "1.2345675e+06"),
            (3728193.0, "3.728193e+06"),
            (74500.0, "74500"),
            (-3114.0, "-3114"),
            (1e-100, "1e-100"),
            (1e100, "1e+100"),
        ] {
            assert_eq!(go_float(value), expected);
        }
    }
}
