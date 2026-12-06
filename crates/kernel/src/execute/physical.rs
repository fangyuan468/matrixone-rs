//! Composable vectorized physical operator tree over DataChunk and Budget.
use std::sync::atomic::AtomicBool;

use super::{
    Flow,
    aggregate::DecimalSum,
    expression::{BoundExpr, BoundPredicate, ExprScratch},
    join::{CompactHashTable, KeyLayout, Probe, ProbeState},
};
use crate::{
    batch::{
        BatchValue, DataBatch, DataChunk, SelectionVector, SlotId,
        lease::{Budget, Reservation},
    },
    decimal::FixedDecimal,
    query::ParallelPredicate,
    sort::{SortDirection, compare_sort_values},
    storage::{
        View,
        column_engine_read::{ColumnMask, ScanSpec},
    },
    types::{Cell, Error, Kind, Reply, Result, Schema, bad, check_cancel},
};

const CHUNK_ROWS: usize = 1024;

pub(super) struct PhysicalPlan {
    pub(super) root: PhysicalOp,
    pub(super) output_width: usize,
}

impl PhysicalPlan {
    pub(super) fn run(
        &self,
        mut reply: Reply,
        view: &View<'_>,
        budget: &Budget,
        cancel: &AtomicBool,
        io: &crate::rocks::ScanIo<'_>,
    ) -> Result<Reply> {
        self.root.execute(view, budget, cancel, io, &mut |chunk| {
            let count = chunk.selected().len();
            let width = self.output_width.min(chunk.columns().len());
            for row in 0..count {
                check_cancel(cancel)?;
                let mut out = Vec::with_capacity(width);
                for col in 0..width {
                    out.push(chunk.value(SlotId(col as u16), row)?.into_cell());
                }
                reply.rows.push(out);
            }
            Ok(())
        })?;
        check_cancel(cancel)?;
        Ok(reply)
    }
}

pub(super) enum PhysicalOp {
    ColumnScan(Box<ScanOp>),
    Filter(FilterOp),
    Project(ProjectOp),
    HashJoin(HashJoinOp),
    HashAggregate(HashAggregateOp),
    Sort(SortOp),
}

impl PhysicalOp {
    pub(super) fn execute(
        &self,
        view: &View<'_>,
        budget: &Budget,
        cancel: &AtomicBool,
        io: &crate::rocks::ScanIo<'_>,
        sink: &mut dyn FnMut(DataChunk) -> Result<()>,
    ) -> Result<()> {
        check_cancel(cancel)?;
        match self {
            Self::ColumnScan(op) => op.execute(view, budget, cancel, io, sink),
            Self::Filter(op) => op.execute(view, budget, cancel, io, sink),
            Self::Project(op) => op.execute(view, budget, cancel, io, sink),
            Self::HashJoin(op) => op.execute(view, budget, cancel, io, sink),
            Self::HashAggregate(op) => op.execute(view, budget, cancel, io, sink),
            Self::Sort(op) => op.execute(view, budget, cancel, io, sink),
        }
    }
}

pub(super) struct ScanOp {
    pub(super) table: String,
    pub(super) early: ColumnMask,
    pub(super) late: Option<ColumnMask>,
    pub(super) predicate: Option<ParallelPredicate>,
    pub(super) output_sources: Vec<(bool, usize)>,
}

impl ScanOp {
    fn execute(
        &self,
        view: &View<'_>,
        budget: &Budget,
        cancel: &AtomicBool,
        io: &crate::rocks::ScanIo<'_>,
        sink: &mut dyn FnMut(DataChunk) -> Result<()>,
    ) -> Result<()> {
        view.with_scan_with_io(
            &self.table,
            &ScanSpec::default(),
            budget,
            cancel,
            Some(io),
            |source| {
                source.for_each_morsel_with_io(cancel, Some(io), |morsel, io| {
                    check_cancel(cancel)?;
                    let mut early = source.decode_with_io(morsel, &self.early, None, cancel, io)?;
                    if let Some(predicate) = &self.predicate {
                        let count = early.chunk().selected().len();
                        let _ticket = budget.reserve(count * std::mem::size_of::<u32>())?;
                        let mut rows = Vec::with_capacity(count);
                        for row in 0..count {
                            check_cancel(cancel)?;
                            if predicate.matches_values(true, |column| {
                                early.chunk().value(
                                    SlotId(
                                        column
                                            .try_into()
                                            .map_err(|_| bad("invalid filter slot"))?,
                                    ),
                                    row,
                                )
                            })? {
                                rows.push(
                                    u32::try_from(row).map_err(|_| bad("selection too large"))?,
                                );
                            }
                        }
                        if rows.is_empty() {
                            return Ok(true);
                        }
                        let selected = SelectionVector::from_indices(budget, &rows)?;
                        early.chunk_mut().select(selected)?;
                    } else if early.chunk().selected().len() == 0 {
                        return Ok(true);
                    }
                    let out = if let Some(late_mask) = &self.late {
                        let late = source.decode_with_io(
                            morsel,
                            late_mask,
                            Some(early.morsel_selection()),
                            cancel,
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
                    sink(out)?;
                    Ok(true)
                })
            },
        )
    }
}

pub(super) struct FilterOp {
    pub(super) input: Box<PhysicalOp>,
    pub(super) predicate: BoundPredicate,
}

impl FilterOp {
    fn execute(
        &self,
        view: &View<'_>,
        budget: &Budget,
        cancel: &AtomicBool,
        io: &crate::rocks::ScanIo<'_>,
        sink: &mut dyn FnMut(DataChunk) -> Result<()>,
    ) -> Result<()> {
        let mut scratch = ExprScratch::new(budget);
        self.input
            .execute(view, budget, cancel, io, &mut |mut chunk| {
                let selected = self.predicate.select(&chunk, &mut scratch, cancel)?;
                if selected.len() == 0 {
                    return Ok(());
                }
                chunk.select(selected)?;
                sink(chunk)
            })
    }
}

pub(super) struct ProjectOp {
    pub(super) input: Box<PhysicalOp>,
    pub(super) exprs: Vec<BoundExpr>,
    pub(super) output_schema: Schema,
}

impl ProjectOp {
    fn execute(
        &self,
        view: &View<'_>,
        budget: &Budget,
        cancel: &AtomicBool,
        io: &crate::rocks::ScanIo<'_>,
        sink: &mut dyn FnMut(DataChunk) -> Result<()>,
    ) -> Result<()> {
        let passthrough: Option<Vec<(bool, usize)>> = self
            .exprs
            .iter()
            .map(|expr| match expr {
                BoundExpr::Slot { slot, .. } => Some((false, slot.0 as usize)),
                _ => None,
            })
            .collect();
        if let Some(sources) = passthrough {
            return self.input.execute(view, budget, cancel, io, &mut |chunk| {
                if chunk.selected().len() == 0 {
                    return Ok(());
                }
                let projected = chunk.project_selected_from(None, &sources)?;
                drop(chunk);
                sink(projected)
            });
        }
        let mut gather = ChunkGather::new(self.output_schema.clone(), budget);
        self.input.execute(view, budget, cancel, io, &mut |chunk| {
            let count = chunk.selected().len();
            let mut evaluated = Vec::with_capacity(self.exprs.len());
            for row in 0..count {
                check_cancel(cancel)?;
                let physical = chunk.selected().get(row)? as usize;
                evaluated.clear();
                for expr in &self.exprs {
                    evaluated.push(expr.row(&chunk, physical)?);
                }
                gather.push_cells(&evaluated, cancel, sink)?;
            }
            Ok(())
        })?;
        gather.flush(cancel, sink)
    }
}

#[derive(Clone, Copy)]
pub(super) enum JoinOutputSlot {
    Probe(usize),
    Build(usize),
}

pub(super) struct HashJoinOp {
    pub(super) build: Box<PhysicalOp>,
    pub(super) probe: Box<PhysicalOp>,
    pub(super) layout: KeyLayout,
    pub(super) build_projected: Vec<SlotId>,
    pub(super) output_sources: Vec<JoinOutputSlot>,
    pub(super) output_schema: Schema,
    pub(super) residual: Option<BoundPredicate>,
}

impl HashJoinOp {
    fn execute(
        &self,
        view: &View<'_>,
        budget: &Budget,
        cancel: &AtomicBool,
        io: &crate::rocks::ScanIo<'_>,
        sink: &mut dyn FnMut(DataChunk) -> Result<()>,
    ) -> Result<()> {
        let hash = ahash::RandomState::new();
        let mut table = CompactHashTable::new(&self.layout, &self.build_projected, budget, hash)?;
        self.build.execute(view, budget, cancel, io, &mut |chunk| {
            table.build(&chunk, cancel)
        })?;
        table.finish()?;

        let mut scratch = ExprScratch::new(budget);
        let mut gather = ChunkGather::new(self.output_schema.clone(), budget);
        let mut emit_filtered = |chunk: DataChunk| -> Result<()> {
            if let Some(residual) = &self.residual {
                let selected = residual.select(&chunk, &mut scratch, cancel)?;
                if selected.len() == 0 {
                    return Ok(());
                }
                let mut filtered = chunk;
                filtered.select(selected)?;
                sink(filtered)
            } else {
                sink(chunk)
            }
        };

        self.probe
            .execute(view, budget, cancel, io, &mut |probe_chunk| {
                let mut probe = Probe {
                    table: &table,
                    input: &probe_chunk,
                    state: ProbeState::Ready,
                };
                probe.run(cancel, &mut |matched| {
                    let row = matched.probe_row;
                    let mut values = Vec::with_capacity(self.output_sources.len());
                    for source in &self.output_sources {
                        let value = match *source {
                            JoinOutputSlot::Probe(slot) => {
                                probe_chunk.value(SlotId(slot as u16), row)?
                            }
                            JoinOutputSlot::Build(col) => matched.value(col)?,
                        };
                        values.push(value);
                    }
                    gather.push_batch_values(&values, cancel, &mut emit_filtered)?;
                    Ok(Flow::Continue)
                })?;
                Ok(())
            })?;
        drop(table);
        gather.flush(cancel, &mut emit_filtered)
    }
}

pub(super) enum AggregateSpec {
    CountAll,
    Count(BoundExpr),
    Sum { expr: BoundExpr, kind: Kind },
    Min(BoundExpr),
    Max(BoundExpr),
}

enum AggState {
    Count(i64),
    DecimalSum(Box<DecimalSum>),
    NumericSum { kind: Kind, value: Cell },
    Extremum { is_max: bool, value: Cell },
}

impl AggState {
    fn new(spec: &AggregateSpec, budget: &Budget) -> Result<Self> {
        Ok(match spec {
            AggregateSpec::CountAll | AggregateSpec::Count(_) => Self::Count(0),
            AggregateSpec::Sum { kind, .. } => match kind {
                Kind::Decimal(..) => {
                    Self::DecimalSum(Box::new(DecimalSum::new(kind.clone(), budget)?))
                }
                _ => Self::NumericSum {
                    kind: kind.clone(),
                    value: Cell::Null,
                },
            },
            AggregateSpec::Min(_) => Self::Extremum {
                is_max: false,
                value: Cell::Null,
            },
            AggregateSpec::Max(_) => Self::Extremum {
                is_max: true,
                value: Cell::Null,
            },
        })
    }

    fn update(&mut self, spec: &AggregateSpec, chunk: &DataChunk, physical: usize) -> Result<()> {
        match (self, spec) {
            (Self::Count(count), AggregateSpec::CountAll) => {
                *count = count.checked_add(1).ok_or_else(|| bad("COUNT overflow"))?;
            }
            (Self::Count(count), AggregateSpec::Count(expr)) => {
                if expr.row(chunk, physical)? != Cell::Null {
                    *count = count.checked_add(1).ok_or_else(|| bad("COUNT overflow"))?;
                }
            }
            (Self::DecimalSum(sum), AggregateSpec::Sum { expr, .. }) => {
                let value = expr.row(chunk, physical)?;
                sum.push_value(BatchValue::from_cell(&value))?;
            }
            (Self::NumericSum { kind, value }, AggregateSpec::Sum { expr, .. }) => {
                let next = expr.row(chunk, physical)?;
                if next != Cell::Null {
                    *value = crate::aggregate::numeric_add(kind, value, &next)?;
                }
            }
            (
                Self::Extremum { is_max, value },
                AggregateSpec::Min(expr) | AggregateSpec::Max(expr),
            ) => {
                let next = expr.row(chunk, physical)?;
                if next != Cell::Null {
                    let replace = match &*value {
                        Cell::Null => true,
                        current => {
                            let order = crate::expr::compare(&next, current)?;
                            if *is_max {
                                order.is_gt()
                            } else {
                                order.is_lt()
                            }
                        }
                    };
                    if replace {
                        *value = next;
                    }
                }
            }
            _ => unreachable!(),
        }
        Ok(())
    }

    fn finish(self) -> Result<Cell> {
        Ok(match self {
            Self::Count(count) => Cell::Int(count),
            Self::DecimalSum(sum) => sum.finish()?.value().clone(),
            Self::NumericSum { value, .. } | Self::Extremum { value, .. } => value,
        })
    }
}

#[derive(Clone, Hash, PartialEq, Eq)]
enum KeyAtom {
    Null,
    Int(i128),
    Text(String),
    Decimal(i128, usize),
    WideDecimal(String),
    Date(String),
}

fn canonical_atom(cell: &Cell) -> Result<KeyAtom> {
    Ok(match cell {
        Cell::Null => KeyAtom::Null,
        Cell::Int(v) => KeyAtom::Int(i128::from(*v)),
        Cell::UInt(v) => KeyAtom::Int(i128::from(*v)),
        Cell::Text(s) => KeyAtom::Text(s.clone()),
        Cell::Date(s) => KeyAtom::Date(s.clone()),
        Cell::Decimal(s) => {
            if let Some(mut d) = FixedDecimal::parse(s) {
                while d.scale > 0 && d.coefficient % 10 == 0 {
                    d.coefficient /= 10;
                    d.scale -= 1;
                }
                if d.coefficient == 0 {
                    d.scale = 0;
                }
                KeyAtom::Decimal(d.coefficient, d.scale)
            } else {
                KeyAtom::WideDecimal(s.clone())
            }
        }
        _ => return Err(Error::unsupported("unsupported GROUP BY key type")),
    })
}

fn key_hash(hash: &ahash::RandomState, key: &[KeyAtom]) -> u64 {
    hash.hash_one(key)
}

struct GroupEntry {
    hash: u64,
    atoms: Vec<KeyAtom>,
    cells: Vec<Cell>,
    states: Vec<AggState>,
    next: usize,
    _ticket: Reservation,
}

pub(super) struct HashAggregateOp {
    pub(super) input: Box<PhysicalOp>,
    pub(super) group_by: Vec<BoundExpr>,
    pub(super) aggregates: Vec<AggregateSpec>,
    pub(super) output_schema: Schema,
}

impl HashAggregateOp {
    fn execute(
        &self,
        view: &View<'_>,
        budget: &Budget,
        cancel: &AtomicBool,
        io: &crate::rocks::ScanIo<'_>,
        sink: &mut dyn FnMut(DataChunk) -> Result<()>,
    ) -> Result<()> {
        let hash_state = ahash::RandomState::new();
        let mut entries: Vec<GroupEntry> = Vec::new();
        let mut buckets: Vec<usize> = Vec::new();
        let mut bucket_ticket = budget.reserve(0)?;
        let mut entry_ticket = budget.reserve(0)?;

        self.input.execute(view, budget, cancel, io, &mut |chunk| {
            let count = chunk.selected().len();
            let mut cells = Vec::with_capacity(self.group_by.len());
            let mut atoms = Vec::with_capacity(self.group_by.len());
            for row in 0..count {
                check_cancel(cancel)?;
                let physical = chunk.selected().get(row)? as usize;
                cells.clear();
                atoms.clear();
                for expr in &self.group_by {
                    let cell = expr.row(&chunk, physical)?;
                    atoms.push(canonical_atom(&cell)?);
                    cells.push(cell);
                }
                let hash = key_hash(&hash_state, &atoms);
                let mut found = None;
                if !buckets.is_empty() {
                    let mut cursor = buckets[hash as usize % buckets.len()];
                    while cursor != usize::MAX {
                        check_cancel(cancel)?;
                        let entry = &entries[cursor];
                        if entry.hash == hash && entry.atoms == atoms {
                            found = Some(cursor);
                            break;
                        }
                        cursor = entry.next;
                    }
                }
                let index = if let Some(index) = found {
                    index
                } else {
                    if buckets.is_empty() || entries.len() >= buckets.len() {
                        let next_buckets = (buckets.len() * 2).max(16);
                        bucket_ticket =
                            budget.reserve(next_buckets * std::mem::size_of::<usize>())?;
                        buckets.resize(next_buckets, usize::MAX);
                        buckets.fill(usize::MAX);
                        for (i, entry) in entries.iter_mut().enumerate() {
                            let b = entry.hash as usize % buckets.len();
                            entry.next = buckets[b];
                            buckets[b] = i;
                        }
                    }
                    if entries.len() == entries.capacity() {
                        let next_cap = (entries.capacity() * 2).max(16);
                        entry_ticket =
                            budget.reserve(next_cap * std::mem::size_of::<GroupEntry>())?;
                    }
                    let row_bytes = cells
                        .iter()
                        .map(|c| match c {
                            Cell::Text(s) | Cell::Decimal(s) | Cell::Date(s) => s.len() + 32,
                            _ => 32,
                        })
                        .sum::<usize>()
                        + self.aggregates.len() * 64
                        + 64;
                    let ticket = budget.reserve(row_bytes)?;
                    let mut states = Vec::with_capacity(self.aggregates.len());
                    for spec in &self.aggregates {
                        states.push(AggState::new(spec, budget)?);
                    }
                    let b = hash as usize % buckets.len();
                    let index = entries.len();
                    entries.push(GroupEntry {
                        hash,
                        atoms: atoms.clone(),
                        cells: cells.clone(),
                        states,
                        next: buckets[b],
                        _ticket: ticket,
                    });
                    buckets[b] = index;
                    index
                };
                let entry = &mut entries[index];
                for (state, spec) in entry.states.iter_mut().zip(&self.aggregates) {
                    state.update(spec, &chunk, physical)?;
                }
            }
            Ok(())
        })?;
        drop(buckets);
        drop(bucket_ticket);

        let mut gather = ChunkGather::new(self.output_schema.clone(), budget);
        if entries.is_empty() && self.group_by.is_empty() {
            let mut row = Vec::with_capacity(self.aggregates.len());
            for spec in &self.aggregates {
                row.push(AggState::new(spec, budget)?.finish()?);
            }
            gather.push_cells(&row, cancel, sink)?;
        } else {
            for entry in entries {
                check_cancel(cancel)?;
                let mut row = entry.cells;
                for state in entry.states {
                    row.push(state.finish()?);
                }
                gather.push_cells(&row, cancel, sink)?;
            }
        }
        drop(entry_ticket);
        gather.flush(cancel, sink)
    }
}

pub(super) struct SortOp {
    pub(super) input: Box<PhysicalOp>,
    pub(super) keys: Vec<(BoundExpr, SortDirection)>,
    pub(super) limit: Option<usize>,
    pub(super) offset: usize,
    pub(super) output_schema: Schema,
}

impl SortOp {
    fn execute(
        &self,
        view: &View<'_>,
        budget: &Budget,
        cancel: &AtomicBool,
        io: &crate::rocks::ScanIo<'_>,
        sink: &mut dyn FnMut(DataChunk) -> Result<()>,
    ) -> Result<()> {
        struct SortEntry {
            keys: Vec<Cell>,
            row: Vec<Cell>,
            _ticket: Reservation,
        }

        let mut entries: Vec<SortEntry> = Vec::new();
        let mut vec_ticket = budget.reserve(0)?;
        self.input.execute(view, budget, cancel, io, &mut |chunk| {
            let count = chunk.selected().len();
            let width = chunk.columns().len();
            for row_idx in 0..count {
                check_cancel(cancel)?;
                let physical = chunk.selected().get(row_idx)? as usize;
                let mut keys = Vec::with_capacity(self.keys.len());
                for (expr, _) in &self.keys {
                    keys.push(expr.row(&chunk, physical)?);
                }
                let mut row = Vec::with_capacity(width);
                let mut payload_bytes = 64usize;
                for col in 0..width {
                    let cell = chunk.value(SlotId(col as u16), row_idx)?.into_cell();
                    payload_bytes += match &cell {
                        Cell::Text(s) | Cell::Decimal(s) | Cell::Date(s) => s.len() + 24,
                        _ => 24,
                    };
                    row.push(cell);
                }
                if entries.len() == entries.capacity() {
                    let next_cap = (entries.capacity() * 2).max(32);
                    vec_ticket = budget.reserve(next_cap * std::mem::size_of::<SortEntry>())?;
                }
                let ticket = budget.reserve(payload_bytes)?;
                entries.push(SortEntry {
                    keys,
                    row,
                    _ticket: ticket,
                });
            }
            Ok(())
        })?;

        let mut sort_error: Option<Error> = None;
        entries.sort_by(|left, right| {
            if sort_error.is_some() {
                return std::cmp::Ordering::Equal;
            }
            for ((a, (_, direction)), b) in left.keys.iter().zip(&self.keys).zip(&right.keys) {
                match compare_sort_values(a, b, *direction) {
                    Ok(std::cmp::Ordering::Equal) => continue,
                    Ok(order) => return order,
                    Err(err) => {
                        sort_error = Some(err);
                        return std::cmp::Ordering::Equal;
                    }
                }
            }
            std::cmp::Ordering::Equal
        });
        if let Some(error) = sort_error {
            return Err(error);
        }

        let start = self.offset.min(entries.len());
        let end = self.limit.map_or(entries.len(), |limit| {
            start.saturating_add(limit).min(entries.len())
        });
        let mut gather = ChunkGather::new(self.output_schema.clone(), budget);
        for entry in entries.drain(start..end) {
            check_cancel(cancel)?;
            gather.push_cells(&entry.row, cancel, sink)?;
        }
        drop(entries);
        drop(vec_ticket);
        gather.flush(cancel, sink)
    }
}

struct ChunkGather<'a> {
    schema: Schema,
    budget: &'a Budget,
    batch: Option<(DataBatch, Reservation)>,
    payload_bytes: usize,
}

impl<'a> ChunkGather<'a> {
    fn new(schema: Schema, budget: &'a Budget) -> Self {
        Self {
            schema,
            budget,
            batch: None,
            payload_bytes: 0,
        }
    }

    fn ensure_batch(&mut self) -> Result<()> {
        if self.batch.is_none() {
            let bytes = DataBatch::scan_allocation_bound(
                &self.schema,
                self.schema.fields.len(),
                CHUNK_ROWS,
                0,
            )?;
            let ticket = self.budget.reserve(bytes)?;
            self.batch = Some((DataBatch::new_empty(&self.schema, None)?, ticket));
            self.payload_bytes = 0;
        }
        Ok(())
    }

    fn push_batch_values(
        &mut self,
        values: &[BatchValue<'_>],
        cancel: &AtomicBool,
        sink: &mut dyn FnMut(DataChunk) -> Result<()>,
    ) -> Result<()> {
        check_cancel(cancel)?;
        self.ensure_batch()?;
        let added_payload: usize = values
            .iter()
            .map(|v| match v {
                BatchValue::Text(s) | BatchValue::Date(s) | BatchValue::DecimalText(s) => s.len(),
                BatchValue::Cell(Cell::Text(s) | Cell::Date(s) | Cell::Decimal(s)) => s.len(),
                _ => 0,
            })
            .sum();
        self.payload_bytes = self.payload_bytes.saturating_add(added_payload);
        let (batch, _) = self.batch.as_mut().unwrap();
        for (slot, value) in values.iter().enumerate() {
            batch.push_projected_fixed(slot, *value)?;
        }
        batch.finish_projected_row();
        if batch.rows() == CHUNK_ROWS || self.payload_bytes >= 1_048_576 {
            self.flush(cancel, sink)?;
        }
        Ok(())
    }

    fn push_cells(
        &mut self,
        values: &[Cell],
        cancel: &AtomicBool,
        sink: &mut dyn FnMut(DataChunk) -> Result<()>,
    ) -> Result<()> {
        check_cancel(cancel)?;
        self.ensure_batch()?;
        let added_payload: usize = values
            .iter()
            .map(|v| match v {
                Cell::Text(s) | Cell::Date(s) | Cell::Decimal(s) => s.len(),
                _ => 0,
            })
            .sum();
        self.payload_bytes = self.payload_bytes.saturating_add(added_payload);
        let (batch, _) = self.batch.as_mut().unwrap();
        for (slot, value) in values.iter().enumerate() {
            batch.push_projected_value(slot, value)?;
        }
        batch.finish_projected_row();
        if batch.rows() == CHUNK_ROWS || self.payload_bytes >= 1_048_576 {
            self.flush(cancel, sink)?;
        }
        Ok(())
    }

    fn flush(
        &mut self,
        cancel: &AtomicBool,
        sink: &mut dyn FnMut(DataChunk) -> Result<()>,
    ) -> Result<()> {
        check_cancel(cancel)?;
        if let Some((batch, ticket)) = self.batch.take() {
            self.payload_bytes = 0;
            if batch.rows() > 0 {
                let chunk = DataChunk::from_batch(batch, ticket)?;
                sink(chunk)?;
            }
        }
        Ok(())
    }
}
