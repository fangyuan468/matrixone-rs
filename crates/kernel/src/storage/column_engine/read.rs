//! Helpers for reading a versioned column block.
//!
//! This module is not yet wired to the new column engine. A caller must obtain
//! the base rows and both overlay streams for the same block from the *same*
//! leased read view.
use crate::types::{Result, check_cancel, storage};
use std::sync::atomic::AtomicBool;

#[derive(Clone, Copy, Debug)]
pub(crate) struct BaseVersion {
    pub(crate) row_id: u64,
    pub(crate) begin_seq: u64,
}

/// A committed replacement or tombstone. Records are ordered by offset and
/// then descending commit sequence, as in the persistent coverage index.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Coverage {
    pub(crate) offset: u32,
    pub(crate) row_id: u64,
    pub(crate) begin_seq: u64,
}

/// A transaction's final effective replacement or deletion for a block row.
/// Rolled-back and superseded private writes must already have been removed by
/// the transaction owner. Records are ordered by offset, with no duplicates.
#[derive(Clone, Copy, Debug)]
pub(crate) struct PrivateCoverage {
    pub(crate) offset: u32,
    pub(crate) row_id: u64,
}

fn corrupt(message: &'static str) -> crate::types::Error {
    storage(std::io::Error::other(message))
}

/// Remove invisible and covered base rows from an ascending selection vector.
///
/// This only suppresses base payloads: callers must independently evaluate the
/// visible committed and private replacement rows, even if this entire block
/// was pruned. Equal begin sequences denote the same relocated logical version,
/// not a replacement. The caller must choose exactly one physical location for
/// that version using the view's layout and version-location index.
///
/// `selected` is rewritten in place without allocating, so its memory and all
/// input buffers must be charged to the caller's query budget. The operation is
/// linear in the number of block rows and coverage records; it does not issue
/// per-row storage lookups. On any error the selection must be discarded.
pub(crate) fn retain_visible_base(
    base: &[BaseVersion],
    selected: &mut Vec<u32>,
    coverage: &[Coverage],
    private: &[PrivateCoverage],
    read_seq: u64,
    cancel: &AtomicBool,
) -> Result<()> {
    check_cancel(cancel)?;
    let mut previous = None;
    for &offset in selected.iter() {
        check_cancel(cancel)?;
        if offset as usize >= base.len() || previous.is_some_and(|last| last >= offset) {
            return Err(corrupt("invalid block selection order or offset"));
        }
        previous = Some(offset);
    }
    let mut last_committed: Option<(u32, u64)> = None;
    for entry in coverage {
        check_cancel(cancel)?;
        let row = base
            .get(entry.offset as usize)
            .ok_or_else(|| corrupt("coverage offset outside block"))?;
        if row.row_id != entry.row_id {
            return Err(corrupt("coverage row identity mismatch"));
        }
        if last_committed.is_some_and(|(offset, seq)| {
            entry.offset < offset || (entry.offset == offset && entry.begin_seq >= seq)
        }) {
            return Err(corrupt("invalid committed coverage order"));
        }
        last_committed = Some((entry.offset, entry.begin_seq));
    }
    let mut last_private = None;
    for entry in private {
        check_cancel(cancel)?;
        let row = base
            .get(entry.offset as usize)
            .ok_or_else(|| corrupt("private coverage offset outside block"))?;
        if row.row_id != entry.row_id {
            return Err(corrupt("private coverage row identity mismatch"));
        }
        if last_private.is_some_and(|offset| entry.offset <= offset) {
            return Err(corrupt("invalid private coverage order"));
        }
        last_private = Some(entry.offset);
    }
    let (mut committed_index, mut private_index, mut output) = (0, 0, 0);
    for input in 0..selected.len() {
        check_cancel(cancel)?;
        let offset = selected[input];
        while committed_index < coverage.len() && coverage[committed_index].offset < offset {
            check_cancel(cancel)?;
            committed_index += 1;
        }
        while private_index < private.len() && private[private_index].offset < offset {
            check_cancel(cancel)?;
            private_index += 1;
        }
        let row = base[offset as usize];
        let private_override = private
            .get(private_index)
            .is_some_and(|e| e.offset == offset);
        let mut covered = false;
        while let Some(entry) = coverage.get(committed_index).filter(|e| e.offset == offset) {
            check_cancel(cancel)?;
            if entry.begin_seq <= read_seq && entry.begin_seq > row.begin_seq {
                covered = true;
            }
            committed_index += 1;
        }
        if row.begin_seq <= read_seq && !private_override && !covered {
            selected[output] = offset;
            output += 1;
        }
    }
    selected.truncate(output);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn snapshots_replacements_deletes_and_private_writes() {
        let cancel = AtomicBool::new(false);
        let base = [
            BaseVersion {
                row_id: 5,
                begin_seq: 8,
            },
            BaseVersion {
                row_id: 6,
                begin_seq: 8,
            },
            BaseVersion {
                row_id: 7,
                begin_seq: 10,
            },
        ];
        // Offset 0 is replaced at 9; offset 1 is deleted at 9. Both only
        // suppress the old base here; replacement payloads are read elsewhere.
        let coverage = [
            Coverage {
                offset: 0,
                row_id: 5,
                begin_seq: 9,
            },
            Coverage {
                offset: 0,
                row_id: 5,
                begin_seq: 8,
            },
            Coverage {
                offset: 1,
                row_id: 6,
                begin_seq: 9,
            },
        ];
        let mut old = vec![0, 1, 2];
        retain_visible_base(&base, &mut old, &coverage, &[], 8, &cancel).unwrap();
        assert_eq!(old, [0, 1]);
        let mut new = vec![0, 1, 2];
        retain_visible_base(&base, &mut new, &coverage, &[], 10, &cancel).unwrap();
        assert_eq!(new, [2]);
        let mut own = vec![0, 1, 2];
        retain_visible_base(
            &base,
            &mut own,
            &coverage,
            &[PrivateCoverage {
                offset: 1,
                row_id: 6,
            }],
            8,
            &cancel,
        )
        .unwrap();
        assert_eq!(own, [0]);
    }

    #[test]
    fn rejects_invalid_input_and_honors_cancellation() {
        let cancel = AtomicBool::new(false);
        let base = [BaseVersion {
            row_id: 5,
            begin_seq: 8,
        }];
        let mut selected = vec![0];
        assert!(
            retain_visible_base(
                &base,
                &mut selected,
                &[Coverage {
                    offset: 0,
                    row_id: 6,
                    begin_seq: 9
                }],
                &[],
                9,
                &cancel
            )
            .is_err()
        );
        let mut selected = vec![0, 0];
        assert!(retain_visible_base(&base, &mut selected, &[], &[], 9, &cancel).is_err());
        let mut selected = vec![0];
        cancel.store(true, std::sync::atomic::Ordering::Release);
        assert_eq!(
            retain_visible_base(&base, &mut selected, &[], &[], 9, &cancel)
                .unwrap_err()
                .code,
            1317
        );
    }

    #[test]
    fn sparse_selection_ignores_future_and_relocated_versions() {
        let cancel = AtomicBool::new(false);
        let base = [
            BaseVersion {
                row_id: 1,
                begin_seq: 3,
            },
            BaseVersion {
                row_id: 2,
                begin_seq: 5,
            },
            BaseVersion {
                row_id: 3,
                begin_seq: 7,
            },
        ];
        let coverage = [
            Coverage {
                offset: 0,
                row_id: 1,
                begin_seq: 10,
            },
            Coverage {
                offset: 0,
                row_id: 1,
                begin_seq: 3,
            },
            Coverage {
                offset: 1,
                row_id: 2,
                begin_seq: 6,
            },
            Coverage {
                offset: 2,
                row_id: 3,
                begin_seq: 8,
            },
            Coverage {
                offset: 2,
                row_id: 3,
                begin_seq: 7,
            },
        ];
        let mut selected = vec![0, 2];
        retain_visible_base(&base, &mut selected, &coverage, &[], 7, &cancel).unwrap();
        assert_eq!(selected, [0, 2]);
        let mut selected = vec![0, 2];
        retain_visible_base(&base, &mut selected, &coverage, &[], 8, &cancel).unwrap();
        assert_eq!(selected, [0]);
        let mut selected = vec![0, 2];
        retain_visible_base(&base, &mut selected, &coverage, &[], 10, &cancel).unwrap();
        assert!(selected.is_empty());
    }

    #[test]
    fn rejects_unordered_or_out_of_range_coverage() {
        let cancel = AtomicBool::new(false);
        let base = [BaseVersion {
            row_id: 5,
            begin_seq: 8,
        }];
        let mut selected = vec![0];
        let unordered = [
            Coverage {
                offset: 0,
                row_id: 5,
                begin_seq: 8,
            },
            Coverage {
                offset: 0,
                row_id: 5,
                begin_seq: 9,
            },
        ];
        assert!(retain_visible_base(&base, &mut selected, &unordered, &[], 9, &cancel).is_err());
        let private = [PrivateCoverage {
            offset: 1,
            row_id: 5,
        }];
        assert!(retain_visible_base(&base, &mut selected, &[], &private, 9, &cancel).is_err());
    }
}

/// The owner supplies a complete coverage stream and the independently read
/// visible delta rows from the same `view`. A tombstone has no payload. This
/// boundary deliberately does not infer a physical encoding for write's rows.
pub(crate) struct DeltaRow {
    pub(crate) row_id: u64,
    pub(crate) begin_seq: u64,
    pub(crate) row: Option<crate::types::Row>,
}

/// A comparison already bound to a stable column ID and its exact SQL kind.
/// Callers may construct numeric comparisons only when the binder has proved
/// that SQL comparison and the column's sort/equality encoding agree (no
/// coercion). Unsupported expressions must not be represented here.
#[allow(dead_code)]
pub(crate) enum PruneOp {
    Eq(crate::types::Cell),
    Lt(crate::types::Cell),
    Le(crate::types::Cell),
    Gt(crate::types::Cell),
    Ge(crate::types::Cell),
    IsNull,
    IsNotNull,
}

#[allow(dead_code)]
pub(crate) struct PrunePredicate {
    pub(crate) column_id: u32,
    pub(crate) kind: crate::types::Kind,
    pub(crate) op: PruneOp,
}

impl PrunePredicate {
    /// Use only a unique entry for the exact column and snapshot schema.
    #[allow(dead_code)]
    pub(crate) fn may_match_block(
        &self,
        block: &super::column_catalog::BlockMeta,
        schema: &super::column_catalog::SchemaVersion,
    ) -> bool {
        if block.schema_version != schema.version
            || !schema
                .columns
                .iter()
                .any(|c| c.id == self.column_id && c.field.kind == self.kind)
            || !block.columns.iter().any(|c| c.column_id == self.column_id)
        {
            return true;
        }
        let mut entries = block
            .column_statistics
            .iter()
            .filter(|s| s.column_id == self.column_id);
        let Some(entry) = entries.next() else {
            return true;
        };
        if entries.next().is_some() || entry.schema_version != block.schema_version {
            return true;
        }
        self.may_match(block.rows, Some(&entry.payload))
    }

    /// `encoded_stats` must be for this exact block, column, schema and kind,
    /// atomically published with the column. Existing BlockMeta.statistics has
    /// no column identity and must not be passed here without such a contract.
    /// Missing, invalid, wrong-row-count or unsupported statistics retain the block.
    /// Column identity and kind cannot be inferred from the encoded bytes.
    #[allow(dead_code)]
    pub(crate) fn may_match(&self, rows: u32, encoded_stats: Option<&[u8]>) -> bool {
        use super::column_format as format;
        use crate::types::{Cell, Kind};
        let Some(stats) = encoded_stats.and_then(|s| format::decode_stats(s, rows).ok()) else {
            return true;
        };
        match &self.op {
            PruneOp::IsNull => stats.may_be_null(),
            PruneOp::IsNotNull => stats.may_be_non_null(),
            op => {
                let value = match op {
                    PruneOp::Eq(v)
                    | PruneOp::Lt(v)
                    | PruneOp::Le(v)
                    | PruneOp::Gt(v)
                    | PruneOp::Ge(v) => v,
                    _ => unreachable!(),
                };
                // Only exact integer comparisons are established here. In
                // particular, text collations and mixed numeric coercions are
                // not inferred from the storage representation.
                if !matches!(
                    (&self.kind, value),
                    (Kind::Int, Cell::Int(_)) | (Kind::Uint64, Cell::UInt(_))
                ) {
                    return true;
                }
                let Ok(key) = format::sort_key_field(&self.kind, value) else {
                    return true;
                };
                match op {
                    PruneOp::Eq(_) => {
                        stats.may_intersect(Some((&key, true)), Some((&key, true)))
                            && stats.may_contain(&key)
                    }
                    PruneOp::Lt(_) => stats.may_intersect(None, Some((&key, false))),
                    PruneOp::Le(_) => stats.may_intersect(None, Some((&key, true))),
                    PruneOp::Gt(_) => stats.may_intersect(Some((&key, false)), None),
                    PruneOp::Ge(_) => stats.may_intersect(Some((&key, true)), None),
                    _ => unreachable!(),
                }
            }
        }
    }
}

#[derive(Default)]
pub(crate) struct ScanInputs {
    pub(crate) coverage: std::collections::BTreeMap<u64, Vec<Coverage>>,
    pub(crate) deltas: Vec<DeltaRow>,
}

#[derive(Default, Debug)]
pub(crate) struct ReadTrace {
    pub(crate) blocks: Vec<u64>,
    pub(crate) columns: Vec<(u64, u32)>,
}

pub(crate) struct ScanRequest<'a> {
    pub(crate) schema: &'a crate::types::Schema,
    pub(crate) projection: &'a [bool],
    pub(crate) predicate_columns: &'a [bool],
    pub(crate) inputs: &'a ScanInputs,
    pub(crate) budget: usize,
    pub(crate) cancel: &'a AtomicBool,
}

/// Scan immutable blocks from the catalog and independently supplied deltas.
/// `may_match` is a conservative metadata-only test; use
/// `PrunePredicate::may_match_block` with this view's catalog schema for bound
/// column statistics. `predicate` is evaluated as a residual. Inputs must include all visible
/// coverage/deltas for this snapshot, including those whose old block is pruned.
/// Versions moved into this layout must be removed from the delta input by the
/// location owner; equal-version relocation is not a replacement.
#[allow(dead_code)]
pub(crate) fn scan(
    view: &super::column_mvcc::ReadView<'_>,
    tenant: u64,
    table: u64,
    request: ScanRequest<'_>,
    mut may_match: impl FnMut(&super::column_catalog::BlockMeta) -> Result<bool>,
    mut predicate: impl FnMut(&[crate::types::Cell]) -> Result<bool>,
    mut emit: impl FnMut(crate::batch::DataBatch) -> Result<bool>,
) -> Result<ReadTrace> {
    use super::{column_catalog as catalog, column_format as format};
    use crate::batch::{BATCH_ROWS, DataBatch};
    use crate::types::{Cell, Kind};
    use std::collections::BTreeMap;

    let ScanRequest {
        schema,
        projection,
        predicate_columns,
        inputs,
        budget,
        cancel,
    } = request;
    check_cancel(cancel)?;
    if projection.len() != schema.fields.len() || predicate_columns.len() != schema.fields.len() {
        return Err(corrupt("invalid column scan projection"));
    }
    let catalog = catalog::catalog_snapshot(view.snapshot(), tenant, table).map_err(storage)?;
    if catalog.schema.columns.len() != schema.fields.len()
        || catalog
            .schema
            .columns
            .iter()
            .zip(&schema.fields)
            .any(|(c, f)| c.field.name != f.name || c.field.kind != f.kind)
    {
        return Err(corrupt("column scan schema mismatch"));
    }
    let mut trace = ReadTrace::default();
    let mut pages = catalog.block_pages();
    loop {
        check_cancel(cancel)?;
        // Bound metadata held at once; catalog validates completeness on last page.
        let page = pages.next_page(1).map_err(storage)?;
        let Some(block) = page.into_iter().next() else {
            break;
        };
        if block.schema_version != catalog.schema.version {
            return Err(corrupt("historical column schema mapping is unavailable"));
        }
        if !may_match(&block)? {
            continue;
        }
        trace.blocks.push(block.block_id);
        let mut used = 0usize;
        let mut load = |id: u32, kind: &Kind| -> Result<Vec<Cell>> {
            check_cancel(cancel)?;
            let reference = block
                .columns
                .iter()
                .find(|c| c.column_id == id)
                .ok_or_else(|| corrupt("missing block column reference"))?;
            let remaining = budget
                .checked_sub(used)
                .ok_or_else(|| crate::types::Error::resource("column scan budget exceeded"))?;
            let bytes = catalog::read_column(
                view.snapshot(),
                tenant,
                table,
                block.block_id,
                reference,
                remaining,
            )
            .map_err(storage)?;
            // Decoder checks its peak expansion against the remaining budget. Charge
            // its conservative estimate while the decoded vectors remain live.
            if bytes.len() < 32 {
                return Err(corrupt("invalid column header"));
            }
            let uncompressed = u32::from_le_bytes(bytes[24..28].try_into().unwrap()) as usize;
            let cost = (block.rows as usize)
                .checked_mul(std::mem::size_of::<Cell>())
                .and_then(|v| uncompressed.checked_mul(2).and_then(|u| v.checked_add(u)))
                .and_then(|v| v.checked_add(bytes.len()))
                .ok_or_else(|| crate::types::Error::resource("column scan budget overflow"))?;
            if cost > remaining {
                return Err(crate::types::Error::resource("column scan budget exceeded"));
            }
            let values = format::decode_column_bounded(
                kind,
                block.schema_version,
                &bytes,
                remaining - bytes.len(),
            )?;
            if values.len() != block.rows as usize {
                return Err(corrupt("column row count mismatch"));
            }
            used += cost;
            trace.columns.push((block.block_id, id));
            Ok(values)
        };
        let ids = load(format::ROW_ID_COLUMN, &Kind::Uint64)?;
        let versions = load(format::BEGIN_SEQ_COLUMN, &Kind::Uint64)?;
        let mut base = Vec::with_capacity(block.rows as usize);
        for (id, seq) in ids.into_iter().zip(versions) {
            match (id, seq) {
                (Cell::UInt(row_id), Cell::UInt(begin_seq)) => {
                    base.push(BaseVersion { row_id, begin_seq })
                }
                _ => return Err(corrupt("invalid internal column value")),
            }
        }
        let mut selected: Vec<u32> = (0..block.rows).collect();
        retain_visible_base(
            &base,
            &mut selected,
            inputs
                .coverage
                .get(&block.block_id)
                .map_or(&[], Vec::as_slice),
            &[],
            view.read_seq,
            cancel,
        )?;
        let mut columns: Vec<Option<Vec<Cell>>> = (0..schema.fields.len()).map(|_| None).collect();
        for (i, required) in predicate_columns.iter().enumerate() {
            if *required && !selected.is_empty() {
                columns[i] = Some(load(catalog.schema.columns[i].id, &schema.fields[i].kind)?);
            }
        }
        let mut row = vec![Cell::Null; schema.fields.len()];
        let mut filtered = Vec::with_capacity(selected.len());
        for offset in selected {
            check_cancel(cancel)?;
            for (i, col) in columns.iter().enumerate() {
                if let Some(col) = col {
                    row[i] = col[offset as usize].clone();
                }
            }
            if predicate(&row)? {
                filtered.push(offset);
            }
        }
        for (i, required) in projection.iter().enumerate() {
            if *required && columns[i].is_none() && !filtered.is_empty() {
                columns[i] = Some(load(catalog.schema.columns[i].id, &schema.fields[i].kind)?);
            }
        }
        let mut batch = DataBatch::new_empty(schema, Some(projection))?;
        for offset in filtered {
            check_cancel(cancel)?;
            for (i, required) in projection.iter().enumerate() {
                if *required {
                    batch
                        .push_projected_value(i, &columns[i].as_ref().unwrap()[offset as usize])?;
                }
            }
            batch.finish_projected_row();
            if batch.rows() == BATCH_ROWS {
                if !emit(batch)? {
                    return Ok(trace);
                }
                batch = DataBatch::new_empty(schema, Some(projection))?;
            }
        }
        if batch.rows() != 0 && !emit(batch)? {
            return Ok(trace);
        }
    }
    // Independently evaluate deltas, including when all old blocks were pruned.
    let mut latest: BTreeMap<u64, &DeltaRow> = BTreeMap::new();
    for delta in &inputs.deltas {
        check_cancel(cancel)?;
        if delta.begin_seq > view.read_seq {
            continue;
        }
        if let Some(old) = latest.get(&delta.row_id) {
            if old.begin_seq == delta.begin_seq {
                return Err(corrupt("duplicate delta version"));
            }
            if old.begin_seq > delta.begin_seq {
                continue;
            }
        }
        latest.insert(delta.row_id, delta);
    }
    let mut batch = DataBatch::new_empty(schema, Some(projection))?;
    for delta in latest.values() {
        check_cancel(cancel)?;
        let Some(row) = &delta.row else { continue };
        if row.len() != schema.fields.len() {
            return Err(corrupt("invalid delta row width"));
        }
        if !predicate(row)? {
            continue;
        }
        for (i, required) in projection.iter().enumerate() {
            if *required {
                batch.push_projected_value(i, &row[i])?;
            }
        }
        batch.finish_projected_row();
        if batch.rows() == BATCH_ROWS {
            if !emit(batch)? {
                return Ok(trace);
            }
            batch = DataBatch::new_empty(schema, Some(projection))?;
        }
    }
    if batch.rows() != 0 {
        emit(batch)?;
    }
    Ok(trace)
}

#[cfg(test)]
mod rocks_scan_tests {
    use super::*;
    use crate::kv::Database;
    use crate::storage::{column_catalog as catalog, column_format as format, column_mvcc as mvcc};
    use crate::types::{Cell, Field, Kind, Schema};
    use std::sync::atomic::Ordering;

    #[test]
    fn bound_statistics_are_conservative_and_use_null_range_and_bloom() {
        use PruneOp::*;
        let encoded =
            format::encode_column(&Kind::Int, 1, &[Cell::Int(1), Cell::Null, Cell::Int(100)])
                .unwrap();
        let bytes = format::encode_stats(&encoded.stats).unwrap();
        let check = |op| {
            PrunePredicate {
                column_id: 2,
                kind: Kind::Int,
                op,
            }
            .may_match(3, Some(&bytes))
        };
        assert!(check(IsNull));
        assert!(check(IsNotNull));
        assert!(check(Eq(Cell::Int(1))));
        assert!(!check(Lt(Cell::Int(1))));
        assert!(check(Le(Cell::Int(1))));
        assert!(!check(Gt(Cell::Int(100))));
        assert!(check(Ge(Cell::Int(100))));
        // Probe a gap inside the ZoneMap and find a definite Bloom miss.
        assert!((2..100).any(|n| !check(Eq(Cell::Int(n)))));
        let pred = PrunePredicate {
            column_id: 2,
            kind: Kind::Int,
            op: Eq(Cell::Int(999)),
        };
        assert!(pred.may_match(3, None));
        assert!(pred.may_match(4, Some(&bytes)));
        let mut corrupt = bytes.clone();
        corrupt[4] ^= 1;
        assert!(pred.may_match(3, Some(&corrupt)));
        let mixed = PrunePredicate {
            column_id: 2,
            kind: Kind::Int,
            op: Eq(Cell::UInt(999)),
        };
        assert!(mixed.may_match(3, Some(&bytes)));
        let nulls = format::encode_column(&Kind::Int, 1, &[Cell::Null, Cell::Null]).unwrap();
        let null_bytes = format::encode_stats(&nulls.stats).unwrap();
        assert!(
            !PrunePredicate {
                column_id: 2,
                kind: Kind::Int,
                op: IsNotNull
            }
            .may_match(2, Some(&null_bytes))
        );
        assert!(
            !PrunePredicate {
                column_id: 2,
                kind: Kind::Int,
                op: Eq(Cell::Int(1))
            }
            .may_match(2, Some(&null_bytes))
        );
        assert!(
            PrunePredicate {
                column_id: 2,
                kind: Kind::Int,
                op: IsNull
            }
            .may_match(2, Some(&null_bytes))
        );
    }

    #[test]
    fn real_catalog_pruning_projection_and_independent_delta() {
        let dir = std::env::temp_dir().join(format!("mors-column-read-{}", std::process::id()));
        let db = Database::builder().create(&dir).unwrap();
        let publisher = mvcc::Publisher::open(&db).unwrap();
        let mut fields: Vec<Field> = ["k", "v", "unused"]
            .iter()
            .map(|name| {
                serde_json::from_value(
                    serde_json::json!({"name": name, "kind": "Int", "nullable": true}),
                )
                .unwrap()
            })
            .collect();
        for (name, kind) in [
            ("bytes", Kind::Binary),
            ("wide", Kind::Decimal(65, 2)),
            ("json", Kind::Json),
            ("vec", Kind::Vector64(2)),
        ] {
            fields.push(
                serde_json::from_value(
                    serde_json::json!({"name": name, "kind": kind, "nullable": true}),
                )
                .unwrap(),
            );
        }
        let schema: Schema =
            serde_json::from_value(serde_json::json!({"fields": fields, "primary": null})).unwrap();
        let cs = catalog::SchemaVersion::new(1, schema.fields.clone(), vec![]).unwrap();
        let stats = std::cell::RefCell::new(std::collections::BTreeMap::new());
        let make_block = |tx: &crate::kv::WriteTransaction,
                          id,
                          rows: Vec<Vec<Cell>>|
         -> std::io::Result<catalog::BlockMeta> {
            let mut refs = Vec::new();
            for (col, values) in rows.iter().enumerate() {
                let kind = match col {
                    0 | 1 => Kind::Uint64,
                    2..=4 => Kind::Int,
                    5 => Kind::Binary,
                    6 => Kind::Decimal(65, 2),
                    7 => Kind::Json,
                    8 => Kind::Vector64(2),
                    _ => unreachable!(),
                };
                let encoded = format::encode_column(&kind, 1, values).unwrap();
                stats.borrow_mut().insert(
                    (id, col as u32),
                    format::encode_stats(&encoded.stats).unwrap(),
                );
                let payload = encoded.bytes;
                tx.column_put(format::column_key(1, 2, id, col as u32), &payload)?;
                refs.push(catalog::ColumnRef {
                    column_id: col as u32,
                    bytes: payload.len() as u64,
                    checksum: crc32fast::hash(&payload),
                });
            }
            Ok(catalog::BlockMeta {
                block_id: id,
                schema_version: 1,
                rows: 2,
                encoded_bytes: refs.iter().map(|v| v.bytes).sum(),
                min_sort_key: None,
                max_sort_key: None,
                coverage_token: None,
                statistics: None,
                filter: None,
                column_statistics: Vec::new(),
                columns: refs,
            })
        };
        assert!(matches!(
            publisher.publish(1, None, None, |tx, seq| {
                catalog::create(tx, 1, 2, &cs)?;
                let block = make_block(
                    tx,
                    10,
                    vec![
                        vec![Cell::UInt(5), Cell::UInt(6)],
                        vec![Cell::UInt(seq), Cell::UInt(seq)],
                        vec![Cell::Int(1), Cell::Int(2)],
                        vec![Cell::Int(11), Cell::Int(22)],
                        vec![Cell::Int(111), Cell::Int(222)],
                        vec![Cell::Binary(vec![0, 255]), Cell::Null],
                        vec![
                            Cell::Decimal("1234567890123456789012345678901234567890.10".into()),
                            Cell::Null,
                        ],
                        vec![Cell::Json("{\"v\":1}".into()), Cell::Null],
                        vec![Cell::Vector64(vec![1.0, 2.0]), Cell::Null],
                    ],
                )?;
                catalog::publish(tx, 1, 2, 0, &cs, &[block])
            }),
            mvcc::CommitOutcome::Committed(1)
        ));
        let old = publisher.read_view().unwrap();
        assert!(matches!(
            publisher.publish(2, None, None, |_, _| Ok(())),
            mvcc::CommitOutcome::Committed(2)
        ));
        let view = publisher.read_view().unwrap();
        let inputs = ScanInputs {
            coverage: [(
                10,
                vec![
                    Coverage {
                        offset: 0,
                        row_id: 5,
                        begin_seq: 2,
                    },
                    Coverage {
                        offset: 1,
                        row_id: 6,
                        begin_seq: 2,
                    },
                ],
            )]
            .into_iter()
            .collect(),
            deltas: vec![
                DeltaRow {
                    row_id: 5,
                    begin_seq: 2,
                    row: Some(vec![
                        Cell::Int(9),
                        Cell::Int(99),
                        Cell::Int(999),
                        Cell::Binary(vec![7]),
                        Cell::Decimal("1.00".into()),
                        Cell::Json("{}".into()),
                        Cell::Vector64(vec![3.0, 4.0]),
                    ]),
                },
                DeltaRow {
                    row_id: 6,
                    begin_seq: 2,
                    row: None,
                },
            ],
        };
        let cancel = AtomicBool::new(false);
        let mut output = Vec::new();
        let trace = scan(
            &old,
            1,
            2,
            ScanRequest {
                schema: &schema,
                projection: &[false, true, false, false, false, false, false],
                predicate_columns: &[true, false, false, false, false, false, false],
                inputs: &inputs,
                budget: 1_000_000,
                cancel: &cancel,
            },
            |_| Ok(true),
            |r| Ok(matches!(r[0], Cell::Int(n) if n >= 2)),
            |b| {
                for i in 0..b.rows() {
                    output.push(b.row(i).value(1)?.into_cell());
                }
                Ok(true)
            },
        )
        .unwrap();
        assert_eq!(output, vec![Cell::Int(22)]);
        assert_eq!(trace.blocks, vec![10]);
        assert_eq!(trace.columns, vec![(10, 0), (10, 1), (10, 2), (10, 3)]);
        output.clear();
        scan(
            &view,
            1,
            2,
            ScanRequest {
                schema: &schema,
                projection: &[false, true, false, false, false, false, false],
                predicate_columns: &[false, false, false, false, false, false, false],
                inputs: &inputs,
                budget: 1_000_000,
                cancel: &cancel,
            },
            |_| Ok(true),
            |_| Ok(true),
            |batch| {
                for i in 0..batch.rows() {
                    output.push(batch.row(i).value(1)?.into_cell());
                }
                Ok(true)
            },
        )
        .unwrap();
        assert_eq!(output, vec![Cell::Int(99)]); // update survives; deleted base is suppressed
        output.clear();
        let prune = PrunePredicate {
            column_id: 2,
            kind: Kind::Int,
            op: PruneOp::Eq(Cell::Int(9)),
        };
        let trace = scan(
            &view,
            1,
            2,
            ScanRequest {
                schema: &schema,
                projection: &[false, true, false, false, false, false, false],
                predicate_columns: &[true, false, false, false, false, false, false],
                inputs: &inputs,
                budget: 1_000_000,
                cancel: &cancel,
            },
            |block| {
                Ok(prune.may_match(
                    block.rows,
                    stats
                        .borrow()
                        .get(&(block.block_id, prune.column_id))
                        .map(Vec::as_slice),
                ))
            },
            |r| Ok(matches!(r[0], Cell::Int(9))),
            |b| {
                output.push(b.row(0).value(1)?.into_cell());
                Ok(true)
            },
        )
        .unwrap();
        assert!(trace.blocks.is_empty());
        assert!(trace.columns.is_empty());
        assert_eq!(output, vec![Cell::Int(99)]);
        // Backpressure stops after the first full batch, even with more deltas.
        let many = ScanInputs {
            deltas: (0..(crate::batch::BATCH_ROWS + 1))
                .map(|i| DeltaRow {
                    row_id: i as u64 + 100,
                    begin_seq: 1,
                    row: Some(vec![
                        Cell::Int(i as i64),
                        Cell::Int(i as i64),
                        Cell::Null,
                        Cell::Null,
                        Cell::Null,
                        Cell::Null,
                        Cell::Null,
                    ]),
                })
                .collect(),
            ..Default::default()
        };
        let mut batches = Vec::new();
        let trace = scan(
            &view,
            1,
            2,
            ScanRequest {
                schema: &schema,
                projection: &[false, true, false, false, false, false, false],
                predicate_columns: &[false, false, false, false, false, false, false],
                inputs: &many,
                budget: 1_000_000,
                cancel: &cancel,
            },
            |_| Ok(false),
            |_| Ok(true),
            |batch| {
                batches.push(batch.rows());
                Ok(false)
            },
        )
        .unwrap();
        assert_eq!(batches, vec![crate::batch::BATCH_ROWS]);
        assert!(trace.blocks.is_empty() && trace.columns.is_empty());
        output.clear();
        let mut wide_rows = Vec::new();
        let trace = scan(
            &old,
            1,
            2,
            ScanRequest {
                schema: &schema,
                projection: &[false, false, false, true, true, true, true],
                predicate_columns: &[true, false, false, false, false, false, false],
                inputs: &ScanInputs::default(),
                budget: 1_000_000,
                cancel: &cancel,
            },
            |_| Ok(true),
            |row| Ok(matches!(row[0], Cell::Int(1 | 2))),
            |batch| {
                for i in 0..batch.rows() {
                    wide_rows.push(
                        (3..7)
                            .map(|c| batch.row(i).value(c).unwrap().into_cell())
                            .collect::<Vec<_>>(),
                    );
                }
                Ok(true)
            },
        )
        .unwrap();
        assert_eq!(
            wide_rows,
            vec![
                vec![
                    Cell::Binary(vec![0, 255]),
                    Cell::Decimal("1234567890123456789012345678901234567890.10".into()),
                    Cell::Json("{\"v\":1}".into()),
                    Cell::Vector64(vec![1.0, 2.0])
                ],
                vec![Cell::Null, Cell::Null, Cell::Null, Cell::Null]
            ]
        );
        assert_eq!(
            trace.columns,
            vec![
                (10, 0),
                (10, 1),
                (10, 2),
                (10, 5),
                (10, 6),
                (10, 7),
                (10, 8)
            ]
        );
        scan(
            &old,
            1,
            2,
            ScanRequest {
                schema: &schema,
                projection: &[false, true, false, false, false, false, false],
                predicate_columns: &[true, false, false, false, false, false, false],
                inputs: &inputs,
                budget: 1_000_000,
                cancel: &cancel,
            },
            |_| Ok(true),
            |_| Ok(true),
            |b| {
                for i in 0..b.rows() {
                    output.push(b.row(i).value(1)?.into_cell());
                }
                Ok(true)
            },
        )
        .unwrap();
        assert_eq!(output, vec![Cell::Int(11), Cell::Int(22)]);
        assert!(
            scan(
                &view,
                1,
                2,
                ScanRequest {
                    schema: &schema,
                    projection: &[true, true, true, true, true, true, true],
                    predicate_columns: &[false, false, false, false, false, false, false],
                    inputs: &inputs,
                    budget: 1,
                    cancel: &cancel
                },
                |_| Ok(true),
                |_| Ok(true),
                |_| Ok(true),
            )
            .is_err()
        );
        assert_eq!(
            scan(
                &old,
                1,
                2,
                ScanRequest {
                    schema: &schema,
                    projection: &[false, true, false, false, false, false, false],
                    predicate_columns: &[false, false, false, false, false, false, false],
                    inputs: &ScanInputs::default(),
                    budget: 1_000_000,
                    cancel: &cancel
                },
                |_| Ok(true),
                |_| Ok(true),
                |_| {
                    cancel.store(true, Ordering::Release);
                    Ok(true)
                },
            )
            .unwrap_err()
            .code,
            1317
        );
        cancel.store(true, Ordering::Release);
        assert_eq!(
            scan(
                &view,
                1,
                2,
                ScanRequest {
                    schema: &schema,
                    projection: &[true, true, true, true, true, true, true],
                    predicate_columns: &[false, false, false, false, false, false, false],
                    inputs: &inputs,
                    budget: 1_000_000,
                    cancel: &cancel
                },
                |_| Ok(true),
                |_| Ok(true),
                |_| Ok(true),
            )
            .unwrap_err()
            .code,
            1317
        );
        drop(view);
        drop(old);
        drop(db);
        std::fs::remove_dir_all(dir).unwrap();
    }
}
