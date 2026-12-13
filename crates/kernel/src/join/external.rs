use super::*;
use crate::context::SpillBudget;
#[cfg(test)]
use crate::keys::EqualityKey as Key;
use std::{
    collections::hash_map::DefaultHasher,
    fs::{File, OpenOptions},
    hash::{Hash, Hasher},
    io::{BufReader, BufWriter, Read, Write},
    path::PathBuf,
    sync::atomic::{AtomicU64, Ordering as AtomicOrdering},
};

const PARTITIONS: usize = 64;
const MAX_SPILL_BYTES: usize = 512 * 1024 * 1024;
const RECORD_MAGIC: [u8; 4] = *b"MJR\x01";
const RECORD_HEADER: usize = 12;
const COLUMN_MAGIC: [u8; 4] = *b"MJC\x01";
// This first column frame deliberately accepts only fixed-width signed values.
// Bound both the serialized bytes and the decoded vector slots before allocating.
const COLUMN_FRAME_LIMIT: usize = 256 * 1024;
static TEMP_SEQUENCE: AtomicU64 = AtomicU64::new(0);

#[cfg(test)]
thread_local! {
    pub(super) static FAIL_CASCADE_PARTITION: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    pub(super) static FAILED_CASCADE_BYTES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    pub(super) static FAILED_CASCADE_FILES: std::cell::RefCell<Vec<PathBuf>> = const { std::cell::RefCell::new(Vec::new()) };
    pub(super) static COLUMN_TRACE: std::cell::Cell<(usize, usize, usize)> = const { std::cell::Cell::new((0, 0, 0)) };
    pub(super) static BUILD_SPILL_TRACE: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    pub(super) static FAIL_COLUMN_AFTER_WRITE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    pub(super) static COLUMN_BYTES: std::cell::Cell<(usize, usize, usize, usize, usize)> = const { std::cell::Cell::new((0, 0, 0, 0, 0)) };
}

fn temporary(error: impl std::fmt::Display) -> Error {
    Error::new(
        1105,
        "HY000",
        format!("external join temporary storage failure: {error}"),
    )
}
fn emit_probe(
    stage: &SharedCell<&'static str>,
    output_stage: &'static str,
    emit: impl FnOnce() -> Result<bool>,
) -> Result<bool> {
    stage.set(output_stage);
    let result = emit();
    if matches!(result, Ok(true)) {
        stage.set("read_probe");
    }
    result
}

struct Partition {
    path: PathBuf,
    bytes: usize,
    writer: Option<BufWriter<File>>,
    created: bool,
}

pub(crate) struct Partitions {
    left: Vec<Partition>,
    right: Vec<Partition>,
    reservation: super::budget::Reservation,
}

// A build subtree that overflows continues directly into the ordinary spill
// owner, so an incomplete subtree is never restarted for partitioning.
pub(super) struct BuildSpill {
    partitions: Partitions,
    right: bool,
    rows: usize,
}

impl BuildSpill {
    pub(super) fn new(context: EvalContext<'_>, right: bool) -> Self {
        #[cfg(test)]
        BUILD_SPILL_TRACE.with(|trace| trace.set(trace.get() + 1));
        let partitions = Partitions::new(context.spill_budget.cloned().unwrap_or_default());
        Self {
            partitions,
            right,
            rows: 0,
        }
    }

    pub(super) fn write(
        &mut self,
        row: &Row,
        columns: &[usize],
        cancel: &AtomicBool,
    ) -> Result<()> {
        check_cancel(cancel)?;
        self.partitions
            .write(self.right, &hash_key(row, columns)?, row)?;
        self.rows += 1;
        Ok(())
    }
}

impl Drop for Partitions {
    fn drop(&mut self) {
        for partition in self.left.iter_mut().chain(&mut self.right) {
            // An incomplete buffer is discarded rather than flushed on error.
            if let Some(writer) = partition.writer.take() {
                let (file, _) = writer.into_parts();
                drop(file);
            }
            if partition.created {
                let _ = std::fs::remove_file(&partition.path);
            }
        }
    }
}

impl Partitions {
    pub(crate) fn new(budget: SpillBudget) -> Self {
        let id = TEMP_SEQUENCE.fetch_add(1, AtomicOrdering::Relaxed);
        let prefix = std::env::temp_dir().join(format!("mors-join-{}-{id}", std::process::id()));
        let mut result = Self {
            left: Vec::with_capacity(PARTITIONS),
            right: Vec::with_capacity(PARTITIONS),
            reservation: super::budget::Reservation::new(budget, MAX_SPILL_BYTES),
        };
        for right in [false, true] {
            for index in 0..PARTITIONS {
                let path = prefix.with_extension(format!(
                    "{}.{index}.tmp",
                    if right { "right" } else { "left" }
                ));
                result.side_mut(right).push(Partition {
                    path,
                    bytes: 0,
                    writer: None,
                    created: false,
                });
            }
        }
        result
    }

    fn side(&self, right: bool) -> &[Partition] {
        if right { &self.right } else { &self.left }
    }

    fn side_mut(&mut self, right: bool) -> &mut Vec<Partition> {
        if right {
            &mut self.right
        } else {
            &mut self.left
        }
    }

    fn write(&mut self, right: bool, key: &Option<HashKey>, row: &Row) -> Result<()> {
        let mut hasher = DefaultHasher::new();
        key.hash(&mut hasher);
        let index = hasher.finish() as usize % PARTITIONS;
        let encoded = codec::encode(row)?;
        self.write_record(right, index, RECORD_MAGIC, &encoded)
    }

    fn write_record(
        &mut self,
        right: bool,
        index: usize,
        magic: [u8; 4],
        encoded: &[u8],
    ) -> Result<()> {
        self.write_record_bounded(right, index, magic, encoded)
            .map_err(PartitionWriteError::into_error)
    }

    fn write_record_bounded(
        &mut self,
        right: bool,
        index: usize,
        magic: [u8; 4],
        encoded: &[u8],
    ) -> std::result::Result<(), PartitionWriteError> {
        let charge = encoded.len().saturating_add(RECORD_HEADER);
        if self.reservation.reserve(charge).is_err() {
            return Err(PartitionWriteError::Exhausted);
        }
        let partition = if right {
            &mut self.right[index]
        } else {
            &mut self.left[index]
        };
        if !partition.created {
            let mut options = OpenOptions::new();
            options.write(true).create_new(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                options.mode(0o600);
            }
            let file = options
                .open(&partition.path)
                .map_err(temporary)
                .map_err(PartitionWriteError::Failure)?;
            partition.created = true;
            partition.writer = Some(BufWriter::new(file));
        }
        partition.bytes = partition.bytes.saturating_add(charge);
        let writer = partition.writer.as_mut().ok_or_else(|| {
            let error = temporary("external join writer closed");
            PartitionWriteError::Failure(error)
        })?;
        let result = writer
            .write_all(&magic)
            .and_then(|_| writer.write_all(&(encoded.len() as u32).to_be_bytes()))
            .and_then(|_| writer.write_all(&crc32fast::hash(encoded).to_be_bytes()))
            .and_then(|_| writer.write_all(encoded));
        result
            .map_err(temporary)
            .map_err(PartitionWriteError::Failure)
    }

    pub(crate) fn finish_writers(&mut self) -> Result<()> {
        for partitions in [&mut self.left, &mut self.right] {
            for partition in partitions {
                if let Some(mut writer) = partition.writer.take() {
                    writer.flush().map_err(temporary)?;
                }
            }
        }
        Ok(())
    }

    /// Both sides must use the same key representation and hash domain.
    #[cfg(test)]
    pub(crate) fn write_key<K: Hash + ?Sized>(
        &mut self,
        right: bool,
        key: Option<&K>,
        row: &Row,
        cancel: &AtomicBool,
    ) -> std::result::Result<(), PartitionWriteError> {
        check_cancel(cancel).map_err(PartitionWriteError::Failure)?;
        let mut hasher = DefaultHasher::new();
        key.hash(&mut hasher);
        let index = hasher.finish() as usize % PARTITIONS;
        let encoded = codec::encode(row).map_err(PartitionWriteError::Failure)?;
        self.write_record_bounded(right, index, RECORD_MAGIC, &encoded)
    }

    #[cfg(test)]
    pub(crate) fn read_partition(
        &self,
        right: bool,
        index: usize,
        cancel: &AtomicBool,
        emit: &mut dyn FnMut(Row) -> Result<bool>,
    ) -> Result<bool> {
        let partition = self
            .side(right)
            .get(index)
            .ok_or_else(|| bad("invalid join partition"))?;
        read(partition, cancel, emit)
    }

    #[cfg(test)]
    pub(crate) fn count(&self) -> usize {
        PARTITIONS
    }
}

pub(crate) enum PartitionWriteError {
    Exhausted,
    Failure(Error),
}

impl PartitionWriteError {
    fn into_error(self) -> Error {
        match self {
            Self::Exhausted => Error::resource("external join exceeds 512 MiB spill budget"),
            Self::Failure(error) => error,
        }
    }
}

fn encode_columns(
    batch: &crate::batch::DataBatch,
    columns: &[usize],
    rows: &[usize],
) -> Result<Vec<u8>> {
    let width = columns.len();
    let length = rows
        .len()
        .checked_mul(width)
        .and_then(|n| n.checked_mul(9))
        .and_then(|n| n.checked_add(8))
        .filter(|&n| n <= COLUMN_FRAME_LIMIT)
        .ok_or_else(|| Error::resource("external join column frame exceeds budget"))?;
    if rows.is_empty()
        || rows.len() > crate::batch::BATCH_ROWS
        || width == 0
        || width > MAX_RESULT / std::mem::size_of::<Cell>()
    {
        return Err(temporary("invalid external join column frame dimensions"));
    }
    let mut encoded = Vec::with_capacity(length);
    encoded.extend_from_slice(&(rows.len() as u32).to_be_bytes());
    encoded.extend_from_slice(&(width as u32).to_be_bytes());
    for &column in columns {
        for &index in rows {
            if index >= batch.rows() {
                return Err(temporary("invalid external join column selection"));
            }
            match batch.row(index).value(column)? {
                crate::batch::BatchValue::Null => encoded.extend_from_slice(&[0; 9]),
                crate::batch::BatchValue::Int(value) => {
                    encoded.push(1);
                    encoded.extend_from_slice(&value.to_be_bytes());
                }
                _ => return Err(temporary("invalid external join column type")),
            }
        }
    }
    Ok(encoded)
}

fn decode_columns(encoded: &[u8], schema: &Schema) -> Result<crate::batch::DataBatch> {
    if encoded.len() < 8 || encoded.len() > COLUMN_FRAME_LIMIT {
        return Err(temporary("invalid external join column frame length"));
    }
    let rows = u32::from_be_bytes(encoded[0..4].try_into().unwrap()) as usize;
    let width = u32::from_be_bytes(encoded[4..8].try_into().unwrap()) as usize;
    let length = rows
        .checked_mul(width)
        .and_then(|n| n.checked_mul(9))
        .and_then(|n| n.checked_add(8));
    if rows == 0
        || rows > crate::batch::BATCH_ROWS
        || width == 0
        || width != schema.fields.len()
        || length != Some(encoded.len())
        || rows
            .saturating_mul(width)
            .saturating_mul(std::mem::size_of::<Cell>())
            > MAX_RESULT
        || !schema.fields.iter().all(|f| signed_integer(&f.kind))
    {
        return Err(temporary("invalid external join column frame dimensions"));
    }
    let mut batch = crate::batch::DataBatch::new_gather(schema)?;
    for row in 0..rows {
        for column in 0..width {
            let start = 8 + (column * rows + row) * 9;
            let cell = match encoded[start] {
                0 if encoded[start + 1..start + 9] == [0; 8] => Cell::Null,
                1 => Cell::Int(i64::from_be_bytes(
                    encoded[start + 1..start + 9].try_into().unwrap(),
                )),
                _ => return Err(temporary("invalid external join column value")),
            };
            batch.push_projected_value(column, &cell)?;
        }
        batch.finish_projected_row();
    }
    Ok(batch)
}

fn signed_integer(kind: &Kind) -> bool {
    matches!(
        kind,
        Kind::Int | Kind::Int32 | Kind::Int24 | Kind::Int16 | Kind::Int8
    )
}

#[cfg(test)]
fn read_columns(
    partition: &Partition,
    schema: &Schema,
    cancel: &AtomicBool,
    emit: &mut dyn FnMut(&crate::batch::DataBatch) -> Result<bool>,
) -> Result<bool> {
    read_columns_observed(partition, schema, cancel, emit)
}
fn read_columns_observed(
    partition: &Partition,
    schema: &Schema,
    cancel: &AtomicBool,
    emit: &mut dyn FnMut(&crate::batch::DataBatch) -> Result<bool>,
) -> Result<bool> {
    let stage = SharedCell::new("cancel");
    let current_offset = SharedCell::new(None);
    (|| -> Result<bool> {
        stage.set("cancel");
        check_cancel(cancel)?;
        if !partition.created {
            return Ok(true);
        }
        stage.set("open_read");
        let file = File::open(&partition.path).map_err(temporary)?;
        stage.set("metadata");
        if file.metadata().map_err(temporary)?.len() != partition.bytes as u64 {
            return Err(temporary("external join partition length mismatch"));
        }
        let mut reader = BufReader::new(file);
        let mut frame_offset = 0usize;
        loop {
            stage.set("cancel");
            check_cancel(cancel)?;
            stage.set("read_header");
            current_offset.set(Some(frame_offset));
            let mut header = [0u8; RECORD_HEADER];
            if reader.read(&mut header[..1]).map_err(temporary)? == 0 {
                return Ok(true);
            }
            reader.read_exact(&mut header[1..]).map_err(temporary)?;
            if header[..4] != COLUMN_MAGIC {
                return Err(temporary(
                    "invalid external join column frame magic or version",
                ));
            }
            let length = u32::from_be_bytes(header[4..8].try_into().unwrap()) as usize;
            if !(8..=COLUMN_FRAME_LIMIT).contains(&length) {
                return Err(temporary("invalid external join column frame length"));
            }
            stage.set("read_payload");
            let mut encoded = vec![0; length];
            reader.read_exact(&mut encoded).map_err(temporary)?;
            stage.set("checksum");
            let checksum = u32::from_be_bytes(header[8..12].try_into().unwrap());
            if crc32fast::hash(&encoded) != checksum {
                return Err(temporary("external join column frame checksum mismatch"));
            }
            stage.set("decode");
            let batch = decode_columns(&encoded, schema)?;
            frame_offset = frame_offset.saturating_add(RECORD_HEADER + length);
            stage.set("downstream");
            let delivered = emit(&batch)?;
            if !delivered {
                return Ok(false);
            }
        }
    })()
}

struct ColumnLeaf<'a> {
    name: &'a str,
    stored: Schema,
    output: Schema,
    columns: Vec<usize>,
    keys: Vec<usize>,
    projection: Vec<bool>,
}

fn column_leaf<'a>(
    node: &Node,
    keys: &[usize],
    view: &View<'_>,
    inputs: &'a [Input<'_>],
    sources: &[Source],
) -> Result<Option<ColumnLeaf<'a>>> {
    let NodeKind::Leaf {
        index,
        predicate: None,
        columns,
        ..
    } = &node.kind
    else {
        return Ok(None);
    };
    let Input::Stored(name, false) = &inputs[*index] else {
        return Ok(None);
    };
    if sources[*index].row_key
        || sources[*index].fulltext_candidates.is_some()
        || view.temporary(name)?.is_some()
        || view.virtual_system_table(name)?.is_some()
    {
        return Ok(None);
    }
    let stored = view.schema(name)?;
    let output = schema(&sources[*index..*index + 1]);
    if output.fields.is_empty()
        || output.fields.len() > 16
        || !output
            .fields
            .iter()
            .all(|field| signed_integer(&field.kind))
        || crate::batch::BATCH_BYTES.saturating_add(
            crate::storage::column_blocks::PHYSICAL_ROWS
                .saturating_mul(output.fields.len())
                .saturating_mul(24),
        ) > MAX_RESULT
    {
        return Ok(None);
    }
    let columns = columns
        .clone()
        .unwrap_or_else(|| (0..output.fields.len()).collect());
    if columns.len() != output.fields.len() || columns.iter().any(|&i| i >= stored.fields.len()) {
        return Ok(None);
    }
    let mut projection = vec![false; stored.fields.len()];
    for (&index, field) in columns.iter().zip(&output.fields) {
        if stored.fields[index].kind != field.kind {
            return Ok(None);
        }
        projection[index] = true;
    }
    let Some(keys) = keys
        .iter()
        .map(|&key| columns.get(key).copied())
        .collect::<Option<Vec<_>>>()
    else {
        return Ok(None);
    };
    if !crate::batch::DataBatch::supports(&stored, Some(&projection)) {
        return Ok(None);
    }
    Ok(Some(ColumnLeaf {
        name,
        stored,
        output,
        columns,
        keys,
        projection,
    }))
}

#[allow(clippy::too_many_arguments)]
pub(super) fn supports_columns(
    left: &Node,
    right: &Node,
    hash: &HashPlan,
    view: &View<'_>,
    inputs: &[Input<'_>],
    sources: &[Source],
) -> Result<bool> {
    Ok(
        column_leaf(left, &hash.left, view, inputs, sources)?.is_some()
            && column_leaf(right, &hash.right, view, inputs, sources)?.is_some(),
    )
}

#[allow(clippy::too_many_arguments)]
pub(super) fn execute_columns(
    left: &Node,
    right: &Node,
    hash: &HashPlan,
    view: &View<'_>,
    context: EvalContext<'_>,
    cancel: &AtomicBool,
    inputs: &[Input<'_>],
    sources: &[Source],
    pair: &JoinPair<'_>,
    emit: &mut BatchVisitor<'_>,
) -> Result<Option<bool>> {
    let Some(left_leaf) = column_leaf(left, &hash.left, view, inputs, sources)? else {
        return Ok(None);
    };
    let Some(right_leaf) = column_leaf(right, &hash.right, view, inputs, sources)? else {
        return Ok(None);
    };
    let budget = context.spill_budget.cloned().unwrap_or_default();
    let starting_spill = budget.get();
    let mut peak_spill = starting_spill;
    let mut partitions = Partitions::new(budget.clone());
    let mut logical = [[0usize; PARTITIONS]; 2];
    let mut frame_count = 0usize;
    let mut read_count = 0usize;
    let mut output_count = 0usize;
    let mut build_materialized = 0usize;
    let mut probe_materialized = 0usize;
    let mut joined_materialized = 0usize;
    for (right_side, leaf) in [(false, &left_leaf), (true, &right_leaf)] {
        view.for_each_batch(
            leaf.name,
            &leaf.stored,
            cancel,
            Some(&leaf.projection),
            &|_, _| true,
            &[],
            &mut |batch| {
                check_cancel(cancel)?;
                if batch.rows() > crate::batch::BATCH_ROWS {
                    return Err(temporary("external join input batch exceeds row limit"));
                }
                let mut selections: [Vec<usize>; PARTITIONS] = std::array::from_fn(|_| Vec::new());
                for row in 0..batch.rows() {
                    check_cancel(cancel)?;
                    let batch_row = batch.row(row);
                    let key = batch_hash_key(batch_row, &leaf.keys)?;
                    let mut hasher = DefaultHasher::new();
                    key.hash(&mut hasher);
                    let index = hasher.finish() as usize % PARTITIONS;
                    let mut bytes = RECORD_HEADER + 4 + leaf.columns.len();
                    for &column in &leaf.columns {
                        if !batch_row.value(column)?.is_null() {
                            bytes += 8;
                        }
                    }
                    logical[usize::from(right_side)][index] =
                        logical[usize::from(right_side)][index].saturating_add(bytes);
                    selections[index].push(row);
                }
                for (index, rows) in selections.iter().enumerate() {
                    if rows.is_empty() {
                        continue;
                    }
                    check_cancel(cancel)?;
                    let frame = encode_columns(&batch, &leaf.columns, rows)?;
                    partitions.write_record(right_side, index, COLUMN_MAGIC, &frame)?;
                    peak_spill = peak_spill.max(budget.get());
                    #[cfg(test)]
                    if FAIL_COLUMN_AFTER_WRITE.with(|fail| fail.replace(false)) {
                        return Err(Error::resource("injected column spill resource failure"));
                    }
                    frame_count += 1;
                }
                Ok(true)
            },
        )?;
    }
    partitions.finish_writers()?;
    let output_schema = schema(&sources[left.start..right.end]);
    for (index, (&left_bytes, &right_bytes)) in logical[0].iter().zip(&logical[1]).enumerate() {
        let build_right = right_bytes < left_bytes;
        let stage = SharedCell::new("cancel");
        let result = (|| -> Result<bool> {
            check_cancel(cancel)?;
            let (build_leaf, probe_leaf, build_keys, probe_keys) = if build_right {
                (&right_leaf, &left_leaf, &hash.right, &hash.left)
            } else {
                (&left_leaf, &right_leaf, &hash.left, &hash.right)
            };
            let mut build_rows = Vec::new();
            let mut build_bytes = 0usize;
            stage.set("read_build");
            read_columns_observed(
                &partitions.side(build_right)[index],
                &build_leaf.output,
                cancel,
                &mut |batch| {
                    read_count += 1;
                    for offset in 0..batch.rows() {
                        check_cancel(cancel)?;
                        let row = (0..build_leaf.output.fields.len())
                            .map(|i| batch.row(offset).value(i).map(|v| v.into_cell()))
                            .collect::<Result<Row>>()?;
                        push(&mut build_rows, row, &mut build_bytes)?;
                        build_materialized += 1;
                    }
                    Ok(true)
                },
            )?;
            let workspace = build_rows.iter().fold(0usize, |n, row| {
                n.saturating_add(hash_row_charge(row, build_keys))
            });
            stage.set("build_hash");
            let table = build_hash(
                &build_rows,
                build_keys,
                &build_leaf.output,
                build_bytes,
                MAX_JOIN_BUILD_BYTES.saturating_sub(workspace),
                cancel,
            )?;
            let mut output = crate::batch::DataBatch::new_gather(&output_schema)?;
            let mut output_bytes = 0usize;
            stage.set("read_probe");
            let completed = read_columns_observed(
                &partitions.side(!build_right)[index],
                &probe_leaf.output,
                cancel,
                &mut |batch| {
                    read_count += 1;
                    for offset in 0..batch.rows() {
                        check_cancel(cancel)?;
                        let probe = batch.row(offset);
                        let Some(key) = batch_hash_key(probe, probe_keys)? else {
                            continue;
                        };
                        let Some(matches) = table.get(&key) else {
                            continue;
                        };
                        let probe_row = (0..probe_leaf.output.fields.len())
                            .map(|i| probe.value(i).map(|v| v.into_cell()))
                            .collect::<Result<Row>>()?;
                        probe_materialized += 1;
                        for &position in matches {
                            check_cancel(cancel)?;
                            let build = &build_rows[position];
                            let (l, r) = if build_right {
                                (&probe_row, build)
                            } else {
                                (build, &probe_row)
                            };
                            if let Some(row) = pair(l, r, false)? {
                                joined_materialized += 1;
                                let charge = row_size(&row).saturating_mul(3);
                                if charge > crate::batch::BATCH_BYTES {
                                    return Err(Error::resource(
                                        "external join column output exceeds budget",
                                    ));
                                }
                                if output.rows() > 0
                                    && (output.rows() == crate::batch::BATCH_ROWS
                                        || charge
                                            > crate::batch::BATCH_BYTES
                                                .saturating_sub(output_bytes))
                                {
                                    if !emit_probe(&stage, "emit_output", || emit(&output))? {
                                        return Ok(false);
                                    }
                                    output_count += 1;
                                    output = crate::batch::DataBatch::new_gather(&output_schema)?;
                                    output_bytes = 0;
                                }
                                output.push_join_match(probe, None, build, build_right)?;
                                output_bytes += charge;
                            }
                        }
                    }
                    Ok(true)
                },
            )?;
            if !completed {
                return Ok(false);
            }
            if output.rows() > 0 {
                if !emit_probe(&stage, "emit_output", || emit(&output))? {
                    return Ok(false);
                }
                output_count += 1;
            }
            Ok(true)
        })();
        if !result? {
            return Ok(Some(false));
        }
    }
    #[cfg(test)]
    COLUMN_TRACE.with(|trace| {
        let (w, r, o) = trace.get();
        trace.set((w + frame_count, r + read_count, o + output_count));
    });
    #[cfg(test)]
    let physical_bytes = partitions.reservation.bytes();
    drop(partitions);
    #[cfg(test)]
    COLUMN_BYTES.with(|trace| {
        trace.set((
            physical_bytes,
            logical.iter().flatten().sum(),
            starting_spill,
            peak_spill,
            budget.get(),
        ))
    });
    Ok(Some(true))
}

#[cfg(test)]
fn read(
    partition: &Partition,
    cancel: &AtomicBool,
    emit: &mut dyn FnMut(Row) -> Result<bool>,
) -> Result<bool> {
    read_observed(partition, cancel, emit)
}
fn read_observed(
    partition: &Partition,
    cancel: &AtomicBool,
    emit: &mut dyn FnMut(Row) -> Result<bool>,
) -> Result<bool> {
    let stage = SharedCell::new("cancel");
    let current_offset = SharedCell::new(None);
    (|| -> Result<bool> {
        stage.set("cancel");
        check_cancel(cancel)?;
        if !partition.created {
            return Ok(true);
        }
        stage.set("open_read");
        let file = File::open(&partition.path).map_err(temporary)?;
        stage.set("metadata");
        if file.metadata().map_err(temporary)?.len() != partition.bytes as u64 {
            return Err(temporary("external join partition length mismatch"));
        }
        let mut reader = BufReader::new(file);
        let mut frame_offset = 0usize;
        loop {
            stage.set("cancel");
            check_cancel(cancel)?;
            stage.set("read_header");
            current_offset.set(Some(frame_offset));
            let mut header = [0u8; RECORD_HEADER];
            if reader.read(&mut header[..1]).map_err(temporary)? == 0 {
                return Ok(true);
            }
            reader.read_exact(&mut header[1..]).map_err(temporary)?;
            if header[..4] != RECORD_MAGIC {
                return Err(temporary("invalid external join record magic or version"));
            }
            let length = u32::from_be_bytes(header[4..8].try_into().unwrap()) as usize;
            if length > MAX_RESULT {
                return Err(temporary("external join record exceeds 4 MiB"));
            }
            stage.set("read_payload");
            let mut encoded = vec![0; length];
            reader.read_exact(&mut encoded).map_err(temporary)?;
            stage.set("checksum");
            let checksum = u32::from_be_bytes(header[8..12].try_into().unwrap());
            if crc32fast::hash(&encoded) != checksum {
                return Err(temporary("external join record checksum mismatch"));
            }
            stage.set("decode");
            let row = codec::decode(&encoded).map_err(|error| temporary(error.message))?;
            frame_offset = frame_offset.saturating_add(RECORD_HEADER + length);
            stage.set("downstream");
            let delivered = emit(row)?;
            if !delivered {
                return Ok(false);
            }
        }
    })()
}

type JoinPair<'a> = dyn Fn(&Row, &Row, bool) -> Result<Option<Row>> + 'a;

#[allow(clippy::too_many_arguments)]
pub(super) fn execute(
    left: &Node,
    right: &Node,
    mode: Mode,
    hash: &HashPlan,
    view: &View<'_>,
    context: EvalContext<'_>,
    cancel: &AtomicBool,
    depth: usize,
    cache_candidate_scans: bool,
    independent_subqueries: bool,
    execute_derived: Option<&DerivedExecutor<'_>>,
    execute_system: &SystemExecutor<'_>,
    inputs: &[Input<'_>],
    scan_stats: &[Option<ScanStats>],
    sources: &[Source],
    pairs: &SharedCell<usize>,
    pair_bytes: &SharedCell<usize>,
    inherited_filters: &[&ProbePrefilter<'_>],
    build_spill: Option<BuildSpill>,
    pair: &JoinPair<'_>,
    emit: &mut RowVisitor<'_>,
) -> Result<bool> {
    #[cfg(test)]
    EXTERNAL_JOIN_TRACE.with(|count| count.set(count.get() + 1));
    let (mut partitions, completed_side, completed_rows) = match build_spill {
        Some(spill) => (spill.partitions, Some(spill.right), spill.rows),
        None => (
            Partitions::new(context.spill_budget.cloned().unwrap_or_default()),
            None,
            0,
        ),
    };
    #[cfg(not(test))]
    let _ = completed_rows;
    #[cfg(test)]
    EXTERNAL_COMPLETED_SIDE_TRACE.with(|trace| trace.borrow_mut().push(completed_side));
    #[cfg(test)]
    let mut input_rows = [0usize; 2];
    for (right_side, node, columns) in [(false, left, &hash.left), (true, right, &hash.right)] {
        if completed_side == Some(right_side) {
            #[cfg(test)]
            {
                input_rows[usize::from(right_side)] = completed_rows;
            }
            continue;
        }
        execute_node(
            false,
            node,
            None,
            view,
            context,
            cancel,
            depth,
            cache_candidate_scans,
            independent_subqueries,
            false,
            execute_derived,
            execute_system,
            inputs,
            scan_stats,
            sources,
            pairs,
            pair_bytes,
            &routed_filters(inherited_filters, node),
            &mut |(_, row)| {
                #[cfg(test)]
                {
                    input_rows[usize::from(right_side)] += 1;
                }
                let key = hash_key(&row, columns)?;
                partitions.write(right_side, &key, &row)?;
                #[cfg(test)]
                if !inherited_filters.is_empty()
                    && input_rows[usize::from(right_side)] >= 10
                    && FAIL_CASCADE_PARTITION.with(|fail| fail.replace(false))
                {
                    FAILED_CASCADE_BYTES.with(|bytes| bytes.set(partitions.reservation.bytes()));
                    FAILED_CASCADE_FILES.with(|paths| {
                        paths.borrow_mut().extend(
                            partitions
                                .left
                                .iter()
                                .chain(&partitions.right)
                                .filter(|partition| partition.created)
                                .map(|partition| partition.path.clone()),
                        );
                    });
                    return Err(temporary("injected cascade partition failure"));
                }
                Ok(true)
            },
        )?;
    }
    partitions.finish_writers()?;
    #[cfg(test)]
    {
        let bytes = [
            partitions.left.iter().map(|p| p.bytes).sum::<usize>(),
            partitions.right.iter().map(|p| p.bytes).sum::<usize>(),
        ];
        EXTERNAL_PARTITION_TRACE.with(|trace| {
            trace
                .borrow_mut()
                .push((input_rows[0], input_rows[1], bytes[0], bytes[1]))
        });
    }

    for index in 0..PARTITIONS {
        let build_right = partitions.right[index].bytes < partitions.left[index].bytes;
        let stage = SharedCell::new("read_build");
        let result = (|| -> Result<bool> {
            let (build_columns, probe_columns) = if build_right {
                (&hash.right, &hash.left)
            } else {
                (&hash.left, &hash.right)
            };
            let mut build_rows = Vec::new();
            let mut build_bytes = 0usize;
            read_observed(&partitions.side(build_right)[index], cancel, &mut |row| {
                push(&mut build_rows, row, &mut build_bytes)?;
                Ok(true)
            })?;
            let build_node = if build_right { right } else { left };
            let build_schema = schema(&sources[build_node.start..build_node.end]);
            let workspace = build_rows.iter().fold(0usize, |total, row| {
                total.saturating_add(hash_row_charge(row, build_columns))
            });
            stage.set("build_hash");
            let table = build_hash(
                &build_rows,
                build_columns,
                &build_schema,
                build_bytes,
                MAX_JOIN_BUILD_BYTES.saturating_sub(workspace),
                cancel,
            )?;
            let mut matched = vec![false; build_rows.len()];
            stage.set("read_probe");
            let completed = read_observed(
                &partitions.side(!build_right)[index],
                cancel,
                &mut |probe| {
                    let mut any = false;
                    let key = hash_key(&probe, probe_columns)?;
                    if let Some(key) = key
                        && let Some(bucket) = table.get(&key)
                    {
                        for &position in bucket {
                            let build = &build_rows[position];
                            let (left_row, right_row) = if build_right {
                                (&probe, build)
                            } else {
                                (build, &probe)
                            };
                            if let Some(row) = pair(left_row, right_row, false)? {
                                any = true;
                                matched[position] = true;
                                let delivered = emit_probe(&stage, "emit_matched", || {
                                    emit((String::new(), row))
                                })?;
                                if !delivered {
                                    return Ok(false);
                                }
                            }
                        }
                    }
                    let preserve_probe = if build_right {
                        matches!(mode, Mode::Left | Mode::Full)
                    } else {
                        matches!(mode, Mode::Right | Mode::Full)
                    };
                    if !any && preserve_probe {
                        let row = if build_right {
                            let mut row = probe;
                            row.extend(std::iter::repeat_n(Cell::Null, right.width));
                            row
                        } else {
                            let mut row = vec![Cell::Null; left.width];
                            row.extend(probe);
                            row
                        };
                        let result = emit_probe(&stage, "emit_unmatched_probe", || {
                            emit((String::new(), row))
                        });
                        return result;
                    }
                    Ok(true)
                },
            )?;
            if !completed {
                return Ok(false);
            }
            stage.set("emit_unmatched_build");
            let preserve_build = if build_right {
                matches!(mode, Mode::Right | Mode::Full)
            } else {
                matches!(mode, Mode::Left | Mode::Full)
            };
            if preserve_build {
                for (build, matched) in build_rows.into_iter().zip(matched) {
                    if matched {
                        continue;
                    }
                    check_cancel(cancel)?;
                    let row = if build_right {
                        let mut row = vec![Cell::Null; left.width];
                        row.extend(build);
                        row
                    } else {
                        let mut row = build;
                        row.extend(std::iter::repeat_n(Cell::Null, right.width));
                        row
                    };
                    let result = emit((String::new(), row));
                    if !result? {
                        return Ok(false);
                    }
                }
            }
            Ok(true)
        })();
        if !result? {
            return Ok(false);
        }
    }
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shared_partition_interface_distinguishes_budget_and_cancel() {
        let budget = SpillBudget::default();
        let cancel = AtomicBool::new(false);
        let key = vec![Key::Int(7)];
        let row = vec![Cell::Int(7)];
        {
            let mut partitions = Partitions::new(budget.clone());
            assert!(
                partitions
                    .write_key(false, Some(&key), &row, &cancel)
                    .is_ok()
            );
            partitions.finish_writers().unwrap();
            let mut seen = Vec::new();
            for index in 0..partitions.count() {
                partitions
                    .read_partition(false, index, &cancel, &mut |row| {
                        seen.push(row);
                        Ok(true)
                    })
                    .unwrap();
            }
            assert_eq!(seen, vec![row.clone()]);
            cancel.store(true, AtomicOrdering::Release);
            assert!(
                matches!(partitions.write_key(true, Some(&key), &row, &cancel), Err(PartitionWriteError::Failure(error)) if error.code == 1317)
            );
            assert_eq!(
                partitions
                    .read_partition(false, 0, &cancel, &mut |_| Ok(true))
                    .unwrap_err()
                    .code,
                1317
            );
        }
        assert_eq!(budget.get(), 0);
        budget.set(MAX_SPILL_BYTES);
        cancel.store(false, AtomicOrdering::Release);
        {
            let mut partitions = Partitions::new(budget.clone());
            assert!(matches!(
                partitions.write_key(false, Some(&key), &row, &cancel),
                Err(PartitionWriteError::Exhausted)
            ));
        }
        assert_eq!(budget.get(), MAX_SPILL_BYTES);
    }

    #[test]
    fn column_frame_roundtrip_corruption_io_cancel_and_budget() {
        let mut schema = schema(&[]);
        let mut field = row_key_field();
        field.kind = Kind::Int;
        schema.fields = vec![field.clone(), field];
        let mut batch = crate::batch::DataBatch::new_gather(&schema).unwrap();
        for row in [[Cell::Int(-1), Cell::Null], [Cell::Int(2), Cell::Int(7)]] {
            for (column, value) in row.iter().enumerate() {
                batch.push_projected_value(column, value).unwrap();
            }
            batch.finish_projected_row();
        }
        let frame = encode_columns(&batch, &[0, 1], &[1, 0]).unwrap();
        let restored = decode_columns(&frame, &schema).unwrap();
        assert_eq!(restored.row(0).value(0).unwrap().into_cell(), Cell::Int(2));
        assert_eq!(restored.row(1).value(1).unwrap().into_cell(), Cell::Null);
        let budget = SpillBudget::default();
        budget.set(19);
        let mut partitions = Partitions::new(budget.clone());
        partitions
            .write_record(false, 0, COLUMN_MAGIC, &frame)
            .unwrap();
        partitions.finish_writers().unwrap();
        let path = partitions.left[0].path.clone();
        let original = std::fs::read(&path).unwrap();
        let mut count = 0;
        assert!(
            read_columns(
                &partitions.left[0],
                &schema,
                &AtomicBool::new(false),
                &mut |batch| {
                    count += batch.rows();
                    Ok(true)
                }
            )
            .unwrap()
        );
        assert_eq!(count, 2);
        assert!(
            !read_columns(
                &partitions.left[0],
                &schema,
                &AtomicBool::new(false),
                &mut |_| Ok(false)
            )
            .unwrap()
        );
        let mut corrupt = original.clone();
        corrupt[RECORD_HEADER] ^= 1;
        std::fs::write(&path, corrupt).unwrap();
        assert!(
            read_columns(
                &partitions.left[0],
                &schema,
                &AtomicBool::new(false),
                &mut |_| Ok(true)
            )
            .is_err()
        );
        std::fs::remove_file(&path).unwrap();
        assert_eq!(
            read_columns(
                &partitions.left[0],
                &schema,
                &AtomicBool::new(false),
                &mut |_| Ok(true)
            )
            .unwrap_err()
            .code,
            1105
        );
        assert_eq!(
            read_columns(
                &partitions.left[0],
                &schema,
                &AtomicBool::new(true),
                &mut |_| Ok(true)
            )
            .unwrap_err()
            .code,
            1317
        );
        drop(partitions);
        assert_eq!(budget.get(), 19);
        let mut bad = frame.clone();
        bad[0..4].copy_from_slice(&u32::MAX.to_be_bytes());
        assert!(decode_columns(&bad, &schema).is_err());
        let mut partitions = Partitions::new(budget.clone());
        let occupied = partitions.left[0].path.clone();
        std::fs::write(&occupied, b"owned").unwrap();
        assert_eq!(
            partitions
                .write_record(false, 0, COLUMN_MAGIC, &frame)
                .unwrap_err()
                .code,
            1105
        );
        drop(partitions);
        assert_eq!(budget.get(), 19);
        assert_eq!(std::fs::read(&occupied).unwrap(), b"owned");
        std::fs::remove_file(occupied).unwrap();
        budget.set(MAX_SPILL_BYTES);
        let mut partitions = Partitions::new(budget.clone());
        assert_eq!(
            partitions
                .write_record(false, 0, COLUMN_MAGIC, &frame)
                .unwrap_err()
                .code,
            1037
        );
        drop(partitions);
        assert_eq!(budget.get(), MAX_SPILL_BYTES);
    }

    fn paths(partitions: &Partitions) -> Vec<PathBuf> {
        partitions
            .left
            .iter()
            .chain(&partitions.right)
            .map(|partition| partition.path.clone())
            .collect()
    }

    #[test]
    fn build_spill_cancel_during_drain_removes_files_and_restores_budget() {
        let cancel = AtomicBool::new(false);
        let budget = SpillBudget::default();
        budget.set(19);
        let mut spill = BuildSpill {
            partitions: Partitions::new(budget.clone()),
            right: false,
            rows: 0,
        };
        let paths = paths(&spill.partitions);
        let rows = vec![vec![Cell::Int(1)]; 3];
        let result: Result<()> = (|| {
            for (index, row) in rows.iter().enumerate() {
                if index == 1 {
                    assert!(budget.get() > 19);
                    assert!(paths.iter().any(|path| path.exists()));
                    cancel.store(true, AtomicOrdering::Release);
                }
                spill.write(row, &[0], &cancel)?;
            }
            Ok(())
        })();
        assert_eq!(result.unwrap_err().code, 1317);
        assert_eq!(spill.rows, 1);
        drop(spill);
        assert!(paths.iter().all(|path| !path.exists()));
        assert_eq!(budget.get(), 19);
    }

    #[test]
    fn sparse_partitions_are_created_on_first_write_and_empty_reads_cancel() {
        let cancel = AtomicBool::new(false);
        let budget = SpillBudget::default();
        let mut partitions = Partitions::new(budget.clone());
        assert!(
            partitions
                .left
                .iter()
                .chain(&partitions.right)
                .all(|p| !p.created)
        );
        assert!(read(&partitions.right[0], &cancel, &mut |_| unreachable!()).unwrap());
        cancel.store(true, AtomicOrdering::Release);
        assert_eq!(
            read(&partitions.right[0], &cancel, &mut |_| unreachable!())
                .unwrap_err()
                .code,
            1317
        );
        cancel.store(false, AtomicOrdering::Release);
        let key = Some(HashKey::Scalar(Key::Int(1)));
        partitions.write(false, &key, &vec![Cell::Int(1)]).unwrap();
        partitions.write(false, &key, &vec![Cell::Int(2)]).unwrap();
        assert_eq!(partitions.left.iter().filter(|p| p.created).count(), 1);
        assert!(partitions.right.iter().all(|p| !p.created));
        let path = partitions
            .left
            .iter()
            .find(|p| p.created)
            .unwrap()
            .path
            .clone();
        assert!(path.exists());
        partitions.finish_writers().unwrap();
        let partition = partitions.left.iter().find(|p| p.created).unwrap();
        let mut rows = Vec::new();
        read(partition, &cancel, &mut |row| {
            rows.push(row);
            Ok(true)
        })
        .unwrap();
        assert_eq!(rows, vec![vec![Cell::Int(1)], vec![Cell::Int(2)]]);
        drop(partitions);
        assert!(!path.exists());
        assert_eq!(budget.get(), 0);
    }

    #[test]
    fn failed_create_does_not_remove_a_file_owned_by_someone_else() {
        let budget = SpillBudget::default();
        let mut partitions = Partitions::new(budget.clone());
        let key = Some(HashKey::Scalar(Key::Int(1)));
        let mut hasher = DefaultHasher::new();
        key.hash(&mut hasher);
        let index = hasher.finish() as usize % PARTITIONS;
        let path = partitions.left[index].path.clone();
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
            .unwrap();
        file.write_all(b"existing").unwrap();
        drop(file);
        assert_eq!(
            partitions
                .write(false, &key, &vec![Cell::Int(1)])
                .unwrap_err()
                .code,
            1105
        );
        drop(partitions);
        assert_eq!(std::fs::read(&path).unwrap(), b"existing");
        assert_eq!(budget.get(), 0);
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn early_stop_and_cancel_remove_partitions_and_release_budget() {
        let cancel = AtomicBool::new(false);
        let budget = SpillBudget::default();
        let mut partitions = Partitions::new(budget.clone());
        for key in 0..4 {
            partitions
                .write(
                    false,
                    &Some(HashKey::Scalar(Key::Int(key))),
                    &vec![Cell::Int(key)],
                )
                .unwrap();
        }
        partitions.finish_writers().unwrap();
        let paths = paths(&partitions);
        assert!(budget.get() > 0);
        let partition = partitions
            .left
            .iter()
            .find(|partition| partition.bytes > 0)
            .unwrap();
        let mut seen = 0;
        assert!(
            !read(partition, &cancel, &mut |_| {
                seen += 1;
                Ok(false)
            })
            .unwrap()
        );
        assert_eq!(seen, 1);
        cancel.store(true, AtomicOrdering::Release);
        assert_eq!(
            read(partition, &cancel, &mut |_| Ok(true))
                .unwrap_err()
                .code,
            1317
        );
        drop(partitions);
        assert!(paths.iter().all(|path| !path.exists()));
        assert_eq!(budget.get(), 0);
    }

    #[test]
    fn spill_budget_failure_cleans_files_and_preserves_other_charges() {
        let budget = SpillBudget::default();
        let mut partitions = Partitions::new(budget.clone());
        partitions
            .write(
                false,
                &Some(HashKey::Scalar(Key::Int(1))),
                &vec![Cell::Int(1)],
            )
            .unwrap();
        assert!(partitions.left.iter().any(|partition| partition.created));
        let other_charges = MAX_SPILL_BYTES - partitions.reservation.bytes();
        budget.set(MAX_SPILL_BYTES);
        let paths = paths(&partitions);
        assert_eq!(
            partitions
                .write(
                    false,
                    &Some(HashKey::Scalar(Key::Int(1))),
                    &vec![Cell::Int(1)]
                )
                .unwrap_err()
                .code,
            1037
        );
        drop(partitions);
        assert!(paths.iter().all(|path| !path.exists()));
        assert_eq!(budget.get(), other_charges);
    }

    #[test]
    fn binary_rows_round_trip_and_corruption_fails_closed() {
        let budget = SpillBudget::default();
        let mut partitions = Partitions::new(budget.clone());
        let key = Some(HashKey::Scalar(Key::Int(1)));
        let row = vec![
            Cell::Null,
            Cell::Int(-9),
            Cell::UInt(u64::MAX),
            Cell::Float(-1.25),
            Cell::Decimal("-12.30".into()),
            Cell::Date("2020-01-02".into()),
            Cell::DateTime("2020-01-02 03:04:05".into()),
            Cell::Timestamp("2020-01-02 03:04:05".into()),
            Cell::Time(-42),
            Cell::Json("{\"x\":1}".into()),
            Cell::Text("你好".into()),
            Cell::Binary(vec![0, 255]),
            Cell::Vector(vec![1.25, -2.0]),
            Cell::Vector64(vec![3.25, -4.0]),
        ];
        partitions.write(false, &key, &row).unwrap();
        partitions.finish_writers().unwrap();
        let partition = partitions.left.iter().find(|p| p.created).unwrap();
        let original = std::fs::read(&partition.path).unwrap();
        let mut actual = Vec::new();
        read(partition, &AtomicBool::new(false), &mut |row| {
            actual.push(row);
            Ok(true)
        })
        .unwrap();
        assert_eq!(actual, vec![row]);
        for index in [0, 4, 8, RECORD_HEADER] {
            let mut corrupted = original.clone();
            corrupted[index] ^= 1;
            std::fs::write(&partition.path, corrupted).unwrap();
            assert!(read(partition, &AtomicBool::new(false), &mut |_| Ok(true)).is_err());
        }
        for length in [0, 1, RECORD_HEADER - 1, original.len() - 1] {
            std::fs::write(&partition.path, &original[..length]).unwrap();
            assert!(read(partition, &AtomicBool::new(false), &mut |_| Ok(true)).is_err());
        }
        let paths = paths(&partitions);
        drop(partitions);
        assert!(paths.iter().all(|path| !path.exists()));
        assert_eq!(budget.get(), 0);
    }
}
