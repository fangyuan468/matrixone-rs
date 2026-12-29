use super::bind_params::{Bind, BoundParameters};
use super::command::{AlterOperation, Command, bare_query, empty_select};
use super::dialect::{
    UPDATE_LIMIT_MARKER, UPDATE_ORDER_ASC_MARKER, UPDATE_ORDER_DESC_MARKER, UPDATE_ORDER_MARKER,
    UPDATE_ORDER_NULLS_FIRST_SUFFIX, UPDATE_ORDER_NULLS_LAST_SUFFIX, alter_drop_foreign_key_name,
    alter_drop_index_name,
};
use super::normalize::rank_mode;
use super::parse::{parse, parse_with_dialect};
use super::relation::{
    MAX_JOIN_SOURCES, contains_dual, derived_source, global_count, has_derived_source,
    is_global_join_count, is_multi, multi_update, one, projected_delete, relation,
    select_lock_mode, shared_select_source, sources, update_query_table,
    validate_except_quantifier,
};
use super::snapshot::has_snapshot_sources;
use crate::bind::validate_expr;
use crate::schema::{ident, schema};
use crate::types::*;
use sqlparser::ast::*;
use std::ops::ControlFlow;

// Compare a reconstructed supported AST, so additional clauses cannot be ignored.
fn supported(statement: &Statement, canonical: String) -> Result<()> {
    if *statement != parse_with_dialect(&canonical, false, true)? {
        Err(Error::unsupported("statement contains unsupported clauses"))
    } else {
        Ok(())
    }
}
fn clear_comment_values(column: &mut ColumnDef) {
    for option in &mut column.options {
        if let ColumnOption::Comment(value) = &mut option.option {
            value.clear();
        }
    }
}
fn join<T: std::fmt::Display>(values: &[T]) -> String {
    values
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join(", ")
}
fn where_clause(selection: &Option<Expr>) -> String {
    selection
        .as_ref()
        .map(|e| format!(" WHERE {e}"))
        .unwrap_or_default()
}

fn autocommit_value(expr: &Expr) -> Result<bool> {
    let value = match expr {
        Expr::Value(Value::Null) => return Ok(true),
        Expr::Value(Value::Boolean(value)) => return Ok(*value),
        Expr::Value(Value::Number(value, _))
        | Expr::Value(Value::SingleQuotedString(value) | Value::DoubleQuotedString(value)) => {
            value.as_str()
        }
        Expr::Identifier(value) if value.quote_style.is_none() => value.value.as_str(),
        _ => {
            return Err(Error::unsupported(
                "autocommit expressions are not implemented",
            ));
        }
    };
    match value.to_ascii_uppercase().as_str() {
        "1" | "ON" | "DEFAULT" => Ok(true),
        "0" | "OFF" => Ok(false),
        _ => Err(Error::new(
            20101,
            "HY000",
            "internal error: convert to the system variable bool type failed",
        )),
    }
}
fn validate_derived_source(table: &TableWithJoins, check_shape: bool) -> Result<()> {
    if let Some((subquery, _)) = derived_source(table)? {
        match classify(Statement::Query(Box::new(subquery.clone())), 0, check_shape)? {
            Command::Select(_, _) => Ok(()),
            _ => Err(Error::unsupported("derived query is not implemented")),
        }
    } else {
        Ok(())
    }
}

fn validate_factor(factor: &TableFactor, check_shape: bool, count: &mut usize) -> Result<()> {
    if let TableFactor::NestedJoin {
        table_with_joins,
        alias,
    } = factor
    {
        if alias.is_some() {
            return Err(Error::unsupported(
                "aliases on parenthesized JOIN sources are not implemented",
            ));
        }
        return validate_table(table_with_joins, check_shape, count, false);
    }
    let source = one(factor)?;
    validate_derived_source(&source, check_shape)?;
    *count += 1;
    Ok(())
}

fn validate_table(
    table: &TableWithJoins,
    check_shape: bool,
    count: &mut usize,
    allow_apply: bool,
) -> Result<()> {
    validate_factor(&table.relation, check_shape, count)?;
    for join in &table.joins {
        validate_factor(&join.relation, check_shape, count)?;
        let cross_apply = allow_apply
            && matches!(join.join_operator, JoinOperator::CrossApply)
            && crate::series::is_apply_factor(&join.relation);
        if join.global
            || !(cross_apply
                || matches!(
                    join.join_operator,
                    JoinOperator::CrossJoin
                        | JoinOperator::Inner(JoinConstraint::None)
                        | JoinOperator::Inner(
                            JoinConstraint::On(_)
                                | JoinConstraint::Using(_)
                                | JoinConstraint::Natural,
                        )
                        | JoinOperator::LeftOuter(
                            JoinConstraint::On(_)
                                | JoinConstraint::Using(_)
                                | JoinConstraint::Natural,
                        )
                        | JoinOperator::RightOuter(
                            JoinConstraint::On(_)
                                | JoinConstraint::Using(_)
                                | JoinConstraint::Natural,
                        )
                        | JoinOperator::FullOuter(
                            JoinConstraint::On(_)
                                | JoinConstraint::Using(_)
                                | JoinConstraint::Natural,
                        )
                ))
        {
            return Err(Error::unsupported(
                "JOIN operator or constraint is not implemented",
            ));
        }
    }
    Ok(())
}

pub(super) fn validate_from(from: &[TableWithJoins], check_shape: bool) -> Result<()> {
    let mut count = 0;
    for table in from {
        let apply = from.len() == 1
            && table.joins.len() == 1
            && matches!(
                table.relation,
                TableFactor::Table { args: None, .. } | TableFactor::Derived { lateral: false, .. }
            );
        validate_table(table, check_shape, &mut count, apply)?;
    }
    if count > MAX_JOIN_SOURCES {
        return Err(Error::resource("more than 64 join sources"));
    }
    Ok(())
}

pub(crate) fn validate_subquery(query: &Query) -> Result<()> {
    // As in compile(), validate a sanitized shape: string contents must never
    // be reconstructed as SQL, and unsupported inner clauses must not vanish.
    let mut shape = Statement::Query(Box::new(query.clone()));
    let mut bind = Bind {
        parameter_output: BoundParameters::Values,
        params: &[],
        count: 0,
        prepare: true,
        shape: true,
        cte_check: false,
    };
    if let ControlFlow::Break(error) = VisitMut::visit(&mut shape, &mut bind) {
        return Err(error);
    }
    match classify(shape, bind.count, true)? {
        Command::Select(_, _) => Ok(()),
        _ => Err(Error::unsupported("subquery is not implemented")),
    }
}

fn show_options(
    options: &ShowStatementOptions,
    databases: bool,
) -> Result<(Option<String>, Option<ShowStatementFilter>)> {
    if options.starts_with.is_some() || options.limit.is_some() || options.limit_from.is_some() {
        return Err(Error::unsupported("SHOW modifier is not implemented"));
    }
    let database = match &options.show_in {
        None => None,
        Some(scope) if !databases && scope.parent_type.is_none() => {
            let Some(ObjectName(parts)) = &scope.parent_name else {
                return Err(bad("SHOW TABLES requires a database"));
            };
            let [name] = parts.as_slice() else {
                return Err(Error::unsupported(
                    "SHOW TABLES database is not implemented",
                ));
            };
            Some(ident(&name.value)?)
        }
        _ => return Err(Error::unsupported("SHOW scope is not implemented")),
    };
    let filter = match &options.filter_position {
        None => None,
        Some(ShowStatementFilterPosition::Suffix(
            filter @ (ShowStatementFilter::Like(_) | ShowStatementFilter::Where(_)),
        )) => Some(filter.clone()),
        _ => return Err(Error::unsupported("SHOW filter is not implemented")),
    };
    Ok((database, filter))
}

fn validate_set_operation(
    query: &Query,
    count: usize,
    check_shape: bool,
    depth: usize,
) -> Result<()> {
    if depth >= 8 {
        return Err(Error::resource("more than 8 nested set operations"));
    }
    if query.with.is_some()
        || !query.limit_by.is_empty()
        || query.fetch.is_some()
        || !query.locks.is_empty()
        || query.for_clause.is_some()
        || query.settings.is_some()
        || query.format_clause.is_some()
    {
        return Err(Error::unsupported("UNION query clause is not implemented"));
    }
    let SetExpr::SetOperation {
        left,
        right,
        op,
        set_quantifier:
            quantifier @ (SetQuantifier::None | SetQuantifier::Distinct | SetQuantifier::All),
    } = query.body.as_ref()
    else {
        return Err(Error::unsupported(
            "set operation quantifier is not implemented",
        ));
    };
    validate_except_quantifier(*op, quantifier)?;
    for operand in [left, right] {
        let branch = bare_query(operand.as_ref().clone());
        match branch.body.as_ref() {
            SetExpr::Select(_) => {
                if !matches!(
                    classify(Statement::Query(Box::new(branch)), count, check_shape)?,
                    Command::Select(..)
                ) {
                    return Err(Error::unsupported("UNION branch is not implemented"));
                }
            }
            SetExpr::SetOperation { .. } => {
                validate_set_operation(&branch, count, check_shape, depth + 1)?;
            }
            _ => {
                return Err(Error::unsupported(
                    "non-SELECT UNION branches are not implemented",
                ));
            }
        }
    }
    Ok(())
}

pub(super) fn classify(statement: Statement, count: usize, check_shape: bool) -> Result<Command> {
    if let Statement::Query(query) = &statement {
        if has_snapshot_sources(query) {
            return classify_snapshot_select(statement, count, check_shape);
        }
        return classify_query(query, count, check_shape);
    }
    classify_with_index_options(statement, count, check_shape, &[], None)
}

// Validate the normal SELECT shape with the internal versions cleared.
// The executable query keeps the versions for the relation binder.
pub(super) fn classify_snapshot_select(
    statement: Statement,
    count: usize,
    check_shape: bool,
) -> Result<Command> {
    struct ClearVersions;
    impl VisitorMut for ClearVersions {
        type Break = ();
        fn pre_visit_table_factor(&mut self, factor: &mut TableFactor) -> ControlFlow<()> {
            if let TableFactor::Table { version, .. } = factor {
                *version = None;
            }
            ControlFlow::Continue(())
        }
    }
    let Statement::Query(query) = statement else {
        return Err(Error::unsupported("snapshot sources require a SELECT"));
    };
    let mut shape = Statement::Query(query.clone());
    let _ = VisitMut::visit(&mut shape, &mut ClearVersions);
    classify_with_index_options(shape, count, check_shape, &[], None)?;
    Ok(Command::Select(*query, count))
}

/// Exhaustively validate that a `Query` / `Select` AST contains no unsupported
/// clauses without re-formatting to SQL and re-parsing. Missing fields fail at
/// compile time because neither destructuring pattern uses `..`.
fn validate_select_shape(query: &Query, select: &Select) -> Result<()> {
    let Query {
        with,
        body: _,
        order_by,
        limit: _,
        limit_by,
        offset: _,
        fetch,
        locks: _,
        for_clause,
        settings,
        format_clause,
    } = query;
    if with.is_some()
        || fetch.is_some()
        || for_clause.is_some()
        || settings.is_some()
        || format_clause.is_some()
        || (!limit_by.is_empty() && rank_mode(query).is_none())
    {
        return Err(Error::unsupported("statement contains unsupported clauses"));
    }
    if let Some(OrderBy {
        exprs: _,
        interpolate,
    }) = order_by
        && interpolate.is_some()
    {
        return Err(Error::unsupported("statement contains unsupported clauses"));
    }

    let Select {
        select_token: _,
        distinct: _,
        top,
        top_before_distinct,
        projection: _,
        into,
        from: _,
        lateral_views,
        prewhere,
        selection: _,
        group_by: _,
        cluster_by,
        distribute_by,
        sort_by,
        having: _,
        named_window,
        qualify,
        window_before_qualify,
        value_table_mode,
        connect_by,
    } = select;
    if top.is_some()
        || *top_before_distinct
        || into.is_some()
        || !lateral_views.is_empty()
        || prewhere.is_some()
        || !cluster_by.is_empty()
        || !distribute_by.is_empty()
        || !sort_by.is_empty()
        || !named_window.is_empty()
        || qualify.is_some()
        || *window_before_qualify
        || value_table_mode.is_some()
        || connect_by.is_some()
    {
        return Err(Error::unsupported("statement contains unsupported clauses"));
    }
    Ok(())
}

// A derived source recursively classifies its SELECT. Keep the unrelated
// statement variants and their large temporaries off each nested stack frame.
fn classify_query(query: &Query, count: usize, check_shape: bool) -> Result<Command> {
    let lock_mode = select_lock_mode(query)?;
    if lock_mode == Some(LockType::Share) {
        shared_select_source(query)?;
    }
    if matches!(query.body.as_ref(), SetExpr::SetOperation { .. }) {
        validate_set_operation(query, count, check_shape, 0)?;
        if check_shape {
            supported(
                &Statement::Query(Box::new(query.clone())),
                query.to_string(),
            )?;
        }
        return Ok(Command::Select(query.clone(), count));
    }
    let SetExpr::Select(select) = query.body.as_ref() else {
        return Err(Error::unsupported("only SELECT is implemented"));
    };
    match &select.distinct {
        None | Some(Distinct::Distinct) => {}
        _ => return Err(Error::unsupported("DISTINCT ON is not implemented")),
    }
    if !select.from.is_empty() {
        if is_multi(query) {
            validate_from(&select.from, check_shape)?;
        } else if let TableFactor::Derived {
            lateral,
            subquery,
            alias,
        } = &select.from[0].relation
        {
            if *lateral {
                return Err(Error::unsupported(
                    "lateral derived tables are not implemented",
                ));
            }
            if alias
                .as_ref()
                .into_iter()
                .flat_map(|alias| &alias.columns)
                .any(|column| column.data_type.is_some())
            {
                return Err(Error::unsupported(
                    "typed derived column aliases are not implemented",
                ));
            }
            match classify(Statement::Query(subquery.clone()), 0, check_shape)? {
                Command::Select(_, _) => (),
                _ => return Err(Error::unsupported("derived query is not implemented")),
            }
        } else if crate::series::source(&select.from[0])?.is_none() {
            relation(&select.from[0])?;
        }
    }
    match &select.group_by {
        GroupByExpr::Expressions(_, modifiers) if modifiers.is_empty() => {}
        _ => return Err(Error::unsupported("GROUP BY modifier is not implemented")),
    }
    if check_shape {
        validate_select_shape(query, select)?;
    }
    Ok(Command::Select(query.clone(), count))
}

pub(super) fn classify_with_index_options(
    statement: Statement,
    count: usize,
    check_shape: bool,
    extracted_index_options: &[IndexOptions],
    wide_auto_increment_start: Option<u64>,
) -> Result<Command> {
    let extracted_index = || {
        extracted_index_options
            .first()
            .ok_or_else(|| bad("index option binding is missing"))
    };
    let supported = |statement: &Statement, canonical: String| {
        if check_shape {
            supported(statement, canonical)
        } else {
            Ok(())
        }
    };
    match &statement {
        Statement::SetVariable {
            local: false,
            hivevar: false,
            variables: OneOrManyWithParens::One(name),
            value,
        } if value.len() == 1 && count == 0 => {
            let names = &name.0;
            let unquoted = names.iter().all(|part| part.quote_style.is_none());
            let is_session_autocommit = match names.as_slice() {
                [name] => matches!(
                    name.value.to_ascii_lowercase().as_str(),
                    "autocommit" | "@@autocommit"
                ),
                [scope, name] => {
                    scope.value.eq_ignore_ascii_case("@@session")
                        && name.value.eq_ignore_ascii_case("autocommit")
                }
                _ => false,
            };
            if !unquoted || !is_session_autocommit {
                return Err(Error::unsupported(
                    "system variable assignment is not implemented",
                ));
            }
            // Shape checking intentionally clears string contents before reconstructing SQL.
            // Validate the value only on the original bound statement.
            Ok(Command::SetAutocommit(if check_shape {
                true
            } else {
                autocommit_value(&value[0])?
            }))
        }
        Statement::StartTransaction {
            modes,
            modifier: None,
            ..
        } => match modes.as_slice() {
            [] => Ok(Command::Begin(TransactionAccessMode::ReadWrite)),
            [TransactionMode::AccessMode(mode)] => Ok(Command::Begin(*mode)),
            _ => Err(Error::unsupported(
                "only one transaction access mode is implemented",
            )),
        },
        Statement::Commit { chain: false } => Ok(Command::Commit),
        Statement::Rollback {
            chain: false,
            savepoint: None,
        } => Ok(Command::Rollback),
        Statement::Rollback {
            chain: false,
            savepoint: Some(name),
        } => Ok(Command::RollbackTo(ident(&name.value)?)),
        Statement::Savepoint { name } => Ok(Command::Savepoint(ident(&name.value)?)),
        Statement::ReleaseSavepoint { name } => Ok(Command::ReleaseSavepoint(ident(&name.value)?)),
        Statement::Use(_) => {
            let name = statement.to_string();
            Ok(Command::Use(ident(
                name.strip_prefix("USE ")
                    .ok_or_else(|| bad("invalid USE"))?
                    .trim_matches('`'),
            )?))
        }
        Statement::ExplainTable {
            hive_format: None,
            has_table_keyword: false,
            table_name,
            ..
        } => Ok(Command::ExplainTable(table_name.clone())),
        Statement::Explain {
            describe_alias: DescribeAlias::Explain,
            analyze,
            verbose: false,
            query_plan: false,
            statement: inner,
            format: None,
            options: None,
        } => {
            let Statement::Query(query) = inner.as_ref() else {
                return Err(Error::unsupported("EXPLAIN only supports scalar SELECT"));
            };
            let mode = if *analyze { " ANALYZE" } else { "" };
            supported(&statement, format!("EXPLAIN{mode} {inner}"))?;
            let SetExpr::Select(select) = query.body.as_ref() else {
                return Err(Error::unsupported("EXPLAIN only supports scalar SELECT"));
            };
            if crate::series::is_apply(query)
                || sources(query)?.len() > 1
                || has_derived_source(query)
                || crate::series::uses(query)
            {
                if !matches!(
                    classify(inner.as_ref().clone(), count, check_shape)?,
                    Command::Select(_, _)
                ) {
                    return Err(Error::unsupported("EXPLAIN APPLY requires SELECT"));
                }
            } else if select.from.len() == 1 {
                if contains_dual(&select.from[0]) {
                    return Err(Error::unsupported("EXPLAIN DUAL is not implemented"));
                }
                supported(
                    inner,
                    format!(
                        "SELECT {} FROM {}{}",
                        join(&select.projection),
                        select.from[0],
                        if *analyze {
                            where_clause(&select.selection)
                        } else {
                            String::new()
                        }
                    ),
                )?;
            } else {
                supported(inner, format!("SELECT {}", join(&select.projection)))?;
            }
            struct Scalar;
            impl Visitor for Scalar {
                type Break = Error;
                fn pre_visit_expr(&mut self, expr: &Expr) -> ControlFlow<Error> {
                    if matches!(
                        expr,
                        Expr::Subquery(_) | Expr::Exists { .. } | Expr::InSubquery { .. }
                    ) {
                        ControlFlow::Break(Error::unsupported(
                            "EXPLAIN subqueries are not implemented",
                        ))
                    } else {
                        ControlFlow::Continue(())
                    }
                }
            }
            if let ControlFlow::Break(error) = query.visit(&mut Scalar) {
                return Err(error);
            }
            if *analyze {
                if select.from.len() != 1
                    || is_multi(query)
                    || !global_count(query, true)
                    || crate::fulltext::needed(query)
                {
                    return Err(Error::unsupported(
                        "EXPLAIN ANALYZE requires a single table COUNT",
                    ));
                }
                relation(&select.from[0])?;
            } else if crate::aggregate::needed(query) && !is_global_join_count(query) {
                return Err(Error::unsupported("EXPLAIN aggregates are not implemented"));
            }
            Ok(Command::ExplainSelect(*query.clone(), count, *analyze))
        }
        Statement::ShowCreate {
            obj_type: ShowCreateObject::Table,
            obj_name,
        } => Ok(Command::ShowCreate(obj_name.clone(), None)),
        Statement::ShowColumns {
            extended: false,
            full,
            show_options:
                ShowStatementOptions {
                    show_in:
                        Some(ShowStatementIn {
                            parent_type: None,
                            parent_name: Some(name),
                            ..
                        }),
                    starts_with: None,
                    limit: None,
                    limit_from: None,
                    filter_position: None,
                },
        } => Ok(Command::Describe(name.clone(), *full)),
        Statement::CreateDatabase {
            db_name,
            if_not_exists,
            ..
        } => {
            supported(
                &statement,
                format!(
                    "CREATE DATABASE {}{db_name}",
                    if *if_not_exists { "IF NOT EXISTS " } else { "" }
                ),
            )?;
            if db_name.0.len() != 1 {
                return Err(bad("invalid database name"));
            }
            Ok(Command::CreateDatabase(
                ident(&db_name.0[0].value)?,
                *if_not_exists,
                None,
            ))
        }
        Statement::CreateTable(create) => {
            if create.engine.as_ref().is_some_and(|engine| {
                !engine.name.eq_ignore_ascii_case("innodb") || engine.parameters.is_some()
            }) {
                return Err(Error::unsupported("only ENGINE=InnoDB is implemented"));
            }
            if count != 0 && create.query.is_none() {
                return Err(Error::unsupported(
                    "parameters in CREATE TABLE are not implemented",
                ));
            }
            if (create.like.is_some() || create.clone.is_some())
                && (!create.columns.is_empty()
                    || !create.constraints.is_empty()
                    || create.query.is_some()
                    || (create.like.is_some() && create.clone.is_some()))
            {
                return Err(Error::unsupported(
                    "CREATE TABLE LIKE/CLONE with explicit column definitions, AS query or each other is not implemented",
                ));
            }
            let source = create
                .query
                .as_ref()
                .map(|query| {
                    if !create.columns.is_empty() || !create.constraints.is_empty() {
                        return Err(Error::unsupported(
                            "CREATE TABLE AS with explicit column definitions is not implemented",
                        ));
                    }
                    if !matches!(query.body.as_ref(), SetExpr::Select(_)) {
                        return Err(Error::unsupported(
                            "CREATE TABLE AS source is not implemented",
                        ));
                    }
                    match classify(Statement::Query(query.clone()), 0, check_shape)? {
                        Command::Select(..) => Ok(format!(" AS {query}")),
                        _ => unreachable!(),
                    }
                })
                .transpose()?;
            // Comments are validated and retained by schema(), not by this
            // clause-shape comparison. AST Display is not a lossless MySQL
            // string serializer (notably for a backslash before a quote).
            let mut shape = create.clone();
            shape.engine = None;
            shape.comment = shape.comment.as_ref().map(|comment| match comment {
                CommentDef::WithEq(_) => CommentDef::WithEq(String::new()),
                CommentDef::WithoutEq(_) => CommentDef::WithoutEq(String::new()),
                CommentDef::AfterColumnDefsWithoutEq(_) => {
                    CommentDef::AfterColumnDefsWithoutEq(String::new())
                }
            });
            for column in &mut shape.columns {
                clear_comment_values(column);
            }
            let mut definitions = shape
                .columns
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>();
            definitions.extend(create.constraints.iter().map(ToString::to_string));
            let definitions = if source.is_some() || create.like.is_some() || create.clone.is_some()
            {
                String::new()
            } else {
                format!(" ({})", definitions.join(", "))
            };
            supported(
                &Statement::CreateTable(shape),
                format!(
                    "CREATE {}TABLE {}{}{}{}{}{}{}{}{}{}",
                    if create.temporary { "TEMPORARY " } else { "" },
                    if create.if_not_exists {
                        "IF NOT EXISTS "
                    } else {
                        ""
                    },
                    create.name,
                    definitions,
                    create
                        .like
                        .as_ref()
                        .map(|name| format!(" LIKE {name}"))
                        .unwrap_or_default(),
                    create
                        .clone
                        .as_ref()
                        .map(|name| format!(" CLONE {name}"))
                        .unwrap_or_default(),
                    create
                        .auto_increment_offset
                        .map(|v| format!(" AUTO_INCREMENT {v}"))
                        .unwrap_or_default(),
                    create
                        .default_charset
                        .as_ref()
                        .map(|v| format!(" DEFAULT CHARSET={v}"))
                        .unwrap_or_default(),
                    create
                        .collation
                        .as_ref()
                        .map(|v| format!(" COLLATE={v}"))
                        .unwrap_or_default(),
                    create
                        .comment
                        .as_ref()
                        .map(|comment| match comment {
                            CommentDef::WithEq(_) => " COMMENT = ''".to_string(),
                            CommentDef::WithoutEq(_) | CommentDef::AfterColumnDefsWithoutEq(_) => {
                                " COMMENT ''".to_string()
                            }
                        })
                        .unwrap_or_default(),
                    source.unwrap_or_default()
                ),
            )?;
            let mut parsed = schema(create, !check_shape, extracted_index_options)?;
            if !check_shape {
                crate::default_expr::bind_schema(create, &mut parsed)?;
            }
            Ok(Command::Create(
                Box::new(create.clone()),
                extracted_index_options.to_vec(),
                None,
                wide_auto_increment_start,
                count,
            ))
        }
        Statement::CreateIndex(create) if count == 0 => {
            let Some(name) = &create.name else {
                return Err(Error::unsupported("an index name is required"));
            };
            if name.0.len() != 1 {
                return Err(Error::unsupported(
                    "qualified index names are not implemented",
                ));
            }
            let columns = create
                .columns
                .iter()
                .map(|column| {
                    if column.asc.is_some()
                        || column.nulls_first.is_some()
                        || column.with_fill.is_some()
                    {
                        return Err(Error::unsupported(
                            "index column options are not implemented",
                        ));
                    }
                    match &column.expr {
                        Expr::Identifier(name) => ident(&name.value),
                        _ => Err(Error::unsupported("index expressions are not implemented")),
                    }
                })
                .collect::<Result<Vec<_>>>()?;
            let extracted = extracted_index()?;
            let options = if extracted.fulltext {
                if create.using.is_some() || create.unique {
                    return Err(Error::unsupported(
                        "FULLTEXT index algorithm/UNIQUE options are not implemented",
                    ));
                }
                crate::schema::bind_fulltext_options(extracted)?
            } else {
                crate::schema::bind_index_options(
                    create.using.as_ref().map(|using| using.value.as_str()),
                    &[],
                    Some(extracted),
                )?
            };
            supported(
                &statement,
                format!(
                    "CREATE {}INDEX {name} ON {}{} ({})",
                    if create.unique { "UNIQUE " } else { "" },
                    create.table_name,
                    create
                        .using
                        .as_ref()
                        .map(|using| format!(" USING {using}"))
                        .unwrap_or_default(),
                    create
                        .columns
                        .iter()
                        .map(ToString::to_string)
                        .collect::<Vec<_>>()
                        .join(", ")
                ),
            )?;
            Ok(Command::CreateIndex(
                create.table_name.clone(),
                ident(&name.0[0].value)?,
                columns,
                create.unique,
                options,
            ))
        }
        Statement::AlterTable {
            name,
            if_exists: false,
            only: false,
            operations,
            location: None,
            on_cluster: None,
        } if !operations.is_empty() && count == 0 => {
            // As for CREATE, only the cloned shape may lose COMMENT values.
            // The original column definitions below retain their actual text.
            let mut shape = statement.clone();
            if let Statement::AlterTable { operations, .. } = &mut shape {
                for operation in operations {
                    match operation {
                        AlterTableOperation::AddColumn { column_def, .. } => {
                            clear_comment_values(column_def);
                        }
                        AlterTableOperation::ModifyColumn { options, .. } => {
                            for option in options {
                                if let ColumnOption::Comment(value) = option {
                                    value.clear();
                                }
                            }
                        }
                        _ => {}
                    }
                }
            }
            let Statement::AlterTable {
                operations: shape_operations,
                ..
            } = &shape
            else {
                unreachable!()
            };
            let canonical = format!(
                "ALTER TABLE {name} {}",
                shape_operations
                    .iter()
                    .map(|operation| {
                        if let Some(name) = alter_drop_index_name(operation) {
                            format!("DROP INDEX {}", Ident::with_quote('`', name.value.clone()))
                        } else if let Some(name) = alter_drop_foreign_key_name(operation) {
                            format!(
                                "DROP FOREIGN KEY {}",
                                Ident::with_quote('`', name.value.clone())
                            )
                        } else {
                            operation.to_string()
                        }
                    })
                    .collect::<Vec<_>>()
                    .join(", ")
            );
            supported(&shape, canonical)?;
            let bind_column = |column_def: &ColumnDef| -> Result<(Field, bool, Vec<Index>)> {
                let Statement::CreateTable(mut create) =
                    parse("CREATE TABLE __mors_add (__mors_column INT)")?
                else {
                    return Err(bad("invalid column definition"));
                };
                // Reuse the AST itself: Display can alter string escaping.
                create.columns = vec![column_def.clone()];
                let mut parsed = schema(&create, !check_shape, &[])?;
                let mut field = parsed.fields.remove(0);
                if !check_shape {
                    crate::default_expr::bind_column(column_def, &mut field)?;
                }
                Ok((field, !parsed.primary.is_empty(), parsed.indexes))
            };
            let mut bound = Vec::with_capacity(operations.len());
            for operation in operations {
                let operation = match operation {
                    AlterTableOperation::DropPrimaryKey => AlterOperation::DropPrimary,
                    AlterTableOperation::AddConstraint(TableConstraint::PrimaryKey {
                        columns,
                        index_type: None,
                        index_options,
                        characteristics: None,
                        ..
                    }) if index_options.is_empty() => AlterOperation::AddPrimary(
                        columns.iter().map(|column| column.value.clone()).collect(),
                    ),
                    AlterTableOperation::AddConstraint(
                        constraint @ TableConstraint::ForeignKey { .. },
                    ) => AlterOperation::AddForeignKey(constraint.clone()),
                    AlterTableOperation::AddConstraint(TableConstraint::Index {
                        name: Some(index_name),
                        index_type,
                        columns,
                        ..
                    }) if operations.len() == 1 => {
                        let algorithm = index_type.as_ref().map(ToString::to_string);
                        let options = crate::schema::bind_index_options(
                            algorithm.as_deref(),
                            &[],
                            Some(extracted_index()?),
                        )?;
                        return Ok(Command::CreateIndex(
                            name.clone(),
                            ident(&index_name.value)?,
                            columns.iter().map(|column| column.value.clone()).collect(),
                            false,
                            options,
                        ));
                    }
                    AlterTableOperation::AddConstraint(TableConstraint::FulltextOrSpatial {
                        fulltext: true,
                        opt_index_name,
                        columns,
                        ..
                    }) if operations.len() == 1 => {
                        let index_name = opt_index_name
                            .as_ref()
                            .or_else(|| columns.first())
                            .ok_or_else(|| {
                                Error::unsupported("FULLTEXT index requires a column")
                            })?;
                        let mut options = crate::schema::bind_fulltext_options(extracted_index()?)?;
                        options.generated = opt_index_name.is_none();
                        return Ok(Command::CreateIndex(
                            name.clone(),
                            ident(&index_name.value)?,
                            columns.iter().map(|column| column.value.clone()).collect(),
                            false,
                            options,
                        ));
                    }
                    AlterTableOperation::AddConstraint(TableConstraint::Unique {
                        index_name: Some(index_name),
                        index_type,
                        columns,
                        index_options,
                        characteristics: None,
                        nulls_distinct: NullsDistinctOption::None,
                        ..
                    }) if operations.len() == 1 => {
                        let algorithm = index_type.as_ref().map(ToString::to_string);
                        let options = crate::schema::bind_index_options(
                            algorithm.as_deref(),
                            index_options,
                            Some(extracted_index()?),
                        )?;
                        return Ok(Command::CreateIndex(
                            name.clone(),
                            ident(&index_name.value)?,
                            columns.iter().map(|column| column.value.clone()).collect(),
                            true,
                            options,
                        ));
                    }
                    operation if alter_drop_index_name(operation).is_some() => {
                        let name = alter_drop_index_name(operation).expect("drop index marker");
                        AlterOperation::DropIndex(ident(&name.value)?)
                    }
                    operation if alter_drop_foreign_key_name(operation).is_some() => {
                        let name = alter_drop_foreign_key_name(operation)
                            .expect("drop foreign-key marker");
                        AlterOperation::DropForeignKey(ident(&name.value)?)
                    }
                    AlterTableOperation::DropColumn {
                        column_name,
                        if_exists: false,
                        cascade: false,
                    } => AlterOperation::DropColumn(crate::schema::column_ident(column_name)?),
                    AlterTableOperation::RenameColumn {
                        old_column_name,
                        new_column_name,
                    } => AlterOperation::RenameColumn(
                        crate::schema::column_ident(old_column_name)?,
                        crate::schema::column_ident(new_column_name)?,
                    ),
                    AlterTableOperation::ModifyColumn {
                        col_name,
                        data_type,
                        options,
                        column_position,
                    } => {
                        let column_def = ColumnDef {
                            name: col_name.clone(),
                            data_type: data_type.clone(),
                            collation: None,
                            options: options
                                .iter()
                                .cloned()
                                .map(|option| ColumnOptionDef { name: None, option })
                                .collect(),
                        };
                        let (field, primary, indexes) = bind_column(&column_def)?;
                        let default_null = options.iter().any(|option| {
                            matches!(option, ColumnOption::Default(expr)
                                if crate::schema::is_null_literal(expr))
                        });
                        AlterOperation::ModifyColumn {
                            column: crate::schema::column_ident(col_name)?,
                            field: Box::new(field),
                            position: column_position.clone(),
                            primary,
                            default_null,
                            indexes,
                        }
                    }
                    AlterTableOperation::AddColumn {
                        if_not_exists: false,
                        column_def,
                        column_position,
                        ..
                    } => {
                        let (field, primary, indexes) = bind_column(column_def)?;
                        if (!field.nullable && field.default.is_none())
                            || field.auto_increment
                            || primary
                            || !indexes.is_empty()
                        {
                            return Err(Error::unsupported(
                                "ADD COLUMN requires a nullable column or a non-null literal default, without other constraints",
                            ));
                        }
                        AlterOperation::AddColumn(Box::new(field), column_position.clone())
                    }
                    _ => {
                        return Err(Error::unsupported(
                            "ALTER TABLE operation is not implemented",
                        ));
                    }
                };
                bound.push(operation);
            }
            Ok(Command::Alter(name.clone(), bound))
        }
        Statement::CreateView { name, query, .. } if count == 0 => {
            supported(&statement, format!("CREATE VIEW {name} AS {query}"))?;
            if crate::aggregate::requires_group_plan(query) {
                return Err(Error::unsupported(
                    "stored views using MEDIAN, statistical or bitwise aggregates are not implemented",
                ));
            }
            match classify(Statement::Query(query.clone()), count, check_shape)? {
                Command::Select(query, 0)
                    if !crate::series::uses(&query)
                        && matches!(query.body.as_ref(), SetExpr::Select(select) if select.distinct.is_none()) =>
                {
                    Ok(Command::CreateView(name.clone(), query, String::new()))
                }
                _ => Err(Error::unsupported("view query is not implemented")),
            }
        }
        Statement::Drop {
            object_type: ObjectType::Database,
            if_exists,
            names,
            ..
        } if names.len() == 1 && names[0].0.len() == 1 => {
            supported(
                &statement,
                format!(
                    "DROP DATABASE {}{}",
                    if *if_exists { "IF EXISTS " } else { "" },
                    names[0]
                ),
            )?;
            Ok(Command::DropDatabase(
                ident(&names[0].0[0].value)?,
                *if_exists,
            ))
        }
        Statement::Drop {
            object_type: ObjectType::Table,
            if_exists,
            names,
            ..
        } if !names.is_empty() => {
            supported(
                &statement,
                format!(
                    "DROP TABLE {}{}",
                    if *if_exists { "IF EXISTS " } else { "" },
                    join(names)
                ),
            )?;
            if names.len() == 1 {
                Ok(Command::Drop(names[0].clone(), *if_exists))
            } else {
                Ok(Command::DropMany(names.clone(), *if_exists))
            }
        }
        Statement::Drop {
            object_type: ObjectType::View,
            if_exists,
            names,
            ..
        } if names.len() == 1 => {
            supported(
                &statement,
                format!(
                    "DROP VIEW {}{}",
                    if *if_exists { "IF EXISTS " } else { "" },
                    names[0]
                ),
            )?;
            Ok(Command::DropView(names[0].clone(), *if_exists))
        }
        Statement::Truncate {
            table_names, table, ..
        } if table_names.len() == 1 => {
            let name = &table_names[0].name;
            supported(
                &statement,
                format!("TRUNCATE {}{name}", if *table { "TABLE " } else { "" }),
            )?;
            Ok(Command::Truncate(name.clone()))
        }
        Statement::Insert(insert) => {
            if insert.ignore && insert.on.is_some() {
                return Err(Error::unsupported(
                    "INSERT IGNORE with a conflict clause is not implemented",
                ));
            }
            let source = insert
                .source
                .as_ref()
                .ok_or_else(|| Error::unsupported("INSERT requires a source"))?;
            let cols = if insert.columns.is_empty() {
                String::new()
            } else {
                format!(" ({})", join(&insert.columns))
            };
            // Unwrap only a plain grouping of the SELECT. Check the original
            // spelling below, and keep LIMIT / ORDER BY on the inner query.
            let mut input = source;
            while let SetExpr::Query(inner) = input.body.as_ref() {
                let mut outer = (**input).clone();
                *outer.body = SetExpr::Select(Box::new(empty_select()));
                if outer != bare_query(SetExpr::Select(Box::new(empty_select())))
                    || matches!(inner.body.as_ref(), SetExpr::Values(_))
                {
                    return Err(Error::unsupported("INSERT source is not implemented"));
                }
                input = inner;
            }
            let source_sql = match input.body.as_ref() {
                SetExpr::Values(values) => {
                    for value in values.rows.iter().flatten() {
                        if !crate::schema::is_default(value) {
                            validate_expr(value, None)?;
                        }
                    }
                    format!(
                        "VALUES {}",
                        values
                            .rows
                            .iter()
                            .map(|r| format!("({})", join(r)))
                            .collect::<Vec<_>>()
                            .join(", ")
                    )
                }
                SetExpr::Select(_) => {
                    match classify(Statement::Query(input.clone()), count, check_shape)? {
                        Command::Select(..) => (),
                        _ => return Err(Error::unsupported("INSERT source is not implemented")),
                    }
                    source.to_string()
                }
                _ => return Err(Error::unsupported("INSERT source is not implemented")),
            };
            let on_duplicate = match &insert.on {
                None => String::new(),
                Some(OnInsert::DuplicateKeyUpdate(assignments)) => {
                    format!(" ON DUPLICATE KEY UPDATE {}", join(assignments))
                }
                _ => {
                    return Err(Error::unsupported(
                        "INSERT conflict clause is not implemented",
                    ));
                }
            };
            if insert.replace_into && (insert.ignore || insert.on.is_some()) {
                return Err(Error::unsupported(
                    "REPLACE with conflict or IGNORE clauses is not implemented",
                ));
            }
            let canonical = if insert.replace_into {
                format!(
                    "REPLACE {}{}{} {source_sql}",
                    if insert.into { "INTO " } else { "" },
                    insert.table_name,
                    cols
                )
            } else {
                format!(
                    "INSERT {}{}{}{} {source_sql}{on_duplicate}",
                    if insert.ignore { "IGNORE " } else { "" },
                    if insert.into { "INTO " } else { "" },
                    insert.table_name,
                    cols
                )
            };
            supported(&statement, canonical)?;
            let mut insert = insert.clone();
            insert.source = Some(input.clone());
            Ok(Command::Insert(insert, count))
        }
        Statement::Update {
            table,
            assignments,
            from,
            selection,
            returning,
            ..
        } => {
            if multi_update(&statement) {
                let query = update_query_table(table, from.as_ref());
                validate_from(std::slice::from_ref(&query), check_shape)?;
            } else {
                relation(table)?;
            }
            let mut limit: Option<Box<Expr>> = None;
            let mut order_by = Vec::new();
            for item in returning.as_deref().unwrap_or_default() {
                let SelectItem::ExprWithAlias { expr, alias } = item else {
                    return Err(Error::unsupported(
                        "UPDATE RETURNING or clause is not implemented",
                    ));
                };
                if alias.quote_style != Some('[') {
                    return Err(Error::unsupported(
                        "UPDATE RETURNING or clause is not implemented",
                    ));
                }
                if alias.value == UPDATE_LIMIT_MARKER {
                    if limit.replace(Box::new(expr.clone())).is_some() {
                        return Err(Error::unsupported("duplicate UPDATE LIMIT"));
                    }
                    continue;
                }
                let (marker, nulls_first) = if let Some(marker) =
                    alias.value.strip_suffix(UPDATE_ORDER_NULLS_FIRST_SUFFIX)
                {
                    (marker, Some(true))
                } else if let Some(marker) =
                    alias.value.strip_suffix(UPDATE_ORDER_NULLS_LAST_SUFFIX)
                {
                    (marker, Some(false))
                } else {
                    (alias.value.as_str(), None)
                };
                let asc = match marker {
                    UPDATE_ORDER_MARKER => None,
                    UPDATE_ORDER_ASC_MARKER => Some(true),
                    UPDATE_ORDER_DESC_MARKER => Some(false),
                    _ => {
                        return Err(Error::unsupported(
                            "UPDATE RETURNING or clause is not implemented",
                        ));
                    }
                };
                order_by.push(OrderByExpr {
                    expr: expr.clone(),
                    asc,
                    nulls_first,
                    with_fill: None,
                });
            }
            let from_clause = from
                .as_ref()
                .map_or_else(String::new, |from| format!(" FROM {from}"));
            let order_clause = if order_by.is_empty() {
                String::new()
            } else {
                format!(" ORDER BY {}", join(&order_by))
            };
            let canonical = format!(
                "UPDATE {table} SET {}{}{}{}{}",
                join(assignments),
                from_clause,
                where_clause(selection),
                order_clause,
                limit
                    .as_deref()
                    .map_or_else(String::new, |limit| format!(" LIMIT {limit}"))
            );
            supported(&statement, canonical)?;
            let mut statement = statement.clone();
            let Statement::Update { returning, .. } = &mut statement else {
                unreachable!()
            };
            *returning = None;
            Ok(Command::Update(Box::new(statement), limit, order_by, count))
        }
        Statement::Delete(delete) => {
            let FromTable::WithFromKeyword(tables) = &delete.from else {
                return Err(Error::unsupported("DELETE requires FROM"));
            };
            if projected_delete(delete) {
                if delete.returning.is_some()
                    || !delete.order_by.is_empty()
                    || delete.limit.is_some()
                {
                    return Err(Error::unsupported(
                        "multi-table DELETE with RETURNING, ORDER BY or LIMIT is not implemented",
                    ));
                }
                if let Some(sources) = &delete.using {
                    if !delete.tables.is_empty() || tables.len() > MAX_JOIN_SOURCES {
                        return Err(Error::unsupported("invalid DELETE USING target list"));
                    }
                    for table in tables {
                        relation(table)?;
                        if !matches!(&table.relation, TableFactor::Table { alias: None, with_hints, .. } if with_hints.is_empty())
                        {
                            return Err(Error::unsupported(
                                "DELETE USING targets require plain table names",
                            ));
                        }
                    }
                    validate_from(sources, check_shape)?;
                } else {
                    validate_from(tables, check_shape)?;
                }
                return Ok(Command::Delete(delete.clone(), count));
            }
            let [table] = tables.as_slice() else {
                return Err(Error::unsupported(
                    "multi-table DELETE requires explicit targets and sources",
                ));
            };
            relation(table)?;
            supported(
                &statement,
                format!(
                    "DELETE FROM {}{}{}{}",
                    table,
                    where_clause(&delete.selection),
                    if delete.order_by.is_empty() {
                        String::new()
                    } else {
                        format!(" ORDER BY {}", join(&delete.order_by))
                    },
                    delete
                        .limit
                        .as_ref()
                        .map_or_else(String::new, |limit| format!(" LIMIT {limit}"))
                ),
            )?;
            Ok(Command::Delete(delete.clone(), count))
        }
        Statement::Query(query) => classify_query(query, count, check_shape),
        Statement::ShowDatabases {
            terse: false,
            history: false,
            show_options: options,
        } if count == 0 => {
            let (database, filter) = show_options(options, true)?;
            Ok(Command::Show(true, database, filter))
        }
        Statement::ShowTables {
            terse: false,
            history: false,
            extended: false,
            full: false,
            external: false,
            show_options: options,
        } if count == 0 => {
            let (database, filter) = show_options(options, false)?;
            Ok(Command::Show(false, database, filter))
        }
        _ => Err(Error::unsupported("SQL statement is not implemented")),
    }
}
