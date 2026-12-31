use super::{ExecContext, ExecutionStats, KeyRangeBloom, is_limit_stopped, row_cell_payload};
use crate::batch::lease::Budget;
use crate::batch::{BatchValue, DataBatch, DataChunk, SelectionVector, SlotId};
use crate::execute::scheduler::Coordinator;
use crate::lock_order::{LockLevel, OrderedMutex};
use crate::query::ParallelPredicate;
use crate::storage::View;
use crate::storage::column_engine_read::{
    ColdScanBlock, ColumnMask, Morsel, PruneOp, ScanSource, ScanSpec,
};
use crate::types::{Cell, Error, Kind, Result, Schema, bad, check_cancel};
use std::cell::RefCell;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering as AtomicOrdering};
use std::sync::mpsc::{SyncSender, TryRecvError, sync_channel};

use crate::execute::plan::ScanLookup;

pub(in crate::execute) struct ScanOp {
    pub(in crate::execute) scan_id: usize,
    pub(in crate::execute) table: String,
    pub(in crate::execute) schema: Schema,
    pub(in crate::execute) early: ColumnMask,
    pub(in crate::execute) late: Option<ColumnMask>,
    pub(in crate::execute) predicate: Option<ParallelPredicate>,
    pub(in crate::execute) prune: Vec<(usize, PruneOp)>,
    pub(in crate::execute) output_sources: Vec<(bool, usize)>,
    pub(in crate::execute) lookup: Option<ScanLookup>,
    pub(in crate::execute) ivfflat_query:
        Option<(Box<sqlparser::ast::Query>, Option<crate::sql::RankMode>)>,
    pub(in crate::execute) fulltext_filter: Option<Box<sqlparser::ast::Expr>>,
    pub(in crate::execute) include_row_key: bool,
}

#[derive(Clone, Copy)]
struct MorselScanCtx<'a> {
    candidate_rows: Option<(&'a std::sync::atomic::AtomicUsize, usize)>,
    budget: &'a Budget,
    cancel: &'a AtomicBool,
    stats: &'a ExecutionStats,
}

impl MorselScanCtx<'_> {
    fn charge_candidates(self, rows: usize) -> Result<()> {
        if let Some((counter, limit)) = self.candidate_rows {
            crate::execute::subquery::charge_candidate_rows(counter, limit, rows)?;
        }
        Ok(())
    }
}

#[cfg(test)]
thread_local! {
    pub(super) static TEST_SCAN_COLUMNS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    pub(super) static TEST_SCAN_OUTPUT: RefCell<(bool,Vec<usize>)> = const { RefCell::new((false,Vec::new())) };
}

impl ScanOp {
    fn filter_chunk(
        &self,
        chunk: &mut DataChunk,
        rf_checks: &[(usize, bool, Arc<KeyRangeBloom>)],
        ctx: MorselScanCtx<'_>,
    ) -> Result<bool> {
        let count = chunk.selected().len();
        if count == 0 {
            return Ok(false);
        }
        if self.predicate.is_none() && rf_checks.is_empty() {
            return Ok(true);
        }
        check_cancel(ctx.cancel)?;
        let _ticket = ctx.budget.reserve(count * std::mem::size_of::<u32>())?;
        let mut rows = Vec::with_capacity(count);
        for row in 0..count {
            if let Some(predicate) = &self.predicate {
                let ok = predicate.matches_values(true, |column| {
                    chunk.value(
                        SlotId(column.try_into().map_err(|_| bad("invalid filter slot"))?),
                        row,
                    )
                })?;
                if !ok {
                    continue;
                }
            }
            let mut rf_ok = true;
            for (col, unsigned, bloom) in rf_checks {
                let val = chunk.value(SlotId(*col as u16), row)?;
                let matched = match (val, *unsigned) {
                    (BatchValue::Int(v), false) => bloom.may_contain(i128::from(v)),
                    (BatchValue::UInt(v), true) => bloom.may_contain(i128::from(v)),
                    (BatchValue::Null, _) => false,
                    _ => true,
                };
                if !matched {
                    ctx.stats
                        .rf_pruned_rows
                        .fetch_add(1, AtomicOrdering::Relaxed);
                    rf_ok = false;
                    break;
                }
            }
            if rf_ok {
                rows.push(u32::try_from(row).map_err(|_| bad("selection too large"))?);
            }
        }
        if rows.is_empty() {
            return Ok(false);
        }
        let selected = SelectionVector::from_indices(ctx.budget, &rows)?;
        chunk.select(selected)?;
        Ok(true)
    }

    fn needed_mask(&self) -> Vec<bool> {
        let early = self.early.as_slice();
        let late = self.late.as_ref().map(|m| m.as_slice());
        (0..self.schema.fields.len())
            .map(|i| {
                early.get(i).copied().unwrap_or(false)
                    || late.is_some_and(|l| l.get(i).copied().unwrap_or(false))
            })
            .collect()
    }

    fn flush_row_batch(
        &self,
        batch: DataBatch,
        counts: (usize, usize),
        rf_checks: &[(usize, bool, Arc<KeyRangeBloom>)],
        flat_sources: &[(bool, usize)],
        ctx: MorselScanCtx<'_>,
        sink: &mut dyn FnMut(DataChunk) -> Result<()>,
    ) -> Result<()> {
        let (selected_cols, payload_bytes) = counts;
        if batch.rows() == 0 {
            return Ok(());
        }
        let bound = DataBatch::scan_allocation_bound(
            &self.schema,
            selected_cols,
            batch.rows(),
            payload_bytes,
        )?;
        ctx.charge_candidates(batch.rows())?;
        let ticket = ctx.budget.reserve(bound)?;
        let mut chunk = DataChunk::from_batch(batch, ticket)?;
        if self.filter_chunk(&mut chunk, rf_checks, ctx)? {
            let projected = chunk.project_selected_from(None, flat_sources)?;
            sink(projected)?;
        }
        Ok(())
    }

    fn emit_row_stream(
        &self,
        exec: &ExecContext<'_, '_, '_>,
        needed_mask: &[bool],
        rf_checks: &[(usize, bool, Arc<KeyRangeBloom>)],
        ctx: MorselScanCtx<'_>,
        sink: &mut dyn FnMut(DataChunk) -> Result<()>,
        drive: impl FnOnce(&mut dyn FnMut(crate::types::Row) -> Result<bool>) -> Result<()>,
    ) -> Result<()> {
        let selected_cols = needed_mask.iter().filter(|&&v| v).count();
        let flush_rows = if exec.limit_stop.is_some() {
            1
        } else {
            crate::batch::BATCH_ROWS
        };
        let flat_sources: Vec<(bool, usize)> = self
            .output_sources
            .iter()
            .map(|&(_, col)| (false, col))
            .collect();
        let mut batch = DataBatch::new_empty(&self.schema, Some(needed_mask))?;
        let mut payload_bytes = 0usize;
        let mut flush_err: Option<Error> = None;

        drive(&mut |row| {
            check_cancel(ctx.cancel)?;
            if is_limit_stopped(exec) {
                return Ok(false);
            }
            if row.len() != self.schema.fields.len() {
                return Err(bad("scan row width mismatch"));
            }
            for (col, cell) in row.iter().enumerate() {
                if needed_mask[col] {
                    payload_bytes = payload_bytes.saturating_add(row_cell_payload(cell));
                    batch.push_projected_exec_value(col, cell)?;
                }
            }
            batch.finish_projected_row();
            if batch.rows() >= flush_rows {
                let full = std::mem::replace(
                    &mut batch,
                    DataBatch::new_empty(&self.schema, Some(needed_mask))?,
                );
                let bytes = std::mem::take(&mut payload_bytes);
                if let Err(err) = self.flush_row_batch(
                    full,
                    (selected_cols, bytes),
                    rf_checks,
                    &flat_sources,
                    ctx,
                    sink,
                ) {
                    flush_err = Some(err);
                    return Ok(false);
                }
            }
            Ok(!is_limit_stopped(exec))
        })?;

        if let Some(err) = flush_err {
            return Err(err);
        }
        if !is_limit_stopped(exec) {
            self.flush_row_batch(
                batch,
                (selected_cols, payload_bytes),
                rf_checks,
                &flat_sources,
                ctx,
                sink,
            )?;
        }
        Ok(())
    }

    fn emit_sorted_index_rows(
        &self,
        view: &View<'_>,
        mut candidates: crate::storage::LookupCandidates,
        exec: &ExecContext<'_, '_, '_>,
        rf_checks: &[(usize, bool, Arc<KeyRangeBloom>)],
        scan_ctx: MorselScanCtx<'_>,
        sink: &mut dyn FnMut(DataChunk) -> Result<()>,
    ) -> Result<()> {
        let rows = view.sorted_index_rows(
            &self.table,
            candidates.keys,
            exec.cancel,
            &mut candidates.memory,
        )?;
        self.emit_row_stream(
            exec,
            &self.needed_mask(),
            rf_checks,
            scan_ctx,
            sink,
            |emit| {
                for (_, row) in rows {
                    if !emit(row)? {
                        break;
                    }
                }
                Ok(())
            },
        )
    }

    fn scan_morsel(
        &self,
        source: &ScanSource<'_>,
        morsel: &Morsel<'_>,
        rf_checks: &[(usize, bool, Arc<KeyRangeBloom>)],
        ctx: MorselScanCtx<'_>,
        io: Option<&crate::rocks::ScanIo<'_>>,
    ) -> Result<Option<DataChunk>> {
        check_cancel(ctx.cancel)?;
        #[cfg(all(test, target_os = "linux"))]
        crate::c08_multilane_audit_tests::phases::delivery(
            morsel.cold_block_id(),
            morsel.physical_len(),
        );
        #[cfg(all(test, target_os = "linux"))]
        let _decode = crate::c08_multilane_audit_tests::phases::scan_phase("decode");
        let mut early = source.decode_with_io(morsel, &self.early, None, ctx.cancel, io)?;
        ctx.charge_candidates(early.chunk().selected().len())?;
        if !self.filter_chunk(early.chunk_mut(), rf_checks, ctx)? {
            return Ok(None);
        }

        let out = if let Some(late_mask) = &self.late {
            let late = source.decode_with_io(
                morsel,
                late_mask,
                Some(early.morsel_selection()),
                ctx.cancel,
                io,
            )?;
            let projected = early
                .chunk()
                .project_selected_from(Some(late.chunk()), &self.output_sources)?;
            drop(late);
            drop(early);
            projected
        } else {
            let projected = early
                .chunk()
                .project_selected_from(None, &self.output_sources)?;
            drop(early);
            projected
        };
        Ok(Some(out))
    }

    pub(super) fn execute(
        &self,
        exec: &ExecContext<'_, '_, '_>,
        sink: &mut dyn FnMut(DataChunk) -> Result<()>,
    ) -> Result<()> {
        #[cfg(test)]
        TEST_SCAN_OUTPUT.with(|trace| {
            TEST_SCAN_COLUMNS.set(TEST_SCAN_COLUMNS.get() + self.output_sources.len());
            trace.replace((
                self.predicate.is_some(),
                self.output_sources.iter().map(|s| s.1).collect(),
            ))
        });
        let active_filters = exec.runtime_filters.filters_for(self.scan_id);
        if active_filters.iter().any(|(_, _, rf)| rf.is_empty) {
            return Ok(());
        }

        let mut prune = self.prune.clone();
        let mut rf_checks = Vec::new();
        for (col, kind, filter) in &active_filters {
            filter.push_prune_ops(*col, kind, &mut prune);
            if *col < self.early.as_slice().len() && self.early.as_slice()[*col] {
                rf_checks.push((*col, *kind == Kind::Uint64, filter.clone()));
            }
        }
        let scan_ctx = MorselScanCtx {
            candidate_rows: exec.charge_candidate_scans.then(|| {
                (
                    exec.dependent_candidate_rows,
                    crate::execute::subquery::candidate_row_limit(),
                )
            }),
            budget: exec.budget,
            cancel: exec.cancel,
            stats: exec.stats,
        };

        if exec.view.virtual_system_table(&self.table)?.is_some() {
            let access = exec.system_tables.ok_or_else(|| {
                Error::unsupported("virtual system table scan requires engine sequences")
            })?;
            let rows =
                (access.virtual_rows)(exec.view, &self.table, access.sequences, exec.cancel)?
                    .ok_or_else(|| bad("virtual system table disappeared"))?;
            let needed = self.needed_mask();
            return self.emit_row_stream(exec, &needed, &rf_checks, scan_ctx, sink, |emit| {
                for (_, row) in rows {
                    if !emit(row)? {
                        break;
                    }
                }
                Ok(())
            });
        }

        let temp_view = exec.view.temporary(&self.table)?;
        let active_view = temp_view.as_ref().unwrap_or(exec.view);

        if active_view.is_snapshot_relation(&self.table) {
            let needed = self.needed_mask();
            return self.emit_row_stream(exec, &needed, &rf_checks, scan_ctx, sink, |emit| {
                active_view.for_each_row(&self.table, exec.cancel, None, None, &mut |(_, row)| {
                    emit(row)
                })
            });
        }

        if self.include_row_key {
            let trace = exec.eval_env.context.and_then(|context| context.lock_trace);
            let lock_source = trace
                .map(|trace| crate::query::lock_source(trace, active_view, &self.table))
                .transpose()?;
            let needed = self.needed_mask();
            let base_schema = Schema {
                fields: self.schema.fields[..self.schema.fields.len().saturating_sub(1)].to_vec(),
                ..self.schema.clone()
            };
            let lock_source = lock_source.map(|id| {
                let table = active_view.key(&self.table);
                let kinds = base_schema
                    .primary
                    .iter()
                    .map(|&i| base_schema.fields[i].kind.clone())
                    .collect::<Vec<_>>();
                (id, table, kinds)
            });
            let append_key = |row: &mut crate::types::Row, key: String| -> Result<()> {
                let key = match (trace, &lock_source) {
                    (Some(trace), Some((id, table, kinds))) => {
                        let sort_key = crate::storage::column_sort_key_for_row(
                            table,
                            &base_schema,
                            kinds,
                            &key,
                            row,
                        )?;
                        trace.key(*id, &sort_key)?
                    }
                    _ => key,
                };
                row.push(Cell::Text(key));
                Ok(())
            };
            return self.emit_row_stream(exec, &needed, &rf_checks, scan_ctx, sink, |emit| {
                if let Some(ScanLookup::PrimaryPrefix(values)) = &self.lookup {
                    active_view.for_each_primary_prefix(
                        &self.table,
                        &base_schema,
                        values,
                        exec.cancel,
                        None,
                        &mut |(key, mut row)| {
                            append_key(&mut row, key)?;
                            emit(row)
                        },
                    )
                } else if let Some(ScanLookup::SecondaryIndex { index, values, .. }) = &self.lookup
                {
                    let candidates = crate::storage::lookup_with_budget(
                        active_view,
                        &self.table,
                        &base_schema,
                        index,
                        values,
                        exec.cancel,
                        exec.budget,
                    )?;
                    let crate::storage::LookupCandidates { keys, memory } = candidates;
                    let _memory = memory;
                    active_view.for_each_row_by_key(
                        &self.table,
                        keys,
                        exec.cancel,
                        &mut |(key, mut row)| {
                            append_key(&mut row, key)?;
                            emit(row)
                        },
                    )
                } else {
                    active_view.for_each_row(
                        &self.table,
                        exec.cancel,
                        None,
                        None,
                        &mut |(key, mut row)| {
                            append_key(&mut row, key)?;
                            emit(row)
                        },
                    )
                }
            });
        }

        if let Some(filter) = &self.fulltext_filter
            && let Some(context) = exec.eval_env.context
            && let Some(keys) = crate::fulltext::postings::candidates(
                active_view,
                &self.table,
                &self.schema,
                filter,
                context,
                exec.cancel,
                &|predicate, schema, row, ctx| {
                    crate::expr::eval(predicate, Some(schema), row, ctx)
                        .and_then(crate::expr::truth)
                },
            )?
        {
            return self.emit_sorted_index_rows(
                active_view,
                crate::storage::LookupCandidates {
                    memory: exec.budget.reserve(
                        keys.iter().map(String::capacity).sum::<usize>()
                            + keys.capacity() * size_of::<String>(),
                    )?,
                    keys,
                },
                exec,
                &rf_checks,
                scan_ctx,
                sink,
            );
        }

        let dependent_lookup = exec
            .lookup
            .filter(|(scan, _)| *scan == self.scan_id)
            .map(|(_, lookup)| lookup);
        if let Some(lookup) = dependent_lookup.or(self.lookup.as_ref()) {
            let needed = self.needed_mask();
            return match lookup {
                ScanLookup::PrimaryPrefix(values) => {
                    #[cfg(test)]
                    crate::query::PRIMARY_PREFIX_LOOKUPS.with(|count| count.set(count.get() + 1));
                    self.emit_row_stream(exec, &needed, &rf_checks, scan_ctx, sink, |emit| {
                        active_view.for_each_primary_prefix_values(
                            &self.table,
                            &self.schema,
                            values,
                            exec.cancel,
                            Some(&needed),
                            &mut |row| {
                                #[cfg(test)]
                                if dependent_lookup.is_some() {
                                    crate::execute::subquery::TEST_PREFIX_ROWS
                                        .set(crate::execute::subquery::TEST_PREFIX_ROWS.get() + 1);
                                }
                                emit(row)
                            },
                        )
                    })
                }
                ScanLookup::SecondaryIndex {
                    index,
                    values,
                    sorted_int_pk,
                } => {
                    let candidates = crate::storage::lookup_with_budget(
                        active_view,
                        &self.table,
                        &self.schema,
                        index,
                        values,
                        exec.cancel,
                        exec.budget,
                    )?;
                    if *sorted_int_pk {
                        self.emit_sorted_index_rows(
                            active_view,
                            candidates,
                            exec,
                            &rf_checks,
                            scan_ctx,
                            sink,
                        )
                    } else {
                        let crate::storage::LookupCandidates { keys, memory } = candidates;
                        let _memory = memory;
                        self.emit_row_stream(exec, &needed, &rf_checks, scan_ctx, sink, |emit| {
                            active_view.for_each_row_by_key(
                                &self.table,
                                keys,
                                exec.cancel,
                                &mut |(_, row)| emit(row),
                            )
                        })
                    }
                }
            };
        }

        if let Some((query, rank)) = &self.ivfflat_query
            && let Some(context) = exec.eval_env.context
            && let Some(search) = crate::ivfflat::plan(
                query,
                *rank,
                &self.schema,
                active_view,
                &self.table,
                context,
                exec.cancel,
            )?
        {
            let needed = self.needed_mask();
            return self.emit_row_stream(exec, &needed, &rf_checks, scan_ctx, sink, |emit| {
                search.for_each_row(active_view, &self.table, exec.cancel, &mut |(_, row)| {
                    emit(row)
                })
            });
        }

        #[cfg(test)]
        let disable_pruning = crate::exec_guard::block_pruning_disabled();
        #[cfg(not(test))]
        let disable_pruning = false;
        let prune = if disable_pruning { Vec::new() } else { prune };
        if !active_view.is_committed_read() {
            let needed = self.needed_mask();
            return self.emit_row_stream(exec, &needed, &rf_checks, scan_ctx, sink, |emit| {
                active_view.scan_column_rows(&self.table, exec.cancel, Some(&needed), &prune, emit)
            });
        }

        let spec = ScanSpec {
            batch_rows: crate::batch::BATCH_ROWS,
            prune,
        };

        let outer_io =
            |read: &mut dyn FnMut() -> Result<()>| exec.coordinator.borrow_mut().without_cpu(read);

        exec.view.with_scan_with_io(
            &self.table,
            &spec,
            exec.budget,
            exec.cancel,
            Some(&outer_io),
            |source| {
                let limit_stop = exec.limit_stop;
                let shared_pages =
                    OrderedMutex::new(LockLevel::ColdScanCursor, source.cold_blocks());
                let next_shared_block =
                    |coord: &RefCell<&mut Coordinator<'_>>| -> Result<Option<ColdScanBlock>> {
                        loop {
                            check_cancel(scan_ctx.cancel)?;
                            if limit_stop.is_some_and(|s| s.load(AtomicOrdering::Relaxed)) {
                                return Ok(None);
                            }
                            let block = coord.borrow_mut().pause_with(|coordinator| {
                                let coordinator = RefCell::new(coordinator);
                                let fetch_io = |read: &mut dyn FnMut() -> Result<()>| {
                                    coordinator.borrow_mut().without_cpu(read)
                                };
                                let mut pages = shared_pages.lock().map_err(|_| {
                                    crate::types::storage("cold page cursor lock poisoned")
                                })?;
                                pages.next_scan_block(scan_ctx.budget, Some(&fetch_io))
                            })?;
                            let Some(block) = block else {
                                return Ok(None);
                            };
                            if !source.cold_block_may_match(&block.0) {
                                source.record_pruned_block();
                                continue;
                            }
                            return Ok(Some(block));
                        }
                    };

                #[cfg(all(test, target_os = "linux"))]
                let _cold = crate::c08_multilane_audit_tests::phases::scan_phase("cold");
                let scan_res = exec.coordinator.borrow_mut().with_worker_limit(
                    source.cold_block_count(),
                    |input: ColdScanInput, peer| {
                        let reader = source.cold_reader(scan_ctx.budget)?;
                        let peer = RefCell::new(peer);
                        let peer_io = |read: &mut dyn FnMut() -> Result<()>| {
                            peer.borrow_mut().without_cpu(read)
                        };
                        // LIMIT finishes a successful scan. Only cancellation and
                        // errors should interrupt CPU permit reacquisition on drain.
                        let finished = || {
                            input.stop.load(AtomicOrdering::Acquire)
                                || limit_stop.is_some_and(|s| s.load(AtomicOrdering::Acquire))
                        };
                        let mut counted_worker = false;
                        while let Some(block) = next_shared_block(&peer)? {
                            if finished() {
                                break;
                            }
                            if !counted_worker {
                                scan_ctx
                                    .stats
                                    .workers_used
                                    .fetch_add(1, AtomicOrdering::Relaxed);
                                counted_worker = true;
                            }
                            reader.scan_cold_block(
                                block,
                                scan_ctx.cancel,
                                Some(&peer_io),
                                |morsel, io| {
                                    if finished() {
                                        return Ok(false);
                                    }
                                    if let Some(chunk) =
                                        self.scan_morsel(&reader, morsel, &rf_checks, scan_ctx, io)?
                                    {
                                        return peer
                                            .borrow_mut()
                                            .pause(|| Ok(input.tx.send(chunk).is_ok()));
                                    }
                                    Ok(true)
                                },
                            )?;
                            if finished() {
                                break;
                            }
                        }
                        let metrics = reader.metrics();
                        scan_ctx
                            .stats
                            .zm_seen_blocks
                            .fetch_add(metrics.cold_blocks_seen, AtomicOrdering::Relaxed);
                        scan_ctx
                            .stats
                            .zm_pruned_blocks
                            .fetch_add(metrics.cold_blocks_pruned, AtomicOrdering::Relaxed);
                        scan_ctx
                            .stats
                            .compressed_bytes
                            .fetch_add(metrics.compressed_bytes, AtomicOrdering::Relaxed);
                        #[cfg(test)]
                        {
                            let rt = reader.test_read_trace();
                            let mut dst = scan_ctx.stats.test_trace.lock().unwrap();
                            dst.blocks.extend(rt.blocks);
                            dst.columns.extend(rt.columns);
                            dst.column_bytes = dst.column_bytes.saturating_add(rt.column_bytes);
                        }
                        Ok(())
                    },
                    |primary, worker| {
                        let primary = RefCell::new(primary);
                        let prim_io = |read: &mut dyn FnMut() -> Result<()>| {
                            primary.borrow_mut().without_cpu(read)
                        };
                        let Some(mut worker) = worker else {
                            return source.for_each_morsel_with_io(
                                scan_ctx.cancel,
                                Some(&prim_io),
                                |morsel, io| {
                                    if is_limit_stopped(exec) {
                                        return Ok(false);
                                    }
                                    if let Some(chunk) =
                                        self.scan_morsel(&source, morsel, &rf_checks, scan_ctx, io)?
                                    {
                                        sink(chunk)?;
                                    }
                                    Ok(!is_limit_stopped(exec))
                                },
                            );
                        };

                        let (tx, rx) = sync_channel(16);
                        let stop = worker.stop_signal();
                        let Some(first_worker_block) = next_shared_block(&primary)? else {
                            return source.scan_hot_rows(
                                scan_ctx.cancel,
                                Some(&prim_io),
                                |morsel, io| {
                                    if is_limit_stopped(exec) {
                                        return Ok(false);
                                    }
                                    if let Some(chunk) =
                                        self.scan_morsel(&source, morsel, &rf_checks, scan_ctx, io)?
                                    {
                                        sink(chunk)?;
                                    }
                                    Ok(!is_limit_stopped(exec))
                                },
                            );
                        };
                        // Keep one bounded task per worker. Each task owns its reader and takes
                        // the next block from the shared catalog cursor, while the coordinator
                        // scans the peeked block on its own permit.
                        let worker_count = worker.capacity();
                        scan_ctx
                            .stats
                            .workers_used
                            .fetch_max(1, AtomicOrdering::Relaxed);
                        for _ in 0..worker_count {
                            worker.submit(
                                ColdScanInput {
                                    tx: tx.clone(),
                                    stop: stop.clone(),
                                },
                                scan_ctx.cancel,
                            )?;
                        }
                        drop(tx);

                        let main_res: Result<()> = (|| {
                            let mut next_b = Some(first_worker_block);
                            while let Some(b0) = next_b {
                                source.scan_cold_block(
                                    b0,
                                    scan_ctx.cancel,
                                    Some(&prim_io),
                                    |morsel, io| {
                                        if is_limit_stopped(exec) {
                                            return Ok(false);
                                        }
                                        if let Some(chunk) = self.scan_morsel(
                                            &source, morsel, &rf_checks, scan_ctx, io,
                                        )? {
                                            sink(chunk)?;
                                        }
                                        Ok(!is_limit_stopped(exec))
                                    },
                                )?;
                                if is_limit_stopped(exec) {
                                    break;
                                }
                                let mut worker_done = false;
                                loop {
                                    match rx.try_recv() {
                                        Ok(chunk) => {
                                            sink(chunk)?;
                                            if is_limit_stopped(exec) {
                                                break;
                                            }
                                        }
                                        Err(TryRecvError::Empty) => break,
                                        Err(TryRecvError::Disconnected) => {
                                            worker_done = true;
                                            break;
                                        }
                                    }
                                }
                                if is_limit_stopped(exec) || worker_done {
                                    break;
                                }
                                next_b = next_shared_block(&primary)?;
                                if next_b.is_none() {
                                    while let Some(chunk) = primary.borrow_mut().receive(&rx)? {
                                        if is_limit_stopped(exec) {
                                            break;
                                        }
                                        sink(chunk)?;
                                    }
                                }
                            }
                            Ok(())
                        })();
                        if main_res.is_err() {
                            stop.store(true, AtomicOrdering::Release);
                        }
                        drop(rx);
                        let drain_res = (|| {
                            while worker.pending() {
                                worker.drain(&mut primary.borrow_mut())?;
                            }
                            Ok(())
                        })();
                        main_res?;
                        drain_res?;

                        if is_limit_stopped(exec) {
                            return Ok(());
                        }
                        source.scan_hot_rows(scan_ctx.cancel, Some(&prim_io), |morsel, io| {
                            if is_limit_stopped(exec) {
                                return Ok(false);
                            }
                            if let Some(chunk) =
                                self.scan_morsel(&source, morsel, &rf_checks, scan_ctx, io)?
                            {
                                sink(chunk)?;
                            }
                            Ok(!is_limit_stopped(exec))
                        })
                    },
                );
                let metrics = source.metrics();
                scan_ctx
                    .stats
                    .zm_seen_blocks
                    .fetch_add(metrics.cold_blocks_seen, AtomicOrdering::Relaxed);
                scan_ctx
                    .stats
                    .zm_pruned_blocks
                    .fetch_add(metrics.cold_blocks_pruned, AtomicOrdering::Relaxed);
                scan_ctx
                    .stats
                    .compressed_bytes
                    .fetch_add(metrics.compressed_bytes, AtomicOrdering::Relaxed);
                #[cfg(test)]
                {
                    let rt = source.test_read_trace();
                    let mut dst = scan_ctx.stats.test_trace.lock().unwrap();
                    dst.blocks.extend(rt.blocks);
                    dst.columns.extend(rt.columns);
                    dst.column_bytes = dst.column_bytes.saturating_add(rt.column_bytes);
                }
                scan_res
            },
        )
    }
}

struct ColdScanInput {
    tx: SyncSender<DataChunk>,
    stop: Arc<AtomicBool>,
}
