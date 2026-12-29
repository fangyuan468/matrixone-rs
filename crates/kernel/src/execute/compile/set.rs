use std::sync::atomic::AtomicBool;

use sqlparser::ast::{Expr, Query, SetExpr, SetOperator as AstSetOperator, SetQuantifier, Value};

use super::{
    CompiledSelectPlan, SharedCompile,
    expr::{CompileEnv, compile_bound_expr_with_custom},
    logical::{BoundQuery, LogicalPlan},
};
use crate::{
    batch::SlotId,
    conditional::null_literal,
    context::EvalContext,
    execute::{
        expression::BoundExpr,
        plan::{Set, SetBranch, SetOperator},
        set::{SetCast, union_kind},
    },
    sort::SortDirection,
    storage::View,
    types::{Error, Kind, Result, Schema},
};

fn casts(input: &mut Schema, expressions: &[Option<Expr>]) -> Result<Vec<SetCast>> {
    input
        .fields
        .iter_mut()
        .zip(expressions)
        .map(|(field, expression)| {
            let exact_literal = if field.kind == Kind::Float
                && let Some(expression) = expression.as_ref()
                && let Some(kind) = crate::decimal::arithmetic_literal(expression)?
            {
                field.kind = kind;
                field.float_display = None;
                crate::decimal::arithmetic_literal_value(expression)?
            } else {
                None
            };
            Ok(SetCast {
                source: field.kind.clone(),
                target: field.kind.clone(),
                exact_literal,
            })
        })
        .collect()
}

pub(super) fn compile(
    query: &Query,
    shared: &mut SharedCompile,
    view: &View<'_>,
    context: EvalContext<'_>,
    cancel: &AtomicBool,
) -> Result<Option<CompiledSelectPlan>> {
    let SetExpr::SetOperation {
        left,
        right,
        op,
        set_quantifier,
    } = query.body.as_ref()
    else {
        unreachable!("set compiler requires a set operation");
    };
    crate::sql::validate_except_quantifier(*op, set_quantifier)?;
    let all = match set_quantifier {
        SetQuantifier::All => true,
        SetQuantifier::None | SetQuantifier::Distinct => false,
        _ => {
            return Err(Error::unsupported(
                "UNION BY NAME quantifier is not implemented",
            ));
        }
    };
    let operator = match op {
        AstSetOperator::Union => SetOperator::Union,
        AstSetOperator::Except => SetOperator::Except,
        AstSetOperator::Intersect => SetOperator::Intersect,
    };
    let branch_context = EvalContext {
        join_reorder_forbidden: context.join_reorder_forbidden
            || query.limit.is_some()
            || query.offset.is_some(),
        ..context
    };
    let left_query = crate::sql::bare_query(left.as_ref().clone());
    let right_query = crate::sql::bare_query(right.as_ref().clone());
    let previous = std::mem::replace(&mut shared.set_branch, true);
    let branches = (|| -> Result<_> {
        let left = shared.compile_query(&left_query, view, branch_context, cancel, None)?;
        let right = shared.compile_query(&right_query, view, branch_context, cancel, None)?;
        Ok(left.zip(right))
    })();
    shared.set_branch = previous;
    let Some((
        (left_plan, mut left_schema, _, left_rows, left_exprs),
        (right_plan, mut right_schema, _, right_rows, right_exprs),
    )) = branches?
    else {
        return Ok(None);
    };
    let width = left_schema.fields.len();
    if width != right_schema.fields.len() {
        return Err(Error::unsupported(
            "SELECT statements have different number of columns",
        ));
    }
    let mut left_casts = casts(&mut left_schema, &left_exprs)?;
    let mut right_casts = casts(&mut right_schema, &right_exprs)?;
    for index in 0..width {
        let field = &mut left_schema.fields[index];
        let right = &right_schema.fields[index];
        let left_expr = left_exprs[index].as_ref();
        let right_expr = right_exprs[index].as_ref();
        let target = union_kind(&field.kind, left_expr, &right.kind, right_expr)?;
        if !all || operator != SetOperator::Union {
            crate::aggregate::core::group_key(&target)?;
        }
        left_casts[index].target = target.clone();
        right_casts[index].target = target.clone();
        left_casts[index].validate(left_expr.is_some_and(crate::conditional::null_literal))?;
        right_casts[index].validate(right_expr.is_some_and(crate::conditional::null_literal))?;
        if field.kind != target {
            field.kind = target;
            field.float_display = None;
        }
        field.nullable |= right.nullable;
    }
    let set = Set {
        operator,
        all,
        left: SetBranch {
            plan: left_plan,
            casts: left_casts,
        },
        right: SetBranch {
            plan: right_plan,
            casts: right_casts,
        },
        schema: left_schema.clone(),
    };
    let root = apply_outer_clauses(
        LogicalPlan::Set(Box::new(set)),
        query,
        &left_schema,
        context,
        all,
    )?;
    let columns = left_schema
        .fields
        .iter()
        .map(|field| crate::query::projection_column(field, None, false))
        .collect();
    // A set column is untyped NULL only if both inputs prove it. Branch
    // expressions otherwise describe only one input, not the set result.
    let projections = left_exprs
        .into_iter()
        .zip(right_exprs)
        .map(|(left, right)| {
            left.filter(|expr| null_literal(expr) && right.as_ref().is_some_and(null_literal))
        })
        .collect();
    Ok(Some((
        BoundQuery {
            root,
            output_width: width,
            subqueries: Vec::new(),
            division_by_zero_is_error: context.division_by_zero_is_error,
        },
        left_schema,
        columns,
        left_rows.saturating_add(right_rows),
        projections,
    )))
}

fn apply_outer_clauses(
    root: LogicalPlan,
    query: &Query,
    schema: &Schema,
    context: EvalContext<'_>,
    all: bool,
) -> Result<LogicalPlan> {
    let row_count = |expr: &Expr, label: &str| {
        let context = EvalContext {
            subqueries: None,
            ..context
        };
        usize::try_from(crate::expr::row_count(expr, context, label)?)
            .map_err(|_| crate::types::bad(format!("{label} out of range")))
    };
    let limit = query
        .limit
        .as_ref()
        .map(|expr| row_count(expr, "LIMIT"))
        .transpose()?;
    let offset = query
        .offset
        .as_ref()
        .map(|offset| row_count(&offset.value, "OFFSET"))
        .transpose()?
        .unwrap_or(0);
    let mut keys = Vec::new();
    let env = CompileEnv {
        ivfflat_query: None,
        context,
        subqueries: &[],
        fulltext_sources: &[],
        binding_complete: true,
    };
    for order in query.order_by.iter().flat_map(|order| &order.exprs) {
        let expression = &order.expr;
        if !all
            && matches!(
                crate::aggregate::core::normalized(expression),
                Expr::Value(Value::Null)
            )
        {
            continue;
        }
        if !all && matches!(expression, Expr::Value(value) if !matches!(value, Value::Number(..))) {
            return Err(Error::new(
                1149,
                "42000",
                "SQL syntax error: unsupported constant in ORDER BY",
            ));
        }
        let slot = |i: usize| (SlotId(i as u16), schema.fields[i].kind.clone());
        let direct = match crate::bind::order_position(expression, schema.fields.len())? {
            Some(i) => Some(slot(i)),
            None => match expression {
                Expr::Identifier(name) => {
                    crate::bind::validate_expr_in(expression, Some(schema), context)?;
                    Some(slot(crate::schema::field_index(schema, &name.value)?))
                }
                _ => None,
            },
        };
        let expr = if let Some((slot, kind)) = direct {
            if kind == Kind::Json {
                return Err(Error::unsupported("JSON ordering is not implemented"));
            }
            BoundExpr::Slot { slot, kind }
        } else {
            if !all {
                return Err(Error::new(
                    1149,
                    "42000",
                    "SQL syntax error: for SELECT DISTINCT, ORDER BY expressions must appear in select list",
                ));
            }
            crate::bind::validate_expr_in(expression, Some(schema), context)?;
            let resolve = |expr: &Expr| {
                let Expr::Identifier(name) = expr else {
                    return None;
                };
                crate::schema::field_index(schema, &name.value)
                    .ok()
                    .map(slot)
            };
            compile_bound_expr_with_custom(expression, &|_| None, None, &env, Some(&resolve))?
                .ok_or_else(|| Error::unsupported("set ORDER BY expression is not implemented"))?
        };
        let ascending = order.asc.unwrap_or(true);
        keys.push((
            expr,
            SortDirection {
                ascending,
                nulls_first: order.nulls_first.unwrap_or(ascending),
            },
        ));
    }
    let mut plan = root;
    if !keys.is_empty() {
        plan = LogicalPlan::Sort {
            input: Box::new(plan),
            keys,
            limit: None,
            offset: 0,
            output_schema: schema.clone(),
        };
    }
    if limit.is_some() || offset != 0 {
        plan = LogicalPlan::Limit {
            input: Box::new(plan),
            limit,
            offset,
        };
    }
    Ok(plan.optimize())
}
