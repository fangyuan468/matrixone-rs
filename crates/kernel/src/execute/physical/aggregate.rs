use super::pipeline::FilterOp;
use super::{
    AGG_HEADROOM_BYTES, ChunkGather, ExecContext, MAX_SPILL_DEPTH, PhysicalOp, agg_spill_threshold,
};
use crate::batch::lease::{Budget, Reservation};
use crate::batch::{BatchValue, DataBatch, DataChunk};
use crate::execute::aggregate::DecimalSum;
use crate::execute::expression::{
    BoundExpr, BoundPredicate, EvalEnv, FastRowValue, KeyAtom, KeyRef, canonical_atom,
};
use crate::execute::spill::{self, HashPartitions, PARTITIONS, read_record};
use crate::types::{Cell, Error, Kind, Result, Schema, bad, check_cancel};
use std::borrow::Cow;
use std::collections::HashSet;
use std::hash::BuildHasher;
use std::sync::atomic::{AtomicBool, Ordering as AtomicOrdering};

pub(in crate::execute) enum AggregateSpec {
    CountAll,
    Count(BoundExpr),
    CountDistinct(BoundExpr),
    Sum {
        expr: BoundExpr,
        kind: Kind,
        distinct: bool,
    },
    Avg {
        expr: BoundExpr,
        kind: Kind,
        distinct: bool,
    },
    Min(BoundExpr),
    Max(BoundExpr),
    Median {
        expr: BoundExpr,
        kind: Kind,
        distinct: bool,
    },
    Bitwise {
        expr: BoundExpr,
        op: crate::aggregate::bitwise::Bitwise,
    },
    Statistic {
        expr: BoundExpr,
        kind: Kind,
        stat: crate::aggregate::statistics::Statistic,
        distinct: bool,
    },
    AnyValue(BoundExpr),
    GroupConcat {
        exprs: Vec<BoundExpr>,
        separator: String,
        distinct: bool,
    },
}

impl AggregateSpec {
    fn input_count(&self) -> usize {
        match self {
            Self::CountAll => 0,
            Self::GroupConcat { exprs, .. } => exprs.len(),
            _ => 1,
        }
    }
}

enum AggState {
    Count(i64),
    DecimalSum {
        sum: Box<DecimalSum>,
        distinct: Option<(HashSet<KeyAtom>, usize)>,
    },
    NumericSum {
        kind: Kind,
        value: Cell,
        distinct: Option<(HashSet<KeyAtom>, usize)>,
    },
    DecimalAvg {
        kind: Kind,
        sum: Box<DecimalSum>,
        count: i64,
        distinct: Option<(HashSet<KeyAtom>, usize)>,
    },
    NumericAvg {
        kind: Kind,
        value: Cell,
        count: i64,
        distinct: Option<(HashSet<KeyAtom>, usize)>,
    },
    Extremum {
        is_max: bool,
        value: Cell,
    },
    Median {
        state: crate::aggregate::median::Median,
        bytes: usize,
        distinct: Option<HashSet<KeyAtom>>,
    },
    Bitwise {
        op: crate::aggregate::bitwise::Bitwise,
        value: Cell,
        bytes: usize,
    },
    Statistic {
        stat: crate::aggregate::statistics::Statistic,
        kind: Kind,
        moments: crate::aggregate::statistics::Moments,
        bytes: usize,
        distinct: Option<HashSet<KeyAtom>>,
    },
    AnyValue {
        value: Cell,
        bytes: usize,
    },
    GroupConcat {
        separator: String,
        result: Option<Vec<u8>>,
        bytes: usize,
        distinct: Option<HashSet<Vec<KeyAtom>>>,
    },
}

fn check_distinct_atom(
    distinct: &mut Option<(HashSet<KeyAtom>, usize)>,
    val: &Cell,
) -> Result<bool> {
    let Some((set, bytes)) = distinct.as_mut() else {
        return Ok(true);
    };
    let atom = canonical_atom(val)?;
    if set.contains(&atom) {
        return Ok(false);
    }
    *bytes = bytes.saturating_add(128 + crate::aggregate::core::key_payload(val));
    if *bytes > crate::types::MAX_RESULT {
        return Err(Error::resource("group/DISTINCT state exceeds 4 MiB"));
    }
    set.insert(atom);
    Ok(true)
}

fn check_distinct_charged(
    distinct: &mut Option<HashSet<KeyAtom>>,
    bytes: &mut usize,
    val: &Cell,
) -> Result<bool> {
    let Some(set) = distinct.as_mut() else {
        return Ok(true);
    };
    let atom = canonical_atom(val)?;
    if set.contains(&atom) {
        return Ok(false);
    }
    crate::aggregate::core::charge(bytes, 128 + crate::aggregate::core::key_payload(val))?;
    set.insert(atom);
    Ok(true)
}

impl AggState {
    fn new(spec: &AggregateSpec, budget: &Budget) -> Result<Self> {
        Ok(match spec {
            AggregateSpec::CountAll | AggregateSpec::Count(_) | AggregateSpec::CountDistinct(_) => {
                Self::Count(0)
            }
            AggregateSpec::Sum { kind, distinct, .. } => {
                let d = distinct.then(|| (HashSet::new(), 0));
                match kind {
                    Kind::Decimal(..) => Self::DecimalSum {
                        sum: Box::new(DecimalSum::new(kind.clone(), budget)?),
                        distinct: d,
                    },
                    _ => Self::NumericSum {
                        kind: kind.clone(),
                        value: Cell::Null,
                        distinct: d,
                    },
                }
            }
            AggregateSpec::Avg { kind, distinct, .. } => {
                let d = distinct.then(|| (HashSet::new(), 0));
                match kind {
                    Kind::Decimal(..) => Self::DecimalAvg {
                        kind: kind.clone(),
                        sum: Box::new(DecimalSum::new(kind.clone(), budget)?),
                        count: 0,
                        distinct: d,
                    },
                    _ => Self::NumericAvg {
                        kind: kind.clone(),
                        value: Cell::Null,
                        count: 0,
                        distinct: d,
                    },
                }
            }
            AggregateSpec::Min(_) => Self::Extremum {
                is_max: false,
                value: Cell::Null,
            },
            AggregateSpec::Max(_) => Self::Extremum {
                is_max: true,
                value: Cell::Null,
            },
            AggregateSpec::Median { kind, distinct, .. } => Self::Median {
                state: crate::aggregate::median::Median::new(Some(kind)),
                bytes: 0,
                distinct: distinct.then(HashSet::new),
            },
            AggregateSpec::Bitwise { op, .. } => Self::Bitwise {
                op: *op,
                value: Cell::Null,
                bytes: 0,
            },
            AggregateSpec::Statistic {
                kind,
                stat,
                distinct,
                ..
            } => Self::Statistic {
                stat: *stat,
                kind: kind.clone(),
                moments: crate::aggregate::statistics::Moments::default(),
                bytes: 0,
                distinct: distinct.then(HashSet::new),
            },
            AggregateSpec::AnyValue(_) => Self::AnyValue {
                value: Cell::Null,
                bytes: 0,
            },
            AggregateSpec::GroupConcat {
                separator,
                distinct,
                ..
            } => Self::GroupConcat {
                separator: separator.clone(),
                result: None,
                bytes: 0,
                distinct: distinct.then(HashSet::new),
            },
        })
    }

    fn push_inputs_fast(
        spec: &AggregateSpec,
        chunk: &DataChunk,
        physical: usize,
        env: &EvalEnv<'_>,
        cancel: &AtomicBool,
        patterns: &crate::like::Patterns,
        out: &mut Vec<FastRowValue>,
    ) -> Result<()> {
        match spec {
            AggregateSpec::CountAll => Ok(()),
            AggregateSpec::GroupConcat { exprs, .. } => {
                for expr in exprs {
                    out.push(expr.fast_row_with_env(chunk, physical, env, cancel, patterns)?);
                }
                Ok(())
            }
            AggregateSpec::Count(expr)
            | AggregateSpec::CountDistinct(expr)
            | AggregateSpec::Sum { expr, .. }
            | AggregateSpec::Avg { expr, .. }
            | AggregateSpec::Min(expr)
            | AggregateSpec::Max(expr)
            | AggregateSpec::Median { expr, .. }
            | AggregateSpec::Bitwise { expr, .. }
            | AggregateSpec::Statistic { expr, .. }
            | AggregateSpec::AnyValue(expr) => {
                out.push(expr.fast_row_with_env(chunk, physical, env, cancel, patterns)?);
                Ok(())
            }
        }
    }

    fn update_fast_slice(
        &mut self,
        spec: &AggregateSpec,
        vals: &[FastRowValue],
        time_zone: &crate::time_zone::TimeZone,
        distinct: &mut DistinctCounts<'_>,
        slot: usize,
    ) -> Result<()> {
        match (self, spec) {
            (
                Self::DecimalSum {
                    sum,
                    distinct: None,
                },
                AggregateSpec::Sum { .. },
            ) => sum.push_value(vals[0].as_batch_value()),
            (
                Self::DecimalAvg {
                    sum,
                    count,
                    distinct: None,
                    ..
                },
                AggregateSpec::Avg { .. },
            ) => {
                if !matches!(vals[0], FastRowValue::Null) {
                    sum.push_value(vals[0].as_batch_value())?;
                    *count = count.checked_add(1).ok_or_else(|| bad("AVG overflow"))?;
                }
                Ok(())
            }
            (other, _) => {
                let cells: Vec<Cell> = vals
                    .iter()
                    .map(|v| v.as_batch_value().into_cell())
                    .collect();
                other.update_cell_slice(spec, &cells, time_zone, distinct, slot)
            }
        }
    }

    fn update_cell_slice(
        &mut self,
        spec: &AggregateSpec,
        vals: &[Cell],
        time_zone: &crate::time_zone::TimeZone,
        distinct: &mut DistinctCounts<'_>,
        slot: usize,
    ) -> Result<()> {
        match (self, spec) {
            (Self::Count(count), AggregateSpec::CountAll) => {
                *count = count.checked_add(1).ok_or_else(|| bad("COUNT overflow"))?;
            }
            (Self::Count(count), AggregateSpec::Count(_)) => {
                if vals[0] != Cell::Null {
                    *count = count.checked_add(1).ok_or_else(|| bad("COUNT overflow"))?;
                }
            }
            (Self::Count(count), AggregateSpec::CountDistinct(_)) => {
                distinct.add(slot, &vals[0], count)?;
            }
            (Self::DecimalSum { sum, distinct }, AggregateSpec::Sum { .. }) => {
                let val = &vals[0];
                if *val != Cell::Null && check_distinct_atom(distinct, val)? {
                    sum.push_value(BatchValue::from_cell(val))?;
                }
            }
            (
                Self::NumericSum {
                    kind,
                    value,
                    distinct,
                },
                AggregateSpec::Sum { .. },
            ) => {
                let val = &vals[0];
                if *val != Cell::Null && check_distinct_atom(distinct, val)? {
                    *value = crate::aggregate::core::numeric_add(kind, value, val)?;
                }
            }
            (
                Self::DecimalAvg {
                    sum,
                    count,
                    distinct,
                    ..
                },
                AggregateSpec::Avg { .. },
            ) => {
                let val = &vals[0];
                if *val != Cell::Null && check_distinct_atom(distinct, val)? {
                    sum.push_value(BatchValue::from_cell(val))?;
                    *count = count.checked_add(1).ok_or_else(|| bad("AVG overflow"))?;
                }
            }
            (
                Self::NumericAvg {
                    kind,
                    value,
                    count,
                    distinct,
                },
                AggregateSpec::Avg { .. },
            ) => {
                let val = &vals[0];
                if *val != Cell::Null && check_distinct_atom(distinct, val)? {
                    *value = crate::aggregate::core::numeric_add(kind, value, val)?;
                    *count = count.checked_add(1).ok_or_else(|| bad("AVG overflow"))?;
                }
            }
            (Self::Extremum { is_max, value }, AggregateSpec::Min(_) | AggregateSpec::Max(_)) => {
                let val = &vals[0];
                if *val != Cell::Null {
                    let replace = match &*value {
                        Cell::Null => true,
                        current => {
                            let order = crate::expr::compare(val, current)?;
                            if *is_max {
                                order.is_gt()
                            } else {
                                order.is_lt()
                            }
                        }
                    };
                    if replace {
                        *value = val.clone();
                    }
                }
            }
            (
                Self::Median {
                    state,
                    bytes,
                    distinct,
                },
                AggregateSpec::Median { .. },
            ) => {
                let val = &vals[0];
                if *val != Cell::Null && check_distinct_charged(distinct, bytes, val)? {
                    state.add(val.clone(), bytes)?;
                }
            }
            (Self::Bitwise { op, value, bytes }, AggregateSpec::Bitwise { .. }) => {
                let val = &vals[0];
                if *val != Cell::Null {
                    op.add(value, val.clone(), bytes)?;
                }
            }
            (
                Self::Statistic {
                    stat: _,
                    kind: _,
                    moments,
                    bytes,
                    distinct,
                },
                AggregateSpec::Statistic { .. },
            ) => {
                let val = &vals[0];
                if *val != Cell::Null && check_distinct_charged(distinct, bytes, val)? {
                    moments.add(val.clone())?;
                }
            }
            (Self::AnyValue { value, bytes }, AggregateSpec::AnyValue(_)) => {
                let val = &vals[0];
                if *val != Cell::Null && *value == Cell::Null {
                    crate::aggregate::core::charge(
                        bytes,
                        128 + crate::aggregate::core::key_payload(val),
                    )?;
                    *value = val.clone();
                }
            }
            (
                Self::GroupConcat {
                    separator,
                    result,
                    bytes,
                    distinct,
                },
                AggregateSpec::GroupConcat { exprs, .. },
            ) => {
                if vals.contains(&Cell::Null) {
                    return Ok(());
                }
                if let Some(set) = distinct.as_mut() {
                    let keys: Vec<KeyAtom> = vals
                        .iter()
                        .map(canonical_atom)
                        .collect::<Result<Vec<_>>>()?;
                    if set.contains(&keys) {
                        return Ok(());
                    }
                    crate::aggregate::core::charge(
                        bytes,
                        128 + vals
                            .iter()
                            .map(|v| 64 + crate::aggregate::core::key_payload(v))
                            .sum::<usize>(),
                    )?;
                    set.insert(keys);
                }
                let mut unit = Vec::new();
                for (value, expr) in vals.iter().zip(exprs) {
                    let text = crate::string_functions::expansion_bytes(
                        value.clone(),
                        expr.kind(),
                        time_zone,
                    )?
                    .unwrap();
                    crate::string_functions::append_bytes(&mut unit, &text)?;
                }
                if unit.len() > u16::MAX as usize {
                    return Err(bad("GROUP_CONCAT row exceeds 65535 bytes"));
                }
                let additional = unit.len() + if result.is_none() { 0 } else { separator.len() };
                crate::aggregate::core::charge(bytes, additional)?;
                let had_row = result.is_some();
                let buf = result.get_or_insert_with(Vec::new);
                if had_row {
                    crate::string_functions::append_bytes(buf, separator.as_bytes())?;
                }
                crate::string_functions::append_bytes(buf, &unit)?;
            }
            _ => unreachable!(),
        }
        Ok(())
    }

    fn finish(self) -> Result<Cell> {
        Ok(match self {
            Self::Count(count) => Cell::Int(count),
            Self::DecimalSum { sum, .. } => sum.finish()?.value().clone(),
            Self::NumericSum { value, .. }
            | Self::Extremum { value, .. }
            | Self::Bitwise { value, .. }
            | Self::AnyValue { value, .. } => value,
            Self::DecimalAvg {
                kind, sum, count, ..
            } => crate::aggregate::core::finish_avg_cell(&kind, sum.finish()?.value(), count)?,
            Self::NumericAvg {
                kind, value, count, ..
            } => crate::aggregate::core::finish_avg_cell(&kind, &value, count)?,
            Self::Median { mut state, .. } => state.finish()?,
            Self::Statistic {
                stat,
                kind,
                moments,
                ..
            } => moments.finish(stat, &kind)?,
            Self::GroupConcat { result, .. } => match result {
                None => Cell::Null,
                Some(buf) => crate::string_functions::byte_cell(buf),
            },
        })
    }
}

fn key_hash(hash: &ahash::RandomState, key: &[KeyAtom]) -> u64 {
    hash.hash_one(key)
}

fn key_hash_refs(hash: &ahash::RandomState, key: &[KeyRef<'_>]) -> u64 {
    hash.hash_one(key)
}

#[cfg(test)]
thread_local! {
    pub(super) static FORCE_DISTINCT_COLLISIONS: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    pub(super) static CUT_DISTINCT_BYTES: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
    pub(super) static DISTINCT_INSERTS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    pub(super) static CANCEL_AGG_SPILL_REPLAY: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

// Split the existing writer allowance equally between buffering and the
// directory. Each chain stays in one partition. A missing fingerprint bit
// rules out a match, but a hit always requires the full key comparison.
const COUNT_BUFFER: usize = spill::PARTITION_BUFFER_BYTES / 2;
#[derive(Clone, Copy, Default)]
struct SpillBucket {
    head: u32,
    fingerprints: u32,
}
const BUCKETS_PER_PART: usize = COUNT_BUFFER / size_of::<SpillBucket>();

// A state index identifies both the group and the aggregate within this table.
// Indices stay stable across bucket rehashes, until drain_into_gather.
struct DistinctCounts<'a> {
    cancel: &'a AtomicBool,
    buckets: Vec<SpillBucket>,
    budget: &'a Budget,
    keys: HashSet<(usize, KeyAtom)>,
    ticket: Reservation,
    bytes: usize,
    parts: Option<HashPartitions>,
    depth: usize,
    record: Vec<u8>,
    max_record: usize,
    limit: usize,
}

impl<'a> DistinctCounts<'a> {
    fn new(budget: &'a Budget, cancel: &'a AtomicBool, depth: usize) -> Result<Self> {
        Ok(Self {
            budget,
            cancel,
            buckets: Vec::new(),
            keys: HashSet::new(),
            ticket: budget.reserve(0)?,
            bytes: 0,
            parts: None,
            depth,
            record: Vec::new(),
            max_record: 0,
            // Leave room for the upstream batch and partition writers even
            // under a small parent budget. Replay runs after the input stops.
            limit: if depth == 0 {
                crate::types::MAX_RESULT
                    .min(agg_spill_threshold(budget))
                    .min(budget.available() / 2)
            } else {
                crate::types::MAX_RESULT
            },
        })
    }

    fn add(&mut self, slot: usize, value: &Cell, count: &mut i64) -> Result<()> {
        if *value == Cell::Null {
            return Ok(());
        }
        // A non-resident vector still needs its full canonical form for
        // probing the hash set and the on-disk collision chain.
        let payload = crate::aggregate::core::key_payload(value);
        let probe = (self.depth == 0 && matches!(value, Cell::Vector(_) | Cell::Vector64(_)))
            .then(|| self.budget.reserve(payload))
            .transpose()?;
        let key = (slot, canonical_atom(value)?);
        if self.keys.contains(&key) {
            return Ok(());
        }
        // Freeze admission after the first spill. A later increase in available
        // memory must never put a previously spilled key in the resident set.
        let charge = 128 + payload;
        let next = self.bytes.saturating_add(charge);
        let extra = if probe.is_some() { 128 } else { charge };
        if self.parts.is_none() && next <= self.limit && self.budget.available() >= extra {
            drop(probe);
            self.ticket.resize(next)?;
            self.bytes = next;
            self.keys.insert(key);
            *count = count.checked_add(1).ok_or_else(|| bad("COUNT overflow"))?;
            #[cfg(test)]
            DISTINCT_INSERTS.set(DISTINCT_INSERTS.get() + 1);
            return Ok(());
        }
        if self.depth >= MAX_SPILL_DEPTH || charge > crate::types::MAX_RESULT {
            return Err(Error::resource(
                "COUNT DISTINCT partition exceeds memory budget",
            ));
        }
        // Charge the bucket directory here. The file owns its writer reservation.
        if charge > self.max_record {
            self.ticket
                .resize(self.bytes + PARTITIONS * COUNT_BUFFER + charge)?;
            self.record.reserve_exact(charge - self.record.len());
            self.max_record = charge;
        }
        self.spill_key(key, value)
    }

    fn spill_key(&mut self, key: (usize, KeyAtom), value: &Cell) -> Result<()> {
        if self.parts.is_none() {
            self.parts = Some(HashPartitions::new(
                "mors-exec-count",
                PARTITIONS,
                self.budget,
            )?);
            self.buckets
                .resize(PARTITIONS * BUCKETS_PER_PART, SpillBucket::default());
        }
        let parts = self
            .parts
            .as_mut()
            .ok_or_else(|| bad("missing spilled count-distinct partitions"))?;
        let hash = self.keys.hasher().hash_one(&key);
        #[cfg(test)]
        let hash = if FORCE_DISTINCT_COLLISIONS.get() {
            0
        } else {
            hash
        };
        let partition = hash as usize % PARTITIONS;
        let bucket_index = hash as usize % self.buckets.len();
        let bucket = &mut self.buckets[bucket_index];
        let bit = 1u32 << (hash >> 59);
        let slot =
            u32::try_from(key.0).map_err(|_| Error::resource("COUNT DISTINCT slot overflow"))?;
        let record = &mut self.record;
        if bucket.fingerprints & bit != 0 {
            let mut offset = bucket.head;
            while offset != 0 {
                check_cancel(self.cancel)?;
                parts.read_indexed(partition, offset, record, self.max_record)?;
                let mut cur = spill::Cursor::new(record);
                let previous = cur.u32()?;
                if previous >= offset {
                    return Err(Error::new(
                        1105,
                        "HY000",
                        "invalid COUNT DISTINCT spill chain",
                    ));
                }
                if cur.u32()? == slot {
                    let _decoded = self.budget.reserve(record.len())?;
                    if KeyRef::from_cell(&cur.decode_cell()?)?.matches(&key.1) {
                        return Ok(());
                    }
                }
                offset = previous;
            }
        }
        record.clear();
        record.extend_from_slice(&bucket.head.to_le_bytes());
        record.extend_from_slice(&slot.to_le_bytes());
        spill::encode_cell(value, record)?;
        bucket.head = parts.write_indexed(partition, record, COUNT_BUFFER)?;
        bucket.fingerprints |= bit;
        Ok(())
    }

    fn finish(self, states: &mut [AggState], exec: &ExecContext<'_, '_, '_>) -> Result<()> {
        let Some(mut parts) = self.parts else {
            return Ok(());
        };
        parts.finish_writers()?;
        #[cfg(test)]
        {
            let cut = CUT_DISTINCT_BYTES.replace(0);
            if cut > 0 {
                parts.truncate_last_for_test(cut);
            }
        }
        drop(self.buckets);
        drop(self.keys);
        drop(self.record);
        drop(self.ticket);
        exec.stats
            .spill_partitions
            .fetch_add(parts.non_empty_partitions() as u64, AtomicOrdering::Relaxed);
        exec.stats
            .spill_bytes
            .fetch_add(parts.total_bytes() as u64, AtomicOrdering::Relaxed);
        for p in 0..parts.partition_count() {
            check_cancel(exec.cancel)?;
            if let Some(mut reader) = parts.open_partition(p)? {
                let mut child = Self::new(self.budget, self.cancel, self.depth + 1)?;
                // The reader owns the record. Charge the decoded value and canonical key.
                let buffer = self.budget.reserve(self.max_record * 2)?;
                while let Some(record) = read_group_record(&mut reader, exec.cancel)? {
                    let mut cur = spill::Cursor::new(record);
                    let _previous = cur.u32()?;
                    let slot = cur.u32()? as usize;
                    let Some(AggState::Count(count)) = states.get_mut(slot) else {
                        return Err(bad("invalid COUNT DISTINCT spill slot"));
                    };
                    let value = cur.decode_cell()?;
                    cur.finish()?;
                    child.add(slot, &value, count)?;
                }
                drop(reader);
                drop(buffer);
                parts.remove_partition(p);
                child.finish(states, exec)?;
            }
        }
        Ok(())
    }
}

fn read_group_record<'a>(
    reader: &'a mut spill::PartitionReader,
    cancel: &AtomicBool,
) -> Result<Option<&'a [u8]>> {
    let record = read_record(reader)?;
    if record.is_some() {
        #[cfg(test)]
        if CANCEL_AGG_SPILL_REPLAY.replace(false) {
            cancel.store(true, AtomicOrdering::Release);
        }
        check_cancel(cancel)?;
    }
    Ok(record)
}

struct GroupEntry {
    hash: u64,
    next: usize,
}

struct AggTable<'a> {
    aggregates: &'a [AggregateSpec],
    budget: &'a Budget,
    time_zone: crate::time_zone::TimeZone,
    hash_state: ahash::RandomState,
    key_len: usize,
    entries: Vec<GroupEntry>,
    atoms: Vec<KeyAtom>,
    cells: Vec<Cell>,
    states: Vec<AggState>,
    distinct: DistinctCounts<'a>,
    buckets: Vec<usize>,
    bucket_ticket: Reservation,
    entry_ticket: Reservation,
    rows_ticket: Reservation,
    approx_bytes: usize,
    spill_new_groups: bool,
    scratch_fast: Vec<FastRowValue>,
}

impl<'a> AggTable<'a> {
    fn new(
        key_len: usize,
        aggregates: &'a [AggregateSpec],
        cancel: &'a AtomicBool,
        budget: &'a Budget,
        time_zone: crate::time_zone::TimeZone,
    ) -> Result<Self> {
        Ok(Self {
            aggregates,
            budget,
            time_zone,
            hash_state: ahash::RandomState::new(),
            key_len,
            entries: Vec::new(),
            atoms: Vec::new(),
            cells: Vec::new(),
            states: Vec::new(),
            distinct: DistinctCounts::new(budget, cancel, 0)?,
            buckets: Vec::new(),
            bucket_ticket: budget.reserve(0)?,
            entry_ticket: budget.reserve(0)?,
            rows_ticket: budget.reserve(0)?,
            approx_bytes: 0,
            spill_new_groups: false,
            scratch_fast: Vec::new(),
        })
    }

    fn find(&self, hash: u64, atoms: &[KeyAtom]) -> Result<Option<usize>> {
        if self.buckets.is_empty() {
            return Ok(None);
        }
        let mut cursor = self.buckets[hash as usize % self.buckets.len()];
        while cursor != usize::MAX {
            let entry = &self.entries[cursor];
            if entry.hash == hash
                && &self.atoms[cursor * self.key_len..(cursor + 1) * self.key_len] == atoms
            {
                return Ok(Some(cursor));
            }
            cursor = entry.next;
        }
        Ok(None)
    }

    fn find_refs(&self, hash: u64, keys: &[KeyRef<'_>]) -> Option<usize> {
        if self.buckets.is_empty() {
            return None;
        }
        let mut cursor = self.buckets[hash as usize % self.buckets.len()];
        while cursor != usize::MAX {
            let entry = &self.entries[cursor];
            if entry.hash == hash {
                let entry_atoms = &self.atoms[cursor * self.key_len..(cursor + 1) * self.key_len];
                if entry_atoms
                    .iter()
                    .zip(keys)
                    .all(|(atom, key)| key.matches(atom))
                {
                    return Some(cursor);
                }
            }
            cursor = entry.next;
        }
        None
    }

    fn update_existing_direct(
        &mut self,
        idx: usize,
        chunk: &DataChunk,
        physical: usize,
        env: &EvalEnv<'_>,
        cancel: &AtomicBool,
        patterns: &crate::like::Patterns,
    ) -> Result<()> {
        let agg_len = self.aggregates.len();
        let entry_states = &mut self.states[idx * agg_len..(idx + 1) * agg_len];
        for (i, (state, spec)) in entry_states.iter_mut().zip(self.aggregates).enumerate() {
            self.scratch_fast.clear();
            AggState::push_inputs_fast(
                spec,
                chunk,
                physical,
                env,
                cancel,
                patterns,
                &mut self.scratch_fast,
            )?;
            state.update_fast_slice(
                spec,
                &self.scratch_fast,
                &self.time_zone,
                &mut self.distinct,
                idx * agg_len + i,
            )?;
        }
        Ok(())
    }

    fn insert_new_fast(
        &mut self,
        hash: u64,
        atoms: &[KeyAtom],
        cells: &[Cell],
        inputs: Vec<FastRowValue>,
        can_spill: bool,
        cancel: &AtomicBool,
    ) -> Result<std::result::Result<(), Vec<FastRowValue>>> {
        let row_bytes = self.row_bytes_estimate(cells, atoms);
        let bucket_grow = if self.buckets.is_empty() || self.entries.len() >= self.buckets.len() {
            (self.buckets.len() * 2).max(16) * std::mem::size_of::<usize>()
        } else {
            0
        };
        let entry_grow = if self.entries.len() == self.entries.capacity() {
            (self.entries.capacity() * 2).max(16) * std::mem::size_of::<GroupEntry>()
        } else {
            0
        };
        let next_approx = self.approx_bytes.saturating_add(row_bytes);
        let reserve_need = bucket_grow + entry_grow + row_bytes;
        if self.spill_new_groups
            || (can_spill
                && (self.approx_bytes >= agg_spill_threshold(self.budget)
                    || self.budget.available().saturating_sub(reserve_need) < AGG_HEADROOM_BYTES))
        {
            // Never admit a spilled group into this table later, even if
            // releasing an upstream batch restores the available budget.
            self.spill_new_groups = true;
            return Ok(Err(inputs));
        }

        check_cancel(cancel)?;
        if bucket_grow > 0 {
            let next_buckets = (self.buckets.len() * 2).max(16);
            self.bucket_ticket = self.budget.reserve(bucket_grow)?;
            self.buckets.resize(next_buckets, usize::MAX);
            self.buckets.fill(usize::MAX);
            for (i, entry) in self.entries.iter_mut().enumerate() {
                let b = entry.hash as usize % self.buckets.len();
                entry.next = self.buckets[b];
                self.buckets[b] = i;
            }
        }
        if entry_grow > 0 {
            self.entry_ticket = self.budget.reserve(entry_grow)?;
        }
        self.rows_ticket.resize(next_approx)?;
        self.approx_bytes = next_approx;

        let state_start = self.states.len();
        self.states.reserve(self.aggregates.len());
        let mut offset = 0usize;
        for spec in self.aggregates {
            let count = spec.input_count();
            let slice = &inputs[offset..offset + count];
            offset += count;
            let mut st = match AggState::new(spec, self.budget) {
                Ok(st) => st,
                Err(e) => {
                    self.states.truncate(state_start);
                    return Err(e);
                }
            };
            if let Err(e) = st.update_fast_slice(
                spec,
                slice,
                &self.time_zone,
                &mut self.distinct,
                self.states.len(),
            ) {
                self.states.truncate(state_start);
                return Err(e);
            }
            self.states.push(st);
        }
        let b = hash as usize % self.buckets.len();
        let index = self.entries.len();
        self.atoms.extend_from_slice(atoms);
        self.cells.extend_from_slice(cells);
        self.entries.push(GroupEntry {
            hash,
            next: self.buckets[b],
        });
        self.buckets[b] = index;
        Ok(Ok(()))
    }

    fn row_bytes_estimate(&self, cells: &[Cell], atoms: &[KeyAtom]) -> usize {
        cells
            .iter()
            .zip(atoms)
            .map(|(c, atom)| {
                size_of::<Cell>() + crate::types::row_cell_payload(c) + atom.size_bytes()
            })
            .sum::<usize>()
            + self.aggregates.len() * 96
    }

    fn insert_or_update(
        &mut self,
        hash: u64,
        atoms: &[KeyAtom],
        cells: &[Cell],
        inputs: Vec<Cell>,
        can_spill: bool,
        cancel: &AtomicBool,
    ) -> Result<std::result::Result<(), Vec<Cell>>> {
        if let Some(idx) = self.find(hash, atoms)? {
            let agg_len = self.aggregates.len();
            let entry_states = &mut self.states[idx * agg_len..(idx + 1) * agg_len];
            let mut offset = 0usize;
            for (i, (state, spec)) in entry_states.iter_mut().zip(self.aggregates).enumerate() {
                let count = spec.input_count();
                state.update_cell_slice(
                    spec,
                    &inputs[offset..offset + count],
                    &self.time_zone,
                    &mut self.distinct,
                    idx * agg_len + i,
                )?;
                offset += count;
            }
            return Ok(Ok(()));
        }
        let fast_inputs: Vec<FastRowValue> = inputs.into_iter().map(FastRowValue::Cell).collect();
        match self.insert_new_fast(hash, atoms, cells, fast_inputs, can_spill, cancel)? {
            Ok(()) => Ok(Ok(())),
            Err(rejected) => Ok(Err(rejected
                .into_iter()
                .map(FastRowValue::into_cell)
                .collect())),
        }
    }

    fn drain_into_gather(
        mut self,
        group_empty_ok: bool,
        exec: &ExecContext<'_, '_, '_>,
        gather: &mut ChunkGather<'_>,
        sink: &mut dyn FnMut(DataChunk) -> Result<()>,
    ) -> Result<()> {
        drop(self.buckets);
        drop(self.bucket_ticket);
        drop(self.atoms);
        self.distinct.finish(&mut self.states, exec)?;
        let cancel = exec.cancel;
        let agg_len = self.aggregates.len();
        if self.entries.is_empty() && group_empty_ok {
            let mut row = Vec::with_capacity(agg_len);
            for spec in self.aggregates {
                row.push(AggState::new(spec, self.budget)?.finish()?);
            }
            gather.push_cells(&row, cancel, sink)?;
        } else {
            let count = self.entries.len();
            let mut cell_iter = self.cells.into_iter();
            let mut state_iter = self.states.into_iter();
            let mut row = Vec::with_capacity(self.key_len + agg_len);
            for _ in 0..count {
                check_cancel(cancel)?;
                row.clear();
                for _ in 0..self.key_len {
                    row.push(cell_iter.next().unwrap());
                }
                for _ in 0..agg_len {
                    row.push(state_iter.next().unwrap().finish()?);
                }
                gather.push_cells(&row, cancel, sink)?;
            }
        }
        Ok(())
    }
}

pub(in crate::execute) struct HashAggregateOp {
    pub(in crate::execute) input: Box<PhysicalOp>,
    pub(in crate::execute) group_by: Vec<BoundExpr>,
    pub(in crate::execute) aggregates: Vec<AggregateSpec>,
    pub(in crate::execute) output_schema: Schema,
    pub(in crate::execute) json_distinct: bool,
}

impl HashAggregateOp {
    fn group_key<'a>(
        &self,
        value: BatchValue<'a>,
        exec: &ExecContext<'_, '_, '_>,
        key_memory: &mut Vec<Reservation>,
    ) -> Result<KeyRef<'a>> {
        if self.json_distinct
            && let BatchValue::Json(text) = value
        {
            let (key, ticket) = crate::json::distinct_key(text, exec.cancel, exec.budget)?;
            key_memory.push(ticket);
            return Ok(KeyRef::Json(Cow::Owned(key)));
        }
        KeyRef::from_batch_value(value)
    }

    fn direct_counts(&self, exec: &ExecContext<'_, '_, '_>) -> Result<Option<Vec<i64>>> {
        if !self.group_by.is_empty() || self.aggregates.is_empty() {
            return Ok(None);
        }
        match self.input.as_ref() {
            PhysicalOp::ColumnScan(scan)
                if scan.predicate.is_none()
                    && scan.lookup.is_none()
                    && scan.prune.is_empty()
                    && scan.ivfflat_query.is_none()
                    && scan.fulltext_filter.is_none()
                    && !scan.include_row_key
                    && !exec.charge_candidate_scans
                    && exec.runtime_filters.filters_for(scan.scan_id).is_empty() =>
            {
                let columns = self
                    .aggregates
                    .iter()
                    .map(|spec| match spec {
                        AggregateSpec::CountAll => Some(None),
                        AggregateSpec::Count(BoundExpr::Slot { slot, .. }) => scan
                            .output_sources
                            .get(usize::from(slot.0))
                            .map(|&(_, column)| Some(column)),
                        _ => None,
                    })
                    .collect::<Option<Vec<_>>>();
                let Some(columns) = columns else {
                    return Ok(None);
                };
                let temporary = exec.view.temporary(&scan.table)?;
                let view = temporary.as_ref().unwrap_or(exec.view);
                let Ok(_scratch) = exec.budget.reserve(crate::types::MAX_SCAN) else {
                    return Ok(None);
                };
                exec.coordinator.borrow_mut().pause(|| {
                    view.parallel_count_with_budget(
                        &scan.table,
                        &scan.schema,
                        exec.cancel,
                        &columns,
                        exec.budget,
                    )
                })
            }
            PhysicalOp::Filter(FilterOp {
                input,
                predicate: BoundPredicate::Expr(_),
            }) if self
                .aggregates
                .iter()
                .all(|spec| matches!(spec, AggregateSpec::CountAll)) =>
            {
                let PhysicalOp::ColumnScan(scan) = input.as_ref() else {
                    return Ok(None);
                };
                if scan.predicate.is_some() || scan.lookup.is_some() || scan.include_row_key {
                    return Ok(None);
                }
                let (Some(filter), Some(context)) = (&scan.fulltext_filter, exec.eval_env.context)
                else {
                    return Ok(None);
                };
                let temporary = exec.view.temporary(&scan.table)?;
                let view = temporary.as_ref().unwrap_or(exec.view);
                Ok(
                    crate::fulltext::run_count(view, &scan.table, &scan.schema, filter, context)?
                        .map(|count| vec![count; self.aggregates.len()]),
                )
            }
            _ => Ok(None),
        }
    }

    fn encode_spill_row(
        group_cells: &[Cell],
        agg_inputs: &[Cell],
        out: &mut Vec<u8>,
    ) -> Result<()> {
        out.clear();
        for c in group_cells {
            spill::encode_cell(c, out)?;
        }
        for c in agg_inputs {
            spill::encode_cell(c, out)?;
        }
        Ok(())
    }

    pub(super) fn execute(
        &self,
        exec: &ExecContext<'_, '_, '_>,
        sink: &mut dyn FnMut(DataChunk) -> Result<()>,
    ) -> Result<()> {
        if let Some(counts) = self.direct_counts(exec)? {
            let bytes = DataBatch::scan_allocation_bound(&self.output_schema, counts.len(), 1, 0)?;
            let ticket = exec.budget.reserve(bytes)?;
            let mut batch = DataBatch::new_empty(&self.output_schema, None)?;
            for (column, count) in counts.into_iter().enumerate() {
                batch.push_projected_exec_value(column, &Cell::Int(count))?;
            }
            batch.finish_projected_row();
            return sink(DataChunk::from_batch(batch, ticket)?);
        }
        let time_zone = exec
            .eval_env
            .context
            .map_or_else(crate::time_zone::TimeZone::utc, |c| c.time_zone.clone());
        let mut table = AggTable::new(
            self.group_by.len(),
            &self.aggregates,
            exec.cancel,
            exec.budget,
            time_zone,
        )?;
        let hash_state = table.hash_state.clone();
        let mut partitions: Option<HashPartitions> = None;
        let can_spill = !self.group_by.is_empty();
        let mut rec_buf = Vec::new();
        let seed = 0x94d0_49bb_1331_11ebu64;

        let patterns = crate::like::Patterns::default();
        let agg_exec = exec.without_limit_stop();
        let total_agg_inputs: usize = self.aggregates.iter().map(AggregateSpec::input_count).sum();
        let mut fallback_group: Vec<Option<Cell>> =
            (0..self.group_by.len()).map(|_| None).collect();
        let mut cells = Vec::with_capacity(self.group_by.len());
        let mut atoms = Vec::with_capacity(self.group_by.len());
        let mut key_memory = Vec::new();
        let mut spill_cells = Vec::with_capacity(total_agg_inputs);
        let mut agg_inputs = Vec::with_capacity(total_agg_inputs);
        let empty_group = self.group_by.is_empty();
        #[cfg(test)]
        let mut traced_batches = 0usize;
        #[cfg(test)]
        let mut traced_rows = 0usize;
        self.input.execute(&agg_exec, &mut |chunk| {
            check_cancel(exec.cancel)?;
            let count = chunk.selected().len();
            #[cfg(test)]
            {
                traced_batches += 1;
                traced_rows += count;
            }
            for row in 0..count {
                let physical = chunk.selected().get(row)? as usize;
                if empty_group {
                    if !table.entries.is_empty() {
                        table.update_existing_direct(
                            0,
                            &chunk,
                            physical,
                            &exec.eval_env,
                            exec.cancel,
                            &patterns,
                        )?;
                    } else {
                        agg_inputs.clear();
                        for spec in &self.aggregates {
                            AggState::push_inputs_fast(
                                spec,
                                &chunk,
                                physical,
                                &exec.eval_env,
                                exec.cancel,
                                &patterns,
                                &mut agg_inputs,
                            )?;
                        }
                        let hash = key_hash_refs(&hash_state, &[]);
                        let taken_inputs = std::mem::replace(
                            &mut agg_inputs,
                            Vec::with_capacity(total_agg_inputs),
                        );
                        let _ = table.insert_new_fast(
                            hash,
                            &[],
                            &[],
                            taken_inputs,
                            false,
                            exec.cancel,
                        )?;
                    }
                    continue;
                }
                cells.clear();
                atoms.clear();
                key_memory.clear();
                fallback_group.fill(None);
                for (i, expr) in self.group_by.iter().enumerate() {
                    if !matches!(expr, BoundExpr::Slot { .. }) {
                        let cell = expr.row_with_env(
                            &chunk,
                            physical,
                            &exec.eval_env,
                            exec.cancel,
                            &patterns,
                        )?;
                        fallback_group[i] = Some(cell);
                    }
                }
                let mut get_key = |i: usize| {
                    let value = match &self.group_by[i] {
                        BoundExpr::Slot { slot, .. } => chunk
                            .columns()
                            .get(slot.0 as usize)
                            .ok_or_else(|| bad("invalid group slot"))?
                            .value(physical)?,
                        _ => BatchValue::from_cell(
                            fallback_group[i]
                                .as_ref()
                                .ok_or_else(|| bad("missing group expression"))?,
                        ),
                    };
                    self.group_key(value, exec, &mut key_memory)
                };
                let mut stack_refs: [KeyRef<'_>; 8] = std::array::from_fn(|_| KeyRef::Null);
                let heap_refs;
                let key_refs = if self.group_by.len() <= stack_refs.len() {
                    let keys = &mut stack_refs[..self.group_by.len()];
                    for (i, key) in keys.iter_mut().enumerate() {
                        *key = get_key(i)?;
                    }
                    &keys[..]
                } else {
                    heap_refs = (0..self.group_by.len())
                        .map(get_key)
                        .collect::<Result<Vec<_>>>()?;
                    &heap_refs[..]
                };
                let hash = key_hash_refs(&hash_state, key_refs);
                if let Some(idx) = table.find_refs(hash, key_refs) {
                    table.update_existing_direct(
                        idx,
                        &chunk,
                        physical,
                        &exec.eval_env,
                        exec.cancel,
                        &patterns,
                    )?;
                    continue;
                }
                agg_inputs.clear();
                for spec in &self.aggregates {
                    AggState::push_inputs_fast(
                        spec,
                        &chunk,
                        physical,
                        &exec.eval_env,
                        exec.cancel,
                        &patterns,
                        &mut agg_inputs,
                    )?;
                }
                for kr in key_refs {
                    if let KeyRef::Vector(v) = kr {
                        let elem = if matches!(v, crate::vector::VectorView::Single(_)) {
                            4
                        } else {
                            8
                        };
                        key_memory.push(exec.budget.reserve(v.len() * (size_of::<u64>() + elem))?);
                    }
                    atoms.push(kr.to_atom());
                }
                for (i, expr) in self.group_by.iter().enumerate() {
                    if let Some(cell) = fallback_group[i].take() {
                        cells.push(cell);
                    } else {
                        let BoundExpr::Slot { slot, .. } = expr else {
                            unreachable!()
                        };
                        cells.push(
                            chunk.columns()[slot.0 as usize]
                                .value(physical)?
                                .into_cell(),
                        );
                    }
                }
                let allow_spill = can_spill && partitions.is_none();
                let taken_inputs =
                    std::mem::replace(&mut agg_inputs, Vec::with_capacity(total_agg_inputs));
                if let Err(unapplied) = table.insert_new_fast(
                    hash,
                    &atoms,
                    &cells,
                    taken_inputs,
                    can_spill,
                    exec.cancel,
                )? {
                    if allow_spill {
                        partitions = Some(HashPartitions::new(
                            "mors-exec-agg",
                            PARTITIONS,
                            exec.budget,
                        )?);
                    }
                    let parts = partitions.as_mut().unwrap();
                    spill_cells.clear();
                    spill_cells.extend(unapplied.into_iter().map(FastRowValue::into_cell));
                    Self::encode_spill_row(&cells, &spill_cells, &mut rec_buf)?;
                    let p = ((hash ^ seed) as usize) % parts.partition_count();
                    parts.write_record(p, &rec_buf)?;
                }
            }
            Ok(())
        })?;
        drop(cells);
        drop(atoms);
        drop(key_memory);
        #[cfg(test)]
        {
            crate::aggregate::core::GROUP_BATCH_TRACE
                .with(|trace| trace.set((traced_batches, traced_rows)));
            if !self.aggregates.is_empty() {
                crate::aggregate::FIXED_DECIMAL_BATCH_TRACE
                    .with(|trace| trace.set((traced_batches, traced_rows)));
            }
            crate::exec_guard::record_batch_agg_batches(traced_batches);
        }

        let mut gather = ChunkGather::new(self.output_schema.clone(), exec.budget);
        let group_empty_ok = self.group_by.is_empty() && partitions.is_none();
        table.drain_into_gather(group_empty_ok, exec, &mut gather, sink)?;

        if let Some(mut parts) = partitions {
            parts.finish_writers()?;
            #[cfg(test)]
            {
                let limit = crate::sort::TEST_SORT_SPILL_LIMIT.with(std::cell::Cell::get);
                if limit < usize::MAX && parts.total_bytes() > limit {
                    return Err(Error::resource("distinct spill limit exceeded"));
                }
            }
            #[cfg(test)]
            crate::sort::TEST_SORT_SPILLED.with(|cell| cell.set(true));
            exec.stats
                .spill_partitions
                .fetch_add(parts.non_empty_partitions() as u64, AtomicOrdering::Relaxed);
            exec.stats
                .spill_bytes
                .fetch_add(parts.total_bytes() as u64, AtomicOrdering::Relaxed);
            for p in 0..parts.partition_count() {
                check_cancel(exec.cancel)?;
                if let Some(reader) = parts.open_partition(p)? {
                    self.execute_partition(reader, 0, exec, &mut gather, sink)?;
                }
                parts.remove_partition(p);
            }
        }
        gather.flush(exec.cancel, sink)
    }

    fn execute_partition(
        &self,
        mut reader: spill::PartitionReader,
        depth: usize,
        exec: &ExecContext<'_, '_, '_>,
        gather: &mut ChunkGather<'_>,
        sink: &mut dyn FnMut(DataChunk) -> Result<()>,
    ) -> Result<()> {
        let time_zone = exec
            .eval_env
            .context
            .map_or_else(crate::time_zone::TimeZone::utc, |c| c.time_zone.clone());
        let mut table = AggTable::new(
            self.group_by.len(),
            &self.aggregates,
            exec.cancel,
            exec.budget,
            time_zone,
        )?;
        let hash_state = table.hash_state.clone();
        let mut sub_parts: Option<HashPartitions> = None;
        let mut cells = Vec::with_capacity(self.group_by.len());
        let mut atoms = Vec::with_capacity(self.group_by.len());
        let mut key_memory = Vec::new();
        let total_agg_inputs: usize = self.aggregates.iter().map(AggregateSpec::input_count).sum();
        let seed = 0xbf58_476d_1ce4_e5b9u64.wrapping_add(depth as u64);

        while let Some(rec) = read_group_record(&mut reader, exec.cancel)? {
            let mut cur = spill::Cursor::new(rec);
            cells.clear();
            atoms.clear();
            key_memory.clear();
            for _ in 0..self.group_by.len() {
                let c = cur.decode_cell()?;
                if matches!(&c, Cell::Vector(_) | Cell::Vector64(_)) {
                    key_memory.push(exec.budget.reserve(
                        crate::types::row_cell_payload(&c)
                            + crate::aggregate::core::key_payload(&c),
                    )?);
                }
                atoms.push(
                    self.group_key(BatchValue::from_cell(&c), exec, &mut key_memory)?
                        .to_atom(),
                );
                cells.push(c);
            }
            let mut agg_inputs = Vec::with_capacity(total_agg_inputs);
            for _ in 0..total_agg_inputs {
                agg_inputs.push(cur.decode_cell()?);
            }
            cur.finish()?;
            let hash = key_hash(&hash_state, &atoms);
            let can_spill = depth < MAX_SPILL_DEPTH;
            if let Err(_unapplied) =
                table.insert_or_update(hash, &atoms, &cells, agg_inputs, can_spill, exec.cancel)?
            {
                if sub_parts.is_none() {
                    sub_parts = Some(HashPartitions::new(
                        "mors-exec-agg-r",
                        PARTITIONS,
                        exec.budget,
                    )?);
                }
                let parts = sub_parts.as_mut().unwrap();
                let p = ((hash ^ seed) as usize) % parts.partition_count();
                parts.write_record(p, rec)?;
            }
        }
        drop(reader);
        drop(cells);
        drop(atoms);
        drop(key_memory);

        table.drain_into_gather(false, exec, gather, sink)?;
        if let Some(mut parts) = sub_parts {
            parts.finish_writers()?;
            #[cfg(test)]
            crate::sort::TEST_SORT_SPILLED.with(|cell| cell.set(true));
            exec.stats
                .spill_partitions
                .fetch_add(parts.non_empty_partitions() as u64, AtomicOrdering::Relaxed);
            exec.stats
                .spill_bytes
                .fetch_add(parts.total_bytes() as u64, AtomicOrdering::Relaxed);
            for p in 0..parts.partition_count() {
                check_cancel(exec.cancel)?;
                if let Some(sub_reader) = parts.open_partition(p)? {
                    self.execute_partition(sub_reader, depth + 1, exec, gather, sink)?;
                }
                parts.remove_partition(p);
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spilled_group_stays_partitioned_when_parent_credit_returns() {
        let parent = Budget::new(2 * AGG_HEADROOM_BYTES);
        let budget = Budget::with_parent(2 * AGG_HEADROOM_BYTES, &parent);
        let cancel = AtomicBool::new(false);
        let mut table =
            AggTable::new(1, &[], &cancel, &budget, crate::time_zone::TimeZone::utc()).unwrap();
        let mut insert = |n| {
            let cells = [Cell::Int(n)];
            let atoms = [canonical_atom(&cells[0]).unwrap()];
            let hash = key_hash(&table.hash_state, &atoms);
            table
                .insert_or_update(hash, &atoms, &cells, vec![], true, &cancel)
                .unwrap()
                .is_ok()
        };
        assert!(insert(1));
        let held = parent.reserve(AGG_HEADROOM_BYTES).unwrap();
        assert!(!insert(2));
        drop(held);
        assert!(insert(1), "resident groups keep accepting rows");
        assert!(!insert(2), "spilled group split by changing headroom");
        assert_eq!(table.entries.len(), 1);
        drop(table);
        assert_eq!(parent.used(), 0);
    }
}
