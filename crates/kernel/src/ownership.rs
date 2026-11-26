//! Transactional, role-scoped ownership records for the supported SQL subset.
use crate::kv::{ReadableTable, TableDefinition, WriteTransaction};
use crate::schema::{ident, table_name};
use crate::sql::{Command, relation};
use crate::storage::{CATALOG, DATABASES, FORMAT, FormatFeature, View, tenant_key};
use crate::types::{Error, Result, storage};
use sqlparser::ast::{FromTable, SetExpr, Statement};
use std::sync::atomic::AtomicBool;

pub(crate) const OWNERS: TableDefinition<&str, u8> = TableDefinition::new("object_owners_v1");

pub(crate) fn initialize(tx: &WriteTransaction) -> Result<()> {
    tx.open_table(OWNERS).map_err(storage)?;
    Ok(())
}

fn denied() -> Error {
    Error::new(
        20101,
        "HY000",
        "internal error: do not have privilege to execute the statement",
    )
}

fn key(tenant: u64, object: &str, role: u64) -> String {
    format!("{}/{role:016x}", tenant_key(tenant, object))
}

pub(crate) fn valid_marker(value: u8, version: u64) -> bool {
    value & !15 == 0 && (version >= 72 || value & 8 == 0) && (value & 1 != 0 || value == 8)
}

pub(crate) fn creators(
    table: &impl ReadableTable<&'static str, u8>,
    requested: u64,
    cancel: &AtomicBool,
) -> Result<std::collections::BTreeMap<(u64, String), u64>> {
    let mut creators = std::collections::BTreeMap::new();
    let mut bytes = 0usize;
    for (count, entry) in table.iter().map_err(storage)?.enumerate() {
        crate::types::check_cancel(cancel)?;
        let (key, marker) = entry.map_err(storage)?;
        bytes = bytes.saturating_add(key.value().len());
        if count >= 100_000 || bytes > crate::types::MAX_SCAN {
            return Err(crate::types::Error::resource(
                "object creator scan exceeds local-alpha budget",
            ));
        }
        let raw = key.value();
        let (object_key, role_hex) = raw
            .rsplit_once('/')
            .ok_or_else(|| storage("invalid object ownership key"))?;
        let (tenant, object) = if let Some(rest) = object_key.strip_prefix('\x01') {
            if rest.len() < 18 || rest.as_bytes().get(16) != Some(&b'/') {
                return Err(storage("invalid object ownership tenant"));
            }
            let tenant = u64::from_str_radix(&rest[..16], 16).map_err(storage)?;
            if tenant == 0 || format!("{tenant:016x}") != rest[..16] {
                return Err(storage("invalid object ownership tenant"));
            }
            (tenant, &rest[17..])
        } else {
            (0, object_key)
        };
        if requested != 0 && tenant != requested {
            continue;
        }
        let role = u64::from_str_radix(role_hex, 16).map_err(storage)?;
        let marker = marker.value();
        if format!("{role:016x}") != role_hex || !valid_marker(marker, 72) {
            return Err(storage("invalid object ownership marker"));
        }
        if marker & 8 == 0 {
            continue;
        }
        if object.starts_with('@')
            || object.contains('*')
            || creators.insert((tenant, object.to_owned()), role).is_some()
        {
            return Err(storage("invalid object creator metadata"));
        }
    }
    Ok(creators)
}

fn has(table: &impl ReadableTable<&'static str, u8>, key: &str, option: bool) -> Result<bool> {
    match table.get(key).map_err(storage)?.map(|v| v.value()) {
        Some(value) if valid_marker(value, 72) => Ok(value & 1 != 0 && (!option || value & 4 != 0)),
        None => Ok(false),
        Some(_) => Err(storage("invalid object ownership marker")),
    }
}

/// Scope uses `*` for all databases/tables and `database.*` for tables in a database.
pub(crate) fn allows(
    view: &View<'_>,
    tenant: u64,
    scope: &str,
    role: u64,
    table: bool,
    option: bool,
) -> Result<bool> {
    fn find(
        owners: &impl ReadableTable<&'static str, u8>,
        tenant: u64,
        scope: &str,
        role: u64,
        table: bool,
        option: bool,
    ) -> Result<bool> {
        let mut keys = Vec::with_capacity(3);
        if table {
            if scope != "*" {
                let (database, relation) = scope
                    .split_once('.')
                    .ok_or_else(|| storage("invalid ownership scope"))?;
                if relation != "*" {
                    keys.push(scope.to_owned());
                }
                keys.push(format!("@t:{database}.*"));
            }
            keys.push("@t:*".to_owned());
        } else {
            if scope != "*" && scope != "*.*" {
                keys.push(scope.to_owned());
            }
            keys.push("@d:*".to_owned());
        }
        for object in keys {
            if has(owners, &key(tenant, &object, role), option)? {
                return Ok(true);
            }
        }
        Ok(false)
    }
    let found = match view {
        View::Read(tx, _, _) => {
            let version = tx.open_table(FORMAT).map_err(storage)?;
            if version
                .get("version")
                .map_err(storage)?
                .map(|v| v.value())
                .unwrap_or(1)
                < 11
            {
                false
            } else {
                find(
                    &tx.open_table(OWNERS).map_err(storage)?,
                    tenant,
                    scope,
                    role,
                    table,
                    option,
                )?
            }
        }
        View::Write(tx, _, _) => {
            let version = tx.open_table(FORMAT).map_err(storage)?;
            if version
                .get("version")
                .map_err(storage)?
                .map(|v| v.value())
                .unwrap_or(1)
                < 11
            {
                false
            } else {
                find(
                    &tx.open_table(OWNERS).map_err(storage)?,
                    tenant,
                    scope,
                    role,
                    table,
                    option,
                )?
            }
        }
    };
    Ok(found)
}

fn owns(view: &View<'_>, tenant: u64, object: &str, role: u64) -> Result<()> {
    if allows(view, tenant, object, role, object.contains('.'), false)? {
        Ok(())
    } else {
        Err(denied())
    }
}

pub(crate) fn owns_table(view: &View<'_>, tenant: u64, table: &str, role: u64) -> Result<bool> {
    allows(view, tenant, table, role, true, false)
}

/// View ownership is distinct from both implicit creator records and table wildcards.
pub(crate) fn allows_view(
    view: &View<'_>,
    tenant: u64,
    scope: &str,
    role: u64,
    option: bool,
) -> Result<bool> {
    fn find(
        owners: &impl ReadableTable<&'static str, u8>,
        tenant: u64,
        scope: &str,
        role: u64,
        option: bool,
    ) -> Result<bool> {
        let mut objects = vec![format!("@v:{scope}")];
        if let Some((database, relation)) = scope.split_once('.')
            && relation != "*"
        {
            objects.push(format!("@v:{database}.*"));
        }
        if scope != "*" {
            objects.push("@v:*".to_owned());
        }
        for object in objects {
            if has(owners, &key(tenant, &object, role), option)? {
                return Ok(true);
            }
        }
        Ok(false)
    }
    let version = match view {
        View::Read(tx, _, _) => tx
            .open_table(FORMAT)
            .map_err(storage)?
            .get("version")
            .map_err(storage)?
            .map_or(1, |v| v.value()),
        View::Write(tx, _, _) => tx
            .open_table(FORMAT)
            .map_err(storage)?
            .get("version")
            .map_err(storage)?
            .map_or(1, |v| v.value()),
    };
    if version < 45 {
        return Ok(false);
    }
    match view {
        View::Read(tx, _, _) => find(
            &tx.open_table(OWNERS).map_err(storage)?,
            tenant,
            scope,
            role,
            option,
        ),
        View::Write(tx, _, _) => find(
            &tx.open_table(OWNERS).map_err(storage)?,
            tenant,
            scope,
            role,
            option,
        ),
    }
}

/// A TABLE spelling for one actual view can delegate view privileges, but does not grant view SELECT.
pub(crate) fn owns_view_as_table(
    view: &View<'_>,
    tenant: u64,
    scope: &str,
    role: u64,
    option: bool,
) -> Result<bool> {
    if !scope.contains('.') || scope.ends_with(".*") {
        return Ok(false);
    }
    let Some(definition) = crate::views::definition(view, scope)? else {
        return Ok(false);
    };
    #[allow(clippy::too_many_arguments)]
    fn check(
        owners: &impl ReadableTable<&'static str, u8>,
        version: u64,
        tenant: u64,
        scope: &str,
        role: u64,
        option: bool,
        creator: Option<u64>,
    ) -> Result<bool> {
        if version >= 45 && has(owners, &key(tenant, &format!("@t:{scope}"), role), option)? {
            return Ok(true);
        }
        // Pre-v45 creator records are indistinguishable from a TABLE grant to the creator.
        // Do not turn such an ambiguous record into a new delegation right.
        if creator != Some(role) {
            return has(owners, &key(tenant, scope, role), option);
        }
        Ok(false)
    }
    match view {
        View::Read(tx, _, _) => {
            let version = tx
                .open_table(FORMAT)
                .map_err(storage)?
                .get("version")
                .map_err(storage)?
                .map_or(1, |v| v.value());
            check(
                &tx.open_table(OWNERS).map_err(storage)?,
                version,
                tenant,
                scope,
                role,
                option,
                definition.role,
            )
        }
        View::Write(tx, _, _) => {
            let version = tx
                .open_table(FORMAT)
                .map_err(storage)?
                .get("version")
                .map_err(storage)?
                .map_or(1, |v| v.value());
            check(
                &tx.open_table(OWNERS).map_err(storage)?,
                version,
                tenant,
                scope,
                role,
                option,
                definition.role,
            )
        }
    }
}

/// Keep the original privilege level when an existing grant is updated, as MO does.
#[allow(clippy::too_many_arguments)]
pub(crate) fn set(
    tx: &WriteTransaction,
    tenant: u64,
    scope: &str,
    table: bool,
    local: bool,
    role: u64,
    grant: bool,
    with_option: bool,
) -> Result<()> {
    let object = if table && scope == "*" {
        "@t:*".to_owned()
    } else if table && scope.ends_with(".*") {
        format!("@t:{scope}")
    } else if !table && (scope == "*" || scope == "*.*") {
        "@d:*".to_owned()
    } else {
        scope.to_owned()
    };
    set_object(tx, tenant, &object, local, role, grant, with_option)
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn set_view(
    tx: &WriteTransaction,
    tenant: u64,
    scope: &str,
    table_alias: bool,
    local: bool,
    role: u64,
    grant: bool,
    with_option: bool,
) -> Result<()> {
    let object = format!("@{}:{scope}", if table_alias { 't' } else { 'v' });
    set_object(tx, tenant, &object, local, role, grant, with_option)?;
    if table_alias && !grant {
        let view = View::Write(tx, tenant, None);
        let creator = crate::views::definition(&view, scope)?.and_then(|v| v.role);
        if creator != Some(role) {
            set_object(tx, tenant, scope, local, role, false, false)?;
        }
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn set_object(
    tx: &WriteTransaction,
    tenant: u64,
    object: &str,
    local: bool,
    role: u64,
    grant: bool,
    with_option: bool,
) -> Result<()> {
    let version = tx
        .open_table(FORMAT)
        .map_err(storage)?
        .get("version")
        .map_err(storage)?
        .map_or(1, |value| value.value());
    let mut owners = tx.open_table(OWNERS).map_err(storage)?;
    let key = key(tenant, object, role);
    let old = owners
        .get(key.as_str())
        .map_err(storage)?
        .map_or(0, |v| v.value());
    if old != 0 && !valid_marker(old, version) {
        return Err(storage("invalid object ownership marker"));
    }
    if grant {
        let origin = if old & 1 == 0 {
            u8::from(local) * 2
        } else {
            old & 2
        };
        owners
            .insert(
                key.as_str(),
                1 | origin | (u8::from(with_option) * 4) | (old & 8),
            )
            .map_err(storage)?;
    } else if old != 0 && (old & 2 != 0) == local {
        let creator = old & 8;
        if creator == 0 {
            owners.remove(key.as_str()).map_err(storage)?;
        } else {
            owners.insert(key.as_str(), creator).map_err(storage)?;
        }
    }
    Ok(())
}

/// Called again in the exact snapshot or write transaction used by the command.
pub(crate) fn authorize(
    view: &View<'_>,
    tenant: u64,
    role: u64,
    command: &Command,
    database: &str,
) -> Result<()> {
    let table = |name: &sqlparser::ast::ObjectName| table_name(name, database);
    let db_of = |name: &str| name.split('.').next().unwrap().to_owned();
    let object = match command {
        Command::Begin(_)
        | Command::Commit
        | Command::Rollback
        | Command::Savepoint(_)
        | Command::ReleaseSavepoint(_)
        | Command::RollbackTo(_)
        | Command::SetAutocommit(_)
        | Command::CreateDatabase(..)
        | Command::MergeDataBranch { .. }
        | Command::DiffDataBranch { .. }
        | Command::CreateSnapshot { .. }
        | Command::DropSnapshot { .. }
        | Command::ShowSnapshots
        | Command::RestoreAccount { .. }
        | Command::RestoreDatabase { .. }
        | Command::RestoreTable { .. }
        | Command::RestoreCluster { .. } => return Ok(()),
        // MO checks CONNECT separately; database ownership alone does not authorize USE.
        Command::Use(_) => return Err(denied()),
        Command::DropDatabase(name, _) => name.clone(),
        Command::Show(false, ..) => database.to_owned(),
        Command::Create(create, ..) => db_of(&table(&create.name)?),
        Command::Alter(name, ..) => db_of(&table(name)?),
        Command::CreateView(name, ..) => db_of(&table(name)?),
        Command::Drop(name, _) => {
            let table = table(name)?;
            match owns(view, tenant, &table, role) {
                Ok(()) => return Ok(()),
                Err(error) if error.code == 20101 && !error.fatal => db_of(&table),
                Err(error) => return Err(error),
            }
        }
        Command::DropView(name, _) => {
            let table = table(name)?;
            db_of(&table)
        }
        Command::Load(load) => table(&load.table)?,
        Command::Insert(insert, _) => table(&insert.table_name)?,
        Command::CreateIndex(name, ..) | Command::DropIndex(name, ..) => table(name)?,
        Command::Truncate(name) => table(name)?,
        Command::Update(statement, _, _, _) => {
            let Statement::Update { table: target, .. } = statement.as_ref() else {
                unreachable!()
            };
            table(relation(target)?)?
        }
        Command::Delete(delete, _) => {
            let FromTable::WithFromKeyword(from) = &delete.from else {
                return Err(denied());
            };
            table(relation(from.first().ok_or_else(denied)?)?)?
        }
        Command::Select(query, _) => {
            let SetExpr::Select(select) = query.body.as_ref() else {
                return Err(denied());
            };
            if select.from.is_empty() {
                return Ok(());
            }
            if select.from.len() != 1 {
                return Err(denied());
            }
            table(relation(&select.from[0])?)?
        }
        _ => return Err(denied()),
    };
    owns(view, tenant, &object, role)
}

pub(crate) fn record(
    tx: &WriteTransaction,
    tenant: u64,
    object: &str,
    role: Option<u64>,
    initialize_format: fn(&WriteTransaction, FormatFeature) -> Result<()>,
) -> Result<()> {
    let Some(role) = role else { return Ok(()) };
    initialize_format(tx, FormatFeature::Creator)?;
    #[cfg(test)]
    checkpoint("before_owner")?;
    tx.open_table(OWNERS)
        .map_err(storage)?
        .insert(key(tenant, object, role).as_str(), 1 | 8)
        .map_err(storage)?;
    let mut format = tx.open_table(FORMAT).map_err(storage)?;
    let version = format
        .get("version")
        .map_err(storage)?
        .map(|v| v.value())
        .unwrap_or(1);
    format.insert("version", version.max(72)).map_err(storage)?;
    #[cfg(test)]
    checkpoint("after_owner")?;
    Ok(())
}

#[cfg(test)]
pub(crate) fn checkpoint(stage: &str) -> Result<()> {
    use std::io::Write;
    if std::env::var("MORS_TEST_OWNERSHIP_FAIL").as_deref() == Ok(stage) {
        return Err(storage(format!("injected ownership failure: {stage}")));
    }
    if std::env::var("MORS_TEST_OWNERSHIP_CRASH").as_deref() == Ok(stage) {
        println!("ownership-checkpoint:{stage}");
        std::io::stdout().flush().unwrap();
        loop {
            std::thread::park();
        }
    }
    Ok(())
}

fn remove_range(tx: &WriteTransaction, start: &str, end: &str, _cancel: &AtomicBool) -> Result<()> {
    let version = tx
        .open_table(FORMAT)
        .map_err(storage)?
        .get("version")
        .map_err(storage)?
        .map(|v| v.value())
        .unwrap_or(1);
    if version < 11 {
        return Ok(());
    }
    // These removals can follow other mutations in an explicit transaction;
    // cancellation cannot return a recoverable error halfway through them.
    tx.open_table(OWNERS)
        .map_err(storage)?
        .retain_in(start..end, |_, _| false)
        .map_err(storage)?;
    Ok(())
}

pub(crate) fn remove_table(
    tx: &WriteTransaction,
    tenant: u64,
    name: &str,
    cancel: &AtomicBool,
) -> Result<()> {
    let object = tenant_key(tenant, name);
    remove_range(tx, &format!("{object}/"), &format!("{object}0"), cancel)?;
    for prefix in ["@v:", "@t:"] {
        let object = tenant_key(tenant, &format!("{prefix}{name}"));
        remove_range(tx, &format!("{object}/"), &format!("{object}0"), cancel)?;
    }
    Ok(())
}

pub(crate) fn remove_database(
    tx: &WriteTransaction,
    tenant: u64,
    name: &str,
    cancel: &AtomicBool,
) -> Result<()> {
    let object = tenant_key(tenant, name);
    remove_range(tx, &format!("{object}."), &format!("{object}0"), cancel)?;
    for prefix in ["@t:", "@v:"] {
        let object = tenant_key(tenant, &format!("{prefix}{name}"));
        remove_range(tx, &format!("{object}."), &format!("{object}0"), cancel)?;
    }
    Ok(())
}

pub(crate) fn remove_tenant(tx: &WriteTransaction, tenant: u64, cancel: &AtomicBool) -> Result<()> {
    remove_range(
        tx,
        &tenant_key(tenant, ""),
        &format!("\x01{tenant:016x}0"),
        cancel,
    )
}

/// Role IDs are globally unique, so an exact suffix cannot remove another role.
pub(crate) fn remove_role(tx: &WriteTransaction, role: u64) -> Result<()> {
    let version = tx
        .open_table(FORMAT)
        .map_err(storage)?
        .get("version")
        .map_err(storage)?
        .map(|v| v.value())
        .unwrap_or(1);
    if version < 11 {
        return Ok(());
    }
    let suffix = format!("/{role:016x}");
    tx.open_table(OWNERS)
        .map_err(storage)?
        .retain_in("".."\u{10ffff}", |key, _| !key.ends_with(&suffix))
        .map_err(storage)?;
    Ok(())
}

pub(crate) fn validate_catalog(
    tx: &WriteTransaction,
    roles: &impl ReadableTable<u64, u64>,
    tenants: &impl ReadableTable<u64, u8>,
    version: u64,
) -> Result<()> {
    if !tx
        .list_tables()
        .map_err(storage)?
        .any(|t| t.name() == OWNERS.name())
    {
        return Err(storage("missing object ownership metadata"));
    }
    let owners = tx.open_table(OWNERS).map_err(storage)?;
    let databases = tx.open_table(DATABASES).map_err(storage)?;
    let catalog = tx.open_table(CATALOG).map_err(storage)?;
    let mut creators = std::collections::BTreeSet::new();
    for entry in owners.iter().map_err(storage)? {
        let (key, marker) = entry.map_err(storage)?;
        let key = key.value();
        let (object_key, role_hex) = key
            .rsplit_once('/')
            .ok_or_else(|| storage("invalid object ownership key"))?;
        let role = u64::from_str_radix(role_hex, 16).map_err(storage)?;
        let (tenant, object) = if let Some(rest) = object_key.strip_prefix('\x01') {
            if rest.len() < 18 || !rest.as_bytes()[..16].is_ascii() || rest.as_bytes()[16] != b'/' {
                return Err(storage("invalid object ownership tenant"));
            }
            let tenant = u64::from_str_radix(&rest[..16], 16).map_err(storage)?;
            if tenant == 0 || format!("{tenant:016x}") != rest[..16] {
                return Err(storage("invalid object ownership tenant"));
            }
            (tenant, &rest[17..])
        } else if version >= 12 {
            (0, object_key)
        } else {
            return Err(storage("invalid object ownership tenant"));
        };
        let view_owner = object.starts_with("@v:");
        let target = object
            .strip_prefix("@t:")
            .or_else(|| object.strip_prefix("@d:"))
            .or_else(|| object.strip_prefix("@v:"))
            .unwrap_or(object);
        let table_view_alias =
            object.starts_with("@t:") && target.contains('.') && !target.ends_with(".*");
        let wildcard = version >= 30
            && (object == "@d:*" || object == "@t:*" || object == "@v:*" || target.ends_with(".*"));
        let parts: Vec<_> = target.split('.').collect();
        let valid_name = parts.iter().all(|part| {
            (wildcard && *part == "*") || ident(part).is_ok_and(|normalized| normalized == *part)
        });
        let exists = match (wildcard, parts.as_slice()) {
            (true, ["*"]) => true,
            (true, [database, "*"]) if object.starts_with("@t:") || view_owner => {
                databases
                    .get(tenant_key(tenant, database).as_str())
                    .map_err(storage)?
                    .map(|v| v.value())
                    == Some(1)
            }
            (false, [_]) => {
                databases
                    .get(object_key)
                    .map_err(storage)?
                    .map(|v| v.value())
                    == Some(1)
            }
            (false, [_, _]) if view_owner || table_view_alias => catalog
                .get(tenant_key(tenant, target).as_str())
                .map_err(storage)?
                .map(|value| serde_json::from_slice::<crate::types::Schema>(value.value()))
                .transpose()
                .map_err(storage)?
                .is_some_and(|schema| schema.view),
            (false, [_, _]) => catalog.get(object_key).map_err(storage)?.is_some(),
            _ => false,
        };
        let marker = marker.value();
        let creator = marker & 8 != 0;
        let creator_valid = !creator
            || (!wildcard && !object.starts_with('@') && creators.insert(object_key.to_owned()));
        let valid_marker = valid_marker(marker, version)
            && (version >= 30 || marker == 1)
            && (!matches!(object, "@t:*" | "@v:*") || marker & 2 == 0)
            && (!(view_owner || table_view_alias) || version >= 45)
            && creator_valid;
        let valid_tenant =
            tenant == 0 || tenants.get(tenant).map_err(storage)?.map(|v| v.value()) == Some(1);
        if format!("{role:016x}") != role_hex
            || !valid_marker
            || !valid_name
            || !exists
            || !valid_tenant
            || !(version >= 30 && role == u64::MAX)
                && roles.get(role).map_err(storage)?.map(|v| v.value()) != Some(tenant)
        {
            return Err(storage("invalid object ownership metadata"));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests;
