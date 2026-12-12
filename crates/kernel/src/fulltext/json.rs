//! JSON value tokenization for the FULLTEXT scoring owner.
//!
//! Based on Matrix Origin's Apache-2.0 bytejson/fttokenizer.go and
//! sql/colexec/table_function/fulltext_tokenize.go (fixed MO revision
//! f964de9bf3494da9afed7e001f0b44ba23b6f8eb); no Go code is copied.
use super::{Token, tokenize};
use crate::types::{
    Cell, Error, Index, Kind, MAX_RESULT, MAX_SCAN, Result, Row, Schema, check_cancel, storage,
};
use serde_json::Value;
use std::sync::atomic::AtomicBool;

// Text columns do not get the JSON type's assignment checks. Validate
// each complete document before publishing a scan-backed index or row.
pub(crate) fn needs_validation(schema: &Schema, index: &Index) -> bool {
    index.is_fulltext()
        && index.parser == "json"
        && index.columns.iter().any(|&column| {
            schema
                .fields
                .get(column)
                .is_none_or(|field| field.kind != Kind::Json)
        })
}

pub(crate) fn validate_document(index: &Index, row: &[Cell], cancel: &AtomicBool) -> Result<()> {
    column_tokens(&index.columns, row, false, cancel)?;
    Ok(())
}

pub(super) fn validate_changes(
    schema: &Schema,
    changes: &[(String, Option<Vec<u8>>)],
    cancel: &AtomicBool,
) -> Result<()> {
    for index in schema
        .indexes
        .iter()
        .filter(|index| needs_validation(schema, index))
    {
        for (_, value) in changes {
            check_cancel(cancel)?;
            if let Some(value) = value {
                let row: Row = serde_json::from_slice(value).map_err(storage)?;
                validate_document(index, &row, cancel)?;
            }
        }
    }
    Ok(())
}

pub(super) fn column_tokens(
    columns: &[usize],
    row: &[Cell],
    value_only: bool,
    cancel: &AtomicBool,
) -> Result<Option<Vec<Token>>> {
    if columns.iter().any(|&column| column >= row.len()) {
        return Err(storage("missing FULLTEXT JSON column"));
    }
    if columns
        .iter()
        .any(|&column| matches!(row[column], Cell::Null))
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
                    "invalid column type for FULLTEXT JSON parser",
                ));
            }
        };
        let (tokens, binary_len) = tokens(value, value_only, cancel)?;
        for mut token in tokens {
            token.position = token
                .position
                .saturating_add(offset.min(i32::MAX as usize) as i32);
            bytes = bytes.saturating_add(std::mem::size_of::<Token>() + token.text.len());
            if bytes > MAX_SCAN {
                return Err(Error::resource("FULLTEXT JSON tokens exceed local budget"));
            }
            output.push(token);
        }
        // Preserve the existing json_value posting positions. Only json
        // uses binary inter-column offsets for phrase searches.
        offset = offset.saturating_add(if value_only || matches!(row[column], Cell::Text(_)) {
            value.len()
        } else {
            binary_len
        });
    }
    Ok(Some(output))
}

fn tokens(text: &str, value_only: bool, cancel: &AtomicBool) -> Result<(Vec<Token>, usize)> {
    check_cancel(cancel)?;
    if text.len() > MAX_RESULT {
        return Err(Error::resource("FULLTEXT JSON input exceeds 4 MiB"));
    }
    let document: Value = serde_json::from_str(text)
        .map_err(|_| Error::unsupported("FULLTEXT JSON document cannot be decoded"))?;
    let mut output = Vec::new();
    // ByteJSON stores the root tag separately. Nested literals fit
    // inside the container entry, while a root literal has one payload byte.
    let mut binary_len = 1 + usize::from(matches!(document, Value::Null | Value::Bool(_)));
    let mut pending = vec![&document];
    let mut offset = 0usize;
    let mut bytes = 0usize;
    while let Some(value) = pending.pop() {
        check_cancel(cancel)?;
        let leaf = match value {
            Value::Array(values) => {
                binary_len += 8 + 5 * values.len();
                pending.extend(values.iter().rev());
                continue;
            }
            Value::Object(values) => {
                binary_len += 8 + 11 * values.len();
                for (key, child) in values.iter().rev() {
                    check_cancel(cancel)?;
                    if !value_only && key.len() > u16::MAX as usize {
                        return Err(Error::unsupported("FULLTEXT JSON key exceeds 65535 bytes"));
                    }
                    binary_len += key.len();
                    pending.push(child);
                }
                continue;
            }
            Value::String(value) => {
                let bits = usize::BITS - value.len().leading_zeros();
                binary_len += value.len() + bits.div_ceil(7).max(1) as usize;
                value.clone()
            }
            Value::Number(_) => {
                binary_len += 8;
                crate::json::render_value(value)?
            }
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
    Ok((output, binary_len))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::Ordering;

    #[test]
    fn bytejson_width_counts_nested_entries_and_full_string_bytes() {
        let cancel = AtomicBool::new(false);
        let width = |doc: &str| tokens(doc, false, &cancel).unwrap().1;
        assert_eq!(width("null"), 2);
        assert_eq!(width("true"), 2);
        assert_eq!(width(r#""""#), 2);
        assert_eq!(
            width(r#"{"中":[false,null,23,"ab"]}"#),
            1 + 8 + 11 + 3 + 8 + 20 + 8 + 3
        );
        assert_eq!(width(&format!(r#""{}""#, "a".repeat(128))), 131);
    }

    #[test]
    fn json_values_keep_mo_offsets_and_ignore_keys_and_literals() {
        let cancel = AtomicBool::new(false);
        let actual = tokens(
            r#"{"a":"red blue","b":[1200,true,"green"],"key":null}"#,
            false,
            &cancel,
        )
        .unwrap()
        .0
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
