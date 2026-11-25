//! Persistent identity edges shared by branch and protected DDL owners.
use crate::kv::TableDefinition;
#[cfg(feature = "rocks-sql")]
use crate::kv::{ReadableTable, TableHandle, WriteTransaction};
#[cfg(feature = "rocks-sql")]
use crate::types::{Result, storage};
use serde::{Deserialize, Serialize};

pub(crate) const BRANCHES: TableDefinition<u64, &[u8]> = TableDefinition::new("data_branches_v1");

// Format v81 is owned by the branch implementation. Keep its strict decoder.
#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Branch {
    pub(crate) tenant: u64,
    pub(crate) parent: u64,
    pub(crate) child: u64,
    pub(crate) created_time: String,
    pub(crate) protection_id: u64,
}

/// New PITR table identities cannot preserve a live branch edge.
#[cfg(feature = "rocks-sql")]
pub(crate) fn reject_history_drop_with_branch(
    tx: &WriteTransaction,
    tenant: u64,
    id: u64,
) -> Result<()> {
    if !tx
        .list_tables()
        .map_err(storage)?
        .any(|t| t.name() == BRANCHES.name())
    {
        return Ok(());
    }
    for (count, item) in tx
        .open_table(BRANCHES)
        .map_err(storage)?
        .iter()
        .map_err(storage)?
        .enumerate()
    {
        if count >= 100_000 {
            return Err(crate::types::Error::resource(
                "branch metadata scan exceeds budget",
            ));
        }
        let (_, bytes) = item.map_err(storage)?;
        let branch: Branch = serde_json::from_slice(bytes.value()).map_err(storage)?;
        if branch.tenant == tenant && (branch.parent == id || branch.child == id) {
            return Err(crate::types::Error::unsupported(
                "PITR cannot drop a table referenced by a data branch",
            ));
        }
    }
    Ok(())
}
