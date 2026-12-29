//! ADR 0178 v1 keys and independently checked column payloads.
//!
//! All IDs are allocated by the caller. SQL values must already have been
//! bound to the supplied Kind; no implicit SQL coercion is performed here.
#[cfg(test)]
use crate::batch::DataBatch;
use crate::decimal::FixedDecimal;
#[cfg(test)]
use crate::types::Schema;
use crate::types::{Cell, Error, Kind, Result, bad, storage};
use crate::vector::MAX_DIMENSION;
use std::borrow::Borrow;
use std::cmp::Ordering;
use std::str::FromStr;

/// Fixed interoperability bytes from ADR 0178, shared with B/C/E tests.
#[cfg(test)]
pub(crate) const FIXTURE_COLUMN_KEY: [u8; 30] = [
    0x01, 0x03, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x00, 0x02, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x03, 0x00, 0x00, 0x00, 0x04,
];
#[cfg(test)]
pub(crate) const FIXTURE_ROW_POSITION_V9: [u8; 34] = [
    0x01, 0x06, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x00, 0x02, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x05, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff,
    0xff, 0xf6,
];
#[cfg(test)]
pub(crate) const FIXTURE_ROW_POSITION_V8: [u8; 34] = [
    0x01, 0x06, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x00, 0x02, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x05, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff,
    0xff, 0xf7,
];
#[cfg(test)]
pub(crate) const FIXTURE_U64_COLUMN: [u8; 49] = [
    0x4d, 0x43, 0x4f, 0x4c, 0x01, 0x00, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x07, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x02, 0x00, 0x00, 0x00, 0x11, 0x00, 0x00, 0x00, 0x14, 0x7a, 0x27, 0xbd,
    0x01, 0x2a, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x00,
];

#[cfg(test)]
pub(crate) const FIXTURE_DECIMAL_COLUMN: [u8; 65] = [
    0x4d, 0x43, 0x4f, 0x4c, 0x01, 0x00, 0x04, 0x00, 0x00, 0x00, 0x00, 0x00, 0x07, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x02, 0x00, 0x00, 0x00, 0x21, 0x00, 0x00, 0x00, 0xa4, 0xcf, 0x3c, 0xef,
    0x01, 0x83, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff,
    0xff, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x00,
];
#[cfg(test)]
pub(crate) const FIXTURE_TEXT_COLUMN: [u8; 51] = [
    0x4d, 0x43, 0x4f, 0x4c, 0x01, 0x00, 0x09, 0x00, 0x01, 0x00, 0x00, 0x00, 0x07, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x03, 0x00, 0x00, 0x00, 0x13, 0x00, 0x00, 0x00, 0x12, 0x34, 0xc9, 0xa8,
    0x05, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x02, 0x00, 0x00,
    0x00, 0x61, 0x00,
];

pub(crate) const FORMAT_V1: u16 = 1;
pub(crate) const ROW_ID_COLUMN: u32 = 0;
pub(crate) const BEGIN_SEQ_COLUMN: u32 = 1;
pub(crate) const FIRST_USER_COLUMN: u32 = 2;

// KeyKind::Table subkeys shared by the catalog and committed row layout.
pub(crate) const TABLE_LAYOUT_MARKER: u8 = 0x05;
pub(crate) const TABLE_ROW_HEAD: u8 = 0x06;
pub(crate) const TABLE_CHANGE_TOKEN: u8 = 0x07;
pub(crate) const TABLE_HOT_INDEX_MARKER: u8 = 0x09;
pub(crate) const TABLE_HOT_INDEX: u8 = 0x0a;
pub(crate) const TABLE_PINNED_GENERATION: u8 = 0x0b;
pub(crate) const TABLE_POSITION_BEFORE: u8 = 0x0c;
pub(crate) const TABLE_FROZEN_ROW: u8 = 0x0d;
pub(crate) const TABLE_FROZEN_OVERLAY: u8 = 0x0e;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub(crate) enum KeyKind {
    Table = 1,
    Block = 2,
    Column = 3,
    Row = 4,
    Index = 5,
    RowPosition = 6,
    Overlay = 7,
    Private = 8,
}

/// Prefix shared by keys of the same table and kind.
pub(crate) fn table_prefix(kind: KeyKind, tenant: u64, table: u64) -> Vec<u8> {
    let mut out = vec![1, kind as u8];
    out.extend_from_slice(&tenant.to_be_bytes());
    out.extend_from_slice(&table.to_be_bytes());
    out
}

fn table_subkey(tenant: u64, table: u64, tag: u8) -> Vec<u8> {
    let mut key = table_prefix(KeyKind::Table, tenant, table);
    key.push(tag);
    key
}

pub(crate) fn pinned_generation_key(
    tenant: u64,
    table: u64,
    generation: u64,
    segment: u32,
) -> Vec<u8> {
    let mut key = table_subkey(tenant, table, TABLE_PINNED_GENERATION);
    key.extend_from_slice(&generation.to_be_bytes());
    key.extend_from_slice(&segment.to_be_bytes());
    key
}

pub(crate) fn position_before_key(
    tenant: u64,
    table: u64,
    row: u64,
    begin_seq: u64,
    replacement_generation: u64,
) -> Vec<u8> {
    let mut key = table_subkey(tenant, table, TABLE_POSITION_BEFORE);
    key.extend_from_slice(&row.to_be_bytes());
    key.extend_from_slice(&begin_seq.to_be_bytes());
    key.extend_from_slice(&replacement_generation.to_be_bytes());
    key
}

pub(crate) fn frozen_row_key(tenant: u64, table: u64, snapshot: u64, row: u64) -> Vec<u8> {
    let mut key = table_subkey(tenant, table, TABLE_FROZEN_ROW);
    key.extend_from_slice(&snapshot.to_be_bytes());
    key.extend_from_slice(&row.to_be_bytes());
    key
}

pub(crate) fn frozen_overlay_key(
    tenant: u64,
    table: u64,
    snapshot: u64,
    block: u64,
    offset: u32,
) -> Vec<u8> {
    let mut key = table_subkey(tenant, table, TABLE_FROZEN_OVERLAY);
    key.extend_from_slice(&snapshot.to_be_bytes());
    key.extend_from_slice(&block.to_be_bytes());
    key.extend_from_slice(&offset.to_be_bytes());
    key
}

/// Parse the common table prefix, rejecting other namespaces and malformed keys.
pub(crate) fn parse_table_subkey(
    key: &[u8],
    tag: u8,
    suffix_len: usize,
) -> Option<(u64, u64, &[u8])> {
    if key.len() != 19usize.checked_add(suffix_len)?
        || key[..2] != [1, KeyKind::Table as u8]
        || key[18] != tag
    {
        return None;
    }
    Some((
        u64::from_be_bytes(key[2..10].try_into().ok()?),
        u64::from_be_bytes(key[10..18].try_into().ok()?),
        &key[19..],
    ))
}

pub(crate) fn parse_pinned_generation_key(key: &[u8]) -> Option<(u64, u64, u64, u32)> {
    let (tenant, table, suffix) = parse_table_subkey(key, TABLE_PINNED_GENERATION, 12)?;
    Some((
        tenant,
        table,
        u64::from_be_bytes(suffix[..8].try_into().ok()?),
        u32::from_be_bytes(suffix[8..].try_into().ok()?),
    ))
}

pub(crate) fn parse_position_before_key(key: &[u8]) -> Option<(u64, u64, u64, u64, u64)> {
    let (tenant, table, suffix) = parse_table_subkey(key, TABLE_POSITION_BEFORE, 24)?;
    Some((
        tenant,
        table,
        u64::from_be_bytes(suffix[..8].try_into().ok()?),
        u64::from_be_bytes(suffix[8..16].try_into().ok()?),
        u64::from_be_bytes(suffix[16..].try_into().ok()?),
    ))
}

pub(crate) fn parse_frozen_row_key(key: &[u8]) -> Option<(u64, u64, u64, u64)> {
    let (tenant, table, suffix) = parse_table_subkey(key, TABLE_FROZEN_ROW, 16)?;
    Some((
        tenant,
        table,
        u64::from_be_bytes(suffix[..8].try_into().ok()?),
        u64::from_be_bytes(suffix[8..].try_into().ok()?),
    ))
}

pub(crate) fn parse_frozen_overlay_key(key: &[u8]) -> Option<(u64, u64, u64, u64, u32)> {
    let (tenant, table, suffix) = parse_table_subkey(key, TABLE_FROZEN_OVERLAY, 20)?;
    Some((
        tenant,
        table,
        u64::from_be_bytes(suffix[..8].try_into().ok()?),
        u64::from_be_bytes(suffix[8..16].try_into().ok()?),
        u32::from_be_bytes(suffix[16..].try_into().ok()?),
    ))
}

#[cfg(test)]
#[test]
fn snapshot_key_encodings_are_identity_bound_and_strict() {
    let pin = pinned_generation_key(1, 2, 3, 4);
    assert_eq!(pin.len(), 31);
    assert_eq!(&pin[..2], &[1, 1]);
    assert_eq!(pin[18], 0x0b);
    assert_eq!(
        pin,
        [
            1, 1, 0, 0, 0, 0, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0, 2, 11, 0, 0, 0, 0, 0, 0, 0, 3, 0, 0,
            0, 4,
        ]
    );
    assert_eq!(parse_pinned_generation_key(&pin), Some((1, 2, 3, 4)));
    let position = position_before_key(1, 2, 3, 4, 5);
    assert_eq!(position.len(), 43);
    assert_eq!(position[18], 0x0c);
    assert_eq!(parse_position_before_key(&position), Some((1, 2, 3, 4, 5)));
    let row = frozen_row_key(1, 2, 3, 4);
    assert_eq!(row.len(), 35);
    assert_eq!(row[18], 0x0d);
    assert_eq!(parse_frozen_row_key(&row), Some((1, 2, 3, 4)));
    let overlay = frozen_overlay_key(1, 2, 3, 4, 5);
    assert_eq!(overlay.len(), 39);
    assert_eq!(overlay[18], 0x0e);
    assert_eq!(parse_frozen_overlay_key(&overlay), Some((1, 2, 3, 4, 5)));
    assert!(parse_pinned_generation_key(&pin[..30]).is_none());
    assert!(parse_frozen_row_key(&overlay).is_none());
    let mut extra = row;
    extra.push(0);
    assert!(parse_frozen_row_key(&extra).is_none());
}

#[cfg(test)]
pub(crate) fn prefix_end(prefix: &[u8]) -> Option<Vec<u8>> {
    let mut end = prefix.to_vec();
    let index = end.iter().rposition(|byte| *byte != 255)?;
    end[index] += 1;
    end.truncate(index + 1);
    Some(end)
}

pub(crate) fn block_key(tenant: u64, table: u64, generation: u64, block: u64) -> Vec<u8> {
    let mut key = table_prefix(KeyKind::Block, tenant, table);
    key.extend_from_slice(&generation.to_be_bytes());
    key.extend_from_slice(&block.to_be_bytes());
    key
}
pub(crate) fn column_key(tenant: u64, table: u64, block: u64, column: u32) -> Vec<u8> {
    let mut key = table_prefix(KeyKind::Column, tenant, table);
    key.extend_from_slice(&block.to_be_bytes());
    key.extend_from_slice(&column.to_be_bytes());
    key
}
pub(crate) fn row_position_key(tenant: u64, table: u64, row: u64, seq: u64) -> Vec<u8> {
    let mut key = table_prefix(KeyKind::RowPosition, tenant, table);
    key.extend_from_slice(&row.to_be_bytes());
    key.extend_from_slice(&(!seq).to_be_bytes());
    key
}
pub(crate) fn overlay_key(tenant: u64, table: u64, block: u64, offset: u32, seq: u64) -> Vec<u8> {
    let mut key = table_prefix(KeyKind::Overlay, tenant, table);
    key.extend_from_slice(&block.to_be_bytes());
    key.extend_from_slice(&offset.to_be_bytes());
    key.extend_from_slice(&(!seq).to_be_bytes());
    key
}
#[cfg(test)]
pub(crate) fn private_key(
    tenant: u64,
    table: u64,
    owner: u64,
    generation: u64,
    piece: u32,
) -> Vec<u8> {
    let mut key = table_prefix(KeyKind::Private, tenant, table);
    key.extend_from_slice(&owner.to_be_bytes());
    key.extend_from_slice(&generation.to_be_bytes());
    key.extend_from_slice(&piece.to_be_bytes());
    key
}

fn signed(value: i64) -> [u8; 8] {
    ((value as u64) ^ (1 << 63)).to_be_bytes()
}
fn variable(out: &mut Vec<u8>, value: &[u8]) {
    if value.contains(&0) {
        for &b in value {
            if b == 0 {
                out.extend_from_slice(&[0, 255]);
            } else {
                out.push(b);
            }
        }
    } else {
        out.extend_from_slice(value);
    }
    out.extend_from_slice(&[0, 0]);
}
fn decimal_coefficient(kind: &Kind, value: &Cell) -> Result<i128> {
    let Kind::Decimal(precision, scale) = kind else {
        return Err(bad("expected DECIMAL kind"));
    };
    if *precision > 38 || *scale > *precision {
        return Err(Error::unsupported("column DECIMAL precision exceeds 38"));
    }
    let Cell::Decimal(_) = value else {
        return Err(bad("DECIMAL column type mismatch"));
    };
    let normalized = crate::decimal::coerce(value.clone(), *precision, *scale)?;
    if crate::decimal::compare(value, &normalized)? != Ordering::Equal {
        return Err(bad("DECIMAL value does not match schema scale"));
    }
    let Cell::Decimal(s) = normalized else {
        unreachable!()
    };
    let fixed = FixedDecimal::parse(&s).ok_or_else(|| bad("invalid DECIMAL"))?;
    if fixed.scale != *scale {
        return Err(bad("invalid DECIMAL scale"));
    }
    Ok(fixed.coefficient)
}
fn wide_decimal_bytes(kind: &Kind, value: &Cell) -> Result<[u8; 32]> {
    let Kind::Decimal(precision, scale) = kind else {
        return Err(bad("expected DECIMAL kind"));
    };
    if !(39..=65).contains(precision) || scale > precision {
        return Err(bad("invalid wide DECIMAL kind"));
    }
    if !matches!(value, Cell::Decimal(_)) {
        return Err(bad("DECIMAL column type mismatch"));
    }
    let normalized = crate::decimal::coerce(value.clone(), *precision, *scale)?;
    if crate::decimal::compare(value, &normalized)? != Ordering::Equal {
        return Err(bad("DECIMAL value does not match schema scale"));
    }
    let Cell::Decimal(text) = normalized else {
        unreachable!()
    };
    let number = bigdecimal::BigDecimal::from_str(&text).map_err(storage)?;
    let (coefficient, exponent) = number.as_bigint_and_exponent();
    if exponent != *scale as i64 {
        return Err(bad("invalid DECIMAL scale"));
    }
    let bytes = coefficient.to_signed_bytes_le();
    if bytes.len() > 32 {
        return Err(bad("wide DECIMAL overflow"));
    }
    let mut output = [if coefficient.sign() == bigdecimal::num_bigint::Sign::Minus {
        0xff
    } else {
        0
    }; 32];
    output[..bytes.len()].copy_from_slice(&bytes);
    Ok(output)
}
fn wide_decimal_value(kind: &Kind, bytes: &[u8]) -> Result<Cell> {
    let Kind::Decimal(_, scale) = kind else {
        return Err(storage("invalid wide DECIMAL kind"));
    };
    let coefficient = bigdecimal::num_bigint::BigInt::from_signed_bytes_le(bytes);
    let scale = *scale;
    let number = bigdecimal::BigDecimal::new(coefficient, scale as i64);
    let value = Cell::Decimal(format!("{number:.scale$}"));
    wide_decimal_bytes(kind, &value).map_err(|_| storage("invalid wide DECIMAL"))?;
    Ok(value)
}
fn type_code(kind: &Kind) -> Result<(u16, u8, usize)> {
    Ok(match kind {
        Kind::Uint64 => (1, 0, 8),
        Kind::Bool
        | Kind::Int
        | Kind::Int32
        | Kind::Int24
        | Kind::Int16
        | Kind::Int8
        | Kind::Uint32
        | Kind::Uint24
        | Kind::Uint16
        | Kind::Uint8 => (2, 0, 8),
        Kind::Float | Kind::Float32 => (3, 0, 8),
        Kind::Decimal(p, s) if (1..=38).contains(p) && *s <= *p => (4, 0, 16),
        Kind::Decimal(p, s) if (39..=65).contains(p) && *s <= *p => (11, 0, 32),
        Kind::Date => (5, 1, 0),
        Kind::DateTime(_) => (6, 1, 0),
        Kind::Timestamp(_) => (7, 1, 0),
        Kind::Time(_) => (8, 0, 8),
        Kind::Json => (12, 1, 0),
        Kind::Vector(n) if (1..=MAX_DIMENSION).contains(n) => (13, 0, n * 4),
        Kind::Vector64(n) if (1..=MAX_DIMENSION).contains(n) => (14, 0, n * 8),
        k if k.is_text() => (9, 1, 0),
        k if k.is_binary() => (10, 1, 0),
        _ => {
            return Err(Error::unsupported(
                "column format does not support this SQL type",
            ));
        }
    })
}

fn validate_numeric(kind: &Kind, value: &Cell) -> Result<()> {
    if let Cell::Int(v) = value {
        let valid = match kind {
            Kind::Bool => matches!(*v, 0 | 1),
            Kind::Int8 => i8::try_from(*v).is_ok(),
            Kind::Int16 => i16::try_from(*v).is_ok(),
            Kind::Int24 | Kind::Int32 => i32::try_from(*v).is_ok(),
            Kind::Uint8 => u8::try_from(*v).is_ok(),
            Kind::Uint16 => u16::try_from(*v).is_ok(),
            Kind::Uint24 | Kind::Uint32 => u32::try_from(*v).is_ok(),
            _ => true,
        };
        if !valid {
            return Err(bad("column integer outside schema range"));
        }
    }
    if let (Kind::Float32, Cell::Float(v)) = (kind, value)
        && (!v.is_finite() || f64::from(*v as f32) != *v)
    {
        return Err(bad("column FLOAT32 is not representable"));
    }
    Ok(())
}

/// Encode exactly one bound field. NULL sorts first. Escaped terminators ensure
/// field boundaries are both decodable and preserve bytewise string ordering.
pub(crate) fn sort_key_field(kind: &Kind, value: &Cell) -> Result<Vec<u8>> {
    let mut out = Vec::with_capacity(9);
    append_sort_key_field(&mut out, kind, value)?;
    Ok(out)
}

fn append_sort_key_field(out: &mut Vec<u8>, kind: &Kind, value: &Cell) -> Result<()> {
    let (code, _, _) = type_code(kind)?;
    validate_numeric(kind, value)?;
    if matches!(value, Cell::Null) {
        out.push(0);
        return Ok(());
    }
    out.push(1);
    match (code, value) {
        (1, Cell::UInt(v)) => out.extend_from_slice(&v.to_be_bytes()),
        (2, Cell::Int(v)) | (8, Cell::Time(v)) => out.extend_from_slice(&signed(*v)),
        (3, Cell::Float(v)) if v.is_finite() => {
            let bits = if *v == 0.0 { 0 } else { v.to_bits() };
            out.extend_from_slice(
                &(if bits >> 63 != 0 {
                    !bits
                } else {
                    bits ^ (1 << 63)
                })
                .to_be_bytes(),
            );
        }
        (11, Cell::Decimal(_)) => {
            let mut bytes = wide_decimal_bytes(kind, value)?;
            bytes.reverse();
            bytes[0] ^= 0x80;
            out.extend_from_slice(&bytes);
        }
        (4, Cell::Decimal(_)) => out.extend_from_slice(
            &((decimal_coefficient(kind, value)? as u128) ^ (1 << 127)).to_be_bytes(),
        ),
        (5, Cell::Date(v))
        | (6, Cell::DateTime(v))
        | (7, Cell::Timestamp(v))
        | (9, Cell::Text(v)) => variable(out, v.as_bytes()),
        (10, Cell::Binary(v)) => variable(out, v),
        (12, Cell::Json(v)) => {
            serde_json::from_str::<serde_json::Value>(v).map_err(storage)?;
            variable(out, v.as_bytes());
        }
        (13, Cell::Vector(v)) if v.len() <= MAX_DIMENSION => {
            for n in v {
                if !n.is_finite() {
                    return Err(bad("non-finite vector"));
                }
                let bits = if *n == 0.0 { 0 } else { n.to_bits() };
                out.extend_from_slice(
                    &(if bits >> 31 != 0 {
                        !bits
                    } else {
                        bits ^ (1 << 31)
                    })
                    .to_be_bytes(),
                );
            }
        }
        (14, Cell::Vector64(v)) if v.len() <= MAX_DIMENSION => {
            for n in v {
                if !n.is_finite() {
                    return Err(bad("non-finite vector"));
                }
                let bits = if *n == 0.0 { 0 } else { n.to_bits() };
                out.extend_from_slice(
                    &(if bits >> 63 != 0 {
                        !bits
                    } else {
                        bits ^ (1 << 63)
                    })
                    .to_be_bytes(),
                );
            }
        }
        _ => return Err(bad("column value does not match schema type")),
    }
    Ok(())
}
pub(crate) fn sort_key(kinds: &[Kind], values: &[Cell]) -> Result<Vec<u8>> {
    sort_key_fields(kinds, values.iter())
}

pub(crate) fn sort_key_fields<'a>(
    kinds: &[Kind],
    values: impl ExactSizeIterator<Item = &'a Cell>,
) -> Result<Vec<u8>> {
    if kinds.len() != values.len() {
        return Err(bad("sort key arity mismatch"));
    }
    let mut key = Vec::with_capacity(9);
    for (kind, value) in kinds.iter().zip(values) {
        // Unlike a standalone zone-map bound, a field inside a composite
        // sort key has no offsets. Keep the declared field boundaries.
        if variable_vector(kind, value) {
            return Err(bad("variable vector in composite sort key"));
        }
        append_sort_key_field(&mut key, kind, value)?;
    }
    Ok(key)
}
pub(crate) fn hidden_sort_key(row_id: u64) -> [u8; 9] {
    let mut bytes = [1; 9];
    bytes[1..].copy_from_slice(&row_id.to_be_bytes());
    bytes
}

/// Exact inverse of sort_key_field for a single non-null Uint64 row ID.
pub(crate) fn decode_hidden_key(bytes: &[u8]) -> Option<u64> {
    integer_sort_rank(bytes)
}

/// Non-null integer fields sort by this big-endian rank. Signed fields
/// have already had the sign bit flipped by append_sort_key_field.
pub(crate) fn integer_sort_rank(bytes: &[u8]) -> Option<u64> {
    let [1, raw @ ..] = bytes else {
        return None;
    };
    Some(u64::from_be_bytes(raw.try_into().ok()?))
}

#[cfg(test)]
#[test]
fn hidden_key_requires_a_complete_single_uint() {
    for id in [1, 256, u64::MAX] {
        let mut key = sort_key_field(&Kind::Uint64, &Cell::UInt(id)).unwrap();
        assert_eq!(decode_hidden_key(&key), Some(id));
        assert_eq!(decode_hidden_key(&key[1..]), None);
        key.push(0);
        assert_eq!(decode_hidden_key(&key), None);
    }
    assert_eq!(decode_hidden_key(&[0; 9]), None);
}

/// Decode a complete sequence of bound fields and return consumed bytes; the
/// caller may then decode the row ID and descending version suffix.
#[cfg(test)]
pub(crate) fn decode_sort_key(kinds: &[Kind], bytes: &[u8]) -> Result<(Vec<Cell>, usize)> {
    let mut pos = 0usize;
    let mut result = Vec::with_capacity(kinds.len());
    for kind in kinds {
        let (code, encoding, width) = type_code(kind)?;
        let marker = *bytes
            .get(pos)
            .ok_or_else(|| storage("truncated sort key"))?;
        pos += 1;
        if marker == 0 {
            result.push(Cell::Null);
            continue;
        }
        if marker != 1 {
            return Err(storage("invalid sort key marker"));
        }
        let raw = if encoding == 0 {
            let end = pos
                .checked_add(width)
                .ok_or_else(|| storage("sort key overflow"))?;
            let data = bytes
                .get(pos..end)
                .ok_or_else(|| storage("truncated sort key"))?
                .to_vec();
            pos = end;
            data
        } else {
            let mut data = Vec::new();
            loop {
                let b = *bytes
                    .get(pos)
                    .ok_or_else(|| storage("truncated sort key"))?;
                pos += 1;
                if b != 0 {
                    data.push(b);
                    continue;
                }
                let escape = *bytes
                    .get(pos)
                    .ok_or_else(|| storage("truncated sort key escape"))?;
                pos += 1;
                match escape {
                    0 => break,
                    255 => data.push(0),
                    _ => return Err(storage("invalid sort key escape")),
                }
            }
            data
        };
        let value = match code {
            1 => Cell::UInt(u64::from_be_bytes(raw.as_slice().try_into().unwrap())),
            2 | 8 => {
                let n = (u64::from_be_bytes(raw.as_slice().try_into().unwrap()) ^ (1 << 63)) as i64;
                if code == 2 {
                    Cell::Int(n)
                } else {
                    Cell::Time(n)
                }
            }
            3 => {
                let bits = u64::from_be_bytes(raw.as_slice().try_into().unwrap());
                let f = f64::from_bits(if bits >> 63 != 0 {
                    bits ^ (1 << 63)
                } else {
                    !bits
                });
                if !f.is_finite() || (f == 0.0 && f.is_sign_negative()) {
                    return Err(storage("invalid sort key float"));
                }
                Cell::Float(f)
            }
            4 => {
                let Kind::Decimal(_, scale) = kind else {
                    unreachable!()
                };
                let coefficient =
                    (u128::from_be_bytes(raw.as_slice().try_into().unwrap()) ^ (1 << 127)) as i128;
                let value = FixedDecimal {
                    coefficient,
                    scale: *scale,
                }
                .into_cell();
                decimal_coefficient(kind, &value)
                    .map_err(|_| storage("invalid sort key DECIMAL"))?;
                value
            }
            11 => {
                let mut bytes = raw;
                bytes[0] ^= 0x80;
                bytes.reverse();
                wide_decimal_value(kind, &bytes)?
            }
            10 => Cell::Binary(raw),
            13 => {
                let mut values = Vec::with_capacity(raw.len() / 4);
                for chunk in raw.chunks_exact(4) {
                    let bits = u32::from_be_bytes(chunk.try_into().unwrap());
                    let f = f32::from_bits(if bits >> 31 != 0 {
                        bits ^ (1 << 31)
                    } else {
                        !bits
                    });
                    if !f.is_finite() || (f == 0.0 && f.is_sign_negative()) {
                        return Err(storage("invalid vector sort key"));
                    }
                    values.push(f);
                }
                Cell::Vector(values)
            }
            14 => {
                let mut values = Vec::with_capacity(raw.len() / 8);
                for chunk in raw.chunks_exact(8) {
                    let bits = u64::from_be_bytes(chunk.try_into().unwrap());
                    let f = f64::from_bits(if bits >> 63 != 0 {
                        bits ^ (1 << 63)
                    } else {
                        !bits
                    });
                    if !f.is_finite() || (f == 0.0 && f.is_sign_negative()) {
                        return Err(storage("invalid vector sort key"));
                    }
                    values.push(f);
                }
                Cell::Vector64(values)
            }
            _ => {
                let text = String::from_utf8(raw).map_err(storage)?;
                match code {
                    5 => Cell::Date(text),
                    6 => Cell::DateTime(text),
                    7 => Cell::Timestamp(text),
                    9 => Cell::Text(text),
                    12 => {
                        serde_json::from_str::<serde_json::Value>(&text).map_err(storage)?;
                        Cell::Json(text)
                    }
                    _ => return Err(storage("unknown sort key type")),
                }
            }
        };
        validate_numeric(kind, &value).map_err(|_| storage("invalid numeric sort key"))?;
        result.push(value);
    }
    Ok((result, pos))
}

pub(crate) fn row_key(tenant: u64, table: u64, sorted: &[u8], row: u64, seq: u64) -> Vec<u8> {
    let mut key = table_prefix(KeyKind::Row, tenant, table);
    key.extend_from_slice(sorted);
    key.extend_from_slice(&row.to_be_bytes());
    key.extend_from_slice(&(!seq).to_be_bytes());
    key
}
pub(crate) fn index_key(
    tenant: u64,
    table: u64,
    index: u64,
    sorted: &[u8],
    row: u64,
    seq: u64,
) -> Vec<u8> {
    let mut key = table_prefix(KeyKind::Index, tenant, table);
    key.extend_from_slice(&index.to_be_bytes());
    key.extend_from_slice(sorted);
    key.extend_from_slice(&row.to_be_bytes());
    key.extend_from_slice(&(!seq).to_be_bytes());
    key
}

/// Equality key is a separate contract: callers must use the same bound Kind
/// for building and probing; NaNs and unsupported collations are rejected.
#[cfg(test)]
fn equality_key(kind: &Kind, value: &Cell) -> Result<Vec<u8>> {
    sort_key_field(kind, value)
}

#[derive(Clone, Debug)]
pub(crate) struct ColumnStats {
    pub(crate) null_count: u32,
    pub(crate) row_count: u32,
    pub(crate) min: Option<Vec<u8>>,
    pub(crate) max: Option<Vec<u8>>,
    bloom: Vec<u8>,
}
impl ColumnStats {
    pub(crate) fn may_be_null(&self) -> bool {
        self.null_count != 0
    }
    pub(crate) fn may_be_non_null(&self) -> bool {
        self.null_count < self.row_count
    }
    /// Bounds are encoded by `sort_key_field` for the same bound SQL kind.
    pub(crate) fn may_intersect(
        &self,
        lower: Option<(&[u8], bool)>,
        upper: Option<(&[u8], bool)>,
    ) -> bool {
        let (Some(min), Some(max)) = (&self.min, &self.max) else {
            return self.may_be_non_null();
        };
        if let Some((v, inclusive)) = lower
            && (max.as_slice() < v || (!inclusive && max.as_slice() == v))
        {
            return false;
        }
        if let Some((v, inclusive)) = upper
            && (min.as_slice() > v || (!inclusive && min.as_slice() == v))
        {
            return false;
        }
        true
    }
    pub(crate) fn may_contain(&self, equality_key: &[u8]) -> bool {
        bloom_positions(equality_key, self.bloom.len())
            .all(|bit| self.bloom[bit / 8] & (1 << (bit % 8)) != 0)
    }
}
/// Metadata is stored atomically with the referenced column by the catalog.
/// A corrupt or missing value must never be used to prune a block.
pub(crate) fn encode_stats(stats: &ColumnStats) -> Result<Vec<u8>> {
    let min = stats.min.as_deref().unwrap_or_default();
    let max = stats.max.as_deref().unwrap_or_default();
    let mut out = Vec::new();
    out.extend_from_slice(b"MCS1");
    out.extend_from_slice(&stats.row_count.to_le_bytes());
    out.extend_from_slice(&stats.null_count.to_le_bytes());
    out.extend_from_slice(&u32::try_from(min.len()).map_err(storage)?.to_le_bytes());
    out.extend_from_slice(&u32::try_from(max.len()).map_err(storage)?.to_le_bytes());
    out.extend_from_slice(
        &u32::try_from(stats.bloom.len())
            .map_err(storage)?
            .to_le_bytes(),
    );
    out.extend_from_slice(min);
    out.extend_from_slice(max);
    out.extend_from_slice(&stats.bloom);
    let checksum = crc32fast::hash(&out);
    out.extend_from_slice(&checksum.to_le_bytes());
    Ok(out)
}
pub(crate) fn decode_stats(bytes: &[u8], expected_rows: u32) -> Result<ColumnStats> {
    if bytes.len() < 28 || &bytes[..4] != b"MCS1" {
        return Err(storage("invalid column stats header"));
    }
    let n = bytes.len();
    let read = |at: usize| u32::from_le_bytes(bytes[at..at + 4].try_into().unwrap());
    if crc32fast::hash(&bytes[..n - 4]) != read(n - 4) {
        return Err(storage("column stats checksum mismatch"));
    }
    let rows = read(4);
    let null_count = read(8);
    let min_len = read(12) as usize;
    let max_len = read(16) as usize;
    let bloom_len = read(20) as usize;
    let end = 24usize
        .checked_add(min_len)
        .and_then(|v| v.checked_add(max_len))
        .and_then(|v| v.checked_add(bloom_len));
    if rows != expected_rows || null_count > rows || end != Some(n - 4) || bloom_len < 8 {
        return Err(storage("invalid column stats length or row count"));
    }
    let min = &bytes[24..24 + min_len];
    let max = &bytes[24 + min_len..24 + min_len + max_len];
    if (rows == null_count && (!min.is_empty() || !max.is_empty()))
        || (rows != null_count && (min.is_empty() || max.is_empty() || min > max))
    {
        return Err(storage("invalid column stats bounds"));
    }
    Ok(ColumnStats {
        row_count: rows,
        null_count,
        min: (!min.is_empty()).then(|| min.to_vec()),
        max: (!max.is_empty()).then(|| max.to_vec()),
        bloom: bytes[24 + min_len + max_len..n - 4].to_vec(),
    })
}
fn bloom_positions(key: &[u8], bytes: usize) -> impl Iterator<Item = usize> {
    // FNV-1a with double hashing, fixed across platforms and versions.
    let mut hash = 0xcbf29ce484222325u64;
    for &b in key {
        hash = (hash ^ u64::from(b)).wrapping_mul(0x100000001b3);
    }
    let step = hash.rotate_left(23) | 1;
    (0..6).map(move |n| (hash.wrapping_add(step.wrapping_mul(n)) % (bytes as u64 * 8)) as usize)
}

pub(crate) struct EncodedColumn {
    pub(crate) bytes: Vec<u8>,
    pub(crate) stats: ColumnStats,
}
#[cfg(test)]
pub(crate) struct EncodedBlock {
    pub(crate) rows: u32,
    pub(crate) columns: Vec<EncodedColumn>,
}

// The sort key has already validated this cell against the bound type.
fn append_value(data: &mut Vec<u8>, kind: &Kind, value: &Cell) -> Result<()> {
    match value {
        Cell::UInt(v) => data.extend_from_slice(&v.to_le_bytes()),
        Cell::Int(v) | Cell::Time(v) => data.extend_from_slice(&v.to_le_bytes()),
        Cell::Float(v) => data.extend_from_slice(&v.to_le_bytes()),
        Cell::Decimal(_) if matches!(kind, Kind::Decimal(p,_) if *p>38) => {
            data.extend_from_slice(&wide_decimal_bytes(kind, value)?)
        }
        Cell::Decimal(_) => {
            data.extend_from_slice(&decimal_coefficient(kind, value)?.to_le_bytes())
        }
        Cell::Date(v) | Cell::DateTime(v) | Cell::Timestamp(v) | Cell::Text(v) | Cell::Json(v) => {
            data.extend_from_slice(v.as_bytes())
        }
        Cell::Binary(v) => data.extend_from_slice(v),
        Cell::Vector(v) => data.extend(v.iter().flat_map(|n| n.to_le_bytes())),
        Cell::Vector64(v) => data.extend(v.iter().flat_map(|n| n.to_le_bytes())),
        Cell::Null => return Err(bad("unexpected NULL column payload")),
    }
    Ok(())
}

pub(crate) fn encode_column(
    kind: &Kind,
    schema_version: u64,
    values: &[impl Borrow<Cell>],
) -> Result<EncodedColumn> {
    encode_column_with_bloom(kind, schema_version, values, true)
}

fn variable_vector(kind: &Kind, value: &Cell) -> bool {
    match (kind, value) {
        (Kind::Vector(n), Cell::Vector(v)) => *n != v.len(),
        (Kind::Vector64(n), Cell::Vector64(v)) => *n != v.len(),
        _ => false,
    }
}

pub(crate) fn encode_column_with_bloom(
    kind: &Kind,
    schema_version: u64,
    values: &[impl Borrow<Cell>],
    include_bloom: bool,
) -> Result<EncodedColumn> {
    let (code, mut encoding, width) = type_code(kind)?;
    // Typed slices need not have the declared width. Offsets preserve
    // their actual length while the validity bitmap distinguishes [] and NULL.
    if matches!(code, 13 | 14) && values.iter().any(|v| variable_vector(kind, v.borrow())) {
        encoding = 1;
    }
    let rows = u32::try_from(values.len()).map_err(storage)?;
    let bitmap_len = values.len().div_ceil(8);
    let mut validity = vec![0u8; bitmap_len];
    let mut data = Vec::new();
    let mut offsets = vec![0u8; if encoding == 1 { 4 } else { 0 }];
    let bloom_bytes = if include_bloom {
        values.len().saturating_mul(10).div_ceil(8).max(8)
    } else {
        8
    };
    let mut stats = ColumnStats {
        null_count: 0,
        row_count: rows,
        min: None,
        max: None,
        bloom: vec![if include_bloom { 0 } else { 0xFF }; bloom_bytes],
    };
    let mut order = Vec::new();
    for (i, value) in values.iter().enumerate() {
        let value = value.borrow();
        if matches!(value, Cell::Null) {
            stats.null_count += 1;
            if encoding == 0 {
                data.resize(
                    data.len()
                        .checked_add(width)
                        .ok_or_else(|| bad("column length overflow"))?,
                    0,
                );
            }
        } else {
            validity[i / 8] |= 1 << (i % 8);
            order.clear();
            append_sort_key_field(&mut order, kind, value)?;
            if stats.min.as_ref().is_none_or(|v| order < *v) {
                stats.min.get_or_insert_default().clone_from(&order);
            }
            if stats.max.as_ref().is_none_or(|v| order > *v) {
                stats.max.get_or_insert_default().clone_from(&order);
            }
            if include_bloom {
                // V1 equality probes use the same bound field bytes as range probes.
                for bit in bloom_positions(&order, bloom_bytes) {
                    stats.bloom[bit / 8] |= 1 << (bit % 8);
                }
            }
            append_value(&mut data, kind, value)?;
        }
        if encoding == 1 {
            offsets.extend_from_slice(&u32::try_from(data.len()).map_err(storage)?.to_le_bytes());
        }
    }
    finish_column(
        (code, encoding),
        schema_version,
        stats,
        &validity,
        &offsets,
        &data,
    )
}

/// Encode an execution vector as the same fixed-width MCOL used by row writes.
pub(super) fn encode_int32_vector(
    schema_version: u64,
    values: &[i64],
    validity: &[u8],
    nullable: bool,
    compress: bool,
) -> Result<EncodedColumn> {
    if validity.len() != values.len().div_ceil(8) {
        return Err(bad("invalid INT column validity"));
    }
    let (code, encoding, width) = type_code(&Kind::Int32)?;
    let mut data = Vec::with_capacity(values.len() * width);
    let mut min = i64::MAX;
    let mut max = i64::MIN;
    let mut null_count = 0;
    for (i, &value) in values.iter().enumerate() {
        if validity[i / 8] & (1 << (i % 8)) == 0 {
            if !nullable {
                return Err(bad("NULL in non-nullable column"));
            }
            null_count += 1;
            data.extend_from_slice(&0i64.to_le_bytes());
        } else {
            i32::try_from(value).map_err(|_| bad("INT column value out of range"))?;
            min = min.min(value);
            max = max.max(value);
            data.extend_from_slice(&value.to_le_bytes());
        }
    }
    let has_value = min <= max;
    let bound = |v| {
        has_value.then(|| {
            let mut out = vec![1; 9];
            out[1..].copy_from_slice(&signed(v));
            out
        })
    };
    let stats = ColumnStats {
        null_count,
        row_count: u32::try_from(values.len()).map_err(storage)?,
        min: bound(min),
        max: bound(max),
        bloom: vec![0xff; 8],
    };
    let mut column = finish_column(
        (code, encoding),
        schema_version,
        stats,
        validity,
        &[],
        &data,
    )?;
    if compress {
        compress_column(&mut column);
    }
    Ok(column)
}

fn finish_column(
    (code, encoding): (u16, u8),
    schema_version: u64,
    stats: ColumnStats,
    validity: &[u8],
    offsets: &[u8],
    data: &[u8],
) -> Result<EncodedColumn> {
    let length = validity
        .len()
        .checked_add(offsets.len())
        .and_then(|n| n.checked_add(data.len()))
        .ok_or_else(|| bad("column length overflow"))?;
    let mut bytes = Vec::with_capacity(32 + length);
    bytes.extend_from_slice(b"MCOL");
    bytes.extend_from_slice(&FORMAT_V1.to_le_bytes());
    bytes.extend_from_slice(&code.to_le_bytes());
    bytes.extend_from_slice(&[encoding, 0, 0, 0]);
    bytes.extend_from_slice(&schema_version.to_le_bytes());
    bytes.extend_from_slice(&stats.row_count.to_le_bytes());
    bytes.extend_from_slice(&u32::try_from(length).map_err(storage)?.to_le_bytes());
    let mut hasher = crc32fast::Hasher::new();
    hasher.update(&bytes);
    hasher.update(validity);
    hasher.update(offsets);
    hasher.update(data);
    bytes.extend_from_slice(&hasher.finalize().to_le_bytes());
    bytes.extend_from_slice(validity);
    bytes.extend_from_slice(offsets);
    bytes.extend_from_slice(data);
    Ok(EncodedColumn { bytes, stats })
}

/// Preserve the canonical encoding unless LZ4 saves at least ten percent.
pub(crate) fn encode_column_compressed(
    kind: &Kind,
    schema_version: u64,
    values: &[impl Borrow<Cell>],
    include_bloom: bool,
) -> Result<EncodedColumn> {
    let mut column = encode_column_with_bloom(kind, schema_version, values, include_bloom)?;
    compress_column(&mut column);
    Ok(column)
}

fn compress_column(column: &mut EncodedColumn) {
    let raw = &column.bytes[32..];
    if raw.len() >= 256 {
        let compressed = lz4_flex::block::compress(raw);
        let threshold = (raw.len() / 10) * 9 + (raw.len() % 10) * 9 / 10;
        if compressed.len() < threshold {
            column.bytes.truncate(32);
            column.bytes[9] = 2;
            let mut hasher = crc32fast::Hasher::new();
            hasher.update(&column.bytes[..28]);
            hasher.update(&compressed);
            column.bytes[28..32].copy_from_slice(&hasher.finalize().to_le_bytes());
            column.bytes.extend_from_slice(&compressed);
        }
    }
}

pub(crate) fn encode_cold_column(
    kind: &Kind,
    schema_version: u64,
    values: &[impl Borrow<Cell>],
    include_bloom: bool,
    compress: bool,
) -> Result<EncodedColumn> {
    if compress {
        encode_column_compressed(kind, schema_version, values, include_bloom)
    } else if include_bloom {
        encode_column(kind, schema_version, values)
    } else {
        encode_column_with_bloom(kind, schema_version, values, include_bloom)
    }
}

fn check_column_crc(bytes: &[u8]) -> Result<()> {
    let mut hasher = crc32fast::Hasher::new();
    hasher.update(&bytes[..28]);
    hasher.update(&bytes[32..]);
    if hasher.finalize() != u32::from_le_bytes(bytes[28..32].try_into().unwrap()) {
        return Err(storage("column checksum mismatch"));
    }
    Ok(())
}

fn column_payload(
    bytes: &[u8],
    length: usize,
    budget: usize,
) -> Result<std::borrow::Cow<'_, [u8]>> {
    if bytes[9] == 0 {
        if bytes.len() - 32 != length {
            return Err(storage("invalid column length"));
        }
        return Ok(std::borrow::Cow::Borrowed(&bytes[32..]));
    }
    if length > budget {
        return Err(Error::resource("column exceeds decode budget"));
    }
    let mut output = Vec::new();
    output
        .try_reserve_exact(length)
        .map_err(|_| Error::resource("column allocation failed"))?;
    if bytes[9] == 2 {
        output.resize(length, 0);
        let written = lz4_flex::block::decompress_into(&bytes[32..], &mut output)
            .map_err(|_| storage("invalid LZ4 column"))?;
        if written != length {
            return Err(storage("invalid LZ4 column length"));
        }
    } else {
        if !(bytes.len() - 32).is_multiple_of(2) {
            return Err(storage("invalid RLE column"));
        }
        for pair in bytes[32..].chunks_exact(2) {
            let count = pair[0] as usize;
            if count == 0 || output.len().checked_add(count).is_none_or(|n| n > length) {
                return Err(storage("invalid RLE column length"));
            }
            output.resize(output.len() + count, pair[1]);
        }
        if output.len() != length {
            return Err(storage("invalid RLE column length"));
        }
    }
    Ok(std::borrow::Cow::Owned(output))
}

/// Optional RLE compression (format compression code 1). The canonical
/// `encode_column` remains uncompressed and matches the ADR byte fixture.
#[cfg(test)]
pub(crate) fn encode_column_rle(
    kind: &Kind,
    schema_version: u64,
    values: &[Cell],
) -> Result<EncodedColumn> {
    let mut column = encode_column(kind, schema_version, values)?;
    let mut compressed = Vec::new();
    let mut pos = 32;
    while pos < column.bytes.len() {
        let byte = column.bytes[pos];
        let mut count = 1usize;
        while count < 255 && pos + count < column.bytes.len() && column.bytes[pos + count] == byte {
            count += 1;
        }
        compressed.push(count as u8);
        compressed.push(byte);
        pos += count;
    }
    column.bytes.truncate(32);
    column.bytes[9] = 1;
    let mut hasher = crc32fast::Hasher::new();
    hasher.update(&column.bytes[..28]);
    hasher.update(&compressed);
    column.bytes[28..32].copy_from_slice(&hasher.finalize().to_le_bytes());
    column.bytes.extend_from_slice(&compressed);
    Ok(column)
}

#[cfg(test)]
pub(crate) fn encode_block(
    schema: &Schema,
    schema_version: u64,
    batch: &DataBatch,
    byte_budget: usize,
) -> Result<EncodedBlock> {
    if !batch.complete_columns() {
        return Err(bad("incomplete column batch"));
    }
    let rows = u32::try_from(batch.rows()).map_err(storage)?;
    let mut columns = Vec::with_capacity(schema.fields.len());
    let mut size = 0usize;
    for (i, field) in schema.fields.iter().enumerate() {
        let mut values = Vec::with_capacity(batch.rows());
        for row in 0..batch.rows() {
            let value = batch.row(row).value(i)?.into_cell();
            if !field.nullable && matches!(value, Cell::Null) {
                return Err(bad("NULL in non-nullable column"));
            }
            values.push(value);
        }
        let column = encode_column(&field.kind, schema_version, &values)?;
        size = size
            .checked_add(column.bytes.len())
            .and_then(|v| v.checked_add(column.stats.bloom.len()))
            .and_then(|v| v.checked_add(column.stats.min.as_ref().map_or(0, Vec::len)))
            .and_then(|v| v.checked_add(column.stats.max.as_ref().map_or(0, Vec::len)))
            .ok_or_else(|| bad("block length overflow"))?;
        if size > byte_budget {
            return Err(Error::resource("column block exceeds byte budget"));
        }
        columns.push(column);
    }
    Ok(EncodedBlock { rows, columns })
}

#[cfg(test)]
pub(crate) fn decode_column(kind: &Kind, schema_version: u64, bytes: &[u8]) -> Result<Vec<Cell>> {
    decode_column_bounded(kind, schema_version, bytes, 16 * 1024 * 1024)
}
/// Return the first sort rank and whether every successive rank advances
/// by step. Even a non-matching column must pass full MCOL validation.
pub(crate) fn integer_progression(
    kind: &Kind,
    schema_version: u64,
    bytes: &[u8],
    expected_rows: u32,
    step: u64,
    max_uncompressed: usize,
) -> Result<(Option<u64>, bool)> {
    if !kind.is_integer() {
        return Err(bad("expected integer column"));
    }
    let mut first = None;
    let mut previous = None;
    let mut matches = true;
    let mut count = 0;
    visit_column_bounded(
        kind,
        schema_version,
        bytes,
        max_uncompressed,
        |_, _, raw| {
            let rank = match raw {
                None => None,
                Some(raw) if *kind == Kind::Uint64 => {
                    Some(u64::from_le_bytes(raw.try_into().unwrap()))
                }
                Some(raw) => {
                    let value = i64::from_le_bytes(raw.try_into().unwrap());
                    validate_numeric(kind, &Cell::Int(value))
                        .map_err(|_| storage("invalid numeric column value"))?;
                    Some(u64::from_be_bytes(signed(value)))
                }
            };
            if count == 0 {
                first = rank;
            } else {
                matches &= previous.and_then(|r: u64| r.checked_add(step)) == rank;
            }
            matches &= rank.is_some();
            count += 1;
            previous = rank;
            Ok(())
        },
    )?;
    if count != expected_rows {
        return Err(storage("block column row count mismatch"));
    }
    Ok((first, matches && count != 0))
}

/// `max_uncompressed` must come from the caller's resource budget.
pub(crate) fn decode_column_bounded(
    kind: &Kind,
    schema_version: u64,
    bytes: &[u8],
    max_uncompressed: usize,
) -> Result<Vec<Cell>> {
    let (code, _, _) = type_code(kind)?;
    let mut out = Vec::new();
    visit_column_bounded(
        kind,
        schema_version,
        bytes,
        max_uncompressed,
        |rows, _, raw| {
            if out.is_empty() {
                out.reserve_exact(rows);
            }
            out.push(match raw {
                Some(raw) => decode_cell_value(kind, code, raw)?,
                None => Cell::Null,
            });
            Ok(())
        },
    )?;
    Ok(out)
}

/// Directly decode a text column without constructing a string per row.
pub(crate) fn decode_text_column_bounded(
    kind: &Kind,
    schema_version: u64,
    bytes: &[u8],
    max_uncompressed: usize,
) -> Result<crate::batch::StringColumn> {
    if !kind.is_text() {
        return Err(bad("expected text column"));
    }
    let mut column = None;
    visit_column_bounded(
        kind,
        schema_version,
        bytes,
        max_uncompressed,
        |rows, data_len, raw| {
            let column = column
                .get_or_insert_with(|| crate::batch::StringColumn::for_decoding(rows, data_len));
            column.push(raw.map(std::str::from_utf8).transpose().map_err(storage)?);
            Ok(())
        },
    )?;
    Ok(column.unwrap_or_else(|| crate::batch::StringColumn::for_decoding(0, 0)))
}

/// Decode supported fixed-width values without an intermediate Vec<Cell>.
pub(crate) fn decode_fixed_column_bounded(
    kind: &Kind,
    schema_version: u64,
    bytes: &[u8],
    max_uncompressed: usize,
) -> Result<crate::batch::CompactFixedColumn> {
    let (code, _, _) = type_code(kind)?;
    if crate::batch::CompactFixedColumn::new(kind, 0).is_none() {
        return Err(bad("expected fixed-width column"));
    }
    let mut column = None;
    visit_column_bounded(
        kind,
        schema_version,
        bytes,
        max_uncompressed,
        |rows, _, raw| {
            let column = column.get_or_insert_with(|| {
                crate::batch::CompactFixedColumn::new(kind, rows).expect("supported kind")
            });
            match raw {
                None => column.push(crate::batch::BatchValue::Null),
                Some(raw) if code == 5 => {
                    let text = std::str::from_utf8(raw).map_err(storage)?;
                    column.push(crate::batch::BatchValue::Date(text))
                }
                Some(raw) if code == 4 => {
                    let Kind::Decimal(precision, scale) = kind else {
                        unreachable!()
                    };
                    let coefficient = i128::from_le_bytes(raw.try_into().unwrap());
                    if coefficient.unsigned_abs() >= 10u128.pow(*precision as u32) {
                        return Err(storage("invalid column DECIMAL"));
                    }
                    column.push(crate::batch::BatchValue::Decimal(FixedDecimal {
                        coefficient,
                        scale: *scale,
                    }))
                }
                Some(raw) => {
                    use crate::batch::BatchValue;
                    let value = match code {
                        1 => BatchValue::UInt(u64::from_le_bytes(raw.try_into().unwrap())),
                        2 => {
                            let value = i64::from_le_bytes(raw.try_into().unwrap());
                            validate_numeric(kind, &Cell::Int(value))
                                .map_err(|_| storage("invalid numeric column value"))?;
                            BatchValue::Int(value)
                        }
                        3 => {
                            let value = f64::from_le_bytes(raw.try_into().unwrap());
                            if !value.is_finite() {
                                return Err(storage("non-finite column float"));
                            }
                            validate_numeric(kind, &Cell::Float(value))
                                .map_err(|_| storage("invalid numeric column value"))?;
                            BatchValue::Float(value)
                        }
                        8 => BatchValue::Time(i64::from_le_bytes(raw.try_into().unwrap())),
                        _ => return Err(storage("invalid fixed-width column type")),
                    };
                    column.push(value)
                }
            }
        },
    )?;
    Ok(column
        .unwrap_or_else(|| crate::batch::CompactFixedColumn::new(kind, 0).expect("supported kind")))
}

/// Decode a physical range while validating the entire encoded column.
pub(crate) fn decode_fixed_span(
    kind: &Kind,
    schema_version: u64,
    bytes: &[u8],
    expected_rows: u32,
    span: std::ops::Range<u32>,
    budget: &crate::batch::lease::Budget,
    cancel: &std::sync::atomic::AtomicBool,
) -> Result<(
    crate::batch::CompactFixedColumn,
    crate::batch::lease::Reservation,
)> {
    use crate::batch::{BatchValue, CompactFixedColumn};
    crate::types::check_cancel(cancel)?;
    if span.start > span.end || span.end > expected_rows || bytes.len() < 32 {
        return Err(storage("invalid fixed column span"));
    }
    if u32::from_le_bytes(bytes[20..24].try_into().unwrap()) != expected_rows {
        return Err(storage("column row count mismatch"));
    }
    let uncompressed = u32::from_le_bytes(bytes[24..28].try_into().unwrap()) as usize;
    // A noncanonical DATE converts the accumulated day vector to owned
    // strings. Account for the old and growing legacy vectors coexisting,
    // including their per-date formatting buffers.
    let row_bound = if matches!(kind, Kind::Date) {
        8 * std::mem::size_of::<Cell>() + 128
    } else {
        std::mem::size_of::<Cell>()
    };
    let charge = (expected_rows as usize)
        .checked_mul(row_bound)
        .and_then(|n| uncompressed.checked_mul(2).and_then(|v| n.checked_add(v)))
        .and_then(|n| n.checked_add(bytes.len()))
        .ok_or_else(|| Error::resource("column decode budget overflow"))?;
    let ticket = budget.reserve(charge)?;
    let (code, _, _) = type_code(kind)?;
    let mut column = CompactFixedColumn::new(kind, (span.end - span.start) as usize)
        .ok_or_else(|| bad("expected fixed-width column"))?;
    let mut row = 0u32;
    visit_column_bounded(kind, schema_version, bytes, charge, |_, _, raw| {
        crate::types::check_cancel(cancel)?;
        let value = match raw {
            None => BatchValue::Null,
            Some(raw) => match code {
                1 => BatchValue::UInt(u64::from_le_bytes(raw.try_into().unwrap())),
                2 => {
                    let value = i64::from_le_bytes(raw.try_into().unwrap());
                    validate_numeric(kind, &Cell::Int(value))
                        .map_err(|_| storage("invalid numeric column value"))?;
                    BatchValue::Int(value)
                }
                3 => {
                    let value = f64::from_le_bytes(raw.try_into().unwrap());
                    if !value.is_finite() {
                        return Err(storage("non-finite column float"));
                    }
                    validate_numeric(kind, &Cell::Float(value))
                        .map_err(|_| storage("invalid numeric column value"))?;
                    BatchValue::Float(value)
                }
                4 => {
                    let Kind::Decimal(precision, scale) = kind else {
                        unreachable!()
                    };
                    let coefficient = i128::from_le_bytes(raw.try_into().unwrap());
                    if coefficient.unsigned_abs() >= 10u128.pow(*precision as u32) {
                        return Err(storage("invalid column DECIMAL"));
                    }
                    BatchValue::Decimal(FixedDecimal {
                        coefficient,
                        scale: *scale,
                    })
                }
                5 => BatchValue::Date(std::str::from_utf8(raw).map_err(storage)?),
                8 => BatchValue::Time(i64::from_le_bytes(raw.try_into().unwrap())),
                _ => return Err(storage("invalid fixed-width column type")),
            },
        };
        if span.contains(&row) {
            column.push(value)?;
        }
        row += 1;
        Ok(())
    })?;
    Ok((column, ticket))
}

struct ColumnHeader {
    code: u16,
    rows: usize,
    length: usize,
    width: usize,
}

fn column_header(kind: &Kind, schema_version: u64, bytes: &[u8]) -> Result<ColumnHeader> {
    let (code, encoding, width) = type_code(kind)?;
    if bytes.len() < 32 || &bytes[..4] != b"MCOL" {
        return Err(storage("invalid column header"));
    }
    let u16_at = |at| u16::from_le_bytes(bytes[at..at + 2].try_into().unwrap());
    let u32_at = |at| u32::from_le_bytes(bytes[at..at + 4].try_into().unwrap());
    let u64_at = |at| u64::from_le_bytes(bytes[at..at + 8].try_into().unwrap());
    if u16_at(4) != FORMAT_V1
        || u16_at(6) != code
        || (bytes[8] != encoding && !(matches!(code, 13 | 14) && bytes[8] == 1))
        || bytes[9] > 2
        || bytes[10..12] != [0, 0]
        || u64_at(12) != schema_version
    {
        return Err(storage("unknown or mismatched column format"));
    }
    let rows = u32_at(20) as usize;
    let length = u32_at(24) as usize;
    check_column_crc(bytes)?;
    Ok(ColumnHeader {
        code,
        rows,
        length,
        width: if bytes[8] == 0 { width } else { 0 },
    })
}

/// Borrow validated offsets instead of allocating one usize per variable cell.
/// A point read and a scan must reject the same invalid column layout.
struct ColumnValues<'a> {
    validity: &'a [u8],
    data: &'a [u8],
    offsets: &'a [[u8; 4]],
    width: usize,
}

impl<'a> ColumnValues<'a> {
    fn parse(header: &ColumnHeader, payload: &'a [u8]) -> Result<Self> {
        let ColumnHeader {
            code, rows, width, ..
        } = *header;
        let bitmap_len = rows.div_ceil(8);
        if bitmap_len > payload.len() {
            return Err(storage("invalid validity bitmap"));
        }
        let validity = &payload[..bitmap_len];
        if !rows.is_multiple_of(8) && validity.last().is_some_and(|last| *last >> (rows % 8) != 0) {
            return Err(storage("invalid validity padding"));
        }
        let rest = &payload[bitmap_len..];
        let (offsets, data) = if width != 0 {
            if rows.checked_mul(width) != Some(rest.len()) {
                return Err(storage("invalid fixed column length"));
            }
            (&[][..], rest)
        } else {
            let bytes = rows
                .checked_add(1)
                .and_then(|n| n.checked_mul(4))
                .ok_or_else(|| storage("column offset overflow"))?;
            let (raw, data) = rest
                .split_at_checked(bytes)
                .ok_or_else(|| storage("invalid column offsets"))?;
            let (offsets, _) = raw.as_chunks::<4>();
            if u32::from_le_bytes(offsets[0]) != 0
                || u32::from_le_bytes(offsets[rows]) as usize != data.len()
            {
                return Err(storage("invalid column offsets"));
            }
            let element = match code {
                13 => size_of::<f32>(),
                14 => size_of::<f64>(),
                _ => 0,
            };
            for pair in offsets.windows(2) {
                let start = u32::from_le_bytes(pair[0]) as usize;
                let end = u32::from_le_bytes(pair[1]) as usize;
                if start > end || end > data.len() {
                    return Err(storage("invalid column offsets"));
                }
                if element != 0
                    && (!(end - start).is_multiple_of(element)
                        || (end - start) / element > MAX_DIMENSION)
                {
                    return Err(storage("invalid vector column length"));
                }
            }
            (offsets, data)
        };
        let values = Self {
            validity,
            data,
            offsets,
            width,
        };
        for row in 0..rows {
            if !values.present(row) {
                let raw = values.raw(row);
                if (width == 0 && !raw.is_empty()) || raw.iter().any(|b| *b != 0) {
                    return Err(storage("noncanonical NULL column value"));
                }
            }
        }
        Ok(values)
    }

    fn present(&self, row: usize) -> bool {
        self.validity[row / 8] & (1 << (row % 8)) != 0
    }

    fn raw(&self, row: usize) -> &'a [u8] {
        if self.width != 0 {
            return &self.data[row * self.width..(row + 1) * self.width];
        }
        let at = |i: usize| u32::from_le_bytes(self.offsets[i]) as usize;
        &self.data[at(row)..at(row + 1)]
    }
}

fn visit_column_bounded(
    kind: &Kind,
    schema_version: u64,
    bytes: &[u8],
    max_uncompressed: usize,
    mut visit: impl FnMut(usize, usize, Option<&[u8]>) -> Result<()>,
) -> Result<()> {
    let header = column_header(kind, schema_version, bytes)?;
    let ColumnHeader { rows, length, .. } = header;
    let allocation = rows
        .checked_mul(std::mem::size_of::<Cell>())
        .and_then(|n| length.checked_mul(2).and_then(|bytes| n.checked_add(bytes)))
        .ok_or_else(|| Error::resource("column decode budget overflow"))?;
    if allocation > max_uncompressed {
        return Err(Error::resource("column exceeds decode budget"));
    }
    let payload = column_payload(bytes, length, max_uncompressed)?;
    let values = ColumnValues::parse(&header, &payload)?;
    let arena_bytes = if kind.is_text() {
        (0..rows)
            .map(|i| values.raw(i).len())
            .filter(|len| *len > 12)
            .sum()
    } else {
        0
    };
    for row in 0..rows {
        visit(
            rows,
            arena_bytes,
            values.present(row).then(|| values.raw(row)),
        )?;
    }
    Ok(())
}

// Traverse with the same serde_json value parser and recursion limit as Value,
// but retain neither array elements nor object members.
struct ValidJson;
struct ValidJsonKey;
impl<'de> serde::Deserialize<'de> for ValidJsonKey {
    fn deserialize<D: serde::Deserializer<'de>>(
        deserializer: D,
    ) -> std::result::Result<Self, D::Error> {
        struct Visitor;
        impl serde::de::Visitor<'_> for Visitor {
            type Value = ValidJsonKey;
            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("a JSON object key")
            }
            fn visit_str<E: serde::de::Error>(
                self,
                _: &str,
            ) -> std::result::Result<ValidJsonKey, E> {
                Ok(ValidJsonKey)
            }
        }
        deserializer.deserialize_str(Visitor)
    }
}
impl<'de> serde::Deserialize<'de> for ValidJson {
    fn deserialize<D: serde::Deserializer<'de>>(
        deserializer: D,
    ) -> std::result::Result<Self, D::Error> {
        struct Visitor;
        impl<'de> serde::de::Visitor<'de> for Visitor {
            type Value = ValidJson;
            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("a JSON value")
            }
            fn visit_bool<E: serde::de::Error>(self, _: bool) -> std::result::Result<ValidJson, E> {
                Ok(ValidJson)
            }
            fn visit_i64<E: serde::de::Error>(self, _: i64) -> std::result::Result<ValidJson, E> {
                Ok(ValidJson)
            }
            fn visit_u64<E: serde::de::Error>(self, _: u64) -> std::result::Result<ValidJson, E> {
                Ok(ValidJson)
            }
            fn visit_f64<E: serde::de::Error>(self, _: f64) -> std::result::Result<ValidJson, E> {
                Ok(ValidJson)
            }
            fn visit_str<E: serde::de::Error>(self, _: &str) -> std::result::Result<ValidJson, E> {
                Ok(ValidJson)
            }
            fn visit_unit<E: serde::de::Error>(self) -> std::result::Result<ValidJson, E> {
                Ok(ValidJson)
            }
            fn visit_seq<A: serde::de::SeqAccess<'de>>(
                self,
                mut seq: A,
            ) -> std::result::Result<ValidJson, A::Error> {
                while seq.next_element::<ValidJson>()?.is_some() {}
                Ok(ValidJson)
            }
            fn visit_map<A: serde::de::MapAccess<'de>>(
                self,
                mut map: A,
            ) -> std::result::Result<ValidJson, A::Error> {
                while map.next_key::<ValidJsonKey>()?.is_some() {
                    map.next_value::<ValidJson>()?;
                }
                Ok(ValidJson)
            }
        }
        deserializer.deserialize_any(Visitor)
    }
}

fn decode_cell_value(kind: &Kind, code: u16, raw: &[u8]) -> Result<Cell> {
    let value = match code {
        1 => Cell::UInt(u64::from_le_bytes(raw.try_into().unwrap())),
        2 => Cell::Int(i64::from_le_bytes(raw.try_into().unwrap())),
        3 => {
            let f = f64::from_le_bytes(raw.try_into().unwrap());
            if !f.is_finite() {
                return Err(storage("non-finite column float"));
            }
            Cell::Float(f)
        }
        4 => {
            let Kind::Decimal(_, scale) = kind else {
                unreachable!()
            };
            let value = FixedDecimal {
                coefficient: i128::from_le_bytes(raw.try_into().unwrap()),
                scale: *scale,
            }
            .into_cell();
            decimal_coefficient(kind, &value).map_err(|_| storage("invalid column DECIMAL"))?;
            value
        }
        8 => Cell::Time(i64::from_le_bytes(raw.try_into().unwrap())),
        10 => Cell::Binary(raw.to_vec()),
        11 => wide_decimal_value(kind, raw)?,
        13 => {
            let values: Vec<f32> = raw
                .chunks_exact(4)
                .map(|b| f32::from_le_bytes(b.try_into().unwrap()))
                .collect();
            if values.iter().any(|n| !n.is_finite()) {
                return Err(storage("invalid vector"));
            }
            Cell::Vector(values)
        }
        14 => {
            let values: Vec<f64> = raw
                .chunks_exact(8)
                .map(|b| f64::from_le_bytes(b.try_into().unwrap()))
                .collect();
            if values.iter().any(|n| !n.is_finite()) {
                return Err(storage("invalid vector"));
            }
            Cell::Vector64(values)
        }
        _ => {
            let text = std::str::from_utf8(raw).map_err(storage)?.to_owned();
            match code {
                5 => Cell::Date(text),
                6 => Cell::DateTime(text),
                7 => Cell::Timestamp(text),
                9 => Cell::Text(text),
                12 => {
                    serde_json::from_str::<ValidJson>(&text).map_err(storage)?;
                    Cell::Json(text)
                }
                _ => return Err(storage("unknown column type")),
            }
        }
    };
    validate_numeric(kind, &value).map_err(|_| storage("invalid numeric column value"))?;
    Ok(value)
}

/// Decode one slot without allocating a vector of the other cells. The CRC and
/// all layout boundaries are checked before interpreting the selected value.
pub(crate) fn decode_column_cell_at(
    kind: &Kind,
    schema_version: u64,
    bytes: &[u8],
    expected_rows: u32,
    offset: u32,
    budget: usize,
) -> Result<Cell> {
    let header = column_header(kind, schema_version, bytes)?;
    if header.rows != expected_rows as usize || offset >= expected_rows {
        return Err(storage("unknown or mismatched column format or row offset"));
    }
    let payload = column_payload(bytes, header.length, budget)?;
    let values = ColumnValues::parse(&header, &payload)?;
    let row = offset as usize;
    let raw = values.raw(row);
    let allocation = std::mem::size_of::<Cell>()
        .checked_add(raw.len().saturating_mul(2))
        .and_then(|n| n.checked_add(if bytes[9] == 0 { 0 } else { payload.len() }))
        .ok_or_else(|| Error::resource("column decode budget overflow"))?;
    if allocation > budget {
        return Err(Error::resource("column exceeds decode budget"));
    }
    if !values.present(row) {
        return Ok(Cell::Null);
    }
    decode_cell_value(kind, header.code, raw)
}

#[cfg(test)]
mod tests {
    #[test]
    fn int32_vector_matches_canonical_column_encoding() {
        let values = [
            i64::from(i32::MIN),
            7,
            -8,
            i64::from(i32::MAX),
            2,
            3,
            4,
            5,
            6,
        ];
        let mask = [0b1111_1101, 0];
        let cells = values
            .iter()
            .enumerate()
            .map(|(i, &value)| {
                if mask[i / 8] & (1 << (i % 8)) == 0 {
                    Cell::Null
                } else {
                    Cell::Int(value)
                }
            })
            .collect::<Vec<_>>();
        let vector = encode_int32_vector(1, &values, &mask, true, false).unwrap();
        let canonical = encode_column_with_bloom(&Kind::Int32, 1, &cells, false).unwrap();
        assert_eq!(vector.bytes, canonical.bytes);
        assert_eq!(
            encode_stats(&vector.stats).unwrap(),
            encode_stats(&canonical.stats).unwrap()
        );
        assert!(encode_int32_vector(1, &values, &mask, false, false).is_err());
        assert!(encode_int32_vector(1, &[i64::MAX], &[1], true, false).is_err());
    }

    #[test]
    fn w4_p1b1_json_validation_matches_value() {
        let mut cases: Vec<Vec<u8>> = vec![
            br#"{"a":[0,true,null,"ok"],"a":1}"#.to_vec(),
            b"[1,]".to_vec(),
            b"1e99999".to_vec(),
            b"01".to_vec(),
            br#""\ud800""#.to_vec(),
            vec![b'"', 0xff, b'"'],
            b"1 trailing".to_vec(),
            b"-0.00001e-300".to_vec(),
            br#"{"\u0061\n":"\uD834\uDD1E"}"#.to_vec(),
            format!("{{\"{}\":0}}", "\\u0061".repeat(10_000)).into_bytes(),
            format!("[{}]", "0,".repeat(100_000) + "0").into_bytes(),
        ];
        for depth in [126, 127, 128, 129] {
            cases.push(format!("{}0{}", "[".repeat(depth), "]".repeat(depth)).into_bytes());
        }
        for bytes in cases {
            let value = serde_json::from_slice::<serde_json::Value>(&bytes).is_ok();
            let streamed = serde_json::from_slice::<super::ValidJson>(&bytes).is_ok();
            assert_eq!(
                streamed,
                value,
                "{:?}",
                String::from_utf8_lossy(&bytes[..bytes.len().min(80)])
            );
        }
    }
    use super::*;
    #[test]
    fn lz4_columns_round_trip_and_reject_damage() {
        let cases = [
            (Kind::Int, Cell::Int(-7)),
            (Kind::Uint64, Cell::UInt(42)),
            (Kind::Float, Cell::Float(3.5)),
            (Kind::Date, Cell::Date("2024-02-29".into())),
            (
                Kind::DateTime(6),
                Cell::DateTime("2024-02-29 12:34:56.000000".into()),
            ),
            (Kind::Decimal(20, 3), Cell::Decimal("-123.120".into())),
            (Kind::Text, Cell::Text("repeated text value".into())),
            (Kind::Binary, Cell::Binary(vec![1, 2, 3, 255])),
        ];
        for (kind, value) in cases {
            let mut values = vec![value; 256];
            values[17] = Cell::Null;
            let encoded = encode_column_compressed(&kind, 9, &values, true).unwrap();
            assert_eq!(encoded.bytes[9], 2, "{kind:?}");
            assert_eq!(
                decode_column_bounded(&kind, 9, &encoded.bytes, 1024 * 1024).unwrap(),
                values
            );
            for row in [0, 17, 255] {
                assert_eq!(
                    decode_column_cell_at(&kind, 9, &encoded.bytes, 256, row, 1024 * 1024).unwrap(),
                    values[row as usize]
                );
            }
            if kind.is_text() {
                let col =
                    decode_text_column_bounded(&kind, 9, &encoded.bytes, 1024 * 1024).unwrap();
                assert_eq!(col.len(), values.len());
            }
            if matches!(
                kind,
                Kind::Int | Kind::Uint64 | Kind::Float | Kind::Date | Kind::Decimal(_, _)
            ) {
                let col =
                    decode_fixed_column_bounded(&kind, 9, &encoded.bytes, 1024 * 1024).unwrap();
                for (row, expected) in values.iter().enumerate() {
                    assert_eq!(col.value(row).unwrap().into_cell(), *expected);
                }
            }
            assert!(decode_column_bounded(&kind, 9, &encoded.bytes, 1).is_err());
            assert!(decode_column_cell_at(&kind, 9, &encoded.bytes, 256, 0, 1).is_err());
            let mut damaged = encoded.bytes.clone();
            *damaged.last_mut().unwrap() ^= 1;
            assert!(decode_column_bounded(&kind, 9, &damaged, 1024 * 1024).is_err());
            assert!(
                decode_column_bounded(
                    &kind,
                    9,
                    &encoded.bytes[..encoded.bytes.len() - 1],
                    1024 * 1024
                )
                .is_err()
            );
            let mut wrong_length = encoded.bytes.clone();
            let length = u32::from_le_bytes(wrong_length[24..28].try_into().unwrap()) + 1;
            wrong_length[24..28].copy_from_slice(&length.to_le_bytes());
            let mut crc = crc32fast::Hasher::new();
            crc.update(&wrong_length[..28]);
            crc.update(&wrong_length[32..]);
            wrong_length[28..32].copy_from_slice(&crc.finalize().to_le_bytes());
            assert!(decode_column_bounded(&kind, 9, &wrong_length, 1024 * 1024).is_err());
        }
        let short = encode_column_compressed(&Kind::Int, 1, &[Cell::Int(1)], true).unwrap();
        assert_eq!(short.bytes[9], 0);
    }
    fn hex(bytes: &[u8]) -> String {
        bytes.iter().map(|b| format!("{b:02x}")).collect()
    }
    #[test]
    fn integer_progression_checks_ranks_bounds_and_all_payload_bytes() {
        for (kind, values, step, matches) in [
            (
                Kind::Int8,
                vec![Cell::Int(-1), Cell::Int(0), Cell::Int(1)],
                1,
                true,
            ),
            (Kind::Uint32, vec![Cell::Int(0), Cell::Int(1)], 1, true),
            (
                Kind::Uint64,
                vec![Cell::UInt(u64::MAX), Cell::UInt(0)],
                1,
                false,
            ),
            (Kind::Int, vec![Cell::Int(0), Cell::Null], 1, false),
            (Kind::Uint64, vec![Cell::UInt(19); 8192], 0, true),
            (Kind::Uint64, vec![Cell::UInt(19), Cell::UInt(20)], 0, false),
        ] {
            let first = integer_sort_rank(&sort_key_field(&kind, &values[0]).unwrap());
            let rows = values.len() as u32;
            let mut bytes = encode_column_compressed(&kind, 9, &values, true)
                .unwrap()
                .bytes;
            let check =
                |data: &[u8], n, budget| integer_progression(&kind, 9, data, n, step, budget);
            assert_eq!(check(&bytes, rows, 1 << 20).unwrap(), (first, matches));
            assert!(check(&bytes, rows + 1, 1 << 20).is_err());
            assert!(check(&bytes, rows, 1).is_err());
            *bytes.last_mut().unwrap() ^= 1;
            assert!(check(&bytes, rows, 1 << 20).is_err());
        }
        // A mismatch in row two must not hide an out-of-range third value.
        let bytes = encode_column(&Kind::Int, 9, &[Cell::Int(0), Cell::Int(3), Cell::Int(128)])
            .unwrap()
            .bytes;
        assert!(integer_progression(&Kind::Int8, 9, &bytes, 3, 1, 4096).is_err());
    }

    #[test]
    fn direct_fixed_columns_match_legacy_and_validate_decimal() {
        let cases = [
            (
                Kind::Int,
                vec![Cell::Int(i64::MIN), Cell::Null, Cell::Int(i64::MAX)],
            ),
            (
                Kind::Uint64,
                vec![Cell::UInt(0), Cell::Null, Cell::UInt(u64::MAX)],
            ),
            (
                Kind::Float,
                vec![Cell::Float(-2.5), Cell::Null, Cell::Float(1.5)],
            ),
            (
                Kind::Time(6),
                vec![Cell::Time(-1234567), Cell::Null, Cell::Time(1234567)],
            ),
            (
                Kind::Decimal(15, 2),
                vec![
                    Cell::Decimal("-123.45".into()),
                    Cell::Null,
                    Cell::Decimal("0.01".into()),
                ],
            ),
            (
                Kind::Decimal(38, 2),
                vec![
                    Cell::Decimal("999999999999999999999999999999999999.99".into()),
                    Cell::Null,
                    Cell::Decimal("0.01".into()),
                ],
            ),
        ];
        for (kind, values) in cases {
            let bytes = encode_column(&kind, 7, &values).unwrap().bytes;
            let expected = decode_column_bounded(&kind, 7, &bytes, 1_000_000).unwrap();
            let actual = decode_fixed_column_bounded(&kind, 7, &bytes, 1_000_000).unwrap();
            assert_eq!(actual.len(), expected.len());
            for (row, expected) in expected.iter().enumerate() {
                assert_eq!(&actual.value(row).unwrap().into_cell(), expected);
            }
        }
        let mut corrupt = FIXTURE_DECIMAL_COLUMN;
        corrupt[33..49].copy_from_slice(&10_000_000_000i128.to_le_bytes());
        let mut hasher = crc32fast::Hasher::new();
        hasher.update(&corrupt[..28]);
        hasher.update(&corrupt[32..]);
        corrupt[28..32].copy_from_slice(&hasher.finalize().to_le_bytes());
        let kind = Kind::Decimal(10, 2);
        assert!(decode_column_bounded(&kind, 7, &corrupt, 1_000_000).is_err());
        assert!(decode_fixed_column_bounded(&kind, 7, &corrupt, 1_000_000).is_err());
    }

    #[test]
    fn direct_text_column_matches_legacy_and_rejects_corruption() {
        let mut values = Vec::new();
        for row in 0..130 {
            values.push(match row % 6 {
                0 => Cell::Null,
                1 => Cell::Text(String::new()),
                2 => Cell::Text("abcdefghijkl".into()),
                3 => Cell::Text("abcdefghijklm".into()),
                4 => Cell::Text("多字节字符".into()),
                _ => Cell::Text("wide-string-".repeat(30)),
            });
        }
        for input in [&values[..], &[][..]] {
            let bytes = encode_column(&Kind::Text, 7, input).unwrap().bytes;
            let expected = decode_column_bounded(&Kind::Text, 7, &bytes, 1_000_000).unwrap();
            let column = decode_text_column_bounded(&Kind::Text, 7, &bytes, 1_000_000).unwrap();
            assert_eq!(column.len(), expected.len());
            for (row, expected) in expected.iter().enumerate() {
                let actual = column
                    .get(row)
                    .unwrap()
                    .map_or(Cell::Null, |s| Cell::Text(s.to_owned()));
                assert_eq!(&actual, expected);
            }
            for end in 0..bytes.len() {
                assert!(
                    decode_text_column_bounded(&Kind::Text, 7, &bytes[..end], 1_000_000).is_err()
                );
            }
        }
        for index in [32, FIXTURE_TEXT_COLUMN.len() - 1] {
            let mut corrupt = FIXTURE_TEXT_COLUMN;
            corrupt[index] = 255;
            let mut hasher = crc32fast::Hasher::new();
            hasher.update(&corrupt[..28]);
            hasher.update(&corrupt[32..]);
            corrupt[28..32].copy_from_slice(&hasher.finalize().to_le_bytes());
            assert!(decode_column_bounded(&Kind::Text, 7, &corrupt, 1_000_000).is_err());
            assert!(decode_text_column_bounded(&Kind::Text, 7, &corrupt, 1_000_000).is_err());
        }
        assert!(
            decode_text_column_bounded(&Kind::Int, 7, &FIXTURE_TEXT_COLUMN, 1_000_000).is_err()
        );
    }

    #[test]
    fn adr_fixtures() {
        assert_eq!(column_key(1, 2, 3, 4), FIXTURE_COLUMN_KEY);
        assert_eq!(row_position_key(1, 2, 5, 9), FIXTURE_ROW_POSITION_V9);
        assert_eq!(row_position_key(1, 2, 5, 8), FIXTURE_ROW_POSITION_V8);
        assert_eq!(
            hex(&column_key(1, 2, 3, 4)),
            "010300000000000000010000000000000002000000000000000300000004"
        );
        assert_eq!(
            hex(&row_position_key(1, 2, 5, 9)),
            "0106000000000000000100000000000000020000000000000005fffffffffffffff6"
        );
        assert!(row_position_key(1, 2, 5, 9) < row_position_key(1, 2, 5, 8));
        let col = encode_column(&Kind::Uint64, 7, &[Cell::UInt(42), Cell::Null]).unwrap();
        assert_eq!(col.bytes, FIXTURE_U64_COLUMN);
        assert_eq!(
            hex(&col.bytes),
            "4d434f4c010001000000000007000000000000000200000011000000147a27bd012a000000000000000000000000000000"
        );
        assert_eq!(
            decode_column(&Kind::Uint64, 7, &col.bytes).unwrap(),
            vec![Cell::UInt(42), Cell::Null]
        );
        let decimal = [Cell::Decimal("-1.25".into()), Cell::Null];
        assert_eq!(
            encode_column(&Kind::Decimal(10, 2), 7, &decimal)
                .unwrap()
                .bytes,
            FIXTURE_DECIMAL_COLUMN
        );
        assert_eq!(
            decode_column(&Kind::Decimal(10, 2), 7, &FIXTURE_DECIMAL_COLUMN).unwrap(),
            decimal
        );
        let text = [Cell::Text("".into()), Cell::Null, Cell::Text("a\0".into())];
        assert_eq!(
            encode_column(&Kind::Text, 7, &text).unwrap().bytes,
            FIXTURE_TEXT_COLUMN
        );
        assert_eq!(
            decode_column(&Kind::Text, 7, &FIXTURE_TEXT_COLUMN).unwrap(),
            text
        );
    }
    #[test]
    fn variable_preserves_escapes_and_terminators() {
        for value in [
            vec![],
            vec![0],
            vec![255, 0, 0, 1],
            vec![42; 8192],
            vec![0; 4096],
        ] {
            let mut expected = vec![9];
            for &byte in &value {
                expected.push(byte);
                if byte == 0 {
                    expected.push(255);
                }
            }
            expected.extend_from_slice(&[0, 0]);
            let mut actual = vec![9];
            variable(&mut actual, &value);
            assert_eq!(actual, expected);
        }
    }

    #[test]
    fn order_and_prefix_match_sql_comparison() {
        for (kind, values) in [
            (
                Kind::Int,
                vec![
                    Cell::Int(i64::MIN),
                    Cell::Int(-1),
                    Cell::Int(0),
                    Cell::Int(1),
                    Cell::Int(i64::MAX),
                ],
            ),
            (
                Kind::Float,
                vec![
                    Cell::Float(-100.0),
                    Cell::Float(-0.0),
                    Cell::Float(0.0),
                    Cell::Float(1.0),
                ],
            ),
            (
                Kind::Decimal(10, 2),
                vec![
                    Cell::Decimal("-12.30".into()),
                    Cell::Decimal("-1.00".into()),
                    Cell::Decimal("0.00".into()),
                    Cell::Decimal("2.30".into()),
                ],
            ),
            (
                Kind::Decimal(65, 2),
                vec![
                    Cell::Decimal("-1234567890123456789012345678901234567890.10".into()),
                    Cell::Decimal("0.00".into()),
                    Cell::Decimal("1234567890123456789012345678901234567890.10".into()),
                ],
            ),
            (
                Kind::Binary,
                vec![
                    Cell::Binary(vec![]),
                    Cell::Binary(vec![0]),
                    Cell::Binary(vec![0, 255]),
                    Cell::Binary(vec![1]),
                ],
            ),
            (
                Kind::Json,
                vec![Cell::Json("[1]".into()), Cell::Json("{}".into())],
            ),
            (
                Kind::Vector(2),
                vec![
                    Cell::Vector(vec![-2.0, 4.0]),
                    Cell::Vector(vec![-0.0, 1.0]),
                    Cell::Vector(vec![0.0, 1.0]),
                    Cell::Vector(vec![3.0, -1.0]),
                ],
            ),
            (
                Kind::Vector64(2),
                vec![
                    Cell::Vector64(vec![-2.0, 4.0]),
                    Cell::Vector64(vec![-0.0, 1.0]),
                    Cell::Vector64(vec![0.0, 1.0]),
                    Cell::Vector64(vec![3.0, -1.0]),
                ],
            ),
            (
                Kind::Text,
                vec![
                    Cell::Text("".into()),
                    Cell::Text("a".into()),
                    Cell::Text("a\0".into()),
                    Cell::Text("aa".into()),
                    Cell::Text("b".into()),
                ],
            ),
        ] {
            for a in &values {
                let encoded = sort_key_field(&kind, a).unwrap();
                let (decoded, consumed) =
                    decode_sort_key(std::slice::from_ref(&kind), &encoded).unwrap();
                assert_eq!(consumed, encoded.len());
                assert_eq!(
                    crate::expr::compare(a, &decoded[0]).unwrap(),
                    Ordering::Equal
                );
                for b in &values {
                    let sql = crate::expr::compare(a, b).unwrap();
                    assert_eq!(
                        sort_key_field(&kind, a)
                            .unwrap()
                            .cmp(&sort_key_field(&kind, b).unwrap()),
                        sql
                    );
                    assert_eq!(
                        equality_key(&kind, a).unwrap() == equality_key(&kind, b).unwrap(),
                        sql == Ordering::Equal
                    );
                }
            }
        }
        let kinds = [Kind::Text, Kind::Int];
        let first = sort_key(&kinds[..1], &[Cell::Text("a".into())]).unwrap();
        let full = sort_key(&kinds, &[Cell::Text("a".into()), Cell::Int(-1)]).unwrap();
        let other = sort_key(&kinds, &[Cell::Text("aa".into()), Cell::Int(-1)]).unwrap();
        assert_eq!(
            decode_sort_key(&kinds, &full).unwrap(),
            (vec![Cell::Text("a".into()), Cell::Int(-1)], full.len())
        );
        for len in 0..full.len() {
            assert!(decode_sort_key(&kinds, &full[..len]).is_err());
        }
        assert!(full.starts_with(&first));
        assert!(full < prefix_end(&first).unwrap());
        assert!(other >= prefix_end(&first).unwrap());
        assert_eq!(prefix_end(&[255, 255]), None);
    }
    #[test]
    fn point_decode_all_scalar_types_and_large_fixed_column() {
        let mut cases = vec![
            (Kind::Uint64, Cell::UInt(u64::MAX)),
            (Kind::Bool, Cell::Int(1)),
            (Kind::Float32, Cell::Float(1.25)),
            (Kind::Date, Cell::Date("2026-01-02".into())),
            (
                Kind::DateTime(0),
                Cell::DateTime("2026-01-02 03:04:05".into()),
            ),
            (
                Kind::Timestamp(0),
                Cell::Timestamp("2026-01-02 03:04:05".into()),
            ),
            (Kind::Time(0), Cell::Time(-1234)),
        ];
        for kind in [
            Kind::Int,
            Kind::Int32,
            Kind::Int24,
            Kind::Int16,
            Kind::Int8,
            Kind::Uint32,
            Kind::Uint24,
            Kind::Uint16,
            Kind::Uint8,
        ] {
            cases.push((kind, Cell::Int(7)));
        }
        for kind in [Kind::Text, Kind::Char(12), Kind::Varchar(12)] {
            cases.push((kind, Cell::Text("a\0b".into())));
        }
        for kind in [
            Kind::Binary,
            Kind::Blob,
            Kind::FixedBinary(4),
            Kind::Varbinary(4),
        ] {
            cases.push((kind, Cell::Binary(vec![0, 255])));
        }
        for (kind, cell) in cases {
            let values = vec![cell.clone(), Cell::Null, cell];
            let encoded = encode_column(&kind, 3, &values).unwrap();
            for (i, expected) in decode_column(&kind, 3, &encoded.bytes)
                .unwrap()
                .iter()
                .enumerate()
            {
                assert_eq!(
                    decode_column_cell_at(&kind, 3, &encoded.bytes, 3, i as u32, 1024).unwrap(),
                    *expected,
                    "{kind:?} {i}"
                );
            }
        }
        let values = (0..4096).map(Cell::Int).collect::<Vec<_>>();
        let encoded = encode_column(&Kind::Int, 4, &values).unwrap();
        assert!(decode_column_bounded(&Kind::Int, 4, &encoded.bytes, 256).is_err());
        assert_eq!(
            decode_column_cell_at(&Kind::Int, 4, &encoded.bytes, 4096, 4095, 256).unwrap(),
            Cell::Int(4095)
        );
    }

    #[test]
    fn sealed_decimal_60000_matches_scalar_queries() {
        use crate::aggregate::FIXED_DECIMAL_BATCH_TRACE;
        use crate::engine::Engine;
        use crate::kv::{Database, ReadableDatabase};
        use crate::storage::column_layout::{SealBudget, try_auto_seal_table};
        use crate::storage::column_mvcc::CommitOutcome;
        use crate::storage::{DATABASE_FILE, View, column_catalog, column_layout, column_mvcc};
        let path = std::env::temp_dir().join(format!(
            "mors-decimal-cold-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let engine = Engine::open(&path).unwrap();
        let mut session = engine.session();
        let run = |session: &mut crate::engine::Session, sql: &str| {
            session
                .execute(sql, &[], false)
                .unwrap_or_else(|e| panic!("{sql}: {e:?}"))
        };
        run(
            &mut session,
            "CREATE TABLE cold_decimal(id INT PRIMARY KEY, day DATE, a DECIMAL(15,2), b DECIMAL(15,2), c DECIMAL(15,2), d DECIMAL(15,2), flag VARCHAR(1), status VARCHAR(1))",
        );
        for start in (0..60_000).step_by(250) {
            let rows = (start..start + 250)
                .map(|i| {
                    format!(
                        "({i},'{}',{}.00,0.{:02},0.05,5.00,'{}','{}')",
                        if i % 5 == 0 {
                            "1999-01-10"
                        } else if i % 3 == 0 {
                            "1998-08-10"
                        } else {
                            "1998-11-10"
                        },
                        i % 17 + 1,
                        (i % 3 + 1) * 10,
                        if i % 2 == 0 { "A" } else { "B" },
                        if i % 4 < 2 { "X" } else { "Y" }
                    )
                })
                .collect::<Vec<_>>()
                .join(",");
            run(
                &mut session,
                &format!("INSERT INTO cold_decimal VALUES {rows}"),
            );
        }
        drop(session);
        drop(engine);
        let db = Database::builder().open(path.join(DATABASE_FILE)).unwrap();
        let snapshot = db.begin_read().unwrap();
        let schema = {
            let view = View::Read(&snapshot, 0, None);
            let _access = view.column_access();
            view.schema("default.cold_decimal").unwrap()
        };
        drop(snapshot);
        loop {
            match try_auto_seal_table(
                &db,
                0,
                schema.id.unwrap(),
                &schema.primary,
                256,
                1,
                SealBudget {
                    max_rows: 256,
                    max_bytes: 1024 * 1024,
                    max_blocks: 1024,
                },
            )
            .unwrap()
            {
                Some(CommitOutcome::Committed(_)) => {}
                None => break,
                Some(CommitOutcome::Rejected(error) | CommitOutcome::Unknown(error)) => {
                    panic!("seal failed: {error}")
                }
            }
        }
        let snapshot = db.begin_read().unwrap();
        let read = column_mvcc::ReadView::borrow_snapshot(&snapshot).unwrap();
        let inputs =
            column_layout::scan_inputs(&read, 0, schema.id.unwrap(), 100_000, 16 * 1024 * 1024)
                .unwrap();
        assert!(inputs.deltas.is_empty());
        let catalog = column_catalog::catalog_snapshot(&snapshot, 0, schema.id.unwrap()).unwrap();
        assert!(catalog.block_count > 0);
        let blocks = catalog.block_count;
        drop(read);
        drop(snapshot);
        drop(db);
        let engine = Engine::open(&path).unwrap();
        let mut session = engine.session();
        let group = "SELECT flag,status,SUM(a),SUM(d),SUM(a-b),SUM(a*(1-b)),SUM(a*(1-b)*(1+c)),AVG(a),COUNT(*) FROM cold_decimal WHERE day >= DATE '1998-08-01' AND day < DATE '1998-12-01' GROUP BY flag,status ORDER BY flag,status";
        let scalar_group = "SELECT flag,status,SUM(CASE WHEN 1=1 THEN a ELSE NULL END),SUM(CASE WHEN 1=1 THEN d ELSE NULL END),SUM(CASE WHEN 1=1 THEN a-b ELSE NULL END),SUM(CASE WHEN 1=1 THEN a*(1-b) ELSE NULL END),SUM(CASE WHEN 1=1 THEN a*(1-b)*(1+c) ELSE NULL END),AVG(CASE WHEN 1=1 THEN a ELSE NULL END),COUNT(*) FROM cold_decimal WHERE day >= DATE '1998-08-01' AND day < DATE '1998-12-01' GROUP BY flag,status ORDER BY flag,status";
        let global = "SELECT SUM(a*b) FROM cold_decimal WHERE day >= DATE '1998-08-01' AND day < DATE '1998-12-01'";
        let scalar_global = "SELECT SUM(CASE WHEN 1=1 THEN a*b ELSE NULL END) FROM cold_decimal WHERE day >= DATE '1998-08-01' AND day < DATE '1998-12-01'";
        crate::execute::route::TEST_DISABLE_DECIMAL_SPECIALIZATION.set(true);
        for (name, vector, scalar) in [
            ("group", group, scalar_group),
            ("global", global, scalar_global),
        ] {
            let started = std::time::Instant::now();
            let expected = run(&mut session, scalar).rows;
            let scalar_elapsed = started.elapsed();
            FIXED_DECIMAL_BATCH_TRACE.with(|trace| trace.set((0, 0)));
            let started = std::time::Instant::now();
            let actual = run(&mut session, vector).rows;
            let vector_elapsed = started.elapsed();
            assert_eq!(actual, expected, "{name}");
            assert!(
                FIXED_DECIMAL_BATCH_TRACE.with(|trace| trace.get().0) > 0,
                "{name} did not use fixed aggregation"
            );
            println!(
                "sealed decimal rows=60000 blocks={blocks} query={name} scalar={scalar_elapsed:?} vector={vector_elapsed:?}"
            );
        }
        crate::execute::route::TEST_DISABLE_DECIMAL_SPECIALIZATION.set(false);
        drop(session);
        drop(engine);
        std::fs::remove_dir_all(path).unwrap();
    }

    #[test]
    fn decimal_group_and_global_batches_match_scalar_case_expressions() {
        use crate::aggregate::{FIXED_DECIMAL_BATCH_TRACE, GROUP_BATCH_TRACE};
        let path = std::env::temp_dir().join(format!(
            "mors-decimal-batch-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let engine = crate::engine::Engine::open(&path).unwrap();
        let mut session = engine.session();
        let run = |session: &mut crate::engine::Session, sql: &str| {
            session
                .execute(sql, &[], false)
                .unwrap_or_else(|e| panic!("{sql}: {e:?}"))
        };
        run(
            &mut session,
            "CREATE TABLE va(k VARCHAR(1), s VARCHAR(1), a DECIMAL(15,2), b DECIMAL(15,2), c DECIMAL(15,2))",
        );
        run(
            &mut session,
            "INSERT INTO va VALUES ('a','x',10.00,0.10,0.20),('a','x',20.00,0.20,0.30),('b','y',NULL,0.10,0.10),('b','y',-5.00,0.50,0.10)",
        );
        for suffix in [" GROUP BY k,s ORDER BY k,s", ""] {
            let keys = if suffix.is_empty() { "" } else { "k,s," };
            let vector = format!(
                "SELECT {keys}COUNT(*),COUNT(a),SUM(a),AVG(a),MIN(a),MAX(a),SUM(a*(1-b)),SUM(a*(1-b)*(1+c)) FROM va{suffix}"
            );
            let scalar = format!(
                "SELECT {keys}COUNT(*),COUNT(a),SUM(CASE WHEN 1=1 THEN a ELSE NULL END),AVG(CASE WHEN 1=1 THEN a ELSE NULL END),MIN(CASE WHEN 1=1 THEN a ELSE NULL END),MAX(CASE WHEN 1=1 THEN a ELSE NULL END),SUM(CASE WHEN 1=1 THEN a*(1-b) ELSE NULL END),SUM(CASE WHEN 1=1 THEN a*(1-b)*(1+c) ELSE NULL END) FROM va{suffix}"
            );
            GROUP_BATCH_TRACE.with(|trace| trace.set((0, 0)));
            FIXED_DECIMAL_BATCH_TRACE.with(|trace| trace.set((0, 0)));
            let expected = run(&mut session, &scalar).rows;
            let actual = run(&mut session, &vector).rows;
            assert_eq!(actual, expected, "{vector}");
            assert!(GROUP_BATCH_TRACE.with(|trace| trace.get().0) > 0);
            assert!(FIXED_DECIMAL_BATCH_TRACE.with(|trace| trace.get().0) > 0);
        }
        run(
            &mut session,
            "CREATE TABLE vn(k INT, i BIGINT, u BIGINT UNSIGNED, f DOUBLE)",
        );
        run(
            &mut session,
            "INSERT INTO vn VALUES (1,-2,3,1.5),(1,4,5,-0.5),(2,NULL,NULL,NULL)",
        );
        assert_eq!(
            run(
                &mut session,
                "SELECT COUNT(*),COUNT(k),COUNT(i),COUNT(u),COUNT(NULL) FROM vn"
            )
            .rows,
            vec![vec![
                Cell::Int(3),
                Cell::Int(3),
                Cell::Int(2),
                Cell::Int(2),
                Cell::Int(0)
            ]]
        );
        let scalar_numeric = run(&mut session, "SELECT k,COUNT(i),SUM(CASE WHEN 1=1 THEN i ELSE NULL END),AVG(CASE WHEN 1=1 THEN i ELSE NULL END),MIN(CASE WHEN 1=1 THEN i ELSE NULL END),MAX(CASE WHEN 1=1 THEN i ELSE NULL END),SUM(CASE WHEN 1=1 THEN u ELSE NULL END),AVG(CASE WHEN 1=1 THEN u ELSE NULL END),MIN(CASE WHEN 1=1 THEN u ELSE NULL END),MAX(CASE WHEN 1=1 THEN u ELSE NULL END),SUM(CASE WHEN 1=1 THEN f ELSE NULL END),AVG(CASE WHEN 1=1 THEN f ELSE NULL END),MIN(CASE WHEN 1=1 THEN f ELSE NULL END),MAX(CASE WHEN 1=1 THEN f ELSE NULL END) FROM vn GROUP BY k ORDER BY k").rows;
        FIXED_DECIMAL_BATCH_TRACE.with(|trace| trace.set((0, 0)));
        let vector_numeric = run(&mut session, "SELECT k,COUNT(i),SUM(i),AVG(i),MIN(i),MAX(i),SUM(u),AVG(u),MIN(u),MAX(u),SUM(f),AVG(f),MIN(f),MAX(f) FROM vn GROUP BY k ORDER BY k").rows;
        assert_eq!(vector_numeric, scalar_numeric);
        assert!(FIXED_DECIMAL_BATCH_TRACE.with(|trace| trace.get().0) > 0);
        run(
            &mut session,
            "CREATE TABLE vw(a DECIMAL(38,19), b DECIMAL(38,19))",
        );
        run(
            &mut session,
            "INSERT INTO vw VALUES (9999999999999999999.0000000000000000000,0.5000000000000000000)",
        );
        let scalar = run(
            &mut session,
            "SELECT SUM(CASE WHEN 1=1 THEN a*b ELSE NULL END) FROM vw",
        )
        .rows;
        FIXED_DECIMAL_BATCH_TRACE.with(|trace| trace.set((0, 0)));
        let vector = run(&mut session, "SELECT SUM(a*b) FROM vw").rows;
        assert_eq!(vector, scalar);
        assert!(FIXED_DECIMAL_BATCH_TRACE.with(|trace| trace.get().1) > 0);
        drop(session);
        drop(engine);
        std::fs::remove_dir_all(path).unwrap();
    }

    #[test]
    fn fixed_date_column_decodes_canonical_and_legacy_text() {
        for values in [
            vec![
                Cell::Date("0000-01-01".into()),
                Cell::Null,
                Cell::Date("2024-02-29".into()),
                Cell::Date("9999-12-31".into()),
            ],
            vec![
                Cell::Date("0000-00-00".into()),
                Cell::Date("2024-2-29".into()),
            ],
        ] {
            let encoded = encode_column(&Kind::Date, 3, &values).unwrap();
            let decoded =
                decode_fixed_column_bounded(&Kind::Date, 3, &encoded.bytes, 1024 * 1024).unwrap();
            assert_eq!(decoded.len(), values.len());
            for (row, expected) in values.into_iter().enumerate() {
                assert_eq!(decoded.value(row).unwrap().into_cell(), expected);
            }
        }
    }

    #[test]
    fn round_trip_and_pruning() {
        for (kind, values) in [
            (Kind::Int, vec![Cell::Null, Cell::Int(-3), Cell::Int(5)]),
            (
                Kind::Text,
                vec![Cell::Text("".into()), Cell::Null, Cell::Text("a\0z".into())],
            ),
            (
                Kind::Decimal(20, 3),
                vec![
                    Cell::Decimal("-123.120".into()),
                    Cell::Null,
                    Cell::Decimal("8.001".into()),
                ],
            ),
            (
                Kind::Float,
                vec![Cell::Float(-0.0), Cell::Null, Cell::Float(3.5)],
            ),
            (
                Kind::Binary,
                vec![Cell::Binary(vec![0, 255]), Cell::Null, Cell::Binary(vec![])],
            ),
            (
                Kind::Json,
                vec![
                    Cell::Json("{}".into()),
                    Cell::Null,
                    Cell::Json("[1,2]".into()),
                ],
            ),
            (
                Kind::Vector(2),
                vec![
                    Cell::Vector(vec![-1.0, 0.0]),
                    Cell::Null,
                    Cell::Vector(vec![1.0, 2.0]),
                ],
            ),
            (
                Kind::Vector64(2),
                vec![
                    Cell::Vector64(vec![-1.0, 0.0]),
                    Cell::Null,
                    Cell::Vector64(vec![1.0, 2.0]),
                ],
            ),
            (
                Kind::Decimal(65, 2),
                vec![
                    Cell::Decimal("-1234567890123456789012345678901234567890.10".into()),
                    Cell::Null,
                    Cell::Decimal("1234567890123456789012345678901234567890.10".into()),
                ],
            ),
        ] {
            let col = encode_column(&kind, 9, &values).unwrap();
            assert_eq!(decode_column(&kind, 9, &col.bytes).unwrap(), values);
            let compressed = encode_column_rle(&kind, 9, &values).unwrap();
            assert_eq!(decode_column(&kind, 9, &compressed.bytes).unwrap(), values);
            for bytes in [&col.bytes, &compressed.bytes] {
                for (offset, value) in values.iter().enumerate() {
                    assert_eq!(
                        decode_column_cell_at(
                            &kind,
                            9,
                            bytes,
                            values.len() as u32,
                            offset as u32,
                            65536
                        )
                        .unwrap(),
                        *value
                    );
                }
                assert!(
                    decode_column_cell_at(
                        &kind,
                        9,
                        bytes,
                        values.len() as u32,
                        values.len() as u32,
                        65536
                    )
                    .is_err()
                );
                assert!(
                    decode_column_cell_at(&kind, 9, bytes, values.len() as u32 + 1, 0, 65536)
                        .is_err()
                );
                assert!(decode_column_cell_at(&kind, 9, bytes, values.len() as u32, 0, 0).is_err());
                for i in 0..bytes.len() {
                    let mut damaged = bytes.clone();
                    damaged[i] ^= 1;
                    assert!(
                        decode_column_cell_at(&kind, 9, &damaged, values.len() as u32, 0, 65536)
                            .is_err(),
                        "byte {i}"
                    );
                }
            }
            assert!(decode_column_bounded(&kind, 9, &compressed.bytes, 0).is_err());
            let stored = encode_stats(&col.stats).unwrap();
            let stats = decode_stats(&stored, values.len() as u32).unwrap();
            assert!(stats.may_be_null());
            for i in 0..stored.len() {
                let mut damaged = stored.clone();
                damaged[i] ^= 1;
                assert!(decode_stats(&damaged, values.len() as u32).is_err());
            }
            for value in values.iter().filter(|v| !matches!(v, Cell::Null)) {
                let key = equality_key(&kind, value).unwrap();
                assert!(col.stats.may_contain(&key));
                assert!(
                    col.stats
                        .may_intersect(Some((&key, true)), Some((&key, true)))
                );
            }
            let min = col.stats.min.as_ref().unwrap();
            assert!(!col.stats.may_intersect(None, Some((min, false))));
        }
        let col = encode_column(&Kind::Int, 1, &[Cell::Null]).unwrap();
        assert!(!col.stats.may_be_non_null());
        assert!(!col.stats.may_intersect(None, None));
    }
    #[test]
    fn borrowed_column_reuses_keys_without_retaining_suffixes() {
        let values = [
            Cell::Text("ab\0long".into()),
            Cell::Text("a".into()),
            Cell::Null,
            Cell::Text("z".into()),
            Cell::Text("".into()),
        ];
        let refs = values.iter().collect::<Vec<_>>();
        for bloom in [false, true] {
            let col = encode_column_with_bloom(&Kind::Text, 1, &refs, bloom).unwrap();
            assert_eq!(decode_column(&Kind::Text, 1, &col.bytes).unwrap(), values);
            let key = |i: usize| sort_key_field(&Kind::Text, &values[i]).unwrap();
            assert_eq!(col.stats.min, Some(key(4)));
            assert_eq!(col.stats.max, Some(key(3)));
            for i in [0, 1, 3, 4] {
                assert!(col.stats.may_contain(&key(i)));
            }
        }
        for (kind, value) in [
            (Kind::Int8, Cell::Int(128)),
            (Kind::Json, Cell::Json("[".into())),
            (Kind::Vector(1), Cell::Vector(vec![f32::NAN])),
            (Kind::Text, Cell::Int(0)),
        ] {
            assert!(encode_column_with_bloom(&kind, 1, &[&Cell::Null, &value], false).is_err());
        }
    }

    #[test]
    fn range_and_bloom_never_prune_matching_values() {
        let kind = Kind::Int;
        let values: Vec<Cell> = (-128..=128)
            .filter(|v| v % 3 == 0)
            .map(Cell::Int)
            .chain(std::iter::once(Cell::Null))
            .collect();
        let column = encode_column(&kind, 1, &values).unwrap();
        let encoded = encode_stats(&column.stats).unwrap();
        let stats = decode_stats(&encoded, values.len() as u32).unwrap();
        for bound in -130..=130 {
            let key = sort_key_field(&kind, &Cell::Int(bound)).unwrap();
            for inclusive in [false, true] {
                for value in &values {
                    let Cell::Int(v) = value else { continue };
                    if *v > bound || (inclusive && *v == bound) {
                        assert!(stats.may_intersect(Some((&key, inclusive)), None));
                    }
                    if *v < bound || (inclusive && *v == bound) {
                        assert!(stats.may_intersect(None, Some((&key, inclusive))));
                    }
                    assert!(stats.may_contain(&equality_key(&kind, value).unwrap()));
                }
            }
        }
        assert!(stats.may_be_null());
        let all_null = encode_column(&kind, 1, &[Cell::Null, Cell::Null]).unwrap();
        let stored = encode_stats(&all_null.stats).unwrap();
        let loaded = decode_stats(&stored, 2).unwrap();
        assert!(loaded.may_be_null());
        assert!(!loaded.may_be_non_null());
        assert!(!loaded.may_intersect(None, None));
    }
    #[test]
    fn batch_entry_checks_budget_and_schema() {
        let values = [
            (Kind::Int, Cell::Int(1)),
            (Kind::Text, Cell::Text("one".into())),
            (
                Kind::Decimal(65, 2),
                Cell::Decimal("123456789012345678901234567890123456789.12".into()),
            ),
            (Kind::Binary, Cell::Binary(vec![0, 255])),
            (Kind::Json, Cell::Json(r#"{"a":1}"#.into())),
            (Kind::Vector(2), Cell::Vector(vec![1.0, 2.0])),
            (Kind::Vector64(2), Cell::Vector64(vec![3.0, 4.0])),
        ];
        let fields: Vec<_> = values
            .iter()
            .enumerate()
            .map(|(i, (kind, _))| {
                serde_json::json!({"name": format!("c{i}"), "kind": kind, "nullable": i != 0})
            })
            .collect();
        let schema: Schema =
            serde_json::from_value(serde_json::json!({"fields": fields, "primary":[]})).unwrap();
        let mut batch = DataBatch::new(&schema, None).unwrap();
        for (i, (_, value)) in values.iter().enumerate() {
            batch.push_projected_value(i, value).unwrap();
        }
        batch.finish_projected_row();
        let second_row = [
            Cell::Int(2),
            Cell::Null,
            Cell::Null,
            Cell::Null,
            Cell::Null,
            Cell::Null,
            Cell::Null,
        ];
        for (i, value) in second_row.iter().enumerate() {
            batch.push_projected_value(i, value).unwrap();
        }
        batch.finish_projected_row();
        let block = encode_block(&schema, 10, &batch, 4096).unwrap();
        assert_eq!(block.rows, 2);
        assert_eq!(block.columns.len(), values.len());
        for (i, (kind, value)) in values.into_iter().enumerate() {
            assert_eq!(
                decode_column(&kind, 10, &block.columns[i].bytes).unwrap(),
                vec![value, second_row[i].clone()]
            );
        }
        assert!(encode_block(&schema, 10, &batch, 1).is_err());
    }
    #[test]
    fn rocksdb_reopen_reads_column_and_stats() {
        let path = std::env::temp_dir().join(format!(
            "mors-column-format-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let key = column_key(1, 2, 3, 4);
        let values = [Cell::Int(-5), Cell::Null, Cell::Int(11)];
        let column = encode_column(&Kind::Int, 7, &values).unwrap();
        {
            let db = rocksdb::DB::open_default(&path).unwrap();
            db.put(&key, &column.bytes).unwrap();
            db.put(b"stats", encode_stats(&column.stats).unwrap())
                .unwrap();
        }
        {
            let db = rocksdb::DB::open_default(&path).unwrap();
            let bytes = db.get(&key).unwrap().unwrap();
            assert_eq!(decode_column(&Kind::Int, 7, &bytes).unwrap(), values);
            let stats = decode_stats(&db.get(b"stats").unwrap().unwrap(), 3).unwrap();
            for value in values.iter().filter(|v| !matches!(v, Cell::Null)) {
                assert!(stats.may_contain(&equality_key(&Kind::Int, value).unwrap()));
            }
        }
        std::fs::remove_dir_all(path).unwrap();
    }
    // Recompute CRC to exercise structural checks independently of checksum.
    fn fix_crc(b: &mut [u8]) {
        let mut h = crc32fast::Hasher::new();
        h.update(&b[..28]);
        h.update(&b[32..]);
        b[28..32].copy_from_slice(&h.finalize().to_le_bytes());
    }

    #[test]
    fn vector_column_offsets_preserve_null_empty_and_actual_dimensions() {
        for (kind, values) in [
            (
                Kind::Vector(2),
                vec![
                    Cell::Vector(vec![0., 1.]),
                    Cell::Vector(vec![]),
                    Cell::Null,
                    Cell::Vector(vec![0.]),
                    Cell::Vector(vec![0.; 256]),
                ],
            ),
            (
                Kind::Vector64(2),
                vec![
                    Cell::Vector64(vec![0., 1.]),
                    Cell::Vector64(vec![]),
                    Cell::Null,
                    Cell::Vector64(vec![0.]),
                    Cell::Vector64(vec![0.; 256]),
                ],
            ),
        ] {
            let fixed = encode_column(&kind, 3, &[values[0].clone(), Cell::Null]).unwrap();
            assert_eq!(fixed.bytes[8], 0);
            for col in [
                encode_column(&kind, 3, &values).unwrap(),
                encode_column_rle(&kind, 3, &values).unwrap(),
                encode_column_compressed(&kind, 3, &values, true).unwrap(),
            ] {
                assert_eq!(col.bytes[8], 1);
                assert_eq!(col.stats.null_count, 1);
                assert_eq!(
                    col.stats.min,
                    Some(sort_key_field(&kind, &values[1]).unwrap())
                );
                assert_eq!(
                    col.stats.max,
                    Some(sort_key_field(&kind, &values[0]).unwrap())
                );
                assert_eq!(decode_column(&kind, 3, &col.bytes).unwrap(), values);
                for (i, value) in values.iter().enumerate() {
                    assert_eq!(
                        decode_column_cell_at(&kind, 3, &col.bytes, 5, i as u32, 65536).unwrap(),
                        *value
                    );
                    if *value != Cell::Null {
                        assert!(
                            col.stats
                                .may_contain(&sort_key_field(&kind, value).unwrap())
                        );
                    }
                }
                assert!(decode_column_bounded(&kind, 3, &col.bytes, 1).is_err());
                assert!(decode_column_cell_at(&kind, 3, &col.bytes, 5, 4, 1).is_err());
            }
            let mut bytes = encode_column(&kind, 3, &values).unwrap().bytes;
            // Keep offsets increasing and CRC valid, but split a float.
            bytes[37..41].copy_from_slice(&1u32.to_le_bytes());
            fix_crc(&mut bytes);
            assert!(decode_column(&kind, 3, &bytes).is_err());
            assert!(decode_column_cell_at(&kind, 3, &bytes, 5, 4, 65536).is_err());
            assert!(
                sort_key(
                    &[kind.clone(), Kind::Int],
                    &[values[1].clone(), Cell::Int(1)]
                )
                .is_err()
            );
        }
        let k = Kind::Vector(1);
        assert!(encode_column(&k, 3, &[Cell::Vector(vec![0.; MAX_DIMENSION + 1])]).is_err());
        let mut bytes = encode_column(
            &k,
            3,
            &[
                Cell::Vector(vec![0.; MAX_DIMENSION]),
                Cell::Vector(vec![0.]),
            ],
        )
        .unwrap()
        .bytes;
        bytes[37..41].copy_from_slice(&(((MAX_DIMENSION + 1) * 4) as u32).to_le_bytes());
        fix_crc(&mut bytes);
        assert!(decode_column(&k, 3, &bytes).is_err());
        assert!(decode_column_cell_at(&k, 3, &bytes, 2, 1, 65536).is_err());
    }

    #[test]
    fn reject_corruption_and_unknown_headers() {
        let col = encode_column(&Kind::Text, 3, &[Cell::Text("abc".into()), Cell::Null]).unwrap();
        for i in 0..col.bytes.len() {
            let mut bad = col.bytes.clone();
            bad[i] ^= 1;
            assert!(decode_column(&Kind::Text, 3, &bad).is_err(), "byte {i}");
        }
        for n in 0..col.bytes.len() {
            assert!(decode_column(&Kind::Text, 3, &col.bytes[..n]).is_err());
        }
        assert!(decode_column(&Kind::Text, 4, &col.bytes).is_err());
        assert!(decode_column(&Kind::Int, 3, &col.bytes).is_err());
        let mut invalid_offsets = col.bytes.clone();
        invalid_offsets[33..37].copy_from_slice(&1u32.to_le_bytes());
        fix_crc(&mut invalid_offsets);
        assert!(decode_column(&Kind::Text, 3, &invalid_offsets).is_err());
        assert!(decode_column_cell_at(&Kind::Text, 3, &invalid_offsets, 2, 0, 65536).is_err());
        let mut invalid_rle = encode_column_rle(&Kind::Text, 3, &[Cell::Text("abc".into())])
            .unwrap()
            .bytes;
        invalid_rle[32] = 0;
        fix_crc(&mut invalid_rle);
        assert!(decode_column(&Kind::Text, 3, &invalid_rle).is_err());
        assert!(decode_column_cell_at(&Kind::Text, 3, &invalid_rle, 1, 0, 65536).is_err());
    }
}
