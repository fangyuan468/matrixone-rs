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
}

impl Default for ScanSpec {
    fn default() -> Self {
        Self {
            batch_rows: crate::batch::BATCH_ROWS,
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
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct TypedScanDiagnostic {
    pub(crate) cold_blocks: u64,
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
        Ok(Self {
            view,
            tenant,
            table,
            schema,
            catalog: std::sync::Arc::new(catalog),
            _catalog_ticket: catalog_ticket,
            id: MorselDomain::new(0)?.id,
            batch_rows: spec.batch_rows,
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
            if !self.scan_cold_block(block, cancel, io, &mut visit)? {
                return Ok(());
            }
        }
        self.scan_hot_rows(cancel, io, visit)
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
                    for (row, &offset) in visible_offsets.iter().enumerate() {
                        check_cancel(cancel)?;
                        if selected.as_ref().is_some_and(|selection| !selection[row]) {
                            batch.push_projected_value(col_idx, &crate::types::Cell::Null)?;
                            continue;
                        }
                        let offset = offset as usize;
                        match values {
                            ColdValues::Fixed(col) => {
                                let value = col.value(offset)?;
                                if sel.is_some() {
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
                                if let crate::batch::BatchValue::Date(text) = value {
                                    reserve_payload(text.len())?;
                                }
                                batch.push_projected_fixed(col_idx, value)?;
                            }
                            ColdValues::Text(col) => {
                                let value = col.get(offset)?;
                                if sel.is_some() {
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
                                reserve_payload(value.map_or(0, str::len))?;
                                batch.push_projected_text(col_idx, value)?;
                            }
                            ColdValues::Cells(col) => {
                                let cell = col
                                    .get(offset)
                                    .ok_or_else(|| corrupt("column offset out of bounds"))?;
                                if sel.is_some() {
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
                                let size = cell_payload(cell)?;
                                reserve_payload(size)?;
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

#[cfg(test)]
mod tests {
    #[test]
    fn w4_p1b1_cold_json_with_live_predicate_budget() {
        use crate::{
            batch::lease::Budget,
            engine::Engine,
            storage::{
                View,
                column_layout::{SealBudget, try_auto_seal_table},
                column_mvcc,
            },
        };
        let path = std::env::temp_dir().join(format!("mors-w4-p1b1-json-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&path);
        let engine = Engine::open_column_candidate(&path).unwrap();
        let mut session = engine.session();
        session
            .execute(
                "CREATE TABLE docs(id INT PRIMARY KEY, payload JSON)",
                &[],
                false,
            )
            .unwrap();
        let json = format!("[{}0]", "0,".repeat(20_000));
        session
            .execute(
                &format!("INSERT INTO docs VALUES (1, '{json}')"),
                &[],
                false,
            )
            .unwrap();
        let expected = session
            .execute("SELECT payload FROM docs WHERE id = 1", &[], false)
            .unwrap()
            .rows[0][0]
            .clone();
        let db = engine.test_db();
        let snapshot = db.begin_read().unwrap();
        let view = View::Read(&snapshot, 0, None);
        let access = view.column_access();
        let schema = view.schema("default.docs").unwrap();
        drop(access);
        drop(snapshot);
        assert!(matches!(
            try_auto_seal_table(
                db,
                0,
                schema.id.unwrap(),
                &schema.primary,
                1,
                16 * 1024 * 1024,
                SealBudget {
                    max_rows: 1,
                    max_bytes: 16 * 1024 * 1024,
                    max_blocks: 1
                }
            )
            .unwrap(),
            Some(column_mvcc::CommitOutcome::Committed(_))
        ));
        let snapshot = db.begin_read().unwrap();
        let view = View::Read(&snapshot, 0, None);
        let budget = Budget::new(64 * 1024 * 1024);
        let cancel = AtomicBool::new(false);
        view.with_scan(
            "default.docs",
            &ScanSpec::default(),
            &budget,
            &cancel,
            |source| {
                source.for_each_morsel(&cancel, |morsel| {
                    assert!(!morsel.is_hot());
                    let predicate = source.decode(
                        morsel,
                        &ColumnMask::new(vec![true, false])?,
                        None,
                        &cancel,
                    )?;
                    let pressure = budget.reserve(budget.remaining() - 128)?;
                    let used = budget.used();
                    let err = source
                        .decode(morsel, &ColumnMask::new(vec![false, true])?, None, &cancel)
                        .err()
                        .unwrap();
                    assert_eq!(err.code, 1037);
                    assert_eq!(budget.used(), used);
                    drop(pressure);
                    let result = source.decode(
                        morsel,
                        &ColumnMask::new(vec![false, true])?,
                        None,
                        &cancel,
                    )?;
                    assert!(
                        result
                            .chunk()
                            .value(crate::batch::SlotId(1), 0)?
                            .into_cell()
                            == expected
                    );
                    assert!(result.read_bytes().decoded >= json.len() as u64);
                    drop(predicate);
                    Ok(false)
                })
            },
        )
        .unwrap();
        assert_eq!(budget.used(), 0);
        drop((snapshot, session, engine));
        let _ = std::fs::remove_dir_all(path);
    }
    #[test]
    fn w4_p1b1_catalog_budget_and_subscription_identity() {
        use crate::{batch::lease::Budget, engine::Engine, kv::ReadableTable, storage::View};
        let path = std::env::temp_dir().join(format!("mors-w4-p1b1-schema-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&path);
        let engine = Engine::open_column_candidate(&path).unwrap();
        let mut system = engine.session();
        for name in ["publisher", "subscriber"] {
            system
                .execute(
                    &format!("CREATE ACCOUNT {name} ADMIN_NAME admin IDENTIFIED BY 'synthetic'"),
                    &[],
                    false,
                )
                .unwrap();
        }
        let publisher_id = engine
            .internal_account_admin("publisher", "admin")
            .unwrap()
            .unwrap()
            .tenant;
        let subscriber_id = engine
            .internal_account_admin("subscriber", "admin")
            .unwrap()
            .unwrap()
            .tenant;
        let mut publisher = engine.session_for_tenant(publisher_id).unwrap();
        let mut subscriber = engine.session_for_tenant(subscriber_id).unwrap();
        for sql in [
            "CREATE DATABASE source",
            "CREATE TABLE source.items(id INT PRIMARY KEY, v VARCHAR(64) DEFAULT 'synthetic')",
            "INSERT INTO source.items VALUES (1, 'a')",
            "CREATE PUBLICATION shared_items DATABASE source ACCOUNT subscriber",
        ] {
            publisher.execute(sql, &[], false).unwrap();
        }
        subscriber
            .execute(
                "CREATE DATABASE shared FROM publisher PUBLICATION shared_items",
                &[],
                false,
            )
            .unwrap();
        let snapshot = engine.test_db().begin_read().unwrap();
        let view = View::Read(&snapshot, subscriber_id, None);
        let cancel = AtomicBool::new(false);
        let tiny = Budget::new(1);
        let err = view
            .with_scan("shared.items", &ScanSpec::default(), &tiny, &cancel, |_| {
                panic!("schema must be reserved before decoding")
            })
            .unwrap_err();
        assert_eq!(err.code, 1037);
        assert_eq!(tiny.used(), 0);
        let budget = Budget::new(8 * 1024 * 1024);
        assert_eq!(
            view.with_scan(
                "missing.items",
                &ScanSpec::default(),
                &budget,
                &cancel,
                |_| Ok(())
            )
            .unwrap_err()
            .code,
            1049
        );
        assert_eq!(
            view.with_scan(
                "mo_catalog.mo_account",
                &ScanSpec::default(),
                &budget,
                &cancel,
                |_| Ok(())
            )
            .unwrap_err()
            .code,
            1064
        );
        assert_eq!(
            view.with_scan(
                "mo_catalog.mo_pitr",
                &ScanSpec::default(),
                &budget,
                &cancel,
                |_| Ok(())
            )
            .unwrap_err()
            .code,
            1146
        );
        View::Read(&snapshot, publisher_id, None)
            .with_scan(
                "source.items",
                &ScanSpec::default(),
                &budget,
                &cancel,
                |_| Ok(()),
            )
            .unwrap();
        assert_eq!(budget.used(), 0);
        let mut table_id = 0;
        view.with_scan(
            "shared.items",
            &ScanSpec::default(),
            &budget,
            &cancel,
            |source| {
                assert!(budget.used() > 0);
                assert_eq!(source.tenant, publisher_id);
                table_id = source.table;
                let mut count = 0;
                source.for_each_morsel(&cancel, |morsel| {
                    let chunk = source.decode(
                        morsel,
                        &ColumnMask::new(vec![true, true])?,
                        None,
                        &cancel,
                    )?;
                    count += chunk.chunk().selected().len();
                    Ok(true)
                })?;
                assert_eq!(count, 1);
                Ok(())
            },
        )
        .unwrap();
        assert_eq!(budget.used(), 0);
        drop(snapshot);

        // The subscription fits, but a large publication does not. A malformed
        // publication distinguishes reservation failure from JSON decoding.
        let db = engine.test_db();
        let publication_key =
            crate::publication_storage::publication_key(publisher_id, "shared_items");
        let subscription_key =
            crate::publication_storage::subscription_key(subscriber_id, "shared");
        let snap = db.begin_read().unwrap();
        let publication = crate::publication_storage::read_publication(
            &snap
                .open_table(crate::publication_storage::PUBLICATIONS)
                .unwrap(),
            publisher_id,
            "shared_items",
        )
        .unwrap()
        .unwrap();
        let sub_len = snap
            .open_table(crate::publication_storage::SUBSCRIPTIONS)
            .unwrap()
            .get(subscription_key.as_str())
            .unwrap()
            .unwrap()
            .value()
            .len();
        drop(snap);
        let mut large = publication.clone();
        large.comment = "x".repeat(32 * 1024);
        let large_bytes = serde_json::to_vec(&large).unwrap();
        let tight = Budget::new(sub_len * 128 + 4096 + 1024);
        let malformed = vec![b'!'; 32 * 1024];
        for bytes in [&large_bytes, &malformed] {
            let tx = db.begin_write().unwrap();
            tx.open_table(crate::publication_storage::PUBLICATIONS)
                .unwrap()
                .insert(publication_key.as_str(), bytes.as_slice())
                .unwrap();
            tx.commit().unwrap();
            let snap = db.begin_read().unwrap();
            let view = View::Read(&snap, subscriber_id, None);
            assert_eq!(
                view.with_scan(
                    "shared.items",
                    &ScanSpec::default(),
                    &tight,
                    &cancel,
                    |_| Ok(())
                )
                .unwrap_err()
                .code,
                1037
            );
            assert_eq!(tight.used(), 0);
            let result = view.with_scan(
                "shared.items",
                &ScanSpec::default(),
                &budget,
                &cancel,
                |_| {
                    assert!(budget.used() >= (sub_len + large_bytes.len()) * 128 + 8192);
                    Ok(())
                },
            );
            if bytes == &large_bytes {
                result.unwrap();
                let error = view
                    .with_scan(
                        "shared.items",
                        &ScanSpec::default(),
                        &budget,
                        &cancel,
                        |_| Err(crate::types::Error::resource("synthetic early exit")),
                    )
                    .unwrap_err();
                assert_eq!(error.code, 1037);
            } else {
                assert_ne!(result.unwrap_err().code, 1037);
            }
            assert_eq!(budget.used(), 0);
        }
        let tx = db.begin_write().unwrap();
        tx.open_table(crate::publication_storage::PUBLICATIONS)
            .unwrap()
            .insert(
                publication_key.as_str(),
                serde_json::to_vec(&publication).unwrap().as_slice(),
            )
            .unwrap();
        tx.commit().unwrap();
        let marker = crate::storage::column_catalog::layout_key(publisher_id, table_id);
        for value in [None, Some(&[2u8][..]), Some(&[2u8, 3][..])] {
            let tx = engine.test_db().begin_write().unwrap();
            if let Some(value) = value {
                tx.column_put(&marker, value).unwrap();
            } else {
                tx.column_delete(&marker).unwrap();
            }
            tx.commit().unwrap();
            let snapshot = engine.test_db().begin_read().unwrap();
            let view = View::Read(&snapshot, subscriber_id, None);
            let access = view.column_access();
            let expected = view.column_table("shared.items");
            drop(access);
            let actual = view.with_scan(
                "shared.items",
                &ScanSpec::default(),
                &budget,
                &cancel,
                |_| Ok(()),
            );
            match value {
                None => {
                    assert!(matches!(expected, Ok(None)));
                    assert!(actual.is_err());
                }
                Some(_) => assert_eq!(actual.unwrap_err().message, expected.err().unwrap().message),
            }
            assert_eq!(budget.used(), 0);
        }
        // A malformed synthetic catalog record proves the reservation fails
        // before schema deserialization, rather than at a later scan step.
        let snapshot = engine.test_db().begin_read().unwrap();
        let key = View::Read(&snapshot, subscriber_id, None)
            .read_key("shared.items")
            .unwrap();
        drop(snapshot);
        let tx = engine.test_db().begin_write().unwrap();
        tx.open_table(crate::storage::CATALOG)
            .unwrap()
            .insert(key.as_str(), b"{malformed".as_slice())
            .unwrap();
        tx.commit().unwrap();
        let snapshot = engine.test_db().begin_read().unwrap();
        let view = View::Read(&snapshot, subscriber_id, None);
        let error = view
            .with_scan("shared.items", &ScanSpec::default(), &tiny, &cancel, |_| {
                Ok(())
            })
            .unwrap_err();
        assert_eq!(error.code, 1037);
        let malformed = view
            .with_scan(
                "shared.items",
                &ScanSpec::default(),
                &budget,
                &cancel,
                |_| Ok(()),
            )
            .unwrap_err();
        assert_ne!(malformed.code, 1037);
        assert_eq!(tiny.used(), 0);
        assert_eq!(budget.used(), 0);
        drop(snapshot);
        drop((subscriber, publisher, system, engine));
        let _ = std::fs::remove_dir_all(path);
    }
    use super::*;
    use crate::rocks::ReadableDatabase;

    #[test]
    fn w4_p1b1_budget_remaining_tracks_reservations() {
        let budget = crate::batch::lease::Budget::new(32);
        assert_eq!(budget.remaining(), 32);
        let first = budget.reserve(12).unwrap();
        let second = budget.reserve(20).unwrap();
        assert_eq!(budget.remaining(), 0);
        assert!(budget.reserve(1).is_err());
        drop(first);
        assert_eq!(budget.remaining(), 12);
        drop(second);
        assert_eq!(budget.remaining(), 32);
        assert_eq!(budget.used(), 0);
    }

    #[test]
    fn w4_p1b1_selection_rejects_other_morsels_and_out_of_bounds() {
        use crate::batch::{SelectionVector, lease::Budget};

        let first = MorselDomain::new(3).unwrap();
        let second = MorselDomain::new(3).unwrap();
        let range = SelectionVector::Range { start: 1, len: 2 };
        first
            .validate_selection(first.bind_selection(&range))
            .unwrap();
        assert!(
            second
                .validate_selection(first.bind_selection(&range))
                .is_err()
        );
        let budget = Budget::new(32);
        let indices = SelectionVector::from_indices(&budget, &[0, 3]).unwrap();
        assert!(
            first
                .validate_selection(first.bind_selection(&indices))
                .is_err()
        );
        drop(indices);
        assert_eq!(budget.used(), 0);
        let overflow = SelectionVector::Range {
            start: u32::MAX,
            len: 2,
        };
        assert!(
            first
                .validate_selection(first.bind_selection(&overflow))
                .is_err()
        );
    }

    #[test]
    fn w4_p1b1_fixed_span_rejects_corruption_and_refunds_budget() {
        use crate::batch::lease::Budget;
        use crate::storage::column_format::{decode_fixed_span, encode_column};
        use crate::types::{Cell, Kind};

        let cancel = AtomicBool::new(false);
        let encoded =
            encode_column(&Kind::Int, 7, &[Cell::Int(4), Cell::Null, Cell::Int(9)]).unwrap();
        let budget = Budget::new(4096);
        let (column, ticket) =
            decode_fixed_span(&Kind::Int, 7, &encoded.bytes, 3, 1..3, &budget, &cancel).unwrap();
        assert_eq!(column.len(), 2);
        assert_eq!(column.value(0).unwrap().into_cell(), Cell::Null);
        assert_eq!(column.value(1).unwrap().into_cell(), Cell::Int(9));
        drop((column, ticket));
        assert_eq!(budget.used(), 0);
        let mut damaged = encoded.bytes.clone();
        *damaged.last_mut().unwrap() ^= 1;
        assert!(decode_fixed_span(&Kind::Int, 7, &damaged, 3, 0..1, &budget, &cancel).is_err());
        assert!(
            decode_fixed_span(
                &Kind::Int,
                7,
                &encoded.bytes[..31],
                3,
                0..1,
                &budget,
                &cancel
            )
            .is_err()
        );
        assert!(
            decode_fixed_span(&Kind::Int, 7, &encoded.bytes, 4, 0..1, &budget, &cancel).is_err()
        );
        assert_eq!(budget.used(), 0);
        let tiny = Budget::new(1);
        assert!(decode_fixed_span(&Kind::Int, 7, &encoded.bytes, 3, 0..1, &tiny, &cancel).is_err());
        assert_eq!(tiny.used(), 0);
        cancel.store(true, std::sync::atomic::Ordering::Release);
        assert!(
            decode_fixed_span(&Kind::Int, 7, &encoded.bytes, 3, 0..1, &budget, &cancel).is_err()
        );
        assert_eq!(budget.used(), 0);
    }

    #[test]
    fn w4_p1b1_fixed_span_preserves_supported_types() {
        use crate::batch::lease::Budget;
        use crate::storage::column_format::{decode_fixed_span, encode_column};
        use crate::types::{Cell, Kind};

        let examples = [
            (Kind::Uint64, Cell::UInt(u64::MAX)),
            (Kind::Float, Cell::Float(3.5)),
            (Kind::Date, Cell::Date("2024-02-29".into())),
            (
                Kind::Decimal(20, 2),
                Cell::Decimal("1234567890123456.78".into()),
            ),
        ];
        let cancel = AtomicBool::new(false);
        let budget = Budget::new(4096);
        for (kind, value) in examples {
            let bytes = encode_column(&kind, 1, &[Cell::Null, value.clone()])
                .unwrap()
                .bytes;
            let (column, ticket) =
                decode_fixed_span(&kind, 1, &bytes, 2, 1..2, &budget, &cancel).unwrap();
            assert_eq!(column.value(0).unwrap().into_cell(), value);
            drop((column, ticket));
            assert_eq!(budget.used(), 0);
        }
        let dates = [
            Cell::Date("2024-02-29".into()),
            Cell::Date("0000-00-00".into()),
        ];
        let encoded = encode_column(&Kind::Date, 1, &dates).unwrap();
        let tight = Budget::new(100);
        let error = decode_fixed_span(&Kind::Date, 1, &encoded.bytes, 2, 0..2, &tight, &cancel)
            .err()
            .unwrap();
        assert_eq!(error.code, 1037);
        assert_eq!(tight.used(), 0);
        let (column, ticket) =
            decode_fixed_span(&Kind::Date, 1, &encoded.bytes, 2, 0..2, &budget, &cancel).unwrap();
        assert_eq!(column.decoded_value_bytes(), 20);
        for (i, date) in dates.iter().enumerate() {
            assert_eq!(column.value(i).unwrap().into_cell(), *date);
        }
        drop((column, ticket));
        assert_eq!(budget.used(), 0);
    }

    #[test]
    fn w4_p1b1_wide_decimal_cold_and_hot_match_sql() {
        use crate::batch::{SelectionVector, SlotId, lease::Budget};
        use crate::engine::Engine;
        use crate::storage::{
            View,
            column_layout::{SealBudget, try_auto_seal_table},
        };

        let path = std::env::temp_dir().join(format!("mors-w4-p1b1-wide-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&path);
        let engine = Engine::open_column_candidate(&path).unwrap();
        let mut session = engine.session();
        session
            .execute(
                "CREATE TABLE wide_values(id INT PRIMARY KEY, v DECIMAL(39,2))",
                &[],
                false,
            )
            .unwrap();
        session.execute("INSERT INTO wide_values VALUES (1, '1234567890123456789012345678901234567.89'), (2, NULL)", &[], false).unwrap();
        let db = engine.test_db();
        let snapshot = db.begin_read().unwrap();
        let view = View::Read(&snapshot, 0, None);
        let access = view.column_access();
        let schema = view.schema("default.wide_values").unwrap();
        drop(access);
        drop(snapshot);
        assert!(
            try_auto_seal_table(
                db,
                0,
                schema.id.unwrap(),
                &schema.primary,
                2,
                16 * 1024 * 1024,
                SealBudget {
                    max_rows: 2,
                    max_bytes: 16 * 1024 * 1024,
                    max_blocks: 1
                }
            )
            .unwrap()
            .is_some()
        );
        session.execute("INSERT INTO wide_values VALUES (3, '9876543210987654321098765432101234567.89'), (4, NULL)", &[], false).unwrap();
        let expected = session
            .execute("SELECT id, v FROM wide_values ORDER BY id", &[], false)
            .unwrap()
            .rows;
        let snapshot = db.begin_read().unwrap();
        let view = View::Read(&snapshot, 0, None);
        let budget = Budget::new(8 * 1024 * 1024);
        let cancel = AtomicBool::new(false);
        let mask = ColumnMask::new(vec![true, true]).unwrap();
        let mut actual = Vec::new();
        view.with_scan(
            "default.wide_values",
            &ScanSpec::default(),
            &budget,
            &cancel,
            |source| {
                let mut saw_hot = false;
                let mut saw_cold = false;
                source.for_each_morsel(&cancel, |morsel| {
                    saw_hot |= morsel.is_hot();
                    saw_cold |= !morsel.is_hot();
                    let chunk = source.decode(morsel, &mask, None, &cancel)?;
                    if morsel.physical_len() >= 2 {
                        let indices = [morsel.physical_len() - 1, 0, morsel.physical_len() - 1];
                        let selection = SelectionVector::from_indices(&budget, &indices)?;
                        let projected = source.decode(
                            morsel,
                            &mask,
                            Some(morsel.bind_selection(&selection)),
                            &cancel,
                        )?;
                        for (logical, &physical) in indices.iter().enumerate() {
                            for column in 0..2 {
                                assert_eq!(
                                    projected
                                        .chunk()
                                        .value(SlotId(column), logical)?
                                        .into_cell(),
                                    chunk
                                        .chunk()
                                        .value(SlotId(column), physical as usize)?
                                        .into_cell()
                                );
                            }
                        }
                    }
                    for row in 0..chunk.chunk().selected().len() {
                        actual.push(vec![
                            chunk.chunk().value(SlotId(0), row)?.into_cell(),
                            chunk.chunk().value(SlotId(1), row)?.into_cell(),
                        ]);
                    }
                    Ok(true)
                })?;
                assert!(saw_hot && saw_cold);
                Ok(())
            },
        )
        .unwrap();
        actual.sort_by_key(|row| match &row[0] {
            crate::types::Cell::Int(id) => *id,
            _ => unreachable!(),
        });
        assert_eq!(actual, expected);
        assert_eq!(budget.used(), 0);
        drop((snapshot, session, engine));
        let _ = std::fs::remove_dir_all(&path);
    }

    #[test]
    fn w4_p1f_q6_visibility_io_releases_metrics_lock() {
        use crate::batch::{SlotId, lease::Budget};
        use crate::engine::Engine;
        use crate::storage::{
            View, column_format,
            column_layout::{SealBudget, try_auto_seal_table},
        };
        use crate::types::Cell;
        use std::sync::mpsc;
        use std::time::Duration;

        let path = std::env::temp_dir().join(format!(
            "mors-q6-visibility-lock-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let engine = Engine::open_column_candidate(&path).unwrap();
        engine.stop_column_maintenance_for_test();
        let mut session = engine.session();
        session
            .execute(
                "CREATE TABLE items(id INT PRIMARY KEY, qty INT)",
                &[],
                false,
            )
            .unwrap();
        session
            .execute("INSERT INTO items VALUES (1, 7), (2, 8)", &[], false)
            .unwrap();
        let db = engine.test_db();
        let snapshot = db.begin_read().unwrap();
        let view = View::Read(&snapshot, 0, None);
        let access = view.column_access();
        let schema = view.schema("default.items").unwrap();
        drop(access);
        drop(snapshot);
        assert!(
            try_auto_seal_table(
                db,
                0,
                schema.id.unwrap(),
                &schema.primary,
                2,
                16 * 1024 * 1024,
                SealBudget {
                    max_rows: 2,
                    max_bytes: 16 * 1024 * 1024,
                    max_blocks: 1
                },
            )
            .unwrap()
            .is_some()
        );
        let snapshot = db.begin_read().unwrap();
        let view = View::Read(&snapshot, 0, None);
        let budget = Budget::new(8 * 1024 * 1024);
        let cancel = AtomicBool::new(false);
        let _diagnostic = crate::scan_diagnostic::StatementGuard::start("q6-visibility-lock");
        view.with_scan(
            "default.items",
            &ScanSpec::default(),
            &budget,
            &cancel,
            |source| {
                // Count the directory handoffs separately so a later empty-seen
                // handoff proves that the first internal column has been reached.
                let directory_calls = std::cell::Cell::new(0usize);
                let directory_io = |read: &mut dyn FnMut() -> Result<()>| {
                    directory_calls.set(directory_calls.get() + 1);
                    read()
                };
                let mut pages = source.catalog.block_pages();
                drop(pages.next_scan_block(&budget, Some(&directory_io))?);
                assert!(directory_calls.get() > 0);

                std::thread::scope(|scope| -> Result<()> {
                    let (probe_tx, probe_rx) = mpsc::channel::<()>();
                    let (result_tx, result_rx) = mpsc::channel();
                    let source_ref = &source;
                    let probe = scope.spawn(move || {
                        while probe_rx.recv().is_ok() {
                            let seen = source_ref.metrics.try_lock().ok().map(|metrics| {
                                metrics
                                    .seen_columns
                                    .iter()
                                    .map(|(_, column)| *column)
                                    .collect::<Vec<_>>()
                            });
                            if result_tx.send(seen).is_err() {
                                break;
                            }
                        }
                    });
                    let empty_calls = std::cell::Cell::new(0usize);
                    let second_column = std::cell::Cell::new(false);
                    let io = |read: &mut dyn FnMut() -> Result<()>| {
                        // Probe from another thread on both sides of the actual
                        // native read, including the permit-reacquisition edge.
                        let check = || -> Result<()> {
                            probe_tx.send(()).map_err(crate::types::storage)?;
                            let seen = result_rx
                                .recv_timeout(Duration::from_secs(10))
                                .map_err(crate::types::storage)?
                                .ok_or_else(|| {
                                    crate::types::storage("metrics lock held during scan I/O")
                                })?;
                            if seen.is_empty() {
                                empty_calls.set(empty_calls.get() + 1);
                            }
                            if seen == [column_format::ROW_ID_COLUMN] {
                                second_column.set(true);
                            }
                            Ok(())
                        };
                        check()?;
                        read()?;
                        check()
                    };
                    let mut visibility = ReadBytes::default();
                    let scan = source.for_each_morsel_with_io(&cancel, Some(&io), |morsel, _| {
                        let MorselKind::Cold { block, .. } = &morsel.kind else {
                            panic!("expected cold block")
                        };
                        let state = block.state.lock().unwrap();
                        visibility = state.visibility_bytes;
                        let encoded: u64 = block
                            .meta
                            .columns
                            .iter()
                            .filter(|column| {
                                [
                                    column_format::ROW_ID_COLUMN,
                                    column_format::BEGIN_SEQ_COLUMN,
                                ]
                                .contains(&column.column_id)
                            })
                            .map(|column| column.bytes)
                            .sum();
                        assert_eq!(visibility.compressed, encoded);
                        assert_eq!(visibility.decoded, 2 * 2 * 8);
                        assert_eq!(source.metrics().compressed_bytes, encoded);
                        assert_eq!(source.metrics().decoded_bytes, visibility.decoded);
                        drop(state);
                        let chunk = source.decode(
                            morsel,
                            &ColumnMask::new(vec![true, false])?,
                            None,
                            &cancel,
                        )?;
                        assert_eq!(chunk.chunk().value(SlotId(0), 0)?.into_cell(), Cell::Int(1));
                        assert_eq!(chunk.chunk().value(SlotId(0), 1)?.into_cell(), Cell::Int(2));
                        Ok(false)
                    });
                    drop(probe_tx);
                    probe.join().unwrap();
                    scan?;
                    assert!(
                        empty_calls.get() > 2 * directory_calls.get(),
                        "first internal column did not issue I/O"
                    );
                    assert!(
                        second_column.get(),
                        "second internal column did not issue I/O"
                    );
                    let before = source.metrics();
                    source.for_each_morsel(&cancel, |_| Ok(false))?;
                    let after = source.metrics();
                    assert_eq!(
                        after.repeated_column_reads - before.repeated_column_reads,
                        2
                    );
                    assert_eq!(
                        after.compressed_bytes - before.compressed_bytes,
                        visibility.compressed
                    );
                    assert_eq!(
                        after.decoded_bytes - before.decoded_bytes,
                        visibility.decoded
                    );
                    if let Some(diagnostic) = source.diagnostic_metrics() {
                        assert_eq!(diagnostic.visibility_bytes, visibility.compressed * 2);
                        assert_eq!(diagnostic.repeated_payload_bytes, visibility.compressed);
                    }
                    Ok(())
                })
            },
        )
        .unwrap();
        assert_eq!(budget.used(), 0);
        drop((snapshot, session, engine));
        std::fs::remove_dir_all(path).unwrap();
    }

    #[test]
    fn w4_p1b1_cold_hot_switch_and_late_projection() {
        use crate::batch::{SelectionVector, SlotId, lease::Budget};
        use crate::engine::Engine;
        use crate::storage::{
            View,
            column_layout::{SealBudget, try_auto_seal_table},
            column_mvcc,
        };
        use crate::types::Cell;

        let path =
            std::env::temp_dir().join(format!("mors-w4-p1b1-cold-hot-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&path);
        let engine = Engine::open_column_candidate(&path).unwrap();
        let mut session = engine.session();
        session
            .execute(
                "CREATE TABLE items(id INT PRIMARY KEY, qty INT, price DECIMAL(10,2), tag VARCHAR(32))",
                &[],
                false,
            )
            .unwrap();
        for id in 1..=16 {
            session
                .execute(
                    &format!(
                        "INSERT INTO items VALUES ({id}, {}, '{}.50', 'cold-{id}')",
                        id % 4,
                        id * 10
                    ),
                    &[],
                    false,
                )
                .unwrap();
        }
        let db = engine.test_db();
        let snapshot = db.begin_read().unwrap();
        let view = View::Read(&snapshot, 0, None);
        let access = view.column_access();
        let schema = view.schema("default.items").unwrap();
        drop(access);
        drop(snapshot);
        assert!(matches!(
            try_auto_seal_table(
                db,
                0,
                schema.id.unwrap(),
                &schema.primary,
                16,
                16 * 1024 * 1024,
                SealBudget {
                    max_rows: 16,
                    max_bytes: 16 * 1024 * 1024,
                    max_blocks: 1,
                },
            )
            .unwrap(),
            Some(column_mvcc::CommitOutcome::Committed(_))
        ));
        // Mutate cold rows (update + delete) and add new hot rows.
        session
            .execute(
                "UPDATE items SET qty = 2, tag = 'upd-4' WHERE id = 4",
                &[],
                false,
            )
            .unwrap();
        session
            .execute("DELETE FROM items WHERE id = 2", &[], false)
            .unwrap();
        session
            .execute(
                "INSERT INTO items VALUES (17, 2, '170.50', 'hot-17'), (18, 1, '180.50', 'hot-18')",
                &[],
                false,
            )
            .unwrap();
        let sql_expected = session
            .execute(
                "SELECT id, price, tag FROM items WHERE qty = 2 ORDER BY id",
                &[],
                false,
            )
            .unwrap()
            .rows;
        drop(session);

        let snapshot = db.begin_read().unwrap();
        let view = View::Read(&snapshot, 0, None);
        let budget = Budget::new(8 * 1024 * 1024);
        let cancel = AtomicBool::new(false);
        let pred_mask = ColumnMask::new(vec![false, true, false, false]).unwrap();
        let proj_mask = ColumnMask::new(vec![true, false, true, true]).unwrap();
        assert_eq!(pred_mask.as_slice().len(), schema.fields.len());
        let mut actual = Vec::new();
        let mut final_metrics = ScanMetrics::default();
        let spec = ScanSpec { batch_rows: 5 };
        let _diagnostic = crate::scan_diagnostic::StatementGuard::start("p1f-window-test");
        view.with_scan("default.items", &spec, &budget, &cancel, |source| {
            source.for_each_morsel(&cancel, |morsel| {
                if morsel.is_hot() {
                    return Ok(false);
                }
                let barrier = std::sync::Barrier::new(3);
                let results = std::thread::scope(|scope| {
                    let workers: Vec<_> = (0..2)
                        .map(|_| {
                            scope.spawn(|| {
                                barrier.wait();
                                source
                                    .decode(morsel, &pred_mask, None, &cancel)
                                    .map(|c| c.read_bytes())
                            })
                        })
                        .collect();
                    barrier.wait();
                    workers
                        .into_iter()
                        .map(|w| w.join().unwrap())
                        .collect::<Result<Vec<_>>>()
                })?;
                assert_eq!(
                    results
                        .iter()
                        .filter(|b| **b != ReadBytes::default())
                        .count(),
                    1
                );
                assert!(results.iter().any(|b| b.compressed > 0 && b.decoded > 0));
                Ok(false)
            })
        })
        .unwrap();
        // Force an empty-selection decoder to wait behind the ownership lock.
        // Its allocation proves it passed the entry cancellation check.
        let cancelled = view
            .with_scan("default.items", &spec, &budget, &cancel, |source| {
                source.for_each_morsel(&cancel, |morsel| {
                    let MorselKind::Cold { block, .. } = &morsel.kind else {
                        panic!("expected cold morsel")
                    };
                    let guard = block.state.lock().unwrap();
                    let before = budget.used();
                    let empty = SelectionVector::Range { start: 0, len: 0 };
                    std::thread::scope(|scope| {
                        let worker = scope.spawn(|| {
                            source.decode(
                                morsel,
                                &pred_mask,
                                Some(morsel.bind_selection(&empty)),
                                &cancel,
                            )
                        });
                        let deadline =
                            std::time::Instant::now() + std::time::Duration::from_secs(10);
                        while budget.used() == before && std::time::Instant::now() < deadline {
                            std::thread::yield_now();
                        }
                        let waiting = budget.used() > before;
                        cancel.store(true, std::sync::atomic::Ordering::Release);
                        drop(guard);
                        let result = worker.join().unwrap();
                        assert!(waiting, "decoder did not reach the ownership lock");
                        assert_eq!(result.err().unwrap().code, 1317);
                    });
                    assert!(block.state.lock().unwrap().visibility_bytes.compressed > 0);
                    Ok(false)
                })
            })
            .unwrap_err();
        assert_eq!(cancelled.code, 1317);
        cancel.store(false, std::sync::atomic::Ordering::Release);
        assert_eq!(budget.used(), 0);
        view.with_scan("default.items", &spec, &budget, &cancel, |source| {
            let pressure = budget.reserve(budget.remaining() - 100)?;
            let used = budget.used();
            let error = source.for_each_morsel(&cancel, |_| Ok(true)).unwrap_err();
            assert_eq!(error.code, 1037);
            assert_eq!(budget.used(), used);
            assert_eq!(source.metrics(), ScanMetrics::default());
            drop(pressure);
            let mut cold_windows = Vec::new();
            let mut first_cold_bytes = None;
            let mut retained: Option<(DecodedChunk, ReadBytes)> = None;
            let mut hot_rows = 0;
            let range = SelectionVector::Range { start: 0, len: 1 };
            let mut first_selection = None;
            source.for_each_morsel(&cancel, |morsel| {
                if let Some((chunk, bytes)) = &retained {
                    assert_eq!(chunk.read_bytes(), *bytes);
                }
                if morsel.is_hot() {
                    hot_rows += morsel.physical_len();
                } else {
                    cold_windows.push(morsel.physical_len());
                }
                if let Some(first) = first_selection {
                    assert!(
                        source
                            .decode(morsel, &pred_mask, Some(first), &cancel)
                            .is_err()
                    );
                } else {
                    first_selection = Some(morsel.bind_selection(&range));
                }
                let empty = SelectionVector::Range { start: morsel.physical_len(), len: 0 };
                let preread = source.metrics();
                let empty_chunk = source.decode(
                    morsel,
                    &proj_mask,
                    Some(morsel.bind_selection(&empty)),
                    &cancel,
                )?;
                assert_eq!(empty_chunk.chunk().selected().len(), 0);
                assert_eq!(empty_chunk.chunk().physical_len(), morsel.physical_len());
                assert_eq!(empty_chunk.morsel_id(), morsel.id());
                assert_eq!(empty_chunk.is_hot(), morsel.is_hot());
                assert!(matches!(empty_chunk.chunk().selected(), SelectionVector::Range { start, len: 0 } if *start == morsel.physical_len()));
                assert_eq!(source.metrics(), preread);
                let empty_bytes = empty_chunk.read_bytes();
                let empty_indices = SelectionVector::from_indices(&budget, &[])?;
                let second_empty = source.decode(morsel, &proj_mask, Some(morsel.bind_selection(&empty_indices)), &cancel)?;
                assert!(matches!(second_empty.chunk().selected(), SelectionVector::Indices(_)));
                assert_eq!(second_empty.chunk().physical_len(), morsel.physical_len());
                assert_eq!(second_empty.read_bytes(), ReadBytes::default());
                assert_eq!(source.metrics(), preread);
                assert!(morsel.physical_len() as usize <= spec.batch_rows);
                let mut pred = source.decode(morsel, &pred_mask, None, &cancel)?;
                assert_eq!(pred.morsel_id(), morsel.id());
                assert_eq!(
                    pred.chunk().selected().len(),
                    morsel.physical_len() as usize
                );
                let mut matched = Vec::new();
                for logical in 0..pred.chunk().selected().len() {
                    if pred.chunk().value(SlotId(1), logical)?.into_cell() == Cell::Int(2) {
                        matched.push(logical as u32);
                    }
                }
                let sel = SelectionVector::from_indices(&budget, &matched)?;
                pred.chunk_mut().select(sel)?;
                let proj =
                    source.decode(morsel, &proj_mask, Some(pred.morsel_selection()), &cancel)?;
                if !morsel.is_hot()
                    && pred.chunk().selected().len() != 0
                    && source.diagnostic_metrics().is_some()
                {
                    let before = source.metrics().compressed_bytes;
                    let cache_before = source.diagnostic_metrics().unwrap().decoded_cache_requests;
                    let _overlap = source.decode(morsel, &pred_mask, Some(pred.morsel_selection()), &cancel)?;
                    assert_eq!(source.metrics().compressed_bytes, before);
                    assert!(source.diagnostic_metrics().unwrap().decoded_cache_requests > cache_before);
                }
                assert_eq!(proj.is_hot(), morsel.is_hot());
                assert_eq!(empty_chunk.read_bytes(), empty_bytes);
                if !morsel.is_hot() {
                    let bytes = source.metrics().compressed_bytes;
                    if let Some(first) = first_cold_bytes {
                        assert_eq!(bytes, first, "cold windows must reuse each column read");
                        assert_eq!(pred.read_bytes(), ReadBytes::default());
                        assert_eq!(proj.read_bytes(), ReadBytes::default());
                    } else {
                        assert!(empty_bytes.compressed > 0 && empty_bytes.decoded > 0);
                        assert!(pred.read_bytes().compressed > 0 && pred.read_bytes().decoded > 0);
                        assert!(proj.read_bytes().compressed > 0 && proj.read_bytes().decoded > 0);
                        first_cold_bytes = Some(bytes);
                    }
                } else {
                    assert!(empty_bytes.compressed > 0 && empty_bytes.decoded > 0);
                    assert_eq!(pred.read_bytes(), ReadBytes::default());
                    assert_eq!(proj.read_bytes(), ReadBytes::default());
                }
                for logical in 0..proj.chunk().selected().len() {
                    actual.push(vec![
                        proj.chunk().value(SlotId(0), logical)?.into_cell(),
                        proj.chunk().value(SlotId(2), logical)?.into_cell(),
                        proj.chunk().value(SlotId(3), logical)?.into_cell(),
                    ]);
                }
                if !morsel.is_hot() && retained.is_none() {
                    let bytes = pred.read_bytes();
                    retained = Some((pred, bytes));
                }
                Ok(true)
            })?;
            assert_eq!(cold_windows, [5, 5, 4]);
            assert_eq!(hot_rows, 3);
            final_metrics = source.metrics();
            source.for_each_morsel(&cancel, |_| Ok(false))?;
            let retried = source.metrics();
            assert_eq!(
                retried.repeated_column_reads - final_metrics.repeated_column_reads,
                2
            );
            assert!(retried.compressed_bytes > final_metrics.compressed_bytes);
            if let Some(diagnostic) = source.diagnostic_metrics() {
                assert_eq!(
                    diagnostic.repeated_payload_bytes,
                    retried.compressed_bytes - final_metrics.compressed_bytes
                );
                assert!(diagnostic.decoded_cache_requests > 0);
                assert!(diagnostic.decoded_cache_value_bytes > 0);
                println!(
                    "scan_window_metrics initial_encoded_bytes={} revisited_encoded_bytes={} repeated_payload_bytes={} decoded_cache_requests={} decoded_cache_value_bytes={}",
                    final_metrics.compressed_bytes,
                    retried.compressed_bytes,
                    diagnostic.repeated_payload_bytes,
                    diagnostic.decoded_cache_requests,
                    diagnostic.decoded_cache_value_bytes
                );
            }
            Ok(())
        })
        .unwrap();
        assert_eq!(budget.used(), 0);
        assert!(final_metrics.compressed_bytes > 0);
        assert!(final_metrics.decoded_bytes > 0);
        assert!(final_metrics.cold_rows > 0);
        assert!(final_metrics.hot_rows > 0);
        assert_eq!(final_metrics.repeated_column_reads, 0);
        assert_eq!(final_metrics.cold_rows, 14);
        assert_eq!(final_metrics.hot_rows, 3);
        assert_eq!(
            actual.iter().map(|row| row[0].clone()).collect::<Vec<_>>(),
            vec![
                Cell::Int(6),
                Cell::Int(10),
                Cell::Int(14),
                Cell::Int(4),
                Cell::Int(17)
            ]
        );
        actual.sort_by_key(|row| match &row[0] {
            Cell::Int(v) => *v,
            other => panic!("unexpected id {other:?}"),
        });
        assert_eq!(actual, sql_expected);
        drop(snapshot);
        if std::env::var_os("MORS_SCAN_DIAGNOSTIC").as_deref() == Some(std::ffi::OsStr::new("1")) {
            let mut session = engine.session();
            session.execute("DELETE FROM items", &[], false).unwrap();
            let snapshot = db.begin_read().unwrap();
            let view = View::Read(&snapshot, 0, None);
            view.with_scan("default.items", &spec, &budget, &cancel, |source| {
                source.for_each_morsel(&cancel, |_| panic!("deleted block delivered a morsel"))?;
                let diagnostic = source.diagnostic_metrics().unwrap();
                assert_eq!(diagnostic.cold_blocks, 1);
                assert_eq!(diagnostic.invisible_blocks, 1);
                assert!(diagnostic.visibility_bytes > 0);
                println!(
                    "scan_invisible_block blocks={} invisible_blocks={} visibility_bytes={}",
                    diagnostic.cold_blocks,
                    diagnostic.invisible_blocks,
                    diagnostic.visibility_bytes
                );
                Ok(())
            })
            .unwrap();
        }
        drop(engine);
        let _ = std::fs::remove_dir_all(&path);
    }

    #[test]
    fn w4_p1b1_hot_stream_early_stop_cancel_and_budget_refund() {
        use crate::batch::lease::Budget;
        use crate::engine::Engine;
        use crate::storage::View;
        use std::sync::atomic::Ordering;

        let path =
            std::env::temp_dir().join(format!("mors-w4-p1b1-hot-stream-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&path);
        let engine = Engine::open_column_candidate(&path).unwrap();
        let mut session = engine.session();
        session
            .execute(
                "CREATE TABLE stream(id INT PRIMARY KEY, v VARCHAR(64))",
                &[],
                false,
            )
            .unwrap();
        session
            .execute(
                "INSERT INTO stream VALUES (1, 'a'), (2, 'b'), (3, 'c')",
                &[],
                false,
            )
            .unwrap();
        let snapshot = engine.test_db().begin_read().unwrap();
        let view = View::Read(&snapshot, 0, None);
        let budget = Budget::new(2 * 1024 * 1024);
        let cancel = AtomicBool::new(false);
        let mask = ColumnMask::new(vec![true, true]).unwrap();
        view.with_scan(
            "default.stream",
            &ScanSpec::default(),
            &budget,
            &cancel,
            |source| {
                let mut visits = 0;
                source.for_each_morsel(&cancel, |morsel| {
                    visits += 1;
                    assert!(morsel.is_hot());
                    assert_eq!(morsel.physical_len(), 1);
                    let _chunk = source.decode(morsel, &mask, None, &cancel)?;
                    let before = budget.used();
                    std::thread::scope(|scope| {
                        let (ready_tx, ready_rx) = std::sync::mpsc::channel();
                        let (release_tx, release_rx) = std::sync::mpsc::channel();
                        let competing_budget = budget.clone();
                        scope.spawn(move || {
                            let _ticket = competing_budget
                                .reserve(competing_budget.remaining() - 128)
                                .unwrap();
                            ready_tx.send(()).unwrap();
                            let _ = release_rx.recv();
                        });
                        ready_rx.recv().unwrap();
                        let peak = budget.used();
                        let error = source.decode(morsel, &mask, None, &cancel).err().unwrap();
                        assert_eq!(error.code, 1037);
                        assert_eq!(budget.used(), peak);
                        release_tx.send(()).unwrap();
                    });
                    assert_eq!(budget.used(), before);
                    Ok(false)
                })?;
                assert_eq!(visits, 1);
                let metrics = source.metrics();
                assert_eq!(metrics.hot_rows, 1);
                assert!(metrics.compressed_bytes > 0);
                assert_eq!(metrics.decoded_bytes, 9);
                Ok(())
            },
        )
        .unwrap();
        assert_eq!(budget.used(), 0);
        view.with_scan(
            "default.stream",
            &ScanSpec::default(),
            &budget,
            &cancel,
            |source| {
                let mut previous = None;
                let mut visits = 0;
                source.for_each_morsel(&cancel, |morsel| {
                    visits += 1;
                    let before = budget.used();
                    let current = source.decode(morsel, &mask, None, &cancel)?;
                    assert!(budget.used() > before);
                    if visits == 1 {
                        previous = Some(current);
                        Ok(true)
                    } else {
                        assert!(previous.is_some());
                        drop(current);
                        assert_eq!(budget.used(), before);
                        Ok(false)
                    }
                })?;
                assert_eq!(visits, 2);
                drop(previous);
                Ok(())
            },
        )
        .unwrap();
        assert_eq!(budget.used(), 0);
        let result = view.with_scan(
            "default.stream",
            &ScanSpec::default(),
            &budget,
            &cancel,
            |source| {
                source.for_each_morsel(&cancel, |morsel| {
                    let _chunk = source.decode(morsel, &mask, None, &cancel)?;
                    cancel.store(true, Ordering::Release);
                    Ok(true)
                })
            },
        );
        assert!(result.is_err());
        assert_eq!(budget.used(), 0);
        cancel.store(false, Ordering::Release);
        let tight = Budget::new(32);
        let error = view
            .with_scan(
                "default.stream",
                &ScanSpec::default(),
                &tight,
                &cancel,
                |source| source.for_each_morsel(&cancel, |_| Ok(true)),
            )
            .unwrap_err();
        assert_eq!(error.code, 1037);
        assert_eq!(tight.used(), 0);
        drop((snapshot, session, engine));
        let _ = std::fs::remove_dir_all(&path);
    }

    #[test]
    fn w4_p1b1_corrupt_crc_rejected() {
        use crate::batch::lease::Budget;
        use crate::engine::Engine;
        use crate::storage::{
            View,
            column_layout::{SealBudget, try_auto_seal_table},
            column_mvcc,
        };

        let path = std::env::temp_dir().join(format!("mors-w4-p1b1-crc-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&path);
        let engine = Engine::open_column_candidate(&path).unwrap();
        let mut session = engine.session();
        session
            .execute("CREATE TABLE c(id INT PRIMARY KEY, v INT)", &[], false)
            .unwrap();
        for id in 1..=8 {
            session
                .execute(
                    &format!("INSERT INTO c VALUES ({id}, {})", id * 3),
                    &[],
                    false,
                )
                .unwrap();
        }
        drop(session);
        let db = engine.test_db();
        let snapshot = db.begin_read().unwrap();
        let view = View::Read(&snapshot, 0, None);
        let access = view.column_access();
        let schema = view.schema("default.c").unwrap();
        drop(access);
        drop(snapshot);
        assert!(matches!(
            try_auto_seal_table(
                db,
                0,
                schema.id.unwrap(),
                &schema.primary,
                8,
                8 * 1024 * 1024,
                SealBudget {
                    max_rows: 8,
                    max_bytes: 8 * 1024 * 1024,
                    max_blocks: 1,
                },
            )
            .unwrap(),
            Some(column_mvcc::CommitOutcome::Committed(_))
        ));
        let snapshot = db.begin_read().unwrap();
        let view = View::Read(&snapshot, 0, None);
        let budget = Budget::new(4 * 1024 * 1024);
        let cancel = AtomicBool::new(false);
        let mask = ColumnMask::new(vec![true, true]).unwrap();
        let mut checked_empty = false;
        let outcome = view.with_scan(
            "default.c",
            &ScanSpec::default(),
            &budget,
            &cancel,
            |source| {
                source.for_each_morsel(&cancel, |morsel| {
                    // Internal visibility columns have already been read. Damage the
                    // object before projection to exercise the empty-selection path.
                    let mut flipped = false;
                    let mut stack = vec![path.clone()];
                    while let Some(dir) = stack.pop() {
                        for entry in std::fs::read_dir(&dir).unwrap() {
                            let p = entry.unwrap().path();
                            if p.is_dir() {
                                stack.push(p);
                            } else if p.extension().is_some_and(|e| e == "mobj") {
                                let mut data = std::fs::read(&p).unwrap();
                                if let Some(last) = data.last_mut() {
                                    *last ^= 0xff;
                                    std::fs::write(&p, &data).unwrap();
                                    flipped = true;
                                    break;
                                }
                            }
                        }
                        if flipped {
                            break;
                        }
                    }
                    assert!(flipped, "expected persisted .mobj file");
                    let empty = crate::batch::SelectionVector::Range { start: 0, len: 0 };
                    let before = source.metrics();
                    let chunk = source.decode(
                        morsel,
                        &mask,
                        Some(morsel.bind_selection(&empty)),
                        &cancel,
                    )?;
                    assert_eq!(chunk.chunk().selected().len(), 0);
                    assert_eq!(source.metrics(), before);
                    checked_empty = true;
                    let result = source.decode(morsel, &mask, None, &cancel);
                    assert!(result.is_err());
                    assert_eq!(source.metrics(), before);
                    let cooperative =
                        source.decode_with_io(morsel, &mask, None, &cancel, Some(&|read| read()));
                    let error = result.as_ref().err().unwrap();
                    let other = cooperative.as_ref().err().unwrap();
                    assert_eq!(
                        (error.code, error.state, &error.message),
                        (other.code, other.state, &other.message)
                    );
                    let _ = result?;
                    Ok(true)
                })
            },
        );
        assert!(checked_empty);
        assert!(outcome.is_err());
        assert_eq!(budget.used(), 0);
        drop(snapshot);
        drop(engine);
        let _ = std::fs::remove_dir_all(&path);
    }

    #[test]
    fn w4_p1b1_snapshot_isolation_and_unsupported_views() {
        use crate::batch::{SlotId, lease::Budget};
        use crate::engine::Engine;
        use crate::storage::View;
        use crate::types::Cell;

        let path = std::env::temp_dir().join(format!("mors-w4-p1b1-snap-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&path);
        let engine = Engine::open_column_candidate(&path).unwrap();
        let mut session = engine.session();
        session
            .execute("CREATE TABLE s(id INT PRIMARY KEY, v INT)", &[], false)
            .unwrap();
        session
            .execute("INSERT INTO s VALUES (1, 10)", &[], false)
            .unwrap();
        let db = engine.test_db();
        let old_snap = db.begin_read().unwrap();
        session
            .execute("INSERT INTO s VALUES (2, 20)", &[], false)
            .unwrap();
        let new_snap = db.begin_read().unwrap();

        let budget = Budget::new(4 * 1024 * 1024);
        let cancel = AtomicBool::new(false);
        let mask = ColumnMask::new(vec![true, true]).unwrap();
        let count_rows = |snap: &crate::rocks::ReadTransaction| -> Vec<Cell> {
            let view = View::Read(snap, 0, None);
            let mut ids = Vec::new();
            view.with_scan(
                "default.s",
                &ScanSpec::default(),
                &budget,
                &cancel,
                |source| {
                    source.for_each_morsel(&cancel, |morsel| {
                        let chunk = source.decode(morsel, &mask, None, &cancel)?;
                        for i in 0..chunk.chunk().selected().len() {
                            ids.push(chunk.chunk().value(SlotId(0), i)?.into_cell());
                        }
                        Ok(true)
                    })
                },
            )
            .unwrap();
            ids
        };
        assert_eq!(count_rows(&old_snap), vec![Cell::Int(1)]);
        assert_eq!(count_rows(&new_snap), vec![Cell::Int(1), Cell::Int(2)]);
        assert_eq!(budget.used(), 0);

        // A temporary relation shadows the same qualified persistent name.
        let temporary_path = path.with_extension("temporary");
        let _ = std::fs::remove_dir_all(&temporary_path);
        let temporary_engine = Engine::open_column_candidate(&temporary_path).unwrap();
        let mut temporary_session = temporary_engine.session();
        temporary_session
            .execute("CREATE TABLE s(id INT PRIMARY KEY)", &[], false)
            .unwrap();
        let temporary_snapshot = temporary_engine.test_db().begin_read().unwrap();
        let temporary_view = View::Read(
            &new_snap,
            0,
            crate::storage::ViewLayers::temporary(Some(&temporary_snapshot)),
        );
        assert!(
            temporary_view
                .with_scan("default.s", &ScanSpec::default(), &budget, &cancel, |_| Ok(
                    ()
                ))
                .unwrap_err()
                .message
                .contains("temporary")
        );
        assert_eq!(budget.used(), 0);
        drop((temporary_snapshot, temporary_session, temporary_engine));
        let _ = std::fs::remove_dir_all(temporary_path);

        // Explicit write transaction view must be rejected as unsupported.
        let write_tx = db.begin_write().unwrap();
        let write_view = View::Write(&write_tx, 0, None);
        assert!(
            write_view
                .with_scan("default.s", &ScanSpec::default(), &budget, &cancel, |_| Ok(
                    ()
                ))
                .is_err()
        );
        write_tx.abort().unwrap();

        // Staged uncommitted read view must be rejected as unsupported.
        let staged = db
            .begin_read()
            .unwrap()
            .with_sql_writes(std::sync::Arc::new(
                crate::rocks::sql_writes::SqlWrites::default(),
            ));
        let staged_view = View::Read(&staged, 0, None);
        assert!(
            staged_view
                .with_scan("default.s", &ScanSpec::default(), &budget, &cancel, |_| Ok(
                    ()
                ))
                .is_err()
        );
        assert_eq!(budget.used(), 0);

        drop((staged, old_snap, new_snap, session, engine));
        let _ = std::fs::remove_dir_all(&path);
    }

    #[test]
    fn w4_p1b1_cancel_and_tight_budget_refund() {
        use crate::batch::lease::Budget;
        use crate::engine::Engine;
        use crate::storage::View;

        let path = std::env::temp_dir().join(format!("mors-w4-p1b1-cancel-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&path);
        let engine = Engine::open_column_candidate(&path).unwrap();
        let mut session = engine.session();
        session
            .execute(
                "CREATE TABLE b(id INT PRIMARY KEY, v VARCHAR(64))",
                &[],
                false,
            )
            .unwrap();
        session
            .execute(
                "INSERT INTO b VALUES (1, 'payload-one'), (2, 'payload-two')",
                &[],
                false,
            )
            .unwrap();
        drop(session);

        let db = engine.test_db();
        let snapshot = db.begin_read().unwrap();
        let view = View::Read(&snapshot, 0, None);
        let tiny = Budget::new(1);
        let cancel = AtomicBool::new(false);
        assert!(
            view.with_scan(
                "default.b",
                &ScanSpec::default(),
                &tiny,
                &cancel,
                |source| source.for_each_morsel(&cancel, |_| Ok(true))
            )
            .is_err()
        );
        assert_eq!(tiny.used(), 0);

        let ample = Budget::new(4 * 1024 * 1024);
        cancel.store(true, std::sync::atomic::Ordering::Release);
        let err = view
            .with_scan("default.b", &ScanSpec::default(), &ample, &cancel, |_| {
                Ok(())
            })
            .unwrap_err();
        assert_eq!(err.code, 1317);
        assert_eq!(ample.used(), 0);
        drop((snapshot, engine));
        let _ = std::fs::remove_dir_all(&path);
    }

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
mod rocks_scan_tests {
    #[test]
    fn historical_delta_reserves_vec_growth_before_allocating() {
        use super::{DeltaRow, reserve_historical_delta};
        let mut rows = Vec::new();
        let mut used = 0;
        let slot = std::mem::size_of::<DeltaRow>();
        let error = reserve_historical_delta(&mut rows, &mut used, 4 * slot - 1).unwrap_err();
        assert!(
            error
                .get_ref()
                .unwrap()
                .is::<crate::types::GenerationBudgetExceeded>()
        );
        assert_eq!(rows.capacity(), 0);
        assert_eq!(used, 0);
        reserve_historical_delta(&mut rows, &mut used, 4 * slot).unwrap();
        assert_eq!(used, rows.capacity() * slot);
        for row_id in 1..=4 {
            rows.push(DeltaRow {
                row_id,
                begin_seq: 1,
                row: None,
            });
        }
        let old_capacity = rows.capacity();
        let old_used = used;
        let growth_peak = used + old_capacity * 2 * slot;
        let error = reserve_historical_delta(&mut rows, &mut used, growth_peak - 1).unwrap_err();
        assert!(
            error
                .get_ref()
                .unwrap()
                .is::<crate::types::GenerationBudgetExceeded>()
        );
        assert_eq!(rows.capacity(), old_capacity);
        assert_eq!(used, old_used);
        reserve_historical_delta(&mut rows, &mut used, growth_peak).unwrap();
        assert_eq!(used, rows.capacity() * slot);
    }

    // A minimal reducer exercises storage failure and cancellation independently
    // of SQL aggregate types.
    pub(super) struct TestReducer;
    impl super::super::ParallelBlockReducer for TestReducer {
        type State = (usize, usize);
        fn new_state(&self, budget: usize) -> Self::State {
            (0, budget)
        }
        fn add_row(
            &self,
            state: &mut Self::State,
            _: crate::batch::RowRef<'_>,
        ) -> crate::types::Result<()> {
            if state.1 < 1024 {
                return Err(crate::types::Error::resource("test group budget exceeded"));
            }
            state.0 += 1;
            Ok(())
        }
        fn validate(
            &self,
            _: &Self::State,
            _: &mut dyn FnMut() -> crate::types::Result<()>,
        ) -> crate::types::Result<()> {
            Ok(())
        }
        fn merge(&self, state: &mut Self::State, partial: Self::State) -> crate::types::Result<()> {
            state.0 += partial.0;
            Ok(())
        }
    }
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
    fn historical_sql_count_many_hot_rows_after_drop() {
        use crate::engine::Engine;
        use crate::storage::{View, column_catalog};
        use crate::types::Cell;

        let path = std::env::temp_dir().join(format!(
            "mors-historical-hot-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let engine = Engine::open_column_candidate(&path).unwrap();
        engine.stop_column_maintenance_for_test();
        let mut session = engine.session();
        session.execute("CREATE TABLE sample(id INT PRIMARY KEY, a INT, b INT, c INT, d INT, e INT, f INT, g INT, h INT, i INT, j INT, k INT, flag VARCHAR(4), status VARCHAR(4), ship VARCHAR(16), note VARCHAR(64))", &[], false).unwrap();
        for start in (0..6005).step_by(100) {
            let values = (start..(start + 100).min(6005))
                .map(|i| format!("({i},1,2,3,4,5,6,7,8,9,10,11,'N','O','1996-01-02','synthetic lineitem comment')"))
                .collect::<Vec<_>>()
                .join(",");
            session
                .execute(&format!("INSERT INTO sample VALUES {values}"), &[], false)
                .unwrap();
        }
        let snapshot = engine.test_db().begin_read().unwrap();
        let view = View::Read(&snapshot, 0, None);
        let access = view.column_access();
        let schema = view.schema("default.sample").unwrap();
        assert_eq!(
            column_catalog::catalog_snapshot(&snapshot, 0, schema.id.unwrap())
                .unwrap()
                .block_count,
            0
        );
        drop(access);
        drop(snapshot);
        session
            .execute("CREATE SNAPSHOT kept FOR TABLE default sample", &[], false)
            .unwrap();
        session.execute("DROP TABLE sample", &[], false).unwrap();
        assert_eq!(
            session
                .execute("SELECT COUNT(*) FROM sample {snapshot='kept'}", &[], false)
                .unwrap()
                .rows,
            vec![vec![Cell::Int(6005)]]
        );
        drop(session);
        drop(engine);
        std::fs::remove_dir_all(path).unwrap();
    }

    #[test]
    fn prefix_late_projection_preserves_visible_batch_boundary() {
        use crate::engine::Engine;
        use crate::storage::column_layout::{SealBudget, try_auto_seal_table};
        use crate::storage::{View, column_catalog, column_mvcc};
        use crate::types::Cell;
        use std::sync::atomic::AtomicBool;

        let path = std::env::temp_dir().join(format!(
            "mors-prefix-boundary-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let engine = Engine::open_column_candidate(&path).unwrap();
        engine.stop_column_maintenance_for_test();
        let mut session = engine.session();
        session
            .execute(
                "CREATE TABLE sample(a INT, b INT, payload TEXT, PRIMARY KEY(a,b))",
                &[],
                false,
            )
            .unwrap();
        for start in (0..1023).step_by(128) {
            let values = (start..(start + 128).min(1023))
                .map(|i| format!("(1,{i},'x')"))
                .collect::<Vec<_>>()
                .join(",");
            session
                .execute(&format!("INSERT INTO sample VALUES {values}"), &[], false)
                .unwrap();
        }
        let wide = "x".repeat(2 * 1024 * 1024);
        for i in 1023..1025 {
            session
                .execute(
                    &format!("INSERT INTO sample VALUES (2,{i},'{wide}')"),
                    &[],
                    false,
                )
                .unwrap();
        }
        drop(session);
        let db = engine.test_db();
        let snapshot = db.begin_read().unwrap();
        let view = View::Read(&snapshot, 0, None);
        let access = view.column_access();
        let schema = view.schema("default.sample").unwrap();
        drop(access);
        drop(snapshot);
        assert!(matches!(
            try_auto_seal_table(
                db,
                0,
                schema.id.unwrap(),
                &schema.primary,
                1025,
                16 * 1024 * 1024,
                SealBudget {
                    max_rows: 1025,
                    max_bytes: 16 * 1024 * 1024,
                    max_blocks: 1
                }
            )
            .unwrap(),
            Some(column_mvcc::CommitOutcome::Committed(_))
        ));
        let snapshot = db.begin_read().unwrap();
        let catalog = column_catalog::catalog_snapshot(&snapshot, 0, schema.id.unwrap()).unwrap();
        let blocks = catalog.block_pages().next_page(2).unwrap();
        assert_eq!(blocks.len(), 1);
        assert_eq!(blocks[0].rows, 1025);
        let view = View::Read(&snapshot, 0, None);
        let access = view.column_access();
        let cancel = AtomicBool::new(false);
        let projection = [false, false, true];
        let mut keyed = Vec::new();
        view.for_each_primary_prefix(
            "default.sample",
            &schema,
            &[Cell::Int(2)],
            &cancel,
            Some(&projection),
            &mut |(_, row)| {
                keyed.push(row);
                Ok(true)
            },
        )
        .unwrap();
        let mut values = Vec::new();
        view.for_each_primary_prefix_values(
            "default.sample",
            &schema,
            &[Cell::Int(2)],
            &cancel,
            Some(&projection),
            &mut |row| {
                values.push(row);
                Ok(true)
            },
        )
        .unwrap();
        assert_eq!(values, keyed);
        assert_eq!(values.len(), 2);
        assert!(values.iter().all(|row| row[2] == Cell::Text(wide.clone())));
        drop(access);
        drop(snapshot);
        drop(engine);
        std::fs::remove_dir_all(path).unwrap();
    }

    #[test]
    fn readonly_values_and_prefix_match_keyed_scan_without_output_keys() {
        use crate::engine::Engine;
        use crate::kv::{Database, ReadableDatabase};
        use crate::storage::column_layout::{SealBudget, try_auto_seal_table};
        use crate::storage::{
            COLUMN_BATCH_TRACE, COLUMN_OUTPUT_KEY_TRACE, DATABASE_FILE, RowScan, View,
            column_catalog, column_mvcc,
        };
        use crate::types::Cell;
        use std::sync::atomic::AtomicBool;

        let path = std::env::temp_dir().join(format!(
            "mors-values-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let engine = Engine::open_column_candidate(&path).unwrap();
        engine.stop_column_maintenance_for_test();
        let mut session = engine.session();
        session
            .execute(
                "CREATE TABLE sample(a INT, b INT, payload VARCHAR(100), PRIMARY KEY(a,b))",
                &[],
                false,
            )
            .unwrap();
        session
            .execute(
                "CREATE TABLE no_pk(a INT, b INT, payload VARCHAR(100))",
                &[],
                false,
            )
            .unwrap();
        let values = (0..256)
            .map(|i| format!("({},{i},'payload-{i}')", if i < 128 { 1 } else { 3 }))
            .collect::<Vec<_>>()
            .join(",");
        session
            .execute(&format!("INSERT INTO sample VALUES {values}"), &[], false)
            .unwrap();
        session
            .execute(&format!("INSERT INTO no_pk VALUES {values}"), &[], false)
            .unwrap();
        drop(session);
        drop(engine);
        let db = Database::builder().open(path.join(DATABASE_FILE)).unwrap();
        db.enable_column_candidate();
        let snapshot = db.begin_read().unwrap();
        let view = View::Read(&snapshot, 0, None);
        let access = view.column_access();
        let schema = view.schema("default.sample").unwrap();
        let no_pk_schema = view.schema("default.no_pk").unwrap();
        drop(access);
        drop(snapshot);
        assert!(matches!(
            try_auto_seal_table(
                &db,
                0,
                schema.id.unwrap(),
                &schema.primary,
                256,
                1,
                SealBudget {
                    max_rows: 256,
                    max_bytes: 1024 * 1024,
                    max_blocks: 8
                }
            )
            .unwrap(),
            Some(column_mvcc::CommitOutcome::Committed(_))
        ));
        assert!(matches!(
            try_auto_seal_table(
                &db,
                0,
                no_pk_schema.id.unwrap(),
                &no_pk_schema.primary,
                256,
                1,
                SealBudget {
                    max_rows: 256,
                    max_bytes: 1024 * 1024,
                    max_blocks: 8
                }
            )
            .unwrap(),
            Some(column_mvcc::CommitOutcome::Committed(_))
        ));
        let snapshot = db.begin_read().unwrap();
        let view = View::Read(&snapshot, 0, None);
        let _access = view.column_access();
        let cancel = AtomicBool::new(false);
        let projection = [false, false, true];
        let mut no_pk_baseline = Vec::new();
        view.scan_rows(
            "default.no_pk",
            &cancel,
            RowScan {
                projection: Some(&projection),
                ..Default::default()
            },
            None,
            &mut |(_, row)| {
                no_pk_baseline.push(row);
                Ok(true)
            },
        )
        .unwrap();
        COLUMN_OUTPUT_KEY_TRACE.with(|c| c.set(0));
        let mut no_pk_values = Vec::new();
        view.scan_rows_values(
            "default.no_pk",
            &cancel,
            RowScan {
                projection: Some(&projection),
                ..Default::default()
            },
            None,
            &mut |row| {
                no_pk_values.push(row);
                Ok(true)
            },
        )
        .unwrap();
        assert_eq!(no_pk_values, no_pk_baseline);
        assert_eq!(no_pk_values.len(), 256);
        assert_eq!(COLUMN_OUTPUT_KEY_TRACE.with(|c| c.get()), 0);
        let mut baseline = Vec::new();
        view.scan_rows(
            "default.sample",
            &cancel,
            RowScan {
                projection: Some(&projection),
                ..Default::default()
            },
            None,
            &mut |(_, row)| {
                baseline.push(row);
                Ok(true)
            },
        )
        .unwrap();
        assert_eq!(baseline.len(), 256);
        COLUMN_OUTPUT_KEY_TRACE.with(|c| c.set(0));
        let mut actual = Vec::new();
        view.scan_rows_values(
            "default.sample",
            &cancel,
            RowScan {
                projection: Some(&projection),
                ..Default::default()
            },
            None,
            &mut |row| {
                actual.push(row);
                Ok(true)
            },
        )
        .unwrap();
        assert_eq!(actual, baseline);
        assert_eq!(COLUMN_OUTPUT_KEY_TRACE.with(|c| c.get()), 0);
        for key in [1, 2, 3] {
            let mut keyed = Vec::new();
            view.for_each_primary_prefix(
                "default.sample",
                &schema,
                &[Cell::Int(key)],
                &cancel,
                Some(&projection),
                &mut |(_, row)| {
                    keyed.push(row);
                    Ok(true)
                },
            )
            .unwrap();
            COLUMN_OUTPUT_KEY_TRACE.with(|c| c.set(0));
            let mut values = Vec::new();
            view.for_each_primary_prefix_values(
                "default.sample",
                &schema,
                &[Cell::Int(key)],
                &cancel,
                Some(&projection),
                &mut |row| {
                    values.push(row);
                    Ok(true)
                },
            )
            .unwrap();
            assert_eq!(values, keyed);
            assert_eq!(COLUMN_OUTPUT_KEY_TRACE.with(|c| c.get()), 0);
            if key == 2 {
                let catalog =
                    column_catalog::catalog_snapshot(&snapshot, 0, schema.id.unwrap()).unwrap();
                let payload_id = catalog.schema.columns[2].id;
                COLUMN_BATCH_TRACE.with(|trace| {
                    let trace = trace.borrow();
                    let trace = trace.as_ref().unwrap();
                    assert!(!trace.blocks.is_empty());
                    assert!(trace.columns.iter().all(|(_, id)| *id != payload_id));
                });
            }
        }
        let mut point = Vec::new();
        view.for_each_primary_prefix_values(
            "default.sample",
            &schema,
            &[Cell::Int(1), Cell::Int(5)],
            &cancel,
            Some(&projection),
            &mut |row| {
                point.push(row);
                Ok(true)
            },
        )
        .unwrap();
        assert_eq!(
            point,
            vec![vec![Cell::Null, Cell::Null, Cell::Text("payload-5".into())]]
        );
        drop(_access);
        drop(snapshot);
        drop(db);

        let engine = Engine::open_column_candidate(&path).unwrap();
        engine.stop_column_maintenance_for_test();
        // Exercise the SQL consumer, not just the values-only storage API.
        // Compare the read-only SELECT with the keyed scan over the same data.
        let snapshot = engine.test_db().begin_read().unwrap();
        let view = View::Read(&snapshot, 0, None);
        let access = view.column_access();
        let mut baseline = Vec::new();
        view.scan_rows(
            "default.sample",
            &cancel,
            RowScan::default(),
            None,
            &mut |(_, row)| {
                baseline.push(vec![row[1].clone(), row[2].clone()]);
                Ok(true)
            },
        )
        .unwrap();
        drop(access);
        drop(snapshot);
        let mut session = engine.session();
        COLUMN_OUTPUT_KEY_TRACE.with(|c| c.set(0));
        let rows = session
            .execute("SELECT b, payload FROM sample", &[], false)
            .unwrap()
            .rows;
        assert_eq!(rows, baseline);
        assert_eq!(COLUMN_OUTPUT_KEY_TRACE.with(|c| c.get()), 0);
        let _guard = crate::exec_guard::with_knobs(crate::exec_guard::ExecutionKnobs {
            disable_batch_aggregate: true,
            ..Default::default()
        });
        COLUMN_OUTPUT_KEY_TRACE.with(|c| c.set(0));
        assert_eq!(
            session
                .execute("SELECT SUM(b) FROM sample", &[], false)
                .unwrap()
                .rows,
            vec![vec![Cell::Int((0..256).sum())]]
        );
        assert_eq!(COLUMN_OUTPUT_KEY_TRACE.with(|c| c.get()), 0);
        drop(_guard);
        let old = engine.test_db().begin_read().unwrap();
        for sql in [
            "UPDATE sample SET a=2, payload='updated' WHERE a=1 AND b=5",
            "DELETE FROM sample WHERE a=1 AND b=6",
            "INSERT INTO sample VALUES (2,1000,'inserted')",
        ] {
            session.execute(sql, &[], false).unwrap();
        }
        let new = engine.test_db().begin_read().unwrap();
        for (snapshot, expected) in [(&old, 0), (&new, 2)] {
            let view = View::Read(snapshot, 0, None);
            let _access = view.column_access();
            let mut keyed = Vec::new();
            view.for_each_primary_prefix(
                "default.sample",
                &schema,
                &[Cell::Int(2)],
                &cancel,
                Some(&projection),
                &mut |(_, row)| {
                    keyed.push(row);
                    Ok(true)
                },
            )
            .unwrap();
            COLUMN_OUTPUT_KEY_TRACE.with(|c| c.set(0));
            let mut values = Vec::new();
            view.for_each_primary_prefix_values(
                "default.sample",
                &schema,
                &[Cell::Int(2)],
                &cancel,
                Some(&projection),
                &mut |row| {
                    values.push(row);
                    Ok(true)
                },
            )
            .unwrap();
            assert_eq!(values, keyed);
            assert_eq!(values.len(), expected);
            assert_eq!(COLUMN_OUTPUT_KEY_TRACE.with(|c| c.get()), 0);
        }
        drop(new);
        drop(old);
        session.execute("BEGIN", &[], false).unwrap();
        session
            .execute("INSERT INTO sample VALUES (2,1001,'private')", &[], false)
            .unwrap();
        session.execute("SAVEPOINT s", &[], false).unwrap();
        session
            .execute(
                "UPDATE sample SET payload='private-update' WHERE a=1 AND b=7",
                &[],
                false,
            )
            .unwrap();
        session
            .execute("DELETE FROM sample WHERE a=1 AND b=8", &[], false)
            .unwrap();
        let check_write = |session: &crate::engine::Session| {
            let view = session.test_write_view().unwrap();
            let _access = view.column_access();
            let mut keyed = Vec::new();
            view.scan_rows(
                "default.sample",
                &cancel,
                RowScan::default(),
                None,
                &mut |(_, row)| {
                    keyed.push(row);
                    Ok(true)
                },
            )
            .unwrap();
            let mut values = Vec::new();
            view.scan_rows_values(
                "default.sample",
                &cancel,
                RowScan::default(),
                None,
                &mut |row| {
                    values.push(row);
                    Ok(true)
                },
            )
            .unwrap();
            assert_eq!(values, keyed);
            values
        };
        let rows = check_write(&session);
        assert!(rows.contains(&vec![
            Cell::Int(1),
            Cell::Int(7),
            Cell::Text("private-update".into())
        ]));
        assert!(!rows.contains(&vec![
            Cell::Int(1),
            Cell::Int(8),
            Cell::Text("payload-8".into())
        ]));
        assert!(rows.contains(&vec![
            Cell::Int(2),
            Cell::Int(1001),
            Cell::Text("private".into())
        ]));
        session
            .execute("ROLLBACK TO SAVEPOINT s", &[], false)
            .unwrap();
        let rows = check_write(&session);
        assert!(rows.contains(&vec![
            Cell::Int(1),
            Cell::Int(7),
            Cell::Text("payload-7".into())
        ]));
        assert!(rows.contains(&vec![
            Cell::Int(1),
            Cell::Int(8),
            Cell::Text("payload-8".into())
        ]));
        assert!(rows.contains(&vec![
            Cell::Int(2),
            Cell::Int(1001),
            Cell::Text("private".into())
        ]));
        session.execute("ROLLBACK", &[], false).unwrap();
        drop(session);
        drop(engine);
        std::fs::remove_dir_all(path).unwrap();
    }

    #[test]
    fn retry_only_proven_budget_failures() {
        use super::*;
        let budget = || crate::types::Error::resource("column scan budget exceeded");
        let stopped = || crate::types::Error::resource("parallel scan stopped");
        let other = || crate::types::Error::new(1105, "HY000", "earlier storage error");
        assert!(retryable_parallel_errors::<()>(&[
            Some(Err(budget())),
            Some(Err(stopped())),
            None
        ]));
        assert!(!retryable_parallel_errors::<()>(&[
            Some(Err(budget())),
            Some(Err(other()))
        ]));
        assert!(!retryable_parallel_errors::<()>(&[Some(Err(stopped()))]));
        let mut attempts = Vec::new();
        let result = retry_with_fewer_workers(8, |workers, retry| {
            attempts.push(workers);
            *retry = workers > 2;
            Ok(if *retry { None } else { Some(7) })
        })
        .unwrap();
        assert_eq!(attempts, [8, 4, 2]);
        assert_eq!(result, Some(7));
    }

    #[test]
    fn q15_parallel_attempt_and_fallback() {
        use crate::batch::TEST_CTE_TELEMETRY;
        use crate::cte_diagnostics::TEST_EVENTS;
        use crate::engine::Engine;
        use crate::storage::View;
        use crate::storage::column_layout::{SealBudget, try_auto_seal_table};
        use std::sync::atomic::Ordering;

        if std::thread::available_parallelism().unwrap().get() < 2 {
            eprintln!("Q15 parallel evidence unavailable: fewer than two CPUs");
            return;
        }
        if std::env::var_os("MORS_TEST_Q15_RETRY_CHILD").is_none() {
            let status = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", "storage::column_engine_read::authoritative_tests::q15_parallel_attempt_and_fallback", "--nocapture"])
                .env("MORS_TEST_Q15_RETRY_CHILD", "1")
                .env("MORS_EXEC_ENGINE", "legacy")
                .env("MORS_SCAN_DIAGNOSTIC", "1")
                .env("MORS_PARALLEL_WORKERS", "2")
                .env_remove("MORS_BATCH_TELEMETRY")
                .env_remove("MORS_BATCH_OPERATOR_TRACE")
                .status().unwrap();
            assert!(status.success(), "Q15 evidence child failed: {status}");
            return;
        }
        let path = std::env::temp_dir().join(format!(
            "q15-parallel-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let engine = Engine::open_column_candidate(&path).unwrap();
        engine.stop_column_maintenance_for_test();
        let mut session = engine.session();
        for statement in [
            "CREATE TABLE source_rows (k INT, p DECIMAL(15,2), d DECIMAL(15,2), dt DATE)",
            "CREATE TABLE sellers (k INT, name VARCHAR(50), address VARCHAR(80), phone VARCHAR(25))",
            "INSERT INTO sellers VALUES (1,'one','address','1'),(2,'two','address','2')",
            "INSERT INTO source_rows VALUES (1,20.00,0.10,'1995-12-01'),(2,18.00,0.00,'1996-02-29'),(1,20.00,0.10,'1995-12-01'),(2,18.00,0.00,'1996-02-29'),(1,20.00,0.10,'1995-12-01'),(2,18.00,0.00,'1996-02-29'),(1,20.00,0.10,'1995-12-01'),(2,18.00,0.00,'1996-02-29')",
        ] {
            session.execute(statement, &[], false).unwrap();
        }
        let db = engine.test_db();
        let schema = {
            let tx = db.begin_read().unwrap();
            let view = View::Read(&tx, 0, None);
            let _access = view.column_access();
            view.schema("default.source_rows").unwrap()
        };
        for _ in 0..8 {
            assert!(
                try_auto_seal_table(
                    db,
                    0,
                    schema.id.unwrap(),
                    &schema.primary,
                    1,
                    16 * 1024 * 1024,
                    SealBudget {
                        max_rows: 1,
                        max_bytes: 16 * 1024 * 1024,
                        max_blocks: 1024
                    }
                )
                .unwrap()
                .is_some()
            );
        }
        let tx = db.begin_read().unwrap();
        let catalog = catalog::catalog_snapshot(&tx, 0, schema.id.unwrap()).unwrap();
        assert!(catalog.block_count >= 8);
        println!("q15 fixture cold_blocks={}", catalog.block_count);
        drop(catalog);
        drop(tx);
        let statement = "WITH revenue AS (SELECT k AS supplier_no, SUM(p * (1 - d)) AS total_revenue FROM source_rows WHERE dt >= DATE '1995-12-01' AND dt < DATE '1995-12-01' + INTERVAL '3' MONTH GROUP BY k) SELECT s.k, s.name, s.address, s.phone, r.total_revenue FROM sellers s, revenue r WHERE s.k = r.supplier_no AND r.total_revenue = (SELECT MAX(total_revenue) FROM revenue) ORDER BY s.k";
        TEST_CTE_TELEMETRY.set(Some(true));
        PARALLEL_COUNT_TEST_ENABLED.with(|v| v.set(false));
        let expected = session.execute(statement, &[], false).unwrap();
        println!(
            "q15 serial result {}",
            serde_json::to_string(&expected).unwrap()
        );
        PARALLEL_COUNT_TEST_ENABLED.with(|v| v.set(true));
        PARALLEL_COUNT_TEST_LIMIT.with(|v| v.set(Some(2)));
        for budget in [None, Some(1)] {
            TEST_EVENTS.with(|events| events.borrow_mut().clear());
            PARALLEL_OUTCOME.with(|v| v.set(0));
            PARALLEL_GROUP_BUDGET.with(|v| v.set(budget));
            let actual = session.execute(statement, &[], false).unwrap();
            assert_eq!(
                serde_json::to_vec(&actual).unwrap(),
                serde_json::to_vec(&expected).unwrap()
            );
            println!(
                "q15 result budget={budget:?} {}",
                serde_json::to_string(&actual).unwrap()
            );
            let outcome = PARALLEL_OUTCOME.with(|v| v.get());
            TEST_EVENTS.with(|events| {
                let events = events.borrow();
                for e in events.iter() {
                    println!("q15 budget={budget:?} {e}");
                }
                assert!(
                    events
                        .iter()
                        .any(|e| e.contains("event=parallel_attempt_start ")
                            && e.contains("workers=2")),
                    "{events:#?}"
                );
                if budget.is_some() {
                    assert_eq!(outcome & 19, 19);
                    assert!(
                        events
                            .iter()
                            .any(|e| e.contains("event=parallel_attempt_terminal ")
                                && e.contains("status=fallback")
                                && e.contains("published_rows=0")),
                        "{events:#?}"
                    );
                    assert!(
                        events
                            .iter()
                            .any(|e| e.contains("event=parallel_sequential_takeover ")),
                        "{events:#?}"
                    );
                } else {
                    assert_eq!(outcome & 7, 5);
                    assert!(
                        events
                            .iter()
                            .any(|e| e.contains("event=parallel_attempt_terminal ")
                                && e.contains("status=ok")),
                        "{events:#?}"
                    );
                }
            });
        }
        PARALLEL_GROUP_BUDGET.with(|v| v.set(None));
        TEST_EVENTS.with(|events| events.borrow_mut().clear());
        PARALLEL_AGGREGATE_ATTEMPTS.with(|v| v.borrow_mut().clear());
        PARALLEL_COUNT_CANCEL.with(|v| v.set(true));
        let error = session.execute(statement, &[], false).unwrap_err();
        PARALLEL_COUNT_CANCEL.with(|v| v.set(false));
        assert_eq!(error.code, 1317);
        PARALLEL_AGGREGATE_ATTEMPTS.with(|v| {
            let attempts = v.borrow();
            assert_eq!((attempts[0].0, attempts[0].1), (2, 2));
        });
        TEST_EVENTS.with(|events| {
            let events = events.borrow();
            assert!(
                events
                    .iter()
                    .any(|e| e.contains("event=parallel_attempt_terminal ")
                        && e.contains("status=cancelled")
                        && e.contains("published_rows=0"))
            );
            assert!(
                !events
                    .iter()
                    .any(|e| e.contains("event=parallel_sequential_takeover "))
            );
        });
        session.cancel.store(false, Ordering::Release);
        // Exercise failures after scan completion with a real cold view and workers.
        // This is a controlled reducer test, separate from the SQL budget injection.
        struct FailAt(&'static str);
        impl crate::storage::ParallelBlockReducer for FailAt {
            type State = ();
            fn new_state(&self, _: usize) -> Self::State {}
            fn add_row(
                &self,
                _: &mut Self::State,
                row: crate::batch::RowRef<'_>,
            ) -> crate::types::Result<()> {
                if self.0 == "hot" && matches!(row, crate::batch::RowRef::Cells(_)) {
                    Err(crate::types::Error::resource("test hot failure"))
                } else {
                    Ok(())
                }
            }
            fn validate(
                &self,
                _: &Self::State,
                _: &mut dyn FnMut() -> crate::types::Result<()>,
            ) -> crate::types::Result<()> {
                if self.0 == "validate" {
                    Err(crate::types::Error::resource("test validation failure"))
                } else {
                    Ok(())
                }
            }
            fn merge(&self, _: &mut Self::State, _: Self::State) -> crate::types::Result<()> {
                if self.0 == "merge" {
                    Err(crate::types::Error::resource("test merge failure"))
                } else {
                    Ok(())
                }
            }
        }
        session
            .execute(
                "INSERT INTO source_rows VALUES (1,1.00,0.00,'1995-12-01')",
                &[],
                false,
            )
            .unwrap();
        let tx = db.begin_read().unwrap();
        let read = mvcc::ReadView::borrow_snapshot(&tx).unwrap();
        let inputs = crate::storage::column_layout::scan_coverage(
            &read,
            0,
            schema.id.unwrap(),
            8192,
            crate::types::MAX_SCAN / 16,
        )
        .unwrap();
        for stage in ["validate", "merge", "hot"] {
            TEST_EVENTS.with(|events| events.borrow_mut().clear());
            PARALLEL_AGGREGATE_ATTEMPTS.with(|v| v.borrow_mut().clear());
            let query_id = if stage == "hot" {
                "00000000-0000-4000-8000-000000000001"
            } else {
                stage
            };
            let scan_guard = crate::scan_diagnostic::StatementGuard::start(query_id);
            let cte_guard = crate::cte_diagnostics::Statement::start(query_id, true);
            let binding = crate::cte_diagnostics::CteReference {
                factor: 1,
                id: crate::cte_diagnostics::CteId {
                    scope: 0,
                    ordinal: 0,
                },
                select_position: None,
                source_index: 0,
            };
            crate::cte_diagnostics::install(vec![binding]);
            let producer =
                crate::cte_diagnostics::start_producer(Some(crate::cte_diagnostics::Reference {
                    binding,
                    consumer: "direct",
                }));
            let _producer_guard = crate::cte_diagnostics::enter_producer(producer);
            if stage == "hot" {
                crate::cte_diagnostics::record("producer_start", || {
                    "producer_run=1 producer_cte=0:0 ordered=true scan_id=unverified".to_owned()
                });
            }
            if stage == "hot" {
                let view = View::Read(&tx, 0, None);
                let _access = view.column_access();
                assert!(
                    view.parallel_aggregate::<crate::query::ParallelPredicate, _>(
                        "default.source_rows",
                        &schema,
                        &session.cancel,
                        &[],
                        &FailAt(stage),
                        None,
                    )
                    .unwrap()
                    .is_none()
                );
                TEST_EVENTS.with(|events| {
                    let events = events.borrow();
                    assert!(
                        events
                            .iter()
                            .any(|e| e.contains("event=parallel_hot_fallback "))
                    );
                    assert!(
                        !events
                            .iter()
                            .any(|e| e.contains("event=parallel_sequential_takeover "))
                    );
                });
                view.for_each_batch_filtered(
                    "default.source_rows",
                    &schema,
                    &session.cancel,
                    None,
                    &|_, _| true,
                    &[],
                    None,
                    &mut |_| Ok(true),
                )
                .unwrap();
            } else {
                assert!(
                    parallel_aggregate_cold::<crate::query::ParallelPredicate, _>(
                        &read,
                        0,
                        schema.id.unwrap(),
                        &schema,
                        &inputs,
                        &session.cancel,
                        2,
                        &[],
                        &FailAt(stage),
                        None,
                    )
                    .unwrap()
                    .is_none()
                );
            }
            PARALLEL_AGGREGATE_ATTEMPTS.with(|v| {
                let attempts = v.borrow();
                assert_eq!((attempts[0].0, attempts[0].1), (2, 2));
            });
            TEST_EVENTS.with(|events| {
                let events = events.borrow();
                for event in events.iter() {
                    println!("controlled-{stage} {event}");
                }
                if stage == "hot" {
                    assert!(
                        events
                            .iter()
                            .any(|event| event.contains("event=parallel_attempt_terminal ")
                                && event.contains("status=ok"))
                    );
                    assert!(
                        events
                            .iter()
                            .any(|event| event.contains("event=parallel_sequential_takeover "))
                    );
                } else {
                    let phase = if stage == "validate" {
                        "worker_or_validate"
                    } else {
                        "merge"
                    };
                    assert!(events.iter().any(|event| {
                        event.contains("event=parallel_attempt_terminal ")
                            && event.contains("status=fallback")
                            && event.contains(&format!("phase={phase}"))
                    }));
                    assert!(
                        !events
                            .iter()
                            .any(|event| event.contains("event=parallel_sequential_takeover "))
                    );
                }
            });
            if stage == "hot" {
                crate::cte_diagnostics::record("producer_terminal", || {
                    "producer_run=1 producer_cte=0:0 status=ok wall_ns=0 cpu_ns=unavailable scan_id=unverified".to_owned()
                });
            }
            cte_guard.finish(true);
            scan_guard.finish(true);
        }
        drop(read);
        drop(tx);
        PARALLEL_COUNT_TEST_ENABLED.with(|v| v.set(false));
        PARALLEL_COUNT_TEST_LIMIT.with(|v| v.set(None));
        TEST_CTE_TELEMETRY.set(None);
        drop(session);
        drop(engine);
        std::fs::remove_dir_all(path).unwrap();
    }

    #[test]
    fn sql_large_cold_aggregate_matches_scalar_with_overlays() {
        use crate::engine::Engine;
        use crate::exec_guard::{ExecutionKnobs, reset_stats, snapshot_stats, with_knobs};
        use crate::storage::column_layout::{SealBudget, try_auto_seal_table};
        use crate::storage::{DATABASE_FILE, View};
        use std::sync::atomic::Ordering;

        fn shared<T: Send + Sync>() {}
        shared::<mvcc::ReadView<'static>>();
        shared::<ScanInputs>();

        let path = std::env::temp_dir().join(format!(
            "mors-cold-aggregate-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let engine = Engine::open_column_candidate(&path).unwrap();
        // This fixture sizes the cold blocks explicitly after loading the rows.
        engine.stop_column_maintenance_for_test();
        let mut session = engine.session();
        let sql = |session: &mut crate::engine::Session, statement: &str| {
            PARALLEL_OUTCOME.with(|slot| slot.set(0));
            session
                .execute(statement, &[], false)
                .unwrap_or_else(|error| panic!("{statement}: {error:?}"))
        };
        sql(
            &mut session,
            "CREATE TABLE sample(id INT PRIMARY KEY, a BIGINT, b INT, price DECIMAL(12,2), factor DECIMAL(6,2), day_col DATE, u BIGINT UNSIGNED, quantity DECIMAL(15,2), label VARCHAR(20), category CHAR(4), prefix_probe DECIMAL(38,0), `@@auto_increment_offset` INT)",
        );
        for start in (0..60_000).step_by(250) {
            let values = (start..start + 250)
                .map(|i| {
                    let a = if i % 11 == 0 {
                        "NULL".to_string()
                    } else if i == 1 {
                        "-1".to_string()
                    } else {
                        (i % 7).to_string()
                    };
                    let price = if i % 13 == 0 {
                        "NULL".to_string()
                    } else {
                        format!("{}.25", i % 100)
                    };
                    let u = if i % 13 == 0 {
                        "NULL"
                    } else if i % 2 == 0 {
                        "18446744073709551615"
                    } else {
                        "0"
                    };
                    let quantity = if i % 17 == 0 {
                        "NULL".to_owned()
                    } else {
                        format!("{}.00", i % 30)
                    };
                    let day = match i % 7 {
                        0 => "NULL",
                        1 => "'1993-12-31'",
                        2 | 3 => "'1994-01-01'",
                        4 | 5 => "'1994-12-31'",
                        _ => "'1995-01-01'",
                    };
                    let factor = match i % 11 {
                        0 => "NULL",
                        1 => "0.01",
                        2 => "0.02",
                        3 => "0.05",
                        _ => "0.04",
                    };
                    let label = if i % 11 == 0 {
                        "NULL"
                    } else if i % 2 == 0 {
                        "'alpha'"
                    } else {
                        "'beta'"
                    };
                    let category = if i % 13 == 0 {
                        "NULL"
                    } else if i % 3 == 0 {
                        "'x'"
                    } else {
                        "'y'"
                    };
                    let prefix_probe = match i {
                        0 => "-1",
                        4096 => "99999999999999999999999999999999999999",
                        4097 => "1",
                        _ => "NULL",
                    };
                    format!(
                        "({i},{a},{},{price},{factor},{day},{u},{quantity},{label},{category},{prefix_probe},NULL)",
                        i % 5
                    )
                })
                .collect::<Vec<_>>()
                .join(",");
            sql(&mut session, &format!("INSERT INTO sample VALUES {values}"));
        }
        sql(
            &mut session,
            "CREATE TABLE wide_keys(id INT PRIMARY KEY, k0 VARCHAR(4000), k1 VARCHAR(4000), k2 VARCHAR(4000), k3 VARCHAR(4000), k4 VARCHAR(4000), k5 VARCHAR(4000), k6 VARCHAR(4000), k7 VARCHAR(4000))",
        );
        let wide = format!("'{}'", "x".repeat(4_000));
        for id in 0..8 {
            sql(
                &mut session,
                &format!(
                    "INSERT INTO wide_keys VALUES ({id},{})",
                    [wide.as_str(); 8].join(",")
                ),
            );
        }
        drop(session);
        drop(engine);
        let db = Database::builder().open(path.join(DATABASE_FILE)).unwrap();
        db.enable_column_candidate();
        let snapshot = db.begin_read().unwrap();
        let schema = {
            let view = View::Read(&snapshot, 0, None);
            let _access = view.column_access();
            view.schema("default.sample").unwrap()
        };
        let wide_schema = {
            let view = View::Read(&snapshot, 0, None);
            let _access = view.column_access();
            view.schema("default.wide_keys").unwrap()
        };
        drop(snapshot);
        for _ in 0..8 {
            assert!(matches!(
                try_auto_seal_table(
                    &db,
                    0,
                    wide_schema.id.unwrap(),
                    &wide_schema.primary,
                    1,
                    4 * 1024 * 1024,
                    SealBudget {
                        max_rows: 1,
                        max_bytes: 4 * 1024 * 1024,
                        max_blocks: 1024
                    }
                )
                .unwrap(),
                Some(mvcc::CommitOutcome::Committed(_))
            ));
        }
        let mut blocks = 0;
        let forced_large = try_auto_seal_table(
            &db,
            0,
            schema.id.unwrap(),
            &schema.primary,
            4096,
            4 * 1024 * 1024,
            SealBudget {
                max_rows: 4096,
                max_bytes: 4 * 1024 * 1024,
                max_blocks: 1024,
            },
        )
        .unwrap();
        match forced_large {
            None | Some(mvcc::CommitOutcome::Committed(_)) => {}
            Some(mvcc::CommitOutcome::Rejected(error) | mvcc::CommitOutcome::Unknown(error)) => {
                panic!("large block seal failed: {error}")
            }
        }
        loop {
            match try_auto_seal_table(
                &db,
                0,
                schema.id.unwrap(),
                &schema.primary,
                1024,
                1024 * 1024,
                SealBudget {
                    max_rows: 1024,
                    max_bytes: 1024 * 1024,
                    max_blocks: 1024,
                },
            )
            .unwrap()
            {
                Some(mvcc::CommitOutcome::Committed(_)) => blocks += 1,
                None => break,
                Some(
                    mvcc::CommitOutcome::Rejected(error) | mvcc::CommitOutcome::Unknown(error),
                ) => panic!("seal failed: {error}"),
            }
        }
        let snapshot = db.begin_read().unwrap();
        let catalog = catalog::catalog_snapshot(&snapshot, 0, schema.id.unwrap()).unwrap();
        let cold_blocks = catalog.block_count;
        let mut pages = catalog.block_pages();
        let mut large_blocks = 0usize;
        let mut cold_rows = 0usize;
        loop {
            let page = pages.next_page(1).unwrap();
            let Some(block) = page.into_iter().next() else {
                break;
            };
            cold_rows += block.rows as usize;
            if block.rows == 4096 {
                large_blocks += 1;
                eprintln!(
                    "large block rows={} encoded={} metadata={}",
                    block.rows,
                    block.encoded_bytes,
                    catalog::encoded_block_bytes(&block).unwrap()
                );
            }
        }
        assert!(large_blocks > 0);
        let read = mvcc::ReadView::borrow_snapshot(&snapshot).unwrap();
        let inputs = crate::storage::column_layout::scan_coverage(
            &read,
            0,
            schema.id.unwrap(),
            8192,
            crate::types::MAX_SCAN / 16,
        )
        .unwrap();
        let cancel = std::sync::atomic::AtomicBool::new(false);
        // Exercise a partial final wave and verify the actual lifetime of this
        // attempt's workers, independently of scheduler stack samples.
        let worker_count = (2..=16)
            .find(|n| !(cold_blocks as usize).is_multiple_of(*n))
            .unwrap();
        PARALLEL_AGGREGATE_ATTEMPTS.with(|slot| slot.borrow_mut().clear());
        let state = parallel_aggregate_cold::<crate::query::ParallelPredicate, _>(
            &read,
            0,
            schema.id.unwrap(),
            &schema,
            &inputs,
            &cancel,
            worker_count,
            &[],
            &super::rocks_scan_tests::TestReducer,
            None,
        )
        .unwrap()
        .unwrap();
        assert_eq!(state.0, cold_rows);
        PARALLEL_AGGREGATE_ATTEMPTS.with(|slot| {
            let attempts = slot.borrow();
            assert_eq!(attempts.len(), 1);
            let (spawned, exited, blocks) = &attempts[0];
            assert_eq!((*spawned, *exited), (worker_count, worker_count));
            assert_eq!(blocks.iter().sum::<usize>(), cold_blocks as usize);
            assert!(blocks.iter().any(|count| *count > 1));
            assert_ne!(blocks.iter().min(), blocks.iter().max());
            eprintln!("cold worker lifecycle: spawned={spawned} exited={exited} blocks={blocks:?}");
        });
        PARALLEL_AGGREGATE_ATTEMPTS.with(|slot| slot.borrow_mut().clear());
        PARALLEL_COUNT_CANCEL.with(|slot| slot.set(true));
        let cancelled = parallel_aggregate_cold::<crate::query::ParallelPredicate, _>(
            &read,
            0,
            schema.id.unwrap(),
            &schema,
            &inputs,
            &cancel,
            2,
            &[],
            &super::rocks_scan_tests::TestReducer,
            None,
        )
        .unwrap_err();
        PARALLEL_COUNT_CANCEL.with(|slot| slot.set(false));
        assert_eq!(cancelled.code, 1317);
        PARALLEL_AGGREGATE_ATTEMPTS.with(|slot| {
            let attempts = slot.borrow();
            assert_eq!(attempts.len(), 1);
            assert_eq!((attempts[0].0, attempts[0].1), (2, 2));
        });
        cancel.store(false, Ordering::Release);
        PARALLEL_COUNT_CANCEL.with(|slot| slot.set(true));
        let cancelled = parallel_count_cold(
            &read,
            0,
            schema.id.unwrap(),
            &schema,
            &inputs,
            &cancel,
            4,
            &[None],
        )
        .unwrap_err();
        PARALLEL_COUNT_CANCEL.with(|slot| slot.set(false));
        assert_eq!(cancelled.code, 1317);
        assert!(PARALLEL_COUNT_STARTED.with(|slot| slot.get()) > 0);
        cancel.store(false, Ordering::Release);
        let first_blocks = catalog.block_pages().next_page(2).unwrap();
        assert_eq!(first_blocks.len(), 2);
        let mut damaged = ScanInputs::default();
        damaged.coverage.insert(
            first_blocks[0].block_id,
            vec![Coverage {
                offset: first_blocks[0].rows,
                row_id: u64::MAX,
                begin_seq: 1,
            }],
        );
        damaged.coverage.insert(
            first_blocks[1].block_id,
            vec![Coverage {
                offset: 0,
                row_id: u64::MAX,
                begin_seq: 1,
            }],
        );
        PARALLEL_AGGREGATE_ATTEMPTS.with(|slot| slot.borrow_mut().clear());
        assert!(
            parallel_aggregate_cold::<crate::query::ParallelPredicate, _>(
                &read,
                0,
                schema.id.unwrap(),
                &schema,
                &damaged,
                &cancel,
                2,
                &[],
                &super::rocks_scan_tests::TestReducer,
                None,
            )
            .unwrap()
            .is_none()
        );
        PARALLEL_AGGREGATE_ATTEMPTS.with(|slot| {
            let attempts = slot.borrow();
            assert_eq!(attempts.len(), 1);
            assert_eq!((attempts[0].0, attempts[0].1), (2, 2));
        });
        assert!(!cancel.load(Ordering::Acquire));
        // The later block fails first while the first worker is in the scan.
        // The serial scan must still expose the earlier block's different error.
        PARALLEL_COUNT_HOLD_FIRST.with(|slot| slot.set(true));
        let fallback = parallel_count_cold(
            &read,
            0,
            schema.id.unwrap(),
            &schema,
            &damaged,
            &cancel,
            2,
            &[None],
        )
        .unwrap();
        PARALLEL_COUNT_HOLD_FIRST.with(|slot| slot.set(false));
        assert!(fallback.is_none());
        assert!(PARALLEL_COUNT_PEER_STOPPED.with(|slot| slot.get()));
        assert!(PARALLEL_COUNT_STARTED.with(|slot| slot.get()) >= 2);
        assert!(!cancel.load(Ordering::Acquire));
        let projection = vec![false; schema.fields.len()];
        let serial_error = scan_rows(
            &read,
            0,
            schema.id.unwrap(),
            ScanRowsRequest {
                scan: ScanRequest {
                    schema: &schema,
                    projection: &projection,
                    predicate_columns: &projection,
                    inputs: &damaged,
                    budget: crate::types::MAX_SCAN,
                    cancel: &cancel,
                },
                private: &[],
                target: None,
            },
            |_| Ok(true),
            |_| Ok(true),
            |_, _| Ok(true),
        )
        .unwrap_err();
        assert!(
            serial_error
                .message
                .contains("coverage offset outside block"),
            "{serial_error:?}"
        );
        assert!(
            parallel_group_count_cold(
                &read,
                0,
                schema.id.unwrap(),
                &schema,
                &damaged,
                &cancel,
                2,
                &[1, 2],
                &[None],
                &super::rocks_scan_tests::TestReducer,
            )
            .unwrap()
            .is_none()
        );
        assert!(!cancel.load(Ordering::Acquire));
        damaged.coverage.remove(&first_blocks[0].block_id);
        assert!(
            parallel_count_cold(
                &read,
                0,
                schema.id.unwrap(),
                &schema,
                &damaged,
                &cancel,
                2,
                &[None],
            )
            .unwrap()
            .is_none()
        );
        assert!(!cancel.load(Ordering::Acquire));
        let mut wrong_schema = schema.clone();
        wrong_schema.fields[0].name.push_str("_wrong");
        let fallback = parallel_count_cold(
            &read,
            0,
            schema.id.unwrap(),
            &wrong_schema,
            &inputs,
            &cancel,
            4,
            &[None],
        )
        .unwrap();
        assert!(fallback.is_none());
        assert!(!cancel.load(Ordering::Acquire));
        let projection = vec![false; schema.fields.len()];
        let error = scan_rows(
            &read,
            0,
            schema.id.unwrap(),
            ScanRowsRequest {
                scan: ScanRequest {
                    schema: &wrong_schema,
                    projection: &projection,
                    predicate_columns: &projection,
                    inputs: &inputs,
                    budget: crate::types::MAX_SCAN,
                    cancel: &cancel,
                },
                private: &[],
                target: None,
            },
            |_| Ok(true),
            |_| Ok(true),
            |_, _| Ok(true),
        )
        .unwrap_err();
        assert!(error.message.contains("schema mismatch"), "{error:?}");
        assert!(PARALLEL_COUNT_STARTED.with(|slot| slot.get()) > 0);
        PARALLEL_COUNT_BUDGET.with(|slot| slot.set(Some(512)));
        let exhausted = parallel_count_cold(
            &read,
            0,
            schema.id.unwrap(),
            &schema,
            &inputs,
            &cancel,
            4,
            &[None],
        )
        .unwrap();
        PARALLEL_COUNT_BUDGET.with(|slot| slot.set(None));
        assert!(exhausted.is_none());
        assert!(PARALLEL_COUNT_STARTED.with(|slot| slot.get()) > 0);
        PARALLEL_GROUP_BUDGET.with(|slot| slot.set(Some(1)));
        assert!(
            parallel_group_count_cold(
                &read,
                0,
                schema.id.unwrap(),
                &schema,
                &inputs,
                &cancel,
                4,
                &[1, 2],
                &[None, Some(3)],
                &super::rocks_scan_tests::TestReducer,
            )
            .unwrap()
            .is_none()
        );
        PARALLEL_GROUP_BUDGET.with(|slot| slot.set(None));
        assert!(
            parallel_group_count_cold(
                &read,
                0,
                schema.id.unwrap(),
                &wrong_schema,
                &inputs,
                &cancel,
                4,
                &[1, 2],
                &[None],
                &super::rocks_scan_tests::TestReducer,
            )
            .unwrap()
            .is_none()
        );
        assert!(!cancel.load(Ordering::Acquire));
        PARALLEL_COUNT_CANCEL.with(|slot| slot.set(true));
        let error = match parallel_group_count_cold(
            &read,
            0,
            schema.id.unwrap(),
            &schema,
            &inputs,
            &cancel,
            4,
            &[1, 2],
            &[None],
            &super::rocks_scan_tests::TestReducer,
        ) {
            Err(error) => error,
            Ok(_) => panic!("group worker cancellation was ignored"),
        };
        PARALLEL_COUNT_CANCEL.with(|slot| slot.set(false));
        assert_eq!(error.code, 1317);
        cancel.store(false, Ordering::Release);
        assert!(
            cold_blocks >= 32,
            "only {cold_blocks} blocks after {blocks} seals"
        );
        drop(snapshot);
        drop(db);

        let engine = Engine::open_column_candidate(&path).unwrap();
        engine.stop_column_maintenance_for_test();
        let mut session = engine.session();
        crate::storage::COLUMN_BATCH_TRACE.with(|slot| *slot.borrow_mut() = None);
        PARALLEL_COUNT_THREADS.with(|slot| slot.set(0));
        PARALLEL_COUNT_COMPLETED_THREADS.with(|slot| slot.set(0));
        PARALLEL_COUNT_COMPLETE.with(|slot| slot.set(false));
        assert_eq!(
            sql(&mut session, "SELECT COUNT(*) FROM sample").rows,
            vec![vec![Cell::Int(60_000)]]
        );
        assert_eq!(PARALLEL_COUNT_THREADS.with(|slot| slot.get()), 0);
        assert!(crate::storage::COLUMN_BATCH_TRACE.with(|slot| slot.borrow().is_some()));
        PARALLEL_COUNT_TEST_ENABLED.with(|slot| slot.set(true));
        let old_snapshot = engine.test_db().begin_read().unwrap();
        sql(
            &mut session,
            "UPDATE sample SET a=3, price=100.00 WHERE id=10",
        );
        sql(&mut session, "DELETE FROM sample WHERE id=11");
        let old_view = View::Read(&old_snapshot, 0, None);
        let old_counts = {
            let _access = old_view.column_access();
            old_view
                .parallel_count(
                    "default.sample",
                    &schema,
                    &session.cancel,
                    &[None, Some(1), Some(3)],
                )
                .unwrap()
        };
        assert_eq!(old_counts.unwrap(), vec![60_000, 54_545, 55_384]);
        assert_eq!(
            sql(&mut session, "SELECT COUNT(*) FROM sample").rows,
            vec![vec![Cell::Int(59_999)]]
        );
        drop(old_snapshot);
        sql(
            &mut session,
            "INSERT INTO sample VALUES (60000,NULL,3,12.50,0.04,'1994-01-01',NULL,23.00,'hot','x',NULL,NULL)",
        );
        assert_eq!(
            sql(&mut session, "SELECT a, price FROM sample WHERE id=10").rows,
            vec![vec![Cell::Int(3), Cell::Decimal("100.00".into())]]
        );
        assert!(
            sql(&mut session, "SELECT id FROM sample WHERE id=11")
                .rows
                .is_empty()
        );
        assert_eq!(
            sql(&mut session, "SELECT a FROM sample WHERE id=60000").rows,
            vec![vec![Cell::Null]]
        );
        PARALLEL_COUNT_THREADS.with(|slot| slot.set(0));
        PARALLEL_COUNT_COMPLETED_THREADS.with(|slot| slot.set(0));
        PARALLEL_COUNT_COMPLETE.with(|slot| slot.set(false));
        reset_stats();
        let started = std::time::Instant::now();
        let count = sql(
            &mut session,
            "SELECT COUNT(*), COUNT(a), COUNT(price) FROM sample",
        )
        .rows;
        let count_elapsed = started.elapsed();
        let count_threads = PARALLEL_COUNT_COMPLETED_THREADS.with(|slot| slot.get());
        let attempted_threads = PARALLEL_COUNT_THREADS.with(|slot| slot.get());
        let count_complete = PARALLEL_COUNT_COMPLETE.with(|slot| slot.get());
        let count_stats = snapshot_stats();
        PARALLEL_COUNT_TEST_LIMIT.with(|slot| slot.set(Some(1)));
        let started = std::time::Instant::now();
        let one_worker = sql(
            &mut session,
            "SELECT COUNT(*), COUNT(a), COUNT(price) FROM sample",
        )
        .rows;
        let one_worker_elapsed = started.elapsed();
        PARALLEL_COUNT_TEST_LIMIT.with(|slot| slot.set(None));
        assert_eq!(
            serde_json::to_vec(&count).unwrap(),
            serde_json::to_vec(&one_worker).unwrap()
        );
        let guard = with_knobs(ExecutionKnobs {
            disable_batch_aggregate: true,
            ..Default::default()
        });
        let started = std::time::Instant::now();
        let scalar_count = sql(
            &mut session,
            "SELECT COUNT(*), COUNT(a), COUNT(price) FROM sample",
        )
        .rows;
        let scalar_count_elapsed = started.elapsed();
        drop(guard);
        assert_eq!(
            serde_json::to_vec(&count).unwrap(),
            serde_json::to_vec(&scalar_count).unwrap()
        );
        assert_eq!(count[0][0], Cell::Int(60_000));
        let requested = std::env::var("MORS_PARALLEL_WORKERS")
            .ok()
            .and_then(|s| s.parse::<usize>().ok())
            .unwrap_or(8);
        for statement in [
            "SELECT SUM(b + @@auto_increment_offset) FROM sample",
            "SELECT SUM(b + `@@auto_increment_offset`) FROM sample",
            "SELECT SUM(price + b + @@auto_increment_offset) FROM sample",
            "SELECT SUM(price + b + `@@auto_increment_offset`) FROM sample",
            "SELECT COUNT(@@auto_increment_offset) FROM sample",
            "SELECT COUNT(`@@auto_increment_offset`) FROM sample",
        ] {
            let actual = sql(&mut session, statement);
            let outcome = PARALLEL_OUTCOME.with(|slot| slot.get());
            let guard = with_knobs(ExecutionKnobs {
                disable_batch_aggregate: true,
                ..Default::default()
            });
            let expected = sql(&mut session, statement);
            drop(guard);
            assert_eq!(actual.rows, expected.rows, "{statement}");
            if !statement.contains('`') {
                assert_eq!(outcome, 0, "{statement}");
            }
        }
        for (statement, empty) in [
            (
                "SELECT label,SUM(id + 1) FROM sample WHERE @@auto_increment_offset IS NULL GROUP BY label",
                true,
            ),
            (
                "SELECT label,SUM(id + 1) FROM sample WHERE `@@auto_increment_offset` IS NULL GROUP BY label",
                false,
            ),
            (
                "SELECT label,SUM(id + 1) FROM sample WHERE @@auto_increment_offset IS NOT NULL GROUP BY label",
                false,
            ),
            (
                "SELECT label,SUM(id + 1) FROM sample WHERE `@@auto_increment_offset` IS NOT NULL GROUP BY label",
                true,
            ),
            (
                "SELECT label,COUNT(*) FROM sample WHERE @@auto_increment_offset IS NOT NULL GROUP BY label",
                false,
            ),
            (
                "SELECT label,COUNT(*) FROM sample WHERE `@@auto_increment_offset` IS NOT NULL GROUP BY label",
                true,
            ),
        ] {
            let actual = sql(&mut session, statement);
            let outcome = PARALLEL_OUTCOME.with(|slot| slot.get());
            let guard = with_knobs(ExecutionKnobs {
                disable_batch_aggregate: true,
                ..Default::default()
            });
            let expected = sql(&mut session, statement);
            drop(guard);
            assert_eq!(actual.rows, expected.rows, "{statement}");
            assert_eq!(actual.rows.is_empty(), empty, "{statement}");
            if statement.contains("WHERE @@auto_increment_offset IS NOT NULL") {
                let baseline_sql = if statement.contains("COUNT(*)") {
                    "SELECT label,COUNT(*) FROM sample GROUP BY label"
                } else {
                    "SELECT label,SUM(id + 1) FROM sample GROUP BY label"
                };
                assert_eq!(actual.rows, sql(&mut session, baseline_sql).rows);
            }
            if statement.contains('`')
                && !empty
                && requested >= 2
                && std::thread::available_parallelism().unwrap().get() >= 2
            {
                assert_eq!(outcome & 7, 5, "{statement}: {outcome}");
            }
        }
        let wide_statement = "SELECT k0,k1,k2,k3,k4,k5,k6,k7,SUM(id) FROM wide_keys GROUP BY k0,k1,k2,k3,k4,k5,k6,k7";
        PARALLEL_GROUP_BUDGET.with(|slot| slot.set(Some(48 * 1024)));
        let wide_actual = sql(&mut session, wide_statement);
        let wide_outcome = PARALLEL_OUTCOME.with(|slot| slot.get());
        PARALLEL_GROUP_BUDGET.with(|slot| slot.set(None));
        let guard = with_knobs(ExecutionKnobs {
            disable_batch_aggregate: true,
            ..Default::default()
        });
        let wide_expected = sql(&mut session, wide_statement);
        drop(guard);
        assert_eq!(wide_actual.rows, wide_expected.rows);
        if requested >= 2 && std::thread::available_parallelism().unwrap().get() >= 2 {
            assert_eq!(
                wide_outcome & 19,
                19,
                "wide group budget did not trigger fallback: {wide_outcome}"
            );
        }
        for id in 8..10 {
            sql(
                &mut session,
                &format!(
                    "INSERT INTO wide_keys VALUES ({id},{})",
                    [wide.as_str(); 8].join(",")
                ),
            );
        }
        let actual = sql(&mut session, wide_statement);
        let outcome = PARALLEL_OUTCOME.with(|slot| slot.get());
        let guard = with_knobs(ExecutionKnobs {
            disable_batch_aggregate: true,
            ..Default::default()
        });
        let expected = sql(&mut session, wide_statement);
        drop(guard);
        assert_eq!(actual.rows, expected.rows);
        assert_eq!(actual.rows[0][8], Cell::Int(45));
        if requested >= 2 && std::thread::available_parallelism().unwrap().get() >= 2 {
            assert_eq!(
                outcome & 7,
                5,
                "parallel hot-tail merge did not complete: {outcome}"
            );
        }
        for statement in [
            "SELECT SUM(b * -(-(-9223372036854775808))) FROM sample WHERE b=0",
            "SELECT b,SUM(b * -(-(-9223372036854775808))) FROM sample WHERE b=0 GROUP BY b",
            "SELECT SUM(price + b * -(-(-9223372036854775808))) FROM sample WHERE b=0",
        ] {
            let actual = session.execute(statement, &[], false).unwrap_err();
            let guard = with_knobs(ExecutionKnobs {
                disable_batch_aggregate: true,
                ..Default::default()
            });
            let expected = session.execute(statement, &[], false).unwrap_err();
            drop(guard);
            assert_eq!(actual.code, 1064, "{statement}");
            assert_eq!(
                (actual.code, actual.state, actual.message),
                (expected.code, expected.state, expected.message)
            );
        }
        // Many cold blocks contribute zero to the same decimal accumulator.
        let statement = "SELECT b,SUM(price * 0.00) FROM sample WHERE b=0 GROUP BY b";
        PARALLEL_GROUP_BUDGET.with(|slot| slot.set(Some(4096)));
        let actual = sql(&mut session, statement);
        let outcome = PARALLEL_OUTCOME.with(|slot| slot.get());
        PARALLEL_GROUP_BUDGET.with(|slot| slot.set(None));
        let guard = with_knobs(ExecutionKnobs {
            disable_batch_aggregate: true,
            ..Default::default()
        });
        let expected = sql(&mut session, statement);
        drop(guard);
        assert_eq!(actual.rows, expected.rows);
        if requested >= 2 && std::thread::available_parallelism().unwrap().get() >= 2 {
            assert_eq!(outcome & 7, 5, "parallel merge did not complete: {outcome}");
        }
        if requested >= 2 && std::thread::available_parallelism().unwrap().get() >= 2 {
            assert!(
                count_threads >= 2,
                "parallel count only used {count_threads} workers"
            );
            assert!(count_complete, "parallel count did not complete");
            assert!(count_stats.blocks_total >= 32);
            if requested >= 8 && std::thread::available_parallelism().unwrap().get() >= 8 {
                assert!(
                    count_stats.blocks_total > cold_blocks as usize,
                    "retry reads were not counted: {count_stats:?}"
                );
            }
        } else {
            assert_eq!(count_threads, 0);
        }
        eprintln!(
            "count workers_limit={requested} attempted_workers={attempted_threads} completed_workers={count_threads} elapsed={count_elapsed:?} workers1={one_worker_elapsed:?} scalar={scalar_count_elapsed:?}"
        );
        PARALLEL_COUNT_THREADS.with(|slot| slot.set(0));
        PARALLEL_COUNT_COMPLETED_THREADS.with(|slot| slot.set(0));
        PARALLEL_COUNT_COMPLETE.with(|slot| slot.set(false));
        let guard = with_knobs(ExecutionKnobs {
            disable_block_pruning: true,
            ..Default::default()
        });
        let guarded = sql(
            &mut session,
            "SELECT COUNT(*), COUNT(a), COUNT(price) FROM sample",
        )
        .rows;
        drop(guard);
        assert_eq!(guarded, count);
        assert_eq!(PARALLEL_COUNT_THREADS.with(|slot| slot.get()), 0);

        for statement in [
            "SELECT a,COUNT(*),COUNT(price) FROM sample GROUP BY a",
            "SELECT a,b,COUNT(*),COUNT(a),COUNT(price) FROM sample GROUP BY a,b",
            "SELECT a,b,COUNT(*),COUNT(a),COUNT(price) FROM sample GROUP BY a,b ORDER BY a,b",
        ] {
            PARALLEL_COUNT_THREADS.with(|slot| slot.set(0));
            PARALLEL_COUNT_COMPLETED_THREADS.with(|slot| slot.set(0));
            PARALLEL_COUNT_COMPLETE.with(|slot| slot.set(false));
            reset_stats();
            let started = std::time::Instant::now();
            let parallel = sql(&mut session, statement);
            let parallel_elapsed = started.elapsed();
            let threads = PARALLEL_COUNT_COMPLETED_THREADS.with(|slot| slot.get());
            let group_outcome = PARALLEL_OUTCOME.with(|slot| slot.get());
            let stats = snapshot_stats();
            PARALLEL_COUNT_TEST_LIMIT.with(|slot| slot.set(Some(1)));
            let started = std::time::Instant::now();
            let serial = sql(&mut session, statement);
            let serial_elapsed = started.elapsed();
            let guard = with_knobs(ExecutionKnobs {
                disable_batch_aggregate: true,
                ..Default::default()
            });
            PARALLEL_COUNT_THREADS.with(|slot| slot.set(0));
            PARALLEL_COUNT_COMPLETED_THREADS.with(|slot| slot.set(0));
            PARALLEL_COUNT_COMPLETE.with(|slot| slot.set(false));
            let started = std::time::Instant::now();
            let scalar = sql(&mut session, statement);
            let scalar_elapsed = started.elapsed();
            assert_eq!(
                PARALLEL_COUNT_THREADS.with(|slot| slot.get()),
                0,
                "guard: {statement}"
            );
            assert_eq!(
                PARALLEL_OUTCOME.with(|slot| slot.get()),
                0,
                "guard outcome: {statement}"
            );
            drop(guard);
            PARALLEL_COUNT_TEST_LIMIT.with(|slot| slot.set(None));
            assert_eq!(
                serde_json::to_vec(&parallel).unwrap(),
                serde_json::to_vec(&serial).unwrap(),
                "{statement}"
            );
            assert_eq!(
                serde_json::to_vec(&parallel).unwrap(),
                serde_json::to_vec(&scalar).unwrap(),
                "{statement}"
            );
            assert!(parallel.rows.iter().any(|row| row[0] == Cell::Null));
            if requested >= 2 && std::thread::available_parallelism().unwrap().get() >= 2 {
                assert!(threads >= 2, "group count only used {threads} workers");
                assert_eq!(group_outcome & 7, 5, "group count did not complete");
                assert!(stats.blocks_total >= 32 && stats.batch_agg_batches > 0);
            }
            eprintln!(
                "group count actual_workers={threads} elapsed={parallel_elapsed:?} workers1={serial_elapsed:?} scalar={scalar_elapsed:?}: {statement}"
            );
        }
        for statement in [
            "SELECT a,COUNT(a + 1) FROM sample GROUP BY a",
            "SELECT COUNT(a + 1) FROM sample",
            "SELECT label,category,SUM(price),SUM(quantity),SUM(price * (1 - factor)),SUM(price * (1 - factor) * (1 + factor)),AVG(price),AVG(quantity),COUNT(*),COUNT(price) FROM sample GROUP BY label,category",
            "SELECT day_col,COUNT(*),SUM(price),AVG(price) FROM sample GROUP BY day_col",
            "SELECT label,category,COUNT(*),COUNT(price) FROM sample GROUP BY label,category",
            "SELECT label,category,day_col,COUNT(*),SUM(price) FROM sample GROUP BY label,category,day_col",
            "SELECT label,COUNT(*),SUM(price * (1 - factor)) FROM sample WHERE id < 0 GROUP BY label",
            "SELECT label,COUNT(*),SUM(id + 1),SUM((id + 1) * 2),AVG(a + 1) FROM sample GROUP BY label",
            "SELECT label,COUNT(*),SUM(price * (id + 1)),AVG(price * (a + 1)) FROM sample GROUP BY label",
            "SELECT COUNT(*),COUNT(a),SUM(a),AVG(a),MIN(a),MAX(a),SUM(price * factor),AVG(price),MIN(price),MAX(price) FROM sample",
            "SELECT a,b,COUNT(*),COUNT(a),SUM(id),AVG(id),MIN(id),MAX(id),SUM(price * factor),AVG(price),MIN(price),MAX(price) FROM sample GROUP BY a,b",
            "SELECT a,b,COUNT(*),SUM(a),AVG(a),SUM(price * factor),AVG(price) FROM sample GROUP BY a,b",
            "SELECT COUNT(*),COUNT(a),COUNT(price) FROM sample WHERE a >= 2 AND price >= 10.00",
            "SELECT COUNT(*) FROM sample WHERE sample.a >= 2",
            "SELECT a,b,COUNT(*) FROM sample WHERE id > 0 GROUP BY a,b",
            "SELECT COUNT(*),SUM(a),AVG(a),MIN(a),MAX(a),SUM(price * factor),AVG(price),MIN(price),MAX(price) FROM sample WHERE a >= 2 AND price >= 10.00",
            "SELECT a,b,COUNT(*),SUM(id),AVG(id),MIN(id),MAX(id),SUM(price * factor),AVG(price),MIN(price),MAX(price) FROM sample WHERE a >= 2 AND price >= 10.00 GROUP BY a,b",
            "SELECT COUNT(*),SUM(a),AVG(a),MIN(a),MAX(a),SUM(price * factor),AVG(price) FROM sample WHERE day_col=DATE '1994-01-01' AND price >= 10.00",
            "SELECT COUNT(*),SUM(id) FROM sample WHERE day_col=DATE '1994-01-01'",
            "SELECT COUNT(*),SUM(id) FROM sample WHERE price >= 10.00",
            "SELECT COUNT(*),SUM(id),SUM(price * factor) FROM sample WHERE a=99 OR b=99",
            "SELECT COUNT(*),SUM(id),SUM(price * factor) FROM sample WHERE a=99 OR id=7",
            "SELECT COUNT(*),SUM(id) FROM sample WHERE u > 9223372036854775807",
            "SELECT COUNT(*),SUM(id) FROM sample WHERE u <= 9223372036854775807",
            "SELECT COUNT(*),SUM(id) FROM sample WHERE u = 0",
            "SELECT COUNT(*),SUM(id) FROM sample WHERE u >= 0",
            "SELECT COUNT(*),SUM(id) FROM sample WHERE a < 0",
            "SELECT COUNT(*),SUM(id) FROM sample WHERE 0 < u",
            "SELECT COUNT(*),SUM(id) FROM sample WHERE u IS NULL OR a = 2",
            "SELECT COUNT(*),SUM(id) FROM sample WHERE u IS NOT NULL AND a != 2",
            "SELECT COUNT(*),SUM(id) FROM sample WHERE a + 0 >= 2",
            "SELECT COUNT(*),SUM(id) FROM sample WHERE a = 1 OR b = 2 OR id = 3",
        ] {
            // Arithmetic on a column retains the ordinary path.
            let expects_parallel = !statement.contains("a + 0");
            let reorder = statement.starts_with("SELECT label,category,SUM(price),SUM(quantity)");
            PARALLEL_AGGREGATE_REORDERED.with(|slot| slot.set(false));
            PARALLEL_AGGREGATE_FORCE_REORDER.with(|slot| slot.set(reorder));
            PARALLEL_AGGREGATE_PRODUCTIVE_THREADS.with(|slot| slot.set(0));
            PARALLEL_COUNT_THREADS.with(|slot| slot.set(0));
            PARALLEL_COUNT_COMPLETED_THREADS.with(|slot| slot.set(0));
            PARALLEL_COUNT_COMPLETE.with(|slot| slot.set(false));
            reset_stats();
            PARALLEL_AGGREGATE_ATTEMPTS.with(|slot| slot.borrow_mut().clear());
            let started = std::time::Instant::now();
            let parallel = sql(&mut session, statement);
            PARALLEL_AGGREGATE_FORCE_REORDER.with(|slot| slot.set(false));
            let productive = PARALLEL_AGGREGATE_PRODUCTIVE_THREADS.with(|slot| slot.get());
            let parallel_elapsed = started.elapsed();
            if statement.starts_with("SELECT a,b,COUNT(*),SUM(id)")
                && requested >= 2
                && std::thread::available_parallelism().unwrap().get() >= 2
            {
                PARALLEL_AGGREGATE_ATTEMPTS.with(|slot| {
                    let attempts = slot.borrow();
                    assert!(!attempts.is_empty());
                    for (spawned, exited, _) in attempts.iter() {
                        assert!(*spawned <= requested);
                        assert_eq!(spawned, exited);
                    }
                    assert!(attempts.last().unwrap().2.iter().any(|count| *count > 1));
                });
            }
            let threads = PARALLEL_COUNT_COMPLETED_THREADS.with(|slot| slot.get());
            let parallel_stats = snapshot_stats();
            let parallel_outcome = PARALLEL_OUTCOME.with(|slot| slot.get());
            PARALLEL_COUNT_TEST_LIMIT.with(|slot| slot.set(Some(1)));
            PARALLEL_COUNT_THREADS.with(|slot| slot.set(0));
            PARALLEL_COUNT_COMPLETED_THREADS.with(|slot| slot.set(0));
            PARALLEL_COUNT_COMPLETE.with(|slot| slot.set(false));
            reset_stats();
            let started = std::time::Instant::now();
            let serial = sql(&mut session, statement);
            let serial_elapsed = started.elapsed();
            if requested > 0 {
                assert_eq!(
                    PARALLEL_COUNT_THREADS.with(|slot| slot.get()),
                    usize::from(expects_parallel),
                    "single worker: {statement}"
                );
                assert_eq!(
                    PARALLEL_OUTCOME.with(|slot| slot.get()),
                    if expects_parallel { 5 } else { 0 },
                    "single worker outcome: {statement}"
                );
            }
            let guard = with_knobs(ExecutionKnobs {
                disable_batch_aggregate: true,
                ..Default::default()
            });
            PARALLEL_COUNT_THREADS.with(|slot| slot.set(0));
            PARALLEL_COUNT_COMPLETED_THREADS.with(|slot| slot.set(0));
            PARALLEL_COUNT_COMPLETE.with(|slot| slot.set(false));
            let started = std::time::Instant::now();
            let scalar = sql(&mut session, statement);
            let scalar_elapsed = started.elapsed();
            assert_eq!(
                PARALLEL_COUNT_THREADS.with(|slot| slot.get()),
                0,
                "guard: {statement}"
            );
            assert_eq!(
                PARALLEL_OUTCOME.with(|slot| slot.get()),
                0,
                "guard outcome: {statement}"
            );
            drop(guard);
            PARALLEL_COUNT_TEST_LIMIT.with(|slot| slot.set(None));
            assert_eq!(
                serde_json::to_vec(&parallel).unwrap(),
                serde_json::to_vec(&serial).unwrap(),
                "{statement}"
            );
            assert_eq!(
                serde_json::to_vec(&parallel).unwrap(),
                serde_json::to_vec(&scalar).unwrap(),
                "{statement}"
            );
            if statement.starts_with("SELECT a,b,COUNT(*),SUM(a)") {
                assert!(parallel.rows.iter().any(|row| row[0] == Cell::Null
                    && row[3] == Cell::Null
                    && row[4] == Cell::Null));
            }
            if expects_parallel
                && requested >= 2
                && std::thread::available_parallelism().unwrap().get() >= 2
            {
                if reorder {
                    assert!(PARALLEL_AGGREGATE_REORDERED.with(|slot| slot.get()));
                    assert!(
                        productive >= 2,
                        "only {productive} workers produced cold batches"
                    );
                }
                assert!(
                    threads >= 2,
                    "aggregate only used {threads} workers: {statement}; outcome={parallel_outcome}, stats={parallel_stats:?}"
                );
                assert_eq!(
                    parallel_outcome & 7,
                    5,
                    "parallel path did not complete: {statement}"
                );
                assert_eq!(parallel_stats.batch_agg_fallbacks, 0, "{statement}");
            } else if !expects_parallel {
                assert_eq!(threads, 0, "unexpected worker statistics: {statement}");
                assert_eq!(
                    parallel_outcome, 0,
                    "unexpected parallel outcome: {statement}"
                );
                eprintln!(
                    "sequential fallback batches={} fallbacks={}: {statement}",
                    parallel_stats.batch_agg_batches, parallel_stats.batch_agg_fallbacks
                );
            }
            eprintln!(
                "mixed aggregate actual_workers={threads} elapsed={parallel_elapsed:?} workers1={serial_elapsed:?} scalar={scalar_elapsed:?}: {statement}"
            );
        }
        // The first manually sealed block contributes -1. The next block's
        // maximum + 1 overflows locally, but its serial prefix is valid.
        PARALLEL_OUTCOME.with(|slot| slot.set(0));
        let prefix_result = sql(&mut session, "SELECT SUM(prefix_probe) FROM sample");
        let prefix_outcome = PARALLEL_OUTCOME.with(|slot| slot.get());
        let guard = with_knobs(ExecutionKnobs {
            disable_batch_aggregate: true,
            ..Default::default()
        });
        let prefix_scalar = sql(&mut session, "SELECT SUM(prefix_probe) FROM sample");
        drop(guard);
        assert_eq!(
            serde_json::to_vec(&prefix_result).unwrap(),
            serde_json::to_vec(&prefix_scalar).unwrap()
        );
        assert_eq!(prefix_result.rows[0][0], Cell::Decimal("9".repeat(38)));
        if requested >= 2 && std::thread::available_parallelism().unwrap().get() >= 2 {
            assert_eq!(prefix_outcome & 3, 3, "local decimal prefix did not retry");
        }
        if requested >= 4 && std::thread::available_parallelism().unwrap().get() >= 4 {
            let statement = "SELECT label,category,SUM(price),SUM(quantity),SUM(price * (1 - factor)),SUM(price * (1 - factor) * (1 + factor)),AVG(price),AVG(quantity),COUNT(*),COUNT(price) FROM sample GROUP BY label,category";
            PARALLEL_COUNT_TEST_LIMIT.with(|slot| slot.set(Some(4)));
            PARALLEL_AGGREGATE_TOTAL_BUDGET.with(|slot| slot.set(Some(200_000)));
            PARALLEL_COUNT_COMPLETED_THREADS.with(|slot| slot.set(0));
            let retried = sql(&mut session, statement);
            let outcome = PARALLEL_OUTCOME.with(|slot| slot.get());
            let completed = PARALLEL_COUNT_COMPLETED_THREADS.with(|slot| slot.get());
            PARALLEL_AGGREGATE_TOTAL_BUDGET.with(|slot| slot.set(None));
            PARALLEL_COUNT_TEST_LIMIT.with(|slot| slot.set(None));
            let guard = with_knobs(ExecutionKnobs {
                disable_batch_aggregate: true,
                ..Default::default()
            });
            let expected = sql(&mut session, statement);
            drop(guard);
            assert_eq!(
                serde_json::to_vec(&retried).unwrap(),
                serde_json::to_vec(&expected).unwrap()
            );
            assert_eq!(outcome & 23, 21, "4-to-2 retry did not complete: {outcome}");
            assert_eq!(completed, 2);
            eprintln!(
                "observed aggregate retry workers=4->2 outcome={outcome} completed_workers={completed}"
            );
        }
        // The same SQL is run through the normal entry and the forced original
        // row path, over sealed blocks plus the update/delete and hot insert above.
        let q6_shape = "SELECT SUM(price * factor) AS revenue FROM sample WHERE day_col >= DATE '1994-01-01' AND day_col < DATE '1994-01-01' + INTERVAL '1' YEAR AND factor BETWEEN 0.03 - 0.01 AND 0.03 + 0.01 AND quantity < 24";
        for statement in [
            q6_shape,
            "SELECT SUM(price * factor) AS revenue FROM sample WHERE day_col >= DATE '1994-01-02' AND day_col < DATE '1994-01-01' + INTERVAL '1' YEAR AND factor BETWEEN 0.03 - 0.01 AND 0.03 + 0.01 AND quantity < 24",
            "SELECT SUM(price * factor) AS revenue FROM sample WHERE day_col >= DATE '1993-01-01' AND day_col < DATE '1994-01-01' AND factor BETWEEN 0.03 - 0.01 AND 0.03 + 0.01 AND quantity < 24",
        ] {
            PARALLEL_AGGREGATE_PRODUCTIVE_THREADS.with(|slot| slot.set(0));
            let actual = sql(&mut session, statement);
            let outcome = PARALLEL_OUTCOME.with(|slot| slot.get());
            let productive = PARALLEL_AGGREGATE_PRODUCTIVE_THREADS.with(|slot| slot.get());
            let guard = with_knobs(ExecutionKnobs {
                disable_batch_aggregate: true,
                ..Default::default()
            });
            let expected = sql(&mut session, statement);
            drop(guard);
            assert_eq!(
                serde_json::to_vec(&actual).unwrap(),
                serde_json::to_vec(&expected).unwrap(),
                "{statement}"
            );
            if statement == q6_shape
                && requested >= 2
                && std::thread::available_parallelism().unwrap().get() >= 2
            {
                assert_eq!(outcome & 7, 5, "Q6-shaped scan did not complete");
                assert!(
                    productive >= 2,
                    "only {productive} workers produced cold batches"
                );
                eprintln!(
                    "Q6-shaped productive cold workers={productive}, outcome={outcome}, result={:?}",
                    actual.rows
                );
            }
        }
        PARALLEL_COUNT_BUDGET.with(|slot| slot.set(Some(1)));
        let budget_result = sql(&mut session, q6_shape);
        let budget_outcome = PARALLEL_OUTCOME.with(|slot| slot.get());
        PARALLEL_COUNT_BUDGET.with(|slot| slot.set(None));
        let guard = with_knobs(ExecutionKnobs {
            disable_batch_aggregate: true,
            ..Default::default()
        });
        let expected = sql(&mut session, q6_shape);
        drop(guard);
        assert_eq!(
            serde_json::to_vec(&budget_result).unwrap(),
            serde_json::to_vec(&expected).unwrap()
        );
        if requested >= 2 && std::thread::available_parallelism().unwrap().get() >= 2 {
            assert_eq!(budget_outcome & 11, 11);
            PARALLEL_COUNT_CANCEL.with(|slot| slot.set(true));
            let error = session.execute(q6_shape, &[], false).unwrap_err();
            PARALLEL_COUNT_CANCEL.with(|slot| slot.set(false));
            assert_eq!(error.code, 1317);
            session.cancel.store(false, Ordering::Release);
        }
        let error_sql = "SELECT SUM(price * factor) FROM sample WHERE day_col < DATE '1993-01-01' AND factor BETWEEN 1.00 AND (1 / 0)";
        let actual_error = session.execute(error_sql, &[], false).unwrap_err();
        let guard = with_knobs(ExecutionKnobs {
            disable_batch_aggregate: true,
            ..Default::default()
        });
        let expected_error = session.execute(error_sql, &[], false).unwrap_err();
        drop(guard);
        assert_eq!(
            (actual_error.code, actual_error.state, actual_error.message),
            (
                expected_error.code,
                expected_error.state,
                expected_error.message
            )
        );
        // Aligning a large value to this scale cannot fit i128; discard the
        // parallel attempt before retrying the ordinary path.
        let wide_scale = "SELECT COUNT(*), SUM(price * factor) FROM sample WHERE quantity > 0.0000000000000000000000000000000000001";
        let actual = sql(&mut session, wide_scale);
        let outcome = PARALLEL_OUTCOME.with(|slot| slot.get());
        let guard = with_knobs(ExecutionKnobs {
            disable_batch_aggregate: true,
            ..Default::default()
        });
        let expected = sql(&mut session, wide_scale);
        drop(guard);
        assert_eq!(
            serde_json::to_vec(&actual).unwrap(),
            serde_json::to_vec(&expected).unwrap()
        );
        if requested >= 2 && std::thread::available_parallelism().unwrap().get() >= 2 {
            assert_eq!(outcome & 3, 3, "wide scale did not retry sequentially");
        }
        // OR is not a block-pruning predicate. This isolates late materialization:
        // every block is visited, but payload objects are read only on a hit.
        let byte_baseline = "SELECT COUNT(*),SUM(id),SUM(price * factor) FROM sample";
        reset_stats();
        sql(&mut session, byte_baseline);
        let all_bytes = snapshot_stats().column_bytes_read;
        for statement in [
            "SELECT COUNT(*),SUM(id),SUM(price * factor) FROM sample WHERE a=99 OR b=99",
            "SELECT COUNT(*),SUM(id),SUM(price * factor) FROM sample WHERE a=99 OR id=7",
        ] {
            PARALLEL_COUNT_THREADS.with(|slot| slot.set(0));
            PARALLEL_COUNT_COMPLETED_THREADS.with(|slot| slot.set(0));
            PARALLEL_COUNT_COMPLETE.with(|slot| slot.set(false));
            reset_stats();
            let result = sql(&mut session, statement);
            let stats = snapshot_stats();
            assert_eq!(PARALLEL_OUTCOME.with(|slot| slot.get()) & 7, 5);
            assert_eq!(stats.blocks_pruned, 0);
            assert!(
                stats.column_bytes_read < all_bytes,
                "{} vs {}",
                stats.column_bytes_read,
                all_bytes
            );
            if requested >= 2 && std::thread::available_parallelism().unwrap().get() >= 2 {
                assert!(PARALLEL_COUNT_THREADS.with(|slot| slot.get()) >= 2);
            }
            eprintln!(
                "filtered bytes={} baseline={} count={:?}: {statement}",
                stats.column_bytes_read, all_bytes, result.rows[0][0]
            );
        }
        PARALLEL_COUNT_THREADS.with(|slot| slot.set(0));
        PARALLEL_COUNT_COMPLETED_THREADS.with(|slot| slot.set(0));
        PARALLEL_COUNT_COMPLETE.with(|slot| slot.set(false));
        reset_stats();
        let pruned = sql(
            &mut session,
            "SELECT COUNT(*),SUM(price * factor) FROM sample WHERE a=99",
        );
        let prune_stats = snapshot_stats();
        assert_eq!(pruned.rows[0][0], Cell::Int(0));
        assert_eq!(PARALLEL_OUTCOME.with(|slot| slot.get()) & 7, 5);
        assert!(prune_stats.blocks_pruned > 0);
        if requested >= 2 && std::thread::available_parallelism().unwrap().get() >= 2 {
            assert!(PARALLEL_COUNT_THREADS.with(|slot| slot.get()) >= 2);
        }
        let filtered_budget = "SELECT COUNT(*),SUM(price * factor) FROM sample WHERE a >= 2";
        PARALLEL_COUNT_BUDGET.with(|slot| slot.set(Some(1)));
        reset_stats();
        let budget_result = sql(&mut session, filtered_budget);
        let budget_outcome = PARALLEL_OUTCOME.with(|slot| slot.get());
        PARALLEL_COUNT_BUDGET.with(|slot| slot.set(None));
        let guard = with_knobs(ExecutionKnobs {
            disable_batch_aggregate: true,
            ..Default::default()
        });
        let budget_scalar = sql(&mut session, filtered_budget);
        drop(guard);
        assert_eq!(
            serde_json::to_vec(&budget_result).unwrap(),
            serde_json::to_vec(&budget_scalar).unwrap()
        );
        if requested >= 2 && std::thread::available_parallelism().unwrap().get() >= 2 {
            assert_eq!(
                budget_outcome & 11,
                11,
                "scan budget did not trigger fallback"
            );
        }
        let mixed = "SELECT label,category,COUNT(*),SUM(id),AVG(price),SUM(price * (1 - factor)) FROM sample WHERE a >= 2 GROUP BY label,category";
        PARALLEL_COUNT_THREADS.with(|slot| slot.set(0));
        PARALLEL_COUNT_COMPLETED_THREADS.with(|slot| slot.set(0));
        PARALLEL_COUNT_COMPLETE.with(|slot| slot.set(false));
        PARALLEL_GROUP_BUDGET.with(|slot| slot.set(Some(1)));
        reset_stats();
        let fallback = sql(&mut session, mixed);
        let fallback_outcome = PARALLEL_OUTCOME.with(|slot| slot.get());
        PARALLEL_GROUP_BUDGET.with(|slot| slot.set(None));
        let guard = with_knobs(ExecutionKnobs {
            disable_batch_aggregate: true,
            ..Default::default()
        });
        let expected = sql(&mut session, mixed);
        drop(guard);
        assert_eq!(
            serde_json::to_vec(&fallback).unwrap(),
            serde_json::to_vec(&expected).unwrap()
        );
        if requested >= 2 && std::thread::available_parallelism().unwrap().get() >= 2 {
            assert!(PARALLEL_COUNT_THREADS.with(|slot| slot.get()) > 0);
            assert_eq!(
                fallback_outcome & 19,
                19,
                "group budget did not trigger fallback"
            );
            PARALLEL_COUNT_CANCEL.with(|slot| slot.set(true));
            let error = session.execute(mixed, &[], false).unwrap_err();
            PARALLEL_COUNT_CANCEL.with(|slot| slot.set(false));
            assert_eq!(error.code, 1317);
            session.cancel.store(false, Ordering::Release);
        }
        PARALLEL_COUNT_THREADS.with(|slot| slot.set(0));
        PARALLEL_COUNT_COMPLETED_THREADS.with(|slot| slot.set(0));
        PARALLEL_COUNT_COMPLETE.with(|slot| slot.set(false));
        reset_stats();
        PARALLEL_GROUP_BUDGET.with(|slot| slot.set(Some(1)));
        let fallback = sql(
            &mut session,
            "SELECT a,b,COUNT(*),COUNT(price) FROM sample GROUP BY a,b",
        )
        .rows;
        PARALLEL_GROUP_BUDGET.with(|slot| slot.set(None));
        if requested >= 2 && std::thread::available_parallelism().unwrap().get() >= 2 {
            assert!(PARALLEL_COUNT_THREADS.with(|slot| slot.get()) > 0);
            assert_eq!(
                PARALLEL_OUTCOME.with(|slot| slot.get()) & 19,
                19,
                "group budget did not trigger fallback"
            );
        }
        let guard = with_knobs(ExecutionKnobs {
            disable_batch_aggregate: true,
            ..Default::default()
        });
        let scalar = sql(
            &mut session,
            "SELECT a,b,COUNT(*),COUNT(price) FROM sample GROUP BY a,b",
        )
        .rows;
        drop(guard);
        assert_eq!(fallback, scalar);
        if requested >= 2 && std::thread::available_parallelism().unwrap().get() >= 2 {
            PARALLEL_COUNT_CANCEL.with(|slot| slot.set(true));
            let error = session
                .execute("SELECT a,b,COUNT(*) FROM sample GROUP BY a,b", &[], false)
                .unwrap_err();
            PARALLEL_COUNT_CANCEL.with(|slot| slot.set(false));
            assert_eq!(error.code, 1317);
            session.cancel.store(false, Ordering::Release);
        }
        PARALLEL_COUNT_THREADS.with(|slot| slot.set(0));
        PARALLEL_COUNT_COMPLETED_THREADS.with(|slot| slot.set(0));
        PARALLEL_COUNT_COMPLETE.with(|slot| slot.set(false));
        let guard = with_knobs(ExecutionKnobs {
            disable_block_pruning: true,
            ..Default::default()
        });
        let guarded = sql(
            &mut session,
            "SELECT a,b,COUNT(*),COUNT(price) FROM sample GROUP BY a,b",
        )
        .rows;
        drop(guard);
        assert_eq!(guarded, scalar);
        assert_eq!(PARALLEL_COUNT_THREADS.with(|slot| slot.get()), 0);
        for statement in [
            "SELECT a,b,COUNT(*) FROM sample WHERE id+0 > 0 GROUP BY a,b",
            "SELECT COUNT(*) FROM sample WHERE a >= 2 AND (SELECT 1)=1",
            "SELECT a,b,COUNT(DISTINCT id) FROM sample GROUP BY a,b",
            "SELECT price,COUNT(*) FROM sample GROUP BY price",
        ] {
            PARALLEL_COUNT_THREADS.with(|slot| slot.set(0));
            PARALLEL_COUNT_COMPLETED_THREADS.with(|slot| slot.set(0));
            PARALLEL_COUNT_COMPLETE.with(|slot| slot.set(false));
            sql(&mut session, statement);
            assert_eq!(
                PARALLEL_COUNT_THREADS.with(|slot| slot.get()),
                0,
                "{statement}"
            );
        }

        sql(&mut session, "BEGIN");
        sql(&mut session, "UPDATE sample SET a=NULL WHERE id=10");
        sql(&mut session, "DELETE FROM sample WHERE id=12");
        PARALLEL_COUNT_THREADS.with(|slot| slot.set(0));
        PARALLEL_COUNT_COMPLETED_THREADS.with(|slot| slot.set(0));
        PARALLEL_COUNT_COMPLETE.with(|slot| slot.set(false));
        let private_counts = sql(
            &mut session,
            "SELECT COUNT(*), COUNT(a), COUNT(price) FROM sample",
        )
        .rows;
        assert_eq!(PARALLEL_COUNT_THREADS.with(|slot| slot.get()), 0);
        let guard = with_knobs(ExecutionKnobs {
            disable_batch_aggregate: true,
            ..Default::default()
        });
        let private_scalar = sql(
            &mut session,
            "SELECT COUNT(*), COUNT(a), COUNT(price) FROM sample",
        )
        .rows;
        drop(guard);
        assert_eq!(private_counts, private_scalar);
        assert_eq!(private_counts[0][0], Cell::Int(59_999));
        PARALLEL_COUNT_THREADS.with(|slot| slot.set(0));
        PARALLEL_COUNT_COMPLETED_THREADS.with(|slot| slot.set(0));
        PARALLEL_COUNT_COMPLETE.with(|slot| slot.set(false));
        let private_filtered_sql = "SELECT COUNT(*),SUM(price * factor) FROM sample WHERE a >= 2";
        let private_filtered = sql(&mut session, private_filtered_sql);
        assert_eq!(PARALLEL_COUNT_THREADS.with(|slot| slot.get()), 0);
        let guard = with_knobs(ExecutionKnobs {
            disable_batch_aggregate: true,
            ..Default::default()
        });
        let private_filtered_scalar = sql(&mut session, private_filtered_sql);
        drop(guard);
        assert_eq!(
            serde_json::to_vec(&private_filtered).unwrap(),
            serde_json::to_vec(&private_filtered_scalar).unwrap()
        );
        PARALLEL_COUNT_THREADS.with(|slot| slot.set(0));
        let private_q6 = sql(&mut session, q6_shape);
        assert_eq!(PARALLEL_COUNT_THREADS.with(|slot| slot.get()), 0);
        let guard = with_knobs(ExecutionKnobs {
            disable_batch_aggregate: true,
            ..Default::default()
        });
        let private_q6_scalar = sql(&mut session, q6_shape);
        drop(guard);
        assert_eq!(
            serde_json::to_vec(&private_q6).unwrap(),
            serde_json::to_vec(&private_q6_scalar).unwrap()
        );
        sql(&mut session, "ROLLBACK");
        let statements = [
            "SELECT COUNT(*), COUNT(a), SUM(id), AVG(id), MIN(id), MAX(id), SUM(price * factor), AVG(price) FROM sample",
            "SELECT a,b,COUNT(*),COUNT(price),SUM(id),MIN(price),MAX(price),SUM(price * factor),AVG(price) FROM sample GROUP BY a,b ORDER BY a,b",
        ];
        for statement in statements {
            reset_stats();
            let started = std::time::Instant::now();
            let actual = sql(&mut session, statement).rows;
            let batch_elapsed = started.elapsed();
            let stats = snapshot_stats();
            assert!(stats.blocks_total >= 32);
            assert!(stats.batch_agg_batches > 0);
            if statement == statements[0] {
                assert_eq!(actual[0][0], Cell::Int(60_000));
                assert_eq!(actual[0][2], Cell::Int(1_800_029_989));
            }
            let guard = with_knobs(ExecutionKnobs {
                disable_batch_aggregate: true,
                ..Default::default()
            });
            let started = std::time::Instant::now();
            let expected = sql(&mut session, statement).rows;
            let scalar_elapsed = started.elapsed();
            drop(guard);
            assert_eq!(
                serde_json::to_vec(&actual).unwrap(),
                serde_json::to_vec(&expected).unwrap(),
                "{statement}"
            );
            eprintln!(
                "cold SQL blocks={cold_blocks} manual_seals={blocks} batch={batch_elapsed:?} scalar={scalar_elapsed:?}: {statement}"
            );
        }
        let overflow_sql = "SELECT SUM(id + 9223372036854775807) FROM sample";
        let actual = session.execute(overflow_sql, &[], false).unwrap_err();
        let guard = with_knobs(ExecutionKnobs {
            disable_batch_aggregate: true,
            ..Default::default()
        });
        let expected = session.execute(overflow_sql, &[], false).unwrap_err();
        drop(guard);
        assert_eq!((actual.code, actual.state), (expected.code, expected.state));
        sql(
            &mut session,
            "UPDATE sample SET a=9223372036854775807 WHERE id=10",
        );
        for overflow_parallel_sql in [
            "SELECT COUNT(*),SUM(a),AVG(a) FROM sample",
            "SELECT COUNT(*),SUM(a),AVG(a) FROM sample WHERE a >= 0",
        ] {
            PARALLEL_COUNT_THREADS.with(|slot| slot.set(0));
            PARALLEL_COUNT_COMPLETED_THREADS.with(|slot| slot.set(0));
            PARALLEL_COUNT_COMPLETE.with(|slot| slot.set(false));
            reset_stats();
            PARALLEL_OUTCOME.with(|slot| slot.set(0));
            let parallel_error = session
                .execute(overflow_parallel_sql, &[], false)
                .unwrap_err();
            let overflow_outcome = PARALLEL_OUTCOME.with(|slot| slot.get());
            let guard = with_knobs(ExecutionKnobs {
                disable_batch_aggregate: true,
                ..Default::default()
            });
            let scalar_error = session
                .execute(overflow_parallel_sql, &[], false)
                .unwrap_err();
            drop(guard);
            assert_eq!(
                (
                    parallel_error.code,
                    &parallel_error.state,
                    &parallel_error.message
                ),
                (
                    scalar_error.code,
                    &scalar_error.state,
                    &scalar_error.message
                )
            );
            if requested >= 2 && std::thread::available_parallelism().unwrap().get() >= 2 {
                assert!(PARALLEL_COUNT_THREADS.with(|slot| slot.get()) >= 2);
                assert_eq!(
                    overflow_outcome & 3,
                    3,
                    "overflow did not retry sequentially"
                );
            }
        }
        session.cancel.store(true, Ordering::Release);
        let error = session.execute(statements[0], &[], false).unwrap_err();
        assert_eq!(error.code, 1317);
        session.cancel.store(false, Ordering::Release);
        PARALLEL_COUNT_TEST_ENABLED.with(|slot| slot.set(false));
        drop(session);
        drop(engine);
        std::fs::remove_dir_all(path).unwrap();
    }

    #[test]
    fn sql_aggregate_pushes_safe_filter_into_cold_scan() {
        use crate::engine::Engine;
        use crate::exec_guard::{ExecutionKnobs, reset_stats, snapshot_stats, with_knobs};
        use crate::storage::View;
        use crate::storage::column_layout::{SealBudget, try_auto_seal_table};

        let path = std::env::temp_dir().join(format!(
            "mors-sql-late-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let engine = Engine::open_column_candidate(&path).unwrap();
        engine.stop_column_maintenance_for_test();
        let mut session = engine.session();
        let sql = |session: &mut crate::engine::Session, statement: &str| {
            session
                .execute(statement, &[], false)
                .unwrap_or_else(|error| panic!("{statement}: {error:?}"))
        };
        sql(
            &mut session,
            "CREATE TABLE sample(a INT, b INT, disc INT, wide_val INT)",
        );
        sql(
            &mut session,
            "CREATE TABLE decimal_sample(day_col DATE, disc DECIMAL(8,2), flag INT, wide_val DECIMAL(15,2))",
        );
        for start in (0..1024).step_by(128) {
            let values = (start..start + 128)
                .map(|i| {
                    let b = if i == 100 { "NULL" } else { "1" };
                    format!("({i},{b},1,{})", i * 13)
                })
                .collect::<Vec<_>>()
                .join(",");
            sql(&mut session, &format!("INSERT INTO sample VALUES {values}"));
            let decimal_values = (start..start + 128)
                .map(|i| format!("('2020-01-01',1.00,{i},{}.00)", i * 13))
                .collect::<Vec<_>>()
                .join(",");
            sql(
                &mut session,
                &format!("INSERT INTO decimal_sample VALUES {decimal_values}"),
            );
        }
        drop(session);
        let db = engine.test_db();
        let snapshot = db.begin_read().unwrap();
        let schemas = {
            let view = View::Read(&snapshot, 0, None);
            let _access = view.column_access();
            ["default.sample", "default.decimal_sample"].map(|name| view.schema(name).unwrap())
        };
        drop(snapshot);
        for schema in &schemas {
            let mut blocks = 0;
            loop {
                match try_auto_seal_table(
                    db,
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
                .unwrap()
                {
                    Some(mvcc::CommitOutcome::Committed(_)) => blocks += 1,
                    None => break,
                    Some(
                        mvcc::CommitOutcome::Rejected(error) | mvcc::CommitOutcome::Unknown(error),
                    ) => {
                        panic!("seal failed: {error}")
                    }
                }
            }
            assert!(blocks >= 4);
        }
        let mut session = engine.session();
        for wanted in [9999, 7] {
            let statement = format!(
                "SELECT SUM(wide_val * disc) FROM sample WHERE a={wanted} AND b=1 AND disc=1"
            );
            let knobs = ExecutionKnobs {
                disable_block_pruning: true,
                ..Default::default()
            };
            let guard = with_knobs(knobs);
            reset_stats();
            let actual = sql(&mut session, &statement).rows;
            let filtered = snapshot_stats();
            drop(guard);
            let guard = with_knobs(ExecutionKnobs {
                disable_batch_aggregate: true,
                ..knobs
            });
            reset_stats();
            // The equivalent arithmetic term keeps this reference outside the
            // early-filter classifier and forces all projected columns to load.
            let expected = sql(&mut session, &format!("{statement} AND a+0>=0")).rows;
            let baseline = snapshot_stats();
            drop(guard);
            assert_eq!(actual, expected);
            assert_eq!(
                actual,
                vec![vec![if wanted == 7 {
                    Cell::Int(91)
                } else {
                    Cell::Null
                }]]
            );
            assert!(filtered.blocks_total >= 4);
            assert!(
                filtered.column_bytes_read < baseline.column_bytes_read,
                "wanted={wanted} filtered={} baseline={}",
                filtered.column_bytes_read,
                baseline.column_bytes_read
            );
            eprintln!(
                "late SQL wanted={wanted} blocks={} filtered_bytes={} baseline_bytes={}",
                filtered.blocks_total, filtered.column_bytes_read, baseline.column_bytes_read
            );
            let statement =
                format!("SELECT wide_val FROM sample WHERE a={wanted} AND b=1 AND disc=1");
            let guard = with_knobs(knobs);
            reset_stats();
            let actual = sql(&mut session, &statement).rows;
            let filtered = snapshot_stats();
            reset_stats();
            let expected = sql(&mut session, &format!("{statement} AND a+0>=0")).rows;
            let baseline = snapshot_stats();
            drop(guard);
            assert_eq!(actual, expected);
            assert!(filtered.column_bytes_read < baseline.column_bytes_read);
            eprintln!(
                "late SQL rows wanted={wanted} filtered_bytes={} baseline_bytes={}",
                filtered.column_bytes_read, baseline.column_bytes_read
            );
            let statement = format!(
                "SELECT wide_val, (SELECT 1) FROM sample WHERE a={wanted} AND b=1 AND disc=1"
            );
            let guard = with_knobs(knobs);
            reset_stats();
            let actual = sql(&mut session, &statement).rows;
            let with_subquery = snapshot_stats();
            reset_stats();
            let expected = sql(&mut session, &format!("{statement} AND a+0>=0")).rows;
            let baseline = snapshot_stats();
            drop(guard);
            assert_eq!(actual, expected);
            assert_eq!(with_subquery.column_bytes_read, baseline.column_bytes_read);
        }
        for wanted in [9999, 7] {
            let statement = format!(
                "SELECT SUM(wide_val * disc) FROM decimal_sample WHERE day_col=DATE '2020-01-01' AND disc=1.00 AND flag={wanted}"
            );
            let knobs = ExecutionKnobs {
                disable_block_pruning: true,
                ..Default::default()
            };
            let guard = with_knobs(knobs);
            reset_stats();
            let actual = sql(&mut session, &statement).rows;
            let filtered = snapshot_stats();
            drop(guard);
            let guard = with_knobs(ExecutionKnobs {
                disable_batch_aggregate: true,
                ..knobs
            });
            reset_stats();
            let expected = sql(&mut session, &format!("{statement} AND flag+0>=0")).rows;
            let baseline = snapshot_stats();
            drop(guard);
            assert_eq!(actual, expected);
            assert!(
                filtered.column_bytes_read < baseline.column_bytes_read,
                "decimal wanted={wanted} filtered={} baseline={}",
                filtered.column_bytes_read,
                baseline.column_bytes_read
            );
            eprintln!(
                "late SQL decimal wanted={wanted} filtered_bytes={} baseline_bytes={}",
                filtered.column_bytes_read, baseline.column_bytes_read
            );
        }
        sql(&mut session, "INSERT INTO sample VALUES (9999,1,1,123)");
        let statement = "SELECT SUM(wide_val * disc) FROM sample WHERE a=9999 AND b=1 AND disc=1";
        assert_eq!(
            sql(&mut session, statement).rows,
            vec![vec![Cell::Int(123)]]
        );
        sql(&mut session, "BEGIN");
        sql(&mut session, "UPDATE sample SET a=9999 WHERE a=7");
        assert_eq!(
            sql(&mut session, statement).rows,
            vec![vec![Cell::Int(214)]]
        );
        sql(&mut session, "DELETE FROM sample WHERE a=9999");
        assert_eq!(sql(&mut session, statement).rows, vec![vec![Cell::Null]]);
        sql(&mut session, "ROLLBACK");
        assert_eq!(
            sql(&mut session, statement).rows,
            vec![vec![Cell::Int(123)]]
        );
        drop(session);
        drop(engine);
        std::fs::remove_dir_all(path).unwrap();
    }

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
        assert!(lineitem_bytes > 128 * 1024);
        let root = snapshot.column_object_root().unwrap();
        let total: u64 = std::fs::read_dir(root)
            .unwrap()
            .map(|e| e.unwrap().metadata().unwrap().len())
            .sum();
        assert!(total >= lineitem_bytes);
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
            // A callback can stop a scan while the next oversized row is pending.
            for private_mode in [false, true] {
                for cancel_mode in [false, true] {
                    let cancel = AtomicBool::new(false);
                    let stop = AtomicBool::new(false);
                    let small = vec![Cell::Int(1), Cell::Int(10)];
                    let large = vec![Cell::Text("x".repeat(4096)), Cell::Int(20)];
                    let mut bounded_inputs = ScanInputs::default();
                    let mut private_rows = Vec::new();
                    if private_mode {
                        private_rows.push(PrivateRow {
                            row_id: 100,
                            begin_seq: None,
                            row: Some(small),
                        });
                        private_rows.push(PrivateRow {
                            row_id: 101,
                            begin_seq: None,
                            row: Some(large),
                        });
                    } else {
                        bounded_inputs.deltas.push(DeltaRow {
                            row_id: 100,
                            begin_seq: a,
                            row: Some(small),
                        });
                        bounded_inputs.deltas.push(DeltaRow {
                            row_id: 101,
                            begin_seq: a,
                            row: Some(large),
                        });
                    }
                    let mut emits = 0;
                    let mut wide_calls = 0;
                    let result = scan_rows_impl(
                        &view,
                        1,
                        2,
                        ScanRowsRequest {
                            scan: ScanRequest {
                                schema: &schema,
                                projection: &[true, true],
                                predicate_columns: &[false, false],
                                inputs: &bounded_inputs,
                                budget: 1_000_000,
                                cancel: &cancel,
                            },
                            private: &private_rows,
                            target: None,
                        },
                        |_| Ok(false),
                        |_| Ok(true),
                        |_, _| {
                            emits += 1;
                            if cancel_mode {
                                cancel.store(true, std::sync::atomic::Ordering::Release);
                            } else {
                                stop.store(true, std::sync::atomic::Ordering::Release);
                            }
                            Ok(true)
                        },
                        None,
                        None,
                        Some(&stop),
                        None,
                        None,
                        Some((512, &mut |_, _| {
                            wide_calls += 1;
                            Ok(true)
                        })),
                        None,
                    );
                    if cancel_mode {
                        assert_eq!(result.unwrap_err().code, 1317);
                    } else {
                        assert!(result.is_ok());
                    }
                    assert_eq!(emits, 1);
                    assert_eq!(wide_calls, 0);
                }
            }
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
            let cold = catalog::catalog_snapshot(sealed.snapshot(), 1, 2)
                .unwrap()
                .block_by_id(10)
                .unwrap();
            let first = cold
                .columns
                .iter()
                .find(|column| column.column_id == crate::storage::column_format::ROW_ID_COLUMN)
                .unwrap();
            let scratch = cold.rows as usize
                * (std::mem::size_of::<BaseVersion>()
                    + 2 * std::mem::size_of::<u32>()
                    + std::mem::size_of::<RowIdentity>());
            let error = run(&sealed, &[], None, 1, scratch + first.bytes as usize - 1).unwrap_err();
            assert_eq!(error.code, 1037);
            assert_eq!(error.message, "column scan budget exceeded");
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

#[cfg(test)]
mod join_diag_tests {
    use crate::engine::Engine;
    use crate::exec_guard::{ExecutionKnobs, with_knobs};
    use crate::join::BATCH_PROBE_TRACE;
    use std::process::Command;

    #[test]
    fn join_diag_subprocess() {
        if let Some(batch) = std::env::var_os("MORS_JOIN_DIAG_TEST_CHILD") {
            let batch = batch == "batch";
            let _guard = with_knobs(ExecutionKnobs {
                disable_batch_probe: !batch,
                disable_runtime_filter: true,
                ..ExecutionKnobs::default()
            });
            let path = std::env::temp_dir().join(format!("mors-join-diag-{}", std::process::id()));
            let engine = Engine::open(&path).unwrap();
            let mut session = engine.session();
            for sql in [
                "CREATE TABLE diag_a(k INT, v INT)",
                "CREATE TABLE diag_b(k INT, v INT)",
                "INSERT INTO diag_a VALUES (1,1),(1,0),(2,1),(7,1)",
                "INSERT INTO diag_b VALUES (1,1),(1,1),(3,1)",
            ] {
                session.execute(sql, &[], false).unwrap();
            }
            BATCH_PROBE_TRACE.with(|trace| *trace.borrow_mut() = (0, 0, 0));
            for mode in ["INNER", "LEFT", "RIGHT", "FULL"] {
                let sql = format!(
                    "SELECT a.k,a.v,b.k,b.v FROM diag_a a {mode} JOIN diag_b b ON a.k=b.k AND a.v>=b.v ORDER BY a.k,a.v,b.k,b.v"
                );
                let rows = session.execute(&sql, &[], false).unwrap().rows;
                println!("\nRESULT={}", serde_json::to_string(&rows).unwrap());
            }
            let rows = session
                .execute(
                    "SELECT a.k,a.v,b.k,b.v FROM diag_a a LEFT JOIN diag_b b ON a.k=b.k AND a.v>=b.v LIMIT 1",
                    &[],
                    false,
                )
                .unwrap()
                .rows;
            assert_eq!(rows.len(), 1);
            println!("\nRESULT={}", serde_json::to_string(&rows).unwrap());
            let trace = BATCH_PROBE_TRACE.with(|trace| *trace.borrow());
            if batch {
                assert!(trace.0 > 0, "batch probe was not reached");
            } else {
                assert_eq!(trace.0, 0);
            }
            return;
        }

        let run = |enabled: bool, batch: bool| {
            let mut command = Command::new(std::env::current_exe().unwrap());
            command
                .args([
                    "--exact",
                    "storage::column_engine_read::join_diag_tests::join_diag_subprocess",
                    "--nocapture",
                ])
                .env(
                    "MORS_JOIN_DIAG_TEST_CHILD",
                    if batch { "batch" } else { "row" },
                )
                .env_remove("MORS_JOIN_DIAG")
                .env_remove("MORS_BATCH_OPERATOR_TRACE");
            if enabled {
                command.env("MORS_JOIN_DIAG", "1");
            }
            let output = command.output().unwrap();
            assert!(
                output.status.success(),
                "child failed: {}",
                String::from_utf8_lossy(&output.stderr)
            );
            let stdout = String::from_utf8(output.stdout).unwrap();
            let rows: Vec<_> = stdout
                .lines()
                .filter(|line| line.starts_with("RESULT="))
                .map(str::to_owned)
                .collect();
            assert_eq!(rows.len(), 5, "{stdout}");
            let stderr = String::from_utf8(output.stderr).unwrap();
            let diagnostics: Vec<serde_json::Value> = stderr
                .lines()
                .filter(|line| line.starts_with('{'))
                .map(|line| serde_json::from_str(line).unwrap())
                .collect();
            (rows, diagnostics)
        };
        let (reference, off) = run(false, false);
        assert!(off.is_empty());
        let (row_results, row_events) = run(true, false);
        let (batch_results, batch_events) = run(true, true);
        assert_eq!(reference, row_results);
        assert_eq!(reference, batch_results);
        let probes = |events: &[serde_json::Value]| {
            let admissions: Vec<_> = events
                .iter()
                .filter(|d| d["event"] == "join_side_admission")
                .collect();
            let attempts: Vec<_> = events
                .iter()
                .filter(|d| d["event"] == "join_build_attempt")
                .collect();
            let probes: Vec<_> = events.iter().filter(|d| d.get("mode").is_some()).collect();
            assert_eq!(
                (admissions.len(), attempts.len(), probes.len()),
                (5, 5, 5),
                "{events:?}"
            );
            for (index, group) in events.chunks(3).enumerate() {
                assert_eq!(group.len(), 3, "{events:?}");
                let side = ["right", "right", "left", "right", "right"][index];
                assert_eq!(group[0]["event"], "join_side_admission");
                assert_eq!(group[0]["node"], serde_json::json!([0, 2]));
                assert_eq!(group[0]["initial_side"], side);
                assert_eq!(group[1]["event"], "join_build_attempt");
                assert_eq!(group[1]["node"], group[0]["node"]);
                assert_eq!(group[1]["attempt"], 1);
                assert_eq!(group[1]["side"], side);
                assert_eq!(group[1]["carrier"], "rows");
                assert_eq!(
                    group[2]["mode"],
                    ["inner", "left", "right", "full", "left"][index]
                );
            }
            probes.into_iter().cloned().collect::<Vec<_>>()
        };
        let row = probes(&row_events);
        let batch = probes(&batch_events);
        for diagnostics in [&row, &batch] {
            for (index, diag) in diagnostics[..4].iter().enumerate() {
                assert_eq!(diag.as_object().unwrap().len(), 10);
                assert_eq!(diag["mode"], ["inner", "left", "right", "full"][index]);
                assert_eq!(diag["spilled"], false);
                assert_eq!(diag["rf_enabled"], false);
                assert!(diag["row_materialize_ms"].as_f64().unwrap() >= 0.0);
                assert!(diag["total_probe_ms"].as_f64().unwrap() >= 0.0);
                assert_eq!(
                    diag["probe_rows_matched"],
                    if index == 2 { 2 } else { 1 },
                    "{diag}"
                );
                assert_eq!(diag["probe_rows_in"], if index == 2 { 3 } else { 4 });
                assert_eq!(diag["build_rows"], if index == 2 { 4 } else { 3 });
            }
        }
        // The row path stops as soon as LIMIT consumes one output. A stored
        // batch may have already looked up more rows before emitting that row.
        assert_eq!(row[4]["mode"], "left");
        assert_eq!(row[4]["probe_rows_in"], 1);
        assert_eq!(row[4]["probe_rows_matched"], 1);
        assert_eq!(batch[4]["used_batch_probe"], true);
        assert_eq!(batch[4]["probe_rows_in"], 4);
        assert_eq!(batch[4]["probe_rows_matched"], 1);
        assert!(
            row.iter()
                .all(|d| d["probe_batches"] == 0 && d["used_batch_probe"] == false)
        );
        assert!(
            batch
                .iter()
                .any(|d| d["probe_batches"].as_u64().unwrap() > 0 && d["used_batch_probe"] == true)
        );
    }

    #[test]
    fn join_diag_existing_batch_paths() {
        let output = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "join::runtime_filter_tests::signed_batch_probe_materializes_only_hits_and_falls_back", "--nocapture"])
            .env("MORS_JOIN_DIAG", "1")
            .env_remove("MORS_BATCH_OPERATOR_TRACE")
            .output().unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let stderr = String::from_utf8(output.stderr).unwrap();
        let diagnostics: Vec<serde_json::Value> = stderr
            .lines()
            .filter(|line| line.starts_with('{'))
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        // The referenced test asserts the stored scan, intermediate batch,
        // fallback, outer join and duplicate-key result paths were reached.
        assert!(diagnostics.iter().any(|d| d["probe_rows_in"] == 2501
            && d["probe_rows_matched"] == 1
            && d["used_batch_probe"] == true));
        assert!(diagnostics.iter().any(|d| d["build_rows"] == 4
            && d["probe_rows_in"] == 3
            && d["probe_rows_matched"] == 3
            && d["probe_batches"] == 1
            && d["used_batch_probe"] == true));
    }
}
