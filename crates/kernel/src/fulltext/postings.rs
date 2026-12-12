//! Durable posting lists. A marker makes legacy indexes scan-only.
use super::{
    Mode, Operator, Pattern, Token, index_for, mode, parse_boolean, parse_natural, search_string,
    tokenize,
};
use crate::context::EvalContext;
use crate::kv::{ReadableTable, TableDefinition, WriteTransaction};
use crate::storage::{FORMAT, View};
use crate::types::{
    Cell, Error, Index, IndexAlgorithm, Kind, MAX_SCAN, Result, Row, Schema, check_cancel, storage,
};
use sqlparser::ast::{BinaryOperator, Expr};
use std::{
    collections::{BTreeMap, BTreeSet},
    fmt::Write as _,
    sync::atomic::AtomicBool,
};

const POSTINGS: TableDefinition<&str, u8> = TableDefinition::new("fulltext_postings_v1");
const VERSION: u64 = 80;

pub(crate) fn eligible(index: &Index) -> bool {
    index.is_fulltext() && matches!(index.parser.as_str(), "" | "default" | "json_value")
}

pub(crate) fn initialize(tx: &WriteTransaction) -> Result<()> {
    tx.open_table(POSTINGS).map_err(storage)?;
    let mut format = tx.open_table(FORMAT).map_err(storage)?;
    let old = format
        .get("version")
        .map_err(storage)?
        .map_or(1, |v| v.value());
    format
        .insert("version", old.max(VERSION))
        .map_err(storage)?;
    Ok(())
}

pub(crate) fn validate_version(tx: &WriteTransaction, version: u64) -> Result<()> {
    let present = tx
        .list_tables()
        .map_err(storage)?
        .any(|t| t.name() == POSTINGS.name());
    if present != (version >= VERSION) {
        return Err(storage("missing or unexpected fulltext posting metadata"));
    }
    Ok(())
}

fn version(tx: &WriteTransaction) -> Result<u64> {
    Ok(tx
        .open_table(FORMAT)
        .map_err(storage)?
        .get("version")
        .map_err(storage)?
        .map_or(1, |v| v.value()))
}

fn prefix(table: &str, index: &Index) -> Result<String> {
    Ok(format!(
        "{table}/fulltext/{}/",
        index
            .id
            .ok_or_else(|| storage("fulltext index has no identity"))?
    ))
}

fn hex(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        write!(out, "{b:02x}").expect("string write");
    }
    out
}

fn unhex(input: &str) -> Result<String> {
    if !input.len().is_multiple_of(2) {
        return Err(storage("invalid fulltext row identity"));
    }
    let bytes = input
        .as_bytes()
        .chunks_exact(2)
        .map(|part| {
            let s = std::str::from_utf8(part).map_err(storage)?;
            u8::from_str_radix(s, 16).map_err(storage)
        })
        .collect::<Result<Vec<_>>>()?;
    String::from_utf8(bytes).map_err(storage)
}

fn keys(
    table: &str,
    index: &Index,
    row_key: &str,
    row: &Row,
    cancel: &AtomicBool,
) -> Result<Vec<String>> {
    let prefix = prefix(table, index)?;
    let row_id = row_key
        .strip_prefix(&format!("{table}/"))
        .ok_or_else(|| storage("invalid fulltext row key"))?;
    let tokens = if index.parser == "json_value" {
        super::json::column_tokens(&index.columns, row, true, cancel)?.unwrap_or_default()
    } else {
        let mut content = String::new();
        for (position, &column) in index.columns.iter().enumerate() {
            if position > 0 {
                content.push('\n');
            }
            match row.get(column) {
                Some(Cell::Text(value)) => content.push_str(value),
                Some(Cell::Null) => return Ok(Vec::new()),
                _ => return Err(storage("invalid fulltext indexed row")),
            }
        }
        tokenize(&content)
    };
    Ok(tokens
        .into_iter()
        .enumerate()
        .map(|(ordinal, token)| {
            format!(
                "{prefix}w/{}/{}/{:08x}{}",
                hex(token.text.as_bytes()),
                hex(row_id.as_bytes()),
                token.position as u32,
                if index.parser == "json_value" {
                    format!("{ordinal:08x}")
                } else {
                    String::new()
                }
            )
        })
        .collect())
}

pub(crate) struct Changes {
    remove: Vec<String>,
    insert: Vec<String>,
}

// A single posting run is sufficient only when the *visible* unique
// integer keys exactly fill the interval and every document is identical.
pub(crate) fn backfill_run(
    view: &View<'_>,
    table: &str,
    schema: &Schema,
    index: &Index,
    cancel: &AtomicBool,
) -> Result<Option<(IndexAlgorithm, Changes)>> {
    use crate::batch::{BatchValue, DataBatch};
    let (&[key], &[column]) = (schema.primary.as_slice(), index.columns.as_slice()) else {
        return Ok(None);
    };
    if !matches!(index.parser.as_str(), "" | "default")
        || !matches!(schema.fields[key].kind, Kind::Int | Kind::Int32)
        || view.cold_rows_hint(table, cancel)?.unwrap_or(0) < 4096
    {
        return Ok(None);
    }
    let mut projection = vec![false; schema.fields.len()];
    projection[key] = true;
    projection[column] = true;
    if !DataBatch::supports(schema, Some(&projection)) {
        return Ok(None);
    }
    let (mut first, mut last, mut count) = (i64::MAX, i64::MIN, 0u64);
    let mut text = None;
    let mut uniform = true;
    view.for_each_batch(
        table,
        schema,
        cancel,
        Some(&projection),
        &|_, _| true,
        &[],
        &mut |batch| {
            check_cancel(cancel)?;
            for i in 0..batch.rows() {
                let row = batch.row(i);
                let (BatchValue::Int(id), BatchValue::Text(value)) =
                    (row.value(key)?, row.value(column)?)
                else {
                    uniform = false;
                    return Ok(false);
                };
                // Bound the temporary token vector and word copies before
                // tokenization. Charge the actual encoded postings below.
                if value.len() > MAX_SCAN / 256
                    || text.get_or_insert_with(|| value.to_owned()) != value
                {
                    uniform = false;
                    return Ok(false);
                }
                first = first.min(id);
                last = last.max(id);
                count += 1;
            }
            Ok(true)
        },
    )?;
    let Some(text) = text else { return Ok(None) };
    if !uniform || count > i64::MAX as u64 || first.abs_diff(last) != count - 1 {
        return Ok(None);
    }
    let prefix = prefix(&view.key(table), index)?;
    let mut insert = vec![format!("{prefix}!")];
    let tokens = tokenize(&text);
    let mut bytes = text.len()
        + insert[0].len()
        + std::mem::size_of::<String>()
        + tokens.capacity() * std::mem::size_of::<Token>()
        + tokens.iter().map(|t| t.text.capacity()).sum::<usize>();
    for token in tokens {
        check_cancel(cancel)?;
        let entry = format!(
            "{prefix}w/{}/-/{:08x}",
            hex(token.text.as_bytes()),
            token.position as u32
        );
        bytes = bytes.saturating_add(entry.len() + std::mem::size_of::<String>());
        if bytes > MAX_SCAN {
            return Err(Error::resource(
                "fulltext backfill exceeds local-alpha budget",
            ));
        }
        insert.push(entry);
    }
    Ok(Some((
        IndexAlgorithm::FulltextRun { first, last },
        Changes {
            remove: vec![],
            insert,
        },
    )))
}

pub(crate) fn backfill(
    table: &str,
    index: &Index,
    rows: &[(String, Row)],
    cancel: &AtomicBool,
) -> Result<Changes> {
    let mut insert = Vec::new();
    let mut size = 0usize;
    for (key, row) in rows {
        check_cancel(cancel)?;
        for entry in keys(table, index, key, row, cancel)? {
            size = size.saturating_add(entry.len());
            if size > MAX_SCAN {
                return Err(Error::resource(
                    "fulltext backfill exceeds local-alpha budget",
                ));
            }
            insert.push(entry);
        }
    }
    insert.push(format!("{}!", prefix(table, index)?));
    Ok(Changes {
        remove: Vec::new(),
        insert,
    })
}

pub(crate) fn prepare(
    tx: &WriteTransaction,
    table: &str,
    schema: &Schema,
    changes: &[(String, Option<Vec<u8>>)],
    cancel: &AtomicBool,
) -> Result<Option<Changes>> {
    super::json::validate_changes(schema, changes, cancel)?;
    if !schema.indexes.iter().any(eligible) || version(tx)? < VERSION {
        return Ok(None);
    }
    let rows = tx.open_table(crate::storage::ROWS).map_err(storage)?;
    prepare_with_old(tx, table, schema, changes, cancel, |key| {
        rows.get(key)
            .map_err(storage)?
            .map(|old| serde_json::from_slice(old.value()).map_err(storage))
            .transpose()
    })
}

pub(crate) fn prepare_column(
    tx: &WriteTransaction,
    table: &str,
    schema: &Schema,
    old_rows: &std::collections::HashMap<String, Row>,
    changes: &[(String, Option<Vec<u8>>)],
    cancel: &AtomicBool,
) -> Result<Option<Changes>> {
    super::json::validate_changes(schema, changes, cancel)?;
    if !schema.indexes.iter().any(eligible) || changes.is_empty() || version(tx)? < VERSION {
        return Ok(None);
    }
    prepare_with_old(tx, table, schema, changes, cancel, |key| {
        Ok(old_rows.get(key).cloned())
    })
}

fn prepare_with_old(
    tx: &WriteTransaction,
    table: &str,
    schema: &Schema,
    changes: &[(String, Option<Vec<u8>>)],
    cancel: &AtomicBool,
    mut load_old: impl FnMut(&str) -> Result<Option<Row>>,
) -> Result<Option<Changes>> {
    let entries = tx.open_table(POSTINGS).map_err(storage)?;
    let mut remove = Vec::new();
    let mut insert = Vec::new();
    let mut size = 0usize;
    for index in schema
        .indexes
        .iter()
        .filter(|index| eligible(index) && index.id.is_some())
    {
        if entries
            .get(format!("{}!", prefix(table, index)?).as_str())
            .map_err(storage)?
            .is_none()
        {
            continue;
        }
        for (key, value) in changes {
            check_cancel(cancel)?;
            if let Some(row) = load_old(key.as_str())? {
                // Disjoint transactions touch disjoint exceptions. Once a
                // document leaves the run it always uses ordinary postings.
                let exception = if let IndexAlgorithm::FulltextRun { first, last } = index.algorithm
                {
                    let Some(Cell::Int(id)) = row.get(schema.primary[0]) else {
                        return Err(storage("invalid fulltext run key"));
                    };
                    if (first..=last).contains(id) {
                        let key = format!("{}x/{id}", prefix(table, index)?);
                        entries
                            .get(key.as_str())
                            .map_err(storage)?
                            .is_none()
                            .then_some(key)
                    } else {
                        None
                    }
                } else {
                    None
                };
                if let Some(key) = exception {
                    size = size.saturating_add(key.len());
                    insert.push(key);
                } else {
                    for entry in keys(table, index, key, &row, cancel)? {
                        if entries.get(entry.as_str()).map_err(storage)?.is_none() {
                            return Err(storage("missing fulltext posting"));
                        }
                        size = size.saturating_add(entry.len());
                        remove.push(entry);
                    }
                }
            }
            if let Some(value) = value {
                let row: Row = serde_json::from_slice(value).map_err(storage)?;
                for entry in keys(table, index, key, &row, cancel)? {
                    size = size.saturating_add(entry.len());
                    insert.push(entry);
                }
            }
            if size > MAX_SCAN {
                return Err(Error::resource("fulltext write exceeds local-alpha budget"));
            }
        }
    }
    Ok(Some(Changes { remove, insert }))
}

pub(crate) fn apply(tx: &WriteTransaction, changes: Option<&Changes>) -> Result<()> {
    let Some(changes) = changes else {
        return Ok(());
    };
    let mut postings = tx.open_table(POSTINGS).map_err(storage)?;
    for key in &changes.remove {
        postings.remove(key.as_str()).map_err(storage)?;
    }
    for key in &changes.insert {
        postings.insert(key.as_str(), 1).map_err(storage)?;
    }
    Ok(())
}

pub(crate) fn cleanup_range(tx: &WriteTransaction, start: &str, end: &str) -> Result<()> {
    if version(tx)? >= VERSION {
        tx.open_table(POSTINGS)
            .map_err(storage)?
            .retain_in(start..end, |_, _| false)
            .map_err(storage)?;
    }
    Ok(())
}

pub(crate) fn cleanup_index(tx: &WriteTransaction, table: &str, index: &Index) -> Result<()> {
    if version(tx)? < VERSION || !eligible(index) || index.id.is_none() {
        return Ok(());
    }
    let start = prefix(table, index)?;
    let end = format!("{start}\u{7f}");
    cleanup_range(tx, &start, &end)
}

pub(super) struct Documents {
    rows: BTreeMap<String, Vec<Token>>,
    run_size: u64,
}

impl Documents {
    pub(super) fn iter(&self) -> impl Iterator<Item = (&[Token], u64)> {
        self.rows
            .iter()
            .map(|(key, tokens)| {
                (
                    tokens.as_slice(),
                    if key == "-" { self.run_size } else { 1 },
                )
            })
            .filter(|(_, count)| *count != 0)
    }
}

// Reconstruct the corpus from the same snapshot as the query.
pub(super) fn documents(
    view: &View<'_>,
    table: &str,
    index: &Index,
    cancel: &AtomicBool,
) -> Result<Option<Documents>> {
    if view.format_version()? < VERSION
        || view.temporary(table)?.is_some()
        || !eligible(index)
        || index.id.is_none()
    {
        return Ok(None);
    }
    fn read(
        table: &impl ReadableTable<&'static str, u8>,
        prefix: &str,
        cancel: &AtomicBool,
        index: &Index,
    ) -> Result<Option<Documents>> {
        if table
            .get(format!("{prefix}!").as_str())
            .map_err(storage)?
            .is_none()
        {
            return Ok(None);
        }
        let start = format!("{prefix}w/");
        let end = format!("{start}\u{7f}");
        let mut docs: BTreeMap<String, Vec<Token>> = BTreeMap::new();
        let mut size = 0usize;
        for item in table.range(start.as_str()..end.as_str()).map_err(storage)? {
            check_cancel(cancel)?;
            let (key, _) = item.map_err(storage)?;
            let mut parts = key
                .value()
                .strip_prefix(&start)
                .ok_or_else(|| storage("invalid fulltext posting"))?
                .split('/');
            let word = parts
                .next()
                .ok_or_else(|| storage("invalid fulltext word"))?;
            let row = parts
                .next()
                .ok_or_else(|| storage("invalid fulltext row"))?;
            let position = parts
                .next()
                .ok_or_else(|| storage("invalid fulltext position"))?;
            if parts.next().is_some() {
                return Err(storage("invalid fulltext posting"));
            }
            size = size.saturating_add(key.value().len() + std::mem::size_of::<Token>() + 128);
            if size > MAX_SCAN {
                return Ok(None);
            }
            if position.len() != 8 && position.len() != 16 {
                return Err(storage("invalid fulltext position"));
            }
            let position = u32::from_str_radix(&position[..8], 16).map_err(storage)? as i32;
            docs.entry(row.to_owned()).or_default().push(Token {
                text: unhex(word)?,
                position,
            });
        }
        let mut run_size = 0;
        if let IndexAlgorithm::FulltextRun { first, last } = index.algorithm {
            run_size = first.abs_diff(last) + 1;
            let start = format!("{prefix}x/");
            let end = format!("{start}\u{7f}");
            for item in table.range(start.as_str()..end.as_str()).map_err(storage)? {
                check_cancel(cancel)?;
                let (key, _) = item.map_err(storage)?;
                let suffix = &key.value()[start.len()..];
                let id = suffix.parse::<i64>().map_err(storage)?;
                if !(first..=last).contains(&id) || id.to_string() != suffix {
                    return Err(storage("invalid fulltext run exception"));
                }
                run_size = run_size
                    .checked_sub(1)
                    .ok_or_else(|| storage("invalid fulltext run length"))?;
            }
        } else if docs.contains_key("-") {
            return Err(storage("unexpected fulltext run"));
        }
        Ok(Some(Documents {
            rows: docs,
            run_size,
        }))
    }
    let prefix = prefix(&view.read_key(table)?, index)?;
    match view {
        View::Read(tx, _, _) => read(
            &tx.open_table(POSTINGS).map_err(storage)?,
            &prefix,
            cancel,
            index,
        ),
        View::Write(tx, _, _) => read(
            &tx.open_table(POSTINGS).map_err(storage)?,
            &prefix,
            cancel,
            index,
        ),
    }
}

pub(crate) fn candidates(
    view: &View<'_>,
    table: &str,
    schema: &Schema,
    selection: &Expr,
    context: EvalContext<'_>,
    cancel: &AtomicBool,
) -> Result<Option<Vec<String>>> {
    // A disjunction is safe only when every arm has an indexed superset.
    // Union identities, then let the normal executor re-evaluate the OR.
    let unwrapped = crate::bind::unparenthesized(selection);
    if let Expr::BinaryOp {
        left,
        op: BinaryOperator::Or,
        right,
    } = unwrapped
    {
        let Some(left) = candidates(view, table, schema, left, context, cancel)? else {
            return Ok(None);
        };
        let Some(right) = candidates(view, table, schema, right, context, cancel)? else {
            return Ok(None);
        };
        let mut rows = BTreeSet::new();
        let mut bytes = 0usize;
        for row in left.into_iter().chain(right) {
            check_cancel(cancel)?;
            bytes = bytes.saturating_add(row.len());
            if bytes > MAX_SCAN {
                return Ok(None);
            }
            rows.insert(row);
        }
        return Ok(Some(rows.into_iter().collect()));
    }
    if let Expr::BinaryOp {
        left,
        op: BinaryOperator::And,
        right,
    } = unwrapped
    {
        for arm in [left.as_ref(), right.as_ref()] {
            if matches!(
                crate::bind::unparenthesized(arm),
                Expr::BinaryOp {
                    op: BinaryOperator::Or,
                    ..
                }
            ) && let Some(rows) = candidates(view, table, schema, arm, context, cancel)?
            {
                return Ok(Some(rows));
            }
        }
    }
    // Only a MATCH that is required by the complete predicate can restrict
    // the scan. In particular, descending through OR would lose other rows.
    fn required_match(expression: &Expr) -> Option<&Expr> {
        match expression {
            Expr::Nested(inner) => required_match(inner),
            Expr::BinaryOp {
                left,
                op: BinaryOperator::And,
                right,
            } => required_match(left).or_else(|| required_match(right)),
            Expr::MatchAgainst { .. } => Some(expression),
            _ => None,
        }
    }
    let Some(matched) = required_match(selection) else {
        return Ok(None);
    };
    let Expr::MatchAgainst {
        columns,
        match_value,
        opt_search_modifier,
    } = matched
    else {
        return Ok(None);
    };
    if view.format_version()? < VERSION || view.temporary(table)?.is_some() {
        return Ok(None);
    }
    let index = index_for(Some(schema), columns)?;
    if !eligible(index)
        || index.id.is_none()
        || matches!(index.algorithm, IndexAlgorithm::FulltextRun { .. })
    {
        return Ok(None);
    }
    // A posting is only a necessary condition. The existing MATCH evaluator
    // remains responsible for boolean exclusions, phrases and the score.
    fn words(pattern: &Pattern, out: &mut Vec<(String, bool)>) -> Option<()> {
        match pattern.operator {
            Operator::Text => {
                let first = pattern.matcher.first()?;
                out.push((first.text.clone(), first.star));
            }
            Operator::Star => {
                let word = pattern.text.strip_suffix('*')?;
                if word.is_empty() {
                    return None;
                }
                out.push((word.to_owned(), true));
            }
            Operator::Phrase => {
                let first = pattern.children.first()?;
                if first.text.is_empty() {
                    return None;
                }
                out.push((first.text.clone(), false));
            }
            _ => {
                for child in &pattern.children {
                    words(child, out)?;
                }
            }
        }
        Some(())
    }
    let search = search_string(match_value)?;
    let mut terms = Vec::new();
    match mode(opt_search_modifier)? {
        Mode::Natural => {
            let leaves = parse_natural(search)?;
            let Some(first) = leaves.first() else {
                return Ok(None);
            };
            terms.push((first.text.clone(), first.star));
        }
        Mode::Boolean => {
            let patterns = parse_boolean(search, index.parser == "json_value")?;
            // The first + or JOIN supplies the base for every emitted score.
            // Otherwise all positive alternatives must be included. NOT never
            // creates a score on its own (pkg/fulltext/sql.go).
            let required = patterns
                .first()
                .filter(|pattern| matches!(pattern.operator, Operator::Plus | Operator::Join));
            let selected = required.map_or(patterns.as_slice(), std::slice::from_ref);
            for pattern in selected {
                if pattern.operator == Operator::Minus {
                    continue;
                }
                if words(pattern, &mut terms).is_none() {
                    return Ok(None);
                }
            }
        }
    }
    if terms.is_empty() {
        return Ok(None);
    }
    terms.sort_unstable();
    terms.dedup();
    let table_key = view.read_key(table)?;
    let prefix = prefix(&table_key, index)?;
    // Fixed MO applyJoinFullTextIndices builds a membership filter from the
    // relational scan and still joins/rechecks the original predicate. Only
    // simple column/literal comparisons are safe to evaluate ahead of MATCH;
    // unsupported expressions and evaluation errors retain the old path.
    fn relational<'a>(expr: &'a Expr, out: &mut Vec<&'a Expr>, matches: &mut usize) -> bool {
        match expr {
            Expr::Nested(inner) => relational(inner, out, matches),
            Expr::BinaryOp {
                left,
                op: BinaryOperator::And,
                right,
            } => relational(left, out, matches) && relational(right, out, matches),
            Expr::BinaryOp { left, op, right }
                if matches!(
                    op,
                    BinaryOperator::Eq
                        | BinaryOperator::NotEq
                        | BinaryOperator::Lt
                        | BinaryOperator::LtEq
                        | BinaryOperator::Gt
                        | BinaryOperator::GtEq
                ) && ((column(left) && matches!(right.as_ref(), Expr::Value(_)))
                    || (column(right) && matches!(left.as_ref(), Expr::Value(_)))) =>
            {
                out.push(expr);
                true
            }
            Expr::MatchAgainst { .. } => {
                *matches += 1;
                true
            }
            _ => false,
        }
    }
    fn column(expr: &Expr) -> bool {
        match expr {
            Expr::Identifier(name) => !name.value.starts_with('@'),
            Expr::CompoundIdentifier(names) => {
                names.iter().all(|name| !name.value.starts_with('@'))
            }
            _ => false,
        }
    }
    let mut predicates = Vec::new();
    if context.fulltext_bloom_filter_pushdown {
        let mut matches = 0;
        if !relational(selection, &mut predicates, &mut matches) || matches != 1 {
            predicates.clear();
        }
    }
    let membership = if predicates.is_empty() {
        None
    } else {
        let mut keys = BTreeSet::new();
        let mut bytes = 0usize;
        let mut fallback = false;
        view.for_each_row(table, cancel, None, None, None, &mut |(key, row)| {
            let mut matches = true;
            for predicate in &predicates {
                match crate::expr::eval(predicate, Some(schema), &row, context)
                    .and_then(crate::expr::truth)
                {
                    Ok(Some(true)) => {}
                    Ok(_) => matches = false,
                    Err(_) => {
                        fallback = true;
                        return Ok(false);
                    }
                }
            }
            if !matches {
                return Ok(true);
            }
            bytes = bytes.saturating_add(key.len());
            if bytes > MAX_SCAN {
                fallback = true;
                return Ok(false);
            }
            keys.insert(key);
            Ok(true)
        })?;
        check_cancel(cancel)?;
        (!fallback).then_some(keys)
    };
    fn read(
        table: &impl ReadableTable<&'static str, u8>,
        prefix: &str,
        table_key: &str,
        terms: &[(String, bool)],
        membership: Option<&BTreeSet<String>>,
        cancel: &AtomicBool,
    ) -> Result<Option<Vec<String>>> {
        if table
            .get(format!("{prefix}!").as_str())
            .map_err(storage)?
            .is_none()
        {
            return Ok(None);
        }
        let mut rows = BTreeSet::new();
        let mut bytes = 0usize;
        let mut examined = 0usize;
        let mut rejected = 0usize;
        for (word, star) in terms {
            let start = format!("{prefix}w/{}", hex(word.as_bytes()));
            let start = if *star { start } else { format!("{start}/") };
            let end = format!("{start}\u{7f}");
            for item in table.range(start.as_str()..end.as_str()).map_err(storage)? {
                check_cancel(cancel)?;
                examined += 1;
                let (key, _) = item.map_err(storage)?;
                let key = key.value();
                let suffix = key
                    .strip_prefix(&format!("{prefix}w/"))
                    .ok_or_else(|| storage("invalid fulltext posting"))?;
                let mut parts = suffix.split('/');
                let _word = parts
                    .next()
                    .ok_or_else(|| storage("invalid fulltext word"))?;
                let row = parts
                    .next()
                    .ok_or_else(|| storage("invalid fulltext row"))?;
                if parts.next().is_none() || parts.next().is_some() {
                    return Err(storage("invalid fulltext position"));
                }
                let row = format!("{table_key}/{}", unhex(row)?);
                if membership.is_some_and(|keys| !keys.contains(&row)) {
                    rejected += 1;
                    continue;
                }
                bytes = bytes.saturating_add(row.len());
                if bytes > MAX_SCAN {
                    // A selective relational predicate may be cheaper than this
                    // posting list. Preserve its existing access path instead of
                    // turning the optional optimization into a query failure.
                    return Ok(None);
                }
                rows.insert(row);
            }
        }
        if crate::batch::telemetry_enabled() {
            eprintln!(
                "fulltext posting membership={} examined={} rejected={} candidates={}",
                membership.is_some(),
                examined,
                rejected,
                rows.len()
            );
        }
        Ok(Some(rows.into_iter().collect()))
    }
    match view {
        View::Read(tx, _, _) => read(
            &tx.open_table(POSTINGS).map_err(storage)?,
            &prefix,
            &table_key,
            &terms,
            membership.as_ref(),
            cancel,
        ),
        View::Write(tx, _, _) => read(
            &tx.open_table(POSTINGS).map_err(storage)?,
            &prefix,
            &table_key,
            &terms,
            membership.as_ref(),
            cancel,
        ),
    }
}
