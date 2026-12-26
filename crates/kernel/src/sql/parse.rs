use super::command::{Command, RankMode};
use super::dialect::{ExpressionDepth, MoDialect, index_identifier, syntax_error, tokenize};
use super::normalize::{
    NormalizeParenthesizedIn, normalize_cast_integer_aliases,
    normalize_create_table_charset_tokens, normalize_duplicate_key_ignore_tokens,
    normalize_float_declaration_tokens, normalize_fulltext_columns, normalize_index_hint_tokens,
    normalize_index_option_tokens, normalize_key_ddl_tokens, normalize_parenthesized_in_set_tokens,
    normalize_rank, normalize_scaled_math_function_tokens, normalize_select_no_cache,
    normalize_set_minus, normalize_wide_auto_increment_start, restore_float_declarations,
};
use super::snapshot::{attach_snapshots, normalize_snapshot_tokens};
use crate::schema::ident;
use crate::types::*;
use sqlparser::ast::*;
use sqlparser::dialect::{Dialect, MySqlDialect};
use sqlparser::keywords::Keyword;
use sqlparser::parser::{Parser, ParserError};
use sqlparser::tokenizer::{Token, TokenWithSpan, Tokenizer, Whitespace};
use std::collections::BTreeMap;
use std::ops::ControlFlow;

pub(crate) fn parse(sql: &str) -> Result<Statement> {
    parse_with_legacy_strings(sql, false)
}

// Definitions written by older versions were serialized with sqlparser's old
// unescaping. Continue interpreting those definitions exactly as before.
pub(crate) fn parse_legacy(sql: &str) -> Result<Statement> {
    parse_with_legacy_strings(sql, true)
}

fn parse_with_legacy_strings(sql: &str, legacy: bool) -> Result<Statement> {
    parse_with_dialect(sql, legacy, false)
}

pub(super) fn parse_details(
    sql: &str,
    legacy: bool,
) -> Result<(Statement, Vec<IndexOptions>, Option<u64>, bool)> {
    parse_details_with_dialect(sql, legacy, false)
}

pub(super) fn parse_with_dialect(sql: &str, legacy: bool, canonical: bool) -> Result<Statement> {
    parse_details_with_dialect(sql, legacy, canonical).map(|(statement, _, _, _)| statement)
}

fn parse_details_with_dialect(
    sql: &str,
    legacy: bool,
    canonical: bool,
) -> Result<(Statement, Vec<IndexOptions>, Option<u64>, bool)> {
    let mut mo_dialect = MoDialect {
        canonical,
        create_table_column_pairs: false,
    };
    let mut tokens = if canonical {
        let dialect: &dyn Dialect = if legacy {
            &MySqlDialect {}
        } else {
            &mo_dialect
        };
        Tokenizer::new(dialect, sql)
            .tokenize_with_location()
            .map_err(|e| bad(e.to_string()))?
    } else {
        tokenize(sql, legacy)?
    };
    // sqlparser's MySQL dialect accepts EXPLAIN t but not EXPLAIN TABLE t.
    // Normalize only the leading keyword and verify the parsed statement below
    // so a query cannot be accepted in place of a table name.
    let mut explain_table = false;
    if !legacy {
        let positions = tokens
            .iter()
            .enumerate()
            .filter_map(|(i, token)| {
                (!matches!(token.token, Token::Whitespace(_) | Token::EOF)).then_some(i)
            })
            .take(2)
            .collect::<Vec<_>>();
        if let [first, second] = positions.as_slice()
            && matches!(&tokens[*first].token, Token::Word(w) if w.quote_style.is_none() && w.keyword == Keyword::EXPLAIN)
            && matches!(&tokens[*second].token, Token::Word(w) if w.quote_style.is_none() && w.keyword == Keyword::TABLE)
        {
            tokens.remove(*second);
            explain_table = true;
        }
    }
    let mut extracted_index_options = Vec::new();
    let mut wide_auto_increment_start = None;
    let mut duplicate_key_ignore = false;
    let mut snapshot_hints = BTreeMap::new();
    let mut rank = None;
    if !legacy {
        normalize_select_no_cache(sql, &mut tokens)?;
        normalize_set_minus(&mut tokens);
        normalize_fulltext_columns(&mut tokens, canonical)?;
        rank = normalize_rank(&mut tokens)?;
        snapshot_hints = normalize_snapshot_tokens(&mut tokens)?;
        // MO Lexer.toFloat rejects overflowing scientific literals before
        // binding. Keep exact DECIMAL literals and persisted legacy SQL on
        // their existing paths; report this lexer failure at the numeric span.
        for token in &tokens {
            if let Token::Number(number, _) = &token.token
                && number.contains(['e', 'E'])
                && number.parse::<f64>().is_ok_and(|value| !value.is_finite())
            {
                return Err(syntax_error(
                    sql,
                    &tokens,
                    &ParserError::ParserError("floating literal overflow".into()),
                    token.clone(),
                ));
            }
        }
        normalize_cast_integer_aliases(sql, &mut tokens)?;
        normalize_create_table_charset_tokens(&mut tokens);
        wide_auto_increment_start = normalize_wide_auto_increment_start(&mut tokens);
        normalize_key_ddl_tokens(&mut tokens);
        extracted_index_options = normalize_index_option_tokens(&mut tokens);
        normalize_index_hint_tokens(&mut tokens);
        normalize_float_declaration_tokens(&mut tokens);
        normalize_parenthesized_in_set_tokens(&mut tokens);
        duplicate_key_ignore = normalize_duplicate_key_ignore_tokens(&mut tokens);
        normalize_scaled_math_function_tokens(&mut tokens);
        for token in &mut tokens {
            if let Token::Word(word) = &token.token
                && word.quote_style.is_none()
                && let Some(bits) = word
                    .value
                    .strip_prefix("0b")
                    .or_else(|| word.value.strip_prefix("0B"))
            {
                // MO treats both 0b... and B'...' as byte strings. Keep the
                // digits until binding; converting to an integer here loses
                // leading zero bytes and changes HEX/length/string results.
                if bits.is_empty() {
                    return Err(bad("empty 0b literal"));
                }
                crate::string_functions::bit_literal(bits)?;
                token.token = Token::SingleQuotedByteStringLiteral(bits.to_owned());
            }
        }
    }
    // Restrict the column option hook to CREATE TABLE so ALTER and other
    // consumers of sqlparser's column grammar keep their own syntax checks.
    let mut leading = tokens.iter().filter_map(|token| match &token.token {
        Token::Whitespace(_) => None,
        Token::Word(word) if word.quote_style.is_none() => Some(word.keyword),
        _ => Some(Keyword::NoKeyword),
    });
    mo_dialect.create_table_column_pairs = leading.next() == Some(Keyword::CREATE)
        && match leading.next() {
            Some(Keyword::TABLE) => true,
            Some(Keyword::TEMPORARY) => leading.next() == Some(Keyword::TABLE),
            _ => false,
        };
    let locations = (!legacy).then(|| tokens.clone());
    let dialect: &dyn Dialect = if legacy {
        &MySqlDialect {}
    } else {
        &mo_dialect
    };
    let mut parser = Parser::new(dialect)
        .with_recursion_limit(24)
        .with_tokens_with_locations(tokens);
    let mut statements = parser.parse_statements().map_err(|error| {
        if let Some(tokens) = &locations {
            syntax_error(sql, tokens, &error, parser.peek_token())
        } else {
            bad(error.to_string())
        }
    })?;
    if statements.len() != 1 {
        return Err(Error::unsupported("exactly one SQL statement is required"));
    }
    let mut statement = statements.remove(0);
    if explain_table && !matches!(statement, Statement::ExplainTable { .. }) {
        return Err(bad("EXPLAIN TABLE requires a table name"));
    }
    struct QuerySyntax<'a> {
        sql: &'a str,
        tokens: Option<&'a [TokenWithSpan]>,
    }
    impl Visitor for QuerySyntax<'_> {
        type Break = Error;
        fn pre_visit_expr(&mut self, expr: &Expr) -> ControlFlow<Error> {
            if let (Some(tokens), Expr::Function(function)) = (self.tokens, expr)
                && let FunctionArguments::List(args) = &function.args
                && args.args.len() > 1
                && let [name] = function.name.0.as_slice()
                && name.quote_style.is_none()
                && matches!(
                    name.value.to_ascii_lowercase().as_str(),
                    "median" | "bit_and" | "bit_or" | "bit_xor"
                )
                && let Some(comma) = first_argument_delimiter(tokens, name)
            {
                return ControlFlow::Break(syntax_error(
                    self.sql,
                    tokens,
                    &ParserError::ParserError("single-expression aggregate".into()),
                    comma.clone(),
                ));
            }
            ControlFlow::Continue(())
        }
        fn pre_visit_query(&mut self, query: &Query) -> ControlFlow<Error> {
            if !query.limit_by.is_empty() {
                ControlFlow::Break(Error::unsupported("LIMIT BY is not implemented"))
            } else {
                ControlFlow::Continue(())
            }
        }
    }
    if let ControlFlow::Break(error) = statement.visit(&mut QuerySyntax {
        sql,
        tokens: locations.as_deref().filter(|_| !canonical),
    }) {
        return Err(error);
    }
    if let Some(rank) = rank {
        let Statement::Query(query) = &mut statement else {
            return Err(Error::unsupported("BY RANK requires a root SELECT"));
        };
        let SetExpr::Select(select) = query.body.as_ref() else {
            return Err(Error::unsupported("BY RANK requires SELECT LIMIT"));
        };
        if query.limit.is_none() {
            return Err(Error::unsupported("BY RANK requires SELECT LIMIT"));
        }
        if query.with.is_some()
            || select.from.len() != 1
            || !select.from[0].joins.is_empty()
            || !matches!(select.from[0].relation, TableFactor::Table { .. })
        {
            return Err(Error::unsupported(
                "BY RANK currently requires one base table",
            ));
        }
        query.limit_by.push(Expr::Value(Value::Number(
            match rank {
                RankMode::Pre => "0",
                RankMode::Post => "1",
                RankMode::Force => "2",
                RankMode::Default => "3",
            }
            .into(),
            false,
        )));
    }
    if duplicate_key_ignore {
        let Statement::Insert(insert) = &mut statement else {
            return Err(bad("ON DUPLICATE KEY IGNORE requires INSERT"));
        };
        if insert.ignore || insert.on.is_some() {
            return Err(Error::unsupported(
                "INSERT IGNORE with a conflict clause is not implemented",
            ));
        }
        insert.ignore = true;
    }
    let _ = VisitMut::visit(&mut statement, &mut NormalizeParenthesizedIn);
    if !legacy {
        restore_float_declarations(&mut statement);
    }
    let snapshot_syntax = !snapshot_hints.is_empty();
    if snapshot_syntax {
        attach_snapshots(&mut statement, snapshot_hints)?;
    }
    if let ControlFlow::Break(error) = statement.visit(&mut ExpressionDepth::new()) {
        return Err(bad(error.message()));
    }
    Ok((
        statement,
        extracted_index_options,
        wide_auto_increment_start,
        snapshot_syntax,
    ))
}

// MO's grammar stops at the first argument separator. Only visit a call
// already parsed as multi-argument, retaining nested expressions and spans.
fn first_argument_delimiter<'a>(
    tokens: &'a [TokenWithSpan],
    name: &Ident,
) -> Option<&'a TokenWithSpan> {
    let start = tokens.iter().position(|t| t.span == name.span)?;
    let mut depth = 0usize;
    for token in &tokens[start + 1..] {
        match token.token {
            Token::LParen | Token::LBracket => depth += 1,
            Token::RParen | Token::RBracket if depth <= 1 => return None,
            Token::RParen | Token::RBracket => depth -= 1,
            Token::Comma if depth == 1 => return Some(token),
            _ => {}
        }
    }
    None
}

// sqlparser treats SHOW INDEX as ShowVariable and silently discards punctuation.
// Parse this small grammar strictly so filters and extra statements are never ignored.
pub(super) fn show_index(sql: &str) -> Result<Option<ObjectName>> {
    let dialect = MySqlDialect {};
    let mut parser = Parser::new(&dialect)
        .try_with_sql(sql)
        .map_err(|error| bad(error.to_string()))?;
    if !parser.parse_keyword(Keyword::SHOW) {
        return Ok(None);
    }
    let index = matches!(parser.next_token().token, Token::Word(word)
        if word.quote_style.is_none()
            && ["INDEX", "INDEXES", "KEYS"].iter().any(|name| word.value.eq_ignore_ascii_case(name)));
    if !index {
        return Ok(None);
    }
    // MySQL executable comments are not ordinary whitespace. Until their
    // semantics are implemented, do not silently ignore them here.
    if Tokenizer::new(&dialect, sql)
        .tokenize()
        .map_err(|error| bad(error.to_string()))?
        .iter()
        .any(|token| matches!(token, Token::Whitespace(Whitespace::MultiLineComment(comment)) if comment.starts_with('!')))
    {
        return Err(Error::unsupported("executable comments are not implemented"));
    }
    if !(parser.parse_keyword(Keyword::FROM) || parser.parse_keyword(Keyword::IN)) {
        return Err(bad("expected FROM or IN after SHOW INDEX"));
    }
    let first = index_identifier(&mut parser, "SHOW INDEX")?;
    let mut parts = if parser.consume_token(&Token::Period) {
        vec![first, index_identifier(&mut parser, "SHOW INDEX")?]
    } else {
        vec![first]
    };
    if parser.parse_keyword(Keyword::FROM) || parser.parse_keyword(Keyword::IN) {
        let database = index_identifier(&mut parser, "SHOW INDEX")?;
        let table = parts.pop().expect("table identifier exists");
        parts = vec![database, table];
    }
    let _ = parser.consume_token(&Token::SemiColon);
    if parser.peek_token().token != Token::EOF {
        return Err(Error::unsupported(
            "SHOW INDEX filter or clause is not implemented",
        ));
    }
    Ok(Some(ObjectName(parts)))
}

// sqlparser's MySQL DROP INDEX grammar does not accept the required ON table.
pub(super) fn drop_index(sql: &str) -> Result<Option<Command>> {
    let dialect = MySqlDialect {};
    let mut parser = Parser::new(&dialect)
        .try_with_sql(sql)
        .map_err(|error| bad(error.to_string()))?;
    if !parser.parse_keyword(Keyword::DROP) || !parser.parse_keyword(Keyword::INDEX) {
        return Ok(None);
    }
    if Tokenizer::new(&dialect, sql)
        .tokenize()
        .map_err(|error| bad(error.to_string()))?
        .iter()
        .any(|token| matches!(token, Token::Whitespace(Whitespace::MultiLineComment(comment)) if comment.starts_with('!')))
    {
        return Err(Error::unsupported("executable comments are not implemented"));
    }
    let if_exists = parser.parse_keyword(Keyword::IF);
    if if_exists && !parser.parse_keyword(Keyword::EXISTS) {
        return Err(bad("expected EXISTS after IF"));
    }
    let name = ident(&index_identifier(&mut parser, "DROP INDEX")?.value)?;
    if !parser.parse_keyword(Keyword::ON) {
        return Err(bad("expected ON after index name"));
    }
    let first = index_identifier(&mut parser, "DROP INDEX")?;
    let parts = if parser.consume_token(&Token::Period) {
        vec![first, index_identifier(&mut parser, "DROP INDEX")?]
    } else {
        vec![first]
    };
    let _ = parser.consume_token(&Token::SemiColon);
    if parser.peek_token().token != Token::EOF {
        return Err(Error::unsupported("DROP INDEX clause is not implemented"));
    }
    Ok(Some(Command::DropIndex(ObjectName(parts), name, if_exists)))
}
