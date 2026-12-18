//! SELECT entry points shared by statement sources and subquery callers.
use super::*;
use crate::types::Schema;
use sqlparser::ast::{Query, SetExpr};

pub(super) fn select(
    session: &Session,
    query: &Query,
    view: &View<'_>,
    context: EvalContext<'_>,
    prepare: bool,
) -> Result<(Reply, Schema)> {
    execute(session, query, view, context, prepare, true, None)
}

/// Apply the derived-query multi-source checks before any source is read.
/// The caller supplies the same view and context that will execute the query.
pub(super) fn authorize_inner_sources(
    session: &Session,
    query: &Query,
    view: &View<'_>,
    context: EvalContext<'_>,
    view_definition: bool,
) -> Result<()> {
    if !view_definition && let Some(principal) = &session.principal {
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
        let name = crate::schema::table_name(crate::sql::relation(&source)?, context.database)?;
        view.check_system_table_visibility(&name)?;
        if !view_definition && let Some(principal) = &session.principal {
            let mut select = crate::sql::empty_select();
            select.from.push(source);
            let one = crate::sql::bare_query(SetExpr::Select(Box::new(select)));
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
    Ok(())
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
    execute(session, query, view, context, prepare, false, None)
}

pub(super) fn needs_vector(query: &Query, view: &View<'_>, database: &str) -> Result<bool> {
    if matches!(query.body.as_ref(), SetExpr::Query(_)) {
        let mut query = query.clone();
        crate::sql::flatten_select(&mut query)?;
        return needs_vector(&query, view, database);
    }
    if crate::sql::has_derived_source(query)
        || crate::series::uses(query)
        || crate::sql::is_multi(query)
        || matches!(query.body.as_ref(), SetExpr::SetOperation { .. })
    {
        return Ok(true);
    }
    for source in crate::sql::sources(query)? {
        let name = crate::schema::table_name(crate::sql::relation(&source)?, database)?;
        view.check_system_table_visibility(&name)?;
        if view.temporary(&name)?.is_none()
            && (view.virtual_system_table(&name)?.is_some()
                || crate::views::definition(view, &name)?.is_some())
        {
            return Ok(true);
        }
    }
    Ok(false)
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
) -> Result<(Reply, Schema)> {
    check_cancel(&session.cancel)?;
    if !context
        .subqueries
        .is_some_and(|execution| execution.is_view_definition())
    {
        authorize_query_relations(session, query, view)?;
    }
    let vector_required = needs_vector(query, view, context.database)?;
    if !vector_required
        && context.outer.is_none()
        && context.lock_trace.is_none()
        && sink.is_none()
        && (prepare || !charge_result)
        && crate::bind::has_subquery(query)
        && !crate::fulltext::needed(query)
    {
        use crate::execute::route::Route;
        let bound = if prepare {
            Route::describe_select(query, view, context, &session.cancel, true)?
        } else {
            Route::select_general_for_caller(
                query,
                view,
                Some(&session.engine.sequences),
                context,
                &session.cancel,
                false,
                None,
            )?
        };
        if let Some(bound) = bound {
            return Ok(bound);
        }
    }
    if vector_required {
        return crate::execute::route::Route::select_general_for_caller(
            query,
            view,
            Some(&session.engine.sequences),
            context,
            &session.cancel,
            prepare,
            sink,
        )?
        .ok_or_else(|| {
            Error::unsupported(if crate::series::is_apply(query) {
                "derived join shape is not implemented"
            } else {
                "query shape is not implemented"
            })
        });
    }
    plain(query, view, context, prepare, charge_result, sink)
}

pub(super) fn plain(
    query: &Query,
    view: &View<'_>,
    context: EvalContext<'_>,
    prepare: bool,
    charge_result: bool,
    sink: Option<&mut crate::query::RowSink<'_>>,
) -> Result<(Reply, Schema)> {
    let source = crate::sql::sources(query)?;
    if let [source] = source.as_slice() {
        let name = crate::schema::table_name(crate::sql::relation(source)?, context.database)?;
        view.schema(&name)
            .map_err(|error| crate::schema::relation_error(&name, error))?;
    }
    crate::query::select_ordered(
        query,
        view,
        context,
        context.cancel,
        prepare,
        charge_result,
        sink,
    )
}

#[cfg(test)]
#[path = "select_source_tests.rs"]
mod tests;
