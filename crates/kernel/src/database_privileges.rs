//! Transactional CREATE TABLE grants, keyed by tenant, database scope and role ID.
use crate::schema::ident;
use crate::storage::{DATABASES, FORMAT, View, tenant_key};
use crate::types::{Result, storage};
use redb::{ReadableTable, TableDefinition, TableHandle, WriteTransaction};

const GRANTS: TableDefinition<&str, u8> = TableDefinition::new("database_create_table_grants_v1");

fn key(tenant: u64, scope: &str, role: u64) -> String {
    format!("{}/{role:016x}", tenant_key(tenant, scope))
}

fn version(tx: &WriteTransaction) -> Result<u64> {
    Ok(tx
        .open_table(FORMAT)
        .map_err(storage)?
        .get("version")
        .map_err(storage)?
        .map(|value| value.value())
        .unwrap_or(1))
}

pub(crate) fn initialize(tx: &WriteTransaction) -> Result<()> {
    tx.open_table(GRANTS).map_err(storage)?;
    let mut format = tx.open_table(FORMAT).map_err(storage)?;
    let version = format
        .get("version")
        .map_err(storage)?
        .map(|v| v.value())
        .unwrap_or(1);
    format.insert("version", version.max(15)).map_err(storage)?;
    Ok(())
}

pub(crate) fn set(
    tx: &WriteTransaction,
    tenant: u64,
    scope: &str,
    role: u64,
    grant: bool,
) -> Result<()> {
    let mut grants = tx.open_table(GRANTS).map_err(storage)?;
    let key = key(tenant, scope, role);
    if grant {
        // MO treats both wildcard spellings as one object and retains the
        // spelling of the first grant; REVOKE only removes that spelling.
        if let Some(other) = match scope {
            "*" => Some("*.*"),
            "*.*" => Some("*"),
            _ => None,
        } {
            let alternate = self::key(tenant, other, role);
            match grants
                .get(alternate.as_str())
                .map_err(storage)?
                .map(|v| v.value())
            {
                Some(1) => return Ok(()),
                None => (),
                Some(_) => return Err(storage("invalid database privilege marker")),
            }
        }
        grants.insert(key.as_str(), 1).map_err(storage)?;
    } else {
        grants.remove(key.as_str()).map_err(storage)?;
    }
    Ok(())
}

pub(crate) fn allows(view: &View<'_>, tenant: u64, database: &str, role: u64) -> Result<bool> {
    fn check(
        format: &impl ReadableTable<&'static str, u64>,
        open: impl FnOnce() -> Result<bool>,
    ) -> Result<bool> {
        if format
            .get("version")
            .map_err(storage)?
            .map(|v| v.value())
            .unwrap_or(1)
            < 15
        {
            Ok(false)
        } else {
            open()
        }
    }
    fn find(
        grants: &impl ReadableTable<&'static str, u8>,
        tenant: u64,
        db: &str,
        role: u64,
    ) -> Result<bool> {
        for scope in [db, "*", "*.*"] {
            let key = key(tenant, scope, role);
            match grants
                .get(key.as_str())
                .map_err(storage)?
                .map(|v| v.value())
            {
                Some(1) => return Ok(true),
                None => (),
                Some(_) => return Err(storage("invalid database privilege marker")),
            }
        }
        Ok(false)
    }
    match view {
        View::Read(tx, _) => check(&tx.open_table(FORMAT).map_err(storage)?, || {
            find(
                &tx.open_table(GRANTS).map_err(storage)?,
                tenant,
                database,
                role,
            )
        }),
        View::Write(tx, _) => check(&tx.open_table(FORMAT).map_err(storage)?, || {
            find(
                &tx.open_table(GRANTS).map_err(storage)?,
                tenant,
                database,
                role,
            )
        }),
    }
}

pub(crate) fn remove_database(tx: &WriteTransaction, tenant: u64, database: &str) -> Result<()> {
    if version(tx)? >= 15 {
        let object = tenant_key(tenant, database);
        tx.open_table(GRANTS)
            .map_err(storage)?
            .retain_in(
                format!("{object}/").as_str()..format!("{object}0").as_str(),
                |_, _| false,
            )
            .map_err(storage)?;
    }
    Ok(())
}

pub(crate) fn remove_role(tx: &WriteTransaction, tenant: u64, role: u64) -> Result<()> {
    if version(tx)? >= 15 {
        let (start, end) = if tenant == 0 {
            ("*".to_owned(), "\u{10ffff}".to_owned())
        } else {
            (tenant_key(tenant, ""), format!("\x01{tenant:016x}0"))
        };
        let suffix = format!("/{role:016x}");
        tx.open_table(GRANTS)
            .map_err(storage)?
            .retain_in(start.as_str()..end.as_str(), |name, _| {
                !name.ends_with(&suffix)
            })
            .map_err(storage)?;
    }
    Ok(())
}

pub(crate) fn remove_tenant(tx: &WriteTransaction, tenant: u64) -> Result<()> {
    if version(tx)? >= 15 {
        let start = tenant_key(tenant, "");
        let end = format!("\x01{tenant:016x}0");
        tx.open_table(GRANTS)
            .map_err(storage)?
            .retain_in(start.as_str()..end.as_str(), |_, _| false)
            .map_err(storage)?;
    }
    Ok(())
}

pub(crate) fn validate(
    tx: &WriteTransaction,
    role_ids: &impl ReadableTable<u64, u64>,
) -> Result<()> {
    if !tx
        .list_tables()
        .map_err(storage)?
        .any(|table| table.name() == GRANTS.name())
    {
        return Err(storage("missing database privilege metadata"));
    }
    let databases = tx.open_table(DATABASES).map_err(storage)?;
    let grants = tx.open_table(GRANTS).map_err(storage)?;
    for item in grants.iter().map_err(storage)? {
        let (key, marker) = item.map_err(storage)?;
        let key = key.value();
        let (tenant, suffix) = if let Some(rest) = key.strip_prefix('\x01') {
            if rest.len() < 18 || !rest.is_ascii() || rest.as_bytes()[16] != b'/' {
                return Err(storage("invalid database privilege tenant"));
            }
            let tenant = u64::from_str_radix(&rest[..16], 16).map_err(storage)?;
            if tenant == 0 || format!("{tenant:016x}") != rest[..16] {
                return Err(storage("invalid database privilege tenant"));
            }
            (tenant, &rest[17..])
        } else {
            (0, key)
        };
        let (scope, role_hex) = suffix
            .rsplit_once('/')
            .ok_or_else(|| storage("invalid database privilege key"))?;
        let role = u64::from_str_radix(role_hex, 16).map_err(storage)?;
        let valid_scope =
            scope == "*" || scope == "*.*" || ident(scope).is_ok_and(|name| name == scope);
        let database_exists = scope == "*"
            || scope == "*.*"
            || databases
                .get(tenant_key(tenant, scope).as_str())
                .map_err(storage)?
                .map(|v| v.value())
                == Some(1);
        let duplicate_wildcard = scope == "*"
            && grants
                .get(self::key(tenant, "*.*", role).as_str())
                .map_err(storage)?
                .is_some();
        if marker.value() != 1
            || role == 0
            || format!("{role:016x}") != role_hex
            || !valid_scope
            || !database_exists
            || duplicate_wildcard
            || role_ids.get(role).map_err(storage)?.map(|v| v.value()) != Some(tenant)
        {
            return Err(storage("invalid database privilege metadata"));
        }
    }
    Ok(())
}
