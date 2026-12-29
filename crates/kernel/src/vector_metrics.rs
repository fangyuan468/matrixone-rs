use crate::types::{Cell, Error, Result};
use crate::vector::{VectorView, decode};

pub(crate) fn is_metric(name: &str) -> bool {
    matches!(name, "normalize_l2")
        || matches!(
            Metric::parse(name),
            Some(Metric::Sum | Metric::L1 | Metric::L2 | Metric::Product | Metric::Cosine { .. })
        )
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Metric {
    Dimensions,
    Sum,
    L1,
    L2,
    Product,
    Cosine { distance: bool },
    Distance { squared: bool },
}

impl Metric {
    pub(crate) fn parse(name: &str) -> Option<Self> {
        Some(match name {
            "vector_dims" => Self::Dimensions,
            "summation" => Self::Sum,
            "l1_norm" => Self::L1,
            "l2_norm" => Self::L2,
            "inner_product" => Self::Product,
            "cosine_similarity" | "cosine_distance" => Self::Cosine {
                distance: name == "cosine_distance",
            },
            "l2_distance" | "l2_distance_sq" => Self::Distance {
                squared: name == "l2_distance_sq",
            },
            _ => return None,
        })
    }

    pub(crate) fn arity(self) -> usize {
        match self {
            Self::Dimensions | Self::Sum | Self::L1 | Self::L2 => 1,
            Self::Product | Self::Cosine { .. } | Self::Distance { .. } => 2,
        }
    }

    pub(crate) fn wide(self, has_single: bool, has_double: bool) -> bool {
        has_double && (!has_single || matches!(self, Self::Distance { .. }))
    }

    pub(crate) fn eval_cells(self, a: Cell, b: Option<Cell>) -> Result<Cell> {
        if a == Cell::Null || b == Some(Cell::Null) {
            return Ok(Cell::Null);
        }
        let wide = self.wide(
            matches!(a, Cell::Vector(_)) || matches!(b, Some(Cell::Vector(_))),
            matches!(a, Cell::Vector64(_)) || matches!(b, Some(Cell::Vector64(_))),
        );
        let a = decode(a, wide)?;
        let b = b.map(|v| decode(v, wide)).transpose()?;
        self.evaluate(
            VectorView::Double(&a),
            b.as_deref().map(VectorView::Double),
            wide,
        )
    }

    // Both callers validate and round each operand before arithmetic.
    pub(crate) fn evaluate(
        self,
        a: VectorView<'_>,
        b: Option<VectorView<'_>>,
        wide: bool,
    ) -> Result<Cell> {
        if b.is_some_and(|b| a.len() != b.len()) {
            return Err(Error::new(
                20101,
                "HY000",
                "internal error: vector dimension not matched",
            ));
        }
        let rhs = || b.ok_or_else(|| crate::types::bad("missing vector metric operand"));
        let value = match self {
            Self::Dimensions => return Ok(Cell::Int(a.len() as i64)),
            Self::Sum if a.len() == 0 => 0.0,
            Self::Sum => a.iter().sum(),
            Self::L1 => {
                if wide {
                    l1_64(a)
                } else {
                    l1_32(a)
                }
            }
            Self::L2 => {
                if wide {
                    l2_64(a)
                } else {
                    l2_32(a)
                }
            }
            Self::Product => {
                if wide {
                    dot64(a, rhs()?)
                } else {
                    dot32(a, rhs()?)
                }
            }
            Self::Cosine { distance } => cosine_views(a, rhs()?, wide, distance)?,
            Self::Distance { squared } => {
                let distance = crate::vector::distance_views(a, rhs()?, wide, squared);
                if !distance.is_finite() {
                    return Err(Error::new(1264, "22003", "vector distance overflow"));
                }
                distance
            }
        };
        finite(value).map(Cell::Float)
    }
}

// MO accumulates scalar vector products in the input type and groups the
// products by eight (inner product) or four (cosine). Keep those operations
// in that type instead of widening f32 inputs before every multiplication.
macro_rules! metric_arithmetic {
    ($dot:ident, $cosine:ident, $l1:ident, $l2:ident, $t:ty) => {
        fn $dot(a: VectorView<'_>, b: VectorView<'_>) -> f64 {
            let mut sum: $t = 0.0;
            let mut i = 0;
            while i + 8 <= a.len() {
                let product = |j: usize| (a.at(j) as $t) * (b.at(j) as $t);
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
                sum += (a.at(i) as $t) * (b.at(i) as $t);
                i += 1;
            }
            f64::from(-sum)
        }

        fn $cosine(a: VectorView<'_>, b: VectorView<'_>) -> (f64, f64, f64) {
            let (mut dot, mut aa, mut bb): ($t, $t, $t) = (0.0, 0.0, 0.0);
            let mut i = 0;
            while i + 4 <= a.len() {
                let product = |x: VectorView<'_>, y: VectorView<'_>, j: usize| {
                    (x.at(j) as $t) * (y.at(j) as $t)
                };
                let group = |x: VectorView<'_>, y: VectorView<'_>| {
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
                let x = a.at(i) as $t;
                let y = b.at(i) as $t;
                dot += x * y;
                aa += x * x;
                bb += y * y;
                i += 1;
            }
            (f64::from(dot), f64::from(aa), f64::from(bb))
        }

        fn $l1(values: VectorView<'_>) -> f64 {
            let mut sum: $t = 0.0;
            for value in values.iter() {
                sum += (value as $t).abs();
            }
            f64::from(sum)
        }

        fn $l2(values: VectorView<'_>) -> f64 {
            let mut scale: $t = 0.0;
            let mut squares: $t = 1.0;
            for value in values.iter() {
                let value = (value as $t).abs();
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

pub(crate) fn max_abs(values: &[f64]) -> f64 {
    max_abs_view(VectorView::Double(values))
}

fn max_abs_view(values: VectorView<'_>) -> f64 {
    values.iter().fold(0.0, |max, x| max.max(x.abs()))
}

// Inputs are finite, decoded at column precision and dimension-checked by the caller.
pub(crate) fn cosine(a: &[f64], b: &[f64], wide: bool, distance: bool) -> Result<f64> {
    cosine_views(VectorView::Double(a), VectorView::Double(b), wide, distance)
}

fn cosine_views(a: VectorView<'_>, b: VectorView<'_>, wide: bool, distance: bool) -> Result<f64> {
    if a.len() == 0 {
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
        let (left, right) = (max_abs_view(a), max_abs_view(b));
        if left == 0.0 || right == 0.0 {
            denominator = 0.0;
        } else {
            // Divide directly: the reciprocal of a subnormal can overflow.
            let (mut xx, mut yy) = (0.0, 0.0);
            dot = 0.0;
            for (x, y) in a.iter().zip(b.iter()) {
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
