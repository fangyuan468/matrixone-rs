//! Account-management privileges keyed by tenant and immutable role ID.
use crate::storage::{FORMAT, View, tenant_key};
use crate::types::{Result, storage};
use redb::{ReadableTable, TableDefinition, TableHandle, WriteTransaction};

const GRANTS: TableDefinition<&str, u8> = TableDefinition::new("account_management_grants_v1");
const VALID_BITS: u8 = 31;

#[derive(Clone, Copy)]
pub(crate) enum Privilege {
    CreateUser = 1,
    DropUser = 2,
    AlterUser = 4,
    CreateRole = 8,
    DropRole = 16,
}

fn key(tenant: u64, role: u64) -> String {
    tenant_key(tenant, &format!("{role:016x}"))
}

fn version(tx: &WriteTransaction) -> Result<u64> {
    Ok(tx
        .open_table(FORMAT)
        .map_err(storage)?
        .get("version")
        .map_err(storage)?
        .map_or(1, |v| v.value()))
}

pub(crate) fn initialize(tx: &WriteTransaction) -> Result<()> {
    tx.open_table(GRANTS).map_err(storage)?;
    Ok(())
}

pub(crate) fn set(
    tx: &WriteTransaction,
    tenant: u64,
    role: u64,
    privilege: Privilege,
    grant: bool,
) -> Result<()> {
    let mut grants = tx.open_table(GRANTS).map_err(storage)?;
    let key = key(tenant, role);
    let old = grants
        .get(key.as_str())
        .map_err(storage)?
        .map_or(0, |v| v.value());
    if old & !VALID_BITS != 0 {
        return Err(storage("invalid account management privilege"));
    }
    let next = if grant {
        old | privilege as u8
    } else {
        old & !(privilege as u8)
    };
    if next == 0 {
        grants.remove(key.as_str()).map_err(storage)?;
    } else {
        grants.insert(key.as_str(), next).map_err(storage)?;
    }
    Ok(())
}

pub(crate) fn allows(
    view: &View<'_>,
    tenant: u64,
    role: u64,
    privilege: Privilege,
) -> Result<bool> {
    fn lookup(
        format: &impl ReadableTable<&'static str, u64>,
        grants: impl FnOnce() -> Result<bool>,
    ) -> Result<bool> {
        if format
            .get("version")
            .map_err(storage)?
            .map_or(1, |v| v.value())
            < 19
        {
            Ok(false)
        } else {
            grants()
        }
    }
    fn find(
        table: &impl ReadableTable<&'static str, u8>,
        key: &str,
        privilege: Privilege,
    ) -> Result<bool> {
        let bits = table.get(key).map_err(storage)?.map_or(0, |v| v.value());
        if bits & !VALID_BITS != 0 {
            return Err(storage("invalid account management privilege"));
        }
        Ok(bits & privilege as u8 != 0)
    }
    let key = key(tenant, role);
    match view {
        View::Read(tx, _) => lookup(&tx.open_table(FORMAT).map_err(storage)?, || {
            find(&tx.open_table(GRANTS).map_err(storage)?, &key, privilege)
        }),
        View::Write(tx, _) => lookup(&tx.open_table(FORMAT).map_err(storage)?, || {
            find(&tx.open_table(GRANTS).map_err(storage)?, &key, privilege)
        }),
    }
}

pub(crate) fn remove_role(tx: &WriteTransaction, tenant: u64, role: u64) -> Result<()> {
    if version(tx)? >= 19 {
        tx.open_table(GRANTS)
            .map_err(storage)?
            .remove(key(tenant, role).as_str())
            .map_err(storage)?;
    }
    Ok(())
}

pub(crate) fn remove_tenant(tx: &WriteTransaction, tenant: u64) -> Result<()> {
    if version(tx)? >= 19 {
        let start = tenant_key(tenant, "");
        let end = format!("\x01{tenant:016x}0");
        tx.open_table(GRANTS)
            .map_err(storage)?
            .retain_in(start.as_str()..end.as_str(), |_, _| false)
            .map_err(storage)?;
    }
    Ok(())
}

pub(crate) fn validate(tx: &WriteTransaction, roles: &impl ReadableTable<u64, u64>) -> Result<()> {
    if !tx
        .list_tables()
        .map_err(storage)?
        .any(|table| table.name() == GRANTS.name())
    {
        return Err(storage("missing account management privilege metadata"));
    }
    for item in tx
        .open_table(GRANTS)
        .map_err(storage)?
        .iter()
        .map_err(storage)?
    {
        let (key, value) = item.map_err(storage)?;
        let raw = key.value();
        let (tenant, role_hex) = if let Some(rest) = raw.strip_prefix('\x01') {
            if rest.len() != 33 || !rest.is_ascii() || rest.as_bytes()[16] != b'/' {
                return Err(storage("invalid account management privilege tenant"));
            }
            let tenant = u64::from_str_radix(&rest[..16], 16).map_err(storage)?;
            if tenant == 0 || format!("{tenant:016x}") != rest[..16] {
                return Err(storage("invalid account management privilege tenant"));
            }
            (tenant, &rest[17..])
        } else {
            (0, raw)
        };
        let role = u64::from_str_radix(role_hex, 16).map_err(storage)?;
        let bits = value.value();
        if role == 0
            || format!("{role:016x}") != role_hex
            || bits == 0
            || bits & !VALID_BITS != 0
            || roles.get(role).map_err(storage)?.map(|v| v.value()) != Some(tenant)
        {
            return Err(storage("invalid account management privilege metadata"));
        }
    }
    Ok(())
}
