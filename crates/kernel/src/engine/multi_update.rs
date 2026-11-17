//! MatrixOne-style UPDATE projection over one or more stored targets.
use super::*;
use crate::sql::Command;
use crate::types::Schema;
use crate::write::{MaterializedUpdate, UpdateAssignment, UpdateTarget};
use sqlparser::ast::{helpers::attached_token::AttachedToken, *};
use std::collections::HashSet;

struct Source {
    table: TableWithJoins,
    alias: String,
    name: Option<String>,
    schema: Option<Schema>,
    read_only: bool,
    target: Option<usize>,
}

pub(crate) struct Plan {
    query: Query,
    sources: Vec<Source>,
    pub targets: Vec<UpdateTarget>,
}

struct PendingAssignment {
    column: usize,
    expression: Expr,
}

fn update_projection(position: usize, expression: Expr) -> SelectItem {
    SelectItem::ExprWithAlias {
        expr: expression,
        alias: Ident::with_quote('[', format!("__mors_update_{position}")),
    }
}

fn empty_select() -> Select {
    Select {
        select_token: AttachedToken::empty(),
        distinct: None,
        top: None,
        top_before_distinct: false,
        projection: Vec::new(),
        into: None,
        from: Vec::new(),
        lateral_views: Vec::new(),
        prewhere: None,
        selection: None,
        group_by: GroupByExpr::Expressions(Vec::new(), Vec::new()),
        cluster_by: Vec::new(),
        distribute_by: Vec::new(),
        sort_by: Vec::new(),
        having: None,
        named_window: Vec::new(),
        qualify: None,
        window_before_qualify: false,
        value_table_mode: None,
        connect_by: None,
    }
}

impl Plan {
    fn bind(
        statement: &Statement,
        limit: Option<&Expr>,
        order_by: &[OrderByExpr],
        view: &View<'_>,
        database: &str,
    ) -> Result<Self> {
        let Statement::Update {
            table,
            assignments,
            from,
            selection,
            ..
        } = statement
        else {
            unreachable!()
        };
        let query_table = crate::sql::update_query_table(table, from.as_ref());
        let tables = crate::sql::update_sources(&query_table)?;
        let target_sources = crate::sql::update_sources(table)?.len();
        let mut sources = Vec::with_capacity(tables.len());
        for (source_index, table) in tables.into_iter().enumerate() {
            let read_only = from.is_some() && source_index >= target_sources;
            if let Some((_, alias)) = crate::sql::derived_source(&table)? {
                let alias = alias
                    .as_ref()
                    .map(|alias| alias.name.value.clone())
                    .unwrap_or_default();
                sources.push(Source {
                    table,
                    alias,
                    name: None,
                    schema: None,
                    read_only,
                    target: None,
                });
                continue;
            }
            if let Some(series) = crate::series::source(&table)? {
                let alias = series.alias.clone();
                sources.push(Source {
                    table,
                    alias,
                    name: None,
                    schema: None,
                    read_only,
                    target: None,
                });
                continue;
            }
            let object = crate::sql::relation(&table)?;
            let name = crate::schema::table_name(object, database)?;
            view.check_system_table_visibility(&name)?;
            let schema = view.schema(&name)?;
            let TableFactor::Table {
                name: object,
                alias,
                ..
            } = &table.relation
            else {
                unreachable!()
            };
            let alias = alias
                .as_ref()
                .map(|alias| alias.name.value.clone())
                .unwrap_or_else(|| object.0.last().unwrap().value.clone());
            sources.push(Source {
                table,
                alias,
                name: Some(name),
                schema: Some(schema),
                read_only,
                target: None,
            });
        }

        let mut pending: Vec<Vec<PendingAssignment>> = std::iter::repeat_with(Vec::new)
            .take(sources.len())
            .collect();
        let mut assigned = HashSet::new();
        for assignment in assignments {
            let AssignmentTarget::ColumnName(name) = &assignment.target else {
                return Err(Error::unsupported("tuple assignment is not implemented"));
            };
            if !(1..=3).contains(&name.0.len()) {
                return Err(Error::unsupported(
                    "qualified assignment is not implemented",
                ));
            }
            let column = name.0.last().unwrap();
            let qualifier = (name.0.len() > 1).then(|| &name.0[name.0.len() - 2]);
            let mut matches = Vec::new();
            for (index, source) in sources.iter().enumerate() {
                // PostgreSQL-style FROM sources are read-only. The SET LHS
                // resolves against target tables only, even when a source
                // exposes a column with the same name.
                if source.read_only {
                    continue;
                }
                if qualifier.is_some_and(|qualifier| {
                    !crate::schema::name_eq(&source.alias, &qualifier.value)
                }) {
                    continue;
                }
                let Some(schema) = &source.schema else {
                    continue;
                };
                if let Some(column) = schema
                    .fields
                    .iter()
                    .position(|field| crate::schema::name_eq(&field.name, &column.value))
                {
                    matches.push((index, column));
                }
            }
            if matches.len() > 1 {
                return Err(Error::new(
                    20301,
                    "HY000",
                    format!(
                        "invalid input: ambiguous column reference to '{}'",
                        column.value
                    ),
                ));
            }
            let Some(&(source, column)) = matches.first() else {
                if let Some(qualifier) = qualifier {
                    return Err(Error::new(
                        1146,
                        "42S02",
                        format!("no such table .{}", qualifier.value),
                    ));
                }
                return Err(Error::new(
                    20301,
                    "HY000",
                    format!("invalid input: column '{}' does not exist", column.value),
                ));
            };
            if sources[source].schema.as_ref().unwrap().fields[column].auto_increment
                || !assigned.insert((source, column))
            {
                return Err(Error::unsupported(
                    "auto-increment updates or duplicate assignments are not implemented",
                ));
            }
            pending[source].push(PendingAssignment {
                column,
                expression: assignment.value.clone(),
            });
        }

        let mut projection = Vec::new();
        let mut targets = Vec::new();
        let mut target_names = HashSet::new();
        for (source_index, source) in sources.iter_mut().enumerate() {
            if pending[source_index].is_empty() {
                continue;
            }
            let name = source.name.clone().unwrap();
            if !target_names.insert(name.clone()) {
                return Err(Error::unsupported(
                    "updating one table through multiple aliases is not implemented",
                ));
            }
            let schema = source.schema.clone().unwrap();
            if schema.view {
                return Err(Error::unsupported(
                    "writes through views are not implemented",
                ));
            }
            crate::write::protect_system_table(view, &name)?;
            let start = projection.len();
            for field in &schema.fields {
                projection.push(update_projection(
                    projection.len(),
                    Expr::CompoundIdentifier(vec![
                        Ident::new(&source.alias),
                        Ident::new(&field.name),
                    ]),
                ));
            }
            let key = projection.len();
            projection.push(update_projection(
                key,
                Expr::CompoundIdentifier(vec![
                    Ident::new(&source.alias),
                    Ident::with_quote('[', "__mors_update_row_key"),
                ]),
            ));
            let mut bound = Vec::with_capacity(pending[source_index].len());
            for assignment in pending[source_index].drain(..) {
                let position = projection.len();
                let expression = if crate::schema::is_default(&assignment.expression) {
                    Expr::Value(Value::Null)
                } else {
                    assignment.expression.clone()
                };
                projection.push(update_projection(position, expression));
                bound.push(UpdateAssignment {
                    column: assignment.column,
                    expression: assignment.expression,
                    position,
                });
            }
            source.target = Some(targets.len());
            targets.push(UpdateTarget {
                name,
                schema,
                start,
                key,
                assignments: bound,
            });
        }

        let mut query = crate::sql::bare_query(SetExpr::Select(Box::new(Select {
            projection,
            from: vec![query_table],
            selection: selection.clone(),
            ..empty_select()
        })));
        if !order_by.is_empty() {
            query.order_by = Some(OrderBy {
                exprs: order_by.to_vec(),
                interpolate: None,
            });
        }
        query.limit = limit.cloned();
        Ok(Self {
            query,
            sources,
            targets,
        })
    }

    fn validate_types(&self, output: &Schema, context: EvalContext<'_>) -> Result<()> {
        for target in &self.targets {
            for assignment in &target.assignments {
                let input = &output
                    .fields
                    .get(assignment.position)
                    .ok_or_else(|| storage("invalid multi-table UPDATE projection"))?
                    .kind;
                crate::write::validate_projected_assignment(
                    &assignment.expression,
                    input,
                    &target.schema.fields[assignment.column],
                    context,
                )?;
            }
        }
        Ok(())
    }
}

pub(crate) fn authorization_commands(
    statement: &Statement,
    view: &View<'_>,
    database: &str,
) -> Result<Vec<Command>> {
    let plan = Plan::bind(statement, None, &[], view, database)?;
    let mut commands = Vec::new();
    for source in plan.sources {
        if source.name.is_none() {
            continue;
        }
        if source.target.is_some() {
            commands.push(Command::Update(
                Statement::Update {
                    table: source.table,
                    assignments: Vec::new(),
                    from: None,
                    selection: None,
                    returning: None,
                    or: None,
                },
                None,
                Vec::new(),
                0,
            ));
        } else {
            commands.push(Command::Select(
                crate::sql::bare_query(SetExpr::Select(Box::new(Select {
                    from: vec![source.table],
                    projection: vec![SelectItem::Wildcard(WildcardAdditionalOptions::default())],
                    ..empty_select()
                }))),
                0,
            ));
        }
    }
    Ok(commands)
}

pub(crate) fn reject_temporary(
    statement: &Statement,
    view: &View<'_>,
    database: &str,
) -> Result<()> {
    let plan = Plan::bind(statement, None, &[], view, database)?;
    for source in plan.sources {
        if let Some(name) = source.name
            && view.temporary(&name)?.is_some()
        {
            return Err(Error::unsupported(
                "multi-table UPDATE involving temporary tables is not implemented",
            ));
        }
    }
    Ok(())
}

pub(super) fn materialize(
    session: &Session,
    statement: &Statement,
    limit: Option<&Expr>,
    order_by: &[OrderByExpr],
    view: &View<'_>,
    context: EvalContext<'_>,
    prepare: bool,
) -> Result<MaterializedUpdate> {
    let plan = Plan::bind(statement, limit, order_by, view, context.database)?;
    let execute_derived = |inner: &Query, prepare: bool, depth: usize| {
        derived_query::execute(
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
            false,
            None,
            depth,
        )
    };
    let execute_system =
        |name: &str| virtual_system_rows(view, name, &session.engine.sequences, &session.cancel);
    let mut query = plan.query.clone();
    if prepare {
        if let Some(limit) = limit {
            crate::bind::validate_expr_in(
                limit,
                None,
                EvalContext {
                    subqueries: None,
                    ..context
                },
            )?;
        }
        // Parameters are bound only for EXECUTE. The LIMIT does not change the
        // projection schema, so validate it now and evaluate it with the row set.
        query.limit = None;
    }
    let (reply, output) = crate::join::update(
        &query,
        view,
        context,
        &session.cancel,
        prepare,
        0,
        Some(&execute_derived),
        &execute_system,
    )?;
    plan.validate_types(&output, context)?;
    Ok(MaterializedUpdate {
        targets: plan.targets,
        output,
        rows: if prepare { Vec::new() } else { reply.rows },
    })
}
