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
static TEMP_SEQUENCE: AtomicU64 = AtomicU64::new(0);

#[cfg(test)]
thread_local! {
    pub(super) static FAIL_CASCADE_PARTITION: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    pub(super) static FAILED_CASCADE_BYTES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

fn temporary(error: impl std::fmt::Display) -> Error {
    Error::new(
        1105,
        "HY000",
        format!("external join temporary storage failure: {error}"),
    )
}

struct Partition {
    path: PathBuf,
    bytes: usize,
    writer: Option<BufWriter<File>>,
    created: bool,
}

struct Partitions {
    left: Vec<Partition>,
    right: Vec<Partition>,
    budget: SpillBudget,
    spilled: usize,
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
        self.budget
            .set(self.budget.get().saturating_sub(self.spilled));
    }
}

impl Partitions {
    fn new(budget: SpillBudget) -> Self {
        let id = TEMP_SEQUENCE.fetch_add(1, AtomicOrdering::Relaxed);
        let prefix = std::env::temp_dir().join(format!("mors-join-{}-{id}", std::process::id()));
        let mut result = Self {
            left: Vec::with_capacity(PARTITIONS),
            right: Vec::with_capacity(PARTITIONS),
            budget,
            spilled: 0,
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
        let charge = encoded.len().saturating_add(RECORD_HEADER);
        let Some(next_budget) = self.budget.get().checked_add(charge) else {
            return Err(Error::resource(
                "external join exceeds 512 MiB spill budget",
            ));
        };
        if next_budget > MAX_SPILL_BYTES {
            return Err(Error::resource(
                "external join exceeds 512 MiB spill budget",
            ));
        }
        self.spilled += charge;
        self.budget.set(next_budget);
        let partition = &mut self.side_mut(right)[index];
        if !partition.created {
            let mut options = OpenOptions::new();
            options.write(true).create_new(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                options.mode(0o600);
            }
            let file = options.open(&partition.path).map_err(temporary)?;
            partition.created = true;
            partition.writer = Some(BufWriter::new(file));
        }
        partition.bytes = partition.bytes.saturating_add(charge);
        let writer = partition
            .writer
            .as_mut()
            .expect("external join writer closed");
        writer
            .write_all(&RECORD_MAGIC)
            .and_then(|_| writer.write_all(&(encoded.len() as u32).to_be_bytes()))
            .and_then(|_| writer.write_all(&crc32fast::hash(&encoded).to_be_bytes()))
            .and_then(|_| writer.write_all(&encoded))
            .map_err(temporary)
    }

    fn finish_writers(&mut self) -> Result<()> {
        for right in [false, true] {
            for partition in self.side_mut(right) {
                if let Some(mut writer) = partition.writer.take() {
                    writer.flush().map_err(temporary)?;
                }
            }
        }
        Ok(())
    }
}

fn read(
    partition: &Partition,
    cancel: &AtomicBool,
    emit: &mut dyn FnMut(Row) -> Result<bool>,
) -> Result<bool> {
    check_cancel(cancel)?;
    if !partition.created {
        return Ok(true);
    }
    let file = File::open(&partition.path).map_err(temporary)?;
    if file.metadata().map_err(temporary)?.len() != partition.bytes as u64 {
        return Err(temporary("external join partition length mismatch"));
    }
    let mut reader = BufReader::new(file);
    loop {
        check_cancel(cancel)?;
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
        let mut encoded = vec![0; length];
        reader.read_exact(&mut encoded).map_err(temporary)?;
        let checksum = u32::from_be_bytes(header[8..12].try_into().unwrap());
        if crc32fast::hash(&encoded) != checksum {
            return Err(temporary("external join record checksum mismatch"));
        }
        let row = codec::decode(&encoded).map_err(|error| temporary(error.message))?;
        if !emit(row)? {
            return Ok(false);
        }
    }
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
    execute_derived: Option<&DerivedExecutor<'_>>,
    execute_system: &SystemExecutor<'_>,
    inputs: &[Input<'_>],
    scan_stats: &[Option<ScanStats>],
    sources: &[Source],
    pairs: &SharedCell<usize>,
    pair_bytes: &SharedCell<usize>,
    inherited_prefilter: Option<&ProbePrefilter<'_>>,
    pair: &JoinPair<'_>,
    emit: &mut RowVisitor<'_>,
) -> Result<bool> {
    #[cfg(test)]
    EXTERNAL_JOIN_TRACE.with(|count| count.set(count.get() + 1));
    let budget = context.spill_budget.cloned().unwrap_or_default();
    let mut partitions = Partitions::new(budget);
    let collect = join_diag_enabled();
    let mut input_rows = [0usize; 2];
    for (right_side, node, columns) in [(false, left, &hash.left), (true, right, &hash.right)] {
        execute_node(
            node,
            None,
            view,
            context,
            cancel,
            depth,
            cache_candidate_scans,
            false,
            execute_derived,
            execute_system,
            inputs,
            scan_stats,
            sources,
            pairs,
            pair_bytes,
            routed_filter(inherited_prefilter, node),
            &mut |(_, row)| {
                if collect || cfg!(test) {
                    input_rows[usize::from(right_side)] += 1;
                }
                let key = hash_key(&row, columns)?;
                partitions.write(right_side, &key, &row)?;
                #[cfg(test)]
                if inherited_prefilter.is_some()
                    && input_rows[usize::from(right_side)] >= 10
                    && FAIL_CASCADE_PARTITION.with(|fail| fail.replace(false))
                {
                    FAILED_CASCADE_BYTES.with(|bytes| bytes.set(partitions.spilled));
                    return Err(temporary("injected cascade partition failure"));
                }
                Ok(true)
            },
        )?;
    }
    partitions.finish_writers()?;
    if collect || cfg!(test) {
        let bytes = [
            partitions.left.iter().map(|p| p.bytes).sum::<usize>(),
            partitions.right.iter().map(|p| p.bytes).sum::<usize>(),
        ];
        #[cfg(test)]
        EXTERNAL_PARTITION_TRACE.with(|trace| {
            trace
                .borrow_mut()
                .push((input_rows[0], input_rows[1], bytes[0], bytes[1]))
        });
        if collect {
            use std::io::Write;
            let aliases = |node: &Node| {
                sources[node.start..node.end]
                    .iter()
                    .map(|s| s.alias.as_str())
                    .collect::<Vec<_>>()
            };
            let record = serde_json::json!({"event":"join_external_partition", "left":aliases(left), "right":aliases(right), "left_rows":input_rows[0], "right_rows":input_rows[1], "left_logical_bytes":bytes[0], "right_logical_bytes":bytes[1]});
            let _ = writeln!(std::io::stderr().lock(), "join_external_partition {record}");
        }
    }
    if std::env::var_os("MORS_BATCH_OPERATOR_TRACE").is_some() {
        eprintln!(
            "join_spill_partitions left={} right={}",
            partitions.left.iter().filter(|p| p.created).count(),
            partitions.right.iter().filter(|p| p.created).count()
        );
    }

    for index in 0..PARTITIONS {
        let build_right = partitions.right[index].bytes < partitions.left[index].bytes;
        let (build_columns, probe_columns) = if build_right {
            (&hash.right, &hash.left)
        } else {
            (&hash.left, &hash.right)
        };
        let mut build_rows = Vec::new();
        let mut build_bytes = 0usize;
        read(&partitions.side(build_right)[index], cancel, &mut |row| {
            push(&mut build_rows, row, &mut build_bytes)?;
            Ok(true)
        })?;
        let build_node = if build_right { right } else { left };
        let build_schema = schema(&sources[build_node.start..build_node.end]);
        let workspace = build_rows.iter().fold(0usize, |total, row| {
            total.saturating_add(hash_row_charge(row, build_columns))
        });
        let table = build_hash(
            &build_rows,
            build_columns,
            &build_schema,
            build_bytes,
            MAX_JOIN_BUILD_BYTES.saturating_sub(workspace),
            cancel,
        )?;
        let mut matched = vec![false; build_rows.len()];
        let completed = read(
            &partitions.side(!build_right)[index],
            cancel,
            &mut |probe| {
                let mut any = false;
                if let Some(key) = hash_key(&probe, probe_columns)?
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
                            if !emit((String::new(), row))? {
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
                    return emit((String::new(), row));
                }
                Ok(true)
            },
        )?;
        if !completed {
            return Ok(false);
        }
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
                if !emit((String::new(), row))? {
                    return Ok(false);
                }
            }
        }
    }
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn paths(partitions: &Partitions) -> Vec<PathBuf> {
        partitions
            .left
            .iter()
            .chain(&partitions.right)
            .map(|partition| partition.path.clone())
            .collect()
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
        let other_charges = MAX_SPILL_BYTES - partitions.spilled;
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
