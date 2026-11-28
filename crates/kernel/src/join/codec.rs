use super::*;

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
            .ok_or_else(|| bad("truncated external join record"))?;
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
        if length > self.bytes.len().saturating_sub(self.offset)
            || length > MAX_RESULT / std::mem::size_of::<Cell>()
        {
            return Err(bad("invalid external join row width"));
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
                        .map_err(|_| bad("invalid external join string"))?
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
                        return Err(bad("invalid external join vector width"));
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
                _ => return Err(bad("invalid external join cell tag")),
            };
            row.push(value);
        }
        Ok(row)
    }
}

pub(super) fn encode(row: &Row) -> Result<Vec<u8>> {
    let length = row_len(row);
    if length > MAX_RESULT || row.len() > MAX_RESULT / std::mem::size_of::<Cell>() {
        return Err(Error::resource("external join row exceeds 4 MiB"));
    }
    let mut output = Vec::with_capacity(length);
    encode_row(&mut output, row);
    Ok(output)
}

pub(super) fn decode(bytes: &[u8]) -> Result<Row> {
    let mut decoder = Decoder { bytes, offset: 0 };
    let row = decoder.row()?;
    if decoder.offset != bytes.len() {
        return Err(bad("invalid external join record trailer"));
    }
    Ok(row)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn malformed_lengths_tags_utf8_and_trailing_bytes_are_rejected() {
        let bad_records: &[&[u8]] = &[
            &[],
            &[0xff, 0xff, 0xff, 0xff],
            &[0, 0, 0, 1, 255],
            &[0, 0, 0, 1, 10, 0, 0, 0, 1, 255],
            &[0, 0, 0, 1, 12, 0xff, 0xff, 0xff, 0xff],
            &[0, 0, 0, 0, 0],
        ];
        for bytes in bad_records {
            assert!(decode(bytes).is_err(), "accepted {bytes:?}");
        }
    }
}
