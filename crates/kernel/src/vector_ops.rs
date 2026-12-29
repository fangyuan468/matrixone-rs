use crate::batch::BatchValue;
use crate::types::*;
use crate::vector::VectorView;
use sqlparser::ast::{BinaryOperator, Expr, Value};
use std::cmp::Ordering;

pub(crate) fn is_vector(kind: &Kind) -> bool {
    matches!(kind, Kind::Vector(_) | Kind::Vector64(_))
}

pub(crate) fn type_name(kind: &Kind, expr: &Expr) -> &'static str {
    match kind {
        Kind::Bool => "BOOL",
        Kind::Int => "BIGINT",
        Kind::Uint64 => "BIGINT UNSIGNED",
        Kind::Int32 | Kind::Int24 => "INT",
        Kind::Uint32 | Kind::Uint24 => "INT UNSIGNED",
        Kind::Int8 => "TINYINT",
        Kind::Uint8 => "TINYINT UNSIGNED",
        Kind::Int16 => "SMALLINT",
        Kind::Uint16 => "SMALLINT UNSIGNED",
        Kind::Float if matches!(expr, Expr::Value(Value::Number(v, _)) if v.contains('.') && !v.contains(['e', 'E'])) => {
            "DECIMAL64"
        }
        Kind::Float => "DOUBLE",
        Kind::Float32 => "FLOAT",
        Kind::Decimal(..) => "DECIMAL",
        Kind::Date => "DATE",
        Kind::DateTime(_) => "DATETIME",
        Kind::Timestamp(_) => "TIMESTAMP",
        Kind::Time(_) => "TIME",
        Kind::Json => "JSON",
        Kind::Binary | Kind::FixedBinary(_) => "BINARY",
        Kind::Varbinary(_) => "VARBINARY",
        Kind::Blob => "BLOB",
        Kind::Vector(_) => "VECF32",
        Kind::Vector64(_) => "VECF64",
        Kind::Text | Kind::Char(_) | Kind::Varchar(_)
            if matches!(expr, Expr::Value(Value::Null)) =>
        {
            "ANY"
        }
        Kind::Text | Kind::Char(_) | Kind::Varchar(_) => "VARCHAR",
    }
}

pub(crate) fn arithmetic_kind(
    op: &BinaryOperator,
    left: &Kind,
    right: &Kind,
    left_expr: &Expr,
    right_expr: &Expr,
) -> Result<Option<Kind>> {
    if !is_vector(left) && !is_vector(right) {
        return Ok(None);
    }
    if matches!(left, Kind::Decimal(19.., _)) || matches!(right, Kind::Decimal(19.., _)) {
        return Err(Error::unsupported("DECIMAL arithmetic is not implemented"));
    }
    let scalar_left = left.is_number();
    let rejected = (scalar_left && matches!(op, BinaryOperator::Minus | BinaryOperator::Divide))
        || (*op == BinaryOperator::Divide
            && matches!((left, right), (Kind::Vector(_), Kind::Vector64(_))));
    if rejected {
        return Err(Error::new(
            20203,
            "HY000",
            format!(
                "invalid argument operator {op}, bad value [{} {}]",
                type_name(left, left_expr),
                type_name(right, right_expr)
            ),
        ));
    }
    let dimension = match (left, right) {
        (Kind::Vector(_), Kind::Vector64(n)) | (Kind::Vector64(n), Kind::Vector(_)) => *n,
        (Kind::Vector(n) | Kind::Vector64(n), _) => *n,
        (Kind::Text | Kind::Char(_) | Kind::Varchar(_), Kind::Vector(_) | Kind::Vector64(_))
            if *op == BinaryOperator::Divide =>
        {
            65535
        }
        (_, Kind::Vector(n) | Kind::Vector64(n)) => *n,
        _ => unreachable!(),
    };
    Ok(Some(
        if matches!(left, Kind::Vector64(_)) || matches!(right, Kind::Vector64(_)) {
            Kind::Vector64(dimension)
        } else {
            Kind::Vector(dimension)
        },
    ))
}

fn dimension_error(expected: usize, actual: usize) -> Error {
    Error::new(
        20301,
        "HY000",
        format!(
            "invalid input: vector ops between different dimensions ({expected}, {actual}) is not permitted."
        ),
    )
}

fn division_by_zero() -> Error {
    Error::new(1365, "22001", "division by zero")
}

fn overflow() -> Error {
    Error::new(
        20101,
        "HY000",
        "internal error: vector contains infinity values",
    )
}

fn view(value: BatchValue<'_>) -> Option<VectorView<'_>> {
    match value {
        BatchValue::Vector(v) => Some(VectorView::Single(v)),
        BatchValue::Vector64(v) => Some(VectorView::Double(v)),
        _ => None,
    }
}

fn numeric(value: BatchValue<'_>) -> Result<Option<f64>> {
    Ok(match value {
        BatchValue::Int(n) => Some(n as f64),
        BatchValue::UInt(n) => Some(n as f64),
        BatchValue::Float(n) => Some(n),
        BatchValue::Decimal(_) | BatchValue::DecimalText(_) => {
            let Cell::Float(n) = crate::numeric_cast::cast(value.into_cell(), &Kind::Float)? else {
                return Err(bad("invalid decimal vector operand"));
            };
            Some(n)
        }
        _ => None,
    })
}

fn vectors(a: Cell, b: Cell, wide: bool, arithmetic: bool) -> Result<(Vec<f64>, Vec<f64>)> {
    let a_text = matches!(a, Cell::Text(_));
    let b_text = matches!(b, Cell::Text(_));
    let a = crate::vector::decode(a, wide)?;
    let b = crate::vector::decode(b, wide)?;
    if a.len() != b.len() {
        if a_text {
            return Err(crate::vector::dimension_error(b.len(), a.len()));
        }
        if b_text {
            return Err(crate::vector::dimension_error(a.len(), b.len()));
        }
        if arithmetic {
            return Err(dimension_error(a.len(), b.len()));
        }
    }
    Ok((a, b))
}

pub(crate) fn compare(a: &Cell, b: &Cell) -> Result<Ordering> {
    let wide = matches!(a, Cell::Vector64(_)) || matches!(b, Cell::Vector64(_));
    let decoded;
    let (a, b) = match (
        view(BatchValue::from_cell(a)),
        view(BatchValue::from_cell(b)),
    ) {
        (Some(a), Some(b)) => (a.validated(wide)?, b.validated(wide)?),
        _ => {
            decoded = vectors(a.clone(), b.clone(), wide, false)?;
            (
                VectorView::Double(&decoded.0),
                VectorView::Double(&decoded.1),
            )
        }
    };
    for (a, b) in a.iter().zip(b.iter()) {
        let order = a.partial_cmp(&b).ok_or_else(overflow)?;
        if !order.is_eq() {
            return Ok(order);
        }
    }
    Ok(a.len().cmp(&b.len()))
}

pub(crate) fn arithmetic(
    a: BatchValue<'_>,
    b: BatchValue<'_>,
    op: &BinaryOperator,
) -> Result<Cell> {
    if a.is_null() || b.is_null() {
        return Ok(Cell::Null);
    }
    let wide = matches!(a, BatchValue::Vector64(_)) || matches!(b, BatchValue::Vector64(_));
    let decoded;
    let (left, right, mut scalar) = match (view(a), view(b)) {
        (Some(l), Some(r)) => {
            let (l, r) = (l.validated(wide)?, r.validated(wide)?);
            if l.len() != r.len() {
                return Err(dimension_error(l.len(), r.len()));
            }
            (l, Some(r), 0.0)
        }
        (Some(l), None) if let Some(n) = numeric(b)? => (l.validated(wide)?, None, n),
        (None, Some(r)) if let Some(n) = numeric(a)? => (r.validated(wide)?, None, n),
        _ => {
            // Text adopts the other operand's precision and has stricter
            // dimension diagnostics than a typed vector expression.
            decoded = vectors(a.into_cell(), b.into_cell(), wide, true)?;
            (
                VectorView::Double(&decoded.0),
                Some(VectorView::Double(&decoded.1)),
                0.0,
            )
        }
    };
    if !wide {
        scalar = f64::from(scalar as f32);
    }
    if *op == BinaryOperator::Divide {
        if let Some(rhs) = right {
            if rhs.iter().any(|n| n == 0.0) {
                return Err(division_by_zero());
            }
        } else if scalar == 0.0 {
            return Err(division_by_zero());
        } else {
            // MO uses a rounded reciprocal for vector/scalar division.
            scalar = 1.0 / scalar;
        }
    }
    macro_rules! compute {
        ($ty:ty, $column:ident) => {{
            let mut values = Vec::with_capacity(left.len());
            for (i, a) in left.iter().enumerate() {
                let a = a as $ty;
                let b = right.map_or(scalar, |v| v.at(i)) as $ty;
                let result = match op {
                    BinaryOperator::Plus => a + b,
                    BinaryOperator::Minus => a - b,
                    BinaryOperator::Multiply => a * b,
                    BinaryOperator::Divide if right.is_none() => a * b,
                    BinaryOperator::Divide => a / b,
                    _ => return Err(bad("invalid vector operator")),
                };
                if !result.is_finite() {
                    return Err(overflow());
                }
                values.push(result);
            }
            Ok(Cell::$column(values))
        }};
    }
    if wide {
        compute!(f64, Vector64)
    } else {
        compute!(f32, Vector)
    }
}
