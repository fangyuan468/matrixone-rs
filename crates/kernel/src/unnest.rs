//! Bounded UNNEST table-function rows over the shared JSON path evaluator.
use crate::context::EvalContext;
use crate::types::*;
use serde_json::Value;
use sqlparser::ast::{Expr, Value as SqlValue};
use std::sync::atomic::AtomicBool;

#[derive(Clone)]
pub(crate) struct Plan {
    document: Option<Value>,
    path: String,
    outer: bool,
    column: String,
}

pub(crate) fn column_name(expression: &Expr) -> String {
    if matches!(crate::bind::unparenthesized(expression), Expr::Value(_)) {
        "UNNEST_DEFAULT".into()
    } else {
        crate::labels::expression(expression)
    }
}

fn field(name: &str, kind: Kind) -> Field {
    Field {
        origin_name: None,
        name: name.into(),
        kind,
        nullable: true,
        auto_increment: false,
        sequence_slot: None,
        default: None,
        on_update: None,
        float_display: None,
        comment: String::new(),
    }
}

fn schema() -> Schema {
    Schema {
        fields: vec![
            field("col", Kind::Varchar(65535)),
            field("seq", Kind::Int32),
            field("key", Kind::Varchar(65535)),
            field("path", Kind::Varchar(65535)),
            field("index", Kind::Int32),
            field("value", Kind::Json),
            field("this", Kind::Json),
        ],
        id: None,
        database_id: None,
        primary_id: None,
        primary: vec![],
        indexes: vec![],
        foreign_keys: vec![],
        sequence: None,
        created_time: None,
        comment: String::new(),
        view: false,
    }
}

fn literal_text(expression: &Expr) -> Option<&str> {
    match crate::bind::unparenthesized(expression) {
        Expr::Value(SqlValue::SingleQuotedString(value) | SqlValue::DoubleQuotedString(value)) => {
            Some(value)
        }
        _ => None,
    }
}

fn literal_bool(expression: &Expr) -> Option<bool> {
    match crate::bind::unparenthesized(expression) {
        Expr::Value(SqlValue::Boolean(value)) => Some(*value),
        _ => None,
    }
}

pub(crate) fn plan(
    args: &[&Expr],
    column: String,
    context: EvalContext<'_>,
    prepare: bool,
    outer_schema: Option<&Schema>,
    outer_row: &[Cell],
) -> Result<(Option<Plan>, Schema)> {
    if !(1..=3).contains(&args.len()) {
        return Err(Error::unsupported("UNNEST requires one to three arguments"));
    }
    let kind = crate::bind::validate_expr(args[0], outer_schema)?;
    if kind != Kind::Json && !kind.is_text() {
        return Err(Error::unsupported(
            "UNNEST first argument must be JSON or text",
        ));
    }
    let path = match args.get(1) {
        Some(expression) => literal_text(expression)
            .ok_or_else(|| Error::unsupported("UNNEST second argument must be a string scalar"))?
            .to_owned(),
        None => "$".into(),
    };
    let outer = match args.get(2) {
        Some(expression) => literal_bool(expression)
            .ok_or_else(|| Error::unsupported("UNNEST third argument must be a bool scalar"))?,
        None => false,
    };
    crate::json::validate_path(&path)?;
    let schema = schema();
    if prepare {
        return Ok((None, schema));
    }
    let input = crate::expr::eval(
        args[0],
        outer_schema,
        outer_row,
        EvalContext {
            subqueries: None,
            ..context
        },
    )?;
    let text = match input {
        Cell::Null => {
            return Ok((
                Some(Plan {
                    document: None,
                    path,
                    outer,
                    column,
                }),
                schema,
            ));
        }
        Cell::Json(text) | Cell::Text(text) => text,
        _ => {
            return Err(Error::unsupported(
                "UNNEST first argument must be JSON or text",
            ));
        }
    };
    if text.len() > MAX_RESULT {
        return Err(Error::resource("UNNEST JSON input exceeds 4 MiB"));
    }
    let document = serde_json::from_str(&text)
        .map_err(|_| Error::new(20301, "HY000", "invalid input: json document"))?;
    Ok((
        Some(Plan {
            document: Some(document),
            path,
            outer,
            column,
        }),
        schema,
    ))
}

fn charge(row: &Row, bytes: &mut usize) -> Result<()> {
    let payload = row
        .iter()
        .map(|cell| match cell {
            Cell::Json(text) | Cell::Text(text) => text.len(),
            _ => 0,
        })
        .sum::<usize>();
    *bytes = bytes
        .saturating_add(std::mem::size_of::<Row>())
        .saturating_add(row.len().saturating_mul(std::mem::size_of::<Cell>()))
        .saturating_add(payload);
    if *bytes > MAX_RESULT {
        return Err(Error::resource("UNNEST expansion exceeds 4 MiB"));
    }
    Ok(())
}

impl Plan {
    pub(crate) fn for_each(
        &self,
        cancel: &AtomicBool,
        emit: &mut dyn FnMut((String, Row)) -> Result<bool>,
    ) -> Result<()> {
        check_cancel(cancel)?;
        let Some(document) = &self.document else {
            return Ok(());
        };
        let matches = crate::json::path_matches(document, &self.path, MAX_RESULT)?;
        let mut bytes = 0usize;
        let mut sequence = 0i64;
        let mut emitted = false;
        for matched in &matches {
            check_cancel(cancel)?;
            let Some(value) = matched.value else {
                continue;
            };
            let this = crate::json::render_value(value)?;
            match value {
                Value::Array(values) => {
                    for (index, value) in values.iter().enumerate() {
                        check_cancel(cancel)?;
                        let index = i64::try_from(index)
                            .map_err(|_| Error::resource("UNNEST array index exceeds int32"))?;
                        let row = vec![
                            Cell::Text(self.column.clone()),
                            Cell::Int(sequence),
                            Cell::Null,
                            Cell::Text(format!("{}[{index}]", matched.path)),
                            Cell::Int(index),
                            Cell::Json(crate::json::render_value(value)?),
                            Cell::Json(this.clone()),
                        ];
                        charge(&row, &mut bytes)?;
                        emitted = true;
                        sequence += 1;
                        if !emit((String::new(), row))? {
                            return Ok(());
                        }
                    }
                }
                Value::Object(values) => {
                    for (key, value) in values {
                        check_cancel(cancel)?;
                        let row = vec![
                            Cell::Text(self.column.clone()),
                            Cell::Int(sequence),
                            Cell::Text(key.clone()),
                            Cell::Text(format!("{}.{}", matched.path, key)),
                            Cell::Null,
                            Cell::Json(crate::json::render_value(value)?),
                            Cell::Json(this.clone()),
                        ];
                        charge(&row, &mut bytes)?;
                        emitted = true;
                        sequence += 1;
                        if !emit((String::new(), row))? {
                            return Ok(());
                        }
                    }
                }
                _ => {}
            }
        }
        if !emitted && self.outer {
            for matched in &matches {
                check_cancel(cancel)?;
                let this = match matched.value {
                    Some(value) => crate::json::render_value(value)?,
                    None => "null".into(),
                };
                let row = vec![
                    Cell::Text(self.column.clone()),
                    Cell::Int(sequence),
                    Cell::Null,
                    Cell::Text(matched.path.clone()),
                    Cell::Null,
                    Cell::Null,
                    Cell::Json(this),
                ];
                charge(&row, &mut bytes)?;
                sequence += 1;
                if !emit((String::new(), row))? {
                    return Ok(());
                }
            }
        }
        Ok(())
    }
}
