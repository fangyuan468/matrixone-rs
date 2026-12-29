//! Execution and duplicate accounting for binary SQL set operations.
use super::{ChunkGather, ExecContext, PhysicalPlan, is_limit_stopped};
use crate::{
    batch::{DataChunk, SlotId, lease::Budget},
    execute::set::SetCast,
    keys::{EqualityKey, equality_key},
    types::{Cell, Error, Result, Schema, check_cancel},
};
use sqlparser::ast::SetOperator;
use std::collections::BTreeMap;

pub(in crate::execute) struct SetBranch {
    pub(in crate::execute) plan: PhysicalPlan,
    pub(in crate::execute) casts: Vec<SetCast>,
}

type RowFilter<'a> = dyn FnMut(&[Cell]) -> Result<bool> + 'a;

impl SetBranch {
    pub(in crate::execute) fn is_passthrough(&self) -> bool {
        self.casts
            .iter()
            .all(|cast| cast.source == cast.target && cast.exact_literal.is_none())
    }

    fn consume(
        &self,
        exec: &ExecContext<'_, '_, '_>,
        schema: &Schema,
        mut keep: Option<&mut RowFilter<'_>>,
        sink: &mut dyn FnMut(DataChunk) -> Result<()>,
    ) -> Result<()> {
        let context = exec
            .eval_env
            .context
            .ok_or_else(|| Error::unsupported("set operation requires an evaluation context"))?;
        let passthrough = self.is_passthrough();
        if passthrough && keep.is_none() {
            return self.plan.execute_subplan(exec, sink);
        }
        let mut gather = ChunkGather::new(schema.clone(), exec.budget);
        let base = self.casts.len() * size_of::<Cell>();
        let mut scratch = exec.budget.reserve(base)?;
        let mut cells = Vec::with_capacity(self.casts.len());
        self.plan.execute_subplan(exec, &mut |mut chunk| {
            if is_limit_stopped(exec) {
                return Ok(());
            }
            let count = chunk.selected().len();
            let _selection = if passthrough {
                Some(exec.budget.reserve(count * size_of::<u32>())?)
            } else {
                None
            };
            let mut kept = if passthrough {
                Vec::with_capacity(count)
            } else {
                Vec::new()
            };
            for row in 0..chunk.selected().len() {
                check_cancel(exec.cancel)?;
                cells.clear();
                let mut bytes = base;
                for (col, cast) in self.casts.iter().enumerate() {
                    let value = chunk.value(SlotId(col as u16), row)?;
                    let input = value.payload_bytes();
                    if input != 0 {
                        // Retain the source until its conversion has produced the target.
                        scratch.resize(
                            bytes
                                .saturating_add(input)
                                .saturating_add(if cast.source == cast.target { 0 } else { input }),
                        )?;
                    }
                    let cell = cast.convert(value.into_cell(), context)?;
                    bytes = bytes.saturating_add(crate::types::row_cell_payload(&cell));
                    scratch.resize(bytes)?;
                    cells.push(cell);
                }
                if match keep.as_deref_mut() {
                    Some(keep) => keep(&cells)?,
                    None => true,
                } {
                    if passthrough {
                        kept.push(row as u32);
                    } else {
                        gather.push_cells(&cells, exec.cancel, sink)?;
                        if is_limit_stopped(exec) {
                            return Ok(());
                        }
                    }
                }
            }
            if passthrough {
                if kept.is_empty() {
                    return Ok(());
                }
                if kept.len() != chunk.selected().len() {
                    chunk.select(crate::batch::SelectionVector::from_indices(
                        exec.budget,
                        &kept,
                    )?)?;
                }
                sink(chunk)
            } else {
                gather.flush(exec.cancel, sink)
            }
        })
    }
}

struct KeyCounts {
    counts: BTreeMap<Vec<EqualityKey>, usize>,
    memory: crate::batch::lease::Reservation,
    bytes: usize,
}

impl KeyCounts {
    fn new(budget: &Budget) -> Result<Self> {
        Ok(Self {
            counts: BTreeMap::new(),
            memory: budget.reserve(0)?,
            bytes: 0,
        })
    }

    fn key(&mut self, row: &[Cell]) -> Result<(Vec<EqualityKey>, usize)> {
        let reserved = row
            .iter()
            .fold(self.bytes.saturating_add(128), |sum, value| {
                sum.saturating_add(128)
                    .saturating_add(crate::aggregate::core::key_payload(value))
            });
        self.memory.resize(reserved)?;
        let key = row.iter().map(equality_key).collect::<Result<Vec<_>>>()?;
        Ok((key, reserved))
    }

    fn count(&mut self, row: &[Cell]) -> Result<&mut usize> {
        let (key, reserved) = self.key(row)?;
        match self.counts.entry(key) {
            std::collections::btree_map::Entry::Occupied(entry) => {
                self.memory.resize(self.bytes)?;
                Ok(entry.into_mut())
            }
            std::collections::btree_map::Entry::Vacant(entry) => {
                if reserved > crate::sort::distinct_memory_limit() {
                    return Err(Error::resource("set operation exceeds DISTINCT key budget"));
                }
                self.bytes = reserved;
                Ok(entry.insert(0))
            }
        }
    }

    fn matches(&mut self, row: &[Cell], consume: bool) -> Result<bool> {
        let (key, _) = self.key(row)?;
        let count = self.counts.get_mut(&key);
        drop(key);
        self.memory.resize(self.bytes)?;
        let Some(count) = count.filter(|count| **count != 0) else {
            return Ok(false);
        };
        if consume {
            *count -= 1;
        }
        Ok(true)
    }
}

pub(in crate::execute) struct SetOp {
    pub(in crate::execute) operator: SetOperator,
    pub(in crate::execute) all: bool,
    pub(in crate::execute) left: SetBranch,
    pub(in crate::execute) right: SetBranch,
    pub(in crate::execute) schema: Schema,
}

impl SetOp {
    pub(super) fn execute(
        &self,
        exec: &ExecContext<'_, '_, '_>,
        sink: &mut dyn FnMut(DataChunk) -> Result<()>,
    ) -> Result<()> {
        if is_limit_stopped(exec) {
            return Ok(());
        }
        if self.operator == SetOperator::Union && self.all {
            self.left.consume(exec, &self.schema, None, sink)?;
            return self.right.consume(exec, &self.schema, None, sink);
        }
        let mut seen = KeyCounts::new(exec.budget)?;
        let mut unique = |row: &[Cell]| {
            if self.all {
                return Ok(true);
            }
            let count = seen.count(row)?;
            let first = *count == 0;
            *count = 1;
            Ok(first)
        };
        if self.operator == SetOperator::Union {
            self.left
                .consume(exec, &self.schema, Some(&mut unique), sink)?;
            if !is_limit_stopped(exec) {
                self.right
                    .consume(exec, &self.schema, Some(&mut unique), sink)?;
            }
            return Ok(());
        }

        let mut counts = KeyCounts::new(exec.budget)?;
        self.right.consume(
            &exec.without_limit_stop(),
            &self.schema,
            Some(&mut |row| {
                *counts.count(row)? += 1;
                Ok(false)
            }),
            &mut |_| Ok(()),
        )?;
        self.left.consume(
            exec,
            &self.schema,
            Some(&mut |row| {
                let intersect = self.operator == SetOperator::Intersect;
                let found = counts.matches(row, intersect && self.all)?;
                if found == intersect {
                    unique(row)
                } else {
                    Ok(false)
                }
            }),
            sink,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vector_keys_charge_canonical_width_before_retaining_or_probing() {
        let n = 4096;
        let row = [Cell::Vector(vec![0.; n])];
        let bytes = 256 + n * size_of::<u64>();
        let budget = Budget::new(bytes * 2);
        let mut keys = KeyCounts::new(&budget).unwrap();
        *keys.count(&row).unwrap() = 1;
        assert_eq!(budget.used(), bytes);
        assert!(keys.matches(&[Cell::Vector64(vec![-0.; n])], true).unwrap());
        assert_eq!(budget.used(), bytes);
        assert_eq!(budget.peak(), bytes * 2);
        assert!(!keys.matches(&row, true).unwrap());
        drop(keys);
        assert_eq!(budget.used(), 0);
        let small = Budget::new(bytes - 1);
        let mut keys = KeyCounts::new(&small).unwrap();
        assert_eq!(keys.count(&row).unwrap_err().code, 1037);
        assert!(keys.counts.is_empty());
        assert_eq!(small.used(), 0);
    }
}
