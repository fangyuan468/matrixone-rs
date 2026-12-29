//! Block nested-loop join, including spill and unmatched outer rows.
use super::{
    CHUNK_ROWS, ChunkGather, ExecContext, JoinOutputSlot, JoinType, PhysicalOp, is_limit_stopped,
    join_spill_threshold,
};
use crate::batch::{BatchValue, DataChunk, SlotId, lease::Reservation};
use crate::execute::expression::{BoundPredicate, ExprScratch};
use crate::types::{Error, Result, Schema, bad, check_cancel};
use std::sync::atomic::AtomicBool;

pub(in crate::execute) struct NestedLoopJoinOp {
    pub(in crate::execute) join_type: JoinType,
    pub(in crate::execute) build: Box<PhysicalOp>,
    pub(in crate::execute) probe: Box<PhysicalOp>,
    pub(in crate::execute) build_projected: Vec<SlotId>,
    pub(in crate::execute) build_schema: Schema,
    pub(in crate::execute) probe_schema: Schema,
    pub(in crate::execute) output_sources: Vec<JoinOutputSlot>,
    pub(in crate::execute) output_schema: Schema,
    pub(in crate::execute) condition: Option<BoundPredicate>,
    pub(in crate::execute) condition_sources: Vec<JoinOutputSlot>,
    pub(in crate::execute) condition_schema: Option<Schema>,
}

impl NestedLoopJoinOp {
    fn emit_unmatched_probe(
        &self,
        probe_chunk: &DataChunk,
        row: usize,
        cancel: &AtomicBool,
        gather: &mut ChunkGather<'_>,
        sink: &mut dyn FnMut(DataChunk) -> Result<()>,
    ) -> Result<()> {
        gather.push_row_with(cancel, sink, |batch, charge| {
            for (col, source) in self.output_sources.iter().enumerate() {
                let value = match *source {
                    JoinOutputSlot::Probe(slot) => probe_chunk.value(SlotId(slot as u16), row)?,
                    JoinOutputSlot::Build(_) => BatchValue::Null,
                };
                charge(value.payload_bytes())?;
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
        gather: &mut ChunkGather<'_>,
        sink: &mut dyn FnMut(DataChunk) -> Result<()>,
    ) -> Result<()> {
        gather.push_row_with(cancel, sink, |batch, charge| {
            for (col, source) in self.output_sources.iter().enumerate() {
                let value = match *source {
                    JoinOutputSlot::Probe(_) => BatchValue::Null,
                    JoinOutputSlot::Build(idx) => {
                        build_chunk.value(self.build_projected[idx], row)?
                    }
                };
                charge(value.payload_bytes())?;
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
        sources: &[JoinOutputSlot],
        cancel: &AtomicBool,
        gather: &mut ChunkGather<'_>,
        sink: &mut dyn FnMut(DataChunk) -> Result<()>,
    ) -> Result<()> {
        gather.push_row_with(cancel, sink, |batch, charge| {
            for (col, source) in sources.iter().enumerate() {
                let value = match *source {
                    JoinOutputSlot::Probe(slot) => {
                        probe_chunk.value(SlotId(slot as u16), probe_row)?
                    }
                    JoinOutputSlot::Build(idx) => {
                        build_chunk.value(self.build_projected[idx], build_row)?
                    }
                };
                charge(value.payload_bytes())?;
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
        exec: &ExecContext<'_, '_, '_>,
        gather: &mut ChunkGather<'_>,
        scratch: &mut ExprScratch,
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
                if let Ok(value) = probe_chunk.value(SlotId(col as u16), 0) {
                    sample = sample.saturating_add(value.payload_bytes());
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
                    if let Ok(value) = bc.value(SlotId(col as u16), 0) {
                        sample = sample.saturating_add(value.payload_bytes());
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
            let mut eval_gather = ChunkGather::new(eval_schema.clone(), exec.budget);
            let mut pending_pairs: Vec<(usize, usize, usize)> = Vec::with_capacity(CHUNK_ROWS);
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
                            |batch, charge| {
                                for (col, source) in eval_sources.iter().enumerate() {
                                    let value = match *source {
                                        JoinOutputSlot::Probe(slot) => {
                                            probe_chunk.value(SlotId(slot as u16), p_row)?
                                        }
                                        JoinOutputSlot::Build(idx) => {
                                            b_chunk.value(self.build_projected[idx], b_row)?
                                        }
                                    };
                                    charge(value.payload_bytes())?;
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
        exec: &ExecContext<'_, '_, '_>,
        sink: &mut dyn FnMut(DataChunk) -> Result<()>,
    ) -> Result<()> {
        use crate::batch::DataBatch;
        use crate::execute::spill::{self, HashPartitions, read_record};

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
                let mut parts = HashPartitions::new("mors-exec-nlj-b", 1, exec.budget)?;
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
        let mut scratch = ExprScratch::new(exec.budget)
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
                    let mut parts = HashPartitions::new("mors-exec-nlj-p", 1, exec.budget)?;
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

        loop {
            check_cancel(exec.cancel)?;
            let mut block: Vec<DataChunk> = Vec::new();
            let mut block_bytes = 0usize;
            let mut batch_holder: Option<(DataBatch, Reservation)> = None;
            while block_bytes < block_limit
                && let Some(rec) = read_record(&mut build_reader)?
            {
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
                let mut cur = spill::Cursor::new(rec);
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
                while let Some(p_rec) = read_record(&mut pr)? {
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
                    let mut cur = spill::Cursor::new(p_rec);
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
                while let Some(p_rec) = read_record(&mut pr)? {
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
                    let mut cur = spill::Cursor::new(p_rec);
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
