//! Internal account catalog tables and bootstrap identity access.
//! Kept free of sibling engine dependencies so roles, password policy, and
//! accounts form an acyclic dependency graph.
use super::{Error, FORMAT, Result, TENANTS, WriteTransaction, storage};
use crate::kv::{ReadTransaction, ReadableTable, TableDefinition};
use serde::{Deserialize, Serialize};

pub(super) const ACCOUNTS: TableDefinition<&str, &[u8]> = TableDefinition::new("accounts_v1");
pub(super) const ADMINS: TableDefinition<&str, &[u8]> = TableDefinition::new("account_admins_v1");
pub(super) const USERS: TableDefinition<&str, &[u8]> = TableDefinition::new("users_v1");
pub(super) const BOOTSTRAP: TableDefinition<&str, &[u8]> =
    TableDefinition::new("system_bootstrap_v1");
pub(super) const BOOTSTRAP_UNINITIALIZED: &str = "uninitialized";

pub(super) fn bootstrap_matches(tx: &WriteTransaction, name: &str) -> Result<bool> {
    let table = tx.open_table(BOOTSTRAP).map_err(storage)?;
    if table
        .get(BOOTSTRAP_UNINITIALIZED)
        .map_err(storage)?
        .is_some()
    {
        return Ok(false);
    }
    let raw = table
        .get("name")
        .map_err(storage)?
        .ok_or_else(|| storage("missing bootstrap name"))?;
    let stored = std::str::from_utf8(raw.value()).map_err(storage)?;
    Ok(stored == name)
}

pub(super) fn set_bootstrap_verifier(tx: &WriteTransaction, verifier: &[u8; 20]) -> Result<()> {
    tx.open_table(BOOTSTRAP)
        .map_err(storage)?
        .insert("verifier", verifier.as_slice())
        .map_err(storage)?;
    Ok(())
}

pub(super) fn bootstrap_initialized(tx: &WriteTransaction) -> Result<bool> {
    let table = tx.open_table(BOOTSTRAP).map_err(storage)?;
    Ok(table
        .get(BOOTSTRAP_UNINITIALIZED)
        .map_err(storage)?
        .is_none()
        && table.get("name").map_err(storage)?.is_some())
}
pub(super) const MAX_COMMENT_CHARS: usize = 256;
// The original administrator and framing budget plus worst-case JSON
// escaping of the comment (six bytes per control character).
pub(super) const MAX_ACCOUNT_RECORD: usize = 2048 + 6 * MAX_COMMENT_CHARS;

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct User {
    pub(super) id: u64,
    pub(super) role: String,
    pub(super) role_id: u64,
    pub(super) verifier: [u8; 20],
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) host: Option<String>,
}

pub(super) fn denied() -> Error {
    Error::new(
        20101,
        "HY000",
        "internal error: do not have privilege to execute the statement",
    )
}

#[cfg(test)]
fn role_checkpoint(stage: &str) {
    use std::io::Write;
    if std::env::var("MORS_TEST_ROLE_CRASH").as_deref() == Ok(stage) {
        println!("role-checkpoint:{stage}");
        std::io::stdout().flush().unwrap();
        loop {
            std::thread::park();
        }
    }
}

#[cfg(test)]
pub(super) fn lifecycle_checkpoint(stage: &str) -> Result<()> {
    if std::env::var("MORS_TEST_ROLE_FAIL").as_deref() == Ok(stage) {
        return Err(storage(format!("injected role lifecycle failure: {stage}")));
    }
    role_checkpoint(stage);
    Ok(())
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Account {
    pub(super) tenant: u64,
    pub(super) admin: String,
    #[serde(default)]
    pub(super) created_time: Option<String>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub(super) comment: String,
}

pub(super) fn initialize(tx: &WriteTransaction) -> Result<()> {
    tx.open_table(TENANTS).map_err(storage)?;
    tx.open_table(ACCOUNTS).map_err(storage)?;
    tx.open_table(ADMINS).map_err(storage)?;
    tx.open_table(BOOTSTRAP)
        .map_err(storage)?
        .insert(BOOTSTRAP_UNINITIALIZED, &[1][..])
        .map_err(storage)?;
    tx.open_table(FORMAT)
        .map_err(storage)?
        .insert("last_account_id", 0)
        .map_err(storage)?;
    Ok(())
}

pub(super) fn decode_account(bytes: &[u8]) -> Result<Account> {
    if bytes.len() > MAX_ACCOUNT_RECORD {
        return Err(storage("internal account record exceeds size limit"));
    }
    let account: Account = serde_json::from_slice(bytes).map_err(storage)?;
    if account.comment.chars().count() > MAX_COMMENT_CHARS {
        return Err(storage("internal account comment exceeds size limit"));
    }
    Ok(account)
}

pub(super) fn account_tenant(tx: &ReadTransaction, name: &str) -> Result<Option<u64>> {
    let accounts = tx.open_table(ACCOUNTS).map_err(storage)?;
    accounts
        .get(name)
        .map_err(storage)?
        .map(|value| decode_account(value.value()).map(|account| account.tenant))
        .transpose()
}
