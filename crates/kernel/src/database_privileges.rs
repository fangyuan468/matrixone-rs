//! Transactional account/database grants, keyed by tenant, scope and role ID.
use crate::kv::{ReadableTable, TableDefinition, WriteTransaction};
use crate::schema::ident;
use crate::storage::{DATABASES, View, tenant_key};
use crate::types::{Result, storage};

pub(crate) const GRANTS: TableDefinition<&str, u8> =
    TableDefinition::new("database_create_table_grants_v1");
pub(crate) const VIEW_GRANTS: TableDefinition<&str, u8> =
    TableDefinition::new("database_view_grants_v1");
pub(crate) const ACCOUNT: &str = "@"; // Cannot be a valid database identifier.
const ACCOUNT_ALL: u8 = 1;
const ACCOUNT_ALL_OPTION: u8 = 2;
const DATABASE_ALL: u8 = 4;
const DATABASE_ALL_OPTION: u8 = 8;
const CREATE_TABLE_OPTION: u8 = 16;
pub(crate) const SHOW_TABLES_OPTION: u8 = 128;
// Account and database scopes are disjoint, so each can use these two bits.
const DROP: u8 = 32;
const DROP_OPTION: u8 = 64;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Privilege {
    CreateTable = 1,
    ShowTables = 2,
    Connect = 4,
    ShowDatabases = 8,
    DropDatabase = 32,
    DropTable = 64,
    AccountAll = 128,
    DatabaseAll = 256,
    CreateView = 512,
    DropView = 1024,
    AlterView = 2048,
    AlterTable = 4096,
}

impl Privilege {
    pub(crate) fn is_account(self) -> bool {
        matches!(
            self,
            Self::Connect | Self::ShowDatabases | Self::DropDatabase | Self::AccountAll
        )
    }

    pub(crate) fn is_extended(self) -> bool {
        matches!(
            self,
            Self::CreateView | Self::DropView | Self::AlterView | Self::AlterTable
        )
    }

    fn bit(self) -> u8 {
        match self {
            Self::AccountAll => ACCOUNT_ALL,
            Self::DatabaseAll => DATABASE_ALL,
            Self::DropDatabase | Self::DropTable => DROP,
            Self::CreateView => 1,
            Self::DropView => 2,
            Self::AlterView => 4,
            Self::AlterTable => 64,
            _ => self as u8,
        }
    }

    fn option(self) -> Option<u8> {
        match self {
            Self::AccountAll => Some(ACCOUNT_ALL_OPTION),
            Self::DatabaseAll => Some(DATABASE_ALL_OPTION),
            Self::CreateTable => Some(CREATE_TABLE_OPTION),
            Self::ShowTables => Some(SHOW_TABLES_OPTION),
            Self::DropDatabase | Self::DropTable => Some(DROP_OPTION),
            Self::CreateView => Some(8),
            Self::DropView => Some(16),
            Self::AlterView => Some(32),
            Self::AlterTable => Some(128),
            _ => None,
        }
    }

    pub(crate) fn is_drop(self) -> bool {
        matches!(self, Self::DropDatabase | Self::DropTable)
    }
}

fn key(tenant: u64, scope: &str, role: u64) -> String {
    format!("{}/{role:016x}", tenant_key(tenant, scope))
}

pub(crate) fn marker(scope: &str, value: u8, view: bool) -> Result<u8> {
    if view {
        if scope == ACCOUNT
            || value == 0
            || ((value >> 3) & 7) & !(value & 7) != 0
            || (value & 128 != 0 && value & 64 == 0)
        {
            return Err(storage("invalid view privilege marker"));
        }
        return Ok(value);
    }
    let allowed = if scope == ACCOUNT {
        ACCOUNT_ALL | ACCOUNT_ALL_OPTION | 12 | DROP | DROP_OPTION
    } else {
        3 | DATABASE_ALL
            | DATABASE_ALL_OPTION
            | CREATE_TABLE_OPTION
            | DROP
            | DROP_OPTION
            | SHOW_TABLES_OPTION
    };
    if value == 0
        || value & !allowed != 0
        || (scope == ACCOUNT && value & ACCOUNT_ALL_OPTION != 0 && value & ACCOUNT_ALL == 0)
        || (scope != ACCOUNT && value & DATABASE_ALL_OPTION != 0 && value & DATABASE_ALL == 0)
        || (value & CREATE_TABLE_OPTION != 0 && value & Privilege::CreateTable as u8 == 0)
        || (value & SHOW_TABLES_OPTION != 0 && value & Privilege::ShowTables as u8 == 0)
        || (value & DROP_OPTION != 0 && value & DROP == 0)
    {
        return Err(storage("invalid database privilege marker"));
    }
    Ok(value)
}

pub(crate) fn initialize(tx: &WriteTransaction) -> Result<()> {
    tx.open_table(GRANTS).map_err(storage)?;

    Ok(())
}

pub(crate) fn initialize_display(tx: &WriteTransaction) -> Result<()> {
    initialize(tx)?;

    Ok(())
}

pub(crate) fn initialize_view(tx: &WriteTransaction) -> Result<()> {
    tx.open_table(VIEW_GRANTS).map_err(storage)?;

    Ok(())
}

pub(crate) fn validate_view_version(tx: &WriteTransaction) -> Result<()> {
    let present = tx
        .list_tables()
        .map_err(storage)?
        .any(|table| table.name() == VIEW_GRANTS.name());
    if !present {
        return Err(storage("missing or unexpected view privilege metadata"));
    }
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
    let view = privilege.is_extended();

    let mut grants = tx
        .open_table(if view { VIEW_GRANTS } else { GRANTS })
        .map_err(storage)?;
    let scope = if privilege.is_account() {
        ACCOUNT
    } else {
        scope
    };
    let key = key(tenant, scope, role);
    let bit = privilege.bit();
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
                Some(value) if marker(other, value, view)? & bit != 0 => {
                    if let Some(option) = privilege.option() {
                        let next = if with_option {
                            value | option
                        } else {
                            value & !option
                        };
                        grants.insert(alternate.as_str(), next).map_err(storage)?;
                    }
                    return Ok(());
                }
                Some(value) => {
                    marker(other, value, view)?;
                }
                None => (),
            }
        }
    }
    let old = grants
        .get(key.as_str())
        .map_err(storage)?
        .map(|v| marker(scope, v.value(), view))
        .transpose()?
        .unwrap_or(0);
    let mut next = if grant { old | bit } else { old & !bit };
    if let Some(option) = privilege.option() {
        next = if grant && with_option {
            next | option
        } else {
            next & !option
        };
    }
    if next == 0 {
        grants.remove(key.as_str()).map_err(storage)?;
    } else {
        grants.insert(key.as_str(), next).map_err(storage)?;
    }
    Ok(())
}

pub(crate) fn can_grant(
    view: &View<'_>,
    tenant: u64,
    scope: &str,
    role: u64,
    privilege: Privilege,
) -> Result<bool> {
    fn find(
        grants: &impl ReadableTable<&'static str, u8>,
        tenant: u64,
        scope: &str,
        role: u64,
        privilege: Privilege,
    ) -> Result<bool> {
        let Some(option) = privilege.option() else {
            return Ok(false);
        };
        let scopes: &[&str] = if privilege.is_account() {
            &[ACCOUNT]
        } else {
            &[scope, "*", "*.*"]
        };
        for scope in scopes {
            let key = key(tenant, scope, role);
            if let Some(value) = grants.get(key.as_str()).map_err(storage)?
                && marker(scope, value.value(), privilege.is_extended())? & option != 0
            {
                return Ok(true);
            }
        }
        Ok(false)
    }
    match view {
        View::Read(tx, _, _) => find(
            &tx.open_table(if privilege.is_extended() {
                VIEW_GRANTS
            } else {
                GRANTS
            })
            .map_err(storage)?,
            tenant,
            scope,
            role,
            privilege,
        ),
        View::Write(tx, _, _) => find(
            &tx.open_table(if privilege.is_extended() {
                VIEW_GRANTS
            } else {
                GRANTS
            })
            .map_err(storage)?,
            tenant,
            scope,
            role,
            privilege,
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
                Some(value)
                    if marker(scope, value, privilege.is_extended())? & privilege.bit() != 0 =>
                {
                    return Ok(true);
                }
                Some(value) => {
                    marker(scope, value, privilege.is_extended())?;
                }
                None => (),
            }
        }
        Ok(false)
    }
    match view {
        View::Read(tx, _, _) => find(
            &tx.open_table(if privilege.is_extended() {
                VIEW_GRANTS
            } else {
                GRANTS
            })
            .map_err(storage)?,
            tenant,
            database,
            role,
            privilege,
        ),
        View::Write(tx, _, _) => find(
            &tx.open_table(if privilege.is_extended() {
                VIEW_GRANTS
            } else {
                GRANTS
            })
            .map_err(storage)?,
            tenant,
            database,
            role,
            privilege,
        ),
    }
}

pub(crate) fn remove_database(tx: &WriteTransaction, tenant: u64, database: &str) -> Result<()> {
    let object = tenant_key(tenant, database);
    tx.open_table(GRANTS)
        .map_err(storage)?
        .retain_in(
            format!("{object}/").as_str()..format!("{object}0").as_str(),
            |_, _| false,
        )
        .map_err(storage)?;
    let object = tenant_key(tenant, database);
    tx.open_table(VIEW_GRANTS)
        .map_err(storage)?
        .retain_in(
            format!("{object}/").as_str()..format!("{object}0").as_str(),
            |_, _| false,
        )
        .map_err(storage)?;
    Ok(())
}

pub(crate) fn remove_role(tx: &WriteTransaction, tenant: u64, role: u64) -> Result<()> {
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
    let (start, end) = if tenant == 0 {
        ("*".to_owned(), "\u{10ffff}".to_owned())
    } else {
        (tenant_key(tenant, ""), format!("\x01{tenant:016x}0"))
    };
    let suffix = format!("/{role:016x}");
    tx.open_table(VIEW_GRANTS)
        .map_err(storage)?
        .retain_in(start.as_str()..end.as_str(), |name, _| {
            !name.ends_with(&suffix)
        })
        .map_err(storage)?;
    Ok(())
}

pub(crate) fn remove_tenant(tx: &WriteTransaction, tenant: u64) -> Result<()> {
    let start = tenant_key(tenant, "");
    let end = format!("\x01{tenant:016x}0");
    tx.open_table(GRANTS)
        .map_err(storage)?
        .retain_in(start.as_str()..end.as_str(), |_, _| false)
        .map_err(storage)?;
    let start = tenant_key(tenant, "");
    let end = format!("\x01{tenant:016x}0");
    tx.open_table(VIEW_GRANTS)
        .map_err(storage)?
        .retain_in(start.as_str()..end.as_str(), |_, _| false)
        .map_err(storage)?;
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
    for view in [false, true] {
        let grants = tx
            .open_table(if view { VIEW_GRANTS } else { GRANTS })
            .map_err(storage)?;
        for item in grants.iter().map_err(storage)? {
            let (key, marker) = item.map_err(storage)?;
            let key = key.value();
            let (tenant, suffix) = if let Some(rest) = key.strip_prefix('\x01') {
                if rest.len() < 18
                    || !rest.as_bytes()[..16].is_ascii()
                    || rest.as_bytes()[16] != b'/'
                {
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
            let valid_scope = (!view && scope == ACCOUNT)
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
            let mut allowed = if view {
                255
            } else if scope == ACCOUNT {
                12
            } else {
                3 | CREATE_TABLE_OPTION
            };
            if !view {
                allowed |= DROP | DROP_OPTION;
            }
            if !view && scope == ACCOUNT {
                allowed |= ACCOUNT_ALL | ACCOUNT_ALL_OPTION;
            }
            if !view && scope != ACCOUNT {
                allowed |= DATABASE_ALL | DATABASE_ALL_OPTION;
            }
            if !view && scope != ACCOUNT {
                allowed |= SHOW_TABLES_OPTION;
            }
            if marker == 0
                || marker & !allowed != 0
                || self::marker(scope, marker, view).is_err()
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
    }
    Ok(())
}
