//! Pure aggregate classification, DECIMAL precision, numeric folding, and state-size helpers.
use std::ops::ControlFlow;

use sqlparser::ast::*;

use super::statistics::Statistic;
use crate::types::*;

#[derive(Clone, Copy)]
pub(crate) enum Operation {
    Count,
    Min,
    Max,
    Sum,
    Avg,
    Concat,
    Any,
    Statistic,
    Median,
    Bitwise,
}

impl Operation {
    pub(crate) fn named(name: &str) -> Option<Self> {
        Some(match name {
            "count" => Self::Count,
            "min" => Self::Min,
            "max" => Self::Max,
            "sum" => Self::Sum,
            "avg" => Self::Avg,
            "median" => Self::Median,
            "group_concat" => Self::Concat,
            "any_value" => Self::Any,
            "bit_and" | "bit_or" | "bit_xor" => Self::Bitwise,
            _ => {
                Statistic::named(name)?;
                Self::Statistic
            }
        })
    }
}

pub(crate) fn aggregate(expr: &Expr) -> bool {
    matches!(expr, Expr::Function(f) if f.over.is_none() && Operation::named(&f.name.to_string().to_ascii_lowercase()).is_some())
}

pub(crate) fn requires_group_binding(name: &str) -> bool {
    matches!(
        Operation::named(name),
        Some(Operation::Statistic | Operation::Median | Operation::Bitwise)
    )
}

pub(crate) fn requires_group_plan(ast: &impl Visit) -> bool {
    struct Find;
    impl Visitor for Find {
        type Break = ();
        fn pre_visit_expr(&mut self, expr: &Expr) -> ControlFlow<()> {
            if matches!(expr, Expr::Function(f) if requires_group_binding(&f.name.to_string().to_ascii_lowercase()))
            {
                ControlFlow::Break(())
            } else {
                ControlFlow::Continue(())
            }
        }
    }
    ast.visit(&mut Find).is_break()
}

pub(crate) fn find_aggregate(expr: &Expr) -> Option<String> {
    struct Find(usize);
    impl Visitor for Find {
        type Break = String;
        fn pre_visit_query(&mut self, _: &Query) -> ControlFlow<String> {
            self.0 += 1;
            ControlFlow::Continue(())
        }
        fn post_visit_query(&mut self, _: &Query) -> ControlFlow<String> {
            self.0 -= 1;
            ControlFlow::Continue(())
        }
        fn pre_visit_expr(&mut self, expr: &Expr) -> ControlFlow<String> {
            if self.0 == 0
                && let Expr::Function(function) = expr
                && aggregate(expr)
            {
                return ControlFlow::Break(function.name.to_string().to_ascii_lowercase());
            }
            ControlFlow::Continue(())
        }
    }
    match expr.visit(&mut Find(0)) {
        ControlFlow::Break(name) => Some(name),
        ControlFlow::Continue(()) => None,
    }
}

pub(crate) fn reject_where_aggregate(expr: &Expr) -> Result<()> {
    if let Some(name) = find_aggregate(expr) {
        return Err(Error::new(
            1149,
            "HY000",
            format!("SQL syntax error: aggregate function {name} not allowed in WHERE clause"),
        ));
    }
    Ok(())
}

pub(crate) fn ungrouped_column(label: &str) -> Error {
    Error::new(
        20302,
        "HY000",
        format!(
            "SQL syntax error: column {label:?} must appear in the GROUP BY clause or be used in an aggregate function"
        ),
    )
}

pub(crate) fn normalized(expr: &Expr) -> Expr {
    struct Normalize;
    impl VisitorMut for Normalize {
        type Break = ();
        fn pre_visit_expr(&mut self, expr: &mut Expr) -> ControlFlow<()> {
            while let Expr::Nested(inner) = expr {
                *expr = *inner.clone();
            }
            // SQL quoting is immaterial for name comparison. A compiler
            // reference must remain distinct from every user identifier.
            if let Expr::Identifier(name) = expr
                && name.quote_style != Some('[')
            {
                *name = Ident::new(crate::schema::fold_name(&name.value));
            }
            ControlFlow::Continue(())
        }
    }
    let mut expr = expr.clone();
    let _ = VisitMut::visit(&mut expr, &mut Normalize);
    expr
}

pub(crate) fn needed(query: &Query) -> bool {
    struct Find {
        found: bool,
        depth: usize,
    }
    impl Visitor for Find {
        type Break = ();
        fn pre_visit_query(&mut self, _: &Query) -> ControlFlow<()> {
            self.depth += 1;
            ControlFlow::Continue(())
        }
        fn post_visit_query(&mut self, _: &Query) -> ControlFlow<()> {
            self.depth -= 1;
            ControlFlow::Continue(())
        }
        fn pre_visit_expr(&mut self, expr: &Expr) -> ControlFlow<()> {
            if self.depth == 1 {
                self.found |= aggregate(expr);
            }
            ControlFlow::Continue(())
        }
    }
    let mut find = Find {
        found: false,
        depth: 0,
    };
    let _ = query.visit(&mut find);
    let SetExpr::Select(select) = query.body.as_ref() else {
        return false;
    };
    find.found
        || select.having.is_some()
        || !matches!(&select.group_by, GroupByExpr::Expressions(keys, _) if keys.is_empty())
}

// The current scalar binder represents these boolean expressions as integers.
pub(crate) fn boolean_expression(expr: &Expr) -> bool {
    match expr {
        Expr::Nested(inner) => boolean_expression(inner),
        Expr::Value(Value::Boolean(_))
        | Expr::IsNull(_)
        | Expr::IsNotNull(_)
        | Expr::IsUnknown(_)
        | Expr::IsNotUnknown(_)
        | Expr::InList { .. }
        | Expr::UnaryOp {
            op: UnaryOperator::Not,
            ..
        } => true,
        Expr::BinaryOp { op, .. } => matches!(
            op,
            BinaryOperator::Eq
                | BinaryOperator::NotEq
                | BinaryOperator::Gt
                | BinaryOperator::Lt
                | BinaryOperator::GtEq
                | BinaryOperator::LtEq
                | BinaryOperator::And
                | BinaryOperator::Or
        ),
        _ => false,
    }
}

pub(crate) fn decimal_literal(expr: &Expr) -> Result<Option<(Kind, Cell)>> {
    let Some(value) = crate::decimal::literal(expr) else {
        return Ok(None);
    };
    if !value.contains('.') || value.contains(['e', 'E']) {
        return Ok(None);
    }
    let scale = value.split_once('.').unwrap().1.len();
    let precision = value.bytes().filter(u8::is_ascii_digit).count();
    if precision == 0 || precision > 65 || scale > precision {
        return Err(Error::unsupported(
            "DECIMAL aggregate literal precision is not implemented",
        ));
    }
    Ok(Some((
        Kind::Decimal(precision, scale),
        crate::decimal::coerce(Cell::Decimal(value), precision, scale)?,
    )))
}

pub(crate) fn numeric_result(operation: Operation, kind: &Kind) -> Kind {
    match kind {
        Kind::Decimal(precision, scale) => {
            let precision = if *precision <= 38 { 38 } else { 65 };
            let scale = if matches!(operation, Operation::Avg) {
                (*scale).max(12).min(scale + 6)
            } else {
                *scale
            };
            Kind::Decimal(precision, scale)
        }
        _ if matches!(operation, Operation::Avg) => Kind::Float,
        Kind::Uint8 | Kind::Uint16 | Kind::Uint24 | Kind::Uint32 | Kind::Uint64 => Kind::Uint64,
        Kind::Float | Kind::Float32 => Kind::Float,
        _ => Kind::Int,
    }
}

pub(crate) fn decimal_sum_result(kind: &Kind) -> Kind {
    numeric_result(Operation::Sum, kind)
}

pub(crate) fn decimal_avg_result(kind: &Kind) -> Kind {
    numeric_result(Operation::Avg, kind)
}

pub(crate) fn group_key(kind: &Kind) -> Result<()> {
    if *kind == Kind::Json {
        return Err(Error::unsupported(
            "JSON grouping, DISTINCT and extrema are not implemented",
        ));
    }
    Ok(())
}

pub(crate) fn scalar_key(kind: &Kind) -> Result<()> {
    group_key(kind)?;
    if crate::vector_ops::is_vector(kind) {
        return Err(Error::unsupported("a scalar key is required here"));
    }
    Ok(())
}

// The equality representation widens f32 elements to exact f64 bits.
pub(crate) fn key_payload(value: &Cell) -> usize {
    match value {
        Cell::Vector(v) => v.len() * size_of::<u64>(),
        _ => crate::types::row_cell_payload(value),
    }
}

pub(crate) fn charge(bytes: &mut usize, amount: usize) -> Result<()> {
    *bytes = bytes.saturating_add(amount);
    if *bytes > MAX_RESULT {
        return Err(Error::resource("group/DISTINCT state exceeds 4 MiB"));
    }
    Ok(())
}

pub(crate) fn numeric_add(kind: &Kind, slot: &Cell, value: &Cell) -> Result<Cell> {
    let overflow = || Error::new(1264, "22003", "numeric aggregate overflow");
    match kind {
        Kind::Int | Kind::Int8 | Kind::Int16 | Kind::Int24 | Kind::Int32 => {
            let current = match slot {
                Cell::Null => 0,
                Cell::Int(v) => *v,
                _ => return Err(bad("invalid signed aggregate state")),
            };
            let Cell::Int(value) = value else {
                return Err(bad("invalid signed aggregate input"));
            };
            Ok(Cell::Int(current.checked_add(*value).ok_or_else(overflow)?))
        }
        Kind::Uint8 | Kind::Uint16 | Kind::Uint24 | Kind::Uint32 | Kind::Uint64 => {
            let current = match slot {
                Cell::Null => 0,
                Cell::UInt(v) => *v,
                _ => return Err(bad("invalid unsigned aggregate state")),
            };
            let value = match value {
                Cell::UInt(value) => *value,
                Cell::Int(value) => {
                    u64::try_from(*value).map_err(|_| bad("invalid unsigned aggregate input"))?
                }
                _ => return Err(bad("invalid unsigned aggregate input")),
            };
            Ok(Cell::UInt(current.checked_add(value).ok_or_else(overflow)?))
        }
        Kind::Float | Kind::Float32 => {
            let current = match slot {
                Cell::Null => 0.0,
                Cell::Float(v) => *v,
                _ => return Err(bad("invalid floating aggregate state")),
            };
            let Cell::Float(value) = value else {
                return Err(bad("invalid floating aggregate input"));
            };
            let sum = current + value;
            if !sum.is_finite() {
                return Err(overflow());
            }
            Ok(Cell::Float(sum))
        }
        Kind::Decimal(precision, scale) => {
            let current = match slot {
                Cell::Null => "0",
                Cell::Decimal(v) => v,
                _ => return Err(bad("invalid DECIMAL aggregate state")),
            };
            let Cell::Decimal(value) = value else {
                return Err(bad("invalid DECIMAL aggregate input"));
            };
            crate::decimal::aggregate_add(
                current,
                value,
                if *precision <= 38 { 38 } else { 65 },
                *scale,
            )
        }
        _ => Err(bad("invalid numeric aggregate kind")),
    }
}

pub(crate) fn finish_avg_cell(kind: &Kind, value: &Cell, count: i64) -> Result<Cell> {
    if count == 0 {
        return Ok(Cell::Null);
    }
    Ok(match value {
        Cell::Int(v) => Cell::Float(*v as f64 / count as f64),
        Cell::UInt(v) => Cell::Float(*v as f64 / count as f64),
        Cell::Float(v) => Cell::Float(*v / count as f64),
        Cell::Decimal(v) => {
            let Kind::Decimal(precision, scale) = numeric_result(Operation::Avg, kind) else {
                unreachable!()
            };
            crate::decimal::aggregate_avg(v, count, precision, scale)?
        }
        _ => return Err(bad("invalid AVG state")),
    })
}

#[cfg(test)]
thread_local! {
    pub(crate) static GROUP_BATCH_TRACE: std::cell::Cell<(usize, usize)> = const { std::cell::Cell::new((0, 0)) };
}
