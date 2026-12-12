use super::{Cell, Error, MAX_SQL_REQUEST, Reply, Result, Session};
use crate::types::bad;
use sha1::{Digest, Sha1};
use sqlparser::{
    dialect::MySqlDialect,
    tokenizer::{Token, Tokenizer, Whitespace},
};

// Account DDL is a deliberately narrow subset. Reject unknown options rather
// than creating an account with different security or lifecycle semantics.
pub(super) fn execute(
    session: &mut Session,
    sql: &str,
    params: &[Cell],
    prepare: bool,
) -> Result<Option<Reply>> {
    let trimmed = sql.trim_start();
    if !trimmed
        .get(..6)
        .is_some_and(|s| s.eq_ignore_ascii_case("create"))
        && !trimmed
            .get(..4)
            .is_some_and(|s| s.eq_ignore_ascii_case("drop"))
        && !trimmed
            .get(..5)
            .is_some_and(|s| s.eq_ignore_ascii_case("alter"))
        && !trimmed
            .get(..4)
            .is_some_and(|s| s.eq_ignore_ascii_case("show"))
        && !trimmed.starts_with("/*")
        && !trimmed.starts_with("--")
        && !trimmed.starts_with('#')
    {
        return Ok(None);
    }
    if sql.len() > MAX_SQL_REQUEST {
        return Err(Error::resource("SQL exceeds 4 MiB"));
    }
    let Ok(raw) = Tokenizer::new(&MySqlDialect {}, sql).tokenize() else {
        return Ok(None);
    };
    let mut statement_started = false;
    let has_comment = raw.iter().any(|token| match token {
        Token::Whitespace(
            Whitespace::SingleLineComment { .. } | Whitespace::MultiLineComment(_),
        ) => statement_started,
        Token::Whitespace(_) => false,
        _ => {
            statement_started = true;
            false
        }
    });
    let tokens: Vec<_> = raw
        .into_iter()
        .filter(|t| !matches!(t, Token::Whitespace(_)))
        .collect();
    if keyword(tokens.first(), "show") && keyword(tokens.get(1), "accounts") {
        if session.principal.is_some() {
            return Err(super::roles::denied());
        }
        if has_comment || !params.is_empty() || prepare {
            return Err(Error::unsupported(
                "SHOW ACCOUNTS does not support inline comments, parameters or PREPARE",
            ));
        }
        let tail = &tokens[2..];
        let pattern = match tail.strip_suffix(&[Token::SemiColon]).unwrap_or(tail) {
            [] => None,
            [
                op,
                Token::SingleQuotedString(text) | Token::DoubleQuotedString(text),
            ] if keyword(Some(op), "like") => Some(text.as_str()),
            _ => return Err(bad("expected SHOW ACCOUNTS [LIKE pattern]")),
        };
        if session.tenant != 0 && pattern.is_some() {
            return Err(Error::new(
                1105,
                "HY000",
                "internal error: only sys account can use LIKE clause",
            ));
        }
        return super::accounts::show(session, pattern).map(Some);
    }
    let create = keyword(tokens.first(), "create");
    let alter = keyword(tokens.first(), "alter");
    if (!create && !alter && !keyword(tokens.first(), "drop")) || !keyword(tokens.get(1), "account")
    {
        return Ok(None);
    }
    if has_comment {
        return Err(Error::unsupported(
            "comments in account DDL are not implemented",
        ));
    }
    if session.principal.is_some() {
        return Err(super::roles::denied());
    }
    if session.tenant != 0 {
        return Err(super::roles::denied());
    }
    if session.transaction.is_some() || !session.autocommit {
        return Err(Error::unsupported(
            "account DDL in a transaction is not implemented",
        ));
    }
    let mut i = 2;
    if !create && !alter {
        if prepare || !params.is_empty() {
            return Err(Error::unsupported(
                "preparing DROP ACCOUNT is not implemented",
            ));
        }
        let if_exists = keyword(tokens.get(i), "if") && keyword(tokens.get(i + 1), "exists");
        if if_exists {
            i += 2;
        }
        let name = match tokens.get(i) {
            Some(Token::Word(w)) if matches!(w.quote_style, None | Some('`')) => {
                w.value.to_ascii_lowercase()
            }
            _ => return Err(bad("expected account name")),
        };
        i += 1;
        if tokens.get(i) == Some(&Token::SemiColon) {
            i += 1;
        }
        if i != tokens.len() {
            return Err(Error::unsupported("DROP ACCOUNT option is not implemented"));
        }
        session
            .engine
            .drop_account(&name, if_exists, &session.cancel)?;
        return Ok(Some(Reply::default()));
    }
    let if_exists = alter && keyword(tokens.get(i), "if") && keyword(tokens.get(i + 1), "exists");
    if if_exists {
        i += 2;
    }
    let if_not_exists = if create
        && keyword(tokens.get(i), "if")
        && keyword(tokens.get(i + 1), "not")
        && keyword(tokens.get(i + 2), "exists")
    {
        i += 3;
        true
    } else {
        false
    };
    let mut parameter_count = 0;
    let account = match tokens.get(i) {
        Some(Token::Word(w)) if matches!(w.quote_style, None | Some('`')) => {
            Some(w.value.to_ascii_lowercase())
        }
        Some(Token::Placeholder(mark)) if mark == "?" => {
            parameter(params, prepare, &mut parameter_count)?.map(str::to_ascii_lowercase)
        }
        _ => return Err(bad("expected account name")),
    };
    i += 1;
    if alter && keyword(tokens.get(i), "comment") {
        let Some(Token::SingleQuotedString(text) | Token::DoubleQuotedString(text)) =
            tokens.get(i + 1)
        else {
            return Err(bad("expected account comment string"));
        };
        super::accounts::validate_comment(text)?;
        end_alter(&tokens[i + 2..])?;
        if let Some(reply) = parameters(params, prepare, parameter_count)? {
            return Ok(Some(reply));
        }
        session.engine.alter_account(
            account
                .as_deref()
                .ok_or_else(|| bad("missing account parameter"))?,
            if_exists,
            super::accounts::AccountChange::Comment(text),
            &session.cancel,
        )?;
        return Ok(Some(Reply::default()));
    }
    if alter && (i == tokens.len() || tokens[i..] == [Token::SemiColon]) {
        return Err(Error::new(
            20101,
            "HY000",
            "internal error: at least one option at a time",
        ));
    }
    if alter && !keyword(tokens.get(i), "admin_name") {
        return Err(Error::unsupported(
            "ALTER ACCOUNT option is not implemented",
        ));
    }
    if !keyword(tokens.get(i), "admin_name") {
        return Err(bad("expected ADMIN_NAME"));
    }
    i += 1;
    if tokens.get(i) == Some(&Token::Eq) {
        i += 1;
    }
    let admin = match tokens.get(i) {
        Some(Token::Word(w)) if matches!(w.quote_style, None | Some('`')) => {
            Some(w.value.to_ascii_lowercase())
        }
        Some(Token::SingleQuotedString(s) | Token::DoubleQuotedString(s)) => {
            Some(s.trim().to_owned())
        }
        Some(Token::Placeholder(mark)) if mark == "?" => {
            parameter(params, prepare, &mut parameter_count)?.map(|s| s.trim().to_owned())
        }
        _ => return Err(bad("expected administrator name")),
    };
    i += 1;
    if !keyword(tokens.get(i), "identified") || !keyword(tokens.get(i + 1), "by") {
        return Err(Error::unsupported(
            "only IDENTIFIED BY password is implemented",
        ));
    }
    i += 2;
    let password = match tokens.get(i) {
        Some(Token::SingleQuotedString(s) | Token::DoubleQuotedString(s)) => Some(s.as_str()),
        Some(Token::Placeholder(mark)) if mark == "?" => {
            parameter(params, prepare, &mut parameter_count)?
        }
        _ => return Err(bad("expected nonempty account password")),
    };
    if alter && password.is_some_and(str::is_empty) {
        return Err(Error::new(
            20101,
            "HY000",
            "internal error: password is empty string",
        ));
    }
    if password.is_some_and(str::is_empty) {
        return Err(bad("expected nonempty account password"));
    }
    i += 1;
    if alter {
        end_alter(&tokens[i..])?;
    }
    if keyword(tokens.get(i), "open") {
        i += 1;
    }
    let comment = if keyword(tokens.get(i), "comment") {
        let Some(Token::SingleQuotedString(text) | Token::DoubleQuotedString(text)) =
            tokens.get(i + 1)
        else {
            return Err(bad("expected account comment string"));
        };
        super::accounts::validate_comment(text)?;
        i += 2;
        text.as_str()
    } else {
        ""
    };
    if tokens.get(i) == Some(&Token::SemiColon) {
        i += 1;
    }
    if i != tokens.len() {
        return Err(Error::unsupported(
            "CREATE ACCOUNT option is not implemented",
        ));
    }
    if let Some(reply) = parameters(params, prepare, parameter_count)? {
        return Ok(Some(reply));
    }
    let (Some(account), Some(admin), Some(password)) = (account, admin, password) else {
        return Err(bad("missing account parameter"));
    };
    let verifier: [u8; 20] = Sha1::digest(Sha1::digest(password.as_bytes())).into();
    if alter {
        session.engine.alter_account(
            &account,
            if_exists,
            super::accounts::AccountChange::Password {
                user: &admin,
                password,
                verifier,
            },
            &session.cancel,
        )?;
        return Ok(Some(Reply::default()));
    }
    match session
        .engine
        .create_account(&account, &admin, verifier, if_not_exists, comment)
    {
        Ok(_) => Ok(Some(Reply::default())),
        Err(err) if err.code == 1007 => Err(Error::new(
            1105,
            "HY000",
            format!("internal error: the tenant {account} exists"),
        )),
        Err(err) => Err(err),
    }
}

fn end_alter(tokens: &[Token]) -> Result<()> {
    if tokens.is_empty() || tokens == [Token::SemiColon] {
        return Ok(());
    }
    if ["comment", "suspend", "restricted", "open", "admin_name"]
        .iter()
        .any(|key| keyword(tokens.first(), key))
    {
        return Err(Error::new(
            20101,
            "HY000",
            "internal error: at most one option at a time",
        ));
    }
    Err(Error::unsupported(
        "ALTER ACCOUNT option is not implemented",
    ))
}

fn parameters(params: &[Cell], prepare: bool, parameter_count: usize) -> Result<Option<Reply>> {
    if prepare {
        if !params.is_empty() {
            return Err(bad("parameters supplied during prepare"));
        }
        return Ok(Some(Reply {
            parameters: parameter_count,
            ..Reply::default()
        }));
    }
    if params.len() != parameter_count {
        return Err(bad("incorrect number of account parameters"));
    }
    Ok(None)
}

// The value is never parsed as SQL, including when it names an account.
fn parameter<'a>(params: &'a [Cell], prepare: bool, count: &mut usize) -> Result<Option<&'a str>> {
    let index = *count;
    *count += 1;
    if prepare {
        return Ok(None);
    }
    match params.get(index) {
        Some(Cell::Text(value)) => Ok(Some(value)),
        _ => Err(bad("account parameter must be a string")),
    }
}

fn keyword(token: Option<&Token>, expected: &str) -> bool {
    matches!(token, Some(Token::Word(word)) if word.quote_style.is_none() && word.value.eq_ignore_ascii_case(expected))
}
