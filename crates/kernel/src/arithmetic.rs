//! Scalar division and remainder within the existing numeric type subset.
use crate::types::*;
use sqlparser::ast::{BinaryOperator, Expr, Value, Visit, Visitor};
use std::ops::ControlFlow;

fn boolean_literal(expr: &Expr) -> bool {
    match expr {
        Expr::Value(Value::Boolean(_)) => true,
        Expr::Nested(inner) => boolean_literal(inner),
        _ => false,
    }
}

fn decimal_literal(expr: &Expr) -> bool {
    crate::decimal::literal(expr)
        .is_some_and(|value| value.contains('.') && !value.contains(['e', 'E']))
}

// The existing binder classifies decimal literals as floating point. Do not
// silently use that approximation in division, even through another scalar
// expression. A direct literal explicitly cast to a supported numeric type
// has already chosen the existing CAST semantics.
fn implicit_decimal(expr: &Expr) -> bool {
    struct Find {
        direct_cast_depth: usize,
    }
    impl Visitor for Find {
        type Break = ();
        fn pre_visit_expr(&mut self, expr: &Expr) -> ControlFlow<()> {
            if matches!(expr, Expr::Cast { expr, .. } if decimal_literal(expr)) {
                self.direct_cast_depth += 1;
            }
            if self.direct_cast_depth == 0
                && matches!(expr, Expr::Value(Value::Number(value, _)) if value.contains('.') && !value.contains(['e', 'E']))
            {
                ControlFlow::Break(())
            } else {
                ControlFlow::Continue(())
            }
        }
        fn post_visit_expr(&mut self, expr: &Expr) -> ControlFlow<()> {
            if matches!(expr, Expr::Cast { expr, .. } if decimal_literal(expr)) {
                self.direct_cast_depth -= 1;
            }
            ControlFlow::Continue(())
        }
    }
    expr.visit(&mut Find {
        direct_cast_depth: 0,
    })
    .is_break()
}

fn unsigned(kind: &Kind) -> bool {
    matches!(
        kind,
        Kind::Uint8 | Kind::Uint16 | Kind::Uint24 | Kind::Uint32
    )
}

fn width(kind: &Kind) -> u8 {
    match kind {
        Kind::Int8 | Kind::Uint8 => 8,
        Kind::Int16 | Kind::Uint16 => 16,
        Kind::Int24 | Kind::Uint24 | Kind::Int32 | Kind::Uint32 => 32,
        _ => 64,
    }
}

pub(crate) fn validate(
    op: &BinaryOperator,
    left: &Expr,
    l: &Kind,
    right: &Expr,
    r: &Kind,
) -> Result<Kind> {
    let left_null = crate::conditional::null_literal(left);
    let right_null = crate::conditional::null_literal(right);
    if boolean_literal(left) || boolean_literal(right) || *l == Kind::Bool || *r == Kind::Bool {
        return Err(Error::new(
            20203,
            "HY000",
            format!(
                "invalid argument operator {op}, bad value [{} {}]",
                if boolean_literal(left) {
                    "BOOL"
                } else {
                    crate::vector_ops::type_name(l, left)
                },
                if boolean_literal(right) {
                    "BOOL"
                } else {
                    crate::vector_ops::type_name(r, right)
                },
            ),
        ));
    }
    if implicit_decimal(left)
        || implicit_decimal(right)
        || matches!(l, Kind::Decimal(..))
        || matches!(r, Kind::Decimal(..))
    {
        return Err(Error::unsupported(
            "DECIMAL division and remainder are not implemented",
        ));
    }
    let supported = |kind: &Kind| {
        (kind.is_integer() && *kind != Kind::Uint64) || matches!(kind, Kind::Float | Kind::Float32)
    };
    if (!left_null && !supported(l)) || (!right_null && !supported(r)) {
        return Err(Error::unsupported(
            "division and remainder for these types are not implemented",
        ));
    }
    if !left_null && !right_null && l.is_integer() && r.is_integer() && unsigned(l) != unsigned(r) {
        return Err(Error::unsupported(
            "mixed signed and unsigned division is not implemented",
        ));
    }
    if !left_null
        && !right_null
        && matches!(
            (l, r),
            (Kind::Float32, Kind::Float) | (Kind::Float, Kind::Float32)
        )
    {
        return Err(Error::unsupported(
            "mixed FLOAT and DOUBLE division is not implemented",
        ));
    }
    if *op == BinaryOperator::MyIntegerDivide {
        return Ok(Kind::Int);
    }
    if left_null || right_null {
        // There is no null-only Kind; this metadata differs from MO.
        return Ok(if *op == BinaryOperator::Divide {
            Kind::Float
        } else {
            Kind::Int
        });
    }
    if *op == BinaryOperator::Divide
        || matches!(l, Kind::Float | Kind::Float32)
        || matches!(r, Kind::Float | Kind::Float32)
    {
        return Ok(if *l == Kind::Float32 && *r == Kind::Float32 {
            Kind::Float32
        } else {
            Kind::Float
        });
    }
    let n = width(l).max(width(r));
    Ok(match (unsigned(l), n) {
        (false, 8) => Kind::Int8,
        (false, 16) => Kind::Int16,
        (false, 32) => Kind::Int32,
        (false, _) => Kind::Int,
        (true, 8) => Kind::Uint8,
        (true, 16) => Kind::Uint16,
        (true, _) => Kind::Uint32,
    })
}

pub(crate) fn evaluate(
    op: &BinaryOperator,
    left: Cell,
    right: Cell,
    single: bool,
    division_by_zero_is_error: bool,
) -> Result<Cell> {
    let zero = || {
        if division_by_zero_is_error {
            Err(Error::new(1365, "22001", "division by zero"))
        } else {
            Ok(Cell::Null)
        }
    };
    if left == Cell::Null || right == Cell::Null {
        return Ok(Cell::Null);
    }
    if let (Cell::Int(a), Cell::Int(b)) = (&left, &right) {
        if *b == 0 {
            return zero();
        }
        if *op == BinaryOperator::MyIntegerDivide {
            return a
                .checked_div(*b)
                .map(Cell::Int)
                .ok_or_else(|| Error::new(1690, "22001", "data out of range: BIGINT division"));
        }
        if *op == BinaryOperator::Modulo {
            // MIN % -1 is mathematically zero, though Rust's checked_rem reports overflow.
            return Ok(Cell::Int(if *a == i64::MIN && *b == -1 {
                0
            } else {
                a % b
            }));
        }
    }
    let number = |value| match value {
        Cell::Int(value) => Ok(value as f64),
        Cell::Float(value) => Ok(value),
        _ => Err(Error::unsupported(
            "division and remainder for these values are not implemented",
        )),
    };
    let (a, b) = (number(left)?, number(right)?);
    if b == 0.0 {
        return zero();
    }
    let value = if single {
        let (a, b) = (a as f32, b as f32);
        f64::from(if *op == BinaryOperator::Modulo {
            a % b
        } else {
            a / b
        })
    } else if *op == BinaryOperator::Modulo {
        a % b
    } else {
        a / b
    };
    if !value.is_finite() {
        return Err(Error::new(
            1690,
            "22001",
            "data out of range: floating division",
        ));
    }
    if *op == BinaryOperator::MyIntegerDivide {
        let truncated = value.trunc();
        if !(-9223372036854775808.0..9223372036854775808.0).contains(&truncated) {
            return Err(Error::new(
                1690,
                "22001",
                "data out of range: BIGINT division",
            ));
        }
        Ok(Cell::Int(truncated as i64))
    } else {
        Ok(Cell::Float(value))
    }
}
