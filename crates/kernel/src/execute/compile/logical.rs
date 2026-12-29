//! Typed internal reference and minimal logical plan boundary for query compilation.
//!
//! Centralizes all compiler-internal slot/subquery/aggregate/fallback references
//! so `select.rs`, `subquery.rs`, `aggregate.rs`, `group.rs`, and `expr.rs` do
//! not duplicate raw prefix string manipulation, and provides a `LogicalPlan`
//! boundary with basic logical rewrites before lowering into `PhysicalOp`.

use crate::execute::expression::{BoundExpr, BoundPredicate};
use crate::execute::physical::{FilterOp, LimitOp, PhysicalOp, ProjectOp, SortOp};
use crate::sort::SortDirection;
use crate::types::Schema;
use sqlparser::ast::{Expr, Ident, Value};

const JOIN_SLOT_PREFIX: &str = "__mors_join_";
const OUTER_SLOT_PREFIX: &str = "__mors_outer_";
const SUBQUERY_PLACEHOLDER_PREFIX: &str = "__mors_subquery_";
const CORR_PLACEHOLDER_PREFIX: &str = "__mors_corr_";
pub(super) const AGG_SLOT_PREFIX: &str = "__mors_agg_";
const SCALAR_FALLBACK_PREFIX: &str = "__mors_sf_";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum InternalRef {
    JoinSlot(usize),
    OuterSlot(usize),
    Subquery(usize),
    CorrelatedJoin(usize),
    AggSlot(usize),
    ScalarFallbackSlot(usize),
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
        }
    }

    pub(super) fn outer_slot_from_name(name: &str) -> Option<usize> {
        name.strip_prefix(OUTER_SLOT_PREFIX)?.parse().ok()
    }

    pub(super) fn join_slot_from_name(name: &str) -> Option<usize> {
        name.strip_prefix(JOIN_SLOT_PREFIX)?.parse().ok()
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

/// Minimal logical operator boundary separating output pipeline construction
/// from physical operator lowering.
pub(super) enum LogicalPlan {
    Physical(PhysicalOp),
    #[allow(dead_code)] // Used as additional filter/select branches migrate onto LogicalPlan.
    Filter {
        input: Box<Self>,
        predicate: BoundPredicate,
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
    /// Apply lightweight logical rewrites (e.g. folding `Limit` into `Sort`
    /// when `Sort` has no prior limit/offset) and lower into `PhysicalOp`.
    pub(super) fn lower(self) -> PhysicalOp {
        match self {
            Self::Physical(op) => op,
            Self::Filter { input, predicate } => PhysicalOp::Filter(FilterOp {
                input: Box::new(input.lower()),
                predicate,
            }),
            Self::Project {
                input,
                exprs,
                output_schema,
                split_count,
            } => PhysicalOp::Project(ProjectOp {
                input: Box::new(input.lower()),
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
                input: Box::new(input.lower()),
                keys,
                limit,
                offset,
                output_schema,
            }),
            Self::Limit {
                input,
                limit,
                offset,
            } => match *input {
                Self::Sort {
                    input: sort_input,
                    keys,
                    limit: None,
                    offset: 0,
                    output_schema,
                } => PhysicalOp::Sort(SortOp {
                    input: Box::new(sort_input.lower()),
                    keys,
                    limit,
                    offset,
                    output_schema,
                }),
                other => PhysicalOp::Limit(LimitOp {
                    input: Box::new(other.lower()),
                    limit,
                    offset,
                }),
            },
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
        ] {
            let expr = r.to_expr();
            assert_eq!(InternalRef::parse(&expr), Some(r));
            let nested = Expr::Nested(Box::new(expr));
            assert_eq!(InternalRef::parse(&nested), Some(r));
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
}
