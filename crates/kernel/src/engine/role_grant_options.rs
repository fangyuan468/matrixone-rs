//! Grant options for existing role-to-user and role-to-role memberships.
use super::*;

pub(in crate::engine) const ROLE_OPTIONS: TableDefinition<&str, bool> =
    TableDefinition::new("role_inheritance_grant_options_v1");
pub(in crate::engine) const USER_OPTIONS: TableDefinition<&str, bool> =
    TableDefinition::new("role_membership_grant_options_v1");

fn version(tx: &WriteTransaction) -> Result<u64> {
    Ok(tx
        .open_table(FORMAT)
        .map_err(storage)?
        .get("version")
        .map_err(storage)?
        .map_or(1, |v| v.value()))
}

pub(super) fn initialize(tx: &WriteTransaction) -> Result<()> {
    inheritance::initialize(tx)?;
    crate::database_privileges::initialize_display(tx)?;
    super::super::bootstrap::prepare_v18(tx)?;
    crate::table_privileges::initialize(tx)?;
    crate::account_privileges::initialize(tx)?;
    tx.open_table(ROLE_OPTIONS).map_err(storage)?;
    tx.open_table(USER_OPTIONS).map_err(storage)?;
    let mut format = tx.open_table(FORMAT).map_err(storage)?;
    let current = format
        .get("version")
        .map_err(storage)?
        .map_or(1, |v| v.value());
    format.insert("version", current.max(21)).map_err(storage)?;
    Ok(())
}

pub(super) fn set(
    tx: &WriteTransaction,
    tenant: u64,
    grantee: u64,
    role: u64,
    is_role: bool,
    option: bool,
) -> Result<()> {
    if version(tx)? < 21 {
        debug_assert!(!option);
        return Ok(());
    }
    let table = if is_role { ROLE_OPTIONS } else { USER_OPTIONS };
    let mut options = tx.open_table(table).map_err(storage)?;
    let key = membership_key(tenant, grantee, role);
    if option {
        options.insert(key.as_str(), true).map_err(storage)?;
    } else {
        options.remove(key.as_str()).map_err(storage)?;
    }
    Ok(())
}

pub(super) fn direct(tx: &WriteTransaction, tenant: u64, user: u64, role: u64) -> Result<bool> {
    let options = tx.open_table(USER_OPTIONS).map_err(storage)?;
    let key = membership_key(tenant, user, role);
    Ok(options
        .get(key.as_str())
        .map_err(storage)?
        .is_some_and(|v| v.value()))
}

fn tenant_range(tenant: u64) -> (String, String) {
    if tenant == 0 {
        ("0".to_owned(), "g".to_owned())
    } else {
        (tenant_key(tenant, ""), format!("\x01{tenant:016x}0"))
    }
}

pub(super) fn remove_role(tx: &WriteTransaction, tenant: u64, role: u64) -> Result<()> {
    if version(tx)? < 21 {
        return Ok(());
    }
    let (start, end) = tenant_range(tenant);
    let prefix = tenant_key(tenant, &format!("{role:016x}/"));
    let suffix = format!("/{role:016x}");
    tx.open_table(ROLE_OPTIONS)
        .map_err(storage)?
        .retain_in(start.as_str()..end.as_str(), |key, _| {
            !key.starts_with(&prefix) && !key.ends_with(&suffix)
        })
        .map_err(storage)?;
    tx.open_table(USER_OPTIONS)
        .map_err(storage)?
        .retain_in(start.as_str()..end.as_str(), |key, _| {
            !key.ends_with(&suffix)
        })
        .map_err(storage)?;
    Ok(())
}

pub(super) fn remove_user(tx: &WriteTransaction, tenant: u64, user: u64) -> Result<()> {
    if version(tx)? < 21 {
        return Ok(());
    }
    let prefix = tenant_key(tenant, &format!("{user:016x}/"));
    let end = tenant_key(tenant, &format!("{user:016x}0"));
    tx.open_table(USER_OPTIONS)
        .map_err(storage)?
        .retain_in(prefix.as_str()..end.as_str(), |_, _| false)
        .map_err(storage)?;
    Ok(())
}

pub(super) fn remove_tenant(tx: &WriteTransaction, tenant: u64, cancel: &AtomicBool) -> Result<()> {
    let (start, end) = tenant_range(tenant);
    for table in [ROLE_OPTIONS, USER_OPTIONS] {
        tx.open_table(table)
            .map_err(storage)?
            .retain_in(start.as_str()..end.as_str(), |_, _| {
                cancel.load(Ordering::Acquire)
            })
            .map_err(storage)?;
        check_cancel(cancel)?;
    }
    Ok(())
}

pub(super) fn table_present(tables: &[String]) -> bool {
    [ROLE_OPTIONS.name(), USER_OPTIONS.name()]
        .iter()
        .all(|name| tables.iter().any(|table| table == name))
}

pub(super) fn any_table_present(tables: &[String]) -> bool {
    [ROLE_OPTIONS.name(), USER_OPTIONS.name()]
        .iter()
        .any(|name| tables.iter().any(|table| table == name))
}

pub(super) fn validate(tx: &WriteTransaction) -> Result<()> {
    let members = tx.open_table(MEMBERSHIPS).map_err(storage)?;
    let edges = tx.open_table(inheritance::EDGES).map_err(storage)?;
    for entry in tx
        .open_table(USER_OPTIONS)
        .map_err(storage)?
        .iter()
        .map_err(storage)?
    {
        let (key, value) = entry.map_err(storage)?;
        parse_membership_key(key.value())?;
        if !value.value()
            || members
                .get(key.value())
                .map_err(storage)?
                .map(|v| v.value())
                != Some(true)
        {
            return Err(storage("invalid user role grant option"));
        }
    }
    for entry in tx
        .open_table(ROLE_OPTIONS)
        .map_err(storage)?
        .iter()
        .map_err(storage)?
    {
        let (key, value) = entry.map_err(storage)?;
        parse_membership_key(key.value())?;
        if !value.value() || edges.get(key.value()).map_err(storage)?.is_none() {
            return Err(storage("invalid role inheritance grant option"));
        }
    }
    Ok(())
}
