//! Committed column-engine rows and bounded, guarded relocation into MCOL blocks.
//! SQL owns key locks, uniqueness, constraints, and allocation of durable IDs.
#![allow(dead_code)]

#[path = "bulk_load.rs"]
pub(crate) mod bulk_load;

use super::{column_catalog as catalog, column_format as format, column_mvcc as mvcc};
use crate::kv::{ReadTransaction, ReadableDatabase, ReadableTable, WriteTransaction};
use crate::types::{Cell, Kind, Row};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use std::{
    borrow::Cow,
    collections::{BTreeMap, BTreeSet},
    io,
};

type Result<T> = io::Result<T>;

#[derive(Clone, Copy, Debug)]
pub(crate) struct Coverage {
    pub(crate) offset: u32,
    pub(crate) row_id: u64,
    pub(crate) begin_seq: u64,
}

pub(crate) struct DeltaRow {
    pub(crate) row_id: u64,
    pub(crate) begin_seq: u64,
    pub(crate) row: Option<Row>,
}

#[derive(Default)]
pub(crate) struct ScanInputs {
    pub(crate) coverage: BTreeMap<u64, Vec<Coverage>>,
    pub(crate) deltas: Vec<DeltaRow>,
}

/// A failed durable identity reservation may need reconciliation after reopen.
#[derive(Debug)]
pub(crate) struct ReservationFailure(String);
impl std::fmt::Display for ReservationFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}
impl std::error::Error for ReservationFailure {}
fn invalid(message: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message.into())
}
fn encode<T: Serialize>(value: &T) -> Result<Vec<u8>> {
    let payload = serde_json::to_vec(value).map_err(|e| invalid(e.to_string()))?;
    let mut out = b"MLAY\x01\x00".to_vec();
    out.extend_from_slice(&crc32fast::hash(&payload).to_le_bytes());
    out.extend_from_slice(&payload);
    Ok(out)
}
fn decode<T: DeserializeOwned>(bytes: &[u8]) -> Result<T> {
    if bytes.len() < 10
        || &bytes[..6] != b"MLAY\x01\x00"
        || crc32fast::hash(&bytes[10..]) != u32::from_le_bytes(bytes[6..10].try_into().unwrap())
    {
        return Err(invalid("invalid layout record version or checksum"));
    }
    serde_json::from_slice(&bytes[10..]).map_err(|e| invalid(e.to_string()))
}
fn meta_key(tenant: u64, table: u64, kind: u8, suffix: &[u8]) -> Vec<u8> {
    let mut key = format::table_prefix(format::KeyKind::Table, tenant, table);
    key.push(kind);
    key.extend_from_slice(suffix);
    key
}
fn token_key(tenant: u64, table: u64) -> Vec<u8> {
    meta_key(tenant, table, format::TABLE_CHANGE_TOKEN, &[])
}
fn head_key(tenant: u64, table: u64, row: u64) -> Vec<u8> {
    meta_key(tenant, table, format::TABLE_ROW_HEAD, &row.to_be_bytes())
}
fn hot_index_key(tenant: u64, table: u64, row: u64) -> Vec<u8> {
    meta_key(tenant, table, format::TABLE_HOT_INDEX, &row.to_be_bytes())
}
fn hot_index_enabled(marker: Option<Vec<u8>>, current_token: u64) -> Result<bool> {
    match marker.as_deref() {
        None => Ok(false),
        Some(bytes) if bytes.len() == 8 => {
            Ok(u64::from_be_bytes(bytes.try_into().unwrap()) == current_token)
        }
        _ => Err(invalid("invalid hot index marker")),
    }
}
fn token(bytes: Option<Vec<u8>>) -> Result<u64> {
    bytes
        .map(|v| {
            v.as_slice()
                .try_into()
                .map(u64::from_be_bytes)
                .map_err(|_| invalid("invalid layout token"))
        })
        .transpose()
        .map(|v| v.unwrap_or(0))
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub(crate) struct HotRow {
    pub row_id: u64,
    pub begin_seq: u64,
    pub sort_key: Vec<u8>,
    pub row: Option<Row>,
}

fn encode_hot(row: &HotRow) -> Result<Vec<u8>> {
    fn bytes(out: &mut Vec<u8>, value: &[u8]) -> Result<()> {
        let len = u32::try_from(value.len()).map_err(|_| invalid("hot value too large"))?;
        out.extend_from_slice(&len.to_le_bytes());
        out.extend_from_slice(value);
        Ok(())
    }
    let mut payload = Vec::new();
    payload.extend_from_slice(&row.row_id.to_le_bytes());
    payload.extend_from_slice(&row.begin_seq.to_le_bytes());
    bytes(&mut payload, &row.sort_key)?;
    match &row.row {
        None => payload.push(0),
        Some(cells) => {
            payload.push(1);
            payload.extend_from_slice(
                &u32::try_from(cells.len())
                    .map_err(|_| invalid("too many cells"))?
                    .to_le_bytes(),
            );
            for cell in cells {
                match cell {
                    Cell::Null => payload.push(0),
                    Cell::Int(v) | Cell::Time(v) => {
                        payload.push(if matches!(cell, Cell::Int(_)) { 1 } else { 8 });
                        payload.extend_from_slice(&v.to_le_bytes());
                    }
                    Cell::UInt(v) => {
                        payload.push(2);
                        payload.extend_from_slice(&v.to_le_bytes());
                    }
                    Cell::Float(v) => {
                        payload.push(3);
                        payload.extend_from_slice(&v.to_le_bytes());
                    }
                    Cell::Decimal(v)
                    | Cell::Date(v)
                    | Cell::DateTime(v)
                    | Cell::Timestamp(v)
                    | Cell::Json(v)
                    | Cell::Text(v) => {
                        payload.push(match cell {
                            Cell::Decimal(_) => 4,
                            Cell::Date(_) => 5,
                            Cell::DateTime(_) => 6,
                            Cell::Timestamp(_) => 7,
                            Cell::Json(_) => 9,
                            _ => 10,
                        });
                        bytes(&mut payload, v.as_bytes())?;
                    }
                    Cell::Binary(v) => {
                        payload.push(11);
                        bytes(&mut payload, v)?;
                    }
                    Cell::Vector(v) => {
                        payload.push(12);
                        payload.extend_from_slice(
                            &u32::try_from(v.len())
                                .map_err(|_| invalid("vector too large"))?
                                .to_le_bytes(),
                        );
                        for n in v {
                            payload.extend_from_slice(&n.to_le_bytes());
                        }
                    }
                    Cell::Vector64(v) => {
                        payload.push(13);
                        payload.extend_from_slice(
                            &u32::try_from(v.len())
                                .map_err(|_| invalid("vector too large"))?
                                .to_le_bytes(),
                        );
                        for n in v {
                            payload.extend_from_slice(&n.to_le_bytes());
                        }
                    }
                }
            }
        }
    }
    let mut out = b"MLAY\x02\x00".to_vec();
    out.extend_from_slice(&crc32fast::hash(&payload).to_le_bytes());
    out.extend_from_slice(&payload);
    Ok(out)
}

fn decode_hot(data: &[u8]) -> Result<HotRow> {
    if data.starts_with(b"MLAY\x01\x00") {
        return decode(data);
    }
    if data.len() < 10
        || &data[..6] != b"MLAY\x02\x00"
        || crc32fast::hash(&data[10..]) != u32::from_le_bytes(data[6..10].try_into().unwrap())
    {
        return Err(invalid("invalid hot row version or checksum"));
    }
    struct Reader<'a>(&'a [u8]);
    impl<'a> Reader<'a> {
        fn take(&mut self, n: usize) -> Result<&'a [u8]> {
            if n > self.0.len() {
                return Err(invalid("truncated hot row"));
            }
            let (head, tail) = self.0.split_at(n);
            self.0 = tail;
            Ok(head)
        }
        fn u8(&mut self) -> Result<u8> {
            Ok(self.take(1)?[0])
        }
        fn u32(&mut self) -> Result<u32> {
            Ok(u32::from_le_bytes(self.take(4)?.try_into().unwrap()))
        }
        fn u64(&mut self) -> Result<u64> {
            Ok(u64::from_le_bytes(self.take(8)?.try_into().unwrap()))
        }
        fn bytes(&mut self) -> Result<&'a [u8]> {
            let n = self.u32()? as usize;
            self.take(n)
        }
    }
    let mut r = Reader(&data[10..]);
    let row_id = r.u64()?;
    let begin_seq = r.u64()?;
    let sort_key = r.bytes()?.to_vec();
    let row = match r.u8()? {
        0 => None,
        1 => {
            let count = r.u32()? as usize;
            if count > r.0.len() {
                return Err(invalid("invalid hot cell count"));
            }
            let mut cells = Vec::new();
            cells
                .try_reserve_exact(count)
                .map_err(|_| invalid("hot row allocation failed"))?;
            for _ in 0..count {
                let tag = r.u8()?;
                let cell = match tag {
                    0 => Cell::Null,
                    1 => Cell::Int(r.u64()? as i64),
                    2 => Cell::UInt(r.u64()?),
                    3 => Cell::Float(f64::from_bits(r.u64()?)),
                    8 => Cell::Time(r.u64()? as i64),
                    4..=7 | 9 | 10 => {
                        let s = std::str::from_utf8(r.bytes()?)
                            .map_err(|_| invalid("invalid hot string"))?
                            .to_owned();
                        match tag {
                            4 => Cell::Decimal(s),
                            5 => Cell::Date(s),
                            6 => Cell::DateTime(s),
                            7 => Cell::Timestamp(s),
                            9 => Cell::Json(s),
                            _ => Cell::Text(s),
                        }
                    }
                    11 => Cell::Binary(r.bytes()?.to_vec()),
                    12 | 13 => {
                        let count = r.u32()? as usize;
                        let width = if tag == 12 { 4 } else { 8 };
                        let size = count
                            .checked_mul(width)
                            .ok_or_else(|| invalid("hot vector overflow"))?;
                        let bytes = r.take(size)?;
                        if tag == 12 {
                            Cell::Vector(
                                bytes
                                    .chunks_exact(4)
                                    .map(|v| f32::from_le_bytes(v.try_into().unwrap()))
                                    .collect(),
                            )
                        } else {
                            Cell::Vector64(
                                bytes
                                    .chunks_exact(8)
                                    .map(|v| f64::from_le_bytes(v.try_into().unwrap()))
                                    .collect(),
                            )
                        }
                    }
                    _ => return Err(invalid("unknown hot cell type")),
                };
                cells.push(cell);
            }
            Some(cells)
        }
        _ => return Err(invalid("invalid hot row presence")),
    };
    if !r.0.is_empty() {
        return Err(invalid("trailing hot row data"));
    }
    Ok(HotRow {
        row_id,
        begin_seq,
        sort_key,
        row,
    })
}
pub(crate) use catalog::Position;

#[allow(clippy::too_many_arguments)]
fn stage_position_move(
    tx: &WriteTransaction,
    tenant: u64,
    table: u64,
    row_id: u64,
    begin_seq: u64,
    next_gen: u64,
    previous: Position,
    next: Position,
) -> Result<()> {
    if let catalog::PositionBeforeNeed::Required { legacy_named_root } =
        catalog::has_older_pin_for_version(tx, tenant, table, begin_seq, next_gen)?
    {
        let key = format::position_before_key(tenant, table, row_id, begin_seq, next_gen);
        catalog::put_position_before(tx, key, previous, legacy_named_root)?;
    }
    tx.column_put(
        format::row_position_key(tenant, table, row_id, begin_seq),
        encode(&next)?,
    )
}

pub(crate) fn position_at(
    view: &mvcc::ReadView<'_>,
    tenant: u64,
    table: u64,
    row_id: u64,
    begin_seq: u64,
    generation: u64,
) -> Result<Option<Position>> {
    if let Some(position) =
        position_before_at(view, tenant, table, row_id, begin_seq, generation, None)?
    {
        return Ok(Some(position));
    }
    view.snapshot()
        .column_get(format::row_position_key(tenant, table, row_id, begin_seq))?
        .map(|bytes| decode(&bytes))
        .transpose()
}

// Covers simultaneously live logical/physical lookup keys, including Vec
// growth while appending the exclusive-seek byte. Both key formats are fixed
// at 34 and 43 bytes; oversized keys are rejected before they are copied.
const POSITION_KEY_SCRATCH: usize = 512;

fn require_position_scratch(used: usize, budget: usize) -> Result<()> {
    if budget
        .checked_sub(used)
        .is_none_or(|n| n < POSITION_KEY_SCRATCH)
    {
        return Err(io::Error::other(crate::types::GenerationBudgetExceeded(
            "historical scan budget exceeded",
        )));
    }
    Ok(())
}

fn position_checkpoint(
    cancel: &std::sync::atomic::AtomicBool,
    stop: Option<&std::sync::atomic::AtomicBool>,
) -> Result<()> {
    if cancel.load(std::sync::atomic::Ordering::Acquire) {
        return Err(io::Error::new(
            io::ErrorKind::Interrupted,
            "query interrupted",
        ));
    }
    if stop.is_some_and(|stop| stop.load(std::sync::atomic::Ordering::Acquire)) {
        return Err(io::Error::other(crate::types::GenerationBudgetExceeded(
            "parallel scan stopped",
        )));
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn position_before_at(
    view: &mvcc::ReadView<'_>,
    tenant: u64,
    table: u64,
    row_id: u64,
    begin_seq: u64,
    generation: u64,
    mut bounded: Option<(
        &std::sync::atomic::AtomicBool,
        Option<&std::sync::atomic::AtomicBool>,
        &mut usize,
        usize,
    )>,
) -> Result<Option<Position>> {
    if let Some((cancel, stop, used, budget)) = bounded.as_ref() {
        position_checkpoint(cancel, *stop)?;
        require_position_scratch(**used, *budget)?;
    }
    let lookup = format::position_before_key(tenant, table, row_id, begin_seq, 0);
    let prefix = &lookup[..lookup.len() - 8];
    let mut start = prefix.to_vec();
    let mut selected = None;
    let mut selected_charge = 0usize;
    loop {
        if let Some((cancel, stop, _, _)) = bounded.as_ref() {
            position_checkpoint(cancel, *stop)?;
        }
        if let Some((_, _, used, budget)) = bounded.as_ref() {
            require_position_scratch((**used).saturating_add(selected_charge), *budget)?;
        }
        let Some(key) = view
            .snapshot()
            .column_next_key_bounded(prefix, &start, 43)?
        else {
            break;
        };
        let value = if let Some((_, _, used, budget)) = bounded.as_mut() {
            let value_budget = budget
                .checked_sub(**used)
                .and_then(|n| n.checked_sub(selected_charge))
                .and_then(|n| n.checked_sub(POSITION_KEY_SCRATCH))
                // Four lengths cover the encoded value and geometric old/new
                // buffers, including parser scratch for malformed JSON. This
                // is a per-record peak, not a cumulative retained charge.
                .map(|remaining| remaining / 4)
                .ok_or_else(|| {
                    io::Error::other(crate::types::GenerationBudgetExceeded(
                        "historical scan budget exceeded",
                    ))
                })?;
            view.snapshot()
                .column_get_bounded(&key, value_budget)
                .map_err(|e| {
                    if e.kind() == io::ErrorKind::InvalidData {
                        io::Error::other(crate::types::GenerationBudgetExceeded(
                            "historical scan budget exceeded",
                        ))
                    } else {
                        e
                    }
                })?
                .ok_or_else(|| invalid("missing position before"))?
        } else {
            view.snapshot()
                .column_get(&key)?
                .ok_or_else(|| invalid("missing position before"))?
        };
        let (_, _, _, _, replacement) = format::parse_position_before_key(&key)
            .ok_or_else(|| invalid("invalid position before key"))?;
        let position = catalog::decode_position_before(&key, &value)?;
        drop(value);
        if replacement > generation && selected.is_none() {
            selected_charge = match &position {
                Position::Hot { key } => key.capacity(),
                Position::Block { .. } => 0,
            };
            selected = Some(position);
        }
        start = key;
        start.push(0);
    }
    if let Some((_, _, used, budget)) = bounded {
        *used = used
            .checked_add(selected_charge)
            .filter(|n| *n <= budget)
            .ok_or_else(|| {
                io::Error::other(crate::types::GenerationBudgetExceeded(
                    "historical scan budget exceeded",
                ))
            })?;
    }
    Ok(selected)
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn for_each_hot_at(
    view: &mvcc::ReadView<'_>,
    tenant: u64,
    table: u64,
    read_seq: u64,
    generation: u64,
    max_bytes: usize,
    used: &mut usize,
    cancel: &std::sync::atomic::AtomicBool,
    stop: Option<&std::sync::atomic::AtomicBool>,
    mut emit: impl FnMut(HotRow, &mut usize) -> Result<bool>,
) -> Result<()> {
    if read_seq > view.read_seq {
        return Err(invalid("historical sequence exceeds watermark"));
    }
    position_checkpoint(cancel, stop)?;
    require_position_scratch(*used, max_bytes)?;
    let prefix = format::table_prefix(format::KeyKind::RowPosition, tenant, table);
    let mut start = prefix.clone();
    let mut selected = None;
    loop {
        position_checkpoint(cancel, stop)?;
        require_position_scratch(*used, max_bytes)?;
        let Some(key) = view
            .snapshot()
            .column_next_key_bounded(&prefix, &start, 34)?
        else {
            break;
        };
        start = key.clone();
        start.push(0);
        let value_budget = max_bytes
            .checked_sub(*used)
            .and_then(|n| n.checked_sub(POSITION_KEY_SCRATCH))
            .map(|remaining| remaining / 4)
            .ok_or_else(|| {
                io::Error::other(crate::types::GenerationBudgetExceeded(
                    "historical scan budget exceeded",
                ))
            })?;
        let value = view
            .snapshot()
            .column_get_bounded(&key, value_budget)
            .map_err(|e| {
                if e.kind() == io::ErrorKind::InvalidData {
                    io::Error::other(crate::types::GenerationBudgetExceeded(
                        "historical scan budget exceeded",
                    ))
                } else {
                    e
                }
            })?
            .ok_or_else(|| invalid("missing row position"))?;
        // Position records and their before-images are scratch for this row.
        // Keep them reserved while decoding and emitting, then retain only the
        // allocation charged by the consumer for rows it actually keeps.
        let value_charge = value.capacity();
        let mut scratch_used = *used + POSITION_KEY_SCRATCH + value_charge;
        {
            let suffix = &key[prefix.len()..];
            if suffix.len() != 16 {
                return Err(invalid("invalid row position key"));
            }
            let id = u64::from_be_bytes(suffix[..8].try_into().unwrap());
            let seq = !u64::from_be_bytes(suffix[8..].try_into().unwrap());
            if id == 0 || seq == 0 {
                return Err(invalid("invalid row position identity"));
            }
            if seq > read_seq || selected == Some(id) {
                continue;
            }
            selected = Some(id);
            let before = position_before_at(
                view,
                tenant,
                table,
                id,
                seq,
                generation,
                Some((cancel, stop, &mut scratch_used, max_bytes)),
            )?;
            let position = match before {
                Some(position) => position,
                None => {
                    let position: Position = decode(&value)?;
                    if let Position::Hot { key } = &position {
                        scratch_used += key.capacity();
                    }
                    position
                }
            };
            drop(value);
            scratch_used -= value_charge;
            if let Position::Hot { key } = position {
                let key_charge = key.capacity();
                let remaining = max_bytes.checked_sub(scratch_used).ok_or_else(|| {
                    io::Error::other(crate::types::GenerationBudgetExceeded(
                        "historical scan budget exceeded",
                    ))
                })?;
                let (row, _) =
                    read_hot_key_with_expansion(view, tenant, table, id, seq, key, remaining, 64)?;
                scratch_used -= key_charge;
                if row.row.is_some() {
                    scratch_used = scratch_used
                        .checked_add(row.sort_key.capacity())
                        .filter(|used| *used <= max_bytes)
                        .ok_or_else(|| {
                            io::Error::other(crate::types::GenerationBudgetExceeded(
                                "historical scan budget exceeded",
                            ))
                        })?;
                    let before_emit = scratch_used;
                    let keep_going = emit(row, &mut scratch_used)?;
                    *used += scratch_used - before_emit;
                    if !keep_going {
                        return Ok(());
                    }
                }
            }
        }
    }
    Ok(())
}
#[derive(Clone, Debug, Serialize, Deserialize)]
struct BlockPosition {
    block: u64,
    offset: u32,
    begin_seq: u64,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
struct Head {
    begin_seq: u64,
    sort_key: Vec<u8>,
    deleted: bool,
    blocks: Vec<BlockPosition>,
}

pub(crate) use crate::rocks::ColumnRowMutation as RowMutation;

/// Register the per-row locations required by non-indexed restored blocks.
/// Only a new private table may receive these rows before publication.
#[allow(clippy::too_many_arguments)]
pub(crate) fn stage_restored_cold_rows(
    tx: &WriteTransaction,
    tenant: u64,
    table: u64,
    index: u64,
    block: u64,
    first_row: u64,
    rows: u32,
    seq: u64,
    cancel: &std::sync::atomic::AtomicBool,
) -> crate::types::Result<()> {
    if !tx.is_new_column_table(tenant, table)
        || index != u64::MAX
        || block == 0
        || first_row == 0
        || rows == 0
        || seq == 0
    {
        return Err(crate::types::storage("invalid restored cold row identity"));
    }
    let tk = token_key(tenant, table);
    let old_token = token(tx.column_lock(&tk).map_err(crate::types::storage)?)
        .map_err(crate::types::storage)?;
    let next_token = old_token
        .checked_add(u64::from(rows))
        .ok_or_else(|| crate::types::storage("layout token exhausted"))?;
    for offset in 0..rows {
        crate::types::check_cancel(cancel)?;
        let row = first_row
            .checked_add(u64::from(offset))
            .ok_or_else(|| crate::types::storage("row identity exhausted"))?;
        let sort_key = format::sort_key_field(&Kind::Uint64, &Cell::UInt(row))?;
        let head = head_key(tenant, table, row);
        let position = format::row_position_key(tenant, table, row, seq);
        let primary = format::index_key(tenant, table, index, &sort_key, row, seq);
        if tx
            .column_get(&head)
            .map_err(crate::types::storage)?
            .is_some()
            || tx
                .column_get(&position)
                .map_err(crate::types::storage)?
                .is_some()
            || tx
                .column_get(&primary)
                .map_err(crate::types::storage)?
                .is_some()
        {
            return Err(crate::types::storage("restored cold row identity reused"));
        }
        tx.column_put(
            head,
            encode(&Head {
                begin_seq: seq,
                sort_key,
                deleted: false,
                blocks: vec![BlockPosition {
                    block,
                    offset,
                    begin_seq: seq,
                }],
            })
            .map_err(crate::types::storage)?,
        )
        .map_err(crate::types::storage)?;
        tx.column_put(
            position,
            encode(&Position::Block { block, offset }).map_err(crate::types::storage)?,
        )
        .map_err(crate::types::storage)?;
        tx.column_put(primary, [1]).map_err(crate::types::storage)?;
    }
    let marker = meta_key(tenant, table, format::TABLE_HOT_INDEX_MARKER, &[]);
    if hot_index_enabled(
        tx.column_get(&marker).map_err(crate::types::storage)?,
        old_token,
    )
    .map_err(crate::types::storage)?
    {
        tx.column_put(marker, next_token.to_be_bytes())
            .map_err(crate::types::storage)?;
    }
    tx.column_put(tk, next_token.to_be_bytes())
        .map_err(crate::types::storage)
}

/// Call only inside `Publisher::publish_in` while holding the SQL row/key and
/// constraint locks. expected=None means a never-used RowId, not a deleted row.
/// `sort_key` is the canonical, self-delimiting primary key (empty without PK).
/// The caller must validate schema, primary-key uniqueness and all constraints.
pub(crate) fn commit_row(
    tx: &WriteTransaction,
    tenant: u64,
    table: u64,
    index: Option<u64>,
    seq: u64,
    mutation: RowMutation,
) -> Result<()> {
    let RowMutation {
        row_id,
        expected,
        sort_key,
        row,
    } = mutation;
    if seq == 0
        || index == Some(0)
        || (index.is_some() && sort_key.is_empty())
        || (index.is_none() && !sort_key.is_empty())
    {
        return Err(invalid("invalid row identity, sequence or primary key"));
    }
    let tk = token_key(tenant, table);
    let old_token = token(tx.column_lock(&tk)?)?;
    let hk = head_key(tenant, table, row_id);
    let mut old: Option<Head> = tx.column_lock(&hk)?.map(|v| decode(&v)).transpose()?;
    if old.is_none()
        && let Some(expected_seq) = expected
    {
        if expected_seq == 0 || expected_seq >= seq {
            return Err(invalid("row version conflict"));
        }
        if tx
            .column_get(format::row_position_key(
                tenant,
                table,
                row_id,
                expected_seq,
            ))?
            .is_some()
        {
            return Err(invalid("missing row head for positioned row"));
        }
        old = synthesize_block_indexed_head(tx, tenant, table, index, row_id, expected_seq)?;
    }
    commit_row_with_head(
        tx,
        (tenant, table, index),
        seq,
        RowMutation {
            row_id,
            expected,
            sort_key,
            row,
        },
        old_token,
        old,
        || {
            Ok(tx
                .open_table(crate::storage::FORMAT)?
                .get("version")?
                .map(|v| v.value()))
        },
    )
}

// Shared by the synchronous publisher and the verified closed-gate pair.
fn commit_row_with_head<C: mvcc::PublicationColumns>(
    tx: &C,
    identity: (u64, u64, Option<u64>),
    seq: u64,
    mutation: RowMutation,
    old_token: u64,
    old: Option<Head>,
    format_version: impl FnOnce() -> Result<Option<u64>>,
) -> Result<()> {
    let (tenant, table, index) = identity;
    let RowMutation {
        row_id,
        expected,
        sort_key,
        row,
    } = mutation;
    let tk = token_key(tenant, table);
    let hk = head_key(tenant, table, row_id);
    if old.as_ref().map(|h| h.begin_seq) != expected
        || old.as_ref().is_some_and(|h| h.begin_seq >= seq)
    {
        return Err(invalid("row version conflict"));
    }
    if old.as_ref().is_some_and(|h| h.deleted) {
        return Err(invalid("deleted RowId cannot be reused"));
    }
    if row.is_none() && old.is_none() {
        return Err(invalid("cannot delete absent row"));
    }
    let sort_key = if row.is_none() {
        old.as_ref().unwrap().sort_key.clone()
    } else {
        sort_key
    };
    let hot = HotRow {
        row_id,
        begin_seq: seq,
        sort_key: sort_key.clone(),
        row,
    };
    let rk = format::row_key(tenant, table, &sort_key, row_id, seq);
    let pk = format::row_position_key(tenant, table, row_id, seq);
    if tx.get(&rk)?.is_some() || tx.get(&pk)?.is_some() {
        return Err(invalid("row version already exists"));
    }
    if let Some(id) = index {
        if let Some(ref previous) = old
            && (previous.sort_key != sort_key || hot.row.is_none())
        {
            tx.put(
                &format::index_key(tenant, table, id, &previous.sort_key, row_id, seq),
                &[0],
            )?;
        }
        if hot.row.is_some() {
            tx.put(
                &format::index_key(tenant, table, id, &sort_key, row_id, seq),
                &[1],
            )?;
        }
    }
    let blocks = old.map_or_else(Vec::new, |h| h.blocks);
    for block in &blocks {
        if block.begin_seq >= seq {
            return Err(invalid("invalid block version"));
        }
        tx.put(
            &format::overlay_key(tenant, table, block.block, block.offset, seq),
            &row_id.to_be_bytes(),
        )?;
    }
    let version = format_version()?;
    let encoded = match version {
        Some(
            catalog::HOT_V2_FORMAT_VERSION
            | catalog::BLOCK_INDEX_FORMAT_VERSION
            | catalog::COMPRESSED_MCOL_FORMAT_VERSION
            | catalog::NAMED_SNAPSHOT_FORMAT_VERSION,
        ) => encode_hot(&hot)?,
        Some(version) if version <= catalog::AUTHORITATIVE_FORMAT_VERSION => encode(&hot)?,
        None => encode(&hot)?,
        _ => return Err(invalid("unsupported hot row database format")),
    };
    tx.put(&rk, &encoded)?;
    tx.put(&pk, &encode(&Position::Hot { key: rk })?)?;
    let next_token = old_token
        .checked_add(1)
        .ok_or_else(|| invalid("layout token exhausted"))?;
    let marker_key = meta_key(tenant, table, format::TABLE_HOT_INDEX_MARKER, &[]);
    if hot_index_enabled(tx.get(&marker_key)?, old_token)? {
        tx.put(&hot_index_key(tenant, table, row_id), &seq.to_be_bytes())?;
        tx.put(&marker_key, &next_token.to_be_bytes())?;
    }
    tx.put(
        &hk,
        &encode(&Head {
            begin_seq: seq,
            sort_key,
            deleted: hot.row.is_none(),
            blocks,
        })?,
    )?;
    tx.put(&tk, &next_token.to_be_bytes())
}

// Keep the staged transactions with their owners until all preflight work has
// completed. A Session rendezvous must not consume either transaction merely
// to discover that the pair cannot use this publication path.
struct HotPairPlan {
    table: u64,
    index: u64,
    version: Option<u64>,
    rows: [RowMutation; 2],
}

#[derive(Debug)]
pub(crate) enum HotPairPreflightError {
    Ineligible(&'static str),
    Storage(io::Error),
}

impl From<io::Error> for HotPairPreflightError {
    fn from(error: io::Error) -> Self {
        Self::Storage(error)
    }
}

fn preflight_hot_pair(
    db: &crate::rocks::Database,
    seal: &crate::rocks::pair_admission::SealedPair,
    first: &WriteTransaction,
    second: &WriteTransaction,
    tenant: u64,
    name: &str,
    ids: [u64; 2],
) -> std::result::Result<HotPairPlan, HotPairPreflightError> {
    use HotPairPreflightError::{Ineligible, Storage};
    let reject = Storage;
    seal.check_unlocked_native_members(db, first, second)
        .map_err(reject)?;
    if ids[0] == 0 || ids[1] == 0 || ids[0] == ids[1] {
        return Err(reject(invalid("invalid pair transaction identities")));
    }
    // The seal excludes other writer leases from before this snapshot through
    // publication. Auxiliary identity reservations do not change these keys.
    let snapshot = db.begin_read().map_err(reject)?;
    let view = mvcc::ReadView::borrow_snapshot(&snapshot).map_err(reject)?;
    if view
        .committed_transaction(ids[0])
        .map_err(reject)?
        .is_some()
        || view
            .committed_transaction(ids[1])
            .map_err(reject)?
            .is_some()
        || view.read_seq.checked_add(2).is_none()
    {
        return Err(reject(invalid(
            "pair transaction identity or watermark conflict",
        )));
    }
    let physical = crate::keys::tenant_key(tenant, name);
    let schema: crate::types::Schema = {
        let table = snapshot
            .open_table(crate::storage::CATALOG)
            .map_err(reject)?;
        let value = table
            .get(physical.as_str())
            .map_err(reject)?
            .ok_or_else(|| reject(invalid("missing authoritative table schema")))?;
        serde_json::from_slice(value.value()).map_err(|error| reject(invalid(error.to_string())))?
    };
    let table = schema
        .id
        .ok_or_else(|| reject(invalid("missing table identity")))?;
    let index = schema
        .primary_id
        .ok_or_else(|| reject(invalid("missing primary index")))?;
    if table == 0
        || index == 0
        || schema.primary.is_empty()
        || schema.view
        || !schema.indexes.is_empty()
        || !schema.foreign_keys.is_empty()
        || schema.sequence.is_some()
        || schema.fields.iter().any(|f| f.auto_increment)
        || snapshot
            .column_get(catalog::layout_key(tenant, table))
            .map_err(reject)?
            .as_deref()
            != Some(&[1])
        || !snapshot.history_policies().map_err(reject)?.is_empty()
        || first.history_registered(&physical).map_err(reject)?
        || second.history_registered(&physical).map_err(reject)?
    {
        return Err(Ineligible(
            "table is not eligible for paired hot publication",
        ));
    }
    let catalog = catalog::catalog_snapshot(&snapshot, tenant, table).map_err(reject)?;
    if catalog.schema.columns.len() != schema.fields.len()
        || serde_json::to_vec(
            &catalog
                .schema
                .columns
                .iter()
                .map(|c| &c.field)
                .collect::<Vec<_>>(),
        )
        .map_err(|e| reject(invalid(e.to_string())))?
            != serde_json::to_vec(&schema.fields).map_err(|e| reject(invalid(e.to_string())))?
        || !catalog.schema.indexes.is_empty()
    {
        return Err(reject(invalid("column and SQL schema differ")));
    }
    let version = snapshot
        .open_table(crate::storage::FORMAT)
        .map_err(reject)?
        .get("version")
        .map_err(reject)?
        .map(|v| v.value());
    if version.is_some_and(|v| v > catalog::NAMED_SNAPSHOT_FORMAT_VERSION) {
        return Err(reject(invalid("unsupported database format")));
    }
    let one = |tx: &WriteTransaction| -> std::result::Result<RowMutation, HotPairPreflightError> {
        if !tx.has_single_unspilled_column_mutation() {
            return Err(Ineligible("pair requires one unspilled staged mutation"));
        }
        let mut found = None;
        let mut wrong_relation = false;
        tx.for_each_column_row(|t, relation, i, row| {
            if found.is_some() || t != tenant || relation != table || i != index {
                wrong_relation = true;
            }
            found = Some(row);
            Ok(())
        })?;
        if wrong_relation {
            return Err(Ineligible("pair requires one row in the same table"));
        }
        let row = found.ok_or(Ineligible("missing staged row"))?;
        let values = row
            .row
            .as_ref()
            .ok_or(Ineligible("pair excludes deletes"))?;
        if values.len() != schema.fields.len() || row.expected.is_none() {
            return Err(Ineligible("pair requires an existing complete row"));
        }
        let mut kinds = Vec::with_capacity(schema.primary.len());
        let mut keys = Vec::with_capacity(schema.primary.len());
        let mut primary_columns = BTreeSet::new();
        for &column in &schema.primary {
            if !primary_columns.insert(column) || matches!(values.get(column), Some(Cell::Null)) {
                return Err(Storage(invalid("invalid primary key cells")));
            }
            kinds.push(
                schema
                    .fields
                    .get(column)
                    .ok_or_else(|| Storage(invalid("invalid primary column")))?
                    .kind
                    .clone(),
            );
            keys.push(
                values
                    .get(column)
                    .ok_or_else(|| Storage(invalid("missing primary cell")))?
                    .clone(),
            );
        }
        let key = format::sort_key(&kinds, &keys).map_err(|e| Storage(invalid(e.message)))?;
        if key != row.sort_key
            || !hot_update_eligible(
                &view,
                tenant,
                table,
                index,
                row.row_id,
                row.expected.unwrap(),
                &row.sort_key,
            )?
        {
            return Err(Ineligible("pair requires an unchanged hot primary key"));
        }
        Ok(row)
    };
    let a = one(first)?;
    let b = one(second)?;
    if a.row_id == b.row_id || a.sort_key == b.sort_key {
        return Err(Ineligible("pair keys overlap"));
    }
    let current_token = token(
        snapshot
            .column_get(token_key(tenant, table))
            .map_err(reject)?,
    )
    .map_err(reject)?;
    current_token
        .checked_add(2)
        .ok_or_else(|| reject(invalid("layout token exhausted")))?;
    hot_index_enabled(
        snapshot
            .column_get(meta_key(tenant, table, format::TABLE_HOT_INDEX_MARKER, &[]))
            .map_err(reject)?,
        current_token,
    )
    .map_err(reject)?;
    for (offset, row) in [(1, &a), (2, &b)] {
        let seq = view.read_seq + offset;
        let key = format::row_key(tenant, table, &row.sort_key, row.row_id, seq);
        if snapshot.column_get(&key).map_err(reject)?.is_some()
            || snapshot
                .column_get(format::row_position_key(tenant, table, row.row_id, seq))
                .map_err(reject)?
                .is_some()
        {
            return Err(reject(invalid("paired row version already exists")));
        }
        let hot = HotRow {
            row_id: row.row_id,
            begin_seq: seq,
            sort_key: row.sort_key.clone(),
            row: row.row.clone(),
        };
        match version {
            Some(
                catalog::HOT_V2_FORMAT_VERSION
                | catalog::BLOCK_INDEX_FORMAT_VERSION
                | catalog::COMPRESSED_MCOL_FORMAT_VERSION
                | catalog::NAMED_SNAPSHOT_FORMAT_VERSION,
            ) => {
                encode_hot(&hot).map_err(reject)?;
            }
            _ => {
                encode(&hot).map_err(reject)?;
            }
        }
        encode(&Position::Hot { key }).map_err(reject)?;
        encode(&Head {
            begin_seq: seq,
            sort_key: row.sort_key.clone(),
            deleted: false,
            blocks: Vec::new(),
        })
        .map_err(reject)?;
    }
    Ok(HotPairPlan {
        table,
        index,
        version,
        rows: [a, b],
    })
}

/// A preflight failure returns both staged transactions. Only `Ineligible`
/// may be considered for synchronous fallback; storage errors must propagate.
/// Once the native owner takes the transactions, even a rejected commit cannot
/// be replayed here.
pub(crate) enum HotPairAttemptError {
    Preflight {
        error: HotPairPreflightError,
        transactions: Box<(WriteTransaction, WriteTransaction)>,
    },
    Commit(crate::rocks::pair_admission::PairCommitError),
}

/// Publish two already-staged hot updates from one sealed writer pair. The
/// caller retains the SQL key and constraint locks through this call.
pub(crate) fn publish_hot_pair(
    db: &crate::rocks::Database,
    seal: &crate::rocks::pair_admission::SealedPair,
    first: WriteTransaction,
    second: WriteTransaction,
    tenant: u64,
    name: &str,
    ids: [u64; 2],
) -> std::result::Result<(u64, u64), crate::rocks::pair_admission::PairCommitError> {
    use crate::rocks::pair_admission::PairCommitError;
    try_publish_hot_pair(db, seal, first, second, tenant, name, ids).map_err(|error| match error {
        HotPairAttemptError::Preflight {
            error,
            transactions,
        } => {
            drop(transactions);
            PairCommitError::Rejected(match error {
                HotPairPreflightError::Ineligible(reason) => invalid(reason),
                HotPairPreflightError::Storage(error) => error,
            })
        }
        HotPairAttemptError::Commit(error) => error,
    })
}

/// Returns staged transactions only when no native owner has taken either one.
pub(crate) fn try_publish_hot_pair(
    db: &crate::rocks::Database,
    seal: &crate::rocks::pair_admission::SealedPair,
    first: WriteTransaction,
    second: WriteTransaction,
    tenant: u64,
    name: &str,
    ids: [u64; 2],
) -> std::result::Result<(u64, u64), HotPairAttemptError> {
    let HotPairPlan {
        table,
        index,
        version,
        rows: [a, b],
    } = match preflight_hot_pair(db, seal, &first, &second, tenant, name, ids) {
        Ok(plan) => plan,
        Err(error) => {
            return Err(HotPairAttemptError::Preflight {
                error,
                transactions: Box::new((first, second)),
            });
        }
    };
    let prepare =
        |columns: &crate::rocks::pair_admission::PairColumns<'_>, id, row: RowMutation| {
            mvcc::Publisher::prepare_columns(columns, id, None, None, None, |columns, seq| {
                let token = token(columns.lock(&token_key(tenant, table))?)?;
                let head: Option<Head> = columns
                    .lock(&head_key(tenant, table, row.row_id))?
                    .map(|bytes| decode(&bytes))
                    .transpose()?;
                if head
                    .as_ref()
                    .is_none_or(|h| h.deleted || !h.blocks.is_empty() || h.sort_key != row.sort_key)
                {
                    return Err(invalid("paired hot row changed"));
                }
                commit_row_with_head(
                    columns,
                    (tenant, table, Some(index)),
                    seq,
                    row,
                    token,
                    head,
                    || Ok(version),
                )
            })
            .and_then(|(seq, fresh)| {
                if fresh {
                    Ok(seq)
                } else {
                    Err(invalid("pair transaction already published"))
                }
            })
        };
    seal.commit_pair(
        db,
        first,
        second,
        |columns| prepare(&columns, ids[0], a),
        |columns| prepare(&columns, ids[1], b),
    )
    .map_err(HotPairAttemptError::Commit)
}

fn page_all(
    view: &mvcc::ReadView<'_>,
    prefix: &[u8],
    max_items: usize,
    max_bytes: usize,
) -> Result<Vec<(Vec<u8>, Vec<u8>)>> {
    if max_items == 0 || max_bytes == 0 {
        return Err(invalid("invalid layout read budget"));
    }
    let mut start = prefix.to_vec();
    let mut out = Vec::new();
    let mut bytes = 0usize;
    loop {
        let count = max_items
            .saturating_sub(out.len())
            .saturating_add(1)
            .min(256);
        let items = view.snapshot().column_page(prefix, &start, count)?;
        let mut n = 0;
        for item in items {
            let (k, v) = item?;
            n += 1;
            bytes = bytes
                .checked_add(k.len())
                .and_then(|b| b.checked_add(v.len()))
                .ok_or_else(|| {
                    io::Error::other(crate::types::GenerationBudgetExceeded(
                        "layout read budget overflow",
                    ))
                })?;
            if out.len() == max_items || bytes > max_bytes {
                return Err(io::Error::other(crate::types::GenerationBudgetExceeded(
                    "layout read budget exceeded",
                )));
            }
            start = k.to_vec();
            start.push(0);
            out.push((k.to_vec(), v.to_vec()));
        }
        if n < count {
            break;
        }
    }
    Ok(out)
}

pub(crate) fn catalog_if_present(
    snapshot: &ReadTransaction,
    tenant: u64,
    table: u64,
) -> Result<Option<catalog::CatalogSnapshot<'_>>> {
    match snapshot
        .column_get(catalog::layout_key(tenant, table))?
        .as_deref()
    {
        Some([1]) => Ok(Some(catalog::catalog_snapshot(snapshot, tenant, table)?)),
        Some(_) => Err(invalid("unknown or damaged table layout marker")),
        None => {
            if catalog::has_catalog(snapshot, tenant, table)? {
                Ok(Some(catalog::catalog_snapshot(snapshot, tenant, table)?))
            } else {
                Ok(None)
            }
        }
    }
}

fn block_schema_for<'a>(
    snapshot: &ReadTransaction,
    tenant: u64,
    table: u64,
    catalog: &'a catalog::CatalogSnapshot<'_>,
    block: &catalog::BlockMeta,
) -> Result<Cow<'a, catalog::SchemaVersion>> {
    if block.schema_version == catalog.schema.version {
        Ok(Cow::Borrowed(&catalog.schema))
    } else {
        Ok(Cow::Owned(catalog::block_schema(
            snapshot,
            tenant,
            table,
            block.schema_version,
        )?))
    }
}

pub(crate) fn block_column_stats(
    block: &catalog::BlockMeta,
    column_id: u32,
) -> Result<Option<format::ColumnStats>> {
    let mut entries = block
        .column_statistics
        .iter()
        .filter(|s| s.column_id == column_id);
    let Some(entry) = entries.next() else {
        return Ok(None);
    };
    if entries.next().is_some() || entry.schema_version != block.schema_version {
        return Err(invalid("invalid block column statistics"));
    }
    format::decode_stats(&entry.payload, block.rows)
        .map(Some)
        .map_err(|e| invalid(e.message))
}

pub(crate) fn read_and_decode_column(
    snapshot: &ReadTransaction,
    tenant: u64,
    table: u64,
    block: &catalog::BlockMeta,
    column_id: u32,
    kind: &Kind,
    remaining_budget: usize,
) -> Result<(Vec<Cell>, usize)> {
    let reference = block
        .columns
        .iter()
        .find(|c| c.column_id == column_id)
        .ok_or_else(|| invalid("missing block column"))?;
    if reference.bytes > remaining_budget as u64 {
        return Err(io::Error::other(crate::types::GenerationBudgetExceeded(
            "block column read budget exceeded",
        )));
    }
    let encoded = catalog::read_column(
        snapshot,
        tenant,
        table,
        block.block_id,
        reference,
        remaining_budget,
    )?;
    if encoded.len() < 32 {
        return Err(invalid("invalid block column header"));
    }
    let uncompressed = u32::from_le_bytes(encoded[24..28].try_into().unwrap()) as usize;
    let cost = (block.rows as usize)
        .checked_mul(std::mem::size_of::<Cell>())
        .and_then(|n| uncompressed.checked_mul(2).and_then(|v| n.checked_add(v)))
        .and_then(|n| n.checked_add(encoded.len()))
        .ok_or_else(|| {
            io::Error::other(crate::types::GenerationBudgetExceeded(
                "block column budget overflow",
            ))
        })?;
    if cost > remaining_budget {
        return Err(io::Error::other(crate::types::GenerationBudgetExceeded(
            "block column read budget exceeded",
        )));
    }
    let values = format::decode_column_bounded(
        kind,
        block.schema_version,
        &encoded,
        remaining_budget - encoded.len(),
    )
    .map_err(|e| {
        if e.code == 1037 {
            io::Error::other(crate::types::GenerationBudgetExceeded(
                "block column decode budget exceeded",
            ))
        } else {
            invalid(e.message)
        }
    })?;
    if values.len() != block.rows as usize {
        return Err(invalid("block column row count mismatch"));
    }
    Ok((values, cost))
}

#[allow(clippy::too_many_arguments)]
fn read_column_cell(
    snapshot: &ReadTransaction,
    tenant: u64,
    table: u64,
    block: &catalog::BlockMeta,
    column_id: u32,
    kind: &Kind,
    offset: u32,
    remaining_budget: usize,
) -> Result<(Cell, usize)> {
    let reference = block
        .columns
        .iter()
        .find(|c| c.column_id == column_id)
        .ok_or_else(|| invalid("missing block column"))?;
    if reference.bytes > remaining_budget as u64 {
        return Err(io::Error::other(crate::types::GenerationBudgetExceeded(
            "row read budget exceeded",
        )));
    }
    let bytes = catalog::read_column(
        snapshot,
        tenant,
        table,
        block.block_id,
        reference,
        remaining_budget,
    )?;
    let value = format::decode_column_cell_at(
        kind,
        block.schema_version,
        &bytes,
        block.rows,
        offset,
        remaining_budget.saturating_sub(bytes.len()),
    )
    .map_err(|e| {
        if e.code == 1037 {
            io::Error::other(crate::types::GenerationBudgetExceeded(
                "row decode budget exceeded",
            ))
        } else {
            invalid(e.message)
        }
    })?;
    Ok((value, bytes.len()))
}

fn latest_visible_position(
    view: &mvcc::ReadView<'_>,
    tenant: u64,
    table: u64,
    row_id: u64,
    max_bytes: usize,
) -> Result<Option<(u64, Position)>> {
    let start = format::row_position_key(tenant, table, row_id, view.read_seq);
    let prefix = &start[..start.len() - 8];
    let mut page = view.snapshot().column_page(prefix, &start, 1)?;
    let Some(item) = page.next() else {
        return Ok(None);
    };
    let (key, value) = item?;
    if key.len() != start.len()
        || key
            .len()
            .checked_add(value.len())
            .is_none_or(|n| n > max_bytes)
    {
        return Err(invalid("invalid or oversized row position"));
    }
    let seq = !u64::from_be_bytes(key[prefix.len()..].try_into().unwrap());
    if seq == 0 || seq > view.read_seq {
        return Err(invalid("invalid row position sequence"));
    }
    Ok(Some((seq, decode(&value)?)))
}

fn latest_visible_overlay(
    view: &mvcc::ReadView<'_>,
    tenant: u64,
    table: u64,
    block_id: u64,
    offset: u32,
) -> Result<Option<(u64, u64)>> {
    let start = format::overlay_key(tenant, table, block_id, offset, view.read_seq);
    let prefix = &start[..start.len() - 8];
    let mut page = view.snapshot().column_page(prefix, &start, 1)?;
    let Some(item) = page.next() else {
        return Ok(None);
    };
    let (key, value) = item?;
    if key.len() != start.len() || value.len() != 8 {
        return Err(invalid("invalid coverage record"));
    }
    let seq = !u64::from_be_bytes(key[prefix.len()..].try_into().unwrap());
    if seq == 0 || seq > view.read_seq {
        return Err(invalid("invalid coverage sequence"));
    }
    let row_id = u64::from_be_bytes(value.as_ref().try_into().unwrap());
    Ok(Some((seq, row_id)))
}

fn primary_kinds_for_block(
    block: &catalog::BlockMeta,
    schema: &catalog::SchemaVersion,
) -> Result<Vec<Kind>> {
    let mut kinds = Vec::with_capacity(block.primary_columns.len());
    for &col_id in &block.primary_columns {
        let col = schema
            .columns
            .iter()
            .find(|c| c.id == col_id)
            .ok_or_else(|| invalid("missing block primary key column"))?;
        kinds.push(col.field.kind.clone());
    }
    Ok(kinds)
}

fn binary_search_block_indexed(
    view: &mvcc::ReadView<'_>,
    tenant: u64,
    table: u64,
    catalog: &catalog::CatalogSnapshot<'_>,
    block: &catalog::BlockMeta,
    target_key: &[u8],
    block_budget: usize,
) -> Result<Option<(u32, u64, u64)>> {
    let (Some(min_key), Some(max_key)) =
        (block.min_sort_key.as_deref(), block.max_sort_key.as_deref())
    else {
        return Err(invalid("block-indexed block missing sort bounds"));
    };
    if target_key < min_key || target_key > max_key {
        return Ok(None);
    }
    if block.primary_columns.len() == 1
        && let Some(stats) = block_column_stats(block, block.primary_columns[0])?
        && (!stats.may_intersect(Some((target_key, true)), Some((target_key, true)))
            || !stats.may_contain(target_key))
    {
        return Ok(None);
    }
    let schema = block_schema_for(view.snapshot(), tenant, table, catalog, block)?;
    let pk_kinds = primary_kinds_for_block(block, &schema)?;
    let mut used = 0usize;
    let mut pk_cols = Vec::with_capacity(pk_kinds.len());
    for (&col_id, kind) in block.primary_columns.iter().zip(&pk_kinds) {
        let remaining = block_budget.checked_sub(used).ok_or_else(|| {
            io::Error::other(crate::types::GenerationBudgetExceeded(
                "block lookup budget exceeded",
            ))
        })?;
        let (values, cost) = read_and_decode_column(
            view.snapshot(),
            tenant,
            table,
            block,
            col_id,
            kind,
            remaining,
        )?;
        used = used.checked_add(cost).ok_or_else(|| {
            io::Error::other(crate::types::GenerationBudgetExceeded(
                "block lookup budget overflow",
            ))
        })?;
        pk_cols.push(values);
    }
    let key_at = |offset: usize| -> Result<Vec<u8>> {
        let mut vals = Vec::with_capacity(pk_cols.len());
        for col in &pk_cols {
            let cell = &col[offset];
            if matches!(cell, Cell::Null) {
                return Err(invalid("NULL primary key in block"));
            }
            vals.push(cell.clone());
        }
        format::sort_key(&pk_kinds, &vals).map_err(|e| invalid(e.message))
    };
    let rows = block.rows as usize;
    let first_key = key_at(0)?;
    let last_key = if rows == 1 {
        first_key.clone()
    } else {
        key_at(rows - 1)?
    };
    if first_key.as_slice() != min_key || last_key.as_slice() != max_key {
        return Err(invalid("block primary key bounds mismatch"));
    }
    if rows > 1 && first_key >= last_key {
        return Err(invalid("block primary key order corrupted"));
    }
    let found_offset = if target_key == first_key.as_slice() {
        Some(0usize)
    } else if target_key == last_key.as_slice() {
        Some(rows - 1)
    } else {
        let mut lo = 0usize;
        let mut hi = rows - 1;
        let mut lo_key = first_key;
        let mut hi_key = last_key;
        let mut found = None;
        while lo + 1 < hi {
            let mid = lo + (hi - lo) / 2;
            let mid_key = key_at(mid)?;
            if mid_key <= lo_key || mid_key >= hi_key {
                return Err(invalid("block primary key order corrupted"));
            }
            match mid_key.as_slice().cmp(target_key) {
                std::cmp::Ordering::Equal => {
                    found = Some(mid);
                    break;
                }
                std::cmp::Ordering::Less => {
                    lo = mid;
                    lo_key = mid_key;
                }
                std::cmp::Ordering::Greater => {
                    hi = mid;
                    hi_key = mid_key;
                }
            }
        }
        found
    };
    drop(pk_cols);
    let Some(offset) = found_offset else {
        return Ok(None);
    };
    let offset_u32 = u32::try_from(offset).map_err(|_| invalid("block offset overflow"))?;
    let (id_cell, id_cost) = read_column_cell(
        view.snapshot(),
        tenant,
        table,
        block,
        format::ROW_ID_COLUMN,
        &Kind::Uint64,
        offset_u32,
        block_budget,
    )?;
    let (seq_cell, _) = read_column_cell(
        view.snapshot(),
        tenant,
        table,
        block,
        format::BEGIN_SEQ_COLUMN,
        &Kind::Uint64,
        offset_u32,
        block_budget.saturating_sub(id_cost),
    )?;
    let (Cell::UInt(row_id), Cell::UInt(begin_seq)) = (id_cell, seq_cell) else {
        return Err(invalid("invalid hidden block column value"));
    };
    if begin_seq == 0 || begin_seq > view.read_seq {
        return Err(invalid("invalid block row sequence"));
    }
    let (Some(min_rid), Some(max_rid)) = (block.min_row_id, block.max_row_id) else {
        return Err(invalid("block-indexed block missing row ID bounds"));
    };
    if row_id < min_rid || row_id > max_rid {
        return Err(invalid("block row ID outside bounds"));
    }
    Ok(Some((offset_u32, row_id, begin_seq)))
}

fn locate_block_indexed_row(
    view: &mvcc::ReadView<'_>,
    tenant: u64,
    table: u64,
    row_id: u64,
    expected_seq: Option<u64>,
    max_bytes: usize,
) -> Result<Option<(catalog::BlockMeta, u32, u64)>> {
    let Some(cat) = catalog_if_present(view.snapshot(), tenant, table)? else {
        return Ok(None);
    };
    locate_block_indexed_row_in(view, tenant, table, row_id, expected_seq, max_bytes, &cat)
}

#[allow(clippy::too_many_arguments)]
fn locate_block_indexed_row_in(
    view: &mvcc::ReadView<'_>,
    tenant: u64,
    table: u64,
    row_id: u64,
    expected_seq: Option<u64>,
    max_bytes: usize,
    cat: &catalog::CatalogSnapshot<'_>,
) -> Result<Option<(catalog::BlockMeta, u32, u64)>> {
    if cat.block_indexed_count == 0 {
        return Ok(None);
    }
    let rid_key = format::sort_key_field(&Kind::Uint64, &Cell::UInt(row_id))
        .map_err(|e| invalid(e.message))?;
    let mut pages = cat.block_pages();
    let mut found: Option<(catalog::BlockMeta, u32, u64)> = None;
    loop {
        let blocks = pages.next_page(128)?;
        if blocks.is_empty() {
            break;
        }
        for block in blocks {
            if !block.block_indexed {
                continue;
            }
            let (Some(min_rid), Some(max_rid)) = (block.min_row_id, block.max_row_id) else {
                return Err(invalid("block-indexed block missing row ID bounds"));
            };
            if row_id < min_rid || row_id > max_rid {
                continue;
            }
            if let Some(stats) = block_column_stats(&block, format::ROW_ID_COLUMN)?
                && (!stats.may_intersect(Some((&rid_key, true)), Some((&rid_key, true)))
                    || !stats.may_contain(&rid_key))
            {
                continue;
            }
            let (ids, _) = read_and_decode_column(
                view.snapshot(),
                tenant,
                table,
                &block,
                format::ROW_ID_COLUMN,
                &Kind::Uint64,
                max_bytes,
            )?;
            let mut matched = None;
            for (offset, cell) in ids.iter().enumerate() {
                let Cell::UInt(id) = *cell else {
                    return Err(invalid("invalid hidden row ID value"));
                };
                if id < min_rid || id > max_rid {
                    return Err(invalid("block row ID outside bounds"));
                }
                if id == row_id {
                    if matched.is_some() {
                        return Err(invalid("duplicate row ID in block"));
                    }
                    matched =
                        Some(u32::try_from(offset).map_err(|_| invalid("block offset overflow"))?);
                }
            }
            drop(ids);
            let Some(offset) = matched else {
                continue;
            };
            let (seq_cell, _) = read_column_cell(
                view.snapshot(),
                tenant,
                table,
                &block,
                format::BEGIN_SEQ_COLUMN,
                &Kind::Uint64,
                offset,
                max_bytes,
            )?;
            let Cell::UInt(begin_seq) = seq_cell else {
                return Err(invalid("invalid hidden begin sequence value"));
            };
            if begin_seq == 0 || begin_seq > view.read_seq {
                return Err(invalid("invalid block row sequence"));
            }
            if expected_seq.is_some_and(|want| want != begin_seq) {
                continue;
            }
            if let Some((_, _, existing_seq)) = &found {
                if *existing_seq == begin_seq {
                    return Err(invalid("duplicate block row version"));
                }
                if begin_seq > *existing_seq {
                    found = Some((block, offset, begin_seq));
                }
            } else {
                found = Some((block, offset, begin_seq));
            }
        }
    }
    Ok(found)
}

fn synthesize_block_indexed_head(
    tx: &WriteTransaction,
    tenant: u64,
    table: u64,
    index: Option<u64>,
    row_id: u64,
    expected_seq: u64,
) -> Result<Option<Head>> {
    let Some(tx_generation) = catalog::current_generation_in(tx, tenant, table)? else {
        return Ok(None);
    };
    let view = mvcc::ReadView::borrow_snapshot(tx.column_read_snapshot())?;
    let cat = catalog::catalog_snapshot(view.snapshot(), tenant, table)?;
    if cat.generation != tx_generation {
        return Err(invalid("layout generation changed during row commit"));
    }
    let Some((meta, offset, begin_seq)) = locate_block_indexed_row(
        &view,
        tenant,
        table,
        row_id,
        Some(expected_seq),
        crate::types::MAX_SCAN,
    )?
    else {
        return Ok(None);
    };
    if begin_seq != expected_seq {
        return Err(invalid("row version conflict"));
    }
    if index.is_none() {
        return Err(invalid("block-indexed row requires primary index"));
    }
    let schema = block_schema_for(view.snapshot(), tenant, table, &cat, &meta)?;
    let pk_kinds = primary_kinds_for_block(&meta, &schema)?;
    let mut pk_values = Vec::with_capacity(pk_kinds.len());
    let mut consumed = 0usize;
    for (&col_id, kind) in meta.primary_columns.iter().zip(&pk_kinds) {
        let remaining = crate::types::MAX_SCAN
            .checked_sub(consumed)
            .ok_or_else(|| invalid("block primary key read budget exceeded"))?;
        let (cell, bytes) = read_column_cell(
            view.snapshot(),
            tenant,
            table,
            &meta,
            col_id,
            kind,
            offset,
            remaining,
        )?;
        if matches!(cell, Cell::Null) {
            return Err(invalid("NULL primary key in block"));
        }
        consumed = consumed.saturating_add(bytes);
        pk_values.push(cell);
    }
    let old_sort_key = format::sort_key(&pk_kinds, &pk_values).map_err(|e| invalid(e.message))?;
    Ok(Some(Head {
        begin_seq: expected_seq,
        sort_key: old_sort_key,
        deleted: false,
        blocks: vec![BlockPosition {
            block: meta.block_id,
            offset,
            begin_seq: expected_seq,
        }],
    }))
}

pub(crate) fn lookup_primary_index_only(
    view: &mvcc::ReadView<'_>,
    tenant: u64,
    table: u64,
    index: u64,
    key: &[u8],
    max_items: usize,
    max_bytes: usize,
) -> Result<BTreeMap<u64, (u64, bool)>> {
    lookup_primary_index_only_at(
        view,
        tenant,
        table,
        index,
        key,
        max_items,
        max_bytes,
        view.read_seq,
    )
}

#[allow(clippy::too_many_arguments)]
fn lookup_primary_index_only_at(
    view: &mvcc::ReadView<'_>,
    tenant: u64,
    table: u64,
    index: u64,
    key: &[u8],
    max_items: usize,
    max_bytes: usize,
    read_seq: u64,
) -> Result<BTreeMap<u64, (u64, bool)>> {
    let mut prefix = format::table_prefix(format::KeyKind::Index, tenant, table);
    prefix.extend_from_slice(&index.to_be_bytes());
    prefix.extend_from_slice(key);
    let mut latest = BTreeMap::<u64, (u64, bool)>::new();
    for (k, v) in page_all(view, &prefix, max_items, max_bytes)? {
        let suffix = &k[prefix.len()..];
        if suffix.len() != 16 || !matches!(v.as_slice(), [0] | [1]) {
            return Err(invalid("invalid primary index record"));
        }
        let id = u64::from_be_bytes(suffix[..8].try_into().unwrap());
        let seq = !u64::from_be_bytes(suffix[8..].try_into().unwrap());
        if seq <= read_seq && latest.get(&id).is_none_or(|(s, _)| seq > *s) {
            latest.insert(id, (seq, v[0] == 1));
        }
    }
    Ok(latest)
}

/// Lookup using the named root and its frozen private rows. A private result
/// has no committed begin sequence; its payload belongs to the frozen root.
#[allow(clippy::too_many_arguments)]
pub(crate) fn lookup_at(
    view: &mvcc::ReadView<'_>,
    tenant: u64,
    table: u64,
    snapshot: u64,
    index: u64,
    key: &[u8],
    primary: &[usize],
    max_items: usize,
    max_bytes: usize,
) -> Result<Option<(u64, Option<u64>)>> {
    let (read_seq, cat) = catalog::load_pinned_catalog(view.snapshot(), tenant, table, snapshot)?;
    let mut latest = lookup_primary_index_only_at(
        view, tenant, table, index, key, max_items, max_bytes, read_seq,
    )?;
    let mut pages = cat.block_pages();
    loop {
        let blocks = pages.next_page(128)?;
        if blocks.is_empty() {
            break;
        }
        for block in blocks {
            if !block.block_indexed {
                continue;
            }
            let Some((offset, id, seq)) =
                binary_search_block_indexed(view, tenant, table, &cat, &block, key, max_bytes)?
            else {
                continue;
            };
            if seq > read_seq {
                continue;
            }
            let start = format::row_position_key(tenant, table, id, read_seq);
            let prefix = &start[..start.len() - 8];
            if let Some((k, _)) = view
                .snapshot()
                .column_page(prefix, &start, 1)?
                .next()
                .transpose()?
            {
                if k.len() != start.len() {
                    return Err(invalid("invalid row position key"));
                }
                let current_seq = !u64::from_be_bytes(k[prefix.len()..].try_into().unwrap());
                if current_seq > seq {
                    continue;
                }
                if current_seq == seq
                    && position_at(view, tenant, table, id, seq, cat.generation)?
                        != Some(Position::Block {
                            block: block.block_id,
                            offset,
                        })
                {
                    return Err(invalid("historical block row position mismatch"));
                }
            }
            let start = format::overlay_key(tenant, table, block.block_id, offset, read_seq);
            let prefix = &start[..start.len() - 8];
            if let Some((k, value)) = view
                .snapshot()
                .column_page(prefix, &start, 1)?
                .next()
                .transpose()?
            {
                if k.len() != start.len()
                    || value.len() != 8
                    || u64::from_be_bytes(value.as_ref().try_into().unwrap()) != id
                {
                    return Err(invalid("invalid historical coverage"));
                }
                let overlay_seq = !u64::from_be_bytes(k[prefix.len()..].try_into().unwrap());
                if overlay_seq > seq {
                    continue;
                }
            }
            if latest
                .get(&id)
                .is_none_or(|(index_seq, _)| *index_seq < seq)
            {
                latest.insert(id, (seq, true));
            }
        }
    }
    let mut private = BTreeMap::new();
    let mut private_bytes = 0usize;
    catalog::visit_frozen_snapshot(
        view.snapshot(),
        tenant,
        table,
        snapshot,
        |row| {
            let size = serde_json::to_vec(&row)
                .map_err(|e| invalid(e.to_string()))?
                .len();
            private_bytes = private_bytes
                .checked_add(size)
                .ok_or_else(|| invalid("private lookup budget overflow"))?;
            if private.len() >= max_items || private_bytes > max_bytes {
                return Err(io::Error::other(crate::types::GenerationBudgetExceeded(
                    "private lookup budget exceeded",
                )));
            }
            private.insert(row.row_id, row);
            Ok(())
        },
        |_| Ok(()),
    )?;
    let mut found = None;
    for (id, (seq, live)) in latest {
        if !live || private.contains_key(&id) {
            continue;
        }
        let start = format::row_position_key(tenant, table, id, read_seq);
        let prefix = &start[..start.len() - 8];
        if let Some((position_key, _)) = view
            .snapshot()
            .column_page(prefix, &start, 1)?
            .next()
            .transpose()?
        {
            if position_key.len() != start.len() {
                return Err(invalid("invalid row position key"));
            }
            let latest_seq = !u64::from_be_bytes(position_key[prefix.len()..].try_into().unwrap());
            if latest_seq > seq {
                continue;
            }
        }
        let Some(row) = read_version_projected_at(
            view,
            tenant,
            table,
            id,
            seq,
            max_bytes,
            None,
            Some((read_seq, &cat)),
        )?
        else {
            continue;
        };
        let mut kinds = Vec::new();
        let mut values = Vec::new();
        for &column in primary {
            kinds.push(
                cat.schema
                    .columns
                    .get(column)
                    .ok_or_else(|| invalid("invalid historical primary column"))?
                    .field
                    .kind
                    .clone(),
            );
            values.push(
                row.get(column)
                    .ok_or_else(|| invalid("invalid historical row width"))?
                    .clone(),
            );
        }
        if format::sort_key(&kinds, &values).map_err(|e| invalid(e.message))? == key
            && found.replace((id, Some(seq))).is_some()
        {
            return Err(invalid("multiple visible primary key owners"));
        }
    }
    for (_, row) in private {
        if let Some(values) = row.row {
            let mut kinds = Vec::new();
            let mut parts = Vec::new();
            for &column in primary {
                kinds.push(
                    cat.schema
                        .columns
                        .get(column)
                        .ok_or_else(|| invalid("invalid historical primary column"))?
                        .field
                        .kind
                        .clone(),
                );
                parts.push(
                    values
                        .get(column)
                        .ok_or_else(|| invalid("invalid historical row width"))?
                        .clone(),
                );
            }
            let actual = format::sort_key(&kinds, &parts).map_err(|e| invalid(e.message))?;
            if actual != row.sort_key {
                return Err(invalid("frozen row primary key mismatch"));
            }
            if actual == key && found.replace((row.row_id, None)).is_some() {
                return Err(invalid("multiple visible primary key owners"));
            }
        }
    }
    Ok(found)
}

/// Visible index entries for an exact, complete canonical key. SQL uniqueness
/// must be enforced by the caller under the key lock before committing.
pub(crate) fn lookup(
    view: &mvcc::ReadView<'_>,
    tenant: u64,
    table: u64,
    index: u64,
    key: &[u8],
    max_items: usize,
    max_bytes: usize,
) -> Result<Option<(u64, u64)>> {
    let mut latest =
        lookup_primary_index_only(view, tenant, table, index, key, max_items, max_bytes)?;
    if !key.is_empty()
        && let Some(cat) = catalog_if_present(view.snapshot(), tenant, table)?
        && cat.block_indexed_count != 0
    {
        let mut pages = cat.block_pages();
        loop {
            let blocks = pages.next_page(128)?;
            if blocks.is_empty() {
                break;
            }
            for block in blocks {
                if !block.block_indexed {
                    continue;
                }
                let Some((offset, row_id, begin_seq)) =
                    binary_search_block_indexed(view, tenant, table, &cat, &block, key, max_bytes)?
                else {
                    continue;
                };
                if let Some((pos_seq, pos)) =
                    latest_visible_position(view, tenant, table, row_id, max_bytes)?
                {
                    if pos_seq > begin_seq {
                        if !latest
                            .get(&row_id)
                            .is_some_and(|(idx_seq, _)| *idx_seq >= pos_seq)
                        {
                            return Err(invalid("missing primary index update for block row"));
                        }
                        continue;
                    }
                    if pos_seq == begin_seq
                        && pos
                            != (Position::Block {
                                block: block.block_id,
                                offset,
                            })
                    {
                        return Err(invalid("block row position mismatch"));
                    }
                }
                if let Some((ov_seq, ov_row_id)) =
                    latest_visible_overlay(view, tenant, table, block.block_id, offset)?
                {
                    if ov_row_id != row_id {
                        return Err(invalid("overlay row identity mismatch"));
                    }
                    if ov_seq > begin_seq {
                        if !latest
                            .get(&row_id)
                            .is_some_and(|(idx_seq, _)| *idx_seq >= ov_seq)
                        {
                            return Err(invalid(
                                "missing primary index update for covered block row",
                            ));
                        }
                        continue;
                    }
                }
                match latest.get(&row_id) {
                    Some(&(idx_seq, _)) if idx_seq > begin_seq => {}
                    Some(&(idx_seq, _)) if idx_seq == begin_seq => {
                        return Err(invalid("duplicate primary key version"));
                    }
                    _ => {
                        latest.insert(row_id, (begin_seq, true));
                    }
                }
            }
        }
    }
    let mut found = latest
        .into_iter()
        .filter_map(|(id, (seq, live))| live.then_some((id, seq)));
    let one = found.next();
    if found.next().is_some() {
        return Err(invalid("multiple visible primary key owners"));
    }
    Ok(one)
}

pub(crate) fn position(
    view: &mvcc::ReadView<'_>,
    tenant: u64,
    table: u64,
    row: u64,
    seq: u64,
) -> Result<Position> {
    if let Some(bytes) = view
        .snapshot()
        .column_get(format::row_position_key(tenant, table, row, seq))?
    {
        return decode(&bytes);
    }
    if seq <= view.read_seq
        && let Some((meta, offset, _)) =
            locate_block_indexed_row(view, tenant, table, row, Some(seq), crate::types::MAX_SCAN)?
    {
        return Ok(Position::Block {
            block: meta.block_id,
            offset,
        });
    }
    Err(invalid("missing row position"))
}
#[cfg(test)]
pub(crate) fn hot_row(
    view: &mvcc::ReadView<'_>,
    tenant: u64,
    table: u64,
    row: u64,
    seq: u64,
) -> Result<HotRow> {
    hot_row_with_bytes(view, tenant, table, row, seq).map(|(row, _)| row)
}

pub(crate) fn hot_row_with_bytes(
    view: &mvcc::ReadView<'_>,
    tenant: u64,
    table: u64,
    row: u64,
    seq: u64,
) -> Result<(HotRow, usize)> {
    hot_row_with_bytes_observed(view, tenant, table, row, seq, None)
}

pub(crate) fn hot_row_with_bytes_observed(
    view: &mvcc::ReadView<'_>,
    tenant: u64,
    table: u64,
    row: u64,
    seq: u64,
    observed: Option<&std::cell::Cell<u64>>,
) -> Result<(HotRow, usize)> {
    let Position::Hot { key } = position(view, tenant, table, row, seq)? else {
        return Err(invalid("row version is not hot"));
    };
    read_hot_key_observed(view, tenant, table, row, seq, key, usize::MAX, 1, observed)
}

/// Check one staged, unchanged-key update against its statement snapshot.
/// `false` permits the caller to use the synchronous path; it is not a lock or
/// a latest-state check. The caller must establish that the staged new key is
/// also `sort_key` and revalidate before publishing.
fn hot_update_eligible(
    view: &mvcc::ReadView<'_>,
    tenant: u64,
    table: u64,
    index: u64,
    row: u64,
    expected_seq: u64,
    sort_key: &[u8],
) -> Result<bool> {
    if index == 0 || expected_seq == 0 || expected_seq > view.read_seq || sort_key.is_empty() {
        return Ok(false);
    }
    // Block-indexed rows can legitimately lack a per-row head and index.
    let Some(bytes) = view.snapshot().column_get(head_key(tenant, table, row))? else {
        return Ok(false);
    };
    let head: Head = decode(&bytes)?;
    if head.begin_seq != expected_seq || head.sort_key != sort_key || head.deleted {
        return Ok(false);
    }
    if lookup(view, tenant, table, index, sort_key, usize::MAX, usize::MAX)?
        != Some((row, expected_seq))
    {
        // An absent or different owner can also be an inapplicable bound index.
        return Ok(false);
    }
    let (pos_seq, pos) = latest_visible_position(view, tenant, table, row, usize::MAX)?
        .ok_or_else(|| invalid("missing row position"))?;
    if pos_seq != expected_seq {
        return Err(invalid("row head and position version mismatch"));
    }
    let Position::Hot { key } = pos else {
        return Ok(false);
    };
    let (hot, _) = read_hot_key(view, tenant, table, row, expected_seq, key, usize::MAX)?;
    if hot.sort_key != sort_key || hot.row.is_none() {
        return Err(invalid("row head and hot row mismatch"));
    }
    Ok(head.blocks.is_empty())
}

fn read_hot_key(
    view: &mvcc::ReadView<'_>,
    tenant: u64,
    table: u64,
    row: u64,
    seq: u64,
    key: Vec<u8>,
    budget: usize,
) -> Result<(HotRow, usize)> {
    read_hot_key_with_expansion(view, tenant, table, row, seq, key, budget, 1)
}

#[allow(clippy::too_many_arguments)]
fn read_hot_key_with_expansion(
    view: &mvcc::ReadView<'_>,
    tenant: u64,
    table: u64,
    row: u64,
    seq: u64,
    key: Vec<u8>,
    budget: usize,
    expansion: usize,
) -> Result<(HotRow, usize)> {
    read_hot_key_observed(view, tenant, table, row, seq, key, budget, expansion, None)
}

#[allow(clippy::too_many_arguments)]
fn read_hot_key_observed(
    view: &mvcc::ReadView<'_>,
    tenant: u64,
    table: u64,
    row: u64,
    seq: u64,
    key: Vec<u8>,
    budget: usize,
    expansion: usize,
    observed: Option<&std::cell::Cell<u64>>,
) -> Result<(HotRow, usize)> {
    // Historical scans hold the decoded logical key while Rocks constructs its
    // physical namespace key. Reserve that allocation before entering Rocks.
    let budget = if expansion > 1 {
        budget
            .checked_sub(
                crate::rocks::ReadTransaction::column_physical_key_bytes(&key)
                    .unwrap_or(usize::MAX),
            )
            .ok_or_else(|| {
                io::Error::other(crate::types::GenerationBudgetExceeded(
                    "hot row read budget exceeded",
                ))
            })?
    } else {
        budget
    };
    let bytes = view
        .snapshot()
        .column_get_bounded(&key, budget / expansion)
        .map_err(|error| {
            if error.kind() == io::ErrorKind::InvalidData
                && error.to_string() == "column engine value exceeds read bound"
            {
                io::Error::other(crate::types::GenerationBudgetExceeded(
                    "hot row read budget exceeded",
                ))
            } else {
                error
            }
        })?
        .ok_or_else(|| invalid("missing hot row"))?;
    if let Some(observed) = observed {
        observed.set(observed.get().saturating_add(bytes.len() as u64));
    }
    let hot = decode_hot(&bytes)?;
    if hot.row_id != row
        || hot.begin_seq != seq
        || key != format::row_key(tenant, table, &hot.sort_key, row, seq)
    {
        return Err(invalid("hot row identity mismatch"));
    }
    Ok((hot, bytes.len()))
}

/// Complete, bounded inputs for `column_engine_read::scan`. Physical relocation
/// is resolved by the position index from this same snapshot, so a block version
/// is never also emitted as a hot delta. The limits include metadata records.
#[allow(dead_code)] // Bounded all-at-once interface retained for low-level callers and tests.
pub(crate) fn scan_inputs(
    view: &mvcc::ReadView<'_>,
    tenant: u64,
    table: u64,
    max_items: usize,
    max_bytes: usize,
) -> Result<ScanInputs> {
    let indexed = hot_index_enabled(
        view.snapshot()
            .column_get(meta_key(tenant, table, format::TABLE_HOT_INDEX_MARKER, &[]))?,
        token(view.snapshot().column_get(token_key(tenant, table))?)?,
    )?;
    let prefix = if indexed {
        meta_key(tenant, table, format::TABLE_HOT_INDEX, &[])
    } else {
        format::table_prefix(format::KeyKind::RowPosition, tenant, table)
    };
    let positions = page_all(view, &prefix, max_items, max_bytes)?;
    let mut latest = BTreeMap::<u64, (u64, Position)>::new();
    for (key, bytes) in positions {
        let suffix = &key[prefix.len()..];
        if indexed {
            if suffix.len() != 8 || bytes.len() != 8 {
                return Err(invalid("invalid hot index record"));
            }
            let id = u64::from_be_bytes(suffix.try_into().unwrap());
            let seq = u64::from_be_bytes(bytes.as_slice().try_into().unwrap());
            if seq == 0 || seq > view.read_seq {
                return Err(invalid("invalid hot index sequence"));
            }
            let pos = position(view, tenant, table, id, seq)?;
            if !matches!(pos, Position::Hot { .. }) {
                return Err(invalid("hot index points to sealed version"));
            }
            latest.insert(id, (seq, pos));
            continue;
        }
        if suffix.len() != 16 {
            return Err(invalid("invalid row position key"));
        }
        let id = u64::from_be_bytes(suffix[..8].try_into().unwrap());
        let seq = !u64::from_be_bytes(suffix[8..].try_into().unwrap());
        if seq <= view.read_seq && latest.get(&id).is_none_or(|(s, _)| seq > *s) {
            latest.insert(id, (seq, decode(&bytes)?));
        }
    }
    let mut inputs = ScanInputs::default();
    let mut hot_bytes = 0usize;
    for (id, (seq, pos)) in latest {
        if let Position::Hot { key } = pos {
            let remaining = max_bytes.checked_sub(hot_bytes).ok_or_else(|| {
                io::Error::other(crate::types::GenerationBudgetExceeded(
                    "hot row budget exceeded",
                ))
            })?;
            let (row, size) = read_hot_key(view, tenant, table, id, seq, key, remaining)?;
            hot_bytes = hot_bytes.checked_add(size).ok_or_else(|| {
                io::Error::other(crate::types::GenerationBudgetExceeded(
                    "hot row budget overflow",
                ))
            })?;
            inputs.deltas.push(DeltaRow {
                row_id: id,
                begin_seq: seq,
                row: row.row,
            });
        }
    }
    inputs.coverage = scan_coverage(view, tenant, table, max_items, max_bytes)?.coverage;
    Ok(inputs)
}

/// Read coverage separately so SQL scans can stream hot rows in bounded pages.
pub(crate) fn scan_coverage(
    view: &mvcc::ReadView<'_>,
    tenant: u64,
    table: u64,
    max_items: usize,
    max_bytes: usize,
) -> Result<ScanInputs> {
    let mut inputs = ScanInputs::default();
    let prefix = format::table_prefix(format::KeyKind::Overlay, tenant, table);
    for (key, bytes) in page_all(view, &prefix, max_items, max_bytes)? {
        let (block, coverage) = decode_coverage(&key[prefix.len()..], &bytes)?;
        if coverage.begin_seq <= view.read_seq {
            inputs.coverage.entry(block).or_default().push(coverage);
        }
    }
    Ok(inputs)
}

fn decode_coverage(
    suffix: &[u8],
    bytes: &[u8],
) -> Result<(u64, super::column_engine_read::Coverage)> {
    if suffix.len() != 20 || bytes.len() != 8 {
        return Err(invalid("invalid coverage record"));
    }
    Ok((
        u64::from_be_bytes(suffix[..8].try_into().unwrap()),
        super::column_engine_read::Coverage {
            offset: u32::from_be_bytes(suffix[8..12].try_into().unwrap()),
            begin_seq: !u64::from_be_bytes(suffix[12..].try_into().unwrap()),
            row_id: u64::from_be_bytes(bytes.try_into().unwrap()),
        },
    ))
}

pub(crate) fn scan_block_coverage(
    view: &mvcc::ReadView<'_>,
    tenant: u64,
    table: u64,
    block: u64,
    budget: &crate::batch::lease::Budget,
    cancel: &std::sync::atomic::AtomicBool,
    io: Option<&crate::rocks::ScanIo<'_>>,
) -> crate::types::Result<(
    Vec<super::column_engine_read::Coverage>,
    crate::batch::lease::Reservation,
)> {
    use super::column_engine_read::Coverage;
    let table_prefix = format::table_prefix(format::KeyKind::Overlay, tenant, table);
    let mut prefix = table_prefix.clone();
    prefix.extend_from_slice(&block.to_be_bytes());
    let mut ticket = budget.reserve(0)?;
    let mut entries = Vec::<Coverage>::new();
    view.snapshot()
        .column_visit_from_with_io(&prefix, &prefix, io, |key, bytes| {
            crate::types::check_cancel(cancel)?;
            let (found_block, entry) = decode_coverage(&key[table_prefix.len()..], bytes)
                .map_err(crate::types::storage)?;
            if found_block != block {
                return Err(crate::types::storage("coverage block mismatch"));
            }
            if entry.begin_seq <= view.read_seq {
                if entries.len() == 100_000 {
                    return Err(crate::types::Error::resource(
                        "coverage record limit exceeded",
                    ));
                }
                if entries.len() == entries.capacity() {
                    let old = entries.capacity();
                    let next = old
                        .max(4)
                        .checked_mul(2)
                        .ok_or_else(|| crate::types::Error::resource("coverage budget overflow"))?;
                    let peak = old
                        .checked_add(next)
                        .and_then(|v| v.checked_mul(std::mem::size_of::<Coverage>()))
                        .ok_or_else(|| crate::types::Error::resource("coverage budget overflow"))?;
                    ticket.resize(peak)?;
                    entries
                        .try_reserve_exact(next - entries.len())
                        .map_err(|_| crate::types::Error::resource("coverage allocation failed"))?;
                    ticket.resize(entries.capacity() * std::mem::size_of::<Coverage>())?;
                }
                entries.push(entry);
            }
            Ok(true)
        })?;
    Ok((entries, ticket))
}

#[cfg(test)]
pub(crate) static FAIL_HOT_BUDGET_ONCE: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

/// Stream live hot rows from the same snapshot, using the layout owner's
/// index/legacy visibility and identity rules. The codec input is pinned and
/// the complete decoded row is reserved before it is materialized.
#[cfg(test)]
pub(crate) fn visit_hot_rows(
    view: &mvcc::ReadView<'_>,
    tenant: u64,
    table: u64,
    budget: &crate::batch::lease::Budget,
    cancel: &std::sync::atomic::AtomicBool,
    mut visit: impl FnMut(&Row, usize) -> crate::types::Result<bool>,
) -> crate::types::Result<()> {
    visit_hot_rows_with_io(view, tenant, table, budget, cancel, None, false, &mut visit)
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn visit_hot_rows_with_io(
    view: &mvcc::ReadView<'_>,
    tenant: u64,
    table: u64,
    budget: &crate::batch::lease::Budget,
    cancel: &std::sync::atomic::AtomicBool,
    io: Option<&crate::rocks::ScanIo<'_>>,
    diagnostic: bool,
    mut visit: impl FnMut(&Row, usize) -> crate::types::Result<bool>,
) -> crate::types::Result<()> {
    let snapshot = view.snapshot();
    let indexed = hot_index_enabled(
        snapshot
            .column_get_bounded_with_io(
                meta_key(tenant, table, format::TABLE_HOT_INDEX_MARKER, &[]),
                8,
                io,
            )
            .map_err(crate::rocks::scan_read_error)?,
        token(
            snapshot
                .column_get_bounded_with_io(token_key(tenant, table), 8, io)
                .map_err(crate::rocks::scan_read_error)?,
        )
        .map_err(crate::types::storage)?,
    )
    .map_err(crate::types::storage)?;
    let prefix = if indexed {
        meta_key(tenant, table, format::TABLE_HOT_INDEX, &[])
    } else {
        format::table_prefix(format::KeyKind::RowPosition, tenant, table)
    };
    snapshot.column_visit_from_with_io(&prefix, &prefix, io, |key, value| {
        crate::types::check_cancel(cancel)?;
        let suffix = &key[prefix.len()..];
        let (id, seq) = if indexed {
            if suffix.len() != 8 || value.len() != 8 {
                return Err(crate::types::storage("invalid hot index record"));
            }
            (
                u64::from_be_bytes(suffix.try_into().unwrap()),
                u64::from_be_bytes(value.try_into().unwrap()),
            )
        } else {
            if suffix.len() != 16 {
                return Err(crate::types::storage("invalid row position key"));
            }
            (
                u64::from_be_bytes(suffix[..8].try_into().unwrap()),
                !u64::from_be_bytes(suffix[8..].try_into().unwrap()),
            )
        };
        if indexed && (seq == 0 || seq > view.read_seq) {
            return Err(crate::types::storage("invalid hot index sequence"));
        }
        let metadata_bound = |len: usize| {
            len.checked_mul(std::mem::size_of::<Cell>() + 16)
                .and_then(|n| n.checked_add(1024))
                .ok_or_else(|| crate::types::Error::resource("hot metadata budget overflow"))
        };
        let (pos_value, pos_ticket) = if indexed {
            let pos_key = format::row_position_key(tenant, table, id, seq);
            snapshot.column_with_pinned_with_io(&pos_key, io, |bytes| {
                let ticket = budget.reserve(metadata_bound(bytes.len())?)?;
                Ok((
                    decode::<Position>(bytes).map_err(crate::types::storage)?,
                    ticket,
                ))
            })?
        } else {
            let ticket = budget.reserve(metadata_bound(value.len())?)?;
            (
                decode::<Position>(value).map_err(crate::types::storage)?,
                ticket,
            )
        };
        let _pos_ticket = pos_ticket;
        let pos = pos_value;
        snapshot.column_with_pinned_with_io(&head_key(tenant, table, id), io, |bytes| {
            let _head_ticket = budget.reserve(metadata_bound(bytes.len())?)?;
            let head: Head = decode(bytes).map_err(crate::types::storage)?;
            if head.begin_seq != seq || head.deleted {
                return Ok(true);
            }
            let Position::Hot { key: hot_key } = pos else {
                if indexed {
                    return Err(crate::types::storage("hot index points to sealed version"));
                }
                return Ok(true);
            };
            snapshot.column_with_pinned_with_io(&hot_key, io, |bytes| {
                if diagnostic {
                    crate::scan_diagnostic::object_read(|c| {
                        c.hot_payload_bytes = c.hot_payload_bytes.saturating_add(bytes.len() as u64)
                    });
                }
                #[cfg(test)]
                if FAIL_HOT_BUDGET_ONCE.swap(false, std::sync::atomic::Ordering::AcqRel) {
                    let _ = budget.reserve(usize::MAX)?;
                }
                let _row_ticket = budget.reserve(metadata_bound(bytes.len())?)?;
                let hot = decode_hot(bytes).map_err(crate::types::storage)?;
                if hot.row_id != id
                    || hot.begin_seq != seq
                    || hot_key != format::row_key(tenant, table, &hot.sort_key, id, seq)
                {
                    return Err(crate::types::storage("hot row identity mismatch"));
                }
                let row = hot
                    .row
                    .as_ref()
                    .ok_or_else(|| crate::types::storage("live head references tombstone"))?;
                visit(row, bytes.len())
            })
        })
    })
}

pub(crate) fn scan_coverage_at(
    view: &mvcc::ReadView<'_>,
    tenant: u64,
    table: u64,
    max_bytes: usize,
    used: &mut usize,
    cancel: &std::sync::atomic::AtomicBool,
    stop: Option<&std::sync::atomic::AtomicBool>,
) -> Result<ScanInputs> {
    let mut inputs = ScanInputs::default();
    let prefix = format::table_prefix(format::KeyKind::Overlay, tenant, table);
    let mut start = prefix.clone();
    let mut count = 0usize;
    loop {
        if cancel.load(std::sync::atomic::Ordering::Acquire) {
            return Err(io::Error::new(
                io::ErrorKind::Interrupted,
                "query interrupted",
            ));
        }
        if stop.is_some_and(|stop| stop.load(std::sync::atomic::Ordering::Acquire)) {
            return Err(io::Error::other(crate::types::GenerationBudgetExceeded(
                "parallel scan stopped",
            )));
        }
        let Some(key) = view.snapshot().column_next_key(&prefix, &start)? else {
            break;
        };
        count += 1;
        let remaining = max_bytes
            .checked_sub(*used)
            .and_then(|n| n.checked_sub(key.len()))
            .ok_or_else(|| {
                io::Error::other(crate::types::GenerationBudgetExceeded(
                    "historical scan budget exceeded",
                ))
            })?;
        let bytes = view
            .snapshot()
            .column_get_bounded(&key, remaining)
            .map_err(|e| {
                if e.kind() == io::ErrorKind::InvalidData {
                    io::Error::other(crate::types::GenerationBudgetExceeded(
                        "historical scan budget exceeded",
                    ))
                } else {
                    e
                }
            })?
            .ok_or_else(|| invalid("missing coverage record"))?;
        *used += key.len() + bytes.len();
        if count > 100_000 {
            return Err(io::Error::other(crate::types::GenerationBudgetExceeded(
                "historical scan budget exceeded",
            )));
        }
        let suffix = &key[prefix.len()..];
        if suffix.len() != 20 || bytes.len() != 8 {
            return Err(invalid("invalid coverage record"));
        }
        let block = u64::from_be_bytes(suffix[..8].try_into().unwrap());
        let offset = u32::from_be_bytes(suffix[8..12].try_into().unwrap());
        let seq = !u64::from_be_bytes(suffix[12..].try_into().unwrap());
        let row_id = u64::from_be_bytes(bytes.as_slice().try_into().unwrap());
        if seq <= view.read_seq {
            *used = used
                .checked_add(std::mem::size_of::<Coverage>())
                .ok_or_else(|| {
                    io::Error::other(crate::types::GenerationBudgetExceeded(
                        "historical scan budget exceeded",
                    ))
                })?;
            if *used > max_bytes {
                return Err(io::Error::other(crate::types::GenerationBudgetExceeded(
                    "historical scan budget exceeded",
                )));
            }
            inputs.coverage.entry(block).or_default().push(Coverage {
                offset,
                row_id,
                begin_seq: seq,
            });
        }
        start = key;
        start.push(0);
    }
    Ok(inputs)
}

pub(crate) struct SealCandidate {
    tenant: u64,
    table: u64,
    generation: u64,
    schema: catalog::SchemaVersion,
    blocks: Vec<catalog::BlockMeta>,
    rows: Vec<HotRow>,
    meta: catalog::BlockMeta,
    locations: Vec<(u32, Vec<u8>)>,
    lease: Option<crate::rocks::PendingSeal>,
}

pub(crate) struct SealBudget {
    pub(crate) max_rows: usize,
    pub(crate) max_bytes: usize,
    pub(crate) max_blocks: usize,
}

/// A bounded page of current live hot versions. The cursor is exclusive and
/// belongs to this snapshot and table; callers must restart it on a new view.
pub(crate) struct HotCandidates {
    pub(crate) rows: Vec<(u64, u64)>,
    pub(crate) bytes: usize,
    pub(crate) next: Option<Vec<u8>>,
}

pub(crate) fn select_hot_candidates(
    view: &mvcc::ReadView<'_>,
    tenant: u64,
    table: u64,
    after: Option<&[u8]>,
    max_items: usize,
    max_bytes: usize,
) -> Result<HotCandidates> {
    select_hot_candidates_observed(view, tenant, table, after, max_items, max_bytes, None)
}

pub(crate) fn select_hot_candidates_observed(
    view: &mvcc::ReadView<'_>,
    tenant: u64,
    table: u64,
    after: Option<&[u8]>,
    max_items: usize,
    max_bytes: usize,
    observed: Option<&std::cell::Cell<u64>>,
) -> Result<HotCandidates> {
    if max_items == 0 || max_bytes == 0 {
        return Err(invalid("invalid hot candidate budget"));
    }
    let indexed = hot_index_enabled(
        view.snapshot()
            .column_get(meta_key(tenant, table, format::TABLE_HOT_INDEX_MARKER, &[]))?,
        token(view.snapshot().column_get(token_key(tenant, table))?)?,
    )?;
    let prefix = if indexed {
        meta_key(tenant, table, format::TABLE_HOT_INDEX, &[])
    } else {
        format::table_prefix(format::KeyKind::RowPosition, tenant, table)
    };
    let mut start = match after {
        Some(key) if key.starts_with(&prefix) => {
            let mut start = key.to_vec();
            start.push(0);
            start
        }
        Some(_) => return Err(invalid("hot candidate cursor mismatch")),
        None => prefix.clone(),
    };
    let mut rows = Vec::new();
    let mut bytes = 0usize;
    let mut last = None;
    let mut examined = 0;
    while examined < max_items {
        let count = (max_items - examined).min(256);
        let page: Vec<_> = view
            .snapshot()
            .column_page(&prefix, &start, count)?
            .collect::<Result<_>>()?;
        if page.is_empty() {
            return Ok(HotCandidates {
                rows,
                bytes,
                next: None,
            });
        }
        let page_len = page.len();
        for (key, value) in page {
            let suffix = key
                .strip_prefix(prefix.as_slice())
                .ok_or_else(|| invalid("invalid candidate key"))?;
            let (id, seq, pos) = if indexed {
                if suffix.len() != 8 || value.len() != 8 {
                    return Err(invalid("invalid hot index record"));
                }
                let id = u64::from_be_bytes(suffix.try_into().unwrap());
                let seq = u64::from_be_bytes((&*value).try_into().unwrap());
                if seq == 0 || seq > view.read_seq {
                    return Err(invalid("invalid hot index sequence"));
                }
                (id, seq, position(view, tenant, table, id, seq)?)
            } else {
                if suffix.len() != 16 {
                    return Err(invalid("invalid row position key"));
                }
                let id = u64::from_be_bytes(suffix[..8].try_into().unwrap());
                let seq = !u64::from_be_bytes(suffix[8..].try_into().unwrap());
                (id, seq, decode(&value)?)
            };
            examined += 1;
            let head: Head = decode(
                &view
                    .snapshot()
                    .column_get_bounded(head_key(tenant, table, id), max_bytes)?
                    .ok_or_else(|| invalid("missing row head"))?,
            )?;
            if head.begin_seq == seq && !head.deleted {
                if let Position::Hot { key: hot_key } = pos {
                    let (row, size) = read_hot_key_observed(
                        view, tenant, table, id, seq, hot_key, max_bytes, 1, observed,
                    )?;
                    if row.row.is_none() {
                        return Err(invalid("live head references tombstone"));
                    }
                    if bytes.checked_add(size).is_none_or(|n| n > max_bytes) {
                        return Ok(HotCandidates {
                            rows,
                            bytes,
                            next: last,
                        });
                    }
                    bytes += size;
                    rows.push((id, seq));
                } else if indexed {
                    return Err(invalid("hot index points to sealed version"));
                }
            }
            start = key.to_vec();
            start.push(0);
            last = Some(key.to_vec());
        }
        if page_len < count {
            return Ok(HotCandidates {
                rows,
                bytes,
                next: None,
            });
        }
    }
    Ok(HotCandidates {
        rows,
        bytes,
        next: last,
    })
}

/// Prepare outside the writer lease and publish only if exclusive admission is
/// immediately available. An error reserving durable identities is treated as
/// fatal by the caller: the allocator may require a reopen after failed sync.
pub(crate) fn try_auto_seal_table(
    db: &crate::kv::Database,
    tenant: u64,
    table: u64,
    primary: &[usize],
    min_rows: usize,
    min_bytes: usize,
    budget: SealBudget,
) -> Result<Option<mvcc::CommitOutcome>> {
    if min_rows == 0 || min_bytes == 0 || min_rows > budget.max_rows || min_bytes > budget.max_bytes
    {
        return Err(invalid("invalid auto seal threshold"));
    }
    let view = mvcc::ReadView::from_snapshot(db.begin_read()?)?;
    let mut rows = Vec::new();
    let mut size = 0usize;
    let mut cursor = None;
    // Bound the number of index records examined, including old versions on
    // legacy tables, independently of the number of live candidates.
    for _ in 0..64 {
        let page = select_hot_candidates(
            &view,
            tenant,
            table,
            cursor.as_deref(),
            (budget.max_rows - rows.len()).min(256),
            budget.max_bytes - size,
        )?;
        size += page.bytes;
        rows.extend(page.rows);
        if rows.len() >= min_rows || size >= min_bytes || rows.len() == budget.max_rows {
            break;
        }
        if page.next.is_none() || page.next == cursor {
            break;
        }
        cursor = page.next;
    }
    if rows.len() < min_rows && size < min_bytes {
        return Ok(None);
    }
    let Some(reservation) = db.try_begin_write()? else {
        return Ok(None);
    };
    let reserve = |kind| {
        crate::object_ids::reserve_column_ids_in(&reservation, kind, 1)
            .map(|ids| *ids.start())
            .map_err(|error| io::Error::other(ReservationFailure(error.message)))
    };
    let block = reserve(crate::object_ids::ColumnIdKind::Block)?;
    let transaction = reserve(crate::object_ids::ColumnIdKind::Transaction)?;
    drop(reservation);
    let candidate = prepare_seal(&view, tenant, table, block, primary, &rows, budget)?;
    drop(view);
    let Some(tx) = db.try_begin_write()? else {
        return Ok(None);
    };
    Ok(Some(publish_seal(tx, transaction, table, candidate)))
}

/// Capture current live hot versions from one view and sort by canonical key,
/// then RowId. Limits bound rows, persisted output bytes and directory entries;
/// callers additionally account for decoded input and encoder scratch memory.
/// `primary` indexes schema columns and must match the table's bound SQL key.
/// `block` must be a globally unique, durably reserved block ID; it is also
/// the object ID. IDs and orphaned objects are never reused, even on failure.
pub(crate) fn prepare_seal(
    view: &mvcc::ReadView<'_>,
    tenant: u64,
    table: u64,
    block: u64,
    primary: &[usize],
    ids: &[(u64, u64)],
    budget: SealBudget,
) -> Result<SealCandidate> {
    let SealBudget {
        max_rows,
        max_bytes,
        max_blocks,
    } = budget;
    if block == 0
        || ids.is_empty()
        || ids.len() > max_rows
        || max_rows > u32::MAX as usize
        || max_bytes == 0
        || max_blocks == 0
    {
        return Err(invalid("invalid seal budget or identity"));
    }
    let catalog = catalog::catalog_snapshot(view.snapshot(), tenant, table)?;
    let mut pages = catalog.block_pages();
    let mut blocks = Vec::new();
    loop {
        let p = pages.next_page(1)?;
        if p.is_empty() {
            break;
        }
        if blocks.len() == max_blocks {
            return Err(io::Error::other(crate::types::GenerationBudgetExceeded(
                "seal directory budget exceeded",
            )));
        }
        blocks.extend(p);
    }
    if blocks.iter().any(|b| b.block_id == block) {
        return Err(invalid("block ID reused"));
    }
    let mut rows = Vec::with_capacity(ids.len());
    let mut input_bytes = 0usize;
    let mut unique = std::collections::BTreeSet::new();
    for &(id, seq) in ids {
        if seq > view.read_seq || !unique.insert(id) {
            return Err(invalid("duplicate or invisible seal row"));
        }
        let head: Head = decode(
            &view
                .snapshot()
                .column_get_bounded(head_key(tenant, table, id), max_bytes)?
                .ok_or_else(|| invalid("missing row head"))?,
        )?;
        if head.begin_seq != seq || head.deleted {
            return Err(invalid("seal row is not current and live"));
        }
        let position_bytes = view
            .snapshot()
            .column_get_bounded(format::row_position_key(tenant, table, id, seq), max_bytes)?
            .ok_or_else(|| invalid("missing row position"))?;
        let Position::Hot { key } = decode(&position_bytes)? else {
            return Err(invalid("row version is not hot"));
        };
        let remaining = max_bytes.checked_sub(input_bytes).ok_or_else(|| {
            io::Error::other(crate::types::GenerationBudgetExceeded(
                "seal input byte budget exceeded",
            ))
        })?;
        let (row, row_bytes) = read_hot_key(view, tenant, table, id, seq, key, remaining)?;
        let values = row
            .row
            .as_ref()
            .ok_or_else(|| invalid("cannot seal tombstone"))?;
        if values.len() != catalog.schema.columns.len() {
            return Err(invalid("seal row schema mismatch"));
        }
        let mut kinds = Vec::new();
        let mut keys = Vec::new();
        for &i in primary {
            let col = catalog
                .schema
                .columns
                .get(i)
                .ok_or_else(|| invalid("invalid primary column"))?;
            let value = values
                .get(i)
                .ok_or_else(|| invalid("missing primary value"))?;
            if matches!(value, Cell::Null) {
                return Err(invalid("NULL primary key"));
            }
            kinds.push(col.field.kind.clone());
            keys.push(value.clone());
        }
        let expected = if primary.is_empty() && row.sort_key.is_empty() {
            // The low-level unindexed layout predates SQL's synthetic key.
            // Its committed rows have no sort key and remain sealable.
            Vec::new()
        } else if primary.is_empty() {
            format::sort_key_field(&Kind::Uint64, &Cell::UInt(id))
                .map_err(|e| invalid(e.message))?
        } else {
            format::sort_key(&kinds, &keys).map_err(|e| invalid(e.message))?
        };
        if row.sort_key != expected {
            return Err(invalid("row sort key mismatch"));
        }
        input_bytes = input_bytes.checked_add(row_bytes).ok_or_else(|| {
            io::Error::other(crate::types::GenerationBudgetExceeded(
                "seal input size overflow",
            ))
        })?;
        if input_bytes > max_bytes {
            return Err(io::Error::other(crate::types::GenerationBudgetExceeded(
                "seal input byte budget exceeded",
            )));
        }
        rows.push(row);
    }
    let (meta, locations, lease) =
        encode_sealed_rows(view, block, &catalog.schema, &mut rows, max_bytes)?;
    Ok(SealCandidate {
        tenant,
        table,
        generation: catalog.generation,
        schema: catalog.schema,
        blocks,
        rows,
        meta,
        locations,
        lease: Some(lease),
    })
}

type EncodedSeal = (
    catalog::BlockMeta,
    Vec<(u32, Vec<u8>)>,
    crate::rocks::PendingSeal,
);
type ObservedRows = BTreeMap<u64, (Vec<u8>, Vec<(u64, Vec<u8>)>)>;

/// Encode and persist one nonempty immutable block under a pending-object lease.
fn encode_sealed_rows(
    view: &mvcc::ReadView<'_>,
    block: u64,
    schema: &catalog::SchemaVersion,
    rows: &mut [HotRow],
    max_bytes: usize,
) -> Result<EncodedSeal> {
    encode_sealed_rows_with_index(view, block, schema, rows, max_bytes, None)
}

fn encode_sealed_rows_with_index(
    view: &mvcc::ReadView<'_>,
    block: u64,
    schema: &catalog::SchemaVersion,
    rows: &mut [HotRow],
    max_bytes: usize,
    block_indexed_primary: Option<&[u32]>,
) -> Result<EncodedSeal> {
    rows.sort_unstable_by(|a, b| a.sort_key.cmp(&b.sort_key).then(a.row_id.cmp(&b.row_id)));
    let (block_indexed, primary_columns, min_row_id, max_row_id) =
        if let Some(primary) = block_indexed_primary {
            if primary.is_empty()
                || rows.is_empty()
                || rows.iter().any(|r| r.sort_key.is_empty())
                || rows.windows(2).any(|w| w[0].sort_key == w[1].sort_key)
            {
                return Err(invalid(
                    "invalid or duplicate primary keys in block-indexed block",
                ));
            }
            let min_rid = rows.iter().map(|r| r.row_id).min().unwrap();
            let max_rid = rows.iter().map(|r| r.row_id).max().unwrap();
            (true, primary.to_vec(), Some(min_rid), Some(max_rid))
        } else {
            (false, Vec::new(), None, None)
        };
    let mut columns = Vec::new();
    let mut references = Vec::new();
    let mut column_statistics = Vec::new();
    let mut total = 0usize;
    for (id, kind, values) in std::iter::once((
        format::ROW_ID_COLUMN,
        Kind::Uint64,
        rows.iter()
            .map(|r| Cell::UInt(r.row_id))
            .collect::<Vec<_>>(),
    ))
    .chain(std::iter::once((
        format::BEGIN_SEQ_COLUMN,
        Kind::Uint64,
        rows.iter()
            .map(|r| Cell::UInt(r.begin_seq))
            .collect::<Vec<_>>(),
    )))
    .chain(schema.columns.iter().enumerate().map(|(i, c)| {
        (
            c.id,
            c.field.kind.clone(),
            rows.iter()
                .map(|r| r.row.as_ref().unwrap()[i].clone())
                .collect::<Vec<_>>(),
        )
    })) {
        if id >= format::FIRST_USER_COLUMN {
            let field = &schema.columns.iter().find(|c| c.id == id).unwrap().field;
            if !field.nullable && values.iter().any(|v| matches!(v, Cell::Null)) {
                return Err(invalid("NULL in non-nullable column"));
            }
        }
        let encoded = format::encode_cold_column(
            &kind,
            schema.version,
            &values,
            true,
            catalog::ENABLE_MCOL_LZ4_WRITE,
        )
        .map_err(|e| invalid(e.message))?;
        let stats = format::encode_stats(&encoded.stats).map_err(|e| invalid(e.message))?;
        total = total.checked_add(stats.len()).ok_or_else(|| {
            io::Error::other(crate::types::GenerationBudgetExceeded(
                "seal output size overflow",
            ))
        })?;
        column_statistics.push(catalog::ColumnStatistics {
            column_id: id,
            schema_version: schema.version,
            payload: stats,
        });
        let bytes = encoded.bytes;
        total = total.checked_add(bytes.len()).ok_or_else(|| {
            io::Error::other(crate::types::GenerationBudgetExceeded(
                "seal output size overflow",
            ))
        })?;
        if total > max_bytes {
            return Err(io::Error::other(crate::types::GenerationBudgetExceeded(
                "seal output byte budget exceeded",
            )));
        }
        references.push(catalog::ColumnRef {
            column_id: id,
            bytes: bytes.len() as u64,
            checksum: crc32fast::hash(&bytes),
        });
        columns.push((id, bytes));
    }
    let meta = catalog::BlockMeta {
        block_id: block,
        schema_version: schema.version,
        rows: rows.len() as u32,
        encoded_bytes: references.iter().map(|r| r.bytes).sum(),
        block_indexed,
        primary_columns,
        min_row_id,
        max_row_id,
        min_sort_key: Some(rows.first().unwrap().sort_key.clone()),
        max_sort_key: Some(rows.last().unwrap().sort_key.clone()),
        coverage_token: None,
        statistics: None,
        filter: None,
        column_statistics,
        columns: references,
    };
    // Persist outside the publication transaction. A failed or stale candidate
    // may leave an orphan; it must not be removed without a GC protection proof.
    let payload_bytes = columns.iter().try_fold(0usize, |sum, (_, bytes)| {
        sum.checked_add(bytes.len()).ok_or_else(|| {
            io::Error::other(crate::types::GenerationBudgetExceeded(
                "seal output size overflow",
            ))
        })
    })?;
    let statistics_bytes = total - payload_bytes;
    let object_budget = max_bytes.checked_sub(statistics_bytes).ok_or_else(|| {
        io::Error::other(crate::types::GenerationBudgetExceeded(
            "seal object budget exceeded",
        ))
    })?;
    let inputs: Vec<_> = columns
        .iter()
        .map(|(id, bytes)| (block, *id, bytes.as_slice()))
        .collect();
    let lease = view.snapshot().pending_column_seal(block);
    let objects =
        super::column_objects::ColumnObjects::open(view.snapshot().create_column_object_root()?)?;
    let version = view
        .snapshot()
        .open_table(crate::storage::FORMAT)?
        .get("version")?
        .map(|v| v.value());
    let ranges = if !block_indexed && version == Some(catalog::AUTHORITATIVE_FORMAT_VERSION) {
        objects.persist_v1(block, &inputs, object_budget)?
    } else {
        objects.persist(block, &inputs, object_budget)?
    };
    if ranges.len() != columns.len() {
        return Err(invalid("object range count mismatch"));
    }
    let mut locations = Vec::with_capacity(ranges.len());
    for (range, (id, bytes)) in ranges.into_iter().zip(&columns) {
        if range.object_id != block
            || range.block_id != block
            || range.column_id != *id
            || range.len != bytes.len() as u64
            || range.checksum != crc32fast::hash(bytes)
        {
            return Err(invalid("object range identity mismatch"));
        }
        locations.push((
            *id,
            catalog::encode_object_location(&catalog::ObjectLocation {
                object_id: range.object_id,
                block_id: range.block_id,
                column_id: range.column_id,
                offset: range.offset,
                len: range.len,
                checksum: range.checksum,
                directory_index: range.directory_index,
            })?,
        ));
    }
    Ok((meta, locations, lease))
}

impl SealCandidate {
    /// Apply inside publish_in with a matching `Generation` guard. Revalidate
    /// every selected version in the final transaction.
    fn apply(self, tx: &WriteTransaction) -> Result<()> {
        for row in &self.rows {
            let head: Head = decode(
                &tx.column_lock(head_key(self.tenant, self.table, row.row_id))?
                    .ok_or_else(|| invalid("missing row head"))?,
            )?;
            let pos: Position = decode(
                &tx.column_get(format::row_position_key(
                    self.tenant,
                    self.table,
                    row.row_id,
                    row.begin_seq,
                ))?
                .ok_or_else(|| invalid("missing row position"))?,
            )?;
            let expected_key = format::row_key(
                self.tenant,
                self.table,
                &row.sort_key,
                row.row_id,
                row.begin_seq,
            );
            if head.begin_seq != row.begin_seq
                || head.deleted
                || pos != (Position::Hot { key: expected_key })
            {
                return Err(invalid("seal row changed"));
            }
        }
        catalog::mark_object_block(tx, self.tenant, self.table, self.meta.block_id)?;
        for (id, location) in &self.locations {
            let key = format::column_key(self.tenant, self.table, self.meta.block_id, *id);
            if tx.column_lock(&key)?.is_some() {
                return Err(invalid("block payload ID reused"));
            }
            tx.column_put(key, location)?;
        }
        for (offset, row) in self.rows.iter().enumerate() {
            let hk = head_key(self.tenant, self.table, row.row_id);
            let mut head: Head = decode(
                &tx.column_get(&hk)?
                    .ok_or_else(|| invalid("missing row head"))?,
            )?;
            let offset = u32::try_from(offset).map_err(|e| invalid(e.to_string()))?;
            head.blocks.push(BlockPosition {
                block: self.meta.block_id,
                offset,
                begin_seq: row.begin_seq,
            });
            tx.column_put(hk, encode(&head)?)?;
            let previous = Position::Hot {
                key: format::row_key(
                    self.tenant,
                    self.table,
                    &row.sort_key,
                    row.row_id,
                    row.begin_seq,
                ),
            };
            let next_gen = self
                .generation
                .checked_add(1)
                .ok_or_else(|| invalid("layout generation exhausted"))?;
            stage_position_move(
                tx,
                self.tenant,
                self.table,
                row.row_id,
                row.begin_seq,
                next_gen,
                previous,
                Position::Block {
                    block: self.meta.block_id,
                    offset,
                },
            )?;
            if hot_index_enabled(
                tx.column_get(meta_key(
                    self.tenant,
                    self.table,
                    format::TABLE_HOT_INDEX_MARKER,
                    &[],
                ))?,
                token(tx.column_get(token_key(self.tenant, self.table))?)?,
            )? {
                let key = hot_index_key(self.tenant, self.table, row.row_id);
                if tx.column_get(&key)?.as_deref() != Some(row.begin_seq.to_be_bytes().as_slice()) {
                    return Err(invalid("seal hot index mismatch"));
                }
                tx.column_delete(key)?;
            }
        }
        let mut blocks = self.blocks;
        blocks.push(self.meta);
        catalog::publish(
            tx,
            self.tenant,
            self.table,
            self.generation,
            &self.schema,
            &blocks,
        )
    }
    pub(crate) fn generation(&self) -> u64 {
        self.generation
    }
}

/// Publish a prepared candidate through the shared commit and layout guard.
/// `scope` must be a globally unique, durable generation-guard scope for this table.
pub(crate) fn publish_seal(
    tx: WriteTransaction,
    txn_id: u64,
    scope: u64,
    mut candidate: SealCandidate,
) -> mvcc::CommitOutcome {
    let _lease = candidate.lease.take();
    let expected = candidate.generation();
    let Some(next) = expected.checked_add(1) else {
        return mvcc::CommitOutcome::Rejected(invalid("layout generation exhausted"));
    };
    mvcc::Publisher::publish_in(
        tx,
        txn_id,
        Some(mvcc::Generation {
            scope,
            expected,
            next,
        }),
        None,
        |tx, _| candidate.apply(tx),
    )
}

/// A compact candidate owns the pending output lease until publication or discard.
pub(crate) struct CompactCandidate {
    tenant: u64,
    table: u64,
    generation: u64,
    schema: catalog::SchemaVersion,
    blocks: Vec<catalog::BlockMeta>,
    selected: BTreeSet<u64>,
    block_indexed: bool,
    observed_token: u64,
    observed_unheaded: BTreeSet<u64>,
    observed: ObservedRows,
    rows: Vec<HotRow>,
    output: Option<EncodedSeal>,
}

type CompactGroup = (bool, Vec<u32>, BTreeSet<u64>);
type CompactGroupKey = (bool, Vec<u32>);

#[derive(Default)]
struct CompactGroupAcc {
    rows: usize,
    bytes: usize,
    mem: usize,
    count: usize,
    selected: BTreeSet<u64>,
}

fn compact_block_memory_estimate(block: &catalog::BlockMeta) -> Option<usize> {
    let rows = block.rows as usize;
    let encoded = usize::try_from(block.encoded_bytes).ok()?;
    let cells = rows
        .checked_mul(block.columns.len())?
        .checked_mul(std::mem::size_of::<Cell>())?;
    // Account for LZ4-compressed MCOL payloads whose uncompressed decode buffer
    // can exceed the on-disk encoded size by several times.
    let uncompressed_floor = rows.checked_mul(block.columns.len())?.checked_mul(24)?;
    let payload = encoded.checked_mul(3)?.max(uncompressed_floor);
    let meta = rows.checked_mul(128)?;
    cells.checked_add(payload)?.checked_add(meta)
}

fn select_compact_group(
    blocks: &[catalog::BlockMeta],
    schema_version: u64,
    min_blocks: usize,
    budget: &SealBudget,
) -> Option<CompactGroup> {
    let mut ordered: Vec<&catalog::BlockMeta> = blocks
        .iter()
        .filter(|b| b.schema_version == schema_version)
        .collect();
    ordered.sort_by_key(|b| (b.rows, b.encoded_bytes, b.block_id));
    let mut groups: BTreeMap<CompactGroupKey, CompactGroupAcc> = BTreeMap::new();
    for b in ordered {
        let Some(mem) = compact_block_memory_estimate(b) else {
            continue;
        };
        let key = (b.block_indexed, b.primary_columns.clone());
        let entry = groups.entry(key).or_default();
        let Some(next_rows) = entry.rows.checked_add(b.rows as usize) else {
            continue;
        };
        let Some(next_bytes) = entry
            .bytes
            .checked_add(usize::try_from(b.encoded_bytes).unwrap_or(usize::MAX))
        else {
            continue;
        };
        let Some(next_mem) = entry.mem.checked_add(mem) else {
            continue;
        };
        if next_rows <= budget.max_rows
            && next_bytes <= budget.max_bytes / 2
            && next_mem <= budget.max_bytes
        {
            entry.rows = next_rows;
            entry.bytes = next_bytes;
            entry.mem = next_mem;
            entry.count += 1;
            entry.selected.insert(b.block_id);
        }
    }
    groups
        .into_iter()
        .find_map(|((block_indexed, primary_columns), acc)| {
            (acc.selected.len() >= min_blocks).then_some((
                block_indexed,
                primary_columns,
                acc.selected,
            ))
        })
}

/// Select small blocks and build their replacement from one physical snapshot.
pub(crate) fn prepare_compact(
    view: &mvcc::ReadView<'_>,
    tenant: u64,
    table: u64,
    block: u64,
    min_blocks: usize,
    budget: SealBudget,
) -> Result<Option<CompactCandidate>> {
    if block == 0
        || min_blocks < 2
        || budget.max_rows == 0
        || budget.max_bytes == 0
        || budget.max_blocks < min_blocks
    {
        return Err(invalid("invalid compact budget"));
    }
    let cat = catalog::catalog_snapshot(view.snapshot(), tenant, table)?;
    let observed_token = token(view.snapshot().column_get(token_key(tenant, table))?)?;
    let mut pages = cat.block_pages();
    let mut blocks = Vec::new();
    loop {
        let page = pages.next_page(1)?;
        if page.is_empty() {
            break;
        }
        if blocks.len() == budget.max_blocks {
            return Err(io::Error::other(crate::types::GenerationBudgetExceeded(
                "compact directory budget exceeded",
            )));
        }
        blocks.extend(page);
    }
    if blocks.iter().any(|b| b.block_id == block) {
        return Err(invalid("block ID reused"));
    }
    let Some((block_indexed, primary_columns, selected)) =
        select_compact_group(&blocks, cat.schema.version, min_blocks, &budget)
    else {
        return Ok(None);
    };
    let mut primary_positions = Vec::new();
    let mut primary_kinds = Vec::new();
    if block_indexed {
        for &col_id in &primary_columns {
            let pos = cat
                .schema
                .columns
                .iter()
                .position(|c| c.id == col_id)
                .ok_or_else(|| invalid("missing compact primary key column"))?;
            primary_positions.push(pos);
            primary_kinds.push(cat.schema.columns[pos].field.kind.clone());
        }
    }
    let mut observed = ObservedRows::new();
    let mut observed_unheaded = BTreeSet::new();
    let mut rows = Vec::new();
    let mut used = 0usize;
    for b in blocks.iter().filter(|b| selected.contains(&b.block_id)) {
        let mut columns = Vec::new();
        for (id, kind) in std::iter::once((format::ROW_ID_COLUMN, Kind::Uint64))
            .chain(std::iter::once((format::BEGIN_SEQ_COLUMN, Kind::Uint64)))
            .chain(
                cat.schema
                    .columns
                    .iter()
                    .map(|c| (c.id, c.field.kind.clone())),
            )
        {
            let reference = b
                .columns
                .iter()
                .find(|c| c.column_id == id)
                .ok_or_else(|| invalid("missing compact column"))?;
            let remaining = budget.max_bytes.checked_sub(used).ok_or_else(|| {
                io::Error::other(crate::types::GenerationBudgetExceeded(
                    "compact input budget exceeded",
                ))
            })?;
            if reference.bytes > remaining as u64 {
                return Err(io::Error::other(crate::types::GenerationBudgetExceeded(
                    "compact input budget exceeded",
                )));
            }
            let encoded = catalog::read_column(
                view.snapshot(),
                tenant,
                table,
                b.block_id,
                reference,
                remaining,
            )?;
            if encoded.len() < 32 {
                return Err(invalid("invalid compact column header"));
            }
            let uncompressed = u32::from_le_bytes(encoded[24..28].try_into().unwrap()) as usize;
            let cost = (b.rows as usize)
                .checked_mul(std::mem::size_of::<Cell>())
                .and_then(|n| uncompressed.checked_mul(2).and_then(|v| n.checked_add(v)))
                .and_then(|n| n.checked_add(encoded.len()))
                .ok_or_else(|| {
                    io::Error::other(crate::types::GenerationBudgetExceeded(
                        "compact input budget overflow",
                    ))
                })?;
            if cost > remaining {
                return Err(io::Error::other(crate::types::GenerationBudgetExceeded(
                    "compact input budget exceeded",
                )));
            }
            let values = format::decode_column_bounded(
                &kind,
                b.schema_version,
                &encoded,
                remaining - encoded.len(),
            )
            .map_err(|e| {
                if e.code == 1037 {
                    io::Error::other(crate::types::GenerationBudgetExceeded(
                        "compact decode budget exceeded",
                    ))
                } else {
                    invalid(e.message)
                }
            })?;
            if values.len() != b.rows as usize {
                return Err(invalid("compact row count mismatch"));
            }
            used += cost;
            columns.push(values);
        }
        for offset in 0..b.rows as usize {
            let (Cell::UInt(id), Cell::UInt(seq)) = (&columns[0][offset], &columns[1][offset])
            else {
                return Err(invalid("invalid compact row identity"));
            };
            let (id, seq) = (*id, *seq);
            let budget_error = || {
                io::Error::other(crate::types::GenerationBudgetExceeded(
                    "compact row metadata budget exceeded",
                ))
            };
            let remaining = budget
                .max_bytes
                .checked_sub(used)
                .ok_or_else(budget_error)?;
            let bounded = |key| {
                view.snapshot()
                    .column_get_bounded(key, remaining)
                    .map_err(|error| {
                        if error.kind() == io::ErrorKind::InvalidData
                            && error.to_string() == "column engine value exceeds read bound"
                        {
                            budget_error()
                        } else {
                            error
                        }
                    })
            };
            if block_indexed {
                if seq == 0 || seq > view.read_seq {
                    return Err(invalid("invalid compact block row sequence"));
                }
                if !matches!(
                    (b.min_row_id, b.max_row_id),
                    (Some(min), Some(max)) if min <= id && id <= max
                ) {
                    return Err(invalid("compact block row ID outside bounds"));
                }
                match bounded(head_key(tenant, table, id))? {
                    None => {
                        if bounded(format::row_position_key(tenant, table, id, seq))?.is_some() {
                            return Err(invalid("unexpected row position without head"));
                        }
                        if latest_visible_overlay(view, tenant, table, b.block_id, offset as u32)?
                            .is_some()
                        {
                            return Err(invalid("unexpected overlay without head"));
                        }
                        used = used
                            .checked_add(64)
                            .filter(|n| *n <= budget.max_bytes)
                            .ok_or_else(budget_error)?;
                        if observed.contains_key(&id) || !observed_unheaded.insert(id) {
                            return Err(invalid("duplicate compact row version"));
                        }
                        let row_cells: Vec<Cell> =
                            columns[2..].iter().map(|c| c[offset].clone()).collect();
                        let pk_values: Vec<Cell> = primary_positions
                            .iter()
                            .map(|&pos| row_cells[pos].clone())
                            .collect();
                        if pk_values.iter().any(|v| matches!(v, Cell::Null)) {
                            return Err(invalid("NULL primary key in compact block"));
                        }
                        let sort_key = format::sort_key(&primary_kinds, &pk_values)
                            .map_err(|e| invalid(e.message))?;
                        rows.push(HotRow {
                            row_id: id,
                            begin_seq: seq,
                            sort_key,
                            row: Some(row_cells),
                        });
                    }
                    Some(head_bytes) => {
                        let head: Head = decode(&head_bytes)?;
                        let metadata_cost = head_bytes
                            .len()
                            .checked_mul(3)
                            .and_then(|n| n.checked_add(128))
                            .ok_or_else(budget_error)?;
                        used = used
                            .checked_add(metadata_cost)
                            .filter(|n| *n <= budget.max_bytes)
                            .ok_or_else(budget_error)?;
                        if observed_unheaded.contains(&id) {
                            return Err(invalid("duplicate compact row version"));
                        }
                        if !head.deleted && head.begin_seq <= seq {
                            return Err(invalid("invalid head version for block-indexed row"));
                        }
                        let entry = observed
                            .entry(id)
                            .or_insert_with(|| (head_bytes.clone(), Vec::new()));
                        if entry.0 != head_bytes {
                            return Err(invalid("duplicate compact row version"));
                        }
                    }
                }
                continue;
            }
            let head_bytes = bounded(head_key(tenant, table, id))?
                .ok_or_else(|| invalid("missing compact row head"))?;
            let head: Head = decode(&head_bytes)?;
            let pos_bytes = bounded(format::row_position_key(tenant, table, id, seq))?
                .ok_or_else(|| invalid("missing compact row position"))?;
            let metadata_cost = head_bytes
                .len()
                .checked_add(pos_bytes.len())
                .and_then(|n| n.checked_mul(3))
                .and_then(|n| n.checked_add(128))
                .ok_or_else(budget_error)?;
            used = used
                .checked_add(metadata_cost)
                .filter(|n| *n <= budget.max_bytes)
                .ok_or_else(budget_error)?;
            let pos: Position = decode(&pos_bytes)?;
            let entry = observed
                .entry(id)
                .or_insert_with(|| (head_bytes.clone(), Vec::new()));
            if entry.0 != head_bytes || entry.1.iter().any(|(old, _)| *old == seq) {
                return Err(invalid("duplicate compact row version"));
            }
            entry.1.push((seq, pos_bytes));
            if !head.deleted
                && head.begin_seq == seq
                && pos
                    == (Position::Block {
                        block: b.block_id,
                        offset: offset as u32,
                    })
            {
                rows.push(HotRow {
                    row_id: id,
                    begin_seq: seq,
                    sort_key: head.sort_key,
                    row: Some(columns[2..].iter().map(|c| c[offset].clone()).collect()),
                });
            }
        }
    }
    let output = if rows.is_empty() {
        None
    } else {
        Some(encode_sealed_rows_with_index(
            view,
            block,
            &cat.schema,
            &mut rows,
            budget.max_bytes,
            block_indexed.then_some(primary_columns.as_slice()),
        )?)
    };
    Ok(Some(CompactCandidate {
        tenant,
        table,
        generation: cat.generation,
        schema: cat.schema,
        blocks,
        selected,
        block_indexed,
        observed_token,
        observed_unheaded,
        observed,
        rows,
        output,
    }))
}

pub(crate) fn publish_compact(
    tx: WriteTransaction,
    txn_id: u64,
    mut candidate: CompactCandidate,
) -> mvcc::CommitOutcome {
    let Some(next) = candidate.generation.checked_add(1) else {
        return mvcc::CommitOutcome::Rejected(invalid("layout generation exhausted"));
    };
    let generation = mvcc::Generation {
        scope: candidate.table,
        expected: candidate.generation,
        next,
    };
    mvcc::Publisher::publish_in(tx, txn_id, Some(generation), None, |tx, _| {
        for (&id, (head, positions)) in &candidate.observed {
            if tx
                .column_lock(head_key(candidate.tenant, candidate.table, id))?
                .as_ref()
                != Some(head)
            {
                return Err(invalid("compact row changed"));
            }
            for (seq, position) in positions {
                if tx
                    .column_get(format::row_position_key(
                        candidate.tenant,
                        candidate.table,
                        id,
                        *seq,
                    ))?
                    .as_ref()
                    != Some(position)
                {
                    return Err(invalid("compact position changed"));
                }
            }
        }
        if candidate.block_indexed {
            let current_token =
                token(tx.column_lock(token_key(candidate.tenant, candidate.table))?)?;
            if current_token != candidate.observed_token {
                for &id in &candidate.observed_unheaded {
                    if tx
                        .column_get(head_key(candidate.tenant, candidate.table, id))?
                        .is_some()
                    {
                        return Err(invalid("compact row changed"));
                    }
                }
            }
        }
        if let Some((meta, locations, _)) = &candidate.output {
            catalog::mark_object_block(tx, candidate.tenant, candidate.table, meta.block_id)?;
            for (id, location) in locations {
                let key = format::column_key(candidate.tenant, candidate.table, meta.block_id, *id);
                if tx.column_lock(&key)?.is_some() {
                    return Err(invalid("block payload ID reused"));
                }
                tx.column_put(key, location)?;
            }
        }
        for (&id, (head, _)) in &candidate.observed {
            let mut head: Head = decode(head)?;
            head.blocks
                .retain(|p| !candidate.selected.contains(&p.block));
            tx.column_put(
                head_key(candidate.tenant, candidate.table, id),
                encode(&head)?,
            )?;
        }
        if !candidate.block_indexed
            && let Some((meta, _, _)) = &candidate.output
        {
            for (offset, row) in candidate.rows.iter().enumerate() {
                let key = head_key(candidate.tenant, candidate.table, row.row_id);
                let mut head: Head = decode(
                    &tx.column_get(&key)?
                        .ok_or_else(|| invalid("missing compact row head"))?,
                )?;
                let offset = u32::try_from(offset).map_err(|e| invalid(e.to_string()))?;
                head.blocks.push(BlockPosition {
                    block: meta.block_id,
                    offset,
                    begin_seq: row.begin_seq,
                });
                tx.column_put(key, encode(&head)?)?;
                let position_key = format::row_position_key(
                    candidate.tenant,
                    candidate.table,
                    row.row_id,
                    row.begin_seq,
                );
                let previous: Position = decode(
                    &tx.column_get(position_key)?
                        .ok_or_else(|| invalid("missing compact row position"))?,
                )?;
                stage_position_move(
                    tx,
                    candidate.tenant,
                    candidate.table,
                    row.row_id,
                    row.begin_seq,
                    next,
                    previous,
                    Position::Block {
                        block: meta.block_id,
                        offset,
                    },
                )?;
            }
        }
        candidate
            .blocks
            .retain(|b| !candidate.selected.contains(&b.block_id));
        if let Some((meta, _, _)) = candidate.output.take() {
            candidate.blocks.push(meta);
        }
        catalog::publish(
            tx,
            candidate.tenant,
            candidate.table,
            candidate.generation,
            &candidate.schema,
            &candidate.blocks,
        )
    })
}

pub(crate) fn try_compact_table(
    db: &crate::kv::Database,
    tenant: u64,
    table: u64,
    min_blocks: usize,
    budget: SealBudget,
) -> Result<Option<mvcc::CommitOutcome>> {
    let view = mvcc::ReadView::from_snapshot(db.begin_read()?)?;
    let cat = catalog::catalog_snapshot(view.snapshot(), tenant, table)?;
    if min_blocks < 2
        || budget.max_rows == 0
        || budget.max_bytes == 0
        || budget.max_blocks < min_blocks
    {
        return Err(invalid("invalid compact budget"));
    }
    if cat.block_count < min_blocks as u64 || cat.block_count > budget.max_blocks as u64 {
        return Ok(None);
    }
    // Avoid durably reserving identities on every poll when no bounded group fits.
    let mut pages = cat.block_pages();
    let mut groups: BTreeMap<CompactGroupKey, CompactGroupAcc> = BTreeMap::new();
    let mut ready = false;
    loop {
        let page = pages.next_page(1)?;
        let Some(meta) = page.into_iter().next() else {
            break;
        };
        if meta.schema_version != cat.schema.version {
            continue;
        }
        let Some(mem) = compact_block_memory_estimate(&meta) else {
            continue;
        };
        let entry = groups
            .entry((meta.block_indexed, meta.primary_columns))
            .or_default();
        let Some(next_rows) = entry.rows.checked_add(meta.rows as usize) else {
            continue;
        };
        let Some(next_bytes) = entry
            .bytes
            .checked_add(usize::try_from(meta.encoded_bytes).unwrap_or(usize::MAX))
        else {
            continue;
        };
        let Some(next_mem) = entry.mem.checked_add(mem) else {
            continue;
        };
        if next_rows <= budget.max_rows
            && next_bytes <= budget.max_bytes / 2
            && next_mem <= budget.max_bytes
        {
            entry.count += 1;
            entry.rows = next_rows;
            entry.bytes = next_bytes;
            entry.mem = next_mem;
            if entry.count >= min_blocks {
                ready = true;
                break;
            }
        }
    }
    if !ready {
        return Ok(None);
    }
    let Some(reservation) = db.try_begin_write()? else {
        return Ok(None);
    };
    let reserve = |kind| {
        crate::object_ids::reserve_column_ids_in(&reservation, kind, 1)
            .map(|ids| *ids.start())
            .map_err(|e| io::Error::other(ReservationFailure(e.message)))
    };
    let block = reserve(crate::object_ids::ColumnIdKind::Block)?;
    let txn = reserve(crate::object_ids::ColumnIdKind::Transaction)?;
    drop(reservation);
    let Some(candidate) = prepare_compact(&view, tenant, table, block, min_blocks, budget)? else {
        return Ok(None);
    };
    drop(view);
    let Some(tx) = db.try_begin_write()? else {
        return Ok(None);
    };
    Ok(Some(publish_compact(tx, txn, candidate)))
}

/// Locate the newest version visible in this snapshot, including tombstones.
/// Uses the descending-sequence RowPosition index and examines at most one
/// record, plus block-indexed blocks whose row_id range covers this row.
pub(crate) fn visible_version(
    view: &mvcc::ReadView<'_>,
    tenant: u64,
    table: u64,
    row_id: u64,
    max_bytes: usize,
) -> Result<Option<u64>> {
    let pos = latest_visible_position(view, tenant, table, row_id, max_bytes)?;
    let block = locate_block_indexed_row(view, tenant, table, row_id, None, max_bytes)?;
    match (pos, block) {
        (Some((pos_seq, pos_val)), Some((meta, offset, blk_seq))) => {
            if pos_seq == blk_seq
                && pos_val
                    != (Position::Block {
                        block: meta.block_id,
                        offset,
                    })
            {
                return Err(invalid("block row position mismatch"));
            }
            Ok(Some(pos_seq.max(blk_seq)))
        }
        (Some((pos_seq, _)), None) => Ok(Some(pos_seq)),
        (None, Some((_, _, blk_seq))) => Ok(Some(blk_seq)),
        (None, None) => Ok(None),
    }
}

/// Fetch a specific logical row version through its snapshot-local location.
pub(crate) fn read_version(
    view: &mvcc::ReadView<'_>,
    tenant: u64,
    table: u64,
    row_id: u64,
    seq: u64,
    budget: usize,
) -> Result<Option<Row>> {
    read_version_projected(view, tenant, table, row_id, seq, budget, None)
}

#[cfg(test)]
thread_local! {
    pub(crate) static POINT_COLUMN_TRACE: std::cell::RefCell<Vec<u32>> = const { std::cell::RefCell::new(Vec::new()) };
}

pub(crate) fn read_version_projected(
    view: &mvcc::ReadView<'_>,
    tenant: u64,
    table: u64,
    row_id: u64,
    seq: u64,
    budget: usize,
    projection: Option<&[bool]>,
) -> Result<Option<Row>> {
    read_version_projected_at(view, tenant, table, row_id, seq, budget, projection, None)
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn read_version_projected_named(
    view: &mvcc::ReadView<'_>,
    tenant: u64,
    table: u64,
    snapshot: u64,
    row_id: u64,
    seq: Option<u64>,
    budget: usize,
    projection: Option<&[bool]>,
) -> Result<Option<Row>> {
    let (read_seq, cat) = catalog::load_pinned_catalog(view.snapshot(), tenant, table, snapshot)?;
    let mut private = None;
    catalog::visit_frozen_snapshot(
        view.snapshot(),
        tenant,
        table,
        snapshot,
        |row| {
            if row.row_id == row_id {
                private = Some(row.row);
            }
            Ok(())
        },
        |_| Ok(()),
    )?;
    if let Some(row) = private {
        if let Some(ref row) = row {
            if row.len() != cat.schema.columns.len() {
                return Err(invalid("invalid frozen row width"));
            }
            if serde_json::to_vec(row)
                .map_err(|e| invalid(e.to_string()))?
                .len()
                > budget
            {
                return Err(io::Error::other(crate::types::GenerationBudgetExceeded(
                    "row read budget exceeded",
                )));
            }
        }
        return Ok(row.map(|mut row| {
            if let Some(projection) = projection {
                for (index, cell) in row.iter_mut().enumerate() {
                    if !projection.get(index).copied().unwrap_or(true) {
                        *cell = Cell::Null;
                    }
                }
            }
            row
        }));
    }
    let seq = seq.ok_or_else(|| invalid("missing committed row sequence"))?;
    read_version_projected_at(
        view,
        tenant,
        table,
        row_id,
        seq,
        budget,
        projection,
        Some((read_seq, &cat)),
    )
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn read_version_projected_at(
    view: &mvcc::ReadView<'_>,
    tenant: u64,
    table: u64,
    row_id: u64,
    seq: u64,
    budget: usize,
    projection: Option<&[bool]>,
    historical: Option<(u64, &catalog::CatalogSnapshot<'_>)>,
) -> Result<Option<Row>> {
    if seq > view.read_seq {
        return Err(invalid("row version not visible to view"));
    }
    if historical.is_some_and(|(read_seq, _)| seq > read_seq || read_seq > view.read_seq) {
        return Err(invalid("row version not visible to historical view"));
    }
    let pos = if let Some((_, cat)) = historical {
        position_at(view, tenant, table, row_id, seq, cat.generation)?
    } else {
        view.snapshot()
            .column_get(format::row_position_key(tenant, table, row_id, seq))?
            .map(|bytes| decode::<Position>(&bytes))
            .transpose()?
    };
    let pos = match pos {
        Some(Position::Hot { key }) => {
            let mut row = read_hot_key(view, tenant, table, row_id, seq, key, budget)?
                .0
                .row;
            if historical.is_some()
                && let (Some(row), Some(projection)) = (&mut row, projection)
            {
                for (index, cell) in row.iter_mut().enumerate() {
                    if !projection.get(index).copied().unwrap_or(true) {
                        *cell = Cell::Null;
                    }
                }
            }
            return Ok(row);
        }
        other => other,
    };
    let owned_catalog;
    let cat = if let Some((_, cat)) = historical {
        cat
    } else {
        owned_catalog = catalog::catalog_snapshot(view.snapshot(), tenant, table)?;
        &owned_catalog
    };
    let (meta, offset) = if let Some(pos) = pos {
        match pos {
            Position::Hot { .. } => unreachable!(),
            Position::Block { block, offset } => {
                let meta = cat.block_by_id(block)?;
                (meta, offset)
            }
        }
    } else {
        let Some((meta, offset, _)) =
            locate_block_indexed_row_in(view, tenant, table, row_id, Some(seq), budget, cat)?
        else {
            return Err(invalid("missing row position"));
        };
        (meta, offset)
    };
    let block = meta.block_id;
    if offset >= meta.rows || meta.schema_version != cat.schema.version {
        return Err(invalid("invalid row block offset or schema"));
    }
    let mut consumed = 0usize;
    let mut load = |id, kind: &Kind| -> Result<Cell> {
        let r = meta
            .columns
            .iter()
            .find(|r| r.column_id == id)
            .ok_or_else(|| invalid("missing row column"))?;
        let remaining = budget.checked_sub(consumed).ok_or_else(|| {
            io::Error::other(crate::types::GenerationBudgetExceeded(
                "row read budget exceeded",
            ))
        })?;
        if r.bytes > remaining as u64 {
            return Err(io::Error::other(crate::types::GenerationBudgetExceeded(
                "row read budget exceeded",
            )));
        }
        let bytes = catalog::read_column(view.snapshot(), tenant, table, block, r, remaining)?;
        #[cfg(test)]
        POINT_COLUMN_TRACE.with(|trace| trace.borrow_mut().push(id));
        consumed = consumed.checked_add(bytes.len()).ok_or_else(|| {
            io::Error::other(crate::types::GenerationBudgetExceeded(
                "row read budget overflow",
            ))
        })?;
        let value = format::decode_column_cell_at(
            kind,
            meta.schema_version,
            &bytes,
            meta.rows,
            offset,
            budget.saturating_sub(consumed),
        )
        .map_err(|e| {
            if e.code == 1037 {
                io::Error::other(crate::types::GenerationBudgetExceeded(
                    "row decode budget exceeded",
                ))
            } else {
                invalid(e.message)
            }
        })?;
        Ok(value)
    };
    if load(format::ROW_ID_COLUMN, &Kind::Uint64)? != Cell::UInt(row_id)
        || load(format::BEGIN_SEQ_COLUMN, &Kind::Uint64)? != Cell::UInt(seq)
    {
        return Err(invalid("row block identity mismatch"));
    }
    let mut result = Vec::new();
    for (i, col) in cat.schema.columns.iter().enumerate() {
        result.push(
            if projection.is_none_or(|p| p.get(i).copied().unwrap_or(true)) {
                load(col.id, &col.field.kind)?
            } else {
                Cell::Null
            },
        );
    }
    Ok(Some(result))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::kv::Database;
    use crate::types::{Field, Schema};
    use std::sync::atomic::AtomicBool;

    #[test]
    fn hot_binary_all_cells_legacy_and_corruption() {
        let row = HotRow {
            row_id: 12,
            begin_seq: 42,
            sort_key: vec![0, 255],
            row: Some(vec![
                Cell::Null,
                Cell::Int(-7),
                Cell::UInt(u64::MAX),
                Cell::Float(-1.25),
                Cell::Decimal("-12.30".into()),
                Cell::Date("2026-11-27".into()),
                Cell::DateTime("2026-11-27 12:34:56".into()),
                Cell::Timestamp("2026-11-27 12:34:56".into()),
                Cell::Time(-5),
                Cell::Json("{}".into()),
                Cell::Text("你好".into()),
                Cell::Binary(vec![0, 255]),
                Cell::Vector(vec![1.0, -2.0]),
                Cell::Vector64(vec![3.0, -4.0]),
            ]),
        };
        let bytes = encode_hot(&row).unwrap();
        assert_eq!(decode_hot(&bytes).unwrap(), row);
        assert_eq!(decode_hot(&encode(&row).unwrap()).unwrap(), row);
        let mut tampered = bytes.clone();
        *tampered.last_mut().unwrap() ^= 1;
        assert!(decode_hot(&tampered).is_err());
        let mut bad_header = bytes.clone();
        bad_header[4] = 3;
        assert!(decode_hot(&bad_header).is_err());
        let mut truncated = bytes[..bytes.len() - 1].to_vec();
        let crc = crc32fast::hash(&truncated[10..]);
        truncated[6..10].copy_from_slice(&crc.to_le_bytes());
        assert!(decode_hot(&truncated).is_err());
        let tombstone = HotRow { row: None, ..row };
        assert_eq!(
            decode_hot(&encode_hot(&tombstone).unwrap()).unwrap(),
            tombstone
        );
    }

    #[test]
    fn w4_p1b1_hot_stream_reads_legacy_mlay_with_index_and_fallback() {
        let dir = path("p1b1-legacy-hot");
        {
            let db = Database::builder().create(&dir).unwrap();
            let publisher = mvcc::Publisher::open(&db).unwrap();
            let (_, cat) = schema();
            committed(publisher.publish(1, None, None, |tx, _| catalog::create(tx, 1, 2, &cat)));
            let seq = put(&db, 2, 11, None, 9, Some(90));
            let view = publisher.read_view().unwrap();
            let hot = hot_row(&view, 1, 2, 11, seq).unwrap();
            let change_token = token(view.snapshot().column_get(token_key(1, 2)).unwrap()).unwrap();
            drop(view);
            let tx = db.begin_write().unwrap();
            tx.column_put(
                format::row_key(1, 2, &hot.sort_key, 11, seq),
                encode(&hot).unwrap(),
            )
            .unwrap();
            tx.column_delete(meta_key(1, 2, format::TABLE_HOT_INDEX_MARKER, &[]))
                .unwrap();
            tx.commit().unwrap();
            for indexed in [false, true] {
                if indexed {
                    let tx = db.begin_write().unwrap();
                    tx.column_put(hot_index_key(1, 2, 11), seq.to_be_bytes())
                        .unwrap();
                    tx.column_put(
                        meta_key(1, 2, format::TABLE_HOT_INDEX_MARKER, &[]),
                        change_token.to_be_bytes(),
                    )
                    .unwrap();
                    tx.commit().unwrap();
                }
                let view = publisher.read_view().unwrap();
                let budget = crate::batch::lease::Budget::new(1_000_000);
                let cancel = AtomicBool::new(false);
                let mut actual = Vec::new();
                visit_hot_rows(&view, 1, 2, &budget, &cancel, |row, bytes| {
                    assert_eq!(bytes, encode(&hot).unwrap().len());
                    actual.push(row.clone());
                    Ok(true)
                })
                .unwrap();
                assert_eq!(actual, vec![hot.row.clone().unwrap()]);
                assert_eq!(budget.used(), 0);
            }
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn rocks_seal_object_version_obeys_database_gate() {
        for version in [84, 85] {
            let dir = path("seal-format");
            {
                let db = Database::builder().create(&dir).unwrap();
                let publisher = mvcc::Publisher::open(&db).unwrap();
                let (_, cat) = schema();
                committed(publisher.publish(1, None, None, |tx, _| {
                    tx.open_table(crate::storage::FORMAT)?
                        .insert("version", version)?;
                    catalog::create(tx, 1, 2, &cat)
                }));
                let seq = put(&db, 2, 1, None, 1, Some(10));
                let view = publisher.read_view().unwrap();
                let candidate = prepare_seal(
                    &view,
                    1,
                    2,
                    10,
                    &[0],
                    &[(1, seq)],
                    SealBudget {
                        max_rows: 10,
                        max_bytes: 65536,
                        max_blocks: 10,
                    },
                )
                .unwrap();
                let bytes = std::fs::read(
                    view.snapshot()
                        .column_object_root()
                        .unwrap()
                        .join("000000000000000a.mobj"),
                )
                .unwrap();
                assert_eq!(&bytes[4..6], if version == 84 { &[1, 0] } else { &[2, 0] });
                drop(candidate);
            }
            std::fs::remove_dir_all(dir).unwrap();
        }
    }

    #[test]
    fn rocks_gc_protects_unbound_snapshot_roots_and_pending_seals() {
        use crate::kv::ReadableDatabase;
        let dir = path("gc-protection");
        {
            let db = Database::builder().create(&dir).unwrap();
            let publisher = mvcc::Publisher::open(&db).unwrap();
            let (_, cat) = schema();
            committed(publisher.publish(1, None, None, |tx, _| catalog::create(tx, 1, 2, &cat)));
            let a = put(&db, 2, 1, None, 1, Some(10));
            let b = put(&db, 3, 2, None, 2, Some(20));
            let c = put(&db, 4, 3, None, 3, Some(30));
            for (id, row, seq, txn) in [(10, 1, a, 5), (20, 2, b, 6)] {
                let view = publisher.read_view().unwrap();
                let candidate = prepare_seal(
                    &view,
                    1,
                    2,
                    id,
                    &[0],
                    &[(row, seq)],
                    SealBudget {
                        max_rows: 10,
                        max_bytes: 65536,
                        max_blocks: 10,
                    },
                )
                .unwrap();
                drop(view);
                committed(publish_seal(db.begin_write().unwrap(), txn, 99, candidate));
            }
            let unbound = db.begin_read().unwrap();
            put(&db, 7, 1, Some(a), 1, None);
            let view = publisher.read_view().unwrap();
            let directory = catalog::catalog_snapshot(view.snapshot(), 1, 2).unwrap();
            let generation = directory.generation;
            let cat = directory.schema.clone();
            let mut blocks = directory.block_pages().next_page(10).unwrap();
            blocks.retain(|block| block.block_id != 10);
            drop(view);
            committed(publisher.publish(8, None, None, |tx, _| {
                catalog::publish(tx, 1, 2, generation, &cat, &blocks)
            }));
            let view = publisher.read_view().unwrap();
            let pending = prepare_seal(
                &view,
                1,
                2,
                30,
                &[0],
                &[(3, c)],
                SealBudget {
                    max_rows: 10,
                    max_bytes: 65536,
                    max_blocks: 10,
                },
            )
            .unwrap();
            let root = view.snapshot().column_object_root().unwrap().to_path_buf();
            let objects = super::super::column_objects::ColumnObjects::open(&root).unwrap();
            let orphan = format::encode_column(&Kind::Int, 1, &[Cell::Int(1)])
                .unwrap()
                .bytes;
            objects.persist(40, &[(40, 2, &orphan)], 4096).unwrap();
            std::fs::write(root.join("other.tmp"), b"keep").unwrap();
            drop(view);
            assert_eq!(
                catalog::try_reclaim_unreachable_objects(&db)
                    .unwrap_err()
                    .kind(),
                io::ErrorKind::WouldBlock
            );
            let old = mvcc::ReadView::borrow_snapshot(&unbound).unwrap();
            assert_eq!(rows(&old, &schema().0).len(), 3);
            drop(old);
            drop(unbound);
            let tx = db.begin_write().unwrap();
            catalog::retain(
                &tx,
                1,
                2,
                "hold",
                catalog::RetentionRoot {
                    kind: catalog::RootKind::NamedSnapshot,
                    read_seq: 0,
                },
            )
            .unwrap();
            tx.commit().unwrap();
            assert_eq!(
                catalog::try_reclaim_unreachable_objects(&db)
                    .unwrap_err()
                    .kind(),
                io::ErrorKind::WouldBlock
            );
            let tx = db.begin_write().unwrap();
            catalog::release(&tx, 1, 2, catalog::RootKind::NamedSnapshot, "hold").unwrap();
            tx.commit().unwrap();
            // A damaged object marker must not make a live MREF appear inline.
            let marker = meta_key(1, 2, 8, &20u64.to_be_bytes());
            let tx = db.begin_write().unwrap();
            tx.column_delete(&marker).unwrap();
            tx.commit().unwrap();
            assert!(catalog::try_reclaim_unreachable_objects(&db).is_err());
            assert!(root.join("0000000000000028.mobj").exists());
            let tx = db.begin_write().unwrap();
            tx.column_put(&marker, [1]).unwrap();
            tx.commit().unwrap();
            db.fail_next_column_gc_sync();
            assert!(catalog::try_reclaim_unreachable_objects(&db).is_err());
            assert!(root.join("0000000000000028.mobj").exists());
            assert_eq!(catalog::try_reclaim_unreachable_objects(&db).unwrap(), 2);
            assert!(!root.join("000000000000000a.mobj").exists());
            assert!(!root.join("0000000000000028.mobj").exists());
            assert!(root.join("0000000000000014.mobj").exists());
            assert!(root.join("000000000000001e.mobj").exists());
            assert!(root.join("other.tmp").exists());
            drop(pending);
            assert_eq!(catalog::try_reclaim_unreachable_objects(&db).unwrap(), 1);
        }
        {
            let db = Database::builder().open(&dir).unwrap();
            let publisher = mvcc::Publisher::open(&db).unwrap();
            let view = publisher.read_view().unwrap();
            assert_eq!(rows(&view, &schema().0).len(), 2);
            catalog::inspect_table(view.snapshot(), 1, 2, 10, 65536).unwrap();
            drop(view);
            put(&db, 9, 4, None, 4, Some(40));
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn rocks_legacy_table_without_hot_marker_remains_readable_after_reopen() {
        let dir = path("legacy-hot-index");
        {
            let db = Database::builder().create(&dir).unwrap();
            let publisher = mvcc::Publisher::open(&db).unwrap();
            let (_, cat) = schema();
            committed(publisher.publish(1, None, None, |tx, _| {
                catalog::create(tx, 1, 2, &cat)?;
                tx.column_delete(meta_key(1, 2, format::TABLE_HOT_INDEX_MARKER, &[]))
            }));
            put(&db, 2, 1, None, 1, Some(10));
            let view = publisher.read_view().unwrap();
            assert_eq!(
                rows(&view, &schema().0),
                vec![vec![Cell::Int(1), Cell::Int(10)]]
            );
        }
        {
            let db = Database::builder().open(&dir).unwrap();
            let publisher = mvcc::Publisher::open(&db).unwrap();
            let view = publisher.read_view().unwrap();
            assert_eq!(
                rows(&view, &schema().0),
                vec![vec![Cell::Int(1), Cell::Int(10)]]
            );
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn rocks_old_writer_invalidates_hot_index_and_scans_history() {
        let dir = path("old-writer-index");
        {
            let db = Database::builder().create(&dir).unwrap();
            let publisher = mvcc::Publisher::open(&db).unwrap();
            let (_, cat) = schema();
            committed(publisher.publish(1, None, None, |tx, _| catalog::create(tx, 1, 2, &cat)));
            put(&db, 2, 1, None, 1, Some(10));
            let marker = meta_key(1, 2, format::TABLE_HOT_INDEX_MARKER, &[]);
            committed(publisher.publish(3, None, None, |tx, seq| {
                let old_marker = tx.column_get(&marker)?.unwrap();
                commit_row(
                    tx,
                    1,
                    2,
                    Some(7),
                    seq,
                    RowMutation {
                        row_id: 2,
                        expected: None,
                        sort_key: key(2),
                        row: Some(vec![Cell::Int(2), Cell::Int(20)]),
                    },
                )?;
                tx.column_delete(hot_index_key(1, 2, 2))?;
                tx.column_put(&marker, old_marker)
            }));
            put(&db, 4, 3, None, 3, Some(30));
            let view = publisher.read_view().unwrap();
            assert_eq!(rows(&view, &schema().0).len(), 3);
            assert_eq!(scan_inputs(&view, 1, 2, 10, 65536).unwrap().deltas.len(), 3);
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn rocks_object_root_selects_new_and_existing_legacy_on_reopen() {
        for legacy in [false, true] {
            let dir = path(if legacy { "root-legacy" } else { "root-new" });
            std::fs::create_dir_all(&dir).unwrap();
            let db_path = dir.join("mors.rocks");
            {
                let db = Database::builder().create(&db_path).unwrap();
                if legacy {
                    std::fs::create_dir(db_path.join("column-objects")).unwrap();
                }
                drop(db);
            }
            let expected = if legacy {
                db_path.join("column-objects")
            } else {
                dir.join("column-objects")
            };
            for _ in 0..2 {
                let db = Database::builder().open(&db_path).unwrap();
                let view = mvcc::Publisher::open(&db).unwrap().read_view().unwrap();
                assert_eq!(
                    view.snapshot().create_column_object_root().unwrap(),
                    expected
                );
            }
            std::fs::remove_dir_all(dir).unwrap();
        }
    }

    #[test]
    fn rocks_cold_positions_do_not_consume_hot_scan_budget() {
        let dir = path("cold-budget");
        {
            let db = Database::builder().create(&dir).unwrap();
            let publisher = mvcc::Publisher::open(&db).unwrap();
            let (_, cat) = schema();
            committed(publisher.publish(1, None, None, |tx, _| catalog::create(tx, 1, 2, &cat)));
            let seq = committed(publisher.publish(2, None, None, |tx, seq| {
                for id in 1..=512 {
                    commit_row(
                        tx,
                        1,
                        2,
                        Some(7),
                        seq,
                        RowMutation {
                            row_id: id,
                            expected: None,
                            sort_key: key(id as i64),
                            row: Some(vec![Cell::Int(id as i64), Cell::Int(100)]),
                        },
                    )?;
                }
                Ok(())
            }));
            let old = publisher.read_view().unwrap();
            for block in 0..8 {
                let ids: Vec<_> = (1 + block * 64..=64 + block * 64)
                    .map(|id| (id, seq))
                    .collect();
                let current = publisher.read_view().unwrap();
                let candidate = prepare_seal(
                    &current,
                    1,
                    2,
                    10 + block,
                    &[0],
                    &ids,
                    SealBudget {
                        max_rows: 64,
                        max_bytes: 8_000_000,
                        max_blocks: 10,
                    },
                )
                .unwrap();
                committed(publish_seal(
                    db.begin_write().unwrap(),
                    3 + block,
                    99,
                    candidate,
                ));
            }
            let view = publisher.read_view().unwrap();
            assert!(scan_inputs(&old, 1, 2, 1, 10000).is_err());
            assert!(
                scan_inputs(&view, 1, 2, 1, 10000)
                    .unwrap()
                    .deltas
                    .is_empty()
            );
            let prefix = format::table_prefix(format::KeyKind::RowPosition, 1, 2);
            assert_eq!(page_all(&view, &prefix, 600, 1_000_000).unwrap().len(), 512);
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn rocks_seal_rejects_selected_row_deleted_after_preparation() {
        let dir = path("seal-delete-conflict");
        {
            let db = Database::builder().create(&dir).unwrap();
            let publisher = mvcc::Publisher::open(&db).unwrap();
            let (_, cat) = schema();
            committed(publisher.publish(1, None, None, |tx, _| catalog::create(tx, 1, 2, &cat)));
            let seq = put(&db, 2, 1, None, 1, Some(10));
            let old = publisher.read_view().unwrap();
            let candidate = prepare_seal(
                &old,
                1,
                2,
                10,
                &[0],
                &[(1, seq)],
                SealBudget {
                    max_rows: 1,
                    max_bytes: 65536,
                    max_blocks: 10,
                },
            )
            .unwrap();
            put(&db, 3, 1, Some(seq), 1, None);
            assert!(matches!(
                publish_seal(db.begin_write().unwrap(), 4, 99, candidate),
                mvcc::CommitOutcome::Rejected(_)
            ));
            let current = publisher.read_view().unwrap();
            assert!(rows(&current, &schema().0).is_empty());
            assert_eq!(
                rows(&old, &schema().0),
                vec![vec![Cell::Int(1), Cell::Int(10)]]
            );
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn w4_p1f1_rocks_hot_candidate_pages_exclude_deleted_and_historical_versions() {
        let dir = path("hot-candidate-pages");
        {
            let db = Database::builder().create(&dir).unwrap();
            let publisher = mvcc::Publisher::open(&db).unwrap();
            let (_, cat) = schema();
            committed(publisher.publish(1, None, None, |tx, _| catalog::create(tx, 1, 2, &cat)));
            let first = put(&db, 2, 1, None, 1, Some(10));
            let deleted = put(&db, 3, 2, None, 2, Some(20));
            let last = put(&db, 4, 3, None, 3, Some(30));
            let updated = put(&db, 5, 1, Some(first), 1, Some(11));
            put(&db, 6, 2, Some(deleted), 2, None);
            for legacy in [false, true] {
                if legacy {
                    let tx = db.begin_write().unwrap();
                    tx.column_delete(meta_key(1, 2, format::TABLE_HOT_INDEX_MARKER, &[]))
                        .unwrap();
                    tx.commit().unwrap();
                }
                let view = publisher.read_view().unwrap();
                let first_size = hot_row_with_bytes(&view, 1, 2, 1, updated).unwrap().1;
                let last_size = hot_row_with_bytes(&view, 1, 2, 3, last).unwrap().1;
                let consumed = std::cell::Cell::new(0);
                let first_page = select_hot_candidates_observed(
                    &view,
                    1,
                    2,
                    None,
                    1024,
                    first_size.max(last_size),
                    Some(&consumed),
                )
                .unwrap();
                assert_eq!(first_page.rows, vec![(1, updated)]);
                assert_eq!(consumed.get(), (first_size + last_size) as u64);
                let second_page = select_hot_candidates_observed(
                    &view,
                    1,
                    2,
                    first_page.next.as_deref(),
                    1024,
                    first_size.max(last_size),
                    Some(&consumed),
                )
                .unwrap();
                assert_eq!(second_page.rows, vec![(3, last)]);
                assert_eq!(consumed.get(), (first_size + 2 * last_size) as u64);
                let mut cursor = None;
                let mut found = Vec::new();
                loop {
                    let page =
                        select_hot_candidates(&view, 1, 2, cursor.as_deref(), 1, 65536).unwrap();
                    found.extend(page.rows);
                    cursor = page.next;
                    if cursor.is_none() {
                        break;
                    }
                }
                assert_eq!(found, vec![(1, updated), (3, last)]);
            }
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    fn compact_budget() -> SealBudget {
        SealBudget {
            max_rows: 100,
            max_bytes: 1024 * 1024,
            max_blocks: 100,
        }
    }
    fn make_small_blocks(db: &Database, publisher: &mvcc::Publisher<'_>) -> Vec<u64> {
        let mut seqs = Vec::new();
        for id in 1..=3 {
            let seq = put(db, 10 + id, id, None, id as i64, Some(id as i64 * 10));
            seqs.push(seq);
            let view = publisher.read_view().unwrap();
            let candidate =
                prepare_seal(&view, 1, 2, 20 + id, &[0], &[(id, seq)], compact_budget()).unwrap();
            drop(view);
            committed(publish_seal(
                db.begin_write().unwrap(),
                20 + id,
                2,
                candidate,
            ));
        }
        seqs
    }
    #[test]
    fn legacy_named_root_allows_seal_and_compact() {
        for version in 84..=87 {
            let dir = path(&format!("legacy-root-moves-{version}"));
            {
                let db = Database::builder().create(&dir).unwrap();
                let publisher = mvcc::Publisher::open(&db).unwrap();
                let tx = db.begin_write().unwrap();
                tx.open_table(crate::storage::FORMAT)
                    .unwrap()
                    .insert("version", version)
                    .unwrap();
                tx.commit().unwrap();
                let (_, cat) = schema();
                committed(
                    publisher.publish(1, None, None, |tx, _| catalog::create(tx, 1, 2, &cat)),
                );
                make_small_blocks(&db, &publisher);
                let seq = put(&db, 32, 5, None, 5, Some(50));
                let tx = db.begin_write().unwrap();
                assert_eq!(
                    tx.open_table(crate::storage::FORMAT)
                        .unwrap()
                        .get("version")
                        .unwrap()
                        .unwrap()
                        .value(),
                    version
                );
                catalog::retain(
                    &tx,
                    1,
                    2,
                    "legacy",
                    catalog::RetentionRoot {
                        kind: catalog::RootKind::NamedSnapshot,
                        read_seq: 0,
                    },
                )
                .unwrap();
                tx.commit().unwrap();
                let view = publisher.read_view().unwrap();
                let candidate =
                    prepare_seal(&view, 1, 2, 50, &[0], &[(5, seq)], compact_budget()).unwrap();
                drop(view);
                committed(publish_seal(db.begin_write().unwrap(), 51, 2, candidate));
                let view = publisher.read_view().unwrap();
                let candidate = prepare_compact(&view, 1, 2, 52, 2, compact_budget())
                    .unwrap()
                    .unwrap();
                drop(view);
                committed(publish_compact(db.begin_write().unwrap(), 53, candidate));
                let tx = db.begin_read().unwrap();
                assert_eq!(
                    tx.open_table(crate::storage::FORMAT)
                        .unwrap()
                        .get("version")
                        .unwrap()
                        .unwrap()
                        .value(),
                    version
                );
            }
            std::fs::remove_dir_all(dir).unwrap();
        }
    }
    #[test]
    fn point_directory_get_is_constant_for_cold_blocks() {
        let dir = path("point-directory-get");
        {
            let db = Database::builder().create(&dir).unwrap();
            let publisher = mvcc::Publisher::open(&db).unwrap();
            let (_, cat) = schema();
            committed(publisher.publish(1, None, None, |tx, _| catalog::create(tx, 1, 2, &cat)));
            let seqs = make_small_blocks(&db, &publisher);
            let hot = put(&db, 30, 4, None, 4, Some(40));
            let view = publisher.read_view().unwrap();
            let directory = catalog::catalog_snapshot(view.snapshot(), 1, 2).unwrap();
            catalog::BLOCK_READ_TRACE.with(|trace| trace.set((0, 0)));
            let mut pages = directory.block_pages();
            loop {
                if pages
                    .next_page(1)
                    .unwrap()
                    .into_iter()
                    .next()
                    .unwrap()
                    .block_id
                    == 23
                {
                    break;
                }
            }
            assert_eq!(catalog::BLOCK_READ_TRACE.with(|trace| trace.get()), (0, 3));
            for id in [1, 3] {
                catalog::BLOCK_READ_TRACE.with(|trace| trace.set((0, 0)));
                POINT_COLUMN_TRACE.with(|trace| trace.borrow_mut().clear());
                let (row, seq) = lookup(&view, 1, 2, 7, &key(id), 20, 65536)
                    .unwrap()
                    .unwrap();
                assert_eq!(row, id as u64);
                assert_eq!(seq, seqs[(id - 1) as usize]);
                assert_eq!(
                    read_version_projected(&view, 1, 2, row, seq, 65536, Some(&[false, true]))
                        .unwrap(),
                    Some(vec![Cell::Null, Cell::Int(id * 10)])
                );
                assert_eq!(catalog::BLOCK_READ_TRACE.with(|trace| trace.get()), (1, 0));
                POINT_COLUMN_TRACE.with(|trace| {
                    assert_eq!(
                        &*trace.borrow(),
                        &[format::ROW_ID_COLUMN, format::BEGIN_SEQ_COLUMN, 3]
                    )
                });
            }
            catalog::BLOCK_READ_TRACE.with(|trace| trace.set((0, 0)));
            assert_eq!(lookup(&view, 1, 2, 7, &key(99), 20, 65536).unwrap(), None);
            assert_eq!(
                read_version_projected(&view, 1, 2, 4, hot, 65536, Some(&[false, true])).unwrap(),
                Some(vec![Cell::Int(4), Cell::Int(40)])
            );
            assert_eq!(catalog::BLOCK_READ_TRACE.with(|trace| trace.get()), (0, 0));
            drop(view);
            put(&db, 31, 3, Some(seqs[2]), 3, None);
            let current = publisher.read_view().unwrap();
            assert_eq!(lookup(&current, 1, 2, 7, &key(3), 20, 65536).unwrap(), None);
            drop(current);
            let tx = db.begin_write().unwrap();
            tx.column_put(
                format::row_position_key(1, 2, 1, seqs[0]),
                encode(&Position::Block {
                    block: 22,
                    offset: 0,
                })
                .unwrap(),
            )
            .unwrap();
            tx.commit().unwrap();
            let damaged = publisher.read_view().unwrap();
            assert_eq!(
                read_version_projected(&damaged, 1, 2, 1, seqs[0], 65536, Some(&[false, true]))
                    .unwrap_err()
                    .kind(),
                io::ErrorKind::InvalidData
            );
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn rocks_compact_conflict_snapshot_gc_and_reopen() {
        let dir = path("compact-snapshot");
        {
            let db = Database::builder().create(&dir).unwrap();
            let publisher = mvcc::Publisher::open(&db).unwrap();
            let (mut sql_schema, cat) = schema();
            sql_schema.id = Some(2);
            committed(publisher.publish(1, None, None, |tx, _| {
                catalog::create(tx, 1, 2, &cat)?;
                tx.column_put(catalog::layout_key(1, 2), [1])?;
                tx.open_table(crate::storage::FORMAT)?
                    .insert("version", 85)?;
                let schema_json = serde_json::to_vec(&sql_schema).map_err(io::Error::other)?;
                tx.open_table(crate::storage::CATALOG)?
                    .insert("\u{1}0000000000000001/default.t", schema_json.as_slice())?;
                Ok(())
            }));
            let seqs = make_small_blocks(&db, &publisher);
            let view = publisher.read_view().unwrap();
            let stale = prepare_compact(&view, 1, 2, 40, 3, compact_budget())
                .unwrap()
                .unwrap();
            drop(view);
            put(&db, 50, 1, Some(seqs[0]), 1, Some(11));
            assert!(matches!(
                publish_compact(db.begin_write().unwrap(), 51, stale),
                mvcc::CommitOutcome::Rejected(_)
            ));
            put(&db, 52, 2, Some(seqs[1]), 2, None);
            let old = publisher.read_view().unwrap();
            let before = rows(&old, &schema().0);
            let object_root = old.snapshot().column_object_root().unwrap().to_path_buf();
            let candidate = prepare_compact(&old, 1, 2, 41, 3, compact_budget())
                .unwrap()
                .unwrap();
            assert_eq!(candidate.rows.len(), 1);
            committed(publish_compact(db.begin_write().unwrap(), 53, candidate));
            let current = publisher.read_view().unwrap();
            assert_eq!(
                catalog::catalog_snapshot(current.snapshot(), 1, 2)
                    .unwrap()
                    .block_count,
                1
            );
            assert_eq!(rows(&current, &schema().0), before);
            assert_eq!(rows(&old, &schema().0), before);
            let current_seq = current.read_seq;
            let current_generation = catalog::catalog_snapshot(current.snapshot(), 1, 2)
                .unwrap()
                .generation;
            let old_seq = old.read_seq;
            catalog::BLOCK_READ_TRACE.with(|trace| trace.set((0, 0)));
            assert_eq!(
                read_version_projected(&old, 1, 2, 3, seqs[2], 65536, Some(&[false, true]))
                    .unwrap(),
                Some(vec![Cell::Null, Cell::Int(30)])
            );
            assert_eq!(catalog::BLOCK_READ_TRACE.with(|trace| trace.get()), (1, 0));
            drop(current);
            let tx = db.begin_write().unwrap();
            assert!(catalog::pin_generation(&tx, 1, 2, 77, old_seq).is_err());
            assert_eq!(
                catalog::pin_generation(&tx, 1, 2, 77, current_seq)
                    .unwrap()
                    .generation,
                current_generation
            );
            drop(tx);
            assert_eq!(
                catalog::try_reclaim_unreachable_objects(&db)
                    .unwrap_err()
                    .kind(),
                io::ErrorKind::WouldBlock
            );
            for id in 21..=23 {
                assert!(object_root.join(format!("{id:016x}.mobj")).exists());
            }
            drop(old);
            assert!(catalog::try_reclaim_unreachable_objects(&db).unwrap() >= 3);
            for id in 21..=23 {
                assert!(!object_root.join(format!("{id:016x}.mobj")).exists());
            }
        }
        {
            let db = Database::builder().create(&dir).unwrap();
            let publisher = mvcc::Publisher::open(&db).unwrap();
            assert_eq!(
                rows(&publisher.read_view().unwrap(), &schema().0),
                vec![
                    vec![Cell::Int(1), Cell::Int(11)],
                    vec![Cell::Int(3), Cell::Int(30)]
                ]
            );
            let view = publisher.read_view().unwrap();
            let (id, seq) = lookup(&view, 1, 2, 7, &key(3), 20, 65536).unwrap().unwrap();
            assert_eq!(
                read_version_projected(&view, 1, 2, id, seq, 65536, Some(&[false, true])).unwrap(),
                Some(vec![Cell::Null, Cell::Int(30)])
            );
            let tx = db.begin_write().unwrap();
            catalog::inspect_sql_catalog(&tx, 85).unwrap();
        }
        std::fs::remove_dir_all(dir).unwrap();
    }
    #[test]
    fn rocks_compact_all_dead_unlinks_without_new_object() {
        let dir = path("compact-empty");
        {
            let db = Database::builder().create(&dir).unwrap();
            let publisher = mvcc::Publisher::open(&db).unwrap();
            let (_, cat) = schema();
            committed(publisher.publish(1, None, None, |tx, _| catalog::create(tx, 1, 2, &cat)));
            let seqs = make_small_blocks(&db, &publisher);
            for id in 1..=3 {
                put(
                    &db,
                    30 + id,
                    id,
                    Some(seqs[(id - 1) as usize]),
                    id as i64,
                    None,
                );
            }
            let view = publisher.read_view().unwrap();
            let root = view.snapshot().column_object_root().unwrap().to_path_buf();
            let candidate = prepare_compact(&view, 1, 2, 41, 3, compact_budget())
                .unwrap()
                .unwrap();
            assert!(candidate.output.is_none());
            assert!(!root.join("0000000000000029.mobj").exists());
            drop(view);
            committed(publish_compact(db.begin_write().unwrap(), 42, candidate));
            let current = publisher.read_view().unwrap();
            assert_eq!(
                catalog::catalog_snapshot(current.snapshot(), 1, 2)
                    .unwrap()
                    .block_count,
                0
            );
            assert!(rows(&current, &schema().0).is_empty());
            drop(current);
            assert_eq!(catalog::try_reclaim_unreachable_objects(&db).unwrap(), 3);
            for id in 21..=23 {
                assert!(!root.join(format!("{id:016x}.mobj")).exists());
            }
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    fn key(n: i64) -> Vec<u8> {
        format::sort_key(&[Kind::Int], &[Cell::Int(n)]).unwrap()
    }
    fn schema() -> (Schema, catalog::SchemaVersion) {
        let fields: Vec<Field> = ["id", "v"]
            .into_iter()
            .map(|name| {
                serde_json::from_value(
                    serde_json::json!({"name":name,"kind":"Int","nullable":false}),
                )
                .unwrap()
            })
            .collect();
        let schema: Schema =
            serde_json::from_value(serde_json::json!({"fields":fields,"primary":[0]})).unwrap();
        let cat = catalog::SchemaVersion::new(1, schema.fields.clone(), vec![]).unwrap();
        (schema, cat)
    }
    fn committed(outcome: mvcc::CommitOutcome) -> u64 {
        match outcome {
            mvcc::CommitOutcome::Committed(seq) => seq,
            mvcc::CommitOutcome::Rejected(e) | mvcc::CommitOutcome::Unknown(e) => panic!("{e}"),
        }
    }
    fn path(label: &str) -> std::path::PathBuf {
        std::env::temp_dir().join(format!(
            "mors-layout-{label}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ))
    }
    fn put(
        db: &Database,
        txn_id: u64,
        row_id: u64,
        expected: Option<u64>,
        k: i64,
        value: Option<i64>,
    ) -> u64 {
        let tx = db.begin_write().unwrap();
        committed(mvcc::Publisher::publish_in(
            tx,
            txn_id,
            None,
            None,
            |tx, seq| {
                commit_row(
                    tx,
                    1,
                    2,
                    Some(7),
                    seq,
                    RowMutation {
                        row_id,
                        expected,
                        sort_key: key(k),
                        row: value.map(|v| vec![Cell::Int(k), Cell::Int(v)]),
                    },
                )
            },
        ))
    }

    #[test]
    fn historical_wide_hot_key_reserves_decode_and_physical_key() {
        let dir = path("wide-position-budget");
        {
            let db = Database::builder().create(&dir).unwrap();
            let publisher = mvcc::Publisher::open(&db).unwrap();
            let field: Field = serde_json::from_value(serde_json::json!({
                "name":"id", "kind":{"Varbinary":32732}, "nullable":false
            }))
            .unwrap();
            let cat = catalog::SchemaVersion::new(1, vec![field], vec![]).unwrap();
            committed(publisher.publish(1, None, None, |tx, _| catalog::create(tx, 1, 2, &cat)));
            let cell = Cell::Binary(vec![1; 32732]);
            let sort_key =
                format::sort_key(&[Kind::Varbinary(32732)], std::slice::from_ref(&cell)).unwrap();
            let tx = db.begin_write().unwrap();
            let seq = committed(mvcc::Publisher::publish_in(tx, 2, None, None, |tx, seq| {
                commit_row(
                    tx,
                    1,
                    2,
                    Some(7),
                    seq,
                    RowMutation {
                        row_id: 1,
                        expected: None,
                        sort_key: sort_key.clone(),
                        row: Some(vec![cell.clone()]),
                    },
                )
            }));
            let view = publisher.read_view().unwrap();
            let read_seq = view.read_seq;
            let generation = catalog::catalog_snapshot(view.snapshot(), 1, 2)
                .unwrap()
                .generation;
            let logical = format::row_key(1, 2, &sort_key, 1, seq);
            assert_eq!(logical.len(), 32769);
            let raw = view
                .snapshot()
                .column_get(format::row_position_key(1, 2, 1, seq))
                .unwrap()
                .unwrap();
            let Position::Hot { key: decoded } = decode(&raw).unwrap() else {
                panic!("expected hot")
            };
            assert_eq!(decoded.capacity(), 65536);
            let cancel = AtomicBool::new(false);
            let mut used = 0;
            crate::rocks::column_copy_trace(true);
            let error = for_each_hot_at(
                &view,
                1,
                2,
                read_seq,
                generation,
                POSITION_KEY_SCRATCH + 4 * raw.len() - 1,
                &mut used,
                &cancel,
                None,
                |_, _| panic!("unexpected row"),
            )
            .unwrap_err();
            assert!(
                error
                    .get_ref()
                    .unwrap()
                    .is::<crate::types::GenerationBudgetExceeded>()
            );
            assert_eq!(crate::rocks::column_copy_trace(true), (1, 0));
            let physical =
                crate::rocks::ReadTransaction::column_physical_key_bytes(&logical).unwrap();
            crate::rocks::column_hot_key_trace(true);
            let error =
                read_hot_key_with_expansion(&view, 1, 2, 1, seq, logical.clone(), physical - 1, 64)
                    .unwrap_err();
            assert!(
                error
                    .get_ref()
                    .unwrap()
                    .is::<crate::types::GenerationBudgetExceeded>()
            );
            assert_eq!(crate::rocks::column_hot_key_trace(true), 0);
            let mut seen = 0;
            for_each_hot_at(
                &view,
                1,
                2,
                read_seq,
                generation,
                16 * 1024 * 1024,
                &mut used,
                &cancel,
                None,
                |row, scratch| {
                    assert_eq!(*scratch, POSITION_KEY_SCRATCH + row.sort_key.capacity());
                    assert_eq!(row.row, Some(vec![cell.clone()]));
                    seen += 1;
                    Ok(false)
                },
            )
            .unwrap();
            assert_eq!(seen, 1);
            drop(view);
            let tx = db.begin_write().unwrap();
            let pin = catalog::pin_generation(&tx, 1, 2, 77, read_seq).unwrap();
            catalog::retain_named(
                &tx,
                1,
                2,
                77,
                catalog::NamedSnapshotRoot {
                    read_seq,
                    pinned: pin,
                    private_row_count: 0,
                    private_overlay_count: 0,
                    private_digest: [0; 32],
                },
            )
            .unwrap();
            tx.commit().unwrap();
            let view = publisher.read_view().unwrap();
            let candidate =
                prepare_seal(&view, 1, 2, 50, &[0], &[(1, seq)], compact_budget()).unwrap();
            drop(view);
            committed(publish_seal(db.begin_write().unwrap(), 51, 2, candidate));
            let view = publisher.read_view().unwrap();
            let before_key = format::position_before_key(1, 2, 1, seq, generation + 1);
            let before = view.snapshot().column_get(&before_key).unwrap().unwrap();
            let mut used = 0;
            crate::rocks::column_copy_trace(true);
            let error = position_before_at(
                &view,
                1,
                2,
                1,
                seq,
                generation,
                Some((
                    &cancel,
                    None,
                    &mut used,
                    POSITION_KEY_SCRATCH + 4 * before.len() - 1,
                )),
            )
            .unwrap_err();
            assert!(
                error
                    .get_ref()
                    .unwrap()
                    .is::<crate::types::GenerationBudgetExceeded>()
            );
            assert_eq!(crate::rocks::column_copy_trace(true), (1, 0));
            let mut seen = 0;
            for_each_hot_at(
                &view,
                1,
                2,
                read_seq,
                generation,
                16 * 1024 * 1024,
                &mut used,
                &cancel,
                None,
                |row, scratch| {
                    assert_eq!(*scratch, POSITION_KEY_SCRATCH + row.sort_key.capacity());
                    assert_eq!(row.row, Some(vec![cell.clone()]));
                    seen += 1;
                    Ok(false)
                },
            )
            .unwrap();
            assert_eq!(seen, 1);
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn historical_position_copy_reserves_keys_and_decode_before_read() {
        let dir = path("position-copy-budget");
        {
            let db = Database::builder().create(&dir).unwrap();
            let publisher = mvcc::Publisher::open(&db).unwrap();
            let (_, cat) = schema();
            committed(publisher.publish(1, None, None, |tx, _| catalog::create(tx, 1, 2, &cat)));
            let seq = put(&db, 2, 1, None, 1, Some(10));
            let before_key = format::position_before_key(1, 2, 1, seq, 2);
            let position = Position::Hot {
                key: format::row_key(1, 2, &key(1), 1, seq),
            };
            let before = catalog::encode_position_before(&before_key, position).unwrap();
            let tx = db.begin_write().unwrap();
            tx.column_put(before_key, before.clone()).unwrap();
            tx.commit().unwrap();
            let view = publisher.read_view().unwrap();
            let position_value = view
                .snapshot()
                .column_get(format::row_position_key(1, 2, 1, seq))
                .unwrap()
                .unwrap();
            let cancel = AtomicBool::new(false);
            crate::rocks::column_copy_trace(true);
            let mut used = 0;
            let budget = 34 + position_value.len();
            assert!(budget < POSITION_KEY_SCRATCH);
            let error = for_each_hot_at(
                &view,
                1,
                2,
                view.read_seq,
                0,
                budget,
                &mut used,
                &cancel,
                None,
                |_, _| panic!("unexpected row"),
            )
            .unwrap_err();
            assert!(
                error
                    .get_ref()
                    .unwrap()
                    .is::<crate::types::GenerationBudgetExceeded>()
            );
            assert_eq!(crate::rocks::column_copy_trace(true), (0, 0));

            let budget = POSITION_KEY_SCRATCH + 2 * position_value.len() - 1;
            let error = for_each_hot_at(
                &view,
                1,
                2,
                view.read_seq,
                0,
                budget,
                &mut used,
                &cancel,
                None,
                |_, _| panic!("unexpected row"),
            )
            .unwrap_err();
            assert!(
                error
                    .get_ref()
                    .unwrap()
                    .is::<crate::types::GenerationBudgetExceeded>()
            );
            assert_eq!(crate::rocks::column_copy_trace(true), (1, 0));

            let cancelled = AtomicBool::new(true);
            let error = for_each_hot_at(
                &view,
                1,
                2,
                view.read_seq,
                0,
                0,
                &mut used,
                &cancelled,
                None,
                |_, _| panic!("unexpected row"),
            )
            .unwrap_err();
            assert_eq!(error.kind(), io::ErrorKind::Interrupted);
            let error = position_before_at(
                &view,
                1,
                2,
                1,
                seq,
                0,
                Some((&cancelled, None, &mut used, 0)),
            )
            .unwrap_err();
            assert_eq!(error.kind(), io::ErrorKind::Interrupted);
            assert_eq!(crate::rocks::column_copy_trace(true), (0, 0));

            let mut used = 0;
            let budget = POSITION_KEY_SCRATCH + 2 * before.len() - 1;
            let error = position_before_at(
                &view,
                1,
                2,
                1,
                seq,
                0,
                Some((&cancel, None, &mut used, budget)),
            )
            .unwrap_err();
            assert!(
                error
                    .get_ref()
                    .unwrap()
                    .is::<crate::types::GenerationBudgetExceeded>()
            );
            assert_eq!(crate::rocks::column_copy_trace(true), (1, 0));
            assert!(
                position_before_at(
                    &view,
                    1,
                    2,
                    1,
                    seq,
                    0,
                    Some((&cancel, None, &mut used, 8192))
                )
                .unwrap()
                .is_some()
            );
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn rocks_paired_staged_hot_updates_publish_ordered_mvcc() {
        use std::sync::atomic::AtomicBool;
        let dir = path("paired-staged-hot");
        {
            let db = Database::builder().create(&dir).unwrap();
            let publisher = mvcc::Publisher::open(&db).unwrap();
            let (mut sql_schema, cat) = schema();
            sql_schema.id = Some(2);
            sql_schema.primary_id = Some(7);
            committed(publisher.publish(1, None, None, |tx, _| {
                catalog::create(tx, 1, 2, &cat)?;
                catalog::activate_new_table(tx, 1, 2)?;
                let mut schemas = tx.open_table(crate::storage::CATALOG)?;
                let data = serde_json::to_vec(&sql_schema).unwrap();
                schemas.insert(
                    crate::keys::tenant_key(1, "default.t").as_str(),
                    data.as_slice(),
                )?;
                Ok(())
            }));
            let first_seq = put(&db, 2, 11, None, 9, Some(90));
            let second_seq = put(&db, 3, 12, None, 10, Some(100));
            let old = publisher.read_view().unwrap();
            let old_token = token(old.snapshot().column_get(token_key(1, 2)).unwrap()).unwrap();
            let mut pair = db.try_seal_pair(&AtomicBool::new(false)).unwrap().unwrap();
            let [a, b] = pair.members().unwrap();
            let a = pair
                .begin_member(&db, &a)
                .unwrap()
                .into_sync_transaction()
                .unwrap();
            let b = pair
                .begin_member(&db, &b)
                .unwrap()
                .into_sync_transaction()
                .unwrap();
            for (tx, row_id, expected, k, v) in
                [(&a, 11, first_seq, 9, 91), (&b, 12, second_seq, 10, 101)]
            {
                tx.stage_column_row(
                    1,
                    2,
                    7,
                    RowMutation {
                        row_id,
                        expected: Some(expected),
                        sort_key: key(k),
                        row: Some(vec![Cell::Int(k), Cell::Int(v)]),
                    },
                )
                .unwrap();
            }
            // Preflight borrows both staged transactions; publication remains
            // possible after it has inspected them.
            assert!(preflight_hot_pair(&db, &pair, &a, &b, 1, "default.t", [4, 5]).is_ok());
            let (a_seq, b_seq) =
                publish_hot_pair(&db, &pair, a, b, 1, "default.t", [4, 5]).unwrap();
            assert_eq!((a_seq, b_seq), (old.read_seq + 1, old.read_seq + 2));
            assert_eq!(old.committed_transaction(4).unwrap(), None);
            assert_eq!(
                hot_row(&old, 1, 2, 11, first_seq).unwrap().row.unwrap(),
                vec![Cell::Int(9), Cell::Int(90)]
            );
            assert_eq!(
                hot_row(&old, 1, 2, 12, second_seq).unwrap().row.unwrap(),
                vec![Cell::Int(10), Cell::Int(100)]
            );
            let new = publisher.read_view().unwrap();
            assert_eq!(new.read_seq, b_seq);
            assert_eq!(new.committed_transaction(4).unwrap(), Some(a_seq));
            assert_eq!(new.committed_transaction(5).unwrap(), Some(b_seq));
            assert_eq!(
                lookup(&new, 1, 2, 7, &key(9), usize::MAX, usize::MAX).unwrap(),
                Some((11, a_seq))
            );
            assert_eq!(
                lookup(&new, 1, 2, 7, &key(10), usize::MAX, usize::MAX).unwrap(),
                Some((12, b_seq))
            );
            assert_eq!(
                hot_row(&new, 1, 2, 11, a_seq).unwrap().row.unwrap(),
                vec![Cell::Int(9), Cell::Int(91)]
            );
            assert_eq!(
                hot_row(&new, 1, 2, 12, b_seq).unwrap().row.unwrap(),
                vec![Cell::Int(10), Cell::Int(101)]
            );
            assert_eq!(
                token(new.snapshot().column_get(token_key(1, 2)).unwrap()).unwrap(),
                old_token + 2
            );
            drop(new);
            drop(pair);

            let mut pair = db.try_seal_pair(&AtomicBool::new(false)).unwrap().unwrap();
            let [a, b] = pair.members().unwrap();
            let a = pair
                .begin_member(&db, &a)
                .unwrap()
                .into_sync_transaction()
                .unwrap();
            let b = pair
                .begin_member(&db, &b)
                .unwrap()
                .into_sync_transaction()
                .unwrap();
            a.stage_column_row(
                1,
                2,
                7,
                RowMutation {
                    row_id: 11,
                    expected: Some(a_seq),
                    sort_key: key(9),
                    row: Some(vec![Cell::Int(99), Cell::Int(92)]),
                },
            )
            .unwrap();
            b.stage_column_row(
                1,
                2,
                7,
                RowMutation {
                    row_id: 12,
                    expected: Some(b_seq),
                    sort_key: key(10),
                    row: Some(vec![Cell::Int(10), Cell::Int(102)]),
                },
            )
            .unwrap();
            assert!(matches!(
                preflight_hot_pair(&db, &pair, &a, &b, 1, "default.t", [6, 7]),
                Err(HotPairPreflightError::Ineligible(_))
            ));
            let (a, b) = match try_publish_hot_pair(&db, &pair, a, b, 1, "default.t", [6, 7]) {
                Err(HotPairAttemptError::Preflight {
                    error: HotPairPreflightError::Ineligible(_),
                    transactions,
                }) => *transactions,
                _ => panic!("expected ineligible preflight with both transactions returned"),
            };
            assert!(a.has_single_unspilled_column_mutation());
            assert!(b.has_single_unspilled_column_mutation());
            assert!(matches!(
                publish_hot_pair(&db, &pair, a, b, 1, "default.t", [6, 7]),
                Err(crate::rocks::pair_admission::PairCommitError::Rejected(_))
            ));
            drop(pair);
            let current = publisher.read_view().unwrap();
            assert_eq!(current.read_seq, b_seq);
            assert_eq!(current.committed_transaction(6).unwrap(), None);
            drop(current);

            // The merged view of two staged writes to the same row has one
            // result, but the pair boundary requires one actual mutation.
            let mut pair = db.try_seal_pair(&AtomicBool::new(false)).unwrap().unwrap();
            let [a, b] = pair.members().unwrap();
            let a = pair
                .begin_member(&db, &a)
                .unwrap()
                .into_sync_transaction()
                .unwrap();
            let b = pair
                .begin_member(&db, &b)
                .unwrap()
                .into_sync_transaction()
                .unwrap();
            for value in [92, 93] {
                a.stage_column_row(
                    1,
                    2,
                    7,
                    RowMutation {
                        row_id: 11,
                        expected: Some(a_seq),
                        sort_key: key(9),
                        row: Some(vec![Cell::Int(9), Cell::Int(value)]),
                    },
                )
                .unwrap();
            }
            b.stage_column_row(
                1,
                2,
                7,
                RowMutation {
                    row_id: 12,
                    expected: Some(b_seq),
                    sort_key: key(10),
                    row: Some(vec![Cell::Int(10), Cell::Int(102)]),
                },
            )
            .unwrap();
            assert!(matches!(
                publish_hot_pair(&db, &pair, a, b, 1, "default.t", [6, 7]),
                Err(crate::rocks::pair_admission::PairCommitError::Rejected(_))
            ));
            drop(pair);

            let candidate = prepare_seal(
                &publisher.read_view().unwrap(),
                1,
                2,
                31,
                &[0],
                &[(11, a_seq)],
                SealBudget {
                    max_rows: 1,
                    max_bytes: 65536,
                    max_blocks: 10,
                },
            )
            .unwrap();
            committed(publish_seal(db.begin_write().unwrap(), 8, 99, candidate));
            let mut pair = db.try_seal_pair(&AtomicBool::new(false)).unwrap().unwrap();
            let [a, b] = pair.members().unwrap();
            let a = pair
                .begin_member(&db, &a)
                .unwrap()
                .into_sync_transaction()
                .unwrap();
            let b = pair
                .begin_member(&db, &b)
                .unwrap()
                .into_sync_transaction()
                .unwrap();
            a.stage_column_row(
                1,
                2,
                7,
                RowMutation {
                    row_id: 11,
                    expected: Some(a_seq),
                    sort_key: key(9),
                    row: Some(vec![Cell::Int(9), Cell::Int(92)]),
                },
            )
            .unwrap();
            b.stage_column_row(
                1,
                2,
                7,
                RowMutation {
                    row_id: 12,
                    expected: Some(b_seq),
                    sort_key: key(10),
                    row: Some(vec![Cell::Int(10), Cell::Int(102)]),
                },
            )
            .unwrap();
            assert!(matches!(
                publish_hot_pair(&db, &pair, a, b, 1, "default.t", [9, 10]),
                Err(crate::rocks::pair_admission::PairCommitError::Rejected(_))
            ));
            drop(pair);
            drop(old);
            drop(db);
            let reopened = Database::builder().open(&dir).unwrap();
            let recovered = mvcc::ReadView::from_snapshot(reopened.begin_read().unwrap()).unwrap();
            assert_eq!(recovered.committed_transaction(4).unwrap(), Some(a_seq));
            assert_eq!(recovered.committed_transaction(5).unwrap(), Some(b_seq));
            assert_eq!(
                lookup(&recovered, 1, 2, 7, &key(10), usize::MAX, usize::MAX).unwrap(),
                Some((12, b_seq))
            );
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn rocks_pair_preflight_returns_transactions_for_sync_fallback() {
        use std::sync::atomic::AtomicBool;
        let dir = path("pair-preflight-fallback");
        {
            let db = Database::builder().create(&dir).unwrap();
            let publisher = mvcc::Publisher::open(&db).unwrap();
            let (mut sql_schema, cat) = schema();
            sql_schema.id = Some(2);
            sql_schema.primary_id = Some(7);
            committed(publisher.publish(1, None, None, |tx, _| {
                catalog::create(tx, 1, 2, &cat)?;
                catalog::activate_new_table(tx, 1, 2)?;
                let mut schemas = tx.open_table(crate::storage::CATALOG)?;
                let data = serde_json::to_vec(&sql_schema).unwrap();
                schemas.insert(
                    crate::keys::tenant_key(1, "default.t").as_str(),
                    data.as_slice(),
                )?;
                Ok(())
            }));
            let a_seq = put(&db, 2, 11, None, 9, Some(90));
            let b_seq = put(&db, 3, 12, None, 10, Some(100));
            let old = publisher.read_view().unwrap();
            let mut pair = db.try_seal_pair(&AtomicBool::new(false)).unwrap().unwrap();
            let [ma, mb] = pair.members().unwrap();
            let a = pair
                .begin_member(&db, &ma)
                .unwrap()
                .into_sync_transaction()
                .unwrap();
            let b = pair
                .begin_member(&db, &mb)
                .unwrap()
                .into_sync_transaction()
                .unwrap();
            for (tx, row_id, expected, key_value, new_key, value) in
                [(&a, 11, a_seq, 9, 99, 91), (&b, 12, b_seq, 10, 10, 101)]
            {
                tx.stage_column_row(
                    1,
                    2,
                    7,
                    RowMutation {
                        row_id,
                        expected: Some(expected),
                        sort_key: key(key_value),
                        row: Some(vec![Cell::Int(new_key), Cell::Int(value)]),
                    },
                )
                .unwrap();
            }
            let (a, b) = match try_publish_hot_pair(&db, &pair, a, b, 1, "default.t", [4, 5]) {
                Err(HotPairAttemptError::Preflight {
                    error: HotPairPreflightError::Ineligible(_),
                    transactions,
                }) => *transactions,
                _ => panic!("expected preflight rejection and returned transactions"),
            };
            drop(a);
            let committed_b =
                committed(mvcc::Publisher::publish_in(b, 5, None, None, |tx, seq| {
                    tx.for_each_column_row(|tenant, table, index, row| {
                        commit_row(tx, tenant, table, Some(index), seq, row)
                    })
                }));
            drop(pair);
            let current = publisher.read_view().unwrap();
            assert_eq!(current.committed_transaction(4).unwrap(), None);
            assert_eq!(current.committed_transaction(5).unwrap(), Some(committed_b));
            assert_eq!(
                hot_row(&old, 1, 2, 12, b_seq).unwrap().row.unwrap(),
                vec![Cell::Int(10), Cell::Int(100)]
            );
            assert_eq!(
                hot_row(&current, 1, 2, 12, committed_b)
                    .unwrap()
                    .row
                    .unwrap(),
                vec![Cell::Int(10), Cell::Int(101)]
            );
            assert_eq!(
                lookup(&current, 1, 2, 7, &key(9), usize::MAX, usize::MAX).unwrap(),
                Some((11, a_seq))
            );
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn rocks_pair_preflight_does_not_turn_catalog_corruption_into_fallback() {
        use std::sync::atomic::AtomicBool;
        let dir = path("pair-preflight-corruption");
        {
            let db = Database::builder().create(&dir).unwrap();
            let publisher = mvcc::Publisher::open(&db).unwrap();
            committed(publisher.publish(1, None, None, |tx, _| {
                let mut schemas = tx.open_table(crate::storage::CATALOG)?;
                schemas.insert(
                    crate::keys::tenant_key(1, "default.t").as_str(),
                    b"invalid".as_slice(),
                )?;
                Ok(())
            }));
            let before = publisher.read_view().unwrap().read_seq;
            let mut pair = db.try_seal_pair(&AtomicBool::new(false)).unwrap().unwrap();
            let [ma, mb] = pair.members().unwrap();
            let a = pair
                .begin_member(&db, &ma)
                .unwrap()
                .into_sync_transaction()
                .unwrap();
            let b = pair
                .begin_member(&db, &mb)
                .unwrap()
                .into_sync_transaction()
                .unwrap();
            for (tx, row_id, k) in [(&a, 11, 9), (&b, 12, 10)] {
                tx.stage_column_row(
                    1,
                    2,
                    7,
                    RowMutation {
                        row_id,
                        expected: Some(1),
                        sort_key: key(k),
                        row: Some(vec![Cell::Int(k), Cell::Int(100)]),
                    },
                )
                .unwrap();
            }
            let (a, b) = match try_publish_hot_pair(&db, &pair, a, b, 1, "default.t", [4, 5]) {
                Err(HotPairAttemptError::Preflight {
                    error: HotPairPreflightError::Storage(_),
                    transactions,
                }) => *transactions,
                _ => panic!("catalog damage must be a storage error"),
            };
            assert!(a.has_single_unspilled_column_mutation());
            assert!(b.has_single_unspilled_column_mutation());
            drop((a, b, pair));
            let after = publisher.read_view().unwrap();
            assert_eq!(after.read_seq, before);
            assert_eq!(after.committed_transaction(4).unwrap(), None);
            assert_eq!(after.committed_transaction(5).unwrap(), None);
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn rocks_hot_update_eligibility_tracks_snapshot_and_old_blocks() {
        let dir = path("hot-update-eligibility");
        {
            let db = Database::builder().create(&dir).unwrap();
            let publisher = mvcc::Publisher::open(&db).unwrap();
            let (_, cat) = schema();
            committed(publisher.publish(1, None, None, |tx, _| catalog::create(tx, 1, 2, &cat)));
            let seq = put(&db, 2, 11, None, 9, Some(90));
            let old = publisher.read_view().unwrap();
            let eligible = |view: &mvcc::ReadView<'_>, id, version, k: &[u8]| {
                hot_update_eligible(view, 1, 2, 7, id, version, k).unwrap()
            };
            assert!(eligible(&old, 11, seq, &key(9)));
            assert!(!eligible(&old, 12, seq, &key(9)));
            assert!(!eligible(&old, 11, seq, &key(8)));
            assert!(!hot_update_eligible(&old, 1, 2, 8, 11, seq, &key(9)).unwrap());
            let candidate = prepare_seal(
                &old,
                1,
                2,
                31,
                &[0],
                &[(11, seq)],
                SealBudget {
                    max_rows: 1,
                    max_bytes: 65536,
                    max_blocks: 10,
                },
            )
            .unwrap();
            committed(publish_seal(db.begin_write().unwrap(), 3, 99, candidate));
            let sealed = publisher.read_view().unwrap();
            assert!(!eligible(&sealed, 11, seq, &key(9)));
            let updated = put(&db, 4, 11, Some(seq), 9, Some(91));
            let warm = publisher.read_view().unwrap();
            assert!(matches!(
                position(&warm, 1, 2, 11, updated).unwrap(),
                Position::Hot { .. }
            ));
            assert!(!eligible(&warm, 11, updated, &key(9)));
            assert!(!eligible(&warm, 11, seq, &key(9)));
            assert!(eligible(&old, 11, seq, &key(9)));
            let deleted = put(&db, 5, 11, Some(updated), 9, None);
            let current = publisher.read_view().unwrap();
            assert!(!eligible(&current, 11, deleted, &key(9)));
            let before_key_change = put(&db, 6, 12, None, 12, Some(120));
            let after_key_change = put(&db, 7, 12, Some(before_key_change), 13, Some(130));
            let changed = publisher.read_view().unwrap();
            assert!(!eligible(&changed, 12, after_key_change, &key(12)));
            assert!(eligible(&changed, 12, after_key_change, &key(13)));
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn rocks_hot_update_eligibility_fallback_and_corruption() {
        let dir = path("hot-update-corruption");
        {
            let db = Database::builder().create(&dir).unwrap();
            let publisher = mvcc::Publisher::open(&db).unwrap();
            let (_, cat) = schema();
            committed(publisher.publish(1, None, None, |tx, _| catalog::create(tx, 1, 2, &cat)));
            let seq = put(&db, 2, 11, None, 9, Some(90));
            let hk = head_key(1, 2, 11);
            let ik = format::index_key(1, 2, 7, &key(9), 11, seq);
            let pk = format::row_position_key(1, 2, 11, seq);
            let rk = format::row_key(1, 2, &key(9), 11, seq);
            let original = publisher.read_view().unwrap();
            let head = original.snapshot().column_get(&hk).unwrap().unwrap();
            let pos = original.snapshot().column_get(&pk).unwrap().unwrap();
            let hot = original.snapshot().column_get(&rk).unwrap().unwrap();
            drop(original);
            let check =
                || hot_update_eligible(&publisher.read_view().unwrap(), 1, 2, 7, 11, seq, &key(9));
            let tx = db.begin_write().unwrap();
            tx.column_delete(&hk).unwrap();
            tx.commit().unwrap();
            assert!(!check().unwrap()); // Headless rows conservatively fall back.
            let tx = db.begin_write().unwrap();
            tx.column_put(&hk, &head).unwrap();
            tx.column_delete(&ik).unwrap();
            tx.commit().unwrap();
            assert!(!check().unwrap());
            let tx = db.begin_write().unwrap();
            tx.column_put(&ik, [2]).unwrap();
            tx.commit().unwrap();
            assert_eq!(check().unwrap_err().kind(), io::ErrorKind::InvalidData);
            let tx = db.begin_write().unwrap();
            tx.column_put(&ik, [1]).unwrap();
            tx.column_put(&pk, b"corrupt").unwrap();
            tx.commit().unwrap();
            assert_eq!(check().unwrap_err().kind(), io::ErrorKind::InvalidData);
            let tx = db.begin_write().unwrap();
            tx.column_put(&pk, &pos).unwrap();
            tx.column_put(&rk, b"corrupt").unwrap();
            tx.commit().unwrap();
            assert_eq!(check().unwrap_err().kind(), io::ErrorKind::InvalidData);
            let tx = db.begin_write().unwrap();
            tx.column_put(&rk, &hot).unwrap();
            tx.column_put(&hk, b"corrupt").unwrap();
            tx.commit().unwrap();
            assert_eq!(check().unwrap_err().kind(), io::ErrorKind::InvalidData);
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    fn rows(view: &mvcc::ReadView<'_>, schema: &Schema) -> Vec<Row> {
        let inputs = scan_inputs(view, 1, 2, 100, 1024 * 1024).unwrap();
        let mut result: Vec<Row> = Vec::new();
        super::super::column_engine_read::scan(
            view,
            1,
            2,
            super::super::column_engine_read::ScanRequest {
                schema,
                projection: &[true, true],
                predicate_columns: &[false, false],
                inputs: &inputs,
                budget: 1024 * 1024,
                cancel: &AtomicBool::new(false),
            },
            |_| Ok(true),
            |_| Ok(true),
            |batch| {
                for i in 0..batch.rows() {
                    result.push(
                        (0..2)
                            .map(|col| batch.row(i).value(col).unwrap().into_cell())
                            .collect(),
                    );
                }
                Ok(true)
            },
        )
        .unwrap();
        result.sort_by_key(|r| match r[0] {
            Cell::Int(v) => v,
            _ => panic!(),
        });
        result
    }

    #[test]
    fn position_before_rejects_damage_and_mismatched_identity() {
        let key = format::position_before_key(1, 2, 3, 4, 5);
        let position = Position::Hot {
            key: format::row_key(1, 2, &[], 3, 4),
        };
        let encoded = catalog::encode_position_before(&key, position.clone()).unwrap();
        assert_eq!(
            catalog::decode_position_before(&key, &encoded).unwrap(),
            position
        );
        let mut damaged = encoded.clone();
        *damaged.last_mut().unwrap() ^= 1;
        assert!(catalog::decode_position_before(&key, &damaged).is_err());
        assert!(catalog::decode_position_before(&key[..key.len() - 1], &encoded).is_err());
        let different_key = format::position_before_key(1, 2, 3, 4, 6);
        assert!(catalog::decode_position_before(&different_key, &encoded).is_err());
    }

    #[test]
    fn staged_history_reads_frozen_values_without_a_published_table() {
        use super::super::column_engine_read as read;
        use std::sync::atomic::AtomicBool;

        let dir = path("staged-history-empty-baseline");
        {
            let db = Database::builder().create(&dir).unwrap();
            let tx = db.begin_write().unwrap();
            let (schema, catalog) = schema();
            mvcc::Publisher::initialize_in(&tx).unwrap();
            catalog::create(&tx, 1, 2, &catalog).unwrap();
            assert!(catalog::staged_named_snapshot_read(&tx, 1, 2).is_err());
            tx.record_new_column_table(1, 2);

            let pinned = catalog::pin_generation(&tx, 1, 2, 77, 0).unwrap();
            catalog::write_frozen_row(
                &tx,
                1,
                2,
                77,
                catalog::FrozenRow {
                    row_id: 1,
                    sort_key: key(1),
                    row: Some(vec![Cell::Int(1), Cell::Int(10)]),
                },
            )
            .unwrap();
            catalog::retain_named(
                &tx,
                1,
                2,
                77,
                catalog::NamedSnapshotRoot {
                    read_seq: 0,
                    pinned,
                    private_row_count: 0,
                    private_overlay_count: 0,
                    private_digest: [0; 32],
                },
            )
            .unwrap();
            commit_row(
                &tx,
                1,
                2,
                Some(7),
                1,
                RowMutation {
                    row_id: 1,
                    expected: None,
                    sort_key: key(1),
                    row: Some(vec![Cell::Int(1), Cell::Int(20)]),
                },
            )
            .unwrap();

            let inputs = read::ScanInputs::default();
            let cancel = AtomicBool::new(false);
            let mut rows = Vec::new();
            read::scan_staged_named_rows_bounded(
                &tx,
                1,
                2,
                77,
                read::ScanRowsRequest {
                    scan: read::ScanRequest {
                        schema: &schema,
                        projection: &[true, true],
                        predicate_columns: &[false, false],
                        inputs: &inputs,
                        budget: 65536,
                        cancel: &cancel,
                    },
                    private: &[],
                    target: None,
                },
                None,
                |batch, identities| {
                    assert_eq!(identities.len(), 1);
                    assert_eq!(identities[0].row_id, 1);
                    rows.push(batch.row(0).value(1)?.into_cell());
                    Ok(true)
                },
                65536,
                &mut |_, _| panic!("unexpected wide row"),
            )
            .unwrap();
            assert_eq!(rows, [Cell::Int(10)]);
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn named_history_checks_signals_after_cold_window_emit() {
        use super::super::column_engine_read as read;
        use crate::batch::BATCH_ROWS;
        use std::sync::atomic::{AtomicBool, Ordering};

        let dir = path("named-history-window-emit");
        {
            let db = Database::builder().create(&dir).unwrap();
            let publisher = mvcc::Publisher::open(&db).unwrap();
            let (schema, cat) = schema();
            committed(publisher.publish(1, None, None, |tx, _| catalog::create(tx, 1, 2, &cat)));
            let last = BATCH_ROWS as u64 + 1;
            let seq = committed(publisher.publish(2, None, None, |tx, seq| {
                for row_id in 1..=last {
                    commit_row(
                        tx,
                        1,
                        2,
                        Some(7),
                        seq,
                        RowMutation {
                            row_id,
                            expected: None,
                            sort_key: key(row_id as i64),
                            row: Some(vec![Cell::Int(row_id as i64), Cell::Int(0)]),
                        },
                    )?;
                }
                Ok(())
            }));
            let hot = publisher.read_view().unwrap();
            let ids: Vec<_> = (1..=last).map(|row_id| (row_id, seq)).collect();
            let candidate = prepare_seal(
                &hot,
                1,
                2,
                10,
                &schema.primary,
                &ids,
                SealBudget {
                    max_rows: ids.len(),
                    ..compact_budget()
                },
            )
            .unwrap();
            drop(hot);
            let read_seq = committed(publish_seal(db.begin_write().unwrap(), 3, 2, candidate));
            let tx = db.begin_write().unwrap();
            let pinned = catalog::pin_generation(&tx, 1, 2, 77, read_seq).unwrap();
            catalog::retain_named(
                &tx,
                1,
                2,
                77,
                catalog::NamedSnapshotRoot {
                    read_seq,
                    pinned,
                    private_row_count: 0,
                    private_overlay_count: 0,
                    private_digest: [0; 32],
                },
            )
            .unwrap();
            tx.commit().unwrap();
            let view = publisher.read_view().unwrap();
            let inputs = read::ScanInputs::default();

            for (signal, keep_going) in [
                (None, true),
                (Some(true), true),
                (Some(true), false),
                (Some(false), true),
            ] {
                let cancel = AtomicBool::new(false);
                let stop = AtomicBool::new(false);
                let mut emitted = Vec::new();
                let trace = read::scan_rows_bounded_at(
                    &view,
                    1,
                    2,
                    77,
                    read::ScanRowsRequest {
                        scan: read::ScanRequest {
                            schema: &schema,
                            projection: &[true, false],
                            predicate_columns: &[true, false],
                            inputs: &inputs,
                            budget: 16 * 1024 * 1024,
                            cancel: &cancel,
                        },
                        private: &[],
                        target: None,
                    },
                    Some(&stop),
                    |_| Ok(true),
                    |row| Ok(row[0] == Cell::Int(1) || row[0] == Cell::Int(last as i64)),
                    |_, ids| {
                        assert_eq!(ids.len(), 1);
                        emitted.push(ids[0].row_id);
                        match signal {
                            Some(true) => cancel.store(true, Ordering::Release),
                            Some(false) => stop.store(true, Ordering::Release),
                            None => {}
                        }
                        Ok(keep_going)
                    },
                    usize::MAX,
                    &mut |_, _| panic!("unexpected wide row"),
                );
                if signal == Some(true) {
                    assert_eq!(trace.unwrap_err().code, 1317);
                } else {
                    assert_eq!(trace.unwrap().blocks, [10]);
                }
                if signal.is_some() {
                    assert_eq!(emitted, [1]);
                } else {
                    assert_eq!(emitted, [1, last]);
                }
            }
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn named_history_survives_moves_gc_and_reopen() {
        use super::super::column_engine_read as read;
        let dir = path("named-history");
        let (cold, hot5, generation, read_seq);
        {
            let db = Database::builder().create(&dir).unwrap();
            let publisher = mvcc::Publisher::open(&db).unwrap();
            let (_, cat) = schema();
            committed(publisher.publish(1, None, None, |tx, _| catalog::create(tx, 1, 2, &cat)));
            cold = make_small_blocks(&db, &publisher);
            put(&db, 31, 4, None, 4, Some(40));
            hot5 = put(&db, 32, 5, None, 5, Some(50));
            put(&db, 33, 6, None, 6, Some(60));
            put(&db, 34, 8, None, 8, Some(80));
            let view = publisher.read_view().unwrap();
            read_seq = view.read_seq;
            generation = catalog::catalog_snapshot(view.snapshot(), 1, 2)
                .unwrap()
                .generation;
            drop(view);
            let tx = db.begin_write().unwrap();
            let pin = catalog::pin_generation(&tx, 1, 2, 77, read_seq).unwrap();
            for (id, value) in [(1, Some(111)), (4, None), (6, Some(66))] {
                catalog::write_frozen_row(
                    &tx,
                    1,
                    2,
                    77,
                    catalog::FrozenRow {
                        row_id: id,
                        sort_key: key(id as i64),
                        row: value.map(|value| vec![Cell::Int(id as i64), Cell::Int(value)]),
                    },
                )
                .unwrap();
            }
            catalog::write_frozen_overlay(
                &tx,
                1,
                2,
                77,
                catalog::FrozenOverlay {
                    block_id: 21,
                    offset: 0,
                    row_id: 1,
                },
            )
            .unwrap();
            catalog::retain_named(
                &tx,
                1,
                2,
                77,
                catalog::NamedSnapshotRoot {
                    read_seq,
                    pinned: pin,
                    private_row_count: 0,
                    private_overlay_count: 0,
                    private_digest: [0; 32],
                },
            )
            .unwrap();
            tx.commit().unwrap();
            put(&db, 40, 2, Some(cold[1]), 22, Some(22));
            put(&db, 41, 3, Some(cold[2]), 3, None);
            put(&db, 42, 7, None, 7, Some(70));
            let view = publisher.read_view().unwrap();
            let candidate =
                prepare_seal(&view, 1, 2, 50, &[0], &[(5, hot5)], compact_budget()).unwrap();
            drop(view);
            committed(publish_seal(db.begin_write().unwrap(), 51, 2, candidate));
            let view = publisher.read_view().unwrap();
            let middle_seq = view.read_seq;
            let middle_generation = catalog::catalog_snapshot(view.snapshot(), 1, 2)
                .unwrap()
                .generation;
            drop(view);
            let tx = db.begin_write().unwrap();
            let pin = catalog::pin_generation(&tx, 1, 2, 78, middle_seq).unwrap();
            catalog::retain_named(
                &tx,
                1,
                2,
                78,
                catalog::NamedSnapshotRoot {
                    read_seq: middle_seq,
                    pinned: pin,
                    private_row_count: 0,
                    private_overlay_count: 0,
                    private_digest: [0; 32],
                },
            )
            .unwrap();
            tx.commit().unwrap();
            let view = publisher.read_view().unwrap();
            let candidate = prepare_compact(&view, 1, 2, 52, 2, compact_budget())
                .unwrap()
                .unwrap();
            drop(view);
            committed(publish_compact(db.begin_write().unwrap(), 53, candidate));
            catalog::try_reclaim_unreachable_objects(&db).unwrap();
            let view = publisher.read_view().unwrap();
            assert!(matches!(
                position_at(&view, 1, 2, 5, hot5, generation).unwrap(),
                Some(Position::Hot { .. })
            ));
            assert_eq!(
                position_at(&view, 1, 2, 5, hot5, middle_generation).unwrap(),
                Some(Position::Block {
                    block: 50,
                    offset: 0
                })
            );
            let current_generation = catalog::catalog_snapshot(view.snapshot(), 1, 2)
                .unwrap()
                .generation;
            assert!(current_generation > middle_generation);
            assert_eq!(
                position_at(&view, 1, 2, 5, hot5, current_generation).unwrap(),
                Some(Position::Block {
                    block: 52,
                    offset: 1
                })
            );
            assert_eq!(
                read_version_projected_named(&view, 1, 2, 78, 5, Some(hot5), 65536, None).unwrap(),
                Some(vec![Cell::Int(5), Cell::Int(50)])
            );
            assert_eq!(
                position_at(&view, 1, 2, 1, cold[0], generation).unwrap(),
                Some(Position::Block {
                    block: 21,
                    offset: 0
                })
            );
        }
        {
            let db = Database::builder().create(&dir).unwrap();
            let publisher = mvcc::Publisher::open(&db).unwrap();
            let view = publisher.read_view().unwrap();
            catalog::inspect_named_roots(view.snapshot()).unwrap();
            assert!(matches!(
                position_at(&view, 1, 2, 5, hot5, generation).unwrap(),
                Some(Position::Hot { .. })
            ));
            assert_eq!(
                position_at(&view, 1, 2, 1, cold[0], generation).unwrap(),
                Some(Position::Block {
                    block: 21,
                    offset: 0
                })
            );
            assert_eq!(
                read_version_projected_named(&view, 1, 2, 77, 1, None, 65536, Some(&[false, true]))
                    .unwrap(),
                Some(vec![Cell::Null, Cell::Int(111)])
            );
            for (row_id, seq, expected) in
                [(1, None, 111), (2, Some(cold[1]), 20), (5, Some(hot5), 50)]
            {
                assert_eq!(
                    read_version_projected_named(
                        &view,
                        1,
                        2,
                        77,
                        row_id,
                        seq,
                        65536,
                        Some(&[false])
                    )
                    .unwrap(),
                    Some(vec![Cell::Null, Cell::Int(expected)])
                );
            }
            assert_eq!(
                read_version_projected_named(&view, 1, 2, 77, 4, None, 65536, None).unwrap(),
                None
            );
            assert_eq!(
                read_version_projected_named(
                    &view,
                    1,
                    2,
                    77,
                    5,
                    Some(hot5),
                    65536,
                    Some(&[false, true])
                )
                .unwrap(),
                Some(vec![Cell::Null, Cell::Int(50)])
            );
            assert_eq!(
                read_version_projected_named(&view, 1, 2, 77, 2, Some(cold[1]), 65536, None)
                    .unwrap(),
                Some(vec![Cell::Int(2), Cell::Int(20)])
            );
            let (schema, _) = schema();
            let inputs = read::ScanInputs::default();
            let cancel = AtomicBool::new(false);
            let check_budget = |budget, cancel: &AtomicBool, stop: Option<&AtomicBool>| {
                read::scan_rows_bounded_at(
                    &view,
                    1,
                    2,
                    77,
                    read::ScanRowsRequest {
                        scan: read::ScanRequest {
                            schema: &schema,
                            projection: &[true, true],
                            predicate_columns: &[false, false],
                            inputs: &inputs,
                            budget,
                            cancel,
                        },
                        private: &[],
                        target: None,
                    },
                    stop,
                    |_| Ok(true),
                    |_| Ok(true),
                    |_, _| Ok(true),
                    usize::MAX,
                    &mut |_, _| panic!("unexpected wide row"),
                )
            };
            let stopped = AtomicBool::new(true);
            assert_eq!(check_budget(1, &stopped, None).unwrap_err().code, 1317);
            assert_eq!(
                check_budget(1, &cancel, Some(&stopped)).unwrap_err().code,
                1037
            );
            assert_eq!(check_budget(1, &cancel, None).unwrap_err().code, 1037);
            // Find the exact historical-input threshold at which the first cold
            // block is reached, then leave only its row scratch, not a column.
            let reaches_cold = |budget: usize| {
                let reached = std::cell::Cell::new(false);
                let result = read::scan_rows_bounded_at(
                    &view,
                    1,
                    2,
                    77,
                    read::ScanRowsRequest {
                        scan: read::ScanRequest {
                            schema: &schema,
                            projection: &[true, true],
                            predicate_columns: &[false, false],
                            inputs: &inputs,
                            budget,
                            cancel: &cancel,
                        },
                        private: &[],
                        target: None,
                    },
                    None,
                    |_| {
                        reached.set(true);
                        Ok(true)
                    },
                    |_| Ok(true),
                    |_, _| Ok(true),
                    usize::MAX,
                    &mut |_, _| Ok(true),
                );
                (reached.get(), result)
            };
            let (mut low, mut high) = (0, 16 * 1024 * 1024);
            assert!(reaches_cold(high).0);
            while low + 1 < high {
                let mid = low + (high - low) / 2;
                if reaches_cold(mid).0 {
                    high = mid;
                } else {
                    low = mid;
                }
            }
            let scratch = std::mem::size_of::<read::BaseVersion>()
                + 2 * std::mem::size_of::<u32>()
                + std::mem::size_of::<read::RowIdentity>();
            let (reached, result) = reaches_cold(high + scratch);
            assert!(reached);
            let error = result.unwrap_err();
            assert_eq!(error.code, 1037);
            assert_eq!(error.message, "column scan budget exceeded");
            // With all objects warm, find the smallest successful history scan.
            // Evicting the pinned cold block must make that same budget fail.
            assert!(check_budget(16 * 1024 * 1024, &cancel, None).is_ok());
            let (mut low, mut high) = (0, 16 * 1024 * 1024);
            while low + 1 < high {
                let mid = low + (high - low) / 2;
                if check_budget(mid, &cancel, None).is_ok() {
                    high = mid;
                } else {
                    low = mid;
                }
            }
            assert!(check_budget(high, &cancel, None).is_ok());
            let objects = super::super::column_objects::ColumnObjects::open(
                view.snapshot().column_object_root().unwrap(),
            )
            .unwrap();
            objects.evict_for_test(21);
            assert_eq!(check_budget(high, &cancel, None).unwrap_err().code, 1037);
            for (target, accepts) in [(1, false), (1, true), (5, false), (5, true)] {
                let stop = AtomicBool::new(false);
                let mut called = 0;
                let mut emitted = 0;
                let result = read::scan_rows_bounded_at(
                    &view,
                    1,
                    2,
                    77,
                    read::ScanRowsRequest {
                        scan: read::ScanRequest {
                            schema: &schema,
                            projection: &[true, true],
                            predicate_columns: &[false, false],
                            inputs: &inputs,
                            budget: 16 * 1024 * 1024,
                            cancel: &cancel,
                        },
                        private: &[],
                        target: Some(target),
                    },
                    Some(&stop),
                    |_| Ok(true),
                    |_| {
                        called += 1;
                        stop.store(true, std::sync::atomic::Ordering::Release);
                        Ok(accepts)
                    },
                    |_, _| {
                        emitted += 1;
                        Ok(true)
                    },
                    usize::MAX,
                    &mut |_, _| panic!("unexpected wide row"),
                );
                let error = result.unwrap_err();
                assert_eq!(error.code, 1037);
                assert_eq!(called, 1, "target {target}: {error:?}");
                assert_eq!(emitted, 0);
            }
            for trigger in [1, 5] {
                let stop = AtomicBool::new(false);
                let mut reached = false;
                let mut after_stop = 0;
                let result = read::scan_rows_bounded_at(
                    &view,
                    1,
                    2,
                    77,
                    read::ScanRowsRequest {
                        scan: read::ScanRequest {
                            schema: &schema,
                            projection: &[true, true],
                            predicate_columns: &[true, false],
                            inputs: &inputs,
                            budget: 16 * 1024 * 1024,
                            cancel: &cancel,
                        },
                        private: &[],
                        target: None,
                    },
                    Some(&stop),
                    |_| Ok(true),
                    |row| {
                        if stop.load(std::sync::atomic::Ordering::Acquire) {
                            after_stop += 1;
                        }
                        if row[0] == Cell::Int(trigger) {
                            reached = true;
                            stop.store(true, std::sync::atomic::Ordering::Release);
                        }
                        Ok(true)
                    },
                    |_, _| Ok(true),
                    usize::MAX,
                    &mut |_, _| panic!("unexpected wide row"),
                );
                assert_eq!(result.unwrap_err().code, 1037);
                assert!(reached, "trigger {trigger} was not reached");
                assert_eq!(after_stop, 0);
            }
            let mut actual = Vec::new();
            read::scan_rows_bounded_at(
                &view,
                1,
                2,
                77,
                read::ScanRowsRequest {
                    scan: read::ScanRequest {
                        schema: &schema,
                        projection: &[true, true],
                        predicate_columns: &[false, false],
                        inputs: &inputs,
                        budget: 1024 * 1024,
                        cancel: &cancel,
                    },
                    private: &[],
                    target: None,
                },
                None,
                |_| Ok(true),
                |_| Ok(true),
                |batch, _| {
                    for i in 0..batch.rows() {
                        actual.push(
                            (0..2)
                                .map(|col| batch.row(i).value(col).unwrap().into_cell())
                                .collect::<Row>(),
                        );
                    }
                    Ok(true)
                },
                usize::MAX,
                &mut |_, _| panic!("unexpected wide row"),
            )
            .unwrap();
            actual.sort_by_key(|row| match row[0] {
                Cell::Int(n) => n,
                _ => panic!(),
            });
            assert_eq!(
                actual,
                vec![
                    vec![Cell::Int(1), Cell::Int(111)],
                    vec![Cell::Int(2), Cell::Int(20)],
                    vec![Cell::Int(3), Cell::Int(30)],
                    vec![Cell::Int(5), Cell::Int(50)],
                    vec![Cell::Int(6), Cell::Int(66)],
                    vec![Cell::Int(8), Cell::Int(80)]
                ]
            );
            for expected in &actual {
                let Cell::Int(id) = expected[0] else { panic!() };
                let (row_id, seq) = lookup_at(&view, 1, 2, 77, 7, &key(id), &[0], 100, 1024 * 1024)
                    .unwrap()
                    .unwrap();
                assert_eq!(row_id, id as u64);
                assert_eq!(
                    read_version_projected_named(&view, 1, 2, 77, row_id, seq, 1024 * 1024, None)
                        .unwrap()
                        .as_ref(),
                    Some(expected)
                );
            }
            for id in [4, 7, 22] {
                assert!(
                    lookup_at(&view, 1, 2, 77, 7, &key(id), &[0], 100, 1024 * 1024)
                        .unwrap()
                        .is_none()
                );
            }
            assert_eq!(
                rows(&view, &schema),
                vec![
                    vec![Cell::Int(1), Cell::Int(10)],
                    vec![Cell::Int(4), Cell::Int(40)],
                    vec![Cell::Int(5), Cell::Int(50)],
                    vec![Cell::Int(6), Cell::Int(60)],
                    vec![Cell::Int(7), Cell::Int(70)],
                    vec![Cell::Int(8), Cell::Int(80)],
                    vec![Cell::Int(22), Cell::Int(22)],
                ]
            );
            assert_eq!(
                lookup(&view, 1, 2, 7, &key(22), 100, 1024 * 1024)
                    .unwrap()
                    .unwrap()
                    .0,
                2
            );
            drop(view);
            let (_, other_schema) = self::schema();
            committed(publisher.publish(200, None, None, |tx, _| {
                catalog::create(tx, 1, 3, &other_schema)
            }));
            let other_seq = committed(publisher.publish(201, None, None, |tx, seq| {
                commit_row(
                    tx,
                    1,
                    3,
                    Some(7),
                    seq,
                    RowMutation {
                        row_id: 1,
                        expected: None,
                        sort_key: key(1),
                        row: Some(vec![Cell::Int(1), Cell::Int(10)]),
                    },
                )
            }));
            let other_view = publisher.read_view().unwrap();
            let other_candidate = prepare_seal(
                &other_view,
                1,
                3,
                900,
                &[0],
                &[(1, other_seq)],
                compact_budget(),
            )
            .unwrap();
            drop(other_view);
            committed(publish_seal(
                db.begin_write().unwrap(),
                202,
                3,
                other_candidate,
            ));
            let cold_prefix_key = format::position_before_key(1, 2, 1, cold[0], 0);
            let cold_prefix = &cold_prefix_key[..cold_prefix_key.len() - 8];
            let cold_before = db
                .begin_read()
                .unwrap()
                .column_next_key(cold_prefix, cold_prefix)
                .unwrap()
                .unwrap();
            let original = db
                .begin_read()
                .unwrap()
                .column_get(&cold_before)
                .unwrap()
                .unwrap();
            drop(db);
            for position in [
                Position::Block {
                    block: 21,
                    offset: 1,
                },
                Position::Block {
                    block: u64::MAX,
                    offset: 0,
                },
                Position::Block {
                    block: 52,
                    offset: 0,
                },
                Position::Block {
                    block: 900,
                    offset: 0,
                },
            ] {
                let db = Database::builder().create(&dir).unwrap();
                let tx = db.begin_write().unwrap();
                tx.column_put(
                    &cold_before,
                    catalog::encode_position_before(&cold_before, position).unwrap(),
                )
                .unwrap();
                tx.commit().unwrap();
                drop(db);
                let db = Database::builder().create(&dir).unwrap();
                assert!(catalog::inspect_named_roots(&db.begin_read().unwrap()).is_err());
            }
            let db = Database::builder().create(&dir).unwrap();
            let tx = db.begin_write().unwrap();
            tx.column_put(&cold_before, original).unwrap();
            tx.commit().unwrap();
            let publisher = mvcc::Publisher::open(&db).unwrap();
            let before = format::position_before_key(1, 2, 5, hot5, generation + 1);
            let truncated = &before[..before.len() - 1];
            let tx = db.begin_write().unwrap();
            tx.column_put(truncated, b"damaged").unwrap();
            tx.commit().unwrap();
            let view = publisher.read_view().unwrap();
            assert!(position_at(&view, 1, 2, 5, hot5, generation).is_err());
            drop(view);
            let tx = db.begin_write().unwrap();
            tx.column_delete(truncated).unwrap();
            tx.commit().unwrap();
            let tx = db.begin_write().unwrap();
            tx.column_put(&before, b"corrupt").unwrap();
            tx.commit().unwrap();
            drop(db);
            let db = Database::builder().create(&dir).unwrap();
            assert_eq!(
                catalog::inspect_named_roots(&db.begin_read().unwrap())
                    .unwrap_err()
                    .kind(),
                io::ErrorKind::InvalidData
            );
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn compact_publication_process_kill_and_reopen() {
        const CHILD: &str = "MORS_COMPACT_KILL_CHILD";
        const ROOT: &str = "MORS_COMPACT_KILL_ROOT";
        if let Ok(mode) = std::env::var(CHILD) {
            let root = std::path::PathBuf::from(std::env::var_os(ROOT).unwrap());
            let db = Database::builder().create(root.join("db")).unwrap();
            let publisher = mvcc::Publisher::open(&db).unwrap();
            let (_, cat) = schema();
            committed(publisher.publish(1, None, None, |tx, _| catalog::create(tx, 1, 2, &cat)));
            make_small_blocks(&db, &publisher);
            let view = publisher.read_view().unwrap();
            let candidate = prepare_compact(&view, 1, 2, 41, 3, compact_budget())
                .unwrap()
                .unwrap();
            drop(view);
            if mode == "after" {
                committed(publish_compact(db.begin_write().unwrap(), 50, candidate));
            }
            std::fs::write(root.join("ready"), b"ready").unwrap();
            loop {
                std::thread::park();
            }
        }
        for mode in ["before", "after"] {
            let root = path("compact-kill");
            std::fs::create_dir(&root).unwrap();
            let mut child = std::process::Command::new(std::env::current_exe().unwrap())
                .arg("--exact")
                .arg("storage::column_layout::tests::compact_publication_process_kill_and_reopen")
                .env(CHILD, mode)
                .env(ROOT, &root)
                .spawn()
                .unwrap();
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
            while !root.join("ready").exists() && std::time::Instant::now() < deadline {
                if let Some(status) = child.try_wait().unwrap() {
                    panic!("child exited before fault point: {status}");
                }
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            let reached = root.join("ready").exists();
            child.kill().unwrap();
            child.wait().unwrap();
            assert!(reached, "child did not reach fault point");
            {
                let db = Database::builder().open(root.join("db")).unwrap();
                let publisher = mvcc::Publisher::open(&db).unwrap();
                let view = publisher.read_view().unwrap();
                assert_eq!(
                    rows(&view, &schema().0),
                    vec![
                        vec![Cell::Int(1), Cell::Int(10)],
                        vec![Cell::Int(2), Cell::Int(20)],
                        vec![Cell::Int(3), Cell::Int(30)]
                    ]
                );
                assert_eq!(
                    catalog::catalog_snapshot(view.snapshot(), 1, 2)
                        .unwrap()
                        .block_count,
                    if mode == "after" { 1 } else { 3 }
                );
                assert_eq!(publisher.resolve(50).unwrap().is_some(), mode == "after");
            }
            std::fs::remove_dir_all(root).unwrap();
        }
    }

    #[test]
    fn object_publication_process_kill_and_reopen() {
        const CHILD: &str = "MORS_OBJECT_PUBLICATION_CHILD";
        const ROOT: &str = "MORS_OBJECT_PUBLICATION_ROOT";
        if let Ok(mode) = std::env::var(CHILD) {
            let root = std::path::PathBuf::from(std::env::var_os(ROOT).unwrap());
            let db = Database::builder().create(root.join("db")).unwrap();
            let publisher = mvcc::Publisher::open(&db).unwrap();
            let (_, cat) = schema();
            committed(publisher.publish(1, None, None, |tx, _| catalog::create(tx, 1, 2, &cat)));
            let seq = put(&db, 2, 11, None, 9, Some(90));
            let view = publisher.read_view().unwrap();
            let candidate = prepare_seal(
                &view,
                1,
                2,
                31,
                &[0],
                &[(11, seq)],
                SealBudget {
                    max_rows: 10,
                    max_bytes: 65536,
                    max_blocks: 10,
                },
            )
            .unwrap();
            if mode == "after" {
                assert_eq!(
                    committed(publish_seal(db.begin_write().unwrap(), 3, 99, candidate)),
                    3
                );
            }
            std::fs::write(root.join("ready"), b"ready").unwrap();
            loop {
                std::thread::park();
            }
        }
        for mode in ["before", "after"] {
            let root = path(mode);
            std::fs::create_dir(&root).unwrap();
            let mut child = std::process::Command::new(std::env::current_exe().unwrap())
                .arg("--exact")
                .arg("storage::column_layout::tests::object_publication_process_kill_and_reopen")
                .env(CHILD, mode)
                .env(ROOT, &root)
                .spawn()
                .unwrap();
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
            while !root.join("ready").exists() && std::time::Instant::now() < deadline {
                if let Some(status) = child.try_wait().unwrap() {
                    panic!("child exited before fault point: {status}");
                }
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            let reached = root.join("ready").exists();
            child.kill().unwrap();
            child.wait().unwrap();
            assert!(reached, "child did not reach fault point");
            {
                let db = Database::builder().open(root.join("db")).unwrap();
                let publisher = mvcc::Publisher::open(&db).unwrap();
                let view = publisher.read_view().unwrap();
                assert_eq!(
                    read_version(&view, 1, 2, 11, 2, 65536).unwrap(),
                    Some(vec![Cell::Int(9), Cell::Int(90)])
                );
                assert_eq!(
                    publisher.resolve(3).unwrap(),
                    if mode == "after" { Some(3) } else { None }
                );
                assert_eq!(
                    view.committed_transaction(3).unwrap(),
                    if mode == "after" { Some(3) } else { None }
                );
                let stored = view
                    .snapshot()
                    .column_get(format::column_key(1, 2, 31, 2))
                    .unwrap();
                if mode == "before" {
                    assert!(stored.is_none());
                    assert!(matches!(
                        position(&view, 1, 2, 11, 2).unwrap(),
                        Position::Hot { .. }
                    ));
                } else {
                    assert!(stored.unwrap().starts_with(b"MREF"));
                    let error = read_version_projected(&view, 1, 2, 11, 2, 1, Some(&[true, false]))
                        .unwrap_err();
                    assert_eq!(crate::types::storage(error).code, 1037);
                    assert!(matches!(
                        position(&view, 1, 2, 11, 2).unwrap(),
                        Position::Block { .. }
                    ));
                    assert_eq!(
                        committed(publisher.publish(3, None, None, |_, _| panic!("retry applied"))),
                        3
                    );
                    let directory = catalog::catalog_snapshot(view.snapshot(), 1, 2).unwrap();
                    let block = directory.block_pages().next_page(1).unwrap().remove(0);
                    let reference = block.columns.iter().find(|r| r.column_id == 2).unwrap();
                    let old_payload =
                        catalog::read_column(view.snapshot(), 1, 2, 31, reference, 65536).unwrap();
                    let tx = db.begin_write().unwrap();
                    tx.column_put(format::column_key(1, 2, 31, 2), old_payload)
                        .unwrap();
                    tx.commit().unwrap();
                    let damaged_view = publisher.read_view().unwrap();
                    assert!(read_version(&damaged_view, 1, 2, 11, 2, 65536).is_err());
                    assert_eq!(
                        read_version_projected(
                            &damaged_view,
                            1,
                            2,
                            11,
                            2,
                            65536,
                            Some(&[false, true])
                        )
                        .unwrap(),
                        Some(vec![Cell::Null, Cell::Int(90)])
                    );
                    assert!(read_version(&view, 1, 2, 11, 2, 65536).is_ok());
                    let object = root.join("db/column-objects/000000000000001f.mobj");
                    let mut damaged = std::fs::read(&object).unwrap();
                    damaged[0] ^= 1;
                    std::fs::write(&object, damaged).unwrap();
                    assert!(read_version(&view, 1, 2, 11, 2, 65536).is_err());
                    std::fs::remove_file(&object).unwrap();
                    assert!(read_version(&view, 1, 2, 11, 2, 65536).is_err());
                }
            }
            std::fs::remove_dir_all(root).unwrap();
        }
    }
    #[test]
    fn rocks_enabled_layout_preserves_marker_through_writes_seal_and_reopen() {
        let dir = path("history");
        let (schema, cat) = schema();
        {
            let db = Database::builder().create(&dir).unwrap();
            let publisher = mvcc::Publisher::open(&db).unwrap();
            let tx = db.begin_write().unwrap();
            committed(mvcc::Publisher::publish_in(tx, 1, None, None, |tx, _| {
                tx.open_table(crate::storage::CATALOG)?;
                catalog::create(tx, 1, 2, &cat)?;
                catalog::activate_new_table(tx, 1, 2)
            }));
            let a = put(&db, 2, 11, None, 9, Some(90));
            let b = put(&db, 3, 12, None, 2, Some(20));
            let old = publisher.read_view().unwrap();
            assert_eq!(
                lookup(&old, 1, 2, 7, &key(9), 100, 10000).unwrap(),
                Some((11, a))
            );
            assert_eq!(
                read_version(&old, 1, 2, 11, a, 1024 * 1024).unwrap(),
                Some(vec![Cell::Int(9), Cell::Int(90)])
            );
            let candidate = prepare_seal(
                &old,
                1,
                2,
                31,
                &[0],
                &[(11, a), (12, b)],
                SealBudget {
                    max_rows: 10,
                    max_bytes: 65536,
                    max_blocks: 10,
                },
            )
            .unwrap();
            committed(publish_seal(db.begin_write().unwrap(), 4, 99, candidate));
            let sealed = publisher.read_view().unwrap();
            let catalog::TableLayout::Column(directory) =
                catalog::table_layout(&sealed, 1, 2).unwrap()
            else {
                panic!("authoritative layout marker was lost after sealing");
            };
            assert_eq!(directory.block_count, 1);
            assert!(matches!(
                position(&sealed, 1, 2, 12, b).unwrap(),
                Position::Block {
                    block: 31,
                    offset: 0
                }
            ));
            assert!(matches!(
                position(&sealed, 1, 2, 11, a).unwrap(),
                Position::Block {
                    block: 31,
                    offset: 1
                }
            ));
            assert!(matches!(
                position(&old, 1, 2, 11, a).unwrap(),
                Position::Hot { .. }
            ));
            assert_eq!(
                rows(&sealed, &schema),
                vec![
                    vec![Cell::Int(2), Cell::Int(20)],
                    vec![Cell::Int(9), Cell::Int(90)]
                ]
            );
            let c = put(&db, 5, 11, Some(a), 4, Some(40));
            let updated = publisher.read_view().unwrap();
            assert_eq!(
                lookup(&updated, 1, 2, 7, &key(9), 100, 10000).unwrap(),
                None
            );
            assert_eq!(
                lookup(&updated, 1, 2, 7, &key(4), 100, 10000).unwrap(),
                Some((11, c))
            );
            assert_eq!(
                rows(&updated, &schema),
                vec![
                    vec![Cell::Int(2), Cell::Int(20)],
                    vec![Cell::Int(4), Cell::Int(40)]
                ]
            );
            assert_eq!(
                read_version(&updated, 1, 2, 11, a, 1024 * 1024).unwrap(),
                Some(vec![Cell::Int(9), Cell::Int(90)])
            );
            assert_eq!(
                rows(&sealed, &schema),
                vec![
                    vec![Cell::Int(2), Cell::Int(20)],
                    vec![Cell::Int(9), Cell::Int(90)]
                ]
            );
            let candidate = prepare_seal(
                &updated,
                1,
                2,
                32,
                &[0],
                &[(11, c)],
                SealBudget {
                    max_rows: 10,
                    max_bytes: 65536,
                    max_blocks: 10,
                },
            )
            .unwrap();
            committed(publish_seal(db.begin_write().unwrap(), 6, 99, candidate));
            let d = put(&db, 7, 11, Some(c), 4, None);
            let deleted = publisher.read_view().unwrap();
            assert_eq!(
                lookup(&deleted, 1, 2, 7, &key(4), 100, 10000).unwrap(),
                None
            );
            assert_eq!(
                read_version(&deleted, 1, 2, 11, d, 1024 * 1024).unwrap(),
                None
            );
            assert_eq!(
                rows(&deleted, &schema),
                vec![vec![Cell::Int(2), Cell::Int(20)]]
            );
            assert_eq!(
                rows(&updated, &schema),
                vec![
                    vec![Cell::Int(2), Cell::Int(20)],
                    vec![Cell::Int(4), Cell::Int(40)]
                ]
            );
        }
        {
            let db = Database::builder().open(&dir).unwrap();
            let publisher = mvcc::Publisher::open(&db).unwrap();
            let view = publisher.read_view().unwrap();
            assert_eq!(
                rows(&view, &schema),
                vec![vec![Cell::Int(2), Cell::Int(20)]]
            );
            let catalog::TableLayout::Column(directory) =
                catalog::table_layout(&view, 1, 2).unwrap()
            else {
                panic!("authoritative layout marker was lost after reopen");
            };
            assert_eq!(directory.block_count, 2);
            assert_eq!(publisher.resolve(6).unwrap(), Some(6));
            assert!(matches!(
                position(&view, 1, 2, 11, 5).unwrap(),
                Position::Block {
                    block: 32,
                    offset: 0
                }
            ));
        }
        std::fs::remove_dir_all(dir).unwrap();
    }
    #[test]
    fn rocks_stale_candidate_conflicts_budgets_and_atomic_failure() {
        let dir = path("conflicts");
        {
            let db = Database::builder().create(&dir).unwrap();
            let publisher = mvcc::Publisher::open(&db).unwrap();
            let (_, cat) = schema();
            committed(publisher.publish(1, None, None, |tx, _| catalog::create(tx, 1, 2, &cat)));
            let first = put(&db, 2, 1, None, 1, Some(10));
            let view = publisher.read_view().unwrap();
            assert!(
                prepare_seal(
                    &view,
                    1,
                    2,
                    10,
                    &[0],
                    &[(1, first)],
                    SealBudget {
                        max_rows: 0,
                        max_bytes: 65536,
                        max_blocks: 10
                    },
                )
                .is_err()
            );
            assert!(
                prepare_seal(
                    &view,
                    1,
                    2,
                    10,
                    &[0],
                    &[(1, first)],
                    SealBudget {
                        max_rows: 5,
                        max_bytes: 1,
                        max_blocks: 10
                    },
                )
                .is_err()
            );
            let stale = prepare_seal(
                &view,
                1,
                2,
                10,
                &[0],
                &[(1, first)],
                SealBudget {
                    max_rows: 5,
                    max_bytes: 65536,
                    max_blocks: 10,
                },
            )
            .unwrap();
            let second = put(&db, 3, 1, Some(first), 1, Some(11));
            assert!(matches!(
                publish_seal(db.begin_write().unwrap(), 4, 99, stale),
                mvcc::CommitOutcome::Rejected(_)
            ));
            assert!(publisher.resolve(4).unwrap().is_none());
            assert!(matches!(
                publisher.publish(5, None, None, |tx, seq| commit_row(
                    tx,
                    1,
                    2,
                    Some(7),
                    seq,
                    RowMutation {
                        row_id: 1,
                        expected: Some(first),
                        sort_key: key(1),
                        row: Some(vec![Cell::Int(1), Cell::Int(12)])
                    },
                )),
                mvcc::CommitOutcome::Rejected(_)
            ));
            assert!(matches!(
                publisher.publish(6, None, None, |tx, seq| {
                    commit_row(
                        tx,
                        1,
                        2,
                        Some(7),
                        seq,
                        RowMutation {
                            row_id: 2,
                            expected: None,
                            sort_key: key(2),
                            row: Some(vec![Cell::Int(2), Cell::Int(20)]),
                        },
                    )?;
                    Err(invalid("injected failure"))
                }),
                mvcc::CommitOutcome::Rejected(_)
            ));
            let current = publisher.read_view().unwrap();
            assert_eq!(
                lookup(&current, 1, 2, 7, &key(1), 100, 10000).unwrap(),
                Some((1, second))
            );
            assert_eq!(
                lookup(&current, 1, 2, 7, &key(2), 100, 10000).unwrap(),
                None
            );
            assert!(publisher.resolve(6).unwrap().is_none());
            assert!(scan_inputs(&current, 1, 2, 1, 1).is_err());
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn rocks_seal_ignores_unrelated_writes_and_tracks_only_hot_heads() {
        let dir = path("hot-index");
        {
            let db = Database::builder().create(&dir).unwrap();
            let publisher = mvcc::Publisher::open(&db).unwrap();
            let (sql_schema, cat) = schema();
            committed(publisher.publish(1, None, None, |tx, _| catalog::create(tx, 1, 2, &cat)));
            let first = put(&db, 2, 1, None, 1, Some(10));
            let second = put(&db, 3, 2, None, 2, Some(20));
            let old = publisher.read_view().unwrap();
            let candidate = prepare_seal(
                &old,
                1,
                2,
                10,
                &[0],
                &[(1, first), (2, second)],
                SealBudget {
                    max_rows: 5,
                    max_bytes: 65536,
                    max_blocks: 10,
                },
            )
            .unwrap();
            let third = put(&db, 4, 3, None, 3, Some(30));
            committed(publish_seal(db.begin_write().unwrap(), 5, 99, candidate));
            assert_eq!(
                rows(&old, &sql_schema),
                vec![
                    vec![Cell::Int(1), Cell::Int(10)],
                    vec![Cell::Int(2), Cell::Int(20)]
                ]
            );
            let current = publisher.read_view().unwrap();
            let inputs = scan_inputs(&current, 1, 2, 1, 65536).unwrap();
            assert_eq!(inputs.deltas.len(), 1);
            assert_eq!(
                (inputs.deltas[0].row_id, inputs.deltas[0].begin_seq),
                (3, third)
            );
            assert_eq!(rows(&current, &sql_schema).len(), 3);
            drop(current);
            let updated = put(&db, 6, 1, Some(first), 1, Some(11));
            let deleted = put(&db, 7, 2, Some(second), 2, None);
            let current = publisher.read_view().unwrap();
            assert_eq!(
                scan_inputs(&current, 1, 2, 10, 65536).unwrap().deltas.len(),
                3
            );
            assert_eq!(
                rows(&current, &sql_schema),
                vec![
                    vec![Cell::Int(1), Cell::Int(11)],
                    vec![Cell::Int(3), Cell::Int(30)]
                ]
            );
            assert_eq!(
                lookup(&current, 1, 2, 7, &key(1), 20, 65536).unwrap(),
                Some((1, updated))
            );
            assert_eq!(lookup(&current, 1, 2, 7, &key(2), 20, 65536).unwrap(), None);
            assert_eq!(hot_row(&current, 1, 2, 2, deleted).unwrap().row, None);
        }
        {
            let db = Database::builder().open(&dir).unwrap();
            let view = mvcc::Publisher::open(&db).unwrap().read_view().unwrap();
            assert_eq!(
                rows(&view, &schema().0),
                vec![
                    vec![Cell::Int(1), Cell::Int(11)],
                    vec![Cell::Int(3), Cell::Int(30)]
                ]
            );
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn point_decode_sealed_offsets_preserves_snapshots_updates_and_deletes() {
        let dir = path("point-offset-mvcc");
        {
            let db = Database::builder().create(&dir).unwrap();
            let publisher = mvcc::Publisher::open(&db).unwrap();
            let (_, cat) = schema();
            committed(publisher.publish(1, None, None, |tx, _| catalog::create(tx, 1, 2, &cat)));
            let first = put(&db, 2, 1, None, 1, Some(10));
            let second = put(&db, 3, 2, None, 2, Some(20));
            let view = publisher.read_view().unwrap();
            let candidate = prepare_seal(
                &view,
                1,
                2,
                10,
                &[0],
                &[(1, first), (2, second)],
                SealBudget {
                    max_rows: 10,
                    max_bytes: 65536,
                    max_blocks: 10,
                },
            )
            .unwrap();
            drop(view);
            committed(publish_seal(db.begin_write().unwrap(), 4, 99, candidate));
            let old = publisher.read_view().unwrap();
            let updated = put(&db, 5, 1, Some(first), 1, Some(11));
            let deleted = put(&db, 6, 2, Some(second), 2, None);
            let current = publisher.read_view().unwrap();
            for (id, seq, expected) in [(1, first, 10), (2, second, 20)] {
                assert_eq!(
                    read_version_projected(&old, 1, 2, id, seq, 65536, Some(&[false, true]))
                        .unwrap(),
                    Some(vec![Cell::Null, Cell::Int(expected)])
                );
            }
            assert_eq!(
                lookup(&current, 1, 2, 7, &key(1), 20, 65536).unwrap(),
                Some((1, updated))
            );
            assert_eq!(
                read_version_projected(&current, 1, 2, 1, updated, 65536, Some(&[false, true]))
                    .unwrap(),
                Some(vec![Cell::Int(1), Cell::Int(11)])
            );
            assert_eq!(lookup(&current, 1, 2, 7, &key(2), 20, 65536).unwrap(), None);
            assert_eq!(
                read_version_projected(&current, 1, 2, 2, deleted, 65536, Some(&[false, true]))
                    .unwrap(),
                None
            );
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn rocks_seal_statistics_reopen_prune_update_null_and_rollback() {
        use super::super::column_engine_read::{self as read, PruneOp, PrunePredicate};
        let dir = path("stats");
        let (mut schema, _) = schema();
        schema.fields[1].nullable = true;
        let cat = catalog::SchemaVersion::new(1, schema.fields.clone(), vec![]).unwrap();
        let run = |view: &mvcc::ReadView<'_>, pred: &PrunePredicate| {
            let snapshot = catalog::catalog_snapshot(view.snapshot(), 1, 2).unwrap();
            let inputs = scan_inputs(view, 1, 2, 100, 1_000_000).unwrap();
            let mut result = Vec::new();
            let trace = read::scan(
                view,
                1,
                2,
                read::ScanRequest {
                    schema: &schema,
                    projection: &[false, true],
                    predicate_columns: &[true, false],
                    inputs: &inputs,
                    budget: 1_000_000,
                    cancel: &AtomicBool::new(false),
                },
                |block| Ok(pred.may_match_block(block, &snapshot.schema)),
                |row| {
                    Ok(match &pred.op {
                        PruneOp::Eq(Cell::Int(v)) => row[0] == Cell::Int(*v),
                        _ => false,
                    })
                },
                |batch| {
                    for i in 0..batch.rows() {
                        result.push(batch.row(i).value(1)?.into_cell());
                    }
                    Ok(true)
                },
            )
            .unwrap();
            (trace, result)
        };
        {
            let db = Database::builder().create(&dir).unwrap();
            let publisher = mvcc::Publisher::open(&db).unwrap();
            committed(publisher.publish(1, None, None, |tx, _| catalog::create(tx, 1, 2, &cat)));
            let a = committed(publisher.publish(2, None, None, |tx, seq| {
                commit_row(
                    tx,
                    1,
                    2,
                    Some(7),
                    seq,
                    RowMutation {
                        row_id: 1,
                        expected: None,
                        sort_key: key(1),
                        row: Some(vec![Cell::Int(1), Cell::Null]),
                    },
                )
            }));
            let b = put(&db, 3, 2, None, 9, Some(20));
            let initial = publisher.read_view().unwrap();
            let candidate = prepare_seal(
                &initial,
                1,
                2,
                10,
                &[0],
                &[(1, a), (2, b)],
                SealBudget {
                    max_rows: 10,
                    max_bytes: 65536,
                    max_blocks: 10,
                },
            )
            .unwrap();
            committed(publish_seal(db.begin_write().unwrap(), 4, 99, candidate));
            let c = put(&db, 5, 3, None, 101, Some(1000));
            let v = publisher.read_view().unwrap();
            let candidate = prepare_seal(
                &v,
                1,
                2,
                11,
                &[0],
                &[(3, c)],
                SealBudget {
                    max_rows: 10,
                    max_bytes: 65536,
                    max_blocks: 10,
                },
            )
            .unwrap();
            committed(publish_seal(db.begin_write().unwrap(), 6, 99, candidate));
            let old = publisher.read_view().unwrap();
            let eq = |n| PrunePredicate {
                column_id: 2,
                kind: Kind::Int,
                op: PruneOp::Eq(Cell::Int(n)),
            };
            let (trace, result) = run(&old, &eq(1));
            assert_eq!(result, vec![Cell::Null]);
            assert_eq!(trace.blocks, vec![10]);
            assert_eq!(trace.columns, vec![(10, 0), (10, 1), (10, 2), (10, 3)]);
            let directory = catalog::catalog_snapshot(old.snapshot(), 1, 2).unwrap();
            let blocks = directory.block_pages().next_page(10).unwrap();
            assert_eq!(blocks.len(), 2);
            // All probes lie inside the persisted ZoneMap, so a miss is Bloom-only.
            assert!((2..9).any(|n| !eq(n).may_match_block(&blocks[0], &directory.schema)));
            let null = PrunePredicate {
                column_id: 3,
                kind: Kind::Int,
                op: PruneOp::IsNull,
            };
            assert!(null.may_match_block(&blocks[0], &directory.schema));
            assert!(!null.may_match_block(&blocks[1], &directory.schema));
            let inputs = scan_inputs(&old, 1, 2, 100, 1_000_000).unwrap();
            let mut projected = Vec::new();
            let key_only = read::scan(
                &old,
                1,
                2,
                read::ScanRequest {
                    schema: &schema,
                    projection: &[true, false],
                    predicate_columns: &[true, false],
                    inputs: &inputs,
                    budget: 1_000_000,
                    cancel: &AtomicBool::new(false),
                },
                |block| Ok(eq(1).may_match_block(block, &directory.schema)),
                |row| Ok(row[0] == Cell::Int(1)),
                |batch| {
                    for i in 0..batch.rows() {
                        projected.push(batch.row(i).value(0)?.into_cell());
                    }
                    Ok(true)
                },
            )
            .unwrap();
            assert_eq!(projected, vec![Cell::Int(1)]);
            assert_eq!(key_only.columns, vec![(10, 0), (10, 1), (10, 2)]);
            let mut null_rows = Vec::new();
            let null_trace = read::scan(
                &old,
                1,
                2,
                read::ScanRequest {
                    schema: &schema,
                    projection: &[true, false],
                    predicate_columns: &[false, true],
                    inputs: &inputs,
                    budget: 1_000_000,
                    cancel: &AtomicBool::new(false),
                },
                |block| Ok(null.may_match_block(block, &directory.schema)),
                |row| Ok(matches!(row[1], Cell::Null)),
                |batch| {
                    for i in 0..batch.rows() {
                        null_rows.push(batch.row(i).value(0)?.into_cell());
                    }
                    Ok(true)
                },
            )
            .unwrap();
            assert_eq!(null_rows, vec![Cell::Int(1)]);
            assert_eq!(null_trace.blocks, vec![10]);
            assert!(!null_trace.columns.iter().any(|(id, _)| *id == 11));
            let mut legacy = blocks[0].clone();
            legacy.statistics = Some(legacy.column_statistics[0].payload.clone());
            legacy.column_statistics.clear();
            assert!(eq(100).may_match_block(&legacy, &directory.schema));
            let json = serde_json::to_value(&legacy).unwrap();
            let mut json = json.as_object().unwrap().clone();
            json.remove("column_statistics");
            let decoded: catalog::BlockMeta = serde_json::from_value(json.into()).unwrap();
            assert!(eq(100).may_match_block(&decoded, &directory.schema));
            let mut damaged = blocks[0].clone();
            damaged
                .column_statistics
                .iter_mut()
                .find(|s| s.column_id == 2)
                .unwrap()
                .payload[4] ^= 1;
            assert!(eq(100).may_match_block(&damaged, &directory.schema));
            let mut duplicate = blocks[0].clone();
            duplicate.column_statistics.push(
                duplicate
                    .column_statistics
                    .iter()
                    .find(|s| s.column_id == 2)
                    .unwrap()
                    .clone(),
            );
            assert!(eq(100).may_match_block(&duplicate, &directory.schema));
            let mut wrong_version = blocks[0].clone();
            wrong_version
                .column_statistics
                .iter_mut()
                .find(|s| s.column_id == 2)
                .unwrap()
                .schema_version += 1;
            assert!(eq(100).may_match_block(&wrong_version, &directory.schema));
            let wrong_kind = PrunePredicate {
                column_id: 2,
                kind: Kind::Uint64,
                op: PruneOp::Eq(Cell::UInt(100)),
            };
            assert!(wrong_kind.may_match_block(&blocks[0], &directory.schema));
            let _updated = put(&db, 7, 1, Some(a), 100, Some(999));
            let current = publisher.read_view().unwrap();
            let (trace, mut result) = run(&current, &eq(100));
            result.sort_by_key(|c| match c {
                Cell::Int(n) => *n,
                _ => 0,
            });
            assert_eq!(result, vec![Cell::Int(999)]);
            assert!(trace.blocks.is_empty());
            let (trace_101, result_101) = run(&current, &eq(101));
            assert_eq!(trace_101.blocks, vec![11]);
            assert_eq!(result_101, vec![Cell::Int(1000)]);
            assert!(!trace.columns.iter().any(|(id, _)| *id == 10));
            assert_eq!(run(&old, &eq(1)).1, vec![Cell::Null]);
            put(&db, 8, 2, Some(b), 9, None);
            let deleted = publisher.read_view().unwrap();
            assert!(run(&deleted, &eq(9)).1.is_empty());
            assert_eq!(run(&old, &eq(9)).1, vec![Cell::Int(20)]);
            let d = put(&db, 9, 4, None, 4, Some(40));
            let before = publisher.read_view().unwrap();
            let candidate = prepare_seal(
                &before,
                1,
                2,
                12,
                &[0],
                &[(4, d)],
                SealBudget {
                    max_rows: 10,
                    max_bytes: 65536,
                    max_blocks: 10,
                },
            )
            .unwrap();
            assert!(matches!(
                publisher.publish(10, None, None, |tx, _| {
                    candidate.apply(tx)?;
                    Err(invalid("injected after seal publication"))
                }),
                mvcc::CommitOutcome::Rejected(_)
            ));
            let after = publisher.read_view().unwrap();
            assert!(
                after
                    .snapshot()
                    .column_get(format::column_key(1, 2, 12, 2))
                    .unwrap()
                    .is_none()
            );
            assert_eq!(
                catalog::catalog_snapshot(after.snapshot(), 1, 2)
                    .unwrap()
                    .block_count,
                2
            );
            assert!(matches!(
                position(&after, 1, 2, 4, d).unwrap(),
                Position::Hot { .. }
            ));
        }
        {
            let db = Database::builder().open(&dir).unwrap();
            let publisher = mvcc::Publisher::open(&db).unwrap();
            let view = publisher.read_view().unwrap();
            let pred = PrunePredicate {
                column_id: 2,
                kind: Kind::Int,
                op: PruneOp::Eq(Cell::Int(100)),
            };
            let (trace, mut result) = run(&view, &pred);
            result.sort_by_key(|c| match c {
                Cell::Int(n) => *n,
                _ => 0,
            });
            assert!(trace.blocks.is_empty());
            assert_eq!(result, vec![Cell::Int(999)]);
            // A previously published candidate may have only the legacy,
            // unbound field. Re-publish its real column references unchanged.
            let directory = catalog::catalog_snapshot(view.snapshot(), 1, 2).unwrap();
            let mut blocks = directory.block_pages().next_page(10).unwrap();
            blocks[0].statistics = Some(blocks[0].column_statistics[0].payload.clone());
            blocks[0].column_statistics.clear();
            committed(publisher.publish(11, None, None, |tx, _| {
                catalog::publish(tx, 1, 2, directory.generation, &directory.schema, &blocks)
            }));
        }
        {
            let db = Database::builder().open(&dir).unwrap();
            let publisher = mvcc::Publisher::open(&db).unwrap();
            let view = publisher.read_view().unwrap();
            let pred = PrunePredicate {
                column_id: 2,
                kind: Kind::Int,
                op: PruneOp::Eq(Cell::Int(100)),
            };
            let (trace, result) = run(&view, &pred);
            assert_eq!(trace.blocks, vec![10]);
            assert_eq!(result, vec![Cell::Int(999)]);
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn rocks_no_primary_key_sorts_by_row_id_and_retains_duplicates() {
        let dir = path("no-primary");
        {
            let db = Database::builder().create(&dir).unwrap();
            let publisher = mvcc::Publisher::open(&db).unwrap();
            let (schema, cat) = schema();
            committed(publisher.publish(1, None, None, |tx, _| catalog::create(tx, 1, 2, &cat)));
            let write = |txn_id, row_id| {
                committed(publisher.publish(txn_id, None, None, |tx, seq| {
                    commit_row(
                        tx,
                        1,
                        2,
                        None,
                        seq,
                        RowMutation {
                            row_id,
                            expected: None,
                            sort_key: vec![],
                            row: Some(vec![Cell::Int(7), Cell::Int(7)]),
                        },
                    )
                }))
            };
            let first = write(2, 15);
            let second = write(3, 3);
            let view = publisher.read_view().unwrap();
            let candidate = prepare_seal(
                &view,
                1,
                2,
                9,
                &[],
                &[(15, first), (3, second)],
                SealBudget {
                    max_rows: 4,
                    max_bytes: 65536,
                    max_blocks: 4,
                },
            )
            .unwrap();
            committed(publish_seal(db.begin_write().unwrap(), 4, 99, candidate));
            let view = publisher.read_view().unwrap();
            assert!(matches!(
                position(&view, 1, 2, 3, second).unwrap(),
                Position::Block {
                    block: 9,
                    offset: 0
                }
            ));
            assert!(matches!(
                position(&view, 1, 2, 15, first).unwrap(),
                Position::Block {
                    block: 9,
                    offset: 1
                }
            ));
            assert_eq!(
                rows(&view, &schema),
                vec![vec![Cell::Int(7), Cell::Int(7)]; 2]
            );
        }
        std::fs::remove_dir_all(dir).unwrap();
    }
}
