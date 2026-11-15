//! Explicit numeric casts. Column assignment has different conversion rules.
use crate::types::*;
use sqlparser::ast::{CastKind, DataType, Expr, Query, Visit, Visitor};
use std::{num::IntErrorKind, ops::ControlFlow};

// Go permits one underscore after the base prefix or between digits, and
// saturates the parsed exponent as it grows. Validate before calling fhex,
// which otherwise accepts a wider grammar and rejects very large exponents.
pub(crate) fn normalize_hex_float(input: &str) -> Option<String> {
    let bytes = input.as_bytes();
    let mut out = String::with_capacity(bytes.len());
    let mut i = 0;
    if matches!(bytes.first(), Some(b'+' | b'-')) {
        out.push(char::from(bytes[0]));
        i += 1;
    }
    if bytes.get(i) != Some(&b'0') || !matches!(bytes.get(i + 1), Some(b'x' | b'X')) {
        return None;
    }
    out.push_str("0x");
    i += 2;
    let start = i;
    let mut dot = false;
    let mut digits = false;
    while let Some(&c) = bytes.get(i) {
        if c.is_ascii_hexdigit() {
            out.push(char::from(c));
            digits = true;
        } else if c == b'.' && !dot {
            dot = true;
            out.push('.');
        } else if c == b'_' {
            let follows_digit = i == start || bytes[i - 1].is_ascii_hexdigit();
            if !follows_digit || !bytes.get(i + 1).is_some_and(u8::is_ascii_hexdigit) {
                return None;
            }
        } else {
            break;
        }
        i += 1;
    }
    if !digits || !matches!(bytes.get(i), Some(b'p' | b'P')) {
        return None;
    }
    i += 1;
    let negative = bytes.get(i) == Some(&b'-');
    if matches!(bytes.get(i), Some(b'+' | b'-')) {
        i += 1;
    }
    let start = i;
    let mut exponent: i32 = 0;
    while let Some(&c) = bytes.get(i) {
        if c.is_ascii_digit() {
            if exponent < 10000 {
                exponent = exponent * 10 + i32::from(c - b'0');
            }
        } else if c != b'_'
            || i == start
            || !bytes[i - 1].is_ascii_digit()
            || !bytes.get(i + 1).is_some_and(u8::is_ascii_digit)
        {
            return None;
        }
        i += 1;
    }
    if i == start {
        return None;
    }
    out.push('p');
    if negative {
        out.push('-');
    }
    out.push_str(&exponent.to_string());
    Some(out)
}

pub(crate) fn target(data_type: &DataType) -> Option<Kind> {
    Some(match data_type {
        DataType::Custom(name, sizes)
            if name.0.len() == 1 && name.0[0].quote_style.is_none() && sizes.is_empty() =>
        {
            match name.0[0].value.to_ascii_lowercase().as_str() {
                "signed" | "signed integer" | "signed int" => Kind::Int,
                "unsigned" | "unsigned integer" | "unsigned int" => Kind::Uint64,
                _ => return None,
            }
        }
        DataType::BigInt(None) => Kind::Int,
        DataType::UnsignedBigInt(None) => Kind::Uint64,
        DataType::Int(None) | DataType::Integer(None) => Kind::Int32,
        DataType::UnsignedInt(None) | DataType::UnsignedInteger(None) => Kind::Uint32,
        DataType::MediumInt(None) => Kind::Int24,
        DataType::UnsignedMediumInt(None) => Kind::Uint24,
        DataType::SmallInt(None) => Kind::Int16,
        DataType::UnsignedSmallInt(None) => Kind::Uint16,
        DataType::TinyInt(None) => Kind::Int8,
        DataType::UnsignedTinyInt(None) => Kind::Uint8,
        DataType::Float(None) => Kind::Float32,
        DataType::Double | DataType::DoublePrecision | DataType::Real => Kind::Float,
        _ => return None,
    })
}

pub(crate) fn validate(input: &Kind, target: Kind) -> Result<Kind> {
    if input.is_integer()
        || matches!(
            input,
            Kind::Bool
                | Kind::Float
                | Kind::Float32
                | Kind::Text
                | Kind::Char(_)
                | Kind::Varchar(_)
                | Kind::Decimal(..)
        )
    {
        Ok(target)
    } else {
        Err(Error::unsupported(
            "numeric CAST from this type is not implemented",
        ))
    }
}

fn limits(kind: &Kind) -> (i128, i128, &'static str) {
    match kind {
        Kind::Int => (i64::MIN as i128, i64::MAX as i128, "int64"),
        Kind::Uint64 => (0, u64::MAX as i128, "uint64"),
        Kind::Int32 | Kind::Int24 => (i32::MIN as i128, i32::MAX as i128, "int32"),
        Kind::Uint32 | Kind::Uint24 => (0, u32::MAX as i128, "uint32"),
        Kind::Int16 => (i16::MIN as i128, i16::MAX as i128, "int16"),
        Kind::Uint16 => (0, u16::MAX as i128, "uint16"),
        Kind::Int8 => (i8::MIN as i128, i8::MAX as i128, "int8"),
        Kind::Uint8 => (0, u8::MAX as i128, "uint8"),
        _ => unreachable!(),
    }
}

fn range_error(kind: &Kind, value: &str) -> Error {
    let (_, _, name) = limits(kind);
    Error::new(
        1690,
        "22001",
        format!("data out of range: data type {name}, value '{value}'"),
    )
}

fn integer_text(value: &str, kind: &Kind) -> Result<i128> {
    let value = value.trim();
    let unsigned = limits(kind).0 == 0;
    let invalid = || {
        Error::new(
            20203,
            "HY000",
            format!(
                "invalid argument cast to {}, bad value {value}",
                if unsigned { limits(kind).2 } else { "int" }
            ),
        )
    };
    let (number, radix) = if let Some(hex) = value
        .strip_prefix("0x")
        .or_else(|| value.strip_prefix("0X"))
    {
        (hex, 16)
    } else {
        (value, 10)
    };
    // Go's ParseUint rejects either sign, including after an explicit 0x prefix.
    if unsigned && number.starts_with(['+', '-']) {
        return Err(invalid());
    }
    let parsed = i128::from_str_radix(number, radix).map_err(|error| match error.kind() {
        IntErrorKind::PosOverflow | IntErrorKind::NegOverflow => range_error(kind, value),
        _ => invalid(),
    })?;
    let (min, max, _) = limits(kind);
    if !(min..=max).contains(&parsed) {
        return Err(range_error(kind, value));
    }
    Ok(parsed)
}

pub(crate) fn cast(value: Cell, kind: &Kind) -> Result<Cell> {
    if value == Cell::Null {
        return Ok(Cell::Null);
    }
    if kind.is_integer() {
        let (min, max, _) = limits(kind);
        let (number, display) = match value {
            Cell::Decimal(value) => {
                let integer = crate::decimal::integer(&value, min == 0)?;
                return cast(integer, kind);
            }
            Cell::Int(v) => (i128::from(v), v.to_string()),
            Cell::UInt(v) => (i128::from(v), v.to_string()),
            Cell::Float(v) if v.is_finite() => {
                if min == 0 && v < 0.0 {
                    return Err(Error::unsupported(
                        "negative floating CAST to unsigned is not implemented",
                    ));
                }
                (v.round() as i128, v.to_string())
            }
            Cell::Text(v) => return integer_text(&v, kind).map(|n| integer_cell(n, kind)),
            _ => {
                return Err(Error::unsupported(
                    "numeric CAST from this value is not implemented",
                ));
            }
        };
        if !(min..=max).contains(&number) {
            return Err(range_error(kind, &display));
        }
        return Ok(integer_cell(number, kind));
    }
    let number = match value {
        Cell::Int(v) => v as f64,
        Cell::UInt(v) => v as f64,
        Cell::Float(v) => v,
        Cell::Text(v) => {
            let nonfinite = v.to_ascii_lowercase();
            // Go ParseFloat accepts hexadecimal floats and digit separators;
            // Rust's FromStr does not. Refuse these inputs until their grammar
            // and rounding are adapted instead of silently converting them to 0.
            if v.contains('_') || nonfinite.trim_start_matches(['+', '-']).starts_with("0x") {
                return Err(Error::unsupported(
                    "hexadecimal or separated floating CAST text is not implemented",
                ));
            }
            if matches!(
                nonfinite.trim_start_matches(['+', '-']),
                "inf" | "infinity" | "nan"
            ) {
                return Err(Error::unsupported(
                    "non-finite numeric CAST is not implemented",
                ));
            }
            // The fixed MO implementation uses ParseFloat on the whole text,
            // and maps parse errors (including overflow) to zero.
            if *kind == Kind::Float32 {
                v.parse::<f32>()
                    .ok()
                    .filter(|v| v.is_finite())
                    .map(f64::from)
                    .unwrap_or(0.0)
            } else {
                v.parse::<f64>()
                    .ok()
                    .filter(|v| v.is_finite())
                    .unwrap_or(0.0)
            }
        }
        Cell::Decimal(v) => v.parse::<f64>().map_err(|_| bad("invalid DECIMAL value"))?,
        _ => {
            return Err(Error::unsupported(
                "numeric CAST from this value is not implemented",
            ));
        }
    };
    if !number.is_finite() {
        return Err(Error::unsupported(
            "non-finite numeric CAST is not implemented",
        ));
    }
    if *kind == Kind::Float32 {
        let narrowed = number as f32;
        if !narrowed.is_finite() {
            return Err(Error::new(
                1690,
                "22001",
                format!("data out of range: data type float32, value '{number}'"),
            ));
        }
        Ok(Cell::Float(f64::from(narrowed)))
    } else {
        Ok(Cell::Float(number))
    }
}

fn integer_cell(value: i128, kind: &Kind) -> Cell {
    if *kind == Kind::Uint64 {
        Cell::UInt(value as u64)
    } else {
        Cell::Int(value as i64)
    }
}

// Older binaries cannot evaluate these expressions in persisted SQL views.
pub(crate) fn in_query(query: &Query) -> bool {
    struct Find;
    impl Visitor for Find {
        type Break = ();
        fn pre_visit_expr(&mut self, expr: &Expr) -> ControlFlow<()> {
            if matches!(expr, Expr::Cast {kind: CastKind::Cast, data_type, ..} if target(data_type).is_some() || matches!(data_type, DataType::Decimal(_) | DataType::Numeric(_) | DataType::Dec(_)))
            {
                ControlFlow::Break(())
            } else {
                ControlFlow::Continue(())
            }
        }
    }
    query.visit(&mut Find).is_break()
}
