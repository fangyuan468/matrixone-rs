//! Authorize each named snapshot source before ordinary SELECT execution.
use super::query_result::HistoricalSource;
use super::{Session, Transaction, roles};
use crate::kv::ReadableDatabase;
use crate::schema::{SNAPSHOT_RELATION_PREFIX, ident, table_name};
use crate::snapshots::v2;
use crate::storage::{SnapshotRelation, View};
use crate::types::{Error, Result, check_cancel, storage};
use sqlparser::ast::{Expr, Ident, Query, TableFactor, TableVersion, Value, VisitMut, VisitorMut};
use std::{collections::BTreeMap, ops::ControlFlow};

pub(super) enum Bindings {
    Legacy,
    Named {
        query: Box<Query>,
        checks: Vec<Query>,
        sources: BTreeMap<String, SnapshotRelation>,
        identities: BTreeMap<String, HistoricalSource>,
    },
}

pub(super) fn bind(
    session: &Session,
    data: &View<'_>,
    query: &Query,
    checks: &[Query],
) -> Result<Bindings> {
    // A repeatable-read view may predate a grant revocation or replacement
    // object. Pin one current permission view for every historical source.
    let current = matches!(
        session.transaction,
        Some(Transaction::Snapshot { .. } | Transaction::Staged(_))
    )
    .then(|| session.engine.db.begin_read().map_err(storage))
    .transpose()?;
    let permission = current.as_ref().map_or_else(
        || data.without_temporary(),
        |tx| View::Read(tx, session.tenant, None),
    );
    permission.check_tenant()?;
    let mut binder = Binder {
        session,
        data,
        permission: &permission,
        sources: BTreeMap::new(),
        identities: BTreeMap::new(),
        resolved: BTreeMap::new(),
        legacy: false,
    };
    let mut query = Box::new(query.clone());
    let mut checks = checks.to_vec();
    for query in std::iter::once(query.as_mut()).chain(&mut checks) {
        if let ControlFlow::Break(error) = VisitMut::visit(query, &mut binder) {
            return Err(error);
        }
    }
    if binder.legacy {
        if !binder.sources.is_empty() || checks.iter().any(crate::sql::has_snapshot_sources) {
            return Err(Error::unsupported(
                "legacy snapshot sources require a single-table SELECT",
            ));
        }
        return Ok(Bindings::Legacy);
    }
    Ok(Bindings::Named {
        query,
        checks,
        sources: binder.sources,
        identities: binder.identities,
    })
}

struct Binder<'a> {
    session: &'a Session,
    data: &'a View<'a>,
    permission: &'a View<'a>,
    sources: BTreeMap<String, SnapshotRelation>,
    identities: BTreeMap<String, HistoricalSource>,
    resolved: BTreeMap<(String, String), Ident>,
    legacy: bool,
}

impl Binder<'_> {
    fn resolve(&mut self, factor: &mut TableFactor) -> Result<()> {
        let TableFactor::Table { name, version, .. } = factor else {
            return Ok(());
        };
        let Some(TableVersion::ForSystemTimeAsOf(Expr::Value(Value::SingleQuotedString(snapshot)))) =
            version
        else {
            return Ok(());
        };
        check_cancel(&self.session.cancel)?;
        let snapshot = ident(snapshot)?;
        let original = table_name(name, &self.session.database)?;
        self.data.check_system_table_visibility(&original)?;
        let resolve = (snapshot, original);
        let database = if let Some(database) = self.resolved.get(&resolve) {
            database.clone()
        } else {
            let (snapshot, original) = &resolve;
            let Some(source) = v2::lookup_relation(
                self.data,
                self.session.tenant,
                self.session.tenant == 0 && self.session.principal.is_none(),
                snapshot,
                original,
            )?
            else {
                self.legacy = true;
                return Ok(());
            };
            if let Some(principal) = &self.session.principal {
                roles::authorize_snapshot_select(
                    self.permission,
                    principal,
                    original,
                    (source.database_id, source.table_id),
                    self.session.secondary_roles,
                    &self.session.cancel,
                )?;
            }
            let database = Ident::with_quote(
                '`',
                format!("{SNAPSHOT_RELATION_PREFIX}{}", self.sources.len()),
            );
            let key = format!("{}.{}", database.value, source.table);
            self.identities.insert(
                key.clone(),
                HistoricalSource {
                    tenant: source.tenant,
                    relation: original.clone(),
                    database_id: source.database_id,
                    table_id: source.table_id,
                    snapshot_id: source.snapshot_id,
                },
            );
            self.sources
                .insert(key, v2::row_binding(self.data, snapshot, source)?);
            self.resolved.insert(resolve, database.clone());
            database
        };
        // Preserve the user's relation qualifier, including a case-sensitive
        // alias or the table's implicit alias, while changing its read key.
        let table = name
            .0
            .pop()
            .ok_or_else(|| storage("empty historical relation"))?;
        name.0 = vec![database, table];
        *version = None;
        Ok(())
    }
}

impl VisitorMut for Binder<'_> {
    type Break = Error;

    fn pre_visit_table_factor(&mut self, factor: &mut TableFactor) -> ControlFlow<Error> {
        match self.resolve(factor) {
            Ok(()) => ControlFlow::Continue(()),
            Err(error) => ControlFlow::Break(error),
        }
    }
}

/// Use one committed view for the entire plan. The parser has already checked
/// that every leaf requests this exact point and that no nested source exists.
pub(super) fn at_read_point(
    session: &Session,
    query: &Query,
    point: &str,
    mut context: crate::context::EvalContext<'_>,
    prepare: bool,
    column_sink: Option<&mut dyn super::ColumnResultSink>,
) -> Result<super::Reply> {
    check_cancel(&session.cancel)?;
    let snapshot = session.engine.read_points.acquire(point)?;
    let current = session.engine.db.begin_read().map_err(storage)?;
    let permission = View::Read(&current, session.tenant, None);
    permission.check_tenant()?;
    let rules = session.active_relation_rules(&permission)?;
    let historical = View::Read(&snapshot, session.tenant, None);
    historical.check_tenant()?;
    let _access = historical.column_access();
    let mut query = query.clone();
    let sqlparser::ast::SetExpr::Select(select) = query.body.as_mut() else {
        return Err(storage("missing historical SELECT"));
    };
    for root in &mut select.from {
        for factor in std::iter::once(&mut root.relation)
            .chain(root.joins.iter_mut().map(|join| &mut join.relation))
        {
            let TableFactor::Table { name, version, .. } = factor else {
                return Err(storage("missing historical table"));
            };
            check_cancel(&session.cancel)?;
            let name = table_name(name, &session.database)?;
            let (database, _) = name
                .split_once('.')
                .ok_or_else(|| storage("unqualified historical table"))?;
            if historical.subscription(session.tenant, database)?.is_some() {
                return Err(Error::unsupported(
                    "MO_TS on subscriptions is not implemented",
                ));
            }
            let Some((_, schema)) = historical
                .column_table(&name)?
                .filter(|(tenant, schema)| *tenant == session.tenant && !schema.view)
            else {
                return Err(Error::unsupported("MO_TS requires a persistent table"));
            };
            let ids = schema
                .database_id
                .zip(schema.id)
                .ok_or_else(|| storage("missing historical table identity"))?;
            if let Some(principal) = &session.principal {
                roles::authorize_snapshot_select(
                    &permission,
                    principal,
                    &name,
                    ids,
                    session.secondary_roles,
                    &session.cancel,
                )?;
            }
            if permission.snapshot_privilege_scope(&name, ids.0, ids.1)? != name {
                return Err(roles::denied());
            }
            if rules
                .as_ref()
                .is_some_and(|rules| rules.contains_key(&name))
            {
                return Err(Error::unsupported(
                    "MO_TS on a source with an active relation rule is not implemented",
                ));
            }
            *version = None;
        }
    }
    // No subquery source or sequence owner can bypass authorization of leaves.
    context.subqueries = None;
    crate::execute::route::Route::select_general_for_caller(
        &query,
        &historical,
        None,
        context,
        &session.cancel,
        prepare,
        None,
        column_sink,
    )
    .map(|(reply, _)| reply)
}
