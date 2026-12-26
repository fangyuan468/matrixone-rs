use super::command::Command;
use super::dialect::{INDEX_HINT_MARKER_PREFIX, nested_update_source};
use crate::types::*;
use sqlparser::ast::*;
use std::collections::HashSet;
use std::ops::ControlFlow;

fn index_hint_names(expr: &Expr) -> Result<Vec<&Ident>> {
    let unsupported = || Error::unsupported("table hint is not implemented");
    let Expr::Function(function) = expr else {
        return Err(unsupported());
    };
    let [name] = function.name.0.as_slice() else {
        return Err(unsupported());
    };
    let valid_marker = name.quote_style == Some('[')
        && name
            .value
            .strip_prefix(INDEX_HINT_MARKER_PREFIX)
            .is_some_and(|suffix| {
                matches!(
                    suffix,
                    "use"
                        | "use_join"
                        | "use_order_by"
                        | "use_group_by"
                        | "ignore"
                        | "ignore_join"
                        | "ignore_order_by"
                        | "ignore_group_by"
                        | "force"
                        | "force_join"
                        | "force_order_by"
                        | "force_group_by"
                )
            });
    if !valid_marker {
        return Err(unsupported());
    }
    crate::bind::args(function)?
        .into_iter()
        .map(|expr| match expr {
            Expr::Identifier(name) => Ok(name),
            _ => Err(unsupported()),
        })
        .collect()
}

pub(crate) fn relation(table: &TableWithJoins) -> Result<&ObjectName> {
    let unsupported =
        || Error::unsupported("joins, table aliases and table functions are not implemented");
    let TableFactor::Table {
        name,
        alias,
        args: None,
        with_hints,
        version: None,
        with_ordinality: false,
        partitions,
        json_path: None,
    } = &table.relation
    else {
        return Err(unsupported());
    };
    if !table.joins.is_empty()
        || !partitions.is_empty()
        || alias
            .as_ref()
            .is_some_and(|alias| !alias.columns.is_empty())
    {
        return Err(unsupported());
    }
    for hint in with_hints {
        index_hint_names(hint)?;
    }
    Ok(name)
}

// Hints currently validate the chosen catalog names; row-source selection keeps
// using the existing executor. Authorization has already succeeded at both call
// sites, so an unknown index cannot disclose metadata for an inaccessible table.
pub(crate) fn validate_index_hints(table: &TableWithJoins, schema: &Schema) -> Result<()> {
    let name = relation(table)?;
    let TableFactor::Table { with_hints, .. } = &table.relation else {
        unreachable!()
    };
    for hint in with_hints {
        for index in index_hint_names(hint)? {
            let exists = if crate::schema::name_eq(&index.value, "PRIMARY") {
                !schema.primary.is_empty()
            } else {
                schema
                    .indexes
                    .iter()
                    .any(|candidate| crate::schema::name_eq(&candidate.name, &index.value))
            };
            if !exists {
                return Err(Error::new(
                    1176,
                    "42000",
                    format!(
                        "Key '{}' doesn't exist in table '{}'",
                        index.value,
                        name.0.last().expect("table name").value
                    ),
                ));
            }
        }
    }
    Ok(())
}

pub(super) const MAX_JOIN_SOURCES: usize = 64;

/// A global COUNT(*) is invariant under an equivalent inner-join order.
pub(super) fn is_global_join_count(query: &Query) -> bool {
    is_multi(query) && global_count(query, false)
}

pub(super) fn global_count(query: &Query, allow_column: bool) -> bool {
    let SetExpr::Select(select) = query.body.as_ref() else {
        return false;
    };
    if query.with.is_some()
        || query.order_by.is_some()
        || query.limit.is_some()
        || query.offset.is_some()
        || query.fetch.is_some()
        || !query.limit_by.is_empty()
        || select.distinct.is_some()
        || select.having.is_some()
        || !matches!(&select.group_by, GroupByExpr::Expressions(keys, _) if keys.is_empty())
    {
        return false;
    }
    let expr = match select.projection.as_slice() {
        [SelectItem::UnnamedExpr(expr) | SelectItem::ExprWithAlias { expr, .. }] => expr,
        _ => return false,
    };
    let Expr::Function(function) = crate::bind::unparenthesized(expr) else {
        return false;
    };
    let FunctionArguments::List(args) = &function.args else {
        return false;
    };
    matches!(function.name.0.as_slice(), [name] if name.value.eq_ignore_ascii_case("count"))
        && matches!(function.parameters, FunctionArguments::None)
        && function.filter.is_none()
        && function.over.is_none()
        && function.null_treatment.is_none()
        && function.within_group.is_empty()
        && args.duplicate_treatment.is_none()
        && args.clauses.is_empty()
        && match args.args.as_slice() {
            [FunctionArg::Unnamed(FunctionArgExpr::Wildcard)] => true,
            [
                FunctionArg::Unnamed(FunctionArgExpr::Expr(
                    Expr::Identifier(_) | Expr::CompoundIdentifier(_),
                )),
            ] => allow_column,
            _ => false,
        }
}

pub(crate) fn is_multi(query: &Query) -> bool {
    fn nested(table: &TableWithJoins) -> bool {
        !table.joins.is_empty()
            || matches!(table.relation, TableFactor::NestedJoin { .. })
            || table
                .joins
                .iter()
                .any(|join| matches!(join.relation, TableFactor::NestedJoin { .. }))
    }
    matches!(query.body.as_ref(), SetExpr::Select(s) if s.from.len() > 1 || s.from.iter().any(nested))
}

pub(crate) fn has_derived(query: &Query) -> bool {
    struct Find;
    impl Visitor for Find {
        type Break = ();
        fn pre_visit_table_factor(&mut self, factor: &TableFactor) -> ControlFlow<()> {
            if matches!(factor, TableFactor::Derived { .. }) {
                ControlFlow::Break(())
            } else {
                ControlFlow::Continue(())
            }
        }
    }
    query.visit(&mut Find).is_break()
}

pub(crate) fn has_derived_source(query: &Query) -> bool {
    matches!(query.body.as_ref(), SetExpr::Select(_))
        && sources(query).is_ok_and(|sources| {
            sources
                .iter()
                .any(|s| matches!(s.relation, TableFactor::Derived { .. }))
        })
}

pub(crate) fn aliased_schema(mut schema: Schema, alias: Option<&TableAlias>) -> Result<Schema> {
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
    Ok(schema)
}

pub(crate) fn derived_source(
    table: &TableWithJoins,
) -> Result<Option<(&Query, Option<&TableAlias>)>> {
    match &table.relation {
        TableFactor::Derived {
            lateral: false,
            subquery,
            alias,
        } if table.joins.is_empty() => {
            if alias
                .iter()
                .flat_map(|alias| &alias.columns)
                .any(|column| column.data_type.is_some())
            {
                return Err(Error::unsupported(
                    "typed derived column aliases are not implemented",
                ));
            }
            Ok(Some((subquery, alias.as_ref())))
        }
        TableFactor::Derived { .. } => Err(Error::unsupported(
            "LATERAL derived tables are not implemented",
        )),
        _ => Ok(None),
    }
}

pub(super) fn one(factor: &TableFactor) -> Result<TableWithJoins> {
    let table = TableWithJoins {
        relation: factor.clone(),
        joins: vec![],
    };
    if crate::series::source(&table)?.is_none() && derived_source(&table)?.is_none() {
        relation(&table)?;
    }
    Ok(table)
}

fn append_sources(table: &TableWithJoins, result: &mut Vec<TableWithJoins>) -> Result<()> {
    fn append(factor: &TableFactor, result: &mut Vec<TableWithJoins>) -> Result<()> {
        if let TableFactor::NestedJoin {
            table_with_joins,
            alias: None,
        } = factor
        {
            return append_sources(table_with_joins, result);
        }
        result.push(one(factor)?);
        Ok(())
    }
    append(&table.relation, result)?;
    for join in &table.joins {
        append(&join.relation, result)?;
    }
    Ok(())
}

pub(crate) fn sources(query: &Query) -> Result<Vec<TableWithJoins>> {
    let SetExpr::Select(select) = query.body.as_ref() else {
        unreachable!()
    };
    let mut result = Vec::new();
    for table in &select.from {
        append_sources(table, &mut result)?;
    }
    Ok(result)
}

pub(crate) fn multi_update(statement: &Statement) -> bool {
    matches!(
        statement,
        Statement::Update { table, from, .. }
            if from.is_some()
                || !table.joins.is_empty()
                || matches!(table.relation, TableFactor::NestedJoin { .. })
    )
}

pub(crate) fn projected_update(command: &Command) -> bool {
    matches!(
        command,
        Command::Update(statement, _, order_by, _)
            if multi_update(statement) || !order_by.is_empty()
    )
}

pub(crate) fn projected_delete(delete: &Delete) -> bool {
    !delete.tables.is_empty() || delete.using.is_some()
}

pub(crate) fn projected_write(command: &Command) -> bool {
    projected_update(command)
        || matches!(command, Command::Delete(delete, _) if projected_delete(delete))
}

pub(crate) fn update_query_table(
    table: &TableWithJoins,
    from: Option<&TableWithJoins>,
) -> TableWithJoins {
    let mut query = table.clone();
    if let Some(from) = from {
        // The complete FROM tree is the right operand of the target CROSS JOIN.
        // In particular, target CROSS (b LEFT JOIN c) must not become
        // (target CROSS b) LEFT JOIN c.
        query.joins.push(Join {
            relation: nested_update_source(from.clone()),
            global: false,
            join_operator: JoinOperator::CrossJoin,
        });
    }
    query
}

pub(crate) fn update_sources(table: &TableWithJoins) -> Result<Vec<TableWithJoins>> {
    let mut result = Vec::new();
    append_sources(table, &mut result)?;
    Ok(result)
}

fn pseudo_dual(table: &TableFactor) -> bool {
    matches!(table, TableFactor::Table { name, .. }
        if name.0.len() == 1 && name.0[0].value.eq_ignore_ascii_case("dual"))
}

pub(super) fn contains_dual(table: &TableWithJoins) -> bool {
    fn factor(factor: &TableFactor) -> bool {
        match factor {
            TableFactor::NestedJoin {
                table_with_joins, ..
            } => contains_dual(table_with_joins),
            factor => pseudo_dual(factor),
        }
    }
    factor(&table.relation) || table.joins.iter().any(|join| factor(&join.relation))
}

// Pinned MO bindTable treats even quoted, unqualified DUAL as a columnless
// VALUE_SCAN. Normalize only validated live SQL, before source authorization
// and routing. Qualified db.dual and legacy stored definitions stay relations.
pub(super) fn normalize_dual(statement: &mut Statement) -> Result<()> {
    if normalize_dual_sources(statement)? && matches!(statement, Statement::CreateView { .. }) {
        return Err(Error::unsupported(
            "persistent DUAL views are not implemented",
        ));
    }
    Ok(())
}

pub(super) fn normalize_dual_sources(ast: &mut impl VisitMut) -> Result<bool> {
    struct Dual(bool);
    impl VisitorMut for Dual {
        type Break = Error;

        fn pre_visit_query(&mut self, query: &mut Query) -> ControlFlow<Error> {
            let SetExpr::Select(select) = query.body.as_mut() else {
                return ControlFlow::Continue(());
            };
            if !select.from.iter().any(contains_dual) {
                return ControlFlow::Continue(());
            }
            if select.from.len() != 1
                || !select.from[0].joins.is_empty()
                || !pseudo_dual(&select.from[0].relation)
            {
                return ControlFlow::Break(Error::unsupported("DUAL joins are not implemented"));
            }
            // Never erase a hint, table function, alias column list or other
            // unimplemented clause while reducing the source to one empty row.
            if matches!(&select.from[0].relation, TableFactor::Table { with_hints, .. } if !with_hints.is_empty())
            {
                return ControlFlow::Break(Error::unsupported(
                    "DUAL index hints are not implemented",
                ));
            }
            if let Err(error) = relation(&select.from[0]) {
                return ControlFlow::Break(error);
            }
            select.from.clear();
            self.0 = true;
            ControlFlow::Continue(())
        }
    }
    let mut visitor = Dual(false);
    match ast.visit(&mut visitor) {
        ControlFlow::Break(error) => Err(error),
        ControlFlow::Continue(()) => Ok(visitor.0),
    }
}

pub(crate) fn subquery_body(mut query: &Query) -> &Query {
    // Parentheses can introduce a Query around the actual SELECT/UNION.
    // Remove only clause-free wrappers; clauses on either level must keep
    // their original evaluation order and validation.
    while query.with.is_none()
        && query.order_by.is_none()
        && query.limit.is_none()
        && query.limit_by.is_empty()
        && query.offset.is_none()
        && query.fetch.is_none()
        && query.locks.is_empty()
        && query.for_clause.is_none()
        && query.settings.is_none()
        && query.format_clause.is_none()
    {
        let SetExpr::Query(inner) = query.body.as_ref() else {
            break;
        };
        query = inner;
    }
    query
}

pub(crate) fn select_lock_mode(query: &Query) -> Result<Option<LockType>> {
    match query.locks.as_slice() {
        [] => Ok(None),
        [
            LockClause {
                lock_type: lock_type @ (LockType::Update | LockType::Share),
                of: None,
                nonblock: None,
            },
        ] => Ok(Some(*lock_type)),
        _ => Err(Error::unsupported(
            "SELECT locking clause is not implemented",
        )),
    }
}

pub(crate) fn shared_select_source(query: &Query) -> Result<&ObjectName> {
    let unsupported = || Error::unsupported("FOR SHARE requires a top-level single-table SELECT");
    let SetExpr::Select(select) = query.body.as_ref() else {
        return Err(unsupported());
    };
    let [source] = select.from.as_slice() else {
        return Err(unsupported());
    };
    if query.with.is_some() || query.limit.is_some() || query.offset.is_some() {
        return Err(unsupported());
    }
    relation(source)
}

pub(super) fn validate_select_locks(statement: &Statement) -> Result<()> {
    let root = match statement {
        Statement::Query(query) => {
            if matches!(select_lock_mode(query)?, Some(LockType::Share)) {
                shared_select_source(query)?;
            }
            Some(query.as_ref())
        }
        _ => None,
    };
    validate_nested_select_locks(statement, root)
}

pub(super) fn validate_nested_select_locks(ast: &impl Visit, root: Option<&Query>) -> Result<()> {
    struct NestedLocks<'a> {
        root: Option<&'a Query>,
    }
    impl Visitor for NestedLocks<'_> {
        type Break = Error;

        fn pre_visit_query(&mut self, query: &Query) -> ControlFlow<Error> {
            if !query.locks.is_empty() && self.root.is_none_or(|root| !std::ptr::eq(root, query)) {
                return ControlFlow::Break(Error::unsupported(
                    "nested SELECT locking clauses are not implemented",
                ));
            }
            ControlFlow::Continue(())
        }
    }
    match ast.visit(&mut NestedLocks { root }) {
        ControlFlow::Break(error) => Err(error),
        ControlFlow::Continue(()) => Ok(()),
    }
}

pub(crate) fn validate_except_quantifier(
    op: SetOperator,
    quantifier: &SetQuantifier,
) -> Result<()> {
    if op == SetOperator::Except && *quantifier == SetQuantifier::All {
        return Err(Error::unsupported("EXCEPT/MINUS ALL clause"));
    }
    Ok(())
}
