use crate::context::EvalContext;
use crate::expr::eval;
use crate::schema::coerce;
use crate::schema::field_index;
use crate::types::*;
use sqlparser::ast::*;
use std::collections::HashSet;

fn current_timestamp_assignment(
    field: &Field,
    expression_scale: Option<usize>,
    context: EvalContext<'_>,
) -> Result<Cell> {
    if !matches!(field.kind, Kind::Timestamp(_) | Kind::DateTime(_)) {
        return Err(storage("invalid CURRENT_TIMESTAMP column"));
    }
    // Keep microseconds when the expression has no explicit FSP. The target
    // assignment performs the same rounding as an explicit CURRENT_TIMESTAMP().
    let Cell::DateTime(utc) = crate::temporal_conversion::utc_timestamp(
        context.statement_time,
        expression_scale.unwrap_or(6),
    )?
    else {
        unreachable!()
    };
    coerce_in_session(Cell::Timestamp(utc), field, context)
}

pub(super) fn default_assignment(field: &Field, context: EvalContext<'_>) -> Result<Cell> {
    match &field.default {
        Some(default) if default.sql == "current_timestamp" => {
            current_timestamp_assignment(field, default.timestamp_scale, context)
        }
        Some(default) => Ok(default.value.clone()),
        None if field.nullable || field.auto_increment => Ok(Cell::Null),
        None => Err(Error::new(
            20301,
            "HY000",
            format!(
                "invalid input: invalid default value for column '{}'",
                field.name
            ),
        )),
    }
}

fn auto_increment_null(field: &Field) -> Error {
    Error::new(
        3819,
        "HY000",
        format!(
            "constraint violation: Column '{}' cannot be null",
            field.name
        ),
    )
}

pub(super) fn coerce_in_session(
    value: Cell,
    field: &Field,
    context: EvalContext<'_>,
) -> Result<Cell> {
    match (value, &field.kind) {
        // INSERT bypasses this branch so its NULL can still allocate a sequence value.
        (Cell::Null, _) if field.auto_increment => Err(auto_increment_null(field)),
        (Cell::Null, _) => coerce(Cell::Null, field),
        (value, Kind::Timestamp(scale)) => {
            crate::timestamp::assignment(value, *scale, context.time_zone)
        }
        (Cell::Timestamp(utc), Kind::DateTime(scale)) => {
            let local = crate::timestamp::display(&utc, context.time_zone)?;
            crate::datetime::assignment(Cell::Text(local), *scale)
        }
        (value, _) => coerce(value, field),
    }
}

pub(super) fn bind_timestamp_default(field: &mut Field, context: EvalContext<'_>) -> Result<()> {
    if let Kind::Timestamp(scale) = field.kind
        && let Some(default) = &mut field.default
        && default.sql != "current_timestamp"
    {
        default.value =
            crate::timestamp::assignment(default.value.clone(), scale, context.time_zone)?;
    }
    Ok(())
}

pub(super) fn creation_time(context: EvalContext<'_>) -> Result<String> {
    let now = crate::temporal_conversion::utc_timestamp(context.statement_time, 0)?;
    let Cell::Timestamp(value) =
        crate::timestamp::assignment(now, 0, &crate::time_zone::TimeZone::utc())?
    else {
        unreachable!()
    };
    Ok(value)
}

pub(super) fn assignment(
    expr: &Expr,
    field: &Field,
    schema: Option<&Schema>,
    row: &[Cell],
    context: EvalContext<'_>,
) -> Result<Cell> {
    if crate::schema::is_default(expr) {
        return default_assignment(field, context);
    }
    if field.kind.is_binary() || field.kind.is_text() {
        let input = crate::bind::validate_string_conversion(expr, schema, context)?;
        crate::string_cast::validate(&input, field.kind.clone())?;
        if field.kind.is_text()
            && schema.is_none()
            && matches!(expr, Expr::Value(Value::Number(..)))
        {
            // SetInsertValueString preserves direct numeric spelling instead
            // of first rounding it through the general DECIMAL/DOUBLE path.
            return crate::string_cast::insert_text(
                expr,
                Cell::Null,
                &input,
                &field.kind,
                context.time_zone,
            );
        }
        let value = crate::string_functions::expansion_value(expr, &|expr| {
            eval(expr, schema, row, context)
        })?;
        if field.kind.is_text() && schema.is_none() {
            return crate::string_cast::insert_text(
                expr,
                value,
                &input,
                &field.kind,
                context.time_zone,
            );
        }
        // Already bound against the actual schema. Binding without a row
        // schema identifies scalar constants without evaluating them again.
        let column = crate::bind::validate_expr(expr, None).is_err();
        return crate::string_cast::convert_assignment(
            value,
            &input,
            &field.kind,
            context.time_zone,
            column,
        );
    }
    if schema.is_none()
        && field.kind.is_integer()
        && matches!(expr, Expr::Value(Value::Number(value, _)) if value.contains(['.', 'e', 'E']))
    {
        // MO checks a bare VALUES float before converting it toward zero.
        // Other expressions retain the general numeric assignment rounding.
        let Cell::Float(value) = eval(expr, schema, row, context)? else {
            unreachable!()
        };
        crate::numeric_cast::cast(Cell::Float(value), &field.kind)?;
        return crate::numeric_cast::cast(Cell::Float(value.trunc()), &field.kind);
    }
    if (field.kind.is_integer() || matches!(field.kind, Kind::Float | Kind::Float32))
        && let Some(value) = crate::string_functions::binary_number(expr)
    {
        return crate::numeric_cast::cast(value?, &field.kind);
    }
    if field.kind == Kind::Uint64
        && let Some(value) = crate::decimal::literal(expr)
        && !value.contains(['.', 'e', 'E'])
    {
        return value.parse().map(Cell::UInt).map_err(|_| {
            Error::new(
                1690,
                "22001",
                format!("data out of range: data type uint64, value '{value}'"),
            )
        });
    }
    if matches!(field.kind, Kind::Decimal(..) | Kind::Time(_))
        && let Some(value) = crate::decimal::literal(expr)
    {
        return Ok(Cell::Decimal(value));
    }
    let value = eval(expr, schema, row, context)?;
    if schema.is_none()
        && matches!(field.kind, Kind::Vector(_) | Kind::Vector64(_))
        && let Cell::Binary(bytes) = &value
        && crate::bind::validate_expr_in(expr, schema, context)? == Kind::Blob
    {
        return crate::vector::from_blob(bytes, &field.kind);
    }
    Ok(value)
}

// Index-lock admission uses precisely the same conversion as the DML owner.
// Only side-effect-free literals are admitted; other expressions keep the
// conservative exclusive writer path.
pub(crate) fn index_lock_literal(
    expr: &Expr,
    field: &Field,
    context: EvalContext<'_>,
) -> Option<Cell> {
    if !matches!(expr, Expr::Value(Value::Number(..) | Value::Null))
        && !(matches!(field.kind, Kind::Varchar(_))
            && matches!(expr, Expr::Value(Value::SingleQuotedString(_))))
    {
        return None;
    }
    let value = assignment(expr, field, None, &[], context).ok()?;
    coerce_in_session(value, field, context).ok()
}

pub(crate) fn validate_projected_assignment(
    expression: &Expr,
    input: &Kind,
    field: &Field,
    context: EvalContext<'_>,
) -> Result<()> {
    if crate::schema::is_default(expression) {
        return default_assignment(field, context).map(|_| ());
    }
    if field.kind.is_text() || field.kind.is_binary() {
        crate::string_cast::validate(input, field.kind.clone())?;
    }
    if matches!(field.kind, Kind::Decimal(..))
        && matches!(input, Kind::Float | Kind::Float32)
        && crate::decimal::literal(expression).is_none()
    {
        return Err(Error::unsupported(
            "DECIMAL assignment from floating expression is not implemented",
        ));
    }
    Ok(())
}

pub(super) fn projected_assignment(
    expression: &Expr,
    projected: &Cell,
    input: &Kind,
    field: &Field,
    context: EvalContext<'_>,
) -> Result<Cell> {
    if crate::schema::is_default(expression) {
        return default_assignment(field, context);
    }
    if field.kind.is_binary() || field.kind.is_text() {
        let value =
            crate::string_functions::expansion_value(expression, &|_| Ok(projected.clone()))?;
        let column = crate::bind::validate_expr(expression, None).is_err();
        return crate::string_cast::convert_assignment(
            value,
            input,
            &field.kind,
            context.time_zone,
            column,
        );
    }
    if (field.kind.is_integer() || matches!(field.kind, Kind::Float | Kind::Float32))
        && let Some(value) = crate::string_functions::binary_number(expression)
    {
        return crate::numeric_cast::cast(value?, &field.kind);
    }
    if field.kind == Kind::Uint64
        && let Some(value) = crate::decimal::literal(expression)
        && !value.contains(['.', 'e', 'E'])
    {
        return value.parse().map(Cell::UInt).map_err(|_| {
            Error::new(
                1690,
                "22001",
                format!("data out of range: data type uint64, value '{value}'"),
            )
        });
    }
    if matches!(field.kind, Kind::Decimal(..) | Kind::Time(_))
        && let Some(value) = crate::decimal::literal(expression)
    {
        return Ok(Cell::Decimal(value));
    }
    Ok(projected.clone())
}

pub(crate) fn update_assignments<'a>(
    assignments: &'a [Assignment],
    schema: &Schema,
    context: EvalContext<'_>,
    allow_auto_increment: bool,
) -> Result<Vec<(usize, &'a Expr)>> {
    let mut targets = HashSet::new();
    let mut bound = Vec::with_capacity(assignments.len());
    for assignment in assignments {
        check_cancel(context.cancel)?;
        let AssignmentTarget::ColumnName(name) = &assignment.target else {
            return Err(Error::unsupported("tuple assignment is not implemented"));
        };
        if name.0.len() != 1 {
            return Err(Error::unsupported(
                "qualified assignment is not implemented",
            ));
        }
        let index = field_index(schema, &name.0[0].value)?;
        let field = &schema.fields[index];
        if (field.auto_increment && !allow_auto_increment) || !targets.insert(index) {
            return Err(Error::unsupported(
                "primary-key/auto-increment updates or duplicate assignments are not implemented",
            ));
        }
        if crate::schema::is_default(&assignment.value) {
            default_assignment(field, context)?;
        } else {
            let kind = if field.kind.is_text() || field.kind.is_binary() {
                let input = crate::bind::validate_string_conversion(
                    &assignment.value,
                    Some(schema),
                    context,
                )?;
                crate::string_cast::validate(&input, field.kind.clone())?
            } else {
                crate::bind::validate_expr_in(&assignment.value, Some(schema), context)?
            };
            if matches!(field.kind, Kind::Decimal(..))
                && matches!(kind, Kind::Float | Kind::Float32)
                && crate::decimal::literal(&assignment.value).is_none()
            {
                return Err(Error::unsupported(
                    "DECIMAL assignment from floating expression is not implemented",
                ));
            }
        }
        bound.push((index, &assignment.value));
    }
    Ok(bound)
}

pub(super) fn apply_on_update(
    updated: &mut Row,
    schema: &Schema,
    assigned: impl Fn(usize) -> bool,
    context: EvalContext<'_>,
) -> Result<()> {
    for (index, field) in schema.fields.iter().enumerate() {
        let Some(on_update) = &field.on_update else {
            continue;
        };
        if assigned(index) {
            continue;
        }
        updated[index] = current_timestamp_assignment(field, on_update.scale, context)?;
    }
    Ok(())
}

pub(crate) fn updated_row(
    row: &[Cell],
    assignments: &[(usize, &Expr)],
    schema: &Schema,
    context: EvalContext<'_>,
) -> Result<Row> {
    let mut updated = row.to_vec();
    // Explicit and automatic assignments all read the original row, matching
    // MO's update projection rather than observing assignment order.
    for (index, expression) in assignments {
        updated[*index] = coerce_in_session(
            assignment(
                expression,
                &schema.fields[*index],
                Some(schema),
                row,
                context,
            )?,
            &schema.fields[*index],
            context,
        )?;
    }
    apply_on_update(
        &mut updated,
        schema,
        |index| assignments.iter().any(|(assigned, _)| *assigned == index),
        context,
    )?;
    Ok(updated)
}

#[derive(Clone)]
pub(crate) struct UpdateAssignment {
    pub column: usize,
    pub expression: Expr,
    pub position: usize,
}
