//! Permanent user locks shared by all three authentication paths.
use super::*;
use crate::kv::{ReadTransaction, TableDefinition};

pub(super) const LOCKS: TableDefinition<&str, u8> = TableDefinition::new("user_locks_v1");
pub(super) const BOOTSTRAP: &str = "b";

pub(super) fn initialize(tx: &WriteTransaction) -> Result<()> {
    tx.open_table(LOCKS).map_err(storage)?;
    Ok(())
}

pub(super) fn user_key(tenant: u64, name: &str) -> String {
    format!("u{tenant:016x}/{name}")
}

fn check(tx: &ReadTransaction, key: &str) -> Result<()> {
    match tx
        .open_table(LOCKS)
        .map_err(storage)?
        .get(key)
        .map_err(storage)?
        .map(|v| v.value())
    {
        None => Ok(()),
        Some(1) => Err(Error::new(
            20101,
            "HY000",
            "internal error: user is locked, please ask the administrator to unlock",
        )),
        Some(_) => Err(storage("invalid user lock metadata")),
    }
}

pub(super) fn check_bootstrap(tx: &ReadTransaction) -> Result<()> {
    check(tx, BOOTSTRAP)
}

pub(super) fn check_user(tx: &ReadTransaction, tenant: u64, name: &str) -> Result<()> {
    check(tx, &user_key(tenant, name))
}

pub(super) fn set(
    tx: &WriteTransaction,
    tenant: u64,
    name: &str,
    bootstrap: bool,
    locked: bool,
) -> Result<()> {
    let key = if bootstrap {
        BOOTSTRAP.to_owned()
    } else {
        user_key(tenant, name)
    };
    let mut table = tx.open_table(LOCKS).map_err(storage)?;
    if locked {
        table.insert(key.as_str(), 1).map_err(storage)?;
    } else {
        table.remove(key.as_str()).map_err(storage)?;
    }
    Ok(())
}

pub(super) fn remove_user(tx: &WriteTransaction, tenant: u64, name: &str) -> Result<()> {
    tx.open_table(LOCKS)
        .map_err(storage)?
        .remove(user_key(tenant, name).as_str())
        .map_err(storage)?;
    Ok(())
}

pub(super) fn remove_tenant(tx: &WriteTransaction, tenant: u64, cancel: &AtomicBool) -> Result<()> {
    let start = format!("u{tenant:016x}/");
    let end = format!("u{tenant:016x}0");
    tx.open_table(LOCKS)
        .map_err(storage)?
        .retain_in(start.as_str()..end.as_str(), |_, _| {
            cancel.load(Ordering::Acquire)
        })
        .map_err(storage)?;
    check_cancel(cancel)?;
    Ok(())
}

pub(super) fn validate(tx: &WriteTransaction) -> Result<()> {
    let present = tx
        .list_tables()
        .map_err(storage)?
        .any(|t| t.name() == LOCKS.name());
    if !present {
        return Err(storage("missing or unexpected user lock metadata"));
    }
    let locks = tx.open_table(LOCKS).map_err(storage)?;
    let users = tx.open_table(account_tables::USERS).map_err(storage)?;
    let admins = tx.open_table(account_tables::ADMINS).map_err(storage)?;
    for entry in locks.iter().map_err(storage)? {
        let (key, marker) = entry.map_err(storage)?;
        let key = key.value();
        if marker.value() != 1 {
            return Err(storage("invalid user lock metadata"));
        }
        if key == BOOTSTRAP {
            if !account_tables::bootstrap_initialized(tx)? {
                return Err(storage("orphan bootstrap lock"));
            }
            continue;
        }
        let bytes = key.as_bytes();
        if bytes.len() < 19
            || bytes[0] != b'u'
            || bytes[17] != b'/'
            || !bytes[1..17].iter().all(u8::is_ascii_hexdigit)
        {
            return Err(storage("invalid user lock key"));
        }
        let tenant = u64::from_str_radix(&key[1..17], 16).map_err(storage)?;
        let name = &key[18..];
        if name.is_empty() || user_key(tenant, name) != key {
            return Err(storage("invalid user lock key"));
        }
        let identity = tenant_key(tenant, name);
        if users.get(identity.as_str()).map_err(storage)?.is_none()
            && admins.get(identity.as_str()).map_err(storage)?.is_none()
        {
            return Err(storage("orphan user lock"));
        }
    }
    Ok(())
}
