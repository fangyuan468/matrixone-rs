//! Autonomous sequence commits must survive rollback of the main row transaction.
use crate::kv::{
    Database, Durability, ReadableDatabase, ReadableTable, TableDefinition, WriteTransaction,
};
use crate::storage::{CATALOG, FORMAT};
use crate::types::*;
use std::{
    collections::{HashMap, HashSet, hash_map::RandomState},
    hash::BuildHasher,
    path::{Path, PathBuf},
    sync::{Mutex, MutexGuard},
};

const COUNTERS: TableDefinition<&str, u64> = TableDefinition::new("counters_v1");
const META: TableDefinition<&str, u64> = TableDefinition::new("meta_v1");
type Identity = (u64, u64);

/// Reject ambiguous or incorrectly versioned counter identities at open.
pub(crate) fn validate_slots(tx: &WriteTransaction, version: u64) -> Result<()> {
    let catalog = tx.open_table(CATALOG).map_err(storage)?;
    for entry in catalog.iter().map_err(storage)? {
        let (_, data) = entry.map_err(storage)?;
        let schema: Schema = serde_json::from_slice(data.value()).map_err(storage)?;
        let mut slots = HashSet::new();
        for (index, field) in schema.fields.iter().enumerate() {
            if field.sequence_slot.is_some_and(|slot| {
                version < 59 || !field.auto_increment || schema.sequence.is_none() || slot >= 64
            }) || (field.auto_increment && !slots.insert(field.sequence_slot.unwrap_or(index)))
            {
                return Err(storage("invalid auto-increment counter slot"));
            }
        }
    }
    Ok(())
}

pub(crate) struct Sequences {
    path: Option<PathBuf>,
    db: Mutex<Option<Database>>,
}

impl Sequences {
    pub(crate) fn open(path: &Path, expected: Option<Identity>) -> Result<Self> {
        let sequences = Self {
            path: Some(path.join(if cfg!(feature = "rocks-sql") {
                "sequences.rocks"
            } else {
                "sequences.redb"
            })),
            db: Mutex::new(None),
        };
        if let Some(expected) = expected {
            let guard = sequences.lock(false)?;
            let tx = guard.as_ref().unwrap().begin_write().map_err(storage)?;
            if identity(&tx)? != expected {
                return Err(storage("sequence store identity mismatch"));
            }
        }
        Ok(sequences)
    }

    pub(crate) fn memory() -> Self {
        Self {
            path: None,
            db: Mutex::new(None),
        }
    }

    fn check_memory_budget(&self, tx: &WriteTransaction) -> Result<()> {
        if self.path.is_none() {
            #[cfg(not(feature = "rocks-sql"))]
            let used = {
                let stats = tx.stats().map_err(storage)?;
                stats
                    .allocated_pages()
                    .saturating_mul(stats.page_size() as u64)
            };
            #[cfg(feature = "rocks-sql")]
            let used = tx.logical_bytes().map_err(storage)?;
            if used > 8 * 1024 * 1024 {
                return Err(Error::resource(
                    "session temporary sequences exceed 8 MiB page budget",
                ));
            }
        }
        Ok(())
    }

    fn lock(&self, create: bool) -> Result<MutexGuard<'_, Option<Database>>> {
        let mut guard = self
            .db
            .lock()
            .map_err(|_| storage("sequence lock poisoned"))?;
        if guard.is_none() {
            let exists = self
                .path
                .as_ref()
                .map(|path| path.try_exists())
                .transpose()
                .map_err(storage)?
                .unwrap_or(false);
            if !exists && !create {
                return Err(storage("required sequence store is missing"));
            }
            let mut builder = Database::builder();
            builder.set_cache_size(512 * 1024);
            let db = match &self.path {
                Some(path) if exists => builder.open(path),
                Some(path) => builder.create(path),
                None => builder.create_with_backend(crate::kv::backends::InMemoryBackend::new()),
            }
            .map_err(storage)?;
            let mut tx = db.begin_write().map_err(storage)?;
            tx.set_durability(Durability::Immediate).map_err(storage)?;
            {
                let mut meta = tx.open_table(META).map_err(storage)?;
                if exists {
                    if meta.get("version").map_err(storage)?.map(|v| v.value()) != Some(1) {
                        return Err(storage("unsupported sequence store format"));
                    }
                } else {
                    meta.insert("version", 1).map_err(storage)?;
                    // Independent OS-seeded standard-library hash states; identity, not a secret.
                    meta.insert("id_hi", RandomState::new().hash_one("mors-sequence-hi"))
                        .map_err(storage)?;
                    meta.insert("id_lo", RandomState::new().hash_one("mors-sequence-lo"))
                        .map_err(storage)?;
                    meta.insert("next_object", 1).map_err(storage)?;
                    tx.open_table(COUNTERS).map_err(storage)?;
                }
            }
            identity(&tx)?;
            tx.commit().map_err(storage)?;
            *guard = Some(db);
        }
        Ok(guard)
    }

    pub(crate) fn create(
        &self,
        main: &WriteTransaction,
        schema: &mut Schema,
        start: u64,
    ) -> Result<()> {
        self.create_with_starts(main, schema, start, None)
    }

    pub(crate) fn create_cloned(
        &self,
        main: &WriteTransaction,
        schema: &mut Schema,
        default_start: u64,
        starts: &HashMap<usize, u64>,
    ) -> Result<()> {
        self.create_with_starts(main, schema, default_start, Some(starts))
    }

    pub(crate) fn create_with_starts(
        &self,
        main: &WriteTransaction,
        schema: &mut Schema,
        default_start: u64,
        starts: Option<&HashMap<usize, u64>>,
    ) -> Result<()> {
        let guard = self.lock(true)?;
        let mut tx = guard.as_ref().unwrap().begin_write().map_err(storage)?;
        tx.set_durability(Durability::Immediate).map_err(storage)?;
        let identity = identity(&tx)?;
        let object;
        {
            let mut meta = tx.open_table(META).map_err(storage)?;
            object = required(&meta, "next_object")?;
            meta.insert(
                "next_object",
                object
                    .checked_add(1)
                    .ok_or_else(|| storage("sequence object IDs exhausted"))?,
            )
            .map_err(storage)?;
            let mut counters = tx.open_table(COUNTERS).map_err(storage)?;
            for (index, field) in schema
                .fields
                .iter()
                .enumerate()
                .filter(|(_, f)| f.auto_increment)
            {
                let start = starts
                    .and_then(|starts| starts.get(&index))
                    .copied()
                    .unwrap_or(default_start);
                counters
                    .insert(
                        format!("{object}/{}", field.sequence_slot.unwrap_or(index)).as_str(),
                        start,
                    )
                    .map_err(storage)?;
            }
        }
        // A failed main DDL can leave an unreachable object. Never reuse its identity.
        self.check_memory_budget(&tx)?;
        tx.commit()
            .map_err(|e| storage(format!("sequence commit outcome unknown: {e}")))?;
        let mut format = main.open_table(FORMAT).map_err(storage)?;
        for (key, value) in [
            ("sequence_id_hi", identity.0),
            ("sequence_id_lo", identity.1),
        ] {
            if format
                .get(key)
                .map_err(storage)?
                .is_some_and(|v| v.value() != value)
            {
                return Err(storage("sequence store identity mismatch"));
            }
            format.insert(key, value).map_err(storage)?;
        }
        schema.sequence = Some(object);
        Ok(())
    }

    /// Return the next assignable user auto-increment value without advancing it.
    pub(crate) fn current(&self, schema: &Schema) -> Result<Option<u64>> {
        let Some(object) = schema.sequence else {
            return Ok(None);
        };
        let Some((index, field)) = schema
            .fields
            .iter()
            .enumerate()
            .find(|(_, field)| field.auto_increment)
        else {
            return Ok(None);
        };
        let guard = self.lock(false)?;
        let tx = guard.as_ref().unwrap().begin_read().map_err(storage)?;
        let counters = tx.open_table(COUNTERS).map_err(storage)?;
        let key = format!("{object}/{}", field.sequence_slot.unwrap_or(index));
        required(&counters, &key).map(Some)
    }

    /// MO clones each auto-increment column's allocation-block high water independently.
    pub(crate) fn clone_starts(&self, schema: &Schema) -> Result<HashMap<usize, u64>> {
        let Some(object) = schema.sequence else {
            return Ok(HashMap::new());
        };
        let guard = self.lock(false)?;
        let tx = guard.as_ref().unwrap().begin_read().map_err(storage)?;
        let counters = tx.open_table(COUNTERS).map_err(storage)?;
        schema
            .fields
            .iter()
            .enumerate()
            .filter(|(_, field)| field.auto_increment)
            .map(|(index, field)| {
                let key = format!("{object}/{}", field.sequence_slot.unwrap_or(index));
                let next = required(&counters, &key)?;
                let start = (next / 10_000)
                    .checked_mul(10_000)
                    .and_then(|base| base.checked_add(10_001))
                    .ok_or_else(|| {
                        Error::new(1690, "22003", "AUTO_INCREMENT value out of range")
                    })?;
                Ok((index, start))
            })
            .collect()
    }

    /// Retain only each assigned column's positive high water while scanning UPDATE rows.
    pub(crate) fn record_update(
        schema: &Schema,
        row: &Row,
        columns: &HashSet<usize>,
        high_water: &mut HashMap<usize, u64>,
    ) -> Result<()> {
        for &index in columns {
            let Some(field) = schema
                .fields
                .get(index)
                .filter(|field| field.auto_increment)
            else {
                return Err(storage("invalid auto-increment update column"));
            };
            let value = match (field.kind == Kind::Uint64, row.get(index)) {
                (true, Some(Cell::UInt(value))) => *value,
                (false, Some(Cell::Int(value))) if *value > 0 => *value as u64,
                (false, Some(Cell::Int(_))) => 0,
                _ => return Err(storage("unvalidated auto-increment update value")),
            };
            high_water
                .entry(index)
                .and_modify(|high| *high = (*high).max(value))
                .or_insert(value);
        }
        Ok(())
    }

    /// Advance explicit UPDATE values without allocating for zero or rewriting the row.
    pub(crate) fn advance_update(
        &self,
        schema: &Schema,
        high_water: &HashMap<usize, u64>,
    ) -> Result<()> {
        if high_water.is_empty() {
            return Ok(());
        }
        let Some(object) = schema.sequence else {
            return Ok(());
        };
        let guard = self.lock(false)?;
        let mut tx = guard.as_ref().unwrap().begin_write().map_err(storage)?;
        tx.set_durability(Durability::Immediate).map_err(storage)?;
        {
            let mut counters = tx.open_table(COUNTERS).map_err(storage)?;
            for (index, high) in high_water {
                let Some(field) = schema
                    .fields
                    .get(*index)
                    .filter(|field| field.auto_increment)
                else {
                    return Err(storage("invalid auto-increment update column"));
                };
                let key = format!("{object}/{}", field.sequence_slot.unwrap_or(*index));
                let mut next = required(&counters, &key)?;
                if field.kind == Kind::Uint64 {
                    if next != 0 && *high >= next {
                        next = high.checked_add(1).unwrap_or(0);
                    }
                } else {
                    next = next.max(*high + 1);
                }
                counters.insert(key.as_str(), next).map_err(storage)?;
            }
        }
        self.check_memory_budget(&tx)?;
        tx.commit()
            .map_err(|e| storage(format!("sequence commit outcome unknown: {e}")))?;
        Ok(())
    }

    pub(crate) fn fill(
        &self,
        schema: &Schema,
        rows: &mut [Row],
        zero_is_auto: bool,
    ) -> Result<u64> {
        let Some(object) = schema.sequence else {
            return Ok(0);
        };
        let guard = self.lock(false)?;
        let mut tx = guard.as_ref().unwrap().begin_write().map_err(storage)?;
        tx.set_durability(Durability::Immediate).map_err(storage)?;
        let mut last = 0;
        let mut exhaustion = None;
        #[cfg(test)]
        let mut test_unsigned = false;
        {
            let mut counters = tx.open_table(COUNTERS).map_err(storage)?;
            'columns: for (index, field) in schema
                .fields
                .iter()
                .enumerate()
                .filter(|(_, f)| f.auto_increment)
            {
                last = 0;
                let key = format!("{object}/{}", field.sequence_slot.unwrap_or(index));
                let mut next = required(&counters, &key)?;
                if field.kind == Kind::Uint64 {
                    #[cfg(test)]
                    {
                        test_unsigned = true;
                    }
                    // Zero is reserved as the exhausted sentinel for this type.
                    let manuals: HashSet<u64> = rows
                        .iter()
                        .filter_map(|row| match row[index] {
                            Cell::UInt(v) if v != 0 => Some(v),
                            _ => None,
                        })
                        .collect();
                    for row in rows.iter_mut() {
                        match row[index] {
                            Cell::Null | Cell::UInt(0)
                                if zero_is_auto || matches!(row[index], Cell::Null) =>
                            {
                                while next != 0 && manuals.contains(&next) {
                                    next = next.checked_add(1).unwrap_or(0);
                                }
                                if next == 0 {
                                    counters.insert(key.as_str(), next).map_err(storage)?;
                                    exhaustion = Some(unsigned_out_of_range());
                                    break 'columns;
                                }
                                row[index] = Cell::UInt(next);
                                last = next;
                                next = next.checked_add(1).unwrap_or(0);
                            }
                            Cell::UInt(value) => {
                                if next != 0 && value >= next {
                                    next = value.checked_add(1).unwrap_or(0);
                                }
                            }
                            _ => return Err(storage("unvalidated auto-increment value")),
                        }
                    }
                    counters.insert(key.as_str(), next).map_err(storage)?;
                    continue;
                }
                let manuals: HashSet<u64> = rows
                    .iter()
                    .filter_map(|row| match row[index] {
                        Cell::Int(v) if v > 0 => Some(v as u64),
                        _ => None,
                    })
                    .collect();
                let high = manuals.iter().copied().max().unwrap_or(0);
                for row in rows.iter_mut() {
                    match row[index] {
                        Cell::Null | Cell::Int(0)
                            if zero_is_auto || matches!(row[index], Cell::Null) =>
                        {
                            while manuals.contains(&next) {
                                next += 1;
                            }
                            let allocated = next;
                            if next != 0 {
                                next = next.checked_add(1).unwrap_or(0);
                            }
                            if allocated == 0 || allocated > maximum(field) {
                                counters
                                    .insert(key.as_str(), next.max(high + 1))
                                    .map_err(storage)?;
                                exhaustion = Some(auto_out_of_range(field, allocated));
                                break 'columns;
                            }
                            row[index] = Cell::Int(allocated as i64);
                            last = allocated;
                        }
                        Cell::Int(v) if v > 0 => next = next.max(v as u64 + 1),
                        Cell::Int(0) => {}
                        // MO's skipped-range filter converts signed negatives to u64:
                        // it discards the holes below this batch's positive high-water mark.
                        // A negative-only batch still never advances the sequence.
                        Cell::Int(_) => next = next.max(high + 1),
                        _ => return Err(storage("unvalidated auto-increment value")),
                    }
                }
                counters
                    .insert(key.as_str(), next.max(high + 1))
                    .map_err(storage)?;
            }
        }
        #[cfg(test)]
        if test_unsigned {
            crate::ownership::checkpoint("uint64_sequence_before_commit")?;
        }
        self.check_memory_budget(&tx)?;
        tx.commit()
            .map_err(|e| storage(format!("sequence commit outcome unknown: {e}")))?;
        #[cfg(test)]
        if test_unsigned {
            crate::ownership::checkpoint("uint64_sequence_after_commit")?;
        }
        // MO consumes a value before checking its target type. The autonomous
        // high water therefore survives the row assignment error as well.
        if let Some(error) = exhaustion {
            return Err(error);
        }
        Ok(last)
    }
}

fn required(table: &impl ReadableTable<&'static str, u64>, key: &str) -> Result<u64> {
    table
        .get(key)
        .map_err(storage)?
        .map(|v| v.value())
        .ok_or_else(|| storage(format!("missing sequence metadata: {key}")))
}
fn identity(tx: &WriteTransaction) -> Result<Identity> {
    let meta = tx.open_table(META).map_err(storage)?;
    Ok((required(&meta, "id_hi")?, required(&meta, "id_lo")?))
}
fn maximum(field: &Field) -> u64 {
    match field.kind {
        Kind::Int8 => i8::MAX as u64,
        Kind::Uint8 => u8::MAX as u64,
        Kind::Int16 => i16::MAX as u64,
        Kind::Uint16 => u16::MAX as u64,
        Kind::Int32 | Kind::Int24 => i32::MAX as u64,
        Kind::Uint32 | Kind::Uint24 => u32::MAX as u64,
        Kind::Uint64 => u64::MAX,
        _ => i64::MAX as u64,
    }
}
fn out_of_range() -> Error {
    Error::new(1264, "22003", "AUTO_INCREMENT value out of range")
}
fn auto_out_of_range(field: &Field, allocated: u64) -> Error {
    let name = match field.kind {
        Kind::Int8 => "tinyint",
        Kind::Int16 => "smallint",
        Kind::Int32 | Kind::Int24 => "int",
        Kind::Int => "bigint",
        Kind::Uint8 => "tinyint unsigned",
        Kind::Uint16 => "smallint unsigned",
        Kind::Uint32 | Kind::Uint24 => "int unsigned",
        _ => return out_of_range(),
    };
    let value = if allocated == 0 {
        maximum(field).saturating_add(1)
    } else {
        allocated
    };
    Error::new(
        1690,
        "22001",
        format!("data out of range: data type {name}, value {value}"),
    )
}
fn unsigned_out_of_range() -> Error {
    Error::new(
        1690,
        "22001",
        "data out of range: data type bigint unsigned, auto_incrment column constant value overflows bigint unsigned",
    )
}

pub(crate) fn expected(main: &WriteTransaction, version: u64) -> Result<Option<Identity>> {
    if version < 3 {
        return Ok(None);
    }
    let format = main.open_table(FORMAT).map_err(storage)?;
    let hi = format
        .get("sequence_id_hi")
        .map_err(storage)?
        .map(|v| v.value());
    let lo = format
        .get("sequence_id_lo")
        .map_err(storage)?
        .map(|v| v.value());
    match (hi, lo) {
        (Some(hi), Some(lo)) => Ok(Some((hi, lo))),
        (None, None) if version >= 4 => {
            // v4 also covers VARCHAR-only stores. Missing identities are only legal
            // when no auto-increment schema requires the autonomous store.
            for entry in main
                .open_table(CATALOG)
                .map_err(storage)?
                .iter()
                .map_err(storage)?
            {
                let (_, data) = entry.map_err(storage)?;
                let schema: Schema = serde_json::from_slice(data.value()).map_err(storage)?;
                if schema.sequence.is_some() || schema.fields.iter().any(|f| f.auto_increment) {
                    return Err(storage(
                        "auto-increment schema is missing sequence identity",
                    ));
                }
            }
            Ok(None)
        }
        _ => Err(storage("missing sequence identity")),
    }
}
