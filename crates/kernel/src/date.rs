//! Bounded DATE conversion; calendar validation is delegated to chrono.
use crate::types::{Cell, Error, Result};
use chrono::{Datelike, NaiveDate, NaiveTime};

pub(crate) fn parse(value: &str) -> Option<String> {
    let text = value.trim();
    if text.len() > 64 || !text.is_ascii() {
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
            if value.trim() == "0000-00-00" {
                Error::new(
                    1366,
                    "HY000",
                    "truncated type date value 0000-00-00 for column value, 1",
                )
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

#[cfg(test)]
mod tests {
    use super::*;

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
