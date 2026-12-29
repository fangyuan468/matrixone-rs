//! Typed internal reference and minimal logical plan boundary for query compilation.
//!
//! Centralizes all compiler-internal slot/subquery/aggregate/fallback references
//! so `select.rs`, `subquery.rs`, `aggregate.rs`, `group.rs`, and `expr.rs` do
//! not duplicate raw prefix string manipulation, and provides a `LogicalPlan`
//! boundary with basic logical rewrites before lowering into `PhysicalOp`.

use crate::execute::expression::{BoundExpr, BoundPredicate};
use crate::execute::physical::{
    AggregateSpec, ApplyOp, DerivedOp, FilterOp, HashAggregateOp, HashJoinOp, JoinOutputSlot,
    JoinType, LimitOp, NestedLoopJoinOp, PhysicalOp, ProjectOp, ScanOp, SetOp, SortOp, SpoolNode,
    TableFunctionOp, WindowOp,
};
use crate::sort::SortDirection;
use crate::types::Schema;
use sqlparser::ast::{Expr, Ident, Value};
use std::sync::Arc;

use crate::bind::columns::{bound_ident, input_slot, input_slot_name};
const OUTER_SLOT_PREFIX: &str = "__mors_outer_";
const SUBQUERY_PLACEHOLDER_PREFIX: &str = "__mors_subquery_";
const CORR_PLACEHOLDER_PREFIX: &str = "__mors_corr_";
pub(super) const AGG_SLOT_PREFIX: &str = "__mors_agg_";
const SCALAR_FALLBACK_PREFIX: &str = "__mors_sf_";
const WINDOW_SLOT_PREFIX: &str = crate::execute::window::WINDOW_SLOT_PREFIX;
pub(super) const GROUP_PROJECTION_PREFIX: &str = "__mors_group_projection_";
pub(super) const CANDIDATE_ALIAS: &str = "__mors_candidates";
pub(super) const PARAMETER_ALIAS: &str = "__mors_dependent_values";
pub(super) const CANDIDATE_OUT_PREFIX: &str = "__mors_candidate_out_";
pub(super) const ROW_KEY_NAME: &str = "__mors_row_key";
pub(super) const UPDATE_ROW_KEY_NAME: &str = "__mors_update_row_key";

pub(super) fn detached_probe(expr: &Expr) -> Option<(usize, &[Expr])> {
    let Expr::InList { expr, list, .. } = crate::bind::unparenthesized(expr) else {
        return None;
    };
    let [marker] = list.as_slice() else {
        return None;
    };
    let Expr::Tuple(args) = expr.as_ref() else {
        return None;
    };
    Some((InternalRef::subquery_slot(marker)?, args))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::execute) enum InternalRef {
    JoinSlot(usize),
    OuterSlot(usize),
    Subquery(usize),
    CorrelatedJoin(usize),
    AggSlot(usize),
    ScalarFallbackSlot(usize),
    WindowSlot(usize),
}

impl InternalRef {
    pub(super) fn parse(expr: &Expr) -> Option<Self> {
        match crate::bind::unparenthesized(expr) {
            Expr::Identifier(id) if id.quote_style == Some('[') => {
                if let Some(slot) = input_slot(id) {
                    return Some(Self::JoinSlot(slot));
                }
                let index = |prefix| id.value.strip_prefix(prefix)?.parse().ok();
                index(OUTER_SLOT_PREFIX)
                    .map(Self::OuterSlot)
                    .or_else(|| index(AGG_SLOT_PREFIX).map(Self::AggSlot))
                    .or_else(|| index(SCALAR_FALLBACK_PREFIX).map(Self::ScalarFallbackSlot))
                    .or_else(|| index(WINDOW_SLOT_PREFIX).map(Self::WindowSlot))
            }
            Expr::Value(Value::Placeholder(tag)) => {
                if let Some(idx) = tag
                    .strip_prefix(SUBQUERY_PLACEHOLDER_PREFIX)
                    .and_then(|s| s.parse().ok())
                {
                    return Some(Self::Subquery(idx));
                }
                if let Some(idx) = tag
                    .strip_prefix(CORR_PLACEHOLDER_PREFIX)
                    .and_then(|s| s.parse().ok())
                {
                    return Some(Self::CorrelatedJoin(idx));
                }
                if let Some(idx) = tag
                    .strip_prefix(AGG_SLOT_PREFIX)
                    .and_then(|s| s.parse().ok())
                {
                    return Some(Self::AggSlot(idx));
                }
                None
            }
            _ => None,
        }
    }

    pub(super) fn to_expr(self) -> Expr {
        match self {
            Self::JoinSlot(idx) => Expr::Identifier(bound_ident(input_slot_name(idx))),
            Self::OuterSlot(idx) => {
                Expr::Identifier(bound_ident(format!("{OUTER_SLOT_PREFIX}{idx}")))
            }
            Self::Subquery(idx) => Expr::Value(Value::Placeholder(format!(
                "{SUBQUERY_PLACEHOLDER_PREFIX}{idx}"
            ))),
            Self::CorrelatedJoin(idx) => Expr::Value(Value::Placeholder(format!(
                "{CORR_PLACEHOLDER_PREFIX}{idx}"
            ))),
            Self::AggSlot(idx) => {
                Expr::Value(Value::Placeholder(format!("{AGG_SLOT_PREFIX}{idx}")))
            }
            Self::ScalarFallbackSlot(idx) => {
                Expr::Identifier(bound_ident(format!("{SCALAR_FALLBACK_PREFIX}{idx}")))
            }
            Self::WindowSlot(idx) => {
                Expr::Identifier(bound_ident(format!("{WINDOW_SLOT_PREFIX}{idx}")))
            }
        }
    }

    pub(super) fn outer_slot_ident(id: &Ident) -> Option<usize> {
        if id.quote_style != Some('[') {
            return None;
        }
        id.value.strip_prefix(OUTER_SLOT_PREFIX)?.parse().ok()
    }

    pub(super) fn scalar_fallback_name(idx: usize) -> String {
        format!("{SCALAR_FALLBACK_PREFIX}{idx}")
    }

    pub(super) fn candidate_slot_name(outer: bool, slot: usize) -> String {
        format!(
            "__mors_candidate_{}_{slot}",
            if outer { "out" } else { "in" }
        )
    }

    pub(super) fn join_slot(expr: &Expr) -> Option<usize> {
        match Self::parse(expr) {
            Some(Self::JoinSlot(idx)) => Some(idx),
            _ => None,
        }
    }

    pub(super) fn outer_slot(expr: &Expr) -> Option<usize> {
        match Self::parse(expr) {
            Some(Self::OuterSlot(idx)) => Some(idx),
            _ => None,
        }
    }

    pub(super) fn subquery_slot(expr: &Expr) -> Option<usize> {
        match Self::parse(expr) {
            Some(Self::Subquery(idx)) => Some(idx),
            _ => None,
        }
    }

    pub(super) fn correlated_slot(expr: &Expr) -> Option<usize> {
        match Self::parse(expr) {
            Some(Self::CorrelatedJoin(idx)) => Some(idx),
            _ => None,
        }
    }

    pub(super) fn agg_slot(expr: &Expr) -> Option<usize> {
        match Self::parse(expr) {
            Some(Self::AggSlot(idx)) => Some(idx),
            _ => None,
        }
    }

    pub(super) fn is_subquery_or_corr(expr: &Expr) -> bool {
        matches!(
            Self::parse(expr),
            Some(Self::Subquery(_) | Self::CorrelatedJoin(_))
        )
    }
}

/// Full-tree logical operator IR separating query compilation and logical
/// rewrites from physical operator lowering.
pub(super) enum LogicalPlan {
    OneRow,
    CandidateInput,
    Scan(Box<ScanOp>),
    TableFunction(Box<TableFunctionOp>),
    Derived(Box<DerivedOp>),
    Set(Box<SetOp>),
    Spool(Arc<SpoolNode>),
    Window {
        input: Box<Self>,
        op: Box<WindowOp>,
    },
    Apply {
        input: Box<Self>,
        op: Box<ApplyOp>,
    },
    HashJoin {
        probe: Box<Self>,
        build: Box<Self>,
        op: Box<HashJoinOp>,
    },
    NestedLoopJoin {
        probe: Box<Self>,
        build: Box<Self>,
        op: Box<NestedLoopJoinOp>,
    },
    Filter {
        input: Box<Self>,
        predicate: BoundPredicate,
    },
    HashAggregate {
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
    /// Lift a physical operator tree into a full logical operator tree so all
    /// subtrees (including joins, filters, projects, sorts, and limits) undergo
    /// unified logical optimization before lowering.
    pub(super) fn from_physical(op: PhysicalOp) -> Self {
        match op {
            PhysicalOp::OneRow => Self::OneRow,
            PhysicalOp::CandidateInput => Self::CandidateInput,
            PhysicalOp::ColumnScan(scan) => Self::Scan(scan),
            PhysicalOp::TableFunction(tf) => Self::TableFunction(tf),
            PhysicalOp::Derived(derived) => Self::Derived(derived),
            PhysicalOp::Set(set_op) => Self::Set(set_op),
            PhysicalOp::Spool(spool) => Self::Spool(spool),
            PhysicalOp::Window(mut win) => {
                let inner = std::mem::replace(&mut *win.input, PhysicalOp::OneRow);
                Self::Window {
                    input: Box::new(Self::from_physical(inner)),
                    op: win,
                }
            }
            PhysicalOp::Apply(mut apply) => {
                let inner = std::mem::replace(&mut *apply.input, PhysicalOp::OneRow);
                Self::Apply {
                    input: Box::new(Self::from_physical(inner)),
                    op: apply,
                }
            }
            PhysicalOp::HashJoin(mut hj) => {
                let probe = std::mem::replace(&mut *hj.probe, PhysicalOp::OneRow);
                let build = std::mem::replace(&mut *hj.build, PhysicalOp::OneRow);
                Self::HashJoin {
                    probe: Box::new(Self::from_physical(probe)),
                    build: Box::new(Self::from_physical(build)),
                    op: hj,
                }
            }
            PhysicalOp::NestedLoopJoin(mut nlj) => {
                let probe = std::mem::replace(&mut *nlj.probe, PhysicalOp::OneRow);
                let build = std::mem::replace(&mut *nlj.build, PhysicalOp::OneRow);
                Self::NestedLoopJoin {
                    probe: Box::new(Self::from_physical(probe)),
                    build: Box::new(Self::from_physical(build)),
                    op: nlj,
                }
            }
            PhysicalOp::Filter(f) => Self::Filter {
                input: Box::new(Self::from_physical(*f.input)),
                predicate: f.predicate,
            },
            PhysicalOp::HashAggregate(a) => Self::HashAggregate {
                input: Box::new(Self::from_physical(*a.input)),
                group_by: a.group_by,
                aggregates: a.aggregates,
                output_schema: a.output_schema,
                json_distinct: a.json_distinct,
            },
            PhysicalOp::Project(p) => Self::Project {
                input: Box::new(Self::from_physical(*p.input)),
                exprs: p.exprs,
                output_schema: p.output_schema,
                split_count: p.split_count,
            },
            PhysicalOp::Sort(s) => Self::Sort {
                input: Box::new(Self::from_physical(*s.input)),
                keys: s.keys,
                limit: s.limit,
                offset: s.offset,
                output_schema: s.output_schema,
            },
            PhysicalOp::Limit(l) => Self::Limit {
                input: Box::new(Self::from_physical(*l.input)),
                limit: l.limit,
                offset: l.offset,
            },
        }
    }

    fn known_output_schema(&self) -> Option<&Schema> {
        match self {
            Self::Project { output_schema, .. }
            | Self::Sort { output_schema, .. }
            | Self::HashAggregate { output_schema, .. } => Some(output_schema),
            // A scan's table schema describes storage, not its reordered output.
            Self::Scan(op) => (op.output_sources.len() == op.schema.fields.len()
                && op
                    .output_sources
                    .iter()
                    .enumerate()
                    .all(|(i, &(_, col))| i == col))
            .then_some(&op.schema),
            Self::Set(op) => Some(&op.schema),
            Self::Spool(op) => Some(op.schema()),
            Self::Window { op, .. } => Some(&op.output_schema),
            Self::HashJoin { op, .. } => Some(&op.output_schema),
            Self::NestedLoopJoin { op, .. } => Some(&op.output_schema),
            Self::Apply { op, .. } => Some(&op.output_schema),
            Self::TableFunction(op) => Some(&op.schema),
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

    fn plain_scan(scan: &ScanOp) -> bool {
        !scan.include_row_key
            && scan.lookup.is_none()
            && scan.ivfflat_query.is_none()
            && scan.fulltext_filter.is_none()
    }

    fn push_null_test(scan: &mut ScanOp, predicate: &BoundPredicate) -> Option<()> {
        let BoundPredicate::IsNull { expr, negated } = predicate else {
            return None;
        };
        let BoundExpr::Slot { slot, .. } = expr.as_ref() else {
            return None;
        };
        if !Self::plain_scan(scan) || scan.predicate.is_some() {
            return None;
        }
        let &(late, column) = scan.output_sources.get(slot.0 as usize)?;
        if late {
            return None;
        }
        scan.predicate = Some(crate::query::ParallelPredicate::null_test(
            scan.schema.fields.len(),
            column,
            *negated,
        )?);
        Some(())
    }

    fn project_scan(scan: &mut ScanOp, slots: &[crate::batch::SlotId]) -> Option<()> {
        use crate::storage::column_engine_read::ColumnMask;
        if !Self::plain_scan(scan) || slots.is_empty() {
            return None;
        }
        let sources = slots
            .iter()
            .map(|s| scan.output_sources.get(s.0 as usize).copied())
            .collect::<Option<Vec<_>>>()?;
        // Keep filter inputs even if the consumer drops them. Preserve the
        // early/late split chosen for runtime join keys.
        let mut early = vec![false; scan.schema.fields.len()];
        let mut late = vec![false; early.len()];
        for &(deferred, col) in &sources {
            let mask = if deferred { &mut late } else { &mut early };
            *mask.get_mut(col)? = true;
        }
        // Reordering or repeating columns alone can widen every worker's
        // handoff. Keep that mapping at the consumer unless slots disappear.
        if scan
            .output_sources
            .iter()
            .all(|&(_, col)| early[col] || late[col])
        {
            return None;
        }
        if let Some(predicate) = &scan.predicate {
            for (required, &filter) in early.iter_mut().zip(&predicate.columns) {
                *required |= filter;
            }
        }
        let early = ColumnMask::new(early).ok()?;
        let late = if late.iter().any(|&v| v) {
            Some(ColumnMask::new(late).ok()?)
        } else {
            None
        };
        scan.early = early;
        scan.late = late;
        scan.output_sources = sources;
        Some(())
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
            | Self::TableFunction(_)
            | Self::Derived(_)
            | Self::Set(_)
            | Self::Spool(_) => self,
            Self::Window { input, op } => Self::Window {
                input: Box::new(input.optimize()),
                op,
            },
            Self::Apply { input, op } => Self::Apply {
                input: Box::new(input.optimize()),
                op,
            },
            Self::HashJoin { probe, build, op } => Self::HashJoin {
                probe: Box::new(probe.optimize()),
                build: Box::new(build.optimize()),
                op,
            },
            Self::NestedLoopJoin { probe, build, op } => Self::NestedLoopJoin {
                probe: Box::new(probe.optimize()),
                build: Box::new(build.optimize()),
                op,
            },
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
                    Self::Scan(mut scan) => {
                        if Self::push_null_test(&mut scan, &predicate).is_some() {
                            Self::Scan(scan)
                        } else {
                            Self::Filter {
                                input: Box::new(Self::Scan(scan)),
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
                    Self::HashJoin { probe, build, op } if op.join_type == JoinType::Inner => {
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
                        let new_probe = match Self::combine_conjuncts(probe_preds) {
                            Some(p) => Box::new(
                                Self::Filter {
                                    input: probe,
                                    predicate: p,
                                }
                                .optimize(),
                            ),
                            None => probe,
                        };
                        let new_build = match Self::combine_conjuncts(build_preds) {
                            Some(p) => Box::new(
                                Self::Filter {
                                    input: build,
                                    predicate: p,
                                }
                                .optimize(),
                            ),
                            None => build,
                        };
                        let join = Self::HashJoin {
                            probe: new_probe,
                            build: new_build,
                            op,
                        };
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
            Self::HashAggregate {
                input,
                group_by,
                aggregates,
                output_schema,
                json_distinct,
            } => Self::HashAggregate {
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
                let mut opt_input = input.optimize();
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
                    if let Self::Scan(scan) = &mut opt_input
                        && Self::project_scan(scan, &slot_map).is_some()
                    {
                        return opt_input;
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
                        if can_fuse {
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

    /// Optimize and lower this logical plan into a `PhysicalOp` tree.
    pub(super) fn lower(self) -> PhysicalOp {
        self.optimize().lower_optimized()
    }

    fn lower_optimized(self) -> PhysicalOp {
        match self {
            Self::OneRow => PhysicalOp::OneRow,
            Self::CandidateInput => PhysicalOp::CandidateInput,
            Self::Scan(scan) => PhysicalOp::ColumnScan(scan),
            Self::TableFunction(tf) => PhysicalOp::TableFunction(tf),
            Self::Derived(derived) => PhysicalOp::Derived(derived),
            Self::Set(set_op) => PhysicalOp::Set(set_op),
            Self::Spool(spool) => PhysicalOp::Spool(spool),
            Self::Window { input, mut op } => {
                *op.input = input.lower_optimized();
                PhysicalOp::Window(op)
            }
            Self::Apply { input, mut op } => {
                *op.input = input.lower_optimized();
                PhysicalOp::Apply(op)
            }
            Self::HashJoin {
                probe,
                build,
                mut op,
            } => {
                *op.probe = probe.lower_optimized();
                *op.build = build.lower_optimized();
                PhysicalOp::HashJoin(op)
            }
            Self::NestedLoopJoin {
                probe,
                build,
                mut op,
            } => {
                *op.probe = probe.lower_optimized();
                *op.build = build.lower_optimized();
                PhysicalOp::NestedLoopJoin(op)
            }
            Self::Filter { input, predicate } => PhysicalOp::Filter(FilterOp {
                input: Box::new(input.lower_optimized()),
                predicate,
            }),
            Self::HashAggregate {
                input,
                group_by,
                aggregates,
                output_schema,
                json_distinct,
            } => PhysicalOp::HashAggregate(HashAggregateOp {
                input: Box::new(input.lower_optimized()),
                group_by,
                aggregates,
                output_schema,
                json_distinct,
            }),
            Self::Project {
                input,
                exprs,
                output_schema,
                split_count,
            } => PhysicalOp::Project(ProjectOp {
                input: Box::new(input.lower_optimized()),
                exprs,
                output_schema,
                split_count,
            }),
            Self::Sort {
                input,
                keys,
                limit,
                offset,
                output_schema,
            } => PhysicalOp::Sort(SortOp {
                input: Box::new(input.lower_optimized()),
                keys,
                limit,
                offset,
                output_schema,
            }),
            Self::Limit {
                input,
                limit,
                offset,
            } => PhysicalOp::Limit(LimitOp {
                input: Box::new(input.lower_optimized()),
                limit,
                offset,
            }),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn internal_ref_roundtrips_all_variants() {
        for r in [
            InternalRef::JoinSlot(0),
            InternalRef::JoinSlot(42),
            InternalRef::OuterSlot(7),
            InternalRef::Subquery(3),
            InternalRef::CorrelatedJoin(11),
            InternalRef::AggSlot(5),
            InternalRef::ScalarFallbackSlot(9),
            InternalRef::WindowSlot(2),
        ] {
            let expr = r.to_expr();
            assert_eq!(InternalRef::parse(&expr), Some(r));
            let nested = Expr::Nested(Box::new(expr));
            assert_eq!(InternalRef::parse(&nested), Some(r));
        }
        assert_eq!(input_slot_name(4), "__mors_join_4");
        assert_eq!(
            crate::execute::window::window_slot_name(3),
            "__mors_window_3"
        );
        for label in [
            "__mors_join_0",
            "__mors_outer_1",
            "__mors_agg_2",
            "__mors_sf_3",
            "__mors_window_4",
        ] {
            for id in [Ident::new(label), Ident::with_quote('`', label)] {
                assert_eq!(InternalRef::parse(&Expr::Identifier(id)), None);
            }
        }
        assert_eq!(
            InternalRef::parse(&Expr::Identifier(Ident::new("id"))),
            None
        );
        assert_eq!(
            InternalRef::parse(&Expr::Value(Value::Placeholder("?".into()))),
            None
        );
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
            op: BinaryOperator::Gt,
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
            op: BinaryOperator::Gt,
            right: Box::new(BoundExpr::Slot {
                slot: crate::batch::SlotId(1),
                kind: crate::types::Kind::Int,
            }),
        };
        assert!(safe_pred.is_infallible_for_pushdown());
        assert!(safe_pred.references_any_slot());
    }
}
