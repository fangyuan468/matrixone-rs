//! Derived, snapshot-consistent column blocks. Row records remain authoritative.
use super::*;
use crate::batch::{BATCH_BYTES, DataBatch, decode_into};
use crate::rocks::columns::{BLOCKS, PAYLOAD, block_end, bucket};
use std::collections::{BTreeMap, BTreeSet};
use std::time::{Duration, Instant};

#[derive(Deserialize, serde::Serialize)]
struct Header {
    rows: usize,
    kinds: Vec<Kind>,
    dates: Vec<Option<(String, String)>>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    integers: Vec<Option<(i64, i64)>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    end: Option<String>,
}

struct EncodedRange {
    header: Vec<u8>,
    columns: Vec<Vec<u8>>,
    bytes: usize,
}

pub(crate) const PHYSICAL_ROWS: usize = 8192;
const PREFIXES_PER_BLOCK: usize = 32;

#[cfg(test)]
thread_local! {
    static PRUNED_ROWS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[derive(Default)]
pub(crate) struct Pending {
    tables: BTreeMap<String, (Schema, BTreeSet<String>)>,
}

impl Pending {
    pub(crate) fn add(
        &mut self,
        tx: &WriteTransaction,
        schema: Schema,
        prefixes: BTreeSet<String>,
        cancel: &AtomicBool,
    ) -> Result<()> {
        let Some(prefix) = prefixes.first() else {
            return Ok(());
        };
        let Some((name, _)) = prefix.rsplit_once('/') else {
            return Ok(());
        };
        let entry = self
            .tables
            .entry(name.to_owned())
            .or_insert_with(|| (schema, BTreeSet::new()));
        entry.1.extend(prefixes);
        if entry.1.len() >= PREFIXES_PER_BLOCK {
            // A later parsing batch may continue the final prefix. Keep it
            // pending so ordered streams do not immediately invalidate a
            // freshly sealed range merely by appending to that prefix.
            let last = entry.1.pop_last().unwrap();
            let ready = std::mem::take(&mut entry.1);
            entry.1.insert(last);
            seal_ranges(tx, &entry.0, ready, cancel)?;
        }
        Ok(())
    }

    pub(crate) fn flush(&mut self, tx: &WriteTransaction, cancel: &AtomicBool) -> Result<()> {
        for (_, (schema, mut prefixes)) in std::mem::take(&mut self.tables) {
            // A subsequent transaction can append to the final bucket. Keep
            // that bucket in its own range so resealing it cannot evict a
            // preceding multi-bucket range.
            let last = prefixes.pop_last();
            seal_ranges(tx, &schema, prefixes, cancel)?;
            if let Some(last) = last {
                seal_ranges(tx, &schema, BTreeSet::from([last]), cancel)?;
            }
        }
        Ok(())
    }
}

fn adjacent(left: &str, right: &str) -> bool {
    let Some((left_name, left_id)) = left.rsplit_once('/') else {
        return false;
    };
    let Some((right_name, right_id)) = right.rsplit_once('/') else {
        return false;
    };
    if left_name != right_name || left_id.len() != right_id.len() {
        return false;
    }
    let (left_tag, left_num, right_tag, right_num) =
        if left_id.starts_with('k') && right_id.starts_with('k') {
            (&left_id[..3], &left_id[3..], &right_id[..3], &right_id[3..])
        } else {
            ("", left_id, "", right_id)
        };
    left_tag == right_tag
        && u64::from_str_radix(left_num, 16)
            .ok()
            .and_then(|n| n.checked_add(1))
            == u64::from_str_radix(right_num, 16).ok()
}

fn seal_ranges(
    tx: &WriteTransaction,
    schema: &Schema,
    prefixes: BTreeSet<String>,
    cancel: &AtomicBool,
) -> Result<()> {
    if !DataBatch::supports(schema, None) {
        return Ok(());
    }
    let mut group = Vec::<String>::new();
    for prefix in prefixes {
        if !group.is_empty()
            && (group.len() == PREFIXES_PER_BLOCK || !adjacent(group.last().unwrap(), &prefix))
        {
            seal_group(tx, schema, &group, cancel)?;
            group.clear();
        }
        group.push(prefix);
    }
    if !group.is_empty() {
        seal_group(tx, schema, &group, cancel)?;
    }
    Ok(())
}

fn seal_group(
    tx: &WriteTransaction,
    schema: &Schema,
    prefixes: &[String],
    cancel: &AtomicBool,
) -> Result<()> {
    if tx.column_budget_left() < BATCH_BYTES {
        return Ok(());
    }
    let first = &prefixes[0];
    let last = prefixes.last().unwrap();
    let end = block_end(last, b"{}").map_err(storage)?;
    let rows = tx.open_table(ROWS).map_err(storage)?;
    let mut batch = DataBatch::new(schema, None)?;
    let mut start = String::new();
    let mut previous = String::new();
    for record in rows.range(first.as_str()..end.as_str()).map_err(storage)? {
        check_cancel(cancel)?;
        let (key, value) = record.map_err(storage)?;
        if batch.rows() > 0
            && (batch.rows() == PHYSICAL_ROWS
                || batch.encoded_bytes.saturating_add(value.value().len()) > BATCH_BYTES)
        {
            write_range(tx, schema, &start, &previous, batch)?;
            if tx.column_budget_left() < BATCH_BYTES {
                return Ok(());
            }
            batch = DataBatch::new(schema, None)?;
            start.clear();
        }
        if value.value().len() > BATCH_BYTES || decode_into(&mut batch, value.value()).is_err() {
            // Leave this range to the authoritative row scan.
            return Ok(());
        }
        if start.is_empty() {
            start = key.value().to_owned();
        }
        previous = key.value().to_owned();
    }
    write_range(tx, schema, &start, &previous, batch)
}

fn write_range(
    tx: &WriteTransaction,
    schema: &Schema,
    start: &str,
    last: &str,
    batch: DataBatch,
) -> Result<()> {
    let Some(EncodedRange {
        header,
        columns,
        bytes,
    }) = encode_range(schema, start, last, &batch)?
    else {
        return Ok(());
    };
    let end = format!("{last}\0");
    if bytes > tx.column_budget_left() {
        return Ok(());
    }
    let (name, _) = start
        .rsplit_once('/')
        .ok_or_else(|| storage("invalid column range"))?;
    let low = format!("{name}/");
    let headers = tx.open_table(BLOCKS).map_err(storage)?;
    let mut remove = BTreeSet::new();
    if let Some((key, value)) = headers.predecessor(low.as_str(), start).map_err(storage)?
        && block_end(key.value(), value.value())
            .map_err(storage)?
            .as_str()
            > start
    {
        remove.insert(key.value().to_owned());
    }
    for entry in headers.range(start..end.as_str()).map_err(storage)? {
        let (key, _) = entry.map_err(storage)?;
        remove.insert(key.value().to_owned());
    }
    for key in remove {
        tx.remove_column_block(&key).map_err(storage)?;
    }
    tx.charge_column_bytes(bytes);
    let mut payload = tx.open_table(PAYLOAD).map_err(storage)?;
    for (index, bytes) in columns.iter().enumerate() {
        payload
            .insert(format!("{start}/{index}").as_str(), bytes.as_slice())
            .map_err(storage)?;
    }
    tx.open_table(BLOCKS)
        .map_err(storage)?
        .insert(start, header.as_slice())
        .map_err(storage)?;
    tx.enable_column_layout().map_err(storage)?;
    if crate::batch::telemetry_enabled() {
        eprintln!(
            "column_seal table={name:?} rows={} source_row_bytes={} derived_bytes={bytes}",
            batch.rows(),
            batch.encoded_bytes
        );
    }
    Ok(())
}

fn encode_range(
    schema: &Schema,
    start: &str,
    last: &str,
    batch: &DataBatch,
) -> Result<Option<EncodedRange>> {
    if batch.rows() < 32 || !batch.complete_columns() {
        return Ok(None);
    }
    let end = format!("{last}\0");
    let header = Header {
        rows: batch.rows(),
        kinds: schema.fields.iter().map(|f| f.kind.clone()).collect(),
        dates: batch.date_bounds(),
        integers: batch.integer_bounds(),
        end: Some(end.clone()),
    };
    let header = serde_json::to_vec(&header).map_err(storage)?;
    let columns = (0..schema.fields.len())
        .map(|index| batch.column_bytes(index))
        .collect::<Result<Vec<_>>>()?;
    let bytes = columns
        .iter()
        .fold(header.len() + start.len() + 64, |total, value| {
            total.saturating_add(value.len() + start.len() + 64)
        });
    Ok(Some(EncodedRange {
        header,
        columns,
        bytes,
    }))
}

/// Seal ordered private rows before their generation reference becomes visible.
/// A fresh generation has no overlapping blocks, so it needs no invalidation.
pub(crate) fn seal_generation<T: std::ops::DerefMut<Target = crate::rocks::WriteTransaction>>(
    generation: &mut crate::rocks::generation::Generation<T>,
    name: &str,
    schema: &Schema,
    cancel: &AtomicBool,
) -> Result<()> {
    use crate::rocks::generation::{Change, Family};
    if !DataBatch::supports(schema, None) {
        return Ok(());
    }
    // Leave room for typed encoding, keys and Rocks batch framing. A large
    // individual row remains an authoritative row-scan gap.
    const INPUT_LIMIT: usize = 256 * 1024;
    let mut cursor = format!("{name}/");
    let end = format!("{name}0");
    let mut done = false;
    while !done {
        check_cancel(cancel)?;
        let mut batch = DataBatch::new(schema, None)?;
        let mut start = String::new();
        let mut last = String::new();
        {
            let mut rows = generation.range(Family::Rows, &cursor, &end, false);
            loop {
                check_cancel(cancel)?;
                let Some(record) = rows.next() else {
                    done = true;
                    break;
                };
                let (key, value) = record.map_err(storage)?;
                let key = Family::Rows.logical_key(&key).map_err(storage)?;
                if batch.rows() > 0
                    && (batch.rows() == PHYSICAL_ROWS
                        || batch.encoded_bytes.saturating_add(value.len()) > INPUT_LIMIT)
                {
                    break;
                }
                cursor = format!("{key}\0");
                if value.len() > INPUT_LIMIT {
                    break;
                }
                decode_into(&mut batch, &value)?;
                if start.is_empty() {
                    start = key.to_owned();
                }
                last = key.to_owned();
            }
        }
        let Some(EncodedRange {
            header, columns, ..
        }) = encode_range(schema, &start, &last, &batch)?
        else {
            continue;
        };
        let keys: Vec<_> = (0..columns.len())
            .map(|index| format!("{start}/{index}"))
            .collect();
        let mut changes: Vec<_> = keys
            .iter()
            .zip(&columns)
            .map(|(key, value)| Change {
                family: Family::Payload,
                key,
                value: Some(value),
            })
            .collect();
        changes.push(Change {
            family: Family::Blocks,
            key: &start,
            value: Some(&header),
        });
        check_cancel(cancel)?;
        // One WAL sync for the complete block. Oversized derived blocks leave
        // the already sealed authoritative rows available for the row scan.
        let Some(bytes) = generation.seal_if_fits(&changes).map_err(storage)? else {
            continue;
        };
        if crate::batch::telemetry_enabled() {
            eprintln!(
                "column_seal table={name:?} rows={} source_row_bytes={} derived_bytes={bytes}",
                batch.rows(),
                batch.encoded_bytes
            );
        }
    }
    Ok(())
}

pub(crate) fn dense_prefixes(changes: &[(String, Option<Vec<u8>>)]) -> Option<BTreeSet<String>> {
    dense_key_prefixes(changes.len(), changes.iter().map(|(key, _)| key))
}

pub(crate) fn dense_key_prefixes(
    count: usize,
    keys: impl IntoIterator<Item = impl AsRef<str>>,
) -> Option<BTreeSet<String>> {
    if count < 64 {
        return None;
    }
    let mut prefixes = BTreeSet::new();
    for key in keys {
        let prefix = bucket(key.as_ref())?;
        if !prefixes.contains(prefix) {
            prefixes.insert(prefix.to_owned());
            if prefixes.len() > count / 16 {
                return None;
            }
        }
    }
    Some(prefixes)
}

pub(super) type MayMatch<'a> =
    dyn Fn(&[Option<(String, String)>], &[Option<(i64, i64)>]) -> bool + 'a;

pub(super) fn scan(
    tx: &ReadTransaction,
    name: &str,
    super::BatchScan {
        schema,
        cancel,
        projection,
    }: super::BatchScan<'_>,
    may_match: &MayMatch<'_>,
    mut scan_rows: impl FnMut(&str, &str, &mut dyn FnMut(DataBatch) -> Result<bool>) -> Result<bool>,
    emit: &mut dyn FnMut(DataBatch) -> Result<bool>,
) -> Result<()> {
    let mut cursor = format!("{name}/");
    let end = format!("{name}0");
    let headers = tx.open_table(BLOCKS).map_err(storage)?;
    let payload = tx.open_table(PAYLOAD).map_err(storage)?;
    let mut blocks = 0usize;
    let mut pruned_rows = 0usize;
    let mut projected_bytes = 0usize;
    let telemetry = crate::batch::telemetry_enabled();
    let mut read_time = Duration::ZERO;
    let mut decode_time = Duration::ZERO;
    let mut gap_time = Duration::ZERO;
    let mut emit_time = Duration::ZERO;
    for entry in headers
        .range(cursor.as_str()..end.as_str())
        .map_err(storage)?
    {
        check_cancel(cancel)?;
        let (prefix, bytes) = entry.map_err(storage)?;
        let prefix = prefix.value();
        let header: Header = serde_json::from_slice(bytes.value()).map_err(storage)?;
        if !header
            .kinds
            .iter()
            .eq(schema.fields.iter().map(|f| &f.kind))
        {
            continue;
        }
        if !(1..=PHYSICAL_ROWS).contains(&header.rows) || header.dates.len() != header.kinds.len() {
            return Err(storage("invalid persisted batch header"));
        }
        if (!header.integers.is_empty() && header.integers.len() != header.kinds.len())
            || header.integers.iter().flatten().any(|(min, max)| min > max)
        {
            return Err(storage("invalid persisted integer bounds"));
        }
        let block_end = block_end(prefix, bytes.value()).map_err(storage)?;
        if prefix < cursor.as_str() || block_end > end {
            return Err(storage("overlapping or out-of-table column range"));
        }
        if cursor.as_str() < prefix {
            let started = telemetry.then(Instant::now);
            let completed = scan_rows(&cursor, prefix, emit)?;
            if let Some(started) = started {
                gap_time += started.elapsed();
            }
            if !completed {
                return Ok(());
            }
        }
        // Integer prefixes end in an ASCII hex digit. Its lexical successor
        // excludes every row in this group and often starts the next group.
        cursor = block_end;
        blocks += 1;
        if !may_match(&header.dates, &header.integers) {
            #[cfg(test)]
            if !crate::exec_guard::block_pruning_disabled() {
                pruned_rows += header.rows;
                PRUNED_ROWS.with(|value| value.set(value.get() + header.rows));
                continue;
            }
            #[cfg(not(test))]
            {
                pruned_rows += header.rows;
                continue;
            }
        }
        let previous_read_time = read_time;
        let started = telemetry.then(Instant::now);
        let batch = DataBatch::load_columns(schema, projection, header.rows, |index| {
            check_cancel(cancel)?;
            let started = telemetry.then(Instant::now);
            let value = payload
                .get(format!("{prefix}/{index}").as_str())
                .map_err(storage)?;
            if let Some(started) = started {
                read_time += started.elapsed();
            }
            Ok(value
                .ok_or_else(|| storage("missing persisted batch column"))?
                .into_bytes())
        })?;
        if let Some(started) = started {
            decode_time += started
                .elapsed()
                .saturating_sub(read_time - previous_read_time);
        }
        projected_bytes += batch.encoded_bytes;
        let started = telemetry.then(Instant::now);
        let mut completed = true;
        for batch in batch.into_execution_batches() {
            if !emit(batch)? {
                completed = false;
                break;
            }
        }
        if let Some(started) = started {
            emit_time += started.elapsed();
        }
        if !completed {
            return Ok(());
        }
    }
    let started = telemetry.then(Instant::now);
    scan_rows(&cursor, &end, emit)?;
    if let Some(started) = started {
        gap_time += started.elapsed();
    }
    if std::env::var_os("MORS_BATCH_OPERATOR_TRACE").is_some() {
        eprintln!("batch_column_scan table={name:?} blocks={blocks} pruned_rows={pruned_rows}");
    }
    if telemetry {
        eprintln!(
            "column_scan table={name:?} blocks={blocks} pruned_rows={pruned_rows} projected_bytes={projected_bytes} read_ms={:.3} decode_ms={:.3} gap_ms={:.3} emit_ms={:.3}",
            read_time.as_secs_f64() * 1000.0,
            decode_time.as_secs_f64() * 1000.0,
            gap_time.as_secs_f64() * 1000.0,
            emit_time.as_secs_f64() * 1000.0,
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rocks::{Database, ReadableDatabase, backends};

    #[test]
    fn integer_zone_prunes_sql_without_losing_gaps_or_snapshots() {
        let path = std::env::temp_dir().join(format!(
            "mors-integer-zone-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let engine = crate::engine::Engine::open(&path).unwrap();
        let mut writer = engine.session();
        let mut reader = engine.session();
        let run = |session: &mut crate::engine::Session, sql: &str| {
            session.execute(sql, &[], false).unwrap()
        };
        run(
            &mut writer,
            "CREATE TABLE zone_items(id BIGINT PRIMARY KEY, n BIGINT)",
        );
        run(
            &mut writer,
            "INSERT INTO zone_items SELECT result,result FROM generate_series(1,10000,1) g",
        );
        let query = "SELECT COUNT(*) FROM zone_items WHERE n > 10000";
        PRUNED_ROWS.with(|value| value.set(0));
        assert_eq!(run(&mut reader, query).rows, vec![vec![Cell::Int(0)]]);
        assert!(PRUNED_ROWS.with(|value| value.get()) > 0);
        for (predicate, expected) in [
            ("n >= 10000", 1),
            ("n > 10000", 0),
            ("n < 1", 0),
            ("n <= 1", 1),
            ("10000 < n", 0),
            ("1 = n", 1),
            ("n != 1", 9999),
        ] {
            let statement = format!("SELECT COUNT(*) FROM zone_items WHERE {predicate}");
            assert_eq!(
                run(&mut reader, &statement).rows,
                vec![vec![Cell::Int(expected)]]
            );
        }
        run(&mut reader, "BEGIN");
        assert_eq!(run(&mut reader, query).rows, vec![vec![Cell::Int(0)]]);
        run(&mut writer, "UPDATE zone_items SET n=10001 WHERE id=1");
        assert_eq!(run(&mut reader, query).rows, vec![vec![Cell::Int(0)]]);
        run(&mut reader, "COMMIT");
        PRUNED_ROWS.with(|value| value.set(0));
        assert_eq!(run(&mut reader, query).rows, vec![vec![Cell::Int(1)]]);
        assert!(PRUNED_ROWS.with(|value| value.get()) > 0);

        run(
            &mut writer,
            "CREATE TABLE zone_nulls(id BIGINT PRIMARY KEY, n BIGINT)",
        );
        run(
            &mut writer,
            "INSERT INTO zone_nulls SELECT result,NULL FROM generate_series(1,100,1) g",
        );
        PRUNED_ROWS.with(|value| value.set(0));
        assert_eq!(
            run(&mut reader, "SELECT COUNT(*) FROM zone_nulls WHERE n > 0").rows,
            vec![vec![Cell::Int(0)]]
        );
        assert_eq!(PRUNED_ROWS.with(|value| value.get()), 0);
        drop(reader);
        drop(writer);
        drop(engine);
        std::fs::remove_dir_all(path).unwrap();
    }

    #[test]
    fn old_column_headers_have_no_integer_bounds() {
        let header: Header =
            serde_json::from_str(r#"{"rows":32,"kinds":["Int"],"dates":[null],"end":"t/end"}"#)
                .unwrap();
        assert!(header.integers.is_empty());
    }

    #[test]
    fn consecutive_load_transactions_preserve_column_coverage() -> Result<()> {
        let db = Database::builder()
            .create_with_backend(backends::InMemoryBackend::new())
            .map_err(storage)?;
        let schema: Schema =
            serde_json::from_str(r#"{"fields":[{"name":"id","kind":"Int","nullable":false}]}"#)
                .map_err(storage)?;
        let cancel = AtomicBool::new(false);
        for (start, end) in [(0, 4000), (4000, 8000)] {
            let tx = db.begin_write().map_err(storage)?;
            let mut pending = Pending::default();
            for chunk in (start..end).collect::<Vec<_>>().chunks(1024) {
                let mut changes = Vec::new();
                for &id in chunk {
                    let key = row_key("t", id);
                    let row = serde_json::to_vec(&vec![Cell::Int(id)]).map_err(storage)?;
                    tx.open_table(ROWS)
                        .map_err(storage)?
                        .insert(key.as_str(), row.as_slice())
                        .map_err(storage)?;
                    changes.push((key, Some(row)));
                }
                pending.add(
                    &tx,
                    schema.clone(),
                    dense_prefixes(&changes).unwrap(),
                    &cancel,
                )?;
            }
            pending.flush(&tx, &cancel)?;
            tx.commit().map_err(storage)?;
        }
        let read = db.begin_read().map_err(storage)?;
        let covered = read
            .open_table(BLOCKS)
            .map_err(storage)?
            .iter()
            .map_err(storage)?
            .map(|entry| {
                let (_, value) = entry.map_err(storage)?;
                Ok(serde_json::from_slice::<Header>(value.value())
                    .map_err(storage)?
                    .rows)
            })
            .collect::<Result<Vec<_>>>()?
            .into_iter()
            .sum::<usize>();
        assert_eq!(covered, 8000);
        Ok(())
    }

    #[test]
    fn consecutive_loads_reseal_a_bucket_split_by_byte_limit() -> Result<()> {
        let db = Database::builder()
            .create_with_backend(backends::InMemoryBackend::new())
            .map_err(storage)?;
        let schema: Schema = serde_json::from_str(r#"{"fields":[{"name":"id","kind":"Int","nullable":false},{"name":"value","kind":"Text","nullable":false}]}"#).map_err(storage)?;
        let cancel = AtomicBool::new(false);
        for (start, end) in [(0, 160), (160, 256)] {
            let tx = db.begin_write().map_err(storage)?;
            let mut changes = Vec::new();
            for id in start..end {
                let key = row_key("t", id);
                let row = serde_json::to_vec(&vec![Cell::Int(id), Cell::Text("x".repeat(8000))])
                    .map_err(storage)?;
                tx.open_table(ROWS)
                    .map_err(storage)?
                    .insert(key.as_str(), row.as_slice())
                    .map_err(storage)?;
                changes.push((key, Some(row)));
            }
            let mut pending = Pending::default();
            pending.add(
                &tx,
                schema.clone(),
                dense_prefixes(&changes).unwrap(),
                &cancel,
            )?;
            pending.flush(&tx, &cancel)?;
            tx.commit().map_err(storage)?;
        }
        let read = db.begin_read().map_err(storage)?;
        let headers = read
            .open_table(BLOCKS)
            .map_err(storage)?
            .iter()
            .map_err(storage)?
            .map(|entry| {
                let (_, value) = entry.map_err(storage)?;
                serde_json::from_slice::<Header>(value.value()).map_err(storage)
            })
            .collect::<Result<Vec<_>>>()?;
        assert!(headers.len() > 1);
        assert_eq!(headers.iter().map(|header| header.rows).sum::<usize>(), 256);
        Ok(())
    }

    #[test]
    fn physical_range_spans_batches_and_gap_writes_invalidate_transactionally() -> Result<()> {
        let db = Database::builder()
            .create_with_backend(backends::InMemoryBackend::new())
            .map_err(storage)?;
        let schema: Schema = serde_json::from_str(r#"{"fields":[{"name":"id","kind":"Int","nullable":false},{"name":"value","kind":"Int","nullable":false}]}"#).map_err(storage)?;
        let cancel = AtomicBool::new(false);
        let tx = db.begin_write().map_err(storage)?;
        let mut pending = Pending::default();
        for offset in (0..4096).step_by(1024) {
            let mut changes = Vec::new();
            for id in offset..offset + 1024 {
                let key = row_key("t", (id * 2) as i64);
                let row = serde_json::to_vec(&vec![Cell::Int((id * 2) as i64), Cell::Int(1)])
                    .map_err(storage)?;
                tx.open_table(ROWS)
                    .map_err(storage)?
                    .insert(key.as_str(), row.as_slice())
                    .map_err(storage)?;
                changes.push((key, Some(row)));
            }
            pending.add(
                &tx,
                schema.clone(),
                dense_prefixes(&changes).unwrap(),
                &cancel,
            )?;
        }
        pending.flush(&tx, &cancel)?;
        let blocks = tx.open_table(BLOCKS).map_err(storage)?;
        let headers = blocks
            .iter()
            .map_err(storage)?
            .map(|item| {
                let (key, value) = item.map_err(storage)?;
                Ok((
                    key.value().to_owned(),
                    serde_json::from_slice::<Header>(value.value()).map_err(storage)?,
                ))
            })
            .collect::<Result<Vec<_>>>()?;
        assert!(
            headers
                .iter()
                .any(|(_, header)| header.rows > 1024 && header.end.is_some())
        );
        assert_eq!(
            headers.iter().map(|(_, header)| header.rows).sum::<usize>(),
            4096
        );
        tx.commit().map_err(storage)?;
        let old = db.begin_read().map_err(storage)?;
        let change = db.begin_write().map_err(storage)?;
        let gap = row_key("t", 101);
        let row = serde_json::to_vec(&vec![Cell::Int(101), Cell::Int(9)]).map_err(storage)?;
        change
            .open_table(ROWS)
            .map_err(storage)?
            .insert(gap.as_str(), row.as_slice())
            .map_err(storage)?;
        assert!(
            change
                .open_table(BLOCKS)
                .map_err(storage)?
                .get(headers[0].0.as_str())
                .map_err(storage)?
                .is_none()
        );
        assert!(
            old.open_table(BLOCKS)
                .map_err(storage)?
                .get(headers[0].0.as_str())
                .map_err(storage)?
                .is_some()
        );
        change.abort().map_err(storage)?;
        let after = db.begin_read().map_err(storage)?;
        assert!(
            after
                .open_table(ROWS)
                .map_err(storage)?
                .get(gap.as_str())
                .map_err(storage)?
                .is_none()
        );
        assert!(
            after
                .open_table(BLOCKS)
                .map_err(storage)?
                .get(headers[0].0.as_str())
                .map_err(storage)?
                .is_some()
        );
        Ok(())
    }
}
