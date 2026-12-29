use crate::types::*;
use fhex::FromHex;

pub(crate) const MAX_DIMENSION: usize = 4096;

fn invalid(message: &str) -> Error {
    Error::new(1366, "22018", message)
}

use crate::numeric_cast::normalize_hex_float;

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
    if elements.split(',').count() > MAX_DIMENSION {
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
                let number = normalize_hex_float(element).ok_or_else(invalid_element)?;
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
    if values.len() > MAX_DIMENSION || !values.iter().all(|v| v.is_finite()) {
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
    if let Cell::Int(value) = cell {
        return Ok(value);
    }
    // SUBVECTOR binds both indices as INT64. Going through f64 loses the
    // upper boundary and accepts numeric text that an integer CAST rejects.
    match crate::numeric_cast::cast(cell, &Kind::Int)? {
        Cell::Int(value) => Ok(value),
        _ => Err(invalid("invalid vector slice index")),
    }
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

pub(crate) fn to_bytes(value: Cell) -> Option<Vec<u8>> {
    match value {
        Cell::Vector(v) => Some(v.into_iter().flat_map(f32::to_le_bytes).collect()),
        Cell::Vector64(v) => Some(v.into_iter().flat_map(f64::to_le_bytes).collect()),
        _ => None,
    }
}

// Implicit BLOB conversion uses packed little-endian IEEE elements. SQL text
// literals follow the vector parser even when their bytes look like floats.
pub(crate) fn from_blob(bytes: &[u8], kind: &Kind) -> Result<Cell> {
    if bytes.is_empty() {
        return Ok(Cell::Null);
    }
    let (dimension, width) = match kind {
        Kind::Vector(n) => (*n, 4),
        Kind::Vector64(n) => (*n, 8),
        _ => return Err(invalid("expected a vector type")),
    };
    let actual = bytes.len() / width;
    if actual != dimension {
        return Err(dimension_error(dimension, actual));
    }
    if !bytes.len().is_multiple_of(width) {
        return Err(invalid("incomplete binary vector element"));
    }
    match kind {
        Kind::Vector(_) => {
            let values: Vec<_> = bytes
                .as_chunks::<4>()
                .0
                .iter()
                .copied()
                .map(f32::from_le_bytes)
                .collect();
            if values.iter().all(|v| v.is_finite()) {
                return Ok(Cell::Vector(values));
            }
        }
        _ => {
            let values: Vec<_> = bytes
                .as_chunks::<8>()
                .0
                .iter()
                .copied()
                .map(f64::from_le_bytes)
                .collect();
            if values.iter().all(|v| v.is_finite()) {
                return Ok(Cell::Vector64(values));
            }
        }
    }
    Err(invalid("non-finite binary vector element"))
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

// MO keeps VECF32 subtraction, accumulation and the square root result in f32.
/// Borrow native column elements. A mixed-precision product can require
/// narrowing the double operand even for the scaled cosine correction.
#[derive(Clone, Copy)]
pub(crate) enum VectorView<'a> {
    Single(&'a [f32]),
    Double(&'a [f64]),
    Narrowed(&'a [f64]),
    Key(&'a [u64]),
}

impl VectorView<'_> {
    pub(crate) fn len(self) -> usize {
        match self {
            Self::Single(v) => v.len(),
            Self::Double(v) | Self::Narrowed(v) => v.len(),
            Self::Key(v) => v.len(),
        }
    }

    pub(crate) fn at(self, i: usize) -> f64 {
        match self {
            Self::Single(v) => f64::from(v[i]),
            Self::Double(v) => v[i],
            Self::Narrowed(v) => f64::from(v[i] as f32),
            Self::Key(v) => f64::from_bits(v[i]),
        }
    }

    pub(crate) fn iter(self) -> impl Iterator<Item = f64> {
        (0..self.len()).map(move |i| self.at(i))
    }

    // SQL equality treats signed zeros alike. With finite elements,
    // widening f32 before taking its bits is exact and collision free.
    pub(crate) fn canonical_bits(self) -> impl Iterator<Item = u64> {
        self.iter().map(|n| if n == 0.0 { 0 } else { n.to_bits() })
    }

    pub(crate) fn validated(self, wide: bool) -> Result<Self> {
        let view = match self {
            Self::Double(v) if !wide => Self::Narrowed(v),
            v => v,
        };
        if view.len() > MAX_DIMENSION || !view.iter().all(f64::is_finite) {
            return Err(invalid("invalid vector dimension or non-finite element"));
        }
        Ok(view)
    }
}

pub(crate) fn l2_distance_values(a: &[f64], b: &[f64], wide: bool, squared: bool) -> f64 {
    distance_views(VectorView::Double(a), VectorView::Double(b), wide, squared)
}

pub(crate) fn distance_views(
    a: VectorView<'_>,
    b: VectorView<'_>,
    wide: bool,
    squared: bool,
) -> f64 {
    if wide {
        let mut sum = 0.0;
        let mut i = 0;
        while i + 8 <= a.len() {
            let d = |j| a.at(i + j) - b.at(i + j);
            sum += (d(0) * d(0) + d(1) * d(1))
                + (d(2) * d(2) + d(3) * d(3))
                + (d(4) * d(4) + d(5) * d(5))
                + (d(6) * d(6) + d(7) * d(7));
            i += 8;
        }
        while i < a.len() {
            let d = a.at(i) - b.at(i);
            sum += d * d;
            i += 1;
        }
        if squared { sum } else { sum.sqrt() }
    } else {
        let mut sum = 0.0f32;
        let mut i = 0;
        while i + 8 <= a.len() {
            let d = |j| (a.at(i + j) - b.at(i + j)) as f32;
            sum += (d(0) * d(0) + d(1) * d(1))
                + (d(2) * d(2) + d(3) * d(3))
                + (d(4) * d(4) + d(5) * d(5))
                + (d(6) * d(6) + d(7) * d(7));
            i += 8;
        }
        while i < a.len() {
            let d = (a.at(i) - b.at(i)) as f32;
            sum += d * d;
            i += 1;
        }
        if squared {
            f64::from(sum)
        } else {
            f64::from(sum.sqrt())
        }
    }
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
