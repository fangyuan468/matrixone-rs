//! Bounded correlated and independent subqueries in the caller's transaction view.
use super::*;

use crate::context::{
    OuterColumn, OuterScope, RelationStatistics, Subqueries, ViewBinder, ViewIdentity, ViewScope,
    scope_frames,
};
use crate::execute::route::{BoundRowSubquery, RowSubqueryBudget};
use crate::types::{Cell, Schema, bad};
use sqlparser::ast::{
    BinaryOperator, Expr, Ident, ObjectName, Query, SetExpr, TableFactor, Value, Visit, Visitor,
};
use std::{
    any::Any,
    cell::Cell as Counter,
    collections::{HashMap, HashSet},
    ops::ControlFlow,
    rc::Rc,
};

#[cfg(test)]
thread_local! {
    static EXISTS_PAIR_TEST_DISABLED: Counter<bool> = const { Counter::new(false) };
    static BATCH_EXISTS_TRACE: Counter<(usize, usize)> = const { Counter::new((0, 0)) };
    static BATCH_MARK_TRACE: Counter<(usize, usize)> = const { Counter::new((0, 0)) };
    static CROSS_SCOPE_DISABLED: Counter<bool> = const { Counter::new(false) };
    static CROSS_SCOPE_MAX_ALTS: Counter<usize> = const { Counter::new(0) };
    static CROSS_SCOPE_HITS: Counter<usize> = const { Counter::new(0) };
}

const MAX_ALTERNATIVE_SCOPES: usize = 32;
const MAX_ALTERNATIVE_SCOPE_BYTES: usize = 64 * 1024;

fn batch_column(expr: &Expr, schema: &Schema, context: EvalContext<'_>) -> Result<Option<usize>> {
    Ok(match crate::bind::unparenthesized(expr) {
        Expr::Identifier(name) => crate::schema::field_index(schema, &name.value).ok(),
        Expr::CompoundIdentifier(parts) if (2..=3).contains(&parts.len()) => {
            crate::context::resolve_scope(
                Some(schema),
                context.scope_columns,
                &parts[parts.len() - 2].value,
                &parts[parts.len() - 1].value,
            )?
            .map(|resolved| resolved.index())
        }
        _ => None,
    })
}

#[derive(PartialEq, Eq)]
enum RowSubqueryMode {
    Scalar,
    In { integer_column: bool },
    Exists,
    Quantified { op: BinaryOperator, all: bool },
}

struct Entry {
    query: Query,
    scope: Rc<ScopeKey>,
    schema: Rc<Schema>,
    correlated: bool,
    cross_scope_eligible: bool,
    row_plans: Vec<(RowSubqueryMode, Rc<BoundRowSubquery>)>,
}

struct ScopeKey {
    database: String,
    frames: Vec<ScopeFrame>,
    alternatives: RefCell<Vec<ScopeKey>>,
    role: String,
    tenant: u64,
    sql_mode: String,
    security_invoker: bool,
    time_zone: *const crate::time_zone::TimeZone,
    division_error: bool,
    restricted_context: bool,
    candidate_primary_in: Option<(String, Query)>,
}

struct ScopeFrame {
    object: Option<(Option<u64>, Option<u64>)>,
    fields: Option<Vec<(String, crate::types::Kind)>>,
    columns: Vec<OuterColumn>,
}

impl ScopeKey {
    fn new(context: EvalContext<'_>, source: Option<&Schema>, restricted_context: bool) -> Self {
        Self {
            database: context.database.to_owned(),
            alternatives: RefCell::new(Vec::new()),
            role: context.current_role.to_owned(),
            tenant: context.tenant,
            sql_mode: context.sql_mode.to_owned(),
            security_invoker: context.view_security_invoker,
            time_zone: context.time_zone,
            division_error: context.division_by_zero_is_error,
            restricted_context,
            candidate_primary_in: context
                .candidate_primary_in
                .map(|candidate| (candidate.table.to_owned(), candidate.query.clone())),
            frames: scope_frames(context, source)
                .map(|(schema, columns)| ScopeFrame {
                    object: schema.map(|schema| (schema.database_id, schema.id)),
                    fields: schema.map(|schema| {
                        schema
                            .fields
                            .iter()
                            .map(|field| (field.name.clone(), field.kind.clone()))
                            .collect()
                    }),
                    columns: columns.to_vec(),
                })
                .collect(),
        }
    }

    fn byte_size(&self) -> usize {
        let mut bytes = std::mem::size_of::<Self>()
            .saturating_add(self.database.capacity())
            .saturating_add(self.role.capacity())
            .saturating_add(self.sql_mode.capacity());
        let mut seen_origins = HashSet::new();
        for frame in &self.frames {
            bytes = bytes.saturating_add(std::mem::size_of::<ScopeFrame>());
            if let Some(fields) = &frame.fields {
                bytes = bytes.saturating_add(
                    fields.capacity() * std::mem::size_of::<(String, crate::types::Kind)>(),
                );
                for (name, _) in fields {
                    bytes = bytes.saturating_add(name.capacity());
                }
            }
            bytes =
                bytes.saturating_add(frame.columns.capacity() * std::mem::size_of::<OuterColumn>());
            for column in &frame.columns {
                bytes = bytes
                    .saturating_add(column.qualifier.as_ref().map_or(0, String::capacity))
                    .saturating_add(column.name.capacity())
                    .saturating_add(column.storage_name.capacity());
                if let Some(origin) = &column.origin
                    && seen_origins.insert(std::sync::Arc::as_ptr(origin) as usize)
                {
                    bytes = bytes
                        .saturating_add(std::mem::size_of::<sqlparser::ast::TableFactor>())
                        .saturating_add(origin.to_string().len());
                }
            }
        }
        bytes
    }

    fn matches(&self, context: EvalContext<'_>, source: Option<&Schema>) -> bool {
        if self
            .candidate_primary_in
            .as_ref()
            .map(|(table, query)| (table.as_str(), query))
            != context
                .candidate_primary_in
                .map(|candidate| (candidate.table, candidate.query))
        {
            return false;
        }
        if self.restricted_context
            && (self.role != context.current_role
                || self.tenant != context.tenant
                || self.sql_mode != context.sql_mode
                || self.security_invoker != context.view_security_invoker
                || !std::ptr::eq(self.time_zone, context.time_zone)
                || self.division_error != context.division_by_zero_is_error
                || context.candidate_primary_in.is_some())
        {
            return false;
        }
        self.matches_frame(context, source)
            || self
                .alternatives
                .borrow()
                .iter()
                .any(|key| key.matches_frame(context, source))
    }

    fn matches_frame(&self, context: EvalContext<'_>, source: Option<&Schema>) -> bool {
        if self.database != context.database {
            return false;
        }
        let mut incoming = scope_frames(context, source);
        for frame in &self.frames {
            let Some((schema, columns)) = incoming.next() else {
                return false;
            };
            let same_fields = match (&frame.fields, schema) {
                (None, None) => true,
                (Some(fields), Some(schema)) => {
                    fields.len() == schema.fields.len()
                        && fields
                            .iter()
                            .zip(&schema.fields)
                            .all(|((name, kind), field)| *name == field.name && *kind == field.kind)
                }
                _ => false,
            };
            if frame.object != schema.map(|schema| (schema.database_id, schema.id))
                || !same_fields
                || frame.columns != columns
            {
                return false;
            }
        }
        incoming.next().is_none()
    }
}

pub(super) struct Execution<'a, 'v> {
    session: &'a Session,
    view: &'a View<'v>,
    view_definition: bool,
    view_security: Option<view_binding::SecurityContext<'a>>,
    select_context: Option<EvalContext<'a>>,
    entries: RefCell<Vec<Entry>>,
    row_subquery_budget: std::cell::OnceCell<RowSubqueryBudget>,
    depth: Counter<usize>,
    alternative_scopes: Counter<usize>,
    alternative_scope_bytes: Counter<usize>,
    relation_stats: RefCell<HashMap<String, crate::storage::ScanStats>>,
    scan_rows:
        RefCell<HashMap<(String, crate::storage::ScanCacheKey), Rc<crate::storage::CachedRows>>>,
}

struct Depth<'a>(&'a Counter<usize>);
impl Drop for Depth<'_> {
    fn drop(&mut self) {
        self.0.set(self.0.get() - 1);
    }
}

impl<'a, 'v> Execution<'a, 'v> {
    pub(super) fn new(session: &'a Session, view: &'a View<'v>, _context: EvalContext<'a>) -> Self {
        Self {
            session,
            view,
            view_definition: false,
            view_security: None,
            select_context: None,
            entries: RefCell::new(Vec::new()),
            row_subquery_budget: std::cell::OnceCell::new(),
            depth: Counter::new(0),
            alternative_scopes: Counter::new(0),
            alternative_scope_bytes: Counter::new(0),
            relation_stats: RefCell::new(HashMap::new()),
            scan_rows: RefCell::new(HashMap::new()),
        }
    }

    pub(super) fn for_select(
        session: &'a Session,
        view: &'a View<'v>,
        context: EvalContext<'a>,
    ) -> Self {
        let mut execution = Self::new(session, view, context);
        if view.is_committed_read()
            && matches!(view, View::Read(_, _, None))
            && session.temporary.is_none()
        {
            execution.select_context = Some(context);
        }
        execution
    }

    // The complete restricted view definition is authorized before binding or execution.
    pub(super) fn for_view(
        session: &'a Session,
        view: &'a View<'v>,
        context: EvalContext<'a>,
    ) -> Self {
        Self::for_view_security(
            session,
            view,
            context,
            view_binding::session_security(session),
        )
    }

    pub(super) fn for_view_security(
        session: &'a Session,
        view: &'a View<'v>,
        context: EvalContext<'a>,
        security: view_binding::SecurityContext<'a>,
    ) -> Self {
        let mut execution = Self::new(session, view, context);
        execution.view_definition = true;
        execution.view_security = Some(security);
        execution
    }

    fn enter(&self) -> Result<Depth<'_>> {
        check_cancel(&self.session.cancel)?;
        if self.depth.get() >= 8 {
            return Err(Error::resource("more than 8 nested subqueries"));
        }
        self.depth.set(self.depth.get() + 1);
        Ok(Depth(&self.depth))
    }

    fn describe(
        &self,
        query: &Query,
        caller: EvalContext<'_>,
        source: Option<&Schema>,
    ) -> Result<(Reply, Schema, bool)> {
        let _depth = self.enter()?;
        let query = crate::sql::subquery_body(query);
        crate::sql::validate_subquery(query)?;
        let correlated = Counter::new(false);
        let outer = OuterScope {
            schema: source,
            columns: caller.scope_columns.unwrap_or(&[]),
            row: None,
            parent: caller.outer,
            correlated: &correlated,
        };
        let context = EvalContext {
            subqueries: Some(self),
            outer: Some(&outer),
            scope_columns: None,
            exists_only: false,
            ..caller
        };
        let (reply, schema) = select_source::select(self.session, query, self.view, context, true)?;
        Ok((reply, schema, correlated.get()))
    }

    fn integer_mark_column(
        &self,
        left: Option<&Expr>,
        schema: Option<&Schema>,
        context: EvalContext<'_>,
    ) -> bool {
        let Some(schema) = schema else {
            return false;
        };
        let Some(column) = left.and_then(crate::bind::columns::column_reference) else {
            return false;
        };
        let index = match column.qualifier {
            None => crate::schema::field_index(schema, &column.column.value).ok(),
            Some(qualifier) => crate::context::resolve_scope(
                Some(schema),
                context.scope_columns,
                &qualifier.value,
                &column.column.value,
            )
            .ok()
            .flatten()
            .map(|column| column.index()),
        };
        index
            .and_then(|index| schema.fields.get(index))
            .is_some_and(|field| field.kind.is_integer())
    }

    fn row_subquery_plan(
        &self,
        query: &Query,
        context: EvalContext<'_>,
        source: Option<&Schema>,
        mode: RowSubqueryMode,
    ) -> Result<Rc<BoundRowSubquery>> {
        if let Some(cached) = self.entries.borrow().iter().find_map(|entry| {
            if entry.query != *query || !entry.scope.matches(context, source) {
                return None;
            }
            entry
                .row_plans
                .iter()
                .find(|(cached, _)| cached == &mode)
                .map(|(_, plan)| plan.clone())
        }) {
            return Ok(cached);
        }
        let (expected, correlated) = self.prepare_shared(query, context, source)?;
        if (mode == RowSubqueryMode::Scalar && expected.fields.len() != 1)
            || (matches!(mode, RowSubqueryMode::In { .. }) && expected.fields.is_empty())
        {
            return Err(crate::bind::scalar_subquery_column_count());
        }
        let hash_mark = !correlated
            && matches!(
                mode,
                RowSubqueryMode::In {
                    integer_column: true
                }
            )
            && matches!(expected.fields.as_slice(), [field] if field.kind.is_integer());
        let expression = match &mode {
            RowSubqueryMode::Scalar => Expr::Subquery(Box::new(query.clone())),
            RowSubqueryMode::Exists => Expr::Exists {
                subquery: Box::new(query.clone()),
                negated: false,
            },
            RowSubqueryMode::In { .. } => {
                // The caller evaluates IN's left operand with its ordinary coercion
                // rules. Bind its shape here and pass the actual values to MARK.
                let values = vec![Expr::Value(Value::Null); expected.fields.len()];
                let left = if values.len() == 1 {
                    Expr::Value(Value::Null)
                } else {
                    Expr::Tuple(values)
                };
                Expr::InSubquery {
                    expr: Box::new(left),
                    subquery: Box::new(query.clone()),
                    negated: false,
                }
            }
            RowSubqueryMode::Quantified { op, all } => {
                let left = Box::new(Expr::Value(Value::Null));
                let right = Box::new(Expr::Subquery(Box::new(query.clone())));
                if *all {
                    Expr::AllOp {
                        left,
                        compare_op: op.clone(),
                        right,
                    }
                } else {
                    Expr::AnyOp {
                        left,
                        compare_op: op.clone(),
                        right,
                        is_some: false,
                    }
                }
            }
        };
        if self.row_subquery_budget.get().is_none() {
            let budget = RowSubqueryBudget::new(context.cancel)?;
            let _ = self.row_subquery_budget.set(budget);
        }
        let budget = self
            .row_subquery_budget
            .get()
            .expect("bound subquery budget");
        let plan = BoundRowSubquery::bind(
            expression,
            source,
            self.view,
            context,
            (mode != RowSubqueryMode::Exists).then_some(expected.as_ref()),
            hash_mark,
            budget,
        )?
        .filter(|plan| plan.is_correlated() == correlated)
        .map(Rc::new)
        .ok_or_else(|| {
            Error::new(
                1105,
                "HY000",
                "subquery plan does not match its bound schema or dependencies",
            )
        })?;
        if let Some(entry) = self
            .entries
            .borrow_mut()
            .iter_mut()
            .find(|entry| entry.query == *query && entry.scope.matches(context, source))
        {
            entry.row_plans.push((mode, plan.clone()));
        }
        Ok(plan)
    }

    fn probe_row_subquery(
        &self,
        plan: &BoundRowSubquery,
        row: &[Cell],
        left: &[Cell],
        context: EvalContext<'_>,
    ) -> Result<Cell> {
        plan.probe(
            row,
            left,
            self.view,
            &self.session.engine.sequences,
            context,
            self.row_subquery_budget
                .get()
                .expect("bound subquery budget"),
        )
    }

    fn prepare_shared(
        &self,
        query: &Query,
        caller: EvalContext<'_>,
        source: Option<&Schema>,
    ) -> Result<(Rc<Schema>, bool)> {
        check_cancel(&self.session.cancel)?;
        if let Some((schema, correlated)) = self
            .entries
            .borrow()
            .iter()
            .find(|entry| &entry.query == query && entry.scope.matches(caller, source))
            .map(|entry| (entry.schema.clone(), entry.correlated))
        {
            // Correlation changes row values, not the prepared output schema.
            // Execution still rechecks the actual schema for every outer row.
            return Ok((schema, correlated));
        }
        let has_candidate =
            self.entries.borrow().iter().any(|entry| {
                entry.cross_scope_eligible && !entry.correlated && entry.query == *query
            });
        let closed = self.closed_deterministic_query(query, caller)?;
        if has_candidate && closed {
            // Prepare in an isolated cache: nested bindings must not consume the
            // statement's slots a second time merely to authorize this scope.
            let probe = Execution::new(self.session, self.view, caller);
            probe.depth.set(self.depth.get());
            let (_, schema, correlated) = probe.describe(query, caller, source)?;
            let entries = self.entries.borrow();
            if let Some(entry) = entries.iter().find(|entry| {
                !correlated
                    && entry.cross_scope_eligible
                    && !entry.correlated
                    && entry.query == *query
                    && entry.scope.database == caller.database
                    && entry.schema.fields.len() == schema.fields.len()
                    && entry
                        .schema
                        .fields
                        .iter()
                        .zip(&schema.fields)
                        .all(|(a, b)| {
                            a.name == b.name
                                && a.kind == b.kind
                                && a.nullable == b.nullable
                                && a.float_display == b.float_display
                        })
            }) {
                check_cancel(&self.session.cancel)?;
                let alternative = ScopeKey::new(caller, source, true);
                let alt_bytes = alternative.byte_size();
                if self.alternative_scopes.get() < MAX_ALTERNATIVE_SCOPES
                    && self.alternative_scope_bytes.get().saturating_add(alt_bytes)
                        <= MAX_ALTERNATIVE_SCOPE_BYTES
                {
                    let next_count = self.alternative_scopes.get() + 1;
                    self.alternative_scopes.set(next_count);
                    self.alternative_scope_bytes
                        .set(self.alternative_scope_bytes.get().saturating_add(alt_bytes));
                    #[cfg(test)]
                    CROSS_SCOPE_MAX_ALTS.with(|max| max.set(max.get().max(next_count)));
                    #[cfg(test)]
                    CROSS_SCOPE_HITS.with(|hits| hits.set(hits.get() + 1));
                    entry.scope.alternatives.borrow_mut().push(alternative);
                    return Ok((entry.schema.clone(), false));
                }
            }
        }
        let (_, schema, correlated) = self.describe(query, caller, source)?;
        let schema = Rc::new(schema);
        let cross_scope_eligible = !correlated && closed;
        let mut entries = self.entries.borrow_mut();
        if let Some(entry) = entries
            .iter_mut()
            .find(|entry| &entry.query == query && entry.scope.matches(caller, source))
        {
            entry.schema = schema.clone();
            entry.correlated = correlated;
            entry.cross_scope_eligible = cross_scope_eligible;
        } else {
            if entries.len() >= crate::bind::MAX_SCOPED_SUBQUERIES {
                return Err(crate::bind::scoped_subquery_limit());
            }
            entries.push(Entry {
                query: query.clone(),
                scope: Rc::new(ScopeKey::new(caller, source, cross_scope_eligible)),
                schema: schema.clone(),
                correlated,
                cross_scope_eligible,
                row_plans: Vec::new(),
            });
        }
        Ok((schema, correlated))
    }

    fn closed_deterministic_query(&self, query: &Query, caller: EvalContext<'_>) -> Result<bool> {
        #[cfg(test)]
        if CROSS_SCOPE_DISABLED.with(Counter::get) {
            return Ok(false);
        }
        let Some(base) = self.select_context else {
            return Ok(false);
        };
        if caller.database != base.database
            || caller.current_role != base.current_role
            || caller.tenant != base.tenant
            || caller.sql_mode != base.sql_mode
            || caller.view_security_invoker != base.view_security_invoker
            || caller.division_by_zero_is_error != base.division_by_zero_is_error
            || !std::ptr::eq(caller.time_zone, base.time_zone)
            || caller.candidate_primary_in.is_some()
            || !self.deterministic_sources(query, caller, false)
        {
            return Ok(false);
        }
        let probe = Execution::new(self.session, self.view, caller);
        probe.depth.set(self.depth.get());
        let context = EvalContext {
            outer: None,
            scope_columns: None,
            candidate_primary_in: None,
            ..caller
        };
        match probe.describe(query, context, None) {
            Ok((_, _, false)) => Ok(true),
            Err(error) if error.code == 1317 => Err(error),
            _ => Ok(false),
        }
    }

    fn deterministic_sources(&self, query: &Query, caller: EvalContext<'_>, spool: bool) -> bool {
        struct Safe<'a, 'v, 'c> {
            execution: &'a Execution<'a, 'v>,
            database: &'c str,
            spool: bool,
        }
        impl Visitor for Safe<'_, '_, '_> {
            type Break = ();
            fn pre_visit_query(&mut self, query: &Query) -> ControlFlow<()> {
                let SetExpr::Select(select) = query.body.as_ref() else {
                    return ControlFlow::Break(());
                };
                // Distinct consumers of joins may demand different processing
                // orders. Only single-source plans have a reusable order here.
                if (self.spool && crate::sql::is_multi(query))
                    || query.with.is_some()
                    || !query.locks.is_empty()
                    || (query.limit.is_some() && !(self.spool && query.order_by.is_some()))
                    || !query.limit_by.is_empty()
                    || query.offset.is_some()
                    || query.fetch.is_some()
                    || query.for_clause.is_some()
                    || query.settings.is_some()
                    || query.format_clause.is_some()
                    || select.into.is_some()
                {
                    ControlFlow::Break(())
                } else {
                    ControlFlow::Continue(())
                }
            }
            fn pre_visit_expr(&mut self, expr: &Expr) -> ControlFlow<()> {
                let safe = match expr {
                    Expr::Identifier(id) => id.quote_style.is_some() || !id.value.starts_with('@'),
                    Expr::CompoundIdentifier(ids) => ids
                        .iter()
                        .all(|id| id.quote_style.is_some() || !id.value.starts_with('@')),
                    Expr::Value(_)
                    | Expr::BinaryOp { .. }
                    | Expr::Nested(_)
                    | Expr::InSubquery { .. }
                    | Expr::Subquery(_)
                    | Expr::Like { .. }
                    | Expr::TypedString { .. }
                    | Expr::Interval(_)
                    | Expr::IsNull(_)
                    | Expr::IsNotNull(_) => true,
                    Expr::Function(f) => {
                        f.name.0.len() == 1
                            && ["sum", "count", "min", "max", "avg"]
                                .iter()
                                .any(|name| f.name.0[0].value.eq_ignore_ascii_case(name))
                    }
                    _ => false,
                };
                if safe {
                    ControlFlow::Continue(())
                } else {
                    ControlFlow::Break(())
                }
            }
            fn pre_visit_table_factor(&mut self, factor: &TableFactor) -> ControlFlow<()> {
                let TableFactor::Table {
                    name,
                    args: None,
                    with_hints,
                    version: None,
                    with_ordinality: false,
                    partitions,
                    json_path: None,
                    ..
                } = factor
                else {
                    return ControlFlow::Break(());
                };
                if !with_hints.is_empty() || !partitions.is_empty() {
                    return ControlFlow::Break(());
                }
                let Ok(table) = crate::schema::table_name(name, self.database) else {
                    return ControlFlow::Break(());
                };
                if self
                    .execution
                    .view
                    .temporary(&table)
                    .ok()
                    .flatten()
                    .is_some()
                    || self
                        .execution
                        .view
                        .virtual_system_table(&table)
                        .ok()
                        .flatten()
                        .is_some()
                    || !self.execution.view.schema(&table).is_ok_and(|schema| {
                        !schema.view
                            && schema.id.is_some()
                            && schema.database_id.is_some()
                            && schema.fields.iter().all(|field| {
                                !matches!(
                                    field.kind,
                                    crate::types::Kind::Float | crate::types::Kind::Float32
                                )
                            })
                    })
                {
                    return ControlFlow::Break(());
                }
                ControlFlow::Continue(())
            }
        }
        query
            .visit(&mut Safe {
                execution: self,
                database: caller.database,
                spool,
            })
            .is_continue()
    }
}
impl crate::storage::StatementScanCache for Execution<'_, '_> {
    fn get(
        &self,
        table: &str,
        key: &crate::storage::ScanCacheKey,
    ) -> Option<Rc<crate::storage::CachedRows>> {
        self.scan_rows
            .borrow()
            .get(&(table.to_owned(), key.clone()))
            .cloned()
    }
}

impl RelationStatistics for Execution<'_, '_> {
    fn relation_stats(&self, database: &str, table: &str) -> Result<crate::storage::ScanStats> {
        let name = format!("{database}.{table}");
        // A read transaction pins this statement's snapshot. Write views must
        // rescan so joins continue to observe their own writes.
        if self.view.is_committed_read()
            && let Some(stats) = self.relation_stats.borrow().get(&name)
        {
            return Ok(*stats);
        }
        self.view.schema(&name)?;
        let stats =
            self.view
                .scan_stats(&name, &self.session.cancel, crate::storage::STATS_SCAN_ROWS)?;
        if self.view.is_committed_read() {
            self.relation_stats.borrow_mut().insert(name, stats);
        }
        Ok(stats)
    }
}

impl Subqueries for Execution<'_, '_> {
    fn bind_view(
        &self,
        table: &str,
        context: EvalContext<'_>,
        prepare: bool,
        bind: &mut ViewBinder<'_>,
    ) -> Result<Option<(crate::execute::BoundView, ViewScope)>> {
        use view_binding::SecurityContext;
        let durable = self.view.without_temporary();
        let definition = crate::views::definition(&durable, table)?
            .ok_or_else(|| storage("view definition missing from bound snapshot"))?;
        let cancel = &self.session.cancel;
        let crate::sql::Command::Select(query, 0) =
            crate::sql::compile_stored(&definition.sql, false)
                .map_err(|_| storage("invalid stored view query"))?
        else {
            return Err(storage("invalid stored view query"));
        };
        if prepare {
            crate::sql::compile_stored(&definition.sql, true)?;
        }
        if context.lock_trace.is_some() {
            select_lock::check_query(&query, false)?;
        }
        if crate::bind::has_subquery(&query) || crate::sql::has_derived(&query) {
            crate::views::validate_dependencies(
                &query,
                &durable,
                &definition.database,
                table,
                cancel,
            )?;
        }
        let checked = definition
            .source
            .as_deref()
            .map(|sql| crate::sql::cte_check_queries(sql, None))
            .transpose()
            .map_err(|_| storage("invalid stored view CTE declaration"))?
            .unwrap_or_default();
        let inner_context = EvalContext {
            database: &definition.database,
            outer: None,
            scope_columns: None,
            exists_only: false,
            ..context
        };
        let attempt = |invoker, bind: &mut ViewBinder<'_>| {
            let security = if definition.invoker {
                invoker
            } else {
                definition
                    .role
                    .map_or(SecurityContext::Administrator, SecurityContext::Definer)
            };
            let inner_subqueries =
                Execution::for_view_security(self.session, &durable, inner_context, security);
            let inner_context = EvalContext {
                subqueries: Some(&inner_subqueries),
                ..inner_context
            };
            for check in &checked {
                view_binding::authorize_derived_sources(
                    &durable,
                    check,
                    inner_context,
                    cancel,
                    security,
                    &mut HashSet::new(),
                )?;
                crate::execute::route::Route::bind_query(check, &durable, inner_context, cancel)?;
            }
            view_binding::authorize_derived_sources(
                &durable,
                &query,
                inner_context,
                cancel,
                security,
                &mut HashSet::new(),
            )?;
            let Some(bound) = bind(&query, &durable, inner_context)? else {
                return Ok(None);
            };
            let stored = durable.schema(table)?;
            let current = if definition.bound {
                let mut schema = bound.schema.clone();
                if inner_context.lock_trace.is_some() {
                    let keys = crate::sql::sources(&query)?.len();
                    schema
                        .fields
                        .truncate(schema.fields.len().saturating_sub(keys));
                }
                crate::views::normalize_schema(&mut schema)?;
                schema
            } else {
                crate::views::schema(&query, &durable, inner_context, cancel)?
            };
            if !view_binding::same_columns(&stored, &current) {
                return Err(Error::unsupported(
                    "view definition no longer matches its source columns",
                ));
            }
            let identity = match security {
                SecurityContext::Administrator => ViewIdentity::Administrator,
                SecurityContext::Session(identity) => ViewIdentity::Session {
                    role_id: identity.role_id,
                    role: identity.role.clone(),
                },
                SecurityContext::Definer(role) => ViewIdentity::Definer(role),
            };
            Ok(Some((
                bound,
                ViewScope {
                    database: definition.database.clone(),
                    identity,
                },
            )))
        };
        if let Some(security) = self.view_security {
            return attempt(security, bind);
        }
        let Some(identity) = &self.session.principal else {
            return attempt(SecurityContext::Administrator, bind);
        };
        if !self.session.secondary_roles || !definition.invoker {
            return attempt(SecurityContext::Session(identity), bind);
        }
        let mut candidates = vec![identity.clone()];
        if identity.role_id != roles::PUBLIC_ROLE_ID {
            candidates.push(roles::select(self.view, identity, "public", cancel)?);
        }
        candidates.extend(roles::direct_roles(self.view, identity, cancel)?);
        let name = ObjectName(table.split('.').map(Ident::new).collect());
        let command = crate::sql::compile_stored(&format!("SELECT * FROM {name}"), false)?;
        for candidate in &candidates {
            let result = roles::authorize(
                self.view,
                candidate,
                &command,
                context.database,
                false,
                cancel,
            )
            .and_then(|()| attempt(SecurityContext::Session(candidate), bind));
            match result {
                Err(error) if error.code == 20101 && !error.fatal => (),
                result => return result,
            }
        }
        Err(roles::denied())
    }

    fn with_view_scope(
        &self,
        scope: &ViewScope,
        view: &View<'_>,
        context: EvalContext<'_>,
        run: &mut dyn FnMut(&View<'_>, EvalContext<'_>) -> Result<()>,
    ) -> Result<()> {
        use view_binding::SecurityContext;
        let durable = view.without_temporary();
        let context = EvalContext {
            database: &scope.database,
            outer: None,
            scope_columns: None,
            exists_only: false,
            ..context
        };
        let scoped_session;
        let security = match &scope.identity {
            ViewIdentity::Administrator => SecurityContext::Administrator,
            ViewIdentity::Session { role_id, role } => {
                scoped_session = self
                    .session
                    .principal
                    .as_ref()
                    .map(|identity| {
                        let mut identity = identity.clone();
                        identity.role_id = *role_id;
                        identity.role.clone_from(role);
                        identity
                    })
                    .ok_or_else(roles::denied)?;
                SecurityContext::Session(&scoped_session)
            }
            ViewIdentity::Definer(role) => SecurityContext::Definer(*role),
        };
        let subqueries = Execution::for_view_security(self.session, &durable, context, security);
        run(
            &durable,
            EvalContext {
                subqueries: Some(&subqueries),
                ..context
            },
        )
    }

    fn is_view_definition(&self) -> bool {
        self.view_definition
    }

    fn scan_cache(&self) -> &dyn crate::storage::StatementScanCache {
        self
    }

    fn schema(
        &self,
        query: &Query,
        context: EvalContext<'_>,
        source: Option<&Schema>,
    ) -> Result<Schema> {
        self.prepare_shared(query, context, source)
            .map(|(schema, _)| (*schema).clone())
    }

    fn is_correlated(
        &self,
        query: &Query,
        context: EvalContext<'_>,
        source: Option<&Schema>,
    ) -> Result<bool> {
        self.prepare_shared(query, context, source)
            .map(|(_, correlated)| correlated)
    }

    fn scalar(
        &self,
        query: &Query,
        context: EvalContext<'_>,
        source: Option<&Schema>,
        row: &[Cell],
    ) -> Result<Cell> {
        let plan = self.row_subquery_plan(query, context, source, RowSubqueryMode::Scalar)?;
        self.probe_row_subquery(&plan, row, &[], context)
    }
    fn in_scan_key(
        &self,
        query: &Query,
        context: EvalContext<'_>,
        schema: &Schema,
        left: &Expr,
        columns: Vec<usize>,
    ) -> Option<crate::storage::ScanCacheKey> {
        use crate::storage::ScanCacheKey;
        let nullable = columns.iter().any(|&index| schema.fields[index].nullable);
        let kinds = columns
            .iter()
            .map(|&index| schema.fields[index].kind.clone())
            .collect::<Vec<_>>();
        let prepared = self
            .prepare_in_subquery(query, context, Some(schema), &[], left)
            .ok()??;
        if let Some(plan) = prepared.downcast_ref::<BoundRowSubquery>() {
            let keys = plan
                .independent_in_keys(
                    self.view,
                    &self.session.engine.sequences,
                    context,
                    self.row_subquery_budget.get()?,
                )
                .ok()??;
            return ScanCacheKey::from_keys(columns, nullable, keys, &kinds);
        }
        None
    }
    fn quantified_subquery(
        &self,
        query: &Query,
        context: EvalContext<'_>,
        source: Option<&Schema>,
        row: &[Cell],
        value: &Cell,
        op: &BinaryOperator,
        all: bool,
    ) -> Result<Cell> {
        if !all && matches!(op, BinaryOperator::Eq) {
            return self.in_subquery(
                query,
                context,
                source,
                row,
                std::slice::from_ref(value),
                false,
                None,
            );
        }
        let plan = self.row_subquery_plan(
            query,
            context,
            source,
            RowSubqueryMode::Quantified {
                op: op.clone(),
                all,
            },
        )?;
        self.probe_row_subquery(&plan, row, std::slice::from_ref(value), context)
    }
    fn in_subquery(
        &self,
        query: &Query,
        context: EvalContext<'_>,
        source: Option<&Schema>,
        row: &[Cell],
        values: &[Cell],
        negated: bool,
        left: Option<&Expr>,
    ) -> Result<Cell> {
        let plan = self.row_subquery_plan(
            query,
            context,
            source,
            RowSubqueryMode::In {
                integer_column: self.integer_mark_column(left, source, context),
            },
        )?;
        self.probe_in_subquery(plan.as_ref(), context, source, row, values, negated)
    }
    fn prepare_in_subquery(
        &self,
        query: &Query,
        context: EvalContext<'_>,
        source: Option<&Schema>,
        _row: &[Cell],
        left: &Expr,
    ) -> Result<Option<Rc<dyn Any>>> {
        let plan = self.row_subquery_plan(
            query,
            context,
            source,
            RowSubqueryMode::In {
                integer_column: self.integer_mark_column(Some(left), source, context),
            },
        )?;
        Ok(Some(plan as Rc<dyn Any>))
    }
    fn prepare_batch_in_subquery(
        &self,
        query: &Query,
        context: EvalContext<'_>,
        source: Option<&Schema>,
        row: &[Cell],
        left: &Expr,
    ) -> Result<Option<Rc<dyn Any>>> {
        self.prepare_in_subquery(query, context, source, row, left)
    }
    fn probe_in_subquery(
        &self,
        prepared: &dyn Any,
        context: EvalContext<'_>,
        _source: Option<&Schema>,
        row: &[Cell],
        values: &[Cell],
        negated: bool,
    ) -> Result<Cell> {
        if let Some(plan) = prepared.downcast_ref::<BoundRowSubquery>() {
            let mark = self.probe_row_subquery(plan, row, values, context)?;
            return Ok(match mark {
                Cell::Int(value) => Cell::Int(value ^ i64::from(negated)),
                mark => mark,
            });
        }
        Err(bad("invalid prepared IN subquery"))
    }
    fn probe_in_batch(
        &self,
        prepared: &dyn Any,
        context: EvalContext<'_>,
        schema: Option<&Schema>,
        batch: &crate::batch::DataBatch,
        expr: &Expr,
        negated: bool,
    ) -> Result<Option<Vec<Option<bool>>>> {
        #[cfg(test)]
        if crate::exec_guard::batch_subquery_disabled() {
            return Ok(None);
        }
        let Some(schema) = schema else {
            return Ok(None);
        };
        let Some(column) = batch_column(expr, schema, context)? else {
            return Ok(None);
        };
        if !schema
            .fields
            .get(column)
            .is_some_and(|f| f.kind.is_integer())
        {
            return Ok(None);
        }
        let mut marks = Vec::with_capacity(batch.rows());
        if let Some(plan) = prepared.downcast_ref::<BoundRowSubquery>() {
            let budget = self
                .row_subquery_budget
                .get()
                .expect("bound subquery budget");
            for offset in 0..batch.rows() {
                check_cancel(&self.session.cancel)?;
                let row = batch.row(offset);
                let value = row.value(column)?.into_cell();
                let marked = plan.probe_with(
                    |index| row.value(index).map(|value| value.into_cell()),
                    &[value],
                    self.view,
                    &self.session.engine.sequences,
                    context,
                    budget,
                )?;
                marks.push(crate::expr::truth(marked)?.map(|matched| matched ^ negated));
            }
        } else {
            return Ok(None);
        }
        #[cfg(test)]
        {
            BATCH_MARK_TRACE.with(|trace| {
                let (batches, rows) = trace.get();
                trace.set((batches + 1, rows + batch.rows()));
            });
            crate::exec_guard::record_batch_mark(batch.rows());
        }
        Ok(Some(marks))
    }

    fn exists(
        &self,
        query: &Query,
        context: EvalContext<'_>,
        source: Option<&Schema>,
        row: &[Cell],
    ) -> Result<bool> {
        let plan = self.row_subquery_plan(query, context, source, RowSubqueryMode::Exists)?;
        crate::expr::truth(self.probe_row_subquery(&plan, row, &[], context)?)
            .map(|value| value.unwrap_or(false))
    }
    fn prepare_exists_filter(
        &self,
        query: &Query,
        context: EvalContext<'_>,
        schema: Option<&Schema>,
    ) -> Result<Option<Rc<dyn Any>>> {
        Ok(Some(self.row_subquery_plan(
            query,
            context,
            schema,
            RowSubqueryMode::Exists,
        )?))
    }
    fn share_exists_candidates(
        &self,
        first: &dyn Any,
        second: &dyn Any,
        context: EvalContext<'_>,
    ) -> Result<()> {
        #[cfg(test)]
        if EXISTS_PAIR_TEST_DISABLED.get() || crate::exec_guard::batch_subquery_disabled() {
            return Ok(());
        }
        if self.view_definition
            || context.lock_trace.is_some()
            || context.candidate_primary_in.is_some()
            || std::ptr::eq(first, second)
        {
            return Ok(());
        }
        let (Some(first), Some(second)) = (
            first.downcast_ref::<BoundRowSubquery>(),
            second.downcast_ref::<BoundRowSubquery>(),
        ) else {
            return Err(bad("invalid semi join plan"));
        };
        first.share_candidates(
            second,
            self.view,
            &self.session.engine.sequences,
            context,
            self.row_subquery_budget
                .get()
                .expect("bound subquery budget"),
        )
    }
    fn probe_exists_filter(
        &self,
        plan: &dyn Any,
        context: EvalContext<'_>,
        _schema: Option<&Schema>,
        row: &[Cell],
    ) -> Result<bool> {
        check_cancel(&self.session.cancel)?;

        let plan = plan
            .downcast_ref::<BoundRowSubquery>()
            .ok_or_else(|| bad("invalid semi join plan"))?;
        crate::expr::truth(self.probe_row_subquery(plan, row, &[], context)?)
            .map(|v| v.unwrap_or(false))
    }
    fn probe_exists_batch(
        &self,
        plan: &dyn Any,
        context: EvalContext<'_>,
        _schema: Option<&Schema>,
        batch: &crate::batch::DataBatch,
    ) -> Result<Option<Vec<bool>>> {
        #[cfg(test)]
        if crate::exec_guard::batch_subquery_disabled() {
            return Ok(None);
        }

        let plan = plan
            .downcast_ref::<BoundRowSubquery>()
            .ok_or_else(|| bad("invalid semi join plan"))?;
        let budget = self
            .row_subquery_budget
            .get()
            .expect("bound subquery budget");
        let mut matches = Vec::with_capacity(batch.rows());
        for offset in 0..batch.rows() {
            check_cancel(&self.session.cancel)?;
            let row = batch.row(offset);
            let result = plan.probe_with(
                |index| row.value(index).map(|value| value.into_cell()),
                &[],
                self.view,
                &self.session.engine.sequences,
                context,
                budget,
            )?;
            matches.push(crate::expr::truth(result)?.unwrap_or(false));
        }
        #[cfg(test)]
        {
            BATCH_EXISTS_TRACE.with(|trace| {
                let (batches, rows) = trace.get();
                trace.set((batches + 1, rows + batch.rows()));
            });
            crate::exec_guard::record_batch_exists(batch.rows());
        }
        Ok(Some(matches))
    }

    fn derived_safe_to_share(&self, query: &Query, context: EvalContext<'_>) -> bool {
        !self.view_definition
            && context.outer.is_none()
            && context.candidate_primary_in.is_none()
            && self.deterministic_sources(query, context, true)
    }
}

#[cfg(test)]
mod semi_anti_tests {
    use super::*;
    use crate::types::Row;

    #[test]
    fn independent_nested_in_shares_rows_and_grouped_build_across_join_scopes() {
        let _legacy = crate::execute::route::with_legacy_mode();
        let path = std::env::temp_dir().join(format!(
            "mors-shared-in-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let engine = Engine::open(&path).unwrap();
        let mut session = engine.session();
        let run = |session: &mut Session, sql: &str| {
            session
                .execute(sql, &[], false)
                .unwrap_or_else(|e| panic!("{sql}: {e:?}"))
        };
        for sql in [
            "CREATE TABLE outer_a(k INT)",
            "CREATE TABLE outer_b(k INT)",
            "CREATE TABLE mid(k INT,x INT,k1 INT,k2 INT,qty INT)",
            "CREATE TABLE allowed(x INT)",
            "CREATE TABLE detail(k1 INT,k2 INT,qty INT)",
            "INSERT INTO outer_a VALUES(1),(2),(3)",
            "INSERT INTO outer_b VALUES(1),(2),(3)",
            "INSERT INTO mid VALUES(1,10,1,1,10),(2,10,2,2,2),(3,20,3,3,10)",
            "INSERT INTO allowed VALUES(10)",
            "INSERT INTO detail VALUES(1,1,4),(2,2,10),(3,3,1)",
        ] {
            run(&mut session, sql);
        }
        let sql = "SELECT a.k FROM outer_a a JOIN outer_b b ON a.k=b.k WHERE a.k IN (SELECT m.k FROM mid m WHERE m.x IN (SELECT x FROM allowed) AND m.qty > (SELECT 0.5*SUM(d.qty) FROM detail d WHERE d.k1=m.k1 AND d.k2=m.k2)) ORDER BY a.k";
        let execute = |session: &mut Session, disabled| {
            CROSS_SCOPE_DISABLED.with(|v| v.set(disabled));
            crate::exec_guard::reset_stats();
            let rows = run(session, sql).rows;
            let stats = crate::exec_guard::snapshot_stats();
            assert!(stats.vector_subquery_builds > 0, "{stats:?}");
            rows
        };
        let baseline = execute(&mut session, true);
        let shared = execute(&mut session, false);
        CROSS_SCOPE_DISABLED.with(|v| v.set(false));
        assert_eq!(baseline, vec![vec![Cell::Int(1)]]);
        assert_eq!(shared, baseline);

        run(&mut session, "INSERT INTO mid VALUES(NULL,10,9,9,1)");
        assert_eq!(run(&mut session, "SELECT a.k,a.k IN (SELECT k FROM mid WHERE x=10),a.k NOT IN (SELECT k FROM mid WHERE x=10) FROM outer_a a JOIN outer_b b ON a.k=b.k ORDER BY a.k").rows,
            vec![vec![Cell::Int(1),Cell::Int(1),Cell::Int(0)], vec![Cell::Int(2),Cell::Int(1),Cell::Int(0)], vec![Cell::Int(3),Cell::Null,Cell::Null]]);
        assert_eq!(run(&mut session, "SELECT a.k FROM outer_a a JOIN outer_b b ON a.k=b.k WHERE a.k NOT IN (SELECT k FROM mid WHERE x=99) ORDER BY a.k").rows,
            vec![vec![Cell::Int(1)],vec![Cell::Int(2)],vec![Cell::Int(3)]]);
        run(&mut session, "DELETE FROM mid WHERE k IS NULL");

        let variable_sql = "SELECT a.k FROM outer_a a JOIN outer_b b ON a.k=b.k WHERE a.k IN (SELECT m.k FROM mid m WHERE m.x=@pick) ORDER BY a.k";
        for (value, expected) in [
            ("10", vec![vec![Cell::Int(1)], vec![Cell::Int(2)]]),
            ("'20'", vec![vec![Cell::Int(3)]]),
            ("NULL", Vec::new()),
        ] {
            run(&mut session, &format!("SET @pick={value}"));
            CROSS_SCOPE_HITS.with(|hits| hits.set(0));
            crate::exec_guard::reset_stats();
            assert_eq!(run(&mut session, variable_sql).rows, expected);
            let stats = crate::exec_guard::snapshot_stats();
            assert_eq!(stats.vector_subquery_builds, 1, "{value}: {stats:?}");
            assert_eq!(CROSS_SCOPE_HITS.with(Counter::get), 0);
        }

        CROSS_SCOPE_HITS.with(|hits| hits.set(0));
        assert_eq!(run(&mut session, "SELECT a.k FROM outer_a a JOIN outer_b b ON a.k=b.k WHERE a.k IN (SELECT m.k FROM mid m WHERE m.k=a.k AND m.x=10) ORDER BY a.k").rows, vec![vec![Cell::Int(1)], vec![Cell::Int(2)]]);
        assert_eq!(CROSS_SCOPE_HITS.with(Counter::get), 0);

        run(&mut session, "BEGIN");
        run(&mut session, "INSERT INTO mid VALUES(4,10,4,4,10)");
        run(&mut session, "INSERT INTO outer_a VALUES(4)");
        run(&mut session, "INSERT INTO outer_b VALUES(4)");
        CROSS_SCOPE_HITS.with(|hits| hits.set(0));
        assert_eq!(run(&mut session, "SELECT a.k FROM outer_a a JOIN outer_b b ON a.k=b.k WHERE a.k IN (SELECT k FROM mid WHERE x=10) ORDER BY a.k").rows, vec![vec![Cell::Int(1)], vec![Cell::Int(2)], vec![Cell::Int(4)]]);
        assert_eq!(CROSS_SCOPE_HITS.with(Counter::get), 0);
        run(&mut session, "ROLLBACK");

        let constants = (1..=31)
            .map(|n| format!(",(SELECT {n})"))
            .collect::<String>();
        let bounded = format!(
            "SELECT a.k{constants} FROM outer_a a JOIN outer_b b ON a.k=b.k WHERE a.k IN (SELECT k FROM mid)"
        );
        assert_eq!(run(&mut session, &bounded).rows.len(), 3);
        let bounded_aggregate = format!(
            "SELECT a.k{constants} FROM outer_a a JOIN outer_b b ON a.k=b.k WHERE a.k IN (SELECT k FROM mid GROUP BY k HAVING SUM(qty)>0)"
        );
        assert_eq!(run(&mut session, &bounded_aggregate).rows.len(), 3);

        // 35 distinct alias scopes across UNION ALL + derived tables must stay
        // bounded by MAX_ALTERNATIVE_SCOPES while still sharing the materialized
        // rows and membership index (build count = 1, membership = 1).
        let build_many_scopes = |branch_count: usize, derived_per_branch: usize| {
            let mut branches = Vec::new();
            let mut idx = 0usize;
            for _ in 0..branch_count {
                let mut derived = Vec::new();
                for j in 0..derived_per_branch {
                    idx += 1;
                    let sub = format!(
                        "(SELECT k FROM outer_a AS t{idx} WHERE k IN (SELECT k FROM mid)) AS d{idx}"
                    );
                    if j == 0 {
                        derived.push(sub);
                    } else {
                        derived.push(format!("JOIN {sub} ON d{}.k=d{idx}.k", idx - 1));
                    }
                }
                branches.push(format!("SELECT d{idx}.k FROM {}", derived.join(" ")));
            }
            branches.join(" UNION ALL ")
        };
        // The physical UNION shares its closed RHS across alias scopes.
        fn balanced_union(branches: &[String]) -> String {
            if branches.len() == 1 {
                branches[0].clone()
            } else {
                let mid = branches.len() / 2;
                format!(
                    "({}) UNION ALL ({})",
                    balanced_union(&branches[..mid]),
                    balanced_union(&branches[mid..])
                )
            }
        }
        let simple_branches: Vec<String> = (1..=25)
            .map(|i| format!("SELECT k FROM outer_a AS s{i} WHERE k IN (SELECT k FROM mid)"))
            .collect();
        let many_simple = balanced_union(&simple_branches);
        CROSS_SCOPE_MAX_ALTS.with(|m| m.set(0));
        crate::exec_guard::reset_stats();
        let simple_rows = run(&mut session, &many_simple).rows;
        assert_eq!(simple_rows.len(), 25 * 3);
        let simple_alts = CROSS_SCOPE_MAX_ALTS.with(Counter::get);
        assert_eq!(simple_alts, 0);
        assert_eq!(
            crate::exec_guard::snapshot_stats().vector_subquery_builds,
            1
        );
        // 20 derived tables (~40 scopes) hit the 64 KiB scope byte cap before
        // reaching 32 alternatives, fall back cleanly, and still build once.
        let many_scopes_fit = build_many_scopes(5, 4);
        CROSS_SCOPE_MAX_ALTS.with(|m| m.set(0));
        let many_rows = run(&mut session, &many_scopes_fit).rows;
        assert_eq!(many_rows.len(), 15);
        assert!(CROSS_SCOPE_MAX_ALTS.with(Counter::get) <= MAX_ALTERNATIVE_SCOPES);

        // 35 derived tables (~70 scopes): either succeeds in execute/ or fails closed with 1037.
        let many_scopes_over = build_many_scopes(5, 7);
        CROSS_SCOPE_MAX_ALTS.with(|m| m.set(0));
        match session.execute(&many_scopes_over, &[], false) {
            Ok(reply) => assert_eq!(reply.rows.len(), 15),
            Err(over_err) => assert_eq!(over_err.code, 1037),
        }
        assert!(CROSS_SCOPE_MAX_ALTS.with(Counter::get) <= MAX_ALTERNATIVE_SCOPES);

        // A derived-table scope whose cached origin AST exceeds the 64 KiB
        // alternative-scope byte budget still shares the physical build.
        let big_lit = "a".repeat(96 * 1024);
        let big_scope_sql = format!(
            "SELECT d1.k FROM (SELECT k FROM outer_a AS b1) AS d1 WHERE d1.k IN (SELECT k FROM mid) \
             UNION ALL \
             SELECT d2.k FROM (SELECT k FROM outer_a AS b2 WHERE '{big_lit}'<>'') AS d2 WHERE d2.k IN (SELECT k FROM mid)"
        );
        CROSS_SCOPE_MAX_ALTS.with(|m| m.set(0));
        crate::exec_guard::reset_stats();
        let big_rows = run(&mut session, &big_scope_sql).rows;
        assert_eq!(big_rows.len(), 6);
        assert_eq!(CROSS_SCOPE_MAX_ALTS.with(Counter::get), 0);
        assert_eq!(
            crate::exec_guard::snapshot_stats().vector_subquery_builds,
            1
        );
        drop(session);
        drop(engine);
        std::fs::remove_dir_all(path).unwrap();
    }

    #[test]
    fn independent_aggregate_reuses_rows_only_within_select() {
        let _legacy = crate::execute::route::with_legacy_mode();
        use crate::exec_guard::reset_stats;
        use std::sync::atomic::Ordering;

        let path = std::env::temp_dir().join(format!(
            "mors-independent-aggregate-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let engine = Engine::open(&path).unwrap();
        let mut session = engine.session();
        let run = |session: &mut Session, sql: &str| {
            session
                .execute(sql, &[], false)
                .unwrap_or_else(|e| panic!("{sql}: {e:?}"))
        };
        for sql in [
            "CREATE TABLE a(k INT, v INT)",
            "CREATE TABLE b(k INT)",
            "CREATE TABLE r(k INT, v DECIMAL(10,2))",
            "CREATE TABLE rf(k INT, v DOUBLE)",
            "CREATE TABLE scope_numbers(v INT)",
            "CREATE TABLE scope_text(v VARCHAR(20))",
            "INSERT INTO a VALUES (1,100),(1,100),(2,100),(3,100),(NULL,100)",
            "INSERT INTO b VALUES (1),(2),(3)",
            "INSERT INTO r VALUES (1,2),(1,3),(2,NULL),(3,1),(NULL,10)",
            "INSERT INTO rf VALUES (1,5),(2,3)",
            "INSERT INTO scope_numbers VALUES (7)",
            "INSERT INTO scope_text VALUES ('seven')",
        ] {
            run(&mut session, sql);
        }
        let sql = "SELECT a.k FROM a JOIN b ON a.k=b.k WHERE a.k IN (SELECT k FROM r GROUP BY k HAVING SUM(v)>4) ORDER BY a.k";
        reset_stats();
        assert_eq!(
            run(&mut session, sql).rows,
            vec![vec![Cell::Int(1)], vec![Cell::Int(1)]]
        );
        assert_eq!(
            run(&mut session, "SELECT (SELECT x.v) FROM scope_numbers x UNION ALL SELECT (SELECT x.v) FROM scope_text x").rows,
            vec![vec![Cell::Text("7".into())], vec![Cell::Text("seven".into())]]
        );
        assert_eq!(
            run(&mut session, "SELECT a.k FROM a JOIN b ON a.k=b.k WHERE a.k IN (SELECT k FROM rf GROUP BY k HAVING SUM(v)>4) ORDER BY a.k").rows,
            vec![vec![Cell::Int(1)], vec![Cell::Int(1)]]
        );
        assert_eq!(
            run(
                &mut session,
                "SELECT k IN (SELECT k FROM r GROUP BY k HAVING SUM(v)>4) FROM a WHERE k=2"
            )
            .rows,
            vec![vec![Cell::Null]]
        );

        run(&mut session, "INSERT INTO r VALUES(3,5)");
        assert_eq!(
            run(&mut session, sql).rows,
            vec![vec![Cell::Int(1)], vec![Cell::Int(1)], vec![Cell::Int(3)]]
        );
        assert_eq!(
            run(&mut session, "SELECT a.k FROM a WHERE EXISTS (SELECT 1 FROM r WHERE r.k=a.k AND r.v>4) ORDER BY a.k").rows,
            vec![vec![Cell::Int(3)]]
        );
        session.cancel.store(true, Ordering::Release);
        assert_eq!(session.execute(sql, &[], false).unwrap_err().code, 1317);
        session.cancel.store(false, Ordering::Release);

        let terms = (0..33)
            .map(|n| format!("(SELECT {n})"))
            .collect::<Vec<_>>()
            .join(",");
        assert_eq!(
            session
                .execute(&format!("SELECT {terms}"), &[], false)
                .unwrap_err()
                .code,
            1037
        );

        run(
            &mut session,
            "UPDATE a SET v=101 WHERE k IN (SELECT k FROM r GROUP BY k HAVING SUM(v)>4)",
        );

        run(
            &mut session,
            "CREATE TEMPORARY TABLE r(k INT, v DECIMAL(10,2))",
        );
        run(&mut session, "INSERT INTO r VALUES(2,7)");
        assert_eq!(run(&mut session, sql).rows, vec![vec![Cell::Int(2)]]);
        run(
            &mut session,
            "UPDATE a SET k=3 WHERE k IN (SELECT k FROM r GROUP BY k HAVING SUM(v)>4)",
        );
        drop(session);
        drop(engine);
        std::fs::remove_dir_all(path).unwrap();
    }

    #[test]
    fn compact_semi_anti_cold_column_scan_and_scalar_equivalence() {
        let _legacy = crate::execute::route::with_legacy_mode();
        use crate::exec_guard::{ExecutionKnobs, reset_stats, with_knobs};
        use crate::kv::{Database, ReadableDatabase};
        use crate::storage::{
            DATABASE_FILE, column_catalog, column_layout, column_mvcc::CommitOutcome,
        };
        use std::time::Instant;

        let path = std::env::temp_dir().join(format!(
            "mors-semi-cold-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let engine = Engine::open(&path).unwrap();
        let mut session = engine.session();
        let run = |session: &mut Session, sql: &str| {
            session
                .execute(sql, &[], false)
                .unwrap_or_else(|e| panic!("{sql}: {e:?}"))
        };
        for sql in [
            "CREATE TABLE sc_outer(id INT PRIMARY KEY, k INT, k2 INT, v INT)",
            "CREATE TABLE sc_dim(id INT PRIMARY KEY)",
            "CREATE TABLE sc_inner(id INT PRIMARY KEY, k INT, k2 INT, v INT, flag INT, wide VARCHAR(200))",
            "INSERT INTO sc_outer VALUES (1,1,1,1),(2,2,2,2),(3,101,1,8),(4,102,1,8),(5,103,1,NULL),(6,NULL,1,1),(7,104,1,8),(8,105,1,8)",
            "INSERT INTO sc_dim VALUES (1),(2),(3),(4),(5),(6),(7),(8)",
        ] {
            run(&mut session, sql);
        }
        for start in (0..50_000).step_by(250) {
            let rows = (start..start + 250)
                .map(|i| format!("({i},{},{},{},1,'unused')", i % 100, i % 100, i % 3))
                .collect::<Vec<_>>()
                .join(",");
            run(&mut session, &format!("INSERT INTO sc_inner VALUES {rows}"));
        }
        run(
            &mut session,
            "INSERT INTO sc_inner VALUES (50001,101,1,8,1,'a'),(50002,101,1,8,1,'a'),(50003,102,1,7,1,'a'),(50004,103,1,7,1,'a'),(50005,104,1,NULL,1,'a'),(50006,105,1,7,1,'a'),(50007,105,1,9,1,'a'),(50008,105,1,9,2,'a'),(50009,NULL,1,7,1,'a')",
        );
        // Seal without the background maintenance worker competing for the
        // write reservation: a busy writer also makes try_auto_seal return None.
        drop(session);
        drop(engine);
        let db = Database::builder().open(path.join(DATABASE_FILE)).unwrap();
        let snapshot = db.begin_read().unwrap();
        let view = View::Read(&snapshot, 0, None);
        let _access = view.column_access();
        let table = view.schema("default.sc_inner").unwrap();
        drop(_access);
        drop(snapshot);
        loop {
            match column_layout::try_auto_seal_table(
                &db,
                0,
                table.id.unwrap(),
                &table.primary,
                256,
                1,
                column_layout::SealBudget {
                    max_rows: 1024,
                    max_bytes: 1024 * 1024,
                    max_blocks: 1024,
                },
            )
            .unwrap()
            {
                Some(CommitOutcome::Committed(_)) => {}
                None => break,
                Some(CommitOutcome::Rejected(error) | CommitOutcome::Unknown(error)) => {
                    panic!("seal failed: {error}")
                }
            }
        }
        let snapshot = db.begin_read().unwrap();
        let catalog = column_catalog::catalog_snapshot(&snapshot, 0, table.id.unwrap()).unwrap();
        let blocks = catalog.block_count;
        let mut pages = catalog.block_pages();
        let mut cold_rows = 0u64;
        loop {
            let page = pages.next_page(512).unwrap();
            if page.is_empty() {
                break;
            }
            cold_rows += page.iter().map(|block| u64::from(block.rows)).sum::<u64>();
        }
        assert!(cold_rows >= 50_000, "only {cold_rows} rows in cold blocks");
        drop(snapshot);
        drop(db);
        let engine = Engine::open(&path).unwrap();
        let mut session = engine.session();
        let sql = "SELECT o.id FROM sc_outer o JOIN sc_dim d ON d.id=o.id WHERE EXISTS(SELECT 1 FROM sc_inner i WHERE i.k=o.k AND i.k2=o.k2 AND i.v<>o.v AND i.flag=1) AND NOT EXISTS(SELECT 1 FROM sc_inner j WHERE j.k=o.k AND j.k2=o.k2 AND j.v<>o.v AND j.flag=2) ORDER BY o.id";
        reset_stats();
        let start = Instant::now();
        let optimized = run(&mut session, sql).rows;
        let optimized_time = start.elapsed();
        assert_eq!(
            optimized,
            vec![vec![Cell::Int(1)], vec![Cell::Int(2)], vec![Cell::Int(4)]]
        );
        let start = Instant::now();
        let scalar = {
            let _guard = with_knobs(ExecutionKnobs {
                disable_batch_subquery: true,
                ..Default::default()
            });
            run(&mut session, sql).rows
        };
        let scalar_time = start.elapsed();
        assert_eq!(optimized, scalar);
        let integer_sql = sql
            .replace(" AND i.k2=o.k2", "")
            .replace(" AND j.k2=o.k2", "");
        reset_stats();
        assert_eq!(run(&mut session, &integer_sql).rows, optimized);
        println!(
            "rows=50009 cold_rows={cold_rows} blocks={blocks} optimized={optimized_time:?} scalar={scalar_time:?}",
        );
        run(&mut session, "BEGIN");
        run(
            &mut session,
            "INSERT INTO sc_inner VALUES(50010,102,1,9,2,'b')",
        );
        crate::exec_guard::reset_stats();
        reset_stats();
        assert_eq!(
            run(&mut session, sql).rows,
            vec![vec![Cell::Int(1)], vec![Cell::Int(2)]]
        );
        run(&mut session, "ROLLBACK");
        assert_eq!(run(&mut session, sql).rows, optimized);
        drop(session);
        drop(engine);
        std::fs::remove_dir_all(path).unwrap();
    }

    #[test]
    fn compact_text_keys_nulls_and_general_residual_match_scalar() {
        let _legacy = crate::execute::route::with_legacy_mode();

        use crate::exec_guard::{ExecutionKnobs, reset_stats, snapshot_stats, with_knobs};
        let path = std::env::temp_dir().join(format!(
            "mors-semi-text-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let engine = Engine::open(&path).unwrap();
        let mut session = engine.session();
        let run = |session: &mut Session, sql: &str| {
            session
                .execute(sql, &[], false)
                .unwrap_or_else(|e| panic!("{sql}: {e:?}"))
        };
        for sql in [
            "CREATE TABLE st_outer(id INT, k VARCHAR(8), v VARCHAR(8), n INT)",
            "CREATE TABLE st_dim(id INT)",
            "CREATE TABLE st_inner(k VARCHAR(8), v VARCHAR(8), flag VARCHAR(8), n INT, payload VARCHAR(200))",
            "INSERT INTO st_outer VALUES(1,'a','x',5),(2,'a','y',5),(3,'b','z',5),(4,'c','z',5),(5,NULL,'z',5),(6,'a',NULL,5),(7,'d','z',5)",
            "INSERT INTO st_dim VALUES(1),(2),(3),(4),(5),(6)",
            "INSERT INTO st_inner VALUES('a','x','yes',6,'wide'),('a','x','yes',7,'wide'),('b','x','yes',6,'wide'),('c',NULL,'yes',7,'wide'),('d','x','no',7,'wide'),(NULL,'y','yes',6,'wide')",
        ] {
            run(&mut session, sql);
        }
        for (sql, expected) in [
            (
                "SELECT o.id FROM st_outer o WHERE EXISTS(SELECT 1 FROM st_inner i WHERE i.k=o.k AND i.v<>o.v AND i.flag='yes') ORDER BY o.id",
                vec![2, 3],
            ),
            (
                "SELECT o.id FROM st_outer o LEFT JOIN st_dim d ON o.id=d.id WHERE NOT EXISTS(SELECT 1 FROM st_inner i WHERE i.k=o.k AND i.v<>o.v AND i.flag='yes') ORDER BY o.id",
                vec![1, 4, 5, 6, 7],
            ),
            (
                "SELECT o.id FROM st_outer o WHERE EXISTS(SELECT 1 FROM st_inner i WHERE i.k=o.k AND i.v<>o.v AND i.n>o.n AND i.flag='yes') ORDER BY o.id",
                vec![2, 3],
            ),
        ] {
            reset_stats();
            let optimized = run(&mut session, sql).rows;
            assert_eq!(
                optimized,
                expected
                    .into_iter()
                    .map(|i| vec![Cell::Int(i)])
                    .collect::<Vec<_>>()
            );
            if !sql.contains(" JOIN ") {
                assert_eq!(snapshot_stats().vector_subquery_builds, 1, "{sql}");
            }
            let scalar = {
                let _guard = with_knobs(ExecutionKnobs {
                    disable_batch_subquery: true,
                    ..Default::default()
                });
                run(&mut session, sql).rows
            };
            assert_eq!(optimized, scalar, "{sql}");
        }
        run(&mut session, "CREATE TABLE st_float_outer(k INT, v DOUBLE)");
        run(&mut session, "CREATE TABLE st_float_inner(k INT, v DOUBLE)");
        run(
            &mut session,
            "INSERT INTO st_float_outer VALUES(1,1.5),(2,2.5)",
        );
        run(
            &mut session,
            "INSERT INTO st_float_inner VALUES(1,2.5),(2,2.5)",
        );
        crate::exec_guard::reset_stats();
        assert_eq!(run(&mut session, "SELECT o.k FROM st_float_outer o WHERE EXISTS(SELECT 1 FROM st_float_inner i WHERE i.k=o.k AND i.v<>o.v) ORDER BY o.k").rows, vec![vec![Cell::Int(1)]]);
        assert!(crate::exec_guard::snapshot_stats().subquery_probes > 0);
        for sql in [
            "CREATE TABLE st_unsigned_outer(seq INT, k BIGINT UNSIGNED, v BIGINT UNSIGNED)",
            "CREATE TABLE st_unsigned_inner(k BIGINT UNSIGNED, v BIGINT UNSIGNED)",
            "INSERT INTO st_unsigned_outer VALUES(1,18446744073709551615,18446744073709551615),(2,18446744073709551615,2),(3,18446744073709551615,NULL),(4,NULL,2),(5,5,7),(6,5,8)",
            "INSERT INTO st_unsigned_inner VALUES(18446744073709551615,18446744073709551615),(18446744073709551615,1),(5,7),(5,7)",
            "CREATE TABLE st_signed_outer(seq INT, k INT, v INT)",
            "CREATE TABLE st_signed_inner(k INT, v INT)",
            "INSERT INTO st_signed_outer VALUES(1,-1,-1),(2,-1,-2),(3,NULL,-2)",
            "INSERT INTO st_signed_inner VALUES(-1,-1),(-1,0)",
        ] {
            run(&mut session, sql);
        }
        for (sql, expected) in [
            (
                "SELECT o.seq FROM st_unsigned_outer o WHERE EXISTS(SELECT 1 FROM st_unsigned_inner i WHERE i.k=o.k AND i.v<>o.v) ORDER BY o.seq",
                vec![1, 2, 6],
            ),
            (
                "SELECT o.seq FROM st_signed_outer o WHERE EXISTS(SELECT 1 FROM st_signed_inner i WHERE i.k=o.k AND i.v<>o.v) ORDER BY o.seq",
                vec![1, 2],
            ),
        ] {
            crate::exec_guard::reset_stats();
            let actual = run(&mut session, sql).rows;
            assert_eq!(
                actual,
                expected
                    .into_iter()
                    .map(|n| vec![Cell::Int(n)])
                    .collect::<Vec<_>>()
            );
            assert_eq!(
                crate::exec_guard::snapshot_stats().vector_subquery_builds,
                1
            );
            let scalar = {
                let _guard = with_knobs(ExecutionKnobs {
                    disable_batch_subquery: true,
                    ..Default::default()
                });
                run(&mut session, sql).rows
            };
            assert_eq!(actual, scalar);
        }
        drop(session);
        drop(engine);
        std::fs::remove_dir_all(path).unwrap();
    }

    #[test]
    fn grouped_batch_mark_preserves_nullable_and_correlated_membership() {
        let _legacy = crate::execute::route::with_legacy_mode();
        let path = std::env::temp_dir().join(format!(
            "mors-batch-mark-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let engine = Engine::open(&path).unwrap();
        let mut session = engine.session();
        let run = |session: &mut Session, sql: &str| {
            session
                .execute(sql, &[], false)
                .unwrap_or_else(|error| panic!("{sql}: {error:?}"))
        };
        for sql in [
            "CREATE TABLE bm_outer(seq INT, k INT, x INT, a INT, b INT)",
            "CREATE TABLE bm_inner(k INT, x INT, a INT, b INT)",
            "INSERT INTO bm_outer VALUES (1,1,10,5,5),(2,1,11,5,5),(3,1,99,5,5),(4,2,NULL,5,5),(5,3,NULL,5,5),(6,NULL,10,5,5),(7,4,10,5,5)",
            "INSERT INTO bm_inner VALUES (1,10,6,4),(1,10,6,4),(1,NULL,6,4),(1,11,6,6),(1,11,4,4),(2,7,6,4),(4,10,6,4),(NULL,10,6,4)",
            "CREATE TABLE bm_values(x INT)",
            "CREATE TABLE bm_join(seq INT)",
            "INSERT INTO bm_join VALUES(1),(2),(3),(4),(5),(6),(7)",
            "CREATE TABLE bm_wide(seq INT, k INT, x INT, a INT, b INT)",
            "INSERT INTO bm_wide SELECT seq,k,x,a,b FROM bm_outer",
            "INSERT INTO bm_wide SELECT result,100,100,5,5 FROM generate_series(101,200) g",
        ] {
            run(&mut session, sql);
        }
        let check = |session: &mut Session, sql: &str, expected: &[i64], batch: bool| {
            BATCH_MARK_TRACE.with(|trace| trace.set((0, 0)));
            let rows = run(session, sql).rows;
            assert_eq!(rows.len(), expected.len(), "{sql}: {rows:?}");
            for value in expected {
                assert!(
                    rows.contains(&vec![Cell::Int(*value), Cell::Int(1)]),
                    "{sql}: {rows:?}"
                );
            }
            let trace = BATCH_MARK_TRACE.with(Counter::get);
            assert_eq!(trace.0 > 0, batch, "{sql}: {trace:?}");
            println!("batch mark {trace:?}: {sql}");
        };
        let not_in = "SELECT o.seq,COUNT(*) FROM bm_outer o WHERE o.x NOT IN (SELECT v.x FROM bm_values v) GROUP BY o.seq";
        let in_sql = "SELECT o.seq,COUNT(*) FROM bm_outer o WHERE o.x IN (SELECT v.x FROM bm_values v) GROUP BY o.seq";
        crate::exec_guard::reset_stats();
        check(&mut session, not_in, &[1, 2, 3, 4, 5, 6, 7], true); // NULL NOT IN empty is TRUE
        let stats = crate::exec_guard::snapshot_stats();
        assert_eq!(stats.vector_subquery_builds, 1, "{stats:?}");
        check(&mut session, in_sql, &[], true);
        run(&mut session, "INSERT INTO bm_values VALUES(10),(10),(NULL)");
        check(&mut session, not_in, &[], true);
        check(&mut session, in_sql, &[1, 6, 7], true);
        run(&mut session, "DELETE FROM bm_values WHERE x IS NULL");
        check(&mut session, not_in, &[2, 3], true);
        let corr_in = "SELECT o.seq,COUNT(*) FROM bm_outer o WHERE o.x IN (SELECT i.x FROM bm_inner i WHERE i.k=o.k AND i.a>o.a AND i.b<o.b) GROUP BY o.seq";
        let corr_not_in = "SELECT o.seq,COUNT(*) FROM bm_outer o WHERE o.x NOT IN (SELECT i.x FROM bm_inner i WHERE i.k=o.k AND i.a>o.a AND i.b<o.b) GROUP BY o.seq";
        for (query, expected) in [(corr_in, &[1, 7][..]), (corr_not_in, &[5, 6][..])] {
            crate::exec_guard::reset_stats();
            check(&mut session, query, expected, true);
            let stats = crate::exec_guard::snapshot_stats();
            assert_eq!(stats.vector_subquery_builds, 1, "{query}: {stats:?}");
        }
        let joined = "SELECT o.seq,COUNT(*) FROM bm_wide o JOIN bm_join j ON o.seq=j.seq WHERE o.x NOT IN (SELECT i.x FROM bm_inner i WHERE i.k=o.k AND i.a>o.a AND i.b<o.b) GROUP BY o.seq";
        check(&mut session, joined, &[5, 6], false);
        let composite = "SELECT o.seq,COUNT(*) FROM bm_outer o WHERE o.x IN (SELECT i.x FROM bm_inner i WHERE i.k=o.k AND i.a=o.a) GROUP BY o.seq";
        check(&mut session, composite, &[], true);
        // Expressions and OR remain on the existing row path.
        let unsupported = "SELECT o.seq,COUNT(*) FROM bm_outer o WHERE o.x+0 NOT IN (SELECT v.x FROM bm_values v) GROUP BY o.seq";
        check(&mut session, unsupported, &[2, 3], false);
        run(
            &mut session,
            "CREATE TABLE bm_unsigned(seq INT, x BIGINT UNSIGNED)",
        );
        run(
            &mut session,
            "INSERT INTO bm_unsigned VALUES(1,18446744073709551615),(2,10),(3,NULL)",
        );
        let unsigned = "SELECT o.seq,COUNT(*) FROM bm_unsigned o WHERE o.x NOT IN (SELECT v.x FROM bm_values v) GROUP BY o.seq";
        check(&mut session, unsigned, &[1], true);
        let limit = "SELECT o.seq,COUNT(*) FROM bm_outer o WHERE o.x NOT IN (SELECT i.x FROM bm_inner i WHERE i.k=o.k LIMIT 1) GROUP BY o.seq";
        check(&mut session, limit, &[2, 3, 5, 6], false);
        drop(session);
        drop(engine);
        std::fs::remove_dir_all(path).unwrap();
    }

    #[test]
    fn paired_semi_anti_shares_scan_and_preserves_fallback() {
        let _legacy = crate::execute::route::with_legacy_mode();
        use crate::exec_guard::{ExecutionKnobs, reset_stats, snapshot_stats, with_knobs};
        let path = std::env::temp_dir().join(format!(
            "mors-paired-semi-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let engine = Engine::open(&path).unwrap();
        let mut session = engine.session();
        let run = |session: &mut Session, sql: &str| {
            session
                .execute(sql, &[], false)
                .unwrap_or_else(|error| panic!("{sql}: {error:?}"))
        };
        for sql in [
            "CREATE TABLE ps_outer(seq INT, k INT, v INT)",
            "CREATE TABLE ps_empty(seq INT, k INT, v INT)",
            "CREATE TABLE ps_inner(k INT, v INT, received DATE, committed DATE)",
            "CREATE TABLE ps_other(k INT, v INT, received DATE, committed DATE)",
            "INSERT INTO ps_outer VALUES (1,1,10),(2,1,10),(3,1,20),(4,2,10),(5,3,10),(6,4,10),(7,NULL,10),(8,1,NULL)",
            "INSERT INTO ps_inner VALUES (1,10,'2020-01-02','2020-01-01'),(1,20,'2020-01-01','2020-01-01'),(1,20,'2020-01-01','2020-01-01'),(2,20,'2020-01-02','2020-01-01'),(3,20,NULL,'2020-01-01'),(3,NULL,'2020-01-02','2020-01-01'),(4,10,'2020-01-02','2020-01-01'),(NULL,20,'2020-01-02','2020-01-01')",
            "INSERT INTO ps_other SELECT * FROM ps_inner",
        ] {
            run(&mut session, sql);
        }
        let sql = "SELECT o.k,COUNT(*) FROM ps_outer o WHERE EXISTS(SELECT 1 FROM ps_inner i WHERE i.k=o.k AND i.v<>o.v) AND NOT EXISTS(SELECT 1 FROM ps_inner j WHERE j.k=o.k AND j.v<>o.v AND j.received>j.committed) GROUP BY o.k";
        reset_stats();
        let canonical = |mut rows: Vec<Row>| {
            rows.sort_by_key(|row| format!("{row:?}"));
            rows
        };
        let shared = canonical(run(&mut session, sql).rows);
        assert_eq!(shared.len(), 2);
        assert!(shared.contains(&vec![Cell::Int(1), Cell::Int(2)]));
        assert!(shared.contains(&vec![Cell::Int(3), Cell::Int(1)]));
        assert_eq!(snapshot_stats().vector_subquery_builds, 1);
        assert_eq!(snapshot_stats().subquery_build_rows, 8);
        assert_eq!(snapshot_stats().dependent_subquery_plans, 2);
        EXISTS_PAIR_TEST_DISABLED.with(|n| n.set(true));
        reset_stats();
        let independent = canonical(run(&mut session, sql).rows);
        assert_eq!(snapshot_stats().vector_subquery_builds, 2);
        assert_eq!(snapshot_stats().subquery_build_rows, 16);
        EXISTS_PAIR_TEST_DISABLED.with(|n| n.set(false));
        assert_eq!(shared, independent);
        reset_stats();
        assert_eq!(canonical(run(&mut session, sql).rows), shared);
        assert_eq!(snapshot_stats().vector_subquery_builds, 1);
        let guard = with_knobs(ExecutionKnobs {
            disable_batch_subquery: true,
            ..Default::default()
        });
        let fallback = canonical(run(&mut session, sql).rows);
        drop(guard);
        assert_eq!(shared, fallback);
        use crate::execute::route::{TEST_CANDIDATE_READ_HOOK, TEST_PARENT_BUDGET};
        let budget = crate::batch::lease::Budget::new(64);
        TEST_PARENT_BUDGET.with(|slot| slot.replace(Some(budget.clone())));
        let error = session.execute(sql, &[], false).unwrap_err();
        TEST_PARENT_BUDGET.with(|slot| slot.replace(None));
        assert_eq!(error.code, 1037);
        assert_eq!(budget.used(), 0);
        reset_stats();
        assert!(
            run(&mut session, &sql.replace("ps_outer", "ps_empty"))
                .rows
                .is_empty()
        );
        reset_stats();
        let different_table = sql.replace("FROM ps_inner j", "FROM ps_other j");
        assert_eq!(canonical(run(&mut session, &different_table).rows), shared);
        assert_eq!(snapshot_stats().vector_subquery_builds, 2);
        reset_stats();
        let different_binding = sql.replace("j.v<>o.v", "j.v<>o.k");
        run(&mut session, &different_binding);
        assert_eq!(snapshot_stats().vector_subquery_builds, 2);
        let cancel = session.cancel.clone();
        TEST_CANDIDATE_READ_HOOK.with(|slot| {
            slot.replace(Some(Box::new(move || {
                cancel.store(true, std::sync::atomic::Ordering::Release)
            })))
        });
        let error = session.execute(sql, &[], false).unwrap_err();
        TEST_CANDIDATE_READ_HOOK.with(|slot| slot.replace(None));
        session
            .cancel
            .store(false, std::sync::atomic::Ordering::Release);
        assert_eq!(error.code, 1317);

        drop(session);
        drop(engine);
        std::fs::remove_dir_all(path).unwrap();
    }

    #[test]
    fn multi_source_grouped_scalar_build_and_fallback() {
        use crate::exec_guard::{ExecutionKnobs, reset_stats, snapshot_stats, with_knobs};
        let path = std::env::temp_dir().join(format!(
            "mors-multi-grouped-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let engine = Engine::open(&path).unwrap();
        let mut session = engine.session();
        let run = |session: &mut Session, sql: &str| {
            session
                .execute(sql, &[], false)
                .unwrap_or_else(|error| panic!("{sql}: {error:?}"))
        };
        for sql in [
            "CREATE TABLE mg_outer(id INT,k DECIMAL(10,2))",
            "INSERT INTO mg_outer SELECT result,1 FROM generate_series(1,200,1) g",
            "INSERT INTO mg_outer VALUES(201,99),(202,NULL)",
            "CREATE TABLE mg_a(k INT,b INT,v INT)",
            "INSERT INTO mg_a VALUES(1,1,20),(1,2,10),(1,3,5)",
            "CREATE TABLE mg_b(id INT,c INT)",
            "INSERT INTO mg_b VALUES(1,1),(2,1),(3,2)",
            "CREATE TABLE mg_c(id INT,d INT)",
            "INSERT INTO mg_c VALUES(1,1),(2,2)",
            "CREATE TABLE mg_d(id INT,enabled INT,label VARCHAR(20))",
            "INSERT INTO mg_d VALUES(1,1,'allowed'),(2,0,'other')",
            "CREATE TABLE mg_decimal(k DECIMAL(10,2),b INT,v INT)",
            "INSERT INTO mg_decimal VALUES(1.00,1,20),(1.00,2,10)",
            "CREATE TABLE mg_big(id INT,k BIGINT)",
            "INSERT INTO mg_big VALUES(1,1),(2,99),(3,NULL)",
            "CREATE TABLE mg_overflow(k INT,b INT,v BIGINT)",
            "INSERT INTO mg_overflow VALUES(1,1,10),(2,1,9223372036854775807),(2,1,1)",
        ] {
            run(&mut session, sql);
        }
        let from = "mg_a a JOIN mg_b b ON a.b=b.id JOIN mg_c c ON b.c=c.id JOIN mg_d d ON c.d=d.id";
        for limit in [10, 200] {
            let sql = format!(
                "SELECT o.id,(SELECT MIN(a.v) FROM {from} WHERE d.enabled=1 AND d.label='allowed' AND a.k=o.k) FROM mg_outer o WHERE o.id<={limit} ORDER BY o.id"
            );
            reset_stats();
            let actual = run(&mut session, &sql).rows;
            let guard = with_knobs(ExecutionKnobs {
                disable_batch_subquery: true,
                ..Default::default()
            });
            let fallback = run(&mut session, &sql).rows;
            drop(guard);
            assert_eq!(actual, fallback);
            assert_eq!(actual.len(), limit as usize);
            assert!(actual.iter().all(|row| row[1] == Cell::Int(10)));
        }
        for (from, limit) in [
            ("mg_a a,mg_b b,mg_c c,mg_d d", 10),
            ("mg_a a,mg_b b,mg_c c,mg_d d", 200),
            (
                "mg_a a CROSS JOIN mg_b b CROSS JOIN mg_c c CROSS JOIN mg_d d",
                10,
            ),
            (
                "mg_a a CROSS JOIN mg_b b CROSS JOIN mg_c c CROSS JOIN mg_d d",
                200,
            ),
        ] {
            let sql = format!(
                "SELECT o.id,(SELECT MIN(a.v) FROM {from} WHERE a.b=b.id AND b.c=c.id AND c.d=d.id AND d.enabled=1 AND a.k=o.k) FROM mg_outer o WHERE o.id<={limit} ORDER BY o.id"
            );
            reset_stats();
            let actual = run(&mut session, &sql).rows;
            let stats = snapshot_stats();
            assert_eq!(stats.dependent_subquery_plans, 1, "{stats:?}");
            assert_eq!(actual.len(), limit);
            assert!(actual.iter().all(|row| row[1] == Cell::Int(10)));
        }
        for aggregate in ["COUNT(a.v)", "SUM(a.v)", "AVG(a.v)", "0.5*SUM(a.v)"] {
            let sql = format!(
                "SELECT o.id,(SELECT {aggregate} FROM {from} WHERE d.enabled=1 AND a.k=o.k) FROM mg_outer o WHERE o.id>=200 ORDER BY o.id"
            );
            reset_stats();
            let actual = run(&mut session, &sql).rows;
            if aggregate == "COUNT(a.v)" {
                let stats = snapshot_stats();
                assert_eq!(stats.dependent_subquery_plans, 1, "{stats:?}");
            }
            let guard = with_knobs(ExecutionKnobs {
                disable_batch_subquery: true,
                ..Default::default()
            });
            let fallback = run(&mut session, &sql).rows;
            drop(guard);
            assert_eq!(actual, fallback, "{aggregate}");
            if aggregate == "COUNT(a.v)" {
                assert_eq!(actual[1][1], Cell::Int(0));
                assert_eq!(actual[2][1], Cell::Int(0));
            } else {
                assert_eq!(actual[1][1], Cell::Null);
                assert_eq!(actual[2][1], Cell::Null);
            }
        }
        let decimal = "SELECT o.id,(SELECT MIN(a.v) FROM mg_decimal a JOIN mg_b b ON a.b=b.id WHERE a.k=o.k) FROM mg_big o ORDER BY o.id";
        reset_stats();
        assert_eq!(
            run(&mut session, decimal).rows,
            vec![
                vec![Cell::Int(1), Cell::Int(10)],
                vec![Cell::Int(2), Cell::Null],
                vec![Cell::Int(3), Cell::Null],
            ]
        );
        let stats = snapshot_stats();
        assert_eq!(stats.dependent_subquery_plans, 1, "{stats:?}");
        let overflow = "SELECT (SELECT SUM(a.v) FROM mg_overflow a JOIN mg_b b ON a.b=b.id WHERE a.k=o.k) FROM mg_big o WHERE o.id=1";
        assert_eq!(run(&mut session, overflow).rows, vec![vec![Cell::Int(10)]]);
        let count = format!(
            "SELECT o.id,(SELECT COUNT(*) FROM {from} WHERE d.enabled=1 AND a.k=o.k) FROM mg_outer o WHERE o.id>=200 ORDER BY o.id"
        );
        reset_stats();
        assert_eq!(
            run(&mut session, &count).rows,
            vec![
                vec![Cell::Int(200), Cell::Int(2)],
                vec![Cell::Int(201), Cell::Int(0)],
                vec![Cell::Int(202), Cell::Int(0)],
            ]
        );
        let stats = snapshot_stats();
        assert_eq!(stats.dependent_subquery_plans, 1, "{stats:?}");
        let count = "SELECT o.id,(SELECT COUNT(*) FROM mg_a a,mg_b b,mg_c c,mg_d d WHERE a.b=b.id AND b.c=c.id AND c.d=d.id AND d.enabled=1 AND a.k=o.k) FROM mg_outer o WHERE o.id>=200 ORDER BY o.id";
        reset_stats();
        let expected = vec![
            vec![Cell::Int(200), Cell::Int(2)],
            vec![Cell::Int(201), Cell::Int(0)],
            vec![Cell::Int(202), Cell::Int(0)],
        ];
        assert_eq!(run(&mut session, count).rows, expected);
        let stats = snapshot_stats();
        assert_eq!(stats.dependent_subquery_plans, 1, "{stats:?}");
        let partitioned = ["SUM", "AVG"].map(|function| {
            let scalar = format!(
                "SELECT o.id,(SELECT {function}(a.v) FROM {from} WHERE d.enabled=1 AND a.k=o.k) FROM mg_big o ORDER BY o.id"
            );
            let expected = run(&mut session, &scalar).rows;
            (scalar, expected)
        });
        {
            let _legacy = crate::execute::route::with_legacy_mode();
            reset_stats();
            assert_eq!(run(&mut session, count).rows, expected);
            let stats = snapshot_stats();
            assert_eq!(stats.dependent_subquery_plans, 1, "{stats:?}");

            let nullable_count = count.replace("COUNT(*)", "COUNT(a.v)");
            reset_stats();
            assert_eq!(run(&mut session, &nullable_count).rows, expected);
            let stats = snapshot_stats();
            assert_eq!(stats.dependent_subquery_plans, 1, "{stats:?}");

            for function in ["MIN", "MAX"] {
                let scalar = format!(
                    "SELECT o.id,(SELECT {function}(a.v) FROM {from} WHERE d.enabled=1 AND a.k=o.k) FROM mg_big o ORDER BY o.id"
                );
                let expected = vec![
                    vec![
                        Cell::Int(1),
                        Cell::Int(if function == "MIN" { 10 } else { 20 }),
                    ],
                    vec![Cell::Int(2), Cell::Null],
                    vec![Cell::Int(3), Cell::Null],
                ];
                reset_stats();
                assert_eq!(run(&mut session, &scalar).rows, expected, "{scalar}");
                let stats = snapshot_stats();
                assert_eq!(stats.vector_subquery_builds, 1, "{scalar}: {stats:?}");
            }
            for (scalar, expected) in partitioned {
                reset_stats();
                assert_eq!(run(&mut session, &scalar).rows, expected, "{scalar}");
                assert_eq!(expected[1][1], Cell::Null);
                assert_eq!(expected[2][1], Cell::Null);
                let stats = snapshot_stats();
                assert_eq!(stats.dependent_subquery_plans, 1, "{scalar}: {stats:?}");
            }
            reset_stats();
            assert_eq!(run(&mut session, overflow).rows, vec![vec![Cell::Int(10)]]);
            let disconnected = "SELECT o.id,(SELECT MIN(a.v) FROM mg_a a CROSS JOIN mg_d d WHERE d.enabled=1 AND a.k=o.k) FROM mg_big o ORDER BY o.id";
            reset_stats();
            assert_eq!(
                run(&mut session, disconnected).rows,
                vec![
                    vec![Cell::Int(1), Cell::Int(5)],
                    vec![Cell::Int(2), Cell::Null],
                    vec![Cell::Int(3), Cell::Null],
                ]
            );
            let stats = snapshot_stats();
            assert_eq!(stats.vector_subquery_builds, 1, "{stats:?}");
            assert_eq!(stats.dependent_subquery_plans, 1, "{stats:?}");
            let minimum = count.replace("COUNT(*)", "MIN(d.label)");
            let minima = vec![
                vec![Cell::Int(200), Cell::Text("allowed".into())],
                vec![Cell::Int(201), Cell::Null],
                vec![Cell::Int(202), Cell::Null],
            ];
            reset_stats();
            assert_eq!(run(&mut session, &minimum).rows, minima);
            let stats = snapshot_stats();
            assert_eq!(stats.dependent_subquery_plans, 1, "{stats:?}");
            use crate::batch::lease::Budget;
            use crate::execute::route::{TEST_CANDIDATE_READ_HOOK, TEST_PARENT_BUDGET};
            use std::sync::atomic::Ordering;

            let tight = Budget::new(1024);
            reset_stats();
            let previous = TEST_PARENT_BUDGET.with(|slot| slot.replace(Some(tight.clone())));
            let result = session.execute(&minimum, &[], false);
            TEST_PARENT_BUDGET.with(|slot| slot.replace(previous));
            assert_eq!(result.unwrap_err().code, 1037);
            assert_eq!(snapshot_stats().vector_subquery_builds, 1);
            assert_eq!(tight.used(), 0);

            let budget = Budget::new(16 * 1024 * 1024);
            let previous = TEST_PARENT_BUDGET.with(|slot| slot.replace(Some(budget.clone())));
            let cancel = session.cancel.clone();
            TEST_CANDIDATE_READ_HOOK.with(|hook| {
                hook.replace(Some(Box::new(move || {
                    cancel.store(true, Ordering::Release)
                })));
            });
            let result = session.execute(&minimum, &[], false);
            TEST_CANDIDATE_READ_HOOK.with(|slot| slot.replace(None));
            TEST_PARENT_BUDGET.with(|slot| slot.replace(previous));
            session.cancel.store(false, Ordering::Release);
            assert_eq!(result.unwrap_err().code, 1317);
            assert!(budget.peak() > 0);
            assert_eq!(budget.used(), 0);
            assert_eq!(run(&mut session, &minimum).rows, minima);
        }
        for sql in [
            "CREATE TABLE mg_limit_a(k INT)",
            "INSERT INTO mg_limit_a VALUES(1)",
            "INSERT INTO mg_limit_a SELECT 2 FROM generate_series(1,1001,1) g",
            "CREATE TABLE mg_limit_b(k BIGINT UNSIGNED)",
            "INSERT INTO mg_limit_b VALUES(1)",
            "INSERT INTO mg_limit_b SELECT 2 FROM generate_series(1,1001,1) g",
        ] {
            run(&mut session, sql);
        }
        let limit_sql = "SELECT (SELECT COUNT(*) FROM mg_limit_a a JOIN mg_limit_b b ON a.k=b.k WHERE a.k=o.k) FROM mg_big o WHERE o.id<=2 ORDER BY o.id";
        reset_stats();
        assert_eq!(
            run(&mut session, limit_sql).rows,
            vec![vec![Cell::Int(1)], vec![Cell::Int(0)]]
        );
        drop(session);
        drop(engine);
        std::fs::remove_dir_all(path).unwrap();
    }

    #[test]
    fn row_scalar_runtime_cardinality_and_source_identity() {
        use crate::exec_guard::{reset_stats, snapshot_stats};
        use crate::execute::route::with_legacy_mode;
        use Cell::{Int, Null};
        for legacy in [true, false] {
            let _mode = legacy.then(with_legacy_mode);
            let path =
                std::env::temp_dir().join(format!("mors-single-{}-{legacy}", std::process::id()));
            let engine = Engine::open(&path).unwrap();
            let mut session = engine.session();
            for sql in [
                "CREATE TABLE a(id INT PRIMARY KEY, k INT)",
                "CREATE TABLE b(id INT PRIMARY KEY, k INT)",
                "CREATE TABLE d(k INT, v INT)",
                "INSERT INTO a VALUES (1,10),(2,20),(3,10),(4,NULL)",
                "INSERT INTO b VALUES (1,20),(2,10),(3,20),(4,10)",
                "INSERT INTO d VALUES (10,7),(20,9)",
            ] {
                session.execute(sql, &[], false).unwrap();
            }
            reset_stats();
            let filtered = session
                .execute(
                    "SELECT id,k FROM a WHERE k IN (SELECT k FROM d) ORDER BY id",
                    &[],
                    false,
                )
                .unwrap();
            assert_eq!(
                filtered.rows,
                vec![
                    vec![Int(1), Int(10)],
                    vec![Int(2), Int(20)],
                    vec![Int(3), Int(10)]
                ]
            );
            let stats = snapshot_stats();
            assert_eq!(stats.vector_subquery_builds, 1, "{legacy}: {stats:?}");
            // ON sees outer b (20), WHERE sees the local b (10).
            reset_stats();
            let scoped = "SELECT (SELECT MIN(i.v) FROM d i JOIN d j ON i.k=b.k, d b WHERE i.k=a.k AND i.k=b.k) FROM a JOIN b ON a.id=b.id WHERE a.id=1";
            assert_eq!(
                session.execute(scoped, &[], false).unwrap().rows,
                vec![vec![Null]]
            );
            let stats = snapshot_stats();
            assert_eq!(stats.vector_subquery_builds, 1, "{legacy}: {stats:?}");
            for (sql, value) in [
                (
                    "SELECT (SELECT (SELECT i.v FROM d i WHERE i.k=m.k AND i.k=a.k AND i.v>0) FROM d m WHERE m.k=a.k) FROM a WHERE a.id=1",
                    Int(7),
                ),
                (
                    "SELECT (SELECT a.v FROM d a WHERE a.k=20) FROM a WHERE a.id=1",
                    Int(9),
                ),
                (
                    "SELECT (SELECT MIN(j.v) FROM d i CROSS JOIN d j WHERE i.k=a.k AND j.v>a.k) FROM a WHERE a.id=1",
                    Null,
                ),
            ] {
                reset_stats();
                assert_eq!(
                    session.execute(sql, &[], false).unwrap().rows,
                    vec![vec![value]],
                    "{sql}"
                );
                assert!(snapshot_stats().vector_subquery_builds > 0, "{sql}");
            }
            assert!(
                session
                    .execute(
                        "SELECT (SELECT k FROM d i JOIN d j ON i.k=j.k) FROM a",
                        &[],
                        false
                    )
                    .is_err()
            );
            let single = "SELECT (SELECT v FROM d WHERE d.k=a.k) FROM a WHERE a.id=1";
            reset_stats();
            assert!(session.execute(single, &[], true).unwrap().rows.is_empty());
            assert_eq!(snapshot_stats().vector_subquery_builds, 0);
            assert_eq!(
                session.execute(single, &[], false).unwrap().rows,
                vec![vec![Cell::Int(7)]]
            );
            let stats = snapshot_stats();
            assert_eq!(stats.vector_subquery_builds, 1, "{legacy}: {stats:?}");
            reset_stats();
            let join = "SELECT a.id, (SELECT v FROM d WHERE d.k=a.k) AS x, (SELECT v FROM d WHERE d.k=b.k) AS y FROM a JOIN b ON a.id=b.id ORDER BY a.id";
            assert_eq!(
                session.execute(join, &[], false).unwrap().rows,
                vec![
                    vec![Int(1), Int(7), Int(9)],
                    vec![Int(2), Int(9), Int(7)],
                    vec![Int(3), Int(7), Int(9)],
                    vec![Int(4), Null, Int(7)],
                ]
            );
            let stats = snapshot_stats();
            assert!(stats.vector_subquery_builds > 0, "{legacy}: {stats:?}");
            for (sql, expected) in [
                (
                    "SELECT (SELECT (SELECT v FROM d WHERE d.k=a.k) FROM b WHERE b.id=a.id) FROM a ORDER BY a.id",
                    vec![Int(7), Int(9), Int(7), Null],
                ),
                (
                    "SELECT (SELECT (SELECT v FROM d WHERE d.k=a.k) FROM b a WHERE a.id=1) FROM a ORDER BY a.id",
                    vec![Int(9); 4],
                ),
            ] {
                reset_stats();
                let result = session.execute(sql, &[], false).unwrap();
                assert_eq!(
                    result.rows,
                    expected.into_iter().map(|x| vec![x]).collect::<Vec<_>>(),
                    "{legacy}: {sql}"
                );
                let stats = snapshot_stats();
                assert!(
                    stats.vector_subquery_builds > 0,
                    "{legacy}: {sql}: {stats:?}"
                );
            }
            let missing = "SELECT (SELECT v FROM d a WHERE a.missing=1) FROM a";
            for prepare in [true, false] {
                let error = session.execute(missing, &[], prepare).unwrap_err();
                assert_eq!((error.code, error.state), (20301, "HY000"));
            }
            session
                .execute("INSERT INTO d VALUES (10,8)", &[], false)
                .unwrap();
            assert!(session.execute(single, &[], true).unwrap().rows.is_empty());
            assert_eq!(
                session.execute(single, &[], false).err().unwrap().code,
                20101
            );
            assert_eq!(
                session.execute("SELECT 1", &[], false).unwrap().rows,
                vec![vec![Int(1)]]
            );
            drop(session);
            drop(engine);
            std::fs::remove_dir_all(path).unwrap();
        }
    }

    #[test]
    fn independent_scalar_count_uses_physical_plan_in_both_outer_routes() {
        use crate::exec_guard::{reset_stats, snapshot_stats};
        use crate::execute::route::with_legacy_mode;

        let path =
            std::env::temp_dir().join(format!("mors-independent-count-{}", std::process::id()));
        let engine = Engine::open(&path).unwrap();
        let mut session = engine.session();
        for sql in [
            "CREATE TABLE ic_o(id INT PRIMARY KEY)",
            "INSERT INTO ic_o VALUES (1),(2)",
            "CREATE TABLE ic_i(v INT)",
            "INSERT INTO ic_i VALUES (1),(1),(NULL)",
        ] {
            session.execute(sql, &[], false).unwrap();
        }
        for legacy in [false, true] {
            let _mode = legacy.then(with_legacy_mode);
            let no_source = "SELECT (SELECT COUNT(i.v) FROM ic_i i)";
            reset_stats();
            assert!(
                session
                    .execute(no_source, &[], true)
                    .unwrap()
                    .rows
                    .is_empty()
            );
            assert_eq!(snapshot_stats().vector_subquery_builds, 0);
            let result = session.execute(no_source, &[], false).unwrap();
            assert_eq!(result.rows, vec![vec![Cell::Int(2)]]);
            let stats = snapshot_stats();
            assert_eq!(
                stats.vector_subquery_builds, 1,
                "legacy={legacy}: {stats:?}"
            );
            for (predicate, expected) in [("i.v=1", 1), ("i.v=0", 0)] {
                let query = format!(
                    "SELECT EXISTS (SELECT i.v + 9223372036854775807 FROM ic_i i WHERE {predicate})"
                );
                reset_stats();
                assert!(session.execute(&query, &[], true).unwrap().rows.is_empty());
                assert_eq!(snapshot_stats().vector_subquery_builds, 0);
                let result = session.execute(&query, &[], false).unwrap();
                assert_eq!(result.rows, vec![vec![Cell::Int(expected)]]);
                let stats = snapshot_stats();
                assert_eq!(
                    stats.vector_subquery_builds, 1,
                    "legacy={legacy}: {stats:?}"
                );
            }
            for (predicate, expected, builds) in [
                (
                    "o.id>0",
                    vec![
                        vec![Cell::Int(1), Cell::Int(2)],
                        vec![Cell::Int(2), Cell::Int(2)],
                    ],
                    1,
                ),
                ("o.id=0", vec![], 0),
            ] {
                let query = format!(
                    "SELECT o.id,(SELECT COUNT(i.v) FROM ic_i i) FROM ic_o o WHERE {predicate} ORDER BY o.id"
                );
                reset_stats();
                let prepared = session.execute(&query, &[], true).unwrap();
                assert!(prepared.rows.is_empty());
                assert_eq!(snapshot_stats().vector_subquery_builds, 0);
                reset_stats();
                let result = session.execute(&query, &[], false).unwrap();
                let stats = snapshot_stats();
                assert_eq!(result.rows, expected);
                assert_eq!(
                    stats.vector_subquery_builds, builds,
                    "legacy={legacy}: {stats:?}"
                );
            }
        }
        drop(session);
        drop(engine);
        std::fs::remove_dir_all(path).unwrap();
    }

    #[test]
    fn nullable_count_subquery_uses_physical_plan_in_both_outer_routes() {
        use crate::batch::lease::Budget;
        use crate::exec_guard::{reset_stats, snapshot_stats};
        use crate::execute::route::{TEST_PARENT_BUDGET, with_legacy_mode};

        let path = std::env::temp_dir().join(format!("mors-nullable-count-{}", std::process::id()));
        let engine = Engine::open(&path).unwrap();
        engine.stop_column_maintenance_for_test();
        let mut session = engine.session();
        for sql in [
            "CREATE TABLE nc_o(id INT PRIMARY KEY,k DECIMAL(8,2))",
            "INSERT INTO nc_o VALUES (1,1),(2,1),(3,2),(4,3),(5,NULL)",
            "CREATE TABLE nc_a(k INT,b INT,v INT)",
            "INSERT INTO nc_a VALUES (1,1,10),(1,2,NULL),(2,1,NULL),(3,3,100)",
            "CREATE TABLE nc_b(id INT PRIMARY KEY)",
            "INSERT INTO nc_b VALUES (1),(2)",
        ] {
            session.execute(sql, &[], false).unwrap();
        }
        let query = "SELECT o.id,(SELECT COUNT(a.v) FROM nc_a a JOIN nc_b b ON a.b=b.id WHERE a.k=o.k) FROM nc_o o ORDER BY o.id";
        let expected: Vec<_> = [1, 1, 0, 0, 0]
            .into_iter()
            .enumerate()
            .map(|(id, count)| vec![Cell::Int(id as i64 + 1), Cell::Int(count)])
            .collect();
        for legacy in [false, true] {
            let _mode = legacy.then(with_legacy_mode);
            let budget = Budget::new(16 * 1024 * 1024);
            let old_budget = TEST_PARENT_BUDGET.with(|slot| slot.replace(Some(budget.clone())));
            reset_stats();
            let prepared = session.execute(query, &[], true).unwrap();
            let prepare_stats = snapshot_stats();
            let result = session.execute(query, &[], false);
            let stats = snapshot_stats();
            TEST_PARENT_BUDGET.with(|slot| slot.replace(old_budget));
            assert!(prepared.rows.is_empty());
            assert_eq!(prepare_stats.vector_subquery_builds, 0);
            assert_eq!(result.unwrap().rows, expected);
            assert_eq!(
                stats.vector_subquery_builds, 1,
                "legacy={legacy}: {stats:?}"
            );
            assert!(budget.peak() > 0);
            assert_eq!(budget.used(), 0);
        }
        drop(session);
        drop(engine);
        std::fs::remove_dir_all(path).unwrap();
    }

    #[test]
    fn multi_source_grouped_subquery_spills_join() {
        use crate::exec_guard::reset_stats;
        let path = std::env::temp_dir().join(format!(
            "mors-multi-grouped-spill-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let engine = Engine::open(&path).unwrap();
        let mut session = engine.session();
        let run = |session: &mut Session, sql: &str| {
            session
                .execute(sql, &[], false)
                .unwrap_or_else(|error| panic!("{sql}: {error:?}"))
        };
        run(&mut session, "CREATE TABLE spill_outer(k INT)");
        run(&mut session, "INSERT INTO spill_outer VALUES(1)");
        run(&mut session, "CREATE TABLE spill_a(k INT, v VARCHAR(9000))");
        run(&mut session, "CREATE TABLE spill_b(k INT)");
        let value = "x".repeat(8192);
        run(
            &mut session,
            &format!("INSERT INTO spill_a SELECT result,'{value}' FROM generate_series(1,700,1) g"),
        );
        run(
            &mut session,
            "INSERT INTO spill_b SELECT result FROM generate_series(1,700,1) g",
        );
        crate::execute::spill::TEST_FORCE_JOIN_SPILL_BYTES.set(Some(1));
        reset_stats();
        let rows = run(&mut session, "SELECT (SELECT MIN(a.v) FROM spill_a a JOIN spill_b b ON a.k=b.k WHERE a.k=o.k) FROM spill_outer o").rows;
        crate::execute::spill::TEST_FORCE_JOIN_SPILL_BYTES.set(None);
        let (partitions, bytes, _, _) = crate::execute::route::LAST_STATS.get();
        assert!(partitions > 0 && bytes > 0, "{partitions}, {bytes}");
        assert_eq!(rows, vec![vec![Cell::Text(value)]]);
        drop(session);
        drop(engine);
        std::fs::remove_dir_all(path).unwrap();
    }

    #[test]
    fn grouped_batch_semi_anti_and_row_fallback() {
        let _legacy = crate::execute::route::with_legacy_mode();

        let path = std::env::temp_dir().join(format!(
            "mors-batch-semi-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let engine = Engine::open(&path).unwrap();
        let mut session = engine.session();
        let run = |session: &mut Session, sql: &str| {
            session
                .execute(sql, &[], false)
                .unwrap_or_else(|error| panic!("{sql}: {error:?}"))
        };
        for sql in [
            "CREATE TABLE bs_outer(seq INT, k INT, v INT)",
            "CREATE TABLE bs_inner(k INT, v INT)",
            "INSERT INTO bs_outer VALUES(1,1,10),(2,1,20),(3,1,NULL),(4,2,10),(5,NULL,10),(6,3,1)",
            "INSERT INTO bs_inner VALUES(1,10),(1,10),(1,30),(2,NULL),(NULL,10)",
        ] {
            run(&mut session, sql);
        }
        let cases = [
            (
                "SELECT o.k,COUNT(*) FROM bs_outer o WHERE EXISTS(SELECT 1 FROM bs_inner i WHERE i.k=o.k) GROUP BY o.k",
                vec![
                    vec![Cell::Int(1), Cell::Int(3)],
                    vec![Cell::Int(2), Cell::Int(1)],
                ],
            ),
            (
                "SELECT o.k,COUNT(*) FROM bs_outer o WHERE NOT EXISTS(SELECT 1 FROM bs_inner i WHERE i.k=o.k) GROUP BY o.k",
                vec![
                    vec![Cell::Null, Cell::Int(1)],
                    vec![Cell::Int(3), Cell::Int(1)],
                ],
            ),
            (
                "SELECT o.k,COUNT(*) FROM bs_outer o WHERE EXISTS(SELECT 1 FROM bs_inner i WHERE i.k=o.k AND i.v<>o.v) GROUP BY o.k",
                vec![vec![Cell::Int(1), Cell::Int(2)]],
            ),
            (
                "SELECT o.k,COUNT(*) FROM bs_outer o WHERE EXISTS(SELECT 1 FROM bs_inner i WHERE i.k=o.k AND i.v=o.v) GROUP BY o.k",
                vec![vec![Cell::Int(1), Cell::Int(1)]],
            ),
            (
                "SELECT o.k,COUNT(*) FROM bs_outer o WHERE NOT EXISTS(SELECT 1 FROM bs_inner i WHERE i.k=o.k AND i.v=o.v) GROUP BY o.k",
                vec![
                    vec![Cell::Int(1), Cell::Int(2)],
                    vec![Cell::Int(2), Cell::Int(1)],
                    vec![Cell::Null, Cell::Int(1)],
                    vec![Cell::Int(3), Cell::Int(1)],
                ],
            ),
        ];
        for (sql, expected) in cases {
            BATCH_EXISTS_TRACE.with(|trace| trace.set((0, 0)));
            let actual = run(&mut session, sql).rows;
            assert_eq!(actual.len(), expected.len(), "{sql}: {actual:?}");
            for row in &expected {
                assert!(actual.contains(row), "{sql}: {actual:?}");
            }
            let trace = BATCH_EXISTS_TRACE.with(Counter::get);
            assert!(
                trace.0 > 0 && trace.1 >= 6,
                "batch semi probe absent: {sql}: {trace:?}"
            );
            println!("batch exists probe {trace:?}: {sql}");
            let no_batch = crate::exec_guard::with_knobs(crate::exec_guard::ExecutionKnobs {
                disable_batch_subquery: true,
                ..Default::default()
            });
            BATCH_EXISTS_TRACE.with(|trace| trace.set((0, 0)));
            let fallback = run(&mut session, sql).rows;
            drop(no_batch);
            assert_eq!(fallback.len(), expected.len(), "{sql}: {fallback:?}");
            for row in &expected {
                assert!(fallback.contains(row), "{sql}: {fallback:?}");
            }
            assert_eq!(BATCH_EXISTS_TRACE.with(Counter::get), (0, 0));
        }
        // NOT IN remains a nullable MARK operation and must not use EXISTS.
        BATCH_EXISTS_TRACE.with(|trace| trace.set((0, 0)));
        assert!(run(&mut session, "SELECT o.k,COUNT(*) FROM bs_outer o WHERE o.k NOT IN (SELECT i.k FROM bs_inner i) GROUP BY o.k").rows.is_empty());
        assert_eq!(BATCH_EXISTS_TRACE.with(Counter::get), (0, 0));
        drop(session);
        drop(engine);
        std::fs::remove_dir_all(path).unwrap();
    }

    #[test]
    fn correlated_in_builds_once_with_nullable_mark_and_same_row_residuals() {
        let path = std::env::temp_dir().join(format!(
            "mors-corr-in-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let engine = Engine::open(&path).unwrap();
        let mut session = engine.session();
        let run = |session: &mut Session, sql: &str| {
            session
                .execute(sql, &[], false)
                .unwrap_or_else(|error| panic!("{sql}: {error:?}"))
        };
        for sql in [
            "CREATE TABLE ci_outer(seq INT, k INT, x INT, a INT, b INT)",
            "CREATE TABLE ci_inner(k INT, x INT, a INT, b INT)",
            "INSERT INTO ci_outer VALUES (1,1,10,5,5),(2,1,11,5,5),(3,1,99,5,5),(4,2,NULL,5,5),(5,3,NULL,5,5),(6,NULL,10,5,5),(7,4,10,5,5)",
            "INSERT INTO ci_inner VALUES (1,10,6,4),(1,10,6,4),(1,NULL,6,4),(1,11,6,6),(1,11,4,4),(2,7,6,4),(4,10,6,4),(NULL,10,6,4)",
        ] {
            run(&mut session, sql);
        }
        let query = "SELECT o.seq, o.x IN (SELECT i.x FROM ci_inner i WHERE i.k=o.k AND i.a>o.a AND i.b<o.b), o.x NOT IN (SELECT i.x FROM ci_inner i WHERE i.k=o.k AND i.a>o.a AND i.b<o.b) FROM ci_outer o ORDER BY o.seq";
        let expected = vec![
            vec![Cell::Int(1), Cell::Int(1), Cell::Int(0)],
            vec![Cell::Int(2), Cell::Null, Cell::Null],
            vec![Cell::Int(3), Cell::Null, Cell::Null],
            vec![Cell::Int(4), Cell::Null, Cell::Null],
            vec![Cell::Int(5), Cell::Int(0), Cell::Int(1)],
            vec![Cell::Int(6), Cell::Int(0), Cell::Int(1)],
            vec![Cell::Int(7), Cell::Int(1), Cell::Int(0)],
        ];
        crate::exec_guard::reset_stats();
        assert_eq!(run(&mut session, query).rows, expected);
        assert_eq!(
            crate::exec_guard::snapshot_stats().vector_subquery_builds,
            1
        );
        let filtered = "SELECT o.seq FROM ci_outer o WHERE o.x IN (SELECT i.x FROM ci_inner i WHERE i.k=o.k AND i.a>o.a AND i.b<o.b) ORDER BY o.seq";
        let filtered_rows = vec![vec![Cell::Int(1)], vec![Cell::Int(7)]];
        crate::exec_guard::reset_stats();
        assert_eq!(run(&mut session, filtered).rows, filtered_rows);
        assert_eq!(
            crate::exec_guard::snapshot_stats().vector_subquery_builds,
            1
        );
        {
            let _legacy = crate::execute::route::with_legacy_mode();
            crate::exec_guard::reset_stats();
            assert_eq!(run(&mut session, filtered).rows, filtered_rows);
            let stats = crate::exec_guard::snapshot_stats();
            assert_eq!(stats.vector_subquery_builds, 1, "{stats:?}");
            let no_batch = crate::exec_guard::with_knobs(crate::exec_guard::ExecutionKnobs {
                disable_batch_subquery: true,
                ..Default::default()
            });
            assert_eq!(run(&mut session, query).rows, expected);
            drop(no_batch);
        }
        run(&mut session, "BEGIN");
        run(&mut session, "INSERT INTO ci_inner VALUES(1,11,6,4)");
        assert_eq!(
            run(&mut session, query).rows[1],
            vec![Cell::Int(2), Cell::Int(1), Cell::Int(0)]
        );
        run(&mut session, "ROLLBACK");
        assert_eq!(run(&mut session, query).rows, expected);
        run(
            &mut session,
            "CREATE VIEW ci_view AS SELECT k,x,a,b FROM ci_inner",
        );
        assert_eq!(run(&mut session, "SELECT o.seq FROM ci_outer o WHERE o.x IN (SELECT i.x FROM ci_view i WHERE i.k=o.k AND i.a>o.a AND i.b<o.b) ORDER BY o.seq").rows, vec![vec![Cell::Int(1)], vec![Cell::Int(7)]]);
        assert!(run(&mut session, "SELECT o.seq FROM ci_outer o WHERE o.x IN (SELECT i.x FROM ci_inner i WHERE i.k=o.k LIMIT 0)").rows.is_empty());
        assert_eq!(run(&mut session, "SELECT o.seq FROM ci_outer o WHERE o.x IN (SELECT o.x FROM ci_inner o WHERE o.k=o.k) ORDER BY o.seq").rows, vec![vec![Cell::Int(1)],vec![Cell::Int(2)],vec![Cell::Int(6)],vec![Cell::Int(7)]]);
        run(&mut session, "INSERT INTO ci_inner VALUES(1,99,5,2)");
        let composite = "SELECT o.seq FROM ci_outer o WHERE o.x IN (SELECT i.x FROM ci_inner i WHERE i.k=o.k AND i.a=o.a) ORDER BY o.seq";
        crate::exec_guard::reset_stats();
        assert_eq!(run(&mut session, composite).rows, vec![vec![Cell::Int(3)]]);
        assert_eq!(
            crate::exec_guard::snapshot_stats().vector_subquery_builds,
            1
        );
        let with_residual = composite.replace("i.a=o.a", "i.a=o.a AND i.b<o.b");
        crate::exec_guard::reset_stats();
        assert_eq!(
            run(&mut session, &with_residual).rows,
            vec![vec![Cell::Int(3)]]
        );
        assert_eq!(
            crate::exec_guard::snapshot_stats().vector_subquery_builds,
            1
        );
        drop(session);
        drop(engine);
        std::fs::remove_dir_all(path).unwrap();
    }

    #[test]
    fn where_exists_builds_once_and_preserves_results() {
        let _legacy = crate::execute::route::with_legacy_mode();

        let path = std::env::temp_dir().join(format!(
            "mors-semi-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let engine = Engine::open(&path).unwrap();
        let mut session = engine.session();
        let run = |session: &mut Session, sql: &str| {
            session
                .execute(sql, &[], false)
                .unwrap_or_else(|error| panic!("{sql}: {error:?}"))
        };
        for sql in [
            "CREATE TABLE semi_outer(seq INT, k INT)",
            "CREATE TABLE semi_inner(k INT, flag INT)",
            "INSERT INTO semi_outer VALUES(1,1),(2,1),(3,2),(4,3),(5,NULL)",
            "INSERT INTO semi_inner VALUES(1,1),(1,1),(2,0),(NULL,1)",
        ] {
            run(&mut session, sql);
        }
        let check = |session: &mut Session, sql: &str, expected: Vec<Row>, builds| {
            crate::exec_guard::reset_stats();
            assert_eq!(run(session, sql).rows, expected, "{sql}");
            let count = crate::exec_guard::snapshot_stats().vector_subquery_builds;
            assert_eq!(count, builds, "{sql}");
            println!("{sql}: builds={count}");
        };
        check(
            &mut session,
            "SELECT o.seq FROM semi_outer o WHERE o.seq>0 AND EXISTS(SELECT 1 FROM semi_inner i WHERE i.k=o.k AND i.flag=1) ORDER BY o.seq",
            vec![vec![Cell::Int(1)], vec![Cell::Int(2)]],
            1,
        );
        check(
            &mut session,
            "SELECT o.seq FROM semi_outer o WHERE NOT EXISTS(SELECT 1 FROM semi_inner i WHERE i.k=o.k AND i.flag=1) ORDER BY o.seq",
            vec![vec![Cell::Int(3)], vec![Cell::Int(4)], vec![Cell::Int(5)]],
            1,
        );
        check(
            &mut session,
            "SELECT o.seq FROM semi_outer o WHERE EXISTS(SELECT * FROM semi_inner i WHERE o.k=i.k AND i.flag=1) ORDER BY o.seq",
            vec![vec![Cell::Int(1)], vec![Cell::Int(2)]],
            1,
        );
        check(
            &mut session,
            "SELECT o.seq FROM semi_outer o WHERE o.seq=1 OR EXISTS(SELECT 1 FROM semi_inner i WHERE i.k=o.k AND i.flag=1) ORDER BY o.seq",
            vec![vec![Cell::Int(1)], vec![Cell::Int(2)]],
            1,
        );
        for (slice, expected, vector_builds) in [
            ("LIMIT 1", vec![vec![Cell::Int(1)], vec![Cell::Int(2)]], 1),
            (
                "LIMIT 1 OFFSET 1",
                vec![vec![Cell::Int(1)], vec![Cell::Int(2)]],
                1,
            ),
            ("LIMIT 1 OFFSET 2", Vec::new(), 1),
            ("LIMIT 0", Vec::new(), 0),
        ] {
            let sql = format!(
                "SELECT o.seq FROM semi_outer o WHERE EXISTS(SELECT 1 FROM semi_inner i WHERE i.k=o.k AND i.flag=1 {slice}) ORDER BY o.seq"
            );
            crate::exec_guard::reset_stats();
            check(&mut session, &sql, expected, vector_builds);
            let stats = crate::exec_guard::snapshot_stats();
            assert_eq!(
                stats.vector_subquery_builds, vector_builds,
                "{sql}: {stats:?}"
            );
        }
        run(&mut session, "CREATE TABLE semi_extra(seq INT)");
        run(&mut session, "INSERT INTO semi_extra VALUES(1),(2)");
        check(
            &mut session,
            "SELECT o.seq FROM semi_outer o JOIN semi_extra e ON e.seq=o.seq WHERE EXISTS(SELECT 1 FROM semi_inner i WHERE i.k=o.k AND i.flag=1) ORDER BY o.seq",
            vec![vec![Cell::Int(1)], vec![Cell::Int(2)]],
            0,
        );
        for sql in [
            "CREATE TABLE group_outer(seq INT, k INT, v INT)",
            "CREATE TABLE group_inner(k INT, v INT, received DATE, committed DATE)",
            "INSERT INTO group_outer VALUES(1,1,10),(2,1,20),(3,1,NULL),(4,2,10),(5,NULL,10)",
            "INSERT INTO group_inner VALUES(1,10,'2020-01-02','2020-01-01'),(1,10,'2020-01-02','2020-01-01'),(1,20,'2020-01-01','2020-01-02'),(2,NULL,'2020-01-02','2020-01-01'),(NULL,20,'2020-01-02','2020-01-01')",
        ] {
            run(&mut session, sql);
        }
        check(
            &mut session,
            "SELECT o.seq FROM group_outer o WHERE EXISTS(SELECT 1 FROM group_inner i WHERE i.k=o.k AND i.v<>o.v AND i.received>i.committed) ORDER BY o.seq",
            vec![vec![Cell::Int(2)]],
            1,
        );
        check(
            &mut session,
            "SELECT o.seq FROM group_outer o WHERE NOT EXISTS(SELECT 1 FROM group_inner i WHERE i.k=o.k AND i.v<>o.v AND i.received>i.committed) ORDER BY o.seq",
            vec![
                vec![Cell::Int(1)],
                vec![Cell::Int(3)],
                vec![Cell::Int(4)],
                vec![Cell::Int(5)],
            ],
            1,
        );
        check(
            &mut session,
            "SELECT o.seq FROM group_outer o WHERE EXISTS(SELECT 1 FROM group_inner i WHERE i.k=o.k AND i.v=o.v) ORDER BY o.seq",
            vec![vec![Cell::Int(1)], vec![Cell::Int(2)]],
            1,
        );
        check(
            &mut session,
            "SELECT o.k, COUNT(*) FROM group_outer o JOIN semi_extra e ON e.seq=o.seq WHERE EXISTS(SELECT 1 FROM group_inner i WHERE i.k=o.k AND i.v<>o.v) AND NOT EXISTS(SELECT 1 FROM group_inner j WHERE j.k=o.k AND j.v<>o.v AND j.received>j.committed) GROUP BY o.k",
            vec![vec![Cell::Int(1), Cell::Int(1)]],
            0,
        );
        run(&mut session, "DELETE FROM group_inner");
        check(
            &mut session,
            "SELECT o.seq FROM group_outer o WHERE NOT EXISTS(SELECT 1 FROM group_inner i WHERE i.k=o.k AND i.v<>o.v) ORDER BY o.seq",
            (1..=5).map(|n| vec![Cell::Int(n)]).collect(),
            1,
        );
        check(
            &mut session,
            "SELECT o.seq FROM semi_outer o WHERE o.k NOT IN (SELECT i.k FROM semi_inner i WHERE i.flag=1) ORDER BY o.seq",
            vec![],
            1,
        );
        for sql in [
            "CREATE TABLE semi_unsigned_outer(k INT UNSIGNED)",
            "CREATE TABLE semi_unsigned_inner(k BIGINT UNSIGNED)",
            "INSERT INTO semi_unsigned_outer VALUES(1),(2)",
            "INSERT INTO semi_unsigned_inner VALUES(1)",
        ] {
            run(&mut session, sql);
        }
        check(
            &mut session,
            "SELECT o.k FROM semi_unsigned_outer o WHERE EXISTS(SELECT 1 FROM semi_unsigned_inner i WHERE i.k=o.k)",
            vec![vec![Cell::Int(1)]],
            1,
        );
        let no_batch = crate::exec_guard::with_knobs(crate::exec_guard::ExecutionKnobs {
            disable_batch_subquery: true,
            ..Default::default()
        });
        check(
            &mut session,
            "SELECT o.seq FROM semi_outer o WHERE EXISTS(SELECT 1 FROM semi_inner i WHERE i.k=o.k AND i.flag=1) ORDER BY o.seq",
            vec![vec![Cell::Int(1)], vec![Cell::Int(2)]],
            1,
        );
        drop(no_batch);
        run(&mut session, "DELETE FROM semi_inner WHERE k IS NOT NULL");
        check(
            &mut session,
            "SELECT o.seq FROM semi_outer o WHERE NOT EXISTS(SELECT 1 FROM semi_inner i WHERE i.k=o.k) ORDER BY o.seq",
            (1..=5).map(|n| vec![Cell::Int(n)]).collect(),
            1,
        );
        drop(session);
        drop(engine);
        std::fs::remove_dir_all(path).unwrap();
    }
}
