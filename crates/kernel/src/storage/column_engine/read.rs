//! Helpers for reading a versioned column block.
//!
//! The SQL owner must supply committed overlays from the *same* leased read
//! view and the transaction owner's final private state. SQL routing is not
//! yet connected to this internal entry point.
use crate::types::{Result, check_cancel, storage};
use std::sync::atomic::AtomicBool;

/// Identifies a physical row domain independently of its position in a scan.
/// IDs are process-wide so a selection cannot accidentally match a morsel from
/// another scan, even when both scans read the same block.
struct MorselDomain {
    id: u64,
    physical_len: u32,
}

impl MorselDomain {
    fn new(physical_len: u32) -> Result<Self> {
        use std::sync::atomic::{AtomicU64, Ordering};
        static NEXT_ID: AtomicU64 = AtomicU64::new(1);
        let id = NEXT_ID
            .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |id| id.checked_add(1))
            .map_err(|_| crate::types::Error::resource("morsel identities exhausted"))?;
        Ok(Self { id, physical_len })
    }

    #[cfg(test)]
    fn bind_selection<'a>(
        &self,
        selection: &'a crate::batch::SelectionVector,
    ) -> MorselSelection<'a> {
        MorselSelection {
            morsel_id: self.id,
            selection,
        }
    }

    fn validate_selection(&self, selection: MorselSelection<'_>) -> Result<()> {
        if selection.morsel_id != self.id {
            return Err(corrupt("selection belongs to another morsel"));
        }
        match selection.selection {
            crate::batch::SelectionVector::Range { start, len } => {
                if start
                    .checked_add(*len)
                    .is_none_or(|end| end > self.physical_len)
                {
                    return Err(corrupt("selection outside morsel physical domain"));
                }
            }
            crate::batch::SelectionVector::Indices(_) => {
                for index in 0..selection.selection.len() {
                    if selection.selection.get(index)? >= self.physical_len {
                        return Err(corrupt("selection outside morsel physical domain"));
                    }
                }
            }
        }
        Ok(())
    }
}

#[derive(Clone, Copy)]
pub(crate) struct MorselSelection<'a> {
    morsel_id: u64,
    selection: &'a crate::batch::SelectionVector,
}

pub(crate) struct ScanSpec {
    pub(crate) batch_rows: usize,
    pub(crate) prune: Vec<(usize, PruneOp)>,
}

impl Default for ScanSpec {
    fn default() -> Self {
        Self {
            batch_rows: crate::batch::BATCH_ROWS,
            prune: Vec::new(),
        }
    }
}

#[derive(Clone, Debug)]
pub(crate) struct ColumnMask {
    columns: Vec<bool>,
}

impl ColumnMask {
    pub(crate) fn new(columns: Vec<bool>) -> Result<Self> {
        if columns.is_empty() || !columns.iter().any(|&v| v) {
            return Err(corrupt("column mask must select at least one column"));
        }
        Ok(Self { columns })
    }

    pub(crate) fn as_slice(&self) -> &[bool] {
        &self.columns
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct ScanMetrics {
    // Successful payload reads only; cache hits and failed reads add no bytes.
    pub(crate) compressed_bytes: u64,
    // Successfully decoded value bytes, including fixed-width null slots.
    pub(crate) decoded_bytes: u64,
    // Physical rows delivered to the visitor, independent of later selections.
    pub(crate) cold_rows: u64,
    pub(crate) hot_rows: u64,
    pub(crate) repeated_column_reads: u64,
    pub(crate) cold_blocks_pruned: u64,
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct TypedScanDiagnostic {
    pub(crate) cold_blocks: u64,
    pub(crate) pruned_blocks: u64,
    pub(crate) invisible_blocks: u64,
    pub(crate) repeated_payload_bytes: u64,
    pub(crate) predicate_bytes: u64,
    pub(crate) projection_bytes: u64,
    pub(crate) visibility_bytes: u64,
    pub(crate) hot_bytes: u64,
    pub(crate) object_bytes: u64,
    pub(crate) inline_bytes: u64,
    pub(crate) location_bytes: u64,
    pub(crate) decoded_cache_requests: u64,
    pub(crate) decoded_cache_value_bytes: u64,
    pub(crate) logical_projection_bytes: u64,
    pub(crate) decode_cpu_ns: Option<u64>,
}

impl Default for TypedScanDiagnostic {
    fn default() -> Self {
        Self {
            cold_blocks: 0,
            pruned_blocks: 0,
            invisible_blocks: 0,
            repeated_payload_bytes: 0,
            predicate_bytes: 0,
            projection_bytes: 0,
            visibility_bytes: 0,
            hot_bytes: 0,
            object_bytes: 0,
            inline_bytes: 0,
            location_bytes: 0,
            decoded_cache_requests: 0,
            decoded_cache_value_bytes: 0,
            logical_projection_bytes: 0,
            decode_cpu_ns: Some(0),
        }
    }
}

struct TypedDecodeTimer<'a> {
    start: Option<u64>,
    metrics: &'a std::sync::Mutex<TypedScanDiagnostic>,
}

impl Drop for TypedDecodeTimer<'_> {
    fn drop(&mut self) {
        let elapsed = self
            .start
            .zip(crate::scan_diagnostic::thread_cpu_ns())
            .map(|(start, end)| end.saturating_sub(start));
        let mut metrics = self
            .metrics
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        metrics.decode_cpu_ns = metrics
            .decode_cpu_ns
            .zip(elapsed)
            .map(|(total, elapsed)| total.saturating_add(elapsed));
    }
}

struct ScanMetricsState {
    metrics: ScanMetrics,
    seen_columns: Vec<(u64, u32)>,
    seen_ticket: crate::batch::lease::Reservation,
}

impl ScanMetricsState {
    fn record_column(&mut self, block: u64, column: u32, bytes: usize) -> Result<bool> {
        self.metrics.compressed_bytes = self.metrics.compressed_bytes.saturating_add(bytes as u64);
        // ponytail: linear lookup per read; use a budgeted index if long scans dominate.
        if self.seen_columns.contains(&(block, column)) {
            self.metrics.repeated_column_reads =
                self.metrics.repeated_column_reads.saturating_add(1);
            return Ok(true);
        }
        if self.seen_columns.len() == self.seen_columns.capacity() {
            let old = self.seen_columns.capacity();
            let next = old
                .max(4)
                .checked_mul(2)
                .ok_or_else(|| crate::types::Error::resource("scan metrics budget overflow"))?;
            let width = std::mem::size_of::<(u64, u32)>();
            let peak = old
                .checked_add(next)
                .and_then(|n| n.checked_mul(width))
                .ok_or_else(|| crate::types::Error::resource("scan metrics budget overflow"))?;
            self.seen_ticket.resize(peak)?;
            self.seen_columns
                .try_reserve_exact(next - self.seen_columns.len())
                .map_err(|_| crate::types::Error::resource("scan metrics allocation failed"))?;
            self.seen_ticket
                .resize(self.seen_columns.capacity() * width)?;
        }
        self.seen_columns.push((block, column));
        Ok(false)
    }
}

enum ColdValues {
    Fixed(crate::batch::CompactFixedColumn),
    Text(crate::batch::StringColumn),
    Cells(Vec<crate::types::Cell>),
}

struct CachedColumn {
    values: ColdValues,
    _ticket: crate::batch::lease::Reservation,
    unclaimed_bytes: ReadBytes,
}

struct ColdBlock {
    meta: super::column_catalog::BlockMeta,
    state: std::sync::Mutex<ColdState>,
    _meta_ticket: crate::batch::lease::Reservation,
}

struct ColdState {
    columns: Vec<Option<CachedColumn>>,
    visibility_bytes: ReadBytes,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct ReadBytes {
    pub(crate) compressed: u64,
    pub(crate) decoded: u64,
}

impl ReadBytes {
    fn add(&mut self, other: Self) {
        self.compressed = self.compressed.saturating_add(other.compressed);
        self.decoded = self.decoded.saturating_add(other.decoded);
    }
}

enum MorselKind<'a> {
    Cold {
        block: &'a ColdBlock,
        visible_offsets: &'a [u32],
    },
    Hot {
        rows: &'a [crate::types::Row],
    },
}

pub(crate) struct Morsel<'a> {
    source_id: u64,
    domain: MorselDomain,
    kind: MorselKind<'a>,
    hot_bytes: std::sync::Mutex<ReadBytes>,
}

impl Morsel<'_> {
    pub(crate) fn id(&self) -> u64 {
        self.domain.id
    }

    pub(crate) fn physical_len(&self) -> u32 {
        self.domain.physical_len
    }

    pub(crate) fn is_hot(&self) -> bool {
        matches!(self.kind, MorselKind::Hot { .. })
    }

    pub(crate) fn cold_block_id(&self) -> Option<u64> {
        match &self.kind {
            MorselKind::Cold { block, .. } => Some(block.meta.block_id),
            MorselKind::Hot { .. } => None,
        }
    }

    #[cfg(test)]
    pub(crate) fn bind_selection<'a>(
        &self,
        selection: &'a crate::batch::SelectionVector,
    ) -> MorselSelection<'a> {
        self.domain.bind_selection(selection)
    }
}

pub(crate) struct DecodedChunk {
    morsel_id: u64,
    chunk: crate::batch::DataChunk,
    read_bytes: ReadBytes,
    is_hot: bool,
}

impl DecodedChunk {
    #[cfg(test)]
    pub(crate) fn morsel_id(&self) -> u64 {
        self.morsel_id
    }

    pub(crate) fn chunk(&self) -> &crate::batch::DataChunk {
        &self.chunk
    }

    pub(crate) fn into_chunk(self) -> crate::batch::DataChunk {
        self.chunk
    }

    pub(crate) fn chunk_mut(&mut self) -> &mut crate::batch::DataChunk {
        &mut self.chunk
    }

    pub(crate) fn read_bytes(&self) -> ReadBytes {
        self.read_bytes
    }

    pub(crate) fn is_hot(&self) -> bool {
        self.is_hot
    }

    pub(crate) fn morsel_selection(&self) -> MorselSelection<'_> {
        MorselSelection {
            morsel_id: self.morsel_id,
            selection: self.chunk.selected(),
        }
    }
}

pub(crate) type ColdScanBlock = (
    super::column_catalog::BlockMeta,
    crate::batch::lease::Reservation,
);

pub(crate) struct ScanSource<'a> {
    view: &'a super::column_mvcc::ReadView<'a>,
    tenant: u64,
    table: u64,
    schema: &'a crate::types::Schema,
    catalog: std::sync::Arc<super::column_catalog::CatalogSnapshot<'a>>,
    _catalog_ticket: crate::batch::lease::Reservation,
    id: u64,
    batch_rows: usize,
    prune_predicates: Vec<PrunePredicate>,
    budget: crate::batch::lease::Budget,
    metrics: std::sync::Mutex<ScanMetricsState>,
    diagnostic: Option<std::sync::Mutex<TypedScanDiagnostic>>,
}

struct ChargedInput {
    bytes: Vec<u8>,
    object: bool,
    location_bytes: usize,
    _ticket: crate::batch::lease::Reservation,
}

pub(crate) use crate::rocks::{ScanIo, scan_io};

fn scan_read_error(error: std::io::Error) -> crate::types::Error {
    if error
        .get_ref()
        .is_some_and(|inner| inner.is::<crate::rocks::ScanIoError>())
    {
        return error
            .into_inner()
            .unwrap()
            .downcast::<crate::rocks::ScanIoError>()
            .unwrap()
            .0;
    }
    if error.to_string().contains("exceeds read budget")
        || error.to_string().contains("column exceeds budget")
    {
        crate::types::Error::resource("column scan budget exceeded")
    } else {
        storage(error)
    }
}

#[allow(clippy::too_many_arguments)]
fn read_column_budgeted(
    snapshot: &crate::rocks::ReadTransaction,
    tenant: u64,
    table: u64,
    block_id: u64,
    reference: &super::column_catalog::ColumnRef,
    budget: &crate::batch::lease::Budget,
    io: Option<&ScanIo<'_>>,
    diagnostic: bool,
) -> Result<ChargedInput> {
    let bytes = usize::try_from(reference.bytes)
        .map_err(|_| crate::types::Error::resource("column payload size overflow"))?;
    // The object reader validates the declared uncompressed length against
    // its limit but does not decompress there. Its physical allocation is the
    // checked reference length, a location record bounded by max(size, 1024),
    // and (on a cache miss) the object's directory. The decoder reserves its
    // separate uncompressed workspace before decompressing.
    let ticket = budget.reserve(bytes)?;
    let temporary = bytes
        .checked_add(2048 + super::column_objects::MAX_READ_DIRECTORY_BYTES)
        .ok_or_else(|| crate::types::Error::resource("column read budget overflow"))?;
    let _location_ticket = budget.reserve(temporary)?;
    let observed = std::cell::Cell::new((false, 0));
    let payload = super::column_catalog::read_column_with_io_observed(
        snapshot,
        tenant,
        table,
        block_id,
        reference,
        usize::MAX,
        io,
        Some(&observed),
        diagnostic,
    )
    .map_err(scan_read_error)?;
    Ok(ChargedInput {
        bytes: payload,
        object: observed.get().0,
        location_bytes: observed.get().1,
        _ticket: ticket,
    })
}

fn is_fixed_span_kind(kind: &crate::types::Kind) -> bool {
    matches!(
        kind,
        crate::types::Kind::Int
            | crate::types::Kind::Uint64
            | crate::types::Kind::Float
            | crate::types::Kind::Date
            | crate::types::Kind::Time(_)
    ) || matches!(kind, crate::types::Kind::Decimal(_, _))
        && crate::batch::CompactFixedColumn::new(kind, 0).is_some()
}

impl<'a> ScanSource<'a> {
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn open(
        view: &'a super::column_mvcc::ReadView<'a>,
        tenant: u64,
        table: u64,
        schema: &'a crate::types::Schema,
        spec: &ScanSpec,
        budget: &crate::batch::lease::Budget,
        cancel: &AtomicBool,
        io: Option<&crate::rocks::ScanIo<'_>>,
    ) -> Result<Self> {
        use super::column_catalog as catalog;

        check_cancel(cancel)?;
        if spec.batch_rows == 0 {
            return Err(corrupt("scan spec batch_rows must be positive"));
        }
        let (catalog_value, catalog_ticket_value) =
            catalog::catalog_snapshot_for_scan(view.snapshot(), tenant, table, budget, io)?;
        let catalog_ticket = catalog_ticket_value;
        let catalog = catalog_value;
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
        let prune_predicates = spec
            .prune
            .iter()
            .filter_map(|(index, op)| {
                let column = catalog.schema.columns.get(*index)?;
                let field = schema.fields.get(*index)?;
                if column.field.name != field.name || column.field.kind != field.kind {
                    return None;
                }
                Some(PrunePredicate {
                    column_id: column.id,
                    kind: field.kind.clone(),
                    op: op.clone(),
                })
            })
            .collect();
        Ok(Self {
            view,
            tenant,
            table,
            schema,
            catalog: std::sync::Arc::new(catalog),
            _catalog_ticket: catalog_ticket,
            id: MorselDomain::new(0)?.id,
            batch_rows: spec.batch_rows,
            prune_predicates,
            budget: budget.clone(),
            metrics: std::sync::Mutex::new(ScanMetricsState {
                metrics: ScanMetrics::default(),
                seen_columns: Vec::new(),
                seen_ticket: budget.reserve(0)?,
            }),
            diagnostic: crate::scan_diagnostic::current()
                .map(|_| std::sync::Mutex::new(TypedScanDiagnostic::default())),
        })
    }

    fn diagnostic_update(&self, update: impl FnOnce(&mut TypedScanDiagnostic)) {
        if let Some(diagnostic) = &self.diagnostic {
            update(&mut diagnostic.lock().unwrap_or_else(|error| error.into_inner()));
        }
    }

    fn decode_timer(&self) -> Option<TypedDecodeTimer<'_>> {
        self.diagnostic.as_ref().map(|metrics| TypedDecodeTimer {
            start: crate::scan_diagnostic::thread_cpu_ns(),
            metrics,
        })
    }

    pub(crate) fn diagnostic_metrics(&self) -> Option<TypedScanDiagnostic> {
        self.diagnostic
            .as_ref()
            .map(|state| *state.lock().unwrap_or_else(|error| error.into_inner()))
    }

    #[cfg(test)]
    pub(crate) fn for_each_morsel(
        &self,
        cancel: &AtomicBool,
        mut visit: impl FnMut(&Morsel<'_>) -> Result<bool>,
    ) -> Result<()> {
        self.for_each_morsel_with_io(cancel, None, |morsel, _| visit(morsel))
    }

    pub(crate) fn for_each_morsel_with_io(
        &self,
        cancel: &AtomicBool,
        io: Option<&ScanIo<'_>>,
        mut visit: impl FnMut(&Morsel<'_>, Option<&ScanIo<'_>>) -> Result<bool>,
    ) -> Result<()> {
        check_cancel(cancel)?;
        let mut pages = self.cold_blocks();
        loop {
            check_cancel(cancel)?;
            let Some(block) = pages.next_scan_block(&self.budget, io)? else {
                break;
            };
            if !self.cold_block_may_match(&block.0) {
                self.record_pruned_block();
                continue;
            }
            if !self.scan_cold_block(block, cancel, io, &mut visit)? {
                return Ok(());
            }
        }
        self.scan_hot_rows(cancel, io, visit)
    }

    pub(crate) fn cold_block_may_match(&self, block: &super::column_catalog::BlockMeta) -> bool {
        self.prune_predicates
            .iter()
            .all(|predicate| predicate.may_match_block(block, &self.catalog.schema))
    }

    pub(crate) fn record_pruned_block(&self) {
        self.diagnostic_update(|counters| {
            counters.pruned_blocks = counters.pruned_blocks.saturating_add(1);
        });
        let mut metrics = self.metrics.lock().unwrap();
        metrics.metrics.cold_blocks_pruned = metrics.metrics.cold_blocks_pruned.saturating_add(1);
    }

    pub(crate) fn cold_blocks(&self) -> super::column_catalog::BlockPages<'_> {
        self.catalog.block_pages()
    }

    /// An independent block reader using the same catalog and RocksDB snapshot.
    /// The original reader keeps the catalog reservation for this reader's scope.
    pub(crate) fn cold_reader(
        &self,
        budget: &crate::batch::lease::Budget,
    ) -> Result<ScanSource<'_>> {
        Ok(ScanSource {
            view: self.view,
            tenant: self.tenant,
            table: self.table,
            schema: self.schema,
            catalog: self.catalog.clone(),
            _catalog_ticket: budget.reserve(0)?,
            id: MorselDomain::new(0)?.id,
            batch_rows: self.batch_rows,
            prune_predicates: self.prune_predicates.clone(),
            budget: budget.clone(),
            metrics: std::sync::Mutex::new(ScanMetricsState {
                metrics: ScanMetrics::default(),
                seen_columns: Vec::new(),
                seen_ticket: budget.reserve(0)?,
            }),
            diagnostic: None,
        })
    }

    pub(crate) fn scan_cold_block(
        &self,
        (block, _block_ticket): ColdScanBlock,
        cancel: &AtomicBool,
        io: Option<&ScanIo<'_>>,
        mut visit: impl FnMut(&Morsel<'_>, Option<&ScanIo<'_>>) -> Result<bool>,
    ) -> Result<bool> {
        use super::{column_format as format, column_layout as layout};
        use crate::types::{Cell, Kind};

        check_cancel(cancel)?;
        let Self {
            view,
            tenant,
            table,
            budget,
            ..
        } = self;
        let (tenant, table) = (*tenant, *table);
        self.diagnostic_update(|counters| {
            counters.cold_blocks = counters.cold_blocks.saturating_add(1)
        });
        let scratch_bytes = (block.rows as usize)
            .checked_mul(std::mem::size_of::<BaseVersion>() + std::mem::size_of::<u32>())
            .ok_or_else(|| crate::types::Error::resource("morsel scratch overflow"))?;
        let _scratch_ticket = budget.reserve(scratch_bytes)?;
        let load_internal = |col_id: u32| -> Result<(
            crate::batch::CompactFixedColumn,
            crate::batch::lease::Reservation,
            ReadBytes,
        )> {
            check_cancel(cancel)?;
            let reference = block
                .columns
                .iter()
                .find(|c| c.column_id == col_id)
                .ok_or_else(|| corrupt("missing internal block column reference"))?;
            let input = read_column_budgeted(
                view.snapshot(),
                tenant,
                table,
                block.block_id,
                reference,
                budget,
                io,
                self.diagnostic.is_some(),
            )?;
            self.diagnostic_update(|counters| {
                let origin = if input.object {
                    &mut counters.object_bytes
                } else {
                    &mut counters.inline_bytes
                };
                *origin = origin.saturating_add(input.bytes.len() as u64);
                counters.location_bytes = counters
                    .location_bytes
                    .saturating_add(input.location_bytes as u64);
            });
            self.diagnostic_update(|counters| {
                counters.visibility_bytes = counters
                    .visibility_bytes
                    .saturating_add(input.bytes.len() as u64)
            });
            let repeated = self.metrics.lock().unwrap().record_column(
                block.block_id,
                col_id,
                input.bytes.len(),
            )?;
            if repeated {
                self.diagnostic_update(|c| {
                    c.repeated_payload_bytes = c
                        .repeated_payload_bytes
                        .saturating_add(input.bytes.len() as u64)
                });
            }
            let (col, ticket) = {
                let _decode_timer = self.decode_timer();
                format::decode_fixed_span(
                    &Kind::Uint64,
                    block.schema_version,
                    &input.bytes,
                    block.rows,
                    0..block.rows,
                    budget,
                    cancel,
                )?
            };
            let bytes = ReadBytes {
                compressed: input.bytes.len() as u64,
                decoded: (col.len() * std::mem::size_of::<u64>()) as u64,
            };
            let mut metrics = self.metrics.lock().unwrap();
            metrics.metrics.decoded_bytes =
                metrics.metrics.decoded_bytes.saturating_add(bytes.decoded);
            Ok((col, ticket, bytes))
        };
        let (ids_value, ids_ticket_value, mut visibility_bytes) =
            load_internal(format::ROW_ID_COLUMN)?;
        let ids_ticket = ids_ticket_value;
        let ids = ids_value;
        let (versions, ver_ticket, version_bytes) = load_internal(format::BEGIN_SEQ_COLUMN)?;
        visibility_bytes.add(version_bytes);
        let _ids_ticket = ids_ticket;
        let _ver_ticket = ver_ticket;
        let mut base = Vec::with_capacity(block.rows as usize);
        for offset in 0..block.rows as usize {
            check_cancel(cancel)?;
            match (
                ids.value(offset)?.into_cell(),
                versions.value(offset)?.into_cell(),
            ) {
                (Cell::UInt(row_id), Cell::UInt(begin_seq)) => {
                    base.push(BaseVersion { row_id, begin_seq });
                }
                _ => return Err(corrupt("invalid internal column value")),
            }
        }
        drop((ids, _ids_ticket, versions, _ver_ticket));
        let mut visible: Vec<u32> = (0..block.rows).collect();
        let (coverage_value, coverage_ticket_value) =
            layout::scan_block_coverage(view, tenant, table, block.block_id, budget, cancel, io)?;
        let coverage_ticket = coverage_ticket_value;
        let coverage = coverage_value;
        retain_visible_base_impl(
            &base,
            &mut visible,
            &coverage,
            &[],
            view.read_seq,
            cancel,
            None,
        )?;
        drop((coverage, coverage_ticket));
        drop(base);
        if visible.is_empty() {
            self.diagnostic_update(|c| c.invisible_blocks = c.invisible_blocks.saturating_add(1));
            return Ok(true);
        }
        let cache_bytes = self
            .schema
            .fields
            .len()
            .checked_mul(std::mem::size_of::<Option<CachedColumn>>())
            .ok_or_else(|| crate::types::Error::resource("cold column cache size overflow"))?;
        let _cache_ticket = budget.reserve(cache_bytes)?;
        let block = ColdBlock {
            meta: block,
            state: std::sync::Mutex::new(ColdState {
                visibility_bytes,
                columns: std::iter::repeat_with(|| None)
                    .take(self.schema.fields.len())
                    .collect(),
            }),
            _meta_ticket: _block_ticket,
        };
        for visible_offsets in visible.chunks(self.batch_rows) {
            if !self.deliver(
                MorselKind::Cold {
                    block: &block,
                    visible_offsets,
                },
                visible_offsets.len(),
                ReadBytes::default(),
                cancel,
                &mut |morsel| visit(morsel, io),
            )? {
                return Ok(false);
            }
        }
        Ok(true)
    }

    pub(crate) fn scan_hot_rows(
        &self,
        cancel: &AtomicBool,
        io: Option<&ScanIo<'_>>,
        mut visit: impl FnMut(&Morsel<'_>, Option<&ScanIo<'_>>) -> Result<bool>,
    ) -> Result<()> {
        let Self {
            view,
            tenant,
            table,
            budget,
            ..
        } = self;
        let (tenant, table) = (*tenant, *table);
        use super::column_layout as layout;
        layout::visit_hot_rows_with_io(
            view,
            tenant,
            table,
            budget,
            cancel,
            io,
            self.diagnostic.is_some(),
            |row, bytes| {
                self.diagnostic_update(|counters| {
                    counters.hot_bytes = counters.hot_bytes.saturating_add(bytes as u64)
                });
                let decoded = row.iter().try_fold(0usize, |sum, cell| {
                    sum.checked_add(cell_decoded_bytes(cell)?)
                        .ok_or_else(|| crate::types::Error::resource("hot metric overflow"))
                })?;
                {
                    let mut metrics = self.metrics.lock().unwrap();
                    metrics.metrics.compressed_bytes = metrics
                        .metrics
                        .compressed_bytes
                        .saturating_add(bytes as u64);
                    metrics.metrics.decoded_bytes =
                        metrics.metrics.decoded_bytes.saturating_add(decoded as u64);
                }
                self.deliver(
                    MorselKind::Hot {
                        rows: std::slice::from_ref(row),
                    },
                    1,
                    ReadBytes {
                        compressed: bytes as u64,
                        decoded: decoded as u64,
                    },
                    cancel,
                    &mut |morsel| visit(morsel, io),
                )
            },
        )
    }

    fn deliver(
        &self,
        kind: MorselKind<'_>,
        len: usize,
        hot_bytes: ReadBytes,
        cancel: &AtomicBool,
        visit: &mut impl FnMut(&Morsel<'_>) -> Result<bool>,
    ) -> Result<bool> {
        check_cancel(cancel)?;
        let len = u32::try_from(len).map_err(|_| corrupt("morsel row count exceeds u32"))?;
        let morsel = Morsel {
            source_id: self.id,
            domain: MorselDomain::new(len)?,
            kind,
            hot_bytes: std::sync::Mutex::new(hot_bytes),
        };
        {
            let mut metrics = self.metrics.lock().unwrap();
            if morsel.is_hot() {
                metrics.metrics.hot_rows = metrics.metrics.hot_rows.saturating_add(len as u64);
            } else {
                metrics.metrics.cold_rows = metrics.metrics.cold_rows.saturating_add(len as u64);
            }
        }
        let keep = visit(&morsel)?;
        check_cancel(cancel)?;
        Ok(keep)
    }

    fn read_projection_column(
        &self,
        block: &super::column_catalog::BlockMeta,
        col_idx: usize,
        early: bool,
        cancel: &AtomicBool,
        io: Option<&ScanIo<'_>>,
    ) -> Result<CachedColumn> {
        use super::column_format as format;
        use crate::types::{Cell, Error};

        let field = &self.schema.fields[col_idx];
        let col_id = self.catalog.schema.columns[col_idx].id;
        let reference = block
            .columns
            .iter()
            .find(|c| c.column_id == col_id)
            .ok_or_else(|| corrupt("missing block column reference"))?;
        let input = read_column_budgeted(
            self.view.snapshot(),
            self.tenant,
            self.table,
            block.block_id,
            reference,
            &self.budget,
            io,
            self.diagnostic.is_some(),
        )?;
        self.diagnostic_update(|counters| {
            let origin = if input.object {
                &mut counters.object_bytes
            } else {
                &mut counters.inline_bytes
            };
            *origin = origin.saturating_add(input.bytes.len() as u64);
            counters.location_bytes = counters
                .location_bytes
                .saturating_add(input.location_bytes as u64);
        });
        self.diagnostic_update(|counters| {
            let value = if early {
                &mut counters.predicate_bytes
            } else {
                &mut counters.projection_bytes
            };
            *value = value.saturating_add(input.bytes.len() as u64);
        });
        {
            let mut metrics = self.metrics.lock().unwrap();
            if metrics.record_column(block.block_id, col_id, input.bytes.len())? {
                self.diagnostic_update(|c| {
                    c.repeated_payload_bytes = c
                        .repeated_payload_bytes
                        .saturating_add(input.bytes.len() as u64)
                });
            }
        }
        if is_fixed_span_kind(&field.kind) {
            let (values_value, ticket_value) = {
                let _decode_timer = self.decode_timer();
                format::decode_fixed_span(
                    &field.kind,
                    block.schema_version,
                    &input.bytes,
                    block.rows,
                    0..block.rows,
                    &self.budget,
                    cancel,
                )?
            };
            let ticket = ticket_value;
            let values = values_value;
            let mut metrics = self.metrics.lock().unwrap();
            metrics.metrics.decoded_bytes = metrics
                .metrics
                .decoded_bytes
                .saturating_add(values.decoded_value_bytes() as u64);
            let read_bytes = ReadBytes {
                compressed: input.bytes.len() as u64,
                decoded: values.decoded_value_bytes() as u64,
            };
            return Ok(CachedColumn {
                values: ColdValues::Fixed(values),
                _ticket: ticket,
                unclaimed_bytes: read_bytes,
            });
        }

        if input.bytes.len() < 32
            || u32::from_le_bytes(input.bytes[20..24].try_into().unwrap()) != block.rows
        {
            return Err(corrupt("column row count mismatch"));
        }
        let uncompressed = u32::from_le_bytes(input.bytes[24..28].try_into().unwrap()) as usize;
        // JSON additionally uses serde's growing unescape/number scratch. Allow
        // its old and new allocations to coexist during growth, alongside the
        // payload and retained strings; no JSON value tree is constructed.
        let payload_factor = if field.kind == crate::types::Kind::Json {
            6
        } else {
            3
        };
        let decoded_bound = (block.rows as usize)
            .checked_mul(std::mem::size_of::<Cell>() + 2 * std::mem::size_of::<usize>())
            .and_then(|overhead| {
                uncompressed
                    .checked_mul(payload_factor)?
                    .checked_add(overhead)
            })
            .ok_or_else(|| Error::resource("column decode budget overflow"))?;
        let ticket = self.budget.reserve(decoded_bound)?;
        check_cancel(cancel)?;
        let values = {
            let _decode_timer = self.decode_timer();
            if field.kind.is_text() {
                ColdValues::Text(format::decode_text_column_bounded(
                    &field.kind,
                    block.schema_version,
                    &input.bytes,
                    decoded_bound,
                )?)
            } else {
                ColdValues::Cells(format::decode_column_bounded(
                    &field.kind,
                    block.schema_version,
                    &input.bytes,
                    decoded_bound,
                )?)
            }
        };
        check_cancel(cancel)?;
        let decoded = match &values {
            ColdValues::Text(col) => (0..col.len()).try_fold(0usize, |sum, i| {
                sum.checked_add(col.get(i)?.map_or(0, str::len))
                    .ok_or_else(|| Error::resource("decode metric overflow"))
            })?,
            ColdValues::Cells(cells) => cells.iter().try_fold(0usize, |sum, cell| {
                sum.checked_add(cell_decoded_bytes(cell)?)
                    .ok_or_else(|| Error::resource("decode metric overflow"))
            })?,
            ColdValues::Fixed(_) => unreachable!(),
        };
        let mut metrics = self.metrics.lock().unwrap();
        metrics.metrics.decoded_bytes =
            metrics.metrics.decoded_bytes.saturating_add(decoded as u64);
        Ok(CachedColumn {
            values,
            _ticket: ticket,
            unclaimed_bytes: ReadBytes {
                compressed: input.bytes.len() as u64,
                decoded: decoded as u64,
            },
        })
    }

    pub(crate) fn metrics(&self) -> ScanMetrics {
        self.metrics.lock().unwrap().metrics
    }

    // Visibility inputs are read once per cold block, and hot input once per
    // morsel; assign each to the first successfully returned chunk that uses it.
    fn claim_input_bytes(
        &self,
        morsel: &Morsel<'_>,
        mask: Option<&ColumnMask>,
        cancel: &AtomicBool,
    ) -> Result<ReadBytes> {
        match &morsel.kind {
            MorselKind::Cold { block, .. } => {
                let mut state = block.state.lock().unwrap();
                check_cancel(cancel)?;
                let mut bytes = std::mem::take(&mut state.visibility_bytes);
                if let Some(mask) = mask {
                    for (column, required) in state.columns.iter_mut().zip(mask.as_slice()) {
                        if *required && let Some(column) = column {
                            bytes.add(std::mem::take(&mut column.unclaimed_bytes));
                        }
                    }
                }
                Ok(bytes)
            }
            MorselKind::Hot { .. } => {
                let mut bytes = morsel.hot_bytes.lock().unwrap();
                check_cancel(cancel)?;
                Ok(std::mem::take(&mut *bytes))
            }
        }
    }

    #[cfg(test)]
    pub(crate) fn decode(
        &self,
        morsel: &Morsel<'_>,
        mask: &ColumnMask,
        sel: Option<MorselSelection<'_>>,
        cancel: &AtomicBool,
    ) -> Result<DecodedChunk> {
        self.decode_with_io(morsel, mask, sel, cancel, None)
    }

    pub(crate) fn decode_with_io(
        &self,
        morsel: &Morsel<'_>,
        mask: &ColumnMask,
        sel: Option<MorselSelection<'_>>,
        cancel: &AtomicBool,
        io: Option<&ScanIo<'_>>,
    ) -> Result<DecodedChunk> {
        use crate::batch::{DataBatch, DataChunk};

        check_cancel(cancel)?;
        if morsel.source_id != self.id {
            return Err(corrupt("morsel does not belong to this scan source"));
        }
        if mask.as_slice().len() != self.schema.fields.len() {
            return Err(corrupt("column mask width mismatch"));
        }
        if let Some(selection) = sel {
            morsel.domain.validate_selection(selection)?;
            if !selection.selection.belongs_to(&self.budget) {
                return Err(corrupt("selection budget mismatch"));
            }
            if selection.selection.len() == 0 {
                let ticket = self.budget.reserve(DataBatch::scan_allocation_bound(
                    self.schema,
                    mask.as_slice().iter().filter(|&&v| v).count(),
                    morsel.physical_len() as usize,
                    0,
                )?)?;
                let mut batch = DataBatch::new_empty(self.schema, Some(mask.as_slice()))?;
                for _ in 0..morsel.physical_len() {
                    for (index, required) in mask.as_slice().iter().enumerate() {
                        if *required {
                            batch.push_projected_value(index, &crate::types::Cell::Null)?;
                        }
                    }
                    batch.finish_projected_row();
                }
                let mut chunk = DataChunk::from_batch(batch, ticket)?;
                chunk.select(selection.selection.copy_for(&self.budget)?)?;
                return Ok(DecodedChunk {
                    morsel_id: morsel.id(),
                    chunk,
                    read_bytes: self.claim_input_bytes(morsel, None, cancel)?,
                    is_hot: morsel.is_hot(),
                });
            }
        }
        let (_selection_ticket, selected) = if let Some(selection) = sel {
            let len = morsel.physical_len() as usize;
            let ticket = self.budget.reserve(len)?;
            let mut selected = vec![false; len];
            for i in 0..selection.selection.len() {
                selected[selection.selection.get(i)? as usize] = true;
            }
            (Some(ticket), Some(selected))
        } else {
            (None, None)
        };
        let selected_columns = mask.as_slice().iter().filter(|&&v| v).count();
        let mut payload = 0usize;
        let mut ticket = self.budget.reserve(DataBatch::scan_allocation_bound(
            self.schema,
            selected_columns,
            morsel.physical_len() as usize,
            payload,
        )?)?;
        let mut reserve_payload = |extra: usize| -> Result<()> {
            payload = payload
                .checked_add(extra)
                .ok_or_else(|| crate::types::Error::resource("batch payload budget overflow"))?;
            ticket.resize(DataBatch::scan_allocation_bound(
                self.schema,
                selected_columns,
                morsel.physical_len() as usize,
                payload,
            )?)
        };
        let mut batch = DataBatch::new_empty(self.schema, Some(mask.as_slice()))?;
        match &morsel.kind {
            MorselKind::Cold {
                block,
                visible_offsets,
                ..
            } => {
                let mut state = block.state.lock().unwrap();
                for (col_idx, &required) in mask.as_slice().iter().enumerate() {
                    if !required {
                        continue;
                    }
                    check_cancel(cancel)?;
                    let cached = &mut state.columns[col_idx];
                    let reused = cached.is_some() && self.diagnostic.is_some();
                    if cached.is_none() {
                        *cached = Some(self.read_projection_column(
                            &block.meta,
                            col_idx,
                            sel.is_none(),
                            cancel,
                            io,
                        )?);
                    } else {
                        self.diagnostic_update(|counters| {
                            counters.decoded_cache_requests =
                                counters.decoded_cache_requests.saturating_add(1)
                        });
                    }
                    let values = &cached.as_ref().unwrap().values;
                    let trace_diag = self.diagnostic.is_some();
                    match values {
                        ColdValues::Fixed(col) => {
                            let mut date_bytes = 0usize;
                            if matches!(col, crate::batch::CompactFixedColumn::Date(..)) {
                                for (row, &offset) in visible_offsets.iter().enumerate() {
                                    if selected.as_ref().is_some_and(|s| !s[row]) {
                                        continue;
                                    }
                                    if let crate::batch::BatchValue::Date(text) =
                                        col.value(offset as usize)?
                                    {
                                        date_bytes = date_bytes.saturating_add(text.len());
                                    }
                                }
                                if date_bytes > 0 {
                                    reserve_payload(date_bytes)?;
                                }
                            }
                            for (row, &offset) in visible_offsets.iter().enumerate() {
                                if selected.as_ref().is_some_and(|selection| !selection[row]) {
                                    batch
                                        .push_projected_value(col_idx, &crate::types::Cell::Null)?;
                                    continue;
                                }
                                let value = col.value(offset as usize)?;
                                if trace_diag && sel.is_some() {
                                    self.diagnostic_update(|c| {
                                        c.logical_projection_bytes =
                                            c.logical_projection_bytes.saturating_add(
                                                crate::scan_diagnostic::logical_value_bytes(value),
                                            )
                                    });
                                }
                                if reused {
                                    use crate::batch::BatchValue;
                                    let bytes = match value {
                                        BatchValue::Null => 0,
                                        BatchValue::Date(text) => text.len(),
                                        BatchValue::DateDays(_) => 4,
                                        BatchValue::Decimal(_)
                                            if matches!(
                                                col,
                                                crate::batch::CompactFixedColumn::Decimal128(..)
                                            ) =>
                                        {
                                            16
                                        }
                                        _ => 8,
                                    };
                                    self.diagnostic_update(|c| {
                                        c.decoded_cache_value_bytes =
                                            c.decoded_cache_value_bytes.saturating_add(bytes as u64)
                                    });
                                }
                                batch.push_projected_fixed(col_idx, value)?;
                            }
                        }
                        ColdValues::Text(col) => {
                            let mut col_bytes = 0usize;
                            for (row, &offset) in visible_offsets.iter().enumerate() {
                                if selected.as_ref().is_some_and(|selection| !selection[row]) {
                                    continue;
                                }
                                if let Some(s) = col.get(offset as usize)? {
                                    col_bytes = col_bytes.saturating_add(s.len());
                                }
                            }
                            if col_bytes > 0 {
                                reserve_payload(col_bytes)?;
                            }
                            for (row, &offset) in visible_offsets.iter().enumerate() {
                                if selected.as_ref().is_some_and(|selection| !selection[row]) {
                                    batch
                                        .push_projected_value(col_idx, &crate::types::Cell::Null)?;
                                    continue;
                                }
                                let value = col.get(offset as usize)?;
                                if trace_diag && sel.is_some() {
                                    self.diagnostic_update(|c| {
                                        c.logical_projection_bytes = c
                                            .logical_projection_bytes
                                            .saturating_add(value.map_or(0, str::len) as u64)
                                    });
                                }
                                if reused {
                                    self.diagnostic_update(|c| {
                                        c.decoded_cache_value_bytes = c
                                            .decoded_cache_value_bytes
                                            .saturating_add(value.map_or(0, str::len) as u64)
                                    });
                                }
                                batch.push_projected_text(col_idx, value)?;
                            }
                        }
                        ColdValues::Cells(col) => {
                            let mut col_bytes = 0usize;
                            for (row, &offset) in visible_offsets.iter().enumerate() {
                                if selected.as_ref().is_some_and(|selection| !selection[row]) {
                                    continue;
                                }
                                let cell = col
                                    .get(offset as usize)
                                    .ok_or_else(|| corrupt("column offset out of bounds"))?;
                                col_bytes = col_bytes.saturating_add(cell_payload(cell)?);
                            }
                            if col_bytes > 0 {
                                reserve_payload(col_bytes)?;
                            }
                            for (row, &offset) in visible_offsets.iter().enumerate() {
                                if selected.as_ref().is_some_and(|selection| !selection[row]) {
                                    batch
                                        .push_projected_value(col_idx, &crate::types::Cell::Null)?;
                                    continue;
                                }
                                let cell = col
                                    .get(offset as usize)
                                    .ok_or_else(|| corrupt("column offset out of bounds"))?;
                                if trace_diag && sel.is_some() {
                                    self.diagnostic_update(|c| {
                                        c.logical_projection_bytes =
                                            c.logical_projection_bytes.saturating_add(
                                                crate::scan_diagnostic::logical_value_bytes(
                                                    crate::batch::BatchValue::from_cell(cell),
                                                ),
                                            )
                                    });
                                }
                                if reused {
                                    use crate::types::Cell;
                                    let bytes = match cell {
                                        Cell::Int(_)
                                        | Cell::UInt(_)
                                        | Cell::Float(_)
                                        | Cell::Time(_) => 8,
                                        Cell::Decimal(v)
                                        | Cell::Date(v)
                                        | Cell::DateTime(v)
                                        | Cell::Timestamp(v)
                                        | Cell::Json(v)
                                        | Cell::Text(v) => v.len(),
                                        Cell::Binary(v) => v.len(),
                                        Cell::Vector(v) => {
                                            v.len().saturating_mul(std::mem::size_of::<f32>())
                                        }
                                        Cell::Vector64(v) => {
                                            v.len().saturating_mul(std::mem::size_of::<f64>())
                                        }
                                        _ => 0,
                                    };
                                    self.diagnostic_update(|c| {
                                        c.decoded_cache_value_bytes =
                                            c.decoded_cache_value_bytes.saturating_add(bytes as u64)
                                    });
                                }
                                batch.push_projected_value(col_idx, cell)?;
                            }
                        }
                    }
                }
                for _ in 0..visible_offsets.len() {
                    batch.finish_projected_row();
                }
            }
            MorselKind::Hot { rows, .. } => {
                for (row_idx, row) in rows.iter().enumerate() {
                    check_cancel(cancel)?;
                    if row.len() != self.schema.fields.len() {
                        return Err(corrupt("invalid hot row width"));
                    }
                    for (col_idx, &required) in mask.as_slice().iter().enumerate() {
                        if required {
                            if selected.as_ref().is_some_and(|s| !s[row_idx]) {
                                batch.push_projected_value(col_idx, &crate::types::Cell::Null)?;
                                continue;
                            }
                            let size = cell_payload(&row[col_idx])?;
                            if sel.is_some() {
                                self.diagnostic_update(|c| {
                                    c.logical_projection_bytes =
                                        c.logical_projection_bytes.saturating_add(
                                            crate::scan_diagnostic::logical_value_bytes(
                                                crate::batch::BatchValue::from_cell(&row[col_idx]),
                                            ),
                                        )
                                });
                            }
                            reserve_payload(size)?;
                            batch.push_projected_value(col_idx, &row[col_idx])?;
                        }
                    }
                    batch.finish_projected_row();
                }
            }
        }
        let mut chunk = DataChunk::from_batch(batch, ticket)?;
        if let Some(selection) = sel {
            chunk.select(selection.selection.copy_for(&self.budget)?)?;
        }
        let read_bytes = self.claim_input_bytes(morsel, Some(mask), cancel)?;
        Ok(DecodedChunk {
            morsel_id: morsel.id(),
            chunk,
            read_bytes,
            is_hot: morsel.is_hot(),
        })
    }
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct BaseVersion {
    pub(crate) row_id: u64,
    pub(crate) begin_seq: u64,
}

/// A committed replacement or tombstone. Records are ordered by offset and
/// then descending commit sequence, as in the persistent coverage index.
pub(crate) use super::column_layout::{Coverage, DeltaRow, ScanInputs};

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
#[cfg(test)]
fn retain_visible_base(
    base: &[BaseVersion],
    selected: &mut Vec<u32>,
    coverage: &[Coverage],
    private: &[PrivateCoverage],
    read_seq: u64,
    cancel: &AtomicBool,
) -> Result<()> {
    retain_visible_base_impl(base, selected, coverage, private, read_seq, cancel, None)
}

fn scan_checkpoint(cancel: &AtomicBool, stop: Option<&AtomicBool>) -> Result<()> {
    check_cancel(cancel)?;
    if stop.is_some_and(|stop| stop.load(std::sync::atomic::Ordering::Acquire)) {
        return Err(crate::types::Error::resource("parallel scan stopped"));
    }
    Ok(())
}

fn historical_io_error(error: std::io::Error) -> crate::types::Error {
    if error.kind() == std::io::ErrorKind::Interrupted {
        crate::types::Error::new(1317, "70100", "query interrupted")
    } else {
        storage(error)
    }
}

fn retain_visible_base_impl(
    base: &[BaseVersion],
    selected: &mut Vec<u32>,
    coverage: &[Coverage],
    private: &[PrivateCoverage],
    read_seq: u64,
    cancel: &AtomicBool,
    stop: Option<&AtomicBool>,
) -> Result<()> {
    let check = || scan_checkpoint(cancel, stop);
    check()?;
    let mut previous = None;
    for &offset in selected.iter() {
        check()?;
        if offset as usize >= base.len() || previous.is_some_and(|last| last >= offset) {
            return Err(corrupt("invalid block selection order or offset"));
        }
        previous = Some(offset);
    }
    let mut last_committed: Option<(u32, u64)> = None;
    for entry in coverage {
        check()?;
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
        check()?;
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
        check()?;
        let offset = selected[input];
        while committed_index < coverage.len() && coverage[committed_index].offset < offset {
            check()?;
            committed_index += 1;
        }
        while private_index < private.len() && private[private_index].offset < offset {
            check()?;
            private_index += 1;
        }
        let row = base[offset as usize];
        let private_override = private
            .get(private_index)
            .is_some_and(|e| e.offset == offset);
        let mut covered = false;
        while let Some(entry) = coverage.get(committed_index).filter(|e| e.offset == offset) {
            check()?;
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

/// A comparison already bound to a stable column ID and its exact SQL kind.
/// Callers may construct numeric comparisons only when the binder has proved
/// that SQL comparison and the column's sort/equality encoding agree (no
/// coercion). Unsupported expressions must not be represented here.
#[derive(Clone)]
pub(crate) enum PruneOp {
    Eq(crate::types::Cell),
    Lt(crate::types::Cell),
    Le(crate::types::Cell),
    Gt(crate::types::Cell),
    Ge(crate::types::Cell),
    IsNull,
    IsNotNull,
}

#[derive(Clone)]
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

fn cell_decoded_bytes(cell: &crate::types::Cell) -> Result<usize> {
    use crate::types::Cell;
    match cell {
        Cell::Int(_) | Cell::UInt(_) | Cell::Float(_) | Cell::Time(_) => Ok(8),
        _ => cell_payload(cell),
    }
}

fn cell_retained_payload(cell: &crate::types::Cell) -> Option<usize> {
    use crate::types::Cell;
    match cell {
        Cell::Decimal(v)
        | Cell::Date(v)
        | Cell::DateTime(v)
        | Cell::Timestamp(v)
        | Cell::Json(v)
        | Cell::Text(v) => Some(v.capacity()),
        Cell::Binary(v) => Some(v.capacity()),
        Cell::Vector(v) => v.capacity().checked_mul(std::mem::size_of::<f32>()),
        Cell::Vector64(v) => v.capacity().checked_mul(std::mem::size_of::<f64>()),
        _ => Some(0),
    }
}

fn reserve_historical_delta(
    deltas: &mut Vec<DeltaRow>,
    used: &mut usize,
    budget: usize,
) -> std::io::Result<()> {
    if deltas.len() == deltas.capacity() {
        let error = || {
            std::io::Error::other(crate::types::GenerationBudgetExceeded(
                "historical scan budget exceeded",
            ))
        };
        let capacity = deltas.capacity().checked_mul(2).ok_or_else(error)?.max(4);
        let new_bytes = capacity
            .checked_mul(std::mem::size_of::<DeltaRow>())
            .ok_or_else(error)?;
        // Reallocation may temporarily retain the old buffer as well as the new one.
        if used
            .checked_add(new_bytes)
            .filter(|n| *n <= budget)
            .is_none()
        {
            return Err(error());
        }
        let old_capacity = deltas.capacity();
        deltas
            .try_reserve_exact(capacity - deltas.len())
            .map_err(|_| error())?;
        let extra = (deltas.capacity() - old_capacity)
            .checked_mul(std::mem::size_of::<DeltaRow>())
            .ok_or_else(error)?;
        *used = used
            .checked_add(extra)
            .filter(|n| *n <= budget)
            .ok_or_else(error)?;
    }
    Ok(())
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
        #[cfg(test)]
        if std::env::var_os("MORS_TEST_PARALLEL_DIAG").is_some() {
            eprintln!(
                "scan diagnostic batch charge used={} budget={budget}",
                *used
            );
        }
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

pub(crate) struct ScanRow<'a> {
    columns: &'a [Option<ScanColumn>],
    offset: usize,
}

type ColdPredicate<'a> = dyn Fn(&ScanRow<'_>) -> Result<bool> + 'a;
type WideRowVisitor<'a> = dyn FnMut(crate::types::Row, RowIdentity) -> Result<bool> + 'a;

impl<'a> ScanRow<'a> {
    pub(crate) fn value(&self, column: usize) -> Result<crate::batch::BatchValue<'a>> {
        let column = self
            .columns
            .get(column)
            .and_then(Option::as_ref)
            .ok_or_else(|| corrupt("missing predicate column"))?;
        match column {
            ScanColumn::Fixed(values) => values.value(self.offset),
            ScanColumn::Cells(values) => values
                .get(self.offset)
                .map(crate::batch::BatchValue::from_cell)
                .ok_or_else(|| corrupt("invalid predicate offset")),
            ScanColumn::Text(values) => Ok(values.get(self.offset)?.map_or(
                crate::batch::BatchValue::Null,
                crate::batch::BatchValue::Text,
            )),
        }
    }
}

impl ScanColumn {
    fn len(&self) -> usize {
        match self {
            Self::Cells(values) => values.len(),
            Self::Text(values) => values.len(),
            Self::Fixed(values) => values.len(),
        }
    }

    fn decoded_value_bytes(&self) -> Option<u64> {
        match self {
            Self::Fixed(values) => Some(values.decoded_value_bytes() as u64),
            Self::Text(values) => (0..values.len()).try_fold(0u64, |sum, index| {
                Some(sum.saturating_add(values.get(index).ok()?.map_or(0, str::len) as u64))
            }),
            Self::Cells(values) => values.iter().try_fold(0u64, |sum, value| {
                Some(sum.saturating_add(cell_decoded_bytes(value).ok()? as u64))
            }),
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
        logical: Option<&std::cell::Cell<u64>>,
    ) -> Result<()> {
        match self {
            Self::Cells(values) => {
                let value = &values[offset];
                batch.push_projected_value(column, value)?;
                if let Some(total) = logical {
                    add_scan_count(
                        total,
                        crate::scan_diagnostic::logical_value_bytes(
                            crate::batch::BatchValue::from_cell(value),
                        ),
                    );
                }
            }
            Self::Text(values) => {
                let value = values.get(offset)?;
                batch.push_projected_text(column, value)?;
                if let Some(total) = logical {
                    add_scan_count(total, value.map_or(0, str::len) as u64);
                }
            }
            Self::Fixed(values) => {
                let value = values.value(offset)?;
                batch.push_projected_fixed(column, value)?;
                if let Some(total) = logical {
                    add_scan_count(total, crate::scan_diagnostic::logical_value_bytes(value));
                }
            }
        }
        Ok(())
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
    may_match: impl FnMut(&super::column_catalog::BlockMeta) -> Result<bool>,
    predicate: impl FnMut(&[crate::types::Cell]) -> Result<bool>,
    mut emit: impl FnMut(crate::batch::DataBatch, &[RowIdentity]) -> Result<bool>,
) -> Result<ReadTrace> {
    let diagnostic = crate::scan_diagnostic::current();
    if let Some(diagnostic) = &diagnostic {
        diagnostic.begin_route(4);
    }
    let scan = diagnostic.as_ref().map(|state| state.next_scan());
    let mut cte_scan = crate::cte_diagnostics::PhysicalScan::start(
        "legacy",
        "cold_batches",
        scan,
        Some(crate::cte_diagnostics::ScanBinding {
            tenant,
            table,
            read_seq: view.read_seq,
            catalog_root: view.catalog_root,
            snapshot: std::ptr::from_ref(view.snapshot()) as usize,
        }),
    );
    let counters = LegacyScanCounters {
        decode_cpu_ns: std::cell::Cell::new(Some(0)),
        decoded_bytes: std::cell::Cell::new(Some(0)),
        ..LegacyScanCounters::default()
    };
    let objects = crate::scan_diagnostic::ObjectReadGuard::start(diagnostic.is_some());
    let started = diagnostic
        .as_ref()
        .and_then(|_| crate::scan_diagnostic::thread_cpu_ns());
    let downstream_cpu = std::cell::Cell::new(Some(0u64));
    let result = scan_rows_impl(
        view,
        tenant,
        table,
        request,
        may_match,
        predicate,
        |batch, identities| {
            if let Some(scan) = &mut cte_scan {
                scan.rows(identities.len());
            }
            let start = diagnostic
                .as_ref()
                .and_then(|_| crate::scan_diagnostic::thread_cpu_ns());
            let result = emit(batch, identities);
            if matches!(result, Ok(false))
                && let Some(scan) = &mut cte_scan
            {
                scan.stopped();
            }
            if diagnostic.is_some() {
                downstream_cpu.set(
                    start
                        .zip(crate::scan_diagnostic::thread_cpu_ns())
                        .zip(downstream_cpu.get())
                        .map(|((start, end), total)| {
                            total.saturating_add(end.saturating_sub(start))
                        }),
                );
            }
            result
        },
        None,
        None,
        None,
        None,
        None,
        None,
        diagnostic.as_ref().map(|_| &counters),
    );
    if let Some(scan) = &mut cte_scan {
        scan.finish(&result);
    }
    if let Some(diagnostic) = diagnostic {
        diagnostic.finish_route(0, 0, result.is_ok());
        let cpu = started
            .zip(crate::scan_diagnostic::thread_cpu_ns())
            .zip(downstream_cpu.get())
            .map(|((start, end), downstream)| end.saturating_sub(start).saturating_sub(downstream));
        diagnostic.emit_with(|buffer| {
            let cpu = cpu.map_or_else(|| "NA".to_owned(), |value| value.to_string());
            let decode = counters
                .decode_cpu_ns
                .get()
                .map_or_else(|| "NA".to_owned(), |value| value.to_string());
            let decoded = counters
                .decoded_bytes
                .get()
                .map_or_else(|| "NA".to_owned(), |value| value.to_string());
            let objects = objects.snapshot();
            let status = if result.is_ok() { "ok" } else { "error" };
            buffer.write_fmt(format_args!(
                "mors_scan query_id={} scan={} route=sequential role=cold status={} scan_cpu_ns={} cycles=NA decode_cpu_ns={} decoded_bytes={} blocks={} pruned={} visible_rows={} selected_rows={} logical_projection_bytes={} predicate_bytes={} projection_bytes={} visibility_bytes={} location_bytes={} object_bytes={} inline_bytes={} object_side_bytes={} object_payload_read_bytes={} inline_payload_read_bytes={} object_handle_hits={} object_handle_misses={} directory_delivery_bytes={}",
                diagnostic.query_id,
                scan.unwrap(),
                status,
                cpu,
                decode,
                decoded,
                counters.blocks_seen.get(),
                counters.blocks_pruned.get(),
                counters.visible_rows.get(),
                counters.selected_rows.get(),
                counters.logical_projection_bytes.get(),
                counters.predicate_bytes.get(),
                counters.projection_bytes.get(),
                counters.visibility_bytes.get(),
                counters.location_bytes.get(),
                counters.object_bytes.get(),
                counters.inline_bytes.get(),
                objects.side_bytes,
                objects.payload_bytes,
                objects.inline_payload_bytes,
                objects.handle_hits,
                objects.handle_misses,
                objects.directory_delivery_bytes
            ))
        });
    }
    result
}

/// Like `scan_rows`, but split output before exceeding the byte target and
/// deliver an oversized projected row separately from the column batch.
/// This entry accepts only coverage inputs; hot rows are streamed by its caller.
#[allow(clippy::too_many_arguments)]
pub(crate) fn scan_rows_bounded(
    view: &super::column_mvcc::ReadView<'_>,
    tenant: u64,
    table: u64,
    request: ScanRowsRequest<'_>,
    may_match: impl FnMut(&super::column_catalog::BlockMeta) -> Result<bool>,
    predicate: impl FnMut(&[crate::types::Cell]) -> Result<bool>,
    emit: impl FnMut(crate::batch::DataBatch, &[RowIdentity]) -> Result<bool>,
    batch_bytes: usize,
    wide: &mut WideRowVisitor<'_>,
) -> Result<ReadTrace> {
    if let Some(diagnostic) = crate::scan_diagnostic::current() {
        diagnostic.begin_route(4);
    }
    if !request.private.is_empty() || !request.scan.inputs.deltas.is_empty() {
        return Err(corrupt(
            "bounded column probe requires coverage-only inputs",
        ));
    }
    scan_rows_impl(
        view,
        tenant,
        table,
        request,
        may_match,
        predicate,
        emit,
        None,
        None,
        None,
        None,
        None,
        Some((batch_bytes, wide)),
        None,
    )
}

/// Scan one named root using its committed directory and frozen private rows.
#[allow(clippy::too_many_arguments)]
#[allow(dead_code)] // SQL binding is implemented in the next slice.
pub(crate) fn scan_rows_bounded_at(
    view: &super::column_mvcc::ReadView<'_>,
    tenant: u64,
    table: u64,
    snapshot: u64,
    request: ScanRowsRequest<'_>,
    stop: Option<&AtomicBool>,
    may_match: impl FnMut(&super::column_catalog::BlockMeta) -> Result<bool>,
    predicate: impl FnMut(&[crate::types::Cell]) -> Result<bool>,
    emit: impl FnMut(crate::batch::DataBatch, &[RowIdentity]) -> Result<bool>,
    batch_bytes: usize,
    wide: &mut WideRowVisitor<'_>,
) -> Result<ReadTrace> {
    scan_named_rows_bounded(
        view,
        super::column_catalog::NamedSnapshotRead::Committed(view.snapshot()),
        tenant,
        table,
        snapshot,
        request,
        stop,
        may_match,
        predicate,
        emit,
        batch_bytes,
        wide,
    )
}

/// Read a root created by the same SQL writer. Only the freeze records and a
/// newly created table's empty catalog come from the writer's private state.
#[allow(clippy::too_many_arguments)]
#[allow(dead_code)] // SQL binding is implemented in the next slice.
pub(crate) fn scan_staged_named_rows_bounded(
    writer: &crate::kv::WriteTransaction,
    tenant: u64,
    table: u64,
    snapshot: u64,
    request: ScanRowsRequest<'_>,
    stop: Option<&AtomicBool>,
    emit: impl FnMut(crate::batch::DataBatch, &[RowIdentity]) -> Result<bool>,
    batch_bytes: usize,
    wide: &mut WideRowVisitor<'_>,
) -> Result<ReadTrace> {
    use super::{column_catalog as catalog, column_mvcc as mvcc};
    check_cancel(request.scan.cancel)?;
    let reader =
        catalog::staged_named_snapshot_read(writer, tenant, table).map_err(historical_io_error)?;
    let view = mvcc::ReadView::borrow_named_snapshot_baseline(reader.snapshot())
        .map_err(historical_io_error)?;
    scan_named_rows_bounded(
        &view,
        reader,
        tenant,
        table,
        snapshot,
        request,
        stop,
        |_| Ok(true),
        |_| Ok(true),
        emit,
        batch_bytes,
        wide,
    )
}

#[allow(clippy::too_many_arguments)]
fn scan_named_rows_bounded(
    view: &super::column_mvcc::ReadView<'_>,
    reader: super::column_catalog::NamedSnapshotRead<'_>,
    tenant: u64,
    table: u64,
    snapshot: u64,
    request: ScanRowsRequest<'_>,
    stop: Option<&AtomicBool>,
    may_match: impl FnMut(&super::column_catalog::BlockMeta) -> Result<bool>,
    predicate: impl FnMut(&[crate::types::Cell]) -> Result<bool>,
    emit: impl FnMut(crate::batch::DataBatch, &[RowIdentity]) -> Result<bool>,
    batch_bytes: usize,
    wide: &mut WideRowVisitor<'_>,
) -> Result<ReadTrace> {
    use super::{column_catalog as catalog, column_layout as layout};
    scan_checkpoint(request.scan.cancel, stop)?;
    let check = || {
        if request
            .scan
            .cancel
            .load(std::sync::atomic::Ordering::Acquire)
        {
            Err(std::io::Error::new(
                std::io::ErrorKind::Interrupted,
                "query interrupted",
            ))
        } else if stop.is_some_and(|stop| stop.load(std::sync::atomic::Ordering::Acquire)) {
            Err(std::io::Error::other(
                crate::types::GenerationBudgetExceeded("parallel scan stopped"),
            ))
        } else {
            Ok(())
        }
    };
    if !request.private.is_empty() || !request.scan.inputs.deltas.is_empty() {
        return Err(corrupt("historical scan requires its own private inputs"));
    }
    let mut used = 0usize;
    let (read_seq, pinned) = catalog::load_pinned_catalog_checked(
        reader,
        tenant,
        table,
        snapshot,
        check,
        request.scan.budget,
        &mut used,
    )
    .map_err(historical_io_error)?;
    scan_checkpoint(request.scan.cancel, stop)?;
    let mut inputs = layout::scan_coverage_at(
        view,
        tenant,
        table,
        request.scan.budget,
        &mut used,
        request.scan.cancel,
        stop,
    )
    .map_err(historical_io_error)?;
    layout::for_each_hot_at(
        view,
        tenant,
        table,
        read_seq,
        pinned.generation,
        request.scan.budget,
        &mut used,
        request.scan.cancel,
        stop,
        |row, used| {
            if let Some(cells) = &row.row {
                *used = used
                    .checked_add(
                        cells
                            .capacity()
                            .saturating_mul(std::mem::size_of::<crate::types::Cell>()),
                    )
                    .ok_or_else(|| {
                        std::io::Error::other(crate::types::GenerationBudgetExceeded(
                            "historical scan budget overflow",
                        ))
                    })?;
                for cell in cells {
                    *used = used
                        .checked_add(cell_retained_payload(cell).ok_or_else(|| {
                            std::io::Error::other(crate::types::GenerationBudgetExceeded(
                                "historical scan budget overflow",
                            ))
                        })?)
                        .ok_or_else(|| {
                            std::io::Error::other(crate::types::GenerationBudgetExceeded(
                                "historical scan budget overflow",
                            ))
                        })?;
                }
            }
            if *used > request.scan.budget {
                return Err(std::io::Error::other(
                    crate::types::GenerationBudgetExceeded("historical scan budget exceeded"),
                ));
            }
            reserve_historical_delta(&mut inputs.deltas, used, request.scan.budget)?;
            inputs.deltas.push(DeltaRow {
                row_id: row.row_id,
                begin_seq: row.begin_seq,
                row: row.row,
            });
            Ok(true)
        },
    )
    .map_err(historical_io_error)?;
    scan_checkpoint(request.scan.cancel, stop)?;
    let mut private = Vec::new();
    catalog::visit_verified_frozen_snapshot(
        reader,
        tenant,
        table,
        snapshot,
        &pinned,
        check,
        request.scan.budget,
        &mut used,
        |row| {
            check()?;
            private.push(PrivateRow {
                row_id: row.row_id,
                begin_seq: None,
                row: row.row,
            });
            Ok(())
        },
    )
    .map_err(historical_io_error)?;
    scan_checkpoint(request.scan.cancel, stop)?;
    let scan = ScanRequest {
        inputs: &inputs,
        budget: request
            .scan
            .budget
            .checked_sub(used)
            .ok_or_else(|| crate::types::Error::resource("historical scan budget exceeded"))?,
        ..request.scan
    };
    let request = ScanRowsRequest {
        scan,
        private: &private,
        target: request.target,
    };
    scan_rows_impl(
        view,
        tenant,
        table,
        request,
        may_match,
        predicate,
        emit,
        None,
        Some(&pinned),
        stop,
        None,
        Some(read_seq),
        Some((batch_bytes, wide)),
        None,
    )
}

#[derive(Default)]
struct LegacyScanCounters {
    blocks_seen: std::cell::Cell<u64>,
    blocks_pruned: std::cell::Cell<u64>,
    visible_rows: std::cell::Cell<u64>,
    selected_rows: std::cell::Cell<u64>,
    delivered_batches: std::cell::Cell<u64>,
    logical_projection_bytes: std::cell::Cell<u64>,
    predicate_bytes: std::cell::Cell<u64>,
    projection_bytes: std::cell::Cell<u64>,
    visibility_bytes: std::cell::Cell<u64>,
    budget_overhead_bytes: std::cell::Cell<u64>,
    location_bytes: std::cell::Cell<u64>,
    object_bytes: std::cell::Cell<u64>,
    inline_bytes: std::cell::Cell<u64>,
    decode_cpu_ns: std::cell::Cell<Option<u64>>,
    decoded_bytes: std::cell::Cell<Option<u64>>,
}

struct LegacyDecodeTimer<'a> {
    start: Option<u64>,
    total: &'a std::cell::Cell<Option<u64>>,
}

impl Drop for LegacyDecodeTimer<'_> {
    fn drop(&mut self) {
        let elapsed = self
            .start
            .zip(crate::scan_diagnostic::thread_cpu_ns())
            .map(|(start, end)| end.saturating_sub(start));
        self.total.set(
            self.total
                .get()
                .zip(elapsed)
                .map(|(total, elapsed)| total.saturating_add(elapsed)),
        );
    }
}

fn add_scan_count(counter: &std::cell::Cell<u64>, amount: u64) {
    counter.set(counter.get().saturating_add(amount));
}

#[allow(clippy::too_many_arguments)]
fn scan_rows_impl(
    view: &super::column_mvcc::ReadView<'_>,
    tenant: u64,
    table: u64,
    request: ScanRowsRequest<'_>,
    mut may_match: impl FnMut(&super::column_catalog::BlockMeta) -> Result<bool>,
    mut predicate: impl FnMut(&[crate::types::Cell]) -> Result<bool>,
    mut emit: impl FnMut(crate::batch::DataBatch, &[RowIdentity]) -> Result<bool>,
    single_block: Option<&super::column_catalog::BlockMeta>,
    shared_catalog: Option<&super::column_catalog::CatalogSnapshot<'_>>,
    stop: Option<&AtomicBool>,
    cold_predicate: Option<&ColdPredicate<'_>>,
    historical_seq: Option<u64>,
    mut bounded: Option<(usize, &mut WideRowVisitor<'_>)>,
    diagnostic: Option<&LegacyScanCounters>,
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
    let check = || scan_checkpoint(cancel, stop);
    let continue_after_output = |output: Result<bool>| -> Result<bool> {
        let keep_going = output?;
        check_cancel(cancel)?;
        Ok(keep_going && !stop.is_some_and(|flag| flag.load(std::sync::atomic::Ordering::Acquire)))
    };
    let mut emit_checked =
        |batch, identities: &[RowIdentity]| continue_after_output(emit(batch, identities));
    check()?;
    let read_seq = historical_seq.unwrap_or(view.read_seq);
    if read_seq > view.read_seq {
        return Err(corrupt("historical sequence exceeds watermark"));
    }
    if projection.len() != schema.fields.len() || predicate_columns.len() != schema.fields.len() {
        return Err(corrupt("invalid column scan projection"));
    }
    for (i, entry) in private.iter().enumerate() {
        check()?;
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
        if entry.begin_seq.is_some_and(|seq| seq > read_seq) {
            return Err(corrupt("private base version is newer than read view"));
        }
    }
    let is_private = |id| {
        private
            .binary_search_by_key(&id, |entry| entry.row_id)
            .is_ok()
    };
    let owned_catalog;
    let catalog = if let Some(catalog) = shared_catalog {
        catalog
    } else {
        owned_catalog =
            catalog::catalog_snapshot(view.snapshot(), tenant, table).map_err(storage)?;
        &owned_catalog
    };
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
    let mut directory_used = 0;
    let mut one = single_block;
    loop {
        check()?;
        // A worker receives one already enumerated block; normal scans page the catalog.
        let block = if single_block.is_some() {
            one.take().cloned()
        } else if historical_seq.is_some() {
            pages
                .next_budgeted(budget, &mut directory_used)
                .map_err(historical_io_error)?
        } else {
            pages.next_page(1).map_err(storage)?.into_iter().next()
        };
        let Some(block) = block else { break };
        let budget = budget.saturating_sub(directory_used);
        if block.schema_version != catalog.schema.version {
            return Err(corrupt("historical column schema mapping is unavailable"));
        }
        #[cfg(test)]
        crate::exec_guard::record_block_seen();
        if let Some(counters) = diagnostic {
            add_scan_count(&counters.blocks_seen, 1);
        }
        if !may_match(&block)? {
            #[cfg(test)]
            if !crate::exec_guard::block_pruning_disabled() {
                if let Some(counters) = diagnostic {
                    add_scan_count(&counters.blocks_pruned, 1);
                }
                crate::exec_guard::record_block_pruned();
                continue;
            }
            #[cfg(not(test))]
            {
                if let Some(counters) = diagnostic {
                    add_scan_count(&counters.blocks_pruned, 1);
                }
                continue;
            }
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
            check()?;
            let reference = block
                .columns
                .iter()
                .find(|c| c.column_id == id)
                .ok_or_else(|| corrupt("missing block column reference"))?;
            let remaining = budget
                .checked_sub(used)
                .ok_or_else(|| crate::types::Error::resource("column scan budget exceeded"))?;
            let object = std::cell::Cell::new((false, 0));
            let column_result = catalog::read_column_accounted_observed(
                view.snapshot(),
                tenant,
                table,
                block.block_id,
                reference,
                remaining,
                diagnostic.map(|_| &object),
            )
            .map_err(|error| {
                if error.kind() == std::io::ErrorKind::InvalidInput
                    && error.to_string().contains("exceeds budget")
                {
                    crate::types::Error::resource("column scan budget exceeded")
                } else {
                    storage(error)
                }
            });
            if let Some(counters) = diagnostic {
                add_scan_count(&counters.location_bytes, object.get().1 as u64);
            }
            let (bytes, overhead) = column_result?;
            if let Some(counters) = diagnostic {
                add_scan_count(
                    if object.get().0 {
                        &counters.object_bytes
                    } else {
                        &counters.inline_bytes
                    },
                    bytes.len() as u64,
                );
                let is_internal = id == format::ROW_ID_COLUMN || id == format::BEGIN_SEQ_COLUMN;
                let predicate = catalog
                    .schema
                    .columns
                    .iter()
                    .position(|column| column.id == id)
                    .is_some_and(|index| predicate_columns[index]);
                let counter = if is_internal {
                    &counters.visibility_bytes
                } else if predicate {
                    &counters.predicate_bytes
                } else {
                    &counters.projection_bytes
                };
                add_scan_count(counter, bytes.len() as u64);
                add_scan_count(&counters.budget_overhead_bytes, overhead as u64);
            }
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
                .and_then(|v| v.checked_add(overhead))
                .ok_or_else(|| crate::types::Error::resource("column scan budget overflow"))?;
            if cost > remaining {
                #[cfg(test)]
                if std::env::var_os("MORS_TEST_PARALLEL_DIAG").is_some() {
                    eprintln!(
                        "scan diagnostic column budget={budget} used={used} remaining={remaining} cost={cost} rows={} column={id} encoded={} uncompressed={uncompressed}",
                        block.rows,
                        bytes.len()
                    );
                }
                return Err(crate::types::Error::resource("column scan budget exceeded"));
            }
            let values = {
                let _decode = diagnostic.map(|counters| LegacyDecodeTimer {
                    start: crate::scan_diagnostic::thread_cpu_ns(),
                    total: &counters.decode_cpu_ns,
                });
                if kind.is_text() {
                    ScanColumn::Text(format::decode_text_column_bounded(
                        kind,
                        block.schema_version,
                        &bytes,
                        remaining - bytes.len() - overhead,
                    )?)
                } else if crate::batch::CompactFixedColumn::new(kind, 0).is_some() {
                    ScanColumn::Fixed(format::decode_fixed_column_bounded(
                        kind,
                        block.schema_version,
                        &bytes,
                        remaining - bytes.len() - overhead,
                    )?)
                } else {
                    ScanColumn::Cells(format::decode_column_bounded(
                        kind,
                        block.schema_version,
                        &bytes,
                        remaining - bytes.len() - overhead,
                    )?)
                }
            };
            if let Some(counters) = diagnostic {
                counters.decoded_bytes.set(
                    counters
                        .decoded_bytes
                        .get()
                        .zip(values.decoded_value_bytes())
                        .map(|(total, bytes)| total.saturating_add(bytes)),
                );
            }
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
            check()?;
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
        retain_visible_base_impl(
            &base,
            &mut selected,
            inputs
                .coverage
                .get(&block.block_id)
                .map_or(&[], Vec::as_slice),
            &[],
            read_seq,
            cancel,
            stop,
        )?;
        selected.retain(|offset| {
            let id = base[*offset as usize].row_id;
            !is_private(id) && target.is_none_or(|wanted| wanted == id)
        });
        if let Some(counters) = diagnostic {
            add_scan_count(&counters.visible_rows, selected.len() as u64);
        }
        let mut columns: Vec<Option<ScanColumn>> = (0..schema.fields.len()).map(|_| None).collect();
        for (i, required) in predicate_columns.iter().enumerate() {
            if *required && !selected.is_empty() {
                columns[i] = Some(load(catalog.schema.columns[i].id, &schema.fields[i].kind)?);
            }
        }
        let mut row = vec![Cell::Null; schema.fields.len()];
        let mut filtered = Vec::with_capacity(selected.len());
        // Preserve positions in the visible selection so filtering cannot merge
        // rows that belonged to different batches before early projection.
        for (ordinal, &offset) in selected.iter().enumerate() {
            check()?;
            let matches = if let Some(filter) = cold_predicate {
                filter(&ScanRow {
                    columns: &columns,
                    offset: offset as usize,
                })?
            } else {
                for (i, col) in columns.iter().enumerate() {
                    if let Some(col) = col {
                        row[i] = col.cell(offset as usize)?;
                    }
                }
                predicate(&row)?
            };
            if matches {
                filtered.push(ordinal as u32);
            }
        }
        if let Some(counters) = diagnostic {
            add_scan_count(&counters.selected_rows, filtered.len() as u64);
        }
        for (i, required) in projection.iter().enumerate() {
            if *required && columns[i].is_none() && !filtered.is_empty() {
                columns[i] = Some(load(catalog.schema.columns[i].id, &schema.fields[i].kind)?);
            }
        }
        let mut batch = DataBatch::new_empty(schema, Some(projection))?;
        let mut identities = Vec::new();
        let mut batch_used = 0usize;
        let mut window = 0;
        for ordinal in filtered {
            check()?;
            let next_window = ordinal as usize / BATCH_ROWS;
            if next_window != window && batch.rows() != 0 {
                if !emit_checked(batch, &identities)? {
                    return Ok(trace);
                }
                identities.clear();
                batch_used = 0;
                batch = DataBatch::new_empty(schema, Some(projection))?;
            }
            window = next_window;
            let offset = selected[ordinal as usize];
            if let Some((target, wide)) = bounded.as_mut() {
                let mut row_used = 0;
                charge_batch_sizes(
                    &mut row_used,
                    budget.saturating_sub(used),
                    projection
                        .iter()
                        .enumerate()
                        .filter(|(_, required)| **required)
                        .map(|(i, _)| columns[i].as_ref().unwrap().payload(offset as usize)),
                )?;
                if batch.rows() != 0
                    && (batch_used.saturating_add(row_used) > *target
                        || batch_used.saturating_add(row_used) > budget.saturating_sub(used))
                {
                    if !emit_checked(batch, &identities)? {
                        return Ok(trace);
                    }
                    identities.clear();
                    batch_used = 0;
                    batch = DataBatch::new_empty(schema, Some(projection))?;
                }
                if row_used > *target {
                    check()?;
                    let mut row = vec![Cell::Null; schema.fields.len()];
                    for (i, required) in projection.iter().enumerate() {
                        if *required {
                            row[i] = columns[i].as_ref().unwrap().cell(offset as usize)?;
                        }
                    }
                    let version = base[offset as usize];
                    if !continue_after_output(wide(
                        row,
                        RowIdentity {
                            row_id: version.row_id,
                            begin_seq: Some(version.begin_seq),
                        },
                    ))? {
                        return Ok(trace);
                    }
                    continue;
                }
            }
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
                    columns[i].as_ref().unwrap().append(
                        &mut batch,
                        i,
                        offset as usize,
                        diagnostic.map(|c| &c.logical_projection_bytes),
                    )?;
                }
            }
            batch.finish_projected_row();
            let version = base[offset as usize];
            identities.push(RowIdentity {
                row_id: version.row_id,
                begin_seq: Some(version.begin_seq),
            });
            if batch.rows() == BATCH_ROWS {
                if !emit_checked(batch, &identities)? {
                    return Ok(trace);
                }
                identities.clear();
                batch_used = 0;
                batch = DataBatch::new_empty(schema, Some(projection))?;
            }
        }
        if batch.rows() != 0 && !emit_checked(batch, &identities)? {
            return Ok(trace);
        }
    }
    if single_block.is_some() {
        return Ok(trace);
    }
    let budget = budget.saturating_sub(directory_used);
    // Independently evaluate deltas, including when all old blocks were pruned.
    let mut latest: BTreeMap<u64, &DeltaRow> = BTreeMap::new();
    for (index, delta) in inputs.deltas.iter().enumerate() {
        check()?;
        if historical_seq.is_some() {
            if delta.begin_seq > read_seq
                || index > 0 && inputs.deltas[index - 1].row_id >= delta.row_id
            {
                return Err(corrupt("historical delta order or sequence mismatch"));
            }
            continue;
        }
        if delta.begin_seq > read_seq {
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
    let mut batch_used = 0usize;
    // Historical input is already unique and ordered by the position scan.
    // Reusing it directly avoids allocating a second tree while it is retained.
    let historical = inputs.deltas.iter().filter(|_| historical_seq.is_some());
    for delta in historical.chain(latest.values().copied()) {
        check()?;
        if is_private(delta.row_id) || target.is_some_and(|wanted| wanted != delta.row_id) {
            continue;
        }
        let Some(row) = &delta.row else { continue };
        if row.len() != schema.fields.len() {
            return Err(corrupt("invalid delta row width"));
        }
        let matches = predicate(row)?;
        check()?;
        if !matches {
            continue;
        }
        if let Some((target_bytes, wide)) = bounded.as_mut() {
            let mut row_used = 0;
            charge_batch(
                &mut row_used,
                budget,
                row.iter()
                    .zip(projection)
                    .filter_map(|(cell, required)| required.then_some(cell)),
            )?;
            if batch.rows() != 0 && batch_used.saturating_add(row_used) > *target_bytes {
                if !emit_checked(batch, &identities)? {
                    return Ok(trace);
                }
                identities.clear();
                batch_used = 0;
                batch = DataBatch::new_empty(schema, Some(projection))?;
            }
            if row_used > *target_bytes {
                let projected = row
                    .iter()
                    .zip(projection)
                    .map(|(cell, required)| if *required { cell.clone() } else { Cell::Null })
                    .collect();
                if !continue_after_output(wide(
                    projected,
                    RowIdentity {
                        row_id: delta.row_id,
                        begin_seq: Some(delta.begin_seq),
                    },
                ))? {
                    return Ok(trace);
                }
                continue;
            }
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
            if !emit_checked(batch, &identities)? {
                return Ok(trace);
            }
            identities.clear();
            batch_used = 0;
            batch = DataBatch::new_empty(schema, Some(projection))?;
        }
    }
    if batch.rows() != 0 && !emit_checked(batch, &identities)? {
        return Ok(trace);
    }
    let mut batch = DataBatch::new_empty(schema, Some(projection))?;
    identities.clear();
    batch_used = 0;
    for entry in private {
        check()?;
        if target.is_some_and(|wanted| wanted != entry.row_id) {
            continue;
        }
        let Some(row) = &entry.row else { continue };
        let matches = predicate(row)?;
        check()?;
        if !matches {
            continue;
        }
        if let Some((target_bytes, wide)) = bounded.as_mut() {
            let mut row_used = 0;
            charge_batch(
                &mut row_used,
                budget,
                row.iter()
                    .zip(projection)
                    .filter_map(|(cell, required)| required.then_some(cell)),
            )?;
            if batch.rows() != 0 && batch_used.saturating_add(row_used) > *target_bytes {
                if !emit_checked(batch, &identities)? {
                    return Ok(trace);
                }
                identities.clear();
                batch_used = 0;
                batch = DataBatch::new_empty(schema, Some(projection))?;
            }
            if row_used > *target_bytes {
                let projected = row
                    .iter()
                    .zip(projection)
                    .map(|(cell, required)| if *required { cell.clone() } else { Cell::Null })
                    .collect();
                if !continue_after_output(wide(
                    projected,
                    RowIdentity {
                        row_id: entry.row_id,
                        begin_seq: entry.begin_seq,
                    },
                ))? {
                    return Ok(trace);
                }
                continue;
            }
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
            if !emit_checked(batch, &identities)? {
                return Ok(trace);
            }
            identities.clear();
            batch_used = 0;
            batch = DataBatch::new_empty(schema, Some(projection))?;
        }
    }
    if batch.rows() != 0 {
        emit_checked(batch, &identities)?;
    }
    check_cancel(cancel)?;
    Ok(trace)
}

// Retry only a proven per-worker budget failure. Other concurrent errors may
// precede one another in scan order and must be reproduced by the serial path.
fn retryable_parallel_errors<T>(results: &[Option<Result<T>>]) -> bool {
    let mut budget_exceeded = false;
    for result in results.iter().flatten() {
        if let Err(error) = result {
            if error.code != 1037 {
                return false;
            }
            match error.message.as_str() {
                "column scan budget exceeded"
                | "parallel aggregate budget exceeded"
                | "parallel group budget exceeded" => budget_exceeded = true,
                "parallel scan stopped" => {}
                _ => return false,
            }
        }
    }
    budget_exceeded
}

fn retry_with_fewer_workers<T>(
    mut workers: usize,
    mut attempt: impl FnMut(usize, &mut bool) -> Result<Option<T>>,
) -> Result<Option<T>> {
    loop {
        let mut retry = false;
        let result = attempt(workers, &mut retry)?;
        if !retry || workers <= 2 {
            return Ok(result);
        }
        workers = (workers / 2).max(2);
    }
}

// Each bounded page is processed once, then reduced in catalog order. No SQL
// expression or thread-local execution context crosses the worker boundary.
#[allow(clippy::too_many_arguments)]
pub(crate) fn parallel_count_cold(
    view: &super::column_mvcc::ReadView<'_>,
    tenant: u64,
    table: u64,
    schema: &crate::types::Schema,
    inputs: &ScanInputs,
    cancel: &AtomicBool,
    workers: usize,
    count_columns: &[Option<usize>],
) -> Result<Option<Vec<i64>>> {
    retry_with_fewer_workers(workers, |workers, retry| {
        parallel_count_cold_attempt(
            view,
            tenant,
            table,
            schema,
            inputs,
            cancel,
            workers,
            count_columns,
            retry,
        )
    })
}

#[allow(clippy::too_many_arguments)]
fn parallel_count_cold_attempt(
    view: &super::column_mvcc::ReadView<'_>,
    tenant: u64,
    table: u64,
    schema: &crate::types::Schema,
    inputs: &ScanInputs,
    cancel: &AtomicBool,
    workers: usize,
    count_columns: &[Option<usize>],
    retry: &mut bool,
) -> Result<Option<Vec<i64>>> {
    use std::sync::atomic::Ordering;
    use std::sync::{Mutex, atomic::AtomicUsize};
    let catalog =
        super::column_catalog::catalog_snapshot(view.snapshot(), tenant, table).map_err(storage)?;
    if catalog.block_count < 8 {
        return Ok(None);
    }
    let mut pages = catalog.block_pages();
    let mut total = vec![0i64; count_columns.len()];
    let mut projection = vec![false; schema.fields.len()];
    let predicate_columns = vec![false; schema.fields.len()];
    let worker_budget = crate::types::MAX_SCAN / 2 / workers;
    #[cfg(test)]
    let worker_budget = PARALLEL_COUNT_BUDGET.with(|slot| slot.get().unwrap_or(worker_budget));
    #[cfg(test)]
    let diagnose = std::env::var_os("MORS_TEST_PARALLEL_DIAG").is_some();
    #[cfg(test)]
    if diagnose {
        eprintln!(
            "count diagnostic workers={workers} worker_budget={worker_budget} max_scan={} blocks={}",
            crate::types::MAX_SCAN,
            catalog.block_count
        );
    }
    for &column in count_columns.iter().flatten() {
        if column >= projection.len() {
            return Ok(None);
        }
        projection[column] = true;
    }
    #[cfg(test)]
    let mut max_threads = 0usize;
    #[cfg(test)]
    let cancel_on_worker = PARALLEL_COUNT_CANCEL.with(|slot| slot.get());
    #[cfg(test)]
    let hold_first = PARALLEL_COUNT_HOLD_FIRST.with(|slot| slot.get());
    #[cfg(test)]
    let started = AtomicUsize::new(0);
    #[cfg(test)]
    let peer_stopped = AtomicBool::new(false);
    loop {
        check_cancel(cancel)?;
        let mut blocks = Vec::new();
        let mut metadata_bytes = 0usize;
        for _ in 0..workers {
            // A later catalog error must not overtake an earlier block error.
            let page = match pages.next_page(1) {
                Ok(page) => page,
                Err(_) => return Ok(None),
            };
            let Some(block) = page.into_iter().next() else {
                break;
            };
            let size = match super::column_catalog::encoded_block_bytes(&block) {
                Ok(size) => size,
                Err(_) => return Ok(None),
            };
            metadata_bytes = metadata_bytes.saturating_add(size.saturating_mul(4));
            if metadata_bytes > crate::types::MAX_SCAN / 4 {
                *retry = true;
                return Ok(None);
            }
            blocks.push(block);
        }
        if blocks.is_empty() {
            break;
        }
        let next = AtomicUsize::new(0);
        let stop = AtomicBool::new(false);
        let results = Mutex::new(
            std::iter::repeat_with(|| None)
                .take(blocks.len())
                .collect::<Vec<_>>(),
        );
        #[cfg(test)]
        let worker_stats = Mutex::new(Vec::new());
        std::thread::scope(|scope| {
            for _ in 0..workers.min(blocks.len()) {
                let blocks = &blocks;
                let next = &next;
                let stop = &stop;
                let results = &results;
                let projection = &projection;
                let predicate_columns = &predicate_columns;
                let catalog = &catalog;
                #[cfg(test)]
                let started = &started;
                #[cfg(test)]
                let peer_stopped = &peer_stopped;
                #[cfg(test)]
                let worker_stats = &worker_stats;
                scope.spawn(move || {
                    loop {
                        if stop.load(Ordering::Acquire) {
                            break;
                        }
                        let index = next.fetch_add(1, Ordering::Relaxed);
                        let Some(block) = blocks.get(index) else {
                            break;
                        };
                        if stop.load(Ordering::Acquire) {
                            break;
                        }
                        #[cfg(test)]
                        {
                            started.fetch_add(1, Ordering::Relaxed);
                        }
                        let mut counts = vec![0i64; count_columns.len()];
                        #[cfg(test)]
                        crate::exec_guard::reset_stats();
                        let mut batches = 0usize;
                        let result = scan_rows_impl(
                            view,
                            tenant,
                            table,
                            ScanRowsRequest {
                                scan: ScanRequest {
                                    schema,
                                    projection,
                                    predicate_columns,
                                    inputs,
                                    budget: worker_budget,
                                    cancel,
                                },
                                private: &[],
                                target: None,
                            },
                            |_| {
                                #[cfg(test)]
                                if hold_first && index == 0 {
                                    let deadline = std::time::Instant::now()
                                        + std::time::Duration::from_secs(5);
                                    while !stop.load(Ordering::Acquire)
                                        && std::time::Instant::now() < deadline
                                    {
                                        std::thread::yield_now();
                                    }
                                    peer_stopped
                                        .store(stop.load(Ordering::Acquire), Ordering::Release);
                                }
                                Ok(true)
                            },
                            |_| Ok(true),
                            |batch, _| {
                                batches += 1;
                                #[cfg(test)]
                                if cancel_on_worker {
                                    // Cancel only after a real block produced rows.
                                    cancel.store(true, Ordering::Release);
                                }
                                let selection = (0..batch.rows() as u32).collect::<Vec<_>>();
                                for (count, column) in counts.iter_mut().zip(count_columns) {
                                    let add = if let Some(column) = column {
                                        batch.count_valid(*column, &selection).ok_or_else(|| {
                                            crate::types::Error::resource(
                                                "unsupported count vector",
                                            )
                                        })?
                                    } else {
                                        batch.rows()
                                    };
                                    *count = count.checked_add(add as i64).ok_or_else(|| {
                                        crate::types::Error::new(1105, "HY000", "COUNT overflow")
                                    })?;
                                }
                                Ok(true)
                            },
                            Some(block),
                            Some(catalog),
                            Some(stop),
                            None,
                            None,
                            None,
                        None,
)
                        .map(|trace| (counts, batches, trace, std::thread::current().id()));
                        #[cfg(test)]
                        if diagnose && let Err(error) = &result {
                            eprintln!("count diagnostic error workers={workers} budget={worker_budget} block={} rows={} encoded_bytes={} index={index} error={error:?}", block.block_id, block.rows, block.encoded_bytes);
                        }
                        if result.is_err() {
                            stop.store(true, Ordering::Release);
                        }
                        #[cfg(test)]
                        worker_stats.lock().unwrap().push((
                            crate::exec_guard::snapshot_stats(), batches, std::thread::current().id(),
                        ));
                        results.lock().unwrap()[index] = Some(result);
                    }
                });
            }
        });
        #[cfg(test)]
        {
            let mut thread_ids = std::collections::HashSet::new();
            for (stats, batches, id) in worker_stats.into_inner().unwrap() {
                for _ in 0..stats.blocks_total {
                    crate::exec_guard::record_block_seen();
                }
                for _ in 0..stats.blocks_pruned {
                    crate::exec_guard::record_block_pruned();
                }
                for i in 0..stats.columns_read {
                    crate::exec_guard::record_column_read(if i == 0 {
                        stats.column_bytes_read
                    } else {
                        0
                    });
                }
                crate::exec_guard::record_batch_agg_batches(batches);
                thread_ids.insert(id);
            }
            max_threads = max_threads.max(thread_ids.len());
            PARALLEL_COUNT_THREADS.with(|slot| slot.set(slot.get().max(max_threads)));
        }
        #[cfg(test)]
        PARALLEL_COUNT_STARTED.with(|slot| slot.set(started.load(Ordering::Relaxed)));
        #[cfg(test)]
        PARALLEL_COUNT_PEER_STOPPED.with(|slot| slot.set(peer_stopped.load(Ordering::Acquire)));
        // The first concurrent error need not be the first error in scan order.
        // Discard partial results and let the ordinary path reproduce its result
        // with the full budget; never use the user's cancellation flag to stop peers.
        if stop.load(Ordering::Acquire) {
            check_cancel(cancel)?;
            *retry = retryable_parallel_errors(&results.lock().unwrap());
            return Ok(None);
        }
        for result in results.into_inner().unwrap() {
            let (counts, _, _, _) = match result {
                None => return Ok(None),
                Some(Ok(value)) => value,
                // The serial path owns the full budget and may still succeed.
                Some(Err(_)) => return Ok(None),
            };
            for (total, count) in total.iter_mut().zip(counts) {
                *total = total
                    .checked_add(count)
                    .ok_or_else(|| crate::types::Error::new(1105, "HY000", "COUNT overflow"))?;
            }
        }
    }
    #[cfg(test)]
    PARALLEL_COUNT_COMPLETED_THREADS.with(|slot| slot.set(max_threads));
    Ok(Some(total))
}

// One partial state per block; both the pending states and the final state
// have fixed, separate budgets, independent of the number of catalog pages.
#[allow(clippy::too_many_arguments)]
pub(crate) fn parallel_group_count_cold<R: super::ParallelBlockReducer>(
    view: &super::column_mvcc::ReadView<'_>,
    tenant: u64,
    table: u64,
    schema: &crate::types::Schema,
    inputs: &ScanInputs,
    cancel: &AtomicBool,
    workers: usize,
    groups: &[usize],
    columns: &[Option<usize>],
    reducer: &R,
) -> Result<Option<R::State>> {
    retry_with_fewer_workers(workers, |workers, retry| {
        parallel_group_count_cold_attempt(
            view, tenant, table, schema, inputs, cancel, workers, groups, columns, reducer, retry,
        )
    })
}

#[allow(clippy::too_many_arguments)]
fn parallel_group_count_cold_attempt<R: super::ParallelBlockReducer>(
    view: &super::column_mvcc::ReadView<'_>,
    tenant: u64,
    table: u64,
    schema: &crate::types::Schema,
    inputs: &ScanInputs,
    cancel: &AtomicBool,
    workers: usize,
    groups: &[usize],
    columns: &[Option<usize>],
    reducer: &R,
    retry: &mut bool,
) -> Result<Option<R::State>> {
    use std::sync::{
        Mutex,
        atomic::{AtomicUsize, Ordering},
    };
    let catalog =
        super::column_catalog::catalog_snapshot(view.snapshot(), tenant, table).map_err(storage)?;
    if catalog.block_count < 8 {
        return Ok(None);
    }
    let mut pages = catalog.block_pages();
    let mut total = reducer.new_state(crate::types::MAX_RESULT / 4);
    let mut projection = vec![false; schema.fields.len()];
    for &column in groups.iter().chain(columns.iter().flatten()) {
        if column >= projection.len() {
            return Ok(None);
        }
        projection[column] = true;
    }
    let predicate_columns = vec![false; schema.fields.len()];
    let worker_budget = crate::types::MAX_SCAN / 2 / workers;
    #[cfg(test)]
    let worker_budget = PARALLEL_COUNT_BUDGET.with(|slot| slot.get().unwrap_or(worker_budget));
    #[cfg(test)]
    let group_budget = PARALLEL_GROUP_BUDGET
        .with(|slot| slot.get().unwrap_or(crate::types::MAX_RESULT / 4 / workers));
    #[cfg(not(test))]
    let group_budget = crate::types::MAX_RESULT / 4 / workers;
    #[cfg(test)]
    let cancel_on_worker = PARALLEL_COUNT_CANCEL.with(|slot| slot.get());
    #[cfg(test)]
    let mut max_threads = 0usize;
    loop {
        check_cancel(cancel)?;
        let mut blocks = Vec::new();
        let mut metadata_bytes = 0usize;
        for _ in 0..workers {
            let page = match pages.next_page(1) {
                Ok(page) => page,
                Err(_) => return Ok(None),
            };
            let Some(block) = page.into_iter().next() else {
                break;
            };
            let size = match super::column_catalog::encoded_block_bytes(&block) {
                Ok(size) => size,
                Err(_) => return Ok(None),
            };
            metadata_bytes = metadata_bytes.saturating_add(size.saturating_mul(4));
            if metadata_bytes > crate::types::MAX_SCAN / 4 {
                *retry = true;
                return Ok(None);
            }
            blocks.push(block);
        }
        if blocks.is_empty() {
            break;
        }
        let next = AtomicUsize::new(0);
        let stop = AtomicBool::new(false);
        let results = Mutex::new(
            std::iter::repeat_with(|| None)
                .take(blocks.len())
                .collect::<Vec<_>>(),
        );
        #[cfg(test)]
        let worker_stats = Mutex::new(Vec::new());
        std::thread::scope(|scope| {
            for _ in 0..workers.min(blocks.len()) {
                let (blocks, next, stop, results, projection, predicate_columns, catalog) = (
                    &blocks,
                    &next,
                    &stop,
                    &results,
                    &projection,
                    &predicate_columns,
                    &catalog,
                );
                #[cfg(test)]
                let worker_stats = &worker_stats;
                scope.spawn(move || {
                    loop {
                        if stop.load(Ordering::Acquire) {
                            break;
                        }
                        let index = next.fetch_add(1, Ordering::Relaxed);
                        let Some(block) = blocks.get(index) else {
                            break;
                        };
                        if stop.load(Ordering::Acquire) {
                            break;
                        }
                        let mut state = reducer.new_state(group_budget);
                        #[cfg(test)]
                        crate::exec_guard::reset_stats();
                        #[cfg(test)]
                        let mut batches = 0usize;
                        let result = scan_rows_impl(
                            view,
                            tenant,
                            table,
                            ScanRowsRequest {
                                scan: ScanRequest {
                                    schema,
                                    projection,
                                    predicate_columns,
                                    inputs,
                                    budget: worker_budget,
                                    cancel,
                                },
                                private: &[],
                                target: None,
                            },
                            |_| Ok(true),
                            |_| Ok(true),
                            |batch, _| {
                                #[cfg(test)]
                                {
                                    batches += 1;
                                }
                                #[cfg(test)]
                                if cancel_on_worker {
                                    cancel.store(true, Ordering::Release);
                                }
                                for index in 0..batch.rows() {
                                    scan_checkpoint(cancel, Some(stop))?;
                                    reducer.add_row(
                                        &mut state,
                                        crate::batch::RowRef::Batch(batch.row(index)),
                                    )?;
                                }
                                Ok(true)
                            },
                            Some(block),
                            Some(catalog),
                            Some(stop),
                            None,
                            None,
                            None,
                        None,
)
                        .map(|_| state);
                        #[cfg(test)]
                        if let Err(error) = &result && std::env::var_os("MORS_TEST_PARALLEL_DIAG").is_some() {
                            eprintln!("aggregate diagnostic workers={workers} scan_budget={worker_budget} group_budget={group_budget} block={} rows={} encoded_bytes={} index={index} error={error:?}", block.block_id, block.rows, block.encoded_bytes);
                        }
                        if result.is_err() {
                            stop.store(true, Ordering::Release);
                        }
                        #[cfg(test)]
                        worker_stats.lock().unwrap().push((
                            crate::exec_guard::snapshot_stats(),
                            batches,
                            std::thread::current().id(),
                            result.as_ref().err().map_or(0, |error| {
                                if error.message == "column scan budget exceeded" {
                                    8
                                } else if error.message == "parallel aggregate budget exceeded"
                                    || error.message == "parallel group budget exceeded"
                                {
                                    16
                                } else {
                                    0
                                }
                            }),
                        ));
                        results.lock().unwrap()[index] = Some(result);
                    }
                });
            }
        });
        #[cfg(test)]
        {
            let mut thread_ids = std::collections::HashSet::new();
            for (stats, batches, id, budget_failure) in worker_stats.into_inner().unwrap() {
                PARALLEL_OUTCOME.with(|slot| slot.set(slot.get() | budget_failure));
                for _ in 0..stats.blocks_total {
                    crate::exec_guard::record_block_seen();
                }
                for _ in 0..stats.blocks_pruned {
                    crate::exec_guard::record_block_pruned();
                }
                for i in 0..stats.columns_read {
                    crate::exec_guard::record_column_read(if i == 0 {
                        stats.column_bytes_read
                    } else {
                        0
                    });
                }
                crate::exec_guard::record_batch_agg_batches(batches);
                thread_ids.insert(id);
            }
            max_threads = max_threads.max(thread_ids.len());
            PARALLEL_COUNT_THREADS.with(|slot| slot.set(slot.get().max(max_threads)));
        }
        if stop.load(Ordering::Acquire) {
            check_cancel(cancel)?;
            *retry = retryable_parallel_errors(&results.lock().unwrap());
            return Ok(None);
        }
        for result in results.into_inner().unwrap() {
            let Some(Ok(state)) = result else {
                return Ok(None);
            };
            if reducer.merge(&mut total, state).is_err() {
                return Ok(None);
            }
        }
    }
    #[cfg(test)]
    PARALLEL_COUNT_COMPLETED_THREADS.with(|slot| slot.set(max_threads));
    Ok(Some(total))
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn parallel_aggregate_cold<
    P: super::ParallelScanPredicate,
    R: super::ParallelBlockReducer,
>(
    view: &super::column_mvcc::ReadView<'_>,
    tenant: u64,
    table: u64,
    schema: &crate::types::Schema,
    inputs: &ScanInputs,
    cancel: &AtomicBool,
    workers: usize,
    projection_columns: &[usize],
    reducer: &R,
    predicate: Option<&P>,
) -> Result<Option<R::State>> {
    let diagnostic = crate::scan_diagnostic::current();
    let scan_id = diagnostic.as_ref().map(|state| state.next_scan());
    let mut attempt = 0u64;
    let binding = crate::cte_diagnostics::ScanBinding {
        tenant,
        table,
        read_seq: view.read_seq,
        catalog_root: view.catalog_root,
        snapshot: std::ptr::from_ref(view.snapshot()) as usize,
    };
    retry_with_fewer_workers(workers, |workers, retry| {
        attempt = attempt.saturating_add(1);
        let mut cte_producer = None;
        let mut failure_phase = "prepare";
        let mut failure_code = 0;
        let result = parallel_aggregate_cold_attempt(
            view,
            tenant,
            table,
            schema,
            inputs,
            cancel,
            workers,
            projection_columns,
            reducer,
            predicate,
            retry,
            diagnostic
                .as_deref()
                .zip(scan_id)
                .map(|(state, scan)| (state, scan, attempt)),
            &mut cte_producer,
            &mut failure_phase,
            &mut failure_code,
        );
        let status = match &result {
            Ok(Some(_)) => "ok",
            Ok(None) if *retry && workers > 2 => "retry",
            Ok(None) => "fallback",
            Err(error) if error.code == 1317 => "cancelled",
            Err(_) => "error",
        };
        if let (Some(producer), Some(scan)) = (cte_producer, scan_id) {
            crate::cte_diagnostics::parallel_terminal(
                producer,
                scan,
                attempt,
                status,
                if status == "ok" {
                    "none"
                } else {
                    failure_phase
                },
                result
                    .as_ref()
                    .err()
                    .map_or(failure_code, |error| error.code),
                binding,
            );
        }
        if let (Some(diagnostic), Some(scan)) = (&diagnostic, scan_id) {
            if status != "ok" {
                diagnostic.failed_or_retried();
            }
            diagnostic.emit(format_args!(
                "mors_scan query_id={} scan={} attempt={} route=legacy role=attempt workers={} status={}",
                diagnostic.query_id, scan, attempt, workers, status
            ));
        }
        result
    })
}

#[allow(clippy::too_many_arguments)]
fn parallel_aggregate_cold_attempt<
    P: super::ParallelScanPredicate,
    R: super::ParallelBlockReducer,
>(
    view: &super::column_mvcc::ReadView<'_>,
    tenant: u64,
    table: u64,
    schema: &crate::types::Schema,
    inputs: &ScanInputs,
    cancel: &AtomicBool,
    workers: usize,
    projection_columns: &[usize],
    reducer: &R,
    predicate: Option<&P>,
    retry: &mut bool,
    diagnostic: Option<(&crate::scan_diagnostic::Statement, u64, u64)>,
    cte_producer: &mut Option<crate::cte_diagnostics::Producer>,
    failure_phase: &mut &'static str,
    failure_code: &mut u16,
) -> Result<Option<R::State>> {
    #[cfg(test)]
    use std::sync::{Mutex, atomic::AtomicUsize};
    use std::sync::{atomic::Ordering, mpsc};
    struct CoordinatorScan<'a> {
        diagnostic: Option<(&'a crate::scan_diagnostic::Statement, u64, u64)>,
        cpu: std::cell::Cell<Option<u64>>,
    }
    impl CoordinatorScan<'_> {
        fn span(&self) -> Option<LegacyDecodeTimer<'_>> {
            self.diagnostic.map(|_| LegacyDecodeTimer {
                start: crate::scan_diagnostic::thread_cpu_ns(),
                total: &self.cpu,
            })
        }
    }
    impl Drop for CoordinatorScan<'_> {
        fn drop(&mut self) {
            if let Some((statement, scan, attempt)) = self.diagnostic {
                statement.emit_with(|buffer| {
                    let cpu = self
                        .cpu
                        .get()
                        .map_or_else(|| "NA".to_string(), |ns| ns.to_string());
                    buffer.write_fmt(format_args!(
                        "mors_scan query_id={} scan={} attempt={} route=legacy role=coordinator scan_cpu_ns={} cycles=NA",
                        statement.query_id, scan, attempt, cpu
                    ))
                });
            }
        }
    }
    let coordinator_scan = CoordinatorScan {
        diagnostic,
        cpu: std::cell::Cell::new(Some(0)),
    };
    let catalog_result = {
        let _timer = coordinator_scan.span();
        super::column_catalog::catalog_snapshot(view.snapshot(), tenant, table)
    };
    let catalog = match catalog_result {
        Ok(catalog) => catalog,
        Err(_) => {
            check_cancel(cancel)?;
            return Ok(None);
        }
    };
    #[cfg(test)]
    if std::env::var_os("MORS_TEST_PARALLEL_DIAG").is_some() {
        eprintln!(
            "aggregate start workers={workers} blocks={}",
            catalog.block_count
        );
    }
    if catalog.block_count < 8 {
        return Ok(None);
    }
    if let Some((_, scan, attempt)) = diagnostic {
        *cte_producer = crate::cte_diagnostics::parallel_start(
            scan,
            attempt,
            workers,
            crate::cte_diagnostics::ScanBinding {
                tenant,
                table,
                read_seq: view.read_seq,
                catalog_root: view.catalog_root,
                snapshot: std::ptr::from_ref(view.snapshot()) as usize,
            },
        );
    }
    let mut pages = {
        let _timer = coordinator_scan.span();
        catalog.block_pages()
    };
    let mut total = reducer.new_state(crate::types::MAX_RESULT / 4);
    let prepare_timer = coordinator_scan.span();
    let mut projection = vec![false; schema.fields.len()];
    for &column in projection_columns {
        if column >= projection.len() {
            return Ok(None);
        }
        projection[column] = true;
    }
    let predicate_columns = predicate.map_or_else(
        || vec![false; schema.fields.len()],
        |predicate| predicate.columns().to_vec(),
    );
    let prune = predicate.map_or_else(Vec::new, |predicate| {
        super::bind_column_prune(predicate.prune(), schema, &catalog.schema)
    });
    drop(prepare_timer);
    // Coverage reserves 1/16, metadata reserves 1/8, final and worker states
    // together reserve MAX_RESULT/2 (1/8 of MAX_SCAN), leaving 5/8 (10 MiB)
    // for concurrent scan scratch and worker-local predicate evaluation
    // (total 15/16 < MAX_SCAN).
    let worker_budget = ((crate::types::MAX_SCAN / 8 * 5) / workers)
        .saturating_sub(if predicate.is_some() { 512 * 1024 } else { 0 });
    #[cfg(test)]
    let worker_budget = PARALLEL_COUNT_BUDGET.with(|slot| slot.get().unwrap_or(worker_budget));
    #[cfg(test)]
    let group_budget = PARALLEL_GROUP_BUDGET
        .with(|slot| slot.get().unwrap_or(crate::types::MAX_RESULT / 4 / workers));
    #[cfg(test)]
    let group_budget = PARALLEL_AGGREGATE_TOTAL_BUDGET
        .with(|slot| slot.get().map_or(group_budget, |total| total / workers));
    #[cfg(not(test))]
    let group_budget = crate::types::MAX_RESULT / 4 / workers;
    #[cfg(test)]
    let cancel_on_worker = PARALLEL_COUNT_CANCEL.with(|slot| slot.get());
    #[cfg(test)]
    let mut max_threads = 0usize;
    #[cfg(test)]
    let mut max_productive_threads = 0usize;
    // A wave has at most one block per worker.  Workers live only for this
    // attempt; dropping the senders on any return wakes them before scope joins.
    let stop = AtomicBool::new(false);
    #[cfg(test)]
    let worker_stats = Mutex::new(Vec::new());
    #[cfg(test)]
    let spawned = AtomicUsize::new(0);
    #[cfg(test)]
    let exited = AtomicUsize::new(0);
    #[cfg(test)]
    let processed = (0..workers)
        .map(|_| AtomicUsize::new(0))
        .collect::<Vec<_>>();
    #[cfg(test)]
    let force_reorder_enabled =
        PARALLEL_AGGREGATE_FORCE_REORDER.with(|slot| slot.get()) && workers >= 2;
    #[cfg(test)]
    let force_reorder_wave = AtomicBool::new(false);
    #[cfg(test)]
    let second_done = AtomicBool::new(false);
    let outcome = std::thread::scope(|scope| {
        let mut jobs = Vec::with_capacity(workers);
        let mut replies = Vec::with_capacity(workers);
        for _worker in 0..workers {
            let (tx, rx) = mpsc::sync_channel(0);
            jobs.push(tx);
            let (result_tx, result_rx) = mpsc::channel();
            replies.push(result_rx);
            let (stop, projection, predicate_columns, catalog, prune) =
                (&stop, &projection, &predicate_columns, &catalog, &prune);
            #[cfg(test)]
            let (worker_stats, exited, processed, force_reorder_wave, second_done) = (
                &worker_stats,
                &exited,
                &processed,
                &force_reorder_wave,
                &second_done,
            );
            #[cfg(test)]
            spawned.fetch_add(1, Ordering::Relaxed);
            scope.spawn(move || {
                let mut processed_rows = 0u64;
                while let Ok((_index, block)) = rx.recv() {
                    if stop.load(Ordering::Acquire) {
                        if result_tx.send(None).is_err() {
                            break;
                        }
                        continue;
                    }
                    #[cfg(test)]
                    while force_reorder_wave.load(Ordering::Acquire)
                        && _index == 0
                        && !second_done.load(Ordering::Acquire)
                        && !stop.load(Ordering::Acquire)
                        && !cancel.load(Ordering::Acquire)
                    {
                        std::thread::yield_now();
                    }
                    if stop.load(Ordering::Acquire) {
                        if result_tx.send(None).is_err() {
                            break;
                        }
                        continue;
                    }
                    #[cfg(test)]
                    processed[_worker].fetch_add(1, Ordering::Relaxed);
                    let mut state = reducer.new_state(group_budget);
                    #[cfg(test)]
                    crate::exec_guard::reset_stats();
                    #[cfg(test)]
                    let mut batches = 0usize;
                    let scan_counters = LegacyScanCounters {
                        decode_cpu_ns: std::cell::Cell::new(Some(0)),
                        decoded_bytes: std::cell::Cell::new(Some(0)),
                        ..LegacyScanCounters::default()
                    };
                    let object_reads = crate::scan_diagnostic::ObjectReadGuard::start(diagnostic.is_some());
                    let started = diagnostic.and_then(|_| crate::scan_diagnostic::thread_cpu_ns());
                    let reducer_cpu = std::cell::Cell::new(Some(0u64));
                    let mut scan = |mut filter: Option<&mut super::RowPredicate<'_>>| {
                        let cold_filter = |row: &ScanRow<'_>| predicate.unwrap().matches_cold(row);
                        scan_rows_impl(
                            view,
                            tenant,
                            table,
                            ScanRowsRequest {
                                scan: ScanRequest {
                                    schema,
                                    projection,
                                    predicate_columns,
                                    inputs,
                                    budget: worker_budget,
                                    cancel,
                                },
                                private: &[],
                                target: None,
                            },
                            |block| {
                                Ok(prune
                                    .iter()
                                    .all(|p| p.may_match_block(block, &catalog.schema)))
                            },
                            |row| match filter.as_mut() {
                                Some(filter) => filter(row),
                                None => Ok(true),
                            },
                            |batch, _| {
                                #[cfg(test)]
                                {
                                    batches += 1;
                                }
                                #[cfg(test)]
                                if cancel_on_worker {
                                    cancel.store(true, Ordering::Release);
                                }
                                let reducer_started = diagnostic.and_then(|_| crate::scan_diagnostic::thread_cpu_ns());
                                let reduced = (|| {
                                    for index in 0..batch.rows() {
                                        scan_checkpoint(cancel, Some(stop))?;
                                        reducer.add_row(
                                            &mut state,
                                            crate::batch::RowRef::Batch(batch.row(index)),
                                        )?;
                                        if diagnostic.is_some() {
                                            processed_rows = processed_rows.saturating_add(1);
                                        }
                                    }
                                    Ok(true)
                                })();
                                if reduced.is_ok() && diagnostic.is_some() {
                                    add_scan_count(&scan_counters.delivered_batches, 1);
                                }
                                if diagnostic.is_some() {
                                    reducer_cpu.set(reducer_started
                                        .zip(crate::scan_diagnostic::thread_cpu_ns())
                                        .zip(reducer_cpu.get())
                                        .map(|((start, end), sum)| sum.saturating_add(end.saturating_sub(start))));
                                }
                                reduced
                            },
                            Some(&block),
                            Some(catalog),
                            Some(stop),
                            predicate.map(|_| &cold_filter as &ColdPredicate<'_>),
                            None,
                            None,
                        diagnostic.map(|_| &scan_counters),
)
                    };
                    let scan_result = if let Some(predicate) = predicate {
                        predicate.with_filter(schema, cancel, |filter| scan(Some(filter)))
                    } else {
                        scan(None)
                    };
                    if let Some((diagnostic, scan_id, attempt)) = diagnostic {
                        let objects = object_reads.snapshot();
                        let cpu = started.zip(crate::scan_diagnostic::thread_cpu_ns())
                            .zip(reducer_cpu.get())
                            .map(|((start, end), reducer)| end.saturating_sub(start).saturating_sub(reducer));
                        diagnostic.emit_with(|buffer| {
                            let cpu = cpu.map_or_else(|| "NA".to_string(), |ns| ns.to_string());
                            let status = if scan_result.is_ok() { "ok" } else { "error" };
                            let decode_cpu = scan_counters.decode_cpu_ns.get().map_or_else(|| "NA".to_string(), |ns| ns.to_string());
                            let decoded = scan_counters.decoded_bytes.get().map_or_else(|| "NA".to_string(), |bytes| bytes.to_string());
                            buffer.write_fmt(format_args!("mors_scan query_id={} scan={} attempt={} route=legacy worker={} block={} scan_cpu_ns={} cycles=NA decode_cpu_ns={} decoded_bytes={} status={} blocks={} pruned={} visible_rows={} selected_rows={} delivered_batches={} repeated_payload_bytes=0 encoded_cache_delivery_bytes=0 logical_projection_bytes={} predicate_bytes={} projection_bytes={} visibility_bytes={} location_bytes={} budget_overhead_bytes={} object_bytes={} inline_bytes={} object_side_bytes={} object_payload_read_bytes={} inline_payload_read_bytes={} object_handle_hits={} object_handle_misses={} directory_delivery_bytes={}",
                                diagnostic.query_id, scan_id, attempt, _worker, block.block_id, cpu, decode_cpu, decoded, status,
                                scan_counters.blocks_seen.get(), scan_counters.blocks_pruned.get(), scan_counters.visible_rows.get(), scan_counters.selected_rows.get(), scan_counters.delivered_batches.get(), scan_counters.logical_projection_bytes.get(),
                                scan_counters.predicate_bytes.get(), scan_counters.projection_bytes.get(), scan_counters.visibility_bytes.get(), scan_counters.location_bytes.get(), scan_counters.budget_overhead_bytes.get(),
                                scan_counters.object_bytes.get(), scan_counters.inline_bytes.get(), objects.side_bytes, objects.payload_bytes, objects.inline_payload_bytes, objects.handle_hits, objects.handle_misses, objects.directory_delivery_bytes))
                        });
                    }
                    let (result, phase) = match scan_result {
                        Err(error) => (Err(error), "scan"),
                        Ok(_) => (reducer
                            .validate(&state, &mut || scan_checkpoint(cancel, Some(stop)))
                            .map(|()| state), "validate"),
                    };
                    if let Some((diagnostic, scan, attempt)) = diagnostic {
                        let code = result.as_ref().err().map_or(0, |error| error.code);
                        diagnostic.emit(format_args!(
                            "mors_scan query_id={} scan={} attempt={} route=legacy role=worker_result worker_id={} block_id={} phase={} error_code={} processed_rows={}",
                            diagnostic.query_id, scan, attempt, _worker, block.block_id, phase, code, processed_rows
                        ));
                    }
                    #[cfg(test)]
                    if let Err(error) = &result && std::env::var_os("MORS_TEST_PARALLEL_DIAG").is_some() {
                        eprintln!("aggregate diagnostic workers={workers} scan_budget={worker_budget} group_budget={group_budget} block={} rows={} encoded_bytes={} index={_index} error={error:?}", block.block_id, block.rows, block.encoded_bytes);
                    }
                    if result.is_err() {
                        stop.store(true, Ordering::Release);
                    }
                    #[cfg(test)]
                    worker_stats.lock().unwrap().push((
                        crate::exec_guard::snapshot_stats(),
                        batches,
                        std::thread::current().id(),
                        result.is_ok(),
                        result.as_ref().err().map_or(0, |error| {
                            if error.message == "column scan budget exceeded" {
                                8
                            } else if error.message == "parallel aggregate budget exceeded"
                                || error.message == "parallel group budget exceeded"
                            {
                                16
                            } else {
                                0
                            }
                        }),
                    ));
                    drop(block);
                    #[cfg(test)]
                    if force_reorder_wave.load(Ordering::Acquire) && _index == 1 {
                        second_done.store(true, Ordering::Release);
                    }
                    if result_tx.send(Some(result)).is_err() {
                        break;
                    }
                }
                if let Some((diagnostic, scan, attempt)) = diagnostic {
                    diagnostic.emit(format_args!(
                        "mors_scan query_id={} scan={} attempt={} route=legacy role=worker_exit worker_id={} processed_rows={}",
                        diagnostic.query_id, scan, attempt, _worker, processed_rows
                    ));
                }
                #[cfg(test)]
                exited.fetch_add(1, Ordering::Relaxed);
            });
        }
        loop {
            check_cancel(cancel)?;
            let mut blocks = Vec::new();
            let mut metadata_bytes = 0usize;
            for _ in 0..workers {
                let _timer = coordinator_scan.span();
                let page = match pages.next_page(1) {
                    Ok(page) => page,
                    Err(error) => {
                        #[cfg(test)]
                        if std::env::var_os("MORS_TEST_PARALLEL_DIAG").is_some() {
                            eprintln!("aggregate catalog page error: {error:?}");
                        }
                        #[cfg(not(test))]
                        let _ = error;
                        return Ok(None);
                    }
                };
                let Some(block) = page.into_iter().next() else {
                    break;
                };
                let size = match super::column_catalog::encoded_block_bytes(&block) {
                    Ok(size) => size,
                    Err(error) => {
                        #[cfg(test)]
                        if std::env::var_os("MORS_TEST_PARALLEL_DIAG").is_some() {
                            eprintln!("aggregate metadata size error: {error:?}");
                        }
                        #[cfg(not(test))]
                        let _ = error;
                        return Ok(None);
                    }
                };
                metadata_bytes = metadata_bytes.saturating_add(size.saturating_mul(4));
                #[cfg(test)]
                if std::env::var_os("MORS_TEST_PARALLEL_DIAG").is_some() {
                    eprintln!(
                        "aggregate metadata workers={workers} block={} rows={} encoded={} metadata_size={size} accumulated={metadata_bytes} limit={}",
                        block.block_id,
                        block.rows,
                        block.encoded_bytes,
                        crate::types::MAX_SCAN / 8
                    );
                }
                if metadata_bytes > crate::types::MAX_SCAN / 8 {
                    *retry = true;
                    return Ok(None);
                }
                blocks.push(block);
            }
            if blocks.is_empty() {
                break;
            }
            let count = blocks.len();
            #[cfg(test)]
            {
                second_done.store(false, Ordering::Release);
                force_reorder_wave.store(force_reorder_enabled && count >= 2, Ordering::Release);
            }
            {
                let _timer = coordinator_scan.span();
                for (index, block) in blocks.into_iter().enumerate() {
                    jobs[index]
                        .send((index, block))
                        .expect("aggregate worker exited");
                }
            }
            let results = replies
                .iter()
                .take(count)
                .map(|reply| reply.recv().expect("aggregate worker exited"))
                .collect::<Vec<_>>();
            #[cfg(test)]
            {
                let mut thread_ids = std::collections::HashSet::new();
                let mut productive_ids = std::collections::HashSet::new();
                for (stats, batches, id, success, budget_failure) in
                    std::mem::take(&mut *worker_stats.lock().unwrap())
                {
                    PARALLEL_OUTCOME.with(|slot| slot.set(slot.get() | budget_failure));
                    for _ in 0..stats.blocks_total {
                        crate::exec_guard::record_block_seen();
                    }
                    for _ in 0..stats.blocks_pruned {
                        crate::exec_guard::record_block_pruned();
                    }
                    for i in 0..stats.columns_read {
                        crate::exec_guard::record_column_read(if i == 0 {
                            stats.column_bytes_read
                        } else {
                            0
                        });
                    }
                    crate::exec_guard::record_batch_agg_batches(batches);
                    thread_ids.insert(id);
                    if success && batches > 0 {
                        productive_ids.insert(id);
                    }
                }
                max_threads = max_threads.max(thread_ids.len());
                max_productive_threads = max_productive_threads.max(productive_ids.len());
                PARALLEL_COUNT_THREADS.with(|slot| slot.set(slot.get().max(max_threads)));
            }
            if stop.load(Ordering::Acquire) {
                *failure_phase = "worker_or_validate";
                *failure_code = results
                    .iter()
                    .flatten()
                    .filter_map(|result| result.as_ref().err())
                    .find(|error| error.message != "parallel scan stopped")
                    .map_or(0, |error| error.code);
                check_cancel(cancel)?;
                *retry = retryable_parallel_errors(&results);
                return Ok(None);
            }
            #[cfg(test)]
            if force_reorder_wave.load(Ordering::Acquire) && second_done.load(Ordering::Acquire) {
                PARALLEL_AGGREGATE_REORDERED.with(|slot| slot.set(true));
            }
            for result in results {
                check_cancel(cancel)?;
                let Some(Ok(state)) = result else {
                    return Ok(None);
                };
                if let Err(error) = reducer.merge(&mut total, state) {
                    *failure_phase = "merge";
                    *failure_code = error.code;
                    #[cfg(test)]
                    if std::env::var_os("MORS_TEST_PARALLEL_DIAG").is_some() {
                        eprintln!("aggregate merge error: {error:?}");
                    }
                    #[cfg(not(test))]
                    let _ = error;
                    check_cancel(cancel)?;
                    return Ok(None);
                }
                check_cancel(cancel)?;
            }
        }
        #[cfg(test)]
        PARALLEL_COUNT_COMPLETED_THREADS.with(|slot| slot.set(max_threads));
        #[cfg(test)]
        PARALLEL_AGGREGATE_PRODUCTIVE_THREADS.with(|slot| slot.set(max_productive_threads));
        Ok(Some(total))
    });
    #[cfg(test)]
    PARALLEL_AGGREGATE_ATTEMPTS.with(|slot| {
        slot.borrow_mut().push((
            spawned.load(Ordering::Relaxed),
            exited.load(Ordering::Relaxed),
            processed
                .iter()
                .map(|n| n.load(Ordering::Relaxed))
                .collect(),
        ))
    });
    outcome
}

#[cfg(test)]
thread_local! {
    static PARALLEL_AGGREGATE_ATTEMPTS: std::cell::RefCell<Vec<(usize, usize, Vec<usize>)>> = const { std::cell::RefCell::new(Vec::new()) };
    pub(crate) static PARALLEL_OUTCOME: std::cell::Cell<u8> = const { std::cell::Cell::new(0) };
    pub(crate) static PARALLEL_COUNT_COMPLETED_THREADS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    pub(crate) static PARALLEL_AGGREGATE_PRODUCTIVE_THREADS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    static PARALLEL_AGGREGATE_FORCE_REORDER: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    static PARALLEL_AGGREGATE_REORDERED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    static PARALLEL_AGGREGATE_TOTAL_BUDGET: std::cell::Cell<Option<usize>> = const { std::cell::Cell::new(None) };
    pub(crate) static PARALLEL_COUNT_COMPLETE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    pub(crate) static PARALLEL_COUNT_THREADS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    pub(crate) static PARALLEL_COUNT_TEST_ENABLED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    pub(crate) static PARALLEL_COUNT_TEST_LIMIT: std::cell::Cell<Option<usize>> = const { std::cell::Cell::new(None) };
    pub(crate) static PARALLEL_COUNT_STARTED: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    pub(crate) static PARALLEL_COUNT_CANCEL: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    pub(crate) static PARALLEL_COUNT_BUDGET: std::cell::Cell<Option<usize>> = const { std::cell::Cell::new(None) };
    static PARALLEL_GROUP_BUDGET: std::cell::Cell<Option<usize>> = const { std::cell::Cell::new(None) };
    static PARALLEL_COUNT_HOLD_FIRST: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    static PARALLEL_COUNT_PEER_STOPPED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

#[cfg(test)]
#[path = "read_authoritative_tests.rs"]
mod authoritative_tests;
#[cfg(test)]
#[path = "read_join_diag_tests.rs"]
mod join_diag_tests;
#[cfg(test)]
#[path = "read_rocks_scan_tests.rs"]
mod rocks_scan_tests;
#[cfg(test)]
#[path = "read_tests.rs"]
mod tests;
