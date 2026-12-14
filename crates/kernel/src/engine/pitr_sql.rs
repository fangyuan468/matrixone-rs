//! Narrow table PITR SQL entry. All durable state belongs to the Rocks history owner.
use super::*;
use sqlparser::{
    dialect::MySqlDialect,
    tokenizer::{Token, Tokenizer},
};

fn word(token: Option<&Token>, expected: &str) -> bool {
    matches!(token, Some(Token::Word(w)) if w.quote_style.is_none() && w.value.eq_ignore_ascii_case(expected))
}
fn expect(tokens: &[Token], i: &mut usize, expected: &str) -> Result<()> {
    if !word(tokens.get(*i), expected) {
        return Err(crate::types::bad(format!(
            "expected {expected} in PITR statement"
        )));
    }
    *i += 1;
    Ok(())
}
fn identifier(tokens: &[Token], i: &mut usize) -> Result<String> {
    let Some(Token::Word(w)) = tokens.get(*i) else {
        return Err(crate::types::bad("expected PITR identifier"));
    };
    *i += 1;
    crate::schema::ident(&w.value)
}
fn text(tokens: &[Token], i: &mut usize) -> Result<String> {
    let Some(Token::SingleQuotedString(value)) = tokens.get(*i) else {
        return Err(crate::types::bad("expected PITR string"));
    };
    *i += 1;
    Ok(value.clone())
}
fn commit_pitr(session: &Session, tx: WriteTransaction) -> Result<()> {
    // Column restores are staged beside the Rocks history writes. The SQL
    // publisher is what makes those staged rows visible after commit.
    if tx.has_column_pending() {
        return commit_sql_write(tx, &session.engine, Some(&session.cancel));
    }
    tx.commit()
        .map_err(|e| storage(format!("PITR commit outcome unknown: {e}")))
}

fn timestamp(at: &str) -> Result<u64> {
    let value = chrono::NaiveDateTime::parse_from_str(at, "%Y-%m-%d %H:%M:%S%.f")
        .map_err(|_| crate::types::bad("invalid PITR timestamp"))?;
    value
        .and_utc()
        .timestamp_nanos_opt()
        .and_then(|v| u64::try_from(v).ok())
        .ok_or_else(|| crate::types::bad("PITR timestamp outside supported range"))
}

fn policies(view: &View<'_>) -> Result<Vec<crate::rocks::history::PolicyInfo>> {
    match view {
        View::Read(tx, _, _) => tx.history_policies(),
        View::Write(tx, _, _) => tx.history_policies(),
    }
    .map_err(storage)
}

pub(super) fn catalog(
    view: &View<'_>,
    cancel: &AtomicBool,
) -> Result<Vec<(String, crate::types::Row)>> {
    let mut output = Vec::new();
    for policy in policies(view)? {
        check_cancel(cancel)?;
        let account = match policy.account_name {
            Some(name) => name,
            None => publication::account_name(view, policy.owner)?,
        };
        let timestamp = |value: Option<u64>| -> Result<Cell> {
            value
                .map(|value| i64::try_from(value).map(Cell::Int).map_err(storage))
                .unwrap_or(Ok(Cell::Null))
        };
        let key = format!("{}/{}", policy.owner, policy.name);
        output.push((
            key,
            vec![
                policy.uuid.map_or(Cell::Null, Cell::Text),
                Cell::Text(policy.name),
                Cell::UInt(policy.owner),
                timestamp(Some(policy.created))?,
                timestamp(policy.modified)?,
                Cell::Text(policy.level),
                Cell::UInt(policy.target),
                Cell::Text(account),
                Cell::Text(policy.database),
                Cell::Text(policy.table),
                Cell::UInt(policy.object_id),
                Cell::Int(i64::from(policy.length)),
                Cell::Text(policy.unit),
                Cell::Int(1),
                timestamp(Some(policy.created))?,
                Cell::Text("user".into()),
            ],
        ));
    }
    Ok(output)
}

pub(super) fn show(
    view: &View<'_>,
    context: EvalContext<'_>,
    filter: Option<&sqlparser::ast::Expr>,
    prepare: bool,
) -> Result<Reply> {
    let definitions = [
        ("PITR_NAME", 1, Kind::Varchar(5000)),
        ("CREATED_TIME", 3, Kind::DateTime(0)),
        ("MODIFIED_TIME", 4, Kind::DateTime(0)),
        ("PITR_LEVEL", 5, Kind::Varchar(10)),
        ("ACCOUNT_NAME", 7, Kind::Varchar(300)),
        ("DATABASE_NAME", 8, Kind::Varchar(5000)),
        ("TABLE_NAME", 9, Kind::Varchar(5000)),
        ("PITR_LENGTH", 11, Kind::Uint8),
        ("PITR_UNIT", 12, Kind::Varchar(10)),
    ];
    let mut schema = crate::system_relations::SystemTable::Pitr.schema()?;
    let original = schema.fields.clone();
    schema.fields = definitions
        .iter()
        .map(|(name, index, kind)| {
            let mut field = original[*index].clone();
            field.name = name.to_ascii_lowercase();
            field.kind = kind.clone();
            field
        })
        .collect();
    if let Some(expr) = filter {
        crate::bind::validate_predicate(expr, Some(&schema))?;
    }
    let mut values = policies(view)?;
    values.retain(|policy| policy.owner == context.tenant);
    values.sort_by(|a, b| b.created.cmp(&a.created).then_with(|| a.name.cmp(&b.name)));
    let mut rows = Vec::new();
    if !prepare {
        for policy in values {
            check_cancel(context.cancel)?;
            let date = |ns: Option<u64>| -> Result<Cell> {
                let Some(ns) = ns else { return Ok(Cell::Null) };
                let utc = chrono::DateTime::from_timestamp((ns / 1_000_000_000) as i64, 0)
                    .ok_or_else(|| storage("invalid PITR time"))?
                    .naive_utc();
                Ok(Cell::DateTime(
                    context
                        .time_zone
                        .local_from_utc(utc)
                        .format("%Y-%m-%d %H:%M:%S%.6f")
                        .to_string(),
                ))
            };
            let account = match policy.account_name {
                Some(name) => name,
                None => publication::account_name(view, policy.owner)?,
            };
            let row = vec![
                Cell::Text(policy.name),
                date(Some(policy.created))?,
                date(policy.modified)?,
                Cell::Text(policy.level),
                Cell::Text(account),
                Cell::Text(if policy.database.is_empty() {
                    "*".into()
                } else {
                    policy.database
                }),
                Cell::Text(if policy.table.is_empty() {
                    "*".into()
                } else {
                    policy.table
                }),
                Cell::Int(i64::from(policy.length)),
                Cell::Text(policy.unit),
            ];
            if let Some(expr) = filter
                && crate::expr::truth(crate::expr::eval(expr, Some(&schema), &row, context)?)?
                    != Some(true)
            {
                continue;
            }
            rows.push(row);
        }
    }
    let columns = definitions
        .into_iter()
        .map(|(name, _, kind)| Column::new(name.into(), &kind))
        .collect();
    Ok(Reply {
        columns,
        rows,
        ..Default::default()
    })
}

enum Target {
    Account(Option<String>),
    Database(String),
    Table(String, String),
}
enum Statement {
    Create {
        name: String,
        target: Target,
        hours: u32,
        unit: String,
        if_not_exists: bool,
    },
    Drop {
        name: String,
        if_exists: bool,
    },
    Alter {
        name: String,
        hours: u32,
        unit: String,
        if_exists: bool,
    },
    Restore {
        name: String,
        account: String,
        database: String,
        table: Option<String>,
        at: String,
    },
}
fn parse(sql: &str) -> Result<Option<Statement>> {
    let trimmed = sql.trim_start();
    if !["create", "restore", "drop", "alter"].iter().any(|prefix| {
        trimmed
            .get(..prefix.len())
            .is_some_and(|word| word.eq_ignore_ascii_case(prefix))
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
    let mut tokens: Vec<_> = raw
        .into_iter()
        .filter(|t| !matches!(t, Token::Whitespace(_) | Token::EOF))
        .collect();
    if tokens.last() == Some(&Token::SemiColon) {
        tokens.pop();
    }
    let create = word(tokens.first(), "create") && word(tokens.get(1), "pitr");
    let drop = word(tokens.first(), "drop") && word(tokens.get(1), "pitr");
    let alter = word(tokens.first(), "alter") && word(tokens.get(1), "pitr");
    let restore = word(tokens.first(), "restore")
        && tokens
            .windows(2)
            .any(|p| word(p.first(), "from") && word(p.get(1), "pitr"));
    if !create && !restore && !drop && !alter {
        return Ok(None);
    }
    let mut i = 2;
    let statement = if create {
        let if_not_exists = if word(tokens.get(i), "if") {
            i += 1;
            expect(&tokens, &mut i, "not")?;
            expect(&tokens, &mut i, "exists")?;
            true
        } else {
            false
        };
        let name = identifier(&tokens, &mut i)?;
        let has_for = word(tokens.get(i), "for");
        if has_for {
            i += 1;
        }
        let target = if !has_for {
            Target::Account(None)
        } else if word(tokens.get(i), "account") {
            i += 1;
            Target::Account(if word(tokens.get(i), "range") {
                None
            } else {
                Some(identifier(&tokens, &mut i)?)
            })
        } else if word(tokens.get(i), "table") {
            i += 1;
            Target::Table(identifier(&tokens, &mut i)?, identifier(&tokens, &mut i)?)
        } else if word(tokens.get(i), "database") {
            i += 1;
            let database = identifier(&tokens, &mut i)?;
            if word(tokens.get(i), "table") {
                i += 1;
                Target::Table(database, identifier(&tokens, &mut i)?)
            } else {
                Target::Database(database)
            }
        } else {
            return Err(Error::unsupported("PITR target is not implemented"));
        };
        expect(&tokens, &mut i, "range")?;
        let Some(Token::Number(value, _)) = tokens.get(i) else {
            return Err(crate::types::bad("invalid PITR range"));
        };
        let hours: u32 = value
            .parse()
            .map_err(|_| crate::types::bad("invalid PITR range"))?;
        i += 1;
        let unit = text(&tokens, &mut i)?;
        let unit = unit.to_ascii_lowercase();
        if !["h", "d", "mo", "y"].contains(&unit.as_str()) {
            return Err(crate::types::bad("invalid PITR unit"));
        }
        if !(1..=100).contains(&hours) {
            return Err(crate::types::bad("PITR range must be 1..100"));
        }
        Statement::Create {
            name,
            target,
            hours,
            unit,
            if_not_exists,
        }
    } else if drop || alter {
        let if_exists = if word(tokens.get(i), "if") {
            i += 1;
            expect(&tokens, &mut i, "exists")?;
            true
        } else {
            false
        };
        let name = identifier(&tokens, &mut i)?;
        if drop {
            Statement::Drop { name, if_exists }
        } else {
            expect(&tokens, &mut i, "range")?;
            let Some(Token::Number(value, _)) = tokens.get(i) else {
                return Err(crate::types::bad("invalid PITR range"));
            };
            let hours: u32 = value
                .parse()
                .map_err(|_| crate::types::bad("invalid PITR range"))?;
            i += 1;
            let unit = text(&tokens, &mut i)?.to_ascii_lowercase();
            if hours > 100 || !["h", "d", "mo", "y"].contains(&unit.as_str()) {
                return Err(crate::types::bad("invalid PITR range"));
            }
            Statement::Alter {
                name,
                hours,
                unit,
                if_exists,
            }
        }
    } else {
        if !word(tokens.get(1), "account") {
            return Err(Error::unsupported(
                "only account DATABASE TABLE PITR restore is implemented",
            ));
        }
        let account = identifier(&tokens, &mut i)?;
        expect(&tokens, &mut i, "database")?;
        let database = identifier(&tokens, &mut i)?;
        let table = if word(tokens.get(i), "table") {
            i += 1;
            Some(identifier(&tokens, &mut i)?)
        } else {
            None
        };
        expect(&tokens, &mut i, "from")?;
        expect(&tokens, &mut i, "pitr")?;
        let name = identifier(&tokens, &mut i)?;
        let at = text(&tokens, &mut i)?;
        Statement::Restore {
            name,
            account,
            database,
            table,
            at,
        }
    };
    if i != tokens.len() {
        return Err(Error::unsupported(
            "PITR statement contains unsupported clauses",
        ));
    }
    Ok(Some(statement))
}

pub(super) fn execute(
    session: &mut Session,
    sql: &str,
    params: &[Cell],
    prepare: bool,
) -> Result<Option<Reply>> {
    let Some(statement) = parse(sql)? else {
        return Ok(None);
    };
    if prepare || !params.is_empty() {
        return Err(Error::unsupported("prepared PITR is not implemented"));
    }
    if !session.autocommit || session.transaction.is_some() {
        return Err(Error::unsupported(
            "PITR requires autocommit and no active transaction",
        ));
    }
    let expected = if session.tenant == 0 {
        "moadmin"
    } else {
        "accountadmin"
    };
    if session
        .principal
        .as_ref()
        .is_some_and(|p| p.role != expected)
    {
        return Err(roles::denied());
    }
    let (tx, _permit) = session.engine.write_with_policy(
        session.isolation,
        &session.cancel,
        session.statement_write_timeout(),
    )?;
    let temporary = session
        .temporary
        .as_ref()
        .map(temporary::Temporary::read)
        .transpose()?;
    let view = View::Write(
        &tx,
        session.tenant,
        crate::storage::ViewLayers::temporary(temporary.as_ref()),
    );
    view.check_tenant()?;
    if let Some(principal) = &session.principal {
        roles::check(
            &view,
            principal,
            false,
            session.secondary_roles,
            &session.cancel,
        )?;
    }
    let invalid = |e: std::io::Error| Error::new(1105, "HY000", format!("PITR: {e}"));
    match &statement {
        Statement::Create {
            name,
            if_not_exists,
            target,
            hours,
            unit,
        } => {
            if name == "sys_mo_catalog_pitr" {
                return Err(crate::types::bad("PITR name is reserved"));
            }
            if tx
                .history_policy_exists(&crate::storage::tenant_key(session.tenant, name))
                .map_err(invalid)?
            {
                if *if_not_exists {
                    check_cancel(&session.cancel)?;
                    return Ok(Some(Reply::default()));
                }
                return Err(Error::new(
                    1105,
                    "HY000",
                    format!("internal error: pitr {name} already exists"),
                ));
            }
            let (level, physical, id, target_tenant) = match target {
                Target::Account(account) => {
                    if account.is_some() && session.tenant != 0 {
                        return Err(roles::denied());
                    }
                    let target = match account {
                        Some(name) => publication::account_tenant(&view, name)?
                            .ok_or_else(|| crate::types::bad("PITR account does not exist"))?,
                        None => session.tenant,
                    };
                    (
                        "account",
                        crate::storage::tenant_key(target, ""),
                        target,
                        target,
                    )
                }
                Target::Database(database) => {
                    if view.virtual_system_database(database)?
                        || view.subscription(session.tenant, database)?.is_some()
                    {
                        return Err(Error::unsupported(
                            "PITR requires a local ordinary database",
                        ));
                    }
                    view.database_exists(database)?;
                    let physical = crate::storage::tenant_key(session.tenant, database);
                    let id = crate::object_ids::database_id(&tx, &physical)?;
                    ("database", physical, id, session.tenant)
                }
                Target::Table(database, table) => {
                    if view.virtual_system_database(database)?
                        || view.subscription(session.tenant, database)?.is_some()
                    {
                        return Err(Error::unsupported(
                            "PITR requires a local ordinary database",
                        ));
                    }
                    let logical = format!("{database}.{table}");
                    if view.temporary(&logical)?.is_some() {
                        return Err(Error::unsupported(
                            "PITR on temporary tables is not implemented",
                        ));
                    }
                    let schema = view.schema(&logical)?;
                    let id = schema
                        .id
                        .ok_or_else(|| Error::unsupported("PITR requires a persistent table ID"))?;
                    (
                        "table",
                        crate::storage::tenant_key(session.tenant, &logical),
                        id,
                        session.tenant,
                    )
                }
            };
            let account_name = publication::account_name(&view, target_tenant)?;
            tx.create_history_policy(crate::rocks::history::NewHistoryPolicy {
                policy_key: &crate::storage::tenant_key(session.tenant, name),
                table: &physical,
                id,
                hours: *hours,
                unit,
                if_not_exists: *if_not_exists,
                account_name: &account_name,
                level,
            })
            .map_err(|error| {
                use crate::rocks::history::PolicyConflict;
                let conflict = error
                    .get_ref()
                    .and_then(|source| source.downcast_ref::<PolicyConflict>());
                let message = match conflict {
                    Some(PolicyConflict::Name) => format!("pitr {name} already exists"),
                    Some(PolicyConflict::Target) => match target {
                        Target::Account(_) => {
                            format!("account `{account_name}` already has a pitr")
                        }
                        Target::Database(database) => {
                            format!("database `{database}` already has a pitr")
                        }
                        Target::Table(database, table) => {
                            format!("database `{database}` table `{table}` already has a pitr")
                        }
                    },
                    None => return invalid(error),
                };
                Error::new(1105, "HY000", format!("internal error: {message}"))
            })?;
            check_cancel(&session.cancel)?;
            tx.commit()
                .map_err(|e| storage(format!("PITR commit outcome unknown: {e}")))?;
            return Ok(Some(Reply::default()));
        }
        Statement::Drop { name, if_exists } => {
            tx.drop_history_policy(
                &crate::storage::tenant_key(session.tenant, name),
                *if_exists,
            )
            .map_err(invalid)?;
            check_cancel(&session.cancel)?;
            tx.commit()
                .map_err(|e| storage(format!("PITR commit outcome unknown: {e}")))?;
            return Ok(Some(Reply::default()));
        }
        Statement::Alter {
            name,
            hours,
            unit,
            if_exists,
        } => {
            tx.alter_history_policy(
                &crate::storage::tenant_key(session.tenant, name),
                *hours,
                unit,
                *if_exists,
            )
            .map_err(invalid)?;
            check_cancel(&session.cancel)?;
            tx.commit()
                .map_err(|e| storage(format!("PITR commit outcome unknown: {e}")))?;
            return Ok(Some(Reply::default()));
        }
        Statement::Restore {
            name,
            account,
            database,
            at,
            table,
        } => {
            let at = timestamp(at)?;
            if !tx
                .history_policy_exists(&crate::storage::tenant_key(session.tenant, name))
                .map_err(invalid)?
            {
                return Err(Error::new(
                    1105,
                    "HY000",
                    format!("internal error: pitr {name} does not exist"),
                ));
            }
            if table.is_none() {
                if *account != publication::account_name(&view, session.tenant)? {
                    return Err(roles::denied());
                }
                if view.virtual_system_database(database)?
                    || view.subscription(session.tenant, database)?.is_some()
                {
                    return Err(Error::unsupported(
                        "PITR requires a local ordinary database",
                    ));
                }
                view.database_exists(database)?;
                let physical = view.key(database);
                let database_id = crate::object_ids::database_id(&tx, &physical)?;
                tx.restore_database_history(
                    &crate::storage::tenant_key(session.tenant, name),
                    &physical,
                    database_id,
                    at,
                )
                .map_err(invalid)?;
                check_cancel(&session.cancel)?;
                commit_pitr(session, tx)?;
                return Ok(Some(Reply::default()));
            }
        }
    }
    let Statement::Restore {
        name,
        account,
        database,
        table: Some(table),
        at,
    } = statement
    else {
        unreachable!()
    };
    if account != publication::account_name(&view, session.tenant)? {
        return Err(roles::denied());
    }
    if view.virtual_system_database(&database)?
        || view.subscription(session.tenant, &database)?.is_some()
    {
        return Err(Error::unsupported(
            "PITR requires a local ordinary database",
        ));
    }
    let logical = format!("{database}.{table}");
    if view.temporary(&logical)?.is_some() {
        return Err(Error::unsupported(
            "PITR on temporary tables is not implemented",
        ));
    }
    let physical = crate::storage::tenant_key(session.tenant, &logical);
    let policy_key = crate::storage::tenant_key(session.tenant, &name);
    let at = timestamp(&at)?;
    match view.schema(&logical) {
        Ok(schema) => {
            let current_id = schema
                .id
                .ok_or_else(|| storage("missing relation identity"))?;
            tx.history_reject_replaced_target(&physical, current_id, at)
                .map_err(invalid)?;
            tx.restore_history_policy(&policy_key, &physical, at)
                .map_err(invalid)?;
        }
        Err(error) if error.code == 1146 => {
            view.database_exists(&database)?;
            let database_id = crate::object_ids::database_id(&tx, &view.key(&database))?;
            let saved = tx
                .history_dropped_table(&policy_key, &physical, database_id, at)
                .map_err(invalid)?;
            let mut schema = saved.schema;
            schema.id = None;
            schema.primary_id = None;
            crate::object_ids::initialize_schema(&tx, &view.key(&database), &mut schema)?;
            if tx.column_candidate() {
                crate::write::validate_column_schema(&schema)?;
                let id = schema.id.ok_or_else(|| storage("missing table identity"))?;
                let column_schema = crate::storage::column_catalog::SchemaVersion::new(
                    1,
                    schema.fields.clone(),
                    schema.indexes.clone(),
                )
                .map_err(storage)?;
                crate::storage::column_mvcc::Publisher::initialize_in(&tx).map_err(storage)?;
                crate::object_ids::reserve_column_ids_in(
                    &tx,
                    crate::object_ids::ColumnIdKind::Row,
                    1,
                )?;
                crate::storage::column_catalog::create(&tx, session.tenant, id, &column_schema)
                    .map_err(storage)?;
                crate::storage::column_catalog::activate_new_table(&tx, session.tenant, id)
                    .map_err(storage)?;
            }
            let bytes = serde_json::to_vec(&schema).map_err(storage)?;
            tx.open_table(CATALOG)
                .map_err(storage)?
                .insert(physical.as_str(), bytes.as_slice())
                .map_err(storage)?;
            if tx.column_candidate() {
                tx.record_new_column_table(
                    session.tenant,
                    schema.id.ok_or_else(|| storage("missing table identity"))?,
                );
            }
            crate::ownership::record(
                &tx,
                session.tenant,
                &logical,
                session.principal.as_ref().map(|p| p.role_id),
            )?;
            #[cfg(test)]
            crate::ownership::checkpoint("pitr_restore_dropped_catalog")?;
            if tx.column_candidate() {
                let desired = saved
                    .rows
                    .iter()
                    .map(|(key, bytes)| (key.clone(), Some(bytes.clone())))
                    .collect::<Vec<_>>();
                check_cancel(&session.cancel)?;
                crate::storage::restore_column_history(
                    &tx,
                    &physical,
                    &schema,
                    &desired,
                    &mut |count| {
                        crate::object_ids::reserve_column_ids_in(
                            &tx,
                            crate::object_ids::ColumnIdKind::Row,
                            count,
                        )
                    },
                    &mut || {
                        #[cfg(test)]
                        crate::ownership::checkpoint("pitr_restore_row")?;
                        Ok(())
                    },
                )?;
                #[cfg(test)]
                {
                    for _ in &saved.rows {
                        crate::ownership::checkpoint("pitr_restore_dropped_row")?;
                    }
                }
            } else {
                let mut rows = tx.open_table(ROWS).map_err(storage)?;
                for (row, bytes) in saved.rows {
                    check_cancel(&session.cancel)?;
                    rows.insert(row.as_str(), bytes.as_slice())
                        .map_err(storage)?;
                    #[cfg(test)]
                    crate::ownership::checkpoint("pitr_restore_dropped_row")?;
                }
            }
        }
        Err(error) => return Err(error),
    }
    check_cancel(&session.cancel)?;
    commit_pitr(session, tx)?;
    Ok(Some(Reply::default()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};
    fn sql(session: &mut Session, statement: &str) -> Reply {
        session
            .execute(statement, &[], false)
            .unwrap_or_else(|e| panic!("{statement}: {e:?}"))
    }
    fn stamp() -> String {
        let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
        chrono::DateTime::from_timestamp(now.as_secs() as i64, now.subsec_nanos())
            .unwrap()
            .format("%Y-%m-%d %H:%M:%S%.9f")
            .to_string()
    }
    #[test]
    fn v7_database_restore_requires_matching_historical_catalog() {
        let root = std::env::temp_dir().join(format!(
            "mors-pitr-v7-database-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let cut;
        {
            let engine = Engine::open(&root).unwrap();
            let mut s = engine.session();
            sql(&mut s, "CREATE DATABASE d");
            sql(&mut s, "CREATE TABLE d.a(v INT)");
            sql(&mut s, "CREATE TABLE d.b(id INT PRIMARY KEY, v INT)");
            sql(&mut s, "INSERT INTO d.a VALUES(7),(7)");
            sql(&mut s, "INSERT INTO d.b VALUES(1,10)");
            sql(&mut s, "CREATE PITR p FOR DATABASE d RANGE 1 'h'");
            cut = stamp();
            sql(&mut s, "DELETE FROM d.a");
            sql(&mut s, "UPDATE d.b SET v=20 WHERE id=1");
        }
        {
            let engine = Engine::open(&root).unwrap();
            let mut s = engine.session();
            let restore = format!("RESTORE ACCOUNT sys DATABASE d FROM PITR p '{cut}'");
            sql(&mut s, &restore);
            assert_eq!(
                sql(&mut s, "SELECT v FROM d.a ORDER BY v").rows,
                vec![vec![Cell::Int(7)], vec![Cell::Int(7)]]
            );
            assert_eq!(
                sql(&mut s, "SELECT v FROM d.b").rows,
                vec![vec![Cell::Int(10)]]
            );
            sql(&mut s, "CREATE TABLE d.extra(v INT)");
            assert!(s.execute(&restore, &[], false).is_err());
            sql(&mut s, "DELETE FROM d.a");
            sql(&mut s, "DROP TABLE d.extra");
            sql(&mut s, &restore);
            assert_eq!(
                sql(&mut s, "SELECT v FROM d.a ORDER BY v").rows,
                vec![vec![Cell::Int(7)], vec![Cell::Int(7)]]
            );
            sql(&mut s, "DROP PITR p");
            sql(&mut s, "CREATE PITR p FOR DATABASE d RANGE 1 'h'");
            assert!(s.execute(&restore, &[], false).is_err());
            let new_cut = stamp();
            let new_restore = format!("RESTORE ACCOUNT sys DATABASE d FROM PITR p '{new_cut}'");
            sql(&mut s, &new_restore);
            sql(&mut s, "DROP TABLE d.a");
            assert!(s.execute(&new_restore, &[], false).is_err());
            assert_eq!(
                sql(&mut s, "SELECT v FROM d.b").rows,
                vec![vec![Cell::Int(10)]]
            );
        }
        std::fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn no_primary_history_restores_duplicate_rows_and_reused_keys_after_restart() {
        let root = std::env::temp_dir().join(format!(
            "mors-pitr-no-primary-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let first;
        let second;
        {
            let engine = Engine::open(&root).unwrap();
            let mut s = engine.session();
            sql(&mut s, "CREATE TABLE t(v INT)");
            sql(&mut s, "INSERT INTO t VALUES(7),(7),(2)");
            sql(&mut s, "CREATE PITR p FOR TABLE default t RANGE 1 'h'");
            sql(&mut s, "CREATE SNAPSHOT saved FOR TABLE default t");
            first = stamp();
            sql(&mut s, "DELETE FROM t WHERE v=2");
            sql(&mut s, "INSERT INTO t VALUES(3)");
            second = stamp();
            sql(&mut s, "DELETE FROM t");
            sql(&mut s, "INSERT INTO t VALUES(9),(9)");
        }
        {
            let engine = Engine::open(&root).unwrap();
            let mut s = engine.session();
            sql(
                &mut s,
                &format!("RESTORE ACCOUNT sys DATABASE default TABLE t FROM PITR p '{second}'"),
            );
            assert_eq!(
                sql(&mut s, "SELECT v FROM t ORDER BY v").rows,
                vec![vec![Cell::Int(3)], vec![Cell::Int(7)], vec![Cell::Int(7)]]
            );
            sql(
                &mut s,
                &format!("RESTORE ACCOUNT sys DATABASE default TABLE t FROM PITR p '{first}'"),
            );
            assert_eq!(
                sql(&mut s, "SELECT v FROM t ORDER BY v").rows,
                vec![vec![Cell::Int(2)], vec![Cell::Int(7)], vec![Cell::Int(7)]]
            );
            assert_eq!(
                sql(&mut s, "SELECT v FROM t{snapshot=saved} ORDER BY v").rows,
                vec![vec![Cell::Int(2)], vec![Cell::Int(7)], vec![Cell::Int(7)]]
            );
            sql(&mut s, "DROP PITR p");
            assert!(
                s.execute(
                    &format!("RESTORE ACCOUNT sys DATABASE default TABLE t FROM PITR p '{first}'"),
                    &[],
                    false
                )
                .is_err()
            );
        }
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn database_policy_restores_dropped_no_primary_duplicates() {
        let root = std::env::temp_dir().join(format!(
            "mors-pitr-no-primary-drop-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let cut;
        {
            let engine = Engine::open(&root).unwrap();
            let mut s = engine.session();
            sql(&mut s, "CREATE PITR p FOR DATABASE default RANGE 1 'h'");
            sql(&mut s, "CREATE TABLE t(v INT)");
            sql(&mut s, "INSERT INTO t VALUES(4),(4),(5)");
            cut = stamp();
            sql(&mut s, "UPDATE t SET v=8 WHERE v=5");
            sql(&mut s, "DROP TABLE t");
        }
        {
            let engine = Engine::open(&root).unwrap();
            let mut s = engine.session();
            sql(
                &mut s,
                &format!("RESTORE ACCOUNT sys DATABASE default TABLE t FROM PITR p '{cut}'"),
            );
            assert_eq!(
                sql(&mut s, "SELECT v FROM t ORDER BY v").rows,
                vec![vec![Cell::Int(4)], vec![Cell::Int(4)], vec![Cell::Int(5)]]
            );
            sql(&mut s, "INSERT INTO t VALUES(6)");
            assert_eq!(sql(&mut s, "SELECT v FROM t ORDER BY v").rows.len(), 4);
        }
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn database_policy_restores_dropped_identity_after_restart() {
        let root = std::env::temp_dir().join(format!(
            "mors-pitr-dropped-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let cut;
        {
            let engine = Engine::open(&root).unwrap();
            let mut s = engine.session();
            sql(&mut s, "CREATE PITR a RANGE 1 'h'");
            sql(&mut s, "CREATE PITR p FOR DATABASE default RANGE 1 'h'");
            sql(&mut s, "CREATE TABLE complex(v INT, w INT, INDEX idx(w))");
            sql(&mut s, "INSERT INTO complex(v) VALUES(7)");
            sql(
                &mut s,
                "CREATE VIEW protected_view AS SELECT v FROM complex",
            );
            sql(&mut s, "DROP TABLE IF EXISTS protected_view, missing_table");
            let error = s
                .execute("DROP VIEW protected_view", &[], false)
                .unwrap_err();
            assert_eq!(error.code, 1235);
            let error = s.execute("DROP TABLE complex", &[], false).unwrap_err();
            assert_eq!(error.code, 1235);
            assert_eq!(
                sql(&mut s, "SELECT v FROM complex").rows,
                vec![vec![Cell::Int(7)]]
            );
            sql(&mut s, "BEGIN");
            sql(&mut s, "CREATE TABLE new_in_tx(id INT PRIMARY KEY, v INT)");
            sql(&mut s, "INSERT INTO new_in_tx VALUES(1,5)");
            let error = s.execute("DROP TABLE new_in_tx", &[], false).unwrap_err();
            assert_eq!(error.code, 1235);
            sql(&mut s, "COMMIT");
            assert_eq!(
                sql(&mut s, "SELECT v FROM new_in_tx").rows,
                vec![vec![Cell::Int(5)]]
            );
            sql(&mut s, "CREATE TABLE t(id INT PRIMARY KEY, v INT)");
            sql(&mut s, "INSERT INTO t VALUES(1,10),(2,20)");
            cut = stamp();
            sql(&mut s, "BEGIN");
            sql(&mut s, "UPDATE t SET v=99 WHERE id=1");
            sql(&mut s, "DROP TABLE t");
            sql(&mut s, "ROLLBACK");
            assert_eq!(
                sql(&mut s, "SELECT v FROM t WHERE id=1").rows,
                vec![vec![Cell::Int(10)]]
            );
            sql(&mut s, "UPDATE t SET v=30 WHERE id=1");
            sql(&mut s, "DELETE FROM t WHERE id=2");
            sql(&mut s, "DROP PITR a");
            sql(&mut s, "DROP TABLE t");
        }
        {
            let engine = Engine::open(&root).unwrap();
            let mut s = engine.session();
            let restore =
                format!("RESTORE ACCOUNT sys DATABASE default TABLE t FROM PITR p '{cut}'");
            sql(&mut s, "CREATE TABLE t(id INT PRIMARY KEY, v INT)");
            sql(&mut s, "INSERT INTO t VALUES(8,80)");
            let err = s.execute(&restore, &[], false).unwrap_err();
            assert!(err.message.contains("different table identity"), "{err:?}");
            assert_eq!(
                sql(&mut s, "SELECT v FROM t").rows,
                vec![vec![Cell::Int(80)]]
            );
            sql(&mut s, "DROP TABLE t");
            sql(&mut s, &restore);
            assert_eq!(
                sql(&mut s, "SELECT id,v FROM t ORDER BY id").rows,
                vec![
                    vec![Cell::Int(1), Cell::Int(10)],
                    vec![Cell::Int(2), Cell::Int(20)]
                ]
            );
        }
        {
            let engine = Engine::open(&root).unwrap();
            let mut s = engine.session();
            assert_eq!(sql(&mut s, "SELECT id,v FROM t ORDER BY id").rows.len(), 2);
        }
        std::fs::remove_dir_all(root).unwrap();
    }
    #[test]
    #[ignore = "subprocess fixture for the parent fault-injection test"]
    fn dropped_lifecycle_fault_child() {
        let root = std::env::var("MORS_TEST_DROPPED_ROOT").expect("missing parent test fixture");
        let operation = std::env::var("MORS_TEST_DROPPED_OPERATION").unwrap();
        let engine = Engine::open(std::path::Path::new(&root)).unwrap();
        let mut s = engine.session();
        let result = if operation == "drop-statement" {
            sql(&mut s, "BEGIN");
            let result = s.execute("DROP TABLE t", &[], false);
            assert!(result.is_err());
            if let Err(error) = s.execute("COMMIT", &[], false) {
                assert!(error.fatal && error.message.contains("reopen"), "{error:?}");
            }
            result
        } else if operation == "drop-commit" {
            s.execute("DROP TABLE t", &[], false)
        } else {
            let cut = std::env::var("MORS_TEST_DROPPED_CUT").unwrap();
            s.execute(
                &format!("RESTORE ACCOUNT sys DATABASE default TABLE t FROM PITR p '{cut}'"),
                &[],
                false,
            )
        };
        assert!(
            result
                .unwrap_err()
                .message
                .contains("injected ownership failure")
        );
    }

    #[test]
    fn dropped_lifecycle_is_tenant_scoped() {
        let root = std::env::temp_dir().join(format!(
            "mors-pitr-dropped-tenant-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        {
            let engine = Engine::open(&root).unwrap();
            let mut sys = engine.session();
            sql(
                &mut sys,
                "CREATE ACCOUNT a ADMIN_NAME admin IDENTIFIED BY 'synthetic-a'",
            );
            let tenant = engine
                .internal_account_admin("a", "admin")
                .unwrap()
                .unwrap()
                .tenant;
            let mut account = engine.session_for_tenant(tenant).unwrap();
            sql(
                &mut account,
                "CREATE PITR p FOR DATABASE default RANGE 1 'h'",
            );
            sql(&mut account, "CREATE TABLE t(id INT PRIMARY KEY, v INT)");
            sql(&mut account, "INSERT INTO t VALUES(1,10)");
            let cut = stamp();
            sql(&mut account, "DROP TABLE t");
            sql(&mut sys, "CREATE TABLE t(id INT PRIMARY KEY, v INT)");
            sql(&mut sys, "INSERT INTO t VALUES(2,20)");
            assert!(
                sys.execute(
                    &format!("RESTORE ACCOUNT a DATABASE default TABLE t FROM PITR p '{cut}'"),
                    &[],
                    false
                )
                .is_err()
            );
            assert!(
                account
                    .execute(
                        &format!(
                            "RESTORE ACCOUNT sys DATABASE default TABLE t FROM PITR p '{cut}'"
                        ),
                        &[],
                        false
                    )
                    .is_err()
            );
            sql(
                &mut account,
                &format!("RESTORE ACCOUNT a DATABASE default TABLE t FROM PITR p '{cut}'"),
            );
            assert_eq!(
                sql(&mut account, "SELECT v FROM t").rows,
                vec![vec![Cell::Int(10)]]
            );
            assert_eq!(
                sql(&mut sys, "SELECT v FROM t").rows,
                vec![vec![Cell::Int(20)]]
            );
            sql(&mut sys, "CREATE DATABASE d");
            sql(&mut sys, "CREATE PITR dp FOR DATABASE d RANGE 1 'h'");
            sql(&mut sys, "CREATE TABLE d.t(id INT PRIMARY KEY, v INT)");
            sql(&mut sys, "INSERT INTO d.t VALUES(1,30)");
            let old_database_cut = stamp();
            sql(&mut sys, "DROP TABLE d.t");
            sql(&mut sys, "DROP PITR dp");
            sql(&mut sys, "DROP DATABASE d");
            sql(&mut sys, "CREATE DATABASE d");
            sql(&mut sys, "CREATE PITR dp FOR DATABASE d RANGE 1 'h'");
            assert!(
                sys.execute(
                    &format!(
                        "RESTORE ACCOUNT sys DATABASE d TABLE t FROM PITR dp '{old_database_cut}'"
                    ),
                    &[],
                    false
                )
                .is_err()
            );
            sql(&mut sys, "CREATE TABLE d.t(id INT PRIMARY KEY, v INT)");
            sql(&mut sys, "INSERT INTO d.t VALUES(1,40)");
            let new_database_cut = stamp();
            sql(&mut sys, "DROP TABLE d.t");
            sql(
                &mut sys,
                &format!(
                    "RESTORE ACCOUNT sys DATABASE d TABLE t FROM PITR dp '{new_database_cut}'"
                ),
            );
            assert_eq!(
                sql(&mut sys, "SELECT v FROM d.t").rows,
                vec![vec![Cell::Int(40)]]
            );
        }
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn dropped_lifecycle_preserves_snapshot_and_rejects_branch_reference() {
        let root = std::env::temp_dir().join(format!(
            "mors-pitr-dropped-refs-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        {
            let engine = Engine::open(&root).unwrap();
            let mut s = engine.session();
            sql(&mut s, "CREATE PITR p FOR DATABASE default RANGE 1 'h'");
            sql(&mut s, "CREATE TABLE t(id INT PRIMARY KEY, v INT)");
            sql(&mut s, "INSERT INTO t VALUES(1,10)");
            sql(&mut s, "CREATE SNAPSHOT saved FOR TABLE default t");
            let cut = stamp();
            sql(&mut s, "DROP TABLE t");
            sql(
                &mut s,
                &format!("RESTORE ACCOUNT sys DATABASE default TABLE t FROM PITR p '{cut}'"),
            );
            assert_eq!(
                sql(&mut s, "SELECT v FROM t{snapshot=saved}").rows,
                vec![vec![Cell::Int(10)]]
            );
            sql(&mut s, "DATA BRANCH CREATE TABLE child FROM t");
            let error = s.execute("DROP TABLE t", &[], false).unwrap_err();
            assert!(
                error.message.contains("referenced by a data branch"),
                "{error:?}"
            );
            assert_eq!(
                sql(&mut s, "SELECT v FROM t").rows,
                vec![vec![Cell::Int(10)]]
            );
            assert_eq!(
                sql(&mut s, "SELECT v FROM child").rows,
                vec![vec![Cell::Int(10)]]
            );
        }
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn dropped_lifecycle_faults_and_kills_are_atomic() {
        use std::{
            process::{Command, Stdio},
            time::{Duration, Instant},
        };
        for (operation, stage) in [
            ("drop-statement", "pitr_drop_lifecycle"),
            ("drop-commit", "pitr_lifecycle_staged"),
            ("drop-commit", "pitr_catalog_staged"),
            ("restore", "pitr_restore_dropped_catalog"),
            ("restore", "pitr_restore_dropped_row"),
        ] {
            for mode in ["fail", "crash"] {
                let root = std::env::temp_dir().join(format!(
                    "mors-pitr-life-{stage}-{mode}-{}-{}",
                    std::process::id(),
                    SystemTime::now()
                        .duration_since(UNIX_EPOCH)
                        .unwrap()
                        .as_nanos()
                ));
                let cut;
                {
                    let engine = Engine::open(&root).unwrap();
                    let mut s = engine.session();
                    sql(&mut s, "CREATE PITR p FOR DATABASE default RANGE 1 'h'");
                    sql(&mut s, "CREATE TABLE t(id INT PRIMARY KEY, v INT)");
                    sql(&mut s, "INSERT INTO t VALUES(1,10),(2,20)");
                    cut = stamp();
                    if operation == "restore" {
                        sql(&mut s, "DROP TABLE t");
                    }
                }
                let log = root.join("child.log");
                let mut child = Command::new(std::env::current_exe().unwrap())
                    .args([
                        "--ignored",
                        "--exact",
                        "engine::pitr_sql::tests::dropped_lifecycle_fault_child",
                        "--nocapture",
                    ])
                    .env("MORS_TEST_DROPPED_ROOT", &root)
                    .env("MORS_TEST_DROPPED_OPERATION", operation)
                    .env("MORS_TEST_DROPPED_CUT", &cut)
                    .env(
                        if mode == "fail" {
                            "MORS_TEST_OWNERSHIP_FAIL"
                        } else {
                            "MORS_TEST_OWNERSHIP_CRASH"
                        },
                        stage,
                    )
                    .stdout(Stdio::from(std::fs::File::create(&log).unwrap()))
                    .spawn()
                    .unwrap();
                let deadline = Instant::now() + Duration::from_secs(20);
                loop {
                    if mode == "crash"
                        && std::fs::read_to_string(&log)
                            .unwrap()
                            .contains(&format!("ownership-checkpoint:{stage}"))
                    {
                        child.kill().unwrap();
                        child.wait().unwrap();
                        break;
                    }
                    if let Some(status) = child.try_wait().unwrap() {
                        assert!(
                            mode == "fail" && status.success(),
                            "{operation} {stage} {mode}: {status}"
                        );
                        break;
                    }
                    if Instant::now() > deadline {
                        let _ = child.kill();
                        let _ = child.wait();
                        panic!("fault child timed out: {stage}");
                    }
                    std::thread::sleep(Duration::from_millis(10));
                }
                println!(
                    "{operation} {stage} {mode}: {}",
                    std::fs::read_to_string(&log).unwrap()
                );
                {
                    let engine = Engine::open(&root).unwrap();
                    let mut s = engine.session();
                    if operation == "restore" {
                        assert!(s.execute("SELECT * FROM t", &[], false).is_err());
                        sql(
                            &mut s,
                            &format!(
                                "RESTORE ACCOUNT sys DATABASE default TABLE t FROM PITR p '{cut}'"
                            ),
                        );
                    } else {
                        sql(
                            &mut s,
                            &format!("RESTORE ACCOUNT sys DATABASE default FROM PITR p '{cut}'"),
                        );
                    }
                    assert_eq!(
                        sql(&mut s, "SELECT id,v FROM t ORDER BY id").rows,
                        vec![
                            vec![Cell::Int(1), Cell::Int(10)],
                            vec![Cell::Int(2), Cell::Int(20)]
                        ]
                    );
                }
                std::fs::remove_dir_all(root).unwrap();
            }
        }
    }
    #[test]
    fn inherited_rules_capture_future_tables_and_survive_overlapping_drop() {
        let root = std::env::temp_dir().join(format!(
            "mors-pitr-hierarchy-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let cut;
        {
            let engine = Engine::open(&root).unwrap();
            let mut s = engine.session();
            sql(&mut s, "CREATE TABLE existing(id INT PRIMARY KEY, v INT)");
            sql(&mut s, "INSERT INTO existing VALUES(1,10)");
            sql(&mut s, "CREATE PITR a RANGE 1 'h'");
            sql(&mut s, "CREATE PITR d FOR DATABASE default RANGE 1 'h'");
            sql(&mut s, "CREATE TABLE future(id INT PRIMARY KEY, v INT)");
            sql(&mut s, "INSERT INTO future VALUES(1,10)");
            sql(&mut s, "CREATE PITR t FOR TABLE default future RANGE 1 'h'");
            cut = stamp();
            sql(&mut s, "BEGIN");
            sql(&mut s, "UPDATE future SET v=77 WHERE id=1");
            sql(&mut s, "ROLLBACK");
            sql(&mut s, "UPDATE future SET v=20 WHERE id=1");
            sql(&mut s, "UPDATE existing SET v=20 WHERE id=1");
            sql(
                &mut s,
                &format!("RESTORE ACCOUNT sys DATABASE default TABLE future FROM PITR d '{cut}'"),
            );
            assert_eq!(
                sql(&mut s, "SELECT v FROM future").rows,
                vec![vec![Cell::Int(10)]]
            );
            sql(&mut s, "UPDATE future SET v=20 WHERE id=1");
            sql(&mut s, "DROP PITR d");
            assert!(s.execute("DROP TABLE future", &[], false).is_err());
            sql(
                &mut s,
                &format!("RESTORE ACCOUNT sys DATABASE default TABLE future FROM PITR a '{cut}'"),
            );
            assert_eq!(
                sql(&mut s, "SELECT v FROM future").rows,
                vec![vec![Cell::Int(10)]]
            );
            sql(&mut s, "UPDATE future SET v=30 WHERE id=1");
            sql(&mut s, "DROP PITR a");
            assert!(s.execute("DROP TABLE future", &[], false).is_err());
        }
        {
            let engine = Engine::open(&root).unwrap();
            let mut s = engine.session();
            sql(
                &mut s,
                &format!("RESTORE ACCOUNT sys DATABASE default TABLE future FROM PITR t '{cut}'"),
            );
            assert_eq!(
                sql(&mut s, "SELECT v FROM future").rows,
                vec![vec![Cell::Int(10)]]
            );
            sql(&mut s, "DROP PITR t");
            sql(&mut s, "DROP TABLE future");
            sql(&mut s, "DROP TABLE existing");
        }
        std::fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn database_policy_scope_existing_tables_and_tenants_are_isolated() {
        let root = std::env::temp_dir().join(format!(
            "mors-pitr-scopes-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        {
            let engine = Engine::open(&root).unwrap();
            let mut sys = engine.session();
            sql(
                &mut sys,
                "CREATE ACCOUNT a ADMIN_NAME admin IDENTIFIED BY 'synthetic-a'",
            );
            let tenant = engine
                .internal_account_admin("a", "admin")
                .unwrap()
                .unwrap()
                .tenant;
            let mut account = engine.session_for_tenant(tenant).unwrap();
            sql(&mut sys, "CREATE DATABASE d");
            sql(
                &mut sys,
                "CREATE TABLE d.existing(id INT PRIMARY KEY,v INT)",
            );
            sql(&mut sys, "INSERT INTO d.existing VALUES(1,10)");
            let before_policy = stamp();
            sql(&mut sys, "CREATE PITR dbp FOR DATABASE d RANGE 1 'h'");
            assert!(sys.execute(&format!("RESTORE ACCOUNT sys DATABASE d TABLE existing FROM PITR dbp '{before_policy}'"), &[], false).is_err());
            sql(&mut account, "CREATE TABLE t(id INT PRIMARY KEY)");
            sql(&mut account, "DROP TABLE t");
            assert!(sys.execute("DROP DATABASE d", &[], false).is_err());
            let cut = stamp();
            sql(&mut sys, "UPDATE d.existing SET v=30 WHERE id=1");
            sql(
                &mut sys,
                &format!("RESTORE ACCOUNT sys DATABASE d TABLE existing FROM PITR dbp '{cut}'"),
            );
            assert_eq!(
                sql(&mut sys, "SELECT v FROM d.existing").rows,
                vec![vec![Cell::Int(10)]]
            );
            sql(
                &mut sys,
                "CREATE TABLE d.unsupported(id INT, v INT, INDEX idx(v))",
            );
            let unsupported_cut = stamp();
            let error = sys.execute(&format!("RESTORE ACCOUNT sys DATABASE d TABLE unsupported FROM PITR dbp '{unsupported_cut}'"), &[], false).unwrap_err();
            assert!(
                error.message.contains("unsupported history table shape"),
                "{error:?}"
            );
            sql(&mut sys, "DROP PITR dbp");
            sql(&mut sys, "DROP DATABASE d");
            sql(&mut sys, "CREATE DATABASE guarded");
            sql(
                &mut sys,
                "CREATE TABLE guarded.t(id INT PRIMARY KEY, v INT)",
            );
            sql(&mut sys, "INSERT INTO guarded.t VALUES(1,10)");
            sql(&mut sys, "CREATE PITR tp FOR TABLE guarded t RANGE 1 'h'");
            sql(&mut sys, "BEGIN");
            let error = sys
                .execute("DROP DATABASE guarded", &[], false)
                .unwrap_err();
            assert_eq!(error.code, 1235);
            sql(&mut sys, "COMMIT");
            assert_eq!(
                sql(&mut sys, "SELECT v FROM guarded.t").rows,
                vec![vec![Cell::Int(10)]]
            );
        }
        std::fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn system_policy_for_another_account_protects_only_target() {
        let root = std::env::temp_dir().join(format!(
            "mors-pitr-cross-target-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        {
            let engine = Engine::open(&root).unwrap();
            let mut sys = engine.session();
            sql(
                &mut sys,
                "CREATE ACCOUNT a ADMIN_NAME admin IDENTIFIED BY 'synthetic-a'",
            );
            let tenant = engine
                .internal_account_admin("a", "admin")
                .unwrap()
                .unwrap()
                .tenant;
            let mut account = engine.session_for_tenant(tenant).unwrap();
            sql(&mut sys, "CREATE PITR pa FOR ACCOUNT a RANGE 1 'h'");
            sql(&mut account, "CREATE TABLE t(id INT PRIMARY KEY)");
            sql(&mut sys, "CREATE TABLE t(id INT PRIMARY KEY)");
            sql(&mut sys, "DROP TABLE t");
            assert!(account.execute("DROP TABLE t", &[], false).is_err());
            assert!(sys.execute("DROP ACCOUNT a", &[], false).is_err());
            assert!(
                account
                    .execute("CREATE PITR bad FOR ACCOUNT a RANGE 1 'h'", &[], false)
                    .is_err()
            );
            sql(&mut sys, "DROP PITR pa");
            sql(&mut account, "DROP TABLE t");
            sql(&mut sys, "DROP ACCOUNT a");
        }
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn duplicate_policy_errors_match_mo_target_and_name() {
        let root = std::env::temp_dir().join(format!(
            "mors-pitr-duplicates-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        {
            let engine = Engine::open(&root).unwrap();
            let mut s = engine.session();
            sql(&mut s, "CREATE DATABASE d");
            sql(&mut s, "CREATE TABLE d.t(id INT PRIMARY KEY)");
            sql(&mut s, "CREATE PITR a FOR ACCOUNT RANGE 1 'h'");
            sql(&mut s, "CREATE PITR b FOR DATABASE d RANGE 1 'h'");
            sql(&mut s, "CREATE PITR c FOR TABLE d t RANGE 1 'h'");
            for (statement, expected) in [
                (
                    "CREATE PITR other FOR ACCOUNT RANGE 1 'd'",
                    "internal error: account `sys` already has a pitr",
                ),
                (
                    "CREATE PITR other FOR DATABASE d RANGE 1 'd'",
                    "internal error: database `d` already has a pitr",
                ),
                (
                    "CREATE PITR other FOR TABLE d t RANGE 1 'd'",
                    "internal error: database `d` table `t` already has a pitr",
                ),
                (
                    "CREATE PITR a FOR DATABASE missing RANGE 1 'h'",
                    "internal error: pitr a already exists",
                ),
            ] {
                let error = s.execute(statement, &[], false).unwrap_err();
                assert_eq!((error.code, error.message.as_str()), (1105, expected));
            }
            sql(
                &mut s,
                "CREATE PITR IF NOT EXISTS a FOR DATABASE missing RANGE 1 'h'",
            );
        }
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn directory_and_show_follow_durable_policy_lifecycle_and_tenant() {
        let root = std::env::temp_dir().join(format!(
            "mors-pitr-directory-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let tenant;
        {
            let engine = Engine::open(&root).unwrap();
            let mut sys = engine.session();
            sql(
                &mut sys,
                "CREATE ACCOUNT a ADMIN_NAME admin IDENTIFIED BY 'synthetic-a'",
            );
            tenant = engine
                .internal_account_admin("a", "admin")
                .unwrap()
                .unwrap()
                .tenant;
            let mut account = engine.session_for_tenant(tenant).unwrap();
            sql(&mut sys, "CREATE TABLE t(id INT PRIMARY KEY)");
            sql(&mut account, "CREATE TABLE t(id INT PRIMARY KEY)");
            sql(
                &mut sys,
                "CREATE PITR sys_p FOR TABLE default t RANGE 1 'h'",
            );
            sql(
                &mut account,
                "CREATE PITR account_p FOR TABLE default t RANGE 1 'd'",
            );
            assert_eq!(
                sql(&mut sys, "SHOW PITR").rows[0][0],
                Cell::Text("sys_p".into())
            );
            assert_eq!(
                sql(&mut account, "SHOW PITR").rows[0][0],
                Cell::Text("account_p".into())
            );
            assert!(
                account
                    .execute("SELECT pitr_name FROM mo_catalog.mo_pitr", &[], false)
                    .is_err()
            );
            let directory = sql(
                &mut sys,
                "SELECT pitr_name, pitr_unit FROM mo_catalog.mo_pitr ORDER BY pitr_name",
            );
            assert_eq!(
                directory.rows,
                vec![
                    vec![Cell::Text("account_p".into()), Cell::Text("d".into())],
                    vec![Cell::Text("sys_p".into()), Cell::Text("h".into())]
                ]
            );
            assert_eq!(
                sql(&mut sys, "SHOW PITR WHERE PITR_NAME = 'sys_p'")
                    .rows
                    .len(),
                1
            );
            assert!(
                sql(&mut sys, "SHOW PITR WHERE PITR_NAME = 'account_p'")
                    .rows
                    .is_empty()
            );
            assert!(
                sql(&mut sys, "SHOW PITR WHERE PITR_NAME = 'it''s not a policy'")
                    .rows
                    .is_empty()
            );
            assert_eq!(sql(&mut account, "SHOW PITR WHERE CAST_RANGE_VALUE_UNIT(PITR_LENGTH, PITR_UNIT) > CAST_RANGE_VALUE_UNIT(1, 'h')").rows.len(), 1);
            assert!(
                sys.execute(
                    "SHOW PITR WHERE CAST_RANGE_VALUE_UNIT(1, 'bad') > 0",
                    &[],
                    false
                )
                .is_err()
            );
            sql(&mut sys, "ALTER PITR sys_p RANGE 2 'mo'");
        }
        {
            let engine = Engine::open(&root).unwrap();
            let mut sys = engine.session();
            let mut account = engine.session_for_tenant(tenant).unwrap();
            let directory = sql(
                &mut sys,
                "SELECT pitr_name, pitr_length, pitr_unit FROM mo_catalog.mo_pitr WHERE pitr_name = 'sys_p'",
            );
            assert_eq!(
                directory.rows,
                vec![vec![
                    Cell::Text("sys_p".into()),
                    Cell::Int(2),
                    Cell::Text("mo".into())
                ]]
            );
            sql(&mut sys, "DROP PITR sys_p");
            assert!(sql(&mut sys, "SHOW PITR").rows.is_empty());
            assert_eq!(sql(&mut account, "SHOW PITR").rows.len(), 1);
        }
        std::fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn policy_names_are_tenant_scoped_and_require_admin() {
        let root = std::env::temp_dir().join(format!(
            "mors-pitr-tenant-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        {
            let engine = Engine::open(&root).unwrap();
            let mut sys = engine.session();
            sql(
                &mut sys,
                "CREATE ACCOUNT a ADMIN_NAME admin IDENTIFIED BY 'synthetic-a'",
            );
            sql(
                &mut sys,
                "CREATE ACCOUNT b ADMIN_NAME admin IDENTIFIED BY 'synthetic-b'",
            );
            let a = engine
                .internal_account_admin("a", "admin")
                .unwrap()
                .unwrap()
                .tenant;
            let b = engine
                .internal_account_admin("b", "admin")
                .unwrap()
                .unwrap()
                .tenant;
            let mut one = engine.session_for_tenant(a).unwrap();
            let mut two = engine.session_for_tenant(b).unwrap();
            for s in [&mut one, &mut two] {
                sql(s, "CREATE TABLE t(id INT PRIMARY KEY)");
                sql(s, "CREATE PITR p FOR TABLE default t RANGE 1 'h'");
            }
            sql(&mut one, "CREATE USER u IDENTIFIED BY 'synthetic-user'");
            let identity = engine
                .internal_account_user("a", "u", None)
                .unwrap()
                .unwrap()
                .session;
            let mut user = engine.session_for_user(identity).unwrap();
            for statement in ["DROP PITR IF EXISTS p", "ALTER PITR p RANGE 2 'h'"] {
                assert!(user.execute(statement, &[], false).is_err());
            }
            sql(&mut one, "DROP PITR p");
            sql(&mut one, "DROP TABLE t");
            assert!(two.execute("DROP TABLE t", &[], false).is_err());
            sql(&mut two, "ALTER PITR p RANGE 2 'h'");
            sql(&mut two, "DROP PITR p");
        }
        std::fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn policy_lifecycle_survives_reopen_and_recreate_uses_new_baseline() {
        let root = std::env::temp_dir().join(format!(
            "mors-pitr-policy-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let old_cut;
        {
            let engine = Engine::open(&root).unwrap();
            let mut s = engine.session();
            sql(&mut s, "DROP PITR IF EXISTS p");
            sql(&mut s, "ALTER PITR IF EXISTS p RANGE 1 'd'");
            assert!(s.execute("DROP PITR p", &[], false).is_err());
            for target in ["DATABASE absent", "DATABASE absent TABLE absent"] {
                let error = s
                    .execute(
                        &format!(
                            "RESTORE ACCOUNT sys {target} FROM PITR missing '2026-05-24 12:00:00'"
                        ),
                        &[],
                        false,
                    )
                    .unwrap_err();
                assert_eq!(error.message, "internal error: pitr missing does not exist");
            }
            sql(&mut s, "CREATE TABLE t(id INT PRIMARY KEY, v INT)");
            sql(&mut s, "INSERT INTO t VALUES(1,10)");
            sql(
                &mut s,
                "CREATE PITR p FOR DATABASE default TABLE t RANGE 1 'd'",
            );
            assert!(
                s.execute(
                    "RESTORE ACCOUNT sys DATABASE default FROM PITR p '2026-05-24 12:00:00'",
                    &[],
                    false
                )
                .unwrap_err()
                .message
                .contains("policy target or range mismatch")
            );
            sql(
                &mut s,
                "CREATE PITR IF NOT EXISTS p FOR TABLE default absent RANGE 1 'h'",
            );
            assert!(
                s.execute(
                    "CREATE PITR sys_mo_catalog_pitr FOR TABLE default t RANGE 1 'h'",
                    &[],
                    false
                )
                .is_err()
            );
            old_cut = stamp();
            sql(&mut s, "UPDATE t SET v=20 WHERE id=1");
            sql(&mut s, "ALTER PITR p RANGE 2 'mo'");
        }
        {
            let engine = Engine::open(&root).unwrap();
            let mut s = engine.session();
            sql(
                &mut s,
                &format!("RESTORE ACCOUNT sys DATABASE default TABLE t FROM PITR p '{old_cut}'"),
            );
            assert_eq!(
                sql(&mut s, "SELECT v FROM t").rows,
                vec![vec![Cell::Int(10)]]
            );
            sql(&mut s, "DROP PITR p");
            sql(&mut s, "UPDATE t SET v=30 WHERE id=1");
            sql(&mut s, "CREATE PITR p FOR TABLE default t RANGE 1 'y'");
            assert!(
                s.execute(
                    &format!(
                        "RESTORE ACCOUNT sys DATABASE default TABLE t FROM PITR p '{old_cut}'"
                    ),
                    &[],
                    false
                )
                .is_err()
            );
            sql(&mut s, "DROP PITR p");
            sql(&mut s, "DROP TABLE t");
        }
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    #[ignore = "subprocess fixture for the parent fault-injection test"]
    fn drop_fault_child() {
        let root = std::env::var("MORS_TEST_PITR_DROP_ROOT").expect("missing parent test fixture");
        let engine = Engine::open(std::path::Path::new(&root)).unwrap();
        let mut s = engine.session();
        assert!(s.execute("DROP PITR p", &[], false).is_err());
    }

    #[test]
    #[ignore = "subprocess fixture for the parent fault-injection test"]
    fn directory_fault_child() {
        let root =
            std::env::var("MORS_TEST_PITR_DIRECTORY_ROOT").expect("missing parent test fixture");
        let statement = std::env::var("MORS_TEST_PITR_DIRECTORY_SQL").unwrap();
        let engine = Engine::open(std::path::Path::new(&root)).unwrap();
        let mut session = engine.session();
        assert!(session.execute(&statement, &[], false).is_err());
    }

    #[test]
    fn directory_publish_failure_and_kill_are_atomic() {
        use std::{
            process::{Command, Stdio},
            time::{Duration, Instant},
        };
        for operation in [
            "create",
            "create_account",
            "create_database",
            "future",
            "alter",
        ] {
            for mode in ["fail", "crash"] {
                let root = std::env::temp_dir().join(format!(
                    "mors-pitr-directory-{operation}-{mode}-{}-{}",
                    std::process::id(),
                    SystemTime::now()
                        .duration_since(UNIX_EPOCH)
                        .unwrap()
                        .as_nanos()
                ));
                {
                    let engine = Engine::open(&root).unwrap();
                    let mut session = engine.session();
                    sql(&mut session, "CREATE TABLE t(id INT PRIMARY KEY)");
                    sql(&mut session, "CREATE TABLE u(id INT PRIMARY KEY)");
                    if operation == "alter" {
                        sql(
                            &mut session,
                            "CREATE PITR p FOR TABLE default t RANGE 1 'h'",
                        );
                    }
                    if operation == "future" {
                        sql(&mut session, "CREATE PITR p FOR ACCOUNT RANGE 1 'h'");
                    }
                }
                let statement = match operation {
                    "create" => "CREATE PITR p FOR TABLE default t RANGE 1 'h'",
                    "create_account" => "CREATE PITR p FOR ACCOUNT RANGE 1 'h'",
                    "create_database" => "CREATE PITR p FOR DATABASE default RANGE 1 'h'",
                    "future" => "CREATE TABLE future(id INT PRIMARY KEY)",
                    _ => "ALTER PITR p RANGE 2 'd'",
                };
                let checkpoint = if operation == "future" {
                    "pitr_registration_staged"
                } else {
                    "pitr_directory_staged"
                };
                let log = root.join("directory-child.log");
                let mut child = Command::new(std::env::current_exe().unwrap())
                    .args([
                        "--ignored",
                        "--exact",
                        "engine::pitr_sql::tests::directory_fault_child",
                        "--nocapture",
                    ])
                    .env("MORS_TEST_PITR_DIRECTORY_ROOT", &root)
                    .env("MORS_TEST_PITR_DIRECTORY_SQL", statement)
                    .env(
                        if mode == "fail" {
                            "MORS_TEST_OWNERSHIP_FAIL"
                        } else {
                            "MORS_TEST_OWNERSHIP_CRASH"
                        },
                        checkpoint,
                    )
                    .stdout(Stdio::from(std::fs::File::create(&log).unwrap()))
                    .spawn()
                    .unwrap();
                let deadline = Instant::now() + Duration::from_secs(20);
                loop {
                    if mode == "crash"
                        && std::fs::read_to_string(&log)
                            .unwrap()
                            .contains(&format!("ownership-checkpoint:{checkpoint}"))
                    {
                        child.kill().unwrap();
                        child.wait().unwrap();
                        break;
                    }
                    if let Some(status) = child.try_wait().unwrap() {
                        assert!(mode == "fail" && status.success());
                        break;
                    }
                    assert!(Instant::now() < deadline, "directory child timed out");
                    std::thread::sleep(Duration::from_millis(10));
                }
                {
                    let engine = Engine::open(&root).unwrap();
                    let mut session = engine.session();
                    let rows = sql(
                        &mut session,
                        "SELECT pitr_name, pitr_length, pitr_unit FROM mo_catalog.mo_pitr",
                    )
                    .rows;
                    if operation == "future" {
                        assert_eq!(rows.len(), 1);
                        assert!(session.execute("SELECT * FROM future", &[], false).is_err());
                        sql(&mut session, "CREATE TABLE future(id INT PRIMARY KEY)");
                        assert!(session.execute("DROP TABLE future", &[], false).is_err());
                        sql(&mut session, "DROP PITR p");
                        sql(&mut session, "DROP TABLE future");
                    } else if operation != "alter" {
                        assert!(rows.is_empty());
                        sql(&mut session, "DROP TABLE t");
                        sql(&mut session, "DROP TABLE u");
                    } else {
                        assert_eq!(
                            rows,
                            vec![vec![
                                Cell::Text("p".into()),
                                Cell::Int(1),
                                Cell::Text("h".into())
                            ]]
                        );
                        assert!(session.execute("DROP TABLE t", &[], false).is_err());
                        sql(&mut session, "DROP PITR p");
                    }
                }
                std::fs::remove_dir_all(root).unwrap();
            }
        }
    }

    #[test]
    fn drop_failure_and_kill_keep_policy_and_registration() {
        use std::{
            process::{Command, Stdio},
            time::{Duration, Instant},
        };
        for mode in ["fail", "crash"] {
            let root = std::env::temp_dir().join(format!(
                "mors-pitr-drop-{mode}-{}-{}",
                std::process::id(),
                SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
            ));
            {
                let engine = Engine::open(&root).unwrap();
                let mut s = engine.session();
                sql(&mut s, "CREATE TABLE t(id INT PRIMARY KEY)");
                sql(&mut s, "CREATE PITR p FOR TABLE default t RANGE 1 'h'");
            }
            let log = root.join("drop-child.log");
            let mut child = Command::new(std::env::current_exe().unwrap())
                .args([
                    "--ignored",
                    "--exact",
                    "engine::pitr_sql::tests::drop_fault_child",
                    "--nocapture",
                ])
                .env("MORS_TEST_PITR_DROP_ROOT", &root)
                .env(
                    if mode == "fail" {
                        "MORS_TEST_OWNERSHIP_FAIL"
                    } else {
                        "MORS_TEST_OWNERSHIP_CRASH"
                    },
                    "pitr_drop_rule",
                )
                .stdout(Stdio::from(std::fs::File::create(&log).unwrap()))
                .spawn()
                .unwrap();
            let deadline = Instant::now() + Duration::from_secs(20);
            loop {
                if mode == "crash"
                    && std::fs::read_to_string(&log)
                        .unwrap()
                        .contains("ownership-checkpoint:pitr_drop_rule")
                {
                    child.kill().unwrap();
                    child.wait().unwrap();
                    break;
                }
                if let Some(status) = child.try_wait().unwrap() {
                    assert!(mode == "fail" && status.success());
                    break;
                }
                assert!(Instant::now() < deadline, "drop child timed out");
                std::thread::sleep(Duration::from_millis(10));
            }
            {
                let engine = Engine::open(&root).unwrap();
                let mut s = engine.session();
                assert!(s.execute("DROP TABLE t", &[], false).is_err());
                sql(&mut s, "ALTER PITR p RANGE 1 'h'");
                sql(&mut s, "DROP PITR p");
                sql(&mut s, "DROP TABLE t");
            }
            std::fs::remove_dir_all(root).unwrap();
        }
    }
    #[test]
    fn sql_restore_reconstructs_deleted_inserted_and_updated_rows_after_reopen() {
        let root = std::env::temp_dir().join(format!(
            "mors-pitr-sql-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let cut1;
        let cut2;
        {
            let engine = Engine::open(&root).unwrap();
            let mut s = engine.session();
            sql(&mut s, "CREATE TABLE t(id INT PRIMARY KEY, v INT)");
            sql(&mut s, "INSERT INTO t VALUES(1,10),(2,20)");
            sql(&mut s, "CREATE PITR p FOR TABLE default t RANGE 1 'h'");
            cut1 = stamp();
            sql(&mut s, "DELETE FROM t WHERE id=1");
            sql(&mut s, "UPDATE t SET v=30 WHERE id=2");
            sql(&mut s, "INSERT INTO t VALUES(3,40)");
            cut2 = stamp();
            sql(&mut s, "DELETE FROM t WHERE id=2");
            sql(&mut s, "INSERT INTO t VALUES(4,50)");
        }
        {
            let engine = Engine::open(&root).unwrap();
            let mut s = engine.session();
            sql(
                &mut s,
                &format!("RESTORE ACCOUNT sys DATABASE default TABLE t FROM PITR p '{cut1}'"),
            );
            assert_eq!(
                sql(&mut s, "SELECT id,v FROM t ORDER BY id").rows,
                vec![
                    vec![Cell::Int(1), Cell::Int(10)],
                    vec![Cell::Int(2), Cell::Int(20)]
                ]
            );
            sql(
                &mut s,
                &format!("RESTORE ACCOUNT sys DATABASE default TABLE t FROM PITR p '{cut2}'"),
            );
            assert_eq!(
                sql(&mut s, "SELECT id,v FROM t ORDER BY id").rows,
                vec![
                    vec![Cell::Int(2), Cell::Int(30)],
                    vec![Cell::Int(3), Cell::Int(40)]
                ]
            );
            assert!(s.execute("RESTORE ACCOUNT sys DATABASE default TABLE t FROM PITR p '2100-01-01 00:00:00'", &[], false).is_err());
            assert_eq!(sql(&mut s, "SELECT id,v FROM t ORDER BY id").rows.len(), 2);
            let rejected = s.execute("DROP TABLE t", &[], false).unwrap_err();
            assert_eq!(rejected.code, 1235);
            sql(&mut s, "UPDATE t SET v=31 WHERE id=2");
        }
        {
            let engine = Engine::open(&root).unwrap();
            let mut s = engine.session();
            assert_eq!(sql(&mut s, "SELECT id,v FROM t ORDER BY id").rows.len(), 2);
        }
        std::fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn table_history_and_segmented_load_coexist_in_both_upgrade_orders() {
        for history_first in [false, true] {
            let dir = std::env::temp_dir().join(format!(
                "mors-pitr-load-{}-{}",
                std::process::id(),
                SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
            ));
            std::fs::create_dir_all(&dir).unwrap();
            let root = dir.join("db");
            let input = dir.join("rows.tsv");
            std::fs::write(&input, "1\t10\n2\t20\n").unwrap();
            let cut;
            {
                let engine = Engine::open(&root).unwrap();
                let mut s = engine.session();
                sql(&mut s, "CREATE TABLE imported(id INT PRIMARY KEY, v INT)");
                sql(&mut s, "CREATE TABLE protected(id INT PRIMARY KEY, v INT)");
                let add_policy = "CREATE PITR p FOR TABLE default protected RANGE 1 'h'";
                if history_first {
                    sql(&mut s, add_policy);
                }
                sql(
                    &mut s,
                    &format!("LOAD DATA INFILE '{}' INTO TABLE imported", input.display()),
                );
                if !history_first {
                    sql(&mut s, add_policy);
                }
                // Column LOAD does not publish a row-store generation, so a table
                // PITR is allowed on the loaded table.
                sql(
                    &mut s,
                    "CREATE PITR invalid FOR TABLE default imported RANGE 1 'h'",
                );
                cut = stamp();
                sql(
                    &mut s,
                    &format!(
                        "LOAD DATA INFILE '{}' INTO TABLE protected",
                        input.display()
                    ),
                );
                sql(&mut s, "UPDATE imported SET v=11 WHERE id=1");
            }
            {
                let engine = Engine::open(&root).unwrap();
                let mut s = engine.session();
                sql(
                    &mut s,
                    &format!(
                        "RESTORE ACCOUNT sys DATABASE default TABLE protected FROM PITR p '{cut}'"
                    ),
                );
                assert!(sql(&mut s, "SELECT id FROM protected").rows.is_empty());
                assert_eq!(
                    sql(&mut s, "SELECT v FROM imported ORDER BY id").rows,
                    vec![vec![Cell::Int(11)], vec![Cell::Int(20)]]
                );
            }
            std::fs::remove_dir_all(dir).unwrap();
        }
    }
    #[test]
    fn rejects_unsupported_shapes_ranges_and_transactions() {
        let root = std::env::temp_dir().join(format!(
            "mors-pitr-invalid-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        {
            let engine = Engine::open(&root).unwrap();
            let mut s = engine.session();
            sql(
                &mut s,
                "CREATE TABLE t(id INT PRIMARY KEY, v INT, KEY ix(v))",
            );
            assert!(
                s.execute("CREATE PITR p FOR TABLE default t RANGE 1 'h'", &[], false)
                    .is_err()
            );
            sql(&mut s, "CREATE TABLE parent(id INT PRIMARY KEY)");
            sql(
                &mut s,
                "CREATE TABLE child(id INT PRIMARY KEY, parent_id INT, FOREIGN KEY (parent_id) REFERENCES parent(id))",
            );
            assert!(
                s.execute(
                    "CREATE PITR p FOR TABLE default parent RANGE 1 'h'",
                    &[],
                    false
                )
                .is_err()
            );
            assert!(
                s.execute(
                    "CREATE PITR p FOR TABLE default parent RANGE 0 'h'",
                    &[],
                    false
                )
                .is_err()
            );
            assert!(
                s.execute(
                    "CREATE PITR p FOR TABLE default parent RANGE 101 'h'",
                    &[],
                    false
                )
                .is_err()
            );
            sql(&mut s, "BEGIN");
            assert!(
                s.execute(
                    "CREATE PITR p FOR TABLE default parent RANGE 1 'h'",
                    &[],
                    false
                )
                .is_err()
            );
            sql(&mut s, "ROLLBACK");
            sql(&mut s, "CREATE TABLE target(id INT PRIMARY KEY)");
            sql(&mut s, "INSERT INTO target VALUES(1)");
            sql(
                &mut s,
                "CREATE PITR target_p FOR TABLE default target RANGE 1 'h'",
            );
            let cut = stamp();
            sql(
                &mut s,
                "CREATE TABLE dependent(id INT PRIMARY KEY, target_id INT, FOREIGN KEY (target_id) REFERENCES target(id))",
            );
            sql(&mut s, "INSERT INTO dependent VALUES(1,1)");
            assert!(s.execute(&format!("RESTORE ACCOUNT sys DATABASE default TABLE target FROM PITR target_p '{cut}'"), &[], false).unwrap_err().message.contains("inbound foreign key"));
            assert_eq!(
                sql(&mut s, "SELECT id FROM target").rows,
                vec![vec![Cell::Int(1)]]
            );
        }
        std::fs::remove_dir_all(root).unwrap();
    }
    #[test]
    #[ignore = "subprocess fixture for the parent fault-injection test"]
    fn restore_fault_child() {
        let root = std::env::var("MORS_TEST_RESTORE_ROOT").expect("missing parent test fixture");
        let cut = std::env::var("MORS_TEST_RESTORE_CUT").unwrap();
        let engine = Engine::open(std::path::Path::new(&root)).unwrap();
        let mut s = engine.session();
        let result = s.execute(
            &format!("RESTORE ACCOUNT sys DATABASE default TABLE t FROM PITR p '{cut}'"),
            &[],
            false,
        );
        let error = result.unwrap_err();
        assert!(error.message.contains("injected ownership failure"));
        println!("restore injected failure: {}", error.message);
    }
    #[test]
    fn restore_failure_and_kill_leave_old_rows_intact() {
        use std::{
            process::{Command, Stdio},
            time::{Duration, Instant},
        };
        for mode in ["fail", "crash"] {
            let root = std::env::temp_dir().join(format!(
                "mors-pitr-restore-{mode}-{}-{}",
                std::process::id(),
                SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
            ));
            let cut;
            {
                let engine = Engine::open(&root).unwrap();
                let mut s = engine.session();
                sql(&mut s, "CREATE TABLE t(id INT PRIMARY KEY, v INT)");
                sql(&mut s, "INSERT INTO t VALUES(1,10),(2,20)");
                sql(&mut s, "CREATE PITR p FOR TABLE default t RANGE 1 'h'");
                cut = stamp();
                sql(&mut s, "DELETE FROM t");
                sql(&mut s, "INSERT INTO t VALUES(3,30),(4,40)");
            }
            let log = root.join("restore-child.log");
            let mut child = Command::new(std::env::current_exe().unwrap())
                .args([
                    "--ignored",
                    "--exact",
                    "engine::pitr_sql::tests::restore_fault_child",
                    "--nocapture",
                ])
                .env("MORS_TEST_RESTORE_ROOT", &root)
                .env("MORS_TEST_RESTORE_CUT", &cut)
                .env(
                    if mode == "fail" {
                        "MORS_TEST_OWNERSHIP_FAIL"
                    } else {
                        "MORS_TEST_OWNERSHIP_CRASH"
                    },
                    "pitr_restore_row",
                )
                .stdout(Stdio::from(std::fs::File::create(&log).unwrap()))
                .spawn()
                .unwrap();
            let deadline = Instant::now() + Duration::from_secs(20);
            loop {
                if mode == "crash"
                    && std::fs::read_to_string(&log)
                        .unwrap()
                        .contains("ownership-checkpoint:pitr_restore_row")
                {
                    child.kill().unwrap();
                    child.wait().unwrap();
                    break;
                }
                if let Some(status) = child.try_wait().unwrap() {
                    assert!(mode == "fail" && status.success());
                    break;
                }
                if Instant::now() > deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    panic!("restore child timed out");
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            println!(
                "restore {mode} child log:\n{}",
                std::fs::read_to_string(&log).unwrap()
            );
            {
                let engine = Engine::open(&root).unwrap();
                let mut s = engine.session();
                assert_eq!(
                    sql(&mut s, "SELECT id,v FROM t ORDER BY id").rows,
                    vec![
                        vec![Cell::Int(3), Cell::Int(30)],
                        vec![Cell::Int(4), Cell::Int(40)]
                    ]
                );
                sql(
                    &mut s,
                    &format!("RESTORE ACCOUNT sys DATABASE default TABLE t FROM PITR p '{cut}'"),
                );
                assert_eq!(
                    sql(&mut s, "SELECT id,v FROM t ORDER BY id").rows,
                    vec![
                        vec![Cell::Int(1), Cell::Int(10)],
                        vec![Cell::Int(2), Cell::Int(20)]
                    ]
                );
            }
            std::fs::remove_dir_all(root).unwrap();
        }
    }
}
