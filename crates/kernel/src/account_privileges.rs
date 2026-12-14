//! Account-management privileges keyed by tenant and immutable role ID.
use crate::kv::{ReadableTable, TableDefinition, WriteTransaction};
use crate::storage::{View, tenant_key};
use crate::types::{Result, storage};

pub(crate) const GRANTS: TableDefinition<&str, u8> =
    TableDefinition::new("account_management_grants_v1");
pub(crate) const OPTIONS: TableDefinition<&str, u8> =
    TableDefinition::new("account_management_options_v1");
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

fn valid_bits() -> u8 {
    u8::MAX
}

pub(crate) fn valid_marker(bits: u8) -> bool {
    bits & !valid_bits() == 0
        && (bits & MANAGE_GRANTS_OPTION == 0 || bits & Privilege::ManageGrants as u8 != 0)
}

fn key(tenant: u64, role: u64) -> String {
    tenant_key(tenant, &format!("{role:016x}"))
}

pub(crate) fn initialize(tx: &WriteTransaction) -> Result<()> {
    tx.open_table(GRANTS).map_err(storage)?;
    Ok(())
}

pub(crate) fn initialize_options(tx: &WriteTransaction) -> Result<()> {
    tx.open_table(OPTIONS).map_err(storage)?;
    Ok(())
}

fn options_present(tx: &WriteTransaction) -> Result<bool> {
    Ok(tx
        .list_tables()
        .map_err(storage)?
        .any(|table| table.name() == OPTIONS.name()))
}

pub(crate) fn validate_options_version(tx: &WriteTransaction) -> Result<()> {
    if !(options_present(tx)?) {
        return Err(storage("invalid account management options version"));
    }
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
    let mut grants = tx.open_table(GRANTS).map_err(storage)?;
    let key = key(tenant, role);
    let old = grants
        .get(key.as_str())
        .map_err(storage)?
        .map_or(0, |v| v.value());
    if !valid_marker(old)
        || (privilege as u8) & !valid_bits() != 0
        || privilege == Privilege::ManageGrantsOption
    {
        return Err(storage("invalid account management privilege"));
    }
    if privilege != Privilege::ManageGrants {
        let mut options = tx.open_table(OPTIONS).map_err(storage)?;
        let current = options
            .get(key.as_str())
            .map_err(storage)?
            .map_or(0, |v| v.value());
        if current & !V24_BITS != 0 || current & !old != 0 {
            return Err(storage("invalid account management option"));
        }
        let next = if grant && with_option {
            current | privilege as u8
        } else {
            current & !(privilege as u8)
        };
        if next == 0 {
            options.remove(key.as_str()).map_err(storage)?;
        } else {
            options.insert(key.as_str(), next).map_err(storage)?;
        }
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

pub(crate) fn can_grant(
    view: &View<'_>,
    tenant: u64,
    role: u64,
    privilege: Privilege,
) -> Result<bool> {
    fn lookup(grants: impl FnOnce() -> Result<bool>) -> Result<bool> {
        grants()
    }
    fn find(
        grants: &impl ReadableTable<&'static str, u8>,
        options: &impl ReadableTable<&'static str, u8>,
        key: &str,
        privilege: Privilege,
    ) -> Result<bool> {
        let granted = grants.get(key).map_err(storage)?.map_or(0, |v| v.value());
        let bits = options.get(key).map_err(storage)?.map_or(0, |v| v.value());
        if !valid_marker(granted) || bits & !V24_BITS != 0 || bits & !granted != 0 {
            return Err(storage("invalid account management option"));
        }
        Ok(bits & privilege as u8 != 0)
    }
    let key = key(tenant, role);
    match view {
        View::Read(tx, _, _) => lookup(|| {
            find(
                &tx.open_table(GRANTS).map_err(storage)?,
                &tx.open_table(OPTIONS).map_err(storage)?,
                &key,
                privilege,
            )
        }),
        View::Write(tx, _, _) => lookup(|| {
            find(
                &tx.open_table(GRANTS).map_err(storage)?,
                &tx.open_table(OPTIONS).map_err(storage)?,
                &key,
                privilege,
            )
        }),
    }
}

pub(crate) fn allows(
    view: &View<'_>,
    tenant: u64,
    role: u64,
    privilege: Privilege,
) -> Result<bool> {
    fn find(
        table: &impl ReadableTable<&'static str, u8>,
        key: &str,
        privilege: Privilege,
    ) -> Result<bool> {
        let bits = table.get(key).map_err(storage)?.map_or(0, |v| v.value());
        if !valid_marker(bits) {
            return Err(storage("invalid account management privilege"));
        }
        Ok(bits & privilege as u8 != 0)
    }
    let key = key(tenant, role);
    match view {
        View::Read(tx, _, _) => find(&tx.open_table(GRANTS).map_err(storage)?, &key, privilege),
        View::Write(tx, _, _) => find(&tx.open_table(GRANTS).map_err(storage)?, &key, privilege),
    }
}

pub(crate) fn remove_role(tx: &WriteTransaction, tenant: u64, role: u64) -> Result<()> {
    tx.open_table(GRANTS)
        .map_err(storage)?
        .remove(key(tenant, role).as_str())
        .map_err(storage)?;
    tx.open_table(OPTIONS)
        .map_err(storage)?
        .remove(key(tenant, role).as_str())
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
    tx.open_table(OPTIONS)
        .map_err(storage)?
        .retain_in(start.as_str()..end.as_str(), |_, _| false)
        .map_err(storage)?;
    Ok(())
}

fn parse_key(raw: &str) -> Result<(u64, u64)> {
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
    if role == 0 || format!("{role:016x}") != role_hex {
        return Err(storage("invalid account management role"));
    }
    Ok((tenant, role))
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
        let (tenant, role) = parse_key(key.value())?;
        let bits = value.value();
        if bits == 0
            || !valid_marker(bits)
            || roles.get(role).map_err(storage)?.map(|v| v.value()) != Some(tenant)
        {
            return Err(storage("invalid account management privilege metadata"));
        }
    }
    let grants = tx.open_table(GRANTS).map_err(storage)?;
    for item in tx
        .open_table(OPTIONS)
        .map_err(storage)?
        .iter()
        .map_err(storage)?
    {
        let (key, value) = item.map_err(storage)?;
        let (tenant, role) = parse_key(key.value())?;
        let bits = value.value();
        let granted = grants
            .get(key.value())
            .map_err(storage)?
            .map_or(0, |v| v.value());
        if bits == 0
            || bits & !V24_BITS != 0
            || bits & !granted != 0
            || roles.get(role).map_err(storage)?.map(|v| v.value()) != Some(tenant)
        {
            return Err(storage("invalid account management option metadata"));
        }
    }
    Ok(())
}
