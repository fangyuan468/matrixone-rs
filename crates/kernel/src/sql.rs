mod bind_params;
mod classify;
mod command;
mod cte;
mod dialect;
mod executable_comment;
mod frontend;
mod normalize;
mod parse;
mod relation;
mod snapshot;
#[cfg(test)]
mod tests;

pub(crate) use bind_params::{has_group_keys, materialize_group_parameters};
pub(crate) use classify::validate_subquery;
pub(crate) use command::{
    AlterOperation, BranchConflict, BranchOutput, BranchRelation, Command, RankMode,
    SnapshotTarget, bare_query, empty_select,
};
pub(crate) use cte::{ReadSelectCtes, cte_check_input, cte_check_queries, flatten_select};
pub(crate) use dialect::tokenize;
pub(crate) use executable_comment::expand as executable_comment_sql;
pub(crate) use frontend::{
    EarlyRoute, PreparsedSql, TokenizedSql, is_session_integer_assignment,
    session_assignment_scope, session_integer_target,
};
pub(crate) use normalize::rank_mode;
pub(crate) use parse::{parse, parse_legacy};
pub(crate) use relation::{
    aliased_schema, derived_source, has_derived, has_derived_source, is_multi, multi_update,
    projected_delete, projected_update, projected_write, relation, select_lock_mode,
    shared_select_source, sources, subquery_body, update_query_table, update_sources,
    validate_except_quantifier, validate_index_hints,
};
pub(crate) use snapshot::{has_snapshot_sources, is_snapshot_show, validate_legacy_snapshot_query};

use crate::context::GroupBindings;
use crate::types::*;
use bind_params::{Bind, BoundParameters, group_parameter_output};
use classify::{classify_snapshot_select, classify_with_index_options};
use cte::{
    bind_captured_ctes, capture_read_ctes, lower_nonrecursive_with_capture,
    validate_cte_parameter_order,
};
use parse::{drop_index, parse_details, show_index};
use relation::{
    normalize_dual, normalize_dual_sources, validate_nested_select_locks, validate_select_locks,
};
pub(crate) use snapshot::read_point;
use snapshot::{parse_snapshot_statement, reject_native_table_versions};
use sqlparser::ast::*;
use sqlparser::dialect::MySqlDialect;
use sqlparser::keywords::Keyword;
use sqlparser::parser::Parser;
use sqlparser::tokenizer::{Token, Whitespace};
use std::collections::BTreeMap;
use std::ops::ControlFlow;

/// MatrixOne source annotations describe the submitted SQL. Special statement
/// handlers need its first token, while history and result capture need the
/// original annotated text.
pub(crate) fn without_source_tag(sql: &str) -> &str {
    let Some((tag, statement)) = sql
        .trim_start()
        .strip_prefix("/*")
        .and_then(|body| body.split_once("*/"))
    else {
        return sql;
    };
    if source_tag(tag) {
        statement.trim_start()
    } else {
        sql
    }
}

fn source_tag(tag: &str) -> bool {
    ["cloud_nonuser", "cloud_user", "save_result"]
        .iter()
        .any(|known| tag.trim().eq_ignore_ascii_case(known))
}

/// Preserve original spelling. Use token locations so marker-like text in a
/// quoted name and semicolons inside comments are ordinary statement bytes.
pub(crate) fn database_source(sql: &str) -> Result<String> {
    if !sql.contains("/*") && !sql.contains(';') {
        return Ok(sql.trim().to_owned());
    }
    let mut out = String::new();
    let mut copied = 0;
    let mut chars = sql.char_indices();
    let (mut line, mut column) = (1, 1);
    for token in tokenize(sql, false)? {
        let delimiter = token.token == Token::SemiColon;
        if !delimiter
            && !matches!(&token.token, Token::Whitespace(Whitespace::MultiLineComment(body)) if source_tag(body))
        {
            continue;
        }
        let location = token.span.start;
        let pos = loop {
            let (pos, ch) = chars
                .next()
                .ok_or_else(|| bad("invalid database SQL location"))?;
            let at_start = (line, column) == (location.line, location.column);
            if ch == '\n' {
                line += 1;
                column = 1;
            } else {
                column += 1;
            }
            if at_start {
                break pos;
            }
        };
        out.push_str(&sql[copied..pos]);
        if delimiter {
            return Ok(out.trim().to_owned());
        }
        copied = pos
            + sql[pos..]
                .find("*/")
                .ok_or_else(|| bad("invalid source annotation"))?
            + 2;
    }
    out.push_str(&sql[copied..]);
    Ok(out.trim().to_owned())
}

pub(crate) fn compile(sql: &str, params: &[Cell], prepare: bool) -> Result<Command> {
    compile_with_legacy_strings(sql, params, prepare, false, None, None, None)
}

#[cfg(test)]
pub(crate) fn compile_with_ctes(
    sql: &str,
    params: &[Cell],
    prepare: bool,
) -> Result<(Command, Option<ReadSelectCtes>)> {
    let (command, ctes, _) = compile_for_session(sql, params, prepare, true, None)?;
    Ok((command, ctes))
}

pub(crate) fn compile_for_session(
    sql: &str,
    params: &[Cell],
    prepare: bool,
    capture_ctes: bool,
    rewrites: Option<(&str, &BTreeMap<String, Query>)>,
) -> Result<(Command, Option<ReadSelectCtes>, GroupBindings)> {
    let mut ctes = None;
    let mut sources = GroupBindings::default();
    let command = compile_with_legacy_strings(
        sql,
        params,
        prepare,
        false,
        rewrites,
        capture_ctes.then_some(&mut ctes),
        Some(&mut sources),
    )?;
    Ok((command, ctes, sources))
}

pub(crate) fn apply_rewrites(
    statement: &mut Statement,
    database: &str,
    rules: &BTreeMap<String, Query>,
) -> Result<()> {
    if rules.is_empty() || !matches!(statement, Statement::Query(_)) {
        return Ok(());
    }
    rewrite_relations(statement, database, rules)
}

fn rewrite_relations(
    ast: &mut impl VisitMut,
    database: &str,
    rules: &BTreeMap<String, Query>,
) -> Result<()> {
    struct Apply<'a> {
        database: &'a str,
        rules: &'a BTreeMap<String, Query>,
    }
    impl VisitorMut for Apply<'_> {
        type Break = Error;
        fn post_visit_table_factor(&mut self, factor: &mut TableFactor) -> ControlFlow<Error> {
            let TableFactor::Table {
                name,
                alias,
                args: None,
                with_hints,
                version: None,
                with_ordinality: false,
                partitions,
                json_path: None,
            } = factor
            else {
                return ControlFlow::Continue(());
            };
            if !with_hints.is_empty() {
                return ControlFlow::Break(Error::unsupported(
                    "index hints with relation rewrites are not implemented",
                ));
            }
            if !partitions.is_empty() {
                return ControlFlow::Continue(());
            }
            let qualified = match crate::schema::table_name(name, self.database) {
                Ok(name) => name,
                Err(error) => return ControlFlow::Break(error),
            };
            let Some(rule) = self.rules.get(&qualified) else {
                return ControlFlow::Continue(());
            };
            if crate::expr::contains_volatile_scalar(rule)
                || crate::aggregate::requires_group_plan(rule)
            {
                return ControlFlow::Break(Error::unsupported("function is not implemented"));
            }
            let alias = alias.clone().or_else(|| {
                name.0.last().cloned().map(|name| TableAlias {
                    name,
                    columns: Vec::new(),
                })
            });
            *factor = TableFactor::Derived {
                lateral: false,
                subquery: Box::new(rule.clone()),
                alias,
            };
            ControlFlow::Continue(())
        }
    }
    match ast.visit(&mut Apply { database, rules }) {
        ControlFlow::Continue(()) => Ok(()),
        ControlFlow::Break(error) => Err(error),
    }
}

pub(crate) fn prepare_session_expression(
    expression: &mut Expr,
    database: &str,
    rules: Option<&BTreeMap<String, Query>>,
) -> Result<()> {
    reject_native_table_versions(expression)?;
    validate_nested_select_locks(expression, None)?;
    if let Some(rules) = rules.filter(|rules| !rules.is_empty()) {
        rewrite_relations(expression, database, rules)?;
    }
    normalize_dual_sources(expression)?;
    let mut bind = Bind {
        parameter_output: BoundParameters::Values,
        params: &[],
        count: 0,
        prepare: false,
        shape: false,
        cte_check: false,
    };
    match VisitMut::visit(expression, &mut bind) {
        ControlFlow::Continue(()) => Ok(()),
        ControlFlow::Break(error) => Err(error),
    }
}

pub(crate) fn compile_stored(sql: &str, prepare: bool) -> Result<Command> {
    compile_with_legacy_strings(sql, &[], prepare, true, None, None, None)
}

fn compile_with_legacy_strings(
    sql: &str,
    params: &[Cell],
    prepare: bool,
    legacy: bool,
    rewrites: Option<(&str, &BTreeMap<String, Query>)>,
    captured: Option<&mut Option<ReadSelectCtes>>,
    group_bindings: Option<&mut GroupBindings>,
) -> Result<Command> {
    if sql.len() > MAX_SQL_REQUEST {
        return Err(Error::resource("SQL exceeds 4 MiB"));
    }
    if let Some(command) = parse_snapshot_statement(sql, legacy)? {
        if !params.is_empty() {
            return Err(bad("parameter count mismatch"));
        }
        return Ok(command);
    }
    if crate::load::has_statement_prefix(sql) {
        let tokens = tokenize(sql, legacy).map_err(|_| bad("invalid LOAD DATA statement"))?;
        if !params.is_empty() {
            return Err(bad("parameter count mismatch"));
        }
        return crate::load::parse(tokens).map(Command::Load);
    }
    let (mut statement, extracted_index_options, wide_auto_increment_start, snapshot_syntax) =
        match parse_details(sql, legacy) {
            Ok(parsed) => parsed,
            Err(error) => {
                if let Some(command) = drop_index(sql)? {
                    if !params.is_empty() {
                        return Err(bad("parameter count mismatch"));
                    }
                    return Ok(command);
                }
                return Err(error);
            }
        };
    if !snapshot_syntax {
        reject_native_table_versions(&statement)?;
    }
    validate_select_locks(&statement)?;
    let original = if captured.is_some() && !prepare && !legacy && !snapshot_syntax {
        match &statement {
            Statement::Query(query) if query.with.is_some() => Some(statement.clone()),
            _ => None,
        }
    } else {
        None
    };
    let mut retained = None;
    let mut marked_checks = None;
    if !legacy {
        marked_checks = validate_cte_parameter_order(&statement, original.is_some())?;
        if original.is_some()
            && let Statement::Query(query) = &statement
        {
            retained = capture_read_ctes(query)?;
        }
        if let Some(ctes) = &mut retained {
            statement = Statement::Query(Box::new(
                ctes.expanded
                    .take()
                    .expect("capture retains the lowered query"),
            ));
        } else {
            lower_nonrecursive_with_capture(&mut statement, None, true, None)?;
        }
    }
    if !matches!(statement, Statement::Query(_)) {
        struct IndexHints;
        impl Visitor for IndexHints {
            type Break = Error;
            fn pre_visit_table_factor(&mut self, factor: &TableFactor) -> ControlFlow<Error> {
                if matches!(factor, TableFactor::Table { with_hints, .. } if !with_hints.is_empty())
                {
                    ControlFlow::Break(Error::unsupported("index hints require a SELECT statement"))
                } else {
                    ControlFlow::Continue(())
                }
            }
        }
        if let ControlFlow::Break(error) = statement.visit(&mut IndexHints) {
            return Err(error);
        }
    }
    if let Some((database, rules)) = rewrites {
        apply_rewrites(&mut statement, database, rules)?;
    }
    if crate::variables::in_statement(&statement)
        && !matches!(
            statement,
            Statement::Query(_)
                | Statement::Insert(_)
                | Statement::Update { .. }
                | Statement::Delete(_)
        )
    {
        return Err(Error::unsupported(
            "user variable expressions outside live queries and DML are not implemented",
        ));
    }
    if matches!(&statement, Statement::ShowVariable { variable }
        if variable.first().is_some_and(|name| ["INDEX", "INDEXES", "KEYS"]
            .iter().any(|index| crate::schema::name_eq(&name.value, index))))
        && let Some(name) = show_index(sql)?
    {
        if !params.is_empty() {
            return Err(bad("parameter count mismatch"));
        }
        return Ok(Command::ShowIndex(name));
    }
    if matches!(
        statement,
        Statement::ShowDatabases { .. } | Statement::ShowTables { .. }
    ) {
        // sqlparser can consume modifiers that do not survive in its SHOW AST.
        // Accept only the two explicit prefixes before interpreting the options.
        let tokens = tokenize(sql, legacy)?;
        if tokens.iter().any(|token| {
            matches!(&token.token,
            Token::Whitespace(Whitespace::MultiLineComment(comment)) if comment.starts_with('!'))
        }) {
            return Err(Error::unsupported(
                "executable comments are not implemented",
            ));
        }
        let dialect = MySqlDialect {};
        let mut parser = Parser::new(&dialect).with_tokens_with_locations(tokens);
        let keyword = if matches!(statement, Statement::ShowDatabases { .. }) {
            Keyword::DATABASES
        } else {
            Keyword::TABLES
        };
        if !parser.parse_keyword(Keyword::SHOW) || !parser.parse_keyword(keyword) {
            return Err(Error::unsupported("SHOW modifier is not implemented"));
        }
    }
    // CTAS parameters belong to its SELECT. Keep the existing rejection for
    // column definitions and table options without rejecting that source query.
    if let Statement::CreateTable(create) = &statement {
        let mut definitions = create.clone();
        definitions.query = None;
        struct DefinitionParameters;
        impl Visitor for DefinitionParameters {
            type Break = ();

            fn pre_visit_expr(&mut self, expr: &Expr) -> ControlFlow<()> {
                if matches!(expr, Expr::Value(Value::Placeholder(_))) {
                    ControlFlow::Break(())
                } else {
                    ControlFlow::Continue(())
                }
            }
        }
        if definitions.visit(&mut DefinitionParameters).is_break() {
            return Err(Error::unsupported(
                "parameters in CREATE TABLE are not implemented",
            ));
        }
    }
    // Binding replaces parameters with values. A bare grouping/sort parameter
    // must not become a positional column reference after that replacement.
    struct AggregateParameters(bool);
    impl Visitor for AggregateParameters {
        type Break = ();
        fn pre_visit_query(&mut self, query: &Query) -> ControlFlow<()> {
            if let SetExpr::Select(select) = query.body.as_ref()
                && crate::aggregate::needed(query)
                && (matches!(&select.group_by, GroupByExpr::Expressions(keys, _) if keys.iter().any(|e| matches!(e, Expr::Value(Value::Placeholder(_)))))
                    || query.order_by.as_ref().is_some_and(|order| {
                        order
                            .exprs
                            .iter()
                            .any(|e| matches!(e.expr, Expr::Value(Value::Placeholder(_))))
                    }))
            {
                self.0 = true;
            }
            ControlFlow::Continue(())
        }
    }
    let mut aggregate_parameters = AggregateParameters(false);
    let _ = statement.visit(&mut aggregate_parameters);
    if aggregate_parameters.0 {
        return Err(Error::unsupported(
            "bare GROUP BY/ORDER BY parameters in aggregate queries are not implemented",
        ));
    }
    struct DistinctOrderParameters(bool);
    impl Visitor for DistinctOrderParameters {
        type Break = ();
        fn pre_visit_query(&mut self, query: &Query) -> ControlFlow<()> {
            if matches!(query.body.as_ref(), SetExpr::Select(select) if select.distinct.is_some())
                && query.order_by.as_ref().is_some_and(|order| {
                    order
                        .exprs
                        .iter()
                        .any(|item| matches!(item.expr, Expr::Value(Value::Placeholder(_))))
                })
            {
                self.0 = true;
            }
            ControlFlow::Continue(())
        }
    }
    let mut distinct_parameters = DistinctOrderParameters(false);
    let _ = statement.visit(&mut distinct_parameters);
    if distinct_parameters.0 {
        return Err(Error::unsupported(
            "bare ORDER BY parameters in DISTINCT queries are not implemented",
        ));
    }
    if let Statement::Delete(delete) = &mut statement {
        for order in &mut delete.order_by {
            if matches!(order.expr, Expr::Value(Value::Placeholder(_))) {
                // A bound integer parameter is a constant, not a column ordinal.
                order.expr = Expr::Nested(Box::new(order.expr.clone()));
            }
        }
    }
    let mut shape = statement.clone();
    let mut shape_bind = Bind {
        parameter_output: BoundParameters::Values,
        params: &[],
        count: 0,
        prepare: true,
        shape: true,
        cte_check: false,
    };
    if let ControlFlow::Break(error) = VisitMut::visit(&mut shape, &mut shape_bind) {
        return Err(error);
    }
    if snapshot_syntax {
        classify_snapshot_select(shape, shape_bind.count, true)?;
    } else {
        classify_with_index_options(
            shape,
            shape_bind.count,
            true,
            &extracted_index_options,
            wide_auto_increment_start,
        )?;
    }
    if !legacy {
        normalize_dual(&mut statement)?;
    }
    if prepare {
        crate::labels::preserve_parameter_headings(&mut statement);
    }
    let parameter_output =
        group_parameter_output(&mut statement, group_bindings, &shape_bind, prepare)?;
    let mut bind = Bind {
        parameter_output,
        params,
        count: 0,
        prepare,
        shape: false,
        cte_check: false,
    };
    if let ControlFlow::Break(error) = VisitMut::visit(&mut statement, &mut bind) {
        return Err(error);
    }
    if !prepare {
        struct NullMathScale;
        impl Visitor for NullMathScale {
            type Break = Error;

            fn pre_visit_expr(&mut self, expr: &Expr) -> ControlFlow<Error> {
                let Expr::Function(function) = expr else {
                    return ControlFlow::Continue(());
                };
                let name = function.name.to_string().to_ascii_lowercase();
                if !matches!(
                    name.as_str(),
                    "round" | "ceil" | "ceiling" | "floor" | "truncate"
                ) {
                    return ControlFlow::Continue(());
                }
                let Ok(values) = crate::bind::args(function) else {
                    return ControlFlow::Continue(());
                };
                if values.len() == 2
                    && let Err(error) = crate::scalar_math::validate_null_scale(&name, values[1])
                {
                    return ControlFlow::Break(error);
                }
                ControlFlow::Continue(())
            }
        }
        // Preparation replaces placeholders with NULL for inference. Check
        // actual statements after binding so empty relations cannot skip it.
        if let ControlFlow::Break(error) = statement.visit(&mut NullMathScale) {
            return Err(error);
        }
    }
    let count = bind.count;
    if !prepare && count != params.len() {
        return Err(bad("parameter count mismatch"));
    }
    if snapshot_syntax {
        return classify_snapshot_select(statement, count, false);
    }
    let mut command = classify_with_index_options(
        statement,
        count,
        false,
        &extracted_index_options,
        wide_auto_increment_start,
    )?;
    if let Command::CreateView(_, _, source) = &mut command {
        let sql = sql.trim();
        *source = format!("{};", sql.strip_suffix(';').unwrap_or(sql).trim_end());
    }
    if matches!(command, Command::Select(..))
        && let (Some(output), Some(original), Some(ctes)) = (captured, original, retained)
    {
        // Ordinary compilation remains authoritative for errors and counts.
        *output = bind_captured_ctes(ctes, original, params, marked_checks);
    }
    Ok(command)
}
