//! Transactional account/database grants, keyed by tenant, scope and role ID.
use crate::schema::ident;
use crate::storage::{DATABASES, FORMAT, View, tenant_key};
use crate::types::{Result, storage};
use redb::{ReadableTable, TableDefinition, TableHandle, WriteTransaction};

const GRANTS: TableDefinition<&str, u8> = TableDefinition::new("database_create_table_grants_v1");
const ACCOUNT: &str = "@"; // Cannot be a valid database identifier.
const CREATE_TABLE_OPTION: u8 = 16;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Privilege {
    CreateTable = 1,
    ShowTables = 2,
    Connect = 4,
    ShowDatabases = 8,
}

impl Privilege {
    pub(crate) fn is_account(self) -> bool {
        matches!(self, Self::Connect | Self::ShowDatabases)
    }
}

fn key(tenant: u64, scope: &str, role: u64) -> String {
    format!("{}/{role:016x}", tenant_key(tenant, scope))
}

fn marker(scope: &str, value: u8) -> Result<u8> {
    let allowed = if scope == ACCOUNT {
        12
    } else {
        3 | CREATE_TABLE_OPTION
    };
    if value == 0
        || value & !allowed != 0
        || (value & CREATE_TABLE_OPTION != 0 && value & Privilege::CreateTable as u8 == 0)
    {
        return Err(storage("invalid database privilege marker"));
    }
    Ok(value)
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

pub(crate) fn initialize_display(tx: &WriteTransaction) -> Result<()> {
    initialize(tx)?;
    let mut format = tx.open_table(FORMAT).map_err(storage)?;
    let current = format
        .get("version")
        .map_err(storage)?
        .map_or(1, |v| v.value());
    format.insert("version", current.max(16)).map_err(storage)?;
    Ok(())
}

pub(crate) fn set(
    tx: &WriteTransaction,
    tenant: u64,
    scope: &str,
    role: u64,
    privilege: Privilege,
    grant: bool,
    with_option: bool,
) -> Result<()> {
    let mut grants = tx.open_table(GRANTS).map_err(storage)?;
    let scope = if privilege.is_account() {
        ACCOUNT
    } else {
        scope
    };
    let key = key(tenant, scope, role);
    let bit = privilege as u8;
    if grant {
        // MO treats both wildcard spellings as one object and retains the
        // spelling of the first grant; REVOKE only removes that spelling.
        if let Some(other) = match scope {
            "*" => Some("*.*"),
            "*.*" => Some("*"),
            _ => None,
        } {
            let alternate = self::key(tenant, other, role);
            let alternate_value = grants
                .get(alternate.as_str())
                .map_err(storage)?
                .map(|v| v.value());
            match alternate_value {
                Some(value) if marker(other, value)? & bit != 0 => {
                    if privilege == Privilege::CreateTable {
                        let next = if with_option {
                            value | CREATE_TABLE_OPTION
                        } else {
                            value & !CREATE_TABLE_OPTION
                        };
                        grants.insert(alternate.as_str(), next).map_err(storage)?;
                    }
                    return Ok(());
                }
                Some(value) => {
                    marker(other, value)?;
                }
                None => (),
            }
        }
    }
    let old = grants
        .get(key.as_str())
        .map_err(storage)?
        .map(|v| marker(scope, v.value()))
        .transpose()?
        .unwrap_or(0);
    let mut next = if grant { old | bit } else { old & !bit };
    if privilege == Privilege::CreateTable {
        next = if grant && with_option {
            next | CREATE_TABLE_OPTION
        } else {
            next & !CREATE_TABLE_OPTION
        };
    }
    if next == 0 {
        grants.remove(key.as_str()).map_err(storage)?;
    } else {
        grants.insert(key.as_str(), next).map_err(storage)?;
    }
    Ok(())
}

pub(crate) fn can_grant_create_table(
    view: &View<'_>,
    tenant: u64,
    scope: &str,
    role: u64,
) -> Result<bool> {
    fn find(
        format: &impl ReadableTable<&'static str, u64>,
        grants: &impl ReadableTable<&'static str, u8>,
        tenant: u64,
        scope: &str,
        role: u64,
    ) -> Result<bool> {
        if format
            .get("version")
            .map_err(storage)?
            .map_or(1, |v| v.value())
            < 20
        {
            return Ok(false);
        }
        for scope in [scope, "*", "*.*"] {
            let key = key(tenant, scope, role);
            if let Some(value) = grants.get(key.as_str()).map_err(storage)?
                && marker(scope, value.value())? & CREATE_TABLE_OPTION != 0
            {
                return Ok(true);
            }
        }
        Ok(false)
    }
    match view {
        View::Read(tx, _) => find(
            &tx.open_table(FORMAT).map_err(storage)?,
            &tx.open_table(GRANTS).map_err(storage)?,
            tenant,
            scope,
            role,
        ),
        View::Write(tx, _) => find(
            &tx.open_table(FORMAT).map_err(storage)?,
            &tx.open_table(GRANTS).map_err(storage)?,
            tenant,
            scope,
            role,
        ),
    }
}

pub(crate) fn allows(
    view: &View<'_>,
    tenant: u64,
    database: &str,
    role: u64,
    privilege: Privilege,
) -> Result<bool> {
    fn check(
        format: &impl ReadableTable<&'static str, u64>,
        privilege: Privilege,
        open: impl FnOnce() -> Result<bool>,
    ) -> Result<bool> {
        if format
            .get("version")
            .map_err(storage)?
            .map(|v| v.value())
            .unwrap_or(1)
            < if privilege == Privilege::CreateTable {
                15
            } else {
                16
            }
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
        privilege: Privilege,
    ) -> Result<bool> {
        let scopes: &[&str] = if privilege.is_account() {
            &[ACCOUNT]
        } else {
            &[db, "*", "*.*"]
        };
        for scope in scopes {
            let key = key(tenant, scope, role);
            match grants
                .get(key.as_str())
                .map_err(storage)?
                .map(|v| v.value())
            {
                Some(value) if marker(scope, value)? & (privilege as u8) != 0 => return Ok(true),
                Some(value) => {
                    marker(scope, value)?;
                }
                None => (),
            }
        }
        Ok(false)
    }
    match view {
        View::Read(tx, _) => check(&tx.open_table(FORMAT).map_err(storage)?, privilege, || {
            find(
                &tx.open_table(GRANTS).map_err(storage)?,
                tenant,
                database,
                role,
                privilege,
            )
        }),
        View::Write(tx, _) => check(&tx.open_table(FORMAT).map_err(storage)?, privilege, || {
            find(
                &tx.open_table(GRANTS).map_err(storage)?,
                tenant,
                database,
                role,
                privilege,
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
    version: u64,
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
        let marker = marker.value();
        let valid_scope = (version >= 16 && scope == ACCOUNT)
            || scope == "*"
            || scope == "*.*"
            || ident(scope).is_ok_and(|name| name == scope);
        let database_exists = scope == ACCOUNT
            || scope == "*"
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
                .is_some_and(|other| other.value() & marker != 0);
        let allowed = if version < 16 {
            1
        } else if scope == ACCOUNT {
            12
        } else if version < 20 {
            3
        } else {
            3 | CREATE_TABLE_OPTION
        };
        if marker == 0
            || marker & !allowed != 0
            || (marker & CREATE_TABLE_OPTION != 0 && marker & Privilege::CreateTable as u8 == 0)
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
