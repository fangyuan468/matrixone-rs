//! Consume borrowed result chunks synchronously. Only completed bytes escape execution.
use super::*;
use mors_kernel::engine::{
    ChunkAction, ColumnChunkView, ColumnResultSink, Result as KernelResult, format_date_days,
    format_fixed_decimal,
};
use mors_kernel::lock_order::{LockLevel, OrderedMutex};
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar};

const MAX_PENDING_TYPED_BYTES: usize = 128 * 1024 * 1024;
static PENDING_TYPED_BYTES: AtomicUsize = AtomicUsize::new(0);
#[cfg(test)]
static TEST_PENDING_TYPED_LIMIT: AtomicUsize = AtomicUsize::new(0);

fn pending_typed_limit() -> usize {
    #[cfg(test)]
    {
        let limit = TEST_PENDING_TYPED_LIMIT.load(Ordering::Relaxed);
        if limit > 0 {
            return limit;
        }
    }
    MAX_PENDING_TYPED_BYTES
}

#[cfg(test)]
pub(crate) fn pending_typed_bytes() -> usize {
    PENDING_TYPED_BYTES.load(Ordering::Acquire)
}

#[cfg(test)]
pub(crate) fn set_pending_typed_limit_for_test(limit: usize) {
    TEST_PENDING_TYPED_LIMIT.store(limit, Ordering::Release);
}

#[derive(Default)]
pub(crate) struct PendingBytesGuard {
    bytes: usize,
}

pub(crate) struct StreamFrame {
    pub(crate) bytes: Vec<u8>,
    pub(crate) _reservation: PendingBytesGuard,
}

pub(crate) enum StreamMessage {
    Schema(Vec<u8>),
    Frame(StreamFrame),
    End(StreamStatus),
    Error(Error),
}

struct StreamQueueState {
    messages: VecDeque<StreamMessage>,
    closed: bool,
}

struct StreamQueue {
    state: OrderedMutex<StreamQueueState>,
    available: Condvar,
    space: Condvar,
    capacity: usize,
    cancel: Arc<AtomicBool>,
}

#[derive(Clone)]
pub(crate) struct StreamSender(Arc<StreamQueue>);

pub(crate) struct StreamReceiver(Arc<StreamQueue>);

pub(crate) fn stream_channel(
    capacity: usize,
    cancel: Arc<AtomicBool>,
) -> (StreamSender, StreamReceiver) {
    let queue = Arc::new(StreamQueue {
        state: OrderedMutex::new(
            LockLevel::BridgeStreamQueue,
            StreamQueueState {
                messages: VecDeque::new(),
                closed: false,
            },
        ),
        available: Condvar::new(),
        space: Condvar::new(),
        capacity,
        cancel,
    });
    (StreamSender(Arc::clone(&queue)), StreamReceiver(queue))
}

impl StreamSender {
    pub(crate) fn send(&self, message: StreamMessage) -> KernelResult<()> {
        let mut state = self
            .0
            .state
            .lock()
            .map_err(|_| Error::new(1105, "HY000", "typed result stream queue is poisoned"))?;
        while state.messages.len() >= self.0.capacity
            && !state.closed
            && !self.0.cancel.load(Ordering::Acquire)
        {
            state = OrderedMutex::wait_timeout(
                &self.0.space,
                state,
                std::time::Duration::from_millis(50),
            )
            .map_err(|_| Error::new(1105, "HY000", "typed result stream queue is poisoned"))?
            .0;
        }
        if state.closed || self.0.cancel.load(Ordering::Acquire) {
            return Err(Error::new(1105, "HY000", "typed result consumer closed"));
        }
        state.messages.push_back(message);
        self.0.available.notify_one();
        Ok(())
    }
}

impl StreamReceiver {
    pub(crate) fn recv(&self) -> Option<StreamMessage> {
        let mut state = self.0.state.lock().ok()?;
        while state.messages.is_empty() && !state.closed && !self.0.cancel.load(Ordering::Acquire) {
            state = OrderedMutex::wait_timeout(
                &self.0.available,
                state,
                std::time::Duration::from_millis(50),
            )
            .ok()?
            .0;
        }
        let message = state.messages.pop_front();
        self.0.space.notify_one();
        message
    }
}

impl Drop for StreamReceiver {
    fn drop(&mut self) {
        if let Ok(mut state) = self.0.state.lock() {
            state.closed = true;
            state.messages.clear();
            self.0.space.notify_all();
            self.0.available.notify_all();
        }
    }
}

#[derive(Clone, Copy)]
pub(crate) struct StreamStatus {
    pub(crate) affected: u64,
    pub(crate) insert_id: u64,
    pub(crate) in_transaction: bool,
    pub(crate) autocommit: bool,
    pub(crate) wait_timeout: u64,
}

impl PendingBytesGuard {
    pub(crate) fn try_reserve(&mut self, add: usize) -> KernelResult<()> {
        if add == 0 {
            return Ok(());
        }
        let limit = pending_typed_limit();
        PENDING_TYPED_BYTES
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |used| {
                used.checked_add(add).filter(|next| *next <= limit)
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
    stream: Option<StreamSender>,
    sequence: u64,
    schema_sent: bool,
}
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
    pub(crate) fn new_streaming(sender: StreamSender) -> Self {
        Self {
            stream: Some(sender),
            ..Self::default()
        }
    }
    pub(crate) fn is_active(&self) -> bool {
        self.active
    }
    pub(crate) fn fell_back(&self) -> bool {
        self.fell_back
    }

    fn seal_batch(&mut self) -> KernelResult<()> {
        // No consumer can pop a frame until finish returns.
        self.sequence += 1;
        let seq = self.sequence;
        let size = self.total + overhead(self.batch.len(), self.vars, self.batch_rows);
        if let Err(err) = self.pending_bytes.try_reserve(size) {
            self.pending_limit_exceeded = true;
            return Err(err);
        }
        let mut out = frame_header(2, seq, size - 49);
        out.extend_from_slice(&(self.batch_rows as u32).to_le_bytes());
        out.extend_from_slice(&(self.batch.len() as u32).to_le_bytes());
        for col in &mut self.batch {
            col.seal(&mut out)
        }
        debug_assert_eq!(out.len(), size);
        if let Some(sender) = &self.stream {
            if !self.schema_sent {
                sender
                    .send(StreamMessage::Schema(self.schema_frame.clone()))
                    .map_err(|_| Error::new(1105, "HY000", "typed result consumer closed"))?;
                self.schema_sent = true;
            }
            let frame = StreamFrame {
                bytes: out,
                _reservation: std::mem::take(&mut self.pending_bytes),
            };
            sender
                .send(StreamMessage::Frame(frame))
                .map_err(|_| Error::new(1105, "HY000", "typed result consumer closed"))?;
        } else {
            self.finished.push_back(out);
        }
        self.batch_rows = 0;
        self.total = 0;
        Ok(())
    }
    pub(crate) fn finish(
        mut self,
    ) -> KernelResult<(Vec<u8>, VecDeque<Vec<u8>>, PendingBytesGuard)> {
        if !self.active {
            return Err(Error::unsupported("inactive typed result"));
        }
        if self.batch_rows != 0 || self.finished.is_empty() {
            self.seal_batch()?;
        }
        Ok((self.schema_frame, self.finished, self.pending_bytes))
    }

    pub(crate) fn finish_streaming(mut self, status: StreamStatus) -> KernelResult<()> {
        if self.batch_rows != 0 || !self.schema_sent {
            self.seal_batch()?;
        }
        let sender = self
            .stream
            .take()
            .ok_or_else(|| Error::unsupported("typed stream is inactive"))?;
        if !self.schema_sent {
            sender
                .send(StreamMessage::Schema(self.schema_frame.clone()))
                .map_err(|_| Error::new(1105, "HY000", "typed result consumer closed"))?;
        }
        sender
            .send(StreamMessage::End(status))
            .map_err(|_| Error::new(1105, "HY000", "typed result consumer closed"))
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
