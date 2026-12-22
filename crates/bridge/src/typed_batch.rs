//! C-09.1a typed column batch codec contract. This module is test-only until a later
//! feature negotiation explicitly selects it, so the JSON bridge remains unchanged.
use std::fmt;

pub const MAGIC: &[u8; 8] = b"MORSBCH1";
pub const VERSION: u16 = 1;
pub const HEADER_LEN: usize = 49;
pub const MAX_FRAME: usize = 8 * 1024 * 1024;
pub const MAX_FIELD: usize = 4 * 1024 * 1024;
pub const MAX_COLUMNS: u32 = 4096;
pub const MAX_ROWS: u32 = 1_048_576;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FrameType {
    Schema = 1,
    Batch = 2,
    Status = 3,
    Error = 4,
    End = 5,
    CancelAck = 6,
}
#[derive(Debug, PartialEq, Eq)]
pub enum DecodeError {
    Truncated,
    Magic,
    Version,
    FrameType,
    Flags,
    Length,
    Limit,
    Utf8,
    Offset,
    UnknownKind,
    Sequence,
}
impl fmt::Display for DecodeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{self:?}")
    }
}

fn u16le(b: &[u8], p: usize) -> Result<u16, DecodeError> {
    b.get(p..p + 2)
        .ok_or(DecodeError::Truncated)
        .map(|x| u16::from_le_bytes(x.try_into().unwrap()))
}
fn u32le(b: &[u8], p: usize) -> Result<u32, DecodeError> {
    b.get(p..p + 4)
        .ok_or(DecodeError::Truncated)
        .map(|x| u32::from_le_bytes(x.try_into().unwrap()))
}
fn u64le(b: &[u8], p: usize) -> Result<u64, DecodeError> {
    b.get(p..p + 8)
        .ok_or(DecodeError::Truncated)
        .map(|x| u64::from_le_bytes(x.try_into().unwrap()))
}
fn take<'a>(b: &'a [u8], p: &mut usize, n: usize) -> Result<&'a [u8], DecodeError> {
    let end = p.checked_add(n).ok_or(DecodeError::Length)?;
    let x = b.get(*p..end).ok_or(DecodeError::Truncated)?;
    *p = end;
    Ok(x)
}

pub fn decode_frame(
    b: &[u8],
    expected_sequence: u64,
    expected_statement: u64,
    expected_cursor: u64,
) -> Result<FrameType, DecodeError> {
    if b.len() < HEADER_LEN {
        return Err(DecodeError::Truncated);
    }
    if &b[..8] != MAGIC {
        return Err(DecodeError::Magic);
    }
    if u16le(b, 8)? != VERSION {
        return Err(DecodeError::Version);
    }
    let ty = match b[10] {
        1 => FrameType::Schema,
        2 => FrameType::Batch,
        3 => FrameType::Status,
        4 => FrameType::Error,
        5 => FrameType::End,
        6 => FrameType::CancelAck,
        _ => return Err(DecodeError::FrameType),
    };
    let flags = u32le(b, 11)?;
    if flags & !0x1f != 0 {
        return Err(DecodeError::Flags);
    }
    let hl = u16le(b, 15)? as usize;
    let fl = u64le(b, 17)? as usize;
    if !(HEADER_LEN..=256).contains(&hl) || fl != b.len() || fl > MAX_FRAME {
        return Err(DecodeError::Length);
    }
    if u64le(b, 25)? != expected_statement
        || u64le(b, 33)? != expected_cursor
        || u64le(b, 41)? != expected_sequence
    {
        return Err(DecodeError::Sequence);
    }
    let payload = &b[hl..];
    if payload.len() > MAX_FIELD {
        return Err(DecodeError::Limit);
    }
    if ty == FrameType::Batch {
        let mut p = 0;
        let rows = u32le(payload, p)?;
        p += 4;
        let cols = u32le(payload, p)?;
        p += 4;
        if rows > MAX_ROWS || cols > MAX_COLUMNS {
            return Err(DecodeError::Limit);
        };
        for _ in 0..cols {
            let bitmap_len = (rows as usize).checked_add(7).ok_or(DecodeError::Length)? / 8;
            let bitmap = take(payload, &mut p, bitmap_len)?;
            let kind = *take(payload, &mut p, 1)?.first().unwrap();
            if kind > 11 {
                return Err(DecodeError::UnknownKind);
            }
            let nonnull = (0..rows as usize)
                .filter(|i| bitmap[i / 8] & (1 << (i % 8)) == 0)
                .count();
            match kind {
                8 | 9 => {
                    let n = rows.checked_add(1).ok_or(DecodeError::Length)? as usize;
                    let mut prev = 0u32;
                    for _ in 0..n {
                        let o = u32le(payload, p)?;
                        p += 4;
                        if o < prev {
                            return Err(DecodeError::Offset);
                        };
                        prev = o;
                    }
                    let end = prev as usize;
                    if end > payload.len().saturating_sub(p) {
                        return Err(DecodeError::Offset);
                    };
                    p += end;
                }
                10 | 11 => {
                    let dim = u32le(payload, p)? as usize;
                    p += 4;
                    if dim == 0 || dim > 4096 {
                        return Err(DecodeError::Limit);
                    };
                    let bytes = nonnull
                        .checked_mul(dim)
                        .and_then(|n| n.checked_mul(if kind == 10 { 4 } else { 8 }))
                        .ok_or(DecodeError::Length)?;
                    take(payload, &mut p, bytes)?;
                }
                _ => {
                    let width = match kind {
                        0 | 1 | 3 | 4 | 5 | 6 | 7 => 8,
                        2 => 4,
                        _ => return Err(DecodeError::UnknownKind),
                    };
                    let bytes = nonnull.checked_mul(width).ok_or(DecodeError::Length)?;
                    take(payload, &mut p, bytes)?;
                }
            }
        }
        if p != payload.len() {
            return Err(DecodeError::Length);
        }
    }
    if matches!(ty, FrameType::End | FrameType::CancelAck) && !payload.is_empty() {
        return Err(DecodeError::Length);
    }
    if ty == FrameType::Status && payload.len() != 26 {
        return Err(DecodeError::Length);
    }
    if ty == FrameType::Error {
        let mut p = 0;
        take(payload, &mut p, 2)?;
        let state = take(payload, &mut p, 5)?;
        if state.iter().any(|x| !x.is_ascii()) {
            return Err(DecodeError::Utf8);
        }
        let n = u16le(payload, p)? as usize;
        p += 2;
        let msg = take(payload, &mut p, n)?;
        std::str::from_utf8(msg).map_err(|_| DecodeError::Utf8)?;
        if p != payload.len() {
            return Err(DecodeError::Length);
        }
    }
    Ok(ty)
}

#[cfg(test)]
mod tests {
    use super::*;
    fn frame(ty: u8, payload: &[u8], seq: u64) -> Vec<u8> {
        let mut b = Vec::new();
        b.extend_from_slice(MAGIC);
        b.extend_from_slice(&VERSION.to_le_bytes());
        b.push(ty);
        b.extend_from_slice(&0u32.to_le_bytes());
        b.extend_from_slice(&(HEADER_LEN as u16).to_le_bytes());
        b.extend_from_slice(&((HEADER_LEN + payload.len()) as u64).to_le_bytes());
        b.extend_from_slice(&7u64.to_le_bytes());
        b.extend_from_slice(&9u64.to_le_bytes());
        b.extend_from_slice(&seq.to_le_bytes());
        b.extend_from_slice(payload);
        b
    }
    #[test]
    fn legal_minimal_and_batch_null() {
        let b = frame(2, &[1, 0, 0, 0, 1, 0, 0, 0, 1, 0], 0);
        assert_eq!(decode_frame(&b, 0, 7, 9), Ok(FrameType::Batch));
    }
    #[test]
    fn rejects_boundaries() {
        let mut b = frame(5, &[], 0);
        assert_eq!(decode_frame(&b[..10], 0, 7, 9), Err(DecodeError::Truncated));
        b[0] = 0;
        assert_eq!(decode_frame(&b, 0, 7, 9), Err(DecodeError::Magic));
        b[0] = MAGIC[0];
        b[8] = 2;
        assert_eq!(decode_frame(&b, 0, 7, 9), Err(DecodeError::Version));
        b[8] = 1;
        b[10] = 99;
        assert_eq!(decode_frame(&b, 0, 7, 9), Err(DecodeError::FrameType));
    }
    #[test]
    fn reads_shared_fixtures() {
        for name in ["end", "batch-int", "batch-mixed", "status", "error"] {
            let path = format!("../../testdata/c09-1a-typed-batch/{name}.bin");
            let bytes = std::fs::read(path).unwrap();
            assert!(decode_frame(&bytes, 0, 7, 9).is_ok(), "{name}");
        }
        for name in [
            "bad-magic",
            "bad-version",
            "bad-type",
            "bad-flags",
            "bad-length",
            "bad-sequence",
            "truncated",
            "bad-utf8",
            "trailing",
        ] {
            let path = format!("../../testdata/c09-1a-typed-batch/{name}.bin");
            let bytes = std::fs::read(path).unwrap();
            assert!(decode_frame(&bytes, 0, 7, 9).is_err(), "accepted {name}");
        }
    }

    #[test]
    fn rejects_sequence_length_and_error() {
        let mut b = frame(5, &[], 1);
        assert_eq!(decode_frame(&b, 0, 7, 9), Err(DecodeError::Sequence));
        b = frame(4, &[1, 0, b'H', b'Y', b'0', b'0', b'0', 3, 0, b'x'], 0);
        assert_eq!(decode_frame(&b, 0, 7, 9), Err(DecodeError::Truncated));
    }
}
