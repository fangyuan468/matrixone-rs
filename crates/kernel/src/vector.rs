use crate::types::*;
use fhex::FromHex;

fn invalid(message: &str) -> Error {
    Error::new(1366, "22018", message)
}

// Go permits one underscore after the base prefix or between digits, and
// saturates the parsed exponent as it grows. Validate before calling fhex,
// which otherwise accepts a wider grammar and rejects very large exponents.
fn normalize_hex(input: &str) -> Option<String> {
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

fn literal_values(text: &str, wide: bool) -> Result<Vec<f64>> {
    let compact = text.contains(' ').then(|| text.replace(' ', ""));
    let compact = compact.as_deref().unwrap_or(text);
    if !compact.starts_with('[') || !compact.ends_with(']') || compact.len() == 2 {
        return Err(Error::new(
            20101,
            "HY000",
            format!("internal error: malformed vector input: {text}"),
        ));
    }
    let elements = &compact[1..compact.len() - 1];
    if elements.split(',').count() > 4096 {
        return Err(invalid("invalid vector dimension or non-finite element"));
    }
    elements
        .split(',')
        .map(|element| {
            let invalid_element = || {
                Error::new(
                    20101,
                    "HY000",
                    format!(
                        "internal error: error while casting {element} to {}",
                        if wide { "DOUBLE" } else { "FLOAT" }
                    ),
                )
            };
            let unsigned = element.trim_start_matches(['+', '-']);
            let value = if unsigned.starts_with("0x") || unsigned.starts_with("0X") {
                let number = normalize_hex(element).ok_or_else(invalid_element)?;
                if wide {
                    f64::from_hex(&number).ok_or_else(invalid_element)?
                } else {
                    f64::from(f32::from_hex(&number).ok_or_else(invalid_element)?)
                }
            } else {
                // Decimal underscores must occur between digits.
                let bytes = element.as_bytes();
                if bytes.iter().enumerate().any(|(i, b)| {
                    *b == b'_'
                        && (i == 0
                            || i + 1 == bytes.len()
                            || !bytes[i - 1].is_ascii_digit()
                            || !bytes[i + 1].is_ascii_digit())
                }) {
                    return Err(invalid_element());
                }
                let number = element.contains('_').then(|| element.replace('_', ""));
                let number = number.as_deref().unwrap_or(element);
                if wide {
                    number.parse::<f64>().map_err(|_| invalid_element())?
                } else {
                    f64::from(number.parse::<f32>().map_err(|_| invalid_element())?)
                }
            };
            if !value.is_finite() {
                return Err(invalid_element());
            }
            Ok(value)
        })
        .collect()
}

pub(crate) fn dimension_error(expected: usize, actual: usize) -> Error {
    Error::new(
        20301,
        "HY000",
        format!(
            "invalid input: expected vector dimension {expected} != actual dimension {actual}."
        ),
    )
}

// f32 values are rounded at their type boundary, then widened exactly for
// accumulation. Text adopts the typed operand's precision (f32 if neither is typed).
pub(crate) fn decode(cell: Cell, wide: bool) -> Result<Vec<f64>> {
    let mut values: Vec<f64> = match cell {
        Cell::Vector(v) => v.into_iter().map(f64::from).collect(),
        Cell::Vector64(v) => v,
        Cell::Text(s) => literal_values(&s, wide)?,
        _ => return Err(invalid("expected a vector")),
    };
    if !wide {
        for value in &mut values {
            *value = f64::from(*value as f32);
        }
    }
    if values.len() > 4096 || !values.iter().all(|v| v.is_finite()) {
        return Err(invalid("invalid vector dimension or non-finite element"));
    }
    Ok(values)
}

// MO checks literal dimensions at the column boundary but accepts typed vector
// expressions of a different length. Keep the value precision of the column.
pub(crate) fn coerce(cell: Cell, kind: &Kind) -> Result<Cell> {
    if !matches!(cell, Cell::Vector(_) | Cell::Vector64(_)) {
        return cast(cell, kind);
    }
    let wide = matches!(kind, Kind::Vector64(_));
    let values = decode(cell, wide)?;
    Ok(if wide {
        Cell::Vector64(values)
    } else {
        Cell::Vector(values.into_iter().map(|v| v as f32).collect())
    })
}

pub(crate) fn slice(cell: Cell, start: i64, length: Option<i64>) -> Result<Cell> {
    let wide = matches!(cell, Cell::Vector64(_));
    let values = decode(cell, wide)?;
    let count = values.len();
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
    let result = if let Some(offset) = offset {
        let take = match length {
            Some(n) if n <= 0 => 0,
            Some(n) => usize::try_from(n).unwrap_or(usize::MAX).min(count - offset),
            None => count - offset,
        };
        values[offset..offset + take].to_vec()
    } else {
        Vec::new()
    };
    Ok(if wide {
        Cell::Vector64(result)
    } else {
        Cell::Vector(result.into_iter().map(|v| v as f32).collect())
    })
}

pub(crate) fn index(cell: Cell) -> Result<i64> {
    let value = match cell {
        Cell::Int(value) => return Ok(value),
        Cell::Float(value) => value,
        Cell::Text(value) => value
            .parse::<f64>()
            .map_err(|_| invalid("invalid vector slice index"))?,
        _ => return Err(invalid("invalid vector slice index")),
    };
    let rounded = value.round();
    if !rounded.is_finite() || rounded < i64::MIN as f64 || rounded >= -(i64::MIN as f64) {
        return Err(Error::new(1264, "22003", "vector slice index out of range"));
    }
    Ok(rounded as i64)
}

pub(crate) fn cast(cell: Cell, kind: &Kind) -> Result<Cell> {
    if cell == Cell::Null {
        return Ok(Cell::Null);
    }
    let (dim, wide) = match kind {
        Kind::Vector(dim) => (*dim, false),
        Kind::Vector64(dim) => (*dim, true),
        _ => return Err(Error::unsupported("expected a vector type")),
    };
    let values = decode(cell, wide)?;
    if values.len() != dim {
        return Err(dimension_error(dim, values.len()));
    }
    Ok(if wide {
        Cell::Vector64(values)
    } else {
        Cell::Vector(values.into_iter().map(|v| v as f32).collect())
    })
}

pub(crate) fn dimensions(cell: Cell) -> Result<i64> {
    let wide = matches!(cell, Cell::Vector64(_));
    Ok(decode(cell, wide)?.len() as i64)
}

// The MO vector operation retains negative zero rather than calling IEEE abs.
pub(crate) fn abs(cell: Cell) -> Result<Cell> {
    match cell {
        Cell::Vector(values) => Ok(Cell::Vector(
            values
                .into_iter()
                .map(|v| if v < 0.0 { -v } else { v })
                .collect(),
        )),
        Cell::Vector64(values) => Ok(Cell::Vector64(
            values
                .into_iter()
                .map(|v| if v < 0.0 { -v } else { v })
                .collect(),
        )),
        _ => Err(Error::unsupported("expected a vector")),
    }
}

pub(crate) fn sqrt(cell: Cell) -> Result<Cell> {
    if !matches!(cell, Cell::Vector(_) | Cell::Vector64(_)) {
        return Err(Error::unsupported("expected a vector"));
    }
    let values = decode(cell, true)?;
    if values.iter().any(|v| *v < 0.0) {
        return Ok(Cell::Null);
    }
    Ok(Cell::Vector64(values.into_iter().map(f64::sqrt).collect()))
}

pub(crate) fn distance(a: Cell, b: Cell, squared: bool) -> Result<f64> {
    let wide = matches!(a, Cell::Vector64(_)) || matches!(b, Cell::Vector64(_));
    let a = decode(a, wide)?;
    let b = decode(b, wide)?;
    if a.len() != b.len() {
        return Err(Error::new(
            20101,
            "HY000",
            "internal error: vector dimension not matched",
        ));
    }
    if a.is_empty() {
        return Ok(0.0);
    }
    let sum: f64 = a.iter().zip(&b).map(|(a, b)| (a - b).powi(2)).sum();
    // JSON cannot represent infinity: reject overflow rather than serialize NULL.
    if !sum.is_finite() {
        return Err(Error::new(1264, "22003", "vector distance overflow"));
    }
    Ok(if squared { sum } else { sum.sqrt() })
}

#[cfg(test)]
mod hex_oracle_test {
    use super::literal_values;
    use std::process::Command;

    // Run explicitly: this test needs the Go toolchain and checks 100k inputs.
    #[test]
    #[ignore = "numerical differential test against Go strconv.ParseFloat"]
    fn vector_hex_matches_go() {
        let output = Command::new("go")
            .args(["run", "../../scripts/vector_hex_oracle.go"])
            .current_dir(env!("CARGO_MANIFEST_DIR"))
            .output()
            .expect("run the Go numerical oracle");
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let rows = std::str::from_utf8(&output.stdout).unwrap();
        let mut count = 0;
        for row in rows.lines() {
            let mut fields = row.split('\t');
            let input = fields.next().unwrap();
            let expected32 = fields.next().unwrap();
            let expected64 = fields.next().unwrap();
            assert!(fields.next().is_none());
            let text = format!("[{input}]");
            let actual32 = literal_values(&text, false)
                .map(|v| format!("{:08x}", (v[0] as f32).to_bits()))
                .unwrap_or_else(|_| "error".into());
            let actual64 = literal_values(&text, true)
                .map(|v| format!("{:016x}", v[0].to_bits()))
                .unwrap_or_else(|_| "error".into());
            assert_eq!(
                (actual32.as_str(), actual64.as_str()),
                (expected32, expected64),
                "{input}"
            );
            count += 1;
        }
        assert!(count >= 100_000);
        eprintln!("{count} hexadecimal inputs matched Go");
    }
}
