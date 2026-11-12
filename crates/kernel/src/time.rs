//! SQL TIME is a signed duration in microseconds, not a time of day.
use crate::types::{Cell, Error, Result};

const MAX_HOUR: u64 = 2_562_047_787;
const MICROS_PER_SECOND: u64 = 1_000_000;
const MAX_MICROS: u64 = (MAX_HOUR * 3600 + 3599) * MICROS_PER_SECOND + 999_999;

pub(crate) fn precision(scale: Option<u64>) -> Result<usize> {
    let scale = scale.unwrap_or(0);
    if scale > 6 {
        return Err(Error::new(
            1064,
            "42000",
            "Time(fsp), fsp must be in [0, 6]",
        ));
    }
    Ok(scale as usize)
}

fn parse(value: &str, scale: usize) -> Option<i64> {
    let text = value.trim();
    if text.len() > 64 || !text.is_ascii() || scale > 6 {
        return None;
    }
    // A calendar input is checked by the existing calendar owner first.
    if text.len() >= 10 && text.as_bytes().get(4) == Some(&b'-') {
        let Cell::DateTime(date) =
            crate::datetime::assignment(Cell::Text(text.into()), scale).ok()?
        else {
            return None;
        };
        return parse(&date[11..], scale);
    }
    let (negative, unsigned) = text.strip_prefix('-').map_or((false, text), |v| (true, v));
    let (whole, fraction) = unsigned.split_once('.').unwrap_or((unsigned, ""));
    if whole.is_empty() {
        return (fraction.is_empty() || fraction.bytes().all(|b| b.is_ascii_digit())).then_some(0);
    }
    if !fraction.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let (days, clock) = if let Some((days, clock)) = whole.split_once(' ') {
        (days.parse::<u64>().ok()?, clock)
    } else {
        (0, whole)
    };
    let number = |s: &str| -> Option<u64> {
        (!s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()))
            .then(|| s.parse().ok())
            .flatten()
    };
    let (hour, minute, second) = if clock.contains(':') {
        let mut parts = clock.split(':');
        let hour = number(parts.next()?)?;
        let minute = number(parts.next()?)?;
        let second = parts.next().map_or(Some(0), number)?;
        if parts.next().is_some() {
            return None;
        }
        (hour, minute, second)
    } else {
        if clock.len() > 14 || !clock.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        let i = clock.len().saturating_sub(4);
        let j = clock.len().saturating_sub(2);
        (
            if i == 0 { 0 } else { number(&clock[..i])? },
            if i == j { 0 } else { number(&clock[i..j])? },
            number(&clock[j..])?,
        )
    };
    let hour = days.checked_mul(24)?.checked_add(hour)?;
    if hour > MAX_HOUR || minute > 59 || second > 59 {
        return None;
    }
    let mut digits = 0u64;
    for index in 0..scale {
        digits =
            digits * 10 + u64::from(fraction.as_bytes().get(index).copied().unwrap_or(b'0') - b'0');
    }
    if fraction
        .as_bytes()
        .get(scale)
        .is_some_and(|digit| *digit >= b'5')
    {
        digits += 1;
    }
    let micros = (hour
        .checked_mul(3600)?
        .checked_add(minute * 60)?
        .checked_add(second)?)
    .checked_mul(MICROS_PER_SECOND)?
    .checked_add(digits * 10u64.pow((6 - scale) as u32))?;
    if micros > MAX_MICROS {
        return None;
    }
    let micros = i64::try_from(micros).ok()?;
    Some(if negative { -micros } else { micros })
}

pub(crate) fn assignment(value: Cell, scale: usize) -> Result<Cell> {
    let text = match value {
        Cell::Text(v) | Cell::Decimal(v) | Cell::DateTime(v) => v,
        Cell::Date(v) => format!("{v} 00:00:00"),
        Cell::Int(v) => v.to_string(),
        Cell::UInt(v) => v.to_string(),
        Cell::Time(v) => format(v, 6),
        _ => {
            return Err(Error::unsupported(
                "TIME assignment from this type is not implemented",
            ));
        }
    };
    parse(&text, scale).map(Cell::Time).ok_or_else(|| {
        Error::new(
            20301,
            "HY000",
            format!("invalid input: invalid time value {text}"),
        )
    })
}

pub(crate) fn comparison(value: Cell, scale: usize) -> Result<Cell> {
    match value {
        Cell::Null | Cell::Time(_) => Ok(value),
        value => assignment(value, scale),
    }
}

pub(crate) fn cast(value: Cell, scale: usize) -> Result<Cell> {
    if value == Cell::Null {
        Ok(Cell::Null)
    } else {
        assignment(value, scale)
    }
}

pub(crate) fn format(value: i64, scale: usize) -> String {
    let absolute = value.unsigned_abs();
    let seconds = absolute / MICROS_PER_SECOND;
    let mut result = format!(
        "{}{:02}:{:02}:{:02}",
        if value < 0 { "-" } else { "" },
        seconds / 3600,
        seconds / 60 % 60,
        seconds % 60
    );
    if scale > 0 {
        let fraction = format!("{:06}", absolute % MICROS_PER_SECOND);
        result.push('.');
        result.push_str(&fraction[..scale]);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn signed_duration_rounding_and_bounds() {
        for (input, scale, expected) in [
            ("-12:34:56.9995", 3, "-12:34:57.000"),
            ("1 02:03:04.12", 3, "26:03:04.120"),
            ("112233.4445", 3, "11:22:33.445"),
            ("-1", 0, "-00:00:01"),
            ("", 6, "00:00:00.000000"),
            ("2012-12-12 12:00:20.1235", 3, "12:00:20.124"),
            ("2562047787:59:59.999999", 6, "2562047787:59:59.999999"),
        ] {
            assert_eq!(format(parse(input, scale).unwrap(), scale), expected);
        }
        for input in ["12:60:00", "1:2:3:4", "2562047788:00:00", "12:34:56.x"] {
            assert!(parse(input, 6).is_none(), "{input}");
        }
    }
}
