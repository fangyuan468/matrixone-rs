//! Transactional IVFFLAT metadata, entries, construction and candidate search.
use crate::context::EvalContext;
use crate::kv::{ReadableTable, ReadableTableMetadata, Table, TableDefinition, WriteTransaction};
use crate::rocks::sql_writes::Charge;
use crate::storage::View;
use crate::types::*;
use serde::{Deserialize, Serialize};
use sqlparser::ast::*;
use std::{
    cmp::Ordering,
    collections::{BTreeMap, BTreeSet, BinaryHeap, HashSet},
    sync::atomic::AtomicBool,
};

const CENTROIDS: TableDefinition<&str, &[u8]> = TableDefinition::new("ivfflat_centroids_v1");
const ENTRIES: TableDefinition<&str, &[u8]> = TableDefinition::new("ivfflat_entries_v2");
const LOCATIONS: TableDefinition<&str, u64> = TableDefinition::new("ivfflat_locations_v2");
const EMPTY_CENTROID: u64 = 1;
const MAX_CANDIDATE_LIMIT: u64 = 100_000;

pub(crate) fn initialize(tx: &WriteTransaction) -> Result<()> {
    tx.open_table(CENTROIDS).map_err(storage)?;
    tx.open_table(ENTRIES).map_err(storage)?;
    tx.open_table(LOCATIONS).map_err(storage)?;
    Ok(())
}

pub(crate) fn validate_version(tx: &WriteTransaction) -> Result<()> {
    let tables = tx
        .list_tables()
        .map_err(storage)?
        .map(|table| table.name().to_owned())
        .collect::<HashSet<_>>();
    if !tables.contains(CENTROIDS.name())
        || !tables.contains(ENTRIES.name())
        || !tables.contains(LOCATIONS.name())
    {
        return Err(storage("missing or unexpected IVFFLAT metadata"));
    }
    for value in tx
        .open_table(CENTROIDS)
        .map_err(storage)?
        .iter()
        .map_err(storage)?
    {
        let (_, value) = value.map_err(storage)?;
        let centroids: Centroids = serde_json::from_slice(value.value()).map_err(storage)?;
        centroids.validate()?;
    }
    let entries = tx.open_table(ENTRIES).map_err(storage)?;
    let locations = tx.open_table(LOCATIONS).map_err(storage)?;
    if entries.len().map_err(storage)? != locations.len().map_err(storage)? {
        return Err(storage("IVFFLAT entry and location counts differ"));
    }
    for entry in entries.iter().map_err(storage)? {
        let (key, value) = entry.map_err(storage)?;
        let (prefix, centroid, row) = split_list_key(key.value())?;
        if entry_centroid(value.value())? != centroid
            || locations
                .get(format!("{prefix}/{row}").as_str())
                .map_err(storage)?
                .is_none_or(|location| location.value() != centroid)
        {
            return Err(storage("invalid persisted IVFFLAT location"));
        }
    }
    Ok(())
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Metric {
    L2,
    L2Squared,
    InnerProduct,
    Cosine,
    L1,
}

impl Metric {
    fn new(op_type: &str) -> Result<Self> {
        match op_type {
            "vector_l2_ops" => Ok(Self::L2),
            "vector_l2sq_ops" => Ok(Self::L2Squared),
            "vector_ip_ops" => Ok(Self::InnerProduct),
            "vector_cosine_ops" => Ok(Self::Cosine),
            "vector_l1_ops" => Ok(Self::L1),
            _ => Err(storage("invalid IVFFLAT distance type")),
        }
    }

    fn distance(self, a: &[f64], b: &[f64], wide: bool) -> Result<f64> {
        if a.len() != b.len() {
            return Err(Error::new(
                20101,
                "HY000",
                "internal error: vector dimension not matched",
            ));
        }
        let value = match self {
            Self::L2 | Self::L2Squared => {
                crate::vector::l2_distance_values(a, b, wide, self == Self::L2Squared)
            }
            Self::InnerProduct => dot(a, b, wide),
            Self::Cosine => cosine(a, b, wide),
            Self::L1 => l1(a, b, wide),
        };
        if value.is_finite() {
            Ok(value)
        } else {
            Err(Error::new(1264, "22003", "vector metric overflow"))
        }
    }
}

fn l2_squared(a: &[f64], b: &[f64], wide: bool) -> f64 {
    crate::vector::l2_distance_values(a, b, wide, true)
}

fn dot(a: &[f64], b: &[f64], wide: bool) -> f64 {
    if wide {
        let mut sum = 0.0;
        let mut i = 0;
        while i + 8 <= a.len() {
            sum += a[i] * b[i]
                + a[i + 1] * b[i + 1]
                + a[i + 2] * b[i + 2]
                + a[i + 3] * b[i + 3]
                + a[i + 4] * b[i + 4]
                + a[i + 5] * b[i + 5]
                + a[i + 6] * b[i + 6]
                + a[i + 7] * b[i + 7];
            i += 8;
        }
        while i < a.len() {
            sum += a[i] * b[i];
            i += 1;
        }
        -sum
    } else {
        let mut sum = 0.0f32;
        let mut i = 0;
        while i + 8 <= a.len() {
            let product = |j| (a[i + j] as f32) * (b[i + j] as f32);
            sum += product(0)
                + product(1)
                + product(2)
                + product(3)
                + product(4)
                + product(5)
                + product(6)
                + product(7);
            i += 8;
        }
        while i < a.len() {
            sum += (a[i] as f32) * (b[i] as f32);
            i += 1;
        }
        f64::from(-sum)
    }
}

fn cosine(a: &[f64], b: &[f64], wide: bool) -> f64 {
    if a.is_empty() {
        return 0.0;
    }
    let mut dot = 0.0;
    let mut aa = 0.0;
    let mut bb = 0.0;
    if wide {
        let mut i = 0;
        while i + 4 <= a.len() {
            let product = |x: &[f64], y: &[f64], j| x[i + j] * y[i + j];
            dot += product(a, b, 0) + product(a, b, 1) + product(a, b, 2) + product(a, b, 3);
            aa += product(a, a, 0) + product(a, a, 1) + product(a, a, 2) + product(a, a, 3);
            bb += product(b, b, 0) + product(b, b, 1) + product(b, b, 2) + product(b, b, 3);
            i += 4;
        }
        while i < a.len() {
            dot += a[i] * b[i];
            aa += a[i] * a[i];
            bb += b[i] * b[i];
            i += 1;
        }
    } else {
        let (mut dot32, mut aa32, mut bb32) = (0.0f32, 0.0f32, 0.0f32);
        let mut i = 0;
        while i + 4 <= a.len() {
            let product = |x: &[f64], y: &[f64], j| (x[i + j] as f32) * (y[i + j] as f32);
            dot32 += product(a, b, 0) + product(a, b, 1) + product(a, b, 2) + product(a, b, 3);
            aa32 += product(a, a, 0) + product(a, a, 1) + product(a, a, 2) + product(a, a, 3);
            bb32 += product(b, b, 0) + product(b, b, 1) + product(b, b, 2) + product(b, b, 3);
            i += 4;
        }
        while i < a.len() {
            dot32 += (a[i] as f32) * (b[i] as f32);
            aa32 += (a[i] as f32) * (a[i] as f32);
            bb32 += (b[i] as f32) * (b[i] as f32);
            i += 1;
        }
        dot = f64::from(dot32);
        aa = f64::from(aa32);
        bb = f64::from(bb32);
    }
    let denominator = aa.sqrt() * bb.sqrt();
    let value = if denominator == 0.0 {
        1.0
    } else {
        1.0 - dot / denominator
    };
    if wide { value } else { f64::from(value as f32) }
}

fn l1(a: &[f64], b: &[f64], wide: bool) -> f64 {
    if wide {
        a.iter().zip(b).map(|(a, b)| (a - b).abs()).sum()
    } else {
        let mut sum = 0.0f32;
        for (a, b) in a.iter().zip(b) {
            sum += ((a - b) as f32).abs();
        }
        f64::from(sum)
    }
}

fn vector(schema: &Schema, index: &Index, row: &[Cell]) -> Result<Option<(Vec<f64>, bool)>> {
    let column = *index
        .columns
        .first()
        .ok_or_else(|| storage("invalid IVFFLAT column"))?;
    let field = schema
        .fields
        .get(column)
        .ok_or_else(|| storage("invalid IVFFLAT column"))?;
    let (expected, wide) = match field.kind {
        Kind::Vector(dimension) => (dimension, false),
        Kind::Vector64(dimension) => (dimension, true),
        _ => return Err(storage("IVFFLAT requires a vector column")),
    };
    let cell = row
        .get(column)
        .ok_or_else(|| storage("invalid IVFFLAT row"))?;
    if *cell == Cell::Null {
        return Ok(None);
    }
    let values = crate::vector::decode(cell.clone(), wide)?;
    if values.len() != expected {
        return Err(crate::vector::dimension_error(expected, values.len()));
    }
    if values.iter().any(|value| !value.is_finite()) {
        return Err(Error::new(1264, "22003", "vector metric overflow"));
    }
    Ok(Some((values, wide)))
}

fn prefix(table: &str, index: &Index) -> Result<String> {
    let id = index
        .id
        .ok_or_else(|| storage("missing IVFFLAT identity"))?;
    Ok(format!("{table}/ivfflat/{id}/"))
}

fn centroid_key(table: &str, index: &Index) -> Result<String> {
    let id = index
        .id
        .ok_or_else(|| storage("missing IVFFLAT identity"))?;
    Ok(format!("{table}/ivfflat/{id}"))
}

fn entry_key(table: &str, index: &Index, row_key: &str) -> Result<String> {
    let row_id = row_key
        .strip_prefix(&format!("{table}/"))
        .ok_or_else(|| storage("invalid IVFFLAT row key"))?;
    if row_id.is_empty() || row_id.contains('/') {
        return Err(storage("invalid IVFFLAT row identity"));
    }
    Ok(format!("{}{row_id}", prefix(table, index)?))
}

fn split_entry_key(key: &str) -> Result<(&str, &str)> {
    key.rsplit_once('/')
        .filter(|(scope, row)| !scope.is_empty() && !row.is_empty())
        .ok_or_else(|| storage("invalid IVFFLAT entry key"))
}

fn split_list_key(key: &str) -> Result<(&str, u64, &str)> {
    let (list, row) = split_entry_key(key)?;
    let (scope, centroid) = split_entry_key(list)?;
    if centroid.len() != 16
        || !centroid
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
    {
        return Err(storage("invalid IVFFLAT list key"));
    }
    Ok((
        scope,
        u64::from_str_radix(centroid, 16).map_err(storage)?,
        row,
    ))
}

fn list_key(key: &str, centroid: u64) -> Result<String> {
    let (scope, row) = split_entry_key(key)?;
    Ok(format!("{scope}/{centroid:016x}/{row}"))
}

fn insert_entry(
    entries: &mut Table<'_, &str, &[u8]>,
    locations: &mut Table<'_, &str, u64>,
    key: &str,
    value: &[u8],
) -> Result<()> {
    let centroid = entry_centroid(value)?;
    if entries
        .insert(list_key(key, centroid)?.as_str(), value)
        .map_err(storage)?
        .is_some()
        || locations.insert(key, centroid).map_err(storage)?.is_some()
    {
        return Err(storage("duplicate IVFFLAT entry"));
    }
    Ok(())
}

#[derive(Clone, Serialize, Deserialize)]
struct Centroids {
    wide: bool,
    values: Vec<Vec<f64>>,
}

impl Centroids {
    fn validate(&self) -> Result<()> {
        let Some(first) = self.values.first() else {
            return Err(storage("empty persisted IVFFLAT centroids"));
        };
        if first.is_empty()
            || self.values.iter().any(|centroid| {
                centroid.len() != first.len() || centroid.iter().any(|value| !value.is_finite())
            })
        {
            return Err(storage("invalid persisted IVFFLAT centroids"));
        }
        Ok(())
    }
}

fn load_centroids(tx: &WriteTransaction, table: &str, index: &Index) -> Result<Option<Centroids>> {
    let centroids = tx.open_table(CENTROIDS).map_err(storage)?;
    let value = centroids
        .get(centroid_key(table, index)?.as_str())
        .map_err(storage)?;
    value
        .map(|value| {
            let centroids: Centroids = serde_json::from_slice(value.value()).map_err(storage)?;
            centroids.validate()?;
            Ok(centroids)
        })
        .transpose()
}

fn encode_entry(centroid: u64, values: &[f64], wide: bool) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(8 + values.len() * if wide { 8 } else { 4 });
    bytes.extend_from_slice(&centroid.to_le_bytes());
    for value in values {
        if wide {
            bytes.extend_from_slice(&value.to_le_bytes());
        } else {
            bytes.extend_from_slice(&(*value as f32).to_le_bytes());
        }
    }
    bytes
}

fn entry_centroid(bytes: &[u8]) -> Result<u64> {
    if bytes.len() < 8 || !(bytes.len() - 8).is_multiple_of(4) {
        return Err(storage("invalid persisted IVFFLAT entry"));
    }
    Ok(u64::from_le_bytes(bytes[..8].try_into().map_err(storage)?))
}

#[cfg(test)]
thread_local! {
    pub(crate) static DECODED_ENTRIES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

fn decode_entry(bytes: &[u8], wide: bool) -> Result<(u64, Vec<f64>)> {
    #[cfg(test)]
    DECODED_ENTRIES.with(|count| count.set(count.get() + 1));
    let width = if wide { 8 } else { 4 };
    if bytes.len() < 8 || !(bytes.len() - 8).is_multiple_of(width) {
        return Err(storage("invalid persisted IVFFLAT entry"));
    }
    let centroid = entry_centroid(bytes)?;
    let mut values = Vec::with_capacity((bytes.len() - 8) / width);
    for chunk in bytes[8..].chunks_exact(width) {
        let value = if wide {
            f64::from_le_bytes(chunk.try_into().map_err(storage)?)
        } else {
            f64::from(f32::from_le_bytes(chunk.try_into().map_err(storage)?))
        };
        if !value.is_finite() {
            return Err(storage("invalid persisted IVFFLAT vector"));
        }
        values.push(value);
    }
    Ok((centroid, values))
}

// Restart at each scan so even a short list is checked before its first distance.
fn check_batch(position: usize, cancel: &AtomicBool) -> Result<()> {
    if position.is_multiple_of(64) {
        check_cancel(cancel)?;
    }
    Ok(())
}

fn nearest(
    centroids: Option<&Centroids>,
    vector: &[f64],
    metric: Metric,
    cancel: &AtomicBool,
) -> Result<u64> {
    let Some(centroids) = centroids else {
        return Ok(EMPTY_CENTROID);
    };
    let mut best = None;
    for (position, centroid) in centroids.values.iter().enumerate() {
        check_batch(position, cancel)?;
        let distance = metric.distance(vector, centroid, centroids.wide)?;
        #[cfg(test)]
        record_work("nearest", cancel);
        if best.is_none_or(|(_, current): (usize, f64)| distance < current) {
            best = Some((position, distance));
        }
    }
    best.map(|(position, _)| position as u64)
        .ok_or_else(|| storage("missing IVFFLAT centroid"))
}

struct IndexChanges {
    table: String,
    index: Index,
    clear_entries: bool,
    remove_centroids: bool,
    centroids: Option<Vec<u8>>,
    remove: BTreeSet<String>,
    insert: BTreeMap<String, Vec<u8>>,
    _backfill: Option<Charge>,
}

impl IndexChanges {
    fn new(table: &str, index: &Index) -> Self {
        Self {
            table: table.to_owned(),
            index: index.clone(),
            clear_entries: false,
            remove_centroids: false,
            centroids: None,
            remove: BTreeSet::new(),
            insert: BTreeMap::new(),
            _backfill: None,
        }
    }
}

#[derive(Default)]
pub(crate) struct Changes {
    indexes: Vec<IndexChanges>,
}

impl Changes {
    fn is_empty(&self) -> bool {
        self.indexes.is_empty()
    }
}

pub(crate) fn apply(tx: &WriteTransaction, changes: Option<&Changes>) -> Result<()> {
    let Some(changes) = changes else {
        return Ok(());
    };
    let mut centroids = tx.open_table(CENTROIDS).map_err(storage)?;
    let mut entries = tx.open_table(ENTRIES).map_err(storage)?;
    let mut locations = tx.open_table(LOCATIONS).map_err(storage)?;
    for change in &changes.indexes {
        let prefix = prefix(&change.table, &change.index)?;
        if change.clear_entries {
            let end = format!("{prefix}\x7f");
            entries
                .retain_in(prefix.as_str()..end.as_str(), |_, _| false)
                .map_err(storage)?;
            locations
                .retain_in(prefix.as_str()..end.as_str(), |_, _| false)
                .map_err(storage)?;
        }
        if change.remove_centroids {
            centroids
                .remove(centroid_key(&change.table, &change.index)?.as_str())
                .map_err(storage)?;
        }
        if let Some(value) = &change.centroids {
            centroids
                .insert(
                    centroid_key(&change.table, &change.index)?.as_str(),
                    value.as_slice(),
                )
                .map_err(storage)?;
        }
        for key in &change.remove {
            let centroid = locations
                .remove(key.as_str())
                .map_err(storage)?
                .ok_or_else(|| storage("missing IVFFLAT location"))?
                .value();
            if entries
                .remove(list_key(key, centroid)?.as_str())
                .map_err(storage)?
                .is_none()
            {
                return Err(storage("missing IVFFLAT entry"));
            }
        }
        for (key, value) in &change.insert {
            insert_entry(&mut entries, &mut locations, key, value)?;
        }
    }
    Ok(())
}

pub(crate) fn prepare_write(
    tx: &WriteTransaction,
    table: &str,
    schema: &Schema,
    rows: &[(String, Option<Row>, Option<Row>)],
    cancel: &AtomicBool,
) -> Result<Option<Changes>> {
    if rows.is_empty() || !schema.indexes.iter().any(Index::is_ivfflat) {
        return Ok(None);
    }
    let entries = tx.open_table(ENTRIES).map_err(storage)?;
    let locations = tx.open_table(LOCATIONS).map_err(storage)?;
    let mut changes = Changes::default();
    let mut bytes = 0usize;
    for index in schema.indexes.iter().filter(|index| index.is_ivfflat()) {
        let centroids = load_centroids(tx, table, index)?;
        let metric = Metric::new(&index.op_type)?;
        let mut change = IndexChanges::new(table, index);
        for (key, old, new) in rows {
            check_cancel(cancel)?;
            let old_vector = old
                .as_ref()
                .map(|row| vector(schema, index, row))
                .transpose()?
                .flatten();
            let new_vector = new
                .as_ref()
                .map(|row| vector(schema, index, row))
                .transpose()?
                .flatten();
            let key = entry_key(table, index, key)?;
            let location = locations.get(key.as_str()).map_err(storage)?;
            if old_vector.is_some() {
                let centroid = location
                    .ok_or_else(|| storage("missing IVFFLAT location"))?
                    .value();
                if entries
                    .get(list_key(&key, centroid)?.as_str())
                    .map_err(storage)?
                    .is_none()
                {
                    return Err(storage("missing IVFFLAT entry"));
                }
                change.remove.insert(key.clone());
            } else if old.is_some() && location.is_some() {
                return Err(storage("unexpected IVFFLAT NULL entry"));
            }
            if let Some((values, wide)) = new_vector {
                let centroid = nearest(centroids.as_ref(), &values, metric, cancel)?;
                let encoded = encode_entry(centroid, &values, wide);
                bytes = bytes
                    .saturating_add(key.len())
                    .saturating_add(encoded.len());
                if change.insert.insert(key, encoded).is_some() {
                    return Err(storage("duplicate IVFFLAT entry"));
                }
            }
        }
        changes.indexes.push(change);
    }
    if bytes > MAX_SCAN || rows.len() > 100_000 {
        return Err(Error::resource("IVFFLAT write exceeds local-alpha budget"));
    }
    Ok(Some(changes))
}

pub(crate) fn prepare_backfill(
    tx: &WriteTransaction,
    view: &View<'_>,
    table: &str,
    schema: &Schema,
    index: &Index,
    cancel: &AtomicBool,
) -> Result<Changes> {
    let table_key = view.key(table);
    let prefix = prefix(&table_key, index)?;
    if tx
        .open_table(ENTRIES)
        .map_err(storage)?
        .range(prefix.as_str()..format!("{prefix}\x7f").as_str())
        .map_err(storage)?
        .next()
        .is_some()
        || tx
            .open_table(CENTROIDS)
            .map_err(storage)?
            .get(centroid_key(&table_key, index)?.as_str())
            .map_err(storage)?
            .is_some()
    {
        return Err(storage("unexpected existing IVFFLAT entries"));
    }
    let mut writes = tx.workspace_charge().map_err(storage)?;
    let mut inputs = writes.reserve(0).map_err(storage)?;
    let mut sampling = writes.reserve(0).map_err(storage)?;
    let mut rows = Vec::new();
    let mut samples = Vec::new();
    let mut bytes = 0usize;
    let mut wide = false;
    let sample_limit = (index.lists as usize).saturating_mul(50).max(10_000);
    view.for_each_row(table, cancel, None, None, &mut |(key, row)| {
        if let Some((values, row_wide)) = vector(schema, index, &row)? {
            wide = row_wide;
            bytes = bytes
                .saturating_add(key.len())
                .saturating_add(values.len() * if wide { 8 } else { 4 });
            if bytes > MAX_SCAN || rows.len() >= 100_000 {
                return Err(Error::resource(
                    "IVFFLAT backfill exceeds local-alpha budget",
                ));
            }
            inputs
                .grow(key.capacity() + values.capacity() * size_of::<f64>())
                .map_err(storage)?;
            if samples.len() < sample_limit {
                let needed = samples.len() + 1;
                sampling
                    .reserve_vec(&mut samples, needed)
                    .map_err(storage)?;
                sampling
                    .grow(size_of_val(values.as_slice()))
                    .map_err(storage)?;
                samples.push(values.clone());
            }
            let needed = rows.len() + 1;
            inputs.reserve_vec(&mut rows, needed).map_err(storage)?;
            rows.push((key, values));
        }
        Ok(true)
    })?;
    let metric = Metric::new(&index.op_type)?;
    writes
        .grow(size_of::<IndexChanges>() + table_key.len())
        .map_err(storage)?;
    let mut change = IndexChanges::new(&table_key, index);
    change.clear_entries = true;
    let mut centers = writes.reserve(0).map_err(storage)?;
    let centroids = if samples.len() >= index.lists as usize {
        let (wide, values) = train(
            &samples,
            index.lists as usize,
            metric,
            wide,
            cancel,
            &mut centers,
        )?;
        Some(Centroids { wide, values })
    } else {
        None
    };
    drop((samples, sampling));
    for (key, values) in rows {
        check_cancel(cancel)?;
        let centroid = nearest(centroids.as_ref(), &values, metric, cancel)?;
        let location = entry_key(&table_key, index, &key)?;
        // The map key is also the location key. Allow 128 bytes per tree
        // entry as in SqlWrites, plus the list key ("/" + 16 hex digits)
        // and the u64 location that apply writes alongside the encoded entry.
        let encoded = 8 + values.len() * if wide { 8 } else { 4 };
        writes
            .grow(128 + location.capacity() + location.len() + 17 + size_of::<u64>() + encoded)
            .map_err(storage)?;
        change
            .insert
            .insert(location, encode_entry(centroid, &values, wide));
        let freed = key.capacity() + values.capacity() * size_of::<f64>();
        drop((key, values));
        inputs.release(freed);
        #[cfg(test)]
        record_work("entry", cancel);
    }
    drop(inputs);
    if let Some(value) = centroids {
        value.validate()?;
        change.centroids = Some(writes.encode_json(&value, 128)?);
    }
    change._backfill = Some(writes);
    check_cancel(cancel)?;
    Ok(Changes {
        indexes: vec![change],
    })
}

pub(crate) fn prepare_reshape(
    tx: &WriteTransaction,
    table: &str,
    old_schema: &Schema,
    new_schema: &Schema,
    rows: &[(String, Row)],
    cancel: &AtomicBool,
) -> Result<Option<Changes>> {
    let mut changes = Changes::default();
    for old in old_schema.indexes.iter().filter(|index| index.is_ivfflat()) {
        if !new_schema
            .indexes
            .iter()
            .any(|index| index.id == old.id && index.is_ivfflat())
        {
            let mut change = IndexChanges::new(table, old);
            change.clear_entries = true;
            change.remove_centroids = true;
            changes.indexes.push(change);
        }
    }
    for index in new_schema.indexes.iter().filter(|index| index.is_ivfflat()) {
        let centroids = load_centroids(tx, table, index)?;
        let metric = Metric::new(&index.op_type)?;
        let mut change = IndexChanges::new(table, index);
        change.clear_entries = true;
        let mut bytes = 0usize;
        for (key, row) in rows {
            check_cancel(cancel)?;
            if let Some((values, wide)) = vector(new_schema, index, row)? {
                let centroid = nearest(centroids.as_ref(), &values, metric, cancel)?;
                let encoded = encode_entry(centroid, &values, wide);
                bytes = bytes
                    .saturating_add(key.len())
                    .saturating_add(encoded.len());
                if bytes > MAX_SCAN || change.insert.len() >= 100_000 {
                    return Err(Error::resource(
                        "IVFFLAT reshape exceeds local-alpha budget",
                    ));
                }
                change.insert.insert(entry_key(table, index, key)?, encoded);
            }
        }
        changes.indexes.push(change);
    }
    Ok((!changes.is_empty()).then_some(changes))
}

pub(crate) fn cleanup_index(tx: &WriteTransaction, table: &str, index: &Index) -> Result<()> {
    let mut change = IndexChanges::new(table, index);
    change.clear_entries = true;
    change.remove_centroids = true;
    apply(
        tx,
        Some(&Changes {
            indexes: vec![change],
        }),
    )
}

pub(crate) fn cleanup_range(
    tx: &WriteTransaction,
    start: &str,
    end: &str,
    preserve_centroids: bool,
) -> Result<()> {
    if !preserve_centroids {
        tx.open_table(CENTROIDS)
            .map_err(storage)?
            .retain_in(start..end, |_, _| false)
            .map_err(storage)?;
    }
    tx.open_table(ENTRIES)
        .map_err(storage)?
        .retain_in(start..end, |_, _| false)
        .map_err(storage)?;
    tx.open_table(LOCATIONS)
        .map_err(storage)?
        .retain_in(start..end, |_, _| false)
        .map_err(storage)?;
    Ok(())
}

pub(crate) fn remove_tenant(tx: &WriteTransaction, start: &str, end: &str) -> Result<()> {
    cleanup_range(tx, start, end, false)
}

struct GoPcg {
    state: u128,
}

impl GoPcg {
    fn new() -> Self {
        Self { state: 1u128 << 64 }
    }

    fn next(&mut self) -> u64 {
        const MUL: u128 = (2549297995355413924u128 << 64) | 4865540595714422341u128;
        const INC: u128 = (6364136223846793005u128 << 64) | 1442695040888963407u128;
        const CHEAP: u64 = 0xda942042e4dd58b5;
        self.state = self.state.wrapping_mul(MUL).wrapping_add(INC);
        let mut hi = (self.state >> 64) as u64;
        let lo = self.state as u64;
        hi ^= hi >> 32;
        hi = hi.wrapping_mul(CHEAP);
        hi ^= hi >> 48;
        hi.wrapping_mul(lo | 1)
    }

    fn uint32(&mut self) -> u32 {
        (self.next() >> 32) as u32
    }

    fn int_n(&mut self, n: usize) -> usize {
        let n = n as u64;
        if n.is_power_of_two() {
            return (self.next() & (n - 1)) as usize;
        }
        let mut product = (self.next() as u128) * (n as u128);
        if (product as u64) < n {
            let threshold = n.wrapping_neg() % n;
            while (product as u64) < threshold {
                product = (self.next() as u128) * (n as u128);
            }
        }
        (product >> 64) as usize
    }

    fn float32(&mut self) -> f32 {
        ((self.uint32() << 8 >> 8) as f32) / 16_777_216.0
    }
}

fn train(
    samples: &[Vec<f64>],
    lists: usize,
    metric: Metric,
    wide: bool,
    cancel: &AtomicBool,
    centers: &mut Charge,
) -> Result<(bool, Vec<Vec<f64>>)> {
    if samples.is_empty() {
        return Ok((wide, Vec::new()));
    }
    if lists > samples.len() {
        return Err(Error::new(
            20101,
            "HY000",
            format!(
                "internal error: cluster count is larger than vector count {lists} > {}",
                samples.len()
            ),
        ));
    }
    // The schema fixes d <= 4096 and backfill caps n and k at 100000.
    // Both source widths train on f64. The copy path needs no scratch.
    let dimensions = samples[0].len();
    centers
        .grow(lists * (size_of::<Vec<f64>>() + dimensions * size_of::<f64>()))
        .map_err(storage)?;
    if samples.len() == lists {
        let mut copies = Vec::with_capacity(lists);
        for (position, sample) in samples.iter().enumerate() {
            check_batch(position, cancel)?;
            copies.push(sample.clone());
            #[cfg(test)]
            record_work("copy", cancel);
        }
        check_cancel(cancel)?;
        return Ok((wide, copies));
    }
    let mut random = GoPcg::new();
    let mut centroids = Vec::with_capacity(lists);
    centroids.push(samples[random.int_n(samples.len())].clone());
    let distances_charge = centers
        .reserve(samples.len() * size_of::<f64>())
        .map_err(storage)?;
    let mut distances = vec![f64::MAX; samples.len()];
    for position in 1..lists {
        check_cancel(cancel)?;
        let mut total = 0.0f32;
        for (i, (sample, distance)) in samples.iter().zip(&mut distances).enumerate() {
            check_batch(i, cancel)?;
            let next = l2_squared(sample, &centroids[position - 1], wide);
            #[cfg(test)]
            record_work("init", cancel);
            if next < *distance {
                *distance = next;
            }
            total += *distance as f32;
        }
        let mut target = random.float32() * total;
        let mut selected = samples.len() - 1;
        for (position, distance) in distances.iter().enumerate() {
            check_batch(position, cancel)?;
            target -= *distance as f32;
            if target <= 0.0 {
                selected = position;
                break;
            }
        }
        centroids.push(samples[selected].clone());
    }
    drop((distances, distances_charge));
    // Only one iteration's counts and both sum matrices are live at once.
    let per_list = size_of::<usize>()
        + size_of::<Vec<f32>>()
        + size_of::<Vec<f64>>()
        + dimensions * (size_of::<f32>() + size_of::<f64>());
    let _iteration = centers
        .reserve(samples.len() * size_of::<usize>() + lists * per_list)
        .map_err(storage)?;
    let mut assignments = vec![usize::MAX; samples.len()];
    for _ in 0..20 {
        check_cancel(cancel)?;
        let mut counts = vec![0usize; lists];
        let mut sums32 = Vec::with_capacity(lists);
        let mut sums64 = Vec::with_capacity(lists);
        for position in 0..lists {
            check_batch(position, cancel)?;
            sums32.push(vec![0.0f32; samples[0].len()]);
            sums64.push(vec![0.0f64; samples[0].len()]);
        }
        let mut changed = false;
        for (sample, assignment) in samples.iter().zip(&mut assignments) {
            let mut best = None;
            for (position, centroid) in centroids.iter().enumerate() {
                check_batch(position, cancel)?;
                let distance = l2_squared(sample, centroid, wide);
                #[cfg(test)]
                record_work("assign", cancel);
                if best.is_none_or(|(_, current): (usize, f64)| distance < current) {
                    best = Some((position, distance));
                }
            }
            let best = best.map(|(position, _)| position).unwrap();
            changed |= *assignment != best;
            *assignment = best;
            counts[best] += 1;
            for (dimension, value) in sample.iter().enumerate() {
                sums32[best][dimension] += *value as f32;
                sums64[best][dimension] += *value;
            }
        }
        let mut empty_random = GoPcg::new();
        for (position, centroid) in centroids.iter_mut().enumerate() {
            check_batch(position, cancel)?;
            if counts[position] == 0 {
                for value in centroid.iter_mut() {
                    *value = f64::from(empty_random.float32());
                }
            } else {
                for (dimension, value) in centroid.iter_mut().enumerate() {
                    *value = if wide {
                        sums64[position][dimension] / counts[position] as f64
                    } else {
                        f64::from(sums32[position][dimension] / counts[position] as f32)
                    };
                }
            }
            if metric == Metric::Cosine {
                let norm = centroid
                    .iter()
                    .map(|value| value * value)
                    .sum::<f64>()
                    .sqrt();
                if norm != 0.0 {
                    for value in centroid.iter_mut() {
                        *value /= norm;
                    }
                }
            }
        }
        if !changed {
            break;
        }
    }
    check_cancel(cancel)?;
    Ok((wide, centroids))
}

pub(crate) struct Search {
    keys: Vec<String>,
}

impl Search {
    pub(crate) fn for_each_row(
        self,
        view: &View<'_>,
        name: &str,
        cancel: &AtomicBool,
        emit: &mut RowVisitor<'_>,
    ) -> Result<()> {
        view.for_each_row_by_key(name, self.keys, cancel, emit)
    }
}

struct Candidate {
    distance: f64,
    key: String,
}

impl PartialEq for Candidate {
    fn eq(&self, other: &Self) -> bool {
        self.cmp(other).is_eq()
    }
}

impl Eq for Candidate {}

impl PartialOrd for Candidate {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for Candidate {
    fn cmp(&self, other: &Self) -> Ordering {
        // The old entry scan broke equal distances by row-key order.
        self.distance
            .total_cmp(&other.distance)
            .then_with(|| self.key.cmp(&other.key))
    }
}

struct CandidateScan<'a> {
    prefix: &'a str,
    selected: &'a [u64],
    query: &'a [f64],
    metric: Metric,
    wide: bool,
    limit: usize,
    membership: Option<(&'a str, &'a BTreeSet<String>)>,
    range: Option<RangeFilter<'a>>,
}

struct RangeFilter<'a> {
    predicates: &'a [&'a Expr],
    schema: &'a Schema,
    column: usize,
    context: EvalContext<'a>,
}

fn scan_candidates(
    entries: &impl ReadableTable<&'static str, &'static [u8]>,
    scan: &CandidateScan<'_>,
    cancel: &AtomicBool,
    restricted: Option<&[(String, u64)]>,
) -> Result<Vec<Candidate>> {
    let mut candidates: BinaryHeap<Candidate> = BinaryHeap::new();
    let mut key_bytes = 0usize;
    let width = if scan.wide { 8 } else { 4 };
    let mut consider = |row_id: &str, list: u64, bytes: &[u8]| -> Result<()> {
        if bytes.len() != 8 + scan.query.len() * width {
            return Err(storage("invalid persisted IVFFLAT vector width"));
        }
        let (centroid, vector) = decode_entry(bytes, scan.wide)?;
        if centroid != list {
            return Err(storage("IVFFLAT entry belongs to a different list"));
        }
        let distance = scan.metric.distance(&vector, scan.query, scan.wide)?;
        if let Some(range) = &scan.range {
            let mut row = vec![Cell::Null; range.schema.fields.len()];
            row[range.column] = if scan.wide {
                Cell::Vector64(vector)
            } else {
                Cell::Vector(vector.into_iter().map(|v| v as f32).collect())
            };
            for predicate in range.predicates {
                if crate::expr::truth(crate::expr::eval(
                    predicate,
                    Some(range.schema),
                    &row,
                    range.context,
                )?)? != Some(true)
                {
                    return Ok(());
                }
            }
        }
        if candidates.len() == scan.limit {
            let worst = candidates.peek().expect("positive candidate limit");
            if !distance
                .total_cmp(&worst.distance)
                .then_with(|| row_id.cmp(&worst.key))
                .is_lt()
            {
                return Ok(());
            }
            key_bytes -= candidates.pop().expect("full heap").key.len();
        }
        key_bytes = key_bytes.saturating_add(row_id.len());
        if key_bytes > MAX_SCAN {
            return Err(Error::resource("IVFFLAT candidate keys exceed 16 MiB"));
        }
        candidates.push(Candidate {
            distance,
            key: row_id.to_owned(),
        });
        Ok(())
    };
    if let Some(keys) = restricted {
        for (entry, list) in keys {
            check_cancel(cancel)?;
            let physical = list_key(entry, *list)?;
            let value = entries
                .get(physical.as_str())
                .map_err(storage)?
                .ok_or_else(|| storage("missing IVFFLAT entry"))?;
            let (_, row_id) = split_entry_key(entry)?;
            consider(row_id, *list, value.value())?;
        }
    } else {
        for &list in scan.selected {
            check_cancel(cancel)?;
            let prefix = format!("{}{list:016x}/", scan.prefix);
            let end = format!("{prefix}\x7f");
            for found in entries
                .range(prefix.as_str()..end.as_str())
                .map_err(storage)?
            {
                check_cancel(cancel)?;
                let (key, value) = found.map_err(storage)?;
                let row_id = key
                    .value()
                    .strip_prefix(&prefix)
                    .filter(|row| !row.is_empty() && !row.contains('/'))
                    .ok_or_else(|| storage("invalid IVFFLAT range"))?;
                if scan
                    .membership
                    .is_some_and(|(table, keys)| !keys.contains(&format!("{table}/{row_id}")))
                {
                    continue;
                }
                consider(row_id, list, value.value())?;
            }
        }
    }
    Ok(candidates.into_vec())
}

// Restrict eager evaluation to deterministic column/literal predicates. More
// complicated expressions continue on the existing SQL executor path.
fn relational_keys(
    selection: &Expr,
    schema: &Schema,
    view: &View<'_>,
    name: &str,
    context: EvalContext<'_>,
    cancel: &AtomicBool,
) -> Result<Option<BTreeSet<String>>> {
    fn column(expr: &Expr) -> bool {
        match expr {
            Expr::Identifier(name) => !name.value.starts_with('@'),
            Expr::CompoundIdentifier(names) => {
                names.iter().all(|name| !name.value.starts_with('@'))
            }
            _ => false,
        }
    }
    fn safe(expr: &Expr) -> bool {
        match expr {
            Expr::Nested(inner) => safe(inner),
            Expr::BinaryOp {
                left,
                op: BinaryOperator::And | BinaryOperator::Or,
                right,
            } => safe(left) && safe(right),
            Expr::UnaryOp {
                op: sqlparser::ast::UnaryOperator::Not,
                expr,
            } => safe(expr),
            Expr::IsNull(expr) | Expr::IsNotNull(expr) => column(expr),
            Expr::InList { expr, list, .. } => {
                column(expr)
                    && !list.is_empty()
                    && list.iter().all(|value| matches!(value, Expr::Value(_)))
            }
            Expr::Between {
                expr, low, high, ..
            } => {
                column(expr)
                    && matches!(low.as_ref(), Expr::Value(_))
                    && matches!(high.as_ref(), Expr::Value(_))
            }
            Expr::BinaryOp {
                left,
                op:
                    BinaryOperator::Eq
                    | BinaryOperator::NotEq
                    | BinaryOperator::Lt
                    | BinaryOperator::LtEq
                    | BinaryOperator::Gt
                    | BinaryOperator::GtEq,
                right,
            } => {
                (column(left) && matches!(right.as_ref(), Expr::Value(_)))
                    || (column(right) && matches!(left.as_ref(), Expr::Value(_)))
            }
            _ => false,
        }
    }
    if !safe(selection) {
        return Ok(None);
    }
    let mut keys = BTreeSet::new();
    let mut bytes = 0usize;
    let mut fallback = false;
    view.for_each_row(name, cancel, None, None, &mut |(key, row)| {
        match crate::expr::eval(selection, Some(schema), &row, context).and_then(crate::expr::truth)
        {
            Ok(Some(true)) => {}
            Ok(_) => return Ok(true),
            Err(_) => {
                fallback = true;
                return Ok(false);
            }
        }
        bytes = bytes.saturating_add(key.len());
        if bytes > MAX_SCAN {
            fallback = true;
            return Ok(false);
        }
        keys.insert(key);
        Ok(true)
    })?;
    check_cancel(cancel)?;
    Ok((!fallback).then_some(keys))
}

/// Historical reads cannot use the live IVF entries. A distance ORDER BY that
/// would have used the index must keep NULL vectors after real distances, so
/// LIMIT still returns the non-NULL neighbors the index would have returned.
pub(crate) fn historical_distance_nulls_last(
    expr: &Expr,
    projection: &[SelectItem],
    schema: &Schema,
) -> bool {
    let resolved = if let Expr::Identifier(name) = expr {
        crate::bind::resolve_order_identifier(projection, name)
            .ok()
            .flatten()
            .unwrap_or_else(|| expr.clone())
    } else {
        crate::bind::expand_select_aliases(
            expr,
            projection,
            Some(schema),
            crate::bind::SelectAliasMode::BeforeColumns,
        )
    };
    let Some((function, args)) = distance_expression(&resolved) else {
        return false;
    };
    if args.len() != 2 {
        return false;
    }
    let op_type = match function.name.to_string().to_ascii_lowercase().as_str() {
        "l2_distance" | "l2_distance_sq" => "vector_l2_ops",
        "inner_product" => "vector_ip_ops",
        "cosine_distance" => "vector_cosine_ops",
        _ => return false,
    };
    schema.indexes.iter().any(|index| {
        index.is_ivfflat()
            && index.op_type == op_type
            && (indexed_column(args[0], schema) == index.columns.first().copied()
                || indexed_column(args[1], schema) == index.columns.first().copied())
    })
}

fn distance_expression(expression: &Expr) -> Option<(&Function, Vec<&Expr>)> {
    let expression = crate::bind::unparenthesized(expression);
    let Expr::Function(function) = expression else {
        return None;
    };
    let name = function.name.to_string().to_ascii_lowercase();
    let args = crate::bind::args(function).ok()?;
    // Match the sort key itself. Unwrapping ROUND would drop NULL vectors
    // before SQL sorts them and also change NULL ordering on historical reads.
    matches!(
        name.as_str(),
        "l2_distance" | "l2_distance_sq" | "inner_product" | "cosine_distance"
    )
    .then_some((function, args))
}

// MO apply_indices_vector.go::getDistRangeFromFilters: extract only conjuncts
// using the same distance call as ORDER BY. Keep the complete SQL predicate for
// final evaluation, and do not extract from OR or rounded distance expressions.
fn distance_ranges<'a>(
    selection: &'a Expr,
    distance: &Expr,
    ranges: &mut Vec<&'a Expr>,
) -> Option<Expr> {
    fn numeric_literal(expression: &Expr) -> bool {
        match crate::bind::unparenthesized(expression) {
            Expr::Value(Value::Number(_, _)) => true,
            Expr::UnaryOp {
                op: sqlparser::ast::UnaryOperator::Plus | sqlparser::ast::UnaryOperator::Minus,
                expr,
            } => {
                matches!(
                    crate::bind::unparenthesized(expr),
                    Expr::Value(Value::Number(_, _))
                )
            }
            _ => false,
        }
    }
    let expression = crate::bind::unparenthesized(selection);
    if let Expr::BinaryOp {
        left,
        op: BinaryOperator::And,
        right,
    } = expression
    {
        let left = distance_ranges(left, distance, ranges);
        let right = distance_ranges(right, distance, ranges);
        return match (left, right) {
            (Some(left), Some(right)) => Some(Expr::BinaryOp {
                left: Box::new(left),
                op: BinaryOperator::And,
                right: Box::new(right),
            }),
            (left, right) => left.or(right),
        };
    }
    if let Expr::BinaryOp { left, op, right } = expression
        && matches!(
            op,
            BinaryOperator::Lt | BinaryOperator::LtEq | BinaryOperator::Gt | BinaryOperator::GtEq
        )
        && crate::bind::unparenthesized(left) == crate::bind::unparenthesized(distance)
        && numeric_literal(right)
    {
        ranges.push(expression);
        return None;
    }
    Some(selection.clone())
}

fn indexed_column(expression: &Expr, schema: &Schema) -> Option<usize> {
    let name = match crate::bind::unparenthesized(expression) {
        Expr::Identifier(name) => &name.value,
        Expr::CompoundIdentifier(parts) => &parts.last()?.value,
        _ => return None,
    };
    schema
        .fields
        .iter()
        .position(|field| crate::schema::name_eq(&field.name, name))
}

fn excludes_null_vector(expression: &Expr, schema: &Schema, column: usize) -> bool {
    match crate::bind::unparenthesized(expression) {
        Expr::IsNotNull(value) => indexed_column(value, schema) == Some(column),
        Expr::BinaryOp {
            left,
            op: BinaryOperator::And,
            right,
        } => {
            excludes_null_vector(left, schema, column)
                || excludes_null_vector(right, schema, column)
        }
        _ => false,
    }
}

// Only a literal integer IN list can prove a complete, bounded set without
// changing SQL coercion or evaluating an arbitrary predicate early.
fn restricted_primary_keys(
    selection: &Expr,
    schema: &Schema,
    view: &View<'_>,
    name: &str,
    context: EvalContext<'_>,
    cancel: &AtomicBool,
) -> Result<Option<Vec<String>>> {
    let Some(primary) = schema.single_primary() else {
        return Ok(None);
    };
    if schema.extended_primary_format() || !schema.fields[primary].kind.is_integer() {
        return Ok(None);
    }
    let Expr::InList {
        expr,
        list,
        negated: false,
    } = crate::bind::unparenthesized(selection)
    else {
        return Ok(None);
    };
    if indexed_column(expr, schema) != Some(primary) || list.is_empty() || list.len() > 256 {
        return Ok(None);
    }
    let mut keys = BTreeSet::new();
    for item in list {
        let Expr::Value(Value::Number(_, _)) = crate::bind::unparenthesized(item) else {
            return Ok(None);
        };
        let Ok(Cell::Int(number)) = crate::expr::eval(item, None, &[], context) else {
            return Ok(None);
        };
        let Ok(value) = crate::schema::coerce(Cell::Int(number), &schema.fields[primary]) else {
            return Ok(None);
        };
        if value != Cell::Int(number) {
            return Ok(None);
        }
        view.for_each_primary_prefix(name, schema, &[value], cancel, None, &mut |(key, _)| {
            keys.insert(key);
            Ok(true)
        })?;
    }
    Ok(Some(keys.into_iter().collect()))
}

fn scan_restricted_candidates(
    entries: &impl ReadableTable<&'static str, &'static [u8]>,
    locations: &impl ReadableTable<&'static str, u64>,
    table: &str,
    index: &Index,
    keys: &[String],
    scan: &CandidateScan<'_>,
    cancel: &AtomicBool,
) -> Result<Option<Vec<Candidate>>> {
    let mut restricted = Vec::with_capacity(keys.len());
    for key in keys {
        check_cancel(cancel)?;
        let entry = entry_key(table, index, key)?;
        let Some(location) = locations.get(entry.as_str()).map_err(storage)? else {
            // NULL vectors have no location; SQL must retain their rows.
            return Ok(None);
        };
        restricted.push((entry, location.value()));
    }
    scan_candidates(entries, scan, cancel, Some(&restricted)).map(Some)
}

fn plan_search(
    query: &Query,
    select: &Select,
    schema: &Schema,
    view: &View<'_>,
    name: &str,
    context: EvalContext<'_>,
    cancel: &AtomicBool,
) -> Result<Option<Search>> {
    let rank = crate::sql::rank_mode(query);
    if rank == Some(crate::sql::RankMode::Force) {
        return Ok(None);
    }
    if select.distinct.is_some()
        || crate::aggregate::core::needed(query)
        || view.temporary(name)?.is_some()
    {
        return Ok(None);
    }
    let Some(order) = &query.order_by else {
        return Ok(None);
    };
    let [item] = order.exprs.as_slice() else {
        return Ok(None);
    };
    if item.asc == Some(false) || query.limit.is_none() {
        return Ok(None);
    }
    let expression = if let Expr::Identifier(name) = &item.expr {
        crate::bind::resolve_order_identifier(&select.projection, name)?
            .unwrap_or_else(|| item.expr.clone())
    } else {
        crate::bind::expand_select_aliases(
            &item.expr,
            &select.projection,
            Some(schema),
            crate::bind::SelectAliasMode::BeforeColumns,
        )
    };
    let Some((function, args)) = distance_expression(&expression) else {
        return Ok(None);
    };
    if args.len() != 2 {
        return Ok(None);
    }
    let function_name = function.name.to_string().to_ascii_lowercase();
    let op_type = match function_name.as_str() {
        "l2_distance" | "l2_distance_sq" => "vector_l2_ops",
        "inner_product" => "vector_ip_ops",
        "cosine_distance" => "vector_cosine_ops",
        _ => return Ok(None),
    };
    let mut matched = None;
    for index in schema
        .indexes
        .iter()
        .filter(|index| index.is_ivfflat() && index.op_type == op_type)
    {
        for (column, parameter) in [(args[0], args[1]), (args[1], args[0])] {
            if indexed_column(column, schema) == index.columns.first().copied() {
                matched = Some((index, parameter));
                break;
            }
        }
    }
    let Some((index, parameter)) = matched else {
        return Ok(None);
    };
    let mut ranges = Vec::new();
    let remaining = select
        .selection
        .as_ref()
        .and_then(|selection| distance_ranges(selection, &expression, &mut ranges));
    // A filtered query previously evaluated the distance only in SQL. Avoid
    // evaluating arbitrary or volatile expressions an extra time in planning.
    if crate::expr::contains_sleep(parameter)
        || (select.selection.is_some()
            && !matches!(crate::bind::unparenthesized(parameter), Expr::Value(_)))
    {
        return Ok(None);
    }
    let prefilter = if rank == Some(crate::sql::RankMode::Pre) {
        if let Some(selection) = &remaining {
            let Some(keys) = relational_keys(selection, schema, view, name, context, cancel)?
            else {
                return Ok(None);
            };
            Some(keys)
        } else {
            None
        }
    } else {
        None
    };
    let restricted_keys = if let Some(keys) = &prefilter {
        (keys.len() <= 100).then(|| keys.iter().cloned().collect())
    } else if rank == Some(crate::sql::RankMode::Post) {
        None
    } else if let Some(selection) = &remaining {
        let Some(keys) = restricted_primary_keys(selection, schema, view, name, context, cancel)?
        else {
            return Ok(None);
        };
        Some(keys)
    } else {
        None
    };
    let field = &schema.fields[index.columns[0]];
    // NULL vectors have no IVF entry. Retain SQL's NULL rows when a post
    // predicate is not known to exclude them, rather than silently lose them.
    if rank == Some(crate::sql::RankMode::Post)
        && field.nullable
        && ranges.is_empty()
        && !select
            .selection
            .as_ref()
            .is_some_and(|selection| excludes_null_vector(selection, schema, index.columns[0]))
    {
        return Ok(None);
    }
    let (dimension, wide) = match field.kind {
        Kind::Vector(dimension) => (dimension, false),
        Kind::Vector64(dimension) => (dimension, true),
        _ => return Ok(None),
    };
    let Ok(value) = crate::expr::eval(parameter, None, &[], context) else {
        return Ok(None);
    };
    // The index scores at the column's width. Let the SQL evaluator own NULL
    // propagation and coercion when the constant has a different vector type.
    if matches!(
        (&value, wide),
        (Cell::Null, _) | (Cell::Vector64(_), false) | (Cell::Vector(_), true)
    ) {
        return Ok(None);
    }
    let query_vector = match crate::vector::decode(value, wide) {
        Ok(vector) => vector,
        Err(_) if restricted_keys.is_some() => return Ok(None),
        Err(error) => return Err(error),
    };
    if query_vector.len() != dimension {
        if restricted_keys.is_some() {
            return Ok(None);
        }
        return Err(Error::new(
            20101,
            "HY000",
            "internal error: vector dimension not matched",
        ));
    }
    let limit_context = EvalContext {
        subqueries: None,
        ..context
    };
    let limit = crate::expr::row_count(query.limit.as_ref().unwrap(), limit_context, "LIMIT")?;
    let offset = query.offset.as_ref().map_or(Ok(0), |offset| {
        crate::expr::row_count(&offset.value, limit_context, "OFFSET")
    })?;
    // MO's vector planner picks the SORT node's count; its OFFSET remains on
    // the outer sort. Other local paths retain their existing LIMIT+OFFSET.
    let limit = if rank == Some(crate::sql::RankMode::Post) {
        limit
    } else {
        limit.saturating_add(offset)
    };
    // Fixed MO's filtered post planner uses LIMIT buckets, not fudge_factor.
    // Dynamic limits are not literals in that planner and are not expanded.
    let limit = if rank == Some(crate::sql::RankMode::Post)
        && remaining.is_some()
        && matches!(query.limit, Some(Expr::Value(Value::Number(..))))
    {
        let factor = if limit < 50 {
            5.0
        } else if limit < 100 {
            2.0
        } else if limit < 200 {
            1.5
        } else {
            1.3
        };
        ((limit as f64 * factor) as u64).max(limit.saturating_add(10))
    } else {
        limit
    };
    if limit == 0 || limit > MAX_CANDIDATE_LIMIT {
        return Ok(None);
    }
    let metric = Metric::new(&index.op_type)?;
    let table = view.read_key(name)?;
    if let Some(keys) = restricted_keys {
        if prefilter.is_none() && keys.len() < limit as usize {
            return Ok(None);
        }
        let scan = CandidateScan {
            prefix: "",
            selected: &[],
            query: &query_vector,
            metric: if function_name == "l2_distance_sq" {
                Metric::L2Squared
            } else {
                metric
            },
            wide,
            limit: keys.len(),
            membership: None,
            range: (!ranges.is_empty()).then_some(RangeFilter {
                predicates: &ranges,
                schema,
                column: index.columns[0],
                context,
            }),
        };
        let found = match view {
            View::Read(tx, _, _) => scan_restricted_candidates(
                &tx.open_table(ENTRIES).map_err(storage)?,
                &tx.open_table(LOCATIONS).map_err(storage)?,
                &table,
                index,
                &keys,
                &scan,
                cancel,
            )?,
            View::Write(tx, _, _) => scan_restricted_candidates(
                &tx.open_table(ENTRIES).map_err(storage)?,
                &tx.open_table(LOCATIONS).map_err(storage)?,
                &table,
                index,
                &keys,
                &scan,
                cancel,
            )?,
        };
        let Some(mut candidates) = found else {
            return Ok(None);
        };
        candidates.sort_by(|a, b| a.key.cmp(&b.key));
        return Ok(Some(Search {
            keys: candidates
                .into_iter()
                .map(|candidate| format!("{table}/{}", candidate.key))
                .collect(),
        }));
    }
    let centroids = match view {
        View::Read(tx, _, _) => load_centroids_read(tx, &table, index)?,
        View::Write(tx, _, _) => load_centroids(tx, &table, index)?,
    };
    let probes = context.ivf_probe_limit;
    let mut probe_distances: Vec<(f64, u64)> = Vec::new();
    if let Some(centroids) = &centroids {
        for (position, centroid) in centroids.values.iter().enumerate() {
            check_cancel(cancel)?;
            let distance = metric.distance(&query_vector, centroid, wide)?;
            let at =
                probe_distances.partition_point(|(closer, _)| closer.total_cmp(&distance).is_le());
            if at < probes {
                probe_distances.insert(at, (distance, position as u64));
                if probe_distances.len() > probes {
                    probe_distances.pop();
                }
            }
        }
    }
    let selected = if centroids.is_some() {
        probe_distances.into_iter().map(|(_, id)| id).collect()
    } else {
        vec![EMPTY_CENTROID]
    };
    let prefix = prefix(&table, index)?;
    let scan = CandidateScan {
        prefix: &prefix,
        selected: &selected,
        query: &query_vector,
        // An f32 square root can collapse different squared distances into a
        // tie. Rank entries by the requested score before truncating.
        metric: if function_name == "l2_distance_sq" {
            Metric::L2Squared
        } else {
            metric
        },
        wide,
        limit: limit as usize,
        membership: prefilter.as_ref().map(|keys| (table.as_str(), keys)),
        range: (!ranges.is_empty()).then_some(RangeFilter {
            predicates: &ranges,
            schema,
            column: index.columns[0],
            context,
        }),
    };
    let mut candidates = match view {
        View::Read(tx, _, _) => scan_candidates(
            &tx.open_table(ENTRIES).map_err(storage)?,
            &scan,
            cancel,
            None,
        )?,
        View::Write(tx, _, _) => scan_candidates(
            &tx.open_table(ENTRIES).map_err(storage)?,
            &scan,
            cancel,
            None,
        )?,
    };
    candidates.sort_by(|a, b| a.key.cmp(&b.key));
    Ok(Some(Search {
        keys: candidates
            .into_iter()
            .map(|candidate| format!("{table}/{}", candidate.key))
            .collect(),
    }))
}

fn load_centroids_read(
    tx: &crate::kv::ReadTransaction,
    table: &str,
    index: &Index,
) -> Result<Option<Centroids>> {
    let centroids = tx.open_table(CENTROIDS).map_err(storage)?;
    let value = centroids
        .get(centroid_key(table, index)?.as_str())
        .map_err(storage)?;
    value
        .map(|value| {
            let centroids: Centroids = serde_json::from_slice(value.value()).map_err(storage)?;
            centroids.validate()?;
            Ok(centroids)
        })
        .transpose()
}

pub(crate) fn plan(
    query: &Query,
    schema: Option<&Schema>,
    view: &View<'_>,
    name: Option<&str>,
    context: EvalContext<'_>,
    cancel: &AtomicBool,
) -> Result<Option<Search>> {
    let (Some(schema), Some(name)) = (schema, name) else {
        return Ok(None);
    };
    let SetExpr::Select(select) = query.body.as_ref() else {
        return Ok(None);
    };
    plan_search(query, select, schema, view, name, context, cancel)
}

#[cfg(test)]
thread_local! {
    static CANCEL_WORK: std::cell::Cell<(&'static str, usize)> = const { std::cell::Cell::new(("", 0)) };
}

#[cfg(test)]
pub(crate) fn interrupt_after_first(phase: &'static str) {
    CANCEL_WORK.set((phase, 0));
}

#[cfg(test)]
pub(crate) fn finish_interrupt(phase: &'static str) {
    assert_eq!(
        CANCEL_WORK.replace(("", 0)),
        (phase, if phase == "entry" { 1 } else { 64 })
    );
}

#[cfg(test)]
fn record_work(phase: &'static str, cancel: &AtomicBool) {
    let (target, count) = CANCEL_WORK.get();
    if target == phase {
        CANCEL_WORK.set((target, count + 1));
        if count == 0 {
            cancel.store(true, std::sync::atomic::Ordering::Release);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn workspace() -> Charge {
        crate::rocks::sql_writes::SqlWrites::default()
            .charge(0)
            .unwrap()
    }

    #[test]
    fn candidate_decode_work_is_limited_to_selected_lists() {
        let db = crate::kv::Database::builder()
            .create_with_backend(crate::kv::backends::InMemoryBackend::new())
            .unwrap();
        let tx = db.begin_write().unwrap();
        let mut entries = tx.open_table(ENTRIES).unwrap();
        let prefix = "0/default/v/ivfflat/12/";
        let selected = [0];
        let scan = CandidateScan {
            prefix,
            selected: &selected,
            query: &[0.0],
            metric: Metric::L2,
            wide: false,
            limit: 1,
            membership: None,
            range: None,
        };
        for id in 0..3 {
            entries
                .insert(
                    format!("{prefix}{:016x}/{id:04}", 0).as_str(),
                    encode_entry(0, &[f64::from(id)], false).as_slice(),
                )
                .unwrap();
        }
        for other_rows in [0, 100, 1000] {
            for id in 3..other_rows + 3 {
                entries
                    .insert(
                        format!("{prefix}{:016x}/{id:04}", 1).as_str(),
                        encode_entry(1, &[f64::from(id)], false).as_slice(),
                    )
                    .unwrap();
            }
            DECODED_ENTRIES.set(0);
            let candidates =
                scan_candidates(&entries, &scan, &AtomicBool::new(false), None).unwrap();
            let decoded = DECODED_ENTRIES.get();
            eprintln!("unselected={other_rows} decoded={decoded}");
            assert_eq!(candidates[0].key, "0000");
            assert_eq!(decoded, 3, "only the selected list should be decoded");
        }
        entries
            .insert(
                format!("{prefix}{:016x}/000a", 0).as_str(),
                encode_entry(0, &[0.0], false).as_slice(),
            )
            .unwrap();
        DECODED_ENTRIES.set(0);
        let candidates = scan_candidates(&entries, &scan, &AtomicBool::new(false), None).unwrap();
        eprintln!(
            "selected=4 unselected=1000 decoded={}",
            DECODED_ENTRIES.get()
        );
        assert_eq!(DECODED_ENTRIES.get(), 4);
        assert_eq!(candidates.len(), 1);
        assert_eq!(candidates[0].key, "0000");
        assert!(scan_candidates(&entries, &scan, &AtomicBool::new(true), None).is_err());
    }

    #[test]
    fn go_pcg_matches_fixed_reference_values() {
        let mut random = GoPcg::new();
        assert_eq!(random.next(), 0x9927a129abed2903);
        assert_eq!(random.next(), 0x16d0078c4a605356);
        let mut random = GoPcg::new();
        assert_eq!(random.int_n(1000), 598);
        assert_eq!(random.float32(), 0.81261516);
    }

    #[test]
    fn entry_round_trip_preserves_f32_and_f64_values() {
        for wide in [false, true] {
            let values = vec![0.1, -2.5, 3.75];
            let bytes = encode_entry(7, &values, wide);
            let (centroid, decoded) = decode_entry(&bytes, wide).unwrap();
            assert_eq!(centroid, 7);
            if wide {
                assert_eq!(decoded, values);
            } else {
                assert_eq!(
                    decoded,
                    values
                        .into_iter()
                        .map(|v| f64::from(v as f32))
                        .collect::<Vec<_>>()
                );
            }
        }
    }

    #[test]
    fn training_reserves_both_sum_widths_and_releases_scratch() {
        use crate::rocks::sql_writes::{BudgetKind::Workspace, InstanceBudget, TxnBudget};
        let samples = vec![vec![1.; 8]; 16];
        let centers = 4 * (size_of::<Vec<f64>>() + 8 * size_of::<f64>());
        let scratch = (16 + 4) * size_of::<usize>()
            + 4 * (size_of::<Vec<f64>>() + size_of::<Vec<f32>>() + 8 * (4 + 8));
        for limit in [centers + scratch - 1, centers + scratch] {
            let instance = std::sync::Arc::new(InstanceBudget::default());
            let budget = TxnBudget::new(instance.clone(), limit);
            let mut charge = budget.reserve(Workspace, 0).unwrap();
            let result = train(
                &samples,
                4,
                Metric::L2,
                false,
                &AtomicBool::new(false),
                &mut charge,
            );
            if limit < centers + scratch {
                let e = result.unwrap_err();
                assert_eq!((e.code, e.state, e.fatal), (1037, "HY001", false));
            } else {
                assert_eq!(result.unwrap().1.len(), 4);
                assert_eq!(charge.workspace_usage(), (centers, limit));
            }
            drop(charge);
            assert_eq!(budget.used_kind(Workspace), 0);
            assert_eq!(instance.used(Workspace), 0);
        }
    }

    #[test]
    fn nonempty_training_separates_dense_clusters() {
        let samples = vec![
            vec![0.0, 0.0],
            vec![0.1, 0.0],
            vec![10.0, 10.0],
            vec![10.1, 10.0],
        ];
        let (_, centroids) = train(
            &samples,
            2,
            Metric::L2,
            false,
            &AtomicBool::new(false),
            &mut workspace(),
        )
        .unwrap();
        assert_eq!(centroids.len(), 2);
        assert!(centroids.iter().any(|c| c[0] < 1.0));
        assert!(centroids.iter().any(|c| c[0] > 9.0));
    }

    #[test]
    fn interrupt_inside_distance_and_copy_loops() {
        let samples: Vec<_> = (0..130).map(|i| vec![i as f64]).collect();
        let centers = Centroids {
            wide: false,
            values: samples.clone(),
        };
        for phase in ["init", "assign", "nearest", "copy"] {
            let cancel = AtomicBool::new(false);
            interrupt_after_first(phase);
            let error = if phase == "nearest" {
                nearest(Some(&centers), &[129.], Metric::L2, &cancel).unwrap_err()
            } else {
                let lists = if phase == "copy" { samples.len() } else { 129 };
                train(
                    &samples,
                    lists,
                    Metric::L2,
                    false,
                    &cancel,
                    &mut workspace(),
                )
                .unwrap_err()
            };
            assert_eq!(
                (error.code, error.state, error.message.as_str()),
                (1317, "70100", "query interrupted")
            );
            finish_interrupt(phase);
        }
    }

    #[test]
    fn four_cluster_training_preserves_centers_and_entries() {
        let cancel = AtomicBool::new(false);
        let samples: Vec<_> = (0..256).map(|i| vec![100. * (i % 4) as f64]).collect();
        for wide in [false, true] {
            let (_, values) =
                train(&samples, 4, Metric::L2, wide, &cancel, &mut workspace()).unwrap();
            assert_eq!(values, [vec![300.], vec![0.], vec![100.], vec![200.]]);
            let centers = Centroids { wide, values };
            for (i, sample) in samples.iter().enumerate() {
                let id = nearest(Some(&centers), sample, Metric::L2, &cancel).unwrap();
                assert_eq!(
                    encode_entry(id, sample, wide),
                    encode_entry([1, 2, 3, 0][i % 4], sample, wide)
                );
            }
            assert_eq!(
                train(
                    &samples,
                    samples.len(),
                    Metric::L2,
                    wide,
                    &cancel,
                    &mut workspace()
                )
                .unwrap()
                .1,
                samples
            );
        }
    }
}
