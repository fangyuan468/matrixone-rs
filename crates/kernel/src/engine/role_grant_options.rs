//! Options and rewrite timestamps for user and inherited role memberships.
use super::*;
use std::time::{SystemTime, UNIX_EPOCH};

pub(super) const GRANT_TIMES: TableDefinition<&str, u64> =
    TableDefinition::new("role_rewrite_grant_times_v1");

pub(in crate::engine) const ROLE_OPTIONS: TableDefinition<&str, bool> =
    TableDefinition::new("role_inheritance_grant_options_v1");
pub(in crate::engine) const USER_OPTIONS: TableDefinition<&str, bool> =
    TableDefinition::new("role_membership_grant_options_v1");

pub(super) fn initialize(tx: &WriteTransaction) -> Result<()> {
    tx.open_table(GRANT_TIMES).map_err(storage)?;
    tx.open_table(ROLE_OPTIONS).map_err(storage)?;
    tx.open_table(USER_OPTIONS).map_err(storage)?;
    Ok(())
}

/// Compare the prior membership and grant option before either is changed.
/// Re-granting an identical option must preserve rewrite order.
pub(super) fn update_time(
    tx: &WriteTransaction,
    key: &str,
    options: TableDefinition<&'static str, bool>,
    active: bool,
    granted: bool,
    option: bool,
) -> Result<()> {
    let mut times = tx.open_table(GRANT_TIMES).map_err(storage)?;
    if !granted {
        times.remove(key).map_err(storage)?;
        return Ok(());
    }
    let previous_option = tx
        .open_table(options)
        .map_err(storage)?
        .get(key)
        .map_err(storage)?
        .is_some_and(|value| value.value());
    let missing = times.get(key).map_err(storage)?.is_none();
    if !active || previous_option != option || missing {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(|_| storage("role grant clock is before UNIX epoch"))?
            .as_secs();
        times.insert(key, now).map_err(storage)?;
    }
    Ok(())
}

pub(super) fn set(
    tx: &WriteTransaction,
    key: &str,
    table: TableDefinition<&'static str, bool>,
    option: bool,
) -> Result<()> {
    let mut options = tx.open_table(table).map_err(storage)?;
    if option {
        options.insert(key, true).map_err(storage)?;
    } else {
        options.remove(key).map_err(storage)?;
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

pub(super) fn remove_times(
    tx: &WriteTransaction,
    tenant: u64,
    grantee: Option<u64>,
    role: Option<u64>,
) -> Result<()> {
    let (start, end) = tenant_range(tenant);
    let prefix = grantee.map(|id| tenant_key(tenant, &format!("{id:016x}/")));
    let suffix = role.map(|id| format!("/{id:016x}"));
    tx.open_table(GRANT_TIMES)
        .map_err(storage)?
        .retain_in(start.as_str()..end.as_str(), |key, _| {
            !(prefix.as_ref().is_none_or(|value| key.starts_with(value))
                && suffix.as_ref().is_none_or(|value| key.ends_with(value)))
        })
        .map_err(storage)?;
    Ok(())
}

pub(super) fn remove_role(tx: &WriteTransaction, tenant: u64, role: u64) -> Result<()> {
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
    remove_times(tx, tenant, Some(role), None)
}

pub(super) fn remove_user(tx: &WriteTransaction, tenant: u64, user: u64) -> Result<()> {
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
    tx.open_table(GRANT_TIMES)
        .map_err(storage)?
        .retain_in(start.as_str()..end.as_str(), |_, _| {
            cancel.load(Ordering::Acquire)
        })
        .map_err(storage)?;
    check_cancel(cancel)
}

pub(super) fn table_present(tables: &[String]) -> bool {
    [ROLE_OPTIONS.name(), USER_OPTIONS.name(), GRANT_TIMES.name()]
        .iter()
        .all(|name| tables.iter().any(|table| table == name))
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

pub(super) fn validate_times(
    tx: &WriteTransaction,
    role_ids: &impl ReadableTable<u64, u64>,
    user_ids: &impl ReadableTable<u64, u64>,
    admins: &impl ReadableTable<&'static str, &'static [u8]>,
) -> Result<()> {
    let times = tx.open_table(GRANT_TIMES).map_err(storage)?;
    let memberships = tx.open_table(MEMBERSHIPS).map_err(storage)?;
    let edges = tx.open_table(EDGES).map_err(storage)?;
    for entry in times.iter().map_err(storage)? {
        let (key, _) = entry.map_err(storage)?;
        let (tenant, grantee, role) = parse_membership_key(key.value())?;
        let account_admin_grant =
            grantee == ACCOUNT_ADMIN_MEMBERSHIP_ID && account_admin_exists(admins, tenant)?;
        let user_grant = (account_admin_grant
            || user_ids.get(grantee).map_err(storage)?.map(|v| v.value()) == Some(tenant))
            && memberships
                .get(key.value())
                .map_err(storage)?
                .is_some_and(|value| value.value());
        let role_grant = role_ids.get(grantee).map_err(storage)?.map(|v| v.value()) == Some(tenant)
            && edges.get(key.value()).map_err(storage)?.is_some();
        if role_ids.get(role).map_err(storage)?.map(|v| v.value()) != Some(tenant)
            || (!user_grant && !role_grant)
        {
            return Err(storage("invalid role rewrite grant time metadata"));
        }
    }
    for entry in memberships.iter().map_err(storage)? {
        let (key, active) = entry.map_err(storage)?;
        if active.value() && times.get(key.value()).map_err(storage)?.is_none() {
            return Err(storage("missing user role rewrite grant time"));
        }
    }
    for entry in edges.iter().map_err(storage)? {
        let (key, _) = entry.map_err(storage)?;
        if times.get(key.value()).map_err(storage)?.is_none() {
            return Err(storage("missing inherited role rewrite grant time"));
        }
    }
    Ok(())
}
