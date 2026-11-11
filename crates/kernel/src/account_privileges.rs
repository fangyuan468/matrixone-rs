//! Account-management privileges keyed by tenant and immutable role ID.
use crate::storage::{FORMAT, View, tenant_key};
use crate::types::{Result, storage};
use redb::{ReadableTable, TableDefinition, TableHandle, WriteTransaction};

const GRANTS: TableDefinition<&str, u8> = TableDefinition::new("account_management_grants_v1");
const V19_BITS: u8 = 31;
const V24_BITS: u8 = 63;
const MANAGE_GRANTS_OPTION: u8 = 128;

#[derive(Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub(crate) enum Privilege {
    CreateUser = 1,
    DropUser = 2,
    AlterUser = 4,
    CreateRole = 8,
    DropRole = 16,
    AlterRole = 32,
    ManageGrants = 64,
    ManageGrantsOption = MANAGE_GRANTS_OPTION,
}

fn valid_bits(version: u64) -> u8 {
    if version >= 25 {
        u8::MAX
    } else if version >= 24 {
        V24_BITS
    } else {
        V19_BITS
    }
}

fn valid_marker(bits: u8, version: u64) -> bool {
    bits & !valid_bits(version) == 0
        && (bits & MANAGE_GRANTS_OPTION == 0 || bits & Privilege::ManageGrants as u8 != 0)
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
    with_option: bool,
) -> Result<()> {
    let version = version(tx)?;
    let mut grants = tx.open_table(GRANTS).map_err(storage)?;
    let key = key(tenant, role);
    let old = grants
        .get(key.as_str())
        .map_err(storage)?
        .map_or(0, |v| v.value());
    if !valid_marker(old, version)
        || (privilege as u8) & !valid_bits(version) != 0
        || privilege == Privilege::ManageGrantsOption
    {
        return Err(storage("invalid account management privilege"));
    }
    let mut next = if grant {
        old | privilege as u8
    } else {
        old & !(privilege as u8)
    };
    if privilege == Privilege::ManageGrants {
        if grant && with_option {
            next |= MANAGE_GRANTS_OPTION;
        } else {
            next &= !MANAGE_GRANTS_OPTION;
        }
    }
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
        grants: impl FnOnce(u64) -> Result<bool>,
    ) -> Result<bool> {
        let version = format
            .get("version")
            .map_err(storage)?
            .map_or(1, |v| v.value());
        if version < 19 {
            Ok(false)
        } else {
            grants(version)
        }
    }
    fn find(
        table: &impl ReadableTable<&'static str, u8>,
        key: &str,
        privilege: Privilege,
        version: u64,
    ) -> Result<bool> {
        let bits = table.get(key).map_err(storage)?.map_or(0, |v| v.value());
        if !valid_marker(bits, version) {
            return Err(storage("invalid account management privilege"));
        }
        Ok(bits & privilege as u8 != 0)
    }
    let key = key(tenant, role);
    match view {
        View::Read(tx, _) => lookup(&tx.open_table(FORMAT).map_err(storage)?, |version| {
            find(
                &tx.open_table(GRANTS).map_err(storage)?,
                &key,
                privilege,
                version,
            )
        }),
        View::Write(tx, _) => lookup(&tx.open_table(FORMAT).map_err(storage)?, |version| {
            find(
                &tx.open_table(GRANTS).map_err(storage)?,
                &key,
                privilege,
                version,
            )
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

pub(crate) fn validate(
    tx: &WriteTransaction,
    roles: &impl ReadableTable<u64, u64>,
    version: u64,
) -> Result<()> {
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
            || !valid_marker(bits, version)
            || roles.get(role).map_err(storage)?.map(|v| v.value()) != Some(tenant)
        {
            return Err(storage("invalid account management privilege metadata"));
        }
    }
    Ok(())
}
