//! Adapter for intermediate syntax trees that still pass through the SQL
//! binder. The optimizer and physical generator work on bound slots only.
use crate::bind::columns::{bound_ident, input_slot, input_slot_name};
use sqlparser::ast::{Expr, Ident, Value};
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
}
