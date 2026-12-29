use super::{Error, Reply, Result, Session, View, roles, storage};
use crate::kv::ReadableDatabase;
use crate::sql::{EarlyRoute, PreparsedSql, TokenizedSql};
use crate::types::Cell;

// Role switching is checked separately from the current active role: MO allows
// a user whose current membership was revoked to select another valid role.
pub(super) fn execute(
    session: &mut Session,
    preparsed: &mut PreparsedSql<'_>,
    params: &[Cell],
    prepare: bool,
) -> Result<Option<Reply>> {
    if preparsed.route() != EarlyRoute::Set {
        return Ok(None);
    }
    let Some(tokenized) = preparsed.tokens()? else {
        return Ok(None);
    };
    let comments = tokenized.has_comments;
    let tokens = &tokenized.tokens;
    let primary = TokenizedSql::word(tokens.get(1), "role");
    let secondary =
        TokenizedSql::word(tokens.get(1), "secondary") && TokenizedSql::word(tokens.get(2), "role");
    if !TokenizedSql::word(tokens.first(), "set") || (!primary && !secondary) {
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
    } else if tokens.len() == 4 && TokenizedSql::word(tokens.get(3), "all") {
        let public = roles::select(&view, identity, "public", &session.cancel)?;
        let selected = roles::direct_roles(&view, identity, &session.cancel)?
            .into_iter()
            .next()
            .unwrap_or(public);
        (Some(selected), true)
    } else if tokens.len() == 4 && TokenizedSql::word(tokens.get(3), "none") {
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
