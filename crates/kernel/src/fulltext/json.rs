//! JSON value tokenization for the FULLTEXT scoring owner.
//!
//! Based on Matrix Origin's Apache-2.0 bytejson/fttokenizer.go and
//! sql/colexec/table_function/fulltext_tokenize.go (fixed MO revision
//! f964de9bf3494da9afed7e001f0b44ba23b6f8eb); no Go code is copied.
use super::{Token, tokenize};
use crate::types::{Cell, Error, MAX_RESULT, MAX_SCAN, Result, check_cancel};
use serde_json::Value;
use std::sync::atomic::AtomicBool;

pub(super) fn value_columns(
    columns: &[usize],
    row: &[Cell],
    cancel: &AtomicBool,
) -> Result<Option<Vec<Token>>> {
    if columns
        .iter()
        .any(|&column| matches!(row.get(column), None | Some(Cell::Null)))
    {
        return Ok(None);
    }
    let mut output = Vec::new();
    let mut offset = 0usize;
    let mut bytes = 0usize;
    for &column in columns {
        let value = match &row[column] {
            Cell::Json(value) | Cell::Text(value) => value,
            _ => {
                return Err(Error::unsupported(
                    "FULLTEXT json_value requires JSON or text columns",
                ));
            }
        };
        for mut token in tokens(value, true, cancel)? {
            token.position = token
                .position
                .saturating_add(offset.min(i32::MAX as usize) as i32);
            bytes = bytes.saturating_add(std::mem::size_of::<Token>() + token.text.len());
            if bytes > MAX_SCAN {
                return Err(Error::resource("FULLTEXT JSON tokens exceed local budget"));
            }
            output.push(token);
        }
        offset = offset.saturating_add(value.len());
    }
    Ok(Some(output))
}

pub(super) fn tokens(text: &str, value_only: bool, cancel: &AtomicBool) -> Result<Vec<Token>> {
    check_cancel(cancel)?;
    if text.len() > MAX_RESULT {
        return Err(Error::resource("FULLTEXT JSON input exceeds 4 MiB"));
    }
    let document: Value = serde_json::from_str(text)
        .map_err(|_| Error::unsupported("FULLTEXT JSON document cannot be decoded"))?;
    let mut output = Vec::new();
    let mut pending = vec![&document];
    let mut offset = 0usize;
    let mut bytes = 0usize;
    while let Some(value) = pending.pop() {
        check_cancel(cancel)?;
        let leaf = match value {
            Value::Array(values) => {
                pending.extend(values.iter().rev());
                continue;
            }
            Value::Object(values) => {
                pending.extend(values.values().rev());
                continue;
            }
            Value::String(value) => value.clone(),
            Value::Number(_) => crate::json::render_value(value)?,
            Value::Null | Value::Bool(_) => continue,
        };
        // MO's ByteJSON value iterator supplies at most 127 bytes per value.
        let length = leaf.len().min(127);
        if !leaf.is_char_boundary(length) {
            return Err(Error::unsupported(
                "FULLTEXT JSON value truncation splits a UTF-8 character",
            ));
        }
        let tokens = if value_only {
            vec![Token {
                text: leaf[..length].to_owned(),
                position: 0,
            }]
        } else {
            tokenize(&leaf[..length])
        };
        for mut token in tokens {
            check_cancel(cancel)?;
            token.position = token.position.saturating_add(offset as i32);
            bytes = bytes.saturating_add(std::mem::size_of::<Token>() + token.text.len());
            if bytes > MAX_SCAN {
                return Err(Error::resource("FULLTEXT JSON tokens exceed local budget"));
            }
            output.push(token);
        }
        offset = offset.saturating_add(length);
    }
    Ok(output)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::Ordering;

    #[test]
    fn json_values_keep_mo_offsets_and_ignore_keys_and_literals() {
        let cancel = AtomicBool::new(false);
        let actual = tokens(
            r#"{"a":"red blue","b":[1200,true,"green"],"key":null}"#,
            false,
            &cancel,
        )
        .unwrap()
        .into_iter()
        .map(|token| (token.text, token.position))
        .collect::<Vec<_>>();
        assert_eq!(
            actual,
            vec![
                ("red".into(), 0),
                ("blue".into(), 4),
                ("1200".into(), 8),
                ("green".into(), 12)
            ]
        );
        let long = format!("\"{}中\"", "a".repeat(126));
        assert!(tokens(&long, false, &cancel).is_err());
        cancel.store(true, Ordering::Release);
        assert_eq!(tokens("{}", false, &cancel).err().unwrap().code, 1317);
    }
}
