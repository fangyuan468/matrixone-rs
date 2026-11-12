//! Bounded string operations shared by scalar expressions and predicates.
use crate::types::*;
use sqlparser::ast::{Expr, Query, Visit, Visitor};
use std::ops::ControlFlow;

pub(crate) fn is_string_function(name: &str) -> bool {
    matches!(
        name.to_ascii_lowercase().as_str(),
        "length"
            | "octet_length"
            | "char_length"
            | "lengthutf8"
            | "concat"
            | "concat_ws"
            | "ltrim"
            | "rtrim"
            | "reverse"
            | "upper"
            | "to_upper"
            | "ucase"
            | "lower"
            | "to_lower"
            | "lcase"
            | "substring"
            | "substr"
            | "mid"
            | "left"
            | "right"
    )
}

fn valid_arity(name: &str, count: usize) -> bool {
    match name {
        "length" | "octet_length" | "char_length" | "lengthutf8" | "ltrim" | "rtrim"
        | "reverse" | "upper" | "to_upper" | "ucase" | "lower" | "to_lower" | "lcase" => count == 1,
        "concat" | "concat_ws" => count >= 2,
        "substring" | "substr" | "mid" => (2..=3).contains(&count),
        "left" | "right" => count == 2,
        _ => false,
    }
}

pub(crate) fn substring_args<'a>(
    expr: &'a Expr,
    from: Option<&'a Expr>,
    length: Option<&'a Expr>,
) -> Result<Vec<&'a Expr>> {
    let mut values = vec![expr];
    if let Some(from) = from {
        values.push(from);
    } else if length.is_some() {
        return Err(Error::unsupported(
            "substring without a starting position is not implemented",
        ));
    }
    if let Some(length) = length {
        values.push(length);
    }
    Ok(values)
}

// Views persist their SQL. Reject new functions until the storage format has a
// reader gate for them, including functions nested in predicates and ordering.
pub(crate) fn in_query(query: &Query) -> bool {
    struct Find(bool);
    impl Visitor for Find {
        type Break = ();
        fn pre_visit_expr(&mut self, expr: &Expr) -> ControlFlow<()> {
            if matches!(expr, Expr::Substring { .. })
                || matches!(expr, Expr::Function(function) if is_string_function(&function.name.to_string()))
            {
                self.0 = true;
                return ControlFlow::Break(());
            }
            ControlFlow::Continue(())
        }
    }
    let mut find = Find(false);
    let _ = query.visit(&mut find);
    find.0
}

pub(crate) fn validate(name: &str, values: &[&Expr], kinds: &[Kind]) -> Result<Kind> {
    if !valid_arity(name, values.len()) {
        let labels = values
            .iter()
            .zip(kinds)
            .map(|(expr, kind)| crate::vector_ops::type_name(kind, expr))
            .collect::<Vec<_>>()
            .join(" ");
        return Err(Error::new(
            20203,
            "HY000",
            format!("invalid argument function {name}, bad value [{labels}]"),
        ));
    }
    let slicing = matches!(name, "substring" | "substr" | "mid" | "left" | "right");
    let strings = if slicing { &kinds[..1] } else { kinds };
    if strings.iter().any(|kind| {
        !kind.is_integer()
            && !matches!(
                kind,
                Kind::Bool | Kind::Text | Kind::Char(_) | Kind::Varchar(_) | Kind::Date
            )
    }) {
        return Err(Error::unsupported(
            "string function conversion for this type is not implemented",
        ));
    }
    if slicing
        && kinds[1..].iter().any(|kind| {
            !kind.is_integer()
                && !matches!(
                    kind,
                    Kind::Bool
                        | Kind::Text
                        | Kind::Char(_)
                        | Kind::Varchar(_)
                        | Kind::Float
                        | Kind::Float32
                )
        })
    {
        return Err(Error::unsupported(
            "string slice index conversion for this type is not implemented",
        ));
    }
    Ok(match name {
        "length" | "octet_length" => Kind::Int,
        "char_length" | "lengthutf8" => Kind::Uint64,
        _ => Kind::Varchar(65535),
    })
}

fn text(value: Cell) -> Result<Option<String>> {
    match value {
        Cell::Null => Ok(None),
        Cell::Text(value) | Cell::Date(value) => Ok(Some(value)),
        Cell::Int(value) => Ok(Some(value.to_string())),
        Cell::UInt(value) => Ok(Some(value.to_string())),
        _ => Err(Error::unsupported(
            "string function conversion for this type is not implemented",
        )),
    }
}

fn append(result: &mut String, value: &str) -> Result<()> {
    if result
        .len()
        .checked_add(value.len())
        .is_none_or(|n| n > MAX_RESULT)
    {
        return Err(Error::resource("string expression exceeds 4 MiB"));
    }
    result.push_str(value);
    Ok(())
}

fn slice_index(value: Cell) -> Result<Option<i64>> {
    let out_of_range = |value: &str| {
        Error::new(
            1690,
            "22001",
            format!("data out of range: data type int64, value '{value}'"),
        )
    };
    match value {
        Cell::Null => Ok(None),
        Cell::Int(value) => Ok(Some(value)),
        Cell::UInt(value) => i64::try_from(value)
            .map(Some)
            .map_err(|_| out_of_range(&value.to_string())),
        Cell::Float(value) => {
            let rounded = value.round();
            if !rounded.is_finite() || rounded < i64::MIN as f64 || rounded >= -(i64::MIN as f64) {
                return Err(out_of_range(&value.to_string()));
            }
            Ok(Some(rounded as i64))
        }
        Cell::Text(value) => {
            let value = value.trim();
            let result = if let Some(hex) = value
                .strip_prefix("0x")
                .or_else(|| value.strip_prefix("0X"))
            {
                i64::from_str_radix(hex, 16)
            } else {
                value.parse::<i64>()
            };
            result.map(Some).map_err(|error| match error.kind() {
                std::num::IntErrorKind::PosOverflow | std::num::IntErrorKind::NegOverflow => {
                    out_of_range(value)
                }
                _ => Error::new(
                    20203,
                    "HY000",
                    format!("invalid argument cast to int, bad value {value}"),
                ),
            })
        }
        _ => Err(Error::unsupported(
            "string slice index conversion for this type is not implemented",
        )),
    }
}

fn slice(value: &str, start: i64, length: Option<i64>) -> &str {
    let count = value.chars().count();
    let offset = if start > 0 {
        usize::try_from(start - 1).ok().filter(|n| *n < count)
    } else if start < 0 {
        usize::try_from(start.unsigned_abs())
            .ok()
            .filter(|n| *n <= count)
            .map(|n| count - n)
    } else {
        None
    };
    let Some(offset) = offset else { return "" };
    let take = match length {
        Some(n) if n <= 0 => 0,
        Some(n) => usize::try_from(n).unwrap_or(usize::MAX).min(count - offset),
        None => count - offset,
    };
    let first = value
        .char_indices()
        .nth(offset)
        .map_or(value.len(), |(i, _)| i);
    let last = value[first..]
        .char_indices()
        .nth(take)
        .map_or(value.len(), |(i, _)| first + i);
    &value[first..last]
}

// The pinned Unicode 15 data also contains full mappings. Go's unicode.ToUpper
// uses a simple, one-codepoint mapping; some Greek characters have a simple
// uppercase in the titlecase slot even when their full uppercase expands.
fn simple_upper(c: char) -> char {
    let upper = unicode_case_mapping::to_uppercase(c);
    let mapped = if upper[0] == 0 {
        0
    } else if upper[1] == 0 {
        upper[0]
    } else {
        let title = unicode_case_mapping::to_titlecase(c);
        if title[1] == 0 { title[0] } else { 0 }
    };
    char::from_u32(mapped).filter(|c| *c != '\0').unwrap_or(c)
}

fn simple_lower(c: char) -> char {
    let lower = unicode_case_mapping::to_lowercase(c)[0];
    char::from_u32(lower).filter(|c| *c != '\0').unwrap_or(c)
}

pub(crate) fn evaluate<'a, F>(name: &str, values: &[&'a Expr], mut eval: F) -> Result<Cell>
where
    F: FnMut(&'a Expr) -> Result<Cell>,
{
    if !valid_arity(name, values.len()) {
        return Err(bad("invalid string function arguments"));
    }
    if matches!(
        name,
        "length" | "octet_length" | "char_length" | "lengthutf8"
    ) {
        let Some(value) = text(eval(values[0])?)? else {
            return Ok(Cell::Null);
        };
        return Ok(if matches!(name, "length" | "octet_length") {
            Cell::Int(value.len() as i64)
        } else {
            Cell::UInt(value.chars().count() as u64)
        });
    }
    if matches!(name, "substring" | "substr" | "mid" | "left" | "right") {
        let value = text(eval(values[0])?)?;
        let index = slice_index(eval(values[1])?)?;
        let length = if values.len() == 3 {
            Some(slice_index(eval(values[2])?)?)
        } else {
            None
        };
        let (Some(value), Some(index)) = (value, index) else {
            return Ok(Cell::Null);
        };
        if length == Some(None) {
            return Ok(Cell::Null);
        }
        let length = length.flatten();
        let part = match name {
            "left" => slice(&value, 1, Some(index)),
            "right" if index <= 0 => "",
            "right" if usize::try_from(index).unwrap_or(usize::MAX) >= value.chars().count() => {
                &value
            }
            "right" => slice(&value, -index, None),
            _ => slice(&value, index, length),
        };
        let mut result = String::new();
        append(&mut result, part)?;
        return Ok(Cell::Text(result));
    }
    if matches!(
        name,
        "ltrim"
            | "rtrim"
            | "reverse"
            | "upper"
            | "to_upper"
            | "ucase"
            | "lower"
            | "to_lower"
            | "lcase"
    ) {
        let Some(value) = text(eval(values[0])?)? else {
            return Ok(Cell::Null);
        };
        let mut result = String::new();
        match name {
            "ltrim" => append(&mut result, value.trim_start_matches(' '))?,
            "rtrim" => append(&mut result, value.trim_end_matches(' '))?,
            "reverse" => {
                for c in value.chars().rev() {
                    append(&mut result, c.encode_utf8(&mut [0; 4]))?;
                }
            }
            _ => {
                let upper = matches!(name, "upper" | "to_upper" | "ucase");
                for c in value.chars() {
                    let mapped = if upper {
                        simple_upper(c)
                    } else {
                        simple_lower(c)
                    };
                    append(&mut result, mapped.encode_utf8(&mut [0; 4]))?;
                }
            }
        }
        return Ok(Cell::Text(result));
    }
    let (separator, inputs) = if name == "concat_ws" {
        let Some(separator) = text(eval(values[0])?)? else {
            return Ok(Cell::Null);
        };
        (Some(separator), &values[1..])
    } else {
        (None, values)
    };
    let mut result = String::new();
    let mut found = false;
    for input in inputs {
        let Some(value) = text(eval(input)?)? else {
            if separator.is_none() {
                return Ok(Cell::Null);
            }
            continue;
        };
        if found && let Some(separator) = &separator {
            append(&mut result, separator)?;
        }
        append(&mut result, &value)?;
        found = true;
    }
    if found {
        Ok(Cell::Text(result))
    } else {
        Ok(Cell::Null)
    }
}
