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
    Ok(hot_index_marker(marker)? == Some(current_token))
}
fn hot_index_marker(marker: Option<Vec<u8>>) -> Result<Option<u64>> {
    marker
        .map(|bytes| {
            bytes
                .as_slice()
                .try_into()
                .map(u64::from_be_bytes)
                .map_err(|_| invalid("invalid hot index marker"))
        })
        .transpose()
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

#[cfg(test)]
thread_local! {
    static ROW_PUBLISH_METADATA_OPS: std::cell::Cell<[usize; 5]> = const { std::cell::Cell::new([0; 5]) };
}

#[cfg(test)]
pub(crate) fn take_row_publish_metadata_ops() -> [usize; 5] {
    ROW_PUBLISH_METADATA_OPS.with(|ops| ops.replace([0; 5]))
}

#[cfg(test)]
fn record_row_publish_metadata_op(kind: usize) {
    ROW_PUBLISH_METADATA_OPS.with(|ops| {
        let mut counts = ops.get();
        counts[kind] += 1;
        ops.set(counts);
    });
}

// Proofs live for one table and one physical read snapshot. Both the
// logical key and row ID must increase by one per offset. Neither decoded
// columns nor visibility decisions survive a probe.
#[derive(Clone, Copy)]
struct DenseBlock {
    first_rank: u64,
    sequence: u64,
}

#[derive(Default)]
struct DenseBlocks(BTreeMap<u64, Option<DenseBlock>>);

impl DenseBlocks {
    fn proof(
        &mut self,
        view: &mvcc::ReadView<'_>,
        tenant: u64,
        table: u64,
        cat: &catalog::CatalogSnapshot<'_>,
        block: &catalog::BlockMeta,
        budget: usize,
    ) -> Result<Option<DenseBlock>> {
        if budget < crate::types::MAX_SCAN
            || block.rows == 0
            || block.rows as usize > bulk_load::BLOCK_MAX_ROWS
        {
            return Ok(None);
        }
        if let Some(&cached) = self.0.get(&block.block_id) {
            return Ok(cached);
        }
        if self.0.len() >= 1024 {
            return Ok(None);
        }
        let (Some(first), Some(last)) = (block.min_row_id, block.max_row_id) else {
            return Err(invalid("missing block row ID bounds"));
        };
        let span = u64::from(block.rows - 1);
        if last.checked_sub(first) != Some(span) {
            return Ok(None);
        }
        let read = |column, kind: &Kind| {
            read_and_decode_column(view.snapshot(), tenant, table, block, column, kind, budget)
                .map(|(values, _)| values)
        };
        let first_rank = if block.hidden_key() {
            first
        } else {
            let [column] = block.primary_columns.as_slice() else {
                return Ok(None);
            };
            let schema = block_schema_for(view.snapshot(), tenant, table, cat, block)?;
            let Some(field) = schema.columns.iter().find(|c| c.id == *column) else {
                return Err(invalid("missing block primary key column"));
            };
            let kind = &field.field.kind;
            if !kind.is_integer() {
                return Ok(None);
            }
            let rank = |key: &Option<Vec<u8>>| key.as_deref().and_then(format::integer_sort_rank);
            let (Some(low), Some(high)) = (rank(&block.min_sort_key), rank(&block.max_sort_key))
            else {
                return Ok(None);
            };
            if high.checked_sub(low) != Some(span) {
                return Ok(None);
            }
            for (i, value) in read(*column, kind)?.iter().enumerate() {
                let key = format::sort_key_field(kind, value).map_err(|e| invalid(e.message))?;
                if format::integer_sort_rank(&key) != Some(low + i as u64) {
                    return Err(invalid("non-increasing dense primary keys"));
                }
            }
            low
        };
        let ids = read(format::ROW_ID_COLUMN, &Kind::Uint64)?;
        if ids
            .iter()
            .enumerate()
            .any(|(i, c)| *c != Cell::UInt(first + i as u64))
        {
            if block.hidden_key() {
                return Err(invalid("non-increasing dense hidden row IDs"));
            }
            // Compaction may keep IDs in a different order from the key.
            self.0.insert(block.block_id, None);
            return Ok(None);
        }
        drop(ids);
        let seqs = read(format::BEGIN_SEQ_COLUMN, &Kind::Uint64)?;
        let Some(Cell::UInt(seq)) = seqs.first() else {
            return Err(invalid("invalid hidden sequence"));
        };
        if seqs.iter().any(|c| *c != Cell::UInt(*seq)) {
            self.0.insert(block.block_id, None);
            return Ok(None);
        }
        if *seq == 0 || *seq > view.read_seq {
            return Err(invalid("invalid block row sequence"));
        }
        let proof = DenseBlock {
            first_rank,
            sequence: *seq,
        };
        self.0.insert(block.block_id, Some(proof));
        Ok(Some(proof))
    }
}

struct RowPublicationLayout {
    dense: DenseBlocks,
    change_token: u64,
    version: Option<Option<u64>>,
    marker: Option<Option<u64>>,
    marker_changed: bool,
}

impl RowPublicationLayout {
    fn new(change_token: u64) -> Self {
        Self {
            change_token,
            dense: DenseBlocks::default(),
            version: None,
            marker: None,
            marker_changed: false,
        }
    }

    fn flush(&self, tx: &impl mvcc::PublicationColumns, tenant: u64, table: u64) -> Result<()> {
        let next = self.change_token.to_be_bytes();
        if self.marker_changed {
            #[cfg(test)]
            record_row_publish_metadata_op(3);
            tx.put(
                &meta_key(tenant, table, format::TABLE_HOT_INDEX_MARKER, &[]),
                &next,
            )?;
        }
        #[cfg(test)]
        record_row_publish_metadata_op(4);
        tx.put(&token_key(tenant, table), &next)
    }
}

/// Reuse table metadata during a contiguous run under the publication lock.
/// Flush its final token and marker on table change or finish. The native token
/// lock and all row/key checks remain held until commit.
pub(crate) struct RowPublisher<'a> {
    tx: &'a WriteTransaction,
    seq: u64,
    table: Option<((u64, u64), RowPublicationLayout)>,
}

impl<'a> RowPublisher<'a> {
    pub(crate) fn new(tx: &'a WriteTransaction, seq: u64) -> Self {
        Self {
            tx,
            seq,
            table: None,
        }
    }

    fn flush_table(&mut self) -> Result<()> {
        if let Some(((tenant, table), layout)) = self.table.take() {
            layout.flush(self.tx, tenant, table)?;
        }
        Ok(())
    }

    pub(crate) fn finish(mut self) -> Result<()> {
        self.flush_table()
    }

    pub(crate) fn apply(
        &mut self,
        tenant: u64,
        table: u64,
        index: Option<u64>,
        mutation: RowMutation,
    ) -> Result<()> {
        if self.seq == 0
            || index == Some(0)
            || (index.is_some() && mutation.sort_key.is_empty())
            || (index.is_none() && !mutation.sort_key.is_empty())
        {
            return Err(invalid("invalid row identity, sequence or primary key"));
        }
        if self
            .table
            .as_ref()
            .is_none_or(|(scope, _)| *scope != (tenant, table))
        {
            self.flush_table()?;
            #[cfg(test)]
            record_row_publish_metadata_op(0);
            let change_token = token(self.tx.column_lock(token_key(tenant, table))?)?;
            self.table = Some(((tenant, table), RowPublicationLayout::new(change_token)));
        }
        let tx = self.tx;
        let row_id = mutation.row_id;
        let mut old: Option<Head> = tx
            .column_lock(head_key(tenant, table, row_id))?
            .map(|v| decode(&v))
            .transpose()?;
        if old.is_none()
            && let Some(expected_seq) = mutation.expected
        {
            if expected_seq == 0 || expected_seq >= self.seq {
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
            old = synthesize_block_indexed_head(
                tx,
                tenant,
                table,
                index,
                row_id,
                expected_seq,
                &mut self.table.as_mut().unwrap().1.dense,
            )?;
        }
        commit_row_with_head(
            tx,
            (tenant, table, index),
            self.seq,
            mutation,
            &mut self.table.as_mut().unwrap().1,
            old,
            || {
                #[cfg(test)]
                record_row_publish_metadata_op(1);
                Ok(tx
                    .open_table(crate::storage::FORMAT)?
                    .get("version")?
                    .map(|v| v.value()))
            },
        )
    }
}

/// Call only inside `Publisher::publish_in` with validated schema, uniqueness,
/// constraints and SQL row/key locks. expected=None is a never-used RowId.
pub(crate) fn commit_row(
    tx: &WriteTransaction,
    tenant: u64,
    table: u64,
    index: Option<u64>,
    seq: u64,
    mutation: RowMutation,
) -> Result<()> {
    let mut rows = RowPublisher::new(tx, seq);
    rows.apply(tenant, table, index, mutation)?;
    rows.finish()
}

// Shared by the synchronous publisher and the verified closed-gate pair.
fn commit_row_with_head<C: mvcc::PublicationColumns>(
    tx: &C,
    identity: (u64, u64, Option<u64>),
    seq: u64,
    mutation: RowMutation,
    layout: &mut RowPublicationLayout,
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
    let version = match layout.version {
        Some(version) => version,
        None => {
            let version = format_version()?;
            layout.version = Some(version);
            version
        }
    };
    let encoded = match version {
        Some(
            catalog::HOT_V2_FORMAT_VERSION
            | catalog::BLOCK_INDEX_FORMAT_VERSION
            | catalog::COMPRESSED_MCOL_FORMAT_VERSION
            | catalog::NAMED_SNAPSHOT_FORMAT_VERSION
            | catalog::HIDDEN_KEY_FORMAT_VERSION,
        ) => encode_hot(&hot)?,
        Some(version) if version <= catalog::AUTHORITATIVE_FORMAT_VERSION => encode(&hot)?,
        None => encode(&hot)?,
        _ => return Err(invalid("unsupported hot row database format")),
    };
    tx.put(&rk, &encoded)?;
    tx.put(&pk, &encode(&Position::Hot { key: rk })?)?;
    let next_token = layout
        .change_token
        .checked_add(1)
        .ok_or_else(|| invalid("layout token exhausted"))?;
    let marker = match layout.marker {
        Some(marker) => marker,
        None => {
            #[cfg(test)]
            record_row_publish_metadata_op(2);
            let key = meta_key(tenant, table, format::TABLE_HOT_INDEX_MARKER, &[]);
            let marker = hot_index_marker(tx.get(&key)?)?;
            layout.marker = Some(marker);
            marker
        }
    };
    if marker == Some(layout.change_token) {
        tx.put(&hot_index_key(tenant, table, row_id), &seq.to_be_bytes())?;
        layout.marker = Some(Some(next_token));
        layout.marker_changed = true;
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
    layout.change_token = next_token;
    Ok(())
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
    {
        return Err(reject(invalid("column and SQL schema differ")));
    }
    let version = snapshot
        .open_table(crate::storage::FORMAT)
        .map_err(reject)?
        .get("version")
        .map_err(reject)?
        .map(|v| v.value());
    if version.is_some_and(|v| v > catalog::HIDDEN_KEY_FORMAT_VERSION) {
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
                | catalog::NAMED_SNAPSHOT_FORMAT_VERSION
                | catalog::HIDDEN_KEY_FORMAT_VERSION,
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
                let mut layout = RowPublicationLayout::new(token);
                commit_row_with_head(
                    columns,
                    (tenant, table, Some(index)),
                    seq,
                    row,
                    &mut layout,
                    head,
                    || Ok(version),
                )?;
                layout.flush(columns, tenant, table)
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

#[cfg(test)]
thread_local! {
    static HIDDEN_ID_DECODES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
pub(crate) fn take_hidden_id_decodes() -> usize {
    HIDDEN_ID_DECODES.with(|n| n.replace(0))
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
    #[cfg(test)]
    if column_id == format::ROW_ID_COLUMN {
        HIDDEN_ID_DECODES.with(|n| n.set(n.get() + 1));
    }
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
    if block.hidden_key() {
        return Ok(vec![Kind::Uint64]);
    }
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

#[allow(clippy::too_many_arguments)]
fn binary_search_block_indexed(
    dense: Option<&mut DenseBlocks>,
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
    if let Some(dense) = dense
        && let Some(proof) = dense.proof(view, tenant, table, catalog, block, block_budget)?
        && let Some(rank) = format::integer_sort_rank(target_key)
    {
        let offset = rank
            .checked_sub(proof.first_rank)
            .filter(|&n| n < u64::from(block.rows))
            .ok_or_else(|| invalid("primary key outside dense block"))?;
        return Ok(Some((
            offset as u32,
            block.min_row_id.unwrap() + offset,
            proof.sequence,
        )));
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
    locate_block_indexed_row_in(
        None,
        view,
        tenant,
        table,
        row_id,
        expected_seq,
        max_bytes,
        &cat,
    )
}

#[allow(clippy::too_many_arguments)]
fn locate_block_indexed_row_in(
    mut dense: Option<&mut DenseBlocks>,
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
    let indexed = cat.indexed_blocks()?;
    let mut found: Option<(catalog::BlockMeta, u32, u64)> = None;
    for block in indexed.iter() {
        let (Some(min_rid), Some(max_rid)) = (block.min_row_id, block.max_row_id) else {
            return Err(invalid("block-indexed block missing row ID bounds"));
        };
        if row_id < min_rid || row_id > max_rid {
            continue;
        }
        if let Some(stats) = block_column_stats(block, format::ROW_ID_COLUMN)?
            && (!stats.may_intersect(Some((&rid_key, true)), Some((&rid_key, true)))
                || !stats.may_contain(&rid_key))
        {
            continue;
        }
        let (offset, begin_seq) = if let Some(cache) = dense.as_deref_mut()
            && let Some(proof) = cache.proof(view, tenant, table, cat, block, max_bytes)?
        {
            ((row_id - min_rid) as u32, proof.sequence)
        } else {
            let (ids, _) = read_and_decode_column(
                view.snapshot(),
                tenant,
                table,
                block,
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
                block,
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
            (offset, begin_seq)
        };
        if expected_seq.is_some_and(|want| want != begin_seq) {
            continue;
        }
        if let Some((_, _, existing_seq)) = &found {
            if *existing_seq == begin_seq {
                return Err(invalid("duplicate block row version"));
            }
            if begin_seq > *existing_seq {
                found = Some((block.clone(), offset, begin_seq));
            }
        } else {
            found = Some((block.clone(), offset, begin_seq));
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
    dense: &mut DenseBlocks,
) -> Result<Option<Head>> {
    let Some(tx_generation) = catalog::current_generation_in(tx, tenant, table)? else {
        return Ok(None);
    };
    let view = mvcc::ReadView::borrow_snapshot(tx.column_read_snapshot())?;
    let cat = catalog::catalog_snapshot(view.snapshot(), tenant, table)?;
    if cat.generation != tx_generation {
        return Err(invalid("layout generation changed during row commit"));
    }
    let Some((meta, offset, begin_seq)) = locate_block_indexed_row_in(
        Some(dense),
        &view,
        tenant,
        table,
        row_id,
        Some(expected_seq),
        crate::types::MAX_SCAN,
        &cat,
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
    let old_sort_key = if let Some(Some(proof)) = dense.0.get(&meta.block_id) {
        // The proof checked each encoded key against this exact rank.
        let rank = proof.first_rank + u64::from(offset);
        format::sort_key_field(&Kind::Uint64, &Cell::UInt(rank)).map_err(|e| invalid(e.message))?
    } else {
        let schema = block_schema_for(view.snapshot(), tenant, table, &cat, &meta)?;
        let pk_kinds = primary_kinds_for_block(&meta, &schema)?;
        let mut pk_values = Vec::with_capacity(pk_kinds.len());
        let mut consumed = 0usize;
        for (&col_id, kind) in meta.primary_columns.iter().zip(&pk_kinds) {
            if col_id == format::ROW_ID_COLUMN {
                // locate_block_indexed_row_in already verified this exact cell.
                pk_values.push(Cell::UInt(row_id));
                continue;
            }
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
        format::sort_key(&pk_kinds, &pk_values).map_err(|e| invalid(e.message))?
    };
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
    if cat.block_indexed_count != 0 {
        let indexed = cat.indexed_blocks()?;
        for block in indexed.iter() {
            let Some((offset, id, seq)) = binary_search_block_indexed(
                None, view, tenant, table, &cat, block, key, max_bytes,
            )?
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

pub(crate) struct LocatedBlockRow {
    pub(crate) block: catalog::BlockMeta,
    pub(crate) offset: u32,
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
    Ok(
        lookup_located(view, tenant, table, index, key, max_items, max_bytes)?
            .map(|(id, seq, _)| (id, seq)),
    )
}

#[cfg(test)]
thread_local! {
    static PRIMARY_LOOKUP_CATALOG_READS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
pub(crate) fn take_primary_lookup_catalog_reads() -> usize {
    PRIMARY_LOOKUP_CATALOG_READS.with(|count| count.replace(0))
}

fn primary_lookup_catalog(
    snapshot: &ReadTransaction,
    tenant: u64,
    table: u64,
) -> Result<Option<catalog::CatalogSnapshot<'_>>> {
    #[cfg(test)]
    PRIMARY_LOOKUP_CATALOG_READS.with(|count| count.set(count.get() + 1));
    catalog_if_present(snapshot, tenant, table)
}

pub(crate) fn lookup_located(
    view: &mvcc::ReadView<'_>,
    tenant: u64,
    table: u64,
    index: u64,
    key: &[u8],
    max_items: usize,
    max_bytes: usize,
) -> Result<Option<(u64, u64, Option<LocatedBlockRow>)>> {
    lookup_with_catalog(
        &mut PrimaryLookup::new(view),
        tenant,
        table,
        index,
        key,
        max_items,
        max_bytes,
    )
}

/// Cache one table's immutable catalog within this exact physical snapshot.
/// Private rows and visible primary index records are still checked per key.
pub(crate) struct PrimaryLookup<'v, 's> {
    dense: DenseBlocks,
    view: &'v mvcc::ReadView<'s>,
    catalog: Option<((u64, u64), Option<catalog::CatalogSnapshot<'v>>)>,
}

impl<'v, 's> PrimaryLookup<'v, 's> {
    pub(crate) fn new(view: &'v mvcc::ReadView<'s>) -> Self {
        Self {
            view,
            dense: DenseBlocks::default(),
            catalog: None,
        }
    }

    pub(crate) fn lookup(
        &mut self,
        tenant: u64,
        table: u64,
        index: u64,
        key: &[u8],
        max_items: usize,
        max_bytes: usize,
    ) -> Result<Option<(u64, u64)>> {
        Ok(
            lookup_with_catalog(self, tenant, table, index, key, max_items, max_bytes)?
                .map(|(row_id, sequence, _)| (row_id, sequence)),
        )
    }

    fn table_catalog(
        &mut self,
        tenant: u64,
        table: u64,
    ) -> Result<Option<(&catalog::CatalogSnapshot<'v>, &mut DenseBlocks)>> {
        if self
            .catalog
            .as_ref()
            .is_none_or(|(identity, _)| *identity != (tenant, table))
        {
            self.dense.0.clear();
            self.catalog = Some((
                (tenant, table),
                primary_lookup_catalog(self.view.snapshot(), tenant, table)?,
            ));
        }
        Ok(self
            .catalog
            .as_ref()
            .and_then(|(_, catalog)| catalog.as_ref())
            .map(|cat| (cat, &mut self.dense)))
    }
}

fn lookup_with_catalog(
    lookup: &mut PrimaryLookup<'_, '_>,
    tenant: u64,
    table: u64,
    index: u64,
    key: &[u8],
    max_items: usize,
    max_bytes: usize,
) -> Result<Option<(u64, u64, Option<LocatedBlockRow>)>> {
    let view = lookup.view;
    let mut latest =
        lookup_primary_index_only(view, tenant, table, index, key, max_items, max_bytes)?;
    // A one-off point read only needs two individual metadata cells.
    // Validate whole integer columns once the caller actually reuses the table.
    let repeated = lookup
        .catalog
        .as_ref()
        .is_some_and(|(id, _)| *id == (tenant, table));
    let mut resolved = BTreeMap::new();
    if !key.is_empty()
        && let Some((cat, dense)) = lookup.table_catalog(tenant, table)?
        && cat.block_indexed_count != 0
    {
        let indexed = cat.indexed_blocks()?;
        for block in indexed.iter() {
            let Some((offset, row_id, begin_seq)) = binary_search_block_indexed(
                (repeated || block.hidden_key()).then_some(&mut *dense),
                view,
                tenant,
                table,
                cat,
                block,
                key,
                max_bytes,
            )?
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
                    resolved.insert(
                        row_id,
                        (
                            begin_seq,
                            LocatedBlockRow {
                                block: block.clone(),
                                offset,
                            },
                        ),
                    );
                }
            }
        }
    }
    let mut found = latest
        .into_iter()
        .filter_map(|(id, (seq, live))| live.then_some((id, seq)));
    let Some((id, seq)) = found.next() else {
        return Ok(None);
    };
    if found.next().is_some() {
        return Err(invalid("multiple visible primary key owners"));
    }
    let location = resolved
        .remove(&id)
        .filter(|(located_seq, _)| *located_seq == seq)
        .map(|(_, location)| location);
    Ok(Some((id, seq, location)))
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

#[cfg(test)]
thread_local! {
    static TEST_HOT_PAYLOAD_READS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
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
    #[cfg(test)]
    TEST_HOT_PAYLOAD_READS.with(|reads| reads.set(reads.get() + 1));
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
    let cursor = |prefix: &[u8]| {
        snapshot
            .column_borrow_cursor(prefix)
            .map_err(crate::types::storage)
    };
    let mut positions = cursor(&format::table_prefix(
        format::KeyKind::RowPosition,
        tenant,
        table,
    ))?;
    let mut heads = cursor(&meta_key(tenant, table, format::TABLE_ROW_HEAD, &[]))?;
    let mut payloads = cursor(&format::table_prefix(format::KeyKind::Row, tenant, table))?;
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
            positions.read(&pos_key, io, |bytes| {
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
        heads.read(&head_key(tenant, table, id), io, |bytes| {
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
            payloads.read(&hot_key, io, |bytes| {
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
    let mut rows = Vec::new();
    let mut bytes = 0;
    let next = visit_hot_candidate_page(
        view,
        tenant,
        table,
        after,
        max_items,
        max_bytes,
        observed,
        |row, size| -> Result<bool> {
            rows.push((row.row_id, row.begin_seq));
            bytes += size;
            Ok(true)
        },
    )?;
    Ok(HotCandidates { rows, bytes, next })
}

/// Validate and deliver each candidate using the same decoded payload. A cursor
/// is returned only when there are more candidates and the consumer kept reading.
#[allow(clippy::too_many_arguments)]
pub(super) fn visit_hot_candidate_page<E: From<io::Error>>(
    view: &mvcc::ReadView<'_>,
    tenant: u64,
    table: u64,
    after: Option<&[u8]>,
    max_items: usize,
    max_bytes: usize,
    observed: Option<&std::cell::Cell<u64>>,
    mut visit: impl FnMut(HotRow, usize) -> std::result::Result<bool, E>,
) -> std::result::Result<Option<Vec<u8>>, E> {
    if max_items == 0 || max_bytes == 0 {
        return Err(invalid("invalid hot candidate budget").into());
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
        Some(_) => return Err(invalid("hot candidate cursor mismatch").into()),
        None => prefix.clone(),
    };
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
            return Ok(None);
        }
        let page_len = page.len();
        for (key, value) in page {
            let suffix = key
                .strip_prefix(prefix.as_slice())
                .ok_or_else(|| invalid("invalid candidate key"))?;
            let (id, seq, pos) = if indexed {
                if suffix.len() != 8 || value.len() != 8 {
                    return Err(invalid("invalid hot index record").into());
                }
                let id = u64::from_be_bytes(suffix.try_into().unwrap());
                let seq = u64::from_be_bytes((&*value).try_into().unwrap());
                if seq == 0 || seq > view.read_seq {
                    return Err(invalid("invalid hot index sequence").into());
                }
                (id, seq, position(view, tenant, table, id, seq)?)
            } else {
                if suffix.len() != 16 {
                    return Err(invalid("invalid row position key").into());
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
                        return Err(invalid("live head references tombstone").into());
                    }
                    if bytes.checked_add(size).is_none_or(|n| n > max_bytes) {
                        return Ok(last);
                    }
                    bytes += size;
                    if !visit(row, size)? {
                        return Ok(None);
                    }
                } else if indexed {
                    return Err(invalid("hot index points to sealed version").into());
                }
            }
            start = key.to_vec();
            start.push(0);
            last = Some(key.to_vec());
        }
        if page_len < count {
            return Ok(None);
        }
    }
    Ok(last)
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
    let hidden_key = primary_columns == [format::ROW_ID_COLUMN];
    if block_indexed && !hidden_key {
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
                        let sort_key = if hidden_key {
                            format::sort_key_field(&Kind::Uint64, &Cell::UInt(id))
                        } else {
                            format::sort_key(&primary_kinds, &pk_values)
                        }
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
pub(crate) fn read_version_projected_located(
    view: &mvcc::ReadView<'_>,
    tenant: u64,
    table: u64,
    row_id: u64,
    seq: u64,
    budget: usize,
    projection: Option<&[bool]>,
    located: Option<&LocatedBlockRow>,
) -> Result<Option<Row>> {
    read_version_projected_at_with_location(
        view, tenant, table, row_id, seq, budget, projection, None, located,
    )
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
    read_version_projected_at_with_location(
        view, tenant, table, row_id, seq, budget, projection, historical, None,
    )
}

#[allow(clippy::too_many_arguments)]
fn read_version_projected_at_with_location(
    view: &mvcc::ReadView<'_>,
    tenant: u64,
    table: u64,
    row_id: u64,
    seq: u64,
    budget: usize,
    projection: Option<&[bool]>,
    historical: Option<(u64, &catalog::CatalogSnapshot<'_>)>,
    located: Option<&LocatedBlockRow>,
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
    } else if let Some(loc) = located
        && historical.is_none()
        && loc.block.block_indexed
    {
        (loc.block.clone(), loc.offset)
    } else {
        let Some((meta, offset, _)) =
            locate_block_indexed_row_in(None, view, tenant, table, row_id, Some(seq), budget, cat)?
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
#[path = "layout_tests.rs"]
mod tests;
