use crate::types::*;
use sqlparser::ast::*;
use std::collections::HashSet;
fn join<T: std::fmt::Display>(v: &[T]) -> String {
    v.iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join(", ")
}

pub(crate) fn ident(name: &str) -> Result<String> {
    if name.is_empty()
        || name.len() > 64
        || !name.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_')
    {
        return Err(Error::unsupported(
            "identifiers must contain 1..64 ASCII letters, digits or underscores",
        ));
    }
    Ok(name.to_ascii_lowercase())
}
pub(crate) fn table_name(name: &ObjectName, database: &str) -> Result<String> {
    let parts = name
        .0
        .iter()
        .map(|i| ident(&i.value))
        .collect::<Result<Vec<_>>>()?;
    match parts.as_slice() {
        [_] if database.is_empty() => Err(Error::new(1046, "3D000", "No database selected")),
        [table] => Ok(format!("{database}.{table}")),
        [db, table] => Ok(format!("{db}.{table}")),
        _ => Err(Error::unsupported("expected database.table or table")),
    }
}
// Shared by column definitions and CAST; unsupported types stay explicit errors.
pub(crate) fn vector_kind(data_type: &DataType) -> Result<Kind> {
    if let DataType::Custom(name, sizes) = data_type
        && name.0.len() == 1
        && sizes.len() == 1
    {
        let name = name.0[0].value.to_ascii_lowercase();
        if name == "vecf32" || name == "vecf64" {
            let size = sizes[0]
                .parse::<usize>()
                .map_err(|_| bad("invalid vector dimension"))?;
            if !(1..=4096).contains(&size) {
                return Err(Error::unsupported("vector dimension must be 1..4096"));
            }
            return Ok(if name == "vecf32" {
                Kind::Vector(size)
            } else {
                Kind::Vector64(size)
            });
        }
    }
    Err(Error::unsupported(format!(
        "type {data_type} is not implemented"
    )))
}
pub(crate) fn schema(create: &CreateTable) -> Result<Schema> {
    if create.columns.is_empty() || create.columns.len() > 64 {
        return Err(Error::unsupported("table requires 1..64 columns"));
    }
    let mut fields = Vec::new();
    let mut primary = None;
    let mut names = HashSet::new();
    for (index, column) in create.columns.iter().enumerate() {
        let name = ident(&column.name.value)?;
        if !names.insert(name.clone()) {
            return Err(Error::new(1060, "42S21", "duplicate column"));
        }
        if column.collation.is_some() {
            return Err(Error::unsupported("column collation is not implemented"));
        }
        let kind = match &column.data_type {
            DataType::BigInt(None) => Kind::Int,
            DataType::Int(None) | DataType::Integer(None) => Kind::Int32,
            DataType::Double | DataType::DoublePrecision => Kind::Float,
            DataType::Text => Kind::Text,
            DataType::Varchar(length) => {
                let length = match length {
                    None => 65535,
                    Some(CharacterLength::IntegerLength { length, unit: None }) => *length,
                    _ => {
                        return Err(Error::unsupported(
                            "VARCHAR length units/MAX are not implemented",
                        ));
                    }
                };
                if !(1..=65535).contains(&length) {
                    return Err(Error::unsupported("VARCHAR length must be 1..65535"));
                }
                Kind::Varchar(length as usize)
            }
            _ => vector_kind(&column.data_type)?,
        };
        let mut nullable = true;
        let mut auto_increment = false;
        for option in &column.options {
            if option.name.is_some() {
                return Err(Error::unsupported(
                    "named column constraints are not implemented",
                ));
            }
            match &option.option {
                ColumnOption::DialectSpecific(tokens)
                    if tokens.len() == 1
                        && tokens[0].to_string().eq_ignore_ascii_case("AUTO_INCREMENT") =>
                {
                    if auto_increment || !matches!(kind, Kind::Int | Kind::Int32) {
                        return Err(Error::unsupported("AUTO_INCREMENT requires INT or BIGINT"));
                    }
                    auto_increment = true;
                }
                ColumnOption::Null | ColumnOption::Default(Expr::Value(Value::Null)) => {}
                ColumnOption::NotNull => nullable = false,
                ColumnOption::Unique {
                    is_primary: true,
                    characteristics: None,
                } => {
                    if primary.replace(index).is_some() {
                        return Err(bad("multiple primary keys"));
                    }
                    nullable = false;
                }
                _ => return Err(Error::unsupported("column option is not implemented")),
            }
        }
        fields.push(Field {
            name,
            kind,
            nullable,
            auto_increment,
        });
    }
    for constraint in &create.constraints {
        if let TableConstraint::PrimaryKey { columns, .. } = constraint {
            if columns.len() != 1
                || constraint.to_string() != format!("PRIMARY KEY ({})", join(columns))
            {
                return Err(Error::unsupported(
                    "only an unnamed single-column primary key is implemented",
                ));
            }
            let index = fields
                .iter()
                .position(|f| f.name == columns[0].value.to_ascii_lowercase())
                .ok_or_else(|| bad("unknown primary key column"))?;
            if primary.replace(index).is_some() {
                return Err(bad("multiple primary keys"));
            }
            fields[index].nullable = false;
        } else {
            return Err(Error::unsupported("table constraint is not implemented"));
        }
    }
    for (column, field) in create.columns.iter().zip(&fields) {
        if !field.nullable
            && column.options.iter().any(|option| {
                matches!(
                    option.option,
                    ColumnOption::Default(Expr::Value(Value::Null))
                )
            })
        {
            return Err(Error::new(
                1067,
                "42000",
                "DEFAULT NULL conflicts with NOT NULL or PRIMARY KEY",
            ));
        }
    }
    if let Some(primary) = primary
        && !matches!(fields[primary].kind, Kind::Int | Kind::Int32)
    {
        return Err(Error::unsupported("primary key must be INT or BIGINT"));
    }
    if create.auto_increment_offset.is_some() && !fields.iter().any(|f| f.auto_increment) {
        return Err(Error::unsupported(
            "AUTO_INCREMENT start requires an auto column",
        ));
    }
    Ok(Schema {
        fields,
        primary,
        sequence: None,
    })
}

pub(crate) fn field_index(schema: &Schema, name: &str) -> Result<usize> {
    schema
        .fields
        .iter()
        .position(|f| f.name.eq_ignore_ascii_case(name))
        .ok_or_else(|| Error::new(1054, "42S22", format!("unknown column {name}")))
}
pub(crate) fn coerce(value: Cell, field: &Field) -> Result<Cell> {
    match (&field.kind, value) {
        (_, Cell::Null) if field.nullable => Ok(Cell::Null),
        (_, Cell::Null) => Err(Error::new(
            1048,
            "23000",
            format!("column {} cannot be NULL", field.name),
        )),
        (Kind::Int, v @ Cell::Int(_))
        | (Kind::Float, v @ Cell::Float(_))
        | (Kind::Text, v @ Cell::Text(_)) => Ok(v),
        (Kind::Int32, Cell::Int(v)) if i32::try_from(v).is_ok() => Ok(Cell::Int(v)),
        (Kind::Varchar(length), Cell::Text(v)) => {
            if v.chars().count() > *length {
                Err(Error::new(
                    1406,
                    "22001",
                    format!("data too long for column {}", field.name),
                ))
            } else {
                Ok(Cell::Text(v))
            }
        }
        (Kind::Float, Cell::Int(v)) if v.unsigned_abs() <= (1 << 53) => Ok(Cell::Float(v as f64)),
        (kind @ (Kind::Vector(_) | Kind::Vector64(_)), value) => crate::vector::coerce(value, kind),
        _ => Err(Error::new(
            1264,
            "22003",
            format!("value is out of range or has wrong type for {}", field.name),
        )),
    }
}

pub(crate) fn has_variable_vector(row: &Row, schema: &Schema) -> bool {
    row.iter()
        .zip(&schema.fields)
        .any(|(value, field)| match (&field.kind, value) {
            (Kind::Vector(dimension), Cell::Vector(values)) => values.len() != *dimension,
            (Kind::Vector64(dimension), Cell::Vector64(values)) => values.len() != *dimension,
            _ => false,
        })
}
