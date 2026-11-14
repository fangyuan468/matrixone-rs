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
    execute(session, query, view, context, prepare, 0, &mut 0)
}

fn execute(
    session: &Session,
    query: &Query,
    view: &View<'_>,
    context: EvalContext<'_>,
    prepare: bool,
    depth: usize,
    materialized: &mut usize,
) -> Result<(Reply, Schema)> {
    check_cancel(&session.cancel)?;
    if let Some((inner, alias)) = crate::sql::derived(query) {
        if depth >= 8 {
            return Err(Error::resource("more than 8 nested derived tables"));
        }
        let (reply, mut schema) = execute(
            session,
            inner,
            view,
            EvalContext {
                exists_only: false,
                ..context
            },
            prepare,
            depth + 1,
            materialized,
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
        *materialized =
            materialized.saturating_add(serde_json::to_vec(&reply.rows).map_err(storage)?.len());
        if *materialized > MAX_RESULT {
            return Err(Error::resource(
                "derived tables exceed 4 MiB materialization budget",
            ));
        }
        let rows = reply
            .rows
            .into_iter()
            .map(|row| (String::new(), row))
            .collect();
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
                crate::query::select_rows(
                    &rewritten,
                    Some(output),
                    context,
                    &session.cancel,
                    prepare,
                    || {
                        plan.execute(
                            rows,
                            Some(&schema),
                            select.selection.as_ref(),
                            context,
                            &session.cancel,
                        )
                    },
                ),
            );
        }
        return crate::query::json_result_metadata(
            query,
            Some(&schema),
            crate::query::select_rows(
                &bound,
                Some(schema.clone()),
                context,
                &session.cancel,
                prepare,
                || Ok(rows),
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
        let range = series.plan(context, prepare)?;
        let schema = crate::series::schema();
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
                crate::query::select_rows(
                    &rewritten,
                    Some(output),
                    context,
                    &session.cancel,
                    prepare,
                    || {
                        plan.execute(
                            range.unwrap().rows(&session.cancel)?,
                            Some(&schema),
                            select.selection.as_ref(),
                            context,
                            &session.cancel,
                        )
                    },
                ),
            );
        }
        return crate::query::json_result_metadata(
            query,
            Some(&schema),
            crate::query::select_rows(
                &bound,
                Some(schema.clone()),
                context,
                &session.cancel,
                prepare,
                || range.unwrap().rows(&session.cancel),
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
        return crate::join::select(query, view, context, &session.cancel, prepare);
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
    view_query::select(
        query,
        view,
        context,
        &session.cancel,
        prepare,
        session.principal.as_ref(),
        session.secondary_roles,
    )
}
