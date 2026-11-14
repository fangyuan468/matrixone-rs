//! Independent scalar and predicate subqueries within the caller's transaction view.
use super::*;
use crate::aggregate::Key;
use crate::context::Subqueries;
use crate::types::{Cell, Row, Schema, bad};
use sqlparser::ast::Query;
use std::{cell::Cell as Counter, collections::HashMap, rc::Rc};

#[derive(Clone, Copy, PartialEq)]
enum KeyKind {
    Integer,
    Float,
    Text,
    Binary,
    Date,
    DateTime,
    Timestamp,
    Time,
}

impl KeyKind {
    fn of(value: &Cell) -> Option<Self> {
        Some(match value {
            Cell::Int(_) | Cell::UInt(_) => Self::Integer,
            Cell::Float(value) if value.is_finite() => Self::Float,
            Cell::Text(_) => Self::Text,
            Cell::Binary(_) => Self::Binary,
            Cell::Date(_) => Self::Date,
            Cell::DateTime(_) => Self::DateTime,
            Cell::Timestamp(_) => Self::Timestamp,
            Cell::Time(_) => Self::Time,
            _ => return None,
        })
    }

    fn key(self, value: &Cell) -> Option<Key> {
        match (self, value) {
            (Self::Integer, Cell::Int(value)) => Some(Key::Int(*value)),
            (Self::Integer, Cell::UInt(value)) => {
                Some(i64::try_from(*value).map_or(Key::UInt(*value), Key::Int))
            }
            (Self::Float, Cell::Float(_))
            | (Self::Text, Cell::Text(_))
            | (Self::Binary, Cell::Binary(_))
            | (Self::Date, Cell::Date(_))
            | (Self::DateTime, Cell::DateTime(_))
            | (Self::Timestamp, Cell::Timestamp(_))
            | (Self::Time, Cell::Time(_)) => crate::aggregate::key(value).ok(),
            _ => None,
        }
    }
}

enum InIndex {
    Scalar(ScalarInIndex),
    Row(RowInIndex),
}

struct ScalarInIndex {
    // A null-only build needs no key representation and always probes UNKNOWN.
    kind: Option<KeyKind>,
    buckets: HashMap<Key, Vec<usize>>,
    has_null: bool,
}

struct RowInIndex {
    kinds: Vec<Option<KeyKind>>,
    buckets: HashMap<Vec<Key>, Vec<usize>>,
    null_rows: Vec<usize>,
}

#[derive(Clone)]
enum Membership {
    Indexed(Rc<InIndex>),
    Scan,
}

struct Entry {
    query: Query,
    schema: Schema,
    rows: Option<Rc<Vec<Row>>>,
    exists: Option<bool>,
    membership: Option<Membership>,
}

pub(super) struct Execution<'a, 'v> {
    session: &'a Session,
    view: &'a View<'v>,
    context: EvalContext<'a>,
    entries: RefCell<Vec<Entry>>,
    depth: Counter<usize>,
    bytes: Counter<usize>,
    hash_bytes: Counter<usize>,
    comparisons: Counter<usize>,
}

struct Depth<'a>(&'a Counter<usize>);
impl Drop for Depth<'_> {
    fn drop(&mut self) {
        self.0.set(self.0.get() - 1);
    }
}

impl<'a, 'v> Execution<'a, 'v> {
    pub(super) fn new(session: &'a Session, view: &'a View<'v>, context: EvalContext<'a>) -> Self {
        Self {
            session,
            view,
            context,
            entries: RefCell::new(Vec::new()),
            depth: Counter::new(0),
            bytes: Counter::new(0),
            hash_bytes: Counter::new(0),
            comparisons: Counter::new(0),
        }
    }

    fn enter(&self) -> Result<Depth<'_>> {
        check_cancel(&self.session.cancel)?;
        if self.depth.get() >= 8 {
            return Err(Error::resource("more than 8 nested subqueries"));
        }
        self.depth.set(self.depth.get() + 1);
        Ok(Depth(&self.depth))
    }

    fn execute(&self, query: &Query, prepare: bool, exists_only: bool) -> Result<(Reply, Schema)> {
        let _depth = self.enter()?;
        crate::sql::validate_subquery(query)?;
        let context = EvalContext {
            subqueries: Some(self),
            exists_only,
            ..self.context
        };
        derived_query::select(self.session, query, self.view, context, prepare)
    }

    fn materialize(&self, query: &Query, exists_only: bool) -> Result<Vec<Row>> {
        let expected = self.schema(query)?;
        let (reply, actual) = self.execute(query, false, exists_only)?;
        if expected.fields.len() != actual.fields.len()
            || expected
                .fields
                .iter()
                .zip(&actual.fields)
                .any(|(a, b)| a.kind != b.kind)
        {
            return Err(storage("subquery schema changed during execution"));
        }
        let bytes = self
            .bytes
            .get()
            .saturating_add(serde_json::to_vec(&reply.rows).map_err(storage)?.len());
        if bytes > MAX_RESULT {
            return Err(Error::resource(
                "subqueries exceed 4 MiB materialization budget",
            ));
        }
        self.bytes.set(bytes);
        Ok(reply.rows)
    }

    fn compare_row(&self) -> Result<()> {
        check_cancel(&self.session.cancel)?;
        let count = self.comparisons.get().saturating_add(1);
        if count > 1_000_000 {
            return Err(Error::resource(
                "subqueries exceed 1000000 comparison budget",
            ));
        }
        self.comparisons.set(count);
        Ok(())
    }

    fn compare_in_row(values: &[Cell], row: &[Cell]) -> Result<Option<bool>> {
        if values.len() != row.len() {
            return Err(bad("IN row values have different lengths"));
        }
        let mut unknown = false;
        for (value, other) in values.iter().zip(row) {
            if *value == Cell::Null || *other == Cell::Null {
                unknown = true;
            } else if !crate::expr::compare(value, other)?.is_eq() {
                return Ok(Some(false));
            }
        }
        Ok(if unknown { None } else { Some(true) })
    }

    fn scan_in(&self, rows: &[Row], values: &[Cell], negated: bool) -> Result<Cell> {
        let mut unknown = false;
        for row in rows {
            self.compare_row()?;
            if values.len() == 1 && row.len() != 1 {
                return Err(bad("IN subquery must return one column"));
            }
            match Self::compare_in_row(values, row)? {
                Some(true) => return Ok(Cell::Int(i64::from(!negated))),
                Some(false) => {}
                None => unknown = true,
            }
        }
        if unknown {
            Ok(Cell::Null)
        } else {
            Ok(Cell::Int(i64::from(negated)))
        }
    }

    fn membership(&self, query: &Query) -> Result<(Rc<Vec<Row>>, Membership)> {
        let rows = self.rows(query)?;
        if let Some(membership) = self
            .entries
            .borrow()
            .iter()
            .find(|entry| &entry.query == query)
            .and_then(|entry| entry.membership.clone())
        {
            return Ok((rows, membership));
        }
        let membership = self.build_membership(&rows)?;
        let mut entries = self.entries.borrow_mut();
        let entry = entries
            .iter_mut()
            .find(|entry| &entry.query == query)
            .unwrap();
        entry.membership = Some(membership.clone());
        Ok((rows, membership))
    }

    fn build_membership(&self, rows: &[Row]) -> Result<Membership> {
        if rows.first().is_none_or(|row| row.len() == 1) {
            self.build_scalar_membership(rows)
        } else {
            self.build_row_membership(rows)
        }
    }

    fn build_scalar_membership(&self, rows: &[Row]) -> Result<Membership> {
        let mut kind = None;
        let mut has_null = false;
        for row in rows {
            check_cancel(&self.session.cancel)?;
            let [other] = row.as_slice() else {
                return Err(bad("IN subquery must return one column"));
            };
            if *other == Cell::Null {
                has_null = true;
                continue;
            }
            let Some(current) = KeyKind::of(other) else {
                return Ok(Membership::Scan);
            };
            if kind.is_some_and(|kind| kind != current) {
                return Ok(Membership::Scan);
            }
            kind = Some(current);
        }
        let mut buckets = HashMap::new();
        for (position, row) in rows.iter().enumerate() {
            check_cancel(&self.session.cancel)?;
            let other = &row[0];
            if *other == Cell::Null {
                continue;
            }
            let key = kind
                .and_then(|kind| kind.key(other))
                .ok_or_else(|| bad("invalid IN subquery hash key"))?;
            // Charge every transient key and bucket index, including duplicates.
            let bytes = self
                .hash_bytes
                .get()
                .saturating_add(std::mem::size_of::<Key>())
                .saturating_add(std::mem::size_of::<Vec<usize>>())
                .saturating_add(std::mem::size_of::<usize>())
                .saturating_add(crate::aggregate::payload(other));
            if bytes > MAX_RESULT {
                return Err(Error::resource("subquery hash build exceeds 4 MiB"));
            }
            self.hash_bytes.set(bytes);
            buckets.entry(key).or_insert_with(Vec::new).push(position);
        }
        Ok(Membership::Indexed(Rc::new(InIndex::Scalar(
            ScalarInIndex {
                kind,
                buckets,
                has_null,
            },
        ))))
    }

    fn build_row_membership(&self, rows: &[Row]) -> Result<Membership> {
        let width = rows.first().map_or(0, Vec::len);
        let mut kinds = vec![None; width];
        for row in rows {
            check_cancel(&self.session.cancel)?;
            if row.len() != width {
                return Err(bad("IN row values have different lengths"));
            }
            for (other, kind) in row.iter().zip(&mut kinds) {
                if *other == Cell::Null {
                    continue;
                }
                let Some(current) = KeyKind::of(other) else {
                    return Ok(Membership::Scan);
                };
                if kind.is_some_and(|kind| kind != current) {
                    return Ok(Membership::Scan);
                }
                *kind = Some(current);
            }
        }
        let mut buckets = HashMap::new();
        let mut null_rows = Vec::new();
        for (position, row) in rows.iter().enumerate() {
            check_cancel(&self.session.cancel)?;
            if row.contains(&Cell::Null) {
                let bytes = self
                    .hash_bytes
                    .get()
                    .saturating_add(std::mem::size_of::<usize>());
                if bytes > MAX_RESULT {
                    return Err(Error::resource("subquery hash build exceeds 4 MiB"));
                }
                self.hash_bytes.set(bytes);
                null_rows.push(position);
                continue;
            }
            let key = row
                .iter()
                .zip(&kinds)
                .map(|(other, kind)| {
                    kind.and_then(|kind| kind.key(other))
                        .ok_or_else(|| bad("invalid IN subquery hash key"))
                })
                .collect::<Result<Vec<_>>>()?;
            // Composite keys and residual NULL-row positions share the scalar budget.
            let bytes = self
                .hash_bytes
                .get()
                .saturating_add(std::mem::size_of::<Vec<Key>>())
                .saturating_add(std::mem::size_of::<Key>().saturating_mul(width))
                .saturating_add(std::mem::size_of::<Vec<usize>>())
                .saturating_add(std::mem::size_of::<usize>())
                .saturating_add(
                    row.iter()
                        .map(crate::aggregate::payload)
                        .fold(0usize, usize::saturating_add),
                );
            if bytes > MAX_RESULT {
                return Err(Error::resource("subquery hash build exceeds 4 MiB"));
            }
            self.hash_bytes.set(bytes);
            buckets.entry(key).or_insert_with(Vec::new).push(position);
        }
        Ok(Membership::Indexed(Rc::new(InIndex::Row(RowInIndex {
            kinds,
            buckets,
            null_rows,
        }))))
    }
}

impl Subqueries for Execution<'_, '_> {
    fn schema(&self, query: &Query) -> Result<Schema> {
        if let Some(schema) = self
            .entries
            .borrow()
            .iter()
            .find(|entry| &entry.query == query)
            .map(|entry| entry.schema.clone())
        {
            return Ok(schema);
        }
        let (_, schema) = self.execute(query, true, false)?;
        let mut entries = self.entries.borrow_mut();
        if entries.len() >= 32 {
            return Err(Error::resource("more than 32 independent subqueries"));
        }
        entries.push(Entry {
            query: query.clone(),
            schema: schema.clone(),
            rows: None,
            exists: None,
            membership: None,
        });
        Ok(schema)
    }

    fn rows(&self, query: &Query) -> Result<Rc<Vec<Row>>> {
        if let Some(rows) = self
            .entries
            .borrow()
            .iter()
            .find(|entry| &entry.query == query)
            .and_then(|entry| entry.rows.clone())
        {
            return Ok(rows);
        }
        let rows = Rc::new(self.materialize(query, false)?);
        let mut entries = self.entries.borrow_mut();
        let entry = entries
            .iter_mut()
            .find(|entry| &entry.query == query)
            .unwrap();
        entry.rows = Some(rows.clone());
        Ok(rows)
    }

    fn in_subquery(&self, query: &Query, values: &[Cell], negated: bool) -> Result<Cell> {
        let (rows, membership) = self.membership(query)?;
        if rows.is_empty() {
            return Ok(Cell::Int(i64::from(negated)));
        }
        if let Membership::Indexed(index) = membership {
            check_cancel(&self.session.cancel)?;
            match index.as_ref() {
                InIndex::Scalar(index) => {
                    let [value] = values else {
                        return Err(bad("IN row values have different lengths"));
                    };
                    if *value == Cell::Null {
                        return Ok(Cell::Null);
                    }
                    let Some(kind) = index.kind else {
                        return Ok(Cell::Null);
                    };
                    if let Some(key) = kind.key(value) {
                        if let Some(bucket) = index.buckets.get(&key) {
                            for &position in bucket {
                                self.compare_row()?;
                                if crate::expr::compare(value, &rows[position][0])?.is_eq() {
                                    return Ok(Cell::Int(i64::from(!negated)));
                                }
                            }
                        }
                        return if index.has_null {
                            Ok(Cell::Null)
                        } else {
                            Ok(Cell::Int(i64::from(negated)))
                        };
                    }
                }
                InIndex::Row(index) => {
                    if values.len() != index.kinds.len() {
                        return Err(bad("IN row values have different lengths"));
                    }
                    if values.contains(&Cell::Null) {
                        return self.scan_in(&rows, values, negated);
                    }
                    let key = values
                        .iter()
                        .zip(&index.kinds)
                        .map(|(value, kind)| kind.and_then(|kind| kind.key(value)))
                        .collect::<Option<Vec<_>>>();
                    if let Some(key) = key {
                        let mut unknown = false;
                        if let Some(bucket) = index.buckets.get(&key) {
                            for &position in bucket {
                                self.compare_row()?;
                                match Self::compare_in_row(values, &rows[position])? {
                                    Some(true) => {
                                        return Ok(Cell::Int(i64::from(!negated)));
                                    }
                                    Some(false) => {}
                                    None => unknown = true,
                                }
                            }
                        }
                        for &position in &index.null_rows {
                            self.compare_row()?;
                            match Self::compare_in_row(values, &rows[position])? {
                                Some(true) => return Ok(Cell::Int(i64::from(!negated))),
                                Some(false) => {}
                                None => unknown = true,
                            }
                        }
                        return if unknown {
                            Ok(Cell::Null)
                        } else {
                            Ok(Cell::Int(i64::from(negated)))
                        };
                    }
                }
            }
        }
        self.scan_in(&rows, values, negated)
    }

    fn exists(&self, query: &Query) -> Result<bool> {
        if let Some(exists) = self
            .entries
            .borrow()
            .iter()
            .find(|entry| &entry.query == query)
            .and_then(|entry| {
                entry
                    .rows
                    .as_ref()
                    .map(|rows| !rows.is_empty())
                    .or(entry.exists)
            })
        {
            return Ok(exists);
        }
        let exists = !self.materialize(query, true)?.is_empty();
        let mut entries = self.entries.borrow_mut();
        let entry = entries
            .iter_mut()
            .find(|entry| &entry.query == query)
            .unwrap();
        entry.exists = Some(exists);
        Ok(exists)
    }
}
