//! Persisted role-to-role edges and snapshot-scoped inherited privileges.
use super::*;
use std::collections::{BTreeMap, BTreeSet};

pub(in crate::engine) const EDGES: TableDefinition<&str, &str> =
    TableDefinition::new("role_inheritance_v1");
const MAX_EDGES: usize = 4096;

fn tenant_range(tenant: u64) -> (String, String) {
    if tenant == 0 {
        ("0".to_owned(), "g".to_owned())
    } else {
        (tenant_key(tenant, ""), format!("\x01{tenant:016x}0"))
    }
}

fn walk(
    edges: &impl ReadableTable<&'static str, &'static str>,
    tenant: u64,
    start: u64,
    cancel: &AtomicBool,
) -> Result<Vec<(u64, String)>> {
    let mut seen = BTreeSet::from([start]);
    let mut pending = vec![start];
    let mut found = Vec::new();
    while let Some(id) = pending.pop() {
        check_cancel(cancel)?;
        let prefix = tenant_key(tenant, &format!("{id:016x}/"));
        let end = tenant_key(tenant, &format!("{id:016x}0"));
        for item in edges
            .range(prefix.as_str()..end.as_str())
            .map_err(storage)?
        {
            check_cancel(cancel)?;
            let (key, value) = item.map_err(storage)?;
            let (edge_tenant, grantee, granted) = parse_membership_key(key.value())?;
            if edge_tenant != tenant || grantee != id || !valid_name(value.value()) {
                return Err(storage("invalid role inheritance metadata"));
            }
            if seen.insert(granted) {
                if seen.len() > MAX_EDGES + 1 {
                    return Err(Error::resource("role inheritance traversal exceeds budget"));
                }
                pending.push(granted);
                found.push((granted, value.value().to_owned()));
            }
        }
    }
    Ok(found)
}

pub(super) fn can_grant_role(
    tx: &WriteTransaction,
    tenant: u64,
    active: &[u64],
    target: u64,
    cancel: &AtomicBool,
) -> Result<bool> {
    Ok(grantable_roles(tx, tenant, active, cancel)?.contains(&target))
}

pub(super) fn grantable_roles(
    tx: &WriteTransaction,
    tenant: u64,
    active: &[u64],
    cancel: &AtomicBool,
) -> Result<BTreeSet<u64>> {
    let version = tx.open_table(FORMAT).map_err(storage)?;
    if version
        .get("version")
        .map_err(storage)?
        .map_or(1, |v| v.value())
        < 21
    {
        return Ok(BTreeSet::new());
    }
    let edges = tx.open_table(EDGES).map_err(storage)?;
    let options = tx
        .open_table(super::grant_options::ROLE_OPTIONS)
        .map_err(storage)?;
    let mut seen = BTreeSet::new();
    let mut reachable = BTreeSet::new();
    let mut pending = active.to_vec();
    while let Some(id) = pending.pop() {
        check_cancel(cancel)?;
        if !seen.insert(id) {
            continue;
        }
        if seen.len() > MAX_EDGES + 1 {
            return Err(Error::resource("role grant traversal exceeds budget"));
        }
        let prefix = tenant_key(tenant, &format!("{id:016x}/"));
        let end = tenant_key(tenant, &format!("{id:016x}0"));
        for item in edges
            .range(prefix.as_str()..end.as_str())
            .map_err(storage)?
        {
            check_cancel(cancel)?;
            let (key, value) = item.map_err(storage)?;
            let (edge_tenant, grantee, granted) = parse_membership_key(key.value())?;
            if edge_tenant != tenant || grantee != id || !valid_name(value.value()) {
                return Err(storage("invalid role inheritance metadata"));
            }
            if options
                .get(key.value())
                .map_err(storage)?
                .is_some_and(|v| v.value())
            {
                reachable.insert(granted);
                pending.push(granted);
            }
        }
    }
    Ok(reachable)
}

pub(super) fn initialize(tx: &WriteTransaction) -> Result<()> {
    upgrade_memberships(tx)?;
    tx.open_table(EDGES).map_err(storage)?;
    let mut format = tx.open_table(FORMAT).map_err(storage)?;
    let version = format
        .get("version")
        .map_err(storage)?
        .map(|v| v.value())
        .unwrap_or(1);
    format.insert("version", version.max(14)).map_err(storage)?;
    Ok(())
}

pub(super) fn set(
    tx: &WriteTransaction,
    tenant: u64,
    granted: (u64, &str),
    grantee: (u64, &str),
    grant: bool,
    cancel: &AtomicBool,
) -> Result<()> {
    let key = membership_key(tenant, grantee.0, granted.0);
    let mut edges = tx.open_table(EDGES).map_err(storage)?;
    if grant {
        if granted.0 == grantee.0
            || walk(&edges, tenant, granted.0, cancel)?
                .iter()
                .any(|(id, _)| *id == grantee.0)
        {
            return Err(Error::new(
                4027,
                "HY000",
                format!("cannot grant role {} to {}", granted.1, grantee.1),
            ));
        }
        edges.insert(key.as_str(), granted.1).map_err(storage)?;
    } else {
        edges.remove(key.as_str()).map_err(storage)?;
    }
    #[cfg(test)]
    lifecycle_checkpoint("inheritance_record")?;
    Ok(())
}

pub(super) fn check_budget(tx: &WriteTransaction, tenant: u64, cancel: &AtomicBool) -> Result<()> {
    let edges = tx.open_table(EDGES).map_err(storage)?;
    let (start, end) = tenant_range(tenant);
    for (n, item) in edges
        .range(start.as_str()..end.as_str())
        .map_err(storage)?
        .enumerate()
    {
        item.map_err(storage)?;
        check_cancel(cancel)?;
        if n >= MAX_EDGES {
            return Err(Error::resource("role inheritance exceeds tenant budget"));
        }
    }
    Ok(())
}

pub(super) fn remove_role(tx: &WriteTransaction, tenant: u64, role: u64) -> Result<()> {
    let (start, end) = tenant_range(tenant);
    let prefix = tenant_key(tenant, &format!("{role:016x}/"));
    let suffix = format!("/{role:016x}");
    tx.open_table(EDGES)
        .map_err(storage)?
        .retain_in(start.as_str()..end.as_str(), |key, _| {
            !key.starts_with(&prefix) && !key.ends_with(&suffix)
        })
        .map_err(storage)?;
    Ok(())
}

pub(super) fn remove_tenant(tx: &WriteTransaction, tenant: u64, cancel: &AtomicBool) -> Result<()> {
    let (start, end) = tenant_range(tenant);
    tx.open_table(EDGES)
        .map_err(storage)?
        .retain_in(start.as_str()..end.as_str(), |_, _| {
            cancel.load(Ordering::Acquire)
        })
        .map_err(storage)?;
    check_cancel(cancel)
}

fn inherited(
    view: &View<'_>,
    identity: &UserSessionIdentity,
    cancel: &AtomicBool,
) -> Result<Vec<(u64, String)>> {
    fn get(
        format: &impl ReadableTable<&'static str, u64>,
        edges: impl FnOnce() -> Result<Vec<(u64, String)>>,
    ) -> Result<Vec<(u64, String)>> {
        if format
            .get("version")
            .map_err(storage)?
            .map(|v| v.value())
            .unwrap_or(1)
            < 14
        {
            Ok(Vec::new())
        } else {
            edges()
        }
    }
    match view {
        View::Read(tx, _, _) => get(&tx.open_table(FORMAT).map_err(storage)?, || {
            walk(
                &tx.open_table(EDGES).map_err(storage)?,
                identity.tenant,
                identity.role_id,
                cancel,
            )
        }),
        View::Write(tx, _, _) => get(&tx.open_table(FORMAT).map_err(storage)?, || {
            walk(
                &tx.open_table(EDGES).map_err(storage)?,
                identity.tenant,
                identity.role_id,
                cancel,
            )
        }),
    }
}

fn direct_inherited(
    view: &View<'_>,
    tenant: u64,
    role: u64,
    cancel: &AtomicBool,
) -> Result<Vec<(u64, String)>> {
    fn get(
        format: &impl ReadableTable<&'static str, u64>,
        edges: &impl ReadableTable<&'static str, &'static str>,
        grant_times: Option<&impl ReadableTable<&'static str, u64>>,
        tenant: u64,
        role: u64,
        cancel: &AtomicBool,
    ) -> Result<Vec<(u64, String)>> {
        if format
            .get("version")
            .map_err(storage)?
            .map(|value| value.value())
            .unwrap_or(1)
            < 14
        {
            return Ok(Vec::new());
        }
        let prefix = tenant_key(tenant, &format!("{role:016x}/"));
        let end = tenant_key(tenant, &format!("{role:016x}0"));
        let mut result = Vec::new();
        for entry in edges
            .range(prefix.as_str()..end.as_str())
            .map_err(storage)?
        {
            check_cancel(cancel)?;
            let (key, value) = entry.map_err(storage)?;
            let (stored_tenant, grantee, granted) = parse_membership_key(key.value())?;
            if stored_tenant != tenant || grantee != role || !valid_name(value.value()) {
                return Err(storage("invalid role inheritance metadata"));
            }
            let granted_time = match grant_times {
                Some(table) => table
                    .get(key.value())
                    .map_err(storage)?
                    .map_or(0, |value| value.value()),
                None => 0,
            };
            result.push((granted_time, granted, value.value().to_owned()));
        }
        result.sort_unstable_by_key(|(granted_time, granted, _)| (*granted_time, *granted));
        Ok(result
            .into_iter()
            .map(|(_, granted, name)| (granted, name))
            .collect())
    }
    match view {
        View::Read(tx, _, _) => {
            let version = tx
                .open_table(FORMAT)
                .map_err(storage)?
                .get("version")
                .map_err(storage)?
                .map_or(1, |value| value.value());
            let grant_times = if version >= 74 {
                Some(
                    tx.open_table(super::super::role_rules::GRANT_TIMES)
                        .map_err(storage)?,
                )
            } else {
                None
            };
            get(
                &tx.open_table(FORMAT).map_err(storage)?,
                &tx.open_table(EDGES).map_err(storage)?,
                grant_times.as_ref(),
                tenant,
                role,
                cancel,
            )
        }
        View::Write(tx, _, _) => {
            let version = tx
                .open_table(FORMAT)
                .map_err(storage)?
                .get("version")
                .map_err(storage)?
                .map_or(1, |value| value.value());
            let grant_times = if version >= 74 {
                Some(
                    tx.open_table(super::super::role_rules::GRANT_TIMES)
                        .map_err(storage)?,
                )
            } else {
                None
            };
            get(
                &tx.open_table(FORMAT).map_err(storage)?,
                &tx.open_table(EDGES).map_err(storage)?,
                grant_times.as_ref(),
                tenant,
                role,
                cancel,
            )
        }
    }
}

/// Primary, direct secondary and inherited roles in MO's breadth-first order.
pub(super) fn rewrite_roles(
    view: &View<'_>,
    identity: &UserSessionIdentity,
    secondary: bool,
    cancel: &AtomicBool,
) -> Result<Vec<UserSessionIdentity>> {
    let mut result = vec![identity.clone()];
    let mut seen = BTreeSet::from([identity.role_id]);
    if secondary {
        for role in super::rewrite_direct_roles(view, identity, cancel)? {
            if seen.insert(role.role_id) {
                result.push(role);
            }
        }
    }
    let mut index = 0;
    while index < result.len() {
        check_cancel(cancel)?;
        let current = result[index].clone();
        for (role_id, name) in direct_inherited(view, identity.tenant, current.role_id, cancel)? {
            if seen.insert(role_id) {
                if seen.len() > MAX_EDGES + 1 {
                    return Err(Error::resource("secondary role traversal exceeds budget"));
                }
                let mut role = identity.clone();
                role.role_id = role_id;
                role.role = name;
                result.push(role);
            }
        }
        index += 1;
    }
    Ok(result)
}

pub(super) fn management_allowed(
    view: &View<'_>,
    identity: &UserSessionIdentity,
    privilege: crate::account_privileges::Privilege,
    cancel: &AtomicBool,
) -> Result<bool> {
    if account_all_allowed(view, identity, cancel)? {
        return Ok(true);
    }
    if crate::account_privileges::allows(view, identity.tenant, identity.role_id, privilege)? {
        return Ok(true);
    }
    for (role, _) in inherited(view, identity, cancel)? {
        if crate::account_privileges::allows(view, identity.tenant, role, privilege)? {
            return Ok(true);
        }
    }
    Ok(false)
}

pub(super) fn account_all_allowed(
    view: &View<'_>,
    identity: &UserSessionIdentity,
    cancel: &AtomicBool,
) -> Result<bool> {
    for role in std::iter::once(identity.role_id).chain(
        inherited(view, identity, cancel)?
            .into_iter()
            .map(|(id, _)| id),
    ) {
        check_cancel(cancel)?;
        if crate::database_privileges::allows(
            view,
            identity.tenant,
            "",
            role,
            crate::database_privileges::Privilege::AccountAll,
        )? {
            return Ok(true);
        }
    }
    Ok(false)
}

pub(super) fn can_grant_scoped_privilege(
    tx: &WriteTransaction,
    identity: &UserSessionIdentity,
    scope: &str,
    privilege: crate::database_privileges::Privilege,
    cancel: &AtomicBool,
) -> Result<bool> {
    let view = View::Write(tx, identity.tenant, None);
    let permitted =
        |role| -> Result<bool> {
            Ok(crate::database_privileges::can_grant(
                &view,
                identity.tenant,
                scope,
                role,
                privilege,
            )? || (!privilege.is_account()
                && crate::ownership::allows(&view, identity.tenant, scope, role, false, false)?)
                || (privilege.is_account()
                    && crate::database_privileges::can_grant(
                        &view,
                        identity.tenant,
                        "",
                        role,
                        crate::database_privileges::Privilege::AccountAll,
                    )?)
                || (!privilege.is_account()
                    && crate::database_privileges::can_grant(
                        &view,
                        identity.tenant,
                        scope,
                        role,
                        crate::database_privileges::Privilege::DatabaseAll,
                    )?))
        };
    if permitted(identity.role_id)? {
        return Ok(true);
    }
    let roles: Vec<u64> = if privilege.is_account() {
        grantable_roles(tx, identity.tenant, &[identity.role_id], cancel)?
            .into_iter()
            .collect()
    } else {
        inherited(&view, identity, cancel)?
            .into_iter()
            .map(|(role, _)| role)
            .collect()
    };
    for role in roles {
        if permitted(role)? {
            return Ok(true);
        }
    }
    Ok(false)
}

pub(super) fn can_grant_table(
    view: &View<'_>,
    identity: &UserSessionIdentity,
    scope: &str,
    bit: u8,
    cancel: &AtomicBool,
) -> Result<bool> {
    let roles = std::iter::once(identity.role_id).chain(
        inherited(view, identity, cancel)?
            .into_iter()
            .map(|(role, _)| role),
    );
    for role in roles {
        check_cancel(cancel)?;
        if crate::table_privileges::allows_all(view, identity.tenant, scope, role, true)?
            || crate::ownership::owns_table(view, identity.tenant, scope, role)?
            || (bit != crate::table_privileges::ALL
                && crate::table_privileges::allows_option(view, identity.tenant, scope, role, bit)?)
        {
            return Ok(true);
        }
    }
    Ok(false)
}

pub(super) fn can_grant_view(
    view: &View<'_>,
    identity: &UserSessionIdentity,
    scope: &str,
    table_alias: bool,
    cancel: &AtomicBool,
) -> Result<bool> {
    let roles = std::iter::once(identity.role_id).chain(
        inherited(view, identity, cancel)?
            .into_iter()
            .map(|(role, _)| role),
    );
    for role in roles {
        check_cancel(cancel)?;
        if crate::views::allows_option(view, identity.tenant, scope, role)?
            || (!table_alias
                && crate::ownership::allows_view(view, identity.tenant, scope, role, false)?)
            || crate::ownership::owns_view_as_table(view, identity.tenant, scope, role, false)?
        {
            return Ok(true);
        }
    }
    Ok(false)
}

pub(super) fn can_grant_view_ownership(
    view: &View<'_>,
    identity: &UserSessionIdentity,
    scope: &str,
    table_alias: bool,
    cancel: &AtomicBool,
) -> Result<bool> {
    let roles = std::iter::once(identity.role_id).chain(
        inherited(view, identity, cancel)?
            .into_iter()
            .map(|(role, _)| role),
    );
    for role in roles {
        check_cancel(cancel)?;
        if (!table_alias
            && crate::ownership::allows_view(view, identity.tenant, scope, role, true)?)
            || crate::ownership::owns_view_as_table(view, identity.tenant, scope, role, true)?
        {
            return Ok(true);
        }
    }
    Ok(false)
}

pub(super) fn can_grant_ownership(
    view: &View<'_>,
    identity: &UserSessionIdentity,
    scope: &str,
    table: bool,
    cancel: &AtomicBool,
) -> Result<bool> {
    let roles = std::iter::once(identity.role_id).chain(
        inherited(view, identity, cancel)?
            .into_iter()
            .map(|(role, _)| role),
    );
    for role in roles {
        check_cancel(cancel)?;
        if crate::ownership::allows(view, identity.tenant, scope, role, table, true)? {
            return Ok(true);
        }
    }
    Ok(false)
}

pub(super) fn may_create(
    view: &View<'_>,
    identity: &UserSessionIdentity,
    cancel: &AtomicBool,
) -> Result<()> {
    if account_all_allowed(view, identity, cancel)? {
        return Ok(());
    }
    if identity.role_id == PUBLIC_ROLE_ID {
        return Err(denied());
    }
    let mut candidates = vec![(identity.role_id, identity.role.clone())];
    candidates.extend(inherited(view, identity, cancel)?);
    fn permitted(
        roles: &impl ReadableTable<&'static str, &'static [u8]>,
        tenant: u64,
        candidates: &[(u64, String)],
        cancel: &AtomicBool,
    ) -> Result<bool> {
        for (index, (id, name)) in candidates.iter().enumerate() {
            if index == 0 {
                let (role, _) = super::rename::role_by_id(roles, tenant, *id, name, Some(cancel))?;
                if role.create_database {
                    return Ok(true);
                }
                continue;
            }
            let key = tenant_key(tenant, name);
            let value = roles
                .get(key.as_str())
                .map_err(storage)?
                .ok_or_else(|| storage("missing inherited role"))?;
            let role: Role = decode(value.value())?;
            if role.id != *id {
                return Err(storage("inherited role ID mismatch"));
            }
            if role.create_database {
                return Ok(true);
            }
        }
        Ok(false)
    }
    let yes = match view {
        View::Read(tx, _, _) => permitted(
            &tx.open_table(ROLES).map_err(storage)?,
            identity.tenant,
            &candidates,
            cancel,
        )?,
        View::Write(tx, _, _) => permitted(
            &tx.open_table(ROLES).map_err(storage)?,
            identity.tenant,
            &candidates,
            cancel,
        )?,
    };
    if yes { Ok(()) } else { Err(denied()) }
}

pub(super) fn authorize_snapshot_select(
    view: &View<'_>,
    identity: &UserSessionIdentity,
    scope: &str,
    cancel: &AtomicBool,
) -> Result<()> {
    let roles = std::iter::once(identity.role_id).chain(
        inherited(view, identity, cancel)?
            .into_iter()
            .map(|(role, _)| role),
    );
    for role in roles {
        check_cancel(cancel)?;
        if crate::table_privileges::allows(
            view,
            identity.tenant,
            scope,
            role,
            crate::table_privileges::SELECT,
        )? || crate::ownership::owns_table(view, identity.tenant, scope, role)?
        {
            return Ok(());
        }
    }
    Err(denied())
}

/// MO also permits reading a supported single-source view when the active role
/// owns, or holds ALL on, its ultimate base table. Ordinary SELECT is not enough.
fn view_base_owner_or_all(
    view: &View<'_>,
    tenant: u64,
    name: &str,
    role: u64,
    cancel: &AtomicBool,
) -> Result<bool> {
    let mut source = name.to_owned();
    for _ in 0..32 {
        check_cancel(cancel)?;
        let Some(definition) = crate::views::definition(view, &source)? else {
            return Ok(crate::ownership::owns_table(view, tenant, &source, role)?
                || crate::table_privileges::allows_all(view, tenant, &source, role, false)?);
        };
        let command = crate::sql::compile_stored(&definition.sql, false)
            .map_err(|_| storage("invalid stored view query"))?;
        let crate::sql::Command::Select(query, _) = &command else {
            return Ok(false);
        };
        let sqlparser::ast::SetExpr::Select(select) = query.body.as_ref() else {
            return Ok(false);
        };
        if select.from.len() != 1 || !select.from[0].joins.is_empty() {
            return Ok(false);
        }
        let Some((name, crate::table_privileges::SELECT)) =
            crate::table_privileges::target(&command, &definition.database)?
        else {
            return Ok(false);
        };
        source = name;
    }
    Ok(false)
}

pub(super) fn authorize(
    view: &View<'_>,
    identity: &UserSessionIdentity,
    command: &crate::sql::Command,
    database: &str,
    cancel: &AtomicBool,
) -> Result<()> {
    // Fixed MO's ordinary table CLONE writes the target directly. It does not
    // add LIKE's target CREATE TABLE check or require SELECT on the source.
    if matches!(command, crate::sql::Command::Create(create, ..) if create.clone.is_some()) {
        return Ok(());
    }
    let authorize_role = |role, inherited: bool| -> Result<()> {
        if let Some((name, crate::table_privileges::SELECT)) =
            crate::table_privileges::target(command, database)?
            && crate::views::definition(view, &name)?.is_some()
        {
            return if crate::ownership::allows_view(view, identity.tenant, &name, role, false)?
                || crate::views::allows(view, identity.tenant, &name, role)?
                || view_base_owner_or_all(view, identity.tenant, &name, role, cancel)?
            {
                Ok(())
            } else {
                Err(denied())
            };
        }
        // Ownership for USE and DROP DATABASE applies to active/direct roles;
        // inherited CONNECT is still an independent account privilege.
        if !inherited
            || !matches!(
                command,
                crate::sql::Command::Use(_) | crate::sql::Command::DropDatabase(..)
            )
        {
            match crate::ownership::authorize(view, identity.tenant, role, command, database) {
                Ok(()) => return Ok(()),
                Err(error) if error.code == 20101 && !error.fatal => (),
                Err(error) => return Err(error),
            }
        }
        use crate::database_privileges::Privilege;
        let privilege = match command {
            crate::sql::Command::Create(create, ..) => {
                let table = crate::schema::table_name(&create.name, database)?;
                Some((
                    Privilege::CreateTable,
                    table.split('.').next().unwrap().to_owned(),
                ))
            }
            crate::sql::Command::Alter(name, ..) => {
                let table = crate::schema::table_name(name, database)?;
                Some((
                    Privilege::AlterTable,
                    table.split('.').next().unwrap().to_owned(),
                ))
            }
            crate::sql::Command::CreateView(name, ..) => {
                let name = crate::schema::table_name(name, database)?;
                Some((
                    Privilege::CreateView,
                    name.split('.').next().unwrap().to_owned(),
                ))
            }
            crate::sql::Command::CreateDataBranch { .. }
            | crate::sql::Command::MergeDataBranch { .. }
            | crate::sql::Command::DiffDataBranch { .. }
            | crate::sql::Command::CreateSnapshot { .. }
            | crate::sql::Command::DropSnapshot { .. }
            | crate::sql::Command::ShowSnapshots
            | crate::sql::Command::RestoreAccount { .. }
            | crate::sql::Command::RestoreDatabase { .. }
            | crate::sql::Command::RestoreTable { .. }
            | crate::sql::Command::RestoreCluster { .. } => {
                Some((Privilege::AccountAll, String::new()))
            }
            crate::sql::Command::DropDatabase(..) => Some((Privilege::DropDatabase, String::new())),
            crate::sql::Command::Drop(name, _) => {
                let table = crate::schema::table_name(name, database)?;
                Some((
                    Privilege::DropTable,
                    table.split('.').next().unwrap().to_owned(),
                ))
            }
            crate::sql::Command::DropView(name, _) => {
                let name = crate::schema::table_name(name, database)?;
                Some((
                    Privilege::DropView,
                    name.split('.').next().unwrap().to_owned(),
                ))
            }
            crate::sql::Command::Use(_) => Some((Privilege::Connect, String::new())),
            crate::sql::Command::Show(true, ..) => Some((Privilege::ShowDatabases, String::new())),
            crate::sql::Command::Show(false, ..) => {
                Some((Privilege::ShowTables, database.to_owned()))
            }
            _ => None,
        };
        if let Some((privilege, scope)) = privilege
            && ((role == PUBLIC_ROLE_ID && privilege == Privilege::Connect)
                || crate::database_privileges::allows(
                    view,
                    identity.tenant,
                    &scope,
                    role,
                    privilege,
                )?
                || (privilege.is_account()
                    && crate::database_privileges::allows(
                        view,
                        identity.tenant,
                        "",
                        role,
                        Privilege::AccountAll,
                    )?)
                || (!privilege.is_account()
                    && crate::database_privileges::allows(
                        view,
                        identity.tenant,
                        &scope,
                        role,
                        Privilege::DatabaseAll,
                    )?))
        {
            return Ok(());
        }
        if let Some((table, bit)) = crate::table_privileges::target(command, database)?
            && crate::table_privileges::allows(view, identity.tenant, &table, role, bit)?
        {
            return Ok(());
        }
        if let crate::sql::Command::Truncate(name) = command {
            let table = crate::schema::table_name(name, database)?;
            if crate::table_privileges::allows_all(view, identity.tenant, &table, role, false)? {
                return Ok(());
            }
        }
        if let crate::sql::Command::CreateIndex(name, ..)
        | crate::sql::Command::DropIndex(name, ..) = command
        {
            let table = crate::schema::table_name(name, database)?;
            if crate::table_privileges::allows_all(view, identity.tenant, &table, role, false)?
                || crate::table_privileges::allows(
                    view,
                    identity.tenant,
                    &table,
                    role,
                    crate::table_privileges::INDEX,
                )?
            {
                return Ok(());
            }
        }
        Err(denied())
    };
    match authorize_role(identity.role_id, false) {
        Ok(()) => return Ok(()),
        Err(error) if error.code == 20101 && !error.fatal => {}
        Err(error) => return Err(error),
    }
    for (role, _) in inherited(view, identity, cancel)? {
        match authorize_role(role, true) {
            Ok(()) => return Ok(()),
            Err(error) if error.code == 20101 && !error.fatal => {}
            Err(error) => return Err(error),
        }
    }
    Err(denied())
}

fn validate_acyclic(graph: &BTreeMap<u64, Vec<u64>>) -> Result<()> {
    let mut degrees = BTreeMap::<u64, usize>::new();
    for (from, targets) in graph {
        degrees.entry(*from).or_default();
        for target in targets {
            *degrees.entry(*target).or_default() += 1;
        }
    }
    let mut ready: Vec<u64> = degrees
        .iter()
        .filter_map(|(&id, &degree)| (degree == 0).then_some(id))
        .collect();
    let mut visited = 0;
    while let Some(id) = ready.pop() {
        visited += 1;
        for next in graph.get(&id).into_iter().flatten() {
            let degree = degrees
                .get_mut(next)
                .ok_or_else(|| storage("invalid role graph"))?;
            *degree -= 1;
            if *degree == 0 {
                ready.push(*next);
            }
        }
    }
    if visited != degrees.len() {
        return Err(storage("cyclic role inheritance metadata"));
    }
    Ok(())
}

pub(super) fn validate(
    tx: &WriteTransaction,
    role_ids: &impl ReadableTable<u64, u64>,
    roles: &impl ReadableTable<&'static str, &'static [u8]>,
) -> Result<()> {
    let edges = tx.open_table(EDGES).map_err(storage)?;
    let mut current = None;
    let mut graph = BTreeMap::<u64, Vec<u64>>::new();
    let mut count = 0;
    for item in edges.iter().map_err(storage)? {
        let (key, value) = item.map_err(storage)?;
        let (tenant, grantee, granted) = parse_membership_key(key.value())?;
        if current.is_some_and(|v| v != tenant) {
            validate_acyclic(&graph)?;
            graph.clear();
            count = 0;
        }
        current = Some(tenant);
        count += 1;
        if count > MAX_EDGES
            || !valid_name(value.value())
            || role_ids.get(grantee).map_err(storage)?.map(|v| v.value()) != Some(tenant)
            || role_ids.get(granted).map_err(storage)?.map(|v| v.value()) != Some(tenant)
        {
            return Err(storage("invalid role inheritance metadata"));
        }
        let role_key = tenant_key(tenant, value.value());
        let role = roles
            .get(role_key.as_str())
            .map_err(storage)?
            .ok_or_else(|| storage("missing inherited role"))?;
        if decode::<Role>(role.value())?.id != granted {
            return Err(storage("inherited role ID mismatch"));
        }
        graph.entry(grantee).or_default().push(granted);
    }
    validate_acyclic(&graph)
}

pub(super) fn table_present(tables: &[String]) -> bool {
    tables.iter().any(|name| name == EDGES.name())
}
