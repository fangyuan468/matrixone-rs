//! General SQL SELECT compilation into a composable PhysicalOp tree.
use std::collections::{BTreeSet, HashMap};
use std::sync::atomic::AtomicBool;

use sqlparser::ast::{
    BinaryOperator, DateTimeField, Expr, FunctionArg, FunctionArgExpr, FunctionArguments,
    GroupByExpr, Ident, JoinConstraint, JoinOperator, Query, Select, SelectItem, SetExpr,
    TableFactor, Value,
};

use super::{
    expression::{BoundExpr, BoundPredicate},
    join::KeyLayout,
    physical::{
        AggregateSpec, FilterOp, HashAggregateOp, HashJoinOp, JoinOutputSlot, PhysicalOp,
        PhysicalPlan, ProjectOp, RuntimeTarget, ScanOp, SortOp,
    },
};
use crate::{
    batch::{SlotId, TypedScalar},
    context::EvalContext,
    join::planner,
    keys::ComparisonKey,
    query::ParallelPredicate,
    sort::SortDirection,
    storage::{
        View,
        column_engine_read::{ColumnMask, PruneOp},
    },
    types::{Cell, Kind, Result, Schema},
};

fn slot_index(expr: &Expr) -> Option<usize> {
    let Expr::Identifier(id) = crate::bind::unparenthesized(expr) else {
        return None;
    };
    id.value.strip_prefix("__mors_join_")?.parse().ok()
}

fn plain_select(query: &Query) -> Option<&Select> {
    let SetExpr::Select(select) = query.body.as_ref() else {
        return None;
    };
    let mut remainder = select.as_ref().clone();
    let empty = crate::sql::empty_select();
    remainder.select_token = empty.select_token.clone();
    remainder.from.clear();
    remainder.projection.clear();
    remainder.selection = None;
    remainder.group_by = empty.group_by.clone();
    let mut shell = query.clone();
    *shell.body = SetExpr::Select(Box::new(remainder));
    shell.order_by = None;
    shell.limit = None;
    shell.offset = None;
    (shell == crate::sql::bare_query(SetExpr::Select(Box::new(empty)))).then_some(select)
}

fn flatten_from(
    from: &[sqlparser::ast::TableWithJoins],
    sources: &mut Vec<TableFactor>,
    predicates: &mut Vec<Expr>,
) -> Option<()> {
    for item in from {
        if !matches!(
            &item.relation,
            TableFactor::Table {
                args: None,
                version: None,
                with_hints,
                partitions,
                json_path: None,
                alias,
                ..
            } if with_hints.is_empty()
                && partitions.is_empty()
                && alias.as_ref().is_none_or(|a| a.columns.is_empty())
        ) {
            return None;
        }
        sources.push(item.relation.clone());
        for join in &item.joins {
            if join.global
                || !matches!(
                    &join.relation,
                    TableFactor::Table {
                        args: None,
                        version: None,
                        with_hints,
                        partitions,
                        json_path: None,
                        alias,
                        ..
                    } if with_hints.is_empty()
                        && partitions.is_empty()
                        && alias.as_ref().is_none_or(|a| a.columns.is_empty())
                )
            {
                return None;
            }
            match &join.join_operator {
                JoinOperator::Inner(JoinConstraint::On(expr)) => {
                    predicates.push(expr.clone());
                }
                JoinOperator::Inner(JoinConstraint::None) | JoinOperator::CrossJoin => {}
                _ => return None,
            }
            sources.push(join.relation.clone());
        }
    }
    (!sources.is_empty() && sources.len() <= 8).then_some(())
}

fn split_conjuncts(expr: &Expr, out: &mut Vec<Expr>) {
    match crate::bind::unparenthesized(expr) {
        Expr::BinaryOp {
            left,
            op: BinaryOperator::And,
            right,
        } => {
            split_conjuncts(left, out);
            split_conjuncts(right, out);
        }
        other => out.push(other.clone()),
    }
}

fn simple_function_args(expr: &Expr) -> Option<(&sqlparser::ast::Function, &[FunctionArg])> {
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
    if args.duplicate_treatment.is_some() || !args.clauses.is_empty() {
        return None;
    }
    Some((f, args.args.as_slice()))
}

fn collect_slots(expr: &Expr, out: &mut BTreeSet<usize>) -> bool {
    if let Some((_, args)) = simple_function_args(expr) {
        return match args {
            [FunctionArg::Unnamed(FunctionArgExpr::Wildcard)] => true,
            [FunctionArg::Unnamed(FunctionArgExpr::Expr(e))] => collect_slots(e, out),
            _ => false,
        };
    }
    match crate::bind::unparenthesized(expr) {
        Expr::Identifier(id) => {
            if let Some(index) = id
                .value
                .strip_prefix("__mors_join_")
                .and_then(|s| s.parse::<usize>().ok())
            {
                out.insert(index);
                true
            } else {
                false
            }
        }
        Expr::Value(_) | Expr::TypedString { .. } => true,
        Expr::UnaryOp { expr, .. } => collect_slots(expr, out),
        Expr::BinaryOp { left, right, .. } => collect_slots(left, out) && collect_slots(right, out),
        Expr::Between {
            expr, low, high, ..
        } => collect_slots(expr, out) && collect_slots(low, out) && collect_slots(high, out),
        Expr::IsNull(expr) | Expr::IsNotNull(expr) | Expr::Extract { expr, .. } => {
            collect_slots(expr, out)
        }
        Expr::Like { expr, pattern, .. } => {
            collect_slots(expr, out)
                && matches!(
                    crate::bind::unparenthesized(pattern),
                    Expr::Value(Value::SingleQuotedString(_))
                )
        }
        _ => false,
    }
}

fn supported_column_kind(kind: &Kind) -> bool {
    kind.is_integer() || matches!(kind, Kind::Decimal(1..=38, _) | Kind::Date) || kind.is_text()
}

fn remap_expr_to_local(expr: &Expr, base: usize, schema: &Schema) -> Option<Expr> {
    Some(match crate::bind::unparenthesized(expr) {
        Expr::Identifier(id) => {
            let global: usize = id.value.strip_prefix("__mors_join_")?.parse().ok()?;
            let local = global.checked_sub(base)?;
            let field = schema.fields.get(local)?;
            Expr::Identifier(Ident::new(&field.name))
        }
        Expr::Value(_) | Expr::TypedString { .. } => expr.clone(),
        Expr::UnaryOp { op, expr } => Expr::UnaryOp {
            op: *op,
            expr: Box::new(remap_expr_to_local(expr, base, schema)?),
        },
        Expr::BinaryOp { left, op, right } => Expr::BinaryOp {
            left: Box::new(remap_expr_to_local(left, base, schema)?),
            op: op.clone(),
            right: Box::new(remap_expr_to_local(right, base, schema)?),
        },
        Expr::Between {
            expr,
            negated,
            low,
            high,
        } => Expr::Between {
            expr: Box::new(remap_expr_to_local(expr, base, schema)?),
            negated: *negated,
            low: Box::new(remap_expr_to_local(low, base, schema)?),
            high: Box::new(remap_expr_to_local(high, base, schema)?),
        },
        Expr::IsNull(inner) => Expr::IsNull(Box::new(remap_expr_to_local(inner, base, schema)?)),
        Expr::IsNotNull(inner) => {
            Expr::IsNotNull(Box::new(remap_expr_to_local(inner, base, schema)?))
        }
        Expr::Like {
            negated,
            any,
            expr,
            pattern,
            escape_char,
        } => Expr::Like {
            negated: *negated,
            any: *any,
            expr: Box::new(remap_expr_to_local(expr, base, schema)?),
            pattern: pattern.clone(),
            escape_char: escape_char.clone(),
        },
        _ => return None,
    })
}

fn literal_scalar(expr: &Expr, expected: Option<&Kind>) -> Option<TypedScalar> {
    let expr = crate::bind::unparenthesized(expr);
    if matches!(expr, Expr::Value(Value::Null)) {
        return TypedScalar::new(expected.cloned().unwrap_or(Kind::Int), Cell::Null).ok();
    }
    if let Expr::TypedString { data_type, value } = expr {
        if matches!(data_type, sqlparser::ast::DataType::Date) {
            let kind = Kind::Date;
            let cell = crate::temporal_conversion::unary(
                "DATE",
                Cell::Text(value.clone()),
                &Kind::Text,
                &crate::time_zone::TimeZone::utc(),
            )
            .ok()?;
            return TypedScalar::new(kind, cell).ok();
        }
        return None;
    }
    if let Expr::Value(Value::SingleQuotedString(s)) = expr {
        if matches!(expected, Some(Kind::Date)) {
            let cell = crate::temporal_conversion::unary(
                "DATE",
                Cell::Text(s.clone()),
                &Kind::Text,
                &crate::time_zone::TimeZone::utc(),
            )
            .ok()?;
            return TypedScalar::new(Kind::Date, cell).ok();
        }
        return TypedScalar::new(Kind::Text, Cell::Text(s.clone())).ok();
    }
    if let Some(kind) = crate::decimal::arithmetic_literal(expr).ok().flatten() {
        let cell = crate::decimal::arithmetic_literal_value(expr)
            .ok()
            .flatten()?;
        if matches!(kind, Kind::Decimal(1..=38, _)) {
            return TypedScalar::new(kind, cell).ok();
        }
    }
    match expr {
        Expr::Value(Value::Number(v, false)) if !v.contains(['.', 'e', 'E']) => {
            if let Ok(n) = v.parse::<i64>() {
                TypedScalar::new(Kind::Int, Cell::Int(n)).ok()
            } else if let Ok(n) = v.parse::<u64>() {
                TypedScalar::new(Kind::Uint64, Cell::UInt(n)).ok()
            } else {
                None
            }
        }
        Expr::UnaryOp {
            op: sqlparser::ast::UnaryOperator::Minus,
            expr: inner,
        } => match crate::bind::unparenthesized(inner) {
            Expr::Value(Value::Number(v, false)) if !v.contains(['.', 'e', 'E']) => {
                let n = format!("-{v}").parse::<i64>().ok()?;
                TypedScalar::new(Kind::Int, Cell::Int(n)).ok()
            }
            _ => None,
        },
        _ => None,
    }
}

fn compile_bound_expr(
    expr: &Expr,
    slot_lookup: &dyn Fn(usize) -> Option<(SlotId, Kind)>,
    expected_kind: Option<&Kind>,
) -> Option<BoundExpr> {
    if let Some(global) = slot_index(expr) {
        let (slot, kind) = slot_lookup(global)?;
        if !supported_column_kind(&kind) {
            return None;
        }
        return Some(BoundExpr::Slot { slot, kind });
    }
    if let Some(scalar) = literal_scalar(expr, expected_kind) {
        return Some(BoundExpr::Const(scalar));
    }
    match crate::bind::unparenthesized(expr) {
        Expr::Extract {
            field: DateTimeField::Year,
            expr: inner,
            ..
        } => {
            let inner = compile_bound_expr(inner, slot_lookup, Some(&Kind::Date))?;
            if *inner.kind() != Kind::Date {
                return None;
            }
            Some(BoundExpr::Year(Box::new(inner)))
        }
        Expr::BinaryOp { left, op, right }
            if matches!(
                op,
                BinaryOperator::Plus | BinaryOperator::Minus | BinaryOperator::Multiply
            ) =>
        {
            let l_bound = compile_bound_expr(left, slot_lookup, None)?;
            let r_bound = compile_bound_expr(right, slot_lookup, None)?;
            let l_kind = l_bound.kind().clone();
            let r_kind = r_bound.kind().clone();
            let plan =
                crate::decimal::arithmetic_plan(op, left, &l_kind, right, &r_kind).ok()??;
            if !matches!(plan.result(), Kind::Decimal(1..=38, _)) {
                return None;
            }
            let l_box = Box::new(l_bound);
            let r_box = Box::new(r_bound);
            let l_ast = Box::new(left.as_ref().clone());
            let r_ast = Box::new(right.as_ref().clone());
            Some(match op {
                BinaryOperator::Plus => BoundExpr::Add {
                    left: l_box,
                    right: r_box,
                    left_expr: l_ast,
                    right_expr: r_ast,
                    left_kind: l_kind,
                    right_kind: r_kind,
                    plan,
                },
                BinaryOperator::Minus => BoundExpr::Subtract {
                    left: l_box,
                    right: r_box,
                    left_expr: l_ast,
                    right_expr: r_ast,
                    left_kind: l_kind,
                    right_kind: r_kind,
                    plan,
                },
                BinaryOperator::Multiply => BoundExpr::Multiply {
                    left: l_box,
                    right: r_box,
                    left_expr: l_ast,
                    right_expr: r_ast,
                    left_kind: l_kind,
                    right_kind: r_kind,
                    plan,
                },
                _ => unreachable!(),
            })
        }
        _ => None,
    }
}

fn compile_bound_predicate(
    expr: &Expr,
    slot_lookup: &dyn Fn(usize) -> Option<(SlotId, Kind)>,
) -> Option<BoundPredicate> {
    match crate::bind::unparenthesized(expr) {
        Expr::BinaryOp {
            left,
            op: BinaryOperator::And,
            right,
        } => Some(BoundPredicate::And(
            Box::new(compile_bound_predicate(left, slot_lookup)?),
            Box::new(compile_bound_predicate(right, slot_lookup)?),
        )),
        Expr::BinaryOp { left, op, right }
            if matches!(
                op,
                BinaryOperator::Eq
                    | BinaryOperator::NotEq
                    | BinaryOperator::Lt
                    | BinaryOperator::LtEq
                    | BinaryOperator::Gt
                    | BinaryOperator::GtEq
            ) =>
        {
            let l_probe = compile_bound_expr(left, slot_lookup, None);
            let r_probe = compile_bound_expr(right, slot_lookup, None);
            let (l, r) = match (l_probe, r_probe) {
                (Some(l), Some(r)) => (l, r),
                (Some(l), None) => {
                    let r = compile_bound_expr(right, slot_lookup, Some(l.kind()))?;
                    (l, r)
                }
                (None, Some(r)) => {
                    let l = compile_bound_expr(left, slot_lookup, Some(r.kind()))?;
                    (l, r)
                }
                (None, None) => return None,
            };
            let numeric = |k: &Kind| k.is_integer() || matches!(k, Kind::Decimal(..));
            if !((*l.kind() == Kind::Date && *r.kind() == Kind::Date)
                || (l.kind().is_text() && r.kind().is_text())
                || (numeric(l.kind()) && numeric(r.kind())))
            {
                return None;
            }
            Some(BoundPredicate::Compare {
                left: Box::new(l),
                op: op.clone(),
                right: Box::new(r),
            })
        }
        Expr::IsNull(inner) => Some(BoundPredicate::IsNull {
            expr: Box::new(compile_bound_expr(inner, slot_lookup, None)?),
            negated: false,
        }),
        Expr::IsNotNull(inner) => Some(BoundPredicate::IsNull {
            expr: Box::new(compile_bound_expr(inner, slot_lookup, None)?),
            negated: true,
        }),
        Expr::Like {
            negated,
            any: false,
            expr: target,
            pattern,
            escape_char,
        } => {
            let target = compile_bound_expr(target, slot_lookup, None)?;
            if !target.kind().is_text() {
                return None;
            }
            let Expr::Value(Value::SingleQuotedString(pattern)) =
                crate::bind::unparenthesized(pattern)
            else {
                return None;
            };
            let escape = match escape_char {
                None => '\\',
                Some(s) if s.chars().count() == 1 => s.chars().next().unwrap(),
                _ => return None,
            };
            Some(BoundPredicate::Like {
                expr: Box::new(target),
                pattern: pattern.clone(),
                escape,
                negated: *negated,
            })
        }
        _ => None,
    }
}

fn contains_aggregate(expr: &Expr) -> bool {
    match crate::bind::unparenthesized(expr) {
        Expr::Function(_) => true,
        Expr::UnaryOp { expr, .. }
        | Expr::Extract { expr, .. }
        | Expr::IsNull(expr)
        | Expr::IsNotNull(expr) => contains_aggregate(expr),
        Expr::BinaryOp { left, right, .. } => contains_aggregate(left) || contains_aggregate(right),
        _ => false,
    }
}

fn parse_aggregate(
    expr: &Expr,
    slot_lookup: &dyn Fn(usize) -> Option<(SlotId, Kind)>,
) -> Option<(AggregateSpec, Kind)> {
    let (f, args) = simple_function_args(expr)?;
    let name = f.name.to_string().to_ascii_lowercase();
    if name == "count" && matches!(args, [FunctionArg::Unnamed(FunctionArgExpr::Wildcard)]) {
        return Some((AggregateSpec::CountAll, Kind::Int));
    }
    let [FunctionArg::Unnamed(FunctionArgExpr::Expr(arg))] = args else {
        return None;
    };
    if contains_aggregate(arg) {
        return None;
    }
    let bound = compile_bound_expr(arg, slot_lookup, None)?;
    let kind = bound.kind().clone();
    match name.as_str() {
        "count" => Some((AggregateSpec::Count(bound), Kind::Int)),
        "sum" => {
            if !(kind.is_integer() || matches!(kind, Kind::Decimal(1..=38, _))) {
                return None;
            }
            let out_kind = crate::aggregate::decimal_sum_result(&kind);
            Some((AggregateSpec::Sum { expr: bound, kind }, out_kind))
        }
        "min" => Some((AggregateSpec::Min(bound), kind)),
        "max" => Some((AggregateSpec::Max(bound), kind)),
        _ => None,
    }
}

fn leaf_selectivity(expr: &Expr) -> f64 {
    match crate::bind::unparenthesized(expr) {
        Expr::BinaryOp {
            left,
            op: BinaryOperator::Eq,
            right,
        } if slot_index(left).is_some() != slot_index(right).is_some() => 0.01,
        Expr::BinaryOp {
            op: BinaryOperator::NotEq,
            ..
        } => 0.9,
        Expr::BinaryOp {
            op:
                BinaryOperator::Lt | BinaryOperator::LtEq | BinaryOperator::Gt | BinaryOperator::GtEq,
            ..
        }
        | Expr::Between { negated: false, .. } => 0.1,
        Expr::Like { negated: false, .. } => 0.25,
        _ => 1.0,
    }
}

struct JoinEdge {
    left_table: usize,
    left_col: usize,
    left_global: usize,
    right_table: usize,
    right_col: usize,
    right_global: usize,
}

fn combine_conjuncts(exprs: Vec<Expr>) -> Option<Expr> {
    exprs.into_iter().reduce(|a, b| Expr::BinaryOp {
        left: Box::new(a),
        op: BinaryOperator::And,
        right: Box::new(b),
    })
}

fn slot_lookup_map(
    globals: &[usize],
    global_info: &[(usize, usize, Kind)],
) -> HashMap<usize, (SlotId, Kind)> {
    globals
        .iter()
        .enumerate()
        .map(|(i, &g)| (g, (SlotId(i as u16), global_info[g].2.clone())))
        .collect()
}

struct ParsedSelect<'a> {
    select: &'a Select,
    group_exprs: &'a [Expr],
    limit: Option<usize>,
    offset: usize,
    names: Vec<String>,
    inputs: Vec<(TableFactor, Schema)>,
    join_predicates: Vec<Expr>,
}

fn parse_select_inputs<'a>(
    query: &'a Query,
    view: &View<'_>,
    context: EvalContext<'_>,
) -> Result<Option<ParsedSelect<'a>>> {
    if !view.is_committed_read() {
        return Ok(None);
    }
    let Some(select) = plain_select(query) else {
        return Ok(None);
    };
    let GroupByExpr::Expressions(group_exprs, group_modifiers) = &select.group_by else {
        return Ok(None);
    };
    if !group_modifiers.is_empty() {
        return Ok(None);
    }
    if let Some(order) = &query.order_by
        && (order.interpolate.is_some() || order.exprs.iter().any(|item| item.with_fill.is_some()))
    {
        return Ok(None);
    }
    let limit = query
        .limit
        .as_ref()
        .map(|expr| crate::expr::row_count(expr, context, "LIMIT"))
        .transpose()?
        .map(usize::try_from)
        .transpose()
        .map_err(|_| crate::types::bad("LIMIT out of range"))?;
    let offset = query
        .offset
        .as_ref()
        .map(|off| crate::expr::row_count(&off.value, context, "OFFSET"))
        .transpose()?
        .map(usize::try_from)
        .transpose()
        .map_err(|_| crate::types::bad("OFFSET out of range"))?
        .unwrap_or(0);
    if (limit.is_some() || offset > 0) && query.order_by.is_none() {
        return Ok(None);
    }

    let mut sources = Vec::new();
    let mut join_predicates = Vec::new();
    if flatten_from(&select.from, &mut sources, &mut join_predicates).is_none() {
        return Ok(None);
    }

    let mut names = Vec::with_capacity(sources.len());
    let mut inputs = Vec::with_capacity(sources.len());
    for factor in &sources {
        let TableFactor::Table { name, .. } = factor else {
            return Ok(None);
        };
        let table = crate::schema::table_name(name, context.database)?;
        let database = table.split_once('.').map_or(context.database, |(db, _)| db);
        if view.temporary(&table)?.is_some()
            || view.virtual_system_table(&table)?.is_some()
            || crate::views::definition(view, &table)?.is_some()
            || view.subscription(context.tenant, database)?.is_some()
        {
            return Ok(None);
        }
        let Some((_, schema)) = view.column_table(&table)? else {
            return Ok(None);
        };
        names.push(table);
        inputs.push((factor.clone(), schema));
    }

    Ok(Some(ParsedSelect {
        select,
        group_exprs,
        limit,
        offset,
        names,
        inputs,
        join_predicates,
    }))
}

struct BoundClauses {
    all_exprs: Vec<Expr>,
    predicate_count: usize,
    select_range: std::ops::Range<usize>,
    group_range: std::ops::Range<usize>,
    order_range: std::ops::Range<usize>,
    order_specs: Vec<(bool, Option<bool>)>,
    ranges: Vec<std::ops::Range<usize>>,
    global_info: Vec<(usize, usize, Kind)>,
}

fn bind_select_clauses(query: &Query, parsed: &ParsedSelect<'_>) -> Option<BoundClauses> {
    let select = parsed.select;
    let mut select_exprs = Vec::with_capacity(select.projection.len());
    let mut select_aliases: Vec<Option<String>> = Vec::with_capacity(select.projection.len());
    for item in &select.projection {
        match item {
            SelectItem::UnnamedExpr(e) => {
                select_exprs.push(e.clone());
                select_aliases.push(match crate::bind::unparenthesized(e) {
                    Expr::Identifier(id) => Some(id.value.clone()),
                    Expr::CompoundIdentifier(parts) => parts.last().map(|id| id.value.clone()),
                    _ => None,
                });
            }
            SelectItem::ExprWithAlias { expr, alias } => {
                select_exprs.push(expr.clone());
                select_aliases.push(Some(alias.value.clone()));
            }
            _ => return None,
        }
    }

    let mut all_exprs = Vec::new();
    if let Some(selection) = &select.selection {
        split_conjuncts(selection, &mut all_exprs);
    }
    for predicate in &parsed.join_predicates {
        split_conjuncts(predicate, &mut all_exprs);
    }
    let predicate_count = all_exprs.len();
    let select_start = all_exprs.len();
    all_exprs.extend(select_exprs.iter().cloned());
    let select_end = all_exprs.len();

    let is_input_col = |name: &str| {
        parsed
            .inputs
            .iter()
            .any(|(_, schema)| crate::schema::field_index(schema, name).is_ok())
    };
    let resolve_alias = |expr: &Expr| -> Option<Expr> {
        let Expr::Identifier(id) = crate::bind::unparenthesized(expr) else {
            return None;
        };
        if id.value.starts_with("__mors_join_") || is_input_col(&id.value) {
            return None;
        }
        let mut matches = select_aliases.iter().enumerate().filter_map(|(i, alias)| {
            alias
                .as_ref()
                .filter(|a| crate::schema::name_eq(a, &id.value))
                .map(|_| select_exprs[i].clone())
        });
        let first = matches.next()?;
        matches.next().is_none().then_some(first)
    };

    let group_start = all_exprs.len();
    for g_expr in parsed.group_exprs {
        all_exprs.push(resolve_alias(g_expr).unwrap_or_else(|| g_expr.clone()));
    }
    let group_end = all_exprs.len();

    let order_start = all_exprs.len();
    let order_specs: Vec<(bool, Option<bool>)> = query
        .order_by
        .as_ref()
        .map(|order| {
            for item in &order.exprs {
                let ordinal = match crate::bind::unparenthesized(&item.expr) {
                    Expr::Value(Value::Number(digits, false)) => digits
                        .parse::<usize>()
                        .ok()
                        .filter(|&o| o >= 1 && o <= select_exprs.len())
                        .map(|o| select_exprs[o - 1].clone()),
                    _ => None,
                };
                let expr = ordinal
                    .or_else(|| resolve_alias(&item.expr))
                    .unwrap_or_else(|| item.expr.clone());
                all_exprs.push(expr);
            }
            order
                .exprs
                .iter()
                .map(|item| (item.asc != Some(false), item.nulls_first))
                .collect()
        })
        .unwrap_or_default();
    let order_end = all_exprs.len();

    let ranges = crate::join::bind_inner_slots(&parsed.inputs, &mut all_exprs).ok()?;
    let mut global_info: Vec<(usize, usize, Kind)> = Vec::new();
    for (table_idx, ((_, schema), range)) in parsed.inputs.iter().zip(&ranges).enumerate() {
        debug_assert_eq!(range.start, global_info.len());
        for (col_idx, field) in schema.fields.iter().enumerate() {
            global_info.push((table_idx, col_idx, field.kind.clone()));
        }
    }

    Some(BoundClauses {
        all_exprs,
        predicate_count,
        select_range: select_start..select_end,
        group_range: group_start..group_end,
        order_range: order_start..order_end,
        order_specs,
        ranges,
        global_info,
    })
}

struct PredicatePlan {
    leaf_predicates: Vec<Vec<Expr>>,
    join_edges: Vec<JoinEdge>,
    residuals: Vec<(u16, Expr, BTreeSet<usize>)>,
}

fn classify_predicates(
    predicates: &[Expr],
    table_count: usize,
    global_info: &[(usize, usize, Kind)],
) -> Option<PredicatePlan> {
    let mut leaf_predicates: Vec<Vec<Expr>> = vec![Vec::new(); table_count];
    let mut join_edges: Vec<JoinEdge> = Vec::new();
    let mut residuals: Vec<(u16, Expr, BTreeSet<usize>)> = Vec::new();

    for expr in predicates {
        let mut slots = BTreeSet::new();
        if !collect_slots(expr, &mut slots) {
            return None;
        }
        let mut mask = 0u16;
        for &slot in &slots {
            let &(t, _, ref kind) = global_info.get(slot)?;
            if !supported_column_kind(kind) {
                return None;
            }
            mask |= 1u16 << t;
        }
        if mask.count_ones() == 0 {
            residuals.push((1, expr.clone(), slots));
        } else if mask.count_ones() == 1 {
            leaf_predicates[mask.trailing_zeros() as usize].push(expr.clone());
        } else {
            if let Expr::BinaryOp {
                left,
                op: BinaryOperator::Eq,
                right,
            } = crate::bind::unparenthesized(expr)
                && let (Some(lg), Some(rg)) = (slot_index(left), slot_index(right))
            {
                let (lt, lcol, lkind) = &global_info[lg];
                let (rt, rcol, rkind) = &global_info[rg];
                if lt != rt
                    && lkind.is_integer()
                    && rkind.is_integer()
                    && ComparisonKey::bind(lkind, rkind).is_some()
                {
                    join_edges.push(JoinEdge {
                        left_table: *lt,
                        left_col: *lcol,
                        left_global: lg,
                        right_table: *rt,
                        right_col: *rcol,
                        right_global: rg,
                    });
                    continue;
                }
            }
            residuals.push((mask, expr.clone(), slots));
        }
    }

    Some(PredicatePlan {
        leaf_predicates,
        join_edges,
        residuals,
    })
}

struct JoinOrderPlan {
    order: Vec<usize>,
    est_rows: Vec<u64>,
    selectivities: Vec<f64>,
}

struct LeafNode {
    op: PhysicalOp,
    globals: Vec<usize>,
    filtered_rows: f64,
}

fn plan_join_order(
    parsed: &ParsedSelect<'_>,
    preds: &PredicatePlan,
    view: &View<'_>,
    cancel: &AtomicBool,
) -> Result<Option<JoinOrderPlan>> {
    let table_count = parsed.inputs.len();
    let mut est_rows = Vec::with_capacity(table_count);
    let mut selectivities = vec![1.0f64; table_count];
    for (t, list) in preds.leaf_predicates.iter().enumerate() {
        for pred in list {
            selectivities[t] = planner::and_selectivity(selectivities[t], leaf_selectivity(pred));
        }
        let rows = view
            .join_cold_rows_hint(&parsed.names[t], cancel)?
            .unwrap_or(1024)
            .max(1);
        est_rows.push(rows);
    }

    if table_count == 1 {
        return Ok(Some(JoinOrderPlan {
            order: vec![0],
            est_rows,
            selectivities,
        }));
    }
    let mut adj = vec![0u16; table_count];
    for edge in &preds.join_edges {
        adj[edge.left_table] |= 1 << edge.right_table;
        adj[edge.right_table] |= 1 << edge.left_table;
    }
    let mut visited = 1u16;
    let mut stack = vec![0usize];
    while let Some(node) = stack.pop() {
        let neighbors = adj[node] & !visited;
        for next in 0..table_count {
            if neighbors & (1 << next) != 0 {
                visited |= 1 << next;
                stack.push(next);
            }
        }
    }
    if visited.count_ones() as usize != table_count {
        return Ok(None);
    }
    let estimates: Vec<planner::Estimate> = est_rows
        .iter()
        .zip(&selectivities)
        .map(|(&rows, &selectivity)| planner::Estimate { rows, selectivity })
        .collect();
    let graph: Vec<planner::Edge> = preds
        .join_edges
        .iter()
        .map(|edge| {
            let lu = parsed.inputs[edge.left_table].1.primary == [edge.left_col];
            let ru = parsed.inputs[edge.right_table].1.primary == [edge.right_col];
            let domain = match (lu, ru) {
                (true, true) => est_rows[edge.left_table].max(est_rows[edge.right_table]),
                (true, false) => est_rows[edge.left_table],
                (false, true) => est_rows[edge.right_table],
                (false, false) => 1,
            };
            planner::Edge {
                left: edge.left_table,
                right: edge.right_table,
                selectivity: 1.0 / domain.max(1) as f64,
            }
        })
        .collect();
    Ok(Some(JoinOrderPlan {
        order: planner::order(&estimates, &graph),
        est_rows,
        selectivities,
    }))
}

#[allow(clippy::too_many_arguments)]
fn build_leaf_node(
    parsed: &ParsedSelect<'_>,
    clauses: &BoundClauses,
    leaf_predicates: &[Expr],
    all_needed: &BTreeSet<usize>,
    join_key_globals: &BTreeSet<usize>,
    table_idx: usize,
    filtered_rows: f64,
    context: EvalContext<'_>,
) -> Result<Option<LeafNode>> {
    let table = &parsed.names[table_idx];
    let schema = &parsed.inputs[table_idx].1;
    let range = clauses.ranges[table_idx].clone();
    let global_info = &clauses.global_info;
    let mut pushdown_exprs = Vec::new();
    let mut residual_leaf_exprs = Vec::new();
    let mut prune_ops: Vec<(usize, PruneOp)> = Vec::new();
    for pred in leaf_predicates {
        if let Some(local) = remap_expr_to_local(pred, range.start, schema) {
            prune_ops.extend(crate::expr::CompiledFilter::column_prune_expr(
                &local, schema, context,
            ));
            if ParallelPredicate::new(&local, schema, context).is_some() {
                pushdown_exprs.push(local);
            } else {
                residual_leaf_exprs.push(pred.clone());
            }
        } else {
            residual_leaf_exprs.push(pred.clone());
        }
    }
    let parallel_predicate = if let Some(combined) = combine_conjuncts(pushdown_exprs) {
        Some(
            ParallelPredicate::new(&combined, schema, context)
                .ok_or_else(|| crate::types::bad("leaf predicate vanished"))?,
        )
    } else {
        None
    };

    let mut leaf_output_globals: Vec<usize> = all_needed
        .iter()
        .copied()
        .filter(|g| range.contains(g))
        .collect();
    let mut filter_slots = BTreeSet::new();
    for expr in &residual_leaf_exprs {
        collect_slots(expr, &mut filter_slots);
    }
    for g in filter_slots {
        if !leaf_output_globals.contains(&g) {
            leaf_output_globals.push(g);
        }
    }
    if leaf_output_globals.is_empty() {
        // Ensure at least one column (e.g. for COUNT(*)) is decoded per row.
        leaf_output_globals.push(range.start);
    }

    let mut early_bits = parallel_predicate
        .as_ref()
        .map_or_else(|| vec![false; schema.fields.len()], |p| p.columns.clone());
    let has_rf_early = leaf_output_globals
        .iter()
        .any(|g| join_key_globals.contains(g));
    let mut late_bits = vec![false; schema.fields.len()];
    let mut has_late = false;
    let mut output_sources = Vec::with_capacity(leaf_output_globals.len());

    let use_split = parallel_predicate.is_some() || has_rf_early;
    for &g in &leaf_output_globals {
        let local = g - range.start;
        let is_early_col = early_bits[local] || join_key_globals.contains(&g);
        if use_split && !is_early_col {
            late_bits[local] = true;
            has_late = true;
            output_sources.push((true, local));
        } else {
            early_bits[local] = true;
            output_sources.push((false, local));
        }
    }

    let early = ColumnMask::new(early_bits)?;
    let late = if has_late {
        Some(ColumnMask::new(late_bits)?)
    } else {
        None
    };
    let mut node = PhysicalOp::ColumnScan(Box::new(ScanOp {
        scan_id: table_idx,
        table: table.to_string(),
        early,
        late,
        predicate: parallel_predicate,
        prune: prune_ops,
        output_sources,
    }));

    if let Some(combined) = combine_conjuncts(residual_leaf_exprs) {
        let slot_map = slot_lookup_map(&leaf_output_globals, global_info);
        let Some(pred) = compile_bound_predicate(&combined, &|g| slot_map.get(&g).cloned()) else {
            return Ok(None);
        };
        node = PhysicalOp::Filter(FilterOp {
            input: Box::new(node),
            predicate: pred,
        });
    }
    Ok(Some(LeafNode {
        op: node,
        globals: leaf_output_globals,
        filtered_rows,
    }))
}

#[allow(clippy::too_many_arguments)]
fn assemble_join_pipeline(
    inputs: &[(TableFactor, Schema)],
    est_rows: &[u64],
    order: &[usize],
    leaf_nodes: &mut [Option<LeafNode>],
    join_edges: &[JoinEdge],
    residuals: &[(u16, Expr, BTreeSet<usize>)],
    top_slots: &BTreeSet<usize>,
    global_info: &[(usize, usize, Kind)],
) -> Result<Option<(PhysicalOp, Vec<usize>)>> {
    let first = order[0];
    let LeafNode {
        op: mut current_op,
        globals: mut current_globals,
        filtered_rows: mut current_rows,
    } = leaf_nodes[first].take().unwrap();
    let mut current_mask = 1u16 << first;
    let mut residual_placed = vec![false; residuals.len()];

    for (idx, (mask, expr, _)) in residuals.iter().enumerate() {
        if (*mask & !current_mask) == 0 {
            let slot_map = slot_lookup_map(&current_globals, global_info);
            let Some(pred) = compile_bound_predicate(expr, &|g| slot_map.get(&g).cloned()) else {
                return Ok(None);
            };
            current_op = PhysicalOp::Filter(FilterOp {
                input: Box::new(current_op),
                predicate: pred,
            });
            residual_placed[idx] = true;
        }
    }

    for (step, &next_table) in order.iter().enumerate().skip(1) {
        let LeafNode {
            op: next_op,
            globals: next_globals,
            filtered_rows: next_rows,
        } = leaf_nodes[next_table].take().unwrap();
        let next_mask = 1u16 << next_table;
        let step_edges: Vec<&JoinEdge> = join_edges
            .iter()
            .filter(|edge| {
                let em = (1u16 << edge.left_table) | (1u16 << edge.right_table);
                (em & current_mask) != 0 && (em & next_mask) != 0
            })
            .collect();
        if step_edges.is_empty() {
            return Ok(None);
        }

        let build_next = next_rows <= current_rows;
        let (build_op, build_globals, probe_op, probe_globals) = if build_next {
            (next_op, next_globals, current_op, current_globals)
        } else {
            (current_op, current_globals, next_op, next_globals)
        };

        let mut key_parts = Vec::with_capacity(step_edges.len());
        let mut runtime_targets = Vec::with_capacity(step_edges.len());
        for edge in &step_edges {
            let (next_g, cur_g) = if edge.left_table == next_table {
                (edge.left_global, edge.right_global)
            } else {
                (edge.right_global, edge.left_global)
            };
            let (build_g, probe_g) = if build_next {
                (next_g, cur_g)
            } else {
                (cur_g, next_g)
            };
            let Some(b_pos) = build_globals.iter().position(|&g| g == build_g) else {
                return Ok(None);
            };
            let Some(p_pos) = probe_globals.iter().position(|&g| g == probe_g) else {
                return Ok(None);
            };
            let (probe_table, probe_col, probe_kind) = &global_info[probe_g];
            runtime_targets.push(Some(RuntimeTarget {
                scan_id: *probe_table,
                column: *probe_col,
                kind: probe_kind.clone(),
            }));
            key_parts.push((
                SlotId(b_pos as u16),
                global_info[build_g].2.clone(),
                SlotId(p_pos as u16),
                global_info[probe_g].2.clone(),
            ));
        }
        let layout = KeyLayout::bind(&key_parts)?;

        let combined_mask = current_mask | next_mask;
        let mut step_residuals = Vec::new();
        let mut step_residual_slots = BTreeSet::new();
        for (idx, (mask, expr, slots)) in residuals.iter().enumerate() {
            if !residual_placed[idx] && (*mask & !combined_mask) == 0 {
                step_residuals.push(expr.clone());
                step_residual_slots.extend(slots.iter().copied());
                residual_placed[idx] = true;
            }
        }

        let mut keep = top_slots.clone();
        keep.extend(step_residual_slots);
        for &later_table in &order[step + 1..] {
            let later_mask = 1u16 << later_table;
            for edge in join_edges {
                let em = (1u16 << edge.left_table) | (1u16 << edge.right_table);
                if (em & later_mask) != 0 {
                    keep.insert(edge.left_global);
                    keep.insert(edge.right_global);
                }
            }
        }
        for (idx, (_, _, slots)) in residuals.iter().enumerate() {
            if !residual_placed[idx] {
                keep.extend(slots.iter().copied());
            }
        }

        let mut build_projected = Vec::new();
        let mut new_globals = Vec::new();
        let mut output_sources = Vec::new();
        let mut output_kinds = Vec::new();
        for (i, &g) in probe_globals.iter().enumerate() {
            if keep.contains(&g) {
                new_globals.push(g);
                output_sources.push(JoinOutputSlot::Probe(i));
                output_kinds.push(global_info[g].2.clone());
            }
        }
        for (i, &g) in build_globals.iter().enumerate() {
            if keep.contains(&g) && !new_globals.contains(&g) {
                let payload_idx = build_projected.len();
                build_projected.push(SlotId(i as u16));
                new_globals.push(g);
                output_sources.push(JoinOutputSlot::Build(payload_idx));
                output_kinds.push(global_info[g].2.clone());
            }
        }
        if new_globals.is_empty() {
            new_globals.push(probe_globals[0]);
            output_sources.push(JoinOutputSlot::Probe(0));
            output_kinds.push(global_info[probe_globals[0]].2.clone());
        }

        let residual = if let Some(combined) = combine_conjuncts(step_residuals) {
            let slot_map = slot_lookup_map(&new_globals, global_info);
            let Some(pred) = compile_bound_predicate(&combined, &|g| slot_map.get(&g).cloned())
            else {
                return Ok(None);
            };
            Some(pred)
        } else {
            None
        };

        let probe_schema = super::schema(
            probe_globals
                .iter()
                .map(|&g| global_info[g].2.clone())
                .collect(),
        );
        let output_schema = super::schema(output_kinds);
        current_op = PhysicalOp::HashJoin(Box::new(HashJoinOp {
            build: Box::new(build_op),
            probe: Box::new(probe_op),
            layout,
            build_projected,
            probe_schema,
            output_sources,
            output_schema,
            residual,
            runtime_targets,
        }));
        current_globals = new_globals;
        current_mask = combined_mask;
        let mut join_sel = None::<f64>;
        for edge in &step_edges {
            let lu = inputs[edge.left_table].1.primary == [edge.left_col];
            let ru = inputs[edge.right_table].1.primary == [edge.right_col];
            let domain = match (lu, ru) {
                (true, true) => est_rows[edge.left_table].max(est_rows[edge.right_table]),
                (true, false) => est_rows[edge.left_table],
                (false, true) => est_rows[edge.right_table],
                (false, false) => continue,
            };
            let sel = 1.0 / domain.max(1) as f64;
            join_sel = Some(join_sel.map_or(sel, |prev| prev.min(sel)));
        }
        current_rows = match join_sel {
            Some(sel) => (current_rows * next_rows * sel).max(1.0),
            None => (current_rows * next_rows * 0.1)
                .min(current_rows.max(next_rows) * 4.0)
                .max(1.0),
        };
    }

    Ok(Some((current_op, current_globals)))
}

fn build_output_pipeline(
    input_op: PhysicalOp,
    base_slots: &HashMap<usize, (SlotId, Kind)>,
    clauses: &BoundClauses,
    has_group_by: bool,
    limit: Option<usize>,
    offset: usize,
) -> Option<PhysicalPlan> {
    let select_ast = &clauses.all_exprs[clauses.select_range.clone()];
    let group_ast = &clauses.all_exprs[clauses.group_range.clone()];
    let has_aggregates = has_group_by || select_ast.iter().any(contains_aggregate);

    let (mut root_op, post_kinds) = if has_aggregates {
        let mut bound_groups = Vec::with_capacity(group_ast.len());
        let mut group_kinds = Vec::with_capacity(group_ast.len());
        for g_expr in group_ast {
            let bound = compile_bound_expr(g_expr, &|g| base_slots.get(&g).cloned(), None)?;
            group_kinds.push(bound.kind().clone());
            bound_groups.push(bound);
        }

        let mut agg_specs = Vec::new();
        let mut agg_kinds = Vec::new();
        let mut select_post_exprs = Vec::with_capacity(select_ast.len());
        let mut select_post_kinds = Vec::with_capacity(select_ast.len());

        for s_expr in select_ast {
            let normalized = crate::bind::unparenthesized(s_expr);
            let (bound, kind) = if let Some(pos) = group_ast
                .iter()
                .position(|g| crate::bind::unparenthesized(g) == normalized)
            {
                let kind = group_kinds[pos].clone();
                (
                    BoundExpr::Slot {
                        slot: SlotId(pos as u16),
                        kind: kind.clone(),
                    },
                    kind,
                )
            } else if contains_aggregate(s_expr) {
                let (spec, kind) = parse_aggregate(s_expr, &|g| base_slots.get(&g).cloned())?;
                let slot = SlotId((group_kinds.len() + agg_specs.len()) as u16);
                agg_specs.push(spec);
                agg_kinds.push(kind.clone());
                (
                    BoundExpr::Slot {
                        slot,
                        kind: kind.clone(),
                    },
                    kind,
                )
            } else {
                let scalar = literal_scalar(s_expr, None)?;
                let kind = scalar.kind().clone();
                (BoundExpr::Const(scalar), kind)
            };
            select_post_exprs.push(bound);
            select_post_kinds.push(kind);
        }

        let mut agg_out_kinds = group_kinds;
        agg_out_kinds.extend(agg_kinds);
        let agg_op = PhysicalOp::HashAggregate(HashAggregateOp {
            input: Box::new(input_op),
            group_by: bound_groups,
            aggregates: agg_specs,
            output_schema: super::schema(agg_out_kinds),
        });
        let proj_op = PhysicalOp::Project(ProjectOp {
            input: Box::new(agg_op),
            exprs: select_post_exprs,
            output_schema: super::schema(select_post_kinds.clone()),
        });
        (proj_op, select_post_kinds)
    } else {
        let mut proj_exprs = Vec::with_capacity(select_ast.len());
        let mut proj_kinds = Vec::with_capacity(select_ast.len());
        for s_expr in select_ast {
            let bound = compile_bound_expr(s_expr, &|g| base_slots.get(&g).cloned(), None)?;
            proj_kinds.push(bound.kind().clone());
            proj_exprs.push(bound);
        }
        let proj_op = PhysicalOp::Project(ProjectOp {
            input: Box::new(input_op),
            exprs: proj_exprs,
            output_schema: super::schema(proj_kinds.clone()),
        });
        (proj_op, proj_kinds)
    };

    if !clauses.order_specs.is_empty() {
        let mut sort_keys = Vec::with_capacity(clauses.order_specs.len());
        for (o_expr, &(asc, nulls_first)) in clauses.all_exprs[clauses.order_range.clone()]
            .iter()
            .zip(&clauses.order_specs)
        {
            let normalized = crate::bind::unparenthesized(o_expr);
            let pos = select_ast
                .iter()
                .position(|s| crate::bind::unparenthesized(s) == normalized)?;
            let direction = SortDirection {
                ascending: asc,
                nulls_first: nulls_first.unwrap_or(asc),
            };
            sort_keys.push((
                BoundExpr::Slot {
                    slot: SlotId(pos as u16),
                    kind: post_kinds[pos].clone(),
                },
                direction,
            ));
        }
        root_op = PhysicalOp::Sort(SortOp {
            input: Box::new(root_op),
            keys: sort_keys,
            limit,
            offset,
            output_schema: super::schema(post_kinds),
        });
    }

    Some(PhysicalPlan {
        root: root_op,
        output_width: select_ast.len(),
    })
}

pub(super) fn compile_select(
    query: &Query,
    view: &View<'_>,
    context: EvalContext<'_>,
    cancel: &AtomicBool,
) -> Result<Option<PhysicalPlan>> {
    let Some(parsed) = parse_select_inputs(query, view, context)? else {
        return Ok(None);
    };
    let Some(clauses) = bind_select_clauses(query, &parsed) else {
        return Ok(None);
    };
    let Some(preds) = classify_predicates(
        &clauses.all_exprs[..clauses.predicate_count],
        parsed.inputs.len(),
        &clauses.global_info,
    ) else {
        return Ok(None);
    };
    let Some(join_plan) = plan_join_order(&parsed, &preds, view, cancel)? else {
        return Ok(None);
    };

    let mut top_slots = BTreeSet::new();
    for range in [
        clauses.select_range.clone(),
        clauses.group_range.clone(),
        clauses.order_range.clone(),
    ] {
        for expr in &clauses.all_exprs[range] {
            if !collect_slots(expr, &mut top_slots) {
                return Ok(None);
            }
        }
    }

    let mut all_needed = top_slots.clone();
    let mut join_key_globals = BTreeSet::new();
    for edge in &preds.join_edges {
        all_needed.insert(edge.left_global);
        all_needed.insert(edge.right_global);
        join_key_globals.insert(edge.left_global);
        join_key_globals.insert(edge.right_global);
    }
    for (_, _, slots) in &preds.residuals {
        all_needed.extend(slots.iter().copied());
    }
    if all_needed
        .iter()
        .any(|&slot| !supported_column_kind(&clauses.global_info[slot].2))
    {
        return Ok(None);
    }

    let mut leaf_nodes: Vec<Option<LeafNode>> = Vec::with_capacity(parsed.inputs.len());
    for t in 0..parsed.inputs.len() {
        let filtered_rows = (join_plan.est_rows[t] as f64 * join_plan.selectivities[t]).max(1.0);
        let Some(leaf) = build_leaf_node(
            &parsed,
            &clauses,
            &preds.leaf_predicates[t],
            &all_needed,
            &join_key_globals,
            t,
            filtered_rows,
            context,
        )?
        else {
            return Ok(None);
        };
        leaf_nodes.push(Some(leaf));
    }

    let Some((current_op, current_globals)) = assemble_join_pipeline(
        &parsed.inputs,
        &join_plan.est_rows,
        &join_plan.order,
        &mut leaf_nodes,
        &preds.join_edges,
        &preds.residuals,
        &top_slots,
        &clauses.global_info,
    )?
    else {
        return Ok(None);
    };
    let base_slots = slot_lookup_map(&current_globals, &clauses.global_info);
    Ok(build_output_pipeline(
        current_op,
        &base_slots,
        &clauses,
        !parsed.group_exprs.is_empty(),
        parsed.limit,
        parsed.offset,
    ))
}

#[cfg(test)]
mod tests {
    use crate::engine::Engine;
    use crate::execute::route::{LAST_ROUTE, Mode, TEST_MODE};
    use crate::types::Cell;

    fn exec(session: &mut crate::engine::Session, sql: &str) -> crate::types::Reply {
        session
            .execute(sql, &[], false)
            .unwrap_or_else(|err| panic!("{sql}: {} ({})", err.message, err.code))
    }

    fn assert_parity(session: &mut crate::engine::Session, sql: &str, expect_vector: bool) {
        TEST_MODE.set(Some(Mode::Legacy));
        LAST_ROUTE.set(None);
        let legacy = exec(session, sql);

        TEST_MODE.set(Some(Mode::Auto));
        LAST_ROUTE.set(None);
        let auto = exec(session, sql);
        assert_eq!(
            auto.columns
                .iter()
                .map(|c| (&c.name, &c.kind))
                .collect::<Vec<_>>(),
            legacy
                .columns
                .iter()
                .map(|c| (&c.name, &c.kind))
                .collect::<Vec<_>>(),
            "column metadata mismatch for: {sql}"
        );
        assert_eq!(auto.rows, legacy.rows, "row mismatch for: {sql}");
        if expect_vector {
            assert_eq!(
                LAST_ROUTE.get(),
                Some(Mode::Vector),
                "expected vector route for: {sql}"
            );
        } else {
            assert_ne!(
                LAST_ROUTE.get(),
                Some(Mode::Vector),
                "expected legacy fallback for: {sql}"
            );
        }
        TEST_MODE.set(None);
    }

    #[test]
    fn w4_p2_general_physical_plan_multi_join_agg_sort_matches_legacy() {
        struct ParentBudgetGuard;
        impl Drop for ParentBudgetGuard {
            fn drop(&mut self) {
                super::super::route::TEST_PARENT_BUDGET.with(|slot| *slot.borrow_mut() = None);
            }
        }
        let parent_budget = crate::batch::lease::Budget::new(128 * 1024 * 1024);
        super::super::route::TEST_PARENT_BUDGET
            .with(|slot| *slot.borrow_mut() = Some(parent_budget.clone()));
        let _budget_guard = ParentBudgetGuard;

        let path = std::env::temp_dir().join(format!(
            "mors-w4-p2-general-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        let _ = std::fs::remove_dir_all(&path);
        let engine = Engine::open_column_candidate(&path).unwrap();
        engine.stop_column_maintenance_for_test();
        let mut session = engine.session();

        for stmt in [
            "CREATE TABLE grp (id INT PRIMARY KEY, label VARCHAR(24), tag VARCHAR(24))",
            "CREATE TABLE mid (id INT PRIMARY KEY, grp_id INT, code BIGINT)",
            "CREATE TABLE leaf (k1 INT, k2 INT, mid_id INT, price DECIMAL(10,2), disc DECIMAL(4,2), dt DATE, flag VARCHAR(4), qty INT, PRIMARY KEY(k1, k2))",
            "INSERT INTO grp VALUES (1,'alpha','warm-red'),(2,'beta','cool-blue'),(3,NULL,'warm-gold')",
            "INSERT INTO mid VALUES (10,1,100),(20,2,200),(30,1,300),(40,3,400),(50,NULL,500)",
            "INSERT INTO leaf VALUES \
             (1,1,10,10.00,0.10,'2024-03-01','A',2),\
             (1,2,10,20.00,0.00,'2024-07-15','A',3),\
             (2,1,20,30.00,0.20,'2025-01-10','B',5),\
             (2,2,30,15.50,0.10,'2025-05-01','A',NULL),\
             (3,1,40,NULL,0.05,'2024-11-20','C',4),\
             (3,2,NULL,99.00,0.00,'2024-01-01','A',1)",
        ] {
            exec(&mut session, stmt);
        }
        // Seal into cold blocks, then apply hot overlay rows to exercise mixed cold+hot scan.
        {
            use crate::kv::ReadableDatabase;
            use crate::storage::{
                View,
                column_layout::{SealBudget, try_auto_seal_table},
                column_mvcc::CommitOutcome,
            };
            let db = engine.test_db();
            for table_name in ["default.leaf", "default.mid"] {
                let snapshot = db.begin_read().unwrap();
                let view = View::Read(&snapshot, 0, None);
                let access = view.column_access();
                let schema = view.schema(table_name).unwrap();
                drop(access);
                drop(snapshot);
                assert!(matches!(
                    try_auto_seal_table(
                        db,
                        0,
                        schema.id.unwrap(),
                        &schema.primary,
                        1,
                        16 * 1024 * 1024,
                        SealBudget {
                            max_rows: 1,
                            max_bytes: 16 * 1024 * 1024,
                            max_blocks: 128,
                        },
                    )
                    .unwrap(),
                    Some(CommitOutcome::Committed(_))
                ));
            }
        }
        exec(
            &mut session,
            "INSERT INTO leaf VALUES (4,1,30,40.00,0.25,'2024-08-08','B',6)",
        );
        exec(
            &mut session,
            "UPDATE leaf SET qty = 7 WHERE k1 = 1 AND k2 = 1",
        );

        // 1. Multi-table INNER JOIN + DP join order + column pruning + LIKE + arithmetic + GROUP BY + ORDER BY + LIMIT
        assert_parity(
            &mut session,
            "SELECT g.label, EXTRACT(YEAR FROM l.dt) AS yr, COUNT(*) AS cnt, COUNT(l.price) AS pcnt, \
             SUM(l.price * (1 - l.disc)) AS net, MIN(l.qty) AS mn, MAX(l.qty) AS mx \
             FROM leaf l \
             INNER JOIN mid m ON l.mid_id = m.id \
             INNER JOIN grp g ON m.grp_id = g.id \
             WHERE g.tag LIKE '%warm%' AND l.dt >= DATE '2024-01-01' \
             GROUP BY g.label, yr \
             ORDER BY yr DESC, g.label ASC LIMIT 10",
            true,
        );

        // 2. Comma join syntax + post-join DECIMAL residual + ordinal ORDER BY + OFFSET/LIMIT
        assert_parity(
            &mut session,
            "SELECT g.id, SUM(l.qty) AS total_qty, SUM(l.price + l.disc) AS sum_pd \
             FROM grp g, mid m, leaf l \
             WHERE g.id = m.grp_id AND m.id = l.mid_id AND m.code > 100 AND (l.price + l.disc) > 10.00 \
             GROUP BY g.id \
             ORDER BY 2 DESC, 1 ASC LIMIT 1 OFFSET 1",
            true,
        );

        // 3. Ungrouped aggregates on multi-table join returning empty set (COUNT(*)=0, others NULL)
        assert_parity(
            &mut session,
            "SELECT COUNT(*), COUNT(l.price), SUM(l.price), MIN(l.dt), MAX(l.flag) \
             FROM leaf l INNER JOIN mid m ON l.mid_id = m.id \
             WHERE m.code > 99999",
            true,
        );

        // 4. Grouped aggregates returning empty set (0 rows)
        assert_parity(
            &mut session,
            "SELECT l.flag, COUNT(*) FROM leaf l WHERE l.k1 < 0 GROUP BY l.flag",
            true,
        );

        // 5. Single-table GROUP BY with NULL group keys and multi-column aggregates
        assert_parity(
            &mut session,
            "SELECT flag, COUNT(*), COUNT(price), SUM(price * (1 - disc)), MIN(dt), MAX(qty) \
             FROM leaf GROUP BY flag ORDER BY flag ASC",
            true,
        );

        // 6. Single-table scan + filter + projection + ORDER BY + LIMIT without aggregates
        assert_parity(
            &mut session,
            "SELECT k1, k2, price - disc AS adj, dt FROM leaf WHERE price IS NOT NULL ORDER BY adj DESC, k1 ASC, k2 ASC LIMIT 4 OFFSET 1",
            true,
        );

        // 7. Unsupported shapes (LEFT JOIN, DISTINCT) cleanly fall back to Legacy in Auto mode
        assert_parity(
            &mut session,
            "SELECT l.k1, m.code FROM leaf l LEFT JOIN mid m ON l.mid_id = m.id ORDER BY l.k1, l.k2",
            false,
        );
        assert_parity(
            &mut session,
            "SELECT DISTINCT flag FROM leaf ORDER BY flag",
            false,
        );

        // 8. Composite integer equi-join + NULL join keys excluded
        exec(
            &mut session,
            "CREATE TABLE comp (a INT, b INT, note VARCHAR(16))",
        );
        exec(
            &mut session,
            "INSERT INTO comp VALUES (1,1,'hit1'),(1,2,'hit2'),(4,1,'hit4'),(NULL,1,'null')",
        );
        assert_parity(
            &mut session,
            "SELECT c.note, l.qty FROM comp c INNER JOIN leaf l ON c.a = l.k1 AND c.b = l.k2 ORDER BY c.note",
            true,
        );
        assert_eq!(
            exec(
                &mut session,
                "SELECT c.note FROM comp c INNER JOIN leaf l ON c.a = l.k1 AND c.b = l.k2 ORDER BY c.note"
            )
            .rows,
            vec![
                vec![Cell::Text("hit1".into())],
                vec![Cell::Text("hit2".into())],
                vec![Cell::Text("hit4".into())],
            ]
        );

        assert_eq!(parent_budget.used(), 0);
        drop(_budget_guard);
        drop(session);
        drop(engine);
        let _ = std::fs::remove_dir_all(&path);
    }
}
