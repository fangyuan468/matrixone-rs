use std::borrow::Cow;

use crate::types::{Error, MAX_SQL_REQUEST, Result, bad};
use sqlparser::tokenizer::{Location, Token};

// MO f964de9b's scanner consumes five optional version digits and then
// continues scanning SQL. Mask delimiters so adjacent SQL tokens stay separate.
pub(crate) fn expand(sql: &str, prepare: bool) -> Result<Option<Cow<'_, str>>> {
    if !sql.contains("/*!") {
        return Ok(Some(Cow::Borrowed(sql)));
    }
    if sql.len() > MAX_SQL_REQUEST {
        return Err(Error::resource("SQL exceeds 4 MiB"));
    }
    let input = sql.as_bytes();
    let mut output = Vec::with_capacity(input.len());
    let mut changed = false;
    let mut executable = false;
    let mut i = 0;
    while i < input.len() {
        let rest = &input[i..];
        if let Some(body) = rest.strip_prefix(b"/*!") {
            if executable {
                return Err(bad("nested executable SQL comment"));
            }
            let version = if body.first().is_some_and(u8::is_ascii_digit) {
                if !body
                    .get(..5)
                    .is_some_and(|v| v.iter().all(u8::is_ascii_digit))
                {
                    return Err(bad("invalid executable SQL comment version"));
                }
                5
            } else {
                0
            };
            output.extend_from_slice(&b"        "[..3 + version]);
            i += 3 + version;
            changed = true;
            executable = true;
        } else if executable && rest.starts_with(b"*/") {
            output.extend_from_slice(b"  ");
            i += 2;
            executable = false;
        } else if rest.starts_with(b"/*") {
            let start = i;
            i += 2;
            // Keep ordinary nested comments on sqlparser's existing path.
            let mut depth = 1;
            while i < input.len() && depth != 0 {
                if input[i..].starts_with(b"/*") {
                    depth += 1;
                    i += 2;
                } else if input[i..].starts_with(b"*/") {
                    depth -= 1;
                    i += 2;
                } else {
                    i += 1;
                }
            }
            output.extend_from_slice(&input[start..i]);
        } else if line_comment(rest) {
            let end = rest.iter().position(|&b| b == b'\n').unwrap_or(rest.len());
            if rest.starts_with(b"//") {
                output.extend_from_slice(b"--");
                output.extend_from_slice(&rest[2..end]);
            } else {
                output.extend_from_slice(&rest[..end]);
            }
            i += end;
        } else if rest.starts_with(b"--") {
            // sqlparser treats every -- as a comment; MO requires whitespace.
            output.extend_from_slice(b"- -");
            i += 2;
        } else if matches!(rest[0], b'\'' | b'"' | b'`') {
            let start = i;
            let quote = rest[0];
            i += 1;
            while i < input.len() {
                let byte = input[i];
                i += 1;
                if byte == quote {
                    if input.get(i) != Some(&quote) {
                        break;
                    }
                    i += 1;
                } else if byte == b'\\' && quote != b'`' && i < input.len() {
                    i += 1;
                }
            }
            output.extend_from_slice(&input[start..i]);
        } else {
            output.push(rest[0]);
            i += 1;
        }
    }
    if !changed {
        return Ok(Some(Cow::Borrowed(sql)));
    }
    if output.len() > MAX_SQL_REQUEST {
        return Err(Error::resource("SQL exceeds 4 MiB"));
    }
    let normalized = String::from_utf8(output).expect("only ASCII delimiters were changed");
    let tokens = super::tokenize(&normalized, false)?;
    let mut tokens = tokens
        .iter()
        .filter(|token| !matches!(token.token, Token::Whitespace(_) | Token::EOF));
    let mut delimiters = Vec::new();
    let Some(first) = tokens.find(|token| {
        if token.token == Token::SemiColon {
            delimiters.push(token.span.start);
            false
        } else {
            true
        }
    }) else {
        return if prepare {
            Err(bad("cannot prepare empty SQL"))
        } else {
            Ok(None)
        };
    };
    let first = &first.token;
    let mut second = None;
    let mut ended = false;
    for token in tokens {
        if token.token == Token::SemiColon {
            if ended {
                delimiters.push(token.span.start);
            }
            ended = true;
        } else if ended {
            return Err(if prepare {
                Error::new(20105, "HY000", "not supported: prepare multi statements")
            } else {
                Error::unsupported("exactly one SQL statement is required")
            });
        } else if second.is_none() {
            second = Some(&token.token);
        }
    }
    let word = |token: Option<&Token>, expected: &str| matches!(token, Some(Token::Word(w)) if w.quote_style.is_none() && w.value.eq_ignore_ascii_case(expected));
    // Persisted definitions and access-control grammar keep their existing
    // admission rules until they can be verified with executable syntax.
    let allowed = [
        "select", "with", "insert", "update", "delete", "show", "use", "load",
    ]
    .iter()
    .any(|verb| word(Some(first), verb))
        || (["create", "drop"]
            .iter()
            .any(|verb| word(Some(first), verb))
            && ["database", "schema"].iter().any(|kind| word(second, kind)))
        || (word(Some(first), "drop") && word(second, "view"))
        || (word(Some(first), "set")
            && !["role", "secondary"].iter().any(|kind| word(second, kind)));
    if !allowed {
        return Err(Error::unsupported(
            "executable comments for this statement are not implemented",
        ));
    }
    Ok(Some(Cow::Owned(mask_empty_delimiters(
        normalized, delimiters,
    ))))
}

fn mask_empty_delimiters(sql: String, starts: Vec<Location>) -> String {
    if starts.is_empty() {
        return sql;
    }
    // Use tokenizer positions so delimiters inside literals and comments stay intact.
    let mut bytes = sql.into_bytes();
    let mut starts = starts.into_iter().peekable();
    let mut loc = Location::new(1, 1);
    for byte in &mut bytes {
        if *byte & 0xc0 == 0x80 {
            continue;
        }
        if starts.peek() == Some(&loc) {
            debug_assert_eq!(*byte, b';');
            *byte = b' ';
            starts.next();
            if starts.peek().is_none() {
                break;
            }
        }
        if *byte == b'\n' {
            loc.line += 1;
            loc.column = 1;
        } else {
            loc.column += 1;
        }
    }
    String::from_utf8(bytes).expect("only ASCII delimiters were changed")
}

fn line_comment(rest: &[u8]) -> bool {
    rest[0] == b'#'
        || rest.starts_with(b"//")
        || (rest.starts_with(b"--")
            && rest
                .get(2)
                .is_none_or(|b| matches!(b, b' ' | b'\n' | b'\t' | b'\r')))
}
