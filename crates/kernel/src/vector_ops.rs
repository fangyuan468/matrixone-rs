use crate::types::*;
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

fn typed_vector(cell: &Cell) -> bool {
    matches!(cell, Cell::Vector(_) | Cell::Vector64(_))
}

fn numeric(cell: &Cell) -> Option<f64> {
    match cell {
        Cell::Int(n) => Some(*n as f64),
        Cell::Float(n) => Some(*n),
        _ => None,
    }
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
    let (a, b) = vectors(a.clone(), b.clone(), wide, false)?;
    for (a, b) in a.iter().zip(&b) {
        let order = a.partial_cmp(b).ok_or_else(overflow)?;
        if !order.is_eq() {
            return Ok(order);
        }
    }
    Ok(a.len().cmp(&b.len()))
}

pub(crate) fn arithmetic(a: Cell, b: Cell, op: &BinaryOperator) -> Result<Cell> {
    let wide = matches!(a, Cell::Vector64(_)) || matches!(b, Cell::Vector64(_));
    let (left, right, scalar) = if typed_vector(&a) && numeric(&b).is_some() {
        (a, b, true)
    } else if numeric(&a).is_some() && typed_vector(&b) {
        (b, a, true)
    } else {
        (a, b, false)
    };
    let (a, b) = if scalar {
        let a = crate::vector::decode(left, wide)?;
        let mut n = numeric(&right).expect("scalar operand was checked");
        if !wide {
            n = f64::from(n as f32);
        }
        if *op == BinaryOperator::Divide {
            if n == 0.0 {
                return Err(division_by_zero());
            }
            n = 1.0 / n;
        }
        let len = a.len();
        (a, vec![n; len])
    } else {
        vectors(left, right, wide, true)?
    };
    if *op == BinaryOperator::Divide && !scalar && b.contains(&0.0) {
        return Err(division_by_zero());
    }
    if wide {
        let values = a
            .iter()
            .zip(&b)
            .map(|(a, b)| match op {
                BinaryOperator::Plus => a + b,
                BinaryOperator::Minus => a - b,
                BinaryOperator::Multiply => a * b,
                BinaryOperator::Divide if scalar => a * b,
                BinaryOperator::Divide => a / b,
                _ => unreachable!(),
            })
            .collect::<Vec<_>>();
        if values.iter().any(|v| !v.is_finite()) {
            return Err(overflow());
        }
        Ok(Cell::Vector64(values))
    } else {
        let values = a
            .iter()
            .zip(&b)
            .map(|(a, b)| {
                let (a, b) = (*a as f32, *b as f32);
                match op {
                    BinaryOperator::Plus => a + b,
                    BinaryOperator::Minus => a - b,
                    BinaryOperator::Multiply => a * b,
                    BinaryOperator::Divide if scalar => a * b,
                    BinaryOperator::Divide => a / b,
                    _ => unreachable!(),
                }
            })
            .collect::<Vec<_>>();
        if values.iter().any(|v| !v.is_finite()) {
            return Err(overflow());
        }
        Ok(Cell::Vector(values))
    }
}
