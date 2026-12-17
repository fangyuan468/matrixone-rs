//! Shared join planning, budget, and 3b/3c compatibility helpers.
//! Legacy join execution has been retired in favor of `crate::execute`.

pub(crate) mod budget;
pub(crate) mod fulltext;
pub(crate) mod planner;

use crate::batch::BatchRow;
use crate::types::{Cell, Error, Field, Kind, Result, Row, Schema};
use sqlparser::ast::{Expr, Ident, Query, TableFactor, VisitMut, VisitorMut};
use std::ops::{ControlFlow, Range};

// Used by snapshot and raw subquery row accounting.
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

// Used by snapshot and raw subquery row accounting.
pub(crate) fn row_size(row: &Row) -> usize {
    let payload: usize = row.iter().map(row_cell_payload).sum();
    std::mem::size_of::<Row>()
        .saturating_add(row.len().saturating_mul(std::mem::size_of::<Cell>()))
        .saturating_add(payload)
}

// TODO(cut-3c): retained for `subquery.rs`.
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

// TODO(cut-3c): retained for `subquery.rs`.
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

// TODO(cut-3c): retained for `subquery.rs`.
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

// TODO(cut-3c): retained for `subquery.rs`.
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

// TODO(cut-3c): retained for `subquery.rs`.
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

/// The SQL spelling of a column before it is resolved in a visible scope.
pub(crate) struct ColumnReference<'a> {
    pub(crate) database: Option<&'a Ident>,
    pub(crate) qualifier: Option<&'a Ident>,
    pub(crate) column: &'a Ident,
}

pub(crate) fn column_reference(expr: &Expr) -> Option<ColumnReference<'_>> {
    let (database, qualifier, column) = match expr {
        Expr::Identifier(column) if !crate::bind::is_unquoted_variable(column) => {
            (None, None, column)
        }
        Expr::CompoundIdentifier(parts)
            if !parts.first().is_some_and(crate::bind::is_unquoted_variable) =>
        {
            match parts.as_slice() {
                [qualifier, column] => (None, Some(qualifier), column),
                [database, qualifier, column] => (Some(database), Some(qualifier), column),
                _ => return None,
            }
        }
        _ => return None,
    };
    Some(ColumnReference {
        database,
        qualifier,
        column,
    })
}

pub(crate) enum ColumnLookup {
    Found { slot: usize, relation: usize },
    Ambiguous,
    MissingInRelation,
    NotFound,
}

/// Resolve one column over the caller's visible relation instances, in slot order.
pub(crate) fn resolve_column_slot<'a>(
    qualifier: Option<&Ident>,
    column: &Ident,
    sources: impl IntoIterator<Item = (&'a str, &'a [Field], usize)>,
) -> ColumnLookup {
    let mut found = None;
    let mut saw_qualifier = false;
    for (relation, (alias, fields, offset)) in sources.into_iter().enumerate() {
        if let Some(qualifier) = qualifier {
            if !crate::schema::name_eq(alias, &qualifier.value) {
                continue;
            }
            saw_qualifier = true;
        }
        for (index, field) in fields.iter().enumerate() {
            if field.name != "__mors_row_key"
                && crate::schema::name_eq(&field.name, &column.value)
                && found
                    .replace(ColumnLookup::Found {
                        slot: offset + index,
                        relation,
                    })
                    .is_some()
            {
                return ColumnLookup::Ambiguous;
            }
        }
    }
    found.unwrap_or(if saw_qualifier {
        ColumnLookup::MissingInRelation
    } else {
        ColumnLookup::NotFound
    })
}

struct InnerSource {
    alias: String,
    fields: Vec<Field>,
    offset: usize,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum InnerSlotBinding {
    Permissive,
    Strict,
    WithoutOuterScope,
}

/// Bind expressions in an inner-join scope using the same name resolution as
/// the row executor. Each returned range identifies one relation instance in
/// the flattened slot domain; repeated references to a table remain distinct.
pub(crate) fn bind_inner_slots(
    inputs: &[(TableFactor, Schema)],
    expressions: &mut [Expr],
) -> Result<Vec<Range<usize>>> {
    bind_inner_slots_scoped(inputs, expressions, &[], None, InnerSlotBinding::Permissive)
}

pub(crate) fn bind_inner_slots_scoped(
    inputs: &[(TableFactor, Schema)],
    expressions: &mut [Expr],
    on_scopes: &[Option<Range<usize>>],
    outer: Option<&crate::context::OuterScope<'_>>,
    binding: InnerSlotBinding,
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
        match resolve_column_slot(
            qualifier,
            column,
            visible.iter().map(|source| {
                (
                    source.alias.as_str(),
                    source.fields.as_slice(),
                    source.offset,
                )
            }),
        ) {
            ColumnLookup::Found { slot, .. } => Ok(Some(Expr::Identifier(Ident::new(format!(
                "__mors_join_{slot}"
            ))))),
            ColumnLookup::Ambiguous => Err(Error::new(
                1052,
                "23000",
                format!("Column '{}' in field list is ambiguous", column.value),
            )),
            ColumnLookup::MissingInRelation | ColumnLookup::NotFound => Ok(None),
        }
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
        fn pre_visit_expr(&mut self, expr: &mut Expr) -> ControlFlow<Error> {
            if self.query_depth == 0
                && let Expr::Function(function) = expr
            {
                crate::temporal_interval::normalize_unit_argument(function);
            }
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
            if let Expr::CompoundIdentifier(parts) = expr
                && parts.len() > 3
            {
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
            let Some(column) = column_reference(expr) else {
                return ControlFlow::Continue(());
            };
            let found = (self.resolve)(column.qualifier, column.column);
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
                if binding == InnerSlotBinding::WithoutOuterScope {
                    // A later local alias is invisible here. An enclosing
                    // query could still provide the same qualifier.
                    return Ok(None);
                }
                return Err(Error::new(1054, "42S22", "unknown column in 'on clause'"));
            }
            if binding == InnerSlotBinding::Strict && result.is_none() {
                let qualified_local = qualifier.is_some_and(|qualifier| {
                    visible
                        .iter()
                        .any(|source| crate::schema::name_eq(&source.alias, &qualifier.value))
                });
                if !qualified_local
                    && crate::context::resolve_outer(
                        outer,
                        qualifier.map(|name| name.value.as_str()),
                        &column.value,
                    )?
                    .is_some()
                {
                    return Ok(None);
                }
                let message = match qualifier {
                    Some(name)
                        if !qualified_local
                            && !crate::context::outer_qualifier_exists(outer, &name.value) =>
                    {
                        return Err(crate::bind::missing_table_qualifier(&name.value));
                    }
                    _ => format!("invalid input: column {} does not exist", column.value),
                };
                return Err(Error::new(20301, "HY000", message));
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
