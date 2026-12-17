//! Scalar numeric result types, division and remainder.
use crate::types::*;
use sqlparser::ast::{BinaryOperator, Expr, Value, Visit, Visitor};
use std::ops::ControlFlow;

// Direct byte literals retain the existing numeric-context conversion. Stored
// binary values and BINARY casts select MO's byte-by-byte overload instead.
pub(crate) fn binary_bitwise_kind(left: &Expr, l: &Kind, right: &Expr, r: &Kind) -> Option<Kind> {
    let binary = |k: &Kind| matches!(k, Kind::Binary | Kind::FixedBinary(_) | Kind::Varbinary(_));
    if !((binary(l) && crate::string_functions::binary_number(left).is_none())
        || (binary(r) && crate::string_functions::binary_number(right).is_none()))
        || !(binary(l) || crate::conditional::null_literal(left))
        || !(binary(r) || crate::conditional::null_literal(right))
    {
        return None;
    }
    Some(
        if matches!(l, Kind::Varbinary(_)) || matches!(r, Kind::Varbinary(_)) {
            Kind::Varbinary(65535)
        } else {
            Kind::FixedBinary(255)
        },
    )
}

pub(crate) fn binary_bitwise(left: Cell, right: Cell, op: &BinaryOperator) -> Result<Cell> {
    if left == Cell::Null || right == Cell::Null {
        return Ok(Cell::Null);
    }
    let (Cell::Binary(mut left), Cell::Binary(right)) = (left, right) else {
        return Err(Error::unsupported(
            "binary bitwise operand type is not implemented",
        ));
    };
    if left.len() != right.len() {
        return Err(Error::new(
            20101,
            "HY000",
            "internal error: Binary operands of bitwise operators must be of equal length",
        ));
    }
    if left.len() > MAX_RESULT {
        return Err(Error::resource("binary bitwise result exceeds 4 MiB"));
    }
    for (a, b) in left.iter_mut().zip(right) {
        *a = match op {
            BinaryOperator::BitwiseAnd => *a & b,
            BinaryOperator::BitwiseOr => *a | b,
            BinaryOperator::BitwiseXor => *a ^ b,
            _ => unreachable!(),
        };
    }
    Ok(Cell::Binary(left))
}

pub(crate) fn boolean_literal(expr: &Expr) -> bool {
    match expr {
        Expr::Value(Value::Boolean(_)) => true,
        Expr::Nested(inner) => boolean_literal(inner),
        _ => false,
    }
}

// Locate exact decimal literals that must not silently become floating
// intermediates. An explicit CAST chooses its own conversion boundary.
pub(crate) fn implicit_decimal(expr: &Expr) -> bool {
    struct Find {
        cast_depth: usize,
    }
    impl Visitor for Find {
        type Break = ();
        fn pre_visit_expr(&mut self, expr: &Expr) -> ControlFlow<()> {
            if matches!(expr, Expr::Cast { .. }) {
                self.cast_depth += 1;
            }
            if self.cast_depth == 0
                && matches!(expr, Expr::Value(Value::Number(value, _)) if value.contains('.') && !value.contains(['e', 'E']))
            {
                ControlFlow::Break(())
            } else {
                ControlFlow::Continue(())
            }
        }
        fn post_visit_expr(&mut self, expr: &Expr) -> ControlFlow<()> {
            if matches!(expr, Expr::Cast { .. }) {
                self.cast_depth -= 1;
            }
            ControlFlow::Continue(())
        }
    }
    expr.visit(&mut Find { cast_depth: 0 }).is_break()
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

// String length returns UINT64. MO fixedTypeCastRule1 keeps UINT64 with
// unsigned integers or signed integers up to INT32, and promotes BIGINT/UINT64
// arithmetic to DECIMAL128.
pub(crate) fn uint64_kind(
    op: &BinaryOperator,
    left: &Expr,
    l: &Kind,
    right: &Expr,
    r: &Kind,
) -> Result<Kind> {
    if matches!(
        op,
        BinaryOperator::Plus
            | BinaryOperator::Minus
            | BinaryOperator::Multiply
            | BinaryOperator::Modulo
    ) && ((*l == Kind::Uint64 && *r == Kind::Int) || (*r == Kind::Uint64 && *l == Kind::Int))
    {
        // Both 64-bit integer domains fit exactly in i128.
        return Ok(Kind::Decimal(38, 0));
    }
    let supported = |expr: &Expr, kind: &Kind| {
        crate::conditional::null_literal(expr)
            || matches!(
                kind,
                Kind::Uint64
                    | Kind::Uint8
                    | Kind::Uint16
                    | Kind::Uint24
                    | Kind::Uint32
                    | Kind::Int8
                    | Kind::Int16
                    | Kind::Int24
                    | Kind::Int32
            )
    };
    if !matches!(
        op,
        BinaryOperator::Plus
            | BinaryOperator::Minus
            | BinaryOperator::Multiply
            | BinaryOperator::Modulo
    ) || !supported(left, l)
        || !supported(right, r)
    {
        return Err(Error::unsupported(
            "UINT64 arithmetic conversion or operator is not implemented",
        ));
    }
    Ok(Kind::Uint64)
}

pub(crate) fn decimal_integer_arithmetic(
    op: &BinaryOperator,
    left: Cell,
    right: Cell,
    zero_is_error: bool,
) -> Result<Cell> {
    if left == Cell::Null || right == Cell::Null {
        return Ok(Cell::Null);
    }
    let integer = |value| match value {
        Cell::Int(value) => Ok(i128::from(value)),
        Cell::UInt(value) => Ok(i128::from(value)),
        _ => Err(Error::unsupported(
            "DECIMAL arithmetic requires integer sources",
        )),
    };
    let (left, right) = (integer(left)?, integer(right)?);
    let value = match op {
        BinaryOperator::Plus => left.checked_add(right),
        BinaryOperator::Minus => left.checked_sub(right),
        BinaryOperator::Multiply => left.checked_mul(right),
        BinaryOperator::Modulo => {
            if right == 0 {
                return if zero_is_error {
                    Err(Error::new(1365, "22001", "division by zero"))
                } else {
                    Ok(Cell::Null)
                };
            }
            // Inputs are at most 64 bits, so neither i128::MIN / -1 nor overflow is reachable.
            return Ok(Cell::Decimal((left % right).to_string()));
        }
        _ => {
            return Err(Error::unsupported(
                "UINT64 arithmetic operator is not implemented",
            ));
        }
    };
    let Some(value) = value.filter(|v| v.unsigned_abs() < 10u128.pow(38)) else {
        return Err(Error::new(
            1690,
            "22001",
            "data out of range: DECIMAL128 arithmetic",
        ));
    };
    Ok(Cell::Decimal(value.to_string()))
}

pub(crate) fn uint64_arithmetic(
    op: &BinaryOperator,
    left: Cell,
    right: Cell,
    division_by_zero_is_error: bool,
) -> Result<Cell> {
    if left == Cell::Null || right == Cell::Null {
        return Ok(Cell::Null);
    }
    let (Cell::UInt(a), Cell::UInt(b)) = (
        crate::numeric_cast::cast(left, &Kind::Uint64)?,
        crate::numeric_cast::cast(right, &Kind::Uint64)?,
    ) else {
        unreachable!()
    };
    let result = match op {
        BinaryOperator::Plus => a.checked_add(b),
        BinaryOperator::Minus => a.checked_sub(b),
        BinaryOperator::Multiply => a.checked_mul(b),
        BinaryOperator::Modulo if b == 0 => {
            return if division_by_zero_is_error {
                Err(Error::new(1365, "22001", "division by zero"))
            } else {
                Ok(Cell::Null)
            };
        }
        BinaryOperator::Modulo => a.checked_rem(b),
        _ => {
            return Err(Error::unsupported(
                "UINT64 arithmetic operator is not implemented",
            ));
        }
    };
    result
        .map(Cell::UInt)
        .ok_or_else(|| Error::new(1690, "22001", "data out of range: UINT64 arithmetic"))
}

/// The numeric overload shared by scalar binding and the column executor
/// for addition, subtraction and multiplication. Specialized overloads
/// (decimal, vector and UINT64) decide their own result types first.
pub(crate) fn ordinary_numeric_kind(left: &Kind, right: &Kind) -> Kind {
    if *left == Kind::Float32 && *right == Kind::Float32 {
        Kind::Float32
    } else if matches!(left, Kind::Float | Kind::Float32)
        || matches!(right, Kind::Float | Kind::Float32)
    {
        Kind::Float
    } else {
        Kind::Int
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
    if (implicit_decimal(left) && !l.is_text())
        || (implicit_decimal(right) && !r.is_text())
        || matches!(l, Kind::Decimal(..))
        || matches!(r, Kind::Decimal(..))
    {
        return Err(Error::unsupported(
            "DECIMAL division and remainder are not implemented",
        ));
    }
    if matches!(op, BinaryOperator::Divide | BinaryOperator::MyIntegerDivide)
        && (l.is_text() || r.is_text())
    {
        let supported = |kind: &Kind| {
            kind.is_text() || kind.is_integer() || matches!(kind, Kind::Float | Kind::Float32)
        };
        if supported(l) && supported(r) {
            return Ok(if *op == BinaryOperator::MyIntegerDivide {
                Kind::Int
            } else {
                Kind::Float
            });
        }
    }
    // fixedTypeCastRule1 converts text MOD to the other numeric operand's
    // type, preserving its width (unlike text division's DOUBLE promotion).
    if *op == BinaryOperator::Modulo && (l.is_text() || r.is_text()) {
        let number = if l.is_text() { r } else { l };
        if number.is_integer() || matches!(number, Kind::Float | Kind::Float32) {
            return Ok(number.clone());
        }
    }
    if *op == BinaryOperator::Modulo && (*l == Kind::Uint64 || *r == Kind::Uint64) {
        return uint64_kind(op, left, l, right, r);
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
    if matches!(
        op,
        BinaryOperator::Plus | BinaryOperator::Minus | BinaryOperator::Multiply
    ) {
        return Ok(ordinary_numeric_kind(l, r));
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
    kind: &Kind,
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
    // fixedTypeCastRule2 promotes text division to DOUBLE. Use the same
    // checked conversion as explicit CAST, including malformed text -> zero.
    let (left, right) = if matches!(op, BinaryOperator::Divide | BinaryOperator::MyIntegerDivide)
        && (matches!(left, Cell::Text(_)) || matches!(right, Cell::Text(_)))
    {
        (
            crate::numeric_cast::cast(left, &Kind::Float)?,
            crate::numeric_cast::cast(right, &Kind::Float)?,
        )
    } else {
        (left, right)
    };
    let (left, right) = if *op == BinaryOperator::Modulo
        && (matches!(left, Cell::Text(_)) || matches!(right, Cell::Text(_)))
    {
        (
            crate::numeric_cast::cast(left, kind)?,
            crate::numeric_cast::cast(right, kind)?,
        )
    } else {
        (left, right)
    };
    if *op == BinaryOperator::Modulo
        && (matches!(left, Cell::UInt(_)) || matches!(right, Cell::UInt(_)))
    {
        return uint64_arithmetic(op, left, right, division_by_zero_is_error);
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
    let value = if *kind == Kind::Float32 {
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

// Scalar ABS is shared by the string slicing count expressions. Keep vector
// and exact-decimal handling in their existing owners.
pub(crate) fn abs_kind(expr: &Expr, kind: &Kind) -> Result<Kind> {
    if crate::conditional::boolean_expr(expr) || *kind == Kind::Bool {
        return Err(Error::new(
            20203,
            "HY000",
            "invalid argument function abs, bad value [BOOL]",
        ));
    }
    if let Some(kind) = crate::decimal::arithmetic_literal(expr)? {
        return Ok(kind);
    }
    if matches!(kind, Kind::Decimal(..)) {
        return Ok(kind.clone());
    }
    if implicit_decimal(expr) {
        return Err(Error::unsupported(
            "ABS conversion for this type is not implemented",
        ));
    }
    if kind.is_integer() {
        return Ok(if unsigned(kind) || *kind == Kind::Uint64 {
            Kind::Uint64
        } else {
            Kind::Int
        });
    }
    match kind {
        Kind::Float | Kind::Float32 => Ok(Kind::Float),
        Kind::Text | Kind::Char(_) | Kind::Varchar(_) => Ok(Kind::Int),
        _ => Err(Error::unsupported(
            "ABS conversion for this type is not implemented",
        )),
    }
}

pub(crate) fn abs(value: Cell, kind: &Kind) -> Result<Cell> {
    if matches!(kind, Kind::Decimal(..)) {
        return crate::decimal::abs(value, kind);
    }
    let value = crate::numeric_cast::cast(value, kind)?;
    Ok(match value {
        Cell::Null | Cell::UInt(_) => value,
        Cell::Int(value) => Cell::Int(
            value
                .checked_abs()
                .ok_or_else(|| Error::new(1690, "22001", "data out of range: ABS BIGINT"))?,
        ),
        Cell::Float(value) => Cell::Float(value.abs()),
        _ => unreachable!(),
    })
}
