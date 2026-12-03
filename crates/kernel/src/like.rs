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

#[derive(Clone, Copy, PartialEq, Eq)]
enum Token {
    Literal(char),
    AnySequence,
    AnyCharacter,
}

fn tokens(pattern: &str, escape: char) -> impl Iterator<Item = Token> + '_ {
    let mut chars = pattern.chars();
    std::iter::from_fn(move || {
        chars.next().map(|ch| match ch {
            ch if ch == escape => Token::Literal(chars.next().unwrap_or(escape)),
            '%' => Token::AnySequence,
            '_' => Token::AnyCharacter,
            ch => Token::Literal(ch),
        })
    })
}

fn compile(pattern: &str, escape: char) -> Result<Regex> {
    let mut regex = String::from(r"\A(?:");
    for token in tokens(pattern, escape) {
        match token {
            Token::Literal(ch) => regex.push_str(&regex::escape(&ch.to_string())),
            Token::AnySequence => regex.push_str(".*"),
            Token::AnyCharacter => regex.push('.'),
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

/// Fixed substring matching using the scalar LIKE parser and work limit.
pub(crate) struct LikeProgram<'a> {
    pattern: &'a str,
    escape: char,
    budget: crate::batch::lease::Budget,
    literal: Option<(String, crate::batch::lease::Reservation)>,
}

impl<'a> LikeProgram<'a> {
    pub(crate) fn can_push_down(pattern: &str, max_chars: usize) -> bool {
        // Keep even worst-case regex compilation and UTF-8 search within
        // the scalar limits before evaluating a row ahead of its JOIN.
        pattern.len() <= 128
            && max_chars.saturating_mul(4).saturating_mul(pattern.len()) <= MAX_WORK
            && Self::fixed_substring(pattern, '\\')
    }

    fn fixed_substring(pattern: &str, escape: char) -> bool {
        if pattern.len() > MAX_PATTERN {
            // The scalar path reports the limit only if a non-NULL row is evaluated.
            return false;
        }
        let mut parts = tokens(pattern, escape);
        if parts.next() != Some(Token::AnySequence) {
            return false;
        }
        let mut end = false;
        for token in parts {
            match token {
                Token::Literal(_) if !end => {}
                Token::AnySequence if !end => end = true,
                _ => return false,
            }
        }
        end
    }

    pub(crate) fn compile(
        pattern: &'a str,
        escape: char,
        budget: &crate::batch::lease::Budget,
    ) -> Option<Self> {
        Self::fixed_substring(pattern, escape).then(|| Self {
            pattern,
            escape,
            budget: budget.clone(),
            literal: None,
        })
    }

    pub(crate) fn matches(&mut self, value: &str, cancel: &AtomicBool) -> Result<bool> {
        check_cancel(cancel)?;
        if value.len().saturating_mul(self.pattern.len()) > MAX_WORK {
            return Err(Error::resource("LIKE match exceeds work budget"));
        }
        let (literal, _) = match &mut self.literal {
            Some(compiled) => compiled,
            None => {
                // Only a non-NULL input reaches compilation. The raw pattern
                // bounds the decoded UTF-8 literal allocation.
                let reservation = self.budget.reserve(self.pattern.len())?;
                let mut literal = String::with_capacity(self.pattern.len());
                for token in tokens(self.pattern, self.escape).skip(1) {
                    if let Token::Literal(ch) = token {
                        literal.push(ch);
                    }
                }
                self.literal.insert((literal, reservation))
            }
        };
        let matched = value.contains(literal.as_str());
        check_cancel(cancel)?;
        Ok(matched)
    }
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

#[cfg(test)]
mod p1c2_tests {
    use super::*;
    use crate::batch::lease::Budget;
    use std::sync::atomic::Ordering;

    #[test]
    fn w4_p1c2_fixed_like_matches_scalar_and_parser() {
        let budget = Budget::new(100_000);
        let cancel = AtomicBool::new(false);
        let patterns = Patterns::default();
        for (pattern, escape) in [
            ("%pink%", '\\'),
            ("%%", '\\'),
            ("%\\%%", '\\'),
            ("%\\_%", '\\'),
            ("%é\\\\中%", '\\'),
            ("%a\nb%", '\\'),
            ("%a!%b%", '!'),
            ("%a!_b%", '!'),
            ("%a_b%", '_'),
        ] {
            let mut program = LikeProgram::compile(pattern, escape, &budget).unwrap();
            for value in [
                "", "pink", "PINK", "a\nb", "é\\中", "%", "_", "a%b", "a_b", "你好",
            ] {
                assert_eq!(
                    program.matches(value, &cancel).unwrap(),
                    matches(value, pattern, escape, false, &cancel, &patterns).unwrap(),
                    "pattern={pattern:?} value={value:?}"
                );
            }
        }
        for (pattern, escape) in [
            ("%a%b%", '\\'),
            ("%a_b%", '\\'),
            ("%a\\%", '\\'),
            ("%a%", '%'),
            ("%a%", '_'),
            ("%a\\", '\\'),
            ("%", '\\'),
            ("a%", '\\'),
        ] {
            // With '_' as escape, this pattern has no '_' and remains eligible.
            assert_eq!(
                LikeProgram::compile(pattern, escape, &budget).is_some(),
                pattern == "%a%" && escape == '_'
            );
        }
        assert_eq!(budget.used(), 0);
    }

    #[test]
    fn w4_p1c2_fixed_like_limits_cancel_and_refund() {
        let budget = Budget::new(10_000);
        let cancel = AtomicBool::new(false);
        let pattern = format!("%{}%", "\\%".repeat(100));
        let mut program = LikeProgram::compile(&pattern, '\\', &budget).unwrap();
        let value = "x".repeat(MAX_WORK / pattern.len() + 1);
        let expected =
            matches(&value, &pattern, '\\', false, &cancel, &Patterns::default()).unwrap_err();
        let actual = program.matches(&value, &cancel).unwrap_err();
        assert_eq!((actual.code, actual.state), (expected.code, expected.state));
        cancel.store(true, Ordering::SeqCst);
        assert_eq!(program.matches("", &cancel).unwrap_err().code, 1317);
        drop(program);
        assert_eq!(budget.used(), 0);
        let long = format!("%{}%", "x".repeat(MAX_PATTERN));
        assert!(LikeProgram::compile(&long, '\\', &budget).is_none());
        cancel.store(false, Ordering::SeqCst);
        assert_eq!(
            matches("x", &long, '\\', false, &cancel, &Patterns::default())
                .unwrap_err()
                .code,
            1037
        );
        let tight = Budget::new(1);
        let mut program = LikeProgram::compile("%a%", '\\', &tight).unwrap();
        assert_eq!(tight.used(), 0);
        assert_eq!(program.matches("a", &cancel).unwrap_err().code, 1037);
        assert_eq!(tight.used(), 0);
    }
}
