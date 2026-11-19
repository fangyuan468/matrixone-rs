//! SQL LIKE matching with a per-statement resource budget and cache.
use crate::types::{Cell, Error, Kind, Result, check_cancel};
use regex::{Regex, RegexBuilder};
use std::cell::RefCell;
use std::sync::atomic::AtomicBool;

const MAX_PATTERN: usize = 4096;
const MAX_WORK: usize = 16 * 1024 * 1024;
const MAX_CACHED: usize = 4;

#[derive(Default)]
pub(crate) struct Patterns(RefCell<Vec<(char, String, Regex)>>);

pub(crate) fn escape(value: Option<&str>) -> Result<char> {
    let Some(value) = value else {
        return Ok('\\');
    };
    let mut chars = value.chars();
    let escape = chars
        .next()
        .ok_or_else(|| Error::unsupported("LIKE ESCAPE must be exactly one character"))?;
    if chars.next().is_some() {
        return Err(Error::unsupported(
            "LIKE ESCAPE must be exactly one character",
        ));
    }
    Ok(escape)
}

pub(crate) fn operand(
    value: Cell,
    kind: &Kind,
    zone: &crate::time_zone::TimeZone,
) -> Result<String> {
    match value {
        Cell::Text(value) => Ok(value),
        Cell::Binary(value) => String::from_utf8(value)
            .map_err(|_| Error::unsupported("LIKE with non-UTF-8 bytes is not implemented")),
        value if kind.is_number() || matches!(kind, Kind::Date) => {
            // MO fixedTypeMatch selects a string overload for numeric/DATE LIKE.
            // Preserve numeric precision and DATE's canonical YYYY-MM-DD value.
            crate::string_functions::expansion_text(value, kind, zone)?
                .ok_or_else(|| Error::unsupported("unexpected NULL LIKE operand"))
        }
        _ => Err(Error::unsupported("LIKE requires string operands")),
    }
}

fn compile(pattern: &str, escape: char) -> Result<Regex> {
    let mut regex = String::from(r"\A(?:");
    let mut chars = pattern.chars();
    while let Some(ch) = chars.next() {
        match ch {
            ch if ch == escape => {
                regex.push_str(&regex::escape(&chars.next().unwrap_or(escape).to_string()))
            }
            '%' => regex.push_str(".*"),
            '_' => regex.push('.'),
            _ => regex.push_str(&regex::escape(&ch.to_string())),
        }
    }
    regex.push_str(r")\z");
    RegexBuilder::new(&regex)
        .dot_matches_new_line(true)
        .size_limit(512 * 1024)
        .dfa_size_limit(256 * 1024)
        .build()
        .map_err(|_| Error::resource("LIKE pattern exceeds compilation budget"))
}

pub(crate) fn matches(
    value: &str,
    pattern: &str,
    escape: char,
    insensitive: bool,
    cancel: &AtomicBool,
    patterns: &Patterns,
) -> Result<bool> {
    check_cancel(cancel)?;
    if insensitive && (!value.is_ascii() || !pattern.is_ascii()) {
        return Err(Error::unsupported("non-ASCII ILIKE is not implemented"));
    }
    if pattern.len() > MAX_PATTERN || value.len().saturating_mul(pattern.len().max(1)) > MAX_WORK {
        return Err(Error::resource("LIKE match exceeds work budget"));
    }
    let value = if insensitive {
        value.to_ascii_lowercase()
    } else {
        value.to_owned()
    };
    let pattern = if insensitive {
        pattern.to_ascii_lowercase()
    } else {
        pattern.to_owned()
    };
    let regex = {
        let mut cached = patterns.0.borrow_mut();
        if let Some(position) = cached
            .iter()
            .position(|(cached_escape, key, _)| *cached_escape == escape && key == &pattern)
        {
            let item = cached.remove(position);
            let regex = item.2.clone();
            cached.push(item);
            regex
        } else {
            let regex = compile(&pattern, escape)?;
            if cached.len() == MAX_CACHED {
                cached.remove(0);
            }
            cached.push((escape, pattern, regex.clone()));
            regex
        }
    };
    let matched = regex.is_match(&value);
    check_cancel(cancel)?;
    Ok(matched)
}
