//! JOIN-local FULLTEXT filter validation.

use crate::types::{Error, Result};
use sqlparser::ast::{BinaryOperator, Expr, UnaryOperator};

// Filter evaluation treats a bare MATCH as document membership (including
// zero-score matches). A scalar comparison needs the score instead, so do
// not silently evaluate that unsupported shape as a boolean.
pub(crate) fn validate_filter(expr: &Expr) -> Result<()> {
    match expr {
        Expr::Nested(inner) => validate_filter(inner),
        Expr::BinaryOp {
            left,
            op: BinaryOperator::And | BinaryOperator::Or,
            right,
        } => {
            validate_filter(left)?;
            validate_filter(right)
        }
        Expr::UnaryOp {
            op: UnaryOperator::Not,
            expr,
        } => validate_filter(expr),
        Expr::MatchAgainst { .. } => Ok(()),
        _ if crate::fulltext::contains(expr) => Err(Error::unsupported(
            "MATCH scalar expressions in JOIN filters are not implemented",
        )),
        _ => Ok(()),
    }
}
