//! Durable relation snapshots in an internal namespace outside account catalogs.
use crate::context::EvalContext;
use crate::sequences::Sequences;
use crate::sql::{Command, SnapshotScope};
use crate::storage::{CATALOG, DATABASES, FORMAT, ROWS, TENANTS, View, tenant_key};
use crate::types::{Error, Reply, Result, check_cancel, storage};
use redb::{ReadableTable, TableDefinition, WriteTransaction};
use serde::{Deserialize, Serialize};
use sqlparser::ast::{Expr, Ident, ObjectName, Query, SetExpr, TableFactor, TableVersion, Value};
use std::collections::HashSet;
use std::sync::atomic::AtomicBool;

const SNAPSHOTS: TableDefinition<&str, &[u8]> = TableDefinition::new("snapshots_v1");
const LAST_ID: &str = "last_snapshot_id";
pub(crate) const INTERNAL_TENANT: u64 = u64::MAX;

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
enum Scope {
    Account,
    Cluster,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Database {
    tenant: u64,
    name: String,
    internal: String,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Record {
    name: String,
    id: u64,
    owner: u64,
    scope: Scope,
    databases: Vec<Database>,
}

fn internal_database(id: u64, ordinal: usize) -> String {
    format!("__mors_s{id:x}d{ordinal:x}")
}

fn decode(bytes: &[u8]) -> Result<Record> {
    serde_json::from_slice(bytes).map_err(storage)
}

/// Keep the existing relation format: older readers ignore this independent
/// metadata table, while copied schemas retain their original representation.
pub(crate) fn initialize(tx: &WriteTransaction) -> Result<()> {
    let snapshots = tx.open_table(SNAPSHOTS).map_err(storage)?;
    let databases = tx.open_table(DATABASES).map_err(storage)?;
    let mut ids = HashSet::new();
    let mut internal_names = HashSet::new();
    let mut high_water = 0;
    for entry in snapshots.iter().map_err(storage)? {
        let (key, value) = entry.map_err(storage)?;
        let record = decode(value.value())?;
        if record.name != key.value()
            || crate::schema::ident(&record.name)? != record.name
            || record.id == 0
            || record.owner != 0
            || !ids.insert(record.id)
        {
            return Err(storage("invalid snapshot metadata"));
        }
        high_water = high_water.max(record.id);
        for (ordinal, database) in record.databases.iter().enumerate() {
            if database.tenant == INTERNAL_TENANT
                || crate::schema::ident(&database.name)? != database.name
                || database.internal != internal_database(record.id, ordinal)
                || !internal_names.insert(database.internal.clone())
                || (record.scope == Scope::Account && database.tenant != record.owner)
                || databases
                    .get(tenant_key(INTERNAL_TENANT, &database.internal).as_str())
                    .map_err(storage)?
                    .map(|marker| marker.value())
                    != Some(1)
            {
                return Err(storage("invalid snapshot database metadata"));
            }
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
    Ok(())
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

fn required(view: &View<'_>, name: &str) -> Result<Record> {
    get(view, name)?.ok_or_else(|| {
        Error::new(
            20101,
            "HY000",
            format!("internal error: snapshot {name} does not exist"),
        )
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
    if record.scope == Scope::Account && record.owner != tenant {
        return Err(Error::new(
            20101,
            "HY000",
            "snapshot is not visible to this account",
        ));
    }
    let (database_name, table) = relation
        .split_once('.')
        .ok_or_else(|| storage("invalid qualified snapshot relation"))?;
    let database = record
        .databases
        .iter()
        .find(|database| database.tenant == tenant && database.name == database_name)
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
    if scope == Scope::Account {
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
    check_cancel(cancel)?;
    let source_schema = source_view.schema(source)?;
    if source_schema.view || !source_schema.foreign_keys.is_empty() {
        return Err(Error::unsupported(
            "snapshots containing stored views or foreign keys are not implemented",
        ));
    }
    let created_time = source_schema.created_time.clone();
    let starts = sequences.clone_starts(&source_schema)?;
    let mut target_schema = crate::schema::create_like_schema(source_schema.clone(), source)?;
    target_schema.created_time = created_time;
    if target_schema
        .fields
        .iter()
        .any(|field| field.auto_increment)
    {
        sequences.create_cloned(tx, &mut target_schema, 1, &starts)?;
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

fn create(
    tx: &WriteTransaction,
    view: &View<'_>,
    context: EvalContext<'_>,
    name: String,
    account: String,
    scope: Scope,
    if_not_exists: bool,
    sequences: &Sequences,
    cancel: &AtomicBool,
) -> Result<Reply> {
    if scope == Scope::Account && account != "sys" {
        return Err(Error::unsupported(
            "only system account snapshots are implemented",
        ));
    }
    if get(view, &name)?.is_some() {
        return if if_not_exists {
            Ok(Reply::default())
        } else {
            Err(Error::new(20101, "HY000", "snapshot already exists"))
        };
    }

    // Validate the complete source closure before allocating IDs or copying.
    let mut plan = Vec::new();
    for tenant in source_tenants(tx, scope, context.tenant)? {
        let source_view = View::Write(tx, tenant, None);
        for database in source_databases(&source_view, tenant)? {
            let tables = source_view.tables(&database)?;
            for table in &tables {
                let schema = source_view.schema(&format!("{database}.{table}"))?;
                if schema.view || !schema.foreign_keys.is_empty() {
                    return Err(Error::unsupported(
                        "snapshots containing stored views or foreign keys are not implemented",
                    ));
                }
            }
            plan.push((tenant, database, tables));
        }
    }

    let id = next_id(tx)?;
    let mut records = Vec::new();
    for (tenant, database, tables) in plan {
        let source_view = View::Write(tx, tenant, None);
        let ordinal = records.len();
        let internal = internal_database(id, ordinal);
        crate::object_ids::create_database(tx, &tenant_key(INTERNAL_TENANT, &internal))?;
        let target_view = View::Write(tx, INTERNAL_TENANT, None);
        for table in tables {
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
        });
    }
    let record = Record {
        name: name.clone(),
        id,
        owner: context.tenant,
        scope,
        databases: records,
    };
    let data = serde_json::to_vec(&record).map_err(storage)?;
    tx.open_table(SNAPSHOTS)
        .map_err(storage)?
        .insert(name.as_str(), data.as_slice())
        .map_err(storage)?;
    Ok(Reply::default())
}

fn drop(tx: &WriteTransaction, view: &View<'_>, name: String, if_exists: bool) -> Result<Reply> {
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
fn restore(
    tx: &WriteTransaction,
    source_view: &View<'_>,
    context: EvalContext<'_>,
    account: String,
    database: String,
    snapshot: String,
    sequences: &Sequences,
    creator: &crate::views::Creator,
    initialize_format: fn(&WriteTransaction, crate::storage::FormatFeature) -> Result<()>,
    cancel: &AtomicBool,
) -> Result<Reply> {
    if account != "sys" {
        return Err(Error::unsupported(
            "only system database restore is implemented",
        ));
    }
    let record = required(source_view, &snapshot)?;
    let saved = record
        .databases
        .iter()
        .find(|saved| saved.tenant == context.tenant && saved.name == database)
        .ok_or_else(|| Error::new(1049, "42000", format!("unknown database {database}")))?
        .internal
        .clone();
    let target = View::Write(tx, context.tenant, None);
    match target.database_exists(&database) {
        Ok(()) => {
            crate::write::execute(
                (Command::DropDatabase(database.clone(), false), None),
                (tx, source_view),
                context,
                cancel,
                sequences,
                creator,
                initialize_format,
            )?;
        }
        Err(error) if error.code == 1049 => {}
        Err(error) => return Err(error),
    }
    crate::write::execute(
        (Command::CreateDatabase(database.clone(), false), None),
        (tx, source_view),
        context,
        cancel,
        sequences,
        creator,
        initialize_format,
    )?;
    let saved_view = View::Write(tx, INTERNAL_TENANT, None);
    for table in saved_view.tables(&saved)? {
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
    Ok(Reply::default())
}

fn authorize(context: EvalContext<'_>) -> Result<()> {
    if context.tenant != 0 || context.current_role != "moadmin" {
        return Err(Error::new(
            20101,
            "HY000",
            "snapshot administration requires moadmin on the system account",
        ));
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn execute(
    command: Command,
    tx: &WriteTransaction,
    source_view: &View<'_>,
    context: EvalContext<'_>,
    sequences: &Sequences,
    creator: &crate::views::Creator,
    initialize_format: fn(&WriteTransaction, crate::storage::FormatFeature) -> Result<()>,
    cancel: &AtomicBool,
) -> Result<Reply> {
    authorize(context)?;
    match command {
        Command::CreateSnapshot {
            name,
            account,
            scope,
            if_not_exists,
        } => create(
            tx,
            source_view,
            context,
            name,
            account,
            match scope {
                SnapshotScope::Account => Scope::Account,
                SnapshotScope::Cluster => Scope::Cluster,
            },
            if_not_exists,
            sequences,
            cancel,
        ),
        Command::DropSnapshot { name, if_exists } => drop(tx, source_view, name, if_exists),
        Command::RestoreDatabase {
            account,
            database,
            snapshot,
        } => restore(
            tx,
            source_view,
            context,
            account,
            database,
            snapshot,
            sequences,
            creator,
            initialize_format,
            cancel,
        ),
        _ => Err(storage("invalid snapshot write command")),
    }
}
