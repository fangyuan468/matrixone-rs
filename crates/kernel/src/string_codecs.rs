// Copyright 2013-2018 Apple Inc. and the FoundationDB project authors
// Copyright (C) 2022 Matrix Origin; Copyright 2024 Matrix Origin
//
// Licensed under the Apache License, Version 2.0 (the "License");
// you may not use this file except in compliance with the License.
// You may obtain a copy of the License at
//
//     http://www.apache.org/licenses/LICENSE-2.0
//
// Unless required by applicable law or agreed to in writing, software
// distributed under the License is distributed on an "AS IS" BASIS,
// WITHOUT WARRANTIES OR CONDITIONS OF ANY KIND, either express or implied.
// See the License for the specific language governing permissions and
// limitations under the License.
//
// Encoder adapted from MatrixOne types/packer.go and tuple.go, revision
// f964de9bf3494da9afed7e001f0b44ba23b6f8eb (Apache-2.0, Matrix Origin).
// The bounded decoder uses checked slices rather than upstream's unsafe loads.
use crate::{context::EvalContext, types::*};
use base64::{
    Engine, alphabet,
    engine::general_purpose::{GeneralPurpose, GeneralPurposeConfig},
};
use sqlparser::ast::{CastKind, Expr, Value};

pub(crate) fn is_serial(name: &str) -> bool {
    matches!(name, "serial" | "serial_full" | "serial_extract")
}

pub(crate) fn supports(name: &str) -> bool {
    is_serial(name) || matches!(name, "to_base64" | "from_base64")
}

fn tag(kind: &Kind) -> Option<u8> {
    Some(match kind {
        Kind::Bool => 0x26,
        Kind::Int8 => 0x28,
        Kind::Int16 => 0x29,
        Kind::Int24 | Kind::Int32 => 0x3a,
        Kind::Int => 0x3b,
        Kind::Uint8 => 0x3c,
        Kind::Uint16 => 0x3d,
        Kind::Uint24 | Kind::Uint32 => 0x3e,
        Kind::Uint64 => 0x40,
        Kind::Float32 => 0x20,
        Kind::Float => 0x21,
        Kind::Decimal(p, _) if *p <= 18 => 0x44,
        Kind::Decimal(p, _) if *p <= 38 => 0x45,
        Kind::Text
        | Kind::Char(_)
        | Kind::Varchar(_)
        | Kind::Binary
        | Kind::FixedBinary(_)
        | Kind::Varbinary(_)
        | Kind::Blob
        | Kind::Vector(_)
        | Kind::Vector64(_) => 0x46,
        _ => return None,
    })
}

pub(crate) fn validate(name: &str, values: &[&Expr], kinds: &[Kind]) -> Result<Kind> {
    let valid = match name {
        "to_base64" | "from_base64" => values.len() == 1,
        "serial" | "serial_full" => !values.is_empty(),
        "serial_extract" => values.len() == 3,
        _ => false,
    };
    if !valid {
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
    if matches!(name, "to_base64" | "from_base64") {
        if name != "to_base64" || !matches!(kinds[0], Kind::Vector(_) | Kind::Vector64(_)) {
            crate::string_functions::validate("quote", values, kinds)?;
        }
        return Ok(if name == "to_base64" {
            Kind::Text
        } else {
            Kind::Blob
        });
    }
    if name == "serial_extract" {
        if !matches!(values[2], Expr::Cast {kind:CastKind::Cast, expr, format:None, ..} if matches!(expr.as_ref(), Expr::Value(Value::Null)))
        {
            return Err(Error::unsupported("SERIAL_EXTRACT requires index AS type"));
        }
        if !kinds[0].is_text() && !kinds[0].is_binary() {
            return Err(Error::unsupported("SERIAL_EXTRACT requires encoded bytes"));
        }
        crate::numeric_cast::validate(&kinds[1], Kind::Int)?;
        if tag(&kinds[2]).is_none() {
            return Err(Error::unsupported(
                "SERIAL_EXTRACT target type is not implemented",
            ));
        }
        return Ok(kinds[2].clone());
    }
    if kinds.iter().any(|kind| tag(kind).is_none()) {
        return Err(Error::unsupported("SERIAL input type is not implemented"));
    }
    Ok(Kind::Varchar(65535))
}

fn internal(message: &str) -> Error {
    Error::new(20101, "HY000", format!("internal error: {message}"))
}

fn encode(out: &mut Vec<u8>, value: Cell, kind: &Kind, context: EvalContext<'_>) -> Result<()> {
    if value == Cell::Null {
        out.push(0);
        return Ok(());
    }
    let code =
        tag(kind).ok_or_else(|| Error::unsupported("SERIAL input type is not implemented"))?;
    if code == 0x46 {
        let data = if matches!(value, Cell::Vector(_) | Cell::Vector64(_)) {
            crate::vector::to_bytes(value).ok_or_else(|| internal("invalid serial vector value"))?
        } else {
            crate::string_functions::expansion_bytes(value, kind, context.time_zone)?
                .ok_or_else(|| internal("invalid serial value"))?
        };
        let size = out
            .len()
            .checked_add(3)
            .and_then(|n| n.checked_add(data.len()))
            .and_then(|n| n.checked_add(data.iter().filter(|b| **b == 0).count()));
        if size.is_none_or(|n| n > MAX_RESULT) {
            return Err(Error::resource("SERIAL result exceeds 4 MiB"));
        }
        // Check between bounded chunks while escaping arbitrary bytes.
        out.extend_from_slice(&[0x46, 1]);
        for chunk in data.chunks(65536) {
            check_cancel(context.cancel)?;
            for b in chunk {
                out.push(*b);
                if *b == 0 {
                    out.push(0xff);
                }
            }
        }
        out.push(0);
        return Ok(());
    }
    match value {
        Cell::Int(n) if *kind == Kind::Bool => out.push(if n == 0 { 0x26 } else { 0x27 }),
        Cell::Int(n) => signed(out, code, n),
        Cell::UInt(n) => unsigned(out, code, n),
        Cell::Float(n) => {
            let mut bytes = if *kind == Kind::Float32 {
                (n as f32).to_be_bytes().to_vec()
            } else {
                n.to_be_bytes().to_vec()
            };
            float_bytes(&mut bytes, true);
            out.push(code);
            out.extend(bytes);
        }
        Cell::Decimal(n) => {
            let Kind::Decimal(_, scale) = kind else {
                return Err(internal("invalid serial decimal"));
            };
            // Existing decimal coercion bounds and rounds the coefficient.
            let Cell::Decimal(n) = crate::decimal::cast(Cell::Decimal(n), kind)? else {
                unreachable!()
            };
            let n: bigdecimal::BigDecimal =
                n.parse().map_err(|_| internal("invalid serial decimal"))?;
            let coefficient = n.with_scale(*scale as i64).as_bigint_and_exponent().0;
            let mut bytes = if code == 0x44 {
                coefficient
                    .to_string()
                    .parse::<i64>()
                    .map_err(|_| internal("invalid serial decimal"))?
                    .to_be_bytes()
                    .to_vec()
            } else {
                coefficient
                    .to_string()
                    .parse::<i128>()
                    .map_err(|_| internal("invalid serial decimal"))?
                    .to_be_bytes()
                    .to_vec()
            };
            bytes[0] ^= 0x80;
            out.push(code);
            out.extend(bytes);
        }
        _ => return Err(internal("invalid serial value for bound type")),
    }
    if out.len() > MAX_RESULT {
        return Err(Error::resource("SERIAL result exceeds 4 MiB"));
    }
    Ok(())
}

fn extract(data: &[u8], index: i64, target: &Kind, context: EvalContext<'_>) -> Result<Cell> {
    if data.len() > MAX_RESULT {
        return Err(Error::resource("SERIAL input exceeds 4 MiB"));
    }
    if index < 0 {
        return Err(internal("index out of range"));
    }
    let mut rest = data;
    for i in 0..=index {
        check_cancel(context.cancel)?;
        if rest.is_empty() {
            return Err(internal("index out of range"));
        }
        let parsed = field(rest, || {
            !context.cancel.load(std::sync::atomic::Ordering::Relaxed)
        });
        check_cancel(context.cancel)?;
        let (code, value, consumed) = parsed.ok_or_else(|| internal("malformed serial input"))?;
        rest = &rest[consumed..];
        if i != index {
            continue;
        }
        if value == Payload::Null {
            return Ok(Cell::Null);
        }
        if code != tag(target).unwrap_or(0xff) && !(code == 0x27 && *target == Kind::Bool) {
            return Err(internal("provided type did not match the expected type"));
        }
        return match value {
            Payload::Null => Ok(Cell::Null),
            Payload::Bool(v) => Ok(Cell::Int(i64::from(v))),
            Payload::Signed(v) => crate::numeric_cast::cast(Cell::Int(v), target),
            Payload::Unsigned(v) => crate::numeric_cast::cast(Cell::UInt(v), target),
            Payload::Fixed(b) => {
                let mut b = b.to_vec();
                match code {
                    0x20 => {
                        float_bytes(&mut b, false);
                        let bytes: [u8; 4] = b
                            .try_into()
                            .map_err(|_| internal("invalid serial float32 length"))?;
                        let v = f32::from_be_bytes(bytes);
                        if !v.is_finite() {
                            return Err(internal("non-finite serial float"));
                        }
                        Ok(Cell::Float(f64::from(v)))
                    }
                    0x21 => {
                        float_bytes(&mut b, false);
                        let bytes: [u8; 8] = b
                            .try_into()
                            .map_err(|_| internal("invalid serial float64 length"))?;
                        let v = f64::from_be_bytes(bytes);
                        if !v.is_finite() {
                            return Err(internal("non-finite serial float"));
                        }
                        Ok(Cell::Float(v))
                    }
                    _ => {
                        if b.is_empty() {
                            return Err(internal("invalid serial decimal length"));
                        }
                        b[0] ^= 0x80;
                        let coefficient = if code == 0x44 {
                            let bytes: [u8; 8] = b
                                .try_into()
                                .map_err(|_| internal("invalid serial decimal64 length"))?;
                            i128::from(i64::from_be_bytes(bytes))
                        } else {
                            let bytes: [u8; 16] = b
                                .try_into()
                                .map_err(|_| internal("invalid serial decimal128 length"))?;
                            i128::from_be_bytes(bytes)
                        };
                        let Kind::Decimal(_, scale) = target else {
                            unreachable!()
                        };
                        let n = bigdecimal::BigDecimal::new(coefficient.into(), *scale as i64);
                        Ok(Cell::Decimal(format!("{n:.scale$}")))
                    }
                }
            }
            Payload::Bytes(b) => {
                let wide = matches!(target, Kind::Vector64(_));
                if wide || matches!(target, Kind::Vector(_)) {
                    let width = if wide { 8 } else { 4 };
                    if !b.len().is_multiple_of(width) || b.len() / width > 4096 {
                        return Err(internal("invalid serial vector payload"));
                    }
                    let values = b
                        .chunks_exact(width)
                        .map(|part| {
                            if wide {
                                let bytes: [u8; 8] = part
                                    .try_into()
                                    .map_err(|_| internal("invalid serial vector64 lane"))?;
                                Ok(f64::from_le_bytes(bytes))
                            } else {
                                let bytes: [u8; 4] = part
                                    .try_into()
                                    .map_err(|_| internal("invalid serial vector32 lane"))?;
                                Ok(f64::from(f32::from_le_bytes(bytes)))
                            }
                        })
                        .collect::<Result<Vec<_>>>()?;
                    if !values.iter().all(|v| v.is_finite()) {
                        return Err(internal("non-finite serial vector"));
                    }
                    Ok(if wide {
                        Cell::Vector64(values)
                    } else {
                        Cell::Vector(values.into_iter().map(|v| v as f32).collect())
                    })
                } else if target.is_binary() {
                    Ok(Cell::Binary(b))
                } else {
                    Ok(crate::string_functions::byte_cell(b))
                }
            }
        };
    }
    unreachable!()
}

pub(crate) fn evaluate<'a, F>(
    name: &str,
    values: &[&'a Expr],
    kinds: &[Kind],
    context: EvalContext<'_>,
    eval: F,
) -> Result<Cell>
where
    F: Fn(&'a Expr) -> Result<Cell>,
{
    check_cancel(context.cancel)?;
    let result = if matches!(name, "serial" | "serial_full") {
        let mut out = Vec::new();
        for (expr, kind) in values.iter().zip(kinds) {
            check_cancel(context.cancel)?;
            let value = eval(expr)?;
            if value == Cell::Null && name == "serial" {
                return Ok(Cell::Null);
            }
            encode(&mut out, value, kind, context)?;
        }
        crate::string_functions::byte_cell(out)
    } else if name == "serial_extract" {
        let data = eval(values[0])?;
        let index = crate::numeric_cast::cast(eval(values[1])?, &Kind::Int)?;
        if data == Cell::Null || index == Cell::Null {
            return Ok(Cell::Null);
        }
        let data = match data {
            Cell::Text(v) => v.into_bytes(),
            Cell::Binary(v) => v,
            _ => return Err(internal("invalid serial input")),
        };
        let Cell::Int(index) = index else {
            unreachable!()
        };
        extract(&data, index, &kinds[2], context)?
    } else {
        let value = crate::string_functions::expansion_value(values[0], &eval)?;
        if value == Cell::Null {
            return Ok(Cell::Null);
        }
        let data = if matches!(value, Cell::Vector(_) | Cell::Vector64(_)) {
            crate::vector::to_bytes(value).ok_or_else(|| internal("invalid base64 vector value"))?
        } else {
            crate::string_functions::expansion_bytes(value, &kinds[0], context.time_zone)?
                .ok_or_else(|| internal("invalid base64 input"))?
        };
        base64(name, data, context)?
    };
    check_cancel(context.cancel)?;
    Ok(result)
}

fn base64(name: &str, data: Vec<u8>, context: EvalContext<'_>) -> Result<Cell> {
    if data.len() > MAX_RESULT {
        return Err(Error::resource("BASE64 input exceeds 4 MiB"));
    }
    let engine = GeneralPurpose::new(
        &alphabet::STANDARD,
        GeneralPurposeConfig::new().with_decode_allow_trailing_bits(true),
    );
    if name == "to_base64" {
        if data.len().div_ceil(3) * 4 > MAX_RESULT {
            return Err(Error::resource("BASE64 result exceeds 4 MiB"));
        }
        let mut result = String::new();
        // Nonfinal chunks are a multiple of three; no padding is inserted inside.
        for chunk in data.chunks(65535) {
            check_cancel(context.cancel)?;
            engine.encode_string(chunk, &mut result);
        }
        return Ok(Cell::Text(result));
    }
    let mut clean = Vec::with_capacity(data.len());
    for chunk in data.chunks(65536) {
        check_cancel(context.cancel)?;
        clean.extend(
            chunk
                .iter()
                .copied()
                .filter(|b| !matches!(b, b'\r' | b'\n')),
        );
    }
    let mut result = vec![0; data.len() / 4 * 3];
    // MO FromBase64 appends the entire DecodedLen buffer, including trailing
    // zeroes for padding/CRLF. Do not replace it with the actual decoded length.
    for (i, chunk) in clean.chunks(65536).enumerate() {
        check_cancel(context.cancel)?;
        let offset = i * 65536 / 4 * 3;
        if engine.decode_slice(chunk, &mut result[offset..]).is_err() {
            return Ok(Cell::Null);
        }
        if i * 65536 + chunk.len() < clean.len() && chunk.contains(&b'=') {
            return Ok(Cell::Null);
        }
    }
    Ok(Cell::Binary(result))
}

fn unsigned(out: &mut Vec<u8>, tag: u8, n: u64) {
    out.push(tag);
    let size = (64 - n.leading_zeros()).div_ceil(8) as usize;
    out.push(0x14 + size as u8);
    out.extend_from_slice(&n.to_be_bytes()[8 - size..]);
}

fn signed(out: &mut Vec<u8>, tag: u8, n: i64) {
    if n >= 0 {
        unsigned(out, tag, n as u64);
    } else {
        let size = (64 - n.unsigned_abs().leading_zeros()).div_ceil(8) as usize;
        out.extend_from_slice(&[tag, 0x14 - size as u8]);
        let offset = (n as u64).wrapping_sub(1);
        out.extend_from_slice(&offset.to_be_bytes()[8 - size..]);
    }
}

fn float_bytes(bytes: &mut [u8], encode: bool) {
    if (bytes[0] & 0x80 != 0) == encode {
        bytes.iter_mut().for_each(|b| *b ^= 0xff);
    } else {
        bytes[0] ^= 0x80;
    }
}

#[derive(Debug, PartialEq)]
enum Payload<'a> {
    Null,
    Bool(bool),
    Signed(i64),
    Unsigned(u64),
    Fixed(&'a [u8]),
    Bytes(Vec<u8>),
}

// Return consumed bytes so callers can stop at the selected field, as in MO's
// UnpackNthElement. Never index/allocate from unchecked encoded lengths.
fn field(input: &[u8], mut active: impl FnMut() -> bool) -> Option<(u8, Payload<'_>, usize)> {
    let tag = *input.first()?;
    let (value, length) = match tag {
        0 => (Payload::Null, 1),
        0x26 | 0x27 => (Payload::Bool(tag == 0x27), 1),
        0x28 | 0x29 | 0x3a | 0x3b | 0x3c | 0x3d | 0x3e | 0x40 => {
            let code = *input.get(1)?;
            let length = code.abs_diff(0x14) as usize;
            if length > 8 {
                return None;
            }
            let mut n = 0u64;
            for b in input.get(2..2 + length)? {
                n = (n << 8) | u64::from(*b);
            }
            let value = if matches!(tag, 0x3c | 0x3d | 0x3e | 0x40) {
                if code < 0x14 {
                    return None;
                }
                Payload::Unsigned(n)
            } else {
                let n = if code < 0x14 {
                    let mask = u64::MAX >> (64 - length * 8);
                    i64::try_from(i128::from(n) - i128::from(mask)).ok()?
                } else {
                    i64::try_from(n).ok()?
                };
                Payload::Signed(n)
            };
            (value, 2 + length)
        }
        0x20 | 0x21 | 0x44 | 0x45 => {
            let size = match tag {
                0x20 => 4,
                0x21 | 0x44 => 8,
                _ => 16,
            };
            (Payload::Fixed(input.get(1..1 + size)?), 1 + size)
        }
        0x46 => {
            if input.get(1) != Some(&1) {
                return None;
            }
            let mut result = Vec::new();
            let mut i: usize = 2;
            loop {
                if result.len().is_multiple_of(65536) && !active() {
                    return None;
                }
                let b = *input.get(i)?;
                i += 1;
                if b == 0 {
                    if input.get(i) == Some(&0xff) {
                        i += 1;
                    } else {
                        break;
                    }
                }
                result.push(b);
            }
            (Payload::Bytes(result), i)
        }
        _ => return None,
    };
    Some((tag, value, length))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn untrusted_tuple_prefixes_are_checked_without_panics() {
        for a in 0..=255 {
            let _ = field(&[a], || true);
            for b in 0..=255 {
                if let Some((_, _, used)) = field(&[a, b], || true) {
                    assert!((1..=2).contains(&used));
                }
            }
        }
        let mut data = vec![0x46, 1];
        data.extend(std::iter::repeat_n(b'a', 65537));
        data.push(0);
        let mut checks = 0;
        assert!(
            field(&data, || {
                checks += 1;
                checks < 2
            })
            .is_none()
        );
        assert_eq!(checks, 2);
        for size in 0..=8 {
            let mut data = vec![];
            signed(
                &mut data,
                0x3b,
                if size == 8 {
                    i64::MIN
                } else {
                    -(1i64 << (size * 8))
                },
            );
            for end in 0..data.len() {
                assert!(field(&data[..end], || true).is_none());
            }
        }
    }
}
