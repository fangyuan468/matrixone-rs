use super::command::{ParsedQueryMeta, RankMode};
use super::dialect::{INDEX_HINT_MARKER_PREFIX, PARENTHESIZED_IN_SET_MARKER, syntax_error};
use crate::types::*;
use sqlparser::ast::*;
use sqlparser::keywords::Keyword;
use sqlparser::parser::ParserError;
use sqlparser::tokenizer::{Token, TokenWithSpan, Whitespace, Word};
use std::ops::ControlFlow;

pub(super) fn normalize_rank(tokens: &mut Vec<TokenWithSpan>) -> Result<ParsedQueryMeta> {
    let positions = tokens
        .iter()
        .enumerate()
        .filter_map(|(i, token)| {
            (!matches!(token.token, Token::Whitespace(_) | Token::EOF)).then_some(i)
        })
        .collect::<Vec<_>>();
    let is_word = |index: usize, expected: &str| {
        matches!(&tokens[index].token,
        Token::Word(word) if word.quote_style.is_none() && word.value.eq_ignore_ascii_case(expected))
    };
    let mut meta = ParsedQueryMeta::default();
    let mut scopes = Vec::new();
    let mut owner = None;
    let mut removals = Vec::new();
    for (n, &index) in positions.iter().enumerate() {
        match &tokens[index].token {
            Token::LParen => scopes.push(owner.take()),
            Token::RParen => owner = scopes.pop().flatten(),
            Token::Word(word) if word.keyword == Keyword::SELECT && word.quote_style.is_none() => {
                owner = Some(tokens[index].span.start);
            }
            _ => {}
        }
        if n + 3 >= positions.len()
            || !is_word(index, "BY")
            || !is_word(positions[n + 1], "RANK")
            || !is_word(positions[n + 2], "WITH")
            || !is_word(positions[n + 3], "OPTION")
        {
            continue;
        }
        let select = owner.ok_or_else(|| Error::unsupported("BY RANK requires SELECT LIMIT"))?;
        let mut end = n + 4;
        while end < positions.len()
            && !matches!(
                tokens[positions[end]].token,
                Token::RParen | Token::SemiColon
            )
        {
            end += 1;
        }
        let mode = rank_options(tokens, &positions[n + 4..end])?;
        if meta.ranks.insert(select, mode).is_some() {
            return Err(Error::unsupported("duplicate BY RANK clause"));
        }
        removals.push(index..=positions[end - 1]);
    }
    if !removals.is_empty() {
        let mut remove = removals.into_iter().peekable();
        let mut index = 0;
        tokens.retain(|_| {
            let keep = !remove.peek().is_some_and(|range| range.contains(&index));
            if remove.peek().is_some_and(|range| *range.end() == index) {
                remove.next();
            }
            index += 1;
            keep
        });
    }
    Ok(meta)
}

fn rank_options(tokens: &[TokenWithSpan], positions: &[usize]) -> Result<RankMode> {
    if positions.is_empty() {
        return Err(Error::unsupported("BY RANK requires options"));
    }
    let end = positions.len();
    let mut mode = RankMode::Default;
    let mut i = 0;
    while i < end {
        let value = match &tokens[positions[i]].token {
            Token::SingleQuotedString(value) | Token::DoubleQuotedString(value) => value,
            _ => return Err(Error::unsupported("BY RANK requires string options")),
        };
        let Some((key, value)) = value.split_once('=') else {
            return Err(Error::unsupported("invalid BY RANK option"));
        };
        if value.contains('=') {
            return Err(Error::unsupported("invalid BY RANK option"));
        }
        match key.trim().to_ascii_lowercase().as_str() {
            "mode" => {
                mode = match value.trim().to_ascii_lowercase().as_str() {
                    "pre" => RankMode::Pre,
                    "post" => RankMode::Post,
                    "force" => RankMode::Force,
                    _ => return Err(Error::unsupported("unsupported BY RANK mode")),
                };
            }
            // The fixed MO revision parses this option but its planner does not read it.
            "fudge_factor" => {}
            _ => return Err(Error::unsupported("unsupported BY RANK option")),
        }
        i += 1;
        if i < end {
            if tokens[positions[i]].token != Token::Comma || i + 1 == end {
                return Err(Error::unsupported("invalid BY RANK option list"));
            }
            i += 1;
        }
    }
    Ok(mode)
}

// Preserve MATCH(alias.column) across sqlparser's Vec<Ident> AST boundary.
// Only rewrite a complete MATCH column list followed by AGAINST.
pub(super) fn normalize_fulltext_columns(
    tokens: &mut Vec<TokenWithSpan>,
    canonical: bool,
) -> Result<()> {
    let positions = tokens
        .iter()
        .enumerate()
        .filter_map(|(i, token)| {
            (!matches!(token.token, Token::Whitespace(_) | Token::EOF)).then_some(i)
        })
        .collect::<Vec<_>>();
    let mut replacements = Vec::new();
    for start in 0..positions.len() {
        if !matches!(&tokens[positions[start]].token, Token::Word(w) if w.quote_style.is_none() && w.value.eq_ignore_ascii_case("match"))
            || positions
                .get(start + 1)
                .is_none_or(|&i| tokens[i].token != Token::LParen)
        {
            continue;
        }
        let mut at = start + 2;
        let mut found = Vec::new();
        let mut internal = false;
        while let Some(&first) = positions.get(at) {
            let Token::Word(qualifier) = &tokens[first].token else {
                break;
            };
            at += 1;
            if positions
                .get(at)
                .is_some_and(|&i| tokens[i].token == Token::Period)
            {
                let Some(&last) = positions.get(at + 1) else {
                    break;
                };
                let Token::Word(column) = &tokens[last].token else {
                    break;
                };
                found.push((first, last, qualifier.value.clone(), column.value.clone()));
                at += 2;
            } else if qualifier.quote_style == Some('`')
                && crate::fulltext::internal_column_name(&qualifier.value)
            {
                internal = true;
            }
            let Some(&next) = positions.get(at) else {
                break;
            };
            if tokens[next].token == Token::Comma {
                at += 1;
                continue;
            }
            if tokens[next].token == Token::RParen
                && positions.get(at + 1).is_some_and(|&i| matches!(&tokens[i].token, Token::Word(w) if w.quote_style.is_none() && w.value.eq_ignore_ascii_case("against"))) {
                if internal && !canonical {
                    return Err(Error::unsupported("reserved internal MATCH column"));
                }
                replacements.extend(found);
            }
            break;
        }
    }
    for (first, last, qualifier, column) in replacements.into_iter().rev() {
        let ident = crate::fulltext::qualified_column(&qualifier, &column);
        if let Token::Word(word) = &mut tokens[first].token {
            word.value = ident.value;
            word.quote_style = ident.quote_style;
            word.keyword = Keyword::NoKeyword;
        }
        tokens.drain(first + 1..=last);
    }
    Ok(())
}

// sqlparser 0.53 calls the difference operator EXCEPT. Preserve identifiers,
// quoted names, function calls and spans, including those of snapshot leaves.
pub(super) fn normalize_set_minus(tokens: &mut [TokenWithSpan]) {
    for i in 0..tokens.len() {
        if !index_hint_word(tokens, i, "minus") {
            continue;
        }
        let mut next = next_index_hint_token(tokens, i + 1);
        if index_hint_word(tokens, next, "all") || index_hint_word(tokens, next, "distinct") {
            next = next_index_hint_token(tokens, next + 1);
        }
        if matches!(tokens.get(next).map(|t| &t.token), Some(Token::LParen)) {
            let previous = tokens[..i]
                .iter()
                .rev()
                .find(|t| !matches!(t.token, Token::Whitespace(_)));
            // A relation or projection can end in a bare identifier as well
            // as a closing parenthesis. Do not reinterpret a prefix function.
            if !matches!(
                previous.map(|t| &t.token),
                Some(Token::RParen | Token::Number(..) | Token::SingleQuotedString(_))
            ) && !matches!(previous.map(|t| &t.token), Some(Token::Word(w)) if w.quote_style.is_some() || w.keyword == Keyword::NoKeyword)
            {
                continue;
            }
            while matches!(tokens.get(next).map(|t| &t.token), Some(Token::LParen)) {
                next = next_index_hint_token(tokens, next + 1);
            }
        }
        if index_hint_word(tokens, next, "select")
            && let Token::Word(w) = &mut tokens[i].token
        {
            w.value = "EXCEPT".into();
            w.keyword = Keyword::EXCEPT;
        }
    }
}

// The fixed MO planner carries no cache decision from SQL_NO_CACHE. Consume
// it only among SELECT options and keep quoted identifiers on the usual path.
pub(super) fn normalize_select_no_cache(sql: &str, tokens: &mut [TokenWithSpan]) -> Result<()> {
    let mut options = false;
    let mut unexpected = None;
    for token in &mut *tokens {
        match &token.token {
            Token::Whitespace(_) | Token::EOF => {}
            Token::Word(word) if word.quote_style.is_none() => {
                if word.value.eq_ignore_ascii_case("SQL_NO_CACHE") {
                    if !options {
                        unexpected = Some(token.clone());
                        break;
                    }
                    token.token = Token::Whitespace(Whitespace::Space);
                } else if word.keyword == Keyword::SELECT {
                    options = true;
                } else if !matches!(word.keyword, Keyword::ALL | Keyword::DISTINCT) {
                    options = false;
                }
            }
            _ => options = false,
        }
    }
    if let Some(token) = unexpected {
        return Err(syntax_error(
            sql,
            tokens,
            &ParserError::ParserError("unexpected SQL_NO_CACHE".into()),
            token,
        ));
    }
    Ok(())
}

// sqlparser 0.53 has no ON DUPLICATE KEY IGNORE node. Remove that complete
// top-level suffix and normalize the parsed INSERT to the existing ignore AST;
// canonical SQL consequently uses the equivalent INSERT IGNORE spelling.
pub(super) fn normalize_duplicate_key_ignore_tokens(tokens: &mut Vec<TokenWithSpan>) -> bool {
    let positions = tokens
        .iter()
        .enumerate()
        .filter_map(|(index, token)| {
            (!matches!(token.token, Token::Whitespace(_) | Token::EOF)).then_some(index)
        })
        .collect::<Vec<_>>();
    let word = |index: usize, name: &str| {
        matches!(&tokens[index].token, Token::Word(word)
            if word.quote_style.is_none() && word.value.eq_ignore_ascii_case(name))
    };
    let mut depth = 0usize;
    let mut suffixes = Vec::new();
    for (n, &index) in positions.iter().enumerate() {
        match tokens[index].token {
            Token::RParen => {
                depth = depth.saturating_sub(1);
                continue;
            }
            Token::LParen => {
                depth += 1;
                continue;
            }
            _ => {}
        }
        if depth == 0
            && word(index, "on")
            && positions
                .get(n + 1)
                .is_some_and(|&next| word(next, "duplicate"))
            && positions.get(n + 2).is_some_and(|&next| word(next, "key"))
            && positions
                .get(n + 3)
                .is_some_and(|&next| word(next, "ignore"))
        {
            suffixes.push((index, positions[n + 3]));
        }
    }
    let [(start, end)] = suffixes.as_slice() else {
        return false;
    };
    tokens.drain(start..=end);
    true
}

// sqlparser's parse_in recognizes a subquery only when SELECT or WITH directly
// follows its outer parenthesis. Mark MO's parenthesized UNION left operand so
// the dialect can return the complete query to the existing IN normalization.
// Bracket-quoted marker words cannot be produced by the MySQL tokenizer.
pub(super) fn normalize_parenthesized_in_set_tokens(tokens: &mut Vec<TokenWithSpan>) {
    let positions = tokens
        .iter()
        .enumerate()
        .filter_map(|(index, token)| {
            (!matches!(token.token, Token::Whitespace(_) | Token::EOF)).then_some(index)
        })
        .collect::<Vec<_>>();
    let word = |index: usize, name: &str| {
        matches!(&tokens[index].token, Token::Word(word)
            if word.quote_style.is_none() && word.value.eq_ignore_ascii_case(name))
    };
    let mut markers = Vec::new();
    for (n, &index) in positions.iter().enumerate() {
        if !word(index, "in") {
            continue;
        }
        let Some(&outer) = positions.get(n + 1) else {
            continue;
        };
        let Some(&nested) = positions.get(n + 2) else {
            continue;
        };
        if tokens[outer].token != Token::LParen || tokens[nested].token != Token::LParen {
            continue;
        }
        let mut first = n + 2;
        while positions
            .get(first)
            .is_some_and(|&index| tokens[index].token == Token::LParen)
        {
            first += 1;
        }
        if !positions
            .get(first)
            .is_some_and(|&index| word(index, "select"))
        {
            continue;
        }
        let mut depth = 1usize;
        let mut parenthesized_set = false;
        for &index in &positions[n + 2..] {
            match tokens[index].token {
                Token::LParen => depth += 1,
                Token::RParen if depth == 1 => break,
                Token::RParen => depth -= 1,
                Token::Word(ref word)
                    if depth == 1
                        && word.quote_style.is_none()
                        && matches!(
                            word.keyword,
                            Keyword::UNION | Keyword::INTERSECT | Keyword::EXCEPT
                        ) =>
                {
                    parenthesized_set = true;
                    break;
                }
                _ => {}
            }
        }
        if parenthesized_set {
            markers.push(nested);
        }
    }
    for index in markers.into_iter().rev() {
        let mut marker = tokens[index].clone();
        marker.token = Token::Word(Word {
            value: PARENTHESIZED_IN_SET_MARKER.into(),
            quote_style: Some('['),
            keyword: Keyword::NoKeyword,
        });
        tokens.insert(index, marker);
    }
}

// sqlparser's CEIL/FLOOR AST accepts only an unsigned numeric scale and rejects
// columns, parameters, NULL and negative literals before binding. Use its
// ordinary Function AST so MO's overloads and constant-scale checks see all of
// these forms; quoted identifiers and non-call keywords keep their meaning.
pub(super) fn normalize_scaled_math_function_tokens(tokens: &mut [TokenWithSpan]) {
    let positions = tokens
        .iter()
        .enumerate()
        .filter_map(|(index, token)| {
            (!matches!(token.token, Token::Whitespace(_) | Token::EOF)).then_some(index)
        })
        .collect::<Vec<_>>();
    for (n, &index) in positions.iter().enumerate() {
        if !matches!(&tokens[index].token, Token::Word(word)
            if word.quote_style.is_none() && matches!(word.keyword, Keyword::CEIL | Keyword::FLOOR))
            || !positions
                .get(n + 1)
                .is_some_and(|&next| tokens[next].token == Token::LParen)
        {
            continue;
        }
        let Token::Word(word) = &mut tokens[index].token else {
            unreachable!()
        };
        word.keyword = Keyword::NoKeyword;
    }
}

// sqlparser accepts CAST(... AS SIGNED), but not MO's optional INT/INTEGER.
// Combine only the final type tokens inside a CAST. Conversely, sqlparser's
// INT32 cast type is absent from MO's grammar and must fail at parsing, before
// binding. Strings and projection aliases stay untouched.
pub(super) fn normalize_cast_integer_aliases(
    sql: &str,
    tokens: &mut Vec<TokenWithSpan>,
) -> Result<()> {
    let positions = tokens
        .iter()
        .enumerate()
        .filter_map(|(i, token)| (!matches!(token.token, Token::Whitespace(_))).then_some(i))
        .collect::<Vec<_>>();
    let word = |token: &Token, name: &str| {
        matches!(token, Token::Word(w)
        if w.quote_style.is_none() && w.value.eq_ignore_ascii_case(name))
    };
    let mut stack = Vec::new();
    let mut replacements = Vec::new();
    for (n, &index) in positions.iter().enumerate() {
        match tokens[index].token {
            Token::LParen => stack.push(n > 0 && word(&tokens[positions[n - 1]].token, "cast")),
            Token::RParen => {
                stack.pop();
            }
            _ if stack.last() == Some(&true)
                && word(&tokens[index].token, "as")
                && n + 1 < positions.len() =>
            {
                let alias = &tokens[positions[n + 1]].token;
                if matches!(alias, Token::Word(w) if w.value.eq_ignore_ascii_case("int32")) {
                    return Err(syntax_error(
                        sql,
                        tokens,
                        &ParserError::ParserError("invalid CAST type".into()),
                        tokens[positions[n + 1]].clone(),
                    ));
                }
                if n + 3 >= positions.len() {
                    continue;
                }
                let integer = &tokens[positions[n + 2]].token;
                if (word(alias, "signed") || word(alias, "unsigned"))
                    && (word(integer, "int") || word(integer, "integer"))
                    && matches!(tokens[positions[n + 3]].token, Token::RParen)
                    && let (Token::Word(alias), Token::Word(integer)) = (alias, integer)
                {
                    replacements.push((
                        positions[n + 1],
                        positions[n + 2],
                        format!("{} {}", alias.value, integer.value),
                    ));
                }
            }
            _ => {}
        }
    }
    for (alias, integer, value) in replacements.into_iter().rev() {
        tokens[alias].token = Token::Word(Word {
            value,
            quote_style: None,
            keyword: Keyword::NoKeyword,
        });
        tokens.remove(integer);
    }
    Ok(())
}

// sqlparser accepts DEFAULT CHARSET=<name> and COLLATE=<name> after CREATE
// TABLE, while MO also spells these options CHARACTER SET <name> and COLLATE
// <name>. Normalize only top-level table options; column declarations and
// query COLLATE expressions retain their native grammar and source spans.
pub(super) fn normalize_create_table_charset_tokens(tokens: &mut Vec<TokenWithSpan>) {
    let positions = tokens
        .iter()
        .enumerate()
        .filter_map(|(index, token)| {
            (!matches!(token.token, Token::Whitespace(_) | Token::EOF)).then_some(index)
        })
        .collect::<Vec<_>>();
    let word = |index: usize, name: &str| {
        matches!(&tokens[index].token, Token::Word(word)
            if word.quote_style.is_none() && word.value.eq_ignore_ascii_case(name))
    };
    let Some(first) = positions.first().copied() else {
        return;
    };
    if !word(first, "create")
        || !positions
            .iter()
            .copied()
            .take_while(|index| !matches!(tokens[*index].token, Token::LParen))
            .any(|index| word(index, "table"))
    {
        return;
    }
    let mut depth = 0usize;
    let mut definitions_done = false;
    let mut character_sets = Vec::new();
    let mut equals = Vec::new();
    for (n, index) in positions.iter().copied().enumerate() {
        match tokens[index].token {
            Token::LParen => depth += 1,
            Token::RParen => {
                depth = depth.saturating_sub(1);
                definitions_done |= depth == 0;
            }
            _ if definitions_done && depth == 0 => {
                let character_set = word(index, "character")
                    && positions.get(n + 1).is_some_and(|next| word(*next, "set"));
                let collation = word(index, "collate");
                if !character_set && !collation {
                    continue;
                }
                let value = if character_set { n + 2 } else { n + 1 };
                let Some(name) = positions.get(value).copied() else {
                    continue;
                };
                if !matches!(tokens[name].token, Token::Word(_)) {
                    continue;
                }
                if character_set {
                    character_sets.push((index, positions[n + 1]));
                }
                let mut token = tokens[index].clone();
                token.token = Token::Eq;
                equals.push((name, token));
            }
            _ => {}
        }
    }
    for (character, set) in character_sets {
        if let Token::Word(word) = &mut tokens[character].token {
            word.value = "DEFAULT".into();
            word.keyword = Keyword::DEFAULT;
        }
        if let Token::Word(word) = &mut tokens[set].token {
            word.value = "CHARSET".into();
            word.keyword = Keyword::CHARSET;
        }
    }
    for (index, token) in equals.into_iter().rev() {
        tokens.insert(index, token);
    }
}

// sqlparser 0.53 stores a CREATE TABLE AUTO_INCREMENT option as u32, while
// MO carries it as uint64. Preserve wider integer tokens outside that AST
// field and leave a zero placeholder for the supported-shape round trip.
pub(super) fn normalize_wide_auto_increment_start(tokens: &mut [TokenWithSpan]) -> Option<u64> {
    let positions = tokens
        .iter()
        .enumerate()
        .filter_map(|(index, token)| {
            (!matches!(token.token, Token::Whitespace(_) | Token::EOF)).then_some(index)
        })
        .collect::<Vec<_>>();
    let word = |index: usize, name: &str| {
        matches!(&tokens[index].token, Token::Word(word)
            if word.quote_style.is_none() && word.value.eq_ignore_ascii_case(name))
    };
    let first = positions.first().copied()?;
    if !word(first, "create")
        || !positions
            .iter()
            .copied()
            .take_while(|index| !matches!(tokens[*index].token, Token::LParen))
            .any(|index| word(index, "table"))
    {
        return None;
    }
    let mut depth = 0usize;
    let mut definitions_done = false;
    let mut replacement = None;
    for (n, index) in positions.iter().copied().enumerate() {
        match tokens[index].token {
            Token::LParen => depth += 1,
            Token::RParen => {
                depth = depth.saturating_sub(1);
                definitions_done |= depth == 0;
            }
            _ if definitions_done && depth == 0 => {
                if word(index, "as") || word(index, "select") {
                    break;
                }
                if !word(index, "auto_increment") {
                    continue;
                }
                let mut value = n + 1;
                if positions
                    .get(value)
                    .is_some_and(|next| tokens[*next].token == Token::Eq)
                {
                    value += 1;
                }
                let Some(value_index) = positions.get(value).copied() else {
                    continue;
                };
                let Token::Number(number, _) = &tokens[value_index].token else {
                    continue;
                };
                if number.parse::<u32>().is_ok() {
                    continue;
                }
                if let Ok(start) = number.parse::<u64>() {
                    replacement = Some((value_index, start));
                    break;
                }
            }
            _ => {}
        }
    }
    let (index, start) = replacement?;
    let Token::Number(number, _) = &mut tokens[index].token else {
        unreachable!();
    };
    *number = "0".into();
    Some(start)
}

// sqlparser 0.53 requires a constraint name after ALTER ... ADD CONSTRAINT.
// Remove only that redundant token from the unnamed PRIMARY KEY form.
pub(super) fn normalize_key_ddl_tokens(tokens: &mut Vec<TokenWithSpan>) {
    let positions = tokens
        .iter()
        .enumerate()
        .filter_map(|(index, token)| {
            (!matches!(token.token, Token::Whitespace(_) | Token::EOF)).then_some(index)
        })
        .collect::<Vec<_>>();
    let word = |index: usize, name: &str| {
        matches!(&tokens[index].token, Token::Word(word)
            if word.quote_style.is_none() && word.value.eq_ignore_ascii_case(name))
    };
    let Some(first) = positions.first().copied() else {
        return;
    };
    let table = positions.get(1).is_some_and(|index| word(*index, "table"));
    if !word(first, "alter") || !table {
        return;
    }
    let mut removals = Vec::new();
    for window in positions.windows(4) {
        if word(window[0], "add")
            && word(window[1], "constraint")
            && word(window[2], "primary")
            && word(window[3], "key")
        {
            removals.push(window[1]);
        }
    }
    for index in removals.into_iter().rev() {
        tokens.remove(index);
    }
}

struct ParsedIndexHint {
    end: usize,
    marker: String,
    indexes: Vec<TokenWithSpan>,
}

fn next_index_hint_token(tokens: &[TokenWithSpan], mut index: usize) -> usize {
    while index < tokens.len() && matches!(tokens[index].token, Token::Whitespace(_)) {
        index += 1;
    }
    index
}

fn index_hint_word(tokens: &[TokenWithSpan], index: usize, expected: &str) -> bool {
    matches!(tokens.get(index).map(|token| &token.token), Some(Token::Word(word))
        if word.quote_style.is_none() && word.value.eq_ignore_ascii_case(expected))
}

fn parse_index_hint(tokens: &[TokenWithSpan], start: usize) -> Option<ParsedIndexHint> {
    let action = ["use", "ignore", "force"]
        .into_iter()
        .find(|action| index_hint_word(tokens, start, action))?;
    let kind = next_index_hint_token(tokens, start + 1);
    if !index_hint_word(tokens, kind, "index") && !index_hint_word(tokens, kind, "key") {
        return None;
    }
    let mut cursor = next_index_hint_token(tokens, kind + 1);
    let mut scope = "";
    if index_hint_word(tokens, cursor, "for") {
        let subject = next_index_hint_token(tokens, cursor + 1);
        if index_hint_word(tokens, subject, "join") {
            scope = "_join";
            cursor = next_index_hint_token(tokens, subject + 1);
        } else {
            let by = next_index_hint_token(tokens, subject + 1);
            if !index_hint_word(tokens, by, "by") {
                return None;
            }
            if index_hint_word(tokens, subject, "order") {
                scope = "_order_by";
            } else if index_hint_word(tokens, subject, "group") {
                scope = "_group_by";
            } else {
                return None;
            }
            cursor = next_index_hint_token(tokens, by + 1);
        }
    }
    if !matches!(
        tokens.get(cursor).map(|token| &token.token),
        Some(Token::LParen)
    ) {
        return None;
    }
    cursor = next_index_hint_token(tokens, cursor + 1);
    let mut indexes = Vec::new();
    let mut after_comma = false;
    let end = loop {
        if matches!(
            tokens.get(cursor).map(|token| &token.token),
            Some(Token::RParen)
        ) {
            if after_comma {
                return None;
            }
            break cursor + 1;
        }
        if !matches!(
            tokens.get(cursor).map(|token| &token.token),
            Some(Token::Word(_))
        ) {
            return None;
        }
        indexes.push(tokens[cursor].clone());
        cursor = next_index_hint_token(tokens, cursor + 1);
        match tokens.get(cursor).map(|token| &token.token) {
            Some(Token::Comma) => {
                after_comma = true;
                cursor = next_index_hint_token(tokens, cursor + 1);
            }
            Some(Token::RParen) => break cursor + 1,
            _ => return None,
        }
    };
    Some(ParsedIndexHint {
        end,
        marker: format!("{INDEX_HINT_MARKER_PREFIX}{action}{scope}"),
        indexes,
    })
}

// sqlparser 0.53 exposes only MSSQL WITH (...) hints. Normalize MySQL's full
// index-hint grammar into bracket-quoted internal functions in that AST field;
// live MySQL tokenization cannot produce those markers itself.
pub(super) fn normalize_index_hint_tokens(tokens: &mut Vec<TokenWithSpan>) {
    let mut output = Vec::with_capacity(tokens.len());
    let mut cursor = 0;
    while cursor < tokens.len() {
        let Some(first) = parse_index_hint(tokens, cursor) else {
            output.push(tokens[cursor].clone());
            cursor += 1;
            continue;
        };
        let span = tokens[cursor].span;
        let mut hints = vec![first];
        let mut end = hints[0].end;
        loop {
            let next = next_index_hint_token(tokens, end);
            let Some(hint) = parse_index_hint(tokens, next) else {
                break;
            };
            end = hint.end;
            hints.push(hint);
        }
        macro_rules! push_token {
            ($token:expr) => {
                output.push(TokenWithSpan::new($token, span))
            };
        }
        push_token!(Token::make_keyword("WITH"));
        push_token!(Token::LParen);
        for (position, hint) in hints.into_iter().enumerate() {
            if position != 0 {
                push_token!(Token::Comma);
            }
            push_token!(Token::make_word(&hint.marker, Some('[')));
            push_token!(Token::LParen);
            for (index, name) in hint.indexes.into_iter().enumerate() {
                if index != 0 {
                    push_token!(Token::Comma);
                }
                output.push(name);
            }
            push_token!(Token::RParen);
        }
        push_token!(Token::RParen);
        cursor = end;
    }
    *tokens = output;
}

fn index_comment_literal(token: &Token) -> Option<String> {
    match token {
        Token::Word(Word {
            value,
            keyword: Keyword::NoKeyword,
            ..
        })
        | Token::SingleQuotedString(value)
        | Token::DoubleQuotedString(value)
        | Token::UnicodeStringLiteral(value) => Some(value.clone()),
        _ => None,
    }
}

// sqlparser 0.53 has no key-prefix storage in its index columns. Remove only
// decimal prefix lengths from key parts and retain them for the schema binder.
fn scan_index_prefixes(
    tokens: &[TokenWithSpan],
    positions: &[usize],
    depths: &[usize],
    open: usize,
    close: usize,
    removals: &mut Vec<usize>,
) -> Vec<Option<u32>> {
    let content_depth = depths[open] + 1;
    let mut prefixes = Vec::new();
    let mut start = open + 1;
    for cursor in open + 1..=close {
        let boundary = cursor == close
            || (depths[cursor] == content_depth
                && matches!(tokens[positions[cursor]].token, Token::Comma));
        if !boundary {
            continue;
        }
        let mut prefix = None;
        if start + 3 < cursor
            && matches!(tokens[positions[start + 1]].token, Token::LParen)
            && matches!(tokens[positions[start + 3]].token, Token::RParen)
            && let Token::Number(number, _) = &tokens[positions[start + 2]].token
            && let Ok(length) = number.parse::<u32>()
        {
            prefix = Some(length);
            removals.extend((1..=3).map(|offset| positions[start + offset]));
        }
        prefixes.push(prefix);
        start = cursor + 1;
    }
    if prefixes.iter().all(Option::is_none) {
        Vec::new()
    } else {
        prefixes
    }
}

// sqlparser 0.53 has no option storage on a plain table INDEX or CreateIndex.
// Strip only recognized trailing index options, retaining their values for the
// common schema binder. Unknown options remain in the token stream and fail the
// ordinary supported-shape check instead of being silently discarded.
fn scan_index_tail(
    tokens: &[TokenWithSpan],
    positions: &[usize],
    mut cursor: usize,
    end: usize,
    options: &mut IndexOptions,
    removals: &mut Vec<usize>,
) {
    let word = |index: usize, expected: &str| {
        matches!(&tokens[index].token, Token::Word(word)
            if word.quote_style.is_none() && word.value.eq_ignore_ascii_case(expected))
    };
    while cursor + 1 < end {
        let option = positions[cursor];
        let value = positions[cursor + 1];
        if word(option, "lists") {
            let (number, consumed) = if tokens[value].token == Token::Eq && cursor + 2 < end {
                (positions[cursor + 2], 3)
            } else {
                (value, 2)
            };
            let Token::Number(number, _) = &tokens[number].token else {
                break;
            };
            options.lists = Some(number.clone());
            removals.extend((0..consumed).map(|offset| positions[cursor + offset]));
            cursor += consumed;
            continue;
        }
        if word(option, "op_type")
            && let Some(op_type) = index_comment_literal(&tokens[value].token)
        {
            options.op_type = op_type;
            removals.extend([option, value]);
            cursor += 2;
            continue;
        }
        if word(option, "with")
            && word(value, "parser")
            && cursor + 2 < end
            && let Token::Word(parser) = &tokens[positions[cursor + 2]].token
            && parser.quote_style.is_none()
        {
            options.parser.clone_from(&parser.value);
            removals.extend([option, value, positions[cursor + 2]]);
            cursor += 3;
            continue;
        }
        if word(option, "comment")
            && let Some(comment) = index_comment_literal(&tokens[value].token)
        {
            options.comment = comment;
        } else if word(option, "using")
            && let Token::Word(algorithm) = &tokens[value].token
            && algorithm.quote_style.is_none()
        {
            // Preserve an unsupported algorithm through duplicate options so a
            // later BTREE cannot hide an earlier invalid declaration.
            if options.algorithm.is_empty()
                || (options.algorithm.eq_ignore_ascii_case("btree")
                    && !algorithm.value.eq_ignore_ascii_case("btree"))
            {
                options.algorithm.clone_from(&algorithm.value);
            }
        } else {
            break;
        }
        removals.extend([option, value]);
        cursor += 2;
    }
}

fn matching_index_rparen(
    tokens: &[TokenWithSpan],
    positions: &[usize],
    depths: &[usize],
    open: usize,
    end: usize,
) -> Option<usize> {
    (open + 1..end).find(|&cursor| {
        depths[cursor] == depths[open] + 1
            && matches!(tokens[positions[cursor]].token, Token::RParen)
    })
}

fn table_constraint_options(
    tokens: &[TokenWithSpan],
    positions: &[usize],
    depths: &[usize],
    start: usize,
    end: usize,
    removals: &mut Vec<usize>,
) -> Option<IndexOptions> {
    let word = |cursor: usize, expected: &str| {
        matches!(&tokens[positions[cursor]].token, Token::Word(word)
            if word.quote_style.is_none() && word.value.eq_ignore_ascii_case(expected))
    };
    let mut first = start;
    if first < end && word(first, "constraint") {
        first += 1;
        if first < end
            && ![
                "unique", "primary", "foreign", "check", "index", "key", "fulltext", "spatial",
            ]
            .iter()
            .any(|keyword| word(first, keyword))
        {
            first += 1;
        }
    }
    if first >= end
        || !(word(first, "unique")
            || word(first, "index")
            || word(first, "key")
            || word(first, "fulltext"))
    {
        return None;
    }
    let open = (first..end).find(|&cursor| {
        depths[cursor] == 1 && matches!(tokens[positions[cursor]].token, Token::LParen)
    })?;
    let close = matching_index_rparen(tokens, positions, depths, open, end)?;
    let mut options = IndexOptions {
        fulltext: word(first, "fulltext"),
        ..IndexOptions::default()
    };
    options.prefix_lengths = scan_index_prefixes(tokens, positions, depths, open, close, removals);
    if open >= first + 2 && word(open - 2, "using") {
        let algorithm = positions[open - 1];
        if let Token::Word(algorithm) = &tokens[algorithm].token
            && algorithm.quote_style.is_none()
        {
            options.algorithm.clone_from(&algorithm.value);
            removals.extend([positions[open - 2], positions[open - 1]]);
        }
    }
    scan_index_tail(tokens, positions, close + 1, end, &mut options, removals);
    Some(options)
}

pub(super) fn normalize_index_option_tokens(tokens: &mut Vec<TokenWithSpan>) -> Vec<IndexOptions> {
    let positions = tokens
        .iter()
        .enumerate()
        .filter_map(|(index, token)| {
            (!matches!(token.token, Token::Whitespace(_) | Token::EOF)).then_some(index)
        })
        .collect::<Vec<_>>();
    let mut depths = Vec::with_capacity(positions.len());
    let mut depth = 0usize;
    for &index in &positions {
        depths.push(depth);
        match tokens[index].token {
            Token::LParen => depth += 1,
            Token::RParen => depth = depth.saturating_sub(1),
            _ => {}
        }
    }
    let word = |cursor: usize, expected: &str| {
        positions.get(cursor).is_some_and(|&index| {
            matches!(&tokens[index].token, Token::Word(word)
                if word.quote_style.is_none() && word.value.eq_ignore_ascii_case(expected))
        })
    };
    let mut options = Vec::new();
    let mut removals = Vec::new();
    let create_table = word(0, "create")
        && positions.iter().enumerate().any(|(cursor, &index)| {
            depths[cursor] == 0
                && matches!(tokens[index].token, Token::LParen)
                && (1..cursor).any(|cursor| word(cursor, "table"))
        });
    if create_table {
        let outer = (1..positions.len()).find(|&cursor| {
            depths[cursor] == 0 && matches!(tokens[positions[cursor]].token, Token::LParen)
        });
        if let Some(outer) = outer {
            let mut start = outer + 1;
            let mut cursor = start;
            while cursor < positions.len() {
                let boundary = (depths[cursor] == 1
                    && matches!(tokens[positions[cursor]].token, Token::Comma))
                    || (depths[cursor] == 1
                        && matches!(tokens[positions[cursor]].token, Token::RParen));
                if boundary {
                    if let Some(index_options) = table_constraint_options(
                        tokens,
                        &positions,
                        &depths,
                        start,
                        cursor,
                        &mut removals,
                    ) {
                        options.push(index_options);
                    }
                    if matches!(tokens[positions[cursor]].token, Token::RParen) {
                        break;
                    }
                    start = cursor + 1;
                }
                cursor += 1;
            }
        }
    } else if word(0, "create")
        && (word(1, "index") || ((word(1, "unique") || word(1, "fulltext")) && word(2, "index")))
    {
        let index = if word(1, "index") { 1 } else { 2 };
        let on =
            (index + 1..positions.len()).find(|&cursor| depths[cursor] == 0 && word(cursor, "on"));
        if let Some(on) = on {
            let mut index_options = IndexOptions {
                fulltext: word(1, "fulltext"),
                ..IndexOptions::default()
            };
            if index_options.fulltext {
                removals.push(positions[1]);
            }
            // MO accepts CREATE INDEX name USING BTREE ON table (...), while
            // sqlparser only stores USING after the table name.
            if on >= 2 && word(on - 2, "using") {
                let algorithm = positions[on - 1];
                if let Token::Word(algorithm_word) = &tokens[algorithm].token
                    && algorithm_word.quote_style.is_none()
                {
                    index_options.algorithm.clone_from(&algorithm_word.value);
                    removals.extend([positions[on - 2], algorithm]);
                }
            }
            if let Some(open) = (on + 1..positions.len()).find(|&cursor| {
                depths[cursor] == 0 && matches!(tokens[positions[cursor]].token, Token::LParen)
            }) && let Some(close) =
                matching_index_rparen(tokens, &positions, &depths, open, positions.len())
            {
                index_options.prefix_lengths =
                    scan_index_prefixes(tokens, &positions, &depths, open, close, &mut removals);
                let end = (close + 1..positions.len())
                    .find(|&cursor| matches!(tokens[positions[cursor]].token, Token::SemiColon))
                    .unwrap_or(positions.len());
                scan_index_tail(
                    tokens,
                    &positions,
                    close + 1,
                    end,
                    &mut index_options,
                    &mut removals,
                );
            }
            options.push(index_options);
        }
    } else if word(0, "alter")
        && word(1, "table")
        && let Some(add) =
            (2..positions.len()).find(|&cursor| depths[cursor] == 0 && word(cursor, "add"))
        && let Some(open) = (add + 1..positions.len()).find(|&cursor| {
            depths[cursor] == 0 && matches!(tokens[positions[cursor]].token, Token::LParen)
        })
    {
        let mut first = add + 1;
        if word(first, "constraint") {
            first += 2;
        }
        if (word(first, "unique")
            || word(first, "index")
            || word(first, "key")
            || word(first, "fulltext"))
            && let Some(close) =
                matching_index_rparen(tokens, &positions, &depths, open, positions.len())
        {
            let end = (close + 1..positions.len())
                .find(|&cursor| {
                    depths[cursor] == 0
                        && matches!(
                            tokens[positions[cursor]].token,
                            Token::Comma | Token::SemiColon
                        )
                })
                .unwrap_or(positions.len());
            let mut index_options = IndexOptions {
                fulltext: word(first, "fulltext"),
                ..IndexOptions::default()
            };
            index_options.prefix_lengths =
                scan_index_prefixes(tokens, &positions, &depths, open, close, &mut removals);
            if open >= first + 2 && word(open - 2, "using") {
                let algorithm = positions[open - 1];
                if let Token::Word(algorithm) = &tokens[algorithm].token
                    && algorithm.quote_style.is_none()
                {
                    index_options.algorithm.clone_from(&algorithm.value);
                    removals.extend([positions[open - 2], positions[open - 1]]);
                }
            }
            scan_index_tail(
                tokens,
                &positions,
                close + 1,
                end,
                &mut index_options,
                &mut removals,
            );
            options.push(index_options);
        }
    }
    removals.sort_unstable();
    removals.dedup();
    for index in removals.into_iter().rev() {
        tokens.remove(index);
    }
    options
}

// sqlparser 0.53 has FLOAT(M) but unit DOUBLE/REAL, so native variants cannot
// retain MO's FLOAT/DOUBLE/REAL declaration arguments. Carry them through a
// transient custom type, then restore a canonical AST before shape validation.
pub(super) fn normalize_float_declaration_tokens(tokens: &mut Vec<TokenWithSpan>) {
    let positions = tokens
        .iter()
        .enumerate()
        .filter_map(|(index, token)| {
            (!matches!(token.token, Token::Whitespace(_) | Token::EOF)).then_some(index)
        })
        .collect::<Vec<_>>();
    let word = |index: usize, name: &str| {
        matches!(&tokens[index].token, Token::Word(word)
            if word.quote_style.is_none() && word.value.eq_ignore_ascii_case(name))
    };
    let first = positions.first().copied();
    let ddl = first.is_some_and(|first| {
        if word(first, "alter") {
            positions.get(1).is_some_and(|index| word(*index, "table"))
        } else if word(first, "create") {
            positions
                .iter()
                .copied()
                .take_while(|index| !matches!(tokens[*index].token, Token::LParen))
                .any(|index| word(index, "table"))
        } else {
            false
        }
    });
    if !ddl {
        return;
    }
    let mut replacements = Vec::new();
    for (n, start) in positions.iter().copied().enumerate() {
        let Some(name) = ["float", "double", "real"]
            .into_iter()
            .find(|name| word(start, name))
        else {
            continue;
        };
        let Some(open) = positions.get(n + 1).copied() else {
            continue;
        };
        if tokens[open].token != Token::LParen {
            continue;
        }
        let Some(precision) = positions.get(n + 2).copied() else {
            continue;
        };
        let Token::Number(precision_value, _) = &tokens[precision].token else {
            continue;
        };
        if precision_value.is_empty() || !precision_value.bytes().all(|b| b.is_ascii_digit()) {
            continue;
        }
        let mut scale = None;
        if positions
            .get(n + 3)
            .is_some_and(|index| tokens[*index].token == Token::Comma)
        {
            let Some(scale_index) = positions.get(n + 4).copied() else {
                continue;
            };
            let Token::Number(value, _) = &tokens[scale_index].token else {
                continue;
            };
            if value.is_empty() || !value.bytes().all(|b| b.is_ascii_digit()) {
                continue;
            }
            scale = Some((scale_index, value));
        }
        let consumed = if scale.is_some() { 5 } else { 3 };
        let Some(close) = positions.get(n + consumed).copied() else {
            continue;
        };
        if tokens[close].token != Token::RParen {
            continue;
        }
        let mut value = format!("__mors_{name}_{precision_value}");
        if let Some((_, scale)) = scale {
            value.push('_');
            value.push_str(scale);
        }
        replacements.push((start, close, value));
    }
    for (start, close, value) in replacements.into_iter().rev() {
        let mut replacement = tokens[start].clone();
        replacement.token = Token::Word(Word {
            value,
            quote_style: None,
            keyword: Keyword::NoKeyword,
        });
        tokens.splice(start..=close, [replacement]);
    }
}

fn restore_float_declaration(data_type: &mut DataType) {
    let DataType::Custom(name, sizes) = data_type else {
        return;
    };
    if name.0.len() != 1 || name.0[0].quote_style.is_some() || !sizes.is_empty() {
        return;
    }
    let value = &name.0[0].value;
    let Some((base, arguments)) = ["float", "double", "real"].into_iter().find_map(|base| {
        value
            .strip_prefix(&format!("__mors_{base}_"))
            .map(|args| (base, args))
    }) else {
        return;
    };
    let arguments = arguments.split('_').collect::<Vec<_>>();
    if !(1..=2).contains(&arguments.len())
        || arguments
            .iter()
            .any(|value| value.is_empty() || !value.bytes().all(|b| b.is_ascii_digit()))
    {
        return;
    }
    *data_type = DataType::Custom(
        ObjectName(vec![Ident::new(base)]),
        arguments.into_iter().map(str::to_owned).collect(),
    );
}

pub(super) fn restore_float_declarations(statement: &mut Statement) {
    match statement {
        Statement::CreateTable(create) => {
            for column in &mut create.columns {
                restore_float_declaration(&mut column.data_type);
            }
        }
        Statement::AlterTable { operations, .. } => {
            for operation in operations {
                match operation {
                    AlterTableOperation::AddColumn { column_def, .. } => {
                        restore_float_declaration(&mut column_def.data_type);
                    }
                    AlterTableOperation::ModifyColumn { data_type, .. } => {
                        restore_float_declaration(data_type);
                    }
                    _ => {}
                }
            }
        }
        _ => {}
    }
}

fn normalize_parenthesized_in_subquery(expr: &mut Expr) {
    let Expr::InList {
        expr: left,
        list,
        negated,
    } = expr
    else {
        return;
    };
    let [item] = list.as_slice() else {
        return;
    };
    let mut candidate = item;
    while let Expr::Nested(inner) = candidate {
        candidate = inner;
    }
    let Expr::Subquery(subquery) = candidate else {
        return;
    };
    let replacement = Expr::InSubquery {
        expr: left.clone(),
        subquery: subquery.clone(),
        negated: *negated,
    };
    *expr = replacement;
}

pub(super) struct NormalizeParenthesizedIn;
impl VisitorMut for NormalizeParenthesizedIn {
    type Break = ();

    fn pre_visit_expr(&mut self, expr: &mut Expr) -> ControlFlow<()> {
        // sqlparser parses IN ((SELECT ...)) as a one-item list; MO's recursive
        // select_with_parens keeps it a subquery. Normalize at the parse boundary
        // so live binding and sanitized-shape round trips observe the same AST.
        normalize_parenthesized_in_subquery(expr);
        ControlFlow::Continue(())
    }
}
