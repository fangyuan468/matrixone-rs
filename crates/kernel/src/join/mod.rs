//! Shared join planning, budget, and 3b/3c compatibility helpers.
//! Legacy join execution has been retired in favor of `crate::execute`.

pub(crate) mod budget;
pub(crate) mod fulltext;
pub(crate) mod planner;

use crate::batch::BatchRow;
use crate::context::EvalContext;
use crate::types::{Cell, Error, Field, Kind, Reply, Result, Row, Schema};
use sqlparser::ast::{Expr, Ident, Query, TableFactor, VisitMut, VisitorMut};
use std::ops::{ControlFlow, Range};
use std::sync::atomic::AtomicBool;

#[cfg(test)]
thread_local! {
    pub(crate) static BATCH_DERIVED_TRACE: std::cell::RefCell<(usize, usize, usize, usize)> =
        const { std::cell::RefCell::new((0, 0, 0, 0)) };
    pub(crate) static BATCH_DERIVED_FALLBACK_TRACE: std::cell::Cell<usize> =
        const { std::cell::Cell::new(0) };
}

// TODO(cut-3b/3c): retained for `derived_query.rs` and `snapshots.rs`.
fn row_cell_payload(cell: &Cell) -> usize {
    match cell {
        Cell::Decimal(v)
        | Cell::Date(v)
        | Cell::DateTime(v)
        | Cell::Timestamp(v)
        | Cell::Json(v)
        | Cell::Text(v) => v.len(),
        Cell::Binary(v) => v.len(),
        _ => 0,
    }
}

// TODO(cut-3b/3c): retained for `derived_query.rs` and `snapshots.rs`.
pub(crate) fn row_size(row: &Row) -> usize {
    let payload: usize = row.iter().map(row_cell_payload).sum();
    std::mem::size_of::<Row>()
        .saturating_add(row.len().saturating_mul(std::mem::size_of::<Cell>()))
        .saturating_add(payload)
}

// TODO(cut-3b/3c): retained for `subquery.rs`.
#[derive(Clone, Copy, PartialEq, Eq)]
enum HashKind {
    Signed,
    Unsigned,
    Float,
    Date,
    DateTime,
    Timestamp,
    Time,
    Text,
    Binary,
}

fn hash_kind(kind: &Kind) -> Option<HashKind> {
    match kind {
        Kind::Int | Kind::Int8 | Kind::Int16 | Kind::Int24 | Kind::Int32 => Some(HashKind::Signed),
        Kind::Uint8 | Kind::Uint16 | Kind::Uint24 | Kind::Uint32 | Kind::Uint64 => {
            Some(HashKind::Unsigned)
        }
        Kind::Float | Kind::Float32 => Some(HashKind::Float),
        Kind::Date => Some(HashKind::Date),
        Kind::DateTime(_) => Some(HashKind::DateTime),
        Kind::Timestamp(_) => Some(HashKind::Timestamp),
        Kind::Time(_) => Some(HashKind::Time),
        kind if kind.is_text() => Some(HashKind::Text),
        kind if kind.is_binary() => Some(HashKind::Binary),
        _ => None,
    }
}

// TODO(cut-3b/3c): retained for `subquery.rs`.
pub(crate) fn hash_compatible(left: &Kind, right: &Kind) -> bool {
    if (matches!(left, Kind::Uint64) && right.is_integer() && !matches!(right, Kind::Uint64))
        || (matches!(right, Kind::Uint64) && left.is_integer() && !matches!(left, Kind::Uint64))
    {
        return false;
    }
    let (Some(left_family), Some(right_family)) = (hash_kind(left), hash_kind(right)) else {
        return false;
    };
    if matches!(
        left_family,
        HashKind::DateTime | HashKind::Timestamp | HashKind::Time
    ) {
        left == right
    } else {
        left_family == right_family
    }
}

// TODO(cut-3b/3c): retained for `subquery.rs`.
#[derive(Clone, Hash, PartialEq, Eq)]
pub(crate) enum HashKey {
    Scalar(crate::keys::EqualityKey),
    Row(Vec<crate::keys::EqualityKey>),
}

fn join_equality_key(cell: &Cell) -> Result<crate::keys::EqualityKey> {
    if let Cell::Decimal(value) = cell {
        let Some(mut value) = crate::decimal::FixedDecimal::parse(value) else {
            return crate::keys::equality_key(cell);
        };
        while value.scale > 0 && value.coefficient % 10 == 0 {
            value.coefficient /= 10;
            value.scale -= 1;
        }
        let Cell::Decimal(value) = value.into_cell() else {
            unreachable!();
        };
        return Ok(crate::keys::EqualityKey::Decimal(value));
    }
    crate::keys::equality_key(cell)
}

// TODO(cut-3b/3c): retained for `subquery.rs`.
pub(crate) fn hash_key(row: &[Cell], columns: &[usize]) -> Result<Option<HashKey>> {
    if let [column] = columns {
        let cell = &row[*column];
        if *cell == Cell::Null {
            return Ok(None);
        }
        return Ok(Some(HashKey::Scalar(join_equality_key(cell)?)));
    }
    let mut key = Vec::with_capacity(columns.len());
    for &column in columns {
        let cell = &row[column];
        if *cell == Cell::Null {
            return Ok(None);
        }
        key.push(join_equality_key(cell)?);
    }
    Ok(Some(HashKey::Row(key)))
}

// TODO(cut-3b/3c): retained for `subquery.rs`.
pub(crate) fn batch_hash_key(row: BatchRow<'_>, columns: &[usize]) -> Result<Option<HashKey>> {
    if let [column] = columns {
        let value = row.value(*column)?;
        return if value.is_null() {
            Ok(None)
        } else {
            Ok(Some(HashKey::Scalar(join_equality_key(
                &value.into_cell(),
            )?)))
        };
    }
    let mut key = Vec::with_capacity(columns.len());
    for &column in columns {
        let value = row.value(column)?;
        if value.is_null() {
            return Ok(None);
        }
        key.push(join_equality_key(&value.into_cell())?);
    }
    Ok(Some(HashKey::Row(key)))
}

struct InnerSource {
    alias: String,
    fields: Vec<Field>,
    offset: usize,
}

/// Bind expressions in an inner-join scope using the same name resolution as
/// the row executor. Each returned range identifies one relation instance in
/// the flattened slot domain; repeated references to a table remain distinct.
pub(crate) fn bind_inner_slots(
    inputs: &[(TableFactor, Schema)],
    expressions: &mut [Expr],
) -> Result<Vec<Range<usize>>> {
    bind_inner_slots_scoped(inputs, expressions, &[], None)
}

pub(crate) fn bind_inner_slots_scoped(
    inputs: &[(TableFactor, Schema)],
    expressions: &mut [Expr],
    on_scopes: &[Option<Range<usize>>],
    outer: Option<&crate::context::OuterScope<'_>>,
) -> Result<Vec<Range<usize>>> {
    let mut sources: Vec<InnerSource> = Vec::with_capacity(inputs.len());
    let mut ranges = Vec::with_capacity(inputs.len());
    let mut offset = 0usize;
    for (factor, schema) in inputs {
        let TableFactor::Table { name, alias, .. } = factor else {
            return Err(Error::unsupported(
                "inner graph requires ordinary relations",
            ));
        };
        let alias = alias
            .as_ref()
            .map(|alias| alias.name.value.clone())
            .or_else(|| name.0.last().map(|name| name.value.clone()))
            .ok_or_else(|| Error::unsupported("empty relation name"))?;
        if sources
            .iter()
            .any(|s| crate::schema::name_eq(&s.alias, &alias))
        {
            return Err(Error::new(
                20301,
                "HY000",
                format!("invalid input: table '{alias}' specified more than once"),
            ));
        }
        let end = offset
            .checked_add(schema.fields.len())
            .ok_or_else(|| Error::resource("inner graph slot count overflow"))?;
        ranges.push(offset..end);
        sources.push(InnerSource {
            alias,
            fields: schema.fields.clone(),
            offset,
        });
        offset = end;
    }

    let resolve = |visible: &[InnerSource],
                   qualifier: Option<&Ident>,
                   column: &Ident|
     -> Result<Option<Expr>> {
        if column.value.starts_with("__mors_join_") {
            return Err(Error::unsupported("reserved column name"));
        }
        if column.quote_style == Some('[') && column.value == "__mors_update_row_key" {
            let Some(qualifier) = qualifier else {
                return Ok(None);
            };
            for source in visible {
                if source
                    .fields
                    .last()
                    .is_some_and(|f| f.name == "__mors_row_key")
                    && crate::schema::name_eq(&source.alias, &qualifier.value)
                {
                    return Ok(Some(Expr::Identifier(Ident::new(format!(
                        "__mors_join_{}",
                        source.offset + source.fields.len() - 1
                    )))));
                }
            }
            return Err(Error::unsupported(
                "UPDATE target row identity is unavailable",
            ));
        }
        let mut matched: Option<usize> = None;
        for source in visible {
            if let Some(qualifier) = qualifier
                && !crate::schema::name_eq(&source.alias, &qualifier.value)
            {
                continue;
            }
            for (idx, field) in source.fields.iter().enumerate() {
                if field.name == "__mors_row_key" {
                    continue;
                }
                if crate::schema::name_eq(&field.name, &column.value) {
                    if matched.is_some() {
                        return Err(Error::new(
                            1052,
                            "23000",
                            format!("Column '{}' in field list is ambiguous", column.value),
                        ));
                    }
                    matched = Some(source.offset + idx);
                }
            }
        }
        Ok(matched.map(|slot| Expr::Identifier(Ident::new(format!("__mors_join_{slot}")))))
    };

    type ResolveIdent<'a> = &'a dyn Fn(Option<&Ident>, &Ident) -> Result<Option<Expr>>;
    struct FixedColumns<'a> {
        resolve: ResolveIdent<'a>,
        query_depth: usize,
    }
    impl VisitorMut for FixedColumns<'_> {
        type Break = Error;
        fn pre_visit_query(&mut self, _: &mut Query) -> ControlFlow<Error> {
            self.query_depth += 1;
            ControlFlow::Continue(())
        }
        fn post_visit_query(&mut self, _: &mut Query) -> ControlFlow<Error> {
            self.query_depth = self.query_depth.saturating_sub(1);
            ControlFlow::Continue(())
        }
        fn post_visit_expr(&mut self, expr: &mut Expr) -> ControlFlow<Error> {
            if self.query_depth > 0 {
                return ControlFlow::Continue(());
            }
            if let Expr::MatchAgainst { columns, .. } = expr {
                for col in columns.iter_mut() {
                    if let Some((q, n)) = crate::fulltext::column_parts(col) {
                        let q_ident = Ident::new(q);
                        let n_ident = Ident::new(n);
                        match (self.resolve)(Some(&q_ident), &n_ident) {
                            Ok(Some(Expr::Identifier(id))) => col.value = id.value,
                            Ok(_) => {}
                            Err(error) => return ControlFlow::Break(error),
                        }
                    } else {
                        match (self.resolve)(None, col) {
                            Ok(Some(Expr::Identifier(id))) => col.value = id.value,
                            Ok(_) => {}
                            Err(error) => return ControlFlow::Break(error),
                        }
                    }
                }
                return ControlFlow::Continue(());
            }
            let found = match expr {
                Expr::Identifier(name) if !crate::bind::is_unquoted_variable(name) => {
                    (self.resolve)(None, name)
                }
                Expr::CompoundIdentifier(parts)
                    if (parts.len() == 2 || parts.len() == 3)
                        && !crate::bind::is_unquoted_variable(&parts[0]) =>
                {
                    (self.resolve)(Some(&parts[parts.len() - 2]), parts.last().unwrap())
                }
                Expr::CompoundIdentifier(parts) if parts.len() > 3 => {
                    let full = parts
                        .iter()
                        .map(|p| p.value.as_str())
                        .collect::<Vec<_>>()
                        .join(".");
                    return ControlFlow::Break(Error::new(
                        1054,
                        "42S22",
                        format!("Unknown column '{full}'"),
                    ));
                }
                _ => return ControlFlow::Continue(()),
            };
            match found {
                Ok(Some(replacement)) => {
                    *expr = replacement;
                    ControlFlow::Continue(())
                }
                Ok(None) => ControlFlow::Continue(()),
                Err(error) => ControlFlow::Break(error),
            }
        }
    }

    for (index, expr) in expressions.iter_mut().enumerate() {
        let range = on_scopes.get(index).and_then(Option::as_ref);
        let visible = range.map_or(sources.as_slice(), |range| &sources[range.clone()]);
        let resolve_expr = |qualifier: Option<&Ident>, column: &Ident| {
            let result = resolve(visible, qualifier, column)?;
            if result.is_none()
                && range.is_some()
                && let Some(qualifier) = qualifier
                && !visible
                    .iter()
                    .any(|source| crate::schema::name_eq(&source.alias, &qualifier.value))
                && sources
                    .iter()
                    .any(|source| crate::schema::name_eq(&source.alias, &qualifier.value))
                && crate::context::resolve_outer(outer, Some(&qualifier.value), &column.value)?
                    .is_none()
            {
                return Err(Error::new(1054, "42S22", "unknown column in 'on clause'"));
            }
            Ok(result)
        };
        let mut visitor = FixedColumns {
            resolve: &resolve_expr,
            query_depth: 0,
        };
        if let ControlFlow::Break(error) = expr.visit(&mut visitor) {
            return Err(error);
        }
    }
    Ok(ranges)
}

// TODO(cut-3b/3c): retained for `derived_query.rs`.
pub(crate) type SystemExecutor<'a> = dyn Fn(&str) -> Result<Option<Vec<(String, Row)>>> + 'a;

// TODO(cut-3b/3c): retained for `derived_query.rs`.
pub(crate) enum ProjectionInput<'a> {
    Row(&'a [Cell]),
}

// TODO(cut-3b/3c): retained for `derived_query.rs`.
pub(crate) type ProjectionVisitor<'a> = dyn FnMut(ProjectionInput<'_>) -> Result<bool> + 'a;

// TODO(cut-3b/3c): retained for `derived_query.rs`.
#[allow(clippy::too_many_arguments)]
pub(crate) fn projected_batches(
    query: &Query,
    view: &crate::storage::View<'_>,
    context: EvalContext<'_>,
    cancel: &AtomicBool,
    _depth: usize,
    _execute_system: &SystemExecutor<'_>,
    _output: &Schema,
    consume: &mut ProjectionVisitor<'_>,
) -> Result<()> {
    let Some((reply, _)) = crate::execute::route::Route::select_general_for_caller(
        query, view, None, context, cancel, false, None,
    )?
    else {
        return Err(Error::resource("projected join batches unavailable"));
    };
    let mut rows = reply.rows;
    let _ = Reply {
        rows: Vec::new(),
        ..reply
    };
    for row in rows.drain(..) {
        if !consume(ProjectionInput::Row(&row))? {
            break;
        }
    }
    Ok(())
}
