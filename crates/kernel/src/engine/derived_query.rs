//! Execute non-lateral derived sources in the caller's existing transaction view.
use super::*;
use crate::types::Schema;
use sqlparser::ast::{Distinct, Query, SetExpr, SetOperator, SetQuantifier};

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
        let (left, mut schema) = execute(
            session,
            &branch(left),
            view,
            context,
            prepare,
            charge_result,
            None,
            depth,
        )?;
        let (right, right_schema) = execute(
            session,
            &branch(right),
            view,
            context,
            prepare,
            charge_result,
            None,
            depth,
        )?;
        if schema.fields.len() != right_schema.fields.len()
            || schema
                .fields
                .iter()
                .zip(&right_schema.fields)
                .any(|(left, right)| left.kind != Kind::Text || right.kind != Kind::Text)
        {
            return Err(Error::unsupported(
                "UNION requires the same number of TEXT columns in each branch",
            ));
        }
        for (field, right) in schema.fields.iter_mut().zip(right_schema.fields) {
            field.nullable |= right.nullable;
        }
        let mut rows = left
            .rows
            .into_iter()
            .map(|row| (String::new(), row))
            .collect::<Vec<_>>();
        rows.extend(right.rows.into_iter().map(|row| (String::new(), row)));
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
        let execute_system = |name: &str| virtual_system_rows(view, name, &session.cancel);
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
        context,
        &session.cancel,
        prepare,
        charge_result,
        sink,
        session.principal.as_ref(),
        session.secondary_roles,
    )
}
