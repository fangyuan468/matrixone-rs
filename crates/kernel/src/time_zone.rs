//! Session-local time zone, with bounded fixed offsets and static IANA data.
use crate::types::{Error, Result};
use chrono::{DateTime, FixedOffset, LocalResult, NaiveDateTime, TimeZone as _, Utc};
use chrono_tz::Tz;
use std::str::FromStr;

#[derive(Clone, Copy)]
enum Zone {
    Fixed(FixedOffset),
    Named(Tz),
}

#[derive(Clone)]
pub(crate) struct TimeZone {
    name: String,
    zone: Zone,
}

impl TimeZone {
    pub(crate) fn utc() -> Self {
        Self {
            name: "UTC".into(),
            zone: Zone::Fixed(FixedOffset::east_opt(0).unwrap()),
        }
    }

    pub(crate) fn name(&self) -> &str {
        &self.name
    }

    pub(crate) fn parse(value: &str) -> Result<Self> {
        let value = value.trim();
        if value.eq_ignore_ascii_case("UTC")
            || value.eq_ignore_ascii_case("SYSTEM")
            || value.is_empty()
        {
            let mut zone = Self::utc();
            zone.name = if value.eq_ignore_ascii_case("SYSTEM") {
                "SYSTEM".into()
            } else if value.is_empty() {
                String::new()
            } else {
                "UTC".into()
            };
            return Ok(zone);
        }
        if value.starts_with(['+', '-']) {
            let invalid = || {
                Error::new(
                    10109,
                    "HY000",
                    format!("wrong date/time format specifier: {value}"),
                )
            };
            let bytes = value.as_bytes();
            if !matches!(bytes.len(), 5 | 6) {
                return Err(invalid());
            }
            let colon = bytes.len() - 3;
            if bytes[colon] != b':'
                || !bytes[1..colon].iter().all(u8::is_ascii_digit)
                || !bytes[colon + 1..].iter().all(u8::is_ascii_digit)
            {
                return Err(invalid());
            }
            let hours: i32 = value[1..colon].parse().map_err(|_| invalid())?;
            let minutes: i32 = value[colon + 1..].parse().map_err(|_| invalid())?;
            let total = hours * 60 + minutes;
            if minutes >= 60 || total > 14 * 60 || (bytes[0] == b'-' && total == 14 * 60) {
                return Err(invalid());
            }
            let seconds = if bytes[0] == b'-' {
                -total * 60
            } else {
                total * 60
            };
            return Ok(Self {
                name: value.into(),
                zone: Zone::Fixed(FixedOffset::east_opt(seconds).unwrap()),
            });
        }
        let zone = Tz::from_str(value)
            .map_err(|_| Error::new(1105, "HY000", format!("unknown time zone {value}")))?;
        Ok(Self {
            name: value.into(),
            zone: Zone::Named(zone),
        })
    }

    pub(crate) fn to_utc(&self, local: NaiveDateTime) -> Result<NaiveDateTime> {
        let result = match self.zone {
            Zone::Fixed(zone) => zone.from_local_datetime(&local).map(|dt| dt.naive_utc()),
            Zone::Named(zone) => zone.from_local_datetime(&local).map(|dt| dt.naive_utc()),
        };
        match result {
            LocalResult::Single(value) => Ok(value),
            LocalResult::Ambiguous(_, _) | LocalResult::None => Err(Error::unsupported(
                "ambiguous or nonexistent local timestamp is not implemented",
            )),
        }
    }

    pub(crate) fn local_from_utc(&self, utc: NaiveDateTime) -> NaiveDateTime {
        let utc = DateTime::<Utc>::from_naive_utc_and_offset(utc, Utc);
        match self.zone {
            Zone::Fixed(zone) => utc.with_timezone(&zone).naive_local(),
            Zone::Named(zone) => utc.with_timezone(&zone).naive_local(),
        }
    }
}
