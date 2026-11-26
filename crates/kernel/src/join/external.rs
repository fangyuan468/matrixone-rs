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
const MAX_SPILL_BYTES: usize = 256 * 1024 * 1024;
static TEMP_SEQUENCE: AtomicU64 = AtomicU64::new(0);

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
        let encoded = serde_json::to_vec(row).map_err(temporary)?;
        if encoded.len() > MAX_RESULT {
            return Err(Error::resource("external join row exceeds 4 MiB"));
        }
        let charge = encoded.len().saturating_add(8);
        self.spilled = self.spilled.saturating_add(charge);
        self.budget.set(self.budget.get().saturating_add(charge));
        if self.budget.get() > MAX_SPILL_BYTES {
            return Err(Error::resource(
                "external join exceeds 256 MiB spill budget",
            ));
        }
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
            .write_all(&(encoded.len() as u64).to_be_bytes())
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
    let mut reader = BufReader::new(File::open(&partition.path).map_err(temporary)?);
    loop {
        check_cancel(cancel)?;
        let mut length = [0u8; 8];
        if reader.read(&mut length[..1]).map_err(temporary)? == 0 {
            return Ok(true);
        }
        reader.read_exact(&mut length[1..]).map_err(temporary)?;
        let length = usize::try_from(u64::from_be_bytes(length))
            .map_err(|_| bad("invalid external join record length"))?;
        if length > MAX_RESULT {
            return Err(temporary("external join record exceeds 4 MiB"));
        }
        let mut encoded = vec![0; length];
        reader.read_exact(&mut encoded).map_err(temporary)?;
        let row = serde_json::from_slice(&encoded).map_err(temporary)?;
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
    pair: &JoinPair<'_>,
    emit: &mut RowVisitor<'_>,
) -> Result<bool> {
    let budget = context.spill_budget.cloned().unwrap_or_default();
    let mut partitions = Partitions::new(budget);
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
            None,
            &mut |(_, row)| {
                let key = hash_key(&row, columns)?;
                partitions.write(right_side, &key, &row)?;
                Ok(true)
            },
        )?;
    }
    partitions.finish_writers()?;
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
        let table = build_hash(
            &build_rows,
            build_columns,
            &build_schema,
            build_bytes,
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
}
