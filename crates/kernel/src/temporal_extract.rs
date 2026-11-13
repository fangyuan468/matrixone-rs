//! MO EXTRACT overloads, using the existing calendar, duration and zone owners.
use crate::{time_zone::TimeZone, types::*};
use chrono::{Datelike, NaiveDateTime, Timelike};
use sqlparser::ast::DateTimeField;

pub(crate) fn validate(field: &DateTimeField, input: &Kind) -> Result<Kind> {
    let unit = field.to_string().to_ascii_lowercase();
    let calendar = matches!(
        unit.as_str(),
        "year" | "quarter" | "month" | "week" | "day" | "year_month"
    );
    let clock = matches!(
        unit.as_str(),
        "hour"
            | "minute"
            | "second"
            | "microsecond"
            | "second_microsecond"
            | "minute_microsecond"
            | "minute_second"
            | "hour_microsecond"
            | "hour_second"
            | "hour_minute"
            | "day_microsecond"
            | "day_second"
            | "day_minute"
            | "day_hour"
    );
    if (!calendar && !clock)
        || (matches!(input, Kind::Date) && !calendar)
        || (matches!(input, Kind::Time(_)) && !clock)
        || (!input.is_text()
            && !matches!(
                input,
                Kind::Date | Kind::DateTime(_) | Kind::Timestamp(_) | Kind::Time(_)
            ))
    {
        return Err(Error::unsupported(
            "EXTRACT unit or source type is not implemented",
        ));
    }
    Ok(if *input == Kind::Date {
        Kind::Uint32
    } else {
        Kind::Varchar(65535)
    })
}

fn invalid_input() -> Error {
    Error::new(20101, "HY000", "internal error: invalid input")
}

fn clock(unit: &str, micros: i64) -> Result<String> {
    // MO's TIME accessors retain the sign of each component; unlike HOUR(),
    // EXTRACT(HOUR FROM TIME) retains hours beyond a single day.
    let seconds = micros / 1_000_000;
    let (h, m, s, us) = (
        seconds / 3600,
        seconds / 60 % 60,
        seconds % 60,
        micros % 1_000_000,
    );
    Ok(match unit {
        "hour" | "day_hour" => format!("{h:02}"),
        "minute" => format!("{m:02}"),
        "second" => format!("{s:02}"),
        "microsecond" => us.to_string(),
        "second_microsecond" => format!("{s:2}{us:06}"),
        "minute_microsecond" => format!("{m:2}{s:2}{us:06}"),
        "minute_second" => format!("{m:2}{s:2}"),
        "hour_microsecond" | "day_microsecond" => format!("{h:2}{m:2}{s:2}{us:06}"),
        "hour_second" | "day_second" => format!("{h:2}{m:2}{s:2}"),
        "hour_minute" | "day_minute" => format!("{h:2}{m:2}"),
        _ => return Err(Error::new(20101, "HY000", "internal error: invalid unit")),
    })
}

fn datetime(unit: &str, dt: NaiveDateTime) -> String {
    let (y, month, day) = (dt.year(), dt.month(), dt.day());
    let (h, m, s, us) = (
        dt.hour(),
        dt.minute(),
        dt.second(),
        dt.and_utc().timestamp_subsec_micros(),
    );
    match unit {
        "year" => format!("{y:04}"),
        "quarter" => ((month - 1) / 3 + 1).to_string(),
        "month" => format!("{month:02}"),
        "week" => format!("{:02}", dt.iso_week().week()),
        "day" => format!("{day:02}"),
        "hour" => format!("{h:02}"),
        "minute" => format!("{m:02}"),
        "second" => format!("{s:02}"),
        "microsecond" => us.to_string(),
        "year_month" => format!("{y:04} {month:02}"),
        "second_microsecond" => format!("{s:02}.{us:06}"),
        "minute_microsecond" => format!("{m:02}:{s:02}.{us:06}"),
        "minute_second" => format!("{m:02}:{s:02}"),
        "hour_microsecond" => format!("{h:2}:{m:02}:{s:02}.{us:06}"),
        "hour_second" => format!("{h:2}:{m:02}:{s:02}"),
        "hour_minute" => format!("{h:2}:{m:02}"),
        "day_microsecond" => format!("{day:02} {h:2}:{m:02}:{s:02}.{us:06}"),
        "day_second" => format!("{day:02} {h:2}:{m:02}:{s:02}"),
        "day_minute" => format!("{day:02} {h:2}:{m:02}"),
        "day_hour" => format!("{day:02} {h:02}"),
        _ => unreachable!("validated EXTRACT unit"),
    }
}

pub(crate) fn evaluate(
    field: &DateTimeField,
    value: Cell,
    input: &Kind,
    zone: &TimeZone,
) -> Result<Cell> {
    validate(field, input)?;
    if value == Cell::Null {
        return Ok(Cell::Null);
    }
    let unit = field.to_string().to_ascii_lowercase();
    if let Cell::Time(micros) = value {
        return clock(&unit, micros).map(Cell::Text);
    }
    let value = match value {
        Cell::Timestamp(text) => Cell::DateTime(crate::timestamp::display(&text, zone)?),
        Cell::Text(ref text) if text.is_empty() => return Ok(value),
        value => value,
    };
    let dt = match crate::datetime::cast(value.clone(), 6) {
        Ok(Cell::DateTime(text)) => NaiveDateTime::parse_from_str(&text, "%Y-%m-%d %H:%M:%S%.6f")
            .map_err(|_| invalid_input())?,
        _ if input.is_text() => {
            return match crate::time::cast(value, 6) {
                Ok(Cell::Time(micros)) => clock(&unit, micros).map(Cell::Text),
                _ => Err(invalid_input()),
            };
        }
        _ => return Err(invalid_input()),
    };
    if *input == Kind::Date {
        return Ok(Cell::Int(match unit.as_str() {
            "year" => i64::from(dt.year()),
            "quarter" => i64::from((dt.month() - 1) / 3 + 1),
            "month" => i64::from(dt.month()),
            "week" => i64::from(dt.iso_week().week()),
            "day" => i64::from(dt.day()),
            "year_month" => i64::from(dt.year()) * 100 + i64::from(dt.month()),
            _ => unreachable!("validated DATE unit"),
        }));
    }
    Ok(Cell::Text(datetime(&unit, dt)))
}
