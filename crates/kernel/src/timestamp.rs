//! UTC instants in canonical calendar form; local conversion belongs to the session.
use crate::{
    time_zone::TimeZone,
    types::{Cell, Error, Result, storage},
};
use chrono::{Datelike, NaiveDateTime};

const FORMAT: &str = "%Y-%m-%d %H:%M:%S%.6f";

fn parse_canonical(value: &str) -> Result<NaiveDateTime> {
    let result = NaiveDateTime::parse_from_str(value, FORMAT)
        .map_err(|_| storage("invalid stored TIMESTAMP"))?;
    if !(1..=9999).contains(&result.year()) || result.format(FORMAT).to_string() != value {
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
        value @ Cell::Text(_) => assignment(value, scale, zone),
        _ => Err(Error::unsupported(
            "TIMESTAMP comparison is not implemented for this type",
        )),
    }
}

pub(crate) fn display(value: &str, zone: &TimeZone) -> Result<String> {
    let local = zone.local_from_utc(parse_canonical(value)?);
    if !(1..=9999).contains(&local.year()) {
        return Err(Error::unsupported(
            "local TIMESTAMP outside the supported calendar range",
        ));
    }
    Ok(local.format(FORMAT).to_string())
}

pub(crate) fn primary(value: &str) -> Result<i64> {
    Ok(parse_canonical(value)?.and_utc().timestamp_micros())
}
