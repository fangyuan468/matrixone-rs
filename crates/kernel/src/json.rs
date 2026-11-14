//! Validated JSON columns, rendered using MO's visible separators and numbers.
use crate::types::{Cell, Error, MAX_RESULT, Result, check_cancel};
use serde_json::Value;
use std::sync::atomic::AtomicBool;

// ByteJSON layout follows MatrixOne f964de9bf3494da9afed7e001f0b44ba23b6f8eb,
// pkg/container/bytejson (Apache-2.0, Copyright Matrix Origin; see NOTICE).
// Our persisted JSON text loses integer/float provenance, so numeric documents
// cannot be reconstructed faithfully and must fail instead of hashing text.
pub(crate) fn checksum_bytes(text: &str, cancel: &AtomicBool) -> Result<Vec<u8>> {
    check_cancel(cancel)?;
    if text.len() > MAX_RESULT {
        return Err(Error::resource("CRC32 JSON input exceeds 4 MiB"));
    }
    let value: Value = serde_json::from_str(text)
        .map_err(|_| Error::unsupported("CRC32 JSON document cannot be decoded"))?;
    check_cancel(cancel)?;
    let mut out = vec![0];
    let (tag, inline) = checksum_node(&value, &mut out, cancel)?;
    out[0] = tag;
    if let Some(literal) = inline {
        checksum_extend(&mut out, &[literal])?;
    }
    Ok(out)
}

fn checksum_size(out: &[u8], extra: usize) -> Result<usize> {
    out.len()
        .checked_add(extra)
        .filter(|n| *n <= MAX_RESULT)
        .ok_or_else(|| Error::resource("CRC32 ByteJSON exceeds 4 MiB"))
}

fn checksum_extend(out: &mut Vec<u8>, bytes: &[u8]) -> Result<()> {
    checksum_size(out, bytes.len())?;
    out.extend_from_slice(bytes);
    Ok(())
}

fn checksum_node(
    value: &Value,
    out: &mut Vec<u8>,
    cancel: &AtomicBool,
) -> Result<(u8, Option<u8>)> {
    check_cancel(cancel)?;
    match value {
        Value::Null => Ok((4, Some(1))),
        Value::Bool(value) => Ok((4, Some(if *value { 2 } else { 3 }))),
        Value::Number(_) => Err(Error::unsupported(
            "CRC32 numeric JSON documents are not implemented",
        )),
        Value::String(value) => {
            let mut length = value.len();
            while length >= 128 {
                checksum_extend(out, &[(length as u8) | 128])?;
                length >>= 7;
            }
            checksum_extend(out, &[length as u8])?;
            checksum_extend(out, value.as_bytes())?;
            Ok((12, None))
        }
        Value::Array(_) | Value::Object(_) => {
            let object = value.is_object();
            let count = match value {
                Value::Array(values) => values.len(),
                Value::Object(values) => values.len(),
                _ => unreachable!(),
            };
            let base = out.len();
            // Entry counts are bounded by the parsed input and checked output.
            let entry_bytes = count
                .checked_mul(if object { 11 } else { 5 })
                .and_then(|n| n.checked_add(8))
                .ok_or_else(|| Error::resource("CRC32 ByteJSON exceeds 4 MiB"))?;
            out.resize(checksum_size(out, entry_bytes)?, 0);
            out[base..base + 4].copy_from_slice(&(count as u32).to_le_bytes());
            if let Value::Object(values) = value {
                // serde_json's default BTreeMap gives MO's UTF-8 key order.
                for (index, key) in values.keys().enumerate() {
                    check_cancel(cancel)?;
                    let length = u16::try_from(key.len())
                        .map_err(|_| Error::unsupported("CRC32 JSON key exceeds 65535 bytes"))?;
                    let entry = base + 8 + index * 6;
                    let offset = (out.len() - base) as u32;
                    out[entry..entry + 4].copy_from_slice(&offset.to_le_bytes());
                    out[entry + 4..entry + 6].copy_from_slice(&length.to_le_bytes());
                    checksum_extend(out, key.as_bytes())?;
                }
            }
            let mut write_value = |index: usize, child: &Value| -> Result<()> {
                let offset = (out.len() - base) as u32;
                let (tag, inline) = checksum_node(child, out, cancel)?;
                let entry = base + 8 + if object { count * 6 } else { 0 } + index * 5;
                out[entry] = tag;
                out[entry + 1..entry + 5]
                    .copy_from_slice(&inline.map_or(offset, u32::from).to_le_bytes());
                Ok(())
            };
            match value {
                Value::Array(values) => {
                    for (index, child) in values.iter().enumerate() {
                        write_value(index, child)?;
                    }
                }
                Value::Object(values) => {
                    for (index, child) in values.values().enumerate() {
                        write_value(index, child)?;
                    }
                }
                _ => unreachable!(),
            }
            let size = (out.len() - base) as u32;
            out[base + 4..base + 8].copy_from_slice(&size.to_le_bytes());
            Ok((if object { 1 } else { 3 }, None))
        }
    }
}

pub(crate) fn assignment(value: Cell) -> Result<Cell> {
    match value {
        value @ Cell::Json(_) => Ok(value),
        Cell::Text(text) => {
            let normalized = normalize_integer_zero(&text);
            let value: Value = serde_json::from_str(&normalized).map_err(|_| {
                Error::new(20301, "HY000", format!("invalid input: json text {text}"))
            })?;
            validate_keys(&value)?;
            let mut output = String::new();
            render(&value, &mut output);
            Ok(Cell::Json(output))
        }
        _ => Err(Error::unsupported(
            "JSON assignment from this type is not implemented",
        )),
    }
}

// MO parses the integer token -0 as i64 zero, but preserves the sign of
// floating -0.0. serde_json otherwise represents both as negative float zero.
fn normalize_integer_zero(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut quoted = false;
    let mut escaped = false;
    let mut start = 0;
    let mut output = String::with_capacity(text.len());
    for (i, &byte) in bytes.iter().enumerate() {
        if quoted {
            if escaped {
                escaped = false;
            } else if byte == b'\\' {
                escaped = true;
            } else if byte == b'"' {
                quoted = false;
            }
        } else if byte == b'"' {
            quoted = true;
        } else if byte == b'-'
            && bytes.get(i + 1) == Some(&b'0')
            && (i == 0
                || matches!(
                    bytes[i - 1],
                    b'[' | b':' | b',' | b' ' | b'\t' | b'\n' | b'\r'
                ))
            && matches!(
                bytes.get(i + 2),
                None | Some(b']' | b'}' | b',' | b' ' | b'\t' | b'\n' | b'\r')
            )
        {
            output.push_str(&text[start..i]);
            start = i + 1;
        }
    }
    output.push_str(&text[start..]);
    output
}

fn validate_keys(value: &Value) -> Result<()> {
    match value {
        Value::Object(values) => {
            for (key, value) in values {
                if key.len() > u16::MAX as usize {
                    return Err(Error::new(
                        20301,
                        "HY000",
                        format!("invalid input: json key {key}"),
                    ));
                }
                validate_keys(value)?;
            }
        }
        Value::Array(values) => {
            for value in values {
                validate_keys(value)?;
            }
        }
        _ => {}
    }
    Ok(())
}

fn render(value: &Value, out: &mut String) {
    match value {
        Value::Null => out.push_str("null"),
        Value::Bool(value) => out.push_str(if *value { "true" } else { "false" }),
        Value::Number(number) if number.is_f64() => {
            let number = number.as_f64().expect("JSON float is finite");
            let abs = number.abs();
            if abs != 0.0 && !(1e-6..1e21).contains(&abs) {
                let scientific = format!("{number:e}");
                let (mantissa, exponent) = scientific.split_once('e').expect("scientific notation");
                let exponent: i32 = exponent.parse().expect("numeric exponent");
                out.push_str(mantissa);
                out.push('e');
                out.push(if exponent < 0 { '-' } else { '+' });
                out.push_str(&format!("{:02}", exponent.unsigned_abs()));
            } else {
                out.push_str(&number.to_string());
            }
        }
        Value::Number(number) => out.push_str(&number.to_string()),
        Value::String(value) => {
            out.push_str(&serde_json::to_string(value).expect("string serializes"))
        }
        Value::Array(values) => {
            out.push('[');
            for (index, value) in values.iter().enumerate() {
                if index != 0 {
                    out.push_str(", ");
                }
                render(value, out);
            }
            out.push(']');
        }
        Value::Object(values) => {
            out.push('{');
            for (index, (key, value)) in values.iter().enumerate() {
                if index != 0 {
                    out.push_str(", ");
                }
                out.push_str(&serde_json::to_string(key).expect("string serializes"));
                out.push_str(": ");
                render(value, out);
            }
            out.push('}');
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn checksum_bounds_inline_literals_and_cancellation() {
        let cancel = AtomicBool::new(false);
        for (text, expected) in [
            ("null", vec![4, 1]),
            ("true", vec![4, 2]),
            ("false", vec![4, 3]),
            (r#""中""#, vec![12, 3, 0xe4, 0xb8, 0xad]),
        ] {
            assert_eq!(checksum_bytes(text, &cancel).unwrap(), expected);
        }
        for text in ["1", "[false,1e2]", r#"{"a":-0.0}"#] {
            assert!(
                checksum_bytes(text, &cancel)
                    .unwrap_err()
                    .message
                    .contains("numeric JSON")
            );
        }
        // Empty JSON strings expand to five-byte entries plus length payloads.
        let large_array = format!("[{}\"\"]", "\"\",".repeat(840_000));
        assert!(large_array.len() < MAX_RESULT);
        assert!(
            checksum_bytes(&large_array, &cancel)
                .unwrap_err()
                .message
                .contains("4 MiB")
        );
        assert!(checksum_bytes(&" ".repeat(MAX_RESULT + 1), &cancel).is_err());
        cancel.store(true, std::sync::atomic::Ordering::Relaxed);
        assert_eq!(checksum_bytes("null", &cancel).unwrap_err().code, 1317);
    }

    #[test]
    fn normalizes_values_and_rejects_invalid_documents() {
        for (input, expected) in [
            (
                r#"{"z":[true,null,2],"a":1,"a":2}"#,
                r#"{"a": 2, "z": [true, null, 2]}"#,
            ),
            (
                "[1e2,-0.0,0.000001,0.0000001,1e21,18446744073709551615]",
                "[100, -0, 0.000001, 1e-07, 1e+21, 18446744073709551615]",
            ),
            (r#"[-0,-0.0,{"-0":-0},"-0"]"#, r#"[0, -0, {"-0": 0}, "-0"]"#),
            (
                r#"{"汉":"\u4e2d","a":"<&>"}"#,
                r#"{"a": "<&>", "汉": "中"}"#,
            ),
        ] {
            assert_eq!(
                assignment(Cell::Text(input.into())).unwrap(),
                Cell::Json(expected.into())
            );
        }
        for input in ["", "{bad}", "[1,]", "1e400", "1-0"] {
            assert_eq!(
                assignment(Cell::Text(input.into())).unwrap_err().code,
                20301
            );
        }
        let too_long_key = format!("{{\"{}\":1}}", "a".repeat(65536));
        assert_eq!(
            assignment(Cell::Text(too_long_key)).unwrap_err().code,
            20301
        );
    }
}
