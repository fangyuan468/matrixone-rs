//! SELECT entry points shared by statement sources and subquery callers.
use super::*;
use crate::sql::SelectInput;
use crate::types::Schema;
use sqlparser::ast::{Query, SetExpr};

pub(super) fn select(
    session: &Session,
    query: &Query,
    view: &View<'_>,
    context: EvalContext<'_>,
    prepare: bool,
) -> Result<(Reply, Schema)> {
    select_with_sink(
        session,
        SelectInput::plain(query),
        view,
        context,
        prepare,
        None,
    )
}
pub(super) fn select_with_sink(
    session: &Session,
    input: SelectInput<'_>,
    view: &View<'_>,
    context: EvalContext<'_>,
    prepare: bool,
    column_sink: Option<&mut dyn ColumnResultSink>,
) -> Result<(Reply, Schema)> {
    execute_with_sink(session, input, view, context, prepare, None, column_sink)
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
                &crate::sql::Command::Select(one, 0, Default::default()),
                &session.database,
                session.secondary_roles,
                &session.cancel,
            )?;
        }
    }
    Ok(())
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

pub(super) fn check_stored_view_join(query: &Query, view: &View<'_>, database: &str) -> Result<()> {
    for source in crate::sql::sources(query)? {
        if crate::sql::derived_source(&source)?.is_some()
            || crate::series::source(&source)?.is_some()
        {
            continue;
        }
        let name = crate::schema::table_name(crate::sql::relation(&source)?, database)?;
        view.check_system_table_visibility(&name)?;
        if view.temporary(&name)?.is_none() && crate::views::definition(view, &name)?.is_some() {
            return Err(Error::unsupported("join shape is not implemented"));
        }
    }
    Ok(())
}

pub(super) fn execute(
    session: &Session,
    query: &Query,
    view: &View<'_>,
    context: EvalContext<'_>,
    prepare: bool,
    sink: Option<&mut crate::types::RowSink<'_>>,
) -> Result<(Reply, Schema)> {
    execute_with_sink(
        session,
        SelectInput::plain(query),
        view,
        context,
        prepare,
        sink,
        None,
    )
}
fn execute_with_sink(
    session: &Session,
    input: SelectInput<'_>,
    view: &View<'_>,
    context: EvalContext<'_>,
    prepare: bool,
    sink: Option<&mut crate::types::RowSink<'_>>,
    column_sink: Option<&mut dyn ColumnResultSink>,
) -> Result<(Reply, Schema)> {
    let query = input.query;
    check_cancel(&session.cancel)?;
    if !context
        .subqueries
        .is_some_and(|execution| execution.is_view_definition())
    {
        authorize_query_relations(session, query, view)?;
    }
    if matches!(
        crate::sql::select_lock_mode(query)?,
        Some(sqlparser::ast::LockType::Share)
    ) {
        let relation = crate::sql::shared_select_source(query)?;
        let name = crate::schema::table_name(relation, context.database)?;
        if crate::views::definition(view, &name)?.is_some()
            || view.schema(&name)?.primary.is_empty()
        {
            return Err(crate::row_identity::unsupported());
        }
        let binding = crate::row_identity::Trace::default();
        let trace = match context.lock_trace {
            Some(trace) if trace.is_shared() => trace,
            None if prepare => &binding,
            _ => return Err(crate::row_identity::unsupported()),
        };
        // Register the source even when planning can eliminate the scan.
        // The same descriptor lookup is repeated after lock handoff.
        crate::query::lock_source(trace, view, &name)?;
    }
    crate::execute::route::Route::select_general_for_caller(
        input,
        view,
        Some(session.engine.system_tables()),
        context,
        &session.cancel,
        prepare,
        sink,
        column_sink,
    )
}

#[cfg(test)]
#[path = "select_source_tests.rs"]
mod tests;
