//! Transaction-local persistent identities for databases, relations and indexes.
#[cfg(test)]
use crate::kv::Database;
use crate::kv::{ReadableTable, WriteTransaction};
use crate::storage::{CATALOG, DATABASE_CREATE_SQL, DATABASE_IDS, DATABASES, FORMAT};
use crate::types::{Result, Schema, storage};
use std::collections::BTreeSet;
use std::ops::RangeInclusive;

const FIRST_USER_ID: u64 = 100;
const RELATION_HIGH_WATER: &str = "last_relation_id";
const INDEX_HIGH_WATER: &str = "last_index_id";
/// Separate persistent namespaces; transaction and maintenance task IDs share
/// one namespace because both may address private fragments.
#[derive(Clone, Copy)]
pub(crate) enum ColumnIdKind {
    Row,
    Block,
    Transaction,
    #[cfg(test)]
    Generation,
}

#[cfg(test)]
pub(crate) fn reserve_column_ids(
    db: &Database,
    kind: ColumnIdKind,
    count: u64,
) -> Result<RangeInclusive<u64>> {
    let tx = db.begin_write().map_err(storage)?;
    reserve_column_ids_in(&tx, kind, count)
}

/// Reserves durable identities while retaining the caller's existing lease.
/// Reservations survive business rollback; an uncertain sync requires reopen.
pub(crate) fn reserve_column_ids_in(
    tx: &WriteTransaction,
    kind: ColumnIdKind,
    count: u64,
) -> Result<RangeInclusive<u64>> {
    reserve_column_id_range(tx, kind, count, count)
}

pub(crate) fn reserve_column_id_range(
    tx: &WriteTransaction,
    kind: ColumnIdKind,
    count: u64,
    preferred: u64,
) -> Result<RangeInclusive<u64>> {
    let index = match kind {
        ColumnIdKind::Row => 0,
        ColumnIdKind::Block => 1,
        ColumnIdKind::Transaction => 2,
        #[cfg(test)]
        ColumnIdKind::Generation => 3,
    };
    tx.column_reserve_ids_up_to(index, count, preferred)
        .map_err(|error| {
            if error.kind() == std::io::ErrorKind::OutOfMemory {
                crate::types::Error::resource("column identities exhausted")
            } else {
                storage(error)
            }
        })
}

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

pub(crate) fn record_database_sql(tx: &WriteTransaction, id: u64, sql: &str) -> Result<()> {
    tx.enable_database_create_sql().map_err(storage)?;
    tx.open_table(DATABASE_CREATE_SQL)
        .map_err(storage)?
        .insert(id, sql)
        .map_err(storage)?;
    Ok(())
}

pub(crate) fn database_create_sql(tx: &WriteTransaction, key: &str) -> Result<Option<String>> {
    let id = database_id(tx, key)?;
    Ok(tx
        .open_table(DATABASE_CREATE_SQL)
        .map_err(storage)?
        .get(id)
        .map_err(storage)?
        .map(|value| value.value().to_owned()))
}

pub(crate) fn remove_database(tx: &WriteTransaction, key: &str) -> Result<()> {
    if let Some(id) = tx
        .open_table(DATABASE_IDS)
        .map_err(storage)?
        .remove(key)
        .map_err(storage)?
    {
        tx.open_table(DATABASE_CREATE_SQL)
            .map_err(storage)?
            .remove(id.value())
            .map_err(storage)?;
    }
    Ok(())
}

pub(crate) fn remove_database_range(tx: &WriteTransaction, start: &str, end: &str) -> Result<()> {
    let mut ids = tx.open_table(DATABASE_IDS).map_err(storage)?;
    let mut sources = tx.open_table(DATABASE_CREATE_SQL).map_err(storage)?;
    for entry in ids.range(start..end).map_err(storage)? {
        let (_, id) = entry.map_err(storage)?;
        sources.remove(id.value()).map_err(storage)?;
    }
    ids.retain_in(start..end, |_, _| false).map_err(storage)?;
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

/// Reject a current-format catalog whose identities are missing or inconsistent.
/// This check never assigns IDs or rewrites the high-water marks.
pub(crate) fn validate_identities(tx: &WriteTransaction) -> Result<()> {
    let tables = tx
        .list_tables()
        .map_err(storage)?
        .map(|table| table.name().to_owned())
        .collect::<BTreeSet<_>>();
    if !tables.contains(DATABASES.name()) || !tables.contains(CATALOG.name()) {
        return Err(storage("missing database or relation catalog"));
    }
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
    let ids_present = tables.contains(DATABASE_IDS.name());
    if !databases.is_empty() && !ids_present {
        return Err(storage("missing persistent database identity"));
    }
    let mut relations = BTreeSet::new();
    let mut indexes = BTreeSet::new();
    let mut relation_high_water = FIRST_USER_ID;
    let mut index_high_water = FIRST_USER_ID;
    let mut database_ids = BTreeSet::new();
    if ids_present {
        let stored = tx.open_table(DATABASE_IDS).map_err(storage)?;
        for key in &databases {
            let id = stored
                .get(key.as_str())
                .map_err(storage)?
                .map(|value| value.value())
                .ok_or_else(|| storage("missing persistent database identity"))?;
            if id <= FIRST_USER_ID || !relations.insert(id) {
                return Err(storage("invalid or duplicate persistent database identity"));
            }
            database_ids.insert(key.clone());
            relation_high_water = relation_high_water.max(id);
        }
    }
    let enabled = tx.database_create_sql_enabled().map_err(storage)?;
    let sql_present = tables.contains(DATABASE_CREATE_SQL.name());
    if enabled && !sql_present {
        return Err(storage("missing database creation SQL catalog"));
    }
    if sql_present {
        for entry in tx
            .open_table(DATABASE_CREATE_SQL)
            .map_err(storage)?
            .iter()
            .map_err(storage)?
        {
            let (id, source) = entry.map_err(storage)?;
            if !enabled
                || !relations.contains(&id.value())
                || source.value().len() > crate::types::MAX_SQL_REQUEST
            {
                return Err(storage("invalid database creation SQL catalog"));
            }
        }
    }
    for entry in tx
        .open_table(CATALOG)
        .map_err(storage)?
        .iter()
        .map_err(storage)?
    {
        let (key, value) = entry.map_err(storage)?;
        let schema: Schema = serde_json::from_slice(value.value()).map_err(storage)?;
        let (database, _) = key
            .value()
            .split_once('.')
            .ok_or_else(|| storage("invalid relation catalog key"))?;
        if !database_ids.contains(database) {
            return Err(storage("missing persistent database identity"));
        }
        let Some(id) = schema.id else {
            return Err(storage("missing persistent relation identity"));
        };
        if id <= FIRST_USER_ID || !relations.insert(id) {
            return Err(storage("invalid or duplicate persistent relation identity"));
        }
        relation_high_water = relation_high_water.max(id);
        let database_id = tx
            .open_table(DATABASE_IDS)
            .map_err(storage)?
            .get(database)
            .map_err(storage)?
            .map(|value| value.value());
        if schema.database_id != database_id {
            return Err(storage("relation database identity mismatch"));
        }
        match (schema.primary.is_empty(), schema.primary_id) {
            (true, None) => {}
            (false, Some(id)) if id > FIRST_USER_ID && indexes.insert(id) => {
                index_high_water = index_high_water.max(id);
            }
            _ => {
                return Err(storage(
                    "invalid or duplicate persistent primary index identity",
                ));
            }
        }
        for index in &schema.indexes {
            let Some(id) = index.id else {
                return Err(storage("missing persistent index identity"));
            };
            if id <= FIRST_USER_ID || !indexes.insert(id) {
                return Err(storage("invalid or duplicate persistent index identity"));
            }
            index_high_water = index_high_water.max(id);
            match (index.is_ivfflat(), index.ivfflat_catalog_ids) {
                (true, Some(ids)) => {
                    for id in ids {
                        if id <= FIRST_USER_ID || !indexes.insert(id) {
                            return Err(storage("invalid or duplicate IVFFLAT catalog identity"));
                        }
                        index_high_water = index_high_water.max(id);
                    }
                }
                (false, None) => {}
                _ => return Err(storage("invalid or duplicate IVFFLAT catalog identity")),
            }
        }
    }
    let format = tx.open_table(FORMAT).map_err(storage)?;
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
    }
    Ok(())
}

#[cfg(test)]
mod column_id_tests {
    use super::*;
    use crate::kv::ReadableDatabase;
    use crate::storage::column_format::column_key;

    #[test]
    fn exact_row_reservations_sync_once_per_window() {
        let db = Database::builder()
            .create_with_backend(crate::kv::backends::InMemoryBackend::new())
            .unwrap();
        WriteTransaction::take_column_row_reservations_for_test();
        for expected in 1..=32 {
            assert_eq!(
                reserve_column_ids(&db, ColumnIdKind::Row, 1).unwrap(),
                expected..=expected
            );
        }
        assert_eq!(WriteTransaction::take_column_row_reservations_for_test(), 1);
        assert_eq!(
            reserve_column_ids(&db, ColumnIdKind::Row, 1).unwrap(),
            33..=33
        );
        assert_eq!(WriteTransaction::take_column_row_reservations_for_test(), 1);
        let other = Database::builder()
            .create_with_backend(crate::kv::backends::InMemoryBackend::new())
            .unwrap();
        assert_eq!(
            reserve_column_ids(&other, ColumnIdKind::Row, 1).unwrap(),
            1..=1
        );
        assert_eq!(WriteTransaction::take_column_row_reservations_for_test(), 1);
    }

    #[test]
    fn reservations_survive_abort_and_reopen() {
        let path = std::env::temp_dir().join(format!(
            "mors-column-identities-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        {
            let db = Database::builder().create(&path).unwrap();
            assert_eq!(
                reserve_column_ids(&db, ColumnIdKind::Block, 2).unwrap(),
                1..=2
            );
            assert_eq!(
                reserve_column_ids(&db, ColumnIdKind::Transaction, 1).unwrap(),
                1..=1
            );
            assert_eq!(
                reserve_column_ids(&db, ColumnIdKind::Row, 1).unwrap(),
                1..=1
            );
            assert_eq!(
                reserve_column_ids(&db, ColumnIdKind::Generation, 1).unwrap(),
                1..=1
            );
            assert!(reserve_column_ids(&db, ColumnIdKind::Row, 0).is_err());
            let tx = db.begin_write().unwrap();
            tx.column_put(column_key(1, 2, 1, 0), b"candidate").unwrap();
            tx.commit().unwrap();
            let tx = db.begin_write().unwrap();
            tx.column_put(column_key(1, 2, 2, 0), b"aborted").unwrap();
            drop(tx);
        }
        {
            let db = Database::builder().open(&path).unwrap();
            assert_eq!(
                reserve_column_ids(&db, ColumnIdKind::Block, 2).unwrap(),
                3..=4
            );
            // Reopen skips the full durable window, including unissued IDs.
            assert_eq!(
                reserve_column_ids(&db, ColumnIdKind::Transaction, 1).unwrap(),
                33..=33
            );
            let view = db.begin_read().unwrap();
            assert_eq!(
                view.column_get(column_key(1, 2, 1, 0)).unwrap(),
                Some(b"candidate".to_vec())
            );
            assert_eq!(view.column_get(column_key(1, 2, 2, 0)).unwrap(), None);
        }
        std::fs::remove_dir_all(path).unwrap();
    }

    #[test]
    fn shared_reservations_are_atomic_and_survive_rollback() {
        use std::sync::{Arc, Barrier};
        let db = Arc::new(
            Database::builder()
                .create_with_backend(crate::kv::backends::InMemoryBackend::new())
                .unwrap(),
        );
        let shared = db.begin_shared_write().unwrap();
        assert!(reserve_column_ids_in(&shared, ColumnIdKind::Row, 1).is_err());
        drop(shared);
        assert_eq!(
            reserve_column_ids(&db, ColumnIdKind::Row, 1).unwrap(),
            1..=1
        );
        let barrier = Arc::new(Barrier::new(8));
        let mut handles = Vec::new();
        for _ in 0..8 {
            let db = Arc::clone(&db);
            let barrier = Arc::clone(&barrier);
            handles.push(std::thread::spawn(move || {
                let tx = db.begin_shared_write().unwrap();
                barrier.wait();
                let ids = reserve_column_ids_in(&tx, ColumnIdKind::Transaction, 4).unwrap();
                tx.abort().unwrap();
                ids
            }));
        }
        let mut ids = handles
            .into_iter()
            .flat_map(|h| h.join().unwrap())
            .collect::<Vec<_>>();
        ids.sort_unstable();
        assert_eq!(ids, (1..=32).collect::<Vec<_>>());
        assert_eq!(
            reserve_column_ids(&db, ColumnIdKind::Transaction, 1).unwrap(),
            33..=33
        );
    }

    #[test]
    fn reservation_sync_failure_requires_reopen() {
        let path = std::env::temp_dir().join(format!(
            "mors-column-id-failure-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        {
            let db = Database::builder().create(&path).unwrap();
            let tx = db.begin_write().unwrap();
            tx.fail_after_column_sync_for_test();
            assert!(reserve_column_ids_in(&tx, ColumnIdKind::Row, 1).is_err());
            assert!(
                reserve_column_ids_in(&tx, ColumnIdKind::Row, 1)
                    .unwrap_err()
                    .message
                    .contains("reopen")
            );
            drop(tx);
        }
        {
            let db = Database::builder().open(&path).unwrap();
            assert_eq!(
                reserve_column_ids(&db, ColumnIdKind::Row, 1).unwrap(),
                33..=33
            );
        }
        std::fs::remove_dir_all(path).unwrap();
    }

    #[test]
    fn bootstrap_rejects_own_uncommitted_column_identity() {
        let db = Database::builder()
            .create_with_backend(crate::kv::backends::InMemoryBackend::new())
            .unwrap();
        let tx = db.begin_write().unwrap();
        tx.column_put(column_key(1, 2, 1, 0), b"untracked").unwrap();
        assert!(reserve_column_ids_in(&tx, ColumnIdKind::Block, 1).is_err());
        tx.abort().unwrap();
        assert_eq!(
            reserve_column_ids(&db, ColumnIdKind::Block, 1).unwrap(),
            1..=1
        );
    }

    #[test]
    fn bootstrap_rejects_untracked_persisted_column_identities() {
        let path = std::env::temp_dir().join(format!(
            "mors-column-id-bootstrap-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        {
            let db = Database::builder().create(&path).unwrap();
            let tx = db.begin_write().unwrap();
            tx.column_put(column_key(1, 2, 1, 0), b"old candidate")
                .unwrap();
            tx.commit().unwrap();
            assert!(reserve_column_ids(&db, ColumnIdKind::Block, 1).is_err());
        }
        {
            let db = Database::builder().open(&path).unwrap();
            assert!(reserve_column_ids(&db, ColumnIdKind::Transaction, 1).is_err());
        }
        std::fs::remove_dir_all(path).unwrap();
    }
}
