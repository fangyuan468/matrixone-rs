//! Execute non-lateral derived sources in the caller's existing transaction view.
use super::*;
use crate::types::{Schema, bad};
use sqlparser::ast::{Query, SetExpr};
use std::collections::HashSet;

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
fn execute(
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
    if let Some((inner, alias)) = crate::sql::derived(query) {
        if depth >= 8 {
            return Err(Error::resource("more than 8 nested derived tables"));
        }
        let (_, mut schema) = execute(
            session,
            inner,
            view,
            EvalContext {
                exists_only: false,
                ..context
            },
            true,
            charge_result,
            None,
            depth + 1,
        )?;
        let columns = alias.map_or(&[][..], |alias| alias.columns.as_slice());
        if columns.len() > schema.fields.len() {
            return Err(bad("too many derived column aliases"));
        }
        for (field, alias) in schema.fields.iter_mut().zip(columns) {
            field.name = alias.name.value.clone();
        }
        let mut names = HashSet::new();
        for field in &schema.fields {
            if !names.insert(crate::schema::fold_name(&field.name)) {
                return Err(Error::new(
                    20301,
                    "HY000",
                    format!(
                        "invalid input: ambiguous column reference '{}'",
                        alias.map_or_else(
                            || field.name.clone(),
                            |alias| format!("{}.{}", alias.name.value, field.name)
                        )
                    ),
                ));
            }
        }
        let bound = crate::relation_bind::query(query, false)?;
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
            if crate::series::source(&source)?.is_some() {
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
        return forward(
            crate::join::select(query, view, context, &session.cancel, prepare)?,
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
