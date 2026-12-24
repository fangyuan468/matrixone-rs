use crate::context::EvalContext;
use crate::types::*;
use sqlparser::ast::*;

pub(super) fn delete_order(
    order: &[OrderByExpr],
    schema: &Schema,
    context: EvalContext<'_>,
) -> Result<Vec<crate::sort::SortKey>> {
    order
        .iter()
        .map(|item| {
            if item.with_fill.is_some() {
                return Err(Error::unsupported("ORDER BY WITH FILL is not implemented"));
            }
            // MO binds ordinals against its delete projection: stored columns,
            // including the hidden row identity after the visible fields.
            let ordinal = crate::bind::order_position(&item.expr, schema.fields.len() + 1)
                .map_err(|e| Error::new(e.code, "HY000", e.message))?;
            let expression = match ordinal {
                Some(index) if index == schema.fields.len() => {
                    return Err(Error::unsupported(
                        "ORDER BY the hidden row identity is not implemented",
                    ));
                }
                Some(index) => Expr::Identifier(Ident::new(&schema.fields[index].name)),
                None => item.expr.clone(),
            };
            let kind = crate::bind::validate_expr_in(&expression, Some(schema), context)?;
            if kind == Kind::Json
                && !matches!(
                    crate::bind::unparenthesized(&expression),
                    Expr::BinaryOp {
                        op: BinaryOperator::Arrow,
                        ..
                    }
                )
            {
                return Err(Error::unsupported("JSON ordering is not implemented"));
            }
            Ok(crate::sort::SortKey::new(
                expression,
                item.asc,
                item.nulls_first,
            ))
        })
        .collect()
}

pub(crate) fn value_count(row: usize) -> Error {
    Error::new(
        1136,
        "21S01",
        format!("Column count doesn't match value count at row {row}"),
    )
}

pub(super) fn primary_row_key(table: &str, schema: &Schema, row: &[Cell]) -> Result<String> {
    crate::storage::primary_row_key(table, schema, row)
}

pub(crate) fn primary_value(value: &Cell, field: &Field) -> Result<String> {
    Ok(match (value, &field.kind) {
        (Cell::Int(value), Kind::Bool) => (value != &0).to_string(),
        (Cell::Int(value), _) => value.to_string(),
        (Cell::UInt(value), _) => value.to_string(),
        (Cell::Float(value), _) => value.to_string(),
        (Cell::Decimal(value) | Cell::Date(value) | Cell::Text(value), _) => value.clone(),
        (Cell::Time(value), Kind::Time(scale)) => crate::time::format(*value, *scale),
        (Cell::DateTime(value), Kind::DateTime(scale))
        | (Cell::Timestamp(value), Kind::Timestamp(scale)) => {
            let length = 19 + if *scale == 0 { 0 } else { 1 + scale };
            value
                .get(..length)
                .ok_or_else(|| storage("invalid primary date/time"))?
                .to_owned()
        }
        (Cell::Binary(value), _) => String::from_utf8_lossy(value).into_owned(),
        _ => return Err(storage("invalid primary value")),
    })
}

pub(super) fn duplicate_primary(schema: &Schema, row: &[Cell]) -> Result<Error> {
    let values = schema
        .primary
        .iter()
        .map(|&column| primary_value(&row[column], &schema.fields[column]))
        .collect::<Result<Vec<_>>>()?;
    let columns = schema
        .primary
        .iter()
        .map(|&column| schema.fields[column].name.as_str())
        .collect::<Vec<_>>();
    let (value, columns) = if columns.len() == 1 {
        (values[0].clone(), columns[0].to_owned())
    } else {
        (
            format!("({})", values.join(",")),
            format!("({})", columns.join(",")),
        )
    };
    Ok(Error::duplicate_entry(format!(
        "Duplicate entry '{value}' for key '{columns}'"
    )))
}
