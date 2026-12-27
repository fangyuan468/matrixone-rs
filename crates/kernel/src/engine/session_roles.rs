use super::{Error, MAX_SQL_REQUEST, Reply, Result, Session, View, roles, storage};
use crate::kv::ReadableDatabase;
use crate::types::Cell;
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
    if sql.len() > MAX_SQL_REQUEST {
        return Err(Error::resource("SQL exceeds 4 MiB"));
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
    let tx = session.engine.db.begin_read().map_err(storage)?;
    let view = View::Read(&tx, session.tenant, None);
    view.check_tenant()?;
    let primary_name = if primary {
        match tokens.as_slice() {
            [_, _, role] => Some(super::role_sql::role_name(Some(role))?),
            _ => return Err(Error::unsupported("SET ROLE syntax is not implemented")),
        }
    } else {
        None
    };
    let Some(identity) = session.principal.as_ref() else {
        let name = primary_name.as_deref().ok_or_else(|| {
            Error::unsupported("SET SECONDARY ROLE for administrators is not implemented")
        })?;
        if session.tenant != 0 && !session.registered_admin {
            return Err(roles::denied());
        }
        roles::reselect_admin(&tx, session.tenant, name)?;
        session.secondary_roles = false;
        return Ok(Some(Reply::default()));
    };
    let (selected, secondary_roles) = if let Some(name) = primary_name {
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
