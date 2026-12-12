//! Bounded publication/subscription DDL and fixed-shape readback.
use super::*;
use crate::engine::publication::{Publication, PublicationAccounts, Subscription};
use crate::types::bad;
use sqlparser::{
    dialect::MySqlDialect,
    tokenizer::{Token, Tokenizer, Whitespace},
};

#[derive(Debug)]
enum AccountChange {
    Set(PublicationAccounts),
    Add(Vec<String>),
    Drop(Vec<String>),
}

#[derive(Debug)]
enum Statement {
    CreatePublication {
        name: String,
        database: String,
        tables: Vec<String>,
        accounts: PublicationAccounts,
        comment: String,
        if_not_exists: bool,
    },
    AlterPublication {
        name: String,
        database: Option<String>,
        tables: Option<Vec<String>>,
        accounts: Option<AccountChange>,
        comment: Option<String>,
    },
    DropPublication {
        name: String,
        if_exists: bool,
    },
    CreateSubscription {
        database: String,
        source_account: String,
        publication: String,
        if_not_exists: bool,
    },
    ShowPublications,
    ShowSubscriptions {
        all: bool,
    },
    ShowCreatePublication(String),
    ShowCreateDatabase(String),
}

fn word(token: Option<&Token>, expected: &str) -> bool {
    matches!(token, Some(Token::Word(word)) if word.quote_style.is_none() && word.value.eq_ignore_ascii_case(expected))
}

fn identifier(token: Option<&Token>) -> Result<String> {
    let Some(Token::Word(word)) = token else {
        return Err(bad("expected publication identifier"));
    };
    match word.quote_style {
        None => crate::schema::ident(&word.value),
        Some('`') => {
            if word.value.is_empty() || word.value.chars().count() > 64 || word.value.contains('\0')
            {
                Err(Error::unsupported(
                    "quoted publication identifiers must contain 1..64 characters",
                ))
            } else {
                Ok(crate::schema::fold_name(&word.value))
            }
        }
        _ => Err(bad("expected publication identifier")),
    }
}

fn string(token: Option<&Token>) -> Result<String> {
    match token {
        Some(Token::SingleQuotedString(value) | Token::DoubleQuotedString(value)) => {
            Ok(value.clone())
        }
        _ => Err(bad("expected publication string")),
    }
}

fn expect(tokens: &[Token], index: &mut usize, expected: &str) -> Result<()> {
    if !word(tokens.get(*index), expected) {
        return Err(bad(format!("expected {expected} in publication statement")));
    }
    *index += 1;
    Ok(())
}

fn name(tokens: &[Token], index: &mut usize) -> Result<String> {
    let value = identifier(tokens.get(*index))?;
    *index += 1;
    Ok(value)
}

fn names_until(tokens: &[Token], index: &mut usize, terminators: &[&str]) -> Result<Vec<String>> {
    let mut names = Vec::new();
    loop {
        if terminators
            .iter()
            .any(|terminator| word(tokens.get(*index), terminator))
        {
            break;
        }
        names.push(name(tokens, index)?);
        if tokens.get(*index) == Some(&Token::Comma) {
            *index += 1;
            continue;
        }
        break;
    }
    if names.is_empty() {
        return Err(bad("expected a nonempty publication name list"));
    }
    let mut unique = names.clone();
    unique.sort();
    unique.dedup();
    if unique.len() != names.len() {
        return Err(bad("duplicate publication name list item"));
    }
    Ok(names)
}

fn finish(tokens: &[Token], mut index: usize) -> Result<()> {
    if tokens.get(index) == Some(&Token::SemiColon) {
        index += 1;
    }
    if index == tokens.len() {
        Ok(())
    } else {
        Err(Error::unsupported(
            "publication statement option is not implemented",
        ))
    }
}

fn parse(sql: &str) -> Result<Option<Statement>> {
    let trimmed = sql.trim_start();
    if !["create", "alter", "drop", "show"].iter().any(|prefix| {
        trimmed
            .get(..prefix.len())
            .is_some_and(|value| value.eq_ignore_ascii_case(prefix))
    }) && !trimmed.starts_with("/*")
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
    let tokens = raw
        .iter()
        .filter(|token| !matches!(token, Token::Whitespace(_)))
        .collect::<Vec<_>>();
    let is_publication_statement = if word(tokens.first().copied(), "show") {
        word(tokens.get(1).copied(), "publications")
            || word(tokens.get(1).copied(), "subscriptions")
            || (word(tokens.get(1).copied(), "create")
                && (word(tokens.get(2).copied(), "publication")
                    || word(tokens.get(2).copied(), "database")))
    } else if word(tokens.first().copied(), "create") {
        if word(tokens.get(1).copied(), "publication") {
            true
        } else if word(tokens.get(1).copied(), "database") {
            let mut cursor = 2;
            if word(tokens.get(cursor).copied(), "if")
                && word(tokens.get(cursor + 1).copied(), "not")
                && word(tokens.get(cursor + 2).copied(), "exists")
            {
                cursor += 3;
            }
            word(tokens.get(cursor + 1).copied(), "from")
        } else {
            false
        }
    } else {
        (word(tokens.first().copied(), "alter") || word(tokens.first().copied(), "drop"))
            && word(tokens.get(1).copied(), "publication")
    };
    if !is_publication_statement {
        return Ok(None);
    }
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
    if has_comment {
        return Err(Error::unsupported(
            "comments in publication statements are not implemented",
        ));
    }
    let tokens = tokens.into_iter().cloned().collect::<Vec<_>>();
    let mut index = 1;
    if word(tokens.first(), "show") {
        if word(tokens.get(index), "publications") {
            finish(&tokens, index + 1)?;
            return Ok(Some(Statement::ShowPublications));
        }
        if word(tokens.get(index), "subscriptions") {
            index += 1;
            let all = word(tokens.get(index), "all");
            if all {
                index += 1;
            }
            finish(&tokens, index)?;
            return Ok(Some(Statement::ShowSubscriptions { all }));
        }
        if word(tokens.get(index), "create") && word(tokens.get(index + 1), "publication") {
            let mut cursor = index + 2;
            let name = name(&tokens, &mut cursor)?;
            finish(&tokens, cursor)?;
            return Ok(Some(Statement::ShowCreatePublication(name)));
        }
        if word(tokens.get(index), "create") && word(tokens.get(index + 1), "database") {
            let mut cursor = index + 2;
            let name = name(&tokens, &mut cursor)?;
            finish(&tokens, cursor)?;
            return Ok(Some(Statement::ShowCreateDatabase(name)));
        }
        return Ok(None);
    }
    if word(tokens.first(), "drop") && word(tokens.get(1), "publication") {
        index = 2;
        let if_exists = word(tokens.get(index), "if") && word(tokens.get(index + 1), "exists");
        if if_exists {
            index += 2;
        }
        let name = name(&tokens, &mut index)?;
        finish(&tokens, index)?;
        return Ok(Some(Statement::DropPublication { name, if_exists }));
    }
    if word(tokens.first(), "alter") && word(tokens.get(1), "publication") {
        index = 2;
        let publication_name = name(&tokens, &mut index)?;
        let mut database = None;
        let mut tables = None;
        let mut accounts = None;
        let mut comment = None;
        while index < tokens.len() && tokens.get(index) != Some(&Token::SemiColon) {
            if word(tokens.get(index), "database") {
                if database.is_some() {
                    return Err(bad("duplicate ALTER PUBLICATION DATABASE clause"));
                }
                index += 1;
                database = Some(name(&tokens, &mut index)?);
            } else if word(tokens.get(index), "table") {
                if tables.is_some() {
                    return Err(bad("duplicate ALTER PUBLICATION TABLE clause"));
                }
                index += 1;
                tables = Some(names_until(
                    &tokens,
                    &mut index,
                    &["database", "table", "account", "comment"],
                )?);
            } else if word(tokens.get(index), "account") {
                if accounts.is_some() {
                    return Err(bad("duplicate ALTER PUBLICATION ACCOUNT clause"));
                }
                index += 1;
                let change = if word(tokens.get(index), "all") {
                    index += 1;
                    AccountChange::Set(PublicationAccounts::All)
                } else if word(tokens.get(index), "add") || word(tokens.get(index), "drop") {
                    let add = word(tokens.get(index), "add");
                    index += 1;
                    let names = names_until(
                        &tokens,
                        &mut index,
                        &["database", "table", "account", "comment"],
                    )?;
                    if add {
                        AccountChange::Add(names)
                    } else {
                        AccountChange::Drop(names)
                    }
                } else {
                    AccountChange::Set(PublicationAccounts::Named(names_until(
                        &tokens,
                        &mut index,
                        &["database", "table", "account", "comment"],
                    )?))
                };
                accounts = Some(change);
            } else if word(tokens.get(index), "comment") {
                if comment.is_some() {
                    return Err(bad("duplicate ALTER PUBLICATION COMMENT clause"));
                }
                index += 1;
                if tokens.get(index) == Some(&Token::Eq) {
                    index += 1;
                }
                comment = Some(string(tokens.get(index))?);
                index += 1;
            } else {
                return Err(Error::unsupported(
                    "ALTER PUBLICATION option is not implemented",
                ));
            }
        }
        if database.is_none() && tables.is_none() && accounts.is_none() && comment.is_none() {
            return Err(bad("ALTER PUBLICATION requires a change"));
        }
        finish(&tokens, index)?;
        return Ok(Some(Statement::AlterPublication {
            name: publication_name,
            database,
            tables,
            accounts,
            comment,
        }));
    }
    if word(tokens.first(), "create") && word(tokens.get(1), "publication") {
        index = 2;
        let if_not_exists = word(tokens.get(index), "if")
            && word(tokens.get(index + 1), "not")
            && word(tokens.get(index + 2), "exists");
        if if_not_exists {
            index += 3;
        }
        let publication_name = name(&tokens, &mut index)?;
        expect(&tokens, &mut index, "database")?;
        let database = name(&tokens, &mut index)?;
        let tables = if word(tokens.get(index), "table") {
            index += 1;
            names_until(&tokens, &mut index, &["account"])?
        } else {
            vec!["*".into()]
        };
        expect(&tokens, &mut index, "account")?;
        let accounts = if word(tokens.get(index), "all") {
            index += 1;
            PublicationAccounts::All
        } else {
            PublicationAccounts::Named(names_until(&tokens, &mut index, &["comment"])?)
        };
        let comment = if word(tokens.get(index), "comment") {
            index += 1;
            if tokens.get(index) == Some(&Token::Eq) {
                index += 1;
            }
            let value = string(tokens.get(index))?;
            index += 1;
            value
        } else {
            String::new()
        };
        finish(&tokens, index)?;
        return Ok(Some(Statement::CreatePublication {
            name: publication_name,
            database,
            tables,
            accounts,
            comment,
            if_not_exists,
        }));
    }
    if word(tokens.first(), "create") && word(tokens.get(1), "database") {
        index = 2;
        let if_not_exists = word(tokens.get(index), "if")
            && word(tokens.get(index + 1), "not")
            && word(tokens.get(index + 2), "exists");
        if if_not_exists {
            index += 3;
        }
        let database = name(&tokens, &mut index)?;
        if !word(tokens.get(index), "from") {
            return Ok(None);
        }
        index += 1;
        let source_account = name(&tokens, &mut index)?;
        expect(&tokens, &mut index, "publication")?;
        let publication = name(&tokens, &mut index)?;
        finish(&tokens, index)?;
        return Ok(Some(Statement::CreateSubscription {
            database,
            source_account,
            publication,
            if_not_exists,
        }));
    }
    Ok(None)
}

fn creation_time() -> Result<String> {
    let now = crate::temporal_conversion::utc_timestamp(std::time::SystemTime::now(), 0)?;
    let Cell::Timestamp(value) =
        crate::timestamp::assignment(now, 0, &crate::time_zone::TimeZone::utc())?
    else {
        unreachable!()
    };
    Ok(value)
}

fn check_source(view: &View<'_>, tenant: u64, database: &str, tables: &[String]) -> Result<()> {
    if crate::system_relations::is_virtual_database(database) {
        return Err(Error::new(
            1105,
            "HY000",
            "system databases cannot be published",
        ));
    }
    publication::reject_write(view, tenant, database)?;
    view.database_exists(database)?;
    let available = view.tables(database)?;
    for table in tables.iter().filter(|table| *table != "*") {
        if !available.iter().any(|candidate| candidate == table) {
            return Err(Error::new(
                1146,
                "42S02",
                format!("no such table {database}.{table}"),
            ));
        }
    }
    Ok(())
}

fn check_accounts(view: &View<'_>, publisher: u64, accounts: &PublicationAccounts) -> Result<()> {
    let PublicationAccounts::Named(accounts) = accounts else {
        return Ok(());
    };
    if accounts.is_empty() {
        return Err(bad("publication requires at least one target account"));
    }
    for account in accounts {
        let tenant = publication::account_tenant(view, account)?.ok_or_else(|| {
            Error::new(
                1105,
                "HY000",
                format!("publication account {account} does not exist"),
            )
        })?;
        if tenant == publisher {
            return Err(Error::new(
                1105,
                "HY000",
                "an account cannot subscribe to its own publication",
            ));
        }
    }
    Ok(())
}

fn prepare_write(tx: &WriteTransaction) -> Result<()> {
    initialize_format(tx, crate::storage::FormatFeature::Creator)?;
    crate::indexes::initialize(tx)?;
    crate::ivfflat::initialize(tx)?;
    role_rules::initialize(tx)?;
    publication::initialize(tx)
}

fn write(
    tx: &WriteTransaction,
    view: &View<'_>,
    tenant: u64,
    statement: Statement,
    catalog_source: &str,
) -> Result<()> {
    match statement {
        Statement::CreatePublication {
            name,
            database,
            tables,
            accounts,
            comment,
            if_not_exists,
        } => {
            if publication::publication(view, tenant, &name)?.is_some() {
                if if_not_exists {
                    return Ok(());
                }
                return Err(Error::new(1105, "HY000", "publication already exists"));
            }
            check_source(view, tenant, &database, &tables)?;
            check_accounts(view, tenant, &accounts)?;
            let account = publication::account_name(view, tenant)?;
            prepare_write(tx)?;
            publication::save_publication(
                tx,
                &Publication {
                    tenant,
                    account,
                    name,
                    database,
                    tables,
                    accounts,
                    comment,
                    created_time: creation_time()?,
                    update_time: None,
                },
            )
        }
        Statement::AlterPublication {
            name,
            database,
            tables,
            accounts,
            comment,
        } => {
            let Some(mut publication) = publication::publication(view, tenant, &name)? else {
                return Err(Error::new(1105, "HY000", "publication does not exist"));
            };
            if let Some(database) = database {
                publication.database = database;
            }
            if let Some(tables) = tables {
                publication.tables = tables;
            }
            check_source(view, tenant, &publication.database, &publication.tables)?;
            match accounts {
                Some(AccountChange::Set(accounts)) => publication.accounts = accounts,
                Some(AccountChange::Add(accounts)) => {
                    let PublicationAccounts::Named(current) = &mut publication.accounts else {
                        return Err(bad("cannot add accounts to ACCOUNT ALL"));
                    };
                    for account in accounts {
                        if !current.contains(&account) {
                            current.push(account);
                        }
                    }
                    current.sort();
                }
                Some(AccountChange::Drop(accounts)) => {
                    let PublicationAccounts::Named(current) = &mut publication.accounts else {
                        return Err(bad("cannot drop accounts from ACCOUNT ALL"));
                    };
                    current.retain(|current| !accounts.contains(current));
                }
                None => {}
            }
            check_accounts(view, tenant, &publication.accounts)?;
            if let Some(comment) = comment {
                publication.comment = comment;
            }
            publication.update_time = Some(creation_time()?);
            prepare_write(tx)?;
            publication::save_publication(tx, &publication)
        }
        Statement::DropPublication { name, if_exists } => {
            if publication::publication(view, tenant, &name)?.is_none() {
                if if_exists {
                    return Ok(());
                }
                return Err(Error::new(1105, "HY000", "publication does not exist"));
            }
            prepare_write(tx)?;
            publication::delete_publication(tx, tenant, &name)
        }
        Statement::CreateSubscription {
            database,
            source_account,
            publication: publication_name,
            if_not_exists,
        } => {
            if view.databases()?.iter().any(|name| name == &database) {
                if if_not_exists {
                    return Ok(());
                }
                return Err(Error::new(1007, "HY000", "database already exists"));
            }
            let pub_tenant = publication::account_tenant(view, &source_account)?
                .ok_or_else(|| Error::new(1105, "HY000", "publication account does not exist"))?;
            if pub_tenant == tenant {
                return Err(Error::new(
                    1105,
                    "HY000",
                    "an account cannot subscribe to its own publication",
                ));
            }
            let Some(publication) = publication::publication(view, pub_tenant, &publication_name)?
            else {
                return Err(Error::new(1105, "HY000", "publication does not exist"));
            };
            let sub_account = publication::account_name(view, tenant)?;
            let allowed = match &publication.accounts {
                PublicationAccounts::All => true,
                PublicationAccounts::Named(accounts) => accounts.contains(&sub_account),
            };
            if !allowed {
                return Err(Error::new(
                    1105,
                    "HY000",
                    "account is not authorized for this publication",
                ));
            }
            if publication::subscription_for_publication(
                view,
                tenant,
                pub_tenant,
                &publication_name,
            )?
            .is_some()
            {
                return Err(Error::new(
                    1105,
                    "HY000",
                    "publication is already subscribed by this account",
                ));
            }
            let source_view = match view {
                View::Read(tx, _, _) => View::Read(tx, pub_tenant, None),
                View::Write(tx, _, _) => View::Write(tx, pub_tenant, None),
            };
            check_source(
                &source_view,
                pub_tenant,
                &publication.database,
                &publication.tables,
            )?;
            prepare_write(tx)?;
            let source = crate::sql::database_source(catalog_source)?;
            let id = crate::object_ids::create_database(tx, &tenant_key(tenant, &database))?;
            crate::object_ids::record_database_sql(tx, id, &source)?;
            publication::save_subscription(
                tx,
                &Subscription {
                    sub_tenant: tenant,
                    sub_account,
                    sub_name: database,
                    sub_time: creation_time()?,
                    pub_tenant,
                    pub_account: source_account,
                    pub_name: publication_name,
                },
            )
        }
        Statement::ShowPublications
        | Statement::ShowSubscriptions { .. }
        | Statement::ShowCreatePublication(_)
        | Statement::ShowCreateDatabase(_) => Err(storage("invalid publication write statement")),
    }
}

fn execute_write(
    session: &mut Session,
    statement: Statement,
    catalog_source: &str,
) -> Result<Reply> {
    if !session.autocommit && session.transaction.is_none() {
        session.begin_transaction(false)?;
    }
    if session.transaction.is_some() {
        session.promote_staged_exclusive()?;
        if session.isolation == TransactionIsolation::ReadCommitted {
            let logical = session.acquire_logical_lock(
                super::row_locks::Lock::Exclusive,
                Duration::from_secs(session.lock_wait_timeout),
            )?;
            session.logical = Some(logical);
            session.refresh_read_committed_snapshot()?;
            if session.permit.as_ref().is_some_and(|permit| permit.shared) {
                session.upgrade_shared_writer()?;
            }
        }
        session.ensure_write_transaction(false)?;
        let Some(Transaction::Write(tx)) = &session.transaction else {
            unreachable!("publication write upgrade installs a write transaction")
        };
        let view = View::Write(tx, session.tenant, None);
        write(tx, &view, session.tenant, statement, catalog_source)?;
        return Ok(Reply {
            in_transaction: true,
            ..Reply::default()
        });
    }
    let (tx, _permit) = session.engine.write_with_policy(
        session.isolation,
        &session.cancel,
        session.statement_write_timeout(None),
    )?;
    let view = View::Write(&tx, session.tenant, None);
    view.check_tenant()?;
    write(&tx, &view, session.tenant, statement, catalog_source)?;
    check_cancel(&session.cancel)?;
    #[cfg(test)]
    checkpoint("before_commit")?;
    tx.commit()
        .map_err(|error| storage(format!("publication commit outcome unknown: {error}")))?;
    #[cfg(test)]
    checkpoint("after_commit")?;
    Ok(Reply::default())
}

#[cfg(test)]
fn checkpoint(stage: &str) -> Result<()> {
    use std::io::Write;
    if std::env::var("MORS_TEST_PUBLICATION_FAIL").as_deref() == Ok(stage) {
        return Err(storage("injected publication commit failure"));
    }
    if std::env::var("MORS_TEST_PUBLICATION_CRASH").as_deref() == Ok(stage) {
        println!("publication-checkpoint:{stage}");
        std::io::stdout().flush().unwrap();
        loop {
            std::thread::park();
        }
    }
    Ok(())
}

fn columns(definitions: &[(&str, Kind)]) -> Vec<Column> {
    definitions
        .iter()
        .map(|(name, kind)| Column::new((*name).into(), kind))
        .collect()
}

fn manual_show_columns(definitions: &[(&str, Kind)]) -> Vec<Column> {
    let mut columns = columns(definitions);
    for column in &mut columns {
        if column.kind == "text" {
            column.kind = "manual_text".into();
        }
    }
    columns
}

fn show(session: &Session, statement: Statement) -> Result<Reply> {
    session.with_view(|view| match statement {
        Statement::ShowPublications => Ok(Reply {
            columns: manual_show_columns(&[
                ("publication", Kind::Varchar(64)),
                ("database", Kind::Varchar(5000)),
                ("tables", Kind::Text),
                ("sub_account", Kind::Text),
                ("subscribed_accounts", Kind::Text),
                ("create_time", Kind::Timestamp(0)),
                ("update_time", Kind::Timestamp(0)),
                ("comments", Kind::Text),
            ]),
            rows: publication::publication_rows(&view, session.tenant, false)?
                .into_iter()
                .map(|(_, row)| row)
                .collect(),
            in_transaction: session.transaction.is_some(),
            ..Reply::default()
        }),
        Statement::ShowSubscriptions { all } => {
            let mut rows = publication::subscription_rows(&view, session.tenant, false, false)?
                .into_iter()
                .map(|(_, row)| row)
                .collect::<Vec<_>>();
            if !all {
                rows.retain(|row| row.get(6) != Some(&Cell::Null));
            }
            Ok(Reply {
                columns: manual_show_columns(&[
                    ("pub_name", Kind::Varchar(64)),
                    ("pub_account", Kind::Varchar(300)),
                    ("pub_database", Kind::Varchar(5000)),
                    ("pub_tables", Kind::Text),
                    ("pub_comment", Kind::Text),
                    ("pub_time", Kind::Timestamp(0)),
                    ("sub_name", Kind::Varchar(5000)),
                    ("sub_time", Kind::Timestamp(0)),
                    ("status", Kind::Int8),
                ]),
                rows,
                in_transaction: session.transaction.is_some(),
                ..Reply::default()
            })
        }
        Statement::ShowCreatePublication(name) => {
            let publication = publication::publication(&view, session.tenant, &name)?
                .ok_or_else(|| Error::new(1105, "HY000", "publication does not exist"))?;
            let accounts = match publication.accounts {
                PublicationAccounts::All => "all".into(),
                PublicationAccounts::Named(accounts) => accounts.join(","),
            };
            let mut sql = format!(
                "CREATE PUBLICATION {} DATABASE {}",
                publication.name, publication.database
            );
            if publication.tables != ["*"] {
                sql.push_str(&format!(" TABLE {}", publication.tables.join(",")));
            }
            sql.push_str(&format!(" ACCOUNT {accounts}"));
            Ok(Reply {
                columns: columns(&[
                    ("Publication", Kind::Varchar(64)),
                    ("Create Publication", Kind::Text),
                ]),
                rows: vec![vec![Cell::Text(publication.name), Cell::Text(sql)]],
                in_transaction: session.transaction.is_some(),
                ..Reply::default()
            })
        }
        Statement::ShowCreateDatabase(database) => {
            view.database_exists(&database)?;
            let sql = if let Some(subscription) =
                publication::subscription(&view, session.tenant, &database)?
            {
                format!(
                    "create database {} from {} publication {}",
                    database, subscription.pub_account, subscription.pub_name
                )
            } else {
                format!("create database {database}")
            };
            Ok(Reply {
                columns: columns(&[
                    ("Database", Kind::Varchar(5000)),
                    ("Create Database", Kind::Text),
                ]),
                rows: vec![vec![Cell::Text(database), Cell::Text(sql)]],
                in_transaction: session.transaction.is_some(),
                ..Reply::default()
            })
        }
        Statement::CreatePublication { .. }
        | Statement::AlterPublication { .. }
        | Statement::DropPublication { .. }
        | Statement::CreateSubscription { .. } => {
            Err(storage("invalid publication read statement"))
        }
    })
}

pub(super) fn execute(
    session: &mut Session,
    sql: &str,
    params: &[Cell],
    prepare: bool,
    catalog_source: &str,
) -> Result<Option<Reply>> {
    let Some(statement) = parse(sql)? else {
        return Ok(None);
    };
    if prepare || !params.is_empty() {
        return Err(Error::unsupported(
            "parameters and PREPARE for publication statements are not implemented",
        ));
    }
    if matches!(
        statement,
        Statement::CreatePublication { .. }
            | Statement::AlterPublication { .. }
            | Statement::DropPublication { .. }
            | Statement::CreateSubscription { .. }
    ) {
        if session.principal.is_some() {
            return Err(roles::denied());
        }
        return execute_write(session, statement, catalog_source).map(Some);
    }
    show(session, statement).map(Some)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        fs,
        path::PathBuf,
        process::{Command, Stdio},
        sync::Arc,
        time::{Duration, Instant, SystemTime, UNIX_EPOCH},
    };

    fn sql(session: &mut Session, statement: &str) -> Reply {
        session
            .execute(statement, &[], false)
            .unwrap_or_else(|error| panic!("{statement}: {error:?}"))
    }

    fn path(label: &str) -> PathBuf {
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        std::env::temp_dir().join(format!(
            "mors-publication-{}-{label}-{nonce}",
            std::process::id()
        ))
    }

    fn subscriber(engine: &Arc<Engine>) -> Session {
        let tenant = engine
            .internal_account_admin("subscriber", "admin")
            .unwrap()
            .unwrap()
            .tenant;
        engine.session_for_tenant(tenant).unwrap()
    }

    #[test]
    #[ignore = "subprocess fixture for the parent fault-injection test"]
    fn fault_child() {
        let path =
            std::env::var("MORS_TEST_PUBLICATION_PATH").expect("missing parent test fixture");
        let operation = std::env::var("MORS_TEST_PUBLICATION_OPERATION").unwrap();
        let engine = Engine::open(std::path::Path::new(&path)).unwrap();
        let (mut session, statement) = match operation.as_str() {
            "publication" => (
                engine.session(),
                "CREATE PUBLICATION durable DATABASE source ACCOUNT subscriber",
            ),
            "subscription" => (
                subscriber(&engine),
                "CREATE DATABASE shared FROM sys PUBLICATION durable",
            ),
            _ => panic!("unknown publication fault operation"),
        };
        let result = session.execute(statement, &[], false);
        if std::env::var_os("MORS_TEST_PUBLICATION_FAIL").is_some() {
            assert!(
                result
                    .unwrap_err()
                    .message
                    .contains("injected publication commit failure")
            );
        } else if std::env::var_os("MORS_TEST_PUBLICATION_CRASH").is_none() {
            result.unwrap();
        }
    }

    #[test]
    fn publication_and_subscription_commit_are_atomic_under_failure_and_kill() {
        for operation in ["publication", "subscription"] {
            for stage in ["before_commit", "after_commit"] {
                for crash in [false, true] {
                    let path = path(&format!("{operation}-{stage}-{crash}"));
                    let engine = Engine::open(&path).unwrap();
                    let mut sys = engine.session();
                    sql(&mut sys, "CREATE DATABASE source");
                    sql(&mut sys, "CREATE TABLE source.items(id INT PRIMARY KEY)");
                    sql(
                        &mut sys,
                        "CREATE ACCOUNT subscriber ADMIN_NAME admin IDENTIFIED BY 'synthetic'",
                    );
                    if operation == "subscription" {
                        sql(
                            &mut sys,
                            "CREATE PUBLICATION durable DATABASE source ACCOUNT subscriber",
                        );
                    }
                    drop((sys, engine));

                    let log = path.join("publication-child.log");
                    let output = fs::File::create(&log).unwrap();
                    let errors = output.try_clone().unwrap();
                    let mut child = Command::new(std::env::current_exe().unwrap())
                        .args([
                            "--ignored",
                            "--exact",
                            "engine::publication_sql::tests::fault_child",
                            "--nocapture",
                        ])
                        .env("MORS_TEST_PUBLICATION_PATH", &path)
                        .env("MORS_TEST_PUBLICATION_OPERATION", operation)
                        .env(
                            if crash {
                                "MORS_TEST_PUBLICATION_CRASH"
                            } else {
                                "MORS_TEST_PUBLICATION_FAIL"
                            },
                            stage,
                        )
                        .stdout(Stdio::from(output))
                        .stderr(Stdio::from(errors))
                        .spawn()
                        .unwrap();
                    let deadline = Instant::now() + Duration::from_secs(20);
                    if crash {
                        while !fs::read_to_string(&log)
                            .unwrap_or_default()
                            .contains(&format!("publication-checkpoint:{stage}"))
                        {
                            assert!(
                                child.try_wait().unwrap().is_none() && Instant::now() < deadline,
                                "publication checkpoint not reached: {}",
                                fs::read_to_string(&log).unwrap_or_default()
                            );
                            std::thread::sleep(Duration::from_millis(10));
                        }
                        child.kill().unwrap();
                        child.wait().unwrap();
                    } else {
                        assert!(child.wait().unwrap().success());
                    }

                    let engine = Engine::open(&path).unwrap();
                    let mut sys = engine.session();
                    let publications = sql(&mut sys, "SHOW PUBLICATIONS");
                    let expected_publication =
                        operation == "subscription" || stage == "after_commit";
                    assert_eq!(
                        publications
                            .rows
                            .iter()
                            .any(|row| row.first() == Some(&Cell::Text("durable".into()))),
                        expected_publication,
                        "{operation} {stage} crash={crash}"
                    );
                    drop(sys);
                    let mut subscriber = subscriber(&engine);
                    let subscriptions = sql(&mut subscriber, "SHOW SUBSCRIPTIONS");
                    let expected_subscription =
                        operation == "subscription" && stage == "after_commit";
                    assert_eq!(
                        subscriptions.rows.len(),
                        usize::from(expected_subscription),
                        "{operation} {stage} crash={crash}"
                    );
                    if expected_subscription {
                        assert_eq!(
                            sql(&mut subscriber, "SHOW TABLES FROM shared").rows.len(),
                            1
                        );
                        assert_eq!(
                            sql(&mut subscriber, "SELECT COUNT(*) FROM shared.items").rows,
                            vec![vec![Cell::Int(0)]]
                        );
                    }
                    drop((subscriber, engine));
                    fs::remove_dir_all(path).unwrap();
                }
            }
        }
    }
}
