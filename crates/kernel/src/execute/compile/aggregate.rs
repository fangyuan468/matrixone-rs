use std::{collections::HashMap, ops::ControlFlow};

use sqlparser::ast::{
    DuplicateTreatment, Expr, FunctionArg, FunctionArgExpr, FunctionArgumentClause,
    FunctionArguments, Query, Value, VisitMut, VisitorMut,
};

use super::expr::{CompileEnv, compile_bound_expr};
use crate::{
    aggregate::core::{self, Operation},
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

fn nested_aggregate(name: &str) -> Error {
    Error::new(
        1149,
        "42000",
        format!("SQL syntax error: aggregate function {name} calls cannot be nested"),
    )
}

pub(super) fn contains_aggregate(expr: &Expr) -> bool {
    core::find_aggregate(expr).is_some()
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
    let Some(bound) = compile_bound_expr(arg, slot_lookup, None, cenv)? else {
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
                return Err(nested_aggregate(&name));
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
        return Err(nested_aggregate(&name));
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

pub(super) struct PostAggregate<'a> {
    pub(super) group_columns: &'a [Option<usize>],
    pub(super) group_count: usize,
    pub(super) base_slots: &'a HashMap<usize, (SlotId, Kind)>,
    pub(super) cenv: &'a CompileEnv<'a>,
    pub(super) column_label: Option<&'a dyn Fn(usize) -> Option<String>>,
    pub(super) specs: Vec<AggregateSpec>,
    pub(super) kinds: Vec<Kind>,
    pub(super) keys: Vec<Expr>,
}

impl PostAggregate<'_> {
    pub(super) fn rewrite(&mut self, expr: &Expr) -> Result<Option<Expr>> {
        struct Rewrite<'a, 'b> {
            plan: &'a mut PostAggregate<'b>,
            depth: usize,
        }
        impl VisitorMut for Rewrite<'_, '_> {
            type Break = Option<Error>;

            fn pre_visit_query(&mut self, _: &mut Query) -> ControlFlow<Self::Break> {
                self.depth += 1;
                ControlFlow::Continue(())
            }

            fn post_visit_query(&mut self, _: &mut Query) -> ControlFlow<Self::Break> {
                self.depth -= 1;
                ControlFlow::Continue(())
            }

            fn pre_visit_expr(&mut self, expr: &mut Expr) -> ControlFlow<Self::Break> {
                if self.depth != 0 {
                    return ControlFlow::Continue(());
                }
                match self.plan.replacement(expr) {
                    Ok(Some(slot)) => {
                        *expr = Expr::Value(Value::Placeholder(format!("{AGG_SLOT_PREFIX}{slot}")));
                    }
                    Ok(None) => {}
                    Err(error) => return ControlFlow::Break(error),
                }
                ControlFlow::Continue(())
            }
        }
        let mut rewritten = expr.clone();
        match rewritten.visit(&mut Rewrite {
            plan: self,
            depth: 0,
        }) {
            ControlFlow::Continue(()) => Ok(Some(rewritten)),
            ControlFlow::Break(None) => Ok(None),
            ControlFlow::Break(Some(error)) => Err(error),
        }
    }

    fn replacement(&mut self, expr: &Expr) -> std::result::Result<Option<usize>, Option<Error>> {
        if core::aggregate(crate::bind::unparenthesized(expr)) {
            let norm = core::normalized(expr);
            if let Some(index) = self.keys.iter().position(|key| key == &norm) {
                return Ok(Some(self.group_count + index));
            }
            let (spec, kind) =
                parse_aggregate(expr, &|g| self.base_slots.get(&g).cloned(), self.cenv)
                    .map_err(Some)?
                    .ok_or(None)?;
            let index = self.group_count + self.specs.len();
            self.specs.push(spec);
            self.kinds.push(kind);
            self.keys.push(norm);
            return Ok(Some(index));
        }
        if let Some(global) = super::expr::slot_index(expr) {
            // A correlated subquery may expose an outer input column only
            // when its probe is detached. Its grouped value is already bound.
            if let Some(index) = self
                .group_columns
                .iter()
                .position(|key| *key == Some(global))
            {
                return Ok(Some(index));
            }
            return Err(self
                .column_label
                .and_then(|label| label(global))
                .map(|label| core::ungrouped_column(&label)));
        }
        if self.column_label.is_some()
            && self.cenv.context.outer.is_some()
            && matches!(expr, Expr::Identifier(_) | Expr::CompoundIdentifier(_))
            && crate::bind::outer_reference(expr, self.cenv.context.outer)
                .map_err(Some)?
                .is_some()
        {
            return Err(Some(core::ungrouped_column(&expr.to_string())));
        }
        Ok(None)
    }
}
