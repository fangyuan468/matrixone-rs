//! Materialize INSERT sources in the same authorized transaction as the write.
use super::*;
use crate::sql::Command;
use crate::types::Row;
use sqlparser::ast::SetExpr;

pub(super) fn source(command: &Command) -> Option<&sqlparser::ast::Query> {
    let Command::Insert(insert, _) = command else {
        return None;
    };
    let query = insert.source.as_deref()?;
    matches!(query.body.as_ref(), SetExpr::Select(_)).then_some(query)
}

pub(super) fn materialize(
    session: &Session,
    command: &Command,
    view: &View<'_>,
    context: EvalContext<'_>,
    prepare: bool,
) -> Result<Option<Vec<Row>>> {
    let Some(query) = source(command) else {
        return Ok(None);
    };
    let Command::Insert(insert, _) = command else {
        unreachable!();
    };
    let target = crate::schema::table_name(&insert.table_name, context.database)?;
    crate::write::protect_system_table(view, &target)?;
    let target_schema = view.schema(&target)?;
    if target_schema.view {
        return Err(Error::unsupported(
            "writes through views are not implemented",
        ));
    }
    let columns = crate::write::insert_columns(insert, &target_schema)?;
    let subqueries = subquery::Execution::new(session, view, context);
    let context = EvalContext {
        subqueries: Some(&subqueries),
        ..context
    };
    // Bind and authorize even for an empty source. A zero-row SELECT must not
    // hide an invalid column count or a revoked source privilege.
    let (_, schema) = derived_query::select(session, query, view, context, true)?;
    if columns.len() != schema.fields.len() {
        return Err(Error::new(1136, "21S01", "column count mismatch"));
    }
    if prepare {
        return Ok(Some(Vec::new()));
    }
    let (reply, actual) = derived_query::select(session, query, view, context, false)?;
    if schema.fields.len() != actual.fields.len()
        || schema
            .fields
            .iter()
            .zip(&actual.fields)
            .any(|(expected, actual)| expected.kind != actual.kind)
    {
        return Err(storage(
            "INSERT SELECT source schema changed during execution",
        ));
    }
    Ok(Some(reply.rows))
}
