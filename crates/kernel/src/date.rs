//! Bounded DATE conversion; calendar validation is delegated to chrono.
use crate::types::{Cell, Error, Result};
use chrono::{Datelike, NaiveDate, NaiveTime};

pub(crate) const MAX_TEXT_LEN: usize = 64;

pub(crate) fn is_zero_text(value: &str) -> bool {
    let text = value.trim();
    if text.len() > MAX_TEXT_LEN {
        return false;
    }
    let (whole, fraction) = text
        .split_once('.')
        .map_or((text, None), |(whole, fraction)| (whole, Some(fraction)));
    let whole = whole.as_bytes();
    let all_zero = |digits: &[u8]| digits.iter().all(|&digit| digit == b'0');
    let zero_whole = match whole.len() {
        // YYYYMMDD or YYYYMMDDHHMMSS.
        8 | 14 => all_zero(whole),
        // YYYY-MM-DD, optionally followed by a separator and HH:MM:SS.
        10 | 19 => {
            let (date, time) = whole.split_at(10);
            date[4] == b'-'
                && date[7] == b'-'
                && [&date[..4], &date[5..7], &date[8..]]
                    .into_iter()
                    .all(all_zero)
                && (time.is_empty()
                    || (matches!(time[0], b' ' | b'T')
                        && time[3] == b':'
                        && time[6] == b':'
                        && [&time[1..3], &time[4..6], &time[7..]]
                            .into_iter()
                            .all(all_zero)))
        }
        _ => false,
    };
    // Inspect every digit before the normal parser rounds to the target scale.
    zero_whole && fraction.is_none_or(|digits| !digits.is_empty() && all_zero(digits.as_bytes()))
}

pub(crate) fn is_zero_text_cell(value: &Cell) -> bool {
    matches!(value, Cell::Text(text) if is_zero_text(text))
}

pub(crate) fn zero_assignment_error(kind: &str, value: &str) -> Error {
    Error::new(
        1366,
        "HY000",
        format!(
            "truncated type {kind} value {} for column value, 1",
            value.trim()
        ),
    )
}

pub(crate) fn parse(value: &str) -> Option<String> {
    let text = value.trim();
    if text.len() > MAX_TEXT_LEN || !text.is_ascii() {
        return None;
    }
    let (date, time) = text
        .split_once(' ')
        .map_or((text, None), |(d, t)| (d, Some(t.trim())));
    if let Some(time) = time {
        let normalized = if time.ends_with(':') {
            format!("{time}00")
        } else {
            time.to_owned()
        };
        if NaiveTime::parse_from_str(&normalized, "%H:%M:%S%.f")
            .or_else(|_| NaiveTime::parse_from_str(&normalized, "%H:%M"))
            .is_err()
        {
            return None;
        }
    }
    let number = |s: &str, max: usize| {
        (!s.is_empty() && s.len() <= max && s.bytes().all(|c| c.is_ascii_digit()))
            .then(|| s.parse::<u32>().ok())
            .flatten()
    };
    let (year, month, day) =
        if date.bytes().all(|c| c.is_ascii_digit()) && matches!(date.len(), 7 | 8) {
            let at = date.len() - 4;
            (
                number(&date[..at], 4)?,
                number(&date[at..at + 2], 2)?,
                number(&date[at + 2..], 2)?,
            )
        } else {
            let mut parts = date.split('-');
            let result = (
                number(parts.next()?, 4)?,
                number(parts.next()?, 2)?,
                number(parts.next()?, 2)?,
            );
            if parts.next().is_some() {
                return None;
            }
            result
        };
    if !(1..=9999).contains(&year) {
        return None;
    }
    let date = NaiveDate::from_ymd_opt(year as i32, month, day)?;
    Some(format!(
        "{:04}-{:02}-{:02}",
        date.year(),
        date.month(),
        date.day()
    ))
}

pub(crate) fn assignment(value: Cell) -> Result<Cell> {
    match value {
        Cell::Text(value) | Cell::Date(value) => parse(&value).map(Cell::Date).ok_or_else(|| {
            if is_zero_text(&value) {
                zero_assignment_error("date", &value)
            } else {
                Error::new(
                    20203,
                    "HY000",
                    format!("invalid argument parsedate, bad value {}", value.trim()),
                )
            }
        }),
        Cell::Int(_) => Err(Error::new(
            20203,
            "HY000",
            "invalid argument operator cast_strict, bad value [BIGINT DATE]",
        )),
        _ => Err(Error::unsupported(
            "DATE assignment is not implemented for this type",
        )),
    }
}

pub(crate) fn comparison(value: Cell) -> Result<Cell> {
    match value {
        Cell::Null | Cell::Date(_) => Ok(value),
        Cell::Text(ref text) if is_zero_text(text) => Ok(Cell::Null),
        Cell::Int(value) => assignment(Cell::Text(value.to_string())),
        value @ Cell::Text(_) => assignment(value),
        _ => Err(Error::unsupported(
            "DATE comparison is not implemented for this type",
        )),
    }
}

pub(crate) fn cast(value: Cell) -> Result<Cell> {
    match value {
        Cell::Null => Ok(Cell::Null),
        Cell::Text(value) | Cell::Date(value) | Cell::DateTime(value) => {
            Ok(parse(&value).map_or(Cell::Null, Cell::Date))
        }
        Cell::Int(_) => Err(Error::new(
            20203,
            "HY000",
            "invalid argument operator cast, bad value [BIGINT DATE]",
        )),
        _ => Err(Error::unsupported(
            "DATE cast is not implemented for this type",
        )),
    }
}

pub(crate) fn primary(value: &str) -> Result<i64> {
    let canonical = parse(value).ok_or_else(|| crate::types::storage("invalid stored DATE"))?;
    if canonical != value {
        return Err(crate::types::storage("noncanonical stored DATE"));
    }
    canonical
        .replace('-', "")
        .parse()
        .map_err(crate::types::storage)
}

/// Validate canonical ASCII `YYYY-MM-DD` (when `scale` is `None`) or
/// `YYYY-MM-DD HH:MM:SS.ffffff` (with trailing zeros beyond `scale`),
/// including Gregorian century leap-year rules, without normalizing input.
pub fn valid_canonical_calendar(s: &str, scale: Option<usize>) -> bool {
    let b = s.as_bytes();
    if b.len() != if scale.is_some() { 26 } else { 10 } {
        return false;
    }
    let pair = |i: usize| -> u32 {
        if b[i].is_ascii_digit() && b[i + 1].is_ascii_digit() {
            u32::from(b[i] - b'0') * 10 + u32::from(b[i + 1] - b'0')
        } else {
            100
        }
    };
    let year = pair(0) * 100 + pair(2);
    if pair(0) > 99 || pair(2) > 99 || year == 0 || b[4] != b'-' || b[7] != b'-' {
        return false;
    }
    let leap = year.is_multiple_of(4) && (!year.is_multiple_of(100) || year.is_multiple_of(400));
    let days = match pair(5) {
        2 => 28 + u32::from(leap),
        4 | 6 | 9 | 11 => 30,
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        _ => return false,
    };
    if !(1..=days).contains(&pair(8)) {
        return false;
    }
    scale.is_none_or(|n| {
        n <= 6
            && b[10] == b' '
            && pair(11) < 24
            && b[13] == b':'
            && pair(14) < 60
            && b[16] == b':'
            && pair(17) < 60
            && b[19] == b'.'
            && b[20..].iter().all(u8::is_ascii_digit)
            && b[20 + n..].iter().all(|&x| x == b'0')
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn zero_temporal_text_requires_complete_zero_components() {
        for text in [
            "0000-00-00",
            "0000-00-00.0",
            "0000-00-00 00:00:00.0",
            " 0000-00-00 00:00:00.000 ",
            "0000-00-00 00:00:00.0000000000000000",
            "0000-00-00T00:00:00",
            "00000000",
            "00000000000000.000",
        ] {
            assert!(is_zero_text(text), "{text:?}");
        }
        for text in [
            "",
            "0",
            "0000-00",
            "0000-00-00 00:00",
            "0000-00-00 0:0:0",
            "0000/00/00 00:00:00",
            "0000-00-00   00:00:00",
            "0000-00-00 00:00:00.",
            "0000-00-00 00:00:00.0000001",
            "0000-00-00 00:00:00.000.00",
            "0000-00-00T00:00:00Z",
            "0000-00-00 00:00:00+00:00",
            "2024-02-29 00:00:00.000",
        ] {
            assert!(!is_zero_text(text), "{text:?}");
        }
        assert!(is_zero_text(&format!(
            "0000-00-00 00:00:00.{}",
            "0".repeat(44)
        )));
        assert!(!is_zero_text(&format!(
            "0000-00-00 00:00:00.{}",
            "0".repeat(45)
        )));
    }

    #[test]
    fn calendar_inputs_and_key_canonicalization() {
        for (input, expected) in [
            ("20220102", "2022-01-02"),
            ("200-1-1", "0200-01-01"),
            ("2024-02-29 23:59:59", "2024-02-29"),
            ("2022-01-01 23:11:", "2022-01-01"),
            ("0001-01-01", "0001-01-01"),
            ("9999-12-31", "9999-12-31"),
        ] {
            let date = assignment(Cell::Text(input.into())).unwrap();
            assert_eq!(date, Cell::Date(expected.into()));
            assert_eq!(
                primary(expected).unwrap(),
                expected.replace('-', "").parse::<i64>().unwrap()
            );
        }
        for input in [
            "2023-02-29",
            "1900-02-29",
            "0000-00-00",
            "10000-01-01",
            "2022-13-01",
            "2022-01-01 25:00:00",
        ] {
            assert!(assignment(Cell::Text(input.into())).is_err(), "{input}");
            assert_eq!(
                cast(Cell::Text(input.into())).unwrap(),
                Cell::Null,
                "{input}"
            );
        }
        assert!(primary("200-1-1").is_err());
        assert_eq!(
            comparison(Cell::Int(20220102)).unwrap(),
            Cell::Date("2022-01-02".into())
        );
        assert!(assignment(Cell::Int(20220102)).is_err());
        assert_eq!(cast(Cell::Int(20220102)).unwrap_err().code, 20203);
    }
}
