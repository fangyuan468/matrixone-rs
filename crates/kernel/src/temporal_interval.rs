//! MO interval units, calendar arithmetic and temporal differences.
//!
//! The row engine keeps DATETIME as a canonical naive calendar value and
//! TIMESTAMP as UTC. Only this module's TIMESTAMP boundary crosses the session
//! zone; all interval normalization and calendar arithmetic stay shared.
use crate::{context::EvalContext, time_zone::TimeZone, types::storage, types::*};
use chrono::{DateTime, Datelike, Days, NaiveDate, NaiveDateTime};
use sqlparser::ast::{
    BinaryOperator, DateTimeField, Expr, Function, FunctionArg, FunctionArgExpr, FunctionArguments,
    Interval, Value,
};
use std::time::SystemTime;

const MICROS: i128 = 1_000_000;
const MINUTE: i128 = 60 * MICROS;
const HOUR: i128 = 60 * MINUTE;
const DAY: i128 = 24 * HOUR;
const WEEK: i128 = 7 * DAY;
const MAX_TIME_MICROS: i64 = (2_562_047_787_i64 * 3600 + 3599) * 1_000_000 + 999_999;
const MAX_TIME_DIFF_MICROS: i64 = MAX_TIME_MICROS - 999_999;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Unit {
    Microsecond,
    Second,
    Minute,
    Hour,
    Day,
    Week,
    Month,
    Quarter,
    Year,
    SecondMicrosecond,
    MinuteMicrosecond,
    MinuteSecond,
    HourMicrosecond,
    HourSecond,
    HourMinute,
    DayMicrosecond,
    DaySecond,
    DayMinute,
    DayHour,
    YearMonth,
}

impl Unit {
    fn parse(value: &str) -> Option<Self> {
        Some(match value.to_ascii_lowercase().as_str() {
            "microsecond" => Self::Microsecond,
            "second" => Self::Second,
            "minute" => Self::Minute,
            "hour" => Self::Hour,
            "day" => Self::Day,
            "week" => Self::Week,
            "month" => Self::Month,
            "quarter" => Self::Quarter,
            "year" => Self::Year,
            "second_microsecond" => Self::SecondMicrosecond,
            "minute_microsecond" => Self::MinuteMicrosecond,
            "minute_second" => Self::MinuteSecond,
            "hour_microsecond" => Self::HourMicrosecond,
            "hour_second" => Self::HourSecond,
            "hour_minute" => Self::HourMinute,
            "day_microsecond" => Self::DayMicrosecond,
            "day_second" => Self::DaySecond,
            "day_minute" => Self::DayMinute,
            "day_hour" => Self::DayHour,
            "year_month" => Self::YearMonth,
            _ => return None,
        })
    }

    fn simple(self) -> bool {
        matches!(
            self,
            Self::Microsecond
                | Self::Second
                | Self::Minute
                | Self::Hour
                | Self::Day
                | Self::Week
                | Self::Month
                | Self::Quarter
                | Self::Year
        )
    }

    fn normalized(self) -> Self {
        match self {
            Self::SecondMicrosecond
            | Self::MinuteMicrosecond
            | Self::HourMicrosecond
            | Self::DayMicrosecond => Self::Microsecond,
            Self::MinuteSecond | Self::HourSecond | Self::DaySecond => Self::Second,
            Self::HourMinute | Self::DayMinute => Self::Minute,
            Self::DayHour => Self::Hour,
            Self::YearMonth => Self::Month,
            simple => simple,
        }
    }

    fn calendar_date(self) -> bool {
        matches!(
            self,
            Self::Day | Self::Week | Self::Month | Self::Quarter | Self::Year
        )
    }

    fn clock(self) -> bool {
        matches!(
            self,
            Self::Microsecond | Self::Second | Self::Minute | Self::Hour
        )
    }

    fn micros(self) -> Option<i128> {
        match self {
            Self::Microsecond => Some(1),
            Self::Second => Some(MICROS),
            Self::Minute => Some(MINUTE),
            Self::Hour => Some(HOUR),
            Self::Day => Some(DAY),
            Self::Week => Some(WEEK),
            Self::Month | Self::Quarter | Self::Year | Self::YearMonth => None,
            // Non-string compound amounts reach AddInterval unchanged in MO.
            _ => Some(1),
        }
    }

    fn months(self) -> Option<i128> {
        match self {
            Self::Month | Self::YearMonth => Some(1),
            Self::Quarter => Some(3),
            Self::Year => Some(12),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug)]
struct NormalizedInterval {
    amount: i128,
    unit: Unit,
}

fn invalid_unit() -> Error {
    Error::new(20203, "HY000", "invalid argument time_stamp_unit")
}

fn unparenthesized(mut expr: &Expr) -> &Expr {
    while let Expr::Nested(inner) = expr {
        expr = inner;
    }
    expr
}

fn unit_expr(expr: &Expr) -> Result<Unit> {
    let name = match unparenthesized(expr) {
        Expr::Identifier(name) => &name.value,
        Expr::Value(Value::SingleQuotedString(name) | Value::DoubleQuotedString(name)) => name,
        _ => return Err(invalid_unit()),
    };
    Unit::parse(name).ok_or_else(invalid_unit)
}

fn interval_parts(expr: &Expr) -> Result<(&Expr, Unit)> {
    let Expr::Interval(Interval {
        value,
        leading_field: Some(field),
        leading_precision: None,
        last_field: None,
        fractional_seconds_precision: None,
    }) = unparenthesized(expr)
    else {
        return Err(Error::unsupported(
            "INTERVAL requires one value and one unit",
        ));
    };
    let unit = Unit::parse(&match field {
        DateTimeField::Custom(name) => name.value.clone(),
        _ => field.to_string(),
    })
    .ok_or_else(invalid_unit)?;
    Ok((value, unit))
}

pub(crate) fn is_interval(expr: &Expr) -> bool {
    matches!(unparenthesized(expr), Expr::Interval(_))
}

// parseInts deliberately extracts digit runs instead of using SQL's usual
// numeric grammar. A leading minus negates every component.
fn normalize_string(text: &str, unit: Unit) -> Option<NormalizedInterval> {
    let mut values = Vec::<i128>::new();
    let mut current: Option<usize> = None;
    let mut trailing_digits = 0usize;
    for byte in text.bytes() {
        if byte.is_ascii_digit() {
            let index = *current.get_or_insert_with(|| {
                values.push(0);
                values.len() - 1
            });
            values[index] = values[index]
                .checked_mul(10)?
                .checked_add(i128::from(byte - b'0'))?;
            trailing_digits = trailing_digits.checked_add(1)?;
        } else {
            current = None;
            trailing_digits = 0;
        }
    }

    let width = match unit {
        Unit::SecondMicrosecond
        | Unit::MinuteSecond
        | Unit::HourMinute
        | Unit::DayHour
        | Unit::YearMonth => 2,
        Unit::MinuteMicrosecond | Unit::HourSecond | Unit::DayMinute => 3,
        Unit::HourMicrosecond | Unit::DaySecond => 4,
        Unit::DayMicrosecond => 5,
        _ => 1,
    };
    let microcomposite = matches!(
        unit,
        Unit::SecondMicrosecond
            | Unit::MinuteMicrosecond
            | Unit::HourMicrosecond
            | Unit::DayMicrosecond
    );
    if values.len() > width {
        return None;
    }
    if microcomposite && !values.is_empty() {
        let digits = if values.len() < width {
            text.bytes().rev().take_while(u8::is_ascii_digit).count()
        } else {
            trailing_digits
        };
        let last = values.last_mut()?;
        *last = if digits <= 6 {
            last.checked_mul(10i128.checked_pow(6 - digits as u32)?)?
        } else {
            0
        };
    }

    if values.len() < width && width > 1 {
        let mut padded = vec![0; width];
        if microcomposite && values.len() <= 2 {
            let start = width - values.len();
            padded[start..].copy_from_slice(&values);
        } else {
            padded[width - values.len()..].copy_from_slice(&values);
        }
        values = padded;
    }
    if text.trim_start().starts_with('-') {
        for value in &mut values {
            *value = value.checked_neg()?;
        }
    }
    if values.len() != width {
        return None;
    }

    let combine = |multipliers: &[i128]| -> Option<i128> {
        values
            .iter()
            .zip(multipliers)
            .try_fold(0i128, |total, (value, multiplier)| {
                total.checked_add(value.checked_mul(*multiplier)?)
            })
    };
    let (amount, unit) = match unit {
        Unit::SecondMicrosecond => (combine(&[MICROS, 1])?, Unit::Microsecond),
        Unit::MinuteMicrosecond => (combine(&[60 * MICROS, MICROS, 1])?, Unit::Microsecond),
        Unit::MinuteSecond => (combine(&[60, 1])?, Unit::Second),
        Unit::HourMicrosecond => (combine(&[HOUR, MINUTE, MICROS, 1])?, Unit::Microsecond),
        Unit::HourSecond => (combine(&[3600, 60, 1])?, Unit::Second),
        Unit::HourMinute => (combine(&[60, 1])?, Unit::Minute),
        Unit::DayMicrosecond => (combine(&[DAY, HOUR, MINUTE, MICROS, 1])?, Unit::Microsecond),
        Unit::DaySecond => (combine(&[86400, 3600, 60, 1])?, Unit::Second),
        Unit::DayMinute => (combine(&[1440, 60, 1])?, Unit::Minute),
        Unit::DayHour => (combine(&[24, 1])?, Unit::Hour),
        Unit::YearMonth => (combine(&[12, 1])?, Unit::Month),
        simple => (values[0], simple),
    };
    Some(NormalizedInterval { amount, unit })
}

fn numeric_literal(expr: &Expr) -> Option<f64> {
    match expr {
        Expr::Nested(inner) => numeric_literal(inner),
        Expr::Value(Value::Number(value, _)) if value.contains(['.', 'e', 'E']) => {
            value.parse().ok()
        }
        Expr::UnaryOp { op, expr } => {
            let value = numeric_literal(expr)?;
            match op {
                sqlparser::ast::UnaryOperator::Plus => Some(value),
                sqlparser::ast::UnaryOperator::Minus => Some(-value),
                _ => None,
            }
        }
        _ => None,
    }
}

fn integer_value(value: Cell) -> Option<i128> {
    match value {
        Cell::Int(value) => Some(i128::from(value)),
        Cell::UInt(value) => Some(i128::from(value)),
        Cell::Float(value)
            if value.is_finite() && value >= i64::MIN as f64 && value <= i64::MAX as f64 =>
        {
            Some((value as i64).into())
        }
        Cell::Decimal(value) | Cell::Text(value) => value
            .trim()
            .parse::<bigdecimal::BigDecimal>()
            .ok()?
            .to_string()
            .split('.')
            .next()?
            .parse::<i128>()
            .ok(),
        Cell::Null => None,
        _ => None,
    }
}

fn normalize_interval(expr: &Expr, unit: Unit, value: Cell) -> Option<NormalizedInterval> {
    if value == Cell::Null {
        return None;
    }
    if let Cell::Text(text) = value {
        return normalize_string(&text, unit);
    }
    if matches!(unit, Unit::Second | Unit::Minute | Unit::Hour | Unit::Day)
        && let Some(value) = numeric_literal(expr)
        && value.is_finite()
    {
        let factor = unit.micros()? as f64;
        let rounded = (value * factor).round();
        if rounded >= i64::MIN as f64 && rounded <= i64::MAX as f64 {
            return Some(NormalizedInterval {
                amount: (rounded as i64).into(),
                unit: Unit::Microsecond,
            });
        }
        return None;
    }
    Some(NormalizedInterval {
        amount: integer_value(value)?,
        unit,
    })
}

fn naive(value: &str) -> Result<NaiveDateTime> {
    NaiveDateTime::parse_from_str(value, "%Y-%m-%d %H:%M:%S%.6f")
        .map_err(|_| storage("invalid canonical temporal value"))
}

fn invalid_datetime(value: &str) -> Error {
    Error::new(
        20301,
        "HY000",
        format!("invalid input: invalid datetime value {value}"),
    )
}

fn datetime_text(value: &str) -> Option<NaiveDateTime> {
    naive(&crate::datetime::parse(value, 6)?).ok()
}

fn temporal_value(value: Cell, zone: &TimeZone) -> Result<Option<NaiveDateTime>> {
    match value {
        Cell::Null => Ok(None),
        Cell::Date(value) => Ok(crate::date::parse(&value)
            .and_then(|value| NaiveDate::parse_from_str(&value, "%Y-%m-%d").ok())
            .map(|value| value.and_hms_opt(0, 0, 0).unwrap())),
        Cell::DateTime(value) => naive(&value).map(Some),
        Cell::Timestamp(value) => {
            let local = crate::timestamp::display(&value, zone)?;
            naive(&local).map(Some)
        }
        Cell::Text(value) => Ok(datetime_text(&value)),
        Cell::Int(value) => Ok(datetime_text(&value.to_string())),
        Cell::UInt(value) => Ok(datetime_text(&value.to_string())),
        _ => Err(Error::unsupported(
            "temporal conversion for this value is not implemented",
        )),
    }
}

fn add_datetime(value: NaiveDateTime, interval: NormalizedInterval) -> Option<NaiveDateTime> {
    if let Some(months) = interval.unit.months() {
        let months = months.checked_mul(interval.amount)?;
        let current = i128::from(value.year())
            .checked_mul(12)?
            .checked_add(i128::from(value.month0()))?;
        let target = current.checked_add(months)?;
        let year = target.div_euclid(12);
        if !(1..=9999).contains(&year) {
            return None;
        }
        let month = target.rem_euclid(12) as u32 + 1;
        let first = NaiveDate::from_ymd_opt(year as i32, month, 1)?;
        let last = first
            .checked_add_days(Days::new(31))?
            .with_day(1)?
            .checked_sub_days(Days::new(1))?;
        let day = value.day().min(last.day());
        return NaiveDate::from_ymd_opt(year as i32, month, day)
            .map(|date| date.and_time(value.time()));
    }
    let delta = interval.unit.micros()?.checked_mul(interval.amount)?;
    let current = i128::from(value.and_utc().timestamp_micros());
    let target = current.checked_add(delta)?;
    let target = i64::try_from(target).ok()?;
    let result = DateTime::from_timestamp_micros(target)?.naive_utc();
    (1..=9999).contains(&result.year()).then_some(result)
}

fn canonical(value: NaiveDateTime) -> String {
    value.format("%Y-%m-%d %H:%M:%S%.6f").to_string()
}

fn format_datetime(value: NaiveDateTime, scale: usize) -> String {
    let mut result = value.format("%Y-%m-%d %H:%M:%S").to_string();
    if scale > 0 {
        result.push('.');
        result.push_str(&format!("{:06}", value.and_utc().timestamp_subsec_micros())[..scale]);
    }
    result
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum AddStyle {
    DateAdd,
    TimestampAdd,
}

fn add_kind(input: &Kind, unit: Unit, text_amount: bool) -> Result<Kind> {
    let unit = if text_amount { unit.normalized() } else { unit };
    match input {
        Kind::Date if unit.calendar_date() => Ok(Kind::Date),
        Kind::Date => Ok(Kind::DateTime(if unit == Unit::Microsecond {
            6
        } else {
            0
        })),
        Kind::DateTime(scale) => Ok(Kind::DateTime(if unit == Unit::Microsecond {
            6
        } else {
            *scale
        })),
        Kind::Timestamp(scale) => Ok(Kind::Timestamp(if unit == Unit::Microsecond {
            6
        } else {
            *scale
        })),
        Kind::Time(scale) => Ok(Kind::Time(if unit == Unit::Microsecond {
            6
        } else {
            *scale
        })),
        kind if kind.is_text() || kind.is_number() => Ok(Kind::Varchar(65535)),
        _ => Err(Error::unsupported(
            "DATE_ADD requires a temporal, string or numeric input",
        )),
    }
}

fn add_cell(
    value: Cell,
    input: &Kind,
    interval: Option<NormalizedInterval>,
    style: AddStyle,
    zone: &TimeZone,
) -> Result<Cell> {
    let Some(interval) = interval else {
        return Ok(Cell::Null);
    };
    if value == Cell::Null {
        return Ok(Cell::Null);
    }
    if let Cell::Time(start) = value {
        if !interval.unit.clock() {
            return Err(Error::unsupported(
                "calendar-month arithmetic on TIME is not implemented",
            ));
        }
        let delta = interval
            .unit
            .micros()
            .and_then(|factor| factor.checked_mul(interval.amount))
            .and_then(|delta| i64::try_from(delta).ok())
            .and_then(|delta| start.checked_add(delta));
        return match delta {
            Some(value) if value.unsigned_abs() <= MAX_TIME_MICROS as u64 => Ok(Cell::Time(value)),
            _ => Err(Error::new(22003, "HY000", "time value out of range")),
        };
    }

    let original = match &value {
        Cell::Text(value) | Cell::DateTime(value) | Cell::Timestamp(value) | Cell::Date(value) => {
            value.clone()
        }
        Cell::Int(value) => value.to_string(),
        Cell::UInt(value) => value.to_string(),
        _ => String::new(),
    };
    let is_timestamp = matches!(value, Cell::Timestamp(_));
    let is_date = matches!(value, Cell::Date(_));
    let parsed = match temporal_value(value, zone)? {
        Some(value) => value,
        None if input.is_text()
            && crate::time::assignment(Cell::Text(original.clone()), 6).is_ok() =>
        {
            return Ok(Cell::Null);
        }
        None if input.is_text() || input.is_number() => return Err(invalid_datetime(&original)),
        None => return Ok(Cell::Null),
    };
    let Some(result) = add_datetime(parsed, interval) else {
        return Ok(Cell::Null);
    };

    if is_timestamp {
        let utc = zone.to_utc(result)?;
        if !(1..=9999).contains(&utc.year()) {
            return Ok(Cell::Null);
        }
        return Ok(Cell::Timestamp(canonical(utc)));
    }
    if is_date {
        let date = result.date().format("%Y-%m-%d").to_string();
        return if interval.unit.calendar_date() {
            Ok(Cell::Date(date))
        } else {
            Ok(Cell::DateTime(canonical(result)))
        };
    }
    if matches!(input, Kind::DateTime(_)) {
        return Ok(Cell::DateTime(canonical(result)));
    }

    let compact_with_time = original.len() >= 14 && original.bytes().all(|b| b.is_ascii_digit());
    let has_time = original.contains([' ', ':']) || compact_with_time;
    let scale = match style {
        AddStyle::DateAdd if original.contains('.') || interval.unit == Unit::Microsecond => 6,
        AddStyle::TimestampAdd
            if interval.unit == Unit::Microsecond
                && result.and_utc().timestamp_subsec_micros() != 0 =>
        {
            6
        }
        _ => 0,
    };
    if !has_time && !interval.unit.clock() {
        Ok(Cell::Text(result.date().format("%Y-%m-%d").to_string()))
    } else {
        Ok(Cell::Text(format_datetime(result, scale)))
    }
}

pub(crate) fn supports(name: &str) -> bool {
    matches!(
        name,
        "date_add"
            | "date_sub"
            | "adddate"
            | "subdate"
            | "timestampadd"
            | "timestampdiff"
            | "datediff"
            | "timediff"
            | "now"
            | "current_timestamp"
            | "localtime"
            | "localtimestamp"
    )
}

// The aggregate visitor treats every remaining identifier as a column. Preserve
// a valid unit marker as a value before it descends into TIMESTAMPADD/DIFF.
pub(crate) fn normalize_unit_argument(function: &mut Function) {
    if !matches!(
        function.name.to_string().to_ascii_lowercase().as_str(),
        "timestampadd" | "timestampdiff"
    ) {
        return;
    }
    let FunctionArguments::List(arguments) = &mut function.args else {
        return;
    };
    let Some(FunctionArg::Unnamed(FunctionArgExpr::Expr(expr))) = arguments.args.first_mut() else {
        return;
    };
    let Expr::Identifier(unit) = expr else {
        return;
    };
    if unit.quote_style.is_none() && Unit::parse(&unit.value).is_some_and(|unit| unit.simple()) {
        *expr = Expr::Value(Value::SingleQuotedString(unit.value.clone()));
    }
}

fn validate_scale<F>(values: &[&Expr], mut validate: F) -> Result<Kind>
where
    F: FnMut(&Expr) -> Result<Kind>,
{
    let scale = match values {
        [] => 6,
        [value] => {
            validate(value)?;
            crate::decimal::literal(value)
                .and_then(|value| value.parse::<i64>().ok())
                .ok_or_else(|| Error::unsupported("NOW precision must be an integer literal"))?
        }
        _ => {
            return Err(Error::unsupported(
                "NOW accepts at most one precision argument",
            ));
        }
    };
    if !(0..=6).contains(&scale) {
        return Err(Error::new(
            20205,
            "42000",
            format!("Too-big precision {scale} specified for 'now'. Maximum is 6."),
        ));
    }
    Ok(Kind::Timestamp(scale as usize))
}

pub(crate) fn validate_function<F>(name: &str, values: &[&Expr], mut validate: F) -> Result<Kind>
where
    F: FnMut(&Expr) -> Result<Kind>,
{
    match name {
        "now" | "current_timestamp" | "localtime" | "localtimestamp" => {
            validate_scale(values, validate)
        }
        "date_add" | "date_sub" | "adddate" | "subdate" => {
            if values.len() != 2 {
                return Err(Error::unsupported(
                    "DATE_ADD requires a temporal value and an interval",
                ));
            }
            if matches!(unparenthesized(values[1]), Expr::Value(Value::Null)) {
                return Err(bad(
                    "SQL syntax error: You have an error in your SQL syntax; check the manual that corresponds to your MySQL server version for the right syntax to use near 'null)' at line 1",
                ));
            }
            let input = validate(values[0])?;
            let (amount, unit) = if is_interval(values[1]) {
                let (value, unit) = interval_parts(values[1])?;
                (validate(value)?, unit)
            } else {
                (validate(values[1])?, Unit::Day)
            };
            add_kind(&input, unit, amount.is_text())
        }
        "timestampadd" => {
            if values.len() != 3 || !unit_expr(values[0])?.simple() {
                return Err(Error::unsupported(
                    "TIMESTAMPADD requires a simple unit, an integer interval and a temporal value",
                ));
            }
            validate(values[1])?;
            let input = validate(values[2])?;
            add_kind(&input, unit_expr(values[0])?, false)
        }
        "timestampdiff" => {
            if values.len() != 3 || !unit_expr(values[0])?.simple() {
                return Err(Error::unsupported(
                    "TIMESTAMPDIFF requires a simple unit and two temporal values",
                ));
            }
            validate(values[1])?;
            validate(values[2])?;
            Ok(Kind::Int)
        }
        "datediff" => {
            if values.len() != 2 {
                return Err(Error::unsupported("DATEDIFF requires two arguments"));
            }
            validate(values[0])?;
            validate(values[1])?;
            Ok(Kind::Int)
        }
        "timediff" => {
            if values.len() != 2 {
                return Err(Error::unsupported("TIMEDIFF requires two arguments"));
            }
            let left = validate(values[0])?;
            let right = validate(values[1])?;
            let scale = match (&left, &right) {
                (Kind::Time(scale), _) | (_, Kind::Time(scale)) => *scale,
                (Kind::DateTime(scale), _) | (_, Kind::DateTime(scale)) => *scale,
                (Kind::Timestamp(scale), _) | (_, Kind::Timestamp(scale)) => *scale,
                _ => 6,
            };
            Ok(Kind::Time(scale))
        }
        _ => unreachable!("unsupported temporal interval function"),
    }
}

fn evaluate_add<F, B>(
    name: &str,
    values: &[&Expr],
    context: EvalContext<'_>,
    evaluate: &mut F,
    validate: &mut B,
) -> Result<Cell>
where
    F: FnMut(&Expr) -> Result<Cell>,
    B: FnMut(&Expr) -> Result<Kind>,
{
    let (unit_expr_value, interval_expr, input_expr, style) = if name == "timestampadd" {
        (
            Some(values[0]),
            values[1],
            values[2],
            AddStyle::TimestampAdd,
        )
    } else {
        (None, values[1], values[0], AddStyle::DateAdd)
    };
    let input_kind = validate(input_expr)?;
    let (amount_expr, unit) = if let Some(unit) = unit_expr_value {
        (interval_expr, unit_expr(unit)?)
    } else if is_interval(interval_expr) {
        interval_parts(interval_expr)?
    } else {
        (interval_expr, Unit::Day)
    };
    let amount = evaluate(amount_expr)?;
    let interval = normalize_interval(amount_expr, unit, amount);
    let input = evaluate(input_expr)?;
    add_cell(input, &input_kind, interval, style, context.time_zone)
}

fn timestamp_diff(unit: Unit, first: NaiveDateTime, second: NaiveDateTime) -> Result<i64> {
    let micros = i128::from(second.and_utc().timestamp_micros())
        - i128::from(first.and_utc().timestamp_micros());
    let months = || {
        let day = i64::from(second.day()) - i64::from(first.day());
        let months = (i64::from(second.year()) - i64::from(first.year())) * 12
            + i64::from(second.month())
            - i64::from(first.month());
        if day >= 0 { months } else { months - 1 }
    };
    let value = match unit {
        Unit::Microsecond => micros,
        Unit::Second => micros / MICROS,
        Unit::Minute => micros / MINUTE,
        Unit::Hour => micros / HOUR,
        Unit::Day => micros / DAY,
        Unit::Week => micros / WEEK,
        Unit::Month => months().into(),
        Unit::Quarter => (months() / 3).into(),
        Unit::Year => (months() / 12).into(),
        _ => return Err(invalid_unit()),
    };
    i64::try_from(value).map_err(|_| bad("TIMESTAMPDIFF result out of range"))
}

fn date_diff(first: NaiveDateTime, second: NaiveDateTime) -> i64 {
    (first.date() - second.date()).num_days()
}

fn saturating_time_diff(difference: i128) -> i64 {
    if difference > i128::from(MAX_TIME_MICROS) {
        MAX_TIME_DIFF_MICROS
    } else if difference < -i128::from(MAX_TIME_MICROS) {
        -MAX_TIME_DIFF_MICROS
    } else {
        difference as i64
    }
}

fn time_diff_value(first: Cell, second: Cell, zone: &TimeZone, now: SystemTime) -> Result<Cell> {
    if first == Cell::Null || second == Cell::Null {
        return Ok(Cell::Null);
    }
    if let (Cell::Time(first), Cell::Time(second)) = (&first, &second) {
        return Ok(Cell::Time(saturating_time_diff(
            i128::from(*first) - i128::from(*second),
        )));
    }
    let Cell::DateTime(today) = crate::temporal_conversion::utc_timestamp(now, 6)? else {
        unreachable!()
    };
    let today = naive(&today)?.date().and_hms_opt(0, 0, 0).unwrap();
    let value = |value: Cell| -> Result<Option<NaiveDateTime>> {
        let time = match &value {
            Cell::Time(value) => Some(*value),
            Cell::Text(text) if datetime_text(text).is_none() => {
                match crate::time::assignment(value.clone(), 6) {
                    Ok(Cell::Time(value)) => Some(value),
                    _ => None,
                }
            }
            _ => None,
        };
        if let Some(time) = time {
            let micros = i128::from(today.and_utc().timestamp_micros()) + i128::from(time);
            let micros = i64::try_from(micros).map_err(|_| bad("TIMEDIFF result out of range"))?;
            return Ok(DateTime::from_timestamp_micros(micros).map(|value| value.naive_utc()));
        }
        temporal_value(value, zone)
    };
    let first = value(first)?;
    let second = value(second)?;
    let (Some(first), Some(second)) = (first, second) else {
        return Ok(Cell::Null);
    };
    let difference = i128::from(first.and_utc().timestamp_micros())
        - i128::from(second.and_utc().timestamp_micros());
    Ok(Cell::Time(saturating_time_diff(difference)))
}

fn current_timestamp(now: SystemTime, scale: usize) -> Result<Cell> {
    let Cell::DateTime(utc) = crate::temporal_conversion::utc_timestamp(now, scale)? else {
        unreachable!()
    };
    Ok(Cell::Timestamp(utc))
}

pub(crate) fn evaluate_function<F, B>(
    name: &str,
    values: &[&Expr],
    context: EvalContext<'_>,
    mut evaluate: F,
    mut validate: B,
) -> Result<Cell>
where
    F: FnMut(&Expr) -> Result<Cell>,
    B: FnMut(&Expr) -> Result<Kind>,
{
    match name {
        "date_add" | "adddate" => {
            evaluate_add("date_add", values, context, &mut evaluate, &mut validate)
        }
        "date_sub" | "subdate" => {
            let (amount_expr, unit) = if is_interval(values[1]) {
                interval_parts(values[1])?
            } else {
                (values[1], Unit::Day)
            };
            let input = validate(values[0])?;
            let amount = evaluate(amount_expr)?;
            let interval =
                normalize_interval(amount_expr, unit, amount).map(|interval| NormalizedInterval {
                    amount: interval.amount.checked_neg().unwrap_or(i128::MAX),
                    unit: interval.unit,
                });
            add_cell(
                evaluate(values[0])?,
                &input,
                interval,
                AddStyle::DateAdd,
                context.time_zone,
            )
        }
        "timestampadd" => evaluate_add(name, values, context, &mut evaluate, &mut validate),
        "timestampdiff" => {
            let unit = unit_expr(values[0])?;
            let first = temporal_value(evaluate(values[1])?, context.time_zone)?;
            let second = temporal_value(evaluate(values[2])?, context.time_zone)?;
            let (Some(first), Some(second)) = (first, second) else {
                return Ok(Cell::Null);
            };
            timestamp_diff(unit, first, second).map(Cell::Int)
        }
        "datediff" => {
            let first = temporal_value(evaluate(values[0])?, context.time_zone)?;
            let second = temporal_value(evaluate(values[1])?, context.time_zone)?;
            let (Some(first), Some(second)) = (first, second) else {
                return Ok(Cell::Null);
            };
            Ok(Cell::Int(date_diff(first, second)))
        }
        "timediff" => time_diff_value(
            evaluate(values[0])?,
            evaluate(values[1])?,
            context.time_zone,
            context.statement_time,
        ),
        "now" | "current_timestamp" | "localtime" | "localtimestamp" => {
            let Kind::Timestamp(scale) = validate_scale(values, validate)? else {
                unreachable!()
            };
            current_timestamp(context.statement_time, scale)
        }
        _ => unreachable!("unsupported temporal interval function"),
    }
}

pub(crate) fn validate_interval_binary<F>(
    left: &Expr,
    op: &BinaryOperator,
    right: &Expr,
    mut validate: F,
) -> Result<Option<Kind>>
where
    F: FnMut(&Expr) -> Result<Kind>,
{
    if !matches!(op, BinaryOperator::Plus | BinaryOperator::Minus)
        || (!is_interval(left) && !is_interval(right))
    {
        return Ok(None);
    }
    if is_interval(left) && is_interval(right) {
        return Err(Error::unsupported(
            "arithmetic between two INTERVAL values is not implemented",
        ));
    }
    if is_interval(left) && *op != BinaryOperator::Plus {
        return Err(Error::unsupported(
            "INTERVAL subtraction requires a temporal left operand",
        ));
    }
    let (date, interval) = if is_interval(right) {
        (left, right)
    } else {
        (right, left)
    };
    let input = validate(date)?;
    let (value, unit) = interval_parts(interval)?;
    let amount = validate(value)?;
    add_kind(&input, unit, amount.is_text()).map(Some)
}

pub(crate) fn evaluate_interval_binary<F, B>(
    left: &Expr,
    op: &BinaryOperator,
    right: &Expr,
    context: EvalContext<'_>,
    mut evaluate: F,
    mut validate: B,
) -> Result<Cell>
where
    F: FnMut(&Expr) -> Result<Cell>,
    B: FnMut(&Expr) -> Result<Kind>,
{
    let (date, interval, subtract) = if is_interval(right) {
        (left, right, *op == BinaryOperator::Minus)
    } else {
        (right, left, false)
    };
    let input = validate(date)?;
    let (amount_expr, unit) = interval_parts(interval)?;
    let amount = evaluate(amount_expr)?;
    let interval =
        normalize_interval(amount_expr, unit, amount).map(|interval| NormalizedInterval {
            amount: if subtract {
                interval.amount.checked_neg().unwrap_or(i128::MAX)
            } else {
                interval.amount
            },
            unit: interval.unit,
        });
    add_cell(
        evaluate(date)?,
        &input,
        interval,
        AddStyle::DateAdd,
        context.time_zone,
    )
}

pub(crate) fn temporal_subtraction(left: &Kind, right: &Kind) -> bool {
    left == right && matches!(left, Kind::Date | Kind::DateTime(_))
}

pub(crate) fn subtract_temporal(
    left: Cell,
    right: Cell,
    kind: &Kind,
    zone: &TimeZone,
) -> Result<Cell> {
    let left = temporal_value(left, zone)?;
    let right = temporal_value(right, zone)?;
    let (Some(left), Some(right)) = (left, right) else {
        return Ok(Cell::Null);
    };
    let difference = match kind {
        Kind::Date => i128::from((left.date() - right.date()).num_days()),
        Kind::DateTime(_) => {
            (i128::from(left.and_utc().timestamp_micros())
                - i128::from(right.and_utc().timestamp_micros()))
                / MICROS
        }
        _ => unreachable!("temporal subtraction kind was checked by the binder"),
    };
    Ok(Cell::Int(i64::try_from(difference).map_err(|_| {
        bad("temporal subtraction result out of range")
    })?))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn composite_interval_normalization_matches_mo_padding_and_fraction_rules() {
        for (text, unit, amount, normalized) in [
            ("1:1", Unit::MinuteSecond, 61, Unit::Second),
            ("1:1", Unit::HourMinute, 61, Unit::Minute),
            ("-1:1", Unit::HourMinute, -61, Unit::Minute),
            ("1 1:1", Unit::DayMinute, 1501, Unit::Minute),
            ("-1 1:1", Unit::DayMinute, -1501, Unit::Minute),
            ("1 1", Unit::YearMonth, 13, Unit::Month),
            ("1.02", Unit::DayMicrosecond, 1_020_000, Unit::Microsecond),
            (
                "1.02",
                Unit::SecondMicrosecond,
                1_020_000,
                Unit::Microsecond,
            ),
            (
                "1.03:02:01.05",
                Unit::DayMicrosecond,
                DAY + 3 * HOUR + 2 * MINUTE + MICROS + 50_000,
                Unit::Microsecond,
            ),
            ("000002", Unit::Microsecond, 2, Unit::Microsecond),
        ] {
            let interval = normalize_string(text, unit).unwrap();
            assert_eq!(interval.amount, amount, "{text} {unit:?}");
            assert_eq!(interval.unit, normalized);
        }
        assert!(normalize_string("9223372036854775808-02", Unit::Day).is_none());
        assert_eq!(
            normalize_string("-1:1", Unit::MinuteSecond).unwrap().amount,
            -61
        );
    }

    #[test]
    fn calendar_arithmetic_clamps_month_end_and_checks_both_boundaries() {
        let start = datetime_text("2024-01-31 23:59:59.123456").unwrap();
        assert_eq!(
            canonical(
                add_datetime(
                    start,
                    NormalizedInterval {
                        amount: 1,
                        unit: Unit::Month
                    }
                )
                .unwrap()
            ),
            "2024-02-29 23:59:59.123456"
        );
        assert!(
            add_datetime(
                datetime_text("9999-12-31 23:59:59").unwrap(),
                NormalizedInterval {
                    amount: 1,
                    unit: Unit::Second
                }
            )
            .is_none()
        );
        assert!(
            add_datetime(
                datetime_text("0001-01-01").unwrap(),
                NormalizedInterval {
                    amount: -1,
                    unit: Unit::Day
                }
            )
            .is_none()
        );
    }

    #[test]
    fn timestamp_diff_uses_mo_month_rule_and_zero_truncation() {
        let jan31 = datetime_text("2024-01-31 23:59:59").unwrap();
        let feb1 = datetime_text("2024-02-01 00:00:00").unwrap();
        assert_eq!(timestamp_diff(Unit::Day, jan31, feb1).unwrap(), 0);
        assert_eq!(timestamp_diff(Unit::Month, jan31, feb1).unwrap(), 0);
        assert_eq!(
            timestamp_diff(
                Unit::Microsecond,
                datetime_text("2024-12-20 10:30:45.654321").unwrap(),
                datetime_text("2024-12-20 10:30:45.123456").unwrap()
            )
            .unwrap(),
            -530865
        );
        assert_eq!(
            timestamp_diff(
                Unit::Year,
                datetime_text("2023-12-31").unwrap(),
                datetime_text("2024-01-01").unwrap()
            )
            .unwrap(),
            0
        );
        assert_eq!(
            saturating_time_diff(i128::from(MAX_TIME_MICROS)),
            MAX_TIME_MICROS
        );
        assert_eq!(
            saturating_time_diff(i128::from(MAX_TIME_MICROS) + 1),
            MAX_TIME_DIFF_MICROS
        );
        assert_eq!(
            saturating_time_diff(-i128::from(MAX_TIME_MICROS) - 1),
            -MAX_TIME_DIFF_MICROS
        );
    }
}
