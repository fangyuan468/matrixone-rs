//! Persistent branch edges shared by the branch and protected DDL owners.
use crate::kv::TableDefinition;
#[cfg(feature = "rocks-sql")]
use crate::kv::{ReadableTable, TableHandle, WriteTransaction};
#[cfg(feature = "rocks-sql")]
use crate::types::{Result, storage};
use serde::{Deserialize, Serialize};

pub(crate) const BRANCHES: TableDefinition<u64, &[u8]> = TableDefinition::new("data_branches_v1");

// The v81 edge is extended by v83's clone order. Version-specific presence
// and lineage checks remain part of the branch catalog validation.
#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Branch {
    pub(crate) tenant: u64,
    pub(crate) parent: u64,
    pub(crate) child: u64,
    pub(crate) created_time: String,
    pub(crate) protection_id: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) clone_order: Option<u64>,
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_legacy_and_ordered_edges_without_ignoring_unknown_fields() {
        let old = r#"{"tenant":0,"parent":101,"child":102,"created_time":"2026-11-26 00:00:00","protection_id":103}"#;
        let legacy: Branch = serde_json::from_str(old).unwrap();
        assert_eq!(legacy.clone_order, None);
        assert_eq!(serde_json::to_string(&legacy).unwrap(), old);
        let new = old.replace('}', ",\"clone_order\":101}");
        let ordered: Branch = serde_json::from_str(&new).unwrap();
        assert_eq!(ordered.clone_order, Some(101));
        assert_eq!(serde_json::to_string(&ordered).unwrap(), new);
        let unknown = old.replace('}', ",\"unexpected\":1}");
        assert!(serde_json::from_str::<Branch>(&unknown).is_err());
    }
}
