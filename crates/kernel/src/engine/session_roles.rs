use super::{Error, MAX_REQUEST, Reply, Result, Session, View, roles, storage};
use crate::types::Cell;
use redb::ReadableDatabase;
use sqlparser::{
    dialect::MySqlDialect,
    tokenizer::{Token, Tokenizer, Whitespace},
};

// Role switching is checked separately from the current active role: MO allows
// a user whose current membership was revoked to select another valid role.
pub(super) fn execute(
    session: &mut Session,
    sql: &str,
    params: &[Cell],
    prepare: bool,
) -> Result<Option<Reply>> {
    if !sql
        .trim_start()
        .get(..3)
        .is_some_and(|s| s.eq_ignore_ascii_case("set"))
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
    let mut tokens: Vec<_> = raw
        .into_iter()
        .filter(|t| !matches!(t, Token::Whitespace(_)))
        .collect();
    if tokens.last() == Some(&Token::SemiColon) {
        tokens.pop();
    }
    let keyword = |token: Option<&Token>, expected: &str| {
        matches!(
            token, Some(Token::Word(word)) if word.quote_style.is_none() && word.value.eq_ignore_ascii_case(expected)
        )
    };
    let primary = keyword(tokens.get(1), "role");
    let secondary = keyword(tokens.get(1), "secondary") && keyword(tokens.get(2), "role");
    if !keyword(tokens.first(), "set") || (!primary && !secondary) {
        return Ok(None);
    }
    if prepare || !params.is_empty() || comments || session.transaction.is_some() {
        return Err(Error::unsupported(
            "SET ROLE options, transactions and prepare are not implemented",
        ));
    }
    let identity = session
        .principal
        .as_ref()
        .ok_or_else(|| Error::unsupported("SET ROLE for administrators is not implemented"))?;
    let tx = session.engine.db.begin_read().map_err(storage)?;
    let view = View::Read(&tx, session.tenant);
    view.check_tenant()?;
    let (selected, secondary_roles) = if primary {
        let name = match tokens.as_slice() {
            [_, _, Token::Word(word)] if matches!(word.quote_style, None | Some('`')) => {
                word.value.to_ascii_lowercase()
            }
            _ => return Err(Error::unsupported("SET ROLE syntax is not implemented")),
        };
        (
            Some(roles::select(&view, identity, &name, &session.cancel)?),
            false,
        )
    } else if tokens.len() == 4 && keyword(tokens.get(3), "all") {
        let public = roles::select(&view, identity, "public", &session.cancel)?;
        let selected = roles::direct_roles(&view, identity, &session.cancel)?
            .into_iter()
            .next()
            .unwrap_or(public);
        (Some(selected), true)
    } else if tokens.len() == 4 && keyword(tokens.get(3), "none") {
        roles::select(&view, identity, "public", &session.cancel)?;
        (None, false)
    } else {
        return Err(Error::unsupported(
            "SET SECONDARY ROLE syntax is not implemented",
        ));
    };
    drop(tx);
    if let Some(selected) = selected {
        session.principal = Some(selected);
    }
    session.secondary_roles = secondary_roles;
    Ok(Some(Reply::default()))
}
