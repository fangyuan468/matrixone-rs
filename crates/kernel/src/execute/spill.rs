//! Compact binary spill codecs, partitioned temp files, and external sort runs.
use std::fs::{File, OpenOptions};
use std::io::{BufReader, BufWriter, Read, Seek, SeekFrom, Write};
use std::os::unix::fs::FileExt;
use std::path::{Path, PathBuf};
use std::sync::{
    OnceLock,
    atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
};

use crate::batch::lease::{Budget, Reservation};
use crate::batch::{BatchValue, DataBatch, DataChunk, SlotId};
use crate::decimal::FixedDecimal;
use crate::sort::{SortDirection, compare_sort_values};
use crate::types::{Cell, Error, Result, check_cancel};

pub(super) const PARTITION_BUFFER_BYTES: usize = 64 * 1024;
pub(super) const PARTITIONS: usize = 32;
pub(super) const MAX_SPILL_BYTES: usize = 256 * 1024 * 1024;
const SPILL_MAGIC: [u8; 4] = *b"MSP1";
static TEMP_SEQUENCE: AtomicU64 = AtomicU64::new(0);

#[cfg(test)]
thread_local! {
    pub(crate) static TEST_FORCE_JOIN_SPILL_BYTES: std::cell::Cell<Option<usize>> =
        const { std::cell::Cell::new(None) };
    pub(super) static TEST_FORCE_AGG_SPILL_BYTES: std::cell::Cell<Option<usize>> =
        const { std::cell::Cell::new(None) };
    pub(super) static TEST_FORCE_SORT_SPILL_BYTES: std::cell::Cell<Option<usize>> =
        const { std::cell::Cell::new(None) };
    pub(crate) static TEST_SPILL_CAP: std::cell::Cell<Option<usize>> =
        const { std::cell::Cell::new(None) };
    pub(crate) static TEST_SPILL_ROOT: std::cell::RefCell<Option<PathBuf>> =
        const { std::cell::RefCell::new(None) };
}

fn shared_spill_counter() -> &'static AtomicUsize {
    static USED: OnceLock<AtomicUsize> = OnceLock::new();
    USED.get_or_init(|| AtomicUsize::new(0))
}

#[cfg(test)]
pub(crate) fn spill_used_bytes() -> usize {
    shared_spill_counter().load(Ordering::SeqCst)
}

fn spill_limit() -> Result<usize> {
    #[cfg(test)]
    if let Some(limit) = TEST_SPILL_CAP.get() {
        return Ok(limit);
    }
    static LIMIT: OnceLock<Result<usize>> = OnceLock::new();
    LIMIT
        .get_or_init(|| match std::env::var_os("MORS_SPILL_MAX_BYTES") {
            None => Ok(MAX_SPILL_BYTES),
            Some(raw) => raw
                .to_str()
                .and_then(|v| v.parse().ok())
                .ok_or_else(|| bad_config("MORS_SPILL_MAX_BYTES")),
        })
        .clone()
}

fn bad_config(name: &str) -> Error {
    temporary("invalid execution spill setting", name)
}

fn spill_root() -> Result<PathBuf> {
    #[cfg(test)]
    if let Some(root) = TEST_SPILL_ROOT.with(|slot| slot.borrow().clone()) {
        return Ok(root);
    }
    match std::env::var_os("MORS_SPILL_DIR").map(PathBuf::from) {
        Some(path) if path.is_absolute() => Ok(path),
        Some(_) => Err(bad_config("MORS_SPILL_DIR")),
        None => Ok(std::env::temp_dir()),
    }
}

pub(super) struct SpillReservation {
    bytes: usize,
}

impl SpillReservation {
    pub(super) fn empty() -> Self {
        Self { bytes: 0 }
    }

    pub(super) fn grow(&mut self, add: usize) -> Result<()> {
        if add == 0 {
            return Ok(());
        }
        let limit = spill_limit()?;
        let counter = shared_spill_counter();
        counter
            .fetch_update(Ordering::SeqCst, Ordering::SeqCst, |used| {
                used.checked_add(add).filter(|next| *next <= limit)
            })
            .map_err(|_| Error::resource("execution spill budget exceeded"))?;
        self.bytes = self.bytes.saturating_add(add);
        Ok(())
    }

    pub(super) fn release_all(&mut self) {
        if self.bytes > 0 {
            shared_spill_counter().fetch_sub(self.bytes, Ordering::SeqCst);
            self.bytes = 0;
        }
    }
}

impl Drop for SpillReservation {
    fn drop(&mut self) {
        self.release_all();
    }
}

fn temporary(context: &str, error: impl std::fmt::Display) -> Error {
    Error::new(1105, "HY000", format!("{context}: {error}"))
}

fn create_private_dir(path: &Path) -> Result<()> {
    let mut builder = std::fs::DirBuilder::new();
    builder.recursive(false);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder
        .create(path)
        .map_err(|error| temporary("failed to create execution spill directory", error))
}

fn create_private_file(path: &Path) -> Result<File> {
    let mut opts = OpenOptions::new();
    opts.read(true).write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    opts.open(path)
        .map_err(|error| temporary("failed to create execution spill file", error))
}

pub(super) struct SpillDir {
    dir: PathBuf,
}

impl SpillDir {
    pub(super) fn new(prefix: &str) -> Result<Self> {
        let id = TEMP_SEQUENCE.fetch_add(1, Ordering::Relaxed);
        let root = spill_root()?;
        let dir = root.join(format!("{prefix}-{}-{id}", std::process::id()));
        create_private_dir(&dir)?;
        Ok(Self { dir })
    }

    pub(super) fn file_path(&self, name: &str) -> PathBuf {
        self.dir.join(name)
    }
}

impl Drop for SpillDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// Generic process-local temporary file for callers that need bounded in-memory
/// buffering without exposing SQL or wire-format knowledge to the spill layer.
pub(crate) struct TemporaryFile {
    _dir: SpillDir,
    file: File,
    reservation: SpillReservation,
}

impl TemporaryFile {
    pub(crate) fn new(prefix: &str) -> Result<Self> {
        let dir = SpillDir::new(prefix)?;
        let file = create_private_file(&dir.file_path("data.bin"))?;
        Ok(Self {
            _dir: dir,
            file,
            reservation: SpillReservation::empty(),
        })
    }

    pub(crate) fn write_all(&mut self, bytes: &[u8]) -> Result<()> {
        self.reservation.grow(bytes.len())?;
        self.file
            .write_all(bytes)
            .map_err(|error| temporary("execution spill write failed", error))
    }

    pub(crate) fn read(&mut self, bytes: &mut [u8]) -> Result<usize> {
        self.file
            .read(bytes)
            .map_err(|error| temporary("execution spill read failed", error))
    }

    pub(crate) fn rewind(&mut self) -> Result<()> {
        self.file
            .seek(SeekFrom::Start(0))
            .map(|_| ())
            .map_err(|error| temporary("execution spill rewind failed", error))
    }
}

// A merge admits all of its buffers together before opening any files.
// Other operators can trade smaller buffers for progress on a tight budget.
enum BufferBudget<'a> {
    Query(&'a Budget),
    Merge(&'a mut Reservation),
}

impl BufferBudget<'_> {
    fn reserve(self, mut capacity: usize, record: usize) -> Result<(usize, Reservation)> {
        let minimum = record.max(4096);
        match self {
            Self::Merge(ticket) => Ok((capacity, ticket.split(capacity)?)),
            Self::Query(budget) => loop {
                match budget.reserve(capacity) {
                    Ok(ticket) => return Ok((capacity, ticket)),
                    Err(_) if capacity > minimum => capacity = (capacity / 2).max(minimum),
                    Err(error) => return Err(error),
                }
            },
        }
    }
}

pub(super) struct PartitionReader {
    input: BufReader<File>,
    // Both allocations share one reservation. The writer determines the
    // record bound, never an untrusted length read from the file.
    record: Box<[u8]>,
    remaining: usize,
    bytes_left: usize,
    _ticket: Reservation,
}

struct PartitionFile {
    path: PathBuf,
    writer: Option<(BufWriter<File>, Reservation)>,
    rows: usize,
    max_record: usize,
    max_decoded: usize,
    reservation: SpillReservation,
    created: bool,
}

impl PartitionFile {
    fn new(path: PathBuf) -> Self {
        Self {
            path,
            writer: None,
            rows: 0,
            max_record: 0,
            max_decoded: 0,
            reservation: SpillReservation::empty(),
            created: false,
        }
    }

    fn write_record(
        &mut self,
        record: &[u8],
        capacity: usize,
        budget: BufferBudget<'_>,
    ) -> Result<()> {
        let len = u32::try_from(record.len())
            .map_err(|_| Error::resource("spill record exceeds 4 GiB"))?;
        let (writer, _) = if let Some(writer) = self.writer.as_mut() {
            writer
        } else {
            let (capacity, ticket) = budget.reserve(capacity, 0)?;
            let file = create_private_file(&self.path)?;
            self.created = true;
            let mut writer = BufWriter::with_capacity(capacity, file);
            writer
                .write_all(&SPILL_MAGIC)
                .map_err(|e| temporary("spill partition write failed", e))?;
            self.writer.insert((writer, ticket))
        };
        self.reservation.grow(4 + record.len())?;
        writer
            .write_all(&len.to_le_bytes())
            .and_then(|()| writer.write_all(record))
            .map_err(|e| temporary("spill partition write failed", e))?;
        self.rows += 1;
        self.max_record = self.max_record.max(record.len());
        Ok(())
    }

    fn finish_writer(&mut self) -> Result<()> {
        if let Some((mut writer, _ticket)) = self.writer.take() {
            let result = writer.flush();
            drop(writer);
            result.map_err(|e| temporary("spill partition flush failed", e))?;
        }
        Ok(())
    }

    // Small heads share the original 64 KiB with the read buffer. The
    // serialized and decoded records must both fit, even with no read-ahead.
    fn head_bytes(&self) -> usize {
        self.max_decoded + merge_metadata_bytes()
    }

    fn merge_bytes(&self) -> usize {
        PARTITION_BUFFER_BYTES.max(self.max_record + self.head_bytes())
    }

    fn reader_bytes(&self) -> usize {
        PARTITION_BUFFER_BYTES.max(self.max_record)
    }

    fn open_finished_reader(&self, budget: BufferBudget<'_>) -> Result<Option<PartitionReader>> {
        if self.writer.is_some() {
            return Err(temporary(
                "spill partition read failed",
                "writer is still open",
            ));
        }
        if !self.created || self.rows == 0 {
            return Ok(None);
        }
        let capacity = match budget {
            BufferBudget::Merge(_) => self.merge_bytes() - self.head_bytes(),
            BufferBudget::Query(_) => self.reader_bytes(),
        };
        let (capacity, ticket) = budget.reserve(capacity, self.max_record)?;
        let file =
            File::open(&self.path).map_err(|e| temporary("spill partition open failed", e))?;
        let size = file
            .metadata()
            .map_err(|e| temporary("spill partition stat failed", e))?
            .len();
        if size != (SPILL_MAGIC.len() + self.reservation.bytes) as u64 {
            return Err(temporary("spill partition", "file length mismatch"));
        }
        let mut input = BufReader::with_capacity(capacity - self.max_record, file);
        let mut magic = [0u8; 4];
        input
            .read_exact(&mut magic)
            .map_err(|e| temporary("spill partition header read failed", e))?;
        if magic != SPILL_MAGIC {
            return Err(Error::new(
                1105,
                "HY000",
                "corrupt execution spill partition header",
            ));
        }
        Ok(Some(PartitionReader {
            input,
            record: vec![0; self.max_record].into_boxed_slice(),
            remaining: self.rows,
            bytes_left: self.reservation.bytes,
            _ticket: ticket,
        }))
    }

    fn remove(&mut self) {
        if let Some((writer, _ticket)) = self.writer.take() {
            let (file, _) = writer.into_parts();
            drop(file);
        }
        if self.created {
            let _ = std::fs::remove_file(&self.path);
            self.created = false;
        }
        self.reservation.release_all();
    }
}

impl Drop for PartitionFile {
    fn drop(&mut self) {
        self.remove();
    }
}

pub(super) struct HashPartitions {
    _dir: SpillDir,
    files: Vec<PartitionFile>,
    total_bytes: usize,
    budget: Budget,
}

impl HashPartitions {
    pub(super) fn new(prefix: &str, count: usize, budget: &Budget) -> Result<Self> {
        let dir = SpillDir::new(prefix)?;
        let mut files = Vec::with_capacity(count);
        for index in 0..count {
            files.push(PartitionFile::new(dir.file_path(&format!("p{index}.bin"))));
        }
        Ok(Self {
            _dir: dir,
            files,
            total_bytes: 0,
            budget: budget.clone(),
        })
    }

    pub(super) fn write_record(&mut self, part: usize, record: &[u8]) -> Result<()> {
        self.write_buffered(part, record, PARTITION_BUFFER_BYTES)
    }

    fn write_buffered(&mut self, part: usize, record: &[u8], capacity: usize) -> Result<()> {
        self.files[part].write_record(record, capacity, BufferBudget::Query(&self.budget))?;
        self.total_bytes = self.total_bytes.saturating_add(4 + record.len());
        Ok(())
    }

    // Offsets point at record lengths, after the file magic. Positional reads
    // leave the buffered writer's append position intact.
    pub(super) fn write_indexed(
        &mut self,
        part: usize,
        record: &[u8],
        buffer_bytes: usize,
    ) -> Result<u32> {
        let file = &self.files[part];
        let offset = u32::try_from(SPILL_MAGIC.len() + file.reservation.bytes)
            .map_err(|_| Error::resource("spill offset overflow"))?;
        self.write_buffered(part, record, buffer_bytes)?;
        Ok(offset)
    }

    pub(super) fn read_indexed(
        &mut self,
        part: usize,
        offset: u32,
        out: &mut Vec<u8>,
        max_len: usize,
    ) -> Result<()> {
        let (writer, _) = self.files[part]
            .writer
            .as_mut()
            .ok_or_else(|| temporary("spill lookup", "missing writer"))?;
        writer
            .flush()
            .map_err(|e| temporary("spill partition flush failed", e))?;
        let file = writer.get_ref();
        let mut header = [0; 4];
        let offset = u64::from(offset);
        file.read_exact_at(&mut header, offset)
            .map_err(|e| temporary("spill lookup length read failed", e))?;
        let len = u32::from_le_bytes(header) as usize;
        if len > max_len {
            return Err(temporary("spill lookup", "invalid record length"));
        }
        out.resize(len, 0);
        file.read_exact_at(out, offset + 4)
            .map_err(|e| temporary("spill lookup payload read failed", e))
    }

    pub(super) fn finish_writers(&mut self) -> Result<()> {
        for file in &mut self.files {
            file.finish_writer()?;
        }
        Ok(())
    }

    pub(super) fn total_bytes(&self) -> usize {
        self.total_bytes
    }

    pub(super) fn partition_count(&self) -> usize {
        self.files.len()
    }

    #[cfg(test)]
    pub(super) fn truncate_last_for_test(&self, cut: u64) {
        let part = self.files.iter().rev().find(|file| file.rows > 0).unwrap();
        let file = OpenOptions::new().write(true).open(&part.path).unwrap();
        file.set_len(file.metadata().unwrap().len() - cut).unwrap();
    }

    #[cfg(test)]
    pub(super) fn replace_record_length_for_test(&self, part: usize, len: u32) {
        let file = OpenOptions::new()
            .write(true)
            .open(&self.files[part].path)
            .unwrap();
        file.write_all_at(&len.to_le_bytes(), SPILL_MAGIC.len() as u64)
            .unwrap();
    }

    pub(super) fn partition_rows(&self, part: usize) -> usize {
        self.files[part].rows
    }

    pub(super) fn non_empty_partitions(&self) -> usize {
        self.files.iter().filter(|f| f.rows > 0).count()
    }

    pub(super) fn open_partition(&self, part: usize) -> Result<Option<PartitionReader>> {
        self.files[part].open_finished_reader(BufferBudget::Query(&self.budget))
    }

    pub(super) fn remove_partition(&mut self, part: usize) {
        self.files[part].remove();
    }
}

pub(super) fn read_record(reader: &mut PartitionReader) -> Result<Option<&[u8]>> {
    if reader.remaining == 0 {
        return Ok(None);
    }
    let mut header = [0; 4];
    reader
        .input
        .read_exact(&mut header)
        .map_err(|e| temporary("spill record length read failed", e))?;
    let len = u32::from_le_bytes(header) as usize;
    let invalid = || temporary("spill partition", "invalid record length");
    let after = reader.bytes_left.checked_sub(4 + len).ok_or_else(invalid)?;
    if after < 4 * (reader.remaining - 1) || (reader.remaining == 1 && after != 0) {
        return Err(invalid());
    }
    let record = reader.record.get_mut(..len).ok_or_else(invalid)?;
    reader
        .input
        .read_exact(record)
        .map_err(|e| temporary("spill record payload read failed", e))?;
    reader.remaining -= 1;
    reader.bytes_left = after;
    Ok(Some(record))
}

pub(super) fn encode_cell(value: &Cell, out: &mut Vec<u8>) -> Result<()> {
    // Keep row decimal text byte-for-byte, including trailing zeros.
    encode_batch_value(BatchValue::borrow_cell(value), out)
}

pub(super) fn encode_batch_value(value: BatchValue<'_>, out: &mut Vec<u8>) -> Result<()> {
    match value {
        BatchValue::Null => out.push(0),
        BatchValue::Int(v) => {
            out.push(1);
            out.extend_from_slice(&v.to_le_bytes());
        }
        BatchValue::UInt(v) => {
            out.push(2);
            out.extend_from_slice(&v.to_le_bytes());
        }
        BatchValue::Float(v) => {
            out.push(3);
            out.extend_from_slice(&v.to_bits().to_le_bytes());
        }
        BatchValue::Text(s) => encode_str_cell(10, s, out)?,
        BatchValue::DecimalText(s) => encode_str_cell(4, s, out)?,
        BatchValue::Date(s) => encode_str_cell(5, s, out)?,
        BatchValue::DateTime(s) => encode_str_cell(6, s, out)?,
        BatchValue::Timestamp(s) => encode_str_cell(7, s, out)?,
        BatchValue::Time(v) => {
            out.push(8);
            out.extend_from_slice(&v.to_le_bytes());
        }
        BatchValue::Decimal(d) => {
            out.push(14);
            out.extend_from_slice(&d.coefficient.to_le_bytes());
            out.extend_from_slice(&(d.scale as u64).to_le_bytes());
        }
        BatchValue::DateDays(days) => {
            out.push(15);
            out.extend_from_slice(&days.to_le_bytes());
        }
        BatchValue::Json(s) => encode_str_cell(9, s, out)?,
        BatchValue::DateTimeMicros(t) | BatchValue::TimestampMicros(t) => {
            out.push(if matches!(value, BatchValue::DateTimeMicros(_)) {
                6
            } else {
                7
            });
            out.extend_from_slice(&26u32.to_le_bytes());
            out.extend_from_slice(&crate::timestamp::calendar_bytes(t));
        }
        BatchValue::Binary(b) => {
            out.push(11);
            let len =
                u32::try_from(b.len()).map_err(|_| Error::resource("spill binary overflow"))?;
            out.extend_from_slice(&len.to_le_bytes());
            out.extend_from_slice(b);
        }
        BatchValue::Vector(v) => {
            out.push(12);
            let len =
                u32::try_from(v.len()).map_err(|_| Error::resource("spill vector overflow"))?;
            out.extend_from_slice(&len.to_le_bytes());
            for item in v {
                out.extend_from_slice(&item.to_bits().to_le_bytes());
            }
        }
        BatchValue::Vector64(v) => {
            out.push(13);
            let len =
                u32::try_from(v.len()).map_err(|_| Error::resource("spill vector overflow"))?;
            out.extend_from_slice(&len.to_le_bytes());
            for item in v {
                out.extend_from_slice(&item.to_bits().to_le_bytes());
            }
        }
    }
    Ok(())
}

pub(super) fn encode_chunk_row_cells(
    chunk: &DataChunk,
    row: usize,
    cols: usize,
    out: &mut Vec<u8>,
) -> Result<()> {
    for col in 0..cols {
        encode_batch_value(chunk.value(SlotId(col as u16), row)?, out)?;
    }
    Ok(())
}

fn encode_str_cell(tag: u8, s: &str, out: &mut Vec<u8>) -> Result<()> {
    out.push(tag);
    let len = u32::try_from(s.len()).map_err(|_| Error::resource("spill string overflow"))?;
    out.extend_from_slice(&len.to_le_bytes());
    out.extend_from_slice(s.as_bytes());
    Ok(())
}

pub(super) struct Cursor<'a> {
    bytes: &'a [u8],
    offset: usize,
}

impl<'a> Cursor<'a> {
    pub(super) fn new(bytes: &'a [u8]) -> Self {
        Self { bytes, offset: 0 }
    }

    pub(super) fn take(&mut self, len: usize) -> Result<&'a [u8]> {
        let end = self
            .offset
            .checked_add(len)
            .filter(|&end| end <= self.bytes.len())
            .ok_or_else(|| Error::new(1105, "HY000", "corrupt execution spill record"))?;
        let slice = &self.bytes[self.offset..end];
        self.offset = end;
        Ok(slice)
    }

    pub(super) fn finish(&self) -> Result<()> {
        if self.offset != self.bytes.len() {
            return Err(temporary("spill partition", "trailing record bytes"));
        }
        Ok(())
    }

    pub(super) fn u8(&mut self) -> Result<u8> {
        Ok(self.take(1)?[0])
    }

    pub(super) fn u32(&mut self) -> Result<u32> {
        Ok(u32::from_le_bytes(self.take(4)?.try_into().unwrap()))
    }

    pub(super) fn u64(&mut self) -> Result<u64> {
        Ok(u64::from_le_bytes(self.take(8)?.try_into().unwrap()))
    }

    pub(super) fn i32(&mut self) -> Result<i32> {
        Ok(i32::from_le_bytes(self.take(4)?.try_into().unwrap()))
    }

    pub(super) fn i128(&mut self) -> Result<i128> {
        Ok(i128::from_le_bytes(self.take(16)?.try_into().unwrap()))
    }

    fn fixed_decimal(&mut self) -> Result<FixedDecimal> {
        let coefficient = self.i128()?;
        let scale = self.u64()?;
        // The SQL type permits at most 65 fractional digits. Formatting
        // must never allocate a buffer of a size taken directly from disk.
        if scale > 65 {
            return Err(temporary("spill record", "invalid decimal scale"));
        }
        Ok(FixedDecimal {
            coefficient,
            scale: scale as usize,
        })
    }

    fn date_days(&mut self) -> Result<i32> {
        use chrono::Datelike;
        let days = self.i32()?;
        if !chrono::NaiveDate::from_num_days_from_ce_opt(days)
            .is_some_and(|date| (0..=9999).contains(&date.year()))
        {
            return Err(temporary("spill record", "invalid date days"));
        }
        Ok(days)
    }

    pub(super) fn decode_cell(&mut self) -> Result<Cell> {
        let tag = self.u8()?;
        Ok(match tag {
            0 => Cell::Null,
            1 => Cell::Int(self.u64()? as i64),
            2 => Cell::UInt(self.u64()?),
            3 => Cell::Float(f64::from_bits(self.u64()?)),
            tag @ (4 | 5 | 6 | 7 | 9 | 10) => {
                let len = self.u32()? as usize;
                let s = std::str::from_utf8(self.take(len)?)
                    .map_err(|_| Error::new(1105, "HY000", "invalid UTF-8 in spill record"))?
                    .to_string();
                match tag {
                    4 => Cell::Decimal(s),
                    5 => Cell::Date(s),
                    6 => Cell::DateTime(s),
                    7 => Cell::Timestamp(s),
                    9 => Cell::Json(s),
                    10 => Cell::Text(s),
                    _ => unreachable!(),
                }
            }
            8 => Cell::Time(self.u64()? as i64),
            11 => {
                let len = self.u32()? as usize;
                Cell::Binary(self.take(len)?.to_vec())
            }
            12 => {
                let len = self.u32()? as usize;
                if len > (self.bytes.len() - self.offset) / 4 {
                    return Err(Error::new(1105, "HY000", "corrupt spill vector"));
                }
                let mut out = Vec::with_capacity(len);
                for _ in 0..len {
                    out.push(f32::from_bits(self.u32()?));
                }
                Cell::Vector(out)
            }
            13 => {
                let len = self.u32()? as usize;
                if len > (self.bytes.len() - self.offset) / 8 {
                    return Err(Error::new(1105, "HY000", "corrupt spill vector64"));
                }
                let mut out = Vec::with_capacity(len);
                for _ in 0..len {
                    out.push(f64::from_bits(self.u64()?));
                }
                Cell::Vector64(out)
            }
            14 => self.fixed_decimal()?.into_cell(),
            15 => BatchValue::DateDays(self.date_days()?).into_cell(),
            _ => return Err(Error::new(1105, "HY000", "unknown spill cell tag")),
        })
    }

    pub(super) fn push_to_batch(&mut self, batch: &mut DataBatch, cols: usize) -> Result<()> {
        for col in 0..cols {
            let tag = self.u8()?;
            let val = match tag {
                0 => BatchValue::Null,
                1 => BatchValue::Int(self.u64()? as i64),
                2 => BatchValue::UInt(self.u64()?),
                3 => BatchValue::Float(f64::from_bits(self.u64()?)),
                4..=7 | 9 | 10 => {
                    let len = self.u32()? as usize;
                    let s = std::str::from_utf8(self.take(len)?)
                        .map_err(|_| Error::new(1105, "HY000", "invalid UTF-8 in spill"))?;
                    match tag {
                        4 => BatchValue::DecimalText(s),
                        5 => BatchValue::Date(s),
                        6 => BatchValue::DateTime(s),
                        7 => BatchValue::Timestamp(s),
                        9 => BatchValue::Json(s),
                        _ => BatchValue::Text(s),
                    }
                }
                8 => BatchValue::Time(self.u64()? as i64),
                11 => {
                    let len = self.u32()? as usize;
                    BatchValue::Binary(self.take(len)?)
                }
                12 | 13 => {
                    let count = self.u32()? as usize;
                    let len = count
                        .checked_mul(if tag == 12 { 4 } else { 8 })
                        .ok_or_else(|| Error::new(1105, "HY000", "corrupt spill vector"))?;
                    batch.push_vector_bytes(col, tag == 13, self.take(len)?)?;
                    continue;
                }
                14 => BatchValue::Decimal(self.fixed_decimal()?),
                15 => BatchValue::DateDays(self.date_days()?),
                _ => return Err(Error::new(1105, "HY000", "unknown spill cell tag")),
            };
            batch.push_projected_fixed(col, val)?;
        }
        self.finish()?;
        batch.finish_projected_row();
        Ok(())
    }
}

struct RunHead {
    run_idx: usize,
    keys: Vec<Cell>,
    row: Vec<Cell>,
}

pub(super) fn merge_metadata_bytes() -> usize {
    size_of::<RunHead>() + size_of::<Option<PartitionReader>>()
}

pub(super) struct ExternalSortRuns {
    dir: SpillDir,
    runs: Vec<PartitionFile>,
    total_bytes: usize,
}

impl ExternalSortRuns {
    pub(super) fn new() -> Result<Self> {
        Ok(Self {
            dir: SpillDir::new("mors-exec-sort")?,
            runs: Vec::new(),
            total_bytes: 0,
        })
    }

    pub(super) fn total_bytes(&self) -> usize {
        self.total_bytes
    }

    pub(super) fn run_count(&self) -> usize {
        self.runs.len()
    }

    pub(super) fn write_run<'a>(
        &mut self,
        rows: impl IntoIterator<Item = (&'a [Cell], &'a [Cell])>,
        budget: &Budget,
        cancel: &AtomicBool,
    ) -> Result<()> {
        let path = self.dir.file_path(&format!("run{}.bin", self.runs.len()));
        let mut file = PartitionFile::new(path);
        let mut buf = Vec::new();
        let mut scratch = budget.reserve(0)?;
        for (keys, row) in rows {
            check_cancel(cancel)?;
            let n = keys.len() + row.len();
            let payload = keys
                .iter()
                .chain(row)
                .map(crate::types::row_cell_payload)
                .sum::<usize>();
            file.max_decoded = file.max_decoded.max(n * size_of::<Cell>() + payload);
            // Two lengths, a tag and at most eight fixed bytes per Cell.
            let bound = 8 + 9 * n + payload;
            if bound > buf.capacity() {
                drop(buf);
                scratch.resize(bound)?;
                buf = Vec::with_capacity(bound);
            }
            Self::encode_entry(keys, row, &mut buf)?;
            file.write_record(&buf, PARTITION_BUFFER_BYTES, BufferBudget::Query(budget))?;
            self.total_bytes = self.total_bytes.saturating_add(4 + buf.len());
        }
        file.finish_writer()?;
        if file.rows > 0 {
            self.runs.push(file);
        }
        Ok(())
    }

    fn encode_entry(keys: &[Cell], row: &[Cell], buf: &mut Vec<u8>) -> Result<()> {
        buf.clear();
        for cells in [keys, row] {
            let len = u32::try_from(cells.len())
                .map_err(|_| Error::resource("sort entry length overflow"))?;
            buf.extend_from_slice(&len.to_le_bytes());
            for cell in cells {
                encode_cell(cell, buf)?;
            }
        }
        Ok(())
    }

    pub(super) fn merge_into(
        self,
        directions: &[SortDirection],
        budget: &Budget,
        cancel: &AtomicBool,
        mut emit: impl FnMut(&[Cell]) -> Result<()>,
    ) -> Result<()> {
        self.merge_with_keys(directions, budget, cancel, |_keys, row| emit(&row))
    }

    pub(super) fn merge_with_keys(
        mut self,
        directions: &[SortDirection],
        budget: &Budget,
        cancel: &AtomicBool,
        emit: impl FnMut(Vec<Cell>, Vec<Cell>) -> Result<()>,
    ) -> Result<()> {
        let mut next_run_id = self.runs.len();
        while !self.runs.is_empty() {
            // run_idx breaks ties, so never put a merged prefix behind a later
            // run. Consume adjacent groups into a separate, ordered next pass.
            let mut current = std::mem::take(&mut self.runs).into_iter();
            loop {
                check_cancel(cancel)?;
                let remaining = current.len();
                if remaining < 2 && !self.runs.is_empty() {
                    self.runs.extend(current);
                    break;
                }
                let (way, mut buffers) =
                    Self::reserve_merge(current.as_slice(), self.runs.is_empty(), budget)?;
                if self.runs.is_empty() && way == remaining {
                    return Self::merge_batch(current.collect(), buffers, directions, cancel, emit);
                }
                let batch: Vec<_> = current.by_ref().take(way).collect();
                let path = self.dir.file_path(&format!("run{next_run_id}.bin"));
                next_run_id += 1;
                let mut merged = PartitionFile::new(path);
                merged.max_decoded = batch.iter().map(|r| r.max_decoded).max().unwrap_or(0);
                let scratch = batch.iter().map(|r| r.max_record).max().unwrap_or(0);
                let mut writer = buffers.split(PARTITION_BUFFER_BYTES.max(scratch))?;
                let _scratch = writer.split(scratch)?;
                let mut buf = Vec::with_capacity(scratch);
                Self::merge_batch(batch, buffers, directions, cancel, |keys, row| {
                    Self::encode_entry(&keys, &row, &mut buf)?;
                    merged.write_record(
                        &buf,
                        PARTITION_BUFFER_BYTES.saturating_sub(scratch),
                        BufferBudget::Merge(&mut writer),
                    )?;
                    self.total_bytes = self.total_bytes.saturating_add(4 + buf.len());
                    Ok(())
                })?;
                merged.finish_writer()?;
                self.runs.push(merged);
            }
        }
        Ok(())
    }

    fn reserve_merge(
        runs: &[PartitionFile],
        can_finish: bool,
        budget: &Budget,
    ) -> Result<(usize, Reservation)> {
        const MAX_MERGE_WAY: usize = 64;
        let mut way = runs.len().min(MAX_MERGE_WAY);
        loop {
            let writer = if !can_finish || way < runs.len() {
                runs[..way]
                    .iter()
                    .map(|r| r.max_record)
                    .fold(PARTITION_BUFFER_BYTES, usize::max)
            } else {
                0
            };
            let readers = runs[..way]
                .iter()
                .map(PartitionFile::merge_bytes)
                .sum::<usize>();
            match budget.reserve(readers + writer) {
                Ok(ticket) => return Ok((way, ticket)),
                Err(_) if way > 2 => way = (way / 2).max(2),
                Err(error) => return Err(error),
            }
        }
    }

    fn merge_batch(
        mut runs: Vec<PartitionFile>,
        mut buffers: Reservation,
        directions: &[SortDirection],
        cancel: &AtomicBool,
        mut emit: impl FnMut(Vec<Cell>, Vec<Cell>) -> Result<()>,
    ) -> Result<()> {
        // Sorting keys is fallible. Heapify once, then only the head of
        // the winning run changes. Never expose a winner after a failed
        // comparison or treat the failure as a tie.
        let before = |a: &RunHead, b: &RunHead| -> Result<bool> {
            for ((left, right), &dir) in a.keys.iter().zip(&b.keys).zip(directions) {
                let order = compare_sort_values(left, right, dir)?;
                if !order.is_eq() {
                    return Ok(order.is_lt());
                }
            }
            Ok(a.run_idx < b.run_idx)
        };
        let sift_down = |heap: &mut [RunHead], mut root: usize| -> Result<()> {
            while root * 2 + 1 < heap.len() {
                let mut child = root * 2 + 1;
                if child + 1 < heap.len() && before(&heap[child + 1], &heap[child])? {
                    child += 1;
                }
                if !before(&heap[child], &heap[root])? {
                    break;
                }
                heap.swap(child, root);
                root = child;
            }
            Ok(())
        };

        let decode_entry = |buf: &[u8], max_decoded: usize| -> Result<(Vec<Cell>, Vec<Cell>)> {
            let mut cur = Cursor::new(buf);
            let klen = cur.u32()? as usize;
            if klen != directions.len()
                || klen > buf.len() - cur.offset
                || klen > max_decoded / size_of::<Cell>()
            {
                return Err(temporary("sort spill", "invalid key count"));
            }
            let mut keys = Vec::with_capacity(klen);
            for _ in 0..klen {
                keys.push(cur.decode_cell()?);
            }
            let rlen = cur.u32()? as usize;
            if rlen > buf.len() - cur.offset || klen + rlen > max_decoded / size_of::<Cell>() {
                return Err(temporary("sort spill", "invalid row width"));
            }
            let mut row = Vec::with_capacity(rlen);
            for _ in 0..rlen {
                row.push(cur.decode_cell()?);
            }
            cur.finish()?;
            Ok((keys, row))
        };

        let mut readers = Vec::with_capacity(runs.len());
        let mut heap = Vec::with_capacity(runs.len());
        for (idx, file) in runs.iter().enumerate() {
            check_cancel(cancel)?;
            let mut reader = file.open_finished_reader(BufferBudget::Merge(&mut buffers))?;
            if let Some(r) = reader.as_mut()
                && let Some(buf) = read_record(r)?
            {
                let (keys, row) = decode_entry(buf, runs[idx].max_decoded)?;
                heap.push(RunHead {
                    run_idx: idx,
                    keys,
                    row,
                });
            }
            readers.push(reader);
        }
        for root in (0..heap.len() / 2).rev() {
            sift_down(&mut heap, root)?;
        }
        while let Some(head) = heap.first_mut() {
            check_cancel(cancel)?;
            let idx = head.run_idx;
            emit(
                std::mem::take(&mut head.keys),
                std::mem::take(&mut head.row),
            )?;
            if let Some(reader) = readers[idx].as_mut()
                && let Some(buf) = read_record(reader)?
            {
                (head.keys, head.row) = decode_entry(buf, runs[idx].max_decoded)?;
            } else {
                readers[idx] = None;
                runs[idx].remove();
                heap.swap_remove(0);
            }
            sift_down(&mut heap, 0)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spill_configuration_is_process_local_and_fails_closed() {
        const CHILD: &str = "MORS_TEST_SPILL_CONFIG";
        if let Ok(case) = std::env::var(CHILD) {
            let mut ticket = SpillReservation::empty();
            match case.as_str() {
                "invalid-root" => assert!(SpillDir::new("bad").is_err()),
                "invalid-limit" => assert_eq!(ticket.grow(1).unwrap_err().code, 1105),
                "disabled" => assert_eq!(ticket.grow(1).unwrap_err().code, 1037),
                "custom" => {
                    let root = PathBuf::from(std::env::var_os("MORS_SPILL_DIR").unwrap());
                    let dir = SpillDir::new("custom").unwrap();
                    assert_eq!(dir.dir.parent(), Some(root.as_path()));
                    let path = dir.dir.clone();
                    ticket.grow(10).unwrap();
                    assert_eq!(SpillReservation::empty().grow(1).unwrap_err().code, 1037);
                    drop(ticket);
                    assert_eq!(spill_used_bytes(), 0);
                    drop(dir);
                    assert!(!path.exists());
                }
                _ => panic!("unexpected test case"),
            }
            return;
        }
        let root = std::env::temp_dir().join(format!("mors-spill-test-{}", std::process::id()));
        create_private_dir(&root).unwrap();
        for (case, limit) in [
            ("custom", "10"),
            ("disabled", "0"),
            ("invalid-limit", "-1"),
            ("invalid-root", "1"),
        ] {
            let result = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", std::thread::current().name().unwrap()])
                .env(CHILD, case)
                .env(
                    "MORS_SPILL_DIR",
                    if case == "invalid-root" {
                        Path::new("relative")
                    } else {
                        root.as_path()
                    },
                )
                .env("MORS_SPILL_MAX_BYTES", limit)
                .output()
                .unwrap();
            assert!(
                result.status.success()
                    && String::from_utf8_lossy(&result.stdout).contains("1 passed"),
                "{case}: {result:?}"
            );
        }
        std::fs::remove_dir(&root).unwrap();
    }
}
