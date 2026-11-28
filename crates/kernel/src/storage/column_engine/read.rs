//! Helpers for reading a versioned column block.
//!
//! The SQL owner must supply committed overlays from the *same* leased read
//! view and the transaction owner's final private state. SQL routing is not
//! yet connected to this internal entry point.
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
#[derive(Clone)]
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
    /// Admit only values whose encoded order and equality match SQL comparison.
    pub(crate) fn supports(kind: &crate::types::Kind, value: &crate::types::Cell) -> bool {
        use crate::types::{Cell, Kind};
        let compatible = match (kind, value) {
            (Kind::Bool, Cell::Int(v)) => matches!(v, 0 | 1),
            (Kind::Int8, Cell::Int(v)) => i8::try_from(*v).is_ok(),
            (Kind::Int16, Cell::Int(v)) => i16::try_from(*v).is_ok(),
            (Kind::Int24, Cell::Int(v)) => (-(1 << 23)..(1 << 23)).contains(v),
            (Kind::Int32, Cell::Int(v)) => i32::try_from(*v).is_ok(),
            (Kind::Int, Cell::Int(_)) | (Kind::Uint64, Cell::UInt(_)) => true,
            (Kind::Uint8, Cell::Int(v)) => u8::try_from(*v).is_ok(),
            (Kind::Uint16, Cell::Int(v)) => u16::try_from(*v).is_ok(),
            (Kind::Uint24, Cell::Int(v)) => (0..(1 << 24)).contains(v),
            (Kind::Uint32, Cell::Int(v)) => u32::try_from(*v).is_ok(),
            (Kind::Date, Cell::Date(v)) => crate::date::parse(v).as_ref() == Some(v),
            (Kind::DateTime(_), Cell::DateTime(v)) => crate::datetime::primary(v).is_ok(),
            (Kind::Timestamp(_), Cell::Timestamp(v)) => crate::timestamp::primary(v).is_ok(),
            (Kind::Time(_), Cell::Time(_)) => true,
            (Kind::Decimal(..), Cell::Decimal(_)) => true,
            (Kind::Float | Kind::Float32, Cell::Float(v)) => v.is_finite(),
            (kind, Cell::Text(_)) if kind.is_text() => true,
            _ => false,
        };
        compatible && super::column_format::sort_key_field(kind, value).is_ok()
    }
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
                if !Self::supports(&self.kind, value) {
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

/// A committed base version, or a transaction-local insertion with no base.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct RowIdentity {
    pub(crate) row_id: u64,
    pub(crate) begin_seq: Option<u64>,
}

/// Final transaction-local state, sorted strictly by row_id. `None` row is a
/// tombstone; `begin_seq` is the committed base used by the transaction owner.
pub(crate) struct PrivateRow {
    pub(crate) row_id: u64,
    pub(crate) begin_seq: Option<u64>,
    pub(crate) row: Option<crate::types::Row>,
}

// Reserve conservative space for vector growth and cloned variable-size cells.
// The caller separately accounts for its borrowed input and allocator overhead.
fn cell_payload(cell: &crate::types::Cell) -> Result<usize> {
    use crate::types::Cell;
    Ok(match cell {
        Cell::Decimal(v)
        | Cell::Date(v)
        | Cell::DateTime(v)
        | Cell::Timestamp(v)
        | Cell::Json(v)
        | Cell::Text(v) => v.len(),
        Cell::Binary(v) => v.len(),
        Cell::Vector(v) => v
            .len()
            .checked_mul(std::mem::size_of::<f32>())
            .ok_or_else(|| crate::types::Error::resource("column scan budget overflow"))?,
        Cell::Vector64(v) => v
            .len()
            .checked_mul(std::mem::size_of::<f64>())
            .ok_or_else(|| crate::types::Error::resource("column scan budget overflow"))?,
        _ => 0,
    })
}

fn charge_batch_sizes(
    used: &mut usize,
    budget: usize,
    sizes: impl Iterator<Item = Result<usize>>,
) -> Result<()> {
    let mut cost = 2 * std::mem::size_of::<RowIdentity>();
    for size in sizes {
        let size = size?;
        cost = cost
            .checked_add(std::mem::size_of::<crate::types::Cell>())
            .and_then(|n| n.checked_add(size))
            .ok_or_else(|| crate::types::Error::resource("column scan budget overflow"))?;
    }
    *used = used
        .checked_add(
            cost.checked_mul(2)
                .ok_or_else(|| crate::types::Error::resource("column scan budget overflow"))?,
        )
        .ok_or_else(|| crate::types::Error::resource("column scan budget overflow"))?;
    if *used > budget {
        return Err(crate::types::Error::resource("column scan budget exceeded"));
    }
    Ok(())
}

fn charge_batch<'a>(
    used: &mut usize,
    budget: usize,
    values: impl Iterator<Item = &'a crate::types::Cell>,
) -> Result<()> {
    charge_batch_sizes(used, budget, values.map(cell_payload))
}

enum ScanColumn {
    Cells(Vec<crate::types::Cell>),
    Text(crate::batch::StringColumn),
    Fixed(crate::batch::CompactFixedColumn),
}

impl ScanColumn {
    fn len(&self) -> usize {
        match self {
            Self::Cells(values) => values.len(),
            Self::Text(values) => values.len(),
            Self::Fixed(values) => values.len(),
        }
    }

    fn cell(&self, offset: usize) -> Result<crate::types::Cell> {
        Ok(match self {
            Self::Cells(values) => values[offset].clone(),
            Self::Text(values) => values.get(offset)?.map_or(crate::types::Cell::Null, |v| {
                crate::types::Cell::Text(v.to_owned())
            }),
            Self::Fixed(values) => values.value(offset)?.into_cell(),
        })
    }

    fn payload(&self, offset: usize) -> Result<usize> {
        match self {
            Self::Cells(values) => cell_payload(&values[offset]),
            Self::Text(values) => Ok(values.get(offset)?.map_or(0, str::len)),
            Self::Fixed(values) => match values.value(offset)? {
                crate::batch::BatchValue::Decimal(value) => {
                    let digits = value
                        .coefficient
                        .unsigned_abs()
                        .checked_ilog10()
                        .unwrap_or(0) as usize
                        + 1;
                    let sign = usize::from(value.coefficient < 0);
                    Ok(sign
                        + if value.scale == 0 {
                            digits
                        } else if digits <= value.scale {
                            2 + value.scale
                        } else {
                            digits + 1
                        })
                }
                crate::batch::BatchValue::DateDays(_) => Ok(10),
                crate::batch::BatchValue::DecimalText(text)
                | crate::batch::BatchValue::Date(text)
                | crate::batch::BatchValue::DateTime(text)
                | crate::batch::BatchValue::Timestamp(text)
                | crate::batch::BatchValue::Text(text) => Ok(text.len()),
                crate::batch::BatchValue::Cell(cell) => cell_payload(cell),
                _ => Ok(0),
            },
        }
    }

    fn append(
        &self,
        batch: &mut crate::batch::DataBatch,
        column: usize,
        offset: usize,
    ) -> Result<()> {
        match self {
            Self::Cells(values) => batch.push_projected_value(column, &values[offset]),
            Self::Text(values) => batch.push_projected_text(column, values.get(offset)?),
            Self::Fixed(values) => batch.push_projected_fixed(column, values.value(offset)?),
        }
    }
}

#[derive(Default, Debug)]
pub(crate) struct ReadTrace {
    #[cfg(test)]
    pub(crate) blocks: Vec<u64>,
    #[cfg(test)]
    pub(crate) columns: Vec<(u64, u32)>,
    #[cfg(test)]
    pub(crate) column_bytes: usize,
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
    may_match: impl FnMut(&super::column_catalog::BlockMeta) -> Result<bool>,
    predicate: impl FnMut(&[crate::types::Cell]) -> Result<bool>,
    mut emit: impl FnMut(crate::batch::DataBatch) -> Result<bool>,
) -> Result<ReadTrace> {
    scan_rows(
        view,
        tenant,
        table,
        ScanRowsRequest {
            scan: request,
            private: &[],
            target: None,
        },
        may_match,
        predicate,
        |batch, _| emit(batch),
    )
}

pub(crate) struct ScanRowsRequest<'a> {
    pub(crate) scan: ScanRequest<'a>,
    pub(crate) private: &'a [PrivateRow],
    pub(crate) target: Option<u64>,
}

/// Read rows with stable identity; `target` restricts to one RowId, using the
/// same view, coverage, predicate and private overlay as a full scan. Ordering
/// is block/offset, then hot RowId, then private RowId; it is not SQL order.
pub(crate) fn scan_rows(
    view: &super::column_mvcc::ReadView<'_>,
    tenant: u64,
    table: u64,
    request: ScanRowsRequest<'_>,
    mut may_match: impl FnMut(&super::column_catalog::BlockMeta) -> Result<bool>,
    mut predicate: impl FnMut(&[crate::types::Cell]) -> Result<bool>,
    mut emit: impl FnMut(crate::batch::DataBatch, &[RowIdentity]) -> Result<bool>,
) -> Result<ReadTrace> {
    use super::{column_catalog as catalog, column_format as format};
    use crate::batch::{BATCH_ROWS, DataBatch};
    use crate::types::{Cell, Kind};
    use std::collections::BTreeMap;

    let ScanRowsRequest {
        scan,
        private,
        target,
    } = request;
    let ScanRequest {
        schema,
        projection,
        predicate_columns,
        inputs,
        budget,
        cancel,
    } = scan;
    check_cancel(cancel)?;
    if projection.len() != schema.fields.len() || predicate_columns.len() != schema.fields.len() {
        return Err(corrupt("invalid column scan projection"));
    }
    for (i, entry) in private.iter().enumerate() {
        check_cancel(cancel)?;
        if i > 0 && private[i - 1].row_id >= entry.row_id {
            return Err(corrupt(
                "private rows must have unique ascending identities",
            ));
        }
        if entry
            .row
            .as_ref()
            .is_some_and(|row| row.len() != schema.fields.len())
        {
            return Err(corrupt("invalid private row width"));
        }
        if entry.begin_seq.is_some_and(|seq| seq > view.read_seq) {
            return Err(corrupt("private base version is newer than read view"));
        }
    }
    let is_private = |id| {
        private
            .binary_search_by_key(&id, |entry| entry.row_id)
            .is_ok()
    };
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
    #[allow(unused_mut)]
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
        #[cfg(test)]
        crate::exec_guard::record_block_seen();
        if !may_match(&block)? {
            #[cfg(test)]
            if !crate::exec_guard::block_pruning_disabled() {
                crate::exec_guard::record_block_pruned();
                continue;
            }
            #[cfg(not(test))]
            continue;
        }
        #[cfg(test)]
        trace.blocks.push(block.block_id);
        // Bound identity/selection scratch in addition to decoded columns.
        let mut used = (block.rows as usize)
            .checked_mul(
                std::mem::size_of::<BaseVersion>()
                    + 2 * std::mem::size_of::<u32>()
                    + std::mem::size_of::<RowIdentity>(),
            )
            .ok_or_else(|| crate::types::Error::resource("column scan budget overflow"))?;
        if used > budget {
            return Err(crate::types::Error::resource("column scan budget exceeded"));
        }
        let mut load = |id: u32, kind: &Kind| -> Result<ScanColumn> {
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
            #[cfg(test)]
            {
                trace.column_bytes = trace.column_bytes.saturating_add(bytes.len());
                crate::exec_guard::record_column_read(bytes.len());
            }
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
            let values = if kind.is_text() {
                ScanColumn::Text(format::decode_text_column_bounded(
                    kind,
                    block.schema_version,
                    &bytes,
                    remaining - bytes.len(),
                )?)
            } else if crate::batch::CompactFixedColumn::new(kind, 0).is_some() {
                ScanColumn::Fixed(format::decode_fixed_column_bounded(
                    kind,
                    block.schema_version,
                    &bytes,
                    remaining - bytes.len(),
                )?)
            } else {
                ScanColumn::Cells(format::decode_column_bounded(
                    kind,
                    block.schema_version,
                    &bytes,
                    remaining - bytes.len(),
                )?)
            };
            if values.len() != block.rows as usize {
                return Err(corrupt("column row count mismatch"));
            }
            used += cost;
            #[cfg(test)]
            trace.columns.push((block.block_id, id));
            Ok(values)
        };
        let ids = load(format::ROW_ID_COLUMN, &Kind::Uint64)?;
        let versions = load(format::BEGIN_SEQ_COLUMN, &Kind::Uint64)?;
        let mut base = Vec::with_capacity(block.rows as usize);
        for offset in 0..block.rows as usize {
            match (ids.cell(offset)?, versions.cell(offset)?) {
                (Cell::UInt(row_id), Cell::UInt(begin_seq)) => {
                    base.push(BaseVersion { row_id, begin_seq })
                }
                _ => return Err(corrupt("invalid internal column value")),
            }
        }
        drop(ids);
        drop(versions);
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
        selected.retain(|offset| {
            let id = base[*offset as usize].row_id;
            !is_private(id) && target.is_none_or(|wanted| wanted == id)
        });
        let mut columns: Vec<Option<ScanColumn>> = (0..schema.fields.len()).map(|_| None).collect();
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
                    row[i] = col.cell(offset as usize)?;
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
        let mut identities = Vec::new();
        let mut batch_used = 0;
        for offset in filtered {
            check_cancel(cancel)?;
            charge_batch_sizes(
                &mut batch_used,
                budget.saturating_sub(used),
                projection
                    .iter()
                    .enumerate()
                    .filter(|(_, required)| **required)
                    .map(|(i, _)| columns[i].as_ref().unwrap().payload(offset as usize)),
            )?;
            for (i, required) in projection.iter().enumerate() {
                if *required {
                    columns[i]
                        .as_ref()
                        .unwrap()
                        .append(&mut batch, i, offset as usize)?;
                }
            }
            batch.finish_projected_row();
            let version = base[offset as usize];
            identities.push(RowIdentity {
                row_id: version.row_id,
                begin_seq: Some(version.begin_seq),
            });
            if batch.rows() == BATCH_ROWS {
                if !emit(batch, &identities)? {
                    return Ok(trace);
                }
                identities.clear();
                batch_used = 0;
                batch = DataBatch::new_empty(schema, Some(projection))?;
            }
        }
        if batch.rows() != 0 && !emit(batch, &identities)? {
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
    let mut identities = Vec::new();
    let mut batch_used = 0;
    for delta in latest.values() {
        check_cancel(cancel)?;
        if is_private(delta.row_id) || target.is_some_and(|wanted| wanted != delta.row_id) {
            continue;
        }
        let Some(row) = &delta.row else { continue };
        if row.len() != schema.fields.len() {
            return Err(corrupt("invalid delta row width"));
        }
        if !predicate(row)? {
            continue;
        }
        charge_batch(
            &mut batch_used,
            budget,
            row.iter()
                .zip(projection)
                .filter_map(|(cell, required)| required.then_some(cell)),
        )?;
        for (i, required) in projection.iter().enumerate() {
            if *required {
                batch.push_projected_value(i, &row[i])?;
            }
        }
        batch.finish_projected_row();
        identities.push(RowIdentity {
            row_id: delta.row_id,
            begin_seq: Some(delta.begin_seq),
        });
        if batch.rows() == BATCH_ROWS {
            if !emit(batch, &identities)? {
                return Ok(trace);
            }
            identities.clear();
            batch_used = 0;
            batch = DataBatch::new_empty(schema, Some(projection))?;
        }
    }
    if batch.rows() != 0 && !emit(batch, &identities)? {
        return Ok(trace);
    }
    let mut batch = DataBatch::new_empty(schema, Some(projection))?;
    identities.clear();
    batch_used = 0;
    for entry in private {
        check_cancel(cancel)?;
        if target.is_some_and(|wanted| wanted != entry.row_id) {
            continue;
        }
        let Some(row) = &entry.row else { continue };
        if !predicate(row)? {
            continue;
        }
        charge_batch(
            &mut batch_used,
            budget,
            row.iter()
                .zip(projection)
                .filter_map(|(cell, required)| required.then_some(cell)),
        )?;
        for (i, required) in projection.iter().enumerate() {
            if *required {
                batch.push_projected_value(i, &row[i])?;
            }
        }
        batch.finish_projected_row();
        identities.push(RowIdentity {
            row_id: entry.row_id,
            begin_seq: entry.begin_seq,
        });
        if batch.rows() == BATCH_ROWS {
            if !emit(batch, &identities)? {
                return Ok(trace);
            }
            identities.clear();
            batch_used = 0;
            batch = DataBatch::new_empty(schema, Some(projection))?;
        }
    }
    if batch.rows() != 0 {
        emit(batch, &identities)?;
    }
    Ok(trace)
}

#[cfg(test)]
mod rocks_scan_tests {
    use super::*;
    use crate::kv::{Database, ReadableDatabase};
    use crate::storage::{
        column_catalog as catalog, column_format as format, column_mvcc as mvcc, column_objects,
    };
    use crate::types::{Cell, Field, Kind, Schema};
    use std::sync::atomic::Ordering;

    #[test]
    fn three_predicates_only_read_wide_column_for_matching_blocks() {
        let dir = std::env::temp_dir().join(format!(
            "mors-column-late-three-predicates-{}",
            std::process::id()
        ));
        let db = Database::builder().create(&dir).unwrap();
        let publisher = mvcc::Publisher::open(&db).unwrap();
        let fields: Vec<Field> = [
            ("a", Kind::Int),
            ("b", Kind::Int),
            ("c", Kind::Int),
            ("wide", Kind::Binary),
        ]
        .into_iter()
        .map(|(name, kind)| {
            serde_json::from_value(
                serde_json::json!({"name": name, "kind": kind, "nullable": true}),
            )
            .unwrap()
        })
        .collect();
        let schema: Schema =
            serde_json::from_value(serde_json::json!({"fields": fields, "primary": null})).unwrap();
        let cs = catalog::SchemaVersion::new(1, schema.fields.clone(), vec![]).unwrap();
        let sizes = std::cell::RefCell::new(std::collections::BTreeMap::new());
        let snapshot = db.begin_read().unwrap();
        let objects =
            column_objects::ColumnObjects::open(snapshot.create_column_object_root().unwrap())
                .unwrap();
        assert!(matches!(
            publisher.publish(1, None, None, |tx, seq| {
                catalog::create(tx, 1, 2, &cs)?;
                let mut blocks = Vec::new();
                for block_id in [10u64, 11] {
                    let mut encoded = Vec::new();
                    for col in 0..6 {
                        let kind = match col {
                            0 | 1 => Kind::Uint64,
                            2..=4 => Kind::Int,
                            _ => Kind::Binary,
                        };
                        let values: Vec<Cell> = (0..128)
                            .map(|row| match col {
                                0 => Cell::UInt((block_id - 10) * 128 + row + 1),
                                1 => Cell::UInt(seq),
                                2 => Cell::Int(row as i64),
                                3 => Cell::Int(block_id as i64),
                                4 => Cell::Int((row % 7) as i64),
                                _ => Cell::Binary(vec![row as u8; 1024]),
                            })
                            .collect();
                        let payload = format::encode_column(&kind, 1, &values).unwrap().bytes;
                        sizes.borrow_mut().insert((block_id, col), payload.len());
                        encoded.push(payload);
                    }
                    let columns: Vec<_> = encoded
                        .iter()
                        .enumerate()
                        .map(|(col, bytes)| (block_id, col as u32, bytes.as_slice()))
                        .collect();
                    let ranges = objects.persist(block_id, &columns, 1_000_000)?;
                    catalog::mark_object_block(tx, 1, 2, block_id)?;
                    let mut refs = Vec::new();
                    for range in ranges {
                        tx.column_put(
                            format::column_key(1, 2, block_id, range.column_id),
                            catalog::encode_object_location(&catalog::ObjectLocation {
                                object_id: range.object_id,
                                block_id,
                                column_id: range.column_id,
                                offset: range.offset,
                                len: range.len,
                                checksum: range.checksum,
                                directory_index: range.directory_index,
                            })?,
                        )?;
                        refs.push(catalog::ColumnRef {
                            column_id: range.column_id,
                            bytes: range.len,
                            checksum: range.checksum,
                        });
                    }
                    blocks.push(catalog::BlockMeta {
                        block_id,
                        schema_version: 1,
                        rows: 128,
                        encoded_bytes: refs.iter().map(|v| v.bytes).sum(),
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
                catalog::publish(tx, 1, 2, 0, &cs, &blocks)
            }),
            mvcc::CommitOutcome::Committed(1)
        ));
        let view = publisher.read_view().unwrap();
        let cancel = AtomicBool::new(false);
        let inputs = ScanInputs::default();
        let request = || ScanRequest {
            schema: &schema,
            projection: &[false, false, false, true],
            predicate_columns: &[true, true, true, false],
            inputs: &inputs,
            budget: 4_000_000,
            cancel: &cancel,
        };
        let mut output = Vec::new();
        crate::exec_guard::reset_stats();
        let trace = scan(
            &view,
            1,
            2,
            request(),
            |_| Ok(true),
            |row| Ok(row[0] == Cell::Int(7) && row[1] == Cell::Int(10) && row[2] == Cell::Int(0)),
            |batch| {
                for row in 0..batch.rows() {
                    output.push(batch.row(row).value(3)?.into_cell());
                }
                Ok(true)
            },
        )
        .unwrap();
        assert_eq!(output, vec![Cell::Binary(vec![7; 1024])]);
        assert!(trace.columns.contains(&(10, 5)));
        assert!(!trace.columns.contains(&(11, 5)));
        let sizes = sizes.borrow();
        let expected: usize = trace.columns.iter().map(|key| sizes[key]).sum();
        assert_eq!(trace.column_bytes, expected);
        let wide_size = sizes[&(10, 5)];
        drop(sizes);
        let stats = crate::exec_guard::snapshot_stats();
        assert_eq!(stats.blocks_total, 2);
        assert_eq!(stats.columns_read, trace.columns.len());
        assert_eq!(stats.column_bytes_read, trace.column_bytes);
        crate::exec_guard::reset_stats();
        let empty = scan(
            &view,
            1,
            2,
            request(),
            |_| Ok(true),
            |_| Ok(false),
            |_| panic!("empty selection must not emit"),
        )
        .unwrap();
        assert!(empty.columns.iter().all(|(_, column)| *column != 5));
        assert_eq!(trace.column_bytes - empty.column_bytes, wide_size);
        let stats = crate::exec_guard::snapshot_stats();
        assert_eq!(stats.blocks_total, 2);
        assert_eq!(stats.columns_read, empty.columns.len());
        assert_eq!(stats.column_bytes_read, empty.column_bytes);
        eprintln!(
            "three-predicate scan: zero-match={} bytes, one-match={} bytes, wide-column={} bytes",
            empty.column_bytes, trace.column_bytes, wide_size
        );
        drop(view);
        drop(objects);
        drop(snapshot);
        drop(db);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn prune_exact_decimal_text_and_float_boundaries() {
        use PruneOp::*;
        for kind in [Kind::Decimal(10, 2), Kind::Decimal(65, 2)] {
            let values = [
                Cell::Decimal("-10.50".into()),
                Cell::Decimal("-2.10".into()),
                Cell::Decimal("1.00".into()),
            ];
            let encoded = format::encode_column(&kind, 1, &values).unwrap();
            let stats = format::encode_stats(&encoded.stats).unwrap();
            let check = |op| {
                PrunePredicate {
                    column_id: 1,
                    kind: kind.clone(),
                    op,
                }
                .may_match(3, Some(&stats))
            };
            assert!(check(Eq(Cell::Decimal("01.0".into()))));
            assert!(check(Eq(Cell::Decimal("-2.1".into()))));
            assert!(!check(Lt(Cell::Decimal("-10.50".into()))));
            assert!(check(Eq(Cell::Decimal("1.001".into())))); // nonrepresentable: keep
        }
        let encoded = format::encode_column(&Kind::Float, 1, &[Cell::Float(-0.0)]).unwrap();
        let stats = format::encode_stats(&encoded.stats).unwrap();
        for value in [0.0, -0.0, f64::NAN, f64::INFINITY] {
            assert!(
                PrunePredicate {
                    column_id: 1,
                    kind: Kind::Float,
                    op: Eq(Cell::Float(value))
                }
                .may_match(1, Some(&stats))
            );
        }
        let kind = Kind::Varchar(20);
        let encoded = format::encode_column(
            &kind,
            1,
            &[Cell::Text("A\0a".into()), Cell::Text("é".into())],
        )
        .unwrap();
        let stats = format::encode_stats(&encoded.stats).unwrap();
        assert!(
            PrunePredicate {
                column_id: 1,
                kind,
                op: Eq(Cell::Text("A\0a".into()))
            }
            .may_match(2, Some(&stats))
        );
    }

    #[test]
    fn int32_statistics_keep_out_of_range_and_handle_null_and_boundaries() {
        use PruneOp::*;
        let values = [
            Cell::Int(i32::MIN.into()),
            Cell::Null,
            Cell::Int(i32::MAX.into()),
        ];
        let encoded = format::encode_column(&Kind::Int32, 1, &values).unwrap();
        let stats = format::encode_stats(&encoded.stats).unwrap();
        let check = |op| {
            PrunePredicate {
                column_id: 2,
                kind: Kind::Int32,
                op,
            }
            .may_match(3, Some(&stats))
        };
        assert!(check(IsNull));
        assert!(check(Eq(Cell::Int(i32::MIN.into()))));
        assert!(check(Eq(Cell::Int(i32::MAX.into()))));
        assert!(!check(Lt(Cell::Int(i32::MIN.into()))));
        assert!(!check(Gt(Cell::Int(i32::MAX.into()))));
        assert!(check(Eq(Cell::Int(i64::MAX))));
        assert!(check(Eq(Cell::Int(i64::MIN))));
    }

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
        // Even a wide projection must not be read when the predicate rejects
        // every visible base row. Disable block pruning to exercise the scan.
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
            |_| Ok(false),
            |_| panic!("empty selection must not emit a batch"),
        )
        .unwrap();
        assert_eq!(trace.blocks, vec![10]);
        assert_eq!(trace.columns, vec![(10, 0), (10, 1), (10, 2)]);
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

#[cfg(test)]
mod authoritative_tests {

    #[test]
    fn sealed_sql_scan_and_composite_three_table_join() {
        use crate::engine::Engine;
        use crate::kv::{Database, ReadableDatabase};
        use crate::storage::column_layout::{SealBudget, try_auto_seal_table};
        use crate::storage::column_mvcc::CommitOutcome;
        use crate::storage::{DATABASE_FILE, View};
        let path = std::env::temp_dir().join(format!(
            "mors-column-large-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let engine = Engine::open_column_candidate(&path).unwrap();
        let mut session = engine.session();
        let sql = |session: &mut crate::engine::Session, statement: &str| {
            session
                .execute(statement, &[], false)
                .unwrap_or_else(|e| panic!("{statement}: {e:?}"))
        };
        sql(&mut session, "CREATE TABLE customer(id INT PRIMARY KEY)");
        sql(
            &mut session,
            "CREATE TABLE orders(oid INT, cid INT, PRIMARY KEY(oid,cid))",
        );
        sql(
            &mut session,
            "CREATE TABLE lineitem(oid INT, line INT, v INT, PRIMARY KEY(oid,line))",
        );
        sql(
            &mut session,
            "CREATE TABLE point_sample(id INT PRIMARY KEY, k INT, c VARCHAR(120), pad VARCHAR(60))",
        );
        sql(
            &mut session,
            "INSERT INTO point_sample VALUES (1,42,'payload','padding')",
        );
        for (table, count) in [("customer", 1500), ("orders", 15000), ("lineitem", 60000)] {
            for start in (0..count).step_by(250) {
                let rows = (start..(start + 250).min(count))
                    .map(|i| match table {
                        "customer" => format!("({i})"),
                        "orders" => format!("({i},{})", i / 10),
                        _ => format!("({},{},1)", i / 2, i % 2),
                    })
                    .collect::<Vec<_>>()
                    .join(",");
                sql(&mut session, &format!("INSERT INTO {table} VALUES {rows}"));
            }
        }
        drop(session);
        drop(engine);
        let db = Database::builder().open(path.join(DATABASE_FILE)).unwrap();
        db.enable_column_candidate();
        let snapshot = db.begin_read().unwrap();
        let schemas = {
            let view = View::Read(&snapshot, 0, None);
            let _access = view.column_access();
            ["customer", "orders", "lineitem", "point_sample"]
                .map(|name| view.schema(&format!("default.{name}")).unwrap())
        };
        drop(snapshot);
        let mut blocks = 0;
        for schema in &schemas {
            loop {
                let outcome = try_auto_seal_table(
                    &db,
                    0,
                    schema.id.unwrap(),
                    &schema.primary,
                    256,
                    1,
                    SealBudget {
                        max_rows: 256,
                        max_bytes: 1024 * 1024,
                        max_blocks: 1024,
                    },
                )
                .unwrap();
                match outcome {
                    Some(CommitOutcome::Committed(_)) => blocks += 1,
                    None => break,
                    Some(CommitOutcome::Rejected(error) | CommitOutcome::Unknown(error)) => {
                        panic!("seal failed: {error}")
                    }
                }
            }
        }
        let snapshot = db.begin_read().unwrap();
        let read = mvcc::ReadView::borrow_snapshot(&snapshot).unwrap();
        for schema in &schemas {
            let inputs =
                layout::scan_inputs(&read, 0, schema.id.unwrap(), 100_000, 16 * 1024 * 1024)
                    .unwrap();
            assert!(inputs.deltas.is_empty());
        }
        let lineitem_catalog =
            catalog::catalog_snapshot(&snapshot, 0, schemas[2].id.unwrap()).unwrap();
        assert!(lineitem_catalog.block_count >= 2);
        let mut pages = lineitem_catalog.block_pages();
        let mut lineitem_bytes = 0u64;
        loop {
            let page = pages.next_page(128).unwrap();
            if page.is_empty() {
                break;
            }
            lineitem_bytes += page.iter().map(|block| block.encoded_bytes).sum::<u64>();
        }
        assert!(lineitem_bytes > 1024 * 1024);
        let root = snapshot.column_object_root().unwrap();
        let total: u64 = std::fs::read_dir(root)
            .unwrap()
            .map(|e| e.unwrap().metadata().unwrap().len())
            .sum();
        assert!(total > 1024 * 1024);
        drop(read);
        drop(snapshot);
        drop(db);
        let engine = Engine::open_column_candidate(&path).unwrap();
        let mut session = engine.session();
        layout::POINT_COLUMN_TRACE.with(|trace| trace.borrow_mut().clear());
        assert_eq!(
            sql(&mut session, "SELECT k FROM point_sample WHERE id=1").rows,
            vec![vec![Cell::Int(42)]]
        );
        layout::POINT_COLUMN_TRACE.with(|trace| assert_eq!(&*trace.borrow(), &[0, 1, 2, 3]));
        assert_eq!(
            sql(&mut session, "SELECT COUNT(*), SUM(v) FROM lineitem").rows,
            vec![vec![Cell::Int(60000), Cell::Int(60000)]]
        );
        assert_eq!(
            sql(
                &mut session,
                "SELECT COUNT(*), SUM(v) FROM lineitem WHERE oid < 100"
            )
            .rows,
            vec![vec![Cell::Int(200), Cell::Int(200)]]
        );
        let started = std::time::Instant::now();
        assert_eq!(
            sql(
                &mut session,
                "SELECT line, COUNT(*), SUM(v) FROM lineitem WHERE oid < 20000 GROUP BY line ORDER BY line"
            )
            .rows,
            vec![
                vec![Cell::Int(0), Cell::Int(20000), Cell::Int(20000)],
                vec![Cell::Int(1), Cell::Int(20000), Cell::Int(20000)],
            ]
        );
        println!(
            "sealed 60000-row filter/group aggregate: {:?}",
            started.elapsed()
        );
        assert_eq!(
            sql(
                &mut session,
                "SELECT line, COUNT(*), COUNT(*) FROM lineitem WHERE oid < 20000 GROUP BY line ORDER BY line"
            )
            .rows,
            vec![
                vec![Cell::Int(0), Cell::Int(20000), Cell::Int(20000)],
                vec![Cell::Int(1), Cell::Int(20000), Cell::Int(20000)],
            ]
        );
        crate::join::BATCH_PROBE_TRACE.with(|trace| *trace.borrow_mut() = (0, 0, 0));
        let started = std::time::Instant::now();
        let rows = sql(&mut session, "SELECT c.id, SUM(l.v) FROM customer c JOIN orders o ON c.id=o.cid JOIN lineitem l ON o.oid=l.oid WHERE c.id<100 GROUP BY c.id ORDER BY c.id LIMIT 10").rows;
        let expected = (0..10)
            .map(|i| vec![Cell::Int(i), Cell::Int(20)])
            .collect::<Vec<_>>();
        assert_eq!(rows, expected);
        assert!(crate::join::BATCH_PROBE_TRACE.with(|trace| trace.borrow().0) > 0);
        println!(
            "sealed SQL join: {blocks} manual seals, {total} bytes, {:?}",
            started.elapsed()
        );
        drop(session);
        drop(engine);
        std::fs::remove_dir_all(path).unwrap();
    }

    use super::*;
    use crate::kv::{Database, ReadableDatabase};
    use crate::storage::{column_catalog as catalog, column_layout as layout, column_mvcc as mvcc};
    use crate::types::{Cell, Field, Schema};

    #[test]
    fn many_object_blocks_stream_under_per_block_budget() {
        use crate::storage::{column_format as format, column_objects};
        let dir = std::env::temp_dir().join(format!(
            "mors-stream-blocks-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let db = Database::builder().create(&dir).unwrap();
        let publisher = mvcc::Publisher::open(&db).unwrap();
        let field: Field =
            serde_json::from_value(serde_json::json!({"name":"v","kind":"Int","nullable":false}))
                .unwrap();
        let wide: Field = serde_json::from_value(
            serde_json::json!({"name":"wide","kind":"Text","nullable":false}),
        )
        .unwrap();
        let amount: Field = serde_json::from_value(serde_json::json!({
            "name":"amount", "kind":{"Decimal":[15,2]}, "nullable":true
        }))
        .unwrap();
        let schema: Schema = serde_json::from_value(
            serde_json::json!({"fields":[field, wide, amount],"primary":null}),
        )
        .unwrap();
        let cs = catalog::SchemaVersion::new(1, schema.fields.clone(), vec![]).unwrap();
        let snapshot = db.begin_read().unwrap();
        let objects =
            column_objects::ColumnObjects::open(snapshot.create_column_object_root().unwrap())
                .unwrap();
        let mut total_bytes = 0usize;
        assert!(matches!(
            publisher.publish(1, None, None, |tx, seq| {
                catalog::create(tx, 1, 2, &cs)?;
                let mut blocks = Vec::new();
                for id in 1..=100u64 {
                    let values: Vec<_> = (0..64)
                        .map(|i| Cell::Int(((id - 1) * 64 + i) as i64))
                        .collect();
                    let ids: Vec<_> = (0..64).map(|i| Cell::UInt((id - 1) * 64 + i + 1)).collect();
                    let versions = vec![Cell::UInt(seq); 64];
                    let wide = vec![Cell::Text("wide-payload-".repeat(20)); 64];
                    let amounts: Vec<_> = (0..64)
                        .map(|i| {
                            if i % 2 == 0 {
                                Cell::Decimal("1.23".into())
                            } else {
                                Cell::Null
                            }
                        })
                        .collect();
                    let encoded = [
                        format::encode_column(&crate::types::Kind::Uint64, 1, &ids)
                            .unwrap()
                            .bytes,
                        format::encode_column(&crate::types::Kind::Uint64, 1, &versions)
                            .unwrap()
                            .bytes,
                        format::encode_column(&crate::types::Kind::Int, 1, &values)
                            .unwrap()
                            .bytes,
                        format::encode_column(&crate::types::Kind::Text, 1, &wide)
                            .unwrap()
                            .bytes,
                        format::encode_column(&crate::types::Kind::Decimal(15, 2), 1, &amounts)
                            .unwrap()
                            .bytes,
                    ];
                    let columns: Vec<_> = encoded
                        .iter()
                        .enumerate()
                        .map(|(i, bytes)| (id, i as u32, bytes.as_slice()))
                        .collect();
                    let ranges = objects.persist(id, &columns, 100_000)?;
                    catalog::mark_object_block(tx, 1, 2, id)?;
                    let mut refs = Vec::new();
                    for range in ranges {
                        total_bytes += range.len as usize;
                        tx.column_put(
                            format::column_key(1, 2, id, range.column_id),
                            catalog::encode_object_location(&catalog::ObjectLocation {
                                object_id: range.object_id,
                                block_id: id,
                                column_id: range.column_id,
                                offset: range.offset,
                                len: range.len,
                                checksum: range.checksum,
                                directory_index: range.directory_index,
                            })?,
                        )?;
                        refs.push(catalog::ColumnRef {
                            column_id: range.column_id,
                            bytes: range.len,
                            checksum: range.checksum,
                        });
                    }
                    blocks.push(catalog::BlockMeta {
                        block_id: id,
                        schema_version: 1,
                        rows: 64,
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
                        column_statistics: vec![],
                        columns: refs,
                    });
                }
                catalog::publish(tx, 1, 2, 0, &cs, &blocks)
            }),
            mvcc::CommitOutcome::Committed(1)
        ));
        let view = publisher.read_view().unwrap();
        let cancel = AtomicBool::new(false);
        let mut count = 0usize;
        let mut sum = 0i64;
        let budget = 40_000;
        assert!(total_bytes > budget);
        scan(
            &view,
            1,
            2,
            ScanRequest {
                schema: &schema,
                projection: &[true, false, false],
                predicate_columns: &[true, false, false],
                inputs: &ScanInputs::default(),
                budget,
                cancel: &cancel,
            },
            |_| Ok(true),
            |row| Ok(matches!(row[0], Cell::Int(n) if n % 2 == 0)),
            |batch| {
                for i in 0..batch.rows() {
                    if let Cell::Int(n) = batch.row(i).value(0)?.into_cell() {
                        count += 1;
                        sum += n;
                    }
                }
                Ok(true)
            },
        )
        .unwrap();
        assert_eq!(count, 3200);
        assert_eq!(sum, 3200 * 3199);
        let no_deltas = ScanInputs::default();
        let request = || ScanRequest {
            schema: &schema,
            projection: &[false, true, true],
            predicate_columns: &[true, false, false],
            inputs: &no_deltas,
            budget: 100_000,
            cancel: &cancel,
        };
        let trace = scan(
            &view,
            1,
            2,
            request(),
            |_| Ok(true),
            |_| Ok(false),
            |_| panic!("empty selection must not emit"),
        )
        .unwrap();
        assert_eq!(trace.blocks.len(), 100);
        assert_eq!(trace.columns.len(), 300);
        assert!(
            trace
                .columns
                .iter()
                .all(|(_, column)| *column != 3 && *column != 4)
        );

        let mut selected = 0;
        let trace = scan(
            &view,
            1,
            2,
            request(),
            |_| Ok(true),
            |row| Ok(matches!(row[0], Cell::Int(n) if n % 64 == 0)),
            |batch| {
                for row in 0..batch.rows() {
                    assert_eq!(
                        batch.row(row).value(1)?.into_cell(),
                        Cell::Text("wide-payload-".repeat(20))
                    );
                    assert_eq!(
                        batch.row(row).value(2)?.into_cell(),
                        Cell::Decimal("1.23".into())
                    );
                    selected += 1;
                }
                Ok(true)
            },
        )
        .unwrap();
        assert_eq!(selected, 100); // one of 64 rows per object block
        assert_eq!(
            trace.columns.iter().filter(|(_, col)| *col == 3).count(),
            100
        );
        assert_eq!(
            trace.columns.iter().filter(|(_, col)| *col == 4).count(),
            100
        );
        drop(view);
        drop(snapshot);
        drop(objects);
        drop(db);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn rocks_scan_point_private_and_pruned_blocks_share_identity() {
        let dir = std::env::temp_dir().join(format!(
            "mors-read-identity-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        {
            let db = Database::builder().create(&dir).unwrap();
            let publisher = mvcc::Publisher::open(&db).unwrap();
            let fields: Vec<Field> = ["k", "v"]
                .into_iter()
                .map(|name| {
                    serde_json::from_value(
                        serde_json::json!({"name":name,"kind":"Int","nullable":false}),
                    )
                    .unwrap()
                })
                .collect();
            let schema: Schema =
                serde_json::from_value(serde_json::json!({"fields":fields,"primary":null}))
                    .unwrap();
            let cs = catalog::SchemaVersion::new(1, schema.fields.clone(), vec![]).unwrap();
            assert!(matches!(
                publisher.publish(1, None, None, |tx, _| catalog::create(tx, 1, 2, &cs)),
                mvcc::CommitOutcome::Committed(_)
            ));
            let commit = |txid, id, expected, value: Option<i64>| match publisher.publish(
                txid,
                None,
                None,
                |tx, seq| {
                    layout::commit_row(
                        tx,
                        1,
                        2,
                        None,
                        seq,
                        layout::RowMutation {
                            row_id: id,
                            expected,
                            sort_key: vec![],
                            row: value.map(|v| vec![Cell::Int(v), Cell::Int(v * 10)]),
                        },
                    )
                },
            ) {
                mvcc::CommitOutcome::Committed(seq) => seq,
                _ => panic!("commit failed"),
            };
            let a = commit(2, 1, None, Some(1));
            let b = commit(3, 2, None, Some(2));
            let before_seal = publisher.read_view().unwrap();
            let candidate = layout::prepare_seal(
                &before_seal,
                1,
                2,
                10,
                &[],
                &[(1, a), (2, b)],
                layout::SealBudget {
                    max_rows: 10,
                    max_bytes: 65536,
                    max_blocks: 10,
                },
            )
            .unwrap();
            assert!(matches!(
                layout::publish_seal(db.begin_write().unwrap(), 4, 99, candidate),
                mvcc::CommitOutcome::Committed(_)
            ));
            let sealed = publisher.read_view().unwrap();
            let c = commit(5, 3, None, Some(3));
            let updated = commit(6, 1, Some(a), Some(9));
            let view = publisher.read_view().unwrap();
            let private = [
                PrivateRow {
                    row_id: 1,
                    begin_seq: Some(updated),
                    row: Some(vec![Cell::Int(99), Cell::Int(990)]),
                },
                PrivateRow {
                    row_id: 2,
                    begin_seq: Some(b),
                    row: None,
                },
                PrivateRow {
                    row_id: 4,
                    begin_seq: None,
                    row: Some(vec![Cell::Int(99), Cell::Int(991)]),
                },
            ];
            let run =
                |v: &mvcc::ReadView<'_>, private: &[PrivateRow], target, filter: i64, budget| {
                    let inputs = layout::scan_inputs(v, 1, 2, 100, 1_000_000).unwrap();
                    let cat = catalog::catalog_snapshot(v.snapshot(), 1, 2).unwrap();
                    let prune = PrunePredicate {
                        column_id: cat.schema.columns[0].id,
                        kind: crate::types::Kind::Int,
                        op: PruneOp::Eq(Cell::Int(filter)),
                    };
                    let mut out = Vec::new();
                    let trace = scan_rows(
                        v,
                        1,
                        2,
                        ScanRowsRequest {
                            scan: ScanRequest {
                                schema: &schema,
                                projection: &[false, true],
                                predicate_columns: &[true, false],
                                inputs: &inputs,
                                budget,
                                cancel: &AtomicBool::new(false),
                            },
                            private,
                            target,
                        },
                        |block| Ok(prune.may_match_block(block, &cat.schema)),
                        |row| Ok(row[0] == Cell::Int(filter)),
                        |batch, ids| {
                            assert_eq!(batch.rows(), ids.len());
                            for (i, id) in ids.iter().enumerate() {
                                out.push((*id, batch.row(i).value(1)?.into_cell()));
                            }
                            Ok(true)
                        },
                    );
                    trace.map(|trace| (out, trace))
                };
            let (old, _) = run(&sealed, &[], None, 1, 1_000_000).unwrap();
            assert_eq!(
                old,
                vec![(
                    RowIdentity {
                        row_id: 1,
                        begin_seq: Some(a)
                    },
                    Cell::Int(10)
                )]
            );
            let (hot, _) = run(&view, &[], None, 9, 1_000_000).unwrap();
            assert_eq!(
                hot,
                vec![(
                    RowIdentity {
                        row_id: 1,
                        begin_seq: Some(updated)
                    },
                    Cell::Int(90)
                )]
            );
            let (private_scan, trace) = run(&view, &private, None, 99, 1_000_000).unwrap();
            assert!(trace.blocks.is_empty());
            assert_eq!(
                private_scan,
                vec![
                    (
                        RowIdentity {
                            row_id: 1,
                            begin_seq: Some(updated)
                        },
                        Cell::Int(990)
                    ),
                    (
                        RowIdentity {
                            row_id: 4,
                            begin_seq: None
                        },
                        Cell::Int(991)
                    )
                ]
            );
            assert_eq!(
                run(&view, &private, Some(1), 99, 1_000_000).unwrap().0,
                private_scan[..1]
            );
            assert!(
                run(&view, &private, Some(2), 2, 1_000_000)
                    .unwrap()
                    .0
                    .is_empty()
            );
            assert_eq!(
                run(&view, &private, Some(3), 3, 1_000_000).unwrap().0,
                vec![(
                    RowIdentity {
                        row_id: 3,
                        begin_seq: Some(c)
                    },
                    Cell::Int(30)
                )]
            );
            assert!(run(&sealed, &[], None, 1, 1).is_err());
            assert!(run(&view, &private, Some(1), 99, 1).is_err());
            let unordered = [
                PrivateRow {
                    row_id: 2,
                    begin_seq: Some(b),
                    row: None,
                },
                PrivateRow {
                    row_id: 1,
                    begin_seq: Some(a),
                    row: None,
                },
            ];
            assert!(run(&view, &unordered, None, 1, 1_000_000).is_err());
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn scan_column_date_payload_and_budget_accounting() {
        use crate::storage::column_format as format;
        use crate::types::Kind;

        let cells = vec![
            Cell::Date("1998-09-02".to_string()),
            Cell::Null,
            Cell::Date("2026-11-28".to_string()),
        ];
        let encoded = format::encode_column(&Kind::Date, 1, &cells).unwrap();
        let decoded =
            format::decode_fixed_column_bounded(&Kind::Date, 1, &encoded.bytes, 1_000_000).unwrap();
        let col = ScanColumn::Fixed(decoded);
        assert_eq!(col.payload(0).unwrap(), 10);
        assert_eq!(col.payload(1).unwrap(), 0);
        assert_eq!(col.payload(2).unwrap(), 10);

        let legacy = vec![Cell::Date("legacy-date-text-value".to_string())];
        let legacy_encoded = format::encode_column(&Kind::Date, 1, &legacy).unwrap();
        let legacy_decoded =
            format::decode_fixed_column_bounded(&Kind::Date, 1, &legacy_encoded.bytes, 1_000_000)
                .unwrap();
        let legacy_col = ScanColumn::Fixed(legacy_decoded);
        assert_eq!(
            legacy_col.payload(0).unwrap(),
            "legacy-date-text-value".len()
        );

        let exact_one_row = (2 * std::mem::size_of::<RowIdentity>()
            + std::mem::size_of::<crate::types::Cell>()
            + 10)
            * 2;
        let mut used = 0usize;
        charge_batch_sizes(&mut used, exact_one_row, std::iter::once(col.payload(0))).unwrap();
        assert_eq!(used, exact_one_row);
        let mut tight = 0usize;
        let err = charge_batch_sizes(
            &mut tight,
            exact_one_row - 1,
            std::iter::once(col.payload(0)),
        )
        .unwrap_err();
        assert!(err.message.contains("budget"));
    }
}
