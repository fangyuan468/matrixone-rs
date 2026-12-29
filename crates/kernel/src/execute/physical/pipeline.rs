use super::runtime_filter::RuntimeFilterTable;
use super::{
    AGG_HEADROOM_BYTES, CHUNK_ROWS, ChunkGather, ExecContext, PhysicalOp, PhysicalPlan,
    agg_spill_threshold, is_limit_stopped,
};
use crate::batch::lease::Reservation;
use crate::batch::{DataBatch, DataChunk, SelectionVector, SlotId};
use crate::execute::expression::{BatchEvalCtx, BoundExpr, BoundPredicate, EvalEnv, ExprScratch};
use crate::execute::plan::{ApplySource, SeriesArgument};
use crate::execute::spill::{self, HashPartitions, read_record};
use crate::types::{Cell, Error, Kind, Result, Schema, bad, check_cancel};
use once_cell::sync::OnceCell;
use std::sync::atomic::{AtomicBool, Ordering as AtomicOrdering};

pub(in crate::execute) struct TableFunctionOp {
    pub(in crate::execute) source: crate::series::BoundSource,
    pub(in crate::execute) label: String,
    pub(in crate::execute) schema: Schema,
}

#[cfg(test)]
std::thread_local! {
    pub(crate) static TEST_PROJECT_SLICES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    pub(crate) static TEST_PROJECT_COPIES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    pub(super) static TEST_SERIES_ROWS: std::cell::Cell<usize> = const {std::cell::Cell::new(0)};
    pub(crate) static TEST_FUNCTION_ROWS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

impl TableFunctionOp {
    pub(super) fn execute(
        &self,
        exec: &ExecContext<'_, '_, '_>,
        sink: &mut dyn FnMut(DataChunk) -> Result<()>,
    ) -> Result<()> {
        if is_limit_stopped(exec) {
            return Ok(());
        }
        let source = self.source.borrowed();
        let (plan, _) = source.plan(
            exec.eval_env
                .context
                .ok_or_else(|| bad("table function evaluation context"))?,
            false,
        )?;
        let plan = plan.ok_or_else(|| bad("missing table function plan"))?;
        let _saved_result = exec.budget.reserve(plan.saved_result_bytes())?;
        let mut gather = ChunkGather::new(self.schema.clone(), exec.budget);
        plan.for_each(exec.cancel, &mut |(_, row)| {
            #[cfg(test)]
            TEST_FUNCTION_ROWS.set(TEST_FUNCTION_ROWS.get() + 1);
            gather.push_cells(&row, exec.cancel, sink)?;
            Ok(!is_limit_stopped(exec))
        })?;
        gather.flush(exec.cancel, sink)
    }
}

pub(in crate::execute) struct ApplyOp {
    pub(in crate::execute) input: Box<PhysicalOp>,
    pub(in crate::execute) source: ApplySource,
    pub(in crate::execute) left_schema: Schema,
    pub(in crate::execute) output_schema: Schema,
}

fn apply_candidate_limit(message: &str) -> Error {
    let mut error = Error::resource(message);
    error.join_candidate_limit = true;
    error
}

impl ApplyOp {
    pub(super) fn execute(
        &self,
        exec: &ExecContext<'_, '_, '_>,
        sink: &mut dyn FnMut(DataChunk) -> Result<()>,
    ) -> Result<()> {
        match &self.source {
            ApplySource::IntegerSeries(args) => self.execute_rows(exec, sink, |left| {
                let mut buffer = [0; 3];
                let values = buffer
                    .get_mut(..args.len())
                    .ok_or_else(|| bad("invalid integer series width"))?;
                for (i, (value, arg)) in values.iter_mut().zip(args).enumerate() {
                    let n = match arg {
                        SeriesArgument::Constant(n) => *n,
                        SeriesArgument::Column(slot) => match left.get(usize::from(slot.0)) {
                            Some(Cell::Int(n)) => Some(*n),
                            Some(Cell::Null) => None,
                            _ => return Err(bad("invalid integer series slot")),
                        },
                    };
                    *value = n.ok_or_else(|| crate::series::null_integer_arg(args.len(), i))?;
                }
                #[cfg(test)]
                TEST_SERIES_ROWS.set(TEST_SERIES_ROWS.get() + 1);
                crate::series::integer_plan(values)
            }),
            ApplySource::Function(source) => {
                let source = source.borrowed();
                self.execute_rows(exec, sink, |left| {
                    let (generated, _) = source.plan_at(
                        exec.eval_env
                            .context
                            .ok_or_else(|| bad("APPLY evaluation context"))?,
                        false,
                        Some(&self.left_schema),
                        left,
                    )?;
                    generated.ok_or_else(|| bad("missing APPLY plan"))
                })
            }
        }
    }

    fn execute_rows(
        &self,
        exec: &ExecContext<'_, '_, '_>,
        sink: &mut dyn FnMut(DataChunk) -> Result<()>,
        generate: impl Fn(&[Cell]) -> Result<crate::series::Plan>,
    ) -> Result<()> {
        let mut gather = ChunkGather::new(self.output_schema.clone(), exec.budget);
        let mut pairs = 0usize;
        let mut bytes = 0usize;
        self.input.execute(exec, &mut |chunk| {
            for row in 0..chunk.selected().len() {
                if is_limit_stopped(exec) {
                    break;
                }
                check_cancel(exec.cancel)?;
                let mut left = (0..self.left_schema.fields.len())
                    .map(|col| {
                        chunk
                            .value(SlotId(col as u16), row)
                            .map(|value| value.into_cell())
                    })
                    .collect::<Result<Vec<_>>>()?;
                let generated = generate(&left)?;
                let width = left.len();
                let left_bytes = crate::types::row_size(&left);
                generated.for_each(exec.cancel, &mut |(_, right)| {
                    pairs += 1;
                    if pairs > 1_000_000 {
                        return Err(apply_candidate_limit(
                            "join exceeds 1000000 candidate pairs",
                        ));
                    }
                    bytes = bytes
                        .saturating_add(left_bytes)
                        .saturating_add(crate::types::row_size(&right));
                    if bytes > 128 * 1024 * 1024 {
                        return Err(apply_candidate_limit(
                            "join candidate processing exceeds 128 MiB",
                        ));
                    }
                    left.extend(right);
                    gather.push_cells(&left, exec.cancel, sink)?;
                    left.truncate(width);
                    Ok(!is_limit_stopped(exec))
                })?;
            }
            Ok(())
        })?;
        gather.flush(exec.cancel, sink)
    }
}

pub(super) fn execute_one_row(
    exec: &ExecContext<'_, '_, '_>,
    sink: &mut dyn FnMut(DataChunk) -> Result<()>,
) -> Result<()> {
    let schema = crate::execute::schema(vec![Kind::Int]);
    let mut batch = DataBatch::new_empty(&schema, None)?;
    batch.push_projected_value(0, &Cell::Int(0))?;
    batch.finish_projected_row();
    let ticket = exec
        .budget
        .reserve(DataBatch::scan_allocation_bound(&schema, 1, 1, 0)?)?;
    sink(DataChunk::from_batch(batch, ticket)?)
}

#[cfg(test)]
std::thread_local! {
    pub(crate) static TEST_DERIVED_EXECUTIONS: std::cell::RefCell<Option<Vec<(String, bool)>>> =
        const { std::cell::RefCell::new(None) };
}

pub(in crate::execute) struct DerivedOp {
    #[cfg(test)]
    pub(in crate::execute) trace: Option<(String, bool)>,
    pub(in crate::execute) plan: PhysicalPlan,
    pub(in crate::execute) identity_schema: Option<Schema>,
    pub(in crate::execute) view_scope: Option<crate::context::ViewScope>,
}

impl DerivedOp {
    pub(super) fn execute(
        &self,
        exec: &ExecContext<'_, '_, '_>,
        sink: &mut dyn FnMut(DataChunk) -> Result<()>,
    ) -> Result<()> {
        if let Some(scope) = &self.view_scope {
            let context = exec
                .eval_env
                .context
                .ok_or_else(|| Error::unsupported("view context required"))?;
            let subqueries = context
                .subqueries
                .ok_or_else(|| Error::unsupported("view context required"))?;
            return subqueries.with_view_scope(scope, exec.view, context, &mut |view, context| {
                let scoped = ExecContext {
                    view,
                    eval_env: EvalEnv {
                        context: Some(context),
                        view: Some(view),
                        ..exec.eval_env
                    },
                    ..*exec
                };
                self.execute_plan(&scoped, sink)
            });
        }
        self.execute_plan(exec, sink)
    }

    fn execute_plan(
        &self,
        exec: &ExecContext<'_, '_, '_>,
        sink: &mut dyn FnMut(DataChunk) -> Result<()>,
    ) -> Result<()> {
        #[cfg(test)]
        if !is_limit_stopped(exec)
            && let Some((query, ordered)) = &self.trace
        {
            TEST_DERIVED_EXECUTIONS.with(|executions| {
                if let Some(trace) = executions.borrow_mut().as_mut() {
                    trace.push((query.clone(), *ordered));
                }
            });
        }
        let Some(schema) = &self.identity_schema else {
            return self.plan.execute_subplan(exec, sink);
        };
        let columns = schema.fields.len() - 1;
        let mut gather = ChunkGather::new(schema.clone(), exec.budget);
        self.plan.execute_subplan(exec, &mut |chunk| {
            for row in 0..chunk.selected().len() {
                check_cancel(exec.cancel)?;
                let mut values = (0..columns)
                    .map(|col| {
                        chunk
                            .value(SlotId(col as u16), row)
                            .map(|val| val.into_cell())
                    })
                    .collect::<Result<Vec<_>>>()?;
                let mut key = String::new();
                for col in columns..chunk.columns().len() {
                    match chunk.value(SlotId(col as u16), row)?.into_cell() {
                        Cell::Text(part) => key.push_str(&part),
                        Cell::Null => (),
                        _ => return Err(crate::row_identity::unsupported()),
                    }
                }
                values.push(Cell::Text(key));
                gather.push_cells(&values, exec.cancel, sink)?;
                if is_limit_stopped(exec) {
                    break;
                }
            }
            gather.flush(exec.cancel, sink)
        })
    }
}

/// Stateless chunk-level operator interface decoupling per-batch transformation
/// from push/pull scheduling loops so pipeline stages can be composed or run
/// concurrently across worker lanes.
pub(super) trait VectorOperator: Sync {
    type LocalState;

    fn new_local_state(&self, exec: &ExecContext<'_, '_, '_>) -> Self::LocalState;

    fn process_chunk(
        &self,
        exec: &ExecContext<'_, '_, '_>,
        state: &mut Self::LocalState,
        chunk: DataChunk,
        sink: &mut dyn FnMut(DataChunk) -> Result<()>,
    ) -> Result<()>;
}

pub(in crate::execute) struct FilterOp {
    pub(in crate::execute) input: Box<PhysicalOp>,
    pub(in crate::execute) predicate: BoundPredicate,
}

impl VectorOperator for FilterOp {
    type LocalState = ExprScratch;

    fn new_local_state(&self, exec: &ExecContext<'_, '_, '_>) -> Self::LocalState {
        ExprScratch::new(exec.budget).with_division_by_zero(exec.eval_env.division_by_zero_is_error)
    }

    fn process_chunk(
        &self,
        exec: &ExecContext<'_, '_, '_>,
        state: &mut Self::LocalState,
        mut chunk: DataChunk,
        sink: &mut dyn FnMut(DataChunk) -> Result<()>,
    ) -> Result<()> {
        let selected =
            self.predicate
                .select_with_env(&chunk, state, &exec.eval_env, exec.cancel)?;
        if selected.len() == 0 {
            return Ok(());
        }
        chunk.select(selected)?;
        sink(chunk)
    }
}

impl FilterOp {
    pub(super) fn execute(
        &self,
        exec: &ExecContext<'_, '_, '_>,
        sink: &mut dyn FnMut(DataChunk) -> Result<()>,
    ) -> Result<()> {
        let mut state = self.new_local_state(exec);
        self.input.execute(exec, &mut |chunk| {
            self.process_chunk(exec, &mut state, chunk, sink)
        })
    }
}

pub(in crate::execute) struct ProjectOp {
    pub(in crate::execute) input: Box<PhysicalOp>,
    pub(in crate::execute) exprs: Vec<BoundExpr>,
    pub(in crate::execute) output_schema: Schema,
    pub(in crate::execute) split_count: Option<(usize, SlotId, Kind)>,
}

impl ProjectOp {
    pub(super) fn execute(
        &self,
        exec: &ExecContext<'_, '_, '_>,
        sink: &mut dyn FnMut(DataChunk) -> Result<()>,
    ) -> Result<()> {
        if let Some((_, slot, kind)) = &self.split_count {
            // Check the implicit column cast before SPLIT_PART can report a
            // zero count. Re-read the stable input without retaining its rows.
            self.input
                .execute(&exec.without_limit_stop(), &mut |chunk| {
                    for row in 0..chunk.selected().len() {
                        check_cancel(exec.cancel)?;
                        let value = chunk.value(*slot, row)?.into_cell();
                        if matches!(kind, Kind::Int8 | Kind::Int16 | Kind::Int24 | Kind::Int32)
                            && let Cell::Int(value) = value
                            && value < 0
                        {
                            return Err(Error::new(
                                1690,
                                "22001",
                                format!("data out of range: data type uint, value '{value}'"),
                            ));
                        }
                        crate::numeric_cast::cast(value, &Kind::Uint32)?;
                    }
                    Ok(())
                })?;
        }
        let passthrough: Option<Vec<(bool, usize)>> = self
            .exprs
            .iter()
            .map(|expr| match expr {
                BoundExpr::Slot { slot, .. } => Some((false, slot.0 as usize)),
                _ => None,
            })
            .collect();
        if let Some(sources) = passthrough {
            return self.input.execute(exec, &mut |chunk| {
                if chunk.selected().len() == 0 {
                    return Ok(());
                }
                #[cfg(all(test, target_os = "linux"))]
                let _projection =
                    crate::c08_multilane_audit_tests::phases::scan_phase("projection");
                let projected = chunk.project_selected_from(None, &sources)?;
                drop(chunk);
                #[cfg(all(test, target_os = "linux"))]
                drop(_projection);
                sink(projected)
            });
        }
        let slots: Vec<_> = self
            .exprs
            .iter()
            .map(|expr| match expr {
                BoundExpr::Slot { slot, .. } => Some(*slot),
                _ => None,
            })
            .collect();
        let computed = slots.iter().filter(|slot| slot.is_none()).count();
        let mask: Vec<_> = slots.iter().map(Option::is_none).collect();
        let patterns = crate::like::Patterns::default();
        self.input.execute(exec, &mut |chunk| {
            let count = chunk.selected().len();
            if count == 0 {
                return Ok(());
            }
            let base = match chunk.selected() {
                SelectionVector::Range { start, .. }
                    if computed < slots.len()
                        && slots.iter().flatten().all(|s| {
                            matches!(
                                chunk.columns().get(s.0 as usize),
                                Some(crate::batch::ChunkVector::Flat(_))
                            )
                        }) =>
                {
                    Some(*start as usize)
                }
                _ => None,
            };
            let mut start = 0usize;
            while start < count {
                check_cancel(exec.cancel)?;
                let end = (start + CHUNK_ROWS).min(count);
                let rows = end - start;
                let bytes = DataBatch::scan_allocation_bound(
                    &self.output_schema,
                    if base.is_some() {
                        computed
                    } else {
                        slots.len()
                    },
                    rows,
                    0,
                )?;
                let ticket = exec.budget.reserve(bytes)?;
                let mut batch = DataBatch::with_capacity(
                    &self.output_schema,
                    base.map(|_| mask.as_slice()),
                    rows,
                )?;
                let eval_ctx = BatchEvalCtx {
                    chunk: &chunk,
                    env: &exec.eval_env,
                    cancel: exec.cancel,
                    patterns: &patterns,
                };
                for (col_idx, expr) in self.exprs.iter().enumerate() {
                    if base.is_some() && slots[col_idx].is_some() {
                        continue;
                    }
                    #[cfg(test)]
                    if slots[col_idx].is_some() {
                        TEST_PROJECT_COPIES.set(TEST_PROJECT_COPIES.get() + rows);
                    }
                    expr.eval_range_into_batch_col(&eval_ctx, start..end, col_idx, &mut batch)?;
                }
                batch.set_projected_rows(rows);
                let mut output = DataChunk::from_batch(batch, ticket)?;
                if let Some(base) = base {
                    output.bind_projection_slices(&chunk, base + start, &slots)?;
                    #[cfg(test)]
                    TEST_PROJECT_SLICES
                        .set(TEST_PROJECT_SLICES.get() + rows * (slots.len() - computed));
                }
                sink(output)?;
                start = end;
            }
            Ok(())
        })
    }
}

pub(in crate::execute) struct LimitOp {
    pub(in crate::execute) input: Box<PhysicalOp>,
    pub(in crate::execute) limit: Option<usize>,
    pub(in crate::execute) offset: usize,
}

impl LimitOp {
    pub(super) fn execute(
        &self,
        exec: &ExecContext<'_, '_, '_>,
        sink: &mut dyn FnMut(DataChunk) -> Result<()>,
    ) -> Result<()> {
        if self.limit == Some(0) {
            return Ok(());
        }
        let local_stop = AtomicBool::new(false);
        let child_exec = exec.with_limit_stop(&local_stop);
        let mut seen = 0usize;
        let mut emitted = 0usize;
        let limit = self.limit.unwrap_or(usize::MAX);
        self.input.execute(&child_exec, &mut |mut chunk| {
            if is_limit_stopped(exec) || local_stop.load(AtomicOrdering::Relaxed) {
                local_stop.store(true, AtomicOrdering::Release);
                return Ok(());
            }
            let count = chunk.selected().len();
            if count == 0 {
                return Ok(());
            }
            let mut indices = Vec::new();
            for row in 0..count {
                check_cancel(exec.cancel)?;
                if seen < self.offset {
                    seen += 1;
                    continue;
                }
                if emitted >= limit {
                    local_stop.store(true, AtomicOrdering::Release);
                    if let Some(outer) = exec.limit_stop {
                        outer.store(true, AtomicOrdering::Release);
                    }
                    break;
                }
                indices.push(u32::try_from(row).map_err(|_| bad("selection too large"))?);
                emitted += 1;
                if emitted >= limit {
                    local_stop.store(true, AtomicOrdering::Release);
                    if let Some(outer) = exec.limit_stop {
                        outer.store(true, AtomicOrdering::Release);
                    }
                    break;
                }
            }
            if indices.is_empty() {
                return Ok(());
            }
            if indices.len() < count {
                let sel = SelectionVector::from_indices(exec.budget, &indices)?;
                chunk.select(sel)?;
            }
            sink(chunk)
        })
    }
}

#[cfg(test)]
std::thread_local! {
    pub(crate) static TEST_SPOOL_MATERIALIZATIONS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

enum SpoolStorage {
    Memory {
        bytes: Vec<u8>,
        _ticket: Reservation,
    },
    Spilled(HashPartitions),
}

pub(in crate::execute) struct SpoolNode {
    pub(in crate::execute) plan: PhysicalPlan,
    schema: Schema,
    state: OnceCell<SpoolStorage>,
}

impl SpoolNode {
    pub(in crate::execute) fn new(plan: PhysicalPlan, schema: Schema) -> Self {
        Self {
            plan,
            schema,
            state: OnceCell::new(),
        }
    }

    fn materialize(&self, exec: &ExecContext<'_, '_, '_>) -> Result<SpoolStorage> {
        #[cfg(test)]
        TEST_SPOOL_MATERIALIZATIONS.set(TEST_SPOOL_MATERIALIZATIONS.get() + 1);
        let cols = self.schema.fields.len();
        let threshold = agg_spill_threshold(exec.budget);
        let mut mem: Vec<u8> = Vec::new();
        let mut ticket = exec.budget.reserve(0)?;
        let mut spilled: Option<HashPartitions> = None;
        let mut rec = Vec::new();
        let runtime_filters = RuntimeFilterTable::new();
        let build_exec = ExecContext {
            runtime_filters: &runtime_filters,
            ..exec.without_limit_stop()
        };

        self.plan.execute_bound(&build_exec, &mut |chunk| {
            let count = chunk.selected().len();
            for row in 0..count {
                check_cancel(exec.cancel)?;
                rec.clear();
                spill::encode_chunk_row_cells(&chunk, row, cols, &mut rec)?;
                if let Some(parts) = &mut spilled {
                    parts.write_record(0, &rec)?;
                    continue;
                }
                let need = mem.len().saturating_add(4).saturating_add(rec.len());
                let allocation = need.max(mem.capacity().saturating_mul(2));
                let growth_unavailable =
                    need > mem.capacity() && ticket.resize(allocation).is_err();
                if need >= threshold
                    || exec.budget.available() < AGG_HEADROOM_BYTES
                    || growth_unavailable
                {
                    let mut parts = HashPartitions::new("mors-exec-spool", 1, exec.budget)?;
                    let mut pos = 0usize;
                    while pos < mem.len() {
                        let rlen =
                            u32::from_le_bytes(mem[pos..pos + 4].try_into().unwrap()) as usize;
                        pos += 4;
                        parts.write_record(0, &mem[pos..pos + rlen])?;
                        pos += rlen;
                    }
                    mem = Vec::new();
                    ticket.resize(0)?;
                    parts.write_record(0, &rec)?;
                    spilled = Some(parts);
                } else {
                    let rlen = u32::try_from(rec.len())
                        .map_err(|_| Error::resource("spool record exceeds 4 GiB"))?;
                    if need > mem.capacity() {
                        mem.try_reserve_exact(allocation - mem.len())
                            .map_err(|_| Error::resource("spool allocation failed"))?;
                    }
                    mem.extend_from_slice(&rlen.to_le_bytes());
                    mem.extend_from_slice(&rec);
                }
            }
            Ok(())
        })?;

        if let Some(mut parts) = spilled {
            parts.finish_writers()?;
            #[cfg(test)]
            crate::sort::TEST_SORT_SPILLED.with(|cell| cell.set(true));
            exec.stats
                .spill_partitions
                .fetch_add(parts.non_empty_partitions() as u64, AtomicOrdering::Relaxed);
            exec.stats
                .spill_bytes
                .fetch_add(parts.total_bytes() as u64, AtomicOrdering::Relaxed);
            Ok(SpoolStorage::Spilled(parts))
        } else {
            ticket.resize(mem.capacity())?;
            Ok(SpoolStorage::Memory {
                bytes: mem,
                _ticket: ticket,
            })
        }
    }

    pub(super) fn execute(
        &self,
        exec: &ExecContext<'_, '_, '_>,
        sink: &mut dyn FnMut(DataChunk) -> Result<()>,
    ) -> Result<()> {
        if is_limit_stopped(exec) {
            return Ok(());
        }
        let storage = self.state.get_or_try_init(|| self.materialize(exec))?;
        let cols = self.schema.fields.len();
        let make_batch = || -> Result<(DataBatch, Reservation)> {
            let bytes = DataBatch::scan_allocation_bound(&self.schema, cols, CHUNK_ROWS, 0)?;
            Ok((
                DataBatch::new_empty(&self.schema, None)?,
                exec.budget.reserve(bytes)?,
            ))
        };
        let mut holder = None;
        let mut payload = 0usize;
        let mut push_rec = |rec: &[u8]| -> Result<bool> {
            check_cancel(exec.cancel)?;
            if is_limit_stopped(exec) {
                return Ok(false);
            }
            if holder.is_none() {
                holder = Some(make_batch()?);
            }
            payload = payload.saturating_add(rec.len());
            let (batch, ticket) = holder.as_mut().unwrap();
            ticket.resize(DataBatch::scan_allocation_bound(
                &self.schema,
                cols,
                CHUNK_ROWS,
                payload,
            )?)?;
            let mut cur = spill::Cursor::new(rec);
            cur.push_to_batch(batch, cols)?;
            if batch.rows() == CHUNK_ROWS || payload >= 1_048_576 {
                let (batch, ticket) = holder.take().unwrap();
                sink(DataChunk::from_batch(batch, ticket)?)?;
                payload = 0;
            }
            Ok(!is_limit_stopped(exec))
        };

        match storage {
            SpoolStorage::Memory { bytes: mem, .. } => {
                let mut pos = 0usize;
                while pos < mem.len() {
                    let rlen = u32::from_le_bytes(mem[pos..pos + 4].try_into().unwrap()) as usize;
                    pos += 4;
                    let rec = &mem[pos..pos + rlen];
                    pos += rlen;
                    if !push_rec(rec)? {
                        break;
                    }
                }
            }
            SpoolStorage::Spilled(parts) => {
                if let Some(mut reader) = parts.open_partition(0)? {
                    while let Some(rec) = read_record(&mut reader)? {
                        if !push_rec(rec)? {
                            break;
                        }
                    }
                }
            }
        }
        if let Some((b, t)) = holder.take()
            && b.rows() > 0
            && !is_limit_stopped(exec)
        {
            sink(DataChunk::from_batch(b, t)?)?;
        }
        Ok(())
    }
}
