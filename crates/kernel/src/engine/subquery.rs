//! Independent scalar and predicate subqueries within the caller's transaction view.
use super::*;
use crate::context::Subqueries;
use crate::types::{Row, Schema};
use sqlparser::ast::Query;
use std::{cell::Cell as Counter, rc::Rc};

struct Entry {
    query: Query,
    schema: Schema,
    rows: Option<Rc<Vec<Row>>>,
    exists: Option<bool>,
}

pub(super) struct Execution<'a, 'v> {
    session: &'a Session,
    view: &'a View<'v>,
    context: EvalContext<'a>,
    entries: RefCell<Vec<Entry>>,
    depth: Counter<usize>,
    bytes: Counter<usize>,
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
}

impl Subqueries for Execution<'_, '_> {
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
