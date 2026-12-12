//! Transactional password reuse history, isolated from SQL catalog projections.
use super::*;
use crate::kv::TableDefinition;
use crate::password_policy::Policy;
use serde::{Deserialize, Serialize};
use std::time::{SystemTime, UNIX_EPOCH};

pub(super) const HISTORY: TableDefinition<&str, &[u8]> =
    TableDefinition::new("password_history_v1");
const MAX_RECORDS: usize = 4096;
const MAX_BYTES: usize = 1024 * 1024;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Record {
    at: u64,
    verifier: [u8; 20],
}

pub(super) fn initialize(tx: &WriteTransaction) -> Result<()> {
    tx.open_table(HISTORY).map_err(storage)?;
    Ok(())
}

fn key(tenant: u64, user: &str, bootstrap: bool) -> String {
    if bootstrap {
        user_locks::BOOTSTRAP.to_owned()
    } else {
        user_locks::user_key(tenant, user)
    }
}

fn decode(bytes: &[u8]) -> Result<Vec<Record>> {
    if bytes.len() > MAX_BYTES {
        return Err(storage("password history exceeds local-alpha budget"));
    }
    let records: Vec<Record> = serde_json::from_slice(bytes).map_err(storage)?;
    if records.is_empty() || records.len() > MAX_RECORDS || records.iter().any(|r| r.at == 0) {
        return Err(storage("invalid password history metadata"));
    }
    Ok(records)
}

fn reject(period: bool) -> Error {
    Error::new(
        20301,
        "HY000",
        format!(
            "invalid input: The password has been used before, please change another one{}",
            if period { "." } else { "" }
        ),
    )
}

pub(super) fn change(
    tx: &WriteTransaction,
    tenant: u64,
    user: &str,
    bootstrap: bool,
    verifier: [u8; 20],
    policy: Policy,
    creating: bool,
) -> Result<()> {
    let (count, days) = (policy.0[10], policy.0[11]);
    if count == 0 && days == 0 {
        return Ok(());
    }
    // MO exempts these usernames on ALTER, regardless of their tenant.
    if !creating && (user.eq_ignore_ascii_case("root") || user.eq_ignore_ascii_case("dump")) {
        return Ok(());
    }
    let timestamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(storage)?;
    let now = timestamp.as_secs();
    if now == 0 {
        return Err(storage("invalid password history clock"));
    }
    let identity = key(tenant, user, bootstrap);
    let mut table = tx.open_table(HISTORY).map_err(storage)?;
    let old = table
        .get(identity.as_str())
        .map_err(storage)?
        .map(|v| decode(v.value()))
        .transpose()?;
    if creating && old.is_some() {
        return Err(storage("orphan password history"));
    }
    let mut records = old.unwrap_or_default();
    if !creating {
        if records
            .iter()
            .rev()
            .take(count.min(MAX_RECORDS as u64) as usize)
            .any(|record| record.verifier == verifier)
        {
            return Err(reject(true));
        }
        let interval = days.saturating_mul(86_400);
        if days > 0
            && records.iter().any(|record| {
                record.verifier == verifier && now.saturating_sub(record.at) < interval
            })
        {
            return Err(reject(false));
        }
        let can_delete = records
            .len()
            .saturating_add(1)
            .saturating_sub(usize::try_from(count).unwrap_or(usize::MAX));
        let expired = records
            .iter()
            .take(can_delete)
            .take_while(|record| {
                let expiry = record.at.saturating_add(interval);
                expiry < now || (expiry == now && timestamp.subsec_nanos() > 0)
            })
            .count();
        records.drain(..expired);
    }
    if records.len() >= MAX_RECORDS {
        return Err(Error::resource(
            "password history exceeds local-alpha budget",
        ));
    }
    records.push(Record { at: now, verifier });
    let bytes = serde_json::to_vec(&records).map_err(storage)?;
    if bytes.len() > MAX_BYTES {
        return Err(Error::resource(
            "password history exceeds local-alpha budget",
        ));
    }
    table
        .insert(identity.as_str(), bytes.as_slice())
        .map_err(storage)?;
    Ok(())
}

pub(super) fn remove_user(
    tx: &WriteTransaction,
    version: u64,
    tenant: u64,
    user: &str,
) -> Result<()> {
    if version >= 39 {
        tx.open_table(HISTORY)
            .map_err(storage)?
            .remove(key(tenant, user, false).as_str())
            .map_err(storage)?;
    }
    Ok(())
}

pub(super) fn remove_tenant(tx: &WriteTransaction, tenant: u64, cancel: &AtomicBool) -> Result<()> {
    let version = tx
        .open_table(FORMAT)
        .map_err(storage)?
        .get("version")
        .map_err(storage)?
        .map_or(1, |v| v.value());
    if version >= 39 {
        let start = format!("u{tenant:016x}/");
        let end = format!("u{tenant:016x}0");
        tx.open_table(HISTORY)
            .map_err(storage)?
            .retain_in(start.as_str()..end.as_str(), |_, _| {
                cancel.load(Ordering::Acquire)
            })
            .map_err(storage)?;
        check_cancel(cancel)?;
    }
    Ok(())
}

pub(super) fn validate(tx: &WriteTransaction, version: u64) -> Result<()> {
    let present = tx
        .list_tables()
        .map_err(storage)?
        .any(|t| t.name() == HISTORY.name());
    if present != (version >= 39) {
        return Err(storage("missing or unexpected password history metadata"));
    }
    if !present {
        return Ok(());
    }
    let history = tx.open_table(HISTORY).map_err(storage)?;
    let users = tx.open_table(roles::USERS).map_err(storage)?;
    let admins = tx.open_table(accounts::ADMINS).map_err(storage)?;
    for item in history.iter().map_err(storage)? {
        let (stored, value) = item.map_err(storage)?;
        decode(value.value())?;
        let stored = stored.value();
        if stored == user_locks::BOOTSTRAP {
            if !bootstrap::initialized(tx)? {
                return Err(storage("orphan bootstrap password history"));
            }
            continue;
        }
        let bytes = stored.as_bytes();
        if bytes.len() < 19
            || bytes[0] != b'u'
            || bytes[17] != b'/'
            || !bytes[1..17].iter().all(u8::is_ascii_hexdigit)
        {
            return Err(storage("invalid password history key"));
        }
        let tenant = u64::from_str_radix(&stored[1..17], 16).map_err(storage)?;
        let user = &stored[18..];
        if user.is_empty() || key(tenant, user, false) != stored {
            return Err(storage("invalid password history key"));
        }
        let identity = tenant_key(tenant, user);
        if users.get(identity.as_str()).map_err(storage)?.is_none()
            && admins.get(identity.as_str()).map_err(storage)?.is_none()
        {
            return Err(storage("orphan password history"));
        }
    }
    Ok(())
}
