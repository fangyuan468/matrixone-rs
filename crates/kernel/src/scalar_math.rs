//! Bounded scalar overloads used when composing FORMAT with numeric functions.
use crate::types::*;
use sqlparser::ast::{CeilFloorKind, DateTimeField, Expr, Value, Visit, Visitor};
use std::ops::ControlFlow;

pub(crate) fn supports(name: &str) -> bool {
    matches!(
        name,
        "sin"
            | "cos"
            | "tan"
            | "cot"
            | "atan"
            | "sinh"
            | "exp"
            | "power"
            | "pow"
            | "ceil"
            | "ceiling"
            | "floor"
            | "round"
    )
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
    let arity = if matches!(name, "power" | "pow") {
        2
    } else {
        1
    };
    if (name == "round" && !(1..=2).contains(&values.len()))
        || (name != "round" && values.len() != arity)
    {
        return Err(Error::unsupported(
            "scalar math argument count is not implemented",
        ));
    }
    if name == "round" && values.len() == 2 && !constant(values[1]) {
        return Err(not_const());
    }
    for (expr, kind) in values.iter().zip(kinds) {
        if crate::arithmetic::boolean_literal(expr) {
            return Err(Error::unsupported(
                "BOOL scalar math conversion is not implemented",
            ));
        }
        if !crate::conditional::null_literal(expr)
            && !(kind.is_integer()
                || kind.is_text()
                || matches!(kind, Kind::Float | Kind::Float32 | Kind::Decimal(..)))
        {
            return Err(Error::unsupported(
                "scalar math input type is not implemented",
            ));
        }
    }
    if matches!(name, "ceil" | "ceiling" | "floor" | "round") {
        if crate::conditional::null_literal(values[0]) {
            // fixedTypeMatch chooses the first (UINT64) overload for untyped NULL.
            return Ok(Kind::Uint64);
        }
        let literal = if name == "round" {
            crate::decimal::arithmetic_literal(values[0])?
        } else {
            None
        };
        let kind = literal.as_ref().unwrap_or(&kinds[0]);
        if let Kind::Decimal(precision, scale) = kind {
            if name != "round" {
                return Err(Error::unsupported("DECIMAL rounding is not implemented"));
            }
            // base_binder adjusts the result scale only for a direct INT64
            // literal. Other constant expressions retain the input scale.
            let output_scale = if values.len() == 1 {
                0
            } else {
                crate::decimal::literal(values[1])
                    .and_then(|value| value.parse::<i64>().ok())
                    .map_or(*scale, |digits| (*scale).min(digits.clamp(0, 38) as usize))
            };
            return Ok(Kind::Decimal(*precision, output_scale));
        }
        if name != "round" && !kind.is_text() && crate::arithmetic::implicit_decimal(values[0]) {
            return Err(Error::unsupported("DECIMAL rounding is not implemented"));
        }
        return Ok(
            if *kind == Kind::Uint64
                || matches!(
                    kind,
                    Kind::Uint8 | Kind::Uint16 | Kind::Uint24 | Kind::Uint32
                )
            {
                Kind::Uint64
            } else if kind.is_integer() || (kind.is_text() && !matches!(name, "ceil" | "ceiling")) {
                Kind::Int
            } else {
                Kind::Float
            },
        );
    }
    Ok(Kind::Float)
}

// MO CeilStr calls ParseFloat directly, whereas ordinary numeric CAST maps
// malformed float text to zero. Do not conflate the two conversion contracts.
fn ceil_text(text: &str) -> Result<Cell> {
    if text.contains('_')
        || text.trim_start_matches(['+', '-']).starts_with("0x")
        || text.trim_start_matches(['+', '-']).starts_with("0X")
    {
        return Err(Error::unsupported(
            "hexadecimal or separated CEIL text is not implemented",
        ));
    }
    let error = |reason| {
        Error::new(
            20101,
            "HY000",
            format!("strconv.ParseFloat: parsing {text:?}: {reason}"),
        )
    };
    let number = text.parse::<f64>().map_err(|_| error("invalid syntax"))?;
    if !number.is_finite() {
        if text.bytes().any(|b| b.is_ascii_digit()) {
            return Err(error("value out of range"));
        }
        return Err(Error::unsupported(
            "non-finite scalar math is not implemented",
        ));
    }
    Ok(Cell::Float(number))
}

pub(crate) fn evaluate(name: &str, values: Vec<Cell>, kind: &Kind) -> Result<Cell> {
    if values.contains(&Cell::Null) {
        return Ok(Cell::Null);
    }
    let mut values = values.into_iter();
    let value = values
        .next()
        .ok_or_else(|| bad("missing scalar math argument"))?;
    if matches!(name, "ceil" | "ceiling" | "floor") && kind.is_integer() {
        // Integer rounding with the default scale is exact, including UINT64_MAX.
        return crate::numeric_cast::cast(value, kind);
    }
    let value = if matches!(name, "ceil" | "ceiling") {
        match value {
            Cell::Text(text) => ceil_text(&text)?,
            value => crate::numeric_cast::cast(value, &Kind::Float)?,
        }
    } else {
        crate::numeric_cast::cast(value, &Kind::Float)?
    };
    let Cell::Float(x) = value else {
        unreachable!()
    };
    let result = match name {
        "sin" => x.sin(),
        "cos" => x.cos(),
        "tan" => x.tan(),
        "cot" if x == 0.0 => {
            return Err(Error::new(
                20203,
                "HY000",
                "invalid argument cot, bad value 0",
            ));
        }
        // Preserve momath.Cot's formula, including its floating point rounding.
        "cot" => (std::f64::consts::FRAC_PI_2 - x).tan(),
        "atan" => x.atan(),
        "sinh" => x.sinh(),
        "exp" => x.exp(),
        "power" | "pow" => {
            let Cell::Float(y) = crate::numeric_cast::cast(
                values.next().ok_or_else(|| bad("missing power exponent"))?,
                &Kind::Float,
            )?
            else {
                unreachable!()
            };
            x.powf(y)
        }
        "ceil" | "ceiling" => x.ceil(),
        "floor" => x.floor(),
        _ => {
            return Err(Error::unsupported(
                "scalar math function is not implemented",
            ));
        }
    };
    if !result.is_finite() {
        return Err(Error::new(
            1690,
            "22001",
            format!("data out of range: scalar {name}"),
        ));
    }
    Ok(Cell::Float(result))
}

fn constant(expr: &Expr) -> bool {
    struct Constant;
    impl Visitor for Constant {
        type Break = ();

        fn pre_visit_expr(&mut self, expr: &Expr) -> ControlFlow<()> {
            match expr {
                Expr::Identifier(_)
                | Expr::CompoundIdentifier(_)
                | Expr::Subquery(_)
                | Expr::Exists { .. }
                | Expr::InSubquery { .. }
                | Expr::Value(Value::Placeholder(_)) => ControlFlow::Break(()),
                Expr::Function(function) => {
                    let name = function.name.to_string().to_ascii_lowercase();
                    if name == "abs" || supports(&name) {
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

fn not_const() -> Error {
    Error::new(
        20203,
        "HY000",
        "invalid argument the second argument of the round, bad value not const",
    )
}

pub(crate) fn validate_null_scale(expr: &Expr) -> Result<()> {
    fn null(expr: &Expr) -> bool {
        match expr {
            Expr::Value(Value::Null) => true,
            Expr::Nested(inner) | Expr::Cast { expr: inner, .. } => null(inner),
            _ => false,
        }
    }
    if null(expr) { Err(not_const()) } else { Ok(()) }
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

pub(crate) fn evaluate_round(
    mut values: Vec<Cell>,
    scale: Option<&Expr>,
    kind: &Kind,
) -> Result<Cell> {
    let scale_value = if scale.is_some() { values.pop() } else { None };
    if scale.is_some_and(|expr| !constant(expr)) || scale_value == Some(Cell::Null) {
        return Err(not_const());
    }
    let digits = match scale_value {
        Some(value) => match crate::numeric_cast::cast(value, &Kind::Int)? {
            Cell::Int(value) => value,
            _ => unreachable!("INT64 scale cast returned another type"),
        },
        None => 0,
    };
    let value = values.pop().ok_or_else(|| bad("missing ROUND argument"))?;
    if value == Cell::Null {
        return Ok(Cell::Null);
    }
    if matches!(kind, Kind::Decimal(..)) {
        return crate::decimal::round(value, kind, digits);
    }
    match crate::numeric_cast::cast(value, kind)? {
        Cell::Int(value) => round_signed(value, digits).map(Cell::Int),
        Cell::UInt(value) => round_unsigned(value, digits).map(Cell::UInt),
        Cell::Float(value) => {
            let result = round_float(value, digits);
            if result.is_finite() {
                Ok(Cell::Float(result))
            } else {
                Err(Error::new(1690, "22001", "data out of range: scalar round"))
            }
        }
        _ => unreachable!("ROUND overload returned another type"),
    }
}
