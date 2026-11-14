//! MO date parsing tokens with chrono calendar validation and existing session zones.
use crate::types::*;
use chrono::{Datelike, NaiveDate, NaiveTime};
use sqlparser::ast::{DataType, Expr, TimezoneInfo, Value};

pub(crate) fn supports(name: &str) -> bool {
    matches!(
        name,
        "from_unixtime"
            | "unix_timestamp"
            | "to_date"
            | "str_to_date"
            | "date"
            | "time"
            | "timestamp"
            | "date_format"
            | "utc_timestamp"
    )
}

pub(crate) fn typed_name(data_type: &DataType) -> Option<&'static str> {
    match data_type {
        DataType::Date => Some("date"),
        DataType::Time(None, TimezoneInfo::None) => Some("time"),
        DataType::Timestamp(None, TimezoneInfo::None) => Some("timestamp"),
        _ => None,
    }
}

pub(crate) fn validate_unary(name: &str, input: &Kind) -> Result<Kind> {
    let common = input.is_text() || matches!(input, Kind::Date | Kind::DateTime(_));
    let kind = match name {
        "date" if common => Kind::Date,
        "time"
            if common
                || input.is_integer()
                || matches!(input, Kind::Decimal(..) | Kind::Time(_)) =>
        {
            Kind::Time(0)
        }
        "timestamp" if common || matches!(input, Kind::Timestamp(_)) => Kind::Timestamp(0),
        _ => {
            return Err(Error::unsupported(
                "temporal function input type is not implemented",
            ));
        }
    };
    Ok(kind)
}

pub(crate) fn unary(
    name: &str,
    value: Cell,
    input: &Kind,
    zone: &crate::time_zone::TimeZone,
) -> Result<Cell> {
    validate_unary(name, input)?;
    if value == Cell::Null {
        return Ok(Cell::Null);
    }
    // These are MO's DATE/TIME/TIMESTAMP functions, including the typed
    // literal syntax. String inputs parse at scale 6 even though the function
    // result metadata has scale 0. Reuse the calendar/duration/zone owners.
    match name {
        "date" => crate::date::cast(crate::datetime::cast(value, 6)?),
        "time" => match value {
            value @ Cell::Time(_) => Ok(value),
            value => crate::time::cast(value, 6),
        },
        "timestamp" => {
            let truncate = matches!(value, Cell::DateTime(_) | Cell::Timestamp(_));
            let Cell::Timestamp(mut value) = crate::timestamp::assignment(value, 6, zone)? else {
                unreachable!()
            };
            if truncate {
                value.replace_range(20.., "000000");
            }
            Ok(Cell::Timestamp(value))
        }
        _ => unreachable!(),
    }
}

fn string_kind(kind: &Kind) -> bool {
    matches!(kind, Kind::Text | Kind::Char(_) | Kind::Varchar(_))
}

pub(crate) fn validate(name: &str, values: &[&Expr], kinds: &[Kind]) -> Result<Kind> {
    if name == "unix_timestamp" {
        return match values {
            [] => Ok(Kind::Int),
            [value] => {
                let mut literal = *value;
                while let Expr::Nested(inner) = literal {
                    literal = inner;
                }
                match (&kinds[0], literal) {
                    (Kind::Timestamp(_), _) => Ok(Kind::Int),
                    (kind, Expr::Value(Value::Null)) if kind.is_text() => Ok(Kind::Decimal(38, 6)),
                    (
                        kind,
                        Expr::Value(
                            Value::SingleQuotedString(value) | Value::DoubleQuotedString(value),
                        ),
                    ) if kind.is_text() => {
                        if value
                            .rsplit_once('.')
                            .is_some_and(|(_, fraction)| !fraction.is_empty())
                        {
                            Ok(Kind::Decimal(38, 6))
                        } else {
                            Ok(Kind::Int)
                        }
                    }
                    (kind, _) if kind.is_text() => Ok(Kind::Decimal(38, 6)),
                    _ => Err(Error::unsupported(
                        "UNIX_TIMESTAMP requires no argument, TIMESTAMP or a string",
                    )),
                }
            }
            _ => Err(Error::unsupported(
                "UNIX_TIMESTAMP accepts at most one argument",
            )),
        };
    }
    if name == "utc_timestamp" {
        let scale = match values {
            [] => 0,
            [expr] if kinds[0] == Kind::Int => crate::decimal::literal(expr)
                .and_then(|s| s.parse::<i64>().ok())
                .ok_or_else(|| {
                    Error::unsupported("UTC_TIMESTAMP precision must be an integer literal")
                })?,
            _ => {
                return Err(Error::unsupported(
                    "UTC_TIMESTAMP arguments are not implemented",
                ));
            }
        };
        if scale < 0 {
            return Err(Error::new(
                20203,
                "HY000",
                format!(
                    "invalid argument utc_timestamp, bad value negative precision {scale} specified"
                ),
            ));
        }
        if scale > 6 {
            return Err(Error::new(
                20205,
                "42000",
                format!("Too-big precision {scale} specified for 'utc_timestamp'. Maximum is 6."),
            ));
        }
        return Ok(Kind::DateTime(scale as usize));
    }
    if name == "date_format" {
        if values.len() != 2 {
            return Err(Error::unsupported("DATE_FORMAT requires two arguments"));
        }
        let input = &kinds[0];
        if (!input.is_text()
            && !matches!(input, Kind::Date | Kind::DateTime(_) | Kind::Timestamp(_)))
            || !kinds[1].is_text()
        {
            return Err(Error::unsupported(
                "DATE_FORMAT input conversion is not implemented",
            ));
        }
        let mut format = values[1];
        while let Expr::Nested(inner) = format {
            format = inner;
        }
        if !matches!(format, Expr::Value(_)) {
            return Err(Error::unsupported(
                "DATE_FORMAT requires a literal or parameter format",
            ));
        }
        return Ok(Kind::Varchar(65535));
    }
    if matches!(name, "date" | "time" | "timestamp") {
        if values.len() != 1 {
            return Err(Error::unsupported(
                "temporal function requires one argument",
            ));
        }
        return validate_unary(name, &kinds[0]);
    }
    if name == "from_unixtime" {
        if values.len() != 1
            || (!kinds[0].is_number() && !matches!(values[0], Expr::Value(Value::Null)))
        {
            return Err(Error::unsupported(
                "FROM_UNIXTIME requires one numeric argument; formatting is not implemented",
            ));
        }
        return Ok(Kind::DateTime(if kinds[0].is_integer() { 0 } else { 6 }));
    }
    if values.len() != 2
        || kinds
            .iter()
            .zip(values)
            .any(|(kind, value)| !string_kind(kind) && !matches!(value, Expr::Value(Value::Null)))
    {
        return Err(Error::unsupported(
            "date parsing requires two string arguments",
        ));
    }
    Ok(match values[1] {
        Expr::Value(Value::SingleQuotedString(format) | Value::DoubleQuotedString(format)) => {
            format_kind(format)
        }
        Expr::Value(Value::Null) => Kind::DateTime(6),
        _ => Kind::Date,
    })
}

pub(crate) fn utc_timestamp(now: std::time::SystemTime, scale: usize) -> Result<Cell> {
    let elapsed = now
        .duration_since(std::time::UNIX_EPOCH)
        .map_err(|_| bad("invalid UTC clock"))?;
    let seconds = i64::try_from(elapsed.as_secs()).map_err(|_| bad("UTC clock out of range"))?;
    let unit = 10u32.pow(9 - scale as u32);
    let nanos = elapsed.subsec_nanos() / unit * unit;
    let time = chrono::DateTime::from_timestamp(seconds, nanos)
        .ok_or_else(|| bad("UTC clock out of range"))?;
    Ok(Cell::DateTime(
        time.format("%Y-%m-%d %H:%M:%S%.6f").to_string(),
    ))
}

pub(crate) fn unix_timestamp(
    now: std::time::SystemTime,
    value: Option<Cell>,
    result: &Kind,
    zone: &crate::time_zone::TimeZone,
) -> Result<Cell> {
    let Some(value) = value else {
        let seconds = now
            .duration_since(std::time::UNIX_EPOCH)
            .map_err(|_| bad("invalid UTC clock"))?
            .as_secs();
        return Ok(Cell::Int(
            i64::try_from(seconds).map_err(|_| bad("UTC clock out of range"))?,
        ));
    };
    if value == Cell::Null {
        return Ok(Cell::Null);
    }
    let utc = if let Cell::Timestamp(value) = value {
        let seconds = crate::timestamp::primary(&value)?.div_euclid(1_000_000);
        return if seconds < 0 {
            Ok(Cell::Null)
        } else {
            Ok(Cell::Int(seconds))
        };
    } else {
        let Cell::Text(value) = value else {
            return Err(Error::unsupported(
                "UNIX_TIMESTAMP input type is not implemented",
            ));
        };
        let Some(local) = crate::datetime::parse(&value, 6) else {
            return Ok(Cell::Null);
        };
        let local = chrono::NaiveDateTime::parse_from_str(&local, "%Y-%m-%d %H:%M:%S%.6f")
            .map_err(|_| bad("invalid UNIX_TIMESTAMP datetime"))?;
        zone.to_utc(local)?.and_utc()
    };
    let seconds = utc.timestamp();
    if seconds < 0 {
        return Ok(Cell::Null);
    }
    if *result == Kind::Decimal(38, 6) {
        let micros = utc.timestamp_subsec_micros();
        if seconds == 0 && micros == 0 {
            return Ok(Cell::Null);
        }
        Ok(Cell::Decimal(format!("{seconds}.{micros:06}")))
    } else {
        Ok(Cell::Int(seconds))
    }
}

pub(crate) fn date_format(
    value: Cell,
    format: Cell,
    zone: &crate::time_zone::TimeZone,
) -> Result<Cell> {
    let value = match value {
        Cell::Timestamp(value) => Cell::Text(crate::timestamp::display(&value, zone)?),
        value => value,
    };
    let value = crate::datetime::cast(value, 6)?;
    let (Cell::DateTime(value), Cell::Text(format)) = (value, format) else {
        return Ok(Cell::Null);
    };
    let date = chrono::NaiveDateTime::parse_from_str(&value, "%Y-%m-%d %H:%M:%S%.6f")
        .map_err(|_| bad("invalid DATE_FORMAT datetime"))?;
    let mut result = String::new();
    // Keep formatting below the string expression/label owner in the DAG.
    let mut append = |part: &str| -> Result<()> {
        if result
            .len()
            .checked_add(part.len())
            .is_none_or(|n| n > MAX_RESULT)
        {
            return Err(Error::resource("DATE_FORMAT result exceeds 4 MiB"));
        }
        result.push_str(part);
        Ok(())
    };
    let mut chars = format.chars();
    while let Some(ch) = chars.next() {
        if ch != '%' {
            append(ch.encode_utf8(&mut [0; 4]))?;
            continue;
        }
        let Some(ch) = chars.next() else { break };
        let pattern = match ch {
            'b' => "%b",
            'M' => "%B",
            'm' => "%m",
            'c' => "%-m",
            'd' => "%d",
            'e' => "%-d",
            'f' => "%6f",
            'j' => "%j",
            'H' => "%H",
            'k' => "%-H",
            'h' | 'I' => "%I",
            'i' => "%M",
            'l' => "%-I",
            'p' => "%p",
            'r' => "%I:%M:%S %p",
            'S' | 's' => "%S",
            'T' => "%H:%M:%S",
            'a' => "%a",
            'W' => "%A",
            'w' => "%w",
            'Y' => "%Y",
            'y' => "%y",
            'U' | 'u' | 'V' | 'v' | 'X' | 'x' => {
                return Err(Error::unsupported(
                    "DATE_FORMAT week formats are not implemented",
                ));
            }
            'D' => {
                let day = date.day();
                let suffix = match day {
                    1 | 21 | 31 => "st",
                    2 | 22 => "nd",
                    3 | 23 => "rd",
                    _ => "th",
                };
                append(&format!("{day}{suffix}"))?;
                continue;
            }
            ch => {
                // MO emits unknown pattern characters literally, and drops a
                // trailing percent sign. This differs from chrono's grammar.
                append(ch.encode_utf8(&mut [0; 4]))?;
                continue;
            }
        };
        append(&date.format(pattern).to_string())?;
    }
    Ok(Cell::Text(result))
}

fn format_kind(format: &str) -> Kind {
    let mut date = false;
    let mut time = false;
    let mut chars = format.chars();
    while let Some(c) = chars.next() {
        if c == '%' {
            let Some(token) = chars.next() else {
                return Kind::DateTime(6);
            };
            date |= matches!(token, 'y' | 'Y' | 'm' | 'M' | 'c' | 'b' | 'D' | 'd' | 'e');
            time |= matches!(
                token,
                'h' | 'H' | 'i' | 'I' | 's' | 'S' | 'k' | 'l' | 'f' | 'r' | 'T'
            );
        }
    }
    match (date, time) {
        (true, false) => Kind::Date,
        (false, true) => Kind::Time(6),
        _ => Kind::DateTime(6),
    }
}

pub(crate) fn from_unix(value: Cell, zone: &crate::time_zone::TimeZone) -> Result<Cell> {
    let parts = match value {
        Cell::Null => return Ok(Cell::Null),
        Cell::Int(value) if (0..=32_536_771_199).contains(&value) => Some((value, 0)),
        Cell::UInt(value) if value <= 32_536_771_199 => Some((value as i64, 0)),
        Cell::Int(_) | Cell::UInt(_) => None,
        Cell::Decimal(value) => crate::decimal::unix_time_parts(&value)?,
        Cell::Float(value) if value.is_finite() && (0.0..=32_536_771_199.0).contains(&value) => {
            Some((value as i64, ((value.fract() * 1e9) as u32) / 1000))
        }
        Cell::Float(_) => None,
        _ => {
            return Err(Error::unsupported(
                "FROM_UNIXTIME input type is not implemented",
            ));
        }
    };
    let Some((seconds, micros)) = parts else {
        return Ok(Cell::Null);
    };
    let utc = chrono::DateTime::from_timestamp(seconds, micros * 1000)
        .ok_or_else(|| bad("invalid UNIX timestamp"))?;
    let local = zone.local_from_utc(utc.naive_utc());
    if !(1..=9999).contains(&local.year()) {
        return Ok(Cell::Null);
    }
    Ok(Cell::DateTime(
        local.format("%Y-%m-%d %H:%M:%S%.6f").to_string(),
    ))
}

#[derive(Default)]
struct Parts {
    year: i32,
    month: u32,
    day: u32,
    hour: u32,
    minute: u32,
    second: u32,
    micro: u32,
    hour12: bool,
    hour24: bool,
    pm: Option<bool>,
}

fn digits(input: &mut &str, limit: usize) -> Option<(u32, usize)> {
    let count = input
        .bytes()
        .take(limit)
        .take_while(u8::is_ascii_digit)
        .count();
    if count == 0 {
        return None;
    }
    let value = input[..count].parse().ok()?;
    *input = &input[count..];
    Some((value, count))
}

impl Parts {
    fn parse(&mut self, input: &mut &str, format: &str) -> Option<()> {
        let mut chars = format.chars();
        while let Some(c) = chars.next() {
            if c.is_whitespace() {
                continue;
            }
            *input = input.trim_start();
            let token = if c == '%' { Some(chars.next()?) } else { None };
            if input.is_empty() {
                break;
            }
            match token {
                Some('Y' | 'y') => {
                    let (year, count) = digits(input, if token == Some('Y') { 4 } else { 2 })?;
                    self.year = if count <= 2 {
                        if year <= 69 { year + 2000 } else { year + 1900 }
                    } else {
                        year
                    } as i32;
                }
                Some('m' | 'c') => {
                    self.month = digits(input, 2)?.0;
                    if self.month > 12 {
                        return None;
                    }
                }
                Some('d' | 'e') => {
                    self.day = digits(input, 2)?.0;
                    if self.day > 31 {
                        return None;
                    }
                }
                Some('H' | 'k' | 'h' | 'I' | 'l') => {
                    self.hour = digits(input, 2)?.0;
                    if matches!(token, Some('h' | 'I' | 'l')) {
                        if !(1..=12).contains(&self.hour) {
                            return None;
                        }
                        self.hour12 = true;
                    } else {
                        self.hour24 = true;
                        if self.hour > 23 {
                            return None;
                        }
                    }
                }
                Some('i') => {
                    self.minute = digits(input, 2)?.0;
                    if self.minute > 59 {
                        return None;
                    }
                }
                Some('s' | 'S') => {
                    self.second = digits(input, 2)?.0;
                    if self.second > 59 {
                        return None;
                    }
                }
                Some('f') => {
                    let (value, count) = digits(input, 6).unwrap_or((0, 0));
                    self.micro = value * 10u32.pow((6 - count) as u32);
                }
                Some('p') => {
                    let prefix = input.get(..2)?;
                    self.pm = Some(if prefix.eq_ignore_ascii_case("AM") {
                        false
                    } else if prefix.eq_ignore_ascii_case("PM") {
                        true
                    } else {
                        return None;
                    });
                    *input = &input[2..];
                }
                Some('b' | 'M') => {
                    const MONTHS: [&str; 12] = [
                        "January",
                        "February",
                        "March",
                        "April",
                        "May",
                        "June",
                        "July",
                        "August",
                        "September",
                        "October",
                        "November",
                        "December",
                    ];
                    let (index, month) = MONTHS.iter().enumerate().find(|(_, month)| {
                        let name = if token == Some('b') {
                            &month[..3]
                        } else {
                            month
                        };
                        input
                            .get(..name.len())
                            .is_some_and(|prefix| prefix.eq_ignore_ascii_case(name))
                    })?;
                    self.month = index as u32 + 1;
                    *input = &input[if token == Some('b') { 3 } else { month.len() }..];
                }
                Some('T') => {
                    let hour24 = self.hour24;
                    self.parse(input, "%H:%i:%s")?;
                    self.hour24 = hour24;
                }
                Some('r') => {
                    // MO's compound time token updates fields, not the outer
                    // %h/%H/%p context used by checkMysqlTime.
                    let saved = (self.hour12, self.hour24, self.pm);
                    self.hour12 = false;
                    self.hour24 = false;
                    self.pm = None;
                    self.parse(input, "%h:%i:%s %p")?;
                    self.hour %= 12;
                    if self.pm == Some(true) {
                        self.hour += 12;
                    }
                    (self.hour12, self.hour24, self.pm) = saved;
                }
                Some('j') => {
                    if digits(input, 3)?.0 == 0 {
                        return None;
                    }
                }
                Some('#' | '@' | '.') => {
                    *input = input.trim_start_matches(|ch: char| match token {
                        Some('#') => ch.is_numeric(),
                        Some('@') => ch.is_alphabetic(),
                        _ => matches!(
                            unicode_general_category::get_general_category(ch),
                            unicode_general_category::GeneralCategory::ConnectorPunctuation
                                | unicode_general_category::GeneralCategory::DashPunctuation
                                | unicode_general_category::GeneralCategory::OpenPunctuation
                                | unicode_general_category::GeneralCategory::ClosePunctuation
                                | unicode_general_category::GeneralCategory::InitialPunctuation
                                | unicode_general_category::GeneralCategory::FinalPunctuation
                                | unicode_general_category::GeneralCategory::OtherPunctuation
                        ),
                    });
                }
                Some(token) => {
                    *input = input.strip_prefix(&format!("%{token}"))?;
                }
                None => {
                    *input = input.strip_prefix(c)?;
                }
            }
        }
        Some(())
    }
}

pub(crate) fn parse(value: Cell, format: Cell, kind: &Kind) -> Result<Cell> {
    if value == Cell::Null || format == Cell::Null {
        return Ok(Cell::Null);
    }
    let (Cell::Text(value), Cell::Text(format)) = (value, format) else {
        return Err(Error::unsupported(
            "date parsing input type is not implemented",
        ));
    };
    let mut parts = Parts::default();
    if parts.parse(&mut value.as_str(), &format).is_none() {
        return Ok(Cell::Null);
    }
    if let Some(pm) = parts.pm {
        if parts.hour24 || parts.hour == 0 {
            return Ok(Cell::Null);
        }
        parts.hour = parts.hour % 12 + if pm { 12 } else { 0 };
    } else if parts.hour12 && parts.hour == 12 {
        parts.hour = 0;
    }
    let Some(time) =
        NaiveTime::from_hms_micro_opt(parts.hour, parts.minute, parts.second, parts.micro)
    else {
        return Ok(Cell::Null);
    };
    if matches!(kind, Kind::Time(_)) {
        return Ok(Cell::Time(
            (i64::from(parts.hour) * 3600 + i64::from(parts.minute) * 60 + i64::from(parts.second))
                * 1_000_000
                + i64::from(parts.micro),
        ));
    }
    if !(1..=9999).contains(&parts.year) {
        return Ok(Cell::Null);
    }
    let Some(date) = NaiveDate::from_ymd_opt(parts.year, parts.month, parts.day) else {
        return Ok(Cell::Null);
    };
    Ok(if *kind == Kind::Date {
        Cell::Date(date.format("%Y-%m-%d").to_string())
    } else {
        Cell::DateTime(
            date.and_time(time)
                .format("%Y-%m-%d %H:%M:%S%.6f")
                .to_string(),
        )
    })
}
