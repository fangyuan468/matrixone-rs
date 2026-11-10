use super::{Cell, Error, MAX_REQUEST, Reply, Result, Session};
use crate::types::bad;
use sha1::{Digest, Sha1};
use sqlparser::{
    dialect::MySqlDialect,
    tokenizer::{Token, Tokenizer, Whitespace},
};

// Only these account-admin statements are implemented. Unsupported grants do
// not create a partial privilege record or turn a regular user into an admin.
pub(super) fn execute(
    session: &mut Session,
    sql: &str,
    params: &[Cell],
    prepare: bool,
) -> Result<Option<Reply>> {
    let first = sql
        .trim_start()
        .split(|c: char| !c.is_ascii_alphabetic())
        .next()
        .unwrap_or("");
    if !["create", "drop", "grant", "revoke"]
        .iter()
        .any(|s| first.eq_ignore_ascii_case(s))
    {
        return Ok(None);
    }
    if sql.len() > MAX_REQUEST {
        return Err(Error::resource("SQL exceeds 64 KiB"));
    }
    let Ok(raw) = Tokenizer::new(&MySqlDialect {}, sql).tokenize() else {
        return Ok(None);
    };
    let comments = raw.iter().any(|t| {
        matches!(
            t,
            Token::Whitespace(
                Whitespace::SingleLineComment { .. } | Whitespace::MultiLineComment(_)
            )
        )
    });
    let mut tokens = raw
        .into_iter()
        .filter(|t| !matches!(t, Token::Whitespace(_)))
        .collect::<Vec<_>>();
    if tokens.last() == Some(&Token::SemiColon) {
        tokens.pop();
    }
    let create_role = keyword(tokens.first(), "create") && keyword(tokens.get(1), "role");
    let create_user = keyword(tokens.first(), "create") && keyword(tokens.get(1), "user");
    let drop_role = keyword(tokens.first(), "drop") && keyword(tokens.get(1), "role");
    let drop_user = keyword(tokens.first(), "drop") && keyword(tokens.get(1), "user");
    let grant = keyword(tokens.first(), "grant");
    let revoke = keyword(tokens.first(), "revoke");
    if !create_role && !create_user && !drop_role && !drop_user && !grant && !revoke {
        return Ok(None);
    }
    if session.principal.is_some() {
        return Err(Error::new(
            20101,
            "HY000",
            "internal error: insufficient privilege",
        ));
    }
    if prepare
        || !params.is_empty()
        || comments
        || session.transaction.is_some()
        || !session.autocommit
    {
        return Err(Error::unsupported(
            "role DDL options, transactions and prepare are not implemented",
        ));
    }
    if drop_role || drop_user {
        let if_exists = keyword(tokens.get(2), "if") && keyword(tokens.get(3), "exists");
        let index = if if_exists { 4 } else { 2 };
        if tokens.len() != index + 1 {
            return Err(Error::unsupported(
                "role or user DROP option is not implemented",
            ));
        }
        session.engine.drop_user_or_role(
            session.tenant,
            &name(tokens.get(index))?,
            drop_role,
            if_exists,
        )?;
    } else if create_role && tokens.len() == 3 {
        let name = name(tokens.get(2))?;
        session.engine.create_role(session.tenant, &name)?;
    } else if create_user
        && tokens.len() == 9
        && keyword(tokens.get(3), "identified")
        && keyword(tokens.get(4), "by")
        && keyword(tokens.get(6), "default")
        && keyword(tokens.get(7), "role")
    {
        let user = name(tokens.get(2))?;
        let password = match tokens.get(5) {
            Some(Token::SingleQuotedString(value) | Token::DoubleQuotedString(value))
                if !value.is_empty() =>
            {
                value
            }
            _ => return Err(bad("expected nonempty user password")),
        };
        let role = name(tokens.get(8))?;
        let verifier: [u8; 20] = Sha1::digest(Sha1::digest(password.as_bytes())).into();
        session
            .engine
            .create_user(session.tenant, &user, &role, verifier)?;
    } else if (grant || revoke)
        && tokens.len() == 8
        && keyword(tokens.get(1), "create")
        && keyword(tokens.get(2), "database")
        && keyword(tokens.get(3), "on")
        && keyword(tokens.get(4), "account")
        && tokens.get(5) == Some(&Token::Mul)
        && keyword(tokens.get(6), if grant { "to" } else { "from" })
    {
        let role = name(tokens.get(7))?;
        session
            .engine
            .set_create_database(session.tenant, &role, grant)?;
    } else {
        return Err(Error::unsupported(
            "role or privilege statement is not implemented",
        ));
    }
    Ok(Some(Reply::default()))
}

fn keyword(token: Option<&Token>, value: &str) -> bool {
    matches!(token, Some(Token::Word(word)) if word.quote_style.is_none() && word.value.eq_ignore_ascii_case(value))
}

fn name(token: Option<&Token>) -> Result<String> {
    match token {
        Some(Token::Word(word)) if matches!(word.quote_style, None | Some('`')) => {
            Ok(word.value.to_ascii_lowercase())
        }
        _ => Err(bad("expected user or role name")),
    }
}
