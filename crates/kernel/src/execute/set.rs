//! Shared result types and conversions for SQL set operations.
use crate::{
    context::EvalContext,
    types::{Cell, Error, Kind, Result},
};
use sqlparser::ast::{Expr, Ident};

fn union_decimal_kind(kinds: &[&Kind]) -> Result<Kind> {
    let mut scale = 0usize;
    let mut integral = 0usize;
    for kind in kinds {
        let (width, decimal_scale) = match kind {
            Kind::Decimal(precision, scale) => (precision.saturating_sub(*scale), *scale),
            Kind::Int8 | Kind::Uint8 => (3, 0),
            Kind::Int16 | Kind::Uint16 => (5, 0),
            Kind::Int24 | Kind::Uint24 | Kind::Int32 | Kind::Uint32 => (10, 0),
            Kind::Int => (19, 0),
            Kind::Uint64 => (20, 0),
            _ => unreachable!(),
        };
        integral = integral.max(width);
        scale = scale.max(decimal_scale);
    }
    let precision = integral.checked_add(scale).ok_or_else(|| {
        Error::unsupported("UNION DECIMAL type alignment precision is not implemented")
    })?;
    if precision > 65 {
        return Err(Error::unsupported(
            "UNION DECIMAL type alignment beyond 65 digits is not implemented",
        ));
    }
    Ok(Kind::Decimal(precision, scale))
}

pub(crate) fn union_kind(
    left: &Kind,
    left_expr: Option<&Expr>,
    right: &Kind,
    right_expr: Option<&Expr>,
) -> Result<Kind> {
    if left == right {
        return Ok(left.clone());
    }
    if left_expr.is_some_and(crate::conditional::null_literal) {
        return Ok(right.clone());
    }
    if right_expr.is_some_and(crate::conditional::null_literal) {
        return Ok(left.clone());
    }
    // MO resolves the cheaper COALESCE conversion to VECF32 in either order.
    if let (Kind::Vector(n), Kind::Vector64(m)) | (Kind::Vector64(m), Kind::Vector(n)) =
        (left, right)
        && n == m
    {
        return Ok(Kind::Vector(*n));
    }
    let kinds = [left, right];
    if kinds.iter().any(|kind| kind.is_text())
        && kinds.iter().all(|kind| kind.is_text() || kind.is_number())
    {
        // MO mixedStringNumericToVarchar uses the maximum VARCHAR width.
        return Ok(Kind::Varchar(65535));
    }
    if kinds.iter().all(|kind| kind.is_number()) {
        let decimal = kinds.iter().any(|kind| matches!(kind, Kind::Decimal(..)));
        let floating = kinds
            .iter()
            .any(|kind| matches!(kind, Kind::Float | Kind::Float32));
        if decimal {
            if floating {
                // MO coalesce aligns approximate and decimal operands to DOUBLE.
                return Ok(Kind::Float);
            }
            return union_decimal_kind(&kinds);
        }
        if kinds.iter().any(|kind| **kind == Kind::Float) {
            return Ok(Kind::Float);
        }
    }
    let fallback = Expr::Identifier(Ident::new("union_branch"));
    let target = crate::conditional::validate_function(
        "coalesce",
        &[
            left_expr.unwrap_or(&fallback),
            right_expr.unwrap_or(&fallback),
        ],
        &[left.clone(), right.clone()],
        crate::bind::validate_comparison_operands,
    )?;
    // buildUnion resets implicit DATETIME casts to scale 0, but a direct
    // match of DATETIME operands keeps the first operand's scale.
    if matches!(target, Kind::DateTime(_)) && !kinds.iter().all(|k| matches!(k, Kind::DateTime(_)))
    {
        return Ok(Kind::DateTime(0));
    }
    Ok(target)
}

fn calendar_kind(kind: &Kind) -> bool {
    matches!(kind, Kind::Date | Kind::DateTime(_) | Kind::Timestamp(_))
}

#[derive(Clone)]
pub(super) struct SetCast {
    pub(super) source: Kind,
    pub(super) target: Kind,
    pub(super) exact_literal: Option<Cell>,
}

impl SetCast {
    pub(super) fn validate(&self, untyped_null: bool) -> Result<()> {
        let source = &self.source;
        let target = &self.target;
        if untyped_null
            || source == target
            || matches!((source, target), (Kind::Vector64(m), Kind::Vector(n)) if m == n)
            || (source.is_number() && *target == Kind::Bool)
            || (calendar_kind(source) && matches!(target, Kind::DateTime(_) | Kind::Timestamp(_)))
        {
            return Ok(());
        }
        if target.is_text() {
            crate::string_cast::validate(source, target.clone()).map(|_| ())
        } else if matches!(target, Kind::Decimal(..)) {
            crate::decimal::validate_cast(source, false, target.clone()).map(|_| ())
        } else if target.is_number() {
            crate::numeric_cast::validate(source, target.clone()).map(|_| ())
        } else {
            Err(Error::unsupported(
                "UNION branch result conversion is not implemented",
            ))
        }
    }

    pub(super) fn convert(&self, value: Cell, context: EvalContext<'_>) -> Result<Cell> {
        if value == Cell::Null {
            return Ok(value);
        }
        let value = self.exact_literal.clone().unwrap_or(value);
        let target = &self.target;
        if &self.source == target {
            return Ok(value);
        }
        if matches!(target, Kind::Vector(_)) {
            return crate::vector::coerce(value, target);
        }
        if *target == Kind::Bool {
            return crate::conditional::coerce_bool(value);
        }
        if let Kind::DateTime(scale) = target {
            let mut local = match value {
                Cell::Timestamp(utc) => crate::timestamp::display(&utc, context.time_zone)?,
                Cell::DateTime(local) => local,
                other => return crate::datetime::cast(other, *scale),
            };
            if *scale < 6 {
                local.truncate(if *scale == 0 { 19 } else { 20 + *scale });
            }
            return crate::datetime::cast(Cell::Text(local), 6);
        }
        if let Kind::Timestamp(scale) = target {
            return crate::timestamp::cast(value, *scale, context.time_zone);
        }
        if target.is_text() {
            crate::string_cast::convert(value, &self.source, target, context.time_zone, true)
        } else if matches!(target, Kind::Decimal(..)) {
            crate::decimal::cast(value, target)
        } else if target.is_number() {
            crate::numeric_cast::cast(value, target)
        } else {
            Err(Error::unsupported(
                "UNION branch result conversion is not implemented",
            ))
        }
    }
}
