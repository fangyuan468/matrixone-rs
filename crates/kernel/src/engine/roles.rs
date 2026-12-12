//! Narrow role/user catalog. All mutations and authorization checks use the transaction view.
use super::*;
use crate::kv::{ReadTransaction, TableDefinition};
use serde::{Deserialize, Serialize};

#[path = "role_grant_options.rs"]
mod grant_options;
#[path = "role_inheritance.rs"]
mod inheritance;
#[path = "role_rename.rs"]
mod rename;

pub(super) use grant_options::{ROLE_OPTIONS, USER_OPTIONS};
pub(super) use inheritance::EDGES;

pub(super) const ROLES: TableDefinition<&str, &[u8]> = TableDefinition::new("roles_v1");
pub(super) const USERS: TableDefinition<&str, &[u8]> = TableDefinition::new("users_v1");
const RETIRED_ROLES: TableDefinition<u64, u64> = TableDefinition::new("retired_role_ids_v1");
pub(super) const MEMBERSHIPS: TableDefinition<&str, bool> =
    TableDefinition::new("role_memberships_v1");
const VALIDATION_IDS: TableDefinition<u64, u64> = TableDefinition::new("role_validation_ids_tmp");
const VALIDATION_ROLES: TableDefinition<u64, u64> =
    TableDefinition::new("role_validation_roles_tmp");
const VALIDATION_USERS: TableDefinition<u64, u64> =
    TableDefinition::new("role_validation_users_tmp");
pub(super) const PUBLIC_ROLE_ID: u64 = u64::MAX;
// Ordinary principal IDs start at 1. Reserve 0 for the single initial admin
// of a non-system tenant; the external catalog still exposes that admin as 2.
pub(super) const ACCOUNT_ADMIN_MEMBERSHIP_ID: u64 = 0;
pub(super) const ACCOUNT_ADMIN_MEMBERSHIP_FORMAT: u64 = 77;
const MAX_RECORD: usize = 4096;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Role {
    pub(super) id: u64,
    pub(super) create_database: bool,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct User {
    pub(super) id: u64,
    pub(super) role: String,
    pub(super) role_id: u64,
    pub(super) verifier: [u8; 20],
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) host: Option<String>,
}

// The initial administrator has a verifier and memberships but no ordinary
// USERS row or default custom role. Only explicit restricted-role logins use
// this projection for that administrator.
struct RoleSubject {
    id: u64,
    default_role: Option<(String, u64)>,
    verifier: [u8; 20],
}

impl RoleSubject {
    fn has_default(&self, name: &str, id: u64) -> bool {
        self.default_role
            .as_ref()
            .is_some_and(|(role, role_id)| role == name && *role_id == id)
    }
}

fn role_subject(view: &View<'_>, user: &str, version: u64) -> Result<Option<RoleSubject>> {
    let table = |definition| match view {
        View::Read(tx, _, _) => tx.open_table(definition).map_err(storage),
        View::Write(tx, _, _) => tx.open_table(definition).map_err(storage),
    };
    let tenant = view.tenant();
    let key = tenant_key(tenant, user);
    if version >= 10
        && let Some(value) = table(USERS)?.get(key.as_str()).map_err(storage)?
    {
        let record: User = decode(value.value())?;
        return Ok(Some(RoleSubject {
            id: record.id,
            default_role: Some((record.role, record.role_id)),
            verifier: record.verifier,
        }));
    }
    if tenant == 0 || version < 8 {
        return Ok(None);
    }
    let admins = table(accounts::ADMINS)?;
    let Some(digest) = admins.get(key.as_str()).map_err(storage)? else {
        return Ok(None);
    };
    Ok(Some(RoleSubject {
        id: ACCOUNT_ADMIN_MEMBERSHIP_ID,
        default_role: None,
        verifier: digest
            .value()
            .try_into()
            .map_err(|_| storage("invalid internal account verifier"))?,
    }))
}

/// Trusted internal identity, never accepted directly from an SQL client.
#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UserSessionIdentity {
    pub tenant: u64,
    pub user: String,
    pub user_id: u64,
    pub role: String,
    pub role_id: u64,
}

/// The verifier is sensitive and must only be sent to trusted authentication code.
pub struct InternalUserIdentity {
    pub session: UserSessionIdentity,
    pub verifier: [u8; 20],
}

pub(super) fn denied() -> Error {
    Error::new(
        20101,
        "HY000",
        "internal error: do not have privilege to execute the statement",
    )
}

pub(super) type Actor<'a> = Option<(&'a UserSessionIdentity, bool, &'a AtomicBool)>;

pub(super) fn rewrite_roles(
    view: &View<'_>,
    identity: &UserSessionIdentity,
    secondary: bool,
    cancel: &AtomicBool,
) -> Result<Vec<UserSessionIdentity>> {
    inheritance::rewrite_roles(view, identity, secondary, cancel)
}

#[derive(Clone, Copy)]
pub(super) enum AccountPrivilege {
    Management(crate::account_privileges::Privilege),
    Scoped(crate::database_privileges::Privilege),
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum OwnershipObject {
    Account,
    Database,
    Table,
    View,
    Function,
}

pub(super) fn check_management(
    tx: &WriteTransaction,
    tenant: u64,
    actor: Actor<'_>,
    privilege: crate::account_privileges::Privilege,
) -> Result<()> {
    if has_management(tx, tenant, actor, privilege)? {
        Ok(())
    } else {
        Err(denied())
    }
}

fn has_management(
    tx: &WriteTransaction,
    tenant: u64,
    actor: Actor<'_>,
    privilege: crate::account_privileges::Privilege,
) -> Result<bool> {
    let view = View::Write(tx, tenant, None);
    view.check_tenant()?;
    let Some((identity, secondary, cancel)) = actor else {
        return Ok(true);
    };
    if identity.tenant != tenant {
        return Err(denied());
    }
    check(&view, identity, false, secondary, cancel)?;
    if inheritance::management_allowed(&view, identity, privilege, cancel)? {
        return Ok(true);
    }
    if secondary {
        for role in direct_roles(&view, identity, cancel)? {
            if inheritance::management_allowed(&view, &role, privilege, cancel)? {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

fn has_account_all(tx: &WriteTransaction, tenant: u64, actor: Actor<'_>) -> Result<bool> {
    let Some((identity, secondary, cancel)) = actor else {
        return Ok(true);
    };
    let view = View::Write(tx, tenant, None);
    view.check_tenant()?;
    if identity.tenant != tenant {
        return Err(denied());
    }
    check(&view, identity, false, secondary, cancel)?;
    if inheritance::account_all_allowed(&view, identity, cancel)? {
        return Ok(true);
    }
    if secondary {
        for role in direct_roles(&view, identity, cancel)? {
            if inheritance::account_all_allowed(&view, &role, cancel)? {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

fn check_manage_grants_option(tx: &WriteTransaction, tenant: u64, actor: Actor<'_>) -> Result<()> {
    let Some((identity, secondary, cancel)) = actor else {
        return Ok(());
    };
    let view = View::Write(tx, tenant, None);
    view.check_tenant()?;
    if identity.tenant != tenant {
        return Err(denied());
    }
    check(&view, identity, false, secondary, cancel)?;
    let mut active = vec![identity.role_id];
    if secondary {
        active.extend(
            direct_roles(&view, identity, cancel)?
                .into_iter()
                .map(|role| role.role_id),
        );
    }
    let inherited = inheritance::grantable_roles(tx, tenant, &active, cancel)?;
    for role in active.into_iter().chain(inherited) {
        check_cancel(cancel)?;
        if crate::account_privileges::allows(
            &view,
            tenant,
            role,
            crate::account_privileges::Privilege::ManageGrantsOption,
        )? || crate::database_privileges::can_grant(
            &view,
            tenant,
            "",
            role,
            crate::database_privileges::Privilege::AccountAll,
        )? {
            return Ok(());
        }
    }
    Err(denied())
}

fn check_account_management_grant(
    tx: &WriteTransaction,
    tenant: u64,
    actor: Actor<'_>,
    privilege: crate::account_privileges::Privilege,
) -> Result<()> {
    let Some((identity, secondary, cancel)) = actor else {
        return Ok(());
    };
    let view = View::Write(tx, tenant, None);
    view.check_tenant()?;
    if identity.tenant != tenant {
        return Err(denied());
    }
    check(&view, identity, false, secondary, cancel)?;
    match check_scoped_privilege_grant(
        tx,
        tenant,
        actor,
        "",
        crate::database_privileges::Privilege::AccountAll,
    ) {
        Ok(()) => return Ok(()),
        Err(error) if error.code == 20101 && !error.fatal => (),
        Err(error) => return Err(error),
    }
    let mut active = vec![identity.role_id];
    if secondary {
        active.extend(
            direct_roles(&view, identity, cancel)?
                .into_iter()
                .map(|role| role.role_id),
        );
    }
    let inherited = inheritance::grantable_roles(tx, tenant, &active, cancel)?;
    for role in active.into_iter().chain(inherited) {
        check_cancel(cancel)?;
        if crate::account_privileges::can_grant(&view, tenant, role, privilege)? {
            return Ok(());
        }
    }
    Err(denied())
}

fn check_scoped_privilege_grant(
    tx: &WriteTransaction,
    tenant: u64,
    actor: Actor<'_>,
    scope: &str,
    privilege: crate::database_privileges::Privilege,
) -> Result<()> {
    let Some((identity, secondary, cancel)) = actor else {
        return Ok(());
    };
    let view = View::Write(tx, tenant, None);
    view.check_tenant()?;
    if identity.tenant != tenant {
        return Err(denied());
    }
    check(&view, identity, false, secondary, cancel)?;
    if inheritance::can_grant_scoped_privilege(tx, identity, scope, privilege, cancel)? {
        return Ok(());
    }
    if secondary {
        if identity.role_id != PUBLIC_ROLE_ID {
            let public = select(&view, identity, "public", cancel)?;
            if inheritance::can_grant_scoped_privilege(tx, &public, scope, privilege, cancel)? {
                return Ok(());
            }
        }
        for role in direct_roles(&view, identity, cancel)? {
            if inheritance::can_grant_scoped_privilege(tx, &role, scope, privilege, cancel)? {
                return Ok(());
            }
        }
    }
    Err(denied())
}

fn check_table_grant(
    tx: &WriteTransaction,
    tenant: u64,
    actor: Actor<'_>,
    scope: &str,
    bits: u8,
    view_object: bool,
    table_alias: bool,
) -> Result<()> {
    let Some((identity, secondary, cancel)) = actor else {
        return Ok(());
    };
    let view = View::Write(tx, tenant, None);
    view.check_tenant()?;
    if identity.tenant != tenant {
        return Err(denied());
    }
    check(&view, identity, false, secondary, cancel)?;
    let can_grant = |identity: &UserSessionIdentity, bit| {
        if view_object {
            inheritance::can_grant_view(&view, identity, scope, table_alias, cancel)
        } else {
            inheritance::can_grant_table(&view, identity, scope, bit, cancel)
        }
    };
    for bit in [
        crate::table_privileges::SELECT,
        crate::table_privileges::INSERT,
        crate::table_privileges::UPDATE,
        crate::table_privileges::DELETE,
        crate::table_privileges::TRUNCATE,
        crate::table_privileges::REFERENCE,
        crate::table_privileges::INDEX,
        crate::table_privileges::ALL,
    ] {
        if bits & bit == 0 {
            continue;
        }
        let mut permitted = can_grant(identity, bit)?;
        if secondary && !permitted {
            if identity.role_id != PUBLIC_ROLE_ID {
                let public = select(&view, identity, "public", cancel)?;
                permitted = can_grant(&public, bit)?;
            }
            for role in direct_roles(&view, identity, cancel)? {
                if permitted {
                    break;
                }
                permitted = can_grant(&role, bit)?;
            }
        }
        if !permitted {
            return Err(denied());
        }
    }
    Ok(())
}

fn check_role_grants(
    tx: &WriteTransaction,
    tenant: u64,
    actor: Actor<'_>,
    roles: &[(u64, String)],
) -> Result<()> {
    let Some((identity, secondary, cancel)) = actor else {
        return Ok(());
    };
    let view = View::Write(tx, tenant, None);
    view.check_tenant()?;
    if identity.tenant != tenant {
        return Err(denied());
    }
    check(&view, identity, false, secondary, cancel)?;
    let version = tx
        .open_table(FORMAT)
        .map_err(storage)?
        .get("version")
        .map_err(storage)?
        .map_or(1, |v| v.value());
    if version < 21 {
        return Err(denied());
    }
    let mut active = vec![identity.role_id];
    if secondary {
        active.extend(
            direct_roles(&view, identity, cancel)?
                .into_iter()
                .map(|role| role.role_id),
        );
    }
    active.sort_unstable();
    active.dedup();
    for (role, _) in roles {
        check_cancel(cancel)?;
        if active.contains(role) && grant_options::direct(tx, tenant, identity.user_id, *role)? {
            continue;
        }
        if !inheritance::can_grant_role(tx, tenant, &active, *role, cancel)? {
            return Err(denied());
        }
    }
    Ok(())
}

fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 128
        && name
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'_')
}

fn valid_user_name(name: &str) -> bool {
    !name.is_empty()
        && name.chars().count() <= 300
        && name.trim() == name
        && !name
            .chars()
            .any(|c| c.is_control() || matches!(c, ':' | '#' | ' ' | '\t' | '`' | '"' | '\''))
}

fn invalid_user_name(name: &str) -> Error {
    let message = if name.is_empty() || name.contains([':', '#']) {
        format!("internal error: the name \"{name}\" is invalid")
    } else if name.chars().count() > 300 {
        format!("internal error: get the id of user {name} failed")
    } else {
        "internal error: invalid input".to_owned()
    };
    Error::new(20101, "HY000", message)
}

fn reserved_role(name: &str) -> bool {
    matches!(name, "public" | "accountadmin" | "moadmin")
}

pub(super) fn decode<T: serde::de::DeserializeOwned>(value: &[u8]) -> Result<T> {
    if value.len() > MAX_RECORD {
        return Err(storage("role catalog record exceeds size limit"));
    }
    serde_json::from_slice(value).map_err(storage)
}

// MO reserves 0/1/2 for the built-in role and administrator identities. The
// persisted allocator starts at 1, so its external catalog ID is shifted by 2.
pub(super) fn catalog_id(id: u64) -> Result<i64> {
    let id = id
        .checked_add(2)
        .ok_or_else(|| Error::unsupported("principal ID cannot be represented in the catalog"))?;
    i64::try_from(id)
        .map_err(|_| Error::unsupported("principal ID cannot be represented in the catalog"))
}

fn initialize(tx: &WriteTransaction, tenant: u64) -> Result<()> {
    if tenant == 0 {
        accounts::initialize_empty_directory(tx)?;
        crate::ownership::initialize(tx)?;
        tx.open_table(RETIRED_ROLES).map_err(storage)?;
    } else {
        View::Write(tx, tenant, None).check_tenant()?;
        let version = tx
            .open_table(FORMAT)
            .map_err(storage)?
            .get("version")
            .map_err(storage)?
            .map(|v| v.value())
            .unwrap_or(1);
        if version < 8 {
            return Err(Error::unsupported("roles require an existing account"));
        }
        let start = tenant_key(tenant, "");
        let end = format!("\x01{tenant:016x}0");
        if tx
            .open_table(accounts::ADMINS)
            .map_err(storage)?
            .range(start.as_str()..end.as_str())
            .map_err(storage)?
            .next()
            .transpose()
            .map_err(storage)?
            .is_none()
        {
            return Err(Error::unsupported("roles require an existing account"));
        }
    }
    tx.open_table(ROLES).map_err(storage)?;
    tx.open_table(USERS).map_err(storage)?;
    let mut format = tx.open_table(FORMAT).map_err(storage)?;
    if format.get("last_principal_id").map_err(storage)?.is_none() {
        format.insert("last_principal_id", 0).map_err(storage)?;
    }
    let version = format
        .get("version")
        .map_err(storage)?
        .map(|v| v.value())
        .unwrap_or(1);
    format
        .insert("version", version.max(if tenant == 0 { 12 } else { 10 }))
        .map_err(storage)?;
    Ok(())
}

pub(super) fn initialize_system_catalog(tx: &WriteTransaction) -> Result<()> {
    initialize(tx, 0)?;
    inheritance::initialize(tx)?;
    crate::database_privileges::initialize_display(tx)
}

pub(super) fn prepare_privilege_cache_format(tx: &WriteTransaction) -> Result<()> {
    initialize(tx, 0)?;
    grant_options::initialize(tx)
}

fn prepare_account_options_format(tx: &WriteTransaction) -> Result<()> {
    prepare_privilege_cache_format(tx)?;
    crate::table_privileges::initialize_all(tx)?;
    crate::account_privileges::initialize_options(tx)?;
    let mut format = tx.open_table(FORMAT).map_err(storage)?;
    let version = format
        .get("version")
        .map_err(storage)?
        .map_or(1, |v| v.value());
    format.insert("version", version.max(29)).map_err(storage)?;
    Ok(())
}

pub(super) fn prepare_view_objects_format(tx: &WriteTransaction) -> Result<()> {
    prepare_account_options_format(tx)?;
    super::user_locks::initialize(tx)?;
    crate::database_privileges::initialize_view(tx)?;
    crate::views::initialize(tx)
}

pub(super) fn system_name_conflict(tx: &WriteTransaction, name: &str) -> Result<bool> {
    Ok(tx
        .open_table(ROLES)
        .map_err(storage)?
        .get(name)
        .map_err(storage)?
        .is_some()
        || tx
            .open_table(USERS)
            .map_err(storage)?
            .get(name)
            .map_err(storage)?
            .is_some())
}

fn next_id(tx: &WriteTransaction) -> Result<u64> {
    let mut format = tx.open_table(FORMAT).map_err(storage)?;
    let id = format
        .get("last_principal_id")
        .map_err(storage)?
        .ok_or_else(|| storage("missing principal ID high-water mark"))?
        .value()
        .checked_add(1)
        .filter(|id| *id != PUBLIC_ROLE_ID)
        .ok_or_else(|| Error::resource("principal IDs exhausted"))?;
    format.insert("last_principal_id", id).map_err(storage)?;
    Ok(id)
}

pub(super) fn stage_password_change(
    tx: &WriteTransaction,
    tenant: u64,
    name: &str,
    verifier: [u8; 20],
    password: &str,
    ordinary_actor: bool,
    actor_name: &str,
) -> Result<(bool, u64)> {
    let policy = super::password_policy::read(&View::Write(tx, tenant, None))?;
    let version = tx
        .open_table(FORMAT)
        .map_err(storage)?
        .get("version")
        .map_err(storage)?
        .map(|value| value.value())
        .unwrap_or(1);
    let key = tenant_key(tenant, name);
    let mut found = false;
    if tenant == 0 && version >= 17 && super::bootstrap::matches(tx, name)? {
        if ordinary_actor {
            return Err(denied());
        }
        super::password_policy::validate(policy, password, name, actor_name)?;
        super::password_history::change(tx, tenant, name, true, verifier, policy, false)?;
        super::bootstrap::set_verifier(tx, &verifier)?;
        found = true;
    }
    if tenant != 0 && version >= 8 {
        let mut admins = tx.open_table(accounts::ADMINS).map_err(storage)?;
        if admins.get(key.as_str()).map_err(storage)?.is_some() {
            if ordinary_actor {
                return Err(denied());
            }
            super::password_policy::validate(policy, password, name, actor_name)?;
            super::password_history::change(tx, tenant, name, false, verifier, policy, false)?;
            admins
                .insert(key.as_str(), verifier.as_slice())
                .map_err(storage)?;
            found = true;
        }
    }
    if !found && version >= if tenant == 0 { 12 } else { 10 } {
        let mut users = tx.open_table(USERS).map_err(storage)?;
        let record = users
            .get(key.as_str())
            .map_err(storage)?
            .map(|value| decode::<User>(value.value()))
            .transpose()?;
        if let Some(mut user) = record {
            super::password_policy::validate(policy, password, name, actor_name)?;
            super::password_history::change(tx, tenant, name, false, verifier, policy, false)?;
            user.verifier = verifier;
            let value = serde_json::to_vec(&user).map_err(storage)?;
            users
                .insert(key.as_str(), value.as_slice())
                .map_err(storage)?;
            found = true;
        }
    }
    Ok((found, version))
}

pub(super) fn commit(tx: WriteTransaction) -> Result<()> {
    tx.commit()
        .map_err(|e| storage(format!("role catalog commit outcome unknown: {e}")))
}

fn upgrade_memberships(tx: &WriteTransaction) -> Result<()> {
    let high_water = tx
        .open_table(FORMAT)
        .map_err(storage)?
        .get("last_principal_id")
        .map_err(storage)?
        .ok_or_else(|| storage("missing principal ID high-water mark"))?
        .value();
    if high_water == PUBLIC_ROLE_ID {
        return Err(Error::resource("principal IDs exhausted"));
    }
    crate::ownership::initialize(tx)?;
    tx.open_table(RETIRED_ROLES).map_err(storage)?;
    tx.open_table(MEMBERSHIPS).map_err(storage)?;
    let mut format = tx.open_table(FORMAT).map_err(storage)?;
    let version = format
        .get("version")
        .map_err(storage)?
        .map(|v| v.value())
        .unwrap_or(1);
    format.insert("version", version.max(13)).map_err(storage)?;
    Ok(())
}

fn membership_key(tenant: u64, user: u64, role: u64) -> String {
    tenant_key(tenant, &format!("{user:016x}/{role:016x}"))
}

pub(super) fn account_admin_exists(
    admins: &impl ReadableTable<&'static str, &'static [u8]>,
    tenant: u64,
) -> Result<bool> {
    if tenant == 0 {
        return Ok(false);
    }
    let start = tenant_key(tenant, "");
    let end = format!("\x01{tenant:016x}0");
    Ok(admins
        .range(start.as_str()..end.as_str())
        .map_err(storage)?
        .next()
        .transpose()
        .map_err(storage)?
        .is_some())
}

fn membership_value(
    table: &impl ReadableTable<&'static str, bool>,
    identity: &UserSessionIdentity,
) -> Result<Option<bool>> {
    let key = membership_key(identity.tenant, identity.user_id, identity.role_id);
    Ok(table.get(key.as_str()).map_err(storage)?.map(|v| v.value()))
}

fn remove_memberships(
    tx: &WriteTransaction,
    tenant: u64,
    user: Option<u64>,
    role: Option<u64>,
) -> Result<()> {
    let start = if tenant == 0 {
        "0".to_owned()
    } else {
        tenant_key(tenant, "")
    };
    let end = if tenant == 0 {
        "g".to_owned()
    } else {
        format!("\x01{tenant:016x}0")
    };
    let user_prefix = user.map(|id| tenant_key(tenant, &format!("{id:016x}/")));
    let role_suffix = role.map(|id| format!("/{id:016x}"));
    tx.open_table(MEMBERSHIPS)
        .map_err(storage)?
        .retain_in(start.as_str()..end.as_str(), |key, _| {
            !(user_prefix.as_ref().is_none_or(|p| key.starts_with(p))
                && role_suffix.as_ref().is_none_or(|s| key.ends_with(s)))
        })
        .map_err(storage)?;
    super::role_rules::remove_grants(tx, tenant, user, role)
}

impl Engine {
    pub(super) fn reject_password_history_default(
        self: &Arc<Self>,
        tenant: u64,
        actor: Actor<'_>,
    ) -> Result<()> {
        let (tx, _permit) = self.write()?;
        check_management(
            &tx,
            tenant,
            actor,
            crate::account_privileges::Privilege::AlterUser,
        )?;
        Err(Error::new(
            20101,
            "HY000",
            "internal error: not support operation: password history default",
        ))
    }

    pub(super) fn reject_password_and_lock(
        self: &Arc<Self>,
        tenant: u64,
        actor: Actor<'_>,
    ) -> Result<()> {
        let (tx, _permit) = self.write()?;
        check_management(
            &tx,
            tenant,
            actor,
            crate::account_privileges::Privilege::AlterUser,
        )?;
        Err(Error::new(
            20101,
            "HY000",
            "internal error: not support identified with lock operation, use `alter user xx lock` instead",
        ))
    }

    pub(super) fn alter_user_lock(
        self: &Arc<Self>,
        tenant: u64,
        name: &str,
        locked: bool,
        if_exists: bool,
        actor: Actor<'_>,
    ) -> Result<()> {
        let (tx, _permit) = self.write()?;
        check_management(
            &tx,
            tenant,
            actor,
            crate::account_privileges::Privilege::AlterUser,
        )?;
        let version = tx
            .open_table(FORMAT)
            .map_err(storage)?
            .get("version")
            .map_err(storage)?
            .map_or(1, |v| v.value());
        let key = tenant_key(tenant, name);
        let bootstrap = tenant == 0 && version >= 17 && super::bootstrap::matches(&tx, name)?;
        let admin = tenant != 0
            && version >= 8
            && tx
                .open_table(accounts::ADMINS)
                .map_err(storage)?
                .get(key.as_str())
                .map_err(storage)?
                .is_some();
        let user = version >= if tenant == 0 { 12 } else { 10 }
            && tx
                .open_table(USERS)
                .map_err(storage)?
                .get(key.as_str())
                .map_err(storage)?
                .is_some();
        if (bootstrap || admin) && actor.is_some() {
            return Err(denied());
        }
        if !bootstrap && !admin && !user {
            return if if_exists && tenant == 0 && version < 17 {
                Err(Error::unsupported(
                    "ALTER USER IF EXISTS for an unknown system user is not implemented",
                ))
            } else if if_exists {
                Ok(())
            } else {
                Err(Error::new(
                    20101,
                    "HY000",
                    format!(
                        "internal error: Operation ALTER USER failed for '{name}'@'%', user does't exist"
                    ),
                ))
            };
        }
        if !locked && version < 31 {
            return Ok(());
        }
        if version < 31 {
            prepare_account_options_format(&tx)?;
            tx.open_table(FORMAT)
                .map_err(storage)?
                .insert("version", 31)
                .map_err(storage)?;
        }
        super::user_locks::set(&tx, tenant, name, bootstrap, locked)?;
        if !locked {
            super::login_control::remove_user(&tx, version, tenant, name, bootstrap)?;
        }
        #[cfg(test)]
        lifecycle_checkpoint("user_lock_record")?;
        #[cfg(test)]
        lifecycle_checkpoint("user_lock_before_commit")?;
        commit(tx)?;
        #[cfg(test)]
        lifecycle_checkpoint("user_lock_after_commit")?;
        Ok(())
    }

    pub(super) fn reject_multiple_user_alter(
        self: &Arc<Self>,
        tenant: u64,
        actor: Actor<'_>,
    ) -> Result<()> {
        let (tx, _permit) = self.write()?;
        check_management(
            &tx,
            tenant,
            actor,
            crate::account_privileges::Privilege::AlterUser,
        )?;
        Err(Error::new(
            20101,
            "HY000",
            "internal error: can only alter one user at a time",
        ))
    }

    pub(super) fn alter_user_password(
        self: &Arc<Self>,
        tenant: u64,
        name: &str,
        verifier: [u8; 20],
        password: &str,
        if_exists: bool,
        actor: Actor<'_>,
    ) -> Result<()> {
        let (tx, _permit) = self.write()?;
        check_management(
            &tx,
            tenant,
            actor,
            crate::account_privileges::Privilege::AlterUser,
        )?;
        let actor_name = super::password_policy::actor_name(&tx, tenant, actor)?;
        let (found, version) = stage_password_change(
            &tx,
            tenant,
            name,
            verifier,
            password,
            actor.is_some(),
            &actor_name,
        )?;
        if !found {
            return if if_exists && tenant == 0 && version < 17 {
                // The bootstrap user lives outside this catalog. A missing
                // name may denote that user, so success would lie about its password.
                Err(Error::unsupported(
                    "ALTER USER IF EXISTS for an unknown system user is not implemented",
                ))
            } else if if_exists {
                Ok(())
            } else {
                Err(Error::new(
                    20101,
                    "HY000",
                    format!(
                        "internal error: Operation ALTER USER failed for '{name}'@'%', user does't exist"
                    ),
                ))
            };
        }
        #[cfg(test)]
        lifecycle_checkpoint("password_record")?;
        #[cfg(test)]
        lifecycle_checkpoint("password_before_commit")?;
        commit(tx)?;
        #[cfg(test)]
        lifecycle_checkpoint("password_after_commit")?;
        Ok(())
    }

    pub(super) fn create_roles(
        self: &Arc<Self>,
        tenant: u64,
        names: &[String],
        if_not_exists: bool,
        actor: Actor<'_>,
    ) -> Result<()> {
        let (tx, _permit) = self.write()?;
        check_management(
            &tx,
            tenant,
            actor,
            crate::account_privileges::Privilege::CreateRole,
        )?;
        initialize(&tx, tenant)?;
        for name in names {
            if !valid_name(name) {
                return Err(Error::unsupported("role name is not supported"));
            }
            let key = tenant_key(tenant, name);
            let conflict = if reserved_role(name) {
                Some(format!(
                    "can not use the name {name}. it is the name of the predefined role"
                ))
            } else if tx
                .open_table(ROLES)
                .map_err(storage)?
                .get(key.as_str())
                .map_err(storage)?
                .is_some()
            {
                Some(format!("the role {name} exists"))
            } else if (tenant == 0 && super::bootstrap::matches_if_present(&tx, name)?)
                || tx
                    .open_table(USERS)
                    .map_err(storage)?
                    .get(key.as_str())
                    .map_err(storage)?
                    .is_some()
                || tx
                    .open_table(accounts::ADMINS)
                    .map_err(storage)?
                    .get(key.as_str())
                    .map_err(storage)?
                    .is_some()
            {
                Some(format!(
                    "there is a user with the same name as the role {name}"
                ))
            } else {
                None
            };
            if let Some(message) = conflict {
                if if_not_exists {
                    continue;
                }
                return Err(Error::new(
                    20101,
                    "HY000",
                    format!("internal error: {message}"),
                ));
            }
            let role = Role {
                id: next_id(&tx)?,
                create_database: false,
            };
            let bytes = serde_json::to_vec(&role).map_err(storage)?;
            tx.open_table(ROLES)
                .map_err(storage)?
                .insert(key.as_str(), bytes.as_slice())
                .map_err(storage)?;
            #[cfg(test)]
            lifecycle_checkpoint("role_create_record")?;
        }
        #[cfg(test)]
        lifecycle_checkpoint("role_before_commit")?;
        commit(tx)?;
        #[cfg(test)]
        lifecycle_checkpoint("role_after_commit")?;
        Ok(())
    }

    #[cfg(test)]
    pub(super) fn create_user(
        self: &Arc<Self>,
        tenant: u64,
        name: &str,
        role_name: &str,
        verifier: [u8; 20],
    ) -> Result<()> {
        self.create_users_if_absent(
            tenant,
            &[(name.to_owned(), verifier, String::new(), None)],
            role_name,
            false,
            None,
        )
    }

    pub(super) fn create_users_if_absent(
        self: &Arc<Self>,
        tenant: u64,
        users: &[(String, [u8; 20], String, Option<String>)],
        role_name: &str,
        if_not_exists: bool,
        actor: Actor<'_>,
    ) -> Result<()> {
        if users.is_empty() || !valid_name(role_name) {
            return Err(Error::unsupported("user or role name is not supported"));
        }
        for (name, _, _, host) in users {
            if !valid_user_name(name) {
                return Err(invalid_user_name(name));
            }
            if host.as_ref().is_some_and(|host| host.chars().count() > 100) {
                return Err(Error::unsupported("user host exceeds 100 characters"));
            }
        }
        let (tx, _permit) = self.write()?;
        check_management(
            &tx,
            tenant,
            actor,
            crate::account_privileges::Privilege::CreateUser,
        )?;
        if role_name != "public" && !has_account_all(&tx, tenant, actor)? {
            return Err(denied());
        }
        let policy = super::password_policy::read(&View::Write(&tx, tenant, None))?;
        let actor_name = super::password_policy::actor_name(&tx, tenant, actor)?;
        if matches!(role_name, "moadmin" | "accountadmin") {
            let belongs_to_tenant = (tenant == 0 && role_name == "moadmin")
                || (tenant != 0 && role_name == "accountadmin");
            let message = if belongs_to_tenant {
                format!(
                    "internal error: the role {role_name} can not be granted to non administration user {}",
                    users[0].0
                )
            } else {
                format!("internal error: there is no role {role_name}")
            };
            return Err(Error::new(20101, "HY000", message));
        }
        initialize(&tx, tenant)?;
        let role_id = if role_name == "public" {
            PUBLIC_ROLE_ID
        } else {
            let role_key = tenant_key(tenant, role_name);
            let roles = tx.open_table(ROLES).map_err(storage)?;
            let value = roles
                .get(role_key.as_str())
                .map_err(storage)?
                .ok_or_else(|| {
                    Error::new(
                        20101,
                        "HY000",
                        format!("internal error: there is no role {role_name}"),
                    )
                })?;
            decode::<Role>(value.value())?.id
        };
        let mut changed = false;
        for (name, verifier, password, host) in users {
            let key = tenant_key(tenant, name);
            let user_exists = tx
                .open_table(accounts::ADMINS)
                .map_err(storage)?
                .get(key.as_str())
                .map_err(storage)?
                .is_some()
                || tx
                    .open_table(USERS)
                    .map_err(storage)?
                    .get(key.as_str())
                    .map_err(storage)?
                    .is_some()
                || (tenant == 0 && super::bootstrap::matches_if_present(&tx, name)?);
            let role_exists = tx
                .open_table(ROLES)
                .map_err(storage)?
                .get(key.as_str())
                .map_err(storage)?
                .is_some();
            if user_exists || role_exists {
                if if_not_exists {
                    continue;
                }
                let message = if user_exists {
                    format!("internal error: the user {name} exists")
                } else {
                    "internal error: there is a role with the same name as the user".to_owned()
                };
                return Err(Error::new(20101, "HY000", message));
            }
            super::password_policy::validate(policy, password, name, &actor_name)?;
            if role_id == PUBLIC_ROLE_ID && !changed {
                upgrade_memberships(&tx)?;
            }
            if !valid_name(name) {
                prepare_account_options_format(&tx)?;
                super::user_locks::initialize(&tx)?;
                let mut format = tx.open_table(FORMAT).map_err(storage)?;
                let version = format
                    .get("version")
                    .map_err(storage)?
                    .map_or(1, |v| v.value());
                format.insert("version", version.max(32)).map_err(storage)?;
            }
            if host.is_some() {
                prepare_view_objects_format(&tx)?;
                super::login_control::initialize(&tx)?;
                super::password_history::initialize(&tx)?;
                let mut format = tx.open_table(FORMAT).map_err(storage)?;
                let version = format
                    .get("version")
                    .map_err(storage)?
                    .map_or(1, |v| v.value());
                format.insert("version", version.max(39)).map_err(storage)?;
            }
            let user = User {
                id: next_id(&tx)?,
                role: role_name.to_owned(),
                role_id,
                verifier: *verifier,
                host: host.clone(),
            };
            let bytes = serde_json::to_vec(&user).map_err(storage)?;
            tx.open_table(USERS)
                .map_err(storage)?
                .insert(key.as_str(), bytes.as_slice())
                .map_err(storage)?;
            super::password_history::change(&tx, tenant, name, false, *verifier, policy, true)?;
            changed = true;
            #[cfg(test)]
            lifecycle_checkpoint("user_create_record")?;
        }
        if !changed {
            return Ok(());
        }
        #[cfg(test)]
        lifecycle_checkpoint("user_before_commit")?;
        commit(tx)?;
        #[cfg(test)]
        lifecycle_checkpoint("user_after_commit")?;
        Ok(())
    }

    pub(super) fn set_create_database(
        self: &Arc<Self>,
        tenant: u64,
        names: &[String],
        granted: bool,
        if_exists: bool,
        actor: Actor<'_>,
        cancel: &AtomicBool,
    ) -> Result<()> {
        if names.len() > 4096 {
            return Err(Error::resource("database grants exceed transaction budget"));
        }
        if if_exists
            && names
                .iter()
                .any(|name| matches!(name.as_str(), "accountadmin" | "moadmin"))
        {
            return Err(denied());
        }
        if names
            .iter()
            .any(|name| !valid_name(name) || reserved_role(name))
        {
            return Err(Error::unsupported("role name is not supported"));
        }
        let (tx, _permit) = self.write()?;
        if actor.is_some() {
            if !granted {
                return Err(denied());
            }
            check_scoped_privilege_grant(
                &tx,
                tenant,
                actor,
                "",
                crate::database_privileges::Privilege::AccountAll,
            )?;
        }
        initialize(&tx, tenant)?;
        let mut changed = false;
        {
            let mut roles = tx.open_table(ROLES).map_err(storage)?;
            for name in names {
                check_cancel(cancel)?;
                let key = tenant_key(tenant, name);
                let mut role: Role = match roles.get(key.as_str()).map_err(storage)? {
                    Some(value) => decode(value.value())?,
                    None if if_exists => continue,
                    None => {
                        return Err(Error::new(
                            20101,
                            "HY000",
                            format!("internal error: there is no role {name}"),
                        ));
                    }
                };
                role.create_database = granted;
                let bytes = serde_json::to_vec(&role).map_err(storage)?;
                roles
                    .insert(key.as_str(), bytes.as_slice())
                    .map_err(storage)?;
                changed = true;
                #[cfg(test)]
                lifecycle_checkpoint("create_database_grant_record")?;
            }
        }
        check_cancel(cancel)?;
        if !changed {
            return Ok(());
        }
        #[cfg(test)]
        lifecycle_checkpoint("create_database_grant_before_commit")?;
        commit(tx)?;
        #[cfg(test)]
        lifecycle_checkpoint("create_database_grant_after_commit")?;
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn set_mixed_account_privileges(
        self: &Arc<Self>,
        tenant: u64,
        names: &[String],
        privileges: &[AccountPrivilege],
        grant: bool,
        if_exists: bool,
        with_option: bool,
        actor: Actor<'_>,
        cancel: &AtomicBool,
    ) -> Result<()> {
        if names.len() > 4096 || privileges.len().saturating_mul(names.len()) > 4096 {
            return Err(Error::resource("account grants exceed transaction budget"));
        }
        if with_option
            && privileges
                .iter()
                .any(|privilege| matches!(privilege, AccountPrivilege::Scoped(_)))
        {
            return Err(Error::unsupported(
                "grant option for mixed scoped account privileges is not implemented",
            ));
        }
        let (tx, _permit) = self.write()?;
        initialize(&tx, tenant)?;
        if actor.is_some() {
            if !grant {
                return Err(denied());
            }
            for privilege in privileges {
                match privilege {
                    AccountPrivilege::Management(privilege) => {
                        check_account_management_grant(&tx, tenant, actor, *privilege)?;
                    }
                    AccountPrivilege::Scoped(privilege) => {
                        check_scoped_privilege_grant(&tx, tenant, actor, "", *privilege)?;
                    }
                }
            }
        }
        let ids = {
            let roles = tx.open_table(ROLES).map_err(storage)?;
            let mut ids = Vec::with_capacity(names.len());
            for name in names {
                check_cancel(cancel)?;
                if matches!(name.as_str(), "accountadmin" | "moadmin") {
                    return Err(denied());
                }
                if !valid_name(name) || reserved_role(name) {
                    return Err(Error::unsupported("role name is not supported"));
                }
                let key = tenant_key(tenant, name);
                match roles.get(key.as_str()).map_err(storage)? {
                    Some(value) => ids.push(decode::<Role>(value.value())?.id),
                    None if if_exists => (),
                    None => {
                        return Err(Error::new(
                            20101,
                            "HY000",
                            format!("internal error: there is no role {name}"),
                        ));
                    }
                }
            }
            ids
        };
        if ids.is_empty() || privileges.is_empty() {
            return Ok(());
        }
        inheritance::initialize(&tx)?;
        crate::database_privileges::initialize_display(&tx)?;
        let minimum = if privileges.iter().any(|p| {
            matches!(
                p,
                AccountPrivilege::Management(crate::account_privileges::Privilege::AlterRole)
            )
        }) {
            24
        } else if privileges
            .iter()
            .any(|p| matches!(p, AccountPrivilege::Management(_)))
        {
            19
        } else {
            16
        };
        if minimum >= 19 {
            super::bootstrap::prepare_v18(&tx)?;
            crate::table_privileges::initialize(&tx)?;
            crate::account_privileges::initialize(&tx)?;
        }
        if minimum >= 24 {
            prepare_privilege_cache_format(&tx)?;
        }
        let mut format = tx.open_table(FORMAT).map_err(storage)?;
        let version = format
            .get("version")
            .map_err(storage)?
            .map_or(1, |v| v.value());
        format
            .insert("version", version.max(minimum))
            .map_err(storage)?;
        drop(format);
        if with_option {
            prepare_account_options_format(&tx)?;
        }
        for id in ids {
            for privilege in privileges {
                check_cancel(cancel)?;
                match privilege {
                    AccountPrivilege::Management(privilege) => crate::account_privileges::set(
                        &tx,
                        tenant,
                        id,
                        *privilege,
                        grant,
                        with_option,
                    )?,
                    AccountPrivilege::Scoped(privilege) => crate::database_privileges::set(
                        &tx, tenant, "*", id, *privilege, grant, false,
                    )?,
                }
                #[cfg(test)]
                lifecycle_checkpoint("mixed_account_grant_record")?;
            }
        }
        check_cancel(cancel)?;
        #[cfg(test)]
        lifecycle_checkpoint("mixed_account_grant_before_commit")?;
        commit(tx)?;
        #[cfg(test)]
        lifecycle_checkpoint("mixed_account_grant_after_commit")?;
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn set_scoped_privileges(
        self: &Arc<Self>,
        tenant: u64,
        scope: &str,
        names: &[String],
        privileges: &[crate::database_privileges::Privilege],
        granted: bool,
        if_exists: bool,
        with_option: bool,
        actor: Actor<'_>,
        cancel: &AtomicBool,
    ) -> Result<()> {
        if names.len() > 4096 {
            return Err(Error::resource("database grants exceed transaction budget"));
        }
        if if_exists
            && names
                .iter()
                .any(|name| matches!(name.as_str(), "accountadmin" | "moadmin"))
        {
            return Err(denied());
        }
        if names
            .iter()
            .any(|name| !valid_name(name) || reserved_role(name))
        {
            return Err(Error::unsupported("role name is not supported"));
        }
        let (tx, _permit) = self.write()?;
        if actor.is_some() {
            if !granted
                || privileges.iter().any(|privilege| {
                    !matches!(
                        *privilege,
                        crate::database_privileges::Privilege::CreateTable
                            | crate::database_privileges::Privilege::DropDatabase
                            | crate::database_privileges::Privilege::DropTable
                            | crate::database_privileges::Privilege::CreateView
                            | crate::database_privileges::Privilege::DropView
                            | crate::database_privileges::Privilege::AlterView
                            | crate::database_privileges::Privilege::AlterTable
                            | crate::database_privileges::Privilege::Connect
                            | crate::database_privileges::Privilege::ShowDatabases
                            | crate::database_privileges::Privilege::AccountAll
                            | crate::database_privileges::Privilege::DatabaseAll
                            | crate::database_privileges::Privilege::ShowTables
                    )
                })
            {
                return Err(denied());
            }
            for &privilege in privileges {
                check_scoped_privilege_grant(&tx, tenant, actor, scope, privilege)?;
            }
        }
        initialize(&tx, tenant)?;
        if privileges.iter().any(|privilege| !privilege.is_account())
            && scope != "*"
            && scope != "*.*"
        {
            match View::Write(&tx, tenant, None).database_exists(scope) {
                Ok(()) => (),
                Err(error) if error.code == 1049 => return Err(denied()),
                Err(error) => return Err(error),
            }
        }
        let role_ids = {
            let roles = tx.open_table(ROLES).map_err(storage)?;
            let mut ids = Vec::with_capacity(names.len());
            for name in names {
                check_cancel(cancel)?;
                let key = tenant_key(tenant, name);
                let value = match roles.get(key.as_str()).map_err(storage)? {
                    Some(value) => value,
                    None if if_exists => continue,
                    None => return Err(Error::new(1105, "HY000", "role does not exist")),
                };
                ids.push(decode::<Role>(value.value())?.id);
            }
            ids
        };
        if role_ids.is_empty() {
            return Ok(());
        }
        inheritance::initialize(&tx)?;
        for &privilege in privileges {
            if privilege == crate::database_privileges::Privilege::CreateTable {
                crate::database_privileges::initialize(&tx)?;
            } else {
                crate::database_privileges::initialize_display(&tx)?;
            }
            if privilege.is_extended() {
                prepare_account_options_format(&tx)?;
                super::user_locks::initialize(&tx)?;
                crate::database_privileges::initialize_view(&tx)?;
                if privilege == crate::database_privileges::Privilege::AlterTable {
                    prepare_view_objects_format(&tx)?;
                    super::login_control::initialize(&tx)?;
                    super::password_history::initialize(&tx)?;
                    let mut format = tx.open_table(FORMAT).map_err(storage)?;
                    let version = format
                        .get("version")
                        .map_err(storage)?
                        .map_or(1, |v| v.value());
                    format.insert("version", version.max(40)).map_err(storage)?;
                }
            } else if matches!(
                privilege,
                crate::database_privileges::Privilege::AccountAll
                    | crate::database_privileges::Privilege::DatabaseAll
            ) {
                prepare_privilege_cache_format(&tx)?;
                let mut format = tx.open_table(FORMAT).map_err(storage)?;
                let version = format
                    .get("version")
                    .map_err(storage)?
                    .map_or(1, |v| v.value());
                let minimum = if privilege == crate::database_privileges::Privilege::DatabaseAll {
                    27
                } else {
                    26
                };
                format
                    .insert("version", version.max(minimum))
                    .map_err(storage)?;
            } else if privilege.is_drop() {
                grant_options::initialize(&tx)?;
                let mut format = tx.open_table(FORMAT).map_err(storage)?;
                let version = format
                    .get("version")
                    .map_err(storage)?
                    .map_or(1, |v| v.value());
                format.insert("version", version.max(22)).map_err(storage)?;
            } else if with_option {
                crate::database_privileges::initialize_display(&tx)?;
                super::bootstrap::prepare_v18(&tx)?;
                crate::table_privileges::initialize(&tx)?;
                crate::account_privileges::initialize(&tx)?;
                let mut format = tx.open_table(FORMAT).map_err(storage)?;
                let version = format
                    .get("version")
                    .map_err(storage)?
                    .map_or(1, |v| v.value());
                format.insert("version", version.max(20)).map_err(storage)?;
            }
            if with_option && privilege == crate::database_privileges::Privilege::ShowTables {
                super::initialize_format(&tx, crate::storage::FormatFeature::Creator)?;
                let mut format = tx.open_table(FORMAT).map_err(storage)?;
                let version = format
                    .get("version")
                    .map_err(storage)?
                    .map_or(1, |v| v.value());
                format.insert("version", version.max(73)).map_err(storage)?;
            }
        }
        for id in role_ids {
            for &privilege in privileges {
                check_cancel(cancel)?;
                crate::database_privileges::set(
                    &tx,
                    tenant,
                    scope,
                    id,
                    privilege,
                    granted,
                    with_option,
                )?;
                #[cfg(test)]
                lifecycle_checkpoint("database_grant_record")?;
            }
        }
        check_cancel(cancel)?;
        #[cfg(test)]
        lifecycle_checkpoint("database_grant_before_commit")?;
        commit(tx)?;
        #[cfg(test)]
        lifecycle_checkpoint("database_grant_after_commit")?;
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn set_account_management(
        self: &Arc<Self>,
        tenant: u64,
        names: &[String],
        privilege: Option<crate::account_privileges::Privilege>,
        grant: bool,
        if_exists: bool,
        with_option: bool,
        actor: Actor<'_>,
        cancel: &AtomicBool,
    ) -> Result<()> {
        if names.len() > 4096 {
            return Err(Error::resource("account grants exceed transaction budget"));
        }
        let (tx, _permit) = self.write()?;
        initialize(&tx, tenant)?;
        if actor.is_some() {
            if !grant {
                return Err(denied());
            }
            if privilege == Some(crate::account_privileges::Privilege::ManageGrants) {
                check_manage_grants_option(&tx, tenant, actor)?;
            } else if let Some(privilege) = privilege {
                check_account_management_grant(&tx, tenant, actor, privilege)?;
            }
        }
        let ids = {
            let roles = tx.open_table(ROLES).map_err(storage)?;
            let mut ids = Vec::new();
            for name in names {
                check_cancel(cancel)?;
                if matches!(name.as_str(), "accountadmin" | "moadmin") {
                    return Err(denied());
                }
                if !valid_name(name) || reserved_role(name) {
                    return Err(Error::unsupported("role name is not supported"));
                }
                let key = tenant_key(tenant, name);
                match roles.get(key.as_str()).map_err(storage)? {
                    Some(value) => ids.push(decode::<Role>(value.value())?.id),
                    None if if_exists => (),
                    None => {
                        return Err(Error::new(
                            20101,
                            "HY000",
                            format!("internal error: there is no role {name}"),
                        ));
                    }
                }
            }
            ids
        };
        let Some(privilege) = privilege else {
            return Ok(());
        };
        if ids.is_empty() {
            return Ok(());
        }
        if matches!(
            privilege,
            crate::account_privileges::Privilege::AlterRole
                | crate::account_privileges::Privilege::ManageGrants
        ) {
            prepare_privilege_cache_format(&tx)?;
        } else {
            inheritance::initialize(&tx)?;
            crate::database_privileges::initialize_display(&tx)?;
            super::bootstrap::prepare_v18(&tx)?;
            crate::table_privileges::initialize(&tx)?;
            crate::account_privileges::initialize(&tx)?;
        }
        let mut format = tx.open_table(FORMAT).map_err(storage)?;
        let version = format
            .get("version")
            .map_err(storage)?
            .map_or(1, |v| v.value());
        let minimum = match privilege {
            crate::account_privileges::Privilege::ManageGrants => 25,
            crate::account_privileges::Privilege::AlterRole => 24,
            _ => 19,
        };
        format
            .insert("version", version.max(minimum))
            .map_err(storage)?;
        drop(format);
        if with_option && privilege != crate::account_privileges::Privilege::ManageGrants {
            prepare_account_options_format(&tx)?;
        }
        for id in ids {
            check_cancel(cancel)?;
            crate::account_privileges::set(&tx, tenant, id, privilege, grant, with_option)?;
            #[cfg(test)]
            lifecycle_checkpoint("account_management_grant_record")?;
        }
        check_cancel(cancel)?;
        #[cfg(test)]
        lifecycle_checkpoint("account_management_grant_before_commit")?;
        commit(tx)?;
        #[cfg(test)]
        lifecycle_checkpoint("account_management_grant_after_commit")?;
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn set_ownership_grants(
        self: &Arc<Self>,
        tenant: u64,
        object: OwnershipObject,
        scope: &str,
        local: bool,
        names: &[String],
        grant: bool,
        if_exists: bool,
        with_option: bool,
        actor: Actor<'_>,
        cancel: &AtomicBool,
    ) -> Result<()> {
        if names.len() > 4096 {
            return Err(Error::resource(
                "ownership grants exceed transaction budget",
            ));
        }
        if names.iter().any(|name| !valid_name(name)) {
            return Err(Error::unsupported("role name is not supported"));
        }
        let (tx, _permit) = self.write()?;
        let view = View::Write(&tx, tenant, None);
        view.check_tenant()?;
        if object == OwnershipObject::Table
            && let Some((database, table)) = scope.split_once('.')
            && table != "*"
            && view.subscription(tenant, database)?.is_some()
        {
            return Err(Error::unsupported(
                "table ownership on a subscription is not supported",
            ));
        }
        let table_view_alias = object == OwnershipObject::Table
            && scope != "*"
            && !scope.ends_with(".*")
            && view
                .constraint_schema(scope)
                .is_ok_and(|schema| schema.view);
        if let Some((identity, secondary, actor_cancel)) = actor {
            if !grant || identity.tenant != tenant || object == OwnershipObject::Account {
                return Err(denied());
            }
            check(&view, identity, false, secondary, actor_cancel)?;
            let table = object == OwnershipObject::Table;
            let can_grant = |identity: &UserSessionIdentity| {
                if object == OwnershipObject::View || table_view_alias {
                    inheritance::can_grant_view_ownership(
                        &view,
                        identity,
                        scope,
                        table_view_alias,
                        actor_cancel,
                    )
                } else {
                    inheritance::can_grant_ownership(&view, identity, scope, table, actor_cancel)
                }
            };
            let mut allowed = can_grant(identity)?;
            if secondary && !allowed {
                let mut active = direct_roles(&view, identity, actor_cancel)?;
                if identity.role_id != PUBLIC_ROLE_ID {
                    active.push(select(&view, identity, "public", actor_cancel)?);
                }
                for role in active {
                    if can_grant(&role)? {
                        allowed = true;
                        break;
                    }
                }
            }
            if !allowed {
                return Err(denied());
            }
        }
        initialize(&tx, tenant)?;
        let ids = {
            let roles = tx.open_table(ROLES).map_err(storage)?;
            let mut ids = Vec::with_capacity(names.len());
            for name in names {
                check_cancel(cancel)?;
                if (tenant == 0 && name == "moadmin") || (tenant != 0 && name == "accountadmin") {
                    if if_exists && !grant {
                        return Err(denied());
                    }
                    return Err(Error::new(
                        20101,
                        "HY000",
                        format!(
                            "internal error: the privilege can not be {} the role {name}",
                            if grant { "granted to" } else { "revoked from" },
                        ),
                    ));
                }
                if name == "public" {
                    ids.push(PUBLIC_ROLE_ID);
                    continue;
                }
                let key = tenant_key(tenant, name);
                match roles.get(key.as_str()).map_err(storage)? {
                    Some(value) => ids.push(decode::<Role>(value.value())?.id),
                    None if if_exists => (),
                    None => {
                        return Err(Error::new(
                            20101,
                            "HY000",
                            format!("internal error: there is no role {name}"),
                        ));
                    }
                }
            }
            ids
        };
        match object {
            OwnershipObject::Account => {
                return Err(Error::new(
                    20101,
                    "HY000",
                    "internal error: the object type \"account\" do not support the privilege \"ownership\"",
                ));
            }
            OwnershipObject::Function => {
                return Err(Error::new(
                    20101,
                    "HY000",
                    "internal error: the object type \"function\" is unsupported",
                ));
            }
            OwnershipObject::Database if scope != "*" && scope != "*.*" => {
                match view.database_exists(scope) {
                    Ok(()) => (),
                    Err(error) if error.code == 1049 => {
                        return Err(Error::new(
                            20101,
                            "HY000",
                            format!("internal error: there is no database \"{scope}\""),
                        ));
                    }
                    Err(error) => return Err(error),
                }
            }
            OwnershipObject::Table | OwnershipObject::View if scope != "*" => {
                let (database, table) = scope.split_once('.').ok_or_else(denied)?;
                match view.database_exists(database) {
                    Ok(()) => (),
                    Err(error) if error.code == 1049 => {
                        return Err(Error::new(
                            20101,
                            "HY000",
                            format!("internal error: there is no database \"{database}\""),
                        ));
                    }
                    Err(error) => return Err(error),
                }
                if table != "*" {
                    match view.constraint_schema(scope) {
                        Ok(schema) if object == OwnershipObject::View && !schema.view => {
                            return Err(denied());
                        }
                        Ok(_) => (),
                        Err(error) if error.code == 1146 => {
                            return Err(Error::new(
                                20101,
                                "HY000",
                                format!(
                                    "internal error: there is no table \"{table}\" in database \"{database}\""
                                ),
                            ));
                        }
                        Err(error) => return Err(error),
                    }
                }
            }
            _ => (),
        }
        if ids.is_empty() {
            return Ok(());
        }
        if object == OwnershipObject::View || table_view_alias {
            prepare_view_objects_format(&tx)?;
            super::login_control::initialize(&tx)?;
            super::password_history::initialize(&tx)?;
            crate::table_privileges::initialize_extended(&tx)?;
            crate::table_privileges::initialize_options(&tx)?;
        } else {
            prepare_account_options_format(&tx)?;
        }
        {
            let mut format = tx.open_table(FORMAT).map_err(storage)?;
            let version = format
                .get("version")
                .map_err(storage)?
                .map_or(1, |v| v.value());
            let minimum = if object == OwnershipObject::View || table_view_alias {
                45
            } else {
                30
            };
            format
                .insert("version", version.max(minimum))
                .map_err(storage)?;
        }
        for id in ids {
            check_cancel(cancel)?;
            if object == OwnershipObject::View || table_view_alias {
                crate::ownership::set_view(
                    &tx,
                    tenant,
                    scope,
                    table_view_alias,
                    local,
                    id,
                    grant,
                    with_option,
                )?;
            } else {
                crate::ownership::set(
                    &tx,
                    tenant,
                    scope,
                    object == OwnershipObject::Table,
                    local,
                    id,
                    grant,
                    with_option,
                )?;
            }
            #[cfg(test)]
            lifecycle_checkpoint("ownership_grant_record")?;
        }
        check_cancel(cancel)?;
        #[cfg(test)]
        lifecycle_checkpoint("ownership_grant_before_commit")?;
        commit(tx)?;
        #[cfg(test)]
        lifecycle_checkpoint("ownership_grant_after_commit")?;
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn set_table_privileges(
        self: &Arc<Self>,
        tenant: u64,
        scope: &str,
        view_object: bool,
        local: bool,
        names: &[String],
        bits: u8,
        granted: bool,
        if_exists: bool,
        with_option: bool,
        actor: Actor<'_>,
        cancel: &AtomicBool,
    ) -> Result<()> {
        if names.len() > 4096 {
            return Err(Error::resource("table grants exceed transaction budget"));
        }
        if if_exists
            && names
                .iter()
                .any(|name| matches!(name.as_str(), "accountadmin" | "moadmin"))
        {
            return Err(denied());
        }
        if names
            .iter()
            .any(|name| !valid_name(name) || reserved_role(name))
        {
            return Err(Error::unsupported("role name is not supported"));
        }
        let (tx, _permit) = self.write()?;
        initialize(&tx, tenant)?;
        let mut is_view = view_object;
        let mut system_scope = false;
        if scope != "*" {
            let (database, table) = scope.split_once('.').ok_or_else(denied)?;
            let view = View::Write(&tx, tenant, None);
            system_scope = view.virtual_system_database(database)?;
            if system_scope
                && tenant != 0
                && matches!(
                    scope,
                    crate::storage::SYSTEM_ACCOUNT_TABLE
                        | crate::storage::SYSTEM_DATABASE_TABLE
                        | crate::storage::SYSTEM_TABLES_TABLE
                        | crate::storage::SYSTEM_COLUMNS_TABLE
                )
            {
                return Err(denied());
            }
            match view.database_exists(database) {
                Ok(()) => (),
                Err(error) if error.code == 1049 => return Err(denied()),
                Err(error) => return Err(error),
            }
            if table != "*" {
                if view.subscription(tenant, database)?.is_some() {
                    return Err(Error::unsupported(
                        "table privileges on a subscription are not supported",
                    ));
                }
                match view.constraint_schema(scope) {
                    Ok(schema) if view_object && !schema.view => return Err(denied()),
                    Ok(schema) => is_view = schema.view,
                    Err(error) if error.code == 1146 => return Err(denied()),
                    Err(error) => return Err(error),
                }
            }
        }
        if is_view && bits != crate::table_privileges::SELECT {
            return Err(Error::unsupported("view privilege is not implemented"));
        }
        if actor.is_some() {
            if !granted {
                return Err(denied());
            }
            check_table_grant(
                &tx,
                tenant,
                actor,
                scope,
                bits,
                is_view,
                is_view && !view_object,
            )?;
        }
        let ids = {
            let roles = tx.open_table(ROLES).map_err(storage)?;
            let mut ids = Vec::with_capacity(names.len());
            for name in names {
                check_cancel(cancel)?;
                let key = tenant_key(tenant, name);
                let value = match roles.get(key.as_str()).map_err(storage)? {
                    Some(value) => value,
                    None if if_exists => continue,
                    None => return Err(denied()),
                };
                ids.push(decode::<Role>(value.value())?.id);
            }
            ids
        };
        if ids.is_empty() {
            return Ok(());
        }
        if system_scope && !is_view {
            // Older readers validate grant targets only against physical tables.
            // Initialize all earlier format tables before raising the reader gate.
            prepare_view_objects_format(&tx)?;
            super::login_control::initialize(&tx)?;
            let shared_catalog = matches!(
                scope,
                crate::storage::SYSTEM_DATABASE_TABLE
                    | crate::storage::SYSTEM_TABLES_TABLE
                    | crate::storage::SYSTEM_COLUMNS_TABLE
            );
            if shared_catalog {
                super::password_history::initialize(&tx)?;
            }
            if scope == crate::storage::SYSTEM_INDEXES_TABLE {
                crate::indexes::initialize(&tx)?;
            }
            let mut format = tx.open_table(FORMAT).map_err(storage)?;
            let version = format
                .get("version")
                .map_err(storage)?
                .map_or(1, |v| v.value());
            let required = if scope == crate::storage::SYSTEM_INDEXES_TABLE {
                66
            } else if shared_catalog {
                41
            } else {
                38
            };
            format
                .insert("version", version.max(required))
                .map_err(storage)?;
        }
        if is_view {
            prepare_view_objects_format(&tx)?;
            if with_option {
                super::login_control::initialize(&tx)?;
                super::password_history::initialize(&tx)?;
                crate::table_privileges::initialize_extended(&tx)?;
                crate::table_privileges::initialize_options(&tx)?;
                let mut format = tx.open_table(FORMAT).map_err(storage)?;
                let version = format
                    .get("version")
                    .map_err(storage)?
                    .map_or(1, |v| v.value());
                format.insert("version", version.max(44)).map_err(storage)?;
            }
            for id in ids {
                check_cancel(cancel)?;
                crate::views::set_grant(&tx, tenant, scope, local, id, granted, with_option)?;
                #[cfg(test)]
                lifecycle_checkpoint("view_grant_record")?;
            }
            check_cancel(cancel)?;
            #[cfg(test)]
            lifecycle_checkpoint("view_grant_before_commit")?;
            commit(tx)?;
            #[cfg(test)]
            lifecycle_checkpoint("view_grant_after_commit")?;
            return Ok(());
        }
        inheritance::initialize(&tx)?;
        crate::database_privileges::initialize_display(&tx)?;
        super::bootstrap::prepare_v18(&tx)?;
        crate::table_privileges::initialize(&tx)?;
        let mut format = tx.open_table(FORMAT).map_err(storage)?;
        let version = format
            .get("version")
            .map_err(storage)?
            .map_or(1, |v| v.value());
        format.insert("version", version.max(18)).map_err(storage)?;
        drop(format);
        if bits == crate::table_privileges::ALL {
            prepare_privilege_cache_format(&tx)?;
            crate::table_privileges::initialize_all(&tx)?;
            let mut format = tx.open_table(FORMAT).map_err(storage)?;
            let version = format
                .get("version")
                .map_err(storage)?
                .map_or(1, |v| v.value());
            format.insert("version", version.max(28)).map_err(storage)?;
        }
        if bits
            & (crate::table_privileges::TRUNCATE
                | crate::table_privileges::REFERENCE
                | crate::table_privileges::INDEX)
            != 0
            || (with_option && bits != crate::table_privileges::ALL)
        {
            prepare_view_objects_format(&tx)?;
            super::login_control::initialize(&tx)?;
            super::password_history::initialize(&tx)?;
            crate::table_privileges::initialize_extended(&tx)?;
            if with_option && bits != crate::table_privileges::ALL {
                crate::table_privileges::initialize_options(&tx)?;
            }
            let required = if bits
                & (crate::table_privileges::REFERENCE | crate::table_privileges::INDEX)
                != 0
            {
                73
            } else if with_option {
                43
            } else {
                42
            };
            if required >= 73 {
                super::initialize_format(&tx, crate::storage::FormatFeature::Creator)?;
            }
            let mut format = tx.open_table(FORMAT).map_err(storage)?;
            let version = format
                .get("version")
                .map_err(storage)?
                .map_or(1, |v| v.value());
            format
                .insert("version", version.max(required))
                .map_err(storage)?;
        }
        for id in ids {
            check_cancel(cancel)?;
            if bits == crate::table_privileges::ALL {
                crate::table_privileges::set_all(
                    &tx,
                    tenant,
                    scope,
                    local,
                    id,
                    granted,
                    with_option,
                )?;
            } else {
                crate::table_privileges::set(
                    &tx,
                    tenant,
                    scope,
                    local,
                    id,
                    bits,
                    granted,
                    with_option,
                )?;
            }
            #[cfg(test)]
            lifecycle_checkpoint("table_grant_record")?;
        }
        check_cancel(cancel)?;
        #[cfg(test)]
        lifecycle_checkpoint("table_grant_before_commit")?;
        commit(tx)?;
        #[cfg(test)]
        lifecycle_checkpoint("table_grant_after_commit")?;
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn set_user_roles(
        self: &Arc<Self>,
        tenant: u64,
        user_names: &[String],
        names: &[String],
        granted: bool,
        if_exists: bool,
        with_option: bool,
        actor: Actor<'_>,
        cancel: &AtomicBool,
    ) -> Result<()> {
        if user_names
            .len()
            .checked_mul(names.len())
            .is_none_or(|n| n > 4096)
        {
            return Err(Error::resource("role grants exceed transaction budget"));
        }
        if user_names.iter().any(|name| !valid_user_name(name))
            || names
                .iter()
                .any(|name| !valid_name(name) || reserved_role(name))
        {
            return Err(Error::unsupported("role or user name is not supported"));
        }
        let (tx, _permit) = self.write()?;
        initialize(&tx, tenant)?;
        enum Target {
            User(u64),
            Role(u64, String),
        }
        let targets = {
            let users = tx.open_table(USERS).map_err(storage)?;
            let roles = tx.open_table(ROLES).map_err(storage)?;
            let admins = tx.open_table(accounts::ADMINS).map_err(storage)?;
            let mut targets = Vec::with_capacity(user_names.len());
            for name in user_names {
                let key = tenant_key(tenant, name);
                if let Some(value) = roles.get(key.as_str()).map_err(storage)? {
                    targets.push(Target::Role(
                        decode::<Role>(value.value())?.id,
                        name.clone(),
                    ));
                } else if let Some(value) = users.get(key.as_str()).map_err(storage)? {
                    targets.push(Target::User(decode::<User>(value.value())?.id));
                } else if tenant != 0 && admins.get(key.as_str()).map_err(storage)?.is_some() {
                    targets.push(Target::User(ACCOUNT_ADMIN_MEMBERSHIP_ID));
                } else if if_exists {
                    if reserved_role(name)
                        || admins.get(key.as_str()).map_err(storage)?.is_some()
                        || (tenant == 0 && super::bootstrap::matches_if_present(&tx, name)?)
                    {
                        return Err(denied());
                    }
                } else {
                    return Err(Error::new(
                        20101,
                        "HY000",
                        "internal error: user does not exist",
                    ));
                }
            }
            targets
        };
        let role_ids = {
            let roles = tx.open_table(ROLES).map_err(storage)?;
            let mut ids = Vec::with_capacity(names.len());
            for name in names {
                let key = tenant_key(tenant, name);
                let value = roles.get(key.as_str()).map_err(storage)?.ok_or_else(|| {
                    Error::new(20101, "HY000", "internal error: role does not exist")
                })?;
                ids.push((decode::<Role>(value.value())?.id, name.clone()));
            }
            ids
        };
        if actor.is_some()
            && !has_management(
                &tx,
                tenant,
                actor,
                crate::account_privileges::Privilege::ManageGrants,
            )?
        {
            if !granted {
                return Err(denied());
            }
            check_role_grants(&tx, tenant, actor, &role_ids)?;
        }
        if targets.is_empty() {
            return Ok(());
        }
        upgrade_memberships(&tx)?;
        if targets
            .iter()
            .any(|target| matches!(target, Target::User(ACCOUNT_ADMIN_MEMBERSHIP_ID)))
        {
            super::initialize_format(&tx, crate::storage::FormatFeature::TableMetadata)?;
            let mut format = tx.open_table(FORMAT).map_err(storage)?;
            let version = format
                .get("version")
                .map_err(storage)?
                .map_or(1, |value| value.value());
            format
                .insert("version", version.max(ACCOUNT_ADMIN_MEMBERSHIP_FORMAT))
                .map_err(storage)?;
        }
        let has_role_targets = targets
            .iter()
            .any(|target| matches!(target, Target::Role(..)));
        if has_role_targets {
            inheritance::initialize(&tx)?;
        }
        if with_option {
            grant_options::initialize(&tx)?;
        }
        {
            let mut memberships = tx.open_table(MEMBERSHIPS).map_err(storage)?;
            for target in targets {
                for (role_id, role_name) in &role_ids {
                    check_cancel(cancel)?;
                    match &target {
                        Target::User(user_id) => {
                            let key = membership_key(tenant, *user_id, *role_id);
                            let active = memberships
                                .get(key.as_str())
                                .map_err(storage)?
                                .is_some_and(|value| value.value());
                            super::role_rules::update_grant(
                                &tx,
                                tenant,
                                *user_id,
                                *role_id,
                                false,
                                super::role_rules::GrantTransition {
                                    active,
                                    granted,
                                    option: with_option,
                                },
                            )?;
                            memberships.insert(key.as_str(), granted).map_err(storage)?;
                            grant_options::set(
                                &tx,
                                tenant,
                                *user_id,
                                *role_id,
                                false,
                                granted && with_option,
                            )?;
                            #[cfg(test)]
                            lifecycle_checkpoint("membership_record")?;
                        }
                        Target::Role(id, name) => {
                            let key = membership_key(tenant, *id, *role_id);
                            let active = tx
                                .open_table(inheritance::EDGES)
                                .map_err(storage)?
                                .get(key.as_str())
                                .map_err(storage)?
                                .is_some();
                            super::role_rules::update_grant(
                                &tx,
                                tenant,
                                *id,
                                *role_id,
                                true,
                                super::role_rules::GrantTransition {
                                    active,
                                    granted,
                                    option: with_option,
                                },
                            )?;
                            inheritance::set(
                                &tx,
                                tenant,
                                (*role_id, role_name),
                                (*id, name),
                                granted,
                                cancel,
                            )?;
                            grant_options::set(
                                &tx,
                                tenant,
                                *id,
                                *role_id,
                                true,
                                granted && with_option,
                            )?;
                        }
                    }
                }
            }
        }
        if has_role_targets {
            inheritance::check_budget(&tx, tenant, cancel)?;
            #[cfg(test)]
            lifecycle_checkpoint("inheritance_before_commit")?;
        }
        #[cfg(test)]
        lifecycle_checkpoint("membership_before_commit")?;
        commit(tx)?;
        #[cfg(test)]
        if has_role_targets {
            lifecycle_checkpoint("inheritance_after_commit")?;
        }
        #[cfg(test)]
        lifecycle_checkpoint("membership_after_commit")?;
        Ok(())
    }

    pub(super) fn drop_user_or_role(
        self: &Arc<Self>,
        tenant: u64,
        names: &[String],
        is_role: bool,
        if_exists: bool,
        actor: Actor<'_>,
    ) -> Result<()> {
        let (tx, _permit) = self.write()?;
        check_management(
            &tx,
            tenant,
            actor,
            if is_role {
                crate::account_privileges::Privilege::DropRole
            } else {
                crate::account_privileges::Privilege::DropUser
            },
        )?;
        let version = tx
            .open_table(FORMAT)
            .map_err(storage)?
            .get("version")
            .map_err(storage)?
            .map(|v| v.value())
            .unwrap_or(1);
        let table = if is_role { ROLES } else { USERS };
        let mut changed = false;
        for name in names {
            if is_role && !valid_name(name) {
                return Err(Error::unsupported("user or role name is not supported"));
            }
            if !is_role && !valid_user_name(name) {
                return Err(invalid_user_name(name));
            }
            if !is_role && tenant == 0 && super::bootstrap::matches_if_present(&tx, name)? {
                return Err(Error::new(
                    20101,
                    "HY000",
                    "internal error: can not delete the bootstrap user",
                ));
            }
            if is_role && reserved_role(name) {
                return Err(Error::new(
                    20101,
                    "HY000",
                    format!("internal error: can not delete the role {name}"),
                ));
            }
            let key = tenant_key(tenant, name);
            let value = if version >= 10 {
                tx.open_table(table)
                    .map_err(storage)?
                    .get(key.as_str())
                    .map_err(storage)?
                    .map(|v| v.value().to_vec())
            } else {
                None
            };
            let Some(value) = value else {
                if if_exists {
                    continue;
                }
                let kind = if is_role { "role" } else { "user" };
                return Err(Error::new(
                    20101,
                    "HY000",
                    format!("internal error: there is no {kind} {name}"),
                ));
            };
            tx.open_table(table)
                .map_err(storage)?
                .remove(key.as_str())
                .map_err(storage)?;
            if !is_role {
                super::user_locks::remove_user(&tx, version, tenant, name)?;
                super::login_control::remove_user(&tx, version, tenant, name, false)?;
                super::password_history::remove_user(&tx, version, tenant, name)?;
            }
            changed = true;
            #[cfg(test)]
            lifecycle_checkpoint("drop_record")?;
            if is_role {
                let role: Role = decode(&value)?;
                grant_options::remove_role(&tx, tenant, role.id)?;
                if version >= 14 {
                    inheritance::remove_role(&tx, tenant, role.id)?;
                    #[cfg(test)]
                    lifecycle_checkpoint("drop_inheritance")?;
                }
                crate::database_privileges::remove_role(&tx, tenant, role.id)?;
                crate::account_privileges::remove_role(&tx, tenant, role.id)?;
                crate::table_privileges::remove_role(
                    &tx,
                    tenant,
                    role.id,
                    &AtomicBool::new(false),
                )?;
                crate::views::remove_role(&tx, tenant, role.id)?;
                if version >= 74 {
                    super::role_rules::remove_role(&tx, tenant, role.id)?;
                }
                #[cfg(test)]
                lifecycle_checkpoint("drop_database_grants")?;
                if version >= 13 {
                    remove_memberships(&tx, tenant, None, Some(role.id))?;
                    #[cfg(test)]
                    lifecycle_checkpoint("drop_memberships")?;
                }
                crate::ownership::initialize(&tx)?;
                crate::ownership::remove_role(&tx, role.id)?;
                tx.open_table(RETIRED_ROLES)
                    .map_err(storage)?
                    .insert(role.id, tenant)
                    .map_err(storage)?;
                tx.open_table(FORMAT)
                    .map_err(storage)?
                    .insert("version", version.max(12))
                    .map_err(storage)?;
            } else if version >= 13 {
                let user: User = decode(&value)?;
                grant_options::remove_user(&tx, tenant, user.id)?;
                remove_memberships(&tx, tenant, Some(user.id), None)?;
                #[cfg(test)]
                lifecycle_checkpoint("drop_memberships")?;
            }
        }
        if !changed {
            return Ok(());
        }
        #[cfg(test)]
        lifecycle_checkpoint("drop_before_commit")?;
        commit(tx)?;
        #[cfg(test)]
        lifecycle_checkpoint("drop_after_commit")?;
        Ok(())
    }

    pub fn internal_account_user(
        &self,
        account: &str,
        user: &str,
        requested_role: Option<&str>,
    ) -> Result<Option<InternalUserIdentity>> {
        self.lookup_account_user(account, user, requested_role, |_, _| Ok(None))
    }

    pub fn internal_login_user(
        &self,
        account: &str,
        user: &str,
        requested_role: Option<&str>,
    ) -> Result<Option<InternalUserIdentity>> {
        self.lookup_account_user(account, user, requested_role, |kind, name| {
            Err(Error::new(
                20101,
                "HY000",
                format!("internal error: there is no {kind} {name}"),
            ))
        })
    }

    fn lookup_account_user(
        &self,
        account: &str,
        user: &str,
        requested_role: Option<&str>,
        missing: impl Fn(&str, &str) -> Result<Option<InternalUserIdentity>>,
    ) -> Result<Option<InternalUserIdentity>> {
        if self.stopped.load(Ordering::Acquire) {
            return Err(storage("engine stopped; reopen after storage failure"));
        }
        if !valid_user_name(user) || requested_role.is_some_and(|name| !valid_name(name)) {
            return Ok(None);
        }
        let tx = self.db.begin_read().map_err(storage)?;
        let format = tx.open_table(FORMAT).map_err(storage)?;
        let version = format
            .get("version")
            .map_err(storage)?
            .map(|v| v.value())
            .unwrap_or(1);
        let tenant = if account.eq_ignore_ascii_case("sys") {
            if version < 12 {
                return missing("user", user);
            }
            0
        } else {
            if version < 8 {
                return missing("tenant", account);
            }
            let Some(tenant) = accounts::account_tenant(&tx, account)? else {
                return missing("tenant", account);
            };
            tenant
        };
        let Some(record) = role_subject(&View::Read(&tx, tenant, None), user, version)? else {
            return missing("user", user);
        };
        super::user_locks::check_user(&tx, tenant, user)?;
        let (selected_role, role_id) = match (requested_role, &record.default_role) {
            (None, Some((name, id))) => (name.as_str(), *id),
            (None, None) => return Ok(None),
            (Some("public"), _) => ("public", PUBLIC_ROLE_ID),
            (Some(name), default) => {
                if version < 10 {
                    return missing("role", name);
                }
                let roles = tx.open_table(ROLES).map_err(storage)?;
                let key = tenant_key(tenant, name);
                let id = match roles.get(key.as_str()).map_err(storage)? {
                    Some(value) => decode::<Role>(value.value())?.id,
                    None => match default {
                        Some((default, id)) if default == name => *id,
                        _ => return missing("role", name),
                    },
                };
                (name, id)
            }
        };
        let identity = UserSessionIdentity {
            tenant,
            user: user.to_owned(),
            user_id: record.id,
            role: selected_role.to_owned(),
            role_id,
        };
        check_read(&tx, &identity, false, requested_role.is_none(), None)?;
        Ok(Some(InternalUserIdentity {
            session: identity,
            verifier: record.verifier,
        }))
    }

    pub fn session_for_user(self: &Arc<Self>, identity: UserSessionIdentity) -> Result<Session> {
        if self.stopped.load(Ordering::Acquire) {
            return Err(storage("engine stopped; reopen after storage failure"));
        }
        if !valid_user_name(&identity.user) || !valid_name(&identity.role) {
            return Err(denied());
        }
        let tx = self.db.begin_read().map_err(storage)?;
        View::Read(&tx, identity.tenant, None).check_tenant()?;
        // The trusted authentication path has already checked an explicitly
        // requested role. A revoked default may still establish a connection,
        // but every statement checks membership again.
        check_read(&tx, &identity, false, true, None)?;
        let policy = super::password_policy::read(&View::Read(&tx, identity.tenant, None))?;
        let mut session = self.new_session(identity.tenant, Ok(policy));
        session.principal = Some(identity);
        Ok(session)
    }
}

fn check_role_subject(
    view: &View<'_>,
    version: u64,
    identity: &UserSessionIdentity,
    require_create_database: bool,
    membership: Option<bool>,
    allow_revoked_default: bool,
    cancel: Option<&AtomicBool>,
) -> Result<()> {
    let user = role_subject(view, &identity.user, version)?.ok_or_else(denied)?;
    if user.id != identity.user_id {
        return Err(denied());
    }
    if identity.role == "public" {
        return if identity.role_id == PUBLIC_ROLE_ID && !require_create_database {
            Ok(())
        } else {
            Err(denied())
        };
    }
    if version < 10 {
        return Err(denied());
    }
    let roles = match view {
        View::Read(tx, _, _) => tx.open_table(ROLES),
        View::Write(tx, _, _) => tx.open_table(ROLES),
    }
    .map_err(storage)?;
    let (role, current_name) = rename::role_by_id(
        &roles,
        identity.tenant,
        identity.role_id,
        &identity.role,
        cancel,
    )?;
    let default_role = user.has_default(&current_name, identity.role_id);
    if role.id != identity.role_id
        || (!membership.unwrap_or(default_role) && !(allow_revoked_default && default_role))
        || (require_create_database && !role.create_database)
    {
        return Err(denied());
    }
    Ok(())
}

fn check_read(
    tx: &ReadTransaction,
    identity: &UserSessionIdentity,
    required: bool,
    allow_revoked_default: bool,
    cancel: Option<&AtomicBool>,
) -> Result<()> {
    let format = tx.open_table(FORMAT).map_err(storage)?;
    if identity.role == "public"
        && format
            .get("last_principal_id")
            .map_err(storage)?
            .is_some_and(|value| value.value() == PUBLIC_ROLE_ID)
    {
        return Err(denied());
    }
    let version = format
        .get("version")
        .map_err(storage)?
        .map(|v| v.value())
        .unwrap_or(1);
    let membership = if version >= 13 {
        membership_value(&tx.open_table(MEMBERSHIPS).map_err(storage)?, identity)?
    } else {
        None
    };
    check_role_subject(
        &View::Read(tx, identity.tenant, None),
        version,
        identity,
        required,
        membership,
        allow_revoked_default,
        cancel,
    )
}

/// Resolve from the same snapshot as the operation so grants and revocations
/// never leave a cached secondary role active. Only rewrite opts into MO's
/// second-precision grant-time order; other callers retain role-ID order.
fn direct_roles_ordered(
    view: &View<'_>,
    identity: &UserSessionIdentity,
    rewrite_order: bool,
    cancel: &AtomicBool,
) -> Result<Vec<UserSessionIdentity>> {
    fn collect(
        user: Option<RoleSubject>,
        roles: &impl ReadableTable<&'static str, &'static [u8]>,
        memberships: Option<&impl ReadableTable<&'static str, bool>>,
        grant_times: Option<&impl ReadableTable<&'static str, u64>>,
        version: u64,
        identity: &UserSessionIdentity,
        cancel: &AtomicBool,
    ) -> Result<Vec<UserSessionIdentity>> {
        let user = user.ok_or_else(denied)?;
        if user.id != identity.user_id {
            return Err(denied());
        }
        let (start, end) = if identity.tenant == 0 {
            ("0".to_owned(), "{".to_owned())
        } else {
            (
                tenant_key(identity.tenant, ""),
                format!("\x01{:016x}0", identity.tenant),
            )
        };
        let mut result: Vec<(u64, UserSessionIdentity)> = Vec::new();
        for entry in roles.range(start.as_str()..end.as_str()).map_err(storage)? {
            check_cancel(cancel)?;
            let (key, value) = entry.map_err(storage)?;
            let (tenant, name) = parse_key(key.value(), version, false)?;
            if tenant != identity.tenant {
                continue;
            }
            let role: Role = decode(value.value())?;
            let default = user.has_default(name, role.id);
            let membership = match memberships {
                Some(table) => {
                    let key = membership_key(tenant, user.id, role.id);
                    table.get(key.as_str()).map_err(storage)?.map(|v| v.value())
                }
                None => None,
            };
            if membership.unwrap_or(default) {
                if result.len() >= 4096 {
                    return Err(Error::resource("secondary role traversal exceeds budget"));
                }
                let granted_time = match grant_times {
                    Some(table) => {
                        let key = membership_key(tenant, user.id, role.id);
                        table
                            .get(key.as_str())
                            .map_err(storage)?
                            .map_or(0, |value| value.value())
                    }
                    None => 0,
                };
                let mut candidate = identity.clone();
                candidate.role = name.to_owned();
                candidate.role_id = role.id;
                result.push((granted_time, candidate));
            }
        }
        result.sort_unstable_by_key(|(granted_time, role)| (*granted_time, role.role_id));
        Ok(result.into_iter().map(|(_, role)| role).collect())
    }
    match view {
        View::Read(tx, _, _) => {
            let version = tx
                .open_table(FORMAT)
                .map_err(storage)?
                .get("version")
                .map_err(storage)?
                .map(|v| v.value())
                .unwrap_or(1);
            if version < 10 {
                return Ok(Vec::new());
            }
            let memberships = if version >= 13 {
                Some(tx.open_table(MEMBERSHIPS).map_err(storage)?)
            } else {
                None
            };
            let grant_times = if rewrite_order && version >= 74 {
                Some(
                    tx.open_table(super::role_rules::GRANT_TIMES)
                        .map_err(storage)?,
                )
            } else {
                None
            };
            collect(
                role_subject(view, &identity.user, version)?,
                &tx.open_table(ROLES).map_err(storage)?,
                memberships.as_ref(),
                grant_times.as_ref(),
                version,
                identity,
                cancel,
            )
        }
        View::Write(tx, _, _) => {
            let version = tx
                .open_table(FORMAT)
                .map_err(storage)?
                .get("version")
                .map_err(storage)?
                .map(|v| v.value())
                .unwrap_or(1);
            if version < 10 {
                return Ok(Vec::new());
            }
            let memberships = if version >= 13 {
                Some(tx.open_table(MEMBERSHIPS).map_err(storage)?)
            } else {
                None
            };
            let grant_times = if rewrite_order && version >= 74 {
                Some(
                    tx.open_table(super::role_rules::GRANT_TIMES)
                        .map_err(storage)?,
                )
            } else {
                None
            };
            collect(
                role_subject(view, &identity.user, version)?,
                &tx.open_table(ROLES).map_err(storage)?,
                memberships.as_ref(),
                grant_times.as_ref(),
                version,
                identity,
                cancel,
            )
        }
    }
}

/// Direct roles in creation order; role IDs are allocated monotonically.
pub(super) fn direct_roles(
    view: &View<'_>,
    identity: &UserSessionIdentity,
    cancel: &AtomicBool,
) -> Result<Vec<UserSessionIdentity>> {
    direct_roles_ordered(view, identity, false, cancel)
}

pub(super) fn rewrite_direct_roles(
    view: &View<'_>,
    identity: &UserSessionIdentity,
    cancel: &AtomicBool,
) -> Result<Vec<UserSessionIdentity>> {
    direct_roles_ordered(view, identity, true, cancel)
}

pub(super) fn check(
    view: &View<'_>,
    identity: &UserSessionIdentity,
    required: bool,
    secondary_roles: bool,
    cancel: &AtomicBool,
) -> Result<()> {
    match view {
        View::Read(tx, _, _) => check_read(tx, identity, false, false, Some(cancel)),
        View::Write(tx, _, _) => {
            let format = tx.open_table(FORMAT).map_err(storage)?;
            if identity.role == "public"
                && format
                    .get("last_principal_id")
                    .map_err(storage)?
                    .is_some_and(|value| value.value() == PUBLIC_ROLE_ID)
            {
                return Err(denied());
            }
            let version = format
                .get("version")
                .map_err(storage)?
                .map(|v| v.value())
                .unwrap_or(1);
            let membership = if version >= 13 {
                membership_value(&tx.open_table(MEMBERSHIPS).map_err(storage)?, identity)?
            } else {
                None
            };
            check_role_subject(
                view,
                version,
                identity,
                false,
                membership,
                false,
                Some(cancel),
            )
        }
    }?;
    if required {
        match inheritance::may_create(view, identity, cancel) {
            Ok(()) => (),
            Err(error) if error.code == 20101 && !error.fatal && secondary_roles => {
                for role in direct_roles(view, identity, cancel)? {
                    match inheritance::may_create(view, &role, cancel) {
                        Ok(()) => return Ok(()),
                        Err(error) if error.code == 20101 && !error.fatal => (),
                        Err(error) => return Err(error),
                    }
                }
                return Err(denied());
            }
            Err(error) => return Err(error),
        }
    }
    Ok(())
}

pub(super) fn select(
    view: &View<'_>,
    identity: &UserSessionIdentity,
    role_name: &str,
    cancel: &AtomicBool,
) -> Result<UserSessionIdentity> {
    if !valid_name(role_name) {
        return Err(denied());
    }
    let role_id = if role_name == "public" {
        PUBLIC_ROLE_ID
    } else {
        fn find(
            table: &impl ReadableTable<&'static str, &'static [u8]>,
            tenant: u64,
            name: &str,
        ) -> Result<u64> {
            let key = tenant_key(tenant, name);
            let value = table
                .get(key.as_str())
                .map_err(storage)?
                .ok_or_else(denied)?;
            Ok(decode::<Role>(value.value())?.id)
        }
        match view {
            View::Read(tx, _, _) => find(
                &tx.open_table(ROLES).map_err(storage)?,
                identity.tenant,
                role_name,
            )?,
            View::Write(tx, _, _) => find(
                &tx.open_table(ROLES).map_err(storage)?,
                identity.tenant,
                role_name,
            )?,
        }
    };
    let mut selected = identity.clone();
    selected.role = role_name.to_owned();
    selected.role_id = role_id;
    check(view, &selected, false, false, cancel)?;
    Ok(selected)
}

pub(super) fn authorize(
    view: &View<'_>,
    identity: &UserSessionIdentity,
    command: &crate::sql::Command,
    database: &str,
    secondary_roles: bool,
    cancel: &AtomicBool,
) -> Result<()> {
    if crate::sql::projected_write(command) {
        for command in super::multi_update::authorization_commands(command, view, database)? {
            authorize(view, identity, &command, database, secondary_roles, cancel)?;
        }
        return Ok(());
    }
    if let crate::sql::Command::DropMany(names, if_exists) = command {
        for name in names {
            authorize(
                view,
                identity,
                &crate::sql::Command::Drop(name.clone(), *if_exists),
                database,
                secondary_roles,
                cancel,
            )?;
        }
        return Ok(());
    }
    let target = match command {
        crate::sql::Command::Drop(name, _) => Some(crate::schema::table_name(name, database)?),
        _ => crate::table_privileges::target(command, database)?.map(|(name, _)| name),
    };
    if matches!(command, crate::sql::Command::Select(..))
        && target
            .as_deref()
            .is_some_and(|name| view.is_snapshot_relation(name))
    {
        // Historical leaves already carry statement-local authorization.
        return Ok(());
    }
    if let Some(name) = &target
        && view.temporary(name)?.is_some()
    {
        // Session-private catalog membership is the capability. The caller
        // still checks the real principal/tenant and every durable source.
        return Ok(());
    }
    super::protected_databases::authorize(view, command, database)?;
    if let Some(name) = target.as_deref()
        && matches!(command, crate::sql::Command::Select(..))
        && let Some(table) = view.virtual_system_table(name)?
        && table.database() == crate::storage::INFORMATION_SCHEMA_DATABASE
    {
        return Ok(());
    }
    authorize_active_roles(view, identity, secondary_roles, cancel, |active| {
        inheritance::authorize(view, active, command, database, cancel)
    })
}

pub(super) fn authorize_snapshot_select(
    view: &View<'_>,
    identity: &UserSessionIdentity,
    relation: &str,
    frozen_ids: (u64, u64),
    secondary_roles: bool,
    cancel: &AtomicBool,
) -> Result<()> {
    check(view, identity, false, false, cancel)?;
    let (database_id, table_id) = frozen_ids;
    let scope = view.snapshot_privilege_scope(relation, database_id, table_id)?;
    authorize_active_roles(view, identity, secondary_roles, cancel, |active| {
        inheritance::authorize_table_read(view, active, &scope, cancel)
    })
}

pub(super) fn authorize_branch_read(
    view: &View<'_>,
    identity: &UserSessionIdentity,
    relation: &str,
    secondary_roles: bool,
    cancel: &AtomicBool,
) -> Result<()> {
    authorize_active_roles(view, identity, secondary_roles, cancel, |active| {
        if active.role
            == (if active.tenant == 0 {
                "moadmin"
            } else {
                "accountadmin"
            })
        {
            return Ok(());
        }
        inheritance::authorize_table_read(view, active, relation, cancel)
    })
}

fn authorize_active_roles(
    view: &View<'_>,
    identity: &UserSessionIdentity,
    secondary_roles: bool,
    cancel: &AtomicBool,
    authorize: impl Fn(&UserSessionIdentity) -> Result<()>,
) -> Result<()> {
    match authorize(identity) {
        Ok(()) => return Ok(()),
        Err(error) if error.code == 20101 && !error.fatal && secondary_roles => (),
        Err(error) => return Err(error),
    }
    // MO grants every user public; ALL activates it alongside named roles.
    if identity.role_id != PUBLIC_ROLE_ID {
        let public = select(view, identity, "public", cancel)?;
        match authorize(&public) {
            Ok(()) => return Ok(()),
            Err(error) if error.code == 20101 && !error.fatal => (),
            Err(error) => return Err(error),
        }
    }
    for role in direct_roles(view, identity, cancel)? {
        if role.role_id == identity.role_id {
            continue;
        }
        match authorize(&role) {
            Ok(()) => return Ok(()),
            Err(error) if error.code == 20101 && !error.fatal => (),
            Err(error) => return Err(error),
        }
    }
    Err(denied())
}

/// A view binds the defining role, not the lifetime of the creating user.
pub(super) fn authorize_view_definer(
    view: &View<'_>,
    tenant: u64,
    role: u64,
    command: &crate::sql::Command,
    database: &str,
    cancel: &AtomicBool,
) -> Result<()> {
    if role != PUBLIC_ROLE_ID {
        let retired = match view {
            View::Read(tx, _, _) => tx
                .open_table(RETIRED_ROLES)
                .map_err(storage)?
                .get(role)
                .map_err(storage)?
                .is_some(),
            View::Write(tx, _, _) => tx
                .open_table(RETIRED_ROLES)
                .map_err(storage)?
                .get(role)
                .map_err(storage)?
                .is_some(),
        };
        if retired {
            return Err(denied());
        }
    }
    let identity = UserSessionIdentity {
        tenant,
        role_id: role,
        user: String::new(),
        user_id: 0,
        role: String::new(),
    };
    inheritance::authorize(view, &identity, command, database, cancel)
}

pub(super) fn delete_tenant(tx: &WriteTransaction, tenant: u64, cancel: &AtomicBool) -> Result<()> {
    let version = tx
        .open_table(FORMAT)
        .map_err(storage)?
        .get("version")
        .map_err(storage)?
        .map(|v| v.value())
        .unwrap_or(1);
    if version < 10 {
        return Ok(());
    }
    let start = tenant_key(tenant, "");
    let end = format!("\x01{tenant:016x}0");
    for table in [ROLES, USERS] {
        tx.open_table(table)
            .map_err(storage)?
            .retain_in(start.as_str()..end.as_str(), |_, _| {
                cancel.load(Ordering::Acquire)
            })
            .map_err(storage)?;
        check_cancel(cancel)?;
    }
    if version >= 13 {
        tx.open_table(MEMBERSHIPS)
            .map_err(storage)?
            .retain_in(start.as_str()..end.as_str(), |_, _| {
                cancel.load(Ordering::Acquire)
            })
            .map_err(storage)?;
        check_cancel(cancel)?;
    }
    if version >= 14 {
        inheritance::remove_tenant(tx, tenant, cancel)?;
    }
    if version >= 15 {
        crate::database_privileges::remove_tenant(tx, tenant)?;
    }
    if version >= 18 {
        crate::table_privileges::remove_tenant(tx, tenant, cancel)?;
    }
    if version >= 19 {
        crate::account_privileges::remove_tenant(tx, tenant)?;
    }
    if version >= 21 {
        grant_options::remove_tenant(tx, tenant, cancel)?;
    }
    if version >= 34 {
        crate::views::remove_tenant(tx, tenant)?;
    }
    if version >= 74 {
        super::role_rules::remove_tenant(tx, tenant, cancel)?;
    }
    if version >= 12 {
        tx.open_table(RETIRED_ROLES)
            .map_err(storage)?
            .retain_in(0..=u64::MAX, |_, owner| {
                owner != tenant || cancel.load(Ordering::Acquire)
            })
            .map_err(storage)?;
        check_cancel(cancel)?;
    }
    Ok(())
}

pub(super) fn validate_catalog(tx: &WriteTransaction, version: u64) -> Result<()> {
    let tables: Vec<_> = tx
        .list_tables()
        .map_err(storage)?
        .map(|t| t.name().to_owned())
        .collect();
    if !tables.iter().any(|n| n == ROLES.name())
        || !tables.iter().any(|n| n == USERS.name())
        || tables.iter().any(|n| n == VALIDATION_IDS.name())
        || tables.iter().any(|n| n == VALIDATION_ROLES.name())
        || tables.iter().any(|n| n == VALIDATION_USERS.name())
        || (version >= 12 && !tables.iter().any(|n| n == RETIRED_ROLES.name()))
        || (version >= 13 && !tables.iter().any(|n| n == MEMBERSHIPS.name()))
        || (version >= 14 && !inheritance::table_present(&tables))
        || (version >= 21 && !grant_options::table_present(&tables))
        || (version < 21 && grant_options::any_table_present(&tables))
    {
        return Err(storage("missing role catalog metadata"));
    }
    let roles = tx.open_table(ROLES).map_err(storage)?;
    let users = tx.open_table(USERS).map_err(storage)?;
    let tenants = tx.open_table(TENANTS).map_err(storage)?;
    let admins = tx.open_table(accounts::ADMINS).map_err(storage)?;
    let format = tx.open_table(FORMAT).map_err(storage)?;
    let high_water = format
        .get("last_principal_id")
        .map_err(storage)?
        .ok_or_else(|| storage("missing principal ID high-water mark"))?
        .value();
    let mut ids = tx.open_table(VALIDATION_IDS).map_err(storage)?;
    let mut role_ids = tx.open_table(VALIDATION_ROLES).map_err(storage)?;
    let mut user_ids = tx.open_table(VALIDATION_USERS).map_err(storage)?;
    if version >= 13 && high_water == PUBLIC_ROLE_ID {
        return Err(storage("invalid public role ID reservation"));
    }
    for entry in roles.iter().map_err(storage)? {
        let (key, value) = entry.map_err(storage)?;
        let (tenant, name) = parse_key(key.value(), version, false)?;
        let role: Role = decode(value.value())?;
        if reserved_role(name)
            || role.id == 0
            || role.id > high_water
            || ids.insert(role.id, tenant).map_err(storage)?.is_some()
            || role_ids.insert(role.id, tenant).map_err(storage)?.is_some()
            || (tenant != 0 && tenants.get(tenant).map_err(storage)?.map(|v| v.value()) != Some(1))
        {
            return Err(storage("invalid role metadata"));
        }
    }
    if version >= 12 {
        let retired = tx.open_table(RETIRED_ROLES).map_err(storage)?;
        for entry in retired.iter().map_err(storage)? {
            let (id, tenant) = entry.map_err(storage)?;
            let (id, tenant) = (id.value(), tenant.value());
            if id == 0
                || id > high_water
                || ids.insert(id, tenant).map_err(storage)?.is_some()
                || (tenant != 0
                    && tenants.get(tenant).map_err(storage)?.map(|v| v.value()) != Some(1))
            {
                return Err(storage("invalid retired role metadata"));
            }
        }
    }
    for entry in users.iter().map_err(storage)? {
        let (key, value) = entry.map_err(storage)?;
        let (tenant, _) = parse_key(key.value(), version, true)?;
        let user: User = decode(value.value())?;
        let role_key = tenant_key(tenant, &user.role);
        let role = roles.get(role_key.as_str()).map_err(storage)?;
        let public = version >= 13 && user.role == "public" && user.role_id == PUBLIC_ROLE_ID;
        if !valid_name(&user.role)
            || user.host.as_ref().is_some_and(|host| {
                version < 39
                    || host.is_empty()
                    || host == "%"
                    || host == "localhost"
                    || host.chars().count() > 100
            })
            || (reserved_role(&user.role) && !public)
            || user.id == 0
            || user.id > high_water
            || ids.insert(user.id, 0).map_err(storage)?.is_some()
            || user_ids.insert(user.id, tenant).map_err(storage)?.is_some()
            || (tenant != 0 && tenants.get(tenant).map_err(storage)?.map(|v| v.value()) != Some(1))
            || admins.get(key.value()).map_err(storage)?.is_some()
            || (!public
                && role
                    .map(|v| decode::<Role>(v.value()).map(|r| r.id))
                    .transpose()?
                    != Some(user.role_id)
                && (version < 12
                    || tx
                        .open_table(RETIRED_ROLES)
                        .map_err(storage)?
                        .get(user.role_id)
                        .map_err(storage)?
                        .map(|v| v.value())
                        != Some(tenant)))
        {
            return Err(storage("invalid user metadata"));
        }
    }
    if version >= 13 {
        let memberships = tx.open_table(MEMBERSHIPS).map_err(storage)?;
        for entry in memberships.iter().map_err(storage)? {
            let (key, _) = entry.map_err(storage)?;
            let (tenant, user, role) = parse_membership_key(key.value())?;
            let valid_user = if user == ACCOUNT_ADMIN_MEMBERSHIP_ID {
                version >= ACCOUNT_ADMIN_MEMBERSHIP_FORMAT && account_admin_exists(&admins, tenant)?
            } else {
                user_ids.get(user).map_err(storage)?.map(|v| v.value()) == Some(tenant)
            };
            if !valid_user
                || role_ids.get(role).map_err(storage)?.map(|v| v.value()) != Some(tenant)
            {
                return Err(storage("invalid role membership metadata"));
            }
        }
    }
    if version >= 14 {
        inheritance::validate(tx, &role_ids, &roles)?;
    }
    if version >= 15 {
        crate::database_privileges::validate(tx, &role_ids, version)?;
    }
    if version >= 18 {
        crate::table_privileges::validate(tx, &role_ids, version)?;
    }
    if version >= 19 {
        crate::account_privileges::validate(tx, &role_ids, version)?;
    }
    if version >= 21 {
        grant_options::validate(tx)?;
    }
    if version >= 11 {
        crate::ownership::validate_catalog(tx, &role_ids, &tenants, version)?;
    }
    if version >= 34 {
        crate::views::validate_catalog(
            tx,
            version,
            &role_ids,
            &tx.open_table(RETIRED_ROLES).map_err(storage)?,
            &tenants,
        )?;
    }
    super::role_rules::validate(tx, version, &role_ids, &user_ids, &admins)?;
    drop(role_ids);
    tx.delete_table(VALIDATION_ROLES).map_err(storage)?;
    drop(ids);
    tx.delete_table(VALIDATION_IDS).map_err(storage)?;
    drop(user_ids);
    tx.delete_table(VALIDATION_USERS).map_err(storage)?;
    Ok(())
}

pub(super) fn parse_membership_key(key: &str) -> Result<(u64, u64, u64)> {
    let (tenant, ids) = if let Some(rest) = key.strip_prefix('\x01') {
        if rest.len() < 18 || !rest.is_ascii() || rest.as_bytes()[16] != b'/' {
            return Err(storage("invalid role membership key"));
        }
        let tenant = u64::from_str_radix(&rest[..16], 16).map_err(storage)?;
        if tenant == 0 || format!("{tenant:016x}") != rest[..16] {
            return Err(storage("invalid role membership key"));
        }
        (tenant, &rest[17..])
    } else {
        (0, key)
    };
    if ids.len() != 33 || !ids.is_ascii() || ids.as_bytes()[16] != b'/' {
        return Err(storage("invalid role membership key"));
    }
    let user = u64::from_str_radix(&ids[..16], 16).map_err(storage)?;
    let role = u64::from_str_radix(&ids[17..], 16).map_err(storage)?;
    if (user == ACCOUNT_ADMIN_MEMBERSHIP_ID && tenant == 0)
        || role == 0
        || format!("{user:016x}/{role:016x}") != ids
    {
        return Err(storage("invalid role membership key"));
    }
    Ok((tenant, user, role))
}

pub(super) fn parse_key(key: &str, version: u64, user: bool) -> Result<(u64, &str)> {
    let valid = |name: &str| {
        if user && version >= 32 {
            valid_user_name(name)
        } else {
            valid_name(name)
        }
    };
    let Some(rest) = key.strip_prefix('\x01') else {
        return if version >= 12 && valid(key) {
            Ok((0, key))
        } else {
            Err(storage("invalid role catalog key"))
        };
    };
    if rest.len() < 18
        || !rest.as_bytes()[..16].iter().all(u8::is_ascii_hexdigit)
        || rest.as_bytes()[16] != b'/'
    {
        return Err(storage("invalid role catalog key"));
    }
    let tenant = u64::from_str_radix(&rest[..16], 16).map_err(storage)?;
    let name = &rest[17..];
    if tenant == 0 || !valid(name) || format!("{tenant:016x}") != rest[..16] {
        return Err(storage("invalid role catalog key"));
    }
    Ok((tenant, name))
}

// Crash checkpoints are compiled only into unit-test binaries.
#[cfg(test)]
fn checkpoint(stage: &str) {
    use std::io::Write;
    if std::env::var("MORS_TEST_ROLE_CRASH").as_deref() == Ok(stage) {
        println!("role-checkpoint:{stage}");
        std::io::stdout().flush().unwrap();
        loop {
            std::thread::park();
        }
    }
}

#[cfg(test)]
pub(super) fn lifecycle_checkpoint(stage: &str) -> Result<()> {
    if std::env::var("MORS_TEST_ROLE_FAIL").as_deref() == Ok(stage) {
        return Err(storage(format!("injected role lifecycle failure: {stage}")));
    }
    checkpoint(stage);
    Ok(())
}

#[cfg(test)]
#[path = "role_lifecycle_tests.rs"]
mod lifecycle_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        fs,
        process::{Command, Stdio},
        thread,
        time::{Duration, Instant},
    };

    #[test]
    #[ignore = "subprocess fixture for the parent fault-injection test"]
    fn crash_child() {
        let path = std::env::var("MORS_TEST_ROLE_PATH").expect("missing parent test fixture");
        let engine = Engine::open(Path::new(&path)).unwrap();
        let tenant = if std::env::var("MORS_TEST_ROLE_SYSTEM").as_deref() == Ok("1") {
            0
        } else {
            engine
                .internal_account_admin("test", "admin")
                .unwrap()
                .unwrap()
                .tenant
        };
        if std::env::var("MORS_TEST_ROLE_CRASH")
            .unwrap()
            .starts_with("role_")
        {
            engine
                .create_roles(tenant, &["r".into(), "s".into()], false, None)
                .unwrap();
        } else {
            engine.create_user(tenant, "u", "r", [7; 20]).unwrap();
        }
        panic!("crash checkpoint unexpectedly returned");
    }

    #[test]
    fn role_and_user_commits_survive_process_crashes_atomically() {
        let exe = std::env::current_exe().unwrap();
        for system in [false, true] {
            for stage in [
                "role_create_record",
                "role_before_commit",
                "role_after_commit",
                "user_before_commit",
                "user_after_commit",
            ] {
                let path = std::env::temp_dir().join(format!(
                    "mors-role-crash-{}-{system}-{stage}",
                    std::process::id()
                ));
                fs::create_dir(&path).unwrap();
                let engine = Engine::open(&path).unwrap();
                let tenant = if system {
                    0
                } else {
                    engine
                        .create_internal_account("test", "admin", [3; 20])
                        .unwrap()
                };
                if stage.starts_with("user_") {
                    engine
                        .create_roles(tenant, &["r".into()], false, None)
                        .unwrap();
                }
                drop(engine);
                let log_path = path.join("child.log");
                let log = fs::File::create(&log_path).unwrap();
                let mut child = Command::new(&exe)
                    .args([
                        "--ignored",
                        "--exact",
                        "engine::roles::tests::crash_child",
                        "--nocapture",
                    ])
                    .env("MORS_TEST_ROLE_PATH", &path)
                    .env("MORS_TEST_ROLE_CRASH", stage)
                    .env("MORS_TEST_ROLE_SYSTEM", if system { "1" } else { "0" })
                    .stdout(Stdio::from(log))
                    .spawn()
                    .unwrap();
                let deadline = Instant::now() + Duration::from_secs(15);
                loop {
                    if fs::read_to_string(&log_path)
                        .unwrap()
                        .contains(&format!("role-checkpoint:{stage}"))
                    {
                        break;
                    }
                    if child.try_wait().unwrap().is_some() || Instant::now() >= deadline {
                        let _ = child.kill();
                        let _ = child.wait();
                        panic!("child did not reach {stage}");
                    }
                    thread::sleep(Duration::from_millis(10));
                }
                child.kill().unwrap();
                child.wait().unwrap();
                let engine = Engine::open(&path).unwrap();
                if stage.starts_with("role_") {
                    for (user, role) in [("u", "r"), ("v", "s")] {
                        let result = engine.create_user(tenant, user, role, [7; 20]);
                        assert_eq!(
                            result.is_ok(),
                            stage == "role_after_commit",
                            "{stage} {role}"
                        );
                    }
                } else {
                    let account = if system { "sys" } else { "test" };
                    let found = engine.internal_account_user(account, "u", None).unwrap();
                    assert_eq!(found.is_some(), stage == "user_after_commit", "{stage}");
                }
                drop(engine);
                fs::remove_dir_all(path).unwrap();
            }
        }
    }
}
