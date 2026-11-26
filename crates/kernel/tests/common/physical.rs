//! Inspection of closed SQL stores, independently of the kernel adapter.
use std::path::Path;

#[allow(dead_code)] // Used by schema-copy integration tests.
pub fn catalog_schemas(path: &Path) -> std::collections::BTreeMap<String, serde_json::Value> {
    #[cfg(feature = "rocks-sql")]
    {
        let db = open(path);
        assert_eq!(db.get(b"\0catalog_v1").unwrap().unwrap(), b"&str:&[u8]");
        keys_in(&db, "catalog_v1")
            .into_iter()
            .map(|key| {
                let value = db
                    .get(self::key("catalog_v1", key.as_bytes()))
                    .unwrap()
                    .unwrap();
                (key, serde_json::from_slice(&value).unwrap())
            })
            .collect()
    }
    #[cfg(not(feature = "rocks-sql"))]
    {
        use redb::{ReadableDatabase, ReadableTable, TableDefinition};
        let db = redb::Database::open(path.join("mors.redb")).unwrap();
        let tx = db.begin_read().unwrap();
        let catalog = tx
            .open_table(TableDefinition::<&str, &[u8]>::new("catalog_v1"))
            .unwrap();
        catalog
            .iter()
            .unwrap()
            .map(|entry| {
                let (key, value) = entry.unwrap();
                (
                    key.value().to_owned(),
                    serde_json::from_slice(value.value()).unwrap(),
                )
            })
            .collect()
    }
}

#[cfg(feature = "rocks-sql")]
pub fn open(path: &Path) -> rocksdb::DB {
    rocksdb::DB::open(&rocksdb::Options::default(), path.join("mors.rocks")).unwrap()
}

#[cfg(feature = "rocks-sql")]
pub fn key(table: &str, suffix: &[u8]) -> Vec<u8> {
    [b"\x01", table.as_bytes(), b"\0", suffix].concat()
}

#[cfg(feature = "rocks-sql")]
pub fn keys_in(db: &rocksdb::DB, table: &str) -> Vec<String> {
    assert!(
        db.get([b"\0", table.as_bytes()].concat())
            .unwrap()
            .is_some()
    );
    let prefix = key(table, &[]);
    db.iterator(rocksdb::IteratorMode::From(
        &prefix,
        rocksdb::Direction::Forward,
    ))
    .map(Result::unwrap)
    .take_while(|(k, _)| k.starts_with(&prefix))
    .map(|(k, _)| String::from_utf8(k[prefix.len()..].to_vec()).unwrap())
    .collect()
}

#[cfg(feature = "rocks-sql")]
#[allow(dead_code)]
pub fn delete_table(db: &rocksdb::DB, table: &str) {
    let marker = [b"\0".as_slice(), table.as_bytes()].concat();
    assert!(db.get(&marker).unwrap().is_some());
    let prefix = key(table, &[]);
    let mut batch = rocksdb::WriteBatch::default();
    batch.delete(marker);
    for item in db.iterator(rocksdb::IteratorMode::From(
        &prefix,
        rocksdb::Direction::Forward,
    )) {
        let (key, _) = item.unwrap();
        if !key.starts_with(&prefix) {
            break;
        }
        batch.delete(key);
    }
    db.write(batch).unwrap();
}

pub fn table_keys<V: redb::Value + 'static>(path: &Path, table: &str) -> Vec<String> {
    #[cfg(feature = "rocks-sql")]
    {
        let db = open(path);
        assert_eq!(
            db.get([b"\0", table.as_bytes()].concat()).unwrap().unwrap(),
            format!("&str:{}", std::any::type_name::<V>()).as_bytes()
        );
        keys_in(&db, table)
    }
    #[cfg(not(feature = "rocks-sql"))]
    {
        use redb::{ReadableDatabase, ReadableTable};
        let db = redb::Database::open(path.join("mors.redb")).unwrap();
        let tx = db.begin_read().unwrap();
        let entries = tx
            .open_table(redb::TableDefinition::<&str, V>::new(table))
            .unwrap();
        entries
            .iter()
            .unwrap()
            .map(|entry| entry.unwrap().0.value().to_owned())
            .collect()
    }
}

#[allow(dead_code)] // Each integration binary uses only its required inspection helpers.
pub fn format_version(path: &Path) -> u64 {
    #[cfg(feature = "rocks-sql")]
    {
        let db = open(path);
        assert_eq!(db.get(b"\0format").unwrap().unwrap(), b"&str:u64");
        u64::from_le_bytes(
            db.get(key("format", b"version"))
                .unwrap()
                .unwrap()
                .try_into()
                .unwrap(),
        )
    }
    #[cfg(not(feature = "rocks-sql"))]
    {
        use redb::ReadableDatabase;
        let db = redb::Database::open(path.join("mors.redb")).unwrap();
        let tx = db.begin_read().unwrap();
        let format = tx
            .open_table(redb::TableDefinition::<&str, u64>::new("format"))
            .unwrap();
        format.get("version").unwrap().unwrap().value()
    }
}

#[cfg(feature = "rocks-sql")]
#[allow(dead_code)] // Used by fixtures that exercise pre-v67 metadata.
pub fn downgrade_v67_metadata(path: &Path, version: u64) {
    let db = open(path);
    for (table, fields) in [
        ("catalog_v1", &["created_time"][..]),
        ("view_definitions_v1", &["source", "creator", "definer"][..]),
    ] {
        if db
            .get([b"\0".as_slice(), table.as_bytes()].concat())
            .unwrap()
            .is_none()
        {
            assert_eq!(table, "view_definitions_v1", "missing required catalog");
            continue;
        }
        for suffix in keys_in(&db, table) {
            let key = key(table, suffix.as_bytes());
            let mut value: serde_json::Value =
                serde_json::from_slice(&db.get(&key).unwrap().unwrap()).unwrap();
            for field in fields {
                value.as_object_mut().unwrap().remove(*field);
            }
            db.put(key, serde_json::to_vec(&value).unwrap()).unwrap();
        }
    }
    db.put(key("format", b"version"), version.to_le_bytes())
        .unwrap();
}
