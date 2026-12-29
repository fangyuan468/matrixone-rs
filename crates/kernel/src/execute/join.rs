//! Staged, in-memory fixed-width inner join.
use std::hash::{BuildHasher, Hasher};
use std::mem::size_of;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

use super::Flow;
use crate::batch::{
    BatchValue, DataChunk, SlotId,
    lease::{Budget, Reservation},
};
use crate::decimal::FixedDecimal;
use crate::keys::ComparisonKey;
use crate::types::{Error, Kind, Result, bad, check_cancel};

const NONE: u32 = u32::MAX;
const MAX_CHAIN: usize = 4096;

#[derive(Clone, Copy, PartialEq, Eq)]
enum KeyDomain {
    Signed,
    Unsigned,
    MixedInt,
    Decimal,
    Float,
    Bool,
    Text,
    Date,
    DateTime,
    Timestamp,
    Time,
    Bytes,
}

struct KeyPart {
    build: SlotId,
    probe: SlotId,
    build_unsigned: bool,
    probe_unsigned: bool,
    domain: KeyDomain,
}

pub(super) struct KeyLayout(Vec<KeyPart>);

impl KeyLayout {
    pub(super) fn key_count(&self) -> usize {
        self.0.len()
    }
    pub(super) fn is_int_part(&self, part_index: usize) -> bool {
        matches!(
            self.0.get(part_index).map(|part| part.domain),
            Some(KeyDomain::Signed | KeyDomain::Unsigned | KeyDomain::MixedInt)
        )
    }
    fn fixed_width(&self) -> Option<usize> {
        let mut total = 0usize;
        for part in &self.0 {
            let part_bytes = match part.domain {
                KeyDomain::Signed | KeyDomain::Unsigned | KeyDomain::MixedInt => 16,
                KeyDomain::Float | KeyDomain::Time => 8,
                KeyDomain::Date => 4,
                KeyDomain::Bool => 1,
                KeyDomain::Decimal
                | KeyDomain::Text
                | KeyDomain::DateTime
                | KeyDomain::Timestamp
                | KeyDomain::Bytes => return None,
            };
            total = total.checked_add(part_bytes)?;
        }
        Some(total)
    }
    pub(super) fn build_key_value(
        &self,
        chunk: &DataChunk,
        row: usize,
        part_index: usize,
    ) -> Result<Option<i128>> {
        self.int_value(chunk, row, &self.0[part_index], true)
    }
    pub(super) fn probe_key_value(
        &self,
        chunk: &DataChunk,
        row: usize,
        part_index: usize,
    ) -> Result<Option<i128>> {
        self.int_value(chunk, row, &self.0[part_index], false)
    }
    pub(super) fn bind(parts: &[(SlotId, Kind, SlotId, Kind)]) -> Result<Self> {
        if parts.is_empty() {
            return Err(bad("join needs at least one key"));
        }
        let mut keys = Vec::with_capacity(parts.len());
        for (build, left, probe, right) in parts {
            let domain = if left.is_integer() && right.is_integer() {
                match ComparisonKey::bind(left, right)
                    .ok_or_else(|| Error::unsupported("unsupported join comparison"))?
                {
                    ComparisonKey::Signed => KeyDomain::Signed,
                    ComparisonKey::Unsigned => KeyDomain::Unsigned,
                    ComparisonKey::ExactNumeric => KeyDomain::MixedInt,
                }
            } else if (left.is_integer() || matches!(left, Kind::Decimal(..)))
                && (right.is_integer() || matches!(right, Kind::Decimal(..)))
            {
                let _ = ComparisonKey::bind(left, right)
                    .ok_or_else(|| Error::unsupported("unsupported join comparison"))?;
                KeyDomain::Decimal
            } else if (matches!(left, Kind::Float32 | Kind::Float)
                || left.is_integer()
                || matches!(left, Kind::Decimal(..)))
                && (matches!(right, Kind::Float32 | Kind::Float)
                    || right.is_integer()
                    || matches!(right, Kind::Decimal(..)))
                && (matches!(left, Kind::Float32 | Kind::Float)
                    || matches!(right, Kind::Float32 | Kind::Float))
            {
                KeyDomain::Float
            } else if matches!((left, right), (Kind::Bool, Kind::Bool)) {
                KeyDomain::Bool
            } else if left.is_text() && right.is_text() {
                KeyDomain::Text
            } else if matches!((left, right), (Kind::Date, Kind::Date)) {
                KeyDomain::Date
            } else if matches!((left, right), (Kind::DateTime(_), Kind::DateTime(_))) {
                KeyDomain::DateTime
            } else if matches!((left, right), (Kind::Timestamp(_), Kind::Timestamp(_))) {
                KeyDomain::Timestamp
            } else if matches!((left, right), (Kind::Time(_), Kind::Time(_))) {
                KeyDomain::Time
            } else if left.is_binary() && right.is_binary() {
                KeyDomain::Bytes
            } else {
                return Err(Error::unsupported("unsupported join key types"));
            };
            keys.push(KeyPart {
                build: *build,
                probe: *probe,
                build_unsigned: *left == Kind::Uint64,
                probe_unsigned: *right == Kind::Uint64,
                domain,
            });
        }
        Ok(Self(keys))
    }

    fn int_value(
        &self,
        chunk: &DataChunk,
        row: usize,
        part: &KeyPart,
        build: bool,
    ) -> Result<Option<i128>> {
        let (slot, unsigned) = if build {
            (part.build, part.build_unsigned)
        } else {
            (part.probe, part.probe_unsigned)
        };
        let value = chunk.value(slot, row)?;
        match (&part.domain, value, unsigned) {
            (_, BatchValue::Null, _) => Ok(None),
            (
                KeyDomain::Signed | KeyDomain::MixedInt | KeyDomain::Decimal,
                BatchValue::Int(v),
                false,
            ) => Ok(Some(i128::from(v))),
            (
                KeyDomain::Unsigned | KeyDomain::MixedInt | KeyDomain::Decimal,
                BatchValue::UInt(v),
                true,
            ) => Ok(Some(i128::from(v))),
            _ => Err(Error::unsupported(
                "value outside bound join comparison domain",
            )),
        }
    }

    fn encode_part(
        &self,
        chunk: &DataChunk,
        row: usize,
        part: &KeyPart,
        build: bool,
        out: &mut Vec<u8>,
    ) -> Result<bool> {
        let (slot, unsigned) = if build {
            (part.build, part.build_unsigned)
        } else {
            (part.probe, part.probe_unsigned)
        };
        let value = chunk.value(slot, row)?;
        if matches!(value, BatchValue::Null) {
            return Ok(false);
        }
        match part.domain {
            KeyDomain::Signed | KeyDomain::Unsigned | KeyDomain::MixedInt => {
                let Some(v) = self.int_value(chunk, row, part, build)? else {
                    return Ok(false);
                };
                out.extend_from_slice(&v.to_le_bytes());
            }
            KeyDomain::Decimal => {
                let normalized = match value {
                    BatchValue::Int(v) if !unsigned => Some(FixedDecimal {
                        coefficient: i128::from(v),
                        scale: 0,
                    }),
                    BatchValue::UInt(v) if unsigned => Some(FixedDecimal {
                        coefficient: i128::from(v),
                        scale: 0,
                    }),
                    BatchValue::Decimal(d) => Some(d),
                    BatchValue::DecimalText(s) => FixedDecimal::parse(s),
                    _ => {
                        return Err(Error::unsupported(
                            "value outside bound join comparison domain",
                        ));
                    }
                };
                if let Some(mut d) = normalized {
                    while d.scale > 0 && d.coefficient % 10 == 0 {
                        d.coefficient /= 10;
                        d.scale -= 1;
                    }
                    if d.coefficient == 0 {
                        d.scale = 0;
                    }
                    let scale = u16::try_from(d.scale)
                        .map_err(|_| Error::resource("join decimal key scale overflow"))?;
                    out.push(1);
                    out.extend_from_slice(&d.coefficient.to_le_bytes());
                    out.extend_from_slice(&scale.to_le_bytes());
                } else if let BatchValue::DecimalText(s) = value {
                    let trimmed = s.trim();
                    let len = u32::try_from(trimmed.len())
                        .map_err(|_| Error::resource("join key length overflow"))?;
                    out.push(2);
                    out.extend_from_slice(&len.to_le_bytes());
                    out.extend_from_slice(trimmed.as_bytes());
                } else {
                    unreachable!();
                }
            }
            KeyDomain::Text => {
                let s = match value {
                    BatchValue::Text(s) => s,
                    _ => {
                        return Err(Error::unsupported(
                            "value outside bound join comparison domain",
                        ));
                    }
                };
                let len = u32::try_from(s.len())
                    .map_err(|_| Error::resource("join key length overflow"))?;
                out.extend_from_slice(&len.to_le_bytes());
                out.extend_from_slice(s.as_bytes());
            }
            KeyDomain::Date => {
                let days = match value {
                    BatchValue::DateDays(days) => days,
                    BatchValue::Date(s) => crate::batch::canonical_date_days(s)
                        .ok_or_else(|| Error::unsupported("invalid date value in join key"))?,
                    _ => {
                        return Err(Error::unsupported(
                            "value outside bound join comparison domain",
                        ));
                    }
                };
                out.extend_from_slice(&days.to_le_bytes());
            }
            KeyDomain::Float => {
                let f = match value {
                    BatchValue::Float(v) => v,
                    BatchValue::Int(v) if !unsigned => v as f64,
                    BatchValue::UInt(v) if unsigned => v as f64,
                    BatchValue::Decimal(d) => (d.coefficient as f64) / 10f64.powi(d.scale as i32),
                    BatchValue::DecimalText(s) => s.trim().parse::<f64>().unwrap_or(f64::NAN),
                    _ => {
                        return Err(Error::unsupported(
                            "value outside bound join comparison domain",
                        ));
                    }
                };
                if f.is_nan() {
                    return Ok(false);
                }
                let bits = if f == 0.0 {
                    0.0f64.to_bits()
                } else {
                    f.to_bits()
                };
                out.extend_from_slice(&bits.to_le_bytes());
            }
            KeyDomain::Bool => {
                let b = match value {
                    BatchValue::Int(v) => v != 0,
                    BatchValue::UInt(v) => v != 0,
                    _ => {
                        return Err(Error::unsupported(
                            "value outside bound join comparison domain",
                        ));
                    }
                };
                out.push(u8::from(b));
            }
            KeyDomain::DateTime => {
                let s = match value {
                    BatchValue::DateTime(s) => s,
                    _ => {
                        return Err(Error::unsupported(
                            "value outside bound join comparison domain",
                        ));
                    }
                };
                let len = u32::try_from(s.len())
                    .map_err(|_| Error::resource("join key length overflow"))?;
                out.extend_from_slice(&len.to_le_bytes());
                out.extend_from_slice(s.as_bytes());
            }
            KeyDomain::Timestamp => {
                let s = match value {
                    BatchValue::Timestamp(s) => s,
                    _ => {
                        return Err(Error::unsupported(
                            "value outside bound join comparison domain",
                        ));
                    }
                };
                let len = u32::try_from(s.len())
                    .map_err(|_| Error::resource("join key length overflow"))?;
                out.extend_from_slice(&len.to_le_bytes());
                out.extend_from_slice(s.as_bytes());
            }
            KeyDomain::Time => {
                let t = match value {
                    BatchValue::Time(t) => t,
                    _ => {
                        return Err(Error::unsupported(
                            "value outside bound join comparison domain",
                        ));
                    }
                };
                out.extend_from_slice(&t.to_le_bytes());
            }
            KeyDomain::Bytes => {
                let cell = value.into_cell();
                let mut tmp = Vec::new();
                super::spill::encode_cell(&cell, &mut tmp)?;
                let len = u32::try_from(tmp.len())
                    .map_err(|_| Error::resource("join key length overflow"))?;
                out.extend_from_slice(&len.to_le_bytes());
                out.extend_from_slice(&tmp);
            }
        }
        Ok(true)
    }

    fn encode_row_into(
        &self,
        chunk: &DataChunk,
        row: usize,
        build: bool,
        out: &mut Vec<u8>,
    ) -> Result<bool> {
        out.clear();
        for part in &self.0 {
            if !self.encode_part(chunk, row, part, build, out)? {
                return Ok(false);
            }
        }
        Ok(true)
    }
}

// Each replacement is charged while the previous allocation is still alive.
struct Buffer<T> {
    data: Box<[T]>,
    ticket: Reservation,
}
impl<T: Clone + Default> Buffer<T> {
    fn empty(budget: &Budget) -> Result<Self> {
        Ok(Self {
            data: Box::new([]),
            ticket: budget.reserve(0)?,
        })
    }
    fn bytes(&self) -> usize {
        self.data.len() * size_of::<T>()
    }
    fn grow(
        &mut self,
        len: usize,
        budget: &Budget,
        retained: usize,
        peak: &mut usize,
    ) -> Result<()> {
        if len <= self.data.len() {
            return Ok(());
        }
        let count = len.max(self.data.len().saturating_mul(2)).max(8);
        let bytes = count
            .checked_mul(size_of::<T>())
            .ok_or_else(|| Error::resource("join capacity overflow"))?;
        if bytes > isize::MAX as usize {
            return Err(Error::resource("join capacity overflow"));
        }
        let ticket = budget.reserve(bytes)?;
        let allocated_with_old = retained
            .checked_add(bytes)
            .ok_or_else(|| Error::resource("join peak overflow"))?;
        let mut data = vec![T::default(); count].into_boxed_slice();
        *peak = (*peak).max(allocated_with_old);
        data[..self.data.len()].clone_from_slice(&self.data);
        self.data = data;
        self.ticket = ticket;
        Ok(())
    }
}

#[derive(Default)]
struct Entry {
    hash: u64,
    next: AtomicU32,
    // Entries and their payloads are appended in the same order.
    payload_end: u32,
}

const _: () = assert!(size_of::<Entry>() == 16);

impl Clone for Entry {
    fn clone(&self) -> Self {
        Self {
            hash: self.hash,
            next: AtomicU32::new(self.next.load(Ordering::Relaxed)),
            payload_end: self.payload_end,
        }
    }
}

#[cfg(test)]
#[derive(Default, Clone, Copy)]
pub(super) struct BuildMetrics {
    pub(super) retained_rows: usize,
    pub(super) encoded_bytes: usize,
    pub(super) allocated_bytes: usize,
    pub(super) peak_bytes: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BuildState {
    Building,
    Ready,
    Failed,
}

pub(super) struct CompactHashTable<'a> {
    layout: &'a KeyLayout,
    projected: &'a [SlotId],
    budget: Budget,
    hash: ahash::RandomState,
    fixed_key_width: Option<usize>,
    keys: Buffer<u8>,
    var_key_ends: Buffer<u32>,
    entries: Buffer<Entry>,
    buckets: Buffer<u32>,
    payload: Buffer<u8>,
    rows: usize,
    #[cfg(test)]
    max_matches: usize,
    payload_len: usize,
    peak: usize,
    state: BuildState,
    #[cfg(test)]
    force_collision: bool,
}

impl<'a> CompactHashTable<'a> {
    pub(super) fn new(
        layout: &'a KeyLayout,
        projected: &'a [SlotId],
        budget: &Budget,
        hash: ahash::RandomState,
    ) -> Result<Self> {
        Ok(Self {
            layout,
            projected,
            budget: budget.clone(),
            hash,
            fixed_key_width: layout.fixed_width(),
            keys: Buffer::empty(budget)?,
            var_key_ends: Buffer::empty(budget)?,
            entries: Buffer::empty(budget)?,
            buckets: Buffer::empty(budget)?,
            payload: Buffer::empty(budget)?,
            rows: 0,
            #[cfg(test)]
            max_matches: 0,
            payload_len: 0,
            peak: 0,
            state: BuildState::Building,
            #[cfg(test)]
            force_collision: false,
        })
    }
    pub(super) fn allocated_bytes(&self) -> usize {
        self.allocated()
    }
    pub(super) fn rows(&self) -> usize {
        self.rows
    }
    pub(super) fn encode_chunk_row(
        &self,
        chunk: &DataChunk,
        row: usize,
        keys_out: &mut Vec<u8>,
        payload_out: &mut Vec<u8>,
    ) -> Result<bool> {
        if !self.layout.encode_row_into(chunk, row, true, keys_out)? {
            return Ok(false);
        }
        payload_out.clear();
        let mut total = 0usize;
        for slot in self.projected {
            total = total
                .checked_add(payload_size_of(chunk.value(*slot, row)?)?)
                .ok_or_else(|| Error::resource("join payload overflow"))?;
        }
        payload_out.resize(total, 0);
        let mut pos = 0usize;
        for slot in self.projected {
            write_payload(chunk.value(*slot, row)?, payload_out, &mut pos)?;
        }
        Ok(true)
    }
    pub(super) fn encode_probe_keys(
        &self,
        chunk: &DataChunk,
        row: usize,
        keys_out: &mut Vec<u8>,
    ) -> Result<bool> {
        self.layout.encode_row_into(chunk, row, false, keys_out)
    }
    pub(super) fn for_each_raw_row(
        &self,
        cancel: &AtomicBool,
        mut visit: impl FnMut(&[u8], &[u8]) -> Result<()>,
    ) -> Result<()> {
        for index in 0..self.rows {
            check_cancel(cancel)?;
            let (key_start, key_end) = self.key_range(index);
            let payload_start = if index == 0 {
                0
            } else {
                self.entries.data[index - 1].payload_end as usize
            };
            let payload_end = self.entries.data[index].payload_end as usize;
            visit(
                &self.keys.data[key_start..key_end],
                &self.payload.data[payload_start..payload_end],
            )?;
        }
        Ok(())
    }
    pub(super) fn insert_raw_row(
        &mut self,
        keys: &[u8],
        payload: &[u8],
        cancel: &AtomicBool,
    ) -> Result<()> {
        self.insert_raw_row_mode(keys, payload, false, cancel)
    }
    pub(super) fn insert_raw_row_dedup(
        &mut self,
        keys: &[u8],
        payload: &[u8],
        cancel: &AtomicBool,
    ) -> Result<()> {
        self.insert_raw_row_mode(keys, payload, true, cancel)
    }
    fn insert_raw_row_mode(
        &mut self,
        keys: &[u8],
        payload: &[u8],
        dedup: bool,
        cancel: &AtomicBool,
    ) -> Result<()> {
        if self.state != BuildState::Building {
            return Err(bad("join build is not open"));
        }
        let hash = self.hash_encoded(keys);
        if dedup && self.bucket_contains_encoded(hash, keys, cancel)? {
            return Ok(());
        }

        let prev_state = self.state;
        self.state = BuildState::Failed;
        self.insert_encoded_entry(
            hash,
            keys,
            payload.len(),
            |dst| {
                dst.copy_from_slice(payload);
                Ok(())
            },
            cancel,
        )?;
        self.state = prev_state;
        Ok(())
    }
    fn allocated(&self) -> usize {
        self.keys.bytes()
            + self.var_key_ends.bytes()
            + self.entries.bytes()
            + self.buckets.bytes()
            + self.payload.bytes()
    }
    fn key_range(&self, index: usize) -> (usize, usize) {
        if let Some(width) = self.fixed_key_width {
            let start = index * width;
            (start, start + width)
        } else {
            let start = if index == 0 {
                0
            } else {
                self.var_key_ends.data[index - 1] as usize
            };
            let end = self.var_key_ends.data[index] as usize;
            (start, end)
        }
    }
    fn key_bytes_len(&self) -> usize {
        if self.rows == 0 {
            0
        } else if let Some(width) = self.fixed_key_width {
            self.rows * width
        } else {
            self.var_key_ends.data[self.rows - 1] as usize
        }
    }
    #[cfg(test)]
    pub(super) fn metrics(&self) -> BuildMetrics {
        BuildMetrics {
            retained_rows: self.rows,
            encoded_bytes: self.key_bytes_len() + self.payload_len,
            allocated_bytes: self.allocated(),
            peak_bytes: self.peak,
        }
    }

    #[cfg(test)]
    pub(super) fn max_matches(&self) -> usize {
        self.max_matches
    }

    fn hash_encoded(&self, keys: &[u8]) -> u64 {
        let mut h = self.hash.build_hasher();
        h.write(keys);
        #[cfg(test)]
        if self.force_collision {
            return 0;
        }
        h.finish()
    }
    pub(super) fn build(&mut self, chunk: &DataChunk, cancel: &AtomicBool) -> Result<()> {
        self.build_mode(chunk, false, cancel)
    }
    pub(super) fn build_dedup(&mut self, chunk: &DataChunk, cancel: &AtomicBool) -> Result<()> {
        self.build_mode(chunk, true, cancel)
    }
    fn build_mode(&mut self, chunk: &DataChunk, dedup: bool, cancel: &AtomicBool) -> Result<()> {
        if self.state != BuildState::Building {
            return Err(bad("join build is not open"));
        }
        // A partially applied batch must not become probeable after an error.
        self.state = BuildState::Failed;
        self.build_inner(chunk, dedup, cancel)?;
        self.state = BuildState::Building;
        Ok(())
    }
    #[cfg(test)]
    pub(super) fn finish(&mut self) -> Result<()> {
        self.finish_build(&AtomicBool::new(false), None)
    }

    pub(super) fn finish_build(
        &mut self,
        cancel: &AtomicBool,
        coordinator: Option<&mut super::scheduler::Coordinator<'_>>,
    ) -> Result<()> {
        if self.state != BuildState::Building {
            return Err(bad("join build is not open"));
        }
        self.state = BuildState::Failed;
        let entries = &self.entries.data;
        let buckets = &mut self.buckets.data[..];
        // Every entry belongs to exactly one bucket, even after resizing.
        // Each range has a single writer. Scope join publishes all links before
        // Ready, so relaxed accesses suffice even for noncontiguous chains.
        let reverse = |heads: &mut [u32], stop: Option<&AtomicBool>| {
            for head in heads {
                check_cancel(cancel)?;
                if stop.is_some_and(|flag| flag.load(Ordering::Acquire)) {
                    return Err(crate::types::storage("morsel worker stopped"));
                }
                let mut prev = NONE;
                let mut cur = *head;
                while cur != NONE {
                    let link = &entries[cur as usize].next;
                    let next = link.load(Ordering::Relaxed);
                    link.store(prev, Ordering::Relaxed);
                    prev = cur;
                    cur = next;
                }
                *head = prev;
            }
            Ok(())
        };
        if self.rows >= 8192
            && let Some(coord) = coordinator
            && let Some(pool) = coord.parallel_pool()
        {
            #[cfg(test)]
            let hook = crate::c08_multilane_audit_tests::JOIN_FAULT.get();
            // A completed scan may already have released the producer permit.
            // Pause restores the caller's original ownership in either case.
            struct Range<'r> {
                heads: &'r mut [u32],
                stop: std::sync::Arc<AtomicBool>,
                #[cfg(test)]
                submitted: std::time::Instant,
            }
            #[cfg(test)]
            let wait = std::sync::atomic::AtomicU64::new(0);
            #[cfg(all(test, target_os = "linux"))]
            let cpu = std::sync::atomic::AtomicU64::new(0);
            coord.pause(|| {
                pool.run_ready(
                    cancel,
                    true,
                    |task: Range<'_>| {
                        #[cfg(test)]
                        wait.fetch_add(
                            task.submitted.elapsed().as_nanos() as u64,
                            Ordering::Relaxed,
                        );
                        #[cfg(all(test, target_os = "linux"))]
                        let start = crate::c08_multilane_audit_tests::phases::cpu_ns();
                        #[cfg(test)]
                        if let Some(inject) = hook {
                            inject(cancel)?;
                        }
                        reverse(task.heads, Some(&task.stop))?;
                        #[cfg(all(test, target_os = "linux"))]
                        cpu.fetch_add(
                            crate::c08_multilane_audit_tests::phases::cpu_ns() - start,
                            Ordering::Relaxed,
                        );
                        Ok(())
                    },
                    |primary, worker| {
                        let Some(mut worker) = worker else {
                            return reverse(buckets, None);
                        };
                        let width = buckets.len().div_ceil(worker.capacity() + 1);
                        let mut ranges = buckets.chunks_mut(width);
                        let first = ranges.next().expect("nonempty build");
                        for range in ranges {
                            worker.submit(
                                Range {
                                    heads: range,
                                    stop: worker.stop_signal(),
                                    #[cfg(test)]
                                    submitted: std::time::Instant::now(),
                                },
                                cancel,
                            )?;
                        }
                        reverse(first, Some(&worker.stop_signal()))?;
                        while worker.drain(primary)?.is_some() {
                            #[cfg(test)]
                            crate::c08_multilane_audit_tests::JOIN_TASKS
                                .set(crate::c08_multilane_audit_tests::JOIN_TASKS.get() + 1);
                        }
                        Ok(())
                    },
                )
            })?;
            #[cfg(all(test, target_os = "linux"))]
            crate::c08_multilane_audit_tests::JOIN_TIMES.set((wait.into_inner(), cpu.into_inner()));
        } else {
            reverse(buckets, None)?;
        }
        self.state = BuildState::Ready;
        Ok(())
    }
    fn build_inner(&mut self, chunk: &DataChunk, dedup: bool, cancel: &AtomicBool) -> Result<()> {
        if !chunk.budget().same_as(&self.budget) {
            return Err(bad("join budget mismatch"));
        }
        let mut key_buf = Vec::new();
        check_cancel(cancel)?;
        for row in 0..chunk.selected().len() {
            if !self
                .layout
                .encode_row_into(chunk, row, true, &mut key_buf)?
            {
                continue;
            }
            let hash = self.hash_encoded(&key_buf);
            if dedup && self.bucket_contains_encoded(hash, &key_buf, cancel)? {
                continue;
            }
            let mut payload_size = 0usize;
            for slot in self.projected {
                payload_size = payload_size
                    .checked_add(payload_size_of(chunk.value(*slot, row)?)?)
                    .ok_or_else(|| Error::resource("join payload overflow"))?;
            }
            let projected = self.projected;
            self.insert_encoded_entry(
                hash,
                &key_buf,
                payload_size,
                |dst| {
                    let mut pos = 0usize;
                    for slot in projected {
                        write_payload(chunk.value(*slot, row)?, dst, &mut pos)?;
                    }
                    Ok(())
                },
                cancel,
            )?;
        }
        check_cancel(cancel)
    }
    fn bucket_contains_encoded(
        &self,
        hash: u64,
        key_bytes: &[u8],
        cancel: &AtomicBool,
    ) -> Result<bool> {
        check_cancel(cancel)?;
        if self.buckets.data.is_empty() {
            return Ok(false);
        }
        let mut cursor = self.buckets.data[hash as usize % self.buckets.data.len()];
        while cursor != NONE {
            let index = cursor as usize;
            let entry = &self.entries.data[index];
            let (key_start, key_end) = self.key_range(index);
            if entry.hash == hash && &self.keys.data[key_start..key_end] == key_bytes {
                return Ok(true);
            }
            cursor = entry.next.load(Ordering::Relaxed);
        }
        Ok(false)
    }
    pub(super) fn contains_probe_row(
        &self,
        chunk: &DataChunk,
        row: usize,
        key_buf: &mut Vec<u8>,
        cancel: &AtomicBool,
    ) -> Result<bool> {
        self.ready()?;
        if !self.layout.encode_row_into(chunk, row, false, key_buf)? {
            return Ok(false);
        }
        let hash = self.hash_encoded(key_buf);
        self.bucket_contains_encoded(hash, key_buf, cancel)
    }
    fn insert_encoded_entry(
        &mut self,
        hash: u64,
        key_bytes: &[u8],
        payload_size: usize,
        write_payload_dst: impl FnOnce(&mut [u8]) -> Result<()>,
        cancel: &AtomicBool,
    ) -> Result<()> {
        let index = u32::try_from(self.rows)
            .ok()
            .filter(|&index| index != NONE)
            .ok_or_else(|| Error::resource("join row index overflow"))?;
        let key_start = self.key_bytes_len();
        let key_end = key_start
            .checked_add(key_bytes.len())
            .and_then(|end| u32::try_from(end).ok())
            .ok_or_else(|| Error::resource("join key overflow"))?;
        let payload_end = self
            .payload_len
            .checked_add(payload_size)
            .and_then(|end| u32::try_from(end).ok())
            .ok_or_else(|| Error::resource("join payload overflow"))?;
        // Grow the payload before the fixed arrays. For wide projections
        // this releases the largest old allocation before the other copies.
        if let Some(width) = self.fixed_key_width
            && key_bytes.len() != width
        {
            return Err(bad("join fixed key width mismatch"));
        }
        let retained = self.allocated();
        self.payload
            .grow(payload_end as usize, &self.budget, retained, &mut self.peak)?;
        let retained = self.allocated();
        self.keys
            .grow(key_end as usize, &self.budget, retained, &mut self.peak)?;
        if self.fixed_key_width.is_none() {
            let retained = self.allocated();
            self.var_key_ends
                .grow(self.rows + 1, &self.budget, retained, &mut self.peak)?;
        }
        let retained = self.allocated();
        self.entries
            .grow(self.rows + 1, &self.budget, retained, &mut self.peak)?;
        if self.buckets.data.is_empty() || self.rows >= self.buckets.data.len() {
            let old_len = self.buckets.data.len();
            let retained = self.allocated();
            self.buckets.grow(
                old_len.saturating_add(1),
                &self.budget,
                retained,
                &mut self.peak,
            )?;
            self.buckets.data.fill(NONE);
            for index in 0..self.rows {
                check_cancel(cancel)?;
                let bucket = self.entries.data[index].hash as usize % self.buckets.data.len();
                *self.entries.data[index].next.get_mut() = self.buckets.data[bucket];
                // Every appended entry was checked against the u32 sentinel.
                self.buckets.data[bucket] = index as u32;
            }
        }
        let bucket = hash as usize % self.buckets.data.len();
        self.keys.data[key_start..key_end as usize].copy_from_slice(key_bytes);
        let mut cursor = self.buckets.data[bucket];
        let mut chain = 0;
        #[cfg(test)]
        let mut matches = 1;
        while cursor != NONE {
            check_cancel(cancel)?;
            chain += 1;
            if chain >= MAX_CHAIN {
                return Err(Error::resource("join collision or skew limit exceeded"));
            }
            let entry = &self.entries.data[cursor as usize];
            let (entry_key_start, entry_key_end) = self.key_range(cursor as usize);
            if entry.hash == hash
                && self.keys.data[entry_key_start..entry_key_end]
                    == self.keys.data[key_start..key_end as usize]
            {
                #[cfg(test)]
                {
                    matches += 1;
                }
            }
            cursor = entry.next.load(Ordering::Relaxed);
        }
        write_payload_dst(&mut self.payload.data[self.payload_len..payload_end as usize])?;
        if self.fixed_key_width.is_none() {
            self.var_key_ends.data[self.rows] = key_end;
        }
        self.entries.data[self.rows] = Entry {
            hash,
            next: AtomicU32::new(self.buckets.data[bucket]),
            payload_end,
        };
        self.buckets.data[bucket] = index;
        self.rows += 1;
        #[cfg(test)]
        {
            self.max_matches = self.max_matches.max(matches);
        }
        self.payload_len = payload_end as usize;
        Ok(())
    }
    fn ready(&self) -> Result<()> {
        match self.state {
            BuildState::Ready => Ok(()),
            BuildState::Building => Err(bad("join build is incomplete")),
            BuildState::Failed => Err(bad("join build failed")),
        }
    }

    pub(super) fn for_each_unmatched_build(
        &self,
        matched: &[bool],
        cancel: &AtomicBool,
        mut emit: impl FnMut(MatchRef<'_>) -> Result<()>,
    ) -> Result<()> {
        self.ready()?;
        let mut prev_end = 0usize;
        for (index, entry) in self.entries.data.iter().take(self.rows).enumerate() {
            check_cancel(cancel)?;
            let end = entry.payload_end as usize;
            if !matched.get(index).copied().unwrap_or(false) {
                let payload = &self.payload.data[prev_end..end];
                emit(MatchRef {
                    probe_row: 0,
                    build_row: index,
                    payload,
                })?;
            }
            prev_end = end;
        }
        Ok(())
    }

    fn visit_matches(
        &self,
        hash: u64,
        probe_key: &[u8],
        probe_row: usize,
        cancel: &AtomicBool,
        mut emit: impl FnMut(MatchRef<'_>) -> Result<Flow>,
    ) -> Result<(Flow, bool)> {
        if self.buckets.data.is_empty() {
            return Ok((Flow::Continue, false));
        }
        let mut matched_any = false;
        let mut cursor = self.buckets.data[hash as usize % self.buckets.data.len()];
        while cursor != NONE {
            let index = cursor as usize;
            let entry = &self.entries.data[index];
            let (key_start, key_end) = self.key_range(index);
            if hash == entry.hash && &self.keys.data[key_start..key_end] == probe_key {
                matched_any = true;
                let payload_start = if index == 0 {
                    0
                } else {
                    self.entries.data[index - 1].payload_end as usize
                };
                let payload = &self.payload.data[payload_start..entry.payload_end as usize];
                let flow = emit(MatchRef {
                    probe_row,
                    build_row: index,
                    payload,
                })?;
                #[cfg(test)]
                if flow != Flow::Continue {
                    return Ok((flow, matched_any));
                }
                #[cfg(not(test))]
                let Flow::Continue = flow;
                check_cancel(cancel)?;
            }
            cursor = entry.next.load(Ordering::Relaxed);
        }
        Ok((Flow::Continue, matched_any))
    }

    #[cfg(test)]
    pub(super) fn probe_signed(
        &self,
        value: BatchValue<'_>,
        cancel: &AtomicBool,
        mut emit: impl FnMut(MatchRef<'_>) -> Result<()>,
    ) -> Result<()> {
        self.ready()?;
        check_cancel(cancel)?;
        let [part] = self.layout.0.as_slice() else {
            return Err(bad("chained probe requires one key"));
        };
        if part.probe_unsigned {
            return Err(bad("chained probe requires a signed key"));
        }
        let key = match value {
            BatchValue::Null => {
                return Ok(());
            }
            BatchValue::Int(value) => i128::from(value).to_le_bytes(),
            _ => return Err(bad("invalid chained join key")),
        };
        self.visit_matches(self.hash_encoded(&key), &key, 0, cancel, |matched| {
            emit(matched)?;
            Ok(Flow::Continue)
        })?;
        Ok(())
    }
}

impl Drop for CompactHashTable<'_> {
    fn drop(&mut self) {}
}

fn payload_size_of(value: BatchValue<'_>) -> Result<usize> {
    match value {
        BatchValue::Null => Ok(1),
        BatchValue::Int(_) | BatchValue::UInt(_) | BatchValue::Float(_) | BatchValue::Time(_) => {
            Ok(9)
        }
        BatchValue::Decimal(_) => Ok(25),
        BatchValue::DateDays(_) => Ok(5),
        BatchValue::Text(v)
        | BatchValue::Date(v)
        | BatchValue::DecimalText(v)
        | BatchValue::DateTime(v)
        | BatchValue::Timestamp(v) => 9usize
            .checked_add(v.len())
            .ok_or_else(|| Error::resource("join payload overflow")),
        BatchValue::Cell(c) => {
            let mut tmp = Vec::new();
            super::spill::encode_cell(c, &mut tmp)?;
            5usize
                .checked_add(tmp.len())
                .ok_or_else(|| Error::resource("join payload overflow"))
        }
    }
}
fn write_payload(value: BatchValue<'_>, out: &mut [u8], pos: &mut usize) -> Result<()> {
    if let BatchValue::Cell(c) = value {
        let mut tmp = Vec::new();
        super::spill::encode_cell(c, &mut tmp)?;
        let size = 5usize
            .checked_add(tmp.len())
            .ok_or_else(|| Error::resource("join payload overflow"))?;
        let dst = &mut out[*pos..*pos + size];
        dst[0] = 12;
        dst[1..5].copy_from_slice(&(tmp.len() as u32).to_le_bytes());
        dst[5..].copy_from_slice(&tmp);
        *pos += size;
        return Ok(());
    }
    let size = payload_size_of(value)?;
    let dst = &mut out[*pos..*pos + size];
    match value {
        BatchValue::Null => dst[0] = 0,
        BatchValue::Int(v) => {
            dst[0] = 1;
            dst[1..9].copy_from_slice(&v.to_le_bytes());
        }
        BatchValue::UInt(v) => {
            dst[0] = 2;
            dst[1..9].copy_from_slice(&v.to_le_bytes());
        }
        BatchValue::Text(v) => {
            dst[0] = 3;
            dst[1..9].copy_from_slice(&(v.len() as u64).to_le_bytes());
            dst[9..].copy_from_slice(v.as_bytes());
        }
        BatchValue::Decimal(v) => {
            dst[0] = 4;
            dst[1..17].copy_from_slice(&v.coefficient.to_le_bytes());
            dst[17..25].copy_from_slice(&(v.scale as u64).to_le_bytes());
        }
        BatchValue::DateDays(v) => {
            dst[0] = 5;
            dst[1..5].copy_from_slice(&v.to_le_bytes());
        }
        BatchValue::Date(v) => {
            dst[0] = 6;
            dst[1..9].copy_from_slice(&(v.len() as u64).to_le_bytes());
            dst[9..].copy_from_slice(v.as_bytes());
        }
        BatchValue::Float(v) => {
            dst[0] = 7;
            dst[1..9].copy_from_slice(&v.to_bits().to_le_bytes());
        }
        BatchValue::DecimalText(v) => {
            dst[0] = 8;
            dst[1..9].copy_from_slice(&(v.len() as u64).to_le_bytes());
            dst[9..].copy_from_slice(v.as_bytes());
        }
        BatchValue::DateTime(v) => {
            dst[0] = 9;
            dst[1..9].copy_from_slice(&(v.len() as u64).to_le_bytes());
            dst[9..].copy_from_slice(v.as_bytes());
        }
        BatchValue::Timestamp(v) => {
            dst[0] = 10;
            dst[1..9].copy_from_slice(&(v.len() as u64).to_le_bytes());
            dst[9..].copy_from_slice(v.as_bytes());
        }
        BatchValue::Time(v) => {
            dst[0] = 11;
            dst[1..9].copy_from_slice(&v.to_le_bytes());
        }
        BatchValue::Cell(_) => unreachable!(),
    }
    *pos += size;
    Ok(())
}

pub(super) struct MatchRef<'a> {
    pub(super) probe_row: usize,
    pub(super) build_row: usize,
    payload: &'a [u8],
}
impl<'a> MatchRef<'a> {
    pub(super) fn from_raw_payload(payload: &'a [u8]) -> Self {
        Self {
            probe_row: 0,
            build_row: 0,
            payload,
        }
    }

    pub(super) fn push_to_batch(
        &self,
        column: usize,
        batch: &mut crate::batch::DataBatch,
        dst_col: usize,
        payload_bytes: &mut usize,
    ) -> Result<()> {
        let mut rest = self.payload;
        for index in 0..=column {
            let tag = *rest.first().ok_or_else(|| bad("invalid join payload"))?;
            rest = &rest[1..];
            if tag == 12 {
                let len = u32::from_le_bytes(
                    rest.get(..4)
                        .ok_or_else(|| bad("invalid join payload"))?
                        .try_into()
                        .map_err(|_| bad("invalid join payload"))?,
                ) as usize;
                rest = &rest[4..];
                let data = rest.get(..len).ok_or_else(|| bad("invalid join payload"))?;
                rest = &rest[len..];
                if index == column {
                    let mut cur = super::spill::Cursor::new(data);
                    let cell = cur.decode_cell()?;
                    *payload_bytes = payload_bytes.saturating_add(len);
                    batch.push_projected_exec_value(dst_col, &cell)?;
                    return Ok(());
                }
                continue;
            }
            let value = Self::decode_tagged(tag, &mut rest)?;
            if index == column {
                if let BatchValue::Text(s)
                | BatchValue::Date(s)
                | BatchValue::DecimalText(s)
                | BatchValue::DateTime(s)
                | BatchValue::Timestamp(s) = value
                {
                    *payload_bytes = payload_bytes.saturating_add(s.len());
                }
                batch.push_projected_fixed(dst_col, value)?;
                return Ok(());
            }
        }
        Err(bad("invalid join payload column"))
    }

    fn decode_tagged<'b>(tag: u8, rest: &mut &'b [u8]) -> Result<BatchValue<'b>> {
        let value = match tag {
            0 => BatchValue::Null,
            1..=3 => {
                let bytes: [u8; 8] = rest
                    .get(..8)
                    .ok_or_else(|| bad("invalid join payload"))?
                    .try_into()
                    .map_err(|_| bad("invalid join payload"))?;
                *rest = &rest[8..];
                match tag {
                    1 => BatchValue::Int(i64::from_le_bytes(bytes)),
                    2 => BatchValue::UInt(u64::from_le_bytes(bytes)),
                    _ => {
                        let len = usize::try_from(u64::from_le_bytes(bytes))
                            .map_err(|_| bad("invalid join payload"))?;
                        let data = rest.get(..len).ok_or_else(|| bad("invalid join payload"))?;
                        *rest = &rest[len..];
                        BatchValue::Text(
                            std::str::from_utf8(data)
                                .map_err(|_| bad("invalid join payload UTF-8"))?,
                        )
                    }
                }
            }
            4 => {
                let bytes = rest.get(..24).ok_or_else(|| bad("invalid join payload"))?;
                let coefficient = i128::from_le_bytes(
                    bytes[..16]
                        .try_into()
                        .map_err(|_| bad("invalid join payload"))?,
                );
                let scale = usize::try_from(u64::from_le_bytes(
                    bytes[16..24]
                        .try_into()
                        .map_err(|_| bad("invalid join payload"))?,
                ))
                .map_err(|_| bad("invalid join payload"))?;
                *rest = &rest[24..];
                BatchValue::Decimal(FixedDecimal { coefficient, scale })
            }
            5 => {
                let bytes = rest.get(..4).ok_or_else(|| bad("invalid join payload"))?;
                let days =
                    i32::from_le_bytes(bytes.try_into().map_err(|_| bad("invalid join payload"))?);
                *rest = &rest[4..];
                BatchValue::DateDays(days)
            }
            6 | 9 | 10 => {
                let size = rest.get(..8).ok_or_else(|| bad("invalid join payload"))?;
                let len = usize::try_from(u64::from_le_bytes(size.try_into().unwrap()))
                    .map_err(|_| bad("invalid join payload"))?;
                *rest = &rest[8..];
                let data = rest.get(..len).ok_or_else(|| bad("invalid join payload"))?;
                *rest = &rest[len..];
                let s = std::str::from_utf8(data).map_err(|_| bad("invalid join payload UTF-8"))?;
                match tag {
                    6 => BatchValue::Date(s),
                    9 => BatchValue::DateTime(s),
                    _ => BatchValue::Timestamp(s),
                }
            }
            7 => {
                let bytes: [u8; 8] = rest
                    .get(..8)
                    .ok_or_else(|| bad("invalid join payload"))?
                    .try_into()
                    .map_err(|_| bad("invalid join payload"))?;
                *rest = &rest[8..];
                BatchValue::Float(f64::from_le_bytes(bytes))
            }
            8 => {
                let size = rest.get(..8).ok_or_else(|| bad("invalid join payload"))?;
                let len = usize::try_from(u64::from_le_bytes(size.try_into().unwrap()))
                    .map_err(|_| bad("invalid join payload"))?;
                *rest = &rest[8..];
                let data = rest.get(..len).ok_or_else(|| bad("invalid join payload"))?;
                *rest = &rest[len..];
                BatchValue::DecimalText(
                    std::str::from_utf8(data).map_err(|_| bad("invalid join payload UTF-8"))?,
                )
            }
            11 => {
                let bytes: [u8; 8] = rest
                    .get(..8)
                    .ok_or_else(|| bad("invalid join payload"))?
                    .try_into()
                    .map_err(|_| bad("invalid join payload"))?;
                *rest = &rest[8..];
                BatchValue::Time(i64::from_le_bytes(bytes))
            }
            _ => return Err(bad("invalid join payload")),
        };
        Ok(value)
    }

    #[cfg(test)]
    pub(super) fn value(&self, column: usize) -> Result<BatchValue<'_>> {
        let mut rest = self.payload;
        for index in 0..=column {
            let tag = *rest.first().ok_or_else(|| bad("invalid join payload"))?;
            rest = &rest[1..];
            let value = Self::decode_tagged(tag, &mut rest)?;
            if index == column {
                return Ok(value);
            }
        }
        Err(bad("invalid join payload column"))
    }
}

// A probe instance is terminal after any attempt, including a callback error,
// cancellation after delivery, or early stop. A caller cannot replay it.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum ProbeState {
    Ready,
    Complete,
    #[cfg(test)]
    Stopped,
    Failed,
}
pub(super) struct Probe<'a> {
    pub(super) table: &'a CompactHashTable<'a>,
    pub(super) input: &'a DataChunk,
    pub(super) state: ProbeState,
}
impl Probe<'_> {
    pub(super) fn run(
        &mut self,
        cancel: &AtomicBool,
        emit: &mut dyn FnMut(MatchRef<'_>) -> Result<Flow>,
    ) -> Result<Flow> {
        self.run_with_mode(
            cancel,
            &mut |_, matched| {
                if let Some(m) = matched {
                    emit(m)
                } else {
                    Ok(Flow::Continue)
                }
            },
            false,
        )
    }
    pub(super) fn run_left(
        &mut self,
        cancel: &AtomicBool,
        emit: &mut dyn FnMut(usize, Option<MatchRef<'_>>) -> Result<Flow>,
    ) -> Result<Flow> {
        self.run_with_mode(cancel, emit, true)
    }
    fn run_with_mode(
        &mut self,
        cancel: &AtomicBool,
        emit: &mut dyn FnMut(usize, Option<MatchRef<'_>>) -> Result<Flow>,
        emit_unmatched: bool,
    ) -> Result<Flow> {
        if self.state != ProbeState::Ready {
            return Err(bad("join probe already attempted"));
        }
        // Fail closed even if a callback panics after receiving a match.
        self.state = ProbeState::Failed;
        let result = self.run_inner(cancel, emit, emit_unmatched);
        self.state = match &result {
            Ok(Flow::Continue) => ProbeState::Complete,
            #[cfg(test)]
            Ok(Flow::Stop) => ProbeState::Stopped,
            Err(_) => ProbeState::Failed,
        };
        result
    }
    fn run_inner(
        &self,
        cancel: &AtomicBool,
        emit: &mut dyn FnMut(usize, Option<MatchRef<'_>>) -> Result<Flow>,
        emit_unmatched: bool,
    ) -> Result<Flow> {
        let table = self.table;
        table.ready()?;
        if !self.input.budget().same_as(&table.budget) {
            return Err(bad("join budget mismatch"));
        }
        let mut probe_key = Vec::new();
        check_cancel(cancel)?;
        for row in 0..self.input.selected().len() {
            if !table
                .layout
                .encode_row_into(self.input, row, false, &mut probe_key)?
            {
                if emit_unmatched {
                    let flow = emit(row, None)?;
                    #[cfg(test)]
                    if flow != Flow::Continue {
                        return Ok(flow);
                    }
                    #[cfg(not(test))]
                    let Flow::Continue = flow;
                }
                continue;
            }
            let hash = table.hash_encoded(&probe_key);
            let (flow, matched) =
                table.visit_matches(hash, &probe_key, row, cancel, |matched| {
                    emit(row, Some(matched))
                })?;
            #[cfg(test)]
            if flow != Flow::Continue {
                return Ok(flow);
            }
            #[cfg(not(test))]
            let Flow::Continue = flow;
            if !matched && emit_unmatched {
                let flow = emit(row, None)?;
                #[cfg(test)]
                if flow != Flow::Continue {
                    return Ok(flow);
                }
                #[cfg(not(test))]
                let Flow::Continue = flow;
            }
        }
        check_cancel(cancel)?;
        Ok(Flow::Continue)
    }
}

pub(super) struct NestedLoopJoinOp {
    pub(super) join_type: super::physical::JoinType,
    pub(super) build: Box<super::physical::PhysicalOp>,
    pub(super) probe: Box<super::physical::PhysicalOp>,
    pub(super) build_projected: Vec<SlotId>,
    pub(super) build_schema: crate::types::Schema,
    pub(super) probe_schema: crate::types::Schema,
    pub(super) output_sources: Vec<super::physical::JoinOutputSlot>,
    pub(super) output_schema: crate::types::Schema,
    pub(super) condition: Option<super::expression::BoundPredicate>,
    pub(super) condition_sources: Vec<super::physical::JoinOutputSlot>,
    pub(super) condition_schema: Option<crate::types::Schema>,
}

impl NestedLoopJoinOp {
    fn emit_unmatched_probe(
        &self,
        probe_chunk: &DataChunk,
        row: usize,
        cancel: &AtomicBool,
        gather: &mut super::physical::ChunkGather<'_>,
        sink: &mut dyn FnMut(DataChunk) -> Result<()>,
    ) -> Result<()> {
        use super::physical::JoinOutputSlot;
        gather.push_row_with(cancel, sink, |batch, payload| {
            for (col, source) in self.output_sources.iter().enumerate() {
                let value = match *source {
                    JoinOutputSlot::Probe(slot) => probe_chunk.value(SlotId(slot as u16), row)?,
                    JoinOutputSlot::Build(_) => BatchValue::Null,
                };
                if let BatchValue::Text(s)
                | BatchValue::Date(s)
                | BatchValue::DecimalText(s)
                | BatchValue::DateTime(s)
                | BatchValue::Timestamp(s) = value
                {
                    *payload = payload.saturating_add(s.len());
                }
                batch.push_projected_fixed(col, value)?;
            }
            Ok(())
        })
    }

    fn emit_unmatched_build(
        &self,
        build_chunk: &DataChunk,
        row: usize,
        cancel: &AtomicBool,
        gather: &mut super::physical::ChunkGather<'_>,
        sink: &mut dyn FnMut(DataChunk) -> Result<()>,
    ) -> Result<()> {
        use super::physical::JoinOutputSlot;
        gather.push_row_with(cancel, sink, |batch, payload| {
            for (col, source) in self.output_sources.iter().enumerate() {
                let value = match *source {
                    JoinOutputSlot::Probe(_) => BatchValue::Null,
                    JoinOutputSlot::Build(idx) => {
                        build_chunk.value(self.build_projected[idx], row)?
                    }
                };
                if let BatchValue::Text(s)
                | BatchValue::Date(s)
                | BatchValue::DecimalText(s)
                | BatchValue::DateTime(s)
                | BatchValue::Timestamp(s) = value
                {
                    *payload = payload.saturating_add(s.len());
                }
                batch.push_projected_fixed(col, value)?;
            }
            Ok(())
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn emit_pair(
        &self,
        probe_chunk: &DataChunk,
        probe_row: usize,
        build_chunk: &DataChunk,
        build_row: usize,
        sources: &[super::physical::JoinOutputSlot],
        cancel: &AtomicBool,
        gather: &mut super::physical::ChunkGather<'_>,
        sink: &mut dyn FnMut(DataChunk) -> Result<()>,
    ) -> Result<()> {
        use super::physical::JoinOutputSlot;
        gather.push_row_with(cancel, sink, |batch, payload| {
            for (col, source) in sources.iter().enumerate() {
                let value = match *source {
                    JoinOutputSlot::Probe(slot) => {
                        probe_chunk.value(SlotId(slot as u16), probe_row)?
                    }
                    JoinOutputSlot::Build(idx) => {
                        build_chunk.value(self.build_projected[idx], build_row)?
                    }
                };
                if let BatchValue::Text(s)
                | BatchValue::Date(s)
                | BatchValue::DecimalText(s)
                | BatchValue::DateTime(s)
                | BatchValue::Timestamp(s) = value
                {
                    *payload = payload.saturating_add(s.len());
                }
                batch.push_projected_fixed(col, value)?;
            }
            Ok(())
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn probe_chunk_against_block(
        &self,
        probe_chunk: &DataChunk,
        build_chunks: &[DataChunk],
        build_matched: &mut [Vec<bool>],
        probe_matched: &mut [bool],
        emit_matched_pairs: bool,
        work_bytes: &mut usize,
        exec: &super::physical::ExecContext<'_, '_, '_>,
        gather: &mut super::physical::ChunkGather<'_>,
        scratch: &mut super::expression::ExprScratch,
        sink: &mut dyn FnMut(DataChunk) -> Result<()>,
    ) -> Result<()> {
        let probe_rows = probe_chunk.selected().len();
        if probe_rows == 0 || build_chunks.is_empty() {
            return Ok(());
        }
        let build_total_rows: usize = build_chunks.iter().map(|c| c.selected().len()).sum();
        let probe_row_bytes: usize = if probe_rows > 0 {
            let mut sample = 0usize;
            for col in 0..self.probe_schema.fields.len() {
                if let Ok(
                    BatchValue::Text(s)
                    | BatchValue::Date(s)
                    | BatchValue::DecimalText(s)
                    | BatchValue::DateTime(s)
                    | BatchValue::Timestamp(s),
                ) = probe_chunk.value(SlotId(col as u16), 0)
                {
                    sample = sample.saturating_add(s.len());
                }
            }
            sample.max(32)
        } else {
            32
        };
        let build_row_bytes: usize = build_chunks
            .first()
            .filter(|c| c.selected().len() > 0)
            .map_or(32, |bc| {
                let mut sample = 0usize;
                for col in 0..bc.columns().len() {
                    if let Ok(
                        BatchValue::Text(s)
                        | BatchValue::Date(s)
                        | BatchValue::DecimalText(s)
                        | BatchValue::DateTime(s)
                        | BatchValue::Timestamp(s),
                    ) = bc.value(SlotId(col as u16), 0)
                    {
                        sample = sample.saturating_add(s.len());
                    }
                }
                sample.max(32)
            });
        let pair_bytes = probe_row_bytes.saturating_add(build_row_bytes).max(64);
        *work_bytes = work_bytes.saturating_add(
            probe_rows
                .saturating_mul(build_total_rows)
                .saturating_mul(pair_bytes),
        );
        if *work_bytes > 64_000_000 {
            return Err(Error::resource("nested loop join exceeds work budget"));
        }
        if let Some(cond) = self.condition.as_ref() {
            let eval_schema = self
                .condition_schema
                .as_ref()
                .unwrap_or(&self.output_schema);
            let eval_sources = if self.condition_schema.is_some() {
                &self.condition_sources
            } else {
                &self.output_sources
            };
            let mut eval_gather =
                super::physical::ChunkGather::new(eval_schema.clone(), exec.budget);
            let mut pending_pairs: Vec<(usize, usize, usize)> =
                Vec::with_capacity(super::physical::CHUNK_ROWS);
            let mut flush_eval = |chunk: DataChunk,
                                  pairs: &mut Vec<(usize, usize, usize)>,
                                  build_matched: &mut [Vec<bool>],
                                  probe_matched: &mut [bool]|
             -> Result<()> {
                let selected =
                    cond.select_with_env(&chunk, scratch, &exec.eval_env, exec.cancel)?;
                for idx in 0..selected.len() {
                    let sel = selected.get(idx)? as usize;
                    let (p_row, b_chunk_idx, b_row) = pairs[sel];
                    probe_matched[p_row] = true;
                    if let Some(bm) = build_matched.get_mut(b_chunk_idx) {
                        bm[b_row] = true;
                    }
                    if emit_matched_pairs && self.condition_schema.is_some() {
                        self.emit_pair(
                            probe_chunk,
                            p_row,
                            &build_chunks[b_chunk_idx],
                            b_row,
                            &self.output_sources,
                            exec.cancel,
                            gather,
                            sink,
                        )?;
                    }
                }
                pairs.clear();
                if emit_matched_pairs && self.condition_schema.is_none() && selected.len() > 0 {
                    let mut filtered = chunk;
                    filtered.select(selected)?;
                    sink(filtered)?;
                }
                Ok(())
            };
            for p_row in 0..probe_rows {
                check_cancel(exec.cancel)?;
                for (b_chunk_idx, b_chunk) in build_chunks.iter().enumerate() {
                    let b_rows = b_chunk.selected().len();
                    for b_row in 0..b_rows {
                        pending_pairs.push((p_row, b_chunk_idx, b_row));
                        eval_gather.push_row_with(
                            exec.cancel,
                            &mut |chunk| {
                                flush_eval(chunk, &mut pending_pairs, build_matched, probe_matched)
                            },
                            |batch, payload| {
                                for (col, source) in eval_sources.iter().enumerate() {
                                    let value = match *source {
                                        super::physical::JoinOutputSlot::Probe(slot) => {
                                            probe_chunk.value(SlotId(slot as u16), p_row)?
                                        }
                                        super::physical::JoinOutputSlot::Build(idx) => {
                                            b_chunk.value(self.build_projected[idx], b_row)?
                                        }
                                    };
                                    if let BatchValue::Text(s)
                                    | BatchValue::Date(s)
                                    | BatchValue::DecimalText(s)
                                    | BatchValue::DateTime(s)
                                    | BatchValue::Timestamp(s) = value
                                    {
                                        *payload = payload.saturating_add(s.len());
                                    }
                                    batch.push_projected_fixed(col, value)?;
                                }
                                Ok(())
                            },
                        )?;
                    }
                }
            }
            eval_gather.flush(exec.cancel, &mut |chunk| {
                flush_eval(chunk, &mut pending_pairs, build_matched, probe_matched)
            })?;
        } else {
            for (p_row, pm) in probe_matched.iter_mut().enumerate().take(probe_rows) {
                check_cancel(exec.cancel)?;
                *pm = true;
                for (b_chunk_idx, b_chunk) in build_chunks.iter().enumerate() {
                    let b_rows = b_chunk.selected().len();
                    for b_row in 0..b_rows {
                        if let Some(bm) = build_matched.get_mut(b_chunk_idx) {
                            bm[b_row] = true;
                        }
                        if emit_matched_pairs {
                            self.emit_pair(
                                probe_chunk,
                                p_row,
                                b_chunk,
                                b_row,
                                &self.output_sources,
                                exec.cancel,
                                gather,
                                sink,
                            )?;
                        }
                    }
                }
            }
        }
        Ok(())
    }

    pub(super) fn execute(
        &self,
        exec: &super::physical::ExecContext<'_, '_, '_>,
        sink: &mut dyn FnMut(DataChunk) -> Result<()>,
    ) -> Result<()> {
        use super::physical::{
            CHUNK_ROWS, ChunkGather, JoinType, is_limit_stopped, join_spill_threshold,
        };
        use super::spill::{self, HashPartitions, read_record};
        use crate::batch::DataBatch;

        let threshold = join_spill_threshold(exec.budget);
        let build_exec = exec.without_limit_stop();
        let mut build_chunks: Vec<DataChunk> = Vec::new();
        let mut build_bytes = 0usize;
        let mut build_rows = 0usize;
        let mut build_spiller: Option<HashPartitions> = None;
        let mut rec_buf = Vec::new();
        let build_cols = self.build_schema.fields.len();

        self.build.execute(&build_exec, &mut |chunk| {
            let count = chunk.selected().len();
            if count == 0 {
                return Ok(());
            }
            build_rows += count;
            if let Some(spiller) = &mut build_spiller {
                for row in 0..count {
                    check_cancel(exec.cancel)?;
                    rec_buf.clear();
                    spill::encode_chunk_row_cells(&chunk, row, build_cols, &mut rec_buf)?;
                    spiller.write_record(0, &rec_buf)?;
                }
                return Ok(());
            }
            build_bytes += count * build_cols.max(1) * 32;
            build_chunks.push(chunk);
            if build_bytes > threshold {
                let mut parts = HashPartitions::new("mors-exec-nlj-b", 1)?.with_budget(exec.budget);
                for bc in build_chunks.drain(..) {
                    for row in 0..bc.selected().len() {
                        check_cancel(exec.cancel)?;
                        rec_buf.clear();
                        spill::encode_chunk_row_cells(&bc, row, build_cols, &mut rec_buf)?;
                        parts.write_record(0, &rec_buf)?;
                    }
                }
                build_spiller = Some(parts);
            }
            Ok(())
        })?;

        let mut gather = ChunkGather::new(self.output_schema.clone(), exec.budget);
        let mut unmatched_gather = ChunkGather::new(self.output_schema.clone(), exec.budget);
        let mut scratch = super::expression::ExprScratch::new(exec.budget)
            .with_division_by_zero(exec.eval_env.division_by_zero_is_error);

        if build_rows == 0 && self.join_type.drops_empty_build() {
            return Ok(());
        }
        if build_rows == 0 && self.join_type.emits_unmatched() {
            self.probe.execute(exec, &mut |probe_chunk| {
                for row in 0..probe_chunk.selected().len() {
                    check_cancel(exec.cancel)?;
                    self.emit_unmatched_probe(
                        &probe_chunk,
                        row,
                        exec.cancel,
                        &mut unmatched_gather,
                        sink,
                    )?;
                }
                Ok(())
            })?;
            return unmatched_gather.flush(exec.cancel, sink);
        }

        let emit_matched_pairs = !self.join_type.is_semi_or_anti();

        let mut work_bytes = 0usize;

        if build_spiller.is_none() {
            let mut build_matched: Vec<Vec<bool>> = if self.join_type.emits_unmatched_build() {
                build_chunks
                    .iter()
                    .map(|c| vec![false; c.selected().len()])
                    .collect()
            } else {
                Vec::new()
            };
            self.probe.execute(exec, &mut |probe_chunk| {
                if is_limit_stopped(exec) {
                    return Ok(());
                }
                let p_rows = probe_chunk.selected().len();
                if p_rows == 0 {
                    return Ok(());
                }
                let mut probe_matched = vec![false; p_rows];
                self.probe_chunk_against_block(
                    &probe_chunk,
                    &build_chunks,
                    &mut build_matched,
                    &mut probe_matched,
                    emit_matched_pairs,
                    &mut work_bytes,
                    exec,
                    &mut gather,
                    &mut scratch,
                    sink,
                )?;
                match self.join_type {
                    JoinType::Left | JoinType::Full | JoinType::Anti => {
                        for (row, &matched) in probe_matched.iter().enumerate() {
                            if !matched {
                                self.emit_unmatched_probe(
                                    &probe_chunk,
                                    row,
                                    exec.cancel,
                                    &mut unmatched_gather,
                                    sink,
                                )?;
                            }
                        }
                    }
                    JoinType::Semi => {
                        for (row, &matched) in probe_matched.iter().enumerate() {
                            if matched {
                                self.emit_unmatched_probe(
                                    &probe_chunk,
                                    row,
                                    exec.cancel,
                                    &mut unmatched_gather,
                                    sink,
                                )?;
                            }
                        }
                    }
                    JoinType::Inner | JoinType::Right => {}
                }
                Ok(())
            })?;
            gather.flush(exec.cancel, sink)?;
            if self.join_type.emits_unmatched_build() {
                for (b_idx, b_chunk) in build_chunks.iter().enumerate() {
                    for (b_row, &matched) in build_matched[b_idx].iter().enumerate() {
                        if !matched {
                            self.emit_unmatched_build(
                                b_chunk,
                                b_row,
                                exec.cancel,
                                &mut unmatched_gather,
                                sink,
                            )?;
                        }
                    }
                }
            }
            return unmatched_gather.flush(exec.cancel, sink);
        }

        // Spilled build path: spill probe to disk (or keep in memory if small), then block nested loop.
        let mut build_parts =
            build_spiller.ok_or_else(|| bad("missing spilled nested loop build partitions"))?;
        build_parts.finish_writers()?;
        let mut probe_chunks: Vec<DataChunk> = Vec::new();
        let mut probe_bytes = 0usize;
        let mut probe_rows = 0usize;
        let mut probe_spiller: Option<HashPartitions> = None;
        let probe_cols = self.probe_schema.fields.len();

        self.probe
            .execute(&exec.without_limit_stop(), &mut |chunk| {
                let count = chunk.selected().len();
                if count == 0 {
                    return Ok(());
                }
                probe_rows += count;
                if let Some(spiller) = &mut probe_spiller {
                    for row in 0..count {
                        check_cancel(exec.cancel)?;
                        rec_buf.clear();
                        spill::encode_chunk_row_cells(&chunk, row, probe_cols, &mut rec_buf)?;
                        spiller.write_record(0, &rec_buf)?;
                    }
                    return Ok(());
                }
                probe_bytes += count * probe_cols.max(1) * 32;
                probe_chunks.push(chunk);
                if probe_bytes > threshold {
                    let mut parts =
                        HashPartitions::new("mors-exec-nlj-p", 1)?.with_budget(exec.budget);
                    for pc in probe_chunks.drain(..) {
                        for row in 0..pc.selected().len() {
                            check_cancel(exec.cancel)?;
                            rec_buf.clear();
                            spill::encode_chunk_row_cells(&pc, row, probe_cols, &mut rec_buf)?;
                            parts.write_record(0, &rec_buf)?;
                        }
                    }
                    probe_spiller = Some(parts);
                }
                Ok(())
            })?;
        if let Some(sp) = &mut probe_spiller {
            sp.finish_writers()?;
        }

        let mut global_probe_matched = vec![false; probe_rows];
        let mut build_reader = build_parts
            .open_partition(0)?
            .ok_or_else(|| bad("missing spilled nested loop build partition"))?;
        let block_limit = (threshold / 2).max(64 * 1024);
        let mut rec = Vec::new();

        loop {
            check_cancel(exec.cancel)?;
            let mut block: Vec<DataChunk> = Vec::new();
            let mut block_bytes = 0usize;
            let mut batch_holder: Option<(DataBatch, Reservation)> = None;
            while block_bytes < block_limit && read_record(&mut build_reader, &mut rec)? {
                check_cancel(exec.cancel)?;
                if batch_holder.is_none() {
                    let ticket = exec.budget.reserve(DataBatch::scan_allocation_bound(
                        &self.build_schema,
                        build_cols,
                        CHUNK_ROWS,
                        0,
                    )?)?;
                    batch_holder = Some((DataBatch::new_empty(&self.build_schema, None)?, ticket));
                }
                let (batch, _) = batch_holder
                    .as_mut()
                    .ok_or_else(|| bad("missing nested loop build batch"))?;
                let mut cur = spill::Cursor::new(&rec);
                cur.push_to_batch(batch, build_cols)?;
                block_bytes += rec.len().max(32);
                if batch.rows() == CHUNK_ROWS {
                    let (b, t) = batch_holder
                        .take()
                        .ok_or_else(|| bad("missing nested loop build batch"))?;
                    block.push(DataChunk::from_batch(b, t)?);
                }
            }
            if let Some((b, t)) = batch_holder.take()
                && b.rows() > 0
            {
                block.push(DataChunk::from_batch(b, t)?);
            }
            if block.is_empty() {
                break;
            }
            let mut block_matched: Vec<Vec<bool>> = if self.join_type.emits_unmatched_build() {
                block
                    .iter()
                    .map(|c| vec![false; c.selected().len()])
                    .collect()
            } else {
                Vec::new()
            };
            let mut probe_offset = 0usize;
            if let Some(pp) = &mut probe_spiller {
                let mut pr = pp.open_partition(0)?.unwrap();
                let mut p_rec = Vec::new();
                let mut p_holder: Option<(DataBatch, Reservation)> = None;
                let mut process_probe_chunk = |pc: &DataChunk| -> Result<()> {
                    let n = pc.selected().len();
                    self.probe_chunk_against_block(
                        pc,
                        &block,
                        &mut block_matched,
                        &mut global_probe_matched[probe_offset..probe_offset + n],
                        emit_matched_pairs,
                        &mut work_bytes,
                        exec,
                        &mut gather,
                        &mut scratch,
                        sink,
                    )?;
                    probe_offset += n;
                    Ok(())
                };
                while read_record(&mut pr, &mut p_rec)? {
                    check_cancel(exec.cancel)?;
                    if p_holder.is_none() {
                        let ticket = exec.budget.reserve(DataBatch::scan_allocation_bound(
                            &self.probe_schema,
                            probe_cols,
                            CHUNK_ROWS,
                            0,
                        )?)?;
                        p_holder = Some((DataBatch::new_empty(&self.probe_schema, None)?, ticket));
                    }
                    let (batch, _) = p_holder.as_mut().unwrap();
                    let mut cur = spill::Cursor::new(&p_rec);
                    cur.push_to_batch(batch, probe_cols)?;
                    if batch.rows() == CHUNK_ROWS {
                        let (b, t) = p_holder.take().unwrap();
                        let pc = DataChunk::from_batch(b, t)?;
                        process_probe_chunk(&pc)?;
                    }
                }
                if let Some((b, t)) = p_holder.take()
                    && b.rows() > 0
                {
                    let pc = DataChunk::from_batch(b, t)?;
                    process_probe_chunk(&pc)?;
                }
            } else {
                for pc in &probe_chunks {
                    let n = pc.selected().len();
                    self.probe_chunk_against_block(
                        pc,
                        &block,
                        &mut block_matched,
                        &mut global_probe_matched[probe_offset..probe_offset + n],
                        emit_matched_pairs,
                        &mut work_bytes,
                        exec,
                        &mut gather,
                        &mut scratch,
                        sink,
                    )?;
                    probe_offset += n;
                }
            }
            if self.join_type.emits_unmatched_build() {
                for (b_idx, b_chunk) in block.iter().enumerate() {
                    for (b_row, &matched) in block_matched[b_idx].iter().enumerate() {
                        if !matched {
                            self.emit_unmatched_build(
                                b_chunk,
                                b_row,
                                exec.cancel,
                                &mut unmatched_gather,
                                sink,
                            )?;
                        }
                    }
                }
            }
        }
        gather.flush(exec.cancel, sink)?;

        if matches!(
            self.join_type,
            JoinType::Left | JoinType::Full | JoinType::Anti | JoinType::Semi
        ) {
            let want_matched = self.join_type == JoinType::Semi;
            let mut probe_offset = 0usize;
            if let Some(pp) = &mut probe_spiller {
                let mut pr = pp.open_partition(0)?.unwrap();
                let mut p_rec = Vec::new();
                let mut p_holder: Option<(DataBatch, Reservation)> = None;
                let mut emit_probe = |pc: &DataChunk| -> Result<()> {
                    let n = pc.selected().len();
                    for (row, &matched) in global_probe_matched[probe_offset..probe_offset + n]
                        .iter()
                        .enumerate()
                    {
                        if matched == want_matched {
                            self.emit_unmatched_probe(
                                pc,
                                row,
                                exec.cancel,
                                &mut unmatched_gather,
                                sink,
                            )?;
                        }
                    }
                    probe_offset += n;
                    Ok(())
                };
                while read_record(&mut pr, &mut p_rec)? {
                    check_cancel(exec.cancel)?;
                    if p_holder.is_none() {
                        let ticket = exec.budget.reserve(DataBatch::scan_allocation_bound(
                            &self.probe_schema,
                            probe_cols,
                            CHUNK_ROWS,
                            0,
                        )?)?;
                        p_holder = Some((DataBatch::new_empty(&self.probe_schema, None)?, ticket));
                    }
                    let (batch, _) = p_holder.as_mut().unwrap();
                    let mut cur = spill::Cursor::new(&p_rec);
                    cur.push_to_batch(batch, probe_cols)?;
                    if batch.rows() == CHUNK_ROWS {
                        let (b, t) = p_holder.take().unwrap();
                        let pc = DataChunk::from_batch(b, t)?;
                        emit_probe(&pc)?;
                    }
                }
                if let Some((b, t)) = p_holder.take()
                    && b.rows() > 0
                {
                    let pc = DataChunk::from_batch(b, t)?;
                    emit_probe(&pc)?;
                }
            } else {
                for pc in &probe_chunks {
                    let n = pc.selected().len();
                    for (row, &matched) in global_probe_matched[probe_offset..probe_offset + n]
                        .iter()
                        .enumerate()
                    {
                        if matched == want_matched {
                            self.emit_unmatched_probe(
                                pc,
                                row,
                                exec.cancel,
                                &mut unmatched_gather,
                                sink,
                            )?;
                        }
                    }
                    probe_offset += n;
                }
            }
        }
        build_parts.remove_partition(0);
        if let Some(mut pp) = probe_spiller {
            pp.remove_partition(0);
        }
        unmatched_gather.flush(exec.cancel, sink)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::batch::{ChunkVector, SelectionVector};
    use crate::execute::chunk;
    use crate::types::Cell;
    use std::sync::atomic::Ordering;

    fn layout() -> KeyLayout {
        KeyLayout::bind(&[
            (SlotId(0), Kind::Int, SlotId(1), Kind::Uint64),
            (SlotId(1), Kind::Int, SlotId(0), Kind::Int),
        ])
        .unwrap()
    }

    #[test]
    fn hash_join_finish_preserves_every_fifo_chain_without_extra_budget() {
        use crate::c08_multilane_audit_tests::JOIN_TASKS;
        let pool = crate::execute::scheduler::CpuPool::shared();
        let budget = Budget::new(4 * 1024 * 1024);
        let layout = KeyLayout::bind(&[(SlotId(0), Kind::Int, SlotId(0), Kind::Int)]).unwrap();
        let cancel = AtomicBool::new(false);
        for nested in [true, false] {
            let mut table = CompactHashTable::new(
                &layout,
                &[],
                &budget,
                ahash::RandomState::with_seeds(1, 2, 3, 4),
            )
            .unwrap();
            for row in 0..16384i128 {
                table
                    .insert_raw_row(&(row % 4096).to_le_bytes(), &[], &cancel)
                    .unwrap();
            }
            let used = budget.used();
            let peak = budget.peak();
            JOIN_TASKS.set(0);
            if nested {
                pool.run_nested(&cancel, |coord| table.finish_build(&cancel, Some(coord)))
                    .unwrap();
            } else {
                pool.run_ready(
                    &cancel,
                    false,
                    |()| Ok(()),
                    |coord, _| table.finish_build(&cancel, Some(coord)),
                )
                .unwrap();
            }
            assert_eq!(
                JOIN_TASKS.get(),
                if nested { 0 } else { pool.limit() as u64 - 1 }
            );
            assert_eq!((budget.used(), budget.peak()), (used, peak));
            for key in 0..4096i128 {
                let bytes = key.to_le_bytes();
                let mut found = Vec::new();
                table
                    .visit_matches(table.hash_encoded(&bytes), &bytes, 0, &cancel, |m| {
                        found.push(m.build_row);
                        Ok(Flow::Continue)
                    })
                    .unwrap();
                assert_eq!(
                    found,
                    [0, 4096, 8192, 12288].map(|base| base + key as usize)
                );
            }
            drop(table);
            assert_eq!(budget.used(), 0);
        }
    }

    #[test]
    fn w4_p1c1_composite_collisions_selection_and_owned_payload() {
        let budget = Budget::new(1_000_000);
        let layout = layout();
        let cancel = AtomicBool::new(false);
        let projected = [SlotId(2)];
        let mut table =
            CompactHashTable::new(&layout, &projected, &budget, ahash::RandomState::new()).unwrap();
        table.force_collision = true;
        {
            let mut build = chunk(
                &[
                    vec![Cell::Int(5), Cell::Int(10), Cell::Text("你好".into())],
                    vec![Cell::Int(5), Cell::Int(11), Cell::Text("wrong".into())],
                    vec![Cell::Null, Cell::Int(10), Cell::Text("null".into())],
                    vec![Cell::Int(5), Cell::Int(10), Cell::Text("".into())],
                ],
                vec![Kind::Int, Kind::Int, Kind::Text],
                &budget,
            );
            build
                .select(SelectionVector::from_indices(&budget, &[3, 0, 1, 0, 2]).unwrap())
                .unwrap();
            table.build(&build, &cancel).unwrap();
        }
        {
            let build = chunk(
                &[vec![Cell::Int(5), Cell::Int(10), Cell::Null]],
                vec![Kind::Int, Kind::Int, Kind::Text],
                &budget,
            );
            table.build(&build, &cancel).unwrap();
        }
        table.finish().unwrap();
        let original = chunk(
            &[
                vec![Cell::Int(10), Cell::UInt(5)],
                vec![Cell::Int(12), Cell::UInt(5)],
                vec![Cell::Int(11), Cell::UInt(5)],
            ],
            vec![Kind::Int, Kind::Uint64],
            &budget,
        );
        let mut columns = Vec::new();
        for col in original.columns() {
            let ChunkVector::Flat(flat) = col else {
                panic!()
            };
            columns.push(ChunkVector::Dict {
                child: flat.clone(),
                indices: SelectionVector::from_indices(&budget, &[2, 0, 1, 0]).unwrap(),
            });
        }
        let mut probe = DataChunk::new(columns, 4, budget.clone()).unwrap();
        probe
            .select(SelectionVector::from_indices(&budget, &[3, 0, 1, 2]).unwrap())
            .unwrap();
        let mut seen = Vec::new();
        let mut state = Probe {
            table: &table,
            input: &probe,
            state: ProbeState::Ready,
        };
        assert_eq!(
            state
                .run(&cancel, &mut |m| {
                    seen.push((m.probe_row, m.value(0)?.into_cell()));
                    Ok(Flow::Continue)
                })
                .unwrap(),
            Flow::Continue
        );
        assert_eq!(seen.len(), 9);
        assert_eq!(state.state, ProbeState::Complete);
        assert_eq!(seen.iter().filter(|(r, _)| *r == 0 || *r == 2).count(), 8);
        assert_eq!(
            seen.iter()
                .filter(|(_, v)| *v == Cell::Text("你好".into()))
                .count(),
            4
        );
        assert_eq!(seen.iter().filter(|(_, v)| *v == Cell::Null).count(), 2);
        assert_eq!(
            seen.iter()
                .filter(|(_, v)| *v == Cell::Text("wrong".into()))
                .count(),
            1
        );
        assert!(state.run(&cancel, &mut |_| panic!()).is_err());
        let metrics = table.metrics();
        assert_eq!(metrics.retained_rows, 5);
        assert_eq!(table.max_matches(), 4);
        let payload_bytes = 9 + 2 * (9 + "你好".len()) + (9 + "wrong".len()) + 1;
        assert_eq!(metrics.encoded_bytes, 5 * 2 * 16 + payload_bytes);
        assert!(metrics.peak_bytes >= metrics.allocated_bytes);
        drop(probe);
        drop(original);
        drop(table);
        assert_eq!(budget.used(), 0);
    }

    #[test]
    fn w4_p1c1_integer_boundaries_and_domains() {
        let budget = Budget::new(100_000);
        let layout = KeyLayout::bind(&[(SlotId(0), Kind::Int, SlotId(0), Kind::Uint64)]).unwrap();
        let cancel = AtomicBool::new(false);
        let mut table =
            CompactHashTable::new(&layout, &[], &budget, ahash::RandomState::new()).unwrap();
        let build = chunk(
            &[
                vec![Cell::Int(i64::MIN)],
                vec![Cell::Int(i64::MAX)],
                vec![Cell::Int(0)],
                vec![Cell::Null],
            ],
            vec![Kind::Int],
            &budget,
        );
        table.build(&build, &cancel).unwrap();
        table.finish().unwrap();
        let probe = chunk(
            &[
                vec![Cell::UInt(u64::MAX)],
                vec![Cell::UInt(i64::MAX as u64)],
                vec![Cell::UInt(0)],
                vec![Cell::Null],
            ],
            vec![Kind::Uint64],
            &budget,
        );
        let mut found = Vec::new();
        Probe {
            table: &table,
            input: &probe,
            state: ProbeState::Ready,
        }
        .run(&cancel, &mut |m| {
            found.push(m.probe_row);
            Ok(Flow::Continue)
        })
        .unwrap();
        assert_eq!(found, vec![1, 2]);
        let signed = KeyLayout::bind(&[(SlotId(0), Kind::Int, SlotId(0), Kind::Int)]).unwrap();
        let mut signed_table =
            CompactHashTable::new(&signed, &[], &budget, ahash::RandomState::new()).unwrap();
        signed_table.build(&build, &cancel).unwrap();
        signed_table.finish().unwrap();
        let mut signed_found = Vec::new();
        Probe {
            table: &signed_table,
            input: &build,
            state: ProbeState::Ready,
        }
        .run(&cancel, &mut |m| {
            signed_found.push(m.probe_row);
            Ok(Flow::Continue)
        })
        .unwrap();
        assert_eq!(signed_found, vec![0, 1, 2]);
        assert!(
            KeyLayout::bind(&[(SlotId(0), Kind::Decimal(10, 0), SlotId(0), Kind::Int)]).is_ok()
        );
        assert!(KeyLayout::bind(&[(SlotId(0), Kind::Text, SlotId(0), Kind::Text)]).is_ok());
        assert!(KeyLayout::bind(&[(SlotId(0), Kind::Date, SlotId(0), Kind::Date)]).is_ok());
        assert!(KeyLayout::bind(&[(SlotId(0), Kind::Text, SlotId(0), Kind::Int)]).is_err());
        let wrong = chunk(&[vec![Cell::Int(0)]], vec![Kind::Int], &budget);
        assert!(
            Probe {
                table: &table,
                input: &wrong,
                state: ProbeState::Ready
            }
            .run(&cancel, &mut |_| Ok(Flow::Continue))
            .is_err()
        );
        let unsigned =
            KeyLayout::bind(&[(SlotId(0), Kind::Uint64, SlotId(0), Kind::Uint64)]).unwrap();
        let mut unsigned_table =
            CompactHashTable::new(&unsigned, &[], &budget, ahash::RandomState::new()).unwrap();
        unsigned_table.build(&probe, &cancel).unwrap();
        unsigned_table.finish().unwrap();
        let mut found = Vec::new();
        Probe {
            table: &unsigned_table,
            input: &probe,
            state: ProbeState::Ready,
        }
        .run(&cancel, &mut |m| {
            found.push(m.probe_row);
            Ok(Flow::Continue)
        })
        .unwrap();
        assert_eq!(found, vec![0, 1, 2]);
    }

    #[test]
    fn w4_p1c3_legacy_date_payload_defers_year_error_until_match() {
        let budget = Budget::new(100_000);
        let layout = KeyLayout::bind(&[(SlotId(0), Kind::Int, SlotId(0), Kind::Int)]).unwrap();
        let projected = [SlotId(1)];
        let cancel = AtomicBool::new(false);
        let mut table =
            CompactHashTable::new(&layout, &projected, &budget, ahash::RandomState::new()).unwrap();
        let batch = chunk(
            &[vec![Cell::Int(1), Cell::Date("0000-00-00".into())]],
            vec![Kind::Int, Kind::Date],
            &budget,
        );
        table.build(&batch, &cancel).unwrap();
        table.finish().unwrap();
        table
            .probe_signed(BatchValue::Int(2), &cancel, |_| {
                panic!("unmatched date evaluated")
            })
            .unwrap();
        let expected = crate::temporal_extract::evaluate(
            &sqlparser::ast::DateTimeField::Year,
            Cell::Date("0000-00-00".into()),
            &Kind::Date,
            &crate::time_zone::TimeZone::utc(),
        )
        .unwrap_err();
        let actual = table
            .probe_signed(BatchValue::Int(1), &cancel, |matched| {
                crate::temporal_extract::evaluate(
                    &sqlparser::ast::DateTimeField::Year,
                    matched.value(0)?.into_cell(),
                    &Kind::Date,
                    &crate::time_zone::TimeZone::utc(),
                )?;
                Ok(())
            })
            .unwrap_err();
        assert_eq!(
            (actual.code, actual.state, actual.message),
            (expected.code, expected.state, expected.message)
        );
    }

    #[test]
    fn w4_p1c1_q9_fixed_decimal_and_date_payload() {
        let budget = Budget::new(100_000);
        let layout = KeyLayout::bind(&[(SlotId(0), Kind::Int, SlotId(0), Kind::Int)]).unwrap();
        let projected = [SlotId(1), SlotId(2)];
        let cancel = AtomicBool::new(false);
        let mut table =
            CompactHashTable::new(&layout, &projected, &budget, ahash::RandomState::new()).unwrap();
        let batch = chunk(
            &[vec![
                Cell::Int(1),
                Cell::Decimal("1234.50".into()),
                Cell::Date("1995-12-31".into()),
            ]],
            vec![Kind::Int, Kind::Decimal(12, 2), Kind::Date],
            &budget,
        );
        table.build(&batch, &cancel).unwrap();
        table.finish().unwrap();
        drop(batch);
        let probe = chunk(&[vec![Cell::Int(1)]], vec![Kind::Int], &budget);
        let mut seen = 0;
        Probe {
            table: &table,
            input: &probe,
            state: ProbeState::Ready,
        }
        .run(&cancel, &mut |m| {
            assert_eq!(m.value(0)?.into_cell(), Cell::Decimal("1234.50".into()));
            assert_eq!(m.value(1)?.into_cell(), Cell::Date("1995-12-31".into()));
            seen += 1;
            Ok(Flow::Continue)
        })
        .unwrap();
        assert_eq!(seen, 1);
    }

    #[test]
    fn w4_p1c1_payload_rejects_invalid_utf8_and_truncation() {
        let invalid = [3, 1, 0, 0, 0, 0, 0, 0, 0, 0xff];
        assert!(
            MatchRef {
                probe_row: 0,
                build_row: 0,
                payload: &invalid
            }
            .value(0)
            .is_err()
        );
        assert!(
            MatchRef {
                probe_row: 0,
                build_row: 0,
                payload: &invalid[..9]
            }
            .value(0)
            .is_err()
        );
        assert!(
            MatchRef {
                probe_row: 0,
                build_row: 0,
                payload: &[4, 0]
            }
            .value(0)
            .is_err()
        );
    }

    #[test]
    fn w4_p1c1_terminal_callback_cancel_error_and_stop() {
        let budget = Budget::new(100_000);
        let layout = KeyLayout::bind(&[(SlotId(0), Kind::Int, SlotId(0), Kind::Int)]).unwrap();
        let cancel = AtomicBool::new(false);
        let mut table =
            CompactHashTable::new(&layout, &[], &budget, ahash::RandomState::new()).unwrap();
        let batch = chunk(
            &[vec![Cell::Int(1)], vec![Cell::Int(1)]],
            vec![Kind::Int],
            &budget,
        );
        table.build(&batch, &cancel).unwrap();
        table.finish().unwrap();
        for mode in 0..3 {
            let mut calls = 0;
            let mut probe = Probe {
                table: &table,
                input: &batch,
                state: ProbeState::Ready,
            };
            let result = probe.run(&cancel, &mut |_| {
                calls += 1;
                match mode {
                    0 => Ok(Flow::Stop),
                    1 => {
                        cancel.store(true, Ordering::SeqCst);
                        Err(bad("sink failure"))
                    }
                    _ => {
                        cancel.store(true, Ordering::SeqCst);
                        Ok(Flow::Continue)
                    }
                }
            });
            if mode == 0 {
                assert_eq!(result.unwrap(), Flow::Stop);
            } else if mode == 1 {
                assert_eq!(result.unwrap_err().message, "sink failure");
            } else {
                assert_eq!(result.unwrap_err().code, 1317);
            }
            assert_eq!(
                probe.state,
                if mode == 0 {
                    ProbeState::Stopped
                } else {
                    ProbeState::Failed
                }
            );
            assert_eq!(calls, 1);
            cancel.store(false, Ordering::SeqCst);
            assert!(probe.run(&cancel, &mut |_| panic!()).is_err());
        }
        let mut probe = Probe {
            table: &table,
            input: &batch,
            state: ProbeState::Ready,
        };
        let caught = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _ = probe.run(&cancel, &mut |_| panic!("sink panic"));
        }));
        assert!(caught.is_err());
        assert_eq!(probe.state, ProbeState::Failed);
        assert!(probe.run(&cancel, &mut |_| panic!()).is_err());
    }

    #[test]
    fn w4_p1c1_probe_requires_complete_build() {
        let budget = Budget::new(100_000);
        let layout = KeyLayout::bind(&[(SlotId(0), Kind::Int, SlotId(0), Kind::Int)]).unwrap();
        let cancel = AtomicBool::new(false);
        let batch = chunk(&[vec![Cell::Int(7)]], vec![Kind::Int], &budget);
        let mut table =
            CompactHashTable::new(&layout, &[], &budget, ahash::RandomState::new()).unwrap();
        table.build(&batch, &cancel).unwrap();
        let mut probe = Probe {
            table: &table,
            input: &batch,
            state: ProbeState::Ready,
        };
        let mut matches = 0;
        let attempt = probe.run(&cancel, &mut |_| {
            matches += 1;
            Ok(Flow::Continue)
        });
        assert_eq!(attempt.unwrap_err().message, "join build is incomplete");
        assert_eq!(matches, 0);
        assert_eq!(probe.state, ProbeState::Failed);

        table.build(&batch, &cancel).unwrap();
        table.finish().unwrap();
        assert!(table.finish().is_err());
        assert!(table.build(&batch, &cancel).is_err());
        let mut probe = Probe {
            table: &table,
            input: &batch,
            state: ProbeState::Ready,
        };
        let flow = probe
            .run(&cancel, &mut |_| {
                matches += 1;
                Ok(Flow::Continue)
            })
            .unwrap();
        assert_eq!(flow, Flow::Continue);
        assert_eq!(matches, 2);
    }

    #[test]
    fn w4_p1c1_empty_build_and_probe_observe_cancellation() {
        let budget = Budget::new(100_000);
        let layout = KeyLayout::bind(&[(SlotId(0), Kind::Int, SlotId(0), Kind::Int)]).unwrap();
        let cancel = AtomicBool::new(true);
        let batch = chunk(&[], vec![Kind::Int], &budget);
        let mut table =
            CompactHashTable::new(&layout, &[], &budget, ahash::RandomState::new()).unwrap();
        assert_eq!(table.build(&batch, &cancel).unwrap_err().code, 1317);
        assert_eq!(table.state, BuildState::Failed);
        assert!(table.finish().is_err());

        let mut table =
            CompactHashTable::new(&layout, &[], &budget, ahash::RandomState::new()).unwrap();
        table.finish().unwrap();
        let mut probe = Probe {
            table: &table,
            input: &batch,
            state: ProbeState::Ready,
        };
        assert_eq!(
            probe.run(&cancel, &mut |_| panic!()).unwrap_err().code,
            1317
        );
        assert_eq!(probe.state, ProbeState::Failed);
    }

    #[test]
    fn w4_p1c1_budget_failure_and_cancel_refund() {
        let parent = Budget::new(100_000);
        let budget = Budget::with_parent(100_000, &parent);
        let layout = KeyLayout::bind(&[(SlotId(0), Kind::Int, SlotId(0), Kind::Int)]).unwrap();
        let batch = chunk(
            &[vec![Cell::Int(1), Cell::Text("abc".repeat(100))]],
            vec![Kind::Int, Kind::Text],
            &budget,
        );
        let baseline = budget.used();
        let blocker = budget.reserve(100_000 - baseline - 100).unwrap();
        let mut table =
            CompactHashTable::new(&layout, &[SlotId(1)], &budget, ahash::RandomState::new())
                .unwrap();
        assert_eq!(
            table
                .build(&batch, &AtomicBool::new(false))
                .unwrap_err()
                .code,
            1037
        );
        drop(table);
        drop(blocker);
        assert_eq!(budget.used(), baseline);
        let mut table =
            CompactHashTable::new(&layout, &[], &budget, ahash::RandomState::new()).unwrap();
        assert!(table.build(&batch, &AtomicBool::new(true)).is_err());
        assert!(table.build(&batch, &AtomicBool::new(false)).is_err());
        drop(table);
        drop(batch);
        assert_eq!(budget.used(), 0);
        assert_eq!(parent.used(), 0);
    }

    #[test]
    fn w4_p1c1_skew_limit_and_foreign_budget() {
        let budget = Budget::new(4_000_000);
        let other = Budget::new(4_000_000);
        let layout = KeyLayout::bind(&[(SlotId(0), Kind::Int, SlotId(0), Kind::Int)]).unwrap();
        let cancel = AtomicBool::new(false);
        let foreign = chunk(&[vec![Cell::Int(1)]], vec![Kind::Int], &other);
        let mut wrong =
            CompactHashTable::new(&layout, &[], &budget, ahash::RandomState::new()).unwrap();
        assert!(wrong.build(&foreign, &cancel).is_err());
        drop(wrong);
        let rows = vec![vec![Cell::Int(1)]; MAX_CHAIN + 1];
        let batch = chunk(&rows, vec![Kind::Int], &budget);
        let baseline = budget.used();
        let mut table =
            CompactHashTable::new(&layout, &[], &budget, ahash::RandomState::new()).unwrap();
        assert_eq!(table.build(&batch, &cancel).unwrap_err().code, 1037);
        assert_eq!(table.metrics().retained_rows, MAX_CHAIN);
        assert!(table.finish().is_err());
        assert!(
            Probe {
                table: &table,
                input: &batch,
                state: ProbeState::Ready
            }
            .run(&cancel, &mut |_| panic!())
            .is_err()
        );
        drop(table);
        assert_eq!(budget.used(), baseline);
        drop(batch);
        drop(foreign);
        assert_eq!((budget.used(), other.used()), (0, 0));
    }

    #[test]
    fn w4_p1c1_reallocation_peak_is_reserved_before_copy() {
        let budget = Budget::new(40);
        let mut bytes = Buffer::<u8>::empty(&budget).unwrap();
        let mut peak = 0;
        bytes.grow(8, &budget, 0, &mut peak).unwrap();
        bytes.data[0] = 42;
        bytes.grow(16, &budget, 8, &mut peak).unwrap();
        assert_eq!((bytes.bytes(), budget.used(), peak), (16, 16, 24));
        assert_eq!(
            bytes.grow(17, &budget, 16, &mut peak).unwrap_err().code,
            1037
        );
        assert_eq!(
            (bytes.data[0], bytes.bytes(), budget.used(), peak),
            (42, 16, 16, 24)
        );
        drop(bytes);
        assert_eq!(budget.used(), 0);
    }

    #[test]
    fn reserved_budget_is_not_observed_capacity() {
        let budget = Budget::new(64);
        let mut bytes = Buffer::<u8>::empty(&budget).unwrap();
        let mut peak = 0;
        bytes.grow(8, &budget, 0, &mut peak).unwrap();
        // Reservation succeeds before checked bookkeeping fails; no new
        // allocation was made, although the shared budget observed the ticket.
        assert_eq!(
            bytes
                .grow(16, &budget, usize::MAX, &mut peak)
                .unwrap_err()
                .code,
            1037
        );
        assert_eq!(
            (bytes.bytes(), peak, budget.used(), budget.peak()),
            (8, 8, 8, 24)
        );
        drop(bytes);
        assert_eq!(budget.used(), 0);
    }

    #[test]
    fn w4_p1c3_join_growth_leaves_room_for_active_scan() {
        const ROWS: i64 = 326_137;
        const SCAN_AND_OTHER_JOINS: usize = 23 * 1024 * 1024;
        let budget = Budget::new(64 * 1024 * 1024);
        let competing = budget.reserve(SCAN_AND_OTHER_JOINS).unwrap();
        let cancel = AtomicBool::new(false);
        let layout = KeyLayout::bind(&[(SlotId(0), Kind::Int, SlotId(0), Kind::Int)]).unwrap();
        let projected = [SlotId(1), SlotId(2)];
        let mut table =
            CompactHashTable::new(&layout, &projected, &budget, ahash::RandomState::new()).unwrap();
        for start in (0..ROWS).step_by(128) {
            let rows = (start..(start + 128).min(ROWS))
                .map(|key| {
                    vec![
                        Cell::Int(key),
                        Cell::Decimal("1234.5678".to_owned()),
                        Cell::Int(key + 1),
                    ]
                })
                .collect::<Vec<_>>();
            let build = chunk(
                &rows,
                vec![Kind::Int, Kind::Decimal(38, 4), Kind::Int],
                &budget,
            );
            table.build(&build, &cancel).unwrap();
        }
        table.finish().unwrap();
        assert_eq!(table.metrics().retained_rows, ROWS as usize);
        assert_eq!(table.max_matches(), 1);
        for key in [0, 262_144, ROWS - 1] {
            let mut hits = 0;
            table
                .probe_signed(BatchValue::Int(key), &cancel, |matched| {
                    assert_eq!(
                        matched.value(0)?.into_cell(),
                        Cell::Decimal("1234.5678".into())
                    );
                    assert_eq!(matched.value(1)?.into_cell(), Cell::Int(key + 1));
                    hits += 1;
                    Ok(())
                })
                .unwrap();
            assert_eq!(hits, 1);
        }
        drop(table);
        assert_eq!(budget.used(), SCAN_AND_OTHER_JOINS);
        drop(competing);
        assert_eq!(budget.used(), 0);
    }
}

#[cfg(test)]
mod cascade_tests;
#[cfg(test)]
mod round18_tests;
#[cfg(test)]
mod runtime_filter_tests;
