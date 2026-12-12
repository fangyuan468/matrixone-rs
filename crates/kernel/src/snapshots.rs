//! Durable relation snapshots in an internal namespace outside account catalogs.
use crate::branch_metadata::{BRANCHES, Branch};
use crate::context::EvalContext;
use crate::kv::{ReadableTable, TableDefinition, WriteTransaction};
use crate::sequences::Sequences;
use crate::sql::{Command, SnapshotTarget};
use crate::storage::{CATALOG, DATABASES, FORMAT, ROWS, TENANTS, View, tenant_key};
use crate::types::{
    Cell, Column, Error, Kind, Reply, Result, ResultColumnMetadata, check_cancel, storage,
};
use serde::{Deserialize, Serialize};
use sqlparser::ast::{Expr, Ident, ObjectName, Query, SetExpr, TableFactor, TableVersion, Value};
use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::sync::atomic::AtomicBool;

#[cfg(test)]
thread_local! {
    pub(crate) static CANCEL_RESTORE_AFTER_STAGE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

#[path = "snapshots/v2.rs"]
pub(crate) mod v2;

#[path = "snapshots/restore_scopes.rs"]
mod restore_scopes;

const SNAPSHOTS: TableDefinition<&str, &[u8]> = TableDefinition::new("snapshots_v1");
const RESTORED_TABLES: TableDefinition<&str, u64> =
    TableDefinition::new("snapshot_restored_tables_v2");
const RESTORED_DATABASES: TableDefinition<&str, &[u8]> =
    TableDefinition::new("snapshot_restored_databases_v2");
const LAST_ID: &str = "last_snapshot_id";
pub(crate) const BRANCH_FORMAT_VERSION: u64 = 81;
pub(crate) const SNAPSHOT_BRANCH_FORMAT_VERSION: u64 = 83;
pub(crate) const INTERNAL_TENANT: u64 = u64::MAX;

// Creation semantics follow MatrixOne f964de9bf3494da9afed7e001f0b44ba23b6f8eb,
// pkg/frontend/{data_branch.go,clone.go,data_branch_snapshot.go} (Apache-2.0).

fn branch_database(child: u64) -> String {
    format!("__mors_b{child:x}")
}

pub(crate) fn initialize_branches(tx: &WriteTransaction) -> Result<()> {
    tx.open_table(BRANCHES).map_err(storage)?;
    Ok(())
}

// Before v83 every edge was created from the current table in the same
// single-writer transaction as its child. Persist that legacy ordering once,
// so an absent order in a v83 record is never mistaken for a legacy edge.
fn upgrade_branch_orders(tx: &WriteTransaction, version: u64) -> Result<()> {
    if version >= SNAPSHOT_BRANCH_FORMAT_VERSION {
        return Ok(());
    }
    let branches = tx.open_table(BRANCHES).map_err(storage)?;
    let mut legacy = Vec::new();
    for entry in branches.iter().map_err(storage)? {
        let (key, value) = entry.map_err(storage)?;
        let mut branch: Branch = serde_json::from_slice(value.value()).map_err(storage)?;
        if branch.clone_order.is_some() || branch.child != key.value() {
            return Err(storage("invalid legacy data branch metadata"));
        }
        branch.clone_order = Some(branch.child);
        legacy.push((branch.child, serde_json::to_vec(&branch).map_err(storage)?));
    }
    std::mem::drop(branches);
    let mut branches = tx.open_table(BRANCHES).map_err(storage)?;
    for (child, bytes) in legacy {
        branches.insert(child, bytes.as_slice()).map_err(storage)?;
    }
    Ok(())
}

pub(crate) fn validate_branches(tx: &WriteTransaction, version: u64) -> Result<()> {
    let present = tx
        .list_tables()
        .map_err(storage)?
        .any(|table| table.name() == BRANCHES.name());
    if present != (version >= BRANCH_FORMAT_VERSION) {
        return Err(storage("missing or unexpected data branch metadata"));
    }
    if !present {
        return Ok(());
    }
    let branches = tx.open_table(BRANCHES).map_err(storage)?;
    let databases = tx.open_table(DATABASES).map_err(storage)?;
    let catalog = tx.open_table(CATALOG).map_err(storage)?;
    let mut protection_ids = HashSet::new();
    for entry in branches.iter().map_err(storage)? {
        let (key, value) = entry.map_err(storage)?;
        let branch: Branch = serde_json::from_slice(value.value()).map_err(storage)?;
        let database = branch_database(branch.child);
        if branch.tenant == INTERNAL_TENANT
            || branch.parent <= 100
            || branch.parent >= branch.child
            || branch.child != key.value()
            || branch.protection_id <= branch.child
            || (version >= SNAPSHOT_BRANCH_FORMAT_VERSION && branch.clone_order.is_none())
            || branch.clone_order.is_some_and(|order| {
                version < SNAPSHOT_BRANCH_FORMAT_VERSION
                    || order <= branch.parent
                    || order > branch.child
            })
            || !protection_ids.insert(branch.protection_id)
            || crate::timestamp::primary(&branch.created_time).is_err()
            || databases
                .get(tenant_key(INTERNAL_TENANT, &database).as_str())
                .map_err(storage)?
                .map(|v| v.value())
                != Some(1)
        {
            return Err(storage("invalid data branch metadata"));
        }
        let relation = tenant_key(INTERNAL_TENANT, &format!("{database}.base"));
        let schema = catalog
            .get(relation.as_str())
            .map_err(storage)?
            .ok_or_else(|| storage("missing data branch protection table"))?;
        let schema: crate::types::Schema =
            serde_json::from_slice(schema.value()).map_err(storage)?;
        if schema.id != Some(branch.protection_id)
            || schema.view
            || schema.primary.is_empty()
            || !schema.foreign_keys.is_empty()
        {
            return Err(storage("invalid data branch protection table"));
        }
    }
    Ok(())
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
enum Scope {
    Account,
    Cluster,
    Database,
    Table,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Database {
    tenant: u64,
    name: String,
    internal: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    source_ids: Option<BTreeMap<String, u64>>,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Record {
    name: String,
    id: u64,
    owner: u64,
    scope: Scope,
    databases: Vec<Database>,
    #[serde(default)]
    created_time: Option<String>,
    #[serde(default)]
    account_name: String,
    #[serde(default)]
    database: Option<String>,
    #[serde(default)]
    table: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    snapshot_order: Option<u64>,
}

fn internal_database(id: u64, ordinal: usize) -> String {
    format!("__mors_s{id:x}d{ordinal:x}")
}

fn decode(bytes: &[u8]) -> Result<Record> {
    serde_json::from_slice(bytes).map_err(storage)
}

pub(crate) fn initialize(tx: &WriteTransaction) -> Result<()> {
    let snapshots = tx.open_table(SNAPSHOTS).map_err(storage)?;
    let databases = tx.open_table(DATABASES).map_err(storage)?;
    let catalog = tx.open_table(CATALOG).map_err(storage)?;
    let version = tx
        .open_table(FORMAT)
        .map_err(storage)?
        .get("version")
        .map_err(storage)?
        .map_or(1, |value| value.value());
    let relation_high_water = tx
        .open_table(FORMAT)
        .map_err(storage)?
        .get("last_relation_id")
        .map_err(storage)?
        .map_or(100, |value| value.value());
    let mut ids = HashSet::new();
    let mut internal_names = HashSet::new();
    let mut high_water = 0;
    let mut v2_catalogs = Vec::new();
    for entry in snapshots.iter().map_err(storage)? {
        let (key, value) = entry.map_err(storage)?;
        if value.value().starts_with(b"MSH2") {
            if !crate::storage::column_catalog::supports_named_snapshots(version) {
                return Err(storage("snapshot V2 requires storage format 88"));
            }
            let view = View::Write(tx, 0, None);
            let catalog =
                v2::load(&view, key.value())?.ok_or_else(|| storage("missing V2 snapshot"))?;
            if !ids.insert(catalog.header.id) || catalog.header.order > relation_high_water {
                return Err(storage("invalid V2 snapshot identity"));
            }
            high_water = high_water.max(catalog.header.id);
            v2_catalogs.push(catalog);
            continue;
        }
        let record = decode(value.value())?;
        let mut source_ids_seen = HashSet::new();
        let modern = record.created_time.is_some()
            || !record.account_name.is_empty()
            || record.database.is_some()
            || record.table.is_some()
            || record.scope == Scope::Table;
        let valid_scope = match &record.scope {
            Scope::Account => {
                record.database.is_none()
                    && record.table.is_none()
                    && (record.owner == 0 || !record.account_name.is_empty())
            }
            Scope::Cluster => {
                record.database.is_none()
                    && record.table.is_none()
                    && record.account_name.is_empty()
            }
            Scope::Database => false, // Database records are V2 only.
            Scope::Table => {
                !record.account_name.is_empty()
                    && record.databases.len() == 1
                    && record.database.as_deref() == Some(record.databases[0].name.as_str())
                    && record.table.as_ref().is_some_and(|table| {
                        crate::schema::ident(table).ok().as_deref() == Some(table.as_str())
                    })
            }
        };
        if record.name != key.value()
            || crate::schema::ident(&record.name)? != record.name
            || record.id == 0
            || (record.scope == Scope::Cluster && record.owner != 0)
            || !ids.insert(record.id)
            || (modern && version < 78)
            || ((record.owner != 0
                || (record.scope != Scope::Cluster
                    && !record.account_name.is_empty()
                    && record.account_name != "sys"))
                && version < 79)
            || record
                .created_time
                .as_ref()
                .is_some_and(|time| crate::timestamp::primary(time).is_err())
            || !valid_scope
            || record.snapshot_order.is_some_and(|order| {
                version < SNAPSHOT_BRANCH_FORMAT_VERSION
                    || order <= 100
                    || order > relation_high_water
            })
            || record
                .databases
                .iter()
                .any(|database| database.source_ids.is_some() != record.snapshot_order.is_some())
        {
            return Err(storage("invalid snapshot metadata"));
        }
        high_water = high_water.max(record.id);
        for (ordinal, database) in record.databases.iter().enumerate() {
            if database.tenant == INTERNAL_TENANT
                || crate::schema::ident(&database.name)? != database.name
                || database.internal != internal_database(record.id, ordinal)
                || !internal_names.insert(database.internal.clone())
                || (matches!(record.scope, Scope::Account | Scope::Table)
                    && database.tenant != record.owner)
                || databases
                    .get(tenant_key(INTERNAL_TENANT, &database.internal).as_str())
                    .map_err(storage)?
                    .map(|marker| marker.value())
                    != Some(1)
            {
                return Err(storage("invalid snapshot database metadata"));
            }
            if let (Some(order), Some(source_ids)) = (record.snapshot_order, &database.source_ids) {
                for (table, id) in source_ids {
                    if crate::schema::ident(table).ok().as_deref() != Some(table.as_str())
                        || *id <= 100
                        || *id >= order
                        || !source_ids_seen.insert(*id)
                    {
                        return Err(storage("invalid snapshot source identity"));
                    }
                    let key =
                        tenant_key(INTERNAL_TENANT, &format!("{}.{}", database.internal, table));
                    let value = catalog
                        .get(key.as_str())
                        .map_err(storage)?
                        .ok_or_else(|| storage("missing snapshot source copy"))?;
                    let schema: crate::types::Schema =
                        serde_json::from_slice(value.value()).map_err(storage)?;
                    if schema.id.is_none_or(|copy_id| copy_id <= order) {
                        return Err(storage("invalid snapshot source copy identity"));
                    }
                }
            }
        }
        if let (Scope::Table, Some(table), [database]) =
            (&record.scope, &record.table, record.databases.as_slice())
            && catalog
                .get(
                    tenant_key(INTERNAL_TENANT, &format!("{}.{}", database.internal, table))
                        .as_str(),
                )
                .map_err(storage)?
                .is_none()
        {
            return Err(storage("missing table snapshot relation"));
        }
    }
    let current = tx
        .open_table(FORMAT)
        .map_err(storage)?
        .get(LAST_ID)
        .map_err(storage)?
        .map_or(0, |value| value.value());
    if current < high_water {
        return Err(storage("snapshot ID high-water mark is too small"));
    }
    if crate::storage::column_catalog::supports_named_snapshots(version) {
        v2::validate_member_keys(tx, &v2_catalogs)?;
        v2::validate_roots(tx, &v2_catalogs)?;
    }
    Ok(())
}

/// A physical identity change would affect historical grants or branch lineage.
pub(crate) fn has_snapshot_or_branch(tx: &WriteTransaction) -> Result<bool> {
    Ok(tx
        .open_table(SNAPSHOTS)
        .map_err(storage)?
        .first()
        .map_err(storage)?
        .is_some()
        || tx
            .open_table(BRANCHES)
            .map_err(storage)?
            .first()
            .map_err(storage)?
            .is_some())
}

fn get(view: &View<'_>, name: &str) -> Result<Option<Record>> {
    match view {
        View::Read(tx, _, _) => tx
            .open_table(SNAPSHOTS)
            .map_err(storage)?
            .get(name)
            .map_err(storage)?
            .map(|value| decode(value.value()))
            .transpose(),
        View::Write(tx, _, _) => tx
            .open_table(SNAPSHOTS)
            .map_err(storage)?
            .get(name)
            .map_err(storage)?
            .map(|value| decode(value.value()))
            .transpose(),
    }
}

fn exists(view: &View<'_>, name: &str) -> Result<bool> {
    match view {
        View::Read(tx, _, _) => Ok(tx
            .open_table(SNAPSHOTS)
            .map_err(storage)?
            .get(name)
            .map_err(storage)?
            .is_some()),
        View::Write(tx, _, _) => Ok(tx
            .open_table(SNAPSHOTS)
            .map_err(storage)?
            .get(name)
            .map_err(storage)?
            .is_some()),
    }
}

fn required(view: &View<'_>, name: &str) -> Result<Record> {
    if exists(view, name)? && v2::load(view, name)?.is_some() {
        return Err(Error::unsupported(
            "V2 snapshot restore and legacy binding are not implemented",
        ));
    }
    get(view, name)?.ok_or_else(|| {
        Error::new(
            20101,
            "HY000",
            format!("internal error: snapshot {name} does not exist"),
        )
    })
}

fn record_account(record: &Record) -> &str {
    if record.scope == Scope::Account && record.account_name.is_empty() {
        "sys"
    } else {
        &record.account_name
    }
}

fn creation_time(context: EvalContext<'_>) -> Result<String> {
    let now = crate::temporal_conversion::utc_timestamp(context.statement_time, 6)?;
    let Cell::Timestamp(value) =
        crate::timestamp::assignment(now, 6, &crate::time_zone::TimeZone::utc())?
    else {
        unreachable!()
    };
    Ok(value)
}

pub(crate) fn show(view: &View<'_>, context: EvalContext<'_>, prepare: bool) -> Result<Reply> {
    authorize(context)?;
    let mut records = Vec::new();
    match view {
        View::Read(tx, _, _) => {
            for entry in tx
                .open_table(SNAPSHOTS)
                .map_err(storage)?
                .iter()
                .map_err(storage)?
            {
                check_cancel(context.cancel)?;
                let (key, value) = entry.map_err(storage)?;
                records.push(if value.value().starts_with(b"MSH2") {
                    v2::show_record(
                        v2::load(view, key.value())?
                            .ok_or_else(|| storage("missing V2 snapshot"))?,
                    )
                } else {
                    decode(value.value())?
                });
            }
        }
        View::Write(tx, _, _) => {
            for entry in tx
                .open_table(SNAPSHOTS)
                .map_err(storage)?
                .iter()
                .map_err(storage)?
            {
                check_cancel(context.cancel)?;
                let (key, value) = entry.map_err(storage)?;
                records.push(if value.value().starts_with(b"MSH2") {
                    v2::show_record(
                        v2::load(view, key.value())?
                            .ok_or_else(|| storage("missing V2 snapshot"))?,
                    )
                } else {
                    decode(value.value())?
                });
            }
        }
    }
    records.retain(|record| {
        context.tenant == 0 || record.scope != Scope::Cluster && record.owner == context.tenant
    });
    records.sort_by(|left, right| {
        right
            .created_time
            .cmp(&left.created_time)
            .then_with(|| right.id.cmp(&left.id))
    });
    let mut rows = Vec::new();
    if !prepare {
        for record in records {
            check_cancel(context.cancel)?;
            let account_name = record_account(&record).to_owned();
            rows.push(vec![
                Cell::Text(record.name),
                record.created_time.map_or(Cell::Null, Cell::Text),
                Cell::Text(
                    match record.scope {
                        Scope::Account => "account",
                        Scope::Cluster => "cluster",
                        Scope::Database => "database",
                        Scope::Table => "table",
                    }
                    .into(),
                ),
                Cell::Text(account_name),
                Cell::Text(record.database.unwrap_or_default()),
                Cell::Text(record.table.unwrap_or_default()),
            ]);
        }
    }
    Ok(Reply {
        columns: [
            "SNAPSHOT_NAME",
            "TIMESTAMP",
            "SNAPSHOT_LEVEL",
            "ACCOUNT_NAME",
            "DATABASE_NAME",
            "TABLE_NAME",
        ]
        .into_iter()
        .map(|name| Column::new(name.into(), &Kind::Varchar(65535)))
        .collect(),
        rows,
        ..Default::default()
    })
}

/// Return the original qualified relation and folded snapshot name for the
/// single-source shape admitted by the SQL compiler.
pub(crate) fn source(query: &Query, database: &str) -> Result<Option<(String, String)>> {
    let SetExpr::Select(select) = query.body.as_ref() else {
        return Ok(None);
    };
    let [table] = select.from.as_slice() else {
        return Ok(None);
    };
    let TableFactor::Table {
        name,
        version: Some(TableVersion::ForSystemTimeAsOf(snapshot)),
        ..
    } = &table.relation
    else {
        return Ok(None);
    };
    let snapshot = match snapshot {
        Expr::Value(Value::SingleQuotedString(name) | Value::DoubleQuotedString(name)) => {
            crate::schema::ident(name)?
        }
        Expr::Identifier(name) => crate::schema::ident(&name.value)?,
        _ => {
            return Err(Error::unsupported("snapshot name must be a string literal"));
        }
    };
    Ok(Some((crate::schema::table_name(name, database)?, snapshot)))
}

/// Clear the version for original-relation authorization, or replace both the
/// relation and version with the authorized internal copy for execution.
pub(crate) fn rewrite(query: &Query, internal: Option<&str>) -> Result<Query> {
    let mut query = query.clone();
    let SetExpr::Select(select) = query.body.as_mut() else {
        return Err(storage("invalid snapshot query"));
    };
    let [table] = select.from.as_mut_slice() else {
        return Err(storage("invalid snapshot query source"));
    };
    let TableFactor::Table {
        name,
        version: version @ Some(_),
        ..
    } = &mut table.relation
    else {
        return Err(storage("invalid snapshot table factor"));
    };
    if let Some(internal) = internal {
        let (database, table) = internal
            .split_once('.')
            .ok_or_else(|| storage("invalid internal snapshot relation"))?;
        *name = ObjectName(vec![Ident::new(database), Ident::new(table)]);
    }
    *version = None;
    Ok(query)
}

pub(crate) fn bind(view: &View<'_>, tenant: u64, relation: &str, snapshot: &str) -> Result<String> {
    let record = required(view, snapshot)?;
    if record.scope != Scope::Cluster && record.owner != tenant && tenant != 0 {
        return Err(Error::new(
            20101,
            "HY000",
            "snapshot is not visible to this account",
        ));
    }
    let (database_name, table) = relation
        .split_once('.')
        .ok_or_else(|| storage("invalid qualified snapshot relation"))?;
    if record.table.as_deref().is_some_and(|saved| saved != table) {
        return Err(Error::new(
            1146,
            "42S02",
            format!("no such table {relation}"),
        ));
    }
    let database = record
        .databases
        .iter()
        .find(|database| {
            database.tenant
                == if record.scope == Scope::Cluster {
                    tenant
                } else {
                    record.owner
                }
                && database.name == database_name
        })
        .ok_or_else(|| Error::new(1049, "42000", format!("unknown database {database_name}")))?;
    let internal = format!("{}.{}", database.internal, table);
    let snapshot_view = view.with_tenant(INTERNAL_TENANT);
    snapshot_view.schema(&internal).map_err(|error| {
        if error.code == 1146 {
            Error::new(1146, "42S02", format!("no such table {relation}"))
        } else {
            error
        }
    })?;
    Ok(internal)
}

fn bind_branch_snapshot(
    view: &View<'_>,
    tenant: u64,
    relation: &str,
    snapshot: &str,
) -> Result<(String, u64, u64)> {
    let internal = bind(view, tenant, relation, snapshot)?;
    let record = required(view, snapshot)?;
    // bind permits sys to inspect another account's snapshot for ordinary
    // SELECT; branch lineage must never mix identities from different tenants.
    if record.scope != Scope::Cluster && record.owner != tenant {
        return Err(Error::unsupported(
            "cross-account snapshot branches are not implemented",
        ));
    }
    let (database, table) = relation
        .split_once('.')
        .ok_or_else(|| storage("invalid qualified snapshot relation"))?;
    let id = record
        .databases
        .iter()
        .find(|entry| entry.tenant == tenant && entry.name == database)
        .and_then(|entry| entry.source_ids.as_ref())
        .and_then(|ids| ids.get(table))
        .copied()
        .ok_or_else(|| Error::unsupported("snapshot has no reliable source identity"))?;
    let order = record
        .snapshot_order
        .ok_or_else(|| Error::unsupported("snapshot has no reliable source order"))?;
    Ok((internal, id, order))
}

fn next_id(tx: &WriteTransaction) -> Result<u64> {
    let mut format = tx.open_table(FORMAT).map_err(storage)?;
    let id = format
        .get(LAST_ID)
        .map_err(storage)?
        .map_or(0, |value| value.value())
        .checked_add(1)
        .ok_or_else(|| Error::resource("snapshot IDs exhausted"))?;
    format.insert(LAST_ID, id).map_err(storage)?;
    Ok(id)
}

fn source_tenants(tx: &WriteTransaction, scope: Scope, owner: u64) -> Result<Vec<u64>> {
    if scope != Scope::Cluster {
        return Ok(vec![owner]);
    }
    let mut tenants = vec![0];
    for entry in tx
        .open_table(TENANTS)
        .map_err(storage)?
        .iter()
        .map_err(storage)?
    {
        let (tenant, marker) = entry.map_err(storage)?;
        if marker.value() != 1 {
            return Err(storage("invalid tenant namespace marker"));
        }
        tenants.push(tenant.value());
    }
    Ok(tenants)
}

fn source_databases(view: &View<'_>, tenant: u64) -> Result<Vec<String>> {
    let mut databases = Vec::new();
    for database in view.databases()? {
        if view.virtual_system_database(&database)? {
            continue;
        }
        if view.subscription(tenant, &database)?.is_some() {
            return Err(Error::unsupported(
                "snapshots of subscribed databases are not implemented",
            ));
        }
        databases.push(database);
    }
    Ok(databases)
}

#[allow(clippy::too_many_arguments)]
fn clone_table(
    source_view: &View<'_>,
    source: &str,
    target_view: &View<'_>,
    target: &str,
    tx: &WriteTransaction,
    sequences: &Sequences,
    cancel: &AtomicBool,
    owner: Option<u64>,
    initialize_format: fn(&WriteTransaction, crate::storage::FormatFeature) -> Result<()>,
) -> Result<()> {
    clone_table_with_starts(
        source_view,
        source,
        target_view,
        target,
        tx,
        sequences,
        cancel,
        owner,
        initialize_format,
        None,
    )
}

#[allow(clippy::too_many_arguments)]
fn clone_table_with_starts(
    source_view: &View<'_>,
    source: &str,
    target_view: &View<'_>,
    target: &str,
    tx: &WriteTransaction,
    sequences: &Sequences,
    cancel: &AtomicBool,
    owner: Option<u64>,
    initialize_format: fn(&WriteTransaction, crate::storage::FormatFeature) -> Result<()>,
    frozen_starts: Option<&BTreeMap<usize, u64>>,
) -> Result<()> {
    check_cancel(cancel)?;
    let source_schema = source_view.schema(source)?;
    if source_schema.view || !source_schema.foreign_keys.is_empty() {
        return Err(Error::unsupported(
            "snapshots containing stored views or foreign keys are not implemented",
        ));
    }
    let created_time = source_schema.created_time.clone();
    let starts = match frozen_starts {
        Some(starts) => starts.iter().map(|(&k, &v)| (k, v)).collect(),
        None => sequences.clone_starts(&source_schema)?,
    };
    let mut target_schema = crate::schema::create_like_schema(source_schema.clone(), source)?;
    target_schema.created_time = created_time;
    if target_schema
        .fields
        .iter()
        .any(|field| field.auto_increment)
    {
        if frozen_starts.is_some() {
            sequences.create_with_starts(tx, &mut target_schema, 1, Some(&starts))?;
        } else {
            sequences.create_cloned(tx, &mut target_schema, 1, &starts)?;
        }
    }
    let target_database = target
        .split_once('.')
        .map(|(database, _)| database)
        .ok_or_else(|| storage("invalid clone target relation"))?;
    crate::object_ids::initialize_schema(
        tx,
        &target_view.key(target_database),
        &mut target_schema,
    )?;
    let target_key = target_view.key(target);
    if tx
        .open_table(CATALOG)
        .map_err(storage)?
        .get(target_key.as_str())
        .map_err(storage)?
        .is_some()
    {
        return Err(storage("snapshot clone target already exists"));
    }
    let data = serde_json::to_vec(&target_schema).map_err(storage)?;
    tx.open_table(CATALOG)
        .map_err(storage)?
        .insert(target_key.as_str(), data.as_slice())
        .map_err(storage)?;
    crate::storage::clone_rows(source_view, source, tx, target_view, target, cancel)?;
    crate::indexes::clone(
        (source_view, source, &source_schema),
        tx,
        target_view,
        target,
        &target_schema,
        cancel,
    )?;
    crate::ivfflat::clone(
        (source_view, source, &source_schema),
        tx,
        target_view,
        target,
        &target_schema,
        cancel,
    )?;
    if owner.is_some() {
        crate::ownership::record(tx, target_view.tenant(), target, owner, initialize_format)?;
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn create_branch(
    tx: &WriteTransaction,
    view: &View<'_>,
    context: EvalContext<'_>,
    target: String,
    source: crate::sql::BranchRelation,
    sequences: &Sequences,
    creator: &crate::views::Creator,
    initialize_format: fn(&WriteTransaction, crate::storage::FormatFeature) -> Result<()>,
    cancel: &AtomicBool,
) -> Result<Reply> {
    let database = context.database;
    let source_name = format!("{database}.{}", source.name);
    let target = format!("{database}.{target}");
    if view.virtual_system_database(database)?
        || view.subscription(context.tenant, database)?.is_some()
    {
        return Err(Error::unsupported(
            "data branches of system or subscribed databases are not implemented",
        ));
    }
    view.database_exists(database)?;
    crate::write::protect_system_table(view, &target)?;
    if (source.snapshot.is_none() && view.temporary(&source_name)?.is_some())
        || view.temporary(&target)?.is_some()
    {
        return Err(Error::unsupported(
            "data branches of temporary tables are not implemented",
        ));
    }
    let (source_view, source, parent, snapshot_order) = if let Some(snapshot) = &source.snapshot {
        let (internal, id, order) =
            bind_branch_snapshot(view, context.tenant, &source_name, snapshot)?;
        (view.with_tenant(INTERNAL_TENANT), internal, id, Some(order))
    } else {
        let id = view
            .schema(&source_name)?
            .id
            .ok_or_else(|| storage("source table has no identity"))?;
        (view.with_tenant(context.tenant), source_name, id, None)
    };
    let source_schema = source_view.schema(&source)?;
    if source_schema.view
        || source_schema.primary.is_empty()
        || !source_schema.foreign_keys.is_empty()
    {
        return Err(Error::unsupported(
            "data branch requires a persistent primary-key table without foreign keys",
        ));
    }
    if tx
        .open_table(CATALOG)
        .map_err(storage)?
        .get(view.key(&target).as_str())
        .map_err(storage)?
        .is_some()
    {
        return Err(Error::new(
            1050,
            "42S01",
            "data branch target already exists",
        ));
    }
    let created_time = creation_time(context)?;
    initialize_format(tx, crate::storage::FormatFeature::BranchMetadata)?;
    {
        let format = tx.open_table(FORMAT).map_err(storage)?;
        let version = format
            .get("version")
            .map_err(storage)?
            .map_or(1, |v| v.value());
        std::mem::drop(format);
        upgrade_branch_orders(tx, version)?;
        let mut format = tx.open_table(FORMAT).map_err(storage)?;
        format
            .insert("version", version.max(SNAPSHOT_BRANCH_FORMAT_VERSION))
            .map_err(storage)?;
    }
    let clone_order = match snapshot_order {
        Some(order) => order,
        None => crate::object_ids::reserve_snapshot_order(tx)?,
    };
    clone_table(
        &source_view,
        &source,
        view,
        &target,
        tx,
        sequences,
        cancel,
        creator.role,
        initialize_format,
    )?;
    #[cfg(test)]
    crate::ownership::checkpoint("branch_after_target")?;
    let child = view
        .schema(&target)?
        .id
        .ok_or_else(|| storage("branch table has no identity"))?;
    let database = branch_database(child);
    crate::object_ids::create_database(tx, &tenant_key(INTERNAL_TENANT, &database))?;
    let protection = format!("{database}.base");
    let internal = View::Write(tx, INTERNAL_TENANT, None);
    clone_table(
        &source_view,
        &source,
        &internal,
        &protection,
        tx,
        sequences,
        cancel,
        None,
        |_, _| Ok(()),
    )?;
    #[cfg(test)]
    crate::ownership::checkpoint("branch_after_protection")?;
    let protection_id = internal
        .schema(&protection)?
        .id
        .ok_or_else(|| storage("branch protection has no identity"))?;
    let record = Branch {
        tenant: context.tenant,
        parent,
        child,
        created_time,
        protection_id,
        clone_order: Some(clone_order),
    };
    let bytes = serde_json::to_vec(&record).map_err(storage)?;
    tx.open_table(BRANCHES)
        .map_err(storage)?
        .insert(child, bytes.as_slice())
        .map_err(storage)?;
    #[cfg(test)]
    crate::ownership::checkpoint("branch_after_metadata")?;
    Ok(Reply::default())
}

// Compare branch rows by the same primary-key encoding used for writes. All
// inputs are read through one transaction view; no clone-time is inferred from
// the wall-clock label stored in the branch metadata.
type BranchRows = BTreeMap<String, crate::types::Row>;

struct BranchComparison {
    schema: crate::types::Schema,
    source: BranchRows,
    target: BranchRows,
    base: Option<BranchRows>,
}

// MO's frontend constructs these result columns directly without plan widths.
fn branch_result_column(name: String, kind: &Kind) -> Column {
    let mut column = Column::new(name, kind);
    column.metadata = Some(ResultColumnMetadata::Direct);
    if kind.is_integer() || matches!(kind, Kind::Varchar(_) | Kind::Char(_)) {
        column.length = Some(0);
    }
    column
}

fn branch_result_text(name: String) -> Column {
    let mut column = branch_result_column(name, &Kind::Varchar(65535));
    column.metadata = Some(ResultColumnMetadata::DirectText);
    column
}

fn branch_compatible(a: &crate::types::Schema, b: &crate::types::Schema) -> Result<bool> {
    let normalize_indexes = |schema: &crate::types::Schema| {
        let mut indexes = schema.indexes.clone();
        for index in &mut indexes {
            index.id = None;
            index.ivfflat_catalog_ids = None;
        }
        serde_json::to_vec(&indexes).map_err(storage)
    };
    Ok(a.primary == b.primary
        && serde_json::to_vec(&a.fields).map_err(storage)?
            == serde_json::to_vec(&b.fields).map_err(storage)?
        && normalize_indexes(a)? == normalize_indexes(b)?)
}

fn branch_rows(
    view: &View<'_>,
    name: &str,
    schema: &crate::types::Schema,
    column_bytes: &mut usize,
    cancel: &AtomicBool,
) -> Result<BranchRows> {
    let mut result = BTreeMap::new();
    let mut occurrences = BTreeMap::<String, usize>::new();
    let materializing_column_rows = view.column_table(name)?.is_some();
    let mut collect = |row: crate::types::Row| -> Result<bool> {
        let key = if schema.primary.is_empty() {
            // An occurrence number preserves multiset cardinality. It is only
            // used for no-LCA read-only comparison, never as a row identity.
            let value = serde_json::to_string(&row).map_err(storage)?;
            let count = occurrences.entry(value.clone()).or_default();
            let key = format!("{value}#{count}");
            *count += 1;
            key
        } else {
            crate::storage::primary_row_key("", schema, &row)?
        };
        if materializing_column_rows {
            *column_bytes = column_bytes
                .saturating_add(crate::join::row_size(&row))
                .saturating_add(64)
                .saturating_add(key.len().saturating_mul(if schema.primary.is_empty() {
                    2
                } else {
                    1
                }));
            if *column_bytes > crate::types::MAX_SCAN || result.len() >= 100_000 {
                return Err(Error::resource("data branch scan budget exceeded"));
            }
        }
        if result.insert(key, row).is_some() {
            return Err(storage("duplicate branch primary key"));
        }
        Ok(true)
    };
    if materializing_column_rows {
        view.scan_rows_values(
            name,
            cancel,
            crate::storage::RowScan::default(),
            None,
            &mut collect,
        )?;
    } else {
        for (_, row) in view.rows(name, cancel, None)? {
            collect(row)?;
        }
    }
    Ok(result)
}

fn compare_branches(
    view: &View<'_>,
    context: EvalContext<'_>,
    source: &crate::sql::BranchRelation,
    target: &crate::sql::BranchRelation,
    allow_unrelated_no_pk: bool,
    cancel: &AtomicBool,
) -> Result<BranchComparison> {
    let source_name = source.qualified_name(context.database)?;
    let target_name = target.qualified_name(context.database)?;
    for (relation, name) in [(source, &source_name), (target, &target_name)] {
        let (database, _) = name.split_once('.').expect("qualified branch relation");
        if (relation.snapshot.is_none() && view.temporary(name)?.is_some())
            || view.virtual_system_database(database)?
            || view.subscription(context.tenant, database)?.is_some()
        {
            return Err(Error::unsupported(
                "data branch requires ordinary persistent tables",
            ));
        }
    }
    let resolve = |relation: &crate::sql::BranchRelation, name: &str| -> Result<_> {
        if let Some(snapshot) = &relation.snapshot {
            let (name, id, order) = bind_branch_snapshot(view, context.tenant, name, snapshot)?;
            Ok((view.with_tenant(INTERNAL_TENANT), name, id, Some(order)))
        } else {
            let id = view
                .schema(name)?
                .id
                .ok_or_else(|| storage("table has no identity"))?;
            Ok((view.with_tenant(context.tenant), name.to_owned(), id, None))
        }
    };
    let (source_view, source_name, source_id, source_order) = resolve(source, &source_name)?;
    let (target_view, target_name, target_id, target_order) = resolve(target, &target_name)?;
    let src = source_view.schema(&source_name)?;
    let dst = target_view.schema(&target_name)?;
    if src.view
        || dst.view
        || (src.primary.is_empty()
            && (!allow_unrelated_no_pk
                || src
                    .fields
                    .iter()
                    .any(|f| !f.kind.is_integer() && !matches!(f.kind, Kind::Varchar(_)))))
        || !branch_compatible(&src, &dst)?
        || [&src, &dst].iter().any(|s| {
            s.fields.iter().any(|f| {
                f.auto_increment
                    || matches!(f.kind, Kind::Json | Kind::Vector(_) | Kind::Vector64(_))
            }) || s.indexes.iter().any(|i| !i.is_regular())
                || !s.foreign_keys.is_empty()
        })
    {
        return Err(Error::unsupported(
            "data branch requires equivalent supported primary-key tables",
        ));
    }

    let parent_edge = |child: u64| -> Result<Option<Branch>> {
        if view.format_version()? < BRANCH_FORMAT_VERSION {
            return Ok(None);
        }
        macro_rules! lookup {
            ($tx:expr) => {{
                let table = $tx.open_table(BRANCHES).map_err(storage)?;
                let value = table.get(child).map_err(storage)?;
                value
                    .map(|v| serde_json::from_slice(v.value()).map_err(storage))
                    .transpose()?
            }};
        }
        let edge: Option<Branch> = match view {
            View::Read(tx, _, _) => lookup!(tx),
            View::Write(tx, _, _) => lookup!(tx),
        };
        if edge.as_ref().is_some_and(|edge| {
            edge.tenant != context.tenant || edge.child != child || edge.parent >= child
        }) {
            return Err(storage("invalid data branch lineage"));
        }
        Ok(edge)
    };
    let mut source_ancestors = BTreeMap::new();
    let mut source_edges = Vec::new();
    let mut id = source_id;
    loop {
        check_cancel(cancel)?;
        source_ancestors.insert(id, source_edges.len());
        let Some(edge) = parent_edge(id)? else { break };
        id = edge.parent;
        source_edges.push(edge);
        if source_edges.len() > crate::types::MAX_SCAN / 64 {
            return Err(Error::resource("data branch lineage exceeds budget"));
        }
    }
    let mut target_edges = Vec::new();
    id = target_id;
    let source_depth = loop {
        check_cancel(cancel)?;
        if let Some(depth) = source_ancestors.get(&id) {
            break Some(*depth);
        }
        let Some(edge) = parent_edge(id)? else {
            break None;
        };
        id = edge.parent;
        target_edges.push(edge);
        if target_edges.len() > crate::types::MAX_SCAN / 64 {
            return Err(Error::resource("data branch lineage exceeds budget"));
        }
    };
    if src.primary.is_empty() && source_depth.is_some() {
        return Err(Error::unsupported(
            "data branch diff without a primary key requires unrelated tables",
        ));
    }
    let mut column_bytes = 0usize;
    let base = if let Some(depth) = source_depth {
        source_edges.truncate(depth);
        let internal = view.with_tenant(INTERNAL_TENANT);
        let mut source_anchor = None;
        let mut target_anchor = None;
        for (side, edge) in source_edges
            .iter()
            .map(|edge| (0, edge))
            .chain(target_edges.iter().map(|edge| (1, edge)))
        {
            let name = format!("{}.base", branch_database(edge.child));
            let schema = internal.schema(&name)?;
            if schema.id != Some(edge.protection_id) {
                return Err(storage("invalid data branch protection table"));
            }
            if !branch_compatible(&src, &schema)? {
                return Err(Error::unsupported("data branch protection schema differs"));
            }
            let rows = branch_rows(&internal, &name, &src, &mut column_bytes, cancel)?;
            if side == 0 && Some(edge.child) == source_edges.last().map(|e| e.child) {
                source_anchor = Some((edge.clone_order.unwrap_or(edge.child), rows));
            } else if side == 1 && Some(edge.child) == target_edges.last().map(|e| e.child) {
                target_anchor = Some((edge.clone_order.unwrap_or(edge.child), rows));
            }
        }
        let mut anchors = Vec::new();
        anchors.extend(source_anchor);
        anchors.extend(target_anchor);
        // An endpoint which is itself the LCA may be an earlier named
        // snapshot than the opposite fork.
        if source_edges.is_empty()
            && let Some(order) = source_order
        {
            anchors.push((
                order,
                branch_rows(&source_view, &source_name, &src, &mut column_bytes, cancel)?,
            ));
        }
        if target_edges.is_empty()
            && let Some(order) = target_order
        {
            anchors.push((
                order,
                branch_rows(&target_view, &target_name, &src, &mut column_bytes, cancel)?,
            ));
        }
        anchors
            .into_iter()
            .min_by_key(|(order, _)| *order)
            .map(|(_, rows)| rows)
    } else {
        None
    };
    Ok(BranchComparison {
        source: branch_rows(&source_view, &source_name, &src, &mut column_bytes, cancel)?,
        target: branch_rows(&target_view, &target_name, &src, &mut column_bytes, cancel)?,
        schema: dst,
        base,
    })
}

pub(crate) fn diff_branch(
    view: &View<'_>,
    context: EvalContext<'_>,
    source: &crate::sql::BranchRelation,
    target: &crate::sql::BranchRelation,
    columns: Option<Vec<String>>,
    output_mode: crate::sql::BranchOutput,
    cancel: &AtomicBool,
) -> Result<Reply> {
    if source.snapshot.is_some() || target.snapshot.is_some() {
        authorize(context)?;
    }
    view.check_tenant()?;
    let comparison = compare_branches(view, context, source, target, true, cancel)?;
    let display = |relation: &crate::sql::BranchRelation| {
        let name = relation.database.as_ref().map_or_else(
            || relation.name.clone(),
            |database| format!("{database}.{}", relation.name),
        );
        match &relation.snapshot {
            Some(snapshot) => format!("{name}{{snapshot = '{snapshot}'}}"),
            None => name,
        }
    };
    let source_display = display(source);
    let target_display = display(target);
    let source = source.name.as_str();
    let target = target.name.as_str();
    let projected = columns
        .map(|names| {
            let mut indices = Vec::new();
            for name in names {
                let index = comparison
                    .schema
                    .fields
                    .iter()
                    .position(|field| field.name.eq_ignore_ascii_case(&name))
                    .ok_or_else(|| {
                        Error::new(
                            20101,
                            "HY000",
                            format!(
                                "invalid input: column \"{name}\" not found in table \"{source}\""
                            ),
                        )
                    })?;
                if !indices.contains(&index) {
                    indices.push(index);
                }
            }
            Ok::<_, Error>(indices)
        })
        .transpose()?;
    let empty = BranchRows::new();
    let base = comparison.base.as_ref().unwrap_or(&empty);
    let keys = base
        .keys()
        .chain(comparison.source.keys())
        .chain(comparison.target.keys())
        .collect::<BTreeSet<_>>();
    check_cancel(cancel)?;
    let mut output = Vec::new();
    let mut counts = [[0i64; 2]; 3];
    let metrics_only = matches!(
        output_mode,
        crate::sql::BranchOutput::Count | crate::sql::BranchOutput::Summary
    );
    for key in keys {
        check_cancel(cancel)?;
        let old = base.get(key);
        let left = comparison.source.get(key);
        let right = comparison.target.get(key);
        if left == right {
            continue;
        }
        for (side, (name, row)) in [(source, left), (target, right)].into_iter().enumerate() {
            if row == old {
                continue;
            }
            let (metric, flag, values) = match (old, row) {
                (None, Some(values)) => (0, "INSERT", values),
                (Some(_), Some(values)) => (2, "UPDATE", values),
                (Some(values), None) => (1, "DELETE", values),
                (None, None) => continue,
            };
            if metrics_only {
                counts[metric][side] += 1;
                continue;
            }
            output.push((name, flag, values));
        }
    }
    match output_mode {
        crate::sql::BranchOutput::Count => {
            return Ok(Reply {
                columns: vec![branch_result_column("COUNT(*)".into(), &Kind::Int)],
                rows: vec![vec![Cell::Int(counts.into_iter().flatten().sum())]],
                ..Default::default()
            });
        }
        crate::sql::BranchOutput::Summary => {
            return Ok(Reply {
                columns: vec![
                    branch_result_text("metric".into()),
                    branch_result_column(source_display, &Kind::Int),
                    branch_result_column(target_display, &Kind::Int),
                ],
                rows: ["INSERTED", "DELETED", "UPDATED"]
                    .into_iter()
                    .zip(counts)
                    .map(|(name, count)| {
                        vec![
                            Cell::Text(name.into()),
                            Cell::Int(count[0]),
                            Cell::Int(count[1]),
                        ]
                    })
                    .collect(),
                ..Default::default()
            });
        }
        _ => (),
    }
    let mut sort_error = None;
    let sort_indices: Vec<usize> = if comparison.schema.primary.is_empty() {
        (0..comparison.schema.fields.len()).collect()
    } else {
        comparison.schema.primary.clone()
    };
    output.sort_by(|(_, _, a), (_, _, b)| {
        for &index in &sort_indices {
            match crate::expr::compare(&a[index], &b[index]) {
                Ok(std::cmp::Ordering::Equal) => (),
                Ok(order) => return order,
                Err(error) => {
                    sort_error = Some(error);
                    return std::cmp::Ordering::Equal;
                }
            }
        }
        std::cmp::Ordering::Equal
    });
    if let Some(error) = sort_error {
        return Err(error);
    }
    if let crate::sql::BranchOutput::Limit(limit) = output_mode {
        output.truncate(limit);
    }
    let mut columns = vec![
        branch_result_text(format!("diff {source} against {target}")),
        branch_result_text("flag".into()),
    ];
    let indices = projected.unwrap_or_else(|| (0..comparison.schema.fields.len()).collect());
    columns.extend(indices.iter().map(|&index| {
        let field = &comparison.schema.fields[index];
        branch_result_column(field.name.clone(), &field.kind)
    }));
    Ok(Reply {
        columns,
        rows: output
            .into_iter()
            .map(|(name, flag, row)| {
                check_cancel(cancel)?;
                let mut result = vec![Cell::Text(name.to_owned()), Cell::Text(flag.to_owned())];
                result.extend(indices.iter().map(|&index| row[index].clone()));
                Ok(result)
            })
            .collect::<Result<_>>()?,
        ..Default::default()
    })
}

fn merge_branch(
    tx: &WriteTransaction,
    view: &View<'_>,
    context: EvalContext<'_>,
    source: String,
    target: String,
    conflict: crate::sql::BranchConflict,
    cancel: &AtomicBool,
) -> Result<Reply> {
    let target_name = format!("{}.{target}", context.database);
    crate::write::protect_system_table(view, &target_name)?;
    if source == target {
        return Err(Error::unsupported(
            "data branch merge requires distinct tables",
        ));
    }
    let comparison = compare_branches(
        view,
        context,
        &crate::sql::BranchRelation {
            database: None,
            name: source.clone(),
            snapshot: None,
        },
        &crate::sql::BranchRelation {
            database: None,
            name: target.clone(),
            snapshot: None,
        },
        false,
        cancel,
    )?;
    let empty = BranchRows::new();
    let base = comparison.base.as_ref().unwrap_or(&empty);
    let keys = base
        .keys()
        .chain(comparison.source.keys())
        .chain(comparison.target.keys())
        .cloned()
        .collect::<BTreeSet<_>>();
    let mut changes = Vec::new();
    let table_key = view.key(&target_name);
    let mut bytes = 0usize;
    for key in keys {
        check_cancel(cancel)?;
        let base_row = base.get(&key);
        let source_row = comparison.source.get(&key);
        let target_row = comparison.target.get(&key);
        if source_row == base_row || source_row == target_row {
            continue;
        }
        if target_row != base_row {
            match conflict {
                crate::sql::BranchConflict::Skip => continue,
                crate::sql::BranchConflict::Accept => (),
                crate::sql::BranchConflict::Fail => {
                    let row = source_row
                        .or(target_row)
                        .or(base_row)
                        .ok_or_else(|| storage("missing conflict row"))?;
                    let values = comparison
                        .schema
                        .primary
                        .iter()
                        .map(|&index| {
                            crate::write::primary_value(
                                &row[index],
                                &comparison.schema.fields[index],
                            )
                        })
                        .collect::<Result<Vec<_>>>()?
                        .join(",");
                    let flag = if base_row.is_some() {
                        "DELETE"
                    } else {
                        "INSERT"
                    };
                    return Err(Error::new(
                        20101,
                        "HY000",
                        format!(
                            "internal error: conflict: {source} {flag} and {target} {flag} on pk({values}) with different values"
                        ),
                    ));
                }
            }
        }
        let row = source_row
            .or(target_row)
            .ok_or_else(|| storage("missing branch delta row"))?;
        let row_key = crate::storage::primary_row_key(&table_key, &comparison.schema, row)?;
        let value = source_row
            .map(|row| serde_json::to_vec(row).map_err(storage))
            .transpose()?;
        bytes = bytes.saturating_add(row_key.len() + value.as_ref().map_or(0, Vec::len));
        if bytes > crate::types::MAX_SCAN {
            return Err(Error::resource("write set exceeds 16 MiB"));
        }
        changes.push((row_key, value));
    }
    crate::write::apply_branch_delta(tx, view, target_name, comparison.schema, changes, cancel)?;
    Ok(Reply::default())
}

#[allow(clippy::too_many_arguments)]
fn create(
    tx: &WriteTransaction,
    view: &View<'_>,
    context: EvalContext<'_>,
    catalog: &CatalogAccess,
    name: String,
    account: String,
    scope: Scope,
    object: Option<(String, String)>,
    if_not_exists: bool,
    sequences: &Sequences,
    creator: &crate::views::Creator,
    initialize_format: fn(&WriteTransaction, crate::storage::FormatFeature) -> Result<()>,
    cancel: &AtomicBool,
) -> Result<Reply> {
    if scope == Scope::Cluster && context.tenant != 0 {
        return Err(Error::new(
            20101,
            "HY000",
            "non-sys account can't create cluster level snapshot",
        ));
    }
    let account = if scope == Scope::Cluster || !account.is_empty() {
        account
    } else {
        (catalog.account_name)(view, context.tenant)?
    };
    let owner = if account.is_empty() || account == "sys" {
        0
    } else {
        (catalog.account_tenant)(view, &account)?.ok_or_else(|| {
            Error::new(
                20101,
                "HY000",
                format!("internal error: account {account} does not exist"),
            )
        })?
    };
    if context.tenant != 0 && owner != context.tenant {
        return Err(Error::new(
            20101,
            "HY000",
            "snapshot is not visible to this account",
        ));
    }
    if exists(view, &name)? {
        return if if_not_exists {
            Ok(Reply::default())
        } else {
            Err(Error::new(20101, "HY000", "snapshot already exists"))
        };
    }

    // Validate the complete source closure before allocating IDs or copying.
    let mut plan = Vec::new();
    if scope == Scope::Table {
        let Some((database, table)) = &object else {
            return Err(storage("missing table snapshot target"));
        };
        let source_view = View::Write(tx, owner, None);
        let _access = source_view.column_access();
        if source_view.virtual_system_database(database)? {
            return Err(Error::unsupported(
                "snapshots of system databases are not implemented",
            ));
        }
        if source_view.subscription(owner, database)?.is_some() {
            return Err(Error::unsupported(
                "snapshots of subscribed databases are not implemented",
            ));
        }
        source_view.database_exists(database)?;
        source_view.schema(&format!("{database}.{table}"))?;
        plan.push((owner, database.clone(), vec![table.clone()]));
    } else {
        if object.is_some() {
            return Err(storage("unexpected table snapshot target"));
        }
        for tenant in source_tenants(tx, scope, owner)? {
            let source_view = View::Write(tx, tenant, None);
            for database in source_databases(&source_view, tenant)? {
                let tables = source_view.tables(&database)?;
                plan.push((tenant, database, tables));
            }
        }
    }
    let mut has_column = false;
    for (tenant, database, tables) in &plan {
        let source_view = View::Write(tx, *tenant, None);
        let _access = source_view.column_access();
        for table in tables {
            let schema = source_view.schema(&format!("{database}.{table}"))?;
            let column = source_view
                .column_table(&format!("{database}.{table}"))?
                .is_some();
            if schema.view && !tx.column_candidate()
                || !schema.foreign_keys.is_empty()
                    && (!column || scope == Scope::Table || database == "default")
            {
                return Err(Error::unsupported(
                    "snapshot requires complete column database dependencies",
                ));
            }
            has_column |= column;
        }
        if scope == Scope::Table && !has_column {
            for table in source_view.tables(database)? {
                has_column |= source_view
                    .column_table(&format!("{database}.{table}"))?
                    .is_some();
            }
        }
    }

    if has_column || tx.column_candidate() {
        let target = match scope {
            Scope::Account => SnapshotTarget::Account(account),
            Scope::Cluster => SnapshotTarget::Cluster,
            Scope::Table => {
                let (database, table) =
                    object.ok_or_else(|| storage("missing table snapshot target"))?;
                SnapshotTarget::Table { database, table }
            }
            Scope::Database => return Err(storage("unexpected database snapshot route")),
        };
        return v2::create(
            tx,
            view,
            context,
            catalog,
            name,
            target,
            if_not_exists,
            sequences,
            creator,
            initialize_format,
            cancel,
        );
    }

    initialize_format(tx, crate::storage::FormatFeature::SnapshotMetadata)?;
    let format = tx.open_table(FORMAT).map_err(storage)?;
    let version = format
        .get("version")
        .map_err(storage)?
        .map_or(1, |value| value.value());
    std::mem::drop(format);
    upgrade_branch_orders(tx, version)?;
    let mut format = tx.open_table(FORMAT).map_err(storage)?;
    format
        .insert("version", version.max(SNAPSHOT_BRANCH_FORMAT_VERSION))
        .map_err(storage)?;
    std::mem::drop(format);
    let snapshot_order = crate::object_ids::reserve_snapshot_order(tx)?;
    let id = next_id(tx)?;
    let mut records = Vec::new();
    for (tenant, database, tables) in plan {
        let source_view = View::Write(tx, tenant, None);
        let ordinal = records.len();
        let internal = internal_database(id, ordinal);
        let id = crate::object_ids::create_database(tx, &tenant_key(INTERNAL_TENANT, &internal))?;
        if let Some(sql) =
            crate::object_ids::database_create_sql(tx, &tenant_key(tenant, &database))?
        {
            crate::object_ids::record_database_sql(tx, id, &sql)?;
        }
        let target_view = View::Write(tx, INTERNAL_TENANT, None);
        let mut source_ids = BTreeMap::new();
        for table in tables {
            let id = source_view
                .schema(&format!("{database}.{table}"))?
                .id
                .ok_or_else(|| storage("snapshot source table has no identity"))?;
            source_ids.insert(table.clone(), id);
            clone_table(
                &source_view,
                &format!("{database}.{table}"),
                &target_view,
                &format!("{internal}.{table}"),
                tx,
                sequences,
                cancel,
                None,
                |_, _| Ok(()),
            )?;
        }
        records.push(Database {
            tenant,
            name: database,
            internal,
            source_ids: Some(source_ids),
        });
    }
    let record = Record {
        name: name.clone(),
        id,
        owner,
        scope,
        databases: records,
        created_time: Some(creation_time(context)?),
        account_name: if scope == Scope::Cluster {
            String::new()
        } else {
            account
        },
        database: object.as_ref().map(|(database, _)| database.clone()),
        table: object.map(|(_, table)| table),
        snapshot_order: Some(snapshot_order),
    };
    let data = serde_json::to_vec(&record).map_err(storage)?;
    tx.open_table(SNAPSHOTS)
        .map_err(storage)?
        .insert(name.as_str(), data.as_slice())
        .map_err(storage)?;
    Ok(Reply::default())
}

fn drop(
    tx: &WriteTransaction,
    view: &View<'_>,
    context: EvalContext<'_>,
    name: String,
    if_exists: bool,
    cancel: &AtomicBool,
) -> Result<Reply> {
    if exists(view, &name)? && v2::drop_catalog(tx, view, context, &name, cancel)? {
        return Ok(Reply::default());
    }
    let Some(record) = get(view, &name)? else {
        return if if_exists {
            Ok(Reply::default())
        } else {
            Err(Error::new(
                20101,
                "HY000",
                format!("internal error: snapshot {name} does not exist"),
            ))
        };
    };
    authorize_record(&record, context)?;
    for database in record.databases {
        let start = tenant_key(INTERNAL_TENANT, &format!("{}.", database.internal));
        let end = tenant_key(INTERNAL_TENANT, &format!("{}/", database.internal));
        tx.open_table(ROWS)
            .map_err(storage)?
            .retain_in(start.as_str()..end.as_str(), |_, _| false)
            .map_err(storage)?;
        crate::indexes::cleanup_range(tx, &start, &end)?;
        tx.open_table(CATALOG)
            .map_err(storage)?
            .retain_in(start.as_str()..end.as_str(), |_, _| false)
            .map_err(storage)?;
        let key = tenant_key(INTERNAL_TENANT, &database.internal);
        tx.open_table(DATABASES)
            .map_err(storage)?
            .remove(key.as_str())
            .map_err(storage)?;
        crate::object_ids::remove_database(tx, &key)?;
    }
    tx.open_table(SNAPSHOTS)
        .map_err(storage)?
        .remove(name.as_str())
        .map_err(storage)?;
    Ok(Reply::default())
}

#[allow(clippy::too_many_arguments)]
fn restore_database_copy(
    tx: &WriteTransaction,
    context: EvalContext<'_>,
    database: &str,
    saved: &str,
    sequences: &Sequences,
    creator: &crate::views::Creator,
    initialize_format: fn(&WriteTransaction, crate::storage::FormatFeature) -> Result<()>,
    cancel: &AtomicBool,
) -> Result<bool> {
    let target = View::Write(tx, context.tenant, None);
    let existed = match target.database_exists(database) {
        Ok(()) => {
            crate::write::execute(
                (Command::DropDatabase(database.to_owned(), false), None),
                (tx, &target),
                context,
                cancel,
                sequences,
                creator,
                initialize_format,
            )?;
            true
        }
        Err(error) if error.code == 1049 => false,
        Err(error) => return Err(error),
    };
    crate::write::execute(
        (
            Command::CreateDatabase(
                database.to_owned(),
                false,
                crate::object_ids::database_create_sql(tx, &tenant_key(INTERNAL_TENANT, saved))?,
            ),
            None,
        ),
        (tx, &target),
        context,
        cancel,
        sequences,
        creator,
        initialize_format,
    )?;
    let saved_view = View::Write(tx, INTERNAL_TENANT, None);
    for table in saved_view.tables(saved)? {
        clone_table(
            &saved_view,
            &format!("{saved}.{table}"),
            &target,
            &format!("{database}.{table}"),
            tx,
            sequences,
            cancel,
            creator.role,
            initialize_format,
        )?;
    }
    Ok(existed)
}

fn authorize_record(record: &Record, context: EvalContext<'_>) -> Result<()> {
    authorize_scope(record.scope, record.owner, context)
}

fn authorize_scope(scope: Scope, owner: u64, context: EvalContext<'_>) -> Result<()> {
    if scope == Scope::Cluster && context.tenant != 0
        || scope != Scope::Cluster && owner != context.tenant && context.tenant != 0
    {
        return Err(Error::new(
            20101,
            "HY000",
            "snapshot is not visible to this account",
        ));
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn restore_database(
    tx: &WriteTransaction,
    source_view: &View<'_>,
    context: EvalContext<'_>,
    catalog: &CatalogAccess,
    account: String,
    database: String,
    snapshot: String,
    sequences: &Sequences,
    creator: &crate::views::Creator,
    initialize_format: fn(&WriteTransaction, crate::storage::FormatFeature) -> Result<()>,
    cancel: &AtomicBool,
) -> Result<Reply> {
    let current_account = (catalog.account_name)(source_view, context.tenant)?;
    let account = if account.is_empty() {
        current_account.clone()
    } else {
        account
    };
    if account != current_account {
        return Err(Error::new(
            20101,
            "HY000",
            "internal error: can't restore database from other account's snapshot",
        ));
    }
    if source_view.virtual_system_database(&database)? {
        return Err(Error::new(
            20101,
            "HY000",
            format!("internal error: can't restore db: {database}"),
        ));
    }
    let record = required(source_view, &snapshot)?;
    authorize_record(&record, context)?;
    if record.scope != Scope::Cluster && record.owner != context.tenant {
        return Err(Error::new(
            20101,
            "HY000",
            "internal error: can't restore database from other account's snapshot",
        ));
    }
    if record.scope != Scope::Cluster && record_account(&record) != account {
        return Err(Error::new(
            20101,
            "HY000",
            format!(
                "internal error: accountName({account}) does not match snapshot.accountName({})",
                record_account(&record)
            ),
        ));
    }
    if record.scope == Scope::Table {
        return Err(Error::unsupported(
            "database restore from a table snapshot is not implemented",
        ));
    }
    let saved = record
        .databases
        .iter()
        .find(|saved| saved.tenant == context.tenant && saved.name == database)
        .ok_or_else(|| Error::new(1049, "42000", format!("unknown database {database}")))?
        .internal
        .clone();
    restore_database_copy(
        tx,
        context,
        &database,
        &saved,
        sequences,
        creator,
        initialize_format,
        cancel,
    )?;
    Ok(Reply::default())
}

#[allow(clippy::too_many_arguments)]
fn restore_table(
    tx: &WriteTransaction,
    source_view: &View<'_>,
    context: EvalContext<'_>,
    catalog: &CatalogAccess,
    account: String,
    database: String,
    table: String,
    snapshot: String,
    sequences: &Sequences,
    creator: &crate::views::Creator,
    initialize_format: fn(&WriteTransaction, crate::storage::FormatFeature) -> Result<()>,
    cancel: &AtomicBool,
    staged_restore: Option<
        &mut Option<Vec<crate::storage::column_layout::bulk_load::StagedRestoreBlocks>>,
    >,
) -> Result<Reply> {
    let _column_access = source_view.column_access();
    let current_account = (catalog.account_name)(source_view, context.tenant)?;
    let account = if account.is_empty() {
        current_account.clone()
    } else {
        account
    };
    if account != current_account {
        return Err(Error::new(
            20101,
            "HY000",
            "internal error: can't restore table from other account's snapshot",
        ));
    }
    let target = View::Write(tx, context.tenant, None);
    if target.virtual_system_database(&database)? {
        return Err(Error::new(
            20101,
            "HY000",
            format!("internal error: can't restore db: {database}"),
        ));
    }
    if let Some(saved) = v2::load(source_view, &snapshot)? {
        tx.enable_restore_write_limit().map_err(storage)?;
        return restore_v2_row_table(
            tx,
            &target,
            source_view,
            context,
            catalog,
            &account,
            &database,
            &table,
            saved,
            sequences,
            creator,
            initialize_format,
            cancel,
            staged_restore,
        );
    }
    let record = required(source_view, &snapshot)?;
    authorize_record(&record, context)?;
    if record.scope != Scope::Cluster && record.owner != context.tenant {
        return Err(Error::new(
            20101,
            "HY000",
            "internal error: can't restore table from other account's snapshot",
        ));
    }
    if record.scope != Scope::Cluster && record_account(&record) != account {
        return Err(Error::new(
            20101,
            "HY000",
            format!(
                "internal error: accountName({account}) does not match snapshot.accountName({})",
                record_account(&record)
            ),
        ));
    }
    if record.scope == Scope::Cluster {
        return Err(Error::unsupported(
            "table restore from a cluster snapshot is not implemented",
        ));
    }
    if record.scope == Scope::Table
        && (record.database.as_deref() != Some(database.as_str())
            || record.table.as_deref() != Some(table.as_str()))
    {
        return Err(Error::new(
            20101,
            "HY000",
            "table does not match the table snapshot target",
        ));
    }
    let saved = record
        .databases
        .iter()
        .find(|saved| saved.tenant == context.tenant && saved.name == database)
        .ok_or_else(|| Error::new(1049, "42000", format!("unknown database {database}")))?
        .internal
        .clone();
    let saved_view = View::Write(tx, INTERNAL_TENANT, None);
    let source = format!("{saved}.{table}");
    let source_schema = saved_view.schema(&source)?;
    if source_schema.view || !source_schema.foreign_keys.is_empty() {
        return Err(Error::unsupported(
            "snapshots containing stored views or foreign keys are not implemented",
        ));
    }
    (catalog.reject_subscription_write)(&target, context.tenant, &database)?;
    match target.database_exists(&database) {
        Ok(()) => {}
        Err(error) if error.code == 1049 => {
            crate::write::execute(
                (
                    Command::CreateDatabase(
                        database.clone(),
                        false,
                        crate::object_ids::database_create_sql(tx, &saved_view.key(&saved))?,
                    ),
                    None,
                ),
                (tx, &target),
                context,
                cancel,
                sequences,
                creator,
                initialize_format,
            )?;
        }
        Err(error) => return Err(error),
    }
    let qualified = format!("{database}.{table}");
    match target.schema(&qualified) {
        Ok(_) => {
            crate::write::execute(
                (
                    Command::Drop(
                        ObjectName(vec![Ident::new(&database), Ident::new(&table)]),
                        false,
                    ),
                    None,
                ),
                (tx, &target),
                context,
                cancel,
                sequences,
                creator,
                initialize_format,
            )?;
        }
        Err(error) if error.code == 1146 => {}
        Err(error) => return Err(error),
    }
    clone_table(
        &saved_view,
        &source,
        &target,
        &qualified,
        tx,
        sequences,
        cancel,
        creator.role,
        initialize_format,
    )?;
    Ok(Reply::default())
}

#[allow(clippy::too_many_arguments)]
fn stage_column_table_restore(
    tx: &WriteTransaction,
    target: &View<'_>,
    qualified: &str,
    member: &v2::SnapshotRelation,
    sequences: &Sequences,
    owner: Option<u64>,
    initialize_format: fn(&WriteTransaction, crate::storage::FormatFeature) -> Result<()>,
    cancel: &AtomicBool,
    budget: &mut RestoreBudget,
) -> Result<crate::storage::column_layout::bulk_load::StagedRestoreBlocks> {
    use crate::storage::column_layout::bulk_load::{
        BulkLoadLimits, BulkLoader, estimate_row_bytes,
    };

    let mut schema = crate::schema::create_like_schema(member.schema.clone(), qualified)?;
    schema.created_time = member.schema.created_time.clone();
    // Unlike LIKE, a whole-database restore includes the verified parent graph.
    schema.foreign_keys.clone_from(&member.schema.foreign_keys);
    if schema.fields.iter().any(|field| field.auto_increment) {
        let starts = member
            .auto_increment_next
            .iter()
            .map(|(&k, &v)| (k, v))
            .collect();
        sequences.create_with_starts(tx, &mut schema, 1, Some(&starts))?;
    }
    let database = qualified
        .split_once('.')
        .ok_or_else(|| storage("invalid restore target"))?
        .0;
    crate::object_ids::initialize_schema(tx, &target.key(database), &mut schema)?;
    let id = schema
        .id
        .ok_or_else(|| storage("restored table has no identity"))?;
    let column_schema = crate::storage::column_catalog::SchemaVersion::new(
        1,
        schema.fields.clone(),
        schema.indexes.clone(),
    )
    .map_err(storage)?;
    initialize_format(tx, crate::storage::FormatFeature::BranchMetadata)?;
    crate::storage::column_mvcc::Publisher::initialize_in(tx).map_err(storage)?;
    crate::object_ids::reserve_column_ids_in(tx, crate::object_ids::ColumnIdKind::Row, 1)?;
    crate::storage::column_catalog::create(tx, target.tenant(), id, &column_schema)
        .map_err(storage)?;
    crate::storage::column_catalog::activate_new_table(tx, target.tenant(), id).map_err(storage)?;
    let table_key = target.key(qualified);
    let data = serde_json::to_vec(&schema).map_err(storage)?;
    tx.open_table(CATALOG)
        .map_err(storage)?
        .insert(table_key.as_str(), data.as_slice())
        .map_err(storage)?;
    crate::ownership::record(tx, target.tenant(), qualified, owner, initialize_format)?;
    tx.record_new_column_table(target.tenant(), id);
    let limits = BulkLoadLimits::active();
    let mut loader = BulkLoader::begin_restore(
        tx,
        target.tenant(),
        id,
        crate::storage::column_primary_index(&schema)?,
        schema.clone(),
        limits,
    )?;
    let source = match &member.storage {
        v2::RelationStorage::View(_) => return Err(storage("cannot stage view as a table")),
        v2::RelationStorage::Column { .. } => crate::storage::SnapshotRows::Column {
            tenant: member.tenant,
            table: member.table_id,
            snapshot: member.snapshot_id,
            staged: false,
        },
        v2::RelationStorage::LegacyCopy { relation } => crate::storage::SnapshotRows::Copy {
            tenant: INTERNAL_TENANT,
            name: relation.clone(),
        },
    };
    let binding = crate::storage::SnapshotRelation {
        schema: member.schema.clone(),
        source,
    };
    let mut rows = Vec::new();
    let mut bytes = 0usize;
    let mut flush = |rows: &mut Vec<crate::types::Row>, bytes: &mut usize| -> Result<()> {
        if rows.is_empty() {
            return Ok(());
        }
        let hidden_indexes = schema.primary.is_empty() && !schema.indexes.is_empty();
        if !schema.indexes.is_empty() {
            let changes = if hidden_indexes {
                let values = rows
                    .iter()
                    .map(|row| serde_json::to_vec(row).map_err(storage))
                    .collect::<Result<Vec<_>>>()?;
                let mut ids = loader.flush_restore_hidden_batch(std::mem::take(rows), cancel)?;
                let mut changes = Vec::with_capacity(values.len());
                for value in values {
                    let id = ids
                        .next()
                        .ok_or_else(|| storage("missing restored row identity"))?;
                    changes.push((crate::storage::row_key(&table_key, id as i64), Some(value)));
                }
                if ids.next().is_some() {
                    return Err(storage("unexpected restored row identity"));
                }
                changes
            } else {
                rows.iter()
                    .map(|row| {
                        let key = crate::storage::primary_row_key(&table_key, &schema, row)?;
                        let value = serde_json::to_vec(row).map_err(storage)?;
                        Ok((key, Some(value)))
                    })
                    .collect::<Result<Vec<_>>>()?
            };
            let changes = crate::indexes::prepare_column(
                tx,
                &table_key,
                &schema,
                &Default::default(),
                &changes,
                cancel,
            )?;
            crate::indexes::charge_restore(
                changes.as_ref(),
                &mut budget.index_bytes,
                &mut budget.index_entries,
            )?;
            crate::indexes::apply(tx, changes)?;
        }
        if !hidden_indexes && loader.flush_batch(std::mem::take(rows), cancel)?.is_some() {
            return Err(Error::new(
                1062,
                "23000",
                "duplicate primary key in snapshot",
            ));
        }
        *bytes = 0;
        Ok(())
    };
    target.scan_snapshot_rows(qualified, &binding, cancel, &[], None, None, &mut |(
        _,
        row,
    )| {
        bytes = bytes.saturating_add(estimate_row_bytes(&row)?);
        rows.push(row);
        if rows.len() >= limits.max_block_rows || bytes >= limits.batch_flush_bytes() {
            flush(&mut rows, &mut bytes)?;
        }
        Ok(true)
    })?;
    flush(&mut rows, &mut bytes)?;
    let staged = loader.stage_restore(cancel)?;
    budget.charge(&staged, limits)?;
    Ok(staged)
}

#[derive(Default)]
struct RestoreBudget {
    index_bytes: usize,
    index_entries: usize,
    metadata_bytes: usize,
    blocks: usize,
    object_bytes: usize,
}

impl RestoreBudget {
    fn charge(
        &mut self,
        staged: &crate::storage::column_layout::bulk_load::StagedRestoreBlocks,
        limits: crate::storage::column_layout::bulk_load::BulkLoadLimits,
    ) -> Result<()> {
        self.metadata_bytes = self
            .metadata_bytes
            .checked_add(staged.metadata_bytes)
            .ok_or_else(|| Error::resource("restore metadata budget overflow"))?;
        self.blocks = self
            .blocks
            .checked_add(staged.blocks)
            .ok_or_else(|| Error::resource("restore block budget overflow"))?;
        self.object_bytes = self
            .object_bytes
            .checked_add(staged.object_bytes)
            .ok_or_else(|| Error::resource("restore object budget overflow"))?;
        let max_object_bytes = limits
            .max_blocks
            .checked_mul(limits.max_block_bytes)
            .ok_or_else(|| Error::resource("restore object budget overflow"))?;
        if self.metadata_bytes > limits.max_metadata_bytes
            || self.blocks > limits.max_blocks
            || self.object_bytes > max_object_bytes
        {
            return Err(Error::resource(
                "restore cumulative block or metadata limit exceeded",
            ));
        }
        Ok(())
    }
}

#[allow(clippy::too_many_arguments)]
fn restore_v2_row_table(
    tx: &WriteTransaction,
    target: &View<'_>,
    session_view: &View<'_>,
    context: EvalContext<'_>,
    access: &CatalogAccess,
    account: &str,
    database: &str,
    table: &str,
    saved: v2::Catalog,
    sequences: &Sequences,
    creator: &crate::views::Creator,
    initialize_format: fn(&WriteTransaction, crate::storage::FormatFeature) -> Result<()>,
    cancel: &AtomicBool,
    staged_restore: Option<
        &mut Option<Vec<crate::storage::column_layout::bulk_load::StagedRestoreBlocks>>,
    >,
) -> Result<Reply> {
    check_cancel(cancel)?;
    if saved.header.scope == v2::Scope::Cluster
        || saved.header.owner != context.tenant
        || !saved
            .accounts
            .iter()
            .any(|a| a.tenant == context.tenant && a.name == account)
    {
        return Err(Error::unsupported(
            "V2 table restore from another account or cluster is not implemented",
        ));
    }
    let member = saved
        .tables
        .iter()
        .find(|t| t.tenant == context.tenant && t.database == database && t.table == table)
        .ok_or_else(|| {
            Error::new(
                1146,
                "42S02",
                format!("no such table {database}.{table} in snapshot"),
            )
        })?;
    if saved.header.scope == v2::Scope::Table
        && (saved.header.target_database_id != Some(member.database_id)
            || saved.header.target_table_id != Some(member.table_id))
    {
        return Err(Error::new(
            20101,
            "HY000",
            "table does not match the table snapshot target",
        ));
    }
    if (tx.column_candidate() || matches!(member.storage, v2::RelationStorage::Column { .. }))
        && staged_restore.is_none()
    {
        return Err(Error::unsupported(
            "V2 column snapshot restore requires autocommit",
        ));
    }
    if !tx.column_candidate() && matches!(member.storage, v2::RelationStorage::Column { .. }) {
        return Err(Error::unsupported(
            "V2 column snapshot restore requires column layout",
        ));
    }
    v2::validate_restore_column(tx, member, cancel)?;
    (access.reject_subscription_write)(target, context.tenant, database)?;
    let database_missing = match target.database_exists(database) {
        Ok(()) => false,
        Err(error) if error.code == 1049 && tx.column_candidate() => true,
        Err(error) => return Err(error),
    };
    if !database_missing {
        let current_id = crate::object_ids::database_id(tx, &target.key(database))?;
        if current_id != member.database_id {
            if !tx.column_candidate() {
                return Err(Error::unsupported(
                    "V2 restore target database identity changed",
                ));
            }
            let mut expected = [0u8; 16];
            expected[..8].copy_from_slice(&member.database_id.to_be_bytes());
            expected[8..].copy_from_slice(&current_id.to_be_bytes());
            let marker = tx
                .open_table(RESTORED_DATABASES)
                .map_err(storage)?
                .get(target.key(database).as_str())
                .map_err(storage)?
                .map(|value| value.value().to_vec());
            if marker.as_deref() != Some(expected.as_slice()) {
                return Err(Error::unsupported(
                    "V2 restore target database identity changed",
                ));
            }
        }
    }
    let qualified = format!("{database}.{table}");
    if session_view.temporary(&qualified)?.is_some() {
        return Err(Error::unsupported(
            "V2 restore of a temporary table is not implemented",
        ));
    }
    // Existing view dependency metadata does not expose a complete reverse closure.
    for db in target.databases()? {
        check_cancel(cancel)?;
        if target.virtual_system_database(&db)? {
            continue;
        }
        if target.subscription(context.tenant, &db)?.is_some() {
            return Err(Error::unsupported(
                "V2 restore with subscribed databases is not implemented",
            ));
        }
        for name in target.tables(&db)? {
            check_cancel(cancel)?;
            if target
                .without_temporary()
                .schema(&format!("{db}.{name}"))?
                .view
            {
                return Err(Error::unsupported(
                    "V2 restore with views is not implemented",
                ));
            }
        }
    }
    let internal_view = target.with_tenant(INTERNAL_TENANT);
    let source_view = internal_view.without_temporary();
    let source_schema = match &member.storage {
        v2::RelationStorage::LegacyCopy { relation } => source_view.schema(relation)?,
        v2::RelationStorage::View(_) => {
            return Err(Error::unsupported(
                "table restore of views is not implemented",
            ));
        }
        v2::RelationStorage::Column { .. } => member.schema.clone(),
    };
    if member.schema.view
        || !member.schema.foreign_keys.is_empty()
        || source_schema.view
        || !source_schema.foreign_keys.is_empty()
    {
        return Err(Error::unsupported(
            "V2 restore with views or foreign keys is not implemented",
        ));
    }
    if tx.column_candidate() {
        crate::write::validate_column_schema(&member.schema, false)?;
    }
    let existing = if database_missing {
        false
    } else {
        match target.without_temporary().schema(&qualified) {
            Ok(schema) => {
                if schema.view || !schema.foreign_keys.is_empty() {
                    return Err(Error::unsupported(
                        "V2 restore target has unsupported dependencies",
                    ));
                }
                let id = schema
                    .id
                    .ok_or_else(|| storage("target table has no identity"))?;
                let marker = tx
                    .open_table(RESTORED_TABLES)
                    .map_err(storage)?
                    .get(target.key(&qualified).as_str())
                    .map_err(storage)?
                    .map(|v| v.value());
                if id != member.table_id && marker != Some(id) {
                    return Err(Error::unsupported(
                        "V2 restore target table identity changed",
                    ));
                }
                crate::write::preflight_drop_table(tx, target, &qualified, &schema, cancel)?;
                true
            }
            Err(error) if error.code == 1146 => false,
            Err(error) => return Err(error),
        }
    };
    if database_missing {
        crate::write::execute(
            (
                Command::CreateDatabase(
                    database.to_owned(),
                    false,
                    saved
                        .databases
                        .iter()
                        .find(|d| d.tenant == context.tenant && d.id == member.database_id)
                        .and_then(|d| d.create_sql.clone()),
                ),
                None,
            ),
            (tx, target),
            context,
            cancel,
            sequences,
            creator,
            initialize_format,
        )?;
        let current_id = crate::object_ids::database_id(tx, &target.key(database))?;
        let mut marker = [0u8; 16];
        marker[..8].copy_from_slice(&member.database_id.to_be_bytes());
        marker[8..].copy_from_slice(&current_id.to_be_bytes());
        tx.open_table(RESTORED_DATABASES)
            .map_err(storage)?
            .insert(target.key(database).as_str(), marker.as_slice())
            .map_err(storage)?;
    }
    if existing {
        crate::write::execute(
            (
                Command::Drop(
                    ObjectName(vec![Ident::new(database), Ident::new(table)]),
                    false,
                ),
                None,
            ),
            (tx, target),
            context,
            cancel,
            sequences,
            creator,
            initialize_format,
        )?;
    }
    if tx.column_candidate() {
        let staged = stage_column_table_restore(
            tx,
            target,
            &qualified,
            member,
            sequences,
            creator.role,
            initialize_format,
            cancel,
            &mut RestoreBudget::default(),
        )?;
        staged_restore
            .expect("column restore requires autocommit")
            .get_or_insert_with(Vec::new)
            .push(staged);
        #[cfg(test)]
        if CANCEL_RESTORE_AFTER_STAGE.with(|armed| armed.replace(false)) {
            cancel.store(true, std::sync::atomic::Ordering::Release);
        }
    } else if let v2::RelationStorage::LegacyCopy { relation } = &member.storage {
        clone_table_with_starts(
            &source_view,
            relation,
            target,
            &qualified,
            tx,
            sequences,
            cancel,
            creator.role,
            initialize_format,
            Some(&member.auto_increment_next),
        )?;
    } else {
        return Err(Error::unsupported(
            "V2 column snapshot restore requires column layout",
        ));
    }
    let id = target
        .schema(&qualified)?
        .id
        .ok_or_else(|| storage("restored table has no identity"))?;
    tx.open_table(RESTORED_TABLES)
        .map_err(storage)?
        .insert(target.key(&qualified).as_str(), id)
        .map_err(storage)?;
    Ok(Reply::default())
}

#[allow(clippy::too_many_arguments)]
fn restore_account(
    tx: &WriteTransaction,
    source_view: &View<'_>,
    context: EvalContext<'_>,
    catalog: &CatalogAccess,
    account: String,
    to_account: Option<String>,
    snapshot: String,
    sequences: &Sequences,
    creator: &crate::views::Creator,
    initialize_format: fn(&WriteTransaction, crate::storage::FormatFeature) -> Result<()>,
    cancel: &AtomicBool,
) -> Result<(Reply, Vec<(u64, String)>)> {
    let _column_access = source_view.column_access();
    if to_account.is_some() && context.tenant != 0 {
        return Err(Error::new(
            20101,
            "HY000",
            "internal error: non-sys account can't restore snapshot to another account",
        ));
    }
    let record = required(source_view, &snapshot)?;
    authorize_record(&record, context)?;
    if record.scope != Scope::Account {
        return Err(Error::new(
            20101,
            "HY000",
            "internal error: can't restore account from db or table level snapshot",
        ));
    }
    let snapshot_account = record_account(&record);
    if snapshot_account != account {
        return Err(Error::new(
            20101,
            "HY000",
            format!(
                "internal error: accountName({account}) does not match snapshot.accountName({snapshot_account})"
            ),
        ));
    }
    let current_account = (catalog.account_name)(source_view, context.tenant)?;
    if context.tenant != 0 && account != current_account {
        return Err(Error::new(
            20101,
            "HY000",
            "internal error: non-sys account can't restore another account",
        ));
    }
    let target_account = to_account.as_deref().unwrap_or(&account);
    if target_account == "sys" && record.owner != 0 {
        return Err(Error::new(
            20101,
            "HY000",
            "internal error: non-sys account's snapshot can't restore to sys account",
        ));
    }
    let target_tenant =
        (catalog.account_tenant)(source_view, target_account)?.ok_or_else(|| {
            Error::new(
                20101,
                "HY000",
                format!("internal error: account {target_account} does not exist"),
            )
        })?;
    let target = View::Write(tx, target_tenant, None);
    let dropped = restorable_databases(&target)?;
    for database in &dropped {
        (catalog.check_protected_database)(&target, database)?;
        crate::write::preflight_drop_database(tx, &target, target_tenant, database, cancel)?;
    }
    let saved_view = View::Write(tx, INTERNAL_TENANT, None);
    for database in &record.databases {
        for table in saved_view.tables(&database.internal)? {
            let schema = saved_view.schema(&format!("{}.{table}", database.internal))?;
            if schema.view || !schema.foreign_keys.is_empty() {
                return Err(storage("invalid account snapshot relation"));
            }
        }
    }
    let target_context = EvalContext {
        tenant: target_tenant,
        ..context
    };
    let target_creator = crate::views::Creator {
        role: if target_tenant == context.tenant {
            creator.role
        } else {
            None
        },
        user: if target_tenant == context.tenant {
            creator.user
        } else {
            None
        },
        definer: creator.definer.clone(),
    };
    for database in &dropped {
        crate::write::execute(
            (Command::DropDatabase(database.clone(), false), None),
            (tx, &target),
            target_context,
            cancel,
            sequences,
            &target_creator,
            initialize_format,
        )?;
    }
    for database in &record.databases {
        if database.name == "default" {
            continue;
        }
        restore_database_copy(
            tx,
            target_context,
            &database.name,
            &database.internal,
            sequences,
            &target_creator,
            initialize_format,
            cancel,
        )?;
    }
    Ok((
        Reply::default(),
        dropped
            .into_iter()
            .map(|database| (target_tenant, database))
            .collect(),
    ))
}

fn restorable_databases(view: &View<'_>) -> Result<Vec<String>> {
    let mut databases = Vec::new();
    for database in view.databases()? {
        if database != "default" && !view.virtual_system_database(&database)? {
            databases.push(database);
        }
    }
    Ok(databases)
}

#[allow(clippy::too_many_arguments)]
fn restore_cluster(
    tx: &WriteTransaction,
    source_view: &View<'_>,
    context: EvalContext<'_>,
    snapshot: String,
    sequences: &Sequences,
    creator: &crate::views::Creator,
    initialize_format: fn(&WriteTransaction, crate::storage::FormatFeature) -> Result<()>,
    cancel: &AtomicBool,
) -> Result<(Reply, Vec<(u64, String)>)> {
    let _column_access = source_view.column_access();
    let record = required(source_view, &snapshot)?;
    if record.scope != Scope::Cluster {
        return Err(Error::new(
            20101,
            "HY000",
            "cluster restore requires a cluster snapshot",
        ));
    }
    let current_tenants = source_tenants(tx, Scope::Cluster, 0)?
        .into_iter()
        .collect::<BTreeSet<_>>();
    let saved_tenants = record
        .databases
        .iter()
        .map(|database| database.tenant)
        .collect::<BTreeSet<_>>();
    if current_tenants != saved_tenants {
        return Err(Error::unsupported(
            "cluster restore with account topology changes is not implemented",
        ));
    }

    let mut dropped = Vec::new();
    for &tenant in &current_tenants {
        let target = View::Write(tx, tenant, None);
        for database in restorable_databases(&target)? {
            crate::write::preflight_drop_database(tx, &target, tenant, &database, cancel)?;
            dropped.push((tenant, database));
        }
    }
    let saved_view = View::Write(tx, INTERNAL_TENANT, None);
    for database in &record.databases {
        if database.name == "default" {
            continue;
        }
        for table in saved_view.tables(&database.internal)? {
            let schema = saved_view.schema(&format!("{}.{table}", database.internal))?;
            if schema.view || !schema.foreign_keys.is_empty() {
                return Err(storage("invalid cluster snapshot relation"));
            }
        }
    }

    for (tenant, database) in &dropped {
        crate::write::execute(
            (Command::DropDatabase(database.clone(), false), None),
            (tx, source_view),
            EvalContext {
                tenant: *tenant,
                ..context
            },
            cancel,
            sequences,
            creator,
            initialize_format,
        )?;
    }
    for database in &record.databases {
        if database.name == "default" {
            continue;
        }
        restore_database_copy(
            tx,
            EvalContext {
                tenant: database.tenant,
                ..context
            },
            &database.name,
            &database.internal,
            sequences,
            creator,
            initialize_format,
            cancel,
        )?;
    }
    Ok((Reply::default(), dropped))
}

fn authorize(context: EvalContext<'_>) -> Result<()> {
    let administrator = if context.tenant == 0 {
        "moadmin"
    } else {
        "accountadmin"
    };
    if context.current_role != administrator {
        return Err(Error::new(
            20101,
            "HY000",
            "internal error: do not have privilege to execute the statement",
        ));
    }
    Ok(())
}

pub(crate) struct AccountRestore<'a> {
    pub active: &'a BTreeMap<u64, usize>,
    pub retired: std::cell::RefCell<Vec<u64>>,
}

pub(crate) struct CatalogAccess<'a> {
    pub implicit_definer: fn(&View<'_>) -> Result<Option<String>>,
    pub account_name: fn(&View<'_>, u64) -> Result<String>,
    pub account_tenant: fn(&View<'_>, &str) -> Result<Option<u64>>,
    pub account_recovery: fn(&WriteTransaction, u64, &str) -> Result<Option<v2::AccountRecovery>>,
    pub next_account_id: fn(&WriteTransaction, u64) -> Result<u64>,
    pub recreate_account: fn(&WriteTransaction, &v2::Account, u64) -> Result<()>,
    pub account_restore: Option<&'a AccountRestore<'a>>,
    pub retire_account: fn(&WriteTransaction, &str, u64, &AtomicBool) -> Result<()>,
    pub restore_admin: fn(&WriteTransaction, u64, &v2::AccountRecovery) -> Result<()>,
    pub reject_subscription_write: fn(&View<'_>, u64, &str) -> Result<()>,
    pub check_protected_database: fn(&View<'_>, &str) -> Result<()>,
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn execute(
    command: Command,
    tx: &WriteTransaction,
    source_view: &View<'_>,
    context: EvalContext<'_>,
    catalog: &CatalogAccess,
    sequences: &Sequences,
    creator: &crate::views::Creator,
    initialize_format: fn(&WriteTransaction, crate::storage::FormatFeature) -> Result<()>,
    cancel: &AtomicBool,
    staged_restore: Option<
        &mut Option<Vec<crate::storage::column_layout::bulk_load::StagedRestoreBlocks>>,
    >,
) -> Result<(Reply, Vec<(u64, String)>)> {
    authorize(context)?;
    if matches!(&command, Command::RestoreCluster { .. }) {
        authorize_scope(Scope::Cluster, 0, context)?;
    }
    let scoped_snapshot = match &command {
        Command::RestoreDatabase { snapshot, .. }
        | Command::RestoreAccount { snapshot, .. }
        | Command::RestoreCluster { snapshot } => Some(snapshot),
        _ => None,
    };
    if let Some(snapshot) = scoped_snapshot
        && let Some(saved) = v2::load(source_view, snapshot)?
    {
        tx.enable_restore_write_limit().map_err(storage)?;
        return restore_scopes::execute(
            &command,
            &saved,
            tx,
            source_view,
            context,
            catalog,
            sequences,
            creator,
            initialize_format,
            cancel,
            staged_restore,
        );
    }
    let reply = match command {
        Command::MergeDataBranch {
            source,
            target,
            conflict,
        } => merge_branch(tx, source_view, context, source, target, conflict, cancel)?,
        Command::CreateDataBranch { target, source } => create_branch(
            tx,
            source_view,
            context,
            target,
            source,
            sequences,
            creator,
            initialize_format,
            cancel,
        )?,
        Command::CreateSnapshot {
            name,
            target,
            if_not_exists,
        } => {
            let (account, scope, object) = match target {
                SnapshotTarget::Account(account) => (account, Scope::Account, None),
                SnapshotTarget::Cluster => (String::new(), Scope::Cluster, None),
                SnapshotTarget::Table { database, table } => {
                    (String::new(), Scope::Table, Some((database, table)))
                }
                SnapshotTarget::Database(database) => {
                    let reply = v2::create(
                        tx,
                        source_view,
                        context,
                        catalog,
                        name,
                        SnapshotTarget::Database(database),
                        if_not_exists,
                        sequences,
                        creator,
                        initialize_format,
                        cancel,
                    )?;
                    return Ok((reply, Vec::new()));
                }
            };
            create(
                tx,
                source_view,
                context,
                catalog,
                name,
                account,
                scope,
                object,
                if_not_exists,
                sequences,
                creator,
                initialize_format,
                cancel,
            )?
        }
        Command::DropSnapshot { name, if_exists } => {
            drop(tx, source_view, context, name, if_exists, cancel)?
        }
        Command::RestoreAccount {
            account,
            to_account,
            snapshot,
        } => {
            return restore_account(
                tx,
                source_view,
                context,
                catalog,
                account,
                to_account,
                snapshot,
                sequences,
                creator,
                initialize_format,
                cancel,
            );
        }
        Command::RestoreDatabase {
            account,
            database,
            snapshot,
        } => restore_database(
            tx,
            source_view,
            context,
            catalog,
            account,
            database,
            snapshot,
            sequences,
            creator,
            initialize_format,
            cancel,
        )?,
        Command::RestoreTable {
            account,
            database,
            table,
            snapshot,
        } => restore_table(
            tx,
            source_view,
            context,
            catalog,
            account,
            database,
            table,
            snapshot,
            sequences,
            creator,
            initialize_format,
            cancel,
            staged_restore,
        )?,
        Command::RestoreCluster { snapshot } => {
            return restore_cluster(
                tx,
                source_view,
                context,
                snapshot,
                sequences,
                creator,
                initialize_format,
                cancel,
            );
        }
        _ => return Err(storage("invalid snapshot write command")),
    };
    Ok((reply, Vec::new()))
}
