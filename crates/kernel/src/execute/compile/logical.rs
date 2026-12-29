//! Typed internal reference and minimal logical plan boundary for query compilation.
//!
//! Centralizes all compiler-internal slot/subquery/aggregate/fallback references
//! so `select.rs`, `subquery.rs`, `aggregate.rs`, `group.rs`, and `expr.rs` do
//! not duplicate raw prefix string manipulation, and provides a `LogicalPlan`
//! boundary with basic logical rewrites before lowering into `PhysicalOp`.

use crate::execute::expression::{BoundExpr, BoundPredicate};
use crate::execute::physical::{
    AggregateSpec, FilterOp, HashAggregateOp, LimitOp, PhysicalOp, ProjectOp, SortOp,
};
use crate::sort::SortDirection;
use crate::types::Schema;
use sqlparser::ast::{Expr, Ident, Value};

const JOIN_SLOT_PREFIX: &str = "__mors_join_";
const OUTER_SLOT_PREFIX: &str = "__mors_outer_";
const SUBQUERY_PLACEHOLDER_PREFIX: &str = "__mors_subquery_";
const CORR_PLACEHOLDER_PREFIX: &str = "__mors_corr_";
pub(super) const AGG_SLOT_PREFIX: &str = "__mors_agg_";
const SCALAR_FALLBACK_PREFIX: &str = "__mors_sf_";
const WINDOW_SLOT_PREFIX: &str = "__mors_window_";
pub(super) const ROW_KEY_NAME: &str = "__mors_row_key";
pub(super) const UPDATE_ROW_KEY_NAME: &str = "__mors_update_row_key";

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
            Expr::Identifier(id) => {
                if let Some(idx) = id
                    .value
                    .strip_prefix(JOIN_SLOT_PREFIX)
                    .and_then(|s| s.parse().ok())
                {
                    return Some(Self::JoinSlot(idx));
                }
                if let Some(idx) = id
                    .value
                    .strip_prefix(OUTER_SLOT_PREFIX)
                    .and_then(|s| s.parse().ok())
                {
                    return Some(Self::OuterSlot(idx));
                }
                if let Some(idx) = id
                    .value
                    .strip_prefix(AGG_SLOT_PREFIX)
                    .and_then(|s| s.parse().ok())
                {
                    return Some(Self::AggSlot(idx));
                }
                if let Some(idx) = id
                    .value
                    .strip_prefix(SCALAR_FALLBACK_PREFIX)
                    .and_then(|s| s.parse().ok())
                {
                    return Some(Self::ScalarFallbackSlot(idx));
                }
                if let Some(idx) = id
                    .value
                    .strip_prefix(WINDOW_SLOT_PREFIX)
                    .and_then(|s| s.parse().ok())
                {
                    return Some(Self::WindowSlot(idx));
                }
                None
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
            Self::JoinSlot(idx) => Expr::Identifier(Ident::new(format!("{JOIN_SLOT_PREFIX}{idx}"))),
            Self::OuterSlot(idx) => {
                Expr::Identifier(Ident::new(format!("{OUTER_SLOT_PREFIX}{idx}")))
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
                Expr::Identifier(Ident::new(format!("{SCALAR_FALLBACK_PREFIX}{idx}")))
            }
            Self::WindowSlot(idx) => {
                Expr::Identifier(Ident::new(format!("{WINDOW_SLOT_PREFIX}{idx}")))
            }
        }
    }

    pub(super) fn outer_slot_from_name(name: &str) -> Option<usize> {
        name.strip_prefix(OUTER_SLOT_PREFIX)?.parse().ok()
    }

    pub(super) fn join_slot_from_name(name: &str) -> Option<usize> {
        name.strip_prefix(JOIN_SLOT_PREFIX)?.parse().ok()
    }

    pub(super) fn join_slot_name(idx: usize) -> String {
        format!("{JOIN_SLOT_PREFIX}{idx}")
    }

    pub(super) fn is_join_slot_name(name: &str) -> bool {
        name.starts_with(JOIN_SLOT_PREFIX)
    }

    pub(in crate::execute) fn window_slot_name(idx: usize) -> String {
        format!("{WINDOW_SLOT_PREFIX}{idx}")
    }

    pub(super) fn window_slot_from_name(name: &str) -> Option<usize> {
        name.strip_prefix(WINDOW_SLOT_PREFIX)?.parse().ok()
    }

    pub(super) fn outer_slot_name(idx: usize) -> String {
        format!("{OUTER_SLOT_PREFIX}{idx}")
    }

    pub(super) fn scalar_fallback_name(idx: usize) -> String {
        format!("{SCALAR_FALLBACK_PREFIX}{idx}")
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

/// Logical operator boundary separating query output pipeline construction
/// and logical rewrites from physical operator lowering.
pub(super) enum LogicalPlan {
    Physical(PhysicalOp),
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
    fn known_output_schema(&self) -> Option<&Schema> {
        match self {
            Self::Project { output_schema, .. }
            | Self::Sort { output_schema, .. }
            | Self::HashAggregate { output_schema, .. } => Some(output_schema),
            Self::Filter { input, .. } | Self::Limit { input, .. } => input.known_output_schema(),
            Self::Physical(_) => None,
        }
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

    /// Apply semantics-preserving logical rewrites before lowering to `PhysicalOp`:
    /// - merge adjacent `Filter` nodes into a single conjunctive `Filter`
    /// - eliminate redundant identity `Project` nodes
    /// - fold `Limit` into an unbounded `Sort` (Top-N)
    /// - combine nested `Limit` nodes
    pub(super) fn optimize(self) -> Self {
        match self {
            Self::Physical(op) => Self::Physical(op),
            Self::Filter { input, predicate } => match input.optimize() {
                Self::Filter {
                    input: inner,
                    predicate: prev,
                } => Self::Filter {
                    input: inner,
                    predicate: BoundPredicate::And(Box::new(prev), Box::new(predicate)),
                },
                other => Self::Filter {
                    input: Box::new(other),
                    predicate,
                },
            },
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
                let opt_input = input.optimize();
                if split_count.is_none()
                    && opt_input.known_output_schema().is_some_and(|in_schema| {
                        Self::is_identity_projection(&exprs, &output_schema, in_schema)
                    })
                {
                    return opt_input;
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
                } => Self::Sort {
                    input: sort_input,
                    keys,
                    limit,
                    offset,
                    output_schema,
                },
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
            Self::Physical(op) => op,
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
        assert_eq!(InternalRef::join_slot_name(4), "__mors_join_4");
        assert_eq!(InternalRef::window_slot_name(3), "__mors_window_3");
        assert_eq!(
            InternalRef::window_slot_from_name("__mors_window_3"),
            Some(3)
        );
        assert!(InternalRef::is_join_slot_name("__mors_join_0"));
        assert!(!InternalRef::is_join_slot_name("id"));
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
                input: Box::new(LogicalPlan::Physical(PhysicalOp::OneRow)),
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
                input: Box::new(LogicalPlan::Physical(PhysicalOp::OneRow)),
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
                input: Box::new(LogicalPlan::Physical(PhysicalOp::OneRow)),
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
                input: Box::new(LogicalPlan::Physical(PhysicalOp::OneRow)),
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
}
