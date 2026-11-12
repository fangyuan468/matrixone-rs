use crate::conditional::null_literal;
use crate::context::{EvalContext, Subqueries};
use crate::schema::{field_index, vector_kind};
use crate::types::*;
use sqlparser::ast::*;

pub(crate) fn args(function: &Function) -> Result<Vec<&Expr>> {
    let FunctionArguments::List(list) = &function.args else {
        return Err(Error::unsupported("function arguments are not implemented"));
    };
    let values = list
        .args
        .iter()
        .map(|a| match a {
            FunctionArg::Unnamed(FunctionArgExpr::Expr(e)) => Ok(e),
            _ => Err(Error::unsupported(
                "named or wildcard function arguments are not implemented",
            )),
        })
        .collect::<Result<Vec<_>>>()?;
    if !list.clauses.is_empty()
        || list.duplicate_treatment.is_some()
        || function.to_string()
            != format!(
                "{}({})",
                function.name,
                values
                    .iter()
                    .map(ToString::to_string)
                    .collect::<Vec<_>>()
                    .join(", ")
            )
    {
        return Err(Error::unsupported("function modifiers are not implemented"));
    }
    Ok(values)
}

fn metric_args(
    name: &str,
    values: &[&Expr],
    schema: Option<&Schema>,
    subqueries: Option<&dyn Subqueries>,
) -> Result<()> {
    let kinds = values
        .iter()
        .map(|e| validate_expr_with(e, schema, subqueries))
        .collect::<Result<Vec<_>>>()?;
    if kinds.iter().any(Kind::is_number) {
        let labels = values
            .iter()
            .zip(&kinds)
            .map(|(expr, kind)| {
                if matches!(expr, Expr::Value(Value::Null)) {
                    "ANY"
                } else {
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
                        Kind::Float => "DOUBLE",
                        Kind::Float32 => "FLOAT",
                        Kind::Decimal(..) => "DECIMAL",
                        Kind::Date => "DATE",
                        Kind::DateTime(_) => "DATETIME",
                        Kind::Timestamp(_) => "TIMESTAMP",
                        Kind::Time(_) => "TIME",
                        Kind::Json => "JSON",
                        Kind::Vector(_) => "VECF32",
                        Kind::Vector64(_) => "VECF64",
                        Kind::Text | Kind::Char(_) | Kind::Varchar(_) => "VARCHAR",
                    }
                }
            })
            .collect::<Vec<_>>()
            .join(" ");
        return Err(Error::new(
            20203,
            "HY000",
            format!("invalid argument function {name}, bad value [{labels}]"),
        ));
    }
    Ok(())
}

pub(crate) fn row_values(expr: &Expr) -> &[Expr] {
    match expr {
        Expr::Tuple(values) => values,
        _ => std::slice::from_ref(expr),
    }
}

fn reject_json(kind: &Kind) -> Result<()> {
    if *kind == Kind::Json {
        return Err(Error::unsupported("JSON operation is not implemented"));
    }
    Ok(())
}

pub(crate) fn validate_predicate(expr: &Expr, schema: Option<&Schema>) -> Result<()> {
    reject_json(&validate_expr(expr, schema)?)
}

pub(crate) fn validate_predicate_in(
    expr: &Expr,
    schema: Option<&Schema>,
    context: EvalContext<'_>,
) -> Result<()> {
    reject_json(&validate_expr_in(expr, schema, context)?)
}

fn comparable(left: &Kind, right: &Kind) -> bool {
    let text = |kind: &Kind| matches!(kind, Kind::Text | Kind::Char(_) | Kind::Varchar(_));
    (left.is_number() && right.is_number())
        || (matches!(left, Kind::Bool)
            && (matches!(right, Kind::Bool) || right.is_integer() || text(right)))
        || (matches!(right, Kind::Bool) && (left.is_integer() || text(left)))
        || (text(left) && text(right))
        || (matches!(left, Kind::Decimal(..)) && text(right))
        || (matches!(right, Kind::Decimal(..)) && text(left))
        || (matches!(left, Kind::Uint64) && text(right))
        || (matches!(right, Kind::Uint64) && text(left))
        || (matches!(left, Kind::Date)
            && (matches!(right, Kind::Date) || text(right) || right.is_integer()))
        || (matches!(right, Kind::Date) && (text(left) || left.is_integer()))
        || (matches!(left, Kind::DateTime(_))
            && (matches!(right, Kind::DateTime(_)) || text(right)))
        || (matches!(right, Kind::DateTime(_)) && text(left))
        || (matches!(left, Kind::Timestamp(_))
            && (matches!(right, Kind::Timestamp(_)) || text(right)))
        || (matches!(right, Kind::Timestamp(_)) && text(left))
        || (matches!(left, Kind::Time(_))
            && (matches!(right, Kind::Time(_)) || text(right) || right.is_number()))
        || (matches!(right, Kind::Time(_)) && (text(left) || left.is_number()))
}

fn decimal_comparison(column: &Kind, peer: &Expr, peer_kind: &Kind) -> Result<()> {
    if !matches!(column, Kind::Decimal(..)) || null_literal(peer) {
        return Ok(());
    }
    if crate::decimal::comparison_literal(peer)?.is_some()
        || matches!(
            peer,
            Expr::Value(Value::SingleQuotedString(_) | Value::DoubleQuotedString(_))
        )
        || peer_kind.is_integer()
        || matches!(peer_kind, Kind::Decimal(..))
    {
        return Ok(());
    }
    Err(Error::unsupported(
        "mixed DECIMAL comparison is not implemented",
    ))
}

pub(crate) fn validate_expr(expr: &Expr, schema: Option<&Schema>) -> Result<Kind> {
    validate_expr_with(expr, schema, None)
}

pub(crate) fn validate_expr_in(
    expr: &Expr,
    schema: Option<&Schema>,
    context: EvalContext<'_>,
) -> Result<Kind> {
    validate_expr_with(expr, schema, context.subqueries)
}

fn validate_expr_with(
    expr: &Expr,
    schema: Option<&Schema>,
    subqueries: Option<&dyn Subqueries>,
) -> Result<Kind> {
    let validate_expr =
        |expr: &Expr, schema: Option<&Schema>| validate_expr_with(expr, schema, subqueries);
    let validate_predicate = |expr: &Expr, schema: Option<&Schema>| {
        reject_json(&validate_expr_with(expr, schema, subqueries)?)
    };
    if let Some(value) = crate::variables::read(
        expr,
        true,
        true,
        true,
        false,
        "UTC",
        crate::password_policy::Policy::default(),
    ) {
        return Ok(match value? {
            Cell::Int(_) => Kind::Int,
            _ => Kind::Text,
        });
    }
    match expr {
        Expr::Identifier(name) => schema
            .map(|s| field_index(s, &name.value).map(|i| s.fields[i].kind.clone()))
            .unwrap_or_else(|| Err(bad("column requires a table"))),
        Expr::Value(Value::Number(value, _)) => {
            if value.contains(['.', 'e', 'E']) {
                Ok(Kind::Float)
            } else if value.parse::<i64>().is_err() && value.parse::<u64>().is_ok() {
                Ok(Kind::Uint64)
            } else {
                Ok(Kind::Int)
            }
        }
        Expr::Value(Value::Null | Value::SingleQuotedString(_) | Value::DoubleQuotedString(_)) => {
            Ok(Kind::Text)
        }
        Expr::Value(Value::Boolean(_)) => Ok(Kind::Int),
        Expr::Nested(inner) => validate_expr(inner, schema),
        Expr::Case {
            operand,
            conditions,
            results,
            else_result,
        } => crate::conditional::validate_case(
            operand.as_deref(),
            conditions,
            results,
            else_result.as_deref(),
            |child| validate_expr(child, schema),
        ),
        Expr::Cast {
            kind: CastKind::Cast,
            expr,
            data_type,
            format: None,
        } => {
            let input = validate_expr(expr, schema)?;
            reject_json(&input)?;
            if let Some(target) = crate::numeric_cast::target(data_type) {
                crate::numeric_cast::validate(&input, target)
            } else if *data_type == DataType::Date {
                if input.is_integer() && !null_literal(expr) {
                    return Err(Error::new(
                        20203,
                        "HY000",
                        format!(
                            "invalid argument operator cast, bad value [{} DATE]",
                            crate::vector_ops::type_name(&input, expr)
                        ),
                    ));
                }
                Ok(Kind::Date)
            } else if matches!(data_type, DataType::Bool | DataType::Boolean) {
                if !null_literal(expr)
                    && !input.is_integer()
                    && !matches!(
                        input,
                        Kind::Bool | Kind::Text | Kind::Char(_) | Kind::Varchar(_)
                    )
                {
                    return Err(Error::unsupported(
                        "CAST to BOOL from this type is not implemented",
                    ));
                }
                Ok(Kind::Bool)
            } else if let DataType::Datetime(scale) = data_type {
                if input.is_integer() && !null_literal(expr) {
                    return Err(Error::new(
                        20203,
                        "HY000",
                        format!(
                            "invalid argument operator cast, bad value [{} DATETIME]",
                            crate::vector_ops::type_name(&input, expr)
                        ),
                    ));
                }
                Ok(Kind::DateTime(crate::datetime::precision(*scale)?))
            } else if let DataType::Time(scale, TimezoneInfo::None) = data_type {
                if !null_literal(expr)
                    && !(input.is_number()
                        || matches!(
                            input,
                            Kind::Text
                                | Kind::Char(_)
                                | Kind::Varchar(_)
                                | Kind::Date
                                | Kind::DateTime(_)
                                | Kind::Time(_)
                        ))
                {
                    return Err(Error::unsupported(
                        "CAST to TIME from this type is not implemented",
                    ));
                }
                Ok(Kind::Time(crate::time::precision(*scale)?))
            } else {
                vector_kind(data_type)
            }
        }
        Expr::IsNull(e) | Expr::IsNotNull(e) => {
            validate_expr(e, schema)?;
            Ok(Kind::Int)
        }
        Expr::Like {
            expr,
            pattern,
            any,
            escape_char,
            ..
        }
        | Expr::ILike {
            expr,
            pattern,
            any,
            escape_char,
            ..
        } => {
            if *any || escape_char.is_some() {
                return Err(Error::unsupported("LIKE modifier is not implemented"));
            }
            for value in [expr, pattern] {
                let kind = validate_expr(value, schema)?;
                if !matches!(kind, Kind::Text | Kind::Char(_) | Kind::Varchar(_)) {
                    return Err(Error::unsupported("LIKE requires text operands"));
                }
            }
            Ok(Kind::Bool)
        }
        Expr::Between {
            expr, low, high, ..
        } => {
            let kind = validate_expr(expr, schema)?;
            reject_json(&kind)?;
            for bound in [low, high] {
                let bound_kind = validate_expr(bound, schema)?;
                reject_json(&bound_kind)?;
                decimal_comparison(&kind, bound, &bound_kind)?;
                decimal_comparison(&bound_kind, expr, &kind)?;
                if !null_literal(expr) && !null_literal(bound) && !comparable(&kind, &bound_kind) {
                    return Err(Error::unsupported(
                        "BETWEEN comparison between these types is not implemented",
                    ));
                }
            }
            Ok(Kind::Bool)
        }
        Expr::Exists { subquery, .. } => {
            subqueries
                .ok_or_else(|| Error::unsupported("subqueries are not implemented here"))?
                .schema(subquery)?;
            Ok(Kind::Bool)
        }
        Expr::InSubquery { expr, subquery, .. } => {
            if matches!(expr.as_ref(), Expr::Tuple(_)) {
                return Err(Error::unsupported(
                    "row-valued subqueries are not implemented",
                ));
            }
            let left = validate_expr(expr, schema)?;
            let right = subqueries
                .ok_or_else(|| Error::unsupported("subqueries are not implemented here"))?
                .schema(subquery)?;
            let [field] = right.fields.as_slice() else {
                return Err(bad("IN subquery must return one column"));
            };
            let text = |kind: &Kind| matches!(kind, Kind::Text | Kind::Char(_) | Kind::Varchar(_));
            let exact = (left.is_integer() && field.kind.is_integer())
                || (left == Kind::Bool && field.kind == Kind::Bool)
                || (text(&left) && text(&field.kind))
                || matches!(
                    (&left, &field.kind),
                    (Kind::Float | Kind::Float32, Kind::Float | Kind::Float32)
                )
                || matches!((&left, &field.kind), (Kind::Decimal(..), Kind::Decimal(..)))
                || matches!(
                    (&left, &field.kind),
                    (Kind::Date, Kind::Date)
                        | (Kind::DateTime(_), Kind::DateTime(_))
                        | (Kind::Timestamp(_), Kind::Timestamp(_))
                        | (Kind::Time(_), Kind::Time(_))
                );
            let null_subquery = matches!(subquery.body.as_ref(), SetExpr::Select(select)
                if matches!(select.projection.as_slice(), [SelectItem::UnnamedExpr(value) | SelectItem::ExprWithAlias { expr: value, .. }] if null_literal(value)));
            let scalar = |kind: &Kind| {
                kind.is_number()
                    || text(kind)
                    || matches!(
                        kind,
                        Kind::Bool
                            | Kind::Date
                            | Kind::DateTime(_)
                            | Kind::Timestamp(_)
                            | Kind::Time(_)
                    )
            };
            if !scalar(&left)
                || !scalar(&field.kind)
                || (!null_literal(expr) && !null_subquery && !exact)
            {
                return Err(Error::unsupported(
                    "IN subquery comparison between these types is not implemented",
                ));
            }
            Ok(Kind::Bool)
        }
        Expr::InList { expr, list, .. } => {
            if list.is_empty() {
                return Err(bad("IN requires a nonempty list"));
            }
            let left = row_values(expr);
            let kinds = left
                .iter()
                .map(|value| validate_expr(value, schema))
                .collect::<Result<Vec<_>>>()?;
            for kind in &kinds {
                reject_json(kind)?;
            }
            for item in list {
                let right = row_values(item);
                if left.len() != right.len() {
                    return Err(bad("IN row values have different lengths"));
                }
                for ((left, kind), right) in left.iter().zip(&kinds).zip(right) {
                    let right_kind = validate_expr(right, schema)?;
                    reject_json(&right_kind)?;
                    decimal_comparison(kind, right, &right_kind)?;
                    decimal_comparison(&right_kind, left, kind)?;
                    if !null_literal(left) && !null_literal(right) && !comparable(kind, &right_kind)
                    {
                        return Err(Error::unsupported(
                            "IN comparison between these types is not implemented",
                        ));
                    }
                }
            }
            Ok(Kind::Int)
        }
        Expr::UnaryOp {
            op: op @ (UnaryOperator::Minus | UnaryOperator::Plus),
            expr,
        } => {
            let kind = validate_expr(expr, schema)?;
            reject_json(&kind)?;
            if *op == UnaryOperator::Minus
                && matches!(expr.as_ref(), Expr::Value(Value::Number(value, _)) if !value.contains(['.', 'e', 'E']))
            {
                return Ok(Kind::Int);
            }
            if *op == UnaryOperator::Minus && kind == Kind::Uint64 {
                return Err(Error::unsupported(
                    "unsigned integer negation is not implemented",
                ));
            }
            if kind == Kind::Bool {
                let name = if *op == UnaryOperator::Minus {
                    "unary_minus"
                } else {
                    "unary_plus"
                };
                return Err(Error::new(
                    20203,
                    "HY000",
                    format!("invalid argument operator {name}, bad value [BOOL]"),
                ));
            }
            Ok(kind)
        }
        Expr::UnaryOp {
            op: UnaryOperator::Not,
            expr,
        } => {
            validate_predicate(expr, schema)?;
            Ok(Kind::Int)
        }
        Expr::BinaryOp { left, op, right } => {
            let l = validate_expr(left, schema)?;
            let r = validate_expr(right, schema)?;
            reject_json(&l)?;
            reject_json(&r)?;
            match op {
                BinaryOperator::Plus
                | BinaryOperator::Minus
                | BinaryOperator::Multiply
                | BinaryOperator::Divide => {
                    if l == Kind::Uint64 || r == Kind::Uint64 {
                        return Err(Error::unsupported(
                            "unsigned integer arithmetic is not implemented",
                        ));
                    }
                    if matches!(l, Kind::Date) || matches!(r, Kind::Date) {
                        return Err(Error::unsupported("DATE arithmetic is not implemented"));
                    }
                    if matches!(l, Kind::DateTime(_)) || matches!(r, Kind::DateTime(_)) {
                        return Err(Error::unsupported("DATETIME arithmetic is not implemented"));
                    }
                    if matches!(l, Kind::Timestamp(_)) || matches!(r, Kind::Timestamp(_)) {
                        return Err(Error::unsupported(
                            "TIMESTAMP arithmetic is not implemented",
                        ));
                    }
                    if matches!(l, Kind::Time(_)) || matches!(r, Kind::Time(_)) {
                        return Err(Error::unsupported("TIME arithmetic is not implemented"));
                    }
                    if matches!(l, Kind::Decimal(..)) || matches!(r, Kind::Decimal(..)) {
                        return Err(Error::unsupported("DECIMAL arithmetic is not implemented"));
                    }
                    if let Some(kind) = crate::vector_ops::arithmetic_kind(op, &l, &r, left, right)?
                    {
                        return Ok(kind);
                    }
                    if *op == BinaryOperator::Divide {
                        return crate::arithmetic::validate(op, left, &l, right, &r);
                    }
                    Ok(if l == Kind::Float32 && r == Kind::Float32 {
                        Kind::Float32
                    } else if matches!(l, Kind::Float | Kind::Float32)
                        || matches!(r, Kind::Float | Kind::Float32)
                    {
                        Kind::Float
                    } else {
                        Kind::Int
                    })
                }
                BinaryOperator::MyIntegerDivide | BinaryOperator::Modulo => {
                    crate::arithmetic::validate(op, left, &l, right, &r)
                }
                BinaryOperator::Eq
                | BinaryOperator::NotEq
                | BinaryOperator::Gt
                | BinaryOperator::Lt
                | BinaryOperator::GtEq
                | BinaryOperator::LtEq => {
                    if (matches!(l, Kind::Bool) || matches!(r, Kind::Bool))
                        && !null_literal(left)
                        && !null_literal(right)
                        && !comparable(&l, &r)
                    {
                        return Err(Error::unsupported(
                            "BOOL comparison type is not implemented",
                        ));
                    }
                    decimal_comparison(&l, right, &r)?;
                    decimal_comparison(&r, left, &l)?;
                    Ok(Kind::Int)
                }
                BinaryOperator::And | BinaryOperator::Or => Ok(Kind::Int),
                _ => Err(Error::unsupported("expression operator is not implemented")),
            }
        }
        Expr::Substring {
            expr,
            substring_from,
            substring_for,
            ..
        } => {
            let values = crate::string_functions::substring_args(
                expr,
                substring_from.as_deref(),
                substring_for.as_deref(),
            )?;
            let kinds = values
                .iter()
                .map(|value| {
                    let kind = validate_expr(value, schema)?;
                    reject_json(&kind)?;
                    Ok(kind)
                })
                .collect::<Result<Vec<_>>>()?;
            crate::string_functions::validate("substring", &values, &kinds)
        }
        Expr::Function(f) => {
            let values = args(f)?;
            let kinds = values
                .iter()
                .map(|value| {
                    let kind = validate_expr(value, schema)?;
                    reject_json(&kind)?;
                    Ok(kind)
                })
                .collect::<Result<Vec<_>>>()?;
            match f.name.to_string().to_ascii_lowercase().as_str() {
                name if crate::temporal_components::is_component(name) => {
                    crate::temporal_components::validate(name, &values, &kinds)
                }
                "mod" if values.len() == 2 => crate::arithmetic::validate(
                    &BinaryOperator::Modulo,
                    values[0],
                    &kinds[0],
                    values[1],
                    &kinds[1],
                ),
                name @ ("if" | "ifnull" | "nullif" | "coalesce") => {
                    crate::conditional::validate_function(name, &values, &kinds)
                }
                name if crate::string_functions::is_string_function(name) => {
                    crate::string_functions::validate(name, &values, &kinds)
                }
                "subvector" if (2..=3).contains(&values.len()) => {
                    let kind = validate_expr(values[0], schema)?;
                    for value in &values[1..] {
                        if crate::vector_ops::is_vector(&validate_expr(value, schema)?) {
                            return Err(Error::unsupported("vector slice index must be numeric"));
                        }
                    }
                    match kind {
                        Kind::Vector64(_) => Ok(Kind::Vector64(65535)),
                        Kind::Vector(_) | Kind::Text | Kind::Char(_) | Kind::Varchar(_) => {
                            Ok(Kind::Vector(65535))
                        }
                        _ => Err(Error::unsupported("subvector requires a vector")),
                    }
                }
                name @ ("abs" | "sqrt") if values.len() == 1 => {
                    let kind = validate_expr(values[0], schema)?;
                    match (name, kind) {
                        ("abs", kind @ (Kind::Vector(_) | Kind::Vector64(_))) => Ok(kind),
                        ("sqrt", Kind::Vector(_) | Kind::Vector64(_)) => Ok(Kind::Vector64(65535)),
                        _ => Err(Error::unsupported(
                            "scalar abs and sqrt are not implemented",
                        )),
                    }
                }
                "l2_distance" | "l2_distance_sq" if values.len() == 2 => {
                    for e in values {
                        validate_expr(e, schema)?;
                    }
                    Ok(Kind::Float)
                }
                name @ ("inner_product" | "cosine_similarity" | "cosine_distance")
                    if values.len() == 2 =>
                {
                    metric_args(name, &values, schema, subqueries)?;
                    Ok(Kind::Float)
                }
                name @ ("summation" | "l1_norm" | "l2_norm") if values.len() == 1 => {
                    metric_args(name, &values, schema, subqueries)?;
                    Ok(Kind::Float)
                }
                "normalize_l2" if values.len() == 1 => {
                    metric_args("normalize_l2", &values, schema, subqueries)?;
                    Ok(match validate_expr(values[0], schema)? {
                        kind @ (Kind::Vector(_) | Kind::Vector64(_)) => kind,
                        _ => Kind::Vector(65535),
                    })
                }
                "vector_dims" if values.len() == 1 => {
                    validate_expr(values[0], schema)?;
                    Ok(Kind::Int)
                }
                "version" | "database" if values.is_empty() => Ok(Kind::Text),
                "current_role" | "current_role_name" if values.is_empty() => {
                    Ok(Kind::Varchar(65535))
                }
                "current_role" | "current_role_name" => Err(bad("invalid function arguments")),
                "last_insert_id" if values.is_empty() => Ok(Kind::Int),
                _ => Err(Error::unsupported("function is not implemented")),
            }
        }
        _ => Err(Error::unsupported("expression is not implemented")),
    }
}
