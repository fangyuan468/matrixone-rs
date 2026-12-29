//! Syntax-only function classification shared by binding and aggregate planning.
use crate::aggregate::core::{self, Operation};
use sqlparser::ast::{DuplicateTreatment, Expr, FunctionArg, FunctionArguments};

pub(super) fn simple_function_args(
    expr: &Expr,
) -> Option<(&sqlparser::ast::Function, &[FunctionArg])> {
    let Expr::Function(f) = crate::bind::unparenthesized(expr) else {
        return None;
    };
    if f.over.is_some()
        || f.filter.is_some()
        || f.null_treatment.is_some()
        || !f.within_group.is_empty()
        || !matches!(f.parameters, FunctionArguments::None)
    {
        return None;
    }
    let FunctionArguments::List(args) = &f.args else {
        return None;
    };
    if !args.clauses.is_empty() {
        return None;
    }
    Some((f, args.args.as_slice()))
}

pub(super) fn is_distinct_function(f: &sqlparser::ast::Function) -> Option<bool> {
    let FunctionArguments::List(args) = &f.args else {
        return None;
    };
    match args.duplicate_treatment {
        None => Some(false),
        Some(DuplicateTreatment::Distinct) => Some(true),
        Some(DuplicateTreatment::All) => None,
    }
}

pub(super) fn is_aggregate_name(name: &str) -> bool {
    Operation::named(&name.to_ascii_lowercase()).is_some()
}

pub(super) fn is_aggregate_call(expr: &Expr) -> Option<&sqlparser::ast::Function> {
    let Expr::Function(f) = crate::bind::unparenthesized(expr) else {
        return None;
    };
    if f.over.is_none()
        && f.filter.is_none()
        && f.null_treatment.is_none()
        && f.within_group.is_empty()
        && matches!(f.parameters, FunctionArguments::None)
        && is_aggregate_name(&f.name.to_string())
    {
        Some(f)
    } else {
        None
    }
}

pub(super) fn contains_aggregate(expr: &Expr) -> bool {
    core::find_aggregate(expr).is_some()
}
