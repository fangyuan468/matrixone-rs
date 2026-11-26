//! Column-engine catalog records. Callers supply the transaction or snapshot
//! belonging to the SQL transaction owner; this module never commits it.
#![allow(dead_code)]

use crate::types::{Field, Index};
use rocksdb::{Direction, IteratorMode, SnapshotWithThreadMode, Transaction, TransactionDB};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use std::{
    collections::{BTreeMap, BTreeSet},
    io,
};

type Result<T> = io::Result<T>;
type Tx<'a> = Transaction<'a, TransactionDB>;
type Snapshot<'a> = SnapshotWithThreadMode<'a, TransactionDB>;
const MAGIC: &[u8; 4] = b"MCAT";
const VERSION: u16 = 1;
const HEADER: usize = 10;

fn invalid(message: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message.into())
}
fn encode<T: Serialize>(value: &T) -> Result<Vec<u8>> {
    let payload = serde_json::to_vec(value).map_err(|error| invalid(error.to_string()))?;
    let mut out = Vec::with_capacity(HEADER + payload.len());
    out.extend_from_slice(MAGIC);
    out.extend_from_slice(&VERSION.to_le_bytes());
    out.extend_from_slice(&crc32fast::hash(&payload).to_le_bytes());
    out.extend_from_slice(&payload);
    Ok(out)
}
fn decode<T: DeserializeOwned>(bytes: &[u8]) -> Result<T> {
    if bytes.len() < HEADER || &bytes[..4] != MAGIC {
        return Err(invalid("invalid catalog record header"));
    }
    if u16::from_le_bytes([bytes[4], bytes[5]]) != VERSION {
        return Err(invalid("unsupported catalog record version"));
    }
    if crc32fast::hash(&bytes[HEADER..]) != u32::from_le_bytes(bytes[6..10].try_into().unwrap()) {
        return Err(invalid("catalog record checksum mismatch"));
    }
    serde_json::from_slice(&bytes[HEADER..]).map_err(|error| invalid(error.to_string()))
}
fn table_prefix(tenant: u64, table: u64) -> Vec<u8> {
    let mut key = vec![1, 1];
    key.extend_from_slice(&tenant.to_be_bytes());
    key.extend_from_slice(&table.to_be_bytes());
    key
}
fn head_key(tenant: u64, table: u64) -> Vec<u8> {
    let mut key = table_prefix(tenant, table);
    key.push(0);
    key
}
fn schema_key(tenant: u64, table: u64, version: u64) -> Vec<u8> {
    let mut key = table_prefix(tenant, table);
    key.push(1);
    key.extend_from_slice(&version.to_be_bytes());
    key
}
fn block_prefix(tenant: u64, table: u64, generation: u64) -> Vec<u8> {
    let mut key = vec![1, 2];
    key.extend_from_slice(&tenant.to_be_bytes());
    key.extend_from_slice(&table.to_be_bytes());
    key.extend_from_slice(&generation.to_be_bytes());
    key
}
fn block_key(tenant: u64, table: u64, generation: u64, block: u64) -> Vec<u8> {
    let mut key = block_prefix(tenant, table, generation);
    key.extend_from_slice(&block.to_be_bytes());
    key
}
fn column_key(tenant: u64, table: u64, block: u64, column: u32) -> Vec<u8> {
    let mut key = vec![1, 3];
    key.extend_from_slice(&tenant.to_be_bytes());
    key.extend_from_slice(&table.to_be_bytes());
    key.extend_from_slice(&block.to_be_bytes());
    key.extend_from_slice(&column.to_be_bytes());
    key
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct Column {
    pub id: u32,
    pub field: Field,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct SchemaVersion {
    pub version: u64,
    /// Next never-used ID; 0 and 1 belong to the internal vectors.
    pub next_column_id: u32,
    pub columns: Vec<Column>,
    pub indexes: Vec<Index>,
}
impl SchemaVersion {
    pub(crate) fn new(version: u64, fields: Vec<Field>, indexes: Vec<Index>) -> Result<Self> {
        let mut schema = Self {
            version,
            next_column_id: 2,
            columns: Vec::new(),
            indexes,
        };
        for field in fields {
            schema.add(field)?;
        }
        schema.validate()?;
        Ok(schema)
    }
    pub(crate) fn add(&mut self, field: Field) -> Result<u32> {
        let id = self.next_column_id;
        let next = id
            .checked_add(1)
            .ok_or_else(|| invalid("column IDs exhausted"))?;
        if id < 2
            || self
                .columns
                .iter()
                .any(|column| column.field.name.eq_ignore_ascii_case(&field.name))
        {
            return Err(invalid("invalid or duplicate column"));
        }
        self.columns.push(Column { id, field });
        self.next_column_id = next;
        Ok(id)
    }
    pub(crate) fn drop_column(&mut self, id: u32) -> Result<()> {
        let position = self
            .columns
            .iter()
            .position(|column| column.id == id)
            .ok_or_else(|| invalid("unknown column ID"))?;
        // Index positions are SQL schema positions. DDL must remove or rewrite
        // all affected indexes before it drops a column.
        if self
            .indexes
            .iter()
            .any(|index| index.columns.iter().any(|&column| column >= position))
        {
            return Err(invalid("indexed column positions require DDL rewrite"));
        }
        self.columns.remove(position);
        Ok(())
    }
    fn validate(&self) -> Result<()> {
        if self.version == 0 || self.next_column_id < 2 {
            return Err(invalid("invalid schema version or column high-water mark"));
        }
        let mut ids = BTreeSet::new();
        let mut names = BTreeSet::new();
        for column in &self.columns {
            if column.id < 2
                || column.id >= self.next_column_id
                || !ids.insert(column.id)
                || column.field.name.is_empty()
                || !names.insert(column.field.name.to_ascii_lowercase())
            {
                return Err(invalid("invalid or duplicate stable column identity"));
            }
        }
        let mut index_ids = BTreeSet::new();
        for index in &self.indexes {
            let id = index
                .id
                .ok_or_else(|| invalid("index missing persistent ID"))?;
            if id == 0
                || !index_ids.insert(id)
                || index.columns.iter().any(|&pos| pos >= self.columns.len())
            {
                return Err(invalid("invalid index definition"));
            }
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct ColumnRef {
    pub column_id: u32,
    pub bytes: u64,
    pub checksum: u32,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct BlockMeta {
    pub block_id: u64,
    pub schema_version: u64,
    pub rows: u32,
    pub encoded_bytes: u64,
    /// Canonical SQL sort keys; absent bounds mean selection must be conservative.
    pub min_sort_key: Option<Vec<u8>>,
    pub max_sort_key: Option<Vec<u8>>,
    /// Token must be obtained and checked by D with the coverage owner.
    pub coverage_token: Option<u64>,
    /// Persisted A-owned statistics and filter bytes; absence means no pruning.
    pub statistics: Option<Vec<u8>>,
    pub filter: Option<Vec<u8>>,
    pub columns: Vec<ColumnRef>,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
struct Head {
    schema_version: u64,
    generation: u64,
    blocks: Vec<u64>,
}
#[derive(Debug)]
pub(crate) struct CatalogSnapshot {
    pub schema: SchemaVersion,
    pub generation: u64,
    pub blocks: Vec<BlockMeta>,
}

fn load_tx<T: DeserializeOwned>(tx: &Tx<'_>, key: &[u8]) -> Result<T> {
    let bytes = tx
        .get(key)
        .map_err(io::Error::other)?
        .ok_or_else(|| invalid("missing published catalog reference"))?;
    decode(&bytes)
}
fn load_snapshot<T: DeserializeOwned>(view: &Snapshot<'_>, key: &[u8]) -> Result<T> {
    let bytes = view
        .get(key)
        .map_err(io::Error::other)?
        .ok_or_else(|| invalid("missing published catalog reference"))?;
    decode(&bytes)
}
fn validate_block(block: &BlockMeta, schema: &SchemaVersion) -> Result<()> {
    if block.schema_version != schema.version || block.rows == 0 {
        return Err(invalid("invalid block schema or row count"));
    }
    if let (Some(min), Some(max)) = (&block.min_sort_key, &block.max_sort_key) {
        if min > max {
            return Err(invalid("invalid block sort bounds"));
        }
    }
    let mut ids = BTreeSet::new();
    let mut bytes = 0u64;
    for column in &block.columns {
        if !ids.insert(column.column_id)
            || (column.column_id > 1 && !schema.columns.iter().any(|c| c.id == column.column_id))
        {
            return Err(invalid("invalid block column identity"));
        }
        bytes = bytes
            .checked_add(column.bytes)
            .ok_or_else(|| invalid("block size overflow"))?;
    }
    if !ids.contains(&0)
        || !ids.contains(&1)
        || ids.len() != schema.columns.len() + 2
        || bytes != block.encoded_bytes
    {
        return Err(invalid("invalid block columns or encoded size"));
    }
    Ok(())
}
fn check_payload(bytes: Option<Vec<u8>>, reference: &ColumnRef) -> Result<()> {
    let bytes = bytes.ok_or_else(|| invalid("missing published column payload"))?;
    if u64::try_from(bytes.len()).ok() != Some(reference.bytes)
        || crc32fast::hash(&bytes) != reference.checksum
    {
        return Err(invalid(
            "published column payload checksum or length mismatch",
        ));
    }
    Ok(())
}

/// Create a catalog without touching the legacy SQL catalog. The caller must
/// migrate and validate old data before publishing this record with D.
pub(crate) fn create(tx: &Tx<'_>, tenant: u64, table: u64, schema: &SchemaVersion) -> Result<()> {
    schema.validate()?;
    let key = head_key(tenant, table);
    if tx
        .get_for_update(&key, true)
        .map_err(io::Error::other)?
        .is_some()
    {
        return Err(invalid("column catalog already exists"));
    }
    tx.put(schema_key(tenant, table, schema.version), encode(schema)?)
        .map_err(io::Error::other)?;
    tx.put(
        key,
        encode(&Head {
            schema_version: schema.version,
            generation: 0,
            blocks: Vec::new(),
        })?,
    )
    .map_err(io::Error::other)
}

/// Publish a complete generation in the caller's transaction. Column bytes must
/// already be in that transaction or committed as immutable private candidates.
/// D must publish every related index, location and commit record atomically.
pub(crate) fn publish(
    tx: &Tx<'_>,
    tenant: u64,
    table: u64,
    expected: u64,
    schema: &SchemaVersion,
    blocks: &[BlockMeta],
) -> Result<()> {
    schema.validate()?;
    let key = head_key(tenant, table);
    let bytes = tx
        .get_for_update(&key, true)
        .map_err(io::Error::other)?
        .ok_or_else(|| invalid("missing column catalog; explicit migration required"))?;
    let head: Head = decode(&bytes)?;
    if head.generation != expected {
        return Err(invalid("layout generation conflict"));
    }
    let previous: SchemaVersion = load_tx(tx, &schema_key(tenant, table, head.schema_version))?;
    previous.validate()?;
    if schema.version < previous.version || schema.next_column_id < previous.next_column_id {
        return Err(invalid(
            "schema version or column high-water mark regressed",
        ));
    }
    if schema.version == previous.version {
        if encode(schema)? != encode(&previous)? {
            return Err(invalid("schema version reused"));
        }
    } else {
        // A dropped ID may never reappear; surviving IDs retain their identity.
        for column in &schema.columns {
            if column.id < previous.next_column_id
                && !previous.columns.iter().any(|c| c.id == column.id)
            {
                return Err(invalid("dropped column ID reused"));
            }
        }
        if tx
            .get(schema_key(tenant, table, schema.version))
            .map_err(io::Error::other)?
            .is_some()
        {
            return Err(invalid("schema version already exists"));
        }
    }
    let generation = expected
        .checked_add(1)
        .ok_or_else(|| invalid("layout generation exhausted"))?;
    let mut ids = BTreeSet::new();
    for block in blocks {
        if block.schema_version > schema.version {
            return Err(invalid("block references a future schema"));
        }
        if !ids.insert(block.block_id) {
            return Err(invalid("duplicate block ID"));
        }
        let block_schema = if block.schema_version == schema.version {
            schema.clone()
        } else {
            let old: SchemaVersion = load_tx(tx, &schema_key(tenant, table, block.schema_version))?;
            old.validate()?;
            if old.version != block.schema_version {
                return Err(invalid("schema reference mismatch"));
            }
            old
        };
        validate_block(block, &block_schema)?;
        for reference in &block.columns {
            let payload = tx
                .get(column_key(
                    tenant,
                    table,
                    block.block_id,
                    reference.column_id,
                ))
                .map_err(io::Error::other)?;
            check_payload(payload, reference)?;
        }
    }
    if schema.version != previous.version {
        tx.put(schema_key(tenant, table, schema.version), encode(schema)?)
            .map_err(io::Error::other)?;
    }
    for block in blocks {
        tx.put(
            block_key(tenant, table, generation, block.block_id),
            encode(block)?,
        )
        .map_err(io::Error::other)?;
    }
    tx.put(
        key,
        encode(&Head {
            schema_version: schema.version,
            generation,
            blocks: blocks.iter().map(|block| block.block_id).collect(),
        })?,
    )
    .map_err(io::Error::other)
}

/// Resolve the catalog and layout from exactly the same RocksDB snapshot.
pub(crate) fn catalog_snapshot(
    view: &Snapshot<'_>,
    tenant: u64,
    table: u64,
) -> Result<CatalogSnapshot> {
    let head: Head = load_snapshot(view, &head_key(tenant, table))?;
    let schema: SchemaVersion =
        load_snapshot(view, &schema_key(tenant, table, head.schema_version))?;
    schema.validate()?;
    if schema.version != head.schema_version {
        return Err(invalid("schema reference mismatch"));
    }
    let mut blocks = Vec::with_capacity(head.blocks.len());
    let mut ids = BTreeSet::new();
    for id in &head.blocks {
        if !ids.insert(*id) {
            return Err(invalid("duplicate block reference"));
        }
        let block: BlockMeta =
            load_snapshot(view, &block_key(tenant, table, head.generation, *id))?;
        if block.block_id != *id {
            return Err(invalid("block ID mismatch"));
        }
        let old_schema: SchemaVersion = if block.schema_version == schema.version {
            schema.clone()
        } else {
            load_snapshot(view, &schema_key(tenant, table, block.schema_version))?
        };
        old_schema.validate()?;
        if old_schema.version != block.schema_version {
            return Err(invalid("schema reference mismatch"));
        }
        validate_block(&block, &old_schema)?;
        for reference in &block.columns {
            check_payload(
                view.get(column_key(
                    tenant,
                    table,
                    block.block_id,
                    reference.column_id,
                ))
                .map_err(io::Error::other)?,
                reference,
            )?;
        }
        blocks.push(block);
    }
    Ok(CatalogSnapshot {
        schema,
        generation: head.generation,
        blocks,
    })
}

// Root mutations acquire this same key. D must also synchronize active view
// registration and any GC watermark advance with this lock before deletion.
fn retention_key(tenant: u64, table: u64) -> Vec<u8> {
    let mut key = table_prefix(tenant, table);
    key.push(2);
    key
}
fn retirement_key(tenant: u64, table: u64, task: u64) -> Vec<u8> {
    let mut key = table_prefix(tenant, table);
    key.push(3);
    key.extend_from_slice(&task.to_be_bytes());
    key
}
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub(crate) enum RootKind {
    NamedSnapshot,
    Pitr,
    Branch,
    Backup,
    Consumer,
}
fn root_key(kind: RootKind, name: &str) -> String {
    let tag = match kind {
        RootKind::NamedSnapshot => "snapshot",
        RootKind::Pitr => "pitr",
        RootKind::Branch => "branch",
        RootKind::Backup => "backup",
        RootKind::Consumer => "consumer",
    };
    format!("{tag}:{name}")
}
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub(crate) struct RetentionRoot {
    pub kind: RootKind,
    pub read_seq: u64,
}
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub(crate) struct Retention {
    /// Lowest logical sequence still available; advancing is owned by D/GC.
    pub floor: u64,
    pub roots: BTreeMap<String, RetentionRoot>,
}
fn lock_retention(tx: &Tx<'_>, tenant: u64, table: u64) -> Result<Retention> {
    match tx
        .get_for_update(retention_key(tenant, table), true)
        .map_err(io::Error::other)?
    {
        Some(bytes) => decode(&bytes),
        None => Ok(Retention::default()),
    }
}
/// Atomically bind a durable protection to a logical version. A reused name
/// is idempotent only when its complete root is identical.
pub(crate) fn retain(
    tx: &Tx<'_>,
    tenant: u64,
    table: u64,
    name: &str,
    root: RetentionRoot,
) -> Result<()> {
    if name.is_empty() {
        return Err(invalid("empty retention root name"));
    }
    let mut retention = lock_retention(tx, tenant, table)?;
    if root.read_seq < retention.floor {
        return Err(invalid("root predates retention floor"));
    }
    let key = root_key(root.kind, name);
    if let Some(previous) = retention.roots.get(&key) {
        if previous == &root {
            return Ok(());
        }
        return Err(invalid("retention root name already exists"));
    }
    retention.roots.insert(key, root);
    tx.put(retention_key(tenant, table), encode(&retention)?)
        .map_err(io::Error::other)
}
pub(crate) fn release(
    tx: &Tx<'_>,
    tenant: u64,
    table: u64,
    kind: RootKind,
    name: &str,
) -> Result<()> {
    let mut retention = lock_retention(tx, tenant, table)?;
    if retention.roots.remove(&root_key(kind, name)).is_none() {
        return Err(invalid("unknown retention root"));
    }
    tx.put(retention_key(tenant, table), encode(&retention)?)
        .map_err(io::Error::other)
}
pub(crate) fn retention_snapshot(
    view: &Snapshot<'_>,
    tenant: u64,
    table: u64,
) -> Result<Retention> {
    match view
        .get(retention_key(tenant, table))
        .map_err(io::Error::other)?
    {
        Some(bytes) => decode(&bytes),
        None => Ok(Retention::default()),
    }
}
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub(crate) struct Retirement {
    pub task: u64,
    pub generation: u64,
    /// Logical versions in [begin_seq, end_seq) may refer to the payloads.
    pub begin_seq: u64,
    pub end_seq: u64,
    pub blocks: Vec<u64>,
}
/// Persist an immutable retirement intent with the same transaction as layout
/// publication. Its presence alone never authorizes deleting any payload.
pub(crate) fn retire(tx: &Tx<'_>, tenant: u64, table: u64, entry: &Retirement) -> Result<()> {
    if entry.begin_seq >= entry.end_seq
        || entry.blocks.is_empty()
        || entry.blocks.iter().collect::<BTreeSet<_>>().len() != entry.blocks.len()
    {
        return Err(invalid("invalid retirement interval or block list"));
    }
    let key = retirement_key(tenant, table, entry.task);
    if let Some(bytes) = tx.get_for_update(&key, true).map_err(io::Error::other)? {
        let old: Retirement = decode(&bytes)?;
        return if old == *entry {
            Ok(())
        } else {
            Err(invalid("retirement task ID reused"))
        };
    }
    tx.put(key, encode(entry)?).map_err(io::Error::other)
}
pub(crate) fn retirement(
    view: &Snapshot<'_>,
    tenant: u64,
    table: u64,
    task: u64,
) -> Result<Retirement> {
    let entry: Retirement = load_snapshot(view, &retirement_key(tenant, table, task))?;
    if entry.task != task {
        return Err(invalid("retirement task ID mismatch"));
    }
    Ok(entry)
}

/// Read a bounded page of durable retirement intents in task order.
pub(crate) fn retirements(
    view: &Snapshot<'_>,
    tenant: u64,
    table: u64,
    after: Option<u64>,
    limit: usize,
) -> Result<Vec<Retirement>> {
    if limit == 0 {
        return Err(invalid("retirement page limit must be positive"));
    }
    let start = match after {
        Some(u64::MAX) => return Ok(Vec::new()),
        Some(task) => task + 1,
        None => 0,
    };
    let mut prefix = table_prefix(tenant, table);
    prefix.push(3);
    let start_key = retirement_key(tenant, table, start);
    let mut entries = Vec::new();
    for item in view.iterator(IteratorMode::From(&start_key, Direction::Forward)) {
        let (key, value) = item.map_err(io::Error::other)?;
        if !key.starts_with(&prefix) {
            break;
        }
        if key.len() != prefix.len() + 8 {
            return Err(invalid("invalid retirement key"));
        }
        let task = u64::from_be_bytes(key[prefix.len()..].try_into().unwrap());
        let entry: Retirement = decode(&value)?;
        if entry.task != task {
            return Err(invalid("retirement task ID mismatch"));
        }
        entries.push(entry);
        if entries.len() == limit {
            break;
        }
    }
    Ok(entries)
}

#[cfg(test)]
mod tests {
    use super::*;
    use rocksdb::{Options, TransactionDBOptions, WriteOptions};
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(0);
    struct TestDir(std::path::PathBuf);
    impl TestDir {
        fn new() -> Self {
            let id = NEXT.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir()
                .join(format!("mors-column-catalog-{}-{id}", std::process::id()));
            std::fs::create_dir(&path).unwrap();
            Self(path)
        }
        fn open(&self) -> TransactionDB {
            let mut options = Options::default();
            options.create_if_missing(true);
            TransactionDB::open(&options, &TransactionDBOptions::default(), &self.0).unwrap()
        }
    }
    impl Drop for TestDir {
        fn drop(&mut self) {
            std::fs::remove_dir_all(&self.0).unwrap();
        }
    }
    fn field(name: &str) -> Field {
        serde_json::from_value(serde_json::json!({"name": name, "kind": "Int", "nullable": false}))
            .unwrap()
    }
    fn transaction(db: &TransactionDB) -> Transaction<'_, TransactionDB> {
        let mut options = WriteOptions::default();
        options.set_sync(true);
        db.transaction_opt(&options, &Default::default())
    }
    fn stage(tx: &Tx<'_>, block: u64, ids: &[u32]) -> BlockMeta {
        let columns: Vec<_> = ids
            .iter()
            .map(|&id| {
                let data = vec![id as u8, 42];
                tx.put(column_key(1, 2, block, id), &data).unwrap();
                ColumnRef {
                    column_id: id,
                    bytes: data.len() as u64,
                    checksum: crc32fast::hash(&data),
                }
            })
            .collect();
        BlockMeta {
            block_id: block,
            schema_version: 1,
            rows: 2,
            encoded_bytes: columns.iter().map(|c| c.bytes).sum(),
            min_sort_key: None,
            max_sort_key: None,
            coverage_token: None,
            statistics: None,
            filter: None,
            columns,
        }
    }
    #[test]
    fn column_key_matches_adr_fixture() {
        let hex = "010300000000000000010000000000000002000000000000000300000004";
        let expected: Vec<u8> = (0..hex.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&hex[i..i + 2], 16).unwrap())
            .collect();
        assert_eq!(column_key(1, 2, 3, 4), expected);
    }
    #[test]
    fn real_database_snapshot_reopen_and_missing_published_reference() {
        let root = TestDir::new();
        {
            let db = root.open();
            let schema = SchemaVersion::new(1, vec![field("a")], vec![]).unwrap();
            let tx = transaction(&db);
            create(&tx, 1, 2, &schema).unwrap();
            tx.commit().unwrap();
            let view = db.snapshot();
            let tx = transaction(&db);
            let block = stage(&tx, 9, &[0, 1, 2]);
            publish(&tx, 1, 2, 0, &schema, &[block]).unwrap();
            tx.commit().unwrap();
            assert_eq!(catalog_snapshot(&view, 1, 2).unwrap().generation, 0);
            assert_eq!(
                catalog_snapshot(&db.snapshot(), 1, 2).unwrap().blocks.len(),
                1
            );
        }
        {
            let db = root.open();
            assert_eq!(
                catalog_snapshot(&db.snapshot(), 1, 2).unwrap().generation,
                1
            );
            let tx = transaction(&db);
            tx.delete(block_key(1, 2, 1, 9)).unwrap();
            tx.commit().unwrap();
            assert!(catalog_snapshot(&db.snapshot(), 1, 2).is_err());
        }
    }
    #[test]
    fn abort_orphan_schema_ids_and_generation_conflict() {
        let root = TestDir::new();
        let db = root.open();
        let mut schema = SchemaVersion::new(1, vec![field("a"), field("b")], vec![]).unwrap();
        let tx = transaction(&db);
        create(&tx, 1, 2, &schema).unwrap();
        tx.commit().unwrap();
        let tx = transaction(&db);
        let block = stage(&tx, 9, &[0, 1, 2, 3]);
        publish(&tx, 1, 2, 0, &schema, &[block]).unwrap();
        drop(tx);
        assert!(
            catalog_snapshot(&db.snapshot(), 1, 2)
                .unwrap()
                .blocks
                .is_empty()
        );
        schema.drop_column(2).unwrap();
        assert_eq!(schema.add(field("a")).unwrap(), 4);
        schema.version = 2;
        let tx = transaction(&db);
        publish(&tx, 1, 2, 0, &schema, &[]).unwrap();
        tx.commit().unwrap();
        let tx = transaction(&db);
        assert!(publish(&tx, 1, 2, 0, &schema, &[]).is_err());
        drop(tx);
        let mut illegal = schema.clone();
        illegal.version = 3;
        illegal.columns[1].id = 2;
        let tx = transaction(&db);
        assert!(publish(&tx, 1, 2, 1, &illegal, &[]).is_err());
    }
    #[test]
    fn persisted_unpublished_payload_is_not_visible_after_reopen() {
        let root = TestDir::new();
        {
            let db = root.open();
            let schema = SchemaVersion::new(1, vec![field("a")], vec![]).unwrap();
            let tx = transaction(&db);
            create(&tx, 1, 2, &schema).unwrap();
            tx.commit().unwrap();
            let tx = transaction(&db);
            stage(&tx, 77, &[0, 1, 2]);
            tx.commit().unwrap();
        }
        let db = root.open();
        let snapshot = db.snapshot();
        assert!(snapshot.get(column_key(1, 2, 77, 2)).unwrap().is_some());
        assert!(catalog_snapshot(&snapshot, 1, 2).unwrap().blocks.is_empty());
    }
    #[test]
    fn old_schema_block_survives_layout_change() {
        let root = TestDir::new();
        let db = root.open();
        let mut schema = SchemaVersion::new(1, vec![field("a")], vec![]).unwrap();
        let tx = transaction(&db);
        create(&tx, 1, 2, &schema).unwrap();
        let block = stage(&tx, 9, &[0, 1, 2]);
        publish(&tx, 1, 2, 0, &schema, &[block.clone()]).unwrap();
        tx.commit().unwrap();
        schema.version = 2;
        schema.add(field("b")).unwrap();
        let tx = transaction(&db);
        publish(&tx, 1, 2, 1, &schema, &[block]).unwrap();
        tx.commit().unwrap();
        let current = catalog_snapshot(&db.snapshot(), 1, 2).unwrap();
        assert_eq!(current.schema.version, 2);
        assert_eq!(current.blocks[0].schema_version, 1);
    }
    #[test]
    fn corrupt_payload_is_rejected_after_reopen() {
        let root = TestDir::new();
        {
            let db = root.open();
            let schema = SchemaVersion::new(1, vec![field("a")], vec![]).unwrap();
            let tx = transaction(&db);
            create(&tx, 1, 2, &schema).unwrap();
            let block = stage(&tx, 9, &[0, 1, 2]);
            publish(&tx, 1, 2, 0, &schema, &[block]).unwrap();
            tx.commit().unwrap();
            let tx = transaction(&db);
            tx.put(column_key(1, 2, 9, 2), b"damaged").unwrap();
            tx.commit().unwrap();
        }
        let db = root.open();
        assert!(catalog_snapshot(&db.snapshot(), 1, 2).is_err());
    }
    #[test]
    fn durable_roots_and_retirement_are_atomic_and_idempotent() {
        let root = TestDir::new();
        {
            let db = root.open();
            let tx = transaction(&db);
            let protected = RetentionRoot {
                kind: RootKind::NamedSnapshot,
                read_seq: 8,
            };
            retain(&tx, 1, 2, "snapshot", protected.clone()).unwrap();
            retain(&tx, 1, 2, "snapshot", protected).unwrap();
            retain(
                &tx,
                1,
                2,
                "snapshot",
                RetentionRoot {
                    kind: RootKind::Pitr,
                    read_seq: 7,
                },
            )
            .unwrap();
            let entry = Retirement {
                task: 4,
                generation: 1,
                begin_seq: 3,
                end_seq: 9,
                blocks: vec![9],
            };
            retire(&tx, 1, 2, &entry).unwrap();
            retire(&tx, 1, 2, &entry).unwrap();
            assert!(
                retire(
                    &tx,
                    1,
                    2,
                    &Retirement {
                        end_seq: 10,
                        ..entry
                    }
                )
                .is_err()
            );
            tx.commit().unwrap();
        }
        {
            let db = root.open();
            let snapshot = db.snapshot();
            assert_eq!(
                retention_snapshot(&snapshot, 1, 2).unwrap().roots["snapshot:snapshot"].read_seq,
                8
            );
            assert_eq!(retirement(&snapshot, 1, 2, 4).unwrap().blocks, vec![9]);
            assert_eq!(retirements(&snapshot, 1, 2, None, 1).unwrap()[0].task, 4);
            assert!(retirements(&snapshot, 1, 2, Some(4), 1).unwrap().is_empty());
            let tx = transaction(&db);
            release(&tx, 1, 2, RootKind::NamedSnapshot, "snapshot").unwrap();
            tx.commit().unwrap();
            let current = retention_snapshot(&db.snapshot(), 1, 2).unwrap();
            assert_eq!(current.roots.len(), 1);
            assert!(current.roots.contains_key("pitr:snapshot"));
            assert_eq!(retention_snapshot(&snapshot, 1, 2).unwrap().roots.len(), 2);
        }
    }
}
