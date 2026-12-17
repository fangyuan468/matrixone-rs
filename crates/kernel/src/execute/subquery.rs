use std::cell::{Cell as Counter, OnceCell, RefCell};
use std::collections::{HashMap, HashSet};
use std::mem::size_of;
use std::sync::{Arc, Mutex, atomic::AtomicBool};

use sqlparser::ast::BinaryOperator;

use super::{
    expression::{KeyAtom, canonical_atom},
    physical::{ExecContext, PhysicalPlan, RuntimeFilterTable},
};
use crate::{
    batch::{DataChunk, SlotId, lease::Reservation},
    types::{Cell, Kind, Result, Row, bad, check_cancel},
};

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

#[derive(Clone)]
pub(super) struct SubqueryBinding {
    pub(super) mode: SubqueryMode,
    pub(super) keys: Vec<Kind>,
    pub(super) values: Vec<Kind>,
    pub(super) literal_nulls: Vec<bool>,
    pub(super) in_predicate: bool,
}

impl SubqueryBinding {
    pub(super) fn same_build(&self, other: &Self) -> bool {
        std::mem::discriminant(&self.mode) == std::mem::discriminant(&other.mode)
            && self.values == other.values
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
}

#[derive(Default)]
pub(super) struct SharedBuild(Mutex<[Option<Build>; 2]>);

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
    scalar: Option<Cell>,
    // Keep fully known comparison keys separate. A known probe only needs
    // to visit nullable rows if the exact hash probe misses.
    known: HashSet<Vec<KeyAtom>>,
    has_null: bool,
    nullable: Vec<Row>,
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
    ) -> Result<()> {
        let key_width = binding.keys.len();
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
                        + crate::join::row_size(&keys),
                )?;
                entry.insert(Group::default())
            }
        };
        group.count = group.count.saturating_add(1);
        let value_width = match binding.mode {
            SubqueryMode::Exists { .. } => return Ok(()),
            SubqueryMode::Scalar if group.count > 1 => return Ok(()),
            SubqueryMode::Scalar | SubqueryMode::Compare { .. } => binding.values.len(),
        };
        let values = (key_width..key_width + value_width)
            .map(|pos| chunk.value(SlotId(pos as u16), row).map(|v| v.into_cell()))
            .collect::<Result<Row>>()?;
        let bytes = crate::join::row_size(&values).saturating_mul(2);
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
                charge(bytes)?;
                group.nullable.push(values);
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

fn compare_rows<'a>(
    left: &[Cell],
    right: impl IntoIterator<Item = &'a Cell>,
    op: &BinaryOperator,
) -> Result<Option<bool>> {
    let mut unknown = false;
    for (left, right) in left.iter().zip(right) {
        if *left == Cell::Null || *right == Cell::Null {
            unknown = true;
        } else if !crate::expr::comparison_matches(crate::expr::compare(left, right)?, op)? {
            return Ok(Some(false));
        }
    }
    Ok((!unknown).then_some(true))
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

pub(super) trait SubqueryResults {
    fn probe(&self, index: usize, hashed: bool, args: &[Cell]) -> Result<Cell>;
}

pub(super) struct SubqueryRuntime<'a, 'b, 'c, 'd> {
    exec: &'d ExecContext<'a, 'b, 'c>,
    plans: &'d [SubqueryPlan],
    builds: Vec<OnceCell<Build>>,
    comparisons: Counter<usize>,
    _slots: Reservation,
}

impl<'a, 'b, 'c, 'd> SubqueryRuntime<'a, 'b, 'c, 'd> {
    pub(super) fn new(
        exec: &'d ExecContext<'a, 'b, 'c>,
        plans: &'d [SubqueryPlan],
    ) -> Result<Self> {
        let slots = exec
            .budget
            .reserve(plans.len().saturating_mul(size_of::<OnceCell<Build>>()))?;
        Ok(Self {
            exec,
            plans,
            builds: (0..plans.len()).map(|_| OnceCell::new()).collect(),
            comparisons: Counter::new(0),
            _slots: slots,
        })
    }

    fn build(&self, plan: &SubqueryPlan, hashed: bool) -> Result<Build> {
        #[cfg(test)]
        {
            TEST_STARTS.set(TEST_STARTS.get() + 1);
            crate::exec_guard::record_vector_subquery_build();
        }
        let mut build = Build {
            groups: HashMap::new(),
            bytes: 0,
            ticket: self.exec.budget.reserve(0)?,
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
                    build.insert(&plan.binding, hashed, &chunk, row)?;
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
}

impl SubqueryResults for SubqueryRuntime<'_, '_, '_, '_> {
    fn probe(&self, index: usize, hashed: bool, args: &[Cell]) -> Result<Cell> {
        check_cancel(self.exec.cancel)?;
        let plan = self
            .plans
            .get(index)
            .ok_or_else(|| bad("invalid subquery slot"))?;
        let (keys, left) = args.split_at(plan.binding.keys.len());
        if keys.contains(&Cell::Null) {
            return Group::default().probe(
                &plan.binding.mode,
                hashed,
                left,
                self.exec.cancel,
                &self.comparisons,
            );
        }
        let key = keys
            .iter()
            .map(canonical_atom)
            .collect::<Result<Vec<_>>>()?;
        let probe = |build: &Build| {
            let empty = Group::default();
            build.groups.get(&key).unwrap_or(&empty).probe(
                &plan.binding.mode,
                hashed,
                left,
                self.exec.cancel,
                &self.comparisons,
            )
        };
        if let Some(shared) = &plan.shared {
            // Shared only by closed, deterministic RHS plans in this statement.
            let mut state = shared.0.lock().unwrap();
            let slot = &mut state[usize::from(hashed)];
            if slot.is_none() {
                *slot = Some(self.build(plan, hashed)?);
            }
            return probe(slot.as_ref().expect("ready shared subquery build"));
        }
        let slot = &self.builds[index];
        if slot.get().is_none() {
            let build = self.build(plan, hashed)?;
            if slot.set(build).is_err() {
                return Err(bad("reentered subquery build"));
            }
        }
        probe(slot.get().expect("ready subquery build"))
    }
}

#[cfg(test)]
thread_local! {
    pub(super) static TEST_STARTS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    pub(super) static TEST_BUILD_ROWS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    pub(super) static TEST_COMPARISONS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}
