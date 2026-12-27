//! Calendar DATETIME values without a timezone; canonical values use six fractional digits.
use crate::types::{Cell, Error, Result, storage};
use chrono::{Datelike, Duration, NaiveDate, NaiveDateTime, NaiveTime};

pub(crate) fn precision(value: Option<u64>) -> Result<usize> {
    let value = value.unwrap_or(0);
    if value > 6 {
        return Err(Error::new(
            1064,
            "42000",
            "Datetime(fsp), fsp must be in [0, 6]",
        ));
    }
    Ok(value as usize)
}

pub(crate) fn parse(value: &str, scale: usize) -> Option<String> {
    let text = value.trim();
    if text.len() > crate::date::MAX_TEXT_LEN || !text.is_ascii() || scale > 6 {
        return None;
    }
    let (whole, fraction) = text
        .split_once('.')
        .map_or((text, None), |(whole, fraction)| (whole, Some(fraction)));
    let (date, time) = if let Some((date, time)) = whole.split_once([' ', 'T']) {
        // MO's separated date-time form requires a four-digit year.
        if date.len() < 5 || !date.as_bytes()[..4].iter().all(u8::is_ascii_digit) {
            return None;
        }
        let separator = date.as_bytes()[4];
        if !matches!(separator, b'-' | b'/' | b':') {
            return None;
        }
        (
            date.replace(char::from(separator), "-"),
            Some(time.to_owned()),
        )
    } else if whole.len() == 14 && whole.bytes().all(|byte| byte.is_ascii_digit()) {
        (
            format!("{}-{}-{}", &whole[..4], &whole[4..6], &whole[6..8]),
            Some(format!(
                "{}:{}:{}",
                &whole[8..10],
                &whole[10..12],
                &whole[12..14]
            )),
        )
    } else {
        if fraction.is_some() {
            return None;
        }
        (whole.to_owned(), None)
    };
    let date = crate::date::parse(&date)?;
    let date = NaiveDate::parse_from_str(&date, "%Y-%m-%d").ok()?;
    let time = if let Some(time) = time {
        let parts = time.split(':').collect::<Vec<_>>();
        if !(2..=3).contains(&parts.len()) {
            return None;
        }
        let number = |part: &str| {
            (!part.is_empty() && part.len() <= 2 && part.bytes().all(|byte| byte.is_ascii_digit()))
                .then(|| part.parse::<u32>().ok())
                .flatten()
        };
        let seconds = match parts.get(2) {
            Some(&"") | None => 0,
            Some(part) => number(part)?,
        };
        NaiveTime::from_hms_opt(number(parts[0])?, number(parts[1])?, seconds)?
    } else {
        NaiveTime::from_hms_opt(0, 0, 0)?
    };
    let micros = if let Some(fraction) = fraction {
        if fraction.is_empty() || !fraction.bytes().all(|byte| byte.is_ascii_digit()) {
            return None;
        }
        let mut digits = 0u32;
        for index in 0..scale {
            digits = digits * 10
                + u32::from(fraction.as_bytes().get(index).copied().unwrap_or(b'0') - b'0');
        }
        if fraction
            .as_bytes()
            .get(scale)
            .is_some_and(|digit| *digit >= b'5')
        {
            digits += 1;
        }
        digits * 10u32.pow((6 - scale) as u32)
    } else {
        0
    };
    let result = date
        .and_time(time)
        .checked_add_signed(Duration::microseconds(i64::from(micros)))?;
    if !(1..=9999).contains(&result.year()) {
        return None;
    }
    Some(result.format("%Y-%m-%d %H:%M:%S%.6f").to_string())
}

pub(crate) fn assignment(value: Cell, scale: usize) -> Result<Cell> {
    match value {
        Cell::Text(value) | Cell::Date(value) | Cell::DateTime(value) => {
            parse(&value, scale).map(Cell::DateTime).ok_or_else(|| {
                if crate::date::is_zero_text(&value) {
                    return crate::date::zero_assignment_error("datetime", &value);
                }
                Error::new(
                    20301,
                    "HY000",
                    format!("invalid input: invalid datetime value {value}"),
                )
            })
        }
        Cell::Int(_) => Err(Error::new(
            20203,
            "HY000",
            "invalid argument operator cast_strict, bad value [BIGINT DATETIME]",
        )),
        _ => Err(Error::unsupported(
            "DATETIME assignment is not implemented for this type",
        )),
    }
}

pub(crate) fn comparison(value: Cell, scale: usize) -> Result<Cell> {
    match value {
        Cell::Null | Cell::DateTime(_) => Ok(value),
        value if crate::date::is_zero_text_cell(&value) => Ok(Cell::Null),
        value @ Cell::Text(_) => assignment(value, scale),
        _ => Err(Error::unsupported(
            "DATETIME comparison is not implemented for this type",
        )),
    }
}

pub(crate) fn cast(value: Cell, scale: usize) -> Result<Cell> {
    if value == Cell::Null {
        Ok(Cell::Null)
    } else {
        assignment(value, scale)
    }
}

pub(crate) fn primary(value: &str) -> Result<i64> {
    let parsed = NaiveDateTime::parse_from_str(value, "%Y-%m-%d %H:%M:%S%.6f")
        .map_err(|_| storage("invalid stored DATETIME"))?;
    if !(1..=9999).contains(&parsed.year())
        || parsed.format("%Y-%m-%d %H:%M:%S%.6f").to_string() != value
    {
        return Err(storage("noncanonical stored DATETIME"));
    }
    Ok(parsed.and_utc().timestamp_micros())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rounding_calendar_and_primary_key() {
        for (input, scale, expected) in [
            ("2024-02-29 23:59:59.9999", 0, "2024-03-01 00:00:00.000000"),
            ("2024-02-29 23:59:59.9995", 3, "2024-03-01 00:00:00.000000"),
            (
                "2024-02-29 23:59:59.1234567",
                6,
                "2024-02-29 23:59:59.123457",
            ),
            ("2024-01-15 12:34", 3, "2024-01-15 12:34:00.000000"),
            ("20240115123456", 6, "2024-01-15 12:34:56.000000"),
            ("0001-01-01", 0, "0001-01-01 00:00:00.000000"),
        ] {
            assert_eq!(parse(input, scale).as_deref(), Some(expected));
            assert!(primary(expected).is_ok());
        }
        for invalid in [
            "2023-02-29 00:00:00",
            "0000-00-00",
            "2024-01-01 25:00:00",
            "9999-12-31 23:59:59.9",
            "2024-01-01 12:00:00.",
        ] {
            assert!(parse(invalid, 0).is_none(), "{invalid}");
        }
        assert!(primary("2024-01-01 00:00:00").is_err());
        assert!(
            primary("0001-01-01 00:00:00.000000").unwrap()
                < primary("9999-12-31 23:59:59.999999").unwrap()
        );
    }
}
