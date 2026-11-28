//! Packed fixed-width vectors. The row count and logical type belong to the
//! block header. Other representations retain their original JSON decoder.
use super::{
    DateColumn, DecimalColumn, DecimalValue, FixedDecimal, Result, Vector, VectorData, storage,
};

const MAGIC: u8 = 0xd2;
const INT: u8 = 1;
const UINT: u8 = 2;
const TIME: u8 = 3;
const DEC64: u8 = 4;
const DEC128: u8 = 5;
const DATE: u8 = 6;

// Preserve the exact stored text. Unusual strings stay in the JSON layout.
fn date_fields(value: &str) -> Option<[u8; 4]> {
    let bytes = value.as_bytes();
    if bytes.len() != 10 || bytes[4] != b'-' || bytes[7] != b'-' {
        return None;
    }
    let mut fields = [0; 4];
    for (field, index) in fields.iter_mut().zip([0, 2, 5, 8]) {
        let (a, b) = (bytes[index], bytes[index + 1]);
        if !a.is_ascii_digit() || !b.is_ascii_digit() {
            return None;
        }
        *field = (a - b'0') * 10 + (b - b'0');
    }
    Some(fields)
}

fn pack<T>(
    v: &VectorData<T>,
    tag: u8,
    scale: u8,
    width: usize,
    mut write: impl FnMut(&mut Vec<u8>, &T),
) -> Vec<u8> {
    let masked = v.validity.is_some();
    let mut out = Vec::with_capacity(
        4 + v.values.len() * width
            + if masked {
                v.values.len().div_ceil(8)
            } else {
                0
            },
    );
    out.extend([MAGIC, tag, scale, u8::from(masked)]);
    if masked {
        for base in (0..v.values.len()).step_by(8) {
            let mut byte = 0;
            for i in 0..(v.values.len() - base).min(8) {
                byte |= u8::from(v.is_valid(base + i)) << i;
            }
            out.push(byte);
        }
    }
    for value in &v.values {
        write(&mut out, value);
    }
    out
}

pub(super) fn encode(vector: &Vector) -> Option<Vec<u8>> {
    match vector {
        Vector::Int(v) => Some(pack(v, INT, 0, 8, |out, v| out.extend(v.to_le_bytes()))),
        Vector::UInt(v) => Some(pack(v, UINT, 0, 8, |out, v| out.extend(v.to_le_bytes()))),
        Vector::Time(v) => Some(pack(v, TIME, 0, 8, |out, v| out.extend(v.to_le_bytes()))),
        Vector::Date(v) => {
            let legacy = v.legacy();
            let v = &legacy;
            if v.values
                .iter()
                .enumerate()
                .any(|(row, value)| v.is_valid(row) && date_fields(value).is_none())
            {
                return None;
            }
            Some(pack(v, DATE, 0, 4, |out, value| {
                out.extend(date_fields(value).unwrap_or_default());
            }))
        }
        Vector::Decimal(v) => {
            let legacy = v.legacy();
            let v = &legacy;
            let mut scale = None;
            let mut narrow = true;
            for (row, value) in v.values.iter().enumerate() {
                if !v.is_valid(row) {
                    continue;
                }
                let DecimalValue::Fixed(fixed) = value else {
                    return None;
                };
                let digits = u8::try_from(fixed.scale).ok()?;
                if scale.get_or_insert(digits) != &digits {
                    return None;
                }
                narrow &= i64::try_from(fixed.coefficient).is_ok();
            }
            let (tag, width) = if narrow { (DEC64, 8) } else { (DEC128, 16) };
            Some(pack(
                v,
                tag,
                scale.unwrap_or_default(),
                width,
                |out, value| {
                    // Missing slots in Decimal vectors use the fixed zero default.
                    let DecimalValue::Fixed(value) = value else {
                        unreachable!()
                    };
                    if narrow {
                        out.extend((value.coefficient as i64).to_le_bytes())
                    } else {
                        out.extend(value.coefficient.to_le_bytes())
                    }
                },
            ))
        }
        _ => None,
    }
}

fn values<const N: usize, T>(
    data: &[u8],
    validity: Vec<bool>,
    decode: impl Fn([u8; N]) -> T,
) -> VectorData<T> {
    let values = data
        .chunks_exact(N)
        .map(|chunk| decode(chunk.try_into().expect("fixed-width chunk")))
        .collect();
    let mut vector = VectorData {
        values,
        validity: None,
        legacy_validity: Default::default(),
    };
    vector.set_validity(&validity);
    vector
}

pub(super) fn decode(template: &Vector, input: &[u8], rows: usize) -> Result<Option<Vector>> {
    if input.first() != Some(&MAGIC) {
        return Ok(None);
    }
    let invalid = || storage("invalid packed column");
    let &[_, tag, scale, masked] = input.get(..4).ok_or_else(invalid)? else {
        unreachable!()
    };
    let width = match (template, tag) {
        (Vector::Int(_), INT) | (Vector::UInt(_), UINT) | (Vector::Time(_), TIME) if scale == 0 => {
            8
        }
        (Vector::Decimal(_), DEC64) => 8,
        (Vector::Decimal(_), DEC128) => 16,
        (Vector::Date(_), DATE) if scale == 0 => 4,
        _ => return Err(invalid()),
    };
    let mask_len = match masked {
        0 => 0,
        1 => rows.div_ceil(8),
        _ => return Err(invalid()),
    };
    if input.len() != 4 + mask_len + rows * width {
        return Err(invalid());
    }
    let (mask, data) = input[4..].split_at(mask_len);
    let validity = if mask.is_empty() {
        vec![true; rows]
    } else {
        (0..rows)
            .map(|i| mask[i / 8] & (1 << (i % 8)) != 0)
            .collect()
    };
    let fixed = |coefficient| {
        DecimalValue::Fixed(FixedDecimal {
            coefficient,
            scale: usize::from(scale),
        })
    };
    Ok(Some(match tag {
        INT => Vector::Int(values(data, validity, i64::from_le_bytes)),
        UINT => Vector::UInt(values(data, validity, u64::from_le_bytes)),
        TIME => Vector::Time(values(data, validity, i64::from_le_bytes)),
        DEC64 => Vector::Decimal(DecimalColumn::Legacy(values(data, validity, |b| {
            fixed(i128::from(i64::from_le_bytes(b)))
        }))),
        DEC128 => Vector::Decimal(DecimalColumn::Legacy(values(data, validity, |b| {
            fixed(i128::from_le_bytes(b))
        }))),
        DATE => {
            let mut dates = Vec::with_capacity(rows);
            for (fields, valid) in data.chunks_exact(4).zip(&validity) {
                if !valid {
                    dates.push(String::new());
                    continue;
                }
                if fields.iter().any(|field| *field > 99) {
                    return Err(invalid());
                }
                let mut date = String::with_capacity(10);
                for (index, field) in fields.iter().enumerate() {
                    if index == 2 || index == 3 {
                        date.push('-');
                    }
                    date.push(char::from(b'0' + field / 10));
                    date.push(char::from(b'0' + field % 10));
                }
                dates.push(date);
            }
            let mut vector = VectorData {
                values: dates,
                validity: None,
                legacy_validity: Default::default(),
            };
            vector.set_validity(&validity);
            Vector::Date(DateColumn::Legacy(vector))
        }
        _ => unreachable!(),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn integer_bitmap_matches_legacy_bytes_across_word_boundaries() {
        for mode in 0..3 {
            let mut data = VectorData::<i64>::new(130);
            for row in 0..130 {
                let valid = match mode {
                    0 => true,
                    1 => ![0, 63, 64, 129].contains(&row),
                    _ => false,
                };
                data.push(valid.then_some(row as i64));
            }
            let column = Vector::Int(data);
            let encoded = encode(&column).unwrap();
            assert_eq!(&encoded[..4], &[MAGIC, INT, 0, u8::from(mode != 0)]);
            if mode == 1 {
                assert_eq!(encoded[4], 0xfe);
                assert_eq!(encoded[11], 0x7f);
                assert_eq!(encoded[12], 0xfe);
                assert_eq!(encoded[20], 0x01);
            }
            let Vector::Int(decoded) = decode(&column, &encoded, 130).unwrap().unwrap() else {
                panic!()
            };
            for row in 0..130 {
                let valid = match mode {
                    0 => true,
                    1 => ![0, 63, 64, 129].contains(&row),
                    _ => false,
                };
                assert_eq!(
                    decoded.get(row).unwrap().copied(),
                    valid.then_some(row as i64)
                );
            }
            assert_eq!(decoded.validity.is_none(), mode == 0);
        }
    }

    #[test]
    fn date_blocks_preserve_text_nulls_and_reject_invalid_encoding() {
        let mut input = VectorData::new(5);
        input.push(None);
        for value in ["0001-01-01", "2024-02-29", "9999-12-31", "0000-00-00"] {
            input.push(Some(value.to_owned()));
        }
        let column = Vector::Date(DateColumn::Legacy(input));
        let encoded = encode(&column).unwrap();
        assert_eq!(encoded.len(), 4 + 1 + 4 * 5);
        let Vector::Date(DateColumn::Legacy(out)) = decode(&column, &encoded, 5).unwrap().unwrap()
        else {
            panic!()
        };
        assert!(out.get(0).unwrap().is_none());
        for (index, expected) in ["0001-01-01", "2024-02-29", "9999-12-31", "0000-00-00"]
            .into_iter()
            .enumerate()
        {
            assert_eq!(out.get(index + 1).unwrap().unwrap(), expected);
        }
        assert!(decode(&column, &encoded[..encoded.len() - 1], 5).is_err());
        let mut corrupt = encoded;
        corrupt[9] = 100;
        assert!(decode(&column, &corrupt, 5).is_err());

        let mut unusual = VectorData::new(1);
        unusual.push(Some("2024-2-29".to_owned()));
        assert!(encode(&Vector::Date(DateColumn::Legacy(unusual))).is_none());
    }

    #[test]
    fn decimal_blocks_preserve_nulls_scale_and_full_signed_range() {
        for coefficient in [-123_i128, i128::MAX, i128::MIN] {
            let mut input = VectorData::new(3);
            input.push(None);
            input.push(Some(DecimalValue::Fixed(FixedDecimal {
                coefficient,
                scale: 3,
            })));
            let column = Vector::Decimal(DecimalColumn::Legacy(input));
            let bytes = encode(&column).unwrap();
            let Vector::Decimal(DecimalColumn::Legacy(out)) =
                decode(&column, &bytes, 2).unwrap().unwrap()
            else {
                panic!()
            };
            assert!(out.get(0).unwrap().is_none());
            let Some(DecimalValue::Fixed(value)) = out.get(1).unwrap() else {
                panic!()
            };
            assert_eq!((value.coefficient, value.scale), (coefficient, 3));
            assert!(decode(&column, &bytes[..bytes.len() - 1], 2).is_err());
        }
        let mut input = VectorData::new(2);
        for scale in [1, 2] {
            input.push(Some(DecimalValue::Fixed(FixedDecimal {
                coefficient: 1,
                scale,
            })));
        }
        assert!(encode(&Vector::Decimal(DecimalColumn::Legacy(input))).is_none());
    }
}
