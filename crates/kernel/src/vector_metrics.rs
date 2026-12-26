use crate::types::{Cell, Error, Result};
use crate::vector::decode;

pub(crate) fn is_metric(name: &str) -> bool {
    matches!(
        name,
        "summation"
            | "l1_norm"
            | "l2_norm"
            | "inner_product"
            | "cosine_similarity"
            | "cosine_distance"
            | "normalize_l2"
    )
}

// MO accumulates scalar vector products in the input type and groups the
// products by eight (inner product) or four (cosine). Keep those operations
// in that type instead of widening f32 inputs before every multiplication.
macro_rules! metric_arithmetic {
    ($dot:ident, $cosine:ident, $l1:ident, $l2:ident, $t:ty) => {
        fn $dot(a: &[f64], b: &[f64]) -> f64 {
            let mut sum: $t = 0.0;
            let mut i = 0;
            while i + 8 <= a.len() {
                let product = |j: usize| (a[j] as $t) * (b[j] as $t);
                sum += product(i)
                    + product(i + 1)
                    + product(i + 2)
                    + product(i + 3)
                    + product(i + 4)
                    + product(i + 5)
                    + product(i + 6)
                    + product(i + 7);
                i += 8;
            }
            while i < a.len() {
                sum += (a[i] as $t) * (b[i] as $t);
                i += 1;
            }
            f64::from(-sum)
        }

        fn $cosine(a: &[f64], b: &[f64]) -> (f64, f64, f64) {
            let (mut dot, mut aa, mut bb): ($t, $t, $t) = (0.0, 0.0, 0.0);
            let mut i = 0;
            while i + 4 <= a.len() {
                let product = |x: &[f64], y: &[f64], j: usize| (x[j] as $t) * (y[j] as $t);
                let group = |x: &[f64], y: &[f64]| {
                    product(x, y, i)
                        + product(x, y, i + 1)
                        + product(x, y, i + 2)
                        + product(x, y, i + 3)
                };
                dot += group(a, b);
                aa += group(a, a);
                bb += group(b, b);
                i += 4;
            }
            while i < a.len() {
                let x = a[i] as $t;
                let y = b[i] as $t;
                dot += x * y;
                aa += x * x;
                bb += y * y;
                i += 1;
            }
            (f64::from(dot), f64::from(aa), f64::from(bb))
        }

        fn $l1(values: &[f64]) -> f64 {
            let mut sum: $t = 0.0;
            for value in values {
                sum += (*value as $t).abs();
            }
            f64::from(sum)
        }

        fn $l2(values: &[f64]) -> f64 {
            let mut scale: $t = 0.0;
            let mut squares: $t = 1.0;
            for value in values {
                let value = (*value as $t).abs();
                if value == 0.0 {
                    continue;
                }
                if scale < value {
                    let ratio = scale / value;
                    squares = 1.0 + squares * ratio * ratio;
                    scale = value;
                } else {
                    let ratio = value / scale;
                    squares += ratio * ratio;
                }
            }
            f64::from(scale * squares.sqrt())
        }
    };
}
metric_arithmetic!(dot32, cosine32, l1_32, l2_32, f32);
metric_arithmetic!(dot64, cosine64, l1_64, l2_64, f64);

fn finite(value: f64) -> Result<f64> {
    if value.is_finite() {
        Ok(value)
    } else {
        Err(Error::new(1264, "22003", "vector metric overflow"))
    }
}

pub(crate) fn unary(name: &str, cell: Cell) -> Result<f64> {
    let wide = matches!(cell, Cell::Vector64(_));
    let values = decode(cell, wide)?;
    let value = match (name, wide) {
        ("summation", _) if values.is_empty() => 0.0,
        ("summation", _) => values.iter().sum(),
        ("l1_norm", false) => l1_32(&values),
        ("l1_norm", true) => l1_64(&values),
        ("l2_norm", false) => l2_32(&values),
        ("l2_norm", true) => l2_64(&values),
        _ => unreachable!(),
    };
    finite(value)
}

pub(crate) fn normalize(cell: Cell) -> Result<Cell> {
    let wide = matches!(cell, Cell::Vector64(_));
    let mut values = decode(cell, wide)?;
    let squares = finite(values.iter().map(|v| v * v).sum())?;
    let norm = squares.sqrt();
    if norm != 0.0 {
        for value in &mut values {
            *value /= norm;
        }
    }
    Ok(if wide {
        Cell::Vector64(values)
    } else {
        Cell::Vector(values.into_iter().map(|value| value as f32).collect())
    })
}

pub(crate) fn binary(name: &str, a: Cell, b: Cell) -> Result<f64> {
    let wide = !matches!(a, Cell::Vector(_))
        && !matches!(b, Cell::Vector(_))
        && (matches!(a, Cell::Vector64(_)) || matches!(b, Cell::Vector64(_)));
    let a = decode(a, wide)?;
    let b = decode(b, wide)?;
    if a.len() != b.len() {
        return Err(Error::new(
            20101,
            "HY000",
            "internal error: vector dimension not matched",
        ));
    }
    if name == "inner_product" {
        return finite(if wide { dot64(&a, &b) } else { dot32(&a, &b) });
    }
    cosine(&a, &b, wide, name == "cosine_distance")
}

pub(crate) fn max_abs(values: &[f64]) -> f64 {
    values.iter().fold(0.0, |max, x| max.max(x.abs()))
}

// Inputs are finite, decoded at column precision and dimension-checked by the caller.
pub(crate) fn cosine(a: &[f64], b: &[f64], wide: bool, distance: bool) -> Result<f64> {
    if a.is_empty() {
        return Ok(0.0);
    }
    let (mut dot, aa, bb) = if wide { cosine64(a, b) } else { cosine32(a, b) };
    let mut denominator = aa.sqrt() * bb.sqrt();
    // Subnormal sums can lose direction even if they haven't rounded to zero.
    let min = if wide {
        f64::MIN_POSITIVE
    } else {
        f64::from(f32::MIN_POSITIVE)
    };
    if !dot.is_finite() || !denominator.is_finite() || aa < min || bb < min {
        let (left, right) = (max_abs(a), max_abs(b));
        if left == 0.0 || right == 0.0 {
            denominator = 0.0;
        } else {
            // Divide directly: the reciprocal of a subnormal can overflow.
            let (mut xx, mut yy) = (0.0, 0.0);
            dot = 0.0;
            for (&x, &y) in a.iter().zip(b) {
                let (x, y) = (x / left, y / right);
                dot += x * y;
                xx += x * x;
                yy += y * y;
            }
            denominator = xx.sqrt() * yy.sqrt();
        }
    }
    if denominator == 0.0 {
        return if distance {
            Ok(1.0)
        } else {
            Err(Error::new(
                20101,
                "HY000",
                "internal error: cosine similarity: one of the vector is zero",
            ))
        };
    }
    let similarity = (finite(dot)? / denominator).clamp(-1.0, 1.0);
    let value = if distance {
        1.0 - similarity
    } else {
        similarity
    };
    let value = if wide { value } else { f64::from(value as f32) };
    // MO snaps similarities sufficiently close to ±1 after an f32 cast.
    if !distance && (value as f32).abs() == 1.0 {
        Ok(value.signum())
    } else {
        finite(value)
    }
}
