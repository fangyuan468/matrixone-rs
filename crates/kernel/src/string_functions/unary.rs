//! Text kernels consume borrowed values. SQL overload selection, literal
//! conversion and time-zone formatting stay at the expression boundary.
use super::{byte_cell, digest, hex_bytes, map_case, ord, quote, soundex, unhex, unicode_text};
use crate::{
    batch::BatchValue,
    types::{Cell, Error, MAX_RESULT, Result, bad, check_cancel},
};
use std::sync::atomic::AtomicBool;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TextUnary {
    Lower,
    Upper,
    OctetLength,
    CharLength,
    Ltrim,
    Rtrim,
    Trim,
    Reverse,
    Empty,
    Ascii,
    Ord,
    Hex,
    Unhex,
    Quote,
    Soundex,
    Crc32,
    Md5,
    Sha1,
}

pub(crate) enum TextOutput<'a> {
    Slice(&'a str),
    Value(Cell),
}

impl TextOutput<'_> {
    pub(crate) fn into_cell(self) -> Cell {
        match self {
            Self::Slice(s) => Cell::Text(s.to_owned()),
            Self::Value(v) => v,
        }
    }
}

impl TextUnary {
    pub(crate) fn bind(name: &str) -> Option<Self> {
        Some(match name {
            "lower" | "lcase" | "to_lower" => Self::Lower,
            "upper" | "ucase" | "to_upper" => Self::Upper,
            "length" | "octet_length" => Self::OctetLength,
            "char_length" | "lengthutf8" => Self::CharLength,
            "ltrim" => Self::Ltrim,
            "rtrim" => Self::Rtrim,
            "trim" => Self::Trim,
            "reverse" => Self::Reverse,
            "empty" => Self::Empty,
            "ascii" => Self::Ascii,
            "ord" => Self::Ord,
            "hex" => Self::Hex,
            "unhex" => Self::Unhex,
            "quote" => Self::Quote,
            "soundex" => Self::Soundex,
            "md5" => Self::Md5,
            "sha" | "sha1" => Self::Sha1,
            "crc32" => Self::Crc32,
            _ => return None,
        })
    }

    pub(crate) fn infallible(self) -> bool {
        matches!(
            self,
            Self::OctetLength
                | Self::CharLength
                | Self::Ascii
                | Self::Empty
                | Self::Ord
                | Self::Ltrim
                | Self::Rtrim
        )
    }

    pub(crate) fn eval_cell(self, value: &Cell, cancel: &AtomicBool) -> Result<Cell> {
        self.eval(BatchValue::from_cell(value), cancel)
            .map(TextOutput::into_cell)
    }

    pub(crate) fn eval<'a>(
        self,
        value: BatchValue<'a>,
        cancel: &AtomicBool,
    ) -> Result<TextOutput<'a>> {
        use TextOutput::{Slice, Value};
        if self == Self::Crc32 {
            check_cancel(cancel)?;
        }
        let bytes = match value {
            BatchValue::Null => return Ok(Value(Cell::Null)),
            BatchValue::Text(s) => s.as_bytes(),
            BatchValue::Binary(bytes) => bytes,
            BatchValue::Json(s) if self == Self::Crc32 => {
                return crc32_bytes(&crate::json::checksum_bytes(s, cancel)?, cancel).map(Value);
            }
            _ if self == Self::Crc32 => {
                return Err(Error::unsupported("CRC32 input type is not implemented"));
            }
            _ => return Err(bad("invalid text function input")),
        };
        let out = match self {
            Self::OctetLength => Cell::Int(bytes.len() as i64),
            Self::CharLength => {
                let count = match value {
                    BatchValue::Text(s) => s.chars().count(),
                    _ => bytes
                        .utf8_chunks()
                        .map(|chunk| chunk.valid().chars().count() + chunk.invalid().len())
                        .sum(),
                };
                Cell::UInt(count as u64)
            }
            Self::Ltrim | Self::Rtrim | Self::Trim => {
                if let BatchValue::Text(s) = value {
                    let part = match self {
                        Self::Ltrim => s.trim_start_matches(' '),
                        Self::Rtrim => s.trim_end_matches(' '),
                        _ => s.trim_matches(' '),
                    };
                    if self == Self::Trim && part.len() > MAX_RESULT {
                        return Err(Error::resource("string expression exceeds 4 MiB"));
                    }
                    return Ok(Slice(part));
                }
                let part = trim_spaces(bytes, self != Self::Rtrim, self != Self::Ltrim)?;
                byte_cell(part.to_vec())
            }
            Self::Upper | Self::Lower | Self::Reverse => {
                let converted;
                let s = if let BatchValue::Text(s) = value {
                    s
                } else {
                    converted = unicode_text(bytes)?;
                    &converted
                };
                if self == Self::Reverse {
                    if s.len() > MAX_RESULT {
                        return Err(Error::resource("string expression exceeds 4 MiB"));
                    }
                    Cell::Text(s.chars().rev().collect())
                } else {
                    Cell::Text(map_case(s, self == Self::Upper)?)
                }
            }
            Self::Empty => Cell::Int(i64::from(bytes.is_empty())),
            Self::Ascii => Cell::Int(i64::from(bytes.first().copied().unwrap_or(0))),
            Self::Ord => Cell::Int(ord(bytes)),
            Self::Crc32 => crc32_bytes(bytes, cancel)?,
            Self::Md5 => digest("md5", bytes, 0)?,
            Self::Sha1 => digest("sha1", bytes, 0)?,
            Self::Hex => hex_bytes(bytes, false)?,
            Self::Unhex => unhex(bytes)?,
            Self::Quote => quote(bytes)?,
            Self::Soundex => soundex(bytes)?,
        };
        Ok(Value(out))
    }
}

pub(super) fn trim_spaces(mut bytes: &[u8], leading: bool, trailing: bool) -> Result<&[u8]> {
    if leading {
        while let Some(tail) = bytes.strip_prefix(b" ") {
            bytes = tail;
        }
    }
    if trailing {
        while let Some(head) = bytes.strip_suffix(b" ") {
            bytes = head;
        }
    }
    if leading && trailing && bytes.len() > MAX_RESULT {
        return Err(Error::resource("string expression exceeds 4 MiB"));
    }
    Ok(bytes)
}

fn crc32_bytes(bytes: &[u8], cancel: &AtomicBool) -> Result<Cell> {
    if bytes.len() > MAX_RESULT {
        return Err(Error::resource("CRC32 input exceeds 4 MiB"));
    }
    let mut hasher = crc32fast::Hasher::new();
    for chunk in bytes.chunks(65536) {
        check_cancel(cancel)?;
        hasher.update(chunk);
    }
    check_cancel(cancel)?;
    Ok(Cell::Int(i64::from(hasher.finalize())))
}
