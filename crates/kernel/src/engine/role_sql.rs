use super::{Cell, Error, Reply, Result, Session, roles};
use crate::types::bad;
use sha1::{Digest, Sha1};
use sqlparser::{
    dialect::{Dialect, MySqlDialect},
    tokenizer::{Token, Tokenizer, Whitespace},
};

// MySQL's generic tokenizer treats an unspaced @ followed by a quoted host
// as part of an identifier. User DDL needs @ to be its own token.
#[derive(Debug)]
struct UserDialect;
impl Dialect for UserDialect {
    fn dialect(&self) -> std::any::TypeId {
        std::any::TypeId::of::<MySqlDialect>()
    }
    fn is_identifier_start(&self, ch: char) -> bool {
        ch != '@' && MySqlDialect {}.is_identifier_start(ch)
    }
    fn is_identifier_part(&self, ch: char) -> bool {
        ch != '@' && MySqlDialect {}.is_identifier_part(ch)
    }
    fn is_delimited_identifier_start(&self, ch: char) -> bool {
        MySqlDialect {}.is_delimited_identifier_start(ch)
    }
    fn supports_string_literal_backslash_escape(&self) -> bool {
        true
    }
}

fn strip_user_hosts(tokens: &mut Vec<Token>, start: usize) -> Vec<(usize, String)> {
    let mut hosts = Vec::new();
    let mut index = start;
    while index < tokens.len() {
        let host = match tokens.get(index + 2) {
            Some(Token::Word(word)) => Some(word.value.clone()),
            Some(Token::SingleQuotedString(value) | Token::DoubleQuotedString(value)) => {
                Some(value.clone())
            }
            _ => None,
        };
        if tokens.get(index + 1) == Some(&Token::AtSign)
            && let Some(host) = host
        {
            hosts.push((index, host));
            tokens.drain(index + 1..index + 3);
        }
        let Some(next) = tokens[index..].iter().position(|t| *t == Token::Comma) else {
            break;
        };
        index += next + 1;
    }
    hosts
}

fn is_user_ddl(tokens: &[Token]) -> bool {
    let mut significant = tokens
        .iter()
        .filter(|token| !matches!(token, Token::Whitespace(_)));
    let verb = significant.next();
    let object = significant.next();
    ["create", "alter", "drop"]
        .iter()
        .any(|candidate| keyword(verb, candidate))
        && keyword(object, "user")
}

// Only these account-admin statements are implemented. Unsupported grants do
// not create a partial privilege record or turn a regular user into an admin.
pub(super) fn execute(
    session: &mut Session,
    preparsed: &mut crate::sql::PreparsedSql<'_>,
    params: &[Cell],
    prepare: bool,
) -> Result<Option<Reply>> {
    if !matches!(
        preparsed.route(),
        crate::sql::EarlyRoute::AdminDdl
            | crate::sql::EarlyRoute::GrantRevoke
            | crate::sql::EarlyRoute::Show
    ) {
        return Ok(None);
    }
    let sql = preparsed.sql();
    let owned_tokens;
    let (tokens, comments): (&[Token], bool) = match preparsed.tokens()? {
        Some(tokenized) if !is_user_ddl(&tokenized.tokens) => {
            (&tokenized.tokens, tokenized.has_interior_comments)
        }
        _ => {
            let Ok(raw) = Tokenizer::new(&UserDialect, sql).tokenize() else {
                return Ok(None);
            };
            if !is_user_ddl(&raw) {
                return Ok(None);
            }
            let statement_end = raw
                .iter()
                .rposition(|token| !matches!(token, Token::Whitespace(_) | Token::SemiColon));
            let mut statement_started = false;
            let comments = raw.iter().enumerate().any(|(index, token)| match token {
                Token::Whitespace(Whitespace::SingleLineComment { .. }) => {
                    statement_started && statement_end.is_some_and(|end| index < end)
                }
                Token::Whitespace(Whitespace::MultiLineComment(comment)) => {
                    statement_started
                        && (comment.starts_with('!')
                            || statement_end.is_some_and(|end| index < end))
                }
                Token::Whitespace(_) => false,
                _ => {
                    statement_started = true;
                    false
                }
            });
            let mut toks = raw
                .into_iter()
                .filter(|t| !matches!(t, Token::Whitespace(_)))
                .collect::<Vec<_>>();
            if toks.last() == Some(&Token::SemiColon) {
                toks.pop();
            }
            owned_tokens = toks;
            (&owned_tokens, comments)
        }
    };
    let create_role = keyword(tokens.first(), "create") && keyword(tokens.get(1), "role");
    let create_user = keyword(tokens.first(), "create") && keyword(tokens.get(1), "user");
    let drop_role = keyword(tokens.first(), "drop") && keyword(tokens.get(1), "role");
    let drop_user = keyword(tokens.first(), "drop") && keyword(tokens.get(1), "user");
    let alter_user = keyword(tokens.first(), "alter") && keyword(tokens.get(1), "user");
    let alter_role = keyword(tokens.first(), "alter") && keyword(tokens.get(1), "role");
    let show_rules = keyword(tokens.first(), "show") && keyword(tokens.get(1), "rules");
    let grant = keyword(tokens.first(), "grant");
    let revoke = keyword(tokens.first(), "revoke");
    if !create_role
        && !create_user
        && !drop_role
        && !drop_user
        && !alter_user
        && !alter_role
        && !show_rules
        && !grant
        && !revoke
    {
        return Ok(None);
    }
    let mut tokens = tokens.to_vec();
    let mut hosts = Vec::new();
    if create_user || alter_user || drop_user {
        let start = if keyword(tokens.get(2), "if") && keyword(tokens.get(3), "exists") {
            4
        } else if create_user
            && keyword(tokens.get(2), "if")
            && keyword(tokens.get(3), "not")
            && keyword(tokens.get(4), "exists")
        {
            5
        } else {
            2
        };
        hosts = strip_user_hosts(&mut tokens, start);
    }
    if show_rules {
        if tokens.len() != 5
            || !keyword(tokens.get(2), "on")
            || !keyword(tokens.get(3), "role")
            || !params.is_empty()
        {
            return Err(Error::unsupported("SHOW RULES syntax is not implemented"));
        }
        let role = role_name(tokens.get(4))?;
        return session.show_role_rules_statement(&role, prepare).map(Some);
    }
    let scoped_grant = grant
        && ((keyword(tokens.get(1), "drop")
            && keyword(tokens.get(2), "database")
            && keyword(tokens.get(3), "on")
            && keyword(tokens.get(4), "account"))
            || tokens
                .iter()
                .position(|token| keyword(Some(token), "on"))
                .is_some_and(|on| {
                    keyword(tokens.get(on + 1), "database")
                        && (((keyword(tokens.get(1), "create")
                            || keyword(tokens.get(1), "drop")
                            || keyword(tokens.get(1), "alter"))
                            && (keyword(tokens.get(2), "table") || keyword(tokens.get(2), "view")))
                            || (keyword(tokens.get(1), "show") && keyword(tokens.get(2), "tables")))
                }));
    let role_grant = grant
        && tokens.iter().any(|token| keyword(Some(token), "to"))
        && !tokens.iter().any(|token| keyword(Some(token), "on"));
    let role_revoke = revoke
        && tokens.iter().any(|token| keyword(Some(token), "from"))
        && !tokens.iter().any(|token| keyword(Some(token), "on"));
    let manage_grant =
        grant && keyword(tokens.get(1), "manage") && keyword(tokens.get(2), "grants");
    let privilege_start =
        if revoke && keyword(tokens.get(1), "if") && keyword(tokens.get(2), "exists") {
            3
        } else {
            1
        };
    let mixed_account = (grant || revoke)
        && tokens
            .iter()
            .position(|token| keyword(Some(token), "on"))
            .is_some_and(|on| {
                on > privilege_start
                    && tokens[privilege_start..on].contains(&Token::Comma)
                    && (keyword(tokens.get(privilege_start), "connect")
                        || (keyword(tokens.get(privilege_start), "show")
                            && keyword(tokens.get(privilege_start + 1), "databases"))
                        || (["create", "drop", "alter"]
                            .iter()
                            .any(|word| keyword(tokens.get(privilege_start), word))
                            && ["user", "role", "account"]
                                .iter()
                                .any(|word| keyword(tokens.get(privilege_start + 1), word))))
            });
    let account_grant = grant
        && (mixed_account
            || (keyword(tokens.get(1), "all") && keyword(tokens.get(2), "on"))
            || (keyword(tokens.get(1), "connect") && keyword(tokens.get(2), "on"))
            || (["create", "drop", "alter", "show"]
                .iter()
                .any(|word| keyword(tokens.get(1), word))
                && keyword(tokens.get(3), "on")
                && keyword(tokens.get(4), "account")));
    let table_grant = grant
        && [
            "all",
            "select",
            "insert",
            "update",
            "delete",
            "truncate",
            "reference",
            "index",
        ]
        .iter()
        .any(|word| keyword(tokens.get(1), word))
        && tokens
            .iter()
            .position(|token| keyword(Some(token), "on"))
            .is_some_and(|index| {
                keyword(tokens.get(index + 1), "table") || keyword(tokens.get(index + 1), "view")
            });
    let ownership_grant =
        grant && keyword(tokens.get(1), "ownership") && keyword(tokens.get(2), "on");
    if session.principal.is_some()
        && ((revoke && !role_revoke)
            || (grant
                && !scoped_grant
                && !role_grant
                && !manage_grant
                && !account_grant
                && !table_grant
                && !ownership_grant))
    {
        return Err(roles::denied());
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
    let if_exists = revoke && keyword(tokens.get(1), "if") && keyword(tokens.get(2), "exists");
    if if_exists {
        tokens.drain(1..3);
    }
    let with_option = (scoped_grant
        || role_grant
        || manage_grant
        || account_grant
        || table_grant
        || ownership_grant)
        && tokens.len() >= 3
        && keyword(tokens.get(tokens.len() - 3), "with")
        && keyword(tokens.get(tokens.len() - 2), "grant")
        && keyword(tokens.last(), "option");
    if with_option {
        tokens.truncate(tokens.len() - 3);
    }
    let actor = session
        .principal
        .as_ref()
        .map(|p| (p, session.secondary_roles, session.cancel.as_ref()));
    if (grant || revoke) && keyword(tokens.get(3), "on") {
        let expected = if keyword(tokens.get(1), "create") && keyword(tokens.get(2), "view") {
            Some(("create view", "database"))
        } else if keyword(tokens.get(1), "drop") && keyword(tokens.get(2), "view") {
            Some(("drop view", "database"))
        } else if keyword(tokens.get(1), "alter") && keyword(tokens.get(2), "view") {
            Some(("alter view", "database"))
        } else if keyword(tokens.get(1), "drop") && keyword(tokens.get(2), "database") {
            Some(("drop database", "account"))
        } else if keyword(tokens.get(1), "drop") && keyword(tokens.get(2), "table") {
            Some(("drop table", "database"))
        } else if keyword(tokens.get(1), "alter") && keyword(tokens.get(2), "table") {
            Some(("alter table", "database"))
        } else {
            None
        };
        if let Some((privilege, object)) = expected
            && !keyword(tokens.get(4), object)
        {
            return Err(Error::new(
                20101,
                "HY000",
                format!(
                    "internal error: the privilege \"{privilege}\" can only be granted to the object type \"{object}\""
                ),
            ));
        }
    }
    if alter_role {
        let if_exists = keyword(tokens.get(2), "if") && keyword(tokens.get(3), "exists");
        let index = if if_exists { 4 } else { 2 };
        if tokens.len() == index + 4
            && keyword(tokens.get(index + 1), "rename")
            && keyword(tokens.get(index + 2), "to")
        {
            let old = role_name(tokens.get(index))?;
            let new = role_name(tokens.get(index + 3))?;
            session.engine.rename_role(
                session.tenant,
                &old,
                &new,
                if_exists,
                actor,
                &session.cancel,
            )?;
        } else if !if_exists
            && tokens.len() == index + 9
            && keyword(tokens.get(index + 1), "add")
            && keyword(tokens.get(index + 2), "rule")
            && keyword(tokens.get(index + 4), "on")
            && keyword(tokens.get(index + 5), "table")
            && tokens.get(index + 7) == Some(&Token::Period)
        {
            let role = role_name(tokens.get(index))?;
            let rule = match tokens.get(index + 3) {
                Some(Token::SingleQuotedString(rule) | Token::DoubleQuotedString(rule)) => rule,
                _ => {
                    return Err(Error::unsupported(
                        "ALTER ROLE rule requires a string literal",
                    ));
                }
            };
            let database = crate::schema::ident(&name(tokens.get(index + 6))?)?;
            let table = crate::schema::ident(&name(tokens.get(index + 8))?)?;
            session.engine.alter_role_rule(
                session.tenant,
                &role,
                &format!("{database}.{table}"),
                Some(rule),
                actor,
            )?;
        } else if !if_exists
            && tokens.len() == index + 8
            && keyword(tokens.get(index + 1), "drop")
            && keyword(tokens.get(index + 2), "rule")
            && keyword(tokens.get(index + 3), "on")
            && keyword(tokens.get(index + 4), "table")
            && tokens.get(index + 6) == Some(&Token::Period)
        {
            let role = role_name(tokens.get(index))?;
            let database = crate::schema::ident(&name(tokens.get(index + 5))?)?;
            let table = crate::schema::ident(&name(tokens.get(index + 7))?)?;
            session.engine.alter_role_rule(
                session.tenant,
                &role,
                &format!("{database}.{table}"),
                None,
                actor,
            )?;
        } else {
            return Err(Error::unsupported("ALTER ROLE option is not implemented"));
        }
    } else if alter_user {
        let if_exists = keyword(tokens.get(2), "if") && keyword(tokens.get(3), "exists");
        let index = if if_exists { 4 } else { 2 };
        if multiple_password_users(&tokens[index..]) {
            return session
                .engine
                .reject_multiple_user_alter(session.tenant, actor)
                .map(|()| None);
        }
        let user = user_name(tokens.get(index))?;
        if tokens.len() == index + 2
            && (keyword(tokens.get(index + 1), "lock") || keyword(tokens.get(index + 1), "unlock"))
        {
            session.engine.alter_user_lock(
                session.tenant,
                &user,
                keyword(tokens.get(index + 1), "lock"),
                if_exists,
                actor,
            )?;
        } else if tokens.len() == index + 7
            && keyword(tokens.get(index + 1), "identified")
            && keyword(tokens.get(index + 2), "by")
            && matches!(
                tokens.get(index + 3),
                Some(Token::SingleQuotedString(_) | Token::DoubleQuotedString(_))
            )
            && keyword(tokens.get(index + 4), "password")
            && keyword(tokens.get(index + 5), "history")
            && keyword(tokens.get(index + 6), "default")
        {
            session
                .engine
                .reject_password_history_default(session.tenant, actor)?;
        } else {
            if !(tokens.len() == index + 4 || tokens.len() == index + 5)
                || !keyword(tokens.get(index + 1), "identified")
                || !keyword(tokens.get(index + 2), "by")
            {
                return Err(Error::unsupported("ALTER USER option is not implemented"));
            }
            let password = match tokens.get(index + 3) {
                Some(Token::SingleQuotedString(value) | Token::DoubleQuotedString(value)) => value,
                _ => {
                    return Err(Error::new(
                        20101,
                        "HY000",
                        "internal error: password is empty or invalid",
                    ));
                }
            };
            if tokens.len() == index + 5 {
                let lock = keyword(tokens.get(index + 4), "lock");
                if !lock && !keyword(tokens.get(index + 4), "unlock") {
                    return Err(Error::unsupported("ALTER USER option is not implemented"));
                }
                if lock && !password.is_empty() {
                    session
                        .engine
                        .reject_password_and_lock(session.tenant, actor)?;
                } else {
                    session.engine.alter_user_lock(
                        session.tenant,
                        &user,
                        lock,
                        if_exists,
                        actor,
                    )?;
                }
            } else {
                if password.is_empty() {
                    return Err(Error::new(
                        20101,
                        "HY000",
                        "internal error: password is empty or invalid",
                    ));
                }
                let verifier: [u8; 20] = Sha1::digest(Sha1::digest(password.as_bytes())).into();
                session.engine.alter_user_password(
                    session.tenant,
                    &user,
                    verifier,
                    password,
                    if_exists,
                    actor,
                )?;
            }
        }
    } else if drop_role || drop_user {
        let if_exists = keyword(tokens.get(2), "if") && keyword(tokens.get(3), "exists");
        let index = if if_exists { 4 } else { 2 };
        let names = if drop_role {
            role_names(&tokens[index..])?
        } else {
            user_names(&tokens[index..])?
        };
        session
            .engine
            .drop_user_or_role(session.tenant, &names, drop_role, if_exists, actor)?;
    } else if create_role {
        let if_not_exists = keyword(tokens.get(2), "if")
            && keyword(tokens.get(3), "not")
            && keyword(tokens.get(4), "exists");
        let index = if if_not_exists { 5 } else { 2 };
        let names = role_names(tokens.get(index..).unwrap_or_default())?;
        session
            .engine
            .create_roles(session.tenant, &names, if_not_exists, actor)?;
    } else if create_user {
        let if_not_exists = keyword(tokens.get(2), "if")
            && keyword(tokens.get(3), "not")
            && keyword(tokens.get(4), "exists");
        let mut index = if if_not_exists { 5 } else { 2 };
        let mut users = Vec::new();
        loop {
            if !keyword(tokens.get(index + 1), "identified")
                || !keyword(tokens.get(index + 2), "by")
            {
                return Err(Error::unsupported("user statement is not implemented"));
            }
            let user = user_name(tokens.get(index))?;
            let password = match tokens.get(index + 3) {
                Some(Token::SingleQuotedString(value) | Token::DoubleQuotedString(value))
                    if !value.is_empty() =>
                {
                    value
                }
                _ => return Err(bad("expected nonempty user password")),
            };
            let verifier: [u8; 20] = Sha1::digest(Sha1::digest(password.as_bytes())).into();
            let host = hosts
                .iter()
                .find(|(position, _)| *position == index)
                .map(|(_, host)| host.clone())
                .filter(|host| !host.is_empty() && host != "%" && host != "localhost");
            users.push((user, verifier, password.to_owned(), host));
            index += 4;
            if tokens.get(index) != Some(&Token::Comma) {
                break;
            }
            index += 1;
        }
        let role = if tokens.len() == index {
            "public".to_owned()
        } else if tokens.len() == index + 3
            && keyword(tokens.get(index), "default")
            && keyword(tokens.get(index + 1), "role")
        {
            name(tokens.get(index + 2))?
        } else {
            return Err(Error::unsupported("user statement is not implemented"));
        };
        session.engine.create_users_if_absent(
            session.tenant,
            &users,
            &role,
            if_not_exists,
            actor,
        )?;
    } else if (grant || revoke)
        && keyword(tokens.get(1), "ownership")
        && keyword(tokens.get(2), "on")
    {
        use roles::OwnershipObject;
        let object = if keyword(tokens.get(3), "account") {
            OwnershipObject::Account
        } else if keyword(tokens.get(3), "database") {
            OwnershipObject::Database
        } else if keyword(tokens.get(3), "table") {
            OwnershipObject::Table
        } else if keyword(tokens.get(3), "view") {
            OwnershipObject::View
        } else if keyword(tokens.get(3), "function") {
            OwnershipObject::Function
        } else {
            return Err(Error::unsupported("ownership object is not implemented"));
        };
        let (scope, local, separator) = if object == OwnershipObject::Account {
            if tokens.get(4) != Some(&Token::Mul) {
                return Err(Error::unsupported("ownership scope is not implemented"));
            }
            ("*".to_owned(), false, 5)
        } else if object == OwnershipObject::Database {
            if tokens.get(4) == Some(&Token::Mul) {
                if tokens.get(5) == Some(&Token::Period) && tokens.get(6) == Some(&Token::Mul) {
                    ("*.*".to_owned(), false, 7)
                } else {
                    ("*".to_owned(), true, 5)
                }
            } else {
                (crate::schema::ident(&name(tokens.get(4))?)?, false, 5)
            }
        } else {
            let first = tokens.get(4);
            if first == Some(&Token::Mul) {
                if tokens.get(5) == Some(&Token::Period) && tokens.get(6) == Some(&Token::Mul) {
                    ("*".to_owned(), false, 7)
                } else {
                    (format!("{}.*", session.database), true, 5)
                }
            } else {
                let first = crate::schema::ident(&name(first)?)?;
                if tokens.get(5) == Some(&Token::Period) {
                    let second = if tokens.get(6) == Some(&Token::Mul) {
                        "*".to_owned()
                    } else {
                        crate::schema::ident(&name(tokens.get(6))?)?
                    };
                    (format!("{first}.{second}"), false, 7)
                } else {
                    (format!("{}.{first}", session.database), true, 5)
                }
            }
        };
        if !keyword(tokens.get(separator), if grant { "to" } else { "from" }) {
            return Err(Error::unsupported("ownership syntax is not implemented"));
        }
        let names = role_names(tokens.get(separator + 1..).unwrap_or_default())?;
        session.engine.set_ownership_grants(
            object,
            &scope,
            local,
            &names,
            roles::GrantMutation {
                tenant: session.tenant,
                grant,
                if_exists,
                with_option,
                actor,
                cancel: &session.cancel,
            },
        )?;
    } else if mixed_account {
        mixed_account_privileges(session, &tokens, grant, if_exists, with_option, actor)?;
    } else if (grant || revoke)
        && keyword(tokens.get(1), "all")
        && !keyword(tokens.get(3), "table")
        && !keyword(tokens.get(3), "view")
    {
        if !keyword(tokens.get(2), "on") {
            return Err(Error::unsupported("ALL privilege scope is not implemented"));
        }
        let (privilege, scope, separator) =
            if keyword(tokens.get(3), "account") && tokens.get(4) == Some(&Token::Mul) {
                (
                    crate::database_privileges::Privilege::AccountAll,
                    "*".to_owned(),
                    5,
                )
            } else if keyword(tokens.get(3), "database") {
                let (scope, separator) = if tokens.get(4) == Some(&Token::Mul) {
                    if tokens.get(5) == Some(&Token::Period) && tokens.get(6) == Some(&Token::Mul) {
                        ("*.*".to_owned(), 7)
                    } else {
                        ("*".to_owned(), 5)
                    }
                } else {
                    (crate::schema::ident(&name(tokens.get(4))?)?, 5)
                };
                (
                    crate::database_privileges::Privilege::DatabaseAll,
                    scope,
                    separator,
                )
            } else {
                return Err(Error::unsupported("ALL privilege scope is not implemented"));
            };
        if !keyword(tokens.get(separator), if grant { "to" } else { "from" }) {
            return Err(Error::unsupported(
                "ALL privilege syntax is not implemented",
            ));
        }
        let roles = role_names(tokens.get(separator + 1..).unwrap_or_default())?;
        session.engine.set_scoped_privileges(
            &scope,
            &roles,
            std::slice::from_ref(&privilege),
            roles::GrantMutation {
                tenant: session.tenant,
                grant,
                if_exists,
                with_option,
                actor,
                cancel: &session.cancel,
            },
        )?;
    } else if (grant || revoke)
        && keyword(tokens.get(1), "manage")
        && keyword(tokens.get(2), "grants")
    {
        if !keyword(tokens.get(3), "on") {
            return Err(Error::unsupported(
                "manage grants syntax is not implemented",
            ));
        }
        if !keyword(tokens.get(4), "account") {
            return Err(Error::new(
                20101,
                "HY000",
                "internal error: the privilege \"manage grants\" can only be granted to the object type \"account\"",
            ));
        }
        if tokens.get(5) != Some(&Token::Mul)
            || !keyword(tokens.get(6), if grant { "to" } else { "from" })
        {
            return Err(Error::unsupported(
                "manage grants syntax is not implemented",
            ));
        }
        let roles = role_names(tokens.get(7..).unwrap_or_default())?;
        session.engine.set_account_management(
            &roles,
            Some(crate::account_privileges::Privilege::ManageGrants),
            roles::GrantMutation {
                tenant: session.tenant,
                grant,
                if_exists,
                with_option,
                actor,
                cancel: &session.cancel,
            },
        )?;
    } else if (grant || revoke)
        && ["create", "drop", "alter"]
            .iter()
            .any(|word| keyword(tokens.get(1), word))
        && ["user", "role", "account"]
            .iter()
            .any(|word| keyword(tokens.get(2), word))
    {
        let verb = if keyword(tokens.get(1), "create") {
            "create"
        } else if keyword(tokens.get(1), "drop") {
            "drop"
        } else {
            "alter"
        };
        let object = if keyword(tokens.get(2), "user") {
            "user"
        } else if keyword(tokens.get(2), "role") {
            "role"
        } else {
            "account"
        };
        if !keyword(tokens.get(3), "on") {
            return Err(Error::unsupported(
                "account management grant syntax is not implemented",
            ));
        }
        if !keyword(tokens.get(4), "account") {
            return Err(Error::new(
                20101,
                "HY000",
                format!(
                    "internal error: the privilege \"{verb} {object}\" can only be granted to the object type \"account\""
                ),
            ));
        }
        if tokens.get(5) != Some(&Token::Mul)
            || !keyword(tokens.get(6), if grant { "to" } else { "from" })
        {
            return Err(Error::unsupported(
                "account management grant syntax is not implemented",
            ));
        }
        let roles = role_names(tokens.get(7..).unwrap_or_default())?;
        use crate::account_privileges::Privilege;
        let privilege = match (verb, object) {
            ("create", "user") => Some(Privilege::CreateUser),
            ("drop", "user") => Some(Privilege::DropUser),
            ("alter", "user") => Some(Privilege::AlterUser),
            ("create", "role") => Some(Privilege::CreateRole),
            ("drop", "role") => Some(Privilege::DropRole),
            ("alter", "role") => Some(Privilege::AlterRole),
            (_, "account") if !grant => None,
            (_, "account") => {
                return Err(Error::new(
                    20101,
                    "HY000",
                    format!("internal error: the privilege {verb} account can not be granted"),
                ));
            }
            _ => unreachable!(),
        };
        session.engine.set_account_management(
            &roles,
            privilege,
            roles::GrantMutation {
                tenant: session.tenant,
                grant,
                if_exists,
                with_option,
                actor,
                cancel: &session.cancel,
            },
        )?;
    } else if (grant || revoke)
        && [
            "all",
            "select",
            "insert",
            "update",
            "delete",
            "truncate",
            "reference",
            "index",
        ]
        .iter()
        .any(|privilege| keyword(tokens.get(1), privilege))
    {
        let on = tokens
            .iter()
            .position(|token| keyword(Some(token), "on"))
            .ok_or_else(|| Error::unsupported("table privilege statement is not implemented"))?;
        let view_object = keyword(tokens.get(on + 1), "view");
        let privileges = names(&tokens[1..on])?;
        if !keyword(tokens.get(on + 1), "table") && !view_object {
            if let Some(privilege) = privileges.iter().find(|privilege| {
                matches!(
                    privilege.as_str(),
                    "select" | "insert" | "update" | "delete" | "truncate" | "reference" | "index"
                )
            }) {
                return Err(Error::new(
                    20101,
                    "HY000",
                    format!(
                        "internal error: the privilege \"{privilege}\" can only be granted to the object type \"table\" or \"view\""
                    ),
                ));
            }
            return Err(Error::unsupported(
                "table privilege object is not implemented",
            ));
        }
        let mut bits = 0;
        for privilege in privileges {
            bits |= match privilege.as_str() {
                "all" => crate::table_privileges::ALL,
                "select" => crate::table_privileges::SELECT,
                "insert" => crate::table_privileges::INSERT,
                "update" => crate::table_privileges::UPDATE,
                "delete" => crate::table_privileges::DELETE,
                "truncate" => crate::table_privileges::TRUNCATE,
                "reference" => crate::table_privileges::REFERENCE,
                "index" => crate::table_privileges::INDEX,
                _ => return Err(Error::unsupported("table privilege is not implemented")),
            };
        }
        if bits & crate::table_privileges::ALL != 0 && bits != crate::table_privileges::ALL {
            return Err(Error::unsupported(
                "combined ALL table privilege is not implemented",
            ));
        }
        let first = tokens.get(on + 2);
        let (scope, local, separator) = if first == Some(&Token::Mul) {
            if tokens.get(on + 3) == Some(&Token::Period) && tokens.get(on + 4) == Some(&Token::Mul)
            {
                ("*".to_owned(), false, on + 5)
            } else {
                (format!("{}.*", session.database), true, on + 3)
            }
        } else {
            let first = crate::schema::ident(&name(first)?)?;
            if tokens.get(on + 3) == Some(&Token::Period) {
                let second = if tokens.get(on + 4) == Some(&Token::Mul) {
                    "*".to_owned()
                } else {
                    crate::schema::ident(&name(tokens.get(on + 4))?)?
                };
                (format!("{first}.{second}"), false, on + 5)
            } else {
                (format!("{}.{first}", session.database), true, on + 3)
            }
        };
        if !keyword(tokens.get(separator), if grant { "to" } else { "from" }) {
            return Err(Error::unsupported(
                "table privilege statement is not implemented",
            ));
        }
        let roles = role_names(tokens.get(separator + 1..).unwrap_or_default())?;
        session.engine.set_table_privileges(
            &scope,
            view_object,
            local,
            &roles,
            bits,
            roles::GrantMutation {
                tenant: session.tenant,
                grant,
                if_exists,
                with_option,
                actor,
                cancel: &session.cancel,
            },
        )?;
    } else if (grant || revoke)
        && tokens.len() >= 8
        && keyword(tokens.get(1), "create")
        && keyword(tokens.get(2), "database")
        && keyword(tokens.get(3), "on")
        && keyword(tokens.get(4), "account")
        && tokens.get(5) == Some(&Token::Mul)
        && keyword(tokens.get(6), if grant { "to" } else { "from" })
    {
        if with_option {
            return Err(Error::unsupported(
                "create database grant option is not implemented",
            ));
        }
        let roles = role_names(&tokens[7..])?;
        session.engine.set_create_database(
            session.tenant,
            &roles,
            grant,
            if_exists,
            actor,
            &session.cancel,
        )?;
    } else if (grant || revoke)
        && tokens
            .iter()
            .position(|token| keyword(Some(token), "on"))
            .is_some_and(|on| {
                keyword(tokens.get(on + 1), "database")
                    && (((keyword(tokens.get(1), "create")
                        || keyword(tokens.get(1), "drop")
                        || keyword(tokens.get(1), "alter"))
                        && (keyword(tokens.get(2), "table") || keyword(tokens.get(2), "view")))
                        || (keyword(tokens.get(1), "show") && keyword(tokens.get(2), "tables")))
            })
    {
        let on = tokens
            .iter()
            .position(|token| keyword(Some(token), "on"))
            .unwrap();
        let mut privileges = Vec::new();
        for item in tokens[1..on].split(|token| *token == Token::Comma) {
            if item.len() != 2 {
                return Err(Error::unsupported(
                    "database privilege list is not implemented",
                ));
            }
            let privilege = if keyword(item.first(), "create") && keyword(item.get(1), "table") {
                crate::database_privileges::Privilege::CreateTable
            } else if keyword(item.first(), "drop") && keyword(item.get(1), "table") {
                crate::database_privileges::Privilege::DropTable
            } else if keyword(item.first(), "alter") && keyword(item.get(1), "table") {
                crate::database_privileges::Privilege::AlterTable
            } else if keyword(item.first(), "create") && keyword(item.get(1), "view") {
                crate::database_privileges::Privilege::CreateView
            } else if keyword(item.first(), "drop") && keyword(item.get(1), "view") {
                crate::database_privileges::Privilege::DropView
            } else if keyword(item.first(), "alter") && keyword(item.get(1), "view") {
                crate::database_privileges::Privilege::AlterView
            } else if keyword(item.first(), "show") && keyword(item.get(1), "tables") {
                crate::database_privileges::Privilege::ShowTables
            } else {
                return Err(Error::unsupported(
                    "database privilege list is not implemented",
                ));
            };
            privileges.push(privilege);
        }
        let (scope, separator) = if tokens.get(on + 2) == Some(&Token::Mul) {
            if tokens.get(on + 3) == Some(&Token::Period) && tokens.get(on + 4) == Some(&Token::Mul)
            {
                ("*.*".to_owned(), on + 5)
            } else {
                ("*".to_owned(), on + 3)
            }
        } else {
            (crate::schema::ident(&name(tokens.get(on + 2))?)?, on + 3)
        };
        if !keyword(tokens.get(separator), if grant { "to" } else { "from" }) {
            return Err(Error::unsupported(
                "CREATE TABLE privilege statement is not implemented",
            ));
        }
        let roles = role_names(tokens.get(separator + 1..).unwrap_or_default())?;
        session.engine.set_scoped_privileges(
            &scope,
            &roles,
            &privileges,
            roles::GrantMutation {
                tenant: session.tenant,
                grant,
                if_exists,
                with_option,
                actor,
                cancel: &session.cancel,
            },
        )?;
    } else if (grant || revoke)
        && (keyword(tokens.get(1), "connect")
            || (keyword(tokens.get(1), "drop") && keyword(tokens.get(2), "database"))
            || (keyword(tokens.get(1), "show") && keyword(tokens.get(2), "databases")))
    {
        let connect = keyword(tokens.get(1), "connect");
        let on = if connect { 2 } else { 3 };
        if keyword(tokens.get(on), "on") && !keyword(tokens.get(on + 1), "account") {
            let privilege = if connect { "connect" } else { "show databases" };
            return Err(Error::new(
                20101,
                "HY000",
                format!(
                    "internal error: the privilege \"{privilege}\" can only be granted to the object type \"account\""
                ),
            ));
        }
        if !keyword(tokens.get(on), "on")
            || !keyword(tokens.get(on + 1), "account")
            || tokens.get(on + 2) != Some(&Token::Mul)
            || !keyword(tokens.get(on + 3), if grant { "to" } else { "from" })
        {
            return Err(roles::denied());
        }
        let roles = role_names(tokens.get(on + 4..).unwrap_or_default())?;
        if !grant && connect && roles.iter().any(|name| name == "public") {
            return Err(roles::denied());
        }
        let privilege = if connect {
            crate::database_privileges::Privilege::Connect
        } else if keyword(tokens.get(1), "drop") {
            crate::database_privileges::Privilege::DropDatabase
        } else {
            crate::database_privileges::Privilege::ShowDatabases
        };
        if with_option && privilege != crate::database_privileges::Privilege::DropDatabase {
            return Err(Error::unsupported("grant option is not implemented"));
        }
        session.engine.set_scoped_privileges(
            "*",
            &roles,
            std::slice::from_ref(&privilege),
            roles::GrantMutation {
                tenant: session.tenant,
                grant,
                if_exists,
                with_option,
                actor,
                cancel: &session.cancel,
            },
        )?;
    } else if (grant || revoke) && tokens.len() >= 4 {
        let separator = tokens
            .iter()
            .position(|token| keyword(Some(token), if grant { "to" } else { "from" }))
            .ok_or_else(|| Error::unsupported("role grant statement is not implemented"))?;
        let roles = role_names(&tokens[1..separator])
            .map_err(|_| Error::unsupported("role or privilege statement is not implemented"))?;
        let users = user_names(&tokens[separator + 1..])?;
        session.engine.set_user_roles(
            &users,
            &roles,
            roles::GrantMutation {
                tenant: session.tenant,
                grant,
                if_exists,
                with_option,
                actor,
                cancel: &session.cancel,
            },
        )?;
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

fn mixed_account_privileges(
    session: &Session,
    tokens: &[Token],
    grant: bool,
    if_exists: bool,
    with_option: bool,
    actor: roles::Actor<'_>,
) -> Result<()> {
    use crate::{
        account_privileges::Privilege as Management, database_privileges::Privilege as Scoped,
    };
    use roles::AccountPrivilege;

    let on = tokens
        .iter()
        .position(|token| keyword(Some(token), "on"))
        .ok_or_else(|| Error::unsupported("account privilege syntax is not implemented"))?;
    let mut privileges = Vec::new();
    for item in tokens[1..on].split(|token| *token == Token::Comma) {
        let is = |index, word| keyword(item.get(index), word);
        let privilege = match item.len() {
            1 if is(0, "connect") => Some(AccountPrivilege::Scoped(Scoped::Connect)),
            2 if is(0, "show") && is(1, "databases") => {
                Some(AccountPrivilege::Scoped(Scoped::ShowDatabases))
            }
            2 if is(0, "create") && is(1, "user") => {
                Some(AccountPrivilege::Management(Management::CreateUser))
            }
            2 if is(0, "drop") && is(1, "user") => {
                Some(AccountPrivilege::Management(Management::DropUser))
            }
            2 if is(0, "alter") && is(1, "user") => {
                Some(AccountPrivilege::Management(Management::AlterUser))
            }
            2 if is(0, "create") && is(1, "role") => {
                Some(AccountPrivilege::Management(Management::CreateRole))
            }
            2 if is(0, "drop") && is(1, "role") => {
                Some(AccountPrivilege::Management(Management::DropRole))
            }
            2 if is(0, "alter") && is(1, "role") => {
                Some(AccountPrivilege::Management(Management::AlterRole))
            }
            2 if ["create", "drop", "alter"].iter().any(|word| is(0, word)) && is(1, "account") => {
                if grant {
                    let verb = if is(0, "create") {
                        "create"
                    } else if is(0, "drop") {
                        "drop"
                    } else {
                        "alter"
                    };
                    return Err(Error::new(
                        20101,
                        "HY000",
                        format!("internal error: the privilege {verb} account can not be granted"),
                    ));
                }
                None
            }
            _ => {
                return Err(Error::unsupported(
                    "mixed account privilege is not implemented",
                ));
            }
        };
        if let Some(privilege) = privilege {
            privileges.push(privilege);
        }
    }
    if with_option
        && privileges
            .iter()
            .any(|privilege| matches!(privilege, AccountPrivilege::Scoped(_)))
    {
        return Err(Error::unsupported(
            "grant option for mixed scoped account privileges is not implemented",
        ));
    }
    if !keyword(tokens.get(on + 1), "account") {
        return Err(Error::new(
            20101,
            "HY000",
            "internal error: account privilege can only be granted to the object type \"account\"",
        ));
    }
    if tokens.get(on + 2) != Some(&Token::Mul)
        || !keyword(tokens.get(on + 3), if grant { "to" } else { "from" })
    {
        return Err(Error::unsupported(
            "account privilege syntax is not implemented",
        ));
    }
    let names = role_names(tokens.get(on + 4..).unwrap_or_default())?;
    if !grant
        && names.iter().any(|name| name == "public")
        && privileges
            .iter()
            .any(|privilege| matches!(privilege, AccountPrivilege::Scoped(Scoped::Connect)))
    {
        return Err(roles::denied());
    }
    session.engine.set_mixed_account_privileges(
        &names,
        &privileges,
        roles::GrantMutation {
            tenant: session.tenant,
            grant,
            if_exists,
            with_option,
            actor,
            cancel: &session.cancel,
        },
    )
}

// Password strings are tokens, so a comma inside a password is not a separator.
fn multiple_password_users(tokens: &[Token]) -> bool {
    let mut users = tokens.split(|token| *token == Token::Comma);
    let valid = |user: &[Token]| {
        user.len() == 4
            && matches!(
                user.first(),
                Some(Token::Word(_) | Token::SingleQuotedString(_) | Token::DoubleQuotedString(_))
            )
            && keyword(user.get(1), "identified")
            && keyword(user.get(2), "by")
            && matches!(
                user.get(3),
                Some(Token::SingleQuotedString(_) | Token::DoubleQuotedString(_))
            )
    };
    users.next().is_some_and(valid) && users.next().is_some_and(valid) && users.all(valid)
}

fn name(token: Option<&Token>) -> Result<String> {
    match token {
        Some(Token::Word(word)) if matches!(word.quote_style, None | Some('`')) => {
            Ok(word.value.to_ascii_lowercase())
        }
        _ => Err(bad("expected user or role name")),
    }
}

// MO's role grammar case-folds string-quoted role names as well as identifiers.
// User grantees have different casing rules and continue through user_name.
pub(super) fn role_name(token: Option<&Token>) -> Result<String> {
    match token {
        Some(Token::Word(word)) if matches!(word.quote_style, None | Some('`')) => {
            Ok(word.value.trim().to_ascii_lowercase())
        }
        Some(Token::SingleQuotedString(value) | Token::DoubleQuotedString(value)) => {
            Ok(value.trim().to_ascii_lowercase())
        }
        _ => Err(bad("expected role name")),
    }
}

fn user_name(token: Option<&Token>) -> Result<String> {
    match token {
        Some(Token::Word(word)) if matches!(word.quote_style, None | Some('`')) => {
            // MO's Go parser uses Unicode 15 simple mappings. Pin the data so
            // a Rust toolchain update cannot silently change stored identities.
            Ok(word
                .value
                .trim()
                .chars()
                .map(|c| {
                    let lower = unicode_case_mapping::to_lowercase(c)[0];
                    if lower == 0 {
                        c
                    } else {
                        char::from_u32(lower).unwrap_or(c)
                    }
                })
                .collect())
        }
        Some(Token::SingleQuotedString(value) | Token::DoubleQuotedString(value)) => {
            Ok(value.trim().to_owned())
        }
        _ => Err(bad("expected user name")),
    }
}

fn names(tokens: &[Token]) -> Result<Vec<String>> {
    parse_names(tokens, name)
}

fn role_names(tokens: &[Token]) -> Result<Vec<String>> {
    parse_names(tokens, role_name)
}

fn user_names(tokens: &[Token]) -> Result<Vec<String>> {
    parse_names(tokens, user_name)
}

fn parse_names(
    tokens: &[Token],
    parse: fn(Option<&Token>) -> Result<String>,
) -> Result<Vec<String>> {
    if tokens.is_empty() || tokens.len().is_multiple_of(2) {
        return Err(bad("expected user or role names"));
    }
    let mut names = Vec::with_capacity(tokens.len().div_ceil(2));
    for (index, token) in tokens.iter().enumerate() {
        if index.is_multiple_of(2) {
            names.push(parse(Some(token))?);
        } else if *token != Token::Comma {
            return Err(bad("expected comma between user or role names"));
        }
    }
    Ok(names)
}
