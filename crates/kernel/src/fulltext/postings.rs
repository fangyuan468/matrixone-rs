//! Durable default-parser posting lists. A marker makes legacy indexes scan-only.
use super::{Mode, index_for, mode, parse_natural, search_string, tokenize};
use crate::kv::{ReadableTable, TableDefinition, TableHandle, WriteTransaction};
use crate::storage::{FORMAT, View};
use crate::types::{Cell, Error, Index, MAX_SCAN, Result, Row, Schema, check_cancel, storage};
use sqlparser::ast::{BinaryOperator, Expr};
use std::{collections::BTreeSet, fmt::Write as _, sync::atomic::AtomicBool};

const POSTINGS: TableDefinition<&str, u8> = TableDefinition::new("fulltext_postings_v1");
const VERSION: u64 = 80;

pub(crate) fn eligible(index: &Index) -> bool {
    index.is_fulltext() && matches!(index.parser.as_str(), "" | "default")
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

fn keys(table: &str, index: &Index, row_key: &str, row: &Row) -> Result<Vec<String>> {
    let prefix = prefix(table, index)?;
    let row_id = row_key
        .strip_prefix(&format!("{table}/"))
        .ok_or_else(|| storage("invalid fulltext row key"))?;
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
    Ok(tokenize(&content)
        .into_iter()
        .map(|token| {
            format!(
                "{prefix}w/{}/{}/{:08x}",
                hex(token.text.as_bytes()),
                hex(row_id.as_bytes()),
                token.position as u32
            )
        })
        .collect())
}

pub(crate) struct Changes {
    remove: Vec<String>,
    insert: Vec<String>,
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
        for entry in keys(table, index, key, row)? {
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
    if !schema.indexes.iter().any(eligible) || version(tx)? < VERSION {
        return Ok(None);
    }
    let entries = tx.open_table(POSTINGS).map_err(storage)?;
    let rows = tx.open_table(crate::storage::ROWS).map_err(storage)?;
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
            if let Some(old) = rows.get(key.as_str()).map_err(storage)? {
                let row: Row = serde_json::from_slice(old.value()).map_err(storage)?;
                for entry in keys(table, index, key, &row)? {
                    if entries.get(entry.as_str()).map_err(storage)?.is_none() {
                        return Err(storage("missing fulltext posting"));
                    }
                    size = size.saturating_add(entry.len());
                    remove.push(entry);
                }
            }
            if let Some(value) = value {
                let row: Row = serde_json::from_slice(value).map_err(storage)?;
                for entry in keys(table, index, key, &row)? {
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

pub(crate) fn candidates(
    view: &View<'_>,
    table: &str,
    schema: &Schema,
    selection: &Expr,
    cancel: &AtomicBool,
) -> Result<Option<Vec<String>>> {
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
    let Some(selection) = required_match(selection) else {
        return Ok(None);
    };
    let Expr::MatchAgainst {
        columns,
        match_value,
        opt_search_modifier,
    } = selection
    else {
        return Ok(None);
    };
    if mode(opt_search_modifier)? != Mode::Natural
        || view.format_version()? < VERSION
        || view.temporary(table)?.is_some()
    {
        return Ok(None);
    }
    let index = index_for(Some(schema), columns)?;
    if !eligible(index) || index.id.is_none() {
        return Ok(None);
    }
    let leaves = parse_natural(search_string(match_value)?)?;
    // MO's natural-language search is a positional phrase (pkg/fulltext/
    // sql.go::patternToSql -> SqlPhrase). Every matching phrase contains its
    // first token; leave positions, residual predicates and score to MATCH.
    let Some(first) = leaves.first() else {
        return Ok(None);
    };
    let table_key = view.read_key(table)?;
    let prefix = prefix(&table_key, index)?;
    fn read(
        table: &impl ReadableTable<&'static str, u8>,
        prefix: &str,
        table_key: &str,
        word: &str,
        star: bool,
        cancel: &AtomicBool,
    ) -> Result<Option<Vec<String>>> {
        if table
            .get(format!("{prefix}!").as_str())
            .map_err(storage)?
            .is_none()
        {
            return Ok(None);
        }
        let start = format!("{prefix}w/{}", hex(word.as_bytes()));
        let start = if star { start } else { format!("{start}/") };
        let end = format!("{start}\u{7f}");
        let mut rows = BTreeSet::new();
        let mut bytes = 0usize;
        for item in table.range(start.as_str()..end.as_str()).map_err(storage)? {
            check_cancel(cancel)?;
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
            bytes = bytes.saturating_add(row.len());
            if bytes > MAX_SCAN {
                // A selective relational predicate may be cheaper than this
                // posting list. Preserve its existing access path instead of
                // turning the optional optimization into a query failure.
                return Ok(None);
            }
            rows.insert(row);
        }
        Ok(Some(rows.into_iter().collect()))
    }
    match view {
        View::Read(tx, _, _) => read(
            &tx.open_table(POSTINGS).map_err(storage)?,
            &prefix,
            &table_key,
            &first.text,
            first.star,
            cancel,
        ),
        View::Write(tx, _, _) => read(
            &tx.open_table(POSTINGS).map_err(storage)?,
            &prefix,
            &table_key,
            &first.text,
            first.star,
            cancel,
        ),
    }
}
