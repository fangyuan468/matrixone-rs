//! Column-engine catalog records. Callers supply the transaction or snapshot
//! belonging to the SQL transaction owner; this module never commits it.
#![allow(dead_code)]

use super::column_format::{KeyKind, block_key, column_key, table_prefix};
use crate::kv::{ReadTransaction, ReadableTable, WriteTransaction};
use crate::types::{Field, Index};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    io,
};

type Result<T> = io::Result<T>;
const MAGIC: &[u8; 4] = b"MCAT";
const VERSION: u16 = 1;
const BLOCK_BINARY_VERSION: u16 = 2;
const HEADER: usize = 10;
const SNAPSHOT_HEADER: usize = 14;
const SNAPSHOT_RECORD_LIMIT: usize = 16 * 1024 * 1024;
const GC_DELETES: usize = 8192;
/// Version 83 is the highest version understood by the baseline SQL reader.
/// SQL startup must stay closed to 84 until every route understands this layout.
pub(crate) const AUTHORITATIVE_FORMAT_VERSION: u64 = 84;
pub(crate) const HOT_V2_FORMAT_VERSION: u64 = 85;
pub(crate) const BLOCK_INDEX_FORMAT_VERSION: u64 = 86;
pub(crate) const COMPRESSED_MCOL_FORMAT_VERSION: u64 = 87;
pub(crate) const NAMED_SNAPSHOT_FORMAT_VERSION: u64 = 88;
pub(crate) const ENABLE_MCOL_LZ4_WRITE: bool = true;

fn invalid(message: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message.into())
}

// JSON records may expand into many separately allocated cells or tree nodes.
// Reserve a conservative decoding and reserialization allowance before copying.
fn budgeted_get(
    view: &ReadTransaction,
    key: &[u8],
    budget: usize,
    used: &std::cell::Cell<usize>,
) -> Result<Option<Vec<u8>>> {
    charge_read(key, budget, used, |limit| {
        view.column_get_bounded(key, limit)
    })
}

fn charge_read(
    key: &[u8],
    budget: usize,
    used: &std::cell::Cell<usize>,
    read: impl FnOnce(usize) -> Result<Option<Vec<u8>>>,
) -> Result<Option<Vec<u8>>> {
    let expansion = if key.get(1) == Some(&(KeyKind::Column as u8)) {
        1
    } else {
        16
    };
    let remaining = budget.saturating_sub(used.get());
    let value = read(remaining / expansion).map_err(|e| {
        if e.kind() == io::ErrorKind::InvalidData
            && e.to_string() == "column engine value exceeds read bound"
        {
            io::Error::other(crate::types::GenerationBudgetExceeded(
                "historical scan budget exceeded",
            ))
        } else {
            e
        }
    })?;
    if let Some(bytes) = &value {
        used.set(used.get() + bytes.len() * expansion);
    }
    Ok(value)
}
fn is_false(value: &bool) -> bool {
    !value
}
fn is_zero(value: &u64) -> bool {
    *value == 0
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

fn encode_snapshot_record<T: Serialize>(magic: &[u8; 4], value: &T) -> Result<Vec<u8>> {
    let payload = serde_json::to_vec(value).map_err(|error| invalid(error.to_string()))?;
    if payload.len() > SNAPSHOT_RECORD_LIMIT {
        return Err(invalid("snapshot record exceeds size limit"));
    }
    let mut out = Vec::with_capacity(SNAPSHOT_HEADER + payload.len());
    out.extend_from_slice(magic);
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&(payload.len() as u32).to_le_bytes());
    out.extend_from_slice(&crc32fast::hash(&payload).to_le_bytes());
    out.extend_from_slice(&payload);
    Ok(out)
}

fn decode_snapshot_record<T: DeserializeOwned>(magic: &[u8; 4], bytes: &[u8]) -> Result<T> {
    if bytes.len() < SNAPSHOT_HEADER || &bytes[..4] != magic || bytes[4..6] != 1u16.to_le_bytes() {
        return Err(invalid("invalid snapshot record header"));
    }
    let len = u32::from_le_bytes(bytes[6..10].try_into().unwrap()) as usize;
    if len > SNAPSHOT_RECORD_LIMIT || bytes.len() != SNAPSHOT_HEADER + len {
        return Err(invalid("invalid snapshot record length"));
    }
    let payload = &bytes[SNAPSHOT_HEADER..];
    if crc32fast::hash(payload) != u32::from_le_bytes(bytes[10..14].try_into().unwrap()) {
        return Err(invalid("snapshot record checksum mismatch"));
    }
    serde_json::from_slice(payload).map_err(|error| invalid(error.to_string()))
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) enum Position {
    Hot { key: Vec<u8> },
    Block { block: u64, offset: u32 },
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct PositionBefore {
    tenant: u64,
    table: u64,
    row_id: u64,
    begin_seq: u64,
    replacement_generation: u64,
    position: Position,
}

pub(crate) fn encode_position_before(key: &[u8], position: Position) -> Result<Vec<u8>> {
    let (tenant, table, row_id, begin_seq, replacement_generation) =
        super::column_format::parse_position_before_key(key)
            .ok_or_else(|| invalid("invalid position before key"))?;
    let value = PositionBefore {
        tenant,
        table,
        row_id,
        begin_seq,
        replacement_generation,
        position,
    };
    validate_position_before(&value)?;
    encode_snapshot_record(b"MPB1", &value)
}

fn validate_position_before(value: &PositionBefore) -> Result<()> {
    if value.row_id == 0 || value.begin_seq == 0 || value.replacement_generation == 0 {
        return Err(invalid("invalid position before identity"));
    }
    match &value.position {
        Position::Hot { key } => {
            if key.len() < 34
                || !key.starts_with(&table_prefix(KeyKind::Row, value.tenant, value.table))
                || key[key.len() - 16..key.len() - 8] != value.row_id.to_be_bytes()
                || key[key.len() - 8..] != (!value.begin_seq).to_be_bytes()
            {
                return Err(invalid("invalid position before hot key"));
            }
        }
        Position::Block { block, .. } if *block == 0 => {
            return Err(invalid("invalid position before block"));
        }
        Position::Block { .. } => {}
    }
    Ok(())
}

pub(crate) fn decode_position_before(key: &[u8], bytes: &[u8]) -> Result<Position> {
    let identity = super::column_format::parse_position_before_key(key)
        .ok_or_else(|| invalid("invalid position before key"))?;
    let value: PositionBefore = decode_snapshot_record(b"MPB1", bytes)?;
    if identity
        != (
            value.tenant,
            value.table,
            value.row_id,
            value.begin_seq,
            value.replacement_generation,
        )
    {
        return Err(invalid("position before identity mismatch"));
    }
    validate_position_before(&value)?;
    Ok(value.position)
}

fn push_len(out: &mut Vec<u8>, len: usize) -> Result<()> {
    let n = u32::try_from(len).map_err(|_| invalid("catalog binary length overflow"))?;
    out.extend_from_slice(&n.to_le_bytes());
    Ok(())
}

fn push_opt_u64(out: &mut Vec<u8>, value: Option<u64>) {
    match value {
        Some(v) => {
            out.push(1);
            out.extend_from_slice(&v.to_le_bytes());
        }
        None => out.push(0),
    }
}

fn push_opt_bytes(out: &mut Vec<u8>, value: Option<&[u8]>) -> Result<()> {
    match value {
        Some(bytes) => {
            out.push(1);
            push_len(out, bytes.len())?;
            out.extend_from_slice(bytes);
        }
        None => out.push(0),
    }
    Ok(())
}

fn read_bytes<'a>(input: &mut &'a [u8], len: usize) -> Result<&'a [u8]> {
    if input.len() < len {
        return Err(invalid("truncated binary catalog record"));
    }
    let (head, tail) = input.split_at(len);
    *input = tail;
    Ok(head)
}

fn read_u8(input: &mut &[u8]) -> Result<u8> {
    Ok(read_bytes(input, 1)?[0])
}

fn read_u32(input: &mut &[u8]) -> Result<u32> {
    Ok(u32::from_le_bytes(
        read_bytes(input, 4)?.try_into().unwrap(),
    ))
}

fn read_u64(input: &mut &[u8]) -> Result<u64> {
    Ok(u64::from_le_bytes(
        read_bytes(input, 8)?.try_into().unwrap(),
    ))
}

fn read_opt_u64(input: &mut &[u8]) -> Result<Option<u64>> {
    match read_u8(input)? {
        0 => Ok(None),
        1 => Ok(Some(read_u64(input)?)),
        _ => Err(invalid("invalid optional u64 tag in binary catalog record")),
    }
}

fn read_opt_bytes(input: &mut &[u8]) -> Result<Option<Vec<u8>>> {
    match read_u8(input)? {
        0 => Ok(None),
        1 => {
            let len = read_u32(input)? as usize;
            Ok(Some(read_bytes(input, len)?.to_vec()))
        }
        _ => Err(invalid(
            "invalid optional bytes tag in binary catalog record",
        )),
    }
}

fn binary_block_payload_len(block: &BlockMeta) -> Result<usize> {
    let add = |a: usize, b: usize| {
        a.checked_add(b)
            .ok_or_else(|| invalid("catalog record size overflow"))
    };
    let mul = |a: usize, b: usize| {
        a.checked_mul(b)
            .ok_or_else(|| invalid("catalog record size overflow"))
    };
    // block_id(8) + schema_version(8) + rows(4) + encoded_bytes(8) + block_indexed(1)
    let mut len = 29usize;
    len = add(len, add(4, mul(block.primary_columns.len(), 4)?)?)?;
    len = add(len, if block.min_row_id.is_some() { 9 } else { 1 })?;
    len = add(len, if block.max_row_id.is_some() { 9 } else { 1 })?;
    for opt in [block.min_sort_key.as_deref(), block.max_sort_key.as_deref()] {
        len = add(
            len,
            match opt {
                Some(b) => add(5, b.len())?,
                None => 1,
            },
        )?;
    }
    len = add(len, if block.coverage_token.is_some() { 9 } else { 1 })?;
    for opt in [block.statistics.as_deref(), block.filter.as_deref()] {
        len = add(
            len,
            match opt {
                Some(b) => add(5, b.len())?,
                None => 1,
            },
        )?;
    }
    len = add(len, 4)?;
    for stats in &block.column_statistics {
        // column_id(4) + schema_version(8) + payload_len(4) + payload
        len = add(len, add(16, stats.payload.len())?)?;
    }
    // columns count(4) + each ColumnRef (column_id(4) + bytes(8) + checksum(4) = 16)
    len = add(len, add(4, mul(block.columns.len(), 16)?)?)?;
    Ok(len)
}

fn encode_block(block: &BlockMeta) -> Result<Vec<u8>> {
    if !block.block_indexed {
        return encode(block);
    }
    let payload_len = binary_block_payload_len(block)?;
    let mut payload = Vec::with_capacity(payload_len);
    payload.extend_from_slice(&block.block_id.to_le_bytes());
    payload.extend_from_slice(&block.schema_version.to_le_bytes());
    payload.extend_from_slice(&block.rows.to_le_bytes());
    payload.extend_from_slice(&block.encoded_bytes.to_le_bytes());
    payload.push(u8::from(block.block_indexed));
    push_len(&mut payload, block.primary_columns.len())?;
    for &col in &block.primary_columns {
        payload.extend_from_slice(&col.to_le_bytes());
    }
    push_opt_u64(&mut payload, block.min_row_id);
    push_opt_u64(&mut payload, block.max_row_id);
    push_opt_bytes(&mut payload, block.min_sort_key.as_deref())?;
    push_opt_bytes(&mut payload, block.max_sort_key.as_deref())?;
    push_opt_u64(&mut payload, block.coverage_token);
    push_opt_bytes(&mut payload, block.statistics.as_deref())?;
    push_opt_bytes(&mut payload, block.filter.as_deref())?;
    push_len(&mut payload, block.column_statistics.len())?;
    for stats in &block.column_statistics {
        payload.extend_from_slice(&stats.column_id.to_le_bytes());
        payload.extend_from_slice(&stats.schema_version.to_le_bytes());
        push_len(&mut payload, stats.payload.len())?;
        payload.extend_from_slice(&stats.payload);
    }
    push_len(&mut payload, block.columns.len())?;
    for col in &block.columns {
        payload.extend_from_slice(&col.column_id.to_le_bytes());
        payload.extend_from_slice(&col.bytes.to_le_bytes());
        payload.extend_from_slice(&col.checksum.to_le_bytes());
    }
    let mut out = Vec::with_capacity(HEADER + payload.len());
    out.extend_from_slice(MAGIC);
    out.extend_from_slice(&BLOCK_BINARY_VERSION.to_le_bytes());
    out.extend_from_slice(&crc32fast::hash(&payload).to_le_bytes());
    out.extend_from_slice(&payload);
    Ok(out)
}

fn decode_block(bytes: &[u8]) -> Result<BlockMeta> {
    if bytes.len() < HEADER || &bytes[..4] != MAGIC {
        return Err(invalid("invalid catalog record header"));
    }
    let version = u16::from_le_bytes([bytes[4], bytes[5]]);
    if crc32fast::hash(&bytes[HEADER..]) != u32::from_le_bytes(bytes[6..10].try_into().unwrap()) {
        return Err(invalid("catalog record checksum mismatch"));
    }
    match version {
        VERSION => {
            serde_json::from_slice(&bytes[HEADER..]).map_err(|error| invalid(error.to_string()))
        }
        BLOCK_BINARY_VERSION => {
            let mut input = &bytes[HEADER..];
            let block_id = read_u64(&mut input)?;
            let schema_version = read_u64(&mut input)?;
            let rows = read_u32(&mut input)?;
            let encoded_bytes = read_u64(&mut input)?;
            let block_indexed = match read_u8(&mut input)? {
                0 => false,
                1 => true,
                _ => return Err(invalid("invalid boolean in binary catalog record")),
            };
            let pk_len = read_u32(&mut input)? as usize;
            if input.len() < pk_len.saturating_mul(4) {
                return Err(invalid(
                    "truncated primary_columns in binary catalog record",
                ));
            }
            let mut primary_columns = Vec::with_capacity(pk_len);
            for _ in 0..pk_len {
                primary_columns.push(read_u32(&mut input)?);
            }
            let min_row_id = read_opt_u64(&mut input)?;
            let max_row_id = read_opt_u64(&mut input)?;
            let min_sort_key = read_opt_bytes(&mut input)?;
            let max_sort_key = read_opt_bytes(&mut input)?;
            let coverage_token = read_opt_u64(&mut input)?;
            let statistics = read_opt_bytes(&mut input)?;
            let filter = read_opt_bytes(&mut input)?;
            let stats_len = read_u32(&mut input)? as usize;
            if input.len() < stats_len.saturating_mul(16) {
                return Err(invalid(
                    "truncated column_statistics in binary catalog record",
                ));
            }
            let mut column_statistics = Vec::with_capacity(stats_len);
            for _ in 0..stats_len {
                let column_id = read_u32(&mut input)?;
                let col_schema = read_u64(&mut input)?;
                let payload_len = read_u32(&mut input)? as usize;
                let payload = read_bytes(&mut input, payload_len)?.to_vec();
                column_statistics.push(ColumnStatistics {
                    column_id,
                    schema_version: col_schema,
                    payload,
                });
            }
            let cols_len = read_u32(&mut input)? as usize;
            if input.len() != cols_len.saturating_mul(16) {
                return Err(invalid("invalid columns tail in binary catalog record"));
            }
            let mut columns = Vec::with_capacity(cols_len);
            for _ in 0..cols_len {
                let column_id = read_u32(&mut input)?;
                let col_bytes = read_u64(&mut input)?;
                let checksum = read_u32(&mut input)?;
                columns.push(ColumnRef {
                    column_id,
                    bytes: col_bytes,
                    checksum,
                });
            }
            Ok(BlockMeta {
                block_id,
                schema_version,
                rows,
                encoded_bytes,
                block_indexed,
                primary_columns,
                min_row_id,
                max_row_id,
                min_sort_key,
                max_sort_key,
                coverage_token,
                statistics,
                filter,
                column_statistics,
                columns,
            })
        }
        _ => Err(invalid("unsupported catalog record version")),
    }
}
fn head_key(tenant: u64, table: u64) -> Vec<u8> {
    let mut key = table_prefix(KeyKind::Table, tenant, table);
    key.push(0);
    key
}
pub(crate) fn layout_key(tenant: u64, table: u64) -> Vec<u8> {
    let mut key = table_prefix(KeyKind::Table, tenant, table);
    key.push(super::column_format::TABLE_LAYOUT_MARKER);
    key
}

// This marker is published with the block. It prevents a damaged object
// reference from being interpreted as an older inline MCOL value.
fn object_block_key(tenant: u64, table: u64, block: u64) -> Vec<u8> {
    let mut key = table_prefix(KeyKind::Table, tenant, table);
    key.push(8);
    key.extend_from_slice(&block.to_be_bytes());
    key
}

#[cfg(test)]
pub(crate) fn unmark_object_block_for_test(
    tx: &WriteTransaction,
    tenant: u64,
    table: u64,
    block: u64,
) -> Result<()> {
    tx.column_delete(object_block_key(tenant, table, block))
}

pub(crate) fn mark_object_block(
    tx: &WriteTransaction,
    tenant: u64,
    table: u64,
    block: u64,
) -> Result<()> {
    let key = object_block_key(tenant, table, block);
    if tx.column_lock(&key)?.is_some() {
        return Err(invalid("object block ID reused"));
    }
    tx.column_put(key, [1])
}

/// Until SQL can read and write the authoritative layout, do not let a
/// catalog-bound SQL operation silently fall back to legacy row records.
pub(crate) fn require_legacy_layout(marker: Option<&[u8]>) -> crate::types::Result<()> {
    match marker {
        None => Ok(()),
        Some([1]) => Err(crate::types::Error::unsupported(
            "SQL access to authoritative column tables is not implemented",
        )),
        Some(_) => Err(crate::types::storage(
            "unknown or damaged table layout marker",
        )),
    }
}

pub(crate) enum TableLayout<'a> {
    Rocks,
    Column(CatalogSnapshot<'a>),
}

/// Resolve the authoritative layout and its catalog using exactly this view.
pub(crate) fn table_layout<'a>(
    view: &'a super::column_mvcc::ReadView<'_>,
    tenant: u64,
    table: u64,
) -> Result<TableLayout<'a>> {
    let snapshot = view.snapshot();
    match snapshot.column_get(layout_key(tenant, table))?.as_deref() {
        None => Ok(TableLayout::Rocks),
        Some([1]) => {
            let format = snapshot.open_table(crate::storage::FORMAT)?;
            let version = format.get("version")?.map(|v| v.value());
            if !matches!(
                version,
                Some(
                    AUTHORITATIVE_FORMAT_VERSION
                        | HOT_V2_FORMAT_VERSION
                        | BLOCK_INDEX_FORMAT_VERSION
                        | COMPRESSED_MCOL_FORMAT_VERSION
                        | NAMED_SNAPSHOT_FORMAT_VERSION
                )
            ) {
                return Err(invalid("column layout requires supported database format"));
            }
            Ok(TableLayout::Column(catalog_snapshot(
                snapshot, tenant, table,
            )?))
        }
        Some(_) => Err(invalid("unknown or damaged table layout marker")),
    }
}

/// Stage the first layout of a new identity in the caller's publication.
/// Existing SQL relations are deliberately refused: their data and indexes
/// need a migration validator, which does not yet exist. The caller must hold
/// exclusive SQL write admission and abort the transaction on any error.
/// Do not expose this to SQL before all read and write routes are integrated.
pub(crate) fn activate_new_table(tx: &WriteTransaction, tenant: u64, table: u64) -> Result<()> {
    if table == 0 {
        return Err(invalid("invalid table identity"));
    }
    let sql_catalog = tx.open_table(crate::storage::CATALOG)?;
    for entry in sql_catalog.iter()? {
        let (_, value) = entry?;
        let schema: crate::types::Schema = serde_json::from_slice(value.value())
            .map_err(|error| invalid(format!("invalid SQL catalog: {error}")))?;
        if schema.id.is_none() {
            return Err(invalid("SQL catalog identity migration required"));
        }
        if schema.id == Some(table) {
            return Err(invalid("existing SQL table requires validated migration"));
        }
    }
    let marker = layout_key(tenant, table);
    if tx.column_lock(&marker)?.is_some() {
        return Err(invalid("table layout already enabled or damaged"));
    }
    let head: Head = load_tx(tx, &head_key(tenant, table))?;
    let schema: SchemaVersion = load_tx(tx, &schema_key(tenant, table, head.schema_version))?;
    schema.validate()?;
    if schema.version != head.schema_version || head.generation != 0 || head.block_count != 0 {
        return Err(invalid("new table must start with an empty column catalog"));
    }
    let mut format = tx.open_table(crate::storage::FORMAT)?;
    let version = format.get("version")?.map_or(1, |v| v.value());
    if !(1..=NAMED_SNAPSHOT_FORMAT_VERSION).contains(&version) {
        return Err(invalid("unsupported database format"));
    }
    format.insert(
        "version",
        if matches!(
            version,
            AUTHORITATIVE_FORMAT_VERSION
                | BLOCK_INDEX_FORMAT_VERSION
                | COMPRESSED_MCOL_FORMAT_VERSION
                | NAMED_SNAPSHOT_FORMAT_VERSION
        ) {
            version
        } else {
            HOT_V2_FORMAT_VERSION
        },
    )?;
    tx.column_put(marker, [1])
}
fn schema_key(tenant: u64, table: u64, version: u64) -> Vec<u8> {
    let mut key = table_prefix(KeyKind::Table, tenant, table);
    key.push(1);
    key.extend_from_slice(&version.to_be_bytes());
    key
}
fn statistics_key(tenant: u64, table: u64, version: u64) -> Vec<u8> {
    let mut key = table_prefix(KeyKind::Table, tenant, table);
    key.push(4);
    key.extend_from_slice(&version.to_be_bytes());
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

/// Versioned location record stored at the existing column key. Legacy MCOL
/// values are distinguishable and continue to use the old read path.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub(crate) struct ObjectLocation {
    pub object_id: u64,
    pub block_id: u64,
    pub column_id: u32,
    pub offset: u64,
    pub len: u64,
    pub checksum: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub directory_index: Option<u32>,
}

const OBJECT_REFERENCE: &[u8; 4] = b"MREF";

pub(crate) fn encode_object_location(location: &ObjectLocation) -> Result<Vec<u8>> {
    let mut bytes = OBJECT_REFERENCE.to_vec();
    bytes.extend_from_slice(&encode(location)?);
    Ok(bytes)
}

fn object_location(
    bytes: &[u8],
    block: u64,
    reference: &ColumnRef,
) -> Result<Option<ObjectLocation>> {
    if !bytes.starts_with(OBJECT_REFERENCE) {
        return Ok(None);
    }
    let record = &bytes[OBJECT_REFERENCE.len()..];
    let location: ObjectLocation = decode(record)?;
    if location.object_id == 0
        || location.block_id != block
        || location.column_id != reference.column_id
        || location.len != reference.bytes
        || location.checksum != reference.checksum
        || location.offset.checked_add(location.len).is_none()
    {
        return Err(invalid("invalid published object location"));
    }
    Ok(Some(location))
}

fn resolve_location(
    marker: Option<&[u8]>,
    bytes: &[u8],
    block: u64,
    reference: &ColumnRef,
) -> Result<Option<ObjectLocation>> {
    match marker {
        None => Ok(None),
        Some([1]) => object_location(bytes, block, reference)?
            .map(Some)
            .ok_or_else(|| invalid("object block has no object reference")),
        Some(_) => Err(invalid("unknown object block format")),
    }
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct ColumnStatistics {
    pub column_id: u32,
    pub schema_version: u64,
    pub payload: Vec<u8>,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct BlockMeta {
    pub block_id: u64,
    pub schema_version: u64,
    pub rows: u32,
    pub encoded_bytes: u64,
    /// Block-level primary index metadata, absent in legacy directory entries.
    #[serde(default, skip_serializing_if = "is_false")]
    pub block_indexed: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub primary_columns: Vec<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_row_id: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_row_id: Option<u64>,
    /// Canonical SQL sort keys; absent bounds mean selection must be conservative.
    pub min_sort_key: Option<Vec<u8>>,
    pub max_sort_key: Option<Vec<u8>>,
    /// Token must be obtained and checked by D with the coverage owner.
    pub coverage_token: Option<u64>,
    /// Persisted A-owned statistics and filter bytes; absence means no pruning.
    pub statistics: Option<Vec<u8>>,
    pub filter: Option<Vec<u8>>,
    /// Identity-bound statistics; absent in older directory records.
    #[serde(default)]
    pub column_statistics: Vec<ColumnStatistics>,
    pub columns: Vec<ColumnRef>,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
struct Head {
    schema_version: u64,
    generation: u64,
    block_count: u64,
    #[serde(default, skip_serializing_if = "is_zero")]
    block_indexed_count: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub(crate) struct PinnedGenerationRef {
    pub generation: u64,
    pub manifest_digest: [u8; 32],
}

#[derive(Serialize, Deserialize)]
struct PinnedHead {
    tenant: u64,
    table: u64,
    head: Head,
    schema: Vec<u8>,
    segments: u32,
    digest: [u8; 32],
}

#[derive(Serialize, Deserialize)]
struct PinnedSegment {
    tenant: u64,
    table: u64,
    generation: u64,
    segment: u32,
    block: u64,
    // Hash references rather than duplicating inline user payloads.
    references: Vec<PinnedReference>,
}

#[derive(Serialize, Deserialize)]
struct PinnedReference {
    key: Vec<u8>,
    len: u64,
    digest: [u8; 32],
    metadata: Option<Vec<u8>>,
}

/// Optimizer estimates only. They are never a substitute for block pruning data.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub(crate) struct TableStatistics {
    pub version: u64,
    pub schema_version: u64,
    pub sampled_at_seq: u64,
    pub sampled_rows: u64,
    pub estimated_rows: u64,
    pub estimated_bytes: u64,
}

/// Publish immutable statistics alongside the caller's catalog transaction.
pub(crate) fn publish_statistics(
    tx: &WriteTransaction,
    tenant: u64,
    table: u64,
    statistics: &TableStatistics,
) -> Result<()> {
    if statistics.version == 0 || statistics.schema_version == 0 {
        return Err(invalid("invalid statistics or schema version"));
    }
    let head_bytes = tx
        .column_lock(head_key(tenant, table))?
        .ok_or_else(|| invalid("missing column catalog"))?;
    let head: Head = decode(&head_bytes)?;
    if head.schema_version != statistics.schema_version {
        return Err(invalid("statistics schema version is not current"));
    }
    let key = statistics_key(tenant, table, statistics.version);
    let value = encode(statistics)?;
    if let Some(existing) = tx.column_lock(&key)? {
        return if existing == value {
            Ok(())
        } else {
            Err(invalid("statistics version reused"))
        };
    }
    tx.column_put(key, value)
}

pub(crate) fn statistics(
    view: &ReadTransaction,
    tenant: u64,
    table: u64,
    version: u64,
) -> Result<TableStatistics> {
    let stats: TableStatistics = load_snapshot(view, &statistics_key(tenant, table, version))?;
    if stats.version != version || version == 0 || stats.schema_version == 0 {
        return Err(invalid("invalid statistics reference"));
    }
    let schema: SchemaVersion =
        load_snapshot(view, &schema_key(tenant, table, stats.schema_version))?;
    schema.validate()?;
    if schema.version != stats.schema_version {
        return Err(invalid("statistics schema reference mismatch"));
    }
    Ok(stats)
}
pub(crate) struct CatalogSnapshot<'a> {
    view: &'a ReadTransaction,
    tenant: u64,
    table: u64,
    pub schema: SchemaVersion,
    pub generation: u64,
    pub block_count: u64,
    pub block_indexed_count: u64,
}

pub(crate) struct BlockPages<'a> {
    catalog: &'a CatalogSnapshot<'a>,
    after: Option<u64>,
    remaining: u64,
    indexed_seen: u64,
    done: bool,
}

#[cfg(test)]
thread_local! {
    pub(crate) static BLOCK_READ_TRACE: std::cell::Cell<(usize, usize)> = const { std::cell::Cell::new((0, 0)) };
}

impl CatalogSnapshot<'_> {
    /// Validate a nonempty head, its indexed count against the target block, and
    /// the block metadata. BlockPages checks total directory counts by scanning.
    pub(crate) fn block_by_id(&self, id: u64) -> Result<BlockMeta> {
        if self.block_count == 0 {
            return Err(invalid("block reference in empty directory"));
        }
        #[cfg(test)]
        BLOCK_READ_TRACE.with(|trace| {
            let (gets, pages) = trace.get();
            trace.set((gets + 1, pages));
        });
        let bytes = self
            .view
            .column_get(block_key(self.tenant, self.table, self.generation, id))?
            .ok_or_else(|| invalid("missing published block directory entry"))?;
        let block = self.decode_validated_block(id, &bytes, &mut BTreeMap::new(), None)?;
        if !block.block_indexed && self.block_indexed_count == self.block_count {
            return Err(invalid("unexpected non-indexed block"));
        }
        Ok(block)
    }

    fn decode_validated_block(
        &self,
        id: u64,
        value: &[u8],
        schemas: &mut BTreeMap<u64, SchemaVersion>,
        io: Option<&crate::rocks::ScanIo<'_>>,
    ) -> Result<BlockMeta> {
        let block: BlockMeta = decode_block(value)?;
        if block.block_id != id || block.schema_version > self.schema.version {
            return Err(invalid("block ID or schema version mismatch"));
        }
        if block.block_indexed {
            if self.block_indexed_count == 0 {
                return Err(invalid("unexpected block-indexed block"));
            }
            let version = scan_format_version(self.view, io)?;
            if !matches!(
                version,
                Some(
                    BLOCK_INDEX_FORMAT_VERSION
                        | COMPRESSED_MCOL_FORMAT_VERSION
                        | NAMED_SNAPSHOT_FORMAT_VERSION
                )
            ) {
                return Err(invalid("block-indexed layout requires database format 86"));
            }
        }
        let schema = if block.schema_version == self.schema.version {
            &self.schema
        } else {
            match schemas.entry(block.schema_version) {
                std::collections::btree_map::Entry::Occupied(entry) => entry.into_mut(),
                std::collections::btree_map::Entry::Vacant(entry) => {
                    let bytes = self
                        .view
                        .column_get_bounded_with_io(
                            schema_key(self.tenant, self.table, block.schema_version),
                            usize::MAX,
                            io,
                        )?
                        .ok_or_else(|| invalid("missing published catalog reference"))?;
                    let old: SchemaVersion = decode(&bytes)?;
                    old.validate()?;
                    if old.version != block.schema_version {
                        return Err(invalid("schema reference mismatch"));
                    }
                    entry.insert(old)
                }
            }
        };
        validate_block(&block, schema)?;
        Ok(block)
    }

    pub(crate) fn block_pages(&self) -> BlockPages<'_> {
        BlockPages {
            catalog: self,
            after: None,
            remaining: self.block_count,
            indexed_seen: 0,
            done: false,
        }
    }
}

#[cfg(test)]
pub(crate) fn set_head_counts_for_test(
    tx: &WriteTransaction,
    tenant: u64,
    table: u64,
    block_count: u64,
    block_indexed_count: u64,
) -> Result<()> {
    let key = head_key(tenant, table);
    let mut head: Head = load_tx(tx, &key)?;
    head.block_count = block_count;
    head.block_indexed_count = block_indexed_count;
    tx.column_put(key, encode(&head)?)
}

impl BlockPages<'_> {
    /// Reserve metadata decoding before the existing page owner materializes it.
    /// B1 rejects historical schemas, so do that before the owner could load one.
    pub(crate) fn next_scan_block(
        &mut self,
        budget: &crate::batch::lease::Budget,
        io: Option<&crate::rocks::ScanIo<'_>>,
    ) -> crate::types::Result<Option<(BlockMeta, crate::batch::lease::Reservation)>> {
        if self.done {
            return Ok(None);
        }
        let catalog = self.catalog;
        let mut prefix = table_prefix(KeyKind::Block, catalog.tenant, catalog.table);
        prefix.extend_from_slice(&catalog.generation.to_be_bytes());
        let mut start = prefix.clone();
        if let Some(id) = self.after {
            start.extend_from_slice(&id.to_be_bytes());
            start.push(0);
        }
        let mut ticket = None;
        let last_page = self.remaining <= 1;
        catalog
            .view
            .column_visit_from_with_io(&prefix, &start, io, |key, value| {
                if ticket.is_some() || self.remaining == 0 {
                    return Err(crate::types::storage(
                        "unexpected extra block directory entry",
                    ));
                }
                let bound =
                    scan_metadata_bound(key.len().checked_add(value.len()).ok_or_else(|| {
                        crate::types::Error::resource("catalog scan budget overflow")
                    })?)?;
                let reserved = budget.reserve(bound)?;
                let block = decode_block(value).map_err(crate::types::storage)?;
                if block.schema_version != catalog.schema.version {
                    return Err(crate::types::storage(
                        "historical column schema mapping is unavailable",
                    ));
                }
                ticket = Some(reserved);
                Ok(last_page)
            })?;
        let blocks = self
            .next_page_with_io(1, io)
            .map_err(crate::rocks::scan_read_error)?;
        match (blocks.into_iter().next(), ticket) {
            (Some(block), Some(ticket)) => Ok(Some((block, ticket))),
            (None, None) => Ok(None),
            _ => Err(crate::types::storage("block directory changed during scan")),
        }
    }

    pub(crate) fn next_budgeted(
        &mut self,
        budget: usize,
        used: &mut usize,
    ) -> Result<Option<BlockMeta>> {
        if self.done {
            return Ok(None);
        }
        let catalog = self.catalog;
        let mut prefix = table_prefix(KeyKind::Block, catalog.tenant, catalog.table);
        prefix.extend_from_slice(&catalog.generation.to_be_bytes());
        let mut start = prefix.clone();
        if let Some(id) = self.after {
            start.extend_from_slice(&id.to_be_bytes());
            start.push(0);
        }
        let key = catalog.view.column_next_key(&prefix, &start)?;
        if self.remaining == 0 {
            if key.is_some() || self.indexed_seen != catalog.block_indexed_count {
                return Err(invalid("unexpected block directory entry or indexed count"));
            }
            self.done = true;
            return Ok(None);
        }
        let key = key.ok_or_else(|| invalid("missing published block directory entry"))?;
        let id = key
            .strip_prefix(prefix.as_slice())
            .and_then(|suffix| suffix.try_into().ok())
            .map(u64::from_be_bytes)
            .ok_or_else(|| invalid("invalid block directory key"))?;
        let spent = std::cell::Cell::new(*used);
        let value = budgeted_get(catalog.view, &key, budget, &spent)?
            .ok_or_else(|| invalid("missing published block directory entry"))?;
        let block = decode_block(&value)?;
        let mut schemas = BTreeMap::new();
        if block.schema_version != catalog.schema.version {
            let value = budgeted_get(
                catalog.view,
                &schema_key(catalog.tenant, catalog.table, block.schema_version),
                budget,
                &spent,
            )?
            .ok_or_else(|| invalid("missing block schema"))?;
            let schema: SchemaVersion = decode(&value)?;
            schema.validate()?;
            if schema.version != block.schema_version {
                return Err(invalid("schema reference mismatch"));
            }
            schemas.insert(block.schema_version, schema);
        }
        let block = catalog.decode_validated_block(id, &value, &mut schemas, None)?;
        if block.block_indexed {
            self.indexed_seen = self
                .indexed_seen
                .checked_add(1)
                .ok_or_else(|| invalid("block-indexed count overflow"))?;
        }
        self.remaining -= 1;
        self.after = Some(id);
        *used = spent.get();
        Ok(Some(block))
    }

    /// Read at most one page of block metadata from the original snapshot.
    pub(crate) fn next_page(&mut self, limit: usize) -> Result<Vec<BlockMeta>> {
        self.next_page_with_io(limit, None)
    }

    fn next_page_with_io(
        &mut self,
        limit: usize,
        io: Option<&crate::rocks::ScanIo<'_>>,
    ) -> Result<Vec<BlockMeta>> {
        if limit == 0 {
            return Err(invalid("block page limit must be positive"));
        }
        if self.done {
            return Ok(Vec::new());
        }
        let catalog = self.catalog;
        let mut prefix = table_prefix(KeyKind::Block, catalog.tenant, catalog.table);
        prefix.extend_from_slice(&catalog.generation.to_be_bytes());
        let mut start = prefix.clone();
        if let Some(id) = self.after {
            start.extend_from_slice(&id.to_be_bytes());
            start.push(0);
        }
        let count = limit.min(usize::try_from(self.remaining).unwrap_or(usize::MAX));
        let last_page = count as u64 == self.remaining;
        let scan = if last_page {
            count
                .checked_add(1)
                .ok_or_else(|| invalid("block page limit overflow"))?
        } else {
            count
        };
        #[cfg(test)]
        BLOCK_READ_TRACE.with(|trace| {
            let (gets, pages) = trace.get();
            trace.set((gets, pages + 1));
        });
        if io.is_some() {
            let mut blocks = Vec::new();
            let mut schemas = BTreeMap::new();
            let mut extra = false;
            catalog
                .view
                .column_visit_raw_with_io(&prefix, &start, io, |key, value| {
                    if blocks.len() == count {
                        extra = true;
                        return Ok(false);
                    }
                    let id = key
                        .strip_prefix(prefix.as_slice())
                        .and_then(|suffix| suffix.try_into().ok())
                        .map(u64::from_be_bytes)
                        .ok_or_else(|| invalid("invalid block directory key"))?;
                    let block = catalog.decode_validated_block(id, value, &mut schemas, io)?;
                    if block.block_indexed {
                        self.indexed_seen = self
                            .indexed_seen
                            .checked_add(1)
                            .ok_or_else(|| invalid("block-indexed count overflow"))?;
                    }
                    blocks.push(block);
                    Ok(blocks.len() < count || last_page)
                })?;
            if blocks.len() != count {
                return Err(invalid("missing published block directory entry"));
            }
            if extra {
                return Err(invalid("unexpected extra block directory entry"));
            }
            if last_page && self.indexed_seen != catalog.block_indexed_count {
                return Err(invalid("block-indexed count mismatch"));
            }
            self.remaining -= count as u64;
            self.after = blocks.last().map(|block| block.block_id).or(self.after);
            self.done = last_page;
            return Ok(blocks);
        }
        let mut items = catalog.view.column_page(&prefix, &start, scan)?;
        let mut blocks = Vec::new();
        let mut schemas = BTreeMap::new();
        for _ in 0..count {
            let (key, value) = items
                .next()
                .transpose()?
                .ok_or_else(|| invalid("missing published block directory entry"))?;
            let id = key
                .strip_prefix(prefix.as_slice())
                .and_then(|suffix| suffix.try_into().ok())
                .map(u64::from_be_bytes)
                .ok_or_else(|| invalid("invalid block directory key"))?;
            let block = catalog.decode_validated_block(id, &value, &mut schemas, io)?;
            if block.block_indexed {
                self.indexed_seen = self
                    .indexed_seen
                    .checked_add(1)
                    .ok_or_else(|| invalid("block-indexed count overflow"))?;
            }
            blocks.push(block);
        }
        if last_page && items.next().transpose()?.is_some() {
            return Err(invalid("unexpected extra block directory entry"));
        }
        if last_page && self.indexed_seen != catalog.block_indexed_count {
            return Err(invalid("block-indexed count mismatch"));
        }
        self.remaining -= count as u64;
        self.after = blocks.last().map(|block| block.block_id).or(self.after);
        self.done = last_page;
        Ok(blocks)
    }
}

fn load_tx<T: DeserializeOwned>(tx: &WriteTransaction, key: &[u8]) -> Result<T> {
    let bytes = tx
        .column_get(key)?
        .ok_or_else(|| invalid("missing published catalog reference"))?;
    decode(&bytes)
}
fn load_snapshot<T: DeserializeOwned>(view: &ReadTransaction, key: &[u8]) -> Result<T> {
    let bytes = view
        .column_get(key)?
        .ok_or_else(|| invalid("missing published catalog reference"))?;
    decode(&bytes)
}
fn scan_format_version(
    view: &ReadTransaction,
    gate: Option<&crate::rocks::ScanIo<'_>>,
) -> Result<Option<u64>> {
    if gate.is_none() {
        return Ok(view
            .open_table(crate::storage::FORMAT)?
            .get("version")?
            .map(|v| v.value()));
    }
    let mut version = None;
    view.scan_table_record_with_io(crate::storage::FORMAT, "version", gate, |bytes| {
        version = Some(u64::from_le_bytes(bytes.try_into().expect("validated u64")));
        Ok(())
    })
    .map_err(|error| io::Error::other(crate::rocks::ScanIoError(error)))?;
    Ok(version)
}
fn validate_block(block: &BlockMeta, schema: &SchemaVersion) -> Result<()> {
    if block.schema_version != schema.version || block.rows == 0 {
        return Err(invalid("invalid block schema or row count"));
    }
    if let (Some(min), Some(max)) = (&block.min_sort_key, &block.max_sort_key)
        && min > max
    {
        return Err(invalid("invalid block sort bounds"));
    }
    if block.block_indexed {
        let primary: BTreeSet<_> = block.primary_columns.iter().copied().collect();
        if block.primary_columns.is_empty()
            || primary.len() != block.primary_columns.len()
            || primary
                .iter()
                .any(|id| !schema.columns.iter().any(|c| c.id == *id))
            || !matches!(
                (block.min_row_id, block.max_row_id),
                (Some(min), Some(max)) if min <= max && max - min >= u64::from(block.rows - 1)
            )
            || block.min_sort_key.as_ref().is_none_or(Vec::is_empty)
            || block.max_sort_key.as_ref().is_none_or(Vec::is_empty)
        {
            return Err(invalid("invalid block primary index metadata"));
        }
    } else if !block.primary_columns.is_empty()
        || block.min_row_id.is_some()
        || block.max_row_id.is_some()
    {
        return Err(invalid("unexpected block primary index metadata"));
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
fn check_payload(bytes: Option<Vec<u8>>, reference: &ColumnRef) -> Result<Vec<u8>> {
    let bytes = bytes.ok_or_else(|| invalid("missing published column payload"))?;
    if u64::try_from(bytes.len()).ok() != Some(reference.bytes)
        || crc32fast::hash(&bytes) != reference.checksum
    {
        return Err(invalid(
            "published column payload checksum or length mismatch",
        ));
    }
    Ok(bytes)
}

#[cfg(test)]
pub(crate) static FAIL_INLINE_CHECK_ONCE: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

fn check_inline_payload(bytes: Vec<u8>, reference: &ColumnRef) -> Result<Vec<u8>> {
    #[cfg(test)]
    let bytes = {
        let mut bytes = bytes;
        if FAIL_INLINE_CHECK_ONCE.swap(false, std::sync::atomic::Ordering::AcqRel)
            && let Some(byte) = bytes.first_mut()
        {
            *byte ^= 1;
        }
        bytes
    };
    check_payload(Some(bytes), reference)
}

/// Create a catalog without touching the legacy SQL catalog. The caller must
/// migrate and validate old data before publishing this record with D.
pub(crate) fn create(
    tx: &WriteTransaction,
    tenant: u64,
    table: u64,
    schema: &SchemaVersion,
) -> Result<()> {
    schema.validate()?;
    let key = head_key(tenant, table);
    if tx.column_lock(&key)?.is_some() {
        return Err(invalid("column catalog already exists"));
    }
    let mut hot_marker = table_prefix(KeyKind::Table, tenant, table);
    hot_marker.push(super::column_format::TABLE_HOT_INDEX_MARKER);
    tx.column_put(hot_marker, 0u64.to_be_bytes())?;
    tx.column_put(schema_key(tenant, table, schema.version), encode(schema)?)?;
    tx.column_put(
        key,
        encode(&Head {
            schema_version: schema.version,
            generation: 0,
            block_count: 0,
            block_indexed_count: 0,
        })?,
    )
}

/// Publish a complete generation in the caller's transaction. Column locations
/// must already be staged, and referenced immutable objects must be synced.
/// D must publish every related index, location and commit record atomically.
pub(crate) fn publish(
    tx: &WriteTransaction,
    tenant: u64,
    table: u64,
    expected: u64,
    schema: &SchemaVersion,
    blocks: &[BlockMeta],
) -> Result<()> {
    schema.validate()?;
    let key = head_key(tenant, table);
    let bytes = tx
        .column_lock(&key)?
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
            .column_get(schema_key(tenant, table, schema.version))?
            .is_some()
        {
            return Err(invalid("schema version already exists"));
        }
    }
    let generation = expected
        .checked_add(1)
        .ok_or_else(|| invalid("layout generation exhausted"))?;
    let current_version = tx
        .open_table(crate::storage::FORMAT)?
        .get("version")?
        .map_or(1, |v| v.value());
    let mut ids = BTreeSet::new();
    let mut block_indexed_count = 0u64;
    let mut compressed = false;
    for block in blocks {
        if block.block_indexed {
            block_indexed_count += 1;
        }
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
        let marker = tx.column_get(object_block_key(tenant, table, block.block_id))?;
        for reference in &block.columns {
            let payload = tx.column_get(column_key(
                tenant,
                table,
                block.block_id,
                reference.column_id,
            ))?;
            let payload = payload.ok_or_else(|| invalid("missing published column location"))?;
            let object = resolve_location(marker.as_deref(), &payload, block.block_id, reference)?;
            let bytes = match object {
                None => check_payload(Some(payload), reference)?,
                Some(location) => read_object_column(
                    tx.column_read_snapshot(),
                    &location,
                    reference,
                    crate::types::MAX_SCAN,
                )?,
            };
            if bytes.starts_with(b"MCOL") && bytes.get(9) == Some(&2) {
                if current_version < COMPRESSED_MCOL_FORMAT_VERSION
                    && tx
                        .column_get(block_key(tenant, table, head.generation, block.block_id))?
                        .is_some()
                {
                    return Err(invalid("compressed MCOL requires database format 87"));
                }
                compressed = true;
            }
        }
    }
    if block_indexed_count != 0 || compressed {
        let mut format = tx.open_table(crate::storage::FORMAT)?;
        let version = format.get("version")?.map_or(1, |v| v.value());
        if !(1..=NAMED_SNAPSHOT_FORMAT_VERSION).contains(&version) {
            return Err(invalid("unsupported database format"));
        }
        let required = if compressed {
            COMPRESSED_MCOL_FORMAT_VERSION
        } else {
            BLOCK_INDEX_FORMAT_VERSION
        };
        if version < required {
            format.insert("version", required)?;
        }
    }
    if schema.version != previous.version {
        tx.column_put(schema_key(tenant, table, schema.version), encode(schema)?)?;
    }
    for block in blocks {
        tx.column_put(
            block_key(tenant, table, generation, block.block_id),
            encode_block(block)?,
        )?;
    }
    tx.column_put(
        key,
        encode(&Head {
            schema_version: schema.version,
            generation,
            block_count: blocks.len() as u64,
            block_indexed_count,
        })?,
    )
}

/// Remove the live generation when its SQL binding is dropped. Named roots
/// still own their frozen generations until they are explicitly released.
pub(crate) fn detach(tx: &WriteTransaction, tenant: u64, table: u64) -> Result<()> {
    let head: Head = load_tx(tx, &head_key(tenant, table))?;
    let schema: SchemaVersion = load_tx(tx, &schema_key(tenant, table, head.schema_version))?;
    publish(tx, tenant, table, head.generation, &schema, &[])
}

/// Resolve the table root and schema. Block metadata and column data are read on demand.
pub(crate) fn catalog_snapshot(
    view: &ReadTransaction,
    tenant: u64,
    table: u64,
) -> Result<CatalogSnapshot<'_>> {
    catalog_snapshot_with_io(view, tenant, table, None)
}

fn catalog_snapshot_with_io<'a>(
    view: &'a ReadTransaction,
    tenant: u64,
    table: u64,
    io: Option<&crate::rocks::ScanIo<'_>>,
) -> Result<CatalogSnapshot<'a>> {
    let load = |key: &[u8]| -> Result<Vec<u8>> {
        view.column_get_bounded_with_io(key, usize::MAX, io)?
            .ok_or_else(|| invalid("missing published catalog reference"))
    };
    let head: Head = decode(&load(&head_key(tenant, table))?)?;
    if (head.generation == 0 && head.block_count != 0)
        || head.block_indexed_count > head.block_count
    {
        return Err(invalid("invalid initial catalog generation"));
    }
    let schema: SchemaVersion = decode(&load(&schema_key(tenant, table, head.schema_version))?)?;
    schema.validate()?;
    if schema.version != head.schema_version {
        return Err(invalid("schema reference mismatch"));
    }
    Ok(CatalogSnapshot {
        view,
        tenant,
        table,
        schema,
        generation: head.generation,
        block_count: head.block_count,
        block_indexed_count: head.block_indexed_count,
    })
}

fn scan_metadata_bound(len: usize) -> crate::types::Result<usize> {
    len.checked_mul(128)
        .and_then(|n| n.checked_add(4096))
        .ok_or_else(|| crate::types::Error::resource("catalog scan budget overflow"))
}

/// The normal catalog owner remains responsible for validation. Pin its head
/// and schema first so its copies, decoding, and validation have a reservation.
pub(crate) fn catalog_snapshot_for_scan<'a>(
    view: &'a ReadTransaction,
    tenant: u64,
    table: u64,
    budget: &crate::batch::lease::Budget,
    io: Option<&crate::rocks::ScanIo<'_>>,
) -> crate::types::Result<(CatalogSnapshot<'a>, crate::batch::lease::Reservation)> {
    let (head_value, head_ticket) =
        view.column_with_pinned_with_io(&head_key(tenant, table), io, |bytes| {
            let ticket = budget.reserve(scan_metadata_bound(bytes.len())?)?;
            Ok((
                decode::<Head>(bytes).map_err(crate::types::storage)?,
                ticket,
            ))
        })?;
    let _head_ticket = head_ticket;
    let head = head_value;
    view.column_with_pinned_with_io(
        &schema_key(tenant, table, head.schema_version),
        io,
        |bytes| {
            let ticket = budget.reserve(scan_metadata_bound(bytes.len())?)?;
            let catalog = catalog_snapshot_with_io(view, tenant, table, io)
                .map_err(crate::rocks::scan_read_error)?;
            Ok((catalog, ticket))
        },
    )
}

fn has_legacy_named_roots(tx: &WriteTransaction) -> Result<bool> {
    for key in tx.column_keys(&[1, KeyKind::Table as u8])? {
        if key.len() != 19 || key[18] != 2 {
            continue;
        }
        let retention: Retention = decode(
            &tx.column_get(&key)?
                .ok_or_else(|| invalid("missing retention"))?,
        )?;
        if retention
            .roots
            .values()
            .any(|root| root.kind == RootKind::NamedSnapshot)
        {
            return Ok(true);
        }
    }
    Ok(false)
}

pub(crate) fn upgrade_snapshot_format(tx: &WriteTransaction) -> Result<()> {
    let mut format = tx.open_table(crate::storage::FORMAT)?;
    let version = format.get("version")?.map_or(1, |v| v.value());
    if !(1..=NAMED_SNAPSHOT_FORMAT_VERSION).contains(&version) {
        return Err(invalid("unsupported database format"));
    }
    if version < NAMED_SNAPSHOT_FORMAT_VERSION {
        if has_legacy_named_roots(tx)? {
            return Err(invalid(
                "legacy named root cannot be upgraded without a frozen generation",
            ));
        }
        format.insert("version", NAMED_SNAPSHOT_FORMAT_VERSION)?;
    }
    // An empty column database can reach v88 before its first MVCC row.
    if tx.column_candidate() && format.get("column_service")?.is_none() {
        format.insert("column_service", 1)?;
    }
    Ok(())
}

fn validate_pin(
    get: impl Fn(&[u8]) -> Result<Option<Vec<u8>>>,
    objects_view: Option<&ReadTransaction>,
    tenant: u64,
    table: u64,
    generation: u64,
) -> Result<PinnedHead> {
    use super::column_format::pinned_generation_key;
    let bytes = get(&pinned_generation_key(tenant, table, generation, 0))?
        .ok_or_else(|| invalid("missing pinned generation head"))?;
    let pin: PinnedHead = decode_snapshot_record(b"MPG1", &bytes)?;
    if pin.tenant != tenant
        || pin.table != table
        || pin.head.generation != generation
        || u64::from(pin.segments) != pin.head.block_count
        || pin.head.block_indexed_count > pin.head.block_count
        || (generation == 0 && pin.head.block_count != 0)
    {
        return Err(invalid("invalid pinned generation identity or counts"));
    }
    let schema: SchemaVersion = decode(&pin.schema)?;
    schema.validate()?;
    if schema.version != pin.head.schema_version
        || get(&schema_key(tenant, table, schema.version))?.as_deref()
            != Some(pin.schema.as_slice())
    {
        return Err(invalid("pinned schema mismatch"));
    }
    let mut hash = Sha256::new();
    let mut previous_block = None;
    let mut indexed = 0u64;
    for segment in 1..=pin.segments {
        let bytes = get(&pinned_generation_key(tenant, table, generation, segment))?
            .ok_or_else(|| invalid("missing pinned generation segment"))?;
        hash.update(&bytes);
        let item: PinnedSegment = decode_snapshot_record(b"MPG1", &bytes)?;
        if item.tenant != tenant
            || item.table != table
            || item.generation != generation
            || item.segment != segment
            || previous_block.is_some_and(|id| id >= item.block)
        {
            return Err(invalid("pinned generation segment identity mismatch"));
        }
        previous_block = Some(item.block);
        let expected_block_key = block_key(tenant, table, generation, item.block);
        let first = item
            .references
            .first()
            .ok_or_else(|| invalid("missing pinned block"))?;
        if first.key != expected_block_key {
            return Err(invalid("invalid pinned block reference"));
        }
        let block =
            decode_block(&get(&first.key)?.ok_or_else(|| invalid("missing pinned block"))?)?;
        if block.block_id != item.block || block.schema_version > schema.version {
            return Err(invalid("pinned block identity mismatch"));
        }
        indexed += u64::from(block.block_indexed);
        let block_schema_bytes = get(&schema_key(tenant, table, block.schema_version))?
            .ok_or_else(|| invalid("missing pinned block schema"))?;
        let block_schema: SchemaVersion = decode(&block_schema_bytes)?;
        block_schema.validate()?;
        if block_schema.version != block.schema_version {
            return Err(invalid("pinned block schema mismatch"));
        }
        validate_block(&block, &block_schema)?;
        let mut expected = vec![
            expected_block_key,
            schema_key(tenant, table, block.schema_version),
        ];
        let marker_key = object_block_key(tenant, table, item.block);
        let marker = get(&marker_key)?;
        if marker.is_some() {
            expected.push(marker_key);
        }
        for column in &block.columns {
            expected.push(column_key(tenant, table, item.block, column.column_id));
        }
        if item.references.len() != expected.len() {
            return Err(invalid("pinned reference count mismatch"));
        }
        for (index, (reference, expected_key)) in item.references.iter().zip(expected).enumerate() {
            let value = get(&reference.key)?.ok_or_else(|| invalid("missing pinned reference"))?;
            let digest: [u8; 32] = Sha256::digest(&value).into();
            let metadata_required = index < 2 || marker.is_some();
            if reference.key != expected_key
                || reference.len != value.len() as u64
                || reference.digest != digest
                || reference.metadata.as_deref() != metadata_required.then_some(value.as_slice())
            {
                return Err(invalid("pinned reference mismatch"));
            }
        }
        let first_column = item.references.len() - block.columns.len();
        for (column, reference) in block.columns.iter().zip(&item.references[first_column..]) {
            let value = get(&reference.key)?.ok_or_else(|| invalid("missing pinned column"))?;
            match resolve_location(marker.as_deref(), &value, item.block, column)? {
                None => {
                    check_payload(Some(value), column)?;
                }
                Some(location) => {
                    if let Some(view) = objects_view {
                        read_object_column(view, &location, column, crate::types::MAX_SCAN)?;
                    }
                }
            }
        }
    }
    let digest: [u8; 32] = hash.finalize().into();
    if indexed != pin.head.block_indexed_count || digest != pin.digest {
        return Err(invalid(
            "pinned generation digest or indexed count mismatch",
        ));
    }
    Ok(pin)
}

/// Stage the frozen directory in the caller's transaction. Abort on error.
pub(crate) fn pin_generation(
    tx: &WriteTransaction,
    tenant: u64,
    table: u64,
    snapshot_id: u64,
    snapshot_seq: u64,
) -> Result<PinnedGenerationRef> {
    use super::column_format::pinned_generation_key;
    tx.require_column_exclusive()?;
    if snapshot_id == 0 {
        return Err(invalid("invalid snapshot ID"));
    }
    let retention = lock_retention(tx, tenant, table)?;
    if retention
        .roots
        .values()
        .any(|root| root.kind == RootKind::NamedSnapshot)
        && retention.named.len()
            != retention
                .roots
                .values()
                .filter(|root| root.kind == RootKind::NamedSnapshot)
                .count()
    {
        return Err(invalid("legacy named root cannot be pinned"));
    }
    if snapshot_seq < retention.floor {
        return Err(invalid("snapshot predates retention floor"));
    }
    let watermark = super::column_mvcc::gc_watermark(tx.column_read_snapshot())?;
    if snapshot_seq != watermark.unwrap_or(0) {
        return Err(invalid("snapshot differs from committed watermark"));
    }
    let head_bytes = tx
        .column_lock(head_key(tenant, table))?
        .ok_or_else(|| invalid("missing column head"))?;
    let head: Head = decode(&head_bytes)?;
    match tx
        .column_read_snapshot()
        .column_get(head_key(tenant, table))?
    {
        Some(baseline) if baseline == head_bytes => {}
        None if head.generation == 0 && head.block_count == 0 => {}
        _ => {
            return Err(invalid(
                "pinned generation differs from transaction baseline",
            ));
        }
    }
    let key = pinned_generation_key(tenant, table, head.generation, 0);
    if tx.column_get(&key)?.is_some() {
        let pin = validate_pin(
            |key| tx.column_get(key),
            Some(tx.column_read_snapshot()),
            tenant,
            table,
            head.generation,
        )?;
        return Ok(PinnedGenerationRef {
            generation: head.generation,
            manifest_digest: pin.digest,
        });
    }
    let schema = tx
        .column_get(schema_key(tenant, table, head.schema_version))?
        .ok_or_else(|| invalid("missing column schema"))?;
    let mut segment_count = 0u32;
    let mut hash = Sha256::new();
    upgrade_snapshot_format(tx)?;
    if head.block_count != 0 {
        let view = tx.column_read_snapshot();
        if view.column_get(head_key(tenant, table))?.as_deref() != Some(head_bytes.as_slice()) {
            return Err(invalid(
                "pinned generation differs from transaction baseline",
            ));
        }
        let catalog = catalog_snapshot(view, tenant, table)?;
        let mut pages = catalog.block_pages();
        loop {
            let blocks = pages.next_page(128)?;
            if blocks.is_empty() {
                break;
            }
            for block in blocks {
                let number = segment_count
                    .checked_add(1)
                    .ok_or_else(|| invalid("too many pinned segments"))?;
                let mut keys = vec![
                    block_key(tenant, table, head.generation, block.block_id),
                    schema_key(tenant, table, block.schema_version),
                ];
                let marker = object_block_key(tenant, table, block.block_id);
                let object_backed = tx.column_get(&marker)?.is_some();
                if object_backed {
                    keys.push(marker);
                }
                keys.extend(
                    block
                        .columns
                        .iter()
                        .map(|column| column_key(tenant, table, block.block_id, column.column_id)),
                );
                let mut references = Vec::with_capacity(keys.len());
                for (index, key) in keys.into_iter().enumerate() {
                    let value = tx
                        .column_get(&key)?
                        .ok_or_else(|| invalid("missing pinned reference"))?;
                    references.push(PinnedReference {
                        key,
                        len: value.len() as u64,
                        digest: Sha256::digest(&value).into(),
                        metadata: (index < 2 || object_backed).then_some(value),
                    });
                }
                let item = PinnedSegment {
                    tenant,
                    table,
                    generation: head.generation,
                    segment: number,
                    block: block.block_id,
                    references,
                };
                let bytes = encode_snapshot_record(b"MPG1", &item)?;
                hash.update(&bytes);
                tx.column_put(
                    pinned_generation_key(tenant, table, head.generation, number),
                    bytes,
                )?;
                segment_count = number;
            }
        }
    }
    let digest: [u8; 32] = hash.finalize().into();
    let generation = head.generation;
    let pin = PinnedHead {
        tenant,
        table,
        head,
        schema,
        segments: segment_count,
        digest,
    };
    tx.column_put(key, encode_snapshot_record(b"MPG1", &pin)?)?;
    validate_pin(
        |key| tx.column_get(key),
        Some(tx.column_read_snapshot()),
        tenant,
        table,
        generation,
    )?;
    Ok(PinnedGenerationRef {
        generation,
        manifest_digest: digest,
    })
}

pub(crate) fn catalog_snapshot_at<'a>(
    view: &'a ReadTransaction,
    tenant: u64,
    table: u64,
    pinned: &PinnedGenerationRef,
) -> Result<CatalogSnapshot<'a>> {
    catalog_snapshot_at_checked(view, tenant, table, pinned, |key| view.column_get(key))
}

/// Inspect a pin staged by this writer; its records are not yet in the
/// committed column read snapshot.
pub(crate) fn staged_pin_schema_version(
    tx: &WriteTransaction,
    tenant: u64,
    table: u64,
    pinned: &PinnedGenerationRef,
    sql_schema: &crate::types::Schema,
) -> Result<u64> {
    let pin = validate_pin(
        |key| tx.column_get(key),
        Some(tx.column_read_snapshot()),
        tenant,
        table,
        pinned.generation,
    )?;
    if pin.digest != pinned.manifest_digest {
        return Err(invalid("pinned generation digest mismatch"));
    }
    let schema: SchemaVersion = decode(&pin.schema)?;
    validate_frozen_sql_schema(&schema, sql_schema)?;
    Ok(pin.head.schema_version)
}

pub(crate) fn validate_frozen_sql_schema(
    schema: &SchemaVersion,
    sql: &crate::types::Schema,
) -> Result<()> {
    let fields: Vec<_> = schema.columns.iter().map(|column| &column.field).collect();
    if serde_json::to_vec(&fields).map_err(|e| invalid(e.to_string()))?
        != serde_json::to_vec(&sql.fields).map_err(|e| invalid(e.to_string()))?
        || serde_json::to_vec(&schema.indexes).map_err(|e| invalid(e.to_string()))?
            != serde_json::to_vec(&sql.indexes).map_err(|e| invalid(e.to_string()))?
    {
        return Err(invalid("frozen SQL and column schemas differ"));
    }
    Ok(())
}

fn catalog_snapshot_at_checked<'a>(
    view: &'a ReadTransaction,
    tenant: u64,
    table: u64,
    pinned: &PinnedGenerationRef,
    get: impl Fn(&[u8]) -> Result<Option<Vec<u8>>>,
) -> Result<CatalogSnapshot<'a>> {
    let pin = validate_pin(get, None, tenant, table, pinned.generation)?;
    if pin.digest != pinned.manifest_digest {
        return Err(invalid("pinned generation digest mismatch"));
    }
    let schema = decode(&pin.schema)?;
    Ok(CatalogSnapshot {
        view,
        tenant,
        table,
        schema,
        generation: pin.head.generation,
        block_count: pin.head.block_count,
        block_indexed_count: pin.head.block_indexed_count,
    })
}

pub(crate) fn has_catalog(view: &ReadTransaction, tenant: u64, table: u64) -> Result<bool> {
    Ok(view.column_get(head_key(tenant, table))?.is_some())
}

// Only a table explicitly recorded by the SQL writer may use this check.
// Validate both the absent committed identity and the staged empty directory.
pub(crate) fn validate_private_new_table(
    tx: &WriteTransaction,
    tenant: u64,
    table: u64,
    sql_schema: &crate::types::Schema,
) -> Result<()> {
    let snapshot = tx.column_read_snapshot();
    for kind in [
        KeyKind::Table,
        KeyKind::Block,
        KeyKind::Column,
        KeyKind::Row,
        KeyKind::Index,
        KeyKind::RowPosition,
        KeyKind::Overlay,
    ] {
        let prefix = table_prefix(kind, tenant, table);
        if snapshot
            .column_page(&prefix, &prefix, 1)?
            .next()
            .transpose()?
            .is_some()
        {
            return Err(invalid(
                "private column table identity conflicts with committed catalog",
            ));
        }
    }
    if tx.column_get(layout_key(tenant, table))?.as_deref() != Some(&[1]) {
        return Err(invalid(
            "private column table identity conflicts with committed catalog",
        ));
    }
    let head: Head = load_tx(tx, &head_key(tenant, table))?;
    let schema: SchemaVersion = load_tx(tx, &schema_key(tenant, table, head.schema_version))?;
    schema.validate()?;
    let expected = SchemaVersion::new(1, sql_schema.fields.clone(), sql_schema.indexes.clone())?;
    if head.schema_version != 1
        || head.generation != 0
        || head.block_count != 0
        || head.block_indexed_count != 0
        || encode(&schema)? != encode(&expected)?
    {
        return Err(invalid("private column table catalog mismatch"));
    }
    Ok(())
}

pub(crate) fn current_generation_in(
    tx: &WriteTransaction,
    tenant: u64,
    table: u64,
) -> Result<Option<u64>> {
    tx.column_get(head_key(tenant, table))?
        .map(|bytes| decode::<Head>(&bytes).map(|head| head.generation))
        .transpose()
}

pub(crate) fn block_schema(
    view: &ReadTransaction,
    tenant: u64,
    table: u64,
    version: u64,
) -> Result<SchemaVersion> {
    let schema: SchemaVersion = load_snapshot(view, &schema_key(tenant, table, version))?;
    schema.validate()?;
    if schema.version != version {
        return Err(invalid("schema reference mismatch"));
    }
    Ok(schema)
}

pub(crate) fn encoded_block_bytes(block: &BlockMeta) -> Result<usize> {
    if block.block_indexed {
        return HEADER
            .checked_add(binary_block_payload_len(block)?)
            .ok_or_else(|| invalid("catalog record size overflow"));
    }
    struct Counter(usize);
    impl io::Write for Counter {
        fn write(&mut self, bytes: &[u8]) -> Result<usize> {
            self.0 = self
                .0
                .checked_add(bytes.len())
                .ok_or_else(|| io::Error::other("catalog record size overflow"))?;
            Ok(bytes.len())
        }
        fn flush(&mut self) -> Result<()> {
            Ok(())
        }
    }
    let mut counter = Counter(HEADER);
    serde_json::to_writer(&mut counter, block).map_err(|error| invalid(error.to_string()))?;
    Ok(counter.0)
}

pub(crate) fn validate_block_meta(block: &BlockMeta, schema: &SchemaVersion) -> Result<()> {
    validate_block(block, schema)
}

/// Fetch and validate a projected column when it is actually needed.
pub(crate) fn read_column(
    view: &ReadTransaction,
    tenant: u64,
    table: u64,
    block: u64,
    reference: &ColumnRef,
    budget: usize,
) -> Result<Vec<u8>> {
    read_column_with_io(view, tenant, table, block, reference, budget, None)
}

pub(crate) fn read_column_with_io(
    view: &ReadTransaction,
    tenant: u64,
    table: u64,
    block: u64,
    reference: &ColumnRef,
    budget: usize,
    io: Option<&super::column_engine_read::ScanIo<'_>>,
) -> Result<Vec<u8>> {
    read_column_with_io_observed(
        view, tenant, table, block, reference, budget, io, None, false,
    )
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn read_column_with_io_observed(
    view: &ReadTransaction,
    tenant: u64,
    table: u64,
    block: u64,
    reference: &ColumnRef,
    budget: usize,
    io: Option<&super::column_engine_read::ScanIo<'_>>,
    observed: Option<&std::cell::Cell<(bool, usize)>>,
    diagnostic: bool,
) -> Result<Vec<u8>> {
    let size = usize::try_from(reference.bytes)
        .map_err(|_| invalid("column payload length exceeds address space"))?;
    if size > budget {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "column payload exceeds budget",
        ));
    }
    let key = column_key(tenant, table, block, reference.column_id);
    // The small location record may be larger than a tiny MCOL payload.
    let bytes = view
        .column_get_bounded_with_io(key, size.max(1024), io)?
        .ok_or_else(|| invalid("missing published column location"))?;
    let marker = view.column_get_bounded_with_io(object_block_key(tenant, table, block), 1, io)?;
    let location = resolve_location(marker.as_deref(), &bytes, block, reference)?;
    if let Some(observed) = observed {
        observed.set((
            location.is_some(),
            marker.as_ref().map_or(0, Vec::len) + if location.is_some() { bytes.len() } else { 0 },
        ));
    }
    let payload = match location {
        None => {
            if diagnostic {
                crate::scan_diagnostic::object_read(|c| {
                    c.inline_payload_bytes =
                        c.inline_payload_bytes.saturating_add(bytes.len() as u64)
                });
            }
            check_inline_payload(bytes, reference)
        }
        Some(location) => read_object_column_with_io(view, &location, reference, budget, io),
    }?;
    if payload.starts_with(b"MCOL") && payload.get(9) == Some(&2) {
        let version = scan_format_version(view, io)?.unwrap_or(1);
        if version < COMPRESSED_MCOL_FORMAT_VERSION {
            return Err(invalid("compressed MCOL requires database format 87"));
        }
    }
    Ok(payload)
}

/// Bound and charge location metadata as well as the encoded payload.
pub(crate) fn read_column_accounted(
    view: &ReadTransaction,
    tenant: u64,
    table: u64,
    block: u64,
    reference: &ColumnRef,
    budget: usize,
) -> Result<(Vec<u8>, usize)> {
    read_column_accounted_observed(view, tenant, table, block, reference, budget, None)
}

pub(crate) fn read_column_accounted_observed(
    view: &ReadTransaction,
    tenant: u64,
    table: u64,
    block: u64,
    reference: &ColumnRef,
    budget: usize,
    observed: Option<&std::cell::Cell<(bool, usize)>>,
) -> Result<(Vec<u8>, usize)> {
    let exhausted = || io::Error::new(io::ErrorKind::InvalidInput, "column payload exceeds budget");
    if reference.bytes > budget as u64 {
        return Err(exhausted());
    }
    let get = |key: Vec<u8>, limit| {
        view.column_get_bounded(key, limit).map_err(|error| {
            if error.kind() == io::ErrorKind::InvalidData
                && error.to_string() == "column engine value exceeds read bound"
            {
                exhausted()
            } else {
                error
            }
        })
    };
    let bytes = get(
        column_key(tenant, table, block, reference.column_id),
        budget,
    )?
    .ok_or_else(|| invalid("missing published column location"))?;
    let marker = get(object_block_key(tenant, table, block), budget - bytes.len())?;
    let marker_len = marker.as_ref().map_or(0, Vec::len);
    let location = resolve_location(marker.as_deref(), &bytes, block, reference)?;
    if let Some(observed) = observed {
        observed.set((
            location.is_some(),
            marker_len + if location.is_some() { bytes.len() } else { 0 },
        ));
    }
    let (payload, overhead) = match location {
        None => {
            if observed.is_some() {
                crate::scan_diagnostic::object_read(|c| {
                    c.inline_payload_bytes =
                        c.inline_payload_bytes.saturating_add(bytes.len() as u64)
                });
            }
            (check_inline_payload(bytes, reference)?, marker_len)
        }
        Some(location) => {
            let overhead = bytes.len() + marker_len;
            if reference.bytes > (budget - overhead) as u64 {
                return Err(exhausted());
            }
            let (payload, directory_used) =
                read_object_column_accounted(view, &location, reference, budget - overhead)?;
            (payload, overhead + directory_used)
        }
    };
    if payload.starts_with(b"MCOL") && payload.get(9) == Some(&2) {
        let format = view.open_table(crate::storage::FORMAT)?;
        let version = format.get("version")?.map_or(1, |v| v.value());
        if version < COMPRESSED_MCOL_FORMAT_VERSION {
            return Err(invalid("compressed MCOL requires database format 87"));
        }
    }
    Ok((payload, overhead))
}

fn read_object_column(
    view: &ReadTransaction,
    location: &ObjectLocation,
    reference: &ColumnRef,
    budget: usize,
) -> Result<Vec<u8>> {
    read_object_column_with_io(view, location, reference, budget, None)
}

fn read_object_column_with_io(
    view: &ReadTransaction,
    location: &ObjectLocation,
    reference: &ColumnRef,
    budget: usize,
    io: Option<&super::column_engine_read::ScanIo<'_>>,
) -> Result<Vec<u8>> {
    let objects = super::column_engine_read::scan_io(io, || {
        super::column_objects::ColumnObjects::open(view.column_object_root()?)
    })?;
    let range = super::column_objects::ObjectRange {
        object_id: location.object_id,
        block_id: location.block_id,
        column_id: location.column_id,
        offset: location.offset,
        len: location.len,
        checksum: location.checksum,
        directory_index: location.directory_index,
    };
    check_payload(Some(objects.read_with_io(&range, budget, io)?), reference)
}

fn read_object_column_accounted(
    view: &ReadTransaction,
    location: &ObjectLocation,
    reference: &ColumnRef,
    budget: usize,
) -> Result<(Vec<u8>, usize)> {
    let objects = super::column_objects::ColumnObjects::open(view.column_object_root()?)?;
    let range = super::column_objects::ObjectRange {
        object_id: location.object_id,
        block_id: location.block_id,
        column_id: location.column_id,
        offset: location.offset,
        len: location.len,
        checksum: location.checksum,
        directory_index: location.directory_index,
    };
    let (payload, used) = objects.read_accounted(&range, budget)?;
    Ok((check_payload(Some(payload), reference)?, used))
}

/// Validate every persistent SQL relation against the same pre-start snapshot.
/// One block and at most 16 MiB of column data are held at a time.
pub(crate) fn inspect_sql_catalog(tx: &WriteTransaction, version: u64) -> Result<()> {
    let snapshot = tx.column_read_snapshot();
    let sql = tx.open_table(crate::storage::CATALOG)?;
    for entry in sql.iter()? {
        let (key, value) = entry?;
        let schema: crate::types::Schema = serde_json::from_slice(value.value())
            .map_err(|error| invalid(format!("invalid SQL catalog: {error}")))?;
        let Some(table) = schema.id else { continue };
        let name = key.value();
        let tenant = if let Some(rest) = name.strip_prefix('\u{1}') {
            let (id, _) = rest
                .split_once('/')
                .ok_or_else(|| invalid("invalid catalog tenant key"))?;
            if id.len() != 16 {
                return Err(invalid("invalid catalog tenant key"));
            }
            u64::from_str_radix(id, 16).map_err(|_| invalid("invalid catalog tenant key"))?
        } else {
            0
        };
        match snapshot.column_get(layout_key(tenant, table))?.as_deref() {
            None => {}
            Some([1]) => {
                if !matches!(
                    version,
                    AUTHORITATIVE_FORMAT_VERSION
                        | HOT_V2_FORMAT_VERSION
                        | BLOCK_INDEX_FORMAT_VERSION
                        | COMPRESSED_MCOL_FORMAT_VERSION
                        | NAMED_SNAPSHOT_FORMAT_VERSION
                ) {
                    return Err(invalid("column layout requires supported database format"));
                }
                inspect_table(snapshot, tenant, table, 1, crate::types::MAX_SCAN)?;
            }
            Some(_) => return Err(invalid("unknown or damaged table layout marker")),
        }
    }
    Ok(())
}

/// Validate the published directory on one snapshot, with bounded pages and
/// column reads. This is an explicit per-table startup/inspection primitive;
/// the SQL owner must enumerate tables and call it before enabling the layout.
pub(crate) fn inspect_table(
    view: &ReadTransaction,
    tenant: u64,
    table: u64,
    page_size: usize,
    column_budget: usize,
) -> Result<()> {
    let catalog = catalog_snapshot(view, tenant, table)?;
    let mut pages = catalog.block_pages();
    loop {
        let blocks = pages.next_page(page_size)?;
        if blocks.is_empty() {
            break;
        }
        for block in blocks {
            let schema = block_schema(view, tenant, table, block.schema_version)?;
            for reference in &block.columns {
                let bytes = read_column(
                    view,
                    tenant,
                    table,
                    block.block_id,
                    reference,
                    column_budget,
                )?;
                if bytes.starts_with(b"MCOL") && bytes.get(9) == Some(&2) {
                    let kind = if reference.column_id < super::column_format::FIRST_USER_COLUMN {
                        &crate::types::Kind::Uint64
                    } else {
                        &schema
                            .columns
                            .iter()
                            .find(|column| column.id == reference.column_id)
                            .ok_or_else(|| invalid("unknown compressed column identity"))?
                            .field
                            .kind
                    };
                    let values = super::column_format::decode_column_bounded(
                        kind,
                        schema.version,
                        &bytes,
                        column_budget,
                    )
                    .map_err(|error| invalid(error.message))?;
                    if values.len() != block.rows as usize {
                        return Err(invalid("compressed column row count mismatch"));
                    }
                }
            }
        }
    }
    Ok(())
}

// Root mutations acquire this same key. D must also synchronize active view
// registration and any GC watermark advance with this lock before deletion.
const TABLE_RETENTION: u8 = 2;

fn retention_key(tenant: u64, table: u64) -> Vec<u8> {
    let mut key = table_prefix(KeyKind::Table, tenant, table);
    key.push(TABLE_RETENTION);
    key
}
fn retirement_key(tenant: u64, table: u64, task: u64) -> Vec<u8> {
    let mut key = table_prefix(KeyKind::Table, tenant, table);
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
    /// Lowest generally retainable sequence. Named roots independently pin
    /// their exact generation while constraining this floor to their read sequence.
    pub floor: u64,
    pub roots: BTreeMap<String, RetentionRoot>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    named: BTreeMap<u64, NamedSnapshotRoot>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub(crate) struct NamedSnapshotRoot {
    pub read_seq: u64,
    pub pinned: PinnedGenerationRef,
    pub private_row_count: u64,
    pub private_overlay_count: u64,
    pub private_digest: [u8; 32],
}

pub(crate) fn retain_named(
    tx: &WriteTransaction,
    tenant: u64,
    table: u64,
    snapshot_id: u64,
    mut root: NamedSnapshotRoot,
) -> Result<()> {
    tx.require_column_exclusive()?;
    if snapshot_id == 0 {
        return Err(invalid("invalid snapshot ID"));
    }
    let mut retention = lock_retention(tx, tenant, table)?;
    if root.read_seq < retention.floor {
        return Err(invalid("root predates retention floor"));
    }
    if root.read_seq != super::column_mvcc::gc_watermark(tx.column_read_snapshot())?.unwrap_or(0) {
        return Err(invalid("root differs from committed watermark"));
    }
    let head_bytes = tx
        .column_lock(head_key(tenant, table))?
        .ok_or_else(|| invalid("missing column head"))?;
    let head: Head = decode(&head_bytes)?;
    if head.generation != root.pinned.generation {
        return Err(invalid("root differs from current generation"));
    }
    match tx
        .column_read_snapshot()
        .column_get(head_key(tenant, table))?
    {
        Some(bytes) if bytes == head_bytes => {}
        None if head.generation == 0 && head.block_count == 0 => {}
        _ => return Err(invalid("root generation differs from transaction baseline")),
    }
    let pin = validate_pin(
        |key| tx.column_get(key),
        Some(tx.column_read_snapshot()),
        tenant,
        table,
        root.pinned.generation,
    )?;
    if pin.digest != root.pinned.manifest_digest {
        return Err(invalid("named root digest mismatch"));
    }
    validate_frozen_links(|key| tx.column_get(key), tenant, table, snapshot_id, &pin)?;
    visit_frozen_with(
        |key| tx.column_get(key),
        tenant,
        table,
        snapshot_id,
        |_| Ok(()),
        |overlay| {
            let view = tx.column_read_snapshot();
            validate_overlay_slot(
                view,
                &catalog_snapshot(view, tenant, table)?,
                tenant,
                table,
                &overlay,
            )
        },
    )?;
    let (rows, overlays, digest) =
        frozen_summary(|key| tx.column_get(key), tenant, table, snapshot_id)?;
    root.private_row_count = rows;
    root.private_overlay_count = overlays;
    root.private_digest = digest;
    let name = root_key(RootKind::NamedSnapshot, &snapshot_id.to_string());
    if let Some(existing) = retention.named.get(&snapshot_id) {
        if existing == &root
            && retention.roots.get(&name)
                == Some(&RetentionRoot {
                    kind: RootKind::NamedSnapshot,
                    read_seq: root.read_seq,
                })
        {
            return Ok(());
        }
        return Err(invalid("named root already exists"));
    }
    if retention.roots.contains_key(&name) {
        return Err(invalid("retention root already exists"));
    }
    retention.roots.insert(
        name,
        RetentionRoot {
            kind: RootKind::NamedSnapshot,
            read_seq: root.read_seq,
        },
    );
    retention.named.insert(snapshot_id, root);
    upgrade_snapshot_format(tx)?;
    tx.column_put(retention_key(tenant, table), encode(&retention)?)
}

pub(crate) fn release_named(
    tx: &WriteTransaction,
    tenant: u64,
    table: u64,
    snapshot_id: u64,
) -> Result<()> {
    let mut retention = lock_retention(tx, tenant, table)?;
    let root = retention
        .named
        .remove(&snapshot_id)
        .ok_or_else(|| invalid("unknown named root"))?;
    let name = root_key(RootKind::NamedSnapshot, &snapshot_id.to_string());
    if retention.roots.remove(&name)
        != Some(RetentionRoot {
            kind: RootKind::NamedSnapshot,
            read_seq: root.read_seq,
        })
    {
        return Err(invalid("named root mismatch"));
    }
    clear_frozen_records(tx, tenant, table, snapshot_id)?;
    if !retention
        .named
        .values()
        .any(|other| other.pinned.generation == root.pinned.generation)
    {
        let pin = validate_pin(
            |key| tx.column_get(key),
            None,
            tenant,
            table,
            root.pinned.generation,
        )?;
        if pin.digest != root.pinned.manifest_digest {
            return Err(invalid("named root digest mismatch"));
        }
        for segment in 0..=pin.segments {
            tx.column_delete(super::column_format::pinned_generation_key(
                tenant,
                table,
                root.pinned.generation,
                segment,
            ))?;
        }
    }
    tx.column_put(retention_key(tenant, table), encode(&retention)?)
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub(crate) struct FrozenRow {
    pub row_id: u64,
    pub sort_key: Vec<u8>,
    pub row: Option<crate::types::Row>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub(crate) struct FrozenOverlay {
    pub block_id: u64,
    pub offset: u32,
    pub row_id: u64,
}

#[derive(Serialize, Deserialize)]
struct FrozenValue<T> {
    tenant: u64,
    table: u64,
    snapshot: u64,
    value: T,
}

#[derive(Default, Serialize, Deserialize)]
struct FrozenIndex<T: Ord> {
    tenant: u64,
    table: u64,
    snapshot: u64,
    keys: BTreeSet<T>,
}

fn frozen_index_key(tenant: u64, table: u64, snapshot: u64, tag: u8) -> Vec<u8> {
    let mut key = table_prefix(KeyKind::Table, tenant, table);
    key.push(tag);
    key.extend_from_slice(&snapshot.to_be_bytes());
    key
}

fn frozen_index<T: Ord + DeserializeOwned>(
    bytes: Option<Vec<u8>>,
    magic: &[u8; 4],
    tenant: u64,
    table: u64,
    snapshot: u64,
) -> Result<FrozenIndex<T>> {
    let index: FrozenIndex<T> = match bytes {
        Some(bytes) => decode_snapshot_record(magic, &bytes)?,
        None => FrozenIndex {
            tenant,
            table,
            snapshot,
            keys: BTreeSet::new(),
        },
    };
    if snapshot == 0 || index.tenant != tenant || index.table != table || index.snapshot != snapshot
    {
        return Err(invalid("invalid frozen index identity"));
    }
    Ok(index)
}

pub(crate) fn write_frozen_row(
    tx: &WriteTransaction,
    tenant: u64,
    table: u64,
    snapshot: u64,
    row: FrozenRow,
) -> Result<()> {
    use super::column_format::{TABLE_FROZEN_ROW, frozen_row_key};
    if row.row_id == 0 {
        return Err(invalid("invalid frozen row ID"));
    }
    let retention = lock_retention(tx, tenant, table)?;
    if retention.named.contains_key(&snapshot)
        || retention
            .roots
            .contains_key(&root_key(RootKind::NamedSnapshot, &snapshot.to_string()))
    {
        return Err(invalid("named snapshot is already frozen"));
    }
    let index_key = frozen_index_key(tenant, table, snapshot, TABLE_FROZEN_ROW);
    let mut index: FrozenIndex<u64> = frozen_index(
        tx.column_lock(&index_key)?,
        b"MPR1",
        tenant,
        table,
        snapshot,
    )?;
    index.keys.insert(row.row_id);
    let key = frozen_row_key(tenant, table, snapshot, row.row_id);
    let value = FrozenValue {
        tenant,
        table,
        snapshot,
        value: row,
    };
    let encoded = encode_snapshot_record(b"MPR1", &value)?;
    if tx.column_get(&key)?.is_some_and(|old| old != encoded) {
        return Err(invalid("frozen row already differs"));
    }
    upgrade_snapshot_format(tx)?;
    tx.column_put(key, encoded)?;
    tx.column_put(index_key, encode_snapshot_record(b"MPR1", &index)?)
}

pub(crate) fn write_frozen_overlay(
    tx: &WriteTransaction,
    tenant: u64,
    table: u64,
    snapshot: u64,
    overlay: FrozenOverlay,
) -> Result<()> {
    use super::column_format::{TABLE_FROZEN_OVERLAY, frozen_overlay_key};
    if overlay.block_id == 0 || overlay.row_id == 0 {
        return Err(invalid("invalid frozen overlay identity"));
    }
    let retention = lock_retention(tx, tenant, table)?;
    if retention.named.contains_key(&snapshot)
        || retention
            .roots
            .contains_key(&root_key(RootKind::NamedSnapshot, &snapshot.to_string()))
    {
        return Err(invalid("named snapshot is already frozen"));
    }
    let view = tx.column_read_snapshot();
    validate_overlay_slot(
        view,
        &catalog_snapshot(view, tenant, table)?,
        tenant,
        table,
        &overlay,
    )?;
    let index_key = frozen_index_key(tenant, table, snapshot, TABLE_FROZEN_OVERLAY);
    let mut index: FrozenIndex<(u64, u32)> = frozen_index(
        tx.column_lock(&index_key)?,
        b"MPO1",
        tenant,
        table,
        snapshot,
    )?;
    index.keys.insert((overlay.block_id, overlay.offset));
    let key = frozen_overlay_key(tenant, table, snapshot, overlay.block_id, overlay.offset);
    let value = FrozenValue {
        tenant,
        table,
        snapshot,
        value: overlay,
    };
    let encoded = encode_snapshot_record(b"MPO1", &value)?;
    if tx.column_get(&key)?.is_some_and(|old| old != encoded) {
        return Err(invalid("frozen overlay already differs"));
    }
    upgrade_snapshot_format(tx)?;
    tx.column_put(key, encoded)?;
    tx.column_put(index_key, encode_snapshot_record(b"MPO1", &index)?)
}

fn validate_overlay_slot(
    view: &ReadTransaction,
    catalog: &CatalogSnapshot<'_>,
    tenant: u64,
    table: u64,
    overlay: &FrozenOverlay,
) -> Result<()> {
    validate_overlay_slot_checked(
        view,
        catalog,
        tenant,
        table,
        overlay,
        || Ok(()),
        usize::MAX,
        &std::cell::Cell::new(0),
    )
}

#[allow(clippy::too_many_arguments)]
fn validate_overlay_slot_checked(
    view: &ReadTransaction,
    catalog: &CatalogSnapshot<'_>,
    tenant: u64,
    table: u64,
    overlay: &FrozenOverlay,
    check: impl Fn() -> Result<()>,
    budget: usize,
    used: &std::cell::Cell<usize>,
) -> Result<()> {
    check()?;
    let key = block_key(tenant, table, catalog.generation, overlay.block_id);
    let bytes = budgeted_get(view, &key, budget, used)?
        .ok_or_else(|| invalid("frozen overlay block missing"))?;
    let block = decode_block(&bytes)?;
    let mut schemas = BTreeMap::new();
    if block.schema_version != catalog.schema.version {
        check()?;
        let bytes = budgeted_get(
            view,
            &schema_key(tenant, table, block.schema_version),
            budget,
            used,
        )?
        .ok_or_else(|| invalid("missing block schema"))?;
        let schema: SchemaVersion = decode(&bytes)?;
        schema.validate()?;
        if schema.version != block.schema_version {
            return Err(invalid("schema reference mismatch"));
        }
        schemas.insert(block.schema_version, schema);
    }
    let block = catalog.decode_validated_block(overlay.block_id, &bytes, &mut schemas, None)?;
    check()?;
    let reference = block
        .columns
        .iter()
        .find(|column| column.column_id == super::column_format::ROW_ID_COLUMN)
        .ok_or_else(|| invalid("missing hidden row ID column"))?;
    let (bytes, overhead) = read_column_accounted(
        view,
        tenant,
        table,
        block.block_id,
        reference,
        budget.saturating_sub(used.get()),
    )
    .map_err(|error| {
        if error.kind() == io::ErrorKind::InvalidInput
            && error.to_string().contains("exceeds budget")
        {
            io::Error::other(crate::types::GenerationBudgetExceeded(
                "historical scan budget exceeded",
            ))
        } else {
            error
        }
    })?;
    used.set(used.get() + bytes.len() + overhead);
    let actual = super::column_format::decode_column_cell_at(
        &crate::types::Kind::Uint64,
        block.schema_version,
        &bytes,
        block.rows,
        overlay.offset,
        budget.saturating_sub(used.get()),
    )
    .map_err(|error| {
        if error.code == 1037 {
            io::Error::other(crate::types::GenerationBudgetExceeded(
                "historical scan budget exceeded",
            ))
        } else {
            invalid(format!("{error:?}"))
        }
    })?;
    if bytes.len() >= 32 && bytes[9] != 0 {
        let decoded = u32::from_le_bytes(bytes[24..28].try_into().unwrap()) as usize;
        used.set(used.get() + decoded);
    }
    if actual != crate::types::Cell::UInt(overlay.row_id) {
        return Err(invalid("frozen overlay row ID mismatch"));
    }
    Ok(())
}

pub(crate) fn visit_frozen(
    tx: &WriteTransaction,
    tenant: u64,
    table: u64,
    snapshot: u64,
    row_fn: impl FnMut(FrozenRow) -> Result<()>,
    overlay_fn: impl FnMut(FrozenOverlay) -> Result<()>,
) -> Result<()> {
    if let Some(root) = lock_retention(tx, tenant, table)?.named.get(&snapshot) {
        verify_frozen_summary(|key| tx.column_get(key), tenant, table, snapshot, root)?;
    }
    visit_frozen_with(
        |key| tx.column_get(key),
        tenant,
        table,
        snapshot,
        row_fn,
        overlay_fn,
    )
}

pub(crate) fn visit_frozen_snapshot(
    view: &ReadTransaction,
    tenant: u64,
    table: u64,
    snapshot: u64,
    row_fn: impl FnMut(FrozenRow) -> Result<()>,
    overlay_fn: impl FnMut(FrozenOverlay) -> Result<()>,
) -> Result<()> {
    visit_frozen_snapshot_checked(
        view,
        tenant,
        table,
        snapshot,
        || Ok(()),
        usize::MAX,
        &mut 0,
        row_fn,
        overlay_fn,
    )
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn visit_frozen_snapshot_checked(
    view: &ReadTransaction,
    tenant: u64,
    table: u64,
    snapshot: u64,
    check: impl Fn() -> Result<()>,
    budget: usize,
    used: &mut usize,
    row_fn: impl FnMut(FrozenRow) -> Result<()>,
    mut overlay_fn: impl FnMut(FrozenOverlay) -> Result<()>,
) -> Result<()> {
    check()?;
    let spent = std::cell::Cell::new(*used);
    let get = |key: &[u8]| {
        check()?;
        budgeted_get(view, key, budget, &spent)
    };
    let retention = match get(&retention_key(tenant, table))? {
        Some(bytes) => decode(&bytes)?,
        None => Retention::default(),
    };
    let root = retention
        .named
        .get(&snapshot)
        .ok_or_else(|| invalid("missing named snapshot root"))?;
    verify_frozen_summary(get, tenant, table, snapshot, root)?;
    let result = visit_frozen_with(get, tenant, table, snapshot, row_fn, |overlay| {
        check()?;
        let catalog = catalog_snapshot_at_checked(view, tenant, table, &root.pinned, get)?;
        validate_overlay_slot_checked(
            view, &catalog, tenant, table, &overlay, &check, budget, &spent,
        )?;
        overlay_fn(overlay)
    });
    *used = spent.get();
    result
}

// The same RocksDB snapshot was already checked by load_pinned_catalog_checked.
#[allow(clippy::too_many_arguments)]
pub(crate) fn visit_verified_frozen_snapshot(
    reader: NamedSnapshotRead<'_>,
    tenant: u64,
    table: u64,
    snapshot: u64,
    catalog: &CatalogSnapshot<'_>,
    check: impl Fn() -> Result<()>,
    budget: usize,
    used: &mut usize,
    row_fn: impl FnMut(FrozenRow) -> Result<()>,
) -> Result<()> {
    let spent = std::cell::Cell::new(*used);
    let result = visit_frozen_with(
        |key| {
            check()?;
            reader.get(key, budget, &spent)
        },
        tenant,
        table,
        snapshot,
        row_fn,
        |overlay| {
            check()?;
            validate_overlay_slot_checked(
                reader.snapshot(),
                catalog,
                tenant,
                table,
                &overlay,
                &check,
                budget,
                &spent,
            )
        },
    );
    *used = spent.get();
    result
}

fn frozen_summary(
    get: impl Fn(&[u8]) -> Result<Option<Vec<u8>>>,
    tenant: u64,
    table: u64,
    snapshot: u64,
) -> Result<(u64, u64, [u8; 32])> {
    let hash = std::cell::RefCell::new(Sha256::new());
    let rows = std::cell::Cell::new(0u64);
    let overlays = std::cell::Cell::new(0u64);
    visit_frozen_with(
        get,
        tenant,
        table,
        snapshot,
        |row| {
            let bytes = serde_json::to_vec(&row).map_err(|e| invalid(e.to_string()))?;
            let mut hash = hash.borrow_mut();
            hash.update([0]);
            hash.update((bytes.len() as u64).to_be_bytes());
            hash.update(bytes);
            rows.set(rows.get() + 1);
            Ok(())
        },
        |overlay| {
            let bytes = serde_json::to_vec(&overlay).map_err(|e| invalid(e.to_string()))?;
            let mut hash = hash.borrow_mut();
            hash.update([1]);
            hash.update((bytes.len() as u64).to_be_bytes());
            hash.update(bytes);
            overlays.set(overlays.get() + 1);
            Ok(())
        },
    )?;
    Ok((
        rows.get(),
        overlays.get(),
        hash.into_inner().finalize().into(),
    ))
}

fn verify_frozen_summary(
    get: impl Fn(&[u8]) -> Result<Option<Vec<u8>>>,
    tenant: u64,
    table: u64,
    snapshot: u64,
    root: &NamedSnapshotRoot,
) -> Result<()> {
    if frozen_summary(get, tenant, table, snapshot)?
        != (
            root.private_row_count,
            root.private_overlay_count,
            root.private_digest,
        )
    {
        return Err(invalid("frozen private delta summary mismatch"));
    }
    Ok(())
}

fn visit_frozen_with(
    get: impl Fn(&[u8]) -> Result<Option<Vec<u8>>>,
    tenant: u64,
    table: u64,
    snapshot: u64,
    mut row_fn: impl FnMut(FrozenRow) -> Result<()>,
    mut overlay_fn: impl FnMut(FrozenOverlay) -> Result<()>,
) -> Result<()> {
    use super::column_format::{
        TABLE_FROZEN_OVERLAY, TABLE_FROZEN_ROW, frozen_overlay_key, frozen_row_key,
    };
    let rows: FrozenIndex<u64> = frozen_index(
        get(&frozen_index_key(tenant, table, snapshot, TABLE_FROZEN_ROW))?,
        b"MPR1",
        tenant,
        table,
        snapshot,
    )?;
    for row in rows.keys {
        let bytes = get(&frozen_row_key(tenant, table, snapshot, row))?
            .ok_or_else(|| invalid("missing frozen row"))?;
        let value: FrozenValue<FrozenRow> = decode_snapshot_record(b"MPR1", &bytes)?;
        if value.tenant != tenant
            || value.table != table
            || value.snapshot != snapshot
            || value.value.row_id != row
            || row == 0
        {
            return Err(invalid("frozen row identity mismatch"));
        }
        row_fn(value.value)?;
    }
    let overlays: FrozenIndex<(u64, u32)> = frozen_index(
        get(&frozen_index_key(
            tenant,
            table,
            snapshot,
            TABLE_FROZEN_OVERLAY,
        ))?,
        b"MPO1",
        tenant,
        table,
        snapshot,
    )?;
    for (block, offset) in overlays.keys {
        let bytes = get(&frozen_overlay_key(tenant, table, snapshot, block, offset))?
            .ok_or_else(|| invalid("missing frozen overlay"))?;
        let value: FrozenValue<FrozenOverlay> = decode_snapshot_record(b"MPO1", &bytes)?;
        if value.tenant != tenant
            || value.table != table
            || value.snapshot != snapshot
            || value.value.block_id != block
            || value.value.offset != offset
            || block == 0
            || value.value.row_id == 0
        {
            return Err(invalid("frozen overlay identity mismatch"));
        }
        overlay_fn(value.value)?;
    }
    Ok(())
}

fn validate_frozen_links(
    get: impl Fn(&[u8]) -> Result<Option<Vec<u8>>>,
    tenant: u64,
    table: u64,
    snapshot: u64,
    pin: &PinnedHead,
) -> Result<()> {
    let mut block_rows = BTreeMap::new();
    for segment in 1..=pin.segments {
        let bytes = get(&super::column_format::pinned_generation_key(
            tenant,
            table,
            pin.head.generation,
            segment,
        ))?
        .ok_or_else(|| invalid("missing pinned segment"))?;
        let item: PinnedSegment = decode_snapshot_record(b"MPG1", &bytes)?;
        let reference = item
            .references
            .first()
            .ok_or_else(|| invalid("missing pinned block"))?;
        let block =
            decode_block(&get(&reference.key)?.ok_or_else(|| invalid("missing pinned block"))?)?;
        block_rows.insert(block.block_id, block.rows);
    }
    let mut rows = BTreeSet::new();
    let mut overlays = Vec::new();
    visit_frozen_with(
        &get,
        tenant,
        table,
        snapshot,
        |row| {
            rows.insert(row.row_id);
            Ok(())
        },
        |overlay| {
            overlays.push(overlay);
            Ok(())
        },
    )?;
    for overlay in overlays {
        if !rows.contains(&overlay.row_id)
            || !block_rows
                .get(&overlay.block_id)
                .is_some_and(|count| overlay.offset < *count)
        {
            return Err(invalid(
                "frozen overlay does not match pinned rows and blocks",
            ));
        }
    }
    Ok(())
}

pub(crate) fn clear_frozen(
    tx: &WriteTransaction,
    tenant: u64,
    table: u64,
    snapshot: u64,
) -> Result<()> {
    let retention = lock_retention(tx, tenant, table)?;
    if retention.named.contains_key(&snapshot)
        || retention
            .roots
            .contains_key(&root_key(RootKind::NamedSnapshot, &snapshot.to_string()))
    {
        return Err(invalid("cannot clear bound snapshot delta"));
    }
    clear_frozen_records(tx, tenant, table, snapshot)
}

fn clear_frozen_records(
    tx: &WriteTransaction,
    tenant: u64,
    table: u64,
    snapshot: u64,
) -> Result<()> {
    use super::column_format::{
        TABLE_FROZEN_OVERLAY, TABLE_FROZEN_ROW, frozen_overlay_key, frozen_row_key,
    };
    let row_index = frozen_index_key(tenant, table, snapshot, TABLE_FROZEN_ROW);
    let overlay_index = frozen_index_key(tenant, table, snapshot, TABLE_FROZEN_OVERLAY);
    let rows: FrozenIndex<u64> = frozen_index(
        tx.column_lock(&row_index)?,
        b"MPR1",
        tenant,
        table,
        snapshot,
    )?;
    let overlays: FrozenIndex<(u64, u32)> = frozen_index(
        tx.column_lock(&overlay_index)?,
        b"MPO1",
        tenant,
        table,
        snapshot,
    )?;
    visit_frozen(tx, tenant, table, snapshot, |_| Ok(()), |_| Ok(()))?;
    for row in rows.keys {
        tx.column_delete(frozen_row_key(tenant, table, snapshot, row))?;
    }
    for (block, offset) in overlays.keys {
        tx.column_delete(frozen_overlay_key(tenant, table, snapshot, block, offset))?;
    }
    tx.column_delete(row_index)?;
    tx.column_delete(overlay_index)
}
fn lock_retention(tx: &WriteTransaction, tenant: u64, table: u64) -> Result<Retention> {
    match tx.column_lock(retention_key(tenant, table))? {
        Some(bytes) => decode(&bytes),
        None => Ok(Retention::default()),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PositionBeforeNeed {
    None,
    Required { legacy_named_root: bool },
}

pub(crate) fn has_older_pin_for_version(
    tx: &WriteTransaction,
    tenant: u64,
    table: u64,
    begin_seq: u64,
    next_gen: u64,
) -> Result<PositionBeforeNeed> {
    let retention = lock_retention(tx, tenant, table)?;
    let count = retention
        .roots
        .values()
        .filter(|root| root.kind == RootKind::NamedSnapshot)
        .count();
    if count > retention.named.len() {
        return Ok(PositionBeforeNeed::Required {
            legacy_named_root: true,
        });
    }
    if count != retention.named.len()
        || retention.named.iter().any(|(id, root)| {
            retention
                .roots
                .get(&root_key(RootKind::NamedSnapshot, &id.to_string()))
                != Some(&RetentionRoot {
                    kind: RootKind::NamedSnapshot,
                    read_seq: root.read_seq,
                })
        })
    {
        return Err(invalid("unmatched named snapshot root"));
    }
    let needed = retention
        .roots
        .values()
        .any(|root| root.kind != RootKind::NamedSnapshot)
        || retention
            .named
            .values()
            .any(|root| root.read_seq >= begin_seq && root.pinned.generation < next_gen);
    Ok(if needed {
        PositionBeforeNeed::Required {
            legacy_named_root: false,
        }
    } else {
        PositionBeforeNeed::None
    })
}

pub(crate) fn put_position_before(
    tx: &WriteTransaction,
    key: Vec<u8>,
    position: Position,
    legacy_named_root: bool,
) -> Result<()> {
    let encoded = encode_position_before(&key, position)?;
    if tx.column_lock(&key)?.is_some_and(|old| old != encoded) {
        return Err(invalid("position before already differs"));
    }
    if !legacy_named_root {
        upgrade_snapshot_format(tx)?;
    }
    tx.column_put(key, encoded)
}
/// Atomically bind a durable protection to a logical version. A reused name
/// is idempotent only when its complete root is identical.
pub(crate) fn retain(
    tx: &WriteTransaction,
    tenant: u64,
    table: u64,
    name: &str,
    root: RetentionRoot,
) -> Result<()> {
    if name.is_empty() {
        return Err(invalid("empty retention root name"));
    }
    if root.kind == RootKind::NamedSnapshot
        && tx
            .open_table(crate::storage::FORMAT)?
            .get("version")?
            .is_some_and(|version| version.value() >= NAMED_SNAPSHOT_FORMAT_VERSION)
    {
        return Err(invalid("named snapshot roots require retain_named"));
    }
    let mut retention = lock_retention(tx, tenant, table)?;
    let key = root_key(root.kind, name);
    if let Some(previous) = retention.roots.get(&key) {
        if previous == &root {
            return Ok(());
        }
        return Err(invalid("retention root name already exists"));
    }
    if root.read_seq < retention.floor {
        return Err(invalid("root predates retention floor"));
    }
    if super::column_mvcc::gc_watermark(tx.column_read_snapshot())?
        .is_some_and(|watermark| root.read_seq > watermark)
    {
        return Err(invalid("retention root exceeds committed watermark"));
    }
    // Legacy named roots have no manifest and deliberately block GC until release.
    if !history_available(
        tx.column_read_snapshot(),
        tenant,
        table,
        root.read_seq,
        &retention,
    )? && root.kind != RootKind::NamedSnapshot
    {
        return Err(invalid("root predates pruned history"));
    }
    retention.roots.insert(key, root);
    tx.column_put(retention_key(tenant, table), encode(&retention)?)
}
// A regular root protects all history; otherwise verify the head or retirement chain.
fn history_available(
    view: &ReadTransaction,
    tenant: u64,
    table: u64,
    seq: u64,
    retention: &Retention,
) -> Result<bool> {
    if retention
        .roots
        .values()
        .any(|root| root.kind != RootKind::NamedSnapshot && root.read_seq <= seq)
    {
        return Ok(true);
    }
    let Some(watermark) = super::column_mvcc::gc_watermark(view)? else {
        return Ok(true);
    };
    if seq == watermark {
        return Ok(true);
    }
    let head: Head = load_snapshot(view, &head_key(tenant, table))?;
    if head.generation == 0 {
        return Ok(true);
    }
    let mut entries = Vec::new();
    let mut after = None;
    loop {
        let page = retirements(view, tenant, table, after, 128)?;
        if page.is_empty() {
            break;
        }
        after = page.last().map(|entry| entry.task);
        entries.extend(page);
    }
    entries.sort_by_key(|entry| entry.generation);
    if entries.last().is_some_and(|entry| {
        entry.generation.checked_add(1) == Some(head.generation)
            && entry.begin_seq < entry.end_seq
            && entry.end_seq <= seq
    }) {
        return Ok(true);
    }
    let Some(start) = entries
        .iter()
        .position(|entry| entry.begin_seq <= seq && seq < entry.end_seq)
    else {
        return Ok(false);
    };
    let mut generation = entries[start].generation;
    let mut end = entries[start].begin_seq;
    for entry in &entries[start..] {
        if generation >= head.generation {
            break;
        }
        if entry.generation != generation
            || entry.begin_seq != end
            || entry.begin_seq >= entry.end_seq
            || entry.blocks.is_empty()
        {
            return Ok(false);
        }
        for block_id in &entry.blocks {
            let Some(bytes) = view.column_get(block_key(tenant, table, generation, *block_id))?
            else {
                return Ok(false);
            };
            let block = decode_block(&bytes)?;
            if block.block_id != *block_id {
                return Err(invalid("historical block identity mismatch"));
            }
            let schema = block_schema(view, tenant, table, block.schema_version)?;
            validate_block(&block, &schema)?;
            let mut checked = TableReachability::default();
            if mark_block(view, tenant, table, &block, &mut checked).is_err() {
                return Ok(false);
            }
        }
        end = entry.end_seq;
        generation += 1;
    }
    Ok(generation == head.generation)
}

pub(crate) fn release(
    tx: &WriteTransaction,
    tenant: u64,
    table: u64,
    kind: RootKind,
    name: &str,
) -> Result<()> {
    let mut retention = lock_retention(tx, tenant, table)?;
    if kind == RootKind::NamedSnapshot
        && name
            .parse::<u64>()
            .ok()
            .is_some_and(|id| retention.named.contains_key(&id))
    {
        return Err(invalid("named snapshot roots require release_named"));
    }
    if retention.roots.remove(&root_key(kind, name)).is_none() {
        return Err(invalid("unknown retention root"));
    }
    tx.column_put(retention_key(tenant, table), encode(&retention)?)
}
pub(crate) fn retention_snapshot(
    view: &ReadTransaction,
    tenant: u64,
    table: u64,
) -> Result<Retention> {
    match view.column_get(retention_key(tenant, table))? {
        Some(bytes) => decode(&bytes),
        None => Ok(Retention::default()),
    }
}

pub(crate) fn named_root_snapshot(
    view: &ReadTransaction,
    tenant: u64,
    table: u64,
    snapshot: u64,
) -> Result<NamedSnapshotRoot> {
    retention_snapshot(view, tenant, table)?
        .named
        .remove(&snapshot)
        .ok_or_else(|| invalid("missing named snapshot root"))
}

#[derive(Clone, Copy)]
pub(crate) enum NamedSnapshotRead<'a> {
    Committed(&'a ReadTransaction),
    Staged {
        writer: &'a WriteTransaction,
        new_table: bool,
    },
}

impl<'a> NamedSnapshotRead<'a> {
    pub(crate) fn snapshot(self) -> &'a ReadTransaction {
        match self {
            Self::Committed(snapshot) => snapshot,
            Self::Staged { writer, .. } => writer.column_read_snapshot(),
        }
    }

    fn get(
        self,
        key: &[u8],
        budget: usize,
        used: &std::cell::Cell<usize>,
    ) -> Result<Option<Vec<u8>>> {
        use super::column_format::{
            TABLE_FROZEN_OVERLAY, TABLE_FROZEN_ROW, TABLE_PINNED_GENERATION,
        };
        if let Self::Staged { writer, new_table } = self
            && (new_table
                || key.get(1).copied() == Some(KeyKind::Table as u8)
                    && matches!(
                        key.get(18).copied(),
                        Some(
                            TABLE_RETENTION
                                | TABLE_PINNED_GENERATION
                                | TABLE_FROZEN_ROW
                                | TABLE_FROZEN_OVERLAY
                        )
                    ))
        {
            return charge_read(key, budget, used, |limit| {
                writer.column_get_bounded(key, limit)
            });
        }
        budgeted_get(self.snapshot(), key, budget, used)
    }
}

pub(crate) fn staged_named_snapshot_read<'a>(
    writer: &'a WriteTransaction,
    tenant: u64,
    table: u64,
) -> Result<NamedSnapshotRead<'a>> {
    writer.require_column_exclusive()?;
    let new_table = !has_catalog(writer.column_read_snapshot(), tenant, table)?;
    if new_table && !writer.is_new_column_table(tenant, table) {
        return Err(invalid("missing committed snapshot table identity"));
    }
    Ok(NamedSnapshotRead::Staged { writer, new_table })
}

pub(crate) fn load_pinned_catalog<'a>(
    view: &'a ReadTransaction,
    tenant: u64,
    table: u64,
    snapshot: u64,
) -> Result<(u64, CatalogSnapshot<'a>)> {
    load_pinned_catalog_checked(
        NamedSnapshotRead::Committed(view),
        tenant,
        table,
        snapshot,
        || Ok(()),
        usize::MAX,
        &mut 0,
    )
}

pub(crate) fn load_pinned_catalog_checked<'a>(
    reader: NamedSnapshotRead<'a>,
    tenant: u64,
    table: u64,
    snapshot: u64,
    check: impl Fn() -> Result<()>,
    budget: usize,
    used: &mut usize,
) -> Result<(u64, CatalogSnapshot<'a>)> {
    check()?;
    let spent = std::cell::Cell::new(*used);
    let get = |key: &[u8]| {
        check()?;
        reader.get(key, budget, &spent)
    };
    let view = reader.snapshot();
    let retention = match get(&retention_key(tenant, table))? {
        Some(bytes) => decode(&bytes)?,
        None => Retention::default(),
    };
    let root = retention
        .named
        .get(&snapshot)
        .ok_or_else(|| invalid("missing named snapshot root"))?;
    if snapshot == 0
        || root.read_seq < retention.floor
        || retention
            .roots
            .get(&root_key(RootKind::NamedSnapshot, &snapshot.to_string()))
            != Some(&RetentionRoot {
                kind: RootKind::NamedSnapshot,
                read_seq: root.read_seq,
            })
    {
        return Err(invalid("named root mismatch"));
    }
    let watermark = match super::column_mvcc::gc_watermark(view)? {
        Some(watermark) => watermark,
        None if matches!(
            reader,
            NamedSnapshotRead::Staged {
                new_table: true,
                ..
            }
        ) =>
        {
            0
        }
        None => return Err(invalid("missing column watermark")),
    };
    if root.read_seq > watermark
        || matches!(reader, NamedSnapshotRead::Staged { .. }) && root.read_seq != watermark
    {
        return Err(invalid("named root exceeds watermark"));
    }
    verify_frozen_summary(get, tenant, table, snapshot, root)?;
    check()?;
    let catalog = catalog_snapshot_at_checked(view, tenant, table, &root.pinned, get)?;
    if matches!(
        reader,
        NamedSnapshotRead::Staged {
            new_table: true,
            ..
        }
    ) && (catalog.generation != 0 || catalog.block_count != 0)
    {
        return Err(invalid(
            "new snapshot table must have an empty committed baseline",
        ));
    }
    *used = spent.get();
    Ok((root.read_seq, catalog))
}

/// Check committed roots before any maintenance is allowed to run.
pub(crate) fn inspect_named_roots(view: &ReadTransaction) -> Result<()> {
    for (tenant, table) in gc_tables(view)? {
        let retention = retention_snapshot(view, tenant, table)?;
        let mut allowed = BTreeMap::new();
        let named_count = retention
            .roots
            .values()
            .filter(|root| root.kind == RootKind::NamedSnapshot)
            .count();
        if named_count != retention.named.len() {
            return Err(invalid("unmatched named snapshot root"));
        }
        for (snapshot, root) in &retention.named {
            verify_frozen_summary(|key| view.column_get(key), tenant, table, *snapshot, root)?;
            let key = root_key(RootKind::NamedSnapshot, &snapshot.to_string());
            if *snapshot == 0
                || root.read_seq < retention.floor
                || retention.roots.get(&key)
                    != Some(&RetentionRoot {
                        kind: RootKind::NamedSnapshot,
                        read_seq: root.read_seq,
                    })
            {
                return Err(invalid("invalid named snapshot root"));
            }
            let catalog = catalog_snapshot_at(view, tenant, table, &root.pinned)?;
            let pin = validate_pin(
                |key| view.column_get(key),
                None,
                tenant,
                table,
                root.pinned.generation,
            )?;
            allowed.insert(root.pinned.generation, pin.segments);
            let watermark = super::column_mvcc::gc_watermark(view)?
                .ok_or_else(|| invalid("named root without column watermark"))?;
            if root.read_seq > watermark {
                return Err(invalid("named root exceeds watermark"));
            }
            let mut pages = catalog.block_pages();
            let mut block_rows = BTreeMap::new();
            loop {
                let blocks = pages.next_page(128)?;
                if blocks.is_empty() {
                    break;
                }
                for block in blocks {
                    block_rows.insert(block.block_id, block.rows);
                    for reference in &block.columns {
                        read_column(
                            view,
                            tenant,
                            table,
                            block.block_id,
                            reference,
                            crate::types::MAX_SCAN,
                        )?;
                    }
                }
            }
            let mut row_ids = BTreeSet::new();
            let mut overlays = Vec::new();
            visit_frozen_with(
                |key| view.column_get(key),
                tenant,
                table,
                *snapshot,
                |row| {
                    row_ids.insert(row.row_id);
                    Ok(())
                },
                |overlay| {
                    overlays.push(overlay);
                    Ok(())
                },
            )?;
            for overlay in overlays {
                if !row_ids.contains(&overlay.row_id)
                    || !block_rows
                        .get(&overlay.block_id)
                        .is_some_and(|rows| overlay.offset < *rows)
                {
                    return Err(invalid(
                        "frozen overlay does not match pinned rows and blocks",
                    ));
                }
                validate_overlay_slot(view, &catalog, tenant, table, &overlay)?;
            }
            let mut prefix = table_prefix(KeyKind::Table, tenant, table);
            prefix.push(super::column_format::TABLE_POSITION_BEFORE);
            let mut start = prefix.clone();
            let mut selected = BTreeSet::new();
            loop {
                let page: Vec<_> = view
                    .column_page(&prefix, &start, 128)?
                    .collect::<Result<_>>()?;
                if page.is_empty() {
                    break;
                }
                for (key, value) in &page {
                    let (_, _, row, seq, generation) =
                        super::column_format::parse_position_before_key(key)
                            .ok_or_else(|| invalid("invalid position before key"))?;
                    let position = decode_position_before(key, value)?;
                    if seq <= root.read_seq
                        && generation > root.pinned.generation
                        && selected.insert((row, seq))
                        && let Position::Block { block, offset } = position
                        && !block_rows.get(&block).is_some_and(|rows| offset < *rows)
                    {
                        return Err(invalid("position before outside pinned blocks"));
                    }
                }
                start = page.last().unwrap().0.to_vec();
                start.push(0);
            }
        }
        let mut prefix = table_prefix(KeyKind::Table, tenant, table);
        prefix.push(super::column_format::TABLE_POSITION_BEFORE);
        let mut start = prefix.clone();
        loop {
            let page: Vec<_> = view
                .column_page(&prefix, &start, 128)?
                .collect::<Result<_>>()?;
            if page.is_empty() {
                break;
            }
            for (key, value) in &page {
                decode_position_before(key, value)?;
            }
            start = page.last().unwrap().0.to_vec();
            start.push(0);
        }
        let mut prefix = table_prefix(KeyKind::Table, tenant, table);
        prefix.push(super::column_format::TABLE_PINNED_GENERATION);
        let mut start = prefix.clone();
        loop {
            let page: Vec<_> = view
                .column_page(&prefix, &start, 128)?
                .collect::<Result<_>>()?;
            if page.is_empty() {
                break;
            }
            for (key, _) in &page {
                let (_, _, generation, segment) =
                    super::column_format::parse_pinned_generation_key(key)
                        .ok_or_else(|| invalid("invalid pinned generation key"))?;
                if !allowed
                    .get(&generation)
                    .is_some_and(|count| segment <= *count)
                {
                    return Err(invalid("unreferenced pinned generation segment"));
                }
            }
            start = page.last().unwrap().0.to_vec();
            start.push(0);
        }
        for tag in [
            super::column_format::TABLE_FROZEN_ROW,
            super::column_format::TABLE_FROZEN_OVERLAY,
        ] {
            let mut prefix = table_prefix(KeyKind::Table, tenant, table);
            prefix.push(tag);
            let mut start = prefix.clone();
            let mut row_indexes = BTreeMap::new();
            let mut overlay_indexes = BTreeMap::new();
            while let Some(key) = view.column_next_key(&prefix, &start)? {
                if key.len() < 27 {
                    return Err(invalid("invalid frozen key"));
                }
                let snapshot = u64::from_be_bytes(key[19..27].try_into().unwrap());
                if !retention.named.contains_key(&snapshot) {
                    return Err(invalid("unreferenced frozen snapshot"));
                }
                let index_key = frozen_index_key(tenant, table, snapshot, tag);
                if tag == super::column_format::TABLE_FROZEN_ROW {
                    if let std::collections::btree_map::Entry::Vacant(entry) =
                        row_indexes.entry(snapshot)
                    {
                        let index: FrozenIndex<u64> = frozen_index(
                            view.column_get(&index_key)?,
                            b"MPR1",
                            tenant,
                            table,
                            snapshot,
                        )?;
                        entry.insert(index);
                    }
                    if key.len() != 27 {
                        let (_, _, _, row) = super::column_format::parse_frozen_row_key(&key)
                            .ok_or_else(|| invalid("invalid frozen row key"))?;
                        if !row_indexes[&snapshot].keys.contains(&row) {
                            return Err(invalid("unindexed frozen row"));
                        }
                    }
                } else {
                    if let std::collections::btree_map::Entry::Vacant(entry) =
                        overlay_indexes.entry(snapshot)
                    {
                        let index: FrozenIndex<(u64, u32)> = frozen_index(
                            view.column_get(&index_key)?,
                            b"MPO1",
                            tenant,
                            table,
                            snapshot,
                        )?;
                        entry.insert(index);
                    }
                    if key.len() != 27 {
                        let (_, _, _, block, offset) =
                            super::column_format::parse_frozen_overlay_key(&key)
                                .ok_or_else(|| invalid("invalid frozen overlay key"))?;
                        if !overlay_indexes[&snapshot].keys.contains(&(block, offset)) {
                            return Err(invalid("unindexed frozen overlay"));
                        }
                    }
                }
                start = key;
                start.push(0);
            }
        }
    }
    Ok(())
}

/// Enumerate named roots through the column catalog owner after its normal
/// integrity inspection, so the SQL owner can verify membership both ways.
pub(crate) fn visit_named_roots(
    view: &ReadTransaction,
    mut visit: impl FnMut(u64, u64, u64, &NamedSnapshotRoot, &SchemaVersion) -> Result<()>,
) -> Result<()> {
    for (tenant, table) in gc_tables(view)? {
        let retention = retention_snapshot(view, tenant, table)?;
        for (id, root) in &retention.named {
            let pinned = catalog_snapshot_at(view, tenant, table, &root.pinned)?;
            visit(tenant, table, *id, root, &pinned.schema)?;
        }
    }
    Ok(())
}
fn next_table_prefix(prefix: &[u8; 2], table_prefix: &[u8]) -> Option<Vec<u8>> {
    let mut next = table_prefix.to_vec();
    let index = next.iter().rposition(|byte| *byte != u8::MAX)?;
    next[index] += 1;
    next.truncate(index + 1);
    next.starts_with(prefix).then_some(next)
}

/// List every table owning column metadata, including tables no longer in SQL's
/// current catalog. Missing heads are damage, never evidence of unreachability.
fn gc_tables(view: &ReadTransaction) -> Result<BTreeSet<(u64, u64)>> {
    let prefix = [1, KeyKind::Table as u8];
    let mut start = prefix.to_vec();
    let mut tables = BTreeSet::new();
    while let Some(key) = view.column_next_key(&prefix, &start)? {
        if key.len() < 19 {
            return Err(invalid("invalid column table metadata key"));
        }
        tables.insert((
            u64::from_be_bytes(key[2..10].try_into().unwrap()),
            u64::from_be_bytes(key[10..18].try_into().unwrap()),
        ));
        let Some(next) = next_table_prefix(&prefix, &key[..18]) else {
            break;
        };
        start = next;
    }
    let mut checked = BTreeSet::new();
    for kind in KeyKind::Block as u8..=KeyKind::Overlay as u8 {
        let prefix = [1, kind];
        let mut start = prefix.to_vec();
        while let Some(key) = view.column_next_key(&prefix, &start)? {
            if key.len() < 18 {
                return Err(invalid("invalid physical column key"));
            }
            let tenant = u64::from_be_bytes(key[2..10].try_into().unwrap());
            let table = u64::from_be_bytes(key[10..18].try_into().unwrap());
            if checked.insert((tenant, table))
                && (!tables.contains(&(tenant, table))
                    || view.column_get(head_key(tenant, table))?.is_none())
            {
                return Err(invalid("physical column key without table head"));
            }
            let Some(next) = next_table_prefix(&prefix, &key[..18]) else {
                break;
            };
            start = next;
        }
    }
    Ok(tables)
}

#[derive(Default)]
struct TableReachability {
    generations: BTreeSet<u64>,
    blocks: BTreeSet<u64>,
    block_entries: BTreeMap<u64, usize>,
    objects: BTreeSet<u64>,
    floor: u64,
    preserve_history: bool,
    has_named: bool,
}

struct Reachability {
    tables: BTreeMap<(u64, u64), TableReachability>,
}

fn mark_block(
    view: &ReadTransaction,
    tenant: u64,
    table: u64,
    block: &BlockMeta,
    reachable: &mut TableReachability,
) -> Result<()> {
    reachable.blocks.insert(block.block_id);
    let marker = view.column_get(object_block_key(tenant, table, block.block_id))?;
    for reference in &block.columns {
        let bytes = view
            .column_get(column_key(
                tenant,
                table,
                block.block_id,
                reference.column_id,
            ))?
            .ok_or_else(|| invalid("missing published column location"))?;
        match resolve_location(marker.as_deref(), &bytes, block.block_id, reference)? {
            Some(location) => {
                read_object_column(view, &location, reference, crate::types::MAX_SCAN)?;
                reachable.objects.insert(location.object_id);
            }
            None => {
                check_payload(Some(bytes), reference)?;
            }
        }
    }
    Ok(())
}

fn mark_catalog(
    catalog: &CatalogSnapshot<'_>,
    budget: usize,
    reachable: &mut TableReachability,
) -> Result<()> {
    reachable.generations.insert(catalog.generation);
    let mut pages = catalog.block_pages();
    loop {
        let blocks = pages.next_page(budget)?;
        if blocks.is_empty() {
            break;
        }
        for block in blocks {
            mark_block(
                catalog.view,
                catalog.tenant,
                catalog.table,
                &block,
                reachable,
            )?;
        }
    }
    Ok(())
}

fn mark_live_and_named(view: &ReadTransaction, budget: usize) -> Result<Reachability> {
    if budget == 0 {
        return Err(invalid("zero GC page budget"));
    }
    let watermark = super::column_mvcc::gc_watermark(view)?
        .ok_or_else(|| invalid("missing column watermark"))?;
    // Legacy named roots have no frozen directory and cannot be proved safe.
    for (tenant, table) in gc_tables(view)? {
        let retention = retention_snapshot(view, tenant, table)?;
        if retention
            .roots
            .values()
            .filter(|r| r.kind == RootKind::NamedSnapshot)
            .count()
            != retention.named.len()
            && view
                .open_table(crate::storage::FORMAT)?
                .get("version")?
                .map_or(1, |v| v.value())
                < NAMED_SNAPSHOT_FORMAT_VERSION
        {
            return Err(io::Error::new(
                io::ErrorKind::WouldBlock,
                "legacy named root prevents GC",
            ));
        }
    }
    inspect_named_roots(view)?;
    let mut tables = BTreeMap::new();
    for (tenant, table) in gc_tables(view)? {
        let retention = retention_snapshot(view, tenant, table)?;
        if retention.roots.iter().any(|(name, root)| {
            let prefix = root_key(root.kind, "");
            name.strip_prefix(&prefix).is_none_or(str::is_empty)
        }) {
            return Err(invalid("unknown retention root owner"));
        }
        if retention.floor > watermark
            || retention
                .roots
                .values()
                .any(|root| root.read_seq > watermark || root.read_seq < retention.floor)
        {
            return Err(invalid("invalid retention watermark"));
        }
        let mut reachable = TableReachability {
            floor: retention
                .roots
                .values()
                .map(|root| root.read_seq)
                .min()
                .unwrap_or(watermark),
            has_named: !retention.named.is_empty(),
            preserve_history: retention
                .roots
                .values()
                .any(|root| root.kind != RootKind::NamedSnapshot),
            ..Default::default()
        };
        mark_catalog(
            &catalog_snapshot(view, tenant, table)?,
            budget,
            &mut reachable,
        )?;
        for root in retention.named.values() {
            mark_catalog(
                &catalog_snapshot_at(view, tenant, table, &root.pinned)?,
                budget,
                &mut reachable,
            )?;
        }
        // Other durable roots lack a generation manifest; retain and validate all
        // historical directories of that table until their owner releases them.
        {
            let mut owned_columns = BTreeSet::new();
            let prefix = table_prefix(KeyKind::Block, tenant, table);
            let mut start = prefix.clone();
            while let Some(key) = view.column_next_key(&prefix, &start)? {
                if key.len() != 34 {
                    return Err(invalid("invalid block directory key"));
                }
                let generation = u64::from_be_bytes(key[18..26].try_into().unwrap());
                let block_id = u64::from_be_bytes(key[26..34].try_into().unwrap());
                *reachable.block_entries.entry(block_id).or_default() += 1;
                let block = decode_block(
                    &view
                        .column_get(&key)?
                        .ok_or_else(|| invalid("missing historical block"))?,
                )?;
                let schema = block_schema(view, tenant, table, block.schema_version)?;
                if block.block_id != block_id {
                    return Err(invalid("historical block identity mismatch"));
                }
                validate_block(&block, &schema)?;
                if reachable.preserve_history
                    || reachable.generations.contains(&generation)
                    || !reachable.blocks.contains(&block_id)
                {
                    owned_columns.extend(
                        block
                            .columns
                            .iter()
                            .map(|column| (block_id, column.column_id)),
                    );
                }
                if reachable.preserve_history {
                    reachable.generations.insert(generation);
                    mark_block(view, tenant, table, &block, &mut reachable)?;
                }
                start = key;
                start.push(0);
            }
            // A root without a manifest cannot prove ownership of a column
            // whose block is absent from every retained directory.
            let prefix = table_prefix(KeyKind::Column, tenant, table);
            let mut start = prefix.clone();
            while let Some(key) = view.column_next_key(&prefix, &start)? {
                if key.len() != 30 {
                    return Err(invalid("invalid column directory key"));
                }
                let block_id = u64::from_be_bytes(key[18..26].try_into().unwrap());
                let column_id = u32::from_be_bytes(key[26..30].try_into().unwrap());
                if !owned_columns.contains(&(block_id, column_id)) {
                    return Err(invalid("unowned or undeclared column under durable root"));
                }
                start = key;
                start.push(0);
            }
        }
        tables.insert((tenant, table), reachable);
    }
    Ok(Reachability { tables })
}

// Return false when the bounded transaction needs another GC pass. File unlink
// is deferred until every table's obsolete KV references have been removed.
fn prune_table_history(
    tx: &WriteTransaction,
    tenant: u64,
    table: u64,
    reachability: &Reachability,
    budget: &mut usize,
) -> Result<bool> {
    let reach = reachability
        .tables
        .get(&(tenant, table))
        .ok_or_else(|| invalid("unknown GC table"))?;
    if reach.preserve_history {
        return Ok(true);
    }
    let view = tx.column_read_snapshot();
    // Overlays may be removed incrementally; their absence does not invalidate
    // block metadata. Delete columns with their last directory entry so a
    // newly registered root never sees a partially removed block.
    let prefix = table_prefix(KeyKind::Overlay, tenant, table);
    let mut start = prefix.clone();
    while let Some(key) = view.column_next_key(&prefix, &start)? {
        if key.len() != 38 {
            return Err(invalid("invalid physical column history key"));
        }
        let id = u64::from_be_bytes(key[18..26].try_into().unwrap());
        if !reach.blocks.contains(&id) {
            if *budget == 0 {
                return Ok(false);
            }
            tx.column_delete(&key)?;
            *budget -= 1;
            if *budget == 0 {
                return Ok(false);
            }
        }
        start = key;
        start.push(0);
    }
    if *budget == 0 {
        return Ok(false);
    }
    let prefix = table_prefix(KeyKind::Block, tenant, table);
    let mut start = prefix.clone();
    let mut remaining = BTreeMap::new();
    while let Some(key) = view.column_next_key(&prefix, &start)? {
        if key.len() != 34 {
            return Err(invalid("invalid physical column history key"));
        }
        let generation = u64::from_be_bytes(key[18..26].try_into().unwrap());
        let id = u64::from_be_bytes(key[26..34].try_into().unwrap());
        if !reach.generations.contains(&generation) {
            let mut keys = Vec::new();
            let entries = *remaining
                .entry(id)
                .or_insert_with(|| reach.block_entries.get(&id).copied().unwrap_or(1));
            if !reach.blocks.contains(&id) && entries == 1 {
                let mut column_prefix = table_prefix(KeyKind::Column, tenant, table);
                column_prefix.extend_from_slice(&id.to_be_bytes());
                let mut next = column_prefix.clone();
                while let Some(column) = view.column_next_key(&column_prefix, &next)? {
                    if column.len() != 30 {
                        return Err(invalid("invalid physical column history key"));
                    }
                    next = column.clone();
                    next.push(0);
                    keys.push(column);
                }
            }
            let size = keys.len() + 1;
            if size > *budget && (*budget != GC_DELETES || size <= GC_DELETES) {
                return Ok(false);
            }
            // A single oversized block must remain atomic and make progress.
            for column in keys {
                tx.column_delete(column)?;
            }
            tx.column_delete(&key)?;
            remaining.insert(id, entries - 1);
            *budget = budget.saturating_sub(size);
            if *budget == 0 {
                return Ok(false);
            }
        }
        start = key;
        start.push(0);
    }
    for tag in [3u8, 8u8] {
        let mut prefix = table_prefix(KeyKind::Table, tenant, table);
        prefix.push(tag);
        let mut start = prefix.clone();
        while let Some(key) = view.column_next_key(&prefix, &start)? {
            if key.len() != 27 {
                return Err(invalid("invalid column maintenance key"));
            }
            let id = u64::from_be_bytes(key[19..27].try_into().unwrap());
            let obsolete = if tag == 8 {
                !reach.blocks.contains(&id)
            } else {
                let entry: Retirement = decode(
                    &view
                        .column_get(&key)?
                        .ok_or_else(|| invalid("missing retirement"))?,
                )?;
                if entry.task != id || entry.begin_seq >= entry.end_seq {
                    return Err(invalid("invalid retirement"));
                }
                !reach.has_named
                    && entry.end_seq <= reach.floor
                    && !reach.generations.contains(&entry.generation)
            };
            if obsolete {
                if *budget == 0 {
                    return Ok(false);
                }
                tx.column_delete(&key)?;
                *budget -= 1;
            }
            start = key;
            start.push(0);
        }
    }
    Ok(true)
}

/// Two protected phases commit history pruning before re-marking and unlinking.
pub(crate) fn reclaim_unreachable_objects(db: &crate::kv::Database) -> Result<usize> {
    reclaim_unreachable_objects_mode(db, false)
}

pub(crate) fn try_reclaim_unreachable_objects(db: &crate::kv::Database) -> Result<usize> {
    reclaim_unreachable_objects_mode(db, true)
}

fn gc_phase<T>(
    db: &crate::kv::Database,
    nonblocking: bool,
    action: impl FnOnce(&WriteTransaction, &BTreeMap<u64, usize>) -> Result<T>,
) -> Result<T> {
    if nonblocking {
        db.try_column_gc_phase(action)
    } else {
        db.column_gc_phase(action)
    }
}

fn reclaim_unreachable_objects_mode(db: &crate::kv::Database, nonblocking: bool) -> Result<usize> {
    reclaim_unreachable_objects_between(db, nonblocking, || Ok(()))
}

fn reclaim_unreachable_objects_between(
    db: &crate::kv::Database,
    nonblocking: bool,
    between: impl FnOnce() -> Result<()>,
) -> Result<usize> {
    const GC_PAGE: usize = 128;

    let phase1 = gc_phase(db, nonblocking, |tx, _| {
        let view = tx.column_read_snapshot();
        if super::column_mvcc::gc_watermark(view)?.is_none() {
            return Ok(None);
        }
        let reachability = mark_live_and_named(view, GC_PAGE)?;
        let mut budget = GC_DELETES;
        let mut complete = true;
        for (&(tenant, table), reach) in &reachability.tables {
            if budget == 0 {
                complete = false;
                break;
            }
            let mut retention = lock_retention(tx, tenant, table)?;
            retention.floor = reach.floor;
            tx.column_put(retention_key(tenant, table), encode(&retention)?)?;
            complete &= prune_table_history(tx, tenant, table, &reachability, &mut budget)?;
        }
        Ok(complete.then(|| {
            reachability
                .tables
                .values()
                .flat_map(|table| table.objects.iter().copied())
                .collect::<BTreeSet<_>>()
        }))
    })?;
    let Some(mut protected) = phase1 else {
        return Ok(0);
    };
    between()?;
    gc_phase(db, nonblocking, |tx, pending| {
        let view = tx.column_read_snapshot();
        let reachability = mark_live_and_named(view, GC_PAGE)?;
        protected.extend(
            reachability
                .tables
                .values()
                .flat_map(|table| table.objects.iter().copied()),
        );
        // Preserve every object referenced by committed directory records, including
        // intermediate generations published since phase one.
        for &(tenant, table) in reachability.tables.keys() {
            let prefix = table_prefix(KeyKind::Column, tenant, table);
            let mut start = prefix.clone();
            while let Some(key) = view.column_next_key(&prefix, &start)? {
                let bytes = view
                    .column_get(&key)?
                    .ok_or_else(|| invalid("missing column"))?;
                if let Some(record) = bytes.strip_prefix(OBJECT_REFERENCE) {
                    let location: ObjectLocation = decode(record)?;
                    if location.object_id == 0 {
                        return Err(invalid("invalid object reference"));
                    }
                    protected.insert(location.object_id);
                }
                start = key;
                start.push(0);
            }
        }
        let root = view.column_object_root()?;
        match std::fs::symlink_metadata(root) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(0),
            Err(e) => return Err(e),
            Ok(meta) if !meta.file_type().is_dir() => return Err(invalid("invalid object root")),
            Ok(_) => {}
        }
        let mut removed = 0;
        let objects = super::column_objects::ColumnObjects::open(root)?;
        for item in std::fs::read_dir(root)? {
            let item = item?;
            if !item.file_type()?.is_file() {
                continue;
            }
            let name = item.file_name();
            let Some(name) = name.to_str() else { continue };
            let Some(hex) = name.strip_suffix(".mobj") else {
                continue;
            };
            if hex.len() != 16
                || !hex
                    .bytes()
                    .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
            {
                continue;
            }
            let id =
                u64::from_str_radix(hex, 16).map_err(|_| invalid("invalid object filename"))?;
            if !protected.contains(&id) && !pending.contains_key(&id) {
                std::fs::remove_file(item.path())?;
                objects.evict(id);
                removed += 1;
            }
        }
        if removed != 0 {
            std::fs::File::open(root)?.sync_all()?;
        }
        Ok(removed)
    })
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
pub(crate) fn retire(
    tx: &WriteTransaction,
    tenant: u64,
    table: u64,
    entry: &Retirement,
) -> Result<()> {
    if entry.begin_seq >= entry.end_seq
        || entry.blocks.is_empty()
        || entry.blocks.iter().collect::<BTreeSet<_>>().len() != entry.blocks.len()
    {
        return Err(invalid("invalid retirement interval or block list"));
    }
    let key = retirement_key(tenant, table, entry.task);
    if let Some(bytes) = tx.column_lock(&key)? {
        let old: Retirement = decode(&bytes)?;
        return if old == *entry {
            Ok(())
        } else {
            Err(invalid("retirement task ID reused"))
        };
    }
    tx.column_put(key, encode(entry)?)
}
pub(crate) fn retirement(
    view: &ReadTransaction,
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
    view: &ReadTransaction,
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
    let mut prefix = table_prefix(KeyKind::Table, tenant, table);
    prefix.push(3);
    let start_key = retirement_key(tenant, table, start);
    let mut entries = Vec::new();
    for item in view.column_page(&prefix, &start_key, limit)? {
        let (key, value) = item?;
        if key.len() != prefix.len() + 8 {
            return Err(invalid("invalid retirement key"));
        }
        let task = u64::from_be_bytes(key[prefix.len()..].try_into().unwrap());
        let entry: Retirement = decode(&value)?;
        if entry.task != task {
            return Err(invalid("retirement task ID mismatch"));
        }
        entries.push(entry);
    }
    Ok(entries)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::kv::{Database, ReadableDatabase};
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(0);
    struct TestDir(std::path::PathBuf);
    impl TestDir {
        fn new() -> Self {
            let id = NEXT.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir()
                .join(format!("mors-column-catalog-{}-{id}", std::process::id()));
            Self(path)
        }
        fn open(&self) -> Database {
            Database::builder().create(&self.0).unwrap()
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
    fn gc_object_block(
        tx: &WriteTransaction,
        objects: &super::super::column_objects::ColumnObjects,
        table: u64,
        id: u64,
    ) -> BlockMeta {
        let mut columns = Vec::new();
        for column in 0..3 {
            let (kind, values) = if column < 2 {
                (
                    crate::types::Kind::Uint64,
                    vec![crate::types::Cell::UInt(2), crate::types::Cell::UInt(3)],
                )
            } else {
                (
                    crate::types::Kind::Int,
                    vec![crate::types::Cell::Int(2), crate::types::Cell::Int(3)],
                )
            };
            let data = super::super::column_format::encode_column(&kind, 1, &values)
                .unwrap()
                .bytes;
            columns.push((column, data));
        }
        let inputs: Vec<_> = columns
            .iter()
            .map(|(column, data)| (id, *column, data.as_slice()))
            .collect();
        let ranges = objects.persist(id, &inputs, 1024 * 1024).unwrap();
        mark_object_block(tx, 1, table, id).unwrap();
        let mut refs = Vec::new();
        for range in ranges {
            let location = ObjectLocation {
                object_id: range.object_id,
                block_id: range.block_id,
                column_id: range.column_id,
                offset: range.offset,
                len: range.len,
                checksum: range.checksum,
                directory_index: range.directory_index,
            };
            tx.column_put(
                column_key(1, table, id, range.column_id),
                encode_object_location(&location).unwrap(),
            )
            .unwrap();
            refs.push(ColumnRef {
                column_id: range.column_id,
                bytes: range.len,
                checksum: range.checksum,
            });
        }
        BlockMeta {
            block_id: id,
            schema_version: 1,
            rows: 2,
            encoded_bytes: refs.iter().map(|c| c.bytes).sum(),
            block_indexed: false,
            primary_columns: Vec::new(),
            min_row_id: None,
            max_row_id: None,
            min_sort_key: None,
            max_sort_key: None,
            coverage_token: None,
            statistics: None,
            filter: None,
            column_statistics: Vec::new(),
            columns: refs,
        }
    }

    fn gc_named(tx: &WriteTransaction, table: u64, id: u64) {
        let pinned = pin_generation(tx, 1, table, id, 0).unwrap();
        retain_named(
            tx,
            1,
            table,
            id,
            NamedSnapshotRoot {
                read_seq: 0,
                pinned,
                private_row_count: 0,
                private_overlay_count: 0,
                private_digest: [0; 32],
            },
        )
        .unwrap();
    }

    #[test]
    fn gc_named_roots_are_independent_and_readers_protect_released_generations() {
        let root = TestDir::new();
        let db = root.open();
        super::super::column_mvcc::Publisher::open(&db).unwrap();
        let view = db.begin_read().unwrap();
        let object_root = view.create_column_object_root().unwrap().to_owned();
        let objects = super::super::column_objects::ColumnObjects::open(&object_root).unwrap();
        drop(view);
        let schema = SchemaVersion::new(1, vec![field("a")], vec![]).unwrap();
        let tx = db.begin_write().unwrap();
        create(&tx, 1, 2, &schema).unwrap();
        create(&tx, 1, 3, &schema).unwrap();
        let a1 = gc_object_block(&tx, &objects, 2, 10);
        let shared = gc_object_block(&tx, &objects, 2, 11);
        let b1 = gc_object_block(&tx, &objects, 3, 20);
        publish(&tx, 1, 2, 0, &schema, &[a1, shared.clone()]).unwrap();
        publish(&tx, 1, 3, 0, &schema, &[b1]).unwrap();
        tx.commit().unwrap();
        let tx = db.begin_write().unwrap();
        gc_named(&tx, 2, 1);
        tx.commit().unwrap();
        let tx = db.begin_write().unwrap();
        let a2 = gc_object_block(&tx, &objects, 2, 12);
        let b2 = gc_object_block(&tx, &objects, 3, 21);
        publish(&tx, 1, 2, 1, &schema, &[shared, a2]).unwrap();
        publish(&tx, 1, 3, 1, &schema, &[b2]).unwrap();
        tx.commit().unwrap();
        let tx = db.begin_write().unwrap();
        gc_named(&tx, 2, 2);
        tx.commit().unwrap();
        let tx = db.begin_write().unwrap();
        let live = gc_object_block(&tx, &objects, 2, 13);
        publish(&tx, 1, 2, 2, &schema, &[live]).unwrap();
        tx.commit().unwrap();
        let file = |id| object_root.join(format!("{id:016x}.mobj"));
        let tx = db.begin_write().unwrap();
        retain(
            &tx,
            1,
            3,
            "history",
            RetentionRoot {
                kind: RootKind::Pitr,
                read_seq: 0,
            },
        )
        .unwrap();
        tx.commit().unwrap();
        assert_eq!(reclaim_unreachable_objects(&db).unwrap(), 0);
        assert!(file(20).exists());
        let tx = db.begin_write().unwrap();
        release(&tx, 1, 3, RootKind::Pitr, "history").unwrap();
        tx.commit().unwrap();
        assert_eq!(reclaim_unreachable_objects(&db).unwrap(), 1);
        assert!(!file(20).exists());
        let view = db.begin_read().unwrap();
        assert!(view.column_get(block_key(1, 3, 1, 20)).unwrap().is_none());
        inspect_named_roots(&view).unwrap();
        assert!(file(10).exists() && file(11).exists() && file(12).exists());
        drop(view);
        let tx = db.begin_write().unwrap();
        release_named(&tx, 1, 2, 1).unwrap();
        tx.commit().unwrap();
        assert_eq!(reclaim_unreachable_objects(&db).unwrap(), 1);
        assert!(!file(10).exists());
        assert!(file(11).exists() && file(12).exists());
        let reader = db.begin_read().unwrap();
        let tx = db.begin_write().unwrap();
        release_named(&tx, 1, 2, 2).unwrap();
        tx.commit().unwrap();
        assert_eq!(
            reclaim_unreachable_objects(&db).unwrap_err().kind(),
            io::ErrorKind::WouldBlock
        );
        assert!(file(11).exists() && file(12).exists());
        drop(reader);
        assert_eq!(reclaim_unreachable_objects(&db).unwrap(), 2);
        assert!(!file(11).exists() && !file(12).exists());
        assert!(file(13).exists() && file(21).exists());
    }

    #[test]
    fn gc_clamps_floor_to_named_root_for_v88_readers() {
        use super::super::column_mvcc::{CommitOutcome, Publisher};
        let root = TestDir::new();
        let db = root.open();
        let publisher = Publisher::open(&db).unwrap();
        let schema = SchemaVersion::new(1, vec![field("a")], vec![]).unwrap();
        let tx = db.begin_write().unwrap();
        create(&tx, 1, 2, &schema).unwrap();
        create(&tx, 1, 3, &schema).unwrap();
        tx.commit().unwrap();
        let tx = db.begin_write().unwrap();
        gc_named(&tx, 2, 1);
        tx.commit().unwrap();
        assert!(matches!(
            publisher.publish(42, None, None, |_, _| Ok(())),
            CommitOutcome::Committed(_)
        ));
        reclaim_unreachable_objects(&db).unwrap();
        let view = db.begin_read().unwrap();
        let retention = retention_snapshot(&view, 1, 2).unwrap();
        assert_eq!(retention.floor, 0);
        assert_eq!(retention_snapshot(&view, 1, 3).unwrap().floor, 1);
        assert!(
            retention
                .named
                .values()
                .all(|root| root.read_seq >= retention.floor)
        );
        inspect_named_roots(&view).unwrap();
        drop(view);
        let tx = db.begin_write().unwrap();
        let mut invalid_retention = lock_retention(&tx, 1, 2).unwrap();
        invalid_retention.floor = 1;
        tx.column_put(retention_key(1, 2), encode(&invalid_retention).unwrap())
            .unwrap();
        tx.commit().unwrap();
        let view = db.begin_read().unwrap();
        assert_eq!(
            inspect_named_roots(&view).unwrap_err().kind(),
            io::ErrorKind::InvalidData
        );
        drop(view);
        let tx = db.begin_write().unwrap();
        tx.column_put(retention_key(1, 2), encode(&retention).unwrap())
            .unwrap();
        retain(
            &tx,
            1,
            2,
            "current",
            RetentionRoot {
                kind: RootKind::Pitr,
                read_seq: 1,
            },
        )
        .unwrap();
        tx.commit().unwrap();
        reclaim_unreachable_objects(&db).unwrap();
    }

    #[test]
    fn gc_protects_phase_one_objects_across_release_and_publish() {
        for release_root in [false, true] {
            let root = TestDir::new();
            let db = root.open();
            super::super::column_mvcc::Publisher::open(&db).unwrap();
            let view = db.begin_read().unwrap();
            let object_root = view.create_column_object_root().unwrap().to_owned();
            let objects = super::super::column_objects::ColumnObjects::open(&object_root).unwrap();
            drop(view);
            let schema = SchemaVersion::new(1, vec![field("a")], vec![]).unwrap();
            let tx = db.begin_write().unwrap();
            create(&tx, 1, 2, &schema).unwrap();
            let old = gc_object_block(&tx, &objects, 2, 10);
            publish(&tx, 1, 2, 0, &schema, &[old]).unwrap();
            tx.commit().unwrap();
            if release_root {
                let tx = db.begin_write().unwrap();
                gc_named(&tx, 2, 1);
                let live = gc_object_block(&tx, &objects, 2, 11);
                publish(&tx, 1, 2, 1, &schema, &[live]).unwrap();
                tx.commit().unwrap();
            }
            let old_file = object_root.join("000000000000000a.mobj");
            assert_eq!(
                reclaim_unreachable_objects_between(&db, false, || {
                    let tx = db.begin_write()?;
                    if release_root {
                        release_named(&tx, 1, 2, 1)?;
                    } else {
                        let live = gc_object_block(&tx, &objects, 2, 11);
                        publish(&tx, 1, 2, 1, &schema, &[live])?;
                    }
                    tx.commit()?;
                    Ok(())
                })
                .unwrap(),
                0
            );
            assert!(old_file.exists());
            let view = db.begin_read().unwrap();
            assert!(view.column_get(block_key(1, 2, 1, 10)).unwrap().is_some());
            assert!(view.column_get(column_key(1, 2, 10, 0)).unwrap().is_some());
            drop(view);
            assert_eq!(reclaim_unreachable_objects(&db).unwrap(), 1);
            assert!(!old_file.exists());
            let view = db.begin_read().unwrap();
            assert!(view.column_get(block_key(1, 2, 1, 10)).unwrap().is_none());
            assert!(view.column_get(column_key(1, 2, 10, 0)).unwrap().is_none());
            inspect_named_roots(&view).unwrap();
        }
    }

    #[test]
    fn gc_preserves_intermediate_published_directory_objects() {
        let root = TestDir::new();
        let db = root.open();
        super::super::column_mvcc::Publisher::open(&db).unwrap();
        let view = db.begin_read().unwrap();
        let path = view.create_column_object_root().unwrap().to_owned();
        let objects = super::super::column_objects::ColumnObjects::open(&path).unwrap();
        drop(view);
        let schema = SchemaVersion::new(1, vec![field("a")], vec![]).unwrap();
        let tx = db.begin_write().unwrap();
        create(&tx, 1, 2, &schema).unwrap();
        let block = gc_object_block(&tx, &objects, 2, 10);
        publish(&tx, 1, 2, 0, &schema, &[block]).unwrap();
        tx.commit().unwrap();
        reclaim_unreachable_objects_between(&db, false, || {
            for (generation, id) in [(1, 11), (2, 12)] {
                let tx = db.begin_write()?;
                let block = gc_object_block(&tx, &objects, 2, id);
                publish(&tx, 1, 2, generation, &schema, &[block])?;
                tx.commit()?;
            }
            Ok(())
        })
        .unwrap();
        assert!(path.join("000000000000000b.mobj").exists());
        assert!(
            db.begin_read()
                .unwrap()
                .column_get(block_key(1, 2, 2, 11))
                .unwrap()
                .is_some()
        );
        reclaim_unreachable_objects(&db).unwrap();
        assert!(!path.join("000000000000000b.mobj").exists());
        assert!(
            db.begin_read()
                .unwrap()
                .column_get(block_key(1, 2, 2, 11))
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn gc_rejects_pruned_history_with_named_floor() {
        use super::super::column_mvcc::{CommitOutcome, Publisher};
        let root = TestDir::new();
        let db = root.open();
        let publisher = Publisher::open(&db).unwrap();
        let view = db.begin_read().unwrap();
        let path = view.create_column_object_root().unwrap().to_owned();
        let objects = super::super::column_objects::ColumnObjects::open(&path).unwrap();
        drop(view);
        let schema = SchemaVersion::new(1, vec![field("a")], vec![]).unwrap();
        let tx = db.begin_write().unwrap();
        create(&tx, 1, 2, &schema).unwrap();
        let block = gc_object_block(&tx, &objects, 2, 10);
        publish(&tx, 1, 2, 0, &schema, &[block]).unwrap();
        tx.commit().unwrap();
        let tx = db.begin_write().unwrap();
        gc_named(&tx, 2, 1);
        tx.commit().unwrap();
        for (generation, id) in [(1, 11), (2, 12)] {
            assert!(matches!(
                publisher.publish(42 + generation, None, None, |_, _| Ok(())),
                CommitOutcome::Committed(_)
            ));
            let tx = db.begin_write().unwrap();
            let block = gc_object_block(&tx, &objects, 2, id);
            publish(&tx, 1, 2, generation, &schema, &[block]).unwrap();
            tx.commit().unwrap();
        }
        let tx = db.begin_write().unwrap();
        for (generation, id) in [(1, 10), (2, 11)] {
            retire(
                &tx,
                1,
                2,
                &Retirement {
                    task: generation,
                    generation,
                    begin_seq: generation - 1,
                    end_seq: generation,
                    blocks: vec![id],
                },
            )
            .unwrap();
        }
        tx.commit().unwrap();
        let tx = db.begin_write().unwrap();
        retain(
            &tx,
            1,
            2,
            "before-gc",
            RetentionRoot {
                kind: RootKind::Pitr,
                read_seq: 1,
            },
        )
        .unwrap();
        release(&tx, 1, 2, RootKind::Pitr, "before-gc").unwrap();
        tx.commit().unwrap();
        reclaim_unreachable_objects(&db).unwrap();
        let view = db.begin_read().unwrap();
        assert_eq!(retention_snapshot(&view, 1, 2).unwrap().floor, 0);
        assert!(view.column_get(block_key(1, 2, 2, 11)).unwrap().is_none());
        drop(view);
        let tx = db.begin_write().unwrap();
        assert_eq!(
            retain(
                &tx,
                1,
                2,
                "future",
                RetentionRoot {
                    kind: RootKind::Pitr,
                    read_seq: 3
                }
            )
            .unwrap_err()
            .kind(),
            io::ErrorKind::InvalidData
        );
        release_named(&tx, 1, 2, 1).unwrap();
        tx.commit().unwrap();
        let tx = db.begin_write().unwrap();
        assert_eq!(
            retain(
                &tx,
                1,
                2,
                "old",
                RetentionRoot {
                    kind: RootKind::Pitr,
                    read_seq: 1
                }
            )
            .unwrap_err()
            .kind(),
            io::ErrorKind::InvalidData
        );
        retain(
            &tx,
            1,
            2,
            "current",
            RetentionRoot {
                kind: RootKind::Pitr,
                read_seq: 2,
            },
        )
        .unwrap();
        tx.commit().unwrap();
        reclaim_unreachable_objects(&db).unwrap();
        try_reclaim_unreachable_objects(&db).unwrap();
    }

    #[test]
    fn retain_protected_history_after_watermark_advances() {
        use super::super::column_mvcc::{CommitOutcome, Publisher};
        for replace_generation in [false, true] {
            let root = TestDir::new();
            let db = root.open();
            let publisher = Publisher::open(&db).unwrap();
            let schema = SchemaVersion::new(1, vec![field("a")], vec![]).unwrap();
            let tx = db.begin_write().unwrap();
            create(&tx, 1, 2, &schema).unwrap();
            let pitr = RetentionRoot {
                kind: RootKind::Pitr,
                read_seq: 0,
            };
            retain(&tx, 1, 2, "current", pitr.clone()).unwrap();
            tx.commit().unwrap();
            if replace_generation {
                let tx = db.begin_write().unwrap();
                publish(&tx, 1, 2, 0, &schema, &[]).unwrap();
                tx.commit().unwrap();
            }
            assert!(matches!(
                publisher.publish(42, None, None, |_, _| Ok(())),
                CommitOutcome::Committed(_)
            ));
            let tx = db.begin_write().unwrap();
            retain(&tx, 1, 2, "current", pitr).unwrap();
            retain(
                &tx,
                1,
                2,
                "b1",
                RetentionRoot {
                    kind: RootKind::Backup,
                    read_seq: 0,
                },
            )
            .unwrap();
            tx.commit().unwrap();
        }
    }

    #[test]
    fn gc_batch_stops_collecting_after_budget() {
        let root = TestDir::new();
        let db = root.open();
        let tx = db.begin_write().unwrap();
        let first = column_key(1, 2, 1, 0);
        tx.column_put(&first, b"obsolete").unwrap();
        let first_block = block_key(1, 2, 1, 1);
        tx.column_put(&first_block, b"obsolete").unwrap();
        let later_block = block_key(1, 2, 1, 2);
        tx.column_put(&later_block, b"obsolete").unwrap();
        let mut later = table_prefix(KeyKind::Column, 1, 2);
        later.extend_from_slice(&2u64.to_be_bytes());
        tx.column_put(&later, b"malformed").unwrap();
        tx.commit().unwrap();
        let tx = db.begin_write().unwrap();
        let reach = Reachability {
            tables: [((1, 2), TableReachability::default())].into(),
        };
        assert!(!prune_table_history(&tx, 1, 2, &reach, &mut 2).unwrap());
        tx.commit().unwrap();
        let view = db.begin_read().unwrap();
        assert!(view.column_get(first).unwrap().is_none());
        assert!(view.column_get(first_block).unwrap().is_none());
        assert!(view.column_get(later_block).unwrap().is_some());
        assert!(view.column_get(later).unwrap().is_some());
    }

    #[test]
    fn gc_overlay_budget_stops_before_block_scan() {
        let root = TestDir::new();
        let db = root.open();
        let tx = db.begin_write().unwrap();
        let mut overlay = table_prefix(KeyKind::Overlay, 1, 2);
        overlay.extend_from_slice(&[0; 20]);
        tx.column_put(&overlay, b"obsolete").unwrap();
        let malformed = table_prefix(KeyKind::Block, 1, 2);
        tx.column_put(&malformed, b"malformed").unwrap();
        tx.commit().unwrap();
        let tx = db.begin_write().unwrap();
        let reach = Reachability {
            tables: [((1, 2), TableReachability::default())].into(),
        };
        assert!(!prune_table_history(&tx, 1, 2, &reach, &mut 1).unwrap());
        tx.commit().unwrap();
        let view = db.begin_read().unwrap();
        assert!(view.column_get(overlay).unwrap().is_none());
        assert!(view.column_get(malformed).unwrap().is_some());
    }

    #[test]
    fn gc_shared_block_keeps_columns_until_last_directory() {
        let root = TestDir::new();
        let db = root.open();
        super::super::column_mvcc::Publisher::open(&db).unwrap();
        let schema = SchemaVersion::new(1, vec![field("a")], vec![]).unwrap();
        let tx = db.begin_write().unwrap();
        create(&tx, 1, 2, &schema).unwrap();
        let block = stage_with_row_ids(&tx, 9);
        publish(&tx, 1, 2, 0, &schema, std::slice::from_ref(&block)).unwrap();
        publish(&tx, 1, 2, 1, &schema, &[block]).unwrap();
        publish(&tx, 1, 2, 2, &schema, &[]).unwrap();
        tx.commit().unwrap();
        gc_phase(&db, false, |tx, _| {
            let reach = mark_live_and_named(tx.column_read_snapshot(), 128)?;
            assert!(!prune_table_history(tx, 1, 2, &reach, &mut 1)?);
            Ok(())
        })
        .unwrap();
        let view = db.begin_read().unwrap();
        assert!(view.column_get(block_key(1, 2, 1, 9)).unwrap().is_none());
        assert!(view.column_get(block_key(1, 2, 2, 9)).unwrap().is_some());
        assert!(view.column_get(column_key(1, 2, 9, 0)).unwrap().is_some());
        drop(view);
        let tx = db.begin_write().unwrap();
        retain(
            &tx,
            1,
            2,
            "current",
            RetentionRoot {
                kind: RootKind::Pitr,
                read_seq: 0,
            },
        )
        .unwrap();
        tx.commit().unwrap();
        reclaim_unreachable_objects(&db).unwrap();
    }

    #[test]
    fn gc_batch_keeps_parent_and_columns_atomic_for_new_root() {
        let root = TestDir::new();
        let db = root.open();
        super::super::column_mvcc::Publisher::open(&db).unwrap();
        let schema = SchemaVersion::new(1, vec![field("a")], vec![]).unwrap();
        let tx = db.begin_write().unwrap();
        create(&tx, 1, 2, &schema).unwrap();
        let blocks = [stage_with_row_ids(&tx, 9), stage_with_row_ids(&tx, 10)];
        publish(&tx, 1, 2, 0, &schema, &blocks).unwrap();
        publish(&tx, 1, 2, 1, &schema, &[]).unwrap();
        tx.commit().unwrap();
        gc_phase(&db, false, |tx, _| {
            let reach = mark_live_and_named(tx.column_read_snapshot(), 128)?;
            assert!(!prune_table_history(tx, 1, 2, &reach, &mut 4)?);
            Ok(())
        })
        .unwrap();
        let view = db.begin_read().unwrap();
        assert!(view.column_get(block_key(1, 2, 1, 9)).unwrap().is_none());
        assert!(view.column_get(column_key(1, 2, 9, 0)).unwrap().is_none());
        assert!(view.column_get(block_key(1, 2, 1, 10)).unwrap().is_some());
        assert!(view.column_get(column_key(1, 2, 10, 0)).unwrap().is_some());
        drop(view);
        let tx = db.begin_write().unwrap();
        retain(
            &tx,
            1,
            2,
            "current",
            RetentionRoot {
                kind: RootKind::Pitr,
                read_seq: 0,
            },
        )
        .unwrap();
        tx.commit().unwrap();
        reclaim_unreachable_objects(&db).unwrap();
    }

    #[test]
    fn gc_rejects_unknown_column_on_known_block_before_any_unlink() {
        for named in [false, true] {
            let root = TestDir::new();
            let db = root.open();
            super::super::column_mvcc::Publisher::open(&db).unwrap();
            let view = db.begin_read().unwrap();
            let object_root = view.create_column_object_root().unwrap().to_owned();
            let objects = super::super::column_objects::ColumnObjects::open(&object_root).unwrap();
            drop(view);
            let schema = SchemaVersion::new(1, vec![field("a")], vec![]).unwrap();
            let tx = db.begin_write().unwrap();
            create(&tx, 1, 2, &schema).unwrap();
            create(&tx, 1, 3, &schema).unwrap();
            let block = gc_object_block(&tx, &objects, 2, 10);
            let old = gc_object_block(&tx, &objects, 3, 20);
            publish(&tx, 1, 2, 0, &schema, &[block]).unwrap();
            publish(&tx, 1, 3, 0, &schema, &[old]).unwrap();
            tx.commit().unwrap();
            let tx = db.begin_write().unwrap();
            if named {
                gc_named(&tx, 2, 1);
            } else {
                retain(
                    &tx,
                    1,
                    2,
                    "history",
                    RetentionRoot {
                        kind: RootKind::Pitr,
                        read_seq: 0,
                    },
                )
                .unwrap();
            }
            tx.commit().unwrap();
            let tx = db.begin_write().unwrap();
            let live = gc_object_block(&tx, &objects, 3, 21);
            publish(&tx, 1, 3, 1, &schema, &[live]).unwrap();
            let extra = super::super::column_format::encode_column(
                &crate::types::Kind::Int,
                1,
                &[crate::types::Cell::Int(7)],
            )
            .unwrap()
            .bytes;
            let ranges = objects
                .persist(99, &[(10, 99, extra.as_slice())], 1024 * 1024)
                .unwrap();
            let range = &ranges[0];
            let location = ObjectLocation {
                object_id: range.object_id,
                block_id: range.block_id,
                column_id: range.column_id,
                offset: range.offset,
                len: range.len,
                checksum: range.checksum,
                directory_index: range.directory_index,
            };
            tx.column_put(
                column_key(1, 2, 10, 99),
                encode_object_location(&location).unwrap(),
            )
            .unwrap();
            tx.commit().unwrap();
            assert_eq!(
                reclaim_unreachable_objects(&db).unwrap_err().kind(),
                io::ErrorKind::InvalidData
            );
            for id in [10, 20, 21, 99] {
                assert!(object_root.join(format!("{id:016x}.mobj")).exists());
            }
        }
    }

    #[test]
    fn gc_rejects_unowned_column_under_unmanifested_root() {
        let root = TestDir::new();
        let db = root.open();
        super::super::column_mvcc::Publisher::open(&db).unwrap();
        let view = db.begin_read().unwrap();
        let object_root = view.create_column_object_root().unwrap().to_owned();
        drop(view);
        let orphan = object_root.join("0000000000000063.mobj");
        std::fs::write(&orphan, b"orphan").unwrap();
        let schema = SchemaVersion::new(1, vec![field("a")], vec![]).unwrap();
        let tx = db.begin_write().unwrap();
        create(&tx, 1, 2, &schema).unwrap();
        tx.column_put(column_key(1, 2, 9, 2), b"unowned").unwrap();
        retain(
            &tx,
            1,
            2,
            "history",
            RetentionRoot {
                kind: RootKind::Pitr,
                read_seq: 0,
            },
        )
        .unwrap();
        tx.commit().unwrap();
        assert_eq!(
            reclaim_unreachable_objects(&db).unwrap_err().kind(),
            io::ErrorKind::InvalidData
        );
        assert!(orphan.exists());
    }

    #[test]
    fn gc_corrupt_named_root_fails_before_any_object_is_unlinked() {
        for damage in 0..4 {
            let root = TestDir::new();
            let db = root.open();
            super::super::column_mvcc::Publisher::open(&db).unwrap();
            let view = db.begin_read().unwrap();
            let object_root = view.create_column_object_root().unwrap().to_owned();
            let objects = super::super::column_objects::ColumnObjects::open(&object_root).unwrap();
            drop(view);
            let schema = SchemaVersion::new(1, vec![field("a")], vec![]).unwrap();
            let tx = db.begin_write().unwrap();
            create(&tx, 1, 2, &schema).unwrap();
            create(&tx, 1, 3, &schema).unwrap();
            let block = gc_object_block(&tx, &objects, 2, 10);
            let other = gc_object_block(&tx, &objects, 3, 20);
            publish(&tx, 1, 2, 0, &schema, &[block]).unwrap();
            publish(&tx, 1, 3, 0, &schema, &[other]).unwrap();
            tx.commit().unwrap();
            let tx = db.begin_write().unwrap();
            gc_named(&tx, 2, 1);
            tx.commit().unwrap();
            let tx = db.begin_write().unwrap();
            let other = gc_object_block(&tx, &objects, 3, 21);
            publish(&tx, 1, 3, 1, &schema, &[other]).unwrap();
            tx.commit().unwrap();
            let other_old = object_root.join("0000000000000014.mobj");
            let orphan = object_root.join("0000000000000063.mobj");
            std::fs::write(&orphan, b"orphan").unwrap();
            let tx = db.begin_write().unwrap();
            match damage {
                0 => tx.column_put(retention_key(1, 2), b"bad root").unwrap(),
                1 => tx
                    .column_delete(super::super::column_format::pinned_generation_key(
                        1, 2, 1, 1,
                    ))
                    .unwrap(),
                2 => {
                    let mut retention = lock_retention(&tx, 1, 2).unwrap();
                    retention.named.get_mut(&1).unwrap().pinned.manifest_digest[0] ^= 1;
                    tx.column_put(retention_key(1, 2), encode(&retention).unwrap())
                        .unwrap();
                }
                _ => {
                    std::fs::remove_file(object_root.join("000000000000000a.mobj")).unwrap();
                }
            }
            tx.commit().unwrap();
            assert!(reclaim_unreachable_objects(&db).is_err());
            assert!(orphan.exists() && other_old.exists());
        }
    }

    #[test]
    fn named_pin_survives_publication_reopen_and_shared_release() {
        let root = TestDir::new();
        let pinned;
        {
            let db = root.open();
            super::super::column_mvcc::Publisher::open(&db).unwrap();
            let schema = SchemaVersion::new(1, vec![field("a")], vec![]).unwrap();
            let tx = db.begin_write().unwrap();
            tx.open_table(crate::storage::FORMAT)
                .unwrap()
                .insert("version", 87)
                .unwrap();
            create(&tx, 1, 2, &schema).unwrap();
            let blocks = [stage_with_row_ids(&tx, 9), stage_with_row_ids(&tx, 10)];
            publish(&tx, 1, 2, 0, &schema, &blocks).unwrap();
            tx.commit().unwrap();
            let tx = db.begin_write().unwrap();
            pinned = pin_generation(&tx, 1, 2, 11, 0).unwrap();
            assert_eq!(pinned, pin_generation(&tx, 1, 2, 12, 0).unwrap());
            let named = NamedSnapshotRoot {
                read_seq: 0,
                pinned: pinned.clone(),
                private_row_count: 0,
                private_overlay_count: 0,
                private_digest: [0; 32],
            };
            write_frozen_row(
                &tx,
                1,
                2,
                11,
                FrozenRow {
                    row_id: 3,
                    sort_key: vec![9],
                    row: None,
                },
            )
            .unwrap();
            write_frozen_overlay(
                &tx,
                1,
                2,
                11,
                FrozenOverlay {
                    block_id: 9,
                    offset: 1,
                    row_id: 3,
                },
            )
            .unwrap();
            retain_named(&tx, 1, 2, 11, named.clone()).unwrap();
            retain_named(&tx, 1, 2, 12, named).unwrap();
            assert!(
                write_frozen_row(
                    &tx,
                    1,
                    2,
                    11,
                    FrozenRow {
                        row_id: 4,
                        sort_key: vec![],
                        row: None
                    }
                )
                .is_err()
            );
            tx.commit().unwrap();
            let view = db.begin_read().unwrap();
            inspect_named_roots(&view).unwrap();
            let mut rows = Vec::new();
            visit_frozen_snapshot(
                &view,
                1,
                2,
                11,
                |row| {
                    rows.push(row);
                    Ok(())
                },
                |_| Ok(()),
            )
            .unwrap();
            assert_eq!(rows.len(), 1);
            drop(view);
            let tx = db.begin_write().unwrap();
            let mut later_schema = schema.clone();
            later_schema.add(field("b")).unwrap();
            later_schema.version = 2;
            publish(&tx, 1, 2, 1, &later_schema, &blocks[..1]).unwrap();
            release_named(&tx, 1, 2, 11).unwrap();
            tx.commit().unwrap();
            let view = db.begin_read().unwrap();
            let historical = catalog_snapshot_at(&view, 1, 2, &pinned).unwrap();
            assert_eq!(catalog_snapshot(&view, 1, 2).unwrap().schema.version, 2);
            assert_eq!(
                (
                    historical.generation,
                    historical.block_count,
                    historical.schema.version
                ),
                (1, 2, 1)
            );
            assert_eq!(historical.block_by_id(10).unwrap().block_id, 10);
            assert_eq!(historical.block_pages().next_page(10).unwrap().len(), 2);
            assert_eq!(retention_snapshot(&view, 1, 2).unwrap().named.len(), 1);
            inspect_named_roots(&view).unwrap();
        }
        {
            let db = root.open();
            let view = db.begin_read().unwrap();
            let historical = catalog_snapshot_at(&view, 1, 2, &pinned).unwrap();
            assert_eq!(historical.schema.version, 1);
            assert_eq!(historical.schema.columns[0].field.name, "a");
            assert_eq!(historical.block_pages().next_page(10).unwrap().len(), 2);
            inspect_named_roots(&view).unwrap();
            drop(view);
            let tx = db.begin_write().unwrap();
            release_named(&tx, 1, 2, 12).unwrap();
            tx.commit().unwrap();
            assert!(
                retention_snapshot(&db.begin_read().unwrap(), 1, 2)
                    .unwrap()
                    .roots
                    .is_empty()
            );
        }
    }

    #[test]
    fn frozen_row_is_bounded_before_decoding() {
        let root = TestDir::new();
        let db = root.open();
        let tx = db.begin_write().unwrap();
        write_frozen_row(
            &tx,
            1,
            2,
            7,
            FrozenRow {
                row_id: 3,
                sort_key: vec![9],
                row: Some(vec![crate::types::Cell::Text("x".repeat(100_000))]),
            },
        )
        .unwrap();
        tx.commit().unwrap();
        let view = db.begin_read().unwrap();
        for budget in [1, 10_000] {
            let used = std::cell::Cell::new(0);
            let error = visit_frozen_with(
                |key| budgeted_get(&view, key, budget, &used),
                1,
                2,
                7,
                |_| panic!("oversized row decoded"),
                |_| panic!("unexpected overlay"),
            )
            .unwrap_err();
            assert_eq!(crate::types::storage(error).code, 1037);
            assert!(used.get() <= budget);
        }
    }

    #[test]
    fn frozen_delta_is_transactional_and_clearable() {
        let root = TestDir::new();
        let db = root.open();
        let row = FrozenRow {
            row_id: 3,
            sort_key: vec![9],
            row: None,
        };
        let overlay = FrozenOverlay {
            block_id: 5,
            offset: 1,
            row_id: 3,
        };
        let tx = db.begin_write().unwrap();
        tx.open_table(crate::storage::FORMAT)
            .unwrap()
            .insert("version", 87)
            .unwrap();
        let schema = SchemaVersion::new(1, vec![field("a")], vec![]).unwrap();
        create(&tx, 1, 2, &schema).unwrap();
        let block = stage_with_row_ids(&tx, 5);
        publish(&tx, 1, 2, 0, &schema, &[block]).unwrap();
        tx.commit().unwrap();
        let tx = db.begin_write().unwrap();
        write_frozen_row(&tx, 1, 2, 7, row.clone()).unwrap();
        write_frozen_overlay(&tx, 1, 2, 7, overlay.clone()).unwrap();
        let mut rows = Vec::new();
        let mut overlays = Vec::new();
        visit_frozen(
            &tx,
            1,
            2,
            7,
            |row| {
                rows.push(row);
                Ok(())
            },
            |overlay| {
                overlays.push(overlay);
                Ok(())
            },
        )
        .unwrap();
        assert_eq!(rows.as_slice(), std::slice::from_ref(&row));
        assert_eq!(overlays.as_slice(), std::slice::from_ref(&overlay));
        drop(tx);
        let tx = db.begin_write().unwrap();
        assert_eq!(
            tx.open_table(crate::storage::FORMAT)
                .unwrap()
                .get("version")
                .unwrap()
                .unwrap()
                .value(),
            87
        );
        visit_frozen(
            &tx,
            1,
            2,
            7,
            |_| panic!("row escaped rollback"),
            |_| panic!("overlay escaped rollback"),
        )
        .unwrap();
        write_frozen_row(&tx, 1, 2, 7, row).unwrap();
        write_frozen_overlay(&tx, 1, 2, 7, overlay).unwrap();
        tx.commit().unwrap();
        let tx = db.begin_write().unwrap();
        clear_frozen(&tx, 1, 2, 7).unwrap();
        drop(tx);
        let tx = db.begin_write().unwrap();
        let mut count = 0;
        visit_frozen(
            &tx,
            1,
            2,
            7,
            |_| {
                count += 1;
                Ok(())
            },
            |_| Ok(()),
        )
        .unwrap();
        assert_eq!(count, 1);
        clear_frozen(&tx, 1, 2, 7).unwrap();
        tx.commit().unwrap();
        let tx = db.begin_write().unwrap();
        visit_frozen(
            &tx,
            1,
            2,
            7,
            |_| panic!("row survived clear"),
            |_| panic!("overlay survived clear"),
        )
        .unwrap();
    }

    #[test]
    fn legacy_named_roots_block_unsafe_upgrade() {
        let root = TestDir::new();
        let db = root.open();
        super::super::column_mvcc::Publisher::open(&db).unwrap();
        let schema = SchemaVersion::new(1, vec![field("a")], vec![]).unwrap();
        let tx = db.begin_write().unwrap();
        tx.open_table(crate::storage::FORMAT)
            .unwrap()
            .insert("version", 87)
            .unwrap();
        create(&tx, 1, 2, &schema).unwrap();
        retain(
            &tx,
            1,
            2,
            "legacy",
            RetentionRoot {
                kind: RootKind::NamedSnapshot,
                read_seq: 0,
            },
        )
        .unwrap();
        tx.commit().unwrap();
        let tx = db.begin_write().unwrap();
        assert!(pin_generation(&tx, 1, 2, 7, 0).is_err());
        assert!(
            write_frozen_row(
                &tx,
                1,
                3,
                7,
                FrozenRow {
                    row_id: 1,
                    sort_key: vec![],
                    row: None
                }
            )
            .is_err()
        );
        assert_eq!(
            tx.open_table(crate::storage::FORMAT)
                .unwrap()
                .get("version")
                .unwrap()
                .unwrap()
                .value(),
            87
        );
    }

    #[test]
    fn legacy_named_root_staged_in_same_transaction_blocks_upgrade() {
        let root = TestDir::new();
        let db = root.open();
        super::super::column_mvcc::Publisher::open(&db).unwrap();
        let schema = SchemaVersion::new(1, vec![field("a")], vec![]).unwrap();
        let tx = db.begin_write().unwrap();
        tx.open_table(crate::storage::FORMAT)
            .unwrap()
            .insert("version", 87)
            .unwrap();
        create(&tx, 1, 2, &schema).unwrap();
        create(&tx, 1, 3, &schema).unwrap();
        retain(
            &tx,
            1,
            2,
            "old",
            RetentionRoot {
                kind: RootKind::NamedSnapshot,
                read_seq: 0,
            },
        )
        .unwrap();
        assert_eq!(
            pin_generation(&tx, 1, 3, 7, 0).unwrap_err().kind(),
            io::ErrorKind::InvalidData
        );
    }

    #[test]
    fn v88_rejects_truncated_position_before_key() {
        let root = TestDir::new();
        drop(crate::engine::Engine::open_column_candidate(&root.0).unwrap());
        let db = Database::builder()
            .create(root.0.join(crate::storage::DATABASE_FILE))
            .unwrap();
        super::super::column_mvcc::Publisher::open(&db).unwrap();
        let schema = SchemaVersion::new(1, vec![field("a")], vec![]).unwrap();
        let tx = db.begin_write().unwrap();
        tx.open_table(crate::storage::FORMAT)
            .unwrap()
            .insert("version", 88)
            .unwrap();
        create(&tx, 1, 2, &schema).unwrap();
        let mut key = table_prefix(KeyKind::Table, 1, 2);
        key.push(super::super::column_format::TABLE_POSITION_BEFORE);
        tx.column_put(key, []).unwrap();
        tx.commit().unwrap();
        assert_eq!(
            inspect_named_roots(&db.begin_read().unwrap())
                .unwrap_err()
                .kind(),
            io::ErrorKind::InvalidData
        );
        drop(db);
        assert!(crate::engine::Engine::open_column_candidate(&root.0).is_err());
    }

    #[test]
    fn pin_and_retain_reject_missing_or_corrupt_objects() {
        let root = TestDir::new();
        let db = root.open();
        super::super::column_mvcc::Publisher::open(&db).unwrap();
        let view = db.begin_read().unwrap();
        let object_root = view.create_column_object_root().unwrap().to_owned();
        let objects = super::super::column_objects::ColumnObjects::open(&object_root).unwrap();
        let object = object_root.join("000000000000002a.mobj");
        drop(view);
        let tx = db.begin_write().unwrap();
        let schema = SchemaVersion::new(1, vec![field("a")], vec![]).unwrap();
        create(&tx, 1, 2, &schema).unwrap();
        let block = stage_with_row_ids(&tx, 9);
        let columns: Vec<_> = block
            .columns
            .iter()
            .map(|c| {
                (
                    c.column_id,
                    tx.column_get(column_key(1, 2, 9, c.column_id))
                        .unwrap()
                        .unwrap(),
                )
            })
            .collect();
        let inputs: Vec<_> = columns
            .iter()
            .map(|(id, bytes)| (9, *id, bytes.as_slice()))
            .collect();
        let ranges = objects.persist(42, &inputs, 1024 * 1024).unwrap();
        mark_object_block(&tx, 1, 2, 9).unwrap();
        for range in ranges {
            let location = ObjectLocation {
                object_id: range.object_id,
                block_id: range.block_id,
                column_id: range.column_id,
                offset: range.offset,
                len: range.len,
                checksum: range.checksum,
                directory_index: range.directory_index,
            };
            tx.column_put(
                column_key(1, 2, 9, range.column_id),
                encode_object_location(&location).unwrap(),
            )
            .unwrap();
        }
        publish(&tx, 1, 2, 0, &schema, &[block]).unwrap();
        tx.commit().unwrap();
        let saved = std::fs::read(&object).unwrap();
        std::fs::remove_file(&object).unwrap();
        let tx = db.begin_write().unwrap();
        assert!(pin_generation(&tx, 1, 2, 7, 0).is_err());
        drop(tx);
        std::fs::write(&object, &saved).unwrap();
        let tx = db.begin_write().unwrap();
        let pinned = pin_generation(&tx, 1, 2, 7, 0).unwrap();
        std::fs::remove_file(&object).unwrap();
        assert!(
            retain_named(
                &tx,
                1,
                2,
                7,
                NamedSnapshotRoot {
                    read_seq: 0,
                    pinned,
                    private_row_count: 0,
                    private_overlay_count: 0,
                    private_digest: [0; 32],
                }
            )
            .is_err()
        );
        drop(tx);
        std::fs::write(&object, &saved).unwrap();
        let tx = db.begin_write().unwrap();
        let pinned = pin_generation(&tx, 1, 2, 7, 0).unwrap();
        tx.commit().unwrap();
        for bytes in [None, Some(vec![0; saved.len()])] {
            match bytes {
                None => std::fs::remove_file(&object).unwrap(),
                Some(bytes) => std::fs::write(&object, bytes).unwrap(),
            }
            let tx = db.begin_write().unwrap();
            assert!(pin_generation(&tx, 1, 2, 8, 0).is_err());
            assert!(
                retain_named(
                    &tx,
                    1,
                    2,
                    7,
                    NamedSnapshotRoot {
                        read_seq: 0,
                        pinned: pinned.clone(),
                        private_row_count: 0,
                        private_overlay_count: 0,
                        private_digest: [0; 32],
                    }
                )
                .is_err()
            );
            drop(tx);
        }
    }

    #[test]
    fn gc_rejects_physical_keys_without_table_head() {
        let root = TestDir::new();
        let db = root.open();
        super::super::column_mvcc::Publisher::open(&db).unwrap();
        let view = db.begin_read().unwrap();
        let object_root = view.create_column_object_root().unwrap().to_owned();
        let objects = super::super::column_objects::ColumnObjects::open(&object_root).unwrap();
        let object = object_root.join("000000000000002a.mobj");
        drop(view);
        let tx = db.begin_write().unwrap();
        let schema = SchemaVersion::new(1, vec![field("a")], vec![]).unwrap();
        create(&tx, 1, 2, &schema).unwrap();
        let block = stage_with_row_ids(&tx, 9);
        let columns: Vec<_> = block
            .columns
            .iter()
            .map(|c| {
                (
                    c.column_id,
                    tx.column_get(column_key(1, 2, 9, c.column_id))
                        .unwrap()
                        .unwrap(),
                )
            })
            .collect();
        let inputs: Vec<_> = columns
            .iter()
            .map(|(id, bytes)| (9, *id, bytes.as_slice()))
            .collect();
        let ranges = objects.persist(42, &inputs, 1024 * 1024).unwrap();
        mark_object_block(&tx, 1, 2, 9).unwrap();
        for range in ranges {
            let location = ObjectLocation {
                object_id: range.object_id,
                block_id: range.block_id,
                column_id: range.column_id,
                offset: range.offset,
                len: range.len,
                checksum: range.checksum,
                directory_index: range.directory_index,
            };
            tx.column_put(
                column_key(1, 2, 9, range.column_id),
                encode_object_location(&location).unwrap(),
            )
            .unwrap();
        }
        publish(&tx, 1, 2, 0, &schema, &[block]).unwrap();
        tx.commit().unwrap();
        let saved_object = std::fs::read(&object).unwrap();
        let tx = db.begin_write().unwrap();
        for key in tx.column_keys(&table_prefix(KeyKind::Table, 1, 2)).unwrap() {
            tx.column_delete(key).unwrap();
        }
        tx.commit().unwrap();
        assert_eq!(
            reclaim_unreachable_objects(&db).unwrap_err().kind(),
            io::ErrorKind::InvalidData
        );
        assert_eq!(std::fs::read(object).unwrap(), saved_object);
    }

    #[test]
    fn gc_rejects_each_published_key_kind_without_head() {
        let root = TestDir::new();
        let db = root.open();
        super::super::column_mvcc::Publisher::open(&db).unwrap();
        for kind in KeyKind::Block as u8..=KeyKind::Overlay as u8 {
            let mut key = vec![1, kind];
            key.extend_from_slice(&u64::MAX.to_be_bytes());
            key.extend_from_slice(&u64::MAX.to_be_bytes());
            key.push(1);
            let tx = db.begin_write().unwrap();
            tx.column_put(&key, [1]).unwrap();
            tx.commit().unwrap();
            assert_eq!(
                gc_tables(&db.begin_read().unwrap()).unwrap_err().kind(),
                io::ErrorKind::InvalidData
            );
            let tx = db.begin_write().unwrap();
            tx.column_delete(&key).unwrap();
            tx.commit().unwrap();
        }
        // Short key under KeyKind::Table (18 bytes < 19) must still be rejected.
        let mut short_table_key = vec![1, KeyKind::Table as u8];
        short_table_key.extend_from_slice(&1_u64.to_be_bytes());
        short_table_key.extend_from_slice(&2_u64.to_be_bytes());
        let tx = db.begin_write().unwrap();
        tx.column_put(&short_table_key, [1]).unwrap();
        tx.commit().unwrap();
        assert_eq!(
            gc_tables(&db.begin_read().unwrap()).unwrap_err().kind(),
            io::ErrorKind::InvalidData
        );
    }

    #[test]
    fn named_delta_rejects_independent_clear_and_missing_index() {
        let root = TestDir::new();
        drop(crate::engine::Engine::open_column_candidate(&root.0).unwrap());
        let db = Database::builder()
            .create(root.0.join(crate::storage::DATABASE_FILE))
            .unwrap();
        super::super::column_mvcc::Publisher::open(&db).unwrap();
        let schema = SchemaVersion::new(1, vec![field("a")], vec![]).unwrap();
        let tx = db.begin_write().unwrap();
        create(&tx, 1, 2, &schema).unwrap();
        tx.commit().unwrap();
        let tx = db.begin_write().unwrap();
        let pinned = pin_generation(&tx, 1, 2, 7, 0).unwrap();
        write_frozen_row(
            &tx,
            1,
            2,
            7,
            FrozenRow {
                row_id: 3,
                sort_key: vec![],
                row: None,
            },
        )
        .unwrap();
        retain_named(
            &tx,
            1,
            2,
            7,
            NamedSnapshotRoot {
                read_seq: 0,
                pinned,
                private_row_count: 0,
                private_overlay_count: 0,
                private_digest: [0; 32],
            },
        )
        .unwrap();
        tx.commit().unwrap();
        let tx = db.begin_write().unwrap();
        assert_eq!(
            clear_frozen(&tx, 1, 2, 7).unwrap_err().kind(),
            io::ErrorKind::InvalidData
        );
        tx.column_delete(frozen_index_key(
            1,
            2,
            7,
            super::super::column_format::TABLE_FROZEN_ROW,
        ))
        .unwrap();
        tx.commit().unwrap();
        let view = db.begin_read().unwrap();
        assert_eq!(
            inspect_named_roots(&view).unwrap_err().kind(),
            io::ErrorKind::InvalidData
        );
        assert_eq!(
            visit_frozen_snapshot(&view, 1, 2, 7, |_| Ok(()), |_| Ok(()))
                .unwrap_err()
                .kind(),
            io::ErrorKind::InvalidData
        );
        drop(view);
        drop(db);
        assert!(crate::engine::Engine::open_column_candidate(&root.0).is_err());
    }

    #[test]
    fn pin_rejects_old_sequence_after_generation_advances() {
        let root = TestDir::new();
        let db = root.open();
        super::super::column_mvcc::Publisher::open(&db).unwrap();
        let schema = SchemaVersion::new(1, vec![field("a")], vec![]).unwrap();
        let tx = db.begin_write().unwrap();
        create(&tx, 1, 2, &schema).unwrap();
        let block = stage_with_row_ids(&tx, 9);
        publish(&tx, 1, 2, 0, &schema, &[block]).unwrap();
        tx.column_put([1, 9, 1], 1u64.to_be_bytes()).unwrap();
        tx.commit().unwrap();
        let tx = db.begin_write().unwrap();
        assert_eq!(
            pin_generation(&tx, 1, 2, 7, 0).unwrap_err().kind(),
            io::ErrorKind::InvalidData
        );
        let pin = pin_generation(&tx, 1, 2, 7, 1).unwrap();
        assert_eq!(pin.generation, 1);
        retain_named(
            &tx,
            1,
            2,
            7,
            NamedSnapshotRoot {
                read_seq: 1,
                pinned: pin,
                private_row_count: 0,
                private_overlay_count: 0,
                private_digest: [0; 32],
            },
        )
        .unwrap();
    }

    #[test]
    fn frozen_overlay_rejects_wrong_row_id_at_slot() {
        let root = TestDir::new();
        drop(crate::engine::Engine::open_column_candidate(&root.0).unwrap());
        let db = Database::builder()
            .create(root.0.join(crate::storage::DATABASE_FILE))
            .unwrap();
        super::super::column_mvcc::Publisher::open(&db).unwrap();
        let schema = SchemaVersion::new(1, vec![field("a")], vec![]).unwrap();
        let tx = db.begin_write().unwrap();
        create(&tx, 1, 2, &schema).unwrap();
        let block = stage_with_row_ids(&tx, 9);
        publish(&tx, 1, 2, 0, &schema, &[block]).unwrap();
        tx.commit().unwrap();
        let tx = db.begin_write().unwrap();
        let bad = FrozenOverlay {
            block_id: 9,
            offset: 1,
            row_id: 2,
        };
        assert_eq!(
            write_frozen_overlay(&tx, 1, 2, 7, bad.clone())
                .unwrap_err()
                .kind(),
            io::ErrorKind::InvalidData
        );
        let pinned = pin_generation(&tx, 1, 2, 7, 0).unwrap();
        for row_id in [2, 3] {
            write_frozen_row(
                &tx,
                1,
                2,
                7,
                FrozenRow {
                    row_id,
                    sort_key: vec![],
                    row: None,
                },
            )
            .unwrap();
        }
        write_frozen_overlay(
            &tx,
            1,
            2,
            7,
            FrozenOverlay {
                block_id: 9,
                offset: 1,
                row_id: 3,
            },
        )
        .unwrap();
        retain_named(
            &tx,
            1,
            2,
            7,
            NamedSnapshotRoot {
                read_seq: 0,
                pinned,
                private_row_count: 0,
                private_overlay_count: 0,
                private_digest: [0; 32],
            },
        )
        .unwrap();
        tx.commit().unwrap();
        let tx = db.begin_write().unwrap();
        tx.column_put(
            super::super::column_format::frozen_overlay_key(1, 2, 7, 9, 1),
            encode_snapshot_record(
                b"MPO1",
                &FrozenValue {
                    tenant: 1,
                    table: 2,
                    snapshot: 7,
                    value: bad,
                },
            )
            .unwrap(),
        )
        .unwrap();
        let mut retention = lock_retention(&tx, 1, 2).unwrap();
        let (rows, overlays, digest) = frozen_summary(|key| tx.column_get(key), 1, 2, 7).unwrap();
        let named = retention.named.get_mut(&7).unwrap();
        named.private_row_count = rows;
        named.private_overlay_count = overlays;
        named.private_digest = digest;
        tx.column_put(retention_key(1, 2), encode(&retention).unwrap())
            .unwrap();
        tx.commit().unwrap();
        let view = db.begin_read().unwrap();
        assert_eq!(
            inspect_named_roots(&view).unwrap_err().kind(),
            io::ErrorKind::InvalidData
        );
        drop(view);
        drop(db);
        assert!(crate::engine::Engine::open_column_candidate(&root.0).is_err());
    }

    #[test]
    fn v88_column_inspection_rejects_missing_segments_and_corrupt_roots() {
        let root = TestDir::new();
        drop(crate::engine::Engine::open_column_candidate(&root.0).unwrap());
        let store = root.0.join(crate::storage::DATABASE_FILE);
        // This physical fixture has no SQL snapshot catalog. The engine also
        // checks the correspondence between physical roots and SQL members.
        let inspect_roots = || {
            let db = Database::builder().create(&store).unwrap();
            inspect_named_roots(&db.begin_read().unwrap())
        };
        let saved_segment;
        let saved_retention;
        let saved_row;
        {
            let db = Database::builder().create(&store).unwrap();
            super::super::column_mvcc::Publisher::open(&db).unwrap();
            let schema = SchemaVersion::new(1, vec![field("a")], vec![]).unwrap();
            let tx = db.begin_write().unwrap();
            tx.open_table(crate::storage::FORMAT)
                .unwrap()
                .insert("version", 87)
                .unwrap();
            create(&tx, 1, 2, &schema).unwrap();
            let block = stage_with_row_ids(&tx, 9);
            publish(&tx, 1, 2, 0, &schema, &[block]).unwrap();
            tx.commit().unwrap();
            let tx = db.begin_write().unwrap();
            pin_generation(&tx, 1, 2, 7, 0).unwrap();
            drop(tx);
            assert_eq!(
                db.begin_read()
                    .unwrap()
                    .open_table(crate::storage::FORMAT)
                    .unwrap()
                    .get("version")
                    .unwrap()
                    .unwrap()
                    .value(),
                87
            );
            let tx = db.begin_write().unwrap();
            let pinned = pin_generation(&tx, 1, 2, 7, 0).unwrap();
            write_frozen_row(
                &tx,
                1,
                2,
                7,
                FrozenRow {
                    row_id: 3,
                    sort_key: vec![9],
                    row: None,
                },
            )
            .unwrap();
            write_frozen_overlay(
                &tx,
                1,
                2,
                7,
                FrozenOverlay {
                    block_id: 9,
                    offset: 1,
                    row_id: 3,
                },
            )
            .unwrap();
            retain_named(
                &tx,
                1,
                2,
                7,
                NamedSnapshotRoot {
                    read_seq: 0,
                    pinned,
                    private_row_count: 0,
                    private_overlay_count: 0,
                    private_digest: [0; 32],
                },
            )
            .unwrap();
            tx.commit().unwrap();
            let view = db.begin_read().unwrap();
            saved_segment = view
                .column_get(super::super::column_format::pinned_generation_key(
                    1, 2, 1, 1,
                ))
                .unwrap()
                .unwrap();
            saved_retention = view.column_get(retention_key(1, 2)).unwrap().unwrap();
            saved_row = view
                .column_get(super::super::column_format::frozen_row_key(1, 2, 7, 3))
                .unwrap()
                .unwrap();
        }
        inspect_roots().unwrap();
        {
            let db = Database::builder().create(&store).unwrap();
            let tx = db.begin_write().unwrap();
            tx.column_delete(super::super::column_format::frozen_row_key(1, 2, 7, 3))
                .unwrap();
            tx.commit().unwrap();
        }
        assert!(inspect_roots().is_err());
        {
            let db = Database::builder().create(&store).unwrap();
            let tx = db.begin_write().unwrap();
            tx.column_put(
                super::super::column_format::frozen_row_key(1, 2, 7, 3),
                &saved_row,
            )
            .unwrap();
            tx.column_delete(super::super::column_format::pinned_generation_key(
                1, 2, 1, 1,
            ))
            .unwrap();
            tx.commit().unwrap();
        }
        assert!(inspect_roots().is_err());
        {
            let db = Database::builder().create(&store).unwrap();
            let tx = db.begin_write().unwrap();
            tx.column_put(
                super::super::column_format::pinned_generation_key(1, 2, 1, 1),
                &saved_segment,
            )
            .unwrap();
            let mut retention: Retention = decode(&saved_retention).unwrap();
            retention.named.get_mut(&7).unwrap().pinned.manifest_digest[0] ^= 1;
            tx.column_put(retention_key(1, 2), encode(&retention).unwrap())
                .unwrap();
            tx.commit().unwrap();
        }
        assert!(inspect_roots().is_err());
        {
            let db = Database::builder().create(&store).unwrap();
            let tx = db.begin_write().unwrap();
            tx.column_delete(retention_key(1, 2)).unwrap();
            tx.commit().unwrap();
        }
        assert!(inspect_roots().is_err());
    }

    #[test]
    fn v88_column_sql_remains_writable() {
        let root = TestDir::new();
        let engine = crate::engine::Engine::open_column_candidate(&root.0).unwrap();
        engine
            .session()
            .execute("CREATE TABLE t(id INT PRIMARY KEY)", &[], false)
            .unwrap();
        drop(engine);
        {
            let db = Database::builder()
                .create(root.0.join(crate::storage::DATABASE_FILE))
                .unwrap();
            let tx = db.begin_write().unwrap();
            tx.open_table(crate::storage::FORMAT)
                .unwrap()
                .insert("version", 88)
                .unwrap();
            tx.commit().unwrap();
        }
        assert!(crate::engine::Engine::open(&root.0).is_err());
        let engine = crate::engine::Engine::open_column_candidate(&root.0).unwrap();
        let mut session = engine.session();
        session
            .execute("INSERT INTO t VALUES (1)", &[], false)
            .unwrap();
        session
            .execute("UPDATE t SET id=2 WHERE id=1", &[], false)
            .unwrap();
        session
            .execute("CREATE TABLE t2(id INT PRIMARY KEY)", &[], false)
            .unwrap();
        session
            .execute("INSERT INTO t2 VALUES (3)", &[], false)
            .unwrap();
        drop(session);
        drop(engine);
        drop(crate::engine::Engine::open_column_candidate(&root.0).unwrap());
    }
    #[test]
    fn snapshot_record_envelope_rejects_corruption() {
        let bytes = encode_snapshot_record(b"MPG1", &42u64).unwrap();
        assert_eq!(&bytes[..10], b"MPG1\x01\x00\x02\x00\x00\x00");
        assert_eq!(
            bytes,
            b"MPG1\x01\x00\x02\x00\x00\x00\x88\xb0\x24\x32\x34\x32"
        );
        assert_eq!(decode_snapshot_record::<u64>(b"MPG1", &bytes).unwrap(), 42);
        assert!(decode_snapshot_record::<u64>(b"MPR1", &bytes).is_err());
        for index in [4, 6, 10, 14] {
            let mut damaged = bytes.clone();
            damaged[index] ^= 1;
            assert!(decode_snapshot_record::<u64>(b"MPG1", &damaged).is_err());
        }
        let mut trailing = bytes.clone();
        trailing.push(0);
        assert!(decode_snapshot_record::<u64>(b"MPG1", &trailing).is_err());
        assert!(decode_snapshot_record::<u64>(b"MPG1", &bytes[..13]).is_err());
    }
    #[test]
    fn gc_distinguishes_empty_namespace_from_damaged_metadata() {
        let root = TestDir::new();
        let db = root.open();
        assert_eq!(reclaim_unreachable_objects(&db).unwrap(), 0);
        let snapshot = db.begin_read().unwrap();
        let object_root = snapshot.create_column_object_root().unwrap().to_owned();
        drop(snapshot);
        let orphan = object_root.join("000000000000002a.mobj");
        std::fs::write(&orphan, b"orphan").unwrap();

        let tx = db.begin_write().unwrap();
        tx.column_put([1, 9, 0], [1]).unwrap();
        tx.commit().unwrap();
        assert_eq!(
            reclaim_unreachable_objects(&db).unwrap_err().kind(),
            io::ErrorKind::InvalidData
        );
        assert!(orphan.exists());
        let tx = db.begin_write().unwrap();
        tx.column_delete([1, 9, 0]).unwrap();
        tx.column_put([1, 4, 42], [1]).unwrap();
        tx.commit().unwrap();
        assert_eq!(
            reclaim_unreachable_objects(&db).unwrap_err().kind(),
            io::ErrorKind::InvalidData
        );
        assert!(orphan.exists());
    }

    #[test]
    fn gc_allows_private_fragment_without_initialized_mvcc() {
        let root = TestDir::new();
        let db = root.open();
        let tx = db.begin_write().unwrap();
        let key = crate::column_buffer::FragmentRef {
            tenant: 0,
            table: 0,
            owner: 1,
            generation: 1,
            piece: 0,
            bytes: 0,
            checksum: 0,
            first_sequence: 0,
            end_sequence: 0,
        }
        .key();
        tx.column_stage_private(&key, b"private").unwrap();
        drop(tx);
        assert_eq!(reclaim_unreachable_objects(&db).unwrap(), 0);
    }

    #[test]
    fn gc_with_initialized_empty_catalog_reclaims_orphan() {
        let root = TestDir::new();
        let db = root.open();
        super::super::column_mvcc::Publisher::open(&db).unwrap();
        let snapshot = db.begin_read().unwrap();
        let object_root = snapshot.create_column_object_root().unwrap().to_owned();
        drop(snapshot);
        let orphan = object_root.join("000000000000002a.mobj");
        std::fs::write(&orphan, b"orphan").unwrap();
        assert_eq!(reclaim_unreachable_objects(&db).unwrap(), 1);
        assert!(!orphan.exists());
    }
    #[test]
    fn table_gate_atomic_snapshots_rollback_and_reopen() {
        use super::super::column_mvcc::{CommitOutcome, Publisher};
        let root = TestDir::new();
        {
            let db = root.open();
            let tx = db.begin_write().unwrap();
            tx.open_table(crate::storage::FORMAT)
                .unwrap()
                .insert("version", crate::snapshots::SNAPSHOT_BRANCH_FORMAT_VERSION)
                .unwrap();
            tx.commit().unwrap();
            let publisher = Publisher::open(&db).unwrap();
            let old = publisher.read_view().unwrap();
            assert!(matches!(
                table_layout(&old, 1, 2).unwrap(),
                TableLayout::Rocks
            ));
            let schema = SchemaVersion::new(1, vec![field("a")], vec![]).unwrap();
            let index_key = [1, 5, 42];
            let rejected = publisher.publish(1, None, None, |tx, _| {
                create(tx, 1, 2, &schema)?;
                activate_new_table(tx, 1, 2)?;
                let block = stage(tx, 9, &[0, 1, 2]);
                publish(tx, 1, 2, 0, &schema, &[block])?;
                tx.column_put(index_key, b"index")?;
                Err(invalid("injected rejection"))
            });
            assert!(matches!(rejected, CommitOutcome::Rejected(_)));
            assert!(matches!(
                table_layout(&publisher.read_view().unwrap(), 1, 2).unwrap(),
                TableLayout::Rocks
            ));
            let after_abort = publisher.read_view().unwrap();
            assert_eq!(
                after_abort
                    .snapshot()
                    .open_table(crate::storage::FORMAT)
                    .unwrap()
                    .get("version")
                    .unwrap()
                    .unwrap()
                    .value(),
                crate::snapshots::SNAPSHOT_BRANCH_FORMAT_VERSION
            );
            for key in [
                layout_key(1, 2),
                head_key(1, 2),
                column_key(1, 2, 9, 2),
                index_key.to_vec(),
            ] {
                assert!(after_abort.snapshot().column_get(key).unwrap().is_none());
            }
            let outcome = std::thread::scope(|scope| {
                scope
                    .spawn(|| {
                        publisher.publish(2, None, None, |tx, _| {
                            create(tx, 1, 2, &schema)?;
                            activate_new_table(tx, 1, 2)?;
                            let block = stage(tx, 9, &[0, 1, 2]);
                            publish(tx, 1, 2, 0, &schema, &[block])?;
                            tx.column_put(index_key, b"index")
                        })
                    })
                    .join()
                    .unwrap()
            });
            assert!(matches!(outcome, CommitOutcome::Committed(_)));
            assert!(matches!(
                table_layout(&old, 1, 2).unwrap(),
                TableLayout::Rocks
            ));
            let current = publisher.read_view().unwrap();
            let TableLayout::Column(catalog) = table_layout(&current, 1, 2).unwrap() else {
                panic!("missing column layout")
            };
            assert_eq!(catalog.generation, 1);
            assert_eq!(catalog.block_count, 1);
            inspect_table(current.snapshot(), 1, 2, 1, 100).unwrap();
            assert_eq!(
                current.snapshot().column_get(index_key).unwrap().unwrap(),
                b"index"
            );
            assert!(old.snapshot().column_get(index_key).unwrap().is_none());
            let version = current
                .snapshot()
                .open_table(crate::storage::FORMAT)
                .unwrap()
                .get("version")
                .unwrap()
                .unwrap()
                .value();
            assert_eq!(version, HOT_V2_FORMAT_VERSION);
            assert!(version > crate::snapshots::SNAPSHOT_BRANCH_FORMAT_VERSION);
        }
        {
            let db = root.open();
            let publisher = Publisher::open(&db).unwrap();
            let view = publisher.read_view().unwrap();
            assert!(matches!(
                table_layout(&view, 1, 2).unwrap(),
                TableLayout::Column(_)
            ));
            inspect_table(view.snapshot(), 1, 2, 1, 100).unwrap();
        }
    }

    #[test]
    fn table_gate_refuses_corruption_and_unvalidated_existing_tables() {
        use super::super::column_mvcc::Publisher;
        let root = TestDir::new();
        let db = root.open();
        let publisher = Publisher::open(&db).unwrap();
        let schema = SchemaVersion::new(1, vec![field("a")], vec![]).unwrap();
        let tx = db.begin_write().unwrap();
        create(&tx, 1, 2, &schema).unwrap();
        let legacy = serde_json::json!({"fields": [], "id": 2, "primary": [], "sequence": null});
        tx.open_table(crate::storage::CATALOG)
            .unwrap()
            .insert("default.t", serde_json::to_vec(&legacy).unwrap().as_slice())
            .unwrap();
        assert!(
            activate_new_table(&tx, 1, 2)
                .unwrap_err()
                .to_string()
                .contains("validated migration")
        );
        drop(tx);
        let tx = db.begin_write().unwrap();
        tx.column_put(layout_key(1, 2), [2]).unwrap();
        tx.commit().unwrap();
        assert!(table_layout(&publisher.read_view().unwrap(), 1, 2).is_err());
        let tx = db.begin_write().unwrap();
        tx.column_put(layout_key(1, 2), [1]).unwrap();
        tx.commit().unwrap();
        assert!(table_layout(&publisher.read_view().unwrap(), 1, 2).is_err());
        let tx = db.begin_write().unwrap();
        tx.open_table(crate::storage::FORMAT)
            .unwrap()
            .insert("version", AUTHORITATIVE_FORMAT_VERSION)
            .unwrap();
        tx.commit().unwrap();
        assert!(table_layout(&publisher.read_view().unwrap(), 1, 2).is_err());
    }

    #[test]
    fn table_gate_legacy_sql_reopen_and_engine_rejects_new_format() {
        let root = TestDir::new();
        {
            let engine = crate::engine::Engine::open(&root.0).unwrap();
            let mut session = engine.session();
            session
                .execute("create table t (id int primary key)", &[], false)
                .unwrap();
            session
                .execute("insert into t values (1)", &[], false)
                .unwrap();
        }
        {
            let engine = crate::engine::Engine::open(&root.0).unwrap();
            let mut session = engine.session();
            let result = session.execute("select * from t", &[], false).unwrap();
            assert_eq!(result.rows.len(), 1);
            assert!(matches!(
                result.rows[0].as_slice(),
                [crate::types::Cell::Int(1)]
            ));
        }
        {
            let db = Database::builder()
                .create(root.0.join(crate::storage::DATABASE_FILE))
                .unwrap();
            let tx = db.begin_write().unwrap();
            let sql = tx.open_table(crate::storage::CATALOG).unwrap();
            let entry = sql.get("default.t").unwrap().unwrap();
            let legacy: crate::types::Schema = serde_json::from_slice(entry.value()).unwrap();
            drop(sql);
            let id = legacy.id.unwrap();
            let schema = SchemaVersion::new(1, vec![field("a")], vec![]).unwrap();
            create(&tx, 0, id, &schema).unwrap();
            assert!(
                activate_new_table(&tx, 0, id)
                    .unwrap_err()
                    .to_string()
                    .contains("validated migration")
            );
            drop(tx);
            let tx = db.begin_write().unwrap();
            tx.open_table(crate::storage::FORMAT)
                .unwrap()
                .insert("version", AUTHORITATIVE_FORMAT_VERSION)
                .unwrap();
            tx.commit().unwrap();
        }
        let error = match crate::engine::Engine::open(&root.0) {
            Ok(_) => panic!("SQL engine accepted an unsupported layout"),
            Err(error) => error,
        };
        assert!(error.message.contains("unsupported storage format"));
    }

    #[test]
    fn table_gate_process_restart_before_and_after_commit() {
        use super::super::column_mvcc::{CommitOutcome, Publisher};
        const CHILD: &str = "MORS_COLUMN_GATE_CHILD";
        const ROOT: &str = "MORS_COLUMN_GATE_ROOT";
        if let Ok(mode) = std::env::var(CHILD) {
            let root = std::path::PathBuf::from(std::env::var_os(ROOT).unwrap());
            let db = Database::builder().create(root.join("db")).unwrap();
            let tx = db.begin_write().unwrap();
            tx.open_table(crate::storage::FORMAT)
                .unwrap()
                .insert("version", 83)
                .unwrap();
            tx.commit().unwrap();
            let publisher = Publisher::open(&db).unwrap();
            let schema = SchemaVersion::new(1, vec![field("a")], vec![]).unwrap();
            let hold = || -> ! {
                std::fs::write(root.join("ready"), b"ready").unwrap();
                loop {
                    std::thread::park();
                }
            };
            let result = publisher.publish(91, None, None, |tx, _| {
                create(tx, 1, 2, &schema)?;
                activate_new_table(tx, 1, 2)?;
                let block = stage(tx, 9, &[0, 1, 2]);
                publish(tx, 1, 2, 0, &schema, &[block])?;
                tx.column_put([1, 5, 42], b"index")?;
                if mode == "before" {
                    hold();
                }
                Ok(())
            });
            assert!(matches!(result, CommitOutcome::Committed(_)));
            hold();
        }
        for mode in ["before", "after"] {
            let root = TestDir::new();
            std::fs::create_dir(&root.0).unwrap();
            let mut child = std::process::Command::new(std::env::current_exe().unwrap())
                .arg("--exact")
                .arg("storage::column_catalog::tests::table_gate_process_restart_before_and_after_commit")
                .env(CHILD, mode).env(ROOT, &root.0).spawn().unwrap();
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
            while !root.0.join("ready").exists() && std::time::Instant::now() < deadline {
                if let Some(status) = child.try_wait().unwrap() {
                    panic!("child exited before fault point: {status}");
                }
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            let reached = root.0.join("ready").exists();
            child.kill().unwrap();
            child.wait().unwrap();
            assert!(reached, "child did not reach fault point");
            let db = Database::builder().open(root.0.join("db")).unwrap();
            let publisher = Publisher::open(&db).unwrap();
            let view = publisher.read_view().unwrap();
            let version = view
                .snapshot()
                .open_table(crate::storage::FORMAT)
                .unwrap()
                .get("version")
                .unwrap()
                .unwrap()
                .value();
            if mode == "before" {
                assert_eq!(version, 83);
                assert!(matches!(
                    table_layout(&view, 1, 2).unwrap(),
                    TableLayout::Rocks
                ));
                assert!(view.snapshot().column_get([1, 5, 42]).unwrap().is_none());
                assert_eq!(publisher.resolve(91).unwrap(), None);
            } else {
                assert_eq!(version, HOT_V2_FORMAT_VERSION);
                assert!(matches!(
                    table_layout(&view, 1, 2).unwrap(),
                    TableLayout::Column(_)
                ));
                inspect_table(view.snapshot(), 1, 2, 1, 100).unwrap();
                assert_eq!(
                    view.snapshot().column_get([1, 5, 42]).unwrap().unwrap(),
                    b"index"
                );
                assert_eq!(publisher.resolve(91).unwrap(), Some(1));
            }
        }
    }
    #[test]
    fn inspect_and_versioned_statistics_survive_reopen_and_detect_damage() {
        let root = TestDir::new();
        let stats = TableStatistics {
            version: 1,
            schema_version: 1,
            sampled_at_seq: 2,
            sampled_rows: 2,
            estimated_rows: 3,
            estimated_bytes: 40,
        };
        {
            let db = root.open();
            let schema = SchemaVersion::new(1, vec![field("a")], vec![]).unwrap();
            let tx = db.begin_write().unwrap();
            create(&tx, 1, 2, &schema).unwrap();
            let block = stage(&tx, 9, &[0, 1, 2]);
            publish(&tx, 1, 2, 0, &schema, &[block]).unwrap();
            publish_statistics(&tx, 1, 2, &stats).unwrap();
            publish_statistics(&tx, 1, 2, &stats).unwrap();
            let mut different = stats.clone();
            different.estimated_rows += 1;
            assert!(publish_statistics(&tx, 1, 2, &different).is_err());
            tx.commit().unwrap();
        }
        {
            let db = root.open();
            let view = db.begin_read().unwrap();
            inspect_table(&view, 1, 2, 1, 10).unwrap();
            assert_eq!(statistics(&view, 1, 2, 1).unwrap(), stats);
            assert!(inspect_table(&view, 1, 2, 0, 10).is_err());
            assert!(inspect_table(&view, 1, 2, 1, 1).is_err());
            let tx = db.begin_write().unwrap();
            tx.column_delete(column_key(1, 2, 9, 2)).unwrap();
            tx.commit().unwrap();
            assert!(inspect_table(&db.begin_read().unwrap(), 1, 2, 1, 10).is_err());
            // The original physical snapshot remains consistent.
            inspect_table(&view, 1, 2, 1, 10).unwrap();
        }
    }
    fn stage(tx: &WriteTransaction, block: u64, ids: &[u32]) -> BlockMeta {
        let columns: Vec<_> = ids
            .iter()
            .map(|&id| {
                let data = vec![id as u8, 42];
                tx.column_put(column_key(1, 2, block, id), &data).unwrap();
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
            block_indexed: false,
            primary_columns: Vec::new(),
            min_row_id: None,
            max_row_id: None,
            min_sort_key: None,
            max_sort_key: None,
            coverage_token: None,
            statistics: None,
            filter: None,
            column_statistics: Vec::new(),
            columns,
        }
    }

    fn stage_with_row_ids(tx: &WriteTransaction, id: u64) -> BlockMeta {
        let mut block = stage(tx, id, &[0, 1, 2]);
        for column in 0..3 {
            let (kind, values) = if column < 2 {
                (
                    crate::types::Kind::Uint64,
                    vec![crate::types::Cell::UInt(2), crate::types::Cell::UInt(3)],
                )
            } else {
                (
                    crate::types::Kind::Int,
                    vec![crate::types::Cell::Int(2), crate::types::Cell::Int(3)],
                )
            };
            let data = super::super::column_format::encode_column(&kind, 1, &values)
                .unwrap()
                .bytes;
            tx.column_put(column_key(1, 2, id, column), &data).unwrap();
            block.columns[column as usize].bytes = data.len() as u64;
            block.columns[column as usize].checksum = crc32fast::hash(&data);
        }
        block.encoded_bytes = block.columns.iter().map(|column| column.bytes).sum();
        block
    }

    #[test]
    fn lz4_inline_publication_upgrades_format_and_rejects_downgrade() {
        use crate::types::{Cell, Kind};
        let root = TestDir::new();
        let db = root.open();
        let schema = SchemaVersion::new(1, vec![field("a")], vec![]).unwrap();
        let tx = db.begin_write().unwrap();
        tx.open_table(crate::storage::FORMAT)
            .unwrap()
            .insert("version", HOT_V2_FORMAT_VERSION)
            .unwrap();
        create(&tx, 1, 2, &schema).unwrap();
        let mut block = stage(&tx, 9, &[0, 1, 2]);
        let values = vec![Cell::Int(42); 256];
        let bytes =
            super::super::column_format::encode_column_compressed(&Kind::Int, 1, &values, false)
                .unwrap()
                .bytes;
        assert_eq!(bytes[9], 2);
        tx.column_put(column_key(1, 2, 9, 2), &bytes).unwrap();
        block.rows = 256;
        block.columns[2].bytes = bytes.len() as u64;
        block.columns[2].checksum = crc32fast::hash(&bytes);
        block.encoded_bytes = block.columns.iter().map(|c| c.bytes).sum();
        publish(&tx, 1, 2, 0, &schema, std::slice::from_ref(&block)).unwrap();
        tx.commit().unwrap();
        let view = db.begin_read().unwrap();
        assert_eq!(
            view.open_table(crate::storage::FORMAT)
                .unwrap()
                .get("version")
                .unwrap()
                .unwrap()
                .value(),
            COMPRESSED_MCOL_FORMAT_VERSION
        );
        inspect_table(&view, 1, 2, 1, crate::types::MAX_SCAN).unwrap();
        drop(view);
        let tx = db.begin_write().unwrap();
        tx.open_table(crate::storage::FORMAT)
            .unwrap()
            .insert("version", BLOCK_INDEX_FORMAT_VERSION)
            .unwrap();
        tx.commit().unwrap();
        let view = db.begin_read().unwrap();
        assert!(read_column(&view, 1, 2, 9, &block.columns[2], crate::types::MAX_SCAN).is_err());
        drop(view);
        let tx = db.begin_write().unwrap();
        assert!(publish(&tx, 1, 2, 1, &schema, std::slice::from_ref(&block)).is_err());
    }

    #[test]
    fn lz4_object_publish_version_gate_and_old_engine_reject() {
        use super::super::column_format as format;
        use super::super::column_objects::ColumnObjects;
        use crate::types::{Cell, Kind, Schema};
        let child_mode = std::env::var("MORS_LZ4_CATALOG_CHILD").ok();
        let root = match child_mode {
            Some(_) => TestDir(std::env::var_os("MORS_LZ4_CATALOG_ROOT").unwrap().into()),
            None => TestDir::new(),
        };
        let checkpoint = |point: &str| {
            if child_mode.as_deref() == Some(point) {
                std::fs::write(root.0.join("ready"), point).unwrap();
                loop {
                    std::thread::park();
                }
            }
        };
        let schema = SchemaVersion::new(1, vec![field("a")], vec![]).unwrap();
        let sql = Schema {
            fields: vec![field("a")],
            primary: vec![0],
            primary_id: Some(7),
            id: Some(2),
            database_id: None,
            indexes: Vec::new(),
            foreign_keys: Vec::new(),
            sequence: None,
            view: false,
            created_time: None,
            comment: String::new(),
        };
        {
            std::fs::create_dir_all(&root.0).unwrap();
            let db = Database::builder()
                .create(root.0.join(crate::storage::DATABASE_FILE))
                .unwrap();
            let tx = db.begin_write().unwrap();
            tx.open_table(crate::storage::FORMAT)
                .unwrap()
                .insert("version", HOT_V2_FORMAT_VERSION)
                .unwrap();
            create(&tx, 0, 2, &schema).unwrap();
            activate_new_table(&tx, 0, 2).unwrap();
            tx.open_table(crate::storage::CATALOG)
                .unwrap()
                .insert("default.t", serde_json::to_vec(&sql).unwrap().as_slice())
                .unwrap();
            tx.commit().unwrap();
            let view = db.begin_read().unwrap();
            let objects = ColumnObjects::open(view.create_column_object_root().unwrap()).unwrap();
            let mut blocks = Vec::new();
            let tx = db.begin_write().unwrap();
            for block_id in [9, 10] {
                let mut cols = Vec::new();
                for id in 0..3 {
                    let kind = if id < 2 { Kind::Uint64 } else { Kind::Int };
                    let value = if id < 2 { Cell::UInt(7) } else { Cell::Int(7) };
                    let values = vec![value; 256];
                    let bytes =
                        format::encode_cold_column(&kind, 1, &values, false, block_id == 10)
                            .unwrap()
                            .bytes;
                    assert_eq!(bytes[9], if block_id == 10 { 2 } else { 0 });
                    cols.push((id, bytes));
                }
                let inputs: Vec<_> = cols
                    .iter()
                    .map(|(id, bytes)| (block_id, *id, bytes.as_slice()))
                    .collect();
                let ranges = objects.persist(block_id, &inputs, 1024 * 1024).unwrap();
                mark_object_block(&tx, 0, 2, block_id).unwrap();
                let mut refs = Vec::new();
                for (range, (id, bytes)) in ranges.iter().zip(&cols) {
                    let loc = ObjectLocation {
                        object_id: range.object_id,
                        block_id,
                        column_id: *id,
                        offset: range.offset,
                        len: range.len,
                        checksum: range.checksum,
                        directory_index: range.directory_index,
                    };
                    tx.column_put(
                        column_key(0, 2, block_id, *id),
                        encode_object_location(&loc).unwrap(),
                    )
                    .unwrap();
                    refs.push(ColumnRef {
                        column_id: *id,
                        bytes: bytes.len() as u64,
                        checksum: crc32fast::hash(bytes),
                    });
                }
                blocks.push(BlockMeta {
                    block_id,
                    schema_version: 1,
                    rows: 256,
                    encoded_bytes: refs.iter().map(|r| r.bytes).sum(),
                    block_indexed: false,
                    primary_columns: Vec::new(),
                    min_row_id: None,
                    max_row_id: None,
                    min_sort_key: None,
                    max_sort_key: None,
                    coverage_token: None,
                    statistics: None,
                    filter: None,
                    column_statistics: Vec::new(),
                    columns: refs,
                });
            }
            publish(&tx, 0, 2, 0, &schema, &blocks).unwrap();
            assert_eq!(
                tx.open_table(crate::storage::FORMAT)
                    .unwrap()
                    .get("version")
                    .unwrap()
                    .unwrap()
                    .value(),
                COMPRESSED_MCOL_FORMAT_VERSION
            );
            checkpoint("before");
            tx.commit().unwrap();
            checkpoint("after");
            drop(view);
            let tx = db.begin_write().unwrap();
            inspect_sql_catalog(&tx, COMPRESSED_MCOL_FORMAT_VERSION).unwrap();
            drop(tx);
            let tx = db.begin_write().unwrap();
            tx.open_table(crate::storage::FORMAT)
                .unwrap()
                .insert("version", BLOCK_INDEX_FORMAT_VERSION)
                .unwrap();
            tx.commit().unwrap();
            let view = db.begin_read().unwrap();
            assert!(read_column(&view, 0, 2, 10, &blocks[1].columns[2], 1024 * 1024).is_err());
            assert!(read_column(&view, 0, 2, 9, &blocks[0].columns[2], 1024 * 1024).is_ok());
            drop(view);
            let tx = db.begin_write().unwrap();
            tx.open_table(crate::storage::FORMAT)
                .unwrap()
                .insert("version", COMPRESSED_MCOL_FORMAT_VERSION)
                .unwrap();
            tx.commit().unwrap();
        }
        let error = match crate::engine::Engine::open(&root.0) {
            Ok(_) => panic!("baseline reader opened format 87"),
            Err(error) => error,
        };
        assert!(error.message.contains("unsupported storage format"));
        {
            let db = Database::builder()
                .open(root.0.join(crate::storage::DATABASE_FILE))
                .unwrap();
            let tx = db.begin_write().unwrap();
            tx.open_table(crate::storage::FORMAT)
                .unwrap()
                .insert("version", NAMED_SNAPSHOT_FORMAT_VERSION + 1)
                .unwrap();
            tx.commit().unwrap();
        }
        let future_error = match crate::engine::Engine::open_column_candidate(&root.0) {
            Ok(_) => panic!("candidate reader opened unsupported future format 88"),
            Err(error) => error,
        };
        assert!(future_error.message.contains("unsupported storage format"));
    }

    #[test]
    fn lz4_object_publication_sigkill_recovery() {
        use std::os::unix::process::ExitStatusExt;
        for mode in ["before", "after"] {
            let root = TestDir::new();
            std::fs::create_dir_all(&root.0).unwrap();
            let child_root = root.0.join("child");
            let mut child = std::process::Command::new(std::env::current_exe().unwrap())
                .arg("--exact")
                .arg("storage::column_catalog::tests::lz4_object_publish_version_gate_and_old_engine_reject")
                .env("MORS_LZ4_CATALOG_CHILD", mode)
                .env("MORS_LZ4_CATALOG_ROOT", &child_root)
                .spawn().unwrap();
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
            while !child_root.join("ready").exists() && std::time::Instant::now() < deadline {
                if let Some(status) = child.try_wait().unwrap() {
                    panic!("child exited before checkpoint: {status}");
                }
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            let reached = child_root.join("ready").exists();
            child.kill().unwrap();
            assert_eq!(child.wait().unwrap().signal(), Some(9));
            assert!(reached, "child did not reach checkpoint");
            let db = Database::builder()
                .open(child_root.join(crate::storage::DATABASE_FILE))
                .unwrap();
            let view = db.begin_read().unwrap();
            let version = view
                .open_table(crate::storage::FORMAT)
                .unwrap()
                .get("version")
                .unwrap()
                .unwrap()
                .value();
            assert_eq!(
                version,
                if mode == "after" {
                    COMPRESSED_MCOL_FORMAT_VERSION
                } else {
                    HOT_V2_FORMAT_VERSION
                }
            );
            let cat = catalog_snapshot(&view, 0, 2).unwrap();
            assert_eq!(cat.block_count, if mode == "after" { 2 } else { 0 });
            drop(view);
            let tx = db.begin_write().unwrap();
            inspect_sql_catalog(&tx, version).unwrap();
        }
    }

    #[test]
    fn lz4_wide_50000_rows_object_measurement() {
        use super::super::{column_format as format, column_objects::ColumnObjects};
        use crate::types::{Cell, Kind};
        let root = TestDir::new();
        let db = root.open();
        let kinds = [
            Kind::Uint64,
            Kind::Uint64,
            Kind::Int,
            Kind::Decimal(15, 2),
            Kind::Date,
            Kind::Text,
        ];
        let mut fields = Vec::new();
        for (i, kind) in kinds[2..].iter().enumerate() {
            let mut f = field(&format!("c{i}"));
            f.kind = kind.clone();
            f.nullable = true;
            fields.push(f);
        }
        let schema = SchemaVersion::new(1, fields, vec![]).unwrap();
        let view = db.begin_read().unwrap();
        let objects = ColumnObjects::open(view.create_column_object_root().unwrap()).unwrap();
        let mut columns = Vec::new();
        let mut original = 0usize;
        let mut compressed = 0usize;
        for (id, kind) in kinds.iter().enumerate() {
            let values: Vec<Cell> = (0..50_000)
                .map(|row| {
                    if id >= 2 && row % 19 == 0 {
                        return Cell::Null;
                    }
                    match id {
                        0 => Cell::UInt(row as u64 + 1),
                        1 => Cell::UInt(10),
                        2 => Cell::Int((row % 1000) as i64),
                        3 => Cell::Decimal(format!("{}.00", row % 100)),
                        4 => Cell::Date(format!("2024-{:02}-{:02}", row % 12 + 1, row % 28 + 1)),
                        _ => Cell::Text(format!("category-{:02}", row % 16)),
                    }
                })
                .collect();
            let raw = format::encode_column(kind, 1, &values).unwrap();
            let packed = format::encode_column_compressed(kind, 1, &values, true).unwrap();
            original += raw.bytes.len();
            compressed += packed.bytes.len();
            assert_eq!(
                format::decode_column_bounded(kind, 1, &packed.bytes, crate::types::MAX_SCAN)
                    .unwrap(),
                values
            );
            columns.push((id as u32, packed.bytes));
        }
        eprintln!(
            "50000 rows, six MCOL columns: raw={original} compressed={compressed} ratio={:.4}",
            compressed as f64 / original as f64
        );
        assert!(compressed < original);
        let inputs: Vec<_> = columns
            .iter()
            .map(|(id, bytes)| (42, *id, bytes.as_slice()))
            .collect();
        let ranges = objects
            .persist(42, &inputs, crate::types::MAX_SCAN)
            .unwrap();
        let tx = db.begin_write().unwrap();
        tx.open_table(crate::storage::FORMAT)
            .unwrap()
            .insert("version", HOT_V2_FORMAT_VERSION)
            .unwrap();
        create(&tx, 0, 2, &schema).unwrap();
        mark_object_block(&tx, 0, 2, 42).unwrap();
        let mut refs = Vec::new();
        for (range, (id, bytes)) in ranges.iter().zip(&columns) {
            let loc = ObjectLocation {
                object_id: range.object_id,
                block_id: 42,
                column_id: *id,
                offset: range.offset,
                len: range.len,
                checksum: range.checksum,
                directory_index: range.directory_index,
            };
            tx.column_put(
                column_key(0, 2, 42, *id),
                encode_object_location(&loc).unwrap(),
            )
            .unwrap();
            refs.push(ColumnRef {
                column_id: *id,
                bytes: bytes.len() as u64,
                checksum: crc32fast::hash(bytes),
            });
        }
        let block = BlockMeta {
            block_id: 42,
            schema_version: 1,
            rows: 50_000,
            encoded_bytes: refs.iter().map(|r| r.bytes).sum(),
            block_indexed: false,
            primary_columns: Vec::new(),
            min_row_id: None,
            max_row_id: None,
            min_sort_key: None,
            max_sort_key: None,
            coverage_token: None,
            statistics: None,
            filter: None,
            column_statistics: Vec::new(),
            columns: refs,
        };
        publish(&tx, 0, 2, 0, &schema, std::slice::from_ref(&block)).unwrap();
        tx.commit().unwrap();
        drop(view);
        let view = db.begin_read().unwrap();
        for (reference, (_, expected)) in block.columns.iter().zip(&columns) {
            assert_eq!(
                read_column(&view, 0, 2, 42, reference, crate::types::MAX_SCAN).unwrap(),
                *expected
            );
        }
    }
    #[test]
    fn block_index_metadata_defaults_and_validation() {
        let root = TestDir::new();
        let db = root.open();
        let tx = db.begin_write().unwrap();
        let schema = SchemaVersion::new(1, vec![field("a")], vec![]).unwrap();
        let mut block = stage(&tx, 9, &[0, 1, 2]);
        assert_eq!(
            encoded_block_bytes(&block).unwrap(),
            encode_block(&block).unwrap().len()
        );
        let legacy = serde_json::to_value(&block).unwrap();
        assert!(legacy.get("block_indexed").is_none());
        assert!(legacy.get("primary_columns").is_none());
        let decoded: BlockMeta = serde_json::from_value(legacy).unwrap();
        assert!(!decoded.block_indexed);
        assert!(decoded.primary_columns.is_empty());
        validate_block(&decoded, &schema).unwrap();
        block.block_indexed = true;
        block.min_sort_key = Some(vec![0, 42, 255]);
        assert_eq!(
            encoded_block_bytes(&block).unwrap(),
            encode_block(&block).unwrap().len()
        );
        assert!(validate_block(&block, &schema).is_err());
        block.primary_columns = vec![2];
        block.min_row_id = Some(10);
        block.max_row_id = Some(11);
        block.min_sort_key = Some(vec![1]);
        block.max_sort_key = Some(vec![2]);
        validate_block(&block, &schema).unwrap();
        let mut bad_span = block.clone();
        bad_span.max_row_id = Some(10);
        assert!(validate_block(&bad_span, &schema).is_err());
        block.primary_columns.push(2);
        assert!(validate_block(&block, &schema).is_err());
        block.primary_columns.pop();
        block.min_row_id = Some(12);
        assert!(validate_block(&block, &schema).is_err());
        block.min_row_id = Some(10);
        tx.open_table(crate::storage::FORMAT)
            .unwrap()
            .insert("version", HOT_V2_FORMAT_VERSION)
            .unwrap();
        create(&tx, 1, 2, &schema).unwrap();
        publish(&tx, 1, 2, 0, &schema, &[block]).unwrap();
        tx.commit().unwrap();
        let view = db.begin_read().unwrap();
        assert_eq!(
            view.open_table(crate::storage::FORMAT)
                .unwrap()
                .get("version")
                .unwrap()
                .unwrap()
                .value(),
            BLOCK_INDEX_FORMAT_VERSION
        );
        let cat = catalog_snapshot(&view, 1, 2).unwrap();
        let blocks = cat.block_pages().next_page(4).unwrap();
        assert_eq!(blocks.len(), 1);
        assert!(blocks[0].block_indexed);
        assert_eq!(blocks[0].primary_columns, vec![2]);
        assert_eq!(blocks[0].min_row_id, Some(10));
        assert_eq!(blocks[0].max_row_id, Some(11));
        assert!(cat.block_by_id(9).unwrap().block_indexed);
        drop(view);
        let tx = db.begin_write().unwrap();
        set_head_counts_for_test(&tx, 1, 2, 1, 0).unwrap();
        tx.commit().unwrap();
        let view = db.begin_read().unwrap();
        assert_eq!(
            catalog_snapshot(&view, 1, 2)
                .unwrap()
                .block_by_id(9)
                .unwrap_err()
                .kind(),
            io::ErrorKind::InvalidData
        );
        drop(view);
        let tx = db.begin_write().unwrap();
        set_head_counts_for_test(&tx, 1, 2, 1, 1).unwrap();
        tx.commit().unwrap();
        // Format gate must fail closed if format version is below 86.
        let tx = db.begin_write().unwrap();
        tx.open_table(crate::storage::FORMAT)
            .unwrap()
            .insert("version", HOT_V2_FORMAT_VERSION)
            .unwrap();
        tx.commit().unwrap();
        let view = db.begin_read().unwrap();
        let cat = catalog_snapshot(&view, 1, 2).unwrap();
        assert!(cat.block_pages().next_page(4).is_err());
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
            let tx = db.begin_write().unwrap();
            create(&tx, 1, 2, &schema).unwrap();
            tx.commit().unwrap();
            let view = db.begin_read().unwrap();
            let tx = db.begin_write().unwrap();
            let block = stage(&tx, 9, &[0, 1, 2]);
            publish(&tx, 1, 2, 0, &schema, &[block]).unwrap();
            tx.commit().unwrap();
            assert_eq!(catalog_snapshot(&view, 1, 2).unwrap().generation, 0);
            assert_eq!(
                catalog_snapshot(&db.begin_read().unwrap(), 1, 2)
                    .unwrap()
                    .block_pages()
                    .next_page(2)
                    .unwrap()
                    .len(),
                1
            );
        }
        {
            let db = root.open();
            assert_eq!(
                catalog_snapshot(&db.begin_read().unwrap(), 1, 2)
                    .unwrap()
                    .generation,
                1
            );
            let tx = db.begin_write().unwrap();
            tx.column_delete(block_key(1, 2, 1, 9)).unwrap();
            tx.commit().unwrap();
            let view = db.begin_read().unwrap();
            let catalog = catalog_snapshot(&view, 1, 2).unwrap();
            assert!(catalog.block_pages().next_page(2).is_err());
            assert_eq!(
                catalog.block_by_id(9).unwrap_err().kind(),
                io::ErrorKind::InvalidData
            );
        }
    }
    #[test]
    fn abort_orphan_schema_ids_and_generation_conflict() {
        let root = TestDir::new();
        let db = root.open();
        let mut schema = SchemaVersion::new(1, vec![field("a"), field("b")], vec![]).unwrap();
        let tx = db.begin_write().unwrap();
        create(&tx, 1, 2, &schema).unwrap();
        tx.commit().unwrap();
        let tx = db.begin_write().unwrap();
        let block = stage(&tx, 9, &[0, 1, 2, 3]);
        publish(&tx, 1, 2, 0, &schema, &[block]).unwrap();
        drop(tx);
        assert!(
            catalog_snapshot(&db.begin_read().unwrap(), 1, 2)
                .unwrap()
                .block_pages()
                .next_page(2)
                .unwrap()
                .is_empty()
        );
        schema.drop_column(2).unwrap();
        assert_eq!(schema.add(field("a")).unwrap(), 4);
        schema.version = 2;
        let tx = db.begin_write().unwrap();
        publish(&tx, 1, 2, 0, &schema, &[]).unwrap();
        tx.commit().unwrap();
        let tx = db.begin_write().unwrap();
        assert!(publish(&tx, 1, 2, 0, &schema, &[]).is_err());
        drop(tx);
        let mut illegal = schema.clone();
        illegal.version = 3;
        illegal.columns[1].id = 2;
        let tx = db.begin_write().unwrap();
        assert!(publish(&tx, 1, 2, 1, &illegal, &[]).is_err());
    }

    #[test]
    fn direct_block_lookup_rejects_corrupt_metadata() {
        let root = TestDir::new();
        let db = root.open();
        let schema = SchemaVersion::new(1, vec![field("a")], vec![]).unwrap();
        let tx = db.begin_write().unwrap();
        create(&tx, 1, 2, &schema).unwrap();
        let block = stage(&tx, 9, &[0, 1, 2]);
        publish(&tx, 1, 2, 0, &schema, std::slice::from_ref(&block)).unwrap();
        tx.commit().unwrap();
        for damaged in [
            {
                let mut b = block.clone();
                b.block_id = 10;
                b
            },
            {
                let mut b = block.clone();
                b.rows = 0;
                b
            },
            {
                let mut b = block.clone();
                b.schema_version = 2;
                b
            },
        ] {
            let tx = db.begin_write().unwrap();
            tx.column_put(block_key(1, 2, 1, 9), encode_block(&damaged).unwrap())
                .unwrap();
            tx.commit().unwrap();
            let view = db.begin_read().unwrap();
            let catalog = catalog_snapshot(&view, 1, 2).unwrap();
            assert_eq!(
                catalog.block_by_id(9).unwrap_err().kind(),
                io::ErrorKind::InvalidData
            );
            assert_eq!(
                catalog.block_pages().next_page(1).unwrap_err().kind(),
                io::ErrorKind::InvalidData
            );
        }
    }

    #[test]
    fn block_pages_keep_order_and_snapshot_across_layout_publication() {
        let root = TestDir::new();
        let db = root.open();
        let schema = SchemaVersion::new(1, vec![field("a")], vec![]).unwrap();
        let tx = db.begin_write().unwrap();
        create(&tx, 1, 2, &schema).unwrap();
        let blocks = [u64::MAX, 3, 7].map(|id| stage(&tx, id, &[0, 1, 2]));
        publish(&tx, 1, 2, 0, &schema, &blocks).unwrap();
        tx.commit().unwrap();
        let view = db.begin_read().unwrap();
        let catalog = catalog_snapshot(&view, 1, 2).unwrap();
        assert_eq!((catalog.generation, catalog.block_count), (1, 3));
        assert_eq!(catalog.block_by_id(7).unwrap().block_id, 7);
        let mut pages = catalog.block_pages();
        assert!(pages.next_page(0).is_err());
        assert_eq!(pages.next_page(1).unwrap()[0].block_id, 3);

        let tx = db.begin_write().unwrap();
        publish(&tx, 1, 2, 1, &schema, &blocks[..1]).unwrap();
        tx.column_delete(block_key(1, 2, 1, 7)).unwrap();
        tx.commit().unwrap();
        assert_eq!(catalog.block_by_id(7).unwrap().block_id, 7);
        let ids: Vec<_> = pages
            .next_page(2)
            .unwrap()
            .into_iter()
            .map(|block| block.block_id)
            .collect();
        assert_eq!(ids, [7, u64::MAX]);
        assert!(pages.next_page(2).unwrap().is_empty());

        let view = db.begin_read().unwrap();
        let catalog = catalog_snapshot(&view, 1, 2).unwrap();
        assert_eq!((catalog.generation, catalog.block_count), (2, 1));
        let mut pages = catalog.block_pages();
        assert_eq!(pages.next_page(1).unwrap()[0].block_id, u64::MAX);
        assert!(pages.next_page(1).unwrap().is_empty());
    }

    #[test]
    fn persisted_unpublished_payload_is_not_visible_after_reopen() {
        let root = TestDir::new();
        {
            let db = root.open();
            let schema = SchemaVersion::new(1, vec![field("a")], vec![]).unwrap();
            let tx = db.begin_write().unwrap();
            create(&tx, 1, 2, &schema).unwrap();
            tx.commit().unwrap();
            let tx = db.begin_write().unwrap();
            stage(&tx, 77, &[0, 1, 2]);
            tx.commit().unwrap();
        }
        let db = root.open();
        let snapshot = db.begin_read().unwrap();
        assert!(
            snapshot
                .column_get(column_key(1, 2, 77, 2))
                .unwrap()
                .is_some()
        );
        assert!(
            catalog_snapshot(&snapshot, 1, 2)
                .unwrap()
                .block_pages()
                .next_page(2)
                .unwrap()
                .is_empty()
        );
    }
    #[test]
    fn old_schema_block_survives_layout_change() {
        let root = TestDir::new();
        let db = root.open();
        let mut schema = SchemaVersion::new(1, vec![field("a")], vec![]).unwrap();
        let tx = db.begin_write().unwrap();
        create(&tx, 1, 2, &schema).unwrap();
        let block = stage(&tx, 9, &[0, 1, 2]);
        publish(&tx, 1, 2, 0, &schema, std::slice::from_ref(&block)).unwrap();
        tx.commit().unwrap();
        schema.version = 2;
        schema.add(field("b")).unwrap();
        let tx = db.begin_write().unwrap();
        publish(&tx, 1, 2, 1, &schema, &[block]).unwrap();
        tx.commit().unwrap();
        let snapshot = db.begin_read().unwrap();
        let current = catalog_snapshot(&snapshot, 1, 2).unwrap();
        assert_eq!(current.schema.version, 2);
        assert_eq!(
            current.block_pages().next_page(1).unwrap()[0].schema_version,
            1
        );
    }

    #[test]
    fn historical_schema_payload_must_match_its_key() {
        let root = TestDir::new();
        let db = root.open();
        let mut schema = SchemaVersion::new(1, vec![field("a")], vec![]).unwrap();
        let tx = db.begin_write().unwrap();
        create(&tx, 1, 2, &schema).unwrap();
        let block = stage(&tx, 9, &[0, 1, 2]);
        publish(&tx, 1, 2, 0, &schema, std::slice::from_ref(&block)).unwrap();
        schema.version = 2;
        publish(&tx, 1, 2, 1, &schema, &[block]).unwrap();
        tx.commit().unwrap();
        let tx = db.begin_write().unwrap();
        tx.column_put(schema_key(1, 2, 1), encode(&schema).unwrap())
            .unwrap();
        tx.commit().unwrap();
        let view = db.begin_read().unwrap();
        let catalog = catalog_snapshot(&view, 1, 2).unwrap();
        assert!(catalog.block_pages().next_page(1).is_err());
        assert!(catalog.block_by_id(9).is_err());
    }
    #[test]
    fn catalog_does_not_read_corrupt_unprojected_payload_after_reopen() {
        let root = TestDir::new();
        {
            let db = root.open();
            let schema = SchemaVersion::new(1, vec![field("a")], vec![]).unwrap();
            let tx = db.begin_write().unwrap();
            create(&tx, 1, 2, &schema).unwrap();
            let block = stage(&tx, 9, &[0, 1, 2]);
            publish(&tx, 1, 2, 0, &schema, &[block]).unwrap();
            tx.commit().unwrap();
            let tx = db.begin_write().unwrap();
            tx.column_put(column_key(1, 2, 9, 2), b"damaged").unwrap();
            tx.commit().unwrap();
        }
        let db = root.open();
        let snapshot = db.begin_read().unwrap();
        let catalog = catalog_snapshot(&snapshot, 1, 2).unwrap();
        let page = catalog.block_pages().next_page(1).unwrap();
        let block = &page[0];
        assert_eq!(
            read_column(&snapshot, 1, 2, block.block_id, &block.columns[0], 2).unwrap(),
            [0, 42]
        );
        assert!(read_column(&snapshot, 1, 2, block.block_id, &block.columns[2], 2).is_err());
        assert_eq!(
            read_column(&snapshot, 1, 2, block.block_id, &block.columns[0], 1)
                .unwrap_err()
                .kind(),
            io::ErrorKind::InvalidInput
        );
    }
    #[test]
    fn durable_roots_and_retirement_are_atomic_and_idempotent() {
        let root = TestDir::new();
        {
            let db = root.open();
            let tx = db.begin_write().unwrap();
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
            let snapshot = db.begin_read().unwrap();
            assert_eq!(
                retention_snapshot(&snapshot, 1, 2).unwrap().roots["snapshot:snapshot"].read_seq,
                8
            );
            assert_eq!(retirement(&snapshot, 1, 2, 4).unwrap().blocks, vec![9]);
            assert_eq!(retirements(&snapshot, 1, 2, None, 1).unwrap()[0].task, 4);
            assert!(retirements(&snapshot, 1, 2, Some(4), 1).unwrap().is_empty());
            let tx = db.begin_write().unwrap();
            release(&tx, 1, 2, RootKind::NamedSnapshot, "snapshot").unwrap();
            tx.commit().unwrap();
            let current = retention_snapshot(&db.begin_read().unwrap(), 1, 2).unwrap();
            assert_eq!(current.roots.len(), 1);
            assert!(current.roots.contains_key("pitr:snapshot"));
            assert_eq!(retention_snapshot(&snapshot, 1, 2).unwrap().roots.len(), 2);
        }
    }

    #[test]
    fn object_location_rejects_damage_and_wrong_identity() {
        let reference = ColumnRef {
            column_id: 2,
            bytes: 49,
            checksum: 123,
        };
        let location = ObjectLocation {
            object_id: 7,
            block_id: 8,
            column_id: 2,
            offset: 64,
            len: 49,
            checksum: 123,
            directory_index: None,
        };
        let encoded = encode_object_location(&location).unwrap();
        assert_eq!(
            object_location(&encoded, 8, &reference).unwrap(),
            Some(location)
        );
        assert!(object_location(&encoded, 9, &reference).is_err());
        let mut damaged = encoded;
        *damaged.last_mut().unwrap() ^= 1;
        assert!(object_location(&damaged, 8, &reference).is_err());
        assert!(
            object_location(b"unknown", 8, &reference)
                .unwrap()
                .is_none()
        );
        assert!(object_location(b"MCOL", 8, &reference).unwrap().is_none());
        assert!(resolve_location(Some(&[1]), b"MCOL", 8, &reference).is_err());
        assert!(resolve_location(Some(&[2]), b"MCOL", 8, &reference).is_err());
    }

    #[test]
    fn block_meta_v2_binary_roundtrip_and_damage_rejection() {
        let block = BlockMeta {
            block_id: 42,
            schema_version: 3,
            rows: 8192,
            encoded_bytes: 1_234_567,
            block_indexed: true,
            primary_columns: vec![1, 2],
            min_row_id: Some(100),
            max_row_id: Some(8291),
            min_sort_key: Some(vec![0, 1, 2, 3]),
            max_sort_key: Some(vec![9, 8, 7, 6]),
            coverage_token: Some(77),
            statistics: Some(vec![11, 22]),
            filter: None,
            column_statistics: vec![ColumnStatistics {
                column_id: 1,
                schema_version: 3,
                payload: vec![0xAA; 64],
            }],
            columns: vec![
                ColumnRef {
                    column_id: 1,
                    bytes: 4096,
                    checksum: 0x1234_5678,
                },
                ColumnRef {
                    column_id: 2,
                    bytes: 2048,
                    checksum: 0x9ABC_DEF0,
                },
            ],
        };
        let encoded = encode_block(&block).unwrap();
        assert_eq!(
            u16::from_le_bytes([encoded[4], encoded[5]]),
            BLOCK_BINARY_VERSION
        );
        assert_eq!(encoded_block_bytes(&block).unwrap(), encoded.len());
        let decoded = decode_block(&encoded).unwrap();
        assert_eq!(decoded.block_id, block.block_id);
        assert_eq!(decoded.schema_version, block.schema_version);
        assert_eq!(decoded.rows, block.rows);
        assert_eq!(decoded.encoded_bytes, block.encoded_bytes);
        assert_eq!(decoded.block_indexed, block.block_indexed);
        assert_eq!(decoded.primary_columns, block.primary_columns);
        assert_eq!(decoded.min_row_id, block.min_row_id);
        assert_eq!(decoded.max_row_id, block.max_row_id);
        assert_eq!(decoded.min_sort_key, block.min_sort_key);
        assert_eq!(decoded.max_sort_key, block.max_sort_key);
        assert_eq!(decoded.coverage_token, block.coverage_token);
        assert_eq!(decoded.statistics, block.statistics);
        assert_eq!(decoded.filter, block.filter);
        assert_eq!(decoded.column_statistics.len(), 1);
        assert_eq!(decoded.column_statistics[0].payload, vec![0xAA; 64]);
        assert_eq!(decoded.columns.len(), 2);
        assert_eq!(decoded.columns[1].checksum, 0x9ABC_DEF0);

        // Bit-flip CRC rejection
        let mut damaged = encoded.clone();
        *damaged.last_mut().unwrap() ^= 1;
        assert!(decode_block(&damaged).is_err());

        // Truncated payload with recomputed CRC must fail
        let mut trunc = encoded[..encoded.len() - 4].to_vec();
        let crc = crc32fast::hash(&trunc[HEADER..]).to_le_bytes();
        trunc[6..10].copy_from_slice(&crc);
        assert!(decode_block(&trunc).is_err());

        // Trailing garbage with recomputed CRC must fail
        let mut trailing = encoded;
        trailing.push(0);
        let crc = crc32fast::hash(&trailing[HEADER..]).to_le_bytes();
        trailing[6..10].copy_from_slice(&crc);
        assert!(decode_block(&trailing).is_err());
    }
}
