use std::collections::HashMap;

use sqlparser::ast::{
    DuplicateTreatment, Expr, FunctionArg, FunctionArgExpr, FunctionArgumentClause,
    FunctionArguments, Value,
};

use super::expr::{CompileEnv, compile_bound_expr};
use crate::{
    batch::{SlotId, TypedScalar},
    execute::{expression::BoundExpr, physical::AggregateSpec},
    types::{Error, Kind, Result},
};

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
    matches!(
        name.to_ascii_lowercase().as_str(),
        "count"
            | "sum"
            | "avg"
            | "min"
            | "max"
            | "median"
            | "group_concat"
            | "any_value"
            | "bit_and"
            | "bit_or"
            | "bit_xor"
            | "var_pop"
            | "variance"
            | "var_samp"
            | "std"
            | "stddev"
            | "stddev_pop"
            | "stddev_samp"
    )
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
    if is_aggregate_call(expr).is_some() {
        return true;
    }
    match crate::bind::unparenthesized(expr) {
        Expr::UnaryOp { expr, .. }
        | Expr::Extract { expr, .. }
        | Expr::Cast { expr, .. }
        | Expr::IsNull(expr)
        | Expr::IsNotNull(expr)
        | Expr::IsTrue(expr)
        | Expr::IsNotTrue(expr)
        | Expr::IsFalse(expr)
        | Expr::IsNotFalse(expr)
        | Expr::IsUnknown(expr)
        | Expr::IsNotUnknown(expr) => contains_aggregate(expr),
        Expr::BinaryOp { left, right, .. } => contains_aggregate(left) || contains_aggregate(right),
        Expr::Between {
            expr, low, high, ..
        } => contains_aggregate(expr) || contains_aggregate(low) || contains_aggregate(high),
        Expr::InList { expr, list, .. } => {
            contains_aggregate(expr) || list.iter().any(contains_aggregate)
        }
        Expr::Like { expr, .. } | Expr::Substring { expr, .. } => contains_aggregate(expr),
        Expr::Case {
            operand,
            conditions,
            results,
            else_result,
        } => {
            operand.as_deref().is_some_and(contains_aggregate)
                || conditions.iter().any(contains_aggregate)
                || results.iter().any(contains_aggregate)
                || else_result.as_deref().is_some_and(contains_aggregate)
        }
        Expr::Function(f) => {
            let in_args = match &f.args {
                FunctionArguments::List(args) => args.args.iter().any(|arg| match arg {
                    FunctionArg::Unnamed(FunctionArgExpr::Expr(e)) => contains_aggregate(e),
                    _ => false,
                }),
                _ => false,
            };
            let in_over = matches!(&f.over, Some(sqlparser::ast::WindowType::WindowSpec(spec)) if {
                spec.partition_by.iter().any(contains_aggregate)
                    || spec.order_by.iter().any(|o| contains_aggregate(&o.expr))
            });
            in_args || in_over
        }
        _ => false,
    }
}

pub(super) fn is_null_literal(expr: &Expr) -> bool {
    matches!(crate::bind::unparenthesized(expr), Expr::Value(Value::Null))
}

pub(super) fn agg_bad_arg_error(name: &str, kind: &Kind, arg: &Expr) -> Error {
    let type_name = if crate::aggregate::core::boolean_expression(arg) {
        "BOOL"
    } else if name == "median"
        && matches!(
            crate::bind::unparenthesized(arg),
            Expr::Value(Value::SingleQuotedString(s) | Value::DoubleQuotedString(s)) if s.is_empty()
        )
    {
        "CHAR"
    } else {
        crate::vector_ops::type_name(kind, arg)
    };
    Error::new(
        20203,
        "HY000",
        format!("invalid argument aggregate function {name}, bad value [{type_name}]"),
    )
}

pub(super) fn compile_agg_arg(
    arg: &Expr,
    slot_lookup: &dyn Fn(usize) -> Option<(SlotId, Kind)>,
    cenv: &CompileEnv<'_>,
) -> Result<Option<(BoundExpr, Kind)>> {
    if let Some((decimal_kind, value)) = crate::aggregate::core::decimal_literal(arg)? {
        let scalar = TypedScalar::new(decimal_kind.clone(), value)?;
        return Ok(Some((BoundExpr::Const(scalar), decimal_kind)));
    }
    let Some(bound) = compile_bound_expr(arg, slot_lookup, None, cenv) else {
        return Ok(None);
    };
    let kind = bound.kind().clone();
    Ok(Some((bound, kind)))
}

pub(super) fn parse_aggregate(
    expr: &Expr,
    slot_lookup: &dyn Fn(usize) -> Option<(SlotId, Kind)>,
    cenv: &CompileEnv<'_>,
) -> Result<Option<(AggregateSpec, Kind)>> {
    let Some(f) = is_aggregate_call(expr) else {
        return Ok(None);
    };
    let FunctionArguments::List(args) = &f.args else {
        return Ok(None);
    };
    let name = f.name.to_string().to_ascii_lowercase();
    let distinct = args.duplicate_treatment == Some(DuplicateTreatment::Distinct);

    if name == "group_concat" {
        let mut separator = ",".to_owned();
        match args.clauses.as_slice() {
            [] => {}
            [FunctionArgumentClause::Separator(Value::SingleQuotedString(value))] => {
                separator = value.clone();
            }
            _ => {
                return Err(Error::unsupported(
                    "GROUP_CONCAT modifier is not implemented",
                ));
            }
        }
        if args.args.is_empty() {
            return Err(crate::types::bad(
                "GROUP_CONCAT requires at least one argument",
            ));
        }
        let mut exprs = Vec::with_capacity(args.args.len());
        for item in &args.args {
            let FunctionArg::Unnamed(FunctionArgExpr::Expr(arg)) = item else {
                return Err(crate::types::bad("GROUP_CONCAT requires expressions"));
            };
            if contains_aggregate(arg) {
                return Ok(None);
            }
            let Some((bound, kind)) = compile_agg_arg(arg, slot_lookup, cenv)? else {
                return Ok(None);
            };
            crate::aggregate::core::scalar_key(&kind)?;
            exprs.push(bound);
        }
        return Ok(Some((
            AggregateSpec::GroupConcat {
                exprs,
                separator,
                distinct,
            },
            Kind::Text,
        )));
    }

    if !args.clauses.is_empty() {
        return Err(Error::unsupported("aggregate modifier is not implemented"));
    }

    if name == "count"
        && args.duplicate_treatment.is_none()
        && matches!(
            args.args.as_slice(),
            [FunctionArg::Unnamed(FunctionArgExpr::Wildcard)]
        )
    {
        return Ok(Some((AggregateSpec::CountAll, Kind::Int)));
    }

    let arg = match args.args.as_slice() {
        [FunctionArg::Unnamed(FunctionArgExpr::Expr(arg))] => arg,
        _ if matches!(name.as_str(), "bit_and" | "bit_or" | "bit_xor") => {
            return Err(crate::types::bad(
                "bitwise aggregate requires one expression",
            ));
        }
        _ if name == "median"
            || crate::aggregate::statistics::Statistic::named(&name).is_some() =>
        {
            return Err(crate::types::bad(
                "statistical aggregate requires one expression",
            ));
        }
        _ => {
            return Err(Error::unsupported(
                "aggregate requires one expression, or COUNT(*)",
            ));
        }
    };

    if contains_aggregate(arg) {
        return Ok(None);
    }

    let Some((bound, mut kind)) = compile_agg_arg(arg, slot_lookup, cenv)? else {
        return Ok(None);
    };

    if matches!(
        name.as_str(),
        "min" | "max" | "bit_and" | "bit_or" | "bit_xor"
    ) && is_null_literal(arg)
    {
        kind = Kind::Uint8;
    }

    let is_numeric_agg = matches!(name.as_str(), "sum" | "avg" | "median")
        || crate::aggregate::statistics::Statistic::named(&name).is_some();
    if is_numeric_agg {
        if is_null_literal(arg) {
            kind = Kind::Int;
        } else if crate::aggregate::core::boolean_expression(arg) || !kind.is_number() {
            return Err(agg_bad_arg_error(&name, &kind, arg));
        }
    }

    match name.as_str() {
        "count" => {
            if distinct {
                crate::aggregate::core::scalar_key(&kind)?;
                Ok(Some((AggregateSpec::CountDistinct(bound), Kind::Int)))
            } else {
                Ok(Some((AggregateSpec::Count(bound), Kind::Int)))
            }
        }
        "sum" => {
            if matches!(kind, Kind::Decimal(39.., _)) {
                return Ok(None);
            }
            if distinct {
                crate::aggregate::core::scalar_key(&kind)?;
            }
            let out_kind = crate::aggregate::core::decimal_sum_result(&kind);
            Ok(Some((
                AggregateSpec::Sum {
                    expr: bound,
                    kind,
                    distinct,
                },
                out_kind,
            )))
        }
        "avg" => {
            if matches!(kind, Kind::Decimal(39.., _)) {
                return Ok(None);
            }
            if distinct {
                crate::aggregate::core::scalar_key(&kind)?;
            }
            let out_kind = crate::aggregate::core::decimal_avg_result(&kind);
            Ok(Some((
                AggregateSpec::Avg {
                    expr: bound,
                    kind,
                    distinct,
                },
                out_kind,
            )))
        }
        "min" => {
            crate::aggregate::core::scalar_key(&kind)?;
            Ok(Some((AggregateSpec::Min(bound), kind)))
        }
        "max" => {
            crate::aggregate::core::scalar_key(&kind)?;
            Ok(Some((AggregateSpec::Max(bound), kind)))
        }
        "median" => {
            crate::aggregate::core::scalar_key(&kind)?;
            let out_kind = crate::aggregate::median::result_kind(&kind)?;
            Ok(Some((
                AggregateSpec::Median {
                    expr: bound,
                    kind,
                    distinct,
                },
                out_kind,
            )))
        }
        "bit_and" | "bit_or" | "bit_xor" => {
            let op = match name.as_str() {
                "bit_and" => crate::aggregate::bitwise::Bitwise::And,
                "bit_or" => crate::aggregate::bitwise::Bitwise::Or,
                _ => crate::aggregate::bitwise::Bitwise::Xor,
            };
            let out_kind = op.bind(&name, arg, &kind, args.duplicate_treatment)?;
            crate::aggregate::core::scalar_key(&kind)?;
            Ok(Some((AggregateSpec::Bitwise { expr: bound, op }, out_kind)))
        }
        "any_value" => {
            if matches!(
                kind,
                Kind::Vector(_) | Kind::Vector64(_) | Kind::Decimal(39.., _)
            ) {
                return Err(Error::unsupported(
                    "ANY_VALUE input type is not implemented",
                ));
            }
            if crate::aggregate::core::boolean_expression(arg) {
                kind = Kind::Bool;
            }
            Ok(Some((AggregateSpec::AnyValue(bound), kind)))
        }
        _ => {
            let Some(stat) = crate::aggregate::statistics::Statistic::named(&name) else {
                return Ok(None);
            };
            if matches!(kind, Kind::Decimal(39.., _)) {
                return Err(Error::unsupported(
                    "statistical aggregates with DECIMAL256 are not implemented",
                ));
            }
            crate::aggregate::core::scalar_key(&kind)?;
            let out_kind = crate::aggregate::core::decimal_avg_result(&kind);
            Ok(Some((
                AggregateSpec::Statistic {
                    expr: bound,
                    kind,
                    stat,
                    distinct,
                },
                out_kind,
            )))
        }
    }
}

pub(super) const AGG_SLOT_PREFIX: &str = "__mors_agg_";

pub(super) fn agg_slot_index(expr: &Expr) -> Option<usize> {
    match crate::bind::unparenthesized(expr) {
        Expr::Value(Value::Placeholder(tag)) => tag.strip_prefix(AGG_SLOT_PREFIX)?.parse().ok(),
        Expr::Identifier(id) => id.value.strip_prefix(AGG_SLOT_PREFIX)?.parse().ok(),
        _ => None,
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn rewrite_post_agg_expr(
    expr: &Expr,
    group_ast: &[Expr],
    group_kinds: &[Kind],
    base_slots: &HashMap<usize, (SlotId, Kind)>,
    cenv: &CompileEnv<'_>,
    agg_specs: &mut Vec<AggregateSpec>,
    agg_kinds: &mut Vec<Kind>,
    agg_ast_keys: &mut Vec<Expr>,
) -> Result<Option<Expr>> {
    let norm = crate::bind::unparenthesized(expr);
    if let Some(pos) = group_ast
        .iter()
        .position(|g| crate::bind::unparenthesized(g) == norm)
    {
        return Ok(Some(Expr::Value(Value::Placeholder(format!(
            "{AGG_SLOT_PREFIX}{pos}"
        )))));
    }
    if is_aggregate_call(norm).is_some() {
        let slot_idx = if let Some(prev) = agg_ast_keys.iter().position(|k| k == norm) {
            group_kinds.len() + prev
        } else {
            let Some((spec, kind)) = parse_aggregate(norm, &|g| base_slots.get(&g).cloned(), cenv)?
            else {
                return Ok(None);
            };
            let idx = group_kinds.len() + agg_specs.len();
            agg_specs.push(spec);
            agg_kinds.push(kind);
            agg_ast_keys.push(norm.clone());
            idx
        };
        return Ok(Some(Expr::Value(Value::Placeholder(format!(
            "{AGG_SLOT_PREFIX}{slot_idx}"
        )))));
    }
    macro_rules! rec {
        ($e:expr) => {
            match rewrite_post_agg_expr(
                $e,
                group_ast,
                group_kinds,
                base_slots,
                cenv,
                agg_specs,
                agg_kinds,
                agg_ast_keys,
            )? {
                Some(v) => v,
                None => return Ok(None),
            }
        };
    }
    Ok(Some(match norm {
        Expr::Identifier(_) => return Ok(None),
        Expr::Value(_) | Expr::TypedString { .. } | Expr::Interval(_) => norm.clone(),
        Expr::UnaryOp { op, expr: inner } => Expr::UnaryOp {
            op: *op,
            expr: Box::new(rec!(inner)),
        },
        Expr::BinaryOp { left, op, right } => Expr::BinaryOp {
            left: Box::new(rec!(left)),
            op: op.clone(),
            right: Box::new(rec!(right)),
        },
        Expr::Between {
            expr: target,
            negated,
            low,
            high,
        } => Expr::Between {
            expr: Box::new(rec!(target)),
            negated: *negated,
            low: Box::new(rec!(low)),
            high: Box::new(rec!(high)),
        },
        Expr::InList {
            expr: target,
            list,
            negated,
        } => {
            let mut items = Vec::with_capacity(list.len());
            for item in list {
                items.push(rec!(item));
            }
            Expr::InList {
                expr: Box::new(rec!(target)),
                list: items,
                negated: *negated,
            }
        }
        Expr::IsNull(inner) => Expr::IsNull(Box::new(rec!(inner))),
        Expr::IsNotNull(inner) => Expr::IsNotNull(Box::new(rec!(inner))),
        Expr::IsTrue(inner) => Expr::IsTrue(Box::new(rec!(inner))),
        Expr::IsNotTrue(inner) => Expr::IsNotTrue(Box::new(rec!(inner))),
        Expr::IsFalse(inner) => Expr::IsFalse(Box::new(rec!(inner))),
        Expr::IsNotFalse(inner) => Expr::IsNotFalse(Box::new(rec!(inner))),
        Expr::IsUnknown(inner) => Expr::IsUnknown(Box::new(rec!(inner))),
        Expr::IsNotUnknown(inner) => Expr::IsNotUnknown(Box::new(rec!(inner))),
        Expr::Cast {
            kind,
            expr: inner,
            data_type,
            format,
        } => Expr::Cast {
            kind: kind.clone(),
            expr: Box::new(rec!(inner)),
            data_type: data_type.clone(),
            format: format.clone(),
        },
        Expr::Tuple(items) => {
            let mut next = Vec::with_capacity(items.len());
            for item in items {
                next.push(rec!(item));
            }
            Expr::Tuple(next)
        }
        Expr::Like {
            negated,
            any,
            expr: target,
            pattern,
            escape_char,
        } => Expr::Like {
            negated: *negated,
            any: *any,
            expr: Box::new(rec!(target)),
            pattern: pattern.clone(),
            escape_char: escape_char.clone(),
        },
        Expr::Extract {
            field,
            syntax,
            expr: inner,
        } => Expr::Extract {
            field: field.clone(),
            syntax: syntax.clone(),
            expr: Box::new(rec!(inner)),
        },
        Expr::Substring {
            expr: target,
            substring_from,
            substring_for,
            special,
        } => Expr::Substring {
            expr: Box::new(rec!(target)),
            substring_from: match substring_from.as_deref() {
                Some(f) => Some(Box::new(rec!(f))),
                None => None,
            },
            substring_for: match substring_for.as_deref() {
                Some(l) => Some(Box::new(rec!(l))),
                None => None,
            },
            special: *special,
        },
        Expr::Case {
            operand,
            conditions,
            results,
            else_result,
        } => {
            let new_op = match operand.as_deref() {
                Some(op) => Some(Box::new(rec!(op))),
                None => None,
            };
            let mut new_conds = Vec::with_capacity(conditions.len());
            for c in conditions {
                new_conds.push(rec!(c));
            }
            let mut new_results = Vec::with_capacity(results.len());
            for r in results {
                new_results.push(rec!(r));
            }
            let new_else = match else_result.as_deref() {
                Some(e) => Some(Box::new(rec!(e))),
                None => None,
            };
            Expr::Case {
                operand: new_op,
                conditions: new_conds,
                results: new_results,
                else_result: new_else,
            }
        }
        Expr::Function(f) => {
            let FunctionArguments::List(args) = &f.args else {
                return Ok(None);
            };
            let mut next_args = args.args.clone();
            for arg in &mut next_args {
                match arg {
                    FunctionArg::Unnamed(FunctionArgExpr::Expr(e)) => {
                        *e = rec!(e);
                    }
                    FunctionArg::Unnamed(FunctionArgExpr::Wildcard) if f.over.is_some() => {}
                    _ => return Ok(None),
                }
            }
            let mut next_f = f.clone();
            let mut next_list = args.clone();
            next_list.args = next_args;
            next_f.args = FunctionArguments::List(next_list);
            if let Some(sqlparser::ast::WindowType::WindowSpec(spec)) = &mut next_f.over {
                for p in &mut spec.partition_by {
                    *p = rec!(p);
                }
                for o in &mut spec.order_by {
                    o.expr = rec!(&o.expr);
                }
            }
            Expr::Function(next_f)
        }
        _ => return Ok(None),
    }))
}
