//! Bounded calendar and clock component functions.
use crate::{time_zone::TimeZone, types::*};
use chrono::{Datelike, NaiveDate, NaiveDateTime, Timelike};
use sqlparser::ast::{Expr, Query, Visit, Visitor};
use std::ops::ControlFlow;

pub(crate) fn is_component(name: &str) -> bool {
    matches!(
        name,
        "year"
            | "month"
            | "day"
            | "dayofmonth"
            | "dayofweek"
            | "dayofyear"
            | "weekday"
            | "quarter"
            | "hour"
            | "minute"
            | "second"
            | "microsecond"
    )
}

fn clock(name: &str) -> bool {
    matches!(name, "hour" | "minute" | "second" | "microsecond")
}

pub(crate) fn validate(name: &str, values: &[&Expr], kinds: &[Kind]) -> Result<Kind> {
    if values.len() != 1 {
        let labels = values
            .iter()
            .zip(kinds)
            .map(|(expr, kind)| crate::vector_ops::type_name(kind, expr))
            .collect::<Vec<_>>()
            .join(" ");
        return Err(Error::new(
            20203,
            "HY000",
            format!("invalid argument function {name}, bad value [{labels}]"),
        ));
    }
    let kind = &kinds[0];
    let allowed = matches!(
        kind,
        Kind::Date
            | Kind::DateTime(_)
            | Kind::Timestamp(_)
            | Kind::Text
            | Kind::Char(_)
            | Kind::Varchar(_)
    ) || (clock(name) && matches!(kind, Kind::Time(_)))
        || (matches!(name, "year" | "month") && kind.is_integer());
    if !allowed {
        return Err(Error::unsupported(
            "temporal component conversion for this type is not implemented",
        ));
    }
    Ok(match name {
        "year" | "weekday" | "dayofweek" | "microsecond" => Kind::Int,
        "dayofyear" => Kind::Uint16,
        _ => Kind::Uint8,
    })
}

pub(crate) fn in_query(query: &Query) -> bool {
    struct Find;
    impl Visitor for Find {
        type Break = ();
        fn pre_visit_expr(&mut self, expr: &Expr) -> ControlFlow<()> {
            if matches!(expr, Expr::Function(f) if is_component(&f.name.to_string().to_ascii_lowercase()))
            {
                ControlFlow::Break(())
            } else {
                ControlFlow::Continue(())
            }
        }
    }
    query.visit(&mut Find).is_break()
}

fn check_fraction(text: &str) -> Result<()> {
    if let Some((_, fraction)) = text.rsplit_once('.')
        && fraction.len() > 6
        && fraction.bytes().all(|b| b.is_ascii_digit())
    {
        return Err(Error::unsupported(
            "temporal component input beyond microsecond precision is not implemented",
        ));
    }
    Ok(())
}

fn text_date(text: &str) -> Option<NaiveDate> {
    let canonical = crate::date::parse(text)?;
    NaiveDate::parse_from_str(&canonical, "%Y-%m-%d").ok()
}

fn date(name: &str, value: Cell, zone: &TimeZone) -> Result<Option<NaiveDate>> {
    let (text, stored) = match value {
        Cell::Date(text) | Cell::DateTime(text) => (text, true),
        Cell::Timestamp(text) => (crate::timestamp::display(&text, zone)?, true),
        Cell::Text(text) => (text, false),
        Cell::Int(value) if matches!(name, "year" | "month") => (value.to_string(), false),
        Cell::UInt(value) if matches!(name, "year" | "month") => (value.to_string(), false),
        _ => {
            return Err(Error::unsupported(
                "calendar component input is not implemented",
            ));
        }
    };
    if !stored {
        check_fraction(&text)?;
    }
    match text_date(&text) {
        Some(date) => Ok(Some(date)),
        None if stored => Err(storage("invalid stored calendar value")),
        None if name == "year" => Err(Error::new(
            20203,
            "HY000",
            format!("invalid argument parsedate, bad value {text}"),
        )),
        None => Ok(None),
    }
}

fn datetime(value: &str) -> Result<NaiveDateTime> {
    NaiveDateTime::parse_from_str(value, "%Y-%m-%d %H:%M:%S%.6f")
        .map_err(|_| storage("invalid stored datetime"))
}

fn components(name: &str, value: Cell, zone: &TimeZone) -> Result<Option<i64>> {
    let micros = match value {
        Cell::Time(value) => value,
        Cell::Date(value) => {
            text_date(&value).ok_or_else(|| storage("invalid stored date"))?;
            0
        }
        Cell::DateTime(value) => {
            let value = datetime(&value)?;
            i64::from(value.time().num_seconds_from_midnight()) * 1_000_000
                + i64::from(value.and_utc().timestamp_subsec_micros())
        }
        Cell::Timestamp(value) => {
            let local = crate::timestamp::display(&value, zone)?;
            let local = datetime(&local)?;
            i64::from(local.time().num_seconds_from_midnight()) * 1_000_000
                + i64::from(local.and_utc().timestamp_subsec_micros())
        }
        Cell::Text(text) => {
            check_fraction(&text)?;
            if name == "microsecond" {
                if text.is_empty() {
                    return Ok(None);
                }
                match crate::time::cast(Cell::Text(text), 6) {
                    Ok(Cell::Time(value)) => value,
                    Ok(Cell::Null) | Err(_) => return Ok(None),
                    _ => unreachable!(),
                }
            } else {
                let value =
                    crate::datetime::assignment(Cell::Text(text.clone()), 6).map_err(|_| {
                        Error::new(
                            20203,
                            "HY000",
                            format!("invalid argument parse timestamp, bad value {text}"),
                        )
                    })?;
                let Cell::DateTime(value) = value else {
                    unreachable!()
                };
                let value = datetime(&value)?;
                i64::from(value.time().num_seconds_from_midnight()) * 1_000_000
                    + i64::from(value.and_utc().timestamp_subsec_micros())
            }
        }
        _ => {
            return Err(Error::unsupported(
                "clock component input is not implemented",
            ));
        }
    };
    let seconds = micros.unsigned_abs() / 1_000_000;
    Ok(Some(match name {
        // The fixed MO source applies modulo 24 for TIME values.
        "hour" => (seconds / 3600 % 24) as i64,
        "minute" => (seconds / 60 % 60) as i64,
        "second" => (seconds % 60) as i64,
        "microsecond" => micros % 1_000_000,
        _ => unreachable!(),
    }))
}

pub(crate) fn evaluate(name: &str, value: Cell, zone: &TimeZone) -> Result<Cell> {
    if value == Cell::Null {
        return Ok(Cell::Null);
    }
    let result = if clock(name) {
        components(name, value, zone)?
    } else {
        date(name, value, zone)?.map(|date| match name {
            "year" => i64::from(date.year()),
            "month" => i64::from(date.month()),
            "day" | "dayofmonth" => i64::from(date.day()),
            "dayofweek" => i64::from(date.weekday().num_days_from_sunday() + 1),
            "dayofyear" => i64::from(date.ordinal()),
            "weekday" => i64::from(date.weekday().num_days_from_monday()),
            "quarter" => i64::from((date.month() - 1) / 3 + 1),
            _ => unreachable!(),
        })
    };
    Ok(result.map_or(Cell::Null, Cell::Int))
}
