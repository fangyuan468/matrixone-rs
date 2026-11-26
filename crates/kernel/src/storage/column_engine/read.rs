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

/// Scan immutable blocks from the catalog and independently supplied deltas.
/// `may_match` is a conservative metadata-only test; `predicate` is evaluated
/// again by the execution owner as a residual. Inputs must include all visible
/// coverage/deltas for this snapshot, including those whose old block is pruned.
/// Versions moved into this layout must be removed from the delta input by the
/// location owner; equal-version relocation is not a replacement.
#[allow(dead_code)]
pub(crate) fn scan(
    view: &super::column_mvcc::ReadView,
    tenant: u64,
    table: u64,
    schema: &crate::types::Schema,
    projection: &[bool],
    predicate_columns: &[bool],
    inputs: &ScanInputs,
    budget: usize,
    cancel: &AtomicBool,
    mut may_match: impl FnMut(&super::column_catalog::BlockMeta) -> Result<bool>,
    mut predicate: impl FnMut(&[crate::types::Cell]) -> Result<bool>,
    mut emit: impl FnMut(crate::batch::DataBatch) -> Result<bool>,
) -> Result<ReadTrace> {
    use super::{column_catalog as catalog, column_format as format};
    use crate::batch::{BATCH_ROWS, DataBatch};
    use crate::types::{Cell, Kind};
    use std::collections::BTreeMap;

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
        if !may_match(&block)? {
            continue;
        }
        if block.schema_version != catalog.schema.version {
            return Err(corrupt("historical column schema mapping is unavailable"));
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
    fn real_catalog_pruning_projection_and_independent_delta() {
        let dir = std::env::temp_dir().join(format!("mors-column-read-{}", std::process::id()));
        let db = Database::builder().create(&dir).unwrap();
        let publisher = mvcc::Publisher::open(&db).unwrap();
        let fields: Vec<Field> = ["k", "v", "unused"]
            .iter()
            .map(|name| {
                serde_json::from_value(
                    serde_json::json!({"name": name, "kind": "Int", "nullable": true}),
                )
                .unwrap()
            })
            .collect();
        let schema: Schema =
            serde_json::from_value(serde_json::json!({"fields": fields, "primary": null})).unwrap();
        let cs = catalog::SchemaVersion::new(1, schema.fields.clone(), vec![]).unwrap();
        let make_block = |tx: &crate::kv::WriteTransaction,
                          id,
                          rows: Vec<Vec<Cell>>|
         -> std::io::Result<catalog::BlockMeta> {
            let mut refs = Vec::new();
            for (col, values) in rows.iter().enumerate() {
                let kind = if col < 2 { Kind::Uint64 } else { Kind::Int };
                let payload = format::encode_column(&kind, 1, values).unwrap().bytes;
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
                vec![Coverage {
                    offset: 0,
                    row_id: 5,
                    begin_seq: 2,
                }],
            )]
            .into_iter()
            .collect(),
            deltas: vec![DeltaRow {
                row_id: 5,
                begin_seq: 2,
                row: Some(vec![Cell::Int(9), Cell::Int(99), Cell::Int(999)]),
            }],
        };
        let cancel = AtomicBool::new(false);
        let mut output = Vec::new();
        let trace = scan(
            &view,
            1,
            2,
            &schema,
            &[false, true, false],
            &[true, false, false],
            &inputs,
            1_000_000,
            &cancel,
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
        assert_eq!(output, vec![Cell::Int(22), Cell::Int(99)]);
        assert_eq!(trace.columns, vec![(10, 0), (10, 1), (10, 2), (10, 3)]);
        output.clear();
        let trace = scan(
            &view,
            1,
            2,
            &schema,
            &[false, true, false],
            &[true, false, false],
            &inputs,
            1_000_000,
            &cancel,
            |_| Ok(false),
            |r| Ok(matches!(r[0], Cell::Int(9))),
            |b| {
                output.push(b.row(0).value(1)?.into_cell());
                Ok(true)
            },
        )
        .unwrap();
        assert!(trace.columns.is_empty());
        assert_eq!(output, vec![Cell::Int(99)]);
        output.clear();
        scan(
            &old,
            1,
            2,
            &schema,
            &[false, true, false],
            &[true, false, false],
            &inputs,
            1_000_000,
            &cancel,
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
                &schema,
                &[true, true, true],
                &[false, false, false],
                &inputs,
                1,
                &cancel,
                |_| Ok(true),
                |_| Ok(true),
                |_| Ok(true)
            )
            .is_err()
        );
        cancel.store(true, Ordering::Release);
        assert_eq!(
            scan(
                &view,
                1,
                2,
                &schema,
                &[true, true, true],
                &[false, false, false],
                &inputs,
                1_000_000,
                &cancel,
                |_| Ok(true),
                |_| Ok(true),
                |_| Ok(true)
            )
            .unwrap_err()
            .code,
            1317
        );
        drop(view);
        drop(old);
        drop(publisher);
        drop(db);
        std::fs::remove_dir_all(dir).unwrap();
    }
}
