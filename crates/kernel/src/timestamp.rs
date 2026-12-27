//! UTC instants in canonical calendar form; local conversion belongs to the session.
use crate::{
    time_zone::TimeZone,
    types::{Cell, Error, Result, storage},
};
use chrono::{Datelike, NaiveDateTime, Timelike};
use std::io::Write;

fn write_calendar(dt: NaiveDateTime, mut out: impl Write) {
    let (leap, nanos) = (
        dt.nanosecond() / 1_000_000_000,
        dt.nanosecond() % 1_000_000_000,
    );
    write!(
        out,
        "{:04}-{:02}-{:02} {:02}:{:02}:{:02}.{:06}",
        dt.year(),
        dt.month(),
        dt.day(),
        dt.hour(),
        dt.minute(),
        dt.second() + leap,
        nanos / 1000
    )
    .expect("calendar buffer");
}

const FORMAT: &str = "%Y-%m-%d %H:%M:%S%.6f";

fn parse_canonical(value: &str) -> Result<NaiveDateTime> {
    let result = NaiveDateTime::parse_from_str(value, FORMAT)
        .map_err(|_| storage("invalid stored TIMESTAMP"))?;
    if !(1..=9999).contains(&result.year()) {
        return Err(storage("noncanonical stored TIMESTAMP"));
    }
    let mut bytes = [0; 26];
    write_calendar(result, &mut bytes[..]);
    if bytes != value.as_bytes() {
        return Err(storage("noncanonical stored TIMESTAMP"));
    }
    Ok(result)
}

pub(crate) fn assignment(value: Cell, scale: usize, zone: &TimeZone) -> Result<Cell> {
    let is_instant = matches!(value, Cell::Timestamp(_));
    let input = match value {
        Cell::Timestamp(value) => Cell::Text(value),
        value => value,
    };
    let Cell::DateTime(local) = crate::datetime::assignment(input, scale)? else {
        unreachable!()
    };
    let parsed = parse_canonical(&local)?;
    let utc = if is_instant {
        parsed
    } else {
        zone.to_utc(parsed)?
    };
    if utc < NaiveDateTime::parse_from_str("1970-01-01 00:00:01.000000", FORMAT).unwrap() {
        return Err(Error::new(
            1366,
            "HY000",
            format!("truncated type datetime value {local} for column ts_min, 1"),
        ));
    }
    if !(1..=9999).contains(&utc.year()) {
        return Err(Error::unsupported(
            "TIMESTAMP outside the supported calendar range",
        ));
    }
    Ok(Cell::Timestamp(utc.format(FORMAT).to_string()))
}

pub(crate) fn cast(value: Cell, scale: usize, zone: &TimeZone) -> Result<Cell> {
    if value == Cell::Null {
        Ok(Cell::Null)
    } else {
        assignment(value, scale, zone)
    }
}

pub(crate) fn comparison(value: Cell, scale: usize, zone: &TimeZone) -> Result<Cell> {
    match value {
        Cell::Null | Cell::Timestamp(_) => Ok(value),
        value if crate::date::is_zero_text_cell(&value) => Ok(Cell::Null),
        value @ Cell::Text(_) => assignment(value, scale, zone).map_err(|mut error| {
            // The datetime parser is the only source of 20301 in this text conversion.
            if error.code == 20301 {
                error.code = 20203;
            }
            error
        }),
        _ => Err(Error::unsupported(
            "TIMESTAMP comparison is not implemented for this type",
        )),
    }
}

pub(crate) fn display(value: &str, zone: &TimeZone) -> Result<String> {
    let mut bytes = Vec::with_capacity(26);
    write_display(value, Some(zone), &mut bytes)?;
    Ok(String::from_utf8(bytes).expect("calendar ASCII"))
}
pub(crate) fn write_display(value: &str, zone: Option<&TimeZone>, out: &mut Vec<u8>) -> Result<()> {
    let utc = parse_canonical(value)?;
    let local = zone.map_or(utc, |z| z.local_from_utc(utc));
    if !(1..=9999).contains(&local.year()) {
        return Err(Error::unsupported(
            "local TIMESTAMP outside the supported calendar range",
        ));
    }
    write_calendar(local, out);
    Ok(())
}

pub(crate) fn primary(value: &str) -> Result<i64> {
    Ok(parse_canonical(value)?.and_utc().timestamp_micros())
}
