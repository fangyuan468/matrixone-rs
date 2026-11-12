//! Bounded string operations shared by scalar expressions and predicates.
use crate::types::*;
use sqlparser::ast::{Expr, Query, Visit, Visitor};
use std::ops::ControlFlow;

pub(crate) fn is_string_function(name: &str) -> bool {
    matches!(
        name.to_ascii_lowercase().as_str(),
        "length" | "octet_length" | "char_length" | "lengthutf8" | "concat" | "concat_ws"
    )
}

fn valid_arity(name: &str, count: usize) -> bool {
    match name {
        "length" | "octet_length" | "char_length" | "lengthutf8" => count == 1,
        "concat" | "concat_ws" => count >= 2,
        _ => false,
    }
}

// Views persist their SQL. Reject new functions until the storage format has a
// reader gate for them, including functions nested in predicates and ordering.
pub(crate) fn in_query(query: &Query) -> bool {
    struct Find(bool);
    impl Visitor for Find {
        type Break = ();
        fn pre_visit_expr(&mut self, expr: &Expr) -> ControlFlow<()> {
            if let Expr::Function(function) = expr
                && is_string_function(&function.name.to_string())
            {
                self.0 = true;
                return ControlFlow::Break(());
            }
            ControlFlow::Continue(())
        }
    }
    let mut find = Find(false);
    let _ = query.visit(&mut find);
    find.0
}

pub(crate) fn validate(name: &str, values: &[&Expr], kinds: &[Kind]) -> Result<Kind> {
    if !valid_arity(name, values.len()) {
        let labels = values
            .iter()
            .zip(kinds)
            .map(|(expr, kind)| crate::vector_ops::type_name(kind, expr))
            .collect::<Vec<_>>()
            .join(" ");
        return Err(Error::new(
            20203,
            "HY000",
            format!("invalid argument function {name}, bad value [{labels}]"),
        ));
    }
    if kinds.iter().any(|kind| {
        !kind.is_integer()
            && !matches!(
                kind,
                Kind::Bool | Kind::Text | Kind::Char(_) | Kind::Varchar(_) | Kind::Date
            )
    }) {
        return Err(Error::unsupported(
            "string function conversion for this type is not implemented",
        ));
    }
    Ok(match name {
        "length" | "octet_length" => Kind::Int,
        "char_length" | "lengthutf8" => Kind::Uint64,
        _ => Kind::Varchar(65535),
    })
}

fn text(value: Cell) -> Result<Option<String>> {
    match value {
        Cell::Null => Ok(None),
        Cell::Text(value) | Cell::Date(value) => Ok(Some(value)),
        Cell::Int(value) => Ok(Some(value.to_string())),
        Cell::UInt(value) => Ok(Some(value.to_string())),
        _ => Err(Error::unsupported(
            "string function conversion for this type is not implemented",
        )),
    }
}

fn append(result: &mut String, value: &str) -> Result<()> {
    if result
        .len()
        .checked_add(value.len())
        .is_none_or(|n| n > MAX_RESULT)
    {
        return Err(Error::resource("string expression exceeds 4 MiB"));
    }
    result.push_str(value);
    Ok(())
}

pub(crate) fn evaluate<'a, F>(name: &str, values: &[&'a Expr], mut eval: F) -> Result<Cell>
where
    F: FnMut(&'a Expr) -> Result<Cell>,
{
    if !valid_arity(name, values.len()) {
        return Err(bad("invalid string function arguments"));
    }
    if matches!(
        name,
        "length" | "octet_length" | "char_length" | "lengthutf8"
    ) {
        let Some(value) = text(eval(values[0])?)? else {
            return Ok(Cell::Null);
        };
        return Ok(if matches!(name, "length" | "octet_length") {
            Cell::Int(value.len() as i64)
        } else {
            Cell::UInt(value.chars().count() as u64)
        });
    }
    let (separator, inputs) = if name == "concat_ws" {
        let Some(separator) = text(eval(values[0])?)? else {
            return Ok(Cell::Null);
        };
        (Some(separator), &values[1..])
    } else {
        (None, values)
    };
    let mut result = String::new();
    let mut found = false;
    for input in inputs {
        let Some(value) = text(eval(input)?)? else {
            if separator.is_none() {
                return Ok(Cell::Null);
            }
            continue;
        };
        if found && let Some(separator) = &separator {
            append(&mut result, separator)?;
        }
        append(&mut result, &value)?;
        found = true;
    }
    if found {
        Ok(Cell::Text(result))
    } else {
        Ok(Cell::Null)
    }
}
