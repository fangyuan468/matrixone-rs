//! Binding and result coercion for the supported conditional expressions.
use crate::types::*;
use sqlparser::ast::{BinaryOperator, Expr, Query, UnaryOperator, Value, Visit, Visitor};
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

pub(crate) fn string_literal_kind(expr: &Expr) -> Option<Kind> {
    match expr {
        Expr::Value(Value::SingleQuotedString(value) | Value::DoubleQuotedString(value)) => {
            Some(if value.is_empty() {
                Kind::Char(0)
            } else {
                // MO makePlan2StringConstExprWithType counts Unicode runes.
                Kind::Varchar(value.chars().count())
            })
        }
        Expr::Nested(inner) => string_literal_kind(inner),
        _ => None,
    }
}

pub(crate) fn value_kind(expr: &Expr, bound: &Kind) -> Result<Kind> {
    if boolean_expr(expr) {
        Ok(Kind::Bool)
    } else if let Some(decimal) = crate::decimal::arithmetic_literal(expr)? {
        Ok(decimal)
    } else if let Some(string) = string_literal_kind(expr) {
        Ok(string)
    } else {
        Ok(bound.clone())
    }
}

fn literal_value(expr: &Expr, input: &Kind, value: Cell) -> Result<Cell> {
    if let Kind::Decimal(precision, scale) = input {
        if crate::decimal::arithmetic_literal(expr)?.as_ref() == Some(input) {
            return Ok(crate::decimal::arithmetic_literal_value(expr)?.unwrap());
        }
        if let Some(literal) = crate::decimal::literal(expr) {
            return crate::decimal::coerce(Cell::Decimal(literal), *precision, *scale);
        }
    }
    Ok(value)
}

pub(crate) fn comparison_value(
    expr: &Expr,
    input: &Kind,
    peer: &Kind,
    value: Cell,
) -> Result<Cell> {
    if matches!(input, Kind::Decimal(..))
        && (peer.is_integer() || matches!(peer, Kind::Decimal(..)))
    {
        return literal_value(expr, input, value);
    }
    Ok(value)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum TypeClass {
    Bool,
    Int(bool, u8),
    Float32,
    Float64,
    Decimal(usize),
    Date,
    DateTime,
    Timestamp,
    Time,
    Char,
    Varchar,
    Text,
    Json,
    Binary,
    Varbinary,
    Blob,
}

fn type_class(kind: &Kind) -> Option<TypeClass> {
    if let Some((signed, bits)) = integer_type(kind) {
        return Some(TypeClass::Int(signed, bits));
    }
    Some(match kind {
        Kind::Bool => TypeClass::Bool,
        Kind::Float32 => TypeClass::Float32,
        Kind::Float => TypeClass::Float64,
        Kind::Decimal(precision, _) => TypeClass::Decimal(if *precision <= 18 {
            18
        } else if *precision <= 38 {
            38
        } else {
            76
        }),
        Kind::Date => TypeClass::Date,
        Kind::DateTime(_) => TypeClass::DateTime,
        Kind::Timestamp(_) => TypeClass::Timestamp,
        Kind::Time(_) => TypeClass::Time,
        Kind::Char(_) => TypeClass::Char,
        Kind::Varchar(_) => TypeClass::Varchar,
        Kind::Text => TypeClass::Text,
        Kind::Json => TypeClass::Json,
        Kind::Binary | Kind::FixedBinary(_) => TypeClass::Binary,
        Kind::Varbinary(_) => TypeClass::Varbinary,
        Kind::Blob => TypeClass::Blob,
        _ => return None,
    })
}

fn mysql_string(class: TypeClass) -> bool {
    matches!(
        class,
        TypeClass::Char
            | TypeClass::Varchar
            | TypeClass::Text
            | TypeClass::Binary
            | TypeClass::Varbinary
            | TypeClass::Blob
    )
}

// MO fixedImplicitTypeCast and tryToMatch: preferred casts cost one, other
// casts cost preferLevel * inputCount. Equal OIDs cost zero.
fn implicit_cast_level(source: &Kind, target: &Kind) -> Option<usize> {
    use TypeClass::*;
    let source = type_class(source)?;
    let target = type_class(target)?;
    if source == target {
        return Some(0);
    }
    let level = match (source, target) {
        (Int(ss, sb), Int(ts, tb)) if ss == ts && tb > sb => 1,
        (Int(false, sb), Int(true, 64)) if sb >= 32 => 1,
        (Int(_, sb), Float32) => usize::from(sb > 16) + 1,
        (Int(_, _), Float64 | Decimal(_)) => 1,
        (Float32, Float64) => 1,
        (Decimal(source), Decimal(target)) if target > source => 1,
        (Decimal(_), Float64) => 1,
        (Char, Varchar) | (Varchar, Char) => 1,
        (Binary, Varbinary | Blob) | (Varbinary, Binary | Blob) => 1,
        (Date, DateTime) => 1,
        (Char | Varchar, Int(true, 64)) => 1,
        (Int(_, _), Int(_, _))
        | (Int(_, _), Bool | Timestamp)
        | (Float32 | Float64, Int(_, _) | Bool)
        | (Decimal(_), Int(_, _) | Float32 | Bool | Timestamp)
        | (Date, Timestamp)
        | (DateTime, Date | Timestamp)
        | (Timestamp, Date | DateTime) => 2,
        (source, target) if mysql_string(source) && mysql_string(target) => 2,
        (source, Int(_, _)) if mysql_string(source) => 2,
        (source, Bool | Float32 | Float64 | Date | DateTime | Timestamp | Time)
            if mysql_string(source) =>
        {
            2
        }
        (source, target)
            if mysql_string(target)
                && matches!(
                    source,
                    Bool | Int(_, _)
                        | Float32
                        | Float64
                        | Decimal(_)
                        | Date
                        | DateTime
                        | Timestamp
                        | Time
                ) =>
        {
            2
        }
        _ => return None,
    };
    Some(level)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum CommonOverload {
    Case,
    Iff,
    Coalesce,
}

impl CommonOverload {
    fn candidates(self) -> &'static [Kind] {
        // Candidate order is observable when conversion costs tie.
        match self {
            Self::Case => &[
                Kind::Int8,
                Kind::Int16,
                Kind::Int32,
                Kind::Int,
                Kind::Uint8,
                Kind::Uint16,
                Kind::Uint32,
                Kind::Uint64,
                Kind::Float32,
                Kind::Float,
                Kind::Bool,
                Kind::Date,
                Kind::DateTime(0),
                Kind::Timestamp(0),
                Kind::Time(0),
                Kind::Decimal(18, 0),
                Kind::Decimal(38, 0),
                Kind::Decimal(76, 0),
                Kind::Varchar(65535),
                Kind::Char(0),
                Kind::Blob,
                Kind::Text,
                Kind::Json,
            ],
            Self::Iff => &[
                Kind::Int8,
                Kind::Int16,
                Kind::Int32,
                Kind::Int,
                Kind::Uint8,
                Kind::Uint16,
                Kind::Uint32,
                Kind::Uint64,
                Kind::Float32,
                Kind::Float,
                Kind::Bool,
                Kind::Date,
                Kind::DateTime(0),
                Kind::Varchar(65535),
                Kind::Char(0),
                Kind::Blob,
                Kind::Text,
                Kind::Json,
                Kind::Decimal(18, 0),
                Kind::Decimal(38, 0),
                Kind::Decimal(76, 0),
                Kind::Timestamp(0),
                Kind::Time(0),
            ],
            Self::Coalesce => &[
                Kind::Varchar(65535),
                Kind::Char(0),
                Kind::Int8,
                Kind::Int16,
                Kind::Int32,
                Kind::Int,
                Kind::Uint8,
                Kind::Uint16,
                Kind::Uint32,
                Kind::Uint64,
                Kind::Float32,
                Kind::Float,
                Kind::Bool,
                Kind::DateTime(0),
                Kind::Timestamp(0),
                Kind::Decimal(18, 0),
                Kind::Decimal(38, 0),
                Kind::Decimal(76, 0),
                Kind::Date,
                Kind::Time(0),
                Kind::Json,
                Kind::Blob,
                Kind::Text,
            ],
        }
    }
}

fn common_decimal(kinds: &[Kind]) -> Result<Kind> {
    let mut scale = 0;
    let mut integral = 0;
    for kind in kinds {
        match kind {
            Kind::Decimal(precision, decimal_scale) => {
                scale = scale.max(*decimal_scale);
                integral = integral.max(precision.saturating_sub(*decimal_scale));
            }
            kind if kind.is_integer() => {
                let (signed, bits) = integer_type(kind).unwrap();
                let width = match (signed, bits) {
                    (_, 8) => 3,
                    (_, 16) => 5,
                    (_, 32) => 10,
                    (true, 64) => 19,
                    (false, 64) => 20,
                    _ => unreachable!(),
                };
                integral = integral.max(width);
            }
            _ => {
                return Err(Error::unsupported(
                    "conditional DECIMAL result conversion is not implemented",
                ));
            }
        }
    }
    let precision = integral + scale;
    if precision > 76 {
        return Err(Error::new(
            20203,
            "HY000",
            "invalid argument conditional DECIMAL result width exceeds 76",
        ));
    }
    Ok(Kind::Decimal(precision, scale))
}

fn common(values: &[(&Expr, Kind)], all_null: Kind, overload: CommonOverload) -> Result<Kind> {
    let kinds: Vec<_> = values
        .iter()
        .filter(|(expr, _)| !null_literal(expr))
        .map(|(expr, kind)| value_kind(expr, kind))
        .collect::<Result<_>>()?;
    if kinds.is_empty() {
        return Ok(all_null);
    }
    if kinds.iter().all(|kind| kind == &kinds[0])
        && (overload == CommonOverload::Coalesce
            || !type_class(&kinds[0]).is_some_and(mysql_string))
    {
        // CASE/IFF still align string metadata after a direct OID match.
        return Ok(kinds[0].clone());
    }
    let same_class = type_class(&kinds[0])
        .is_some_and(|class| kinds.iter().all(|kind| type_class(kind) == Some(class)));
    if same_class {
        let class = type_class(&kinds[0]).unwrap();
        if overload != CommonOverload::Coalesce
            && !matches!(class, TypeClass::Decimal(_))
            && !mysql_string(class)
        {
            // CASE/IFF return parameters[1] after a direct non-string match.
            return Ok(kinds[0].clone());
        }
        if overload == CommonOverload::Coalesce {
            match class {
                // COALESCE DATETIME returns parameters[0] on a direct match.
                TypeClass::DateTime => return Ok(kinds[0].clone()),
                // Its direct TIME overload returns the default scale.
                TypeClass::Time => return Ok(Kind::Time(0)),
                _ => {}
            }
        }
    }
    if kinds
        .iter()
        .any(|kind| type_class(kind).is_some_and(mysql_string))
        && kinds.iter().any(Kind::is_number)
    {
        return Ok(Kind::Varchar(65535));
    }
    // TIME to calendar casts use the current UTC date in MO. Keep that
    // separate time-dependent conversion out of this shared result-type work.
    if kinds.iter().any(|kind| matches!(kind, Kind::Time(_)))
        && kinds
            .iter()
            .any(|kind| matches!(kind, Kind::Date | Kind::DateTime(_) | Kind::Timestamp(_)))
    {
        return Err(Error::unsupported(
            "conditional TIME and calendar result conversion is not implemented",
        ));
    }
    let decimal_required = kinds.iter().any(|kind| matches!(kind, Kind::Decimal(..)))
        && kinds
            .iter()
            .all(|kind| kind.is_integer() || matches!(kind, Kind::Decimal(..)));
    let mut best: Option<(usize, Kind)> = None;
    for target in overload.candidates() {
        if decimal_required && !matches!(target, Kind::Decimal(..)) {
            continue;
        }
        let mut cost = 0;
        let mut matched = true;
        for source in &kinds {
            let Some(level) = implicit_cast_level(source, target) else {
                matched = false;
                break;
            };
            cost += if level == 1 { 1 } else { level * kinds.len() };
        }
        if !matched
            || best
                .as_ref()
                .is_some_and(|(best_cost, _)| cost >= *best_cost)
        {
            continue;
        }
        let temporal_scale = |kinds: &[Kind]| {
            kinds
                .iter()
                .filter_map(|kind| match kind {
                    Kind::DateTime(scale) | Kind::Timestamp(scale) | Kind::Time(scale) => {
                        Some(*scale)
                    }
                    _ => None,
                })
                .max()
                .unwrap_or(0)
        };
        let scale = if overload == CommonOverload::Coalesce {
            temporal_scale(&kinds)
        } else {
            0
        };
        let string_width = |kinds: &[Kind]| {
            kinds
                .iter()
                .filter_map(|kind| match kind {
                    Kind::Char(width)
                    | Kind::Varchar(width)
                    | Kind::FixedBinary(width)
                    | Kind::Varbinary(width) => Some(*width),
                    Kind::Binary | Kind::Blob | Kind::Text => Some(0),
                    _ => None,
                })
                .max()
                .unwrap_or(65535)
        };
        let kind = match target {
            Kind::Decimal(..) => common_decimal(&kinds)?,
            Kind::DateTime(_) => Kind::DateTime(scale),
            Kind::Timestamp(_) => Kind::Timestamp(scale),
            Kind::Time(_) => Kind::Time(scale),
            Kind::Varchar(_) if overload != CommonOverload::Coalesce => {
                Kind::Varchar(string_width(&kinds))
            }
            Kind::Char(_) => Kind::Char(string_width(&kinds)),
            _ => target.clone(),
        };
        best = Some((cost, kind));
    }
    best.map(|(_, kind)| kind)
        .ok_or_else(|| Error::unsupported("conditional result type conversion is not implemented"))
}

fn labels(values: &[(&Expr, Kind)]) -> String {
    values
        .iter()
        .map(|(expr, kind)| crate::vector_ops::type_name(kind, expr))
        .collect::<Vec<_>>()
        .join(" ")
}

pub(crate) type ComparisonValidator = fn(&Expr, &Kind, &Expr, &Kind) -> Result<()>;

fn validate_comparison(
    left: &Expr,
    left_kind: &Kind,
    right: &Expr,
    right_kind: &Kind,
    message: &'static str,
    compare: ComparisonValidator,
) -> Result<()> {
    let left_conditional = value_kind(left, left_kind)?;
    let right_conditional = value_kind(right, right_kind)?;
    if !null_literal(left)
        && !null_literal(right)
        && (left_conditional == Kind::Bool || right_conditional == Kind::Bool)
        && !comparable(&left_conditional, &right_conditional)
    {
        return Err(Error::unsupported(message));
    }
    compare(left, &left_conditional, right, &right_conditional)
}

pub(crate) fn validate_case<F>(
    operand: Option<&Expr>,
    conditions: &[Expr],
    results: &[Expr],
    else_result: Option<&Expr>,
    validate: F,
    compare: ComparisonValidator,
) -> Result<Kind>
where
    F: Fn(&Expr) -> Result<Kind>,
{
    if conditions.is_empty() || conditions.len() != results.len() {
        return Err(bad("invalid CASE expression"));
    }
    let operand_kind = operand
        .map(|operand| {
            let bound = validate(operand)?;
            value_kind(operand, &bound)
        })
        .transpose()?;
    let mut outputs = Vec::new();
    let mut arguments = Vec::new();
    let mut invalid_condition = false;
    for (condition, result) in conditions.iter().zip(results) {
        let bound = validate(condition)?;
        let kind = value_kind(condition, &bound)?;
        if let (Some(operand), Some(operand_kind)) = (operand, &operand_kind) {
            validate_comparison(
                operand,
                operand_kind,
                condition,
                &kind,
                "CASE comparison type is not implemented",
                compare,
            )?;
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
    common(&outputs, Kind::Int8, CommonOverload::Case)
}

pub(crate) fn supports(name: &str) -> bool {
    matches!(name, "if" | "iff" | "ifnull" | "nullif" | "coalesce")
}

pub(crate) fn validate_function(
    name: &str,
    values: &[&Expr],
    kinds: &[Kind],
    compare: ComparisonValidator,
) -> Result<Kind> {
    let valid = match name {
        "if" | "iff" => values.len() == 3,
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
    if matches!(name, "if" | "iff")
        && !null_literal(values[0])
        && !(kinds[0].is_integer()
            || kinds[0] == Kind::Bool
            || text(&kinds[0])
            || matches!(kinds[0], Kind::Float | Kind::Float32))
    {
        return Err(Error::unsupported("IF condition type is not implemented"));
    }
    if name == "nullif" {
        validate_comparison(
            values[0],
            &kinds[0],
            values[1],
            &kinds[1],
            "NULLIF comparison type is not implemented",
            compare,
        )?;
    }
    let start = usize::from(matches!(name, "if" | "iff"));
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
        match name {
            "coalesce" => CommonOverload::Coalesce,
            "if" | "iff" => CommonOverload::Iff,
            "ifnull" | "nullif" => CommonOverload::Case,
            _ => unreachable!(),
        },
    )
}

pub(crate) type StringConverter =
    fn(Cell, &Kind, &Kind, &crate::time_zone::TimeZone, bool) -> Result<Cell>;

pub(crate) fn coerce(
    expr: &Expr,
    value: Cell,
    input: &Kind,
    kind: &Kind,
    zone: &crate::time_zone::TimeZone,
    convert: StringConverter,
) -> Result<Cell> {
    let value = literal_value(expr, input, value)?;
    if value == Cell::Null || input == kind {
        return Ok(value);
    }
    match kind {
        Kind::Decimal(precision, scale) => crate::decimal::coerce(value, *precision, *scale),
        Kind::Float | Kind::Float32 => crate::numeric_cast::cast(value, kind),
        kind if kind.is_integer() => crate::numeric_cast::cast(value, kind),
        Kind::Bool => coerce_bool(value),
        kind if text(kind) => {
            if matches!(value, Cell::Binary(_)) {
                Ok(value)
            } else {
                convert(value, input, kind, zone, false)
            }
        }
        kind if kind.is_binary() => convert(value, input, kind, zone, false),
        Kind::Date => match value {
            Cell::Timestamp(value) => {
                let local = crate::timestamp::display(&value, zone)?;
                crate::date::cast(Cell::Text(local))
            }
            value => crate::date::cast(value),
        },
        Kind::DateTime(scale) => match value {
            Cell::Timestamp(value) => {
                let mut local = crate::timestamp::display(&value, zone)?;
                // MO timestampToDatetime truncates instead of rounding.
                if *scale < 6 {
                    local.truncate(if *scale == 0 { 19 } else { 20 + *scale });
                }
                crate::datetime::cast(Cell::Text(local), 6)
            }
            value => crate::datetime::cast(value, *scale),
        },
        Kind::Timestamp(scale) => crate::timestamp::cast(value, *scale, zone),
        Kind::Time(scale) => crate::time::cast(value, *scale),
        _ => Err(Error::unsupported(
            "conditional result conversion is not implemented",
        )),
    }
}

pub(crate) fn coerce_bool(value: Cell) -> Result<Cell> {
    if matches!(value, Cell::Decimal(_)) {
        let nonzero = crate::decimal::compare(&value, &Cell::Int(0))?.is_ne();
        Ok(Cell::Int(i64::from(nonzero)))
    } else {
        crate::boolean::comparison(value)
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

// Older binaries cannot execute these expressions in persisted SQL views.
pub(crate) fn in_query(query: &Query) -> bool {
    struct Find;
    impl Visitor for Find {
        type Break = ();
        fn pre_visit_expr(&mut self, expr: &Expr) -> ControlFlow<()> {
            if matches!(expr, Expr::Case { .. })
                || matches!(expr, Expr::Function(f) if matches!(
                    f.name.to_string().to_ascii_lowercase().as_str(),
                    "if" | "iff" | "ifnull" | "nullif" | "coalesce"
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
