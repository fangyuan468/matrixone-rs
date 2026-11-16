use mors_kernel::engine::{Engine, Reply, Session, TransactionIsolation};
use std::{
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
};

static NEXT: AtomicU64 = AtomicU64::new(1);
pub struct Fixture {
    pub engine: Option<Arc<Engine>>,
    pub path: PathBuf,
}
impl Fixture {
    pub fn new() -> Self {
        Self::new_with_isolation(TransactionIsolation::Snapshot)
    }
    #[allow(dead_code)]
    pub fn new_with_isolation(isolation: TransactionIsolation) -> Self {
        let path = std::env::temp_dir().join(format!(
            "mors-sql-{}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        Self {
            engine: Some(Engine::open_with_isolation(&path, isolation).unwrap()),
            path,
        }
    }
    pub fn session(&self) -> Session {
        self.engine.as_ref().unwrap().session()
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        self.engine.take();
        let _ = std::fs::remove_dir_all(&self.path);
    }
}
pub fn sql(s: &mut Session, text: &str) -> Reply {
    s.execute(text, &[], false)
        .unwrap_or_else(|e| panic!("{text}: {e:?}"))
}

/// Build a pre-v67 fixture while preserving the older feature under test.
// Each integration binary includes this module but uses a different helper subset.
#[allow(dead_code)]
pub fn downgrade_v67_metadata(tx: &redb::WriteTransaction, version: u64) {
    use redb::{ReadableTable, TableDefinition, TableHandle};

    const CATALOG: TableDefinition<&str, &[u8]> = TableDefinition::new("catalog_v1");
    const DEFINITIONS: TableDefinition<&str, &[u8]> = TableDefinition::new("view_definitions_v1");
    const FORMAT: TableDefinition<&str, u64> = TableDefinition::new("format");

    let relations = tx
        .open_table(CATALOG)
        .unwrap()
        .iter()
        .unwrap()
        .map(|entry| {
            let (key, value) = entry.unwrap();
            (key.value().to_owned(), value.value().to_vec())
        })
        .collect::<Vec<_>>();
    let mut catalog = tx.open_table(CATALOG).unwrap();
    for (key, value) in relations {
        let mut schema: serde_json::Value = serde_json::from_slice(&value).unwrap();
        schema.as_object_mut().unwrap().remove("created_time");
        catalog
            .insert(
                key.as_str(),
                serde_json::to_vec(&schema).unwrap().as_slice(),
            )
            .unwrap();
    }
    drop(catalog);

    if tx
        .list_tables()
        .unwrap()
        .any(|table| table.name() == DEFINITIONS.name())
    {
        let definitions = tx
            .open_table(DEFINITIONS)
            .unwrap()
            .iter()
            .unwrap()
            .map(|entry| {
                let (key, value) = entry.unwrap();
                (key.value().to_owned(), value.value().to_vec())
            })
            .collect::<Vec<_>>();
        let mut table = tx.open_table(DEFINITIONS).unwrap();
        for (key, value) in definitions {
            let mut definition: serde_json::Value = serde_json::from_slice(&value).unwrap();
            let object = definition.as_object_mut().unwrap();
            for field in ["source", "creator", "definer"] {
                object.remove(field);
            }
            table
                .insert(
                    key.as_str(),
                    serde_json::to_vec(&definition).unwrap().as_slice(),
                )
                .unwrap();
        }
    }
    tx.open_table(FORMAT)
        .unwrap()
        .insert("version", version)
        .unwrap();
}
