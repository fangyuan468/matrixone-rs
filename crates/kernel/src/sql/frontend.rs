//! Single-pass SQL leading-keyword router and shared token cache for early
//! session/admin command dispatch.
//!
//! Avoids re-tokenizing the same SQL across ten independent interceptors and
//! ensures leading SQL comments do not bypass early command routing.

use crate::types::{Error, MAX_SQL_REQUEST, Result};
use sqlparser::{
    dialect::MySqlDialect,
    tokenizer::{Token, Tokenizer, Whitespace},
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum EarlyRoute {
    Set,
    Show,
    AdminDdl,
    Restore,
    GrantRevoke,
    Prepare,
    Standard,
}

pub(crate) struct TokenizedSql {
    pub(crate) tokens: Vec<Token>,
    pub(crate) has_comments: bool,
    pub(crate) has_inline_comments: bool,
    pub(crate) has_interior_comments: bool,
}

impl TokenizedSql {
    pub(crate) fn word(token: Option<&Token>, expected: &str) -> bool {
        matches!(
            token,
            Some(Token::Word(w))
                if w.quote_style.is_none() && w.value.eq_ignore_ascii_case(expected)
        )
    }
}

pub(crate) struct PreparsedSql<'a> {
    sql: &'a str,
    route: EarlyRoute,
    tokenized: Option<Option<TokenizedSql>>,
}

impl<'a> PreparsedSql<'a> {
    pub(crate) fn inspect(sql: &'a str) -> Self {
        let route = classify_leading_keyword(sql);
        Self {
            sql,
            route,
            tokenized: None,
        }
    }

    #[inline]
    pub(crate) fn sql(&self) -> &'a str {
        self.sql
    }

    #[inline]
    pub(crate) fn route(&self) -> EarlyRoute {
        self.route
    }

    /// Tokenize once using `MySqlDialect` and cache the normalized token stream.
    /// Returns `Ok(None)` when the SQL cannot be tokenized by `MySqlDialect`
    /// (allowing downstream custom dialects such as `UserDialect` to retry).
    pub(crate) fn tokens(&mut self) -> Result<Option<&TokenizedSql>> {
        if self.tokenized.is_none() {
            if self.sql.len() > MAX_SQL_REQUEST {
                return Err(Error::resource("SQL exceeds 4 MiB"));
            }
            let parsed = match Tokenizer::new(&MySqlDialect {}, self.sql).tokenize() {
                Ok(raw) => {
                    let statement_end = raw.iter().rposition(|token| {
                        !matches!(token, Token::Whitespace(_) | Token::SemiColon)
                    });
                    let mut has_comments = false;
                    let mut has_inline_comments = false;
                    let mut has_interior_comments = false;
                    let mut statement_started = false;
                    let mut tokens = Vec::with_capacity(raw.len());
                    for (index, token) in raw.into_iter().enumerate() {
                        match token {
                            Token::Whitespace(Whitespace::SingleLineComment { .. }) => {
                                has_comments = true;
                                if statement_started {
                                    has_inline_comments = true;
                                    if statement_end.is_some_and(|end| index < end) {
                                        has_interior_comments = true;
                                    }
                                }
                            }
                            Token::Whitespace(Whitespace::MultiLineComment(comment)) => {
                                has_comments = true;
                                if statement_started {
                                    has_inline_comments = true;
                                    if comment.starts_with('!')
                                        || statement_end.is_some_and(|end| index < end)
                                    {
                                        has_interior_comments = true;
                                    }
                                }
                            }
                            Token::Whitespace(_) | Token::EOF => {}
                            other => {
                                statement_started = true;
                                tokens.push(other);
                            }
                        }
                    }
                    if tokens.last() == Some(&Token::SemiColon) {
                        tokens.pop();
                    }
                    Some(TokenizedSql {
                        tokens,
                        has_comments,
                        has_inline_comments,
                        has_interior_comments,
                    })
                }
                Err(_) => None,
            };
            self.tokenized = Some(parsed);
        }
        Ok(self.tokenized.as_ref().and_then(|opt| opt.as_ref()))
    }
}

/// Skip leading whitespace and ordinary SQL comments (`/* ... */`, `-- ...`, `# ...`)
/// without skipping MySQL executable comments (`/*!...*/`) to extract the first
/// ASCII keyword in O(1) allocations.
fn leading_keyword(sql: &str) -> &str {
    let bytes = sql.as_bytes();
    let len = bytes.len();
    let mut i = 0;
    loop {
        while i < len && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i + 1 < len && bytes[i] == b'/' && bytes[i + 1] == b'*' {
            // Do not skip MySQL executable comments (`/*!...*/`).
            if i + 2 < len && bytes[i + 2] == b'!' {
                break;
            }
            i += 2;
            let mut closed = false;
            while i + 1 < len {
                if bytes[i] == b'*' && bytes[i + 1] == b'/' {
                    i += 2;
                    closed = true;
                    break;
                }
                i += 1;
            }
            if !closed {
                return "";
            }
            continue;
        }
        if i + 1 < len
            && bytes[i] == b'-'
            && bytes[i + 1] == b'-'
            && (i + 2 == len || bytes[i + 2].is_ascii_whitespace() || bytes[i + 2] == b'-')
        {
            i += 2;
            while i < len && bytes[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        if i < len && bytes[i] == b'#' {
            i += 1;
            while i < len && bytes[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        break;
    }
    let start = i;
    while i < len && bytes[i].is_ascii_alphabetic() {
        i += 1;
    }
    &sql[start..i]
}

fn classify_leading_keyword(sql: &str) -> EarlyRoute {
    let word = leading_keyword(sql);
    if word.eq_ignore_ascii_case("set") {
        EarlyRoute::Set
    } else if word.eq_ignore_ascii_case("show") {
        EarlyRoute::Show
    } else if word.eq_ignore_ascii_case("create")
        || word.eq_ignore_ascii_case("drop")
        || word.eq_ignore_ascii_case("alter")
    {
        EarlyRoute::AdminDdl
    } else if word.eq_ignore_ascii_case("restore") {
        EarlyRoute::Restore
    } else if word.eq_ignore_ascii_case("grant") || word.eq_ignore_ascii_case("revoke") {
        EarlyRoute::GrantRevoke
    } else if word.eq_ignore_ascii_case("prepare")
        || word.eq_ignore_ascii_case("execute")
        || word.eq_ignore_ascii_case("deallocate")
    {
        EarlyRoute::Prepare
    } else {
        EarlyRoute::Standard
    }
}

pub(crate) fn session_integer_target(token: Option<&Token>) -> Option<&'static str> {
    let Token::Word(name) = token? else {
        return None;
    };
    if name.quote_style.is_some() {
        return None;
    }
    crate::variables::session_integer_name(name.value.strip_prefix("@@").unwrap_or(&name.value))
}

pub(crate) fn session_assignment_scope(tokens: &[Token]) -> Option<(usize, bool)> {
    if !TokenizedSql::word(tokens.first(), "set") {
        return None;
    }
    let scope = tokens.get(1);
    if TokenizedSql::word(scope, "global")
        || TokenizedSql::word(scope, "session")
        || TokenizedSql::word(scope, "local")
    {
        Some((2, TokenizedSql::word(scope, "global")))
    } else if TokenizedSql::word(scope, "@@global")
        || TokenizedSql::word(scope, "@@session")
        || (TokenizedSql::word(scope, "@@local")
            && (session_integer_target(tokens.get(3)).is_some()
                || tokens.get(3).is_some_and(|token| {
                    matches!(
                        token,
                        Token::Word(word)
                            if crate::variables::transaction_isolation_name(&word.value)
                    )
                })))
    {
        (tokens.get(2) == Some(&Token::Period)).then(|| (3, TokenizedSql::word(scope, "@@global")))
    } else {
        Some((1, false))
    }
}

pub(crate) fn is_session_integer_assignment(sql: &str) -> bool {
    let Ok(mut tokens) = Tokenizer::new(&MySqlDialect {}, sql).tokenize() else {
        return false;
    };
    tokens.retain(|t| !matches!(t, Token::Whitespace(_)));
    session_assignment_scope(&tokens).is_some_and(|(index, _)| {
        session_integer_target(tokens.get(index)).is_some()
            && tokens.get(index + 1) == Some(&Token::Eq)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn leading_comments_route_to_exact_early_category() {
        assert_eq!(
            PreparsedSql::inspect("/* trace */ SET ROLE r1").route(),
            EarlyRoute::Set
        );
        assert_eq!(
            PreparsedSql::inspect("-- header\n# tag\n  SHOW VARIABLES LIKE 'x'").route(),
            EarlyRoute::Show
        );
        assert_eq!(
            PreparsedSql::inspect("/* c */ CREATE ACCOUNT a ADMIN_NAME 'u' IDENTIFIED BY 'p'")
                .route(),
            EarlyRoute::AdminDdl
        );
        assert_eq!(
            PreparsedSql::inspect("/* c */ RESTORE DATABASE d FROM PITR p").route(),
            EarlyRoute::Restore
        );
        assert_eq!(
            PreparsedSql::inspect("GRANT SELECT ON t TO r").route(),
            EarlyRoute::GrantRevoke
        );
        assert_eq!(
            PreparsedSql::inspect("PREPARE s FROM 'SELECT 1'").route(),
            EarlyRoute::Prepare
        );
    }

    #[test]
    fn standard_dml_and_queries_skip_early_tokenization() {
        for sql in [
            "SELECT * FROM t WHERE id = 1",
            "/* cloud_user */ SELECT 1",
            "INSERT INTO t VALUES (1)",
            "UPDATE t SET a = 1",
            "DELETE FROM t WHERE a = 1",
            "BEGIN",
            "COMMIT",
            "/*!40101 SET @a = 1 */",
        ] {
            let preparsed = PreparsedSql::inspect(sql);
            assert_eq!(preparsed.route(), EarlyRoute::Standard, "sql={sql}");
            assert!(preparsed.tokenized.is_none());
        }
    }

    #[test]
    fn shared_token_cache_tracks_comments() {
        let mut preparsed = PreparsedSql::inspect("/* lead */ SET ROLE r1;");
        let first = preparsed.tokens().unwrap().unwrap();
        assert!(first.has_comments);
        assert!(!first.has_inline_comments);
        assert_eq!(first.tokens.len(), 3);
        assert!(TokenizedSql::word(first.tokens.first(), "set"));
        assert!(TokenizedSql::word(first.tokens.get(1), "role"));

        let mut inline = PreparsedSql::inspect("SET /* mid */ ROLE r1;");
        let mid = inline.tokens().unwrap().unwrap();
        assert!(mid.has_comments);
        assert!(mid.has_inline_comments);

        let mut plain = PreparsedSql::inspect("SET ROLE r1;");
        let second = plain.tokens().unwrap().unwrap();
        assert!(!second.has_comments);
        assert!(!second.has_inline_comments);
        assert_eq!(second.tokens.len(), 3);
    }
}
