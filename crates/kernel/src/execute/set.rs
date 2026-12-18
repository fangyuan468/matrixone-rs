//! Type alignment and execution for binary SQL set operations.
use std::collections::BTreeMap;

use sqlparser::ast::{Expr, Ident, SelectItem, SetExpr, SetOperator};

use crate::{
    batch::{DataChunk, SlotId, lease::Budget},
    context::EvalContext,
    keys::{EqualityKey, equality_key},
    types::{Cell, Error, Kind, Result, Schema, check_cancel},
};

use super::physical::{ChunkGather, ExecContext, PhysicalPlan, is_limit_stopped};

pub(crate) fn union_column_expressions(body: &SetExpr, width: usize) -> Vec<Option<&Expr>> {
    let select = match body {
        SetExpr::Select(select) => select,
        SetExpr::Query(query) => {
            return union_column_expressions(query.body.as_ref(), width);
        }
        SetExpr::SetOperation { left, right, .. } => {
            let left = union_column_expressions(left, width);
            let right = union_column_expressions(right, width);
            return left
                .into_iter()
                .zip(right)
                .map(|(left, right)| {
                    let left_null = left.is_some_and(crate::conditional::null_literal);
                    let right_null = right.is_some_and(crate::conditional::null_literal);
                    // The children have already been typed. Only an all-NULL
                    // column remains untyped. No other single expression
                    // represents every row of a nested set.
                    if left_null && right_null { left } else { None }
                })
                .collect();
        }
        _ => return vec![None; width],
    };
    let wildcards = select
        .projection
        .iter()
        .filter(|item| matches!(item, SelectItem::Wildcard(_)))
        .count();
    if wildcards > 1 {
        return vec![None; width];
    }
    let direct = select.projection.len() - wildcards;
    let wildcard_width = width.saturating_sub(direct);
    let mut expressions = Vec::with_capacity(width);
    for item in &select.projection {
        match item {
            SelectItem::Wildcard(_) => {
                expressions.extend(std::iter::repeat_n(None, wildcard_width));
            }
            SelectItem::UnnamedExpr(expr) | SelectItem::ExprWithAlias { expr, .. } => {
                expressions.push(Some(expr));
            }
            _ => return vec![None; width],
        }
    }
    if expressions.len() == width {
        expressions
    } else {
        vec![None; width]
    }
}

fn union_decimal_kind(kinds: &[&Kind]) -> Result<Kind> {
    let mut scale = 0usize;
    let mut integral = 0usize;
    for kind in kinds {
        let (width, decimal_scale) = match kind {
            Kind::Decimal(precision, scale) => (precision.saturating_sub(*scale), *scale),
            Kind::Int8 | Kind::Uint8 => (3, 0),
            Kind::Int16 | Kind::Uint16 => (5, 0),
            Kind::Int24 | Kind::Uint24 | Kind::Int32 | Kind::Uint32 => (10, 0),
            Kind::Int => (19, 0),
            Kind::Uint64 => (20, 0),
            _ => unreachable!(),
        };
        integral = integral.max(width);
        scale = scale.max(decimal_scale);
    }
    let precision = integral.checked_add(scale).ok_or_else(|| {
        Error::unsupported("UNION DECIMAL type alignment precision is not implemented")
    })?;
    if precision > 65 {
        return Err(Error::unsupported(
            "UNION DECIMAL type alignment beyond 65 digits is not implemented",
        ));
    }
    Ok(Kind::Decimal(precision, scale))
}

pub(crate) fn union_kind(
    left: &Kind,
    left_expr: Option<&Expr>,
    right: &Kind,
    right_expr: Option<&Expr>,
) -> Result<Kind> {
    if left == right {
        return Ok(left.clone());
    }
    if left_expr.is_some_and(crate::conditional::null_literal) {
        return Ok(right.clone());
    }
    if right_expr.is_some_and(crate::conditional::null_literal) {
        return Ok(left.clone());
    }
    let kinds = [left, right];
    if kinds.iter().any(|kind| kind.is_text())
        && kinds.iter().all(|kind| kind.is_text() || kind.is_number())
    {
        // MO mixedStringNumericToVarchar uses the maximum VARCHAR width.
        return Ok(Kind::Varchar(65535));
    }
    if kinds.iter().all(|kind| kind.is_number()) {
        let decimal = kinds.iter().any(|kind| matches!(kind, Kind::Decimal(..)));
        let floating = kinds
            .iter()
            .any(|kind| matches!(kind, Kind::Float | Kind::Float32));
        if decimal {
            if floating {
                // MO coalesce aligns approximate and decimal operands to DOUBLE.
                return Ok(Kind::Float);
            }
            return union_decimal_kind(&kinds);
        }
        if kinds.iter().any(|kind| **kind == Kind::Float) {
            return Ok(Kind::Float);
        }
        if kinds.iter().any(|kind| **kind == Kind::Float32) {
            return Ok(Kind::Float32);
        }
    }
    let fallback = Expr::Identifier(Ident::new("union_branch"));
    let target = crate::conditional::validate_function(
        "coalesce",
        &[
            left_expr.unwrap_or(&fallback),
            right_expr.unwrap_or(&fallback),
        ],
        &[left.clone(), right.clone()],
        crate::bind::validate_comparison_operands,
    )?;
    // buildUnion resets implicit DATETIME casts to scale 0, but a direct
    // match of DATETIME operands keeps the first operand's scale.
    if matches!(target, Kind::DateTime(_)) && !kinds.iter().all(|k| matches!(k, Kind::DateTime(_)))
    {
        return Ok(Kind::DateTime(0));
    }
    Ok(target)
}

fn calendar_kind(kind: &Kind) -> bool {
    matches!(kind, Kind::Date | Kind::DateTime(_) | Kind::Timestamp(_))
}

pub(super) struct SetCast {
    pub(super) source: Kind,
    pub(super) target: Kind,
    pub(super) exact_literal: Option<Cell>,
}

impl SetCast {
    pub(super) fn validate(&self, untyped_null: bool) -> Result<()> {
        let source = &self.source;
        let target = &self.target;
        if untyped_null
            || source == target
            || (source.is_number() && *target == Kind::Bool)
            || (calendar_kind(source) && matches!(target, Kind::DateTime(_) | Kind::Timestamp(_)))
        {
            return Ok(());
        }
        if target.is_text() {
            crate::string_cast::validate(source, target.clone()).map(|_| ())
        } else if matches!(target, Kind::Decimal(..)) {
            crate::decimal::validate_cast(source, false, target.clone()).map(|_| ())
        } else if target.is_number() {
            crate::numeric_cast::validate(source, target.clone()).map(|_| ())
        } else {
            Err(Error::unsupported(
                "UNION branch result conversion is not implemented",
            ))
        }
    }

    fn convert(&self, value: Cell, context: EvalContext<'_>) -> Result<Cell> {
        if value == Cell::Null {
            return Ok(value);
        }
        let value = self.exact_literal.clone().unwrap_or(value);
        let target = &self.target;
        if &self.source == target {
            return Ok(value);
        }
        if *target == Kind::Bool {
            return crate::conditional::coerce_bool(value);
        }
        if let Kind::DateTime(scale) = target {
            let mut local = match value {
                Cell::Timestamp(utc) => crate::timestamp::display(&utc, context.time_zone)?,
                Cell::DateTime(local) => local,
                other => return crate::datetime::cast(other, *scale),
            };
            if *scale < 6 {
                local.truncate(if *scale == 0 { 19 } else { 20 + *scale });
            }
            return crate::datetime::cast(Cell::Text(local), 6);
        }
        if let Kind::Timestamp(scale) = target {
            return crate::timestamp::cast(value, *scale, context.time_zone);
        }
        if target.is_text() {
            crate::string_cast::convert(value, &self.source, target, context.time_zone, true)
        } else if matches!(target, Kind::Decimal(..)) {
            crate::decimal::cast(value, target)
        } else if target.is_number() {
            crate::numeric_cast::cast(value, target)
        } else {
            Err(Error::unsupported(
                "UNION branch result conversion is not implemented",
            ))
        }
    }
}

pub(super) struct SetBranch {
    pub(super) plan: PhysicalPlan,
    pub(super) casts: Vec<SetCast>,
}

type RowFilter<'a> = dyn FnMut(&[Cell]) -> Result<bool> + 'a;

impl SetBranch {
    pub(super) fn is_passthrough(&self) -> bool {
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
                for (col, cast) in self.casts.iter().enumerate() {
                    let value = chunk.value(SlotId(col as u16), row)?.into_cell();
                    cells.push(cast.convert(value, context)?);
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

    fn count(&mut self, row: &[Cell]) -> Result<&mut usize> {
        let key = row.iter().map(equality_key).collect::<Result<Vec<_>>>()?;
        match self.counts.entry(key) {
            std::collections::btree_map::Entry::Occupied(entry) => Ok(entry.into_mut()),
            std::collections::btree_map::Entry::Vacant(entry) => {
                let bytes = row.iter().fold(128usize, |sum, value| {
                    sum.saturating_add(128)
                        .saturating_add(crate::aggregate::core::payload(value))
                });
                let reserved = self.bytes.saturating_add(bytes);
                if reserved > crate::sort::distinct_memory_limit() {
                    return Err(Error::resource("set operation exceeds DISTINCT key budget"));
                }
                self.memory.resize(reserved)?;
                self.bytes = reserved;
                Ok(entry.insert(0))
            }
        }
    }

    fn matches(&mut self, row: &[Cell], consume: bool) -> Result<bool> {
        let key = row.iter().map(equality_key).collect::<Result<Vec<_>>>()?;
        let Some(count) = self.counts.get_mut(&key).filter(|count| **count != 0) else {
            return Ok(false);
        };
        if consume {
            *count -= 1;
        }
        Ok(true)
    }
}

pub(super) struct SetOp {
    pub(super) operator: SetOperator,
    pub(super) all: bool,
    pub(super) left: SetBranch,
    pub(super) right: SetBranch,
    pub(super) schema: Schema,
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
