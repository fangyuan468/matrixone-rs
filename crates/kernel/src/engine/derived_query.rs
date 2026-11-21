//! Execute non-lateral derived sources in the caller's existing transaction view.
use super::*;
use crate::types::Schema;
use sqlparser::ast::{
    Distinct, Expr, Ident, Query, SelectItem, SetExpr, SetOperator, SetQuantifier,
};

pub(super) fn select(
    session: &Session,
    query: &Query,
    view: &View<'_>,
    context: EvalContext<'_>,
    prepare: bool,
) -> Result<(Reply, Schema)> {
    execute(session, query, view, context, prepare, true, None, 0)
}

/// INSERT SELECT writes into the target transaction; its intermediate rows are
/// not a client result and therefore do not use the client result byte budget.
pub(super) fn select_unbounded(
    session: &Session,
    query: &Query,
    view: &View<'_>,
    context: EvalContext<'_>,
    prepare: bool,
) -> Result<(Reply, Schema)> {
    execute(session, query, view, context, prepare, false, None, 0)
}

fn forward(
    (mut reply, schema): (Reply, Schema),
    sink: Option<&mut crate::query::RowSink<'_>>,
) -> Result<(Reply, Schema)> {
    if let Some(sink) = sink {
        for row in std::mem::take(&mut reply.rows) {
            if !sink(row)? {
                break;
            }
        }
    }
    Ok((reply, schema))
}

fn union_column_expressions(body: &SetExpr, width: usize) -> Vec<Option<&Expr>> {
    let select = match body {
        SetExpr::Select(select) => select,
        SetExpr::Query(query) => {
            return union_column_expressions(query.body.as_ref(), width);
        }
        SetExpr::SetOperation {
            left,
            right,
            op: SetOperator::Union,
            ..
        } => {
            let left = union_column_expressions(left, width);
            let right = union_column_expressions(right, width);
            return left
                .into_iter()
                .zip(right)
                .map(|(left, right)| {
                    let left_null = left.is_some_and(crate::conditional::null_literal);
                    let right_null = right.is_some_and(crate::conditional::null_literal);
                    match (left_null, right_null) {
                        (true, true) | (false, true) => left,
                        (true, false) => right,
                        (false, false) => left.or(right),
                    }
                })
                .collect();
        }
        _ => return vec![None; width],
    };
    let wildcards = select
        .projection
        .iter()
        .filter(|item| matches!(item, SelectItem::Wildcard(_)))
        .count();
    if wildcards > 1 {
        return vec![None; width];
    }
    let direct = select.projection.len() - wildcards;
    let wildcard_width = width.saturating_sub(direct);
    let mut expressions = Vec::with_capacity(width);
    for item in &select.projection {
        match item {
            SelectItem::Wildcard(_) => {
                expressions.extend(std::iter::repeat_n(None, wildcard_width));
            }
            SelectItem::UnnamedExpr(expr) | SelectItem::ExprWithAlias { expr, .. } => {
                expressions.push(Some(expr));
            }
            _ => return vec![None; width],
        }
    }
    if expressions.len() == width {
        expressions
    } else {
        vec![None; width]
    }
}

fn union_decimal_kind(kinds: &[&Kind]) -> Result<Kind> {
    let mut scale = 0usize;
    let mut integral = 0usize;
    for kind in kinds {
        let (width, decimal_scale) = match kind {
            Kind::Decimal(precision, scale) => (precision.saturating_sub(*scale), *scale),
            Kind::Int8 | Kind::Uint8 => (3, 0),
            Kind::Int16 | Kind::Uint16 => (5, 0),
            Kind::Int24 | Kind::Uint24 | Kind::Int32 | Kind::Uint32 => (10, 0),
            Kind::Int => (19, 0),
            Kind::Uint64 => (20, 0),
            _ => unreachable!(),
        };
        integral = integral.max(width);
        scale = scale.max(decimal_scale);
    }
    let precision = integral.checked_add(scale).ok_or_else(|| {
        Error::unsupported("UNION DECIMAL type alignment precision is not implemented")
    })?;
    if precision > 65 {
        return Err(Error::unsupported(
            "UNION DECIMAL type alignment beyond 65 digits is not implemented",
        ));
    }
    Ok(Kind::Decimal(precision, scale))
}

fn union_kind(
    left: &Kind,
    left_expr: Option<&Expr>,
    right: &Kind,
    right_expr: Option<&Expr>,
) -> Result<Kind> {
    if left == right {
        return Ok(left.clone());
    }
    if left_expr.is_some_and(crate::conditional::null_literal) {
        return Ok(right.clone());
    }
    if right_expr.is_some_and(crate::conditional::null_literal) {
        return Ok(left.clone());
    }
    let kinds = [left, right];
    if kinds.iter().any(|kind| kind.is_text())
        && kinds.iter().all(|kind| kind.is_text() || kind.is_number())
    {
        // MO mixedStringNumericToVarchar uses the maximum VARCHAR width.
        return Ok(Kind::Varchar(65535));
    }
    if kinds.iter().all(|kind| kind.is_number()) {
        let decimal = kinds.iter().any(|kind| matches!(kind, Kind::Decimal(..)));
        let floating = kinds
            .iter()
            .any(|kind| matches!(kind, Kind::Float | Kind::Float32));
        if decimal {
            if floating {
                return Err(Error::unsupported(
                    "UNION mixed DECIMAL and floating types are not implemented",
                ));
            }
            return union_decimal_kind(&kinds);
        }
        if kinds.iter().any(|kind| **kind == Kind::Float) {
            return Ok(Kind::Float);
        }
        if kinds.iter().any(|kind| **kind == Kind::Float32) {
            return Ok(Kind::Float32);
        }
    }
    let fallback = Expr::Identifier(Ident::new("union_branch"));
    crate::conditional::validate_function(
        "coalesce",
        &[
            left_expr.unwrap_or(&fallback),
            right_expr.unwrap_or(&fallback),
        ],
        &[left.clone(), right.clone()],
        crate::bind::validate_comparison_operands,
    )
}

fn align_union_rows(
    rows: Vec<crate::types::Row>,
    source: &Schema,
    expressions: &[Option<&Expr>],
    targets: &[Kind],
    context: EvalContext<'_>,
) -> Result<Vec<crate::types::Row>> {
    for ((field, expression), target) in source.fields.iter().zip(expressions).zip(targets) {
        if expression.is_some_and(crate::conditional::null_literal) || field.kind == *target {
            continue;
        }
        if target.is_text() {
            crate::string_cast::validate(&field.kind, target.clone())?;
        } else if matches!(target, Kind::Decimal(..)) {
            crate::decimal::validate_cast(&field.kind, false, target.clone())?;
        } else if target.is_number() {
            crate::numeric_cast::validate(&field.kind, target.clone())?;
        } else {
            return Err(Error::unsupported(
                "UNION branch result conversion is not implemented",
            ));
        }
    }
    rows.into_iter()
        .map(|row| {
            check_cancel(context.cancel)?;
            if row.len() != targets.len() {
                return Err(crate::types::bad(
                    "UNION branch row has a different number of columns",
                ));
            }
            row.into_iter()
                .zip(&source.fields)
                .zip(targets)
                .map(|((value, field), target)| {
                    if value == Cell::Null || field.kind == *target {
                        return Ok(value);
                    }
                    if target.is_text() {
                        crate::string_cast::convert(
                            value,
                            &field.kind,
                            target,
                            context.time_zone,
                            true,
                        )
                    } else if matches!(target, Kind::Decimal(..)) {
                        crate::decimal::cast(value, target)
                    } else if target.is_number() {
                        crate::numeric_cast::cast(value, target)
                    } else {
                        Err(Error::unsupported(
                            "UNION branch result conversion is not implemented",
                        ))
                    }
                })
                .collect()
        })
        .collect()
}

#[allow(clippy::too_many_arguments)]
pub(super) fn execute(
    session: &Session,
    query: &Query,
    view: &View<'_>,
    context: EvalContext<'_>,
    prepare: bool,
    charge_result: bool,
    sink: Option<&mut crate::query::RowSink<'_>>,
    depth: usize,
) -> Result<(Reply, Schema)> {
    check_cancel(&session.cancel)?;
    if let SetExpr::SetOperation {
        left,
        right,
        op: SetOperator::Union,
        set_quantifier,
    } = query.body.as_ref()
    {
        let branch = |body: &SetExpr| crate::sql::bare_query(body.clone());
        let left_query = branch(left);
        let right_query = branch(right);
        // UNION distinct, ordering, and offsets need branch values even when
        // the enclosing EXISTS only tests whether the final rows are empty.
        let branch_context = EvalContext {
            exists_only: false,
            ..context
        };
        let (left, mut schema) = execute(
            session,
            &left_query,
            view,
            branch_context,
            prepare,
            charge_result,
            None,
            depth,
        )?;
        let (right, right_schema) = execute(
            session,
            &right_query,
            view,
            branch_context,
            prepare,
            charge_result,
            None,
            depth,
        )?;
        if schema.fields.len() != right_schema.fields.len() {
            return Err(Error::unsupported(
                "SELECT statements have different number of columns",
            ));
        }
        let left_expressions =
            union_column_expressions(left_query.body.as_ref(), schema.fields.len());
        let right_expressions =
            union_column_expressions(right_query.body.as_ref(), right_schema.fields.len());
        let targets = schema
            .fields
            .iter()
            .zip(&right_schema.fields)
            .zip(left_expressions.iter().zip(&right_expressions))
            .map(|((left, right), (left_expr, right_expr))| {
                union_kind(&left.kind, *left_expr, &right.kind, *right_expr)
            })
            .collect::<Result<Vec<_>>>()?;
        let left_rows = align_union_rows(left.rows, &schema, &left_expressions, &targets, context)?;
        let right_rows = align_union_rows(
            right.rows,
            &right_schema,
            &right_expressions,
            &targets,
            context,
        )?;
        for ((field, right), target) in schema
            .fields
            .iter_mut()
            .zip(right_schema.fields)
            .zip(targets)
        {
            if field.kind != target {
                field.kind = target;
                field.float_display = None;
            }
            field.nullable |= right.nullable;
        }
        let mut rows = left_rows
            .into_iter()
            .map(|row| (String::new(), row))
            .collect::<Vec<_>>();
        rows.extend(right_rows.into_iter().map(|row| (String::new(), row)));
        // This constant only constructs a synthetic wildcard SELECT. No user
        // SQL is reconstructed; the original outer clauses stay as AST nodes.
        let sqlparser::ast::Statement::Query(mut materialized) = crate::sql::parse("SELECT *")?
        else {
            unreachable!()
        };
        materialized.order_by = query.order_by.clone();
        materialized.limit = query.limit.clone();
        materialized.offset = query.offset.clone();
        let SetExpr::Select(select) = materialized.body.as_mut() else {
            unreachable!()
        };
        select.distinct = match set_quantifier {
            SetQuantifier::All => None,
            SetQuantifier::None | SetQuantifier::Distinct => Some(Distinct::Distinct),
            _ => {
                return Err(Error::unsupported(
                    "UNION BY NAME quantifier is not implemented",
                ));
            }
        };
        let scope_columns = crate::relation_bind::scope_columns(&materialized, Some(&schema))?;
        let context = EvalContext {
            scope_columns: Some(&scope_columns),
            ..context
        };
        return crate::query::select_rows_with(
            &materialized,
            Some(schema),
            context,
            &session.cancel,
            prepare,
            false,
            charge_result,
            sink,
            move |_, _, emit, precheck| {
                precheck(&rows)?;
                for row in rows {
                    if !emit(row)? {
                        break;
                    }
                }
                Ok(())
            },
        );
    }
    if let Some((inner, alias)) = crate::sql::derived(query) {
        if depth >= 8 {
            return Err(Error::resource("more than 8 nested derived tables"));
        }
        let (_, schema) = execute(
            session,
            inner,
            view,
            EvalContext {
                exists_only: false,
                outer: None,
                scope_columns: None,
                ..context
            },
            true,
            charge_result,
            None,
            depth + 1,
        )?;
        let schema = crate::sql::aliased_schema(schema, alias)?;
        let bound = crate::relation_bind::query(query, false)?;
        let scope_columns = crate::relation_bind::scope_columns(&bound, Some(&schema))?;
        let context = EvalContext {
            scope_columns: Some(&scope_columns),
            ..context
        };
        if crate::aggregate::needed(&bound) {
            let (rewritten, output, plan) =
                crate::aggregate::plan(&bound, Some(&schema), context, &[])?;
            let SetExpr::Select(select) = bound.body.as_ref() else {
                unreachable!()
            };
            return crate::query::json_result_metadata(
                query,
                Some(&schema),
                crate::query::select_rows_with(
                    &rewritten,
                    Some(output),
                    context,
                    &session.cancel,
                    prepare,
                    false,
                    charge_result,
                    sink,
                    |_, _, emit, precheck| {
                        let rows = plan.execute_with(
                            |source| {
                                let mut inner_sink = |row| source((String::new(), row));
                                execute(
                                    session,
                                    inner,
                                    view,
                                    EvalContext {
                                        exists_only: false,
                                        outer: None,
                                        scope_columns: None,
                                        ..context
                                    },
                                    false,
                                    charge_result,
                                    Some(&mut inner_sink),
                                    depth + 1,
                                )?;
                                Ok(())
                            },
                            Some(&schema),
                            select.selection.as_ref(),
                            context,
                            &session.cancel,
                        )?;
                        precheck(&rows)?;
                        for row in rows {
                            if !emit(row)? {
                                break;
                            }
                        }
                        Ok(())
                    },
                ),
            );
        }
        return crate::query::json_result_metadata(
            query,
            Some(&schema),
            crate::query::select_rows_with(
                &bound,
                Some(schema.clone()),
                context,
                &session.cancel,
                prepare,
                false,
                charge_result,
                sink,
                |_, materialize, emit, precheck| {
                    if materialize {
                        let (reply, _) = execute(
                            session,
                            inner,
                            view,
                            EvalContext {
                                exists_only: false,
                                outer: None,
                                scope_columns: None,
                                ..context
                            },
                            false,
                            charge_result,
                            None,
                            depth + 1,
                        )?;
                        let rows = reply
                            .rows
                            .into_iter()
                            .map(|row| (String::new(), row))
                            .collect::<Vec<_>>();
                        precheck(&rows)?;
                        for row in rows {
                            if !emit(row)? {
                                break;
                            }
                        }
                        return Ok(());
                    }
                    let mut inner_sink = |row| emit((String::new(), row));
                    execute(
                        session,
                        inner,
                        view,
                        EvalContext {
                            exists_only: false,
                            outer: None,
                            scope_columns: None,
                            ..context
                        },
                        false,
                        charge_result,
                        Some(&mut inner_sink),
                        depth + 1,
                    )?;
                    Ok(())
                },
            ),
        );
    }

    if !crate::sql::is_multi(query) && crate::series::uses(query) {
        if let Some(principal) = &session.principal {
            roles::check(
                view,
                principal,
                false,
                session.secondary_roles,
                &session.cancel,
            )?;
        }
        let SetExpr::Select(select) = query.body.as_ref() else {
            unreachable!()
        };
        let series = crate::series::source(&select.from[0])?.unwrap();
        let (generated, schema) = series.plan(context, prepare)?;
        let bound = crate::relation_bind::query(query, false)?;
        let scope_columns = crate::relation_bind::scope_columns(&bound, Some(&schema))?;
        let context = EvalContext {
            scope_columns: Some(&scope_columns),
            ..context
        };
        if crate::aggregate::needed(&bound) {
            let (rewritten, output, plan) =
                crate::aggregate::plan(&bound, Some(&schema), context, &[])?;
            let SetExpr::Select(select) = bound.body.as_ref() else {
                unreachable!()
            };
            return crate::query::json_result_metadata(
                query,
                Some(&schema),
                crate::query::select_rows_with(
                    &rewritten,
                    Some(output),
                    context,
                    &session.cancel,
                    prepare,
                    false,
                    charge_result,
                    sink,
                    |_, _, emit, precheck| {
                        let rows = plan.execute_with(
                            |source| {
                                generated
                                    .as_ref()
                                    .unwrap()
                                    .for_each(&session.cancel, source)
                            },
                            Some(&schema),
                            select.selection.as_ref(),
                            context,
                            &session.cancel,
                        )?;
                        precheck(&rows)?;
                        for row in rows {
                            if !emit(row)? {
                                break;
                            }
                        }
                        Ok(())
                    },
                ),
            );
        }
        return crate::query::json_result_metadata(
            query,
            Some(&schema),
            crate::query::select_rows_with(
                &bound,
                Some(schema.clone()),
                context,
                &session.cancel,
                prepare,
                false,
                charge_result,
                sink,
                |_, materialize, emit, precheck| {
                    let generated = generated.as_ref().unwrap();
                    if materialize {
                        let rows = generated.rows(&session.cancel)?;
                        precheck(&rows)?;
                        for row in rows {
                            if !emit(row)? {
                                break;
                            }
                        }
                        Ok(())
                    } else {
                        generated.for_each(&session.cancel, emit)
                    }
                },
            ),
        );
    }

    if crate::sql::is_multi(query) {
        if let Some(principal) = &session.principal {
            roles::check(
                view,
                principal,
                false,
                session.secondary_roles,
                &session.cancel,
            )?;
        }
        for source in crate::sql::sources(query)? {
            if crate::series::source(&source)?.is_some()
                || crate::sql::derived_source(&source)?.is_some()
            {
                continue;
            }
            let name =
                crate::schema::table_name(crate::sql::relation(&source)?, &session.database)?;
            view.check_system_table_visibility(&name)?;
            if let Some(principal) = &session.principal {
                let mut one = query.clone();
                let SetExpr::Select(select) = one.body.as_mut() else {
                    unreachable!()
                };
                select.from = vec![source];
                roles::authorize(
                    view,
                    principal,
                    &crate::sql::Command::Select(one, 0),
                    &session.database,
                    session.secondary_roles,
                    &session.cancel,
                )?;
            }
        }
        let execute_derived = |inner: &Query, prepare: bool, depth: usize| {
            execute(
                session,
                inner,
                view,
                EvalContext {
                    exists_only: false,
                    outer: None,
                    scope_columns: None,
                    ..context
                },
                prepare,
                charge_result,
                None,
                depth,
            )
        };
        let execute_system = |name: &str| {
            virtual_system_rows(view, name, &session.engine.sequences, &session.cancel)
        };
        return forward(
            crate::join::select(
                query,
                view,
                context,
                &session.cancel,
                prepare,
                depth,
                Some(&execute_derived),
                &execute_system,
            )?,
            sink,
        );
    }
    let command = crate::sql::Command::Select(query.clone(), 0);
    if let Some((name, _)) = crate::table_privileges::target(&command, &session.database)? {
        view.check_system_table_visibility(&name)?;
    }
    if let Some(principal) = &session.principal {
        roles::authorize(
            view,
            principal,
            &command,
            &session.database,
            session.secondary_roles,
            &session.cancel,
        )?;
    }
    view_query::select_stream(
        query,
        view,
        &session.engine.sequences,
        context,
        &session.cancel,
        prepare,
        charge_result,
        sink,
        session.principal.as_ref(),
        session.secondary_roles,
    )
}
