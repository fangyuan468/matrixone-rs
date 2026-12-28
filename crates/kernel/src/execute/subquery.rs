use std::cell::{Cell as Counter, OnceCell, RefCell};
use std::collections::{HashMap, HashSet};
use std::mem::size_of;
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, Ordering},
};

use sqlparser::ast::BinaryOperator;

use super::{
    expression::{BoundExpr, KeyAtom, KeyRef, canonical_atom},
    physical::{ChunkGather, ExecContext, PhysicalPlan, RuntimeFilterTable, ScanLookup},
};
use crate::{
    batch::{DataChunk, SlotId, lease::Reservation},
    types::{Cell, Error, Kind, Result, Row, Schema, bad, check_cancel},
};

const MAX_DEPENDENT_CANDIDATE_ROWS: usize = 16_000_000;

#[derive(Clone)]
pub(super) enum SubqueryMode {
    Scalar,
    Exists {
        negated: bool,
    },
    Compare {
        op: BinaryOperator,
        all: bool,
        negated: bool,
    },
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct PartitionSlice {
    pub(super) limit: Option<usize>,
    pub(super) offset: usize,
}

#[derive(Clone)]
pub(super) struct SubqueryBinding {
    pub(super) mode: SubqueryMode,
    pub(super) check_scalar_before_case: bool,
    pub(super) keys: Vec<Kind>,
    pub(super) values: Vec<Kind>,
    pub(super) literal_nulls: Vec<bool>,
    pub(super) in_predicate: bool,
    pub(super) batch_filter: bool,
    pub(super) partition_slice: Option<PartitionSlice>,
}

impl SubqueryBinding {
    pub(super) fn same_build(&self, other: &Self) -> bool {
        std::mem::discriminant(&self.mode) == std::mem::discriminant(&other.mode)
            && self.values == other.values
            && self.partition_slice == other.partition_slice
    }

    pub(super) fn kind(&self) -> &Kind {
        match self.mode {
            SubqueryMode::Scalar => &self.values[0],
            _ => &Kind::Bool,
        }
    }
}

pub(super) struct SubqueryPlan {
    pub(super) plan: PhysicalPlan,
    pub(super) binding: SubqueryBinding,
    pub(super) shared: Option<Arc<SharedBuild>>,
    pub(super) dependent: Option<Box<DependentPlan>>,
}

#[derive(Default)]
pub(super) struct SharedBuild(Mutex<[Option<SubqueryIndex>; 2]>);

pub(super) fn same_hash_domain(a: &Kind, b: &Kind) -> bool {
    a == b
        || (a.is_integer() && b.is_integer())
        || (a.is_text() && b.is_text())
        || (a.is_binary() && b.is_binary())
        || matches!(
            (a, b),
            (Kind::Float | Kind::Float32, Kind::Float | Kind::Float32)
        )
        || matches!((a, b), (Kind::Decimal(..), Kind::Decimal(..)))
}

#[derive(Default)]
struct Group {
    count: usize,
    skipped: usize,
    scalar: Option<Cell>,
    // Keep fully known comparison keys separate. A known probe only needs
    // to visit nullable rows if the exact hash probe misses.
    known: HashSet<Vec<KeyAtom>>,
    has_null: bool,
    nullable: Vec<Vec<ComparisonValue<Cell>>>,
}

enum SubqueryIndex {
    Grouped(Build),
    Exists { set: IntegerSet, negated: bool },
}

struct IntegerSet {
    keys: HashSet<i128, ahash::RandomState>,
    ticket: Reservation,
}

impl IntegerSet {
    fn insert(&mut self, key: i128) -> Result<()> {
        let cap = self.keys.capacity();
        if self.keys.len() == cap {
            if self.keys.contains(&key) {
                return Ok(());
            }
            // Insert-only std HashSet on the pinned toolchain: power-of-two
            // buckets, one control byte each plus a trailing control group.
            // Hold both allocations while rehashing. Never grow on duplicates.
            let buckets = if cap == 0 { 0 } else { cap.next_power_of_two() };
            let bytes = |n: usize| n.saturating_mul(size_of::<i128>() + 1).saturating_add(32);
            let old = if cap == 0 { 0 } else { bytes(buckets) };
            let new = bytes(buckets.saturating_mul(2).max(4));
            self.ticket.resize(old.saturating_add(new))?;
            self.keys
                .try_reserve(1)
                .map_err(|_| Error::resource("cannot grow integer subquery set"))?;
            self.ticket.resize(new)?;
        }
        self.keys.insert(key);
        Ok(())
    }
}

struct Build {
    groups: HashMap<Vec<KeyAtom>, Group>,
    bytes: usize,
    ticket: Reservation,
}

impl Build {
    fn insert(
        &mut self,
        binding: &SubqueryBinding,
        hashed: bool,
        chunk: &DataChunk,
        row: usize,
        key_width: usize,
    ) -> Result<()> {
        #[cfg(test)]
        TEST_GROUP_ROWS.set(TEST_GROUP_ROWS.get() + 1);
        let keys = (0..key_width)
            .map(|pos| chunk.value(SlotId(pos as u16), row).map(|v| v.into_cell()))
            .collect::<Result<Row>>()?;
        if keys.contains(&Cell::Null) {
            return Ok(());
        }
        let key = keys
            .iter()
            .map(canonical_atom)
            .collect::<Result<Vec<_>>>()?;
        let mut charge = |bytes| {
            self.bytes = self.bytes.saturating_add(bytes);
            self.ticket.resize(self.bytes)
        };
        let group = match self.groups.entry(key) {
            std::collections::hash_map::Entry::Occupied(entry) => entry.into_mut(),
            std::collections::hash_map::Entry::Vacant(entry) => {
                charge(
                    2 * (size_of::<Group>() + size_of::<Vec<KeyAtom>>())
                        + crate::types::row_size(&keys),
                )?;
                entry.insert(Group::default())
            }
        };
        if let Some(slice) = binding.partition_slice {
            if group.skipped < slice.offset {
                group.skipped += 1;
                return Ok(());
            }
            if slice.limit.is_some_and(|limit| group.count >= limit) {
                return Ok(());
            }
        }
        group.count = group.count.saturating_add(1);
        let value_width = match binding.mode {
            SubqueryMode::Exists { .. } => return Ok(()),
            SubqueryMode::Scalar if group.count > 1 => return Ok(()),
            SubqueryMode::Scalar | SubqueryMode::Compare { .. } => binding.values.len(),
        };
        let values = (key_width..key_width + value_width)
            .map(|pos| chunk.value(SlotId(pos as u16), row).map(|v| v.into_cell()))
            .collect::<Result<Row>>()?;
        let bytes = crate::types::row_size(&values).saturating_mul(2);
        match binding.mode {
            SubqueryMode::Scalar => {
                charge(bytes)?;
                group.scalar = values.into_iter().next();
            }
            SubqueryMode::Compare { .. } if values.as_slice() == [Cell::Null] => {
                group.has_null = true;
            }
            SubqueryMode::Compare { .. } if hashed && !values.contains(&Cell::Null) => {
                let atoms = values
                    .iter()
                    .map(canonical_atom)
                    .collect::<Result<Vec<_>>>()?;
                if !group.known.contains(&atoms) {
                    charge(bytes)?;
                    group.known.insert(atoms);
                }
            }
            SubqueryMode::Compare { .. } => {
                charge(bytes.saturating_add(
                    values.len() * (size_of::<ComparisonValue<Cell>>() - size_of::<Cell>()),
                ))?;
                group
                    .nullable
                    .push(values.into_iter().map(ComparisonValue::new).collect());
            }
            SubqueryMode::Exists { .. } => unreachable!(),
        }
        Ok(())
    }
}

fn compare_candidate(cancel: &AtomicBool, comparisons: &Counter<usize>) -> Result<()> {
    check_cancel(cancel)?;
    let count = comparisons.get() + 1;
    if count > 1_000_000 {
        return Err(crate::types::Error::resource(
            "subqueries exceed 1000000 comparison budget",
        ));
    }
    comparisons.set(count);
    #[cfg(test)]
    TEST_COMPARISONS.set(TEST_COMPARISONS.get() + 1);
    Ok(())
}

fn sql_bool(value: bool) -> Cell {
    Cell::Int(i64::from(value))
}

// A build may serve both exact and floating probes. Retain the original
// cell and lazily convert each decimal at most once per build/probe value.
struct ComparisonValue<T> {
    cell: T,
    double: OnceCell<f64>,
}

impl<T> ComparisonValue<T> {
    fn new(cell: T) -> Self {
        Self {
            cell,
            double: OnceCell::new(),
        }
    }

    fn decimal_as_double(&self, text: &str) -> Result<Cell> {
        if let Some(value) = self.double.get() {
            return Ok(Cell::Float(*value));
        }
        let value = text
            .parse::<f64>()
            .map_err(|_| bad("invalid DECIMAL value"))?;
        self.double
            .set(value)
            .expect("uninitialized decimal conversion");
        Ok(Cell::Float(value))
    }
}

fn compare_rows(
    left: &[ComparisonValue<&Cell>],
    right: &[ComparisonValue<Cell>],
    op: &BinaryOperator,
) -> Result<Option<bool>> {
    let equality = matches!(op, BinaryOperator::Eq | BinaryOperator::NotEq);
    let mut unknown = false;
    for (a, b) in left.iter().zip(right) {
        let order = match (a.cell, &b.cell) {
            (Cell::Null, _) | (_, Cell::Null) => {
                if !equality {
                    return Ok(None);
                }
                unknown = true;
                continue;
            }
            (Cell::Decimal(text), float @ Cell::Float(_)) => {
                crate::expr::compare(&a.decimal_as_double(text)?, float)?
            }
            (float @ Cell::Float(_), Cell::Decimal(text)) => {
                crate::expr::compare(float, &b.decimal_as_double(text)?)?
            }
            (a, b) => crate::expr::compare(a, b)?,
        };
        // An unequal pair decides equality even after a NULL, and decides
        // ordering before any later columns are examined.
        if !order.is_eq() {
            return Ok(Some(crate::expr::comparison_matches(order, op)?));
        }
    }
    if unknown {
        return Ok(None);
    }
    Ok(Some(crate::expr::comparison_matches(
        std::cmp::Ordering::Equal,
        op,
    )?))
}

impl Group {
    fn probe(
        &self,
        mode: &SubqueryMode,
        hashed: bool,
        left: &[Cell],
        cancel: &AtomicBool,
        comparisons: &Counter<usize>,
    ) -> Result<Cell> {
        match mode {
            SubqueryMode::Exists { negated } => Ok(sql_bool((self.count != 0) ^ negated)),
            SubqueryMode::Scalar => match self.count {
                0 => Ok(Cell::Null),
                1 => Ok(self.scalar.clone().expect("single subquery value")),
                _ => Err(crate::bind::scalar_subquery_multiple_rows()),
            },
            SubqueryMode::Compare { op, all, negated } => {
                if self.count == 0 {
                    return Ok(sql_bool(all ^ negated));
                }
                if left.len() == 1 && left[0] == Cell::Null {
                    return Ok(Cell::Null);
                }
                let mut unknown = self.has_null;
                if hashed {
                    let key = left
                        .iter()
                        .map(canonical_atom)
                        .collect::<Result<Vec<_>>>()?;
                    if left.contains(&Cell::Null) {
                        for other in &self.known {
                            compare_candidate(cancel, comparisons)?;
                            if key
                                .iter()
                                .zip(other)
                                .all(|(left, right)| *left == KeyAtom::Null || left == right)
                            {
                                unknown = true;
                                break;
                            }
                        }
                    } else if self.known.contains(&key) {
                        return Ok(sql_bool(!negated));
                    }
                }
                // Keep scalar probes on the stack and skip preparation on
                // a hash miss with no nullable rows.
                let scalar;
                let tuple;
                let left: &[ComparisonValue<&Cell>] = match left {
                    _ if self.nullable.is_empty() => &[],
                    [value] => {
                        scalar = [ComparisonValue::new(value)];
                        &scalar
                    }
                    values => {
                        tuple = values.iter().map(ComparisonValue::new).collect::<Vec<_>>();
                        &tuple
                    }
                };
                for right in &self.nullable {
                    compare_candidate(cancel, comparisons)?;
                    match compare_rows(left, right, op)? {
                        Some(value) if value != *all => return Ok(sql_bool(value ^ negated)),
                        None => unknown = true,
                        _ => {}
                    }
                }
                Ok(if unknown {
                    Cell::Null
                } else {
                    sql_bool(all ^ negated)
                })
            }
        }
    }
}

// The RHS is independent of the probing row. These slots select candidate
// subsets; the bound SELECT still applies the complete SQL predicate.
pub(super) struct DependentPlan {
    pub(super) reuse_slot: Option<usize>,
    // Index of the other consumer and index of the wider physical source.
    pub(super) candidate_peer: Option<(usize, usize)>,
    pub(super) charge_scans: bool,
    pub(super) reuse_partitions: bool,
    pub(super) check_scalar_before_case: bool,
    pub(super) limit_zero: bool,
    pub(super) right: PhysicalPlan,
    pub(super) schema: Schema,
    pub(super) equality: Vec<(usize, usize)>,
    pub(super) range: Option<RangeKey>,
    pub(super) prefix: Option<PrefixProbe>,
}

pub(super) struct PrefixProbe {
    pub(super) scan_id: usize,
    pub(super) fields: Vec<(usize, crate::types::Field)>,
}

#[derive(PartialEq, Eq)]
pub(super) struct RangeKey {
    pub(super) inner: usize,
    pub(super) outer: usize,
    pub(super) op: BinaryOperator,
    pub(super) scale: usize,
}

impl RangeKey {
    pub(super) fn scale_for(left: &Kind, right: &Kind) -> Option<usize> {
        fn digits(kind: &Kind) -> Option<(usize, usize)> {
            match kind {
                Kind::Decimal(p, s) => Some((p.checked_sub(*s)?, *s)),
                Kind::Uint64 => Some((20, 0)),
                kind if kind.is_integer() => Some((19, 0)),
                _ => None,
            }
        }
        let (left_whole, left_scale) = digits(left)?;
        let (right_whole, right_scale) = digits(right)?;
        let scale = left_scale.max(right_scale);
        (left_whole.max(right_whole).checked_add(scale)? <= 38).then_some(scale)
    }

    fn order(&self, cell: &Cell) -> Result<Option<i128>> {
        if *cell == Cell::Null {
            return Ok(None);
        }
        let exact = crate::decimal::FixedDecimal::from_cell(cell)
            .and_then(|d| {
                let shift = self.scale.checked_sub(d.scale)?;
                let factor = 10i128.checked_pow(u32::try_from(shift).ok()?)?;
                d.coefficient.checked_mul(factor)
            })
            .ok_or_else(|| bad("invalid numeric value in candidate range"))?;
        Ok(Some(exact))
    }
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct CandidateRow {
    chunk: usize,
    row: usize,
}

#[derive(Clone, Copy)]
struct Candidate {
    order: i128,
    location: CandidateRow,
}

struct CandidateIndex {
    chunks: Vec<DataChunk>,
    groups: HashMap<Vec<KeyAtom>, Vec<Candidate>>,
    memory: Reservation,
    bytes: usize,
}

fn correlation_key(values: impl Iterator<Item = Result<Cell>>) -> Result<Option<Vec<KeyAtom>>> {
    let mut result = Vec::new();
    for value in values {
        let value = value?;
        if value == Cell::Null {
            return Ok(None);
        }
        result.push(canonical_atom(&value)?);
    }
    Ok(Some(result))
}

pub(super) fn candidate_row_limit() -> usize {
    let limit = MAX_DEPENDENT_CANDIDATE_ROWS;
    #[cfg(test)]
    let limit = TEST_CANDIDATE_LIMIT.get().unwrap_or(limit);
    limit
}

pub(super) fn charge_candidate_rows(
    counter: &std::sync::atomic::AtomicUsize,
    limit: usize,
    rows: usize,
) -> Result<()> {
    counter
        .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |previous| {
            previous.checked_add(rows).filter(|&count| count <= limit)
        })
        .map_err(|_| Error::resource("dependent subqueries exceed candidate budget"))?;
    #[cfg(test)]
    TEST_CANDIDATE_ROWS.set(TEST_CANDIDATE_ROWS.get() + rows);
    Ok(())
}

impl CandidateIndex {
    fn charge(&mut self, bytes: usize) -> Result<()> {
        self.bytes = self.bytes.saturating_add(bytes);
        self.memory.resize(self.bytes)
    }

    fn insert(
        &mut self,
        plan: &DependentPlan,
        chunk: DataChunk,
        cancel: &AtomicBool,
    ) -> Result<()> {
        let chunk_id = self.chunks.len();
        let value = |slot, row| chunk.value(SlotId(slot as u16), row).map(|v| v.into_cell());
        for row in 0..chunk.selected().len() {
            check_cancel(cancel)?;
            let Some(key) =
                correlation_key(plan.equality.iter().map(|&(inner, _)| value(inner, row)))?
            else {
                continue;
            };
            let order = if let Some(range) = &plan.range {
                let Some(order) = range.order(&value(range.inner, row)?)? else {
                    continue;
                };
                order
            } else {
                0
            };
            let is_new = !self.groups.contains_key(&key);
            let key_bytes = if is_new {
                2 * (size_of::<Vec<KeyAtom>>()
                    + size_of::<Vec<Candidate>>()
                    + key.iter().map(KeyAtom::size_bytes).sum::<usize>())
            } else {
                0
            };
            self.charge(2 * size_of::<Candidate>() + key_bytes)?;
            self.groups.entry(key).or_default().push(Candidate {
                order,
                location: CandidateRow {
                    chunk: chunk_id,
                    row,
                },
            });
        }
        self.charge(2 * size_of::<DataChunk>())?;
        self.chunks.push(chunk);
        Ok(())
    }

    fn candidates(&self, plan: &DependentPlan, args: &[Cell]) -> Result<[&[Candidate]; 2]> {
        let Some(key) = correlation_key(
            plan.equality
                .iter()
                .map(|&(_, outer)| Ok(args[outer].clone())),
        )?
        else {
            return Ok([&[], &[]]);
        };
        let Some(rows) = self.groups.get(&key) else {
            return Ok([&[], &[]]);
        };
        let Some(range) = &plan.range else {
            return Ok([rows, &[]]);
        };
        let Some(value) = range.order(&args[range.outer])? else {
            return Ok([&[], &[]]);
        };
        let split = |inclusive| {
            rows.partition_point(|row| row.order < value || (inclusive && row.order == value))
        };
        match range.op {
            BinaryOperator::Eq => Ok([&rows[split(false)..split(true)], &[]]),
            BinaryOperator::Lt => Ok([&rows[..split(false)], &[]]),
            BinaryOperator::LtEq => Ok([&rows[..split(true)], &[]]),
            BinaryOperator::Gt => Ok([&rows[split(true)..], &[]]),
            BinaryOperator::GtEq => Ok([&rows[split(false)..], &[]]),
            BinaryOperator::NotEq => Ok([&rows[..split(false)], &rows[split(true)..]]),
            _ => Err(bad("invalid candidate range")),
        }
    }

    fn feed(
        &self,
        plan: &DependentPlan,
        args: &[Cell],
        exec: &ExecContext<'_, '_, '_>,
        stop: Option<&AtomicBool>,
        sink: &mut dyn FnMut(DataChunk) -> Result<()>,
    ) -> Result<()> {
        let batches = self.candidates(plan, args)?;
        let count = batches[0].len() + batches[1].len();
        let candidates = batches.into_iter().flatten();
        let mut ordered = Vec::new();
        let _order_memory = if plan.range.is_some() {
            let reservation = exec
                .budget
                .reserve(count.saturating_mul(size_of::<CandidateRow>()))?;
            ordered = candidates
                .clone()
                .map(|candidate| candidate.location)
                .collect();
            // The search index is ordered by the range key; restore input order
            // for unordered LIMIT and aggregate evaluation.
            check_cancel(exec.cancel)?;
            ordered.sort_unstable();
            check_cancel(exec.cancel)?;
            Some(reservation)
        } else {
            None
        };
        let rows = candidates
            .enumerate()
            .map(|(i, candidate)| ordered.get(i).copied().unwrap_or(candidate.location));
        let mut gather = ChunkGather::new(plan.schema.clone(), exec.budget);
        let mut values = Vec::with_capacity(plan.schema.fields.len());
        let mut scratch = exec.budget.reserve(0)?;
        for location in rows {
            if stop.is_some_and(|stop| stop.load(Ordering::Acquire)) {
                return Ok(());
            }
            check_cancel(exec.cancel)?;
            charge_candidate_rows(exec.dependent_candidate_rows, candidate_row_limit(), 1)?;
            values.clear();
            let chunk = &self.chunks[location.chunk];
            for slot in 0..plan.schema.fields.len() - args.len() {
                values.push(chunk.value(SlotId(slot as u16), location.row)?.into_cell());
            }
            values.extend_from_slice(args);
            scratch.resize(crate::types::row_size(&values))?;
            gather.push_cells(&values, exec.cancel, sink)?;
        }
        gather.flush(exec.cancel, sink)
    }
}

struct CachedPartition {
    result: Build,
    _key_memory: Reservation,
}

struct DependentRuntime {
    candidates: Option<std::rc::Rc<CandidateIndex>>,
    prefixes: RefCell<HashMap<Vec<KeyAtom>, CandidateIndex>>,
    partitions: RefCell<HashMap<(bool, Vec<KeyAtom>), CachedPartition>>,
}

pub(super) enum BatchFilter {
    Exists,
    Mark,
}
pub(super) trait SubqueryResults {
    fn batch_filter(&self, index: usize, args: &[BoundExpr]) -> Option<BatchFilter>;
    fn probe(&self, index: usize, hashed: bool, args: &[Cell]) -> Result<Cell>;
}

pub(super) struct SubqueryState {
    builds: Vec<OnceCell<SubqueryIndex>>,
    comparisons: Counter<usize>,
    dependent: Vec<OnceCell<DependentRuntime>>,
    _slots: Reservation,
}

impl SubqueryState {
    pub(super) fn new(budget: &crate::batch::lease::Budget, count: usize) -> Result<Self> {
        let slots = budget.reserve(count.saturating_mul(
            size_of::<OnceCell<SubqueryIndex>>() + size_of::<OnceCell<DependentRuntime>>(),
        ))?;
        Ok(Self {
            builds: (0..count).map(|_| OnceCell::new()).collect(),
            comparisons: Counter::new(0),
            dependent: (0..count).map(|_| OnceCell::new()).collect(),
            _slots: slots,
        })
    }
}

pub(super) struct SubqueryRuntime<'a, 'b, 'c, 'd> {
    pub(super) exec: &'d ExecContext<'a, 'b, 'c>,
    pub(super) plans: &'d [SubqueryPlan],
    pub(super) state: &'d SubqueryState,
}

impl SubqueryRuntime<'_, '_, '_, '_> {
    fn build_candidates(
        &self,
        plan: &DependentPlan,
        lookup: Option<(usize, &ScanLookup)>,
        scan: bool,
    ) -> Result<CandidateIndex> {
        let mut index = CandidateIndex {
            chunks: Vec::new(),
            groups: HashMap::new(),
            memory: self.exec.budget.reserve(0)?,
            bytes: 0,
        };
        if !scan {
            return Ok(index);
        }
        #[cfg(test)]
        {
            TEST_STARTS.set(TEST_STARTS.get() + 1);
            crate::exec_guard::record_vector_subquery_build();
        }
        super::scheduler::CpuPool::shared().run_nested(self.exec.cancel, |coordinator| {
            let filters = RuntimeFilterTable::new();
            let coordinator = RefCell::new(coordinator);
            let exec = ExecContext {
                coordinator: &coordinator,
                runtime_filters: &filters,
                candidates: None,
                lookup,
                ..self.exec.without_limit_stop()
            };
            plan.right.execute_subplan(&exec, &mut |chunk| {
                #[cfg(test)]
                TEST_BUILD_ROWS.set(TEST_BUILD_ROWS.get() + chunk.selected().len());
                #[cfg(test)]
                crate::exec_guard::record_subquery_build_rows(chunk.selected().len());
                index.insert(plan, chunk, exec.cancel)?;
                #[cfg(test)]
                super::route::TEST_CANDIDATE_READ_HOOK.with(|hook| {
                    if let Some(hook) = hook.borrow().as_ref() {
                        hook();
                    }
                });
                check_cancel(exec.cancel)
            })
        })?;
        if plan.range.is_some() {
            for group in index.groups.values_mut() {
                check_cancel(self.exec.cancel)?;
                group.sort_unstable_by_key(|candidate| candidate.order);
            }
        }
        Ok(index)
    }

    fn probe_dependent(
        &self,
        index: usize,
        plan: &SubqueryPlan,
        dependent: &DependentPlan,
        hashed: bool,
        args: &[Cell],
    ) -> Result<Cell> {
        let (dependency, left) = args.split_at(plan.binding.keys.len());
        if dependent.limit_zero {
            return Group::default().probe(
                &plan.binding.mode,
                hashed,
                left,
                self.exec.cancel,
                &self.state.comparisons,
            );
        }
        let slot = &self.state.dependent[dependent.reuse_slot.unwrap_or(index)];
        if slot.get().is_none() {
            let candidates = if dependent.prefix.is_none() {
                // Partition results stay local to each residual predicate.
                let (source, cached) = if let Some((peer, source)) = dependent.candidate_peer {
                    let source = self.plans[source]
                        .dependent
                        .as_deref()
                        .expect("candidate source");
                    let cached = self.state.dependent[peer]
                        .get()
                        .and_then(|state| state.candidates.clone());
                    (source, cached)
                } else {
                    (dependent, None)
                };
                Some(match cached {
                    Some(index) => index,
                    None => std::rc::Rc::new(self.build_candidates(source, None, true)?),
                })
            } else {
                None
            };
            slot.set(DependentRuntime {
                candidates,
                prefixes: RefCell::new(HashMap::new()),
                partitions: RefCell::new(HashMap::new()),
            })
            .map_err(|_| bad("reentered candidate build"))?;
        }
        let state = slot.get().expect("ready candidate index");
        let key = (
            hashed,
            dependency
                .iter()
                .map(|value| match value {
                    // Cache identity preserves values that compare equal but
                    // can have a different scalar representation.
                    Cell::Float(value) => Ok(KeyAtom::Float(value.to_bits())),
                    Cell::Decimal(text) => Ok(KeyAtom::WideDecimal(text.clone())),
                    other => canonical_atom(other),
                })
                .collect::<Result<Vec<_>>>()?,
        );
        let probe = |build: &Build| {
            let empty = Group::default();
            build.groups.get(&[][..]).unwrap_or(&empty).probe(
                &plan.binding.mode,
                hashed,
                left,
                self.exec.cancel,
                &self.state.comparisons,
            )
        };
        if dependent.reuse_partitions
            && let Some(partition) = state.partitions.borrow().get(&key)
        {
            return probe(&partition.result);
        }
        let key_memory = dependent
            .reuse_partitions
            .then(|| {
                self.exec.budget.reserve(
                    2 * (size_of::<CachedPartition>()
                        + size_of::<Vec<KeyAtom>>()
                        + key.1.iter().map(KeyAtom::size_bytes).sum::<usize>()),
                )
            })
            .transpose()?;
        let prefix_key = dependent.prefix.as_ref().map(|prefix| {
            prefix
                .fields
                .iter()
                .map(|(arg, _)| key.1[*arg].clone())
                .collect::<Vec<_>>()
        });
        if let (Some(prefix), Some(prefix_key)) = (&dependent.prefix, &prefix_key)
            && !state.prefixes.borrow().contains_key(prefix_key)
        {
            // Prefix indexes are rebuildable from this statement's snapshot.
            // Leave room for result partitions and the next build. A cached
            // complete dependency still returns above without another scan.
            if self.exec.budget.available() < self.exec.budget.used() {
                state.prefixes.borrow_mut().clear();
            }
            let values = prefix
                .fields
                .iter()
                .map(|(arg, field)| {
                    let value = &dependency[*arg];
                    (*value != Cell::Null)
                        .then(|| crate::schema::coerce(value.clone(), field).ok())
                        .flatten()
                })
                .collect::<Option<Vec<_>>>();
            let lookup = values.map(ScanLookup::PrimaryPrefix);
            let mut index = self.build_candidates(
                dependent,
                lookup.as_ref().map(|lookup| (prefix.scan_id, lookup)),
                lookup.is_some(),
            )?;
            index.charge(
                2 * (size_of::<CandidateIndex>()
                    + size_of::<Vec<KeyAtom>>()
                    + prefix_key.iter().map(KeyAtom::size_bytes).sum::<usize>()),
            )?;
            state
                .prefixes
                .borrow_mut()
                .insert(prefix_key.clone(), index);
        }
        let prefixes = state.prefixes.borrow();
        let candidates = match prefix_key {
            Some(prefix_key) => prefixes.get(&prefix_key).expect("ready prefix lookup"),
            None => state.candidates.as_deref().expect("ready candidate build"),
        };
        let mut build = Build {
            groups: HashMap::new(),
            bytes: 0,
            ticket: self.exec.budget.reserve(0)?,
        };
        let feed = |stop: Option<&AtomicBool>, sink: &mut dyn FnMut(DataChunk) -> Result<()>| {
            candidates.feed(dependent, dependency, self.exec, stop, sink)
        };
        #[cfg(test)]
        TEST_PARTITIONS.set(TEST_PARTITIONS.get() + 1);
        super::scheduler::CpuPool::shared().run_nested(self.exec.cancel, |coordinator| {
            let filters = RuntimeFilterTable::new();
            let coordinator = RefCell::new(coordinator);
            let exec = ExecContext {
                coordinator: &coordinator,
                runtime_filters: &filters,
                candidates: Some(&feed),
                charge_candidate_scans: dependent.charge_scans || self.exec.charge_candidate_scans,
                ..self.exec.without_limit_stop()
            };
            let stop_after = match plan.binding.mode {
                SubqueryMode::Scalar => 2,
                SubqueryMode::Exists { .. } => 1,
                _ => usize::MAX,
            };
            let mut rows = 0usize;
            plan.plan.execute_subplan_until(&exec, &mut |chunk| {
                for row in 0..chunk.selected().len() {
                    check_cancel(exec.cancel)?;
                    build.insert(&plan.binding, hashed, &chunk, row, 0)?;
                    rows = rows.saturating_add(1);
                    if rows >= stop_after {
                        return Ok(false);
                    }
                }
                Ok(true)
            })
        })?;
        let result = probe(&build)?;
        if let Some(key_memory) = key_memory {
            state.partitions.borrow_mut().insert(
                key,
                CachedPartition {
                    result: build,
                    _key_memory: key_memory,
                },
            );
        }
        Ok(result)
    }

    fn build(&self, plan: &SubqueryPlan, hashed: bool) -> Result<SubqueryIndex> {
        #[cfg(test)]
        {
            TEST_STARTS.set(TEST_STARTS.get() + 1);
            crate::exec_guard::record_vector_subquery_build();
        }
        let ticket = self.exec.budget.reserve(0)?;
        let mut build = match (&plan.binding.mode, plan.binding.keys.as_slice()) {
            (SubqueryMode::Exists { negated }, [kind])
                if kind.is_integer() && plan.binding.partition_slice.is_none() =>
            {
                SubqueryIndex::Exists {
                    set: IntegerSet {
                        keys: HashSet::default(),
                        ticket,
                    },
                    negated: *negated,
                }
            }
            _ => SubqueryIndex::Grouped(Build {
                groups: HashMap::new(),
                bytes: 0,
                ticket,
            }),
        };
        super::scheduler::CpuPool::shared().run_nested(self.exec.cancel, |coordinator| {
            let filters = RuntimeFilterTable::new();
            let coordinator = RefCell::new(coordinator);
            let exec = ExecContext {
                coordinator: &coordinator,
                runtime_filters: &filters,
                ..self.exec.without_limit_stop()
            };
            let stop_after = match plan.binding.mode {
                SubqueryMode::Scalar => 2,
                SubqueryMode::Exists { .. } => 1,
                _ => usize::MAX,
            };
            let independent = plan.binding.keys.is_empty();
            let mut rows = 0usize;
            plan.plan.execute_subplan_until(&exec, &mut |chunk| {
                for row in 0..chunk.selected().len() {
                    check_cancel(exec.cancel)?;
                    #[cfg(test)]
                    TEST_BUILD_ROWS.set(TEST_BUILD_ROWS.get() + 1);
                    #[cfg(test)]
                    crate::exec_guard::record_subquery_build_rows(1);
                    match &mut build {
                        SubqueryIndex::Exists { set, .. } => {
                            match KeyRef::from_batch_value(chunk.value(SlotId(0), row)?)? {
                                KeyRef::Null => continue,
                                KeyRef::Int(key) => set.insert(key)?,
                                _ => return Err(bad("invalid integer correlation key")),
                            }
                            #[cfg(test)]
                            {
                                TEST_EXISTS_KEYS.set(set.keys.len());
                                if TEST_CANCEL_EXISTS.replace(false) {
                                    exec.cancel.store(true, Ordering::Release);
                                }
                            }
                            continue;
                        }
                        SubqueryIndex::Grouped(groups) => groups.insert(
                            &plan.binding,
                            hashed,
                            &chunk,
                            row,
                            plan.binding.keys.len(),
                        )?,
                    }
                    rows = rows.saturating_add(1);
                    if independent && rows >= stop_after {
                        return Ok(false);
                    }
                }
                Ok(true)
            })?;
            Ok(build)
        })
    }

    fn with_build<T>(
        &self,
        index: usize,
        plan: &SubqueryPlan,
        hashed: bool,
        probe: impl FnOnce(&SubqueryIndex) -> Result<T>,
    ) -> Result<T> {
        if let Some(shared) = &plan.shared {
            // Shared only by closed, deterministic RHS plans in this statement.
            let mut state = shared
                .0
                .lock()
                .map_err(|_| crate::types::storage("shared subquery build lock poisoned"))?;
            let slot = &mut state[usize::from(hashed)];
            if slot.is_none() {
                *slot = Some(self.build(plan, hashed)?);
            }
            return probe(slot.as_ref().expect("ready shared subquery build"));
        }
        let slot = &self.state.builds[index];
        if slot.get().is_none() {
            let build = self.build(plan, hashed)?;
            if slot.set(build).is_err() {
                return Err(bad("reentered subquery build"));
            }
        }
        probe(slot.get().expect("ready subquery build"))
    }
}

impl SubqueryResults for SubqueryRuntime<'_, '_, '_, '_> {
    fn batch_filter(&self, index: usize, args: &[BoundExpr]) -> Option<BatchFilter> {
        let binding = &self.plans.get(index)?.binding;
        if !binding.batch_filter {
            return None;
        }
        match &binding.mode {
            SubqueryMode::Exists { .. } => Some(BatchFilter::Exists),
            SubqueryMode::Compare { .. }
                if matches!(
                    args.get(binding.keys.len()..),
                    Some([BoundExpr::Slot { kind, .. }]) if kind.is_integer()
                ) =>
            {
                Some(BatchFilter::Mark)
            }
            _ => None,
        }
    }

    fn probe(&self, index: usize, hashed: bool, args: &[Cell]) -> Result<Cell> {
        check_cancel(self.exec.cancel)?;
        #[cfg(test)]
        crate::exec_guard::record_subquery_probe();
        let plan = self
            .plans
            .get(index)
            .ok_or_else(|| bad("invalid subquery slot"))?;
        if let Some(dependent) = &plan.dependent {
            return self.probe_dependent(index, plan, dependent, hashed, args);
        }
        let (keys, left) = args.split_at(plan.binding.keys.len());
        if keys.contains(&Cell::Null)
            || plan
                .binding
                .partition_slice
                .is_some_and(|slice| slice.limit == Some(0))
        {
            return Group::default().probe(
                &plan.binding.mode,
                hashed,
                left,
                self.exec.cancel,
                &self.state.comparisons,
            );
        }
        self.with_build(index, plan, hashed, |index| {
            let build = match index {
                SubqueryIndex::Exists { set, negated } => {
                    let KeyRef::Int(key) = KeyRef::from_cell(&keys[0])? else {
                        return Err(bad("invalid integer correlation probe"));
                    };
                    #[cfg(test)]
                    TEST_EXISTS_PROBES.set(TEST_EXISTS_PROBES.get() + 1);
                    return Ok(sql_bool(set.keys.contains(&key) ^ negated));
                }
                SubqueryIndex::Grouped(build) => build,
            };
            let key = keys
                .iter()
                .map(canonical_atom)
                .collect::<Result<Vec<_>>>()?;
            let empty = Group::default();
            build.groups.get(&key).unwrap_or(&empty).probe(
                &plan.binding.mode,
                hashed,
                left,
                self.exec.cancel,
                &self.state.comparisons,
            )
        })
    }
}

#[cfg(test)]
thread_local! {
    pub(super) static TEST_GROUP_ROWS: Counter<usize> = const { Counter::new(0) };
    pub(super) static TEST_EXISTS_KEYS: Counter<usize> = const { Counter::new(0) };
    pub(super) static TEST_EXISTS_PROBES: Counter<usize> = const { Counter::new(0) };
    pub(super) static TEST_CANCEL_EXISTS: Counter<bool> = const { Counter::new(false) };
    pub(super) static TEST_STARTS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    pub(super) static TEST_BUILD_ROWS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    pub(super) static TEST_PREFIX_ROWS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    pub(super) static TEST_CANDIDATE_LIMIT: Counter<Option<usize>> = const { Counter::new(None) };
    pub(super) static TEST_CANDIDATE_ROWS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    pub(super) static TEST_PARTITIONS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    pub(super) static TEST_COMPARISONS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[test]
fn integer_exists_growth_charges_both_tables_and_releases() {
    use crate::batch::lease::Budget;
    let parent = Budget::new(200);
    let budget = Budget::with_parent(1024, &parent);
    let mut set = IntegerSet {
        keys: HashSet::default(),
        ticket: budget.reserve(0).unwrap(),
    };
    for k in [0, 1, 2, 2] {
        set.insert(k).unwrap();
    }
    assert_eq!(set.keys.len(), 3);
    assert_eq!(set.insert(3).unwrap_err().code, 1037);
    assert_eq!(set.keys.len(), 3);
    assert_eq!(budget.used(), parent.used());
    drop(set);
    assert_eq!((budget.used(), parent.used()), (0, 0));
}
