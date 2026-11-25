//! Inspection of closed SQL stores, independently of the kernel adapter.
use std::path::Path;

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
