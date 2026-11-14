//! String and byte-string type declarations, casts and assignment boundaries.
use crate::types::*;
use sqlparser::ast::{CharacterLength, DataType, Expr, Value};

pub(crate) fn target(data_type: &DataType, explicit: bool) -> Result<Option<Kind>> {
    let bounded = |length: u64, max: u64, name: &str| -> Result<usize> {
        if length > max {
            return Err(Error::new(
                1690,
                "22001",
                format!(
                    "data out of range: data type {name},  typeLen is over the Max{}Len: {max}",
                    if matches!(name, "binary" | "char") {
                        "Char"
                    } else {
                        "Varchar"
                    }
                ),
            ));
        }
        Ok(length as usize)
    };
    Ok(Some(match data_type {
        DataType::Binary(None) if explicit => Kind::Binary,
        DataType::Binary(length) => Kind::FixedBinary(bounded(length.unwrap_or(1), 255, "binary")?),
        DataType::Varbinary(length) => {
            Kind::Varbinary(bounded(length.unwrap_or(65535), 65535, "varbinary")?)
        }
        DataType::Blob(None) | DataType::TinyBlob | DataType::MediumBlob | DataType::LongBlob => {
            Kind::Blob
        }
        DataType::Text | DataType::TinyText | DataType::MediumText | DataType::LongText => {
            Kind::Text
        }
        // MO's CAST grammar normalizes CHAR without a display width to
        // VARCHAR; a declared CHAR column or explicit CHAR(1) stays fixed.
        DataType::Char(None) if explicit => Kind::Varchar(65535),
        DataType::Char(length) | DataType::Varchar(length) => {
            let fixed = matches!(data_type, DataType::Char(_));
            let n = match length {
                None => {
                    if fixed {
                        1
                    } else {
                        65535
                    }
                }
                Some(CharacterLength::IntegerLength { length, unit: None }) => *length,
                _ => {
                    return Err(Error::unsupported(
                        "string length units/MAX are not implemented",
                    ));
                }
            };
            let n = bounded(
                n,
                if fixed { 255 } else { 65535 },
                if fixed { "char" } else { "varchar" },
            )?;
            if fixed {
                Kind::Char(n)
            } else {
                Kind::Varchar(n)
            }
        }
        _ => return Ok(None),
    }))
}

pub(crate) fn validate(input: &Kind, target: Kind) -> Result<Kind> {
    if input.is_number()
        || input.is_text()
        || input.is_binary()
        || matches!(
            input,
            Kind::Bool | Kind::Date | Kind::DateTime(_) | Kind::Timestamp(_) | Kind::Time(_)
        )
    {
        Ok(target)
    } else {
        Err(Error::unsupported(
            "string CAST input type is not implemented",
        ))
    }
}

// Used by defaults/ALTER, whose value has no source expression. Query writes
// convert with the bound source type before reaching this assignment boundary.
pub(crate) fn assignment(value: Cell, target: &Kind) -> Result<Cell> {
    let input = match &value {
        Cell::Null | Cell::Text(_) => Kind::Text,
        Cell::Binary(_) => Kind::Binary,
        Cell::Int(_) => Kind::Int,
        Cell::UInt(_) => Kind::Uint64,
        Cell::Float(_) => Kind::Float,
        Cell::Decimal(_) => Kind::Decimal(65, 38),
        Cell::Date(_) => Kind::Date,
        Cell::DateTime(_) => Kind::DateTime(6),
        Cell::Timestamp(_) => Kind::Timestamp(6),
        Cell::Time(_) => Kind::Time(6),
        _ => {
            return Err(Error::unsupported(
                "string assignment input type is not implemented",
            ));
        }
    };
    convert(
        value,
        &input,
        target,
        &crate::time_zone::TimeZone::utc(),
        false,
    )
}

pub(crate) fn bytes(
    value: Cell,
    input: &Kind,
    zone: &crate::time_zone::TimeZone,
) -> Result<Option<Vec<u8>>> {
    crate::string_functions::expansion_bytes(value, input, zone)
}

// MO's VALUES literal path (SetInsertValueString) keeps numeric spelling and
// renders BOOL as 1/0. General expressions use the source type's normal cast.
pub(crate) fn insert_text(
    expr: &Expr,
    value: Cell,
    input: &Kind,
    target: &Kind,
    zone: &crate::time_zone::TimeZone,
) -> Result<Cell> {
    let literal = match expr {
        Expr::Value(Value::SingleQuotedString(value) | Value::DoubleQuotedString(value)) => {
            Some(value.clone())
        }
        Expr::Value(Value::Boolean(value)) => Some(u8::from(*value).to_string()),
        Expr::Value(Value::Number(value, _)) => Some(value.clone()),
        _ => None,
    };
    let Some(literal) = literal else {
        return convert_in(
            value,
            input,
            target,
            zone,
            false,
            AssignmentDiagnostic::Constant,
        );
    };
    // The caller has already evaluated/validated numeric literals, including
    // the shared decimal scale and finite-float bounds.
    convert(Cell::Text(literal.clone()), &Kind::Text, target, zone, false).map_err(|error| {
        if error.code != 1406 {
            return error;
        }
        let (name, width) = match target {
            Kind::Char(n) => ("CHAR", *n),
            Kind::Varchar(n) => ("VARCHAR", *n),
            _ => return error,
        };
        // FormatCastErrorForInsertValue trims brackets before shortening.
        let display = literal.trim_start_matches('[').trim_end_matches(']');
        let mut short = display.chars().take(100).collect::<String>();
        if display.chars().count() > 100 {
            short.push_str("...");
        }
        Error::new(
            20101,
            "HY000",
            format!(
                "internal error: Can't cast '{short}' to {name} type. Src length {} is larger than Dest length {width}",
                literal.len()
            ),
        )
    })
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum AssignmentDiagnostic {
    Plain,
    Constant,
    Column,
}

pub(crate) fn convert(
    value: Cell,
    input: &Kind,
    target: &Kind,
    zone: &crate::time_zone::TimeZone,
    explicit: bool,
) -> Result<Cell> {
    convert_in(
        value,
        input,
        target,
        zone,
        explicit,
        AssignmentDiagnostic::Plain,
    )
}

// Row-dependent vectors use MO's column diagnostic. Constants retain their
// separate conversion path; direct VALUES literals use SetInsertValueString.
pub(crate) fn convert_assignment(
    value: Cell,
    input: &Kind,
    target: &Kind,
    zone: &crate::time_zone::TimeZone,
    column: bool,
) -> Result<Cell> {
    convert_in(
        value,
        input,
        target,
        zone,
        false,
        if column {
            AssignmentDiagnostic::Column
        } else {
            AssignmentDiagnostic::Plain
        },
    )
}

fn convert_in(
    value: Cell,
    input: &Kind,
    target: &Kind,
    zone: &crate::time_zone::TimeZone,
    explicit: bool,
    diagnostic: AssignmentDiagnostic,
) -> Result<Cell> {
    let Some(mut bytes) = bytes(value, input, zone)? else {
        return Ok(Cell::Null);
    };
    if bytes.len() > MAX_RESULT {
        return Err(Error::resource("string conversion exceeds 4 MiB"));
    }
    if target.is_binary() {
        match target {
            Kind::FixedBinary(n) if explicit => bytes.resize(*n, 0),
            Kind::FixedBinary(n) | Kind::Varbinary(n) => {
                // MO's strToStr checks rune count, then pads by byte length.
                // Width zero skips both operations. Invalid UTF-8 counts once
                // per byte, as in Go's utf8.RuneCountInString.
                let count = bytes
                    .utf8_chunks()
                    .map(|c| c.valid().chars().count() + c.invalid().len())
                    .sum::<usize>();
                let overflow = if input.is_text() || input.is_binary() {
                    *n != 0 && count > *n
                } else {
                    // Numeric and temporal MO casts check rendered bytes even
                    // for width zero; BOOL only pads and never rejects width.
                    *input != Kind::Bool && bytes.len() > *n
                };
                if overflow {
                    return Err(Error::new(
                        1406,
                        "22001",
                        format!("binary value length {} exceeds {n} bytes", bytes.len()),
                    ));
                }
                if matches!(target, Kind::FixedBinary(_)) && bytes.len() < *n {
                    bytes.resize(*n, 0);
                }
            }
            _ => {}
        }
        return Ok(Cell::Binary(bytes));
    }
    if explicit {
        if let Kind::Char(n) | Kind::Varchar(n) = target {
            let count = bytes
                .utf8_chunks()
                .map(|c| c.valid().chars().count() + c.invalid().len())
                .sum::<usize>();
            // strToStr exempts TEXT only at wide CHAR/VARCHAR destinations;
            // narrow destinations use MO's column-cast diagnostic.
            let unchecked_text = *input == Kind::Text && *n >= 255;
            if !unchecked_text && *n != 0 && count > *n {
                let error = Error::new(
                    1406,
                    "22001",
                    format!("string value exceeds {n} characters"),
                );
                if *input == Kind::Text {
                    let text = String::from_utf8(bytes)
                        .map_err(|_| Error::unsupported("invalid UTF-8 TEXT value"))?;
                    return Err(assignment_overflow(
                        error,
                        &text,
                        input,
                        target,
                        AssignmentDiagnostic::Column,
                    ));
                }
                return Err(error);
            }
        }
        return Ok(crate::string_functions::byte_cell(bytes));
    }
    let text = String::from_utf8(bytes).map_err(|_| {
        Error::unsupported("non-UTF-8 conversion to a text column is not implemented")
    })?;
    if let Kind::Char(n) | Kind::Varchar(n) = target
        && *n != 0
        && text.chars().count() > *n
    {
        let error = Error::new(
            1406,
            "22001",
            format!("string value exceeds {n} characters"),
        );
        return Err(assignment_overflow(error, &text, input, target, diagnostic));
    }
    Ok(Cell::Text(text))
}

fn assignment_overflow(
    error: Error,
    value: &str,
    input: &Kind,
    target: &Kind,
    diagnostic: AssignmentDiagnostic,
) -> Error {
    if diagnostic == AssignmentDiagnostic::Plain {
        return error;
    }
    let input = match input {
        Kind::Text => "TEXT",
        Kind::Char(_) => "CHAR",
        Kind::Varchar(_) => "VARCHAR",
        Kind::Binary | Kind::FixedBinary(_) => "BINARY",
        Kind::Varbinary(_) => "VARBINARY",
        Kind::Blob => "BLOB",
        // Numeric/temporal casts have separate MO conversion owners.
        _ => return error,
    };
    let (target, width) = match target {
        Kind::Char(n) => ("CHAR", n),
        Kind::Varchar(n) => ("VARCHAR", n),
        _ => return error,
    };
    let message = if diagnostic == AssignmentDiagnostic::Column {
        format!(
            "Can't cast column from {input} type to {target} type because of one or more values in that column."
        )
    } else {
        let display = value.trim_start_matches('[').trim_end_matches(']');
        let mut short = display.chars().take(100).collect::<String>();
        if display.chars().count() > 100 {
            short.push_str("...");
        }
        format!("Can't cast '{short}' from {input} type to {target} type.")
    };
    Error::new(
        20101,
        "HY000",
        format!(
            "internal error: {message} Src length {} is larger than Dest length {width}",
            value.len()
        ),
    )
}
