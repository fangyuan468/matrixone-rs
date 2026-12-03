//! Authorize each named snapshot source before ordinary SELECT execution.
use super::query_result::HistoricalSource;
use super::{Session, Transaction, roles};
use crate::kv::ReadableDatabase;
use crate::schema::{SNAPSHOT_RELATION_PREFIX, ident, table_name};
use crate::snapshots::{INTERNAL_TENANT, v2};
use crate::storage::{SnapshotRelation, SnapshotRows, View};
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
            let Some(source) =
                v2::lookup_relation(self.data, self.session.tenant, snapshot, original)?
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
            let rows = match source.storage {
                v2::RelationStorage::LegacyCopy { relation } => SnapshotRows::Copy {
                    tenant: INTERNAL_TENANT,
                    name: relation,
                },
                v2::RelationStorage::Column { .. } => SnapshotRows::Column {
                    tenant: source.tenant,
                    table: source.table_id,
                    snapshot: source.snapshot_id,
                    staged: v2::staged_in_view(self.data, snapshot, source.snapshot_id)?,
                },
            };
            self.sources.insert(
                key,
                SnapshotRelation {
                    schema: source.schema,
                    source: rows,
                },
            );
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
