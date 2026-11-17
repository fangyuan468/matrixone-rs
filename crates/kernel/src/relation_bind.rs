//! Bind qualified columns to the one supported source before evaluating rows.
use crate::context::OuterColumn;
use crate::sql::{Command, relation};
use crate::types::{Error, Result};
use sqlparser::ast::*;
use std::ops::ControlFlow;

struct Source {
    name: Option<String>,
}

impl Source {
    fn new(table: Option<&TableWithJoins>) -> Result<Self> {
        let name = if let Some(table) = table {
            if let Some(series) = crate::series::source(table)? {
                Some(series.alias)
            } else {
                match &table.relation {
                    TableFactor::Derived {
                        lateral: false,
                        alias,
                        ..
                    } if table.joins.is_empty() => {
                        alias.as_ref().map(|alias| alias.name.value.clone())
                    }
                    _ => {
                        let name = relation(table)?;
                        let TableFactor::Table { alias, .. } = &table.relation else {
                            unreachable!()
                        };
                        Some(
                            alias
                                .as_ref()
                                .map(|alias| &alias.name)
                                .or_else(|| name.0.last())
                                .ok_or_else(|| Error::unsupported("empty relation name"))?
                                .value
                                .clone(),
                        )
                    }
                }
            }
        } else {
            None
        };
        Ok(Self { name })
    }

    fn matches(&self, name: &Ident) -> bool {
        self.name
            .as_ref()
            .is_some_and(|source| crate::schema::name_eq(source, &name.value))
    }

    fn column(&self, parts: &[Ident]) -> Result<Ident> {
        let [.., table, column] = parts else {
            return Err(Error::unsupported("qualified column is not implemented"));
        };
        if parts.len() > 3 {
            return Err(Error::unsupported("qualified column is not implemented"));
        }
        if !self.matches(table) {
            return Err(Error::new(
                20301,
                "HY000",
                format!(
                    "invalid input: missing FROM-clause entry for table '{}'",
                    table.value
                ),
            ));
        }
        Ok(column.clone())
    }

    fn expression(&self, expression: &mut Expr, allow_subqueries: bool) -> Result<bool> {
        self.expression_with_policy(expression, allow_subqueries, false)
    }

    fn write_selection(&self, expression: &mut Expr) -> Result<bool> {
        self.expression_with_policy(expression, true, true)
    }

    fn assignments(&self, assignments: &mut [Assignment]) -> Result<()> {
        for assignment in assignments {
            if let AssignmentTarget::ColumnName(name) = &mut assignment.target
                && name.0.len() > 1
            {
                let [.., table, column] = name.0.as_slice() else {
                    unreachable!()
                };
                if name.0.len() > 3 {
                    return Err(Error::unsupported(
                        "qualified assignment is not implemented",
                    ));
                }
                if !self.matches(table) {
                    return Err(Error::new(
                        1146,
                        "42S02",
                        format!("no such table .{}", table.value),
                    ));
                }
                name.0 = vec![column.clone()];
            }
            self.expression(&mut assignment.value, false)?;
        }
        Ok(())
    }

    fn expression_with_policy(
        &self,
        expression: &mut Expr,
        allow_subqueries: bool,
        in_subqueries_only: bool,
    ) -> Result<bool> {
        struct Binder<'a> {
            source: &'a Source,
            changed: bool,
            allow_subqueries: bool,
            in_subqueries_only: bool,
            depth: usize,
        }
        impl VisitorMut for Binder<'_> {
            type Break = Error;

            fn pre_visit_query(&mut self, _: &mut Query) -> ControlFlow<Error> {
                if !self.allow_subqueries {
                    return ControlFlow::Break(Error::unsupported(
                        "subqueries are not implemented",
                    ));
                }
                self.depth += 1;
                ControlFlow::Continue(())
            }

            fn post_visit_query(&mut self, _: &mut Query) -> ControlFlow<Error> {
                self.depth -= 1;
                ControlFlow::Continue(())
            }

            fn pre_visit_expr(&mut self, expression: &mut Expr) -> ControlFlow<Error> {
                if self.depth == 0
                    && self.in_subqueries_only
                    && matches!(expression, Expr::Subquery(_) | Expr::Exists { .. })
                {
                    return ControlFlow::Break(Error::unsupported(
                        "subqueries are not implemented",
                    ));
                }
                if self.depth == 0
                    && let Expr::CompoundIdentifier(parts) = expression
                    && !parts.first().is_some_and(|part| {
                        part.quote_style.is_none() && part.value.starts_with('@')
                    })
                {
                    if let [.., table, _] = parts.as_slice()
                        && !self.source.matches(table)
                    {
                        // The expression binder resolves an enclosing query scope.
                        return ControlFlow::Continue(());
                    }
                    match self.source.column(parts) {
                        Ok(column) => {
                            *expression = Expr::Identifier(column);
                            self.changed = true;
                        }
                        Err(error) => return ControlFlow::Break(error),
                    }
                }
                ControlFlow::Continue(())
            }
        }
        let mut binder = Binder {
            source: self,
            changed: false,
            allow_subqueries,
            in_subqueries_only,
            depth: 0,
        };
        if let ControlFlow::Break(error) = expression.visit(&mut binder) {
            return Err(error);
        }
        Ok(binder.changed)
    }

    fn columns(&self, schema: &crate::types::Schema) -> Vec<OuterColumn> {
        schema
            .fields
            .iter()
            .enumerate()
            .map(|(index, field)| OuterColumn {
                qualifier: self.name.clone(),
                name: field.name.clone(),
                storage_name: field.name.clone(),
                index,
            })
            .collect()
    }

    fn wildcard(&self, qualifier: &ObjectName) -> Result<()> {
        let parts = &qualifier.0;
        if !(1..=2).contains(&parts.len()) {
            return Err(Error::unsupported("qualified wildcard is not implemented"));
        }
        let table = parts.last().unwrap();
        if !self.matches(table) {
            return Err(Error::new(
                20301,
                "HY000",
                format!(
                    "invalid input: missing FROM-clause entry for table '{}'",
                    table.value
                ),
            ));
        }
        Ok(())
    }
}

pub(crate) fn scope_columns(
    query: &Query,
    schema: Option<&crate::types::Schema>,
) -> Result<Vec<OuterColumn>> {
    let Some(schema) = schema else {
        return Ok(Vec::new());
    };
    let SetExpr::Select(select) = query.body.as_ref() else {
        return Err(Error::unsupported("only SELECT is implemented"));
    };
    let source = Source::new(select.from.first())?;
    Ok(source.columns(schema))
}

pub(crate) fn write_scope_columns(
    command: &Command,
    schema: &crate::types::Schema,
) -> Result<Vec<OuterColumn>> {
    let source = match command {
        Command::Update(Statement::Update { table, .. }, _, _, _) => Source::new(Some(table))?,
        Command::Delete(delete, _) => {
            let FromTable::WithFromKeyword(from) = &delete.from else {
                return Err(Error::unsupported("DELETE requires FROM"));
            };
            Source::new(from.first())?
        }
        _ => return Ok(Vec::new()),
    };
    Ok(source.columns(schema))
}

/// For stored views, remove the alias after binding so older readers can parse
/// the persisted definition without needing a new storage format.
pub(crate) fn query(original: &Query, remove_alias: bool) -> Result<Query> {
    let mut query = original.clone();
    let SetExpr::Select(select) = query.body.as_mut() else {
        return Err(Error::unsupported("only SELECT is implemented"));
    };
    let source = Source::new(select.from.first())?;
    for projection in &mut select.projection {
        match projection {
            SelectItem::QualifiedWildcard(name, options) => {
                source.wildcard(name)?;
                *projection = SelectItem::Wildcard(options.clone());
            }
            SelectItem::UnnamedExpr(expr) => {
                let original = expr.clone();
                if source.expression(expr, !remove_alias)?
                    && !matches!(original, Expr::CompoundIdentifier(_))
                {
                    let heading = crate::bind::unparenthesized(&original);
                    *projection = SelectItem::ExprWithAlias {
                        expr: expr.clone(),
                        alias: Ident::with_quote('`', crate::labels::expression(heading)),
                    };
                }
            }
            SelectItem::ExprWithAlias { expr, .. } => {
                source.expression(expr, !remove_alias)?;
            }
            _ => (),
        }
    }
    if let Some(expr) = &mut select.selection {
        source.expression(expr, !remove_alias)?;
    }
    if let GroupByExpr::Expressions(keys, _) = &mut select.group_by {
        for expr in keys {
            source.expression(expr, !remove_alias)?;
        }
    }
    if let Some(expr) = &mut select.having {
        source.expression(expr, !remove_alias)?;
    }
    if let Some(order) = &mut query.order_by {
        for item in &mut order.exprs {
            let qualified_column = matches!(&item.expr, Expr::CompoundIdentifier(_));
            if source.expression(&mut item.expr, !remove_alias)? && qualified_column {
                // ORDER BY x.a must refer to the source even if the projection
                // also defines an output alias named a.
                item.expr = Expr::Nested(Box::new(item.expr.clone()));
            }
        }
    }
    if let Some(expr) = &mut query.limit {
        source.expression(expr, !remove_alias)?;
    }
    if let Some(offset) = &mut query.offset {
        source.expression(&mut offset.value, !remove_alias)?;
    }
    if remove_alias
        && let Some(TableWithJoins {
            relation: TableFactor::Table { alias, .. },
            ..
        }) = select.from.first_mut()
    {
        *alias = None;
    }
    Ok(query)
}

pub(crate) fn write(mut command: Command) -> Result<Command> {
    if matches!(&command, Command::Update(statement, ..) if crate::sql::multi_update(statement)) {
        return Ok(command);
    }
    match &mut command {
        // CREATE VIEW uses this same binding before persistence. Reject its
        // unsupported subqueries at prepare time as well as at execution.
        Command::CreateView(_, view, _) => {
            query(view, true)?;
        }
        Command::Update(
            Statement::Update {
                table,
                assignments,
                selection,
                ..
            },
            _,
            _,
            _,
        ) => {
            let source = Source::new(Some(table))?;
            source.assignments(assignments)?;
            if let Some(selection) = selection {
                source.write_selection(selection)?;
            }
        }
        Command::Insert(insert, _) => {
            if let Some(OnInsert::DuplicateKeyUpdate(assignments)) = &mut insert.on {
                let source = Source {
                    name: insert.table_name.0.last().map(|part| part.value.clone()),
                };
                source.assignments(assignments)?;
            }
        }
        Command::Delete(delete, _) => {
            let FromTable::WithFromKeyword(from) = &delete.from else {
                return Err(Error::unsupported("DELETE requires FROM"));
            };
            let source = Source::new(from.first())?;
            if let Some(selection) = &mut delete.selection {
                source.write_selection(selection)?;
            }
        }
        _ => (),
    }
    Ok(command)
}
