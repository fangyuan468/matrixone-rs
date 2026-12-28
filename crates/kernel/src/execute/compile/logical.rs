//! Typed internal reference and logical boundary helpers for query compilation.
//!
//! Centralizes the compiler's internal slot/subquery references so `select.rs`,
//! `subquery.rs`, and `expr.rs` do not duplicate raw prefix string manipulation.

use sqlparser::ast::{Expr, Ident, Value};

const JOIN_SLOT_PREFIX: &str = "__mors_join_";
const OUTER_SLOT_PREFIX: &str = "__mors_outer_";
const SUBQUERY_PLACEHOLDER_PREFIX: &str = "__mors_subquery_";
const CORR_PLACEHOLDER_PREFIX: &str = "__mors_corr_";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum InternalRef {
    JoinSlot(usize),
    OuterSlot(usize),
    Subquery(usize),
    CorrelatedJoin(usize),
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

    pub(super) fn is_subquery_or_corr(expr: &Expr) -> bool {
        matches!(
            Self::parse(expr),
            Some(Self::Subquery(_) | Self::CorrelatedJoin(_))
        )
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
}
