//! Bound queries, logical operations and semantics-preserving rewrites.
use crate::batch::SlotId;
use crate::execute::expression::{BoundExpr, BoundPredicate};
use crate::execute::plan::{AggregateSpec, JoinOutputSlot, JoinType, RuntimeTarget, SetOperator};
use crate::keys::ComparisonOp;
use crate::query::{ParallelPredicate, ScanTest};
use crate::sort::SortDirection;
use crate::types::Schema;
use crate::types::{Cell, Kind};
use sqlparser::ast::Expr;
use std::sync::Arc;

/// One scope owns its slot numbering. Nested queries remain logical until
/// the enclosing statement is executed or explained.
pub(super) struct BoundQuery {
    pub(super) root: LogicalPlan,
    pub(super) output_width: usize,
    pub(super) subqueries: Vec<BoundSubquery>,
    pub(super) division_by_zero_is_error: bool,
}

pub(super) type BoundSubquery = crate::execute::plan::Subquery<BoundQuery, usize>;
pub(super) type BoundDependent = crate::execute::plan::Dependent<BoundQuery>;

impl BoundQuery {
    pub(super) fn is_safe_candidate(&self) -> bool {
        fn safe_input(op: &LogicalPlan) -> bool {
            match op {
                // Fused scan predicates only compare bound scalar columns
                // with constants validated when the scan program is built.
                LogicalPlan::Scan(_) => true,
                LogicalPlan::Derived(derived) => derived.plan.is_safe_candidate(),
                LogicalPlan::Spool(spool) => spool.safe_candidate,
                LogicalPlan::Set(set) if set.operator == SetOperator::Union && set.all => {
                    [&set.left, &set.right]
                        .into_iter()
                        .all(|branch| branch.is_passthrough() && branch.plan.is_safe_candidate())
                }
                LogicalPlan::Project { input, exprs, .. } => {
                    exprs
                        .iter()
                        .all(|expr| matches!(expr, BoundExpr::Slot { .. } | BoundExpr::Const(_)))
                        && safe_input(input)
                }
                _ => false,
            }
        }
        self.subqueries.is_empty() && safe_input(&self.root)
    }

    pub(super) fn discard_existence_projection(&mut self) -> crate::types::Result<()> {
        let mut root = &mut self.root;
        while let LogicalPlan::Limit { input, .. } = root {
            root = input;
        }
        if let LogicalPlan::Project { input, .. } = root {
            *root = std::mem::replace(&mut **input, LogicalPlan::OneRow);
        }
        if let LogicalPlan::Sort { keys, input, .. } = root
            && let LogicalPlan::Project {
                exprs, split_count, ..
            } = input.as_mut()
        {
            // Preserve order keys, including output aliases and ordinals.
            for (index, expr) in exprs.iter_mut().enumerate() {
                if !keys.iter().any(|(key, _)| {
                    matches!(key, BoundExpr::Slot { slot, .. } if usize::from(slot.0) == index)
                }) {
                    if split_count.as_ref().is_some_and(|(projection, _, _)| *projection == index) {
                        *split_count = None;
                    }
                    *expr = BoundExpr::Const(
                        crate::batch::TypedScalar::new(expr.kind().clone(), crate::types::Cell::Null)?
                    );
                }
            }
        }
        Ok(())
    }
}

pub(super) struct BoundScan {
    pub(super) scan_id: usize,
    pub(super) table: String,
    pub(super) schema: Schema,
    pub(super) predicate: Option<crate::query::ParallelPredicate>,
    pub(super) prune: Vec<(usize, crate::storage::column_engine_read::PruneOp)>,
    /// Table indexes, in consumer order, including duplicates.
    pub(super) columns: Vec<usize>,
    pub(super) join_keys: Vec<usize>,
    pub(super) lookup: Option<crate::execute::plan::ScanLookup>,
    pub(super) ivfflat_query: Option<(Box<sqlparser::ast::Query>, Option<crate::sql::RankMode>)>,
    pub(super) fulltext_filter: Option<Box<Expr>>,
    pub(super) include_row_key: bool,
}

pub(super) struct BoundDerived {
    #[cfg(test)]
    pub(super) trace: Option<(String, bool)>,
    pub(super) plan: BoundQuery,
    pub(super) identity_schema: Option<Schema>,
    pub(super) view_scope: Option<crate::context::ViewScope>,
}

pub(super) struct SpoolRef {
    pub(super) id: usize,
    pub(super) schema: Schema,
    pub(super) safe_candidate: bool,
}

pub(super) enum JoinCondition {
    Equi {
        keys: Vec<(SlotId, Kind, SlotId, Kind)>,
        runtime_targets: Vec<Option<RuntimeTarget>>,
        probe_runtime_targets: Vec<Option<RuntimeTarget>>,
    },
    Other {
        build_schema: Schema,
    },
}

pub(super) struct BoundJoin {
    pub(super) join_type: JoinType,
    pub(super) probe: LogicalPlan,
    pub(super) build: LogicalPlan,
    pub(super) condition: JoinCondition,
    pub(super) build_projected: Vec<SlotId>,
    pub(super) probe_schema: Schema,
    pub(super) output_sources: Vec<JoinOutputSlot>,
    pub(super) output_schema: Schema,
    pub(super) residual: Option<BoundPredicate>,
    pub(super) residual_sources: Vec<JoinOutputSlot>,
    pub(super) residual_schema: Option<Schema>,
}

impl BoundJoin {
    // Payload offsets in the output have already been compacted. Preserve the
    // key order and physical scan targets while remapping each child's slots.
    fn prune_inputs(&mut self) {
        let (keys, build_schema) = match &mut self.condition {
            JoinCondition::Equi { keys, .. } => (keys.as_mut_slice(), None),
            JoinCondition::Other { build_schema } => (&mut [][..], Some(build_schema)),
        };
        let build = self
            .build_projected
            .iter()
            .map(|s| usize::from(s.0))
            .chain(keys.iter().map(|(s, ..)| usize::from(s.0)));
        if let Some(map) = self.build.prune_join_input(build, build_schema) {
            for slot in &mut self.build_projected {
                *slot = map[usize::from(slot.0)];
            }
            for (slot, ..) in keys.iter_mut() {
                *slot = map[usize::from(slot.0)];
            }
        }
        let probe = self
            .output_sources
            .iter()
            .filter_map(|source| match source {
                JoinOutputSlot::Probe(index) => Some(*index),
                JoinOutputSlot::Build(_) => None,
            })
            .chain(keys.iter().map(|(_, _, s, _)| usize::from(s.0)));
        if let Some(map) = self
            .probe
            .prune_join_input(probe, Some(&mut self.probe_schema))
        {
            for source in &mut self.output_sources {
                if let JoinOutputSlot::Probe(i) = source {
                    *i = usize::from(map[*i].0);
                }
            }
            for (_, _, slot, _) in keys {
                *slot = map[usize::from(slot.0)];
            }
        }
    }
}

pub(super) enum LogicalPlan {
    OneRow,
    CandidateInput,
    Scan(Box<BoundScan>),
    TableFunction {
        source: Box<crate::series::BoundSource>,
        label: String,
        schema: Schema,
    },
    Derived(Box<BoundDerived>),
    Set(Box<crate::execute::plan::Set<BoundQuery>>),
    Spool(Arc<SpoolRef>),
    Window {
        input: Box<Self>,
        plan: Box<crate::execute::window::WindowPlan>,
        output_schema: Schema,
    },
    Apply {
        input: Box<Self>,
        source: crate::execute::plan::ApplySource,
        left_schema: Box<Schema>,
        output_schema: Schema,
    },
    Join(Box<BoundJoin>),
    Filter {
        input: Box<Self>,
        predicate: BoundPredicate,
    },
    Aggregate {
        input: Box<Self>,
        group_by: Vec<BoundExpr>,
        aggregates: Vec<AggregateSpec>,
        output_schema: Schema,
        json_distinct: bool,
    },
    Project {
        input: Box<Self>,
        exprs: Vec<BoundExpr>,
        output_schema: Schema,
        split_count: Option<(usize, crate::batch::SlotId, crate::types::Kind)>,
    },
    Sort {
        input: Box<Self>,
        keys: Vec<(BoundExpr, SortDirection)>,
        limit: Option<usize>,
        offset: usize,
        output_schema: Schema,
    },
    Limit {
        input: Box<Self>,
        limit: Option<usize>,
        offset: usize,
    },
}

impl LogicalPlan {
    fn known_output_schema(&self) -> Option<&Schema> {
        match self {
            Self::Project { output_schema, .. }
            | Self::Sort { output_schema, .. }
            | Self::Aggregate { output_schema, .. } => Some(output_schema),
            // A scan's table schema describes storage, not its reordered output.
            Self::Scan(op) => (op.columns.len() == op.schema.fields.len()
                && op.columns.iter().enumerate().all(|(i, &col)| i == col))
            .then_some(&op.schema),
            Self::Set(op) => Some(&op.schema),
            Self::Spool(op) => Some(&op.schema),
            Self::Window { output_schema, .. } | Self::Apply { output_schema, .. } => {
                Some(output_schema)
            }
            Self::Join(op) => Some(&op.output_schema),
            Self::TableFunction { schema, .. } => Some(schema),
            Self::Filter { input, .. } | Self::Limit { input, .. } => input.known_output_schema(),
            Self::OneRow | Self::CandidateInput | Self::Derived(_) => None,
        }
    }

    fn split_conjuncts(pred: BoundPredicate, out: &mut Vec<BoundPredicate>) {
        match pred {
            BoundPredicate::And(left, right) => {
                Self::split_conjuncts(*left, out);
                Self::split_conjuncts(*right, out);
            }
            other => out.push(other),
        }
    }

    fn combine_conjuncts(preds: Vec<BoundPredicate>) -> Option<BoundPredicate> {
        let mut iter = preds.into_iter();
        let first = iter.next()?;
        Some(iter.fold(first, |acc, p| {
            BoundPredicate::And(Box::new(acc), Box::new(p))
        }))
    }

    fn is_identity_projection(
        exprs: &[BoundExpr],
        output_schema: &Schema,
        input_schema: &Schema,
    ) -> bool {
        if exprs.len() != output_schema.fields.len()
            || output_schema.fields.len() != input_schema.fields.len()
        {
            return false;
        }
        exprs.iter().enumerate().all(|(idx, expr)| {
            matches!(
                expr,
                BoundExpr::Slot { slot, kind }
                    if slot.0 as usize == idx
                        && *kind == output_schema.fields[idx].kind
                        && *kind == input_schema.fields[idx].kind
            )
        })
    }

    fn pure_slot_map(
        exprs: &[BoundExpr],
        output_schema: &Schema,
    ) -> Option<Vec<crate::batch::SlotId>> {
        if exprs.len() != output_schema.fields.len() {
            return None;
        }
        exprs
            .iter()
            .enumerate()
            .map(|(idx, expr)| match expr {
                BoundExpr::Slot { slot, kind } if *kind == output_schema.fields[idx].kind => {
                    Some(*slot)
                }
                _ => None,
            })
            .collect()
    }

    fn plain_scan(scan: &BoundScan) -> bool {
        !scan.include_row_key
            && scan.lookup.is_none()
            && scan.ivfflat_query.is_none()
            && scan.fulltext_filter.is_none()
    }

    // projection_width has checked that all intermediate projections and
    // both sides of UNION ALL preserve values. LIMIT and joins remain filter
    // barriers. Build every destination before changing any branch.
    fn filter_targets<'a>(
        &'a mut self,
        tests: &[ScanTest],
        map: &dyn Fn(usize) -> Option<usize>,
        targets: &mut Vec<(&'a mut BoundScan, ParallelPredicate)>,
    ) -> Option<()> {
        match self {
            Self::Scan(scan) => {
                let program = ParallelPredicate::with_tests(
                    scan.schema.fields.len(),
                    scan.predicate.as_ref(),
                    tests,
                    |slot| scan.columns.get(map(slot)?).copied(),
                )?;
                targets.push((scan, program));
            }
            Self::Derived(d) => d.plan.root.filter_targets(tests, map, targets)?,
            Self::Set(set) => {
                set.left.plan.root.filter_targets(tests, map, targets)?;
                set.right.plan.root.filter_targets(tests, map, targets)?;
            }
            Self::Project { input, exprs, .. } => {
                let resolve = |slot| match exprs.get(map(slot)?)? {
                    BoundExpr::Slot { slot, .. } => Some(usize::from(slot.0)),
                    _ => None,
                };
                input.filter_targets(tests, &resolve, targets)?;
            }
            _ => return None,
        }
        Some(())
    }

    fn push_scan_test(&mut self, predicate: &BoundPredicate) -> Option<()> {
        fn comparison(left: &BoundExpr, op: ComparisonOp, right: &BoundExpr) -> Option<ScanTest> {
            let (slot, kind, value, op) = match (left, right) {
                (BoundExpr::Slot { slot, kind }, BoundExpr::Const(c)) => (slot, kind, c, op),
                (BoundExpr::Const(c), BoundExpr::Slot { slot, kind }) => {
                    (slot, kind, c, op.reversed())
                }
                _ => return None,
            };
            let slot = usize::from(slot.0);
            if kind.is_integer() && value.kind().is_integer() {
                let literal = match value.value() {
                    Cell::Int(n) => *n,
                    Cell::UInt(n) => i64::try_from(*n).ok()?,
                    _ => return None,
                };
                return Some(ScanTest::Integer { slot, op, literal });
            }
            if *kind == Kind::Date && *value.kind() == Kind::Date {
                let Cell::Date(text) = value.value() else {
                    return None;
                };
                let literal = crate::batch::canonical_date_days(text)?;
                return Some(ScanTest::Date { slot, op, literal });
            }
            if matches!(kind, Kind::Decimal(1..=38, _))
                && (value.kind().is_integer() || matches!(value.kind(), Kind::Decimal(..)))
            {
                let literal = crate::decimal::FixedDecimal::from_cell(value.value())?;
                return Some(ScanTest::Decimal { slot, op, literal });
            }
            if kind.is_text() && value.kind().is_text() {
                let Cell::Text(text) = value.value() else {
                    return None;
                };
                return Some(ScanTest::Text {
                    slot,
                    op,
                    literal: text.clone(),
                });
            }
            None
        }
        fn emit(predicate: &BoundPredicate, out: &mut Vec<ScanTest>) -> Option<()> {
            let test = match predicate {
                BoundPredicate::And(left, right) | BoundPredicate::Or(left, right) => {
                    emit(left, out)?;
                    emit(right, out)?;
                    if matches!(predicate, BoundPredicate::And(..)) {
                        ScanTest::And
                    } else {
                        ScanTest::Or
                    }
                }
                BoundPredicate::Between {
                    expr,
                    low,
                    high,
                    negated: false,
                } => {
                    out.push(comparison(expr, ComparisonOp::GtEq, low)?);
                    out.push(comparison(expr, ComparisonOp::LtEq, high)?);
                    ScanTest::And
                }
                BoundPredicate::IsNull { expr, negated } => {
                    let BoundExpr::Slot { slot, .. } = expr.as_ref() else {
                        return None;
                    };
                    ScanTest::Null {
                        slot: usize::from(slot.0),
                        negated: *negated,
                    }
                }
                BoundPredicate::Compare { left, op, right } => comparison(left, *op, right)?,
                _ => return None,
            };
            out.push(test);
            Some(())
        }

        let mut tests = Vec::new();
        emit(predicate, &mut tests)?;
        self.projection_width()?;
        let mut targets = Vec::new();
        self.filter_targets(&tests, &Some, &mut targets)?;
        for (scan, program) in targets {
            scan.predicate = Some(program);
        }
        Some(())
    }

    /// A derived input can feed an aggregate, expression or join directly.
    /// Return the surviving global positions for its consumer's slot binder.
    pub(super) fn retain_input_columns(
        &mut self,
        range: std::ops::Range<usize>,
        needed: &std::collections::BTreeSet<usize>,
    ) -> Vec<usize> {
        if self.projection_width() != Some(range.len()) || range.is_empty() {
            return range.collect();
        }
        let mut globals: Vec<_> = needed.range(range.clone()).copied().collect();
        if globals.is_empty() {
            // Keep a real column as the row carrier for COUNT(*) etc.
            globals.push(range.start);
        }
        if globals.len() < range.len() {
            let slots: Vec<_> = globals
                .iter()
                .map(|g| SlotId((g - range.start) as u16))
                .collect();
            *self = std::mem::replace(self, Self::OneRow).project_columns(&slots);
        }
        globals
    }

    /// Only discard pure slot references. Set membership, coercions, errors,
    /// volatile expressions, views, row identities and shared spools are barriers.
    fn projection_width(&self) -> Option<usize> {
        match self {
            Self::Scan(scan) if Self::plain_scan(scan) => Some(scan.columns.len()),
            Self::Limit { input, .. } => input.projection_width(),
            Self::Project {
                input,
                exprs,
                output_schema,
                split_count: None,
            } => {
                let width = input.projection_width()?;
                let slots = Self::pure_slot_map(exprs, output_schema)?;
                slots
                    .iter()
                    .all(|s| usize::from(s.0) < width)
                    .then_some(slots.len())
            }
            Self::Derived(d)
                if d.view_scope.is_none()
                    && d.identity_schema.is_none()
                    && d.plan.subqueries.is_empty() =>
            {
                d.plan
                    .root
                    .projection_width()
                    .filter(|&width| width == d.plan.output_width)
            }
            Self::Set(set) if set.all && set.operator == SetOperator::Union => {
                let width = set.schema.fields.len();
                [&set.left, &set.right]
                    .into_iter()
                    .all(|branch| {
                        branch.is_passthrough()
                            && branch.casts.len() == width
                            && branch.plan.subqueries.is_empty()
                            && branch.plan.output_width == width
                            && branch.plan.root.projection_width() == Some(width)
                    })
                    .then_some(width)
            }
            Self::Join(j)
                if j.residual.is_none()
                    && j.residual_sources.is_empty()
                    && !j.join_type.is_semi_or_anti() =>
            {
                Some(j.output_sources.len())
            }
            _ => None,
        }
    }

    fn prune_join_input(
        &mut self,
        needed: impl Iterator<Item = usize>,
        schema: Option<&mut Schema>,
    ) -> Option<Vec<SlotId>> {
        let width = self.projection_width()?;
        if width < 2
            || width > usize::from(u16::MAX)
            || schema.as_ref().is_some_and(|s| s.fields.len() != width)
        {
            return None;
        }
        let mut used = vec![false; width];
        for index in needed {
            *used.get_mut(index)? = true;
        }
        if !used.contains(&true) {
            // Even a payload-free cross join needs a row carrier.
            used[0] = true;
        }
        if !used.contains(&false) {
            return None;
        }
        let mut map = vec![SlotId(0); width];
        let mut slots = Vec::new();
        for (i, keep) in used.into_iter().enumerate() {
            if keep {
                map[i] = SlotId(slots.len() as u16);
                slots.push(SlotId(i as u16));
            }
        }
        if let Some(schema) = schema {
            schema.fields = slots
                .iter()
                .map(|s| schema.fields[usize::from(s.0)].clone())
                .collect();
        }
        *self = std::mem::replace(self, Self::OneRow).project_columns(&slots);
        Some(map)
    }

    // projection_width validated every child before the first destructive
    // change. Repeated consumers may reference the same input column.
    fn project_columns(self, slots: &[SlotId]) -> Self {
        let indexes = || slots.iter().map(|slot| usize::from(slot.0));
        match self {
            Self::Scan(mut scan) => {
                scan.columns = indexes().map(|i| scan.columns[i]).collect();
                Self::Scan(scan)
            }
            Self::Limit {
                input,
                limit,
                offset,
            } => Self::Limit {
                input: Box::new(input.project_columns(slots)),
                limit,
                offset,
            },
            Self::Project {
                input,
                exprs,
                output_schema,
                split_count,
            } => {
                // Only pure projections are eligible. Keep the original
                // projection intact if that invariant is ever relaxed.
                let Some(map) = Self::pure_slot_map(&exprs, &output_schema) else {
                    return Self::Project {
                        input,
                        exprs,
                        output_schema,
                        split_count,
                    };
                };
                let mapped = indexes().map(|i| map[i]).collect::<Vec<_>>();
                input.project_columns(&mapped)
            }
            Self::Derived(mut d) => {
                d.plan.root = d.plan.root.project_columns(slots);
                d.plan.output_width = slots.len();
                Self::Derived(d)
            }
            Self::Set(mut set) => {
                for branch in [&mut set.left, &mut set.right] {
                    branch.casts = indexes().map(|i| branch.casts[i].clone()).collect();
                    let root = std::mem::replace(&mut branch.plan.root, Self::OneRow);
                    branch.plan.root = root.project_columns(slots);
                    branch.plan.output_width = slots.len();
                }
                set.schema.fields = indexes().map(|i| set.schema.fields[i].clone()).collect();
                Self::Set(set)
            }
            Self::Join(mut join) => {
                join.output_sources = indexes().map(|i| join.output_sources[i]).collect();
                join.output_schema.fields = indexes()
                    .map(|i| join.output_schema.fields[i].clone())
                    .collect();
                // Payload positions are distinct from input slots and from
                // the output positions. Compact them without losing duplicates.
                let mut remap = vec![None; join.build_projected.len()];
                let mut payload = Vec::new();
                for source in &mut join.output_sources {
                    if let JoinOutputSlot::Build(i) = source {
                        *i = *remap[*i].get_or_insert_with(|| {
                            payload.push(join.build_projected[*i]);
                            payload.len() - 1
                        });
                    }
                }
                join.build_projected = payload;
                join.prune_inputs();
                Self::Join(join)
            }
            other => other,
        }
    }

    /// Apply semantics-preserving logical rewrites before lowering to `PhysicalOp`:
    /// - merge adjacent `Filter` nodes into a single conjunctive `Filter`
    /// - push `Filter` below pure-slot `Project` and unbounded `Sort`
    /// - fuse outer pure-slot `Project` into an inner `Project`
    /// - eliminate redundant identity `Project` nodes
    /// - push `Limit` through pure-slot `Project` and fold into unbounded `Sort` (Top-N)
    /// - combine nested `Limit` nodes
    pub(super) fn optimize(self) -> Self {
        match self {
            Self::OneRow
            | Self::CandidateInput
            | Self::Scan(_)
            | Self::TableFunction { .. }
            | Self::Derived(_)
            | Self::Set(_)
            | Self::Spool(_) => self,
            Self::Window {
                input,
                plan,
                output_schema,
            } => Self::Window {
                input: Box::new(input.optimize()),
                plan,
                output_schema,
            },
            Self::Apply {
                input,
                source,
                left_schema,
                output_schema,
            } => Self::Apply {
                input: Box::new(input.optimize()),
                source,
                left_schema,
                output_schema,
            },
            Self::Join(mut op) => {
                op.probe = op.probe.optimize();
                op.build = op.build.optimize();
                Self::Join(op)
            }
            Self::Filter { input, predicate } => {
                if matches!(
                    &predicate,
                    BoundPredicate::Expr(expr)
                        if matches!(
                            expr.as_ref(),
                            BoundExpr::Const(scalar)
                                if matches!(scalar.value(), crate::types::Cell::Int(v) if *v != 0)
                                    || matches!(scalar.value(), crate::types::Cell::UInt(v) if *v != 0)
                        )
                ) {
                    return input.optimize();
                }
                match input.optimize() {
                    mut source @ (Self::Scan(_) | Self::Derived(_) | Self::Set(_)) => {
                        if source.push_scan_test(&predicate).is_some() {
                            source
                        } else {
                            Self::Filter {
                                input: Box::new(source),
                                predicate,
                            }
                        }
                    }
                    Self::Filter {
                        input: inner,
                        predicate: prev,
                    } => Self::Filter {
                        input: inner,
                        predicate: BoundPredicate::And(Box::new(prev), Box::new(predicate)),
                    },
                    Self::Project {
                        input: proj_input,
                        exprs,
                        output_schema,
                        split_count: None,
                    } => {
                        let mut predicate = predicate;
                        if let Some(slot_map) = Self::pure_slot_map(&exprs, &output_schema)
                            && predicate.try_remap_slots(&slot_map)
                        {
                            let pushed = Self::Filter {
                                input: proj_input,
                                predicate,
                            }
                            .optimize();
                            return Self::Project {
                                input: Box::new(pushed),
                                exprs,
                                output_schema,
                                split_count: None,
                            }
                            .optimize();
                        }
                        Self::Filter {
                            input: Box::new(Self::Project {
                                input: proj_input,
                                exprs,
                                output_schema,
                                split_count: None,
                            }),
                            predicate,
                        }
                    }
                    Self::Sort {
                        input: sort_input,
                        keys,
                        limit: None,
                        offset: 0,
                        output_schema,
                    } => {
                        let pushed = Self::Filter {
                            input: sort_input,
                            predicate,
                        }
                        .optimize();
                        Self::Sort {
                            input: Box::new(pushed),
                            keys,
                            limit: None,
                            offset: 0,
                            output_schema,
                        }
                    }
                    Self::Join(mut op)
                        if op.join_type == JoinType::Inner
                            && matches!(op.condition, JoinCondition::Equi { .. }) =>
                    {
                        let probe_map: Vec<Option<crate::batch::SlotId>> = op
                            .output_sources
                            .iter()
                            .map(|src| match *src {
                                JoinOutputSlot::Probe(idx) => {
                                    Some(crate::batch::SlotId(idx as u16))
                                }
                                JoinOutputSlot::Build(_) => None,
                            })
                            .collect();
                        let build_map: Vec<Option<crate::batch::SlotId>> = op
                            .output_sources
                            .iter()
                            .map(|src| match *src {
                                JoinOutputSlot::Build(idx) => op.build_projected.get(idx).copied(),
                                JoinOutputSlot::Probe(_) => None,
                            })
                            .collect();
                        let mut conjuncts = Vec::new();
                        Self::split_conjuncts(predicate, &mut conjuncts);
                        let mut probe_preds = Vec::new();
                        let mut build_preds = Vec::new();
                        let mut remaining = Vec::new();
                        for mut pred in conjuncts {
                            if !pred.is_infallible_for_pushdown() || !pred.references_any_slot() {
                                remaining.push(pred);
                            } else if pred.try_remap_optional_slots(&probe_map) {
                                probe_preds.push(pred);
                            } else if pred.try_remap_optional_slots(&build_map) {
                                build_preds.push(pred);
                            } else {
                                remaining.push(pred);
                            }
                        }
                        if let Some(predicate) = Self::combine_conjuncts(probe_preds) {
                            op.probe = Self::Filter {
                                input: Box::new(op.probe),
                                predicate,
                            }
                            .optimize();
                        }
                        if let Some(predicate) = Self::combine_conjuncts(build_preds) {
                            op.build = Self::Filter {
                                input: Box::new(op.build),
                                predicate,
                            }
                            .optimize();
                        }
                        let join = Self::Join(op);
                        match Self::combine_conjuncts(remaining) {
                            Some(rem) => Self::Filter {
                                input: Box::new(join),
                                predicate: rem,
                            },
                            None => join,
                        }
                    }
                    other => Self::Filter {
                        input: Box::new(other),
                        predicate,
                    },
                }
            }
            Self::Aggregate {
                input,
                group_by,
                aggregates,
                output_schema,
                json_distinct,
            } => Self::Aggregate {
                input: Box::new(input.optimize()),
                group_by,
                aggregates,
                output_schema,
                json_distinct,
            },
            Self::Project {
                input,
                exprs,
                output_schema,
                split_count,
            } => {
                let opt_input = input.optimize();
                if split_count.is_none()
                    && opt_input.known_output_schema().is_some_and(|in_schema| {
                        Self::is_identity_projection(&exprs, &output_schema, in_schema)
                    })
                {
                    return opt_input;
                }
                if split_count.is_none()
                    && let Some(slot_map) = Self::pure_slot_map(&exprs, &output_schema)
                {
                    if !slot_map.is_empty()
                        && let Some(width) = opt_input.projection_width()
                        && slot_map.iter().all(|s| usize::from(s.0) < width)
                        && (slot_map.len() < width || {
                            let mut used = vec![false; width];
                            for s in &slot_map {
                                used[usize::from(s.0)] = true;
                            }
                            used.contains(&false)
                        })
                    {
                        return opt_input.project_columns(&slot_map);
                    }
                    if let Self::Project {
                        input: inner_input,
                        exprs: inner_exprs,
                        output_schema: inner_schema,
                        split_count: None,
                    } = opt_input
                    {
                        let can_fuse = slot_map.iter().all(|s| (s.0 as usize) < inner_exprs.len())
                            && {
                                let mut seen = vec![false; inner_exprs.len()];
                                slot_map.iter().all(|s| {
                                    let idx = s.0 as usize;
                                    let fresh = !seen[idx];
                                    seen[idx] = true;
                                    fresh
                                })
                            };
                        if can_fuse
                            && (inner_exprs
                                .iter()
                                .all(|e| matches!(e, BoundExpr::Slot { .. } | BoundExpr::Const(_)))
                                || slot_map.len() == inner_exprs.len()
                                    && slot_map
                                        .iter()
                                        .enumerate()
                                        .all(|(i, s)| usize::from(s.0) == i))
                        {
                            let mut inner_opts: Vec<Option<BoundExpr>> =
                                inner_exprs.into_iter().map(Some).collect();
                            let fused: Vec<BoundExpr> = slot_map
                                .iter()
                                .map(|s| inner_opts[s.0 as usize].take().expect("unique slot"))
                                .collect();
                            return Self::Project {
                                input: inner_input,
                                exprs: fused,
                                output_schema,
                                split_count: None,
                            }
                            .optimize();
                        }
                        return Self::Project {
                            input: Box::new(Self::Project {
                                input: inner_input,
                                exprs: inner_exprs,
                                output_schema: inner_schema,
                                split_count: None,
                            }),
                            exprs,
                            output_schema,
                            split_count: None,
                        };
                    }
                    return Self::Project {
                        input: Box::new(opt_input),
                        exprs,
                        output_schema,
                        split_count: None,
                    };
                }
                Self::Project {
                    input: Box::new(opt_input),
                    exprs,
                    output_schema,
                    split_count,
                }
            }
            Self::Sort {
                input,
                keys,
                limit,
                offset,
                output_schema,
            } => Self::Sort {
                input: Box::new(input.optimize()),
                keys,
                limit,
                offset,
                output_schema,
            },
            Self::Limit {
                input,
                limit,
                offset,
            } => match input.optimize() {
                Self::Sort {
                    input: sort_input,
                    keys,
                    limit: None,
                    offset: 0,
                    output_schema,
                } => {
                    if limit == Some(0) {
                        Self::Limit {
                            input: sort_input,
                            limit: Some(0),
                            offset: 0,
                        }
                    } else {
                        Self::Sort {
                            input: sort_input,
                            keys,
                            limit,
                            offset,
                            output_schema,
                        }
                    }
                }
                Self::Project {
                    input: proj_input,
                    exprs,
                    output_schema,
                    split_count: None,
                } if Self::pure_slot_map(&exprs, &output_schema).is_some() => {
                    let pushed = Self::Limit {
                        input: proj_input,
                        limit,
                        offset,
                    }
                    .optimize();
                    Self::Project {
                        input: Box::new(pushed),
                        exprs,
                        output_schema,
                        split_count: None,
                    }
                    .optimize()
                }
                Self::Limit {
                    input: inner,
                    limit: inner_limit,
                    offset: inner_offset,
                } => {
                    let combined_offset = inner_offset.saturating_add(offset);
                    let remaining_inner = inner_limit.map(|n| n.saturating_sub(offset));
                    let combined_limit = match (remaining_inner, limit) {
                        (Some(a), Some(b)) => Some(a.min(b)),
                        (Some(a), None) => Some(a),
                        (None, Some(b)) => Some(b),
                        (None, None) => None,
                    };
                    Self::Limit {
                        input: inner,
                        limit: combined_limit,
                        offset: combined_offset,
                    }
                }
                other => Self::Limit {
                    input: Box::new(other),
                    limit,
                    offset,
                },
            },
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::execute::physical::PhysicalOp;
    impl LogicalPlan {
        fn lower(self) -> PhysicalOp {
            super::super::lower::Generator::default()
                .operator(self.optimize())
                .unwrap()
        }
    }

    #[test]
    fn logical_limit_folds_into_unbounded_sort() {
        let plan = LogicalPlan::Limit {
            input: Box::new(LogicalPlan::Sort {
                input: Box::new(LogicalPlan::OneRow),
                keys: vec![],
                limit: None,
                offset: 0,
                output_schema: crate::execute::schema(vec![]),
            }),
            limit: Some(10),
            offset: 2,
        };
        let lowered = plan.lower();
        match lowered {
            PhysicalOp::Sort(sort) => {
                assert_eq!(sort.limit, Some(10));
                assert_eq!(sort.offset, 2);
            }
            _ => panic!("expected Limit to fold into Sort"),
        }
    }

    #[test]
    fn logical_adjacent_filters_merge_into_conjunction() {
        let p1 = BoundPredicate::IsNull {
            expr: Box::new(BoundExpr::Slot {
                slot: crate::batch::SlotId(0),
                kind: crate::types::Kind::Int,
            }),
            negated: true,
        };
        let p2 = BoundPredicate::IsNull {
            expr: Box::new(BoundExpr::Slot {
                slot: crate::batch::SlotId(1),
                kind: crate::types::Kind::Int,
            }),
            negated: true,
        };
        let plan = LogicalPlan::Filter {
            input: Box::new(LogicalPlan::Filter {
                input: Box::new(LogicalPlan::OneRow),
                predicate: p1,
            }),
            predicate: p2,
        };
        match plan.lower() {
            PhysicalOp::Filter(filter) => {
                assert!(matches!(filter.predicate, BoundPredicate::And(_, _)));
                assert!(matches!(*filter.input, PhysicalOp::OneRow));
            }
            _ => panic!("expected merged FilterOp"),
        }
    }

    #[test]
    fn logical_identity_project_is_eliminated_over_matching_schema() {
        let schema = crate::execute::schema(vec![crate::types::Kind::Int]);
        let plan = LogicalPlan::Project {
            input: Box::new(LogicalPlan::Sort {
                input: Box::new(LogicalPlan::OneRow),
                keys: vec![],
                limit: None,
                offset: 0,
                output_schema: schema.clone(),
            }),
            exprs: vec![BoundExpr::Slot {
                slot: crate::batch::SlotId(0),
                kind: crate::types::Kind::Int,
            }],
            output_schema: schema,
            split_count: None,
        };
        assert!(matches!(plan.lower(), PhysicalOp::Sort(_)));
    }

    #[test]
    fn logical_nested_limits_combine() {
        let plan = LogicalPlan::Limit {
            input: Box::new(LogicalPlan::Limit {
                input: Box::new(LogicalPlan::OneRow),
                limit: Some(10),
                offset: 2,
            }),
            limit: Some(5),
            offset: 3,
        };
        match plan.lower() {
            PhysicalOp::Limit(lim) => {
                assert_eq!(lim.offset, 5);
                assert_eq!(lim.limit, Some(5));
            }
            _ => panic!("expected combined LimitOp"),
        }
    }

    #[test]
    fn logical_filter_pushes_below_pure_slot_project_and_merges() {
        let p1 = BoundPredicate::IsNull {
            expr: Box::new(BoundExpr::Slot {
                slot: crate::batch::SlotId(0),
                kind: crate::types::Kind::Int,
            }),
            negated: true,
        };
        let p2 = BoundPredicate::IsNull {
            expr: Box::new(BoundExpr::Slot {
                slot: crate::batch::SlotId(0),
                kind: crate::types::Kind::Int,
            }),
            negated: false,
        };
        let proj_schema = crate::execute::schema(vec![crate::types::Kind::Int]);
        let plan = LogicalPlan::Filter {
            input: Box::new(LogicalPlan::Project {
                input: Box::new(LogicalPlan::Filter {
                    input: Box::new(LogicalPlan::OneRow),
                    predicate: p1,
                }),
                exprs: vec![BoundExpr::Slot {
                    slot: crate::batch::SlotId(2),
                    kind: crate::types::Kind::Int,
                }],
                output_schema: proj_schema,
                split_count: None,
            }),
            predicate: p2,
        };
        match plan.lower() {
            PhysicalOp::Project(proj) => match *proj.input {
                PhysicalOp::Filter(filter) => {
                    assert!(matches!(filter.predicate, BoundPredicate::And(_, _)));
                }
                _ => panic!("expected merged Filter below Project"),
            },
            _ => panic!("expected Project at root"),
        }
    }

    #[test]
    fn logical_filter_pushes_below_unbounded_sort() {
        let schema = crate::execute::schema(vec![crate::types::Kind::Int]);
        let pred = BoundPredicate::IsNull {
            expr: Box::new(BoundExpr::Slot {
                slot: crate::batch::SlotId(0),
                kind: crate::types::Kind::Int,
            }),
            negated: true,
        };
        let plan = LogicalPlan::Filter {
            input: Box::new(LogicalPlan::Sort {
                input: Box::new(LogicalPlan::OneRow),
                keys: vec![],
                limit: None,
                offset: 0,
                output_schema: schema,
            }),
            predicate: pred,
        };
        match plan.lower() {
            PhysicalOp::Sort(sort) => {
                assert!(matches!(*sort.input, PhysicalOp::Filter(_)));
            }
            _ => panic!("expected Sort above pushed Filter"),
        }
    }

    #[test]
    fn logical_adjacent_projects_fuse_and_limit_pushes_to_sort() {
        let two_cols =
            crate::execute::schema(vec![crate::types::Kind::Int, crate::types::Kind::Int]);
        let one_col = crate::execute::schema(vec![crate::types::Kind::Int]);
        let plan = LogicalPlan::Limit {
            input: Box::new(LogicalPlan::Project {
                input: Box::new(LogicalPlan::Sort {
                    input: Box::new(LogicalPlan::Project {
                        input: Box::new(LogicalPlan::OneRow),
                        exprs: vec![
                            BoundExpr::Slot {
                                slot: crate::batch::SlotId(0),
                                kind: crate::types::Kind::Int,
                            },
                            BoundExpr::Slot {
                                slot: crate::batch::SlotId(1),
                                kind: crate::types::Kind::Int,
                            },
                        ],
                        output_schema: two_cols.clone(),
                        split_count: None,
                    }),
                    keys: vec![],
                    limit: None,
                    offset: 0,
                    output_schema: two_cols,
                }),
                exprs: vec![BoundExpr::Slot {
                    slot: crate::batch::SlotId(1),
                    kind: crate::types::Kind::Int,
                }],
                output_schema: one_col,
                split_count: None,
            }),
            limit: Some(5),
            offset: 1,
        };
        match plan.lower() {
            PhysicalOp::Project(proj) => match *proj.input {
                PhysicalOp::Sort(sort) => {
                    assert_eq!(sort.limit, Some(5));
                    assert_eq!(sort.offset, 1);
                }
                _ => panic!("expected Top-N Sort below Project"),
            },
            _ => panic!("expected Project above Top-N Sort"),
        }
    }

    #[test]
    fn logical_limit_zero_eliminates_unbounded_sort() {
        let schema = crate::execute::schema(vec![crate::types::Kind::Int]);
        let plan = LogicalPlan::Limit {
            input: Box::new(LogicalPlan::Sort {
                input: Box::new(LogicalPlan::OneRow),
                keys: vec![],
                limit: None,
                offset: 0,
                output_schema: schema,
            }),
            limit: Some(0),
            offset: 0,
        };
        match plan.lower() {
            PhysicalOp::Limit(lim) => {
                assert_eq!(lim.limit, Some(0));
                assert!(matches!(*lim.input, PhysicalOp::OneRow));
            }
            _ => panic!("expected Limit(0) directly over OneRow without Sort"),
        }
    }

    #[test]
    fn logical_fallible_predicate_does_not_push_below_inner_hash_join() {
        use sqlparser::ast::BinaryOperator;
        let fallible_pred = BoundPredicate::Compare {
            left: Box::new(BoundExpr::ScalarBinary {
                op: BinaryOperator::Divide,
                left: Box::new(BoundExpr::Slot {
                    slot: crate::batch::SlotId(0),
                    kind: crate::types::Kind::Int,
                }),
                right: Box::new(BoundExpr::Slot {
                    slot: crate::batch::SlotId(1),
                    kind: crate::types::Kind::Int,
                }),
                kind: crate::types::Kind::Float,
            }),
            op: ComparisonOp::Gt,
            right: Box::new(BoundExpr::Slot {
                slot: crate::batch::SlotId(0),
                kind: crate::types::Kind::Int,
            }),
        };
        assert!(!fallible_pred.is_infallible_for_pushdown());

        let safe_pred = BoundPredicate::Compare {
            left: Box::new(BoundExpr::Slot {
                slot: crate::batch::SlotId(0),
                kind: crate::types::Kind::Int,
            }),
            op: ComparisonOp::Gt,
            right: Box::new(BoundExpr::Slot {
                slot: crate::batch::SlotId(1),
                kind: crate::types::Kind::Int,
            }),
        };
        assert!(safe_pred.is_infallible_for_pushdown());
        assert!(safe_pred.references_any_slot());
    }

    #[test]
    fn logical_filter_pushes_text_date_and_decimal_into_scan() {
        let schema = crate::execute::schema(vec![Kind::Text, Kind::Date, Kind::Decimal(10, 2)]);
        let make_scan = || {
            LogicalPlan::Scan(Box::new(BoundScan {
                scan_id: 0,
                table: "t".into(),
                schema: schema.clone(),
                predicate: None,
                prune: Vec::new(),
                columns: vec![0, 1, 2],
                join_keys: Vec::new(),
                lookup: None,
                ivfflat_query: None,
                fulltext_filter: None,
                include_row_key: false,
            }))
        };
        let predicate = BoundPredicate::And(
            Box::new(BoundPredicate::Compare {
                left: Box::new(BoundExpr::Slot {
                    slot: SlotId(0),
                    kind: Kind::Text,
                }),
                op: ComparisonOp::Eq,
                right: Box::new(BoundExpr::Const(
                    crate::batch::TypedScalar::new(Kind::Text, Cell::Text("ok".into())).unwrap(),
                )),
            }),
            Box::new(BoundPredicate::And(
                Box::new(BoundPredicate::Compare {
                    left: Box::new(BoundExpr::Slot {
                        slot: SlotId(1),
                        kind: Kind::Date,
                    }),
                    op: ComparisonOp::GtEq,
                    right: Box::new(BoundExpr::Const(
                        crate::batch::TypedScalar::new(Kind::Date, Cell::Date("2026-01-01".into()))
                            .unwrap(),
                    )),
                }),
                Box::new(BoundPredicate::Compare {
                    left: Box::new(BoundExpr::Slot {
                        slot: SlotId(2),
                        kind: Kind::Decimal(10, 2),
                    }),
                    op: ComparisonOp::Lt,
                    right: Box::new(BoundExpr::Const(
                        crate::batch::TypedScalar::new(
                            Kind::Decimal(10, 2),
                            Cell::Decimal("99.50".into()),
                        )
                        .unwrap(),
                    )),
                }),
            )),
        );
        let optimized = LogicalPlan::Filter {
            input: Box::new(make_scan()),
            predicate,
        }
        .optimize();
        match optimized {
            LogicalPlan::Scan(scan) => {
                let pred = scan.predicate.expect("predicate should fuse into scan");
                assert_eq!(pred.columns, vec![true, true, true]);
            }
            _ => panic!("expected Filter over Scan to fuse into BoundScan"),
        }

        // Non-canonical zero dates must stay in Filter rather than fusing into ScanTest::Date.
        let zero_date_plan = LogicalPlan::Filter {
            input: Box::new(make_scan()),
            predicate: BoundPredicate::Compare {
                left: Box::new(BoundExpr::Slot {
                    slot: SlotId(1),
                    kind: Kind::Date,
                }),
                op: ComparisonOp::Eq,
                right: Box::new(BoundExpr::Const(
                    crate::batch::TypedScalar::new(Kind::Date, Cell::Date("0000-00-00".into()))
                        .unwrap(),
                )),
            },
        }
        .optimize();
        assert!(matches!(zero_date_plan, LogicalPlan::Filter { .. }));
    }
}
