//! Consume borrowed result chunks synchronously. Only completed bytes escape execution.
use super::*;
use mors_kernel::engine::{
    ChunkAction, ColumnChunkView, ColumnResultSink, Result as KernelResult, TemporaryFile,
    format_date_days, format_fixed_decimal,
};
use std::collections::VecDeque;
use std::sync::atomic::{AtomicUsize, Ordering};

const MAX_PENDING_TYPED_BYTES: usize = 128 * 1024 * 1024;
static PENDING_TYPED_BYTES: AtomicUsize = AtomicUsize::new(0);

#[cfg(test)]
pub(crate) fn pending_typed_bytes() -> usize {
    PENDING_TYPED_BYTES.load(Ordering::Acquire)
}

#[cfg(test)]
pub(crate) fn reserve_pending_typed_bytes_for_test(bytes: usize) -> PendingBytesGuard {
    let mut guard = PendingBytesGuard::default();
    guard.try_reserve(bytes).unwrap();
    guard
}

#[derive(Default)]
pub(crate) struct PendingBytesGuard {
    bytes: usize,
}

impl PendingBytesGuard {
    pub(crate) fn try_reserve(&mut self, add: usize) -> KernelResult<()> {
        if add == 0 {
            return Ok(());
        }
        PENDING_TYPED_BYTES
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |used| {
                used.checked_add(add)
                    .filter(|next| *next <= MAX_PENDING_TYPED_BYTES)
            })
            .map_err(|_| Error::new(1037, "HY001", "typed result buffer limit exceeded"))?;
        self.bytes = self.bytes.saturating_add(add);
        Ok(())
    }

    pub(crate) fn release(&mut self, sub: usize) {
        let drop_bytes = sub.min(self.bytes);
        if drop_bytes > 0 {
            PENDING_TYPED_BYTES.fetch_sub(drop_bytes, Ordering::AcqRel);
            self.bytes -= drop_bytes;
        }
    }

    fn release_all(&mut self) {
        let drop_bytes = self.bytes;
        if drop_bytes > 0 {
            PENDING_TYPED_BYTES.fetch_sub(drop_bytes, Ordering::AcqRel);
            self.bytes = 0;
        }
    }
}

impl Drop for PendingBytesGuard {
    fn drop(&mut self) {
        self.release_all();
    }
}

// Formatted values live in reusable column scratch, all other slices borrow the chunk.
enum RowCell<'a> {
    Null,
    Formatted,
    Payload(CellPayload<'a>),
}
struct ColumnAccum {
    kind: u8,
    dim: usize,
    bitmap: Vec<u8>,
    offsets: Vec<u32>,
    data: Vec<u8>,
}
impl ColumnAccum {
    fn new(kind: u8, dim: usize) -> Self {
        Self {
            kind,
            dim,
            bitmap: Vec::new(),
            offsets: if variable(kind) { vec![0] } else { Vec::new() },
            data: Vec::new(),
        }
    }
    fn append(&mut self, row: usize, value: Option<CellPayload<'_>>) -> KernelResult<()> {
        if row.is_multiple_of(8) {
            self.bitmap.push(0)
        }
        if let Some(payload) = value {
            payload.append_to(&mut self.data)?
        } else {
            self.bitmap[row / 8] |= 1 << (row % 8)
        }
        if variable(self.kind) {
            self.offsets.push(self.data.len() as u32)
        }
        Ok(())
    }
    fn seal(&mut self, out: &mut Vec<u8>) {
        out.push(self.kind);
        out.extend_from_slice(&(self.dim as u32).to_le_bytes());
        out.extend_from_slice(&(self.bitmap.len() as u32).to_le_bytes());
        out.extend_from_slice(&self.bitmap);
        out.extend_from_slice(&(self.data.len() as u64).to_le_bytes());
        for x in &self.offsets {
            out.extend_from_slice(&x.to_le_bytes())
        }
        out.extend_from_slice(&self.data);
        self.bitmap.clear();
        self.offsets.truncate(1);
        self.data.clear();
    }
}

#[derive(Default)]
pub(crate) struct TypedBatchSink {
    adaptive: bool,
    active: bool,
    fell_back: bool,
    columns: Vec<Column>,
    schema_frame: Vec<u8>,
    vars: usize,
    batch: Vec<ColumnAccum>,
    batch_rows: usize,
    total: usize,
    finished: VecDeque<Vec<u8>>,
    pending_bytes: PendingBytesGuard,
    pending_limit_exceeded: bool,
    spill: Option<TemporaryFile>,
    spilled_batches: usize,
    sequence: u64,
}

type FinishedTypedBatch = (
    Vec<u8>,
    VecDeque<Vec<u8>>,
    PendingBytesGuard,
    Option<TemporaryFile>,
    usize,
);

impl TypedBatchSink {
    pub(crate) fn new_adaptive() -> Self {
        Self {
            adaptive: true,
            ..Self::default()
        }
    }
    pub(crate) fn new_strict() -> Self {
        Self::default()
    }
    pub(crate) fn is_active(&self) -> bool {
        self.active
    }
    pub(crate) fn fell_back(&self) -> bool {
        self.fell_back
    }

    fn seal_batch(&mut self) -> KernelResult<()> {
        self.sequence += 1;
        let seq = self.sequence;
        let size = self.total + overhead(self.batch.len(), self.vars, self.batch_rows);
        let mut out = frame_header(2, seq, size - 49);
        out.extend_from_slice(&(self.batch_rows as u32).to_le_bytes());
        out.extend_from_slice(&(self.batch.len() as u32).to_le_bytes());
        for col in &mut self.batch {
            col.seal(&mut out)
        }
        debug_assert_eq!(out.len(), size);
        if self.spill.is_some() {
            self.write_spilled_frame(&out)?;
        } else if self.pending_bytes.bytes.saturating_add(size) > MAX_PENDING_TYPED_BYTES {
            if self.adaptive {
                self.pending_limit_exceeded = true;
                return Err(Error::new(
                    1037,
                    "HY001",
                    "typed result buffer limit exceeded",
                ));
            }
            self.write_spilled_frame(&out)?;
        } else {
            if let Err(error) = self.pending_bytes.try_reserve(size) {
                self.pending_limit_exceeded = true;
                return Err(error);
            }
            self.finished.push_back(out);
        }
        self.batch_rows = 0;
        self.total = 0;
        Ok(())
    }

    fn write_spilled_frame(&mut self, frame: &[u8]) -> KernelResult<()> {
        if self.spill.is_none() {
            self.spill = Some(TemporaryFile::new("mors-typed-result")?);
        }
        let Some(file) = self.spill.as_mut() else {
            return Err(Error::new(1105, "HY000", "typed result spill unavailable"));
        };
        let length = u32::try_from(frame.len())
            .map_err(|_| Error::new(1037, "HY001", "typed result frame exceeds spill limit"))?;
        file.write_all(&length.to_le_bytes())?;
        file.write_all(frame)?;
        self.spilled_batches += 1;
        Ok(())
    }

    pub(crate) fn finish(mut self) -> KernelResult<FinishedTypedBatch> {
        if !self.active {
            return Err(Error::unsupported("inactive typed result"));
        }
        if self.batch_rows != 0 || (self.finished.is_empty() && self.spilled_batches == 0) {
            self.seal_batch()?;
        }
        if let Some(file) = &mut self.spill {
            file.rewind()?;
        }
        Ok((
            self.schema_frame,
            self.finished,
            self.pending_bytes,
            self.spill,
            self.spilled_batches,
        ))
    }

    fn admit(&mut self, row: &mut Vec<RowCell<'_>>, scratch: &[Vec<u8>]) -> KernelResult<()> {
        let cols = self.batch.len();
        let mut bytes = 0;
        let mut split = false;
        for ((col, value), out) in self.batch.iter().zip(row.iter()).zip(scratch) {
            let len = match value {
                RowCell::Null => 0,
                RowCell::Formatted => out.len(),
                RowCell::Payload(p) => p.len(),
            };
            if len > COLUMN_LIMIT {
                return Err(Error::new(
                    1037,
                    "HY001",
                    "typed column payload exceeds 4 MiB",
                ));
            }
            split |= col.data.len() + len > COLUMN_LIMIT;
            bytes += len;
        }
        if bytes + overhead(cols, self.vars, 1) > FRAME_LIMIT {
            return Err(Error::new(
                1037,
                "HY001",
                "typed result cannot fit in one batch",
            ));
        }
        let next = self.batch_rows + 1;
        if self.batch_rows > 0
            && (split
                || next > CELL_LIMIT / cols
                || self.total + bytes + overhead(cols, self.vars, next) > FRAME_LIMIT)
        {
            self.seal_batch()?;
        }
        for ((col, value), out) in self.batch.iter_mut().zip(row.drain(..)).zip(scratch) {
            let payload = match value {
                RowCell::Null => None,
                RowCell::Formatted => Some(CellPayload::Variable(out)),
                RowCell::Payload(p) => Some(p),
            };
            col.append(self.batch_rows, payload)?
        }
        self.batch_rows += 1;
        self.total += bytes;
        Ok(())
    }
}
impl ColumnResultSink for TypedBatchSink {
    fn begin(&mut self, columns: &[Column]) -> bool {
        if !(1..=4096).contains(&columns.len()) || self.adaptive && !adaptive_schema(columns) {
            return false;
        }
        let Ok(schema) = encode_schema_columns(columns) else {
            return false;
        };
        if schema.len() > FRAME_LIMIT {
            return false;
        }
        for c in columns {
            let Ok(wc) = wire_column(c) else {
                return false;
            };
            self.vars += usize::from(variable(wc.kind));
            self.batch.push(ColumnAccum::new(wc.kind, wc.dim));
        }
        if overhead(columns.len(), self.vars, 0) > FRAME_LIMIT {
            return false;
        }
        self.columns = columns.to_vec();
        self.schema_frame = schema;
        self.active = true;
        true
    }
    fn push_chunk(&mut self, chunk: &ColumnChunkView<'_>) -> KernelResult<ChunkAction> {
        if chunk.col_count() != self.columns.len() {
            return Err(Error::unsupported("typed row column mismatch"));
        }
        let mut scratch = vec![Vec::new(); self.columns.len()];
        let mut cells = Vec::with_capacity(self.columns.len());
        for row in 0..chunk.row_count() {
            let result = (|| {
                for (i, out) in scratch.iter_mut().enumerate() {
                    let c = &self.columns[i];
                    let col = &self.batch[i];
                    out.clear();
                    let formatted = match chunk.cell(i, row)? {
                        ColumnCell::Null => {
                            cells.push(RowCell::Null);
                            continue;
                        }
                        ColumnCell::FixedDecimal { coefficient, scale } => {
                            format_fixed_decimal(coefficient, scale, out);
                            ColumnCell::Decimal(std::str::from_utf8(out).expect("decimal ASCII"))
                        }
                        ColumnCell::DateDays(days) => {
                            let mut buf = [0; 10];
                            format_date_days(days, &mut buf);
                            out.extend_from_slice(&buf);
                            ColumnCell::Date(std::str::from_utf8(out).expect("date ASCII"))
                        }
                        ColumnCell::DateTimeMicros(micros) => {
                            chunk.write_datetime_micros(micros, out)?;
                            ColumnCell::DateTime(std::str::from_utf8(out).expect("datetime ASCII"))
                        }
                        ColumnCell::TimestampMicros(micros) => {
                            chunk.write_timestamp_micros(micros, out)?;
                            ColumnCell::Timestamp(
                                std::str::from_utf8(out).expect("timestamp ASCII"),
                            )
                        }
                        ColumnCell::Timestamp(utc) => {
                            chunk.write_display_timestamp(utc, out)?;
                            ColumnCell::Timestamp(
                                std::str::from_utf8(out).expect("timestamp ASCII"),
                            )
                        }
                        other => {
                            if let ColumnCell::Int(v) = other {
                                check_integer(c, v)?;
                            }
                            cells
                                .push(RowCell::Payload(cell_payload(c, col.kind, col.dim, other)?));
                            continue;
                        }
                    };
                    variable_bytes(c, formatted)?;
                    cells.push(RowCell::Formatted);
                }
                self.admit(&mut cells, &scratch)
            })();
            if let Err(e) = result {
                if !self.adaptive || self.pending_limit_exceeded {
                    return Err(e);
                }
                self.fell_back = true;
                return Ok(ChunkAction::FallbackToRows { resume_row: row });
            }
        }
        #[cfg(test)]
        if let Some(flag) = INTERRUPT.take() {
            flag.store(true, std::sync::atomic::Ordering::Release);
        }
        Ok(ChunkAction::Consumed)
    }
    fn drain_rows(&mut self, rows: &mut Vec<Vec<Cell>>) -> KernelResult<()> {
        #[cfg(test)]
        DRAIN_PREFIX.set((self.finished.len(), self.batch_rows));
        if self.batch_rows != 0 {
            self.seal_batch()?;
        }
        for frame in self.finished.drain(..) {
            self.pending_bytes.release(frame.len());
            restore(&frame, &self.columns, rows).map_err(|msg| Error::new(1105, "HY000", msg))?;
        }
        self.pending_bytes.release_all();
        self.batch.clear();
        self.active = false;
        Ok(())
    }
}

pub(crate) fn read_spilled_frame(file: &mut TemporaryFile) -> KernelResult<Option<Vec<u8>>> {
    let mut length = [0; 4];
    let mut read = 0;
    while read < length.len() {
        let count = file.read(&mut length[read..])?;
        if count == 0 {
            return if read == 0 {
                Ok(None)
            } else {
                Err(Error::new(
                    1105,
                    "HY000",
                    "truncated typed result spill frame",
                ))
            };
        }
        read += count;
    }
    let length = u32::from_le_bytes(length) as usize;
    if !(49..=super::FRAME_LIMIT).contains(&length) {
        return Err(Error::new(
            1105,
            "HY000",
            "invalid typed result spill frame",
        ));
    }
    let mut frame = vec![0; length];
    let mut read = 0;
    while read < frame.len() {
        let count = file.read(&mut frame[read..])?;
        if count == 0 {
            return Err(Error::new(
                1105,
                "HY000",
                "truncated typed result spill frame",
            ));
        }
        read += count;
    }
    Ok(Some(frame))
}

// Only our own sealed frames are read here. Fixed-width NULLs consume no bytes.
fn restore(frame: &[u8], columns: &[Column], rows: &mut Vec<Vec<Cell>>) -> Result<()> {
    let mut input = Reader(frame);
    input.take(49)?;
    let count = input.size()?;
    if input.size()? != columns.len() {
        return Err("typed restore width");
    }
    let start = rows.len();
    rows.resize_with(start + count, || Vec::with_capacity(columns.len()));
    for c in columns {
        let kind = input.byte()?;
        let dim = input.size()?;
        let n = input.size()?;
        let bitmap = input.take(n)?;
        let len = input.long()? as usize;
        let mut offsets = Reader(if variable(kind) {
            input.take(4 * (count + 1))?
        } else {
            &[]
        });
        let mut data = Reader(input.take(len)?);
        let mut prev = if variable(kind) { offsets.size()? } else { 0 };
        for (i, row) in rows[start..].iter_mut().enumerate() {
            let null = bitmap[i / 8] & (1 << (i % 8)) != 0;
            let bytes = if variable(kind) {
                let end = offsets.size()?;
                let b = data.take(end - prev)?;
                prev = end;
                b
            } else {
                &[][..]
            };
            let text = || {
                std::str::from_utf8(bytes)
                    .map(str::to_owned)
                    .map_err(|_| "typed restore utf8")
            };
            row.push(if null {
                Cell::Null
            } else {
                match kind {
                    1 => Cell::Int(i64::from_le_bytes(data.bytes()?)),
                    2 if c.kind == "uint64" => Cell::UInt(data.long()?),
                    2 => Cell::Int(i64::from_le_bytes(data.bytes()?)),
                    3 => Cell::Float(f64::from_le_bytes(data.bytes()?)),
                    4 => Cell::Decimal(text()?),
                    5 => Cell::Date(text()?),
                    6 => Cell::DateTime(text()?),
                    7 => Cell::Timestamp(text()?),
                    8 => Cell::Time(i64::from_le_bytes(data.bytes()?)),
                    9 => Cell::Text(text()?),
                    10 => Cell::Json(text()?),
                    11 => Cell::Binary(bytes.to_vec()),
                    12 => Cell::Vector(
                        (0..dim)
                            .map(|_| data.bytes().map(f32::from_le_bytes))
                            .collect::<Result<_>>()?,
                    ),
                    13 => Cell::Vector64(
                        (0..dim)
                            .map(|_| data.bytes().map(f64::from_le_bytes))
                            .collect::<Result<_>>()?,
                    ),
                    _ => return Err("typed restore kind"),
                }
            });
        }
        if !data.0.is_empty() {
            return Err("typed restore trailing data");
        }
    }
    Ok(())
}
