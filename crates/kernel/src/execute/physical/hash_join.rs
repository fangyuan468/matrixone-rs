#[cfg(test)]
use super::TEST_HASH_JOIN_BUILD_HOOK;
use super::runtime_filter::{RuntimeFilterBuilder, RuntimeFilterTable, RuntimeTarget};
use super::{
    CHUNK_ROWS, ChunkGather, ExecContext, ExecutionStats, MAX_SPILL_DEPTH, PhysicalOp,
    is_limit_stopped, join_spill_threshold,
};
use crate::batch::lease::Budget;
use crate::batch::{BatchValue, DataBatch, DataChunk, SlotId};
use crate::execute::Flow;
use crate::execute::expression::{BoundPredicate, ExprScratch};
use crate::execute::join::{CompactHashTable, KeyLayout, Probe, ProbeState};
use crate::execute::spill::{self, HashPartitions, PARTITIONS, read_record};
use crate::types::{Error, Result, Schema, bad, check_cancel};
use std::sync::atomic::{AtomicBool, Ordering as AtomicOrdering};

const JOIN_HEADROOM_BYTES: usize = 16 * 1024 * 1024;

fn join_needs_spill(tbl: &CompactHashTable<'_>, threshold: usize, budget: &Budget) -> bool {
    let allocated = tbl.allocated_bytes();
    let growth_headroom = if tbl.rows() > 0 {
        allocated.saturating_mul(2).saturating_add(2 * 1024 * 1024)
    } else {
        0
    };
    allocated >= threshold || budget.available() < JOIN_HEADROOM_BYTES.max(growth_headroom)
}

#[derive(Clone, Copy)]
pub(in crate::execute) enum JoinOutputSlot {
    Probe(usize),
    Build(usize),
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(in crate::execute) enum JoinType {
    Inner,
    Left,
    Right,
    Full,
    Semi,
    Anti,
}

impl JoinType {
    pub(in crate::execute) fn emits_unmatched(self) -> bool {
        matches!(self, Self::Left | Self::Full | Self::Anti)
    }

    pub(in crate::execute) fn emits_unmatched_build(self) -> bool {
        matches!(self, Self::Right | Self::Full)
    }

    pub(in crate::execute) fn drops_empty_build(self) -> bool {
        matches!(self, Self::Inner | Self::Semi | Self::Right)
    }

    pub(in crate::execute) fn is_semi_or_anti(self) -> bool {
        matches!(self, Self::Semi | Self::Anti)
    }
}

pub(in crate::execute) struct HashJoinOp {
    pub(in crate::execute) join_type: JoinType,
    pub(in crate::execute) build: Box<PhysicalOp>,
    pub(in crate::execute) probe: Box<PhysicalOp>,
    pub(in crate::execute) layout: KeyLayout,
    pub(in crate::execute) build_projected: Vec<SlotId>,
    pub(in crate::execute) probe_schema: Schema,
    pub(in crate::execute) output_sources: Vec<JoinOutputSlot>,
    pub(in crate::execute) output_schema: Schema,
    pub(in crate::execute) residual: Option<BoundPredicate>,
    pub(in crate::execute) residual_sources: Vec<JoinOutputSlot>,
    pub(in crate::execute) residual_schema: Option<Schema>,
    pub(in crate::execute) runtime_targets: Vec<Option<RuntimeTarget>>,
    pub(in crate::execute) probe_runtime_targets: Vec<Option<RuntimeTarget>>,
}

#[inline]
fn partition_hash(bytes: &[u8], seed: u64) -> usize {
    let mut h = seed ^ 0x9e37_79b9_7f4a_7c15;
    let mut chunks = bytes.chunks_exact(8);
    for chunk in &mut chunks {
        let v = u64::from_le_bytes(chunk.try_into().unwrap());
        h ^= v.wrapping_mul(0xbf58_476d_1ce4_e5b9);
        h = h.rotate_left(27).wrapping_mul(0x94d0_49bb_1331_11eb);
    }
    let rem = chunks.remainder();
    if !rem.is_empty() {
        let mut tail = [0u8; 8];
        tail[..rem.len()].copy_from_slice(rem);
        let v = u64::from_le_bytes(tail);
        h ^= v.wrapping_mul(0xbf58_476d_1ce4_e5b9);
        h = h.rotate_left(27).wrapping_mul(0x94d0_49bb_1331_11eb);
    }
    (h as usize) % PARTITIONS
}

fn encode_join_partition_record(keys: &[u8], payload: &[u8], out: &mut Vec<u8>) -> Result<()> {
    out.clear();
    let klen = u32::try_from(keys.len()).map_err(|_| Error::resource("join key overflow"))?;
    let plen =
        u32::try_from(payload.len()).map_err(|_| Error::resource("join payload overflow"))?;
    out.extend_from_slice(&klen.to_le_bytes());
    out.extend_from_slice(keys);
    out.extend_from_slice(&plen.to_le_bytes());
    out.extend_from_slice(payload);
    Ok(())
}

impl HashJoinOp {
    fn finish_memory(
        table: &mut CompactHashTable<'_>,
        exec: &ExecContext<'_, '_, '_>,
    ) -> Result<()> {
        #[cfg(all(test, target_os = "linux"))]
        let _phase = crate::c08_multilane_audit_tests::phases::enter("finish_build");
        let mut coord = exec.coordinator.try_borrow_mut().ok();
        table.finish_build(exec.cancel, coord.as_mut().map(|c| &mut ***c))
    }

    fn publish_targets(
        targets: &[Option<RuntimeTarget>],
        builders: Vec<RuntimeFilterBuilder>,
        rf_table: &RuntimeFilterTable,
        stats: &ExecutionStats,
    ) {
        #[cfg(all(test, target_os = "linux"))]
        let _phase = crate::c08_multilane_audit_tests::phases::enter("runtime_filter");
        #[cfg(test)]
        if crate::exec_guard::runtime_filter_disabled() {
            return;
        }
        for (target, builder) in targets.iter().zip(builders) {
            if let Some(target) = target {
                stats.runtime_filters.fetch_add(1, AtomicOrdering::Relaxed);
                rf_table.publish(
                    target.scan_id,
                    target.column,
                    target.kind.clone(),
                    builder.finish(),
                );
            }
        }
    }

    fn collect_rf_from_chunk(
        &self,
        chunk: &DataChunk,
        build: bool,
        targets: &[Option<RuntimeTarget>],
        builders: &mut [RuntimeFilterBuilder],
        cancel: &AtomicBool,
    ) -> Result<()> {
        #[cfg(all(test, target_os = "linux"))]
        let _phase = crate::c08_multilane_audit_tests::phases::enter("runtime_filter");
        let n = self.layout.key_count().min(8);
        for row in 0..chunk.selected().len() {
            check_cancel(cancel)?;
            let mut all_valid = true;
            let mut vals = [None; 8];
            for (i, slot) in vals.iter_mut().enumerate().take(n) {
                if !self.layout.is_int_part(i) {
                    continue;
                }
                let val = if build {
                    self.layout.build_key_value(chunk, row, i)?
                } else {
                    self.layout.probe_key_value(chunk, row, i)?
                };
                let Some(v) = val else {
                    all_valid = false;
                    break;
                };
                *slot = Some(v);
            }
            if all_valid {
                for (i, v) in vals.iter().enumerate().take(n) {
                    if let Some(v) = v
                        && let Some(builder) = builders.get_mut(i)
                        && targets.get(i).is_some_and(Option::is_some)
                    {
                        builder.insert(*v);
                    }
                }
            }
        }
        Ok(())
    }

    fn emit_unmatched_build_match(
        &self,
        matched: &crate::execute::join::MatchRef<'_>,
        cancel: &AtomicBool,
        gather: &mut ChunkGather<'_>,
        sink: &mut dyn FnMut(DataChunk) -> Result<()>,
    ) -> Result<()> {
        gather.push_row_with(cancel, sink, |batch, payload| {
            for (col, source) in self.output_sources.iter().enumerate() {
                match *source {
                    JoinOutputSlot::Probe(_) => {
                        batch.push_projected_fixed(col, BatchValue::Null)?
                    }
                    JoinOutputSlot::Build(bcol) => {
                        matched.push_to_batch(bcol, batch, col, payload)?;
                    }
                }
            }
            Ok(())
        })
    }

    fn emit_unmatched_build_chunk_row(
        &self,
        build_chunk: &DataChunk,
        row: usize,
        cancel: &AtomicBool,
        gather: &mut ChunkGather<'_>,
        sink: &mut dyn FnMut(DataChunk) -> Result<()>,
    ) -> Result<()> {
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

    fn emit_unmatched_build_partition(
        &self,
        mut build_reader: std::io::BufReader<std::fs::File>,
        exec: &ExecContext<'_, '_, '_>,
        unmatched_gather: &mut ChunkGather<'_>,
        sink: &mut dyn FnMut(DataChunk) -> Result<()>,
    ) -> Result<()> {
        let mut rec = Vec::new();
        while read_record(&mut build_reader, &mut rec)? {
            check_cancel(exec.cancel)?;
            if rec.len() < 8 {
                return Err(bad("corrupt join spill record"));
            }
            let klen = u32::from_le_bytes(rec[..4].try_into().unwrap()) as usize;
            let key_end = 4 + klen;
            if rec.len() < key_end + 4 {
                return Err(bad("corrupt join spill record"));
            }
            let plen = u32::from_le_bytes(rec[key_end..key_end + 4].try_into().unwrap()) as usize;
            let payload_end = key_end + 4 + plen;
            let payload = &rec[key_end + 4..payload_end];
            let m = crate::execute::join::MatchRef::from_raw_payload(payload);
            self.emit_unmatched_build_match(&m, exec.cancel, unmatched_gather, sink)?;
        }
        Ok(())
    }

    fn emit_unmatched_row(
        &self,
        probe_chunk: &DataChunk,
        row: usize,
        cancel: &AtomicBool,
        gather: &mut ChunkGather<'_>,
        sink: &mut dyn FnMut(DataChunk) -> Result<()>,
    ) -> Result<()> {
        gather.push_row_with(cancel, sink, |batch, payload| {
            for (col, source) in self.output_sources.iter().enumerate() {
                let value = match *source {
                    JoinOutputSlot::Probe(slot) => probe_chunk.value(SlotId(slot as u16), row)?,
                    JoinOutputSlot::Build(_) => BatchValue::Null,
                };
                if let BatchValue::Text(s) | BatchValue::Date(s) | BatchValue::DecimalText(s) =
                    value
                {
                    *payload = payload.saturating_add(s.len());
                }
                batch.push_projected_fixed(col, value)?;
            }
            Ok(())
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn partition_probe_chunk(
        &self,
        probe_chunk: &DataChunk,
        key_helper: &CompactHashTable<'_>,
        key_buf: &mut Vec<u8>,
        rec_buf: &mut Vec<u8>,
        seed: u64,
        build_parts: Option<&HashPartitions>,
        exec: &ExecContext<'_, '_, '_>,
        probe_parts: &mut HashPartitions,
        unmatched_gather: &mut ChunkGather<'_>,
        sink: &mut dyn FnMut(DataChunk) -> Result<()>,
    ) -> Result<usize> {
        #[cfg(all(test, target_os = "linux"))]
        let _phase = crate::c08_multilane_audit_tests::phases::enter("spill");
        let count = probe_chunk.selected().len();
        let cols = self.probe_schema.fields.len();
        let mut spilled = 0usize;
        for row in 0..count {
            check_cancel(exec.cancel)?;
            if !key_helper.encode_probe_keys(probe_chunk, row, key_buf)? {
                if self.join_type.emits_unmatched() {
                    self.emit_unmatched_row(probe_chunk, row, exec.cancel, unmatched_gather, sink)?;
                }
                continue;
            }
            let p = partition_hash(key_buf, seed);
            if build_parts.is_some_and(|bp| bp.partition_rows(p) == 0) {
                if self.join_type.emits_unmatched() {
                    self.emit_unmatched_row(probe_chunk, row, exec.cancel, unmatched_gather, sink)?;
                }
                continue;
            }
            rec_buf.clear();
            spill::encode_chunk_row_cells(probe_chunk, row, cols, rec_buf)?;
            probe_parts.write_record(p, rec_buf)?;
            spilled += 1;
        }
        Ok(spilled)
    }

    fn emit_unmatched_partition(
        &self,
        mut probe_reader: std::io::BufReader<std::fs::File>,
        exec: &ExecContext<'_, '_, '_>,
        unmatched_gather: &mut ChunkGather<'_>,
        sink: &mut dyn FnMut(DataChunk) -> Result<()>,
    ) -> Result<()> {
        let cols = self.probe_schema.fields.len();
        let mut rec = Vec::new();
        let mut batch_holder = Some((
            DataBatch::new_empty(&self.probe_schema, None)?,
            exec.budget.reserve(DataBatch::scan_allocation_bound(
                &self.probe_schema,
                cols,
                CHUNK_ROWS,
                0,
            )?)?,
        ));
        while read_record(&mut probe_reader, &mut rec)? {
            check_cancel(exec.cancel)?;
            if batch_holder.is_none() {
                let ticket = exec.budget.reserve(DataBatch::scan_allocation_bound(
                    &self.probe_schema,
                    cols,
                    CHUNK_ROWS,
                    0,
                )?)?;
                batch_holder = Some((DataBatch::new_empty(&self.probe_schema, None)?, ticket));
            }
            let (batch, _) = batch_holder.as_mut().unwrap();
            let mut cur = spill::Cursor::new(&rec);
            cur.push_to_batch(batch, cols)?;
            if batch.rows() == CHUNK_ROWS {
                let (b, t) = batch_holder.take().unwrap();
                let chunk = DataChunk::from_batch(b, t)?;
                for row in 0..chunk.selected().len() {
                    check_cancel(exec.cancel)?;
                    self.emit_unmatched_row(&chunk, row, exec.cancel, unmatched_gather, sink)?;
                }
            }
        }
        if let Some((b, t)) = batch_holder.take()
            && b.rows() > 0
        {
            let chunk = DataChunk::from_batch(b, t)?;
            for row in 0..chunk.selected().len() {
                check_cancel(exec.cancel)?;
                self.emit_unmatched_row(&chunk, row, exec.cancel, unmatched_gather, sink)?;
            }
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn probe_chunk_into(
        &self,
        table: &CompactHashTable<'_>,
        probe_chunk: &DataChunk,
        mut build_matched: Option<&mut [bool]>,
        exec: &ExecContext<'_, '_, '_>,
        gather: &mut ChunkGather<'_>,
        scratch: &mut ExprScratch,
        unmatched_gather: &mut ChunkGather<'_>,
        sink: &mut dyn FnMut(DataChunk) -> Result<()>,
    ) -> Result<()> {
        #[cfg(all(test, target_os = "linux"))]
        let _phase = crate::c08_multilane_audit_tests::phases::enter("probe");
        if self.join_type.is_semi_or_anti() && self.residual.is_none() {
            let mut key_buf = Vec::new();
            let want = self.join_type == JoinType::Semi;
            for row in 0..probe_chunk.selected().len() {
                check_cancel(exec.cancel)?;
                if table.contains_probe_row(probe_chunk, row, &mut key_buf, exec.cancel)? == want {
                    self.emit_unmatched_row(probe_chunk, row, exec.cancel, gather, sink)?;
                }
            }
            return Ok(());
        }

        if (matches!(
            self.join_type,
            JoinType::Left | JoinType::Right | JoinType::Full
        ) || self.join_type.is_semi_or_anti())
            && let Some(residual) = self.residual.as_ref()
        {
            let probe_count = probe_chunk.selected().len();
            let mut matched_flags = vec![false; probe_count];
            let match_schema = self.residual_schema.as_ref().unwrap_or(&self.output_schema);
            let match_sources = if self.residual_schema.is_some() {
                &self.residual_sources
            } else {
                &self.output_sources
            };
            let mut match_gather = ChunkGather::new(match_schema.clone(), exec.budget);
            let mut match_pairs: Vec<(usize, usize)> = Vec::with_capacity(CHUNK_ROWS);
            let emit_matched_pairs = matches!(
                self.join_type,
                JoinType::Left | JoinType::Right | JoinType::Full
            );
            let mut flush_matches = |chunk: DataChunk,
                                     pairs: &mut Vec<(usize, usize)>,
                                     build_matched: &mut Option<&mut [bool]>|
             -> Result<()> {
                let selected =
                    residual.select_with_env(&chunk, scratch, &exec.eval_env, exec.cancel)?;
                for idx in 0..selected.len() {
                    let sel_row = selected.get(idx)? as usize;
                    let (p_row, b_row) = pairs[sel_row];
                    matched_flags[p_row] = true;
                    if let Some(bm) = build_matched.as_deref_mut() {
                        bm[b_row] = true;
                    }
                }
                pairs.clear();
                if !emit_matched_pairs || selected.len() == 0 {
                    return Ok(());
                }
                let mut filtered = chunk;
                filtered.select(selected)?;
                sink(filtered)
            };

            let mut probe = Probe {
                table,
                input: probe_chunk,
                state: ProbeState::Ready,
            };
            probe.run(exec.cancel, &mut |matched| {
                let row = matched.probe_row;
                match_pairs.push((row, matched.build_row));
                match_gather.push_row_with(
                    exec.cancel,
                    &mut |chunk| flush_matches(chunk, &mut match_pairs, &mut build_matched),
                    |batch, payload| {
                        for (col_idx, source) in match_sources.iter().enumerate() {
                            match *source {
                                JoinOutputSlot::Probe(slot) => {
                                    let value = probe_chunk.value(SlotId(slot as u16), row)?;
                                    if let BatchValue::Text(s)
                                    | BatchValue::Date(s)
                                    | BatchValue::DecimalText(s)
                                    | BatchValue::DateTime(s)
                                    | BatchValue::Timestamp(s) = value
                                    {
                                        *payload = payload.saturating_add(s.len());
                                    }
                                    batch.push_projected_fixed(col_idx, value)?;
                                }
                                JoinOutputSlot::Build(col) => {
                                    matched.push_to_batch(col, batch, col_idx, payload)?;
                                }
                            }
                        }
                        Ok(())
                    },
                )?;
                Ok(Flow::Continue)
            })?;
            match_gather.flush(exec.cancel, &mut |chunk| {
                flush_matches(chunk, &mut match_pairs, &mut build_matched)
            })?;
            if self.join_type.emits_unmatched() || self.join_type == JoinType::Semi {
                let want_matched = self.join_type == JoinType::Semi;
                for (row, &matched) in matched_flags.iter().enumerate() {
                    if matched == want_matched {
                        self.emit_unmatched_row(
                            probe_chunk,
                            row,
                            exec.cancel,
                            unmatched_gather,
                            sink,
                        )?;
                    }
                }
            }
            return Ok(());
        }

        let mut probe = Probe {
            table,
            input: probe_chunk,
            state: ProbeState::Ready,
        };
        if matches!(self.join_type, JoinType::Left | JoinType::Full) {
            probe.run_left(exec.cancel, &mut |row, opt_match| {
                if let (Some(bm), Some(matched)) = (build_matched.as_deref_mut(), &opt_match) {
                    bm[matched.build_row] = true;
                }
                gather.push_row_with(exec.cancel, sink, |batch, payload| {
                    for (col_idx, source) in self.output_sources.iter().enumerate() {
                        match (*source, &opt_match) {
                            (JoinOutputSlot::Probe(slot), _) => {
                                let value = probe_chunk.value(SlotId(slot as u16), row)?;
                                if let BatchValue::Text(s)
                                | BatchValue::Date(s)
                                | BatchValue::DecimalText(s)
                                | BatchValue::DateTime(s)
                                | BatchValue::Timestamp(s) = value
                                {
                                    *payload = payload.saturating_add(s.len());
                                }
                                batch.push_projected_fixed(col_idx, value)?;
                            }
                            (JoinOutputSlot::Build(col), Some(matched)) => {
                                matched.push_to_batch(col, batch, col_idx, payload)?;
                            }
                            (JoinOutputSlot::Build(_), None) => {
                                batch.push_projected_fixed(col_idx, BatchValue::Null)?;
                            }
                        }
                    }
                    Ok(())
                })?;
                Ok(Flow::Continue)
            })?;
        } else {
            probe.run(exec.cancel, &mut |matched| {
                if let Some(bm) = build_matched.as_deref_mut() {
                    bm[matched.build_row] = true;
                }
                let row = matched.probe_row;
                gather.push_row_with(
                    exec.cancel,
                    &mut |chunk| {
                        super::filter_join_chunk(self.residual.as_ref(), chunk, scratch, exec, sink)
                    },
                    |batch, payload| {
                        for (col_idx, source) in self.output_sources.iter().enumerate() {
                            match *source {
                                JoinOutputSlot::Probe(slot) => {
                                    let value = probe_chunk.value(SlotId(slot as u16), row)?;
                                    if let BatchValue::Text(s)
                                    | BatchValue::Date(s)
                                    | BatchValue::DecimalText(s)
                                    | BatchValue::DateTime(s)
                                    | BatchValue::Timestamp(s) = value
                                    {
                                        *payload = payload.saturating_add(s.len());
                                    }
                                    batch.push_projected_fixed(col_idx, value)?;
                                }
                                JoinOutputSlot::Build(col) => {
                                    matched.push_to_batch(col, batch, col_idx, payload)?;
                                }
                            }
                        }
                        Ok(())
                    },
                )?;
                Ok(Flow::Continue)
            })?;
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn finish_join_with_probe(
        &self,
        table: Option<CompactHashTable<'_>>,
        build_spiller: Option<HashPartitions>,
        build_rows: usize,
        buffered_probe: Vec<DataChunk>,
        probe_spiller: Option<HashPartitions>,
        seed: u64,
        exec: &ExecContext<'_, '_, '_>,
        sink: &mut dyn FnMut(DataChunk) -> Result<()>,
    ) -> Result<()> {
        let mut scratch = ExprScratch::new(exec.budget)
            .with_division_by_zero(exec.eval_env.division_by_zero_is_error);
        let mut gather = ChunkGather::new(self.output_schema.clone(), exec.budget);
        let mut unmatched_gather = ChunkGather::new(self.output_schema.clone(), exec.budget);

        if build_rows == 0 && self.join_type.drops_empty_build() {
            return Ok(());
        }
        if build_rows == 0 && self.join_type.emits_unmatched() {
            for probe_chunk in buffered_probe {
                for row in 0..probe_chunk.selected().len() {
                    check_cancel(exec.cancel)?;
                    self.emit_unmatched_row(
                        &probe_chunk,
                        row,
                        exec.cancel,
                        &mut unmatched_gather,
                        sink,
                    )?;
                }
            }
            if let Some(mut pp) = probe_spiller {
                pp.finish_writers()?;
                for p in 0..PARTITIONS {
                    if pp.partition_rows(p) > 0 {
                        let reader = pp
                            .open_partition(p)?
                            .ok_or_else(|| bad("missing spilled probe partition"))?;
                        self.emit_unmatched_partition(reader, exec, &mut unmatched_gather, sink)?;
                    }
                    pp.remove_partition(p);
                }
            }
            return unmatched_gather.flush(exec.cancel, sink);
        }

        if probe_spiller.is_none()
            && let Some(mut table) = table
        {
            Self::finish_memory(&mut table, exec)?;
            let mut build_matched = if self.join_type.emits_unmatched_build() {
                vec![false; table.rows()]
            } else {
                Vec::new()
            };
            let bm_opt = if self.join_type.emits_unmatched_build() {
                Some(build_matched.as_mut_slice())
            } else {
                None
            };
            let mut bm_opt = bm_opt;
            for probe_chunk in buffered_probe {
                if is_limit_stopped(exec) {
                    break;
                }
                self.probe_chunk_into(
                    &table,
                    &probe_chunk,
                    bm_opt.as_deref_mut(),
                    exec,
                    &mut gather,
                    &mut scratch,
                    &mut unmatched_gather,
                    sink,
                )?;
            }
            gather.flush(exec.cancel, &mut |chunk| {
                if self.join_type == JoinType::Inner {
                    super::filter_join_chunk(
                        self.residual.as_ref(),
                        chunk,
                        &mut scratch,
                        exec,
                        sink,
                    )
                } else {
                    sink(chunk)
                }
            })?;
            if self.join_type.emits_unmatched_build() {
                table.for_each_unmatched_build(&build_matched, exec.cancel, |m| {
                    self.emit_unmatched_build_match(&m, exec.cancel, &mut unmatched_gather, sink)
                })?;
            }
            drop(table);
            return unmatched_gather.flush(exec.cancel, sink);
        }

        let mut build_parts = if let Some(spiller) = build_spiller {
            spiller
        } else {
            let tbl = table.ok_or_else(|| bad("missing hash join build table"))?;
            let mut parts =
                HashPartitions::new("mors-exec-join-b", PARTITIONS)?.with_budget(exec.budget);
            let mut rec_buf = Vec::new();
            tbl.for_each_raw_row(exec.cancel, |keys, payload| {
                encode_join_partition_record(keys, payload, &mut rec_buf)?;
                parts.write_record(partition_hash(keys, seed), &rec_buf)
            })?;
            parts
        };
        build_parts.finish_writers()?;

        let mut probe_parts = if let Some(pp) = probe_spiller {
            pp
        } else {
            let mut parts =
                HashPartitions::new("mors-exec-join-p", PARTITIONS)?.with_budget(exec.budget);
            let key_helper = CompactHashTable::new(
                &self.layout,
                &self.build_projected,
                exec.budget,
                ahash::RandomState::new(),
            )?;
            let mut key_buf = Vec::new();
            let mut rec_buf = Vec::new();
            for probe_chunk in buffered_probe {
                if probe_chunk.selected().len() == 0 {
                    continue;
                }
                self.partition_probe_chunk(
                    &probe_chunk,
                    &key_helper,
                    &mut key_buf,
                    &mut rec_buf,
                    seed,
                    Some(&build_parts),
                    exec,
                    &mut parts,
                    &mut unmatched_gather,
                    sink,
                )?;
            }
            parts
        };
        probe_parts.finish_writers()?;

        exec.stats.spill_partitions.fetch_add(
            (build_parts.non_empty_partitions() + probe_parts.non_empty_partitions()) as u64,
            AtomicOrdering::Relaxed,
        );
        exec.stats.spill_bytes.fetch_add(
            (build_parts.total_bytes() + probe_parts.total_bytes()) as u64,
            AtomicOrdering::Relaxed,
        );

        for p in 0..PARTITIONS {
            check_cancel(exec.cancel)?;
            if build_parts.partition_rows(p) > 0 && probe_parts.partition_rows(p) > 0 {
                let build_reader = build_parts
                    .open_partition(p)?
                    .ok_or_else(|| bad("missing spilled build partition"))?;
                let probe_reader = probe_parts
                    .open_partition(p)?
                    .ok_or_else(|| bad("missing spilled probe partition"))?;
                self.execute_spilled_partition(
                    build_reader,
                    probe_reader,
                    &self.probe_schema,
                    0,
                    seed.wrapping_add(1),
                    exec,
                    &mut gather,
                    &mut scratch,
                    &mut unmatched_gather,
                    sink,
                )?;
            } else if probe_parts.partition_rows(p) > 0 && self.join_type.emits_unmatched() {
                let probe_reader = probe_parts
                    .open_partition(p)?
                    .ok_or_else(|| bad("missing spilled probe partition"))?;
                self.emit_unmatched_partition(probe_reader, exec, &mut unmatched_gather, sink)?;
            } else if build_parts.partition_rows(p) > 0 && self.join_type.emits_unmatched_build() {
                let build_reader = build_parts
                    .open_partition(p)?
                    .ok_or_else(|| bad("missing spilled build partition"))?;
                self.emit_unmatched_build_partition(
                    build_reader,
                    exec,
                    &mut unmatched_gather,
                    sink,
                )?;
            }
            build_parts.remove_partition(p);
            probe_parts.remove_partition(p);
        }
        gather.flush(exec.cancel, &mut |chunk| {
            if self.join_type == JoinType::Inner {
                super::filter_join_chunk(self.residual.as_ref(), chunk, &mut scratch, exec, sink)
            } else {
                sink(chunk)
            }
        })?;
        unmatched_gather.flush(exec.cancel, sink)
    }

    #[allow(clippy::too_many_arguments)]
    fn ingest_build_chunk(
        &self,
        chunk: &DataChunk,
        dedup_build: bool,
        probe_spiller: Option<&HashPartitions>,
        table: &mut Option<CompactHashTable<'_>>,
        build_spiller: &mut Option<HashPartitions>,
        build_rows: &mut usize,
        key_buf: &mut Vec<u8>,
        payload_buf: &mut Vec<u8>,
        rec_buf: &mut Vec<u8>,
        threshold: usize,
        seed: u64,
        exec: &ExecContext<'_, '_, '_>,
        unmatched_gather: &mut ChunkGather<'_>,
        sink: &mut dyn FnMut(DataChunk) -> Result<()>,
    ) -> Result<()> {
        #[cfg(all(test, target_os = "linux"))]
        let _phase = crate::c08_multilane_audit_tests::phases::enter("build");
        let count = chunk.selected().len();
        if let Some(spiller) = build_spiller {
            let helper = CompactHashTable::new(
                &self.layout,
                &self.build_projected,
                exec.budget,
                ahash::RandomState::new(),
            )?;
            for row in 0..count {
                check_cancel(exec.cancel)?;
                if helper.encode_chunk_row(chunk, row, key_buf, payload_buf)? {
                    let p = partition_hash(key_buf, seed);
                    if probe_spiller.is_some_and(|pp| pp.partition_rows(p) == 0) {
                        if self.join_type.emits_unmatched_build() {
                            self.emit_unmatched_build_chunk_row(
                                chunk,
                                row,
                                exec.cancel,
                                unmatched_gather,
                                sink,
                            )?;
                        }
                        continue;
                    }
                    encode_join_partition_record(key_buf, payload_buf, rec_buf)?;
                    spiller.write_record(p, rec_buf)?;
                    *build_rows += 1;
                } else if self.join_type.emits_unmatched_build() {
                    self.emit_unmatched_build_chunk_row(
                        chunk,
                        row,
                        exec.cancel,
                        unmatched_gather,
                        sink,
                    )?;
                }
            }
            return Ok(());
        }

        let tbl = table.as_mut().unwrap();
        let needs_spill = join_needs_spill(tbl, threshold, exec.budget);
        if !needs_spill {
            let before_rows = tbl.rows();
            if self.join_type.emits_unmatched_build() {
                for row in 0..count {
                    check_cancel(exec.cancel)?;
                    if !tbl.encode_chunk_row(chunk, row, key_buf, payload_buf)? {
                        self.emit_unmatched_build_chunk_row(
                            chunk,
                            row,
                            exec.cancel,
                            unmatched_gather,
                            sink,
                        )?;
                    }
                }
            }
            if dedup_build {
                tbl.build_dedup(chunk, exec.cancel)?;
            } else {
                tbl.build(chunk, exec.cancel)?;
            }
            *build_rows += tbl.rows() - before_rows;
            if join_needs_spill(tbl, threshold, exec.budget) {
                let mut parts =
                    HashPartitions::new("mors-exec-join-b", PARTITIONS)?.with_budget(exec.budget);
                tbl.for_each_raw_row(exec.cancel, |keys, payload| {
                    encode_join_partition_record(keys, payload, rec_buf)?;
                    parts.write_record(partition_hash(keys, seed), rec_buf)
                })?;
                table.take();
                *build_spiller = Some(parts);
            }
            return Ok(());
        }

        let mut parts =
            HashPartitions::new("mors-exec-join-b", PARTITIONS)?.with_budget(exec.budget);
        tbl.for_each_raw_row(exec.cancel, |keys, payload| {
            encode_join_partition_record(keys, payload, rec_buf)?;
            parts.write_record(partition_hash(keys, seed), rec_buf)
        })?;
        let helper = CompactHashTable::new(
            &self.layout,
            &self.build_projected,
            exec.budget,
            ahash::RandomState::new(),
        )?;
        for row in 0..count {
            check_cancel(exec.cancel)?;
            if helper.encode_chunk_row(chunk, row, key_buf, payload_buf)? {
                let p = partition_hash(key_buf, seed);
                if probe_spiller.is_some_and(|pp| pp.partition_rows(p) == 0) {
                    if self.join_type.emits_unmatched_build() {
                        self.emit_unmatched_build_chunk_row(
                            chunk,
                            row,
                            exec.cancel,
                            unmatched_gather,
                            sink,
                        )?;
                    }
                    continue;
                }
                encode_join_partition_record(key_buf, payload_buf, rec_buf)?;
                parts.write_record(p, rec_buf)?;
                *build_rows += 1;
            } else if self.join_type.emits_unmatched_build() {
                self.emit_unmatched_build_chunk_row(
                    chunk,
                    row,
                    exec.cancel,
                    unmatched_gather,
                    sink,
                )?;
            }
        }
        table.take();
        *build_spiller = Some(parts);
        Ok(())
    }

    pub(super) fn execute(
        &self,
        exec: &ExecContext<'_, '_, '_>,
        sink: &mut dyn FnMut(DataChunk) -> Result<()>,
    ) -> Result<()> {
        let hash = ahash::RandomState::new();
        let mut table = Some(CompactHashTable::new(
            &self.layout,
            &self.build_projected,
            exec.budget,
            hash,
        )?);
        let mut build_spiller: Option<HashPartitions> = None;
        let dedup_build = self.join_type.is_semi_or_anti() && self.residual.is_none();
        let collect_rf = self.join_type == JoinType::Inner && !self.runtime_targets.is_empty();
        let mut rf_builders: Vec<RuntimeFilterBuilder> = if collect_rf {
            self.runtime_targets
                .iter()
                .map(|_| RuntimeFilterBuilder::new())
                .collect()
        } else {
            Vec::new()
        };
        let mut key_buf = Vec::new();
        let mut payload_buf = Vec::new();
        let mut rec_buf = Vec::new();
        let threshold = join_spill_threshold(exec.budget);
        let seed = 0x517c_c1b7_2722_0a95u64;

        let collect_probe_rf = self.probe_runtime_targets.iter().any(Option::is_some);
        if collect_probe_rf {
            let mut probe_rf_builders: Vec<RuntimeFilterBuilder> = self
                .probe_runtime_targets
                .iter()
                .map(|_| RuntimeFilterBuilder::new())
                .collect();
            let mut buffered_probe: Vec<DataChunk> = Vec::new();
            let mut probe_bytes = 0usize;
            let mut buffered_rows = 0usize;
            let mut spilled_probe_rows = 0usize;
            let mut probe_spiller: Option<HashPartitions> = None;
            let key_helper = CompactHashTable::new(
                &self.layout,
                &self.build_projected,
                exec.budget,
                ahash::RandomState::new(),
            )?;
            let mut pre_unmatched = ChunkGather::new(self.output_schema.clone(), exec.budget);
            let probe_exec = exec.without_limit_stop();
            self.probe.execute(&probe_exec, &mut |probe_chunk| {
                let count = probe_chunk.selected().len();
                if count == 0 {
                    return Ok(());
                }
                self.collect_rf_from_chunk(
                    &probe_chunk,
                    false,
                    &self.probe_runtime_targets,
                    &mut probe_rf_builders,
                    exec.cancel,
                )?;
                if let Some(spiller) = &mut probe_spiller {
                    spilled_probe_rows += self.partition_probe_chunk(
                        &probe_chunk,
                        &key_helper,
                        &mut key_buf,
                        &mut rec_buf,
                        seed,
                        None,
                        exec,
                        spiller,
                        &mut pre_unmatched,
                        sink,
                    )?;
                    return Ok(());
                }
                probe_bytes += count * self.probe_schema.fields.len().max(1) * 32;
                buffered_rows += count;
                buffered_probe.push(probe_chunk);
                if probe_bytes > threshold {
                    let mut parts = HashPartitions::new("mors-exec-join-p", PARTITIONS)?
                        .with_budget(exec.budget);
                    for chunk in buffered_probe.drain(..) {
                        spilled_probe_rows += self.partition_probe_chunk(
                            &chunk,
                            &key_helper,
                            &mut key_buf,
                            &mut rec_buf,
                            seed,
                            None,
                            exec,
                            &mut parts,
                            &mut pre_unmatched,
                            sink,
                        )?;
                    }
                    probe_spiller = Some(parts);
                }
                Ok(())
            })?;

            Self::publish_targets(
                &self.probe_runtime_targets,
                probe_rf_builders,
                exec.runtime_filters,
                exec.stats,
            );
            if buffered_rows == 0 || (probe_spiller.is_some() && spilled_probe_rows == 0) {
                return pre_unmatched.flush(exec.cancel, sink);
            }
            pre_unmatched.flush(exec.cancel, sink)?;

            let build_exec = exec.without_limit_stop();
            let mut build_rows = 0usize;
            let mut dummy_unmatched = ChunkGather::new(self.output_schema.clone(), exec.budget);
            #[cfg(test)]
            TEST_HASH_JOIN_BUILD_HOOK.with(|hook| {
                if let Some(hook) = hook.borrow().as_ref() {
                    hook();
                }
            });
            self.build.execute(&build_exec, &mut |chunk| {
                self.ingest_build_chunk(
                    &chunk,
                    dedup_build,
                    probe_spiller.as_ref(),
                    &mut table,
                    &mut build_spiller,
                    &mut build_rows,
                    &mut key_buf,
                    &mut payload_buf,
                    &mut rec_buf,
                    threshold,
                    seed,
                    exec,
                    &mut dummy_unmatched,
                    sink,
                )
            })?;
            dummy_unmatched.flush(exec.cancel, sink)?;

            return self.finish_join_with_probe(
                table,
                build_spiller,
                build_rows,
                buffered_probe,
                probe_spiller,
                seed,
                exec,
                sink,
            );
        }

        let mut scratch = ExprScratch::new(exec.budget)
            .with_division_by_zero(exec.eval_env.division_by_zero_is_error);
        let mut gather = ChunkGather::new(self.output_schema.clone(), exec.budget);
        let mut unmatched_gather = ChunkGather::new(self.output_schema.clone(), exec.budget);

        let build_exec = exec.without_limit_stop();
        let mut build_rows = 0usize;
        #[cfg(test)]
        TEST_HASH_JOIN_BUILD_HOOK.with(|hook| {
            if let Some(hook) = hook.borrow().as_ref() {
                hook();
            }
        });
        self.build.execute(&build_exec, &mut |chunk| {
            if collect_rf {
                self.collect_rf_from_chunk(
                    &chunk,
                    true,
                    &self.runtime_targets,
                    &mut rf_builders,
                    exec.cancel,
                )?;
            }
            self.ingest_build_chunk(
                &chunk,
                dedup_build,
                None,
                &mut table,
                &mut build_spiller,
                &mut build_rows,
                &mut key_buf,
                &mut payload_buf,
                &mut rec_buf,
                threshold,
                seed,
                exec,
                &mut unmatched_gather,
                sink,
            )
        })?;

        if collect_rf {
            Self::publish_targets(
                &self.runtime_targets,
                rf_builders,
                exec.runtime_filters,
                exec.stats,
            );
        }
        if build_rows == 0 && self.join_type.drops_empty_build() {
            return unmatched_gather.flush(exec.cancel, sink);
        }

        if build_rows == 0 && self.join_type.emits_unmatched() {
            self.probe.execute(exec, &mut |probe_chunk| {
                for row in 0..probe_chunk.selected().len() {
                    check_cancel(exec.cancel)?;
                    self.emit_unmatched_row(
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

        if let Some(mut table) = table {
            Self::finish_memory(&mut table, exec)?;
            let mut build_matched = if self.join_type.emits_unmatched_build() {
                vec![false; table.rows()]
            } else {
                Vec::new()
            };
            let mut bm_opt = if self.join_type.emits_unmatched_build() {
                Some(build_matched.as_mut_slice())
            } else {
                None
            };
            self.probe.execute(exec, &mut |probe_chunk| {
                self.probe_chunk_into(
                    &table,
                    &probe_chunk,
                    bm_opt.as_deref_mut(),
                    exec,
                    &mut gather,
                    &mut scratch,
                    &mut unmatched_gather,
                    sink,
                )
            })?;
            gather.flush(exec.cancel, &mut |chunk| {
                if self.join_type == JoinType::Inner {
                    super::filter_join_chunk(
                        self.residual.as_ref(),
                        chunk,
                        &mut scratch,
                        exec,
                        sink,
                    )
                } else {
                    sink(chunk)
                }
            })?;
            if self.join_type.emits_unmatched_build() {
                table.for_each_unmatched_build(&build_matched, exec.cancel, |m| {
                    self.emit_unmatched_build_match(&m, exec.cancel, &mut unmatched_gather, sink)
                })?;
            }
            drop(table);
            return unmatched_gather.flush(exec.cancel, sink);
        }

        let mut build_parts =
            build_spiller.ok_or_else(|| bad("missing spilled build partitions"))?;
        build_parts.finish_writers()?;
        let mut probe_parts =
            HashPartitions::new("mors-exec-join-p", PARTITIONS)?.with_budget(exec.budget);
        let mut saw_probe_rows = false;
        let key_helper = CompactHashTable::new(
            &self.layout,
            &self.build_projected,
            exec.budget,
            ahash::RandomState::new(),
        )?;
        self.probe.execute(exec, &mut |probe_chunk| {
            let count = probe_chunk.selected().len();
            if count == 0 {
                return Ok(());
            }
            saw_probe_rows = true;
            self.partition_probe_chunk(
                &probe_chunk,
                &key_helper,
                &mut key_buf,
                &mut rec_buf,
                seed,
                Some(&build_parts),
                exec,
                &mut probe_parts,
                &mut unmatched_gather,
                sink,
            )?;
            Ok(())
        })?;
        probe_parts.finish_writers()?;

        exec.stats.spill_partitions.fetch_add(
            (build_parts.non_empty_partitions() + probe_parts.non_empty_partitions()) as u64,
            AtomicOrdering::Relaxed,
        );
        exec.stats.spill_bytes.fetch_add(
            (build_parts.total_bytes() + probe_parts.total_bytes()) as u64,
            AtomicOrdering::Relaxed,
        );

        if !saw_probe_rows {
            if self.join_type.emits_unmatched_build() {
                for p in 0..PARTITIONS {
                    check_cancel(exec.cancel)?;
                    if build_parts.partition_rows(p) > 0 {
                        let build_reader = build_parts
                            .open_partition(p)?
                            .ok_or_else(|| bad("missing spilled build partition"))?;
                        self.emit_unmatched_build_partition(
                            build_reader,
                            exec,
                            &mut unmatched_gather,
                            sink,
                        )?;
                    }
                    build_parts.remove_partition(p);
                    probe_parts.remove_partition(p);
                }
                return unmatched_gather.flush(exec.cancel, sink);
            }
            return unmatched_gather.flush(exec.cancel, sink);
        }
        for p in 0..PARTITIONS {
            check_cancel(exec.cancel)?;
            if build_parts.partition_rows(p) > 0 && probe_parts.partition_rows(p) > 0 {
                let build_reader = build_parts
                    .open_partition(p)?
                    .ok_or_else(|| bad("missing spilled build partition"))?;
                let probe_reader = probe_parts
                    .open_partition(p)?
                    .ok_or_else(|| bad("missing spilled probe partition"))?;
                self.execute_spilled_partition(
                    build_reader,
                    probe_reader,
                    &self.probe_schema,
                    0,
                    seed.wrapping_add(1),
                    exec,
                    &mut gather,
                    &mut scratch,
                    &mut unmatched_gather,
                    sink,
                )?;
            } else if build_parts.partition_rows(p) > 0 && self.join_type.emits_unmatched_build() {
                let build_reader = build_parts
                    .open_partition(p)?
                    .ok_or_else(|| bad("missing spilled build partition"))?;
                self.emit_unmatched_build_partition(
                    build_reader,
                    exec,
                    &mut unmatched_gather,
                    sink,
                )?;
            }
            build_parts.remove_partition(p);
            probe_parts.remove_partition(p);
        }
        gather.flush(exec.cancel, &mut |chunk| {
            if self.join_type == JoinType::Inner {
                super::filter_join_chunk(self.residual.as_ref(), chunk, &mut scratch, exec, sink)
            } else {
                sink(chunk)
            }
        })?;
        unmatched_gather.flush(exec.cancel, sink)
    }

    #[allow(clippy::too_many_arguments)]
    fn execute_spilled_partition(
        &self,
        mut build_reader: std::io::BufReader<std::fs::File>,
        mut probe_reader: std::io::BufReader<std::fs::File>,
        probe_schema: &Schema,
        depth: usize,
        seed: u64,
        exec: &ExecContext<'_, '_, '_>,
        gather: &mut ChunkGather<'_>,
        scratch: &mut ExprScratch,
        unmatched_gather: &mut ChunkGather<'_>,
        sink: &mut dyn FnMut(DataChunk) -> Result<()>,
    ) -> Result<()> {
        #[cfg(all(test, target_os = "linux"))]
        let _phase = crate::c08_multilane_audit_tests::phases::enter("spill");
        #[cfg(test)]
        if crate::c08_multilane_audit_tests::CANCEL_SPILL.replace(false) {
            assert!(crate::execute::spill_used_bytes() > 0);
            exec.cancel.store(true, AtomicOrdering::Release);
        }
        let mut table = Some(CompactHashTable::new(
            &self.layout,
            &self.build_projected,
            exec.budget,
            ahash::RandomState::new(),
        )?);
        let mut sub_build: Option<HashPartitions> = None;
        let mut rec = Vec::new();
        let threshold = join_spill_threshold(exec.budget);
        let dedup_build = self.join_type.is_semi_or_anti() && self.residual.is_none();

        while read_record(&mut build_reader, &mut rec)? {
            check_cancel(exec.cancel)?;
            if rec.len() < 8 {
                return Err(bad("corrupt join spill record"));
            }
            let klen = u32::from_le_bytes(rec[..4].try_into().unwrap()) as usize;
            let key_end = 4 + klen;
            if rec.len() < key_end + 4 {
                return Err(bad("corrupt join spill record"));
            }
            let keys = &rec[4..key_end];
            let plen = u32::from_le_bytes(rec[key_end..key_end + 4].try_into().unwrap()) as usize;
            let payload_end = key_end + 4 + plen;
            let payload = &rec[key_end + 4..payload_end];

            if let Some(parts) = &mut sub_build {
                let p = partition_hash(keys, seed);
                parts.write_record(p, &rec)?;
                continue;
            }
            let tbl = table
                .as_mut()
                .ok_or_else(|| bad("missing hash join build table"))?;
            if depth < MAX_SPILL_DEPTH && join_needs_spill(tbl, threshold, exec.budget) {
                let mut parts =
                    HashPartitions::new("mors-exec-join-rb", PARTITIONS)?.with_budget(exec.budget);
                let mut tmp = Vec::new();
                tbl.for_each_raw_row(exec.cancel, |k, pl| {
                    encode_join_partition_record(k, pl, &mut tmp)?;
                    parts.write_record(partition_hash(k, seed), &tmp)
                })?;
                table.take();
                let p = partition_hash(keys, seed);
                parts.write_record(p, &rec)?;
                sub_build = Some(parts);
            } else if dedup_build {
                tbl.insert_raw_row_dedup(keys, payload, exec.cancel)?;
            } else {
                tbl.insert_raw_row(keys, payload, exec.cancel)?;
            }
        }
        drop(build_reader);

        if let Some(mut sub_b) = sub_build {
            sub_b.finish_writers()?;
            let mut sub_p =
                HashPartitions::new("mors-exec-join-rp", PARTITIONS)?.with_budget(exec.budget);
            let cols = probe_schema.fields.len();
            let mut single_gather = ChunkGather::new(probe_schema.clone(), exec.budget);
            let helper = CompactHashTable::new(
                &self.layout,
                &self.build_projected,
                exec.budget,
                ahash::RandomState::new(),
            )?;
            let mut key_buf = Vec::new();
            let mut raw_rows: Vec<Vec<u8>> = Vec::with_capacity(CHUNK_ROWS);
            while read_record(&mut probe_reader, &mut rec)? {
                check_cancel(exec.cancel)?;
                let mut cur = spill::Cursor::new(&rec);
                single_gather.ensure_batch()?;
                let batch = &mut single_gather.batch.as_mut().unwrap().0;
                cur.push_to_batch(batch, cols)?;
                raw_rows.push(rec.clone());
                if batch.rows() == CHUNK_ROWS {
                    let (b, t) = single_gather.batch.take().unwrap();
                    let chunk = DataChunk::from_batch(b, t)?;
                    for (r, raw) in raw_rows.drain(..).enumerate() {
                        if helper.encode_probe_keys(&chunk, r, &mut key_buf)? {
                            let p = partition_hash(&key_buf, seed);
                            if sub_b.partition_rows(p) > 0 {
                                sub_p.write_record(p, &raw)?;
                            } else if self.join_type.emits_unmatched() {
                                self.emit_unmatched_row(
                                    &chunk,
                                    r,
                                    exec.cancel,
                                    unmatched_gather,
                                    sink,
                                )?;
                            }
                        } else if self.join_type.emits_unmatched() {
                            self.emit_unmatched_row(
                                &chunk,
                                r,
                                exec.cancel,
                                unmatched_gather,
                                sink,
                            )?;
                        }
                    }
                }
            }
            if let Some((b, t)) = single_gather.batch.take()
                && b.rows() > 0
            {
                let chunk = DataChunk::from_batch(b, t)?;
                for (r, raw) in raw_rows.drain(..).enumerate() {
                    if helper.encode_probe_keys(&chunk, r, &mut key_buf)? {
                        let p = partition_hash(&key_buf, seed);
                        if sub_b.partition_rows(p) > 0 {
                            sub_p.write_record(p, &raw)?;
                        } else if self.join_type.emits_unmatched() {
                            self.emit_unmatched_row(
                                &chunk,
                                r,
                                exec.cancel,
                                unmatched_gather,
                                sink,
                            )?;
                        }
                    } else if self.join_type.emits_unmatched() {
                        self.emit_unmatched_row(&chunk, r, exec.cancel, unmatched_gather, sink)?;
                    }
                }
            }
            drop(probe_reader);
            sub_p.finish_writers()?;
            exec.stats.spill_partitions.fetch_add(
                (sub_b.non_empty_partitions() + sub_p.non_empty_partitions()) as u64,
                AtomicOrdering::Relaxed,
            );
            exec.stats.spill_bytes.fetch_add(
                (sub_b.total_bytes() + sub_p.total_bytes()) as u64,
                AtomicOrdering::Relaxed,
            );
            for p in 0..PARTITIONS {
                if sub_b.partition_rows(p) > 0 && sub_p.partition_rows(p) > 0 {
                    let br = sub_b
                        .open_partition(p)?
                        .ok_or_else(|| bad("missing spilled build sub-partition"))?;
                    let pr = sub_p
                        .open_partition(p)?
                        .ok_or_else(|| bad("missing spilled probe sub-partition"))?;
                    self.execute_spilled_partition(
                        br,
                        pr,
                        probe_schema,
                        depth + 1,
                        seed.wrapping_add(1),
                        exec,
                        gather,
                        scratch,
                        unmatched_gather,
                        sink,
                    )?;
                } else if sub_b.partition_rows(p) > 0 && self.join_type.emits_unmatched_build() {
                    let br = sub_b
                        .open_partition(p)?
                        .ok_or_else(|| bad("missing spilled build sub-partition"))?;
                    self.emit_unmatched_build_partition(br, exec, unmatched_gather, sink)?;
                }
                sub_b.remove_partition(p);
                sub_p.remove_partition(p);
            }
            return Ok(());
        }

        let mut table = table.ok_or_else(|| bad("missing hash join build table"))?;
        if table.rows() == 0 && self.join_type.drops_empty_build() {
            return Ok(());
        }
        table.finish_build(exec.cancel, None)?;
        let mut build_matched = if self.join_type.emits_unmatched_build() {
            vec![false; table.rows()]
        } else {
            Vec::new()
        };
        let mut bm_opt = if self.join_type.emits_unmatched_build() {
            Some(build_matched.as_mut_slice())
        } else {
            None
        };
        let cols = probe_schema.fields.len();
        let mut batch_holder = Some((
            DataBatch::new_empty(probe_schema, None)?,
            exec.budget.reserve(DataBatch::scan_allocation_bound(
                probe_schema,
                cols,
                CHUNK_ROWS,
                0,
            )?)?,
        ));
        while read_record(&mut probe_reader, &mut rec)? {
            check_cancel(exec.cancel)?;
            if batch_holder.is_none() {
                let ticket = exec.budget.reserve(DataBatch::scan_allocation_bound(
                    probe_schema,
                    cols,
                    CHUNK_ROWS,
                    0,
                )?)?;
                batch_holder = Some((DataBatch::new_empty(probe_schema, None)?, ticket));
            }
            let (batch, _) = batch_holder.as_mut().unwrap();
            let mut cur = spill::Cursor::new(&rec);
            cur.push_to_batch(batch, cols)?;
            if batch.rows() == CHUNK_ROWS {
                let (b, t) = batch_holder.take().unwrap();
                let probe_chunk = DataChunk::from_batch(b, t)?;
                self.probe_chunk_into(
                    &table,
                    &probe_chunk,
                    bm_opt.as_deref_mut(),
                    exec,
                    gather,
                    scratch,
                    unmatched_gather,
                    sink,
                )?;
            }
        }
        if let Some((b, t)) = batch_holder.take()
            && b.rows() > 0
        {
            let probe_chunk = DataChunk::from_batch(b, t)?;
            self.probe_chunk_into(
                &table,
                &probe_chunk,
                bm_opt,
                exec,
                gather,
                scratch,
                unmatched_gather,
                sink,
            )?;
        }
        if self.join_type.emits_unmatched_build() {
            table.for_each_unmatched_build(&build_matched, exec.cancel, |m| {
                self.emit_unmatched_build_match(&m, exec.cancel, unmatched_gather, sink)
            })?;
        }
        Ok(())
    }
}

pub(in crate::execute) fn filter_join_chunk(
    residual: Option<&BoundPredicate>,
    chunk: DataChunk,
    scratch: &mut ExprScratch,
    exec: &ExecContext<'_, '_, '_>,
    sink: &mut dyn FnMut(DataChunk) -> Result<()>,
) -> Result<()> {
    #[cfg(all(test, target_os = "linux"))]
    let _phase = crate::c08_multilane_audit_tests::phases::enter("join_merge");
    if let Some(residual) = residual {
        let selected = residual.select_with_env(&chunk, scratch, &exec.eval_env, exec.cancel)?;
        if selected.len() == 0 {
            return Ok(());
        }
        let mut filtered = chunk;
        filtered.select(selected)?;
        sink(filtered)
    } else {
        sink(chunk)
    }
}
