//! Validated JSON columns, rendered using MO's visible separators and numbers.
use crate::types::{Cell, Error, Result};
use serde_json::Value;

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
