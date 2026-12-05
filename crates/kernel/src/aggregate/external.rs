use crate::context::SpillBudget;
use crate::keys::{EqualityKey as Key, equality_key as key};
use crate::types::*;
use std::{
    cmp::Ordering,
    collections::BinaryHeap,
    fs::{File, OpenOptions},
    io::{BufReader, BufWriter, Read, Write},
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, AtomicU64, Ordering as AtomicOrdering},
};

pub(crate) type Reduce<'a> = dyn Fn(Record, Record) -> Result<Record> + 'a;
const MAX_RUNS: usize = 64;
const REDUCE_RUNS: usize = 24;
const MAX_SPILL_BYTES: usize = 256 * 1024 * 1024;
#[cfg(test)]
thread_local! {
    pub(crate) static TEST_SPILL_LIMIT: std::cell::Cell<usize> = const { std::cell::Cell::new(usize::MAX) };
}
static TEMP_SEQUENCE: AtomicU64 = AtomicU64::new(0);

fn temporary(error: impl std::fmt::Display) -> Error {
    Error::new(
        1105,
        "HY000",
        format!("external aggregate temporary storage failure: {error}"),
    )
}

pub(crate) struct Record {
    pub keys: Vec<Key>,
    pub values: Row,
    pub row: Row,
    pub sequence: u64,
}

fn cell_len(value: &Cell) -> usize {
    let payload = match value {
        Cell::Null => 0,
        Cell::Int(_) | Cell::UInt(_) | Cell::Float(_) | Cell::Time(_) => 8,
        Cell::Decimal(value)
        | Cell::Date(value)
        | Cell::DateTime(value)
        | Cell::Timestamp(value)
        | Cell::Json(value)
        | Cell::Text(value) => value.len().saturating_add(4),
        Cell::Binary(value) => value.len().saturating_add(4),
        Cell::Vector(value) => value.len().saturating_mul(4).saturating_add(4),
        Cell::Vector64(value) => value.len().saturating_mul(8).saturating_add(4),
    };
    payload.saturating_add(1)
}

fn row_len(row: &Row) -> usize {
    row.iter().map(cell_len).fold(4usize, usize::saturating_add)
}

pub(crate) fn pair_len(keys: &Row, row: &Row) -> usize {
    row_len(keys).saturating_add(row_len(row)).saturating_add(8)
}

fn record_len(record: &Record) -> usize {
    pair_len(&record.values, &record.row)
}

fn encode_length(output: &mut Vec<u8>, length: usize) {
    output.extend_from_slice(&(length as u32).to_be_bytes());
}

fn encode_row(output: &mut Vec<u8>, row: &Row) {
    encode_length(output, row.len());
    for value in row {
        match value {
            Cell::Null => output.push(0),
            Cell::Int(value) => {
                output.push(1);
                output.extend_from_slice(&value.to_be_bytes());
            }
            Cell::UInt(value) => {
                output.push(2);
                output.extend_from_slice(&value.to_be_bytes());
            }
            Cell::Float(value) => {
                output.push(3);
                output.extend_from_slice(&value.to_bits().to_be_bytes());
            }
            Cell::Time(value) => {
                output.push(8);
                output.extend_from_slice(&value.to_be_bytes());
            }
            Cell::Decimal(value) => encode_string(output, 4, value),
            Cell::Date(value) => encode_string(output, 5, value),
            Cell::DateTime(value) => encode_string(output, 6, value),
            Cell::Timestamp(value) => encode_string(output, 7, value),
            Cell::Json(value) => encode_string(output, 9, value),
            Cell::Text(value) => encode_string(output, 10, value),
            Cell::Binary(value) => {
                output.push(11);
                encode_length(output, value.len());
                output.extend_from_slice(value);
            }
            Cell::Vector(value) => {
                output.push(12);
                encode_length(output, value.len());
                for value in value {
                    output.extend_from_slice(&value.to_bits().to_be_bytes());
                }
            }
            Cell::Vector64(value) => {
                output.push(13);
                encode_length(output, value.len());
                for value in value {
                    output.extend_from_slice(&value.to_bits().to_be_bytes());
                }
            }
        }
    }
}

fn encode_string(output: &mut Vec<u8>, tag: u8, value: &str) {
    output.push(tag);
    encode_length(output, value.len());
    output.extend_from_slice(value.as_bytes());
}

fn encode_rows(values: &Row, row: &Row, sequence: u64) -> Vec<u8> {
    let mut output = Vec::with_capacity(pair_len(values, row));
    encode_row(&mut output, values);
    encode_row(&mut output, row);
    output.extend_from_slice(&sequence.to_be_bytes());
    output
}

fn encode_record(record: &Record) -> Vec<u8> {
    encode_rows(&record.values, &record.row, record.sequence)
}

/// Sort keys travel in the values slot. SQL ORDER BY uses the same run bytes.
pub(crate) fn encode_pair(keys: &Row, row: &Row, sequence: u64) -> Vec<u8> {
    encode_rows(keys, row, sequence)
}

pub(crate) fn decode_pair(bytes: &[u8]) -> Result<(Row, Row, u64)> {
    let record = decode_record(bytes, false)?;
    Ok((record.values, record.row, record.sequence))
}

struct Decoder<'a> {
    bytes: &'a [u8],
    offset: usize,
}

impl Decoder<'_> {
    fn take(&mut self, length: usize) -> Result<&[u8]> {
        let end = self
            .offset
            .checked_add(length)
            .filter(|end| *end <= self.bytes.len())
            .ok_or_else(|| bad("truncated external aggregate record"))?;
        let value = &self.bytes[self.offset..end];
        self.offset = end;
        Ok(value)
    }

    fn byte(&mut self) -> Result<u8> {
        Ok(self.take(1)?[0])
    }

    fn length(&mut self) -> Result<usize> {
        Ok(u32::from_be_bytes(self.take(4)?.try_into().unwrap()) as usize)
    }

    fn u64(&mut self) -> Result<u64> {
        Ok(u64::from_be_bytes(self.take(8)?.try_into().unwrap()))
    }

    fn row(&mut self) -> Result<Row> {
        let length = self.length()?;
        if length > self.bytes.len().saturating_sub(self.offset) {
            return Err(bad("invalid external aggregate row width"));
        }
        let mut row = Vec::with_capacity(length);
        for _ in 0..length {
            let value = match self.byte()? {
                0 => Cell::Null,
                1 => Cell::Int(self.u64()? as i64),
                2 => Cell::UInt(self.u64()?),
                3 => Cell::Float(f64::from_bits(self.u64()?)),
                8 => Cell::Time(self.u64()? as i64),
                tag @ (4 | 5 | 6 | 7 | 9 | 10) => {
                    let length = self.length()?;
                    let value = std::str::from_utf8(self.take(length)?)
                        .map_err(|_| bad("invalid external aggregate string"))?
                        .to_string();
                    match tag {
                        4 => Cell::Decimal(value),
                        5 => Cell::Date(value),
                        6 => Cell::DateTime(value),
                        7 => Cell::Timestamp(value),
                        9 => Cell::Json(value),
                        10 => Cell::Text(value),
                        _ => unreachable!(),
                    }
                }
                11 => {
                    let length = self.length()?;
                    Cell::Binary(self.take(length)?.to_vec())
                }
                tag @ (12 | 13) => {
                    let length = self.length()?;
                    let width = if tag == 12 { 4 } else { 8 };
                    if length > self.bytes.len().saturating_sub(self.offset) / width {
                        return Err(bad("invalid external aggregate vector width"));
                    }
                    if tag == 12 {
                        let mut values = Vec::with_capacity(length);
                        for _ in 0..length {
                            values.push(f32::from_bits(u32::from_be_bytes(
                                self.take(4)?.try_into().unwrap(),
                            )));
                        }
                        Cell::Vector(values)
                    } else {
                        let mut values = Vec::with_capacity(length);
                        for _ in 0..length {
                            values.push(f64::from_bits(self.u64()?));
                        }
                        Cell::Vector64(values)
                    }
                }
                _ => return Err(bad("invalid external aggregate cell tag")),
            };
            row.push(value);
        }
        Ok(row)
    }
}

fn decode_record(bytes: &[u8], groups: bool) -> Result<Record> {
    let mut decoder = Decoder { bytes, offset: 0 };
    let values = decoder.row()?;
    let row = decoder.row()?;
    let sequence = decoder.u64()?;
    if decoder.offset != bytes.len() {
        return Err(bad("invalid external aggregate record trailer"));
    }
    let keys = if groups {
        values.iter().map(key).collect::<Result<Vec<_>>>()?
    } else {
        Vec::new()
    };
    Ok(Record {
        keys,
        values,
        row,
        sequence,
    })
}

#[derive(Clone, Copy)]
pub(crate) enum SortOrder {
    Groups,
    Sequence,
}

fn compare(left: &Record, right: &Record, order: SortOrder) -> Ordering {
    let groups = match order {
        SortOrder::Groups => left.keys.cmp(&right.keys),
        SortOrder::Sequence => Ordering::Equal,
    };
    groups.then_with(|| left.sequence.cmp(&right.sequence))
}

struct Run {
    path: PathBuf,
    bytes: usize,
}

#[derive(Default)]
struct Runs(Vec<Run>);
impl Drop for Runs {
    fn drop(&mut self) {
        for run in &self.0 {
            let _ = std::fs::remove_file(&run.path);
        }
    }
}

pub(crate) struct ExternalSort {
    order: SortOrder,
    records: Vec<Record>,
    bytes: usize,
    spilled: usize,
    runs: Runs,
    prefix: PathBuf,
    next_run: usize,
    budget: SpillBudget,
}

impl Drop for ExternalSort {
    fn drop(&mut self) {
        self.budget
            .set(self.budget.get().saturating_sub(self.spilled));
    }
}

impl ExternalSort {
    pub(crate) fn new(order: SortOrder, budget: SpillBudget) -> Self {
        let id = TEMP_SEQUENCE.fetch_add(1, AtomicOrdering::Relaxed);
        Self {
            order,
            records: Vec::new(),
            bytes: 0,
            spilled: 0,
            runs: Runs::default(),
            prefix: std::env::temp_dir()
                .join(format!("mors-aggregate-{}-{id}", std::process::id())),
            next_run: 0,
            budget,
        }
    }

    fn create_run(&mut self) -> Result<BufWriter<File>> {
        let index = self.next_run;
        self.next_run = self
            .next_run
            .checked_add(1)
            .ok_or_else(|| Error::resource("external aggregate run sequence exhausted"))?;
        let path = self.prefix.with_extension(format!("{index}.tmp"));
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let file = options.open(&path).map_err(temporary)?;
        // Register the path before any write can fail so Drop always removes it.
        self.runs.0.push(Run { path, bytes: 0 });
        Ok(BufWriter::new(file))
    }

    fn write_record(
        &mut self,
        writer: &mut BufWriter<File>,
        record: &Record,
        cancel: &AtomicBool,
    ) -> Result<()> {
        check_cancel(cancel)?;
        // Group readers rebuild keys from values; sequence readers ignore keys.
        let encoded = encode_record(record);
        let charge = encoded.len().saturating_add(8);
        self.spilled = self.spilled.saturating_add(charge);
        self.budget.set(self.budget.get().saturating_add(charge));
        let limit = MAX_SPILL_BYTES;
        #[cfg(test)]
        let limit = limit.min(TEST_SPILL_LIMIT.with(std::cell::Cell::get));
        if self.budget.get() > limit {
            return Err(Error {
                aggregate_spill_limit: true,
                ..Error::resource("external aggregate exceeds 256 MiB spill budget")
            });
        }
        self.runs.0.last_mut().unwrap().bytes =
            self.runs.0.last().unwrap().bytes.saturating_add(charge);
        writer
            .write_all(&(encoded.len() as u64).to_be_bytes())
            .and_then(|_| writer.write_all(&encoded))
            .map_err(temporary)
    }

    fn coalesce(&mut self, cancel: &AtomicBool, reduce: Option<&Reduce<'_>>) -> Result<()> {
        self.runs.0.sort_unstable_by_key(|run| run.bytes);
        // Sequence runs retain the balanced two-way merge. Group runs combine
        // equal keys in a bounded fan-in; sorting by size avoids rescanning one
        // growing combined run whenever another small run arrives.
        let count = if reduce.is_some() {
            REDUCE_RUNS.min(self.runs.0.len())
        } else {
            2
        };
        let old = Runs(self.runs.0.drain(..count).collect());
        let old_bytes = old
            .0
            .iter()
            .map(|run| run.bytes)
            .fold(0usize, usize::saturating_add);
        let mut writer = self.create_run()?;
        let mut pending = None::<Record>;
        merge_runs(&old.0, self.order, cancel, &mut |record| {
            if let Some(reduce) = reduce {
                if let Some(previous) = pending.take() {
                    if previous.keys == record.keys {
                        pending = Some(reduce(previous, record)?);
                        return Ok(true);
                    }
                    self.write_record(&mut writer, &previous, cancel)?;
                }
                pending = Some(record);
            } else {
                self.write_record(&mut writer, &record, cancel)?;
            }
            Ok(true)
        })?;
        if let Some(record) = pending {
            self.write_record(&mut writer, &record, cancel)?;
        }
        writer.flush().map_err(temporary)?;
        drop(old);
        self.spilled = self.spilled.saturating_sub(old_bytes);
        self.budget.set(self.budget.get().saturating_sub(old_bytes));
        Ok(())
    }

    fn flush_with(&mut self, cancel: &AtomicBool, reduce: Option<&Reduce<'_>>) -> Result<()> {
        if self.records.is_empty() {
            return Ok(());
        }
        check_cancel(cancel)?;
        let limit = if reduce.is_some() {
            REDUCE_RUNS
        } else {
            MAX_RUNS
        };
        if self.runs.0.len() == limit {
            self.coalesce(cancel, reduce)?;
        }
        self.records
            .sort_unstable_by(|left, right| compare(left, right, self.order));
        let mut writer = self.create_run()?;
        if let Some(reduce) = reduce {
            let mut pending = None::<Record>;
            for record in std::mem::take(&mut self.records) {
                if let Some(previous) = pending.take() {
                    if previous.keys == record.keys {
                        pending = Some(reduce(previous, record)?);
                        continue;
                    }
                    self.write_record(&mut writer, &previous, cancel)?;
                }
                pending = Some(record);
            }
            if let Some(record) = pending {
                self.write_record(&mut writer, &record, cancel)?;
            }
        } else {
            for record in std::mem::take(&mut self.records) {
                self.write_record(&mut writer, &record, cancel)?;
            }
        }
        writer.flush().map_err(temporary)?;
        self.bytes = 0;
        Ok(())
    }

    fn flush(&mut self, cancel: &AtomicBool) -> Result<()> {
        self.flush_with(cancel, None)
    }

    pub(crate) fn push_with(
        &mut self,
        record: Record,
        cancel: &AtomicBool,
        reduce: Option<&Reduce<'_>>,
    ) -> Result<()> {
        check_cancel(cancel)?;
        let charge = record_len(&record).saturating_add(256);
        if charge > MAX_RESULT {
            return Err(Error::resource("external aggregate row exceeds 4 MiB"));
        }
        if !self.records.is_empty() && self.bytes.saturating_add(charge) > MAX_RESULT {
            self.flush_with(cancel, reduce)?;
        }
        self.bytes = self.bytes.saturating_add(charge);
        self.records.push(record);
        Ok(())
    }

    pub(crate) fn push(&mut self, record: Record, cancel: &AtomicBool) -> Result<()> {
        self.push_with(record, cancel, None)
    }

    pub(crate) fn for_each(
        mut self,
        cancel: &AtomicBool,
        emit: &mut dyn FnMut(Record) -> Result<bool>,
    ) -> Result<()> {
        if self.runs.0.is_empty() {
            self.records
                .sort_unstable_by(|left, right| compare(left, right, self.order));
            for record in std::mem::take(&mut self.records) {
                check_cancel(cancel)?;
                if !emit(record)? {
                    break;
                }
            }
            return Ok(());
        }
        self.flush(cancel)?;
        merge_runs(&self.runs.0, self.order, cancel, emit)
    }
}

fn merge_runs(
    runs: &[Run],
    order: SortOrder,
    cancel: &AtomicBool,
    emit: &mut dyn FnMut(Record) -> Result<bool>,
) -> Result<()> {
    let mut heap = BinaryHeap::new();
    let mut readers = Vec::with_capacity(runs.len());
    for (index, run) in runs.iter().enumerate() {
        let mut reader = RunReader::new(&run.path, index, order)?;
        if let Some(record) = reader.read(cancel)? {
            heap.push(HeapItem {
                record,
                run: index,
                order,
            });
        }
        readers.push(reader);
    }
    while let Some(HeapItem { record, run, .. }) = heap.pop() {
        check_cancel(cancel)?;
        if let Some(next) = readers[run].read(cancel)? {
            heap.push(HeapItem {
                record: next,
                run,
                order,
            });
        }
        if !emit(record)? {
            break;
        }
    }
    Ok(())
}

struct HeapItem {
    record: Record,
    run: usize,
    order: SortOrder,
}
impl PartialEq for HeapItem {
    fn eq(&self, other: &Self) -> bool {
        self.run == other.run && compare(&self.record, &other.record, self.order).is_eq()
    }
}
impl Eq for HeapItem {}
impl PartialOrd for HeapItem {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}
impl Ord for HeapItem {
    fn cmp(&self, other: &Self) -> Ordering {
        compare(&other.record, &self.record, self.order).then_with(|| other.run.cmp(&self.run))
    }
}

struct RunReader {
    reader: BufReader<File>,
    groups: bool,
}
impl RunReader {
    fn new(path: &Path, _index: usize, order: SortOrder) -> Result<Self> {
        Ok(Self {
            reader: BufReader::new(File::open(path).map_err(temporary)?),
            groups: matches!(order, SortOrder::Groups),
        })
    }

    fn read(&mut self, cancel: &AtomicBool) -> Result<Option<Record>> {
        check_cancel(cancel)?;
        let mut length = [0u8; 8];
        let read = self.reader.read(&mut length[..1]).map_err(temporary)?;
        if read == 0 {
            return Ok(None);
        }
        self.reader
            .read_exact(&mut length[1..])
            .map_err(temporary)?;
        let length = usize::try_from(u64::from_be_bytes(length))
            .map_err(|_| bad("invalid external aggregate record length"))?;
        if length > MAX_RESULT {
            return Err(temporary("external aggregate record exceeds 4 MiB"));
        }
        let mut encoded = vec![0; length];
        self.reader.read_exact(&mut encoded).map_err(temporary)?;
        decode_record(&encoded, self.groups).map(Some)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::Ordering;

    fn record(sequence: u64) -> Record {
        Record {
            keys: vec![Key::Int((sequence % 2) as i64)],
            values: vec![Cell::Int((sequence % 2) as i64)],
            row: vec![Cell::Int(sequence as i64)],
            sequence,
        }
    }

    fn force_runs(sort: &mut ExternalSort, count: u64, cancel: &AtomicBool) {
        for sequence in 0..count {
            sort.bytes = MAX_RESULT;
            sort.push(record(sequence), cancel).unwrap();
        }
    }

    fn assert_removed(prefix: &Path, count: usize) {
        for run in 0..count {
            assert!(!prefix.with_extension(format!("{run}.tmp")).exists());
        }
    }

    #[test]
    fn binary_records_round_trip_every_cell_type() {
        let values = vec![
            Cell::Null,
            Cell::Int(i64::MIN),
            Cell::UInt(u64::MAX),
            Cell::Float(-0.0),
            Cell::Decimal("1234567890.0123".into()),
            Cell::Date("1998-01-02".into()),
            Cell::DateTime("1998-01-02 03:04:05.123456".into()),
            Cell::Timestamp("1998-01-02 03:04:05.123456".into()),
            Cell::Time(-123_456_789),
            Cell::Json("{\"a\":1}".into()),
            Cell::Text("你A.b".into()),
            Cell::Binary(vec![0, 255]),
            Cell::Vector(vec![1.25, -2.5]),
            Cell::Vector64(vec![1.25, -2.5]),
        ];
        let record = Record {
            keys: Vec::new(),
            row: vec![Cell::Int(7)],
            sequence: 42,
            values: values.clone(),
        };
        let encoded = encode_record(&record);
        let decoded = decode_record(&encoded, false).unwrap();
        assert_eq!(decoded.values, values);
        assert_eq!(decoded.row, record.row);
        assert_eq!(decoded.sequence, 42);
        assert!(decode_record(&encoded[..encoded.len() - 1], false).is_err());
        let mut trailing = encoded;
        trailing.push(0);
        assert!(decode_record(&trailing, false).is_err());
    }

    #[test]
    fn merge_preserves_group_and_input_sequence_order() {
        let cancel = AtomicBool::new(false);
        let budget = SpillBudget::default();
        let mut sort = ExternalSort::new(SortOrder::Groups, budget.clone());
        let prefix = sort.prefix.clone();
        force_runs(&mut sort, 8, &cancel);
        let mut seen = Vec::new();
        sort.for_each(&cancel, &mut |record| {
            seen.push(record.sequence);
            Ok(true)
        })
        .unwrap();
        assert_eq!(seen, vec![0, 2, 4, 6, 1, 3, 5, 7]);
        assert_removed(&prefix, 8);
        assert_eq!(budget.get(), 0);
    }

    #[test]
    fn bounded_merge_rounds_preserve_order_and_release_budget() {
        let cancel = AtomicBool::new(false);
        let budget = SpillBudget::default();
        let mut sort = ExternalSort::new(SortOrder::Groups, budget.clone());
        let prefix = sort.prefix.clone();
        force_runs(&mut sort, 65, &cancel);
        assert_eq!(sort.runs.0.len(), MAX_RUNS);
        let mut seen = Vec::new();
        sort.for_each(&cancel, &mut |record| {
            seen.push(record.sequence);
            Ok(true)
        })
        .unwrap();
        let expected = (0..65)
            .filter(|sequence| sequence % 2 == 0)
            .chain((0..65).filter(|sequence| sequence % 2 == 1))
            .collect::<Vec<_>>();
        assert_eq!(seen, expected);
        assert_removed(&prefix, 66);
        assert_eq!(budget.get(), 0);
    }

    #[test]
    fn flush_reduces_equal_groups_before_writing() {
        let cancel = AtomicBool::new(false);
        let mut sort = ExternalSort::new(SortOrder::Groups, SpillBudget::default());
        let reduce = |mut left: Record, right: Record| {
            let (Cell::Int(left_sum), Cell::Int(right_sum)) = (&left.row[0], &right.row[0]) else {
                unreachable!()
            };
            left.row[0] = Cell::Int(*left_sum + *right_sum);
            left.sequence = left.sequence.min(right.sequence);
            Ok(left)
        };
        for sequence in [0, 2, 1, 3] {
            sort.push_with(record(sequence), &cancel, Some(&reduce))
                .unwrap();
        }
        sort.flush_with(&cancel, Some(&reduce)).unwrap();
        assert_eq!(sort.runs.0.len(), 1);
        let mut seen = Vec::new();
        sort.for_each(&cancel, &mut |record| {
            seen.push((record.values, record.row, record.sequence));
            Ok(true)
        })
        .unwrap();
        assert_eq!(
            seen,
            vec![
                (vec![Cell::Int(0)], vec![Cell::Int(2)], 0),
                (vec![Cell::Int(1)], vec![Cell::Int(4)], 1),
            ]
        );
    }

    #[test]
    fn early_stop_and_cancel_remove_every_run() {
        let cancel = AtomicBool::new(false);
        let mut sort = ExternalSort::new(SortOrder::Groups, SpillBudget::default());
        let prefix = sort.prefix.clone();
        force_runs(&mut sort, 4, &cancel);
        sort.for_each(&cancel, &mut |_| Ok(false)).unwrap();
        assert_removed(&prefix, 4);

        let mut sort = ExternalSort::new(SortOrder::Groups, SpillBudget::default());
        let prefix = sort.prefix.clone();
        force_runs(&mut sort, 3, &cancel);
        sort.flush(&cancel).unwrap();
        cancel.store(true, Ordering::Release);
        assert_eq!(
            sort.for_each(&cancel, &mut |_| Ok(true)).unwrap_err().code,
            1317
        );
        assert_removed(&prefix, 3);
    }

    #[test]
    fn spill_budget_failure_removes_the_partial_run() {
        let cancel = AtomicBool::new(false);
        let mut sort = ExternalSort::new(SortOrder::Groups, SpillBudget::default());
        let prefix = sort.prefix.clone();
        sort.push(record(0), &cancel).unwrap();
        sort.budget.set(MAX_SPILL_BYTES);
        let error = sort.flush(&cancel).unwrap_err();
        assert_eq!(error.code, 1037);
        assert!(error.aggregate_spill_limit);
        drop(sort);
        assert_removed(&prefix, 1);
    }
}
