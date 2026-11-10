use crate::bind::args;
use crate::schema::{field_index, vector_kind};
use crate::types::*;
use sqlparser::ast::*;
use std::cmp::Ordering;

pub(crate) fn truth(value: Cell) -> Result<Option<bool>> {
    match value {
        Cell::Null => Ok(None),
        Cell::Int(v) => Ok(Some(v != 0)),
        _ => Err(Error::unsupported(
            "predicate must be an integer or boolean expression",
        )),
    }
}
pub(crate) fn compare(a: &Cell, b: &Cell) -> Result<Ordering> {
    match (a, b) {
        (Cell::Null, Cell::Null) => Ok(Ordering::Equal),
        (Cell::Null, _) => Ok(Ordering::Less),
        (_, Cell::Null) => Ok(Ordering::Greater),
        (Cell::Int(a), Cell::Int(b)) => Ok(a.cmp(b)),
        (Cell::Float(a), Cell::Float(b)) => Ok(a.total_cmp(b)),
        (Cell::Text(a), Cell::Text(b)) => Ok(a.cmp(b)),
        (Cell::Vector(_) | Cell::Vector64(_), _) | (_, Cell::Vector(_) | Cell::Vector64(_)) => {
            crate::vector_ops::compare(a, b)
        }
        _ => Err(Error::unsupported(
            "comparison between different types is not implemented",
        )),
    }
}
pub(crate) fn eval(
    expr: &Expr,
    schema: Option<&Schema>,
    row: &[Cell],
    context: EvalContext<'_>,
) -> Result<Cell> {
    if let Some(value) = crate::variables::read(expr, context.autocommit) {
        return value;
    }
    let recurse = |e| eval(e, schema, row, context);
    match expr {
        Expr::Identifier(name) => {
            Ok(row[field_index(schema.ok_or_else(|| bad("missing table"))?, &name.value)?].clone())
        }
        Expr::Value(Value::Null) => Ok(Cell::Null),
        Expr::Value(Value::Boolean(v)) => Ok(Cell::Int(i64::from(*v))),
        Expr::Value(Value::SingleQuotedString(v) | Value::DoubleQuotedString(v)) => {
            Ok(Cell::Text(v.clone()))
        }
        Expr::Value(Value::Number(v, _)) => {
            if v.contains(['.', 'e', 'E']) {
                let n: f64 = v.parse().map_err(|_| bad("invalid float"))?;
                if !n.is_finite() {
                    return Err(bad("non-finite float"));
                }
                Ok(Cell::Float(n))
            } else {
                Ok(Cell::Int(v.parse().map_err(|_| {
                    Error::new(1264, "22003", "integer out of range")
                })?))
            }
        }
        Expr::Nested(e) => recurse(e),
        Expr::Cast {
            kind: CastKind::Cast,
            expr,
            data_type,
            format: None,
        } => crate::vector::cast(recurse(expr)?, &vector_kind(data_type)?),
        Expr::IsNull(e) => Ok(Cell::Int(i64::from(recurse(e)? == Cell::Null))),
        Expr::IsNotNull(e) => Ok(Cell::Int(i64::from(recurse(e)? != Cell::Null))),
        Expr::UnaryOp {
            op: UnaryOperator::Minus,
            expr: e,
        } => {
            if let Expr::Value(Value::Number(v, _)) = e.as_ref()
                && !v.contains(['.', 'e', 'E'])
            {
                return Ok(Cell::Int(
                    format!("-{v}")
                        .parse()
                        .map_err(|_| Error::new(1264, "22003", "integer out of range"))?,
                ));
            }
            match recurse(e)? {
                Cell::Null => Ok(Cell::Null),
                Cell::Int(v) => v
                    .checked_neg()
                    .map(Cell::Int)
                    .ok_or_else(|| bad("integer overflow")),
                Cell::Float(v) => Ok(Cell::Float(-v)),
                _ => Err(bad("invalid negation")),
            }
        }
        Expr::UnaryOp {
            op: UnaryOperator::Plus,
            expr: e,
        } => recurse(e),
        Expr::UnaryOp {
            op: UnaryOperator::Not,
            expr: e,
        } => Ok(truth(recurse(e)?)?
            .map(|v| Cell::Int(i64::from(!v)))
            .unwrap_or(Cell::Null)),
        Expr::BinaryOp { left, op, right } => {
            let a = recurse(left)?;
            let b = recurse(right)?;
            if matches!(op, BinaryOperator::And | BinaryOperator::Or) {
                let a = truth(a)?;
                let b = truth(b)?;
                let result = if *op == BinaryOperator::And {
                    if a == Some(false) || b == Some(false) {
                        Some(false)
                    } else if a.is_none() || b.is_none() {
                        None
                    } else {
                        Some(true)
                    }
                } else if a == Some(true) || b == Some(true) {
                    Some(true)
                } else if a.is_none() || b.is_none() {
                    None
                } else {
                    Some(false)
                };
                return Ok(result
                    .map(|v| Cell::Int(i64::from(v)))
                    .unwrap_or(Cell::Null));
            }
            if a == Cell::Null || b == Cell::Null {
                return Ok(Cell::Null);
            }
            if matches!(
                op,
                BinaryOperator::Plus
                    | BinaryOperator::Minus
                    | BinaryOperator::Multiply
                    | BinaryOperator::Divide
            ) {
                if matches!(&a, Cell::Vector(_) | Cell::Vector64(_))
                    || matches!(&b, Cell::Vector(_) | Cell::Vector64(_))
                {
                    return crate::vector_ops::arithmetic(a, b, op);
                }
                return match (a, b) {
                    (Cell::Int(a), Cell::Int(b)) => match op {
                        BinaryOperator::Plus => a.checked_add(b),
                        BinaryOperator::Minus => a.checked_sub(b),
                        _ => a.checked_mul(b),
                    }
                    .map(Cell::Int)
                    .ok_or_else(|| Error::new(1264, "22003", "integer overflow")),
                    (Cell::Float(a), Cell::Float(b)) => {
                        let v = match op {
                            BinaryOperator::Plus => a + b,
                            BinaryOperator::Minus => a - b,
                            _ => a * b,
                        };
                        if v.is_finite() {
                            Ok(Cell::Float(v))
                        } else {
                            Err(bad("float overflow"))
                        }
                    }
                    _ => Err(Error::unsupported(
                        "mixed-type arithmetic is not implemented",
                    )),
                };
            }
            let cmp = compare(&a, &b)?;
            Ok(Cell::Int(i64::from(match op {
                BinaryOperator::Eq => cmp.is_eq(),
                BinaryOperator::NotEq => !cmp.is_eq(),
                BinaryOperator::Lt => cmp.is_lt(),
                BinaryOperator::LtEq => !cmp.is_gt(),
                BinaryOperator::Gt => cmp.is_gt(),
                BinaryOperator::GtEq => !cmp.is_lt(),
                _ => return Err(Error::unsupported("operator is not implemented")),
            })))
        }
        Expr::Function(f) => {
            let values = args(f)?;
            match f.name.to_string().to_ascii_lowercase().as_str() {
                "version" => Ok(Cell::Text(format!(
                    "mo-rust-{}-local-alpha",
                    crate::VERSION
                ))),
                "last_insert_id" => Ok(Cell::Int(context.last_insert_id as i64)),
                "database" => Ok(Cell::Text(context.database.into())),
                "subvector" => {
                    let vector = recurse(values[0])?;
                    let start = recurse(values[1])?;
                    let length = values.get(2).map(|value| recurse(value)).transpose()?;
                    if vector == Cell::Null || start == Cell::Null || length == Some(Cell::Null) {
                        return Ok(Cell::Null);
                    }
                    crate::vector::slice(
                        vector,
                        crate::vector::index(start)?,
                        length.map(crate::vector::index).transpose()?,
                    )
                }
                name @ ("abs" | "sqrt") => {
                    let value = recurse(values[0])?;
                    if value == Cell::Null {
                        return Ok(Cell::Null);
                    }
                    if name == "abs" {
                        crate::vector::abs(value)
                    } else {
                        crate::vector::sqrt(value)
                    }
                }
                name @ ("l2_distance" | "l2_distance_sq") => {
                    let a = recurse(values[0])?;
                    let b = recurse(values[1])?;
                    if a == Cell::Null || b == Cell::Null {
                        return Ok(Cell::Null);
                    }
                    crate::vector::distance(a, b, name == "l2_distance_sq").map(Cell::Float)
                }
                name @ ("summation" | "l1_norm" | "l2_norm") => {
                    let value = recurse(values[0])?;
                    if value == Cell::Null {
                        return Ok(Cell::Null);
                    }
                    crate::vector_metrics::unary(name, value).map(Cell::Float)
                }
                "normalize_l2" => {
                    let value = recurse(values[0])?;
                    if value == Cell::Null {
                        return Ok(Cell::Null);
                    }
                    crate::vector_metrics::normalize(value)
                }
                name @ ("inner_product" | "cosine_similarity" | "cosine_distance") => {
                    let a = recurse(values[0])?;
                    let b = recurse(values[1])?;
                    if a == Cell::Null || b == Cell::Null {
                        return Ok(Cell::Null);
                    }
                    crate::vector_metrics::binary(name, a, b).map(Cell::Float)
                }
                "vector_dims" => {
                    let value = recurse(values[0])?;
                    if value == Cell::Null {
                        return Ok(Cell::Null);
                    }
                    crate::vector::dimensions(value).map(Cell::Int)
                }
                _ => Err(Error::unsupported("function is not implemented")),
            }
        }
        _ => Err(Error::unsupported("expression is not implemented")),
    }
}

// A conservative access-path choice; the original predicate is always rechecked.
pub(crate) fn primary_key(
    selection: Option<&Expr>,
    schema: &Schema,
    context: EvalContext<'_>,
) -> Option<i64> {
    let Expr::BinaryOp {
        left,
        op: BinaryOperator::Eq,
        right,
    } = selection?
    else {
        return None;
    };
    for (column, literal) in [
        (left.as_ref(), right.as_ref()),
        (right.as_ref(), left.as_ref()),
    ] {
        if let Expr::Identifier(name) = column
            && name
                .value
                .eq_ignore_ascii_case(&schema.fields[schema.primary?].name)
            && let Ok(Cell::Int(id)) = eval(literal, None, &[], context)
        {
            return Some(id);
        }
    }
    None
}
