//! Binding and result coercion for the supported conditional expressions.
use crate::types::*;
use sqlparser::ast::{
    BinaryOperator, Expr, FunctionArg, FunctionArgExpr, FunctionArguments, Query, UnaryOperator,
    Value, Visit, Visitor,
};
use std::ops::ControlFlow;

pub(crate) fn null_literal(expr: &Expr) -> bool {
    match expr {
        Expr::Value(Value::Null) => true,
        Expr::Nested(inner) => null_literal(inner),
        _ => false,
    }
}

fn text(kind: &Kind) -> bool {
    matches!(kind, Kind::Text | Kind::Char(_) | Kind::Varchar(_))
}

fn comparable(left: &Kind, right: &Kind) -> bool {
    (left.is_integer() && right.is_integer())
        || (*left == Kind::Bool && *right == Kind::Bool)
        || (text(left) && text(right))
        || (left.is_binary() && right.is_binary())
}

fn integer_type(kind: &Kind) -> Option<(bool, u8)> {
    Some(match kind {
        Kind::Int8 => (true, 8),
        Kind::Uint8 => (false, 8),
        Kind::Int16 => (true, 16),
        Kind::Uint16 => (false, 16),
        Kind::Int24 | Kind::Int32 => (true, 32),
        Kind::Uint24 | Kind::Uint32 => (false, 32),
        Kind::Int => (true, 64),
        Kind::Uint64 => (false, 64),
        _ => return None,
    })
}

// The shared binder uses integer kinds for some predicates. Conditional
// result metadata and comparison validation need their boolean SQL type.
pub(crate) fn boolean_expr(expr: &Expr) -> bool {
    match expr {
        Expr::Value(Value::Boolean(_)) => true,
        Expr::Nested(inner) => boolean_expr(inner),
        Expr::IsNull(_)
        | Expr::IsNotNull(_)
        | Expr::IsUnknown(_)
        | Expr::IsNotUnknown(_)
        | Expr::InList { .. } => true,
        Expr::UnaryOp {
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

fn conditional_kind(expr: &Expr, kind: &Kind) -> Kind {
    if boolean_expr(expr) {
        Kind::Bool
    } else {
        kind.clone()
    }
}

fn common(values: &[(&Expr, Kind)], all_null: Kind) -> Result<Kind> {
    let kinds: Vec<_> = values
        .iter()
        .filter(|(expr, _)| !null_literal(expr))
        .map(|(expr, kind)| conditional_kind(expr, kind))
        .collect();
    if kinds.is_empty() {
        return Ok(all_null);
    }
    if kinds[0].is_binary() && kinds.iter().all(|kind| *kind == kinds[0]) {
        return Ok(kinds[0].clone());
    }
    if kinds.iter().any(text) {
        if kinds.iter().all(|kind| text(kind) || kind.is_integer()) {
            return Ok(Kind::Varchar(65535));
        }
    } else if kinds.iter().all(|kind| *kind == Kind::Bool) {
        return Ok(Kind::Bool);
    } else if kinds.iter().all(|kind| kind.is_integer()) {
        if kinds.iter().all(|kind| *kind == kinds[0]) {
            return Ok(kinds[0].clone());
        }
        let mut signed = 0;
        let mut unsigned = 0;
        for kind in &kinds {
            let (is_signed, bits) = integer_type(kind).unwrap();
            if is_signed {
                signed = signed.max(bits);
            } else {
                unsigned = unsigned.max(bits);
            }
        }
        // MO's mixed signed/unsigned result can be FLOAT or DOUBLE even
        // when a wider integer could represent every value. Do not guess.
        if signed > 0 && unsigned > 0 {
            return Err(Error::unsupported(
                "mixed signed and unsigned conditional results are not implemented",
            ));
        }
        let bits = signed.max(unsigned);
        return Ok(match (signed > 0, bits) {
            (true, 8) => Kind::Int8,
            (true, 16) => Kind::Int16,
            (true, 32) => Kind::Int32,
            (true, 64) => Kind::Int,
            (false, 8) => Kind::Uint8,
            (false, 16) => Kind::Uint16,
            (false, 32) => Kind::Uint32,
            (false, 64) => Kind::Uint64,
            _ => {
                return Err(Error::unsupported(
                    "conditional integer type is not implemented",
                ));
            }
        });
    }
    Err(Error::unsupported(
        "conditional result type conversion is not implemented",
    ))
}

fn labels(values: &[(&Expr, Kind)]) -> String {
    values
        .iter()
        .map(|(expr, kind)| crate::vector_ops::type_name(kind, expr))
        .collect::<Vec<_>>()
        .join(" ")
}

pub(crate) fn validate_case<F>(
    operand: Option<&Expr>,
    conditions: &[Expr],
    results: &[Expr],
    else_result: Option<&Expr>,
    validate: F,
) -> Result<Kind>
where
    F: Fn(&Expr) -> Result<Kind>,
{
    if conditions.is_empty() || conditions.len() != results.len() {
        return Err(bad("invalid CASE expression"));
    }
    let operand_kind = operand.map(&validate).transpose()?;
    let mut outputs = Vec::new();
    let mut arguments = Vec::new();
    let mut invalid_condition = false;
    for (condition, result) in conditions.iter().zip(results) {
        let kind = validate(condition)?;
        if let (Some(operand), Some(operand_kind)) = (operand, &operand_kind) {
            if !null_literal(operand)
                && !null_literal(condition)
                && !comparable(
                    &conditional_kind(operand, operand_kind),
                    &conditional_kind(condition, &kind),
                )
            {
                return Err(Error::unsupported(
                    "CASE comparison type is not implemented",
                ));
            }
        } else if null_literal(condition) || !(kind.is_integer() || kind == Kind::Bool) {
            invalid_condition = true;
        }
        let result_kind = validate(result)?;
        arguments.push((condition, kind));
        arguments.push((result, result_kind.clone()));
        outputs.push((result, result_kind));
    }
    if let Some(result) = else_result {
        let kind = validate(result)?;
        arguments.push((result, kind.clone()));
        outputs.push((result, kind));
    }
    if invalid_condition {
        return Err(Error::new(
            20203,
            "HY000",
            format!(
                "invalid argument operator case, bad value [{}]",
                labels(&arguments)
            ),
        ));
    }
    common(&outputs, Kind::Int8)
}

pub(crate) fn validate_function(name: &str, values: &[&Expr], kinds: &[Kind]) -> Result<Kind> {
    let valid = match name {
        "if" => values.len() == 3,
        "ifnull" | "nullif" => values.len() == 2,
        "coalesce" => !values.is_empty(),
        _ => false,
    };
    if !valid {
        if matches!(name, "ifnull" | "nullif") {
            let prefix = if name == "ifnull" {
                "ifnull function"
            } else {
                "nullif"
            };
            return Err(Error::new(
                20203,
                "HY000",
                format!(
                    "invalid argument {prefix} need two args, bad value {}",
                    values.len()
                ),
            ));
        }
        let pairs = values
            .iter()
            .copied()
            .zip(kinds.iter().cloned())
            .collect::<Vec<_>>();
        return Err(Error::new(
            20203,
            "HY000",
            format!(
                "invalid argument function {name}, bad value [{}]",
                labels(&pairs)
            ),
        ));
    }
    if name == "if"
        && !null_literal(values[0])
        && !(kinds[0].is_integer()
            || kinds[0] == Kind::Bool
            || text(&kinds[0])
            || matches!(kinds[0], Kind::Float | Kind::Float32))
    {
        return Err(Error::unsupported("IF condition type is not implemented"));
    }
    if name == "nullif"
        && !null_literal(values[0])
        && !null_literal(values[1])
        && !comparable(
            &conditional_kind(values[0], &kinds[0]),
            &conditional_kind(values[1], &kinds[1]),
        )
    {
        return Err(Error::unsupported(
            "NULLIF comparison type is not implemented",
        ));
    }
    let start = usize::from(name == "if");
    let end = if name == "nullif" { 1 } else { values.len() };
    let pairs = values[start..end]
        .iter()
        .copied()
        .zip(kinds[start..end].iter().cloned())
        .collect::<Vec<_>>();
    common(
        &pairs,
        if name == "coalesce" {
            Kind::Varchar(65535)
        } else {
            Kind::Int8
        },
    )
}

pub(crate) fn coerce(value: Cell, kind: &Kind) -> Result<Cell> {
    match value {
        Cell::Null => Ok(Cell::Null),
        Cell::Binary(value) if kind.is_binary() || text(kind) => Ok(Cell::Binary(value)),
        Cell::Text(value) if text(kind) => Ok(Cell::Text(value)),
        Cell::Int(value) if text(kind) => Ok(Cell::Text(value.to_string())),
        Cell::UInt(value) if text(kind) => Ok(Cell::Text(value.to_string())),
        Cell::Int(value) if *kind == Kind::Uint64 => u64::try_from(value)
            .map(Cell::UInt)
            .map_err(|_| Error::unsupported("conditional unsigned conversion failed")),
        Cell::Int(value) if kind.is_integer() || *kind == Kind::Bool => Ok(Cell::Int(value)),
        Cell::UInt(value) if *kind == Kind::Uint64 => Ok(Cell::UInt(value)),
        Cell::UInt(value) if kind.is_integer() => i64::try_from(value)
            .map(Cell::Int)
            .map_err(|_| Error::unsupported("conditional integer conversion failed")),
        _ => Err(Error::unsupported(
            "conditional result conversion is not implemented",
        )),
    }
}

pub(crate) fn if_truth(value: Cell) -> Result<bool> {
    match value {
        Cell::Null => Ok(false),
        Cell::Float(value) => Ok(value != 0.0),
        value => match crate::boolean::comparison(value)? {
            Cell::Null => Ok(false),
            Cell::Int(value) => Ok(value != 0),
            _ => Err(Error::unsupported("IF condition type is not implemented")),
        },
    }
}

pub(crate) fn label(expr: &Expr) -> Option<String> {
    fn argument(expr: &Expr) -> String {
        use sqlparser::ast::Value;
        match expr {
            Expr::Value(Value::Null) => "null".into(),
            Expr::Value(Value::SingleQuotedString(value) | Value::DoubleQuotedString(value)) => {
                value.clone()
            }
            Expr::BinaryOp { left, op, right } => {
                format!(
                    "{} {} {}",
                    argument(left),
                    op.to_string().to_ascii_lowercase(),
                    argument(right)
                )
            }
            _ => label(expr).unwrap_or_else(|| expr.to_string()),
        }
    }
    match expr {
        Expr::Case {
            operand,
            conditions,
            results,
            else_result,
        } => {
            let mut result = "case".to_string();
            if let Some(operand) = operand {
                result.push(' ');
                result.push_str(&argument(operand));
            }
            for (condition, value) in conditions.iter().zip(results) {
                result.push_str(&format!(
                    " when {} then {}",
                    argument(condition),
                    argument(value)
                ));
            }
            if let Some(value) = else_result {
                result.push_str(&format!(" else {}", argument(value)));
            }
            result.push_str(" end");
            Some(result)
        }
        Expr::Function(function)
            if matches!(
                function.name.to_string().to_ascii_lowercase().as_str(),
                "if" | "ifnull" | "nullif" | "coalesce"
            ) =>
        {
            let FunctionArguments::List(list) = &function.args else {
                return None;
            };
            let args = list
                .args
                .iter()
                .map(|arg| match arg {
                    FunctionArg::Unnamed(FunctionArgExpr::Expr(expr)) => Some(argument(expr)),
                    _ => None,
                })
                .collect::<Option<Vec<_>>>()?;
            Some(format!("{}({})", function.name, args.join(", ")))
        }
        _ => None,
    }
}

// Older binaries cannot execute these expressions in persisted SQL views.
pub(crate) fn in_query(query: &Query) -> bool {
    struct Find;
    impl Visitor for Find {
        type Break = ();
        fn pre_visit_expr(&mut self, expr: &Expr) -> ControlFlow<()> {
            if matches!(expr, Expr::Case { .. })
                || matches!(expr, Expr::Function(f) if matches!(
                    f.name.to_string().to_ascii_lowercase().as_str(),
                    "if" | "ifnull" | "nullif" | "coalesce"
                ))
            {
                ControlFlow::Break(())
            } else {
                ControlFlow::Continue(())
            }
        }
    }
    query.visit(&mut Find).is_break()
}
