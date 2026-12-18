//! Row encoding shared by the bounded write-side sorter.
use crate::types::*;

fn cell_len(value: &Cell) -> usize {
    let payload = match value {
        Cell::Null => 0,
        Cell::Int(_) | Cell::UInt(_) | Cell::Float(_) | Cell::Time(_) => 8,
        Cell::Decimal(value)
        | Cell::Date(value)
        | Cell::DateTime(value)
        | Cell::Timestamp(value)
        | Cell::Json(value)
        | Cell::Text(value) => value.len().saturating_add(4),
        Cell::Binary(value) => value.len().saturating_add(4),
        Cell::Vector(value) => value.len().saturating_mul(4).saturating_add(4),
        Cell::Vector64(value) => value.len().saturating_mul(8).saturating_add(4),
    };
    payload.saturating_add(1)
}

fn row_len(row: &Row) -> usize {
    row.iter().map(cell_len).fold(4usize, usize::saturating_add)
}

pub(crate) fn pair_len(keys: &Row, row: &Row) -> usize {
    row_len(keys).saturating_add(row_len(row)).saturating_add(8)
}

fn encode_length(output: &mut Vec<u8>, length: usize) {
    output.extend_from_slice(&(length as u32).to_be_bytes());
}

fn encode_row(output: &mut Vec<u8>, row: &Row) {
    encode_length(output, row.len());
    for value in row {
        match value {
            Cell::Null => output.push(0),
            Cell::Int(value) => {
                output.push(1);
                output.extend_from_slice(&value.to_be_bytes());
            }
            Cell::UInt(value) => {
                output.push(2);
                output.extend_from_slice(&value.to_be_bytes());
            }
            Cell::Float(value) => {
                output.push(3);
                output.extend_from_slice(&value.to_bits().to_be_bytes());
            }
            Cell::Time(value) => {
                output.push(8);
                output.extend_from_slice(&value.to_be_bytes());
            }
            Cell::Decimal(value) => encode_string(output, 4, value),
            Cell::Date(value) => encode_string(output, 5, value),
            Cell::DateTime(value) => encode_string(output, 6, value),
            Cell::Timestamp(value) => encode_string(output, 7, value),
            Cell::Json(value) => encode_string(output, 9, value),
            Cell::Text(value) => encode_string(output, 10, value),
            Cell::Binary(value) => {
                output.push(11);
                encode_length(output, value.len());
                output.extend_from_slice(value);
            }
            Cell::Vector(value) => {
                output.push(12);
                encode_length(output, value.len());
                for value in value {
                    output.extend_from_slice(&value.to_bits().to_be_bytes());
                }
            }
            Cell::Vector64(value) => {
                output.push(13);
                encode_length(output, value.len());
                for value in value {
                    output.extend_from_slice(&value.to_bits().to_be_bytes());
                }
            }
        }
    }
}

fn encode_string(output: &mut Vec<u8>, tag: u8, value: &str) {
    output.push(tag);
    encode_length(output, value.len());
    output.extend_from_slice(value.as_bytes());
}

fn encode_rows(values: &Row, row: &Row, sequence: u64) -> Vec<u8> {
    let mut output = Vec::with_capacity(pair_len(values, row));
    encode_row(&mut output, values);
    encode_row(&mut output, row);
    output.extend_from_slice(&sequence.to_be_bytes());
    output
}

pub(crate) fn encode_pair(keys: &Row, row: &Row, sequence: u64) -> Vec<u8> {
    encode_rows(keys, row, sequence)
}

pub(crate) fn decode_pair(bytes: &[u8]) -> Result<(Row, Row, u64)> {
    let mut decoder = Decoder { bytes, offset: 0 };
    let keys = decoder.row()?;
    let row = decoder.row()?;
    let sequence = decoder.u64()?;
    if decoder.offset != bytes.len() {
        return Err(bad("invalid external aggregate record trailer"));
    }
    Ok((keys, row, sequence))
}

struct Decoder<'a> {
    bytes: &'a [u8],
    offset: usize,
}

impl Decoder<'_> {
    fn take(&mut self, length: usize) -> Result<&[u8]> {
        let end = self
            .offset
            .checked_add(length)
            .filter(|end| *end <= self.bytes.len())
            .ok_or_else(|| bad("truncated external aggregate record"))?;
        let value = &self.bytes[self.offset..end];
        self.offset = end;
        Ok(value)
    }

    fn byte(&mut self) -> Result<u8> {
        Ok(self.take(1)?[0])
    }

    fn length(&mut self) -> Result<usize> {
        Ok(u32::from_be_bytes(self.take(4)?.try_into().unwrap()) as usize)
    }

    fn u64(&mut self) -> Result<u64> {
        Ok(u64::from_be_bytes(self.take(8)?.try_into().unwrap()))
    }

    fn row(&mut self) -> Result<Row> {
        let length = self.length()?;
        if length > self.bytes.len().saturating_sub(self.offset) {
            return Err(bad("invalid external aggregate row width"));
        }
        let mut row = Vec::with_capacity(length);
        for _ in 0..length {
            let value = match self.byte()? {
                0 => Cell::Null,
                1 => Cell::Int(self.u64()? as i64),
                2 => Cell::UInt(self.u64()?),
                3 => Cell::Float(f64::from_bits(self.u64()?)),
                8 => Cell::Time(self.u64()? as i64),
                tag @ (4 | 5 | 6 | 7 | 9 | 10) => {
                    let length = self.length()?;
                    let value = std::str::from_utf8(self.take(length)?)
                        .map_err(|_| bad("invalid external aggregate string"))?
                        .to_string();
                    match tag {
                        4 => Cell::Decimal(value),
                        5 => Cell::Date(value),
                        6 => Cell::DateTime(value),
                        7 => Cell::Timestamp(value),
                        9 => Cell::Json(value),
                        10 => Cell::Text(value),
                        _ => unreachable!(),
                    }
                }
                11 => {
                    let length = self.length()?;
                    Cell::Binary(self.take(length)?.to_vec())
                }
                tag @ (12 | 13) => {
                    let length = self.length()?;
                    let width = if tag == 12 { 4 } else { 8 };
                    if length > self.bytes.len().saturating_sub(self.offset) / width {
                        return Err(bad("invalid external aggregate vector width"));
                    }
                    if tag == 12 {
                        let mut values = Vec::with_capacity(length);
                        for _ in 0..length {
                            values.push(f32::from_bits(u32::from_be_bytes(
                                self.take(4)?.try_into().unwrap(),
                            )));
                        }
                        Cell::Vector(values)
                    } else {
                        let mut values = Vec::with_capacity(length);
                        for _ in 0..length {
                            values.push(f64::from_bits(self.u64()?));
                        }
                        Cell::Vector64(values)
                    }
                }
                _ => return Err(bad("invalid external aggregate cell tag")),
            };
            row.push(value);
        }
        Ok(row)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn binary_records_round_trip_every_cell_type() {
        let values = vec![
            Cell::Null,
            Cell::Int(i64::MIN),
            Cell::UInt(u64::MAX),
            Cell::Float(-0.0),
            Cell::Decimal("1234567890.0123".into()),
            Cell::Date("1998-01-02".into()),
            Cell::DateTime("1998-01-02 03:04:05.123456".into()),
            Cell::Timestamp("1998-01-02 03:04:05.123456".into()),
            Cell::Time(-123_456_789),
            Cell::Json("{\"a\":1}".into()),
            Cell::Text("你A.b".into()),
            Cell::Binary(vec![0, 255]),
            Cell::Vector(vec![1.25, -2.5]),
            Cell::Vector64(vec![1.25, -2.5]),
        ];
        let row = vec![Cell::Int(7)];
        let encoded = encode_pair(&values, &row, 42);
        assert_eq!(decode_pair(&encoded).unwrap(), (values, row, 42));
        assert!(decode_pair(&encoded[..encoded.len() - 1]).is_err());
        let mut trailing = encoded;
        trailing.push(0);
        assert!(decode_pair(&trailing).is_err());
    }
}
