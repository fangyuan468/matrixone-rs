//! Transaction-local persistent identities for databases, relations and indexes.
use crate::kv::{ReadableTable, WriteTransaction};
use crate::storage::{CATALOG, DATABASE_IDS, DATABASES, FORMAT};
use crate::types::{Result, Schema, storage};
use std::collections::BTreeSet;

const FIRST_USER_ID: u64 = 100;
const RELATION_HIGH_WATER: &str = "last_relation_id";
const INDEX_HIGH_WATER: &str = "last_index_id";

fn allocate(tx: &WriteTransaction, counter: &str) -> Result<u64> {
    let mut format = tx.open_table(FORMAT).map_err(storage)?;
    let last = format
        .get(counter)
        .map_err(storage)?
        .map_or(FIRST_USER_ID, |value| value.value());
    let next = last
        .checked_add(1)
        .ok_or_else(|| crate::types::Error::resource("persistent object IDs exhausted"))?;
    format.insert(counter, next).map_err(storage)?;
    Ok(next)
}

/// Reserve an ordering point in the same single-writer transaction as a clone.
pub(crate) fn reserve_snapshot_order(tx: &WriteTransaction) -> Result<u64> {
    allocate(tx, RELATION_HIGH_WATER)
}

pub(crate) fn database_id(tx: &WriteTransaction, key: &str) -> Result<u64> {
    tx.open_table(DATABASE_IDS)
        .map_err(storage)?
        .get(key)
        .map_err(storage)?
        .map(|value| value.value())
        .ok_or_else(|| storage("missing persistent database identity"))
}

fn ensure_database_id(tx: &WriteTransaction, key: &str) -> Result<u64> {
    if let Some(id) = tx
        .open_table(DATABASE_IDS)
        .map_err(storage)?
        .get(key)
        .map_err(storage)?
        .map(|value| value.value())
    {
        return Ok(id);
    }
    let id = allocate(tx, RELATION_HIGH_WATER)?;
    tx.open_table(DATABASE_IDS)
        .map_err(storage)?
        .insert(key, id)
        .map_err(storage)?;
    Ok(id)
}

/// Insert the existing database marker and its identity in the same transaction.
pub(crate) fn create_database(tx: &WriteTransaction, key: &str) -> Result<u64> {
    tx.open_table(DATABASES)
        .map_err(storage)?
        .insert(key, 1)
        .map_err(storage)?;
    ensure_database_id(tx, key)
}

pub(crate) fn remove_database(tx: &WriteTransaction, key: &str) -> Result<()> {
    tx.open_table(DATABASE_IDS)
        .map_err(storage)?
        .remove(key)
        .map_err(storage)?;
    Ok(())
}

pub(crate) fn remove_database_range(tx: &WriteTransaction, start: &str, end: &str) -> Result<()> {
    tx.open_table(DATABASE_IDS)
        .map_err(storage)?
        .retain_in(start..end, |_, _| false)
        .map_err(storage)?;
    Ok(())
}

/// Fill only missing identities. Existing IDs survive ALTER, restart and rollback.
pub(crate) fn initialize_schema(
    tx: &WriteTransaction,
    database_key: &str,
    schema: &mut Schema,
) -> Result<()> {
    let database_id = database_id(tx, database_key)?;
    if schema.database_id.is_some_and(|id| id != database_id) {
        return Err(storage("relation database identity mismatch"));
    }
    schema.database_id = Some(database_id);
    if schema.id.is_none() {
        schema.id = Some(allocate(tx, RELATION_HIGH_WATER)?);
    }
    if schema.primary.is_empty() {
        schema.primary_id = None;
    } else if schema.primary_id.is_none() {
        schema.primary_id = Some(allocate(tx, INDEX_HIGH_WATER)?);
    }
    for index in &mut schema.indexes {
        if index.id.is_none() {
            index.id = Some(allocate(tx, INDEX_HIGH_WATER)?);
        }
        if index.is_ivfflat() && index.ivfflat_catalog_ids.is_none() {
            index.ivfflat_catalog_ids = Some([
                allocate(tx, INDEX_HIGH_WATER)?,
                allocate(tx, INDEX_HIGH_WATER)?,
            ]);
        }
    }
    Ok(())
}

/// Backfill pre-ID catalogs without changing row keys, types or the format gate.
pub(crate) fn migrate(tx: &WriteTransaction) -> Result<()> {
    tx.open_table(DATABASE_IDS).map_err(storage)?;
    let databases = tx
        .open_table(DATABASES)
        .map_err(storage)?
        .iter()
        .map_err(storage)?
        .map(|entry| {
            let (key, marker) = entry.map_err(storage)?;
            if marker.value() != 1 {
                return Err(storage("invalid database catalog marker"));
            }
            Ok(key.value().to_owned())
        })
        .collect::<Result<Vec<_>>>()?;
    let mut relations = BTreeSet::new();
    let mut indexes = BTreeSet::new();
    let mut relation_high_water = FIRST_USER_ID;
    let mut index_high_water = FIRST_USER_ID;
    for key in &databases {
        let id = tx
            .open_table(DATABASE_IDS)
            .map_err(storage)?
            .get(key.as_str())
            .map_err(storage)?
            .map(|value| value.value());
        if let Some(id) = id {
            if id <= FIRST_USER_ID || !relations.insert(id) {
                return Err(storage("invalid or duplicate persistent database identity"));
            }
            relation_high_water = relation_high_water.max(id);
        }
    }
    let mut catalog_rows = Vec::new();
    for entry in tx
        .open_table(CATALOG)
        .map_err(storage)?
        .iter()
        .map_err(storage)?
    {
        let (key, value) = entry.map_err(storage)?;
        let schema: Schema = serde_json::from_slice(value.value()).map_err(storage)?;
        if let Some(id) = schema.id {
            if id <= FIRST_USER_ID || !relations.insert(id) {
                return Err(storage("invalid or duplicate persistent relation identity"));
            }
            relation_high_water = relation_high_water.max(id);
        }
        if let Some(id) = schema.primary_id {
            if schema.primary.is_empty() || id <= FIRST_USER_ID || !indexes.insert(id) {
                return Err(storage(
                    "invalid or duplicate persistent primary index identity",
                ));
            }
            index_high_water = index_high_water.max(id);
        }
        for index in &schema.indexes {
            if let Some(id) = index.id {
                if id <= FIRST_USER_ID || !indexes.insert(id) {
                    return Err(storage("invalid or duplicate persistent index identity"));
                }
                index_high_water = index_high_water.max(id);
            }
            if let Some(ids) = index.ivfflat_catalog_ids {
                for id in ids {
                    if !index.is_ivfflat() || id <= FIRST_USER_ID || !indexes.insert(id) {
                        return Err(storage("invalid or duplicate IVFFLAT catalog identity"));
                    }
                    index_high_water = index_high_water.max(id);
                }
            }
        }
        catalog_rows.push((key.value().to_owned(), schema));
    }
    {
        let mut format = tx.open_table(FORMAT).map_err(storage)?;
        for (counter, minimum) in [
            (RELATION_HIGH_WATER, relation_high_water),
            (INDEX_HIGH_WATER, index_high_water),
        ] {
            let current = format
                .get(counter)
                .map_err(storage)?
                .map_or(FIRST_USER_ID, |value| value.value());
            if current < minimum {
                return Err(storage("persistent object ID high-water mark is too small"));
            }
            format.insert(counter, current).map_err(storage)?;
        }
    }
    for key in databases {
        ensure_database_id(tx, &key)?;
    }
    for (key, mut schema) in catalog_rows {
        let original = serde_json::to_vec(&schema).map_err(storage)?;
        let (database, _) = key
            .split_once('.')
            .ok_or_else(|| storage("invalid relation catalog key"))?;
        initialize_schema(tx, database, &mut schema)?;
        let updated = serde_json::to_vec(&schema).map_err(storage)?;
        if updated != original {
            tx.open_table(CATALOG)
                .map_err(storage)?
                .insert(key.as_str(), updated.as_slice())
                .map_err(storage)?;
        }
    }
    Ok(())
}
