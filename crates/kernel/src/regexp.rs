//! Bounded SQL regular expressions; SQL LIKE retains its own owner.
// SQL semantics adapted from MatrixOne f964de9bf3494da9afed7e001f0b44ba23b6f8eb,
// pkg/sql/plan/function/func_builtin_regexp.go::regularLike/getPureMatchType/
// regularSubstr/regularInstr/regularReplace.
// Copyright 2021 - 2022 Matrix Origin, Apache-2.0 (see LICENSE and NOTICE).
use crate::{string_functions, time_zone::TimeZone, types::*};
use regex::{Regex, RegexBuilder};
use regex_syntax::ast::{self, Ast};
use sqlparser::ast::Expr;
use std::cell::{Cell as Counter, RefCell};
use std::sync::atomic::AtomicBool;

#[derive(Clone, Copy)]
pub(crate) struct Context<'a> {
    pub(crate) patterns: &'a Patterns,
    pub(crate) cancel: &'a AtomicBool,
    pub(crate) time_zone: &'a TimeZone,
}

const MAX_PATTERN: usize = 4096;
const MAX_WORK: usize = 16 * 1024 * 1024;
const MAX_CACHED: usize = 4;

#[derive(Clone)]
struct Compiled {
    pattern: String,
    flags: u8,
    regex: Regex,
    folding: bool,
    non_ascii: bool,
    weight: usize,
}

#[derive(Default)]
pub(crate) struct Patterns {
    cache: RefCell<Vec<Compiled>>,
    work: Counter<usize>,
}

impl Patterns {
    fn charge(&self, bytes: usize, weight: usize) -> Result<()> {
        let work = self
            .work
            .get()
            .saturating_add(bytes.max(1).saturating_mul(weight));
        if work > MAX_WORK {
            return Err(Error::resource(
                "regular expression exceeds statement work budget",
            ));
        }
        self.work.set(work);
        Ok(())
    }

    fn compile(&self, pattern: &str, flags: u8) -> Result<Compiled> {
        if pattern.len() > MAX_PATTERN {
            return Err(Error::resource(
                "regular expression pattern exceeds 4096 bytes",
            ));
        }
        let mut cache = self.cache.borrow_mut();
        if let Some(i) = cache
            .iter()
            .position(|c| c.pattern == pattern && c.flags == flags)
        {
            let c = cache.remove(i);
            cache.push(c.clone());
            return Ok(c);
        }
        let (translated, folding, non_ascii, weight) = translate(pattern).map_err(|e| {
            if e.starts_with("unsupported:") {
                Error::unsupported(e)
            } else {
                Error::new(1105, "HY000", e)
            }
        })?;
        self.charge(1, weight)?;
        let regex = RegexBuilder::new(&translated)
            .octal(true)
            .case_insensitive(flags & 1 != 0)
            .multi_line(flags & 2 != 0)
            .dot_matches_new_line(flags & 4 != 0)
            .size_limit(512 * 1024)
            .dfa_size_limit(256 * 1024)
            .build()
            .map_err(|e| match e {
                regex::Error::CompiledTooBig(_) => {
                    Error::resource("regular expression exceeds compilation budget")
                }
                _ => Error::unsupported("regular expression syntax is not implemented"),
            })?;
        let compiled = Compiled {
            pattern: pattern.into(),
            flags,
            regex,
            folding: folding || flags & 1 != 0,
            non_ascii,
            weight,
        };
        if cache.len() == MAX_CACHED {
            cache.remove(0);
        }
        cache.push(compiled.clone());
        Ok(compiled)
    }
}

// Fixed MO getPureMatchType: last i/c wins; m/n are idempotent.
fn flags(value: &str) -> Result<u8> {
    if value.len() > MAX_PATTERN {
        return Err(Error::resource(
            "regular expression match flags exceed budget",
        ));
    }
    let mut flags = 0;
    for ch in value.chars() {
        match ch {
            'i' => flags |= 1,
            'c' => flags &= !1,
            'm' => flags |= 2,
            'n' => flags |= 4,
            _ => {
                return Err(Error::new(
                    20301,
                    "HY000",
                    "invalid input: regexp_like got invalid match_type input!",
                ));
            }
        }
    }
    Ok(flags)
}

fn integer(value: Cell) -> Result<Option<i64>> {
    match crate::numeric_cast::cast(value, &Kind::Int)? {
        Cell::Null => Ok(None),
        Cell::Int(n) => Ok(Some(n)),
        _ => unreachable!("INT64 cast returned non-integer"),
    }
}

fn operand(value: Cell, kind: &Kind, context: Context<'_>) -> Result<Option<String>> {
    match value {
        Cell::Binary(bytes) => String::from_utf8(bytes).map(Some).map_err(|_| {
            Error::unsupported("regular expressions on non-UTF-8 bytes are not implemented")
        }),
        value => string_functions::expansion_text(value, kind, context.time_zone),
    }
}

pub(crate) fn evaluate<'a, F>(
    name: &str,
    values: &[&'a Expr],
    kinds: &[Kind],
    context: Context<'_>,
    eval: F,
) -> Result<Cell>
where
    F: Fn(&'a Expr) -> Result<Cell>,
{
    check_cancel(context.cancel)?;
    if matches!(name, "regexp_instr" | "regexp_replace") {
        return evaluate_instr_replace(name, values, kinds, context, eval);
    }
    let value = operand(
        string_functions::expansion_value(values[0], &eval)?,
        &kinds[0],
        context,
    )?;
    let pattern = operand(
        string_functions::expansion_value(values[1], &eval)?,
        &kinds[1],
        context,
    )?;
    let like = matches!(name, "reg_match" | "not_reg_match" | "regexp_like");
    let mut position = Some(1);
    let mut occurrence = Some(1);
    let match_type = if like && values.len() == 3 {
        operand(
            string_functions::expansion_value(values[2], &eval)?,
            &kinds[2],
            context,
        )?
    } else {
        Some(String::new())
    };
    if !like {
        if values.len() >= 3 {
            position = integer(string_functions::numeric_value(values[2], &eval)?)?;
        }
        if values.len() == 4 {
            occurrence = integer(string_functions::numeric_value(values[3], &eval)?)?;
        }
    }
    let (Some(value), Some(pattern), Some(match_type), Some(position), Some(occurrence)) =
        (value, pattern, match_type, position, occurrence)
    else {
        return Ok(Cell::Null);
    };
    if value.len() > MAX_RESULT {
        return Err(Error::resource("regular expression input exceeds 4 MiB"));
    }
    if !like && pattern.is_empty() {
        return Ok(Cell::Null);
    }
    let tail = if like {
        value.as_str()
    } else {
        // Fixed regularSubstr uses Go byte offsets, not character positions.
        if position < 1 || position as u64 > value.len() as u64 {
            return Err(Error::new(
                20301,
                "HY000",
                format!(
                    "invalid input: regexp_substr: Index out of bounds in regular expression search. Search start position: {position}, Search string length: {}",
                    value.len()
                ),
            ));
        }
        if occurrence < 1 {
            return Err(Error::new(
                20301,
                "HY000",
                format!(
                    "invalid input: regexp_substr have Index out of bounds in regular expression search, return occurrence {occurrence}"
                ),
            ));
        }
        value.get((position - 1) as usize..).ok_or_else(|| {
            Error::unsupported(
                "REGEXP_SUBSTR byte position inside a UTF-8 character is not implemented",
            )
        })?
    };
    let compiled = context.patterns.compile(&pattern, flags(&match_type)?)?;
    if compiled.folding && (!tail.is_ascii() || compiled.non_ascii) {
        return Err(Error::unsupported(
            "non-ASCII regular expression case folding is not implemented",
        ));
    }
    if like {
        context.patterns.charge(tail.len(), compiled.weight)?;
        let matched = compiled.regex.is_match(tail) ^ (name == "not_reg_match");
        check_cancel(context.cancel)?;
        return Ok(Cell::Int(i64::from(matched)));
    }
    // Charge the entire remaining input before each iterator step, including
    // the final unsuccessful search. This bounds find_iter's quadratic worst
    // case without allocating Go's full FindAllString result vector.
    let mut matches = compiled.regex.find_iter(tail);
    let mut remaining = tail.len();
    for i in 1..=occurrence {
        let next = next_match(
            &mut matches,
            tail.len(),
            &mut remaining,
            compiled.weight,
            context,
        )?;
        let Some(matched) = next else {
            return Ok(Cell::Null);
        };
        if i == occurrence {
            return Ok(Cell::Text(matched.as_str().into()));
        }
    }
    unreachable!("positive occurrence")
}

// One iterator step may search the entire remaining input. Charge before it
// runs, including unsuccessful searches, and check cancellation on both sides.
fn next_match<'h>(
    matches: &mut regex::Matches<'_, 'h>,
    text_len: usize,
    remaining: &mut usize,
    weight: usize,
    context: Context<'_>,
) -> Result<Option<regex::Match<'h>>> {
    check_cancel(context.cancel)?;
    context.patterns.charge(*remaining, weight)?;
    let matched = matches.next();
    check_cancel(context.cancel)?;
    if let Some(m) = &matched {
        *remaining = text_len - m.end();
    }
    Ok(matched)
}

fn evaluate_instr_replace<'a, F>(
    name: &str,
    values: &[&'a Expr],
    kinds: &[Kind],
    context: Context<'_>,
    eval: F,
) -> Result<Cell>
where
    F: Fn(&'a Expr) -> Result<Cell>,
{
    let replacing = name == "regexp_replace";
    let strings = if replacing { 3 } else { 2 };
    let mut operands = Vec::with_capacity(strings);
    for i in 0..strings {
        operands.push(operand(
            string_functions::expansion_value(values[i], &eval)?,
            &kinds[i],
            context,
        )?);
    }
    let mut numbers = [Some(1), Some(if replacing { 0 } else { 1 }), Some(0)];
    for i in strings..values.len() {
        let target = if !replacing && i == 4 {
            Kind::Int8
        } else {
            Kind::Int
        };
        numbers[i - strings] = match crate::numeric_cast::cast(
            string_functions::numeric_value(values[i], &eval)?,
            &target,
        )? {
            Cell::Null => None,
            Cell::Int(n) => Some(n),
            _ => unreachable!("integer cast returned non-integer"),
        };
    }
    if operands.iter().any(Option::is_none) || numbers.iter().any(Option::is_none) {
        return Ok(Cell::Null);
    }
    let value = operands[0].as_deref().unwrap();
    let pattern = operands[1].as_deref().unwrap();
    let [position, occurrence, option] = numbers.map(Option::unwrap);
    if value.len() > MAX_RESULT || (replacing && operands[2].as_ref().unwrap().len() > MAX_RESULT) {
        return Err(Error::resource("regular expression input exceeds 4 MiB"));
    }
    if position < 1 || position as u64 > value.len() as u64 {
        return Err(Error::new(
            20301,
            "HY000",
            format!(
                "invalid input: {name}: Index out of bounds in regular expression search. Search start position: {position}, Search string length: {}",
                value.len()
            ),
        ));
    }
    if occurrence < i64::from(!replacing) {
        return Err(Error::new(
            20301,
            "HY000",
            format!(
                "invalid input: {name} have Index out of bounds in regular expression search, return occurrence {occurrence}"
            ),
        ));
    }
    if option > 1 {
        return Err(Error::new(
            20301,
            "HY000",
            format!(
                "invalid input: regexp_instr have Index out of bounds in regular expression search, return option {option}"
            ),
        ));
    }
    if option < 0 {
        // Pinned MO can panic by indexing its match with a negative retOption.
        return Err(Error::unsupported(
            "negative REGEXP_INSTR return option is not supported",
        ));
    }
    let tail = if replacing {
        value
    } else {
        value.get((position - 1) as usize..).ok_or_else(|| {
            Error::unsupported(
                "REGEXP_INSTR byte position inside a UTF-8 character is not implemented",
            )
        })?
    };
    let compiled = context.patterns.compile(pattern, 0).map_err(|e| {
        if e.code == 1105 {
            Error::new(
                20203,
                "HY000",
                format!(
                    "invalid argument {name} have invalid regexp pattern arg, bad value [{pattern}]"
                ),
            )
        } else {
            e
        }
    })?;
    if compiled.folding && (!tail.is_ascii() || compiled.non_ascii) {
        return Err(Error::unsupported(
            "non-ASCII regular expression case folding is not implemented",
        ));
    }
    let mut matches = compiled.regex.find_iter(tail);
    let mut remaining = tail.len();
    let mut count = 0i64;
    let selected = loop {
        let Some(m) = next_match(
            &mut matches,
            tail.len(),
            &mut remaining,
            compiled.weight,
            context,
        )?
        else {
            return Ok(if replacing {
                Cell::Text(value.into())
            } else {
                Cell::Int(0)
            });
        };
        if replacing && m.start() < (position - 1) as usize {
            continue;
        }
        count += 1;
        if occurrence == 0 || count == occurrence {
            break m;
        }
    };
    if !replacing {
        return Ok(Cell::Int(
            position
                + if option == 0 {
                    selected.start()
                } else {
                    selected.end()
                } as i64,
        ));
    }
    // Pinned regularReplace re-runs the regex on a selected interval. For
    // occurrence=0, finding any eligible match enables replacement over the
    // *whole* original string, including matches before the requested position.
    let (start, end) = if occurrence == 0 {
        (0, value.len())
    } else {
        let next = next_match(
            &mut matches,
            tail.len(),
            &mut remaining,
            compiled.weight,
            context,
        )?;
        (selected.start(), next.map_or(value.len(), |m| m.start()))
    };
    let interval = &value[start..end];
    let mut matches = compiled.regex.find_iter(interval);
    let mut remaining = interval.len();
    let mut copied = 0;
    let mut result = String::new();
    string_functions::append(&mut result, &value[..start])?;
    while let Some(m) = next_match(
        &mut matches,
        interval.len(),
        &mut remaining,
        compiled.weight,
        context,
    )? {
        string_functions::append(&mut result, &interval[copied..m.start()])?;
        // Literal replacement: no capture expansion, including $ and backslash.
        string_functions::append(&mut result, operands[2].as_deref().unwrap())?;
        copied = m.end();
    }
    string_functions::append(&mut result, &interval[copied..])?;
    string_functions::append(&mut result, &value[end..])?;
    Ok(Cell::Text(result))
}

// Preserve the common Go/Rust grammar, rewrite Perl classes and word boundaries
// to Go's ASCII definitions, and reject extensions whose semantics differ.
fn translate(pattern: &str) -> std::result::Result<(String, bool, bool, usize), String> {
    let tree = ast::parse::ParserBuilder::new()
        .nest_limit(64)
        .octal(true)
        .build()
        .parse(pattern)
        .map_err(|e| {
            if matches!(e.kind(), ast::ErrorKind::RepetitionMissing)
                && matches!(
                    pattern.as_bytes().get(e.span().start.offset),
                    Some(b'*' | b'+' | b'?')
                )
            {
                format!(
                    "error parsing regexp: missing argument to repetition operator: `{}`",
                    &pattern[e.span().start.offset
                        ..e.span().start.offset
                            + pattern[e.span().start.offset..]
                                .chars()
                                .next()
                                .map_or(0, char::len_utf8)]
                )
            } else {
                format!("unsupported: regular expression syntax: {}", e.kind())
            }
        })?;
    let mut edits = Vec::<(usize, usize, String)>::new();
    let mut folding = false;
    let mut non_ascii = false;
    let mut max_repeat = 1usize;
    let mut stack = vec![(&tree, 1usize)];
    fn flags(f: &ast::Flags, folding: &mut bool) -> std::result::Result<(), String> {
        for item in &f.items {
            if let ast::FlagsItemKind::Flag(flag) = item.kind {
                match flag {
                    ast::Flag::CaseInsensitive => *folding = true,
                    ast::Flag::MultiLine | ast::Flag::DotMatchesNewLine | ast::Flag::SwapGreed => {}
                    _ => return Err("unsupported: non-Go regular expression flags".into()),
                }
            }
        }
        Ok(())
    }
    fn literal(l: &ast::Literal, p: &str, non_ascii: &mut bool) -> std::result::Result<(), String> {
        *non_ascii |= !l.c.is_ascii();
        let raw = &p[l.span.start.offset..l.span.end.offset];
        if raw.len() == 2 && raw.starts_with('\\') && matches!(raw.as_bytes()[1], b'1'..=b'7') {
            return Err("unsupported: single-digit nonzero octal escape".into());
        }
        if raw.starts_with("\\u") || raw.starts_with("\\U") {
            return Err("unsupported: non-Go Unicode escape".into());
        }
        Ok(())
    }
    fn perl(c: &ast::ClassPerl, edits: &mut Vec<(usize, usize, String)>) {
        let body = match c.kind {
            ast::ClassPerlKind::Digit => "0-9",
            ast::ClassPerlKind::Space => "\\t\\n\\f\\r ",
            ast::ClassPerlKind::Word => "0-9A-Za-z_",
        };
        edits.push((
            c.span.start.offset,
            c.span.end.offset,
            format!("[{}{body}]", if c.negated { "^" } else { "" }),
        ));
    }
    while let Some((a, repeat)) = stack.pop() {
        match a {
            Ast::Flags(f) => flags(&f.flags, &mut folding)?,
            Ast::Literal(l) => literal(l, pattern, &mut non_ascii)?,
            Ast::ClassPerl(c) => perl(c, &mut edits),
            Ast::ClassUnicode(_) => return Err("unsupported: Unicode property classes".into()),
            Ast::Assertion(a) => match a.kind {
                ast::AssertionKind::WordBoundary | ast::AssertionKind::NotWordBoundary => {
                    let raw = &pattern[a.span.start.offset..a.span.end.offset];
                    edits.push((
                        a.span.start.offset,
                        a.span.end.offset,
                        format!("(?-u:{raw})"),
                    ));
                }
                ast::AssertionKind::StartLine
                | ast::AssertionKind::EndLine
                | ast::AssertionKind::StartText
                | ast::AssertionKind::EndText => (),
                _ => return Err("unsupported: non-Go word boundary".into()),
            },
            Ast::ClassBracketed(c) => {
                let ast::ClassSet::Item(item) = &c.kind else {
                    return Err("unsupported: character class set operations".into());
                };
                let mut items = vec![item];
                while let Some(item) = items.pop() {
                    match item {
                        ast::ClassSetItem::Literal(l) => literal(l, pattern, &mut non_ascii)?,
                        ast::ClassSetItem::Range(r) => {
                            literal(&r.start, pattern, &mut non_ascii)?;
                            literal(&r.end, pattern, &mut non_ascii)?;
                        }
                        ast::ClassSetItem::Perl(c) => perl(c, &mut edits),
                        ast::ClassSetItem::Ascii(_) => (),
                        ast::ClassSetItem::Union(u) => items.extend(u.items.iter()),
                        _ => return Err("unsupported: nested/Unicode character classes".into()),
                    }
                }
            }
            Ast::Group(g) => {
                if let Some(f) = g.flags() {
                    flags(f, &mut folding)?;
                }
                if let ast::GroupKind::CaptureName { name, .. } = &g.kind
                    && !name
                        .name
                        .bytes()
                        .all(|c| c.is_ascii_alphanumeric() || c == b'_')
                {
                    return Err("unsupported: non-Go capture name".into());
                }
                stack.push((&g.ast, repeat));
            }
            Ast::Repetition(r) => {
                if matches!(*r.ast, Ast::Repetition(_)) {
                    return Err("unsupported: nested repetition operators".into());
                }
                let raw = &pattern[r.op.span.start.offset..r.op.span.end.offset];
                if raw.starts_with('{')
                    && raw[1..]
                        .split([',', '}'])
                        .any(|n| n.len() > 1 && n.starts_with('0'))
                {
                    return Err("unsupported: leading-zero counted repetition".into());
                }
                let count = match r.op.kind {
                    ast::RepetitionKind::Range(
                        ast::RepetitionRange::Exactly(n) | ast::RepetitionRange::AtLeast(n),
                    ) => n,
                    ast::RepetitionKind::Range(ast::RepetitionRange::Bounded(_, n)) => n,
                    _ => 1,
                };
                let next = repeat.saturating_mul(count.max(1) as usize);
                if next > 1000 {
                    return Err("unsupported: counted repetition exceeds Go limit".into());
                }
                max_repeat = max_repeat.max(next);
                stack.push((&r.ast, next));
            }
            Ast::Concat(c) => stack.extend(c.asts.iter().map(|a| (a, repeat))),
            Ast::Alternation(c) => stack.extend(c.asts.iter().map(|a| (a, repeat))),
            Ast::Empty(_) | Ast::Dot(_) => (),
        }
    }
    edits.sort_by_key(|e| e.0);
    let mut translated = String::new();
    let mut start = 0;
    for (a, b, s) in edits {
        translated.push_str(&pattern[start..a]);
        translated.push_str(&s);
        start = b;
    }
    translated.push_str(&pattern[start..]);
    // Enable the same octal grammar in RegexBuilder as the AST parser.
    let weight = translated.len().max(1).saturating_mul(max_repeat);
    Ok((translated, folding, non_ascii, weight))
}
