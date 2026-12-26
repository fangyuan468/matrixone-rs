use super::command::{BranchConflict, BranchOutput, BranchRelation, Command, SnapshotTarget};
use super::dialect::tokenize;
use crate::schema::ident;
use crate::types::*;
use sqlparser::ast::*;
use sqlparser::dialect::MySqlDialect;
use sqlparser::parser::Parser;
use sqlparser::tokenizer::{Span, Token, TokenWithSpan, Tokenizer};
use std::collections::BTreeMap;
use std::ops::ControlFlow;

fn snapshot_literal(token: &Token) -> Option<String> {
    match token {
        Token::SingleQuotedString(value) | Token::DoubleQuotedString(value) => Some(value.clone()),
        Token::Word(word) => Some(word.value.clone()),
        _ => None,
    }
}

// Match the source token by its span. Traversal order and repeated table names
// cannot identify which occurrence in a SELECT carried the suffix.
pub(super) fn normalize_snapshot_tokens(
    tokens: &mut Vec<TokenWithSpan>,
) -> Result<BTreeMap<Span, TableVersion>> {
    let positions = tokens
        .iter()
        .enumerate()
        .filter_map(|(index, token)| {
            (!matches!(token.token, Token::Whitespace(_) | Token::EOF)).then_some(index)
        })
        .collect::<Vec<_>>();
    let mut hints = BTreeMap::new();
    let mut suffixes = Vec::new();
    for (n, indexes) in positions.windows(5).enumerate() {
        if tokens[indexes[0]].token != Token::LBrace {
            continue;
        }
        let Token::Word(hint) = &tokens[indexes[1]].token else {
            continue;
        };
        let point = hint.value.eq_ignore_ascii_case("mo_ts");
        if hint.quote_style.is_some() || (!point && !hint.value.eq_ignore_ascii_case("snapshot")) {
            continue;
        }
        if tokens[indexes[2]].token != Token::Eq || tokens[indexes[4]].token != Token::RBrace {
            continue;
        }
        let token = &tokens[indexes[3]].token;
        let version = if point {
            let (Token::SingleQuotedString(value) | Token::DoubleQuotedString(value)) = token
            else {
                return Err(bad("MO_TS expects a quoted read point"));
            };
            let valid = value.split_once('-').is_some_and(|(physical, instance)| {
                fn digits(value: &str) -> bool {
                    !value.is_empty() && value.bytes().all(|byte| byte.is_ascii_digit())
                }
                digits(physical)
                    && physical.parse::<i64>().is_ok_and(|value| value > 0)
                    && digits(instance)
                    && instance.parse::<u32>().is_ok()
            });
            if !valid {
                return Err(Error::new(20301, "HY000", "invalid MO_TS read point"));
            }
            // Typed strings distinguish MO_TS from the named snapshot namespace.
            Expr::TypedString {
                data_type: DataType::Timestamp(None, TimezoneInfo::None),
                value: value.clone(),
            }
        } else {
            let name = snapshot_literal(token)
                .ok_or_else(|| bad("snapshot name must be an identifier or string literal"))?;
            Expr::Value(Value::SingleQuotedString(name))
        };
        let source = n
            .checked_sub(1)
            .map(|index| &tokens[positions[index]])
            .filter(|token| matches!(token.token, Token::Word(_)))
            .ok_or_else(|| Error::unsupported("snapshot requires a persistent table source"))?;
        hints.insert(source.span, TableVersion::ForSystemTimeAsOf(version));
        suffixes.push(indexes[0]..=indexes[4]);
    }
    if !suffixes.is_empty() {
        // Retain in one pass even when a statement has many historical sources.
        let mut suffixes = suffixes.into_iter().peekable();
        let mut index = 0;
        tokens.retain(|_| {
            let keep = !suffixes.peek().is_some_and(|range| range.contains(&index));
            if suffixes.peek().is_some_and(|range| *range.end() == index) {
                suffixes.next();
            }
            index += 1;
            keep
        });
    }
    Ok(hints)
}

pub(super) fn attach_snapshots(
    statement: &mut Statement,
    mut hints: BTreeMap<Span, TableVersion>,
) -> Result<()> {
    if !matches!(statement, Statement::Query(_)) {
        return Err(Error::unsupported("snapshot sources require a SELECT"));
    }
    reject_native_table_versions(statement)?;
    struct Attach<'a>(&'a mut BTreeMap<Span, TableVersion>);
    impl VisitorMut for Attach<'_> {
        type Break = Error;
        fn pre_visit_query(&mut self, query: &mut Query) -> ControlFlow<Error> {
            if !query.locks.is_empty() {
                return ControlFlow::Break(Error::unsupported(
                    "snapshot locking reads are not implemented",
                ));
            }
            if matches!(query.body.as_ref(), SetExpr::Insert(_) | SetExpr::Update(_)) {
                return ControlFlow::Break(Error::unsupported("snapshot sources require a SELECT"));
            }
            ControlFlow::Continue(())
        }
        fn pre_visit_table_factor(&mut self, factor: &mut TableFactor) -> ControlFlow<Error> {
            if let TableFactor::Table {
                name,
                version,
                args: None,
                with_ordinality: false,
                partitions,
                json_path: None,
                ..
            } = factor
                && partitions.is_empty()
                && let Some(table) = name.0.last()
                && let Some(snapshot) = self.0.remove(&table.span)
            {
                *version = Some(snapshot);
            }
            ControlFlow::Continue(())
        }
    }
    if let ControlFlow::Break(error) = statement.visit(&mut Attach(&mut hints)) {
        return Err(error);
    }
    if !hints.is_empty() {
        return Err(Error::unsupported(
            "snapshot requires a persistent table source",
        ));
    }
    if let Statement::Query(query) = statement {
        validate_read_point_sources(query)?;
    }
    Ok(())
}

fn table_read_point(factor: &TableFactor) -> Option<&str> {
    match factor {
        TableFactor::Table {
            version: Some(TableVersion::ForSystemTimeAsOf(Expr::TypedString { value, .. })),
            ..
        } => Some(value),
        _ => None,
    }
}

// The original parsed query is validated before CTE expansion or any rewrite
// can hide a different read point or an unmarked live source.
fn validate_read_point_sources(query: &Query) -> Result<()> {
    #[derive(Default)]
    struct Sources {
        point: bool,
        queries: usize,
    }
    impl Visitor for Sources {
        type Break = ();

        fn pre_visit_query(&mut self, _: &Query) -> ControlFlow<()> {
            self.queries += 1;
            ControlFlow::Continue(())
        }

        fn pre_visit_table_factor(&mut self, factor: &TableFactor) -> ControlFlow<()> {
            self.point |= table_read_point(factor).is_some();
            ControlFlow::Continue(())
        }
    }
    let mut sources = Sources::default();
    let _ = query.visit(&mut sources);
    if !sources.point {
        return Ok(());
    }
    let unsupported = || {
        Error::unsupported(
            "MO_TS requires a single SELECT over persistent tables at the same read point",
        )
    };
    let SetExpr::Select(select) = query.body.as_ref() else {
        return Err(unsupported());
    };
    let [root] = select.from.as_slice() else {
        return Err(unsupported());
    };
    let point = table_read_point(&root.relation).ok_or_else(unsupported)?;
    if sources.queries != 1
        || query.with.is_some()
        || root.joins.iter().any(|join| {
            !matches!(
                join.join_operator,
                JoinOperator::Inner(_) | JoinOperator::LeftOuter(_)
            ) || table_read_point(&join.relation) != Some(point)
        })
    {
        return Err(unsupported());
    }
    Ok(())
}

pub(crate) fn read_point(query: &Query) -> Option<&str> {
    let SetExpr::Select(select) = query.body.as_ref() else {
        return None;
    };
    table_read_point(&select.from.first()?.relation)
}

pub(crate) fn has_snapshot_sources(query: &Query) -> bool {
    struct Sources;
    impl Visitor for Sources {
        type Break = ();
        fn pre_visit_table_factor(&mut self, factor: &TableFactor) -> ControlFlow<()> {
            if matches!(
                factor,
                TableFactor::Table {
                    version: Some(_),
                    ..
                }
            ) {
                ControlFlow::Break(())
            } else {
                ControlFlow::Continue(())
            }
        }
    }
    query.visit(&mut Sources).is_break()
}

// The old executor accepts one historical relation at the root. Keep this
// gate until the storage binder can route each historical leaf independently.
pub(crate) fn validate_legacy_snapshot_query(query: &Query) -> Result<()> {
    let simple_root = matches!(query.body.as_ref(), SetExpr::Select(select)
        if matches!(select.from.as_slice(), [table] if table.joins.is_empty()
            && matches!(table.relation, TableFactor::Table { version: Some(_), .. })));
    struct Queries(usize);
    impl Visitor for Queries {
        type Break = ();
        fn pre_visit_query(&mut self, _query: &Query) -> ControlFlow<()> {
            self.0 += 1;
            if self.0 > 1 {
                ControlFlow::Break(())
            } else {
                ControlFlow::Continue(())
            }
        }
    }
    if !simple_root || query.visit(&mut Queries(0)).is_break() {
        return Err(Error::unsupported(
            "snapshot JOIN, subquery, derived and CTE sources are not implemented",
        ));
    }
    Ok(())
}

pub(super) fn reject_native_table_versions(ast: &impl Visit) -> Result<()> {
    struct Versions;
    impl Visitor for Versions {
        type Break = Error;
        fn pre_visit_table_factor(&mut self, factor: &TableFactor) -> ControlFlow<Error> {
            if matches!(
                factor,
                TableFactor::Table {
                    version: Some(_),
                    ..
                }
            ) {
                ControlFlow::Break(Error::unsupported(
                    "native table time travel is not implemented",
                ))
            } else {
                ControlFlow::Continue(())
            }
        }
    }
    match ast.visit(&mut Versions) {
        ControlFlow::Continue(()) => Ok(()),
        ControlFlow::Break(error) => Err(error),
    }
}

fn snapshot_word(tokens: &[Token], index: usize, expected: &str) -> bool {
    matches!(tokens.get(index), Some(Token::Word(word))
        if word.quote_style.is_none() && word.value.eq_ignore_ascii_case(expected))
}

fn snapshot_expect_word(tokens: &[Token], index: &mut usize, expected: &str) -> Result<()> {
    if !snapshot_word(tokens, *index, expected) {
        return Err(bad(format!("expected {expected} in snapshot statement")));
    }
    *index += 1;
    Ok(())
}

fn snapshot_expect_token(tokens: &[Token], index: &mut usize, expected: Token) -> Result<()> {
    if tokens.get(*index) != Some(&expected) {
        return Err(bad("invalid snapshot statement"));
    }
    *index += 1;
    Ok(())
}

fn snapshot_identifier(tokens: &[Token], index: &mut usize, strings: bool) -> Result<String> {
    let value = match tokens.get(*index) {
        Some(Token::Word(word)) => word.value.clone(),
        Some(Token::SingleQuotedString(value) | Token::DoubleQuotedString(value)) if strings => {
            value.clone()
        }
        _ => return Err(bad("expected snapshot identifier")),
    };
    *index += 1;
    ident(&value)
}

fn snapshot_finish(tokens: &[Token], index: usize) -> Result<()> {
    if index == tokens.len() {
        Ok(())
    } else {
        Err(Error::unsupported(
            "snapshot statement contains unsupported clauses",
        ))
    }
}

fn parse_restore_snapshot_name(tokens: &[Token], index: &mut usize) -> Result<String> {
    snapshot_expect_token(tokens, index, Token::LBrace)?;
    snapshot_expect_word(tokens, index, "snapshot")?;
    snapshot_expect_token(tokens, index, Token::Eq)?;
    let snapshot = snapshot_identifier(tokens, index, true)?;
    snapshot_expect_token(tokens, index, Token::RBrace)?;
    Ok(snapshot)
}

fn parse_branch_relation(
    tokens: &[Token],
    index: &mut usize,
    allow_qualified: bool,
) -> Result<BranchRelation> {
    let first = snapshot_identifier(tokens, index, false)?;
    let (database, name) = if allow_qualified && tokens.get(*index) == Some(&Token::Period) {
        *index += 1;
        (Some(first), snapshot_identifier(tokens, index, false)?)
    } else {
        (None, first)
    };
    let snapshot = if tokens.get(*index) == Some(&Token::LBrace) {
        Some(parse_restore_snapshot_name(tokens, index)?)
    } else {
        None
    };
    Ok(BranchRelation {
        database,
        name,
        snapshot,
    })
}

// The session variable handlers expect a standard SHOW AST. Route the
// extended SHOW syntaxes to parse_snapshot_statement before those probes.
pub(crate) fn is_snapshot_show(sql: &str) -> bool {
    let Ok(tokens) = Tokenizer::new(&MySqlDialect {}, sql).tokenize() else {
        return false;
    };
    let prefix = tokens
        .into_iter()
        .filter(|token| !matches!(token, Token::Whitespace(_) | Token::EOF))
        .take(3)
        .collect::<Vec<_>>();
    snapshot_word(&prefix, 0, "show")
        && (snapshot_word(&prefix, 1, "pitr")
            || (snapshot_word(&prefix, 1, "create") && snapshot_word(&prefix, 2, "table")))
}

pub(super) fn parse_snapshot_statement(sql: &str, legacy: bool) -> Result<Option<Command>> {
    let raw = tokenize(sql, legacy)?;
    let mut tokens = raw
        .iter()
        .filter_map(|token| {
            (!matches!(token.token, Token::Whitespace(_) | Token::EOF))
                .then_some(token.token.clone())
        })
        .collect::<Vec<_>>();
    if tokens.last() == Some(&Token::SemiColon) {
        tokens.pop();
    }
    if snapshot_word(&tokens, 0, "show")
        && snapshot_word(&tokens, 1, "create")
        && snapshot_word(&tokens, 2, "table")
        && tokens.contains(&Token::LBrace)
    {
        let mut index = 3;
        let relation = parse_branch_relation(&tokens, &mut index, true)?;
        snapshot_finish(&tokens, index)?;
        let name = relation
            .database
            .into_iter()
            .chain([relation.name])
            .map(Ident::new)
            .collect();
        return Ok(Some(Command::ShowCreate(
            ObjectName(name),
            relation.snapshot,
        )));
    }
    if snapshot_word(&tokens, 0, "show") && snapshot_word(&tokens, 1, "pitr") {
        if tokens.len() == 2 {
            return Ok(Some(Command::ShowPitr(None)));
        }
        if !snapshot_word(&tokens, 2, "where") {
            return Err(bad("invalid SHOW PITR clause"));
        }
        let mut expression = raw
            .iter()
            .filter(|token| !matches!(token.token, Token::Whitespace(_) | Token::EOF))
            .skip(3)
            .cloned()
            .collect::<Vec<_>>();
        if expression
            .last()
            .is_some_and(|token| token.token == Token::SemiColon)
        {
            expression.pop();
        }
        let dialect = MySqlDialect {};
        let mut parser = Parser::new(&dialect).with_tokens_with_locations(expression);
        let filter = parser.parse_expr().map_err(|e| bad(e.to_string()))?;
        if parser.peek_token().token != Token::EOF {
            return Err(bad("invalid SHOW PITR predicate"));
        }
        return Ok(Some(Command::ShowPitr(Some(filter))));
    }
    if snapshot_word(&tokens, 0, "data") && snapshot_word(&tokens, 1, "branch") {
        let mut index = 2;
        if snapshot_word(&tokens, index, "diff") {
            index += 1;
            let source = parse_branch_relation(&tokens, &mut index, true)?;
            snapshot_expect_word(&tokens, &mut index, "against")?;
            let target = parse_branch_relation(&tokens, &mut index, true)?;
            let columns = if snapshot_word(&tokens, index, "columns") {
                index += 1;
                snapshot_expect_token(&tokens, &mut index, Token::LParen)?;
                let mut columns = Vec::new();
                loop {
                    columns.push(snapshot_identifier(&tokens, &mut index, false)?);
                    if tokens.get(index) != Some(&Token::Comma) {
                        break;
                    }
                    index += 1;
                }
                snapshot_expect_token(&tokens, &mut index, Token::RParen)?;
                Some(columns)
            } else {
                None
            };
            let output = if snapshot_word(&tokens, index, "output") {
                index += 1;
                if snapshot_word(&tokens, index, "count") {
                    index += 1;
                    BranchOutput::Count
                } else if snapshot_word(&tokens, index, "summary") {
                    index += 1;
                    BranchOutput::Summary
                } else if snapshot_word(&tokens, index, "limit") {
                    index += 1;
                    let Some(Token::Number(number, _)) = tokens.get(index) else {
                        return Err(bad("invalid data branch output limit"));
                    };
                    let limit = number
                        .parse::<usize>()
                        .map_err(|_| bad("invalid data branch output limit"))?;
                    index += 1;
                    BranchOutput::Limit(limit)
                } else {
                    return Err(Error::unsupported(
                        "data branch output option is not implemented",
                    ));
                }
            } else {
                BranchOutput::Rows
            };
            snapshot_finish(&tokens, index)?;
            return Ok(Some(Command::DiffDataBranch {
                source,
                target,
                columns,
                output,
            }));
        }
        if snapshot_word(&tokens, index, "merge") {
            index += 1;
            let source = snapshot_identifier(&tokens, &mut index, false)?;
            snapshot_expect_word(&tokens, &mut index, "into")?;
            let target = snapshot_identifier(&tokens, &mut index, false)?;
            let conflict = if snapshot_word(&tokens, index, "when") {
                index += 1;
                snapshot_expect_word(&tokens, &mut index, "conflict")?;
                let mode = if snapshot_word(&tokens, index, "skip") {
                    BranchConflict::Skip
                } else if snapshot_word(&tokens, index, "accept") {
                    BranchConflict::Accept
                } else if snapshot_word(&tokens, index, "fail") {
                    BranchConflict::Fail
                } else {
                    return Err(bad("invalid data branch conflict option"));
                };
                index += 1;
                mode
            } else {
                BranchConflict::Fail
            };
            snapshot_finish(&tokens, index)?;
            return Ok(Some(Command::MergeDataBranch {
                source,
                target,
                conflict,
            }));
        }
        snapshot_expect_word(&tokens, &mut index, "create")?;
        snapshot_expect_word(&tokens, &mut index, "table")?;
        let target = snapshot_identifier(&tokens, &mut index, false)?;
        snapshot_expect_word(&tokens, &mut index, "from")?;
        let source = parse_branch_relation(&tokens, &mut index, false)?;
        snapshot_finish(&tokens, index)?;
        return Ok(Some(Command::CreateDataBranch { target, source }));
    }
    let recognized = snapshot_word(&tokens, 0, "create") && snapshot_word(&tokens, 1, "snapshot")
        || snapshot_word(&tokens, 0, "drop") && snapshot_word(&tokens, 1, "snapshot")
        || snapshot_word(&tokens, 0, "show") && snapshot_word(&tokens, 1, "snapshots")
        || snapshot_word(&tokens, 0, "restore")
            && (snapshot_word(&tokens, 1, "account")
                || snapshot_word(&tokens, 1, "database")
                || snapshot_word(&tokens, 1, "table")
                || snapshot_word(&tokens, 1, "cluster"));
    if !recognized {
        return Ok(None);
    }
    let mut index = 2;
    if snapshot_word(&tokens, 0, "show") {
        snapshot_finish(&tokens, index)?;
        return Ok(Some(Command::ShowSnapshots));
    }
    if snapshot_word(&tokens, 0, "create") {
        let mut if_not_exists = false;
        if snapshot_word(&tokens, index, "if") {
            index += 1;
            snapshot_expect_word(&tokens, &mut index, "not")?;
            snapshot_expect_word(&tokens, &mut index, "exists")?;
            if_not_exists = true;
        }
        let name = snapshot_identifier(&tokens, &mut index, false)?;
        snapshot_expect_word(&tokens, &mut index, "for")?;
        let target = if snapshot_word(&tokens, index, "cluster") {
            index += 1;
            SnapshotTarget::Cluster
        } else if snapshot_word(&tokens, index, "database") {
            index += 1;
            SnapshotTarget::Database(snapshot_identifier(&tokens, &mut index, false)?)
        } else if snapshot_word(&tokens, index, "table") {
            index += 1;
            let database = snapshot_identifier(&tokens, &mut index, false)?;
            let table = snapshot_identifier(&tokens, &mut index, false)?;
            SnapshotTarget::Table { database, table }
        } else {
            snapshot_expect_word(&tokens, &mut index, "account")?;
            let account = if index == tokens.len() {
                String::new()
            } else {
                snapshot_identifier(&tokens, &mut index, false)?
            };
            SnapshotTarget::Account(account)
        };
        snapshot_finish(&tokens, index)?;
        return Ok(Some(Command::CreateSnapshot {
            name,
            target,
            if_not_exists,
        }));
    }
    if snapshot_word(&tokens, 0, "drop") {
        let mut if_exists = false;
        if snapshot_word(&tokens, index, "if") {
            index += 1;
            snapshot_expect_word(&tokens, &mut index, "exists")?;
            if_exists = true;
        }
        let name = snapshot_identifier(&tokens, &mut index, false)?;
        snapshot_finish(&tokens, index)?;
        return Ok(Some(Command::DropSnapshot { name, if_exists }));
    }

    if snapshot_word(&tokens, 1, "cluster") {
        let snapshot = parse_restore_snapshot_name(&tokens, &mut index)?;
        snapshot_finish(&tokens, index)?;
        return Ok(Some(Command::RestoreCluster { snapshot }));
    }
    if snapshot_word(&tokens, 1, "account") {
        let account = snapshot_identifier(&tokens, &mut index, false)?;
        let snapshot = parse_restore_snapshot_name(&tokens, &mut index)?;
        let to_account = if snapshot_word(&tokens, index, "to") {
            index += 1;
            snapshot_expect_word(&tokens, &mut index, "account")?;
            Some(snapshot_identifier(&tokens, &mut index, false)?)
        } else {
            None
        };
        snapshot_finish(&tokens, index)?;
        return Ok(Some(Command::RestoreAccount {
            account,
            to_account,
            snapshot,
        }));
    }
    let table_scope = snapshot_word(&tokens, 1, "table");
    let mut parts = vec![snapshot_identifier(&tokens, &mut index, false)?];
    while tokens.get(index) == Some(&Token::Period) {
        index += 1;
        parts.push(snapshot_identifier(&tokens, &mut index, false)?);
    }
    let (account, database, table) = match (table_scope, parts.as_slice()) {
        (false, [database]) => (String::new(), database.clone(), String::new()),
        (false, [account, database]) => (account.clone(), database.clone(), String::new()),
        (true, [database, table]) => (String::new(), database.clone(), table.clone()),
        (true, [account, database, table]) => (account.clone(), database.clone(), table.clone()),
        _ => return Err(bad("invalid restore snapshot target")),
    };
    let snapshot = parse_restore_snapshot_name(&tokens, &mut index)?;
    snapshot_finish(&tokens, index)?;
    Ok(Some(if table_scope {
        Command::RestoreTable {
            account,
            database,
            table,
            snapshot,
        }
    } else {
        Command::RestoreDatabase {
            account,
            database,
            snapshot,
        }
    }))
}
