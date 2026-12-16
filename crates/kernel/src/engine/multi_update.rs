//! MatrixOne-style joined write projection over stored targets.
use super::*;
use crate::sql::{Command, empty_select};
use crate::types::Schema;
use crate::write::{
    MaterializedDelete, MaterializedUpdate, ProjectedTarget, UpdateAssignment, UpdateTarget,
};
use sqlparser::ast::*;
use std::collections::HashSet;

struct Source {
    table: TableWithJoins,
    alias: String,
    name: Option<String>,
    schema: Option<Schema>,
    read_only: bool,
    target: bool,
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

fn bind_sources(
    tables: Vec<TableWithJoins>,
    target_sources: usize,
    view: &View<'_>,
    database: &str,
) -> Result<Vec<Source>> {
    let mut sources = Vec::with_capacity(tables.len());
    for (source_index, table) in tables.into_iter().enumerate() {
        let read_only = source_index >= target_sources;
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
                target: false,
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
                target: false,
            });
            continue;
        }
        let object = crate::sql::relation(&table)?;
        let name = crate::schema::table_name(object, database)?;
        view.check_system_table_visibility(&name)?;
        let schema = view.constraint_schema(&name)?;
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
            target: false,
        });
    }
    Ok(sources)
}

fn project_target(
    source: &mut Source,
    projection: &mut Vec<SelectItem>,
    view: &View<'_>,
) -> Result<ProjectedTarget> {
    let name = source
        .name
        .clone()
        .ok_or_else(|| Error::unsupported("joined write target is not a stored table"))?;
    let schema = source
        .schema
        .clone()
        .ok_or_else(|| storage("missing joined write target schema"))?;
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
            Expr::CompoundIdentifier(vec![Ident::new(&source.alias), Ident::new(&field.name)]),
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
    source.target = true;
    Ok(ProjectedTarget {
        name,
        schema,
        start,
        key,
    })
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
        let target_sources = if from.is_some() {
            crate::sql::update_sources(table)?.len()
        } else {
            tables.len()
        };
        let mut sources = bind_sources(tables, target_sources, view, database)?;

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
            if !assigned.insert((source, column)) {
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
            let row = project_target(source, &mut projection, view)?;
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
            targets.push(UpdateTarget {
                row,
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
                    &target.row.schema.fields[assignment.column],
                    context,
                )?;
            }
        }
        Ok(())
    }
}

fn delete_plan(
    delete: &Delete,
    view: &View<'_>,
    database: &str,
) -> Result<(Vec<Source>, Vec<ProjectedTarget>, Query)> {
    let FromTable::WithFromKeyword(from) = &delete.from else {
        unreachable!()
    };
    let (from, names) = if let Some(using) = &delete.using {
        (
            using,
            from.iter()
                .map(crate::sql::relation)
                .collect::<Result<Vec<_>>>()?,
        )
    } else {
        (from, delete.tables.iter().collect())
    };
    let mut tables = Vec::new();
    for table in from {
        tables.extend(crate::sql::update_sources(table)?);
    }
    let target_sources = tables.len();
    let mut sources = bind_sources(tables, target_sources, view, database)?;
    let mut projection = Vec::new();
    let mut targets = Vec::new();
    for name in names {
        let qualified = (name.0.len() == 2)
            .then(|| crate::schema::table_name(name, database))
            .transpose()?;
        let [.., alias] = name.0.as_slice() else {
            return Err(storage("missing DELETE target"));
        };
        if name.0.len() > 2 {
            return Err(Error::unsupported("DELETE target has too many qualifiers"));
        }
        let mut matches = sources.iter_mut().filter(|source| {
            crate::schema::name_eq(&source.alias, &alias.value)
                && qualified
                    .as_ref()
                    .is_none_or(|name| source.name.as_ref() == Some(name))
        });
        let Some(source) = matches.next() else {
            return Err(Error::new(
                20301,
                "HY000",
                format!(
                    "invalid input: missing FROM-clause entry for table '{}'",
                    alias.value
                ),
            ));
        };
        if matches.next().is_some() {
            return Err(Error::new(
                20301,
                "HY000",
                format!("invalid input: ambiguous DELETE target '{name}'"),
            ));
        }
        if !source.target {
            targets.push(project_target(source, &mut projection, view)?);
        }
    }
    let query = crate::sql::bare_query(SetExpr::Select(Box::new(Select {
        projection,
        from: from.clone(),
        selection: delete.selection.clone(),
        ..empty_select()
    })));
    Ok((sources, targets, query))
}

fn write_sources(command: &Command, view: &View<'_>, database: &str) -> Result<Vec<Source>> {
    match command {
        Command::Update(statement, ..) => {
            Ok(Plan::bind(statement, None, &[], view, database)?.sources)
        }
        Command::Delete(delete, _) => Ok(delete_plan(delete, view, database)?.0),
        _ => unreachable!(),
    }
}

pub(crate) fn authorization_commands(
    command: &Command,
    view: &View<'_>,
    database: &str,
) -> Result<Vec<Command>> {
    let sources = write_sources(command, view, database)?;
    let deleting = matches!(command, Command::Delete(..));
    // MO authorizes DELETE by physical target, including other aliases of it.
    let delete_targets: HashSet<_> = sources
        .iter()
        .filter(|source| deleting && source.target)
        .filter_map(|source| source.name.clone())
        .collect();
    let mut commands = Vec::new();
    for source in sources {
        let Some(name) = source.name else { continue };
        if deleting && delete_targets.contains(&name) {
            commands.push(Command::Delete(
                Delete {
                    tables: Vec::new(),
                    from: FromTable::WithFromKeyword(vec![source.table]),
                    using: None,
                    selection: None,
                    returning: None,
                    order_by: Vec::new(),
                    limit: None,
                },
                0,
            ));
        } else if source.target {
            commands.push(Command::Update(
                Box::new(Statement::Update {
                    table: source.table,
                    assignments: Vec::new(),
                    from: None,
                    selection: None,
                    returning: None,
                    or: None,
                }),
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

pub(crate) fn reject_temporary(command: &Command, view: &View<'_>, database: &str) -> Result<()> {
    for source in write_sources(command, view, database)? {
        if let Some(name) = source.name
            && view.temporary(&name)?.is_some()
        {
            return Err(Error::unsupported(match command {
                Command::Delete(..) => {
                    "multi-table DELETE involving temporary tables is not implemented"
                }
                _ => "multi-table UPDATE involving temporary tables is not implemented",
            }));
        }
    }
    Ok(())
}

pub(super) fn materialize_delete(
    session: &Session,
    delete: &Delete,
    view: &View<'_>,
    context: EvalContext<'_>,
    prepare: bool,
) -> Result<MaterializedDelete> {
    let (_, targets, query) = delete_plan(delete, view, context.database)?;
    let (reply, output) = project(session, &query, view, context, prepare)?;
    Ok(MaterializedDelete {
        targets,
        output,
        rows: reply.rows,
    })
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
    let (reply, output) = project(session, &query, view, context, prepare)?;
    plan.validate_types(&output, context)?;
    Ok(MaterializedUpdate {
        targets: plan.targets,
        output,
        rows: if prepare { Vec::new() } else { reply.rows },
    })
}

fn wrap_view_sources(query: &Query, view: &View<'_>, context: EvalContext<'_>) -> Result<Query> {
    let mut expanded = query.clone();
    let SetExpr::Select(select) = expanded.body.as_mut() else {
        return Ok(expanded);
    };
    let expand_factor = |factor: &mut TableFactor| -> Result<()> {
        let TableFactor::Table { name, alias, .. } = factor else {
            return Ok(());
        };
        let full = crate::schema::table_name(name, context.database)?;
        if crate::views::definition(view, &full)?.is_none() {
            return Ok(());
        }
        // Keep the named view as a leaf. Its ordinary SELECT path owns
        // definition scope, durable lookup and security transitions.
        let outer_alias = alias.take().unwrap_or_else(|| TableAlias {
            name: name.0.last().expect("validated view name").clone(),
            columns: Vec::new(),
        });
        let view_query = crate::sql::bare_query(SetExpr::Select(Box::new(Select {
            from: vec![TableWithJoins {
                relation: factor.clone(),
                joins: Vec::new(),
            }],
            projection: vec![SelectItem::Wildcard(WildcardAdditionalOptions::default())],
            ..empty_select()
        })));
        *factor = TableFactor::Derived {
            lateral: false,
            subquery: Box::new(view_query),
            alias: Some(outer_alias),
        };
        Ok(())
    };
    for twj in &mut select.from {
        expand_factor(&mut twj.relation)?;
        for j in &mut twj.joins {
            expand_factor(&mut j.relation)?;
        }
    }
    Ok(expanded)
}

fn project(
    session: &Session,
    query: &Query,
    view: &View<'_>,
    context: EvalContext<'_>,
    prepare: bool,
) -> Result<(Reply, Schema)> {
    let expanded = wrap_view_sources(query, view, context)?;
    if let SetExpr::Select(select) = query.body.as_ref() {
        let check_derived = |factor: &TableFactor| -> Result<()> {
            if let TableFactor::Derived { subquery, .. } = factor {
                super::derived_query::authorize_inner_sources(
                    session, subquery, view, context, false,
                )?;
            }
            Ok(())
        };
        for twj in &select.from {
            check_derived(&twj.relation)?;
            for j in &twj.joins {
                check_derived(&j.relation)?;
            }
        }
    }
    crate::execute::route::Route::select_general_for_caller(
        &expanded,
        view,
        Some(&session.engine.sequences),
        context,
        &session.cancel,
        prepare,
        None,
    )?
    .ok_or_else(|| Error::unsupported("UPDATE JOIN shape is not implemented"))
}
