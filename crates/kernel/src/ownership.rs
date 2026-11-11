//! Transactional, role-scoped ownership records for the supported SQL subset.
use crate::schema::{ident, table_name};
use crate::sql::{Command, relation};
use crate::storage::{CATALOG, DATABASES, FORMAT, View, tenant_key};
use crate::types::{Error, Result, storage};
use redb::{ReadableTable, TableDefinition, TableHandle, WriteTransaction};
use sqlparser::ast::{FromTable, SetExpr, Statement};
use std::sync::atomic::AtomicBool;

const OWNERS: TableDefinition<&str, u8> = TableDefinition::new("object_owners_v1");

pub(crate) fn initialize(tx: &WriteTransaction) -> Result<()> {
    tx.open_table(OWNERS).map_err(storage)?;
    Ok(())
}

fn denied() -> Error {
    Error::new(
        20101,
        "HY000",
        "internal error: do not have privilege to execute the statement",
    )
}

fn key(tenant: u64, object: &str, role: u64) -> String {
    format!("{}/{role:016x}", tenant_key(tenant, object))
}

fn has(table: &impl ReadableTable<&'static str, u8>, key: &str) -> Result<bool> {
    match table.get(key).map_err(storage)?.map(|v| v.value()) {
        Some(1) => Ok(true),
        None => Ok(false),
        Some(_) => Err(storage("invalid object ownership marker")),
    }
}

fn owns(view: &View<'_>, tenant: u64, object: &str, role: u64) -> Result<()> {
    let key = key(tenant, object, role);
    let found = match view {
        View::Read(tx, _) => {
            let version = tx.open_table(FORMAT).map_err(storage)?;
            if version
                .get("version")
                .map_err(storage)?
                .map(|v| v.value())
                .unwrap_or(1)
                < 11
            {
                false
            } else {
                has(&tx.open_table(OWNERS).map_err(storage)?, &key)?
            }
        }
        View::Write(tx, _) => {
            let version = tx.open_table(FORMAT).map_err(storage)?;
            if version
                .get("version")
                .map_err(storage)?
                .map(|v| v.value())
                .unwrap_or(1)
                < 11
            {
                false
            } else {
                has(&tx.open_table(OWNERS).map_err(storage)?, &key)?
            }
        }
    };
    if found { Ok(()) } else { Err(denied()) }
}

pub(crate) fn owns_table(view: &View<'_>, tenant: u64, table: &str, role: u64) -> Result<bool> {
    match owns(view, tenant, table, role) {
        Ok(()) => Ok(true),
        Err(error) if error.code == 20101 && !error.fatal => Ok(false),
        Err(error) => Err(error),
    }
}

/// Called again in the exact snapshot or write transaction used by the command.
pub(crate) fn authorize(
    view: &View<'_>,
    tenant: u64,
    role: u64,
    command: &Command,
    database: &str,
) -> Result<()> {
    let table = |name: &sqlparser::ast::ObjectName| table_name(name, database);
    let db_of = |name: &str| name.split('.').next().unwrap().to_owned();
    let object = match command {
        Command::Begin
        | Command::Commit
        | Command::Rollback
        | Command::SetAutocommit(_)
        | Command::CreateDatabase(..) => return Ok(()),
        Command::Use(name) | Command::DropDatabase(name, _) => name.clone(),
        Command::Show(false) => database.to_owned(),
        Command::Create(create) => db_of(&table(&create.name)?),
        Command::Drop(name, _) => {
            let table = table(name)?;
            match owns(view, tenant, &table, role) {
                Ok(()) => return Ok(()),
                Err(error) if error.code == 20101 && !error.fatal => db_of(&table),
                Err(error) => return Err(error),
            }
        }
        Command::Insert(insert, _) => table(&insert.table_name)?,
        Command::Truncate(name) => table(name)?,
        Command::Update(Statement::Update { table: target, .. }, _) => table(relation(target)?)?,
        Command::Delete(delete, _) => {
            let FromTable::WithFromKeyword(from) = &delete.from else {
                return Err(denied());
            };
            table(relation(from.first().ok_or_else(denied)?)?)?
        }
        Command::Select(query, _) => {
            let SetExpr::Select(select) = query.body.as_ref() else {
                return Err(denied());
            };
            if select.from.is_empty() {
                return Ok(());
            }
            if select.from.len() != 1 {
                return Err(denied());
            }
            table(relation(&select.from[0])?)?
        }
        _ => return Err(denied()),
    };
    owns(view, tenant, &object, role)
}

pub(crate) fn record(
    tx: &WriteTransaction,
    tenant: u64,
    object: &str,
    role: Option<u64>,
) -> Result<()> {
    let Some(role) = role else { return Ok(()) };
    #[cfg(test)]
    checkpoint("before_owner")?;
    tx.open_table(OWNERS)
        .map_err(storage)?
        .insert(key(tenant, object, role).as_str(), 1)
        .map_err(storage)?;
    let mut format = tx.open_table(FORMAT).map_err(storage)?;
    let version = format
        .get("version")
        .map_err(storage)?
        .map(|v| v.value())
        .unwrap_or(1);
    format.insert("version", version.max(11)).map_err(storage)?;
    #[cfg(test)]
    checkpoint("after_owner")?;
    Ok(())
}

#[cfg(test)]
pub(crate) fn checkpoint(stage: &str) -> Result<()> {
    use std::io::Write;
    if std::env::var("MORS_TEST_OWNERSHIP_FAIL").as_deref() == Ok(stage) {
        return Err(storage(format!("injected ownership failure: {stage}")));
    }
    if std::env::var("MORS_TEST_OWNERSHIP_CRASH").as_deref() == Ok(stage) {
        println!("ownership-checkpoint:{stage}");
        std::io::stdout().flush().unwrap();
        loop {
            std::thread::park();
        }
    }
    Ok(())
}

fn remove_range(tx: &WriteTransaction, start: &str, end: &str, _cancel: &AtomicBool) -> Result<()> {
    let version = tx
        .open_table(FORMAT)
        .map_err(storage)?
        .get("version")
        .map_err(storage)?
        .map(|v| v.value())
        .unwrap_or(1);
    if version < 11 {
        return Ok(());
    }
    // These removals can follow other mutations in an explicit transaction;
    // cancellation cannot return a recoverable error halfway through them.
    tx.open_table(OWNERS)
        .map_err(storage)?
        .retain_in(start..end, |_, _| false)
        .map_err(storage)?;
    Ok(())
}

pub(crate) fn remove_table(
    tx: &WriteTransaction,
    tenant: u64,
    name: &str,
    cancel: &AtomicBool,
) -> Result<()> {
    let object = tenant_key(tenant, name);
    remove_range(tx, &format!("{object}/"), &format!("{object}0"), cancel)
}

pub(crate) fn remove_database(
    tx: &WriteTransaction,
    tenant: u64,
    name: &str,
    cancel: &AtomicBool,
) -> Result<()> {
    let object = tenant_key(tenant, name);
    remove_range(tx, &format!("{object}."), &format!("{object}0"), cancel)
}

pub(crate) fn remove_tenant(tx: &WriteTransaction, tenant: u64, cancel: &AtomicBool) -> Result<()> {
    remove_range(
        tx,
        &tenant_key(tenant, ""),
        &format!("\x01{tenant:016x}0"),
        cancel,
    )
}

/// Role IDs are globally unique, so an exact suffix cannot remove another role.
pub(crate) fn remove_role(tx: &WriteTransaction, role: u64) -> Result<()> {
    let version = tx
        .open_table(FORMAT)
        .map_err(storage)?
        .get("version")
        .map_err(storage)?
        .map(|v| v.value())
        .unwrap_or(1);
    if version < 11 {
        return Ok(());
    }
    let suffix = format!("/{role:016x}");
    tx.open_table(OWNERS)
        .map_err(storage)?
        .retain_in("".."\u{10ffff}", |key, _| !key.ends_with(&suffix))
        .map_err(storage)?;
    Ok(())
}

pub(crate) fn validate_catalog(
    tx: &WriteTransaction,
    roles: &impl ReadableTable<u64, u64>,
    version: u64,
) -> Result<()> {
    if !tx
        .list_tables()
        .map_err(storage)?
        .any(|t| t.name() == OWNERS.name())
    {
        return Err(storage("missing object ownership metadata"));
    }
    let owners = tx.open_table(OWNERS).map_err(storage)?;
    let databases = tx.open_table(DATABASES).map_err(storage)?;
    let catalog = tx.open_table(CATALOG).map_err(storage)?;
    for entry in owners.iter().map_err(storage)? {
        let (key, marker) = entry.map_err(storage)?;
        let key = key.value();
        let (object_key, role_hex) = key
            .rsplit_once('/')
            .ok_or_else(|| storage("invalid object ownership key"))?;
        let role = u64::from_str_radix(role_hex, 16).map_err(storage)?;
        let (tenant, object) = if let Some(rest) = object_key.strip_prefix('\x01') {
            if rest.len() < 18 || !rest.is_ascii() || rest.as_bytes()[16] != b'/' {
                return Err(storage("invalid object ownership tenant"));
            }
            let tenant = u64::from_str_radix(&rest[..16], 16).map_err(storage)?;
            if tenant == 0 || format!("{tenant:016x}") != rest[..16] {
                return Err(storage("invalid object ownership tenant"));
            }
            (tenant, &rest[17..])
        } else if version >= 12 {
            (0, object_key)
        } else {
            return Err(storage("invalid object ownership tenant"));
        };
        let parts: Vec<_> = object.split('.').collect();
        let valid_name = parts
            .iter()
            .all(|part| ident(part).is_ok_and(|normalized| normalized == *part));
        let exists = match parts.as_slice() {
            [_] => {
                databases
                    .get(object_key)
                    .map_err(storage)?
                    .map(|v| v.value())
                    == Some(1)
            }
            [_, _] => catalog.get(object_key).map_err(storage)?.is_some(),
            _ => false,
        };
        if format!("{role:016x}") != role_hex
            || marker.value() != 1
            || !valid_name
            || !exists
            || roles.get(role).map_err(storage)?.map(|v| v.value()) != Some(tenant)
        {
            return Err(storage("invalid object ownership metadata"));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests;
